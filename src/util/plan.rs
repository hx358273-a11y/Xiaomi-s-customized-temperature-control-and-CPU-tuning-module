//! `apply-plan` 的資料型別與 dry-run 文字化。
//!
//! 第 2 頁的「先預覽、按套用才寫入」（契約 D4/D5）需要一個「計畫」物件：
//! 真正寫入前先算出 `path → old/new` 清單給使用者看，套用時再逐項執行。
//! 這個模組只負責型別、上限與呈現；實際的 `patch → 寫入清單` 轉換由
//! `control::resolve` 產生（B4），避免此處依賴 `Profile` 造成循環。
//!
//! 上限 [`MAX_PLAN_OPS`] 是安全閥：正常一批只有 10~20 個節點，若一次要求
//! 數百個寫入，代表呼叫端有問題（或惡意），寧可拒絕也不要讓主迴圈卡住。

use serde::{Deserialize, Serialize};

use crate::util::{Error, ErrorCode, Result};

/// 單次 `apply-plan` 允許的最大操作數。
pub const MAX_PLAN_OPS: usize = 64;

/// `apply-plan` 的請求（對應 CONTRACT.md §8.4）。
#[derive(Debug, Clone, Deserialize)]
pub struct PlanRequest {
    /// 設定補丁（部分 `profile.json`；欄位意義見 §5.1）。
    pub patch: serde_json::Value,
    /// 只預覽不寫入。
    #[serde(default)]
    pub dry_run: bool,
}

/// 計畫中的單一操作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanOp {
    /// sysfs 節點路徑。
    pub path: String,
    /// 目前值（可能為空字串：節點不存在）。
    pub old: String,
    /// 目標值。
    pub new: String,
    /// 來源（`user` / `app_rule` / `curve` / `failsafe` / `bypass`）。
    pub source: String,
    /// 是否可執行（`false` 表示會被跳過）。
    pub valid: bool,
}

/// 完整計畫；直接序列化為 `data.plan`。
#[derive(Debug, Clone, Default, Serialize)]
pub struct Plan {
    /// 依加入順序排列的操作。
    pub ops: Vec<PlanOp>,
    /// 警告（無效操作的原因、節點缺失等）。
    pub warnings: Vec<String>,
}

impl Plan {
    /// 無效操作的數量。
    pub fn invalid_count(&self) -> usize {
        self.ops.iter().filter(|op| !op.valid).count()
    }

    /// 只走訪可執行的操作。
    pub fn valid_ops(&self) -> impl Iterator<Item = &PlanOp> {
        self.ops.iter().filter(|op| op.valid)
    }

    /// 是否沒有任何操作。
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// 計畫建構器：由 resolver 逐步加入操作。
#[derive(Debug, Default)]
pub struct PlanBuilder {
    ops: Vec<PlanOp>,
    warnings: Vec<String>,
}

impl PlanBuilder {
    /// 建立空的建構器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 加入一個可執行的寫入。
    pub fn write(
        &mut self,
        path: impl Into<String>,
        old: impl Into<String>,
        new: impl Into<String>,
        source: impl Into<String>,
    ) -> &mut Self {
        self.ops.push(PlanOp {
            path: path.into(),
            old: old.into(),
            new: new.into(),
            source: source.into(),
            valid: true,
        });
        self
    }

    /// 加入一個「知道但不可執行」的操作（例如節點不可寫），並記錄原因。
    pub fn reject(
        &mut self,
        path: impl Into<String>,
        old: impl Into<String>,
        new: impl Into<String>,
        source: impl Into<String>,
        reason: impl Into<String>,
    ) -> &mut Self {
        let path = path.into();
        self.warnings
            .push(format!("{path} 已跳過：{}", reason.into()));
        self.ops.push(PlanOp {
            path,
            old: old.into(),
            new: new.into(),
            source: source.into(),
            valid: false,
        });
        self
    }

    /// 加入一則與特定操作無關的警告。
    pub fn warn(&mut self, message: impl Into<String>) -> &mut Self {
        self.warnings.push(message.into());
        self
    }

