//! 原廠值快照與還原（`state/original_snapshot.json`）。
//!
//! 這是整個模組的「後悔藥」（CONTRACT.md §5.3、§7 安全鐵律 1、9）：
//! - 第一次碰任何節點前，先把原值與原權限寫入快照並 **fsync 落盤**；
//! - 快照只增不刪：即使已還原，記錄仍保留，下次再鎖頻時仍以原廠值為基準；
//! - `reset-all`、卸載、停用、熔斷退出全部走同一個 [`Snapshot::restore_all`]；
//! - 任何單項還原失敗都不中止，最後彙整成報告。
//!
//! 為什麼需要 `pending`：`prepare_node` 落盤後、真正 `write()` 前若斷電，下一次
//! 開機時快照會有一筆「已記錄、未確認」的節點。這種記錄仍然有效（原值正確），
//! 但可用來判斷上次是否異常中斷，因此保留旗標而不刪除。

use serde::{Deserialize, Serialize};

use crate::util::fs_abstraction::Fs;
use crate::util::json;
use crate::util::sysfs::{self, SnapshotSink};
use crate::util::time::now_ms;
use crate::util::{Error, ErrorCode, Result};

/// 快照格式版本（與 `schema_version` 一致）。
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 2;

/// 單一節點的原廠記錄。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeRecord {
    /// 節點路徑。
    pub path: String,
    /// 原廠值（去除空白）。
    pub value: String,
    /// 原權限位。
    pub mode: u32,
    /// 原擁有者 uid。
    pub uid: u32,
    /// 原擁有者 gid。
    pub gid: u32,
    /// 最近一次寫入的值。
    pub written_value: Option<String>,
    /// 最近一次寫入時間。
    pub written_ms: Option<u64>,
    /// 已記錄但尚未確認寫入成功。
    pub pending: bool,
    /// 是否已還原（保留記錄，不刪除）。
    pub restored: bool,
    /// 寫入來源（`user` / `app_rule` / `curve` / `failsafe` / `bypass`）。
    pub source: String,
    /// 最後一次失敗原因（若有）。
    pub last_error: Option<String>,
}

/// 被停止的系統服務。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceRecord {
    /// 服務名稱。
    pub name: String,
    /// 停止前狀態（`running` / `stopped`）。
    pub state_before: String,
    /// 停止時間。
    pub stopped_ms: Option<u64>,
    /// 是否已還原（`ctl.start`）。
    pub restored: bool,
    /// 最後錯誤。
    pub last_error: Option<String>,
}

/// bind mount 記錄。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MountRecord {
    /// 覆蓋目標。
    pub target: String,
    /// 影子檔來源。
    pub source: String,
    /// 檔案系統（`none` 代表 bind）。
    pub fs: String,
    /// 掛載時間。
    pub mounted_ms: Option<u64>,
    /// 是否已卸載。
    pub umounted: bool,
    /// 掛載時是否位於全域 namespace。
    pub ns_ok: bool,
}

/// 被修改過的執行緒 affinity。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AffinityRecord {
    /// 進程 pid。
    pub pid: i32,
    /// 執行緒 tid。
    pub tid: i32,
    /// 執行緒名稱。
    pub comm: String,
    /// 原始 mask（十六進位字串）。
    pub orig_mask: String,
    /// 套用的 mask。
    pub applied_mask: String,
    /// 套用時間。
    pub applied_ms: u64,
    /// 是否已還原。
    pub restored: bool,
}

/// 還原項目類型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RestoreKind {
    /// sysfs 節點。
    Node,
    /// 系統服務。
    Service,
    /// bind mount。
    Mount,
    /// 執行緒 affinity。
    Affinity,
}

/// 單筆還原結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreItem {
    /// 類型。
    pub kind: RestoreKind,
    /// 對象（節點路徑 / 服務名 / 掛載點 / pid:tid）。
    pub target: String,
    /// 還原前值。
    pub from: String,
    /// 還原後值。
    pub to: String,
    /// 是否成功。
    pub ok: bool,
}

/// 還原失敗。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreFailure {
    /// 類型。
    pub kind: RestoreKind,
    /// 對象。
    pub target: String,
    /// 錯誤碼字串（`E_*`）。
    pub code: String,
    /// 說明。
    pub message: String,
}

