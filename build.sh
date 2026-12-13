#!/usr/bin/env bash
# build.sh — 本機組裝「模組目錄」（不含 zip）
#
# 契約 D29：專案只交付原始碼；本腳本只產生 dist/module/ 供本機檢視或除錯，
# 正式 zip 一律由 GitHub Actions 的 release.yml 產生（推送 v* 標籤時）。
#
# 需求：Rust（cargo）、Cargo.lock；交叉編譯時需 cargo-ndk 或 android target。
# 用法：./build.sh           # 自動選擇 cargo-ndk / 原生 / 交叉
#       TARGET=… ./build.sh  # 指定 target triple

set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
SRC="$ROOT/src"
DIST="$ROOT/dist"
STAGE="$DIST/module"
TARGET_REQUESTED="${TARGET:-}"
TARGET="${TARGET:-aarch64-linux-android}"

cd "$ROOT"

if ! command -v cargo >/dev/null 2>&1; then
  echo "error: 找不到 cargo，請先安裝 Rust" >&2
  exit 1
fi

for file in module.prop customize.sh post-fs-data.sh service.sh uninstall.sh; do
  if [ ! -f "$ROOT/module/$file" ]; then
    echo "error: 缺少 module/$file" >&2
    exit 1
  fi
done

cd "$SRC"

BIN=""
if cargo ndk --version >/dev/null 2>&1; then
  echo "==> cargo ndk build (arm64-v8a)"
  cargo ndk -t arm64-v8a build --release --locked
  BIN="$SRC/target/aarch64-linux-android/release/hyper_tunerd"
else
  HOST="$(rustc -vV | sed -n 's/^host: //p')"
  if [ -z "$TARGET_REQUESTED" ] && [ "$HOST" = "aarch64-unknown-linux-gnu" ]; then
    echo "==> native build ($HOST)"
    cargo build --release --locked
    BIN="$SRC/target/release/hyper_tunerd"
  else
    echo "==> cross build ($TARGET)"
    cargo build --release --locked --target "$TARGET"
    BIN="$SRC/target/$TARGET/release/hyper_tunerd"
  fi
fi

if [ ! -f "$BIN" ]; then
  echo "error: 找不到編譯產物：$BIN" >&2
  exit 1
fi

echo "==> staging $STAGE"
rm -rf "$DIST"
mkdir -p "$STAGE/bin"
cp "$ROOT/module/module.prop" "$STAGE/module.prop"
cp "$ROOT/module/customize.sh" "$STAGE/customize.sh"
cp "$ROOT/module/post-fs-data.sh" "$STAGE/post-fs-data.sh"
cp "$ROOT/module/service.sh" "$STAGE/service.sh"
cp "$ROOT/module/uninstall.sh" "$STAGE/uninstall.sh"
cp -R "$ROOT/module/webroot" "$STAGE/webroot"
cp "$BIN" "$STAGE/bin/hyper_tunerd"

chmod 0755 "$STAGE/bin/hyper_tunerd" "$STAGE"/*.sh
find "$STAGE/webroot" -type d -exec chmod 0755 {} \;
find "$STAGE/webroot" -type f -exec chmod 0644 {} \;

echo "done: $STAGE"
echo "zip: 由 CI 產生（release.yml）；本腳本刻意不打包。"
