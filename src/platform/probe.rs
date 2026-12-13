//! 能力探測（`probe`）：把「這台手機到底有什麼」變成一份可回報的 JSON。
//!
//! 契約 §8.3 的 `CapabilityReport` 是 Phase B 之後所有平台程式碼的輸入。
//! 本模組只做**讀取與推導**，預設不寫任何節點；唯一的例外是 `probe_deep`
//! （手動觸發）會對少數節點做「讀原值→寫回原值→讀取驗證」，且寫回的值與原本相同。
//!
//! 任何單一節點缺失都只影響該欄位，不讓整個 probe 失敗。這是刻意的：
//! 使用者的回報越完整，後續平台修正就越準確。

use std::collections::BTreeMap;

use serde::Serialize;

use crate::config::ZoneMap;
use crate::platform::mediatek::MediatekGpu;
use crate::platform::qualcomm::{self, QualcommGpu};
use crate::platform::{
    root_provider, selinux_mode, Cluster, CpusetPaths, DevfreqGpu, GpuBackend, NoGpu, Platform,
    PlatformKind, ScreenKind, ScreenSource, SocInfo, ThermalMessage,
};
use crate::service::ctl::{self, PropCache, PropRunner};
use crate::util::fs_abstraction::Fs;
use crate::util::mount;
use crate::util::sysfs::{self, SnapshotSink, WriteOptions};
use crate::util::time::{mono_ms, now_ms};
use crate::util::units::{self, TempUnit, ZoneKind};
use crate::util::Result;

/// 溫控節點根目錄。
pub const THERMAL_ROOT: &str = "/sys/class/thermal";
/// 電池節點目錄。
pub const BATTERY_ROOT: &str = "/sys/class/power_supply/battery";
/// 小米溫控訊息節點。
pub const THERMAL_MESSAGE: &str = "/sys/class/thermal/thermal_message";

/// 叢集探測結果。
#[derive(Debug, Clone, Serialize)]
pub struct ClusterReport {
    /// policy 編號。
    pub policy: u32,
    /// 成員 CPU。
    pub cpus: Vec<u32>,
    /// policy 目錄是否存在。
    pub present: bool,
    /// 下限（kHz）。
    pub min_khz: Option<u32>,
    /// 上限（kHz）。
    pub max_khz: Option<u32>,
    /// 目前頻率（kHz）。
    pub cur_khz: Option<u32>,
    /// 調速器。
    pub governor: String,
    /// 可用調速器。
    pub governors: Vec<String>,
    /// 可用頻點（kHz）。
    pub freqs_khz: Vec<u32>,
    /// 頻點數量。
    pub freq_count: usize,
    /// 備註。
    pub notes: Vec<String>,
}

/// 單核探測結果。
#[derive(Debug, Clone, Serialize)]
pub struct CoreReport {
    /// CPU 編號。
    pub id: u32,
    /// 目錄是否存在。
    pub present: bool,
    /// 是否在線。
    pub online: bool,
}

/// CPU 區塊。
#[derive(Debug, Clone, Serialize)]
pub struct CpuReport {
    /// CPU 數量。
    pub nr_cpus: usize,
    /// 叢集。
    pub clusters: Vec<ClusterReport>,
    /// 單核。
    pub cores: Vec<CoreReport>,
}

/// GPU 區塊。
#[derive(Debug, Clone, Serialize)]
pub struct GpuReport {
    /// 是否可用。
    pub available: bool,
    /// 後端名稱。
    pub backend: String,
    /// 不可用原因。
    pub reason: Option<String>,
    /// 可用頻點（kHz）。
    pub freqs_khz: Vec<u32>,
    /// 目前頻率。
    pub cur_khz: u32,
    /// 調速器。
    pub governor: String,
    /// 是否支援負載。
    pub load_supported: bool,
    /// 相關節點（名稱 → 路徑）。
    pub nodes: BTreeMap<String, String>,
}

/// 單一 thermal zone。
#[derive(Debug, Clone, Serialize)]
pub struct ZoneReport {
    /// zone 編號。
    pub id: String,
    /// 原始 type。
    #[serde(rename = "type")]
    pub zone_type: String,
    /// 分類。
    pub category: String,
    /// 溫度（°C）。
    pub temp_c: f64,
    /// 判定出的單位。
    pub unit_detected: String,
    /// 原始讀值。
    pub raw: i64,
    /// 是否可讀。
    pub temp_readable: bool,
    /// `mode` 是否看起來可寫。
    pub mode_writable: bool,
    /// `policy` 是否看起來可寫。
    pub policy_writable: bool,
}

/// 小米 `thermal_message` 報告。
#[derive(Debug, Clone, Serialize)]
pub struct ThermalMessageReport {
    /// 是否存在。
    pub present: bool,
    /// `sconfig` 路徑。
    pub path: String,
    /// 目前值。
    pub current: Option<i64>,
    /// 是否看起來可寫。
    pub sconfig_writable: bool,
    /// 使用者在 `zone_map` 提供的候選值。
    pub values: Vec<i32>,
}

/// 溫度區塊。
#[derive(Debug, Clone, Serialize)]
pub struct ThermalReport {
    /// zone 數量。
    pub zone_count: usize,
    /// zones。
    pub zones: Vec<ZoneReport>,
    /// 小米節點。
    pub thermal_message: ThermalMessageReport,
}

