//! 平台抽象：SoC 判定、CPU 叢集、GPU 後端、螢幕狀態與 cpuset。
//!
//! 核心原則（CONTRACT.md §3）：**不信任環境**。所有節點都先探測再使用，
//! 找不到就降級；`cpu0-3 / cpu4-7` 這類假設一律禁止，叢集只能用 `related_cpus` 推導。
//!
//! GPU 用 trait 隔離：Qualcomm kgsl、通用 devfreq、未來 MediaTek 各自實作；
//! 沒有可用後端時整個 GPU 功能停用，而不是報錯（`NoGpu`）。

use serde::{Deserialize, Serialize};

use crate::util::fs_abstraction::Fs;
use crate::util::sysfs::{self, SnapshotSink, WriteOptions};
use crate::util::units::{detect_freq_unit, freq_to_khz};
use crate::util::{Error, ErrorCode, Result};

pub mod mediatek;
pub mod probe;
pub mod qualcomm;

/// 頻率別名（kHz）。
pub type Khz = u32;

/// SoC 廠商分類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlatformKind {
    /// 高通。
    Qualcomm,
    /// 聯發科。
    Mediatek,
    /// 無法判定。
    Unknown,
}

/// 由屬性取得的 SoC / 裝置資訊（`probe` 輸出用）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SocInfo {
    /// `ro.soc.manufacturer`。
    pub soc_manufacturer: String,
    /// `ro.board.platform`。
    pub board_platform: String,
    /// `ro.hardware`。
    pub hardware: String,
    /// `ro.product.model`。
    pub device_model: String,
    /// `ro.product.device`。
    pub device_code: String,
    /// 內核版本（`/proc/version`）。
    pub kernel_release: String,
    /// `ro.build.version.sdk`。
    pub android_sdk: u32,
    /// `ro.build.version.release`。
    pub android_release: String,
    /// HyperOS 版本（`ro.mi.os.version.name` 或 `ro.miui.ui.version.name`）。
    pub hyperos_version: String,
    /// SELinux 模式（`enforcing` / `permissive` / `unknown`）。
    pub selinux_mode: String,
    /// daemon 是否位於全域 mount namespace。
    pub mount_ns_global: bool,
    /// Root 管理器（`kernelsu` / `apatch` / `magisk` / `unknown`）。
    pub root_provider: String,
    /// `ro.build.fingerprint`。
    pub fingerprint: String,
}

/// CPU 叢集（由 `related_cpus` 推導，禁止硬編碼）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cluster {
    /// policy 編號。
    pub policy: u32,
    /// 成員 CPU（由核心回報，可能不是連續編號）。
    pub cpus: Vec<u32>,
}

impl Cluster {
    /// 是否包含指定 CPU。
    pub fn contains(&self, cpu: u32) -> bool {
        self.cpus.contains(&cpu)
    }
}

/// GPU 狀態快照。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuState {
    /// 目前頻率（kHz）。
    pub cur_khz: Khz,
    /// 下限（kHz）；不支援時 `None`。
    pub min_khz: Option<Khz>,
    /// 上限（kHz）；不支援時 `None`。
    pub max_khz: Option<Khz>,
    /// 調速器名稱；不支援時空字串。
    pub governor: String,
    /// 負載百分比（0~100）；不支援時 `None`。
    pub load_pct: Option<f64>,
}

/// GPU 後端介面。
pub trait GpuBackend: Send + Sync {
    /// 後端名稱（`qualcomm_kgsl` / `devfreq`）。
    fn name(&self) -> &'static str;
    /// 是否可用。
    fn available(&self) -> bool;
    /// 不可用時的原因（給 UI 顯示）。
    fn reason(&self) -> Option<&'static str>;
    /// 讀取目前狀態。
    fn read_state(&self, fs: &dyn Fs) -> Result<GpuState>;
    /// 可用頻點（kHz，由大到小或原順序）。
    fn available_freqs(&self, fs: &dyn Fs) -> Result<Vec<Khz>>;
    /// 設定頻率範圍（kHz）。
    fn set_range(&self, fs: &dyn Fs, sink: &mut dyn SnapshotSink, min: Khz, max: Khz)
        -> Result<()>;
    /// 設定調速器（不支援時回 `E_NOT_SUPPORTED`）。
    fn set_governor(&self, fs: &dyn Fs, sink: &mut dyn SnapshotSink, governor: &str) -> Result<()>;
}

/// 沒有可用 GPU 後端。
#[derive(Debug, Clone, Copy)]
pub struct NoGpu {
    reason: &'static str,
}

