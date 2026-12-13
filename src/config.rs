//! 設定模型：`Profile`（`config/profile.json`）與 `ZoneMap`（`config/zone_map.json`）。
//!
//! 這裡是前後端契約的「資料真相」（CONTRACT.md §5.1、§5.2）。三個原則：
//! 1. **缺欄位 = 用預設**：每一層都有 `#[serde(default)]`，舊版設定不會因為新欄位而壞掉。
//! 2. **壞區塊 = 該區塊回預設**：逐區塊解析，某區型別錯只影響該區，並記錄警告。
//! 3. **超界 = 夾回合法範圍**：數值一律 `clamp`，並產生 [`FieldWarning`] 讓 UI/日誌顯示，
//!    而不是默默接受可能危險的設定（例如熔斷閾值 200°C）。
//!
//! 所有 `*_khz` 為整數 kHz、`*_c` 為攝氏 float、`*_ms` 為毫秒（契約 §0.3）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::util::fs_abstraction::Fs;
use crate::util::json;
use crate::util::time::now_ms;
use crate::util::validate;
use crate::util::{Error, ErrorCode, Result};

/// `profile.json` / `zone_map.json` 的結構版本。
pub const SCHEMA_VERSION: u32 = 2;

/// 執行期檔案路徑（全部位於模組目錄之外，避免更新時遺失，契約 §3.2）。
pub mod paths {
    /// 資料目錄根。
    pub const DATA_DIR: &str = "/data/adb/hyper_core_tuner";
    /// 模組目錄根。
    pub const MODULE_DIR: &str = "/data/adb/modules/hyper_core_tuner";
    /// 使用者設定。
    pub fn profile() -> String {
        format!("{DATA_DIR}/config/profile.json")
    }
    /// 溫度分類規則。
    pub fn zone_map() -> String {
        format!("{DATA_DIR}/config/zone_map.json")
    }
    /// 預設集目錄。
    pub fn presets_dir() -> String {
        format!("{DATA_DIR}/config/presets")
    }
    /// 原廠值快照（極重要）。
    pub fn snapshot() -> String {
        format!("{DATA_DIR}/state/original_snapshot.json")
    }
    /// 執行期狀態。
    pub fn runtime() -> String {
        format!("{DATA_DIR}/state/runtime.json")
    }
    /// probe 快取。
    pub fn probe_cache() -> String {
        format!("{DATA_DIR}/state/probe_cache.json")
    }
    /// Boot Guard 計數檔。
    pub fn boot_guard() -> String {
        format!("{DATA_DIR}/state/boot_guard")
    }
    /// 安全模式標記。
    pub fn safe_mode() -> String {
        format!("{DATA_DIR}/state/safe_mode")
    }
    /// 日誌檔。
    pub fn log_file() -> String {
        format!("{DATA_DIR}/logs/tunerd.log")
    }
    /// 事件環形緩衝。
    pub fn events() -> String {
        format!("{DATA_DIR}/logs/events.json")
    }
    /// IPC socket。
    pub fn socket() -> String {
        format!("{DATA_DIR}/run/tunerd.sock")
    }
    /// 單例鎖。
    pub fn lock() -> String {
        format!("{DATA_DIR}/run/tunerd.lock")
    }
    /// pid 檔。
    pub fn pid() -> String {
        format!("{DATA_DIR}/run/tunerd.pid")
    }
    /// 更新下載目錄。
    pub fn update_dir() -> String {
        format!("{DATA_DIR}/update")
    }
    /// 匯出目錄。
    pub fn exports_dir() -> String {
        format!("{DATA_DIR}/exports")
    }
}

/// 一則設定警告（不合法欄位已回退預設或夾回範圍）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldWarning {
    /// 欄位路徑，例如 `failsafe.cpu_temp_c`。
    pub field: String,
    /// 繁體中文說明。
    pub message: String,
}

impl FieldWarning {
    /// 建立警告。
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

/// 設定載入結果。
#[derive(Debug, Clone)]
pub struct LoadOutcome<T> {
    /// 解析後的設定（已校驗）。
    pub value: T,
    /// 校驗警告。
    pub warnings: Vec<FieldWarning>,
    /// 檔案是否原本就存在。
    pub existed: bool,
}

// ── 語言與 UI ────────────────────────────────────────────────────────────

/// 介面設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSection {
    /// `zh-Hant` / `zh-Hans` / `en`。
    pub lang: String,
    /// 液態玻璃特效。
    pub glass_effect: bool,
    /// 導航膠囊位置：`bottom` / `top`。
    pub nav_position: String,
    /// 上次所在頁（0~3）。
    pub last_page: u32,
    /// 第 1 頁輪詢間隔（ms）。
    pub poll_interval_ms: u32,
    /// `auto` / `on` / `off`。
    pub reduce_motion: String,
}

impl Default for UiSection {
    fn default() -> Self {
        Self {
            lang: "zh-Hant".to_string(),
            glass_effect: true,
            nav_position: "bottom".to_string(),
            last_page: 0,
            poll_interval_ms: 1000,
            reduce_motion: "auto".to_string(),
        }
    }
}

// ── 溫控 ────────────────────────────────────────────────────────────────

/// 旁路（溫控解除）設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BypassSection {
    /// `thermal_message/sconfig` 寫入值（未 probe 到時必須 null）。
    pub sconfig: Option<i32>,
    /// 停用可寫的 thermal zone。
    pub disable_zones: bool,
    /// 停止系統溫控服務。
    pub stop_services: bool,
    /// 以 bind mount 覆蓋溫控設定檔（第三層，預設關）。
    pub shadow_conf: bool,
    /// 最近一次風險確認時間。
    pub ack_risk_ms: u64,
}

impl Default for BypassSection {
    fn default() -> Self {
        Self {
            sconfig: None,
            disable_zones: true,
            stop_services: true,
            shadow_conf: false,
            ack_risk_ms: 0,
        }
    }
}

/// 溫控模式設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThermalSection {
    /// `stock` / `custom` / `bypass`。
    pub mode: String,
    /// 曲線判定週期（ms）。
    pub poll_ms: u32,
    /// 旁路設定。
    pub bypass: BypassSection,
}

impl Default for ThermalSection {
    fn default() -> Self {
        Self {
            mode: "stock".to_string(),
            poll_ms: 1000,
            bypass: BypassSection::default(),
        }
    }
}

/// 熔斷設定（不可關閉，只能調檔位與安全範圍內閾值）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FailsafeSection {
    /// `standard` / `conservative`。
    pub tier: String,
    /// CPU/GPU 閾值（°C）。
    pub cpu_temp_c: f64,
    /// GPU 閾值（°C）。
    pub gpu_temp_c: f64,
    /// 電池閾值（°C）。
    pub battery_temp_c: f64,
    /// 持續超標秒數。
    pub duration_s: u32,
    /// 安全頻率百分比。
    pub safe_freq_pct: u32,
    /// 解除的溫差（°C）。
    pub release_delta_c: f64,
    /// 解除需持續秒數。
    pub release_hold_s: u32,
    /// 觸發後禁止旁路的秒數。
    pub reentry_block_s: u32,
    /// 升級判定的升溫量（°C）。
    pub escalate_delta_c: f64,
    /// 升級判定的視窗（秒）。
    pub escalate_window_s: u32,
}

impl Default for FailsafeSection {
    fn default() -> Self {
        Self {
            tier: "standard".to_string(),
            cpu_temp_c: 92.0,
            gpu_temp_c: 92.0,
            battery_temp_c: 48.0,
            duration_s: 3,
            safe_freq_pct: 60,
            release_delta_c: 8.0,
            release_hold_s: 10,
            reentry_block_s: 60,
            escalate_delta_c: 3.0,
            escalate_window_s: 10,
        }
    }
}

// ── 階梯曲線 ────────────────────────────────────────────────────────────

/// CPU 曲線階段。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuStage {
    /// 進入此階段的溫度（°C）。
    pub temp_c: f64,
    /// 頻率上限百分比（20~100）。
    pub freq_cap_pct: u32,
    /// 選配：各叢集不同上限（key 為 policy 字串）。
    pub per_cluster_pct: Option<BTreeMap<String, u32>>,
}

impl Default for CpuStage {
    fn default() -> Self {
        Self {
            temp_c: 45.0,
            freq_cap_pct: 100,
            per_cluster_pct: None,
        }
    }
}

