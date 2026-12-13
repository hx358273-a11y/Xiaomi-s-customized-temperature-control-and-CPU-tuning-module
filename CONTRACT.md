# CONTRACT.md — HyperThermal & CoreTuner Pro (Rust Edition) v2
## Phase A：設計與介面契約（唯一真相來源）

| 項目 | 值 |
|---|---|
| 契約版本 | `contract-1.0` |
| 資料結構版本 | `schema_version = 2`（所有 JSON 檔案與所有 JSON 回應一律相同） |
| 模組 ID | `hyper_core_tuner` |
| 模組目錄 | `/data/adb/modules/hyper_core_tuner/` |
| 資料目錄 | `/data/adb/hyper_core_tuner/`（`config/ state/ run/ logs/ exports/ update/`，**不在**模組目錄內） |
| 主執行檔 | `hyper_tunerd`（daemon 與 CLI 同一 binary） |
| 目標平台 | Android 13~16（API 33~36）、arm64-v8a、KernelSU / KernelSU-Next / SukiSU Ultra / APatch |
| 目標硬體 | 小米/紅米/POCO，Snapdragon 與 Dimensity |
| 前端 | 原生 HTML5/CSS3/Vanilla JS，零外部依賴，Liquid Glass，四頁 Swipe Pager + 可拖動液態膠囊導航 |
| 文件狀態 | `Phase A 完成`；Phase B~E 不得私自更名、改單位、改欄位或改錯誤碼 |
| 撰寫日期 | 2026-12-13 |

---

## 目錄

| 章 | 內容 |
|---|---|
| §0 | 導讀與強制力（單位、命名、可信度標記） |
| §1 | 我的決策與理由（D1~D25） |
| §2 | 系統架構、執行緒模型、開機順序、tick 排程 |
| §3 | 目錄樹與檔案職責（倉庫 / 執行期） |
| §4 | Rust 模組劃分與公開簽名 |
| §5 | 資料模型：profile / zone_map / snapshot / runtime / about / update |
| §6 | CLI 規格（指令、校驗、退出碼、範例） |
| §7 | IPC 協議（NDJSON、授權、分派、離線降級） |
| §8 | JSON 回應完整欄位表與範例 |
| §9 | 狀態機（模式/熔斷/場景/交易）與優先序 |
| §10 | sysfs 節點對照表、單位判定、寫入順序、Anti-Override |
| §11 | 錯誤碼表 |
| §12 | 前端契約（頁面、導航膠囊、i18n、效能） |
| §13 | 日誌、匯出、更新、檔案操作 |
| §14 | 效能預算 |
| §15 | 權限、安全、部署 |
| §16 | 風險清單 |
| §17 | 無法驗證的假設清單 |
| §18 | 驗收標準與後續階段 |
| §19 | Phase E 自我審查對照 |
| §20 | 首次實機驗證手冊（草稿） |
| 附錄 A | 單元測試清單 |
| 附錄 B | 變更紀錄 |

---

## 0. 導讀與強制力

0.1 本文件是 Phase B（Rust 後端）、Phase C（前端）、Phase D（腳本/CI）、Phase E（自我審查）的**唯一契約**。
0.2 標記說明：
- `[MUST]` 必須實作；`[SHOULD]` 強烈建議；`[MAY]` 選配。
- 節點/API 可信度：`[確定]` 已在本專案實機或核心原始碼層級確認；`[常見]` 多數機型存在但需 probe；`[待驗證]` 存在性、單位或寫入格式未確認，**只能以執行期探測實作**。
0.3 單位鐵律（與原規格 0.4 一致）：
- 溫度：對外一律 `temp_c` 攝氏 `number`（float，保留 1 位小數）；內部整數化時固定用「毫攝氏度」中介。
- 頻率：對外一律 `*_khz` 整數 kHz。
- 時間：對外一律 `*_ms` 整數毫秒（Unix epoch，UTC）。
- 百分比：對外一律 `*_pct` float `0.0~100.0`。
- 電流：對外 `current_ma` 整數 mA，**充電為正**；電壓 `voltage_mv` 整數 mV；功率 `power_w` float 保留 2 位小數。
0.4 命名：JSON 欄位與 CLI 參數 `snake_case`；Rust 型別 `CamelCase`、函式 `snake_case`；註解與使用者訊息繁體中文（前端另有三語字典）。
0.5 本文件中的所有範例 JSON 都是「格式範例」，數值取樣自可代表的手機（8 核 4+3+1），**不是**對任何機型的硬編碼承諾。

---

## 1. 我的決策與理由（原規格矛盾、留白或需裁決處）

> 依工作協議 0.2.3：每一條都編號，Phase B~E 若偏離必須回頭修改本節並提升契約版本。

| # | 議題 | 原文件狀況 | 決策 | 理由 |
|---|---|---|---|---|
| D1 | IPC 幀格式 | 只說「Unix socket」 | **NDJSON（一行一請求/一回應）**，單連線單次請求，回應後關閉 | 免長度前綴、可用 `echo` 管線接 `socat` 手動除錯；每秒 1 次的 `status` 開銷可忽略 |
| D2 | daemon 併發模型 | 「單一主迴圈 + poll/epoll/timerfd」 | 主迴圈單執行緒處理所有短請求；**另設 1 條工作執行緒**處理長任務（`log export`、`update download`、`probe --full`），以 mpsc 佇列交付 | 長任務若阻塞主迴圈，failsafe 的 500ms 取樣會被延遲，屬安全性瑕疵；僅 1 條工作執行緒可保證 sysfs 寫入仍只有一個寫入者（工作執行緒不寫 sysfs） |
| D3 | profile.json 的寫入者 | 「所有 sysfs 寫入只能由 daemon」 | **擴大到設定檔**：daemon 是唯一寫入者；CLI 的寫入類指令一律走 IPC。唯讀指令（`status`、`probe`、`version`、`profile list`、`profile get`、`log tail`）可在 daemon 停止時直接讀檔 | 避免 CLI 與 WebUI 同時 rename 造成覆蓋；profile 是狀態機輸入，必須與記憶體狀態一致 |
| D4 | 第 2 頁套用模式 | 「先預覽/即改即寫二選一」 | **先預覽、按『套用』才寫入**（草稿 → `dry-run` 預覽 → `apply-plan` 原子套用） | sysfs 寫入是全域副作用；滑桿拖動若即寫，會產生每秒數十次寫入與鎖頻抖動 |
| D5 | 批次套用的原子性 | 指令表只有單項 `lock-cpu` | 新增擴充指令 `apply-plan`（接受 plan JSON，全有或全無，含回滾） | 4 個叢集 + GPU + 核心開關分開下，若第 3 項失敗會留下半套設定；此為安全需求而非便利功能 |
| D6 | 安全模式解除 | 4.6 要求 UI 有「重新啟用」按鈕，但指令表沒有對應指令 | 新增擴充指令 `safe-mode clear`（另有唯讀 `safe-mode get`） | 否則安全模式無法由使用者解除，只能刪檔，違反可還原性 |
| D7 | 旁路與熔斷的優先序 | 「熔斷優先於一切」但旁路是「模式」 | 熔斷是**覆蓋層（overlay）**不是模式：觸發時強制退出旁路並把 `thermal.mode` 改為 `custom`（若無自訂曲線則 `stock`），熔斷釋放後不自動回旁路 | 語意清楚：模式描述使用者意圖，熔斷描述硬體保護；避免「旁路中」與「熔斷中」同時為真的矛盾狀態 |
| D8 | `thermal_message/sconfig` 數值 | 明令禁止硬編碼 10 | `zone_map.json` 的 `thermal_message_presets[]` 為**使用者可編輯**清單，預設空；probe 只回報節點是否存在與當前值，不猜測語意。UI 顯示「社群經驗值，需自行確認」 | 各機型/ROM 數值語意不同，寫錯可能直接高溫 |
| D9 | 溫度分類 regex 來源 | 「依 zone_map.json 的 regex」 | `zone_map.json` 內建 `rules[]`，**依陣列順序 first-match-wins**，使用者可插入自訂規則；未命中 → `other` 並保留原始 type | 順序敏感（`cpu` 會誤吃 `cpu_big`），必須明確定義 |
| D10 | 快照的寫入時機 | 「首次寫入前快照」 | 快照分兩段：**寫入前 `prepare`（記錄原值+原權限並 fsync 檔與目錄）**，成功後才 `commit` 寫入；若 crash 於兩段之間，下次啟動以 `pending` 記錄回填原值 | 單純「先寫檔再寫節點」仍可能在 rename 後、寫節點前斷電，留下「以為已改」的假狀態 |
| D11 | anti-override 第三層的 mount namespace | 「必須在全域 mount namespace」 | daemon 啟動時比對 `/proc/1/ns/mnt` 與 `/proc/self/ns/mnt`；不同則**拒絕**開啟第三層並回 `E_NS_NOT_GLOBAL`。CLI 永不執行 mount | KsuWebUI 的 shell 在 app 的 mount ns，若由 CLI 執行 bind mount，會掛在錯誤 ns 且無法還原 |
| D12 | 電流正負號 | 「以 status 自動校準」 | 校準結果存 `runtime.json` 的 `battery.sign`（`+1/-1/0`）；`0` 表示尚未取得可靠樣本，此時輸出原始值並帶 `sign_calibrated:false` | 避免把「未校準」誤報成「已校準」 |
| D13 | 前台偵測降級 | `dumpsys window` 備案、限速 2 秒 | 僅在 worker thread 執行、**全域限速 ≥ 2s**、且僅當 cpuset 路徑連續 5 次失敗才啟用；恢復後 60 秒內不再用 dumpsys | 遵守「輪詢迴圈禁止 spawn」，同時保留舊 ROM 的可救援性 |
| D14 | CLI 退出碼 | 只定義 0/2/3/4/5 | 追加 `1 = 一般錯誤`（網路、雜湊不符、IO、IPC 協議錯誤）。0/2/3/4/5 語意不變 | 規格未覆蓋下載與匯出類錯誤；`1` 是 POSIX 慣例且不破壞既有語意 |
| D15 | `probe` 的 daemon 需求 | 「daemon 未運行時 probe 可唯讀執行」 | 保留：daemon 停止時 CLI 自行 probe（唯讀，不寫任何節點、不寫 profile）；daemon 運行時走 IPC 取**開機快取**結果 | 避免 CLI 每次 probe 都重新做寫入能力探測（會寫回原值）而與 daemon 打架 |
| D16 | 寫入能力探測（3.3）的副作用 | 「讀→寫回原值→讀驗證」 | 只在 **`probe --deep`**（手動觸發、預設關閉）執行；開機自動 probe 只做「存在性 + 可讀性 + 檔案權限位」判定，不寫入 | 開機階段寫 sysfs 有風險（尤其調速器與溫度節點），且會與系統服務競態 |
| D17 | 資料目錄外的暫存 | 未定義 | 所有暫存檔（atomic write、下載、匯出）一律落在**目標目錄同層**的 `.<name>.tmp.<pid>`，失敗即刪；跨檔案系統的 rename 不允許 | `rename()` 只有在同一檔案系統才是原子操作 |
| D18 | 螢幕狀態節點 | 「例如 backlight」 | 候選順序：`/sys/class/backlight/*/brightness` → `/sys/class/leds/lcd-backlight/brightness` → `/sys/class/graphics/fb0/blank`；全失敗 → 永遠視為亮屏並在 `probe` 標 `screen_detect: "fallback_always_on"` | 小米機型 backlight 名稱不固定（`backlight` / `lcd-backlight` / `panel0-backlight`） |
| D19 | 核心離線時的 policy 消失 | 未定義 | policy 目錄不存在時，該叢集標 `present:false` 並**保留其設定**（不刪 profile）；有核心上線後重新探測並套用 | 避免離線時把使用者設定洗掉 |
| D20 | 日誌匯出的檔案擁有者 | 建議 chown media_rw | 若 `chown/chmod/restorecon` 任一失敗，**只加 warning 不視為失敗**；但若 `open()` 本身失敗則回 `E_DEST_NOT_WRITABLE` | FUSE 層權限行為因 ROM 而異；用成功/失敗二分法會讓匯出在部分機型永遠失敗 |
| D21 | 狀態回應的即時性 | 未定義 | `status` 回傳**最近一次取樣快照**（≤ 1s 舊）＋`sample_age_ms`；不做「請求時即時讀 sysfs」 | 保證 failsafe 路徑只有一條取樣來源，避免 UI 請求風暴拖慢保護邏輯 |
| D22 | 前端輪詢與 execCmd 逾時 | execCmd 逾時 8s | 一般指令 8s；`probe` 20s、`log export` 120s、`update download` 200s（以 `execCmd(cmd,{timeoutMs})` 覆寫） | 對齊後端 `--max-time 180` 與大檔匯出 |
| D23 | WebUI 的 `about.json` | 欄位已定 | 放在 `webroot/about.json`，模組目錄只讀；缺檔或空欄位顯示「未設定」，**程式與字典都不得內建作者資訊** | 防止虛構作者資料 |
| D24 | 隨機數與 id | 無 | 不引入 rand crate：請求 id 用 `pid ^ 單調計數器 ^ 開機毫秒` 組成字串；`profile.json.bak` 用時間戳 | 依賴白名單只允許 serde/serde_json/libc |
| D25 | 測試策略 | 「純邏輯單元測試」 | 所有 sysfs 讀寫經 `trait Fs`（`util/fs_abstraction.rs`），測試用 `MemoryFs`；決策函式全為純函式（輸入 `&Telemetry` + `&Profile` → 輸出 `Vec<WriteOp>`） | 讓 `cargo test` 在 CI 的 Linux x86 上可完全離線執行 |
| D26 | crate 根與 `Cargo.toml` 位置 | 規格只寫「`src/`（Rust 原始碼，含 Cargo workspace）」與 `main.rs` | 套件根目錄 = `src/`，crate 根為 `src/lib.rs`；`Cargo.toml` 以 `[lib] path = "lib.rs"`、`[[bin]] path = "main.rs"` 明確指定。`main.rs` 於 B5 才加入，只做 `cli::run()` 的薄入口 | Cargo 預設會找 `<package_root>/src/lib.rs`，若不指定就變成 `src/src/` 的雙層目錄。使用 lib + bin 可讓 B1~B4 的模組直接 `cargo test`，並避免 bin crate 的 `dead_code` 警告讓 `clippy -D warnings` 失敗 |
| D27 | `sysfs::write_node` 的快照參數 | 契約原本寫 `&mut Snapshot` | 改為 `&mut dyn SnapshotSink`（trait 定義在 `util/sysfs.rs`，`Snapshot` 於 B2 實作） | `Snapshot` 較晚交付，但寫入順序/驗證/錯誤碼是安全關鍵，必須先能獨立測試；trait 也讓 `restore` 能使用不同 sink（`restore_node` 不建立新快照） |
| D28 | `Profile` / `ZoneMap` 的檔案歸屬 | 模組樹未指定 | 新增 `src/config.rs`，放 `Profile`、`ZoneMap`、預設值與 schema 遷移 | 設定模型同時被 CLI、daemon、場景使用，放在 `control/` 或 `util/` 都會造成循環依賴；獨立 `config` 模組最清楚 |
| D29 | 最終交付物 | Phase D 原本要產出可刷入的 zip | **只交付原始碼與 CI**：不預先編譯 `hyper_tunerd`、不打包 zip。`release.yml` 在使用者推送 `v*` 標籤時於 GitHub Actions 編譯、打包、計算 sha256 並建立 Release | 使用者明確要求自行推上 GitHub 編譯；本環境無法驗證 Android 實機二進位，交由 CI 可重現建置更安全。`build.sh` 仍保留供本機驗證，但交付時不執行、不附產物 |
| D30 | `Fs` 增加 `append` | 原本只有覆寫寫入 | 新增 `append(fs, path, data)`；日誌用它累加，`write` 仍是截斷寫入 | 日誌若用 `write` 會覆蓋前一則；`Fs` 是可注入抽象，補一個方法即可保持可測試性，且不影響 sysfs（走 `write`） |
| D31 | 還原副作用由誰執行 | `restore_all(fs, out)` 直接做全部 | 拆出 `RestoreHook`（`restore_affinity` / `restore_mount` / `restore_service`）；節點還原仍由 snapshot 直接做 | snapshot 是「資料」層，不該直接呼叫 `sched_setaffinity`/`ctl.start`；拆開後還原順序與失敗彙整可在 CI 完整測試，daemon 提供實作即可 |
| D32 | 系統服務讀寫的測試方式 | 直接 spawn `getprop` / `setprop` | 抽 `PropRunner` trait；正式實作 `SystemProps`，daemon 用 `PropCache` 快取，測試用假 runner | 子進程無法在 CI 穩定模擬，且契約禁止在輪詢迴圈 spawn；trait 讓 stop/start/idempotent/拒絕非溫控服務都能單元測試 |
| D33 | devfreq GPU 後端的位置 | 原規劃 `platform/generic.rs` | 直接放在 `platform/mod.rs`（`DevfreqGpu`）；`probe` 依 kgsl → devfreq → NoGpu 順序選擇 | devfreq 是高通/聯發科/ Mali 共用的通用介面，放 mod.rs 後 probe 可一次完成選擇，B3b 的 `mediatek.rs` 只保留 MTK 專屬節點 |
| D34 | 溫度分類（regex）的歸屬 | 契約寫在 `telemetry::thermal` | 由 `config::ZoneMap` 持有規則與比對器（`classify` / `unit_for`），telemetry 只呼叫 | 規則的資料在 `zone_map.json`，把「資料 + 比對」放在同一模組可避免 telemetry 與 config 循環依賴，也讓分類可用 `cargo test` 直接驗證 |
| D35 | telemetry 檔案切分 | 原規劃 `battery.rs` / `cpu.rs` / `gpu.rs` 各自一檔 | 併入 `telemetry/mod.rs`（`sample_cpu` / `sample_battery` / `sample_gpu` 為私有函式），只保留 `thermal.rs` | 這些取樣都只是幾個節點讀取、沒有獨立狀態；檔案切太細反而讓 `sample_all` 的資料流難追。`thermal.rs` 仍獨立，因為分類/單位邏輯最多也最值得單獨測試 |
| D36 | MTK GPU 是否可寫 | 規格列出 `fix_target_opp_index` 等寫入節點 | **預設唯讀**：`available()` 為真（可監控），`set_range` / `set_governor` 一律 `E_NOT_SUPPORTED` | index 方向（0 是最高或最低頻）沒有實機證據；寫錯可能鎖在最高頻導致過熱。等 `probe` 回報並確認後再開（契約 §0.2） |
| D37 | resolver 的輸出形式 | 契約寫輸出 `DesiredSet`（path → 值） | resolver 輸出**型別化目標**（`ClusterTarget` / `GpuTarget` / `CoreTarget`），由 `tuner` 轉成 sysfs 寫入 | GPU 路徑封裝在 `GpuBackend` 裡，resolver 不應該知道 `/sys/class/kgsl/...`；型別化也讓 `dry-run` 與測試不必拼路徑字串 |
| D38 | 退出旁路要還原多少 | 契約只說「還原旁路各級」 | 只還原旁路動過的 `/sys/class/thermal/*` 節點、被停止的服務、被掛載的檔案；**不動** CPU 鎖頻（那是 `reset-all` 的範圍） | 使用者可能同時有「叢集鎖頻 + 旁路」；若退出旁路順手把鎖頻清掉，會造成非預期的效能變化 |
| D39 | L3 影子檔從哪來 | 契約說「以 tmpfs 影子檔覆蓋」 | 本版**不自動生成**影子檔：只在使用者已把檔案放到 `/data/adb/hyper_core_tuner/shadow/` 時才掛載，並要求全域 mount ns | 溫控設定檔格式依 ROM 而異，自動生成空檔會讓溫控服務解析失敗；寧可少一個功能，也不要弄壞 `/vendor` |
| D40 | `scene/profile_apply.rs` | 原規劃獨立一檔 | 併入 `scene/mod.rs`（`find_rule` / `mode_for` / `affinity_enabled` / `thread_rules`） | 這些只是查表與模式覆寫，沒有獨立狀態；獨立一檔反而讓 `ResolveInput` 的組装在兩處漂移 |
| D41 | 主迴圈等待機制 | 契約允許 `poll`/`epoll`/`timerfd` | 用 `libc::poll`（100ms timeout）監聽 listener；tick 由逾時驅動 | 只有一個 socket 與固定 tick，`poll` 足夠且比 epoll/timerfd 少一層 fd 管理；逾時即 tick，行為與 timerfd 等價 |
| D42 | 長任務怎麼不阻塞主迴圈 | D2 要求工作執行緒處理長任務 | `update download` 把連線移轉到專用執行緒（下載＋sha256＋rename）；`log export`、`fs-*`、`probe --deep` 維持同步（皆 < 2 秒） | 下載是最長（curl 上限 180s）且完全不需 daemon 狀態，最適合移出；其餘任務用到 profile/events/anti 統計，搬出去反而要複製大量狀態 |
| D43 | 前端開發預覽 | 契約模組 zip 只含 webroot | 新增倉庫根目錄 `preview/nav-preview.html`（開發用，**不進模組 zip**）；可切換膠囊位置與特效 | 導航互動必須在瀏覽器裡實際拖過才知道對不對；放在 module/ 之外，Phase D 打包時自然不會被帶進 zip |
| D44 | 前端如何取得「目前設定」 | 契約只有 `profile get <name>`（具名預設集） | `profile get` 不帶名稱時回傳**目前生效的 profile**（IPC 與 CLI 一致；離線時直讀 `profile.json`） | 前端四頁都需要完整設定（曲線、鎖頻、場景），若只能讀具名預設集就得先存一份再讀，語意繞路且容易不同步 |
| D45 | `apply-plan` 非 dry-run 的行為 | 契約寫「套用」，但初版只寫入 profile | 存檔後**立即呼叫 `apply_control`**（與 tick 同一條 resolver→tuner 路徑） | 只存檔不套用會讓使用者按了「套用」卻看不到任何變化；走同一條路徑可確保 dry-run 與實際套用一致 |
| D46 | 全域應用規則的寫入 | `app-rule set` 只驗一般包名 | `pkg = "*"` 時改寫 `scene.global`（不進 `rules[]`）；IPC 與前端允許 `*` | P2 的「全域日常規則」需要編輯入口；用同一個指令比另開 `global-rule` 少一組介面 |
| D47 | Boot Guard 的清除時機 | 契約 §2.2 3e：daemon 穩定 120 秒後清除 | 由 daemon 的 tick 負責（先前未實作，Phase D 補上）；安全模式中不清除 | 放在 daemon 才能確保「真的穩定」；腳本在啟動後立刻清計數會讓連續崩潰失去保護 |
| D48 | CI 的編譯目標 | 主目標 `aarch64-unknown-linux-musl`（靜態），備案 `aarch64-linux-android` | GitHub Actions 採 **NDK r27c + cargo-ndk**（備案）；musl 設定保留在 `.cargo/config.toml` 供手動/本機使用 | musl 交叉工具鏈在 ubuntu runner 需額外安裝且易版本漂移；NDK 是 Android 官方路徑，libc 行為與實機一致 |

---

## 2. 系統架構總覽

### 2.1 進程與執行緒模型

```
init (post-fs-data.sh)          ← Boot Guard 計數、清理殘留 mount（唯讀檢查）
  └─ service.sh (boot_completed 後 20s)
       └─ hyper_tunerd --daemon
            ├─ 主執行緒：epoll 事件圈 + timerfd 排程 + 單一 sysfs 寫入者
            ├─ 工作執行緒 #1：長任務（export / download / deep probe），不碰 sysfs
            ├─ 監督執行緒：heartbeat 監看（>10s 未更新 → 記錄 + 嘗試安全還原）
            └─ Unix socket: run/tunerd.sock（0600, uid 0）

CLI（KsuWebUI 內執行）：hyper_tunerd <cmd>
  └─ 短連線 → 送 NDJSON 請求 → 收 NDJSON 回應 → 印出 → 依 ok 決定退出碼
```

- `[MUST]` sysfs 寫入只發生在主執行緒（含 apply-plan、failsafe、anti-override 回寫）。
- `[MUST]` 工作執行緒與主執行緒之間只傳 `Task` / `TaskResult`（`mpsc`），不共享可寫狀態。
- `[MUST]` 主迴圈的每個 tick 都包在 `catch_unwind` 內；panic 後將該子系統標記 `degraded`，並在 `status.daemon.degraded[]` 回報。

### 2.2 開機與啟動順序

```
1. post-fs-data.sh
   a. 讀 state/boot_guard；不存在則建立 {count:1, last_boot_ms, safe_mode:false}
   b. count >= 3 → 寫 state/safe_mode={forced:true, reason:"boot_guard", since_ms}
   c. 掃 state/runtime.json 的 mounts[]，若掛載點仍存在（殘留）→ 僅記錄，交由 daemon 還原（此階段不 umount，避免拖慢開機）
2. service.sh
   a. 等待 sys.boot_completed=1（getprop 迴圈，上限 120s）
   b. 延遲 20s（等待系統服務與溫控服務就緒、避免開機風暴）
   c. setsid + nohup 啟動 daemon；單例由 flock 保證
3. daemon
   a. flock(run/tunerd.lock) → 失敗：印 JSON 錯誤 E_ALREADY_RUNNING，退出碼 3
   b. 讀 profile（校驗/遷移）→ 讀或建立 original_snapshot.json
   c. probe（開機淺層：存在性/可讀性/權限位）→ 寫 state/probe_cache.json
   d. 掛 IPC socket → 進入主迴圈
   e. 首次穩定 120s 後：清除 state/boot_guard 與 safe_mode（僅當非 forced）
```

