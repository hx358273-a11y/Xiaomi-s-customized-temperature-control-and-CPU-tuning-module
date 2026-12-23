//! 反系統覆寫（Anti-Override）：守住使用者鎖定的節點。
//!
//! 契約 §4.4 的三層設計：
//! - **L1 守護巡檢**（預設開）：週期讀取被鎖定的節點，被改掉就寫回；
//!   同一節點 10 秒內被改超過 `max_hits_per_10s` 次 → 判定拉鋸，退避一段時間，
//!   避免與系統服務形成高頻搶寫風暴。
//! - **L2 權限標記**（選用）：寫入後 chmod 0444，只對非 root 進程有效。
//! - **L3 影子檔 bind mount**（選用、逐節點）：由 `util::mount` 執行，這裡只負責
//!   資格檢查與影子路徑命名。
//!
//! 本模組刻意不自己寫節點：`scan` 只回傳「哪些節點需要寫回、目前值與目標值」，
//! 由 daemon 用 `sysfs::write_node` 執行，確保「寫入一定要經過快照」不被繞過。

use std::collections::{BTreeMap, VecDeque};

use crate::config::AntiOverrideSection;
use crate::util::fs_abstraction::{normalize_abs, Fs};
use crate::util::{Error, ErrorCode, Result};

/// 拉鋸判定視窗（10 秒）。
pub const HIT_WINDOW_MS: u64 = 10_000;
/// 同時鎖定的節點上限（契約 §4.4「通常 < 30 個」）。
pub const MAX_LOCKED_NODES: usize = 30;
/// 影子檔根目錄。
pub const SHADOW_ROOT: &str = "/data/adb/hyper_core_tuner/shadow";

/// 被鎖定的節點。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedNode {
    /// 節點路徑。
    pub path: String,
    /// 期望值。
    pub desired: String,
    /// 累計被覆寫次數。
    pub hits_total: u64,
    /// 最後一次發現被改的時間。
    pub last_hit_ms: u64,
    /// 退避結束時間（0 表示沒有退避）。
    pub backoff_until_ms: u64,
    recent_hits: VecDeque<u64>,
}

impl LockedNode {
    /// 近 10 秒內被覆寫次數。
    pub fn hits_in_window(&self, now_ms: u64) -> usize {
        let cutoff = now_ms.saturating_sub(HIT_WINDOW_MS);
        self.recent_hits
            .iter()
            .filter(|stamp| **stamp >= cutoff)
            .count()
    }
}

/// 需要寫回的節點。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteOp {
    /// 路徑。
    pub path: String,
    /// 目前值。
    pub current: String,
    /// 期望值。
    pub desired: String,
}

/// 反覆寫管理器。
#[derive(Debug, Default)]
pub struct AntiOverride {
    locked: BTreeMap<String, LockedNode>,
    notes: Vec<String>,
}

impl AntiOverride {
    /// 建立空的管理器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 鎖定一個節點（重複鎖定會更新期望值）。
    pub fn lock(&mut self, path: &str, desired: impl Into<String>) -> Result<()> {
        if !crate::control::tuner::is_lockable_node(path) {
            return Err(Error::new(
                ErrorCode::BadArg,
                format!("此節點不適合鎖定（唯讀或高頻變動）：{path}"),
            ));
        }
        let normalized = normalize_abs(path)?;
        if !self.locked.contains_key(&normalized) && self.locked.len() >= MAX_LOCKED_NODES {
            return Err(Error::new(
                ErrorCode::BadArg,
                format!("同時最多鎖定 {MAX_LOCKED_NODES} 個節點"),
            ));
        }
        let desired = desired.into();
        match self.locked.get_mut(&normalized) {
            Some(node) => node.desired = desired,
            None => {
                self.locked.insert(
                    normalized.clone(),
                    LockedNode {
                        path: normalized,
                        desired,
                        hits_total: 0,
                        last_hit_ms: 0,
                        backoff_until_ms: 0,
                        recent_hits: VecDeque::new(),
                    },
                );
            }
        }
        Ok(())
    }

    /// 解除鎖定。
    pub fn unlock(&mut self, path: &str) {
        if let Ok(normalized) = normalize_abs(path) {
            self.locked.remove(&normalized);
        }
    }

    /// 清空全部鎖定。
    pub fn clear(&mut self) {
        self.locked.clear();
    }

    /// 已鎖定節點數。
    pub fn len(&self) -> usize {
        self.locked.len()
    }

    /// 是否沒有任何鎖定。
    pub fn is_empty(&self) -> bool {
        self.locked.is_empty()
    }

    /// 走訪所有鎖定節點。
    pub fn nodes(&self) -> impl Iterator<Item = &LockedNode> {
        self.locked.values()
    }

    /// 取得單一節點。
    pub fn node(&self, path: &str) -> Option<&LockedNode> {
        self.locked.get(path)
    }

    /// 累計被覆寫次數。
    pub fn total_hits(&self) -> u64 {
        self.locked.values().map(|node| node.hits_total).sum()
    }

