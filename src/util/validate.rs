//! 輸入校驗：包名、預設集名稱、絕對路徑、檔名、URL、SHA-256 與數值範圍。
//!
//! 為什麼集中在一個模組：CLI、IPC、前端送來的字串都會進入這裡（CONTRACT.md §6.4）。
//! 只要有一處漏驗，就可能把 `..`、換行或引號帶進 sysfs 寫入或 shell 字串。
//! 本模組不引入 regex crate，全部用手寫字元檢查（依賴白名單限制，見 §4.4）。
//!
//! 錯誤碼對應：
//! - 格式不符 → [`ErrorCode::BadArg`]
//! - 數值超界 → [`ErrorCode::ValueOutOfRange`] / [`ErrorCode::FreqInvalid`]
//! - 網址不在白名單 → [`ErrorCode::UrlForbidden`]

use std::collections::BTreeSet;

use crate::util::{Error, ErrorCode, Result};

/// 更新來源倉庫擁有者（CONTRACT.md §5.7 唯一來源）。
pub const UPDATE_REPO_OWNER: &str = "hx358273-a11y";
/// 更新來源倉庫名稱。
pub const UPDATE_REPO_NAME: &str = "Xiaomi-s-customized-temperature-control-and-CPU-tuning-module";
/// 更新 zip 的合法前綴（Release 資產路徑）。
pub const UPDATE_ZIP_PREFIX: &str = "https://github.com/hx358273-a11y/Xiaomi-s-customized-temperature-control-and-CPU-tuning-module/releases/download/";

/// 路徑長度上限（CONTRACT.md §6.4）。
pub const MAX_PATH_LEN: usize = 512;
/// 包名長度上限。
pub const MAX_PKG_LEN: usize = 128;
/// 頻率的全域合理範圍（kHz）。
pub const FREQ_MIN_KHZ: u32 = 100_000;
/// 頻率的全域合理範圍（kHz）。
pub const FREQ_MAX_KHZ: u32 = 6_000_000;

fn bad_arg(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::BadArg, message)
}

