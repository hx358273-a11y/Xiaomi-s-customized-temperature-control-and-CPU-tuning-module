//! IPC：Unix domain socket 上的 NDJSON 請求/回應（CONTRACT.md §7）。
//!
//! 設計取捨：
//! - **一行一請求、一行一回應**：不需要長度前綴，`socat`/`nc` 也能手動除錯。
//! - **一連線一請求**：CLI 每次呼叫就開一條連線，狀態輪詢 1 次/秒的開銷可忽略；
//!   省掉 pipeline 與亂序回應的複雜度（daemon 是單執行緒主迴圈）。
//! - **SO_PEERCRED 驗 uid 0**：socket 權限 0600 只是第一道門；即使權限被改，
//!   非 root 也必須被拒絕。
//! - 所有長度上限都在這裡檢查，避免惡意客戶端把 daemon 記憶體吃光。

use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::util::json;
use crate::util::time::now_ms;
use crate::util::{Error, ErrorCode, Result};

/// 對外 schema 版本。
pub const IPC_SCHEMA_VERSION: u32 = 2;
/// 單一請求上限（bytes）。
pub const MAX_REQUEST_BYTES: usize = 256 * 1024;
/// 單一回應上限（bytes）。
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// 契約 §6.2 定義的指令（`help` 為 CLI 專用，仍列在此以保持一致）。
pub const KNOWN_COMMANDS: [&str; 21] = [
    "status",
    "probe",
    "apply-config",
    "set-temp-mode",
    "lock-cpu",
    "lock-gpu",
    "set-core-online",
    "profile",
    "app-rule",
    "thermal-curve",
    "failsafe",
    "log",
    "fs-list",
    "fs-mkdir",
    "update",
    "reset-all",
    "dry-run",
    "safe-mode",
    "apply-plan",
    "version",
    "help",
];

/// 請求物件。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Request {
    /// 請求識別（目前不參與配對，保留給未來 pipeline）。
    #[serde(default)]
    pub id: String,
    /// 指令名稱。
    pub cmd: String,
    /// 指令參數。
    #[serde(default)]
    pub args: Value,
    /// 客戶端 schema 版本。
    #[serde(default = "default_schema")]
    pub schema_version: u32,
}

fn default_schema() -> u32 {
    IPC_SCHEMA_VERSION
}

/// 回應中的錯誤物件（與 `util::ErrorBody` 同形狀，但可反序列化給 CLI 判斷）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireError {
    /// 錯誤碼字串。
    pub code: String,
    /// 繁體中文說明。
    pub message: String,
    /// 結構化細節。
    #[serde(default)]
    pub detail: Value,
}

impl From<&Error> for WireError {
    fn from(err: &Error) -> Self {
        Self {
            code: err.code.as_str().to_string(),
            message: err.message.clone(),
            detail: err.detail.clone(),
        }
    }
}

/// 回應物件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// 是否成功。
    pub ok: bool,
    /// schema 版本。
    pub schema_version: u32,
    /// 回應時間（ms）。
    pub ts_ms: u64,
    /// 成功時的資料。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// 失敗時的錯誤。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<WireError>,
}

impl Response {
    /// 成功回應。
    pub fn success(data: Value) -> Self {
        Self {
            ok: true,
            schema_version: IPC_SCHEMA_VERSION,
            ts_ms: now_ms(),
            data: Some(data),
            error: None,
        }
    }

    /// 失敗回應（由 [`Error`] 轉換）。
    pub fn failure(err: &Error) -> Self {
        Self {
            ok: false,
            schema_version: IPC_SCHEMA_VERSION,
            ts_ms: now_ms(),
            data: None,
            error: Some(WireError::from(err)),
        }
    }

    /// 直接由錯誤碼與訊息建立失敗回應。
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::failure(&Error::new(code, message))
    }

    /// 序列化為單行（含結尾換行），並檢查大小上限。
    pub fn to_line(&self) -> Result<Vec<u8>> {
        let mut text = serde_json::to_string(self)
            .map_err(|err| Error::new(ErrorCode::Internal, format!("回應序列化失敗：{err}")))?;
        if text.len() + 1 > MAX_RESPONSE_BYTES {
            return Err(Error::new(
                ErrorCode::Internal,
                format!("回應超過 {MAX_RESPONSE_BYTES} 位元組上限"),
            ));
        }
        text.push('\n');
        Ok(text.into_bytes())
    }
}

/// 指令是否在契約清單內。
pub fn is_known_command(cmd: &str) -> bool {
    KNOWN_COMMANDS.contains(&cmd)
}

