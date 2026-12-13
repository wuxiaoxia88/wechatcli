//! In-memory online SQLCipher connection registry. No database files are produced.
use crate::crypto::sqlcipher;
use anyhow::{Context, Result};
use rusqlite::Connection;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMode {
    Online,
}
impl CacheMode {
    pub fn as_str(self) -> &'static str {
        "online"
    }
}

/// Cross-platform file fingerprint used for connection & metadata cache invalidation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileFingerprint {
    pub id: u64,
    pub len: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
}

pub fn file_fingerprint(path: &Path) -> Result<FileFingerprint> {
    let metadata = std::fs::metadata(path).map_err(|e| {
        crate::Error::new(
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "db_open_failed"
            },
            "源数据库不可读",
        )
    })?;
    Ok(fingerprint_from_metadata(&metadata))
}

pub fn optional_file_fingerprint(path: &Path) -> FileFingerprint {
    match std::fs::metadata(path) {
        Ok(m) => fingerprint_from_metadata(&m),
        Err(_) => FileFingerprint::default(),
    }
}

fn fingerprint_from_metadata(metadata: &std::fs::Metadata) -> FileFingerprint {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileFingerprint {
            id: metadata.ino(),
            len: metadata.len(),
            mtime_secs: metadata.mtime(),
            mtime_nanos: metadata.mtime_nsec() as u32,
        }
    }
    #[cfg(not(unix))]
    {
        let (mtime_secs, mtime_nanos) = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| (d.as_secs() as i64, d.subsec_nanos()))
            .unwrap_or((0, 0));
        let ctime_secs = metadata
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        FileFingerprint {
            id: ctime_secs,
            len: metadata.len(),
            mtime_secs,
            mtime_nanos,
        }
    }
}

type CacheKey = (FileFingerprint, FileFingerprint);
type Id2uCacheSlot = Option<(CacheKey, Arc<HashMap<i64, String>>)>;
/// Cached `(table_name, max_create_time)` list for all `Msg_<32hex>` tables in a shard,
/// sorted descending by `max_create_time`. Empty tables have `i64::MIN`; unreadable tables
/// have `i64::MAX` so callers still visit them and report `table_read_failed`.
type MsgTablesCacheSlot = Option<(CacheKey, Arc<Vec<(String, i64)>>)>;

#[derive(Clone)]
pub struct Database {
    #[cfg(test)]
    opens: Arc<std::sync::atomic::AtomicUsize>,
    path: PathBuf,
    key: String,
    idle: Arc<Mutex<Option<(u64, Connection)>>>,
    id2u_cache: Arc<Mutex<Id2uCacheSlot>>,
    msg_tables_cache: Arc<Mutex<MsgTablesCacheSlot>>,
}

pub struct Lease {
    conn: Option<Connection>,
    path: PathBuf,
    inode: u64,
    db_fp: FileFingerprint,
    idle: Arc<Mutex<Option<(u64, Connection)>>>,
    id2u_cache: Arc<Mutex<Id2uCacheSlot>>,
    msg_tables_cache: Arc<Mutex<MsgTablesCacheSlot>>,
}

impl Lease {
    fn cache_key(&self) -> CacheKey {
        let wal_path = PathBuf::from(format!("{}-wal", self.path.display()));
        (self.db_fp, optional_file_fingerprint(&wal_path))
    }

    /// Returns the shard-level `Name2Id` map, cached in memory while neither
    /// the database file nor its `-wal` changes.
    pub fn cached_id2u(&self, rel: &str) -> Arc<HashMap<i64, String>> {
        let key = self.cache_key();
        if let Ok(guard) = self.id2u_cache.lock() {
            if let Some((cached_key, map)) = guard.as_ref() {
                if *cached_key == key {
                    return Arc::clone(map);
                }
            }
        }
        let (map, warnings) =
            crate::query::observe::row(rel, || crate::query::load_id2u(self, rel));
        let map = Arc::new(map);
        if warnings.is_empty() {
            if let Ok(mut guard) = self.id2u_cache.lock() {
                *guard = Some((key, Arc::clone(&map)));
            }
        } else {
            crate::query::observe::publish(warnings);
        }
        map
    }

