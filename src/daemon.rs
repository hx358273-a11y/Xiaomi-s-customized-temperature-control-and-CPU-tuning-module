//! 守護進程：主迴圈、排程、IPC 分派與自動控制。
//!
//! 契約 §2、§4.6、§7：
//! - 單一主迴圈（`poll` + 100ms tick），所有 sysfs 寫入都發生在這裡；
//! - 100ms：heartbeat／IPC；200ms：anti-override 掃描；500ms：取樣＋熔斷＋場景；
//!   1s：resolver 差異套用；10s：檢查 `disable`/`remove`；
//! - 單例用 `flock`；SIGTERM/SIGINT 觸發優雅退出（先還原）。
//!
//! 長任務（`log export`、`update download`、`fs-*`）在 B5b 的 CLI/worker 實作；
//! 本檔先提供短指令與所有控制路徑，讓 daemon 可以獨立跑起來。

use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::{self, paths, Profile, ZoneMap};
use crate::control::antioverride::AntiOverride;
use crate::control::curve::CurveTracker;
use crate::control::failsafe::{self, FailsafeState, Temps};
use crate::control::thermal_mode::{self, BypassContext};
use crate::control::tuner;
use crate::control::{
    resolve, ClusterTarget, CoreTarget, GpuTarget, ResolveInput, Source, ThermalMode,
};
use crate::ipc::{Connection, Listener, Request, Response};
use crate::log::{self, EventLog, Level, Logger};
use crate::platform::Platform;
use crate::scene::{self, SceneState};
use crate::service::ctl::PropRunner;
use crate::snapshot::{RestoreHook, Snapshot};
use crate::telemetry::{self, Telemetry};
use crate::util::fs_abstraction::Fs;
use crate::util::json as json_util;
use crate::util::time::now_ms;
use crate::util::validate;
use crate::util::{Error, ErrorCode, Result};

