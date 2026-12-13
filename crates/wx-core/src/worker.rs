//! Shared bounded idle-releasing worker pool, per-key singleflight deduplication,
//! and JSON message enrichment helpers used by both ASR (SenseVoice) and system OCR.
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
        atomic::{AtomicU8, Ordering},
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

const MAX_RETIRED: usize = 4;
fn retirement_slots() -> Arc<tokio::sync::Semaphore> {
    // Tests create unrelated fake daemons concurrently.
    #[cfg(not(test))]
    {
        static SLOTS: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
        SLOTS
            .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_RETIRED)))
            .clone()
    }
    #[cfg(test)]
    Arc::new(tokio::sync::Semaphore::new(MAX_RETIRED))
}

const QUEUED: u8 = 0;
const RUNNING: u8 = 1;
const FINISHED: u8 = 2;
const RETIRED: u8 = 3;

struct Job<I, O> {
    input: I,
    deadline: Instant,
    state: Arc<AtomicU8>,
    reply: tokio::sync::oneshot::Sender<Result<O>>,
}

type RunJob<I, O, B> = dyn Fn(&mut B, I, Instant) -> Result<O> + Send + Sync;

struct Workers<I, O, B> {
    slots: Arc<tokio::sync::Semaphore>,
    jobs: crossbeam_channel::Receiver<Job<I, O>>,
    factory: Box<dyn Fn() -> Result<B> + Send + Sync>,
    run: Box<RunJob<I, O, B>>,
    idle: Duration,
    codes: ErrorCodes,
}

struct Cancel<I: Send + 'static, O: Send + 'static, B: 'static> {
    runtime: tokio::runtime::Handle,
    state: Arc<AtomicU8>,
    workers: Arc<Workers<I, O, B>>,
    deadline: Instant,
}

impl<I: Send + 'static, O: Send + 'static, B: 'static> Drop for Cancel<I, O, B> {
    fn drop(&mut self) {
        if self
            .state
            .compare_exchange(QUEUED, FINISHED, Ordering::AcqRel, Ordering::Acquire)
            != Err(RUNNING)
        {
            return;
        }
        let workers = self.workers.clone();
        let state = self.state.clone();
        let deadline = self.deadline;
        if Instant::now() >= deadline {
            if let Ok(slot) = workers.slots.clone().try_acquire_owned() {
                workers.replace_if_running(&state, slot);
                return;
            }
        }
        // Other in-flight calls can time out while all replacement slots are
        // taken. Allow them to finish normally until a slot becomes free.
        self.runtime.spawn(async move {
            tokio::time::sleep_until(deadline.into()).await;
            if state.load(Ordering::Acquire) == RUNNING {
                if let Ok(slot) = workers.slots.clone().acquire_owned().await {
                    workers.replace_if_running(&state, slot);
                }
            }
        });
    }
}