### 2.3 主迴圈排程表

| 週期 | 亮屏 | 滅屏 | 工作 |
|---|---|---|---|
| 100 ms | ✔ | ✔ | heartbeat、epoll accept、IPC 讀取、tick 計數 |
| 200 ms | ✔ | 1000 ms | anti-override 第一層：讀取被鎖定節點並比對 |
| 500 ms | ✔ | 1000 ms | 關鍵溫度（failsafe 用，最多 4 個 zone）+ 螢幕狀態 |
| 500 ms | ✔ | 停止 | 前台應用偵測（cpuset） |
| 1000 ms | ✔ | 5000 ms | 全量溫度、CPU policy、GPU、電池 |
| 1000 ms | ✔ | ✔ | 檢查 `disable` / `remove` 檔、檢查 `runtime.json` 一致性 |
| 2000 ms | ✔ | 10000 ms | 核心 affinity 補綁（僅前台有規則時）、服務重拉偵測（僅旁路） |
| 5000 ms | ✔ | 15000 ms | 慢速遙測（容量、健康）、失敗節點退避重試 |
| 30 s | ✔ | ✔ | 日誌 flush、統計寫入 runtime.json（若有變更） |
| 60 s | ✔ | ✔ | 檢查 profile 是否需要因使用者外部修改而 reload（mtime+size） |

- 螢幕滅時**不做**：前台偵測、affinity 補綁、anti-override 高頻掃描。
- 失敗節點退避：1s → 2s → 4s → … → 上限 60s；恢復後回原週期。`[MUST]` 不得無限重試同一節點超過上限。

### 2.4 單次 tick 的固定順序（決定優先序的實作落點）

```
tick():
  1. 檢查 disable/remove → 需要還原則 reset_all() 並退出
  2. 取樣（溫度/電池/CPU/GPU/螢幕/前台）→ 更新 telemetry 快照
  3. 更新狀態機（mode / failsafe / scene / cooling lock）
  4. 計算期望值集合 desired[path] = resolve(priority)
  5. 差異比對 → 產生 WriteOp 清單 → 套用（含快照、驗證、失敗回滾）
  6. anti-override 回寫（只針對 locked nodes 且 desired 未變者）
  7. 更新 runtime.json 統計（髒才寫）、寫日誌、更新 heartbeat
```

**關鍵設計**：任何來源（使用者、場景、熔斷）都只影響第 4 步的 `desired`，第 5 步是唯一出口。因此「誰最後寫」不會因時序而改變結果，優先序由 resolver 保證。

---

## 3. 目錄樹與檔案職責

### 3.1 倉庫根目錄（GitHub：`hx358273-a11y/Xiaomi-s-customized-temperature-control-and-CPU-tuning-module`）

```
/
├── module/                          # 可直接壓成 zip 的模組內容（zip 根目錄 == module/ 的內容）
│   ├── module.prop                  # id/name/version/versionCode/author/description/updateJson
│   ├── customize.sh                 # 安裝時檢查（架構、API、Root 管理器）、權限、SELinux、資料遷移
│   ├── post-fs-data.sh              # Boot Guard 計數 + 殘留 mount 記錄（極輕量，< 2s）
│   ├── service.sh                   # 等 boot_completed + 20s 後 setsid+nohup 啟動 daemon
│   ├── uninstall.sh                 # reset-all --force → 驗證 → 刪資料目錄 → 還原服務
│   ├── META-INF/com/google/android/update-binary   # 標準 updater 殼（呼叫 customize.sh）
│   ├── META-INF/com/google/android/updater-script  # 空殼（#MAGISK 註解）
│   ├── bin/hyper_tunerd             # Rust release binary（arm64, musl 靜態）
│   ├── webroot/
│   │   ├── index.html               # SPA 殼：pager、四頁容器、底部導航容器、對話框容器
│   │   ├── style.css                # 設計 token、玻璃卡片、背景、pager、元件樣式
│   │   ├── css/nav.css              # 液態膠囊導航專用樣式（Phase C 第一批交付）
│   │   ├── js/nav.js                # 液態膠囊導航（拖動/彈簧/拉伸/雙向同步）Phase C 第一批
│   │   ├── js/core.js               # execCmd/IPC 封裝、i18n、儲存、事件匯流排、格式化工具
│   │   ├── js/i18n.zh-Hant.js       # 繁中字典
│   │   ├── js/i18n.zh-Hans.js       # 簡中字典
│   │   ├── js/i18n.en.js            # 英文字典
│   │   ├── js/p1_thermal.js         # 第 1 頁：溫度總覽（三卡 + 60s 趨勢線）
│   │   ├── js/p2_cpu.js             # 第 2 頁：叢集/逐核/GPU/場景綁核（草稿+預覽+套用）
│   │   ├── js/p3_modes.js           # 第 3 頁：溫控模式、階梯曲線編輯器、保護狀態卡
│   │   ├── js/p4_settings.js        # 第 4 頁：作者、語言、特效、匯出日誌、檢查更新、reset-all
│   │   ├── js/picker.js             # 後端驅動的目錄選擇器（fs-list）
│   │   ├── about.json               # 作者資訊（使用者自填；程式不得內建）
│   │   └── icon.svg                 # 模組圖示（inline 可用）
│   └── config.default/
│       ├── profile.json             # 預設設定（等同 §5.1 的 DEFAULT）
│       └── zone_map.json            # 預設溫度分類規則（等同 §5.2 的 DEFAULT）
├── preview/
│   └── nav-preview.html             # 開發用導航預覽（不進模組 zip，D43）
├── src/                             # 套件根（Cargo.toml 在此層）
│   ├── Cargo.toml                   # [package] + [lib] path = "lib.rs"（見 D26）
│   ├── Cargo.lock                   # 必須提交（可重現建置）
│   ├── .cargo/config.toml           # aarch64-unknown-linux-musl 連結器設定
│   ├── rust-toolchain.toml          # channel = "stable"（CI 固定版本）
│   ├── lib.rs                       # crate 根：模組宣告、CONTRACT_VERSION、SCHEMA_VERSION
│   ├── main.rs                      # B5 加入：CLI 薄入口（cli::run()）
│   ├── config.rs cli.rs ipc.rs daemon.rs log.rs snapshot.rs
│   └── platform/ telemetry/ control/ scene/ service/ util/   # 模組樹見 §4
├── .github/workflows/
│   ├── build.yml                    # push/PR：fmt --check、clippy -D warnings、test、build、artifact
│   └── release.yml                  # tag v*：版本一致性檢查、build、zip、sha256、update.json、Release
├── build.sh                         # 本機建置與打包（musl 優先，NDK 備案）
├── update.json                      # 範本 + 格式說明（真正的 update.json 由 CI 釋出時產生）
├── CHANGELOG.md                     # 版本變更（release.yml 取對應章節作 Release 說明）
├── README.md                        # 繁中 + English：安裝、使用、更新、救援、授權（留空待使用者決定）
├── LICENSE                          # 不建立（使用者未決定授權條款）
├── .gitignore                       # target/、*.zip、update/、logs/
└── CONTRACT.md                      # 本文件
```

### 3.2 執行期目錄（模組安裝後）

```
/data/adb/modules/hyper_core_tuner/          (root:root, 0755)
├── module.prop  customize.sh  post-fs-data.sh  service.sh  uninstall.sh
├── bin/hyper_tunerd                (0755)
├── webroot/                        (0755, 檔案 0644)
├── config.default/                 (0755, 檔案 0644)
└── disable / remove                (由 Root 管理器建立；daemon 偵測用)

/data/adb/hyper_core_tuner/                  (root:root, 0700)
├── config/
│   ├── profile.json                (0600) 使用者設定，原子寫入
│   ├── profile.json.bak.<ts_ms>    (0600) 每次遷移/匯入前備份，最多保留 5 份
│   └── zone_map.json               (0600) 溫度分類與單位覆寫
├── state/
│   ├── original_snapshot.json      (0600) 原廠值快照，**永不刪除、永不覆蓋為空**
│   ├── runtime.json                (0600) 目前模式、鎖定、mount、affinity、統計
│   ├── probe_cache.json            (0600) 開機 probe 結果（供 status/UI 快速取用）
│   ├── boot_guard                  (0600) {"count":n,"last_boot_ms":...,"safe_mode":false}
│   └── safe_mode                   (0600) 存在即安全模式（含 reason/since_ms）
├── run/
│   ├── tunerd.sock                 (0600) Unix domain socket
│   ├── tunerd.lock                 (0600) flock 單例鎖
│   └── tunerd.pid                  (0600)
├── logs/
│   ├── tunerd.log                  (0600, ≤ 524288 B)
│   ├── tunerd.log.1  .2  .3        (0600) 輪替
│   └── events.json                 (0600) 熔斷/模式切換事件環形緩衝（最多 256 筆）
├── exports/                        (0700) 透過 UI 匯出的預設位置（若使用者選此處）
└── update/
    ├── HyperThermal_CoreTuner_v2.0.0.zip  (0600) 最近一次下載
    └── update_state.json           (0600) 上次檢查時間、last_error、downloaded_zip
```

### 3.3 檔案職責（逐檔）

| 檔案 | 職責 | 禁止事項 |
|---|---|---|
| `module.prop` | 模組識別與 `updateJson`；`versionCode = major*10000+minor*100+patch` | 不得與 Git 標籤不一致（CI 檢查） |
| `customize.sh` | 架構/API/Root 管理器檢查；`set_perm_recursive`；資料目錄遷移（schema 升級、備份）；`ui_print` 進度 | 不得在安裝期寫 sysfs；不得 `rm -rf` 資料目錄 |
| `post-fs-data.sh` | Boot Guard 計數（`flock`/mkdir 原子）；殘留 mount 只記錄不卸載；總時間 < 2s | 禁止 sleep、迴圈等待、網路 |
| `service.sh` | 等 `sys.boot_completed=1`、延遲 20s、`setsid nohup`、單例檢查、輸出日誌 | 不得在前景阻塞超過 180s |
| `uninstall.sh` | `hyper_tunerd reset-all --force`；二進位不存在時 fallback shell 還原；umount；恢復服務；最後才刪資料目錄 | 快照還原失敗時不得刪資料目錄 |
| `bin/hyper_tunerd` | daemon + CLI | 不得連網（daemon 進程內無 socket to internet） |
| `webroot/*` | 前端 | 不得有外部 URL/CND/字型；不得 innerHTML 外部資料 |
| `CONTRACT.md` | 契約 | 不得與實作不同步 |

---

## 4. Rust 模組劃分與公開介面

### 4.1 模組樹（`src/`）

```
lib.rs               crate 根：模組宣告、CONTRACT_VERSION / SCHEMA_VERSION
main.rs              進入點：argv 分派（daemon / CLI）；exit code 映射（B5）
config.rs            Profile / ZoneMap：預設值、schema 校驗與遷移（D28）
cli.rs               CLI 解析（手寫，不用 clap）：Args 結構、help、子指令表
ipc.rs               請求/回應型別、NDJSON 編解碼、peer 驗證、client 實作
daemon.rs            Daemon 結構、啟動流程、主迴圈、排程器、graceful shutdown
log.rs               環形日誌、等級、事件環形緩衝、rotate、redact
snapshot.rs          快照 prepare/commit/restore（含 pending 回填）
platform/mod.rs      Platform / PlatformKind / Cluster / GpuBackend trait / devfreq+NoGpu 後端
platform/probe.rs    CapabilityReport 產生器（淺層/深層）
platform/qualcomm.rs Qualcomm GpuBackend
platform/mediatek.rs Mediatek GpuBackend
telemetry/mod.rs     Telemetry 快照結構、sample_all、CPU/電池/GPU 取樣（D35）
telemetry/thermal.rs thermal_zone 遍歷、分類、單位判定
control/mod.rs       Resolver 與 WriteSet（§9 優先序）
control/thermal_mode.rs  stock/custom/bypass 狀態機與交易
control/curve.rs     階梯曲線 + 遲滯 + 步進（純函式）
control/failsafe.rs  熔斷狀態機（純函式 + 執行器）
control/tuner.rs     叢集/GPU/核心控制（寫入順序、頻點校正）
control/antioverride.rs 三層反覆寫、拉鋸退避
scene/mod.rs         場景狀態機＋場景→resolver 對照（D40）
scene/foreground.rs  前台偵測（cpuset → /proc → 降級 dumpsys）
scene/affinity.rs    affinity 掃描、分組、綁定、還原
service/ctl.rs       系統服務停止/啟動（ctl.stop/ctl.start）、重拉偵測
util/sysfs.rs        唯一 sysfs 寫入入口（快照→chmod→write→verify→restore）
util/fs_abstraction.rs trait Fs + RealFs + MemoryFs（測試）
util/json.rs         serde 輔助、原子讀寫、schema 版本
util/mount.rs        bind mount / umount / 掛載清單
util/time.rs         now_ms、單調時鐘、格式化
util/units.rs        溫度/頻率/電流/百分比轉換與格式化
util/sha256.rs       純 Rust SHA-256（下載校驗用，含標準測試向量）
util/validate.rs     輸入校驗（pkg、名稱、路徑、數值範圍）
util/plan.rs         apply-plan 的 Plan/PlanResult 型別與 dry-run 文字化
```

### 4.2 核心型別與 trait（公開簽名，Phase B 必須一致）

```rust
// ── 通用 ────────────────────────────────────────────────
pub type Khz = u32;
pub type Ms = u64;
pub type TempC = f64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    BadArg, DaemonDown, AlreadyRunning, PlatformUnsupported,
    NodeNotFound, NodeUnreadable, NodeUnwritable, ValueOutOfRange,
    FreqInvalid, GovernorInvalid, SnapshotRequired, SnapshotWrite,
    RollbackFailed, Busy, Timeout, IpcProtocol, IpcUnauthorized,
    DestInvalid, DestForbidden, DestNotWritable, DestExists, NoSpace,
    Io, HashMismatch, UrlForbidden, InstallUnsupported, DownloadFailed,
    VersionDowngrade, CoreProtected, SafeMode, CoolingLock, RiskNotAck,
    NsNotGlobal, ServiceProtected, ForegroundUnavailable, ConfigSchema,
    MigrationFailed, NotSupported, Internal,
}
impl ErrorCode { pub fn as_str(self) -> &'static str; }   // "E_NODE_UNWRITABLE"

#[derive(Debug)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,          // 繁體中文，給人看
    pub detail: serde_json::Value, // 結構化，可為 null
}
pub type Result<T> = std::result::Result<T, Error>;

// 回應中的 error 物件（對外 JSON 用）
pub struct ErrorBody { pub code: String, pub message: String, pub detail: serde_json::Value }

// 控制/還原的結果型別（Phase B 必須同名）
pub struct WriteOutcome { pub path: String, pub old: String, pub new: String,
                          pub ok: bool, pub errno: Option<i32> }
pub struct ApplyReport  { pub ops: Vec<WriteOutcome>, pub rolled_back: Vec<WriteOutcome>, pub ok: bool }
pub struct RestoreItem  { pub kind: RestoreKind, pub target: String, pub from: String, pub to: String, pub ok: bool }
pub struct RestoreReport{ pub restored: Vec<RestoreItem>, pub failures: Vec<Error>, pub ok: bool }
pub struct StageDecision{ pub active: usize, pub changed: bool, pub caps: Vec<FreqCap>, pub reason: &'static str }
pub struct FreqCap      { pub policy: u32, pub max_khz: Khz }
pub struct FailsafeAction { pub next: FailsafePhase, pub exit_bypass: bool,
                            pub escalate: bool, pub writes: Vec<(String, String)> }

pub enum RestoreKind  { Node, Service, Mount, Affinity }
pub enum FailsafePhase { Idle, Arming, Triggered, Cooling, Released }

// ── 檔案抽象（可注入測試）──────────────────────────────
pub trait Fs: Send + Sync {
    fn read_to_string(&self, path: &str) -> Result<String>;
    fn read_bytes(&self, path: &str, max: usize) -> Result<Vec<u8>>;
    fn write(&self, path: &str, data: &[u8]) -> Result<()>;
    fn exists(&self, path: &str) -> bool;
    fn metadata(&self, path: &str) -> Result<Meta>;       // mode, uid, gid, size, is_dir
    fn set_mode(&self, path: &str, mode: u32) -> Result<()>;
    fn chown(&self, path: &str, uid: u32, gid: u32) -> Result<()>;
    fn mkdir_all(&self, path: &str, mode: u32) -> Result<()>;
    fn rename(&self, from: &str, to: &str) -> Result<()>;
    fn remove_file(&self, path: &str) -> Result<()>;
    fn read_dir(&self, path: &str) -> Result<Vec<DirEntry>>;
    fn fsync_path(&self, path: &str) -> Result<()>;
    fn realpath(&self, path: &str) -> Result<String>;
    fn statvfs(&self, path: &str) -> Result<StatVfs>;      // free_bytes 等
    fn pread(&self, fd: RawFd, buf: &mut [u8], off: u64) -> Result<usize>;
    fn open_ro(&self, path: &str) -> Result<RawFd>;
}

// ── 平台 ────────────────────────────────────────────────
pub trait GpuBackend {
    fn name(&self) -> &'static str;                        // "qualcomm_kgsl" / "mediatek_gpufreqv2" / "devfreq"
    fn available(&self) -> bool;
    fn read_state(&self) -> Result<GpuState>;
    fn available_freqs(&self) -> Result<Vec<Khz>>;
    fn set_range(&self, min: Khz, max: Khz) -> Result<()>;
    fn set_governor(&self, gov: &str) -> Result<()>;       // 不支援回 Err(NotSupported)
    fn current_governor(&self) -> Result<String>;
}

pub struct Platform {
    pub kind: PlatformKind,          // Qualcomm | Mediatek | Unknown
    pub clusters: Vec<Cluster>,      // 由 related_cpus 分群，禁止硬編碼
    pub gpu: Box<dyn GpuBackend>,
    pub screen: ScreenSource,
    pub thermal_message: Option<ThermalMessage>,
    pub cpuset: CpusetPaths,
    pub soc: SocInfo,
}

pub fn probe_shallow(fs: &dyn Fs) -> Result<CapabilityReport>;
pub fn probe_deep(fs: &dyn Fs, platform: &Platform) -> Result<CapabilityReport>;

// ── 遙測 ────────────────────────────────────────────────
pub struct Telemetry {
    pub sample_ms: Ms,
    pub zones: Vec<ZoneSample>,
    pub cpu: CpuTelemetry,
    pub gpu: Option<GpuState>,
    pub battery: BatteryTelemetry,
    pub screen_on: bool,
    pub foreground: Option<ForegroundInfo>,
}
pub struct ZoneSample { pub id: String, pub raw_type: String, pub category: ZoneCategory,
                        pub temp_c: TempC, pub valid: bool, pub raw_value: i64 }
pub struct CpuTelemetry { pub clusters: Vec<ClusterState>, pub cores: Vec<CoreState>, pub load_pct: f64 }
pub struct ClusterState { pub policy: u32, pub cpus: Vec<u32>, pub present: bool,
                          pub min_khz: Khz, pub max_khz: Khz, pub cur_khz: Khz,
                          pub governor: String, pub available_freqs: Vec<Khz>,
                          pub available_governors: Vec<String> }
pub struct CoreState { pub id: u32, pub online: bool, pub cur_khz: Khz, pub load_pct: f64, pub cluster: u32 }

pub fn sample_all(fs: &dyn Fs, platform: &Platform, prev: &Telemetry, mode: SampleMode) -> Result<Telemetry>;

// ── 設定與狀態 ──────────────────────────────────────────
pub struct Profile { /* §5.1 完整欄位 */ }
impl Profile {
    pub fn load(fs: &dyn Fs, path: &str) -> Result<Profile>;            // 校驗 + 遷移 + 回填預設
    pub fn save_atomic(fs: &dyn Fs, path: &str, p: &Profile) -> Result<()>;
    pub fn migrate(raw: &serde_json::Value) -> Result<Profile>;
    pub fn validate(&self) -> Vec<FieldWarning>;                        // 不合法 → 回退預設
}
pub struct Snapshot { /* §5.3 */ }
impl Snapshot {
    pub fn load_or_create(fs: &dyn Fs, path: &str) -> Result<Snapshot>;
    pub fn prepare_node(&mut self, fs: &dyn Fs, path: &str) -> Result<()>;  // 讀原值+權限, pending=true, fsync
    pub fn commit_node(&mut self, fs: &dyn Fs, path: &str) -> Result<()>;
    pub fn restore_all(&self, fs: &dyn Fs, out: &mut RestoreReport) -> Result<()>;
}

// ── 控制 ────────────────────────────────────────────────
pub struct DesiredSet { pub ops: BTreeMap<String, Desired> }  // path → 值+來源
pub enum Source { Failsafe, CoolingLock, AppRule, GlobalCurve, Stock }
pub fn resolve(profile: &Profile, tele: &Telemetry, rt: &Runtime, plat: &Platform) -> Result<DesiredSet>;
pub fn diff_apply(fs: &dyn Fs, snap: &mut Snapshot, desired: &DesiredSet, dry: bool) -> ApplyReport;
impl Curve {
    pub fn stage_at(&self, temp_c: TempC, active: usize, now_ms: Ms) -> StageDecision;
    pub fn validate(&self) -> Result<()>;
}
pub fn check_failsafe(cfg: &FailsafeCfg, tele: &Telemetry, st: &FailsafeState, now: Ms) -> FailsafeAction;
pub fn set_cluster(fs: &dyn Fs, snap: &mut Snapshot, cl: &ClusterState, min: Khz, max: Khz) -> Result<()>;
pub fn nearest_legal(freqs: &[Khz], want: Khz) -> Khz;   // 最接近，同距取較低（§10.7）
pub fn largest_legal(freqs: &[Khz], want: Khz) -> Khz;   // 不大於 want（§10.7）

// ── IPC / daemon ────────────────────────────────────────
pub struct Request { pub id: String, pub cmd: String, pub args: serde_json::Value, pub schema_version: u32 }
pub struct Response { pub ok: bool, pub schema_version: u32, pub ts_ms: Ms,
                      pub data: Option<serde_json::Value>, pub error: Option<ErrorBody> }
pub fn handle(req: &Request, ctx: &mut DaemonCtx) -> Response;       // 短任務同步
pub fn dispatch_long(req: &Request, tx: &mpsc::Sender<Task>) -> bool; // 長任務丟 worker
```


#### 4.2.1 各模組公開函式（實作對照表）

