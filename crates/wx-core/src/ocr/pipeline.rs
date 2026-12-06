//! Pure-Rust PaddleOCR (PP-OCRv4/v5) image preprocessing & postprocessing pipeline.
//! All operations execute purely in memory without creating temporary image files (D6).
use crate::Error;
use anyhow::Result;
use image::{imageops::FilterType, DynamicImage, GenericImageView, RgbImage};
use std::collections::VecDeque;

/// Maximum decoded image pixels (~36 MP) to guard against decompression bombs / OOM.
const MAX_IMAGE_PIXELS: u64 = 6000 * 6000;

/// Detected & recognized text line bounding box (in original image coordinates).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct TextBox {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub text: String,
    pub confidence: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Decode raw image bytes (JPEG/PNG/GIF/WEBP/BMP/TIFF) strictly in memory.
pub fn decode_image_memory(bytes: &[u8]) -> Result<RgbImage> {
    if bytes.is_empty() {
        return Err(Error::new("ocr_invalid_image", "图片数据为空").into());
    }
    let img: DynamicImage = image::load_from_memory(bytes)
        .map_err(|_| Error::new("ocr_invalid_image", "无法解码图片字节"))?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || (u64::from(w) * u64::from(h)) > MAX_IMAGE_PIXELS {
        return Err(Error::new("ocr_invalid_image", "图片尺寸无效或超出安全上限").into());
    }
    Ok(img.to_rgb8())
}

/// Prepare DBNet detection tensor `[1, 3, H, W]` (NCHW, ImageNet-normalized) where H and W are multiples of 32.
pub fn prepare_det_input(img: &RgbImage, max_side_len: u32) -> (Vec<f32>, usize, usize) {
    let (orig_w, orig_h) = img.dimensions();
    let max_side = orig_w.max(orig_h);
    let ratio = if max_side > max_side_len && max_side_len >= 64 {
        max_side_len as f32 / max_side as f32
    } else {
        1.0
    };
    let resize_w = (((orig_w as f32 * ratio) / 32.0).round().max(1.0) as u32) * 32;
    let resize_h = (((orig_h as f32 * ratio) / 32.0).round().max(1.0) as u32) * 32;

    let resized = if resize_w == orig_w && resize_h == orig_h {
        img.clone()
    } else {
        image::imageops::resize(img, resize_w, resize_h, FilterType::Triangle)
    };

    let w = resize_w as usize;
    let h = resize_h as usize;
    let plane = w * h;
    let mut tensor = vec![0.0f32; 3 * plane];
    // PaddleOCR DBNet normalization: (px / 255.0 - mean) / std
    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const STD: [f32; 3] = [0.229, 0.224, 0.225];

    for y in 0..h {
        for x in 0..w {
            let p = resized.get_pixel(x as u32, y as u32).0;
            let idx = y * w + x;
            tensor[idx] = (f32::from(p[0]) / 255.0 - MEAN[0]) / STD[0];
            tensor[plane + idx] = (f32::from(p[1]) / 255.0 - MEAN[1]) / STD[1];
            tensor[2 * plane + idx] = (f32::from(p[2]) / 255.0 - MEAN[2]) / STD[2];
        }
    }
    (tensor, h, w)
}

