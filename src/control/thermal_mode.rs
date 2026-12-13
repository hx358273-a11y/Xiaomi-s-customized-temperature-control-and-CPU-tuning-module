//! 溫控模式交易與旁路（溫控解除）四級流程。
//!
//! 契約 §4.2、§9.1：
//! `stock`（不干預）／`custom`（自訂曲線）／`bypass`（溫控解除）。
//! 旁路由輕到重四級，每一級都必須可獨立還原：
//! 1. `thermal_message/sconfig`；
//! 2. `thermal_zone*/mode`（或 `policy`）；
//! 3. `ctl.stop` 溫控服務；
//! 4. （選用）bind mount 覆蓋溫控設定檔。
//!
//! 進入旁路前必須有風險確認（`acknowledged`）；任何一級失敗都會**逆序回滾**
//! 已完成的部分，並回報 `rollback_performed`。
//! 退出旁路只還原旁路動過的東西（`/sys/class/thermal/*` 節點、服務、掛載），
//! **不會**動到使用者的 CPU 鎖頻（那是 `reset-all` 的職責）。

use serde::Serialize;

use crate::config::{paths, Profile};
use crate::platform::Platform;
use crate::service::ctl::{self, PropRunner};
use crate::snapshot::Snapshot;
use crate::util::fs_abstraction::Fs;
use crate::util::mount;
use crate::util::sysfs::{self, WriteOptions};
use crate::util::{Error, ErrorCode, Result};

/// 小米溫控節點。
pub const THERMAL_MESSAGE: &str = "/sys/class/thermal/thermal_message";
/// 影子檔根目錄。
pub const SHADOW_DIR: &str = "/data/adb/hyper_core_tuner/shadow";

/// 單一步驟結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModeStep {
    /// 級別（1~4）。
    pub step: u8,
    /// 名稱。
    pub name: String,
    /// 是否成功。
    pub ok: bool,
    /// 說明。
    pub detail: String,
}

impl ModeStep {
    fn new(step: u8, name: &str, ok: bool, detail: impl Into<String>) -> Self {
        Self {
            step,
            name: name.to_string(),
            ok,
            detail: detail.into(),
        }
    }
}

/// 進入旁路的結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BypassReport {
    /// 各級結果。
    pub steps: Vec<ModeStep>,
    /// 是否因失敗而回滾。
    pub rollback_performed: bool,
    /// 是否真的處於旁路。
    pub active: bool,
    /// 失敗原因（若有的話）。
    pub error: Option<String>,
}

/// 退出旁路的結果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BypassExitReport {
    /// 還原的節點數。
    pub restored_nodes: usize,
    /// 還原的服務數。
    pub restored_services: usize,
    /// 卸載的掛載數。
    pub unmounted: usize,
    /// 失敗項目。
    pub failures: Vec<String>,
}

/// 旁路流程需要的環境。
pub struct BypassContext<'a> {
    /// 檔案系統。
    pub fs: &'a dyn Fs,
    /// 快照（寫入前落盤）。
    pub snapshot: &'a mut Snapshot,
    /// 屬性讀寫（服務控制）。
    pub props: &'a mut dyn PropRunner,
    /// 平台（未直接使用，保留給未來的 GPU/溫控整合）。
    pub platform: &'a Platform,
}

fn zone_writable(fs: &dyn Fs, path: &str) -> bool {
    fs.metadata(path)
        .map(|meta| !meta.is_dir && (meta.mode & 0o222) != 0)
        .unwrap_or(false)
}

fn write_bypass_node(ctx: &mut BypassContext<'_>, path: &str, value: &str) -> Result<()> {
    sysfs::write_node(ctx.fs, ctx.snapshot, path, value, WriteOptions::default())?;
    Ok(())
}

fn step_sconfig(ctx: &mut BypassContext<'_>, profile: &Profile) -> Result<ModeStep> {
    let Some(value) = profile.thermal.bypass.sconfig else {
        return Ok(ModeStep::new(1, "sconfig", true, "未設定，略過"));
    };
    let path = format!("{THERMAL_MESSAGE}/sconfig");
    if !ctx.fs.exists(&path) {
        return Ok(ModeStep::new(
            1,
            "sconfig",
            true,
            "此機型沒有 sconfig 節點，略過",
        ));
    }
    write_bypass_node(ctx, &path, &value.to_string())?;
    Ok(ModeStep::new(1, "sconfig", true, format!("已寫入 {value}")))
}

