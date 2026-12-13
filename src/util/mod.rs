//! 共用工具層：錯誤型別、檔案抽象、時間與單位換算。
//!
//! 這個模組刻意不含任何 sysfs 專屬邏輯（那在 `util::sysfs`，Phase B 第二批），
//! 以便所有邏輯都能用 `MemoryFs` 在 CI 上離線測試（CONTRACT.md §4.3、附錄 A）。
//!
//! 錯誤碼與退出碼的對應是前後端契約（CONTRACT.md §11）：前端拿到 `code` 字串後
//! 查自己的 i18n 字典，因此 [`ErrorCode::as_str`] 的回傳值**不得**任意更動。

use std::fmt;

use serde::Serialize;

pub mod fs_abstraction;
pub mod json;
pub mod mount;
pub mod plan;
pub mod sha256;
pub mod sysfs;
pub mod time;
pub mod units;
pub mod validate;

/// 契約定義的錯誤碼（CONTRACT.md §11）。`as_str` 即對外 JSON 的 `error.code`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// 參數缺失、格式不符或未知選項。
    BadArg,
    /// daemon 未運行，且該指令需要 daemon。
    DaemonDown,
    /// daemon 重複啟動（flock 失敗）。
    AlreadyRunning,
    /// 架構、API 等級或 SoC 不受支援。
    PlatformUnsupported,
    /// 目標節點不存在（屬正常降級情況）。
    NodeNotFound,
    /// 節點存在但無法讀取（權限或 ROM 限制）。
    NodeUnreadable,
    /// 節點不可寫，或核心拒絕寫入。
    NodeUnwritable,
    /// 數值超出合法範圍。
    ValueOutOfRange,
    /// 頻率不在 `scaling_available_frequencies` 內。
    FreqInvalid,
    /// 調速器不在 `scaling_available_governors` 內。
    GovernorInvalid,
    /// 嘗試寫入但尚未建立快照。
    SnapshotRequired,
    /// 快照落盤失敗（空間不足或 I/O 錯誤）。
    SnapshotWrite,
    /// 回滾失敗。
    RollbackFailed,
    /// 交易或長任務正在進行中。
    Busy,
    /// 等待逾時。
    Timeout,
    /// IPC 協議錯誤（非 JSON、未知 cmd、schema 不符）。
    IpcProtocol,
    /// 非 root 或 peer uid 不符。
    IpcUnauthorized,
    /// 匯出目的地不是合法絕對路徑。
    DestInvalid,
    /// 匯出目的地命中黑名單。
    DestForbidden,
    /// 匯出目的地不可寫。
    DestNotWritable,
    /// 檔案已存在且未允許覆寫。
    DestExists,
    /// 剩餘空間不足。
    NoSpace,
    /// 一般 I/O 錯誤。
    Io,
    /// 下載檔案的 SHA-256 不符。
    HashMismatch,
    /// 下載網址不在白名單。
    UrlForbidden,
    /// 找不到 Root 管理器的命令列安裝工具。
    InstallUnsupported,
    /// 下載失敗（網路、HTTP、逾時）。
    DownloadFailed,
    /// 版本降級被拒絕。
    VersionDowngrade,
    /// 違反核心保護規則。
    CoreProtected,
    /// 嘗試停止非溫控服務。
    ServiceProtected,
    /// 安全模式中嘗試寫入。
    SafeMode,
    /// 冷卻鎖定期間嘗試進入旁路。
    CoolingLock,
    /// 未完成風險確認。
    RiskNotAck,
    /// daemon 不在全域 mount namespace。
    NsNotGlobal,
    /// 前台偵測全部失敗。
    ForegroundUnavailable,
    /// 設定檔 schema 無法解析。
    ConfigSchema,
    /// 設定版本遷移失敗。
    MigrationFailed,
    /// 此平台不支援該功能。
    NotSupported,
    /// 其他內部錯誤（含 panic 降級）。
    Internal,
}

