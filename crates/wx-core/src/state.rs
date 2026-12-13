//! Private, versioned metadata database. Message bodies never enter this module.
use crate::disk::Budget;
use anyhow::{bail, Result};
use rusqlite::{params, Connection};
use std::path::Path;

// Keep the reservation next to the SQLite write, including consumer updates
// and the entire ingest transaction. Read-only calls do not acquire it.
pub(crate) struct StateConnection {
    db: Connection,
    root: std::path::PathBuf,
}
impl std::ops::Deref for StateConnection {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.db
    }
}

pub(crate) struct StateTransaction<'a> {
    tx: rusqlite::Transaction<'a>,
    budget: Budget<'a>,
}
impl<'a> std::ops::Deref for StateTransaction<'a> {
    type Target = rusqlite::Transaction<'a>;
    fn deref(&self) -> &Self::Target {
        &self.tx
    }
}
impl StateConnection {
    pub(crate) fn transaction(&self) -> Result<StateTransaction<'_>> {
        let budget = Budget::lock(&self.root)?;
        budget.check(65536)?;
        let tx = self.db.unchecked_transaction()?;
        Ok(StateTransaction { tx, budget })
    }
    pub(crate) fn execute(&self, sql: &str, params: impl rusqlite::Params) -> Result<usize> {
        let tx = self.transaction()?;
        let n = tx.execute(sql, params)?;
        tx.commit()?;
        Ok(n)
    }
}
impl StateTransaction<'_> {
    pub(crate) fn commit(self) -> Result<()> {
        // cache_spill is off, so all dirty pages are still resident. Allow
        // space for WAL frames, checkpoint growth and SHM/header overhead.
        let mut cache = 0;
        let mut high = 0;
        // SAFETY: the transaction owns a live connection for this synchronous
        // status call. Both output pointers refer to local integers.
        let rc = unsafe {
            rusqlite::ffi::sqlite3_db_status(
                self.tx.handle(),
                rusqlite::ffi::SQLITE_DBSTATUS_CACHE_USED,
                &mut cache,
                &mut high,
                0,
            )
        };
        if rc != rusqlite::ffi::SQLITE_OK || cache < 0 {
            bail!("state cache size unavailable");
        }
        self.budget.check(2 * cache as u64 + 65536)?;
        self.tx.commit()?;
        Ok(())
    }
}

