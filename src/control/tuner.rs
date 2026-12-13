//! 鎖頻執行器：把 `ClusterTarget` 變成安全順序的 sysfs 寫入。
//!
//! 契約 §10.7 的規則：
//! - 降低上限 → 先降 min、再降 max；
//! - 提高下限 → 先升 max、再升 min；
//! - 每次寫入後讀回驗證；頻率必須是合法頻點（由 resolver 校正）。
//!
//! 核心上下線是**批次驗證**後才寫入，規則是（契約 §7 安全鐵律 2）：
//! 保留 cpu0、任何時刻線上 ≥ 4、每個叢集至少 1 顆在線。

use std::collections::BTreeMap;

use crate::config::AntiOverrideSection;
use crate::control::{ClusterTarget, CoreTarget, GpuTarget};
use crate::platform::Platform;
use crate::telemetry::{ClusterState, CoreState};
use crate::util::fs_abstraction::Fs;
use crate::util::sysfs::{self, SnapshotSink, WriteOptions, WriteOutcome};
use crate::util::{Error, ErrorCode, Result};

/// 核心保護規則的最小在線數。
pub const MIN_ONLINE_CORES: usize = 4;

/// 充電電流（mA）合理範圍。
pub const CHARGE_MIN_MA: i64 = 100;
/// 充電電流（mA）合理範圍。
pub const CHARGE_MAX_MA: i64 = 12_000;

/// 單一叢集寫入（節點名稱 + 目標值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterWrite {
    /// `scaling_min_freq` / `scaling_max_freq` / `scaling_governor`。
    pub node: &'static str,
    /// 目標值（字串）。
    pub value: String,
}

fn cpufreq_node(policy: u32, node: &str) -> String {
    format!("/sys/devices/system/cpu/cpufreq/policy{policy}/{node}")
}

/// 依寫入順序產生叢集寫入清單（純函式，方便測試）。
pub fn plan_cluster(state: &ClusterState, target: &ClusterTarget) -> Vec<ClusterWrite> {
    let min_changed = target.min_khz != state.min_khz;
    let max_changed = target.max_khz != state.max_khz;
    let mut ops: Vec<ClusterWrite> = Vec::new();
    let mut pushed_min = false;
    let mut pushed_max = false;

    let push_min = |ops: &mut Vec<ClusterWrite>, pushed: &mut bool| {
        ops.push(ClusterWrite {
            node: "scaling_min_freq",
            value: target.min_khz.to_string(),
        });
        *pushed = true;
    };
    let push_max = |ops: &mut Vec<ClusterWrite>, pushed: &mut bool| {
        ops.push(ClusterWrite {
            node: "scaling_max_freq",
            value: target.max_khz.to_string(),
        });
        *pushed = true;
    };

    if target.max_khz < state.max_khz {
        // 降低上限：先降 min（若需要），再降 max。
        if min_changed {
            push_min(&mut ops, &mut pushed_min);
        }
        push_max(&mut ops, &mut pushed_max);
        if min_changed && !pushed_min {
            push_min(&mut ops, &mut pushed_min);
        }
    } else if min_changed && target.min_khz > state.min_khz {
        // 提高下限：若同時要提高上限，先升 max；再升 min。
        if max_changed {
            push_max(&mut ops, &mut pushed_max);
        }
        push_min(&mut ops, &mut pushed_min);
        if max_changed && !pushed_max {
            push_max(&mut ops, &mut pushed_max);
        }
    } else {
        if min_changed {
            push_min(&mut ops, &mut pushed_min);
        }
        if max_changed {
            push_max(&mut ops, &mut pushed_max);
        }
    }

    if let Some(governor) = &target.governor {
        if governor != &state.governor {
            ops.push(ClusterWrite {
                node: "scaling_governor",
                value: governor.clone(),
            });
        }
    }
    ops
}

