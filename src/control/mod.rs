//! 控制層：把「使用者設定 + 場景 + 熔斷 + 遙測」解析成「這一刻應該套用的目標值」。
//!
//! 這是契約 §9.4 優先序表的實作：
//! `熔斷 > 應用規則 > 全域曲線 > 使用者鎖定/原廠`。
//!
//! 設計重點：
//! - resolver **只算目標**，不寫任何節點；寫入由 `control::tuner`（B4b）負責，
//!   因此同一份邏輯可以用 `dry-run` 完整預覽。
//! - 輸出是型別化的 `ClusterTarget` / `GpuTarget`，而不是裸 sysfs 路徑；
//!   GPU 的路徑封裝在後端裡，resolver 不應該知道細節（契約 D37）。
//! - 沒有被任何來源指定的叢集仍會輸出「目前值」，讓上層做差異比對時自然跳過。

pub mod antioverride;
pub mod curve;
pub mod failsafe;
pub mod thermal_mode;
pub mod tuner;

use crate::config::{AppRule, Profile};
use crate::control::failsafe::{FailsafePhase, FailsafeState};
use crate::platform::Platform;
use crate::telemetry::{ClusterState, Telemetry};

/// 熔斷觸發時強制的充電電流上限（mA）。
pub const FAILSAFE_CHARGE_MA: i64 = 1_500;

/// 溫控模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThermalMode {
    /// 原廠。
    Stock,
    /// 自訂階梯。
    Custom,
    /// 溫控解除。
    Bypass,
}

impl ThermalMode {
    /// 解析 `profile.thermal.mode`。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "stock" => Some(Self::Stock),
            "custom" => Some(Self::Custom),
            "bypass" => Some(Self::Bypass),
            _ => None,
        }
    }

    /// 對外字串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stock => "stock",
            Self::Custom => "custom",
            Self::Bypass => "bypass",
        }
    }
}

/// 目標值來源（優先序由 resolver 決定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// 沒有任何人指定，維持目前值。
    Stock,
    /// 使用者鎖定（`profile.cpu` / `profile.gpu`）。
    User,
    /// 應用專屬規則。
    AppRule,
    /// 階梯曲線。
    Curve,
    /// 熔斷（含冷卻鎖定）。
    Failsafe,
}

impl Source {
    /// 對外字串（`plan.ops[].source`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stock => "stock",
            Self::User => "user",
            Self::AppRule => "app_rule",
            Self::Curve => "curve",
            Self::Failsafe => "failsafe",
        }
    }
}

/// 單一叢集的套用目標。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterTarget {
    /// policy。
    pub policy: u32,
    /// 下限（kHz）。
    pub min_khz: u32,
    /// 上限（kHz）。
    pub max_khz: u32,
    /// 調速器（`None` 表示不改）。
    pub governor: Option<String>,
    /// 來源。
    pub source: Source,
}

/// GPU 套用目標。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuTarget {
    /// 下限（kHz）。
    pub min_khz: u32,
    /// 上限（kHz）。
    pub max_khz: u32,
    /// 調速器。
    pub governor: Option<String>,
    /// 來源。
    pub source: Source,
}

/// 單核目標。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreTarget {
    /// CPU 編號。
    pub cpu: u32,
    /// 是否在線。
    pub online: bool,
    /// 來源。
    pub source: Source,
}

/// 三組曲線目前的階段索引。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CurveStages {
    /// CPU 階段。
    pub cpu: usize,
    /// GPU 階段。
    pub gpu: usize,
    /// 電池階段。
    pub battery: usize,
}

/// resolver 的輸入。
pub struct ResolveInput<'a> {
    /// 設定。
    pub profile: &'a Profile,
    /// 遙測。
    pub telemetry: &'a Telemetry,
    /// 平台（GPU 能力）。
    pub platform: &'a Platform,
    /// 熔斷狀態。
    pub failsafe: &'a FailsafeState,
    /// 實際模式（可能被應用規則覆寫）。
    pub mode: ThermalMode,
    /// 目前套用的應用規則（`None` 表示全域）。
    pub app_rule: Option<&'a AppRule>,
    /// 曲線階段。
    pub curve_stages: CurveStages,
}