/// 還原報告（同時存入 `report_last`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RestoreReport {
    /// 成功項目。
    pub restored: Vec<RestoreItem>,
    /// 失敗項目。
    pub failures: Vec<RestoreFailure>,
    /// 是否全部成功。
    pub ok: bool,
}

/// 還原時需要存取核心能力的部分（由 daemon/scene 實作，測試用假物件）。
///
/// `snapshot` 模組本身不直接呼叫 `sched_setaffinity`、`ctl.start` 或 `mount`，
/// 以免把「資料」與「副作用」綁死，也讓還原流程可以完整單元測試（契約 D31）。
pub trait RestoreHook {
    /// 還原執行緒 affinity。
    fn restore_affinity(&mut self, record: &AffinityRecord) -> Result<()>;
    /// 卸載 bind mount。
    fn restore_mount(&mut self, record: &MountRecord) -> Result<()>;
    /// 重新啟動被停止的服務。
    fn restore_service(&mut self, name: &str) -> Result<()>;
}

/// 完整快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    /// 格式版本。
    pub schema_version: u32,
    /// 建立時間。
    pub created_ms: u64,
    /// 最後更新時間。
    pub updated_ms: u64,
    /// 寫入時的模組版本（僅供診斷）。
    pub module_version: String,
    /// 節點記錄（只增不刪）。
    pub nodes: Vec<NodeRecord>,
    /// 服務記錄。
    pub services: Vec<ServiceRecord>,
    /// 掛載記錄。
    pub mounts: Vec<MountRecord>,
    /// affinity 記錄。
    pub affinities: Vec<AffinityRecord>,
    /// 最近一次還原報告。
    pub report_last: Option<RestoreReport>,
    /// 儲存路徑（不序列化；由 `load_or_create` 設定，內部落盤用）。
    #[serde(skip, default = "default_save_path")]
    pub save_path: String,
}

fn default_save_path() -> String {
    crate::config::paths::snapshot()
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            created_ms: 0,
            updated_ms: 0,
            module_version: String::new(),
            nodes: Vec::new(),
            services: Vec::new(),
            mounts: Vec::new(),
            affinities: Vec::new(),
            report_last: None,
            save_path: default_save_path(),
        }
    }
}

impl Snapshot {
    /// 建立新快照（`created_ms` 為現在）。
    pub fn new() -> Self {
        let now = now_ms();
        Self {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            created_ms: now,
            updated_ms: now,
            module_version: env!("CARGO_PKG_VERSION").to_string(),
            ..Self::default()
        }
    }

    /// 載入或建立。
    ///
    /// 檔案存在但解析失敗時**不覆蓋**（避免毀掉唯一能還原的資料），
    /// 直接回 `E_CONFIG_SCHEMA` 讓 daemon 進入安全模式。
    pub fn load_or_create(fs: &dyn Fs, path: &str) -> Result<Self> {
        if !fs.exists(path) {
            let snapshot = Self::new();
            snapshot.save(fs, path)?;
            return Ok(snapshot);
        }
        let mut snapshot: Self = json::read_json(fs, path)?;
        snapshot.save_path = path.to_string();
        snapshot.schema_version = SNAPSHOT_SCHEMA_VERSION;
        if snapshot.created_ms == 0 {
            snapshot.created_ms = now_ms();
        }
        Ok(snapshot)
    }

    /// 原子寫入快照（0600）並更新時間（指定路徑）。
    pub fn save(&self, fs: &dyn Fs, path: &str) -> Result<()> {
        json::write_json_atomic(fs, path, self)
    }

    /// 原子寫入到自己的 `save_path`（內部使用，確保永遠寫回同一份快照）。
    fn persist(&self, fs: &dyn Fs) -> Result<()> {
        json::write_json_atomic(fs, &self.save_path, self)
    }

    /// 找出節點記錄。
    pub fn node(&self, path: &str) -> Option<&NodeRecord> {
        self.nodes.iter().find(|record| record.path == path)
    }

    /// 找出節點記錄（可變）。
    pub fn node_mut(&mut self, path: &str) -> Option<&mut NodeRecord> {
        self.nodes.iter_mut().find(|record| record.path == path)
    }