/// SIGTERM/SIGINT 的退出旗標。
static SHUTDOWN: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_signal: libc::c_int) {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

/// 安裝訊號處理（SIGTERM / SIGINT）。
pub fn install_signal_handlers() {
    SHUTDOWN.store(false, Ordering::SeqCst);
    // SAFETY: 訊號處理器只寫入 atomic，async-signal-safe。
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
}

/// 要求主迴圈結束（測試或 CLI 觸發）。
pub fn request_shutdown() {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

/// 目前模組 `module.prop` 的 description 值。
fn read_module_description(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix("description="))
        .map(str::to_string)
}

fn module_prop_path() -> String {
    format!("{}/module.prop", config::paths::MODULE_DIR)
}

/// 原始（不含即時溫度）的 description；第一次啟動時存到資料目錄。
fn load_base_description(fs: &dyn Fs) -> String {
    let saved = format!("{}/config/module_description.txt", paths::DATA_DIR);
    if let Ok(text) = fs.read_to_string(&saved) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let prop = fs.read_to_string(&module_prop_path()).unwrap_or_default();
    let base = read_module_description(&prop)
        .map(|value| {
            // 若是舊版即時溫度字串，取「｜」之後的原始描述。
            value
                .split_once('｜')
                .map(|(_, rest)| rest.trim().to_string())
                .unwrap_or_else(|| value.trim().to_string())
        })
        .unwrap_or_default();
    let _ = fs.write(&saved, base.as_bytes());
    base
}

/// 原子寫回 description（保留其他欄位與換行）；`None` 表示不更新。
fn write_module_description(fs: &dyn Fs, description: Option<&str>) {
    let Some(description) = description else {
        return;
    };
    let path = module_prop_path();
    let Ok(text) = fs.read_to_string(&path) else {
        return;
    };
    if read_module_description(&text).as_deref() == Some(description) {
        return;
    }
    let mut out = String::with_capacity(text.len() + description.len());
    let mut replaced = false;
    for line in text.split_inclusive('\n') {
        if line.starts_with("description=") {
            out.push_str("description=");
            out.push_str(description);
            if line.ends_with('\n') {
                out.push('\n');
            }
            replaced = true;
        } else {
            out.push_str(line);
        }
    }
    if !replaced {
        if !out.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
        out.push_str("description=");
        out.push_str(description);
        out.push('\n');
    }
    let _ = fs.write(&path, out.as_bytes());
}

/// 把 CPU 清單轉成 u64 bitset（僅供 snapshot 記錄；CPU < 64）。
fn mask_from_cpus(cpus: &[u32]) -> String {
    let mut mask = 0u64;
    for cpu in cpus {
        if *cpu < 64 {
            mask |= 1u64 << cpu;
        }
    }
    format!("{mask:x}")
}

/// 啟動選項。
#[derive(Debug, Clone)]
pub struct DaemonOptions {
    /// 是否綁定 socket 與搶單例鎖（測試時 `false`）。
    pub bind_socket: bool,
    /// 只記錄不寫入。
    pub dry_run: bool,
    /// 日誌等級。
    pub log_level: Level,
}

impl Default for DaemonOptions {
    fn default() -> Self {
        Self {
            bind_socket: true,
            dry_run: false,
            log_level: Level::Info,
        }
    }
}

/// 守護進程本體。
pub struct Daemon {
    fs: Arc<dyn Fs>,
    props: Box<dyn PropRunner>,
    profile: Profile,
    zone_map: ZoneMap,
    platform: Platform,
    snapshot: Snapshot,
    logger: Logger,
    events: EventLog,
    telemetry: Telemetry,
    failsafe: FailsafeState,
    curve_cpu: CurveTracker,
    curve_gpu: CurveTracker,
    curve_battery: CurveTracker,
    anti: AntiOverride,
    scene: SceneState,
    mode: ThermalMode,
    listener: Option<Listener>,
    _lock_file: Option<std::fs::File>,
    dry_run: bool,
    safe_mode: bool,
    degraded: Vec<String>,
    tick: u64,
    started_ms: u64,
    bypass_active: bool,
    stable_cleared: bool,
    applied_pkg: Option<String>,
    affinity_active: Option<String>,
    last_affinity_scan: u64,
    base_description: String,
    shutdown_requested: bool,
}

impl Daemon {
    /// 開啟（載入設定、probe、建立 socket）。
    pub fn open(
        fs: Arc<dyn Fs>,
        mut props: Box<dyn PropRunner>,
        options: DaemonOptions,
    ) -> Result<Self> {
        config::ensure_data_dirs(fs.as_ref())?;
        let lock_file = if options.bind_socket {
            Some(acquire_singleton()?)
        } else {
            None
        };
        if options.bind_socket {
            fs.write(&paths::pid(), std::process::id().to_string().as_bytes())?;
        }

        let profile_outcome = Profile::load(fs.as_ref(), &paths::profile())?;
        let zone_outcome = ZoneMap::load(fs.as_ref(), &paths::zone_map())?;
        let mut snapshot = Snapshot::load_or_create(fs.as_ref(), &paths::snapshot())?;
        let platform = crate::platform::probe::probe_platform(fs.as_ref(), &mut *props)?;
        let mut logger = Logger::open(
            Arc::clone(&fs),
            paths::log_file(),
            options.log_level,
            profile_outcome.value.log.max_bytes,
            profile_outcome.value.log.rotate,
        )?;
        for warning in profile_outcome
            .warnings
            .iter()
            .chain(zone_outcome.warnings.iter())
        {
            let _ = logger.warn("config", &format!("{}：{}", warning.field, warning.message));
        }
        let events = EventLog::load(fs.as_ref(), &paths::events())?;
        let safe_mode = fs.exists(&paths::safe_mode());
        let mode =
            ThermalMode::parse(&profile_outcome.value.thermal.mode).unwrap_or(ThermalMode::Stock);
        let listener = if options.bind_socket {
            Some(Listener::bind(&paths::socket())?)
        } else {
            None
        };
        if snapshot.created_ms == 0 {
            snapshot.created_ms = now_ms();
            snapshot.save(fs.as_ref(), &paths::snapshot())?;
        }

        let bypass_active = fs.exists("/data/adb/hyper_core_tuner/run/bypass_active");
        // 先做一次取樣，讓啟動後立刻可用的 status / lock 指令有資料。
        let telemetry = telemetry::sample_all(
            fs.as_ref(),
            &platform,
            &zone_outcome.value,
            &Telemetry::default(),
        )
        .unwrap_or_default();
        let base_description = load_base_description(fs.as_ref());
        Ok(Self {
            fs,
            props,
            profile: profile_outcome.value,
            zone_map: zone_outcome.value,
            platform,
            snapshot,
            logger,
            events,
            telemetry,
            failsafe: FailsafeState::default(),
            curve_cpu: CurveTracker::new(),
            curve_gpu: CurveTracker::new(),
            curve_battery: CurveTracker::new(),
            anti: AntiOverride::new(),
            scene: SceneState::default(),
            mode,
            listener,
            _lock_file: lock_file,
            dry_run: options.dry_run,
            safe_mode,
            degraded: Vec::new(),
            tick: 0,
            started_ms: now_ms(),
            bypass_active,
            stable_cleared: false,
            applied_pkg: None,
            affinity_active: None,
            last_affinity_scan: 0,
            base_description,
            shutdown_requested: false,
        })
    }

    /// 主迴圈。
    pub fn run(&mut self) -> Result<()> {
        install_signal_handlers();
        let _ = self.logger.info(
            "daemon",
            &format!(
                "start version={} dry_run={}",
                env!("CARGO_PKG_VERSION"),
                self.dry_run
            ),
        );
        while !SHUTDOWN.load(Ordering::Relaxed) && !self.shutdown_requested {
            self.poll_ipc();
            self.tick();
            if SHUTDOWN.load(Ordering::Relaxed) {
                break;
            }
        }
        self.shutdown();
        Ok(())
    }

    fn poll_ipc(&mut self) {
        let Some(listener) = &self.listener else {
            std::thread::sleep(Duration::from_millis(100));
            return;
        };
        let fd = listener.raw_fd();
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: pfd 是合法的 pollfd 陣列（長度 1）。
        let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
        if rc <= 0 || pfd.revents & libc::POLLIN == 0 {
            return;
        }
        if let Ok(Some(conn)) = listener.accept() {
            self.serve(conn);
        }
    }

    fn serve(&mut self, mut conn: Connection) {
        let uid = conn.peer_uid().unwrap_or(u32::MAX);
        if uid != 0 {
            let _ = conn.write_response(&Response::error(
                ErrorCode::IpcUnauthorized,
                "只允許 root 存取 IPC",
            ));
            return;
        }
        let request = match conn.read_request(Duration::from_secs(3)) {
            Ok(request) => request,
            Err(err) => {
                let _ = conn.write_response(&Response::failure(&err));
                return;
            }
        };
        // 下載可能長達 200 秒：移到工作執行緒，避免主迴圈錯過熔斷取樣（契約 D2）。
        let update_sub = request.args.get("sub").and_then(Value::as_str);
        let is_worker =
            request.cmd == "update" && matches!(update_sub, Some("download") | Some("check"));
        if is_worker {
            let fs = Arc::clone(&self.fs);
            let worker_request = request.clone();
            let spawned = std::thread::Builder::new()
                .name("hct-update".to_string())
                .spawn(move || {
                    let result = if worker_request.args.get("sub").and_then(Value::as_str)
                        == Some("check")
                    {
                        check_update()
                    } else {
                        download_update(fs.as_ref(), &worker_request.args)
                    };
                    let response = match result {
                        Ok(data) => Response::success(data),
                        Err(err) => Response::failure(&err),
                    };
                    let _ = conn.write_response(&response);
                });
            if spawned.is_err() {
                // 建立執行緒失敗時連線已隨閉包被丟棄；用戶端會收到 EOF。
                let _ = self.logger.warn("daemon", "無法建立下載執行緒，連線已中止");
            }
            return;
        }
        let response = self.handle(&request);
        let _ = conn.write_response(&response);
    }

    fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        let now = now_ms();
        // 穩定運行 120 秒才清除 Boot Guard：連續三次開機失敗就會進安全模式。
        if !self.stable_cleared && now.saturating_sub(self.started_ms) >= 120_000 {
            self.stable_cleared = true;
            if !self.safe_mode {
                let _ = self.fs.remove_file(&paths::boot_guard());
            }
        }
        if self.tick % 10 == 0 && self.check_module_flags() {
            self.shutdown_requested = true;
            return;
        }
        if self.tick % 2 == 0 {
            self.run_anti_override(now);
        }
        if self.tick % 5 == 0 {
            self.sample_and_evaluate(now);
        }
        if self.tick % 10 == 0 {
            self.apply_control(now);
            self.update_module_prop_description();
        }
        if self.tick % 100 == 0 {
            let _ = self.events.save(self.fs.as_ref());
        }
    }

    /// 檢查 `disable` / `remove`，並在出現時還原。
    fn check_module_flags(&mut self) -> bool {
        let disable = format!("{}/disable", config::paths::MODULE_DIR);
        let remove = format!("{}/remove", config::paths::MODULE_DIR);
        if self.fs.exists(&disable) || self.fs.exists(&remove) {
            let _ = self
                .logger
                .warn("daemon", "偵測到模組停用/移除，開始還原並退出");
            let _ = self.reset_all();
            return true;
        }
        false
    }

    fn sample_and_evaluate(&mut self, now: u64) {
        let prev = self.telemetry.clone();
        match telemetry::sample_all(self.fs.as_ref(), &self.platform, &self.zone_map, &prev) {
            Ok(sample) => self.telemetry = sample,
            Err(err) => {
                let _ = self.logger.warn("telemetry", &err.message);
                self.note_degraded("telemetry");
            }
        }

        let temps = Temps::from_telemetry(&self.telemetry);
        let action = failsafe::evaluate(&self.profile.failsafe, &temps, &mut self.failsafe, now);
        if action.triggered {
            let _ = self.logger.error(
                "failsafe",
                &format!(
                    "熔斷觸發：{} {:.1}°C",
                    action.reason.map_or("unknown", |reason| reason.as_str()),
                    self.failsafe.trigger_temp_c
                ),
            );
            let _ = self.events.push(
                self.fs.as_ref(),
                "failsafe_trigger",
                json!({
                    "reason": action.reason.map(|reason| reason.as_str()),
                    "temp_c": self.failsafe.trigger_temp_c,
                }),
            );
            self.on_failsafe_trigger();
        }
        if action.released {
            let _ = self.logger.info("failsafe", "溫度回落，解除冷卻鎖定");
            let _ = self
                .events
                .push(self.fs.as_ref(), "failsafe_release", json!({}));
        }
        if action.escalated {
            let _ = self.logger.warn("failsafe", "降頻後仍升溫，進入升級措施");
            let _ = self
                .events
                .push(self.fs.as_ref(), "failsafe_escalate", json!({}));
        }

        self.update_scene(now);
        self.update_curves(now);
    }

    fn update_scene(&mut self, now: u64) {
        if !self.profile.scene.enabled {
            if self.affinity_active.is_some() {
                self.restore_scene_affinity();
            }
            return;
        }
        let detected =
            scene::foreground::detect(self.fs.as_ref(), &self.platform).map(|info| info.pkg);
        let action = scene::observe(
            &mut self.scene,
            detected.as_deref(),
            &self.profile.scene.ignore_pkgs,
            u64::from(self.profile.scene.debounce_ms),
            now,
        );
        if action.restore_previous {
            self.restore_app_profile();
        }
        if let Some(pkg) = action.apply {
            let _ = self
                .events
                .push(self.fs.as_ref(), "scene_apply", json!({"pkg": pkg}));
            self.apply_scene_affinity(&pkg, now);
            self.applied_pkg = Some(pkg);
        }
        // 新執行緒會持續出現：前台期間每 2 秒重掃一次（契約 §4.5）。
        if let Some(pkg) = self.affinity_active.clone() {
            if now.saturating_sub(self.last_affinity_scan) >= 2_000 {
                self.apply_scene_affinity(&pkg, now);
            }
        }
    }

    fn restore_app_profile(&mut self) {
        self.restore_scene_affinity();
        self.applied_pkg = None;
    }

    /// 套用目前前台應用的執行緒 affinity；原始 mask 寫入 snapshot。
    fn apply_scene_affinity(&mut self, pkg: &str, now: u64) {
        let profile = &self.profile;
        let effective = scene::find_rule(profile, Some(pkg)).unwrap_or(&profile.scene.global);
        if !scene::affinity_enabled(profile, Some(effective)) {
            self.affinity_active = None;
            return;
        }
        let rules = scene::thread_rules(Some(effective)).to_vec();
        if rules.is_empty() {
            self.affinity_active = None;
            return;
        }
        let threads = scene::affinity::collect_threads(
            self.fs.as_ref(),
            pkg,
            usize::try_from(profile.affinity.max_procs).unwrap_or(usize::MAX),
            usize::try_from(profile.affinity.max_threads_per_proc).unwrap_or(usize::MAX),
        );
        let assignments = scene::affinity::plan_assignments(&threads, &rules);
        if assignments.is_empty() {
            self.affinity_active = None;
            return;
        }
        let mut recorded = false;
        for assignment in &assignments {
            let original = match scene::affinity::read_affinity_mask(assignment.thread.tid) {
                Ok(mask) => mask,
                Err(_) => continue,
            };
            let applied = mask_from_cpus(&assignment.cpus);
            if let Some(existing) = self
                .snapshot
                .affinities
                .iter_mut()
                .find(|record| record.tid == assignment.thread.tid)
            {
                existing.applied_mask = applied;
                existing.applied_ms = now;
                existing.restored = false;
                recorded = true;
            } else {
                self.snapshot
                    .affinities
                    .push(crate::snapshot::AffinityRecord {
                        pid: assignment.thread.pid,
                        tid: assignment.thread.tid,
                        comm: assignment.thread.comm.clone(),
                        orig_mask: scene::affinity::mask_to_hex(original),
                        applied_mask: applied,
                        applied_ms: now,
                        restored: false,
                    });
                recorded = true;
            }
        }
        if recorded {
            let _ = self.snapshot.save(self.fs.as_ref(), &paths::snapshot());
        }
        match scene::affinity::apply_assignments(&assignments) {
            Ok(count) => {
                let _ = self
                    .logger
                    .info("affinity", &format!("pkg={pkg} threads={count}"));
            }
            Err(err) => {
                let _ = self.logger.warn("affinity", &err.message);
            }
        }
        self.affinity_active = Some(pkg.to_string());
        self.last_affinity_scan = now;
    }

    /// 還原所有尚未還原的 affinity 記錄（離開應用、停用模組、reset）。
    fn restore_scene_affinity(&mut self) {
        let mut changed = false;
        for record in self
            .snapshot
            .affinities
            .iter_mut()
            .filter(|record| !record.restored)
        {
            let Ok(mask) = u64::from_str_radix(&record.orig_mask, 16) else {
                record.restored = true;
                changed = true;
                continue;
            };
            let cpus = scene::affinity::cpus_from_mask(mask);
            if cpus.is_empty() || scene::affinity::set_affinity(record.tid, &cpus).is_ok() {
                record.restored = true;
                changed = true;
            }
        }
        if changed {
            let _ = self.snapshot.save(self.fs.as_ref(), &paths::snapshot());
        }
        self.affinity_active = None;
    }

    fn update_curves(&mut self, now: u64) {
        if self.mode != ThermalMode::Custom {
            return;
        }
        if let Some(cpu_temp) = self.telemetry.cpu_gpu_temp() {
            let thresholds: Vec<f64> = self
                .profile
                .curves
                .cpu
                .stages
                .iter()
                .map(|stage| stage.temp_c)
                .collect();
            let _ = self.curve_cpu.update(
                &thresholds,
                cpu_temp,
                self.profile.curves.cpu.hysteresis_c,
                now,
            );
        }
        if let Some(gpu_temp) = self.telemetry.max_temp_in(&["gpu"]) {
            let thresholds: Vec<f64> = self
                .profile
                .curves
                .gpu
                .stages
                .iter()
                .map(|stage| stage.temp_c)
                .collect();
            let _ = self.curve_gpu.update(
                &thresholds,
                gpu_temp,
                self.profile.curves.gpu.hysteresis_c,
                now,
            );
        }
        if let Some(battery_temp) = self.telemetry.battery_temp() {
            let thresholds: Vec<f64> = self
                .profile
                .curves
                .battery
                .stages
                .iter()
                .map(|stage| stage.temp_c)
                .collect();
            let _ = self.curve_battery.update(
                &thresholds,
                battery_temp,
                self.profile.curves.battery.hysteresis_c,
                now,
            );
        }
    }

    fn on_failsafe_trigger(&mut self) {
        if self.mode == ThermalMode::Bypass {
            let _ = self.exit_bypass_mode();
            self.mode = if self.profile.curves.cpu.enabled {
                ThermalMode::Custom
            } else {
                ThermalMode::Stock
            };
            self.profile.thermal.mode = self.mode.as_str().to_string();
            let _ = self.profile.save(self.fs.as_ref(), &paths::profile());
            let _ = self.events.push(
                self.fs.as_ref(),
                "bypass_exit",
                json!({"reason": "failsafe"}),
            );
        }
    }

    fn apply_control(&mut self, now: u64) {
        if self.safe_mode || self.dry_run {
            return;
        }
        let app_rule = self
            .applied_pkg
            .as_deref()
            .and_then(|pkg| scene::find_rule(&self.profile, Some(pkg)));
        let stages = crate::control::CurveStages {
            cpu: self.curve_cpu.active,
            gpu: self.curve_gpu.active,
            battery: self.curve_battery.active,
        };
        let resolved = resolve(&ResolveInput {
            profile: &self.profile,
            telemetry: &self.telemetry,
            platform: &self.platform,
            failsafe: &self.failsafe,
            mode: self.mode,
            app_rule,
            curve_stages: stages,
        });
        for note in &resolved.notes {
            let _ = self.logger.debug("resolve", note);
        }

        for target in &resolved.clusters {
            let Some(state) = self
                .telemetry
                .cpu
                .clusters
                .iter()
                .find(|state| state.policy == target.policy)
                .cloned()
            else {
                continue;
            };
            match tuner::apply_cluster(self.fs.as_ref(), &mut self.snapshot, &state, target) {
                Ok(outcomes) => {
                    for outcome in outcomes {
                        self.remember_lock(&outcome.path, &outcome.new, target.source);
                    }
                }
                Err(err) => {
                    let _ = self.logger.error("tuner", &err.message);
                    self.note_degraded("cpu");
                }
            }
        }
        if let Some(gpu_target) = &resolved.gpu {
            if let Err(err) = tuner::apply_gpu(
                self.fs.as_ref(),
                &mut self.snapshot,
                &self.platform,
                gpu_target,
            ) {
                let _ = self.logger.warn("tuner", &err.message);
            }
        }
        if !resolved.cores.is_empty() {
            if let Err(err) = tuner::apply_cores(
                self.fs.as_ref(),
                &mut self.snapshot,
                &self.telemetry.cpu.cores,
                &resolved.cores,
            ) {
                let _ = self.logger.warn("tuner", &err.message);
            }
        }
        if let Some(milliamps) = resolved.charge_current_ma {
            if let Err(err) = tuner::apply_charge(self.fs.as_ref(), &mut self.snapshot, milliamps) {
                let _ = self.logger.warn("tuner", &err.message);
            }
        }
        let _ = now;
    }

    fn remember_lock(&mut self, path: &str, value: &str, source: Source) {
        if source == Source::Stock {
            return;
        }
        let _ = self.anti.lock(path, value);
        let _ = self.logger.debug(
            "anti",
            &format!("鎖定 {path} = {value}（{}）", source.as_str()),
        );
    }

    fn run_anti_override(&mut self, now: u64) {
        if self.dry_run {
            return;
        }
        let ops = self
            .anti
            .scan(self.fs.as_ref(), &self.profile.antioverride, now);
        for op in ops {
            let _ = self.logger.debug(
                "anti",
                &format!("回寫 {}：{} → {}", op.path, op.current, op.desired),
            );
            if let Err(err) = crate::util::sysfs::write_node(
                self.fs.as_ref(),
                &mut self.snapshot,
                &op.path,
                &op.desired,
                crate::util::sysfs::WriteOptions::default(),
            ) {
                let _ = self.logger.warn("anti", &err.message);
            }
        }
        for note in self.anti.drain_notes() {
            let _ = self.logger.warn("anti", &note);
        }
    }

    fn note_degraded(&mut self, subsystem: &str) {
        if !self.degraded.iter().any(|item| item == subsystem) {
            self.degraded.push(subsystem.to_string());
        }
    }

    fn exit_bypass_mode(&mut self) -> Result<()> {
        let platform = &self.platform;
        let mut ctx = BypassContext {
            fs: self.fs.as_ref(),
            snapshot: &mut self.snapshot,
            props: &mut *self.props,
            platform,
        };
        let report = thermal_mode::exit_bypass(&mut ctx);
        self.bypass_active = false;
        let _ = self
            .fs
            .remove_file("/data/adb/hyper_core_tuner/run/bypass_active");
        if !report.failures.is_empty() {
            let _ = self.logger.warn(
                "bypass",
                &format!("退出旁路有 {} 項失敗", report.failures.len()),
            );
        }
        Ok(())
    }

    fn reset_all(&mut self) -> Result<crate::snapshot::RestoreReport> {
        let mut hook = DaemonRestoreHook {
            props: &mut *self.props,
        };
        let report = self.snapshot.restore_all(self.fs.as_ref(), &mut hook)?;
        self.anti.clear();
        self.bypass_active = false;
        Ok(report)
    }

    /// 每秒把 CPU/GPU/電池溫度寫進模組的 `module.prop` description。
    fn update_module_prop_description(&mut self) {
        let cpu = self
            .telemetry
            .max_temp_in(&["cpu_little", "cpu_mid", "cpu_big", "cpu_prime", "dsu"])
            .map(|value| format!("{value:.1}°C"))
            .unwrap_or_else(|| "—".to_string());
        let gpu = self
            .telemetry
            .max_temp_in(&["gpu"])
            .map(|value| format!("{value:.1}°C"))
            .unwrap_or_else(|| "—".to_string());
        let battery = self
            .telemetry
            .max_temp_in(&["battery"])
            .map(|value| format!("{value:.1}°C"))
            .unwrap_or_else(|| "—".to_string());
        let mut description = format!("CPU溫度：{cpu}  GPU溫度：{gpu} 電池溫度：{battery}");
        if !self.base_description.is_empty() {
            description.push_str(" ｜ ");
            description.push_str(&self.base_description);
        }
        write_module_description(self.fs.as_ref(), Some(&description));
    }

    fn restore_module_prop_description(&mut self) {
        let base = self.base_description.clone();
        write_module_description(self.fs.as_ref(), Some(&base));
    }

    fn shutdown(&mut self) {
        let _ = self.logger.info("daemon", "shutdown：還原所有變更");
        self.restore_module_prop_description();
        if let Err(err) = self.reset_all() {
            let _ = self.logger.error("daemon", &err.message);
        }
        let _ = self.events.push(self.fs.as_ref(), "daemon_stop", json!({}));
        if let Some(listener) = self.listener.take() {
            listener.cleanup();
        }
        let _ = self.fs.remove_file(&paths::pid());
    }

    // ── IPC 分派 ────────────────────────────────────────────────────────

    /// 處理一個 IPC 請求（測試直接呼叫）。
    pub fn handle(&mut self, request: &Request) -> Response {
        match self.dispatch(request) {
            Ok(data) => Response::success(data),
            Err(err) => Response::failure(&err),
        }
    }

    fn dispatch(&mut self, request: &Request) -> Result<Value> {
        match request.cmd.as_str() {
            "version" => Ok(json!({
                "version": env!("CARGO_PKG_VERSION"),
                "version_code": current_version_code(),
                "schema_version": crate::SCHEMA_VERSION,
                "build_target": std::env::consts::ARCH,
                "git_commit": "",
            })),
            "status" => Ok(self.status_value()),
            "probe" => self.cmd_probe(request),
            "apply-config" => self.cmd_apply_config(),
            "set-temp-mode" => self.cmd_set_mode(request),
            "lock-cpu" => self.cmd_lock_cpu(request),
            "lock-gpu" => self.cmd_lock_gpu(request),
            "set-core-online" => self.cmd_set_core(request),
            "thermal-curve" => self.cmd_thermal_curve(request),
            "failsafe" => self.cmd_failsafe(request),
            "safe-mode" => self.cmd_safe_mode(request),
            "reset-all" => self.cmd_reset_all(),
            "log" => self.cmd_log(request),
            "fs-list" => self.cmd_fs_list(request),
            "fs-mkdir" => self.cmd_fs_mkdir(request),
            "update" => self.cmd_update(request),
            "dry-run" => self.cmd_dry_run(request),
            "profile" => self.cmd_profile(request),
            "app-rule" => self.cmd_app_rule(request),
            "apply-plan" => self.cmd_apply_plan(request),
            other => Err(Error::new(
                ErrorCode::NotSupported,
                format!("指令 {other} 尚未在此版本提供"),
            )),
        }
    }

    fn cmd_probe(&mut self, request: &Request) -> Result<Value> {
        let deep = arg_bool(&request.args, "deep").unwrap_or(false);
        let report = if deep {
            crate::platform::probe::probe_deep(self.fs.as_ref(), &mut *self.props, &self.zone_map)?
        } else {
            crate::platform::probe::probe_shallow(
                self.fs.as_ref(),
                &mut *self.props,
                &self.zone_map,
            )?
        };
        let value = serde_json::to_value(&report)
            .map_err(|err| Error::new(ErrorCode::Internal, format!("報告序列化失敗：{err}")))?;
        let _ =
            crate::util::json::write_json_atomic(self.fs.as_ref(), &paths::probe_cache(), &value);
        Ok(value)
    }

    fn cmd_apply_config(&mut self) -> Result<Value> {
        let outcome = Profile::load(self.fs.as_ref(), &paths::profile())?;
        self.profile = outcome.value;
        self.mode = ThermalMode::parse(&self.profile.thermal.mode).unwrap_or(ThermalMode::Stock);
        for warning in &outcome.warnings {
            let _ = self
                .logger
                .warn("config", &format!("{}：{}", warning.field, warning.message));
        }
        Ok(json!({"applied": true, "mode": self.mode.as_str(), "warnings": outcome.warnings.len()}))
    }

    fn cmd_set_mode(&mut self, request: &Request) -> Result<Value> {
        let mode = ThermalMode::parse(&arg_str(&request.args, "mode")?)
            .ok_or_else(|| Error::new(ErrorCode::BadArg, "mode 必須是 stock/custom/bypass"))?;
        let previous = self.mode;
        match mode {
            ThermalMode::Stock | ThermalMode::Custom => {
                self.exit_bypass_mode()?;
                self.mode = mode;
                self.profile.thermal.mode = mode.as_str().to_string();
                self.profile.save(self.fs.as_ref(), &paths::profile())?;
                Ok(json!({
                    "mode": mode.as_str(),
                    "previous_mode": previous.as_str(),
                    "verified": self.mode.as_str(),
                    "steps": [],
                    "rollback_performed": false,
                }))
            }
            ThermalMode::Bypass => {
                let remaining = self
                    .failsafe
                    .bypass_block_remaining_s(&self.profile.failsafe, now_ms());
                if remaining > 0 {
                    return Err(Error::new(
                        ErrorCode::CoolingLock,
                        format!("熔斷後 {remaining} 秒內禁止進入旁路"),
                    ));
                }
                let acknowledged = arg_bool(&request.args, "ack").unwrap_or(false);
                let report = {
                    let platform = &self.platform;
                    let mut ctx = BypassContext {
                        fs: self.fs.as_ref(),
                        snapshot: &mut self.snapshot,
                        props: &mut *self.props,
                        platform,
                    };
                    thermal_mode::enter_bypass(&mut ctx, &self.profile, acknowledged)?
                };
                if !report.active {
                    return Err(Error::new(
                        ErrorCode::Internal,
                        report
                            .error
                            .clone()
                            .unwrap_or_else(|| "進入旁路失敗".to_string()),
                    )
                    .with_detail(serde_json::to_value(&report).unwrap_or(Value::Null)));
                }
                self.bypass_active = true;
                self.mode = ThermalMode::Bypass;
                self.profile.thermal.mode = "bypass".to_string();
                self.profile.thermal.bypass.ack_risk_ms = now_ms();
                self.profile.safety.risk_ack_ms = now_ms();
                self.profile.save(self.fs.as_ref(), &paths::profile())?;
                let _ = self
                    .fs
                    .write("/data/adb/hyper_core_tuner/run/bypass_active", b"1");
                let _ = self.events.push(
                    self.fs.as_ref(),
                    "bypass_enter",
                    json!({"steps": report.steps.len()}),
                );
                Ok(json!({
                    "mode": "bypass",
                    "previous_mode": previous.as_str(),
                    "steps": report.steps,
                    "rollback_performed": report.rollback_performed,
                    "verified": "bypass",
                }))
            }
        }
    }

    fn cmd_lock_cpu(&mut self, request: &Request) -> Result<Value> {
        let policy = u32::try_from(arg_i64(&request.args, "policy")?)
            .map_err(|_| Error::new(ErrorCode::BadArg, "policy 不合法"))?;
        validate::policy_id(i64::from(policy))?;
        let state = self
            .telemetry
            .cpu
            .clusters
            .iter()
            .find(|state| state.policy == policy)
            .cloned()
            .ok_or_else(|| {
                Error::new(ErrorCode::NodeNotFound, format!("找不到 policy {policy}"))
            })?;
        let min_khz = opt_freq(&request.args, "min_khz")?.unwrap_or(state.min_khz);
        let max_khz = opt_freq(&request.args, "max_khz")?.unwrap_or(state.max_khz);
        let governor = opt_str(&request.args, "governor");
        let target = ClusterTarget {
            policy,
            min_khz,
            max_khz,
            governor: governor.clone(),
            source: Source::User,
        };
        let dry = self.dry_run || arg_bool(&request.args, "dry_run").unwrap_or(false);
        if dry {
            let ops: Vec<Value> = tuner::plan_cluster(&state, &target)
                .into_iter()
                .map(|op| {
                    json!({
                        "path": format!(
                            "/sys/devices/system/cpu/cpufreq/policy{}/{}",
                            state.policy, op.node
                        ),
                        "old": match op.node {
                            "scaling_min_freq" => state.min_khz.to_string(),
                            "scaling_max_freq" => state.max_khz.to_string(),
                            _ => state.governor.clone(),
                        },
                        "new": op.value,
                        "source": "user",
                        "valid": true,
                    })
                })
                .collect();
            return Ok(
                json!({"dry_run": true, "plan": {"ops": ops, "warnings": []}, "writes_performed": 0}),
            );
        }
        let outcomes = tuner::apply_cluster(self.fs.as_ref(), &mut self.snapshot, &state, &target)?;
        upsert_cluster(
            &mut self.profile,
            policy,
            min_khz,
            max_khz,
            governor.clone(),
        );
        self.profile.save(self.fs.as_ref(), &paths::profile())?;
        Ok(json!({
            "policy": policy,
            "applied": {"min_khz": min_khz, "max_khz": max_khz, "governor": governor},
            "writes": outcomes.iter().map(|outcome| json!({
                "path": outcome.path, "old": outcome.old, "new": outcome.new, "ok": outcome.ok
            })).collect::<Vec<_>>(),
        }))
    }

    fn cmd_lock_gpu(&mut self, request: &Request) -> Result<Value> {
        if !self.platform.gpu.available() {
            return Err(Error::new(
                ErrorCode::NotSupported,
                "此機型沒有可用的 GPU 後端",
            ));
        }
        let min_khz = opt_freq(&request.args, "min_khz")?.unwrap_or(0);
        let max_khz = opt_freq(&request.args, "max_khz")?.unwrap_or(0);
        let governor = opt_str(&request.args, "governor");
        let target = GpuTarget {
            min_khz,
            max_khz,
            governor: governor.clone(),
            source: Source::User,
        };
        let dry = self.dry_run || arg_bool(&request.args, "dry_run").unwrap_or(false);
        if dry {
            return Ok(json!({
                "dry_run": true,
                "plan": {"ops": [{
                    "path": "gpu",
                    "old": "current",
                    "new": format!("{}~{} kHz", min_khz, max_khz),
                    "source": "user",
                    "valid": true,
                }], "warnings": []},
                "writes_performed": 0,
            }));
        }
        tuner::apply_gpu(
            self.fs.as_ref(),
            &mut self.snapshot,
            &self.platform,
            &target,
        )?;
        self.profile.gpu.enabled = true;
        self.profile.gpu.min_khz = Some(min_khz);
        self.profile.gpu.max_khz = Some(max_khz);
        self.profile.gpu.governor = governor.clone();
        self.profile.save(self.fs.as_ref(), &paths::profile())?;
        Ok(json!({
            "applied": {"min_khz": min_khz, "max_khz": max_khz, "governor": governor},
            "backend": self.platform.gpu.name(),
        }))
    }

    fn cmd_set_core(&mut self, request: &Request) -> Result<Value> {
        let cpu = u32::try_from(arg_i64(&request.args, "cpu")?)
            .map_err(|_| Error::new(ErrorCode::BadArg, "cpu 不合法"))?;
        validate::core_id(i64::from(cpu))?;
        let online = arg_bool(&request.args, "online")
            .ok_or_else(|| Error::new(ErrorCode::BadArg, "online 必須是 true/false"))?;
        let target = CoreTarget {
            cpu,
            online,
            source: Source::User,
        };
        let dry = self.dry_run || arg_bool(&request.args, "dry_run").unwrap_or(false);
        if dry {
            let changed = tuner::validate_core_plan(
                &self.telemetry.cpu.cores,
                std::slice::from_ref(&target),
            )?;
            return Ok(json!({
                "dry_run": true,
                "plan": {"ops": changed.iter().map(|(cpu, online)| json!({
                    "path": format!("/sys/devices/system/cpu/cpu{cpu}/online"),
                    "old": null,
                    "new": if *online { "1" } else { "0" },
                    "source": "user",
                    "valid": true,
                })).collect::<Vec<_>>(), "warnings": []},
                "writes_performed": 0,
            }));
        }
        let outcomes = tuner::apply_cores(
            self.fs.as_ref(),
            &mut self.snapshot,
            &self.telemetry.cpu.cores,
            std::slice::from_ref(&target),
        )?;
        let mut found = false;
        for core in &mut self.profile.cpu.cores {
            if core.id == cpu {
                core.online = Some(online);
                found = true;
            }
        }
        if !found {
            self.profile.cpu.cores.push(crate::config::CoreConfig {
                id: cpu,
                online: Some(online),
            });
        }
        self.profile.save(self.fs.as_ref(), &paths::profile())?;
        let total_online = self
            .telemetry
            .cpu
            .cores
            .iter()
            .filter(|core| core.online)
            .count();
        Ok(json!({
            "cpu": cpu,
            "requested_online": online,
            "verified_online": online,
            "total_online": total_online,
            "writes": outcomes.len(),
        }))
    }

    fn cmd_thermal_curve(&mut self, request: &Request) -> Result<Value> {
        let target = arg_str(&request.args, "target")?;
        let sub = arg_str(&request.args, "sub").unwrap_or_else(|_| "get".to_string());
        match (target.as_str(), sub.as_str()) {
            ("cpu", "get") => Ok(json!({
                "target": "cpu",
                "enabled": self.profile.curves.cpu.enabled,
                "hysteresis_c": self.profile.curves.cpu.hysteresis_c,
                "stages": self.profile.curves.cpu.stages,
                "active_stage": self.curve_cpu.active,
            })),
            ("gpu", "get") => Ok(json!({
                "target": "gpu",
                "enabled": self.profile.curves.gpu.enabled,
                "hysteresis_c": self.profile.curves.gpu.hysteresis_c,
                "stages": self.profile.curves.gpu.stages,
                "active_stage": self.curve_gpu.active,
            })),
            ("battery", "get") => Ok(json!({
                "target": "battery",
                "enabled": self.profile.curves.battery.enabled,
                "hysteresis_c": self.profile.curves.battery.hysteresis_c,
                "stages": self.profile.curves.battery.stages,
                "active_stage": self.curve_battery.active,
            })),
            (target, "set") => {
                let value = request
                    .args
                    .get("value")
                    .cloned()
                    .ok_or_else(|| Error::new(ErrorCode::BadArg, "缺少 value"))?;
                match target {
                    "cpu" => {
                        self.profile.curves.cpu = serde_json::from_value(value).map_err(|err| {
                            Error::new(ErrorCode::BadArg, format!("曲線格式錯誤：{err}"))
                        })?;
                    }
                    "gpu" => {
                        self.profile.curves.gpu = serde_json::from_value(value).map_err(|err| {
                            Error::new(ErrorCode::BadArg, format!("曲線格式錯誤：{err}"))
                        })?;
                    }
                    "battery" => {
                        self.profile.curves.battery =
                            serde_json::from_value(value).map_err(|err| {
                                Error::new(ErrorCode::BadArg, format!("曲線格式錯誤：{err}"))
                            })?;
                    }
                    other => {
                        return Err(Error::new(
                            ErrorCode::BadArg,
                            format!("未知曲線目標：{other}"),
                        ))
                    }
                }
                let warnings = self.profile.validate();
                self.profile.save(self.fs.as_ref(), &paths::profile())?;
                Ok(json!({
                    "target": target,
                    "validated": true,
                    "warnings": warnings.len(),
                    "active_stage": 0,
                }))
            }
            _ => Err(Error::new(
                ErrorCode::BadArg,
                "target 必須是 cpu/gpu/battery",
            )),
        }
    }

    fn cmd_failsafe(&mut self, request: &Request) -> Result<Value> {
        let sub = arg_str(&request.args, "sub").unwrap_or_else(|_| "get".to_string());
        if sub == "set" {
            let tier = arg_str(&request.args, "tier")?;
            if !["standard", "conservative"].contains(&tier.as_str()) {
                return Err(Error::new(
                    ErrorCode::BadArg,
                    "tier 必須是 standard/conservative",
                ));
            }
            self.profile.failsafe.tier = tier;
            self.profile.save(self.fs.as_ref(), &paths::profile())?;
        }
        let thresholds = failsafe::thresholds(&self.profile.failsafe);
        Ok(json!({
            "tier": self.profile.failsafe.tier,
            "thresholds": {
                "cpu_temp_c": thresholds.cpu_c,
                "gpu_temp_c": thresholds.gpu_c,
                "battery_temp_c": thresholds.battery_c,
                "duration_s": thresholds.duration_s,
                "safe_freq_pct": self.profile.failsafe.safe_freq_pct,
            },
            "state": self.failsafe.phase.as_str(),
            "cooling_lock_remains_s": 0,
            "bypass_block_remains_s": self.failsafe.bypass_block_remaining_s(
                &self.profile.failsafe, now_ms()
            ),
            "last_trigger_ms": self.failsafe.last_trigger_ms,
        }))
    }

    fn cmd_safe_mode(&mut self, request: &Request) -> Result<Value> {
        let sub = arg_str(&request.args, "sub").unwrap_or_else(|_| "get".to_string());
        if sub == "clear" {
            if self.fs.exists(&paths::safe_mode()) {
                self.fs.remove_file(&paths::safe_mode())?;
            }
            self.safe_mode = false;
            return Ok(json!({
                "safe_mode": false,
                "effective_after_restart": false,
                "note": "所有控制功能已恢復",
            }));
        }
        let guarded = self
            .fs
            .read_to_string(&paths::safe_mode())
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        Ok(json!({
            "forced": guarded.is_some(),
            "safe_mode": self.safe_mode,
            "reason": guarded.as_ref().and_then(|v| v.get("reason").cloned()),
            "since_ms": guarded.as_ref().and_then(|v| v.get("since_ms").cloned()),
            "boot_guard_count": self.boot_guard_count(),
            "can_clear": guarded.is_some(),
        }))
    }

    fn boot_guard_count(&self) -> u64 {
        self.fs
            .read_to_string(&paths::boot_guard())
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.get("count").and_then(Value::as_u64))
            .unwrap_or(0)
    }

    fn cmd_reset_all(&mut self) -> Result<Value> {
        let report = self.reset_all()?;
        let value = serde_json::to_value(&report)
            .map_err(|err| Error::new(ErrorCode::Internal, format!("報告序列化失敗：{err}")))?;
        Ok(value)
    }

    fn cmd_log(&mut self, request: &Request) -> Result<Value> {
        let sub = arg_str(&request.args, "sub").unwrap_or_else(|_| "tail".to_string());
        if sub == "export" {
            return self.cmd_log_export(request);
        }
        let lines = request
            .args
            .get("lines")
            .and_then(Value::as_u64)
            .unwrap_or(200) as usize;
        let tail = log::read_tail(self.fs.as_ref(), &paths::log_file(), lines.min(5_000))?;
        Ok(json!({"lines": tail, "total_lines": tail.len()}))
    }

    fn cmd_profile(&mut self, request: &Request) -> Result<Value> {
        let sub = arg_str(&request.args, "sub")?;
        match sub.as_str() {
            "list" => {
                let dir = paths::presets_dir();
                let mut presets = Vec::new();
                if let Ok(entries) = self.fs.read_dir(&dir) {
                    for entry in entries {
                        let Some(name) = entry.name.strip_suffix(".json") else {
                            continue;
                        };
                        presets.push(json!({
                            "name": name,
                            "updated_ms": 0,
                            "is_current": false,
                        }));
                    }
                }
                Ok(json!({"presets": presets, "count": presets.len()}))
            }
            "get" => {
                let name = request
                    .args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                match name {
                    Some(name) if !name.is_empty() => {
                        validate::preset_name(&name)?;
                        let value = json_util::read_json_value(
                            self.fs.as_ref(),
                            &format!("{}/{name}.json", paths::presets_dir()),
                        )?;
                        Ok(json!({"name": name, "profile": value}))
                    }
                    _ => Ok(json!({"name": "current", "profile": self.profile})),
                }
            }
            "set" => {
                let name = preset_name(&request.args)?;
                let value = request
                    .args
                    .get("profile")
                    .cloned()
                    .ok_or_else(|| Error::new(ErrorCode::BadArg, "缺少 profile"))?;
                let (profile, warnings) = Profile::from_value(&value);
                self.fs.mkdir_all(&paths::presets_dir(), 0o700)?;
                profile.save_preset(
                    self.fs.as_ref(),
                    &format!("{}/{name}.json", paths::presets_dir()),
                )?;
                Ok(json!({"name": name, "validated": true, "warnings": warnings.len()}))
            }
            "delete" => {
                let name = preset_name(&request.args)?;
                json_util::remove_if_exists(
                    self.fs.as_ref(),
                    &format!("{}/{name}.json", paths::presets_dir()),
                )?;
                Ok(json!({"name": name, "deleted": true}))
            }
            "apply" => {
                let name = preset_name(&request.args)?;
                let value = json_util::read_json_value(
                    self.fs.as_ref(),
                    &format!("{}/{name}.json", paths::presets_dir()),
                )?;
                let (profile, _) = Profile::from_value(&value);
                self.profile = profile;
                self.mode =
                    ThermalMode::parse(&self.profile.thermal.mode).unwrap_or(ThermalMode::Stock);
                self.profile.save(self.fs.as_ref(), &paths::profile())?;
                Ok(json!({"applied": true, "mode": self.mode.as_str()}))
            }
            other => Err(Error::new(
                ErrorCode::BadArg,
                format!("未知 profile 子指令：{other}"),
            )),
        }
    }

    fn cmd_app_rule(&mut self, request: &Request) -> Result<Value> {
        let sub = arg_str(&request.args, "sub")?;
        match sub.as_str() {
            "list" => Ok(json!({
                "global": self.profile.scene.global,
                "rules": self.profile.scene.rules,
                "count": self.profile.scene.rules.len(),
            })),
            "set" => {
                let pkg = arg_str(&request.args, "pkg")?;
                let rule_value = request
                    .args
                    .get("rule")
                    .cloned()
                    .ok_or_else(|| Error::new(ErrorCode::BadArg, "缺少 rule"))?;
                let mut rule: crate::config::AppRule = serde_json::from_value(rule_value)
                    .map_err(|err| Error::new(ErrorCode::BadArg, format!("規則格式錯誤：{err}")))?;
                if pkg == "*" {
                    rule.pkg = "*".to_string();
                    self.profile.scene.global = rule;
                } else {
                    validate::pkg(&pkg)?;
                    rule.pkg = pkg.clone();
                    self.profile
                        .scene
                        .rules
                        .retain(|existing| existing.pkg != pkg);
                    self.profile.scene.rules.push(rule);
                }
                let warnings = self.profile.validate();
                self.profile.save(self.fs.as_ref(), &paths::profile())?;
                Ok(json!({
                    "pkg": pkg,
                    "total_rules": self.profile.scene.rules.len(),
                    "warnings": warnings.len(),
                }))
            }
            "delete" => {
                let pkg = arg_str(&request.args, "pkg")?;
                self.profile
                    .scene
                    .rules
                    .retain(|existing| existing.pkg != pkg);
                self.profile.save(self.fs.as_ref(), &paths::profile())?;
                Ok(json!({"pkg": pkg, "total_rules": self.profile.scene.rules.len()}))
            }
            other => Err(Error::new(
                ErrorCode::BadArg,
                format!("未知 app-rule 子指令：{other}"),
            )),
        }
    }

    fn cmd_apply_plan(&mut self, request: &Request) -> Result<Value> {
        let request_value = serde_json::to_vec(&request.args)
            .map_err(|err| Error::new(ErrorCode::Internal, format!("序列化失敗：{err}")))?;
        let plan_request = crate::util::plan::parse_request(&request_value)?;
        let mut base = serde_json::to_value(&self.profile)
            .map_err(|err| Error::new(ErrorCode::Internal, format!("序列化失敗：{err}")))?;
        merge_json(&mut base, &plan_request.patch);
        let (candidate, warnings) = Profile::from_value(&base);

        let app_rule = self
            .applied_pkg
            .as_deref()
            .and_then(|pkg| scene::find_rule(&candidate, Some(pkg)));
        let stages = crate::control::CurveStages {
            cpu: self.curve_cpu.active,
            gpu: self.curve_gpu.active,
            battery: self.curve_battery.active,
        };
        let resolved = resolve(&ResolveInput {
            profile: &candidate,
            telemetry: &self.telemetry,
            platform: &self.platform,
            failsafe: &self.failsafe,
            mode: ThermalMode::parse(&candidate.thermal.mode).unwrap_or(ThermalMode::Stock),
            app_rule,
            curve_stages: stages,
        });
        let mut builder = crate::util::plan::PlanBuilder::new();
        for target in &resolved.clusters {
            let Some(state) = self
                .telemetry
                .cpu
                .clusters
                .iter()
                .find(|state| state.policy == target.policy)
            else {
                continue;
            };
            for op in tuner::plan_cluster(state, target) {
                builder.write(
                    format!(
                        "/sys/devices/system/cpu/cpufreq/policy{}/{}",
                        target.policy, op.node
                    ),
                    match op.node {
                        "scaling_min_freq" => state.min_khz.to_string(),
                        "scaling_max_freq" => state.max_khz.to_string(),
                        _ => state.governor.clone(),
                    },
                    op.value,
                    target.source.as_str(),
                );
            }
        }
        if let Some(gpu) = &resolved.gpu {
            builder.write(
                "gpu",
                "current",
                format!("{}~{} kHz", gpu.min_khz, gpu.max_khz),
                gpu.source.as_str(),
            );
        }
        for note in resolved.notes {
            builder.warn(note);
        }
        let plan = builder.build()?;
        if plan_request.dry_run {
            return Ok(json!({
                "dry_run": true,
                "plan": plan,
                "warnings": warnings,
                "profile_updated_ms": self.profile.updated_ms,
            }));
        }
        self.profile = candidate;
        self.profile.save(self.fs.as_ref(), &paths::profile())?;
        // 真正套用：resolver → tuner（與 tick 走同一條路徑，差別只在立即執行）。
        self.apply_control(now_ms());
        let value = serde_json::to_value(&plan)
            .map_err(|err| Error::new(ErrorCode::Internal, format!("序列化失敗：{err}")))?;
        Ok(json!({
            "dry_run": false,
            "plan": value,
            "warnings": warnings,
            "profile_updated_ms": self.profile.updated_ms,
        }))
    }

    fn cmd_log_export(&mut self, request: &Request) -> Result<Value> {
        let dest = arg_str(&request.args, "dest")?;
        validate::abs_path(&dest)?;
        let mut warnings = Vec::new();
        let mut dest = dest;
        if dest.starts_with("/sdcard") {
            dest = dest.replacen("/sdcard", "/storage/emulated/0", 1);
            warnings.push("已將 /sdcard 改寫為 /storage/emulated/0".to_string());
        }
        let raw_dir_target = dest.ends_with('/');
        let normalized = crate::util::fs_abstraction::normalize_abs(&dest)?;
        let is_dir = raw_dir_target
            || self
                .fs
                .metadata(&normalized)
                .map(|meta| meta.is_dir)
                .unwrap_or(false);
        let mut file_path = if is_dir {
            let code = sanitize_device_code(&self.platform.soc.device_code);
            let stamp = crate::util::time::format_utc_compact(now_ms());
            format!("{normalized}/hyper_tunerd_log_{code}_{stamp}.txt")
        } else {
            let name = normalized.rsplit('/').next().unwrap_or_default();
            validate::export_filename(name)?;
            normalized.clone()
        };
        if forbidden_dest(&file_path) {
            return Err(Error::new(
                ErrorCode::DestForbidden,
                format!("禁止寫入此位置：{file_path}"),
            ));
        }
        let parent = json_util::parent_dir(&file_path)?;
        if !self.fs.exists(&parent) {
            if arg_bool(&request.args, "mkdir").unwrap_or(false)
                || arg_bool(&request.args, "m").unwrap_or(false)
            {
                self.fs.mkdir_all(&parent, 0o755)?;
            } else {
                return Err(Error::new(
                    ErrorCode::DestNotWritable,
                    format!("目的地目錄不存在（可用 --mkdir 建立）：{parent}"),
                ));
            }
        }
        if !self.fs.exists(&parent) {
            return Err(Error::new(
                ErrorCode::DestNotWritable,
                format!("目的地目錄不存在：{parent}"),
            ));
        }
        // 解析符號連結後再檢查黑名單，避免 /sdcard 下的連結逃逸到 /data 或 /system。
        let real_parent = self.fs.realpath(&parent)?;
        if forbidden_dest(&real_parent) {
            return Err(Error::new(
                ErrorCode::DestForbidden,
                format!("禁止寫入此位置（解析後）：{real_parent}"),
            ));
        }
        if real_parent != parent {
            let name = file_path.rsplit('/').next().unwrap_or_default().to_string();
            validate::export_filename(&name)?;
            file_path = format!("{real_parent}/{name}");
        }
        let space = self.fs.statvfs(&parent)?;
        if space.free_bytes < 4 * 1024 * 1024 {
            return Err(Error::new(ErrorCode::NoSpace, "剩餘空間不足 4MB"));
        }
        if self.fs.exists(&file_path) && !arg_bool(&request.args, "overwrite").unwrap_or(false) {
            return Err(Error::new(
                ErrorCode::DestExists,
                format!("檔案已存在（可用 --overwrite 覆蓋）：{file_path}"),
            ));
        }

        let hours = request.args.get("hours").and_then(Value::as_u64);
        let since = hours.map(|value| now_ms().saturating_sub(value * 3_600_000));
        let rotate = self.profile.log.rotate;
        let mut lines = log::collect_lines(self.fs.as_ref(), &paths::log_file(), rotate, since)?;

        let redact =
            arg_bool(&request.args, "redact_pkg").unwrap_or(self.profile.export.redact_pkg);
        if redact {
            let mut redactor = log::Redactor::new();
            lines = lines
                .iter()
                .map(|line| redactor.redact_line(line))
                .collect();
        }

        let mut content = String::new();
        content.push_str("== HyperThermal & CoreTuner Pro 診斷報告 ==\n");
        content.push_str(&format!(
            "module_version={} schema={} exported_ms={}\n",
            env!("CARGO_PKG_VERSION"),
            crate::SCHEMA_VERSION,
            now_ms()
        ));
        content.push_str(&format!(
            "model={} device={} board={} soc={}\n",
            self.platform.soc.device_model,
            self.platform.soc.device_code,
            self.platform.soc.board_platform,
            self.platform.soc.soc_manufacturer
        ));
        content.push_str(&format!(
            "android={} sdk={} hyperos={} kernel_snippet={}\n",
            self.platform.soc.android_release,
            self.platform.soc.android_sdk,
            self.platform.soc.hyperos_version,
            self.platform
                .soc
                .kernel_release
                .split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" ")
        ));
        content.push_str("== 運作狀態 ==\n");
        content.push_str(&format!(
            "mode={} profile_mode={} failsafe={} bypass={} safe_mode={} dry_run={}\n",
            self.mode.as_str(),
            self.profile.thermal.mode,
            self.failsafe.phase.as_str(),
            self.bypass_active,
            self.safe_mode,
            self.dry_run
        ));
        content.push_str("== 事件摘要 ==\n");
        for event in self.events.recent(50) {
            content.push_str(&format!(
                "{} {} {}\n",
                event.ts_ms, event.kind, event.detail
            ));
        }
        content.push_str("== 被覆寫統計 ==\n");
        content.push_str(&format!(
            "locked_nodes={} hits_total={} hits_10s={}\n",
            self.anti.len(),
            self.anti.total_hits(),
            self.anti.hits_in_window(now_ms())
        ));
        if arg_bool(&request.args, "include_probe").unwrap_or(self.profile.export.include_probe) {
            content.push_str("== probe 報告 ==\n");
            let report = crate::platform::probe::probe_shallow(
                self.fs.as_ref(),
                &mut *self.props,
                &self.zone_map,
            )?;
            content.push_str(
                &serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string()),
            );
            content.push('\n');
        }
        if arg_bool(&request.args, "include_config").unwrap_or(self.profile.export.include_config) {
            content.push_str("== 目前設定 ==\n");
            content.push_str(
                &serde_json::to_string_pretty(&self.profile).unwrap_or_else(|_| "{}".to_string()),
            );
            content.push('\n');
        }
        content.push_str("== 日誌 ==\n");
        for line in &lines {
            content.push_str(line);
            content.push('\n');
        }

        json_util::write_bytes_atomic(self.fs.as_ref(), &file_path, content.as_bytes(), 0o644)?;
        if file_path.starts_with("/storage/emulated/") {
            if self.fs.chown(&file_path, 1023, 1023).is_err() {
                warnings.push("無法將檔案擁有者改為 media_rw".to_string());
            }
            if self.fs.set_mode(&file_path, 0o660).is_err() {
                warnings.push("無法將檔案權限改為 0660".to_string());
            }
        }
        let bytes = content.len();
        Ok(json!({
            "path": file_path,
            "bytes": bytes,
            "lines": content.lines().count(),
            "redacted": redact,
            "warnings": warnings,
        }))
    }

    fn cmd_fs_list(&self, request: &Request) -> Result<Value> {
        let dir = arg_str(&request.args, "dir")?;
        validate::abs_path(&dir)?;
        let normalized = crate::util::fs_abstraction::normalize_abs(&dir)?;
        let parent = json_util::parent_dir(&normalized).ok();
        if forbidden_dest(&normalized) {
            return Ok(json!({
                "dir": normalized,
                "parent": parent,
                "readable": false,
                "writable": false,
                "dirs": [],
                "truncated": false,
                "hidden_skipped": 0,
            }));
        }
        let writable = self
            .fs
            .metadata(&normalized)
            .map(|meta| meta.is_dir && (meta.mode & 0o222) != 0)
            .unwrap_or(false);
        let mut dirs = Vec::new();
        let mut hidden = 0usize;
        let mut truncated = false;
        match self.fs.read_dir(&normalized) {
            Ok(entries) => {
                for entry in entries {
                    if entry.name.starts_with('.') {
                        hidden += 1;
                        continue;
                    }
                    if !entry.is_dir || entry.is_symlink {
                        continue;
                    }
                    let (readable, writable_child) = self
                        .fs
                        .metadata(&entry.path)
                        .map(|meta| (true, (meta.mode & 0o222) != 0))
                        .unwrap_or((false, false));
                    dirs.push(json!({
                        "name": entry.name,
                        "path": entry.path,
                        "readable": readable,
                        "writable": writable_child,
                    }));
                }
            }
            Err(_) => {
                return Ok(json!({
                    "dir": normalized,
                    "parent": parent,
                    "readable": false,
                    "writable": false,
                    "dirs": [],
                    "truncated": false,
                    "hidden_skipped": hidden,
                }))
            }
        }
        dirs.truncate(500);
        if dirs.len() >= 500 {
            truncated = true;
        }
        Ok(json!({
            "dir": normalized,
            "parent": parent,
            "readable": true,
            "writable": writable,
            "dirs": dirs,
            "truncated": truncated,
            "hidden_skipped": hidden,
        }))
    }

    fn cmd_fs_mkdir(&self, request: &Request) -> Result<Value> {
        let dir = arg_str(&request.args, "dir")?;
        validate::abs_path(&dir)?;
        let normalized = crate::util::fs_abstraction::normalize_abs(&dir)?;
        if forbidden_dest(&normalized) {
            return Err(Error::new(
                ErrorCode::DestForbidden,
                format!("禁止在此建立目錄：{normalized}"),
            ));
        }
        let name = normalized.rsplit('/').next().unwrap_or_default();
        validate::mkdir_name(name)?;
        let parent = json_util::parent_dir(&normalized)?;
        let parent_meta = self.fs.metadata(&parent).map_err(|_| {
            Error::new(
                ErrorCode::DestNotWritable,
                format!("父目錄不存在：{parent}"),
            )
        })?;
        if !parent_meta.is_dir {
            return Err(Error::new(
                ErrorCode::DestNotWritable,
                format!("父路徑不是目錄：{parent}"),
            ));
        }
        if self.fs.exists(&normalized) {
            return Ok(json!({"path": normalized, "created": false}));
        }
        self.fs.mkdir_all(&normalized, 0o755)?;
        Ok(json!({"path": normalized, "created": true}))
    }

    fn cmd_update(&mut self, request: &Request) -> Result<Value> {
        let sub = arg_str(&request.args, "sub")?;
        match sub.as_str() {
            "status" => {
                let installer = if command_exists("ksud") {
                    Value::String("ksud".to_string())
                } else if command_exists("apd") {
                    Value::String("apd".to_string())
                } else {
                    Value::Null
                };
                let downloaded = self
                    .fs
                    .read_dir(&paths::update_dir())
                    .ok()
                    .and_then(|entries| {
                        entries
                            .into_iter()
                            .find(|entry| entry.name.ends_with(".zip"))
                            .map(|entry| entry.path)
                    });
                Ok(json!({
                    "current_version": env!("CARGO_PKG_VERSION"),
                    "current_version_code": 20000,
                    "repo_owner": validate::UPDATE_REPO_OWNER,
                    "repo_name": validate::UPDATE_REPO_NAME,
                    "backend": {
                        "curl": command_exists("curl"),
                        "wget": command_exists("wget"),
                        "installer": installer,
                    },
                    "last_check_ms": self.profile.update.last_check_ms,
                    "downloaded_zip": downloaded,
                    "network_allowed": true,
                }))
            }
            "download" => download_update(self.fs.as_ref(), &request.args),
            "check" => check_update(),
            "install" => {
                let zip = arg_str(&request.args, "zip")?;
                validate::abs_path(&zip)?;
                if !self.fs.exists(&zip) {
                    return Err(Error::new(
                        ErrorCode::NodeNotFound,
                        format!("找不到 zip：{zip}"),
                    ));
                }
                let incoming = request
                    .args
                    .get("version_code")
                    .and_then(Value::as_u64)
                    .or_else(|| zip_version_code(&zip));
                if let Some(code) = incoming {
                    if rejects_downgrade(
                        code,
                        arg_bool(&request.args, "allow_downgrade").unwrap_or(false),
                    ) {
                        return Err(Error::new(
                            ErrorCode::VersionDowngrade,
                            format!(
                                "拒絕降級：zip versionCode={code}，目前={}",
                                current_version_code()
                            ),
                        ));
                    }
                }
                let installer = if command_exists("ksud") {
                    "ksud"
                } else if command_exists("apd") {
                    "apd"
                } else {
                    return Err(Error::new(
                        ErrorCode::InstallUnsupported,
                        "找不到 ksud 或 apd，請在 Root 管理器中手動安裝",
                    ));
                };
                let output = std::process::Command::new(installer)
                    .arg("module")
                    .arg("install")
                    .arg(&zip)
                    .output()
                    .map_err(|err| Error::io(ErrorCode::Io, &err, installer))?;
                if !output.status.success() {
                    return Err(Error::new(
                        ErrorCode::Io,
                        format!(
                            "{installer} 安裝失敗：{}",
                            String::from_utf8_lossy(&output.stderr).trim()
                        ),
                    ));
                }
                let tail: String = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .rev()
                    .take(5)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(json!({
                    "installed": true,
                    "method": installer,
                    "restart_required": true,
                    "stdout_tail": tail,
                }))
            }
            other => Err(Error::new(
                ErrorCode::BadArg,
                format!("未知 update 子指令：{other}"),
            )),
        }
    }

    fn cmd_dry_run(&mut self, request: &Request) -> Result<Value> {
        let inner = arg_str(&request.args, "cmd")?;
        if !crate::ipc::is_known_command(&inner) {
            return Err(Error::new(ErrorCode::BadArg, format!("未知指令：{inner}")));
        }
        let mut inner_args = request
            .args
            .get("args")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Value::Object(map) = &mut inner_args {
            map.insert("dry_run".to_string(), Value::Bool(true));
        }
        let inner_request = Request {
            id: request.id.clone(),
            cmd: inner,
            args: inner_args,
            schema_version: request.schema_version,
        };
        let data = self.dispatch(&inner_request)?;
        Ok(json!({"dry_run": true, "inner": data, "writes_performed": 0}))
    }

    fn status_value(&self) -> Value {
        let sample_age = if self.telemetry.sample_ms == 0 {
            0
        } else {
            now_ms().saturating_sub(self.telemetry.sample_ms)
        };
        let zones: Vec<Value> = self
            .telemetry
            .zones
            .iter()
            .map(|zone| {
                json!({
                    "id": zone.id,
                    "type": zone.raw_type,
                    "category": zone.category,
                    "temp_c": zone.temp_c,
                    "valid": zone.valid,
                    "raw": zone.raw_value,
                    "unit": zone.unit.as_str(),
                })
            })
            .collect();
        let clusters: Vec<Value> = self
            .telemetry
            .cpu
            .clusters
            .iter()
            .map(|cluster| {
                json!({
                    "policy": cluster.policy,
                    "cpus": cluster.cpus,
                    "present": cluster.present,
                    "min_khz": cluster.min_khz,
                    "max_khz": cluster.max_khz,
                    "cur_khz": cluster.cur_khz,
                    "governor": cluster.governor,
                    "available_governors": cluster.available_governors,
                    "available_freqs_khz": cluster.available_freqs,
                    "overridden_count": 0,
                })
            })
            .collect();
        let cores: Vec<Value> = self
            .telemetry
            .cpu
            .cores
            .iter()
            .map(|core| {
                json!({
                    "id": core.id,
                    "online": core.online,
                    "cur_khz": core.cur_khz,
                    "load_pct": core.load_pct,
                    "cluster": core.cluster,
                    "protected": core.id == 0,
                })
            })
            .collect();
        let gpu = match &self.telemetry.gpu {
            Some(state) => json!({
                "available": self.platform.gpu.available(),
                "backend": self.platform.gpu.name(),
                "cur_khz": state.cur_khz,
                "min_khz": state.min_khz,
                "max_khz": state.max_khz,
                "load_pct": state.load_pct,
                "governor": state.governor,
                "temp_c": self.telemetry.max_temp_in(&["gpu"]),
            }),
            None => json!({
                "available": false,
                "backend": self.platform.gpu.name(),
                "cur_khz": null,
                "min_khz": null,
                "max_khz": null,
                "load_pct": null,
                "governor": null,
                "temp_c": self.telemetry.max_temp_in(&["gpu"]),
            }),
        };
        json!({
            "sample_age_ms": sample_age,
            "daemon": {
                "running": true,
                "uptime_s": now_ms().saturating_sub(self.started_ms) / 1_000,
                "started_ms": self.started_ms,
                "version": env!("CARGO_PKG_VERSION"),
                "version_code": current_version_code(),
                "pid": std::process::id(),
                "mode_safe_boot": self.safe_mode,
                "dry_run": self.dry_run,
                "degraded": self.degraded,
            },
            "thermal": {
                "mode": self.mode.as_str(),
                "profile_mode": self.profile.thermal.mode,
                "failsafe_active": self.failsafe.is_cooling(),
                "failsafe": {
                    "state": self.failsafe.phase.as_str(),
                    "reason": self.failsafe.reason.map(|reason| reason.as_str()),
                    "trigger_temp_c": if self.failsafe.last_trigger_ms == 0 { Value::Null } else { json!(self.failsafe.trigger_temp_c) },
                    "triggered_ms": if self.failsafe.last_trigger_ms == 0 { Value::Null } else { json!(self.failsafe.last_trigger_ms) },
                    "cooling_lock_remains_s": 0,
                    "bypass_block_remains_s": self.failsafe.bypass_block_remaining_s(&self.profile.failsafe, now_ms()),
                    "escalated": self.failsafe.escalated,
                },
                "bypass": {
                    "active": self.bypass_active,
                    "steps_applied": if self.bypass_active { vec![1, 2, 3] } else { Vec::<u8>::new() },
                },
                "curves": {
                    "cpu": {"active_stage": self.curve_cpu.active},
                    "gpu": {"active_stage": self.curve_gpu.active},
                    "battery": {"active_stage": self.curve_battery.active},
                },
                "zone_count": self.telemetry.zones.len(),
                "valid_zone_count": self.telemetry.zones.iter().filter(|zone| zone.valid).count(),
                "zones": zones,
            },
            "cpu": {"load_pct": self.telemetry.cpu.load_pct, "clusters": clusters, "cores": cores},
            "gpu": gpu,
            "battery": {
                "temp_c": self.telemetry.battery.temp_c,
                "voltage_mv": self.telemetry.battery.voltage_mv,
                "current_ma": self.telemetry.battery.current_ma,
                "power_w": self.telemetry.battery.power_w,
                "status": self.telemetry.battery.status,
                "level_pct": self.telemetry.battery.level_pct,
                "sign_calibrated": self.telemetry.battery.sign_calibrated,
            },
            "scene": {
                "foreground_pkg": self.telemetry.foreground.as_ref().map(|info| info.pkg.clone())
                    .or_else(|| self.applied_pkg.clone()),
                "active_profile": self.applied_pkg.clone().unwrap_or_else(|| "*".to_string()),
                "pending_pkg": self.scene.candidate,
                "debounce_remaining_ms": 0,
                "locked_nodes_count": self.anti.len(),
                "override_hits": self.anti.total_hits(),
                "override_hits_last_10s": self.anti.hits_in_window(now_ms()),
                "backoff_until_ms": 0,
            },
            "screen_on": self.telemetry.screen_on,
            "limits": {
                "cpu_temp_c": self.profile.failsafe.cpu_temp_c,
                "gpu_temp_c": self.profile.failsafe.gpu_temp_c,
                "battery_temp_c": self.profile.failsafe.battery_temp_c,
                "failsafe_tier": self.profile.failsafe.tier,
                "safe_freq_pct": self.profile.failsafe.safe_freq_pct,
            },
            "snapshot": {
                "nodes": self.snapshot.nodes.len(),
                "services": self.snapshot.services.len(),
                "mounts": self.snapshot.mounts.len(),
                "affinities": self.snapshot.affinities.len(),
                "last_restore_ok": self.snapshot.report_last.as_ref().map(|report| report.ok),
            },
        })
    }
}

