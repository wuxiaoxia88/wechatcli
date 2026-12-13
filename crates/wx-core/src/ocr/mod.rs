//! In-memory system OCR.
//! Never writes decrypted image files or intermediate image artifacts to disk (D1/D6).
use crate::{
    attachment::{
        attachment_id::AttachmentId,
        decoder::{self, DecodedImage, V2KeyMaterial},
        image_key, resolver,
    },
    cache::DbCache,
    Error,
};
use anyhow::Result;
use std::io::Read;

const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

pub mod engine;
pub mod service;

pub struct ResolvedMemoryImage {
    pub md5: String,
    pub decoded: DecodedImage,
}

/// Resolve the attachment's MD5 from `message_resource.db` without reading or decrypting `.dat`.
pub async fn resolve_image_md5(db: &DbCache, id: &AttachmentId) -> Result<Option<String>> {
    let resource_db = db
        .get("message/message_resource.db")
        .await
        .map_err(resolver::resource_error)?
        .ok_or_else(|| Error::new("missing_key", "附件资源库不可用，请检查密钥"))?;
    let id = id.clone();
    tokio::task::spawn_blocking(move || {
        let conn = resource_db.open().map_err(resolver::lookup_failed)?;
        Ok(
            resolver::lookup_md5_blocking(&conn, &id.chat, id.local_id, id.create_time, 3)?
                .map(|m| m.md5),
        )
    })
    .await?
}

/// Resolve and decrypt a WeChat `.dat` image completely in memory (zero disk writes).
pub async fn read_image_in_memory(db: &DbCache, id: &AttachmentId) -> Result<ResolvedMemoryImage> {
    let resource_db = db
        .get("message/message_resource.db")
        .await
        .map_err(resolver::resource_error)?
        .ok_or_else(|| Error::new("missing_key", "附件资源库不可用，请检查密钥"))?;
    let wxchat_base = db
        .db_dir()
        .parent()
        .ok_or_else(|| Error::new("media_read_failed", "无法推断微信数据根目录"))?
        .to_path_buf();
    let attach_root = resolver::attach_root_for(&wxchat_base);
    let id = id.clone();

    tokio::task::spawn_blocking(move || -> Result<ResolvedMemoryImage> {
        let resolved =
            resolver::resolve_blocking(&id, &resource_db, &attach_root).map_err(|err| {
                let error = Error::from_anyhow(&err);
                if error.code == "source_not_found" {
                    Error::new("image_not_found", "未找到本地加密图片文件")
                } else {
                    error
                }
            })?;
        let unreadable = |_| Error::new("media_read_failed", "无法读取加密图片文件");
        let mut dat_bytes = Vec::new();
        std::fs::File::open(&resolved.dat_path)
            .map_err(unreadable)?
            .take(MAX_IMAGE_BYTES as u64 + 1)
            .read_to_end(&mut dat_bytes)
            .map_err(unreadable)?;
        if dat_bytes.is_empty() || dat_bytes.len() > MAX_IMAGE_BYTES {
            return Err(Error::new("ocr_invalid_image", "图片为空或字节数超出安全上限").into());
        }

        let key_material = if dat_bytes.starts_with(&decoder::V2_MAGIC) {
            image_key::default_provider().and_then(|provider| {
                let account = wxchat_base.file_name()?.to_str()?;
                provider.get_key(account).ok()
            })
        } else {
            None
        };
        let v2_key = match key_material.as_ref() {
            Some(km) => V2KeyMaterial {
                aes_key: Some(&km.aes_key),
                xor_key: km.xor_key,
            },
            None => V2KeyMaterial::default(),
        };

        let decoded = decoder::dispatch(&dat_bytes, v2_key)
            .map_err(|_| Error::new("image_decode_failed", "图片 .dat 解密失败"))?;
        if decoded.format == "bin" {
            return Err(Error::new(
                "ocr_unsupported_format",
                &format!("暂不支持该图片容器格式: {}", decoded.format),
            )
            .into());
        }
        Ok(ResolvedMemoryImage {
            md5: resolved.md5,
            decoded,
        })
    })
    .await?
}

#[cfg(any(target_os = "macos", windows))]
mod hevc;
#[cfg(target_os = "macos")]
mod vision;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub const MODEL_ID: &str = "apple-vision-accurate";
#[cfg(windows)]
pub const MODEL_ID: &str = "windows-media-ocr";
#[cfg(not(any(target_os = "macos", windows)))]
pub const MODEL_ID: &str = "unsupported";

fn system_backend(max_side: u32) -> Result<Box<dyn engine::OcrBackend>> {
    #[cfg(target_os = "macos")]
    return Ok(Box::new(vision::VisionOcr(max_side)));
    #[cfg(windows)]
    return Ok(Box::new(windows::WindowsOcr::new(max_side)?));
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = max_side;
        Err(Error::new(
            "ocr_unsupported_platform",
            "系统 OCR 仅支持 macOS 和 Windows",
        )
        .into())
    }
}

pub fn status() -> serde_json::Value {
    #[cfg(target_os = "macos")]
    let (backend, languages, decoder) = ("apple-vision", vision::languages(), "videotoolbox");
    #[cfg(windows)]
    let (languages, available) = windows::probe();
    #[cfg(windows)]
    let (backend, decoder) = (
        "windows-media-ocr",
        if windows::ffmpeg_available() {
            "ffmpeg"
        } else {
            "missing"
        },
    );
    #[cfg(not(any(target_os = "macos", windows)))]
    let (backend, languages, decoder) = ("unsupported", Vec::<String>::new(), "missing");
    #[cfg(not(windows))]
    let available = !languages.is_empty();
    let status = serde_json::json!({
        "backend": backend,
        "available": available,
        "languages": languages,
        "hevc_decoder": decoder
    });
    #[cfg(windows)]
    if !available {
        let mut status = status;
        status["error"] = serde_json::json!(windows::unavailable());
        return status;
    }
    status
}

#[cfg(any(target_os = "macos", windows))]
fn output(mut boxes: Vec<engine::TextBox>, start: std::time::Instant) -> engine::OcrOutput {
    // Group by vertical center without using a non-transitive sort comparator.
    let center = |b: &engine::TextBox| b.y + b.height / 2;
    boxes.sort_by_key(|b| (center(b), b.x));
    let mut remaining = boxes.as_mut_slice();
    while let Some(first) = remaining.first() {
        let bottom = center(first) + first.height / 2;
        let count = 1 + remaining[1..]
            .iter()
            .take_while(|b| center(b) <= bottom)
            .count();
        remaining[..count].sort_by_key(|b| b.x);
        remaining = &mut remaining[count..];
    }
    engine::OcrOutput {
        text: boxes
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        avg_confidence: if boxes.is_empty() {
            0.0
        } else {
            boxes.iter().map(|b| b.confidence).sum::<f32>() / boxes.len() as f32
        },
        boxes,
        model_id: MODEL_ID.into(),
        elapsed_ms: start.elapsed().as_millis() as u64,
    }
}