/// Extract text line bounding boxes from a DBNet probability map `[map_h, map_w]`,
/// expand via PaddleOCR unclip ratio, scale back to `(orig_w, orig_h)`, and sort in reading order.
pub fn extract_text_boxes(
    prob_map: &[f32],
    map_w: usize,
    map_h: usize,
    orig_w: u32,
    orig_h: u32,
    thresh: f32,
    box_thresh: f32,
    unclip_ratio: f32,
) -> Vec<Rect> {
    if map_w == 0 || map_h == 0 || prob_map.len() < map_w * map_h {
        return vec![];
    }
    let mut visited = vec![false; map_w * map_h];
    let mut raw_boxes = Vec::new();
    let mut queue = VecDeque::new();

    for sy in 0..map_h {
        for sx in 0..map_w {
            let start_idx = sy * map_w + sx;
            if visited[start_idx] || prob_map[start_idx] < thresh {
                continue;
            }
            visited[start_idx] = true;
            queue.push_back((sx, sy));

            let (mut min_x, mut max_x) = (sx, sx);
            let (mut min_y, mut max_y) = (sy, sy);
            let mut sum_prob = 0.0f32;
            let mut count = 0usize;

            while let Some((x, y)) = queue.pop_front() {
                let p = prob_map[y * map_w + x];
                sum_prob += p;
                count += 1;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);

                for (dx, dy) in [(-1isize, 0isize), (1, 0), (0, -1), (0, 1)] {
                    let nx = x as isize + dx;
                    let ny = y as isize + dy;
                    if nx >= 0 && nx < map_w as isize && ny >= 0 && ny < map_h as isize {
                        let ux = nx as usize;
                        let uy = ny as usize;
                        let nidx = uy * map_w + ux;
                        if !visited[nidx] && prob_map[nidx] >= thresh {
                            visited[nidx] = true;
                            queue.push_back((ux, uy));
                        }
                    }
                }
            }

            if count < 4 {
                continue;
            }
            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            if bw < 3.0 || bh < 3.0 {
                continue;
            }
            let mean_score = sum_prob / (count as f32);
            if mean_score < box_thresh {
                continue;
            }

            // PaddleOCR DBNet unclip approximation for axis-aligned box:
            // distance = area * unclip_ratio / perimeter
            let area = bw * bh;
            let perimeter = 2.0 * (bw + bh);
            let pad = (area * unclip_ratio / perimeter).max(1.0);

            let scale_x = orig_w as f32 / map_w as f32;
            let scale_y = orig_h as f32 / map_h as f32;

            let x0 = ((min_x as f32 - pad).max(0.0) * scale_x).floor() as u32;
            let y0 = ((min_y as f32 - pad).max(0.0) * scale_y).floor() as u32;
            let x1 = (((max_x as f32 + 1.0 + pad).min(map_w as f32)) * scale_x).ceil() as u32;
            let y1 = (((max_y as f32 + 1.0 + pad).min(map_h as f32)) * scale_y).ceil() as u32;

            let x1 = x1.min(orig_w);
            let y1 = y1.min(orig_h);
            if x1 > x0 + 2 && y1 > y0 + 2 {
                raw_boxes.push(Rect {
                    x: x0,
                    y: y0,
                    width: x1 - x0,
                    height: y1 - y0,
                });
            }
        }
    }

    sort_reading_order(&mut raw_boxes);
    raw_boxes
}

/// Sort text boxes top-to-bottom, grouping horizontally aligned boxes left-to-right.
pub fn sort_reading_order(boxes: &mut [Rect]) {
    boxes.sort_by_key(|b| (b.y, b.x));
    for i in 0..boxes.len().saturating_sub(1) {
        for j in (0..=i).rev() {
            let same_line = (boxes[j + 1].y as i64 - boxes[j].y as i64).abs()
                < (boxes[j].height.max(10) as i64 / 2);
            if same_line && boxes[j + 1].x < boxes[j].x {
                boxes.swap(j, j + 1);
            } else {
                break;
            }
        }
    }
}

/// Crop a detected text box and prepare SVTR recognition tensor `[1, 3, 48, W]`.
pub fn prepare_rec_crop(img: &RgbImage, rect: Rect) -> (Vec<f32>, usize, usize) {
    const REC_H: u32 = 48;
    const MAX_REC_W: u32 = 1600;
    let cropped =
        image::imageops::crop_imm(img, rect.x, rect.y, rect.width, rect.height).to_image();
    let ratio = rect.width as f32 / rect.height.max(1) as f32;
    let target_w = ((REC_H as f32 * ratio).ceil() as u32).clamp(32, MAX_REC_W);
    let resized = image::imageops::resize(&cropped, target_w, REC_H, FilterType::Triangle);

    let w = target_w as usize;
    let h = REC_H as usize;
    let plane = w * h;
    let mut tensor = vec![0.0f32; 3 * plane];
    for y in 0..h {
        for x in 0..w {
            let p = resized.get_pixel(x as u32, y as u32).0;
            let idx = y * w + x;
            // PaddleOCR rec normalization: (px / 255.0 - 0.5) / 0.5
            tensor[idx] = (f32::from(p[0]) / 255.0 - 0.5) / 0.5;
            tensor[plane + idx] = (f32::from(p[1]) / 255.0 - 0.5) / 0.5;
            tensor[2 * plane + idx] = (f32::from(p[2]) / 255.0 - 0.5) / 0.5;
        }
    }
    (tensor, h, w)
}

