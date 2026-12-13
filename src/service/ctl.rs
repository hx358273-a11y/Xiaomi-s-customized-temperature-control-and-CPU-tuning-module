//! 系統服務控制：`init.svc.*` 查詢與 `ctl.stop` / `ctl.start`（旁路第 3 級）。
//!
//! 安全邊界（CONTRACT.md §4.2 旁路第 3 級、§16 R2/R28）：
//! - 只允許名稱含 `therm` 的服務（溫控相關），其他一律 `E_SERVICE_PROTECTED`；
//! - 停止前必須確認服務存在（`init.svc.<name>` 非空），避免對不存在的名稱亂送 ctl；
//! - `stop` 具幂等性：已經是 `stopped` 就直接回報，不重送；
//! - 重啟偵測由呼叫端輪詢（本模組不自己開迴圈），並限制重試次數。
//!
//! 為什麼把屬性讀寫抽成 [`PropRunner`]：`getprop` 是子進程，不能在輪詢迴圈裡呼叫
//! （契約 §14）；daemon 用 [`PropCache`] 快取，測試用假物件即可完整驗證行為。

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::util::fs_abstraction::Fs;
use crate::util::{Error, ErrorCode, Result};

/// `init.svc.` 前綴。
pub const INIT_SVC_PREFIX: &str = "init.svc.";

/// 常見溫控服務名稱（rc 掃描失敗時的後備清單，僅在實際存在時才會出現）。
pub const COMMON_THERMAL_SERVICES: [&str; 6] = [
    "mi_thermald",
    "thermal-engine",
    "thermal",
    "mtk_thermal",
    "vendor.thermal-hal-2-0",
    "thermal-hal-2-0",
];

/// 屬性讀寫介面（正式環境用 [`SystemProps`]，測試用假物件）。
pub trait PropRunner {
    /// 讀取屬性；不存在時回空字串（`getprop` 的原始行為）。
    fn getprop(&mut self, key: &str) -> Result<String>;
    /// 設定屬性（`ctl.stop` / `ctl.start` 也是透過這個介面）。
    fn setprop(&mut self, key: &str, value: &str) -> Result<()>;
}

/// 透過系統的 `getprop` / `setprop` 實作。
///
/// 一律以 argv 陣列呼叫，不經過 shell；key/value 先行校驗，避免注入與換行。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemProps;

