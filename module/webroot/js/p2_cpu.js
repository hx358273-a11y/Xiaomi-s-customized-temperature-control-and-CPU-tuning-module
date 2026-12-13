/*
 * p2_cpu.js — 第 2 頁：CPU 核心調試（Phase C3b）
 *
 * 契約 §6.4【第 2 頁】、§12.6：
 *  - 叢集卡由 probe/status 動態產生，不硬編碼數量或頻點；
 *  - 每個叢集：目前頻率、min/max 下拉（合法頻點）、governor 下拉、
 *    「鎖定最高頻／自訂鎖頻／恢復預設」；
 *  - 逐核列：線上開關、目前頻率、負載條；保護規則前端先擋（後端再驗）；
 *  - GPU 區塊：後端不可用時整塊隱藏並說明原因；
 *  - 套用策略：草稿 → 預覽（apply-plan --dry-run）→ 套用（apply-plan）；
 *  - 底部可收合的「場景綁核」：全域規則、應用規則、匯入/匯出。
 */
(function (global) {
  'use strict';

  var HCT = global.HCT;
  if (!HCT || !HCT.pages) {
    return;
  }

  var built = false;
  var dirty = false;
  var draft = null;
  var refs = null;
  var pendingCores = {};
  var scene = { open: false, loaded: false, global: null, rules: [] };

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

  function option(value, label, selected) {
    var node = document.createElement('option');
    node.value = String(value);
    node.textContent = label;
    if (selected) {
      node.selected = true;
    }
    return node;
  }

  function cpuRange(cpus) {
    if (!cpus || !cpus.length) {
      return '—';
    }
    return 'CPU ' + cpus.join(', ');
  }

  function ensureDraft() {
    var status = HCT.state.status || {};
    var profile = HCT.state.profile || {};
    draft = { clusters: {}, cores: {}, gpu: { enabled: false, min_khz: null, max_khz: null, governor: null } };
    ((status.cpu && status.cpu.clusters) || []).forEach(function (cluster) {
      draft.clusters[cluster.policy] = { min_khz: null, max_khz: null, governor: null };
    });
    ((profile.cpu && profile.cpu.clusters) || []).forEach(function (cluster) {
      var target = draft.clusters[cluster.policy];
      if (target) {
        target.min_khz = cluster.min_khz;
        target.max_khz = cluster.max_khz;
        target.governor = cluster.governor;
      }
    });
    ((profile.cpu && profile.cpu.cores) || []).forEach(function (core) {
      draft.cores[core.id] = core.online;
    });
    var gpu = profile.gpu || {};
    draft.gpu = {
      enabled: !!gpu.enabled,
      min_khz: gpu.min_khz == null ? null : gpu.min_khz,
      max_khz: gpu.max_khz == null ? null : gpu.max_khz,
      governor: gpu.governor || null
    };
  }

  function clusterList() {
    var status = HCT.state.status || {};
    var probe = HCT.state.probe || {};
    if (status.cpu && status.cpu.clusters && status.cpu.clusters.length) {
      return status.cpu.clusters;
    }
    return ((probe.cpu && probe.cpu.clusters) || []).map(function (cluster) {
      return {
        policy: cluster.policy,
        cpus: cluster.cpus || [],
        present: cluster.present,
        min_khz: cluster.min_khz || 0,
        max_khz: cluster.max_khz || 0,
        cur_khz: cluster.cur_khz || 0,
        governor: cluster.governor || '',
        available_freqs_khz: cluster.freqs_khz || [],
        available_governors: cluster.governors || [],
        overridden_count: 0
      };
    });
  }

  function buildFreqSelect(freqs, value) {
    var select = el('select', 'freq-select');
    select.appendChild(option('', HCT.t('p2.inherit'), value == null));
    freqs
      .slice()
      .sort(function (a, b) {
        return a - b;
      })
      .forEach(function (freq) {
        select.appendChild(option(freq, HCT.fmt.freq(freq), value != null && Number(value) === freq));
      });
    return select;
  }

  function buildGovernorSelect(governors, value) {
    var select = el('select', 'freq-select');
    select.appendChild(option('', HCT.t('p2.inherit'), !value));
    (governors || []).forEach(function (governor) {
      select.appendChild(option(governor, governor, value === governor));
    });
    return select;
  }

  function markDirty() {
    dirty = true;
    renderApplyBar();
  }

  function buildClusterCard(cluster) {
    var card = el('article', 'card cluster-card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = 'Policy ' + cluster.policy;
    head.appendChild(title);
    var badge = el('span', 'badge');
    badge.textContent = cpuRange(cluster.cpus);
    head.appendChild(badge);
    card.appendChild(head);

    var currentRow = el('div', 'row');
    var currentLabel = el('span', 'label');
    currentLabel.textContent = HCT.t('p1.freq');
    var current = el('span', 'mono');
    current.textContent = HCT.fmt.freq(cluster.cur_khz);
    currentRow.appendChild(currentLabel);
    currentRow.appendChild(current);
    card.appendChild(currentRow);

    var draftCluster = draft.clusters[cluster.policy] || { min_khz: null, max_khz: null, governor: null };
    var minRow = el('div', 'field-row');
    var minLabel = el('span', 'label');
    minLabel.textContent = HCT.t('p2.min');
    var minSelect = buildFreqSelect(cluster.available_freqs_khz || [], draftCluster.min_khz);
    minRow.appendChild(minLabel);
    minRow.appendChild(minSelect);
    card.appendChild(minRow);

    var maxRow = el('div', 'field-row');
    var maxLabel = el('span', 'label');
    maxLabel.textContent = HCT.t('p2.max');
    var maxSelect = buildFreqSelect(cluster.available_freqs_khz || [], draftCluster.max_khz);
    maxRow.appendChild(maxLabel);
    maxRow.appendChild(maxSelect);
    card.appendChild(maxRow);

    var govRow = el('div', 'field-row');
    var govLabel = el('span', 'label');
    govLabel.textContent = HCT.t('p2.governor');
    var govSelect = buildGovernorSelect(cluster.available_governors || [], draftCluster.governor);
    govRow.appendChild(govLabel);
    govRow.appendChild(govSelect);
    card.appendChild(govRow);

    var buttons = el('div', 'btn-row cluster-actions');
    var lockMax = el('button', 'btn');
    lockMax.type = 'button';
    lockMax.textContent = HCT.t('p2.lock_max');
    var restore = el('button', 'btn btn-ghost');
    restore.type = 'button';
    restore.textContent = HCT.t('p2.restore_default');
    buttons.appendChild(lockMax);
    buttons.appendChild(restore);
    card.appendChild(buttons);

    minSelect.addEventListener('change', function () {
      draft.clusters[cluster.policy].min_khz = minSelect.value ? Number(minSelect.value) : null;
      markDirty();
    });
    maxSelect.addEventListener('change', function () {
      draft.clusters[cluster.policy].max_khz = maxSelect.value ? Number(maxSelect.value) : null;
      markDirty();
    });
    govSelect.addEventListener('change', function () {
      draft.clusters[cluster.policy].governor = govSelect.value || null;
      markDirty();
    });
    lockMax.addEventListener('click', function () {
      var freqs = (cluster.available_freqs_khz || []).slice().sort(function (a, b) {
        return b - a;
      });
      if (!freqs.length) {
        HCT.toast(HCT.t('p1.not_supported'), 'error');
        return;
      }
      var highest = freqs[0];
      draft.clusters[cluster.policy].min_khz = highest;
      draft.clusters[cluster.policy].max_khz = highest;
      minSelect.value = String(highest);
      maxSelect.value = String(highest);
      markDirty();
    });
    restore.addEventListener('click', function () {
      draft.clusters[cluster.policy] = { min_khz: null, max_khz: null, governor: null };
      minSelect.value = '';
      maxSelect.value = '';
      govSelect.value = '';
      markDirty();
    });

    refs.clusters.push({
      policy: cluster.policy,
      current: current,
      minSelect: minSelect,
      maxSelect: maxSelect,
      govSelect: govSelect
    });
    return card;
  }

  function onlineCount() {
    var cores = (HCT.state.status && HCT.state.status.cpu && HCT.state.status.cpu.cores) || [];
    return cores.filter(function (core) {
      return core.online;
    }).length;
  }

  function offlineReason(core) {
    var status = HCT.state.status || {};
    var cores = (status.cpu && status.cpu.cores) || [];
    if (core.id === 0) {
      return HCT.t('p2.protected_cpu0');
    }
    if (onlineCount() - 1 < 4) {
      return HCT.t('p2.protected_quorum');
    }
    var sameCluster = cores.filter(function (item) {
      return item.cluster === core.cluster;
    });
    var clusterOnline = sameCluster.filter(function (item) {
      return item.online;
    }).length;
    if (clusterOnline - 1 < 1) {
      return HCT.t('p2.protected_cluster');
    }
    return null;
  }

  function onCoreToggle(core, input) {
    if (!input.checked) {
      var reason = offlineReason(core);
      if (reason) {
        input.checked = true;
        HCT.toast(reason, 'error');
        return;
      }
    }
    pendingCores[core.id] = true;
    HCT.busy('core-' + core.id, function () {
      return HCT.call('set-core-online', { cpu: core.id, online: !!input.checked });
    })
      .then(function () {
        HCT.toast(HCT.t('common.success'), 'success');
        return HCT.refreshStatus();
      })
      .catch(function (error) {
        input.checked = !input.checked;
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      })
      .then(function () {
        delete pendingCores[core.id];
      });
  }

  function buildCoresCard() {
    var status = HCT.state.status || {};
    var cores = (status.cpu && status.cpu.cores) || [];
    var card = el('article', 'card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p2.cores');
    var badge = el('span', 'badge core-count');
    badge.textContent = onlineCount() + '/' + cores.length;
    head.appendChild(title);
    head.appendChild(badge);
    card.appendChild(head);

    var list = el('div', 'core-list');
    cores.forEach(function (core) {
      var row = el('div', 'core-row');
      var name = el('span', 'core-name mono');
      name.textContent = 'CPU' + core.id;
      var toggle = el('label', 'switch');
      var input = document.createElement('input');
      input.type = 'checkbox';
      input.checked = !!core.online;
      input.setAttribute('aria-label', 'CPU' + core.id);
      var track = el('span', 'switch-track');
      toggle.appendChild(input);
      toggle.appendChild(track);
      var freq = el('span', 'core-freq mono');
      freq.textContent = HCT.fmt.freq(core.cur_khz);
      var load = el('div', 'core-load');
      var fill = el('div', 'core-load-fill');
      load.appendChild(fill);
      row.appendChild(name);
      row.appendChild(toggle);
      row.appendChild(freq);
      row.appendChild(load);
      list.appendChild(row);
      input.addEventListener('change', function () {
        onCoreToggle(core, input);
      });
      refs.cores.push({
        id: core.id,
        cluster: core.cluster,
        input: input,
        freq: freq,
        fill: fill
      });
    });
    card.appendChild(list);
    return card;
  }

  function buildGpuCard() {
    var status = HCT.state.status || {};
    var probe = HCT.state.probe || {};
    var probeGpu = probe.gpu || {};
    var gpu = status.gpu || {};
    var card = el('article', 'card');
    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t('p2.gpu_title');
    head.appendChild(title);
    card.appendChild(head);

    if (probeGpu.available === false && gpu.available === false) {
      var empty = el('p');
      empty.className = 'empty';
      empty.textContent = HCT.t('p2.gpu_unavailable');
      if (probeGpu.reason) {
        empty.textContent += '（' + probeGpu.reason + '）';
      }
      card.appendChild(empty);
      refs.gpu = null;
      return card;
    }

    var current = el('p', 'card-hint');
    current.textContent =
      HCT.fmt.freq(gpu.cur_khz) +
      (typeof gpu.load_pct === 'number' ? ' · ' + HCT.t('p1.load') + ' ' + HCT.fmt.pct(gpu.load_pct) : '');
    card.appendChild(current);

    var enabledRow = el('div', 'field-row');
    var enabledLabel = el('span', 'label');
    enabledLabel.textContent = HCT.t('common.enabled');
    var enabledSwitch = el('label', 'switch');
    var enabledInput = document.createElement('input');
    enabledInput.type = 'checkbox';
    enabledInput.checked = draft.gpu.enabled;
    var enabledTrack = el('span', 'switch-track');
    enabledSwitch.appendChild(enabledInput);
    enabledSwitch.appendChild(enabledTrack);
    enabledRow.appendChild(enabledLabel);
    enabledRow.appendChild(enabledSwitch);
    card.appendChild(enabledRow);

    var minRow = el('div', 'field-row');
    var minLabel = el('span', 'label');
    minLabel.textContent = HCT.t('p2.min');
    var minInput = el('input', 'freq-input');
    minInput.type = 'number';
    minInput.step = '1000';
    minInput.placeholder = HCT.t('p2.inherit');
    minInput.value = draft.gpu.min_khz == null ? '' : String(draft.gpu.min_khz);
    minRow.appendChild(minLabel);
    minRow.appendChild(minInput);
    card.appendChild(minRow);

    var maxRow = el('div', 'field-row');
    var maxLabel = el('span', 'label');
    maxLabel.textContent = HCT.t('p2.max');
    var maxInput = el('input', 'freq-input');
    maxInput.type = 'number';
    maxInput.step = '1000';
    maxInput.placeholder = HCT.t('p2.inherit');
    maxInput.value = draft.gpu.max_khz == null ? '' : String(draft.gpu.max_khz);
    maxRow.appendChild(maxLabel);
    maxRow.appendChild(maxInput);
    card.appendChild(maxRow);

    var govRow = el('div', 'field-row');
    var govLabel = el('span', 'label');
    govLabel.textContent = HCT.t('p2.governor');
    var govInput = el('input', 'freq-input');
    govInput.type = 'text';
    govInput.placeholder = gpu.governor || HCT.t('p2.inherit');
    govInput.value = draft.gpu.governor || '';
    govRow.appendChild(govLabel);
    govRow.appendChild(govInput);
    card.appendChild(govRow);

    enabledInput.addEventListener('change', function () {
      draft.gpu.enabled = enabledInput.checked;
      markDirty();
    });
    minInput.addEventListener('change', function () {
      draft.gpu.min_khz = minInput.value ? Number(minInput.value) : null;
      markDirty();
    });
    maxInput.addEventListener('change', function () {
      draft.gpu.max_khz = maxInput.value ? Number(maxInput.value) : null;
      markDirty();
    });
    govInput.addEventListener('change', function () {
      draft.gpu.governor = govInput.value || null;
      markDirty();
    });

    refs.gpu = { current: current, minInput: minInput, maxInput: maxInput, govInput: govInput };
    return card;
  }

  function buildPatch() {
    var patch = { cpu: { clusters: [] } };
    // 一定要送「所有」叢集：apply-plan 的 patch 會整組取代 profile.cpu.clusters，
    // 只送變更的那一個會把其他叢集的設定清掉。
    Object.keys(draft.clusters)
      .map(Number)
      .sort(function (a, b) {
        return a - b;
      })
      .forEach(function (policy) {
        var cluster = draft.clusters[policy];
        patch.cpu.clusters.push({
          policy: policy,
          min_khz: cluster.min_khz,
          max_khz: cluster.max_khz,
          governor: cluster.governor
        });
      });
    var profileGpu = (HCT.state.profile && HCT.state.profile.gpu) || {};
    var changed =
      draft.gpu.enabled !== !!profileGpu.enabled ||
      draft.gpu.min_khz !== profileGpu.min_khz ||
      draft.gpu.max_khz !== profileGpu.max_khz ||
      draft.gpu.governor !== (profileGpu.governor || null);
    if (changed) {
      patch.gpu = {
        enabled: draft.gpu.enabled,
        min_khz: draft.gpu.min_khz,
        max_khz: draft.gpu.max_khz,
        governor: draft.gpu.governor
      };
    }
    return patch;
  }

  function showPlan(plan) {
    var ops = (plan && plan.ops) || [];
    var text = ops.length
      ? ops
          .map(function (op) {
            return (
              (op.valid === false ? 'SKIP  ' : 'WRITE ') +
              op.path +
              ': ' +
              op.old +
              ' -> ' +
              op.new +
              ' [' +
              op.source +
              ']'
            );
          })
          .join('\n')
      : HCT.t('p2.no_changes');
    HCT.dialog({
      title: HCT.t('p2.plan_title'),
      body: text,
      actions: [{ label: HCT.t('common.close'), value: null, kind: 'ghost' }]
    });
  }

  function runPlan(dryRun) {
    if (!dirty) {
      HCT.toast(HCT.t('p2.no_changes'));
      return;
    }
    var patch = buildPatch();
    HCT.busy('p2-plan', function () {
      return HCT.call('apply-plan', { patch: patch, dry_run: !!dryRun });
    })
      .then(function (data) {
        if (dryRun) {
          showPlan(data.plan || {});
          return null;
        }
        dirty = false;
        renderApplyBar();
        HCT.toast(HCT.t('common.success'), 'success');
        return Promise.all([HCT.refreshProfile(), HCT.refreshStatus()]);
      })
      .catch(function (error) {
        HCT.toast(error.message || HCT.t('common.failed'), 'error');
      });
  }

  function buildApplyBar() {
    var bar = el('div', 'apply-bar');
    var text = el('span', 'apply-text');
    text.textContent = HCT.t(dirty ? 'common.dirty' : 'p2.applied');
    var preview = el('button', 'btn btn-ghost');
    preview.type = 'button';
    preview.textContent = HCT.t('common.preview');
    var apply = el('button', 'btn btn-primary');
    apply.type = 'button';
    apply.textContent = HCT.t('common.apply');
    preview.addEventListener('click', function () {
      runPlan(true);
    });
    apply.addEventListener('click', function () {
      runPlan(false);
    });
    bar.appendChild(text);
    bar.appendChild(preview);
    bar.appendChild(apply);
    refs.bar = { text: text, preview: preview, apply: apply };
    return bar;
  }

  function renderApplyBar() {
    if (!refs || !refs.bar) {
      return;
    }
    refs.bar.text.textContent = HCT.t(dirty ? 'common.dirty' : 'p2.applied');
    refs.bar.text.classList.toggle('is-dirty', dirty);
    refs.bar.preview.disabled = !dirty;
    refs.bar.apply.disabled = !dirty;
  }

  // ── 場景綁核 ──────────────────────────────────────────────
  function modeLabel(rule) {
    var mode = rule && rule.thermal_mode;
    if (!mode) {
      return HCT.t('p2.inherit');
    }
    return HCT.t('p3.' + mode);
  }

  function loadRules() {
    return HCT.call('app-rule', { sub: 'list' }).then(function (data) {
      scene.global = data.global || null;
      scene.rules = data.rules || [];
      scene.loaded = true;
      renderScenePanel();
    });
  }

  function ruleRow(rule) {
    var row = el('div', 'rule-row');
    var info = el('div', 'rule-info');
    var pkg = el('span', 'rule-pkg mono');
    pkg.textContent = rule.pkg;
    var mode = el('span', 'badge');
    mode.textContent = modeLabel(rule);
    info.appendChild(pkg);
    info.appendChild(mode);
    row.appendChild(info);

    var actions = el('div', 'rule-actions');
    var edit = el('button', 'btn btn-ghost btn-small');
    edit.type = 'button';
    edit.textContent = HCT.t('p2.scene_edit');
    var remove = el('button', 'btn btn-danger btn-small');
    remove.type = 'button';
    remove.textContent = HCT.t('p2.delete_rule');
    edit.addEventListener('click', function () {
      openRuleEditor(rule.pkg, rule);
    });
    remove.addEventListener('click', function () {
      HCT.dialog({
        title: HCT.t('p2.scene_delete_title'),
        body: HCT.t('p2.scene_delete_body', { pkg: rule.pkg }),
        actions: [
          { label: HCT.t('common.cancel'), value: null, kind: 'ghost' },
          { label: HCT.t('common.confirm'), value: true, kind: 'danger' }
        ]
      }).then(function (confirmed) {
        if (!confirmed) {
          return;
        }
        HCT.busy('rule-delete', function () {
          return HCT.call('app-rule', { sub: 'delete', pkg: rule.pkg });
        })
          .then(function () {
            HCT.toast(HCT.t('common.success'), 'success');
            return loadRules();
          })
          .catch(function (error) {
            HCT.toast(error.message || HCT.t('common.failed'), 'error');
          });
      });
    });
    actions.appendChild(edit);
    actions.appendChild(remove);
    row.appendChild(actions);
    return row;
  }

  function renderScenePanel() {
    if (!refs || !refs.scenePanel) {
      return;
    }
    var panel = refs.scenePanel;
    clear(panel);

    var globalRow = el('div', 'rule-row');
    var globalInfo = el('div', 'rule-info');
    var globalTitle = el('span', 'rule-pkg');
    globalTitle.textContent = HCT.t('p2.global_rule');
    var globalMode = el('span', 'badge');
    globalMode.textContent = modeLabel(scene.global);
    globalInfo.appendChild(globalTitle);
    globalInfo.appendChild(globalMode);
    globalRow.appendChild(globalInfo);
    var globalEdit = el('button', 'btn btn-ghost btn-small');
    globalEdit.type = 'button';
    globalEdit.textContent = HCT.t('p2.scene_edit');
    globalEdit.addEventListener('click', function () {
      openRuleEditor('*', scene.global || { pkg: '*' });
    });
    globalRow.appendChild(globalEdit);
    panel.appendChild(globalRow);

    if (!scene.rules.length) {
      var empty = el('p', 'empty');
      empty.textContent = HCT.t('p2.scene_empty');
      panel.appendChild(empty);
    } else {
      scene.rules.forEach(function (rule) {
        panel.appendChild(ruleRow(rule));
      });
    }

    var actions = el('div', 'btn-row scene-actions');
    var add = el('button', 'btn');
    add.type = 'button';
    add.textContent = HCT.t('p2.scene_add');
    add.addEventListener('click', function () {
      openRuleEditor('', null);
    });
    var exportButton = el('button', 'btn btn-ghost');
    exportButton.type = 'button';
    exportButton.textContent = HCT.t('p2.scene_export');
    exportButton.addEventListener('click', exportRules);
    var importButton = el('button', 'btn btn-ghost');
    importButton.type = 'button';
    importButton.textContent = HCT.t('p2.scene_import');
    importButton.addEventListener('click', importRules);
    actions.appendChild(add);
    actions.appendChild(exportButton);
    actions.appendChild(importButton);
    panel.appendChild(actions);
  }

  function buildSceneCard() {
    var card = el('article', 'card scene-card');
    var button = el('button', 'scene-toggle');
    button.type = 'button';
    button.setAttribute('aria-expanded', 'false');
    var title = el('span', 'scene-title');
    title.textContent = HCT.t('p2.scene');
    var chevron = el('span', 'scene-chevron');
    chevron.textContent = '▾';
    button.appendChild(title);
    button.appendChild(chevron);
    card.appendChild(button);

    var panel = el('div', 'scene-panel');
    panel.hidden = true;
    card.appendChild(panel);
    refs.scenePanel = panel;

    button.addEventListener('click', function () {
      scene.open = !scene.open;
      panel.hidden = !scene.open;
      button.setAttribute('aria-expanded', scene.open ? 'true' : 'false');
      chevron.style.transform = scene.open ? 'rotate(180deg)' : '';
      if (scene.open && !scene.loaded) {
        loadRules().catch(function (error) {
          HCT.toast(error.message || HCT.t('common.failed'), 'error');
        });
      }
    });
    return card;
  }

  // 簡易表單面板（規則編輯／匯入／匯出共用）。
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

  function defaultRule(pkg) {
    return {
      pkg: pkg || '',
      enabled: true,
      thermal_mode: null,
      cpu_clusters: [],
      gpu: null,
      affinity: { enabled: false, thread_rules: [] },
      disable_screen_off_scan: false
    };
  }

  function openRuleEditor(pkg, rule) {
    var editing = !!pkg;
    var current = rule || defaultRule(pkg);
    var pkgInput;
    var jsonArea;
    openSheet(
      editing ? HCT.t('p2.scene_edit') : HCT.t('p2.scene_add'),
      HCT.t('p2.save'),
      function (body) {
        var pkgField = el('div', 'field');
        var pkgLabel = el('span', 'label');
        pkgLabel.textContent = 'Package';
        pkgInput = el('input', 'freq-input');
        pkgInput.type = 'text';
        pkgInput.value = current.pkg || (pkg === '*' ? '*' : '');
        pkgInput.disabled = editing;
        pkgField.appendChild(pkgLabel);
        pkgField.appendChild(pkgInput);
        body.appendChild(pkgField);

        var modeField = el('div', 'field');
        var modeLabelNode = el('span', 'label');
        modeLabelNode.textContent = HCT.t('p3.mode');
        var modeSelect = el('select', 'freq-select');
        modeSelect.appendChild(option('', HCT.t('p2.inherit'), !current.thermal_mode));
        ['stock', 'custom', 'bypass'].forEach(function (mode) {
          modeSelect.appendChild(option(mode, HCT.t('p3.' + mode), current.thermal_mode === mode));
        });
        modeField.appendChild(modeLabelNode);
        modeField.appendChild(modeSelect);
        body.appendChild(modeField);

        var jsonField = el('div', 'field');
        var jsonLabel = el('span', 'label');
        jsonLabel.textContent = HCT.t('p2.scene_json');
        jsonArea = document.createElement('textarea');
        jsonArea.className = 'rule-json';
        jsonArea.rows = 10;
        jsonArea.spellcheck = false;
        var copy = JSON.parse(JSON.stringify(current));
        copy.pkg = pkgInput.value;
        jsonArea.value = JSON.stringify(copy, null, 2);
        jsonField.appendChild(jsonLabel);
        jsonField.appendChild(jsonArea);
        body.appendChild(jsonField);

        modeSelect.addEventListener('change', function () {
          try {
            var parsed = JSON.parse(jsonArea.value);
            parsed.thermal_mode = modeSelect.value || null;
            jsonArea.value = JSON.stringify(parsed, null, 2);
          } catch (error) {
            /* JSON 尚未合法：等使用者修正 */
          }
        });
      },
      function () {
        var nextPkg = String(pkgInput.value || '').trim();
        if (!/^(\*|[A-Za-z0-9_.]+)$/.test(nextPkg)) {
          return Promise.reject(new Error(HCT.t('err.bad_arg')));
        }
        var parsed;
        try {
          parsed = JSON.parse(jsonArea.value);
        } catch (error) {
          return Promise.reject(new Error(HCT.t('err.bad_arg')));
        }
        parsed.pkg = nextPkg;
        return HCT.call('app-rule', { sub: 'set', pkg: nextPkg, rule: parsed }).then(function () {
          HCT.toast(HCT.t('common.success'), 'success');
          return Promise.all([loadRules(), HCT.refreshProfile()]);
        });
      }
    );
  }

  function exportRules() {
    var payload = JSON.stringify({ global: scene.global, rules: scene.rules }, null, 2);
    openSheet(
      HCT.t('p2.scene_export'),
      HCT.t('common.copy'),
      function (body) {
        var area = document.createElement('textarea');
        area.className = 'rule-json';
        area.rows = 12;
        area.readOnly = true;
        area.value = payload;
        body.appendChild(area);
        area.addEventListener('focus', function () {
          area.select();
        });
      },
      function () {
        if (global.navigator && global.navigator.clipboard) {
          return global.navigator.clipboard
            .writeText(payload)
            .then(function () {
              HCT.toast(HCT.t('common.copied'), 'success');
            })
            .catch(function () {
              HCT.toast(HCT.t('common.copied'));
            });
        }
        HCT.toast(HCT.t('common.copied'));
        return Promise.resolve();
      }
    );
  }

  function importRules() {
    var area;
    openSheet(
      HCT.t('p2.scene_import'),
      HCT.t('p2.save'),
      function (body) {
        var field = el('div', 'field');
        var label = el('span', 'label');
        label.textContent = HCT.t('p2.scene_json');
        area = document.createElement('textarea');
        area.className = 'rule-json';
        area.rows = 12;
        area.placeholder = '{ "global": {...}, "rules": [...] }';
        field.appendChild(label);
        field.appendChild(area);
        body.appendChild(field);
      },
      function () {
        var parsed;
        try {
          parsed = JSON.parse(area.value);
        } catch (error) {
          return Promise.reject(new Error(HCT.t('err.bad_arg')));
        }
        var tasks = [];
        if (parsed.global) {
          tasks.push(HCT.call('app-rule', { sub: 'set', pkg: '*', rule: parsed.global }));
        }
        (parsed.rules || []).forEach(function (rule) {
          if (rule && rule.pkg) {
            tasks.push(HCT.call('app-rule', { sub: 'set', pkg: rule.pkg, rule: rule }));
          }
        });
        return Promise.all(tasks).then(function () {
          HCT.toast(HCT.t('common.success'), 'success');
          return loadRules();
        });
      }
    );
  }

  function build() {
    var root = document.getElementById('p2-root');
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
    ensureDraft();
    refs = { clusters: [], cores: [], gpu: null, bar: null, scenePanel: null };

    clusterList().forEach(function (cluster) {
      root.appendChild(buildClusterCard(cluster));
    });
    root.appendChild(buildCoresCard());
    root.appendChild(buildGpuCard());
    root.appendChild(buildApplyBar());
    root.appendChild(buildSceneCard());
    built = true;
    renderApplyBar();
    renderStatus();
    if (scene.loaded) {
      renderScenePanel();
    }
  }

  function renderStatus() {
    if (!built || !refs) {
      return;
    }
    var status = HCT.state.status || {};
    var clusters = (status.cpu && status.cpu.clusters) || [];
    refs.clusters.forEach(function (ref) {
      var cluster = clusters.filter(function (item) {
        return item.policy === ref.policy;
      })[0];
      if (cluster) {
        ref.current.textContent = HCT.fmt.freq(cluster.cur_khz);
      }
    });
    var cores = (status.cpu && status.cpu.cores) || [];
    refs.cores.forEach(function (ref) {
      var core = cores.filter(function (item) {
        return item.id === ref.id;
      })[0];
      if (!core) {
        return;
      }
      if (!pendingCores[ref.id] && ref.input.checked !== !!core.online) {
        ref.input.checked = !!core.online;
      }
      ref.freq.textContent = HCT.fmt.freq(core.cur_khz);
      var ratio = Math.max(0, Math.min(1, (core.load_pct || 0) / 100));
      ref.fill.style.transform = 'scaleX(' + ratio.toFixed(3) + ')';
    });
    var badge = document.querySelector('.core-count');
    if (badge) {
      badge.textContent = onlineCount() + '/' + cores.length;
    }
    if (refs.gpu && status.gpu) {
      refs.gpu.current.textContent =
        HCT.fmt.freq(status.gpu.cur_khz) +
        (typeof status.gpu.load_pct === 'number'
          ? ' · ' + HCT.t('p1.load') + ' ' + HCT.fmt.pct(status.gpu.load_pct)
          : '');
    }
  }

  var scheduled = false;
  function scheduleStatus() {
    if (!built || scheduled) {
      return;
    }
    scheduled = true;
    global.requestAnimationFrame(function () {
      scheduled = false;
      renderStatus();
    });
  }

  HCT.pages.register(1, {
    start: function () {
      build();
    },
    render: function () {
      if (built) {
        renderStatus();
      } else {
        build();
      }
    },
    stop: function () {
      /* 保留草稿；回到此頁時重新同步。 */
    }
  });

  HCT.on('status', scheduleStatus);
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