impl ErrorCode {
    /// 對外字串（`error.code`），與 CONTRACT.md §11 完全一致。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BadArg => "E_BAD_ARG",
            Self::DaemonDown => "E_DAEMON_DOWN",
            Self::AlreadyRunning => "E_ALREADY_RUNNING",
            Self::PlatformUnsupported => "E_PLATFORM_UNSUPPORTED",
            Self::NodeNotFound => "E_NODE_NOT_FOUND",
            Self::NodeUnreadable => "E_NODE_UNREADABLE",
            Self::NodeUnwritable => "E_NODE_UNWRITABLE",
            Self::ValueOutOfRange => "E_VALUE_OUT_OF_RANGE",
            Self::FreqInvalid => "E_FREQ_INVALID",
            Self::GovernorInvalid => "E_GOVERNOR_INVALID",
            Self::SnapshotRequired => "E_SNAPSHOT_REQUIRED",
            Self::SnapshotWrite => "E_SNAPSHOT_WRITE",
            Self::RollbackFailed => "E_ROLLBACK_FAILED",
            Self::Busy => "E_BUSY",
            Self::Timeout => "E_TIMEOUT",
            Self::IpcProtocol => "E_IPC_PROTOCOL",
            Self::IpcUnauthorized => "E_IPC_UNAUTHORIZED",
            Self::DestInvalid => "E_DEST_INVALID",
            Self::DestForbidden => "E_DEST_FORBIDDEN",
            Self::DestNotWritable => "E_DEST_NOT_WRITABLE",
            Self::DestExists => "E_DEST_EXISTS",
            Self::NoSpace => "E_NO_SPACE",
            Self::Io => "E_IO",
            Self::HashMismatch => "E_HASH_MISMATCH",
            Self::UrlForbidden => "E_URL_FORBIDDEN",
            Self::InstallUnsupported => "E_INSTALL_UNSUPPORTED",
            Self::DownloadFailed => "E_DOWNLOAD_FAILED",
            Self::VersionDowngrade => "E_VERSION_DOWNGRADE",
            Self::CoreProtected => "E_CORE_PROTECTED",
            Self::ServiceProtected => "E_SERVICE_PROTECTED",
            Self::SafeMode => "E_SAFE_MODE",
            Self::CoolingLock => "E_COOLING_LOCK",
            Self::RiskNotAck => "E_RISK_NOT_ACK",
            Self::NsNotGlobal => "E_NS_NOT_GLOBAL",
            Self::ForegroundUnavailable => "E_FOREGROUND_UNAVAILABLE",
            Self::ConfigSchema => "E_CONFIG_SCHEMA",
            Self::MigrationFailed => "E_MIGRATION_FAILED",
            Self::NotSupported => "E_NOT_SUPPORTED",
            Self::Internal => "E_INTERNAL",
        }
    }

    /// CLI 退出碼（CONTRACT.md §6.1）：
    /// 0 成功、1 一般錯誤、2 參數、3 daemon 未運行、4 平台/節點不支援、5 寫入失敗。
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::BadArg
            | Self::ValueOutOfRange
            | Self::FreqInvalid
            | Self::GovernorInvalid
            | Self::DestInvalid
            | Self::UrlForbidden
            | Self::VersionDowngrade
            | Self::CoreProtected
            | Self::ServiceProtected => 2,
            Self::DaemonDown | Self::AlreadyRunning => 3,
            Self::PlatformUnsupported
            | Self::NodeNotFound
            | Self::NodeUnreadable
            | Self::NsNotGlobal
            | Self::ForegroundUnavailable
            | Self::NotSupported => 4,
            Self::NodeUnwritable
            | Self::SnapshotRequired
            | Self::SnapshotWrite
            | Self::RollbackFailed
            | Self::DestForbidden
            | Self::DestNotWritable
            | Self::DestExists
            | Self::NoSpace
            | Self::Io
            | Self::CoolingLock
            | Self::RiskNotAck
            | Self::ConfigSchema
            | Self::MigrationFailed => 5,
            Self::Busy
            | Self::Timeout
            | Self::IpcProtocol
            | Self::IpcUnauthorized
            | Self::HashMismatch
            | Self::InstallUnsupported
            | Self::DownloadFailed
            | Self::SafeMode
            | Self::Internal => 1,
        }
    }
}

impl ErrorCode {
    /// 由對外字串解析（CLI 判斷退出碼、前端容錯用）。
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "E_BAD_ARG" => Self::BadArg,
            "E_DAEMON_DOWN" => Self::DaemonDown,
            "E_ALREADY_RUNNING" => Self::AlreadyRunning,
            "E_PLATFORM_UNSUPPORTED" => Self::PlatformUnsupported,
            "E_NODE_NOT_FOUND" => Self::NodeNotFound,
            "E_NODE_UNREADABLE" => Self::NodeUnreadable,
            "E_NODE_UNWRITABLE" => Self::NodeUnwritable,
            "E_VALUE_OUT_OF_RANGE" => Self::ValueOutOfRange,
            "E_FREQ_INVALID" => Self::FreqInvalid,
            "E_GOVERNOR_INVALID" => Self::GovernorInvalid,
            "E_SNAPSHOT_REQUIRED" => Self::SnapshotRequired,
            "E_SNAPSHOT_WRITE" => Self::SnapshotWrite,
            "E_ROLLBACK_FAILED" => Self::RollbackFailed,
            "E_BUSY" => Self::Busy,
            "E_TIMEOUT" => Self::Timeout,
            "E_IPC_PROTOCOL" => Self::IpcProtocol,
            "E_IPC_UNAUTHORIZED" => Self::IpcUnauthorized,
            "E_DEST_INVALID" => Self::DestInvalid,
            "E_DEST_FORBIDDEN" => Self::DestForbidden,
            "E_DEST_NOT_WRITABLE" => Self::DestNotWritable,
            "E_DEST_EXISTS" => Self::DestExists,
            "E_NO_SPACE" => Self::NoSpace,
            "E_IO" => Self::Io,
            "E_HASH_MISMATCH" => Self::HashMismatch,
            "E_URL_FORBIDDEN" => Self::UrlForbidden,
            "E_INSTALL_UNSUPPORTED" => Self::InstallUnsupported,
            "E_DOWNLOAD_FAILED" => Self::DownloadFailed,
            "E_VERSION_DOWNGRADE" => Self::VersionDowngrade,
            "E_CORE_PROTECTED" => Self::CoreProtected,
            "E_SERVICE_PROTECTED" => Self::ServiceProtected,
            "E_SAFE_MODE" => Self::SafeMode,
            "E_COOLING_LOCK" => Self::CoolingLock,
            "E_RISK_NOT_ACK" => Self::RiskNotAck,
            "E_NS_NOT_GLOBAL" => Self::NsNotGlobal,
            "E_FOREGROUND_UNAVAILABLE" => Self::ForegroundUnavailable,
            "E_CONFIG_SCHEMA" => Self::ConfigSchema,
            "E_MIGRATION_FAILED" => Self::MigrationFailed,
            "E_NOT_SUPPORTED" => Self::NotSupported,
            "E_INTERNAL" => Self::Internal,
            _ => return None,
        })
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 統一錯誤型別：`code` 給程式判斷，`message` 給人看（繁體中文），`detail` 為結構化補充。
///
/// 不實作 `From<io::Error>`：同一個 `io::Error` 在不同呼叫點可能是「節點不存在」
/// 或「權限不足」，一律由呼叫端明確指定錯誤碼，避免誤導使用者。
#[derive(Debug, Clone)]
pub struct Error {
    /// 契約錯誤碼。
    pub code: ErrorCode,
    /// 繁體中文說明（前端在缺少翻譯時會直接顯示）。
    pub message: String,
    /// 結構化細節（可為 `Value::Null`）。
    pub detail: serde_json::Value,
}