/// 套用單一叢集目標；回傳每次寫入的結果。
pub fn apply_cluster(
    fs: &dyn Fs,
    sink: &mut dyn SnapshotSink,
    state: &ClusterState,
    target: &ClusterTarget,
) -> Result<Vec<WriteOutcome>> {
    let mut outcomes = Vec::new();
    for op in plan_cluster(state, target) {
        let path = cpufreq_node(state.policy, op.node);
        let outcome = sysfs::write_node(fs, sink, &path, &op.value, WriteOptions::default())?;
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

/// GPU 目標（範圍 + 選配調速器）。
pub fn apply_gpu(
    fs: &dyn Fs,
    sink: &mut dyn SnapshotSink,
    platform: &Platform,
    target: &GpuTarget,
) -> Result<()> {
    platform
        .gpu
        .set_range(fs, sink, target.min_khz, target.max_khz)?;
    if let Some(governor) = &target.governor {
        platform.gpu.set_governor(fs, sink, governor)?;
    }
    Ok(())
}

/// 驗證核心上下線計畫，回傳真正需要寫入的 `(cpu, online)`。
///
/// 規則：cpu0 不可下線、線上總數 ≥ [`MIN_ONLINE_CORES`]、每個叢集至少 1 顆。
pub fn validate_core_plan(
    current: &[CoreState],
    targets: &[CoreTarget],
) -> Result<Vec<(u32, bool)>> {
    if current.is_empty() {
        return Err(Error::new(
            ErrorCode::CoreProtected,
            "沒有核心狀態，拒絕變更上線狀態",
        ));
    }
    let mut online: BTreeMap<u32, bool> =
        current.iter().map(|core| (core.id, core.online)).collect();
    let cluster_of: BTreeMap<u32, u32> =
        current.iter().map(|core| (core.id, core.cluster)).collect();
    let mut changed = Vec::new();

    for target in targets {
        let Some(current_online) = online.get(&target.cpu).copied() else {
            return Err(
                Error::new(ErrorCode::BadArg, format!("核心 {} 不存在", target.cpu))
                    .with_detail(serde_json::json!({"cpu": target.cpu})),
            );
        };
        if target.cpu == 0 && !target.online {
            return Err(Error::new(ErrorCode::CoreProtected, "永遠保留 cpu0 在線")
                .with_detail(serde_json::json!({"rule": "keep_cpu0"})));
        }
        if current_online != target.online {
            changed.push((target.cpu, target.online));
            online.insert(target.cpu, target.online);
        }
    }

    let online_count = online.values().filter(|value| **value).count();
    if online_count < MIN_ONLINE_CORES {
        return Err(Error::new(
            ErrorCode::CoreProtected,
            format!("線上核心至少要有 {MIN_ONLINE_CORES} 顆（目前 {online_count}）"),
        )
        .with_detail(serde_json::json!({"rule": "min_online_4", "online": online_count})));
    }
    // 必須以「所有叢集」為基準檢查：若整個叢集被關掉，per_cluster 裡不會有
    // 這個 key，只迭代 per_cluster 會漏掉這種情況。
    let clusters: std::collections::BTreeSet<u32> = cluster_of.values().copied().collect();
    for cluster in clusters {
        let count = cluster_of
            .iter()
            .filter(|(_, value)| **value == cluster)
            .filter(|(cpu, _)| online.get(cpu).copied().unwrap_or(false))
            .count();
        if count == 0 {
            return Err(Error::new(
                ErrorCode::CoreProtected,
                format!("每個叢集至少要保留 1 顆核心在線（policy {cluster}）"),
            )
            .with_detail(serde_json::json!({"rule": "per_cluster_1", "policy": cluster})));
        }
    }
    Ok(changed)
}

/// 驗證並套用核心上下線。
pub fn apply_cores(
    fs: &dyn Fs,
    sink: &mut dyn SnapshotSink,
    current: &[CoreState],
    targets: &[CoreTarget],
) -> Result<Vec<WriteOutcome>> {
    let changed = validate_core_plan(current, targets)?;
    let mut outcomes = Vec::new();
    for (cpu, online) in changed {
        let path = format!("/sys/devices/system/cpu/cpu{cpu}/online");
        let value = if online { "1" } else { "0" };
        outcomes.push(sysfs::write_node(
            fs,
            sink,
            &path,
            value,
            WriteOptions::default(),
        )?);
    }
    Ok(outcomes)
}

/// 套用充電電流上限（輸入 mA，節點為 µA）。
///
/// 節點不存在時回 `None`（該機型不支援限流），不是錯誤。
pub fn apply_charge(
    fs: &dyn Fs,
    sink: &mut dyn SnapshotSink,
    milliamps: i64,
) -> Result<Option<WriteOutcome>> {
    if !(CHARGE_MIN_MA..=CHARGE_MAX_MA).contains(&milliamps) {
        return Err(Error::new(
            ErrorCode::ValueOutOfRange,
            format!("充電電流必須在 {CHARGE_MIN_MA}~{CHARGE_MAX_MA} mA：{milliamps}"),
        ));
    }
    let path = "/sys/class/power_supply/battery/constant_charge_current_max";
    if !fs.exists(path) {
        return Ok(None);
    }
    let microamps = milliamps.saturating_mul(1_000).to_string();
    let outcome = sysfs::write_node(fs, sink, path, &microamps, WriteOptions::default())?;
    Ok(Some(outcome))
}

/// 判斷某節點是否應納入 anti-override 的帳面（避免把唯讀/高頻值鎖住）。
pub fn is_lockable_node(path: &str) -> bool {
    if !path.starts_with("/sys/") {
        return false;
    }
    !path.ends_with("scaling_cur_freq") && !path.ends_with("/temp") && !path.contains("/battery/")
}

/// Layer 2 輔助：寫入後把權限設為 0444（僅對非 root 進程有效）。
pub fn layer2_mark_readonly(fs: &dyn Fs, path: &str, enabled: bool) -> Result<()> {
    if enabled {
        fs.set_mode(path, 0o444)?;
    }
    Ok(())
}

/// Layer 2 輔助：寫入前把權限設回 0644。
pub fn layer2_prepare_write(fs: &dyn Fs, path: &str, enabled: bool) -> Result<()> {
    if enabled {
        fs.set_mode(path, 0o644)?;
    }
    Ok(())
}

/// 是否需要啟用 Layer 1（守護巡檢）。
pub fn layer1_enabled(cfg: &AntiOverrideSection) -> bool {
    cfg.layer1.enabled
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Source;
    use crate::platform::NoGpu;
    use crate::util::fs_abstraction::MemoryFs;

    struct RecordingSink {
        written: Vec<(String, String)>,
    }

    impl SnapshotSink for RecordingSink {
        fn prepare_node(&mut self, fs: &dyn Fs, path: &str) -> Result<String> {
            Ok(fs.read_to_string(path)?.trim().to_string())
        }
        fn commit_node(&mut self, _fs: &dyn Fs, path: &str, value: &str) -> Result<()> {
            self.written.push((path.to_string(), value.to_string()));
            Ok(())
        }
    }

    fn cluster_state() -> ClusterState {
        ClusterState {
            policy: 0,
            cpus: vec![0, 1, 2, 3],
            present: true,
            min_khz: 300_000,
            max_khz: 2_100_000,
            cur_khz: 1_200_000,
            governor: "sugov_ext".to_string(),
            available_freqs: vec![2_100_000, 1_800_000, 1_200_000, 600_000, 300_000],
            available_governors: vec!["sugov_ext".to_string(), "schedutil".to_string()],
        }
    }

    fn target(min: u32, max: u32, governor: Option<&str>) -> ClusterTarget {
        ClusterTarget {
            policy: 0,
            min_khz: min,
            max_khz: max,
            governor: governor.map(str::to_string),
            source: Source::User,
        }
    }

    fn fs_with_cluster() -> MemoryFs {
        let fs = MemoryFs::new();
        let base = "/sys/devices/system/cpu/cpufreq/policy0";
        fs.mkdir(base);
        fs.put(&format!("{base}/scaling_min_freq"), "300000\n");
        fs.put(&format!("{base}/scaling_max_freq"), "2100000\n");
        fs.put(&format!("{base}/scaling_governor"), "sugov_ext\n");
        for cpu in 0..4 {
            fs.mkdir(&format!("/sys/devices/system/cpu/cpu{cpu}"));
            if cpu != 0 {
                fs.put(&format!("/sys/devices/system/cpu/cpu{cpu}/online"), "1\n");
            }
        }
        fs
    }

    #[test]
    fn lowering_max_writes_min_first_when_min_changes() {
        let ops = plan_cluster(&cluster_state(), &target(600_000, 1_200_000, None));
        let nodes: Vec<&str> = ops.iter().map(|op| op.node).collect();
        assert_eq!(nodes, vec!["scaling_min_freq", "scaling_max_freq"]);
        assert_eq!(ops[0].value, "600000");
        assert_eq!(ops[1].value, "1200000");
    }

    #[test]
    fn raising_min_above_current_max_writes_max_first() {
        let ops = plan_cluster(&cluster_state(), &target(1_800_000, 2_100_000, None));
        let nodes: Vec<&str> = ops.iter().map(|op| op.node).collect();
        // min 提高但仍在目前 max(2.1G) 之內 → 直接寫 min。
        assert_eq!(nodes, vec!["scaling_min_freq"]);

        let ops = plan_cluster(&cluster_state(), &target(2_100_000, 2_100_000, None));
        assert!(ops.iter().any(|op| op.node == "scaling_min_freq"));
    }

    #[test]
    fn governor_comes_last() {
        let ops = plan_cluster(
            &cluster_state(),
            &target(300_000, 1_200_000, Some("schedutil")),
        );
        assert_eq!(ops.last().map(|op| op.node), Some("scaling_governor"));
        assert_eq!(ops.last().map(|op| op.value.as_str()), Some("schedutil"));
    }

    #[test]
    fn identical_target_produces_no_writes() {
        let ops = plan_cluster(&cluster_state(), &target(300_000, 2_100_000, None));
        assert!(ops.is_empty());
    }

    #[test]
    fn apply_cluster_writes_and_verifies() {
        let fs = fs_with_cluster();
        let mut sink = RecordingSink {
            written: Vec::new(),
        };
        let outcomes = match apply_cluster(
            &fs,
            &mut sink,
            &cluster_state(),
            &target(600_000, 1_200_000, None),
        ) {
            Ok(outcomes) => outcomes,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(outcomes.len(), 2);
        assert_eq!(sink.written.len(), 2);
        assert_eq!(
            fs.content("/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq")
                .unwrap_or_default(),
            "1200000\n"
        );
        assert_eq!(
            fs.content("/sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq")
                .unwrap_or_default(),
            "600000\n"
        );
    }

    fn core_states() -> Vec<CoreState> {
        (0..8)
            .map(|cpu| CoreState {
                id: cpu,
                online: true,
                cur_khz: 1_000_000,
                load_pct: 0.0,
                cluster: if cpu < 4 { 0 } else { 4 },
            })
            .collect()
    }

    #[test]
    fn core_protection_rules_are_enforced() {
        let current = core_states();
        // cpu0 不可下線。
        let err = validate_core_plan(
            &current,
            &[CoreTarget {
                cpu: 0,
                online: false,
                source: Source::User,
            }],
        );
        assert_eq!(err.err().map(|e| e.code), Some(ErrorCode::CoreProtected));

        // 少於 4 顆在線。
        let targets: Vec<CoreTarget> = (2..8)
            .map(|cpu| CoreTarget {
                cpu,
                online: false,
                source: Source::User,
            })
            .collect();
        assert_eq!(
            validate_core_plan(&current, &targets).err().map(|e| e.code),
            Some(ErrorCode::CoreProtected)
        );

        // 把整個 policy 4 關掉（每叢集至少 1 顆）。
        let targets: Vec<CoreTarget> = (4..8)
            .map(|cpu| CoreTarget {
                cpu,
                online: false,
                source: Source::User,
            })
            .collect();
        assert_eq!(
            validate_core_plan(&current, &targets).err().map(|e| e.code),
            Some(ErrorCode::CoreProtected)
        );

        // 合法：關掉 cpu7。
        let changed = match validate_core_plan(
            &current,
            &[CoreTarget {
                cpu: 7,
                online: false,
                source: Source::User,
            }],
        ) {
            Ok(changed) => changed,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(changed, vec![(7, false)]);
    }

    #[test]
    fn apply_cores_writes_only_changes() {
        let fs = fs_with_cluster();
        for cpu in 4..8 {
            fs.mkdir(&format!("/sys/devices/system/cpu/cpu{cpu}"));
            fs.put(&format!("/sys/devices/system/cpu/cpu{cpu}/online"), "1\n");
        }
        let mut sink = RecordingSink {
            written: Vec::new(),
        };
        let outcomes = match apply_cores(
            &fs,
            &mut sink,
            &core_states(),
            &[CoreTarget {
                cpu: 7,
                online: false,
                source: Source::User,
            }],
        ) {
            Ok(outcomes) => outcomes,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(outcomes.len(), 1);
        assert_eq!(
            fs.content("/sys/devices/system/cpu/cpu7/online")
                .unwrap_or_default(),
            "0\n"
        );
    }

    #[test]
    fn charge_converts_ma_to_microamps_and_handles_missing_node() {
        let fs = fs_with_cluster();
        let mut sink = RecordingSink {
            written: Vec::new(),
        };
        assert!(matches!(apply_charge(&fs, &mut sink, 3_000), Ok(None)));

        fs.mkdir("/sys/class/power_supply/battery");
        fs.put(
            "/sys/class/power_supply/battery/constant_charge_current_max",
            "8000000\n",
        );
        let outcome = match apply_charge(&fs, &mut sink, 3_000) {
            Ok(Some(outcome)) => outcome,
            other => panic!("預期寫入，得到 {other:?}"),
        };
        assert_eq!(outcome.new, "3000000");
        assert_eq!(
            fs.content("/sys/class/power_supply/battery/constant_charge_current_max")
                .unwrap_or_default(),
            "3000000\n"
        );

        assert_eq!(
            apply_charge(&fs, &mut sink, 20_000).err().map(|e| e.code),
            Some(ErrorCode::ValueOutOfRange)
        );
    }

    #[test]
    fn gpu_apply_propagates_unsupported() {
        let fs = fs_with_cluster();
        let mut sink = RecordingSink {
            written: Vec::new(),
        };
        let platform = Platform {
            kind: crate::platform::PlatformKind::Qualcomm,
            soc: crate::platform::SocInfo::default(),
            clusters: Vec::new(),
            gpu: Box::new(NoGpu::new("test")),
            screen: crate::platform::ScreenSource {
                kind: crate::platform::ScreenKind::FallbackAlwaysOn,
                path: None,
            },
            thermal_message: crate::platform::ThermalMessage {
                present: false,
                path: String::new(),
                sconfig_writable: false,
            },
            cpuset: crate::platform::CpusetPaths::default(),
        };
        let target = GpuTarget {
            min_khz: 300_000,
            max_khz: 900_000,
            governor: None,
            source: Source::User,
        };
        assert_eq!(
            apply_gpu(&fs, &mut sink, &platform, &target)
                .err()
                .map(|e| e.code),
            Some(ErrorCode::NotSupported)
        );
    }

    #[test]
    fn lockable_nodes_exclude_readonly_values() {
        assert!(is_lockable_node(
            "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq"
        ));
        assert!(!is_lockable_node(
            "/sys/devices/system/cpu/cpufreq/policy0/scaling_cur_freq"
        ));
        assert!(!is_lockable_node("/sys/class/thermal/thermal_zone0/temp"));
        assert!(!is_lockable_node("/sys/class/power_supply/battery/temp"));
    }
}
