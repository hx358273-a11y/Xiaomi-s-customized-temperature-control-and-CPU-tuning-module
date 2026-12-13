//! 場景：依前台應用切換設定，並把「場景」轉成 resolver 的輸入。
//!
//! 契約 §4.5、§9.3：
//! - 前台應用穩定 ≥ `debounce_ms` 才套用；
//! - 通知列、輸入法、系統對話框等瞬態前台由 `ignore_pkgs` 忽略；
//! - 離開應用**立即**還原（affinity、叢集、GPU），但回到全域規則要等新應用穩定；
//! - 熔斷永遠優先（在 resolver 內處理，不在這裡）。
//!
//! 本模組保持「純狀態機 + 純查表」，實際寫入由 daemon 依 `SceneAction` 執行。

pub mod affinity;
pub mod foreground;

use crate::config::{AppRule, Profile};
use crate::control::ThermalMode;

/// 預設防抖（ms）。
pub const DEFAULT_DEBOUNCE_MS: u64 = 800;

/// 場景狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScenePhase {
    /// 沒有候選。
    #[default]
    Idle,
    /// 候選應用穩定計時中。
    Pending,
    /// 已套用。
    Applied,
}

/// 場景狀態機。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SceneState {
    /// 目前階段。
    pub phase: ScenePhase,
    /// 候選包名。
    pub candidate: Option<String>,
    /// 候選開始時間（ms）。
    pub candidate_since_ms: u64,
    /// 目前套用的包名。
    pub applied: Option<String>,
}

/// 狀態機的輸出。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SceneAction {
    /// 要套用的包名（防抖完成時）。
    pub apply: Option<String>,
    /// 是否要立即還原上一個應用（離開時）。
    pub restore_previous: bool,
}

/// 觀察一次前台，更新狀態機。
pub fn observe(
    state: &mut SceneState,
    detected: Option<&str>,
    ignore_pkgs: &[String],
    debounce_ms: u64,
    now_ms: u64,
) -> SceneAction {
    let Some(pkg) = detected else {
        // 抓不到前台（例如剛回到桌面過渡期）：維持現狀，不切回全域。
        return SceneAction::default();
    };
    if ignore_pkgs.iter().any(|ignored| ignored == pkg) {
        return SceneAction::default();
    }

    match state.candidate.as_deref() {
        None => {
            state.candidate = Some(pkg.to_string());
            state.candidate_since_ms = now_ms;
            state.phase = ScenePhase::Pending;
            SceneAction::default()
        }
        Some(current) if current == pkg => {
            if state.applied.as_deref() == Some(pkg) {
                return SceneAction::default();
            }
            if now_ms < state.candidate_since_ms.saturating_add(debounce_ms) {
                return SceneAction::default();
            }
            state.applied = Some(pkg.to_string());
            state.phase = ScenePhase::Applied;
            SceneAction {
                apply: Some(pkg.to_string()),
                restore_previous: false,
            }
        }
        Some(_) => {
            // 換應用了：先還原上一個（立即），再為新應用重新計時。
            let restore = state.applied.is_some();
            state.applied = None;
            state.candidate = Some(pkg.to_string());
            state.candidate_since_ms = now_ms;
            state.phase = ScenePhase::Pending;
            SceneAction {
                apply: None,
                restore_previous: restore,
            }
        }
    }
}

/// 找出某包名的啟用規則（沒有則 `None`，代表套用全域）。
pub fn find_rule<'a>(profile: &'a Profile, pkg: Option<&str>) -> Option<&'a AppRule> {
    let pkg = pkg?;
    profile
        .scene
        .rules
        .iter()
        .find(|rule| rule.enabled && rule.pkg == pkg)
}

/// 實際生效的模式：應用規則可覆寫全域模式。
pub fn mode_for(profile: &Profile, rule: Option<&AppRule>) -> ThermalMode {
    let base = ThermalMode::parse(&profile.thermal.mode).unwrap_or(ThermalMode::Stock);
    rule.and_then(|rule| rule.thermal_mode.as_deref())
        .and_then(ThermalMode::parse)
        .unwrap_or(base)
}

/// 該應用在前台時是否要維持滅屏高頻巡檢。
pub fn keep_scan_while_screen_off(rule: Option<&AppRule>) -> bool {
    rule.is_some_and(|rule| rule.disable_screen_off_scan)
}

/// 該應用是否啟用綁核。
pub fn affinity_enabled(profile: &Profile, rule: Option<&AppRule>) -> bool {
    profile.affinity.enabled && rule.is_some_and(|rule| rule.enabled && rule.affinity.enabled)
}

