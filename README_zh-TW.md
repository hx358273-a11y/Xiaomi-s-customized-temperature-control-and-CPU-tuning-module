# HyperThermal & CoreTuner Pro (Rust Edition) 🔥

[English](README.md) | **繁體中文** | [简体中文](README_zh-CN.md)

[![License](https://shields.io)](LICENSE)
[![Language](https://shields.io)]()
[![Platform](https://shields.io)]()
[![Root](https://shields.io)]()

專為小米 HyperOS 裝置打造的定制溫控與 CPU / GPU 核心調教模組。後端採用極致輕量的原生 Rust 守護引擎（`hyper_tunerd`），前端搭配離線「液態玻璃 (Liquid Glass)」WebUI，全面相容高通驍龍（Snapdragon）與聯發科天璣（Dimensity）雙平台，具備三層反系統覆寫鎖定與不可關閉的硬體高溫熔斷保護。

---

## ✨ 核心架構與特色

* **四模式小米定制溫控引擎**：
  * **原廠模式 (Stock)**：完整還原所有原廠溫控節點、設定檔與系統溫控服務。
  * **自訂階梯溫控 (Custom Threshold)**：自由設定多段「溫度 → 降頻限制」曲線，內建溫度遲滯（Hysteresis）機制防止臨界點反覆震盪。
  * **溫控解除 / 旁路 (Bypass)**：支援分級調整 `thermal_message/sconfig` 場景值、溫控區策略及廠商溫控服務（`mi_thermald`、`thermal-engine`、`mtk_thermal`）。
  * **不可關閉的硬體安全熔斷 (Hardware Failsafe)**：內建底層安全保險絲，當偵測到核心結溫（`≥ 92°C`）或電池溫度（`≥ 48°C`）觸及紅線時，強制介入降頻並限制充電電流。
* **叢集與逐核 CPU / GPU 精細調教**：
  * 啟動時自動探測 `cpufreq` 叢集拓撲（小核 / 中核 / 大核 / 超大核）、可用頻點表與調速器，不寫死核心數量。
  * 支援任意設定叢集最小/最大頻率（例如遊戲時強制將大核鎖定在指定 MHz）、切換調速器，以及獨立控制核心開關（硬性保護 `cpu0` 與最低線上核心數）。
  * 同時支援高通 Adreno（`kgsl`）與聯發科 Mali（`ged` / `gpufreq`）雙平台 GPU 頻率鎖定。
* **三層反系統覆寫鎖定 (Anti-Override)**：
  * 針對 HyperOS 系統調度（`joyose`、`powerkeeper`）頻繁重置頻率的問題，提供 `timerfd` 毫秒級守護巡檢（含拉鋸退避防耗電機制）、權限鎖定與選用 `tmpfs` 影子檔掛載。
* **前台應用感知與動態執行緒綁核 (`sched_setaffinity`)**：
  * 透過 `top-app` cpuset 低開銷偵測前台應用並具備防抖機制。
  * 支援平常將系統桌面與背景任務限制在小核群組，進入指定遊戲時自動套用高頻鎖定並將遊戲主執行緒/渲染執行緒（如 `UnityMain`、`RenderThread`）精準綁定至大核/超大核。
* **首次寫入前完整快照與一鍵還原**：
  * 修改任何節點前自動建立原廠數值快照；支援開機守衛（Boot Guard）、模組停用即時還原與 `reset-all` 緊急恢復。
* **零依賴離線液態玻璃 WebUI**：
  * 純原生 HTML5 / CSS3 / Vanilla JS 打造，支援即時溫度矩陣監控、逐核負載進度條、溫控曲線編輯器、可拖動導覽膠囊與繁體中文 / 簡體中文 / English 三語切換。

---

## 📱 相容性矩陣

| 晶片平台 | CPU 調頻與綁核 | GPU 調頻介面 | 溫控底層介面 |
| :--- | :--- | :--- | :--- |
| **高通驍龍 (Snapdragon)** | `cpufreq` Policy + `sched_setaffinity` | `kgsl-3d0` / `devfreq` | `thermal_zone` + `thermal_message` |
| **聯發科天璣 (Dimensity)** | `cpufreq` Policy + `sched_setaffinity` | `gpufreq` / `ged` | `thermal_zone` + `thermal_message` |

* **支援 Root 管理器**：KernelSU、KernelSU-Next、SukiSU Ultra、APatch、Magisk
* **支援架構**：`arm64-v8a`（`aarch64-unknown-linux-musl` 靜態連結執行檔）
* **支援系統**：Android 13 ~ 16（Xiaomi HyperOS 1.0 / 2.0 / 3.0）

---

## 🚀 安裝與使用步驟

1. 前往 [Releases](../../releases) 頁面下載最新版本的 `HyperThermal_CoreTuner_Pro_v2.0.0_Rust.zip`。
2. 開啟 **KernelSU**、**SukiSU Ultra**、**APatch** 或 **Magisk**，刷入壓縮包後**重新啟動裝置**。
3. 開機後請等待約 **20 秒**，讓守護進程（`hyper_tunerd`）完成硬體節點探測與原廠快照備份。
4. **開啟控制台**：
   * 在 Root 管理器的模組列表中點擊 **WebUI** 按鈕（或使用 KsuWebUI 獨立版開啟）。
5. **先確認硬體探測支援度**：
   * 建議先於「儀表板」與「設定 → 診斷」檢視目前機型支援的溫度感測器、CPU 叢集與 GPU 節點狀態，再依需求調整溫控曲線或鎖頻規則。

---

## ⚠️ 安全提示與免責聲明

* **高溫與散熱提醒**：解除或調高原廠溫控閾值會顯著增加發熱與功耗，長時間進行遊戲鎖頻或溫控旁路時，強烈建議搭配外部散熱背夾使用。
* **遊戲反作弊提示**：部分線上遊戲可能對 Root 環境或自訂執行緒綁核敏感，請依實際情況謹慎配置單應用規則，開發者不對任何裝置或帳號異常負責。
* **開源授權**：本專案採用 **GNU General Public License v3.0 (GPL-3.0)** 授權條款開源，詳情請參閱 [LICENSE](LICENSE)。