| 模組 | 公開介面 | 說明 |
|---|---|---|
| `util::json` | `read_json<T>(fs, path)`；`write_json_atomic<T>(fs, path, &T)`；`write_bytes_atomic(fs, path, bytes, mode)`；`backup(fs, path)`；`prune_backups(fs, path, keep)` | 原子寫（tmp→fsync→rename→fsync dir）與備份輪替 |
| `util::validate` | `pkg` / `preset_name` / `abs_path` / `export_filename` / `update_zip_url` / `sha256_hex` / `frequency_khz` / `policy_id` / `core_id` | 所有外部輸入的唯一入口 |
| `util::sysfs` | `write_node(fs, sink: &mut dyn SnapshotSink, path, value, opts) -> Result<WriteOutcome>`；`restore_node(fs, path, value)`；`read_i64` / `read_tokens` / `read_u32_tokens` / `open_cached` | 唯一寫入入口；`WriteOptions{verify, chmod_before, restore_mode, allow_proc_write}` |
| `util::json` | `read_json<T: DeserializeOwned>(fs, path) -> Result<T>`；`write_json_atomic<T: Serialize>(fs, path, &T) -> Result<()>`；`backup(fs, path) -> Result<String>` | 原子寫（tmp→fsync→rename→fsync dir） |
| `util::units` | `to_celsius(raw, unit) -> f64`；`khz_to_mhz_str(khz) -> String`；`round1(x) -> f64` | 對外格式一致 |
| `util::validate` | `pkg(&str) -> Result<()>`；`abs_path(&str) -> Result<()>`；`preset_name(&str) -> Result<()>`；`shell_quote(&str) -> String` | 所有外部輸入必經此 |
| `util::mount` | `bind_mount(shadow, target) -> Result<()>`；`umount(target, detach) -> Result<()>`；`list_mounts() -> Result<Vec<MountEntry>>`；`is_global_ns() -> bool` | L3 與還原 |
| `util::time` | `now_ms() -> u64`；`mono_ms() -> u64`；`format_local(ms) -> String` | 用於日誌與匯出檔名 |
| `config` | `Profile::load/save/from_value/validate`；`ZoneMap::load/save/from_value`；`ensure_data_dirs`；`paths::*` | 設定模型與 schema 遷移（D28） |
| `log` | `Logger::open/log/rotate`；`read_tail`；`collect_lines`；`EventLog::load/push/recent`；`Redactor::alias/redact_line` | 環形日誌 + 事件環形 + 包名雜湊 |
| `snapshot` | `Snapshot::load_or_create/prepare_node/commit_node/prepare_service/prepare_mount/prepare_affinity/restore_all(fs, &mut dyn RestoreHook)`；`impl SnapshotSink` | 快照只增不刪；還原順序 affinity→mount→service→node 逆序（D31） |
| `snapshot` | `Snapshot::load_or_create`；`impl SnapshotSink for Snapshot`（`prepare_node`/`commit_node`）；`prepare_service`；`prepare_mount`；`prepare_affinity`；`restore_all(fs, mode) -> RestoreReport` | 只增不刪；`mode = Full` 或 `NodesOnly` |
| `ipc` | `Listener::bind/accept`；`Connection::read_request/write_response`；`serve_one`；`call(socket, cmd, args, timeout)`；`parse_request` / `is_long_task` | NDJSON；SO_PEERCRED 驗 uid 0；請求 256 KiB / 回應 4 MiB 上限 |
| `service::ctl` | `PropRunner` / `SystemProps` / `PropCache`；`service_state` / `stop` / `start` / `detect_restart`；`scan_thermal_services` | 只允許名稱含 `therm` 的服務；停止前確認存在；idempotent |
| `platform` | `probe_platform` / `probe_shallow` / `probe_deep`；`CapabilityReport`；`GpuBackend`（`QualcommGpu` / `DevfreqGpu` / `NoGpu`）；`ScreenSource`；`detect_clusters` | 不信任環境：叢集由 `related_cpus` 推導；無後端則整組停用 |
| `platform::probe` | `probe_shallow(fs, props, zone_map)`；`probe_deep(...)`；`save_cache`；`classify_kind` | 淺層不寫任何節點；深層只寫回原值 |
| `telemetry` | `sample_all(fs, platform, zone_map, prev) -> Result<Telemetry>`；`Telemetry::max_temp_in` / `cpu_gpu_temp`；`ZoneSample` / `ClusterState` / `CoreState` / `BatteryTelemetry` | 單一取樣入口；節點缺失只讓欄位缺值 |
| `telemetry::thermal` | `enumerate_zones`；`sample`；`max_temp_in`；`grouped_max`；`classify` | 分類走 `ZoneMap`；0/負值/>150 一律 `valid=false` |
| `control` | `resolve(&ResolveInput) -> Resolved`；`ThermalMode`／`Source`；`ClusterTarget`／`GpuTarget`／`CoreTarget`；`FAILSAFE_CHARGE_MA` | 優先序：熔斷 > 應用規則 > 曲線 > 使用者鎖定（§9.4） |
| `control::curve` | `CurveTracker::update`；`stage_cap_pct`；`thresholds_from_stages` | 遲滯＋最小間隔 500ms；升溫可跳階、降溫一次一階 |
| `control::failsafe` | `evaluate(cfg, &Temps, &mut FailsafeState, now)`；`thresholds`；`Temps::from_telemetry`；`bypass_block_remaining_s` | 不可關閉；觸發即 `exit_bypass`；釋放需 delta＋hold |
| `control::tuner` | `plan_cluster`；`apply_cluster`；`apply_gpu`；`validate_core_plan` / `apply_cores`；`apply_charge` | 降上限先降 min、升下限先升 max；核心保護（cpu0／≥4／每叢集 1） |
| `control::thermal_mode` | `enter_bypass` / `exit_bypass`；`BypassReport` / `BypassExitReport`；`should_give_up_restarts` | 四級旁路；失敗逆序回滾；退出只還原旁路項目（D38） |
| `control::antioverride` | `AntiOverride::lock/unlock/scan`；`RewriteOp`；`shadow_path`；`layer3_ready` | 10 秒視窗拉鋸退避；只回傳待寫清單，不自己寫 |
| `scene` | `observe`；`SceneState` / `SceneAction`；`find_rule` / `mode_for` / `affinity_enabled` / `thread_rules` | 防抖 800ms；離開立即還原；瞬態前台忽略 |
| `scene::foreground` | `detect`；`foreground_pid`；`pkg_from_cmdline`；`parse_focus`；`DumpsysRunner` | cpuset 首選；dumpsys 只作降級且需限速 |
| `scene::affinity` | `collect_threads`；`plan_assignments`；`set_affinity`；`read_affinity_mask`；`glob_match`；`is_protected_process` | 系統進程黑名單；first-match-wins；原 mask 供 snapshot 還原 |
| `daemon` | `Daemon::open/run`；`handle(&Request) -> Response`；`tick`；`reset_all`；`status_value` | 單例 flock；poll 主迴圈；SIGTERM 還原退出；短指令分派 |
| `cli` | `cli::run`；`Tokens`；`to_request`；`offline_*` 降級 | 手寫 tokenizer；JSON 輸出＋退出碼；daemon 不在時降級 |
| `main` | daemon / CLI 分派；`--daemon`、`--dry-run`、`--log-level` | 同一 binary 兩種模式 |
| `platform::probe` | `probe_shallow(fs) -> Result<CapabilityReport>`；`probe_deep(fs, &Platform) -> Result<CapabilityReport>`；`fingerprint(fs) -> String` | 開機快取 |
| `telemetry::thermal` | `enumerate_zones(fs) -> Result<Vec<ZoneMeta>>`；`classify(zone, &ZoneMap) -> ZoneCategory`；`sample(fs, &[CachedFd], now) -> Vec<ZoneSample>` | 常駐 fd + pread |
| `telemetry::battery` | `sample(fs, &BatteryPaths) -> Result<BatteryTelemetry>`；`calibrate_sign(&mut Runtime, &BatteryTelemetry)` | 充電為正 |
| `telemetry::cpu` | `sample_policies(fs, &Platform) -> Result<Vec<ClusterState>>`；`sample_cores(...)`；`load_pct(prev, cur) -> f64` | `/proc/stat` 差分 |
| `control::curve` | `Curve::stage_at(&self, temp_c, active, now_ms) -> StageDecision`；`Curve::validate() -> Result<()>`；`nearest_legal` / `largest_legal` | 純函式（遲滯是 `Curve` 的欄位） |
| `control::failsafe` | `Failsafe::evaluate(cfg, tele, state, now) -> FailsafeAction`；`Failsafe::apply(action, &mut Ctx) -> Result<()>`；`Failsafe::escalate(...)` | 不可關閉 |
| `control::tuner` | `set_cluster`；`set_gpu`；`set_core_online`；`safety_check_cores(profile, probe) -> Result<()>` | 保護規則 |
| `control::antioverride` | `scan_locked(ctx) -> Vec<WriteOp>`；`record_hit(path, now)`；`should_backoff(path, now) -> bool` | 拉鋸退避 |
| `scene::foreground` | `detect(ctx) -> Option<ForegroundInfo>`；`fallback_dumpsys(ctx) -> Option<String>`；`debounce(pkg, now) -> Option<String>` | 限速與防抖 |
| `scene::affinity` | `enumerate_targets(pkg, limits) -> Result<Vec<ThreadRef>>`；`apply(threads, cpus, snap) -> Result<usize>`；`restore_all(snap) -> usize` | 黑名單 + 還原 |
| `service::ctl` | `list_thermal_services(ctx) -> Vec<ServiceInfo>`；`stop(name) -> Result<()>`；`start(name) -> Result<()>`；`detect_restart(ctx) -> Option<String>` | 旁路第 3 級 |
| `daemon` | `Daemon::new(cfg) -> Result<Self>`；`run(&mut self) -> Result<()>`；`tick(&mut self)`；`shutdown(&mut self, reason)` | 主迴圈 |
| `cli` | `parse(args) -> Result<Command>`；`run(cmd) -> i32`；`print_help()` | 退出碼映射 |

### 4.3 錯誤處理與 panic 邊界

- `[MUST]` 非測試程式碼禁止 `unwrap()` / `expect()` / 可越界索引；所有 `Result` 必須 `?` 或明確處理。
- `[MUST]` 主迴圈每個 tick：`catch_unwind(AssertUnwindSafe(|| self.tick()))`；catch 後 `degraded.push(Subsystem)`、寫 error 日誌、繼續下一 tick。
- `[MUST]` 寫入 sysfs 的函式回傳 `Result`，且「節點不存在」回 `ErrorCode::NodeNotFound` 但**不算故障**（呼叫端降級）。

### 4.4 Cargo 設定（Phase D 產出，此處先定契約）

```toml
[package]
name = "hyper_tunerd"
version = "2.0.0"          # 與 module.prop 一致
edition = "2021"
rust-version = "1.77"

# 套件根 = 倉庫的 src/，因此必須明確指定，否則 Cargo 會找 src/src/lib.rs
[lib]
name = "hyper_tunerd"
path = "lib.rs"

[[bin]]
name = "hyper_tunerd"
path = "main.rs"           # B5 加入

[dependencies]
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
libc = "0.2"

[profile.release]
opt-level = "z"
lto = true
codegen-units = 1
strip = true
panic = "unwind"
```

- `[MUST]` 依賴僅此三者；`panic = "unwind"`（`catch_unwind` 需要）。
- `[MUST]` `Cargo.lock` 提交；CI 使用 `--locked`。
- 目標：`aarch64-unknown-linux-musl`（靜態）；備案 `aarch64-linux-android`（NDK clang）。二進位 ≤ 1.5 MB，超出時先關 `lto` 之外的最佳化，再考慮功能裁剪（**不得**因體積而移除安全檢查）。

---

## 5. 資料模型（所有檔案 schema_version 皆為 2）

> 通用規則：JSON 檔案 UTF-8 無 BOM、2 空格縮排、結尾換行。寫入一律「同目錄臨時檔 → fsync(file) → rename → fsync(dir)」。讀取時：型別不符 → 回退該欄位預設並記 `warn`；未知欄位 → 忽略並記 `warn`（保持前後版本相容）；頂層 `schema_version` 缺失或 < 2 → 走 `migrate()`。

### 5.1 `config/profile.json` 完整 schema

#### 5.1.1 `ui`
| 欄位 | 型別 | 預設 | 合法範圍/列舉 | 說明 |
|---|---|---|---|---|
| `lang` | string | `"zh-Hant"` | `zh-Hant` \| `zh-Hans` \| `en` | 介面語言；以 `navigator.language` 首次推斷 |
| `glass_effect` | bool | `true` | — | 液態玻璃特效；關閉時停背景動畫、去 backdrop-filter |
| `nav_position` | string | `"bottom"` | `bottom` \| `top` | 導航膠囊位置 |
| `last_page` | int | `0` | 0~3 | 上次所在頁；localStorage 失效時的最終依據 |
| `poll_interval_ms` | int | `1000` | 500~5000（步進 100） | 第 1 頁輪詢間隔；第 2~4 頁為 `max(該值, 3000)` |
| `reduce_motion` | string | `"auto"` | `auto` \| `on` \| `off` | `auto` 跟隨 `prefers-reduced-motion` |

#### 5.1.2 `thermal`
| 欄位 | 型別 | 預設 | 範圍/列舉 | 說明 |
|---|---|---|---|---|
| `mode` | string | `"stock"` | `stock` \| `custom` \| `bypass` | 使用者意圖；熔斷時會被覆蓋（見 §9） |
| `poll_ms` | int | `1000` | 500~2000 | 自訂階梯的判定週期（不影響 failsafe 的 500ms） |
| `bypass.sconfig` | int \| null | `null` | 由 `probe.thermal_message.values[]` 決定；未探測到時必須為 null | `thermal_message/sconfig` 寫入值；**不得**預設猜測 |
| `bypass.disable_zones` | bool | `true` | — | 將可寫 zone 的 `mode` 設 `disabled` 或 `policy` 設 `user_space` |
| `bypass.stop_services` | bool | `true` | — | `setprop ctl.stop <service>` |
| `bypass.shadow_conf` | bool | `false` | — | bind mount 覆蓋溫控 conf（第三層，預設關） |
| `bypass.ack_risk_ms` | int | `0` | ≥ 0 | 最近一次風險確認時間；進入 bypass 時必須在 60 秒內（見 §9.1） |

#### 5.1.3 `failsafe`（**不得**關閉；只能調檔位與安全範圍內閾值）
| 欄位 | 型別 | 預設 | 範圍 | 說明 |
|---|---|---|---|---|
| `tier` | string | `"standard"` | `standard` \| `conservative` | 保守檔＝標準閾值 −2°C、持續時間 −1s（下限 3s）、安全頻率 50% |
| `cpu_temp_c` | float | `92.0` | 85.0~95.0 | CPU/GPU 最高有效溫度閾值 |
| `gpu_temp_c` | float | `92.0` | 85.0~95.0 | GPU 閾值；無 GPU 感測時忽略 |
| `battery_temp_c` | float | `48.0` | 43.0~48.0 | 電池閾值 |
| `duration_s` | int | `3` | 3~10 | 持續超標多久觸發 |
| `safe_freq_pct` | int | `60` | 40~80 | 觸發後各叢集上限 ＝ `cpuinfo_max_freq × pct / 100`（向下取合法頻點） |
| `release_delta_c` | float | `8.0` | 4.0~12.0 | 降回「閾值 − delta」且持續 `release_hold_s` 才解除降頻鎖定 |
| `release_hold_s` | int | `10` | 5~30 | 同上 |
| `reentry_block_s` | int | `60` | 30~300 | 觸發後禁止再進 bypass 的秒數 |
| `escalate_delta_c` | float | `3.0` | 1.0~5.0 | 降頻後仍在升溫的判定量 |
| `escalate_window_s` | int | `10` | 5~30 | 升溫判定視窗 |

#### 5.1.4 `curves`（三目標獨立；每目標 3~8 段）
| 欄位 | 型別 | 預設 | 範圍 | 說明 |
|---|---|---|---|---|
| `curves.{cpu,gpu,battery}.enabled` | bool | `true` | — | 該目標曲線是否參與 resolver |
| `...hysteresis_c` | float | 3.0（battery 2.0） | 1.0~8.0 | 降階需低於「當前階段溫度 − hysteresis」 |
| `...stages` | array | 見範例 | 3~8 項，`temp_c` 嚴格遞增 | 階段 |
| `stages[].temp_c` | float | — | 30.0~110.0 | 進入此階段的溫度 |
| `stages[].freq_cap_pct` | int | — | 20~100（cpu/gpu） | 該階段頻率上限百分比（相對 `cpuinfo_max_freq` / GPU 最高頻點） |
| `stages[].charge_current_ma` | int \| null | — | `null` 或 100~12000 | 充電電流上限；`null`＝不限制 |
| `stages[].boost_disable` | bool | `false` | — | 是否連動關閉充電加速（僅寫 `constant_charge_current_max` 相關節點時附帶） |
| `curves.cpu.stages[].per_cluster_pct` | object \| null | `null` | key 為 policy 字串、值 20~100 | 選配：不同叢集不同上限；`null` 表示用 `freq_cap_pct` 統一 |

- `[MUST]` 段數 < 3 或 `temp_c` 非嚴格遞增 → `E_BAD_ARG` / 設定校驗回退預設。
- `[MUST]` 「解除溫控」模式下曲線仍保留但不生效（熔斷時除外）。
- `charge_current_ma` 一律以 **mA** 儲存（契約 §0.3）；寫入 `constant_charge_current_max` 這類 **µA** 節點時乘以 1000，讀回再換算回來。

#### 5.1.5 `cpu`
| 欄位 | 型別 | 預設 | 範圍 | 說明 |
|---|---|---|---|---|
| `clusters[]` | array | `[]` | 1~8 項，`policy` 唯一 | 由 probe 的叢集數動態決定；`[]` 表示跟隨系統 |
| `clusters[].policy` | int | — | 0~32 | policy 編號 |
| `clusters[].min_khz` | int \| null | `null` | 該叢集合法頻點 | `null`＝不鎖 |
| `clusters[].max_khz` | int \| null | `null` | 同上 | `null`＝不鎖 |
| `clusters[].governor` | string \| null | `null` | 該機 `scaling_available_governors` | `null`＝不改 |
| `cores[]` | array | `[]` | 0~`nr_cpu_ids` | |
| `cores[].id` | int | — | 0~63 | |
| `cores[].online` | bool \| null | `null` | — | `null`＝不干預；受 §6.4 的核心保護規則限制 |

#### 5.1.6 `gpu`
| 欄位 | 型別 | 預設 | 範圍 | 說明 |
|---|---|---|---|---|
| `enabled` | bool | `false` | — | 後端不可用時強制 false |
| `min_khz` / `max_khz` | int \| null | `null` | 該 GPU 合法頻點 | |
| `governor` | string \| null | `null` | 後端回報的清單 | |

#### 5.1.7 `antioverride`
| 欄位 | 型別 | 預設 | 範圍 | 說明 |
|---|---|---|---|---|
| `layer1.enabled` | bool | `true` | — | 守護巡檢 |
| `layer1.interval_ms` | int | `200` | 100~1000 | 亮屏掃描間隔 |
| `layer1.dim_interval_ms` | int | `1000` | 500~5000 | 滅屏間隔 |
| `layer1.max_hits_per_10s` | int | `50` | 10~200 | 拉鋸判定 |
| `layer1.backoff_s` | int | `30` | 5~300 | 拉鋸後退避秒數 |
| `layer2.enabled` | bool | `false` | — | 寫入後 chmod 0444（僅輔助） |
| `layer3.enabled` | bool | `false` | — | 影子檔 bind mount（需全域 ns） |
| `layer3.nodes[]` | array | `[]` | 0~16 項，必須是 5.1.5/5.1.6 已鎖定的節點 | 逐節點硬鎖定 |

#### 5.1.8 `scene`
| 欄位 | 型別 | 預設 | 範圍/列舉 | 說明 |
|---|---|---|---|---|
| `enabled` | bool | `true` | — | 前台偵測與規則總開關 |
| `detect_ms` | int | `500` | 300~2000 | 亮屏偵測間隔 |
| `debounce_ms` | int | `800` | 300~3000 | 前台穩定多久才切換 |
| `ignore_pkgs[]` | array | `["com.android.systemui"]` | `^[A-Za-z0-9_.]+$`，≤ 32 項 | 瞬態前台忽略清單（輸入法請使用者自行加入） |
| `global` | object | 見 5.1.9 | — | 全域日常規則（`pkg` 固定為 `"*"`） |
| `rules[]` | array | `[]` | ≤ 64 項，`pkg` 唯一 | 應用專屬規則 |

#### 5.1.9 `app_rule`（`scene.global` 與 `scene.rules[]` 同型別）
| 欄位 | 型別 | 預設 | 範圍/列舉 | 說明 |
|---|---|---|---|---|
| `pkg` | string | `"*"` | `^[A-Za-z0-9_.]+$` 或 `*` | 包名（已去除 `:process` 後綴） |
| `enabled` | bool | `true` | — | |
| `thermal_mode` | string \| null | `null` | `stock` \| `custom` \| `bypass` \| `null` | `null`＝沿用全域模式 |
| `cpu_clusters[]` | array | `[]` | 同 5.1.5 | 該應用期間的叢集設定 |
| `gpu` | object \| null | `null` | `min_khz/max_khz/governor` | `null`＝不干預 |
| `affinity.enabled` | bool | `false` | — | 是否綁核 |
| `affinity.thread_rules[]` | array | `[]` | ≤ 32 項 | 執行緒分組規則 |
| `affinity.thread_rules[].match` | string | `"glob"` | `glob` \| `regex` | 比對方式（glob 不區分大小寫） |
| `affinity.thread_rules[].pattern` | string | — | 長度 1~64 | 例：`RenderThread`、`mali-*`、`UnityGfxDevice*` |
| `affinity.thread_rules[].cpus[]` | array | — | 1~32 個存在且未被保護的核心 | 目標核心集合 |
| `disable_screen_off_scan` | bool | `false` | — | 該應用在前台時，滅屏仍保持 anti-override 高頻巡檢 |

#### 5.1.10 `affinity`（全域）
| 欄位 | 型別 | 預設 | 範圍 | 說明 |
|---|---|---|---|---|
| `enabled` | bool | `true` | — | 總開關 |
| `protect_system` | bool | `true` | **必須為 true**（校驗強制） | 系統關鍵進程保護，不得關閉 |
| `restore_on_leave` | bool | `true` | 必須 true | 離開應用還原原 affinity mask |
| `scan_ms` | int | `2000` | 1000~5000 | 前台期間補綁掃描週期 |
| `max_procs` | int | `64` | 8~256 | 單次掃描進程上限 |
| `max_threads_per_proc` | int | `512` | 64~4096 | 單進程執行緒上限（超出只記錄 warning） |

#### 5.1.11 `log` / `update` / `export` / `safety`
| 欄位 | 型別 | 預設 | 範圍 | 說明 |
|---|---|---|---|---|
| `log.level` | string | `"info"` | `error`\|`warn`\|`info`\|`debug` | `debug` 會記錄每次 sysfs 寫入 |
| `log.max_bytes` | int | `524288` | 65536~2097152 | 單檔上限 |
| `log.rotate` | int | `3` | 1~5 | 保留份數 |
| `update.auto_check` | bool | `true` | — | 開啟 WebUI 時每 24h 檢查一次 |
| `update.interval_hours` | int | `24` | 6~168 | 自動檢查間隔 |
| `update.last_check_ms` | int | `0` | ≥ 0 | 上次檢查時間 |
| `update.allow_downgrade` | bool | `false` | — | 需二次確認才可設 true |
| `export.dest` | string | `"/sdcard/Download/HyperThermal/"` | 絕對路徑，≤ 512 字元 | 上次匯出目的地 |
| `export.recent[]` | array | `[]` | ≤ 5 項絕對路徑 | 最近使用 |
| `export.hours` | int \| null | `null` | `null`\|1\|6\|24 | `null`＝全部 |
| `export.include_probe` | bool | `true` | — | |
| `export.include_config` | bool | `false` | — | |
| `export.redact_pkg` | bool | `true` | — | 包名雜湊化 |
| `safety.risk_ack_ms` | int | `0` | ≥ 0 | 最近一次旁路風險確認 |
| `safety.safe_mode_cleared_ms` | int | `0` | ≥ 0 | 使用者手動解除安全模式的時間（Boot Guard 判斷依據） |

#### 5.1.12 完整範例（預設值，8 核 4+3+1 機型）

```json
{
  "schema_version": 2,
  "updated_ms": 1765520000000,
  "ui": { "lang": "zh-Hant", "glass_effect": true, "nav_position": "bottom",
          "last_page": 0, "poll_interval_ms": 1000, "reduce_motion": "auto" },
  "thermal": {
    "mode": "stock", "poll_ms": 1000,
    "bypass": { "sconfig": null, "disable_zones": true, "stop_services": true,
                "shadow_conf": false, "ack_risk_ms": 0 }
  },
  "failsafe": { "tier": "standard", "cpu_temp_c": 92.0, "gpu_temp_c": 92.0,
                "battery_temp_c": 48.0, "duration_s": 3, "safe_freq_pct": 60,
                "release_delta_c": 8.0, "release_hold_s": 10,
                "reentry_block_s": 60, "escalate_delta_c": 3.0, "escalate_window_s": 10 },
  "curves": {
    "cpu": { "enabled": true, "hysteresis_c": 3.0, "stages": [
      { "temp_c": 45.0, "freq_cap_pct": 100, "per_cluster_pct": null },
      { "temp_c": 55.0, "freq_cap_pct": 85,  "per_cluster_pct": null },
      { "temp_c": 65.0, "freq_cap_pct": 70,  "per_cluster_pct": null },
      { "temp_c": 75.0, "freq_cap_pct": 55,  "per_cluster_pct": null } ] },
    "gpu": { "enabled": true, "hysteresis_c": 3.0, "stages": [
      { "temp_c": 50.0, "freq_cap_pct": 100 },
      { "temp_c": 60.0, "freq_cap_pct": 80 },
      { "temp_c": 70.0, "freq_cap_pct": 65 } ] },
    "battery": { "enabled": true, "hysteresis_c": 2.0, "stages": [
      { "temp_c": 40.0, "charge_current_ma": null,    "boost_disable": false },
      { "temp_c": 44.0, "charge_current_ma": 3000, "boost_disable": false },
      { "temp_c": 47.0, "charge_current_ma": 1500, "boost_disable": true } ] }
  },
  "cpu": {
    "clusters": [ { "policy": 0, "min_khz": null, "max_khz": null, "governor": null } ],
    "cores": []
  },
  "gpu": { "enabled": false, "min_khz": null, "max_khz": null, "governor": null },
  "antioverride": {
    "layer1": { "enabled": true, "interval_ms": 200, "dim_interval_ms": 1000,
                "max_hits_per_10s": 50, "backoff_s": 30 },
    "layer2": { "enabled": false },
    "layer3": { "enabled": false, "nodes": [] }
  },
  "scene": {
    "enabled": true, "detect_ms": 500, "debounce_ms": 800,
    "ignore_pkgs": ["com.android.systemui"],
    "global": { "pkg": "*", "enabled": true, "thermal_mode": null,
                "cpu_clusters": [], "gpu": null,
                "affinity": { "enabled": false, "thread_rules": [] },
                "disable_screen_off_scan": false },
    "rules": []
  },
  "affinity": { "enabled": true, "protect_system": true, "restore_on_leave": true,
                "scan_ms": 2000, "max_procs": 64, "max_threads_per_proc": 512 },
  "log": { "level": "info", "max_bytes": 524288, "rotate": 3 },
  "update": { "auto_check": true, "interval_hours": 24, "last_check_ms": 0,
              "allow_downgrade": false },
  "export": { "dest": "/sdcard/Download/HyperThermal/", "recent": [],
              "hours": null, "include_probe": true, "include_config": false,
              "redact_pkg": true },
  "safety": { "risk_ack_ms": 0, "safe_mode_cleared_ms": 0 }
}
```

### 5.2 `config/zone_map.json`