pub struct State {
    pub(crate) conn: StateConnection,
    pub account: String,
    pub epoch: String,
}
impl State {
    pub fn open(path: &Path, account: &str) -> Result<Self> {
        let root = path.parent().unwrap_or(Path::new("."));
        let budget = Budget::lock(root)?;
        budget.check(256 * 1024)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(path)?;
            std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        }
        #[cfg(not(unix))]
        {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA temp_store=MEMORY; PRAGMA wal_autocheckpoint=1000;",
        )?;
        migrate(&conn)?;
        use rusqlite::OptionalExtension;
        let previous: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key='account_id'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if previous.as_deref() != Some(account) {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "INSERT OR REPLACE INTO meta VALUES ('account_id',?1)",
                [account],
            )?;
            tx.execute("INSERT INTO accounts(account_id,epoch) VALUES (?1,lower(hex(randomblob(16)))) ON CONFLICT(account_id) DO UPDATE SET epoch=excluded.epoch", [account])?;
            tx.commit()?;
        }
        let epoch = conn.query_row(
            "SELECT epoch FROM accounts WHERE account_id=?1",
            [account],
            |r| r.get(0),
        )?;
        conn.execute("INSERT INTO meta VALUES ('epoch',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE value<>excluded.value", [&epoch])?;
        conn.execute_batch("PRAGMA cache_spill=OFF")?;
        drop(budget);
        let mut state = Self {
            conn: StateConnection {
                db: conn,
                root: root.to_owned(),
            },
            account: account.into(),
            epoch,
        };
        state.import_legacy(path.parent().unwrap())?;
        Ok(state)
    }
    fn import_legacy(&mut self, root: &Path) -> Result<()> {
        for (file, consumer) in [
            ("last_check.json", "__new_messages__"),
            ("watch_state.json", "__watch__"),
        ] {
            let p = root.join(file);
            if !p.exists() {
                continue;
            }
            let value: serde_json::Value = serde_json::from_slice(&std::fs::read(&p)?)?;
            let tx = self.conn.transaction()?;
            if let Some(sessions) = value.get("sessions").and_then(|v| v.as_object()) {
                for (username, time) in sessions {
                    if let Some(ts) = time.as_i64() {
                        let table = format!("Msg_{:x}", md5::compute(username.as_bytes()));
                        tx.execute(
                            "INSERT OR IGNORE INTO legacy_snapshot VALUES (?1,?2,?3,?4)",
                            params![self.account, consumer, table, ts],
                        )?;
                    }
                }
                // Replay the boundary second conservatively: old second-based cursors cannot identify a precise key.
                tx.execute(
                    "INSERT OR IGNORE INTO consumer VALUES (?1,?2,0,?3,?3)",
                    params![self.account, consumer, chrono::Utc::now().timestamp()],
                )?;
            }
            tx.commit()?;
            std::fs::remove_file(p)?;
        }
        let p = root.join("shard-meta.json");
        if p.exists() {
            let meta: crate::shard_meta::ShardMetaFile =
                serde_json::from_slice(&std::fs::read(&p)?)?;
            self.conn.execute(
                "INSERT OR IGNORE INTO query_meta VALUES (?1,?2)",
                params![self.account, serde_json::to_string(&meta)?],
            )?;
            std::fs::remove_file(p)?;
        }
        Ok(())
    }
    pub fn reset_all(&mut self) -> Result<()> {
        let tx = self.conn.transaction()?;
        let epoch = Self::reset_in_tx(&tx, &self.account)?;
        tx.commit()?;
        self.epoch = epoch;
        Ok(())
    }
    /// The caller publishes the new epoch only after its entire transaction commits.
    pub(crate) fn reset_in_tx(tx: &rusqlite::Transaction<'_>, account: &str) -> Result<String> {
        for table in [
            "journal",
            "table_hw",
            "tail",
            "consumer",
            "legacy_snapshot",
            "notices",
        ] {
            tx.execute(
                &if matches!(table, "journal" | "table_hw" | "tail") { format!("DELETE FROM {table} WHERE src_table_id IN (SELECT s.id FROM src_table s JOIN account a ON a.id=s.account_id WHERE a.hash=?1)") } else { format!("DELETE FROM {table} WHERE account_id=?1") },
                [account],
            )?;
        }
        tx.execute("UPDATE accounts SET epoch=lower(hex(randomblob(16))), baseline=0,head=0,floor=0 WHERE account_id=?1", [account])?;
        tx.execute("UPDATE meta SET value=(SELECT epoch FROM accounts WHERE account_id=?1) WHERE key='epoch'",[account])?;
        Ok(tx.query_row(
            "SELECT epoch FROM accounts WHERE account_id=?1",
            [account],
            |r| r.get(0),
        )?)
    }
    pub fn checkpoint(&self) -> Result<()> {
        let _budget = Budget::lock(&self.conn.root)?;
        checkpoint(&self.conn)
    }
    pub fn head(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT head FROM accounts WHERE account_id=?1",
            [&self.account],
            |r| r.get(0),
        )?)
    }
    pub fn high_water(&self, shard: &str, table: &str) -> Result<Option<i64>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT high_water FROM table_hw_read WHERE account_id=?1 AND shard=?2 AND tbl=?3",
                params![self.account, shard, table],
                |r| r.get(0),
            )
            .optional()?)
    }
}
const V1_SCHEMA: &str = "BEGIN IMMEDIATE;
CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
INSERT INTO meta VALUES('schema_version','1');
CREATE TABLE accounts(account_id TEXT PRIMARY KEY,epoch TEXT NOT NULL,baseline INTEGER NOT NULL DEFAULT 0,head INTEGER NOT NULL DEFAULT 0, floor INTEGER NOT NULL DEFAULT 0,last_ingest INTEGER);
CREATE TABLE table_hw(account_id TEXT NOT NULL,shard TEXT NOT NULL,tbl TEXT NOT NULL,high_water INTEGER NOT NULL,updated_at INTEGER,PRIMARY KEY(account_id,shard,tbl));
CREATE TABLE journal(seq INTEGER PRIMARY KEY AUTOINCREMENT,account_id TEXT NOT NULL,event TEXT NOT NULL CHECK(event IN ('message','revoked')),shard TEXT NOT NULL,tbl TEXT NOT NULL,local_id INTEGER NOT NULL,server_id INTEGER,create_time INTEGER,sort_seq INTEGER,ingested_at INTEGER);
CREATE INDEX journal_account ON journal(account_id,seq);
CREATE TABLE tail(account_id TEXT NOT NULL,shard TEXT NOT NULL,tbl TEXT NOT NULL,local_id INTEGER NOT NULL,local_type INTEGER NOT NULL,PRIMARY KEY(account_id,shard,tbl,local_id));
CREATE TABLE consumer(account_id TEXT NOT NULL,name TEXT NOT NULL,acked_seq INTEGER NOT NULL,created_at INTEGER,updated_at INTEGER,PRIMARY KEY(account_id,name));
CREATE TABLE legacy_snapshot(account_id TEXT NOT NULL,consumer TEXT NOT NULL,tbl TEXT NOT NULL,ts INTEGER NOT NULL,PRIMARY KEY(account_id,consumer,tbl));
CREATE TABLE notices(account_id TEXT NOT NULL,source TEXT NOT NULL,PRIMARY KEY(account_id,source));
CREATE TABLE query_meta(account_id TEXT PRIMARY KEY,value TEXT NOT NULL);
PRAGMA user_version=1;
COMMIT;";

