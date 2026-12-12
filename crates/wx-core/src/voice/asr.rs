use super::{decode::Audio, models};
use crate::{
    worker::{ErrorCodes, WorkerQueue},
    Error,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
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
pub type Factory = Arc<dyn Fn() -> Result<Box<dyn Asr>> + Send + Sync>;
pub struct Queue(WorkerQueue<Audio, Transcript, Box<dyn Asr>>);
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
        Ok(Self(WorkerQueue::spawn(
            settings.concurrency,
            settings.queue_length,
            Duration::from_secs(settings.idle_seconds),
            Duration::from_secs(settings.timeout_seconds),
            ErrorCodes {
                full: ("asr_busy", "转写队列已满或不可用"),
                disconnected: ("asr_busy", "转写队列已满或不可用"),
                timeout: ("asr_timeout", "转写超时"),
                aborted: ("asr_timeout", "转写已取消或超时"),
            },
            move || factory(),
            |backend, audio: Audio, _deadline| {
                backend.transcribe(&audio.samples, audio.sample_rate)
            },
        )))
    }
    pub async fn transcribe(&self, audio: Audio) -> Result<Transcript> {
        self.0.submit(audio).await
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
        q.0.timeout = Duration::from_millis(20);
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
    use std::sync::atomic::Ordering;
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
