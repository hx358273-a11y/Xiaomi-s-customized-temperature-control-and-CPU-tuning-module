//! 安全熔斷（Hardware Failsafe）：不可關閉的最後防線。
//!
//! 契約 §9.2 的狀態機：
//! `idle → arming（持續超標計時）→ cooling（已觸發、降頻限流）→ released（降回並持續）`。
//! 「triggered」是觸發的那一瞬間，本實作以 [`FailsafeAction::triggered`] 表達，
//! 狀態直接進入 `cooling`，避免多一個只有一 tick 的狀態造成判讀困難。
//!
//! 重要語意：
//! - 熔斷**不受任何設定關閉**，只能調 tier 與安全範圍內閾值；
//! - 觸發後立即退出旁路（`exit_bypass=true`），並封鎖重新進入一段時間；
//! - 冷卻解除需要「低於閾值 − release_delta_c」且持續 `release_hold_s`；
//! - 若降頻後仍在升溫，`escalated` 只會設定一次，交由上層進一步關核/降 GPU。
//!
//! 本模組純函式化：輸入 [`Temps`] 與 [`FailsafeSection`]，不直接讀檔或寫節點。

use crate::config::FailsafeSection;
use crate::telemetry::{Telemetry, CPU_GPU_CATEGORIES};

/// 保守檔相對標準檔的閾值下修量（°C）。
pub const CONSERVATIVE_DELTA_C: f64 = 2.0;

/// 熔斷階段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailsafePhase {
    /// 正常。
    Idle,
    /// 持續超標計時中。
    Arming,
    /// 已觸發（短暫狀態，通常立即進入 cooling）。
    Triggered,
    /// 冷卻鎖定：已降頻/限流，等待降回。
    Cooling,
    /// 已解除降頻（旁路仍維持退出）。
    Released,
}

impl FailsafePhase {
    /// 對外字串（`status.thermal.failsafe.state`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Arming => "arming",
            Self::Triggered => "triggered",
            Self::Cooling => "cooling",
            Self::Released => "released",
        }
    }
}

/// 觸發原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailsafeReason {
    /// CPU 溫度。
    Cpu,
    /// GPU 溫度。
    Gpu,
    /// 電池溫度。
    Battery,
}

impl FailsafeReason {
    /// 對外字串（`status.thermal.failsafe.reason`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu_temp",
            Self::Gpu => "gpu_temp",
            Self::Battery => "battery_temp",
        }
    }
}

/// 三個溫度來源（缺值代表該感測器不存在或讀不到）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Temps {
    /// CPU 各叢集最高溫（不含 GPU）。
    pub cpu_c: Option<f64>,
    /// GPU 溫度。
    pub gpu_c: Option<f64>,
    /// 電池溫度。
    pub battery_c: Option<f64>,
}

impl Temps {
    /// 由遙測快照取出三個溫度。
    pub fn from_telemetry(tele: &Telemetry) -> Self {
        let cpu_categories: Vec<&str> = CPU_GPU_CATEGORIES
            .iter()
            .copied()
            .filter(|category| *category != "gpu")
            .collect();
        Self {
            cpu_c: tele.max_temp_in(&cpu_categories),
            gpu_c: tele.max_temp_in(&["gpu"]),
            battery_c: tele.battery_temp(),
        }
    }

    /// 三者中的最高溫（存在的才比較）。
    pub fn hottest(&self) -> Option<f64> {
        [self.cpu_c, self.gpu_c, self.battery_c]
            .into_iter()
            .flatten()
            .reduce(f64::max)
    }
}

/// 實際生效的閾值（保守檔會下修）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// CPU 閾值（°C）。
    pub cpu_c: f64,
    /// GPU 閾值（°C）。
    pub gpu_c: f64,
    /// 電池閾值（°C）。
    pub battery_c: f64,
    /// 持續秒數。
    pub duration_s: u32,
}

/// 依 tier 計算生效閾值。
pub fn thresholds(cfg: &FailsafeSection) -> Thresholds {
    if cfg.tier == "conservative" {
        Thresholds {
            cpu_c: (cfg.cpu_temp_c - CONSERVATIVE_DELTA_C).max(80.0),
            gpu_c: (cfg.gpu_temp_c - CONSERVATIVE_DELTA_C).max(80.0),
            battery_c: (cfg.battery_temp_c - CONSERVATIVE_DELTA_C).max(40.0),
            duration_s: cfg.duration_s.saturating_sub(1).max(3),
        }
    } else {
        Thresholds {
            cpu_c: cfg.cpu_temp_c,
            gpu_c: cfg.gpu_temp_c,
            battery_c: cfg.battery_temp_c,
            duration_s: cfg.duration_s,
        }
    }
}

