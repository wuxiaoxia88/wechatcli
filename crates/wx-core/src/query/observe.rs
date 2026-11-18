//! Request-local diagnostics survive spawn_blocking, without logging private data.
use crate::model::Warning;
use std::{
    cell::RefCell,
    future::Future,
    sync::{Arc, Mutex},
};
pub(crate) fn is_informational(code: &str) -> bool {
    matches!(
        code,
        "sender_unknown"
            | "xml_parse_failed"
            | "xml_field_invalid"
            | "sns_unsupported_format"
            | "sns_invalid_numeric_field"
    )
}

pub(crate) fn partial(source: &str) {
    warn_source(
        "partial_read_failed",
        source,
        "部分字段或辅助查询失败，结果不完整",
    );
}

/// Buffer diagnostics from synchronous parsing until the caller selects the page.
pub(crate) fn row<T>(source: &str, f: impl FnOnce() -> T) -> (T, Vec<Warning>) {
    struct Restore(Option<Vec<Warning>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ROW.with(|slot| slot.replace(self.0.take()));
        }
    }
    let restore = Restore(ROW.with(|slot| slot.replace(Some(Vec::new()))));
    let value = f();
    let mut warnings = ROW.with(|slot| slot.take().unwrap());
    drop(restore);
    for warning in &mut warnings {
        warning.source = Some(source.into());
    }
    (value, warnings)
}

pub(crate) fn publish(warnings: Vec<Warning>) {
    if let Some(s) = sink() {
        s.lock().unwrap().extend(warnings);
    }
}

type Sink = Arc<Mutex<Vec<Warning>>>;
tokio::task_local! { static TASK: Sink; }
thread_local! { static ROW: RefCell<Option<Vec<Warning>>> = const { RefCell::new(None) }; }
thread_local! { static BLOCKING: RefCell<Option<Sink>> = const { RefCell::new(None) }; }
fn sink() -> Option<Sink> {
    TASK.try_with(Clone::clone)
        .ok()
        .or_else(|| BLOCKING.with(|s| s.borrow().clone()))
}
pub fn warn() {
    if ROW.with(|slot| slot.borrow().is_some()) {
        record("xml_field_invalid", None, "条目字段无效，已使用回退值");
    } else {
        record(
            "partial_read_failed",
            None,
            "部分字段或辅助查询失败，结果不完整",
        );
    }
}
pub fn warn_source(code: &str, source: &str, message: &str) {
    record(code, Some(source), message);
}
fn record(code: &str, source: Option<&str>, message: &str) {
    let push = |warnings: &mut Vec<Warning>| {
        if !warnings
            .iter()
            .any(|w| w.code == code && w.source.as_deref() == source && w.message == message)
        {
            warnings.push(Warning {
                code: code.into(),
                source: source.map(str::to_owned),
                message: message.into(),
            });
        }
    };
    let buffered = ROW.with(|slot| {
        if let Some(warnings) = slot.borrow_mut().as_mut() {
            push(warnings);
            return true;
        }
        false
    });
    if !buffered {
        if let Some(s) = sink() {
            push(&mut s.lock().unwrap());
        }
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
pub(crate) trait ObservedSql<T> {
    fn warn_ok_at(self, source: &str) -> Option<T>;
}
impl<T> ObservedSql<T> for rusqlite::Result<T> {
    fn warn_ok_at(self, source: &str) -> Option<T> {
        self.inspect_err(|error| {
            if !matches!(error, rusqlite::Error::QueryReturnedNoRows) {
                partial(source);
            }
        })
        .ok()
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
            && meta["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .all(|w| { w["code"].as_str().is_some_and(is_informational) })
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
