use super::{
    engine::{OcrBackend, OcrOutput, TextBox},
    hevc, output,
};
use crate::Error;
use anyhow::Result;
use std::{ffi::c_char, ptr, slice, time::Instant};

unsafe extern "C" {
    fn wx_vision_languages(size: *mut usize) -> *mut c_char;
    fn wx_vision_recognize(
        bytes: *const u8,
        len: usize,
        parameters: *const *const u8,
        parameter_sizes: *const usize,
        max_side: u32,
        json: *mut *mut c_char,
        json_size: *mut usize,
        decoder_status: *mut i32,
    ) -> i32;
    fn wx_vision_free(json: *mut c_char);
}

fn parse_json<T: serde::de::DeserializeOwned>(json: *mut c_char, size: usize) -> Result<T> {
    if json.is_null() {
        return Err(Error::new("ocr_failed", "Vision 未返回识别结果").into());
    }
    // The bridge transfers ownership of a malloc allocation containing exactly size bytes.
    let result = serde_json::from_slice(unsafe { slice::from_raw_parts(json.cast(), size) });
    unsafe { wx_vision_free(json) };
    Ok(result?)
}

pub(super) fn languages() -> Vec<String> {
    let mut size = 0;
    let json = unsafe { wx_vision_languages(&mut size) };
    parse_json(json, size).unwrap_or_default()
}

pub(super) struct VisionOcr(pub u32);

impl OcrBackend for VisionOcr {
    fn recognize(&mut self, bytes: &[u8]) -> Result<OcrOutput> {
        let start = Instant::now();
        if bytes.is_empty() || bytes.len() > super::MAX_IMAGE_BYTES {
            return Err(Error::new("ocr_invalid_image", "图片为空或字节数超出安全上限").into());
        }
        let mut json = ptr::null_mut();
        let mut size = 0;
        let mut decoder_status = 0;
        // The bridge is synchronous; the queue retires this worker if its deadline expires.
        let status = if hevc::is_hevc(bytes) {
            let picture = hevc::first_picture(bytes)?;
            let sample = picture.length_prefixed();
            let parameters = picture.parameters.map(|nal| nal.as_ptr());
            let lengths = picture.parameters.map(|nal| nal.len());
            // The bridge consumes the borrowed buffers before returning.
            unsafe {
                wx_vision_recognize(
                    sample.as_ptr(),
                    sample.len(),
                    parameters.as_ptr(),
                    lengths.as_ptr(),
                    self.0,
                    &mut json,
                    &mut size,
                    &mut decoder_status,
                )
            }
        } else {
            unsafe {
                wx_vision_recognize(
                    bytes.as_ptr(),
                    bytes.len(),
                    ptr::null(),
                    ptr::null(),
                    self.0,
                    &mut json,
                    &mut size,
                    &mut decoder_status,
                )
            }
        };
        if status == 0 {
            return Ok(output(parse_json::<Vec<TextBox>>(json, size)?, start));
        }
        let mut error = match status {
            1 => Error::new(
                "ocr_invalid_image",
                "图片损坏、尺寸超限或 HEVC 首帧解码失败",
            ),
            3 => Error::new(
                "ocr_decoder_missing",
                "系统未找到可用的 VideoToolbox HEVC 解码器",
            ),
            4 => Error::new("ocr_failed", "VideoToolbox HEVC 解码器运行失败"),
            _ => Error::new("ocr_failed", "Vision 图片识别失败"),
        };
        if decoder_status != 0 {
            error.details = serde_json::json!({"decoder_status": decoder_status});
        }
        Err(error.into())
    }
}
