//! 聯發科（MediaTek）GPU 後端。
//!
//! ⚠ 這個平台的節點在契約 §10.3 全部標為「待驗證」，而且各代差異極大：
//! `/proc/gpufreqv2/fix_target_opp_index` 的 index 方向（0 是最高還是最低頻）
//! 沒有實機證據，寫錯可能直接鎖在最低頻或最高頻。因此本後端**預設唯讀**：
//! - 可讀取目前頻率（`/sys/kernel/ged/hal/gpu_freq`）與負載（`gpu_utilization`）；
//! - 可解析 OPP 表作為「可用頻點」顯示；
//! - `set_range` / `set_governor` 一律回 `E_NOT_SUPPORTED`，直到使用者用
//!   `probe` 回報並確認 index 方向後，才在後續版本開啟（契約 §0.2 誠實原則）。
//!
//! 這樣做的代價是 MTK 機型暫時不能鎖 GPU 頻率；換來的是不會把手機鎖死在
//! 錯誤的頻點上。

use crate::platform::{GpuBackend, GpuState, Khz};
use crate::util::fs_abstraction::Fs;
use crate::util::sysfs::{self, SnapshotSink};
use crate::util::{Error, ErrorCode, Result};

/// GED HAL 目錄。
pub const GED_HAL: &str = "/sys/kernel/ged/hal";
/// 新版 gpufreq。
pub const GPUFREQ_V2: &str = "/proc/gpufreqv2";
/// 舊版 gpufreq。
pub const GPUFREQ_V1: &str = "/proc/gpufreq";

/// MTK GPU 後端（唯讀）。
#[derive(Debug, Clone)]
pub struct MediatekGpu {
    hal: Option<String>,
    table: Option<String>,
}

impl MediatekGpu {
    /// 偵測節點；三者都不存在時回 `None`。
    pub fn detect(fs: &dyn Fs) -> Option<Self> {
        let hal = fs.exists(GED_HAL).then(|| GED_HAL.to_string());
        let table = if fs.exists(&format!("{GPUFREQ_V2}/gpu_opp_table")) {
            Some(format!("{GPUFREQ_V2}/gpu_opp_table"))
        } else if fs.exists(&format!("{GPUFREQ_V1}/gpu_opp_table")) {
            Some(format!("{GPUFREQ_V1}/gpu_opp_table"))
        } else {
            None
        };
        if hal.is_none() && table.is_none() {
            return None;
        }
        Some(Self { hal, table })
    }

    fn read_hal_i64(&self, fs: &dyn Fs, name: &str) -> Option<i64> {
        let hal = self.hal.as_deref()?;
        sysfs::read_opt_i64(fs, &format!("{hal}/{name}"))
            .ok()
            .flatten()
    }

    /// 解析 OPP 表：每行取第一個落在合理 kHz 範圍的數字；若全部像 Hz 則換算。
    fn parse_opp_table(&self, text: &str) -> Vec<Khz> {
        let mut out: Vec<Khz> = Vec::new();
        for line in text.lines() {
            let mut khz: Option<u32> = None;
            let mut hz: Option<u32> = None;
            for token in line.split_whitespace() {
                let Ok(value) = token.parse::<u64>() else {
                    continue;
                };
                if (10_000..=2_000_000).contains(&value) && khz.is_none() {
                    khz = u32::try_from(value).ok();
                } else if (10_000_000..=3_000_000_000).contains(&value) && hz.is_none() {
                    hz = u32::try_from(value / 1_000).ok();
                }
            }
            // 優先採用「像 Hz」的值：OPP 表同時含有電壓（可能落在 kHz 範圍），
            // 直接取第一個 kHz 數字會誤把電壓當頻率。
            if let Some(value) = hz.or(khz) {
                out.push(value);
            }
        }
        out.sort_unstable_by(|a, b| b.cmp(a));
        out.dedup();
        out
    }
}