/// 電池區塊。
#[derive(Debug, Clone, Serialize)]
pub struct BatteryReport {
    /// 是否存在。
    pub present: bool,
    /// 節點目錄。
    pub path: String,
    /// 溫度（°C）。
    pub temp_c: Option<f64>,
    /// 判定出的單位。
    pub unit_detected: String,
    /// 電流（mA）。
    pub current_ma: Option<i32>,
    /// 電壓（mV）。
    pub voltage_mv: Option<i32>,
    /// 狀態。
    pub status: String,
    /// 電量（%）。
    pub capacity_pct: Option<f64>,
    /// 充電電流上限（mA）。
    pub charge_current_max_ma: Option<i32>,
    /// 充電電流上限是否看起來可寫。
    pub charge_current_writable: bool,
}

/// 螢幕區塊。
#[derive(Debug, Clone, Serialize)]
pub struct ScreenReport {
    /// 偵測方式。
    pub detect: String,
    /// 節點路徑。
    pub path: Option<String>,
    /// 目前是否亮屏。
    pub on: bool,
}

/// cpuset 區塊。
#[derive(Debug, Clone, Serialize)]
pub struct CpusetReport {
    /// top-app 的 procs 路徑。
    pub top_app_path: Option<String>,
    /// 是否存在。
    pub exists: bool,
    /// cgroup 版本。
    pub cgroup_version: u32,
    /// 是否可讀 oom_score_adj。
    pub oom_adj_readable: bool,
}

/// 服務區塊。
#[derive(Debug, Clone, Serialize)]
pub struct ServicesReport {
    /// 正在運行的溫控服務。
    pub running: Vec<String>,
    /// 已知的溫控服務。
    pub known_thermal: Vec<String>,
    /// 是否可控制。
    pub can_ctl_stop: bool,
    /// 掃描備註。
    pub scanning_notes: Vec<String>,
}

/// 單一節點探測結果。
#[derive(Debug, Clone, Serialize)]
pub struct NodeReport {
    /// 路徑。
    pub path: String,
    /// 用途。
    pub purpose: String,
    /// 是否存在。
    pub exists: bool,
    /// 是否可讀。
    pub readable: bool,
    /// 是否可寫（權限位或深層測試結果）。
    pub writable: bool,
    /// 目前原始值。
    pub raw: Option<String>,
    /// 單位猜測。
    pub unit_guess: String,
    /// 可信度（`確定` / `常見` / `待驗證`）。
    pub confidence: String,
    /// 備註。
    pub note: String,
}

/// 完整能力報告（契約 §8.3）。
#[derive(Debug, Clone, Serialize)]
pub struct CapabilityReport {
    /// 產生時間。
    pub generated_ms: u64,
    /// `shallow` / `deep`。
    pub probe_mode: String,
    /// 耗時。
    pub duration_ms: u64,
    /// SoC 分類。
    pub kind: PlatformKind,
    /// 裝置資訊。
    pub platform: SocInfo,
    /// CPU。
    pub cpu: CpuReport,
    /// GPU。
    pub gpu: GpuReport,
    /// 溫度。
    pub thermal: ThermalReport,
    /// 電池。
    pub battery: BatteryReport,
    /// 螢幕。
    pub screen: ScreenReport,
    /// cpuset。
    pub cpuset: CpusetReport,
    /// 服務。
    pub services: ServicesReport,
    /// 關鍵節點。
    pub nodes: Vec<NodeReport>,
    /// 警告。
    pub warnings: Vec<String>,
}

// ── 偵測 ────────────────────────────────────────────────────────────────

fn prop(cache: &mut PropCache, props: &mut dyn PropRunner, key: &str) -> String {
    cache.get(props, key).unwrap_or_default()
}

fn read_soc_info(fs: &dyn Fs, props: &mut dyn PropRunner) -> SocInfo {
    let mut cache = PropCache::new();
    let sdk = prop(&mut cache, props, "ro.build.version.sdk")
        .parse::<u32>()
        .unwrap_or(0);
    let mut hyperos = prop(&mut cache, props, "ro.mi.os.version.name");
    if hyperos.is_empty() {
        hyperos = prop(&mut cache, props, "ro.miui.ui.version.name");
    }
    SocInfo {
        soc_manufacturer: prop(&mut cache, props, "ro.soc.manufacturer"),
        board_platform: prop(&mut cache, props, "ro.board.platform"),
        hardware: prop(&mut cache, props, "ro.hardware"),
        device_model: prop(&mut cache, props, "ro.product.model"),
        device_code: prop(&mut cache, props, "ro.product.device"),
        kernel_release: fs
            .read_to_string("/proc/version")
            .map(|text| text.trim().to_string())
            .unwrap_or_default(),
        android_sdk: sdk,
        android_release: prop(&mut cache, props, "ro.build.version.release"),
        hyperos_version: hyperos,
        selinux_mode: selinux_mode(fs),
        mount_ns_global: mount::is_global_mount_ns(),
        root_provider: root_provider(fs),
        fingerprint: prop(&mut cache, props, "ro.build.fingerprint"),
    }
}

