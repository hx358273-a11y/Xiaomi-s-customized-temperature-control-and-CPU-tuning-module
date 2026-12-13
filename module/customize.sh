#!/system/bin/sh
# customize.sh — 安裝時執行（Magisk / KernelSU / APatch 共用）
# 契約 §3.4：只做權限、目錄與架構檢查；不啟停服務、不寫 sysfs。

# 注意：Magisk/KernelSU 會「source」這個腳本，不能在這裡 set -e/-u，
# 否則會把嚴格模式帶進安裝器後續流程，導致「Failed to install module script」。
if ! command -v ui_print >/dev/null 2>&1; then
  ui_print() { echo "$1"; }
fi
if ! command -v abort >/dev/null 2>&1; then
  abort() {
    ui_print "! $1"
    exit 1
  }
fi

ui_print "- HyperThermal & CoreTuner Pro"

if [ "${ARCH:-}" != "arm64" ]; then
  abort "只支援 arm64（目前：${ARCH:-unknown}）"
fi

if [ ! -f "$MODPATH/bin/hyper_tunerd" ]; then
  abort "缺少 bin/hyper_tunerd；請用 GitHub Actions 或 build.sh 產生"
fi

# 可執行檔與腳本
chmod 0755 "$MODPATH/bin/hyper_tunerd" || abort "無法設定 hyper_tunerd 權限"
for script in customize.sh post-fs-data.sh service.sh uninstall.sh; do
  if [ -f "$MODPATH/$script" ]; then
    chmod 0755 "$MODPATH/$script" || abort "無法設定 $script 權限"
  fi
done

# WebUI：目錄 0755、檔案 0644（模組目錄唯讀即可）
if [ -d "$MODPATH/webroot" ]; then
  find "$MODPATH/webroot" -type d -exec chmod 0755 {} \;
  find "$MODPATH/webroot" -type f -exec chmod 0644 {} \;
fi

# 資料目錄（真正寫入在 post-fs-data/daemon；這裡先建好權限）
DATA_DIR=/data/adb/hyper_core_tuner
mkdir -p "$DATA_DIR/config/presets" "$DATA_DIR/state" "$DATA_DIR/logs" \
  "$DATA_DIR/run" "$DATA_DIR/update" "$DATA_DIR/exports" 2>/dev/null || true
chmod 0700 "$DATA_DIR" 2>/dev/null || true
chmod 0700 "$DATA_DIR/config" "$DATA_DIR/state" "$DATA_DIR/logs" \
  "$DATA_DIR/run" "$DATA_DIR/update" "$DATA_DIR/exports" 2>/dev/null || true

ui_print "- 安裝完成，請重新開機以啟動守護進程"
true
