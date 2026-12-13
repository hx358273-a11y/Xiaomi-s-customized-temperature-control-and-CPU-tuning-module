/*
 * p3_modes.js — 第 3 頁：溫控模式、曲線與保護（Phase C3c）
 *
 * 契約 §6.4【第 3 頁】：
 *  - 三段模式：原廠 / 自訂階梯 / 解除溫控；旁路必須勾選風險 + 5 秒倒數，
 *    冷卻鎖定或熔斷封鎖期間禁止進入；
 *  - 三組獨立曲線（CPU/GPU/電池）：3~8 段、溫度遞增、遲滯、電池階段可限流；
 *  - 保護卡：目前狀態、閾值、熔斷距離、冷卻剩餘、旁路封鎖、上次觸發；
 *  - 小米 sconfig 說明與編輯（寫入 profile.thermal.bypass.sconfig）。
 *
 * 所有寫入都透過既有指令：set-temp-mode／thermal-curve set／failsafe set／apply-plan。
 */
(function (global) {
  'use strict';

  var HCT = global.HCT;
  if (!HCT || !HCT.pages) {
    return;
  }

  var built = false;
  var refs = null;
  var drafts = null;
  var dirty = { cpu: false, gpu: false, battery: false };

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

  function clamp(value, min, max) {
    return Math.min(max, Math.max(min, value));
  }

  function finite(value) {
    return typeof value === 'number' && isFinite(value);
  }

  function maxTemp(categories) {
    var zones = (HCT.state.status && HCT.state.status.thermal && HCT.state.status.thermal.zones) || [];
    var best = null;
    zones.forEach(function (zone) {
      if (!zone || !zone.valid || categories.indexOf(zone.category) < 0 || !finite(zone.temp_c)) {
        return;
      }
      if (best === null || zone.temp_c > best) {
        best = zone.temp_c;
      }
    });
    return best;
  }

  // ── 模式 ─────────────────────────────────────────────────
  function buildModeCard() {
    var card = el('article', 'card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p3.mode');
    head.appendChild(title);
    card.appendChild(head);

    var grid = el('div', 'mode-grid');
    refs.mode.options = {};
    ['stock', 'custom', 'bypass'].forEach(function (mode) {
      var button = el('button', 'mode-option');
      button.type = 'button';
      button.setAttribute('aria-pressed', 'false');
      var name = el('span', 'mode-name');
      name.textContent = HCT.t('p3.' + mode);
      var desc = el('span', 'mode-desc');
      desc.textContent = HCT.t('p3.' + mode + '_desc');
      button.appendChild(name);
      button.appendChild(desc);
      button.addEventListener('click', function () {
        requestMode(mode);
      });
      grid.appendChild(button);
      refs.mode.options[mode] = button;
    });
    card.appendChild(grid);

    var warn = el('div', 'bypass-warning');
    warn.hidden = true;
    var warnText = el('span', 'bypass-warning-text');
    warnText.textContent = HCT.t('p3.bypass');
    var exit = el('button', 'btn btn-small');
    exit.type = 'button';
    exit.textContent = HCT.t('p3.exit_bypass');
    exit.addEventListener('click', function () {
      var target = HCT.state.profile && HCT.state.profile.curves.cpu.enabled ? 'custom' : 'stock';
      callMode(target);
    });
    warn.appendChild(warnText);
    warn.appendChild(exit);
    card.appendChild(warn);
    refs.mode.warn = warn;
    refs.mode.exit = exit;
    return card;
  }

  function callMode(mode) {
    return HCT.busy('p3-mode', function () {
      return HCT.call('set-temp-mode', { mode: mode });
    })
      .then(function () {
        HCT.toast(HCT.t('common.success'), 'success');
        return Promise.all([HCT.refreshProfile(), HCT.refreshStatus()]);
      })
      .catch(function (error) {
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
  }

  function requestMode(mode) {
    var status = HCT.state.status || {};
    var current = status.thermal ? status.thermal.mode : 'stock';
    if (mode === current) {
      return;
    }
    if (mode === 'bypass') {
      var block = (status.thermal && status.thermal.failsafe && status.thermal.failsafe.bypass_block_remains_s) || 0;
      if (block > 0) {
        HCT.toast(HCT.t('p3.bypass_blocked', { n: block }), 'error');
        return;
      }
      openRiskSheet();
      return;
    }
    callMode(mode);
  }

  function openRiskSheet() {
    var overlay = el('div', 'dialog-overlay');
    var panel = el('div', 'dialog');
    var title = el('h2', 'dialog-title');
    title.textContent = HCT.t('p3.risk_title');
    var body = el('p', 'dialog-body');
    body.textContent = HCT.t('p3.risk_body');
    var checkRow = el('label', 'risk-check');
    var checkbox = document.createElement('input');
    checkbox.type = 'checkbox';
    var checkText = el('span');
    checkText.textContent = HCT.t('p3.risk_check');
    checkRow.appendChild(checkbox);
    checkRow.appendChild(checkText);

    var actions = el('div', 'dialog-actions');
    var cancel = el('button', 'btn btn-ghost');
    cancel.type = 'button';
    cancel.textContent = HCT.t('common.cancel');
    var confirm = el('button', 'btn btn-danger');
    confirm.type = 'button';
    confirm.disabled = true;
    var remaining = 5;
    confirm.textContent = HCT.t('p3.countdown', { n: remaining });

    actions.appendChild(cancel);
    actions.appendChild(confirm);
    panel.appendChild(title);
    panel.appendChild(body);
    panel.appendChild(checkRow);
    panel.appendChild(actions);
    overlay.appendChild(panel);
    document.body.appendChild(overlay);

    var timer = global.setInterval(function () {
      remaining -= 1;
      if (remaining > 0) {
        confirm.textContent = HCT.t('p3.countdown', { n: remaining });
      } else {
        confirm.textContent = HCT.t('p3.enter_bypass');
        sync();
        global.clearInterval(timer);
      }
    }, 1000);

    function sync() {
      confirm.disabled = !(checkbox.checked && remaining <= 0);
    }
    checkbox.addEventListener('change', sync);

    function close() {
      global.clearInterval(timer);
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
    confirm.addEventListener('click', function () {
      if (confirm.disabled) {
        return;
      }
      confirm.disabled = true;
      HCT.busy('p3-bypass', function () {
        return HCT.call('set-temp-mode', { mode: 'bypass', ack: true });
      })
        .then(function () {
          close();
          HCT.toast(HCT.t('common.success'), 'success');
          return Promise.all([HCT.refreshProfile(), HCT.refreshStatus()]);
        })
        .catch(function (error) {
          confirm.disabled = false;
          HCT.toast(error.message || HCT.t('common.failed'), 'error');
        });
    });
  }

  // ── 保護狀態 ─────────────────────────────────────────────
  function buildProtectionCard() {
    var card = el('article', 'card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p3.protection');
    head.appendChild(title);

    var tier = el('div', 'segmented');
    var buttons = {};
    ['standard', 'conservative'].forEach(function (level) {
      var button = el('button');
      button.type = 'button';
      button.textContent = HCT.t('p3.' + level);
      button.addEventListener('click', function () {
        HCT.busy('p3-tier', function () {
          return HCT.call('failsafe', { sub: 'set', tier: level });
        })
          .then(function () {
            HCT.toast(HCT.t('common.success'), 'success');
            return HCT.refreshProfile();
          })
          .catch(function (error) {
            HCT.toast(error.message || HCT.t('common.failed'), 'error');
          });
      });
      tier.appendChild(button);
      buttons[level] = button;
    });
    head.appendChild(tier);
    card.appendChild(head);

    var rows = {};
    [
      ['state', HCT.t('p3.protection')],
      ['cpu', HCT.t('p1.cpu')],
      ['gpu', HCT.t('p1.gpu')],
      ['battery', HCT.t('p1.battery')],
      ['cooling', HCT.t('p3.cooling_lock')],
      ['block', HCT.t('p3.bypass')],
      ['last', HCT.t('p3.triggered')]
    ].forEach(function (pair) {
      var row = el('div', 'row');
      var label = el('span', 'label');
      label.textContent = pair[1];
      var value = el('span', 'mono protection-value');
      value.textContent = '—';
      row.appendChild(label);
      row.appendChild(value);
      card.appendChild(row);
      rows[pair[0]] = value;
    });

    var hint = el('p', 'card-hint');
    hint.textContent = HCT.t('p3.always_on');
    card.appendChild(hint);

    refs.protection = { rows: rows, tierButtons: buttons };
    return card;
  }

  function renderProtection() {
    if (!refs || !refs.protection) {
      return;
    }
    var status = HCT.state.status || {};
    var thermal = status.thermal || {};
    var failsafe = thermal.failsafe || {};
    var limits = status.limits || {};
    var rows = refs.protection.rows;

    rows.state.textContent = String(failsafe.state || 'idle').toUpperCase();
    rows.state.classList.toggle('is-alert', !!thermal.failsafe_active);

    var cpuTemp = maxTemp(['cpu_little', 'cpu_mid', 'cpu_big', 'cpu_prime', 'dsu']);
    var gpuTemp = maxTemp(['gpu']);
    var batteryTemp =
      (status.battery && finite(status.battery.temp_c) ? status.battery.temp_c : null) ||
      maxTemp(['battery']);

    rows.cpu.textContent =
      (finite(cpuTemp) ? HCT.fmt.temp(cpuTemp) : '—') +
      ' / ' +
      (finite(limits.cpu_temp_c) ? HCT.fmt.temp(limits.cpu_temp_c) : '—');
    rows.gpu.textContent =
      (finite(gpuTemp) ? HCT.fmt.temp(gpuTemp) : '—') +
      ' / ' +
      (finite(limits.gpu_temp_c) ? HCT.fmt.temp(limits.gpu_temp_c) : '—');
    rows.battery.textContent =
      (finite(batteryTemp) ? HCT.fmt.temp(batteryTemp) : '—') +
      ' / ' +
      (finite(limits.battery_temp_c) ? HCT.fmt.temp(limits.battery_temp_c) : '—');

    var cooling = thermal.failsafe && thermal.failsafe.cooling_lock_remains_s;
    rows.cooling.textContent = cooling > 0 ? HCT.t('p3.cooling_remaining', { n: cooling }) : '—';
    var block = (failsafe.bypass_block_remains_s || 0);
    rows.block.textContent = block > 0 ? HCT.t('p3.bypass_blocked', { n: block }) : '—';
    rows.last.textContent = failsafe.triggered_ms
      ? HCT.fmt.ago(failsafe.triggered_ms)
      : HCT.t('p3.never_triggered');

    var tier = (HCT.state.profile && HCT.state.profile.failsafe && HCT.state.profile.failsafe.tier) || 'standard';
    Object.keys(refs.protection.tierButtons).forEach(function (key) {
      refs.protection.tierButtons[key].setAttribute('aria-pressed', key === tier ? 'true' : 'false');
    });
  }

  function renderMode() {
    if (!refs || !refs.mode.options) {
      return;
    }
    var status = HCT.state.status || {};
    var thermal = status.thermal || {};
    var mode = thermal.mode || 'stock';
    var block = (thermal.failsafe && thermal.failsafe.bypass_block_remains_s) || 0;
    Object.keys(refs.mode.options).forEach(function (key) {
      var option = refs.mode.options[key];
      option.classList.toggle('is-active', key === mode);
      option.setAttribute('aria-pressed', key === mode ? 'true' : 'false');
      if (key === 'bypass') {
        option.disabled = block > 0;
        option.title = block > 0 ? HCT.t('p3.bypass_blocked', { n: block }) : '';
      }
    });
    refs.mode.warn.hidden = mode !== 'bypass';
  }

  // ── 曲線 ─────────────────────────────────────────────────
  function markDirty(target) {
    dirty[target] = true;
    if (refs && refs.curves[target]) {
      var ref = refs.curves[target];
      ref.dirty.textContent = HCT.t('common.dirty');
      ref.dirty.classList.add('is-dirty');
      ref.save.disabled = false;
    }
  }

  function stageRow(target, stage, index, canRemove) {
    var row = el('div', 'stage-row' + (target === 'battery' ? ' is-battery' : ''));
    var badge = el('span', 'stage-index');
    badge.textContent = '#' + index;

    var tempInput = el('input', 'stage-input');
    tempInput.type = 'number';
    tempInput.step = '0.5';
    tempInput.min = '30';
    tempInput.max = '110';
    tempInput.value = String(stage.temp_c);
    tempInput.setAttribute('aria-label', HCT.t('p3.temp'));

    var secondInput;
    var boost = null;
    if (target === 'battery') {
      secondInput = el('input', 'stage-input');
      secondInput.type = 'number';
      secondInput.step = '100';
      secondInput.min = '100';
      secondInput.max = '12000';
      secondInput.placeholder = HCT.t('p3.no_limit');
      secondInput.value = stage.charge_current_ma == null ? '' : String(stage.charge_current_ma);
      boost = el('label', 'switch stage-boost');
      var boostInput = document.createElement('input');
      boostInput.type = 'checkbox';
      boostInput.checked = !!stage.boost_disable;
      var track = el('span', 'switch-track');
      boost.appendChild(boostInput);
      boost.appendChild(track);
      boost.title = HCT.t('p3.boost');
      boost = { wrap: boost, input: boostInput };
    } else {
      secondInput = el('input', 'stage-input');
      secondInput.type = 'number';
      secondInput.step = '1';
      secondInput.min = '20';
      secondInput.max = '100';
      secondInput.value = String(stage.freq_cap_pct);
      secondInput.setAttribute('aria-label', HCT.t('p3.cap'));
    }

    var remove = el('button', 'btn btn-ghost btn-small stage-remove');
    remove.type = 'button';
    remove.textContent = '×';
    remove.disabled = !canRemove;

    row.appendChild(badge);
    row.appendChild(tempInput);
    row.appendChild(secondInput);
    if (boost) {
      row.appendChild(boost.wrap);
    }
    row.appendChild(remove);

    row.__fields = {
      temp: tempInput,
      second: secondInput,
      boost: boost ? boost.input : null
    };

    tempInput.addEventListener('input', function () {
      markDirty(target);
    });
    secondInput.addEventListener('input', function () {
      markDirty(target);
    });
    if (boost) {
      boost.input.addEventListener('change', function () {
        markDirty(target);
      });
    }
    remove.addEventListener('click', function () {
      readStages(target);
      var stages = drafts[target].stages;
      if (stages.length <= 3) {
        HCT.toast(HCT.t('err.range'), 'error');
        return;
      }
      stages.splice(index, 1);
      renderStages(target);
      markDirty(target);
    });
    return row;
  }

  function readStages(target) {
    var ref = refs.curves[target];
    var draft = drafts[target];
    var stages = [];
    for (var index = 0; index < ref.list.children.length; index += 1) {
      var row = ref.list.children[index];
      var fields = row.__fields;
      if (!fields) {
        continue;
      }
      var stage = {
        temp_c: Number(fields.temp.value)
      };
      if (target === 'battery') {
        var current = fields.second.value.trim();
        stage.charge_current_ma = current === '' ? null : Number(current);
        stage.boost_disable = !!(fields.boost && fields.boost.checked);
      } else {
        stage.freq_cap_pct = Number(fields.second.value);
      }
      stages.push(stage);
    }
    draft.stages = stages;
    return stages;
  }

  function renderStages(target) {
    var ref = refs.curves[target];
    var draft = drafts[target];
    clear(ref.list);
    draft.stages.forEach(function (stage, index) {
      ref.list.appendChild(stageRow(target, stage, index, draft.stages.length > 3));
    });
    ref.add.disabled = draft.stages.length >= 8;
  }

  function buildCurveCard(target, titleKey) {
    var card = el('article', 'card curve-card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t(titleKey);
    var active = el('span', 'badge curve-active');
    active.textContent = '—';
    head.appendChild(title);
    head.appendChild(active);
    var switchLabel = el('label', 'switch');
    var enabled = document.createElement('input');
    enabled.type = 'checkbox';
    enabled.checked = !!drafts[target].enabled;
    var track = el('span', 'switch-track');
    switchLabel.appendChild(enabled);
    switchLabel.appendChild(track);
    head.appendChild(switchLabel);
    card.appendChild(head);

    var hystRow = el('div', 'field-row');
    var hystLabel = el('span', 'label');
    hystLabel.textContent = HCT.t('p3.hysteresis');
    var hyst = el('input', 'freq-input');
    hyst.type = 'number';
    hyst.step = '0.5';
    hyst.min = '1';
    hyst.max = '8';
    hyst.value = String(drafts[target].hysteresis_c);
    hystRow.appendChild(hystLabel);
    hystRow.appendChild(hyst);
    card.appendChild(hystRow);

    var list = el('div', 'stage-list');
    card.appendChild(list);

    var actions = el('div', 'btn-row');
    var add = el('button', 'btn btn-ghost');
    add.type = 'button';
    add.textContent = HCT.t('p3.add_stage');
    var save = el('button', 'btn btn-primary');
    save.type = 'button';
    save.textContent = HCT.t('common.apply');
    save.disabled = true;
    var dirtyLabel = el('span', 'apply-text');
    actions.appendChild(add);
    actions.appendChild(save);
    dirtyLabel.textContent = '';
    card.appendChild(dirtyLabel);
    card.appendChild(actions);

    refs.curves[target] = {
      card: card,
      active: active,
      enabled: enabled,
      hyst: hyst,
      list: list,
      add: add,
      save: save,
      dirty: dirtyLabel
    };
    renderStages(target);

    enabled.addEventListener('change', function () {
      drafts[target].enabled = enabled.checked;
      markDirty(target);
    });
    hyst.addEventListener('input', function () {
      drafts[target].hysteresis_c = Number(hyst.value);
      markDirty(target);
    });
    add.addEventListener('click', function () {
      readStages(target);
      var stages = drafts[target].stages;
      if (stages.length >= 8) {
        HCT.toast(HCT.t('err.range'), 'error');
        return;
      }
      var last = stages[stages.length - 1] || { temp_c: 45, freq_cap_pct: 80 };
      var next = {
        temp_c: Math.min(110, (finite(last.temp_c) ? last.temp_c : 45) + 5)
      };
      if (target === 'battery') {
        next.charge_current_ma = last.charge_current_ma == null ? null : last.charge_current_ma;
        next.boost_disable = false;
      } else {
        next.freq_cap_pct = finite(last.freq_cap_pct) ? last.freq_cap_pct : 80;
      }
      stages.push(next);
      renderStages(target);
      markDirty(target);
    });
    save.addEventListener('click', function () {
      saveCurve(target);
    });
    return card;
  }

  function validateStages(target, stages) {
    if (stages.length < 3 || stages.length > 8) {
      return false;
    }
    var previous = -Infinity;
    for (var index = 0; index < stages.length; index += 1) {
      var stage = stages[index];
      if (!finite(stage.temp_c) || stage.temp_c < 30 || stage.temp_c > 110) {
        return false;
      }
      if (stage.temp_c <= previous) {
        return false;
      }
      previous = stage.temp_c;
      if (target === 'battery') {
        if (stage.charge_current_ma != null) {
          if (!finite(stage.charge_current_ma) || stage.charge_current_ma < 100 || stage.charge_current_ma > 12000) {
            return false;
          }
        }
      } else if (!finite(stage.freq_cap_pct) || stage.freq_cap_pct < 20 || stage.freq_cap_pct > 100) {
        return false;
      }
    }
    return true;
  }

  function saveCurve(target) {
    readStages(target);
    var draft = drafts[target];
    if (!validateStages(target, draft.stages) || !finite(draft.hysteresis_c) || draft.hysteresis_c < 1 || draft.hysteresis_c > 8) {
      HCT.toast(HCT.t('err.bad_arg'), 'error');
      return;
    }
    HCT.busy('curve-' + target, function () {
      return HCT.call('thermal-curve', {
        sub: 'set',
        target: target,
        value: {
          enabled: !!draft.enabled,
          hysteresis_c: draft.hysteresis_c,
          stages: draft.stages
        }
      });
    })
      .then(function () {
        dirty[target] = false;
        HCT.toast(HCT.t('common.success'), 'success');
        return Promise.all([HCT.refreshProfile(), HCT.refreshStatus()]);
      })
      .catch(function (error) {
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
  }

  function renderCurvesStatus() {
    if (!refs || !refs.curves) {
      return;
    }
    var status = HCT.state.status || {};
    var curves = (status.thermal && status.thermal.curves) || {};
    Object.keys(refs.curves).forEach(function (target) {
      var active = curves[target] && finite(curves[target].active_stage) ? curves[target].active_stage : null;
      refs.curves[target].active.textContent = active == null ? '—' : '#' + (active + 1);
    });
  }

  // ── sconfig ──────────────────────────────────────────────
  function buildSconfigCard() {
    var card = el('article', 'card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p3.sconfig');
    head.appendChild(title);
    card.appendChild(head);

    var probe = HCT.state.probe || {};
    var message = (probe.thermal && probe.thermal.thermal_message) || {};
    var hint = el('p', 'card-hint');
    hint.textContent = HCT.t('p3.sconfig_hint');
    card.appendChild(hint);

    if (!message.present) {
      var empty = el('p', 'empty');
      empty.textContent = HCT.t('p1.not_supported');
      card.appendChild(empty);
      refs.sconfig = null;
      return card;
    }

    var current = el('p', 'card-hint');
    current.textContent = HCT.t('p3.current') + '：' + (message.current == null ? '—' : message.current);
    card.appendChild(current);

    var row = el('div', 'field-row');
    var label = el('span', 'label');
    label.textContent = HCT.t('p3.sconfig');
    var input = el('input', 'freq-input');
    input.type = 'number';
    input.placeholder = HCT.t('common.not_set');
    var profile = HCT.state.profile || {};
    var configured = profile.thermal && profile.thermal.bypass ? profile.thermal.bypass.sconfig : null;
    input.value = configured == null ? '' : String(configured);
    row.appendChild(label);
    row.appendChild(input);
    card.appendChild(row);

    var save = el('button', 'btn btn-block');
    save.type = 'button';
    save.textContent = HCT.t('common.apply');
    card.appendChild(save);
    save.addEventListener('click', function () {
      var base = HCT.state.profile || {};
      var thermal = clone(base.thermal || {});
      thermal.bypass = thermal.bypass || {};
      thermal.bypass.sconfig = input.value.trim() === '' ? null : Number(input.value);
      HCT.busy('p3-sconfig', function () {
        return HCT.call('apply-plan', { patch: { thermal: thermal } });
      })
        .then(function () {
          HCT.toast(HCT.t('common.success'), 'success');
          return Promise.all([HCT.refreshProfile(), HCT.refreshStatus()]);
        })
        .catch(function (error) {
          HCT.toast(error.message || HCT.t('common.failed'), 'error');
        });
    });
    refs.sconfig = { input: input, current: current };
    return card;
  }

  function build() {
    var root = document.getElementById('p3-root');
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
    if (!HCT.state.probe) {
      clear(root);
      var waiting = el('p', 'muted center');
      waiting.textContent = HCT.t('common.loading');
      root.appendChild(waiting);
      HCT.ensureProbe()
        .then(function () {
          build();
        })
        .catch(function (error) {
          clear(root);
          var failed = el('p', 'empty');
          failed.textContent = error.message || HCT.t('common.failed');
          root.appendChild(failed);
        });
      return;
    }

    clear(root);
    refs = {
      mode: { options: {}, warn: null, exit: null },
      protection: null,
      curves: {},
      sconfig: null
    };
    drafts = {
      cpu: clone(profile.curves.cpu),
      gpu: clone(profile.curves.gpu),
      battery: clone(profile.curves.battery)
    };
    dirty = { cpu: false, gpu: false, battery: false };

    root.appendChild(buildModeCard());
    root.appendChild(buildProtectionCard());
    root.appendChild(buildCurveCard('cpu', 'p3.curve_cpu'));
    root.appendChild(buildCurveCard('gpu', 'p3.curve_gpu'));
    root.appendChild(buildCurveCard('battery', 'p3.curve_battery'));
    root.appendChild(buildSconfigCard());

    built = true;
    renderAll();
  }

  function renderAll() {
    renderMode();
    renderProtection();
    renderCurvesStatus();
  }

  var scheduled = false;
  function schedule() {
    if (!built || scheduled) {
      return;
    }
    scheduled = true;
    global.requestAnimationFrame(function () {
      scheduled = false;
      renderAll();
    });
  }

  HCT.pages.register(2, {
    start: function () {
      build();
    },
    render: function () {
      if (built) {
        renderAll();
      } else {
        build();
      }
    }
  });

  HCT.on('status', schedule);
  HCT.on('probe', function () {
    built = false;
    build();
  });
  HCT.on('profile', function () {
    if (built) {
      build();
    }
  });
  HCT.on('lang', function () {
    if (built) {
      build();
    }
  });
})(typeof window !== 'undefined' ? window : this);
