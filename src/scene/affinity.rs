//! 執行緒綁核（affinity）。
//!
//! 契約 §4.5 的硬性要求：
//! - **不可**只綁主執行緒：要列舉 `/proc/<pid>/task/*`，依 `comm` 分組；
//! - 系統關鍵進程（`system_server`、`surfaceflinger`、`init`、HAL…）一律禁止；
//! - 新執行緒會持續產生，所以呼叫端在前台期間每 2 秒重掃一次；
//! - 離開應用要還原原 affinity（原 mask 由 `snapshot` 記錄）。
//!
//! 本模組把「找執行緒 → 分組 → 套用」拆成可測試的步驟；真正的系統呼叫只有
//! [`set_affinity`] 與 [`read_affinity_mask`] 兩個。

use crate::config::ThreadRule;
use crate::scene::foreground::pkg_from_cmdline;
use crate::util::fs_abstraction::Fs;
use crate::util::{Error, ErrorCode, Result};

/// 可設定的最大 CPU 編號（Linux `CPU_SETSIZE` = 1024）。
pub const MAX_CPU_SET: u32 = 1024;

/// 被禁止改 affinity 的進程/執行緒名稱（小寫比對）。
pub const PROTECTED_EXACT: [&str; 22] = [
    "init",
    "system_server",
    "surfaceflinger",
    "zygote",
    "zygote64",
    "audioserver",
    "cameraserver",
    "mediaserver",
    "installd",
    "netd",
    "vold",
    "storaged",
    "logd",
    "servicemanager",
    "hwservicemanager",
    "kthreadd",
    "mpdecision",
    "perfd",
    "thermal-engine",
    "mi_thermald",
    "wificond",
    "vendor.thermal-hal",
];

/// 被禁止的前綴（守護執行緒、HAL、binder）。
pub const PROTECTED_PREFIXES: [&str; 10] = [
    "kworker",
    "rcu",
    "migration/",
    "watchdog/",
    "vendor.",
    "android.hardware.",
    "binder:",
    "hwbinder:",
    "thermal",
    "irq/",
];

/// 一個可被綁定的執行緒。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRef {
    /// 進程 pid。
    pub pid: i32,
    /// 執行緒 tid。
    pub tid: i32,
    /// 執行緒名稱（`comm`）。
    pub comm: String,
}

/// 一個執行緒的綁定計畫。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    /// 目標執行緒。
    pub thread: ThreadRef,
    /// 目標 CPU 集合。
    pub cpus: Vec<u32>,
}

/// 是否為受保護的進程/執行緒（禁止改 affinity）。
pub fn is_protected_process(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    if PROTECTED_EXACT.contains(&lower.as_str()) {
        return true;
    }
    PROTECTED_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || lower.contains("@1.")
        || lower.contains("@2.")
}

/// 簡易 glob：`*` 任意長度、`?` 單一字元，大小寫不敏感。
pub fn glob_match(pattern: &str, text: &str) -> bool {
    fn rec(pattern: &[char], text: &[char]) -> bool {
        match pattern.first() {
            None => text.is_empty(),
            Some('*') => rec(&pattern[1..], text) || (!text.is_empty() && rec(pattern, &text[1..])),
            Some('?') => !text.is_empty() && rec(&pattern[1..], &text[1..]),
            Some(expected) => {
                text.first().is_some_and(|actual| actual == expected)
                    && rec(&pattern[1..], &text[1..])
            }
        }
    }
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    rec(&p, &t)
}

/// 執行緒是否命中某條規則。
pub fn match_thread(rule: &ThreadRule, comm: &str) -> bool {
    if rule.pattern.is_empty() {
        return false;
    }
    match rule.match_kind.as_str() {
        "regex" => crate::config::pattern::matches(&rule.pattern, comm),
        _ => glob_match(&rule.pattern, comm),
    }
}