    /// 尚未確認寫入的節點數（診斷用）。
    pub fn pending_nodes(&self) -> usize {
        self.nodes.iter().filter(|record| record.pending).count()
    }

    /// 尚未還原的節點數。
    pub fn unrestored_nodes(&self) -> usize {
        self.nodes.iter().filter(|record| !record.restored).count()
    }

    /// 設定某節點的寫入來源（下一次 prepare/commit 落盤）。
    pub fn set_source(&mut self, path: &str, source: &str) {
        if let Some(record) = self.node_mut(path) {
            record.source = source.to_string();
        }
    }

    /// 記錄節點原值（**必須在寫入前呼叫**，且本函式會先落盤才回傳）。
    ///
    /// 若節點已有記錄：
    /// - 已還原過 → 沿用**原廠值**，只把 `restored` 設回 false（不可覆寫成目前值）；
    /// - 尚未還原 → 同樣沿用原廠值，更新 `pending`。
    pub fn prepare_node(&mut self, fs: &dyn Fs, path: &str) -> Result<String> {
        let current = fs.read_to_string(path)?.trim().to_string();
        let metadata = fs.metadata(path).ok();
        let mode = metadata.as_ref().map(|meta| meta.mode).unwrap_or(0o644);
        let uid = metadata.as_ref().map(|meta| meta.uid).unwrap_or(0);
        let gid = metadata.as_ref().map(|meta| meta.gid).unwrap_or(0);

        if let Some(record) = self.node_mut(path) {
            record.pending = true;
            record.restored = false;
            record.written_ms = None;
            record.written_value = None;
            record.last_error = None;
        } else {
            self.nodes.push(NodeRecord {
                path: path.to_string(),
                value: current.clone(),
                mode,
                uid,
                gid,
                written_value: None,
                written_ms: None,
                pending: true,
                restored: false,
                source: String::new(),
                last_error: None,
            });
        }
        self.updated_ms = now_ms();
        // 安全鐵律：先確認快照落盤，才允許呼叫端寫節點。
        self.persist(fs)?;
        Ok(current)
    }

    /// 標記節點寫入成功（`pending=false`），並落盤。
    pub fn commit_node(&mut self, fs: &dyn Fs, path: &str, value: &str) -> Result<()> {
        let now = now_ms();
        {
            let Some(record) = self.node_mut(path) else {
                return Err(Error::new(
                    ErrorCode::SnapshotRequired,
                    format!("節點沒有快照記錄，拒絕提交：{path}"),
                ));
            };
            record.pending = false;
            record.restored = false;
            record.written_value = Some(value.to_string());
            record.written_ms = Some(now);
            record.last_error = None;
        }
        self.updated_ms = now;
        self.persist(fs)
    }

    /// 記錄即將停止的服務。
    pub fn prepare_service(&mut self, fs: &dyn Fs, name: &str, state_before: &str) -> Result<()> {
        if let Some(record) = self.services.iter_mut().find(|item| item.name == name) {
            record.state_before = state_before.to_string();
            record.restored = false;
            record.last_error = None;
        } else {
            self.services.push(ServiceRecord {
                name: name.to_string(),
                state_before: state_before.to_string(),
                stopped_ms: None,
                restored: false,
                last_error: None,
            });
        }
        self.updated_ms = now_ms();
        self.persist(fs)
    }

    /// 記錄服務已停止。
    pub fn mark_service_stopped(&mut self, fs: &dyn Fs, name: &str) -> Result<()> {
        let now = now_ms();
        if let Some(record) = self.services.iter_mut().find(|item| item.name == name) {
            record.stopped_ms = Some(now);
        }
        self.updated_ms = now;
        self.persist(fs)
    }

    /// 記錄即將建立的 bind mount。
    pub fn prepare_mount(
        &mut self,
        fs: &dyn Fs,
        target: &str,
        source: &str,
        ns_ok: bool,
    ) -> Result<()> {
        if let Some(record) = self.mounts.iter_mut().find(|item| item.target == target) {
            record.source = source.to_string();
            record.umounted = false;
            record.ns_ok = ns_ok;
        } else {
            self.mounts.push(MountRecord {
                target: target.to_string(),
                source: source.to_string(),
                fs: "none".to_string(),
                mounted_ms: None,
                umounted: false,
                ns_ok,
            });
        }
        self.updated_ms = now_ms();
        self.persist(fs)
    }

