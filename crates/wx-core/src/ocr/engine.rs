//! PaddleOCR ONNX inference engine (Strategy A: `ort` load-dynamic) and bounded worker queue.
use super::{
    models,
    pipeline::{self, TextBox},
};
use crate::Error;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::{Duration, Instant},
};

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
}

static ORT_ENV: OnceLock<std::result::Result<ort::environment::Environment, String>> =
    OnceLock::new();

fn ensure_ort_env(dylib: &Path) -> Result<&'static ort::environment::Environment> {
    let res = ORT_ENV.get_or_init(|| {
        let env = ort::init_from(dylib)
            .map_err(|e| format!("ONNX Runtime 动态库加载失败: {e}"))?
            .build()
            .map_err(|e| format!("ONNX Runtime 环境初始化失败: {e}"))?;
        Ok(env)
    });
    match res {
        Ok(env) => Ok(env),
        Err(msg) => Err(Error::new("ocr_load_failed", msg).into()),
    }
}

pub struct PaddleOcr {
    det: ort::session::Session,
    rec: ort::session::Session,
    dict: Vec<String>,
    max_side_len: u32,
}

impl PaddleOcr {
    pub fn load(dir: &Path, max_side_len: u32) -> Result<Self> {
        models::verify(dir)?;
        let dylib = models::resolve_ort_dylib(dir).ok_or_else(models::missing)?;
        let env = ensure_ort_env(&dylib)?;

        let det = ort::session::Session::builder(env)
            .map_err(|_| Error::new("ocr_load_failed", "创建 OCR 检测会话失败"))?
            .with_intra_threads(2)
            .map_err(|_| Error::new("ocr_load_failed", "配置 OCR 线程失败"))?
            .commit_from_file(dir.join("det.onnx"))
            .map_err(|_| Error::new("ocr_load_failed", "加载 det.onnx 失败"))?;

        let rec = ort::session::Session::builder(env)
            .map_err(|_| Error::new("ocr_load_failed", "创建 OCR 识别会话失败"))?
            .with_intra_threads(2)
            .map_err(|_| Error::new("ocr_load_failed", "配置 OCR 线程失败"))?
            .commit_from_file(dir.join("rec.onnx"))
            .map_err(|_| Error::new("ocr_load_failed", "加载 rec.onnx 失败"))?;

        let keys_raw = std::fs::read_to_string(dir.join("keys.txt"))
            .map_err(|_| Error::new("ocr_load_failed", "读取 PaddleOCR 字典失败"))?;
        let dict = pipeline::load_dictionary(&keys_raw);

        Ok(Self {
            det,
            rec,
            dict,
            max_side_len,
        })
    }
}

impl OcrBackend for PaddleOcr {
    fn recognize(&mut self, image_bytes: &[u8]) -> Result<OcrOutput> {
        let start = Instant::now();
        let img = pipeline::decode_image_memory(image_bytes)?;
        let (orig_w, orig_h) = img.dimensions();

        // 1. DBNet text detection
        let (det_data, det_h, det_w) = pipeline::prepare_det_input(&img, self.max_side_len);
        let det_tensor = ort::value::Tensor::from_array(([1usize, 3, det_h, det_w], det_data))
            .map_err(|_| Error::new("ocr_failed", "构造检测输入张量失败"))?;
        let det_outputs = self
            .det
            .run(ort::inputs![det_tensor])
            .map_err(|_| Error::new("ocr_failed", "OCR 文本检测推理失败"))?;
        let (det_shape, det_slice) = det_outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| Error::new("ocr_failed", "提取检测输出张量失败"))?;
        let out_h = det_shape.get(2).copied().unwrap_or(det_h as i64).max(1) as usize;
        let out_w = det_shape.get(3).copied().unwrap_or(det_w as i64).max(1) as usize;
        let rects =
            pipeline::extract_text_boxes(det_slice, out_w, out_h, orig_w, orig_h, 0.3, 0.5, 1.6);
        drop(det_outputs);

        // 2. SVTR text recognition per detected line
        let mut boxes = Vec::with_capacity(rects.len());
        let mut lines = Vec::with_capacity(rects.len());
        let mut conf_sum = 0.0f32;

