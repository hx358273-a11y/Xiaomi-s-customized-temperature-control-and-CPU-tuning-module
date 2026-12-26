# Changelog

## v2.0.8 — 2026-12-26

- WebUI 新增「強制重啟守護進程」：設定頁按鈕＋頂部「守護進程未運行／安全模式中」警示列按鈕。
- 重啟流程：`pkill -9 -x hyper_tunerd`／`killall` → 清 `run/` 的 pid/sock/lock → 清 `safe_mode`、`boot_guard` → `service.sh --now` 立即啟動（跳過開機等待與 20 秒延遲），前端顯示「正在重啟守護進程...」約 2 秒後刷新 status/profile。
- `service.sh`：PID 必須通過 `/proc/<pid>/comm` 或 `cmdline` 含 `hyper_tunerd` 才視為存活；殘留 PID 自動清除後正常啟動，不再誤判「已在運行」導致 daemon 起不來、boot_guard 累積。
- `service.sh --now`：跳過 boot_completed 等待與 20 秒 sleep，並清除 safe_mode／boot_guard。
- 版本碼 20008。

## v2.0.7 — 2026-12-23

- 防殺：啟動時寫入 `/proc/self/oom_score_adj=-1000`，並嘗試加入 `top-app` cpuset/stune/cgroup；失敗只記 debug，不影響主流程。
- 反覆寫日誌節流：讀回不一致只在「首次」與「進入 backoff」時 WARN，其餘降為 debug；backoff 結束後重新計算首次。
- 啟動時若為 stock 模式且 anti L1 開啟，INFO 提示一次已降低警告頻率。
- SIGTERM／SIGINT 正常退出時寫入 INFO `daemon received signal N, exiting`，可與 SIGKILL 區分。
- 測試增至 198。

## v2.0.6 — 2026-12-15

- **回退 v2.0.5 的即時溫度描述功能**：每秒改寫 `module.prop` 會讓管理器重載模組、daemon 被中斷，造成 WebUI 顯示「守護進程未運行」與溫度空白。
- 恢復 v2.0.4 的穩定行為（含後端更新檢查）；版本碼 20006。

## v2.0.5 — 2026-12-15

- 模組管理器即時溫度：daemon 每秒把 CPU／GPU／電池實際溫度寫入 `module.prop` 的 `description`（格式：`CPU溫度：xx.x°C  GPU溫度：xx.x°C 電池溫度：xx.x°C ｜ 原描述`）。
- 原始描述保存在 `/data/adb/hyper_core_tuner/config/module_description.txt`；關閉 daemon 時還原。
- 升版至 20005。

## v2.0.4 — 2026-12-15

- 修正「檢查更新」在 WebUI 顯示 Failed to fetch：新增後端 `update check`（curl/wget 在 daemon 工作執行緒讀取 update.json），前端優先走後端，失敗才退回 WebView fetch。
- `module.prop` 描述移除「WebUI 作者資訊請填寫 webroot/about.json」提示。
- 更新檢查回傳 version／versionCode／zipUrl／sha256／update_available，可直接觸發下載與安裝。

## v2.0.3 — 2026-12-13

- 修正 WebUI 一直「載入中…」：`core.js` 改用 daemon 絕對路徑 `/data/adb/modules/hyper_core_tuner/bin/hyper_tunerd`（WebUI shell 的 PATH 不含模組 bin）。
- 載入失敗時顯示「守護進程未運行」提示，而不是無聲卡住。

## v2.0.2 — 2026-12-13

- 修正 KernelSU/SukiSU 安裝失敗（Failed to install module script）：`customize.sh` 不再 `set -e/-u`，避免嚴格模式污染被 source 的安裝器流程。
- `module.prop` 作者改為 `zako~`。

## v2.0.1 — 2026-12-13

- 修正 CPU 頁「已套用／預覽／套用」列：改為靜態列，不再跟著滾動浮在叢集卡上。
- 填入作者資訊（zako~、GitHub 聯絡方式、簡介）與 Liquid Glass 視覺致謝。
- 版本碼 20001。

## v2.0.0 — 2026-12-13

第一個完整原始碼版本（Phase A–D）。

### 新增

- Rust 守護進程 `hyper_tunerd`：單一主迴圈、Unix socket NDJSON IPC、root 同儕驗證、長任務工作執行緒。
- 溫控：三模式（原廠／自訂／解除）、CPU/GPU/電池曲線（3~8 段、遲滯）、熔斷（standard/conservative）、冷卻鎖定與旁路封鎖。
- CPU：動態叢集探測、合法頻點、governor、逐核上線；核心保護（cpu0、至少 4 核、每叢集 1 核）。
- 場景：前台應用偵測（cpuset）、全域／應用規則、執行緒 affinity（可選）。
- 反覆寫：L1 掃描、L2 chmod、L3 bind mount（需影子檔）、10 秒退避。
- 安全：原廠值快照、寫後回讀、失敗回滾、Boot Guard（連續 3 次失敗進安全模式）、緊急還原。
- WebUI：液態玻璃導航、四頁、三語 226 鍵、離線零 CDN、模擬模式、目錄選擇器、日誌匯出、更新檢查。
- 模組腳本：`customize.sh`、`post-fs-data.sh`、`service.sh`、`uninstall.sh`；`build.sh` 只 stage 不打包。
- CI：`build.yml`（fmt/clippy/test/web/shell/arm64 artifact）、`release.yml`（tag 觸發 zip、sha256、update.json、Release）。

### 變更

- `profile get` 不帶名稱時回傳目前 profile。
- `apply-plan` 非 dry-run 會立即套用（不再只存檔）。
- `app-rule set pkg="*"` 可編輯全域規則。
- `log export` 支援 `--no-include-probe` 等否定旗標。
- `probe --deep` 正式可用。
- 執行緒 affinity 正式接進 daemon：前台套用、每 2 秒補新執行緒、離開／停用／reset 還原原 mask（Phase E 補齊）。
- `update install` 預設拒絕同版或降級（可用 `--allow-downgrade` 覆寫）；前端會帶 `version_code`。
- 日誌匯出先 `realpath` 再檢查黑名單，避免 `/sdcard` 符號連結逃逸。

### 已知限制

- 尚未在實機（小米 HyperOS）完成全流程驗證；sysfs 節點與 SELinux 行為需以 `probe --deep` 確認。
- 聯發科 GPU 後端唯讀。
- L3 bind mount 需使用者預先放置影子檔，程式不自動產生溫控設定。
- 專案未附 LICENSE。
- 實機（HyperOS）尚未完成全流程驗證；Phase E 的靜態審查與 197 個單元測試通過。

### 建置

- Rust 2021；依賴僅 `serde`、`serde_json`、`libc`。
- CI 使用 Android NDK r27c + cargo-ndk（arm64）；musl 靜態設定保留於 `.cargo/config.toml`。
