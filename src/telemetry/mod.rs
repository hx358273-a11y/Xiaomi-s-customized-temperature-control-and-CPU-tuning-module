//! 遙測：把「現在手機的狀態」濃縮成一個可比較的快照。
//!
//! 契約 §4.1 的要求與本模組的對應：
//! - 溫度：`thermal` 子模組（分類、單位、有效性）；
//! - CPU：以 policy 為單位（核心共用頻率），負載用 `/proc/stat` 差分，**不 spawn**；
//! - GPU：交給平台後端；不可用時 `None`；
//! - 電池：溫度、電壓、電流、功率；電流符號由 runtime 校準（此處標 `sign_calibrated=false`）；
//! - 螢幕：由平台提供；讀不到一律視為亮屏（保全 failsafe）。
//!
//! `sample_all` 是唯一取樣入口；失敗的單一節點只會讓該欄位缺值。
//! 將 CPU/電池/GPU 的取樣放在本檔（而非各自一個檔案）是為了避免過度碎片化：
//! 這些取樣都只是幾個節點讀取，沒有獨立狀態。

pub mod thermal;

use crate::config::ZoneMap;
use crate::platform::{Cluster, GpuState, Platform};
use crate::util::fs_abstraction::Fs;
use crate::util::sysfs;
use crate::util::time::now_ms;
use crate::util::units::{self, TempUnit, ZoneKind};
use crate::util::Result;

/// 會納入熔斷判斷的溫度類別（CPU 各叢集 + DSU + GPU）。
pub const CPU_GPU_CATEGORIES: [&str; 6] = [
    "cpu_little",
    "cpu_mid",
    "cpu_big",
    "cpu_prime",
    "dsu",
    "gpu",
];

/// 單一溫度感測器的一次取樣。
#[derive(Debug, Clone, PartialEq)]
pub struct ZoneSample {
    /// `thermal_zoneN`。
    pub id: String,
    /// 原始 type。
    pub raw_type: String,
    /// 分類結果。
    pub category: String,
    /// 溫度（°C，1 位小數）。
    pub temp_c: f64,
    /// 是否有效（單位可判定且在合理範圍）。
    pub valid: bool,
    /// 原始讀值。
    pub raw_value: i64,
    /// 判定出的單位。
    pub unit: TempUnit,
}

/// 單一叢集的狀態。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClusterState {
    /// policy 編號。
    pub policy: u32,
    /// 成員 CPU。
    pub cpus: Vec<u32>,
    /// policy 是否可讀。
    pub present: bool,
    /// 下限（kHz）。
    pub min_khz: u32,
    /// 上限（kHz）。
    pub max_khz: u32,
    /// 目前頻率（kHz）。
    pub cur_khz: u32,
    /// 調速器。
    pub governor: String,
    /// 可用頻點。
    pub available_freqs: Vec<u32>,
    /// 可用調速器。
    pub available_governors: Vec<String>,
}

/// 單核狀態。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CoreState {
    /// CPU 編號。
    pub id: u32,
    /// 是否在線。
    pub online: bool,
    /// 目前頻率（kHz，與所屬叢集相同）。
    pub cur_khz: u32,
    /// 負載（目前不提供單核負載，固定 0.0）。
    pub load_pct: f64,
    /// 所屬 policy。
    pub cluster: u32,
}

/// CPU 遙測。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CpuTelemetry {
    /// 全機負載（%）。
    pub load_pct: f64,
    /// 叢集。
    pub clusters: Vec<ClusterState>,
    /// 單核。
    pub cores: Vec<CoreState>,
}

/// 電池遙測。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BatteryTelemetry {
    /// 溫度（°C）。
    pub temp_c: Option<f64>,
    /// 電壓（mV）。
    pub voltage_mv: Option<i32>,
    /// 電流（mA，原始符號）。
    pub current_ma: Option<i32>,
    /// 功率（W，符號跟隨電流）。
    pub power_w: Option<f64>,
    /// `Charging` / `Discharging` / …
    pub status: String,
    /// 電量（%）。
    pub level_pct: Option<f64>,
    /// 電流符號是否已校準（runtime 負責）。
    pub sign_calibrated: bool,
}

/// 前台應用資訊（scene 模組填入）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundInfo {
    /// 包名（已去除 `:process`）。
    pub pkg: String,
    /// 進程 pid。
    pub pid: i32,
}

