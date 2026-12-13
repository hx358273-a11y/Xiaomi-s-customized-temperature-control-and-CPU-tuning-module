//! 前台應用偵測。
//!
//! 契約 §4.5：**禁止以輪詢 `dumpsys` 作為主要手段**（每次 fork+exec 都是成本）。
//! 首選是讀 `/dev/cpuset/top-app/cgroup.procs`（或 cgroup v2 對應路徑）取得
//! 前台進程 pid，再讀 `/proc/<pid>/cmdline` 得到包名；只有在 cpuset 完全不可用時，
//! 才由呼叫端以 [`DumpsysRunner`] 降級，且必須限速（≥ 2 秒）。
//!
//! 本模組只負責「取得包名」，防抖與切換由 `scene::SceneState` 決定。

use crate::platform::Platform;
use crate::telemetry::ForegroundInfo;
use crate::util::fs_abstraction::Fs;
use crate::util::sysfs;
use crate::util::{Error, ErrorCode, Result};

/// 由 `/proc/<pid>/cmdline` 取出包名（去除 `:process` 後綴）。
pub fn pkg_from_cmdline(cmdline: &str) -> Option<String> {
    let first = cmdline.split('\u{0}').next()?.trim();
    if first.is_empty() {
        return None;
    }
    let pkg = first.split(':').next()?.trim();
    if pkg.is_empty() {
        None
    } else {
        Some(pkg.to_string())
    }
}

/// 解析 `dumpsys window` 的 `mCurrentFocus` 行，取得包名。
///
/// 常見格式：
/// `mCurrentFocus=Window{1a2b3c u0 com.miui.home/com.miui.home.launcher.Launcher}`
/// `mFocusedApp=ActivityRecord{... u0 com.example.game/.MainActivity ...}`
pub fn parse_focus(line: &str) -> Option<String> {
    let marker = line.find("u0 ")?;
    let rest = &line[marker + 3..];
    let end = rest.find(|ch: char| ch == '/' || ch == '}' || ch.is_whitespace())?;
    let pkg = rest.get(..end)?.trim();
    if pkg.is_empty() || pkg.contains('{') || pkg.contains('=') {
        return None;
    }
    Some(pkg.to_string())
}

/// 降級用的 `dumpsys` 介面（可注入測試；正式環境見 [`SystemDumpsys`]）。
pub trait DumpsysRunner {
    /// 回傳 `dumpsys window` 中與焦點有關的行。
    fn current_focus_lines(&mut self) -> Result<Vec<String>>;
}

/// 透過子進程執行 `dumpsys window`。
///
/// 注意：這只能在 worker 或已限速的路徑呼叫（契約 §4.5：至少間隔 2 秒）。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDumpsys;