/// Load PaddleOCR `keys.txt` dictionary (index 0 is CTC blank, dictionary starts at index 1,
/// trailing space appended as in PaddleOCR `use_space_char=True`).
pub fn load_dictionary(content: &str) -> Vec<String> {
    let mut dict = Vec::with_capacity(7000);
    dict.push(String::new()); // index 0 = CTC blank
    for line in content.lines() {
        let ch = line.trim_end_matches('\r');
        dict.push(ch.to_owned());
    }
    dict.push(" ".to_owned());
    dict
}

/// CTC greedy decode for `[seq_len, vocab_size]` logits/probabilities.
pub fn ctc_decode(
    probs: &[f32],
    seq_len: usize,
    vocab_size: usize,
    dict: &[String],
) -> (String, f32) {
    if seq_len == 0 || vocab_size == 0 || probs.len() < seq_len * vocab_size {
        return (String::new(), 0.0);
    }
    let mut text = String::new();
    let mut prev_idx = 0usize;
    let mut conf_sum = 0.0f32;
    let mut conf_count = 0usize;

    for t in 0..seq_len {
        let row = &probs[t * vocab_size..(t + 1) * vocab_size];
        let mut best_idx = 0usize;
        let mut best_val = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_val {
                best_val = v;
                best_idx = i;
            }
        }
        if best_idx != 0 && best_idx != prev_idx {
            if let Some(ch) = dict.get(best_idx) {
                text.push_str(ch);
                // Handle both already-softmaxed probabilities [0,1] and raw logits safely.
                let prob = if (0.0..=1.0).contains(&best_val) {
                    best_val
                } else {
                    let denom: f32 = row.iter().map(|&v| (v - best_val).exp()).sum();
                    if denom > 0.0 {
                        1.0 / denom
                    } else {
                        0.0
                    }
                };
                conf_sum += prob;
                conf_count += 1;
            }
        }
        prev_idx = best_idx;
    }

    let avg = if conf_count > 0 {
        conf_sum / (conf_count as f32)
    } else {
        0.0
    };
    (text, avg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn det_box_extraction_and_reading_order() {
        let (mw, mh) = (64, 64);
        let mut map = vec![0.0f32; mw * mh];
        // Line 2 (lower y=40..46, x=10..30)
        for y in 40..46 {
            for x in 10..30 {
                map[y * mw + x] = 0.9;
            }
        }
        // Line 1 right (y=8..14, x=35..50)
        for y in 8..14 {
            for x in 35..50 {
                map[y * mw + x] = 0.85;
            }
        }
        // Line 1 left (y=9..15, x=5..20)
        for y in 9..15 {
            for x in 5..20 {
                map[y * mw + x] = 0.95;
            }
        }

        let boxes = extract_text_boxes(&map, mw, mh, 128, 128, 0.3, 0.5, 1.5);
        assert_eq!(boxes.len(), 3);
        // First two boxes are on line 1 sorted left-to-right, third is on line 2.
        assert!(boxes[0].x < boxes[1].x);
        assert!(boxes[1].y < boxes[2].y);
    }

    #[test]
    fn ctc_decode_collapses_repeats_and_skips_blanks() {
        let dict = load_dictionary("你\n好\nA");
        // vocab = ["", "你", "好", "A", " "] (size 5)
        // timesteps: [1, 1, 0, 2, 0, 3, 3] -> "你好A"
        let seq = [1usize, 1, 0, 2, 0, 3, 3];
        let mut probs = vec![0.01f32; seq.len() * 5];
        for (t, &idx) in seq.iter().enumerate() {
            probs[t * 5 + idx] = 0.96;
        }
        let (text, conf) = ctc_decode(&probs, seq.len(), 5, &dict);
        assert_eq!(text, "你好A");
        assert!((conf - 0.96).abs() < 0.01);
    }

    #[test]
    fn decode_image_rejects_empty_and_corrupt() {
        assert_eq!(
            Error::from_anyhow(&decode_image_memory(&[]).unwrap_err()).code,
            "ocr_invalid_image"
        );
        assert_eq!(
            Error::from_anyhow(&decode_image_memory(b"not an image").unwrap_err()).code,
            "ocr_invalid_image"
        );
    }
}
