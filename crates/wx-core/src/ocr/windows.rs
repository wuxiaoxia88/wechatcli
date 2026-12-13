use super::{
    engine::{OcrBackend, OcrOutput, TextBox},
    hevc, output,
};
use crate::Error;
use ::windows::{
    core::HSTRING,
    Foundation::AsyncStatus,
    Globalization::Language,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::System::{
        Threading::CREATE_NO_WINDOW,
        WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
    },
};
use anyhow::Result;
use image::{imageops::FilterType, GenericImageView, ImageReader, Limits};
use std::{
    io::{Cursor, Read, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

struct Apartment;

impl Apartment {
    fn new() -> Result<Self> {
        // Worker threads own the apartment for as long as they own the engine.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|_| unavailable())?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

fn failed() -> Error {
    Error::new("ocr_failed", "Windows 系统图片识别失败")
}

fn invalid() -> Error {
    Error::new("ocr_invalid_image", "图片损坏、为空或尺寸超出安全上限")
}

fn timeout() -> Error {
    Error::new("ocr_timeout", "图片识别超时")
}

pub(super) fn chinese(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("zh") || tag.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("zh-"))
}

fn installed_languages() -> ::windows::core::Result<Vec<String>> {
    let languages = OcrEngine::AvailableRecognizerLanguages()?;
    (0..languages.Size()?)
        .map(|i| Ok(languages.GetAt(i)?.LanguageTag()?.to_string_lossy()))
        .collect()
}

pub(super) fn unavailable() -> Error {
    let mut e = Error::new("ocr_unavailable", "无法启动 Windows 系统 OCR");
    e.hint=Some("请检查应用包标识，在设置 → 时间和语言 → 中文（简体）安装光学字符识别功能，重启 daemon 后运行 wx ocr status".into());
    e
}

fn missing_decoder() -> Error {
    let mut e = Error::new("hevc_decoder_missing", "无法启动 Windows HEVC 解码器");
    e.hint = Some("请安装 ffmpeg，把 ffmpeg.exe 所在目录加入 PATH，重启 daemon 后重试".into());
    e
}

pub(super) fn probe() -> (Vec<String>, bool) {
    let mut languages = Vec::new();
    let available = WindowsOcr::create(4096, &mut languages).is_ok();
    (languages, available)
}

pub(super) struct WindowsOcr {
    engine: OcrEngine,
    max_side: u32,
    _apartment: Apartment,
}

impl WindowsOcr {
    pub fn new(max_side: u32) -> Result<Self> {
        Self::create(max_side, &mut Vec::new())
    }

    fn create(max_side: u32, installed: &mut Vec<String>) -> Result<Self> {
        let apartment = Apartment::new()?;
        *installed = installed_languages().map_err(|_| unavailable())?;
        let tag = installed
            .iter()
            .find(|tag| chinese(tag))
            .ok_or_else(unavailable)?;
        let engine = Language::CreateLanguage(&HSTRING::from(tag.as_str()))
            .and_then(|language| OcrEngine::TryCreateFromLanguage(&language))
            .map_err(|_| unavailable())?;
        let max_side = max_side.min(OcrEngine::MaxImageDimension().map_err(|_| unavailable())?);
        if max_side == 0 {
            return Err(unavailable().into());
        }
        Ok(Self {
            engine,
            max_side,
            _apartment: apartment,
        })
    }
}

fn ffmpeg_path() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("ffmpeg.exe"))
        .find(|path| path.is_file())
}

pub(super) fn ffmpeg_available() -> bool {
    ffmpeg_path().is_some()
}

fn decode_hevc(bytes: &[u8], deadline: Instant) -> Result<Vec<u8>> {
    let picture = hevc::first_picture(bytes)?;
    let tool = ffmpeg_path().ok_or_else(missing_decoder)?;
    let mut child = Command::new(tool)
        .args([
            "-nostdin",
            "-xerror",
            "-loglevel",
            "error",
            "-max_pixels",
            "36000000",
            "-f",
            "hevc",
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(|_| missing_decoder())?;
    let mut input = child.stdin.take().ok_or_else(missing_decoder)?;
    let stdout = child.stdout.take().ok_or_else(missing_decoder)?;
    let stream = picture.annex_b();
    let overflow = AtomicBool::new(false);
    thread::scope(|scope| {
        let writer = scope.spawn(move || input.write_all(&stream));
        let owner = thread::current();
        let overflow = &overflow;
        let reader = scope.spawn(move || {
            let mut png = Vec::new();
            // Bound encoded output as well as the decoder's pixel allocation.
            stdout
                .take(super::MAX_IMAGE_BYTES as u64 + 1)
                .read_to_end(&mut png)?;
            if png.len() > super::MAX_IMAGE_BYTES {
                overflow.store(true, Ordering::Release);
                owner.unpark();
            }
            Ok::<_, std::io::Error>(png)
        });
        let status = loop {
            if overflow.load(Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                break Err(invalid());
            }
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if Instant::now() < deadline => thread::park_timeout(
                    Duration::from_millis(10)
                        .min(deadline.saturating_duration_since(Instant::now())),
                ),
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(if result.is_ok() { timeout() } else { failed() });
                }
            }
        };
        let _ = writer.join();
        let png = reader
            .join()
            .map_err(|_| failed())?
            .map_err(|_| invalid())?;
        if png.len() > super::MAX_IMAGE_BYTES || !status?.success() || png.is_empty() {
            return Err(invalid().into());
        }
        Ok(png)
    })
}

impl OcrBackend for WindowsOcr {
    fn recognize(&mut self, bytes: &[u8]) -> Result<OcrOutput> {
        self.recognize_until(bytes, Instant::now() + Duration::from_secs(60))
    }

    fn recognize_until(&mut self, bytes: &[u8], deadline: Instant) -> Result<OcrOutput> {
        let start = Instant::now();
        if bytes.is_empty() || bytes.len() > super::MAX_IMAGE_BYTES {
            return Err(invalid().into());
        }
        let hevc;
        let bytes = if hevc::is_hevc(bytes) {
            hevc = decode_hevc(bytes, deadline)?;
            &hevc
        } else {
            bytes
        };
        let mut reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|_| invalid())?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(16000);
        limits.max_image_height = Some(16000);
        limits.max_alloc = Some(36000000 * 8);
        reader.limits(limits);
        let mut decoder = reader.into_decoder().map_err(|_| invalid())?;
        use image::ImageDecoder;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 36000000 {
            return Err(invalid().into());
        }
        let orientation = decoder.orientation().map_err(|_| invalid())?;
        let mut image = image::DynamicImage::from_decoder(decoder).map_err(|_| invalid())?;
        image.apply_orientation(orientation);
        let (w, h) = image.dimensions();
        if w.max(h) > self.max_side {
            image = image.resize(self.max_side, self.max_side, FilterType::Triangle);
        }
        let (scaled_w, scaled_h) = image.dimensions();
        let buffer = DataWriter::new()
            .and_then(|writer| {
                writer.WriteBytes(image.into_luma8().as_raw())?;
                writer.DetachBuffer()
            })
            .map_err(|_| failed())?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Gray8,
            scaled_w as i32,
            scaled_h as i32,
        )
        .map_err(|_| failed())?;
        if Instant::now() >= deadline {
            return Err(timeout().into());
        }
        let op = self.engine.RecognizeAsync(&bitmap).map_err(|_| failed())?;
        while op.Status().map_err(|_| failed())? == AsyncStatus::Started {
            if Instant::now() >= deadline {
                let _ = op.Cancel();
                return Err(timeout().into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        let result = op.GetResults().map_err(|_| failed())?;
        let boxes = (|| -> ::windows::core::Result<Vec<TextBox>> {
            let lines = result.Lines()?;
            let mut boxes = Vec::new();
            let sx = w as f32 / scaled_w as f32;
            let sy = h as f32 / scaled_h as f32;
            for index in 0..lines.Size()? {
                let line = lines.GetAt(index)?;
                let words = line.Words()?;
                let (mut left, mut top, mut right, mut bottom) =
                    (scaled_w as f32, scaled_h as f32, 0.0f32, 0.0f32);
                let size = words.Size()?;
                if size == 0 {
                    continue;
                }
                for i in 0..size {
                    let rect = words.GetAt(i)?.BoundingRect()?;
                    left = left.min(rect.X);
                    top = top.min(rect.Y);
                    right = right.max(rect.X + rect.Width);
                    bottom = bottom.max(rect.Y + rect.Height);
                }
                let x = (left * sx).clamp(0.0, w as f32).round() as u32;
                let y = (top * sy).clamp(0.0, h as f32).round() as u32;
                boxes.push(TextBox {
                    x,
                    y,
                    width: ((right * sx).clamp(0.0, w as f32).round() as u32).saturating_sub(x),
                    height: ((bottom * sy).clamp(0.0, h as f32).round() as u32).saturating_sub(y),
                    text: line.Text()?.to_string_lossy(),
                    // Windows.Media.Ocr does not expose a confidence score.
                    confidence: 0.0,
                });
            }
            Ok(boxes)
        })()
        .map_err(|_| failed())?;
        Ok(output(boxes, start))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capability_errors_are_actionable() {
        for (e, code) in [
            (unavailable(), "ocr_unavailable"),
            (missing_decoder(), "hevc_decoder_missing"),
        ] {
            assert_eq!(e.code, code);
            assert!(e.hint.is_some_and(|h| !h.is_empty()));
        }
    }
}
