//! JSON 讀寫：原子替換、備份輪替與欄位取值輔助。
//!
//! 為何需要這一層：`profile.json`、`original_snapshot.json`、`runtime.json`
//! 都是「斷電也不能壞」的檔案（CONTRACT.md §5）。直接 `fs::write` 會在寫到一半
//! 斷電時留下半個 JSON，導致下次開機無法解析——等同無法還原原廠值。
//!
//! 因此本模組固定使用：
//! `寫入同目錄臨時檔 → fsync(檔案) → rename → fsync(目錄)`。
//! `rename` 在同一檔案系統上是原子操作，這是唯一能保證「舊檔或新檔，不會是半個」的做法。
//!
//! 注意：rename 的原子性只在同一檔案系統成立，所以臨時檔一定放在目標目錄內，
//! 不可以放 `/tmp`。

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::util::fs_abstraction::{normalize_abs, Fs};
use crate::util::time::now_ms;
use crate::util::{Error, ErrorCode, Result};

/// 讀取 JSON 的上限（4 MiB）。正常的設定/快照都遠小於此，超過代表檔案異常。
pub const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;

/// 設定檔與狀態檔的預設權限（只有 root 可讀寫）。
pub const PRIVATE_MODE: u32 = 0o600;

/// 預設保留的備份份數（CONTRACT.md §3.2：`profile.json.bak.<ts_ms>` 最多 5 份）。
pub const DEFAULT_BACKUPS: usize = 5;

/// 由路徑取得父目錄（絕對路徑，根目錄回 `/`）。
pub fn parent_dir(path: &str) -> Result<String> {
    let normalized = normalize_abs(path)?;
    match normalized.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => Ok(parent.to_string()),
        _ => Ok("/".to_string()),
    }
}

/// 由路徑取得檔名（不含目錄）。
fn file_name(path: &str) -> Result<String> {
    let normalized = normalize_abs(path)?;
    match normalized.rsplit_once('/') {
        Some((_, name)) if !name.is_empty() => Ok(name.to_string()),
        _ => Err(Error::new(
            ErrorCode::BadArg,
            format!("路徑缺少檔名：{path}"),
        )),
    }
}

/// 讀取並解析 JSON 檔案。檔案不存在回 [`ErrorCode::NodeNotFound`]，
/// 內容不是合法 JSON 回 [`ErrorCode::ConfigSchema`]（附行列資訊）。
pub fn read_json<T: DeserializeOwned>(fs: &dyn Fs, path: &str) -> Result<T> {
    let bytes = fs.read_bytes(path, MAX_JSON_BYTES)?;
    serde_json::from_slice::<T>(&bytes).map_err(|err| {
        Error::new(
            ErrorCode::ConfigSchema,
            format!("JSON 解析失敗（{path}）：{err}"),
        )
        .with_detail(serde_json::json!({
            "path": path,
            "line": err.line(),
            "column": err.column(),
        }))
    })
}

/// 讀取 JSON 為 [`serde_json::Value`]（用於需要保留未知欄位的遷移流程）。
pub fn read_json_value(fs: &dyn Fs, path: &str) -> Result<Value> {
    read_json::<Value>(fs, path)
}

/// 以原子方式寫入 JSON（權限 0600，結尾補換行）。
pub fn write_json_atomic<T: Serialize>(fs: &dyn Fs, path: &str, value: &T) -> Result<()> {
    write_json_atomic_mode(fs, path, value, PRIVATE_MODE)
}

/// 以原子方式寫入 JSON，並指定權限。
pub fn write_json_atomic_mode<T: Serialize>(
    fs: &dyn Fs,
    path: &str,
    value: &T,
    mode: u32,
) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|err| Error::new(ErrorCode::Internal, format!("JSON 序列化失敗：{err}")))?;
    bytes.push(b'\n');
    write_bytes_atomic(fs, path, &bytes, mode)
}