impl NoGpu {
    /// 建立不可用的後端，並記錄原因。
    pub fn new(reason: &'static str) -> Self {
        Self { reason }
    }
}

impl GpuBackend for NoGpu {
    fn name(&self) -> &'static str {
        "none"
    }

    fn available(&self) -> bool {
        false
    }

    fn reason(&self) -> Option<&'static str> {
        Some(self.reason)
    }

    fn read_state(&self, _fs: &dyn Fs) -> Result<GpuState> {
        Err(Error::new(
            ErrorCode::NotSupported,
            "此機型沒有可用的 GPU 後端",
        ))
    }

    fn available_freqs(&self, _fs: &dyn Fs) -> Result<Vec<Khz>> {
        Ok(Vec::new())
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
            "此機型沒有可用的 GPU 後端",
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
            "此機型沒有可用的 GPU 後端",
        ))
    }
}

/// 讀取以 Hz/kHz 混合表示的頻率節點並換算為 kHz。
pub fn read_freq_khz(fs: &dyn Fs, path: &str) -> Result<Khz> {
    let raw = sysfs::read_i64(fs, path)?;
    let (unit, _uncertain) = detect_freq_unit(raw);
    Ok(freq_to_khz(raw, unit))
}

/// 把 kHz 寫入以 Hz 表示的節點（例如 kgsl 的 `*_freq`）。
fn write_freq_hz(fs: &dyn Fs, sink: &mut dyn SnapshotSink, path: &str, khz: Khz) -> Result<()> {
    let hz = u64::from(khz).saturating_mul(1_000);
    let value = hz.to_string();
    sysfs::write_node(fs, sink, path, &value, WriteOptions::default())?;
    Ok(())
}

/// 通用 devfreq GPU 後端（Mali 與部分高通機型）。
pub struct DevfreqGpu {
    root: String,
}

impl DevfreqGpu {
    /// 以 devfreq 目錄（例如 `/sys/class/devfreq/1c00000.qcom,kgsl-3d0`）建立後端。
    pub fn new(root: impl Into<String>) -> Self {
        Self { root: root.into() }
    }

    fn node(&self, name: &str) -> String {
        format!("{}/{name}", self.root)
    }
}

impl GpuBackend for DevfreqGpu {
    fn name(&self) -> &'static str {
        "devfreq"
    }

    fn available(&self) -> bool {
        true
    }

    fn reason(&self) -> Option<&'static str> {
        None
    }

    fn read_state(&self, fs: &dyn Fs) -> Result<GpuState> {
        let cur = read_freq_khz(fs, &self.node("cur_freq")).unwrap_or(0);
        let min = read_freq_khz(fs, &self.node("min_freq")).ok();
        let max = read_freq_khz(fs, &self.node("max_freq")).ok();
        let governor = fs
            .read_to_string(&self.node("governor"))
            .map(|text| text.trim().to_string())
            .unwrap_or_default();
        Ok(GpuState {
            cur_khz: cur,
            min_khz: min,
            max_khz: max,
            governor,
            load_pct: None,
        })
    }

    fn available_freqs(&self, fs: &dyn Fs) -> Result<Vec<Khz>> {
        let path = self.node("available_frequencies");
        let mut out = Vec::new();
        if fs.exists(&path) {
            for token in sysfs::read_tokens(fs, &path)? {
                if let Ok(raw) = token.parse::<i64>() {
                    let (unit, _) = detect_freq_unit(raw);
                    out.push(freq_to_khz(raw, unit));
                }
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
        let cur_max = read_freq_khz(fs, &self.node("max_freq")).unwrap_or(max);
        if min > cur_max {
            // 提高下限超過目前上限：必須先升上限，否則 EINVAL。
            write_freq_hz(fs, sink, &self.node("max_freq"), max)?;
            write_freq_hz(fs, sink, &self.node("min_freq"), min)?;
        } else {
            write_freq_hz(fs, sink, &self.node("min_freq"), min)?;
            write_freq_hz(fs, sink, &self.node("max_freq"), max)?;
        }
        Ok(())
    }

    fn set_governor(&self, fs: &dyn Fs, sink: &mut dyn SnapshotSink, governor: &str) -> Result<()> {
        sysfs::write_node(
            fs,
            sink,
            &self.node("governor"),
            governor,
            WriteOptions::default(),
        )?;
        Ok(())
    }
}

/// 螢幕狀態來源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenKind {
    /// `/sys/class/backlight/*/brightness`。
    Backlight,
    /// `/sys/class/leds/lcd-backlight/brightness`。
    Leds,
    /// `/sys/class/graphics/fb0/blank`。
    FbBlank,
    /// 全部失敗：永遠視為亮屏。
    FallbackAlwaysOn,
}