/// 還原 hook：服務用 `ctl.start`、掛載用 `umount`、affinity 用 `sched_setaffinity`。
struct DaemonRestoreHook<'a> {
    props: &'a mut dyn PropRunner,
}

impl RestoreHook for DaemonRestoreHook<'_> {
    fn restore_affinity(&mut self, record: &crate::snapshot::AffinityRecord) -> Result<()> {
        let mask = u64::from_str_radix(&record.orig_mask, 16).map_err(|_| {
            Error::new(
                ErrorCode::Io,
                format!("非法 affinity mask：{}", record.orig_mask),
            )
        })?;
        let cpus = crate::scene::affinity::cpus_from_mask(mask);
        if cpus.is_empty() {
            return Ok(());
        }
        crate::scene::affinity::set_affinity(record.tid, &cpus)
    }

    fn restore_mount(&mut self, record: &crate::snapshot::MountRecord) -> Result<()> {
        crate::util::mount::umount(&record.target)
    }

    fn restore_service(&mut self, name: &str) -> Result<()> {
        crate::service::ctl::start(&mut *self.props, name).map(|_| ())
    }
}

fn acquire_singleton() -> Result<std::fs::File> {
    let path = paths::lock();
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|err| Error::io(ErrorCode::Io, &err, &path))?;
    // SAFETY: file.as_raw_fd() 是有效 fd；flock 不涉及記憶體。
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err(Error::new(
            ErrorCode::AlreadyRunning,
            "已有另一個 daemon 在執行",
        ));
    }
    Ok(file)
}