/// GPU 曲線階段。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuStage {
    /// 進入此階段的溫度（°C）。
    pub temp_c: f64,
    /// 頻率上限百分比（20~100）。
    pub freq_cap_pct: u32,
}

impl Default for GpuStage {
    fn default() -> Self {
        Self {
            temp_c: 50.0,
            freq_cap_pct: 100,
        }
    }
}

/// 電池曲線階段。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BatteryStage {
    /// 進入此階段的溫度（°C）。
    pub temp_c: f64,
    /// 充電電流上限（mA）；null 表示不限制。
    pub charge_current_ma: Option<i64>,
    /// 是否連動關閉充電加速。
    pub boost_disable: bool,
}

impl Default for BatteryStage {
    fn default() -> Self {
        Self {
            temp_c: 40.0,
            charge_current_ma: None,
            boost_disable: false,
        }
    }
}

/// CPU 曲線。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuCurve {
    /// 是否參與 resolver。
    pub enabled: bool,
    /// 遲滯（°C）。
    pub hysteresis_c: f64,
    /// 階段（3~8）。
    pub stages: Vec<CpuStage>,
}

impl Default for CpuCurve {
    fn default() -> Self {
        Self {
            enabled: true,
            hysteresis_c: 3.0,
            stages: default_cpu_stages(),
        }
    }
}

/// GPU 曲線。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuCurve {
    /// 是否參與 resolver。
    pub enabled: bool,
    /// 遲滯（°C）。
    pub hysteresis_c: f64,
    /// 階段（3~8）。
    pub stages: Vec<GpuStage>,
}

impl Default for GpuCurve {
    fn default() -> Self {
        Self {
            enabled: true,
            hysteresis_c: 3.0,
            stages: default_gpu_stages(),
        }
    }
}

/// 電池曲線。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BatteryCurve {
    /// 是否參與 resolver。
    pub enabled: bool,
    /// 遲滯（°C）。
    pub hysteresis_c: f64,
    /// 階段（3~8）。
    pub stages: Vec<BatteryStage>,
}

impl Default for BatteryCurve {
    fn default() -> Self {
        Self {
            enabled: true,
            hysteresis_c: 2.0,
            stages: default_battery_stages(),
        }
    }
}

/// 三目標曲線。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CurvesSection {
    /// CPU 曲線。
    pub cpu: CpuCurve,
    /// GPU 曲線。
    pub gpu: GpuCurve,
    /// 電池曲線。
    pub battery: BatteryCurve,
}

fn default_cpu_stages() -> Vec<CpuStage> {
    vec![
        CpuStage {
            temp_c: 45.0,
            freq_cap_pct: 100,
            per_cluster_pct: None,
        },
        CpuStage {
            temp_c: 55.0,
            freq_cap_pct: 85,
            per_cluster_pct: None,
        },
        CpuStage {
            temp_c: 65.0,
            freq_cap_pct: 70,
            per_cluster_pct: None,
        },
        CpuStage {
            temp_c: 75.0,
            freq_cap_pct: 55,
            per_cluster_pct: None,
        },
    ]
}

fn default_gpu_stages() -> Vec<GpuStage> {
    vec![
        GpuStage {
            temp_c: 50.0,
            freq_cap_pct: 100,
        },
        GpuStage {
            temp_c: 60.0,
            freq_cap_pct: 80,
        },
        GpuStage {
            temp_c: 70.0,
            freq_cap_pct: 65,
        },
    ]
}

fn default_battery_stages() -> Vec<BatteryStage> {
    vec![
        BatteryStage {
            temp_c: 40.0,
            charge_current_ma: None,
            boost_disable: false,
        },
        BatteryStage {
            temp_c: 44.0,
            charge_current_ma: Some(3_000),
            boost_disable: false,
        },
        BatteryStage {
            temp_c: 47.0,
            charge_current_ma: Some(1_500),
            boost_disable: true,
        },
    ]
}

// ── CPU / GPU ───────────────────────────────────────────────────────────

/// 叢集設定。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClusterConfig {
    /// policy 編號。
    pub policy: u32,
    /// 下限（kHz）；null 表示不鎖。
    pub min_khz: Option<u32>,
    /// 上限（kHz）；null 表示不鎖。
    pub max_khz: Option<u32>,
    /// 調速器；null 表示不改。
    pub governor: Option<String>,
}

/// 單核設定。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoreConfig {
    /// CPU 編號。
    pub id: u32,
    /// 是否在線；null 表示不干預。
    pub online: Option<bool>,
}

/// CPU 設定。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuSection {
    /// 叢集設定。
    pub clusters: Vec<ClusterConfig>,
    /// 單核設定。
    pub cores: Vec<CoreConfig>,
}

/// GPU 鎖頻範圍（應用規則內使用）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuRange {
    /// 下限（kHz）。
    pub min_khz: Option<u32>,
    /// 上限（kHz）。
    pub max_khz: Option<u32>,
    /// 調速器。
    pub governor: Option<String>,
}

/// GPU 設定。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuSection {
    /// 是否啟用 GPU 控制。
    pub enabled: bool,
    /// 下限（kHz）。
    pub min_khz: Option<u32>,
    /// 上限（kHz）。
    pub max_khz: Option<u32>,
    /// 調速器。
    pub governor: Option<String>,
}

// ── 反覆寫 ──────────────────────────────────────────────────────────────

/// 第一層（守護巡檢）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layer1Config {
    /// 是否啟用。
    pub enabled: bool,
    /// 亮屏掃描間隔（ms）。
    pub interval_ms: u32,
    /// 滅屏掃描間隔（ms）。
    pub dim_interval_ms: u32,
    /// 10 秒內允許的回寫次數。
    pub max_hits_per_10s: u32,
    /// 拉鋸後退避秒數。
    pub backoff_s: u32,
}

impl Default for Layer1Config {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_ms: 200,
            dim_interval_ms: 1000,
            max_hits_per_10s: 50,
            backoff_s: 30,
        }
    }
}

/// 第二層（權限標記）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Layer2Config {
    /// 是否啟用。
    pub enabled: bool,
}

/// 第三層（影子檔 bind mount）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Layer3Config {
    /// 是否啟用。
    pub enabled: bool,
    /// 逐節點清單（必須是 /sys/ 下的路徑）。
    pub nodes: Vec<String>,
}

/// 反覆寫設定。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AntiOverrideSection {
    /// 第一層。
    pub layer1: Layer1Config,
    /// 第二層。
    pub layer2: Layer2Config,
    /// 第三層。
    pub layer3: Layer3Config,
}

// ── 場景 ────────────────────────────────────────────────────────────────

/// 執行緒分組規則。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadRule {
    /// `glob` / `regex`。
    #[serde(rename = "match")]
    pub match_kind: String,
    /// 比對樣式。
    pub pattern: String,
    /// 目標核心。
    pub cpus: Vec<u32>,
}

impl Default for ThreadRule {
    fn default() -> Self {
        Self {
            match_kind: "glob".to_string(),
            pattern: String::new(),
            cpus: Vec::new(),
        }
    }
}

/// 應用規則的綁核設定。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AffinityRule {
    /// 是否啟用。
    pub enabled: bool,
    /// 執行緒規則。
    pub thread_rules: Vec<ThreadRule>,
}

/// 應用專屬規則（`scene.global` 與 `scene.rules[]` 同型別）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRule {
    /// 包名或 `*`。
    pub pkg: String,
    /// 是否啟用。
    pub enabled: bool,
    /// 溫控模式覆寫。
    pub thermal_mode: Option<String>,
    /// 叢集設定。
    pub cpu_clusters: Vec<ClusterConfig>,
    /// GPU 範圍。
    pub gpu: Option<GpuRange>,
    /// 綁核設定。
    pub affinity: AffinityRule,
    /// 該應用在前台時是否維持滅屏巡檢。
    pub disable_screen_off_scan: bool,
}

impl Default for AppRule {
    fn default() -> Self {
        Self {
            pkg: "*".to_string(),
            enabled: true,
            thermal_mode: None,
            cpu_clusters: Vec::new(),
            gpu: None,
            affinity: AffinityRule::default(),
            disable_screen_off_scan: false,
        }
    }
}

/// 場景設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneSection {
    /// 總開關。
    pub enabled: bool,
    /// 偵測間隔（ms）。
    pub detect_ms: u32,
    /// 防抖（ms）。
    pub debounce_ms: u32,
    /// 忽略的包名。
    pub ignore_pkgs: Vec<String>,
    /// 全域規則。
    pub global: AppRule,
    /// 應用規則。
    pub rules: Vec<AppRule>,
}