/// 由 SoC 字串判定平台（多來源交叉驗證，避免單一屬性缺失就判錯）。
pub fn classify_kind(soc: &SocInfo) -> PlatformKind {
    let haystack = format!(
        "{} {} {}",
        soc.soc_manufacturer, soc.board_platform, soc.hardware
    )
    .to_ascii_lowercase();
    if haystack.contains("qualcomm") || haystack.contains("qcom") {
        return PlatformKind::Qualcomm;
    }
    if haystack.contains("mediatek") || haystack.contains("mtk") {
        return PlatformKind::Mediatek;
    }
    // 平台代號：高通 sm8xxx/msm，聯發科 mt6xxx/mt8xxx。
    let board = soc.board_platform.to_ascii_lowercase();
    if board.starts_with("sm") || board.starts_with("msm") || board.starts_with("qcom") {
        return PlatformKind::Qualcomm;
    }
    if board.starts_with("mt") {
        return PlatformKind::Mediatek;
    }
    PlatformKind::Unknown
}

fn policy_from_name(name: &str) -> Option<u32> {
    name.strip_prefix("policy")?.parse::<u32>().ok()
}

fn parse_u32_list(tokens: &[String]) -> Vec<u32> {
    tokens
        .iter()
        .filter_map(|token| token.parse::<u32>().ok())
        .collect()
}

/// 由 `related_cpus` 推導叢集（禁止硬編碼）。
pub fn detect_clusters(fs: &dyn Fs) -> Vec<Cluster> {
    let mut policies: Vec<u32> = match fs.read_dir("/sys/devices/system/cpu/cpufreq") {
        Ok(entries) => entries
            .iter()
            .filter(|entry| !entry.name.starts_with('.'))
            .filter_map(|entry| policy_from_name(&entry.name))
            .collect(),
        Err(_) => Vec::new(),
    };
    policies.sort_unstable();
    let mut clusters = Vec::new();
    for policy in policies {
        let base = format!("/sys/devices/system/cpu/cpufreq/policy{policy}");
        let mut cpus = Vec::new();
        if let Ok(tokens) = sysfs::read_tokens(fs, &format!("{base}/related_cpus")) {
            cpus = parse_u32_list(&tokens);
        }
        if cpus.is_empty() {
            if let Ok(tokens) = sysfs::read_tokens(fs, &format!("{base}/affected_cpus")) {
                cpus = parse_u32_list(&tokens);
            }
        }
        if cpus.is_empty() {
            // 最後手段：至少保留 policy 自身，避免整個叢集消失。
            cpus = vec![policy];
        }
        clusters.push(Cluster { policy, cpus });
    }
    clusters
}

fn find_devfreq_gpu(fs: &dyn Fs) -> Option<String> {
    let entries = fs.read_dir("/sys/class/devfreq").ok()?;
    entries
        .iter()
        .find(|entry| {
            let name = entry.name.to_ascii_lowercase();
            name.contains("gpu") || name.contains("kgsl") || name.contains("mali")
        })
        .map(|entry| entry.path.clone())
}

fn detect_gpu(fs: &dyn Fs) -> Box<dyn GpuBackend> {
    if QualcommGpu::detect(fs) {
        return Box::new(QualcommGpu::new());
    }
    if let Some(root) = find_devfreq_gpu(fs) {
        return Box::new(DevfreqGpu::new(root));
    }
    if let Some(gpu) = MediatekGpu::detect(fs) {
        return Box::new(gpu);
    }
    Box::new(NoGpu::new("未偵測到 kgsl / devfreq / MTK GPU 節點"))
}

fn detect_screen(fs: &dyn Fs) -> ScreenSource {
    if let Ok(entries) = fs.read_dir("/sys/class/backlight") {
        if let Some(entry) = entries.iter().find(|item| !item.name.starts_with('.')) {
            let path = format!("{}/brightness", entry.path);
            if fs.exists(&path) {
                return ScreenSource {
                    kind: ScreenKind::Backlight,
                    path: Some(path),
                };
            }
        }
    }
    let leds = "/sys/class/leds/lcd-backlight/brightness";
    if fs.exists(leds) {
        return ScreenSource {
            kind: ScreenKind::Leds,
            path: Some(leds.to_string()),
        };
    }
    let fb = "/sys/class/graphics/fb0/blank";
    if fs.exists(fb) {
        return ScreenSource {
            kind: ScreenKind::FbBlank,
            path: Some(fb.to_string()),
        };
    }
    ScreenSource {
        kind: ScreenKind::FallbackAlwaysOn,
        path: None,
    }
}

fn detect_thermal_message(fs: &dyn Fs) -> ThermalMessage {
    let path = format!("{THERMAL_MESSAGE}/sconfig");
    let present = fs.exists(&path);
    let writable = fs
        .metadata(&path)
        .map(|meta| !meta.is_dir && (meta.mode & 0o222) != 0)
        .unwrap_or(false);
    ThermalMessage {
        present,
        path,
        sconfig_writable: writable,
    }
}

fn detect_cpuset(fs: &dyn Fs) -> CpusetPaths {
    let candidates: [(&str, u32); 3] = [
        ("/dev/cpuset/top-app/cgroup.procs", 1),
        ("/dev/cpuset/foreground/cgroup.procs", 1),
        ("/sys/fs/cgroup/top-app/cgroup.procs", 2),
    ];
    let mut paths = CpusetPaths::default();
    for (path, version) in candidates {
        if fs.exists(path) {
            if paths.top_app.is_none() && path.contains("top-app") {
                paths.top_app = Some(path.to_string());
                paths.version = version;
            } else if paths.foreground.is_none() && path.contains("foreground") {
                paths.foreground = Some(path.to_string());
            }
        }
    }
    if paths.version == 0 && paths.foreground.is_some() {
        paths.version = 1;
    }
    paths
}