    /// 近 10 秒的總覆寫次數（UI 顯示用）。
    pub fn hits_in_window(&self, now_ms: u64) -> u64 {
        self.locked
            .values()
            .map(|node| node.hits_in_window(now_ms) as u64)
            .sum()
    }

    /// 是否有任何節點正在退避。
    pub fn any_backoff(&self, now_ms: u64) -> bool {
        self.locked
            .values()
            .any(|node| node.backoff_until_ms > now_ms)
    }

    /// 目前正在退避的節點路徑（含冷卻中的）。
    pub fn backoff_paths(&self, now_ms: u64) -> Vec<String> {
        self.locked
            .values()
            .filter(|node| node.backoff_until_ms > now_ms)
            .map(|node| node.path.clone())
            .collect()
    }

    /// 取出並清空診斷訊息。
    pub fn drain_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// 掃描一次：回傳需要寫回的節點。
    ///
    /// 讀不到的節點（可能離線）直接跳過；被拉鋸的節點進入退避且不回寫。
    pub fn scan(&mut self, fs: &dyn Fs, cfg: &AntiOverrideSection, now_ms: u64) -> Vec<RewriteOp> {
        if !cfg.layer1.enabled {
            return Vec::new();
        }
        let mut ops = Vec::new();
        let mut backoff_notes = Vec::new();
        for node in self.locked.values_mut() {
            if now_ms < node.backoff_until_ms {
                continue;
            }
            let Ok(text) = fs.read_to_string(&node.path) else {
                continue;
            };
            let current = text.trim().to_string();
            if current == node.desired {
                continue;
            }
            node.hits_total = node.hits_total.saturating_add(1);
            node.last_hit_ms = now_ms;
            node.recent_hits.push_back(now_ms);
            let cutoff = now_ms.saturating_sub(HIT_WINDOW_MS);
            while node
                .recent_hits
                .front()
                .is_some_and(|stamp| *stamp < cutoff)
            {
                node.recent_hits.pop_front();
            }
            if node.recent_hits.len() as u32 > cfg.layer1.max_hits_per_10s {
                node.backoff_until_ms =
                    now_ms.saturating_add(u64::from(cfg.layer1.backoff_s) * 1_000);
                node.recent_hits.clear();
                backoff_notes.push(format!(
                    "{} 在 10 秒內被覆寫超過 {} 次，暫停回寫 {} 秒",
                    node.path, cfg.layer1.max_hits_per_10s, cfg.layer1.backoff_s
                ));
                continue;
            }
            ops.push(RewriteOp {
                path: node.path.clone(),
                current,
                desired: node.desired.clone(),
            });
        }
        self.notes.extend(backoff_notes);
        ops
    }
}

/// 影子檔路徑：把目標路徑的 `/` 換成 `_`，放在模組資料目錄下。
pub fn shadow_path(target: &str) -> Result<String> {
    let normalized = normalize_abs(target)?;
    if !normalized.starts_with("/vendor/") && !normalized.starts_with("/odm/") {
        return Err(Error::new(
            ErrorCode::BadArg,
            format!("只允許為 /vendor、/odm 下的溫控設定建立影子檔：{normalized}"),
        ));
    }
    let name = normalized.trim_start_matches('/').replace('/', "_");
    Ok(format!("{SHADOW_ROOT}/{name}"))
}

/// L3 資格檢查：逐節點啟用、目標在允許目錄、節點已鎖定。
pub fn layer3_ready(cfg: &AntiOverrideSection, target: &str) -> bool {
    if !cfg.layer3.enabled {
        return false;
    }
    let in_list = cfg.layer3.nodes.iter().any(|node| node == target);
    let allowed = target.starts_with("/vendor/etc/") || target.starts_with("/odm/etc/");
    in_list && allowed
}