impl Default for SceneSection {
    fn default() -> Self {
        Self {
            enabled: true,
            detect_ms: 500,
            debounce_ms: 800,
            ignore_pkgs: vec!["com.android.systemui".to_string()],
            global: AppRule::default(),
            rules: Vec::new(),
        }
    }
}

/// 全域綁核設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AffinitySection {
    /// 總開關。
    pub enabled: bool,
    /// 系統關鍵進程保護（必須為 true）。
    pub protect_system: bool,
    /// 離開應用時還原。
    pub restore_on_leave: bool,
    /// 補綁掃描間隔（ms）。
    pub scan_ms: u32,
    /// 單次掃描進程上限。
    pub max_procs: u32,
    /// 單進程執行緒上限。
    pub max_threads_per_proc: u32,
}

impl Default for AffinitySection {
    fn default() -> Self {
        Self {
            enabled: true,
            protect_system: true,
            restore_on_leave: true,
            scan_ms: 2000,
            max_procs: 64,
            max_threads_per_proc: 512,
        }
    }
}

// ── 日誌 / 更新 / 匯出 / 安全 ───────────────────────────────────────────

/// 日誌設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogSection {
    /// `error` / `warn` / `info` / `debug`。
    pub level: String,
    /// 單檔上限（位元組）。
    pub max_bytes: u32,
    /// 保留份數。
    pub rotate: u32,
}

impl Default for LogSection {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            max_bytes: 524_288,
            rotate: 3,
        }
    }
}

/// 更新設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSection {
    /// 是否自動檢查。
    pub auto_check: bool,
    /// 自動檢查間隔（小時）。
    pub interval_hours: u32,
    /// 上次檢查時間（ms）。
    pub last_check_ms: u64,
    /// 是否允許降級。
    pub allow_downgrade: bool,
}

impl Default for UpdateSection {
    fn default() -> Self {
        Self {
            auto_check: true,
            interval_hours: 24,
            last_check_ms: 0,
            allow_downgrade: false,
        }
    }
}

/// 匯出設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportSection {
    /// 上次目的地。
    pub dest: String,
    /// 最近使用（最多 5 個）。
    pub recent: Vec<String>,
    /// 時間範圍（null 表示全部）。
    pub hours: Option<u32>,
    /// 包含 probe 報告。
    pub include_probe: bool,
    /// 包含設定檔。
    pub include_config: bool,
    /// 隱藏包名。
    pub redact_pkg: bool,
}

impl Default for ExportSection {
    fn default() -> Self {
        Self {
            dest: "/sdcard/Download/HyperThermal/".to_string(),
            recent: Vec::new(),
            hours: None,
            include_probe: true,
            include_config: false,
            redact_pkg: true,
        }
    }
}

/// 安全相關時間戳。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetySection {
    /// 最近一次旁路風險確認。
    pub risk_ack_ms: u64,
    /// 使用者手動解除安全模式的時間。
    pub safe_mode_cleared_ms: u64,
}

// ── Profile ────────────────────────────────────────────────────────────

/// `config/profile.json` 的完整模型（CONTRACT.md §5.1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// 結構版本（固定 2）。
    pub schema_version: u32,
    /// 最後更新時間（ms）。
    pub updated_ms: u64,
    /// UI。
    pub ui: UiSection,
    /// 溫控。
    pub thermal: ThermalSection,
    /// 熔斷。
    pub failsafe: FailsafeSection,
    /// 曲線。
    pub curves: CurvesSection,
    /// CPU。
    pub cpu: CpuSection,
    /// GPU。
    pub gpu: GpuSection,
    /// 反覆寫。
    pub antioverride: AntiOverrideSection,
    /// 場景。
    pub scene: SceneSection,
    /// 全域綁核。
    pub affinity: AffinitySection,
    /// 日誌。
    pub log: LogSection,
    /// 更新。
    pub update: UpdateSection,
    /// 匯出。
    pub export: ExportSection,
    /// 安全。
    pub safety: SafetySection,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            updated_ms: 0,
            ui: UiSection::default(),
            thermal: ThermalSection::default(),
            failsafe: FailsafeSection::default(),
            curves: CurvesSection::default(),
            cpu: CpuSection::default(),
            gpu: GpuSection::default(),
            antioverride: AntiOverrideSection::default(),
            scene: SceneSection::default(),
            affinity: AffinitySection::default(),
            log: LogSection::default(),
            update: UpdateSection::default(),
            export: ExportSection::default(),
            safety: SafetySection::default(),
        }
    }
}

fn section<T>(value: &Value, key: &str, warnings: &mut Vec<FieldWarning>) -> T
where
    T: serde::de::DeserializeOwned + Default,
{
    match value.get(key) {
        None => T::default(),
        Some(raw) => match serde_json::from_value::<T>(raw.clone()) {
            Ok(parsed) => parsed,
            Err(err) => {
                warnings.push(FieldWarning::new(
                    key,
                    format!("設定區塊解析失敗，已整區回退預設：{err}"),
                ));
                T::default()
            }
        },
    }
}

fn clamp_u32(field: &str, value: u32, min: u32, max: u32, warnings: &mut Vec<FieldWarning>) -> u32 {
    if value < min || value > max {
        warnings.push(FieldWarning::new(
            field,
            format!("{value} 超出範圍 {min}~{max}，已夾回合法值"),
        ));
        return value.clamp(min, max);
    }
    value
}

fn clamp_f64(field: &str, value: f64, min: f64, max: f64, warnings: &mut Vec<FieldWarning>) -> f64 {
    if !value.is_finite() || value < min || value > max {
        warnings.push(FieldWarning::new(
            field,
            format!("{value} 超出範圍 {min}~{max}，已夾回合法值"),
        ));
        return if value.is_finite() {
            value.clamp(min, max)
        } else {
            min
        };
    }
    value
}

fn one_of(
    field: &str,
    value: &mut String,
    allowed: &[&str],
    default: &str,
    warnings: &mut Vec<FieldWarning>,
) {
    if !allowed.contains(&value.as_str()) {
        warnings.push(FieldWarning::new(
            field,
            format!("{value:?} 不是允許值，已回退 {default:?}"),
        ));
        *value = default.to_string();
    }
}

fn validate_freq_option(field: &str, value: &mut Option<u32>, warnings: &mut Vec<FieldWarning>) {
    if let Some(khz) = *value {
        if !(validate::FREQ_MIN_KHZ..=validate::FREQ_MAX_KHZ).contains(&khz) {
            warnings.push(FieldWarning::new(
                field,
                format!("{khz} kHz 超出範圍，已改為不鎖"),
            ));
            *value = None;
        }
    }
}

fn validate_governor(field: &str, value: &mut Option<String>, warnings: &mut Vec<FieldWarning>) {
    if let Some(gov) = value.clone() {
        if validate::governor(&gov).is_err() {
            warnings.push(FieldWarning::new(
                field,
                format!("調速器名稱不合法，已改為不變更：{gov:?}"),
            ));
            *value = None;
        }
    }
}

fn validate_clusters(
    prefix: &str,
    clusters: &mut Vec<ClusterConfig>,
    warnings: &mut Vec<FieldWarning>,
) {
    let mut seen = std::collections::BTreeSet::new();
    let mut kept = Vec::new();
    for (idx, cluster) in clusters.drain(..).enumerate() {
        let field = format!("{prefix}[{idx}]");
        if cluster.policy > 32 {
            warnings.push(FieldWarning::new(
                format!("{field}.policy"),
                "policy 必須在 0~32，該項已移除",
            ));
            continue;
        }
        if !seen.insert(cluster.policy) {
            warnings.push(FieldWarning::new(
                format!("{field}.policy"),
                format!("policy {} 重複，已忽略後者", cluster.policy),
            ));
            continue;
        }
        let mut cluster = cluster;
        validate_freq_option(&format!("{field}.min_khz"), &mut cluster.min_khz, warnings);
        validate_freq_option(&format!("{field}.max_khz"), &mut cluster.max_khz, warnings);
        if let (Some(min), Some(max)) = (cluster.min_khz, cluster.max_khz) {
            if min > max {
                warnings.push(FieldWarning::new(
                    format!("{field}.min_khz"),
                    "下限大於上限，已把下限調成上限",
                ));
                cluster.min_khz = Some(max);
            }
        }
        validate_governor(
            &format!("{field}.governor"),
            &mut cluster.governor,
            warnings,
        );
        kept.push(cluster);
    }
    *clusters = kept;
}