/// 熔斷狀態。
#[derive(Debug, Clone, PartialEq)]
pub struct FailsafeState {
    /// 目前階段。
    pub phase: FailsafePhase,
    /// arming 開始時間。
    pub arm_since_ms: u64,
    /// 觸發時間（本次）。
    pub trigger_ms: u64,
    /// 冷卻鎖定開始時間。
    pub cooling_start_ms: u64,
    /// 降回計時開始時間（0 表示尚未開始）。
    pub release_since_ms: u64,
    /// 觸發原因。
    pub reason: Option<FailsafeReason>,
    /// 觸發當時的最高溫。
    pub trigger_temp_c: f64,
    /// 是否已升級（關核/最低 GPU）。
    pub escalated: bool,
    /// 最近一次觸發時間（用於旁路封鎖）。
    pub last_trigger_ms: u64,
}

impl Default for FailsafeState {
    fn default() -> Self {
        Self {
            phase: FailsafePhase::Idle,
            arm_since_ms: 0,
            trigger_ms: 0,
            cooling_start_ms: 0,
            release_since_ms: 0,
            reason: None,
            trigger_temp_c: 0.0,
            escalated: false,
            last_trigger_ms: 0,
        }
    }
}

impl FailsafeState {
    /// 是否正在冷卻鎖定。
    pub fn is_cooling(&self) -> bool {
        self.phase == FailsafePhase::Cooling || self.phase == FailsafePhase::Triggered
    }

    /// 是否已觸發過（含 released）。
    pub fn has_triggered(&self) -> bool {
        self.last_trigger_ms != 0
    }

    /// 距離可以重新進入旁路還剩幾秒（0 表示可進入）。
    pub fn bypass_block_remaining_s(&self, cfg: &FailsafeSection, now_ms: u64) -> u32 {
        if self.last_trigger_ms == 0 {
            return 0;
        }
        let block_until = self
            .last_trigger_ms
            .saturating_add(u64::from(cfg.reentry_block_s) * 1_000);
        if now_ms >= block_until {
            return 0;
        }
        ((block_until - now_ms).div_ceil(1_000)) as u32
    }

    /// 回到初始狀態（重開機或使用者手動 reset）。
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// 一次評估的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailsafeAction {
    /// 本次剛觸發（需要執行還原旁路、降頻、限流）。
    pub triggered: bool,
    /// 本次剛解除冷卻鎖定。
    pub released: bool,
    /// 本次升級（關核/最低 GPU）。
    pub escalated: bool,
    /// 需要退出旁路。
    pub exit_bypass: bool,
    /// 評估後的階段。
    pub phase: FailsafePhase,
    /// 觸發原因。
    pub reason: Option<FailsafeReason>,
}

impl FailsafeAction {
    fn none(phase: FailsafePhase) -> Self {
        Self {
            triggered: false,
            released: false,
            escalated: false,
            exit_bypass: false,
            phase,
            reason: None,
        }
    }
}

fn over(temp: Option<f64>, threshold: f64) -> bool {
    temp.is_some_and(|value| value >= threshold)
}

fn under_release(temp: Option<f64>, threshold: f64, delta: f64) -> bool {
    temp.map_or(true, |value| value <= threshold - delta)
}