impl DumpsysRunner for SystemDumpsys {
    fn current_focus_lines(&mut self) -> Result<Vec<String>> {
        let output = std::process::Command::new("dumpsys")
            .arg("window")
            .output()
            .map_err(|err| Error::io(ErrorCode::Io, &err, "dumpsys window"))?;
        if !output.status.success() {
            return Err(Error::new(
                ErrorCode::Io,
                format!("dumpsys window 失敗（{:?}）", output.status.code()),
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(text
            .lines()
            .filter(|line| line.contains("mCurrentFocus") || line.contains("mFocusedApp"))
            .map(str::to_string)
            .collect())
    }
}

/// 從 cpuset 取得前台進程的 pid。
pub fn foreground_pid(fs: &dyn Fs, platform: &Platform) -> Option<i32> {
    for path in [&platform.cpuset.top_app, &platform.cpuset.foreground]
        .into_iter()
        .flatten()
    {
        if let Ok(text) = sysfs::read_tokens(fs, path) {
            if let Some(pid) = text.first().and_then(|token| token.parse::<i32>().ok()) {
                if pid > 0 {
                    return Some(pid);
                }
            }
        }
    }
    None
}

/// 讀取 `/proc/<pid>/cmdline` 並解析包名。
pub fn pkg_of_pid(fs: &dyn Fs, pid: i32) -> Option<String> {
    let path = format!("/proc/{pid}/cmdline");
    let text = fs.read_to_string(&path).ok()?;
    pkg_from_cmdline(&text)
}

/// 主要偵測：cpuset → `/proc/<pid>/cmdline`。
///
/// cpuset 不可用時回 `None`（呼叫端可降級）。
pub fn detect(fs: &dyn Fs, platform: &Platform) -> Option<ForegroundInfo> {
    let pid = foreground_pid(fs, platform)?;
    let pkg = pkg_of_pid(fs, pid)?;
    Some(ForegroundInfo { pkg, pid })
}

/// 交叉驗證：讀 `oom_score_adj`（0 代表前台候選）。
pub fn oom_score_adj(fs: &dyn Fs, pid: i32) -> Option<i32> {
    let text = fs.read_to_string(&format!("/proc/{pid}/status")).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("oom_score_adj:") {
            return rest.trim().parse::<i32>().ok();
        }
    }
    None
}

/// 降級偵測：解析 `dumpsys` 的焦點行。
pub fn detect_via_dumpsys(runner: &mut dyn DumpsysRunner) -> Option<ForegroundInfo> {
    let lines = runner.current_focus_lines().ok()?;
    let pkg = lines.iter().find_map(|line| parse_focus(line))?;
    Some(ForegroundInfo { pkg, pid: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{
        CpusetPaths, NoGpu, Platform, PlatformKind, ScreenKind, ScreenSource, SocInfo,
        ThermalMessage,
    };
    use crate::util::fs_abstraction::MemoryFs;

    fn platform(top_app: Option<&str>) -> Platform {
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
            cpuset: CpusetPaths {
                top_app: top_app.map(str::to_string),
                foreground: None,
                version: 1,
            },
        }
    }

    #[test]
    fn cmdline_parsing_strips_process_suffix() {
        assert_eq!(
            pkg_from_cmdline("com.example.game\u{0}--flag"),
            Some("com.example.game".to_string())
        );
        assert_eq!(
            pkg_from_cmdline("com.example.game:remote\u{0}"),
            Some("com.example.game".to_string())
        );
        assert_eq!(pkg_from_cmdline(""), None);
        assert_eq!(pkg_from_cmdline("\u{0}"), None);
    }

    #[test]
    fn detects_from_cpuset() {
        let fs = MemoryFs::new();
        fs.mkdir("/dev/cpuset/top-app");
        fs.put("/dev/cpuset/top-app/cgroup.procs", "1234\n5678\n");
        fs.mkdir("/proc/1234");
        fs.put("/proc/1234/cmdline", "com.miui.home\u{0}");
        let platform = platform(Some("/dev/cpuset/top-app/cgroup.procs"));
        let info = match detect(&fs, &platform) {
            Some(info) => info,
            None => panic!("應偵測到前台"),
        };
        assert_eq!(info.pkg, "com.miui.home");
        assert_eq!(info.pid, 1234);
    }

    #[test]
    fn missing_nodes_return_none() {
        let fs = MemoryFs::new();
        let platform = platform(None);
        assert!(detect(&fs, &platform).is_none());
        assert!(foreground_pid(&fs, &platform).is_none());
        assert!(pkg_of_pid(&fs, 42).is_none());
        assert!(oom_score_adj(&fs, 42).is_none());
    }

    #[test]
    fn parse_focus_handles_common_formats() {
        assert_eq!(
            parse_focus("  mCurrentFocus=Window{1a2b3c u0 com.miui.home/com.miui.home.Launcher}"),
            Some("com.miui.home".to_string())
        );
        assert_eq!(
            parse_focus("  mFocusedApp=ActivityRecord{abc u0 com.example.game/.Main t123}"),
            Some("com.example.game".to_string())
        );
        assert_eq!(parse_focus("mCurrentFocus=null"), None);
        assert_eq!(parse_focus("沒有焦點資訊"), None);
    }

    struct FakeDumpsys(Vec<String>);

    impl DumpsysRunner for FakeDumpsys {
        fn current_focus_lines(&mut self) -> Result<Vec<String>> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn dumpsys_fallback_parses_focus() {
        let mut runner = FakeDumpsys(vec![
            "mCurrentFocus=Window{1 u0 com.example.game/com.example.game.Main}".to_string(),
        ]);
        let info = match detect_via_dumpsys(&mut runner) {
            Some(info) => info,
            None => panic!("應解析出包名"),
        };
        assert_eq!(info.pkg, "com.example.game");
        assert_eq!(info.pid, 0);
    }

    #[test]
    fn oom_score_adj_is_read_from_status() {
        let fs = MemoryFs::new();
        fs.mkdir("/proc/99");
        fs.put(
            "/proc/99/status",
            "Name:\tgame\nOomScoreAdj:\t0\noom_score_adj: 0\n",
        );
        assert_eq!(oom_score_adj(&fs, 99), Some(0));
    }
}
