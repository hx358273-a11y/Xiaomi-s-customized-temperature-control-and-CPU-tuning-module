/*
 * picker.js — 後端驅動的目錄選擇器（Phase C3d）
 *
 * 契約 §6.6：WebView 沒有原生「選擇資料夾」對話框，因此用 `fs-list` 列出子目錄、
 * `fs-mkdir` 建立資料夾。只列目錄、不讀檔案；不可寫的資料夾以灰色呈現並禁止選擇。
 *
 * 用法：
 *   HCT.picker.open({ start: '/sdcard/Download', title: '…' }).then(dir => …);
 * resolve：選到的絕對路徑；取消則 null。
 */
(function (global) {
  'use strict';

  var HCT = global.HCT;
  if (!HCT) {
    return;
  }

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

  function segments(path) {
    var parts = String(path || '').split('/').filter(function (part) {
      return part.length > 0;
    });
    var built = [];
    var current = '';
    parts.forEach(function (part) {
      current += '/' + part;
      built.push({ name: part, path: current });
    });
    return built;
  }

  HCT.picker = {
    open: function (options) {
      var opts = options || {};
      return new Promise(function (resolve) {
        var state = { dir: opts.start || '/sdcard/Download', closed: false };
        var overlay = el('div', 'dialog-overlay');
        var panel = el('div', 'dialog picker-dialog');
        panel.setAttribute('role', 'dialog');
        panel.setAttribute('aria-modal', 'true');

        var title = el('h2', 'dialog-title');
        title.textContent = opts.title || HCT.t('picker.title');
        panel.appendChild(title);

        var crumbs = el('div', 'breadcrumb');
        panel.appendChild(crumbs);

        var list = el('div', 'picker-list');
        panel.appendChild(list);

        var newRow = el('div', 'picker-new');
        newRow.hidden = true;
        var nameInput = el('input', 'freq-input');
        nameInput.type = 'text';
        nameInput.placeholder = HCT.t('picker.new_folder');
        var createButton = el('button', 'btn btn-small');
        createButton.type = 'button';
        createButton.textContent = HCT.t('common.confirm');
        var cancelNew = el('button', 'btn btn-ghost btn-small');
        cancelNew.type = 'button';
        cancelNew.textContent = HCT.t('common.cancel');
        newRow.appendChild(nameInput);
        newRow.appendChild(createButton);
        newRow.appendChild(cancelNew);
        panel.appendChild(newRow);

        var footer = el('div', 'dialog-actions picker-actions');
        var upButton = el('button', 'btn btn-ghost');
        upButton.type = 'button';
        upButton.textContent = HCT.t('picker.up');
        var newButton = el('button', 'btn btn-ghost');
        newButton.type = 'button';
        newButton.textContent = HCT.t('picker.new_folder');
        var cancelButton = el('button', 'btn btn-ghost');
        cancelButton.type = 'button';
        cancelButton.textContent = HCT.t('common.cancel');
        var chooseButton = el('button', 'btn btn-primary');
        chooseButton.type = 'button';
        chooseButton.textContent = HCT.t('picker.choose');
        footer.appendChild(upButton);
        footer.appendChild(newButton);
        footer.appendChild(cancelButton);
        footer.appendChild(chooseButton);
        panel.appendChild(footer);

        overlay.appendChild(panel);
        document.body.appendChild(overlay);

        function close(value) {
          if (state.closed) {
            return;
          }
          state.closed = true;
          document.onkeydown = null;
          if (overlay.parentNode) {
            overlay.parentNode.removeChild(overlay);
          }
          resolve(value);
        }

        function renderCrumbs() {
          clear(crumbs);
          var root = el('button', 'crumb');
          root.type = 'button';
          root.textContent = '/';
          root.addEventListener('click', function () {
            load('/');
          });
          crumbs.appendChild(root);
          segments(state.dir).forEach(function (segment) {
            var separator = el('span', 'crumb-sep');
            separator.textContent = '/';
            crumbs.appendChild(separator);
            var button = el('button', 'crumb');
            button.type = 'button';
            button.textContent = segment.name;
            button.addEventListener('click', function () {
              load(segment.path);
            });
            crumbs.appendChild(button);
          });
        }

        function renderList(data) {
          clear(list);
          if (!data.readable) {
            var denied = el('p', 'empty');
            denied.textContent = HCT.t('picker.not_writable');
            list.appendChild(denied);
            return;
          }
          if (!data.dirs || !data.dirs.length) {
            var empty = el('p', 'empty');
            empty.textContent = HCT.t('picker.empty');
            list.appendChild(empty);
            return;
          }
          data.dirs.forEach(function (dir) {
            var row = el('button', 'picker-item');
            row.type = 'button';
            row.disabled = !dir.writable;
            var name = el('span', 'picker-name');
            name.textContent = dir.name;
            row.appendChild(name);
            if (!dir.writable) {
              var badge = el('span', 'badge badge-warn');
              badge.textContent = HCT.t('picker.not_writable');
              row.appendChild(badge);
            }
            row.addEventListener('click', function () {
              if (!dir.writable) {
                return;
              }
              load(dir.path);
            });
            list.appendChild(row);
          });
        }

        function load(dir) {
          chooseButton.disabled = true;
          HCT.call('fs-list', { dir: dir })
            .then(function (data) {
              state.dir = data.dir || dir;
              renderCrumbs();
              renderList(data);
              chooseButton.disabled = !data.readable;
              chooseButton.title = data.readable ? '' : HCT.t('picker.not_writable');
              newRow.hidden = true;
            })
            .catch(function (error) {
              clear(list);
              var failed = el('p', 'empty');
              failed.textContent = error.message || HCT.t('common.failed');
              list.appendChild(failed);
            });
        }

        upButton.addEventListener('click', function () {
          var parts = String(state.dir).split('/').filter(function (part) {
            return part.length > 0;
          });
          parts.pop();
          load(parts.length ? '/' + parts.join('/') : '/');
        });

        newButton.addEventListener('click', function () {
          newRow.hidden = false;
          nameInput.value = '';
          nameInput.focus();
        });
        cancelNew.addEventListener('click', function () {
          newRow.hidden = true;
        });
        createButton.addEventListener('click', function () {
          var name = String(nameInput.value || '').trim();
          if (!name) {
            return;
          }
          var target = state.dir.replace(/\/+$/, '') + '/' + name;
          HCT.busy('picker-mkdir', function () {
            return HCT.call('fs-mkdir', { dir: target });
          })
            .then(function () {
              HCT.toast(HCT.t('common.success'), 'success');
              load(target);
            })
            .catch(function (error) {
              HCT.toast(error.message || HCT.t('common.failed'), 'error');
            });
        });

        chooseButton.addEventListener('click', function () {
          close(state.dir);
        });
        cancelButton.addEventListener('click', function () {
          close(null);
        });
        overlay.addEventListener('click', function (event) {
          if (event.target === overlay) {
            close(null);
          }
        });
        document.onkeydown = function (event) {
          if (event.key === 'Escape') {
            close(null);
          }
        };

        load(state.dir);
      });
    }
  };
})(typeof window !== 'undefined' ? window : this);
