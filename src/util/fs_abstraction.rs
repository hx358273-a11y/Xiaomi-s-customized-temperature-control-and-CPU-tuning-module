//! 檔案系統抽象：正式環境用 [`RealFs`]，單元測試用 [`MemoryFs`]。
//!
//! 為什麼要抽象：整個後端最危險的動作是寫 sysfs，而驗證這些邏輯不能依賴真實
//! 手機（CI 跑在 x86 Linux）。所有模組一律接收 `&dyn Fs`，因此在測試中能把
//! 「節點不存在」「寫入被拒絕」「符號連結」等情況完整重現（CONTRACT.md §4.3）。
//!
//! 注意：本模組只支援**絕對路徑**。sysfs、`/proc`、`/data/adb` 都是絕對路徑，
//! 相對路徑一律回 [`ErrorCode::BadArg`]，避免工作目錄不同造成行為漂移。

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::io::{FromRawFd, IntoRawFd, RawFd};
use std::path::Path;
use std::sync::Mutex;

use crate::util::{Error, ErrorCode, Result};

/// 檔案或目錄的中繼資料（只保留本專案需要的欄位）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    /// 權限位（已遮罩為 `0o7777`，不含檔案類型位）。
    pub mode: u32,
    /// 擁有者 uid。
    pub uid: u32,
    /// 擁有者 gid。
    pub gid: u32,
    /// 檔案大小（位元組）；目錄為 0。
    pub size: u64,
    /// 是否為目錄（跟隨符號連結後的結果）。
    pub is_dir: bool,
}

/// 目錄項目（`read_dir` 的結果）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// 檔名（不含路徑）。
    pub name: String,
    /// 完整絕對路徑。
    pub path: String,
    /// 是否為目錄（不跟隨符號連結）。
    pub is_dir: bool,
    /// 是否為符號連結。
    pub is_symlink: bool,
}

/// `statvfs` 的極簡結果，用於匯出前的剩餘空間檢查。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatVfs {
    /// 非特權使用者可用的位元組數。
    pub free_bytes: u64,
    /// 檔案系統總容量（位元組）。
    pub total_bytes: u64,
}

/// 檔案系統抽象。所有方法都必須是「可注入」的：不得直接碰真實路徑。
pub trait Fs: Send + Sync {
    /// 讀取整個檔案並要求合法 UTF-8（sysfs 與 `/proc` 都是文字）。
    fn read_to_string(&self, path: &str) -> Result<String>;
    /// 讀取位元組，超過 `max` 視為錯誤（避免誤讀巨大檔案）。
    fn read_bytes(&self, path: &str, max: usize) -> Result<Vec<u8>>;
    /// 覆寫寫入（`create + truncate`；sysfs 會忽略這兩個旗標）。
    fn write(&self, path: &str, data: &[u8]) -> Result<()>;
    /// 附加寫入（日誌用）；檔案不存在時建立。
    fn append(&self, path: &str, data: &[u8]) -> Result<()>;
    /// 路徑是否存在（跟隨符號連結）。
    fn exists(&self, path: &str) -> bool;
    /// 取得中繼資料（跟隨符號連結）。
    fn metadata(&self, path: &str) -> Result<Meta>;
    /// 設定權限位。
    fn set_mode(&self, path: &str, mode: u32) -> Result<()>;
    /// 變更擁有者（匯出到 `/sdcard` 後讓檔案管理器可讀）。
    fn chown(&self, path: &str, uid: u32, gid: u32) -> Result<()>;
    /// 遞迴建立目錄（已存在時視為成功），並套用權限。
    fn mkdir_all(&self, path: &str, mode: u32) -> Result<()>;
    /// 原子替換（同一檔案系統內）。
    fn rename(&self, from: &str, to: &str) -> Result<()>;
    /// 刪除檔案（不存在時回 `NodeNotFound`）。
    fn remove_file(&self, path: &str) -> Result<()>;
    /// 列出目錄（不跟隨符號連結；不保證排序，由上層排序）。
    fn read_dir(&self, path: &str) -> Result<Vec<DirEntry>>;
    /// 對檔案或目錄 fsync（目錄 fsync 用來確保 rename 落盤）。
    fn fsync_path(&self, path: &str) -> Result<()>;
    /// 正規化為真實絕對路徑（解析符號連結）。
    fn realpath(&self, path: &str) -> Result<String>;
    /// 查詢檔案系統空間。
    fn statvfs(&self, path: &str) -> Result<StatVfs>;
    /// 對已開啟的 fd 做 `pread`（sysfs 常駐 fd 的核心操作）。
    fn pread(&self, fd: RawFd, buf: &mut [u8], off: u64) -> Result<usize>;
    /// 以唯讀開啟並回傳 fd。**呼叫端負責關閉**（通常包成 `File` 讓 Drop 處理）。
    fn open_ro(&self, path: &str) -> Result<RawFd>;
}

