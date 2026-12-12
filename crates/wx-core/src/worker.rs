//! Shared bounded idle-releasing worker pool, per-key singleflight deduplication,
//! and JSON message enrichment helpers used by both ASR (SenseVoice) and OCR (PaddleOCR).
use crate::{
    model::{Message, Meta as ResponseMeta},
    Error,
};
use anyhow::Result;
use std::{
    collections::HashMap,
    future::Future,
    hash::Hash,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub struct ErrorCodes {
    pub full: (&'static str, &'static str),
    pub disconnected: (&'static str, &'static str),
    pub timeout: (&'static str, &'static str),
    pub aborted: (&'static str, &'static str),
}

struct Job<I, O> {
    input: I,
    deadline: Instant,
    cancel: Arc<AtomicBool>,
    reply: tokio::sync::oneshot::Sender<Result<O>>,
}

struct CancelGuard(Arc<AtomicBool>);
impl Drop for CancelGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Bounded multi-worker queue with lazy backend initialization, idle memory release,
/// per-request timeout, and client-drop cancellation.
pub struct WorkerQueue<I, O> {
    sender: crossbeam_channel::Sender<Job<I, O>>,
    pub(crate) timeout: Duration,
    codes: ErrorCodes,
}

impl<I: Send + 'static, O: Send + 'static> WorkerQueue<I, O> {
    pub fn spawn<B, F, R>(
        concurrency: usize,
        queue_length: usize,
        idle: Duration,
        timeout: Duration,
        codes: ErrorCodes,
        factory: F,
        run: R,
    ) -> Self
    where
        B: 'static,
        F: Fn() -> Result<B> + Send + Sync + 'static,
        R: Fn(&mut B, I) -> Result<O> + Send + Sync + 'static,
    {
        let (sender, receiver) = crossbeam_channel::bounded::<Job<I, O>>(queue_length);
        let factory = Arc::new(factory);
        let run = Arc::new(run);
        for _ in 0..concurrency {
            let rx = receiver.clone();
            let factory = Arc::clone(&factory);
            let run = Arc::clone(&run);
            std::thread::spawn(move || {
                let mut backend: Option<B> = None;
                loop {
                    let next = match backend {
                        Some(_) => rx.recv_timeout(idle),
                        None => rx
                            .recv()
                            .map_err(|_| crossbeam_channel::RecvTimeoutError::Disconnected),
                    };
                    match next {
                        Ok(job) => {
                            if job.cancel.load(Ordering::Acquire) || Instant::now() >= job.deadline
                            {
                                continue;
                            }
                            let result = (|| -> Result<O> {
                                if backend.is_none() {
                                    backend = Some(factory()?);
                                }
                                if job.cancel.load(Ordering::Acquire)
                                    || Instant::now() >= job.deadline
                                {
                                    return Err(Error::new(codes.timeout.0, codes.timeout.1).into());
                                }
                                run(backend.as_mut().unwrap(), job.input)
                            })();
                            if !job.cancel.load(Ordering::Acquire) && Instant::now() < job.deadline
                            {
                                let _ = job.reply.send(result);
                            }
                        }
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                            backend = None;
                        }
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                    }
                }
            });
        }
        Self {
            sender,
            timeout,
            codes,
        }
    }

    pub async fn submit(&self, input: I) -> Result<O> {
        let cancel = Arc::new(AtomicBool::new(false));
        let _guard = CancelGuard(Arc::clone(&cancel));
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.sender
            .try_send(Job {
                input,
                deadline: Instant::now() + self.timeout,
                cancel,
                reply,
            })
            .map_err(|e| match e {
                crossbeam_channel::TrySendError::Full(_) => {
                    Error::new(self.codes.full.0, self.codes.full.1)
                }
                crossbeam_channel::TrySendError::Disconnected(_) => {
                    Error::new(self.codes.disconnected.0, self.codes.disconnected.1)
                }
            })?;
        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(Error::new(self.codes.aborted.0, self.codes.aborted.1).into()),
            Err(_) => Err(Error::new(self.codes.timeout.0, self.codes.timeout.1).into()),
        }
    }
}

// Only map operations hold the mutex. A synchronous lock lets Drop remove a
// cancelled flight reliably even when another request is registering.
type Flights<K> = std::sync::Mutex<HashMap<K, tokio::sync::watch::Sender<Option<Error>>>>;

/// Async singleflight map that coalesces concurrent computations for the same key.
pub struct SingleFlight<K> {
    in_flight: Flights<K>,
}

impl<K: Eq + Hash + Clone> Default for SingleFlight<K> {
    fn default() -> Self {
        Self {
            in_flight: Flights::default(),
        }
    }
}

