//! 環形日誌、事件環形緩衝與包名雜湊（`logs/`）。
//!
//! 設計重點（CONTRACT.md §13.1）：
//! - 單行格式 `ts_ms LEVEL tag message k=v ...`，`log export` 會用行首時間戳篩選，
//!   因此**訊息中的換行必須被清掉**，否則一則日誌會被拆成多行。
//! - 環形輪替：`tunerd.log` → `.1` → `.2` → …，超過上限就丟最舊的。
//! - 日誌寫入失敗不得讓 daemon 崩潰：所有方法回 `Result`，由呼叫端決定是否忽略。
//! - 匯出可 `--redact-pkg`：同一份匯出內同一包名必須對應同一個短雜湊代號。

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::util::fs_abstraction::Fs;
use crate::util::json;
use crate::util::sha256;
use crate::util::time::{now_ms, parse_lead_ms};
use crate::util::{ErrorCode, Result};

/// 單次讀取日誌檔的上限（與 `log.max_bytes` 上限一致）。
pub const MAX_LOG_BYTES_READ: usize = 2 * 1024 * 1024;

/// 事件環形緩衝的最大筆數。
pub const EVENT_MAX: usize = 256;

/// 日誌等級。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// 錯誤（需要使用者處理）。
    Error = 1,
    /// 警告（功能降級）。
    Warn = 2,
    /// 一般資訊。
    Info = 3,
    /// 除錯（含每次 sysfs 寫入）。
    Debug = 4,
}

impl Level {
    /// 解析 `profile.log.level`。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "error" => Some(Self::Error),
            "warn" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            _ => None,
        }
    }

    /// 對外字串（日誌大寫、設定檔小寫）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }

    /// 在目前等級設定下，`level` 是否應該寫入。
    pub const fn allows(self, level: Level) -> bool {
        (level as u8) <= (self as u8)
    }
}