/// 包名：`^[A-Za-z0-9_.]+$`，長度 1~128。
///
/// 這是契約的正則（CONTRACT.md §6.4）。不接受 `:`（避免 `pkg:process` 混入）、
/// 空白、斜線與控制字元。
pub fn pkg(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > MAX_PKG_LEN {
        return Err(bad_arg(format!(
            "包名長度必須是 1~{MAX_PKG_LEN} 字元：{name:?}"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
    {
        return Err(bad_arg(format!("包名含非法字元：{name:?}")));
    }
    Ok(())
}

/// 具名預設集：`^[a-z0-9][a-z0-9_-]{0,31}$`。
pub fn preset_name(name: &str) -> Result<()> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return Err(bad_arg(format!("預設集名稱長度必須是 1~32：{name:?}")));
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(bad_arg(format!(
            "預設集名稱必須以小寫字母或數字開頭：{name:?}"
        )));
    }
    if !bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(bad_arg(format!("預設集名稱含非法字元：{name:?}")));
    }
    Ok(())
}

/// 絕對路徑：必須以 `/` 開頭、長度 ≤ 512、無控制字元、不含 `..` 段。
///
/// 這裡只做「字串層級」檢查；實際寫入前仍必須用 `realpath` 解析符號連結
/// （匯出流程見 CONTRACT.md §13.2）。
pub fn abs_path(path: &str) -> Result<()> {
    if !path.starts_with('/') {
        return Err(Error::new(
            ErrorCode::DestInvalid,
            format!("必須是絕對路徑：{path:?}"),
        ));
    }
    if path.len() > MAX_PATH_LEN {
        return Err(Error::new(
            ErrorCode::DestInvalid,
            format!("路徑超過 {MAX_PATH_LEN} 字元"),
        ));
    }
    if path.chars().any(char::is_control) {
        return Err(Error::new(
            ErrorCode::DestInvalid,
            format!("路徑含控制字元：{path:?}"),
        ));
    }
    for segment in path.split('/') {
        if segment == ".." {
            return Err(Error::new(
                ErrorCode::DestInvalid,
                format!("路徑不得包含 `..`：{path}"),
            ));
        }
    }
    Ok(())
}

/// 單一檔名：不含 `/`、不是 `.` / `..`、長度 1~255、無控制字元。
pub fn single_filename(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 255 {
        return Err(Error::new(
            ErrorCode::DestInvalid,
            "檔名長度必須是 1~255 字元",
        ));
    }
    if name == "." || name == ".." {
        return Err(Error::new(
            ErrorCode::DestInvalid,
            format!("檔名不合法：{name:?}"),
        ));
    }
    if name.contains('/') {
        return Err(Error::new(
            ErrorCode::DestInvalid,
            format!("檔名不得含路徑分隔符：{name:?}"),
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(Error::new(
            ErrorCode::DestInvalid,
            format!("檔名含控制字元：{name:?}"),
        ));
    }
    Ok(())
}

/// 匯出檔名：必須是單一檔名，且副檔名為 `.txt` / `.log` / `.json`。
pub fn export_filename(name: &str) -> Result<()> {
    single_filename(name)?;
    let ext = name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    let allowed: BTreeSet<&str> = ["txt", "log", "json"].into_iter().collect();
    if !allowed.contains(ext) {
        return Err(Error::new(
            ErrorCode::DestInvalid,
            format!("副檔名必須是 .txt / .log / .json：{name:?}"),
        ));
    }
    Ok(())
}

/// 資料夾名稱（`fs-mkdir`）：長度 1~64，只允許 `A-Za-z0-9._ -`，且不得是 `.` / `..`。
pub fn mkdir_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 {
        return Err(bad_arg("資料夾名稱長度必須是 1~64 字元"));
    }
    if name == "." || name == ".." {
        return Err(bad_arg("資料夾名稱不得是 `.` 或 `..`"));
    }
    if name.trim().is_empty() {
        return Err(bad_arg("資料夾名稱不得只有空白"));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' '))
    {
        return Err(bad_arg(format!("資料夾名稱含非法字元：{name:?}")));
    }
    Ok(())
}

/// 調速器名稱：長度 1~32，只允許英數、`_`、`-`。
pub fn governor(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 32 {
        return Err(Error::new(
            ErrorCode::GovernorInvalid,
            format!("調速器名稱長度不合法：{name:?}"),
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(Error::new(
            ErrorCode::GovernorInvalid,
            format!("調速器名稱含非法字元：{name:?}"),
        ));
    }
    Ok(())
}

/// SHA-256 十六進位字串：`^[0-9a-f]{64}$`（強制小寫）。
pub fn sha256_hex(digest: &str) -> Result<()> {
    if digest.len() != 64 {
        return Err(bad_arg(format!("SHA-256 長度必須是 64：{}", digest.len())));
    }
    if !digest
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(bad_arg("SHA-256 只能是小寫十六進位字元"));
    }
    Ok(())
}

/// 更新 zip 網址白名單（CONTRACT.md §6.4）。
///
/// 只允許 `https://github.com/<owner>/<repo>/releases/download/<tag>/<file>.zip`，
/// 並額外拒絕 `..`（避免路徑穿越）與空路徑段。守護進程永遠不連網，
/// 這個檢查是「下載子進程」與「WebUI 提示」共用的唯一入口。
pub fn update_zip_url(url: &str) -> Result<()> {
    let Some(rest) = url.strip_prefix(UPDATE_ZIP_PREFIX) else {
        return Err(Error::new(
            ErrorCode::UrlForbidden,
            "只允許本專案 GitHub Release 的 zip 網址",
        )
        .with_detail(serde_json::json!({"url": url})));
    };
    if !rest.ends_with(".zip") || rest.len() <= 4 {
        return Err(Error::new(
            ErrorCode::UrlForbidden,
            "下載網址必須以 .zip 結尾",
        ));
    }
    if rest.contains("..") {
        return Err(Error::new(ErrorCode::UrlForbidden, "下載網址不得包含 `..`"));
    }
    let segments: Vec<&str> = rest.split('/').collect();
    if segments.len() < 2 || segments.iter().any(|s| s.is_empty()) {
        return Err(Error::new(
            ErrorCode::UrlForbidden,
            "下載網址必須包含標籤與檔名",
        ));
    }
    if !rest
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
    {
        return Err(Error::new(ErrorCode::UrlForbidden, "下載網址含非法字元"));
    }
    Ok(())
}

/// 以 POSIX 單引號規則跳脫字串（回傳含引號的字串）。
///
/// 後端一律用 argv 陣列呼叫子進程，**不需要**這個函式；它存在的目的是
/// WebUI 端組 `ksu.exec` 指令字串時有一份可對照的參考實作，以及 Phase E 檢查用。
pub fn shell_quote(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('\'');
    for ch in input.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// 頻率（kHz）範圍檢查，成功回傳 `u32`。
pub fn frequency_khz(value: i64) -> Result<u32> {
    if value < i64::from(FREQ_MIN_KHZ) || value > i64::from(FREQ_MAX_KHZ) {
        return Err(Error::new(
            ErrorCode::FreqInvalid,
            format!("頻率必須在 {FREQ_MIN_KHZ}~{FREQ_MAX_KHZ} kHz：{value}"),
        ));
    }
    u32::try_from(value).map_err(|_| {
        Error::new(
            ErrorCode::ValueOutOfRange,
            format!("頻率無法轉為 u32：{value}"),
        )
    })
}

/// CPU policy 編號（0~32）。
pub fn policy_id(value: i64) -> Result<u32> {
    if !(0..=32).contains(&value) {
        return Err(bad_arg(format!("policy_id 必須在 0~32：{value}")));
    }
    u32::try_from(value).map_err(|_| bad_arg(format!("policy_id 不合法：{value}")))
}

/// CPU 編號（0~63）。
pub fn core_id(value: i64) -> Result<u32> {
    if !(0..=63).contains(&value) {
        return Err(bad_arg(format!("cpu_id 必須在 0~63：{value}")));
    }
    u32::try_from(value).map_err(|_| bad_arg(format!("cpu_id 不合法：{value}")))
}

/// 溫度閾值（安全範圍由呼叫端指定，例如熔斷 CPU 85~95°C）。
pub fn temp_c(value: f64, min: f64, max: f64) -> Result<f64> {
    if !value.is_finite() || value < min || value > max {
        return Err(Error::new(
            ErrorCode::ValueOutOfRange,
            format!("溫度必須在 {min}~{max}°C：{value}"),
        ));
    }
    Ok(value)
}

/// 百分比（0~100）。
pub fn percent(value: f64) -> Result<f64> {
    temp_c(value, 0.0, 100.0)
}

/// 整數範圍檢查（錯誤碼 `BadArg`）。
pub fn int_range(value: i64, min: i64, max: i64, field: &str) -> Result<i64> {
    if value < min || value > max {
        return Err(bad_arg(format!("{field} 必須在 {min}~{max}：{value}")));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names() {
        assert!(pkg("com.android.systemui").is_ok());
        assert!(pkg("com.miui.home").is_ok());
        assert!(pkg("a").is_ok());
        assert!(pkg("").is_err());
        assert!(pkg("com.android:remote").is_err());
        assert!(pkg("com android").is_err());
        assert!(pkg(&"a".repeat(129)).is_err());
    }

    #[test]
    fn preset_names() {
        assert!(preset_name("gaming_v2").is_ok());
        assert!(preset_name("a").is_ok());
        assert!(preset_name("9lives").is_ok());
        assert!(preset_name("Gaming").is_err());
        assert!(preset_name("_x").is_err());
        assert!(preset_name("a b").is_err());
        assert!(preset_name(&"a".repeat(33)).is_err());
    }

    #[test]
    fn absolute_paths() {
        assert!(abs_path("/sdcard/Download/HyperThermal/").is_ok());
        assert!(abs_path("/sdcard/../etc/passwd").is_err());
        assert!(abs_path("sdcard/Download").is_err());
        assert!(abs_path("/sdcard/Download\n").is_err());
        assert!(abs_path(&format!("/{}", "a".repeat(600))).is_err());
    }

    #[test]
    fn file_names_and_extensions() {
        assert!(single_filename("hyper_tunerd_log_x.txt").is_ok());
        assert!(single_filename("a/b").is_err());
        assert!(single_filename("..").is_err());
        assert!(export_filename("x.txt").is_ok());
        assert!(export_filename("x.log").is_ok());
        assert!(export_filename("x.json").is_ok());
        assert!(export_filename("x.zip").is_err());
        assert!(export_filename("x").is_err());
        assert!(mkdir_name("My Folder_1").is_ok());
        assert!(mkdir_name(".").is_err());
        assert!(mkdir_name("a/b").is_err());
    }

    #[test]
    fn sha256_and_governor() {
        assert!(sha256_hex(&"a".repeat(64)).is_ok());
        assert!(sha256_hex(&"A".repeat(64)).is_err());
        assert!(sha256_hex("abc").is_err());
        assert!(governor("schedutil").is_ok());
        assert!(governor("sugov_ext").is_ok());
        assert!(governor("bad gov").is_err());
    }

    #[test]
    fn update_url_whitelist() {
        let good = "https://github.com/hx358273-a11y/Xiaomi-s-customized-temperature-control-and-CPU-tuning-module/releases/download/v2.0.0/HyperThermal_CoreTuner_v2.0.0.zip";
        assert!(update_zip_url(good).is_ok());
        assert!(update_zip_url("http://github.com/x/y/releases/download/v1/a.zip").is_err());
        assert!(update_zip_url("https://github.com/evil/repo/releases/download/v1/a.zip").is_err());
        assert!(update_zip_url("https://github.com/hx358273-a11y/Xiaomi-s-customized-temperature-control-and-CPU-tuning-module/releases/download/v1/../../a.zip").is_err());
        assert!(update_zip_url("https://github.com/hx358273-a11y/Xiaomi-s-customized-temperature-control-and-CPU-tuning-module/releases/download/v1/a.apk").is_err());
    }

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote("abc"), "'abc'");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn numeric_ranges() {
        assert!(frequency_khz(2_600_000).is_ok());
        assert!(frequency_khz(1_000).is_err());
        assert!(frequency_khz(9_000_000).is_err());
        assert!(policy_id(7).is_ok());
        assert!(policy_id(33).is_err());
        assert!(core_id(63).is_ok());
        assert!(core_id(64).is_err());
        assert!(temp_c(92.0, 85.0, 95.0).is_ok());
        assert!(temp_c(96.0, 85.0, 95.0).is_err());
        assert!(temp_c(f64::NAN, 85.0, 95.0).is_err());
        assert!(percent(50.0).is_ok());
        assert!(percent(101.0).is_err());
        assert!(int_range(3, 3, 10, "duration_s").is_ok());
        assert!(int_range(2, 3, 10, "duration_s").is_err());
    }
}