/// 建立 [`Platform`]（daemon 啟動時呼叫一次）。
pub fn probe_platform(fs: &dyn Fs, props: &mut dyn PropRunner) -> Result<Platform> {
    let soc = read_soc_info(fs, props);
    let kind = classify_kind(&soc);
    let clusters = detect_clusters(fs);
    let gpu = detect_gpu(fs);
    let screen = detect_screen(fs);
    let thermal_message = detect_thermal_message(fs);
    let cpuset = detect_cpuset(fs);
    Ok(Platform {
        kind,
        soc,
        clusters,
        gpu,
        screen,
        thermal_message,
        cpuset,
    })
}

// ── 報告 ────────────────────────────────────────────────────────────────

fn freq_khz(fs: &dyn Fs, path: &str) -> Option<u32> {
    sysfs::read_opt_i64(fs, path)
        .ok()
        .flatten()
        .and_then(|raw| u32::try_from(raw).ok())
}

fn cluster_report(fs: &dyn Fs, cluster: &Cluster) -> ClusterReport {
    let base = format!("/sys/devices/system/cpu/cpufreq/policy{}", cluster.policy);
    let mut notes = Vec::new();
    let freq_tokens = sysfs::read_tokens(fs, &format!("{base}/scaling_available_frequencies"))
        .unwrap_or_default();
    let freqs: Vec<u32> = parse_u32_list(&freq_tokens);
    if freqs.is_empty() {
        notes.push("scaling_available_frequencies 不可讀，頻點清單為空".to_string());
    }
    let governors =
        sysfs::read_tokens(fs, &format!("{base}/scaling_available_governors")).unwrap_or_default();
    if governors.is_empty() {
        notes.push("scaling_available_governors 不可讀".to_string());
    }
    ClusterReport {
        policy: cluster.policy,
        cpus: cluster.cpus.clone(),
        present: fs.exists(&base),
        min_khz: freq_khz(fs, &format!("{base}/scaling_min_freq")),
        max_khz: freq_khz(fs, &format!("{base}/scaling_max_freq")),
        cur_khz: freq_khz(fs, &format!("{base}/scaling_cur_freq")),
        governor: fs
            .read_to_string(&format!("{base}/scaling_governor"))
            .map(|text| text.trim().to_string())
            .unwrap_or_default(),
        freq_count: freqs.len(),
        freqs_khz: freqs,
        governors,
        notes,
    }
}

fn gpu_report(fs: &dyn Fs, platform: &Platform) -> GpuReport {
    let backend = platform.gpu.name().to_string();
    let mut nodes = BTreeMap::new();
    let state = platform.gpu.read_state(fs).unwrap_or_default();
    match backend.as_str() {
        "qualcomm_kgsl" => {
            let root = qualcomm::KGSL_ROOT;
            for (name, path) in [
                ("gpuclk", format!("{root}/gpuclk")),
                ("devfreq_cur", format!("{root}/devfreq/cur_freq")),
                ("devfreq_min", format!("{root}/devfreq/min_freq")),
                ("devfreq_max", format!("{root}/devfreq/max_freq")),
                ("governor", format!("{root}/devfreq/governor")),
                ("busy", format!("{root}/gpu_busy_percentage")),
            ] {
                nodes.insert(name.to_string(), path);
            }
        }
        "devfreq" => {
            // devfreq 的路徑由後端自己持有；報告只列出存在的節點。
            nodes.insert("root".to_string(), "/sys/class/devfreq".to_string());
        }
        _ => {}
    }
    GpuReport {
        available: platform.gpu.available(),
        backend,
        reason: platform.gpu.reason().map(str::to_string),
        freqs_khz: platform.gpu.available_freqs(fs).unwrap_or_default(),
        cur_khz: state.cur_khz,
        governor: state.governor,
        load_supported: state.load_pct.is_some(),
        nodes,
    }
}

