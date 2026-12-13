# HyperThermal & CoreTuner Pro

小米 / HyperOS 的溫控與 CPU 調教模組：Rust 守護進程（`hyper_tunerd`）＋ 原生液態玻璃 WebUI。
**本倉庫只提供原始碼**；可刷入的 zip 一律由 GitHub Actions 在推送 `v*` 標籤時產生。

> 風險自負：需要解鎖 Bootloader、Root（Magisk / KernelSU / APatch）。溫控與電壓/頻率相關操作可能造成過熱、耗電、當機或硬體損壞。安全熔斷無法關閉，但仍請自行評估。

## 功能

- **三種溫控模式**：原廠（不干預）／自訂階梯／解除溫控（需風險確認＋5 秒倒數）。
- **曲線**：CPU／GPU／電池各自 3~8 段，溫度遞增、遲滯；電池階段可限充電電流、關閉充電加速。
- **熔斷保護**：`standard`／`conservative` 兩級；冷卻鎖定、旁路封鎖、升級（escalation）；觸發後自動降頻並在安全後釋放。
- **CPU 調教**：依 probe 動態產生叢集卡；min/max 合法頻點、governor、逐核上線開關（前端＋後端雙重保護）。
- **場景綁核**：全域／各應用規則、cpuset 前台偵測、執行緒 affinity（需核心支援）。
- **反覆寫**：`chmod` 鎖定＋可選 bind mount 影子檔，10 秒視窗退避。
- **WebUI**：離線、零 CDN、液態玻璃導航、三語（繁中／簡中／英文）；四頁：溫度／CPU／溫控／設定。
- **安全**：原廠值快照、單一寫入者、寫後回讀、失敗回滾；連續 3 次開機失敗進安全模式。

## 需求

| 項目 | 需求 |
|---|---|
| 架構 | arm64（`aarch64`） |
| 系統 | Android 13+（以 HyperOS 2 為主要目標；MIUI/HyperOS 的小米溫控節點） |
| Root | Magisk、KernelSU 或 APatch（需支援模組） |
| WebUI | 管理器的 WebUI（KernelSU/APatch）或 KsuWebUI；WebView 需啟用 JavaScript |
| 其他 | 無網路即可使用；更新檢查除外（僅使用者按下時） |

## 安裝（由 Release 取得 zip）

1. 開啟本倉庫的 **Actions**，確認 `build` 綠燈。
2. 推送 `v*` 標籤後，`release` workflow 會建立 Release，內含：
   - `HyperThermal_CoreTuner_vX.Y.Z.zip`
   - `update.json`（給管理器與 App 內更新使用）
   - `CHANGELOG.md`
3. 在 Magisk／KernelSU／APatch 安裝該 zip，重新開機。
4. 從管理器開啟 WebUI；第一次進入會顯示「距熔斷」與三張溫度卡。

> 本倉庫**沒有**提交任何編譯後二進位或 zip；若 Release 不存在，請先完成下面的「首次推送」。

## 作者資訊（必要）

程式與字典不內建作者。請在 fork 後填寫：

- `module/webroot/about.json`：`author_name`、`contact`、`project_url`、`description`、`credits`（空白會顯示「未設定」）。
- `module/module.prop` 的 `author=`（模組管理器中顯示）。

## 本機編譯

```sh
# 需要 Rust；交叉編譯需要 cargo-ndk + Android NDK，或 aarch64-linux-musl-gcc
./build.sh
# 產物：dist/module/（module.prop、腳本、webroot、bin/hyper_tunerd）
# 刻意不打包 zip
```

- 預設目標 `aarch64-linux-android`；`TARGET=aarch64-unknown-linux-musl ./build.sh` 可走靜態 musl（需 `aarch64-linux-musl-gcc`）。
- 只想檢查 Rust：`cd src && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`。

## CI／發佈

- `.github/workflows/build.yml`：每次 push／PR 跑 fmt、clippy、test、前端 JS 與 shell 語法檢查，並編譯 arm64 artifact。
- `.github/workflows/release.yml`：`v*` 標籤觸發；檢查 `module.prop` 版本與標籤一致 → 編譯 → 打包 → `sha256` → 產生 `update.json` → 發 Release。

### 版本規則

`versionCode = major * 10000 + minor * 100 + patch`，例如 `v2.0.2` → `20002`。
`module.prop` 的 `version`、Git 標籤、Release 的 `update.json` 三者必須一致；不一致時 release job 會失敗。

## 首次推送（GitHub）

