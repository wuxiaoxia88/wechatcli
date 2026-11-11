use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Error {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    pub details: Value,
}
impl Error {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint: None,
            details: Value::Null,
        }
    }
    pub fn from_anyhow(err: &anyhow::Error) -> Self {
        if let Some(e) = err.downcast_ref::<Self>() {
            return e.clone();
        }
        let text = format!("{err:#}");
        let (code, message) = if text.contains("missing_key") {
            ("missing_key", "数据库缺少密钥")
        } else if text.contains("PermissionDenied") || text.contains("Permission denied") {
            ("permission_denied", "访问权限不足")
        } else if text.contains("online_open_failed") || text.contains("key_or_cipher_invalid") {
            ("db_open_failed", "无法打开数据库")
        } else {
            ("internal", "查询失败")
        };
        Self::new(code, message)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Error {}
