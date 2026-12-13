/*
 * p1_thermal.js — 第 1 頁：溫度總覽（Phase C3a）
 *
 * 契約 §6.4【第 1 頁】：
 *  - 三張大卡：CPU、GPU、電池；大字數值 + 色階 + 60 秒趨勢線；
 *  - CPU 卡可展開各叢集（小/中/大/超大核、DSU）；
 *  - GPU 卡顯示溫度 + 頻率 + 負載；電池卡顯示溫度 + 電量 + 電流/功率 + 狀態；
 *  - 感測器不存在時顯示「此機型不支援」，不是空白或 0；
 *  - 右上角顯示「距熔斷 N°C」，接近時轉警示色。
 *
 * 資料來源只有 HCT.state.status（core.js 每秒刷新）；本檔不自己發請求。
 * 所有文字用 textContent，數值更新用 transform / 屬性，不重建 DOM。
 */
(function (global) {
  'use strict';

  var HCT = global.HCT;
  if (!HCT || !HCT.pages) {
    return;
  }

  var CPU_CATEGORIES = ['cpu_little', 'cpu_mid', 'cpu_big', 'cpu_prime', 'dsu'];
  var CLUSTER_KEYS = {
    cpu_little: 'p1.cluster_little',
    cpu_mid: 'p1.cluster_mid',
    cpu_big: 'p1.cluster_big',
    cpu_prime: 'p1.cluster_prime',
    dsu: 'p1.cluster_dsu'
  };

  var built = false;
  var scheduled = false;
  var lastSampleMs = 0;
  var expanded = false;
  var history = { cpu: [], gpu: [], battery: [] };
  var refs = null;

  function el(tag, className) {
    var node = document.createElement(tag);
    if (className) {
      node.className = className;
    }
    return node;
  }

  function svgEl(tag, className) {
    var node = document.createElementNS('http://www.w3.org/2000/svg', tag);
    if (className) {
      node.setAttribute('class', className);
    }
    return node;
  }

  function finite(value) {
    return typeof value === 'number' && isFinite(value);
  }

  function zoneList(status) {
    return status && status.thermal && Array.isArray(status.thermal.zones)
      ? status.thermal.zones
      : [];
  }

  /** 指定類別中「有效」的最高溫；沒有回 null。 */
  function maxTemp(zones, categories) {
    var best = null;
    for (var index = 0; index < zones.length; index += 1) {
      var zone = zones[index];
      if (!zone || !zone.valid || categories.indexOf(zone.category) < 0) {
        continue;
      }
      if (finite(zone.temp_c) && (best === null || zone.temp_c > best)) {
        best = zone.temp_c;
      }
    }
    return best;
  }

  function categoryTemp(zones, category) {
    return maxTemp(zones, [category]);
  }

  function batteryTemp(status) {
    if (status && status.battery && finite(status.battery.temp_c)) {
      return status.battery.temp_c;
    }
    return maxTemp(zoneList(status), ['battery']);
  }

  function gpuTemp(status) {
    if (status && status.gpu && finite(status.gpu.temp_c)) {
      return status.gpu.temp_c;
    }
    return maxTemp(zoneList(status), ['gpu']);
  }

  function batteryStatusText(status) {
    var raw = status && status.battery ? String(status.battery.status || '') : '';
    switch (raw) {
      case 'Charging':
        return HCT.t('p1.charging');
      case 'Discharging':
        return HCT.t('p1.discharging');
      case 'Full':
        return HCT.t('p1.full');
      case 'Not charging':
      case 'NotCharging':
        return HCT.t('p1.not_charging');
      case '':
        return HCT.t('common.unknown');
      default:
        return raw;
    }
  }

  function makeCard(options) {
    var card = el('article', 'card temp-card');
    card.setAttribute('role', 'group');
    card.setAttribute('data-card', options.key);
    if (options.interactive !== false) {
      card.classList.add('is-interactive');
    }

    var head = el('div', 'card-head');
    var title = el('h3', 'card-title');
    title.textContent = HCT.t(options.titleKey);
    head.appendChild(title);

    var distance = el('span', 'pill distance');
    distance.hidden = true;
    head.appendChild(distance);
    card.appendChild(head);

    var main = el('div', 'temp-main');
    var value = el('span', 'temp-xl temp-unknown');
    value.textContent = '—';
    main.appendChild(value);
    var unit = el('span', 'temp-unit');
    unit.textContent = '°C';
    main.appendChild(unit);
    card.appendChild(main);

    var meta = el('p', 'card-hint meta');
    card.appendChild(meta);

    var spark = svgEl('svg', 'spark ' + (options.sparkClass || ''));
    spark.setAttribute('viewBox', '0 0 100 28');
    spark.setAttribute('preserveAspectRatio', 'none');
    spark.setAttribute('aria-hidden', 'true');
    var line = svgEl('polyline', 'spark-line');
    spark.appendChild(line);
    var dot = svgEl('circle', 'spark-dot');
    dot.setAttribute('r', '1.6');
    dot.setAttribute('cx', '-10');
    dot.setAttribute('cy', '-10');
    spark.appendChild(dot);
    card.appendChild(spark);

    var meter = null;
    if (options.meter) {
      var meterWrap = el('div', 'meter');
      meter = el('div', 'meter-fill ' + (options.meterClass || ''));
      meterWrap.appendChild(meter);
      card.appendChild(meterWrap);
    }

    var panel = null;
    var expandButton = null;
    if (options.expandable) {
      expandButton = el('button', 'btn btn-ghost expand');
      expandButton.type = 'button';
      expandButton.setAttribute('aria-expanded', 'false');
      expandButton.textContent = HCT.t('p1.expand');
      card.appendChild(expandButton);

      panel = el('div', 'cluster-panel');
      panel.hidden = true;
      var rows = {};
      CPU_CATEGORIES.forEach(function (category) {
        var row = el('div', 'row cluster-row');
        var label = el('span', 'label');
        label.textContent = HCT.t(CLUSTER_KEYS[category]);
        var val = el('span', 'mono');
        val.textContent = '—';
        row.appendChild(label);
        row.appendChild(val);
        panel.appendChild(row);
        rows[category] = { label: label, value: val };
      });
      card.appendChild(panel);

      expandButton.addEventListener('click', function () {
        expanded = !expanded;
        panel.hidden = !expanded;
        expandButton.setAttribute('aria-expanded', expanded ? 'true' : 'false');
        expandButton.textContent = HCT.t(expanded ? 'p1.collapse' : 'p1.expand');
      });
    }

    card.addEventListener('pointermove', function (event) {
      var rect = card.getBoundingClientRect();
      if (!rect.width || !rect.height) {
        return;
      }
      card.style.setProperty('--mx', ((event.clientX - rect.left) / rect.width) * 100 + '%');
      card.style.setProperty('--my', ((event.clientY - rect.top) / rect.height) * 100 + '%');
    });

    return {
      card: card,
      title: title,
      distance: distance,
      value: value,
      meta: meta,
      line: line,
      dot: dot,
      spark: spark,
      meter: meter,
      panel: panel,
      expandButton: expandButton,
      rows: rows,
      key: options.key
    };
  }

  function build() {
    if (built) {
      return;
    }
    var root = document.getElementById('p1-root');
    if (!root) {
      return;
    }
    root.textContent = '';
    refs = {
      cpu: makeCard({ key: 'cpu', titleKey: 'p1.cpu', sparkClass: 'spark-cpu', expandable: true }),
      gpu: makeCard({ key: 'gpu', titleKey: 'p1.gpu', sparkClass: 'spark-gpu' }),
      battery: makeCard({
        key: 'battery',
        titleKey: 'p1.battery',
        sparkClass: 'spark-battery',
        meter: true,
        meterClass: 'meter-battery'
      })
    };
    root.appendChild(refs.cpu.card);
    root.appendChild(refs.gpu.card);
    root.appendChild(refs.battery.card);
    built = true;
    render();
  }

  function record(status) {
    if (!status || status.sample_ms === lastSampleMs) {
      return;
    }
    lastSampleMs = status.sample_ms;
    var zones = zoneList(status);
    var points = {
      cpu: maxTemp(zones, CPU_CATEGORIES),
      gpu: gpuTemp(status),
      battery: batteryTemp(status)
    };
    ['cpu', 'gpu', 'battery'].forEach(function (key) {
      if (finite(points[key])) {
        history[key].push(points[key]);
        if (history[key].length > 60) {
          history[key].shift();
        }
      }
    });
  }

  function drawSpark(card, values) {
    if (!card || !card.line || !card.dot) {
      return;
    }
    if (values.length < 2) {
      card.line.setAttribute('points', '');
      card.dot.setAttribute('cx', '-10');
      card.dot.setAttribute('cy', '-10');
      return;
    }
    var width = 100;
    var height = 28;
    var pad = 3;
    var min = Math.min.apply(null, values);
    var max = Math.max.apply(null, values);
    if (max - min < 2) {
      min -= 1;
      max += 1;
    }
    var span = max - min;
    var step = (width - pad * 2) / (values.length - 1);
    var points = [];
    var lastX = pad;
    var lastY = height - pad;
    for (var index = 0; index < values.length; index += 1) {
      var x = pad + step * index;
      var y = height - pad - ((values[index] - min) / span) * (height - pad * 2);
      points.push(x.toFixed(2) + ',' + y.toFixed(2));
      lastX = x;
      lastY = y;
    }
    card.line.setAttribute('points', points.join(' '));
    card.dot.setAttribute('cx', lastX.toFixed(2));
    card.dot.setAttribute('cy', lastY.toFixed(2));
  }

  function setTemperature(card, temp, limit) {
    if (!finite(temp)) {
      card.card.classList.add('is-unsupported');
      card.value.textContent = '—';
      card.value.className = 'temp-xl temp-unknown';
      card.meta.textContent = HCT.t('p1.not_supported');
      card.distance.hidden = true;
      card.spark.classList.add('hidden');
      if (card.expandButton) {
        card.expandButton.hidden = true;
      }
      if (card.panel) {
        card.panel.hidden = true;
      }
      card.card.setAttribute('aria-label', card.title.textContent + ' ' + HCT.t('p1.not_supported'));
      return;
    }
    card.card.classList.remove('is-unsupported');
    card.value.textContent = HCT.fmt.temp(temp).replace('°C', '');
    card.value.className = 'temp-xl ' + HCT.fmt.tempClass(temp);
    card.spark.classList.remove('hidden');
    if (card.expandButton) {
      card.expandButton.hidden = false;
    }
    if (card.panel) {
      card.panel.hidden = !expanded;
    }

    if (finite(limit)) {
      var gap = limit - temp;
      card.distance.hidden = false;
      card.distance.textContent = HCT.t('p1.distance', { n: gap.toFixed(1) });
      card.distance.classList.toggle('distance-near', gap <= 5 && gap > 0);
      card.distance.classList.toggle('distance-danger', gap <= 0);
    } else {
      card.distance.hidden = true;
    }
    card.card.setAttribute('aria-label', card.title.textContent + ' ' + HCT.fmt.temp(temp));
  }

  function renderCpu(status, zones) {
    var card = refs.cpu;
    var limit = status.limits ? status.limits.cpu_temp_c : null;
    var temp = maxTemp(zones, CPU_CATEGORIES);
    setTemperature(card, temp, limit);
    if (card.title) {
      card.title.textContent = HCT.t('p1.cpu');
    }
    if (card.expandButton) {
      card.expandButton.textContent = HCT.t(expanded ? 'p1.collapse' : 'p1.expand');
      card.expandButton.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    }
    if (card.panel && card.rows) {
      CPU_CATEGORIES.forEach(function (category) {
        var value = categoryTemp(zones, category);
        var entry = card.rows[category];
        if (entry) {
          entry.label.textContent = HCT.t(CLUSTER_KEYS[category]);
          entry.value.textContent = finite(value) ? HCT.fmt.temp(value) : '—';
        }
      });
    }
    if (finite(temp)) {
      var load = status.cpu && finite(status.cpu.load_pct) ? HCT.fmt.pct(status.cpu.load_pct) : '—';
      card.meta.textContent = HCT.t('p1.load') + ' ' + load;
    }
    drawSpark(card, history.cpu);
  }

  function renderGpu(status) {
    var card = refs.gpu;
    if (card.title) {
      card.title.textContent = HCT.t('p1.gpu');
    }
    var gpu = status.gpu || {};
    var temp = gpuTemp(status);
    var limit = status.limits ? status.limits.gpu_temp_c : null;
    setTemperature(card, temp, limit);

    if (gpu.available === false) {
      card.card.classList.add('is-unsupported');
      card.value.textContent = '—';
      card.value.className = 'temp-xl temp-unknown';
      card.meta.textContent = HCT.t('p2.gpu_unavailable');
      card.distance.hidden = true;
      card.spark.classList.add('hidden');
      return;
    }
    if (finite(temp)) {
      var parts = [];
      if (finite(gpu.cur_khz)) {
        parts.push(HCT.fmt.freq(gpu.cur_khz));
      }
      if (finite(gpu.load_pct)) {
        parts.push(HCT.t('p1.load') + ' ' + HCT.fmt.pct(gpu.load_pct));
      }
      card.meta.textContent = parts.join(' · ') || '—';
    }
    drawSpark(card, history.gpu);
  }

  function renderBattery(status) {
    var card = refs.battery;
    if (card.title) {
      card.title.textContent = HCT.t('p1.battery');
    }
    var battery = status.battery || {};
    var temp = batteryTemp(status);
    var limit = status.limits ? status.limits.battery_temp_c : null;
    setTemperature(card, temp, limit);

    if (finite(temp)) {
      var parts = [];
      if (finite(battery.level_pct)) {
        parts.push(HCT.fmt.pct(battery.level_pct));
      }
      if (finite(battery.power_w)) {
        parts.push(HCT.fmt.power(battery.power_w));
      }
      if (finite(battery.current_ma)) {
        parts.push(HCT.fmt.current(battery.current_ma));
      }
      var label = batteryStatusText(status);
      if (label) {
        parts.push(label);
      }
      card.meta.textContent = parts.join(' · ') || '—';
    }

    if (card.meter && finite(battery.level_pct)) {
      var ratio = Math.max(0, Math.min(1, battery.level_pct / 100));
      card.meter.style.transform = 'scaleX(' + ratio.toFixed(3) + ')';
    }
    drawSpark(card, history.battery);
  }

  function render() {
    if (!built) {
      return;
    }
    var status = HCT.state.status;
    if (!status) {
      return;
    }
    var zones = zoneList(status);
    renderCpu(status, zones);
    renderGpu(status);
    renderBattery(status);
  }

  function schedule() {
    if (!built || scheduled) {
      return;
    }
    scheduled = true;
    global.requestAnimationFrame(function () {
      scheduled = false;
      render();
    });
  }

  HCT.pages.register(0, {
    start: function () {
      build();
      record(HCT.state.status);
      schedule();
    },
    render: schedule,
    stop: function () {
      /* 停止輪詢由 core 控制；DOM 與歷史保留，切回時立即重畫。 */
    }
  });

  HCT.on('status', function (status) {
    record(status);
    if (built) {
      schedule();
    }
  });

  HCT.on('lang', function () {
    if (built) {
      schedule();
    }
  });
})(typeof window !== 'undefined' ? window : this);