fn validate_thread_rules(
    prefix: &str,
    rules: &mut Vec<ThreadRule>,
    warnings: &mut Vec<FieldWarning>,
) {
    let mut kept = Vec::new();
    for (idx, rule) in rules.drain(..).enumerate() {
        let field = format!("{prefix}[{idx}]");
        if rule.pattern.is_empty() || rule.pattern.len() > 64 {
            warnings.push(FieldWarning::new(
                format!("{field}.pattern"),
                "執行緒樣式長度必須是 1~64，該規則已移除",
            ));
            continue;
        }
        let mut rule = rule;
        one_of(
            &format!("{field}.match"),
            &mut rule.match_kind,
            &["glob", "regex"],
            "glob",
            warnings,
        );
        rule.cpus.retain(|cpu| *cpu <= 63);
        rule.cpus.sort_unstable();
        rule.cpus.dedup();
        if rule.cpus.is_empty() {
            warnings.push(FieldWarning::new(
                format!("{field}.cpus"),
                "沒有有效核心，該規則已移除",
            ));
            continue;
        }
        kept.push(rule);
        if kept.len() >= 32 {
            warnings.push(FieldWarning::new(prefix, "執行緒規則超過 32 條，已截斷"));
            break;
        }
    }
    *rules = kept;
}

fn validate_app_rule(prefix: &str, rule: &mut AppRule, warnings: &mut Vec<FieldWarning>) {
    if rule.pkg != "*" && validate::pkg(&rule.pkg).is_err() {
        warnings.push(FieldWarning::new(
            format!("{prefix}.pkg"),
            format!("包名不合法，已移除：{:?}", rule.pkg),
        ));
        rule.enabled = false;
    }
    if let Some(mode) = &rule.thermal_mode {
        if !["stock", "custom", "bypass"].contains(&mode.as_str()) {
            warnings.push(FieldWarning::new(
                format!("{prefix}.thermal_mode"),
                format!("未知模式 {mode:?}，已改為沿用全域"),
            ));
            rule.thermal_mode = None;
        }
    }
    validate_clusters(
        &format!("{prefix}.cpu_clusters"),
        &mut rule.cpu_clusters,
        warnings,
    );
    if let Some(gpu) = &mut rule.gpu {
        validate_freq_option(&format!("{prefix}.gpu.min_khz"), &mut gpu.min_khz, warnings);
        validate_freq_option(&format!("{prefix}.gpu.max_khz"), &mut gpu.max_khz, warnings);
        validate_governor(
            &format!("{prefix}.gpu.governor"),
            &mut gpu.governor,
            warnings,
        );
    }
    validate_thread_rules(
        &format!("{prefix}.affinity.thread_rules"),
        &mut rule.affinity.thread_rules,
        warnings,
    );
}

fn validate_cpu_stages(prefix: &str, stages: &mut Vec<CpuStage>, warnings: &mut Vec<FieldWarning>) {
    for (idx, stage) in stages.iter_mut().enumerate() {
        stage.temp_c = clamp_f64(
            &format!("{prefix}[{idx}].temp_c"),
            stage.temp_c,
            30.0,
            110.0,
            warnings,
        );
        stage.freq_cap_pct = clamp_u32(
            &format!("{prefix}[{idx}].freq_cap_pct"),
            stage.freq_cap_pct,
            20,
            100,
            warnings,
        );
    }
    stages.sort_by(|a, b| a.temp_c.total_cmp(&b.temp_c));
    let mut previous = f64::NEG_INFINITY;
    stages.retain(|stage| {
        if stage.temp_c > previous {
            previous = stage.temp_c;
            true
        } else {
            false
        }
    });
    if stages.len() < 3 {
        warnings.push(FieldWarning::new(
            prefix,
            "有效階段少於 3 段，已回退預設曲線",
        ));
        *stages = default_cpu_stages();
    }
    if stages.len() > 8 {
        warnings.push(FieldWarning::new(prefix, "階段超過 8 段，已截斷"));
        stages.truncate(8);
    }
}

fn validate_gpu_stages(prefix: &str, stages: &mut Vec<GpuStage>, warnings: &mut Vec<FieldWarning>) {
    for (idx, stage) in stages.iter_mut().enumerate() {
        stage.temp_c = clamp_f64(
            &format!("{prefix}[{idx}].temp_c"),
            stage.temp_c,
            30.0,
            110.0,
            warnings,
        );
        stage.freq_cap_pct = clamp_u32(
            &format!("{prefix}[{idx}].freq_cap_pct"),
            stage.freq_cap_pct,
            20,
            100,
            warnings,
        );
    }
    stages.sort_by(|a, b| a.temp_c.total_cmp(&b.temp_c));
    let mut previous = f64::NEG_INFINITY;
    stages.retain(|stage| {
        if stage.temp_c > previous {
            previous = stage.temp_c;
            true
        } else {
            false
        }
    });
    if stages.len() < 3 {
        warnings.push(FieldWarning::new(
            prefix,
            "有效階段少於 3 段，已回退預設曲線",
        ));
        *stages = default_gpu_stages();
    }
    if stages.len() > 8 {
        warnings.push(FieldWarning::new(prefix, "階段超過 8 段，已截斷"));
        stages.truncate(8);
    }
}

fn validate_battery_stages(
    prefix: &str,
    stages: &mut Vec<BatteryStage>,
    warnings: &mut Vec<FieldWarning>,
) {
    for (idx, stage) in stages.iter_mut().enumerate() {
        stage.temp_c = clamp_f64(
            &format!("{prefix}[{idx}].temp_c"),
            stage.temp_c,
            30.0,
            110.0,
            warnings,
        );
        if let Some(ma) = stage.charge_current_ma {
            if !(100..=12_000).contains(&ma) {
                warnings.push(FieldWarning::new(
                    format!("{prefix}[{idx}].charge_current_ma"),
                    "電流上限必須在 100~12000 mA，已改為不限制",
                ));
                stage.charge_current_ma = None;
            }
        }
    }
    stages.sort_by(|a, b| a.temp_c.total_cmp(&b.temp_c));
    let mut previous = f64::NEG_INFINITY;
    stages.retain(|stage| {
        if stage.temp_c > previous {
            previous = stage.temp_c;
            true
        } else {
            false
        }
    });
    if stages.len() < 3 {
        warnings.push(FieldWarning::new(
            prefix,
            "有效階段少於 3 段，已回退預設曲線",
        ));
        *stages = default_battery_stages();
    }
    if stages.len() > 8 {
        warnings.push(FieldWarning::new(prefix, "階段超過 8 段，已截斷"));
        stages.truncate(8);
    }
}

impl Profile {
    /// 由 JSON 值建立並校驗；所有警告都收集起來。
    pub fn from_value(value: &Value) -> (Self, Vec<FieldWarning>) {
        let mut warnings = Vec::new();
        let version = value
            .get("schema_version")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        if version > u64::from(SCHEMA_VERSION) {
            warnings.push(FieldWarning::new(
                "schema_version",
                format!("設定版本 {version} 比程式新，未知欄位將被忽略"),
            ));
        } else if version < u64::from(SCHEMA_VERSION) {
            warnings.push(FieldWarning::new(
                "schema_version",
                format!("設定版本 {version} 已遷移至 {SCHEMA_VERSION}"),
            ));
        }

        let mut profile = Self {
            schema_version: SCHEMA_VERSION,
            updated_ms: value.get("updated_ms").and_then(Value::as_u64).unwrap_or(0),
            ui: section(value, "ui", &mut warnings),
            thermal: section(value, "thermal", &mut warnings),
            failsafe: section(value, "failsafe", &mut warnings),
            curves: section(value, "curves", &mut warnings),
            cpu: section(value, "cpu", &mut warnings),
            gpu: section(value, "gpu", &mut warnings),
            antioverride: section(value, "antioverride", &mut warnings),
            scene: section(value, "scene", &mut warnings),
            affinity: section(value, "affinity", &mut warnings),
            log: section(value, "log", &mut warnings),
            update: section(value, "update", &mut warnings),
            export: section(value, "export", &mut warnings),
            safety: section(value, "safety", &mut warnings),
        };
        warnings.extend(profile.validate());
        (profile, warnings)
    }