/// 評估一次熔斷狀態。
pub fn evaluate(
    cfg: &FailsafeSection,
    temps: &Temps,
    state: &mut FailsafeState,
    now_ms: u64,
) -> FailsafeAction {
    let thresholds = thresholds(cfg);
    let cpu_hot = over(temps.cpu_c, thresholds.cpu_c);
    let gpu_hot = over(temps.gpu_c, thresholds.gpu_c);
    let battery_hot = over(temps.battery_c, thresholds.battery_c);
    let any_hot = cpu_hot || gpu_hot || battery_hot;
    let reason = if battery_hot {
        Some(FailsafeReason::Battery)
    } else if gpu_hot {
        Some(FailsafeReason::Gpu)
    } else if cpu_hot {
        Some(FailsafeReason::Cpu)
    } else {
        None
    };
    let hottest = temps.hottest().unwrap_or(0.0);

    match state.phase {
        FailsafePhase::Idle | FailsafePhase::Released => {
            if any_hot {
                state.phase = FailsafePhase::Arming;
                state.arm_since_ms = now_ms;
                state.reason = reason;
                state.trigger_temp_c = hottest;
            }
            FailsafeAction::none(state.phase)
        }
        FailsafePhase::Arming => {
            if !any_hot {
                state.phase = FailsafePhase::Idle;
                state.arm_since_ms = 0;
                state.reason = None;
                return FailsafeAction::none(state.phase);
            }
            let deadline = state
                .arm_since_ms
                .saturating_add(u64::from(thresholds.duration_s) * 1_000);
            if now_ms < deadline {
                return FailsafeAction::none(state.phase);
            }
            state.phase = FailsafePhase::Cooling;
            state.trigger_ms = now_ms;
            state.last_trigger_ms = now_ms;
            state.cooling_start_ms = now_ms;
            state.release_since_ms = 0;
            state.escalated = false;
            state.reason = reason.or(state.reason);
            state.trigger_temp_c = state.trigger_temp_c.max(hottest);
            FailsafeAction {
                triggered: true,
                released: false,
                escalated: false,
                exit_bypass: true,
                phase: state.phase,
                reason: state.reason,
            }
        }
        FailsafePhase::Triggered | FailsafePhase::Cooling => {
            let mut action = FailsafeAction::none(state.phase);

            // 升級判定：觸發後仍在升溫（只在視窗內、只升級一次）。
            if !state.escalated {
                let window_end = state
                    .cooling_start_ms
                    .saturating_add(u64::from(cfg.escalate_window_s) * 1_000);
                if now_ms <= window_end && hottest >= state.trigger_temp_c + cfg.escalate_delta_c {
                    state.escalated = true;
                    action.escalated = true;
                }
            }

            // 解除判定：三個溫度都降到「閾值 − delta」以下，且持續 hold。
            let cooled = under_release(temps.cpu_c, thresholds.cpu_c, cfg.release_delta_c)
                && under_release(temps.gpu_c, thresholds.gpu_c, cfg.release_delta_c)
                && under_release(temps.battery_c, thresholds.battery_c, cfg.release_delta_c);
            if cooled {
                if state.release_since_ms == 0 {
                    state.release_since_ms = now_ms;
                }
                let hold_end = state
                    .release_since_ms
                    .saturating_add(u64::from(cfg.release_hold_s) * 1_000);
                if now_ms >= hold_end {
                    state.phase = FailsafePhase::Released;
                    state.release_since_ms = 0;
                    state.escalated = false;
                    action.released = true;
                    action.phase = state.phase;
                }
            } else {
                state.release_since_ms = 0;
            }
            action
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> FailsafeSection {
        FailsafeSection::default()
    }

    fn temps(cpu: f64, gpu: f64, battery: f64) -> Temps {
        Temps {
            cpu_c: Some(cpu),
            gpu_c: Some(gpu),
            battery_c: Some(battery),
        }
    }

    #[test]
    fn arming_then_trigger_after_duration() {
        let cfg = cfg();
        let mut state = FailsafeState::default();
        // 93°C 超過 92，開始 arming。
        let action = evaluate(&cfg, &temps(93.0, 50.0, 35.0), &mut state, 1_000);
        assert!(!action.triggered);
        assert_eq!(state.phase, FailsafePhase::Arming);
        // 未滿 3 秒：不觸發。
        let action = evaluate(&cfg, &temps(93.0, 50.0, 35.0), &mut state, 3_500);
        assert!(!action.triggered);
        // 滿 3 秒：觸發，要求退出旁路。
        let action = evaluate(&cfg, &temps(93.0, 50.0, 35.0), &mut state, 4_000);
        assert!(action.triggered);
        assert!(action.exit_bypass);
        assert_eq!(action.reason, Some(FailsafeReason::Cpu));
        assert_eq!(state.phase, FailsafePhase::Cooling);
        assert_eq!(state.trigger_temp_c, 93.0);
    }

    #[test]
    fn arming_is_cancelled_when_temperature_drops() {
        let cfg = cfg();
        let mut state = FailsafeState::default();
        evaluate(&cfg, &temps(93.0, 50.0, 35.0), &mut state, 1_000);
        assert_eq!(state.phase, FailsafePhase::Arming);
        evaluate(&cfg, &temps(80.0, 50.0, 35.0), &mut state, 2_000);
        assert_eq!(state.phase, FailsafePhase::Idle);
        assert_eq!(state.reason, None);
    }

    #[test]
    fn battery_reason_takes_priority() {
        let cfg = cfg();
        let mut state = FailsafeState::default();
        let action = evaluate(&cfg, &temps(93.0, 93.0, 49.0), &mut state, 1_000);
        assert!(!action.triggered);
        let action = evaluate(&cfg, &temps(93.0, 93.0, 49.0), &mut state, 4_000);
        assert!(action.triggered);
        assert_eq!(action.reason, Some(FailsafeReason::Battery));
    }

    #[test]
    fn release_requires_delta_and_hold() {
        let cfg = cfg();
        let mut state = FailsafeState::default();
        evaluate(&cfg, &temps(95.0, 50.0, 35.0), &mut state, 1_000);
        evaluate(&cfg, &temps(95.0, 50.0, 35.0), &mut state, 4_000);
        assert!(state.is_cooling());

        // 92-8=84：85 還不夠低。
        let action = evaluate(&cfg, &temps(85.0, 50.0, 35.0), &mut state, 5_000);
        assert!(!action.released);
        assert_eq!(state.release_since_ms, 0);

        // 83 開始計時。
        let action = evaluate(&cfg, &temps(83.0, 50.0, 35.0), &mut state, 6_000);
        assert!(!action.released);
        assert_eq!(state.release_since_ms, 6_000);

        // 未滿 10 秒。
        let action = evaluate(&cfg, &temps(83.0, 50.0, 35.0), &mut state, 15_000);
        assert!(!action.released);
        // 滿 10 秒解除。
        let action = evaluate(&cfg, &temps(83.0, 50.0, 35.0), &mut state, 16_000);
        assert!(action.released);
        assert_eq!(state.phase, FailsafePhase::Released);
        assert!(!state.escalated);
    }

    #[test]
    fn escalation_fires_once_within_window() {
        let cfg = cfg();
        let mut state = FailsafeState::default();
        evaluate(&cfg, &temps(93.0, 50.0, 35.0), &mut state, 1_000);
        evaluate(&cfg, &temps(93.0, 50.0, 35.0), &mut state, 4_000);
        // 視窗內再升 3°C（96）。
        let action = evaluate(&cfg, &temps(96.0, 50.0, 35.0), &mut state, 6_000);
        assert!(action.escalated);
        assert!(state.escalated);
        // 只升級一次。
        let action = evaluate(&cfg, &temps(99.0, 50.0, 35.0), &mut state, 7_000);
        assert!(!action.escalated);
    }

    #[test]
    fn conservative_tier_lowers_thresholds() {
        let standard = cfg();
        let mut conservative = cfg();
        conservative.tier = "conservative".to_string();
        let standard_t = thresholds(&standard);
        let conservative_t = thresholds(&conservative);
        assert_eq!(conservative_t.cpu_c, standard_t.cpu_c - 2.0);
        assert_eq!(conservative_t.battery_c, standard_t.battery_c - 2.0);
        assert_eq!(conservative_t.duration_s, 3);

        // 90°C 在標準檔不觸發、在保守檔會 arming。
        let mut state = FailsafeState::default();
        evaluate(&standard, &temps(90.0, 50.0, 35.0), &mut state, 1_000);
        assert_eq!(state.phase, FailsafePhase::Idle);
        evaluate(&conservative, &temps(90.0, 50.0, 35.0), &mut state, 1_000);
        assert_eq!(state.phase, FailsafePhase::Arming);
    }

    #[test]
    fn bypass_block_remaining_is_counted() {
        let cfg = cfg();
        let mut state = FailsafeState::default();
        evaluate(&cfg, &temps(95.0, 50.0, 35.0), &mut state, 1_000);
        evaluate(&cfg, &temps(95.0, 50.0, 35.0), &mut state, 4_000);
        assert_eq!(state.bypass_block_remaining_s(&cfg, 4_000), 60);
        assert_eq!(state.bypass_block_remaining_s(&cfg, 34_000), 30);
        assert_eq!(state.bypass_block_remaining_s(&cfg, 64_000), 0);
        assert_eq!(
            FailsafeState::default().bypass_block_remaining_s(&cfg, 0),
            0
        );
    }

    #[test]
    fn missing_sensors_do_not_trigger_or_block_release() {
        let cfg = cfg();
        let mut state = FailsafeState::default();
        let only_gpu = Temps {
            cpu_c: None,
            gpu_c: Some(95.0),
            battery_c: None,
        };
        evaluate(&cfg, &only_gpu, &mut state, 1_000);
        evaluate(&cfg, &only_gpu, &mut state, 4_000);
        assert!(state.is_cooling());
        assert_eq!(state.reason, Some(FailsafeReason::Gpu));
        // 全部都讀不到：視為已降溫，開始 hold。
        let none = Temps::default();
        let action = evaluate(&cfg, &none, &mut state, 5_000);
        assert!(!action.released);
        assert_eq!(state.release_since_ms, 5_000);
    }
}