/// 將值轉為 `key=value`；含空白、引號、等號或反斜線時用雙引號包起來。
fn format_field(key: &str, value: &str) -> String {
    let needs_quote = value.is_empty()
        || value
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\\' || c == '=');
    if !needs_quote {
        return format!("{key}={value}");
    }
    let mut out = String::with_capacity(key.len() + value.len() + 4);
    out.push_str(key);
    out.push_str("=\"");
    for ch in value.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// 把訊息壓成單行（日誌解析依賴「一行一則」）。
fn single_line(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    for ch in message.chars() {
        if ch == '\n' || ch == '\r' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

/// 標籤只允許英數、`_`、`-`，並限制長度，避免破壞欄位對齊。
fn sanitize_tag(tag: &str) -> String {
    let mut out = String::with_capacity(tag.len().min(12));
    for ch in tag.chars().take(12) {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push_str("app");
    }
    out
}

/// 環形日誌寫入器。
pub struct Logger {
    fs: Arc<dyn Fs>,
    path: String,
    level: Level,
    max_bytes: u64,
    rotate: u32,
    bytes: u64,
}

impl Logger {
    /// 開啟（或建立）日誌檔，並讀取目前大小。
    ///
    /// `max_bytes` 會夾在 64 KiB~2 MiB、`rotate` 夾在 1~5（與 `profile.log` 範圍一致）。
    pub fn open(
        fs: Arc<dyn Fs>,
        path: impl Into<String>,
        level: Level,
        max_bytes: u32,
        rotate: u32,
    ) -> Result<Self> {
        let path = path.into();
        let parent = json::parent_dir(&path)?;
        if !fs.exists(&parent) {
            fs.mkdir_all(&parent, 0o700)?;
        }
        let bytes = fs.metadata(&path).map(|meta| meta.size).unwrap_or(0);
        Ok(Self {
            fs,
            path,
            level,
            max_bytes: u64::from(max_bytes.clamp(65_536, 2_097_152)),
            rotate: rotate.clamp(1, 5),
            bytes,
        })
    }

    /// 目前等級。
    pub fn level(&self) -> Level {
        self.level
    }

    /// 更新等級（SIGHUP 重新載入設定時使用）。
    pub fn set_level(&mut self, level: Level) {
        self.level = level;
    }

    /// 目前檔案大小（位元組）。
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// 日誌檔路徑。
    pub fn path(&self) -> &str {
        &self.path
    }

    /// 寫入一則日誌。
    pub fn log(
        &mut self,
        level: Level,
        tag: &str,
        message: &str,
        fields: &[(&str, &str)],
    ) -> Result<()> {
        if !self.level.allows(level) {
            return Ok(());
        }
        let mut line = String::with_capacity(96);
        line.push_str(&now_ms().to_string());
        line.push(' ');
        line.push_str(level.as_str());
        line.push(' ');
        line.push_str(&sanitize_tag(tag));
        line.push(' ');
        line.push_str(&single_line(message));
        for (key, value) in fields {
            line.push(' ');
            line.push_str(&format_field(key, value));
        }
        line.push('\n');

        if self.bytes > 0 && self.bytes + line.len() as u64 > self.max_bytes {
            self.rotate()?;
        }
        self.fs.append(&self.path, line.as_bytes())?;
        self.bytes = self.bytes.saturating_add(line.len() as u64);
        Ok(())
    }

    /// 錯誤。
    pub fn error(&mut self, tag: &str, message: &str) -> Result<()> {
        self.log(Level::Error, tag, message, &[])
    }

    /// 警告。
    pub fn warn(&mut self, tag: &str, message: &str) -> Result<()> {
        self.log(Level::Warn, tag, message, &[])
    }

    /// 資訊。
    pub fn info(&mut self, tag: &str, message: &str) -> Result<()> {
        self.log(Level::Info, tag, message, &[])
    }

    /// 除錯。
    pub fn debug(&mut self, tag: &str, message: &str) -> Result<()> {
        self.log(Level::Debug, tag, message, &[])
    }

    /// 強制輪替：`tunerd.log` → `.1`、`.1` → `.2` …，並建立新的空檔案。
    pub fn rotate(&mut self) -> Result<()> {
        let archive = |index: u32| format!("{}.{index}", self.path);
        let newest = archive(self.rotate);
        if self.fs.exists(&newest) {
            self.fs.remove_file(&newest)?;
        }
        for index in (1..self.rotate).rev() {
            let from = archive(index);
            if self.fs.exists(&from) {
                self.fs.rename(&from, &archive(index + 1))?;
            }
        }
        if self.fs.exists(&self.path) {
            self.fs.rename(&self.path, &archive(1))?;
        }
        self.fs.write(&self.path, b"")?;
        self.bytes = 0;
        Ok(())
    }
}

/// 讀取日誌的最後 `lines` 行（`log tail`）。
pub fn read_tail(fs: &dyn Fs, path: &str, lines: usize) -> Result<Vec<String>> {
    if !fs.exists(path) {
        return Ok(Vec::new());
    }
    let bytes = fs.read_bytes(path, MAX_LOG_BYTES_READ)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut collected: Vec<String> = text.lines().map(str::to_string).collect();
    let keep = lines.min(collected.len());
    Ok(collected.split_off(collected.len() - keep))
}

/// 收集日誌（含輪替檔），可依時間戳篩選；順序為舊 → 新。
pub fn collect_lines(
    fs: &dyn Fs,
    path: &str,
    rotate: u32,
    since_ms: Option<u64>,
) -> Result<Vec<String>> {
    let mut files: Vec<String> = (1..=rotate.max(1))
        .rev()
        .map(|index| format!("{path}.{index}"))
        .collect();
    files.push(path.to_string());

    let mut out = Vec::new();
    for file in files {
        if !fs.exists(&file) {
            continue;
        }
        let bytes = match fs.read_bytes(&file, MAX_LOG_BYTES_READ) {
            Ok(bytes) => bytes,
            Err(err) if err.code == ErrorCode::NodeNotFound => continue,
            Err(err) => return Err(err),
        };
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            if let Some(since) = since_ms {
                match parse_lead_ms(line) {
                    Some(ts) if ts >= since => {}
                    _ => continue,
                }
            }
            out.push(line.to_string());
        }
    }
    Ok(out)
}

// ── 事件環形 ────────────────────────────────────────────────────────────

/// 一筆事件（熔斷、模式切換、旁路進出、更新）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// 時間（ms）。
    pub ts_ms: u64,
    /// 類型，例如 `failsafe_trigger`。
    pub kind: String,
    /// 結構化細節。
    #[serde(default)]
    pub detail: Value,
}

/// `events.json` 的檔案格式。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EventsFile {
    /// 由舊到新。
    pub events: Vec<Event>,
}

/// 事件環形緩衝（最多 [`EVENT_MAX`] 筆）。
pub struct EventLog {
    path: String,
    events: Vec<Event>,
}

impl EventLog {
    /// 載入（不存在時視為空）。
    pub fn load(fs: &dyn Fs, path: &str) -> Result<Self> {
        if !fs.exists(path) {
            return Ok(Self {
                path: path.to_string(),
                events: Vec::new(),
            });
        }
        let file: EventsFile = json::read_json(fs, path)?;
        let mut events = file.events;
        if events.len() > EVENT_MAX {
            let skip = events.len() - EVENT_MAX;
            events.drain(..skip);
        }
        Ok(Self {
            path: path.to_string(),
            events,
        })
    }