    /// 校驗並修正所有欄位；回傳警告（同時把修正寫回 `self`）。
    pub fn validate(&mut self) -> Vec<FieldWarning> {
        let mut warnings = Vec::new();
        self.schema_version = SCHEMA_VERSION;

        // UI
        one_of(
            "ui.lang",
            &mut self.ui.lang,
            &["zh-Hant", "zh-Hans", "en"],
            "zh-Hant",
            &mut warnings,
        );
        one_of(
            "ui.nav_position",
            &mut self.ui.nav_position,
            &["bottom", "top"],
            "bottom",
            &mut warnings,
        );
        one_of(
            "ui.reduce_motion",
            &mut self.ui.reduce_motion,
            &["auto", "on", "off"],
            "auto",
            &mut warnings,
        );
        self.ui.last_page = clamp_u32("ui.last_page", self.ui.last_page, 0, 3, &mut warnings);
        self.ui.poll_interval_ms = clamp_u32(
            "ui.poll_interval_ms",
            self.ui.poll_interval_ms,
            500,
            5000,
            &mut warnings,
        );

        // 溫控
        one_of(
            "thermal.mode",
            &mut self.thermal.mode,
            &["stock", "custom", "bypass"],
            "stock",
            &mut warnings,
        );
        self.thermal.poll_ms = clamp_u32(
            "thermal.poll_ms",
            self.thermal.poll_ms,
            500,
            2000,
            &mut warnings,
        );

        // 熔斷
        one_of(
            "failsafe.tier",
            &mut self.failsafe.tier,
            &["standard", "conservative"],
            "standard",
            &mut warnings,
        );
        self.failsafe.cpu_temp_c = clamp_f64(
            "failsafe.cpu_temp_c",
            self.failsafe.cpu_temp_c,
            85.0,
            95.0,
            &mut warnings,
        );
        self.failsafe.gpu_temp_c = clamp_f64(
            "failsafe.gpu_temp_c",
            self.failsafe.gpu_temp_c,
            85.0,
            95.0,
            &mut warnings,
        );
        self.failsafe.battery_temp_c = clamp_f64(
            "failsafe.battery_temp_c",
            self.failsafe.battery_temp_c,
            43.0,
            48.0,
            &mut warnings,
        );
        self.failsafe.duration_s = clamp_u32(
            "failsafe.duration_s",
            self.failsafe.duration_s,
            3,
            10,
            &mut warnings,
        );
        self.failsafe.safe_freq_pct = clamp_u32(
            "failsafe.safe_freq_pct",
            self.failsafe.safe_freq_pct,
            40,
            80,
            &mut warnings,
        );
        self.failsafe.release_delta_c = clamp_f64(
            "failsafe.release_delta_c",
            self.failsafe.release_delta_c,
            4.0,
            12.0,
            &mut warnings,
        );
        self.failsafe.release_hold_s = clamp_u32(
            "failsafe.release_hold_s",
            self.failsafe.release_hold_s,
            5,
            30,
            &mut warnings,
        );
        self.failsafe.reentry_block_s = clamp_u32(
            "failsafe.reentry_block_s",
            self.failsafe.reentry_block_s,
            30,
            300,
            &mut warnings,
        );
        self.failsafe.escalate_delta_c = clamp_f64(
            "failsafe.escalate_delta_c",
            self.failsafe.escalate_delta_c,
            1.0,
            5.0,
            &mut warnings,
        );
        self.failsafe.escalate_window_s = clamp_u32(
            "failsafe.escalate_window_s",
            self.failsafe.escalate_window_s,
            5,
            30,
            &mut warnings,
        );

        // 曲線
        self.curves.cpu.hysteresis_c = clamp_f64(
            "curves.cpu.hysteresis_c",
            self.curves.cpu.hysteresis_c,
            1.0,
            8.0,
            &mut warnings,
        );
        self.curves.gpu.hysteresis_c = clamp_f64(
            "curves.gpu.hysteresis_c",
            self.curves.gpu.hysteresis_c,
            1.0,
            8.0,
            &mut warnings,
        );
        self.curves.battery.hysteresis_c = clamp_f64(
            "curves.battery.hysteresis_c",
            self.curves.battery.hysteresis_c,
            1.0,
            8.0,
            &mut warnings,
        );
        validate_cpu_stages(
            "curves.cpu.stages",
            &mut self.curves.cpu.stages,
            &mut warnings,
        );
        validate_gpu_stages(
            "curves.gpu.stages",
            &mut self.curves.gpu.stages,
            &mut warnings,
        );
        validate_battery_stages(
            "curves.battery.stages",
            &mut self.curves.battery.stages,
            &mut warnings,
        );

        // CPU / GPU
        validate_clusters("cpu.clusters", &mut self.cpu.clusters, &mut warnings);
        let mut seen_cores = std::collections::BTreeSet::new();
        self.cpu
            .cores
            .retain(|core| core.id <= 63 && seen_cores.insert(core.id));
        validate_freq_option("gpu.min_khz", &mut self.gpu.min_khz, &mut warnings);
        validate_freq_option("gpu.max_khz", &mut self.gpu.max_khz, &mut warnings);
        if let (Some(min), Some(max)) = (self.gpu.min_khz, self.gpu.max_khz) {
            if min > max {
                warnings.push(FieldWarning::new(
                    "gpu.min_khz",
                    "下限大於上限，已把下限調成上限",
                ));
                self.gpu.min_khz = Some(max);
            }
        }
        validate_governor("gpu.governor", &mut self.gpu.governor, &mut warnings);

        // 反覆寫
        self.antioverride.layer1.interval_ms = clamp_u32(
            "antioverride.layer1.interval_ms",
            self.antioverride.layer1.interval_ms,
            100,
            1000,
            &mut warnings,
        );
        self.antioverride.layer1.dim_interval_ms = clamp_u32(
            "antioverride.layer1.dim_interval_ms",
            self.antioverride.layer1.dim_interval_ms,
            500,
            5000,
            &mut warnings,
        );
        self.antioverride.layer1.max_hits_per_10s = clamp_u32(
            "antioverride.layer1.max_hits_per_10s",
            self.antioverride.layer1.max_hits_per_10s,
            10,
            200,
            &mut warnings,
        );
        self.antioverride.layer1.backoff_s = clamp_u32(
            "antioverride.layer1.backoff_s",
            self.antioverride.layer1.backoff_s,
            5,
            300,
            &mut warnings,
        );
        let mut nodes = std::mem::take(&mut self.antioverride.layer3.nodes);
        nodes.retain(|node| {
            if !node.starts_with("/sys/") {
                warnings.push(FieldWarning::new(
                    "antioverride.layer3.nodes",
                    format!("只允許 /sys/ 下的節點，已移除：{node}"),
                ));
                return false;
            }
            true
        });
        nodes.truncate(16);
        self.antioverride.layer3.nodes = nodes;

        // 場景
        self.scene.detect_ms = clamp_u32(
            "scene.detect_ms",
            self.scene.detect_ms,
            300,
            2000,
            &mut warnings,
        );
        self.scene.debounce_ms = clamp_u32(
            "scene.debounce_ms",
            self.scene.debounce_ms,
            300,
            3000,
            &mut warnings,
        );
        let mut ignore = std::mem::take(&mut self.scene.ignore_pkgs);
        ignore.retain(|pkg| validate::pkg(pkg).is_ok());
        ignore.truncate(32);
        self.scene.ignore_pkgs = ignore;
        self.scene.global.pkg = "*".to_string();
        validate_app_rule("scene.global", &mut self.scene.global, &mut warnings);
        let mut rules = std::mem::take(&mut self.scene.rules);
        let mut seen_pkgs = std::collections::BTreeSet::new();
        rules.retain(|rule| {
            if rule.pkg == "*" || validate::pkg(&rule.pkg).is_err() {
                warnings.push(FieldWarning::new(
                    "scene.rules",
                    format!("包名非法，已移除：{}", rule.pkg),
                ));
                return false;
            }
            if !seen_pkgs.insert(rule.pkg.clone()) {
                warnings.push(FieldWarning::new(
                    "scene.rules",
                    format!("包名重複，已移除：{}", rule.pkg),
                ));
                return false;
            }
            true
        });
        for (idx, rule) in rules.iter_mut().enumerate() {
            validate_app_rule(&format!("scene.rules[{idx}]"), rule, &mut warnings);
        }
        rules.truncate(64);
        self.scene.rules = rules;

        // 綁核
        self.affinity.protect_system = true;
        self.affinity.restore_on_leave = true;
        self.affinity.scan_ms = clamp_u32(
            "affinity.scan_ms",
            self.affinity.scan_ms,
            1000,
            5000,
            &mut warnings,
        );
        self.affinity.max_procs = clamp_u32(
            "affinity.max_procs",
            self.affinity.max_procs,
            8,
            256,
            &mut warnings,
        );
        self.affinity.max_threads_per_proc = clamp_u32(
            "affinity.max_threads_per_proc",
            self.affinity.max_threads_per_proc,
            64,
            4096,
            &mut warnings,
        );

        // 日誌
        one_of(
            "log.level",
            &mut self.log.level,
            &["error", "warn", "info", "debug"],
            "info",
            &mut warnings,
        );
        self.log.max_bytes = clamp_u32(
            "log.max_bytes",
            self.log.max_bytes,
            65_536,
            2_097_152,
            &mut warnings,
        );
        self.log.rotate = clamp_u32("log.rotate", self.log.rotate, 1, 5, &mut warnings);

        // 更新
        self.update.interval_hours = clamp_u32(
            "update.interval_hours",
            self.update.interval_hours,
            6,
            168,
            &mut warnings,
        );

        // 匯出
        if validate::abs_path(&self.export.dest).is_err() {
            warnings.push(FieldWarning::new(
                "export.dest",
                format!("目的地不是合法絕對路徑，已回退預設：{}", self.export.dest),
            ));
            self.export.dest = ExportSection::default().dest;
        }
        let mut recent = std::mem::take(&mut self.export.recent);
        recent.retain(|path| validate::abs_path(path).is_ok());
        recent.truncate(5);
        self.export.recent = recent;
        if let Some(hours) = self.export.hours {
            if ![1, 6, 24].contains(&hours) {
                warnings.push(FieldWarning::new(
                    "export.hours",
                    "時間範圍只能是 1 / 6 / 24 小時或全部，已改為全部",
                ));
                self.export.hours = None;
            }
        }

        warnings
    }