/// 以原子方式寫入任意位元組（臨時檔 → fsync → rename → 目錄 fsync）。
///
/// 失敗時會盡力刪除臨時檔；刪除失敗不覆蓋原始錯誤。
pub fn write_bytes_atomic(fs: &dyn Fs, path: &str, bytes: &[u8], mode: u32) -> Result<()> {
    let target = normalize_abs(path)?;
    let parent = parent_dir(&target)?;
    let name = file_name(&target)?;
    let tmp = format!("{parent}/.{name}.tmp.{}", std::process::id());

    let result = (|| -> Result<()> {
        fs.write(&tmp, bytes)?;
        fs.set_mode(&tmp, mode)?;
        fs.fsync_path(&tmp)?;
        fs.rename(&tmp, &target)?;
        fs.fsync_path(&parent)?;
        Ok(())
    })();

    if result.is_err() {
        // 清理失敗不重要：殘留的 `.xxx.tmp.<pid>` 不會被任何載入流程讀到。
        let _ = fs.remove_file(&tmp);
    }
    result
}

/// 若檔案存在則刪除，回傳是否真的刪除。
pub fn remove_if_exists(fs: &dyn Fs, path: &str) -> Result<bool> {
    if fs.exists(path) {
        fs.remove_file(path)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// 備份檔案並輪替舊備份。
///
/// 回傳 `Some(備份路徑)`；檔案不存在時回 `None`（備份不存在不是錯誤）。
/// 備份命名為 `<path>.bak.<ts_ms>`，保留最新 `keep` 份（預設 5）。
pub fn backup(fs: &dyn Fs, path: &str) -> Result<Option<String>> {
    backup_keep(fs, path, DEFAULT_BACKUPS)
}

/// 同 [`backup`]，可指定保留份數。
pub fn backup_keep(fs: &dyn Fs, path: &str, keep: usize) -> Result<Option<String>> {
    if !fs.exists(path) {
        return Ok(None);
    }
    let bytes = fs.read_bytes(path, MAX_JSON_BYTES)?;
    let mut ts = now_ms();
    let mut backup_path = format!("{path}.bak.{ts}");
    // 同一毫秒內連續備份時，時間戳可能重複；遞增到空位為止（次數極少）。
    while fs.exists(&backup_path) {
        ts = ts.saturating_add(1);
        backup_path = format!("{path}.bak.{ts}");
    }
    write_bytes_atomic(fs, &backup_path, &bytes, PRIVATE_MODE)?;
    let _ = prune_backups(fs, path, keep)?;
    Ok(Some(backup_path))
}

/// 刪除多餘的備份，只保留最新 `keep` 份；回傳刪除數量。
pub fn prune_backups(fs: &dyn Fs, path: &str, keep: usize) -> Result<usize> {
    let parent = parent_dir(path)?;
    let name = file_name(path)?;
    let prefix = format!("{name}.bak.");
    let entries = match fs.read_dir(&parent) {
        Ok(entries) => entries,
        Err(err) if err.code == ErrorCode::NodeNotFound => return Ok(0),
        Err(err) => return Err(err),
    };

    let mut found: Vec<(u64, String)> = Vec::new();
    for entry in entries {
        if entry.is_dir || entry.is_symlink {
            continue;
        }
        if let Some(suffix) = entry.name.strip_prefix(&prefix) {
            if let Ok(ts) = suffix.parse::<u64>() {
                found.push((ts, entry.path));
            }
        }
    }
    found.sort_by_key(|(ts, _)| std::cmp::Reverse(*ts));
    let mut removed = 0usize;
    for (_, stale) in found.into_iter().skip(keep) {
        if fs.remove_file(&stale).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

// ── 欄位取值輔助（Profile/ZoneMap 的校驗會用到）─────────────────────────

/// 取得整數欄位。
pub fn get_i64(value: &Value, key: &str) -> Option<i64> {
    value.get(key)?.as_i64()
}

/// 取得 `u32` 欄位並檢查範圍。
pub fn get_u32_range(value: &Value, key: &str, min: u32, max: u32) -> Option<u32> {
    let raw = value.get(key)?.as_u64()?;
    if raw < u64::from(min) || raw > u64::from(max) {
        return None;
    }
    u32::try_from(raw).ok()
}

/// 取得浮點欄位並檢查範圍（含 NaN 檢查）。
pub fn get_f64_range(value: &Value, key: &str, min: f64, max: f64) -> Option<f64> {
    let raw = value.get(key)?.as_f64()?;
    if !raw.is_finite() || raw < min || raw > max {
        return None;
    }
    Some(raw)
}

/// 取得布林欄位（只接受真正的 JSON bool，不接受 `"true"` 字串）。
pub fn get_bool(value: &Value, key: &str) -> Option<bool> {
    value.get(key)?.as_bool()
}

/// 取得字串欄位。
pub fn get_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::fs_abstraction::MemoryFs;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, Serialize, PartialEq)]
    struct Sample {
        schema_version: u32,
        name: String,
        values: Vec<u32>,
    }

    fn sample() -> Sample {
        Sample {
            schema_version: 2,
            name: "測試".to_string(),
            values: vec![1, 2, 3],
        }
    }

    #[test]
    fn write_then_read_roundtrip() {
        let fs = MemoryFs::new();
        fs.mkdir("/data/adb/hyper_core_tuner/config");
        let path = "/data/adb/hyper_core_tuner/config/profile.json";
        let value = sample();
        assert!(write_json_atomic(&fs, path, &value).is_ok());
        let loaded: Sample = match read_json(&fs, path) {
            Ok(v) => v,
            Err(err) => panic!("讀取失敗：{err}"),
        };
        assert_eq!(loaded, value);
        let meta = match fs.metadata(path) {
            Ok(m) => m,
            Err(err) => panic!("metadata 失敗：{err}"),
        };
        assert_eq!(meta.mode, PRIVATE_MODE);
        // 不應留下臨時檔。
        let entries = fs
            .read_dir("/data/adb/hyper_core_tuner/config")
            .unwrap_or_default();
        assert!(!entries.iter().any(|e| e.name.contains(".tmp.")));
    }

    #[test]
    fn missing_file_and_broken_json_have_distinct_codes() {
        let fs = MemoryFs::new();
        let missing = read_json::<Value>(&fs, "/data/missing.json");
        match missing {
            Err(err) => assert_eq!(err.code, ErrorCode::NodeNotFound),
            Ok(_) => panic!("不應成功"),
        }
        fs.put("/data/broken.json", "{ not json");
        let broken = read_json::<Value>(&fs, "/data/broken.json");
        match broken {
            Err(err) => assert_eq!(err.code, ErrorCode::ConfigSchema),
            Ok(_) => panic!("不應成功"),
        }
    }

    #[test]
    fn backup_keeps_newest_and_prunes() {
        let fs = MemoryFs::new();
        fs.mkdir("/data/adb/hyper_core_tuner/config");
        let path = "/data/adb/hyper_core_tuner/config/profile.json";
        assert!(matches!(backup(&fs, path), Ok(None)));
        for _ in 0..7 {
            fs.put(path, format!("{{\"n\":{}}}", now_ms()));
            assert!(backup_keep(&fs, path, 3).is_ok());
        }
        let entries = match fs.read_dir("/data/adb/hyper_core_tuner/config") {
            Ok(v) => v,
            Err(err) => panic!("read_dir 失敗：{err}"),
        };
        let backups = entries
            .iter()
            .filter(|e| e.name.starts_with("profile.json.bak."))
            .count();
        assert!(backups <= 3, "備份數量應 <= 3，實際 {backups}");
    }

    #[test]
    fn helpers_enforce_ranges() {
        let value = serde_json::json!({
            "ok": 92.0,
            "too_hot": 120.0,
            "flag": true,
            "name": "cpu",
            "policy": 7,
            "bad": "x"
        });
        assert_eq!(get_f64_range(&value, "ok", 85.0, 95.0), Some(92.0));
        assert_eq!(get_f64_range(&value, "too_hot", 85.0, 95.0), None);
        assert_eq!(get_u32_range(&value, "policy", 0, 32), Some(7));
        assert_eq!(get_u32_range(&value, "policy", 0, 4), None);
        assert_eq!(get_bool(&value, "flag"), Some(true));
        assert_eq!(get_str(&value, "name"), Some("cpu"));
        assert_eq!(get_i64(&value, "bad"), None);
    }
}