fn step_zones(ctx: &mut BypassContext<'_>, profile: &Profile) -> Result<ModeStep> {
    if !profile.thermal.bypass.disable_zones {
        return Ok(ModeStep::new(2, "zones", true, "設定為不停用，略過"));
    }
    let metas = crate::telemetry::thermal::enumerate_zones(ctx.fs);
    let mut disabled = 0usize;
    let mut skipped = 0usize;
    for meta in metas {
        let mode_path = format!("{}/mode", meta.base);
        if ctx.fs.exists(&mode_path) {
            if !zone_writable(ctx.fs, &mode_path) {
                skipped += 1;
                continue;
            }
            write_bypass_node(ctx, &mode_path, "disabled")?;
            disabled += 1;
            continue;
        }
        let policy_path = format!("{}/policy", meta.base);
        if ctx.fs.exists(&policy_path) && zone_writable(ctx.fs, &policy_path) {
            write_bypass_node(ctx, &policy_path, "user_space")?;
            disabled += 1;
        } else {
            skipped += 1;
        }
    }
    Ok(ModeStep::new(
        2,
        "zones",
        true,
        format!("已停用 {disabled} 個 zone（略過 {skipped}）"),
    ))
}

fn step_services(ctx: &mut BypassContext<'_>, profile: &Profile) -> Result<ModeStep> {
    if !profile.thermal.bypass.stop_services {
        return Ok(ModeStep::new(3, "services", true, "設定為不停用，略過"));
    }
    let services = ctl::scan_thermal_services(ctx.fs, &mut *ctx.props)?;
    let mut stopped = 0usize;
    for service in services.iter().filter(|service| service.running()) {
        ctx.snapshot
            .prepare_service(ctx.fs, &service.name, "running")?;
        ctl::stop(&mut *ctx.props, &service.name)?;
        ctx.snapshot.mark_service_stopped(ctx.fs, &service.name)?;
        stopped += 1;
    }
    let total = services.len();
    Ok(ModeStep::new(
        3,
        "services",
        true,
        format!("已停止 {stopped}/{total} 個溫控服務"),
    ))
}

fn step_shadow_conf(ctx: &mut BypassContext<'_>, profile: &Profile) -> Result<ModeStep> {
    if !profile.thermal.bypass.shadow_conf {
        return Ok(ModeStep::new(4, "shadow_conf", true, "未啟用，略過"));
    }
    if !mount::is_global_mount_ns() {
        return Err(Error::new(
            ErrorCode::NsNotGlobal,
            "不在全域 mount namespace，無法安全掛載溫控設定檔",
        ));
    }
    let mut mounted = 0usize;
    let mut skipped = 0usize;
    if let Ok(entries) = ctx.fs.read_dir("/vendor/etc") {
        for entry in entries {
            let name = entry.name.to_ascii_lowercase();
            if !name.contains("thermal") || !name.ends_with(".conf") {
                continue;
            }
            let shadow = format!("{SHADOW_DIR}/{}", entry.name);
            if !ctx.fs.exists(&shadow) {
                skipped += 1;
                continue;
            }
            ctx.snapshot
                .prepare_mount(ctx.fs, &entry.path, &shadow, true)?;
            mount::bind_mount(&shadow, &entry.path)?;
            ctx.snapshot.mark_mounted(ctx.fs, &entry.path)?;
            mounted += 1;
        }
    }
    Ok(ModeStep::new(
        4,
        "shadow_conf",
        true,
        format!("已掛載 {mounted} 個設定檔（略過 {skipped} 個沒有影子檔的）"),
    ))
}

fn restore_bypass_items(ctx: &mut BypassContext<'_>) -> BypassExitReport {
    let mut report = BypassExitReport::default();

    for record in ctx.snapshot.nodes.iter_mut().rev() {
        if record.restored {
            continue;
        }
        if !record.path.starts_with("/sys/class/thermal/") {
            continue;
        }
        match sysfs::restore_node(ctx.fs, &record.path, &record.value) {
            Ok(()) => {
                record.restored = true;
                record.pending = false;
                report.restored_nodes += 1;
            }
            Err(err) => report
                .failures
                .push(format!("{}：{}", record.path, err.message)),
        }
    }

    let mut restored_services = 0usize;
    for service in ctx.snapshot.services.iter_mut() {
        if service.restored {
            continue;
        }
        match ctl::start(&mut *ctx.props, &service.name) {
            Ok(_) => {
                service.restored = true;
                restored_services += 1;
            }
            Err(err) => report
                .failures
                .push(format!("{}：{}", service.name, err.message)),
        }
    }
    report.restored_services = restored_services;

    for record in ctx.snapshot.mounts.iter_mut() {
        if record.umounted {
            continue;
        }
        match mount::umount(&record.target) {
            Ok(()) => {
                record.umounted = true;
                report.unmounted += 1;
            }
            Err(err) => report
                .failures
                .push(format!("{}：{}", record.target, err.message)),
        }
    }

    if let Err(err) = ctx.snapshot.save(ctx.fs, &paths::snapshot()) {
        report
            .failures
            .push(format!("快照儲存失敗：{}", err.message));
    }
    report
}