| 欄位 | 型別 | 說明 |
|---|---|---|
| `schema_version` | int | 2 |
| `rules[]` | array | `{category, regex}`；**依序 first-match-wins**；`regex` 為 RE2 語法子集（不使用 backreference，以手寫比對器實作並附測試） |
| `unit_overrides[]` | array | `{pattern, unit}`；`unit ∈ {"millicelsius","decicelsius","celsius"}`；命中者**跳過**自動量級判定 |
| `excluded_zones[]` | array | 完全忽略的 zone type（regex） |
| `thermal_message_presets[]` | array | `{value:int, label:string, note:string}`；預設 `[]`（見 D8） |

```json
{
  "schema_version": 2,
  "rules": [
    { "category": "battery",  "regex": "(?i)^(battery|batt|bcl)" },
    { "category": "gpu",      "regex": "(?i)(gpu|kgsl|gpufreq)" },
    { "category": "dsu",      "regex": "(?i)(dsu|soc_dsu)" },
    { "category": "cpu_prime","regex": "(?i)(prime|super|cpuss-?[3-9]|cluster-?3)" },
    { "category": "cpu_big",  "regex": "(?i)(big|gold|cluster-?2)" },
    { "category": "cpu_mid",  "regex": "(?i)(mid|silver|cluster-?1)" },
    { "category": "cpu_little","regex": "(?i)(little|cpu-?[0-3]|cluster-?0|soc_therm)" },
    { "category": "skin",     "regex": "(?i)(skin|case|shell|back_cover)" },
    { "category": "quiet",    "regex": "(?i)(quiet|wifi|gpu_quiet)" },
    { "category": "xo",       "regex": "(?i)(xo|pmic|pa_therm)" },
    { "category": "modem",    "regex": "(?i)(modem|mdm|nr_therm|cp_therm)" }
  ],
  "unit_overrides": [
    { "pattern": "(?i)^battery$", "unit": "decicelsius" }
  ],
  "excluded_zones": [],
  "thermal_message_presets": []
}
```

> `rules` 的預設內容是「常見命名」啟發式，**不是**宣稱這些 zone 一定存在；不符者一律 `other` 並原樣顯示 type。使用者可在 UI 中為任一 zone 指定 category（存入 `zone_map.json` 的 `rules` 前端覆寫區塊，見 §12.6）。

### 5.3 `state/original_snapshot.json`

| 欄位 | 型別 | 說明 |
|---|---|---|
| `schema_version` | int | 2 |
| `created_ms` / `updated_ms` | int | 建立與最後更新 |
| `module_version` | string | 寫入時的模組版本（僅供診斷，不參與還原邏輯） |
| `nodes[]` | array | `{path, value, mode, uid, gid, written_value, written_ms, pending, restored, source, last_error}` |
| `nodes[].pending` | bool | `true`＝已落盤但尚未確認寫入成功；重啟時先信任原值重試 |
| `services[]` | array | `{name, state_before:"running"\|"stopped", stopped_ms, restored, last_error}` |
| `mounts[]` | array | `{target, source, fs:"none"\|"tmpfs", mounted_ms, umounted, ns_ok}` |
| `affinities[]` | array | `{pid, tid, comm, orig_mask:"3f", applied_mask:"70", applied_ms, restored}` |
| `report_last` | object | `{ms, ok, failures:[{item, code, message}]}` |

- `[MUST]` 檔案**只增不刪**：節點條目永久保留（`restored:true`），以便「二次進入旁路」時仍能以原廠值為基準。
- `[MUST]` `prepare_node` 必須先寫入 `pending:true` 並 `fsync` 檔案與目錄，才允許 `write()` sysfs。
- 實作額外保存「快照自身路徑」於記憶體（不序列化），確保 `prepare/commit` 永遠寫回同一份快照檔。
- `[MUST]` `uninstall.sh` 在 `reset-all` 成功（`report_last.ok == true`）前不得刪除資料目錄。

### 5.4 `state/runtime.json`

| 欄位 | 型別 | 說明 |
|---|---|---|
| `pid` / `started_ms` / `session_id` | int/int/string | 本次 daemon 會話 |
| `boot_guard` | object | `{count, stable_since_ms}` |
| `mode` | string | 實際生效模式（可能與 profile 不同：熔斷時被覆蓋） |
| `safe_mode` | bool | 是否安全模式（唯讀） |
| `dry_run` | bool | daemon `--dry-run` 啟動 |
| `failsafe` | object | `{state, reason, active_since_ms, cooling_lock_until_ms, escalated, trigger_temp_c, last_trigger_ms}` |
| `bypass` | object | `{active, steps_applied:[1..4], service_stop_attempts, last_restart_detected_ms}` |
| `curve` | object | 每目標 `{active_stage, last_change_ms}` |
| `scene` | object | `{foreground_pkg, active_rule, candidate_pkg, candidate_since_ms}` |
| `battery` | object | `{sign:-1\|0\|1, samples}` |
| `anti_override` | object | `{hits_total, hits_last_10s, last_hit_ms, backoff_until_ms, locked_nodes}` |
| `last_apply` | object | `{ms, ok, ops, failures[]}` |
| `degraded` | array | `["gpu","affinity",...]` 子系統降級清單 |

### 5.5 `state/probe_cache.json`
`CapabilityReport`（§8.3）原樣存入，外加 `probed_ms`、`probe_mode:"shallow"|"deep"`、`platform_fingerprint`（`ro.board.platform` + 核心版本 + `nr_cpu_ids`；用於判斷快取是否過期）。

### 5.6 `webroot/about.json`（使用者自填，程式不得內建）
```json
{ "author_name": "", "contact": "", "project_url": "https://github.com/hx358273-a11y/Xiaomi-s-customized-temperature-control-and-CPU-tuning-module",
  "description": "", "credits": [] }
```
空字串 → UI 顯示「未設定」；`credits` 為字串陣列（≤ 20 項）。

### 5.7 `update.json`（CI 產生，Phase D 實作）
```json
{ "version": "v2.0.0", "versionCode": 20000,
  "zipUrl": "https://github.com/hx358273-a11y/Xiaomi-s-customized-temperature-control-and-CPU-tuning-module/releases/download/v2.0.0/HyperThermal_CoreTuner_v2.0.0.zip",
  "changelog": "https://github.com/hx358273-a11y/Xiaomi-s-customized-temperature-control-and-CPU-tuning-module/releases/latest/download/CHANGELOG.md",
  "sha256": "<64 位小寫 hex>" }
```
`[MUST]` `versionCode` 單調遞增且 = `major*10000 + minor*100 + patch`；`module.prop`、Git 標籤、`update.json` 三者一致，CI 不一致即失敗。

---

## 6. CLI 規格

### 6.1 全域規則

- 執行身分：root（KsuWebUI / `su -c`）。`[MUST]` 啟動時檢查 `geteuid()==0`，非 root 印 `E_IPC_UNAUTHORIZED` 並退出碼 1。
- 所有輸出皆為**單一 JSON 物件**（不混雜其他文字到 stdout）；診斷訊息走 stderr。
- 指令字串解析：手寫 tokenizer（支援 `--key=value` 與 `--key value`、`--` 終止選項、單/雙引號）。`[MUST]` 不得把使用者參數拼進 shell 指令；本程式的 `Command::new` 一律使用 argv 陣列。
- 退出碼：

| 碼 | 意義 | 對應 |
|---|---|---|
| 0 | 成功 | `ok:true` |
| 1 | 一般錯誤 | 網路/IO/雜湊/IPC 協議/NotSupported |
| 2 | 參數錯誤 | `E_BAD_ARG`、`E_VALUE_OUT_OF_RANGE`、`E_FREQ_INVALID`、`E_GOVERNOR_INVALID` |
| 3 | daemon 未運行 | `E_DAEMON_DOWN`（僅寫入類指令） |
| 4 | 平台不支援 | `E_PLATFORM_UNSUPPORTED`、`E_NODE_NOT_FOUND`（目標整個不存在） |
| 5 | 寫入失敗 | `E_NODE_UNWRITABLE`、`E_SNAPSHOT_*`、`E_ROLLBACK_FAILED` |

- 全域選項：`--socket <path>`、`--config-dir <path>`（測試用）、`--timeout-ms <n>`（預設 5000）、`--quiet`（僅輸出 `ok` 與錯誤碼，WebUI 不用）。

### 6.2 指令表（完整）

> 「D」＝daemon 必須在線；「O」＝可離線執行（唯讀）；「W」＝寫入類；「X」＝擴充指令（本契約新增，理由見 §1 D5/D6/§6.3）。

| # | 指令 | 參數 | 類 | 說明 |
|---|---|---|---|---|
| 1 | `status` | — | O | 完整狀態（§8.1） |
| 2 | `probe` | `[--json] [--deep] [--no-write]` | O | 能力報告（§8.3）；`--json` 為預設輸出格式（保留參數以符合規格） |
| 3 | `apply-config` | — | D/W | 重新載入 `profile.json` 並套用（等於 SIGHUP 的效果） |
| 4 | `set-temp-mode` | `<stock\|custom\|bypass>` `[--i-understand-the-risk]` | D/W | 切換溫控模式（事務性） |
| 5 | `lock-cpu` | `<policy_id> <min_khz> <max_khz> <governor>` | D/W | 鎖定單一叢集；`min/max` 可用 `-` 表示不變更 |
| 6 | `lock-gpu` | `<min_khz> <max_khz> [governor]` | D/W | GPU 鎖頻 |
| 7 | `set-core-online` | `<cpu_id> <0\|1>` | D/W | 單核上下線（受 §6.4 核心保護規則限制） |
| 8 | `profile` | `list` \| `get <name>` \| `set <name> <json_file>` \| `delete <name>` \| `apply <name>` (X) | D（`list/get` 可 O） | 具名預設集：存於 `config/presets/<name>.json`；`set` 僅儲存不啟用，`apply` 才啟用 |
| 9 | `app-rule` | `list` \| `set <pkg> <json\|@file>` \| `delete <pkg>` | D | 應用規則（寫入 `profile.scene.rules`） |
| 10 | `thermal-curve` | `get <cpu\|gpu\|battery>` \| `set <cpu\|gpu\|battery> [json_file]` | D（`get` 可 O） | `set` 無檔案時讀 stdin |
| 11 | `failsafe` | `get` \| `set <standard\|conservative>` | D（`get` 可 O） | 熔斷檔位；`get` 回傳實際閾值與狀態 |
| 12 | `log` | `tail [--lines N]` \| `export --dest <abs> [...]` | `tail` O、`export` D | §6.6 |
| 13 | `fs-list` | `--dir <abs>` | D | 只列子目錄（≤ 500 筆） |
| 14 | `fs-mkdir` | `--dir <abs>` | D | 建立單層資料夾 |
| 15 | `update` | `status` \| `download --url <https> --sha256 <hex>` \| `install --zip <path> [--allow-downgrade]` | `status` O、其餘 D | §6.7 |
| 16 | `reset-all` | `[--force]` | O | 依快照還原；`--force` 不要求 daemon |
| 17 | `dry-run` | `<任一寫入類指令>` | D | 只輸出將寫入的節點/值，不寫入 |
| 18 | `safe-mode` | `get` \| `clear` (X) | D（`get` 可 O） | Boot Guard 安全模式的查詢/解除 |
| 19 | `apply-plan` | `[--file <path>] [--dry-run]` (X) | D/W | 原子套用設定補丁（第 2 頁批次套用） |
| 20 | `version` | — | O | `{version, version_code, schema_version, build}` |
| 21 | `help` | — | O | 指令清單（純文字到 stdout，非 JSON；唯一例外） |

補充說明：
- `lock-cpu` / `lock-gpu` 的頻率與 `governor` 參數填 `-` 表示「不變更」（沿用 `profile` 或目前值）；`min`/`max` 至少一個必須是數字。
- `probe --deep` 會對「將要寫入」的節點執行「讀 → 寫回原值 → 讀驗證」，僅供手動診斷，耗時且會寫 sysfs；`--no-write` 強制只做淺層探測（等同忽略 `--deep`）。
- `--i-understand-the-risk` 只對 `set-temp-mode bypass` 有效，其他指令帶了會被忽略並記 warning。
- daemon 啟動形式：`hyper_tunerd --daemon`（service.sh 使用）與 `hyper_tunerd daemon [--foreground] [--dry-run] [--log-level <error|warn|info|debug>] [--socket <path>] [--config-dir <path>]` 等價；`--foreground` 只影響是否 `setsid`。非 daemon 模式即 CLI。

### 6.3 擴充指令的正當性（契約變更記錄）

| 指令 | 為何不能省略 | 替代方案與被否決原因 |
|---|---|---|
| `apply-plan` (X) | 第 2 頁一次改 4 叢集 + GPU + 核心，逐條下會留下半套狀態 | 前端串接多條 `lock-cpu`：任一失敗無法回滾前幾條，且中間態可長達數百 ms |
| `safe-mode clear` (X) | 4.6 要求 UI 有「重新啟用」，無此指令只能刪檔 | 直接刪 `state/safe_mode`：WebView 無檔案 API，只能靠 shell，破壞權限模型 |
| `profile apply` (X) | `profile set` 只儲存，需一個啟用入口 | 讓 `set` 直接啟用：語意混淆，且無法先存多組預設 |

### 6.4 參數與校驗

| 參數 | 規則 | 失敗碼 |
|---|---|---|
| `policy_id` | 0~32，且必須存在於 probe 的 clusters | `E_BAD_ARG` / `E_NODE_NOT_FOUND` |
| `min_khz` / `max_khz` | 100000~6000000；必須在 `scaling_available_frequencies`（或 `cpuinfo_min/max` 範圍）內；`min > max` 拒絕 | `E_FREQ_INVALID` |
| `governor` | 必須在 `scaling_available_governors` | `E_GOVERNOR_INVALID` |
| `cpu_id` | 0~63；必須存在且 `online` 節點可寫；受核心保護規則限制（cpu0 不可關、線上 ≥ 4、每叢集 ≥ 1） | `E_CORE_PROTECTED` |
| `<name>` | `^[a-z0-9][a-z0-9_-]{0,31}$` | `E_BAD_ARG` |
| `pkg` | `^[A-Za-z0-9_.]+$`，≤ 128 字元 | `E_BAD_ARG` |
| `--dest` | 絕對路徑、UTF-8、≤ 512 字元、無 `..` 段、單一檔名 | `E_DEST_INVALID` |
| `--url` | `^https://github\.com/hx358273-a11y/Xiaomi-s-customized-temperature-control-and-CPU-tuning-module/releases/download/[A-Za-z0-9._/-]+\.zip$` | `E_URL_FORBIDDEN` |
| `--sha256` | `^[0-9a-f]{64}$` | `E_BAD_ARG` |
| `--lines` | 1~5000，預設 200 | `E_BAD_ARG` |
| `--hours` | 1、6、24 或省略（全部） | `E_BAD_ARG` |

### 6.5 CLI 範例（含退出碼）

```bash
# 1) 狀態（daemon 在線）
hyper_tunerd status
# {"ok":true,"schema_version":2,"ts_ms":1765520000123,"data":{...}}

# 2) 鎖定 policy4 至 2.0~2.6 GHz、schedutil
hyper_tunerd lock-cpu 4 2000000 2600000 schedutil
# 成功：data{policy:4, applied:{min_khz:2000000,max_khz:2600000,governor:"schedutil"},
#           verified:{min_khz:2000000,max_khz:2600000,governor:"schedutil"}, writes:[...]}

# 3) 預覽（不寫入）
hyper_tunerd dry-run lock-cpu 4 2000000 2600000 schedutil | jq '.data.plan.ops'
# [{"path":"/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq","old":"3000000","new":"2600000","source":"user","valid":true}, ...]

# 4) 旁路（需風險確認，否則 E_RISK_NOT_ACK / 退出碼 5）
hyper_tunerd set-temp-mode bypass
hyper_tunerd set-temp-mode bypass --i-understand-the-risk

# 5) 匯出日誌
hyper_tunerd log export --dest /sdcard/Download/HyperThermal/ --hours 24 --redact-pkg
# {"ok":true,...,"data":{"path":"/sdcard/Download/HyperThermal/hyper_tunerd_log_25069PTEBG_20261213_144810.txt",
#   "bytes":182344,"lines":2210,"redacted":true,"warnings":[]}}

# 6) daemon 未運行時嘗試寫入
hyper_tunerd set-temp-mode custom
# {"ok":false,...,"error":{"code":"E_DAEMON_DOWN","message":"守護進程未運行，無法套用變更。"}}
# 退出碼 3
```

### 6.6 `log` 子指令

| 子指令 | 參數 | daemon | 說明 |
|---|---|---|---|
| `log tail` | `[--lines N]` | 否（直讀檔案，O_RDONLY，取末尾 N 行） | 回 `data{lines:[string], total_lines}` |
| `log export` | `--dest <abs> [--hours N] [--all] [--include-probe] [--include-config] [--redact-pkg] [--overwrite] [--mkdir]` | 是（重任務走 worker，逾時 120s） | `data{path,bytes,lines,redacted,warnings[]}` |

- `--all` 與 `--hours` 互斥，同時出現 → `E_BAD_ARG`。
- 匯出內容段落固定順序：`== 基本資訊 ==`、`== 運作狀態 ==`、`== 事件摘要 ==`、`== 被覆寫統計 ==`、`== 日誌 ==`、`[== probe 報告 ==]`、`[== 設定檔 ==]`。
- 包名 redact：`SHA-256(pkg)` 前 6 位 hex 小寫，前綴 `pkg#`，同一份匯出內一致。

### 6.7 `update` 子指令

| 子指令 | 參數 | 說明 |
|---|---|---|
| `update status` | — | `data{current_version, current_version_code, repo_owner, repo_name, backend:{curl:bool,wget:bool,installer:"ksud"\|"apd"\|null}, last_check_ms, downloaded_zip, network_allowed:true}` |
| `update download` | `--url <https> --sha256 <hex>` | 下載到 `update/`，副檔名必須 `.zip`，大小上限 128MB；成功回 `data{path,bytes,sha256}` |
| `update install` | `--zip <abs>` `[--allow-downgrade]` | 以 `ksud module install` / `apd module install` 安裝；回 `data{installed:true,method,restart_required:true,stdout_tail}` |

- 下載期間不得停止 daemon 或釋放溫控（規格 6.7.4）。
- 下載失敗/雜湊不符 → 刪除部分檔案；`E_HASH_MISMATCH` 不保留任何暫存。

---

## 7. IPC 協議（Unix Domain Socket）

### 7.1 連線與授權

- 路徑：`/data/adb/hyper_core_tuner/run/tunerd.sock`（權限 0600，所屬 root:root，目錄 0700）。
- `[MUST]` accept 後以 `SO_PEERCRED` 驗證 `uid == 0`；不符 → 回 `E_IPC_UNAUTHORIZED` 並立即關閉（不記錄對方 uid 以外的資訊）。
- 一個連線只處理一個請求，回應後關閉（keep-alive 不支援）。請求抵達後 3 秒內必須開始回應；單一短請求處理上限 5 秒（長任務例外）。

### 7.2 幀格式（NDJSON）

請求（單行，≤ 256 KiB）：
```json
{"schema_version":2,"id":"8123-17-1765520000123","cmd":"status","args":{}}
```
回應（單行，≤ 4 MiB）：
```json
{"ok":true,"schema_version":2,"ts_ms":1765520000150,"data":{"sample_age_ms":214}}
```
錯誤：
```json
{"ok":false,"schema_version":2,"ts_ms":1765520000150,
 "error":{"code":"E_NODE_UNWRITABLE","message":"節點不可寫：/sys/.../scaling_max_freq",
          "detail":{"path":"/sys/.../scaling_max_freq","errno":13}}}
```
- IPC 的 `args` 直接對應 CLI 參數：子指令以 `{"sub":"export"}` 表示（例 `log export` → `{"sub":"export","dest":"..."}`），其餘欄位與 CLI 同名。
- 回應中的 `data` / `error` 只會出現其中一個（另一個以省略方式不序列化），CLI 以 `ok` 判斷。
- `[MUST]` 回應的 `id` 不重複回傳（目前不用於配對；保留欄位給未來 pipeline）。CLI 不驗證 id。
- `[MUST]` 解析失敗（非 JSON / 缺欄位 / 未知 cmd）→ `E_IPC_PROTOCOL`（未知 cmd）或 `E_BAD_ARG`（缺欄位），並記錄 warn。
- `[MUST]` `schema_version != 2` → `E_IPC_PROTOCOL`。

### 7.3 請求分派

```
accept → peer 驗證 → 讀一行 → 解析
  ├─ cmd ∈ LONG_TASKS {log_export, update_download, probe_full} → 嘗試移交 worker
  │     └─ worker 忙碌 → E_BUSY（不排隊；前端退避重試）
  ├─ cmd 為寫入類 → 取交易鎖（try_lock）→ 失敗 E_BUSY → 執行 → 釋放
  └─ 其他 → 主執行緒直接執行
```

- 短請求在主執行緒同步執行，**不得**在 handler 內 sleep 或等待 > 100ms（probe 走快取）。
- 交易鎖保證同一時間只有一個寫入交易（apply-plan / set-temp-mode / lock-* / apply-config）。
- failsafe 不受交易鎖影響（它在 tick 內執行，且 tick 不會被 handler 打斷）。

### 7.4 逾時與斷線

| 情境 | 行為 |
|---|---|
| 連線後 3s 內無完整行 | 關閉連線，記 debug |
| 回應寫入失敗（EPIPE） | 丟棄，記 debug（CLI 已超時） |
| CLI 逾時 | CLI 印 `E_TIMEOUT`（退出碼 1）；daemon 端繼續完成或回滾，不因斷線中途放棄（寫入交易必須完成） |
| daemon 重啟 | CLI 連線失敗 → `E_DAEMON_DOWN`（退出碼 3） |

### 7.5 CLI 離線降級表

| 指令 | daemon 離線時 |
|---|---|
| `status` | 自行組裝**精簡狀態**：`daemon{uptime_s:0,running:false}`、快取遙測（`state/probe_cache.json` + 直讀目前 sysfs）、`runtime.json` 的 `mode`/`failsafe`；`data.degraded:["daemon_down"]` |
| `probe` | 自行執行 `probe_shallow`（唯讀，不寫入、不寫 profile） |
| `version` / `profile list` / `profile get` / `thermal-curve get` / `failsafe get` / `log tail` / `update status` / `safe-mode get` | 直接讀檔 |
| `reset-all --force` | 直接依 `original_snapshot.json` 還原（同一份 `restore_all` 實作） |
| 其他寫入類 | `E_DAEMON_DOWN`，退出碼 3 |

---

## 8. JSON 回應完整欄位表

> 所有回應外殼：`ok:bool`、`schema_version:int(=2)`、`ts_ms:int`、`data:object|null`、`error:object|null`。
> 表中「可空」表示可為 `null`；「∅」表示欄位不存在（不是 null）。

### 8.1 `status` → `data`

| 欄位 | 型別 | 單位 | 可空 | 說明 |
|---|---|---|---|---|
| `sample_age_ms` | int | ms | — | 遙測快照距現在的時間（≤ 1000 正常；> 3000 表示取樣卡住） |
| `daemon.running` | bool | — | — | 透過 IPC 呼叫時必為 true；`status` 的離線模式為 false（`degraded:["daemon_down"]`） |
| `daemon.uptime_s` | int | s | — | |
| `daemon.started_ms` | int | ms | — | |
| `daemon.version` | string | — | — | 例 `"2.0.0"` |
| `daemon.version_code` | int | — | — | `20000` |
| `daemon.pid` | int | — | — | |
| `daemon.mode_safe_boot` | bool | — | — | 安全模式（唯讀） |
| `daemon.dry_run` | bool | — | — | |
| `daemon.degraded` | array\<string\> | — | — | 例 `["gpu","affinity"]` |
| `thermal.mode` | string | — | — | 實際生效模式（熔斷時可能與 profile 不同） |
| `thermal.profile_mode` | string | — | — | `profile.thermal.mode`（使用者意圖） |
| `thermal.failsafe_active` | bool | — | — | 是否處於熔斷觸發/冷卻鎖定 |
| `thermal.failsafe.state` | string | — | — | `idle\|arming\|triggered\|cooling\|released` |
| `thermal.failsafe.reason` | string | — | ✔ | `cpu_temp\|gpu_temp\|battery_temp\|escalation` |
| `thermal.failsafe.trigger_temp_c` | number | °C | ✔ | 觸發時的最高溫 |
| `thermal.failsafe.triggered_ms` | int | ms | ✔ | |
| `thermal.failsafe.cooling_lock_remains_s` | int | s | — | 0 表示不在冷卻鎖定 |
| `thermal.failsafe.bypass_block_remains_s` | int | s | — | 旁路禁止剩餘秒數 |
| `thermal.bypass.active` | bool | — | — | |
| `thermal.bypass.steps_applied` | array\<int\> | — | — | 1~4 |
| `thermal.curves.cpu.active_stage` | int | — | — | 目前生效階段索引（0 起） |
| `thermal.curves.gpu.active_stage` | int | — | — | |
| `thermal.curves.battery.active_stage` | int | — | — | |
| `thermal.zone_count` | int | — | — | 全部 zone 數 |
| `thermal.valid_zone_count` | int | — | — | 通過合理性檢查者 |
| `thermal.zones[]` | array\<object\> | — | — | 見 8.1.1 |
| `cpu.clusters[]` | array\<object\> | — | — | 見 8.1.2 |
| `cpu.cores[]` | array\<object\> | — | — | 見 8.1.3 |
| `cpu.load_pct` | number | % | — | 全機 CPU 負載（`/proc/stat` 差分） |
| `gpu.available` | bool | — | — | 後端不可用 → false，其餘 gpu 欄位仍存在但為 null/0 |
| `gpu.backend` | string | — | ✔ | `qualcomm_kgsl\|mediatek_gpufreqv2\|devfreq\|null` |
| `gpu.cur_khz` | int | kHz | ✔ | |
| `gpu.min_khz` / `gpu.max_khz` | int | kHz | ✔ | |
| `gpu.load_pct` | number | % | ✔ | |
| `gpu.governor` | string | — | ✔ | |
| `gpu.temp_c` | number | °C | ✔ | 取得分類為 gpu 的最高有效溫度 |
| `battery.temp_c` | number | °C | ✔ | |
| `battery.voltage_mv` | int | mV | ✔ | |
| `battery.current_ma` | int | mA | ✔ | 充電為正（已校準） |
| `battery.power_w` | number | W | ✔ | `voltage_mv * current_ma / 1e6`，保留 2 位 |
| `battery.status` | string | — | ✔ | `Charging\|Discharging\|Full\|NotCharging\|Unknown` |
| `battery.level_pct` | number | % | ✔ | |
| `battery.sign_calibrated` | bool | — | — | false 時 `current_ma` 可能符號相反，UI 需標示 |
| `scene.foreground_pkg` | string | — | ✔ | 已去 `:process` |
| `scene.active_profile` | string | — | — | `"*"`（全域）或包名 |
| `scene.pending_pkg` | string | — | ✔ | 防抖中的候選 |
| `scene.debounce_remaining_ms` | int | ms | — | |
| `scene.locked_nodes_count` | int | — | — | anti-override 鎖定節點數 |
| `scene.override_hits` | int | — | — | 累計被覆寫次數 |
| `scene.override_hits_last_10s` | int | — | — | 近 10 秒 |
| `scene.backoff_until_ms` | int | ms | — | 拉鋸退避結束時間 |
| `screen_on` | bool | — | — | |
| `limits.cpu_temp_c` / `gpu_temp_c` / `battery_temp_c` | number | °C | — | 目前熔斷閾值（UI 畫距離用） |
| `limits.failsafe_tier` | string | — | — | |
| `limits.safe_freq_pct` | int | % | — | |
| `snapshot.nodes` | int | — | — | 快照中的節點數 |
| `snapshot.services` | int | — | — | |
| `snapshot.mounts` | int | — | — | |
| `snapshot.affinities` | int | — | — | |
| `snapshot.last_restore_ok` | bool | — | ✔ | 上次 reset 結果；從未還原過為 null |