struct InFlightGuard<'a, K: Eq + Hash> {
    map: &'a Flights<K>,
    key: K,
    failure: Option<Error>,
}

impl<K: Eq + Hash> Drop for InFlightGuard<'_, K> {
    fn drop(&mut self) {
        let sender = self.map.lock().unwrap().remove(&self.key);
        if let (Some(sender), Some(error)) = (sender, self.failure.take()) {
            // Only callers that joined this attempt should see its failure.
            let _ = sender.send(Some(error));
        }
    }
}

impl<K: Eq + Hash + Clone> SingleFlight<K> {
    pub async fn run<T, L, C, Fut>(&self, key: K, lookup: L, compute: C) -> Result<T>
    where
        L: Fn() -> Result<Option<T>>,
        C: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        loop {
            if let Some(cached) = lookup()? {
                return Ok(cached);
            }
            let waiter = {
                let mut map = self.in_flight.lock().unwrap();
                if let Some(existing) = map.get(&key) {
                    // Subscribe before releasing the map lock to avoid a missed wakeup.
                    Some(existing.subscribe())
                } else {
                    map.insert(key.clone(), tokio::sync::watch::channel(None).0);
                    None
                }
            };
            if let Some(mut receiver) = waiter {
                let _ = receiver.changed().await;
                if let Some(error) = receiver.borrow().clone() {
                    return Err(error.into());
                }
                // Successful leaders populate the cache. If cancelled, compete
                // to run a fresh attempt without persisting a failure.
                continue;
            }
            let mut guard = InFlightGuard {
                map: &self.in_flight,
                key,
                failure: None,
            };
            // A previous leader may have completed during the first lookup.
            let result = match lookup() {
                Ok(Some(cached)) => Ok(cached),
                Ok(None) => compute().await,
                Err(e) => Err(e),
            };
            guard.failure = result.as_ref().err().map(Error::from_anyhow);
            return result;
        }
    }
}

/// Apply an async enrichment callback to every `Message` inside a response envelope's `data` array.
pub async fn enrich_json_messages<F, Fut>(
    value: &mut serde_json::Value,
    mut enrich: F,
) -> Result<()>
where
    F: FnMut(Message, ResponseMeta) -> Fut,
    Fut: Future<Output = (Message, ResponseMeta)>,
{
    let mut meta: ResponseMeta = serde_json::from_value(value["meta"].clone())?;
    if let Some(rows) = value["data"].as_array_mut() {
        for row in rows {
            let item = if row.get("message").is_some() {
                &mut row["message"]
            } else {
                row
            };
            if item.is_null() {
                continue;
            }
            let message: Message = serde_json::from_value(item.clone())?;
            let (updated, next_meta) = enrich(message, meta).await;
            meta = next_meta;
            *item = serde_json::to_value(updated)?;
        }
    }
    value["meta"] = serde_json::to_value(meta)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn shared_failure_runs_once_and_later_requests_can_retry() {
        let calls = AtomicUsize::new(0);
        let flights = SingleFlight::default();
        let request = || {
            flights.run(
                7,
                || Ok(None),
                || async {
                    calls.fetch_add(1, Ordering::Relaxed);
                    // Let all the other requests join before returning the failure.
                    tokio::task::yield_now().await;
                    Err::<(), _>(Error::new("ocr_invalid_image", "合成输入不可读").into())
                },
            )
        };
        let (a, b, c, d) = tokio::join!(request(), request(), request(), request());
        for result in [a, b, c, d] {
            assert_eq!(
                Error::from_anyhow(&result.unwrap_err()).code,
                "ocr_invalid_image"
            );
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let retry = flights
            .run(7, || Ok(None), || async { Ok(42) })
            .await
            .unwrap();
        assert_eq!(retry, 42);
    }

    #[tokio::test]
    async fn cancelled_leader_releases_waiters_without_blocking_other_keys() {
        let flights = SingleFlight::default();
        let mut first =
            Box::pin(flights.run(7, || Ok(None), std::future::pending::<Result<usize>>));
        let mut waiting = Box::pin(flights.run(7, || Ok(None), || async { Ok(42) }));
        // Register both requests deterministically, without depending on thread timing.
        tokio::select! {
            biased;
            _ = &mut first => panic!("leader must still be running"),
            _ = &mut waiting => panic!("follower must wait for the leader"),
            _ = std::future::ready(()) => {}
        }
        let other = flights.run(8, || Ok(None), || async { Ok(21) });
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), other)
                .await
                .unwrap()
                .unwrap(),
            21
        );
        drop(first);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), waiting)
                .await
                .unwrap()
                .unwrap(),
            42
        );
    }
}
