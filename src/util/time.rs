//! 時間工具：毫秒時間戳、單調時鐘與 UTC 格式化。
//!
//! 為什麼不用 `chrono`：本專案的依賴白名單只有 `serde` / `serde_json` / `libc`
//! （CONTRACT.md §4.4）。我們需要的日期功能很少（日誌時間戳、匯出檔名、
//! 日誌時間範圍篩選），用 Howard Hinnant 的 `civil_from_days` 演算法即可，
//! 且屬於純函式，能完整單元測試。
//!
//! 一律使用 UTC：手機時區由使用者決定，日誌與檔名若用本地時間，跨時區回報
//! 問題時會對不上。UI 端要顯示本地時間時由前端自行轉換。

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// 現在的 Unix 毫秒時間戳（UTC）。
///
/// 系統時鐘理論上不會早於 epoch；若真的發生（RTC 異常），回傳 0 而不是 panic，
/// 讓呼叫端仍能運作（日誌時間會是 1970，容易辨識）。
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 單調時鐘（毫秒），以「第一次呼叫本函式的瞬間」為 0 點。
///
/// 用途：計算 tick 耗時、冷卻鎖定剩餘時間、拉鋸退避。**不得**用來做時間戳，
/// 因為它會隨行程重啟歸零。
pub fn mono_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_millis() as u64
}

/// 將 `days`（1970-01-01 起算的天數）轉為 `(年, 月, 日)`。
///
/// 演算法出處：Howard Hinnant, "chrono-Compatible Low-Level Date Algorithms"。
/// 對 1970 年以前也正確（回傳負數天數時仍可轉換）。
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (y + i64::from(m <= 2), m as u32, d as u32)
}

/// 將 `(年, 月, 日)` 轉為 1970-01-01 起算的天數（`civil_from_days` 的反函式）。
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = i64::from(if month > 2 { month - 3 } else { month + 9 }); // [0, 11]
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// 把毫秒時間戳拆成 `(自 epoch 的天數, 當日毫秒數)`，使用 `div_euclid` 以正確處理負值。
fn split_ms(ms: u64) -> (i64, u64) {
    let total = ms as i64;
    let days = total.div_euclid(86_400_000);
    let rem = total.rem_euclid(86_400_000) as u64;
    (days, rem)
}

/// 格式化為 ISO-8601 UTC：`2025-12-12T06:13:20.123Z`（日誌與 `log export` 報告用）。
pub fn format_utc_iso(ms: u64) -> String {
    let (days, rem) = split_ms(ms);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600_000;
    let minute = (rem % 3_600_000) / 60_000;
    let second = (rem % 60_000) / 1_000;
    let millis = rem % 1_000;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// 格式化為檔名安全的 UTC 緊湊格式：`20251212_061320`（匯出檔名用）。
pub fn format_utc_compact(ms: u64) -> String {
    let (days, rem) = split_ms(ms);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600_000;
    let minute = (rem % 3_600_000) / 60_000;
    let second = (rem % 60_000) / 1_000;
    format!("{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}")
}

/// 解析日誌行開頭的毫秒時間戳（`log export --hours` 篩選用）。
///
/// 只接受 13~14 位純數字：日誌第一欄一定是 `ts_ms`，這個寬鬆檢查足以避免
/// 把其他數字欄位誤判為時間戳，且不會因為格式錯誤而中斷匯出（回 `None` 即可）。
pub fn parse_lead_ms(line: &str) -> Option<u64> {
    let token = line.split_whitespace().next()?;
    if token.len() < 13 || token.len() > 14 {
        return None;
    }
    if !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse::<u64>().ok()
}

/// 人類可讀的經過時間（除錯日誌用），例如 `1h02m`、`12.3s`。
pub fn format_elapsed_ms(ms: u64) -> String {
    if ms < 1_000 {
        return format!("{ms}ms");
    }
    if ms < 60_000 {
        return format!("{:.1}s", ms as f64 / 1_000.0);
    }
    let hours = ms / 3_600_000;
    let minutes = (ms % 3_600_000) / 60_000;
    let seconds = (ms % 60_000) / 1_000;
    if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else {
        format!("{minutes}m{seconds:02}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_and_known_timestamp() {
        assert_eq!(format_utc_iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_utc_iso(1_765_520_000_123),
            "2025-12-12T06:13:20.123Z"
        );
        assert_eq!(format_utc_compact(1_765_520_000_123), "20251212_061320");
    }

    #[test]
    fn civil_roundtrip_including_leap_day() {
        for (y, m, d) in [
            (1970, 1, 1),
            (2000, 2, 29),
            (2024, 2, 29),
            (2025, 12, 12),
            (2038, 1, 19),
            (1999, 12, 31),
        ] {
            let days = days_from_civil(y, m, d);
            assert_eq!(civil_from_days(days), (y, m, d));
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }

    #[test]
    fn parse_lead_ms_accepts_log_lines_only() {
        assert_eq!(
            parse_lead_ms("1765520000123 INFO daemon start pid=8123"),
            Some(1_765_520_000_123)
        );
        assert_eq!(parse_lead_ms("not-a-timestamp INFO x"), None);
        assert_eq!(parse_lead_ms("123 INFO x"), None);
        assert_eq!(parse_lead_ms(""), None);
    }

    #[test]
    fn elapsed_format_is_readable() {
        assert_eq!(format_elapsed_ms(999), "999ms");
        assert_eq!(format_elapsed_ms(12_340), "12.3s");
        assert_eq!(format_elapsed_ms(62_000), "1m02s");
        assert_eq!(format_elapsed_ms(3_720_000), "1h02m");
        assert!(mono_ms() < u64::MAX);
    }
}