/// 進入旁路（溫控解除）。
pub fn enter_bypass(
    ctx: &mut BypassContext<'_>,
    profile: &Profile,
    acknowledged: bool,
) -> Result<BypassReport> {
    if !acknowledged {
        return Err(Error::new(
            ErrorCode::RiskNotAck,
            "進入溫控解除前必須完成風險確認",
        ));
    }
    let mut steps = Vec::new();
    let steps_spec: [fn(&mut BypassContext<'_>, &Profile) -> Result<ModeStep>; 4] =
        [step_sconfig, step_zones, step_services, step_shadow_conf];

    let mut failure: Option<String> = None;
    for (index, run) in steps_spec.into_iter().enumerate() {
        match run(ctx, profile) {
            Ok(step) => steps.push(step),
            Err(err) => {
                steps.push(ModeStep::new(
                    (index + 1) as u8,
                    "failed",
                    false,
                    err.message.clone(),
                ));
                failure = Some(err.message);
                break;
            }
        }
    }

    if let Some(message) = failure {
        let exit = restore_bypass_items(ctx);
        let detail = if exit.failures.is_empty() {
            format!(
                "{message}；已回滾（{} 節點 / {} 服務 / {} 掛載）",
                exit.restored_nodes, exit.restored_services, exit.unmounted
            )
        } else {
            format!("{message}；回滾有 {} 項失敗", exit.failures.len())
        };
        return Ok(BypassReport {
            steps,
            rollback_performed: true,
            active: false,
            error: Some(detail),
        });
    }

    Ok(BypassReport {
        steps,
        rollback_performed: false,
        active: true,
        error: None,
    })
}

/// 退出旁路：只還原旁路動過的東西。
pub fn exit_bypass(ctx: &mut BypassContext<'_>) -> BypassExitReport {
    restore_bypass_items(ctx)
}

/// 由 `ctl.stop` 後仍被系統拉起的服務數量判斷是否放棄（契約 §4.2 第 3 級）。
pub fn should_give_up_restarts(attempts: u32, max_attempts: u32) -> bool {
    attempts >= max_attempts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{
        CpusetPaths, NoGpu, PlatformKind, ScreenKind, ScreenSource, SocInfo, ThermalMessage,
    };
    use crate::service::ctl::PropRunner;
    use crate::util::fs_abstraction::MemoryFs;
    use std::collections::BTreeMap;

    struct FakeProps {
        values: BTreeMap<String, String>,
        calls: Vec<(String, String)>,
    }

    impl FakeProps {
        fn with(services: &[(&str, &str)]) -> Self {
            let mut values = BTreeMap::new();
            for (name, state) in services {
                values.insert(format!("init.svc.{name}"), state.to_string());
            }
            Self {
                values,
                calls: Vec::new(),
            }
        }
    }

    impl PropRunner for FakeProps {
        fn getprop(&mut self, key: &str) -> Result<String> {
            Ok(self.values.get(key).cloned().unwrap_or_default())
        }
        fn setprop(&mut self, key: &str, value: &str) -> Result<()> {
            self.calls.push((key.to_string(), value.to_string()));
            if key == "ctl.stop" {
                self.values
                    .insert(format!("init.svc.{value}"), "stopped".to_string());
            } else if key == "ctl.start" {
                self.values
                    .insert(format!("init.svc.{value}"), "running".to_string());
            }
            Ok(())
        }
    }

    fn platform() -> Platform {
        Platform {
            kind: PlatformKind::Qualcomm,
            soc: SocInfo::default(),
            clusters: Vec::new(),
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

    fn bypass_fs() -> MemoryFs {
        let fs = MemoryFs::new();
        fs.mkdir("/data/adb/hyper_core_tuner/state");
        fs.mkdir("/sys/class/thermal/thermal_zone0");
        fs.put("/sys/class/thermal/thermal_zone0/type", "gpuss-0-usr\n");
        fs.put("/sys/class/thermal/thermal_zone0/temp", "40000\n");
        fs.put("/sys/class/thermal/thermal_zone0/mode", "enabled\n");
        fs.mkdir("/sys/class/thermal/thermal_message");
        fs.put("/sys/class/thermal/thermal_message/sconfig", "0\n");
        fs
    }

    fn profile_with_sconfig(value: i32) -> Profile {
        let mut profile = Profile::default();
        profile.thermal.bypass.sconfig = Some(value);
        profile
    }

    fn run_enter(
        fs: &MemoryFs,
        profile: &Profile,
        props: &mut FakeProps,
        ack: bool,
    ) -> (Result<BypassReport>, Snapshot) {
        let mut snapshot = Snapshot::new();
        let platform = platform();
        let mut ctx = BypassContext {
            fs,
            snapshot: &mut snapshot,
            props,
            platform: &platform,
        };
        let result = enter_bypass(&mut ctx, profile, ack);
        (result, snapshot)
    }

    #[test]
    fn requires_risk_acknowledgement() {
        let fs = bypass_fs();
        let mut props = FakeProps::with(&[("mi_thermald", "running")]);
        let profile = Profile::default();
        let (result, _snapshot) = run_enter(&fs, &profile, &mut props, false);
        assert_eq!(
            result.err().map(|err| err.code),
            Some(ErrorCode::RiskNotAck)
        );
        assert!(props.calls.is_empty());
    }

    #[test]
    fn bypass_disables_zones_stops_services_and_writes_sconfig() {
        let fs = bypass_fs();
        let mut props = FakeProps::with(&[("mi_thermald", "running")]);
        let profile = profile_with_sconfig(10);
        let (result, mut snapshot) = run_enter(&fs, &profile, &mut props, true);
        let report = match result {
            Ok(report) => report,
            Err(err) => panic!("{err}"),
        };
        assert!(report.active);
        assert!(!report.rollback_performed);
        assert_eq!(report.steps.len(), 4);
        assert_eq!(
            fs.content("/sys/class/thermal/thermal_zone0/mode")
                .unwrap_or_default(),
            "disabled\n"
        );
        assert_eq!(
            fs.content("/sys/class/thermal/thermal_message/sconfig")
                .unwrap_or_default(),
            "10\n"
        );
        assert!(props
            .calls
            .contains(&("ctl.stop".to_string(), "mi_thermald".to_string())));
        assert!(snapshot
            .node("/sys/class/thermal/thermal_zone0/mode")
            .is_some());

        // 退出旁路：還原節點與服務。
        let platform = platform();
        let mut ctx = BypassContext {
            fs: &fs,
            snapshot: &mut snapshot,
            props: &mut props,
            platform: &platform,
        };
        let exit = exit_bypass(&mut ctx);
        assert_eq!(exit.failures.len(), 0);
        assert_eq!(exit.restored_nodes, 2);
        assert_eq!(exit.restored_services, 1);
        assert_eq!(
            fs.content("/sys/class/thermal/thermal_zone0/mode")
                .unwrap_or_default(),
            "enabled\n"
        );
    }

    #[test]
    fn failure_midway_rolls_back_completed_steps() {
        let fs = bypass_fs();
        // 讓第二個 zone 寫入失敗。
        fs.mkdir("/sys/class/thermal/thermal_zone1");
        fs.put("/sys/class/thermal/thermal_zone1/type", "cpu-0-0-usr\n");
        fs.put("/sys/class/thermal/thermal_zone1/temp", "39000\n");
        fs.put("/sys/class/thermal/thermal_zone1/mode", "enabled\n");
        fs.fail_write("/sys/class/thermal/thermal_zone1/mode");

        let mut props = FakeProps::with(&[("mi_thermald", "running")]);
        let profile = profile_with_sconfig(10);
        let (result, _snapshot) = run_enter(&fs, &profile, &mut props, true);
        let report = match result {
            Ok(report) => report,
            Err(err) => panic!("{err}"),
        };
        assert!(!report.active);
        assert!(report.rollback_performed);
        assert!(report.error.is_some());
        // sconfig 與 zone0 必須還原。
        assert_eq!(
            fs.content("/sys/class/thermal/thermal_message/sconfig")
                .unwrap_or_default(),
            "0\n"
        );
        assert_eq!(
            fs.content("/sys/class/thermal/thermal_zone0/mode")
                .unwrap_or_default(),
            "enabled\n"
        );
        // 服務尚未被停止（第 3 級還沒跑）。
        assert!(props.calls.is_empty());
    }

    #[test]
    fn restart_giveup_threshold() {
        assert!(!should_give_up_restarts(2, 3));
        assert!(should_give_up_restarts(3, 3));
    }
}
