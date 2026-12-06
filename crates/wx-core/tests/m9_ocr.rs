//! Synthetic SQLCipher + encrypted .dat image OCR acceptance test (D6: zero plaintext image files).
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use wx_core::{
    attachment::{AttachmentId, AttachmentKind},
    cache::DbCache,
    ocr::{
        engine::{OcrBackend, OcrOutput, Queue, Settings},
        models,
        pipeline::TextBox,
        service::Service,
    },
};

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct FakePaddleOcr(Arc<AtomicUsize>);
impl OcrBackend for FakePaddleOcr {
    fn recognize(&mut self, image_bytes: &[u8]) -> anyhow::Result<OcrOutput> {
        // Verify we received real decoded PNG bytes purely in memory.
        assert!(image_bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]));
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(OcrOutput {
            text: "synthetic invoice 123".into(),
            boxes: vec![TextBox {
                x: 2,
                y: 2,
                width: 20,
                height: 10,
                text: "synthetic invoice 123".into(),
                confidence: 0.98,
            }],
            avg_confidence: 0.98,
            model_id: models::MODEL_ID.into(),
            elapsed_ms: 2,
        })
    }
}

fn snapshot(path: &Path, recursive: bool) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    for e in std::fs::read_dir(path).unwrap() {
        let e = e.unwrap();
        paths.insert(e.path());
        if recursive && e.file_type().unwrap().is_dir() {
            paths.extend(snapshot(&e.path(), true));
        }
    }
    paths
}

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Build a tiny valid 8x8 PNG in memory and XOR-encrypt it as a legacy WeChat `.dat` file.
fn synthetic_xor_dat(xor_key: u8) -> Vec<u8> {
    let img = image::RgbImage::from_fn(8, 8, |x, y| {
        image::Rgb([(x * 20) as u8, (y * 20) as u8, 128])
    });
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    png.into_inner().into_iter().map(|b| b ^ xor_key).collect()
}

