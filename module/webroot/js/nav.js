/*
 * nav.js — 可拖動的「液態玻璃膠囊」導航列（Phase C 第一批）
 *
 * 契約 §12.5 要求的行為（缺一不可）：
 *  1. 手指滑頁時鏡片連續跟隨（不是停下來才跳）。
 *  2. 按住拖動鏡片時，頁面同步橫向移動（拖動期間關閉 scroll-snap）。
 *  3. 放開後用略欠阻尼彈簧吸附（k=220, c=24），可依慣性跳頁。
 *  4. 點擊與拖動以 6px 區分。
 *  5. 拖動時鏡片依速度拉伸（上限 +35%），按住時放大 1.12 倍。
 *  6. 跨頁震動回饋（navigator.vibrate(8)，不支援則略過）。
 *  7. 與頁面內手勢不衝突（touch-action:none + setPointerCapture）。
 *  8. 單一 driver 旗標（'pager' | 'drag' | 'spring'）避免回饋迴圈。
 *  9. 減少動態 / 關閉特效時退化為直接定位，但仍可拖、可點。
 * 10. role=tablist/tab + aria-selected + 左右方向鍵。
 *
 * 這個檔案不依賴任何外部資源；圖示是固定的 inline SVG 字串（非使用者資料），
 * 是契約允許使用 innerHTML 的唯一情況。
 */
