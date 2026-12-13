//! 單位判定與換算：溫度、頻率、電流、電壓、功率。
//!
//! 這是本專案最容易出錯、也最值得測試的地方（CONTRACT.md §10.6）：
//! - `thermal_zone*/temp` 幾乎都是**毫攝氏度**（41200 = 41.2°C）；
//! - `power_supply/battery/temp` 幾乎都是**0.1°C**（352 = 35.2°C）；
//! - `current_now` 幾乎都是 **µA**、`voltage_now` 幾乎都是 **µV**；
//! - GPU 節點可能是 **Hz** 或 **kHz**，CPU 一定是 kHz。
//!
//! 判定策略是「先看值域是否合理，再看型別先驗」；任何無法確定的情況
//! 一律回報 `Unknown` 並由呼叫端標記 `valid=false`，**不猜測**。

/// 溫度節點單位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TempUnit {
    /// 毫攝氏度（`41200` = 41.2°C）。
    MilliCelsius,
    /// 0.1°C（`352` = 35.2°C）。
    DeciCelsius,
    /// 直接是攝氏度（少見）。
    Celsius,
    /// 無法判定。
    Unknown,
}

impl TempUnit {
    /// 對外字串（`status.zones[].unit`），與 CONTRACT.md §8.1.1 一致。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MilliCelsius => "millicelsius",
            Self::DeciCelsius => "decicelsius",
            Self::Celsius => "celsius",
            Self::Unknown => "unknown",
        }
    }

    /// 解析 `zone_map.json` 的 `unit` 覆寫值。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "millicelsius" => Some(Self::MilliCelsius),
            "decicelsius" => Some(Self::DeciCelsius),
            "celsius" => Some(Self::Celsius),
            _ => None,
        }
    }
}

/// 節點種類，決定溫度合理值域（電池允許負溫）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneKind {
    /// `power_supply/battery` 等電源節點。
    Battery,
    /// `thermal_zone*` 等感測節點。
    Thermal,
}

/// 把原始值換算成攝氏度（不做合理性檢查）。
pub fn to_celsius(raw: i64, unit: TempUnit) -> f64 {
    let value = raw as f64;
    match unit {
        TempUnit::MilliCelsius => value / 1_000.0,
        TempUnit::DeciCelsius => value / 10.0,
        TempUnit::Celsius => value,
        TempUnit::Unknown => 0.0,
    }
}

/// 判定溫度單位並換算，回傳 `(攝氏度, 單位, 是否不確定)`。
///
/// 判定流程（CONTRACT.md §10.6）：
/// 1. 有 `unit_overrides` → 直接採用。
/// 2. 把 raw 分別當成 milli / deci / celsius 換算，只保留落在合理值域的候選。
///    - 電池：`[-20, 125]`；其他感測器：`[5, 125]`（避免把 0.4°C 這種荒謬值當真）。
/// 3. 唯一候選 → 採用。
/// 4. 多候選 → 依型別先驗（電池 → deci、其他 → milli），先驗不在候選中才退而求其次。
/// 5. 無候選 → `(0.0, Unknown, true)`，呼叫端必須標記 `valid=false`。
pub fn detect_temp_unit(
    raw: i64,
    kind: ZoneKind,
    override_unit: Option<TempUnit>,
) -> (f64, TempUnit, bool) {
    if let Some(unit) = override_unit {
        if unit == TempUnit::Unknown {
            return (0.0, TempUnit::Unknown, true);
        }
        return (to_celsius(raw, unit), unit, false);
    }

    let (low, high) = match kind {
        ZoneKind::Battery => (-20.0_f64, 125.0_f64),
        ZoneKind::Thermal => (5.0_f64, 125.0_f64),
    };
    let raw_f = raw as f64;
    let mut candidates: Vec<(f64, TempUnit)> = Vec::new();
    for (value, unit) in [
        (raw_f / 1_000.0, TempUnit::MilliCelsius),
        (raw_f / 10.0, TempUnit::DeciCelsius),
        (raw_f, TempUnit::Celsius),
    ] {
        if value >= low && value <= high {
            candidates.push((value, unit));
        }
    }

    match candidates.len() {
        0 => (0.0, TempUnit::Unknown, true),
        1 => {
            let (value, unit) = candidates[0];
            (value, unit, false)
        }
        _ => {
            // 多候選：依型別先驗（電池 → deci、其他 → milli）。先驗一定在候選中，
            // 因為兩個候選同時合理的情境必然是相鄰量級，先驗就是較常見的那個。
            let prior = match kind {
                ZoneKind::Battery => TempUnit::DeciCelsius,
                ZoneKind::Thermal => TempUnit::MilliCelsius,
            };
            if let Some(&(value, unit)) = candidates.iter().find(|(_, unit)| *unit == prior) {
                return (value, unit, false);
            }
            let (value, unit) = candidates[0];
            (value, unit, false)
        }
    }
}