impl GpuBackend for MediatekGpu {
    fn name(&self) -> &'static str {
        "mediatek_gpufreq"
    }

    fn available(&self) -> bool {
        true
    }

    fn reason(&self) -> Option<&'static str> {
        Some("MTK GPU 寫入介面未經驗證，目前僅提供唯讀監控")
    }

    fn read_state(&self, fs: &dyn Fs) -> Result<GpuState> {
        let cur = self
            .read_hal_i64(fs, "gpu_freq")
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(0);
        let load = self
            .read_hal_i64(fs, "gpu_utilization")
            .map(|value| (value as f64).clamp(0.0, 100.0));
        Ok(GpuState {
            cur_khz: cur,
            min_khz: None,
            max_khz: None,
            governor: String::new(),
            load_pct: load,
        })
    }

    fn available_freqs(&self, fs: &dyn Fs) -> Result<Vec<Khz>> {
        let Some(table) = &self.table else {
            return Ok(Vec::new());
        };
        let bytes = match fs.read_bytes(table, 256 * 1024) {
            Ok(bytes) => bytes,
            Err(err) if err.code == ErrorCode::NodeNotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let text = String::from_utf8_lossy(&bytes);
        Ok(self.parse_opp_table(&text))
    }

    fn set_range(
        &self,
        _fs: &dyn Fs,
        _sink: &mut dyn SnapshotSink,
        _min: Khz,
        _max: Khz,
    ) -> Result<()> {
        Err(Error::new(
            ErrorCode::NotSupported,
            "MTK GPU 寫入介面（fix_target_opp_index）尚未實機驗證，已停用",
        ))
    }

    fn set_governor(
        &self,
        _fs: &dyn Fs,
        _sink: &mut dyn SnapshotSink,
        _governor: &str,
    ) -> Result<()> {
        Err(Error::new(
            ErrorCode::NotSupported,
            "MTK GPU 沒有可安全寫入的調速器節點",
        ))
    }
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

    fn mtk_fs() -> MemoryFs {
        let fs = MemoryFs::new();
        fs.mkdir("/sys/kernel/ged/hal");
        fs.put("/sys/kernel/ged/hal/gpu_freq", "680000\n");
        fs.put("/sys/kernel/ged/hal/gpu_utilization", "37\n");
        fs.mkdir("/proc/gpufreqv2");
        fs.put(
            "/proc/gpufreqv2/gpu_opp_table",
            "0 1200000 75000\n1 900000 70000\n2 680000 65000\n",
        );
        fs
    }

    #[test]
    fn detects_and_reads_state() {
        let fs = mtk_fs();
        let gpu = match MediatekGpu::detect(&fs) {
            Some(gpu) => gpu,
            None => panic!("應偵測到 MTK 節點"),
        };
        assert_eq!(gpu.name(), "mediatek_gpufreq");
        assert!(gpu.available());
        assert!(gpu.reason().is_some_and(|text| text.contains("唯讀")));
        let state = match gpu.read_state(&fs) {
            Ok(state) => state,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(state.cur_khz, 680_000);
        assert_eq!(state.load_pct, Some(37.0));
        assert_eq!(state.max_khz, None);
    }

    #[test]
    fn parses_opp_table_as_khz() {
        let fs = mtk_fs();
        let gpu = match MediatekGpu::detect(&fs) {
            Some(gpu) => gpu,
            None => panic!("應偵測到"),
        };
        assert_eq!(
            gpu.available_freqs(&fs).unwrap_or_default(),
            vec![1_200_000, 900_000, 680_000]
        );

        let fs = MemoryFs::new();
        fs.mkdir("/proc/gpufreqv2");
        fs.put(
            "/proc/gpufreqv2/gpu_opp_table",
            "0 1200000000 750000\n1 900000000 700000\n",
        );
        let gpu = match MediatekGpu::detect(&fs) {
            Some(gpu) => gpu,
            None => panic!("應偵測到"),
        };
        assert_eq!(
            gpu.available_freqs(&fs).unwrap_or_default(),
            vec![1_200_000, 900_000]
        );
    }

    #[test]
    fn writes_are_disabled_by_design() {
        let fs = mtk_fs();
        let gpu = match MediatekGpu::detect(&fs) {
            Some(gpu) => gpu,
            None => panic!("應偵測到"),
        };
        let mut sink = TestSink;
        assert_eq!(
            gpu.set_range(&fs, &mut sink, 300_000, 900_000)
                .err()
                .map(|err| err.code),
            Some(ErrorCode::NotSupported)
        );
        assert_eq!(
            gpu.set_governor(&fs, &mut sink, "simple_ondemand")
                .err()
                .map(|err| err.code),
            Some(ErrorCode::NotSupported)
        );
    }

    #[test]
    fn absent_nodes_are_not_detected() {
        let fs = MemoryFs::new();
        assert!(MediatekGpu::detect(&fs).is_none());
    }
}