    /// 載入 `profile.json`；檔案不存在時回傳預設值（`existed=false`）。
    pub fn load(fs: &dyn Fs, path: &str) -> Result<LoadOutcome<Self>> {
        if !fs.exists(path) {
            return Ok(LoadOutcome {
                value: Self::default(),
                warnings: Vec::new(),
                existed: false,
            });
        }
        let value = json::read_json_value(fs, path)?;
        let (profile, warnings) = Self::from_value(&value);
        Ok(LoadOutcome {
            value: profile,
            warnings,
            existed: true,
        })
    }

    /// 原子寫入 `profile.json`（權限 0600，更新 `updated_ms`）。
    pub fn save(&mut self, fs: &dyn Fs, path: &str) -> Result<()> {
        self.updated_ms = now_ms();
        self.schema_version = SCHEMA_VERSION;
        json::write_json_atomic(fs, path, self)
    }

    /// 具名預設集的儲存（不含 `updated_ms` 語意）。
    pub fn save_preset(&self, fs: &dyn Fs, path: &str) -> Result<()> {
        json::write_json_atomic(fs, path, self)
    }
}

// ── ZoneMap ────────────────────────────────────────────────────────────

/// 溫度分類規則。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoneRule {
    /// 類別（`cpu_little`…）。
    pub category: String,
    /// 比對 type 的樣式（RE2 子集，first-match-wins）。
    pub regex: String,
}

impl Default for ZoneRule {
    fn default() -> Self {
        Self {
            category: "other".to_string(),
            regex: String::new(),
        }
    }
}

/// 單位覆寫。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnitOverride {
    /// 比對 type 的樣式。
    pub pattern: String,
    /// `millicelsius` / `decicelsius` / `celsius`。
    pub unit: String,
}

impl Default for UnitOverride {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            unit: "millicelsius".to_string(),
        }
    }
}

/// 小米 `thermal_message` 場景值（社群經驗值，預設空）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThermalPreset {
    /// 寫入值。
    pub value: i32,
    /// 顯示名稱。
    pub label: String,
    /// 備註（例如「社群經驗值，需自行確認」）。
    pub note: String,
}

/// 溫度分類與單位對照（`config/zone_map.json`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoneMap {
    /// 結構版本。
    pub schema_version: u32,
    /// 分類規則（順序即優先序）。
    pub rules: Vec<ZoneRule>,
    /// 單位覆寫。
    pub unit_overrides: Vec<UnitOverride>,
    /// 忽略的 zone。
    pub excluded_zones: Vec<String>,
    /// thermal_message 預設值。
    pub thermal_message_presets: Vec<ThermalPreset>,
}

/// 合法的溫度類別（與契約 §4.1 一致）。
pub const ZONE_CATEGORIES: [&str; 12] = [
    "cpu_little",
    "cpu_mid",
    "cpu_big",
    "cpu_prime",
    "dsu",
    "gpu",
    "battery",
    "skin",
    "quiet",
    "xo",
    "modem",
    "other",
];

impl Default for ZoneMap {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            rules: default_zone_rules(),
            unit_overrides: vec![UnitOverride {
                pattern: "(?i)^battery$".to_string(),
                unit: "decicelsius".to_string(),
            }],
            excluded_zones: Vec::new(),
            thermal_message_presets: Vec::new(),
        }
    }
}

fn default_zone_rules() -> Vec<ZoneRule> {
    let entries: [(&str, &str); 11] = [
        ("battery", "(?i)^(battery|batt|bcl)"),
        ("gpu", "(?i)(gpu|kgsl|gpufreq)"),
        ("dsu", "(?i)(dsu|soc_dsu)"),
        ("cpu_prime", "(?i)(prime|super|cpuss-?[3-9]|cluster-?3)"),
        ("cpu_big", "(?i)(big|gold|cluster-?2)"),
        ("cpu_mid", "(?i)(mid|silver|cluster-?1)"),
        ("cpu_little", "(?i)(little|cpu-?[0-3]|cluster-?0|soc_therm)"),
        ("skin", "(?i)(skin|case|shell|back_cover)"),
        ("quiet", "(?i)(quiet|wifi|gpu_quiet)"),
        ("xo", "(?i)(xo|pmic|pa_therm)"),
        ("modem", "(?i)(modem|mdm|nr_therm|cp_therm)"),
    ];
    entries
        .into_iter()
        .map(|(category, regex)| ZoneRule {
            category: category.to_string(),
            regex: regex.to_string(),
        })
        .collect()
}

impl ZoneMap {
    /// 由 JSON 值建立並校驗。
    pub fn from_value(value: &Value) -> (Self, Vec<FieldWarning>) {
        let mut warnings = Vec::new();
        let mut map: Self = serde_json::from_value(value.clone()).unwrap_or_else(|err| {
            warnings.push(FieldWarning::new(
                "zone_map",
                format!("解析失敗，已整份回退預設：{err}"),
            ));
            Self::default()
        });
        map.schema_version = SCHEMA_VERSION;
        map.rules.retain(|rule| {
            let ok = ZONE_CATEGORIES.contains(&rule.category.as_str())
                && !rule.regex.is_empty()
                && rule.regex.len() <= 128;
            if !ok {
                warnings.push(FieldWarning::new(
                    "rules",
                    format!("分類規則不合法，已移除：{:?}", rule.category),
                ));
            }
            ok
        });
        map.unit_overrides.retain(|item| {
            let ok = !item.pattern.is_empty()
                && crate::util::units::TempUnit::parse(&item.unit).is_some();
            if !ok {
                warnings.push(FieldWarning::new(
                    "unit_overrides",
                    format!("單位覆寫不合法，已移除：{:?}", item.unit),
                ));
            }
            ok
        });
        map.thermal_message_presets.truncate(16);
        (map, warnings)
    }

    /// 載入 `zone_map.json`；不存在時回預設。
    pub fn load(fs: &dyn Fs, path: &str) -> Result<LoadOutcome<Self>> {
        if !fs.exists(path) {
            return Ok(LoadOutcome {
                value: Self::default(),
                warnings: Vec::new(),
                existed: false,
            });
        }
        let value = json::read_json_value(fs, path)?;
        let (map, warnings) = Self::from_value(&value);
        Ok(LoadOutcome {
            value: map,
            warnings,
            existed: true,
        })
    }

