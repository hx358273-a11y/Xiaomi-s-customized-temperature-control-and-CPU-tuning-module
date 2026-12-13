# HyperThermal & CoreTuner Pro (Rust Edition) 🔥

**English** | [繁體中文](README_zh-TW.md) | [简体中文](README_zh-CN.md)

[![License](https://shields.io)](LICENSE)
[![Language](https://shields.io)]()
[![Platform](https://shields.io)]()
[![Root](https://shields.io)]()

A precision thermal management and CPU/GPU frequency & affinity tuning module built specifically for Xiaomi HyperOS devices. Powered by a lightweight native Rust daemon (`hyper_tunerd`) and an offline Liquid Glass WebUI, supporting both Qualcomm Snapdragon and MediaTek Dimensity platforms with multi-layer anti-override protection and hardware thermal failsafes.

---

## ✨ Core Architecture & Features

* **4-Mode HyperOS Thermal Control Engine**:
  * **Stock Mode**: Restores all original thermal nodes, configs, and vendor services cleanly.
  * **Custom Threshold Curve**: Define multi-step temperature-to-frequency throttling curves with hysteresis protection to prevent frequency oscillation.
  * **Thermal Bypass / Override**: Granular control over `thermal_message/sconfig`, thermal zone policies, and vendor thermal daemons (`mi_thermald`, `thermal-engine`, `mtk_thermal`).
  * **Unbypassable Hardware Failsafe**: Built-in hardware thermal fuse that automatically throttles CPU/GPU and charging current if critical junction (`≥ 92°C`) or battery (`≥ 48°C`) temperatures are reached.
* **Cluster & Per-Core CPU / GPU Frequency Tuner**:
  * Automatically probes `cpufreq` policies (Little / Mid / Big / Prime clusters), available frequency tables, and governors without hardcoded core assumptions.
  * Supports locking minimum/maximum frequencies (e.g., locking Big/Prime cores to a target MHz during gaming), switching governors, and toggling individual core online states (with mandatory protection for `cpu0` and minimum active cores).
  * Dual-platform GPU support for Qualcomm Adreno (`kgsl`) and MediaTek Mali (`ged` / `gpufreq`).
* **3-Layer Anti-Override Lock**:
  * Counters aggressive HyperOS system schedulers (`joyose`, `powerkeeper`) using `timerfd` watchdog polling with tug-of-war backoff detection, permission flags, and optional `tmpfs` shadow file bind-mounts.
* **App-Specific Scene & Thread Affinity (`sched_setaffinity`)**:
  * Automatically detects foreground apps via `top-app` cpuset with debounce filtering.
  * Bind background/system UI tasks to efficiency cores while locking high-performance frequencies and binding game threads (`UnityMain`, `RenderThread`, etc.) to Big/Prime cores when launching games.
* **Full Snapshot & One-Click Restore**:
  * Captures original sysfs values and service states before any modification; supports atomic rollback, Boot Guard protection, and instant recovery via `reset-all`.
* **Offline Liquid Glass WebUI**:
  * Zero external dependencies (pure HTML5/CSS3/Vanilla JS) with real-time thermal telemetry, per-core load bars, custom curve editors, draggable navigation capsule, and trilingual support.

---

## 📱 Compatibility Matrix

| Platform / SoC | CPU Control | GPU Control | Thermal Interface |
| :--- | :--- | :--- | :--- |
| **Qualcomm Snapdragon** | `cpufreq` Policy + `sched_setaffinity` | `kgsl-3d0` / `devfreq` | `thermal_zone` + `thermal_message` |
| **MediaTek Dimensity** | `cpufreq` Policy + `sched_setaffinity` | `gpufreq` / `ged` | `thermal_zone` + `thermal_message` |

* **Supported Root Solutions**: KernelSU, KernelSU-Next, SukiSU Ultra, APatch, Magisk
* **Supported Architecture**: `arm64-v8a` (`aarch64-unknown-linux-musl` static binary)
* **Supported OS**: Android 13 ~ 16 (Xiaomi HyperOS 1.0 / 2.0 / 3.0)

---

## 🚀 Installation & Usage

1. Download the latest `HyperThermal_CoreTuner_Pro_v2.0.0_Rust.zip` from the [Releases](../../releases) page.
2. Flash the ZIP in **KernelSU**, **SukiSU Ultra**, **APatch**, or **Magisk**, then **reboot** your device.
3. Wait about **20 seconds** after boot for `hyper_tunerd` to complete hardware probing and original state snapshotting.
4. **Open the Control Panel**:
   * Tap **WebUI** on the module card in your Root manager (or use KsuWebUI Standalone).
5. **Inspect Hardware Probe First**:
   * Check the **Dashboard** and **Settings → Diagnostics** to verify which thermal zones, CPU clusters, and GPU controls are supported on your specific device model before applying custom locks.

---

## ⚠️ Safety & Disclaimer

* **Thermal Bypass Risk**: Disabling or raising stock thermal limits increases heat generation and power consumption. Use an external cooler when running sustained high-frequency locks or thermal bypass modes.
* **Game Anti-Cheat Notice**: Some online games may be sensitive to root environments or custom thread scheduling; configure per-app profiles at your own discretion.
* **License**: Licensed under the **GNU General Public License v3.0 (GPL-3.0)**. See [LICENSE](LICENSE) for details.
