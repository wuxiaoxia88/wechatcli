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
            details: if code == "internal" {
                serde_json::json!({"cause_kind": "unclassified"})
            } else {
                Value::Null
            },
        }
    }
    pub fn from_anyhow(err: &anyhow::Error) -> Self {
        if let Some(e) = err.downcast_ref::<Self>() {
            let mut e = e.clone();
            if e.code == "internal" {
                e.details = serde_json::json!({"cause_kind": cause_kind(err)});
            }
            return e;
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
        let mut error = Self::new(code, message);
        if code == "internal" {
            error.details = serde_json::json!({"cause_kind": cause_kind(err)});
        }
        error
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Error {}

// Match typed errors only: Display/Debug may contain SQL, values, names or paths.
fn cause_kind(err: &anyhow::Error) -> String {
    if let Some(e) = err.downcast_ref::<rusqlite::Error>() {
        return match e {
            rusqlite::Error::InvalidColumnType(index, _, actual) => {
                format!("InvalidColumnType(index={index},actual={actual:?})")
            }
            rusqlite::Error::FromSqlConversionFailure(index, actual, _) => {
                format!("FromSqlConversionFailure(index={index},actual={actual:?})")
            }
            rusqlite::Error::SqliteFailure(e, _) => {
                format!("SqliteFailure(extended_code={})", e.extended_code)
            }
            rusqlite::Error::IntegralValueOutOfRange(index, _) => {
                format!("IntegralValueOutOfRange(index={index})")
            }
            rusqlite::Error::InvalidColumnIndex(_) => "InvalidColumnIndex".into(),
            rusqlite::Error::InvalidColumnName(_) => "InvalidColumnName".into(),
            rusqlite::Error::InvalidQuery => "InvalidQuery".into(),
            rusqlite::Error::QueryReturnedNoRows => "QueryReturnedNoRows".into(),
            _ => "rusqlite::Error".into(),
        };
    }
    if let Some(e) = err.downcast_ref::<std::io::Error>() {
        return format!("io::{:?}", e.kind());
    }
    "unclassified".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_cause_is_redacted_through_context() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let err = conn
            .query_row("SELECT 'PRIVATE_MARKER' AS PRIVATE_COLUMN", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_err();
        let err = anyhow::Error::new(err).context("PRIVATE_PATH");
        let public = Error::from_anyhow(&err);
        assert_eq!(public.code, "internal");
        assert_eq!(
            public.details["cause_kind"],
            "InvalidColumnType(index=0,actual=Text)"
        );
        assert!(!serde_json::to_string(&public).unwrap().contains("PRIVATE"));
        let err = anyhow::Error::new(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(1),
            Some("PRIVATE_SQL".into()),
        ));
        assert_eq!(
            Error::from_anyhow(&err).details["cause_kind"],
            "SqliteFailure(extended_code=1)"
        );
    }
}