impl ScreenKind {
    /// 對外字串（`probe.screen.detect`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backlight => "backlight",
            Self::Leds => "leds",
            Self::FbBlank => "fb_blank",
            Self::FallbackAlwaysOn => "fallback_always_on",
        }
    }
}

/// 螢幕狀態來源與讀取方式。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenSource {
    /// 來源類型。
    pub kind: ScreenKind,
    /// 實際節點路徑（fallback 時為 `None`）。
    pub path: Option<String>,
}

impl ScreenSource {
    /// 目前是否亮屏。
    ///
    /// 讀取失敗一律視為「亮屏」：寧可多輪詢，也不要因為誤判滅屏而停止 failsafe。
    pub fn read_on(&self, fs: &dyn Fs) -> bool {
        let Some(path) = &self.path else {
            return true;
        };
        match sysfs::read_opt_i64(fs, path) {
            Ok(Some(value)) => match self.kind {
                ScreenKind::FbBlank => value == 0,
                _ => value > 0,
            },
            _ => true,
        }
    }
}

/// 小米 `thermal_message` 節點。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThermalMessage {
    /// 節點是否存在。
    pub present: bool,
    /// `sconfig` 路徑。
    pub path: String,
    /// 是否看起來可寫（權限位；root 實際仍可寫）。
    pub sconfig_writable: bool,
}

/// cgroup v1/v2 的 cpuset 路徑。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CpusetPaths {
    /// top-app 的 `cgroup.procs` 路徑。
    pub top_app: Option<String>,
    /// foreground 的 `cgroup.procs` 路徑（備援）。
    pub foreground: Option<String>,
    /// cgroup 版本（1 或 2）。
    pub version: u32,
}

/// 平台資訊集合。
pub struct Platform {
    /// SoC 廠商分類。
    pub kind: PlatformKind,
    /// 裝置資訊。
    pub soc: SocInfo,
    /// CPU 叢集。
    pub clusters: Vec<Cluster>,
    /// GPU 後端。
    pub gpu: Box<dyn GpuBackend>,
    /// 螢幕來源。
    pub screen: ScreenSource,
    /// 小米溫控節點。
    pub thermal_message: ThermalMessage,
    /// cpuset 路徑。
    pub cpuset: CpusetPaths,
}

impl Platform {
    /// 找出某 CPU 所屬的 policy。
    pub fn cluster_for_cpu(&self, cpu: u32) -> Option<u32> {
        self.clusters
            .iter()
            .find(|cluster| cluster.contains(cpu))
            .map(|cluster| cluster.policy)
    }

    /// CPU 總數（以叢集成員聯集計算）。
    pub fn nr_cpus(&self) -> usize {
        let mut max = 0u32;
        for cluster in &self.clusters {
            for cpu in &cluster.cpus {
                max = max.max(*cpu + 1);
            }
        }
        max as usize
    }
}

/// 讀取 `/sys/fs/selinux/enforce` 判斷 SELinux 模式。
pub fn selinux_mode(fs: &dyn Fs) -> String {
    match fs.read_to_string("/sys/fs/selinux/enforce") {
        Ok(text) => match text.trim() {
            "1" => "enforcing".to_string(),
            "0" => "permissive".to_string(),
            _ => "unknown".to_string(),
        },
        Err(_) => "unknown".to_string(),
    }
}