    /// 目前已加入的操作數。
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// 是否還沒加入任何操作。
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// 完成計畫；超過上限時回 [`ErrorCode::BadArg`]。
    pub fn build(self) -> Result<Plan> {
        if self.ops.len() > MAX_PLAN_OPS {
            return Err(Error::new(
                ErrorCode::BadArg,
                format!(
                    "單次計畫最多 {MAX_PLAN_OPS} 個操作，收到 {}",
                    self.ops.len()
                ),
            )
            .with_detail(serde_json::json!({"ops": self.ops.len(), "max": MAX_PLAN_OPS})));
        }
        Ok(Plan {
            ops: self.ops,
            warnings: self.warnings,
        })
    }
}

/// 依路徑排序（讓 dry-run 輸出與日誌穩定、可 diff）。
pub fn sort_ops(plan: &mut Plan) {
    plan.ops
        .sort_by(|a, b| a.path.cmp(&b.path).then(a.new.cmp(&b.new)));
}

/// 解析 `apply-plan` 的請求 JSON。
pub fn parse_request(bytes: &[u8]) -> Result<PlanRequest> {
    let request: PlanRequest = serde_json::from_slice(bytes).map_err(|err| {
        Error::new(
            ErrorCode::ConfigSchema,
            format!("apply-plan 請求解析失敗：{err}"),
        )
        .with_detail(serde_json::json!({"line": err.line(), "column": err.column()}))
    })?;
    if !request.patch.is_object() {
        return Err(Error::new(
            ErrorCode::BadArg,
            "apply-plan 的 patch 必須是 JSON 物件",
        ));
    }
    Ok(request)
}

/// 將計畫轉成人類可讀文字（CLI `dry-run` 與日誌用）。
///
/// 輸出固定格式，方便使用者貼回回報：
/// `WRITE <path>: <old> -> <new> [<source>]`。
pub fn render_text(plan: &Plan) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "plan: {} 個操作（{} 個無效）\n",
        plan.ops.len(),
        plan.invalid_count()
    ));
    if plan.ops.is_empty() {
        out.push_str("（沒有任何寫入）\n");
    }
    for op in &plan.ops {
        let marker = if op.valid { "WRITE" } else { "SKIP " };
        out.push_str(&format!(
            "{marker} {}: {} -> {} [{}]\n",
            op.path, op.old, op.new, op.source
        ));
    }
    if !plan.warnings.is_empty() {
        out.push_str("warnings:\n");
        for warning in &plan.warnings {
            out.push_str(&format!("- {warning}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_collects_ops_and_warnings() {
        let mut builder = PlanBuilder::new();
        builder
            .write(
                "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq",
                "3000000",
                "2600000",
                "user",
            )
            .reject(
                "/sys/devices/system/cpu/cpufreq/policy7/scaling_max_freq",
                "3250000",
                "3000000",
                "user",
                "節點不可寫",
            )
            .warn("GPU 後端不可用，已略過 GPU 設定");
        let plan = match builder.build() {
            Ok(plan) => plan,
            Err(err) => panic!("建立計畫失敗：{err}"),
        };
        assert_eq!(plan.ops.len(), 2);
        assert_eq!(plan.invalid_count(), 1);
        assert_eq!(plan.valid_ops().count(), 1);
        assert_eq!(plan.warnings.len(), 2);
    }

    #[test]
    fn plan_has_a_hard_limit() {
        let mut builder = PlanBuilder::new();
        for i in 0..=MAX_PLAN_OPS {
            builder.write(format!("/sys/x/{i}"), "0", "1", "user");
        }
        let err = match builder.build() {
            Ok(_) => panic!("超過上限應該被拒絕"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::BadArg);
    }

    #[test]
    fn request_parsing_and_validation() {
        let request = match parse_request(br#"{"patch":{"cpu":{}},"dry_run":true}"#) {
            Ok(v) => v,
            Err(err) => panic!("解析失敗：{err}"),
        };
        assert!(request.dry_run);
        assert!(request.patch.is_object());

        let default_request = match parse_request(br#"{"patch":{}}"#) {
            Ok(v) => v,
            Err(err) => panic!("解析失敗：{err}"),
        };
        assert!(!default_request.dry_run);

        let err = match parse_request(br#"{"patch":[]}"#) {
            Ok(_) => panic!("patch 必須是物件"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::BadArg);

        let err = match parse_request(b"{ broken") {
            Ok(_) => panic!("不應解析成功"),
            Err(err) => err,
        };
        assert_eq!(err.code, ErrorCode::ConfigSchema);
    }

    #[test]
    fn rendering_is_stable_and_readable() {
        let mut plan = Plan {
            ops: vec![
                PlanOp {
                    path: "/sys/b".to_string(),
                    old: "2".to_string(),
                    new: "1".to_string(),
                    source: "curve".to_string(),
                    valid: true,
                },
                PlanOp {
                    path: "/sys/a".to_string(),
                    old: "0".to_string(),
                    new: "1".to_string(),
                    source: "user".to_string(),
                    valid: false,
                },
            ],
            warnings: vec!["範例警告".to_string()],
        };
        sort_ops(&mut plan);
        assert_eq!(plan.ops[0].path, "/sys/a");
        let text = render_text(&plan);
        assert!(text.contains("2 個操作（1 個無效）"));
        assert!(text.contains("SKIP  /sys/a: 0 -> 1 [user]"));
        assert!(text.contains("WRITE /sys/b: 2 -> 1 [curve]"));
        assert!(text.contains("- 範例警告"));
    }

    #[test]
    fn empty_plan_renders_explicitly() {
        let plan = Plan::default();
        assert!(plan.is_empty());
        assert!(render_text(&plan).contains("沒有任何寫入"));
    }
}