#[tokio::test]
async fn d6_ocr_decrypts_in_memory_caches_text_and_coalesces_concurrent_requests() {
    let temp = std::env::temp_dir();
    let root = temp.join(format!("wechatcli-m9-d6-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir(&root).unwrap();
    let _cleanup = Cleanup(root.clone());

    let data = root.join("data");
    let account_root = root.join("wxid_synthetic");
    let db_dir = account_root.join("db_storage");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(db_dir.join("message")).unwrap();

    // Create encrypted message_resource.db pointing chat/local_id=10 -> md5_hex
    let chat = "wxid_peer";
    let md5_hex = "0123456789abcdef0123456789abcdef";
    let mut packed = vec![0x12, 0x22, 0x0A, 0x20];
    packed.extend_from_slice(md5_hex.as_bytes());
    let ts: i64 = 1_735_689_600; // 2025-01-01 00:00:00 UTC

    let res_conn = rusqlite::Connection::open(db_dir.join("message/message_resource.db")).unwrap();
    res_conn
        .execute_batch(&format!(
            "PRAGMA key=\"x'{KEY}'\";
             CREATE TABLE ChatName2Id(rowid INTEGER PRIMARY KEY, user_name TEXT);
             INSERT INTO ChatName2Id VALUES (1, '{chat}');
             CREATE TABLE MessageResourceInfo(
               chat_id INTEGER,
               message_local_id INTEGER,
               message_local_type INTEGER,
               message_create_time INTEGER,
               packed_info BLOB
             );"
        ))
        .unwrap();
    res_conn
        .execute(
            "INSERT INTO MessageResourceInfo VALUES (1, 10, 3, ?1, ?2)",
            rusqlite::params![ts, packed],
        )
        .unwrap();

    // Place XOR-encrypted .dat under msg/attach/<md5(chat)>/<YYYY-MM>/Img/<md5>.dat
    let chat_md5 = format!("{:x}", md5::compute(chat.as_bytes()));
    let img_dir = account_root
        .join("msg/attach")
        .join(chat_md5)
        .join("2025-01")
        .join("Img");
    std::fs::create_dir_all(&img_dir).unwrap();
    std::fs::write(
        img_dir.join(format!("{md5_hex}.dat")),
        synthetic_xor_dat(0x55),
    )
    .unwrap();

    let db = Arc::new(
        DbCache::new(
            db_dir,
            HashMap::from([("message/message_resource.db".into(), KEY.into())]),
        )
        .await
        .unwrap(),
    );

    // Warm SQLite WAL/SHM before observing D6 filesystem invariants.
    let _state = wx_core::state::State::open(&data.join("state.db"), "synthetic").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let service = Arc::new(Service::new(
        Queue::with_factory(
            Settings::default(),
            Arc::new(move || Ok(Box::new(FakePaddleOcr(count.clone())))),
        )
        .unwrap(),
        data.join("state.db"),
        "synthetic".into(),
    ));

    let att_id = AttachmentId {
        v: 1,
        chat: chat.into(),
        local_id: 10,
        create_time: ts,
        kind: AttachmentKind::Image,
        db: None,
    };

    let data_before = snapshot(&data, true);
    let temp_before = snapshot(&temp, false);
    let tree_before = snapshot(&root, true);

    // 4 concurrent requests for the same uncached image coalesce into 1 OCR inference.
    let mut handles = Vec::new();
    for _ in 0..4 {
        let svc = Arc::clone(&service);
        let db_ref = Arc::clone(&db);
        let id = att_id.clone();
        handles.push(tokio::spawn(async move {
            svc.recognize_attachment(&db_ref, &id).await.unwrap()
        }));
    }
    for h in handles {
        let res = h.await.unwrap();
        assert_eq!(res.output.text, "synthetic invoice 123");
        assert_eq!(res.image_md5, md5_hex);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Repeat request hits state.db cache directly.
    let cached = service.recognize_attachment(&db, &att_id).await.unwrap();
    assert!(cached.cached);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // D6: zero plaintext images or temp artifacts created anywhere.
    assert_eq!(data_before, snapshot(&data, true));
    assert_eq!(temp_before, snapshot(&temp, false));
    assert_eq!(tree_before, snapshot(&root, true));

    // Verify state.db v4 schema has no BLOB column in ocr_result.
    let raw_state = rusqlite::Connection::open(data.join("state.db")).unwrap();
    let fields: Vec<(String, String)> = raw_state
        .prepare("PRAGMA table_info(ocr_result)")
        .unwrap()
        .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(!fields.iter().any(|(_, ty)| ty == "BLOB"));

    // Verify history / sync enrich_response integration.
    let mut history = serde_json::json!({
        "data": [{
            "key": format!("message_0:Msg_{}:10", "a".repeat(32)),
            "server_id": 100,
            "sort_seq": 1,
            "create_time": ts,
            "time": "2025-01-01 00:00",
            "chat": {"username": chat, "display_name": "Peer", "kind": "private"},
            "sender": {"username": chat, "display_name": "Peer"},
            "is_self": false,
            "kind": "image",
            "type_code": 3,
            "sub_type": null,
            "text": "[图片]",
            "content": {"kind": "image", "md5": md5_hex, "raw": "<msg/>"},
            "voice": null,
            "attachment_id": att_id.encode().unwrap()
        }],
        "meta": wx_core::model::Meta::default()
    });
    service.enrich_response(&db, &mut history).await.unwrap();
    assert_eq!(history["data"][0]["text"], "synthetic invoice 123");
    assert_eq!(
        history["data"][0]["content"]["ocr_text"],
        "synthetic invoice 123"
    );
    assert_eq!(history["data"][0]["content"]["ocr_cached"], true);
    assert_eq!(history["meta"]["complete"], true);
}

#[test]
#[ignore = "真实 PaddleOCR 模型与 ONNX Runtime 端到端推理验证；安装模型后运行 cargo test -p wx-core --test m9_ocr real_paddleocr_model -- --ignored --nocapture"]
fn real_paddleocr_model() {
    use wx_core::ocr::engine::{OcrBackend, PaddleOcr};
    let models_root = wx_core::config::cli_dir().join("models");
    let dir = models::model_dir(&models_root);
    let mut engine = PaddleOcr::load(&dir, 960).expect("load real PaddleOCR model & ORT dylib");

    // Draw clean high-contrast synthetic block digits "2026" on a white canvas (zero private data).
    let mut img = image::RgbImage::from_pixel(320, 96, image::Rgb([255, 255, 255]));
    let glyphs: [&[&str]; 4] = [
        // 2
        &["11111", "00001", "11111", "10000", "11111"],
        // 0
        &["11111", "10001", "10001", "10001", "11111"],
        // 2
        &["11111", "00001", "11111", "10000", "11111"],
        // 6
        &["11111", "10000", "11111", "10001", "11111"],
    ];
    let scale = 6u32;
    for (gi, glyph) in glyphs.iter().enumerate() {
        let ox = 48 + (gi as u32) * 56;
        let oy = 24;
        for (ry, row) in glyph.iter().enumerate() {
            for (rx, ch) in row.bytes().enumerate() {
                if ch == b'1' {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            img.put_pixel(
                                ox + rx as u32 * scale + dx,
                                oy + ry as u32 * scale + dy,
                                image::Rgb([10, 10, 10]),
                            );
                        }
                    }
                }
            }
        }
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();

    let out = engine
        .recognize(&png.into_inner())
        .expect("real PaddleOCR inference");
    eprintln!(
        "real PaddleOCR output: text={:?} boxes={} avg_conf={:.3} elapsed_ms={}",
        out.text,
        out.boxes.len(),
        out.avg_confidence,
        out.elapsed_ms
    );
    assert!(!out.text.trim().is_empty(), "expected non-empty OCR text");
    assert!(
        out.text.contains("2026"),
        "unexpected OCR text: {:?}",
        out.text
    );
}