impl Error {
    /// 建立錯誤；`detail` 預設為 `null`。
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: serde_json::Value::Null,
        }
    }

    /// 附加結構化細節（例如 `{"path": "...", "errno": 13}`）。
    pub fn with_detail(mut self, detail: serde_json::Value) -> Self {
        self.detail = detail;
        self
    }

    /// 由 `io::Error` 建立錯誤，訊息包含路徑與作業系統原因。
    ///
    /// 刻意要求呼叫端指定 `code`：只有呼叫端知道這個 I/O 動作的語意
    /// （讀節點失敗可能是 `NodeUnreadable`，寫快照失敗則是 `SnapshotWrite`）。
    pub fn io(code: ErrorCode, err: &std::io::Error, path: &str) -> Self {
        Self {
            code,
            message: format!("I/O 失敗（{path}）：{err}"),
            detail: serde_json::json!({
                "path": path,
                "errno": err.raw_os_error(),
            }),
        }
    }

    /// 轉為對外 JSON 的 `error` 物件。
    pub fn body(&self) -> ErrorBody {
        ErrorBody {
            code: self.code.as_str(),
            message: self.message.clone(),
            detail: self.detail.clone(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for Error {}

impl From<&Error> for ErrorBody {
    fn from(err: &Error) -> Self {
        err.body()
    }
}

/// 本專案統一的 `Result`。
pub type Result<T> = std::result::Result<T, Error>;

/// 對外 JSON 回應中的 `error` 物件（CONTRACT.md §7.2）。
///
/// `code` 使用 `&'static str`：序列化結果與 `String` 完全相同，但省去配置，
/// 也避免不小心傳入未定義的字串。
#[derive(Debug, Clone, Serialize)]
pub struct ErrorBody {
    /// 契約錯誤碼字串，例如 `"E_NODE_UNWRITABLE"`。
    pub code: &'static str,
    /// 繁體中文說明。
    pub message: String,
    /// 結構化細節。
    pub detail: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_strings_are_contract_values() {
        assert_eq!(ErrorCode::BadArg.as_str(), "E_BAD_ARG");
        assert_eq!(ErrorCode::NodeUnwritable.as_str(), "E_NODE_UNWRITABLE");
        assert_eq!(
            ErrorCode::ForegroundUnavailable.as_str(),
            "E_FOREGROUND_UNAVAILABLE"
        );
        assert_eq!(ErrorCode::Internal.as_str(), "E_INTERNAL");
    }

    #[test]
    fn exit_codes_follow_contract_table() {
        assert_eq!(ErrorCode::DaemonDown.exit_code(), 3);
        assert_eq!(ErrorCode::NodeNotFound.exit_code(), 4);
        assert_eq!(ErrorCode::NodeUnwritable.exit_code(), 5);
        assert_eq!(ErrorCode::FreqInvalid.exit_code(), 2);
        assert_eq!(ErrorCode::Timeout.exit_code(), 1);
        assert_eq!(ErrorCode::HashMismatch.exit_code(), 1);
    }

    #[test]
    fn error_body_serializes_as_expected() {
        let err = Error::new(ErrorCode::NodeUnwritable, "節點不可寫")
            .with_detail(serde_json::json!({"path": "/sys/x"}));
        let body = err.body();
        assert_eq!(body.code, "E_NODE_UNWRITABLE");
        let text = serde_json::to_string(&body).unwrap_or_default();
        assert!(text.contains("\"code\":\"E_NODE_UNWRITABLE\""));
        assert!(text.contains("\"path\":\"/sys/x\""));
    }
}