fn arg_str(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Error::new(ErrorCode::BadArg, format!("缺少參數 {key}")))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| *value != "-")
        .map(str::to_string)
}

fn arg_i64(args: &Value, key: &str) -> Result<i64> {
    args.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| Error::new(ErrorCode::BadArg, format!("缺少整數參數 {key}")))
}

fn arg_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

fn opt_freq(args: &Value, key: &str) -> Result<Option<u32>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text == "-" => Ok(None),
        Some(Value::Number(number)) => {
            let value = number
                .as_i64()
                .ok_or_else(|| Error::new(ErrorCode::FreqInvalid, format!("{key} 不是整數")))?;
            Ok(Some(validate::frequency_khz(value)?))
        }
        Some(_) => Err(Error::new(
            ErrorCode::FreqInvalid,
            format!("{key} 必須是數字或 `-`"),
        )),
    }
}

fn preset_name(args: &Value) -> Result<String> {
    let name = arg_str(args, "name")?;
    validate::preset_name(&name)?;
    Ok(name)
}

fn upsert_cluster(
    profile: &mut Profile,
    policy: u32,
    min_khz: u32,
    max_khz: u32,
    governor: Option<String>,
) {
    for cluster in &mut profile.cpu.clusters {
        if cluster.policy == policy {
            cluster.min_khz = Some(min_khz);
            cluster.max_khz = Some(max_khz);
            cluster.governor = governor;
            return;
        }
    }
    profile.cpu.clusters.push(crate::config::ClusterConfig {
        policy,
        min_khz: Some(min_khz),
        max_khz: Some(max_khz),
        governor,
    });
}

