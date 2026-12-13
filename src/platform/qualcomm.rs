//! Qualcomm kgsl GPU 後端（`/sys/class/kgsl/kgsl-3d0`）。
//!
//! 節點差異很大（契約 §10.3 G1~G10 全為「常見/待驗證」），因此策略是：
//! 1. 優先使用 `devfreq/{min_freq,max_freq,cur_freq,governor}`（單位 Hz，最穩定）；
//! 2. 退回舊介面 `gpuclk`（Hz）與 `min_clock_mhz` / `max_clock_mhz`（MHz）；
//! 3. 都沒有就回 `E_NOT_SUPPORTED`，由上層整組停用 GPU 功能。
//!
//! 絕不使用 `force_clk_on` / `force_bus_on`（會持續耗電發熱），也預設不碰
//! `*_pwrlevel` / `thermal_pwrlevel`（語意反向且與溫控服務衝突）。

use serde::Serialize;

use crate::platform::{read_freq_khz, GpuBackend, GpuState, Khz, NoGpu};
use crate::util::fs_abstraction::Fs;
use crate::util::sysfs::{self, SnapshotSink, WriteOptions};
use crate::util::{Error, ErrorCode, Result};

/// kgsl 根目錄。
pub const KGSL_ROOT: &str = "/sys/class/kgsl/kgsl-3d0";

/// Qualcomm Adreno（kgsl）後端。
#[derive(Debug, Clone)]
pub struct QualcommGpu {
    root: String,
}

impl Default for QualcommGpu {
    fn default() -> Self {
        Self::new()
    }
}

impl QualcommGpu {
    /// 使用預設 kgsl 路徑。
    pub fn new() -> Self {
        Self {
            root: KGSL_ROOT.to_string(),
        }
    }

    /// 自訂根目錄（測試用）。
    pub fn with_root(root: impl Into<String>) -> Self {
        Self { root: root.into() }
    }

    /// 本機是否存在 kgsl 節點。
    pub fn detect(fs: &dyn Fs) -> bool {
        fs.exists(KGSL_ROOT)
    }

    fn node(&self, name: &str) -> String {
        format!("{}/{name}", self.root)
    }

    fn devfreq_node(&self, name: &str) -> String {
        format!("{}/devfreq/{name}", self.root)
    }

    fn has_devfreq_range(&self, fs: &dyn Fs) -> bool {
        fs.exists(&self.devfreq_node("min_freq")) && fs.exists(&self.devfreq_node("max_freq"))
    }

    fn parse_busy(text: &str) -> Option<f64> {
        let cleaned = text.trim().trim_end_matches('%').trim();
        let value = cleaned.parse::<f64>().ok()?;
        if !value.is_finite() {
            return None;
        }
        Some(value.clamp(0.0, 100.0))
    }

    fn read_load(&self, fs: &dyn Fs) -> Option<f64> {
        fs.read_to_string(&self.node("gpu_busy_percentage"))
            .ok()
            .and_then(|text| Self::parse_busy(&text))
    }
}

/// 在合法頻點中挑選：`ceiling=true` 取不大於 `want` 的最大值，否則取最接近值。
fn pick_legal(freqs: &[Khz], want: Khz, ceiling: bool) -> Khz {
    if freqs.is_empty() {
        return want;
    }
    if ceiling {
        let mut best = 0;
        for freq in freqs {
            if *freq <= want && *freq > best {
                best = *freq;
            }
        }
        if best > 0 {
            return best;
        }
        return freqs.iter().copied().min().unwrap_or(want);
    }
    let mut best = freqs[0];
    let mut best_diff = want.abs_diff(freqs[0]);
    for freq in freqs.iter().skip(1) {
        let diff = want.abs_diff(*freq);
        if diff < best_diff {
            best = *freq;
            best_diff = diff;
        }
    }
    best
}