fn zone_reports(fs: &dyn Fs, zone_map: &ZoneMap) -> Vec<ZoneReport> {
    let mut ids: Vec<u32> = match fs.read_dir(THERMAL_ROOT) {
        Ok(entries) => entries
            .iter()
            .filter_map(|entry| {
                entry
                    .name
                    .strip_prefix("thermal_zone")
                    .and_then(|suffix| suffix.parse::<u32>().ok())
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    ids.sort_unstable();

    let mut out = Vec::new();
    for id in ids {
        let base = format!("{THERMAL_ROOT}/thermal_zone{id}");
        let zone_type = fs
            .read_to_string(&format!("{base}/type"))
            .map(|text| text.trim().to_string())
            .unwrap_or_default();
        let category = zone_map.classify(&zone_type).to_string();
        let kind = if category == "battery" {
            ZoneKind::Battery
        } else {
            ZoneKind::Thermal
        };
        let raw = sysfs::read_opt_i64(fs, &format!("{base}/temp"))
            .ok()
            .flatten()
            .unwrap_or(0);
        let (temp_c, unit, _uncertain) =
            units::detect_temp_unit(raw, kind, zone_map.unit_for(&zone_type));
        let mode_writable = fs
            .metadata(&format!("{base}/mode"))
            .map(|meta| (meta.mode & 0o222) != 0)
            .unwrap_or(false);
        let policy_writable = fs
            .metadata(&format!("{base}/policy"))
            .map(|meta| (meta.mode & 0o222) != 0)
            .unwrap_or(false);
        out.push(ZoneReport {
            id: format!("thermal_zone{id}"),
            zone_type,
            category,
            temp_c: units::round1(temp_c),
            unit_detected: unit.as_str().to_string(),
            raw,
            temp_readable: fs.exists(&format!("{base}/temp")),
            mode_writable,
            policy_writable,
        });
    }
    out
}

fn battery_report(fs: &dyn Fs, zone_map: &ZoneMap) -> BatteryReport {
    let present = fs.exists(BATTERY_ROOT);
    let read_raw = |name: &str| {
        sysfs::read_opt_i64(fs, &format!("{BATTERY_ROOT}/{name}"))
            .ok()
            .flatten()
    };
    let temp_raw = read_raw("temp");
    let (temp_c, unit) = match temp_raw {
        Some(raw) => {
            let override_unit = zone_map.unit_for("battery").or(Some(TempUnit::DeciCelsius));
            let (value, unit, _) = units::detect_temp_unit(raw, ZoneKind::Battery, override_unit);
            (Some(units::round1(value)), unit)
        }
        None => (None, TempUnit::Unknown),
    };
    let current = read_raw("current_now").map(|raw| units::current_to_ma(raw).0);
    let voltage = read_raw("voltage_now").map(|raw| units::voltage_to_mv(raw).0);
    let charge_max = read_raw("constant_charge_current_max").map(|raw| {
        if raw.unsigned_abs() > 100_000 {
            raw / 1_000
        } else {
            raw
        }
    });
    let charge_writable = fs
        .metadata(&format!("{BATTERY_ROOT}/constant_charge_current_max"))
        .map(|meta| (meta.mode & 0o222) != 0)
        .unwrap_or(false);
    BatteryReport {
        present,
        path: BATTERY_ROOT.to_string(),
        temp_c,
        unit_detected: unit.as_str().to_string(),
        current_ma: current,
        voltage_mv: voltage,
        status: fs
            .read_to_string(&format!("{BATTERY_ROOT}/status"))
            .map(|text| text.trim().to_string())
            .unwrap_or_default(),
        capacity_pct: read_raw("capacity").map(|value| units::clamp_pct(value as f64)),
        charge_current_max_ma: charge_max.and_then(|value| i32::try_from(value).ok()),
        charge_current_writable: charge_writable,
    }
}

fn node_report(
    fs: &dyn Fs,
    path: &str,
    purpose: &str,
    unit_guess: &str,
    confidence: &str,
    note: &str,
) -> NodeReport {
    let exists = fs.exists(path);
    let raw = fs
        .read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string());
    let writable = fs
        .metadata(path)
        .map(|meta| !meta.is_dir && (meta.mode & 0o222) != 0)
        .unwrap_or(false);
    NodeReport {
        path: path.to_string(),
        purpose: purpose.to_string(),
        exists,
        readable: raw.is_some(),
        writable,
        raw,
        unit_guess: unit_guess.to_string(),
        confidence: confidence.to_string(),
        note: note.to_string(),
    }
}

fn collect_nodes(fs: &dyn Fs, platform: &Platform, zone_map: &ZoneMap) -> Vec<NodeReport> {
    let mut nodes = Vec::new();
    for cluster in &platform.clusters {
        let base = format!("/sys/devices/system/cpu/cpufreq/policy{}", cluster.policy);
        nodes.push(node_report(
            fs,
            &format!("{base}/scaling_min_freq"),
            "cpu_min_freq",
            "kHz",
            "確定",
            "cpufreq 下限",
        ));
        nodes.push(node_report(
            fs,
            &format!("{base}/scaling_max_freq"),
            "cpu_max_freq",
            "kHz",
            "確定",
            "cpufreq 上限",
        ));
        nodes.push(node_report(
            fs,
            &format!("{base}/scaling_cur_freq"),
            "cpu_cur_freq",
            "kHz",
            "確定",
            "唯讀",
        ));
        nodes.push(node_report(
            fs,
            &format!("{base}/scaling_governor"),
            "cpu_governor",
            "字串",
            "確定",
            "調速器",
        ));
        nodes.push(node_report(
            fs,
            &format!("{base}/scaling_available_frequencies"),
            "cpu_freqs",
            "kHz",
            "確定",
            "合法頻點清單",
        ));
        for cpu in cluster.cpus.iter().take(16) {
            nodes.push(node_report(
                fs,
                &format!("/sys/devices/system/cpu/cpu{cpu}/online"),
                "cpu_online",
                "0/1",
                "確定",
                "cpu0 通常沒有此節點",
            ));
        }
    }

    let gpu_root = qualcomm::KGSL_ROOT;
    for (path, purpose, unit, confidence, note) in [
        (
            format!("{gpu_root}/devfreq/min_freq"),
            "gpu_min_freq",
            "Hz",
            "常見",
            "kgsl devfreq 下限",
        ),
        (
            format!("{gpu_root}/devfreq/max_freq"),
            "gpu_max_freq",
            "Hz",
            "常見",
            "kgsl devfreq 上限",
        ),
        (
            format!("{gpu_root}/devfreq/cur_freq"),
            "gpu_cur_freq",
            "Hz",
            "常見",
            "唯讀",
        ),
        (
            format!("{gpu_root}/gpuclk"),
            "gpu_clk",
            "Hz",
            "常見",
            "舊介面",
        ),
        (
            format!("{gpu_root}/gpu_busy_percentage"),
            "gpu_busy",
            "%",
            "待驗證",
            "內容帶 % 字元",
        ),
    ] {
        nodes.push(node_report(fs, &path, purpose, unit, confidence, note));
    }

    for zone in zone_reports(fs, zone_map).iter().take(4) {
        let base = format!("{THERMAL_ROOT}/{}", zone.id);
        nodes.push(node_report(
            fs,
            &format!("{base}/temp"),
            "thermal_temp",
            "毫°C",
            "確定",
            "多數為毫攝氏度",
        ));
        nodes.push(node_report(
            fs,
            &format!("{base}/mode"),
            "thermal_mode",
            "enabled/disabled",
            "常見",
            "旁路第 2 級",
        ));
    }
    nodes.push(node_report(
        fs,
        &format!("{THERMAL_MESSAGE}/sconfig"),
        "thermal_message_sconfig",
        "int",
        "待驗證",
        "值語意依機型",
    ));

    for (name, purpose, unit, confidence) in [
        ("temp", "battery_temp", "0.1°C", "確定"),
        ("current_now", "battery_current", "µA", "常見"),
        ("voltage_now", "battery_voltage", "µV", "常見"),
        ("status", "battery_status", "字串", "確定"),
        ("capacity", "battery_capacity", "%", "確定"),
        (
            "constant_charge_current_max",
            "charge_current_max",
            "µA",
            "待驗證",
        ),
    ] {
        nodes.push(node_report(
            fs,
            &format!("{BATTERY_ROOT}/{name}"),
            purpose,
            unit,
            confidence,
            "",
        ));
    }

    if let Some(path) = &platform.screen.path {
        nodes.push(node_report(
            fs,
            path,
            "screen_state",
            "int",
            "常見",
            "螢幕狀態判定",
        ));
    }
    if let Some(path) = &platform.cpuset.top_app {
        nodes.push(node_report(
            fs,
            path,
            "cpuset_top_app",
            "pid",
            "常見",
            "前台偵測首選",
        ));
    }
    nodes.push(node_report(
        fs,
        "/proc/stat",
        "proc_stat",
        "jiffies",
        "確定",
        "CPU 負載",
    ));
    nodes
}

/// 淺層探測（開機自動執行；不寫任何節點）。
pub fn probe_shallow(
    fs: &dyn Fs,
    props: &mut dyn PropRunner,
    zone_map: &ZoneMap,
) -> Result<CapabilityReport> {
    let started = mono_ms();
    let platform = probe_platform(fs, props)?;
    let mut warnings = Vec::new();
    let report = build_report(fs, props, zone_map, &platform, "shallow", &mut warnings);
    Ok(CapabilityReport {
        duration_ms: mono_ms().saturating_sub(started),
        generated_ms: now_ms(),
        ..report
    })
}

/// 深層探測（手動觸發）：對少數「將要寫入」的節點做寫回原值測試。
///
/// 只寫回原本的值，且立即讀回；不建立快照（不改變狀態）。
pub fn probe_deep(
    fs: &dyn Fs,
    props: &mut dyn PropRunner,
    zone_map: &ZoneMap,
) -> Result<CapabilityReport> {
    let started = mono_ms();
    let platform = probe_platform(fs, props)?;
    let mut warnings = Vec::new();
    let mut report = build_report(fs, props, zone_map, &platform, "deep", &mut warnings);

    let mut sink = TransientSink;
    for node in report.nodes.iter_mut() {
        let candidate = matches!(
            node.purpose.as_str(),
            "cpu_min_freq" | "cpu_max_freq" | "gpu_min_freq" | "gpu_max_freq"
        );
        if !candidate {
            continue;
        }
        let Some(raw) = node.raw.clone() else {
            continue;
        };
        if raw.is_empty() || raw.len() > 64 {
            continue;
        }
        let attempt = sysfs::write_node(
            fs,
            &mut sink,
            &node.path,
            &raw,
            WriteOptions {
                verify: true,
                chmod_before: None,
                restore_mode: None,
                allow_proc_write: false,
            },
        );
        match attempt {
            Ok(_) => node.writable = true,
            Err(err) => {
                node.writable = false;
                warnings.push(format!("{} 寫入測試失敗：{}", node.path, err.message));
            }
        }
    }

    report.probe_mode = "deep".to_string();
    report.warnings = warnings;
    report.generated_ms = now_ms();
    report.duration_ms = mono_ms().saturating_sub(started);
    Ok(report)
}

/// 深層探測用的「不落地」sink：寫回原值時不需要建立快照。
struct TransientSink;

impl SnapshotSink for TransientSink {
    fn prepare_node(&mut self, fs: &dyn Fs, path: &str) -> Result<String> {
        Ok(fs.read_to_string(path)?.trim().to_string())
    }

    fn commit_node(&mut self, _fs: &dyn Fs, _path: &str, _value: &str) -> Result<()> {
        Ok(())
    }
}

fn build_report(
    fs: &dyn Fs,
    props: &mut dyn PropRunner,
    zone_map: &ZoneMap,
    platform: &Platform,
    mode: &str,
    warnings: &mut Vec<String>,
) -> CapabilityReport {
    let mut clusters = Vec::new();
    for cluster in &platform.clusters {
        clusters.push(cluster_report(fs, cluster));
    }
    let cores: Vec<CoreReport> = platform
        .clusters
        .iter()
        .flat_map(|cluster| cluster.cpus.iter())
        .take(32)
        .map(|cpu| {
            let base = format!("/sys/devices/system/cpu/cpu{cpu}");
            let present = fs.exists(&base);
            let online = if *cpu == 0 {
                true
            } else {
                sysfs::read_opt_i64(fs, &format!("{base}/online"))
                    .ok()
                    .flatten()
                    .map(|value| value != 0)
                    .unwrap_or(present)
            };
            CoreReport {
                id: *cpu,
                present,
                online,
            }
        })
        .collect();

    let zones = zone_reports(fs, zone_map);
    let message_presets: Vec<i32> = zone_map
        .thermal_message_presets
        .iter()
        .map(|preset| preset.value)
        .collect();
    let message_current = sysfs::read_opt_i64(fs, &format!("{THERMAL_MESSAGE}/sconfig"))
        .ok()
        .flatten();

    let (running, known_thermal, scanning_notes) = match ctl::scan_thermal_services(fs, props) {
        Ok(services) => {
            let known: Vec<String> = services.iter().map(|s| s.name.clone()).collect();
            let running: Vec<String> = services
                .iter()
                .filter(|s| s.running())
                .map(|s| s.name.clone())
                .collect();
            let notes = if known.is_empty() {
                vec!["未找到溫控服務（旁路第 3 級不可用）".to_string()]
            } else {
                Vec::new()
            };
            (running, known, notes)
        }
        Err(err) => {
            warnings.push(format!("服務掃描失敗：{}", err.message));
            (Vec::new(), Vec::new(), vec!["服務掃描失敗".to_string()])
        }
    };
    let can_ctl_stop = !known_thermal.is_empty();

    CapabilityReport {
        generated_ms: now_ms(),
        probe_mode: mode.to_string(),
        duration_ms: 0,
        kind: platform.kind,
        platform: platform.soc.clone(),
        cpu: CpuReport {
            nr_cpus: platform.nr_cpus(),
            clusters,
            cores,
        },
        gpu: gpu_report(fs, platform),
        thermal: ThermalReport {
            zone_count: zones.len(),
            zones,
            thermal_message: ThermalMessageReport {
                present: platform.thermal_message.present,
                path: platform.thermal_message.path.clone(),
                current: message_current,
                sconfig_writable: platform.thermal_message.sconfig_writable,
                values: message_presets,
            },
        },
        battery: battery_report(fs, zone_map),
        screen: ScreenReport {
            detect: platform.screen.kind.as_str().to_string(),
            path: platform.screen.path.clone(),
            on: platform.screen.read_on(fs),
        },
        cpuset: CpusetReport {
            top_app_path: platform.cpuset.top_app.clone(),
            exists: platform.cpuset.top_app.is_some(),
            cgroup_version: platform.cpuset.version,
            oom_adj_readable: fs.exists("/proc/self/status"),
        },
        services: ServicesReport {
            running,
            known_thermal,
            can_ctl_stop,
            scanning_notes,
        },
        nodes: collect_nodes(fs, platform, zone_map),
        warnings: std::mem::take(warnings),
    }
}

/// 把報告存成 `state/probe_cache.json`（daemon 啟動後呼叫）。
pub fn save_cache(fs: &dyn Fs, path: &str, report: &CapabilityReport) -> Result<()> {
    crate::util::json::write_json_atomic(fs, path, report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::ctl::PropRunner;
    use crate::util::fs_abstraction::MemoryFs;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct FakeProps {
        values: BTreeMap<String, String>,
    }

    impl FakeProps {
        fn with(values: &[(&str, &str)]) -> Self {
            Self {
                values: values
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }
        }
    }

    impl PropRunner for FakeProps {
        fn getprop(&mut self, key: &str) -> Result<String> {
            Ok(self.values.get(key).cloned().unwrap_or_default())
        }
        fn setprop(&mut self, _key: &str, _value: &str) -> Result<()> {
            Ok(())
        }
    }

    fn sample_fs() -> MemoryFs {
        let fs = MemoryFs::new();
        let policy = "/sys/devices/system/cpu/cpufreq/policy0";
        fs.mkdir(policy);
        fs.put(&format!("{policy}/related_cpus"), "0 1 2 3\n");
        fs.put(
            &format!("{policy}/scaling_available_frequencies"),
            "2100000 1800000 1200000 300000\n",
        );
        fs.put(
            &format!("{policy}/scaling_available_governors"),
            "sugov_ext schedutil performance\n",
        );
        fs.put(&format!("{policy}/scaling_min_freq"), "300000\n");
        fs.put(&format!("{policy}/scaling_max_freq"), "2100000\n");
        fs.put(&format!("{policy}/scaling_cur_freq"), "1200000\n");
        fs.put(&format!("{policy}/scaling_governor"), "sugov_ext\n");
        for cpu in 0..4 {
            fs.mkdir(&format!("/sys/devices/system/cpu/cpu{cpu}"));
            if cpu != 0 {
                fs.put(&format!("/sys/devices/system/cpu/cpu{cpu}/online"), "1\n");
            }
        }

        fs.mkdir("/sys/class/thermal/thermal_zone0");
        fs.put("/sys/class/thermal/thermal_zone0/type", "gpuss-0-usr\n");
        fs.put("/sys/class/thermal/thermal_zone0/temp", "41200\n");
        fs.mkdir("/sys/class/thermal/thermal_zone1");
        fs.put("/sys/class/thermal/thermal_zone1/type", "cpu-0-0-usr\n");
        fs.put("/sys/class/thermal/thermal_zone1/temp", "39800\n");

        fs.mkdir("/sys/class/power_supply/battery");
        fs.put("/sys/class/power_supply/battery/temp", "335\n");
        fs.put("/sys/class/power_supply/battery/current_now", "-1500000\n");
        fs.put("/sys/class/power_supply/battery/voltage_now", "4312000\n");
        fs.put("/sys/class/power_supply/battery/status", "Discharging\n");
        fs.put("/sys/class/power_supply/battery/capacity", "68\n");

        fs.mkdir("/sys/class/backlight/panel0");
        fs.put("/sys/class/backlight/panel0/brightness", "512\n");

        fs.mkdir("/dev/cpuset/top-app");
        fs.put("/dev/cpuset/top-app/cgroup.procs", "1234\n");
        fs
    }

    #[test]
    fn shallow_probe_reports_cpu_thermal_battery_screen() {
        let fs = sample_fs();
        let mut props = FakeProps::with(&[
            ("ro.soc.manufacturer", "Qualcomm"),
            ("ro.board.platform", "sm8650"),
            ("ro.product.model", "Test Phone"),
            ("ro.build.version.sdk", "35"),
        ]);
        let report = match probe_shallow(&fs, &mut props, &ZoneMap::default()) {
            Ok(report) => report,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(report.kind, PlatformKind::Qualcomm);
        assert_eq!(report.cpu.nr_cpus, 4);
        assert_eq!(report.cpu.clusters.len(), 1);
        assert_eq!(report.cpu.clusters[0].cpus, vec![0, 1, 2, 3]);
        assert_eq!(report.cpu.clusters[0].min_khz, Some(300_000));
        assert_eq!(report.cpu.clusters[0].freq_count, 4);
        assert_eq!(report.thermal.zone_count, 2);
        assert_eq!(report.thermal.zones[0].category, "gpu");
        assert_eq!(report.thermal.zones[0].temp_c, 41.2);
        assert_eq!(report.battery.temp_c, Some(33.5));
        assert_eq!(report.battery.current_ma, Some(-1_500));
        assert_eq!(report.battery.voltage_mv, Some(4_312));
        assert_eq!(report.screen.detect, "backlight");
        assert!(report.screen.on);
        assert_eq!(report.cpuset.cgroup_version, 1);
    }

    #[test]
    fn missing_everything_still_produces_a_report() {
        let fs = MemoryFs::new();
        let mut props = FakeProps::default();
        let report = match probe_shallow(&fs, &mut props, &ZoneMap::default()) {
            Ok(report) => report,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(report.kind, PlatformKind::Unknown);
        assert!(report.cpu.clusters.is_empty());
        assert!(!report.gpu.available);
        assert!(!report.battery.present);
        assert_eq!(report.screen.detect, "fallback_always_on");
        assert!(report.screen.on);
        assert!(!report.services.can_ctl_stop);
    }

    #[test]
    fn devfreq_gpu_is_detected_when_kgsl_missing() {
        let fs = sample_fs();
        fs.mkdir("/sys/class/devfreq/1c00000.qcom,kgsl-3d0");
        fs.put(
            "/sys/class/devfreq/1c00000.qcom,kgsl-3d0/cur_freq",
            "680000000\n",
        );
        fs.put(
            "/sys/class/devfreq/1c00000.qcom,kgsl-3d0/min_freq",
            "220000000\n",
        );
        fs.put(
            "/sys/class/devfreq/1c00000.qcom,kgsl-3d0/max_freq",
            "1200000000\n",
        );
        let mut props = FakeProps::default();
        let report = match probe_shallow(&fs, &mut props, &ZoneMap::default()) {
            Ok(report) => report,
            Err(err) => panic!("{err}"),
        };
        assert!(report.gpu.available);
        assert_eq!(report.gpu.backend, "devfreq");
        assert_eq!(report.gpu.cur_khz, 680_000);
    }

    #[test]
    fn deep_probe_marks_writable_and_reports_failures() {
        let fs = sample_fs();
        fs.fail_write("/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq");
        let mut props = FakeProps::default();
        let report = match probe_deep(&fs, &mut props, &ZoneMap::default()) {
            Ok(report) => report,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(report.probe_mode, "deep");
        let max_node = report
            .nodes
            .iter()
            .find(|node| node.purpose == "cpu_max_freq");
        assert!(max_node.is_some_and(|node| !node.writable));
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.contains("scaling_max_freq")));
    }

    #[test]
    fn classify_kind_cross_checks_sources() {
        let mut soc = SocInfo {
            board_platform: "MT6989".to_string(),
            ..SocInfo::default()
        };
        assert_eq!(classify_kind(&soc), PlatformKind::Mediatek);
        soc.board_platform = "sm8650".to_string();
        assert_eq!(classify_kind(&soc), PlatformKind::Qualcomm);
        soc.board_platform = String::new();
        soc.soc_manufacturer = "MediaTek".to_string();
        assert_eq!(classify_kind(&soc), PlatformKind::Mediatek);
        soc.soc_manufacturer = String::new();
        assert_eq!(classify_kind(&soc), PlatformKind::Unknown);
    }
}