    /// 加入一筆事件並立刻落盤。
    pub fn push(&mut self, fs: &dyn Fs, kind: &str, detail: Value) -> Result<()> {
        self.events.push(Event {
            ts_ms: now_ms(),
            kind: kind.to_string(),
            detail,
        });
        if self.events.len() > EVENT_MAX {
            let skip = self.events.len() - EVENT_MAX;
            self.events.drain(..skip);
        }
        self.save(fs)
    }

    /// 最近 `count` 筆（新 → 舊的呼叫端自行反轉）。
    pub fn recent(&self, count: usize) -> &[Event] {
        let start = self.events.len().saturating_sub(count);
        self.events.get(start..).unwrap_or(&[])
    }

    /// 全部事件（舊 → 新）。
    pub fn all(&self) -> &[Event] {
        &self.events
    }

    /// 寫入檔案。
    pub fn save(&self, fs: &dyn Fs) -> Result<()> {
        let file = EventsFile {
            events: self.events.clone(),
        };
        json::write_json_atomic(fs, &self.path, &file)
    }

    /// 事件筆數。
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// 是否沒有事件。
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

// ── 包名雜湊 ────────────────────────────────────────────────────────────

/// 單一包名的固定代號：`pkg#` + SHA-256 前 6 位。
pub fn redact_pkg(pkg: &str) -> String {
    let digest = sha256::hex_digest(pkg.as_bytes());
    format!("pkg#{}", digest.get(..6).unwrap_or("000000"))
}

/// 匯出時的包名代號表：同一份匯出內同一包名對應同一個代號。
#[derive(Debug, Default)]
pub struct Redactor {
    aliases: BTreeMap<String, String>,
}

impl Redactor {
    /// 建立空的代號表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 取得（或建立）包名代號；已是代號者原樣回傳。
    pub fn alias(&mut self, pkg: &str) -> String {
        if pkg.starts_with("pkg#") {
            return pkg.to_string();
        }
        if let Some(existing) = self.aliases.get(pkg) {
            return existing.clone();
        }
        let alias = redact_pkg(pkg);
        self.aliases.insert(pkg.to_string(), alias.clone());
        alias
    }