fn migrate(conn: &Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > 4 {
        bail!("unsupported state schema version");
    }
    if version == 4 {
        return Ok(());
    }
    if version == 0 {
        conn.execute_batch(V1_SCHEMA)?;
    }
    if version < 2 {
        migrate_v2(conn)?;
    }
    if version < 3 {
        conn.execute_batch("BEGIN IMMEDIATE; CREATE TABLE transcript(account_id TEXT NOT NULL,server_id INTEGER NOT NULL,model_id TEXT NOT NULL,text TEXT NOT NULL,lang TEXT,duration_ms INTEGER NOT NULL,created_at INTEGER NOT NULL,PRIMARY KEY(account_id,server_id,model_id)); UPDATE meta SET value='3' WHERE key='schema_version'; PRAGMA user_version=3; COMMIT;")?;
    }
    if version < 4 {
        conn.execute_batch("BEGIN IMMEDIATE; CREATE TABLE ocr_result(account_id TEXT NOT NULL,image_md5 TEXT NOT NULL,model_id TEXT NOT NULL,text TEXT NOT NULL,boxes_json TEXT NOT NULL,avg_confidence REAL NOT NULL,created_at INTEGER NOT NULL,PRIMARY KEY(account_id,image_md5,model_id)); UPDATE meta SET value='4' WHERE key='schema_version'; PRAGMA user_version=4; COMMIT;")?;
    }
    Ok(())
}
fn migrate_v2(conn: &Connection) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch("CREATE TABLE account(id INTEGER PRIMARY KEY, hash TEXT NOT NULL UNIQUE);
INSERT INTO account(hash) SELECT account_id FROM accounts;
CREATE TABLE src_table(id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL REFERENCES account(id), shard TEXT NOT NULL, tbl TEXT NOT NULL, UNIQUE(account_id,shard,tbl));
INSERT INTO src_table(account_id,shard,tbl) SELECT a.id,x.shard,x.tbl FROM (SELECT account_id,shard,tbl FROM journal UNION SELECT account_id,shard,tbl FROM tail UNION SELECT account_id,shard,tbl FROM table_hw) x JOIN account a ON a.hash=x.account_id;
ALTER TABLE journal RENAME TO journal_v1;
ALTER TABLE tail RENAME TO tail_v1;
ALTER TABLE table_hw RENAME TO table_hw_v1;
CREATE TABLE journal(seq INTEGER PRIMARY KEY AUTOINCREMENT,event INTEGER NOT NULL CHECK(event IN (0,1)),src_table_id INTEGER NOT NULL REFERENCES src_table(id),local_id INTEGER NOT NULL,create_time INTEGER);
INSERT INTO journal SELECT j.seq,CASE j.event WHEN 'message' THEN 0 ELSE 1 END,s.id,j.local_id,j.create_time FROM journal_v1 j JOIN account a ON a.hash=j.account_id JOIN src_table s ON s.account_id=a.id AND s.shard=j.shard AND s.tbl=j.tbl;
UPDATE sqlite_sequence SET seq=max(seq,coalesce((SELECT seq FROM sqlite_sequence WHERE name='journal_v1'),0)) WHERE name='journal';
CREATE TABLE tail(src_table_id INTEGER NOT NULL REFERENCES src_table(id),local_id INTEGER NOT NULL,local_type INTEGER NOT NULL,PRIMARY KEY(src_table_id,local_id)) WITHOUT ROWID;
INSERT INTO tail SELECT s.id,t.local_id,t.local_type FROM tail_v1 t JOIN account a ON a.hash=t.account_id JOIN src_table s ON s.account_id=a.id AND s.shard=t.shard AND s.tbl=t.tbl;
CREATE TABLE table_hw(src_table_id INTEGER PRIMARY KEY REFERENCES src_table(id),high_water INTEGER NOT NULL,updated_at INTEGER);
INSERT INTO table_hw SELECT s.id,t.high_water,t.updated_at FROM table_hw_v1 t JOIN account a ON a.hash=t.account_id JOIN src_table s ON s.account_id=a.id AND s.shard=t.shard AND s.tbl=t.tbl;
DROP TABLE journal_v1; DROP TABLE tail_v1; DROP TABLE table_hw_v1;
CREATE INDEX journal_revoked ON journal(src_table_id,local_id) WHERE event=1;
CREATE VIEW journal_read AS SELECT j.*,a.hash AS account_id,CASE j.event WHEN 0 THEN 'message' ELSE 'revoked' END AS event_name,s.shard,s.tbl FROM journal j JOIN src_table s ON s.id=j.src_table_id JOIN account a ON a.id=s.account_id;
CREATE VIEW tail_read AS SELECT t.*,a.hash AS account_id,s.shard,s.tbl FROM tail t JOIN src_table s ON s.id=t.src_table_id JOIN account a ON a.id=s.account_id;
CREATE VIEW table_hw_read AS SELECT t.*,a.hash AS account_id,s.shard,s.tbl FROM table_hw t JOIN src_table s ON s.id=t.src_table_id JOIN account a ON a.id=s.account_id;
UPDATE meta SET value='2' WHERE key='schema_version'; PRAGMA user_version=2;")?;
    // All changes, including version and sequence preservation, are atomic.
    tx.commit()?;
    conn.execute_batch("VACUUM")?;
    checkpoint(conn)?;
    Ok(())
}
fn checkpoint(conn: &Connection) -> Result<()> {
    let (busy, _, _): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    if busy != 0 {
        bail!("state checkpoint busy");
    }
    Ok(())
}
pub(crate) fn source_id(conn: &Connection, account: &str, shard: &str, table: &str) -> Result<i64> {
    conn.execute("INSERT OR IGNORE INTO account(hash) VALUES (?1)", [account])?;
    conn.execute("INSERT OR IGNORE INTO src_table(account_id,shard,tbl) SELECT id,?2,?3 FROM account WHERE hash=?1", params![account,shard,table])?;
    Ok(conn.query_row("SELECT s.id FROM src_table s JOIN account a ON a.id=s.account_id WHERE a.hash=?1 AND s.shard=?2 AND s.tbl=?3",params![account,shard,table],|r|r.get(0))?)
}
/// Disk doctor reads counts without running migrations or creating a database.
/// Report the total, but compare the largest account with the same limit
/// used by ingest. No account identifiers leave SQLite.
pub fn journal_usage(path: &Path, limit: usize) -> Result<(u64, bool)> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.execute_batch("PRAGMA query_only=ON; PRAGMA temp_store=MEMORY")?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let source = if version < 2 {
        "journal"
    } else {
        "journal_read"
    };
    let (total, max): (u64, u64) = conn.query_row(
        &format!(
            "SELECT coalesce(sum(n),0), coalesce(max(n),0)
                  FROM (SELECT count(*) n FROM {source} GROUP BY account_id)"
        ),
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((total, max > limit as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_state_transaction_leaves_no_rows_or_spilled_pages() -> Result<()> {
        let f = crate::testutil::Fixture::new();
        let root = f.root.join("data");
        std::fs::create_dir(&root)?;
        let state = State::open(&root.join("state.db"), "a")?;
        let before = crate::disk::audit(&root)?.total_bytes;
        std::fs::File::create(root.join("config.json"))?
            .set_len(crate::disk::DATA_LIMIT - before - 128 * 1024)?;
        let tx = state.conn.transaction()?;
        tx.execute("INSERT INTO query_meta VALUES('a',zeroblob(3145728))", [])?;
        assert!(tx.commit().is_err());
        let count: i64 = state
            .conn
            .query_row("SELECT count(*) FROM query_meta", [], |r| r.get(0))?;
        assert_eq!(count, 0);
        assert!(!crate::disk::audit(&root)?.data_over_quota);
        Ok(())
    }

    #[test]
    fn journal_limit_is_per_account() -> Result<()> {
        let f = crate::testutil::Fixture::new();
        let path = f.root.join("state.db");
        let state = State::open(&path, "a")?;
        for account in ["a", "b"] {
            let source = source_id(&state.conn, account, "shard", "table")?;
            state.conn.execute(
                "INSERT INTO journal(event,src_table_id,local_id,create_time) VALUES(0,?1,1,1)",
                [source],
            )?;
        }
        let mut sync = crate::sync::Sync::new(state);
        assert_eq!(
            sync.journal_limit,
            crate::config::SyncConfig::default().journal_limit
        );
        sync.journal_limit = 1;
        assert_eq!(journal_usage(&path, sync.journal_limit)?, (2, false));
        sync.state.conn.execute("INSERT INTO journal(event,src_table_id,local_id,create_time) SELECT event,src_table_id,2,2 FROM journal LIMIT 1",[])?;
        assert_eq!(journal_usage(&path, sync.journal_limit)?, (3, true));
        Ok(())
    }

    #[tokio::test]
    async fn v1_migration_preserves_consumers_sequences_and_metadata() {
        let f = crate::testutil::Fixture::new();
        let p = f.root.join("state.db");
        let c = Connection::open(&p).unwrap();
        c.execute_batch(V1_SCHEMA).unwrap();
        c.execute_batch("INSERT INTO meta VALUES('account_id','synthetic');
INSERT INTO accounts VALUES('synthetic','stable_epoch',1,90,5,123);
INSERT INTO consumer VALUES('synthetic','agent',7,1,2);
INSERT INTO journal VALUES(8,'synthetic','message','message/message_0.db','Msg_synthetic',1,123,100,200,300);
INSERT INTO journal VALUES(90,'synthetic','revoked','message/message_0.db','Msg_synthetic',1,123,100,200,300);
DELETE FROM journal WHERE seq=90;
INSERT INTO tail VALUES('synthetic','message/message_0.db','Msg_synthetic',1,10000);
INSERT INTO table_hw VALUES('synthetic','message/message_0.db','Msg_synthetic',1,300);").unwrap();
        drop(c);
        let state = State::open(&p, "synthetic").unwrap();
        assert_eq!(state.epoch, "stable_epoch");
        assert_eq!(state.head().unwrap(), 90);
        assert_eq!(
            state
                .high_water("message/message_0.db", "Msg_synthetic")
                .unwrap(),
            Some(1)
        );
        assert_eq!(
            state
                .conn
                .query_row("SELECT acked_seq FROM consumer", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            7
        );
        assert_eq!(
            state
                .conn
                .query_row("SELECT seq FROM journal", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            8
        );
        assert_eq!(
            state
                .conn
                .query_row("SELECT local_type FROM tail", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            10000
        );
        state
            .conn
            .execute(
                "INSERT INTO journal(event,src_table_id,local_id,create_time) VALUES(0,1,2,101)",
                [],
            )
            .unwrap();
        assert_eq!(state.conn.last_insert_rowid(), 91);
        let mut sync = crate::sync::Sync::new(state);
        use base64::Engine;
        let old_cursor = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"account_id":"synthetic","epoch":"stable_epoch","seq":7}"#);
        let db = crate::cache::DbCache::new(f.root.clone(), std::collections::HashMap::new())
            .await
            .unwrap();
        let names = crate::query::Names {
            aliases: Default::default(),
            map: Default::default(),
            md5_to_uname: Default::default(),
            msg_db_keys: vec![],
            biz_msg_db_keys: vec![],
            verify_flags: Default::default(),
        };
        let page = sync
            .pull(&db, &names, None, Some(&old_cursor), 1)
            .await
            .unwrap();
        assert_eq!(page.data[0].seq, 8);
        let page = sync
            .pull(&db, &names, Some("agent"), None, 1)
            .await
            .unwrap();
        assert_eq!(page.data[0].seq, 8);
        sync.ack("agent", page.next_cursor.as_deref().unwrap())
            .unwrap();
    }
    #[test]
    fn v2_to_v3_transcripts_preserve_existing_state() {
        let f = crate::testutil::Fixture::new();
        let path = f.root.join("state.db");
        let c = Connection::open(&path).unwrap();
        c.execute_batch(V1_SCHEMA).unwrap();
        c.execute(
            "INSERT INTO accounts(account_id,epoch,head) VALUES ('synthetic','stable',17)",
            [],
        )
        .unwrap();
        migrate_v2(&c).unwrap();
        assert_eq!(
            c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        drop(c);
        let state = State::open(&path, "synthetic").unwrap();
        assert_eq!(state.head().unwrap(), 17);
        assert_eq!(
            state
                .conn
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            4
        );
        assert_eq!(
            state
                .conn
                .query_row("SELECT COUNT(*) FROM transcript", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            state
                .conn
                .query_row("SELECT COUNT(*) FROM ocr_result", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            state
                .conn
                .query_row(
                    "SELECT value FROM meta WHERE key='schema_version'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "4"
        );
    }
    #[test]
    fn journal_storage_budget() {
        let f = crate::testutil::Fixture::new();
        let c = Connection::open(f.root.join("measure.db")).unwrap();
        c.execute_batch(V1_SCHEMA).unwrap();
        let account = "a".repeat(64);
        c.execute(
            "INSERT INTO accounts(account_id,epoch) VALUES(?1,'epoch')",
            [&account],
        )
        .unwrap();
        for version in [1, 2] {
            c.execute_batch("VACUUM").unwrap();
            let before: i64 = c.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
            let tx = c.unchecked_transaction().unwrap();
            let source = if version == 2 {
                source_id(
                    &tx,
                    &account,
                    "message/message_0.db",
                    &format!("Msg_{}", "b".repeat(32)),
                )
                .unwrap()
            } else {
                0
            };
            for i in 1..=10000 {
                if version == 1 {
                    tx.execute("INSERT INTO journal(account_id,event,shard,tbl,local_id,server_id,create_time,sort_seq,ingested_at) VALUES(?1,'message','message/message_0.db',?2,?3,8000000000000000000,1700000000,1700000000000,1700000000)",params![account,format!("Msg_{}","b".repeat(32)),i]).unwrap();
                } else {
                    tx.execute("INSERT INTO journal(event,src_table_id,local_id,create_time) VALUES(0,?1,?2,1700000000)",params![source,i]).unwrap();
                }
            }
            tx.commit().unwrap();
            let after: i64 = c.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
            let page: i64 = c.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap();
            let bytes = (after - before) * page;
            eprintln!(
                "schema v{version}: {bytes} bytes / 10000 rows = {} bytes/row",
                bytes as f64 / 10000.0
            );
            if version == 2 {
                assert!(bytes <= 600000);
            }
            c.execute("DELETE FROM journal", []).unwrap();
            if version == 1 {
                migrate_v2(&c).unwrap();
            }
        }
    }
    #[test]
    fn migration_reopen_accounts_and_epoch() {
        let f = crate::testutil::Fixture::new();
        let p = f.root.join("state.db");
        let a = State::open(&p, "a").unwrap();
        let epoch = a.epoch.clone();
        drop(a);
        assert_eq!(State::open(&p, "a").unwrap().epoch, epoch);
        let b = State::open(&p, "b").unwrap();
        assert_ne!(b.epoch, epoch);
        drop(b);
        let mut a = State::open(&p, "a").unwrap();
        assert_ne!(a.epoch, epoch);
        let epoch = a.epoch.clone();
        a.reset_all().unwrap();
        assert_ne!(a.epoch, epoch);
        assert_eq!(
            a.conn
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            4
        );
    }
}