    /// 記錄掛載完成。
    pub fn mark_mounted(&mut self, fs: &dyn Fs, target: &str) -> Result<()> {
        let now = now_ms();
        if let Some(record) = self.mounts.iter_mut().find(|item| item.target == target) {
            record.mounted_ms = Some(now);
        }
        self.updated_ms = now;
        self.persist(fs)
    }

    /// 記錄 affinity 變更（寫入前呼叫）。
    pub fn prepare_affinity(&mut self, fs: &dyn Fs, record: AffinityRecord) -> Result<()> {
        if let Some(existing) = self
            .affinities
            .iter_mut()
            .find(|item| item.pid == record.pid && item.tid == record.tid)
        {
            // 保留最早的原始 mask（那是唯一能真正還原的資訊）。
            existing.comm = record.comm;
            existing.applied_mask = record.applied_mask;
            existing.applied_ms = record.applied_ms;
            existing.restored = false;
        } else {
            self.affinities.push(record);
        }
        self.updated_ms = now_ms();
        self.persist(fs)
    }

    /// 還原全部（順序：affinity → mount → service → node 逆序）。
    ///
    /// 單項失敗不中止；`report.ok` 只有在零失敗時為真。
    /// 還原完成後把報告寫入快照的 `report_last` 並落盤。
    pub fn restore_all(
        &mut self,
        fs: &dyn Fs,
        hook: &mut dyn RestoreHook,
    ) -> Result<RestoreReport> {
        let mut report = RestoreReport::default();

        // 1) affinity（先放開綁核，避免影響後續還原程序）。
        for record in self.affinities.iter_mut().filter(|item| !item.restored) {
            match hook.restore_affinity(record) {
                Ok(()) => {
                    record.restored = true;
                    report.restored.push(RestoreItem {
                        kind: RestoreKind::Affinity,
                        target: format!("{}:{}", record.pid, record.tid),
                        from: record.applied_mask.clone(),
                        to: record.orig_mask.clone(),
                        ok: true,
                    });
                }
                Err(err) => {
                    report.failures.push(RestoreFailure {
                        kind: RestoreKind::Affinity,
                        target: format!("{}:{}", record.pid, record.tid),
                        code: err.code.as_str().to_string(),
                        message: err.message.clone(),
                    });
                }
            }
        }

        // 2) bind mount（避免留下覆蓋 /vendor 的檔案）。
        for record in self.mounts.iter_mut().filter(|item| !item.umounted) {
            match hook.restore_mount(record) {
                Ok(()) => {
                    record.umounted = true;
                    report.restored.push(RestoreItem {
                        kind: RestoreKind::Mount,
                        target: record.target.clone(),
                        from: "mounted".to_string(),
                        to: "umounted".to_string(),
                        ok: true,
                    });
                }
                Err(err) => {
                    report.failures.push(RestoreFailure {
                        kind: RestoreKind::Mount,
                        target: record.target.clone(),
                        code: err.code.as_str().to_string(),
                        message: err.message.clone(),
                    });
                }
            }
        }

        // 3) 服務（把溫控服務拉回來）。
        let mut service_names: Vec<String> = self
            .services
            .iter()
            .filter(|item| !item.restored)
            .map(|item| item.name.clone())
            .collect();
        for name in service_names.drain(..) {
            match hook.restore_service(&name) {
                Ok(()) => {
                    if let Some(record) = self.services.iter_mut().find(|item| item.name == name) {
                        record.restored = true;
                    }
                    report.restored.push(RestoreItem {
                        kind: RestoreKind::Service,
                        target: name,
                        from: "stopped".to_string(),
                        to: "started".to_string(),
                        ok: true,
                    });
                }
                Err(err) => {
                    if let Some(record) = self.services.iter_mut().find(|item| item.name == name) {
                        record.last_error = Some(err.message.clone());
                    }
                    report.failures.push(RestoreFailure {
                        kind: RestoreKind::Service,
                        target: name,
                        code: err.code.as_str().to_string(),
                        message: err.message.clone(),
                    });
                }
            }
        }

        // 4) 節點（逆序，先還原後寫入的）。
        for record in self.nodes.iter_mut().rev() {
            if record.restored || record.value.is_empty() {
                continue;
            }
            match sysfs::restore_node(fs, &record.path, &record.value) {
                Ok(()) => {
                    // 權限也還原（L2 可能把它改成 0444）。
                    let _ = fs.set_mode(&record.path, record.mode);
                    record.restored = true;
                    record.pending = false;
                    record.last_error = None;
                    report.restored.push(RestoreItem {
                        kind: RestoreKind::Node,
                        target: record.path.clone(),
                        from: record.written_value.clone().unwrap_or_default(),
                        to: record.value.clone(),
                        ok: true,
                    });
                }
                Err(err) => {
                    record.last_error = Some(err.message.clone());
                    report.failures.push(RestoreFailure {
                        kind: RestoreKind::Node,
                        target: record.path.clone(),
                        code: err.code.as_str().to_string(),
                        message: err.message.clone(),
                    });
                }
            }
        }

        report.ok = report.failures.is_empty();
        self.report_last = Some(report.clone());
        self.updated_ms = now_ms();
        // 報告落盤失敗不應掩蓋還原結果，但要讓呼叫端知道。
        self.persist(fs)?;
        Ok(report)
    }
}