/// resolver 的輸出。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    /// 叢集目標。
    pub clusters: Vec<ClusterTarget>,
    /// GPU 目標（不啟用時 `None`）。
    pub gpu: Option<GpuTarget>,
    /// 單核目標。
    pub cores: Vec<CoreTarget>,
    /// 充電電流上限（mA）。
    pub charge_current_ma: Option<i64>,
    /// 診斷訊息。
    pub notes: Vec<String>,
}

fn cap_by_pct(base: u32, pct: u32) -> u32 {
    base.saturating_mul(pct.clamp(0, 100)).saturating_div(100)
}

fn largest_leq(freqs: &[u32], want: u32) -> Option<u32> {
    freqs.iter().copied().filter(|freq| *freq <= want).max()
}

fn nearest(freqs: &[u32], want: u32) -> Option<u32> {
    let mut best: Option<u32> = None;
    let mut best_diff = u32::MAX;
    for freq in freqs {
        let diff = want.abs_diff(*freq);
        if diff < best_diff {
            best = Some(*freq);
            best_diff = diff;
        }
    }
    best
}

fn clamp_range(freqs: &[u32], min_khz: u32, max_khz: u32) -> (u32, u32) {
    if freqs.is_empty() {
        return (min_khz, max_khz.max(min_khz));
    }
    let max_final = largest_leq(freqs, max_khz)
        .unwrap_or_else(|| freqs.iter().copied().min().unwrap_or(max_khz));
    let min_final = nearest(freqs, min_khz).unwrap_or(min_khz).min(max_final);
    (min_final, max_final)
}

fn cluster_config<'a>(
    profile: &'a Profile,
    app_rule: Option<&'a AppRule>,
    policy: u32,
) -> (
    Option<&'a crate::config::ClusterConfig>,
    Option<&'a crate::config::ClusterConfig>,
) {
    let global = profile
        .cpu
        .clusters
        .iter()
        .find(|cluster| cluster.policy == policy);
    let app = app_rule.and_then(|rule| {
        rule.cpu_clusters
            .iter()
            .find(|cluster| cluster.policy == policy)
    });
    (global, app)
}

fn resolve_cluster(
    input: &ResolveInput<'_>,
    state: &ClusterState,
    curves_enabled: bool,
    failsafe_cooling: bool,
    notes: &mut Vec<String>,
) -> Option<ClusterTarget> {
    if !state.present {
        notes.push(format!("policy {} 不存在，略過", state.policy));
        return None;
    }
    let (global, app) = cluster_config(input.profile, input.app_rule, state.policy);
    let cpuinfo_max = state
        .available_freqs
        .iter()
        .copied()
        .max()
        .unwrap_or(state.max_khz);

    let mut min_khz = state.min_khz;
    let mut max_khz = state.max_khz;
    let mut governor: Option<String> = None;
    let mut source = Source::Stock;

    if let Some(cluster) = global {
        if let Some(value) = cluster.min_khz {
            min_khz = value;
            source = Source::User;
        }
        if let Some(value) = cluster.max_khz {
            max_khz = value;
            source = Source::User;
        }
        if cluster.governor.is_some() {
            governor = cluster.governor.clone();
            source = Source::User;
        }
    }
    if let Some(cluster) = app {
        if let Some(value) = cluster.min_khz {
            min_khz = value;
            source = Source::AppRule;
        }
        if let Some(value) = cluster.max_khz {
            max_khz = value;
            source = Source::AppRule;
        }
        if cluster.governor.is_some() {
            governor = cluster.governor.clone();
            source = Source::AppRule;
        }
    }

    if curves_enabled {
        if let Some(stage) = input.profile.curves.cpu.stages.get(input.curve_stages.cpu) {
            let pct = curve::stage_cap_pct(
                stage.freq_cap_pct,
                stage.per_cluster_pct.as_ref(),
                state.policy,
            );
            let cap = cap_by_pct(cpuinfo_max, pct);
            if cap < max_khz {
                max_khz = cap;
                if source == Source::Stock || source == Source::User {
                    source = Source::Curve;
                }
            }
        }
    }

    if failsafe_cooling {
        let safe = cap_by_pct(cpuinfo_max, input.profile.failsafe.safe_freq_pct);
        if safe < max_khz {
            max_khz = safe;
            source = Source::Failsafe;
        }
    }

    let (min_khz, max_khz) = clamp_range(&state.available_freqs, min_khz, max_khz);
    if max_khz == 0 {
        notes.push(format!("policy {} 沒有可讀頻點，略過", state.policy));
        return None;
    }
    Some(ClusterTarget {
        policy: state.policy,
        min_khz,
        max_khz,
        governor,
        source,
    })
}