#### 8.1.1 `thermal.zones[]`
| 欄位 | 型別 | 說明 |
|---|---|---|
| `id` | string | `thermal_zoneN` 的 N，或 `battery` |
| `type` | string | 原始 type 字串（不翻譯） |
| `category` | string | `cpu_little/cpu_mid/cpu_big/cpu_prime/dsu/gpu/battery/skin/quiet/xo/modem/other` |
| `temp_c` | number | 1 位小數；無效時為 0.0 |
| `valid` | bool | 合理性檢查（0 < t < 150） |
| `raw` | int | 原始讀值（診斷用） |
| `unit` | string | `millicelsius/decicelsius/celsius`（實際判定結果） |

#### 8.1.2 `cpu.clusters[]`
| 欄位 | 型別 | 說明 |
|---|---|---|
| `policy` | int | |
| `cpus[]` | array\<int\> | 由 `related_cpus` 解析 |
| `present` | bool | policy 目錄存在且可讀 |
| `min_khz` / `max_khz` / `cur_khz` | int | |
| `governor` | string | 讀不到時 `""` |
| `available_governors[]` | array\<string\> | |
| `available_freqs_khz[]` | array\<int\> | 由大到小（依核心回報順序，不重排） |
| `overridden_count` | int | anti-override 對此叢集的回寫次數 |

#### 8.1.3 `cpu.cores[]`
| 欄位 | 型別 | 說明 |
|---|---|---|
| `id` | int | |
| `online` | bool | |
| `cur_khz` | int | 離線時 0 |
| `load_pct` | number | 無資料時 0 |
| `cluster` | int | 所屬 policy |
| `protected` | bool | 是否受保護（cpu0、每叢集最後一顆） |

#### 8.1.4 `status` 完整範例
```json
{"ok":true,"schema_version":2,"ts_ms":1765520000150,"data":{
  "sample_age_ms": 214,
  "daemon": {"running":true,"uptime_s":3721,"started_ms":1765516279000,
             "version":"2.0.0","version_code":20000,"pid":8123,
             "mode_safe_boot":false,"dry_run":false,"degraded":[]},
  "thermal": {
    "mode":"custom","profile_mode":"custom","failsafe_active":false,
    "failsafe":{"state":"idle","reason":null,"trigger_temp_c":null,"triggered_ms":null,
                "cooling_lock_remains_s":0,"bypass_block_remains_s":0},
    "bypass":{"active":false,"steps_applied":[]},
    "curves":{"cpu":{"active_stage":1},"gpu":{"active_stage":0},"battery":{"active_stage":0}},
    "zone_count":42,"valid_zone_count":39,
    "zones":[
      {"id":"thermal_zone0","type":"cpu-0-0-usr","category":"cpu_little","temp_c":41.2,"valid":true,"raw":41200,"unit":"millicelsius"},
      {"id":"thermal_zone1","type":"gpuss-0-usr","category":"gpu","temp_c":39.8,"valid":true,"raw":39800,"unit":"millicelsius"},
      {"id":"battery","type":"battery","category":"battery","temp_c":33.5,"valid":true,"raw":335,"unit":"decicelsius"}
    ]},
  "cpu": {
    "load_pct": 23.4,
    "clusters":[
      {"policy":0,"cpus":[0,1,2,3],"present":true,"min_khz":300000,"max_khz":2100000,
       "cur_khz":1200000,"governor":"sugov_ext",
       "available_governors":["sugov_ext","conservative","powersave","performance","schedutil"],
       "available_freqs_khz":[2100000,2000000,1900000,1800000,1700000,1600000,1500000,1400000,1300000,1200000,1100000,1000000,900000,800000,700000,600000,500000,400000,300000],
       "overridden_count":3},
      {"policy":4,"cpus":[4,5,6],"present":true,"min_khz":400000,"max_khz":2600000,
       "cur_khz":1800000,"governor":"sugov_ext",
       "available_governors":["sugov_ext","conservative","powersave","performance","schedutil"],
       "available_freqs_khz":[3000000,2900000,2800000,2700000,2600000,2500000,2400000,2300000,2200000,2100000,2000000,1900000,1800000,1700000,1600000,1500000,1400000,1300000,1200000,1100000,1000000,900000,800000,700000,600000,500000,400000],
       "overridden_count":0},
      {"policy":7,"cpus":[7],"present":true,"min_khz":1000000,"max_khz":3250000,
       "cur_khz":2100000,"governor":"sugov_ext",
       "available_governors":["sugov_ext","conservative","powersave","performance","schedutil"],
       "available_freqs_khz":[3250000,3200000,3100000,3000000,2900000,2800000,2700000,2600000,2500000,2400000,2300000,2200000,2100000,2000000,1900000,1800000,1700000,1600000,1500000,1400000,1300000,1200000,1100000,1000000],
       "overridden_count":1}
    ],
    "cores":[
      {"id":0,"online":true,"cur_khz":1200000,"load_pct":11.2,"cluster":0,"protected":true},
      {"id":4,"online":true,"cur_khz":1800000,"load_pct":8.7,"cluster":4,"protected":true},
      {"id":7,"online":true,"cur_khz":2100000,"load_pct":3.1,"cluster":7,"protected":true}
    ]},
  "gpu": {"available":true,"backend":"qualcomm_kgsl","cur_khz":680000,"min_khz":220000,
          "max_khz":1200000,"load_pct":12.0,"governor":"msm-adreno-tz","temp_c":39.8},
  "battery": {"temp_c":33.5,"voltage_mv":4312,"current_ma":-412,"power_w":-1.78,
              "status":"Discharging","level_pct":68.0,"sign_calibrated":true},
  "scene": {"foreground_pkg":"com.miui.home","active_profile":"*","pending_pkg":null,
            "debounce_remaining_ms":0,"locked_nodes_count":6,"override_hits":14,
            "override_hits_last_10s":0,"backoff_until_ms":0},
  "screen_on": true,
  "limits": {"cpu_temp_c":92.0,"gpu_temp_c":92.0,"battery_temp_c":48.0,
             "failsafe_tier":"standard","safe_freq_pct":60},
  "snapshot": {"nodes":6,"services":0,"mounts":0,"affinities":0,"last_restore_ok":true}
}}
```

### 8.2 `set-temp-mode` / `lock-cpu` / `lock-gpu` / `set-core-online`

| 指令 | `data` 欄位 |
|---|---|
| `set-temp-mode` | `{mode, previous_mode, dry_run:bool, steps:[{step:int,name:string,ok:bool,detail:string}], verified:{mode:string}, rollback_performed:bool}` |
| `lock-cpu` | `{policy:int, applied:{min_khz,max_khz,governor}, verified:{min_khz,max_khz,governor}, writes:[{path,old,new,ok}], overridden_by_system:bool}` |
| `lock-gpu` | `{applied:{min_khz,max_khz,governor}, verified:{...}, writes:[...], backend:string}` |
| `set-core-online` | `{cpu:int, requested_online:bool, verified_online:bool, total_online:int, protected_reason:null\|string, writes:[...]}` |

- `applied.*` 為「實際送出的合法化後值」（頻點已校正）；`verified.*` 為讀回值，兩者不同表示核心拒絕或系統秒改。
- `writes[]` 每筆 `{path, old, new, ok}`；`old` 為寫入前的值（字串，保留原始格式）。
- 保護規則拒絕時：`error.code = E_CORE_PROTECTED`，`detail.{rule: "keep_cpu0\|min_online_4\|per_cluster_1", current_online, target_online}`。

### 8.3 `probe` → `data`（能力報告）

| 區塊 | 欄位 |
|---|---|
| `generated_ms` / `probe_mode` / `duration_ms` | `int` / `"shallow"\|"deep"` / `int` |
| `platform` | `{soc_manufacturer, board_platform, hardware, device_model, device_code, kernel_release, android_sdk, android_release, hyperos_version, selinux_mode, mount_ns_global, root_provider, fingerprint}` |
| `cpu` | `{nr_cpus, cpufreq_base, clusters:[8.3.1], cores:[{id, present, online, cpufreq_link}]}` |
| `gpu` | `{available, backend, reason, freqs_khz[], cur_khz, governor, load_supported, nodes:{...路徑對照}}` |
| `thermal` | `{zone_count, zones:[{id,type,category,temp_c,unit_detected,raw,temp_readable,mode_writable,policy_writable}], thermal_message:{present,path,current,sconfig_writable,values[]}}` |
| `battery` | `{present, path, temp_c, unit_detected, current_ma, voltage_mv, status, capacity_pct, constant_charge_current_max_ma, charge_current_writable}` |
| `screen` | `{detect:"backlight"\|"leds"\|"fb_blank"\|"fallback_always_on", path, on}` |
| `cpuset` | `{top_app_path, exists, cgroup_version, oom_adj_readable}` |
| `services` | `{running:[string], known_thermal:[string], can_ctl_stop:bool, scanning_notes}` |
| `nodes[]` | 每個關鍵節點的探測結果：`{path, purpose, exists, readable, writable, raw, unit_guess, confidence, note}` |
| `warnings[]` | `string` |

#### 8.3.1 `cpu.clusters[]`
`{policy, cpus[], present, related_cpus_raw, min_khz, max_khz, cur_khz, governor, governors[], freqs_khz[], freq_count, notes}`

> `[MUST]` `probe` **不得**因為任何單一節點缺失而整體失敗；缺失一律進 `warnings` 並在對應欄位標 `false/null`。

### 8.4 `apply-plan`（X）

輸入：
```json
{"patch": {"cpu": {"clusters":[{"policy":4,"min_khz":2000000,"max_khz":2600000,"governor":"schedutil"}]},
           "gpu": {"enabled":true,"min_khz":300000,"max_khz":900000}},
 "dry_run": false}
```
`data`：
```json
{"ok":true,"schema_version":2,"ts_ms":1765520000200,"data":{
  "dry_run": false,
  "plan": {"ops":[{"path":"/sys/.../policy4/scaling_min_freq","old":"400000","new":"2000000","source":"user","valid":true}]},
  "applied": [{"key":"cpu.clusters[policy=4]","ok":true,"writes":2}],
  "rolled_back": [],
  "profile_updated_ms": 1765520000200
}}
```
- `[MUST]` 任一步失敗 → 逆序回滾已套用步驟，`error.code = E_ROLLBACK_FAILED`（若回滾也失敗）或原始錯誤碼，`detail.rolled_back` 列出成功回滾項。
- `dry_run:true` 時不寫 sysfs、不寫 profile，只回 `plan`。

### 8.5 `thermal-curve` / `failsafe` / `app-rule` / `profile`

| 指令 | `data` |
|---|---|
| `thermal-curve get <t>` | `{target, enabled, hysteresis_c, stages[], active_stage:int}`（`stages` 同 5.1.4） |
| `thermal-curve set <t>` | `{target, stages_count, validated:true, active_stage}` |
| `failsafe get` | `{tier, thresholds:{cpu_temp_c,gpu_temp_c,battery_temp_c,duration_s,safe_freq_pct,release_delta_c,release_hold_s,reentry_block_s}, state, cooling_lock_remains_s, bypass_block_remains_s, last_trigger_ms}` |
| `failsafe set` | `{tier, thresholds:{...}, applied:true}` |
| `app-rule list` | `{rules:[app_rule...], global:app_rule, count}` |
| `app-rule set/delete` | `{pkg, total_rules, updated_ms}` |
| `profile list` | `{presets:[{name, updated_ms, is_current:bool}], count}` |
| `profile get` | `{name, profile: <完整 profile 物件>}` |
| `profile set` | `{name, validated:true, warnings:[]}` |
| `profile apply` | 同 `apply-config`：`{applied:true, mode, ops:int, profile_updated_ms}` |
| `apply-config` | `{applied:true, mode, ops:int, warnings:[]}` |

- `profile get` / `profile apply` / `profile delete` / `app-rule delete` 對不存在的名稱 → `E_BAD_ARG`（退出碼 2），`detail.{name}`；`profile set` 一律建立或覆寫，不報此錯。

### 8.6 `reset-all`

```json
{"ok":true,"schema_version":2,"ts_ms":1765520000500,"data":{
  "restored":[{"kind":"node","target":"/sys/.../scaling_max_freq","from":"2600000","to":"3000000","ok":true},
              {"kind":"service","target":"mi_thermald","from":"stopped","to":"started","ok":true},
              {"kind":"mount","target":"/vendor/etc/thermal.conf","from":"mounted","to":"umounted","ok":true},
              {"kind":"affinity","target":"4321:4330","from":"70","to":"3f","ok":true}],
  "failures":[{"kind":"node","target":"/sys/...","code":"E_NODE_UNWRITABLE","message":"..."}],
  "ok":true,
  "duration_ms":812
}}
```
- `[MUST]` 個別失敗不中止；全部嘗試後回報。`data.ok = (failures 為空)`；但外層 `ok:true`（指令本身已執行）。前端以 `data.ok` 判定。
- 還原順序：affinity → mounts → services → nodes（逆序）→ 核心 online → 清除 runtime 鎖定狀態。

### 8.7 `log export` / `fs-list` / `fs-mkdir`

| 指令 | `data` |
|---|---|
| `log export` | `{path, bytes, lines, redacted:bool, warnings:[string], duration_ms}` |
| `fs-list` | `{dir, parent, readable, writable, dirs:[{name,path,readable,writable}], truncated:bool, hidden_skipped:int}` |
| `fs-mkdir` | `{path, created:true}` |

- `fs-list`：不列檔案、不讀內容、不跟隨符號連結（符號連結目錄以 `readable:false` 呈現）；`hidden_skipped` 為以 `.` 開頭者數量（不列出）。

### 8.8 `update` / `safe-mode` / `version` / `dry-run`

| 指令 | `data` |
|---|---|
| `update status` | `{current_version, current_version_code, repo_owner, repo_name, backend:{curl,wget,installer}, last_check_ms, downloaded_zip, network_allowed:true}` |
| `update download` | `{path, bytes, sha256, duration_ms}` |
| `update install` | `{installed:true, method:"ksud"\|"apd", restart_required:true, stdout_tail:string}` |
| `safe-mode get` | `{forced:bool, safe_mode:bool, reason:null\|string, since_ms:null\|int, boot_guard_count:int, can_clear:bool}` |
| `safe-mode clear` | `{safe_mode:false, effective_after_restart:false, note:"所有控制功能已恢復"}` |
| `version` | `{version, version_code, schema_version, build_target, git_commit}` |
| `dry-run` | `{plan:{ops:[{path,old,new,source,valid}], warnings:[]}, writes_performed:0}` |

### 8.9 前端使用的錯誤呈現契約

- `error.message` 已是繁體中文，可直接顯示；但三語介面下前端**必須**以 `error.code` 查自己的 i18n 字典（找不到時才退回 `error.message`）。
- `error.detail` 一律是物件或 null；前端不得依賴其中欄位做流程控制（唯一例外：`detail.rule` 用於顯示保護原因）。

---

## 9. 狀態機與優先序

### 9.1 溫控模式狀態機（`thermal.mode`）

| 目前 | 事件 | 條件 | 下一個 | 動作 |
|---|---|---|---|---|
| stock | `set-temp-mode custom` | 曲線合法 | custom | 套用曲線當前階段 |
| stock | `set-temp-mode bypass` | 風險已確認 + 非冷卻鎖定 + 非旁路封鎖期 | bypass | 逐級套用 1→3（可選 4） |
| custom | `set-temp-mode stock` | — | stock | 還原曲線造成的節點，停止寫入 |
| custom | `set-temp-mode bypass` | 同上 | bypass | 先還原曲線，再旁路 |
| bypass | `set-temp-mode stock` | — | stock | 還原旁路各級 → 還原曲線 → 原廠 |
| bypass | `set-temp-mode custom` | — | custom | 還原旁路 → 套用曲線 |
| bypass | 熔斷觸發 | 任何 | custom 或 stock | 強制退出旁路並還原；`bypass_block_until = now + reentry_block_s` |
| custom/stock | 熔斷觸發 | 任何 | 不變（只是疊加降頻） | 進入 failsafe overlay |
| 任意 | 安全模式啟動 | Boot Guard 三次 | safe（唯讀） | 停用所有控制、還原為原廠值 |
| 任意 | 偵測到 `disable`/`remove` | 任何 | exiting | `reset_all()` → 退出 |

- `[MUST]` 每次模式切換是**交易**：`prepare 快照 → 套用 → 驗證 → commit`；任何步驟失敗 → 逆序回滾 → 回報，且 `runtime.mode` 保持原值。
- `[MUST]` `bypass` 進入前：`ack_risk_ms` 必須 ≥ 本次 `set-temp-mode` 呼叫時間 − 60s（前端 5 秒倒數＋勾選；後端再驗 `--i-understand-the-risk`）。

### 9.2 熔斷狀態機（overlay，任何模式都存在）

```
                 連續超標 duration_s
   idle ──超標開始──> arming ────────────────> triggered
     ^                  │ 溫度回落（未達觸發）  │
     │                  └──> idle             │ 強制還原旁路/曲線、降頻、限流
     │                                        v
     │                                    cooling（冷卻鎖定）
     │   溫度 ≤ 閾值 − release_delta_c 且持續 release_hold_s
     └──────────────── released <─────────────┘
                          （降頻解除；若曾旁路則 mode 已改變）
```

| 狀態 | 條件 | 動作 | 可進入旁路 |
|---|---|---|---|
| `idle` | 未超標 | 正常套用 desired | 是（需風險確認） |
| `arming` | 任一有效溫度 ≥ 對應閾值 | 記錄 `arming_since`、UI 顯示計時條 | 否 |
| `triggered` | `arming` 持續 ≥ `duration_s` | 見下方動作清單；`last_trigger_ms=now`；`bypass_block_until=now+reentry_block_s`；寫事件 | 否 |
| `cooling` | `triggered` 後 | 維持安全頻率（`safe_freq_pct`）、限制充電電流、若曾旁路則已退出 | 否（封鎖期內） |
| `released` | 溫度 ≤ `閾值−release_delta_c` 持續 `release_hold_s` | 解除降頻，回到曲線/場景控制 | 封鎖期過後可 |

- 觸發動作（依序，全部都要快照）：
  1. 若 `bypass.active` → 還原旁路（restart 服務、zone mode/policy、umount）→ `mode = custom`（有曲線）或 `stock`。
  2. 各叢集 `scaling_max_freq = 校正(cpuinfo_max_freq × safe_freq_pct / 100)`（維持 `min ≤ max`）。
  3. GPU 上限 = 最高頻 × `safe_freq_pct`；充電電流上限 = 1500mA（若節點可寫）。
  4. 寫事件 + 紅色橫幅資料。
- 升級（escalation）：`triggered` 後 `escalate_window_s` 內再升 `escalate_delta_c` → 關閉所有 `cpu_prime`（保留 cpu0 與每叢集 1 顆）、GPU 降到最低頻點；`escalated=true`，只能等 `released` 或重啟解除。
- `[MUST]` 熔斷不可由 profile、CLI、UI 關閉；`failsafe set` 只能改 tier 與安全範圍內閾值。

### 9.3 場景狀態機（前台）

| 狀態 | 事件 | 下一個 |
|---|---|---|
| `idle` | 取得前台包名 P（不在 ignore 清單） | `pending(P)`，`candidate_since=now` |
| `pending(P)` | 同 P 且 `now − candidate_since ≥ debounce_ms` | `applied(P)` |
| `pending(P)` | 包名變 Q | `pending(Q)` |
| `applied(P)` | 包名變 Q | `pending(Q)`（離開 P 的還原動作立即執行：affinity、叢集、GPU） |
| `applied(P)` | P 進 ignore 清單/無前台 | 保持 `applied(P)`（不切回 `*`，避免通知列造成閃切） |
| `applied(P)` | 螢幕滅 | 停止偵測，保持 |
| 任意 | 熔斷 | 場景規則暫停生效（resolver 中 `Failsafe` 優先） |

- 離開應用的還原：**立即**（不等防抖），還原 affinity、叢集設定、GPU（回到全域規則）。
- 全域規則（`pkg:"*"`）永遠有效；應用規則只覆蓋其明確設定（`null` 表示「沿用全域」）。

### 9.4 優先序表（resolver 的權威定義）

| 等級 | 來源 | 何時生效 | 覆蓋對象 | 備註 |
|---|---|---|---|---|
| 0（最高） | 安全模式 | Boot Guard | 全部 | 只讀，不寫任何節點 |
| 1 | 熔斷（failsafe） | `triggered`/`cooling` | 叢集上限、GPU 上限、充電電流、核心 online | 只會**更保守**，不會放寬 |
| 2 | 冷卻鎖定 | `cooling` 期間 | 同上 | 與 1 同源，實作上同一段 |
| 3 | 應用專屬規則 | 前景 = 該應用且已 `applied` | 叢集、GPU、affinity、是否暫停滅屏巡檢 | 只覆蓋非 null 欄位 |
| 4 | 全域自訂（`scene.global` + `curves`） | 恆常 | 叢集、GPU、充電電流 | 曲線以溫度決定階段 |
| 5 | 原廠（stock） | 其餘 | — | 不寫入；僅在需要還原時使用 |

- `[MUST]` resolver 對每個節點只輸出一筆 `Desired{value, source}`；衝突時取**數值較保守者**（頻率取較低、充電電流取較低、核心 online 取較多）。
- `[MUST]` 同一節點同時被「應用規則」與「曲線」指定時：應用規則的明確值優先，但若曲線階段要求的頻率更低，取低者。

### 9.5 交易狀態機（所有寫入共用）

```
prepare ──> apply ──> verify ──> commit
   │           │         │
   └─失敗─────┴─失敗────┴─失敗──> rollback ──> report
```
- `prepare`：`snapshot.prepare_node()` + `fsync`；任何節點快照失敗 → 整個交易不執行（`E_SNAPSHOT_WRITE`）。
- `apply`：依 §10.4 的寫入順序逐節點寫入。
- `verify`：讀回比對；不一致 → 重試一次 → 仍不一致 → rollback。
- `commit`：`snapshot.commit_node()` 標記 `pending:false`、寫 `runtime.last_apply`。
- `rollback`：逆序還原本次交易涉及的節點（只還原「本次動過」的，不動更早的鎖定）。

---

## 10. sysfs / procfs 節點對照表

### 10.1 讀寫規則總則

- 所有節點在**第一次使用前**都必須 probe；probe 不到的節點 → 功能降級，**不得**硬寫。
- 任何寫入都走 `util/sysfs.rs` 的 `write_node()`，順序固定：`prepare 快照 → (layer2?) chmod 0644 → write → 讀回 verify（1 次重試）→ (layer2 && locked?) chmod 0444`。
- `write_node` 只接受 `/sys/` 開頭的路徑；`/proc/gpufreq*`（MTK GPU）必須在 `WriteOptions { allow_proc_write: true }` 時才允許。值不得含換行/NUL、長度 ≤ 64。
- 還原路徑使用同檔案的 `restore_node()`（不再建立新快照，因為原值已在 `original_snapshot.json`），確保 chmod/驗證邏輯仍只有一份。
- 寫入內容一律 `format!("{}\n", value)`（sysfs 慣例）；讀取一律 `trim()` 後解析。
- 「可信度」是本契約對節點**存在性**的標記，不是對數值的承諾。