(function (global) {
  'use strict';

  var HCT = (global.HCT = global.HCT || {});
  var PAGES = 4;
  var DEFAULT_LABELS = ['溫度', 'CPU', '溫控', '設定'];

  // 固定圖示（24x24、stroke 風格）；不可換成外部字型或圖片。
  var ICONS = [
    // 溫度計
    '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M12 4.5a1.8 1.8 0 0 1 1.8 1.8v7.1a4.3 4.3 0 1 1-3.6 0V6.3A1.8 1.8 0 0 1 12 4.5Z"/><path d="M12 9v6"/><path d="M9.6 6.6h1.2M9.6 9h1.2"/></svg>',
    // CPU
    '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><rect x="7" y="7" width="10" height="10" rx="2"/><path d="M10 10h4v4h-4z"/><path d="M10 3v2M14 3v2M10 19v2M14 19v2M3 10h2M3 14h2M19 10h2M19 14h2"/></svg>',
    // 溫控（火焰）
    '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3c3.2 4 5.2 6.3 5.2 9a5.2 5.2 0 1 1-10.4 0C6.8 9.3 8.8 7 12 3Z"/><path d="M12 12.2c1.3 1.6 1.9 2.4 1.9 3.4a1.9 1.9 0 1 1-3.8 0c0-1 .6-1.8 1.9-3.4Z"/></svg>',
    // 設定（滑桿）
    '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M4 7h7M15 7h5M4 12h3M11 12h9M4 17h9M17 17h3"/><circle cx="13" cy="7" r="2"/><circle cx="7" cy="12" r="2"/><circle cx="15" cy="17" r="2"/></svg>'
  ];

  function clamp(value, min, max) {
    return Math.min(max, Math.max(min, value));
  }

  function make(tag, className) {
    var node = document.createElement(tag);
    if (className) {
      node.className = className;
    }
    return node;
  }

  function prefersReducedMotion() {
    if (global.matchMedia && global.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      return true;
    }
    return document.documentElement.classList.contains('reduce-effects');
  }

  /**
   * 建立並回傳導航控制器。
   * @param {Object} options
   *  - pager: CSS 選擇器或元素（必填）
   *  - labels: 4 個字串的陣列或回傳陣列的函式
   *  - initialPage: 0~3
   *  - reduceMotion: true/false（預設跟隨系統與 reduce-effects class）
   *  - vibrate: 是否震動（預設 true）
   *  - onPageChanged: (index) => void
   *  - container: 掛載容器（預設 body）
   */
  HCT.nav = {
    mount: function (options) {
      var opts = options || {};
      var pager =
        typeof opts.pager === 'string'
          ? document.querySelector(opts.pager)
          : opts.pager;
      if (!pager) {
        throw new Error('HCT.nav: 找不到 pager 元素');
      }

      var labelSource = opts.labels || DEFAULT_LABELS;
      function currentLabels() {
        var value = typeof labelSource === 'function' ? labelSource() : labelSource;
        if (!Array.isArray(value) || value.length !== PAGES) {
          return DEFAULT_LABELS.slice();
        }
        return value.slice(0, PAGES).map(function (text) {
          return String(text == null ? '' : text);
        });
      }

      var initialPage = clamp(Number(opts.initialPage) || 0, 0, PAGES - 1);
      var vibrateEnabled = opts.vibrate !== false;
      var onPageChanged = typeof opts.onPageChanged === 'function' ? opts.onPageChanged : null;

      // ── DOM ──────────────────────────────────────────────
      var nav = make('nav', 'glass-nav');
      nav.setAttribute('role', 'tablist');
      nav.setAttribute('aria-label', '頁面導航');
      nav.setAttribute('data-pos', 'bottom');

      var inner = make('div', 'nav-inner');
      var lens = make('div', 'lens');
      lens.setAttribute('aria-hidden', 'true');
      inner.appendChild(lens);

      function buildLayer(active) {
        var layer = make('div', active ? 'labels labels-active' : 'labels');
        if (active) {
          layer.setAttribute('aria-hidden', 'true');
        }
        for (var index = 0; index < PAGES; index += 1) {
          var tab = document.createElement(active ? 'div' : 'button');
          tab.className = 'tab';
          tab.setAttribute('data-page', String(index));
          if (active) {
            tab.setAttribute('aria-hidden', 'true');
          } else {
            tab.type = 'button';
            tab.setAttribute('role', 'tab');
            tab.setAttribute('aria-selected', index === initialPage ? 'true' : 'false');
            tab.setAttribute('tabindex', index === initialPage ? '0' : '-1');
          }
          var icon = make('span', 'nav-icon');
          // 固定模板、不含任何外部資料（契約允許的唯一 innerHTML 用法）。
          icon.innerHTML = ICONS[index] || '';
          var text = make('span', 'nav-label');
          text.textContent = currentLabels()[index];
          tab.appendChild(icon);
          tab.appendChild(text);
          layer.appendChild(tab);
        }
        return layer;
      }

      var labels = buildLayer(false);
      var labelsActive = buildLayer(true);
      inner.appendChild(labels);
      inner.appendChild(labelsActive);
      nav.appendChild(inner);
      (opts.container || document.body).appendChild(nav);

      // ── 狀態 ─────────────────────────────────────────────
      var pos = initialPage; // 連續位置（單位：頁）
      var vel = 0; // 頁/秒
      var driver = 'pager'; // 'pager' | 'drag' | 'spring'
      var raf = 0;
      var down = false;
      var moved = false;
      var dragging = false; // 用於按住放大
      var startX = 0;
      var lastX = 0;
      var lastTime = 0;
      var lastPage = initialPage;
      var destroyed = false;

      function cellWidth() {
        var width = inner.clientWidth || nav.clientWidth - 12;
        return Math.max(width / PAGES, 1);
      }

      function reduced() {
        return opts.reduceMotion === true || (opts.reduceMotion !== false && prefersReducedMotion());
      }

      function render() {
        if (destroyed) {
          return;
        }
        var width = cellWidth();
        var stretch = reduced() ? 0 : Math.min(Math.abs(vel) * 0.1, 0.35);
        var press = dragging ? 1.12 : 1;
        var scaleX = press * (1 + stretch);
        var scaleY = press * (1 - stretch * 0.6);
        lens.style.transform =
          'translate3d(' + pos * width + 'px,0,0) scale(' + scaleX.toFixed(4) + ',' + scaleY.toFixed(4) + ')';
        nav.style.setProperty('--lens-x', pos * width + 'px');
        nav.style.setProperty('--lens-w', width + 'px');
      }

      function pageWidth() {
        return pager.clientWidth || pager.offsetWidth || global.innerWidth || 1;
      }

      function syncPager() {
        pager.scrollLeft = pos * pageWidth();
      }

      function updateAria(page) {
        var tabs = labels.querySelectorAll('.tab');
        for (var index = 0; index < tabs.length; index += 1) {
          var selected = index === page;
          tabs[index].setAttribute('aria-selected', selected ? 'true' : 'false');
          tabs[index].setAttribute('tabindex', selected ? '0' : '-1');
        }
      }

      function finish() {
        pager.style.scrollSnapType = 'x mandatory';
        driver = 'pager';
        var page = clamp(Math.round(pos), 0, PAGES - 1);
        if (page !== lastPage) {
          lastPage = page;
          if (vibrateEnabled && global.navigator && typeof global.navigator.vibrate === 'function') {
            try {
              global.navigator.vibrate(8);
            } catch (error) {
              /* 忽略：部分 WebView 會拒絕對話外的震動 */
            }
          }
        }
        updateAria(page);
        if (onPageChanged) {
          onPageChanged(page);
        }
        try {
          document.dispatchEvent(new CustomEvent('hct:page', { detail: { page: page } }));
        } catch (error) {
          /* CustomEvent 不可用時略過（極舊 WebView） */
        }
      }

      function springTo(target, animate) {
        var goal = clamp(target, 0, PAGES - 1);
        cancelAnimationFrame(raf);
        driver = 'spring';
        pager.style.scrollBehavior = 'auto';
        pager.style.scrollSnapType = 'none';
        if (animate === false || reduced()) {
          pos = goal;
          vel = 0;
          render();
          syncPager();
          finish();
          return;
        }
        var k = 220;
        var c = 24;
        var last = performance.now();
        var step = function (now) {
          var dt = Math.min((now - last) / 1000, 0.032);
          last = now;
          vel += (-k * (pos - goal) - c * vel) * dt;
          pos += vel * dt;
          render();
          syncPager();
          if (Math.abs(vel) < 0.01 && Math.abs(pos - goal) < 0.001) {
            pos = goal;
            vel = 0;
            render();
            syncPager();
            finish();
            return;
          }
          raf = requestAnimationFrame(step);
        };
        raf = requestAnimationFrame(step);
      }

      function goTo(page, animate) {
        springTo(page, animate !== false);
      }

      // ── 事件 ─────────────────────────────────────────────
      function onScroll() {
        if (driver !== 'pager') {
          return;
        }
        pos = pager.scrollLeft / pageWidth();
        vel = 0;
        render();
      }

      function onPointerDown(event) {
        if (event.pointerType === 'mouse' && event.button !== 0) {
          return;
        }
        down = true;
        moved = false;
        dragging = true;
        startX = lastX = event.clientX;
        lastTime = event.timeStamp || performance.now();
        vel = 0;
        cancelAnimationFrame(raf);
        nav.classList.add('pressed');
        if (typeof nav.setPointerCapture === 'function') {
          try {
            nav.setPointerCapture(event.pointerId);
          } catch (error) {
            /* 指標捕獲失敗不影響基礎操作 */
          }
        }
        render();
      }

      function onPointerMove(event) {
        if (!down) {
          return;
        }
        var x = event.clientX;
        if (!moved && Math.abs(x - startX) < 6) {
          return;
        }
        if (!moved) {
          moved = true;
          driver = 'drag';
          pager.style.scrollSnapType = 'none';
          cancelAnimationFrame(raf);
        }
        var width = cellWidth();
        var dx = x - lastX;
        var now = event.timeStamp || performance.now();
        var dt = Math.max(now - lastTime, 1) / 1000;
        vel = vel * 0.6 + (dx / width / dt) * 0.4;
        pos = clamp(pos + dx / width, 0, PAGES - 1);
        lastX = x;
        lastTime = now;
        render();
        syncPager();
      }

      function release(event) {
        if (!down) {
          return;
        }
        down = false;
        dragging = false;
        nav.classList.remove('pressed');
        if (!moved) {
          var rect = inner.getBoundingClientRect();
          var index = clamp(Math.floor((event.clientX - rect.left) / cellWidth()), 0, PAGES - 1);
          springTo(index);
          return;
        }
        springTo(clamp(Math.round(pos + vel * 0.15), 0, PAGES - 1));
      }

      function onPointerUp(event) {
        release(event);
      }

      function onPointerCancel(event) {
        release(event);
      }

      function onClick(event) {
        var button = event.target.closest ? event.target.closest('.tab') : null;
        if (!button) {
          return;
        }
        // 只處理鍵盤/輔助技術（detail === 0）；指標點擊由 pointerup 處理，避免重複彈簧。
        if (event.detail !== 0) {
          return;
        }
        var page = Number(button.getAttribute('data-page'));
        if (!isNaN(page)) {
          goTo(page);
        }
      }

      function onKeyDown(event) {
        if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') {
          return;
        }
        event.preventDefault();
        var page = clamp(lastPage + (event.key === 'ArrowRight' ? 1 : -1), 0, PAGES - 1);
        goTo(page);
        var target = labels.querySelector('.tab[data-page="' + page + '"]');
        if (target) {
          target.focus();
        }
      }

      function onResize() {
        render();
        pager.scrollLeft = pos * pageWidth();
      }

      pager.addEventListener('scroll', onScroll, { passive: true });
      nav.addEventListener('pointerdown', onPointerDown);
      nav.addEventListener('pointermove', onPointerMove);
      nav.addEventListener('pointerup', onPointerUp);
      nav.addEventListener('pointercancel', onPointerCancel);
      nav.addEventListener('keydown', onKeyDown);
      labels.addEventListener('click', onClick);
      global.addEventListener('resize', onResize);

      // 初始定位（等版面完成後再量寬度）。
      requestAnimationFrame(function () {
        pager.style.scrollBehavior = 'auto';
        pager.scrollLeft = initialPage * pageWidth();
        pos = initialPage;
        render();
        updateAria(initialPage);
      });

      return {
        element: nav,
        getPage: function () {
          return clamp(Math.round(pos), 0, PAGES - 1);
        },
        goTo: goTo,
        setPosition: function (position) {
          nav.setAttribute('data-pos', position === 'top' ? 'top' : 'bottom');
          render();
        },
        setLabels: function (next) {
          labelSource = next || DEFAULT_LABELS;
          var values = currentLabels();
          var nodes = nav.querySelectorAll('.nav-label');
          for (var index = 0; index < nodes.length && index < values.length; index += 1) {
            nodes[index].textContent = values[index];
          }
        },
        isDragging: function () {
          return dragging;
        },
        destroy: function () {
          destroyed = true;
          cancelAnimationFrame(raf);
          pager.removeEventListener('scroll', onScroll);
          nav.removeEventListener('pointerdown', onPointerDown);
          nav.removeEventListener('pointermove', onPointerMove);
          nav.removeEventListener('pointerup', onPointerUp);
          nav.removeEventListener('pointercancel', onPointerCancel);
          nav.removeEventListener('keydown', onKeyDown);
          labels.removeEventListener('click', onClick);
          global.removeEventListener('resize', onResize);
          if (nav.parentNode) {
            nav.parentNode.removeChild(nav);
          }
        }
      };
    }
  };
})(typeof window !== 'undefined' ? window : this);