```sh
cd HyperThermal_CoreTuner
git init
git add .
git commit -m "HyperThermal & CoreTuner Pro v2.0.2"
git branch -M main
git remote add origin git@github.com:<你的帳號>/<你的倉庫>.git
git push -u origin main
git tag v2.0.2
git push origin v2.0.2
```

- 推送 `main` 後先看 **Actions → build** 是否全綠。
- 推送標籤後看 **Actions → release**；成功後在 **Releases** 下載 zip。
- 若要改版本：先更新 `module/module.prop`（`version`、`versionCode`）與 `CHANGELOG.md`，commit 後再打新標籤。
- `updateJson` 指向 `releases/latest/download/update.json`；第一次 Release 完成後即生效，無需修改。

## WebUI 使用

| 頁面 | 內容 |
|---|---|
| 溫度 | CPU/GPU/電池大卡、60 秒趨勢、叢集展開、距熔斷 |
| CPU | 叢集鎖頻草稿 → 預覽 → 套用、逐核開關、GPU、場景規則 |
| 溫控 | 模式、三組曲線、保護狀態、`sconfig` |
| 設定 | 語言、玻璃／導航／輪詢、日誌、匯出、更新、緊急還原、備份 |

- 所有變更都先寫入 profile，再經 resolver → tuner；失敗會回滾。
- 「緊急還原」需輸入 `RESET`；解除安裝時也會先還原原廠值。

## 日誌與資料

- 資料目錄：`/data/adb/hyper_core_tuner/`
  - `config/profile.json`、`state/original_snapshot.json`、`logs/tunerd.log`、`run/tunerd.sock`
- 匯出日誌：WebUI → 設定 → 匯出日誌（可選目錄、時數、是否含 probe/config、是否遮蔽包名）。

## 首次實機驗證（對應契約 §20）

依序做完再開始日常使用；每一步都看 `status` 與日誌。

1. **安裝**：管理器「從本機安裝」zip → 先看安裝輸出（`customize.sh` 的 `ui_print`）是否顯示 arm64 通過。
2. **dry-run 啟動**（不寫任何節點）：
   ```sh
   su -c '/data/adb/modules/hyper_core_tuner/bin/hyper_tunerd daemon --dry-run --log-level debug'
   # 前景執行；看 logs/tunerd.log 沒有 error 後 Ctrl+C
   ```
3. **能力報告**：
   ```sh
   su -c '/data/adb/modules/hyper_core_tuner/bin/hyper_tunerd probe' > /sdcard/probe.json
   ```
   確認 CPU 叢集、GPU 後端、電池單位、溫控 zone 與預期一致。
4. **計畫預覽**：
   ```sh
   su -c '/data/adb/modules/hyper_core_tuner/bin/hyper_tunerd dry-run lock-cpu 4 2000000 2600000 schedutil'
   ```
   檢查 `plan.ops` 的節點路徑與值。
5. **逐項啟用**：自訂曲線 → 叢集鎖頻 → 場景綁核 → 最後才考慮旁路；每步用 WebUI 或 `status` 確認。
6. **還原驗證**：WebUI「緊急還原」或 `hyper_tunerd reset-all --force`；比對 `state/original_snapshot.json` 與目前值。停用模組並重啟，確認回到原廠。
7. **救援**：無法開機 → 管理器安全模式（音量鍵）或 recovery 刪除 `/data/adb/modules/hyper_core_tuner`；資料保留在 `/data/adb/hyper_core_tuner/`，可 `reset-all --force`。

## 疑難排解

| 症狀 | 處理 |
|---|---|
| WebUI 顯示「守護進程未運行」 | 看 `logs/service.log`；確認 binary 存在且為 0755；重新開機 |
| 進入安全模式 | `state/safe_mode` 被建立（連續 3 次開機失敗）；修正後在 WebUI 設定或 CLI `safe-mode clear` |
| GPU 區塊顯示不支援 | 聯發科 GPU 後端刻意唯讀；或 SELinux 阻擋節點 |
| 無法解除溫控 | 熔斷後的旁路封鎖（預設 60 秒）或冷卻鎖定中 |
| 更新檢查失敗 | GitHub API/網路被阻擋；改用「用瀏覽器下載」 |

## 專案結構

```
module/            模組外殼（module.prop、4 個腳本、webroot）
src/               Rust（lib + bin，Cargo.toml 在此層）
.github/workflows/ build.yml、release.yml
.cargo/            musl／Android 交叉設定
build.sh           本機 stage（不打包）
update.json        CI 產生的格式範本
```

## 授權

依規格未附 `LICENSE`；如需發佈請自行選擇授權條款。
