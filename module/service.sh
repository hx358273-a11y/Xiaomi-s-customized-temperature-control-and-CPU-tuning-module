#!/system/bin/sh
# service.sh — late_start service（契約 §2.2）
# 等待開機完成 → 延遲 20 秒避開開機風暴 → setsid/nohup 啟動 daemon。
# 單例由 daemon 自己的 flock 保證；這裡只做「已在跑就不重複啟動」的快速檢查。

MODDIR=${0%/*}
DATA_DIR=/data/adb/hyper_core_tuner
BIN="$MODDIR/bin/hyper_tunerd"
LOG="$DATA_DIR/logs/service.log"

mkdir -p "$DATA_DIR/logs" "$DATA_DIR/run" 2>/dev/null || exit 0
chmod 0700 "$DATA_DIR" "$DATA_DIR/logs" "$DATA_DIR/run" 2>/dev/null || true

log() {
  echo "$(date '+%Y-%m-%d %H:%M:%S') $*" >> "$LOG" 2>/dev/null || true
}

if [ ! -x "$BIN" ]; then
  log "binary missing: $BIN"
  exit 0
fi

# 1) 等待 sys.boot_completed=1（上限 120 秒）
i=0
while [ "$i" -lt 120 ]; do
  [ "$(getprop sys.boot_completed 2>/dev/null)" = "1" ] && break
  sleep 1
  i=$((i + 1))
done
log "boot_completed after ${i}s"

# 2) 延遲 20 秒，等溫控服務與 cpuset 就緒
sleep 20

# 3) 已經有存活實例就不重啟
if [ -f "$DATA_DIR/run/tunerd.pid" ]; then
  old_pid=$(cat "$DATA_DIR/run/tunerd.pid" 2>/dev/null || true)
  if [ -n "${old_pid:-}" ] && kill -0 "$old_pid" 2>/dev/null; then
    log "daemon already running pid=$old_pid"
    exit 0
  fi
fi

# 4) 啟動（daemon 在前景執行，由 shell 背景化）
if command -v setsid >/dev/null 2>&1; then
  setsid "$BIN" --daemon >> "$LOG" 2>&1 &
else
  nohup "$BIN" --daemon >> "$LOG" 2>&1 &
fi

sleep 3
if [ -f "$DATA_DIR/run/tunerd.pid" ]; then
  new_pid=$(cat "$DATA_DIR/run/tunerd.pid" 2>/dev/null || true)
  if [ -n "${new_pid:-}" ] && kill -0 "$new_pid" 2>/dev/null; then
    log "daemon started pid=$new_pid"
  else
    log "daemon pid file exists but process is gone"
  fi
else
  log "daemon did not write pid file within 3s"
fi
exit 0
