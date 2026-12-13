//! 溫度遙測：`thermal_zone*` 遍歷、分類、單位判定與有效性過濾。
//!
//! 契約 §4.1 的要求：
//! - 依 `zone_map.json` 分類；未命中歸 `other` 並保留原始 type；
//! - 單位依「值域 + 型別先驗」判定（毫°C / 0.1°C）；
//! - 0、負數、>150°C 一律 `valid=false`；
//! - 讀取失敗是正常情況（某些 zone 會被 SELinux 擋），不得讓整個取樣失敗。

use crate::config::ZoneMap;
use crate::telemetry::ZoneSample;
use crate::util::fs_abstraction::Fs;
use crate::util::sysfs;
use crate::util::time::now_ms;
use crate::util::units::{self, ZoneKind};

/// thermal class 根目錄。
pub const THERMAL_ROOT: &str = "/sys/class/thermal";

/// 一個 zone 的靜態資訊（開機列舉一次即可快取）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneMeta {
    /// `thermal_zoneN`。
    pub id: String,
    /// 節點目錄。
    pub base: String,
    /// 原始 type 字串。
    pub raw_type: String,
}

/// 列舉所有 thermal zone（依編號排序）。
pub fn enumerate_zones(fs: &dyn Fs) -> Vec<ZoneMeta> {
    let mut found: Vec<(u32, ZoneMeta)> = match fs.read_dir(THERMAL_ROOT) {
        Ok(entries) => entries
            .iter()
            .filter_map(|entry| {
                let suffix = entry.name.strip_prefix("thermal_zone")?;
                let id: u32 = suffix.parse().ok()?;
                let base = format!("{THERMAL_ROOT}/{}", entry.name);
                let raw_type = fs
                    .read_to_string(&format!("{base}/type"))
                    .map(|text| text.trim().to_string())
                    .unwrap_or_default();
                Some((
                    id,
                    ZoneMeta {
                        id: entry.name.clone(),
                        base,
                        raw_type,
                    },
                ))
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    found.sort_by_key(|(id, _)| *id);
    found.into_iter().map(|(_, meta)| meta).collect()
}

/// 依規則分類（first-match-wins）。
pub fn classify(raw_type: &str, zone_map: &ZoneMap) -> String {
    zone_map.classify(raw_type).to_string()
}

/// 取樣單一 zone。
fn sample_one(fs: &dyn Fs, zone_map: &ZoneMap, meta: &ZoneMeta) -> ZoneSample {
    let category = classify(&meta.raw_type, zone_map);
    let kind = if category == "battery" {
        ZoneKind::Battery
    } else {
        ZoneKind::Thermal
    };
    let raw_value = sysfs::read_opt_i64(fs, &format!("{}/temp", meta.base))
        .ok()
        .flatten()
        .unwrap_or(0);
    let (temp_c, unit, uncertain) =
        units::detect_temp_unit(raw_value, kind, zone_map.unit_for(&meta.raw_type));
    let valid = !uncertain && units::is_plausible_temp(temp_c);
    ZoneSample {
        id: meta.id.clone(),
        raw_type: meta.raw_type.clone(),
        category,
        temp_c: units::round1(temp_c),
        valid,
        raw_value,
        unit,
    }
}

/// 取樣所有 zone。
pub fn sample(fs: &dyn Fs, zone_map: &ZoneMap, metas: &[ZoneMeta]) -> Vec<ZoneSample> {
    metas
        .iter()
        .map(|meta| sample_one(fs, zone_map, meta))
        .collect()
}

/// 在指定類別中找最高有效溫度。
pub fn max_temp_in(samples: &[ZoneSample], categories: &[&str]) -> Option<f64> {
    samples
        .iter()
        .filter(|zone| zone.valid && categories.contains(&zone.category.as_str()))
        .map(|zone| zone.temp_c)
        .reduce(f64::max)
}

/// 取樣時間戳（方便呼叫端標記）。
pub fn sample_timestamp_ms() -> u64 {
    now_ms()
}

/// 把列舉結果轉成 `(id, base)` 便於除錯輸出。
pub fn list_zone_paths(metas: &[ZoneMeta]) -> Vec<(String, String)> {
    metas
        .iter()
        .map(|meta| (meta.id.clone(), meta.base.clone()))
        .collect()
}

/// 群組溫度（給 UI 顯示各叢集）：回傳 `(category, 最高溫)`，只含有效值。
pub fn grouped_max(samples: &[ZoneSample]) -> Vec<(String, f64)> {
    let mut groups: Vec<(String, f64)> = Vec::new();
    for zone in samples.iter().filter(|zone| zone.valid) {
        match groups.iter_mut().find(|(name, _)| *name == zone.category) {
            Some((_, value)) => {
                if zone.temp_c > *value {
                    *value = zone.temp_c;
                }
            }
            None => groups.push((zone.category.clone(), zone.temp_c)),
        }
    }
    groups
}

/// 檢查取樣結果是否可用（測試與診斷用）。
pub fn valid_count(samples: &[ZoneSample]) -> usize {
    samples.iter().filter(|zone| zone.valid).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::fs_abstraction::MemoryFs;

    fn thermal_fs() -> MemoryFs {
        let fs = MemoryFs::new();
        for (index, name, temp) in [
            (0u32, "gpuss-0-usr", "41200"),
            (1, "cpu-0-0-usr", "39800"),
            (2, "battery", "335"),
            (3, "quiet_therm", "0"),
            (4, "pa_therm0", "36000"),
        ] {
            fs.mkdir(&format!("/sys/class/thermal/thermal_zone{index}"));
            fs.put(
                &format!("/sys/class/thermal/thermal_zone{index}/type"),
                format!("{name}\n"),
            );
            fs.put(
                &format!("/sys/class/thermal/thermal_zone{index}/temp"),
                format!("{temp}\n"),
            );
        }
        fs
    }

    #[test]
    fn enumerates_and_samples_zones() {
        let fs = thermal_fs();
        let metas = enumerate_zones(&fs);
        assert_eq!(metas.len(), 5);
        assert_eq!(metas[0].id, "thermal_zone0");
        assert_eq!(metas[1].raw_type, "cpu-0-0-usr");

        let samples = sample(&fs, &ZoneMap::default(), &metas);
        assert_eq!(samples.len(), 5);
        assert_eq!(samples[0].category, "gpu");
        assert_eq!(samples[0].temp_c, 41.2);
        assert!(samples[0].valid);
        assert_eq!(samples[1].category, "cpu_little");
        assert_eq!(samples[2].category, "battery");
        // battery 用 0.1°C 先驗：335 → 33.5。
        assert_eq!(samples[2].temp_c, 33.5);
        // 0°C 必須被判為無效。
        assert!(!samples[3].valid);
        assert_eq!(samples[3].raw_value, 0);
        assert_eq!(samples[4].category, "xo");
    }

    #[test]
    fn invalid_readings_are_filtered_from_max() {
        let fs = thermal_fs();
        let metas = enumerate_zones(&fs);
        let samples = sample(&fs, &ZoneMap::default(), &metas);
        let cpu_gpu = max_temp_in(
            &samples,
            &["gpu", "cpu_little", "cpu_mid", "cpu_big", "cpu_prime"],
        );
        assert_eq!(cpu_gpu, Some(41.2));
        let battery = max_temp_in(&samples, &["battery"]);
        assert_eq!(battery, Some(33.5));
        assert_eq!(valid_count(&samples), 4);
        assert_eq!(max_temp_in(&samples, &["modem"]), None);
    }

    #[test]
    fn missing_thermal_root_is_not_an_error() {
        let fs = MemoryFs::new();
        let metas = enumerate_zones(&fs);
        assert!(metas.is_empty());
        let samples = sample(&fs, &ZoneMap::default(), &metas);
        assert!(samples.is_empty());
        assert_eq!(valid_count(&samples), 0);
    }

    #[test]
    fn grouped_max_returns_highest_per_category() {
        let fs = thermal_fs();
        let metas = enumerate_zones(&fs);
        let samples = sample(&fs, &ZoneMap::default(), &metas);
        let groups = grouped_max(&samples);
        assert!(groups
            .iter()
            .any(|(name, value)| name == "gpu" && *value == 41.2));
        assert!(groups.iter().all(|(_, value)| *value > 0.0));
        assert_eq!(list_zone_paths(&metas).len(), 5);
        assert!(sample_timestamp_ms() > 0);
    }
}