fn resolve_gpu(
    input: &ResolveInput<'_>,
    curves_enabled: bool,
    failsafe_cooling: bool,
    notes: &mut Vec<String>,
) -> Option<GpuTarget> {
    let app_gpu = input.app_rule.and_then(|rule| rule.gpu.as_ref());
    let wanted = input.profile.gpu.enabled
        || app_gpu.is_some()
        || (curves_enabled && input.profile.curves.gpu.enabled)
        || failsafe_cooling;
    if !wanted {
        return None;
    }
    if !input.platform.gpu.available() {
        notes.push("GPU 後端不可用，已略過 GPU 目標".to_string());
        return None;
    }
    let (state_min, state_max) = input
        .telemetry
        .gpu
        .as_ref()
        .map(|state| (state.min_khz.unwrap_or(0), state.max_khz.unwrap_or(0)))
        .unwrap_or((0, 0));

    let mut min_khz = state_min;
    let mut max_khz = state_max;
    if let Some(value) = input.profile.gpu.min_khz {
        min_khz = value;
    }
    if let Some(value) = input.profile.gpu.max_khz {
        max_khz = value;
    }
    let mut governor = input.profile.gpu.governor.clone();
    let mut source = if input.profile.gpu.enabled {
        Source::User
    } else {
        Source::Stock
    };

    if let Some(gpu) = app_gpu {
        if let Some(value) = gpu.min_khz {
            min_khz = value;
        }
        if let Some(value) = gpu.max_khz {
            max_khz = value;
        }
        if gpu.governor.is_some() {
            governor = gpu.governor.clone();
        }
        source = Source::AppRule;
    }

    let base_max = if max_khz > 0 { max_khz } else { state_max };
    if curves_enabled {
        if let Some(stage) = input.profile.curves.gpu.stages.get(input.curve_stages.gpu) {
            let cap = cap_by_pct(base_max, stage.freq_cap_pct);
            if cap > 0 && cap < max_khz {
                max_khz = cap;
                if source == Source::Stock || source == Source::User {
                    source = Source::Curve;
                }
            }
        }
    }
    if failsafe_cooling && max_khz > 0 {
        let safe = cap_by_pct(base_max, input.profile.failsafe.safe_freq_pct);
        if safe < max_khz {
            max_khz = safe;
            source = Source::Failsafe;
        }
    }
    if max_khz == 0 {
        notes.push("GPU 沒有可讀的最高頻率，已略過".to_string());
        return None;
    }
    if min_khz > max_khz {
        min_khz = max_khz;
    }
    Some(GpuTarget {
        min_khz,
        max_khz,
        governor,
        source,
    })
}

fn resolve_charge(
    input: &ResolveInput<'_>,
    curves_enabled: bool,
    failsafe_cooling: bool,
) -> Option<i64> {
    let mut charge = None;
    if curves_enabled {
        if let Some(stage) = input
            .profile
            .curves
            .battery
            .stages
            .get(input.curve_stages.battery)
        {
            charge = stage.charge_current_ma;
        }
    }
    if failsafe_cooling {
        let cap = charge.map_or(FAILSAFE_CHARGE_MA, |value| value.min(FAILSAFE_CHARGE_MA));
        charge = Some(cap);
    }
    charge
}