impl<I: Send + 'static, O: Send + 'static, B: 'static> Workers<I, O, B> {
    fn replace_if_running(
        self: &Arc<Self>,
        state: &AtomicU8,
        slot: tokio::sync::OwnedSemaphorePermit,
    ) {
        if state
            .compare_exchange(RUNNING, RETIRED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            slot.forget();
            self.spawn();
        }
    }

    fn spawn(self: &Arc<Self>) {
        let workers = Arc::clone(self);
        std::thread::spawn(move || {
            let mut backend = None;
            loop {
                let next = match backend {
                    Some(_) => workers.jobs.recv_timeout(workers.idle),
                    None => workers
                        .jobs
                        .recv()
                        .map_err(|_| crossbeam_channel::RecvTimeoutError::Disconnected),
                };
                match next {
                    Ok(job) => {
                        if job
                            .state
                            .compare_exchange(QUEUED, RUNNING, Ordering::AcqRel, Ordering::Acquire)
                            .is_err()
                        {
                            continue;
                        }
                        let result = if Instant::now() >= job.deadline {
                            Err(Error::new(workers.codes.timeout.0, workers.codes.timeout.1).into())
                        } else {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                if backend.is_none() {
                                    backend = Some((workers.factory)()?);
                                }
                                if Instant::now() >= job.deadline {
                                    return Err(Error::new(
                                        workers.codes.timeout.0,
                                        workers.codes.timeout.1,
                                    )
                                    .into());
                                }
                                (workers.run)(backend.as_mut().unwrap(), job.input, job.deadline)
                            }))
                            .unwrap_or_else(|_| {
                                backend = None;
                                Err(Error::new(workers.codes.aborted.0, workers.codes.aborted.1)
                                    .into())
                            })
                        };
                        if job
                            .state
                            .compare_exchange(
                                RUNNING,
                                FINISHED,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_err()
                        {
                            // Release only after the retired backend has been dropped.
                            drop(backend);
                            workers.slots.add_permits(1);
                            return;
                        }
                        let result = if Instant::now() < job.deadline {
                            result
                        } else {
                            Err(Error::new(workers.codes.timeout.0, workers.codes.timeout.1).into())
                        };
                        let _ = job.reply.send(result);
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => backend = None,
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    }
}

/// Bounded multi-worker queue with lazy backend initialization, idle memory release,
/// per-request timeout, and client-drop cancellation.
pub struct WorkerQueue<I, O, B> {
    workers: Arc<Workers<I, O, B>>,
    sender: crossbeam_channel::Sender<Job<I, O>>,
    pub(crate) timeout: Duration,
    codes: ErrorCodes,
}

impl<I: Send + 'static, O: Send + 'static, B: 'static> WorkerQueue<I, O, B> {
    pub fn spawn<F, R>(
        concurrency: usize,
        queue_length: usize,
        idle: Duration,
        timeout: Duration,
        codes: ErrorCodes,
        factory: F,
        run: R,
    ) -> Self
    where
        F: Fn() -> Result<B> + Send + Sync + 'static,
        R: Fn(&mut B, I, Instant) -> Result<O> + Send + Sync + 'static,
    {
        let (sender, receiver) = crossbeam_channel::bounded::<Job<I, O>>(queue_length);
        let workers = Arc::new(Workers {
            slots: retirement_slots(),
            jobs: receiver,
            factory: Box::new(factory),
            run: Box::new(run),
            idle,
            codes,
        });
        for _ in 0..concurrency {
            workers.spawn();
        }
        Self {
            workers,
            sender,
            timeout,
            codes,
        }
    }

    pub async fn submit(&self, input: I) -> Result<O> {
        if self.workers.slots.available_permits() == 0 {
            let mut error = Error::new("worker_unavailable", "识别后端不可用");
            error.hint = Some("识别后端反复无响应，重启 daemon 后重试".into());
            return Err(error.into());
        }
        let state = Arc::new(AtomicU8::new(QUEUED));
        let deadline = Instant::now() + self.timeout;
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.sender
            .try_send(Job {
                input,
                deadline,
                state: state.clone(),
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
        let _guard = Cancel {
            runtime: tokio::runtime::Handle::current(),
            state,
            workers: self.workers.clone(),
            deadline,
        };
        match tokio::time::timeout_at(deadline.into(), rx).await {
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
    async fn blocked_backends_are_bounded_and_recover() {
        let (release, block) = crossbeam_channel::unbounded::<()>();
        let codes = ErrorCodes {
            full: ("full", ""),
            disconnected: ("closed", ""),
            timeout: ("timeout", ""),
            aborted: ("aborted", ""),
        };
        let q = WorkerQueue::spawn(
            1,
            4,
            Duration::from_secs(1),
            Duration::from_millis(100),
            codes,
            || Ok(()),
            move |_, hang, _| {
                if hang {
                    let _ = block.recv();
                }
                Ok(())
            },
        );
        for _ in 0..MAX_RETIRED {
            assert_eq!(
                Error::from_anyhow(&q.submit(true).await.unwrap_err()).code,
                "timeout"
            );
        }
        let e = Error::from_anyhow(&q.submit(false).await.unwrap_err());
        assert_eq!(e.code, "worker_unavailable");
        assert!(e.hint.is_some());
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while q.workers.slots.available_permits() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        q.submit(false).await.unwrap();
        drop(release);
    }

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