/// 回傳此規則的執行緒規則（沒有則空）。
pub fn thread_rules(rule: Option<&AppRule>) -> &[crate::config::ThreadRule] {
    rule.map(|rule| rule.affinity.thread_rules.as_slice())
        .unwrap_or(&[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Profile;

    fn profile_with_rule() -> Profile {
        let mut profile = Profile::default();
        profile.scene.rules = vec![AppRule {
            pkg: "com.example.game".to_string(),
            thermal_mode: Some("custom".to_string()),
            ..AppRule::default()
        }];
        profile
    }

    #[test]
    fn debounce_before_applying() {
        let mut state = SceneState::default();
        let ignore: Vec<String> = Vec::new();
        let action = observe(&mut state, Some("com.example.game"), &ignore, 800, 1_000);
        assert!(action.apply.is_none());
        assert_eq!(state.phase, ScenePhase::Pending);

        let action = observe(&mut state, Some("com.example.game"), &ignore, 800, 1_500);
        assert!(action.apply.is_none());

        let action = observe(&mut state, Some("com.example.game"), &ignore, 800, 1_800);
        assert_eq!(action.apply.as_deref(), Some("com.example.game"));
        assert_eq!(state.phase, ScenePhase::Applied);
        assert_eq!(state.applied.as_deref(), Some("com.example.game"));

        // 已套用：不會重複套用。
        let action = observe(&mut state, Some("com.example.game"), &ignore, 800, 5_000);
        assert!(action.apply.is_none());
    }

    #[test]
    fn switching_app_restores_previous_immediately() {
        let mut state = SceneState::default();
        let ignore: Vec<String> = Vec::new();
        observe(&mut state, Some("com.example.game"), &ignore, 800, 1_000);
        observe(&mut state, Some("com.example.game"), &ignore, 800, 1_800);

        let action = observe(&mut state, Some("com.miui.home"), &ignore, 800, 2_000);
        assert!(action.restore_previous);
        assert!(action.apply.is_none());
        assert_eq!(state.applied, None);

        let action = observe(&mut state, Some("com.miui.home"), &ignore, 800, 2_800);
        assert_eq!(action.apply.as_deref(), Some("com.miui.home"));
        assert!(!action.restore_previous);
    }

    #[test]
    fn transient_foreground_is_ignored() {
        let mut state = SceneState::default();
        let ignore = vec!["com.android.systemui".to_string()];
        observe(&mut state, Some("com.example.game"), &ignore, 800, 1_000);
        observe(&mut state, Some("com.example.game"), &ignore, 800, 1_800);
        let action = observe(
            &mut state,
            Some("com.android.systemui"),
            &ignore,
            800,
            2_000,
        );
        assert!(action.apply.is_none());
        assert!(!action.restore_previous);
        assert_eq!(state.applied.as_deref(), Some("com.example.game"));
    }

    #[test]
    fn missing_foreground_keeps_state() {
        let mut state = SceneState::default();
        let ignore: Vec<String> = Vec::new();
        observe(&mut state, Some("com.example.game"), &ignore, 800, 1_000);
        observe(&mut state, Some("com.example.game"), &ignore, 800, 1_800);
        let action = observe(&mut state, None, &ignore, 800, 2_000);
        assert!(action.apply.is_none());
        assert!(!action.restore_previous);
        assert_eq!(state.applied.as_deref(), Some("com.example.game"));
    }

    #[test]
    fn rules_and_modes() {
        let profile = profile_with_rule();
        let rule = find_rule(&profile, Some("com.example.game"));
        assert!(rule.is_some());
        assert!(find_rule(&profile, Some("com.other.app")).is_none());
        assert!(find_rule(&profile, None).is_none());

        // 全域是 stock，應用規則覆寫成 custom。
        assert_eq!(mode_for(&profile, rule), ThermalMode::Custom);
        assert_eq!(mode_for(&profile, None), ThermalMode::Stock);

        let mut disabled = profile.clone();
        disabled.scene.rules[0].enabled = false;
        assert!(find_rule(&disabled, Some("com.example.game")).is_none());
    }

    #[test]
    fn affinity_helpers() {
        let profile = profile_with_rule();
        let rule = find_rule(&profile, Some("com.example.game"));
        assert!(!affinity_enabled(&profile, rule), "規則預設沒開啟綁核");
        assert!(thread_rules(rule).is_empty());
        assert!(!keep_scan_while_screen_off(rule));
    }
}
