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

# --now：WebUI 手動重啟，跳過開機等待與 20 秒延遲
NOW=0
case "${1:-}" in
  --now) NOW=1 ;;
esac

# 嚴格驗證 PID：/proc/<pid> 必須存在，且 comm 或 cmdline 含 hyper_tunerd。
# 避免 PID 被其他系統進程複用時誤判為「已在運行」。
is_daemon_pid() {
  pid="$1"
  [ -n "$pid" ] || return 1
  [ -d "/proc/$pid" ] || return 1
  if [ -r "/proc/$pid/comm" ] && grep -q "hyper_tunerd" "/proc/$pid/comm" 2>/dev/null; then
    return 0
  fi
  if [ -r "/proc/$pid/cmdline" ] && tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null | grep -q "hyper_tunerd" 2>/dev/null; then
    return 0
  fi
  return 1
}

if [ ! -x "$BIN" ]; then
  log "binary missing: $BIN"
  exit 0
fi

# 手動重啟：清除安全模式與 boot_guard，讓誤觸發的保護不會擋住啟動
if [ "$NOW" = "1" ]; then
  rm -f "$DATA_DIR/state/safe_mode" "$DATA_DIR/state/boot_guard" 2>/dev/null || true
  log "manual restart requested (--now): cleared safe_mode/boot_guard"
fi

if [ "$NOW" != "1" ]; then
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
else
  log "skip boot wait / 20s delay (--now)"
fi

# 3) 已經有存活實例就不重啟；這裡只做驗證，絕不累加 boot_guard
if [ -f "$DATA_DIR/run/tunerd.pid" ]; then
  old_pid=$(cat "$DATA_DIR/run/tunerd.pid" 2>/dev/null || true)
  if is_daemon_pid "$old_pid"; then
    log "daemon already running pid=$old_pid (verified)"
    exit 0
  fi
  log "stale pid file pid=${old_pid:-empty} (not hyper_tunerd); cleaning"
fi

# 殘留的 pid / socket / lock 一律清掉（只會在確認沒有存活 daemon 時走到這裡）
rm -f "$DATA_DIR/run/tunerd.pid" "$DATA_DIR/run/tunerd.sock" \
  "$DATA_DIR/run/tunerd.lock" 2>/dev/null || true

# 4) 啟動（daemon 在前景執行，由 shell 背景化）
if command -v setsid >/dev/null 2>&1; then
  setsid "$BIN" --daemon >> "$LOG" 2>&1 &
else
  nohup "$BIN" --daemon >> "$LOG" 2>&1 &
fi

if [ "$NOW" = "1" ]; then
  sleep 1
else
  sleep 3
fi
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