/// 溫度合理性檢查（CONTRACT.md §4.1：0、負數、> 150 一律視為無效）。
pub fn is_plausible_temp(celsius: f64) -> bool {
    celsius.is_finite() && celsius > 0.0 && celsius < 150.0
}

/// 四捨五入到 1 位小數。
pub fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// 四捨五入到 2 位小數。
pub fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// 格式化溫度（固定 1 位小數，例 `41.2`）。
pub fn format_temp(celsius: f64) -> String {
    format!("{:.1}", round1(celsius))
}

/// 頻率單位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreqUnit {
    /// 赫茲（kgsl 的 `gpuclk`、`devfreq/*_freq`）。
    Hz,
    /// 千赫茲（cpufreq 的所有節點）。
    KHz,
}

/// 依量級判定頻率單位，回傳 `(單位, 是否不確定)`。
pub fn detect_freq_unit(raw: i64) -> (FreqUnit, bool) {
    if raw > 10_000_000 {
        (FreqUnit::Hz, false)
    } else if raw > 10_000 {
        (FreqUnit::KHz, false)
    } else {
        (FreqUnit::KHz, true)
    }
}

/// 把原始頻率換算成 kHz（負值或超大值會被夾住，避免溢位）。
pub fn freq_to_khz(raw: i64, unit: FreqUnit) -> u32 {
    let khz = match unit {
        FreqUnit::Hz => raw / 1_000,
        FreqUnit::KHz => raw,
    };
    khz.clamp(0, i64::from(u32::MAX)) as u32
}

/// 頻率的人類可讀格式：`2600000` → `2.60 GHz`、`250000` → `250 MHz`。
pub fn format_freq(khz: u32) -> String {
    let mhz = khz as f64 / 1_000.0;
    if mhz >= 1_000.0 {
        format!("{:.2} GHz", mhz / 1_000.0)
    } else if (mhz - mhz.round()).abs() < 0.05 {
        format!("{mhz:.0} MHz")
    } else {
        format!("{mhz:.1} MHz")
    }
}

/// 電流單位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentUnit {
    /// 微安（`power_supply` 的標準單位）。
    MicroAmp,
    /// 毫安（少數機型）。
    MilliAmp,
}

/// 依量級判定電流單位，回傳 `(單位, 是否不確定)`。
pub fn detect_current_unit(raw: i64) -> (CurrentUnit, bool) {
    let magnitude = raw.unsigned_abs();
    if magnitude > 100_000 {
        (CurrentUnit::MicroAmp, false)
    } else if magnitude > 100 {
        (CurrentUnit::MilliAmp, false)
    } else {
        (CurrentUnit::MilliAmp, true)
    }
}

/// 換算成 mA，回傳 `(mA, 是否不確定)`。符號保留（充電為正由 runtime 校準）。
pub fn current_to_ma(raw: i64) -> (i32, bool) {
    let (unit, uncertain) = detect_current_unit(raw);
    let ma = match unit {
        CurrentUnit::MicroAmp => raw / 1_000,
        CurrentUnit::MilliAmp => raw,
    };
    (
        ma.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        uncertain,
    )
}

/// 電壓單位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoltageUnit {
    /// 微伏（`power_supply` 的標準單位）。
    MicroVolt,
    /// 毫伏。
    MilliVolt,
}

/// 依量級判定電壓單位，回傳 `(單位, 是否不確定)`。
pub fn detect_voltage_unit(raw: i64) -> (VoltageUnit, bool) {
    if raw > 100_000 {
        (VoltageUnit::MicroVolt, false)
    } else if raw > 1_000 {
        (VoltageUnit::MilliVolt, false)
    } else {
        (VoltageUnit::MilliVolt, true)
    }
}

/// 換算成 mV，回傳 `(mV, 是否不確定)`。
pub fn voltage_to_mv(raw: i64) -> (i32, bool) {
    let (unit, uncertain) = detect_voltage_unit(raw);
    let mv = match unit {
        VoltageUnit::MicroVolt => raw / 1_000,
        VoltageUnit::MilliVolt => raw,
    };
    (
        mv.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        uncertain,
    )
}