/// 解析 `/proc/<pid>/cmdline` 的包名（去掉 `:process`）。
pub fn pkg_of_process(fs: &dyn Fs, pid: i32) -> Option<String> {
    let text = fs.read_to_string(&format!("/proc/{pid}/cmdline")).ok()?;
    pkg_from_cmdline(&text)
}

/// 收集某包名所有進程的執行緒。
///
/// 受保護的進程直接跳過；`max_procs` / `max_threads` 防止異常程式造成爆量。
pub fn collect_threads(
    fs: &dyn Fs,
    pkg: &str,
    max_procs: usize,
    max_threads: usize,
) -> Vec<ThreadRef> {
    let mut out = Vec::new();
    let mut procs = 0usize;
    let entries = match fs.read_dir("/proc") {
        Ok(entries) => entries,
        Err(_) => return out,
    };
    for entry in entries {
        if !entry.is_dir {
            continue;
        }
        let Ok(pid) = entry.name.parse::<i32>() else {
            continue;
        };
        let Some(process_pkg) = pkg_of_process(fs, pid) else {
            continue;
        };
        if process_pkg != pkg {
            continue;
        }
        if is_protected_process(&process_pkg) {
            continue;
        }
        procs += 1;
        if procs > max_procs {
            break;
        }
        let tasks = match fs.read_dir(&format!("/proc/{pid}/task")) {
            Ok(tasks) => tasks,
            Err(_) => continue,
        };
        for task in tasks {
            let Ok(tid) = task.name.parse::<i32>() else {
                continue;
            };
            let comm = fs
                .read_to_string(&format!("/proc/{pid}/task/{tid}/comm"))
                .map(|text| text.trim().to_string())
                .unwrap_or_default();
            if is_protected_process(&comm) {
                continue;
            }
            out.push(ThreadRef { pid, tid, comm });
            if out.len() >= max_threads {
                return out;
            }
        }
    }
    out
}

/// 依規則分組：**first-match-wins**。
pub fn plan_assignments(threads: &[ThreadRef], rules: &[ThreadRule]) -> Vec<Assignment> {
    let mut out = Vec::new();
    for thread in threads {
        for rule in rules {
            if match_thread(rule, &thread.comm) && !rule.cpus.is_empty() {
                out.push(Assignment {
                    thread: thread.clone(),
                    cpus: rule.cpus.clone(),
                });
                break;
            }
        }
    }
    out
}

/// 把 CPU 清單轉成核心的 bitset 寫法（arm64 小端）。
fn build_cpu_mask(cpus: &[u32]) -> Result<libc::cpu_set_t> {
    if cpus.is_empty() {
        return Err(Error::new(ErrorCode::BadArg, "CPU 集合不得為空"));
    }
    // SAFETY: cpu_set_t 是 POD，全零是合法的空集合。
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::cpu_set_t>();
    let base = &mut set as *mut libc::cpu_set_t as *mut u8;
    for cpu in cpus {
        if *cpu >= MAX_CPU_SET {
            return Err(Error::new(
                ErrorCode::ValueOutOfRange,
                format!("CPU 編號必須小於 {MAX_CPU_SET}：{cpu}"),
            ));
        }
        let index = (*cpu / 8) as usize;
        if index >= size {
            return Err(Error::new(
                ErrorCode::ValueOutOfRange,
                format!("CPU {cpu} 超出 cpu_set_t 範圍"),
            ));
        }
        // SAFETY: index 已確認在緩衝區內；bit 對應核心的 CPU_SET 語意。
        unsafe {
            *base.add(index) |= 1u8 << (*cpu % 8);
        }
    }
    Ok(set)
}