impl SnapshotSink for Snapshot {
    fn prepare_node(&mut self, fs: &dyn Fs, path: &str) -> Result<String> {
        Snapshot::prepare_node(self, fs, path)
    }

    fn commit_node(&mut self, fs: &dyn Fs, path: &str, value: &str) -> Result<()> {
        Snapshot::commit_node(self, fs, path, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::fs_abstraction::MemoryFs;

    #[derive(Default)]
    struct RecordingHook {
        calls: Vec<String>,
        fail_mount: bool,
    }

    impl RestoreHook for RecordingHook {
        fn restore_affinity(&mut self, record: &AffinityRecord) -> Result<()> {
            self.calls
                .push(format!("affinity:{}:{}", record.pid, record.tid));
            Ok(())
        }

        fn restore_mount(&mut self, record: &MountRecord) -> Result<()> {
            self.calls.push(format!("mount:{}", record.target));
            if self.fail_mount {
                return Err(Error::new(ErrorCode::Io, "卸載失敗（測試）"));
            }
            Ok(())
        }

        fn restore_service(&mut self, name: &str) -> Result<()> {
            self.calls.push(format!("service:{name}"));
            Ok(())
        }
    }

    fn ok<T>(result: Result<T>) -> T {
        match result {
            Ok(value) => value,
            Err(err) => panic!("預期成功：{err}"),
        }
    }

    fn test_fs() -> MemoryFs {
        let fs = MemoryFs::new();
        fs.mkdir("/sys/devices/system/cpu/cpufreq/policy4");
        fs.put(
            "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq",
            "3000000\n",
        );
        fs.mkdir("/data/adb/hyper_core_tuner/state");
        fs
    }

    #[test]
    fn prepare_records_original_and_saves_before_write() {
        let fs = test_fs();
        let mut snapshot = Snapshot::new();
        let path = "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq";
        let old = ok(snapshot.prepare_node(&fs, path));
        assert_eq!(old, "3000000");
        let record = match snapshot.node(path) {
            Some(record) => record,
            None => panic!("缺少記錄"),
        };
        assert_eq!(record.value, "3000000");
        assert!(record.pending);
        assert!(fs.exists("/data/adb/hyper_core_tuner/state/original_snapshot.json"));
    }

    #[test]
    fn commit_clears_pending() {
        let fs = test_fs();
        let mut snapshot = Snapshot::new();
        let path = "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq";
        ok(snapshot.prepare_node(&fs, path));
        ok(snapshot.commit_node(&fs, path, "2600000"));
        let record = match snapshot.node(path) {
            Some(record) => record,
            None => panic!("缺少記錄"),
        };
        assert!(!record.pending);
        assert_eq!(record.written_value.as_deref(), Some("2600000"));
        assert!(record.written_ms.is_some());
    }

    #[test]
    fn restoring_uses_factory_value_and_keeps_record() {
        let fs = test_fs();
        let path = "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq";
        let mut snapshot = Snapshot::new();
        ok(snapshot.prepare_node(&fs, path));
        ok(fs.write(path, b"2600000\n"));
        ok(snapshot.commit_node(&fs, path, "2600000"));

        let mut hook = RecordingHook::default();
        let report = ok(snapshot.restore_all(&fs, &mut hook));
        assert!(report.ok);
        assert_eq!(fs.content(path).unwrap_or_default(), "3000000\n");
        assert!(snapshot.node(path).is_some_and(|r| r.restored));

        // 再次準備：必須沿用原廠值，不能把 2600000 當成新原值。
        ok(snapshot.prepare_node(&fs, path));
        assert_eq!(
            snapshot.node(path).map(|r| r.value.as_str()),
            Some("3000000")
        );
        assert_eq!(snapshot.node(path).map(|r| r.restored), Some(false));
    }

    #[test]
    fn restore_order_and_failure_reporting() {
        let fs = test_fs();
        let path = "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq";
        let mut snapshot = Snapshot::new();
        ok(snapshot.prepare_node(&fs, path));
        ok(snapshot.prepare_service(&fs, "mi_thermald", "running"));
        ok(snapshot.prepare_mount(&fs, "/vendor/etc/thermal.conf", "/data/x", true));
        ok(snapshot.prepare_affinity(
            &fs,
            AffinityRecord {
                pid: 123,
                tid: 456,
                comm: "RenderThread".to_string(),
                orig_mask: "3f".to_string(),
                applied_mask: "70".to_string(),
                applied_ms: 1,
                restored: false,
            },
        ));
        ok(fs.write(path, b"2600000\n"));

        let mut hook = RecordingHook {
            fail_mount: true,
            ..RecordingHook::default()
        };
        let report = ok(snapshot.restore_all(&fs, &mut hook));
        assert!(!report.ok);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].kind, RestoreKind::Mount);
        assert_eq!(
            hook.calls,
            vec![
                "affinity:123:456".to_string(),
                "mount:/vendor/etc/thermal.conf".to_string(),
                "service:mi_thermald".to_string()
            ]
        );
        assert!(snapshot
            .mounts
            .iter()
            .all(|record| !record.umounted && record.target == "/vendor/etc/thermal.conf"));
    }

