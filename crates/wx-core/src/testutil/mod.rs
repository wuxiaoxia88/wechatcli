use rusqlite::Connection;
use std::path::PathBuf;
pub const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
pub struct Fixture {
    pub root: PathBuf,
    pub writer: Connection,
}
impl Fixture {
    pub fn new() -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "wechatcli-synthetic-{}-{}-{}",
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let writer = Connection::open(root.join("message_0.db")).unwrap();
        writer.execute_batch(&format!("PRAGMA key=\"x'{KEY}'\"; PRAGMA cipher_page_size=4096; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
 CREATE TABLE Msg_synthetic(local_id INTEGER PRIMARY KEY AUTOINCREMENT, server_id INTEGER, local_type INTEGER, sort_seq INTEGER, real_sender_id INTEGER, create_time INTEGER, status INTEGER, upload_status INTEGER, download_status INTEGER, server_seq INTEGER, origin_source INTEGER, source TEXT, message_content TEXT, compress_content TEXT, packed_info_data BLOB, WCDB_CT_message_content INTEGER DEFAULT NULL, WCDB_CT_source INTEGER DEFAULT NULL);" )).unwrap();
        Self { root, writer }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        drop(std::mem::replace(
            &mut self.writer,
            Connection::open_in_memory().unwrap(),
        ));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
#[tokio::test]
async fn online_reads_committed_wal_and_reopens_replaced_inode_without_files() {
    let mut f = Fixture::new();
    let data = f.root.join("data");
    std::fs::create_dir(&data).unwrap();
    let db = crate::cache::DbCache::new(
        f.root.clone(),
        std::collections::HashMap::from([("message_0.db".into(), KEY.into())]),
    )
    .await
    .unwrap();
    let handle = db.get("message_0.db").await.unwrap().unwrap();
    let files_before: std::collections::BTreeSet<_> = std::fs::read_dir(&f.root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let reader = handle.open().unwrap();
    assert_eq!(
        reader
            .query_row("PRAGMA query_only", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        reader
            .query_row("PRAGMA temp_store", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    for i in 1..=10 {
        f.writer
            .execute(
                "INSERT INTO Msg_synthetic(server_id,create_time) VALUES (?1,1)",
                [i],
            )
            .unwrap();
        assert_eq!(
            reader
                .query_row("SELECT COUNT(*) FROM Msg_synthetic", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            i
        );
    }
    assert!(reader.execute("DELETE FROM Msg_synthetic", []).is_err());
    drop(reader);
    let files_after: std::collections::BTreeSet<_> = std::fs::read_dir(&f.root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        files_before, files_after,
        "online queries must not create files"
    );
    drop(std::mem::replace(
        &mut f.writer,
        Connection::open_in_memory().unwrap(),
    ));
    let mut replacement = Fixture::new();
    replacement
        .writer
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(std::mem::replace(
        &mut replacement.writer,
        Connection::open_in_memory().unwrap(),
    ));
    std::fs::rename(
        replacement.root.join("message_0.db"),
        f.root.join("message_0.db"),
    )
    .unwrap();
    for suffix in ["-wal", "-shm"] {
        let source = f.root.join(format!("message_0.db{suffix}"));
        if source.exists() {
            std::fs::rename(&source, f.root.join(format!("old{suffix}"))).unwrap();
        }
    }
    let reopened = handle.open().unwrap();
    assert_eq!(
        reopened
            .query_row("SELECT COUNT(*) FROM Msg_synthetic", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(reopened);
    assert!(!f.root.join("cache").exists());
    assert!(crate::disk::audit(&data).unwrap().unexpected.is_empty());
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
}
#[tokio::test]
async fn online_failures_are_errors_and_do_not_create_cache() {
    let f = Fixture::new();
    let db = crate::cache::DbCache::new(
        f.root.clone(),
        std::collections::HashMap::from([("message_0.db".into(), "1".repeat(64))]),
    )
    .await
    .unwrap();
    assert!(db.open_query_conn("message_0.db").await.is_err());
    assert!(db.open_query_conn("missing.db").await.is_err());
    assert!(!f.root.join("cache").exists());
}
#[test]
fn migration_atomic_cleanup_audit_rotation_redaction() {
    let f = Fixture::new();
    let old = f.root.join("old");
    let new = f.root.join("new");
    std::fs::create_dir_all(old.join("cache")).unwrap();
    std::fs::write(old.join("config.json"), b"{}").unwrap();
    std::fs::write(old.join("all_keys.json"), b"{}").unwrap();
    crate::disk::migrate(&old, &new).unwrap();
    assert!(!old.join("cache").exists());
    assert!(!old.join("config.json").exists());
    assert!(!old.join("all_keys.json").exists());
    assert_eq!(
        crate::disk::audit(&new).unwrap().unexpected,
        vec!["all_keys.json"]
    );
    std::fs::remove_file(new.join("all_keys.json")).unwrap();
    assert!(crate::disk::audit(&new).unwrap().unexpected.is_empty());
    let log = new.join("logs/daemon.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    for _ in 0..7 {
        std::fs::write(&log, vec![b'x'; crate::disk::LOG_LIMIT as usize]).unwrap();
        crate::disk::rotate(&log, 1).unwrap();
    }
    assert!(!new.join("logs/daemon.log.4").exists());
    assert_eq!(
        crate::disk::redact("synthetic body wxid_test 0123456789abcdef"),
        "[redacted]"
    );
    let blocked = new.join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    assert!(crate::disk::atomic_write(&blocked, b"{}").is_err());
    assert!(!blocked
        .with_extension(format!("tmp-{}", std::process::id()))
        .exists());
    std::fs::write(new.join("unexpected"), b"x").unwrap();
    assert!(!crate::disk::audit(&new).unwrap().unexpected.is_empty());
}

#[test]
fn quota_reclaims_archives_then_refuses_overflow_and_excludes_models() {
    let f = Fixture::new();
    let root = f.root.join("quota");
    std::fs::create_dir_all(root.join("logs")).unwrap();
    let state = std::fs::File::create(root.join("state.db")).unwrap();
    state.set_len(crate::disk::DATA_LIMIT - 10).unwrap();
    std::fs::write(root.join("logs/daemon.log.3"), vec![0; 20]).unwrap();
    crate::disk::ensure_capacity(&root, 5).unwrap();
    assert!(!root.join("logs/daemon.log.3").exists());
    assert!(crate::disk::ensure_capacity(&root, 11).is_err());
    std::fs::create_dir(root.join("models")).unwrap();
    std::fs::File::create(root.join("models/model"))
        .unwrap()
        .set_len(crate::disk::DATA_LIMIT)
        .unwrap();
    crate::disk::ensure_capacity(&root, 5).unwrap();
}