/// 設定某執行緒的 affinity。
pub fn set_affinity(tid: i32, cpus: &[u32]) -> Result<()> {
    let set = build_cpu_mask(cpus)?;
    // SAFETY: set 是有效的 cpu_set_t，長度與核心期望一致。
    let rc = unsafe {
        libc::sched_setaffinity(
            tid,
            std::mem::size_of::<libc::cpu_set_t>(),
            &set as *const libc::cpu_set_t,
        )
    };
    if rc != 0 {
        return Err(Error::io(
            ErrorCode::Io,
            &std::io::Error::last_os_error(),
            &format!("sched_setaffinity(tid={tid})"),
        ));
    }
    Ok(())
}

/// 讀取某執行緒目前的 affinity mask（前 64 顆 CPU）。
pub fn read_affinity_mask(tid: i32) -> Result<u64> {
    // SAFETY: cpu_set_t 是 POD，全零初始化合法。
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: set 有效、長度正確。
    let rc = unsafe {
        libc::sched_getaffinity(
            tid,
            std::mem::size_of::<libc::cpu_set_t>(),
            &mut set as *mut libc::cpu_set_t,
        )
    };
    if rc != 0 {
        return Err(Error::io(
            ErrorCode::Io,
            &std::io::Error::last_os_error(),
            &format!("sched_getaffinity(tid={tid})"),
        ));
    }
    let base = &set as *const libc::cpu_set_t as *const u8;
    let mut mask = 0u64;
    for cpu in 0..64usize {
        // SAFETY: cpu/8 < 8 < size_of::<cpu_set_t>()。
        let byte = unsafe { *base.add(cpu / 8) };
        if byte & (1u8 << (cpu % 8)) != 0 {
            mask |= 1u64 << cpu;
        }
    }
    Ok(mask)
}

/// 把十六進位 mask 轉回 CPU 清單（還原 affinity 用）。
pub fn cpus_from_mask(mask: u64) -> Vec<u32> {
    (0..64u32).filter(|cpu| mask & (1u64 << cpu) != 0).collect()
}

/// 把 mask 轉成十六進位字串（`snapshot` 的 `orig_mask` 格式）。
pub fn mask_to_hex(mask: u64) -> String {
    format!("{mask:x}")
}

