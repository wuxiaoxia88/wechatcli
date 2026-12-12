#![cfg(target_os = "macos")]

use image::{DynamicImage, GrayImage, ImageFormat, Luma};
use std::{
    collections::BTreeSet,
    io::Cursor,
    path::{Path, PathBuf},
    time::Instant,
};
use wx_core::ocr::engine::{Queue, Settings};

fn picture_files(root: &Path) -> BTreeSet<PathBuf> {
    let mut picture_files = BTreeSet::new();
    for entry in root.read_dir().into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            picture_files.extend(self::picture_files(&path));
        } else if path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| {
                [
                    "png", "jpg", "jpeg", "hevc", "heic", "wxgf", "gif", "webp", "bmp", "tif",
                ]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
            })
        {
            picture_files.insert(path);
        }
    }
    picture_files
}

fn encode(img: GrayImage, format: ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageLuma8(img)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

#[tokio::test]
#[ignore = "需要可用的本机 Vision 系统服务，见 M11 报告"]
async fn vision_recognizes_synthetic_images_entirely_in_memory() {
    let mut image = GrayImage::from_pixel(960, 160, Luma([255]));
    for run in include_str!("fixtures/m11-ink-runs.txt").lines() {
        let mut values = run
            .split_whitespace()
            .map(|part| part.parse::<u32>().unwrap());
        let x = values.next().unwrap();
        let y = values.next().unwrap();
        let n = values.next().unwrap();
        for col in x..x + n {
            image.put_pixel(col, y, Luma([0]));
        }
    }
    let q = Queue::new(Settings {
        max_side_len: 800,
        ..Settings::default()
    })
    .unwrap();
    let temp = std::env::temp_dir();
    let before = picture_files(&temp);
    let png = encode(image.clone(), ImageFormat::Png);
    let jpeg = encode(image, ImageFormat::Jpeg);
    for (label, bytes) in [("PNG", png), ("JPEG", jpeg)] {
        let started = Instant::now();
        let result = q.recognize(bytes).await.unwrap();
        assert!(
            result.text.contains("快递单号"),
            "{label}: expected Chinese fragment"
        );
        assert!(
            result.text.contains("1234567890"),
            "{label}: expected numeric fragment"
        );
        assert!(
            result.text.contains("ABC"),
            "{label}: expected Latin fragment"
        );
        assert!(result
            .boxes
            .iter()
            .all(|b| b.x + b.width <= 960 && b.y + b.height <= 160));
        eprintln!(
            "{label} queue_ms={} engine_ms={}",
            started.elapsed().as_millis(),
            result.elapsed_ms
        );
    }

    for fill in [0, 255] {
        let solid = encode(
            GrayImage::from_pixel(160, 96, Luma([fill])),
            ImageFormat::Png,
        );
        let result = q.recognize(solid).await.unwrap();
        assert!(result.text.is_empty());
        assert!(result.boxes.is_empty());
    }

    assert_eq!(before, picture_files(&temp));
}

#[tokio::test]
#[ignore = "需要可用的本机 Vision / VideoToolbox 系统服务，见 M11 报告"]
async fn videotoolbox_recognizes_synthetic_wxgf() {
    let fixture = include_bytes!("fixtures/m11.wxgf");
    assert!(fixture.len() < 50_000);
    let q = Queue::new(Settings {
        max_side_len: 800,
        ..Settings::default()
    })
    .unwrap();
    let started = Instant::now();
    let result = q.recognize(fixture.to_vec()).await.unwrap_or_else(|err| {
        let error = wx_core::Error::from_anyhow(&err);
        panic!("{} {}", error.code, error.details);
    });
    assert!(result.text.contains("快递单号"));
    assert!(result.text.contains("1234567890"));
    assert!(result.text.contains("ABC"));
    eprintln!(
        "HEVC queue_ms={} engine_ms={}",
        started.elapsed().as_millis(),
        result.elapsed_ms
    );
}

#[tokio::test]
async fn malformed_and_oversized_images_return_structured_errors() {
    let q = Queue::new(Settings::default()).unwrap();
    let temp = std::env::temp_dir();
    let before = picture_files(&temp);
    // A valid but oversized PNG, truncated JPEG, invalid HEVC and empty data.
    let oversized = encode(
        GrayImage::from_pixel(16001, 1, Luma([255])),
        ImageFormat::Png,
    );
    for data in [
        vec![],
        vec![0xff, 0xd8, 0xff, 0xe0, 0, 16],
        b"wxgf\0\0\x01\x26".to_vec(),
        oversized,
    ] {
        let error = q.recognize(data).await.unwrap_err();
        assert_eq!(
            wx_core::Error::from_anyhow(&error).code,
            "ocr_invalid_image"
        );
    }
    assert_eq!(before, picture_files(&temp));
}