### 10.2 CPU

| # | 平台 | 節點 | 用途 | 單位 | 讀/寫 | 可信度 | 備註 |
|---|---|---|---|---|---|---|---|
| C1 | 通用 | `/sys/devices/system/cpu/cpufreq/policyN/related_cpus` | 叢集分群 | cpu 清單 | r | 確定 | `"0 1 2 3"`；**唯一**分群依據 |
| C2 | 通用 | `.../policyN/scaling_min_freq` | 下限 | kHz | rw | 確定 | 需校正到合法頻點 |
| C3 | 通用 | `.../policyN/scaling_max_freq` | 上限 | kHz | rw | 確定 | 同上 |
| C4 | 通用 | `.../policyN/scaling_cur_freq` | 目前頻率 | kHz | r | 確定 | 唯讀；禁止作為 anti-override 對象 |
| C5 | 通用 | `.../policyN/scaling_governor` | 調速器 | 字串 | rw | 確定 | 只接受 `available_governors` 內的值 |
| C6 | 通用 | `.../policyN/scaling_available_frequencies` | 合法頻點 | kHz 空白分隔 | r | 確定 | 空內容時退回 `cpuinfo_min/max` 範圍 |
| C7 | 通用 | `.../policyN/scaling_available_governors` | 合法調速器 | 空白分隔 | r | 確定 | |
| C8 | 通用 | `.../policyN/cpuinfo_min_freq` / `cpuinfo_max_freq` | 硬體範圍 | kHz | r | 確定 | 用於安全頻率計算 |
| C9 | 通用 | `/sys/devices/system/cpu/cpuN/online` | 核心上下線 | 0/1 | rw | 確定 | cpu0 通常不存在此節點（恆在線） |
| C10 | 通用 | `/sys/devices/system/cpu/cpuN/cpufreq` | 指向 policy 的 symlink | — | r | 確定 | 核心離線時消失 |
| C11 | 通用 | `/sys/devices/system/cpu/{possible,present,online,offline}` | 拓撲 | cpu 清單 | r | 確定 | `offline` 可能不存在 |
| C12 | 通用 | `/sys/devices/system/cpu/cpuN/cpuidle/state*/{name,usage,time}` | 閒置統計 | — | r | 常見 | 僅診斷，不參與控制 |
| C13 | 通用 | `/sys/devices/system/cpu/cpuN/cpu_capacity` | 算力權重 | int | r | 常見 | 僅顯示 |
| C14 | QC | `/sys/devices/system/cpu/cpuN/core_ctl/{min_cpus,max_cpus,is_enabled}` | 高通核心控制 | int | rw | 待驗證 | 若存在且會拉回核心，需納入 anti-override 或提示 |
| C15 | MTK | `/proc/ppm/{policy,power_mode}` | 聯發科電源策略 | — | rw | 待驗證 | 寫入格式不明，**預設只讀** |
| C16 | MTK | `/proc/cpufreq/{cpufreq_limited_*}` | 聯發科限頻 | — | r | 待驗證 | 不作為控制入口 |

### 10.3 GPU

| # | 平台 | 節點 | 用途 | 單位 | 讀/寫 | 可信度 | 備註 |
|---|---|---|---|---|---|---|---|
| G1 | QC | `/sys/class/kgsl/kgsl-3d0/gpuclk` | 目前頻率 | **Hz** | r | 常見 | 常見值如 `680000000`；對外換算 kHz |
| G2 | QC | `/sys/class/kgsl/kgsl-3d0/devfreq/cur_freq` | 目前頻率 | **Hz** | r | 常見 | 與 G1 擇一 |
| G3 | QC | `.../devfreq/min_freq` / `max_freq` | 頻率範圍 | **Hz** | rw | 常見 | 主要控制入口 |
| G4 | QC | `.../devfreq/available_frequencies` | 合法頻點 | Hz | r | 常見 | |
| G5 | QC | `.../devfreq/governor` | 調速器 | 字串 | rw | 常見 | 例 `msm-adreno-tz` |
| G6 | QC | `/sys/class/kgsl/kgsl-3d0/gpu_busy_percentage` | 負載 | `"12 %"` | r | 待驗證 | 需剝除 `%` 與空白 |
| G7 | QC | `/sys/class/kgsl/kgsl-3d0/{min,max}_clock_mhz` | 頻率（舊介面） | MHz | rw | 待驗證 | 若存在可作為備援 |
| G8 | QC | `/sys/class/kgsl/kgsl-3d0/{min,max}_pwrlevel` | 功率等級 | int | rw | 待驗證 | 反向語意（0 最高），**預設不碰** |
| G9 | QC | `/sys/class/kgsl/kgsl-3d0/thermal_pwrlevel` | 溫控限制等級 | int | rw | 待驗證 | 預設不碰 |
| G10 | QC | `/sys/class/kgsl/kgsl-3d0/force_clk_on` / `force_bus_on` | 強制開 | 0/1 | rw | 待驗證 | **禁止使用**（耗電、發熱） |
| G11 | MTK | `/proc/gpufreqv2/fix_target_opp_index` | 固定 OPP | int index | w | 待驗證 | 需先讀 `opp_table` 對照，未確認前停用 |
| G12 | MTK | `/proc/gpufreqv2/{gpu_opp_table,limit_table}` | OPP 表 | 文字 | r | 待驗證 | 解析格式不穩定 |
| G13 | MTK | `/proc/gpufreq/gpufreq_opp_freq` / `gpufreq_opp_limit` | 限頻（舊） | — | w | 待驗證 | |
| G14 | MTK | `/sys/kernel/ged/hal/{gpu_utilization,gpu_freq}` | 負載/頻率 | %/kHz | r | 待驗證 | |
| G15 | 通用 | `/sys/class/devfreq/*.gpu/{min_freq,max_freq,cur_freq,available_frequencies,governor}` | 通用 devfreq | Hz | rw | 常見 | Mali/部分 QCOM；`*.gpu` 以目錄名 `*.gpu*` 比對 |

- `[MUST]` 單位以「量級判定」處理（Hz / kHz 混用）：`raw > 10_000_000` → Hz；`raw > 10_000` → kHz；其餘視為 kHz 但標 `unit_uncertain`。
- `[MUST]` GPU 功能整組不可用時（無後端），UI 隱藏整個 GPU 區塊並顯示 `probe.gpu.reason`。

### 10.4 溫度

| # | 平台 | 節點 | 用途 | 單位 | 讀/寫 | 可信度 | 備註 |
|---|---|---|---|---|---|---|---|
| T1 | 通用 | `/sys/class/thermal/thermal_zoneN/type` | 名稱 | 字串 | r | 確定 | 分類依據 |
| T2 | 通用 | `.../thermal_zoneN/temp` | 溫度 | **毫攝氏度** | r | 確定 | 少數機型為 0.1°C → 見 §10.6 |
| T3 | 通用 | `.../thermal_zoneN/mode` | 溫控模式 | `enabled/disabled` | rw | 常見 | 寫 `disabled` 前必須快照 |
| T4 | 通用 | `.../thermal_zoneN/policy` | 溫控策略 | `step_wise/power_allocator/user_space/...` | rw | 常見 | 若 `mode` 不可寫則試此 |
| T5 | 通用 | `.../thermal_zoneN/available_policies` | 可用策略 | 空白分隔 | r | 待驗證 | 部分內核無此節點 |
| T6 | 通用 | `.../thermal_zoneN/trip_point_N_temp` | 觸發點 | 毫攝氏度 | r（少數 rw） | 常見 | 僅顯示，**不寫** |
| T7 | QC | `.../thermal_zoneN/k_po` / `k_pu` / `k_i` | PID 參數 | int | rw | 待驗證 | 預設不碰 |
| T8 | 小米 | `/sys/class/thermal/thermal_message/sconfig` | 溫控場景 | int | rw | 待驗證 | 值語意依機型；預設引導使用者自訂 |
| T9 | 小米 | `/sys/class/thermal/thermal_message/{mode,level,...}` | 其他場景欄位 | — | rw | 待驗證 | 只讀顯示 |
| T10 | 通用 | `/sys/class/thermal/cooling_deviceN/{type,cur_state,max_state}` | 散熱裝置 | int | r / rw | 常見 | 寫 `cur_state` 風險高，**預設不碰** |
| T11 | 通用 | `/sys/devices/virtual/thermal/thermal_zoneN/*` | 同 T1~T6 | — | — | 確定 | `/sys/class/thermal` 的實際目標 |

### 10.5 電池、螢幕、程序、服務

| # | 平台 | 節點 | 用途 | 單位 | 讀/寫 | 可信度 | 備註 |
|---|---|---|---|---|---|---|---|
| B1 | 通用 | `/sys/class/power_supply/battery/temp` | 電池溫度 | **0.1°C** | r | 確定 | 352 → 35.2°C |
| B2 | 通用 | `.../battery/current_now` | 電流 | **µA**（少數 mA） | r | 常見 | 量級判定：`abs(raw) > 100_000` → µA |
| B3 | 通用 | `.../battery/voltage_now` | 電壓 | **µV** | r | 常見 | 4312000 → 4312mV |
| B4 | 通用 | `.../battery/status` | 狀態 | 字串 | r | 確定 | `Charging/Discharging/Full/Not charging` |
| B5 | 通用 | `.../battery/capacity` | 電量 | % | r | 確定 | |
| B6 | 通用 | `.../battery/constant_charge_current_max` | 充電電流上限 | **µA** | rw | 待驗證 | 若無此節點，電池曲線只降頻不降電流 |
| B7 | 通用 | `.../battery/charge_control_limit` | 充電上限 | %/mA | rw | 待驗證 | 預設不碰 |
| B8 | 通用 | `.../battery/cycle_count` / `charge_full` | 健康度 | int | r | 待驗證 | 僅顯示 |
| B9 | 通用 | `/sys/class/backlight/*/brightness` | 亮屏判定 | 0~max | r | 常見 | 0 = 滅屏 |
| B10 | 通用 | `/sys/class/leds/lcd-backlight/brightness` | 亮屏判定 | int | r | 常見 | 小米常見 |
| B11 | 通用 | `/sys/class/graphics/fb0/blank` | 顯示狀態 | 0/1/4 | r | 待驗證 | 1/4 = 滅屏 |
| P1 | 通用 | `/proc/stat` | CPU 負載 | 累計 jiffies | r | 確定 | 差分計算；禁止 spawn `top` |
| P2 | 通用 | `/proc/<pid>/cmdline` | 包名 | NUL 分隔 | r | 確定 | 取第一段、去 `:process` |
| P3 | 通用 | `/proc/<pid>/task/<tid>/comm` | 執行緒名 | 字串 | r | 確定 | affinity 分組依據 |
| P4 | 通用 | `/proc/<pid>/status`（`oom_score_adj`） | 前台交叉驗證 | int | r | 確定 | 0 = 前台候選 |
| P5 | 通用 | `/proc/<pid>/task/<tid>/status`（`Cpus_allowed_list`） | 原 affinity | 清單 | r | 確定 | 還原依據 |
| P6 | 通用 | `/dev/cpuset/top-app/cgroup.procs` | 前台 pid | pid 清單 | r | 常見 | 首選方案 |
| P7 | 通用 | `/dev/cpuset/foreground/cgroup.procs` | 次選 | pid 清單 | r | 常見 | top-app 不存在時 |
| P8 | 通用 | `/sys/fs/cgroup/top-app/cgroup.procs` | cgroup v2 | pid 清單 | r | 待驗證 | 需 probe `cgroup.controllers` |
| S1 | 通用 | `getprop init.svc.<name>` | 服務狀態 | `running/stopped` | r | 確定 | 開機讀一次並快取，僅旁路時重讀 |
| S2 | 通用 | `setprop ctl.stop <name>` / `ctl.start` | 服務控制 | — | w | 確定 | 透過 `getprop`/`setprop` 機制，服務名稱待驗證 |
| S3 | 通用 | `/vendor/etc/init/*.rc` | 服務清單掃描 | 文字 | r | 常見 | 只在開機掃一次 |

### 10.6 單位判定（溫度/電流/電壓/頻率）

```text
fn detect_temp_unit(raw: i64, kind: ZoneKind, override: Option<Unit>) -> (f64, Unit, bool /*uncertain*/) {
    if let Some(u) = override { return (convert(raw, u), u, false); }
    // 合理值域：電池允許負溫；其他感測器要求 >= 5°C（避免把 0.4°C 這種荒謬值當真）
    let band = if kind == ZoneKind::Battery { -20.0..=125.0 } else { 5.0..=125.0 };
    let cand = [(raw as f64 / 1000.0, Milli), (raw as f64 / 10.0, Deci), (raw as f64, Celsius)]
        .filter(|(v, _)| band.contains(v));
    // 1) 唯一候選 → 直接採用
    // 2) 多候選 → 依型別先驗：Battery → Deci；其他 → Milli；先驗不在候選中則依序退回 Deci、Celsius
    // 3) 仍無候選 → (0.0, Unknown, true)，valid=false，日誌只警告一次
}
```
- 例（本專案的判定結果）：
  - `41200`：milli 41.2 唯一合格 → **41.2°C（milli）**
  - `412`：milli 0.412 不合格、deci 41.2 合格、celsius 412 超界 → **41.2°C（deci）**
  - `41`：只有 celsius 41 合格 → **41.0°C（celsius）**
  - `4120`：三個候選都不在 `[5,125]` → **Unknown / valid=false**（原樣顯示 raw；使用者可用 `zone_map` 覆寫）
  - 電池 `352`：deci 先驗 → **35.2°C**；電池 `-50`：deci → **-5.0°C**
- 電源類（`power_supply`）另有固定慣例：`temp` = 0.1°C、`current_now` = µA、`voltage_now` = µV；仍以量級判定為後備。
- 電流：`abs(raw) > 100_000` → µA（÷1000 → mA）；`abs(raw) > 100` → mA；其餘標 `unit_uncertain`。
- 電壓：`raw > 100_000` → µV；`raw > 1000` → mV。
- 頻率：`raw > 10_000_000` → Hz；`raw > 10_000` → kHz；其餘視為 kHz 但標 `unit_uncertain`。

### 10.7 頻率寫入順序與校正（`control/tuner.rs`）

```text
fn set_range(want_min, want_max):
  1. 校正（available = scaling_available_frequencies，空則以 [cpuinfo_min, cpuinfo_max] 建虛擬清單）：
     max_new = largest_legal(available, want_max)   // 向下取：不大於請求值，避免放寬上限
     min_new = nearest_legal(available, want_min)   // 最接近者；同距取較低（較保守）
  2. 保證 min_new <= max_new；若不成立 → min_new = max_new（鎖在較低值）並記 warning
     若 want_min > want_max（使用者輸入本身矛盾）→ E_VALUE_OUT_OF_RANGE
  3. 依序：
     a. 若「要提高 min 且 min_new > 目前 max」→ 先寫 max_new
     b. 否則先寫 min_new
     c. 再寫另一個
  4. 每次 write 後 read-back；不一致 → 重試 1 次（間隔 20ms）；仍不一致 → 回報（不無限重試）
  5. governor（若有變更）最後寫，再讀回驗證
```
- `[MUST]` 「降低上限」時先降 min 再降 max；「提高下限」時先升 max 再升 min（與規格 4.3.1 一致）。
- `[MUST]` 所有值必須存在於 `scaling_available_frequencies`；清單為空 → 只在 `[cpuinfo_min, cpuinfo_max]` 範圍內取整到 100 kHz。
- 範例：`available=[...,2500000,2600000,2700000,...]`，要求 max `2600000` → 命中；要求 max `2550000` → 取 `2500000`（向下）；要求 min `2550000` → 取 `2500000`（同距取較低）。

### 10.8 Anti-Override 三層（實作契約）

| 層 | 對象 | 機制 | 預設 | 失敗處理 |
|---|---|---|---|---|
| L1 守護巡檢 | `runtime.locked_nodes`（≤ 30） | timerfd 週期 `pread` 比對 `desired`，不符即回寫並 `hits++` | 開 | 單節點連續失敗 3 次 → 移出鎖定並 `degraded` |
| L2 權限標記 | 寫入過的節點 | 寫入後 chmod 0444（root 可繞過，僅輔助） | 關 | chmod 失敗 → warning，不影響控制 |
| L3 影子 bind mount | 使用者逐節點勾選 | tmpfs 影子檔 + `mount --bind`，需全域 mount ns | 關 | ns 不符 → `E_NS_NOT_GLOBAL`；umount 失敗 → 記入 `snapshot.mounts` 並於 reset-all 重試 |

- 拉鋸判定：同一節點 10 秒內回寫 > `max_hits_per_10s` → 進入 `backoff_s`；期間**停止**對該節點回寫（只記錄），UI 顯示「系統正在持續覆寫此節點」。
- `[MUST]` 不得對 `scaling_cur_freq`、`thermal_zone*/temp`、`battery/*` 套用 L1/L3（這些是唯讀或高頻變動值）。
- `[MUST]` L3 的 `mount` 必須帶 `MS_BIND`，且 umount 使用 `MNT_DETACH` 失敗時退化為一般 `umount`，最後仍失敗才回報（不得留下無法卸載的掛載點而不告知）。

### 10.9 系統關鍵進程黑名單（affinity 永不修改）

| 類別 | 比對（`comm` 或 cmdline 前綴） |
|---|---|
| init / 核心 | `init`, `kthreadd`, `kworker*`, `rcu*`, `migration/*`, `watchdog/*` |
| Android 核心 | `system_server`, `surfaceflinger`, `zygote*`, `audioserver`, `cameraserver`, `mediaserver`, `installd`, `netd`, `vold`, `storaged`, `logd`, `servicemanager`, `hwservicemanager` |
| HAL / vendor | `*@1.*-service`, `*@2.*-service`, `vendor.*`, `android.hardware.*`, `thermal-engine`, `mi_thermald`, `mpdecision`, `perfd` |
| 綁定執行緒 | `binder:*`, `HwBinder:*`, `RenderThread`（僅當 `system_server`/`surfaceflinger` 內） |

- `[MUST]` 以上以「進程 cmdline 的套件/執行檔名 + 執行緒 comm」雙重比對；命中即跳過並在 UI 以灰色鎖定顯示。
- `[MUST]` 只允許對「使用者指定的應用」與「桌面（`com.miui.home`，需明確開啟）」做 affinity；`system_server`/`surfaceflinger` 一律禁止。

---

## 11. 錯誤碼表（前後端共用）

> `message` 為後端繁中預設；前端依 `code` 顯示三語訊息（i18n key 見 §12.7）。`detail` 為物件或 null。

| 代碼 | CLI 退出碼 | 觸發條件 | 前端處理建議 | i18n key |
|---|---|---|---|---|
| `E_BAD_ARG` | 2 | 參數缺失、格式不符、未知選項 | 高亮輸入框 | `err.bad_arg` |
| `E_VALUE_OUT_OF_RANGE` | 2 | 數值超出合法範圍 | 顯示範圍提示 | `err.range` |
| `E_FREQ_INVALID` | 2 | 頻率不在合法頻點 | 重新載入頻點清單 | `err.freq` |
| `E_GOVERNOR_INVALID` | 2 | 調速器不支援 | 重新載入清單 | `err.governor` |
| `E_DAEMON_DOWN` | 3 | daemon 未運行且指令需寫入 | 顯示「守護進程未運行」與重試 | `err.daemon_down` |
| `E_ALREADY_RUNNING` | 3 | 重複啟動 daemon | 不顯示給一般使用者 | `err.already_running` |
| `E_PLATFORM_UNSUPPORTED` | 4 | 非 arm64/API<33/未知 SoC | 顯示不支援原因 | `err.platform` |
| `E_NODE_NOT_FOUND` | 4 | 目標節點不存在 | 該功能顯示「此機型不支援」 | `err.not_found` |
| `E_NODE_UNREADABLE` | 4 | 節點存在但無法讀取 | 顯示權限/ROM 限制 | `err.unreadable` |
| `E_NODE_UNWRITABLE` | 5 | 節點不可寫或寫入被拒 | 顯示節點路徑與 errno | `err.unwritable` |
| `E_SNAPSHOT_REQUIRED` | 5 | 嘗試寫入但無快照 | 內部錯誤，提示回報 | `err.snapshot_required` |
| `E_SNAPSHOT_WRITE` | 5 | 快照落盤失敗（空間/IO） | 提示清理空間 | `err.snapshot_write` |
| `E_ROLLBACK_FAILED` | 5 | 回滾失敗 | 紅色警示 + 建議 reset-all | `err.rollback` |
| `E_BUSY` | 1 | 交易或長任務進行中 | 300~800ms 後重試（最多 3 次） | `err.busy` |
| `E_TIMEOUT` | 1 | CLI 等待逾時 | 顯示「操作逾時，請確認狀態」 | `err.timeout` |
| `E_IPC_PROTOCOL` | 1 | 未知 cmd / schema 不符 / 非 JSON | 提示版本不符 | `err.protocol` |
| `E_IPC_UNAUTHORIZED` | 1 | 非 root 或 peer uid 不符 | 顯示需 root | `err.unauthorized` |
| `E_DEST_INVALID` | 2 | 非絕對路徑/含 `..`/非法檔名 | 高亮路徑輸入框 | `err.dest_invalid` |
| `E_DEST_FORBIDDEN` | 5 | 黑名單目錄（`/proc`、`/sys`、模組目錄…） | 顯示禁寫原因 | `err.dest_forbidden` |
| `E_DEST_NOT_WRITABLE` | 5 | 目錄不可寫/不存在且未 `--mkdir` | 建議換目錄或建立 | `err.dest_writable` |
| `E_DEST_EXISTS` | 5 | 同名檔案存在且未 `--overwrite` | 提示覆蓋或改名 | `err.dest_exists` |
| `E_NO_SPACE` | 5 | 剩餘空間不足 | 顯示可用空間 | `err.no_space` |
| `E_IO` | 5 | 其他 IO 錯誤 | 顯示 errno | `err.io` |
| `E_HASH_MISMATCH` | 1 | 下載檔案 sha256 不符 | 刪檔並提示重試 | `err.hash` |
| `E_URL_FORBIDDEN` | 2 | 非白名單網址 | 提示只允許官方 Release | `err.url` |
| `E_INSTALL_UNSUPPORTED` | 1 | 找不到 `ksud`/`apd` | 引導手動安裝（顯示 zip 路徑） | `err.install_unsupported` |
| `E_DOWNLOAD_FAILED` | 1 | 網路/HTTP/逾時 | 提供「用瀏覽器下載」 | `err.download` |
| `E_VERSION_DOWNGRADE` | 2 | versionCode ≤ 目前且未允許 | 顯示版本比較 | `err.downgrade` |
| `E_CORE_PROTECTED` | 2 | 違反 cpu0/≥4 核/每叢集 1 核 | 顯示 `detail.rule` 對應說明 | `err.core_protected` |
| `E_SERVICE_PROTECTED` | 2 | 嘗試停止非溫控服務 | 內部保護 | `err.service_protected` |
| `E_SAFE_MODE` | 1 | 安全模式下嘗試寫入 | 顯示「安全模式中」與解除按鈕 | `err.safe_mode` |
| `E_COOLING_LOCK` | 5 | 冷卻鎖定期間嘗試進旁路 | 顯示剩餘秒數 | `err.cooling_lock` |
| `E_RISK_NOT_ACK` | 5 | 未帶 `--i-understand-the-risk` | 顯示風險確認流程 | `err.risk` |
| `E_NS_NOT_GLOBAL` | 4 | daemon 不在全域 mount ns | 停用 L3 並說明 | `err.ns` |
| `E_FOREGROUND_UNAVAILABLE` | 4 | 前台偵測全部失敗 | 場景功能顯示不可用 | `err.foreground` |
| `E_CONFIG_SCHEMA` | 5 | profile/zone_map 無法解析 | 提示匯入預設 | `err.config_schema` |
| `E_MIGRATION_FAILED` | 5 | 版本遷移失敗 | 顯示備份檔路徑 | `err.migration` |
| `E_NOT_SUPPORTED` | 4 | 功能在此平台不支援 | 隱藏或禁用該功能 | `err.not_supported` |
| `E_INTERNAL` | 1 | 其他內部錯誤（含 panic 降級） | 顯示「請回報」＋日誌提示 | `err.internal` |

---

## 12. 前端契約（Phase C 必須遵守）

### 12.1 檔案與載入順序

```html
<!-- index.html，全部本地檔案，defer 依序載入 -->
<link rel="stylesheet" href="style.css">
<link rel="stylesheet" href="css/nav.css">
<script defer src="js/i18n.zh-Hant.js"></script>
<script defer src="js/i18n.zh-Hans.js"></script>
<script defer src="js/i18n.en.js"></script>
<script defer src="js/core.js"></script>
<script defer src="js/nav.js"></script>     <!-- Phase C 第一批 -->
<script defer src="js/p1_thermal.js"></script>
<script defer src="js/p2_cpu.js"></script>
<script defer src="js/p3_modes.js"></script>
<script defer src="js/picker.js"></script>
<script defer src="js/p4_settings.js"></script>
```

- `[MUST]` 不使用 ES module（KsuWebUI 的 `file://`/`http://localhost` 環境載入行為不一致，且需零建置）；以全域命名空間 `window.HCT` 組織，每個檔案掛一個子物件。
- `[MUST]` 無任何外部請求（`<script src>`、`fetch` 到第三方、字型、圖片 CDN）；僅對 `https://api.github.com` 與 GitHub Release 資產發出請求（使用者觸發的更新檢查）。
- `[MUST]` 圖示一律 inline SVG（`<svg>` 直接寫在 HTML/JS 字串中，插入用 `template` + `textContent`，不得 innerHTML 拼接外部資料）。

