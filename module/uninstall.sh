#!/system/bin/sh
# uninstall.sh — 移除模組時執行（契約 §3.4）
# 順序：先還原原廠值（IPC 或離線 snapshot），再停止 daemon，最後清資料。

MODDIR=${0%/*}
DATA_DIR=/data/adb/hyper_core_tuner
BIN="$MODDIR/bin/hyper_tunerd"
LOG="$DATA_DIR/logs/uninstall.log"

mkdir -p "$DATA_DIR/logs" 2>/dev/null || true
log() {
  echo "$(date '+%Y-%m-%d %H:%M:%S') $*" >> "$LOG" 2>/dev/null || true
}

# 1) 還原（daemon 在跑就走 IPC；不在跑則 CLI 離線還原 snapshot）
if [ -x "$BIN" ]; then
  "$BIN" reset-all --force >> "$LOG" 2>&1 || log "reset-all failed (continue)"
else
  log "binary missing; skip reset-all"
fi

# 2) 停止 daemon
if [ -f "$DATA_DIR/run/tunerd.pid" ]; then
  pid=$(cat "$DATA_DIR/run/tunerd.pid" 2>/dev/null || true)
  if [ -n "${pid:-}" ] && kill -0 "$pid" 2>/dev/null; then
    log "stopping daemon pid=$pid"
    kill -TERM "$pid" 2>/dev/null || true
    i=0
    while [ "$i" -lt 5 ] && kill -0 "$pid" 2>/dev/null; do
      sleep 1
      i=$((i + 1))
    done
    kill -0 "$pid" 2>/dev/null && kill -KILL "$pid" 2>/dev/null || true
  fi
fi

# 3) 清除資料（snapshot、設定、日誌、socket、pid）
rm -rf "$DATA_DIR"
exit 0
