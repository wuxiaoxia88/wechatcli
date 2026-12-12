//! System OCR contract and shared worker queue.
use crate::{
    worker::{ErrorCodes, WorkerQueue},
    Error,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Pixel coordinates in the original image, with the origin at the top left.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TextBox {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub text: String,
    pub confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrOutput {
    pub text: String,
    pub boxes: Vec<TextBox>,
    pub avg_confidence: f32,
    pub model_id: String,
    pub elapsed_ms: u64,
}

pub trait OcrBackend: Send {
    fn recognize(&mut self, image_bytes: &[u8]) -> Result<OcrOutput>;

    fn recognize_until(&mut self, image_bytes: &[u8], _deadline: Instant) -> Result<OcrOutput> {
        self.recognize(image_bytes)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub idle_seconds: u64,
    pub concurrency: usize,
    pub queue_length: usize,
    pub timeout_seconds: u64,
    pub max_side_len: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            idle_seconds: 600,
            concurrency: 1,
            queue_length: 32,
            timeout_seconds: 60,
            max_side_len: 1400,
        }
    }
}

pub type Factory = Arc<dyn Fn() -> Result<Box<dyn OcrBackend>> + Send + Sync>;

pub struct Queue(WorkerQueue<Vec<u8>, OcrOutput, Box<dyn OcrBackend>>);

impl Queue {
    pub fn new(settings: Settings) -> Result<Self> {
        let max_side = settings.max_side_len;
        Self::with_factory(settings, Arc::new(move || super::system_backend(max_side)))
    }

    pub fn with_factory(settings: Settings, factory: Factory) -> Result<Self> {
        if settings.concurrency == 0
            || settings.concurrency > 8
            || settings.queue_length == 0
            || settings.queue_length > 1024
            || settings.idle_seconds == 0
            || settings.timeout_seconds == 0
            || settings.timeout_seconds > 120
            || settings.max_side_len < 64
        {
            return Err(Error::new("ocr_invalid_config", "OCR 配置超出范围").into());
        }
        Ok(Self(WorkerQueue::spawn(
            settings.concurrency,
            settings.queue_length,
            Duration::from_secs(settings.idle_seconds),
            Duration::from_secs(settings.timeout_seconds),
            ErrorCodes {
                full: ("ocr_queue_full", "图片识别队列已满，请稍后重试"),
                disconnected: ("ocr_failed", "图片识别服务已停止"),
                timeout: ("ocr_timeout", "图片识别超时"),
                aborted: ("ocr_failed", "图片识别任务异常中止"),
            },
            move || factory(),
            |backend, bytes: Vec<u8>, deadline| backend.recognize_until(&bytes, deadline),
        )))
    }

    pub async fn recognize(&self, image_bytes: Vec<u8>) -> Result<OcrOutput> {
        self.0.submit(image_bytes).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeOcr {
        drops: Arc<AtomicUsize>,
    }
    impl Drop for FakeOcr {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl OcrBackend for FakeOcr {
        fn recognize(&mut self, bytes: &[u8]) -> Result<OcrOutput> {
            if bytes == b"slow" {
                std::thread::sleep(Duration::from_secs(3));
            }
            Ok(OcrOutput {
                text: format!("bytes:{}", bytes.len()),
                boxes: vec![],
                avg_confidence: 0.99,
                model_id: super::super::MODEL_ID.into(),
                elapsed_ms: 1,
            })
        }
    }

    #[test]
    fn accepts_legacy_ocr_config() {
        let settings: Settings = serde_json::from_str(
            r#"{"max_side_len":960,"old_ort_path":"synthetic","idle_seconds":45}"#,
        )
        .unwrap();
        assert_eq!(settings.max_side_len, 960);
        assert_eq!(settings.idle_seconds, 45);
        assert_eq!(
            settings.timeout_seconds,
            Settings::default().timeout_seconds
        );
    }

    #[tokio::test]
    async fn timed_out_worker_is_replaced() {
        let drops = Arc::new(AtomicUsize::new(0));
        let d = drops.clone();
        let queue = Queue::with_factory(
            Settings {
                timeout_seconds: 1,
                ..Settings::default()
            },
            Arc::new(move || Ok(Box::new(FakeOcr { drops: d.clone() }))),
        )
        .unwrap();
        let error = queue.recognize(b"slow".to_vec()).await.unwrap_err();
        assert_eq!(Error::from_anyhow(&error).code, "ocr_timeout");
        assert_eq!(
            queue.recognize(b"next".to_vec()).await.unwrap().text,
            "bytes:4"
        );
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        tokio::time::timeout(Duration::from_secs(4), async {
            while drops.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn lazy_load_and_idle_release() {
        let loads = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let l = loads.clone();
        let d = drops.clone();
        let q = Queue::with_factory(
            Settings {
                idle_seconds: 1,
                concurrency: 1,
                queue_length: 4,
                timeout_seconds: 5,
                max_side_len: 1400,
            },
            Arc::new(move || {
                l.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(FakeOcr { drops: d.clone() }))
            }),
        )
        .unwrap();
        assert_eq!(loads.load(Ordering::SeqCst), 0);
        let out = q.recognize(b"synthetic".to_vec()).await.unwrap();
        assert_eq!(out.text, "bytes:9");
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}
