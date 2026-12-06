//! Synthetic SQLCipher/audio acceptance, isolated from parallel unit-test fixtures.
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use wx_core::{
    cache::DbCache,
    voice::{
        asr::{Asr, Queue, Settings, Transcript},
        models,
        service::Service,
    },
};
const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
struct Backend(Arc<AtomicUsize>);
impl Asr for Backend {
    fn transcribe(&self, pcm: &[f32], rate: u32) -> anyhow::Result<Transcript> {
        assert_eq!(rate, 16000);
        assert!(!pcm.is_empty());
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Transcript {
            text: "synthetic result".into(),
            lang: Some("en".into()),
            model_id: models::MODEL_ID.into(),
            elapsed_ms: 1,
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
#[tokio::test]
async fn d6_transcription_and_cache_have_no_audio_files() {
    let temp = std::env::temp_dir();
    let root = temp.join(format!("wechatcli-m4-d6-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let _cleanup = Cleanup(root.clone());
    let data = root.join("data");
    let source = root.join("source");
    std::fs::create_dir(&data).unwrap();
    std::fs::create_dir_all(source.join("message")).unwrap();
    let samples: Vec<i16> = (0..24000)
        .map(|i| ((i as f32 * 0.1).sin() * 5000.) as i16)
        .collect();
    let silk = silk_codec::EncoderBuilder::default()
        .build()
        .unwrap()
        .encode(&samples, true)
        .unwrap();
    let writer = rusqlite::Connection::open(source.join("message/media_24.db")).unwrap();
    writer
        .execute_batch(&format!(
            "PRAGMA key=\"x'{KEY}'\";CREATE TABLE VoiceInfo(svr_id INTEGER,voice_data BLOB);"
        ))
        .unwrap();
    writer
        .execute("INSERT INTO VoiceInfo VALUES (42,?1)", [silk])
        .unwrap();
    let db = DbCache::new(
        source,
        HashMap::from([("message/media_24.db".into(), KEY.into())]),
    )
    .await
    .unwrap();
    // Open sources and initialize SQLite WAL/SHM before observing the audio pipeline.
    wx_core::voice::read_voice(&db, 42).await.unwrap();
    let state = wx_core::state::State::open(&data.join("state.db"), "synthetic").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let service = Arc::new(Service::new(
        Queue::with_factory(
            Settings::default(),
            Arc::new(move || Ok(Box::new(Backend(count.clone())))),
        )
        .unwrap(),
        data.join("state.db"),
        "synthetic".into(),
    ));
    let data_before = snapshot(&data, true);
    let temp_before = snapshot(&temp, false);
    let tree_before = snapshot(&root, true);
    let first = service.transcribe(&db, 42).await.unwrap();
    assert!(!first.cached);
    assert!((980..=1020).contains(&first.duration_ms));
    let second = service.transcribe(&db, 42).await.unwrap();
    assert!(second.cached);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(data_before, snapshot(&data, true));
    assert_eq!(temp_before, snapshot(&temp, false));
    assert_eq!(tree_before, snapshot(&root, true));
    // Inspect only synthetic metadata, never actual user data.
    drop(state);
    let state = rusqlite::Connection::open(data.join("state.db")).unwrap();
    assert_eq!(
        state
            .query_row("SELECT COUNT(*) FROM transcript", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let fields: Vec<(String, String)> = state
        .prepare("PRAGMA table_info(transcript)")
        .unwrap()
        .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(!fields.iter().any(|(_, ty)| ty == "BLOB"));
    // Missing media is explicit and leaves no cache row.
    assert_eq!(
        wx_core::Error::from_anyhow(&service.transcribe(&db, 43).await.unwrap_err()).code,
        "voice_not_found"
    );
    let message = |server_id| {
        serde_json::json!({
            "key":format!("message_0:Msg_{}:1", "a".repeat(32)), "server_id":server_id,
            "sort_seq":1,"create_time":1,"time":"synthetic","chat":{"username":"synthetic","display_name":"synthetic","kind":"private"},
            "sender":{"username":"synthetic","display_name":"synthetic"},"is_self":false,"kind":"voice","type_code":34,"sub_type":null,
            "text":"[voice]","content":{"kind":"voice","duration_ms":null,"raw":""},
            "voice":{"server_id":server_id,"duration_ms":null,"available":true},"attachment_id":null
        })
    };
    let mut history = serde_json::json!({"data":[message(42),message(43)],"meta":wx_core::model::Meta::default()});
    service.enrich_response(&db, &mut history).await.unwrap();
    assert_eq!(history["data"][0]["text"], "synthetic result");
    assert_eq!(
        history["data"][0]["content"]["transcript"],
        "synthetic result"
    );
    assert_eq!(history["data"][0]["content"]["cached"], true);
    assert_eq!(history["data"][1]["text"], "[voice]");
    assert_eq!(history["meta"]["complete"], false);
    assert_eq!(history["meta"]["warnings"][0]["code"], "voice_not_found");
    let mut sync = serde_json::json!({"data":[{"seq":1,"event":"message","message":message(42)},{"seq":2,"event":"revoked","message":null}],"meta":wx_core::model::Meta::default()});
    service.enrich_response(&db, &mut sync).await.unwrap();
    assert_eq!(sync["data"][0]["message"]["text"], "synthetic result");
    assert_eq!(sync["meta"]["complete"], true);

    // Concurrent singleflight: multiple requests for the same uncached voice ID only run ASR once.
    let silk2 = silk_codec::EncoderBuilder::default()
        .build()
        .unwrap()
        .encode(&samples, true)
        .unwrap();
    writer
        .execute("INSERT INTO VoiceInfo VALUES (44,?1)", [silk2])
        .unwrap();
    let db = Arc::new(db);
    let mut handles = Vec::new();
    for _ in 0..4 {
        let svc = Arc::clone(&service);
        let db_ref = Arc::clone(&db);
        handles.push(tokio::spawn(async move {
            svc.transcribe(&db_ref, 44).await.unwrap()
        }));
    }
    for h in handles {
        let r = h.await.unwrap();
        assert_eq!(r.transcript.text, "synthetic result");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