    /// 將日誌行中的 `pkg=`、`app=`、`fg=` 值換成代號。
    ///
    /// 以空白切分處理，訊息中的中文不會被誤傷；日誌欄位本身也是空白分隔，
    /// 因此不需要完整的 shell 解析。
    pub fn redact_line(&mut self, line: &str) -> String {
        let mut out = String::with_capacity(line.len());
        let mut first = true;
        for token in line.split(' ') {
            if !first {
                out.push(' ');
            }
            first = false;
            let mut replaced = None;
            for key in ["pkg=", "app=", "fg="] {
                if let Some(value) = token.strip_prefix(key) {
                    if !value.is_empty() {
                        replaced = Some(format!("{key}{}", self.alias(value)));
                    }
                    break;
                }
            }
            match replaced {
                Some(text) => out.push_str(&text),
                None => out.push_str(token),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::fs_abstraction::MemoryFs;
    use std::sync::Arc;

    fn memory_fs() -> Arc<MemoryFs> {
        let fs = MemoryFs::new();
        fs.mkdir("/data/adb/hyper_core_tuner/logs");
        Arc::new(fs)
    }

    fn read_log(fs: &MemoryFs, path: &str) -> String {
        match fs.read_to_string(path) {
            Ok(text) => text,
            Err(err) => panic!("讀取日誌失敗：{err}"),
        }
    }

    #[test]
    fn level_filtering_and_format() {
        let fs = memory_fs();
        let dyn_fs: Arc<dyn Fs> = fs.clone();
        let mut logger = match Logger::open(
            Arc::clone(&dyn_fs),
            "/data/adb/hyper_core_tuner/logs/tunerd.log",
            Level::Info,
            65_536,
            3,
        ) {
            Ok(logger) => logger,
            Err(err) => panic!("開啟日誌失敗：{err}"),
        };
        assert!(logger.debug("sysfs", "不應寫入").is_ok());
        assert!(logger.info("daemon", "啟動").is_ok());
        assert!(logger
            .log(
                Level::Warn,
                "thermal",
                "溫度異常",
                &[("zone", "cpu"), ("raw", "0")]
            )
            .is_ok());
        let text = read_log(fs.as_ref(), logger.path());
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(!text.contains("不應寫入"));
        assert!(lines[0].contains("INFO"));
        assert!(lines[0].contains("daemon"));
        assert!(lines[1].contains("WARN"));
        assert!(lines[1].contains("zone=cpu"));
    }

    #[test]
    fn newlines_are_flattened() {
        let fs = memory_fs();
        let dyn_fs: Arc<dyn Fs> = fs.clone();
        let mut logger = match Logger::open(
            Arc::clone(&dyn_fs),
            "/data/adb/hyper_core_tuner/logs/tunerd.log",
            Level::Debug,
            65_536,
            3,
        ) {
            Ok(logger) => logger,
            Err(err) => panic!("{err}"),
        };
        assert!(logger.info("test", "第一行\n第二行").is_ok());
        let text = read_log(fs.as_ref(), logger.path());
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("第一行 第二行"));
    }

    #[test]
    fn rotation_keeps_configured_archives() {
        let fs = memory_fs();
        let dyn_fs: Arc<dyn Fs> = fs.clone();
        let path = "/data/adb/hyper_core_tuner/logs/tunerd.log";
        let mut logger = match Logger::open(Arc::clone(&dyn_fs), path, Level::Info, 65_536, 2) {
            Ok(logger) => logger,
            Err(err) => panic!("{err}"),
        };
        logger.max_bytes = 120;
        for index in 0..40 {
            assert!(logger.info("test", &format!("訊息 {index}")).is_ok());
        }
        assert!(fs.exists(path));
        assert!(fs.exists(&format!("{path}.1")));
        assert!(fs.exists(&format!("{path}.2")));
        assert!(!fs.exists(&format!("{path}.3")));
        let main = fs.metadata(path).map(|m| m.size).unwrap_or(0);
        assert!(main <= 120);
    }

    #[test]
    fn tail_returns_last_lines() {
        let fs = memory_fs();
        let path = "/data/adb/hyper_core_tuner/logs/tunerd.log";
        fs.put(path, "1 a\n2 b\n3 c\n4 d\n");
        let tail = match read_tail(fs.as_ref(), path, 2) {
            Ok(v) => v,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(tail, vec!["3 c".to_string(), "4 d".to_string()]);
        let missing = match read_tail(fs.as_ref(), "/data/none.log", 5) {
            Ok(v) => v,
            Err(err) => panic!("{err}"),
        };
        assert!(missing.is_empty());
    }

    #[test]
    fn collect_lines_filters_by_timestamp() {
        let fs = memory_fs();
        let path = "/data/adb/hyper_core_tuner/logs/tunerd.log";
        fs.put(path, "1765520000000 INFO a\n1765520001000 INFO b\n");
        fs.put(&format!("{path}.1"), "1765519000000 INFO old\n");
        let all = match collect_lines(fs.as_ref(), path, 1, None) {
            Ok(v) => v,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(all.len(), 3);
        assert!(all[0].contains("old"));
        let recent = match collect_lines(fs.as_ref(), path, 1, Some(1_765_520_000_500)) {
            Ok(v) => v,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(recent.len(), 1);
        assert!(recent[0].contains("1765520001000"));
    }

    #[test]
    fn redactor_is_stable_and_safe() {
        let mut redactor = Redactor::new();
        let first = redactor.alias("com.example.game");
        let second = redactor.alias("com.example.game");
        let other = redactor.alias("com.miui.home");
        assert_eq!(first, second);
        assert_ne!(first, other);
        assert!(first.starts_with("pkg#"));
        assert_eq!(first.len(), 10);

        let line = "1765520000123 INFO scene fg=com.example.game 前景切換（中文保留）";
        let redacted = redactor.redact_line(line);
        assert!(redacted.contains(&first));
        assert!(!redacted.contains("com.example.game"));
        assert!(redacted.contains("中文保留"));
        assert_eq!(redactor.alias(&first), first);
    }

    #[test]
    fn event_ring_trims_and_persists() {
        let fs = memory_fs();
        let path = "/data/adb/hyper_core_tuner/logs/events.json";
        let mut log = match EventLog::load(fs.as_ref(), path) {
            Ok(log) => log,
            Err(err) => panic!("{err}"),
        };
        assert!(log.is_empty());
        for index in 0..(EVENT_MAX + 5) {
            assert!(log
                .push(
                    fs.as_ref(),
                    "failsafe_trigger",
                    serde_json::json!({"n": index})
                )
                .is_ok());
        }
        assert_eq!(log.len(), EVENT_MAX);
        let recent = log.recent(3);
        assert_eq!(recent.len(), 3);
        assert_eq!(
            recent[2].detail.get("n").and_then(Value::as_i64),
            Some((EVENT_MAX + 4) as i64)
        );

        let reloaded = match EventLog::load(fs.as_ref(), path) {
            Ok(log) => log,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(reloaded.len(), EVENT_MAX);
    }
}