    #[test]
    fn failed_node_restore_is_reported_but_others_continue() {
        let fs = test_fs();
        let path = "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq";
        let mut snapshot = Snapshot::new();
        ok(snapshot.prepare_node(&fs, path));
        ok(fs.write(path, b"2600000\n"));
        fs.fail_write(path);

        let mut hook = RecordingHook::default();
        let report = ok(snapshot.restore_all(&fs, &mut hook));
        assert!(!report.ok);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, "E_NODE_UNWRITABLE");
        assert!(snapshot.node(path).is_some_and(|r| !r.restored));
        // pending 記錄仍保留，下次還能再試。
        assert_eq!(snapshot.unrestored_nodes(), 1);
    }

    #[test]
    fn roundtrip_and_load_or_create() {
        let fs = test_fs();
        let path = "/data/adb/hyper_core_tuner/state/original_snapshot.json";
        let mut snapshot = Snapshot::new();
        ok(snapshot.prepare_service(&fs, "mi_thermald", "running"));
        ok(snapshot.save(&fs, path));

        let loaded = ok(Snapshot::load_or_create(&fs, path));
        assert_eq!(loaded.services.len(), 1);
        assert_eq!(loaded.services[0].name, "mi_thermald");

        let missing_path = "/data/adb/hyper_core_tuner/state/other.json";
        let created = ok(Snapshot::load_or_create(&fs, missing_path));
        assert!(created.created_ms > 0);
        assert!(fs.exists(missing_path));
    }

    #[test]
    fn corrupt_snapshot_is_not_overwritten() {
        let fs = test_fs();
        let path = "/data/adb/hyper_core_tuner/state/original_snapshot.json";
        fs.put(path, "{ this is not json");
        match Snapshot::load_or_create(&fs, path) {
            Err(err) => assert_eq!(err.code, ErrorCode::ConfigSchema),
            Ok(_) => panic!("壞掉的快照不應被當成空快照"),
        }
        assert_eq!(fs.content(path).unwrap_or_default(), "{ this is not json");
    }
}