/// 一次完整取樣。
#[derive(Debug, Clone, Default)]
pub struct Telemetry {
    /// 取樣時間（ms）。
    pub sample_ms: u64,
    /// 溫度 zones。
    pub zones: Vec<ZoneSample>,
    /// CPU。
    pub cpu: CpuTelemetry,
    /// GPU（不可用時 `None`）。
    pub gpu: Option<GpuState>,
    /// 電池。
    pub battery: BatteryTelemetry,
    /// 是否亮屏。
    pub screen_on: bool,
    /// 前台應用（scene 填入）。
    pub foreground: Option<ForegroundInfo>,
    /// `/proc/stat` 累計 jiffies（差分用）。
    pub stat_total: u64,
    /// `/proc/stat` idle 累計（差分用）。
    pub stat_idle: u64,
}

impl Telemetry {
    /// 依 id 找 zone。
    pub fn zone(&self, id: &str) -> Option<&ZoneSample> {
        self.zones.iter().find(|zone| zone.id == id)
    }

    /// 指定類別中的最高有效溫度。
    pub fn max_temp_in(&self, categories: &[&str]) -> Option<f64> {
        thermal::max_temp_in(&self.zones, categories)
    }

    /// CPU/GPU 的最高有效溫度（熔斷用）。
    pub fn cpu_gpu_temp(&self) -> Option<f64> {
        self.max_temp_in(&CPU_GPU_CATEGORIES)
    }

    /// 電池溫度。
    pub fn battery_temp(&self) -> Option<f64> {
        self.max_temp_in(&["battery"])
    }
}

fn freq_opt(fs: &dyn Fs, path: &str) -> Option<u32> {
    sysfs::read_opt_i64(fs, path)
        .ok()
        .flatten()
        .and_then(|raw| u32::try_from(raw).ok())
}

/// 讀取 `/proc/stat`，回傳 `(total, idle)`；失敗回 `None`。
fn read_stat(fs: &dyn Fs) -> Option<(u64, u64)> {
    let text = fs.read_to_string("/proc/stat").ok()?;
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("cpu ") else {
            continue;
        };
        let values: Vec<u64> = rest
            .split_whitespace()
            .filter_map(|token| token.parse::<u64>().ok())
            .collect();
        if values.len() < 4 {
            return None;
        }
        let total: u64 = values.iter().copied().fold(0u64, u64::saturating_add);
        let idle = values.get(3).copied().unwrap_or(0) + values.get(4).copied().unwrap_or(0);
        return Some((total, idle));
    }
    None
}

fn compute_load(prev: &Telemetry, total: u64, idle: u64) -> f64 {
    if prev.stat_total == 0 || total <= prev.stat_total {
        return 0.0;
    }
    let delta_total = total - prev.stat_total;
    let delta_idle = idle.saturating_sub(prev.stat_idle).min(delta_total);
    let busy = delta_total.saturating_sub(delta_idle);
    (busy as f64 / delta_total as f64 * 100.0).clamp(0.0, 100.0)
}

fn sample_cluster(fs: &dyn Fs, cluster: &Cluster) -> ClusterState {
    let base = format!("/sys/devices/system/cpu/cpufreq/policy{}", cluster.policy);
    let freqs = sysfs::read_tokens(fs, &format!("{base}/scaling_available_frequencies"))
        .unwrap_or_default()
        .iter()
        .filter_map(|token| token.parse::<u32>().ok())
        .collect();
    let governors =
        sysfs::read_tokens(fs, &format!("{base}/scaling_available_governors")).unwrap_or_default();
    ClusterState {
        policy: cluster.policy,
        cpus: cluster.cpus.clone(),
        present: fs.exists(&base),
        min_khz: freq_opt(fs, &format!("{base}/scaling_min_freq")).unwrap_or(0),
        max_khz: freq_opt(fs, &format!("{base}/scaling_max_freq")).unwrap_or(0),
        cur_khz: freq_opt(fs, &format!("{base}/scaling_cur_freq")).unwrap_or(0),
        governor: fs
            .read_to_string(&format!("{base}/scaling_governor"))
            .map(|text| text.trim().to_string())
            .unwrap_or_default(),
        available_freqs: freqs,
        available_governors: governors,
    }
}