/// L3 的安全前提：daemon 必須位於全域 mount namespace。
pub fn layer3_namespace_ok() -> bool {
    crate::util::mount::is_global_mount_ns()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AntiOverrideSection, Layer1Config, Layer3Config};
    use crate::util::fs_abstraction::MemoryFs;

    const NODE: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq";

    fn fast_cfg(max_hits: u32) -> AntiOverrideSection {
        AntiOverrideSection {
            layer1: Layer1Config {
                max_hits_per_10s: max_hits,
                backoff_s: 30,
                ..Layer1Config::default()
            },
            ..AntiOverrideSection::default()
        }
    }

    fn fs_with(value: &str) -> MemoryFs {
        let fs = MemoryFs::new();
        fs.mkdir("/sys/devices/system/cpu/cpufreq/policy0");
        fs.put(NODE, value);
        fs
    }

    #[test]
    fn detects_and_reports_rewrites() {
        let fs = fs_with("3000000\n");
        let cfg = fast_cfg(50);
        let mut anti = AntiOverride::new();
        assert!(anti.lock(NODE, "2600000").is_ok());
        let ops = anti.scan(&fs, &cfg, 1_000);
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].desired, "2600000");
        assert_eq!(ops[0].current, "3000000");
        assert_eq!(anti.total_hits(), 1);

        // 值已是目標：不應回寫。
        let fs = fs_with("2600000\n");
        let ops = anti.scan(&fs, &cfg, 2_000);
        assert!(ops.is_empty());
    }

    #[test]
    fn disabled_layer1_does_nothing() {
        let fs = fs_with("3000000\n");
        let mut cfg = fast_cfg(2);
        cfg.layer1.enabled = false;
        let mut anti = AntiOverride::new();
        assert!(anti.lock(NODE, "2600000").is_ok());
        assert!(anti.scan(&fs, &cfg, 1_000).is_empty());
        assert_eq!(anti.total_hits(), 0);
    }

    #[test]
    fn tug_of_war_triggers_backoff() {
        let fs = fs_with("3000000\n");
        let cfg = fast_cfg(2);
        let mut anti = AntiOverride::new();
        assert!(anti.lock(NODE, "2600000").is_ok());
        assert_eq!(anti.scan(&fs, &cfg, 1_000).len(), 1);
        assert_eq!(anti.scan(&fs, &cfg, 2_000).len(), 1);
        // 第三次超過門檻 → 退避，不再回寫。
        assert!(anti.scan(&fs, &cfg, 3_000).is_empty());
        assert!(anti.any_backoff(3_000));
        let notes = anti.drain_notes();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("暫停回寫"));
        assert_eq!(anti.scan(&fs, &cfg, 4_000).len(), 0);

        // 退避結束（3_000 + 30_000）後恢復。
        assert_eq!(anti.scan(&fs, &cfg, 33_000).len(), 1);
        assert!(!anti.any_backoff(33_000));
    }

    #[test]
    fn rejects_unlockable_nodes_and_respects_limit() {
        let mut anti = AntiOverride::new();
        assert_eq!(
            anti.lock("/sys/class/thermal/thermal_zone0/temp", "1")
                .err()
                .map(|err| err.code),
            Some(ErrorCode::BadArg)
        );
        assert_eq!(
            anti.lock(
                "/sys/devices/system/cpu/cpufreq/policy0/scaling_cur_freq",
                "1"
            )
            .err()
            .map(|err| err.code),
            Some(ErrorCode::BadArg)
        );
        for index in 0..MAX_LOCKED_NODES {
            assert!(anti
                .lock(
                    &format!("/sys/devices/system/cpu/cpufreq/policy{index}/scaling_max_freq"),
                    "1"
                )
                .is_ok());
        }
        assert_eq!(
            anti.lock(
                "/sys/devices/system/cpu/cpufreq/policy99/scaling_max_freq",
                "1"
            )
            .err()
            .map(|err| err.code),
            Some(ErrorCode::BadArg)
        );
    }

    #[test]
    fn unlock_and_clear() {
        let mut anti = AntiOverride::new();
        assert!(anti.lock(NODE, "1").is_ok());
        assert_eq!(anti.len(), 1);
        anti.unlock(NODE);
        assert!(anti.is_empty());
        assert!(anti.lock(NODE, "1").is_ok());
        anti.clear();
        assert!(anti.is_empty());
    }

    #[test]
    fn shadow_paths_are_sanitized() {
        assert_eq!(
            shadow_path("/vendor/etc/thermal-engine.conf").unwrap_or_default(),
            "/data/adb/hyper_core_tuner/shadow/vendor_etc_thermal-engine.conf"
        );
        assert_eq!(
            shadow_path("/system/etc/thermal.conf")
                .err()
                .map(|err| err.code),
            Some(ErrorCode::BadArg)
        );
    }

    #[test]
    fn layer3_requires_listing_and_allowed_directory() {
        let cfg = AntiOverrideSection {
            layer3: Layer3Config {
                enabled: true,
                nodes: vec!["/vendor/etc/thermal-engine.conf".to_string()],
            },
            ..AntiOverrideSection::default()
        };
        assert!(layer3_ready(&cfg, "/vendor/etc/thermal-engine.conf"));
        assert!(!layer3_ready(&cfg, "/vendor/etc/other.conf"));
        assert!(!layer3_ready(&cfg, "/system/etc/thermal-engine.conf"));
        let mut disabled = cfg.clone();
        disabled.layer3.enabled = false;
        assert!(!layer3_ready(&disabled, "/vendor/etc/thermal-engine.conf"));
    }

    #[test]
    fn backoff_paths_lists_only_active_nodes() {
        let mut anti = AntiOverride::new();
        let path = "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq";
        assert!(anti.lock(path, "100").is_ok());
        if let Some(node) = anti.locked.get_mut(path) {
            node.backoff_until_ms = 1_000;
        }
        assert_eq!(anti.backoff_paths(500), vec![path.to_string()]);
        assert!(anti.backoff_paths(1_500).is_empty());
    }
}