    /// Returns all `Msg_<32hex>` tables in this shard paired with `MAX(create_time)`,
    /// sorted descending by `max_create_time`, cached while neither the DB nor `-wal` changes.
    pub fn cached_msg_tables(&self) -> Result<Arc<Vec<(String, i64)>>> {
        let key = self.cache_key();
        if let Ok(guard) = self.msg_tables_cache.lock() {
            if let Some((cached_key, tables)) = guard.as_ref() {
                if *cached_key == key {
                    return Ok(Arc::clone(tables));
                }
            }
        }
        let mut stmt = self
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'Msg_%'")?;
        let mut tables = Vec::new();
        for name in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let table = name?;
            if !crate::query::msg_table_re().is_match(&table) {
                continue;
            }
            let max_ts = match self.query_row(
                &format!("SELECT MAX(create_time) FROM [{table}]"),
                [],
                |r| r.get::<_, Option<i64>>(0),
            ) {
                Ok(Some(ts)) => ts,
                Ok(None) => i64::MIN,
                Err(_) => i64::MAX,
            };
            tables.push((table, max_ts));
        }
        tables.sort_by_key(|(_, ts)| std::cmp::Reverse(*ts));
        let arc = Arc::new(tables);
        if let Ok(mut guard) = self.msg_tables_cache.lock() {
            *guard = Some((key, Arc::clone(&arc)));
        }
        Ok(arc)
    }
}

impl std::ops::Deref for Lease {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn.as_ref().unwrap()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut idle) = self.idle.lock() {
            *idle = self.conn.take().map(|c| (self.inode, c));
        }
    }
}

impl Database {
    pub fn open(&self) -> Result<Lease> {
        #[cfg(test)]
        self.opens
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let db_fp = file_fingerprint(&self.path)?;
        #[cfg(unix)]
        let inode = db_fp.id;
        #[cfg(not(unix))]
        let inode = db_fp.len ^ ((db_fp.mtime_secs as u64) << 32) ^ u64::from(db_fp.mtime_nanos);

        let cached = self.idle.lock().unwrap().take();
        let conn = match cached {
            Some((i, c)) if i == inode => c,
            _ => sqlcipher::open_encrypted_readonly(&self.path, &self.key)
                .map_err(|_| crate::Error::new("db_open_failed", "数据库密钥或格式无效"))?,
        };
        Ok(Lease {
            conn: Some(conn),
            path: self.path.clone(),
            inode,
            db_fp,
            idle: self.idle.clone(),
            id2u_cache: self.id2u_cache.clone(),
            msg_tables_cache: self.msg_tables_cache.clone(),
        })
    }
}

pub struct DbCache {
    db_dir: PathBuf,
    all_keys: RwLock<HashMap<String, String>>,
    databases: Mutex<HashMap<String, Database>>,
}