### 12.2 KsuWebUI 橋接（`js/core.js` → `HCT.exec`）

```js
// 假設（[待驗證]）：window.ksu.exec(command, optionsJson, callbackName)
//   optionsJson: JSON 字串（可為 '{}'），callback: (errno, stdout, stderr) => void
HCT.exec = function (cmd, opts) {
  // opts: { timeoutMs?: number, raw?: boolean }
  // 1) 模擬模式：typeof window.ksu === 'undefined' → 回傳 MOCK.dispatch(cmd)
  // 2) 產生唯一 callback 名：'__hct_cb_' + (++seq) + '_' + Date.now().toString(36)
  //    掛到 window；8 秒（或 opts.timeoutMs）後強制 reject {code:'E_TIMEOUT'}
  // 3) 呼叫 window.ksu.exec(cmd, '{}', cbName)
  // 4) cb(errno, stdout, stderr)：
  //    - 先清掉 window[cbName] 與 timer（無論成功失敗）
  //    - errno !== 0 且 stdout 無 JSON → {ok:false, error:{code:'E_INTERNAL', message:stderr||'shell 執行失敗'}}
  //    - stdout 解析 JSON（try/catch）；失敗 → {ok:false, error:{code:'E_IPC_PROTOCOL'}}
  //    - 回傳解析後的 envelope（{ok,schema_version,ts_ms,data,error}）
  // 5) 指令字串組裝：只使用固定模板 + HCT.shq(arg)（單引號包裹、內部 ' → '\''）
  //    包名先過 /^[A-Za-z0-9_.]+$/，不過就直接 reject E_BAD_ARG（不送 shell）
};
```

| 用途 | 指令模板 |
|---|---|
| 狀態 | `hyper_tunerd status` |
| 能力 | `hyper_tunerd probe --json` |
| 切模式 | `hyper_tunerd set-temp-mode '<mode>'` + 需要時 `' --i-understand-the-risk'` |
| 鎖頻 | `hyper_tunerd lock-cpu <policy> <min> <max> '<gov>'` |
| 批次 | `hyper_tunerd apply-plan --file '<tmp>'`（若無檔案 API，改用 stdin：`printf '%s' '<json>'` 管線給 `hyper_tunerd apply-plan`） |
| 曲線 | `hyper_tunerd thermal-curve get '<t>'` / `set '<t>'` |
| 匯出 | `hyper_tunerd log export --dest '<path>' ...` |
| 目錄 | `hyper_tunerd fs-list --dir '<path>'` |

> `[MUST]` 前端**不得**自行拼出未在 §6.2 定義的指令；`apply-plan` 若無法寫暫存檔，一律走 stdin 管線（`printf` + pipe 是固定模板，JSON 內容以 `HCT.shq` 跳脫）。

### 12.3 前端狀態模型（單一 store）

```js
HCT.store = {
  profile: null,        // profile.json 物件（後端唯一真相）
  status: null,         // status.data
  probe: null,          // probe.data（開機載入一次，之後僅使用者手動刷新）
  page: 0,              // 0..3
  draft: null,          // 第 2 頁草稿（{cpu, gpu}），與 profile 分離
  busy: {},             // {key: true} 用於防連點
  session: { ackRiskMs: 0, coolingLockRemains: 0 }
};
```

- 資料流單向：`exec → store → render()`。任何 UI 事件只改 `draft` 或呼叫 `apply`。
- `[MUST]` 所有渲染函式只使用 `textContent`/`setAttribute`/`style.setProperty`；唯一允許 `innerHTML` 的地方是**程式內固定字串模板**（不含任何後端/使用者資料），且必須有註解標明。
- `[MUST]` 數值更新使用 `requestAnimationFrame` 合併（同一幀多次更新只渲染一次）。

### 12.4 頁面 × 資料 × 動作對照

| 頁 | 主要資料 | 讀取 | 寫入動作 |
|---|---|---|---|
| P1 溫度總覽 | `status.thermal.zones`、`status.cpu.clusters`、`status.gpu`、`status.battery`、`limits` | `status`（1s） | 無（唯讀頁） |
| P2 CPU 調試 | `probe.cpu/gpu`、`status.cpu`、`profile.cpu/gpu`、`status.scene` | `status`（3s）+ 進頁時 `probe` 快取 | `apply-plan`（批次）、`set-core-online`、`app-rule` |
| P3 溫控調整 | `profile.thermal/curves/failsafe`、`status.thermal.failsafe`、`limits` | `status`（3s）+ `thermal-curve get`（進頁一次） | `set-temp-mode`、`thermal-curve set`、`failsafe set` |
| P4 設定 | `profile.ui/export/update`、`about.json`、`version` | 進頁一次 + 使用者操作 | `apply-plan`（ui/export 欄位）、`profile apply`、`log export`、`update *`、`reset-all`、`safe-mode clear` |

- `[MUST]` 只有目前頁與左右相鄰頁輪詢；非相鄰頁停止（`document.visibilityState === 'hidden'` 時全部停止）。
- 輪詢間隔：P1 = `profile.ui.poll_interval_ms`（預設 1000）；其他頁 = `max(poll_interval_ms, 3000)`。
- 失敗退避：連續 3 次 `status` 失敗 → 間隔 ×2（上限 15s），顯示離線橫幅；成功一次即恢復。

### 12.5 液態膠囊導航（`js/nav.js` + `css/nav.css`）— 驗收級規格

DOM：
```html
<nav class="glass-nav" role="tablist" aria-label="頁面導航">
  <div class="nav-inner">
    <div class="lens" aria-hidden="true"></div>
    <div class="labels">        <!-- 底層：一般色，4 格 -->
      <button class="tab" role="tab" aria-selected="true"  data-page="0">…</button>
      <button class="tab" role="tab" aria-selected="false" data-page="1">…</button>
      <button class="tab" role="tab" aria-selected="false" data-page="2">…</button>
      <button class="tab" role="tab" aria-selected="false" data-page="3">…</button>
    </div>
    <div class="labels labels-active" aria-hidden="true">…同結構，高亮色…</div>
  </div>
</nav>
```

| 參數 | 值 | 備註 |
|---|---|---|
| 容器寬 | `min(92vw, 420px)`；高 64px；圓角 999px；內距 6px | 固定底部 `max(12px, env(safe-area-inset-bottom))` |
| 格寬 | `(clientWidth - 2*padding) / 4` | 以 `--cell-w` 暴露 |
| 彈簧 | `k=220, c=24`（臨界阻尼 ≈ 29.7） | 略欠阻尼 → 到位回彈 |
| 拉伸 | `s = min(abs(vel) * 0.1, 0.35)`；`scale(1+s, 1-s*0.6)` | 上限 +35% |
| 點擊判定 | 位移 < 6px 且時長 < 400ms | 否則視為拖動 |
| 慣性投射 | `target = round(pos + vel * 0.15)`，clamp 0..3 | |
| 震動 | 跨頁時 `navigator.vibrate?.(8)` | 不支援則略過 |
| 顏色切換 | `clip-path: inset(0 calc(100% - var(--lens-x) - var(--lens-w)) 0 var(--lens-x) round 999px)` | 疊層高亮 |
| driver | `pager \| drag \| spring` | pager scroll 監聽在 `driver !== 'pager'` 時 return |
| 特效降級 | `prefers-reduced-motion` 或關特效 → 無拉伸/無回彈（直接定位），仍可拖/可點 | |
| 無障礙 | `role=tablist/tab`、`aria-selected`、左右鍵、Enter/Space | 觸控目標 ≥ 44px |

- `[MUST]` 拖動期間 `pager` 的 `scroll-snap-type` 設 `none`，放開彈簧結束後還原 `x mandatory`；`pointercancel` 必須走同一套 release 邏輯。
- `[MUST]` `touch-action: none`（膠囊）、`setPointerCapture`、`pointercancel` 處理。
- `[MUST]` `onPageChanged(idx)`：更新 `aria-selected`、`last_page`（寫 localStorage 與 profile，失敗只記 console）、震動、輪詢調度、`history.replaceState`（不新增紀錄）。
- `[MUST]` 頁面滾動容器 `.pager { display:flex; overflow-x:auto; scroll-snap-type:x mandatory; overscroll-behavior-x:contain }`，每頁 `flex:0 0 100%; scroll-snap-align:start; overflow-y:auto; padding-bottom: 96px`（避免被膠囊遮住）。
- `[MUST]` 滑桿/曲線拖曳在 `pointerdown` 時把 pager 設 `overflow-x:hidden`，`pointerup/pointercancel` 還原；元素本身 `touch-action: pan-y`（或 `none`）。
- 導航位置（頂部/底部）切換：以 CSS class 切換並用彈簧動畫移動容器（`transform: translateY`）；`env(safe-area-inset-top/bottom)` 兩側都要處理。

### 12.6 第 2 頁互動契約（草稿 / 預覽 / 套用）

1. 進頁：`probe`（快取）→ 依 clusters 動態生成卡片；`draft = deepClone({cpu: profile.cpu, gpu: profile.gpu})`。
2. 使用者改下拉 → 只改 `draft`，卡片顯示「未套用」標記與底部固定「預覽 / 套用」列。
3. 「預覽」→ `apply-plan --dry-run`（patch = draft）→ 顯示 `plan.ops` 表格（path / old / new / 合法性）。
4. 「套用」→ `apply-plan`（非 dry-run）→ 成功後 `profile` 重新載入、清除草稿、Toast；失敗顯示 `error.message` 與 `detail.rolled_back`，**保留草稿**讓使用者修正。
5. 逐核開關 → 立即 `set-core-online`（單核即時性要求高），失敗則回彈 UI 並顯示原因；保護規則在**前端先擋**（禁用開關 + tooltip），後端再驗一次。
6. 「恢復預設」→ `apply-plan` 將該叢集三欄設 `null`。
7. GPU 區塊：`probe.gpu.available === false` → 整塊隱藏並顯示 `probe.gpu.reason`（i18n 對照「此機型不支援 GPU 控制」）。

### 12.7 i18n 契約

- 字典物件：`window.HCT.i18n["zh-Hant"] = { "key": "文字", ... }`，三份字典**鍵集合必須完全相同**（Phase C 以 CI 無從檢查，改以執行期 console.warn 列出缺鍵）。
- 套用方式：`data-i18n="key"`（textContent）、`data-i18n-attr="placeholder:key|aria-label:key"`；語言切換時走訪 `[data-i18n]` 重設。
- 鍵命名：`區塊.元件.語意`，全小寫 snake_case。必要鍵組（Phase C 必須全部存在）：

| 前綴 | 數量級 | 內容 |
|---|---|---|
| `nav.*` | 6 | `nav.thermal` / `nav.cpu` / `nav.modes` / `nav.settings` / `nav.aria` / `nav.swipe_hint` |
| `p1.*` | ~30 | 卡片標題、距熔斷、展開叢集、趨勢線、不支援、單位 |
| `p2.*` | ~45 | 叢集/核心/GPU/鎖頻/預覽/套用/未套用/保護原因/場景綁核/規則編輯 |
| `p3.*` | ~55 | 三模式、風險確認、倒數、曲線編輯、遲滯、保護卡、冷卻倒數、sconfig |
| `p4.*` | ~40 | 作者、語言、特效、導航位置、輪詢、日誌、匯出、更新、reset、schema |
| `err.*` | 38 | 對應 §11 每個 code |
| `common.*` | ~15 | 確認/取消/關閉/載入中/重試/成功/失敗/複製/已複製/未設定 |
| `a11y.*` | ~10 | 焦點、開關狀態、進度 |

- `[MUST]` 簡中與英文不得只放 key 或英文混充；`about.json` 空欄位顯示「未設定 / Not set / 未设置」。
- `[MUST]` 首次語言：`navigator.language` 依序判斷 `zh-TW/zh-HK/zh-Hant` → `zh-Hant`；`zh-CN/zh-SG/zh-Hans` → `zh-Hans`；其餘 → `en`。之後以 profile 為準（localStorage 為 fallback）。

### 12.8 三頁高風險流程的 UI 契約

| 流程 | 步驟 | 後端對應 |
|---|---|---|
| 進入旁路 | ① 風險說明（含「保護機制仍會介入」）② 勾選「我了解風險」③ 5 秒倒數後按鈕才可按 ④ 呼叫 `set-temp-mode bypass --i-understand-the-risk` | 需 `--i-understand-the-risk`；冷卻鎖定中回 `E_COOLING_LOCK` 並顯示倒數 |
| 熔斷警示 | 紅色橫幅：原因、觸發溫度、時間、已執行動作、冷卻剩餘秒數；期間旁路按鈕禁用 | `status.thermal.failsafe` |
| 緊急還原 | 二次確認對話框（輸入「RESET」才可按）→ `reset-all` → 顯示 `restored/failures` | `reset-all` |
| 更新安裝 | 版本比較 → 更新內容（純文字）→ 「下載並安裝」（無 sha256 時禁用）→ 進度 → 「重新啟動」二次確認 | `update *` |
| 匯出日誌 | 面板 → 目錄選擇器（`fs-list`/`fs-mkdir`）→ 選項 → 匯出 → 顯示路徑/大小/行數 + 複製 | `log export` |

- `[MUST]` 任何寫入按鈕在請求期間 `disabled` 並顯示 spinner；同一 `busy` key 不可重入。
- `[MUST]` 對話框焦點鎖定（focus trap）、`Esc` 關閉（除倒數中）、`aria-modal="true"`。

### 12.9 模擬模式（無 KsuWebUI 時）

- 觸發：`typeof window.ksu === 'undefined'`，或 URL 帶 `?mock=1`。
- 提供 `MOCK.dispatch(cmd)`：以固定假資料回傳 `status` / `probe` / `version` / `apply-plan`（延遲 120~400ms 模擬）；寫入類一律成功並更新記憶體 profile，`set-temp-mode bypass` 需 `--i-understand-the-risk` 才成功（用來驗證 UI 流程）。
- `[MUST]` 畫面右上顯示「模擬模式」徽章，避免誤以為已生效。

### 12.10 前端效能與無障礙

- 同一畫面 `backdrop-filter` 圖層 ≤ 3（大卡用玻璃，其餘用半透明純色 + 邊框）。
- rAF 迴圈只在導航拖動/彈簧、曲線拖曳時運行；停止後必須 `cancelAnimationFrame`。
- 背景極光動畫只改 `transform/opacity`，`will-change` 僅用於鏡片。
- 掉幀偵測：連續 30 幀中 rAF 間隔 > 24ms 的比例 > 30% → 提示「建議關閉液態玻璃特效」（只提示一次/會話）。
- 觸控目標 ≥ 44×44px；對比度 ≥ 4.5:1（文字）；`prefers-reduced-motion` 全面遵守。

---

## 13. 日誌、匯出、更新與檔案操作契約

### 13.1 日誌格式

```
<ts_ms> <LEVEL> <tag> <message> [key=value ...]
例：
1765520000123 INFO  daemon  start pid=8123 version=2.0.0 dry_run=false
1765520000456 DEBUG sysfs   write path=/sys/.../policy4/scaling_max_freq old=3000000 new=2600000 ok=true
1765520000789 WARN  thermal zone thermal_zone12 invalid raw=0 type=quiet_therm
```
- `LEVEL ∈ {ERROR,WARN,INFO,DEBUG}`；`tag ∈ {daemon,ipc,sysfs,thermal,cpu,gpu,battery,scene,failsafe,bypass,anti,export,update,snapshot,probe}`。
- 環形：單檔 `max_bytes`，超過即 `tunerd.log.3` 刪除、`.2→.3`、`.1→.2`、主檔→`.1`，開新檔。
- 事件環形（`logs/events.json`）：`{events:[{ts_ms, kind:"failsafe_trigger|failsafe_release|mode_change|bypass_enter|bypass_exit|safe_mode|update"}], max:256}`。
- `[MUST]` 日誌只記包名（及必要時的前 12 字元 cmdline），不記 `/proc/<pid>/cmdline` 全文；`export --redact-pkg` 時包名以 `pkg#<hash6>` 取代。

### 13.2 匯出流程（後端）

```
1. 參數校驗（§6.4）
2. realpath(dest)：不存在則視 --mkdir 決定（逐層建立，每層檢查黑名單）
3. 黑名單前綴比對（realpath 後）：/proc /sys /dev /system /system_ext /vendor /product
   /odm /apex /boot /metadata /data/adb/modules /data/adb/ksu /data/adb/ap /data/adb/magisk
   以及 /data/adb/hyper_core_tuner 自身
4. 目標是目錄（或結尾 /）→ 產生檔名 hyper_tunerd_log_<device_code>_<YYYYMMDD_HHMMSS>.txt
   目標是檔名 → 副檔名 ∈ {.txt,.log,.json}，無路徑分隔符
5. 若存在且未 --overwrite → E_DEST_EXISTS
6. statvfs 檢查剩餘 ≥ 4MB → 否則 E_NO_SPACE
7. 內容組裝（§6.6 段落）；日誌依 --hours 篩選（依行首 ts_ms），含輪替檔
8. 寫入同目錄 .<name>.tmp.<pid> → fsync → rename → chown/chmod/restorecon（失敗 → warnings）
9. 回傳 data
```

- `/sdcard` 判定：若 `dest` 正規化後以 `/sdcard` 開頭 → 改寫為 `/storage/emulated/<current_user_id>/...` 再寫入；`current_user_id` 取 `getprop` 快取（`ro.serialno` 不讀）。
- 禁止以字串 `..` 拼接（一律 `realpath` 後比較）。

### 13.3 更新流程（後端/前端分工）

```
WebUI 檢查更新
  1) fetch api.github.com/repos/<owner>/<repo>/releases/latest（timeout 10s）
  2) 失敗 → fetch releases/latest/download/update.json
  3) 再失敗 → update status（後端 curl/wget 能力）+ 提供「開啟發佈頁」
  4) 版本比較：versionCode 優先；無 → semver（tag 去 v）
  5) 有更新 → 面板（versions/notes 純文字）
  6) 「下載並安裝」：update download（sha256 必填）→ update install
```
- `download` 的 URL 白名單與 sha256 校驗見 §6.4/§6.7；下載完成前不得刪除舊 zip；只保留最近 1 個。
- `install` 只呼叫 Root 管理器 CLI，不執行 zip 內任何腳本；`ksud`/`apd` 參數以 `Command::new` 傳遞，禁止 shell。
- 安裝後 daemon 不重啟、不停止（規格 6.7.4）；`update_state.json` 記錄 `installed_pending_restart:true`。

### 13.4 `fs-list` / `fs-mkdir` 安全規則

- 只列目錄；符號連結不跟隨（`readable:false`）；`/proc`、`/sys`、`/dev` 下回空清單並 `readable:false`。
- 不列隱藏目錄（`.` 開頭），但 `hidden_skipped` 回報數量。
- 路徑長度 ≤ 512；最多 500 筆；超出 `truncated:true`。
- `fs-mkdir`：父目錄必須存在且可寫；名稱 `^[A-Za-z0-9._ -]{1,64}$`，禁止 `.`、`..`、`/`。

---

## 14. 效能與資源預算

| 指標 | 目標 | 量測方式 |
|---|---|---|
| daemon CPU（亮屏，閒置） | < 0.5% | `/proc/<pid>/stat` 60s 平均 |
| daemon CPU（滅屏） | < 0.1% | 同上 |
| daemon RSS | < 15 MB | `/proc/<pid>/status` VmRSS |
| daemon 啟動到可服務 | < 800 ms | 日誌時間戳 |
| 單次 tick 最長 | < 20 ms（不含寫入重試） | 內建 tick 耗時統計（debug 日誌） |
| 二進位大小 | ≤ 1.5 MB | CI 檢查 |
| 模組 zip | ≤ 3 MB | CI 檢查 |
| WebUI 首次可互動 | < 1.5 s（中階機） | 手動 |
| 導航拖動 | 60 fps（≥ 55） | 掉幀統計 |
| 狀態輪詢 | 1 req/s（P1） | 後端計數 |
| 日誌成長 | ≤ 60 KB/日（info） | 檔案大小 |

- `[MUST]` 輪詢迴圈內禁止 `fork/exec`（`getprop`、`dumpsys`、`pm`、`sh` 一律快取或限速）。
- `[MUST]` sysfs fd 常駐 + `pread`；節點失效時關閉並進入退避。

---

## 15. 權限、安全性與部署

| 項目 | 契約 |
|---|---|
| 執行身分 | daemon：root（由 Root 管理器啟動）；CLI：root（KsuWebUI 提供） |
| socket | `0600`，`SO_PEERCRED` 驗 uid 0 |
| 資料目錄 | `/data/adb/hyper_core_tuner/` `0700` root:root；檔案 `0600` |
| SELinux | 模組檔案由 KernelSU 處理 context；執行期建立的檔案繼承 `data/adb` 的 `u:object_r:adb_data_file:s0` 或由 `restorecon` 修正（[待驗證]） |
| 網路 | daemon 進程**無**網路程式碼；只有 `update download` 以子進程 `curl/wget` 執行（`--proto '=https'`） |
| 子進程 | 僅允許：`getprop`（開機快取）、`setprop`（ctl.stop/start）、`curl`/`wget`（更新）、`sha256sum`（可選）、`ksud`/`apd`（安裝）、`am`（開瀏覽器）；全部以 argv 陣列呼叫 |
| 禁止 | `ptrace`、`process_vm_writev`、注入、寫他人記憶體、修改 `system_server`/`surfaceflinger` affinity |
| 高風險開關 | bypass、L3 bind mount、L2 chmod、安全頻率外的手動覆寫：預設關閉，需顯式確認 |
| 卸載 | 先還原、驗證成功才刪資料目錄；失敗保留並記錄 |
| 版本一致性 | `module.prop` ↔ Git 標籤 ↔ `update.json` 三者一致（CI 強制） |

---

## 16. 風險清單（Phase A 版）

> 嚴重度 S1（可致無法開機/硬體風險）> S2（功能失效/發熱）> S3（體驗）> S4（可忽略）。可能性 H/M/L。

| # | 風險 | 影響 | S | L | 偵測方式 | 緩解 |
|---|---|---|---|---|---|---|
| R1 | `thermal_message/sconfig` 語意不明，寫入未知值 | 溫控被錯誤放寬或鎖死 → 過熱 | S1 | M | 寫入後 10s 內監看關鍵 zone 是否持續上升；probe 對照 | 預設不提供猜測值、`presets` 由使用者填、寫前快照、熔斷常駐 |
| R2 | 系統服務（`mi_thermald` 等）被重新拉起 | 旁路失效、反覆搶寫 | S2 | H | `init.svc` 週期檢查 + zone mode 回復 | 重試上限 3 次/60s，超限回報而非無限迴圈 |
| R3 | `core_ctl`/熱插拔把核心拉回 | 鎖核無效、使用者困惑 | S2 | M | `online` 讀回不一致 → `overridden_by_system` | 納入 anti-override 或 UI 標示「系統接管」 |
| R4 | 溫度單位誤判（毫°C vs 0.1°C） | 熔斷不觸發或誤觸發 | S2 | M | 交叉比對多個 zone、合理性檢查、`unit` 欄位 | 見 §10.6；`zone_map` 可覆寫；`valid=false` 時熔斷只用有效值 |
| R5 | 曲線在門檻附近震盪 | 頻率抖動、耗電、卡頓 | S2 | M | 階段切換頻率計數（> 5 次/分鐘告警） | 遲滯 + 最小切換間隔 + 步進限制 |
| R6 | Anti-override 與系統形成拉鋸 | 耗電、發熱、UI 卡 | S2 | M | `hits_last_10s` | 拉鋸退避、UI 提示、可關閉 L1 |
| R7 | bind mount 洩漏（L3） | 無法還原、`/vendor` 異常、甚至無法開機 | S1 | L | `snapshot.mounts` + 開機 `post-fs-data` 檢查殘留 | 預設關、需全域 ns、reset-all 強制 umount、uninstall 再試 |
| R8 | 快照損毀/未落盤 | 無法回到原廠值 | S1 | L | `pending` 標記、`.bak`、fsync | 原子寫 + 目錄 fsync + 雙份備份 + 只增不刪 |
| R9 | 壞設定造成開機迴圈 | 手機無法正常使用 | S1 | L | Boot Guard 計數 | 3 次 → 安全模式（唯讀）+ UI 重新啟用 |
| R10 | KsuWebUI API 與假設不符 | 前端完全無法操作 | S2 | M | feature detection、`E_IPC_PROTOCOL` | 模擬模式、`execCmd` 多種回傳格式容錯、友善錯誤 |
| R11 | WebView 不支援 `backdrop-filter`/`clip-path` | 視覺退化 | S3 | M | `CSS.supports` | 純色半透明降級、仍保留拖動與點擊 |
| R12 | GitHub API 限流/CORS 阻擋 | 檢查更新失敗 | S3 | H | fetch 失敗 | 30s 防連點、fallback `update.json`、再 fallback 後端 curl、最後「開啟發佈頁」 |
| R13 | `/sdcard` FUSE 寫入後檔案不可見 | 匯出「成功」但使用者找不到 | S3 | M | 寫後 `stat` + 讀回驗證 | 走 `/storage/emulated/<id>`、chown/chmod/restorecon（失敗只 warning）、回傳 `warnings` |
| R14 | 頻率寫入被核心拒絕（EINVAL） | 部分套用、狀態不一致 | S2 | M | 讀回驗證 | 正確寫入順序、重試 1 次、交易回滾 |
| R15 | affinity 綁錯執行緒（含系統執行緒） | 系統卡頓、watchdog | S2 | L | 黑名單比對、綁定前記錄原 mask | 雙重比對、只綁使用者應用、離開即還原 |
| R16 | 電池電流符號判錯 | 顯示錯誤（不影響控制） | S4 | M | `status` 交叉驗證 | `sign_calibrated` 標示、UI 顯示「未校準」 |
| R17 | 螢幕狀態偵測失敗 | 滅屏仍高頻輪詢 → 耗電 | S3 | M | `probe.screen.detect` | 退化為「永遠亮屏」，輪詢間隔仍可用者調整 |
| R18 | 下載惡意/錯誤 zip 或降級 | 安全風險/功能退化 | S2 | L | sha256 + versionCode | 白名單網址、強制 sha256、預設拒絕降級、不執行 zip 腳本 |
| R19 | daemon 崩潰後系統被留在限制狀態 | 手機變慢/發熱 | S2 | M | heartbeat + 開機檢查 | 監督執行緒嘗試還原、uninstall/reset-all fallback、Boot Guard |
| R20 | 內部 SELinux 阻止 sysfs 寫入 | 功能大面積不可用 | S2 | M | probe 寫入能力 + errno | 明確回報 `E_NODE_UNWRITABLE`、UI 說明、不重試風暴 |
| R21 | 使用者外部修改 `profile.json` | 記憶體與檔案不一致 | S3 | M | mtime+size 檢查（60s） | 自動 reload 並記錄；格式錯誤 → 備份 + 用預設 |
| R22 | 大核/超大核命名各異導致分類錯誤 | 溫度卡片顯示錯誤叢集 | S3 | H | 使用者可於 UI 覆寫 category | `zone_map` 可編輯、預設規則僅為啟發式 |
| R23 | 8 核以上或 1+5+2 等非典型拓撲 | 分群/UI 排版錯誤 | S3 | M | probe 的 `clusters` 長度 | 完全由 `related_cpus` 動態生成、禁止硬編碼 |
| R24 | `catch_unwind` 也無法挽回的 abort | daemon 停止 | S2 | L | pid 檔案 + heartbeat | service.sh 的單例＋重啟策略由使用者控制；不做無限自動重啟 |
| R25 | 日誌含包名造成隱私外洩 | 隱私 | S3 | M | 匯出預設 `redact_pkg` | 預設雜湊化、UI 明示 |
| R26 | CI 產出的 zip 結構錯誤 | 刷入失敗 | S2 | L | `unzip -l` 檢查 + 實機安裝 | release.yml 驗證路徑/權限；Phase D 附檢查腳本 |
| R27 | Android 16 對 `/proc` 的可見性限制 | 前台/執行緒偵測失效 | S2 | M | probe 讀取失敗率 | cpuset 首選、dumpsys 限速備援、`E_FOREGROUND_UNAVAILABLE` 明確提示 |
| R28 | 服務停止後被系統守護強制拉起並觸發安全機制 | 系統不穩 | S2 | M | 重啟偵測 + 日誌 | 限制重試次數、必要時放棄並回報、熔斷優先 |