/// 是否屬於長任務（應移交工作執行緒）。
///
/// `log export`、`update download`、`probe --deep` 都可能花數秒到數十秒，
/// 不可在主迴圈同步執行（會延遲 failsafe 的 500ms 取樣）。
pub fn is_long_task(request: &Request) -> bool {
    match request.cmd.as_str() {
        "log" => request.args.get("sub").and_then(Value::as_str) == Some("export"),
        "update" => matches!(
            request.args.get("sub").and_then(Value::as_str),
            Some("download") | Some("check")
        ),
        "probe" => request
            .args
            .get("deep")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        _ => false,
    }
}

/// 解析一行請求並校驗。
pub fn parse_request(bytes: &[u8]) -> Result<Request> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(Error::new(
            ErrorCode::IpcProtocol,
            format!("請求超過 {MAX_REQUEST_BYTES} 位元組"),
        ));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Error::new(ErrorCode::IpcProtocol, "請求不是合法 UTF-8"))?
        .trim();
    if text.is_empty() {
        return Err(Error::new(ErrorCode::IpcProtocol, "空請求"));
    }
    let request: Request = serde_json::from_str(text)
        .map_err(|err| Error::new(ErrorCode::IpcProtocol, format!("請求解析失敗：{err}")))?;
    validate_request(&request)?;
    Ok(request)
}

/// 校驗 schema 版本、指令名稱與 id 長度。
pub fn validate_request(request: &Request) -> Result<()> {
    if request.schema_version != IPC_SCHEMA_VERSION {
        return Err(Error::new(
            ErrorCode::IpcProtocol,
            format!(
                "schema_version 必須是 {IPC_SCHEMA_VERSION}，收到 {}",
                request.schema_version
            ),
        ));
    }
    if !is_known_command(&request.cmd) {
        return Err(Error::new(
            ErrorCode::IpcProtocol,
            format!("未知指令：{}", request.cmd),
        ));
    }
    if request.id.len() > 64 {
        return Err(Error::new(ErrorCode::IpcProtocol, "請求 id 過長"));
    }
    if !request.args.is_null() && !request.args.is_object() {
        return Err(Error::new(ErrorCode::BadArg, "args 必須是 JSON 物件"));
    }
    Ok(())
}

/// 產生請求 id（pid + 單調計數 + 時間），不需要 rand crate。
pub fn make_request_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}-{}-{}", std::process::id(), seq, now_ms())
}

