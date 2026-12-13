//! bind mount 管理（Anti-Override 第三層與 `reset-all` 的卸載）。
//!
//! 這一層是整個模組**風險最高**的功能（CONTRACT.md §16 R7）：掛錯目標、掛在錯誤的
//! mount namespace、或卸載失敗，都可能讓 `/vendor` 看起來壞掉。因此：
//! - 進入前必須確認 daemon 位於**全域** mount namespace（`/proc/1/ns/mnt`）；
//! - 來源只允許模組自己的資料目錄（`/data/adb/hyper_core_tuner/`）；
//! - 目標只允許溫控設定檔所在的 `/vendor/etc/`、`/odm/etc/`；
//! - 卸載一律先 `MNT_DETACH`，失敗才退回一般 `umount2`；
//! - 「本來就沒掛載」視為成功（EINVAL），避免還原流程誤報失敗。

use std::ffi::CString;
use std::fs;
use std::io;

use crate::util::fs_abstraction::{normalize_abs, Fs, RealFs};
use crate::util::{Error, ErrorCode, Result};

/// 影子檔的來源根目錄（模組自己的資料目錄）。
pub const SHADOW_ROOT: &str = "/data/adb/hyper_core_tuner/";

/// 允許被 bind mount 覆蓋的目標前綴（溫控設定檔）。
const TARGET_PREFIXES: [&str; 2] = ["/vendor/etc/", "/odm/etc/"];

/// `/proc/self/mountinfo` 的一筆掛載資訊（只保留本專案需要的欄位）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountInfo {
    /// 掛載點（已還原跳脫字元）。
    pub target: String,
    /// 檔案系統類型（例 `ext4`、`f2fs`、`tmpfs`）。
    pub fstype: String,
    /// 掛載來源（例 `/dev/block/dm-5`）。
    pub source: String,
    /// 掛載選項字串（例 `rw,seclabel,relatime`）。
    pub options: String,
}