/// 偵測 Root 管理器（僅用於回報，不影響功能）。
pub fn root_provider(fs: &dyn Fs) -> String {
    if fs.exists("/data/adb/ksu") {
        "kernelsu".to_string()
    } else if fs.exists("/data/adb/ap") {
        "apatch".to_string()
    } else if fs.exists("/data/adb/magisk") {
        "magisk".to_string()
    } else {
        "unknown".to_string()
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

    fn devfreq_fs() -> MemoryFs {
        let fs = MemoryFs::new();
        let root = "/sys/class/devfreq/1c00000.qcom,kgsl-3d0";
        fs.mkdir(root);
        fs.put(&format!("{root}/cur_freq"), "680000000\n");
        fs.put(&format!("{root}/min_freq"), "220000000\n");
        fs.put(&format!("{root}/max_freq"), "1200000000\n");
        fs.put(&format!("{root}/governor"), "msm-adreno-tz\n");
        fs.put(
            &format!("{root}/available_frequencies"),
            "1200000000 900000000 680000000 220000000\n",
        );
        fs
    }

    #[test]
    fn devfreq_reads_and_converts_units() {
        let fs = devfreq_fs();
        let gpu = DevfreqGpu::new("/sys/class/devfreq/1c00000.qcom,kgsl-3d0");
        let state = match gpu.read_state(&fs) {
            Ok(state) => state,
            Err(err) => panic!("{err}"),
        };
        assert_eq!(state.cur_khz, 680_000);
        assert_eq!(state.min_khz, Some(220_000));
        assert_eq!(state.max_khz, Some(1_200_000));
        assert_eq!(state.governor, "msm-adreno-tz");
        assert_eq!(
            gpu.available_freqs(&fs).unwrap_or_default(),
            vec![1_200_000, 900_000, 680_000, 220_000]
        );
    }

    #[test]
    fn devfreq_set_range_writes_hz() {
        let fs = devfreq_fs();
        let gpu = DevfreqGpu::new("/sys/class/devfreq/1c00000.qcom,kgsl-3d0");
        let mut sink = TestSink;
        assert!(gpu.set_range(&fs, &mut sink, 300_000, 900_000).is_ok());
        assert_eq!(
            fs.content("/sys/class/devfreq/1c00000.qcom,kgsl-3d0/min_freq")
                .unwrap_or_default(),
            "300000000\n"
        );
        assert_eq!(
            fs.content("/sys/class/devfreq/1c00000.qcom,kgsl-3d0/max_freq")
                .unwrap_or_default(),
            "900000000\n"
        );
    }

    #[test]
    fn devfreq_rejects_inverted_range() {
        let fs = devfreq_fs();
        let gpu = DevfreqGpu::new("/sys/class/devfreq/1c00000.qcom,kgsl-3d0");
        let mut sink = TestSink;
        let err = match gpu.set_range(&fs, &mut sink, 900_000, 300_000) {
            Ok(_) => panic!("不應接受顛倒範圍"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::ValueOutOfRange);
    }

    #[test]
    fn no_gpu_reports_reason() {
        let gpu = NoGpu::new("no node");
        assert!(!gpu.available());
        assert_eq!(gpu.reason(), Some("no node"));
        assert_eq!(gpu.name(), "none");
        let fs = MemoryFs::new();
        assert!(gpu.read_state(&fs).is_err());
    }

    #[test]
    fn screen_sources_read_state() {
        let fs = MemoryFs::new();
        fs.put("/sys/class/backlight/panel0/brightness", "512\n");
        let screen = ScreenSource {
            kind: ScreenKind::Backlight,
            path: Some("/sys/class/backlight/panel0/brightness".to_string()),
        };
        assert!(screen.read_on(&fs));

        fs.put("/sys/class/graphics/fb0/blank", "4\n");
        let blank = ScreenSource {
            kind: ScreenKind::FbBlank,
            path: Some("/sys/class/graphics/fb0/blank".to_string()),
        };
        assert!(!blank.read_on(&fs));

        let fallback = ScreenSource {
            kind: ScreenKind::FallbackAlwaysOn,
            path: None,
        };
        assert!(fallback.read_on(&fs));
        assert_eq!(ScreenKind::FbBlank.as_str(), "fb_blank");
    }

    #[test]
    fn platform_cluster_lookup() {
        let platform = Platform {
            kind: PlatformKind::Qualcomm,
            soc: SocInfo::default(),
            clusters: vec![
                Cluster {
                    policy: 0,
                    cpus: vec![0, 1, 2, 3],
                },
                Cluster {
                    policy: 4,
                    cpus: vec![4, 5, 6],
                },
                Cluster {
                    policy: 7,
                    cpus: vec![7],
                },
            ],
            gpu: Box::new(NoGpu::new("test")),
            screen: ScreenSource {
                kind: ScreenKind::FallbackAlwaysOn,
                path: None,
            },
            thermal_message: ThermalMessage {
                present: false,
                path: String::new(),
                sconfig_writable: false,
            },
            cpuset: CpusetPaths::default(),
        };
        assert_eq!(platform.cluster_for_cpu(5), Some(4));
        assert_eq!(platform.cluster_for_cpu(7), Some(7));
        assert_eq!(platform.cluster_for_cpu(99), None);
        assert_eq!(platform.nr_cpus(), 8);
    }
}