---

## 17. 我無法驗證的假設清單（Phase A 交付）

> 依工作協議 0.2.2：以下每一條都需要實機回報才能定案；Phase B 會以「執行期探測 + 優雅降級」實作，不以假設硬寫。

| # | 假設 | 影響模組 | 驗證方式 |
|---|---|---|---|
| A1 | `window.ksu.exec(cmd, optionsJson, cbName)` 的簽名與 `errno/stdout/stderr` 參數順序 | 前端全部 | 在 WebUI 執行 `console.log(window.ksu)` 截圖 |
| A2 | `ksu.toast` / `ksu.moduleInfo` / `ksu.fullScreen` 存在且行為如預期 | 前端體驗 | 同上 |
| A3 | 是否有套件清單 API（`ksu.listPackages` 等） | 第 2 頁選應用 | 同上；否則用 `pm list packages -3` 降級 |
| A4 | `thermal_message/sconfig` 是否存在、可寫、值語意 | 旁路第 1 級 | `hyper_tunerd probe --json` |
| A5 | 溫控服務名稱（`mi_thermald` / `thermal-engine` / `vendor.thermal-hal-*`） | 旁路第 3 級 | `getprop` 管線 `grep init.svc` + `/vendor/etc/init` 掃描 |
| A6 | 本機 GPU 後端（kgsl vs devfreq vs 其他）與節點可寫性 | GPU 全部 | probe |
| A7 | `thermal_zone*/mode`、`policy` 是否可寫 | 旁路第 2 級 | probe（深層才試寫） |
| A8 | 溫度節點單位（毫°C / 0.1°C）分佈 | 熔斷正確性 | probe 的 `unit_detected` + 實測對照 |
| A9 | `current_now` 單位（µA vs mA）與符號慣例 | 電池顯示 | 充放電各取樣一次 |
| A10 | 螢幕狀態節點名稱（backlight/leds/fb） | 輪詢頻率 | probe |
| A11 | cgroup 佈局（`/dev/cpuset` vs `/sys/fs/cgroup`）與 `top-app` 可讀性 | 前台偵測 | probe |
| A12 | `service.sh` 啟動的 daemon 位於全域 mount ns | L3 bind mount | `readlink /proc/1/ns/mnt` 與自我比對 |
| A13 | `setprop ctl.stop/start` 在模組 context 下有權限 | 旁路 | 實機測試（先 dry-run） |
| A14 | KernelSU 的 `ksud module install` 參數 | 更新安裝 | `ksud --help` |
| A15 | APatch 的 `apd module install` 參數 | 更新安裝 | `apd --help` |
| A16 | `curl`/`wget`/`sha256sum` 是否內建 | 下載與校驗 | `which`（開機快取） |
| A17 | `/data/adb` 下新建檔案的 SELinux context | 資料目錄可讀寫 | `ls -Z` |
| A18 | FUSE 下 chown/chmod/restorecon 是否可行 | 匯出 | 實測 |
| A19 | WebView 支援 `backdrop-filter`、`clip-path: inset(... round ...)`、`CSS.supports('backdrop-filter','url(#x)')` | 導航列視覺 | 實機截圖 |
| A20 | GitHub API 在 WebView 的 CORS 行為 | 檢查更新 | 實機測試（失敗走 fallback） |
| A21 | `svc power reboot` 或等效重啟方式可用 | 更新後重啟 | 實機 |
| A22 | META-INF 更新器腳本格式（KernelSU 是否仍用 Magisk 模板） | 安裝 | 實機刷入 |
| A23 | 倉庫預設分支名稱 | CI | 以 `github.ref` 動態處理，不硬編碼 |
| A24 | `thermal_zone*/temp` 高頻讀取（500ms × 4 節點）的實際開銷 | 效能 | 實測 tick 耗時 |
| A25 | 本機是否 4+3+1 叢集、`sugov_ext` 是否存在（見 §17.1） | 預設值呈現 | probe |

### 17.1 本容器可觀察到的宿主 sysfs（僅供交叉參考，**不可**當作 daemon 的證據）

在 Phase A 撰寫環境（Android 16 / arm64，工作容器無 CAP_DAC 覆寫且 SELinux 限制）可讀到下列片段：

| 項目 | 觀察值 |
|---|---|
| 核心 | `6.6.118-android15-...-4k` aarch64 |
| CPU 數 | 8（cpu0~cpu7） |
| 叢集 | `policy0` = `0 1 2 3`（300 MHz~2.1 GHz）、`policy4` = `4 5 6`（400 MHz~3.0 GHz）、`policy7` = `7`（1.0~3.25 GHz） |
| 調速器 | `sugov_ext conservative powersave performance schedutil` |
| 不可讀 | `/sys/class/thermal/*`、`/sys/class/power_supply/*`、`/sys/class/kgsl/*`、`/proc/version`（SELinux/掛載限制） |

> 結論：**不能**以此推論任何機型的完整節點集合；daemon 仍必須在 root + 模組 context 下執行 probe。此表只用於驗證 §8.1.4 範例的合理性（4+3+1 拓撲真實存在）。

---

## 18. 驗收標準與後續階段

### 18.1 Phase A 驗收（本文件）

- [x] 完整目錄樹與每個檔案職責（§3）
- [x] Rust 模組劃分與公開函式簽名（§4）
- [x] `profile.json` 完整 schema（型別/預設/範圍）（§5.1）
- [x] `zone_map.json`、`original_snapshot.json`、`runtime.json`、`about.json`、`update.json` schema（§5.2~5.7）
- [x] CLI 指令表、參數校驗、退出碼、範例（§6）
- [x] IPC 協議（NDJSON、授權、分派、逾時、離線降級）（§7）
- [x] 所有 JSON 回應完整欄位表 + 範例（§8）
- [x] 狀態機（模式/熔斷/場景/交易）與優先序表（§9）
- [x] sysfs 節點對照表（平台/節點/單位/可寫性/可信度）（§10）
- [x] 前後端錯誤碼表（§11）
- [x] 前端契約（頁面/導航/流程/i18n/效能）（§12）
- [x] 日誌匯出、更新、fs 操作契約（§13）
- [x] 效能預算（§14）、權限與安全（§15）
- [x] 風險清單（§16）、無法驗證假設（§17）、決策記錄（§1）

### 18.2 Phase B 交付順序（建議，依契約）

| 批次 | 檔案 | 內容 | 狀態 |
|---|---|---|---|
| B1a | `lib.rs`、`util/mod.rs`、`util/fs_abstraction.rs`、`util/time.rs`、`util/units.rs` | 錯誤型別、檔案抽象、時間、單位 | **完成（23 測試）** |
| B1b | `util/json.rs`、`util/validate.rs`、`util/sysfs.rs` | 原子寫＋備份、輸入校驗、唯一 sysfs 寫入入口 | **完成（累計 42 測試）** |
| B1c | `util/sha256.rs`、`util/mount.rs`、`util/plan.rs` | 純 Rust SHA-256、bind mount、apply-plan 型別 | **完成（累計 57 測試）** |
| B2a | `config.rs`、`log.rs`、`snapshot.rs` | Profile/ZoneMap、環形日誌、快照與還原 | **完成（累計 81 測試）** |
| B2b | `ipc.rs`、`service/ctl.rs` | NDJSON IPC、溫控服務控制 | **完成（累計 92 測試）** |
| B3a | `platform/{mod,probe,qualcomm}.rs` | 平台抽象、probe、kgsl/devfreq | **完成（累計 112 測試）** |
| B3b | `platform/mediatek.rs`、`telemetry/{mod,thermal}.rs` | MTK 後端、溫度/CPU/電池/GPU 遙測 | **完成（累計 123 測試）** |
| B4a | `control/{mod,curve,failsafe}.rs` | resolver、曲線、熔斷 | **完成（累計 145 測試）** |
| B4b | `control/{tuner,thermal_mode,antioverride}.rs` | 鎖頻、模式事務、反覆寫 | **完成（累計 166 測試）** |
| B4c | `scene/{mod,foreground,affinity}.rs` | 場景、前台、綁核 | **完成（累計 184 測試）** |
| B5a | `daemon.rs` | 主迴圈、排程、熔斷/場景/控制整合、短指令分派 | **完成（累計 189 測試）** |
| B5b | `cli.rs`、`main.rs` | CLI 解析、長任務（log export／update／fs-*）、`main` 入口 | **完成（累計 195 測試）** |

> 交付形式：Phase B 直接在專案目錄產生可編譯的原始檔（`src/`），每批以
> `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 實測；
> 不再逐檔貼在對話中，以免長回覆被截斷（工作協議禁止的正是這種截斷）。
> 全程**只交付原始碼**，不編譯二進位、不打包可刷入 zip（D29）。

### 18.3 Phase C 交付順序（依規格 0.3）

| 批次 | 檔案 | 狀態 |
|---|---|---|
| C1 | `module/webroot/js/nav.js`、`module/webroot/css/nav.css`、`preview/nav-preview.html` | **完成**（Node DOM stub 煙霧測試：跟隨／拖動同步／彈簧／點擊／方向鍵／aria） |
| C2a | `js/i18n.zh-Hant.js`、`js/i18n.zh-Hans.js`、`js/i18n.en.js` | **完成**（199 鍵 ×3；Node 驗證鍵集合與 `{n}` 佔位符完全一致） |
| C2b | `index.html`、`style.css`、`js/core.js` | **完成**（Node DOM stub 實跑 init：模擬模式 status/profile/nav 全部載入） |
| C3a | `js/p1_thermal.js`、樣式補充 | **完成**（DOM stub 實跑：3 張卡、CPU 45.0°C、電池 68%／−1.78 W／放電中） |
| C3b | `js/p2_cpu.js` | **完成**（DOM stub：7 個區塊、9 個下拉、9 個開關；草稿→預覽→套用） |
| C3c | `js/p3_modes.js` | **完成**（DOM stub：6 區塊、3 模式、10 階段列；風險確認／tier／sconfig） |
| C3d | `js/picker.js`、`js/p4_settings.js`、`about.json` | **完成**（DOM stub：p4 5 區塊／4 下拉；四頁同輪 smoke 全過） |

**Phase C 完成**：`index.html`、`style.css`、`css/nav.css`、10 個 JS（core/nav/p1–p4/picker 共 7 個，加 3 份 i18n）、`about.json`；共 226 鍵 ×3 語言。下一階段為 Phase D（模組腳本、CI、README，**不產 zip／binary**）。

### 18.4 Phase D/E

- Phase D：`module.prop`、4 個 shell 腳本、`build.sh`、`Cargo.toml`、`.cargo/config.toml`、兩個 workflow、`README.md`、`CHANGELOG.md`、`update.json` 範本、首次推送與發佈手冊。**不產出可刷入 zip 或編譯後二進位**（D29）：由使用者推上 GitHub，`release.yml` 在推送 `v*` 標籤時於 CI 產生 zip / `update.json`。

| 批次 | 檔案 | 狀態 |
|---|---|---|
| D1 | `module/module.prop`、`module/customize.sh`、`module/post-fs-data.sh` | **完成**（模組 ID 對齊 `paths::MODULE_DIR`；Boot Guard < 2s；daemon 穩定 120s 後清計數） |
| D2 | `module/service.sh`、`module/uninstall.sh`、`build.sh` | **完成**（`sh -n`／`bash -n` 通過；build.sh 只 stage `dist/module/`，不打包） |
| D3a | `.cargo/config.toml`、`.github/workflows/build.yml`、`.github/workflows/release.yml` | **完成**（fmt/clippy/test＋web shell 檢查＋arm64 artifact；tag 觸發 zip/sha256/update.json/Release） |
| D3b | `README.md`、`CHANGELOG.md`、`update.json` 範本、首次推送說明 | **完成**（README 含安裝／編譯／首次推送；update.json schema 驗證通過） |
| E | §19 二十項自我審查與修正 | **完成**（見 §19.1；197 tests、clippy、web smoke） |

**Phase D 完成**：模組外殼、4 個腳本、`build.sh`、`.cargo/config.toml`、兩個 workflow、README／CHANGELOG／update.json 範本。仍**沒有**任何 zip 或編譯產物進倉庫。下一階段為 Phase E（§19 逐條自我審查）。
- Phase E：以 §19 檢查表逐條回答「通過/不通過/無法判斷」，不通過者輸出修正檔。

### 18.5 需要使用者決定的事項（阻塞 Phase D 的部分）

| # | 事項 | 目前處理 |
|---|---|---|
| Q1 | 授權條款（LICENSE） | 留空，不建立檔案（依規格） |
| Q2 | 作者資訊（`about.json` 的 `author_name/contact`） | 留空 → UI 顯示「未設定」 |
| Q3 | 倉庫預設分支名稱 | 腳本不硬編碼，CI 用 `github.ref` |
| Q4 | `thermal_message_presets` 的機型對照值 | 預設空，實機 probe 後由使用者填 |
| Q5 | 是否允許 `sugov_ext` 這類廠商調速器出現在預設 UI 順序 | 由 probe 清單決定，不排序過濾 |

---

## 19. Phase E 自我審查對照（提前定義，供後續階段使用）

| # | 檢查項 | 對應契約 |
|---|---|---|
| 1 | 是否有硬編碼 cpu 分群、頻率值、調速器、`sconfig` | §10.2、D8 |
| 2 | 是否有 `unwrap/expect/panic!`、未處理 `Result`、溢位、除以 0 | §4.3 |
| 3 | 溫度單位（毫°C vs 0.1°C）是否全部正確 | §10.6 |
| 4 | 升降頻寫入順序是否正確、是否讀回驗證 | §10.7 |
| 5 | 是否所有寫入先快照；reset/uninstall/disable 是否共用還原 | §9.5、§5.3 |
| 6 | 是否存在 daemon 與 CLI 同時寫入 | §1 D3、§7.3 |
| 7 | 輪詢中是否 spawn 子進程或重複 open/close | §2.3、§14 |
| 8 | Anti-Override 是否有拉鋸退避 | §10.8 |
| 9 | 前台偵測是否避免週期性 dumpsys、是否有防抖 | §2.3、§9.3 |
| 10 | 綁核是否排除系統關鍵進程、離開是否還原 | §10.9 |
| 11 | 熔斷是否全模式運作、不可關閉、有遲滯 | §9.2 |
| 12 | Boot Guard、單例、信號、heartbeat | §2.2、§4 |
| 13 | WebUI 是否 innerHTML 注入、外部資源、隱藏時停輪詢、模擬模式 | §12 |
| 14 | 前後端欄位/單位/錯誤碼一致性 | §8、§11 |
| 15 | build.sh 與 CI 是否產出可刷入 zip | §3.1、§18.4 |
| 16 | 導航是否為可拖動液態鏡片（不是普通分頁） | §12.5 |
| 17 | 匯出：realpath、黑名單、原子寫、預設隱藏包名、只列目錄 | §13.2、§13.4 |
| 18 | 更新：來源白名單、sha256、拒絕降級、daemon 無網路、資料目錄在模組外 | §13.3、§15 |
| 19 | `module.prop` / `update.json` / Git 標籤三者一致 | §5.7 |
| 20 | 首次實機驗證手冊（§20）是否與實作相符 | §20 |

### 19.1 Phase E 審查結果（2026-12-13）

| # | 結果 | 證據／備註 |
|---|---|---|
| 1 | 通過 | 非測試程式碼無硬編碼政策/頻點/調速器/sconfig；掃描到的字面值全在 `#[cfg(test)]` |
| 2 | 通過 | 非測試路徑無 `unwrap/expect/panic!`；除法有零/差值保護；`saturating_*` 用於時間與計數 |
| 3 | 通過 | `detect_temp_unit` 支援毫°C／0.1°C／°C 與未知；`thermal_milli_and_deci_are_detected` 等測試 |
| 4 | 通過 | 降上限先 min、升下限先 max；`write_node` 預設讀回驗證；順序測試存在 |
| 5 | 通過 | `write_node` 先 `prepare_node` 才寫；reset／disable／uninstall 都走 `restore_all` |
| 6 | 通過 | CLI 離線只允許讀取；`thermal-curve set`、`failsafe set`、`log export`、profile 寫入在 daemon 停止時回 `E_DAEMON_DOWN`（Phase E 修正） |
| 7 | 通過 | 主迴圈不 spawn；dumpsys 僅存在於未接線的降級模組；install/probe 等命令才 fork |
| 8 | 通過 | 同一節點 10 秒視窗計數＋`backoff_until_ms`，退避期間跳過寫入 |
| 9 | 通過 | 前台優先讀 cpuset；場景有 `debounce_ms`；輪詢路徑無 dumpsys |
| 10 | 通過 | `collect_threads` 排除系統/HAL/binder；Phase E 接上 daemon 套用與離開還原（每 2 秒補新執行緒） |
| 11 | 通過 | resolver 優先序 failsafe 最高；安全模式/旁路仍套用；`FailsafeState` 有遲滯與釋放條件 |
| 12 | 通過 | `flock` 單例、pid 檔、SIGTERM/SIGINT 優雅還原、100ms poll tick、Boot Guard 連續 3 次進安全模式 |
| 13 | 通過 | `innerHTML` 僅導航固定 SVG；外部請求只有使用者觸發的更新/作者連結；隱藏時停止輪詢；無 ksu 進模擬模式 |
| 14 | 通過 | 前端欄位對齊 status（`available_freqs_khz`、`cur_khz`、`load_pct`）；單位集中在 `HCT.fmt`；新增錯誤碼→i18n 對照 |
| 15 | 通過（依 D29） | `release.yml` 產生可刷入 zip／sha256／update.json；本機 `build.sh` 刻意只 stage、不打包 |
| 16 | 通過 | `nav.js` 為可拖動鏡片（彈簧、拉伸、雙向同步、6px 點擊判定），非普通分頁 |
| 17 | 通過 | 匯出 `realpath` 後再黑名單；原子寫入；預設包名 redact；`fs-list` 只列目錄（Phase E 修正 symlink 檢查） |
| 18 | 通過 | URL 白名單＋sha256；Phase E 加入 versionCode 降級拒絕；daemon 不主動連網；資料在模組目錄外 |
| 19 | 通過（本地） | `module.prop`、`update.json`、README 的版本皆 `v2.0.0`／`20000`；Git 標籤由使用者建立，CI 會強制三者一致 |
| 20 | 通過（文件） | README 新增「首次實機驗證」章節，指令與 CLI／dry-run／reset-all 實作一致；實機行為仍待裝置驗證 |

**Phase E 修正摘要**：CLI 離線寫入防護、匯出 realpath、更新降級拒絕（前端帶 `version_code`）、affinity 正式接線、錯誤碼 i18n 對照、README 實機手冊。Rust 測試增至 **197**。

---

## 20. 首次實機驗證手冊（Phase A 草稿，Phase D 會補上最終指令）

1. **安裝**：把 zip 放進手機 → Root 管理器「從本機安裝」→ 不重啟，先看 `customize.sh` 的 `ui_print` 是否顯示架構/API 檢查通過。
2. **首次啟動（dry-run）**：修改 `service.sh` 加上 `--dry-run`，或手動 `su -c '/data/adb/modules/hyper_core_tuner/bin/hyper_tunerd daemon --foreground --dry-run'`；確認日誌無 error。
3. **能力報告**：`su -c '/data/adb/modules/hyper_core_tuner/bin/hyper_tunerd probe --json' > /sdcard/probe.json`，把內容回報。
4. **節點預覽**：`hyper_tunerd dry-run lock-cpu 4 2000000 2600000 schedutil`，確認 `plan.ops` 的路徑與值正確。
5. **逐項啟用**：自訂階梯 → 叢集鎖頻 → 場景綁核 → 最後旁路/硬鎖定（每步都要 `status` 與日誌）。
6. **還原驗證**：`reset-all` → 比對 `original_snapshot.json` 與現值 → 停用模組 → 重啟 → 確認原廠。
7. **救援**：若無法開機 → KernelSU 安全模式（音量鍵）或 recovery/`adb shell` 刪除 `/data/adb/modules/hyper_core_tuner`；資料仍保留在 `/data/adb/hyper_core_tuner/`，可手動 `reset-all --force`。

---

## 附錄 A：單元測試清單（Phase B 必須實作，CI 執行）

| # | 測試 | 型別 |
|---|---|---|
| U1 | 溫度單位判定（毫°C/0.1°C/°C/未知）與邊界值 | 純函式 |
| U2 | 頻點校正（向下/向上、空清單、超界） | 純函式 |
| U3 | 頻率寫入順序（降上限/升下限/交叉） | 純函式（產生操作序列） |
| U4 | 曲線階段計算 + 遲滯 + 最小間隔 | 純函式 |
| U5 | 熔斷狀態機（arming/triggered/cooling/released/escalation） | 純函式 |
| U6 | 優先序 resolver（failsafe > app > global > stock） | 純函式 |
| U7 | 配置 schema 校驗與遷移（缺欄位/超界/舊版） | serde |
| U8 | 路徑校驗（`..`、符號連結、黑名單、長度） | 純函式 |
| U9 | 包名/名稱正則、shell 跳脫 | 純函式 |
| U10 | SHA-256 標準向量（空字串、`abc`、長字串） | 純函式 |
| U11 | NDJSON 編解碼、超長幀、壞 JSON | 純函式 |
| U12 | 快照 rollback 順序（逆序、部分失敗） | MemoryFs |
| U13 | 日誌輪替與線數計算 | MemoryFs |
| U14 | 包名 redact 一致性 | 純函式 |
| U15 | 電池符號校準 | 純函式 |
| U16 | glob/regex 執行緒比對（大小寫、特殊字元） | 純函式 |
| U17 | `fs-list` 黑名單與符號連結 | MemoryFs |
| U18 | 服務狀態解析（`init.svc.*`） | 純函式 |
| U19 | `versionCode` 解析與比較（含降級判斷） | 純函式 |
| U20 | 錯誤碼 ↔ 退出碼映射 | 純函式 |

---

## 附錄 B：Phase A 之後的檔案變更紀錄

| 日期 | 版本 | 變更 |
|---|---|---|
| 2026-12-13 | contract-1.0 | Phase A 初版：架構、決策 D1~D25、schema、CLI/IPC、狀態機、sysfs 表、錯誤碼、前端契約、風險與假設 |

---

**Phase A 結束。** 等你回覆「繼續」後，我會依 §18.2 的批次開始 Phase B（Rust 後端），第一批為 `util/*`。