/// 取得 socket 對端 uid（Linux/Android 的 `SO_PEERCRED`）。
pub fn peer_uid(stream: &UnixStream) -> Result<u32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` 是有效的可寫記憶體、`len` 為其大小；fd 由呼叫端持有。
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(Error::io(
            ErrorCode::IpcUnauthorized,
            &std::io::Error::last_os_error(),
            "SO_PEERCRED",
        ));
    }
    Ok(cred.uid)
}

/// 已接受的連線。
pub struct Connection {
    stream: UnixStream,
}

impl Connection {
    /// 對端 uid。
    pub fn peer_uid(&self) -> Result<u32> {
        peer_uid(&self.stream)
    }

    /// 讀取一行請求（最多 [`MAX_REQUEST_BYTES`]）。
    ///
    /// 會設定讀取逾時；逾期回 [`ErrorCode::Timeout`]。
    pub fn read_request(&mut self, timeout: Duration) -> Result<Request> {
        self.stream
            .set_read_timeout(Some(timeout))
            .map_err(|err| Error::io(ErrorCode::Io, &err, "set_read_timeout"))?;
        let mut buffer: Vec<u8> = Vec::with_capacity(512);
        let mut chunk = [0u8; 1024];
        loop {
            let read = self.stream.read(&mut chunk).map_err(|err| {
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut {
                    Error::new(ErrorCode::Timeout, "等待請求逾時")
                } else {
                    Error::io(ErrorCode::Io, &err, "ipc read")
                }
            })?;
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
            if buffer.len() > MAX_REQUEST_BYTES {
                return Err(Error::new(
                    ErrorCode::IpcProtocol,
                    format!("請求超過 {MAX_REQUEST_BYTES} 位元組"),
                ));
            }
            if buffer.contains(&b'\n') {
                break;
            }
        }
        parse_request(&buffer)
    }

    /// 寫出一行回應。
    pub fn write_response(&mut self, response: &Response) -> Result<()> {
        let bytes = response.to_line()?;
        self.stream
            .write_all(&bytes)
            .map_err(|err| Error::io(ErrorCode::Io, &err, "ipc write"))?;
        self.stream
            .flush()
            .map_err(|err| Error::io(ErrorCode::Io, &err, "ipc flush"))
    }
}

/// 監聽器。
pub struct Listener {
    inner: UnixListener,
    path: String,
}

impl Listener {
    /// 綁定 socket 並設為非阻塞 + 權限 0600。
    ///
    /// 既有的 socket 檔案會被移除（單例鎖保證不會有第二個 daemon 在用）；
    /// 但若同一路徑被一般檔案佔用，會拒絕覆蓋（避免刪錯東西）。
    pub fn bind(path: &str) -> Result<Self> {
        let parent = json::parent_dir(path)?;
        std::fs::create_dir_all(&parent).map_err(|err| Error::io(ErrorCode::Io, &err, &parent))?;
        if let Ok(metadata) = std::fs::symlink_metadata(path) {
            if metadata.file_type().is_socket() {
                std::fs::remove_file(path).map_err(|err| Error::io(ErrorCode::Io, &err, path))?;
            } else {
                return Err(Error::new(
                    ErrorCode::BadArg,
                    format!("socket 路徑已被非 socket 檔案佔用：{path}"),
                ));
            }
        }
        let inner = UnixListener::bind(path).map_err(|err| Error::io(ErrorCode::Io, &err, path))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|err| Error::io(ErrorCode::Io, &err, path))?;
        inner
            .set_nonblocking(true)
            .map_err(|err| Error::io(ErrorCode::Io, &err, path))?;
        Ok(Self {
            inner,
            path: path.to_string(),
        })
    }

    /// 原始 fd（主迴圈 `poll` 用）。
    pub fn raw_fd(&self) -> std::os::fd::RawFd {
        self.inner.as_raw_fd()
    }

    /// socket 路徑。
    pub fn path(&self) -> &str {
        &self.path
    }

    /// 嘗試接受一條連線（非阻塞）。
    pub fn accept(&self) -> Result<Option<Connection>> {
        match self.inner.accept() {
            Ok((stream, _addr)) => {
                let _ = stream.set_nonblocking(false);
                Ok(Some(Connection { stream }))
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(Error::io(ErrorCode::Io, &err, "accept")),
        }
    }

    /// 關閉並移除 socket 檔案（優雅退出時使用）。
    pub fn cleanup(self) {
        let path = self.path;
        drop(self.inner);
        let _ = std::fs::remove_file(path);
    }
}

/// 處理一條連線：驗證 uid → 讀請求 → 交給 handler → 寫回應。
///
/// 不論成功失敗都會嘗試送出一個 JSON 回應（除非連線已斷）。
pub fn serve_one<F>(mut conn: Connection, handler: &mut F) -> Result<()>
where
    F: FnMut(&Request) -> Response,
{
    if conn.peer_uid()? != 0 {
        let response = Response::error(ErrorCode::IpcUnauthorized, "只允許 root 存取 IPC");
        let _ = conn.write_response(&response);
        return Err(Error::new(ErrorCode::IpcUnauthorized, "非 root 連線"));
    }
    let request = match conn.read_request(Duration::from_secs(3)) {
        Ok(request) => request,
        Err(err) => {
            let _ = conn.write_response(&Response::failure(&err));
            return Err(err);
        }
    };
    let response = handler(&request);
    conn.write_response(&response)
}

/// CLI 端：送出一個請求並等待回應。
pub fn call(socket_path: &str, cmd: &str, args: Value, timeout: Duration) -> Result<Response> {
    let mut stream = UnixStream::connect(socket_path).map_err(|err| {
        if err.kind() == ErrorKind::NotFound || err.kind() == ErrorKind::ConnectionRefused {
            Error::new(ErrorCode::DaemonDown, "守護進程未運行")
        } else {
            Error::io(ErrorCode::Io, &err, socket_path)
        }
    })?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|err| Error::io(ErrorCode::Io, &err, socket_path))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|err| Error::io(ErrorCode::Io, &err, socket_path))?;

    let request = Request {
        id: make_request_id(),
        cmd: cmd.to_string(),
        args,
        schema_version: IPC_SCHEMA_VERSION,
    };
    let mut line = serde_json::to_vec(&request)
        .map_err(|err| Error::new(ErrorCode::Internal, format!("請求序列化失敗：{err}")))?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .map_err(|err| Error::io(ErrorCode::Io, &err, socket_path))?;
    stream
        .flush()
        .map_err(|err| Error::io(ErrorCode::Io, &err, socket_path))?;

    let mut buffer: Vec<u8> = Vec::with_capacity(512);
    let mut chunk = [0u8; 4096];
    loop {
        let read = stream.read(&mut chunk).map_err(|err| {
            if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut {
                Error::new(ErrorCode::Timeout, "等待回應逾時")
            } else {
                Error::io(ErrorCode::Io, &err, socket_path)
            }
        })?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_RESPONSE_BYTES {
            return Err(Error::new(
                ErrorCode::IpcProtocol,
                "回應超過上限".to_string(),
            ));
        }
        if buffer.contains(&b'\n') {
            break;
        }
    }
    if buffer.is_empty() {
        return Err(Error::new(ErrorCode::IpcProtocol, "daemon 未回應任何資料"));
    }
    let response: Response = serde_json::from_slice(&buffer)
        .map_err(|err| Error::new(ErrorCode::IpcProtocol, format!("回應解析失敗：{err}")))?;
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn parse_request_validates_schema_and_command() {
        let request = parse_request(br#"{"id":"1","cmd":"status","schema_version":2}"#);
        assert!(request.is_ok());

        let bad_schema = parse_request(br#"{"cmd":"status","schema_version":1}"#);
        match bad_schema {
            Err(err) => assert_eq!(err.code, ErrorCode::IpcProtocol),
            Ok(_) => panic!("舊 schema 應被拒絕"),
        }

        let unknown = parse_request(br#"{"cmd":"reboot","schema_version":2}"#);
        match unknown {
            Err(err) => assert_eq!(err.code, ErrorCode::IpcProtocol),
            Ok(_) => panic!("未知指令應被拒絕"),
        }

        let bad_args = parse_request(br#"{"cmd":"status","args":[1,2],"schema_version":2}"#);
        match bad_args {
            Err(err) => assert_eq!(err.code, ErrorCode::BadArg),
            Ok(_) => panic!("args 必須是物件"),
        }
    }

    #[test]
    fn response_shape_omits_absent_fields() {
        let ok = Response::success(json!({"a":1}));
        let line = match ok.to_line() {
            Ok(line) => line,
            Err(err) => panic!("{err}"),
        };
        let text = String::from_utf8_lossy(&line);
        assert!(text.ends_with('\n'));
        assert!(text.contains("\"ok\":true"));
        assert!(!text.contains("\"error\""));

        let failed = Response::error(ErrorCode::NodeNotFound, "找不到節點");
        let text = match failed.to_line() {
            Ok(line) => String::from_utf8_lossy(&line).into_owned(),
            Err(err) => panic!("{err}"),
        };
        assert!(text.contains("E_NODE_NOT_FOUND"));
        assert!(!text.contains("\"data\""));
    }

    #[test]
    fn long_task_classification() {
        let request = |cmd: &str, args: Value| Request {
            id: String::new(),
            cmd: cmd.to_string(),
            args,
            schema_version: IPC_SCHEMA_VERSION,
        };
        assert!(is_long_task(&request("log", json!({"sub": "export"}))));
        assert!(!is_long_task(&request("log", json!({"sub": "tail"}))));
        assert!(is_long_task(&request("update", json!({"sub": "download"}))));
        assert!(!is_long_task(&request("update", json!({"sub": "status"}))));
        assert!(is_long_task(&request("probe", json!({"deep": true}))));
        assert!(!is_long_task(&request("status", json!({}))));
    }

    #[test]
    fn client_server_roundtrip() {
        let path = format!(
            "/tmp/hct_ipc_test_{}_{}.sock",
            std::process::id(),
            crate::util::time::mono_ms()
        );
        let listener = match Listener::bind(&path) {
            Ok(listener) => listener,
            Err(err) => panic!("綁定失敗：{err}"),
        };
        let server_path = path.clone();
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match listener.accept() {
                    Ok(Some(mut conn)) => {
                        // 測試不經過 root 檢查（CI 以非 root 執行），只驗證協議本身。
                        let response = match conn.read_request(Duration::from_secs(3)) {
                            Ok(request) => Response::success(json!({"echo": request.cmd})),
                            Err(err) => Response::failure(&err),
                        };
                        let _ = conn.write_response(&response);
                        break;
                    }
                    Ok(None) => {
                        if Instant::now() > deadline {
                            break;
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            listener.cleanup();
        });

        let response = call(&server_path, "status", json!({}), Duration::from_secs(2));
        let response = match response {
            Ok(response) => response,
            Err(err) => panic!("呼叫失敗：{err}"),
        };
        assert!(response.ok);
        assert_eq!(
            response.data.and_then(|d| d.get("echo").cloned()),
            Some(json!("status"))
        );
        let _ = handle.join();
        assert!(!std::path::Path::new(&path).exists());
    }

    #[test]
    fn client_reports_daemon_down() {
        let err = call(
            "/tmp/hct_no_such_socket_12345.sock",
            "status",
            json!({}),
            Duration::from_millis(200),
        );
        match err {
            Err(err) => assert_eq!(err.code, ErrorCode::DaemonDown),
            Ok(_) => panic!("不應連上"),
        }
    }
}