/// 解析 mountinfo 的跳脫序列（`\040` 空白、`\011` tab、`\012` 換行、`\134` 反斜線）。
fn unescape_octal(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 4 <= bytes.len() {
            let mut code = 0u32;
            let mut valid = true;
            for &digit in &bytes[i + 1..i + 4] {
                if !(b'0'..=b'7').contains(&digit) {
                    valid = false;
                    break;
                }
                code = code * 8 + u32::from(digit - b'0');
            }
            if valid && code <= 0xFF {
                out.push(code as u8);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 解析 `/proc/self/mountinfo` 全文。
///
/// 格式：`id parent major:minor root mountpoint options [optional...] - fstype source superopts`。
/// 解析失敗的行會被**跳過**（不讓單一行壞掉整個還原流程）。
pub fn parse_mountinfo(text: &str) -> Vec<MountInfo> {
    let mut out = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 {
            continue;
        }
        let Some(separator) = fields.iter().position(|field| *field == "-") else {
            continue;
        };
        if separator + 2 >= fields.len() {
            continue;
        }
        out.push(MountInfo {
            target: unescape_octal(fields[4]),
            fstype: fields[separator + 1].to_string(),
            source: unescape_octal(fields[separator + 2]),
            options: fields[5].to_string(),
        });
    }
    out
}

/// 透過 `Fs` 讀取該命名空間的掛載清單（測試可注入）。
pub fn read_mountinfo(fs: &dyn Fs) -> Result<Vec<MountInfo>> {
    let text = fs.read_to_string("/proc/self/mountinfo")?;
    Ok(parse_mountinfo(&text))
}

/// 讀取目前行程所在命名空間的掛載清單（正式環境用）。
pub fn current_mounts() -> Result<Vec<MountInfo>> {
    read_mountinfo(&RealFs)
}

/// 某路徑在該命名空間中是否為掛載點。
pub fn is_mounted_in(fs: &dyn Fs, target: &str) -> bool {
    let Ok(normalized) = normalize_abs(target) else {
        return false;
    };
    match read_mountinfo(fs) {
        Ok(mounts) => mounts.iter().any(|mount| mount.target == normalized),
        Err(_) => false,
    }
}

/// 某路徑在目前命名空間中是否為掛載點。
pub fn is_mounted(target: &str) -> bool {
    is_mounted_in(&RealFs, target)
}

/// 取得指定 pid 的 mount namespace 識別字（例 `mnt:[4026531840]`）。
pub fn mount_namespace_id(pid: u32) -> Result<String> {
    let path = format!("/proc/{pid}/ns/mnt");
    fs::read_link(&path)
        .map(|link| link.to_string_lossy().into_owned())
        .map_err(|err| Error::io(ErrorCode::Io, &err, &path))
}

/// daemon 是否位於**全域** mount namespace（與 pid 1 相同）。
///
/// KsuWebUI 的 shell 位於 App 的 mount namespace；若由 CLI 執行 bind mount，
/// 會掛在錯誤的命名空間而且無法還原（契約 D11）。因此第三層只允許 daemon 執行。
pub fn is_global_mount_ns() -> bool {
    let Ok(init_ns) = mount_namespace_id(1) else {
        return false;
    };
    let Ok(self_ns) = mount_namespace_id(std::process::id()) else {
        return false;
    };
    init_ns == self_ns
}

/// 若不在全域 mount namespace 則回 [`ErrorCode::NsNotGlobal`]。
pub fn require_global_ns() -> Result<()> {
    if is_global_mount_ns() {
        return Ok(());
    }
    let init_ns = mount_namespace_id(1).unwrap_or_else(|_| "unknown".to_string());
    let self_ns = mount_namespace_id(std::process::id()).unwrap_or_else(|_| "unknown".to_string());
    Err(Error::new(
        ErrorCode::NsNotGlobal,
        "守護進程不在全域 mount namespace，已拒絕 bind mount（避免掛錯且無法還原）",
    )
    .with_detail(serde_json::json!({"init_ns": init_ns, "self_ns": self_ns})))
}

fn check_shadow(path: &str) -> Result<String> {
    let normalized = normalize_abs(path)?;
    if !normalized.starts_with(SHADOW_ROOT) {
        return Err(Error::new(
            ErrorCode::BadArg,
            format!("影子檔必須位於 {SHADOW_ROOT} 之下：{normalized}"),
        ));
    }
    Ok(normalized)
}

fn check_target(path: &str) -> Result<String> {
    let normalized = normalize_abs(path)?;
    if !TARGET_PREFIXES
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
    {
        return Err(Error::new(
            ErrorCode::BadArg,
            format!("只允許覆蓋溫控設定檔目錄（/vendor/etc、/odm/etc）：{normalized}"),
        ));
    }
    Ok(normalized)
}

fn c_string(path: &str) -> Result<CString> {
    CString::new(path).map_err(|_| Error::new(ErrorCode::BadArg, format!("路徑含 NUL：{path:?}")))
}

/// 建立 bind mount（`shadow` 覆蓋 `target`）。
pub fn bind_mount(shadow: &str, target: &str) -> Result<()> {
    bind_mount_with(shadow, target, false)
}

/// 建立 bind mount；`recursive` 為真時加上 `MS_REC`。
pub fn bind_mount_with(shadow: &str, target: &str, recursive: bool) -> Result<()> {
    let shadow = check_shadow(shadow)?;
    let target = check_target(target)?;
    require_global_ns()?;

    if fs::metadata(&shadow).is_err() {
        return Err(Error::new(
            ErrorCode::NodeNotFound,
            format!("影子檔不存在：{shadow}"),
        ));
    }
    let source_c = c_string(&shadow)?;
    let target_c = c_string(&target)?;
    let flags = if recursive {
        libc::MS_BIND | libc::MS_REC
    } else {
        libc::MS_BIND
    };

    // SAFETY: 兩個路徑都是有效的 NUL 結尾字串；filesystemtype 與 data 傳 null 是
    // bind mount 的標準用法（核心會忽略這兩個參數）。
    let rc = unsafe {
        libc::mount(
            source_c.as_ptr(),
            target_c.as_ptr(),
            std::ptr::null(),
            flags,
            std::ptr::null(),
        )
    };
    if rc != 0 {
        return Err(
            Error::io(ErrorCode::Io, &io::Error::last_os_error(), &target)
                .with_detail(serde_json::json!({"shadow": shadow, "target": target})),
        );
    }
    Ok(())
}

/// 卸載指定的掛載點。
///
/// 先 `MNT_DETACH`（lazy），避免有程序仍持有檔案時卡住；失敗再試一般卸載。
/// `EINVAL` 表示「本來就不是掛載點」，視為成功（還原流程需要 idempotent）。
pub fn umount(target: &str) -> Result<()> {
    let target = check_target(target)?;
    let target_c = c_string(&target)?;

    // SAFETY: `target_c` 是有效 C 字串，交由 umount2 解析。
    let rc = unsafe { libc::umount2(target_c.as_ptr(), libc::MNT_DETACH) };
    if rc == 0 {
        return Ok(());
    }
    let first_err = io::Error::last_os_error();
    if first_err.raw_os_error() == Some(libc::EINVAL)
        || first_err.raw_os_error() == Some(libc::ENOENT)
    {
        return Ok(());
    }

    // SAFETY: 同上。
    let rc = unsafe { libc::umount2(target_c.as_ptr(), 0) };
    if rc == 0 {
        return Ok(());
    }
    let second_err = io::Error::last_os_error();
    if second_err.raw_os_error() == Some(libc::EINVAL)
        || second_err.raw_os_error() == Some(libc::ENOENT)
    {
        return Ok(());
    }
    Err(Error::io(ErrorCode::Io, &second_err, &target)
        .with_detail(serde_json::json!({"detach_errno": first_err.raw_os_error()})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::fs_abstraction::MemoryFs;

    const SAMPLE: &str = "\
36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw,errors=continue
123 35 259:5 / /system rw,seclabel,relatime - ext4 /dev/block/dm-1 rw
45 35 0:44 / /mnt/my\\040disk rw,nosuid - tmpfs tmpfs rw
broken line without enough fields
";

    #[test]
    fn parses_mountinfo_and_unescapes_spaces() {
        let mounts = parse_mountinfo(SAMPLE);
        assert_eq!(mounts.len(), 3);
        assert_eq!(mounts[0].target, "/mnt2");
        assert_eq!(mounts[0].fstype, "ext3");
        assert_eq!(mounts[1].target, "/system");
        assert_eq!(mounts[2].target, "/mnt/my disk");
        assert_eq!(mounts[2].fstype, "tmpfs");
    }

    #[test]
    fn detects_mount_points_via_injected_fs() {
        let fs = MemoryFs::new();
        fs.put("/proc/self/mountinfo", SAMPLE);
        assert!(is_mounted_in(&fs, "/system"));
        assert!(is_mounted_in(&fs, "/mnt/my disk"));
        assert!(!is_mounted_in(&fs, "/data"));
    }

    #[test]
    fn bind_mount_rejects_paths_outside_policy() {
        // 驗證順序：先檢查路徑，因此即使沒有 root 也能測。
        assert_eq!(
            bind_mount("/tmp/shadow", "/vendor/etc/thermal.conf")
                .err()
                .map(|e| e.code),
            Some(ErrorCode::BadArg)
        );
        assert_eq!(
            bind_mount(
                "/data/adb/hyper_core_tuner/shadow/thermal.conf",
                "/system/etc/thermal.conf"
            )
            .err()
            .map(|e| e.code),
            Some(ErrorCode::BadArg)
        );
        assert_eq!(
            umount("/data/local/tmp/x").err().map(|e| e.code),
            Some(ErrorCode::BadArg)
        );
    }

    #[test]
    fn namespace_check_does_not_panic() {
        // 這個值依執行環境而不同（容器內通常不是全域 ns），只驗證可安全呼叫。
        let _ = is_global_mount_ns();
        let _ = mount_namespace_id(1);
    }

    #[test]
    fn unescape_handles_backslash_sequences() {
        assert_eq!(unescape_octal("/mnt/a\\040b"), "/mnt/a b");
        assert_eq!(unescape_octal("/mnt/a\\134b"), "/mnt/a\\b");
        assert_eq!(unescape_octal("/mnt/plain"), "/mnt/plain");
    }
}
