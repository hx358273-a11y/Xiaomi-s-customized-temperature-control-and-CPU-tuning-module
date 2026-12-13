//! 階梯曲線：溫度 → 階段的狀態機（純函式，可完整單元測試）。
//!
//! 契約 §4.2「自訂階梯溫控」的兩個關鍵行為：
//! 1. **遲滯**：降階必須低於「目前階段門檻 − hysteresis」，避免在門檻附近來回跳。
//! 2. **步進與最小間隔**：升溫可以一次跳多階（保護優先），降溫一次只降一階，
//!    且兩次切換至少間隔 [`MIN_STAGE_INTERVAL_MS`]，避免頻率抖動。
//!
//! 本模組不碰任何檔案或裝置，只吃「門檻陣列 + 溫度 + 時間」。

/// 兩次階段切換的最小間隔（ms）。
pub const MIN_STAGE_INTERVAL_MS: u64 = 500;

/// 一次階段切換。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageTransition {
    /// 切換前階段。
    pub from: usize,
    /// 切換後階段。
    pub to: usize,
    /// 觸發時的溫度。
    pub temperature_c: f64,
}

/// 每個目標（CPU/GPU/電池）各自的曲線追蹤器。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CurveTracker {
    /// 目前階段索引。
    pub active: usize,
    /// 上次切換時間（ms）；0 表示從未切換。
    pub last_change_ms: u64,
}

impl CurveTracker {
    /// 建立初始追蹤器（階段 0）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 依目前溫度更新階段。
    ///
    /// 回傳 `Some(transition)` 表示階段真的變了（呼叫端要重新套用限制）；
    /// 回傳 `None` 表示維持原階段，或受限於最小間隔而暫緩。
    pub fn update(
        &mut self,
        thresholds: &[f64],
        temperature_c: f64,
        hysteresis_c: f64,
        now_ms: u64,
    ) -> Option<StageTransition> {
        if thresholds.is_empty() {
            self.active = 0;
            return None;
        }
        let last_index = thresholds.len().saturating_sub(1);
        let mut target = self.active.min(last_index);
        let hysteresis = hysteresis_c.max(0.0);

        // 升溫：可以一次跳多階（保護優先）。
        while target + 1 < thresholds.len() && temperature_c >= thresholds[target + 1] {
            target += 1;
        }

        // 降溫：一次只降一階，且必須低於「目前門檻 − 遲滯」。
        if target == self.active && self.active > 0 {
            let release_below = thresholds[self.active] - hysteresis;
            if temperature_c <= release_below {
                target -= 1;
            }
        }

        if target == self.active {
            return None;
        }
        if self.last_change_ms != 0
            && now_ms < self.last_change_ms.saturating_add(MIN_STAGE_INTERVAL_MS)
        {
            // 太頻繁：保留目前階段，下一個 tick 再試。
            return None;
        }

        let from = self.active;
        self.active = target;
        self.last_change_ms = now_ms;
        Some(StageTransition {
            from,
            to: target,
            temperature_c,
        })
    }

    /// 直接設定階段（例如使用者手動切換曲線）。
    pub fn set_stage(&mut self, stage: usize, now_ms: u64) {
        self.active = stage;
        self.last_change_ms = now_ms;
    }
}

/// 由階段清單取出溫度門檻（供 [`CurveTracker`] 使用）。
pub fn thresholds_from_stages<S, F>(stages: &[S], temp_of: F) -> Vec<f64>
where
    F: Fn(&S) -> f64,
{
    stages.iter().map(temp_of).collect()
}

/// 取得某階段的頻率上限百分比；`per_cluster` 有對應 policy 時優先使用。
pub fn stage_cap_pct(
    stage_cap: u32,
    per_cluster: Option<&std::collections::BTreeMap<String, u32>>,
    policy: u32,
) -> u32 {
    let key = policy.to_string();
    per_cluster
        .and_then(|map| map.get(&key).copied())
        .unwrap_or(stage_cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: [f64; 4] = [45.0, 55.0, 65.0, 75.0];

    #[test]
    fn below_first_threshold_stays_at_stage_zero() {
        let mut tracker = CurveTracker::new();
        assert!(tracker.update(&T, 40.0, 3.0, 1_000).is_none());
        assert_eq!(tracker.active, 0);
    }

    #[test]
    fn rising_temperature_can_jump_multiple_stages() {
        let mut tracker = CurveTracker::new();
        let transition = tracker.update(&T, 68.0, 3.0, 1_000).expect("應切換");
        assert_eq!(transition.from, 0);
        assert_eq!(transition.to, 2);
        assert_eq!(tracker.active, 2);
    }

    #[test]
    fn cooling_requires_hysteresis_and_one_step_at_a_time() {
        let mut tracker = CurveTracker::new();
        tracker.set_stage(3, 0);
        // 75 -> 需要 <= 75-3=72 才降；74 不降。
        assert!(tracker.update(&T, 74.0, 3.0, 10_000).is_none());
        // 72 降一階到 2。
        let down = tracker.update(&T, 72.0, 3.0, 10_500).expect("應降階");
        assert_eq!(down.to, 2);
        // 間隔不足：即使溫度再低也不切換。
        assert!(tracker.update(&T, 50.0, 3.0, 10_600).is_none());
        // 間隔足夠：再降一階（65-3=62，50 符合）。
        let down_again = tracker.update(&T, 50.0, 3.0, 11_000).expect("應再降階");
        assert_eq!(down_again.to, 1);
    }

    #[test]
    fn minimum_interval_blocks_rapid_changes() {
        let mut tracker = CurveTracker::new();
        assert!(tracker.update(&T, 60.0, 3.0, 1_000).is_some());
        assert!(tracker.update(&T, 80.0, 3.0, 1_100).is_none());
        assert_eq!(tracker.active, 1);
        assert!(tracker.update(&T, 80.0, 3.0, 1_600).is_some());
        assert_eq!(tracker.active, 3);
    }

    #[test]
    fn empty_thresholds_reset_to_zero() {
        let mut tracker = CurveTracker::new();
        tracker.set_stage(2, 5);
        assert!(tracker.update(&[], 99.0, 3.0, 10).is_none());
        assert_eq!(tracker.active, 0);
    }

    #[test]
    fn thresholds_and_caps_helpers() {
        let stages = [45.0, 55.0, 65.0];
        assert_eq!(
            thresholds_from_stages(&stages, |value| *value),
            vec![45.0, 55.0, 65.0]
        );
        let mut map = std::collections::BTreeMap::new();
        map.insert("4".to_string(), 70);
        assert_eq!(stage_cap_pct(85, Some(&map), 4), 70);
        assert_eq!(stage_cap_pct(85, Some(&map), 7), 85);
        assert_eq!(stage_cap_pct(85, None, 0), 85);
    }
}
