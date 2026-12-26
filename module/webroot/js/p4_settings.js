/*
 * p4_settings.js — 第 4 頁：關於與設定（Phase C3d）
 *
 * 契約 §6.4【第 4 頁】、§6.6、§6.7：
 *  - 作者資訊一律讀 webroot/about.json（程式不得內建作者）；空白顯示「未設定」；
 *  - 語言／玻璃特效／導航位置／減少動態／輪詢間隔 → 寫入 profile.ui；
 *  - 日誌檢視、匯出日誌（目錄選擇器 + 選項 + 結果）；
 *  - 檢查更新（GitHub Releases 的 update.json）→ 下載（sha256）→ 安裝（ksud/apd）；
 *  - 一鍵緊急還原（需輸入 RESET）、設定備份匯出/匯入、複製 probe 報告。
 */
(function (global) {
  'use strict';

  var HCT = global.HCT;
  if (!HCT || !HCT.pages) {
    return;
  }

  var REPO_OWNER = 'hx358273-a11y';
  var REPO_NAME = 'Xiaomi-s-customized-temperature-control-and-CPU-tuning-module';
  var UPDATE_JSON = 'https://github.com/' + REPO_OWNER + '/' + REPO_NAME + '/releases/latest/download/update.json';
  var RELEASE_PAGE = 'https://github.com/' + REPO_OWNER + '/' + REPO_NAME + '/releases/latest';

  var built = false;
  var refs = null;
  var aboutData = null;
  var updateInfo = null;

  function el(tag, className) {
    var node = document.createElement(tag);
    if (className) {
      node.className = className;
    }
    return node;
  }

  function clear(node) {
    while (node.firstChild) {
      node.removeChild(node.firstChild);
    }
  }

  function clone(value) {
    return JSON.parse(JSON.stringify(value));
  }

  function row(labelText, valueNode) {
    var wrap = el('div', 'row');
    var label = el('span', 'label');
    label.textContent = labelText;
    wrap.appendChild(label);
    wrap.appendChild(valueNode);
    return wrap;
  }

  function textValue(text, mono) {
    var node = el('span', mono ? 'mono' : '');
    node.textContent = text == null || text === '' ? HCT.t('common.not_set') : String(text);
    return node;
  }

  // ── 通用表單面板 ─────────────────────────────────────────
  function openSheet(titleText, saveLabel, buildBody, onSave) {
    var overlay = el('div', 'dialog-overlay');
    var panel = el('div', 'dialog sheet-dialog');
    var title = el('h2', 'dialog-title');
    title.textContent = titleText;
    panel.appendChild(title);
    var body = el('div', 'sheet-body');
    buildBody(body);
    panel.appendChild(body);
    var actions = el('div', 'dialog-actions');
    var cancel = el('button', 'btn btn-ghost');
    cancel.type = 'button';
    cancel.textContent = HCT.t('common.cancel');
    var save = el('button', 'btn btn-primary');
    save.type = 'button';
    save.textContent = saveLabel;
    actions.appendChild(cancel);
    actions.appendChild(save);
    panel.appendChild(actions);
    overlay.appendChild(panel);
    document.body.appendChild(overlay);

    function close() {
      if (overlay.parentNode) {
        overlay.parentNode.removeChild(overlay);
      }
      document.onkeydown = null;
    }
    cancel.addEventListener('click', close);
    document.onkeydown = function (event) {
      if (event.key === 'Escape') {
        close();
      }
    };
    save.addEventListener('click', function () {
      save.disabled = true;
      Promise.resolve()
        .then(function () {
          return onSave();
        })
        .then(function () {
          save.disabled = false;
          close();
        })
        .catch(function (error) {
          save.disabled = false;
          HCT.toast(error.message || HCT.t('common.failed'), 'error');
        });
    });
    return close;
  }

  function copyText(text) {
    if (global.navigator && global.navigator.clipboard) {
      return global.navigator.clipboard
        .writeText(text)
        .then(function () {
          HCT.toast(HCT.t('common.copied'), 'success');
        })
        .catch(function () {
          showText(HCT.t('common.copy'), text);
        });
    }
    showText(HCT.t('common.copy'), text);
    return Promise.resolve();
  }

  function showText(titleText, text) {
    openSheet(
      titleText,
      HCT.t('common.copy'),
      function (body) {
        var area = document.createElement('textarea');
        area.className = 'rule-json';
        area.rows = 14;
        area.readOnly = true;
        area.value = text;
        body.appendChild(area);
        area.addEventListener('focus', function () {
          area.select();
        });
      },
      function () {
        return copyText(text);
      }
    );
  }

  // ── 關於 ─────────────────────────────────────────────────
  function loadAbout() {
    if (aboutData) {
      return Promise.resolve(aboutData);
    }
    if (typeof global.fetch !== 'function') {
      return Promise.resolve(null);
    }
    return global
      .fetch('about.json', { cache: 'no-store' })
      .then(function (response) {
        if (!response.ok) {
          return null;
        }
        return response.json();
      })
      .then(function (data) {
        aboutData = data || {};
        return aboutData;
      })
      .catch(function () {
        aboutData = {};
        return aboutData;
      });
  }

  function buildAboutCard() {
    var card = el('article', 'card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p4.about');
    head.appendChild(title);
    card.appendChild(head);

    var status = HCT.state.status || {};
    var daemon = status.daemon || {};
    var rows = el('div', 'about-rows');
    refs.about = {
      author: textValue('', false),
      contact: textValue('', false),
      project: textValue('', true),
      description: textValue('', false),
      credits: textValue('', false),
      version: textValue(
        daemon.version ? daemon.version + ' (' + daemon.version_code + ')' : '',
        true
      ),
      schema: textValue('2', true)
    };
    rows.appendChild(row(HCT.t('p4.author'), refs.about.author));
    rows.appendChild(row(HCT.t('p4.contact'), refs.about.contact));
    rows.appendChild(row(HCT.t('p4.project'), refs.about.project));
    rows.appendChild(row(HCT.t('p4.version'), refs.about.version));
    rows.appendChild(row(HCT.t('p4.schema'), refs.about.schema));
    var descRow = el('div', 'field');
    var descLabel = el('span', 'label');
    descLabel.textContent = HCT.t('p4.description');
    descRow.appendChild(descLabel);
    descRow.appendChild(refs.about.description);
    rows.appendChild(descRow);
    var creditsRow = el('div', 'field');
    var creditsLabel = el('span', 'label');
    creditsLabel.textContent = HCT.t('p4.credits');
    creditsRow.appendChild(creditsLabel);
    creditsRow.appendChild(refs.about.credits);
    rows.appendChild(creditsRow);
    card.appendChild(rows);

    loadAbout().then(function (data) {
      if (!data) {
        return;
      }
      var project = data.project_url || 'https://github.com/' + REPO_OWNER + '/' + REPO_NAME;
      refs.about.author.textContent = data.author_name || HCT.t('common.not_set');
      refs.about.contact.textContent = data.contact || HCT.t('common.not_set');
      refs.about.project.textContent = project;
      refs.about.description.textContent = data.description || HCT.t('common.not_set');
      refs.about.credits.textContent =
        data.credits && data.credits.length ? data.credits.join('、') : HCT.t('common.not_set');
    });
    return card;
  }

  // ── 外觀 ─────────────────────────────────────────────────
  function applyEffects() {
    var profile = HCT.state.profile || {};
    var ui = profile.ui || {};
    var root = document.documentElement;
    root.lang = HCT.state.lang;
    root.classList.toggle('no-glass', ui.glass_effect === false);
    var reduce = ui.reduce_motion === 'on';
    if (ui.reduce_motion === 'auto' || !ui.reduce_motion) {
      reduce =
        !!global.matchMedia &&
        global.matchMedia('(prefers-reduced-motion: reduce)').matches;
    }
    root.classList.toggle('reduce-effects', reduce);
    if (HCT.setNavPosition) {
      HCT.setNavPosition(ui.nav_position || 'bottom');
    }
  }

  function patchUi(next) {
    var profile = HCT.state.profile || {};
    var ui = clone(profile.ui || {});
    Object.keys(next).forEach(function (key) {
      ui[key] = next[key];
    });
    return HCT.busy('p4-ui', function () {
      return HCT.call('apply-plan', { patch: { ui: ui } });
    }).then(function () {
      return HCT.refreshProfile();
    });
  }

  function buildAppearanceCard() {
    var profile = HCT.state.profile || {};
    var ui = profile.ui || {};
    var card = el('article', 'card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p4.effects');
    head.appendChild(title);
    card.appendChild(head);

    var langRow = el('div', 'field-row');
    var langLabel = el('span', 'label');
    langLabel.textContent = HCT.t('p4.language');
    var langSelect = el('select', 'freq-select');
    [
      ['zh-Hant', '繁體中文'],
      ['zh-Hans', '简体中文'],
      ['en', 'English']
    ].forEach(function (pair) {
      var opt = document.createElement('option');
      opt.value = pair[0];
      opt.textContent = pair[1];
      opt.selected = (ui.lang || HCT.state.lang) === pair[0];
      langSelect.appendChild(opt);
    });
    langRow.appendChild(langLabel);
    langRow.appendChild(langSelect);
    card.appendChild(langRow);

    var glassRow = el('div', 'field-row');
    var glassLabel = el('span', 'label');
    glassLabel.textContent = HCT.t('p4.glass');
    var glassSwitch = el('label', 'switch');
    var glassInput = document.createElement('input');
    glassInput.type = 'checkbox';
    glassInput.checked = ui.glass_effect !== false;
    var glassTrack = el('span', 'switch-track');
    glassSwitch.appendChild(glassInput);
    glassSwitch.appendChild(glassTrack);
    glassRow.appendChild(glassLabel);
    glassRow.appendChild(glassSwitch);
    card.appendChild(glassRow);

    var navRow = el('div', 'field-row');
    var navLabel = el('span', 'label');
    navLabel.textContent = HCT.t('p4.nav_position');
    var navSelect = el('select', 'freq-select');
    [
      ['bottom', HCT.t('p4.bottom')],
      ['top', HCT.t('p4.top')]
    ].forEach(function (pair) {
      var opt = document.createElement('option');
      opt.value = pair[0];
      opt.textContent = pair[1];
      opt.selected = (ui.nav_position || 'bottom') === pair[0];
      navSelect.appendChild(opt);
    });
    navRow.appendChild(navLabel);
    navRow.appendChild(navSelect);
    card.appendChild(navRow);

    var motionRow = el('div', 'field-row');
    var motionLabel = el('span', 'label');
    motionLabel.textContent = HCT.t('p4.reduce_motion');
    var motionSelect = el('select', 'freq-select');
    [
      ['auto', HCT.t('p2.inherit')],
      ['on', HCT.t('common.on')],
      ['off', HCT.t('common.off')]
    ].forEach(function (pair) {
      var opt = document.createElement('option');
      opt.value = pair[0];
      opt.textContent = pair[1];
      opt.selected = (ui.reduce_motion || 'auto') === pair[0];
      motionSelect.appendChild(opt);
    });
    motionRow.appendChild(motionLabel);
    motionRow.appendChild(motionSelect);
    card.appendChild(motionRow);

    var pollRow = el('div', 'field-row');
    var pollLabel = el('span', 'label');
    pollLabel.textContent = HCT.t('p4.poll');
    var pollSelect = el('select', 'freq-select');
    [500, 1000, 2000, 3000, 5000].forEach(function (value) {
      var opt = document.createElement('option');
      opt.value = String(value);
      opt.textContent = value + ' ms';
      opt.selected = Number(ui.poll_interval_ms || 1000) === value;
      pollSelect.appendChild(opt);
    });
    pollRow.appendChild(pollLabel);
    pollRow.appendChild(pollSelect);
    card.appendChild(pollRow);

    langSelect.addEventListener('change', function () {
      var lang = langSelect.value;
      HCT.setLang(lang);
      patchUi({ lang: lang }).catch(function (error) {
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
    });
    glassInput.addEventListener('change', function () {
      applyEffects();
      patchUi({ glass_effect: glassInput.checked }).catch(function (error) {
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
    });
    navSelect.addEventListener('change', function () {
      HCT.setNavPosition(navSelect.value);
      patchUi({ nav_position: navSelect.value }).catch(function (error) {
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
    });
    motionSelect.addEventListener('change', function () {
      applyEffects();
      patchUi({ reduce_motion: motionSelect.value }).catch(function (error) {
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
    });
    pollSelect.addEventListener('change', function () {
      patchUi({ poll_interval_ms: Number(pollSelect.value) }).catch(function (error) {
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
    });
    return card;
  }

  // ── 守護進程 ─────────────────────────────────────────────
  function buildDaemonCard() {
    var card = el('article', 'card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p4.daemon');
    head.appendChild(title);
    card.appendChild(head);

    var button = el('button', 'btn btn-primary btn-block');
    button.type = 'button';
    button.textContent = HCT.t('p4.restart_daemon');
    button.addEventListener('click', function () {
      HCT.restartDaemonUI(button);
    });
    card.appendChild(button);
    return card;
  }

  // ── 日誌 ─────────────────────────────────────────────────
  function viewLogs() {
    HCT.busy('p4-logs', function () {
      return HCT.call('log', { sub: 'tail', lines: 300 });
    })
      .then(function (data) {
        showText(HCT.t('p4.view_logs'), (data.lines || []).join('\n'));
      })
      .catch(function (error) {
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
  }

  function exportLogs() {
    var profile = HCT.state.profile || {};
    var defaults = profile.export || {};
    var destInput;
    var hoursSelect;
    var includeProbe;
    var includeConfig;
    var redactPkg;
    openSheet(
      HCT.t('p4.export'),
      HCT.t('p4.export'),
      function (body) {
        var destField = el('div', 'field');
        var destLabel = el('span', 'label');
        destLabel.textContent = HCT.t('p4.export_dest');
        var destRow = el('div', 'dest-row');
        destInput = el('input', 'freq-input');
        destInput.type = 'text';
        destInput.value = defaults.dest || '/sdcard/Download/HyperThermal/';
        var browse = el('button', 'btn btn-small');
        browse.type = 'button';
        browse.textContent = '…';
        browse.addEventListener('click', function () {
          HCT.picker
            .open({ start: destInput.value || '/sdcard/Download', title: HCT.t('picker.title') })
            .then(function (dir) {
              if (dir) {
                destInput.value = dir.replace(/\/+$/, '') + '/';
              }
            });
        });
        destRow.appendChild(destInput);
        destRow.appendChild(browse);
        destField.appendChild(destLabel);
        destField.appendChild(destRow);
        body.appendChild(destField);

        var hoursField = el('div', 'field-row');
        var hoursLabel = el('span', 'label');
        hoursLabel.textContent = 'hours';
        hoursSelect = el('select', 'freq-select');
        [
          ['', HCT.t('common.default')],
          ['1', '1h'],
          ['6', '6h'],
          ['24', '24h']
        ].forEach(function (pair) {
          var opt = document.createElement('option');
          opt.value = pair[0];
          opt.textContent = pair[1];
          hoursSelect.appendChild(opt);
        });
        hoursField.appendChild(hoursLabel);
        hoursField.appendChild(hoursSelect);
        body.appendChild(hoursField);

        function toggleField(labelText, checked) {
          var wrap = el('div', 'field-row');
          var label = el('span', 'label');
          label.textContent = labelText;
          var switchLabel = el('label', 'switch');
          var input = document.createElement('input');
          input.type = 'checkbox';
          input.checked = checked;
          var track = el('span', 'switch-track');
          switchLabel.appendChild(input);
          switchLabel.appendChild(track);
          wrap.appendChild(label);
          wrap.appendChild(switchLabel);
          body.appendChild(wrap);
          return input;
        }
        includeProbe = toggleField('probe', defaults.include_probe !== false);
        includeConfig = toggleField('config', defaults.include_config === true);
        redactPkg = toggleField('redact_pkg', defaults.redact_pkg !== false);
      },
      function () {
        var dest = String(destInput.value || '').trim();
        if (dest.charAt(0) !== '/') {
          return Promise.reject(new Error(HCT.t('err.dest_invalid')));
        }
        var args = {
          sub: 'export',
          dest: dest,
          overwrite: false,
          mkdir: true,
          include_probe: includeProbe.checked,
          include_config: includeConfig.checked,
          redact_pkg: redactPkg.checked
        };
        if (hoursSelect.value) {
          args.hours = Number(hoursSelect.value);
        }
        return HCT.call('log', args).then(function (data) {
          showText(
            HCT.t('p4.export'),
            String(data.path || '') +
              '\n' +
              HCT.fmt.bytes(data.bytes) +
              '\n' +
              String(data.lines || 0) +
              ' lines'
          );
        });
      }
    );
  }

  function copyProbe() {
    HCT.ensureProbe()
      .then(function (probe) {
        return copyText(JSON.stringify(probe, null, 2));
      })
      .catch(function (error) {
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
  }

  function buildLogsCard() {
    var card = el('article', 'card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p4.logs');
    head.appendChild(title);
    card.appendChild(head);

    var actions = el('div', 'btn-row');
    var view = el('button', 'btn');
    view.type = 'button';
    view.textContent = HCT.t('p4.view_logs');
    view.addEventListener('click', viewLogs);
    var exportButton = el('button', 'btn');
    exportButton.type = 'button';
    exportButton.textContent = HCT.t('p4.export');
    exportButton.addEventListener('click', exportLogs);
    var probeButton = el('button', 'btn btn-ghost');
    probeButton.type = 'button';
    probeButton.textContent = HCT.t('p4.copy_probe');
    probeButton.addEventListener('click', copyProbe);
    actions.appendChild(view);
    actions.appendChild(exportButton);
    actions.appendChild(probeButton);
    card.appendChild(actions);
    return card;
  }

  // ── 更新 ─────────────────────────────────────────────────
  function fetchJson(url, timeoutMs) {
    if (typeof global.fetch !== 'function') {
      return Promise.reject(new Error(HCT.t('p4.update_failed')));
    }
    var controller = null;
    if (typeof global.AbortController === 'function') {
      controller = new global.AbortController();
    }
    var timer = global.setTimeout(function () {
      if (controller) {
        controller.abort();
      }
    }, timeoutMs || 10000);
    var options = { cache: 'no-store' };
    if (controller) {
      options.signal = controller.signal;
    }
    return global
      .fetch(url, options)
      .then(function (response) {
        global.clearTimeout(timer);
        if (!response.ok) {
          throw new Error('HTTP ' + response.status);
        }
        return response.json();
      })
      .catch(function (error) {
        global.clearTimeout(timer);
        throw error;
      });
  }

  function currentVersionCode() {
    var status = HCT.state.status || {};
    var daemon = status.daemon || {};
    return Number(daemon.version_code) || 0;
  }

  function checkUpdate() {
    if (refs.update && refs.update.statusText) {
      refs.update.statusText.textContent = HCT.t('common.loading');
    }
    // 先走 daemon（curl/wget，可在 WebView 無網路權限時工作）；失敗才退回 fetch。
    return HCT.call('update', { sub: 'check' }, { timeoutMs: 25000 })
      .catch(function () {
        return fetchJson(UPDATE_JSON, 10000);
      })
      .then(function (data) {
        updateInfo = data || null;
        var remoteCode = Number(data && data.versionCode) || 0;
        if (refs.update) {
          refs.update.lastCheck.textContent = HCT.fmt.ago(Date.now());
        }
        if (remoteCode > currentVersionCode()) {
          if (refs.update) {
            refs.update.statusText.textContent = HCT.t('p4.available') + ' ' + (data.version || '');
          }
          offerUpdate(data);
        } else if (refs.update) {
          refs.update.statusText.textContent = HCT.t('p4.up_to_date');
          HCT.toast(HCT.t('p4.up_to_date'), 'success');
        }
        return data;
      })
      .catch(function (error) {
        if (refs.update) {
          refs.update.statusText.textContent = HCT.t('p4.update_failed');
        }
        HCT.dialog({
          title: HCT.t('p4.update'),
          body: (error && error.message ? error.message + '\n' : '') + HCT.t('p4.update_failed'),
          actions: [
            { label: HCT.t('common.close'), value: null, kind: 'ghost' },
            { label: HCT.t('p4.browser'), value: 'browser', kind: 'primary' }
          ]
        }).then(function (choice) {
          if (choice === 'browser') {
            openReleasePage();
          }
        });
      });
  }

  function openReleasePage() {
    try {
      global.open(RELEASE_PAGE, '_blank');
    } catch (error) {
      HCT.toast(RELEASE_PAGE);
    }
  }

  function offerUpdate(data) {
    var hasSha = typeof data.sha256 === 'string' && /^[0-9a-f]{64}$/.test(data.sha256);
    var actions = [
      { label: HCT.t('p4.later'), value: null, kind: 'ghost' },
      { label: HCT.t('p4.browser'), value: 'browser', kind: 'ghost' }
    ];
    if (hasSha && data.zipUrl) {
      actions.push({ label: HCT.t('p4.download_install'), value: 'install', kind: 'primary' });
    }
    HCT.dialog({
      title: HCT.t('p4.available'),
      body: String(data.version || '') + (data.changelog ? '\n' + data.changelog : ''),
      actions: actions
    }).then(function (choice) {
      if (choice === 'browser') {
        openReleasePage();
      } else if (choice === 'install') {
        downloadAndInstall(data);
      }
    });
  }

  function downloadAndInstall(data) {
    if (refs.update) {
      refs.update.statusText.textContent = HCT.t('common.loading');
    }
    HCT.busy('p4-update', function () {
      return HCT.call('update', {
        sub: 'download',
        url: data.zipUrl,
        sha256: data.sha256
      });
    })
      .then(function (downloaded) {
        if (refs.update) {
          refs.update.statusText.textContent = HCT.t('p4.restart_hint');
        }
        return HCT.call('update', { sub: 'install', zip: downloaded.path, version_code: data.versionCode });
      })
      .then(function () {
        HCT.dialog({
          title: HCT.t('p4.update'),
          body: HCT.t('p4.restart_hint'),
          actions: [{ label: HCT.t('common.close'), value: null, kind: 'ghost' }]
        });
      })
      .catch(function (error) {
        HCT.toast(error.message || HCT.t('p4.update_failed'), 'error');
      });
  }

  function buildUpdateCard() {
    var status = HCT.state.status || {};
    var daemon = status.daemon || {};
    var profile = HCT.state.profile || {};
    var update = profile.update || {};
    var card = el('article', 'card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p4.update');
    head.appendChild(title);
    card.appendChild(head);

    var statusText = el('p', 'card-hint update-status');
    statusText.textContent = '';
    var versionRow = el('div', 'row');
    var versionLabel = el('span', 'label');
    versionLabel.textContent = HCT.t('p4.current_version');
    var versionValue = el('span', 'mono');
    versionValue.textContent = (daemon.version || '—') + ' (' + (daemon.version_code || 0) + ')';
    versionRow.appendChild(versionLabel);
    versionRow.appendChild(versionValue);
    card.appendChild(versionRow);

    var lastRow = el('div', 'row');
    var lastLabel = el('span', 'label');
    lastLabel.textContent = HCT.t('p4.last_check');
    var lastCheck = el('span', 'mono');
    lastCheck.textContent = update.last_check_ms ? HCT.fmt.ago(update.last_check_ms) : HCT.t('common.not_set');
    lastRow.appendChild(lastLabel);
    lastRow.appendChild(lastCheck);
    card.appendChild(lastRow);

    var autoRow = el('div', 'field-row');
    var autoLabel = el('span', 'label');
    autoLabel.textContent = HCT.t('p4.auto_check');
    var autoSwitch = el('label', 'switch');
    var autoInput = document.createElement('input');
    autoInput.type = 'checkbox';
    autoInput.checked = update.auto_check !== false;
    var autoTrack = el('span', 'switch-track');
    autoSwitch.appendChild(autoInput);
    autoSwitch.appendChild(autoTrack);
    autoRow.appendChild(autoLabel);
    autoRow.appendChild(autoSwitch);
    card.appendChild(autoRow);

    var buttons = el('div', 'btn-row');
    var check = el('button', 'btn btn-primary');
    check.type = 'button';
    check.textContent = HCT.t('p4.update');
    var browser = el('button', 'btn btn-ghost');
    browser.type = 'button';
    browser.textContent = HCT.t('p4.browser');
    check.addEventListener('click', function () {
      check.disabled = true;
      checkUpdate().then(function () {
        check.disabled = false;
      });
    });
    browser.addEventListener('click', openReleasePage);
    buttons.appendChild(check);
    buttons.appendChild(browser);
    card.appendChild(buttons);
    card.appendChild(statusText);

    autoInput.addEventListener('change', function () {
      var next = clone(update);
      next.auto_check = autoInput.checked;
      HCT.busy('p4-auto', function () {
        return HCT.call('apply-plan', { patch: { update: next } });
      }).catch(function (error) {
        autoInput.checked = !autoInput.checked;
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
    });

    refs.update = { statusText: statusText, lastCheck: lastCheck, version: versionValue };
    return card;
  }

  // ── 危險區 ───────────────────────────────────────────────
  function buildDangerCard() {
    var card = el('article', 'card danger-card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p4.reset_all');
    head.appendChild(title);
    card.appendChild(head);

    var hint = el('p', 'card-hint');
    hint.textContent = HCT.t('p4.reset_confirm');
    card.appendChild(hint);

    var buttons = el('div', 'btn-row');
    var reset = el('button', 'btn btn-danger');
    reset.type = 'button';
    reset.textContent = HCT.t('p4.reset_all');
    reset.addEventListener('click', function () {
      HCT.dialog({
        title: HCT.t('p4.reset_all'),
        body: HCT.t('p4.reset_confirm'),
        requireInput: 'RESET',
        input: { placeholder: 'RESET' },
        actions: [
          { label: HCT.t('common.cancel'), value: null, kind: 'ghost' },
          { label: HCT.t('common.confirm'), value: true, kind: 'danger' }
        ]
      }).then(function (confirmed) {
        if (!confirmed) {
          return;
        }
        HCT.busy('p4-reset', function () {
          return HCT.call('reset-all');
        })
          .then(function (report) {
            var restored = (report.restored || []).length;
            var failures = (report.failures || []).length;
            HCT.dialog({
              title: HCT.t('p4.reset_done'),
              body:
                HCT.t('p4.reset_done') +
                '\n' +
                restored +
                ' restored · ' +
                failures +
                ' failures',
              actions: [{ label: HCT.t('common.close'), value: null, kind: 'ghost' }]
            });
            return HCT.refreshStatus();
          })
          .catch(function (error) {
            HCT.toast(error.message || HCT.t('common.failed'), 'error');
          });
      });
    });
    buttons.appendChild(reset);

    var backup = el('button', 'btn');
    backup.type = 'button';
    backup.textContent = HCT.t('p4.backup');
    backup.addEventListener('click', function () {
      showText(HCT.t('p4.backup'), JSON.stringify(HCT.state.profile || {}, null, 2));
    });
    buttons.appendChild(backup);

    var restore = el('button', 'btn btn-ghost');
    restore.type = 'button';
    restore.textContent = HCT.t('p2.scene_import');
    restore.addEventListener('click', function () {
      var area;
      openSheet(
        HCT.t('p2.scene_import'),
        HCT.t('p2.save'),
        function (body) {
          area = document.createElement('textarea');
          area.className = 'rule-json';
          area.rows = 14;
          body.appendChild(area);
        },
        function () {
          var parsed;
          try {
            parsed = JSON.parse(area.value);
          } catch (error) {
            return Promise.reject(new Error(HCT.t('err.bad_arg')));
          }
          return HCT.call('apply-plan', { patch: parsed }).then(function () {
            HCT.toast(HCT.t('common.success'), 'success');
            return HCT.refreshProfile();
          });
        }
      );
    });
    buttons.appendChild(restore);
    card.appendChild(buttons);
    return card;
  }

  function build() {
    var root = document.getElementById('p4-root');
    if (!root) {
      return;
    }
    var profile = HCT.state.profile;
    var status = HCT.state.status;
    if (!profile || !status) {
      clear(root);
      var loading = el('p', 'muted center');
      loading.textContent = HCT.t('common.loading');
      root.appendChild(loading);
      return;
    }
    clear(root);
    refs = { about: null, update: null };
    root.appendChild(buildAboutCard());
    root.appendChild(buildAppearanceCard());
    root.appendChild(buildDaemonCard());
    root.appendChild(buildLogsCard());
    root.appendChild(buildUpdateCard());
    root.appendChild(buildDangerCard());
    built = true;
    applyEffects();
  }

  HCT.pages.register(3, {
    start: function () {
      build();
    },
    render: function () {
      if (!built) {
        build();
      }
    }
  });

  HCT.on('profile', function () {
    if (built) {
      applyEffects();
    }
  });
  HCT.on('status', function () {
    if (built && refs && refs.update && HCT.state.status && HCT.state.status.daemon) {
      var daemon = HCT.state.status.daemon;
      refs.update.version.textContent = (daemon.version || '—') + ' (' + (daemon.version_code || 0) + ')';
    }
  });
  HCT.on('lang', function () {
    if (built) {
      build();
    }
  });
})(typeof window !== 'undefined' ? window : this);
