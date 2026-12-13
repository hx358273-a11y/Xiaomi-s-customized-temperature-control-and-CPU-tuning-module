#!/system/bin/sh
# post-fs-data.sh — 開機極早期（契約 §2.2）
# 只做三件事：建立目錄、Boot Guard 計數、必要時標記安全模式。
# 嚴格限制：不 sleep、不等待、不 umount、不寫 sysfs，總時間 < 2 秒。

MODDIR=${0%/*}
DATA_DIR=/data/adb/hyper_core_tuner
STATE_DIR="$DATA_DIR/state"
GUARD="$STATE_DIR/boot_guard"
SAFE_MODE="$STATE_DIR/safe_mode"

mkdir -p "$DATA_DIR/config/presets" "$STATE_DIR" "$DATA_DIR/logs" \
  "$DATA_DIR/run" "$DATA_DIR/update" "$DATA_DIR/exports" 2>/dev/null || exit 0
chmod 0700 "$DATA_DIR" "$DATA_DIR/config" "$STATE_DIR" "$DATA_DIR/logs" \
  "$DATA_DIR/run" "$DATA_DIR/update" "$DATA_DIR/exports" 2>/dev/null || true

count=0
if [ -f "$GUARD" ]; then
  count=$(sed -n 's/.*"count"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$GUARD" | head -n 1)
  [ -n "$count" ] || count=0
fi
count=$((count + 1))
now_ms=$(( $(date +%s) * 1000 ))

printf '{"count":%d,"last_boot_ms":%d,"safe_mode":false}\n' "$count" "$now_ms" > "$GUARD"
chmod 0600 "$GUARD" 2>/dev/null || true

# 連續 3 次開機都沒有穩定運行（daemon 穩定 120 秒後會清掉計數）→ 強制安全模式。
if [ "$count" -ge 3 ]; then
  printf '{"forced":true,"reason":"boot_guard","since_ms":%d}\n' "$now_ms" > "$SAFE_MODE"
  chmod 0600 "$SAFE_MODE" 2>/dev/null || true
fi

echo "$(date '+%Y-%m-%d %H:%M:%S') boot_guard count=$count" >> "$DATA_DIR/logs/boot.log" 2>/dev/null || true
exit 0
