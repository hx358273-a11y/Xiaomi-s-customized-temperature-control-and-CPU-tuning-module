//! sysfs 寫入的唯一入口與節點讀取輔助。
//!
//! 本專案對「寫入」有硬性規定（CONTRACT.md §8.1、§10.1）：
//! 1. 寫入前一定要有快照（由 [`SnapshotSink`] 負責，實作在 `snapshot.rs`）；
//! 2. 寫入後一定讀回驗證；
//! 3. 權限調整（L2）、權限還原（0444）只在這裡做；
//! 4. 其他模組不得直接呼叫 `std::fs::write` 寫 sysfs。
//!
//! 為什麼用 [`SnapshotSink`] 而不是直接收 `&mut Snapshot`：`Snapshot` 在 B2 才交付，
//! 而寫入邏輯（順序、驗證、錯誤碼）是安全的關鍵，必須先能獨立測試。用 trait
//! 也讓「還原」與「測試」能各自提供不同的 sink 實作（契約決策 D27）。

use std::fs::File;
use std::os::fd::AsRawFd;
use std::time::Duration;

use crate::util::fs_abstraction::{file_from_fd, normalize_abs, Fs};
use crate::util::{Error, ErrorCode, Result};

/// sysfs 寫入值的長度上限（正常值只有數十位元組）。
pub const VALUE_MAX_BYTES: usize = 64;

/// 唯讀節點（`/sys/`）允許寫入；`/proc/gpufreq*` 僅在明確允許時可寫（MTK GPU）。
const SYS_PREFIX: &str = "/sys/";
const PROC_WRITE_PREFIXES: [&str; 2] = ["/proc/gpufreq/", "/proc/gpufreqv2/"];

/// 讀回驗證失敗時的重試間隔（核心有時在下一次讀取才反映新值）。
const VERIFY_RETRY_DELAY: Duration = Duration::from_millis(20);

/// 快照介面：寫入前記錄原值、成功後標記已提交。
///
/// 實作必須在 `prepare_node` 回傳前把快照 **fsync 落盤**，否則斷電後
/// 會出現「節點已改、快照卻沒記錄」的災難（CONTRACT.md §5.3、D10）。
pub trait SnapshotSink {
    /// 記錄原值並回傳（已去除空白）。失敗時整個寫入必須中止。
    fn prepare_node(&mut self, fs: &dyn Fs, path: &str) -> Result<String>;
    /// 寫入成功且驗證通過後呼叫，將該筆快照標記為非 pending。
    fn commit_node(&mut self, fs: &dyn Fs, path: &str, value: &str) -> Result<()>;
}

/// 寫入選項。
#[derive(Debug, Clone, Copy)]
pub struct WriteOptions {
    /// 寫入後是否讀回驗證（預設 `true`；只有批次還原整批節點時可關閉）。
    pub verify: bool,
    /// L2：寫入前把權限設為 0644（預設不啟用）。
    pub chmod_before: Option<u32>,
    /// L2：寫入成功後把權限設為 0444，提高非 root 進程改寫的難度（預設不啟用）。
    pub restore_mode: Option<u32>,
    /// 是否允許寫入 `/proc/gpufreq*`（MTK GPU 專用，預設 `false`）。
    pub allow_proc_write: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            verify: true,
            chmod_before: None,
            restore_mode: None,
            allow_proc_write: false,
        }
    }
}

/// 單次寫入的結果（契約 §4.2 的 `WriteOutcome`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOutcome {
    /// 實際寫入的節點（已正規化）。
    pub path: String,
    /// 寫入前的值（去除空白）。
    pub old: String,
    /// 寫入的值（不含結尾換行）。
    pub new: String,
    /// 是否成功（本函式只在成功時回傳，因此正常為 `true`）。
    pub ok: bool,
    /// 若失敗，作業系統的 errno（成功為 `None`）。
    pub errno: Option<i32>,
}

fn check_target(path: &str, allow_proc: bool) -> Result<String> {
    let normalized = normalize_abs(path)?;
    let allowed = normalized.starts_with(SYS_PREFIX)
        || (allow_proc
            && PROC_WRITE_PREFIXES
                .iter()
                .any(|prefix| normalized.starts_with(prefix)));
    if !allowed {
        return Err(Error::new(
            ErrorCode::BadArg,
            format!("拒絕寫入非 sysfs 路徑：{normalized}"),
        )
        .with_detail(serde_json::json!({"path": normalized})));
    }
    Ok(normalized)
}