        for rect in rects {
            let (rec_data, rec_h, rec_w) = pipeline::prepare_rec_crop(&img, rect);
            let rec_tensor = ort::value::Tensor::from_array(([1usize, 3, rec_h, rec_w], rec_data))
                .map_err(|_| Error::new("ocr_failed", "构造识别输入张量失败"))?;
            let rec_outputs = self
                .rec
                .run(ort::inputs![rec_tensor])
                .map_err(|_| Error::new("ocr_failed", "OCR 文本识别推理失败"))?;
            let (rec_shape, rec_slice) = rec_outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|_| Error::new("ocr_failed", "提取识别输出张量失败"))?;
            let seq_len = rec_shape.get(1).copied().unwrap_or(0).max(0) as usize;
            let vocab = rec_shape.get(2).copied().unwrap_or(0).max(0) as usize;
            let (line_text, conf) = pipeline::ctc_decode(rec_slice, seq_len, vocab, &self.dict);
            let trimmed = line_text.trim();
            if !trimmed.is_empty() && conf >= 0.4 {
                conf_sum += conf;
                lines.push(trimmed.to_owned());
                boxes.push(TextBox {
                    x: rect.x,
                    y: rect.y,
                    width: rect.width,
                    height: rect.height,
                    text: trimmed.to_owned(),
                    confidence: conf,
                });
            }
        }

        let avg_confidence = if boxes.is_empty() {
            0.0
        } else {
            conf_sum / (boxes.len() as f32)
        };

        Ok(OcrOutput {
            text: lines.join("\n"),
            boxes,
            avg_confidence,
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
    pub max_side_len: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            idle_seconds: 600,
            concurrency: 1,
            queue_length: 32,
            timeout_seconds: 60,
            max_side_len: 960,
        }
    }
}

struct Job {
    image_bytes: Vec<u8>,
    deadline: Instant,
    cancel: Arc<AtomicBool>,
    reply: tokio::sync::oneshot::Sender<Result<OcrOutput>>,
}

struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub type Factory = Arc<dyn Fn() -> Result<Box<dyn OcrBackend>> + Send + Sync>;

pub struct Queue {
    sender: crossbeam_channel::Sender<Job>,
    timeout: Duration,
}

impl Queue {
    pub fn new(models_root: PathBuf, settings: Settings) -> Result<Self> {
        let max_side = settings.max_side_len;
        Self::with_factory(
            settings,
            Arc::new(move || {
                Ok(Box::new(PaddleOcr::load(
                    &models::model_dir(&models_root),
                    max_side,
                )?))
            }),
        )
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
        let (sender, receiver) = crossbeam_channel::bounded::<Job>(settings.queue_length);
        for _ in 0..settings.concurrency {
            let rx = receiver.clone();
            let factory = factory.clone();
            let idle = Duration::from_secs(settings.idle_seconds);
            std::thread::spawn(move || {
                let mut model: Option<Box<dyn OcrBackend>> = None;
                loop {
                    let next = match model {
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
                            let result = (|| -> Result<OcrOutput> {
                                if model.is_none() {
                                    model = Some(factory()?);
                                }
                                model.as_mut().unwrap().recognize(&job.image_bytes)
                            })();
                            let _ = job.reply.send(result);
                        }
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                            // Release ONNX sessions back to OS memory after idle timeout.
                            model = None;
                        }
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                    }
                }
            });
        }
        Ok(Self {
            sender,
            timeout: Duration::from_secs(settings.timeout_seconds),
        })
    }

    pub async fn recognize(&self, image_bytes: Vec<u8>) -> Result<OcrOutput> {
        let cancel = Arc::new(AtomicBool::new(false));
        let _guard = Cancel(cancel.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.sender
            .try_send(Job {
                image_bytes,
                deadline: Instant::now() + self.timeout,
                cancel,
                reply: tx,
            })
            .map_err(|e| match e {
                crossbeam_channel::TrySendError::Full(_) => {
                    Error::new("ocr_queue_full", "图片识别队列已满，请稍后重试")
                }
                crossbeam_channel::TrySendError::Disconnected(_) => {
                    Error::new("ocr_failed", "图片识别服务已停止")
                }
            })?;
        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(Error::new("ocr_failed", "图片识别任务异常中止").into()),
            Err(_) => Err(Error::new("ocr_timeout", "图片识别超时").into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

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
            Ok(OcrOutput {
                text: format!("bytes:{}", bytes.len()),
                boxes: vec![],
                avg_confidence: 0.99,
                model_id: models::MODEL_ID.into(),
                elapsed_ms: 1,
            })
        }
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
                max_side_len: 960,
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
