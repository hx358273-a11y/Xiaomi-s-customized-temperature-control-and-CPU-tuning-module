/*
 * core.js — 前端共用層（Phase C2b）
 *
 * 契約 §12.2、§12.3、§12.7：
 *  - execCmd：KsuWebUI 橋接（動態 callback、逾時、JSON 解析）＋無 ksu 時的模擬模式；
 *  - 指令字串只用固定模板 + HCT.shq（單引號跳脫），包名等參數先驗證；
 *  - 單一 store（HCT.state），所有渲染只讀它；
 *  - i18n：data-i18n / data-i18n-attr，{n} 佔位符；
 *  - 輪詢：只有可見頁面輪詢，頁面隱藏時停止，失敗指數退避。
 *
 * 這個檔案不建立任何頁面內容；頁面模組用 HCT.pages.register() 掛載。
 */
(function (global) {
  'use strict';

  var HCT = (global.HCT = global.HCT || {});
  HCT.i18n = HCT.i18n || {};

  var SCHEMA_VERSION = 2;
  // WebUI 的 shell PATH 不含模組 bin，必須用絕對路徑（模組目錄由 paths 固定）。
  var BIN = '/data/adb/modules/hyper_core_tuner/bin/hyper_tunerd';
  var LANG_KEY = 'hct.lang';
  var PAGE_KEY = 'hct.page';
  var HINT_KEY = 'hct.swipe_hint_seen';
  var isMock = typeof global.ksu === 'undefined';
  var callbackSeq = 0;

  var LANGS = ['zh-Hant', 'zh-Hans', 'en'];
  var NAV_KEYS = ['nav.thermal', 'nav.cpu', 'nav.modes', 'nav.settings'];

  // ── 小工具 ────────────────────────────────────────────────
  function clamp(value, min, max) {
    return Math.min(max, Math.max(min, value));
  }

  function nowMs() {
    return Date.now();
  }

  function baseError(code, message) {
    return { code: code, message: message, detail: null };
  }

  /** POSIX 單引號跳脫（與後端 validate::shell_quote 語意一致）。 */
  function shq(value) {
    var text = String(value == null ? '' : value);
    return "'" + text.replace(/'/g, "'\\''") + "'";
  }

  function isPkg(value) {
    return typeof value === 'string' && /^[A-Za-z0-9_.]+$/.test(value) && value.length <= 128;
  }

  function isAbsPath(value) {
    return typeof value === 'string' && value.charAt(0) === '/' && value.length <= 512;
  }

  // ── 儲存（localStorage 失敗時安靜降級）──────────────────────
  var prefs = {
    get: function (key, fallback) {
      try {
        var value = global.localStorage.getItem(key);
        return value === null ? fallback : value;
      } catch (error) {
        return fallback;
      }
    },
    set: function (key, value) {
      try {
        global.localStorage.setItem(key, String(value));
      } catch (error) {
        /* 隱私模式或配額不足：忽略 */
      }
    }
  };

  function detectLang() {
    var saved = prefs.get(LANG_KEY, '');
    if (LANGS.indexOf(saved) >= 0) {
      return saved;
    }
    var nav = String(global.navigator && global.navigator.language ? global.navigator.language : '');
    if (/^zh-(TW|HK|MO|Hant)/i.test(nav)) {
      return 'zh-Hant';
    }
    if (/^zh/i.test(nav)) {
      return 'zh-Hans';
    }
    return 'en';
  }

  // ── 狀態 ──────────────────────────────────────────────────
  var state = {
    lang: detectLang(),
    mock: isMock,
    connected: false,
    page: Number(prefs.get(PAGE_KEY, '0')) || 0,
    profile: null,
    status: null,
    probe: null,
    draft: null,
    busy: {},
    session: { riskAckMs: 0, coolingLockRemains: 0 },
    lastError: null
  };
  HCT.state = state;

  // ── 事件匯流排 ────────────────────────────────────────────
  var listeners = {};
  HCT.on = function (name, handler) {
    (listeners[name] = listeners[name] || []).push(handler);
    return function () {
      HCT.off(name, handler);
    };
  };
  HCT.off = function (name, handler) {
    listeners[name] = (listeners[name] || []).filter(function (fn) {
      return fn !== handler;
    });
  };
  HCT.emit = function (name, payload) {
    (listeners[name] || []).slice().forEach(function (handler) {
      try {
        handler(payload);
      } catch (error) {
        if (global.console && console.warn) {
          console.warn('HCT event handler failed:', name, error);
        }
      }
    });
  };

  // ── i18n ──────────────────────────────────────────────────
  function dict() {
    return HCT.i18n[state.lang] || HCT.i18n['zh-Hant'] || {};
  }

  function formatParams(text, params) {
    if (!params) {
      return text;
    }
    return text.replace(/\{([a-z_]+)\}/g, function (match, key) {
      return Object.prototype.hasOwnProperty.call(params, key) ? String(params[key]) : match;
    });
  }

  /** 取得翻譯；找不到鍵時回傳鍵名本身（並在 console 警告一次）。 */
  HCT.t = function (key, params) {
    var table = dict();
    var text = table[key];
    if (typeof text !== 'string') {
      if (global.console && console.warn) {
        console.warn('HCT.t: missing i18n key', key, state.lang);
      }
      return key;
    }
    return formatParams(text, params);
  };

  /** 套用 data-i18n / data-i18n-attr 到子樹。 */
  HCT.applyI18n = function (root) {
    var scope = root || document;
    var nodes = scope.querySelectorAll('[data-i18n]');
    for (var index = 0; index < nodes.length; index += 1) {
      nodes[index].textContent = HCT.t(nodes[index].getAttribute('data-i18n'));
    }
    var attrs = scope.querySelectorAll('[data-i18n-attr]');
    for (var cursor = 0; cursor < attrs.length; cursor += 1) {
      var spec = attrs[cursor].getAttribute('data-i18n-attr') || '';
      spec.split('|').forEach(function (pair) {
        var parts = pair.split(':');
        if (parts.length !== 2) {
          return;
        }
        attrs[cursor].setAttribute(parts[0].trim(), HCT.t(parts[1].trim()));
      });
    }
  };

  HCT.setLang = function (lang) {
    if (LANGS.indexOf(lang) < 0) {
      return false;
    }
    state.lang = lang;
    prefs.set(LANG_KEY, lang);
    document.documentElement.lang = lang;
    HCT.applyI18n();
    if (HCT.navController && HCT.navController.setLabels) {
      HCT.navController.setLabels(navLabels());
    }
    HCT.emit('lang', lang);
    return true;
  };

  function navLabels() {
    return NAV_KEYS.map(function (key) {
      return HCT.t(key);
    });
  }

  // ── 錯誤碼 → i18n ─────────────────────────────────────────
  var ERROR_KEYS = {
    E_BAD_ARG: 'err.bad_arg',
    E_DAEMON_DOWN: 'err.daemon_down',
    E_ALREADY_RUNNING: 'err.already_running',
    E_PLATFORM_UNSUPPORTED: 'err.platform',
    E_NODE_NOT_FOUND: 'err.not_found',
    E_NODE_UNREADABLE: 'err.unreadable',
    E_NODE_UNWRITABLE: 'err.unwritable',
    E_VALUE_OUT_OF_RANGE: 'err.range',
    E_FREQ_INVALID: 'err.freq',
    E_GOVERNOR_INVALID: 'err.governor',
    E_SNAPSHOT_REQUIRED: 'err.snapshot_required',
    E_SNAPSHOT_WRITE: 'err.snapshot_write',
    E_ROLLBACK_FAILED: 'err.rollback',
    E_BUSY: 'err.busy',
    E_TIMEOUT: 'err.timeout',
    E_IPC_PROTOCOL: 'err.protocol',
    E_IPC_UNAUTHORIZED: 'err.unauthorized',
    E_DEST_INVALID: 'err.dest_invalid',
    E_DEST_FORBIDDEN: 'err.dest_forbidden',
    E_DEST_NOT_WRITABLE: 'err.dest_writable',
    E_DEST_EXISTS: 'err.dest_exists',
    E_NO_SPACE: 'err.no_space',
    E_IO: 'err.io',
    E_HASH_MISMATCH: 'err.hash',
    E_URL_FORBIDDEN: 'err.url',
    E_INSTALL_UNSUPPORTED: 'err.install_unsupported',
    E_DOWNLOAD_FAILED: 'err.download',
    E_VERSION_DOWNGRADE: 'err.downgrade',
    E_CORE_PROTECTED: 'err.core_protected',
    E_SERVICE_PROTECTED: 'err.service_protected',
    E_SAFE_MODE: 'err.safe_mode',
    E_COOLING_LOCK: 'err.cooling_lock',
    E_RISK_NOT_ACK: 'err.risk',
    E_NS_NOT_GLOBAL: 'err.ns',
    E_FOREGROUND_UNAVAILABLE: 'err.foreground',
    E_CONFIG_SCHEMA: 'err.config_schema',
    E_MIGRATION_FAILED: 'err.migration',
    E_NOT_SUPPORTED: 'err.not_supported',
    E_INTERNAL: 'err.internal'
  };

  HCT.errorText = function (code) {
    var key = ERROR_KEYS[code];
    return key ? HCT.t(key) : null;
  };

  // ── 指令組裝（固定模板 + shq）────────────────────────────
  function buildCommand(cmd, args) {
    var a = args || {};
    switch (cmd) {
      case 'status':
      case 'version':
        return BIN + ' ' + cmd;
      case 'probe':
        return BIN + ' probe' + (a.deep ? ' --deep' : '');
      case 'apply-config':
        return BIN + ' apply-config';
      case 'set-temp-mode':
        if (!/^(stock|custom|bypass)$/.test(a.mode || '')) {
          throw new Error('bad mode');
        }
        return (
          BIN + ' set-temp-mode ' + shq(a.mode) + (a.ack ? ' --i-understand-the-risk' : '')
        );
      case 'lock-cpu':
        return (
          BIN + ' lock-cpu ' +
          Number(a.policy) +
          ' ' +
          Number(a.min_khz) +
          ' ' +
          Number(a.max_khz) +
          ' ' +
          shq(a.governor || '-')
        );
      case 'lock-gpu':
        return (
          BIN + ' lock-gpu ' +
          Number(a.min_khz) +
          ' ' +
          Number(a.max_khz) +
          (a.governor ? ' ' + shq(a.governor) : '')
        );
      case 'set-core-online':
        return BIN + ' set-core-online ' + Number(a.cpu) + ' ' + (a.online ? '1' : '0');
      case 'profile':
        if (a.sub === 'list') {
          return BIN + ' profile list';
        }
        if (a.sub === 'get') {
          return a.name ? BIN + ' profile get ' + shq(a.name) : BIN + ' profile get';
        }
        if (a.sub === 'apply' && a.name) {
          return BIN + ' profile apply ' + shq(a.name);
        }
        throw new Error('unsupported profile subcommand');
      case 'app-rule':
        if (a.sub === 'list') {
          return BIN + ' app-rule list';
        }
        if (a.sub === 'delete' && isPkg(a.pkg)) {
          return BIN + ' app-rule delete ' + shq(a.pkg);
        }
        if (a.sub === 'set' && (a.pkg === '*' || isPkg(a.pkg)) && a.rule) {
          return BIN + ' app-rule set ' + shq(a.pkg) + ' ' + shq(JSON.stringify(a.rule));
        }
        throw new Error('bad app-rule arguments');
      case 'thermal-curve': {
        var target = a.target || 'cpu';
        if (!/^(cpu|gpu|battery)$/.test(target)) {
          throw new Error('bad curve target');
        }
        var base = BIN + ' thermal-curve ' + (a.sub === 'set' ? 'set' : 'get') + ' ' + shq(target);
        if (a.sub === 'set') {
          base += ' ' + shq(JSON.stringify(a.value || {}));
        }
        return base;
      }
      case 'failsafe':
        return a.sub === 'set'
          ? BIN + ' failsafe set ' + shq(a.tier || 'standard')
          : BIN + ' failsafe get';
      case 'safe-mode':
        return BIN + ' safe-mode ' + (a.sub === 'clear' ? 'clear' : 'get');
      case 'reset-all':
        return BIN + ' reset-all --force';
      case 'log':
        if (a.sub === 'export') {
          if (!isAbsPath(a.dest)) {
            throw new Error('bad dest');
          }
          var parts = [BIN + ' log export --dest ' + shq(a.dest)];
          if (a.hours) {
            parts.push('--hours ' + Number(a.hours));
          }
          if (a.overwrite) {
            parts.push('--overwrite');
          }
          if (a.mkdir) {
            parts.push('--mkdir');
          }
          if (a.include_probe === true) {
            parts.push('--include-probe');
          }
          if (a.include_probe === false) {
            parts.push('--no-include-probe');
          }
          if (a.include_config === true) {
            parts.push('--include-config');
          }
          if (a.include_config === false) {
            parts.push('--no-include-config');
          }
          if (a.redact_pkg === true) {
            parts.push('--redact-pkg');
          }
          if (a.redact_pkg === false) {
            parts.push('--no-redact-pkg');
          }
          return parts.join(' ');
        }
        return BIN + ' log tail --lines ' + clamp(Number(a.lines) || 200, 1, 5000);
      case 'fs-list':
        if (!isAbsPath(a.dir)) {
          throw new Error('bad dir');
        }
        return BIN + ' fs-list --dir ' + shq(a.dir);
      case 'fs-mkdir':
        if (!isAbsPath(a.dir)) {
          throw new Error('bad dir');
        }
        return BIN + ' fs-mkdir --dir ' + shq(a.dir);
      case 'update':
        if (a.sub === 'check') {
          return BIN + ' update check';
        }
        if (a.sub === 'download') {
          return (
            BIN + ' update download --url ' +
            shq(a.url || '') +
            ' --sha256 ' +
            shq(a.sha256 || '')
          );
        }
        if (a.sub === 'install') {
          return (
            BIN + ' update install --zip ' +
            shq(a.zip || '') +
            (a.version_code ? ' --version-code ' + Number(a.version_code) : '') +
            (a.allow_downgrade ? ' --allow-downgrade' : '')
          );
        }
        return BIN + ' update status';
      case 'apply-plan':
        // 用 stdin 管線避開「前端沒有檔案 API」的問題；JSON 以 shq 跳脫。
        return (
          "printf '%s' " +
          shq(JSON.stringify(a || {})) +
          ' | hyper_tunerd apply-plan'
        );
      default:
        throw new Error('unknown command: ' + cmd);
    }
  }

  HCT.shq = shq;
  HCT.buildCommand = buildCommand;

  function timeoutFor(cmd, args) {
    if (cmd === 'update' && args && args.sub === 'download') {
      return 200000;
    }
    if (cmd === 'log' && args && args.sub === 'export') {
      return 120000;
    }
    if (cmd === 'probe') {
      return 20000;
    }
    return 8000;
  }

  /**
   * 執行後端指令，永遠 resolve 成 {ok, data, error}。
   * @param {string} cmd
   * @param {Object} args
   * @param {Object} options { timeoutMs }
   */
  HCT.exec = function (cmd, args, options) {
    var opts = options || {};
    if (state.mock) {
      return HCT.mock.dispatch(cmd, args || {});
    }
    var ksu = global.ksu;
    if (!ksu || typeof ksu.exec !== 'function') {
      return Promise.resolve({
        ok: false,
        error: baseError('E_INTERNAL', 'KsuWebUI 橋接不可用')
      });
    }
    var command;
    try {
      command = buildCommand(cmd, args || {});
    } catch (error) {
      if (global.console && console.warn) {
        console.warn('HCT.exec: bad arguments', cmd, error);
      }
      return Promise.resolve({
        ok: false,
        error: baseError('E_BAD_ARG', '參數不合法')
      });
    }

    var timeoutMs = opts.timeoutMs || timeoutFor(cmd, args);
    var callbackName = '__hct_cb_' + (++callbackSeq) + '_' + Date.now().toString(36);

    return new Promise(function (resolve) {
      var settled = false;
      var timer = global.setTimeout(function () {
        finish({
          ok: false,
          error: baseError('E_TIMEOUT', HCT.t('err.timeout'))
        });
      }, timeoutMs);

      function finish(value) {
        if (settled) {
          return;
        }
        settled = true;
        global.clearTimeout(timer);
        try {
          delete global[callbackName];
        } catch (error) {
          global[callbackName] = undefined;
        }
        resolve(value);
      }

      global[callbackName] = function (errno, stdout, stderr) {
        var text = String(stdout == null ? '' : stdout).trim();
        if (!text) {
          finish({
            ok: false,
            error: baseError(
              'E_INTERNAL',
              String(stderr || '').trim() || 'shell 執行失敗（errno=' + errno + '）'
            )
          });
          return;
        }
        var parsed;
        try {
          parsed = JSON.parse(text);
        } catch (error) {
          finish({
            ok: false,
            error: baseError('E_IPC_PROTOCOL', '後端輸出不是合法 JSON')
          });
          return;
        }
        if (!parsed || typeof parsed !== 'object' || typeof parsed.ok !== 'boolean') {
          finish({
            ok: false,
            error: baseError('E_IPC_PROTOCOL', '後端回應格式不正確')
          });
          return;
        }
        finish(parsed);
      };

      try {
        ksu.exec(command, '{}', callbackName);
      } catch (error) {
        finish({ ok: false, error: baseError('E_INTERNAL', String(error && error.message)) });
      }
    });
  };

  /** 同 exec，但失敗時 reject（頁面可直接 await）。 */
  HCT.call = function (cmd, args, options) {
    return HCT.exec(cmd, args, options).then(function (response) {
      if (response && response.ok) {
        return response.data;
      }
      var error = (response && response.error) || baseError('E_INTERNAL', '未知錯誤');
      var localized = HCT.errorText(error.code);
      var failure = new Error(localized || error.message || error.code);
      failure.code = error.code;
      failure.detail = error.detail;
      throw failure;
    });
  };

  // ── 模擬模式 ──────────────────────────────────────────────
  var mockState = null;

  function mockProfile() {
    return {
      schema_version: 2,
      updated_ms: nowMs(),
      ui: {
        lang: state.lang,
        glass_effect: true,
        nav_position: 'bottom',
        last_page: state.page,
        poll_interval_ms: 1000,
        reduce_motion: 'auto'
      },
      thermal: {
        mode: 'stock',
        poll_ms: 1000,
        bypass: { sconfig: null, disable_zones: true, stop_services: true, shadow_conf: false, ack_risk_ms: 0 }
      },
      failsafe: {
        tier: 'standard',
        cpu_temp_c: 92,
        gpu_temp_c: 92,
        battery_temp_c: 48,
        duration_s: 3,
        safe_freq_pct: 60,
        release_delta_c: 8,
        release_hold_s: 10,
        reentry_block_s: 60,
        escalate_delta_c: 3,
        escalate_window_s: 10
      },
      curves: {
        cpu: {
          enabled: true,
          hysteresis_c: 3,
          stages: [
            { temp_c: 45, freq_cap_pct: 100, per_cluster_pct: null },
            { temp_c: 55, freq_cap_pct: 85, per_cluster_pct: null },
            { temp_c: 65, freq_cap_pct: 70, per_cluster_pct: null },
            { temp_c: 75, freq_cap_pct: 55, per_cluster_pct: null }
          ]
        },
        gpu: {
          enabled: true,
          hysteresis_c: 3,
          stages: [
            { temp_c: 50, freq_cap_pct: 100 },
            { temp_c: 60, freq_cap_pct: 80 },
            { temp_c: 70, freq_cap_pct: 65 }
          ]
        },
        battery: {
          enabled: true,
          hysteresis_c: 2,
          stages: [
            { temp_c: 40, charge_current_ma: null, boost_disable: false },
            { temp_c: 44, charge_current_ma: 3000, boost_disable: false },
            { temp_c: 47, charge_current_ma: 1500, boost_disable: true }
          ]
        }
      },
      cpu: { clusters: [], cores: [] },
      gpu: { enabled: true, min_khz: null, max_khz: null, governor: null },
      antioverride: {
        layer1: { enabled: true, interval_ms: 200, dim_interval_ms: 1000, max_hits_per_10s: 50, backoff_s: 30 },
        layer2: { enabled: false },
        layer3: { enabled: false, nodes: [] }
      },
      scene: {
        enabled: true,
        detect_ms: 500,
        debounce_ms: 800,
        ignore_pkgs: ['com.android.systemui'],
        global: {
          pkg: '*',
          enabled: true,
          thermal_mode: null,
          cpu_clusters: [],
          gpu: null,
          affinity: { enabled: false, thread_rules: [] },
          disable_screen_off_scan: false
        },
        rules: []
      },
      affinity: {
        enabled: true,
        protect_system: true,
        restore_on_leave: true,
        scan_ms: 2000,
        max_procs: 64,
        max_threads_per_proc: 512
      },
      log: { level: 'info', max_bytes: 524288, rotate: 3 },
      update: { auto_check: true, interval_hours: 24, last_check_ms: 0, allow_downgrade: false },
      export: {
        dest: '/sdcard/Download/HyperThermal/',
        recent: [],
        hours: null,
        include_probe: true,
        include_config: false,
        redact_pkg: true
      },
      safety: { risk_ack_ms: 0, safe_mode_cleared_ms: 0 }
    };
  }

  function mockStatus(profile) {
    var cpuTemp = 41.2 + Math.sin(nowMs() / 9000) * 3.2;
    var gpuTemp = 39.8 + Math.cos(nowMs() / 11000) * 2.4;
    var batteryTemp = 33.5;
    return {
      sample_age_ms: 120,
      daemon: {
        running: true,
        uptime_s: Math.floor(nowMs() / 1000) % 100000,
        started_ms: nowMs() - 123456,
        version: '2.0.0',
        version_code: 20000,
        pid: 8123,
        mode_safe_boot: false,
        dry_run: false,
        degraded: []
      },
      thermal: {
        mode: profile.thermal.mode,
        profile_mode: profile.thermal.mode,
        failsafe_active: false,
        failsafe: {
          state: 'idle',
          reason: null,
          trigger_temp_c: null,
          triggered_ms: null,
          cooling_lock_remains_s: 0,
          bypass_block_remains_s: 0,
          escalated: false
        },
        bypass: { active: profile.thermal.mode === 'bypass', steps_applied: [] },
        curves: { cpu: { active_stage: 1 }, gpu: { active_stage: 0 }, battery: { active_stage: 0 } },
        zone_count: 42,
        valid_zone_count: 39,
        zones: [
          { id: 'thermal_zone0', type: 'cpu-0-0-usr', category: 'cpu_little', temp_c: cpuTemp - 2, valid: true, raw: 39000, unit: 'millicelsius' },
          { id: 'thermal_zone1', type: 'gpuss-0-usr', category: 'gpu', temp_c: gpuTemp, valid: true, raw: 39800, unit: 'millicelsius' },
          { id: 'thermal_zone2', type: 'cpu-4-0-usr', category: 'cpu_mid', temp_c: cpuTemp, valid: true, raw: 41200, unit: 'millicelsius' },
          { id: 'thermal_zone3', type: 'cpu-7-0-usr', category: 'cpu_prime', temp_c: cpuTemp + 1.4, valid: true, raw: 42600, unit: 'millicelsius' },
          { id: 'battery', type: 'battery', category: 'battery', temp_c: batteryTemp, valid: true, raw: 335, unit: 'decicelsius' }
        ]
      },
      cpu: {
        load_pct: 23.4,
        clusters: [
          {
            policy: 0,
            cpus: [0, 1, 2, 3],
            present: true,
            min_khz: 300000,
            max_khz: 2100000,
            cur_khz: 1200000,
            governor: 'sugov_ext',
            available_governors: ['sugov_ext', 'schedutil', 'performance', 'powersave'],
            available_freqs_khz: [2100000, 2000000, 1900000, 1800000, 1700000, 1600000, 1500000, 1400000, 1300000, 1200000, 1100000, 1000000, 900000, 800000, 700000, 600000, 500000, 400000, 300000]
          },
          {
            policy: 4,
            cpus: [4, 5, 6],
            present: true,
            min_khz: 400000,
            max_khz: 3000000,
            cur_khz: 1800000,
            governor: 'sugov_ext',
            available_governors: ['sugov_ext', 'schedutil', 'performance', 'powersave'],
            available_freqs_khz: [3000000, 2800000, 2600000, 2400000, 2200000, 2000000, 1800000, 1600000, 1400000, 1200000, 1000000, 800000, 600000, 400000]
          },
          {
            policy: 7,
            cpus: [7],
            present: true,
            min_khz: 1000000,
            max_khz: 3250000,
            cur_khz: 2100000,
            governor: 'sugov_ext',
            available_governors: ['sugov_ext', 'schedutil', 'performance', 'powersave'],
            available_freqs_khz: [3250000, 3200000, 3000000, 2800000, 2600000, 2400000, 2200000, 2000000, 1800000, 1600000, 1400000, 1200000, 1000000]
          }
        ],
        cores: [0, 1, 2, 3, 4, 5, 6, 7].map(function (id) {
          return {
            id: id,
            online: true,
            cur_khz: id < 4 ? 1200000 : id < 7 ? 1800000 : 2100000,
            load_pct: id === 7 ? 3.1 : 8.7,
            cluster: id < 4 ? 0 : id < 7 ? 4 : 7,
            protected: id === 0
          };
        })
      },
      gpu: {
        available: true,
        backend: 'qualcomm_kgsl',
        cur_khz: 680000,
        min_khz: 220000,
        max_khz: 1200000,
        load_pct: 12,
        governor: 'msm-adreno-tz',
        temp_c: gpuTemp
      },
      battery: {
        temp_c: batteryTemp,
        voltage_mv: 4312,
        current_ma: -412,
        power_w: -1.78,
        status: 'Discharging',
        level_pct: 68,
        sign_calibrated: true
      },
      scene: {
        foreground_pkg: 'com.miui.home',
        active_profile: '*',
        pending_pkg: null,
        debounce_remaining_ms: 0,
        locked_nodes_count: 6,
        override_hits: 14,
        override_hits_last_10s: 0,
        backoff_until_ms: 0
      },
      screen_on: true,
      limits: { cpu_temp_c: 92, gpu_temp_c: 92, battery_temp_c: 48, failsafe_tier: 'standard', safe_freq_pct: 60 },
      snapshot: { nodes: 6, services: 0, mounts: 0, affinities: 0, last_restore_ok: true }
    };
  }

  function mockWait(value, ms) {
    return new Promise(function (resolve) {
      global.setTimeout(function () {
        resolve(value);
      }, ms || 160);
    });
  }

  function ensureMock() {
    if (!mockState) {
      var profile = mockProfile();
      mockState = { profile: profile, status: mockStatus(profile), probe: null };
    }
    return mockState;
  }

  HCT.mock = {
    dispatch: function (cmd, args) {
      var model = ensureMock();
      var a = args || {};
      var ok = function (data) {
        return mockWait({ ok: true, schema_version: SCHEMA_VERSION, ts_ms: nowMs(), data: data }, 140 + Math.random() * 220);
      };
      var fail = function (code, message) {
        return mockWait({ ok: false, schema_version: SCHEMA_VERSION, ts_ms: nowMs(), error: baseError(code, message) }, 120);
      };
      switch (cmd) {
        case 'version':
          return ok({ version: '2.0.0', version_code: 20000, schema_version: 2, build_target: 'aarch64', git_commit: '' });
        case 'status':
          model.status = mockStatus(model.profile);
          model.status.thermal.mode = model.profile.thermal.mode;
          model.status.daemon.mode_safe_boot = false;
          return ok(JSON.parse(JSON.stringify(model.status)));
        case 'probe':
          if (!model.probe) {
            model.probe = {
              generated_ms: nowMs(),
              probe_mode: a.deep ? 'deep' : 'shallow',
              duration_ms: 42,
              kind: 'qualcomm',
              platform: {
                soc_manufacturer: 'Qualcomm',
                board_platform: 'sm8650',
                hardware: 'qcom',
                device_model: 'Mock Phone',
                device_code: 'mock',
                kernel_release: '6.1.0-mock',
                android_sdk: 35,
                android_release: '15',
                hyperos_version: '2.0',
                selinux_mode: 'enforcing',
                mount_ns_global: true,
                root_provider: 'kernelsu',
                fingerprint: 'mock/fingerprint'
              },
              cpu: {
                nr_cpus: 8,
                clusters: model.status.cpu.clusters,
                cores: model.status.cpu.cores.map(function (core) {
                  return { id: core.id, present: true, online: core.online };
                })
              },
              gpu: {
                available: true,
                backend: 'qualcomm_kgsl',
                reason: null,
                freqs_khz: [1200000, 900000, 680000, 220000],
                cur_khz: 680000,
                governor: 'msm-adreno-tz',
                load_supported: true,
                nodes: {}
              },
              thermal: { zone_count: 42, zones: model.status.thermal.zones, thermal_message: { present: false, path: '', current: null, sconfig_writable: false, values: [] } },
              battery: { present: true, path: '/sys/class/power_supply/battery', temp_c: 33.5, unit_detected: 'decicelsius', current_ma: -412, voltage_mv: 4312, status: 'Discharging', capacity_pct: 68, charge_current_max_ma: 3000, charge_current_writable: true },
              screen: { detect: 'backlight', path: '/sys/class/backlight/panel0/brightness', on: true },
              cpuset: { top_app_path: '/dev/cpuset/top-app/cgroup.procs', exists: true, cgroup_version: 1, oom_adj_readable: true },
              services: { running: ['mi_thermald'], known_thermal: ['mi_thermald'], can_ctl_stop: true, scanning_notes: [] },
              nodes: [],
              warnings: []
            };
          }
          return ok(JSON.parse(JSON.stringify(model.probe)));
        case 'profile':
          if (a.sub === 'list') {
            return ok({ presets: [{ name: 'balanced', updated_ms: 0, is_current: false }], count: 1 });
          }
          if (a.sub === 'apply') {
            return ok({ applied: true, mode: model.profile.thermal.mode });
          }
          return ok({ name: a.name || 'current', profile: JSON.parse(JSON.stringify(model.profile)) });
        case 'thermal-curve':
          if (a.sub === 'set') {
            if (!model.profile.curves[a.target]) {
              return fail('E_BAD_ARG', 'bad target');
            }
            model.profile.curves[a.target] = a.value;
            return ok({ target: a.target, validated: true, warnings: 0, active_stage: 0 });
          }
          return ok(
            Object.assign({ target: a.target, active_stage: 0 }, model.profile.curves[a.target])
          );
        case 'failsafe':
          if (a.sub === 'set') {
            if (!/^(standard|conservative)$/.test(a.tier || '')) {
              return fail('E_BAD_ARG', 'bad tier');
            }
            model.profile.failsafe.tier = a.tier;
          }
          return ok({
            tier: model.profile.failsafe.tier,
            thresholds: model.status.limits,
            state: 'idle',
            cooling_lock_remains_s: 0,
            bypass_block_remains_s: 0,
            last_trigger_ms: 0
          });
        case 'set-temp-mode':
          if (!/^(stock|custom|bypass)$/.test(a.mode || '')) {
            return fail('E_BAD_ARG', 'bad mode');
          }
          if (a.mode === 'bypass' && !a.ack) {
            return fail('E_RISK_NOT_ACK', HCT.t('err.risk'));
          }
          model.profile.thermal.mode = a.mode;
          return ok({ mode: a.mode, previous_mode: 'stock', steps: [], rollback_performed: false, verified: a.mode });
        case 'lock-cpu':
          return ok({ policy: a.policy, applied: { min_khz: a.min_khz, max_khz: a.max_khz, governor: a.governor }, writes: [] });
        case 'lock-gpu':
          return ok({ applied: { min_khz: a.min_khz, max_khz: a.max_khz, governor: a.governor || null }, backend: 'qualcomm_kgsl' });
        case 'set-core-online':
          if (Number(a.cpu) === 0 && !a.online) {
            return fail('E_CORE_PROTECTED', HCT.t('err.core_protected'));
          }
          return ok({ cpu: a.cpu, requested_online: !!a.online, verified_online: !!a.online, total_online: 8, writes: 1 });
        case 'app-rule':
          if (a.sub === 'list') {
            return ok({ global: model.profile.scene.global, rules: model.profile.scene.rules, count: model.profile.scene.rules.length });
          }
          if (a.sub === 'delete') {
            model.profile.scene.rules = model.profile.scene.rules.filter(function (rule) {
              return rule.pkg !== a.pkg;
            });
            return ok({ pkg: a.pkg, total_rules: model.profile.scene.rules.length });
          }
          return ok({ pkg: a.pkg, total_rules: 1, warnings: 0 });
        case 'safe-mode':
          return a.sub === 'clear'
            ? ok({ safe_mode: false, effective_after_restart: false, note: 'ok' })
            : ok({ forced: false, safe_mode: false, reason: null, since_ms: null, boot_guard_count: 0, can_clear: false });
        case 'reset-all':
          return ok({ restored: [], failures: [], ok: true, duration_ms: 120 });
        case 'log':
          if (a.sub === 'export') {
            return ok({ path: String(a.dest || '/sdcard/Download/HyperThermal/') + 'hyper_tunerd_log_mock.txt', bytes: 182344, lines: 2210, redacted: a.redact_pkg !== false, warnings: [] });
          }
          return ok({ lines: ['1765520000123 INFO  daemon  start pid=8123 version=2.0.0'], total_lines: 1 });
        case 'fs-list':
          return ok({ dir: a.dir, parent: '/sdcard', readable: true, writable: true, dirs: [{ name: 'Download', path: '/sdcard/Download', readable: true, writable: true }], truncated: false, hidden_skipped: 0 });
        case 'fs-mkdir':
          return ok({ path: a.dir, created: true });
        case 'update':
          if (a.sub === 'download') {
            return fail('E_NOT_SUPPORTED', '模擬模式不執行下載');
          }
          if (a.sub === 'install') {
            return fail('E_NOT_SUPPORTED', '模擬模式不執行安裝');
          }
          return ok({ current_version: '2.0.0', current_version_code: 20000, repo_owner: 'hx358273-a11y', repo_name: 'Xiaomi-s-customized-temperature-control-and-CPU-tuning-module', backend: { curl: true, wget: false, installer: null }, last_check_ms: 0, downloaded_zip: null, network_allowed: true });
        case 'apply-plan':
          if (a.patch) {
            model.profile = Object.assign({}, model.profile, a.patch);
          }
          return ok({ dry_run: !!a.dry_run, plan: { ops: [], warnings: [] }, applied: [], rolled_back: [], profile_updated_ms: nowMs() });
        default:
          return fail('E_NOT_SUPPORTED', '模擬模式不支援：' + cmd);
      }
    }
  };

  // ── 格式化 ────────────────────────────────────────────────
  HCT.fmt = {
    temp: function (value) {
      return typeof value === 'number' && isFinite(value) ? value.toFixed(1) + '°C' : '—';
    },
    freq: function (khz) {
      if (typeof khz !== 'number' || !isFinite(khz) || khz <= 0) {
        return '—';
      }
      if (khz >= 1000000) {
        return (khz / 1000000).toFixed(2) + ' GHz';
      }
      return Math.round(khz / 1000) + ' MHz';
    },
    pct: function (value) {
      return typeof value === 'number' && isFinite(value) ? value.toFixed(0) + '%' : '—';
    },
    power: function (value) {
      return typeof value === 'number' && isFinite(value) ? value.toFixed(2) + ' W' : '—';
    },
    current: function (ma) {
      if (typeof ma !== 'number' || !isFinite(ma)) {
        return '—';
      }
      return (ma / 1000).toFixed(2) + ' A';
    },
    bytes: function (bytes) {
      if (typeof bytes !== 'number' || !isFinite(bytes)) {
        return '—';
      }
      if (bytes < 1024) {
        return bytes + ' B';
      }
      if (bytes < 1024 * 1024) {
        return (bytes / 1024).toFixed(1) + ' KB';
      }
      return (bytes / (1024 * 1024)).toFixed(2) + ' MB';
    },
    duration: function (ms) {
      if (typeof ms !== 'number' || !isFinite(ms) || ms < 0) {
        return '—';
      }
      var seconds = Math.floor(ms / 1000);
      if (seconds < 60) {
        return seconds + 's';
      }
      var minutes = Math.floor(seconds / 60);
      if (minutes < 60) {
        return minutes + 'm ' + (seconds % 60) + 's';
      }
      return Math.floor(minutes / 60) + 'h ' + (minutes % 60) + 'm';
    },
    ago: function (ms) {
      if (!ms) {
        return HCT.t('common.not_set');
      }
      var delta = Math.max(0, nowMs() - ms);
      if (delta < 60000) {
        return Math.floor(delta / 1000) + 's';
      }
      if (delta < 3600000) {
        return Math.floor(delta / 60000) + 'm';
      }
      return Math.floor(delta / 3600000) + 'h';
    },
    tempClass: function (celsius) {
      if (typeof celsius !== 'number' || !isFinite(celsius)) {
        return 'temp-unknown';
      }
      if (celsius >= 50) {
        return 'temp-critical';
      }
      if (celsius >= 45) {
        return 'temp-high';
      }
      if (celsius >= 40) {
        return 'temp-warm';
      }
      return 'temp-cool';
    }
  };

  // ── Toast / 對話框 ───────────────────────────────────────
  function container(id) {
    var node = document.getElementById(id);
    if (!node) {
      node = document.createElement('div');
      node.id = id;
      document.body.appendChild(node);
    }
    return node;
  }

  HCT.toast = function (message, kind) {
    var root = container('toast-root');
    var item = document.createElement('div');
    item.className = 'toast toast-' + (kind || 'info');
    item.setAttribute('role', 'status');
    item.textContent = String(message == null ? '' : message);
    root.appendChild(item);
    global.setTimeout(function () {
      item.classList.add('toast-leave');
      global.setTimeout(function () {
        if (item.parentNode) {
          item.parentNode.removeChild(item);
        }
      }, 220);
    }, 2600);
  };

  /**
   * 顯示對話框；回傳 Promise，resolve 被點擊的 action.value（取消則 null）。
   * actions: [{label, value, kind:'primary'|'danger'|'ghost'}]
   */
  HCT.dialog = function (options) {
    var opts = options || {};
    return new Promise(function (resolve) {
      var root = container('dialog-root');
      var overlay = document.createElement('div');
      overlay.className = 'dialog-overlay';
      overlay.setAttribute('role', 'presentation');

      var panel = document.createElement('div');
      panel.className = 'dialog';
      panel.setAttribute('role', 'dialog');
      panel.setAttribute('aria-modal', 'true');

      var title = document.createElement('h2');
      title.className = 'dialog-title';
      title.textContent = String(opts.title || '');
      panel.appendChild(title);

      if (opts.body) {
        var body = document.createElement('p');
        body.className = 'dialog-body';
        body.textContent = String(opts.body);
        panel.appendChild(body);
      }

      if (opts.input) {
        var field = document.createElement('input');
        field.className = 'dialog-input';
        field.type = 'text';
        field.setAttribute('placeholder', String(opts.input.placeholder || ''));
        panel.appendChild(field);
      }

      var actions = document.createElement('div');
      actions.className = 'dialog-actions';
      var closed = false;

      function close(value) {
        if (closed) {
          return;
        }
        closed = true;
        try {
          delete document.onkeydown;
        } catch (error) {
          document.onkeydown = null;
        }
        if (overlay.parentNode) {
          overlay.parentNode.removeChild(overlay);
        }
        resolve(value);
      }

      (opts.actions || [{ label: HCT.t('common.cancel'), value: null, kind: 'ghost' }]).forEach(
        function (action) {
          var button = document.createElement('button');
          button.type = 'button';
          button.className = 'btn btn-' + (action.kind || 'ghost');
          button.textContent = String(action.label || '');
          button.addEventListener('click', function () {
            if (opts.requireInput && action.value !== null) {
              var typed = panel.querySelector('.dialog-input');
              if (typed && typed.value !== opts.requireInput) {
                typed.classList.add('invalid');
                return;
              }
            }
            close(action.value);
          });
          actions.appendChild(button);
        }
      );
      panel.appendChild(actions);
      overlay.appendChild(panel);
      root.appendChild(overlay);

      document.onkeydown = function (event) {
        if (event.key === 'Escape') {
          close(null);
        }
      };

      global.setTimeout(function () {
        var first = panel.querySelector('.btn-primary, .btn-danger, .btn-ghost');
        if (first && first.focus) {
          first.focus();
        }
      }, 30);
    });
  };

  HCT.confirm = function (title, body) {
    return HCT.dialog({
      title: title,
      body: body,
      actions: [
        { label: HCT.t('common.cancel'), value: null, kind: 'ghost' },
        { label: HCT.t('common.confirm'), value: true, kind: 'primary' }
      ]
    });
  };

  // ── 忙碌鎖 ────────────────────────────────────────────────
  HCT.busy = function (key, task) {
    if (state.busy[key]) {
      return Promise.resolve(null);
    }
    state.busy[key] = true;
    HCT.emit('busy', { key: key, busy: true });
    return Promise.resolve()
      .then(task)
      .then(function (result) {
        state.busy[key] = false;
        HCT.emit('busy', { key: key, busy: false });
        return result;
      })
      .catch(function (error) {
        state.busy[key] = false;
        HCT.emit('busy', { key: key, busy: false });
        throw error;
      });
  };

  // ── 資料刷新 ─────────────────────────────────────────────
  HCT.refreshStatus = function () {
    return HCT.exec('status').then(function (response) {
      if (response.ok && response.data) {
        state.status = response.data;
        state.connected = true;
        state.lastError = null;
        HCT.emit('status', response.data);
      } else {
        state.connected = false;
        state.lastError = response.error || baseError('E_INTERNAL', 'status failed');
        HCT.emit('offline', state.lastError);
      }
      return state.status;
    });
  };

  HCT.refreshProfile = function () {
    return HCT.exec('profile', { sub: 'get' }).then(function (response) {
      if (response.ok && response.data && response.data.profile) {
        state.profile = response.data.profile;
        if (state.profile.ui && LANGS.indexOf(state.profile.ui.lang) >= 0) {
          state.lang = state.profile.ui.lang;
          document.documentElement.lang = state.lang;
          HCT.applyI18n();
        }
        HCT.emit('profile', state.profile);
      }
      return state.profile;
    });
  };

  var probePromise = null;

  HCT.ensureProbe = function () {
    if (state.probe) {
      return Promise.resolve(state.probe);
    }
    if (probePromise) {
      return probePromise;
    }
    probePromise = HCT.call('probe')
      .then(function (data) {
        state.probe = data;
        HCT.emit('probe', data);
        return data;
      })
      .catch(function (error) {
        probePromise = null;
        throw error;
      });
    return probePromise;
  };

  HCT.applyPlan = function (patch, dryRun) {
    return HCT.call('apply-plan', { patch: patch, dry_run: !!dryRun });
  };

  // ── 輪詢器（可見性 + 退避）────────────────────────────────
  function Poller(interval, task) {
    this.interval = interval;
    this.task = task;
    this.timer = 0;
    this.failures = 0;
    this.running = false;
  }

  Poller.prototype.start = function () {
    if (this.running) {
      return;
    }
    this.running = true;
    this.loop();
  };

  Poller.prototype.stop = function () {
    this.running = false;
    if (this.timer) {
      global.clearTimeout(this.timer);
      this.timer = 0;
    }
  };

  Poller.prototype.setInterval = function (interval) {
    this.interval = interval;
  };

  Poller.prototype.loop = function () {
    var self = this;
    if (!self.running) {
      return;
    }
    if (document.visibilityState === 'hidden') {
      self.timer = global.setTimeout(function () {
        self.loop();
      }, 1000);
      return;
    }
    Promise.resolve()
      .then(function () {
        return self.task();
      })
      .then(function () {
        self.failures = 0;
      })
      .catch(function () {
        self.failures += 1;
      })
      .then(function () {
        var delay = self.interval;
        if (self.failures > 0) {
          delay = Math.min(self.interval * Math.pow(2, Math.min(self.failures, 4)), 15000);
        }
        self.timer = global.setTimeout(function () {
          self.loop();
        }, delay);
      });
  };

  HCT.createPoller = function (interval, task) {
    return new Poller(interval, task);
  };

  // ── 頁面模組註冊 ─────────────────────────────────────────
  var pages = [];
  HCT.pages = {
    register: function (index, module) {
      pages[index] = module || {};
    },
    get: function (index) {
      return pages[index] || null;
    },
    start: function (index) {
      var module = pages[index];
      if (module && typeof module.start === 'function') {
        try {
          module.start();
        } catch (error) {
          if (global.console && console.warn) {
            console.warn('page start failed', index, error);
          }
        }
      }
    },
    stop: function (index) {
      var module = pages[index];
      if (module && typeof module.stop === 'function') {
        try {
          module.stop();
        } catch (error) {
          if (global.console && console.warn) {
            console.warn('page stop failed', index, error);
          }
        }
      }
    },
    render: function (index) {
      var module = pages[index];
      if (module && typeof module.render === 'function') {
        try {
          module.render();
        } catch (error) {
          if (global.console && console.warn) {
            console.warn('page render failed', index, error);
          }
        }
      }
    }
  };

  // ── 頂部狀態膠囊 ─────────────────────────────────────────
  // ── 強制重啟守護進程 ─────────────────────────────────────
  var DAEMON_RESTART_COMMAND =
    '(' +
    'pkill -9 -x hyper_tunerd 2>/dev/null || killall -9 hyper_tunerd 2>/dev/null || true; ' +
    'sleep 1; ' +
    'rm -f /data/adb/hyper_core_tuner/run/tunerd.pid ' +
    '/data/adb/hyper_core_tuner/run/tunerd.sock ' +
    '/data/adb/hyper_core_tuner/run/tunerd.lock; ' +
    'rm -f /data/adb/hyper_core_tuner/state/safe_mode ' +
    '/data/adb/hyper_core_tuner/state/boot_guard; ' +
    '/data/adb/modules/hyper_core_tuner/service.sh --now; ' +
    ') >/dev/null 2>&1; true';

  /** 執行原始 shell（root），回傳 {ok, errno, stdout, stderr}。 */
  HCT.sh = function (command, timeoutMs) {
    if (state.mock) {
      return new Promise(function (resolve) {
        global.setTimeout(function () {
          resolve({ ok: true, errno: 0, stdout: '', stderr: '' });
        }, 300);
      });
    }
    var ksu = global.ksu;
    if (!ksu || typeof ksu.exec !== 'function') {
      return Promise.resolve({
        ok: false,
        errno: -1,
        stderr: HCT.t('err.daemon_down')
      });
    }
    var callbackName = '__hct_sh_' + (++callbackSeq) + '_' + Date.now().toString(36);
    return new Promise(function (resolve) {
      var settled = false;
      var timer = global.setTimeout(function () {
        finish({ ok: false, errno: -1, stderr: HCT.t('err.timeout') });
      }, timeoutMs || 20000);
      function finish(value) {
        if (settled) {
          return;
        }
        settled = true;
        global.clearTimeout(timer);
        try {
          delete global[callbackName];
        } catch (error) {
          global[callbackName] = undefined;
        }
        resolve(value);
      }
      global[callbackName] = function (errno, stdout, stderr) {
        finish({
          ok: Number(errno) === 0,
          errno: Number(errno),
          stdout: String(stdout == null ? '' : stdout),
          stderr: String(stderr == null ? '' : stderr)
        });
      };
      try {
        ksu.exec(command, '{}', callbackName);
      } catch (error) {
        finish({ ok: false, errno: -1, stderr: String(error && error.message) });
      }
    });
  };

  /** 強制重啟 daemon，等約 2 秒後重新抓 status/profile。 */
  HCT.restartDaemon = function () {
    return HCT.busy('restart-daemon', function () {
      return HCT.sh(DAEMON_RESTART_COMMAND, 25000)
        .then(function (result) {
          if (!result.ok) {
            throw new Error(result.stderr || HCT.t('err.daemon_down'));
          }
          return new Promise(function (resolve) {
            global.setTimeout(resolve, 1600);
          });
        })
        .then(function () {
          return HCT.refreshStatus();
        })
        .then(function () {
          return HCT.refreshProfile();
        })
        .then(function () {
          if (state.connected) {
            HCT.toast(HCT.t('common.success'), 'success');
          } else {
            HCT.toast(HCT.t('err.daemon_down'), 'error');
          }
          HCT.emit('daemon-restarted');
          return state.status;
        });
    });
  };

  /** 給按鈕用的包裝：切換「正在重啟守護進程...」並防連點。 */
  HCT.restartDaemonUI = function (button) {
    if (!button || button.disabled) {
      return Promise.resolve();
    }
    var original = button.textContent;
    button.disabled = true;
    button.textContent = HCT.t('p4.restarting');
    return HCT.restartDaemon()
      .catch(function (error) {
        HCT.toast((error && error.message) || HCT.t('err.daemon_down'), 'error');
      })
      .then(function () {
        button.disabled = false;
        button.textContent = original;
      });
  };

  function renderMiniStatus() {
    var status = state.status;
    var modeNode = document.getElementById('mini-mode');
    var failsafeNode = document.getElementById('mini-failsafe');
    var safeNode = document.getElementById('mini-safe');
    var connNode = document.getElementById('conn-badge');
    var banner = document.getElementById('daemon-banner');
    var bannerText = document.getElementById('daemon-banner-text');
    var bannerButton = document.getElementById('daemon-banner-restart');
    var safe = !!(status && status.daemon && status.daemon.mode_safe_boot);
    var bannerShow = !state.connected || safe;
    if (banner) {
      banner.hidden = !bannerShow;
      document.body.classList.toggle('has-daemon-banner', bannerShow);
      if (bannerShow) {
        if (bannerText) {
          bannerText.textContent = HCT.t(safe ? 'err.safe_mode' : 'err.daemon_down');
        }
        if (bannerButton) {
          if (state.busy['restart-daemon']) {
            bannerButton.textContent = HCT.t('p4.restarting');
            bannerButton.disabled = true;
          } else {
            bannerButton.textContent = HCT.t('p4.restart_daemon');
            bannerButton.disabled = false;
          }
        }
      }
    }
    if (!status) {
      return;
    }
    if (modeNode) {
      modeNode.textContent = status.thermal ? status.thermal.mode : '—';
      modeNode.setAttribute('data-mode', status.thermal ? status.thermal.mode : '');
    }
    if (failsafeNode) {
      var failsafe = status.thermal && status.thermal.failsafe ? status.thermal.failsafe : null;
      var active = !!(status.thermal && status.thermal.failsafe_active);
      failsafeNode.hidden = !active;
      failsafeNode.textContent = active ? HCT.t('p3.triggered') : '';
      failsafeNode.classList.toggle('is-alert', active);
      failsafeNode.title = failsafe ? String(failsafe.state || '') : '';
    }
    if (safeNode) {
      var safe = !!(status.daemon && status.daemon.mode_safe_boot);
      safeNode.hidden = !safe;
      safeNode.textContent = HCT.t('err.safe_mode');
    }
    if (connNode) {
      connNode.hidden = state.connected;
      connNode.textContent = HCT.t('err.daemon_down');
    }
  }

  // ── 初始化 ────────────────────────────────────────────────
  HCT.init = function (options) {
    var opts = options || {};
    document.documentElement.lang = state.lang;
    HCT.applyI18n();

    if (state.mock) {
      var badge = document.getElementById('mock-badge');
      if (badge) {
        badge.hidden = false;
        badge.textContent = HCT.t('sim.badge');
      }
    }

    var bannerRestart = document.getElementById('daemon-banner-restart');
    if (bannerRestart) {
      bannerRestart.addEventListener('click', function () {
        HCT.restartDaemonUI(bannerRestart);
      });
    }

    state.page = clamp(Number(prefs.get(PAGE_KEY, '0')) || 0, 0, 3);

    if (global.HCT && HCT.nav) {
      HCT.navController = HCT.nav.mount({
        pager: '#pager',
        labels: navLabels,
        initialPage: state.page,
        vibrate: true,
        onPageChanged: function (page) {
          var previous = state.page;
          if (previous !== page) {
            HCT.pages.stop(previous);
          }
          state.page = page;
          prefs.set(PAGE_KEY, page);
          HCT.pages.render(page);
          HCT.pages.start(page);
          HCT.emit('page', page);
          restartPagePolling();
        }
      });
      HCT.setNavPosition(
        state.profile && state.profile.ui ? state.profile.ui.nav_position : 'bottom'
      );
    }

    var hint = document.getElementById('swipe-hint');
    if (hint) {
      if (prefs.get(HINT_KEY, '') === '1') {
        hint.hidden = true;
      } else {
        hint.hidden = false;
        hint.addEventListener('pointerdown', function () {
          hint.hidden = true;
          prefs.set(HINT_KEY, '1');
        });
        global.setTimeout(function () {
          hint.hidden = true;
          prefs.set(HINT_KEY, '1');
        }, 6000);
      }
    }

    // 首次載入：先 status（快），再 profile（頁面需要完整設定）。
    HCT.refreshStatus().then(function () {
      renderMiniStatus();
      return HCT.refreshProfile();
    }).then(function () {
      renderMiniStatus();
      if (!state.profile) {
        HCT.toast(HCT.t('err.daemon_down'), 'error');
      }
      HCT.emit('ready');
      HCT.pages.render(state.page);
      HCT.pages.start(state.page);
      restartPagePolling();
    }).catch(function (error) {
      if (global.console && console.warn) {
        console.warn('HCT.init failed', error);
      }
    });

    document.addEventListener('visibilitychange', function () {
      restartPagePolling();
    });

    HCT.on('status', renderMiniStatus);
  };

  /** 設定導航位置；同時調整頁面預留空間（body.nav-top）。 */
  HCT.setNavPosition = function (position) {
    var pos = position === 'top' ? 'top' : 'bottom';
    if (HCT.navController && HCT.navController.setPosition) {
      HCT.navController.setPosition(pos);
    }
    document.body.classList.toggle('nav-top', pos === 'top');
  };

  var pagePoller = null;

  function restartPagePolling() {
    if (!pagePoller) {
      pagePoller = HCT.createPoller(1000, function () {
        return HCT.refreshStatus();
      });
    }
    var interval = 1000;
    if (state.profile && state.profile.ui && Number(state.profile.ui.poll_interval_ms)) {
      interval = Number(state.profile.ui.poll_interval_ms);
    }
    if (state.page !== 0) {
      interval = Math.max(interval, 3000);
    }
    pagePoller.setInterval(interval);
    pagePoller.start();
  }

  HCT.renderMiniStatus = renderMiniStatus;
})(typeof window !== 'undefined' ? window : this);
