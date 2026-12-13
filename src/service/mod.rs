//! 系統服務互動。
//!
//! 目前只有 [`ctl`]：查詢 `init.svc.*`、以 `ctl.stop` / `ctl.start` 控制溫控服務。
//! 之所以獨立成 `service` 模組：`scene`（綁核）與 `control`（旁路）都需要它，
//! 放在任一邊都會造成循環依賴。

pub mod ctl;