/// 將絕對路徑正規化：收斂 `/./`、`/../` 與重複斜線，並拒絕相對路徑。
///
/// 這只是字串層級的正規化，**不解析符號連結**（那是 `realpath` 的工作）。
pub fn normalize_abs(path: &str) -> Result<String> {
    if !path.starts_with('/') {
        return Err(Error::new(
            ErrorCode::BadArg,
            format!("路徑必須是絕對路徑：{path}"),
        ));
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    let mut out = String::with_capacity(path.len());
    for name in parts {
        out.push('/');
        out.push_str(name);
    }
    if out.is_empty() {
        out.push('/');
    }
    Ok(out)
}

fn map_read_error(err: &io::Error, path: &str) -> Error {
    let code = match err.kind() {
        io::ErrorKind::NotFound => ErrorCode::NodeNotFound,
        io::ErrorKind::PermissionDenied => ErrorCode::NodeUnreadable,
        _ => ErrorCode::Io,
    };
    Error::io(code, err, path)
}

fn map_write_error(err: &io::Error, path: &str) -> Error {
    let code = match err.kind() {
        io::ErrorKind::NotFound => ErrorCode::NodeNotFound,
        io::ErrorKind::PermissionDenied => ErrorCode::NodeUnwritable,
        io::ErrorKind::InvalidInput => ErrorCode::NodeUnwritable,
        _ => ErrorCode::Io,
    };
    Error::io(code, err, path)
}

/// 真實檔案系統實作。無狀態（單元結構），可自由複製。
#[derive(Debug, Default, Clone, Copy)]
pub struct RealFs;

impl Fs for RealFs {
    fn read_to_string(&self, path: &str) -> Result<String> {
        let bytes = self.read_bytes(path, 4 * 1024 * 1024)?;
        String::from_utf8(bytes)
            .map_err(|_| Error::new(ErrorCode::Io, format!("檔案不是合法 UTF-8：{path}")))
    }

    fn read_bytes(&self, path: &str, max: usize) -> Result<Vec<u8>> {
        let bytes = fs::read(path).map_err(|e| map_read_error(&e, path))?;
        if bytes.len() > max {
            return Err(Error::new(
                ErrorCode::Io,
                format!("檔案超過上限（{} > {max} 位元組）：{path}", bytes.len()),
            ));
        }
        Ok(bytes)
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        // 對 sysfs 而言 create/truncate 沒有意義（核心會忽略），但對一般檔案
        // 必須 truncate，否則較短的內容會留下舊尾巴。
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map_err(|e| map_write_error(&e, path))?;
        file.write_all(data)
            .map_err(|e| Error::io(ErrorCode::Io, &e, path))?;
        file.flush().map_err(|e| Error::io(ErrorCode::Io, &e, path))
    }

    fn append(&self, path: &str, data: &[u8]) -> Result<()> {
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .map_err(|e| map_write_error(&e, path))?;
        file.write_all(data)
            .map_err(|e| Error::io(ErrorCode::Io, &e, path))?;
        file.flush().map_err(|e| Error::io(ErrorCode::Io, &e, path))
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }

    fn metadata(&self, path: &str) -> Result<Meta> {
        let meta = fs::metadata(path).map_err(|e| map_read_error(&e, path))?;
        Ok(Meta {
            mode: meta.mode() & 0o7777,
            uid: meta.uid(),
            gid: meta.gid(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            is_dir: meta.is_dir(),
        })
    }

    fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| map_write_error(&e, path))
    }

    fn chown(&self, path: &str, uid: u32, gid: u32) -> Result<()> {
        let c_path = CString::new(path)
            .map_err(|_| Error::new(ErrorCode::BadArg, format!("路徑含 NUL：{path}")))?;
        // SAFETY: `c_path` 是有效且以 NUL 結尾的 C 字串，生命週期覆蓋整個呼叫。
        let rc = unsafe { libc::chown(c_path.as_ptr(), uid, gid) };
        if rc == 0 {
            Ok(())
        } else {
            Err(Error::io(ErrorCode::Io, &io::Error::last_os_error(), path))
        }
    }

    fn mkdir_all(&self, path: &str, mode: u32) -> Result<()> {
        fs::create_dir_all(path).map_err(|e| map_write_error(&e, path))?;
        // create_dir_all 受 umask 影響，建立後明確套用權限。
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| map_write_error(&e, path))
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        fs::rename(from, to).map_err(|e| {
            Error::io(ErrorCode::Io, &e, from).with_detail(serde_json::json!({"to": to}))
        })
    }

    fn remove_file(&self, path: &str) -> Result<()> {
        fs::remove_file(path).map_err(|e| map_write_error(&e, path))
    }

    fn read_dir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let iter = fs::read_dir(path).map_err(|e| map_read_error(&e, path))?;
        let mut out = Vec::new();
        for item in iter {
            let entry = item.map_err(|e| Error::io(ErrorCode::Io, &e, path))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let full = entry.path().to_string_lossy().into_owned();
            let link_meta = fs::symlink_metadata(entry.path()).ok();
            let is_symlink = link_meta
                .as_ref()
                .is_some_and(|m| m.file_type().is_symlink());
            let is_dir = link_meta.as_ref().is_some_and(|m| m.is_dir());
            out.push(DirEntry {
                name,
                path: full,
                is_dir,
                is_symlink,
            });
        }
        Ok(out)
    }

    fn fsync_path(&self, path: &str) -> Result<()> {
        // 目錄在 Linux 上可以直接 open + fsync；這正是 rename 後確保落盤的做法。
        let file = File::open(path).map_err(|e| map_write_error(&e, path))?;
        file.sync_all()
            .map_err(|e| Error::io(ErrorCode::Io, &e, path))
    }

    fn realpath(&self, path: &str) -> Result<String> {
        fs::canonicalize(path)
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| map_read_error(&e, path))
    }

    fn statvfs(&self, path: &str) -> Result<StatVfs> {
        let c_path = CString::new(path)
            .map_err(|_| Error::new(ErrorCode::BadArg, format!("路徑含 NUL：{path}")))?;
        let mut buf = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: `buf` 是有效的可寫記憶體；`statvfs` 在成功時完整初始化它。
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), buf.as_mut_ptr()) };
        if rc != 0 {
            return Err(Error::io(ErrorCode::Io, &io::Error::last_os_error(), path));
        }
        // SAFETY: 上一行已確認 `statvfs` 回傳 0，結構已初始化。
        let stat = unsafe { buf.assume_init() };
        let block = if stat.f_frsize > 0 {
            stat.f_frsize
        } else {
            stat.f_bsize
        };
        Ok(StatVfs {
            free_bytes: stat.f_bavail.saturating_mul(block),
            total_bytes: stat.f_blocks.saturating_mul(block),
        })
    }

    fn pread(&self, fd: RawFd, buf: &mut [u8], off: u64) -> Result<usize> {
        pread_raw(fd, buf, off)
    }

    fn open_ro(&self, path: &str) -> Result<RawFd> {
        let file = File::open(path).map_err(|e| map_read_error(&e, path))?;
        Ok(file.into_raw_fd())
    }
}