impl GpuBackend for QualcommGpu {
    fn name(&self) -> &'static str {
        "qualcomm_kgsl"
    }

    fn available(&self) -> bool {
        true
    }

    fn reason(&self) -> Option<&'static str> {
        None
    }

    fn read_state(&self, fs: &dyn Fs) -> Result<GpuState> {
        let cur = read_freq_khz(fs, &self.devfreq_node("cur_freq"))
            .or_else(|_| read_freq_khz(fs, &self.node("gpuclk")))
            .unwrap_or(0);

        let min = read_freq_khz(fs, &self.devfreq_node("min_freq"))
            .ok()
            .or_else(|| {
                sysfs::read_i64(fs, &self.node("min_clock_mhz"))
                    .ok()
                    .and_then(|mhz| u32::try_from(mhz).ok())
                    .map(|mhz| mhz.saturating_mul(1_000))
            });
        let max = read_freq_khz(fs, &self.devfreq_node("max_freq"))
            .ok()
            .or_else(|| {
                sysfs::read_i64(fs, &self.node("max_clock_mhz"))
                    .ok()
                    .and_then(|mhz| u32::try_from(mhz).ok())
                    .map(|mhz| mhz.saturating_mul(1_000))
            });

        let governor = fs
            .read_to_string(&self.devfreq_node("governor"))
            .map(|text| text.trim().to_string())
            .unwrap_or_default();

        Ok(GpuState {
            cur_khz: cur,
            min_khz: min,
            max_khz: max,
            governor,
            load_pct: self.read_load(fs),
        })
    }

    fn available_freqs(&self, fs: &dyn Fs) -> Result<Vec<Khz>> {
        let path = self.devfreq_node("available_frequencies");
        if !fs.exists(&path) {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for token in sysfs::read_tokens(fs, &path)? {
            if let Ok(raw) = token.parse::<i64>() {
                out.push(crate::util::units::freq_to_khz(
                    raw,
                    crate::util::units::detect_freq_unit(raw).0,
                ));
            }
        }
        Ok(out)
    }

    fn set_range(
        &self,
        fs: &dyn Fs,
        sink: &mut dyn SnapshotSink,
        min: Khz,
        max: Khz,
    ) -> Result<()> {
        if min > max {
            return Err(Error::new(
                ErrorCode::ValueOutOfRange,
                "GPU 下限不可大於上限",
            ));
        }
        let freqs = self.available_freqs(fs).unwrap_or_default();
        let target_min = pick_legal(&freqs, min, false);
        let target_max = pick_legal(&freqs, max, true);
        if target_min > target_max {
            return Err(Error::new(
                ErrorCode::ValueOutOfRange,
                format!("校正後 GPU 範圍不合法：{target_min} > {target_max} kHz"),
            ));
        }

        if self.has_devfreq_range(fs) {
            let cur_max = read_freq_khz(fs, &self.devfreq_node("max_freq")).unwrap_or(target_max);
            let order = if target_min > cur_max {
                [("max_freq", target_max), ("min_freq", target_min)]
            } else {
                [("min_freq", target_min), ("max_freq", target_max)]
            };
            for (node, value) in order {
                write_hz(fs, sink, &self.devfreq_node(node), value)?;
            }
            return Ok(());
        }

        // 舊介面：min_clock_mhz / max_clock_mhz（MHz）。
        let min_mhz = (target_min / 1_000).max(1).to_string();
        let max_mhz = (target_max / 1_000).max(1).to_string();
        sysfs::write_node(
            fs,
            sink,
            &self.node("min_clock_mhz"),
            &min_mhz,
            WriteOptions::default(),
        )?;
        sysfs::write_node(
            fs,
            sink,
            &self.node("max_clock_mhz"),
            &max_mhz,
            WriteOptions::default(),
        )?;
        Ok(())
    }

    fn set_governor(&self, fs: &dyn Fs, sink: &mut dyn SnapshotSink, governor: &str) -> Result<()> {
        let path = self.devfreq_node("governor");
        if !fs.exists(&path) {
            return Err(Error::new(
                ErrorCode::NotSupported,
                "此機型的 kgsl 沒有 devfreq governor 節點",
            ));
        }
        sysfs::write_node(fs, sink, &path, governor, WriteOptions::default())?;
        Ok(())
    }
}

fn write_hz(fs: &dyn Fs, sink: &mut dyn SnapshotSink, path: &str, khz: Khz) -> Result<()> {
    let value = u64::from(khz).saturating_mul(1_000).to_string();
    sysfs::write_node(fs, sink, path, &value, WriteOptions::default())?;
    Ok(())
}

/// 建立後端：有 kgsl 就用 Qualcomm，否則回 [`NoGpu`]。
pub fn detect_backend(fs: &dyn Fs) -> Box<dyn GpuBackend> {
    if QualcommGpu::detect(fs) {
        Box::new(QualcommGpu::new())
    } else {
        Box::new(NoGpu::new("未偵測到 kgsl / devfreq GPU 節點"))
    }
}

/// probe 報告用的簡化結構（避免 probe 直接依賴 trait 物件欄位）。
#[derive(Debug, Clone, Serialize)]
pub struct QualcommReport {
    /// 後端名稱。
    pub backend: String,
    /// 根目錄。
    pub root: String,
    /// 目前頻率。
    pub cur_khz: Khz,
    /// 下限。
    pub min_khz: Option<Khz>,
    /// 上限。
    pub max_khz: Option<Khz>,
    /// 負載支援。
    pub load_supported: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::fs_abstraction::{Fs, MemoryFs};