impl PropRunner for SystemProps {
    fn getprop(&mut self, key: &str) -> Result<String> {
        validate_prop_key(key)?;
        let output = Command::new("getprop")
            .arg(key)
            .output()
            .map_err(|err| Error::io(ErrorCode::Io, &err, "getprop"))?;
        if !output.status.success() {
            return Err(Error::new(
                ErrorCode::Io,
                format!("getprop 失敗（{key}）：{:?}", output.status.code()),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn setprop(&mut self, key: &str, value: &str) -> Result<()> {
        validate_prop_key(key)?;
        validate_prop_value(value)?;
        let output = Command::new("setprop")
            .arg(key)
            .arg(value)
            .output()
            .map_err(|err| Error::io(ErrorCode::Io, &err, "setprop"))?;
        if !output.status.success() {
            return Err(Error::new(
                ErrorCode::Io,
                format!(
                    "setprop 失敗（{key}={value}）：{:?} {}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            ));
        }
        Ok(())
    }
}

/// 屬性名稱校驗：`[A-Za-z0-9._-]{1,128}`。
pub fn validate_prop_key(key: &str) -> Result<()> {
    if key.is_empty() || key.len() > 128 {
        return Err(Error::new(
            ErrorCode::BadArg,
            format!("屬性名稱長度不合法：{key:?}"),
        ));
    }
    if !key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(Error::new(
            ErrorCode::BadArg,
            format!("屬性名稱含非法字元：{key:?}"),
        ));
    }
    Ok(())
}

/// 屬性值校驗：≤ 256、無換行/NUL。
pub fn validate_prop_value(value: &str) -> Result<()> {
    if value.len() > 256 {
        return Err(Error::new(ErrorCode::BadArg, "屬性值超過 256 位元組"));
    }
    if value.contains('\n') || value.contains('\r') || value.contains('\0') {
        return Err(Error::new(ErrorCode::BadArg, "屬性值不得包含換行或 NUL"));
    }
    Ok(())
}

/// 屬性快取（開機讀一次；旁路期間需即時狀態時呼叫 `invalidate`）。
#[derive(Debug, Default)]
pub struct PropCache {
    values: BTreeMap<String, String>,
}

impl PropCache {
    /// 建立空快取。
    pub fn new() -> Self {
        Self::default()
    }

    /// 讀取（快取命中就不呼叫 runner）。
    pub fn get(&mut self, runner: &mut dyn PropRunner, key: &str) -> Result<String> {
        if let Some(value) = self.values.get(key) {
            return Ok(value.clone());
        }
        let value = runner.getprop(key)?;
        self.values.insert(key.to_string(), value.clone());
        Ok(value)
    }

    /// 讓某個 key 失效（旁路期間重讀服務狀態）。
    pub fn invalidate(&mut self, key: &str) {
        self.values.remove(key);
    }

    /// 清空全部。
    pub fn clear(&mut self) {
        self.values.clear();
    }

    /// 已快取的項目數。
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// 是否為空。
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// 服務狀態。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceInfo {
    /// 服務名稱。
    pub name: String,
    /// `running` / `stopped` / 空字串（不存在）。
    pub state: String,
}

impl ServiceInfo {
    /// 是否正在運行。
    pub fn running(&self) -> bool {
        self.state == "running"
    }
}

/// 服務名稱校驗：只允許英數、`.`、`_`、`-`。
pub fn is_valid_service_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// 是否為溫控相關服務（名稱含 `therm`，不分大小寫）。
///
/// 這是停止服務的最後一道防線：即使呼叫端傳錯名稱，也不會動到
/// `surfaceflinger`、`netd` 這類關鍵服務。
pub fn is_thermal_service(name: &str) -> bool {
    is_valid_service_name(name) && name.to_ascii_lowercase().contains("therm")
}

fn state_key(name: &str) -> String {
    format!("{INIT_SVC_PREFIX}{name}")
}

/// 查詢服務狀態。
pub fn service_state(runner: &mut dyn PropRunner, name: &str) -> Result<ServiceInfo> {
    if !is_valid_service_name(name) {
        return Err(Error::new(
            ErrorCode::BadArg,
            format!("服務名稱不合法：{name:?}"),
        ));
    }
    let state = runner.getprop(&state_key(name))?;
    Ok(ServiceInfo {
        name: name.to_string(),
        state,
    })
}

/// 停止溫控服務（幂等；非溫控服務一律拒絕）。
pub fn stop(runner: &mut dyn PropRunner, name: &str) -> Result<ServiceInfo> {
    if !is_thermal_service(name) {
        return Err(Error::new(
            ErrorCode::ServiceProtected,
            format!("拒絕停止非溫控服務：{name}"),
        ));
    }
    let current = service_state(runner, name)?;
    if current.state.is_empty() {
        return Err(Error::new(
            ErrorCode::NodeNotFound,
            format!("服務不存在：{name}"),
        ));
    }
    if current.state == "stopped" {
        return Ok(current);
    }
    runner.setprop("ctl.stop", name)?;
    service_state(runner, name)
}

/// 啟動溫控服務（幂等）。
pub fn start(runner: &mut dyn PropRunner, name: &str) -> Result<ServiceInfo> {
    if !is_thermal_service(name) {
        return Err(Error::new(
            ErrorCode::ServiceProtected,
            format!("拒絕啟動非溫控服務：{name}"),
        ));
    }
    let current = service_state(runner, name)?;
    if current.state.is_empty() {
        return Err(Error::new(
            ErrorCode::NodeNotFound,
            format!("服務不存在：{name}"),
        ));
    }
    if current.state == "running" {
        return Ok(current);
    }
    runner.setprop("ctl.start", name)?;
    service_state(runner, name)
}

/// 系統是否又把它拉起來了（旁路期間的偵測）。
pub fn detect_restart(runner: &mut dyn PropRunner, name: &str) -> Result<bool> {
    Ok(service_state(runner, name)?.running())
}

/// 掃描溫控服務：先掃 `/vendor/etc/init` 一帶的 `.rc`，再補上常見名稱。
///
/// 任何目錄不存在或不可讀都不算錯誤（不同機型的 init 目錄差異很大）。
pub fn scan_thermal_services(fs: &dyn Fs, runner: &mut dyn PropRunner) -> Result<Vec<ServiceInfo>> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    for dir in ["/vendor/etc/init", "/system/etc/init", "/odm/etc/init"] {
        collect_rc_services(fs, dir, 0, &mut names);
    }
    for common in COMMON_THERMAL_SERVICES {
        names.insert(common.to_string());
    }

    let mut out = Vec::new();
    for name in names {
        if !is_thermal_service(&name) {
            continue;
        }
        let state = runner.getprop(&state_key(&name)).unwrap_or_default();
        if state.is_empty() {
            // 常見名稱但本機不存在：不列進清單，避免 UI 顯示不存在的服務。
            continue;
        }
        out.push(ServiceInfo { name, state });
    }
    Ok(out)
}

fn collect_rc_services(fs: &dyn Fs, dir: &str, depth: u32, out: &mut BTreeSet<String>) {
    if depth > 2 {
        return;
    }
    let entries = match fs.read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries {
        if entry.is_symlink {
            continue;
        }
        if entry.is_dir {
            collect_rc_services(fs, &entry.path, depth + 1, out);
            continue;
        }
        if !entry.name.ends_with(".rc") {
            continue;
        }
        let Ok(bytes) = fs.read_bytes(&entry.path, 512 * 1024) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("service ") {
                if let Some(name) = rest.split_whitespace().next() {
                    if is_thermal_service(name) {
                        out.insert(name.to_string());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::fs_abstraction::MemoryFs;

    #[derive(Default)]
    struct FakeRunner {
        values: BTreeMap<String, String>,
        calls: Vec<(String, String)>,
    }

    impl FakeRunner {
        fn with(states: &[(&str, &str)]) -> Self {
            let mut values = BTreeMap::new();
            for (name, state) in states {
                values.insert(format!("{INIT_SVC_PREFIX}{name}"), state.to_string());
            }
            Self {
                values,
                calls: Vec::new(),
            }
        }
    }

    impl PropRunner for FakeRunner {
        fn getprop(&mut self, key: &str) -> Result<String> {
            Ok(self.values.get(key).cloned().unwrap_or_default())
        }

        fn setprop(&mut self, key: &str, value: &str) -> Result<()> {
            self.calls.push((key.to_string(), value.to_string()));
            if key == "ctl.stop" {
                self.values
                    .insert(format!("{INIT_SVC_PREFIX}{value}"), "stopped".to_string());
            } else if key == "ctl.start" {
                self.values
                    .insert(format!("{INIT_SVC_PREFIX}{value}"), "running".to_string());
            }
            Ok(())
        }
    }

    #[test]
    fn rejects_non_thermal_services() {
        let mut runner = FakeRunner::with(&[("surfaceflinger", "running")]);
        let err = match stop(&mut runner, "surfaceflinger") {
            Ok(_) => panic!("不應停止非溫控服務"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::ServiceProtected);
        assert!(runner.calls.is_empty());
    }

    #[test]
    fn stop_and_start_are_idempotent() {
        let mut runner = FakeRunner::with(&[("mi_thermald", "running")]);
        let stopped = match stop(&mut runner, "mi_thermald") {
            Ok(info) => info,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(stopped.state, "stopped");
        assert_eq!(
            runner.calls,
            vec![("ctl.stop".to_string(), "mi_thermald".to_string())]
        );

        // 再停止一次：不應重送 ctl.stop。
        let again = match stop(&mut runner, "mi_thermald") {
            Ok(info) => info,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(again.state, "stopped");
        assert_eq!(runner.calls.len(), 1);

        let started = match start(&mut runner, "mi_thermald") {
            Ok(info) => info,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(started.state, "running");
    }

    #[test]
    fn missing_service_is_not_a_ctl_call() {
        let mut runner = FakeRunner::default();
        let err = match stop(&mut runner, "mi_thermald") {
            Ok(_) => panic!("不存在就該失敗"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::NodeNotFound);
        assert!(runner.calls.is_empty());
    }

    #[test]
    fn scan_uses_rc_files_and_common_names() {
        let fs = MemoryFs::new();
        fs.mkdir("/vendor/etc/init/hw");
        fs.put(
            "/vendor/etc/init/hw/init.mi.rc",
            "service mi_thermald /vendor/bin/mi_thermald\n    class main\n\
             service thermal-engine /vendor/bin/thermal-engine\n\
             service surfaceflinger /system/bin/surfaceflinger\n",
        );
        let mut runner =
            FakeRunner::with(&[("mi_thermald", "running"), ("thermal-engine", "stopped")]);
        let services = match scan_thermal_services(&fs, &mut runner) {
            Ok(services) => services,
            Err(err) => panic!("{err}"),
        };
        let names: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["mi_thermald", "thermal-engine"]);
        assert!(!names.contains(&"surfaceflinger"));
        assert!(services[0].running());
    }

    #[test]
    fn prop_cache_avoids_repeated_reads() {
        struct CountingRunner {
            reads: u32,
            value: String,
        }
        impl PropRunner for CountingRunner {
            fn getprop(&mut self, _key: &str) -> Result<String> {
                self.reads += 1;
                Ok(self.value.clone())
            }
            fn setprop(&mut self, _key: &str, _value: &str) -> Result<()> {
                Ok(())
            }
        }
        let mut runner = CountingRunner {
            reads: 0,
            value: "running".to_string(),
        };
        let mut cache = PropCache::new();
        let key = "init.svc.mi_thermald";
        assert_eq!(cache.get(&mut runner, key).unwrap_or_default(), "running");
        assert_eq!(cache.get(&mut runner, key).unwrap_or_default(), "running");
        assert_eq!(runner.reads, 1);
        cache.invalidate(key);
        assert_eq!(cache.get(&mut runner, key).unwrap_or_default(), "running");
        assert_eq!(runner.reads, 2);
    }

    #[test]
    fn prop_validation_blocks_injection() {
        assert!(validate_prop_key("init.svc.mi_thermald").is_ok());
        assert!(validate_prop_key("init.svc;rm -rf /").is_err());
        assert!(validate_prop_value("stopped").is_ok());
        assert!(validate_prop_value("a\nb").is_err());
        assert!(is_thermal_service("vendor.thermal-hal-2-0"));
        assert!(!is_thermal_service("netd"));
        assert!(!is_thermal_service("therm; rm"));
    }
}