/// 套用一批計畫；回傳成功數量。
///
/// 單一執行緒失敗（例如剛結束）不會中止其他執行緒，但會回報最後一個錯誤。
pub fn apply_assignments(assignments: &[Assignment]) -> Result<usize> {
    let mut applied = 0usize;
    let mut first_error: Option<Error> = None;
    for assignment in assignments {
        match set_affinity(assignment.thread.tid, &assignment.cpus) {
            Ok(()) => applied += 1,
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
    }
    if applied == 0 && !assignments.is_empty() {
        if let Some(err) = first_error {
            return Err(err);
        }
    }
    Ok(applied)
}

/// 建立 `sched_setaffinity` 的前置準備資料（給 daemon 記錄 snapshot 用）。
pub fn snapshot_masks(assignments: &[Assignment]) -> Vec<(i32, String)> {
    assignments
        .iter()
        .filter_map(|assignment| {
            read_affinity_mask(assignment.thread.tid)
                .ok()
                .map(|mask| (assignment.thread.tid, mask_to_hex(mask)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::fs_abstraction::MemoryFs;

    fn fs_with_game() -> MemoryFs {
        let fs = MemoryFs::new();
        fs.mkdir("/proc/1234");
        fs.put("/proc/1234/cmdline", "com.example.game\u{0}");
        fs.mkdir("/proc/1234/task/1234");
        fs.put("/proc/1234/task/1234/comm", "main\n");
        fs.mkdir("/proc/1234/task/1300");
        fs.put("/proc/1234/task/1300/comm", "RenderThread\n");
        fs.mkdir("/proc/1234/task/1301");
        fs.put("/proc/1234/task/1301/comm", "UnityGfxDeviceW\n");
        fs.mkdir("/proc/1234/task/1302");
        fs.put("/proc/1234/task/1302/comm", "binder:1234_2\n");

        fs.mkdir("/proc/1");
        fs.put("/proc/1/cmdline", "init\u{0}");
        fs.mkdir("/proc/1/task/1");
        fs.put("/proc/1/task/1/comm", "init\n");

        fs.mkdir("/proc/999");
        fs.put("/proc/999/cmdline", "com.other.app\u{0}");
        fs.mkdir("/proc/999/task/999");
        fs.put("/proc/999/task/999/comm", "main\n");
        fs
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("RenderThread", "RenderThread"));
        assert!(glob_match("render*", "RenderThread"));
        assert!(glob_match("UnityGfxDevice*", "UnityGfxDeviceW"));
        assert!(glob_match("Thread-?", "Thread-7"));
        assert!(!glob_match("Thread-?", "Thread-77"));
        assert!(!glob_match("mali-*", "RenderThread"));
    }

    #[test]
    fn protected_names() {
        assert!(is_protected_process("system_server"));
        assert!(is_protected_process("surfaceflinger"));
        assert!(is_protected_process("vendor.qti.hardware"));
        assert!(is_protected_process("android.hardware.audio@2.0"));
        assert!(is_protected_process("binder:1234_2"));
        assert!(is_protected_process("kworker/u8:1"));
        assert!(!is_protected_process("RenderThread"));
        assert!(!is_protected_process("com.example.game"));
        assert!(is_protected_process(""));
    }

    #[test]
    fn collects_only_target_package_threads() {
        let fs = fs_with_game();
        let threads = collect_threads(&fs, "com.example.game", 8, 128);
        let names: Vec<&str> = threads.iter().map(|thread| thread.comm.as_str()).collect();
        assert!(names.contains(&"RenderThread"));
        assert!(names.contains(&"UnityGfxDeviceW"));
        assert!(names.contains(&"main"));
        assert!(!names.contains(&"binder:1234_2"));
        assert!(threads.iter().all(|thread| thread.pid == 1234));
    }

    #[test]
    fn plans_first_match_wins() {
        let rules = vec![
            ThreadRule {
                match_kind: "glob".to_string(),
                pattern: "RenderThread".to_string(),
                cpus: vec![4, 5, 6],
            },
            ThreadRule {
                match_kind: "glob".to_string(),
                pattern: "Render*".to_string(),
                cpus: vec![7],
            },
            ThreadRule {
                match_kind: "glob".to_string(),
                pattern: "UnityGfxDevice*".to_string(),
                cpus: vec![7],
            },
        ];
        let threads = vec![
            ThreadRef {
                pid: 1,
                tid: 2,
                comm: "RenderThread".to_string(),
            },
            ThreadRef {
                pid: 1,
                tid: 3,
                comm: "UnityGfxDeviceW".to_string(),
            },
            ThreadRef {
                pid: 1,
                tid: 4,
                comm: "GameThread".to_string(),
            },
        ];
        let assignments = plan_assignments(&threads, &rules);
        assert_eq!(assignments.len(), 2);
        assert_eq!(assignments[0].cpus, vec![4, 5, 6]);
        assert_eq!(assignments[1].cpus, vec![7]);
    }

    #[test]
    fn regex_rules_are_supported() {
        let rule = ThreadRule {
            match_kind: "regex".to_string(),
            pattern: "(?i)^unity".to_string(),
            cpus: vec![4],
        };
        assert!(match_thread(&rule, "UnityMain"));
        assert!(!match_thread(&rule, "RenderThread"));
    }

    #[test]
    fn cpu_mask_rejects_invalid_and_formats_hex() {
        assert!(build_cpu_mask(&[0, 1, 2]).is_ok());
        assert_eq!(
            build_cpu_mask(&[]).err().map(|err| err.code),
            Some(ErrorCode::BadArg)
        );
        assert_eq!(
            build_cpu_mask(&[2048]).err().map(|err| err.code),
            Some(ErrorCode::ValueOutOfRange)
        );
        assert_eq!(mask_to_hex(0b1110), "e");
    }
}