    struct TestSink;
    impl SnapshotSink for TestSink {
        fn prepare_node(&mut self, fs: &dyn Fs, path: &str) -> Result<String> {
            Ok(fs.read_to_string(path)?.trim().to_string())
        }
        fn commit_node(&mut self, _fs: &dyn Fs, _path: &str, _value: &str) -> Result<()> {
            Ok(())
        }
    }

    fn kgsl_fs() -> MemoryFs {
        let fs = MemoryFs::new();
        fs.mkdir("/sys/class/kgsl/kgsl-3d0/devfreq");
        fs.put("/sys/class/kgsl/kgsl-3d0/devfreq/cur_freq", "680000000\n");
        fs.put("/sys/class/kgsl/kgsl-3d0/devfreq/min_freq", "220000000\n");
        fs.put("/sys/class/kgsl/kgsl-3d0/devfreq/max_freq", "1200000000\n");
        fs.put(
            "/sys/class/kgsl/kgsl-3d0/devfreq/governor",
            "msm-adreno-tz\n",
        );
        fs.put(
            "/sys/class/kgsl/kgsl-3d0/devfreq/available_frequencies",
            "1200000000 900000000 680000000 220000000\n",
        );
        fs.put("/sys/class/kgsl/kgsl-3d0/gpu_busy_percentage", "12 %\n");
        fs
    }

    #[test]
    fn reads_state_and_load() {
        let fs = kgsl_fs();
        let gpu = QualcommGpu::new();
        assert!(QualcommGpu::detect(&fs));
        let state = match gpu.read_state(&fs) {
            Ok(state) => state,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(state.cur_khz, 680_000);
        assert_eq!(state.max_khz, Some(1_200_000));
        assert_eq!(state.governor, "msm-adreno-tz");
        assert_eq!(state.load_pct, Some(12.0));
    }

    #[test]
    fn set_range_clamps_to_available_freqs() {
        let fs = kgsl_fs();
        let gpu = QualcommGpu::new();
        let mut sink = TestSink;
        // 要求 250MHz~1GHz：下限取最近 220MHz、上限取不大於 1GHz 的 900MHz。
        assert!(gpu.set_range(&fs, &mut sink, 250_000, 1_000_000).is_ok());
        assert_eq!(
            fs.content("/sys/class/kgsl/kgsl-3d0/devfreq/min_freq")
                .unwrap_or_default(),
            "220000000\n"
        );
        assert_eq!(
            fs.content("/sys/class/kgsl/kgsl-3d0/devfreq/max_freq")
                .unwrap_or_default(),
            "900000000\n"
        );
    }

    #[test]
    fn falls_back_to_clock_mhz_nodes() {
        let fs = MemoryFs::new();
        fs.mkdir("/sys/class/kgsl/kgsl-3d0");
        fs.put("/sys/class/kgsl/kgsl-3d0/gpuclk", "680000000\n");
        fs.put("/sys/class/kgsl/kgsl-3d0/min_clock_mhz", "220\n");
        fs.put("/sys/class/kgsl/kgsl-3d0/max_clock_mhz", "1200\n");
        let gpu = QualcommGpu::new();
        let state = match gpu.read_state(&fs) {
            Ok(state) => state,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(state.cur_khz, 680_000);
        assert_eq!(state.min_khz, Some(220_000));
        assert_eq!(state.max_khz, Some(1_200_000));
        assert_eq!(state.load_pct, None);

        let mut sink = TestSink;
        assert!(gpu.set_range(&fs, &mut sink, 300_000, 900_000).is_ok());
        assert_eq!(
            fs.content("/sys/class/kgsl/kgsl-3d0/min_clock_mhz")
                .unwrap_or_default(),
            "300\n"
        );
    }

    #[test]
    fn busy_percentage_parsing_is_safe() {
        assert_eq!(QualcommGpu::parse_busy("12 %"), Some(12.0));
        assert_eq!(QualcommGpu::parse_busy(" 7% "), Some(7.0));
        assert_eq!(QualcommGpu::parse_busy("n/a"), None);
        assert_eq!(QualcommGpu::parse_busy("250 %"), Some(100.0));
    }

    #[test]
    fn governor_requires_devfreq_node() {
        let fs = MemoryFs::new();
        fs.mkdir("/sys/class/kgsl/kgsl-3d0");
        let gpu = QualcommGpu::new();
        let mut sink = TestSink;
        let err = match gpu.set_governor(&fs, &mut sink, "msm-adreno-tz") {
            Ok(_) => panic!("不應成功"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::NotSupported);
    }
}