fn merge_json(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(base_map), Value::Object(patch_map)) => {
            for (key, value) in patch_map {
                match base_map.get_mut(key) {
                    Some(slot) => merge_json(slot, value),
                    None => {
                        base_map.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (base_slot, patch_value) => *base_slot = patch_value.clone(),
    }
}

/// 目前版本的 versionCode（`major*10000 + minor*100 + patch`）。
fn current_version_code() -> u64 {
    parse_version_code(env!("CARGO_PKG_VERSION")).unwrap_or(0)
}

/// 預設拒絕「同版或降級」，除非使用者明確允許。
fn rejects_downgrade(incoming: u64, allow: bool) -> bool {
    incoming <= current_version_code() && !allow
}

/// 解析 `v2.1.3` / `2.1.3`。
fn parse_version_code(text: &str) -> Option<u64> {
    let mut parts = text.trim().trim_start_matches('v').split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    Some(major * 10_000 + minor * 100 + patch)
}

/// 從 zip 內的 module.prop 讀 versionCode（安裝前唯一一次 spawn；不在輪詢路徑）。
fn zip_version_code(path: &str) -> Option<u64> {
    let output = std::process::Command::new("unzip")
        .args(["-p", path, "module.prop"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .find_map(|line| line.strip_prefix("versionCode="))
        .and_then(|value| value.trim().parse::<u64>().ok())
}

/// 取得 GitHub 上最新的 update.json（使用者觸發；在工作執行緒執行）。
fn check_update() -> Result<Value> {
    let url = format!(
        "https://github.com/{}/{}/releases/latest/download/update.json",
        validate::UPDATE_REPO_OWNER,
        validate::UPDATE_REPO_NAME
    );
    let text = fetch_url_text(&url, 15)?;
    let manifest: Value = serde_json::from_str(&text).map_err(|err| {
        Error::new(
            ErrorCode::DownloadFailed,
            format!("update.json 格式錯誤：{err}"),
        )
    })?;
    let code = manifest
        .get("versionCode")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::new(ErrorCode::DownloadFailed, "update.json 缺少 versionCode"))?;
    let current = current_version_code();
    Ok(json!({
        "version": manifest.get("version").and_then(Value::as_str).unwrap_or(""),
        "versionCode": code,
        "zipUrl": manifest.get("zipUrl").and_then(Value::as_str).unwrap_or(""),
        "sha256": manifest.get("sha256").and_then(Value::as_str).unwrap_or(""),
        "changelog": manifest.get("changelog").and_then(Value::as_str).unwrap_or(""),
        "current_version_code": current,
        "update_available": code > current,
        "checked_ms": now_ms(),
    }))
}

const CURL_CANDIDATES: [&str; 4] = [
    "curl",
    "/data/adb/ksu/bin/curl",
    "/data/adb/magisk/curl",
    "/data/adb/ap/bin/curl",
];
const WGET_CANDIDATES: [&str; 4] = [
    "wget",
    "/data/adb/ksu/bin/wget",
    "/data/adb/magisk/wget",
    "/data/adb/ap/bin/wget",
];
const BUSYBOX_CANDIDATES: [&str; 4] = [
    "busybox",
    "/data/adb/ksu/bin/busybox",
    "/data/adb/magisk/busybox",
    "/data/adb/ap/bin/busybox",
];

fn first_tool(candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find(|name| command_exists(name))
        .map(|name| (*name).to_string())
}

/// 以 curl / wget 取得小型文字檔（僅 https）。
fn fetch_url_text(url: &str, max_time_s: u64) -> Result<String> {
    if let Some(curl) = first_tool(&CURL_CANDIDATES) {
        let output = std::process::Command::new(&curl)
            .args([
                "-fsSL",
                "--proto",
                "=https",
                "--max-time",
                &max_time_s.to_string(),
                url,
            ])
            .output()
            .map_err(|err| Error::io(ErrorCode::DownloadFailed, &err, &curl))?;
        if !output.status.success() {
            return Err(Error::new(
                ErrorCode::DownloadFailed,
                format!(
                    "{curl} 讀取 update.json 失敗：{}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            ));
        }
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    if let Some(wget) = first_tool(&WGET_CANDIDATES) {
        let output = std::process::Command::new(&wget)
            .args(["-qO-", url])
            .output()
            .map_err(|err| Error::io(ErrorCode::DownloadFailed, &err, &wget))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        return Err(Error::new(
            ErrorCode::DownloadFailed,
            format!(
                "{wget} 讀取 update.json 失敗：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    if let Some(busybox) = first_tool(&BUSYBOX_CANDIDATES) {
        let output = std::process::Command::new(&busybox)
            .args(["wget", "-qO-", url])
            .output()
            .map_err(|err| Error::io(ErrorCode::DownloadFailed, &err, &busybox))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        return Err(Error::new(
            ErrorCode::DownloadFailed,
            format!(
                "{busybox} wget 讀取 update.json 失敗：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Err(Error::new(
        ErrorCode::DownloadFailed,
        "找不到 curl、wget 或 busybox，無法檢查更新",
    ))
}

/// 下載並校驗更新 zip（可在工作執行緒執行，不觸碰 daemon 狀態）。
fn download_update(fs: &dyn Fs, args: &Value) -> Result<Value> {
    let url = arg_str(args, "url")?;
    validate::update_zip_url(&url)?;
    let expected = arg_str(args, "sha256")?;
    validate::sha256_hex(&expected)?;
    fs.mkdir_all(&paths::update_dir(), 0o700)?;
    let tmp = format!("{}/download.tmp", paths::update_dir());
    download_to(&tmp, &url)?;
    let bytes = match fs.read_bytes(&tmp, 128 * 1024 * 1024) {
        Ok(bytes) => bytes,
        Err(err) => {
            let _ = fs.remove_file(&tmp);
            return Err(err);
        }
    };
    let digest = crate::util::sha256::digest(&bytes);
    if !crate::util::sha256::verify_hex(&expected, &digest) {
        let _ = fs.remove_file(&tmp);
        return Err(Error::new(
            ErrorCode::HashMismatch,
            "下載檔案的 SHA-256 不符，已刪除",
        ));
    }
    let file_name = url
        .rsplit('/')
        .next()
        .filter(|name| name.ends_with(".zip"))
        .ok_or_else(|| Error::new(ErrorCode::BadArg, "網址缺少 zip 檔名"))?;
    validate::single_filename(file_name)?;
    let final_path = format!("{}/{file_name}", paths::update_dir());
    if fs.exists(&final_path) {
        fs.remove_file(&final_path)?;
    }
    fs.rename(&tmp, &final_path)?;
    let state = json!({
        "last_check_ms": now_ms(),
        "downloaded_zip": final_path,
    });
    let _ = json_util::write_json_atomic(
        fs,
        &format!("{}/update_state.json", paths::update_dir()),
        &state,
    );
    Ok(json!({
        "path": final_path,
        "bytes": bytes.len(),
        "sha256": crate::util::sha256::hex(&digest),
    }))
}

/// 匯出目的地黑名單（契約 §6.6）。
fn forbidden_dest(path: &str) -> bool {
    const PREFIXES: [&str; 16] = [
        "/proc",
        "/sys",
        "/dev",
        "/system",
        "/system_ext",
        "/vendor",
        "/product",
        "/odm",
        "/apex",
        "/boot",
        "/metadata",
        "/data/adb/modules",
        "/data/adb/ksu",
        "/data/adb/ap",
        "/data/adb/magisk",
        "/data/adb/hyper_core_tuner",
    ];
    PREFIXES
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
}

/// 把裝置代號清理成檔名安全字元。
fn sanitize_device_code(code: &str) -> String {
    let cleaned: String = code
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "device".to_string()
    } else {
        cleaned
    }
}

/// 檢查外部命令是否可用（只在使用者觸發的流程呼叫）。
fn command_exists(bin: &str) -> bool {
    for flag in ["--version", "--help"] {
        if let Ok(output) = std::process::Command::new(bin).arg(flag).output() {
            if output.status.success() {
                return true;
            }
        }
    }
    false
}

/// 使用 curl（優先）或 wget 下載。
fn download_to(target: &str, url: &str) -> Result<()> {
    if let Some(curl) = first_tool(&CURL_CANDIDATES) {
        let output = std::process::Command::new(&curl)
            .args([
                "-fL",
                "--proto",
                "=https",
                "--max-time",
                "180",
                "-o",
                target,
                url,
            ])
            .output()
            .map_err(|err| Error::io(ErrorCode::DownloadFailed, &err, &curl))?;
        if output.status.success() {
            return Ok(());
        }
        return Err(Error::new(
            ErrorCode::DownloadFailed,
            format!(
                "{curl} 下載失敗：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    if let Some(wget) = first_tool(&WGET_CANDIDATES) {
        let output = std::process::Command::new(&wget)
            .args(["--https-only", "-O", target, url])
            .output()
            .map_err(|err| Error::io(ErrorCode::DownloadFailed, &err, &wget))?;
        if output.status.success() {
            return Ok(());
        }
        return Err(Error::new(
            ErrorCode::DownloadFailed,
            format!(
                "{wget} 下載失敗：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    if let Some(busybox) = first_tool(&BUSYBOX_CANDIDATES) {
        let output = std::process::Command::new(&busybox)
            .args(["wget", "-O", target, url])
            .output()
            .map_err(|err| Error::io(ErrorCode::DownloadFailed, &err, &busybox))?;
        if output.status.success() {
            return Ok(());
        }
        return Err(Error::new(
            ErrorCode::DownloadFailed,
            format!(
                "{busybox} wget 下載失敗：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Err(Error::new(
        ErrorCode::DownloadFailed,
        "找不到 curl、wget 或 busybox，無法下載更新",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::ctl::PropRunner;
    use crate::util::fs_abstraction::MemoryFs;

    struct FakeProps;

    impl PropRunner for FakeProps {
        fn getprop(&mut self, _key: &str) -> Result<String> {
            Ok(String::new())
        }
        fn setprop(&mut self, _key: &str, _value: &str) -> Result<()> {
            Ok(())
        }
    }

    fn test_fs() -> MemoryFs {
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
        fs.put("/proc/stat", "cpu  100 0 100 400 100 0 0 0 0 0\n");
        fs.mkdir("/sys/class/power_supply/battery");
        fs.put("/sys/class/power_supply/battery/temp", "335\n");
        fs.put("/sys/class/power_supply/battery/current_now", "-1500000\n");
        fs.put("/sys/class/power_supply/battery/voltage_now", "4312000\n");
        fs.put("/sys/class/power_supply/battery/status", "Discharging\n");
        fs.put("/sys/class/power_supply/battery/capacity", "68\n");
        fs.mkdir("/sys/class/thermal/thermal_zone0");
        fs.put("/sys/class/thermal/thermal_zone0/type", "gpuss-0-usr\n");
        fs.put("/sys/class/thermal/thermal_zone0/temp", "41200\n");
        fs
    }

    fn daemon() -> Daemon {
        let fs: Arc<dyn Fs> = Arc::new(test_fs());
        match Daemon::open(
            fs,
            Box::new(FakeProps),
            DaemonOptions {
                bind_socket: false,
                dry_run: false,
                log_level: Level::Debug,
            },
        ) {
            Ok(daemon) => daemon,
            Err(err) => panic!("{err}"),
        }
    }

    fn request(cmd: &str, args: Value) -> Request {
        Request {
            id: "test".to_string(),
            cmd: cmd.to_string(),
            args,
            schema_version: 2,
        }
    }

    #[test]
    fn version_and_status_respond() {
        let mut daemon = daemon();
        let response = daemon.handle(&request("version", json!({})));
        assert!(response.ok);
        let status = daemon.handle(&request("status", json!({})));
        assert!(status.ok);
        let data = status.data.unwrap_or(Value::Null);
        assert_eq!(data["daemon"]["running"], json!(true));
        assert_eq!(data["thermal"]["mode"], json!("stock"));
        assert_eq!(data["cpu"]["clusters"][0]["policy"], json!(0));
        assert_eq!(data["battery"]["temp_c"], json!(33.5));
    }

    #[test]
    fn lock_cpu_writes_and_persists() {
        let mut daemon = daemon();
        let response = daemon.handle(&request(
            "lock-cpu",
            json!({"policy": 0, "min_khz": 600000, "max_khz": 1200000, "governor": "schedutil"}),
        ));
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(
            daemon
                .fs
                .read_to_string("/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq")
                .unwrap_or_default(),
            "1200000\n"
        );
        assert_eq!(daemon.profile.cpu.clusters[0].max_khz, Some(1_200_000));
    }

    #[test]
    fn curve_set_and_get_roundtrip() {
        let mut daemon = daemon();
        let stages = json!([
            {"temp_c": 40.0, "freq_cap_pct": 100},
            {"temp_c": 50.0, "freq_cap_pct": 80},
            {"temp_c": 60.0, "freq_cap_pct": 60}
        ]);
        let response = daemon.handle(&request(
            "thermal-curve",
            json!({"target": "cpu", "sub": "set", "value": {"enabled": true, "hysteresis_c": 3.0, "stages": stages}}),
        ));
        assert!(response.ok, "{:?}", response.error);
        let get = daemon.handle(&request(
            "thermal-curve",
            json!({"target": "cpu", "sub": "get"}),
        ));
        assert!(get.ok);
        let data = get.data.unwrap_or(Value::Null);
        assert_eq!(data["stages"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn safe_mode_get_and_clear() {
        let mut daemon = daemon();
        let _ = daemon.fs.write(
            "/data/adb/hyper_core_tuner/state/safe_mode",
            br#"{"reason":"boot_guard","since_ms":123}"#,
        );
        let get = daemon.handle(&request("safe-mode", json!({"sub": "get"})));
        assert!(get.ok);
        let data = get.data.unwrap_or(Value::Null);
        assert_eq!(data["forced"], json!(true));
        let clear = daemon.handle(&request("safe-mode", json!({"sub": "clear"})));
        assert!(clear.ok);
        assert!(!daemon
            .fs
            .exists("/data/adb/hyper_core_tuner/state/safe_mode"));
    }

    #[test]
    fn version_code_is_major_10000() {
        assert_eq!(parse_version_code("v2.0.0"), Some(20_000));
        assert_eq!(parse_version_code("2.1.3"), Some(20_103));
        assert_eq!(parse_version_code("bad"), None);
        let current = current_version_code();
        assert!(rejects_downgrade(current, false));
        assert!(rejects_downgrade(current.saturating_sub(1), false));
        assert!(!rejects_downgrade(current.saturating_add(1), false));
        assert!(!rejects_downgrade(current, true));
    }

    #[test]
    fn affinity_mask_hex_roundtrip() {
        let text = mask_from_cpus(&[0, 2, 4]);
        assert_eq!(u64::from_str_radix(&text, 16).ok(), Some(0b10101));
    }

    #[test]
    fn module_description_rewrites_only_description() {
        let fs = MemoryFs::new();
        let _ = fs.mkdir_all("/data/adb/modules/hyper_core_tuner", 0o755);
        let path = "/data/adb/modules/hyper_core_tuner/module.prop";
        let _ = fs.write(
            path,
            b"id=hyper_core_tuner\nname=Test\ndescription=hello\nversion=v1\n",
        );
        write_module_description(&fs, Some("CPU溫度：41.2°C ｜ hello"));
        let text = fs.read_to_string(path).unwrap_or_default();
        assert!(text.contains("description=CPU溫度：41.2°C ｜ hello\n"));
        assert!(text.contains("id=hyper_core_tuner\n"));
        assert!(text.contains("version=v1\n"));
    }

    #[test]
    fn bypass_requires_acknowledgement() {
        let mut daemon = daemon();
        let response = daemon.handle(&request(
            "set-temp-mode",
            json!({"mode": "bypass", "ack": false}),
        ));
        assert!(!response.ok);
        assert_eq!(
            response.error.map(|err| err.code),
            Some("E_RISK_NOT_ACK".to_string())
        );
    }
}