/// 解析出這一刻的目標值。
pub fn resolve(input: &ResolveInput<'_>) -> Resolved {
    let mut notes = Vec::new();
    let failsafe_cooling = matches!(
        input.failsafe.phase,
        FailsafePhase::Cooling | FailsafePhase::Triggered
    );
    let mode = input
        .app_rule
        .and_then(|rule| rule.thermal_mode.as_deref())
        .and_then(ThermalMode::parse)
        .unwrap_or(input.mode);
    let curves_enabled = mode == ThermalMode::Custom
        && (input.profile.curves.cpu.enabled
            || input.profile.curves.gpu.enabled
            || input.profile.curves.battery.enabled);

    let clusters: Vec<ClusterTarget> = input
        .telemetry
        .cpu
        .clusters
        .iter()
        .filter_map(|state| {
            resolve_cluster(input, state, curves_enabled, failsafe_cooling, &mut notes)
        })
        .collect();

    let gpu = resolve_gpu(input, curves_enabled, failsafe_cooling, &mut notes);
    let charge_current_ma = resolve_charge(input, curves_enabled, failsafe_cooling);

    let mut cores = Vec::new();
    for core in &input.profile.cpu.cores {
        let Some(online) = core.online else {
            continue;
        };
        if core.id == 0 && !online {
            notes.push("cpu0 不可下線，已忽略".to_string());
            continue;
        }
        cores.push(CoreTarget {
            cpu: core.id,
            online,
            source: Source::User,
        });
    }

    if failsafe_cooling {
        notes.push("熔斷冷卻鎖定中：已限制頻率與充電電流".to_string());
    }

    Resolved {
        clusters,
        gpu,
        cores,
        charge_current_ma,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppRule, CoreConfig, Profile};
    use crate::control::failsafe::{FailsafePhase, FailsafeState};
    use crate::platform::{
        Cluster, CpusetPaths, NoGpu, Platform, PlatformKind, ScreenKind, ScreenSource, SocInfo,
        ThermalMessage,
    };
    use crate::telemetry::{BatteryTelemetry, CpuTelemetry, Telemetry};

    fn platform() -> Platform {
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

    fn telemetry() -> Telemetry {
        Telemetry {
            sample_ms: 1,
            cpu: CpuTelemetry {
                load_pct: 10.0,
                clusters: vec![ClusterState {
                    policy: 0,
                    cpus: vec![0, 1, 2, 3],
                    present: true,
                    min_khz: 300_000,
                    max_khz: 2_100_000,
                    cur_khz: 1_200_000,
                    governor: "sugov_ext".to_string(),
                    available_freqs: vec![2_100_000, 1_800_000, 1_200_000, 300_000],
                    available_governors: vec!["sugov_ext".to_string(), "schedutil".to_string()],
                }],
                cores: Vec::new(),
            },
            gpu: None,
            battery: BatteryTelemetry::default(),
            screen_on: true,
            foreground: None,
            stat_total: 0,
            stat_idle: 0,
            zones: Vec::new(),
        }
    }

    fn cooling_state() -> FailsafeState {
        FailsafeState {
            phase: FailsafePhase::Cooling,
            ..FailsafeState::default()
        }
    }

    #[test]
    fn stock_mode_keeps_current_limits() {
        let profile = Profile::default();
        let platform = platform();
        let tele = telemetry();
        let failsafe = FailsafeState::default();
        let resolved = resolve(&ResolveInput {
            profile: &profile,
            telemetry: &tele,
            platform: &platform,
            failsafe: &failsafe,
            mode: ThermalMode::Stock,
            app_rule: None,
            curve_stages: CurveStages::default(),
        });
        assert_eq!(resolved.clusters.len(), 1);
        assert_eq!(resolved.clusters[0].max_khz, 2_100_000);
        assert_eq!(resolved.clusters[0].min_khz, 300_000);
        assert_eq!(resolved.clusters[0].source, Source::Stock);
        assert!(resolved.gpu.is_none());
        assert!(resolved.cores.is_empty());
    }

    #[test]
    fn custom_curve_caps_max_and_clamps_to_legal_freqs() {
        let profile = Profile::default();
        let platform = platform();
        let tele = telemetry();
        let failsafe = FailsafeState::default();
        let resolved = resolve(&ResolveInput {
            profile: &profile,
            telemetry: &tele,
            platform: &platform,
            failsafe: &failsafe,
            mode: ThermalMode::Custom,
            app_rule: None,
            // 85% of 2.1GHz = 1.785GHz → 合法頻點只能取 1.2GHz。
            curve_stages: CurveStages {
                cpu: 1,
                ..CurveStages::default()
            },
        });
        assert_eq!(resolved.clusters[0].max_khz, 1_200_000);
        assert_eq!(resolved.clusters[0].source, Source::Curve);
    }

    #[test]
    fn app_rule_overrides_global_lock() {
        let profile = Profile::default();
        let platform = platform();
        let tele = telemetry();
        let failsafe = FailsafeState::default();
        let app_rule = AppRule {
            pkg: "com.example.game".to_string(),
            cpu_clusters: vec![crate::config::ClusterConfig {
                policy: 0,
                min_khz: None,
                max_khz: Some(1_800_000),
                governor: None,
            }],
            ..AppRule::default()
        };
        let resolved = resolve(&ResolveInput {
            profile: &profile,
            telemetry: &tele,
            platform: &platform,
            failsafe: &failsafe,
            mode: ThermalMode::Stock,
            app_rule: Some(&app_rule),
            curve_stages: CurveStages::default(),
        });
        assert_eq!(resolved.clusters[0].max_khz, 1_800_000);
        assert_eq!(resolved.clusters[0].source, Source::AppRule);
    }

    #[test]
    fn failsafe_caps_everything_to_safe_frequency() {
        let profile = Profile::default();
        let platform = platform();
        let tele = telemetry();
        let failsafe = cooling_state();
        let resolved = resolve(&ResolveInput {
            profile: &profile,
            telemetry: &tele,
            platform: &platform,
            failsafe: &failsafe,
            mode: ThermalMode::Stock,
            app_rule: None,
            curve_stages: CurveStages::default(),
        });
        // 60% of 2.1GHz = 1.26GHz → 1.2GHz。
        assert_eq!(resolved.clusters[0].max_khz, 1_200_000);
        assert_eq!(resolved.clusters[0].source, Source::Failsafe);
        assert_eq!(resolved.charge_current_ma, Some(FAILSAFE_CHARGE_MA));
    }

    #[test]
    fn core_targets_never_take_cpu0_offline() {
        let profile = Profile {
            cpu: crate::config::CpuSection {
                clusters: Vec::new(),
                cores: vec![
                    CoreConfig {
                        id: 0,
                        online: Some(false),
                    },
                    CoreConfig {
                        id: 5,
                        online: Some(false),
                    },
                    CoreConfig {
                        id: 6,
                        online: None,
                    },
                ],
            },
            ..Profile::default()
        };
        let platform = platform();
        let tele = telemetry();
        let failsafe = FailsafeState::default();
        let resolved = resolve(&ResolveInput {
            profile: &profile,
            telemetry: &tele,
            platform: &platform,
            failsafe: &failsafe,
            mode: ThermalMode::Stock,
            app_rule: None,
            curve_stages: CurveStages::default(),
        });
        assert_eq!(resolved.cores.len(), 1);
        assert_eq!(resolved.cores[0].cpu, 5);
        assert!(!resolved.cores[0].online);
        assert!(resolved.notes.iter().any(|note| note.contains("cpu0")));
    }

    #[test]
    fn battery_curve_provides_charge_cap() {
        let profile = Profile::default();
        let platform = platform();
        let tele = telemetry();
        let failsafe = FailsafeState::default();
        let resolved = resolve(&ResolveInput {
            profile: &profile,
            telemetry: &tele,
            platform: &platform,
            failsafe: &failsafe,
            mode: ThermalMode::Custom,
            app_rule: None,
            curve_stages: CurveStages {
                battery: 1,
                ..CurveStages::default()
            },
        });
        assert_eq!(resolved.charge_current_ma, Some(3_000));
    }

    #[test]
    fn bypass_mode_disables_curves_but_keeps_failsafe() {
        let profile = Profile::default();
        let platform = platform();
        let tele = telemetry();
        let failsafe = FailsafeState::default();
        let resolved = resolve(&ResolveInput {
            profile: &profile,
            telemetry: &tele,
            platform: &platform,
            failsafe: &failsafe,
            mode: ThermalMode::Bypass,
            app_rule: None,
            curve_stages: CurveStages {
                cpu: 3,
                battery: 2,
                ..CurveStages::default()
            },
        });
        // 旁路模式不套曲線：維持目前上限、沒有充電限制。
        assert_eq!(resolved.clusters[0].max_khz, 2_100_000);
        assert_eq!(resolved.charge_current_ma, None);
    }

    #[test]
    fn gpu_target_absent_when_backend_unavailable() {
        let profile = Profile {
            gpu: crate::config::GpuSection {
                enabled: true,
                ..crate::config::GpuSection::default()
            },
            ..Profile::default()
        };
        let platform = platform();
        let tele = telemetry();
        let failsafe = FailsafeState::default();
        let resolved = resolve(&ResolveInput {
            profile: &profile,
            telemetry: &tele,
            platform: &platform,
            failsafe: &failsafe,
            mode: ThermalMode::Stock,
            app_rule: None,
            curve_stages: CurveStages::default(),
        });
        assert!(resolved.gpu.is_none());
        assert!(resolved.notes.iter().any(|note| note.contains("GPU")));
    }
}
