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
#[derive(Clone)]
pub struct Database {
    path: PathBuf,
    key: String,
    idle: Arc<Mutex<Option<(u64, Connection)>>>,
}
pub struct Lease {
    conn: Option<Connection>,
    inode: u64,
    idle: Arc<Mutex<Option<(u64, Connection)>>>,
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
        let metadata =
            std::fs::metadata(&self.path).map_err(|e| anyhow::anyhow!("source_{:?}", e.kind()))?;
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            metadata.ino()
        };
        #[cfg(not(unix))]
        let inode = metadata.len();
        let cached = self.idle.lock().unwrap().take();
        let conn = match cached {
            Some((i, c)) if i == inode => c,
            _ => sqlcipher::open_encrypted_readonly(&self.path, &self.key)
                .map_err(|_| anyhow::anyhow!("key_or_cipher_invalid"))?,
        };
        Ok(Lease {
            conn: Some(conn),
            inode,
            idle: self.idle.clone(),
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
    pub async fn get(&self, rel: &str) -> Result<Option<Database>> {
        let mut databases = self.databases.lock().unwrap();
        let key = self
            .key_hex(rel)
            .with_context(|| format!("{rel}: missing_key"))?;
        let db = databases
            .entry(rel.to_owned())
            .or_insert_with(|| Database {
                path: self.source_path(rel),
                key,
                idle: Arc::new(Mutex::new(None)),
            })
            .clone();
        db.open()
            .map_err(|e| anyhow::anyhow!("{rel}: online_open_failed ({e})"))?;
        Ok(Some(db))
    }
    pub async fn open_query_conn(&self, rel: &str) -> Result<Option<(Lease, CacheMode)>> {
        let db = self.get(rel).await?.unwrap();
        Ok(Some((
            db.open()
                .with_context(|| format!("{rel}: online_open_failed"))?,
            CacheMode::Online,
        )))
    }
}
