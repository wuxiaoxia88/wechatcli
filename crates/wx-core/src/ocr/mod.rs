//! In-memory PaddleOCR image recognition pipeline (Strategy A: `ort` load-dynamic).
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

pub mod engine;
pub mod models;
pub mod pipeline;
pub mod service;

pub struct ResolvedMemoryImage {
    pub md5: String,
    pub decoded: DecodedImage,
}

/// Resolve the attachment's MD5 from `message_resource.db` without reading or decrypting `.dat`.
pub async fn resolve_image_md5(db: &DbCache, id: &AttachmentId) -> Result<Option<String>> {
    let resource_db = db
        .get("message/message_resource.db")
        .await?
        .ok_or_else(|| Error::new("missing_key", "附件资源库不可用，请检查密钥"))?;
    let id = id.clone();
    tokio::task::spawn_blocking(move || {
        let conn = resource_db.open()?;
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
        .await?
        .ok_or_else(|| Error::new("missing_key", "附件资源库不可用，请检查密钥"))?;
    let wxchat_base = db
        .db_dir()
        .parent()
        .ok_or_else(|| Error::new("media_read_failed", "无法推断微信数据根目录"))?
        .to_path_buf();
    let attach_root = resolver::attach_root_for(&wxchat_base);
    let id = id.clone();

    tokio::task::spawn_blocking(move || -> Result<ResolvedMemoryImage> {
        let resolved = resolver::resolve_blocking(&id, &resource_db, &attach_root)
            .map_err(|_| Error::new("image_not_found", "未找到本地加密图片文件"))?;
        let dat_bytes = std::fs::read(&resolved.dat_path)
            .map_err(|_| Error::new("media_read_failed", "无法读取加密图片文件"))?;

        let provider = image_key::default_provider();
        let key_material = provider.as_ref().and_then(|p| {
            let wxid = wxchat_base.file_name()?.to_str()?;
            if wxid.is_empty() {
                None
            } else {
                p.get_key(wxid).ok()
            }
        });
        let v2_key = match key_material.as_ref() {
            Some(km) => V2KeyMaterial {
                aes_key: Some(&km.aes_key),
                xor_key: km.xor_key,
            },
            None => V2KeyMaterial::default(),
        };

        let decoded = decoder::dispatch(&dat_bytes, v2_key)
            .map_err(|_| Error::new("image_decode_failed", "图片 .dat 解密失败"))?;
        if decoded.format == "hevc" || decoded.format == "bin" {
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
