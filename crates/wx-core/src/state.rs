//! Private, versioned metadata database. Message bodies never enter this module.
use anyhow::{bail, Result};
use rusqlite::{params, Connection};
use std::path::Path;

pub struct State {
    pub(crate) conn: Connection,
    pub account: String,
    pub epoch: String,
}
impl State {
    pub fn open(path: &Path, account: &str) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)?;
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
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
        let mut state = Self {
            conn,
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
        for table in [
            "journal",
            "table_hw",
            "tail",
            "consumer",
            "legacy_snapshot",
            "notices",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE account_id=?1"),
                [&self.account],
            )?;
        }
        tx.execute("UPDATE accounts SET epoch=lower(hex(randomblob(16))), baseline=0,head=0,floor=0 WHERE account_id=?1", [&self.account])?;
        tx.execute("UPDATE meta SET value=(SELECT epoch FROM accounts WHERE account_id=?1) WHERE key='epoch'",[&self.account])?;
        tx.commit()?;
        self.epoch = self.conn.query_row(
            "SELECT epoch FROM accounts WHERE account_id=?1",
            [&self.account],
            |r| r.get(0),
        )?;
        Ok(())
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
                "SELECT high_water FROM table_hw WHERE account_id=?1 AND shard=?2 AND tbl=?3",
                params![self.account, shard, table],
                |r| r.get(0),
            )
            .optional()?)
    }
}
fn migrate(conn: &Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > 1 {
        bail!("unsupported state schema version");
    }
    if version == 1 {
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE;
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
COMMIT;")?;
    Ok(())
}
/// Disk doctor reads counts without running migrations or creating a database.
pub fn journal_rows(path: &Path) -> Result<u64> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(conn.query_row("SELECT count(*) FROM journal", [], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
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
            1
        );
    }
}