    /// 原子寫入（權限 0600）。
    pub fn save(&self, fs: &dyn Fs, path: &str) -> Result<()> {
        json::write_json_atomic(fs, path, self)
    }
}

/// 保證設定目錄存在（權限 0700）。
pub fn ensure_data_dirs(fs: &dyn Fs) -> Result<()> {
    for dir in [
        paths::DATA_DIR.to_string(),
        format!("{}/config", paths::DATA_DIR),
        format!("{}/state", paths::DATA_DIR),
        format!("{}/run", paths::DATA_DIR),
        format!("{}/logs", paths::DATA_DIR),
        format!("{}/exports", paths::DATA_DIR),
        format!("{}/update", paths::DATA_DIR),
    ] {
        fs.mkdir_all(&dir, 0o700)?;
    }
    Ok(())
}

/// 將設定序列化為 JSON 值（測試與匯出用）。
pub fn to_value<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value)
        .map_err(|err| Error::new(ErrorCode::Internal, format!("序列化失敗：{err}")))
}

/// 極簡樣式比對（RE2 子集）：只實作 `zone_map.json` 會用到的語法。
///
/// 支援：`(?i)` 前綴、`^`/`$` 錨點、`.`、字元類別 `[a-z0-9]`（含 `^` 否定與範圍）、
/// 分組 `(...)`、交替 `|`、量詞 `*` `+` `?`、反斜線跳脫。
/// 不支援：回溯參照、`{n,m}`、lookaround——這些在設定檔中一律視為無效樣式
/// （比對失敗而不是 panic）。
pub(crate) mod pattern {
    #[derive(Debug, Clone)]
    enum Node {
        Char(char),
        Any,
        Class {
            ranges: Vec<(char, char)>,
            negated: bool,
        },
        Alt(Vec<Vec<Atom>>),
    }

    #[derive(Debug, Clone)]
    struct Atom {
        node: Node,
        min: usize,
        max: Option<usize>,
    }

    #[derive(Debug, Clone)]
    struct Parsed {
        anchored_start: bool,
        anchored_end: bool,
        ci: bool,
        alt: Vec<Vec<Atom>>,
    }

