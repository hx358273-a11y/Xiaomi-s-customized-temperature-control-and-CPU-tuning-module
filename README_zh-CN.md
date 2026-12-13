# HyperThermal & CoreTuner Pro (Rust Edition) 🔥

[English](README.md) | [繁體中文](README_zh-TW.md) | **简体中文**

[![License](https://shields.io)](LICENSE)
[![Language](https://shields.io)]()
[![Platform](https://shields.io)]()
[![Root](https://shields.io)]()

专为小米 HyperOS 设备打造的定制温控与 CPU / GPU 核心调教模块。后端采用极致轻量的原生 Rust 守护引擎（`hyper_tunerd`），前端搭配离线“液态玻璃 (Liquid Glass)”WebUI，全面兼容高通骁龙（Snapdragon）与联发科天玑（Dimensity）双平台，具备三层反系统覆写锁定与不可关闭的硬件高温熔断保护。

---

## ✨ 核心架构与特色

* **四模式小米定制温控引擎**：
  * **原厂模式 (Stock)**：完整还原所有原厂温控节点、配置文件与系统温控服务。
  * **自定义阶梯温控 (Custom Threshold)**：自由设定多段“温度 → 降频限制”曲线，内置温度迟滞（Hysteresis）机制防止临界点反复震荡。
  * **温控解除 / 旁路 (Bypass)**：支持分级调整 `thermal_message/sconfig` 场景值、温控区策略及厂商温控服务（`mi_thermald`、`thermal-engine`、`mtk_thermal`）。
  * **不可关闭的硬件安全熔断 (Hardware Failsafe)**：内置底层安全保险丝，当检测到核心结温（`≥ 92°C`）或电池温度（`≥ 48°C`）触及红线时，强制介入降频并限制充电电流。
* **丛集与逐核 CPU / GPU 精细调教**：
  * 启动时自动探测 `cpufreq` 丛集拓扑（小核 / 中核 / 大核 / 超大核）、可用频点表与调速器，不写死核心数量。
  * 支持任意设定丛集最小/最大频率（例如游戏时强制将大核锁定在指定 MHz）、切换调速器，以及独立控制核心开关（硬性保护 `cpu0` 与最低在线核心数）。
  * 同时支持高通 Adreno（`kgsl`）与联发科 Mali（`ged` / `gpufreq`）双平台 GPU 频率锁定。
* **三层反系统覆写锁定 (Anti-Override)**：
  * 针对 HyperOS 系统调度（`joyose`、`powerkeeper`）频繁重置频率的问题，提供 `timerfd` 毫秒级守护巡检（含拉锯退避防耗电机制）、权限锁定与选用 `tmpfs` 影子文件挂载。
* **前台应用感知与动态线程绑核 (`sched_setaffinity`)**：
  * 通过 `top-app` cpuset 低开销检测前台应用并具备防抖机制。
  * 支持平常将系统桌面与后台任务限制在小核群组，进入指定游戏时自动套用高频锁定并将游戏主线程/渲染线程（如 `UnityMain`、`RenderThread`）精准绑定至大核/超大核。
* **首次写入前完整快照与一键还原**：
  * 修改任何节点前自动建立原厂数值快照；支持开机守卫（Boot Guard）、模块停用即时还原与 `reset-all` 紧急恢复。
* **零依赖离线液态玻璃 WebUI**：
  * 纯原生 HTML5 / CSS3 / Vanilla JS 打造，支持实时温度矩阵监控、逐核负载进度条、温控曲线编辑器、可拖动导航胶囊与繁体中文 / 简体中文 / English 三语切换。

---

## 📱 兼容性矩阵

| 芯片平台 | CPU 调频与绑核 | GPU 调频接口 | 温控底层接口 |
| :--- | :--- | :--- | :--- |
| **高通骁龙 (Snapdragon)** | `cpufreq` Policy + `sched_setaffinity` | `kgsl-3d0` / `devfreq` | `thermal_zone` + `thermal_message` |
| **联发科天玑 (Dimensity)** | `cpufreq` Policy + `sched_setaffinity` | `gpufreq` / `ged` | `thermal_zone` + `thermal_message` |

* **支持 Root 管理器**：KernelSU、KernelSU-Next、SukiSU Ultra、APatch、Magisk
* **支持架构**：`arm64-v8a`（`aarch64-unknown-linux-musl` 静态链接可执行文件）
* **支持系统**：Android 13 ~ 16（Xiaomi HyperOS 1.0 / 2.0 / 3.0）

---

## 🚀 安装与使用步骤

1. 前往 [Releases](../../releases) 页面下载最新版本的 `HyperThermal_CoreTuner_Pro_v2.0.0_Rust.zip`。
2. 打开 **KernelSU**、**SukiSU Ultra**、**APatch** 或 **Magisk**，刷入压缩包后**重新启动设备**。
3. 开机后请等待约 **20 秒**，让守护进程（`hyper_tunerd`）完成硬件节点探测与原厂快照备份。
4. **打开控制台**：
   * 在 Root 管理器的模块列表中点击 **WebUI** 按钮（或使用 KsuWebUI 独立版打开）。
5. **先确认硬件探测支持度**：
   * 建议先于“仪表板”与“设置 → 诊断”检视当前机型支持的温度传感器、CPU 丛集与 GPU 节点状态，再依需求调整温控曲线或锁频规则。

---

## ⚠️ 安全提示与免责声明

* **高温与散热提醒**：解除或调高原厂温控阈值会显著增加发热与功耗，长时间进行游戏锁频或温控旁路时，强烈建议搭配外部散热背夹使用。
* **游戏反作弊提示**：部分线上游戏可能对 Root 环境或自定义线程绑核敏感，请依实际情况谨慎配置单应用规则，开发者不对任何设备或账号异常负责。
* **开源授权**：本项目采用 **GNU General Public License v3.0 (GPL-3.0)** 授权条款开源，详情请参阅 [LICENSE](LICENSE)。