fn sample_cpu(fs: &dyn Fs, platform: &Platform, load_pct: f64) -> CpuTelemetry {
    let clusters: Vec<ClusterState> = platform
        .clusters
        .iter()
        .map(|cluster| sample_cluster(fs, cluster))
        .collect();

    let mut cores = Vec::new();
    for cluster in &clusters {
        for cpu in &cluster.cpus {
            let base = format!("/sys/devices/system/cpu/cpu{cpu}");
            let online = if *cpu == 0 {
                true
            } else {
                sysfs::read_opt_i64(fs, &format!("{base}/online"))
                    .ok()
                    .flatten()
                    .map(|value| value != 0)
                    .unwrap_or(true)
            };
            cores.push(CoreState {
                id: *cpu,
                online,
                cur_khz: cluster.cur_khz,
                load_pct: 0.0,
                cluster: cluster.policy,
            });
        }
    }

    CpuTelemetry {
        load_pct,
        clusters,
        cores,
    }
}

fn battery_raw(fs: &dyn Fs, name: &str) -> Option<i64> {
    sysfs::read_opt_i64(fs, &format!("/sys/class/power_supply/battery/{name}"))
        .ok()
        .flatten()
}

fn sample_battery(fs: &dyn Fs, zone_map: &ZoneMap) -> BatteryTelemetry {
    let temp_c = battery_raw(fs, "temp").map(|raw| {
        let unit = zone_map.unit_for("battery").or(Some(TempUnit::DeciCelsius));
        let (value, _unit, _uncertain) = units::detect_temp_unit(raw, ZoneKind::Battery, unit);
        units::round1(value)
    });
    let current_ma = battery_raw(fs, "current_now").map(|raw| units::current_to_ma(raw).0);
    let voltage_mv = battery_raw(fs, "voltage_now").map(|raw| units::voltage_to_mv(raw).0);
    let power_w = match (voltage_mv, current_ma) {
        (Some(voltage), Some(current)) => Some(units::power_w(voltage, current)),
        _ => None,
    };
    BatteryTelemetry {
        temp_c,
        voltage_mv,
        current_ma,
        power_w,
        status: fs
            .read_to_string("/sys/class/power_supply/battery/status")
            .map(|text| text.trim().to_string())
            .unwrap_or_default(),
        level_pct: battery_raw(fs, "capacity").map(|value| units::clamp_pct(value as f64)),
        sign_calibrated: false,
    }
}