fn check_value(value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(Error::new(ErrorCode::BadArg, "寫入值不得為空"));
    }
    if value.len() > VALUE_MAX_BYTES {
        return Err(Error::new(
            ErrorCode::ValueOutOfRange,
            format!("寫入值超過 {VALUE_MAX_BYTES} 位元組"),
        ));
    }
    if value.contains('\n') || value.contains('\r') || value.contains('\0') {
        return Err(Error::new(
            ErrorCode::BadArg,
            "寫入值不得包含換行或 NUL（避免一次寫入多行）",
        ));
    }
    Ok(())
}

fn read_trimmed_opt(fs: &dyn Fs, path: &str) -> Result<Option<String>> {
    match fs.read_to_string(path) {
        Ok(text) => Ok(Some(text.trim().to_string())),
        Err(err) if err.code == ErrorCode::NodeNotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// 實際寫入（不含快照）：chmod 前處理 → 寫入 → 讀回 → chmod 後處理。
fn write_value(fs: &dyn Fs, target: &str, value: &str, opts: WriteOptions) -> Result<()> {
    if let Some(mode) = opts.chmod_before {
        // L2 只是「對非 root 進程」的輔助手段；chmod 失敗不應阻止真正的寫入。
        let _ = fs.set_mode(target, mode);
    }

    let payload = format!("{value}\n");
    fs.write(target, payload.as_bytes())?;

    if opts.verify {
        let mut matched = read_trimmed_opt(fs, target)?.is_some_and(|current| current == value);
        if !matched {
            // 核心有時在下一次讀取才反映新值；只重試一次，避免拖慢主迴圈。
            std::thread::sleep(VERIFY_RETRY_DELAY);
            matched = read_trimmed_opt(fs, target)?.is_some_and(|current| current == value);
        }
        if !matched {
            return Err(Error::new(
                ErrorCode::NodeUnwritable,
                format!("寫入後讀回值不一致：{target}"),
            )
            .with_detail(serde_json::json!({"path": target, "expected": value})));
        }
    }

    if let Some(mode) = opts.restore_mode {
        let _ = fs.set_mode(target, mode);
    }
    Ok(())
}

/// 寫入單一節點：快照 → 寫入 → 驗證 → 提交。
///
/// 這是所有控制路徑（叢集鎖頻、GPU、核心上下線、旁路、熔斷）的唯一寫入函式。
pub fn write_node(
    fs: &dyn Fs,
    sink: &mut dyn SnapshotSink,
    path: &str,
    value: &str,
    opts: WriteOptions,
) -> Result<WriteOutcome> {
    let target = check_target(path, opts.allow_proc_write)?;
    check_value(value)?;

    // 快照必須先落盤，才允許碰節點（安全鐵律 1）。
    let old = sink.prepare_node(fs, &target)?;
    write_value(fs, &target, value, opts)?;
    sink.commit_node(fs, &target, value)?;

    Ok(WriteOutcome {
        path: target,
        old,
        new: value.to_string(),
        ok: true,
        errno: None,
    })
}

/// 還原節點（不再建立快照；原值已存在快照中）。
///
/// 僅供 `snapshot.restore_all` 與 `reset-all --force` 使用；其他路徑一律用
/// [`write_node`]，以確保「先快照再寫入」不被繞過。
pub fn restore_node(fs: &dyn Fs, path: &str, value: &str) -> Result<()> {
    let target = check_target(path, true)?;
    check_value(value)?;
    write_value(
        fs,
        &target,
        value,
        WriteOptions {
            verify: true,
            chmod_before: None,
            restore_mode: None,
            allow_proc_write: true,
        },
    )
}

/// 讀取整數節點（去除空白後解析）。
pub fn read_i64(fs: &dyn Fs, path: &str) -> Result<i64> {
    let text = fs.read_to_string(path)?;
    text.trim()
        .parse::<i64>()
        .map_err(|_| Error::new(ErrorCode::Io, format!("節點不是整數：{path} = {text:?}")))
}

/// 讀取整數節點；節點不存在時回 `None`（降級路徑用）。
pub fn read_opt_i64(fs: &dyn Fs, path: &str) -> Result<Option<i64>> {
    match read_trimmed_opt(fs, path) {
        Ok(Some(text)) => text
            .parse::<i64>()
            .map(Some)
            .map_err(|_| Error::new(ErrorCode::Io, format!("節點不是整數：{path} = {text:?}"))),
        Ok(None) => Ok(None),
        Err(err) => Err(err),
    }
}

/// 讀取 0/1（或 Y/N、y/n）旗標。
pub fn read_bool01(fs: &dyn Fs, path: &str) -> Result<bool> {
    let text = fs.read_to_string(path)?;
    match text.trim() {
        "1" | "Y" | "y" => Ok(true),
        "0" | "N" | "n" => Ok(false),
        other => Err(Error::new(
            ErrorCode::Io,
            format!("節點不是 0/1 旗標：{path} = {other:?}"),
        )),
    }
}

/// 讀取以空白分隔的多個 token（`related_cpus`、`available_governors` 等）。
pub fn read_tokens(fs: &dyn Fs, path: &str) -> Result<Vec<String>> {
    let text = fs.read_to_string(path)?;
    Ok(text
        .split_whitespace()
        .map(str::to_string)
        .collect::<Vec<String>>())
}

/// 讀取以空白分隔的 `u32` 清單（`available_frequencies`）。
pub fn read_u32_tokens(fs: &dyn Fs, path: &str) -> Result<Vec<u32>> {
    let mut out = Vec::new();
    for token in read_tokens(fs, path)? {
        let value = token.parse::<u32>().map_err(|_| {
            Error::new(
                ErrorCode::Io,
                format!("清單含非數字元素：{path} = {token:?}"),
            )
        })?;
        out.push(value);
    }
    Ok(out)
}

/// 常駐 fd 的節點（`pread` 讀取，避免每次 open/close）。
///
/// sysfs 節點每次 open 都要走一趟核心物件查找；500ms 取樣 4 個節點看似不多，
/// 但整支程式有數十個節點、且滅屏時也要跑，累積起來就是可觀的 CPU 喚醒
/// （CONTRACT.md §4.1 要求以常駐 fd 讀取）。
#[derive(Debug)]
pub struct CachedFd {
    path: String,
    file: File,
}

impl CachedFd {
    /// 以唯讀開啟節點並保留 fd。
    pub fn open(fs: &dyn Fs, path: &str) -> Result<Self> {
        let fd = fs.open_ro(path)?;
        // SAFETY: `fd` 由 `open_ro` 回傳且所有權唯一，交給 `File` 之後只由它負責關閉。
        let file = unsafe { file_from_fd(fd) };
        Ok(Self {
            path: path.to_string(),
            file,
        })
    }

    /// 原始節點路徑（診斷用）。
    pub fn path(&self) -> &str {
        &self.path
    }

    /// 以 `pread` 讀取整個節點（值很小，固定緩衝區足夠）。
    ///
    /// 若內容長度恰好等於緩衝區，視為「可能被截斷」並回錯，避免把半個
    /// 頻率清單當成完整資料。
    pub fn read_string(&self, fs: &dyn Fs) -> Result<String> {
        let mut buf = [0u8; 512];
        let n = fs.pread(self.file.as_raw_fd(), &mut buf, 0)?;
        if n >= buf.len() {
            return Err(Error::new(
                ErrorCode::Io,
                format!("節點值超過 {} 位元組：{}", buf.len(), self.path),
            ));
        }
        let text = std::str::from_utf8(&buf[..n])
            .map_err(|_| Error::new(ErrorCode::Io, format!("節點不是合法 UTF-8：{}", self.path)))?;
        Ok(text.trim().to_string())
    }
}

/// 開啟常駐 fd 節點（`CachedFd::open` 的自由函式版本）。
pub fn open_cached(fs: &dyn Fs, path: &str) -> Result<CachedFd> {
    CachedFd::open(fs, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::fs_abstraction::MemoryFs;

    #[derive(Default)]
    struct RecordingSink {
        prepared: Vec<String>,
        committed: Vec<(String, String)>,
        fail_prepare: bool,
        fail_commit: bool,
    }

    impl SnapshotSink for RecordingSink {
        fn prepare_node(&mut self, fs: &dyn Fs, path: &str) -> Result<String> {
            if self.fail_prepare {
                return Err(Error::new(ErrorCode::SnapshotWrite, "快照寫入失敗（測試）"));
            }
            self.prepared.push(path.to_string());
            Ok(fs.read_to_string(path)?.trim().to_string())
        }

        fn commit_node(&mut self, _fs: &dyn Fs, path: &str, value: &str) -> Result<()> {
            if self.fail_commit {
                return Err(Error::new(ErrorCode::SnapshotWrite, "提交失敗（測試）"));
            }
            self.committed.push((path.to_string(), value.to_string()));
            Ok(())
        }
    }

    fn cpu_policy_fs() -> MemoryFs {
        let fs = MemoryFs::new();
        fs.mkdir("/sys/devices/system/cpu/cpufreq/policy4");
        fs.put(
            "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq",
            "3000000\n",
        );
        fs
    }

    #[test]
    fn write_records_snapshot_and_verifies() {
        let fs = cpu_policy_fs();
        let mut sink = RecordingSink::default();
        let path = "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq";
        let outcome = match write_node(&fs, &mut sink, path, "2600000", WriteOptions::default()) {
            Ok(v) => v,
            Err(err) => panic!("寫入失敗：{err}"),
        };
        assert_eq!(outcome.old, "3000000");
        assert_eq!(outcome.new, "2600000");
        assert!(outcome.ok);
        assert_eq!(sink.prepared, vec![path.to_string()]);
        assert_eq!(
            sink.committed,
            vec![(path.to_string(), "2600000".to_string())]
        );
        assert_eq!(fs.content(path).unwrap_or_default(), "2600000\n");
    }

    #[test]
    fn rejects_bad_paths_and_values() {
        let fs = cpu_policy_fs();
        let mut sink = RecordingSink::default();
        let err = match write_node(
            &fs,
            &mut sink,
            "/data/local/tmp/x",
            "1",
            WriteOptions::default(),
        ) {
            Ok(_) => panic!("不應寫入非 sysfs 路徑"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::BadArg);

        let err = match write_node(
            &fs,
            &mut sink,
            "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq",
            "2600000\n3000000",
            WriteOptions::default(),
        ) {
            Ok(_) => panic!("不應接受含換行的值"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::BadArg);
        assert!(sink.prepared.is_empty());
    }

    #[test]
    fn proc_write_requires_explicit_permission() {
        let fs = MemoryFs::new();
        fs.mkdir("/proc/gpufreqv2");
        fs.put("/proc/gpufreqv2/fix_target_opp_index", "0\n");
        let mut sink = RecordingSink::default();
        let path = "/proc/gpufreqv2/fix_target_opp_index";
        assert!(write_node(&fs, &mut sink, path, "1", WriteOptions::default()).is_err());
        let opts = WriteOptions {
            allow_proc_write: true,
            ..WriteOptions::default()
        };
        assert!(write_node(&fs, &mut sink, path, "1", opts).is_ok());
    }

    #[test]
    fn prepare_failure_aborts_before_write() {
        let fs = cpu_policy_fs();
        let mut sink = RecordingSink {
            fail_prepare: true,
            ..RecordingSink::default()
        };
        let path = "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq";
        let err = match write_node(&fs, &mut sink, path, "2600000", WriteOptions::default()) {
            Ok(_) => panic!("快照失敗時不得寫入"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::SnapshotWrite);
        assert_eq!(fs.content(path).unwrap_or_default(), "3000000\n");
    }

    #[test]
    fn write_denial_propagates_and_keeps_old_value() {
        let fs = cpu_policy_fs();
        let mut sink = RecordingSink::default();
        let path = "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq";
        fs.fail_write(path);
        let err = match write_node(&fs, &mut sink, path, "2600000", WriteOptions::default()) {
            Ok(_) => panic!("不應成功"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::NodeUnwritable);
        assert_eq!(sink.prepared.len(), 1);
        assert!(sink.committed.is_empty());
        assert_eq!(fs.content(path).unwrap_or_default(), "3000000\n");
    }

    #[test]
    fn read_helpers() {
        let fs = MemoryFs::new();
        fs.put("/sys/a/temp", "41200\n");
        fs.put("/sys/a/online", "1\n");
        fs.put("/sys/a/freqs", "300000 400000 500000\n");
        fs.put("/sys/a/cpus", "0 1 2 3");
        assert_eq!(read_i64(&fs, "/sys/a/temp").unwrap_or(-1), 41_200);
        assert_eq!(read_opt_i64(&fs, "/sys/a/missing").unwrap_or(None), None);
        assert!(read_bool01(&fs, "/sys/a/online").unwrap_or(false));
        assert_eq!(
            read_u32_tokens(&fs, "/sys/a/freqs").unwrap_or_default(),
            vec![300_000, 400_000, 500_000]
        );
        assert_eq!(
            read_tokens(&fs, "/sys/a/cpus")
                .unwrap_or_default()
                .join(" "),
            "0 1 2 3"
        );
    }

    #[test]
    fn cached_fd_reads_repeatedly() {
        let fs = MemoryFs::new();
        fs.put("/sys/a/temp", "41200\n");
        let cached = match CachedFd::open(&fs, "/sys/a/temp") {
            Ok(v) => v,
            Err(err) => panic!("開啟失敗：{err}"),
        };
        assert_eq!(cached.path(), "/sys/a/temp");
        assert_eq!(cached.read_string(&fs).unwrap_or_default(), "41200");
        assert_eq!(cached.read_string(&fs).unwrap_or_default(), "41200");
    }
}
