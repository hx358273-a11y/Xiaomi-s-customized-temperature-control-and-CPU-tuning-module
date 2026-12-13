//! HyperThermal & CoreTuner Pro — 後端程式庫（`hyper_tunerd`）。
//!
//! 這個 crate 同時包含守護進程與 CLI 的邏輯；Phase B 逐批加入模組：
//! `util`（本批）→ `log`/`snapshot`/`ipc` → `platform`/`telemetry`
//! → `control`/`scene` → `daemon`/`cli`/`main`。
//!
//! 設計約束（見 CONTRACT.md §4.3）：
//! - 非測試程式碼不得出現 `unwrap` / `expect` / `panic!`；
//! - 所有 I/O 回傳 [`util::Result`]，錯誤碼對應 CONTRACT.md §11；
//! - 「節點不存在」是正常情況，不是錯誤（由上層決定降級）。

#![forbid(unsafe_op_in_unsafe_fn)]

pub mod cli;
pub mod config;
pub mod control;
pub mod daemon;
pub mod ipc;
pub mod log;
pub mod platform;
pub mod scene;
pub mod service;
pub mod snapshot;
pub mod telemetry;
pub mod util;

/// 契約版本（與 CONTRACT.md 的 `contract-1.0` 對應）。
pub const CONTRACT_VERSION: &str = "contract-1.0";

/// 對外資料結構版本，所有 JSON 檔案與回應都是這個值。
pub const SCHEMA_VERSION: u32 = 2;