    /// 比對樣式是否符合文字；樣式無效時回 `false`。
    pub(crate) fn matches(pattern: &str, text: &str) -> bool {
        let Some(parsed) = parse(pattern) else {
            return false;
        };
        let mut chars: Vec<char> = text.chars().collect();
        if parsed.ci {
            for ch in chars.iter_mut() {
                *ch = ch.to_ascii_lowercase();
            }
        }
        let starts: Vec<usize> = if parsed.anchored_start {
            vec![0]
        } else {
            (0..=chars.len()).collect()
        };
        for start in starts {
            for sequence in &parsed.alt {
                if let Some(end) = match_seq(sequence, &chars, start) {
                    if !parsed.anchored_end || end == chars.len() {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn parse(pattern: &str) -> Option<Parsed> {
        let mut ci = false;
        let mut rest = pattern;
        if let Some(stripped) = rest.strip_prefix("(?i)") {
            ci = true;
            rest = stripped;
        }
        let mut chars: Vec<char> = rest.chars().collect();
        if ci {
            for ch in chars.iter_mut() {
                *ch = ch.to_ascii_lowercase();
            }
        }
        let anchored_start = chars.first() == Some(&'^');
        if anchored_start {
            chars.remove(0);
        }
        let anchored_end = chars.last() == Some(&'$');
        if anchored_end {
            chars.pop();
        }
        let mut index = 0usize;
        let alt = parse_alternation(&chars, &mut index)?;
        if index != chars.len() {
            return None;
        }
        Some(Parsed {
            anchored_start,
            anchored_end,
            ci,
            alt,
        })
    }

    fn parse_alternation(chars: &[char], index: &mut usize) -> Option<Vec<Vec<Atom>>> {
        let mut branches = vec![parse_sequence(chars, index)?];
        while chars.get(*index) == Some(&'|') {
            *index += 1;
            branches.push(parse_sequence(chars, index)?);
        }
        Some(branches)
    }

    fn parse_sequence(chars: &[char], index: &mut usize) -> Option<Vec<Atom>> {
        let mut atoms = Vec::new();
        while let Some(&ch) = chars.get(*index) {
            if ch == '|' || ch == ')' {
                break;
            }
            let mut atom = parse_atom(chars, index)?;
            match chars.get(*index) {
                Some('*') => {
                    atom.min = 0;
                    atom.max = None;
                    *index += 1;
                }
                Some('+') => {
                    atom.min = 1;
                    atom.max = None;
                    *index += 1;
                }
                Some('?') => {
                    atom.min = 0;
                    atom.max = Some(1);
                    *index += 1;
                }
                _ => {}
            }
            atoms.push(atom);
        }
        Some(atoms)
    }

    fn parse_atom(chars: &[char], index: &mut usize) -> Option<Atom> {
        let ch = *chars.get(*index)?;
        *index += 1;
        let node = match ch {
            '(' => {
                let inner = parse_alternation(chars, index)?;
                if chars.get(*index) != Some(&')') {
                    return None;
                }
                *index += 1;
                Node::Alt(inner)
            }
            '[' => parse_class(chars, index)?,
            '.' => Node::Any,
            '\\' => {
                let escaped = *chars.get(*index)?;
                *index += 1;
                Node::Char(escaped)
            }
            _ => Node::Char(ch),
        };
        Some(Atom {
            node,
            min: 1,
            max: Some(1),
        })
    }

    fn parse_class(chars: &[char], index: &mut usize) -> Option<Node> {
        let negated = chars.get(*index) == Some(&'^');
        if negated {
            *index += 1;
        }
        let mut ranges: Vec<(char, char)> = Vec::new();
        let mut closed = false;
        while let Some(&ch) = chars.get(*index) {
            if ch == ']' {
                *index += 1;
                closed = true;
                break;
            }
            let start = if ch == '\\' {
                *index += 1;
                *chars.get(*index)?
            } else {
                ch
            };
            *index += 1;
            if chars.get(*index) == Some(&'-') && chars.get(*index + 1).is_some_and(|c| *c != ']') {
                *index += 1;
                let end = *chars.get(*index)?;
                *index += 1;
                ranges.push((start, end));
            } else {
                ranges.push((start, start));
            }
        }
        if !closed {
            return None;
        }
        Some(Node::Class { ranges, negated })
    }

    fn match_seq(sequence: &[Atom], text: &[char], pos: usize) -> Option<usize> {
        let Some(atom) = sequence.first() else {
            return Some(pos);
        };
        let rest = &sequence[1..];
        let limit = atom.max.unwrap_or(text.len() + 1).min(text.len() + 1);
        let mut positions = vec![pos];
        let mut cursor = pos;
        for _ in 0..limit {
            match match_node(&atom.node, text, cursor) {
                Some(next) => {
                    cursor = next;
                    positions.push(cursor);
                }
                None => break,
            }
        }
        for count in (atom.min..positions.len()).rev() {
            if let Some(end) = match_seq(rest, text, positions[count]) {
                return Some(end);
            }
        }
        None
    }

    fn match_node(node: &Node, text: &[char], pos: usize) -> Option<usize> {
        match node {
            Node::Char(expected) => {
                let actual = text.get(pos)?;
                (*actual == *expected).then_some(pos + 1)
            }
            Node::Any => text.get(pos).map(|_| pos + 1),
            Node::Class { ranges, negated } => {
                let actual = *text.get(pos)?;
                let hit = ranges
                    .iter()
                    .any(|(start, end)| actual >= *start && actual <= *end);
                (hit != *negated).then_some(pos + 1)
            }
            Node::Alt(branches) => {
                for branch in branches {
                    if let Some(end) = match_seq(branch, text, pos) {
                        return Some(end);
                    }
                }
                None
            }
        }
    }
}

impl ZoneMap {
    /// 依規則順序分類 zone type（first-match-wins），未命中回 `other`。
    pub fn classify(&self, zone_type: &str) -> &str {
        for rule in &self.rules {
            if pattern::matches(&rule.regex, zone_type) {
                return rule.category.as_str();
            }
        }
        "other"
    }

    /// 取得 zone type 的單位覆寫（若有）。
    pub fn unit_for(&self, zone_type: &str) -> Option<crate::util::units::TempUnit> {
        for item in &self.unit_overrides {
            if pattern::matches(&item.pattern, zone_type) {
                return crate::util::units::TempUnit::parse(&item.unit);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::fs_abstraction::MemoryFs;

    fn ok<T>(result: Result<T>) -> T {
        match result {
            Ok(value) => value,
            Err(err) => panic!("預期成功：{err}"),
        }
    }

    #[test]
    fn default_profile_matches_contract_examples() {
        let profile = Profile::default();
        assert_eq!(profile.schema_version, 2);
        assert_eq!(profile.ui.lang, "zh-Hant");
        assert_eq!(profile.failsafe.cpu_temp_c, 92.0);
        assert_eq!(profile.curves.cpu.stages.len(), 4);
        assert_eq!(profile.curves.cpu.stages[1].freq_cap_pct, 85);
        assert_eq!(profile.curves.gpu.stages.len(), 3);
        assert_eq!(
            profile.curves.battery.stages[2].charge_current_ma,
            Some(1_500)
        );
        assert_eq!(profile.scene.ignore_pkgs.join(","), "com.android.systemui");
        assert_eq!(profile.export.dest, "/sdcard/Download/HyperThermal/");
    }

    #[test]
    fn profile_roundtrip_through_json() {
        let profile = Profile::default();
        let value = match serde_json::to_value(&profile) {
            Ok(v) => v,
            Err(err) => panic!("序列化失敗：{err}"),
        };
        let (loaded, warnings) = Profile::from_value(&value);
        assert!(warnings.is_empty(), "預設值不應產生警告：{warnings:?}");
        assert_eq!(loaded, profile);
    }

    #[test]
    fn invalid_values_are_clamped_with_warnings() {
        let value = serde_json::json!({
            "schema_version": 2,
            "failsafe": {"cpu_temp_c": 200.0, "duration_s": 99, "tier": "extreme"},
            "ui": {"last_page": 9, "lang": "klingon"}
        });
        let (profile, warnings) = Profile::from_value(&value);
        assert_eq!(profile.failsafe.cpu_temp_c, 95.0);
        assert_eq!(profile.failsafe.duration_s, 10);
        assert_eq!(profile.failsafe.tier, "standard");
        assert_eq!(profile.ui.last_page, 3);
        assert_eq!(profile.ui.lang, "zh-Hant");
        assert!(warnings.len() >= 5);
    }

    #[test]
    fn broken_section_falls_back_without_losing_others() {
        let value = serde_json::json!({
            "schema_version": 2,
            "failsafe": "this-should-be-an-object",
            "ui": {"poll_interval_ms": 1200}
        });
        let (profile, warnings) = Profile::from_value(&value);
        assert_eq!(profile.ui.poll_interval_ms, 1200);
        assert_eq!(profile.failsafe.cpu_temp_c, 92.0);
        assert!(warnings.iter().any(|w| w.field == "failsafe"));
    }

    #[test]
    fn curve_stages_are_sorted_and_deduped() {
        let value = serde_json::json!({
            "curves": {"cpu": {"stages": [
                {"temp_c": 70.0, "freq_cap_pct": 60},
                {"temp_c": 50.0, "freq_cap_pct": 90},
                {"temp_c": 50.0, "freq_cap_pct": 80},
                {"temp_c": 60.0, "freq_cap_pct": 70}
            ]}}
        });
        let (profile, _) = Profile::from_value(&value);
        let stages = &profile.curves.cpu.stages;
        assert_eq!(stages.len(), 3);
        assert!(stages[0].temp_c < stages[1].temp_c);
        assert!(stages[1].temp_c < stages[2].temp_c);
    }

    #[test]
    fn rules_with_bad_packages_are_dropped() {
        let value = serde_json::json!({
            "scene": {"rules": [
                {"pkg": "com.example.game"},
                {"pkg": "bad pkg"},
                {"pkg": "com.example.game"}
            ]}
        });
        let (profile, warnings) = Profile::from_value(&value);
        assert_eq!(profile.scene.rules.len(), 1);
        assert!(warnings.iter().any(|w| w.field == "scene.rules"));
    }

    #[test]
    fn save_and_load_profile() {
        let fs = MemoryFs::new();
        ok(ensure_data_dirs(&fs));
        let path = paths::profile();
        let mut profile = Profile {
            thermal: ThermalSection {
                mode: "custom".to_string(),
                ..ThermalSection::default()
            },
            ..Profile::default()
        };
        ok(profile.save(&fs, &path));
        let loaded = ok(Profile::load(&fs, &path));
        assert!(loaded.existed);
        assert_eq!(loaded.value.thermal.mode, "custom");
        assert!(loaded.value.updated_ms > 0);
        // 缺失時回預設且 existed=false。
        let missing = ok(Profile::load(
            &fs,
            "/data/adb/hyper_core_tuner/config/none.json",
        ));
        assert!(!missing.existed);
        assert_eq!(missing.value, Profile::default());
    }

    #[test]
    fn zone_map_defaults_and_pruning() {
        let map = ZoneMap::default();
        assert_eq!(map.rules.len(), 11);
        assert_eq!(map.rules[0].category, "battery");
        assert_eq!(map.unit_overrides.len(), 1);

        let value = serde_json::json!({
            "rules": [
                {"category": "bogus", "regex": "x"},
                {"category": "gpu", "regex": ""}
            ],
            "unit_overrides": [{"pattern": "x", "unit": "kelvin"}]
        });
        let (pruned, warnings) = ZoneMap::from_value(&value);
        assert!(pruned.rules.is_empty());
        assert!(pruned.unit_overrides.is_empty());
        assert_eq!(warnings.len(), 3);
    }

    #[test]
    fn zone_classification_matches_default_rules() {
        let map = ZoneMap::default();
        assert_eq!(map.classify("battery"), "battery");
        assert_eq!(map.classify("gpuss-0-usr"), "gpu");
        assert_eq!(map.classify("GPU"), "gpu");
        assert_eq!(map.classify("cpu-0-0-usr"), "cpu_little");
        assert_eq!(map.classify("pa_therm0"), "xo");
        assert_eq!(map.classify("mdm-0-usr"), "modem");
        assert_eq!(map.classify("skin-therm"), "skin");
        assert_eq!(map.classify("quiet_therm"), "quiet");
        assert_eq!(map.classify("unknown_sensor"), "other");
        // `^` 錨點必須生效：mybattery 不應被當成 battery。
        assert_eq!(map.classify("mybattery"), "other");
        assert_eq!(map.classify("battery_therm"), "battery");
    }

    #[test]
    fn zone_classification_is_first_match_wins() {
        let map = ZoneMap {
            rules: vec![
                ZoneRule {
                    category: "cpu_big".to_string(),
                    regex: "(?i)cpu".to_string(),
                },
                ZoneRule {
                    category: "cpu_little".to_string(),
                    regex: "(?i)cpu".to_string(),
                },
            ],
            ..ZoneMap::default()
        };
        assert_eq!(map.classify("cpu-7"), "cpu_big");
    }

    #[test]
    fn pattern_supports_anchors_classes_and_alternation() {
        assert!(pattern::matches("(?i)^(battery|batt)", "Battery"));
        assert!(!pattern::matches("(?i)^(battery|batt)", "mybattery"));
        assert!(pattern::matches("cpu-?[0-3]", "cpu-2"));
        assert!(!pattern::matches("cpu-?[0-3]", "cpu-7"));
        assert!(pattern::matches("[^0-9]", "x"));
        assert!(!pattern::matches("[^0-9]", "5"));
        assert!(pattern::matches("therm$", "skin_therm"));
        assert!(!pattern::matches("therm$", "therm_skin"));
        // 無效樣式不 panic，只回 false。
        assert!(!pattern::matches("(unclosed", "x"));
        assert!(!pattern::matches("[unclosed", "x"));
    }

    #[test]
    fn unit_override_uses_patterns() {
        let map = ZoneMap::default();
        assert_eq!(
            map.unit_for("battery"),
            Some(crate::util::units::TempUnit::DeciCelsius)
        );
        assert_eq!(map.unit_for("battery_temp"), None);
        assert_eq!(map.unit_for("gpuss-0"), None);
    }

    #[test]
    fn paths_are_outside_module_dir() {
        assert!(paths::profile().starts_with("/data/adb/hyper_core_tuner/"));
        assert!(!paths::profile().starts_with("/data/adb/modules/"));
        assert_eq!(
            paths::socket(),
            "/data/adb/hyper_core_tuner/run/tunerd.sock"
        );
    }
}
