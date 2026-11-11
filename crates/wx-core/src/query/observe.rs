//! Request-local diagnostics survive spawn_blocking, without logging private data.
use crate::model::Warning;
use std::{
    cell::RefCell,
    future::Future,
    sync::{Arc, Mutex},
};
type Sink = Arc<Mutex<Vec<Warning>>>;
tokio::task_local! { static TASK: Sink; }
thread_local! { static BLOCKING: RefCell<Option<Sink>> = const { RefCell::new(None) }; }
fn sink() -> Option<Sink> {
    TASK.try_with(Clone::clone)
        .ok()
        .or_else(|| BLOCKING.with(|s| s.borrow().clone()))
}
pub fn warn() {
    if let Some(s) = sink() {
        let mut s = s.lock().unwrap();
        if !s.iter().any(|w| w.code == "partial_read_failed") {
            s.push(Warning {
                code: "partial_read_failed".into(),
                source: None,
                message: "部分字段或辅助查询失败，结果不完整".into(),
            });
        }
    }
}
pub fn warn_source(code: &str, source: &str, message: &str) {
    if let Some(s) = sink() {
        s.lock().unwrap().push(Warning {
            code: code.into(),
            source: Some(source.into()),
            message: message.into(),
        });
    }
}
pub async fn capture<T>(future: impl Future<Output = T>) -> (T, Vec<Warning>) {
    let s = sink().unwrap_or_default();
    let value = TASK.scope(s.clone(), future).await;
    let warnings = s.lock().unwrap().clone();
    (value, warnings)
}
pub fn spawn_blocking<F, R>(f: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let s = sink();
    tokio::task::spawn_blocking(move || {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                BLOCKING.with(|s| s.replace(None));
            }
        }
        BLOCKING.with(|slot| slot.replace(s));
        let _reset = Reset;
        f()
    })
}
pub trait Observed<T> {
    fn warn_ok(self) -> Option<T>;
    fn warn_default(self) -> T
    where
        T: Default;
    fn warn_or(self, value: T) -> T;
}
impl<T, E: std::fmt::Debug> Observed<T> for Result<T, E> {
    fn warn_ok(self) -> Option<T> {
        match self {
            Ok(v) => Some(v),
            Err(e) => {
                if format!("{e:?}") != "QueryReturnedNoRows" {
                    warn();
                }
                None
            }
        }
    }
    fn warn_default(self) -> T
    where
        T: Default,
    {
        self.warn_ok().unwrap_or_default()
    }
    fn warn_or(self, value: T) -> T {
        self.warn_ok().unwrap_or(value)
    }
}
impl<T> Observed<T> for Option<T> {
    fn warn_ok(self) -> Option<T> {
        self
    }
    fn warn_default(self) -> T
    where
        T: Default,
    {
        self.unwrap_or_default()
    }
    fn warn_or(self, value: T) -> T {
        self.unwrap_or(value)
    }
}
pub fn attach(value: &mut serde_json::Value, warnings: Vec<Warning>) {
    use serde_json::json;
    if !value.get("meta").is_some_and(|m| m.is_object()) {
        value["meta"] = json!({});
    }
    let meta = &mut value["meta"];
    let mut all = warnings;
    if let Some(unknown) = meta.get("unknown_shards").and_then(|v| v.as_array()) {
        for source in unknown {
            all.push(Warning {
                code: "missing_key".into(),
                source: source.as_str().map(str::to_owned),
                message: "分片缺少密钥，请重新提取密钥".into(),
            });
        }
    }
    if !meta.get("warnings").is_some_and(|w| w.is_array()) {
        meta["warnings"] = json!([]);
    }
    let list = meta["warnings"].as_array_mut().unwrap();
    for w in all {
        let w = json!(w);
        if !list.contains(&w) {
            list.push(w);
        }
    }
    meta["complete"] = json!(
        meta["complete"].as_bool().unwrap_or(true)
            && meta["warnings"].as_array().unwrap().is_empty()
    );
    if meta.get("sources").is_none() {
        meta["sources"] = meta
            .get("cache_mode_per_shard")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or(json!({}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn warnings_cross_blocking_workers_but_not_requests() {
        let (bad, good) = tokio::join!(
            capture(async {
                spawn_blocking(|| {
                    warn();
                })
                .await
                .unwrap();
            }),
            capture(async {})
        );
        assert_eq!(bad.1.len(), 1);
        assert!(good.1.is_empty());
        assert!(capture(async {}).await.1.is_empty());
    }
}