/// 功率（W）= mV × mA / 10⁶，保留 2 位小數。
///
/// 符號跟隨電流：放電時為負、充電時為正（CONTRACT.md §0.3）。
pub fn power_w(voltage_mv: i32, current_ma: i32) -> f64 {
    round2(f64::from(voltage_mv) * f64::from(current_ma) / 1_000_000.0)
}

/// 將數值夾在 `0.0~100.0`（百分比輸出用）。
pub fn clamp_pct(value: f64) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    value.clamp(0.0, 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thermal_milli_and_deci_are_detected() {
        assert_eq!(
            detect_temp_unit(41_200, ZoneKind::Thermal, None),
            (41.2, TempUnit::MilliCelsius, false)
        );
        assert_eq!(
            detect_temp_unit(412, ZoneKind::Thermal, None),
            (41.2, TempUnit::DeciCelsius, false)
        );
        assert_eq!(
            detect_temp_unit(41, ZoneKind::Thermal, None),
            (41.0, TempUnit::Celsius, false)
        );
    }

    #[test]
    fn ambiguous_or_absurd_readings_are_unknown() {
        // 4120 無法落在任何合理單位（milli 4.12°C < 5、deci 412°C、celsius 4120°C）。
        let (value, unit, uncertain) = detect_temp_unit(4_120, ZoneKind::Thermal, None);
        assert_eq!(value, 0.0);
        assert_eq!(unit, TempUnit::Unknown);
        assert!(uncertain);
    }

    #[test]
    fn battery_uses_deci_prior_and_allows_negative() {
        assert_eq!(
            detect_temp_unit(352, ZoneKind::Battery, None),
            (35.2, TempUnit::DeciCelsius, false)
        );
        assert_eq!(
            detect_temp_unit(-50, ZoneKind::Battery, None),
            (-5.0, TempUnit::DeciCelsius, false)
        );
    }

    #[test]
    fn override_wins_over_detection() {
        assert_eq!(
            detect_temp_unit(41_200, ZoneKind::Thermal, Some(TempUnit::Celsius)),
            (41_200.0, TempUnit::Celsius, false)
        );
        assert_eq!(
            TempUnit::parse("millicelsius"),
            Some(TempUnit::MilliCelsius)
        );
        assert_eq!(TempUnit::parse("bogus"), None);
    }

    #[test]
    fn plausibility_filter() {
        assert!(!is_plausible_temp(0.0));
        assert!(!is_plausible_temp(-1.0));
        assert!(!is_plausible_temp(150.0));
        assert!(is_plausible_temp(41.2));
    }

    #[test]
    fn frequency_units() {
        assert_eq!(detect_freq_unit(680_000_000), (FreqUnit::Hz, false));
        assert_eq!(freq_to_khz(680_000_000, FreqUnit::Hz), 680_000);
        assert_eq!(detect_freq_unit(2_600_000), (FreqUnit::KHz, false));
        assert_eq!(freq_to_khz(2_600_000, FreqUnit::KHz), 2_600_000);
        assert_eq!(detect_freq_unit(600), (FreqUnit::KHz, true));
        assert_eq!(format_freq(2_600_000), "2.60 GHz");
        assert_eq!(format_freq(250_000), "250 MHz");
        assert_eq!(format_freq(300_000), "300 MHz");
    }

    #[test]
    fn current_and_voltage_units() {
        assert_eq!(
            detect_current_unit(-1_500_000),
            (CurrentUnit::MicroAmp, false)
        );
        assert_eq!(current_to_ma(-1_500_000), (-1_500, false));
        assert_eq!(detect_current_unit(412), (CurrentUnit::MilliAmp, false));
        assert_eq!(current_to_ma(412), (412, false));
        assert_eq!(
            detect_voltage_unit(4_312_000),
            (VoltageUnit::MicroVolt, false)
        );
        assert_eq!(voltage_to_mv(4_312_000), (4_312, false));
    }

    #[test]
    fn power_follows_current_sign() {
        assert_eq!(power_w(4_312, -412), -1.78);
        assert_eq!(power_w(4_312, 412), 1.78);
        assert_eq!(format_temp(41.24), "41.2");
        assert_eq!(format_temp(41.25), "41.3");
        assert_eq!(clamp_pct(120.0), 100.0);
        assert_eq!(clamp_pct(f64::NAN), 0.0);
    }
}
