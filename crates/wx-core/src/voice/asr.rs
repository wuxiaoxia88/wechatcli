use super::{decode::Audio, models};
use crate::Error;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transcript {
    pub text: String,
    pub lang: Option<String>,
    pub model_id: String,
    pub elapsed_ms: u64,
}
pub trait Asr: Send {
    fn transcribe(&self, pcm: &[f32], sample_rate: u32) -> Result<Transcript>;
}
pub struct SenseVoice {
    recognizer: sherpa_onnx::OfflineRecognizer,
}
impl SenseVoice {
    pub fn load(dir: &Path) -> Result<Self> {
        models::verify(dir)?;
        let mut config = sherpa_onnx::OfflineRecognizerConfig::default();
        config.model_config.sense_voice = sherpa_onnx::OfflineSenseVoiceModelConfig {
            model: Some(dir.join("model.int8.onnx").to_string_lossy().into_owned()),
            language: Some("auto".into()),
            use_itn: true,
        };
        config.model_config.tokens = Some(dir.join("tokens.txt").to_string_lossy().into_owned());
        config.model_config.num_threads = 2;
        config.model_config.provider = Some("cpu".into());
        let recognizer = sherpa_onnx::OfflineRecognizer::create(&config)
            .ok_or_else(|| Error::new("asr_load_failed", "SenseVoice 加载失败"))?;
        Ok(Self { recognizer })
    }
}
impl Asr for SenseVoice {
    fn transcribe(&self, pcm: &[f32], sample_rate: u32) -> Result<Transcript> {
        if sample_rate != 16000 || pcm.is_empty() || pcm.iter().any(|s| !s.is_finite()) {
            return Err(Error::new("asr_invalid_audio", "需要 16kHz 单声道音频").into());
        }
        let start = Instant::now();
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(sample_rate as i32, pcm);
        self.recognizer.decode(&stream);
        let result = stream
            .get_result()
            .ok_or_else(|| Error::new("asr_failed", "SenseVoice 未返回结果"))?;
        Ok(Transcript {
            text: result.text,
            lang: None,
            model_id: models::MODEL_ID.into(),
            elapsed_ms: start.elapsed().as_millis() as u64,
        })
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub idle_seconds: u64,
    pub concurrency: usize,
    pub queue_length: usize,
    pub timeout_seconds: u64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            idle_seconds: 600,
            concurrency: 1,
            queue_length: 32,
            timeout_seconds: 60,
        }
    }
}
struct Job {
    audio: Audio,
    deadline: Instant,
    cancel: Arc<AtomicBool>,
    reply: tokio::sync::oneshot::Sender<Result<Transcript>>,
}
struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
pub type Factory = Arc<dyn Fn() -> Result<Box<dyn Asr>> + Send + Sync>;
pub struct Queue {
    sender: crossbeam_channel::Sender<Job>,
    timeout: Duration,
}
impl Queue {
    pub fn new(root: PathBuf, settings: Settings) -> Result<Self> {
        Self::with_factory(
            settings,
            Arc::new(move || Ok(Box::new(SenseVoice::load(&root.join(models::MODEL_ID))?))),
        )
    }
    pub fn with_factory(settings: Settings, factory: Factory) -> Result<Self> {
        if settings.concurrency == 0
            || settings.concurrency > 8
            || settings.queue_length == 0
            || settings.queue_length > 1024
            || settings.idle_seconds == 0
            || settings.timeout_seconds == 0
            || settings.timeout_seconds > 60
        {
            return Err(Error::new("asr_invalid_config", "ASR 配置超出范围").into());
        }
        let (sender, receiver) = crossbeam_channel::bounded::<Job>(settings.queue_length);
        for _ in 0..settings.concurrency {
            let rx = receiver.clone();
            let factory = factory.clone();
            let idle = Duration::from_secs(settings.idle_seconds);
            std::thread::spawn(move || {
                let mut backend: Option<Box<dyn Asr>> = None;
                let mut last_active = Instant::now();
                loop {
                    if last_active.elapsed() >= idle {
                        backend = None;
                    }
                    let wait = if backend.is_some() {
                        idle.saturating_sub(last_active.elapsed())
                    } else {
                        idle
                    };
                    let job = rx.recv_timeout(wait);
                    let job = match job {
                        Ok(j) => j,
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                            backend = None;
                            continue;
                        }
                        Err(_) => break,
                    };
                    if job.cancel.load(Ordering::Acquire) || Instant::now() >= job.deadline {
                        continue;
                    }
                    let result = (|| {
                        if backend.is_none() {
                            backend = Some(factory()?);
                        }
                        if job.cancel.load(Ordering::Acquire) || Instant::now() >= job.deadline {
                            return Err(Error::new("asr_timeout", "转写超时").into());
                        }
                        backend
                            .as_ref()
                            .unwrap()
                            .transcribe(&job.audio.samples, job.audio.sample_rate)
                    })();
                    last_active = Instant::now();
                    if !job.cancel.load(Ordering::Acquire) && Instant::now() < job.deadline {
                        let _ = job.reply.send(result);
                    }
                }
            });
        }
        Ok(Self {
            sender,
            timeout: Duration::from_secs(settings.timeout_seconds),
        })
    }
    pub async fn transcribe(&self, audio: Audio) -> Result<Transcript> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        let cancel = Cancel(Arc::new(AtomicBool::new(false)));
        let job = Job {
            audio,
            reply,
            deadline: Instant::now() + self.timeout,
            cancel: cancel.0.clone(),
        };
        self.sender
            .try_send(job)
            .map_err(|_| Error::new("asr_busy", "转写队列已满或不可用"))?;
        tokio::time::timeout(self.timeout, rx)
            .await
            .map_err(|_| Error::new("asr_timeout", "转写超时"))?
            .map_err(|_| Error::new("asr_timeout", "转写已取消或超时"))?
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn audio() -> Audio {
        Audio {
            samples: vec![0.; 1600],
            sample_rate: 16000,
            duration_ms: 100,
        }
    }
    #[tokio::test]
    async fn missing_model() {
        let f = crate::testutil::Fixture::new();
        let q = Queue::new(f.root.clone(), Settings::default()).unwrap();
        assert_eq!(
            Error::from_anyhow(&q.transcribe(audio()).await.unwrap_err()).code,
            "asr_model_missing"
        );
    }
    struct Slow;
    impl Asr for Slow {
        fn transcribe(&self, _: &[f32], _: u32) -> Result<Transcript> {
            std::thread::sleep(Duration::from_millis(120));
            Ok(Transcript {
                text: String::new(),
                lang: None,
                model_id: "test".into(),
                elapsed_ms: 120,
            })
        }
    }
    #[tokio::test]
    async fn bounded_queue_timeout_and_cancel() {
        let mut q = Queue::with_factory(
            Settings {
                queue_length: 1,
                ..Settings::default()
            },
            Arc::new(|| Ok(Box::new(Slow))),
        )
        .unwrap();
        q.timeout = Duration::from_millis(20);
        let first = q.transcribe(audio());
        let second = async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            q.transcribe(audio()).await
        };
        let third = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            q.transcribe(audio()).await
        };
        let (a, b, c) = tokio::join!(first, second, third);
        assert_eq!(Error::from_anyhow(&a.unwrap_err()).code, "asr_timeout");
        assert_eq!(Error::from_anyhow(&b.unwrap_err()).code, "asr_timeout");
        assert_eq!(Error::from_anyhow(&c.unwrap_err()).code, "asr_busy");
    }
    struct Tracked(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for Tracked {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl Asr for Tracked {
        fn transcribe(&self, _: &[f32], _: u32) -> Result<Transcript> {
            Ok(Transcript {
                text: "synthetic".into(),
                lang: None,
                model_id: models::MODEL_ID.into(),
                elapsed_ms: 0,
            })
        }
    }
    #[tokio::test]
    async fn lazy_load_and_idle_release() {
        let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let d = drops.clone();
        let l = loads.clone();
        let q = Queue::with_factory(
            Settings {
                idle_seconds: 1,
                ..Settings::default()
            },
            Arc::new(move || {
                l.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(Tracked(d.clone())))
            }),
        )
        .unwrap();
        assert_eq!(loads.load(Ordering::SeqCst), 0);
        q.transcribe(audio()).await.unwrap();
        q.transcribe(audio()).await.unwrap();
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        q.transcribe(audio()).await.unwrap();
        assert_eq!(loads.load(Ordering::SeqCst), 2);
    }
    #[test]
    #[ignore = "Download model only to /tmp/wechatcli-models; run cargo test real_model -- --ignored"]
    fn real_model() {
        let snapshot = |path: &Path| -> std::collections::BTreeSet<_> {
            std::fs::read_dir(path)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect()
        };
        let temp = std::env::temp_dir();
        let model = Path::new("/tmp/wechatcli-models").join(models::MODEL_ID);
        let temp_before = snapshot(&temp);
        let model_before = snapshot(&model);
        let backend = SenseVoice::load(&model).unwrap();
        let audio = super::super::decode::decode(&super::super::decode::fixture()).unwrap();
        backend
            .transcribe(&audio.samples, audio.sample_rate)
            .unwrap();
        drop(backend);
        assert_eq!(temp_before, snapshot(&temp));
        assert_eq!(model_before, snapshot(&model));
    }
}