impl DbCache {
    pub async fn new(db_dir: PathBuf, all_keys: HashMap<String, String>) -> Result<Self> {
        Ok(Self {
            db_dir,
            all_keys: RwLock::new(all_keys),
            databases: Mutex::new(HashMap::new()),
        })
    }
    pub fn db_dir(&self) -> &Path {
        &self.db_dir
    }
    pub fn source_path(&self, rel: &str) -> PathBuf {
        self.db_dir.join(rel.replace('\\', "/"))
    }
    pub fn key_hex(&self, rel: &str) -> Option<String> {
        self.all_keys.read().unwrap().get(rel).cloned()
    }
    pub async fn replace_keys(&self, keys: HashMap<String, String>) {
        let mut databases = self.databases.lock().unwrap();
        *self.all_keys.write().unwrap() = keys;
        databases.clear();
    }
    fn database_entry(&self, rel: &str) -> Result<Database> {
        let key = self.key_hex(rel).ok_or_else(|| {
            let mut e = crate::Error::new("missing_key", "分片缺少密钥");
            e.details = serde_json::json!({"source":rel});
            e.hint = Some("请重新提取密钥".into());
            e
        })?;
        let mut databases = self.databases.lock().unwrap();
        Ok(databases
            .entry(rel.to_owned())
            .or_insert_with(|| Database {
                #[cfg(test)]
                opens: Default::default(),
                path: self.source_path(rel),
                key,
                idle: Arc::new(Mutex::new(None)),
                id2u_cache: Arc::new(Mutex::new(None)),
                msg_tables_cache: Arc::new(Mutex::new(None)),
            })
            .clone())
    }
    #[cfg(test)]
    pub(crate) fn open_count(&self, rel: &str) -> usize {
        self.database_entry(rel)
            .unwrap()
            .opens
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    pub async fn get(&self, rel: &str) -> Result<Option<Database>> {
        let db = self.database_entry(rel)?;
        // Validate readability outside the registry lock to avoid serializing I/O.
        let _lease = db
            .open()
            .with_context(|| format!("{rel}: online_open_failed"))?;
        Ok(Some(db))
    }
    pub async fn open_query_conn(&self, rel: &str) -> Result<Option<(Lease, CacheMode)>> {
        let db = self.database_entry(rel)?;
        let lease = db
            .open()
            .with_context(|| format!("{rel}: online_open_failed"))?;
        Ok(Some((lease, CacheMode::Online)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unreadable_name2id_is_reported_on_repeated_leases() {
        let fixture = crate::testutil::Fixture::new();
        let rel = "message_0.db";
        let db = DbCache::new(
            fixture.root.clone(),
            HashMap::from([(rel.into(), crate::testutil::KEY.into())]),
        )
        .await
        .unwrap();
        for _ in 0..2 {
            let (map, warnings) = crate::query::observe::capture(async {
                let (lease, _) = db.open_query_conn(rel).await.unwrap().unwrap();
                lease.cached_id2u(rel)
            })
            .await;
            assert!(map.is_empty());
            assert_eq!(warnings.len(), 1);
            assert_eq!(warnings[0].code, "partial_read_failed");
            assert_eq!(warnings[0].source.as_deref(), Some(rel));
        }
    }

    #[tokio::test]
    async fn single_lease_reuses_connection_and_caches_name2id() {
        let fixture = crate::testutil::Fixture::new();
        let msg_dir = fixture.root.join("message");
        std::fs::create_dir_all(&msg_dir).unwrap();
        let db_path = msg_dir.join("message_0.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA key=\"x'{}'\";
             PRAGMA journal_mode=WAL;
             CREATE TABLE Name2Id(rowid INTEGER PRIMARY KEY, user_name TEXT);
             INSERT INTO Name2Id VALUES (1, 'wxid_alice');",
            crate::testutil::KEY
        ))
        .unwrap();

        let db = DbCache::new(
            fixture.root.clone(),
            HashMap::from([("message/message_0.db".into(), crate::testutil::KEY.into())]),
        )
        .await
        .unwrap();

        let (lease, mode) = db
            .open_query_conn("message/message_0.db")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(mode, CacheMode::Online);
        let first = lease.cached_id2u("message/message_0.db");
        assert_eq!(first.get(&1).map(String::as_str), Some("wxid_alice"));
        let second = lease.cached_id2u("message/message_0.db");
        assert!(Arc::ptr_eq(&first, &second));
        drop(lease);

        // Mutating WAL invalidates the cached Name2Id entry.
        conn.execute("INSERT INTO Name2Id VALUES (2, 'wxid_bob')", [])
            .unwrap();
        let (lease2, _) = db
            .open_query_conn("message/message_0.db")
            .await
            .unwrap()
            .unwrap();
        let third = lease2.cached_id2u("message/message_0.db");
        assert!(!Arc::ptr_eq(&first, &third));
        assert_eq!(third.get(&2).map(String::as_str), Some("wxid_bob"));
    }
}