/// 一次取樣：溫度、CPU、GPU、電池、螢幕。
///
/// `prev` 只用於 `/proc/stat` 差分；第一次呼叫傳 [`Telemetry::default`]。
pub fn sample_all(
    fs: &dyn Fs,
    platform: &Platform,
    zone_map: &ZoneMap,
    prev: &Telemetry,
) -> Result<Telemetry> {
    let metas = thermal::enumerate_zones(fs);
    let zones = thermal::sample(fs, zone_map, &metas);
    let (stat_total, stat_idle) = read_stat(fs).unwrap_or((0, 0));
    let load_pct = compute_load(prev, stat_total, stat_idle);
    let cpu = sample_cpu(fs, platform, load_pct);
    let gpu = platform.gpu.read_state(fs).ok();
    let battery = sample_battery(fs, zone_map);
    let screen_on = platform.screen.read_on(fs);

    Ok(Telemetry {
        sample_ms: now_ms(),
        zones,
        cpu,
        gpu,
        battery,
        screen_on,
        foreground: None,
        stat_total,
        stat_idle,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{
        Cluster, CpusetPaths, NoGpu, Platform, PlatformKind, ScreenKind, ScreenSource, SocInfo,
        ThermalMessage,
    };
    use crate::util::fs_abstraction::MemoryFs;

    fn test_platform() -> Platform {
        Platform {
            kind: PlatformKind::Qualcomm,
            soc: SocInfo::default(),
            clusters: vec![Cluster {
                policy: 0,
                cpus: vec![0, 1, 2, 3],
            }],
            gpu: Box::new(NoGpu::new("test")),
            screen: ScreenSource {
                kind: ScreenKind::FallbackAlwaysOn,
                path: None,
            },
            thermal_message: ThermalMessage {
                present: false,
                path: String::new(),
                sconfig_writable: false,
            },
            cpuset: CpusetPaths::default(),
        }
    }

    fn sample_fs() -> MemoryFs {
        let fs = MemoryFs::new();
        let policy = "/sys/devices/system/cpu/cpufreq/policy0";
        fs.mkdir(policy);
        fs.put(
            &format!("{policy}/scaling_available_frequencies"),
            "2100000 1800000 1200000 300000\n",
        );
        fs.put(
            &format!("{policy}/scaling_available_governors"),
            "sugov_ext schedutil\n",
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

        fs.put(
            "/proc/stat",
            "cpu  300 0 200 400 100 0 0 0 0 0\ncpu0 1 2 3 4\n",
        );

        fs.mkdir("/sys/class/power_supply/battery");
        fs.put("/sys/class/power_supply/battery/temp", "335\n");
        fs.put("/sys/class/power_supply/battery/current_now", "-1500000\n");
        fs.put("/sys/class/power_supply/battery/voltage_now", "4312000\n");
        fs.put("/sys/class/power_supply/battery/status", "Discharging\n");
        fs.put("/sys/class/power_supply/battery/capacity", "68\n");

        fs.mkdir("/sys/class/thermal/thermal_zone0");
        fs.put("/sys/class/thermal/thermal_zone0/type", "gpuss-0-usr\n");
        fs.put("/sys/class/thermal/thermal_zone0/temp", "41200\n");
        fs.mkdir("/sys/class/thermal/thermal_zone1");
        fs.put("/sys/class/thermal/thermal_zone1/type", "battery\n");
        fs.put("/sys/class/thermal/thermal_zone1/temp", "335\n");
        fs.mkdir("/sys/class/thermal/thermal_zone2");
        fs.put("/sys/class/thermal/thermal_zone2/type", "quiet_therm\n");
        fs.put("/sys/class/thermal/thermal_zone2/temp", "0\n");
        fs
    }

    #[test]
    fn samples_cpu_battery_zones() {
        let fs = sample_fs();
        let platform = test_platform();
        let telemetry = match sample_all(&fs, &platform, &ZoneMap::default(), &Telemetry::default())
        {
            Ok(value) => value,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(telemetry.cpu.clusters.len(), 1);
        assert_eq!(telemetry.cpu.clusters[0].max_khz, 2_100_000);
        assert_eq!(telemetry.cpu.clusters[0].governor, "sugov_ext");
        assert_eq!(telemetry.cpu.cores.len(), 4);
        assert!(telemetry.cpu.cores[0].online);
        assert_eq!(telemetry.cpu.load_pct, 0.0, "第一次取樣沒有差分基準");

        assert_eq!(telemetry.battery.temp_c, Some(33.5));
        assert_eq!(telemetry.battery.current_ma, Some(-1_500));
        assert_eq!(telemetry.battery.voltage_mv, Some(4_312));
        assert_eq!(telemetry.battery.power_w, Some(-6.47));
        assert_eq!(telemetry.battery.level_pct, Some(68.0));
        assert!(!telemetry.battery.sign_calibrated);
        assert!(telemetry.gpu.is_none());
        assert!(telemetry.screen_on);

        assert_eq!(
            telemetry.zone("thermal_zone0").map(|z| z.category.as_str()),
            Some("gpu")
        );
        assert_eq!(telemetry.cpu_gpu_temp(), Some(41.2));
        assert_eq!(telemetry.battery_temp(), Some(33.5));
    }

    #[test]
    fn load_is_computed_from_stat_delta() {
        let fs = sample_fs();
        let platform = test_platform();
        let first = match sample_all(&fs, &platform, &ZoneMap::default(), &Telemetry::default()) {
            Ok(value) => value,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(first.stat_total, 1_000);
        assert_eq!(first.stat_idle, 500);

        fs.put(
            "/proc/stat",
            "cpu  800 0 400 700 100 0 0 0 0 0\ncpu0 1 2 3 4\n",
        );
        let second = match sample_all(&fs, &platform, &ZoneMap::default(), &first) {
            Ok(value) => value,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(second.stat_total, 2_000);
        assert_eq!(second.stat_idle, 800);
        assert!((second.cpu.load_pct - 70.0).abs() < 0.01);
    }

    #[test]
    fn missing_nodes_degrade_to_none() {
        let fs = MemoryFs::new();
        let platform = test_platform();
        let telemetry = match sample_all(&fs, &platform, &ZoneMap::default(), &Telemetry::default())
        {
            Ok(value) => value,
            Err(err) => panic!("{err}"),
        };
        assert!(telemetry.zones.is_empty());
        assert_eq!(telemetry.battery.temp_c, None);
        assert_eq!(telemetry.battery.power_w, None);
        assert!(telemetry
            .cpu
            .clusters
            .iter()
            .all(|cluster| !cluster.present));
        assert!(telemetry.screen_on);
        assert_eq!(telemetry.cpu_gpu_temp(), None);
    }
}