/// 對 `RawFd` 做 `pread`，處理 `EINTR`；這是 `sysfs` 常駐 fd 的唯一讀取路徑。
pub fn pread_raw(fd: RawFd, buf: &mut [u8], off: u64) -> Result<usize> {
    loop {
        // SAFETY: `buf` 是可寫記憶體、長度正確；`fd` 由呼叫端保證有效。
        let n = unsafe {
            libc::pread(
                fd,
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
                off as libc::off_t,
            )
        };
        if n >= 0 {
            return Ok(n as usize);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(Error::io(ErrorCode::Io, &err, "<fd>"));
    }
}

/// 建立匿名記憶體檔案（`memfd_create`），把 `data` 寫進去並回傳 fd。
///
/// 用途：讓 [`MemoryFs`] 也能提供真正的 fd 給 `pread`，使「常駐 fd 讀取」的
/// 邏輯在測試中與正式環境完全同構。Android 與 Linux CI 都支援 memfd。
fn memfd_with(data: &[u8]) -> Result<RawFd> {
    let name = c"hct-memfs";
    // SAFETY: `name` 是靜態的 NUL 結尾字串；flags 為 0。
    let fd = unsafe { libc::memfd_create(name.as_ptr(), 0) };
    if fd < 0 {
        return Err(Error::io(
            ErrorCode::Io,
            &io::Error::last_os_error(),
            "memfd_create",
        ));
    }
    let mut written = 0usize;
    while written < data.len() {
        // SAFETY: 從 `data[written..]` 讀取剩餘位元組寫入有效 fd。
        let n = unsafe {
            libc::write(
                fd,
                data[written..].as_ptr().cast::<libc::c_void>(),
                data.len() - written,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            // SAFETY: `fd` 由本函式建立，尚未外流。
            unsafe { libc::close(fd) };
            return Err(Error::io(ErrorCode::Io, &err, "memfd write"));
        }
        written += n as usize;
    }
    Ok(fd)
}

#[derive(Debug, Default)]
struct MemState {
    files: BTreeMap<String, Vec<u8>>,
    modes: BTreeMap<String, u32>,
    owners: BTreeMap<String, (u32, u32)>,
    dirs: BTreeSet<String>,
    symlinks: BTreeMap<String, String>,
    fail_writes: BTreeSet<String>,
    fail_reads: BTreeSet<String>,
    free_bytes: u64,
    total_bytes: u64,
}

/// 記憶體檔案系統（僅供測試）。
///
/// 行為刻意貼近真實 fs：父目錄不存在時寫入失敗、符號連結可解析、
/// 可預先標記某些路徑「寫入被拒」以測試降級路徑。
#[derive(Debug)]
pub struct MemoryFs {
    state: Mutex<MemState>,
}

impl Default for MemoryFs {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryFs {
    /// 建立空的記憶體檔案系統（含根目錄）。
    pub fn new() -> Self {
        let mut dirs = BTreeSet::new();
        dirs.insert("/".to_string());
        Self {
            state: Mutex::new(MemState {
                files: BTreeMap::new(),
                modes: BTreeMap::new(),
                owners: BTreeMap::new(),
                dirs,
                symlinks: BTreeMap::new(),
                fail_writes: BTreeSet::new(),
                fail_reads: BTreeSet::new(),
                free_bytes: 100 * 1024 * 1024,
                total_bytes: 1024 * 1024 * 1024,
            }),
        }
    }

    /// 放入一個檔案（自動建立父目錄）。
    pub fn put(&self, path: &str, content: impl Into<Vec<u8>>) -> &Self {
        let Ok(normalized) = normalize_abs(path) else {
            return self;
        };
        let mut st = self.lock();
        st.ensure_parents(&normalized);
        st.files.insert(normalized, content.into());
        self
    }

    /// 建立目錄（自動建立父目錄）。
    pub fn mkdir(&self, path: &str) -> &Self {
        let Ok(normalized) = normalize_abs(path) else {
            return self;
        };
        let mut st = self.lock();
        st.ensure_parents(&normalized);
        st.dirs.insert(normalized);
        self
    }

    /// 建立符號連結。
    pub fn symlink(&self, link: &str, target: &str) -> &Self {
        let (Ok(link), Ok(target)) = (normalize_abs(link), normalize_abs(target)) else {
            return self;
        };
        let mut st = self.lock();
        st.ensure_parents(&link);
        st.files.remove(&link);
        st.symlinks.insert(link, target);
        self
    }

    /// 標記某路徑的寫入會失敗（模擬唯讀 sysfs 節點）。
    pub fn fail_write(&self, path: &str) -> &Self {
        if let Ok(normalized) = normalize_abs(path) {
            self.lock().fail_writes.insert(normalized);
        }
        self
    }

    /// 標記某路徑的讀取會失敗（模擬權限不足的節點）。
    pub fn fail_read(&self, path: &str) -> &Self {
        if let Ok(normalized) = normalize_abs(path) {
            self.lock().fail_reads.insert(normalized);
        }
        self
    }

    /// 設定可用空間（測試 `E_NO_SPACE`）。
    pub fn set_free_bytes(&self, bytes: u64) -> &Self {
        self.lock().free_bytes = bytes;
        self
    }

    /// 讀出檔案內容（測試輔助；不存在回 `None`）。
    pub fn content(&self, path: &str) -> Option<String> {
        let normalized = normalize_abs(path).ok()?;
        let st = self.lock();
        st.files
            .get(&normalized)
            .and_then(|bytes| String::from_utf8(bytes.clone()).ok())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemState> {
        // 測試用的鎖：即使 poison，資料仍是一致的（沒有跨行不變量），
        // 因此用 into_inner 取回，避免測試互相影響時整個 panic。
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn resolve(&self, path: &str) -> Result<String> {
        let st = self.lock();
        st.resolve_links(path)
    }
}

impl MemState {
    fn ensure_parents(&mut self, path: &str) {
        let mut current = String::new();
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        for (idx, part) in parts.iter().enumerate() {
            if idx + 1 == parts.len() {
                break;
            }
            current.push('/');
            current.push_str(part);
            self.dirs.insert(current.clone());
        }
    }

    fn resolve_links(&self, path: &str) -> Result<String> {
        let mut current = normalize_abs(path)?;
        for _ in 0..40 {
            let mut found: Option<(String, String)> = None;
            for (link, target) in &self.symlinks {
                if current == link.as_str() || current.starts_with(&format!("{link}/")) {
                    found = Some((link.clone(), target.clone()));
                    break;
                }
            }
            let Some((link, target)) = found else {
                return Ok(current);
            };
            let rest = current[link.len()..].to_string();
            let base = if target.starts_with('/') {
                target
            } else {
                let parent = link.rsplit_once('/').map_or("/", |(p, _)| p);
                if parent.is_empty() {
                    format!("/{target}")
                } else {
                    format!("{parent}/{target}")
                }
            };
            current = normalize_abs(&format!("{base}{rest}"))?;
        }
        Err(Error::new(
            ErrorCode::Io,
            "符號連結層級過深（可能形成迴圈）",
        ))
    }
}

impl Fs for MemoryFs {
    fn read_to_string(&self, path: &str) -> Result<String> {
        let bytes = self.read_bytes(path, 4 * 1024 * 1024)?;
        String::from_utf8(bytes)
            .map_err(|_| Error::new(ErrorCode::Io, format!("內容不是合法 UTF-8：{path}")))
    }

    fn read_bytes(&self, path: &str, max: usize) -> Result<Vec<u8>> {
        let resolved = self.resolve(path)?;
        let st = self.lock();
        if st.fail_reads.contains(&resolved) {
            return Err(Error::new(
                ErrorCode::NodeUnreadable,
                format!("讀取被拒絕（模擬）：{resolved}"),
            ));
        }
        match st.files.get(&resolved) {
            Some(bytes) => {
                if bytes.len() > max {
                    return Err(Error::new(
                        ErrorCode::Io,
                        format!("檔案超過上限（{} > {max} 位元組）：{resolved}", bytes.len()),
                    ));
                }
                Ok(bytes.clone())
            }
            None => Err(Error::new(
                ErrorCode::NodeNotFound,
                format!("節點不存在：{resolved}"),
            )),
        }
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        let resolved = self.resolve(path)?;
        let mut st = self.lock();
        if st.fail_writes.contains(&resolved) {
            return Err(Error::new(
                ErrorCode::NodeUnwritable,
                format!("寫入被拒絕（模擬）：{resolved}"),
            ));
        }
        let parent = match resolved.rsplit_once('/') {
            Some((p, _)) if !p.is_empty() => p,
            _ => "/",
        };
        if parent != "/" && !st.dirs.contains(parent) {
            return Err(Error::new(ErrorCode::Io, format!("父目錄不存在：{parent}")));
        }
        st.files.insert(resolved, data.to_vec());
        Ok(())
    }

    fn append(&self, path: &str, data: &[u8]) -> Result<()> {
        let resolved = self.resolve(path)?;
        let mut st = self.lock();
        if st.fail_writes.contains(&resolved) {
            return Err(Error::new(
                ErrorCode::NodeUnwritable,
                format!("寫入被拒絕（模擬）：{resolved}"),
            ));
        }
        let parent = match resolved.rsplit_once('/') {
            Some((p, _)) if !p.is_empty() => p,
            _ => "/",
        };
        if parent != "/" && !st.dirs.contains(parent) {
            return Err(Error::new(ErrorCode::Io, format!("父目錄不存在：{parent}")));
        }
        st.files
            .entry(resolved)
            .or_default()
            .extend_from_slice(data);
        Ok(())
    }

    fn exists(&self, path: &str) -> bool {
        let Ok(resolved) = self.resolve(path) else {
            return false;
        };
        let st = self.lock();
        st.files.contains_key(&resolved) || st.dirs.contains(&resolved)
    }

    fn metadata(&self, path: &str) -> Result<Meta> {
        let resolved = self.resolve(path)?;
        let st = self.lock();
        if st.dirs.contains(&resolved) {
            return Ok(Meta {
                mode: st.modes.get(&resolved).copied().unwrap_or(0o755),
                uid: st.owners.get(&resolved).map_or(0, |o| o.0),
                gid: st.owners.get(&resolved).map_or(0, |o| o.1),
                size: 0,
                is_dir: true,
            });
        }
        match st.files.get(&resolved) {
            Some(bytes) => Ok(Meta {
                mode: st.modes.get(&resolved).copied().unwrap_or(0o644),
                uid: st.owners.get(&resolved).map_or(0, |o| o.0),
                gid: st.owners.get(&resolved).map_or(0, |o| o.1),
                size: bytes.len() as u64,
                is_dir: false,
            }),
            None => Err(Error::new(
                ErrorCode::NodeNotFound,
                format!("節點不存在：{resolved}"),
            )),
        }
    }

    fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        let resolved = self.resolve(path)?;
        let mut st = self.lock();
        if !st.files.contains_key(&resolved) && !st.dirs.contains(&resolved) {
            return Err(Error::new(
                ErrorCode::NodeNotFound,
                format!("節點不存在：{resolved}"),
            ));
        }
        st.modes.insert(resolved, mode & 0o7777);
        Ok(())
    }

    fn chown(&self, path: &str, uid: u32, gid: u32) -> Result<()> {
        let resolved = self.resolve(path)?;
        let mut st = self.lock();
        if !st.files.contains_key(&resolved) && !st.dirs.contains(&resolved) {
            return Err(Error::new(
                ErrorCode::NodeNotFound,
                format!("節點不存在：{resolved}"),
            ));
        }
        st.owners.insert(resolved, (uid, gid));
        Ok(())
    }

    fn mkdir_all(&self, path: &str, mode: u32) -> Result<()> {
        let resolved = self.resolve(path)?;
        let mut st = self.lock();
        if st.files.contains_key(&resolved) {
            return Err(Error::new(
                ErrorCode::Io,
                format!("同名檔案已存在：{resolved}"),
            ));
        }
        let mut current = String::new();
        for part in resolved.trim_start_matches('/').split('/') {
            current.push('/');
            current.push_str(part);
            if st.files.contains_key(&current) {
                return Err(Error::new(
                    ErrorCode::Io,
                    format!("路徑元件是檔案：{current}"),
                ));
            }
            st.dirs.insert(current.clone());
        }
        st.modes.insert(resolved, mode & 0o7777);
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        let from = self.resolve(from)?;
        let to = self.resolve(to)?;
        let mut st = self.lock();
        let Some(bytes) = st.files.remove(&from) else {
            return Err(Error::new(
                ErrorCode::NodeNotFound,
                format!("節點不存在：{from}"),
            ));
        };
        if let Some(mode) = st.modes.remove(&from) {
            st.modes.insert(to.clone(), mode);
        }
        if let Some(owner) = st.owners.remove(&from) {
            st.owners.insert(to.clone(), owner);
        }
        st.files.insert(to, bytes);
        Ok(())
    }

    fn remove_file(&self, path: &str) -> Result<()> {
        let resolved = self.resolve(path)?;
        let mut st = self.lock();
        if st.files.remove(&resolved).is_none() {
            return Err(Error::new(
                ErrorCode::NodeNotFound,
                format!("節點不存在：{resolved}"),
            ));
        }
        st.modes.remove(&resolved);
        st.owners.remove(&resolved);
        Ok(())
    }

    fn read_dir(&self, path: &str) -> Result<Vec<DirEntry>> {
        let resolved = self.resolve(path)?;
        let st = self.lock();
        if !st.dirs.contains(&resolved) {
            return Err(Error::new(
                ErrorCode::NodeNotFound,
                format!("目錄不存在：{resolved}"),
            ));
        }
        let prefix = if resolved == "/" {
            "/".to_string()
        } else {
            format!("{resolved}/")
        };
        let mut out: Vec<DirEntry> = Vec::new();
        for key in st.dirs.iter() {
            if key == &resolved {
                continue;
            }
            if let Some(rest) = key.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') {
                    out.push(DirEntry {
                        name: rest.to_string(),
                        path: key.clone(),
                        is_dir: !st.symlinks.contains_key(key),
                        is_symlink: st.symlinks.contains_key(key),
                    });
                }
            }
        }
        for key in st.files.keys() {
            if let Some(rest) = key.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') {
                    out.push(DirEntry {
                        name: rest.to_string(),
                        path: key.clone(),
                        is_dir: false,
                        is_symlink: st.symlinks.contains_key(key),
                    });
                }
            }
        }
        for key in st.symlinks.keys() {
            if let Some(rest) = key.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') {
                    out.push(DirEntry {
                        name: rest.to_string(),
                        path: key.clone(),
                        is_dir: false,
                        is_symlink: true,
                    });
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.dedup_by(|a, b| a.name == b.name);
        Ok(out)
    }

    fn fsync_path(&self, _path: &str) -> Result<()> {
        Ok(())
    }

    fn realpath(&self, path: &str) -> Result<String> {
        let resolved = self.resolve(path)?;
        let st = self.lock();
        if st.files.contains_key(&resolved) || st.dirs.contains(&resolved) {
            Ok(resolved)
        } else {
            Err(Error::new(
                ErrorCode::NodeNotFound,
                format!("路徑不存在：{resolved}"),
            ))
        }
    }

    fn statvfs(&self, path: &str) -> Result<StatVfs> {
        let resolved = self.resolve(path)?;
        let st = self.lock();
        if !st.dirs.contains(&resolved) {
            return Err(Error::new(
                ErrorCode::NodeNotFound,
                format!("目錄不存在：{resolved}"),
            ));
        }
        Ok(StatVfs {
            free_bytes: st.free_bytes,
            total_bytes: st.total_bytes,
        })
    }

    fn pread(&self, fd: RawFd, buf: &mut [u8], off: u64) -> Result<usize> {
        pread_raw(fd, buf, off)
    }

    fn open_ro(&self, path: &str) -> Result<RawFd> {
        let bytes = self.read_bytes(path, 4 * 1024 * 1024)?;
        memfd_with(&bytes)
    }
}

/// 讀取文字檔並去除前後空白（sysfs 的標準讀法）。
///
/// 放在這裡而不是 `util::sysfs`，因為「讀值」不涉及任何寫入安全策略。
pub fn read_trimmed(fs: &dyn Fs, path: &str) -> Result<String> {
    fs.read_to_string(path).map(|s| s.trim().to_string())
}

/// 把 fd 包成 `File`，讓 Drop 負責關閉（避免 fd 洩漏）。
///
/// # Safety
/// `fd` 必須是所有權唯一且可讀的檔案描述符；呼叫後不得再以其他方式關閉它。
pub unsafe fn file_from_fd(fd: RawFd) -> File {
    // SAFETY: 由呼叫端保證 fd 的所有權與有效性（見本函式 Safety 段落）。
    unsafe { File::from_raw_fd(fd) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok<T>(result: Result<T>) -> T {
        match result {
            Ok(value) => value,
            Err(err) => panic!("預期成功但失敗：{err}"),
        }
    }

    #[test]
    fn normalize_abs_collapses_dots() {
        assert_eq!(ok(normalize_abs("/a/b/../c")), "/a/c");
        assert_eq!(ok(normalize_abs("/a//b/./c/")), "/a/b/c");
        assert_eq!(ok(normalize_abs("/")), "/");
        assert_eq!(ok(normalize_abs("/../../etc")), "/etc");
        assert!(normalize_abs("a/b").is_err());
    }

    #[test]
    fn memory_fs_read_write_and_metadata() {
        let fs = MemoryFs::new();
        fs.mkdir("/data/adb/hyper_core_tuner");
        ok(fs.write("/data/adb/hyper_core_tuner/x.json", b"{\"a\":1}"));
        assert_eq!(
            ok(fs.read_to_string("/data/adb/hyper_core_tuner/x.json")),
            "{\"a\":1}"
        );
        let meta = ok(fs.metadata("/data/adb/hyper_core_tuner/x.json"));
        assert!(!meta.is_dir);
        assert_eq!(meta.mode, 0o644);
        assert_eq!(meta.size, 7);
        ok(fs.set_mode("/data/adb/hyper_core_tuner/x.json", 0o600));
        assert_eq!(
            ok(fs.metadata("/data/adb/hyper_core_tuner/x.json")).mode,
            0o600
        );
        assert!(fs.exists("/data/adb/hyper_core_tuner/x.json"));
        assert!(!fs.exists("/data/adb/hyper_core_tuner/y.json"));
    }

    #[test]
    fn memory_fs_append_extends_file() {
        let fs = MemoryFs::new();
        fs.mkdir("/data");
        ok(fs.append("/data/log.txt", b"a\n"));
        ok(fs.append("/data/log.txt", b"b\n"));
        assert_eq!(ok(fs.read_to_string("/data/log.txt")), "a\nb\n");
    }

    #[test]
    fn memory_fs_missing_node_is_not_a_crash() {
        let fs = MemoryFs::new();
        let err = fs.read_to_string("/sys/class/thermal/thermal_zone0/temp");
        match err {
            Err(e) => assert_eq!(e.code, ErrorCode::NodeNotFound),
            Ok(_) => panic!("不應讀到不存在的節點"),
        }
    }

    #[test]
    fn memory_fs_respects_write_denial() {
        let fs = MemoryFs::new();
        fs.mkdir("/sys/devices/system/cpu/cpufreq/policy0");
        fs.put(
            "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq",
            "3000000\n",
        );
        fs.fail_write("/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq");
        let err = fs.write(
            "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq",
            b"2600000\n",
        );
        match err {
            Err(e) => assert_eq!(e.code, ErrorCode::NodeUnwritable),
            Ok(()) => panic!("寫入應該被拒絕"),
        }
    }

    #[test]
    fn memory_fs_symlink_resolution() {
        let fs = MemoryFs::new();
        fs.mkdir("/sys/devices/system/cpu/cpu0/cpufreq");
        fs.put(
            "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq",
            "1\n",
        );
        fs.symlink(
            "/sys/devices/system/cpu/cpu0/cpufreq",
            "/sys/devices/system/cpu/cpufreq/policy0",
        );
        assert_eq!(
            ok(fs.realpath("/sys/devices/system/cpu/cpu0/cpufreq/scaling_max_freq")),
            "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq"
        );
        assert_eq!(
            ok(fs.read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_max_freq")),
            "1\n"
        );
    }

    #[test]
    fn memory_fs_read_dir_only_direct_children() {
        let fs = MemoryFs::new();
        fs.mkdir("/a/b");
        fs.put("/a/b/c.txt", "x");
        fs.put("/a/d.txt", "y");
        let entries = ok(fs.read_dir("/a"));
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"b"));
        assert!(names.contains(&"d.txt"));
        assert!(!names.contains(&"c.txt"));
    }

    #[test]
    fn memory_fs_pread_through_memfd() {
        let fs = MemoryFs::new();
        fs.put("/sys/x/temp", "41200\n");
        let fd = ok(fs.open_ro("/sys/x/temp"));
        let mut buf = [0u8; 7];
        let n = ok(fs.pread(fd, &mut buf, 0));
        assert_eq!(&buf[..n], b"41200\n");
        // 重複 pread 不改變位移（這就是 daemon 使用 pread 而非 read 的原因）。
        let mut again = [0u8; 5];
        let n2 = ok(fs.pread(fd, &mut again, 0));
        assert_eq!(&again[..n2], b"41200");
        // SAFETY: fd 由 open_ro 取得、所有權唯一，這裡交給 File 關閉。
        drop(unsafe { file_from_fd(fd) });
    }

    #[test]
    fn real_fs_roundtrip() {
        let fs = RealFs;
        let base = format!(
            "/tmp/hct_fs_test_{}_{}",
            std::process::id(),
            crate::util::time::mono_ms()
        );
        ok(fs.mkdir_all(&base, 0o700));
        let file = format!("{base}/profile.json");
        ok(fs.write(&file, b"{}"));
        ok(fs.fsync_path(&file));
        assert_eq!(ok(fs.read_to_string(&file)), "{}");
        let meta = ok(fs.metadata(&file));
        assert!(!meta.is_dir);
        // 新建檔案的權限受行程 umask 影響，因此不假設 0644；明確設定後再驗證。
        ok(fs.set_mode(&file, 0o600));
        assert_eq!(ok(fs.metadata(&file)).mode, 0o600);
        let renamed = format!("{base}/profile.json.bak");
        ok(fs.rename(&file, &renamed));
        assert!(fs.exists(&renamed));
        let entries = ok(fs.read_dir(&base));
        assert!(entries.iter().any(|e| e.name == "profile.json.bak"));
        let real = ok(fs.realpath(&renamed));
        assert!(real.starts_with("/tmp/"));
        let space = ok(fs.statvfs("/tmp"));
        assert!(space.total_bytes > 0);
        ok(fs.remove_file(&renamed));
        assert!(!fs.exists(&renamed));
        // 清理：移除整個測試目錄（remove_dir 不在 Fs 介面內，直接呼叫 std）。
        let _ = std::fs::remove_dir_all(&base);
    }
}
