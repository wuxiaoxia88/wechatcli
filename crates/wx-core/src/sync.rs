//! Single-writer journal ingestion and explicit consumer acknowledgements.
pub const CLI_NEW: &str = "__new_messages_cli__";
pub const MCP_NEW: &str = "__new_messages_mcp__";
use crate::{cache::DbCache, model::Meta, state::State};
use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp(Vec<crate::cache::FileFingerprint>);
fn stamp(path: &std::path::Path) -> Result<Stamp> {
    let mut parts = Vec::with_capacity(2);
    for p in [
        path.to_path_buf(),
        std::path::PathBuf::from(format!("{}-wal", path.display())),
    ] {
        match std::fs::metadata(&p) {
            Ok(_) => parts.push(crate::cache::optional_file_fingerprint(&p)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                parts.push(crate::cache::FileFingerprint::default())
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Stamp(parts))
}
#[derive(Clone, Debug)]
struct Row {
    shard: String,
    table: String,
    id: i64,
    time: i64,
    sort: i64,
    typ: i64,
}
struct Table {
    shard: String,
    name: String,
    seq: i64,
    rows: Vec<Row>,
    tail: Vec<Row>,
    reset: bool,
    dirty: bool,
}
#[derive(Clone, Copy)]
enum IngestMode {
    Poll,
    Rebuild { cutoff: Option<i64> },
}

fn discover_shards(db: &DbCache) -> Result<Vec<String>> {
    let mut shards = Vec::new();
    for entry in std::fs::read_dir(db.db_dir().join("message"))? {
        let rel = format!("message/{}", entry?.file_name().to_string_lossy());
        if crate::scanner::is_chat_message_shard(&rel) {
            shards.push(rel);
        }
    }
    shards.sort();
    Ok(shards)
}

pub struct Sync {
    pub state: State,
    stamps: HashMap<String, Stamp>,
    pub statuses: BTreeMap<String, String>,
    pub journal_limit: usize,
    pub tail_limit: usize,
    writes: usize,
    baseline_ready: Option<bool>,
    known_shards: Option<Vec<String>>,
    #[cfg(test)]
    fail_before_hw: bool,
}
impl Sync {
    pub fn record_failure(&mut self) {
        self.statuses
            .insert("ingest".into(), "ingest_failed".into());
    }
    pub fn new(state: State) -> Self {
        Self {
            state,
            stamps: HashMap::new(),
            statuses: BTreeMap::new(),
            journal_limit: 500_000,
            tail_limit: 50,
            writes: 0,
            baseline_ready: None,
            known_shards: None,
            #[cfg(test)]
            fail_before_hw: false,
        }
    }
    pub async fn poll(&mut self, db: &DbCache) -> Result<()> {
        self.ingest(db, IngestMode::Poll).await
    }
    pub async fn baseline(&mut self, db: &DbCache, days: Option<u32>) -> Result<()> {
        let cutoff = days.map(|days| chrono::Utc::now().timestamp() - i64::from(days) * 86400);
        self.ingest(db, IngestMode::Rebuild { cutoff }).await
    }
    async fn ingest(&mut self, db: &DbCache, mode: IngestMode) -> Result<()> {
        let rebuilding = matches!(mode, IngestMode::Rebuild { .. });
        let baseline = match (mode, self.baseline_ready) {
            (IngestMode::Rebuild { .. }, _) => false,
            (_, Some(true)) => true,
            _ => {
                let b: bool = self.state.conn.query_row(
                    "SELECT baseline FROM accounts WHERE account_id=?1",
                    [&self.state.account],
                    |r| r.get(0),
                )?;
                self.baseline_ready = Some(b);
                b
            }
        };
        let shards = discover_shards(db)?;
        if rebuilding && shards.is_empty() {
            return Err(crate::Error::new("source_missing", "没有可用于重建基线的消息分片").into());
        }
        let mut statuses = self.statuses.clone();
        statuses.retain(|s, _| shards.contains(s));
        // Cache persisted shard list in memory so idle polls do zero SQLite reads.
        let known = if let Some(cached) = self.known_shards.as_ref() {
            cached.clone()
        } else {
            let list: Vec<String> = self
                .state
                .conn
                .prepare("SELECT DISTINCT shard FROM table_hw_read WHERE account_id=?1")?
                .query_map([&self.state.account], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            self.known_shards = Some(list.clone());
            list
        };
        for shard in known
            .iter()
            .chain(self.stamps.keys())
            .filter(|s| !shards.contains(s))
        {
            if rebuilding {
                return Err(crate::Error::new(
                    "source_missing",
                    "已有消息分片缺失，保留原同步进度",
                )
                .into());
            }
            statuses.insert(shard.clone(), "source_missing".into());
        }
        let mut tables = vec![];
        let mut stamps = vec![];
        for shard in shards.iter().cloned() {
            let current = match stamp(&db.source_path(&shard)) {
                Ok(s) => s,
                Err(e) if rebuilding => return Err(e),
                Err(_) => {
                    statuses.insert(shard, "stat_failed".into());
                    continue;
                }
            };
            if !rebuilding && self.stamps.get(&shard) == Some(&current) {
                continue;
            }
            let conn = db.open_query_conn(&shard).await;
            let result: Result<Vec<Table>> = (|| {
                let (conn, _) =
                    conn?.ok_or_else(|| crate::Error::new("db_open_failed", "分片不可读"))?;
                // One consistent source snapshot includes sequence, new keys and tail.
                conn.execute_batch("BEGIN")?;
                let read = (|| -> Result<Vec<Table>> {
                    let mut stmt = conn
                        .prepare("SELECT name,seq FROM sqlite_sequence WHERE name GLOB 'Msg_*'")?;
                    let seqs = stmt
                        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    let mut out = vec![];
                    for (name, seq) in seqs {
                        if !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                            return Err(crate::Error::new("invalid_table", "消息表名无效").into());
                        }
                        let hw = if rebuilding {
                            0
                        } else {
                            self.state.high_water(&shard, &name)?.unwrap_or(0)
                        };
                        let reset = seq < hw;
                        let read = |suffix: &str| -> Result<Vec<Row>> {
                            let sql=format!("SELECT local_id,coalesce(server_id,0),coalesce(create_time,0),coalesce(sort_seq,0),coalesce(local_type,0) FROM \"{name}\" {suffix}");
                            Ok(conn
                                .prepare(&sql)?
                                .query_map([], |r| {
                                    Ok(Row {
                                        shard: shard.clone(),
                                        table: name.clone(),
                                        id: r.get(0)?,
                                        time: r.get(2)?,
                                        sort: r.get(3)?,
                                        typ: r.get(4)?,
                                    })
                                })?
                                .collect::<rusqlite::Result<_>>()?)
                        };
                        let rows = if reset {
                            vec![]
                        } else if !baseline {
                            let cutoff = match mode {
                                IngestMode::Rebuild { cutoff } => cutoff,
                                IngestMode::Poll => self.state.conn.query_row(
                                    "SELECT min(ts) FROM legacy_snapshot WHERE account_id=?1 AND tbl=?2",
                                    params![self.state.account, name],
                                    |r| r.get(0),
                                )?,
                            };
                            if let Some(cutoff) = cutoff {
                                read(&format!("WHERE create_time >= {cutoff}"))?
                            } else {
                                vec![]
                            }
                        } else if seq > hw {
                            read(&format!("WHERE local_id>{hw}"))?
                        } else {
                            vec![]
                        };
                        let tail =
                            read(&format!("ORDER BY local_id DESC LIMIT {}", self.tail_limit))?;
                        out.push(Table {
                            shard: shard.clone(),
                            name,
                            seq,
                            rows,
                            tail,
                            reset,
                            dirty: false,
                        });
                    }
                    Ok(out)
                })();
                conn.execute_batch("ROLLBACK")?;
                read
            })();
            match result {
                Ok(mut t) => {
                    tables.append(&mut t);
                    stamps.push((shard.clone(), current));
                    statuses.insert(shard, "ok".into());
                }
                Err(e) if rebuilding => return Err(e),
                Err(e) => {
                    statuses.insert(shard, crate::Error::from_anyhow(&e).code);
                }
            }
        }
        let mut events: Vec<(String, Row)> = tables
            .iter()
            .flat_map(|t| t.rows.iter().cloned().map(|r| ("message".into(), r)))
            .collect();
        let mut changed = !baseline;
        for t in &mut tables {
            if rebuilding {
                // A new epoch has no earlier tail or revocations to compare against.
                t.dirty = true;
                continue;
            }
            let old:Vec<(i64,i64)>=self.state.conn.prepare("SELECT local_id,local_type FROM tail_read WHERE account_id=?1 AND shard=?2 AND tbl=?3 ORDER BY local_id DESC")?.query_map(params![self.state.account,t.shard,t.name],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            let new: Vec<_> = t.tail.iter().map(|r| (r.id, r.typ)).collect();
            t.dirty = old != new || self.state.high_water(&t.shard, &t.name)? != Some(t.seq);
            changed |= t.dirty;
            if !t.reset {
                for r in &t.tail {
                    if r.typ == 10000 && old.iter().any(|(id, typ)| *id == r.id && *typ != 10000) {
                        events.push(("revoked".into(), r.clone()));
                    }
                }
            }
        }
        if changed || !events.is_empty() {
            if let Some(root) = self.state_path_parent() {
                crate::disk::ensure_capacity(&root, (events.len() as u64) * 512 + 65536)?;
            }
            events.sort_by(|a, b| {
                (a.1.time, a.1.sort, &a.1.shard, a.1.id, &a.1.table, &a.0)
                    .cmp(&(b.1.time, b.1.sort, &b.1.shard, b.1.id, &b.1.table, &b.0))
            });
            let changes_before = self
                .state
                .conn
                .query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0))?;
            // Collect all source data before touching the old epoch. Recheck the
            // shard set after the reads in case a source disappeared mid-scan.
            if rebuilding && discover_shards(db)? != shards {
                return Err(crate::Error::new("source_missing", "消息分片发生变化，请重试").into());
            }
            let tx = self.state.conn.transaction()?;
            let account = &self.state.account;
            let next_epoch = if rebuilding {
                Some(State::reset_in_tx(&tx, account)?)
            } else {
                None
            };
            let now = chrono::Utc::now().timestamp();
            for (event, r) in events {
                let source = crate::state::source_id(&tx, account, &r.shard, &r.table)?;
                tx.execute("INSERT INTO journal(event,src_table_id,local_id,create_time) VALUES (?1,?2,?3,?4)",params![i64::from(event == "revoked"),source,r.id,r.time])?;
            }
            #[cfg(test)]
            if self.fail_before_hw {
                anyhow::bail!("injected failure before high water");
            }
            for t in tables.iter().filter(|t| t.dirty) {
                let source = crate::state::source_id(&tx, account, &t.shard, &t.name)?;
                if t.reset {
                    tx.execute(
                        "INSERT OR IGNORE INTO notices VALUES (?1,?2)",
                        params![account, format!("{}/{}", t.shard, t.name)],
                    )?;
                }
                tx.execute(
                    "INSERT OR REPLACE INTO table_hw VALUES (?1,?2,?3)",
                    params![source, t.seq, now],
                )?;
                tx.execute("DELETE FROM tail WHERE src_table_id=?1", params![source])?;
                for r in &t.tail {
                    tx.execute(
                        "INSERT INTO tail VALUES (?1,?2,?3)",
                        params![source, r.id, r.typ],
                    )?;
                }
            }
            let head: i64 = tx.query_row(
                "SELECT coalesce(max(seq),0) FROM journal_read WHERE account_id=?1",
                [account],
                |r| r.get(0),
            )?;
            tx.execute("UPDATE accounts SET baseline=1,head=max(head,?2),last_ingest=?3 WHERE account_id=?1",params![account,head,now])?;
            let cutoff:Option<i64>=tx.query_row("SELECT seq FROM journal_read WHERE account_id=?1 ORDER BY seq DESC LIMIT 1 OFFSET ?2",params![account,self.journal_limit],|r|r.get(0)).optional()?;
            if let Some(cut) = cutoff {
                tx.execute(
                    "DELETE FROM journal WHERE src_table_id IN (SELECT src_table_id FROM journal_read WHERE account_id=?1) AND seq<=?2",
                    params![account, cut],
                )?;
                tx.execute(
                    "UPDATE accounts SET floor=max(floor,?2) WHERE account_id=?1",
                    params![account, cut],
                )?;
            }
            tx.commit()?;
            if let Some(epoch) = next_epoch {
                self.state.epoch = epoch;
                self.stamps.clear();
                self.known_shards = Some(Vec::new());
            }
            self.baseline_ready = Some(true);
            if let Some(known) = self.known_shards.as_mut() {
                for t in tables.iter().filter(|t| t.dirty) {
                    if !known.contains(&t.shard) {
                        known.push(t.shard.clone());
                    }
                }
            }
            for t in &tables {
                if t.reset {
                    #[cfg(not(test))]
                    crate::event!("[sync] table_reset");
                }
            }
            self.writes += 1;
            let wal_large = self
                .state
                .conn
                .path()
                .and_then(|p| std::fs::metadata(format!("{p}-wal")).ok())
                .is_some_and(|m| m.len() >= 1024 * 1024);
            if !baseline
                || self
                    .state
                    .conn
                    .query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0))?
                    - changes_before
                    >= 5000
                || wal_large
                || self.writes.is_multiple_of(1000)
            {
                // A busy WAL checkpoint cannot roll back a committed epoch.
                // Expose the maintenance failure in the baseline response.
                if let Err(e) = self.state.checkpoint() {
                    if !rebuilding {
                        return Err(e);
                    }
                    statuses.insert("state.db".into(), "checkpoint_failed".into());
                }
            }
        }
        statuses.remove("ingest");
        self.statuses = statuses;
        self.stamps.extend(stamps);
        Ok(())
    }
    fn reserve_metadata(&self) -> Result<()> {
        if let Some(root) = self.state_path_parent() {
            crate::disk::ensure_capacity(&root, 65536)?;
        }
        Ok(())
    }
    fn state_path_parent(&self) -> Option<std::path::PathBuf> {
        self.state
            .conn
            .path()
            .and_then(|p| std::path::Path::new(p).parent().map(|p| p.to_path_buf()))
    }
    fn meta(&self) -> Meta {
        let mut meta = Meta::default();
        for (s, status) in &self.statuses {
            if status == "checkpoint_failed" {
                meta.warn(
                    status,
                    Some(s.clone()),
                    "新基线已提交，状态库 WAL 暂未完成检查点",
                );
            } else if status != "ok" {
                meta.warn(status, Some(s.clone()), "分片未完成同步；修复后重试");
            }
        }
        let notices = (|| -> Result<Vec<String>> {
            Ok(self
                .state
                .conn
                .prepare("SELECT source FROM notices WHERE account_id=?1")?
                .query_map([&self.state.account], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })();
        match notices {
            Ok(sources) => {
                for source in sources {
                    meta.warn(
                        "table_reset",
                        Some(source),
                        "源表序列回退，已重设基线，请用 history 补齐",
                    );
                }
            }
            Err(_) => meta.warn("state_read_failed", None, "同步警告状态读取失败"),
        }
        meta
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SyncEvent {
    pub seq: i64,
    pub event: String,
    pub revoked: bool,
    pub key: crate::model::MsgKey,
    pub message: Option<crate::model::Message>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    account_id: String,
    epoch: String,
    seq: i64,
}
fn cursor_error(code: &str) -> crate::Error {
    let mut e = crate::Error::new(
        code,
        if code == "cursor_expired" {
            "游标已被 journal 裁剪"
        } else {
            "游标无效、回退或账号/epoch 不匹配"
        },
    );
    e.hint=Some("使用 wx sync reset --consumer <name> 重建消费基线，并用 history 补数据；账号切换或 reset --all 会使旧游标失效".into());
    e
}
impl Sync {
    pub fn cursor(&self, seq: i64) -> Result<String> {
        use base64::Engine;
        Ok(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&Cursor {
                account_id: self.state.account.clone(),
                epoch: self.state.epoch.clone(),
                seq,
            })?),
        )
    }
    /// An auto-ack page may contain entries beyond its safe prefix.
    pub fn page_cursors(
        &self,
        page: &crate::model::ListResponse<SyncEvent>,
    ) -> Result<Vec<String>> {
        let safe = self.decode(
            page.next_cursor
                .as_deref()
                .ok_or_else(|| cursor_error("invalid_cursor"))?,
        )?;
        page.data
            .iter()
            .map(|e| self.cursor(e.seq.min(safe)))
            .collect()
    }
    fn decode(&self, cursor: &str) -> Result<i64> {
        use base64::Engine;
        if cursor.len() > 4096 {
            return Err(cursor_error("invalid_cursor").into());
        }
        let c: Cursor = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(cursor)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or_else(|| cursor_error("invalid_cursor"))?;
        if c.account_id != self.state.account
            || c.epoch != self.state.epoch
            || c.seq < 0
            || c.seq > self.state.head()?
        {
            return Err(cursor_error("invalid_cursor").into());
        }
        Ok(c.seq)
    }
    fn check_floor(&self, seq: i64) -> Result<()> {
        let floor: i64 = self.state.conn.query_row(
            "SELECT floor FROM accounts WHERE account_id=?1",
            [&self.state.account],
            |r| r.get(0),
        )?;
        if seq < floor {
            return Err(cursor_error("cursor_expired").into());
        }
        Ok(())
    }
    fn consumer_seq(&self, name: &str) -> Result<Option<i64>> {
        Ok(self
            .state
            .conn
            .query_row(
                "SELECT acked_seq FROM consumer WHERE account_id=?1 AND name=?2",
                params![self.state.account, name],
                |r| r.get(0),
            )
            .optional()?)
    }
    fn name(name: &str) -> Result<()> {
        if name.is_empty() || name.len() > 200 || name.chars().any(char::is_control) {
            return Err(crate::Error::new("invalid_argument", "consumer 名称无效").into());
        }
        Ok(())
    }
    pub async fn pull(
        &mut self,
        db: &DbCache,
        names: &crate::query::Names,
        consumer: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<crate::model::ListResponse<SyncEvent>> {
        self.pull_inner(db, names, consumer, after, limit, false)
            .await
    }

    /// Return the full batch, with a cursor limited to the safely acknowledged prefix.
    pub async fn pull_for_auto_ack(
        &mut self,
        db: &DbCache,
        names: &crate::query::Names,
        consumer: &str,
        limit: usize,
    ) -> Result<crate::model::ListResponse<SyncEvent>> {
        self.pull_inner(db, names, Some(consumer), None, limit, true)
            .await
    }

    async fn pull_inner(
        &mut self,
        db: &DbCache,
        names: &crate::query::Names,
        consumer: Option<&str>,
        after: Option<&str>,
        limit: usize,
        auto_ack: bool,
    ) -> Result<crate::model::ListResponse<SyncEvent>> {
        if consumer.is_some() == after.is_some() || !(1..=1000).contains(&limit) {
            return Err(crate::Error::new(
                "invalid_argument",
                "指定 consumer 或 after 之一；limit 必须在 1..1000",
            )
            .into());
        }
        let mut meta = self.meta();
        let seq = if let Some(name) = consumer {
            Self::name(name)?;
            match self.consumer_seq(name)? {
                Some(seq) => seq,
                None => {
                    let inherited = if auto_ack && matches!(name, CLI_NEW | MCP_NEW) {
                        self.consumer_seq("__new_messages__")?
                    } else {
                        None
                    };
                    let seq = match inherited {
                        Some(seq) => seq,
                        None => self.state.head()?,
                    };
                    self.reserve_metadata()?;
                    self.state.conn.execute(
                        "INSERT INTO consumer VALUES (?1,?2,?3,?4,?4)",
                        params![
                            self.state.account,
                            name,
                            seq,
                            chrono::Utc::now().timestamp()
                        ],
                    )?;
                    meta.context = Some(
                        serde_json::json!({"consumer_created":true,"notice":if inherited.is_some() {"已继承旧消费进度"} else {"新 consumer 从当前开始"}}),
                    );
                    seq
                }
            }
        } else {
            self.decode(after.unwrap())?
        };
        self.check_floor(seq)?;
        let rows:Vec<(i64,String,String,String,i64)>=self.state.conn.prepare("SELECT seq,event_name,shard,tbl,local_id FROM journal_read WHERE account_id=?1 AND seq>?2 ORDER BY seq LIMIT ?3")?.query_map(params![self.state.account,seq,limit],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?.collect::<rusqlite::Result<_>>()?;
        let official_batch = rows.iter().any(|(_, _, shard, table, _)| {
            !crate::meta::shard_relevant(shard, Some(false))
                || names
                    .md5_to_uname
                    .get(table.trim_start_matches("Msg_"))
                    .is_some_and(|u| crate::query::chat_type_of(u, names) == "official_account")
        });
        if !official_batch {
            meta.warnings.retain(|w| {
                w.source
                    .as_deref()
                    .is_none_or(|s| crate::meta::shard_relevant(s, Some(false)))
            });
            meta.complete = meta.warnings.is_empty();
            if self
                .statuses
                .iter()
                .any(|(s, status)| status != "ok" && !crate::meta::shard_relevant(s, Some(false)))
            {
                meta.warnings.push(crate::model::Warning {
                    code: "official_accounts_not_synced".into(),
                    source: None,
                    message: "公众号消息未同步；详情见 sync status".into(),
                });
            }
        }
        let mut data = vec![];
        let mut next = seq;
        let mut blocked = false;
        let batch_warnings = meta.warnings.len();
        for (seq, event, shard, table, local_id) in rows {
            let affected = auto_ack
                && meta.warnings[..batch_warnings].iter().any(|warning| {
                    !matches!(
                        warning.code.as_str(),
                        "table_reset" | "official_accounts_not_synced"
                    ) && warning
                        .source
                        .as_deref()
                        .is_none_or(|source| source == shard || source == "ingest")
                });
            let event_warnings = meta.warnings.len();
            let shard = std::path::Path::new(&shard)
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let key = crate::model::MsgKey {
                shard,
                table,
                local_id,
            };
            let message = if event == "message" {
                let (result, warnings) = crate::query::observe::capture(
                    crate::query::page::message_by_key(db, names, &key, &mut meta),
                )
                .await;
                for warning in warnings {
                    meta.complete = false;
                    meta.warnings.push(warning);
                }
                match result {
                    Ok(Some(m)) => Some(m),
                    Ok(None) => {
                        meta.warn("message_missing", Some(key.to_string()), "源消息已不存在");
                        None
                    }
                    Err(e) => {
                        let e = crate::Error::from_anyhow(&e);
                        meta.warn(&e.code, Some(key.to_string()), "源消息读取失败，保留事件");
                        None
                    }
                }
            } else {
                None
            };
            let revoked = event == "revoked" || message.as_ref().is_some_and(|m| m.kind == crate::model::MessageKind::Revoked)
                || self.state.conn.query_row("SELECT EXISTS(SELECT 1 FROM journal j JOIN src_table s ON s.id=j.src_table_id JOIN account a ON a.id=s.account_id WHERE a.hash=?1 AND s.shard=?2 AND s.tbl=?3 AND j.local_id=?4 AND j.event=1)",params![self.state.account,format!("message/{}.db",key.shard),key.table,key.local_id],|r|r.get::<_,bool>(0))?;
            if auto_ack && event == "message" {
                blocked |= affected
                    || meta.warnings[event_warnings..].iter().any(|warning| {
                        warning.code != "message_missing"
                            && !crate::query::observe::is_informational(&warning.code)
                    });
            }
            data.push(SyncEvent {
                seq,
                event,
                revoked,
                key,
                message,
            });
            if !blocked {
                next = seq;
            }
        }
        if blocked {
            meta.warn(
                "auto_ack_deferred",
                None,
                "仍有未确认的事件，下次拉取会重新返回",
            );
        }
        let next_cursor = Some(self.cursor(next)?);
        self.state.conn.execute(
            "DELETE FROM notices WHERE account_id=?1",
            [&self.state.account],
        )?;
        Ok(crate::model::ListResponse {
            data,
            meta,
            next_cursor,
        })
    }
    pub fn ack(&mut self, name: &str, cursor: &str) -> Result<serde_json::Value> {
        Self::name(name)?;
        let seq = self.decode(cursor)?;
        self.check_floor(seq)?;
        let old = self
            .consumer_seq(name)?
            .ok_or_else(|| crate::Error::new("invalid_argument", "consumer 不存在，请先 pull"))?;
        if seq < old {
            return Err(cursor_error("invalid_cursor").into());
        }
        if seq > old {
            self.reserve_metadata()?;
            self.state.conn.execute(
                "UPDATE consumer SET acked_seq=?3,updated_at=?4 WHERE account_id=?1 AND name=?2",
                params![
                    self.state.account,
                    name,
                    seq,
                    chrono::Utc::now().timestamp()
                ],
            )?;
        }
        Ok(envelope(
            serde_json::json!({"consumer":name,"acked_seq":seq}),
        ))
    }
    pub fn reset(
        &mut self,
        name: Option<&str>,
        delete: bool,
        all: bool,
    ) -> Result<serde_json::Value> {
        if all {
            if name.is_some() || delete {
                return Err(crate::Error::new(
                    "invalid_argument",
                    "all 不能与 consumer/delete 同用",
                )
                .into());
            }
            self.state.reset_all()?;
            self.stamps.clear();
            self.baseline_ready = Some(false);
            self.known_shards = Some(vec![]);
        } else {
            let name =
                name.ok_or_else(|| crate::Error::new("invalid_argument", "指定 consumer 或 all"))?;
            Self::name(name)?;
            if delete {
                self.state.conn.execute(
                    "DELETE FROM consumer WHERE account_id=?1 AND name=?2",
                    params![self.state.account, name],
                )?;
            } else {
                self.state.conn.execute("INSERT INTO consumer VALUES (?1,?2,?3,?4,?4) ON CONFLICT(account_id,name) DO UPDATE SET acked_seq=excluded.acked_seq,updated_at=excluded.updated_at",params![self.state.account,name,self.state.head()?,chrono::Utc::now().timestamp()])?;
            }
        }
        Ok(envelope(serde_json::json!({"reset":true})))
    }
    pub fn status(&self) -> Result<serde_json::Value> {
        let (count, min, max): (i64, Option<i64>, Option<i64>) = self.state.conn.query_row(
            "SELECT count(*),min(seq),max(seq) FROM journal_read WHERE account_id=?1",
            [&self.state.account],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let consumers:Vec<serde_json::Value>=self.state.conn.prepare("SELECT name,acked_seq,(SELECT count(*) FROM journal_read j WHERE j.account_id=consumer.account_id AND j.seq>consumer.acked_seq) FROM consumer WHERE account_id=?1 ORDER BY name")?.query_map([&self.state.account],|r|Ok(serde_json::json!({"name":r.get::<_,String>(0)?,"acked_seq":r.get::<_,i64>(1)?,"lag":r.get::<_,i64>(2)?})))?.collect::<rusqlite::Result<_>>()?;
        let last: Option<i64> = self.state.conn.query_row(
            "SELECT last_ingest FROM accounts WHERE account_id=?1",
            [&self.state.account],
            |r| r.get(0),
        )?;
        let size = self
            .state
            .conn
            .path()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0);
        Ok(
            serde_json::json!({"data":[{"account_id":self.state.account,"epoch":self.state.epoch,"journal_rows":count,"min_seq":min,"max_seq":max,"consumers":consumers,"last_ingest":last,"shards":self.statuses,"state_db_bytes":size}],"meta":self.meta(),"next_cursor":null}),
        )
    }
}
fn envelope(data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"data":[data],"meta":Meta::default(),"next_cursor":null})
}

#[derive(Serialize, Deserialize, schemars::JsonSchema)]
pub struct ConsumerStatus {
    pub name: String,
    pub acked_seq: i64,
    pub lag: i64,
}
#[derive(Serialize, Deserialize, schemars::JsonSchema)]
pub struct SyncStatus {
    pub account_id: String,
    pub epoch: String,
    pub journal_rows: i64,
    pub min_seq: Option<i64>,
    pub max_seq: Option<i64>,
    pub consumers: Vec<ConsumerStatus>,
    pub last_ingest: Option<i64>,
    pub shards: BTreeMap<String, String>,
    pub state_db_bytes: u64,
}
#[derive(Serialize, Deserialize, schemars::JsonSchema)]
pub struct AckResult {
    pub consumer: String,
    pub acked_seq: i64,
}
#[derive(Serialize, Deserialize, schemars::JsonSchema)]
pub struct ResetResult {
    pub reset: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn setup() -> (crate::testutil::Fixture, DbCache, Sync) {
        let f = crate::testutil::Fixture::new();
        std::fs::create_dir(f.root.join("message")).unwrap();
        // Move the live WAL database as a unit before opening the test reader.
        drop(f.writer.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)"));
        // Use a separate connection in message/; the fixture's original remains synthetic.
        let path = f.root.join("message/message_0.db");
        std::fs::copy(f.root.join("message_0.db"), &path).unwrap();
        let db = DbCache::new(
            f.root.clone(),
            HashMap::from([("message/message_0.db".into(), crate::testutil::KEY.into())]),
        )
        .await
        .unwrap();
        let state = State::open(&f.root.join("state.db"), "synthetic").unwrap();
        let mut sync = Sync::new(state);
        sync.poll(&db).await.unwrap();
        assert_eq!(
            std::fs::metadata(f.root.join("state.db-wal"))
                .unwrap()
                .len(),
            0
        );
        (f, db, sync)
    }
    fn writer(f: &crate::testutil::Fixture) -> rusqlite::Connection {
        let c = rusqlite::Connection::open(f.root.join("message/message_0.db")).unwrap();
        c.execute_batch(&format!(
            "PRAGMA key=\"x'{}'\"; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;",
            crate::testutil::KEY
        ))
        .unwrap();
        c
    }
    fn insert(c: &rusqlite::Connection, n: i64) {
        for i in 0..n {
            c.execute("INSERT INTO Msg_synthetic(server_id,sort_seq,create_time,local_type,message_content) VALUES (?1,1,1,1,'UNIQUE_SYNTHETIC_BODY_MARKER')",[i+1]).unwrap();
        }
    }
    fn count(s: &Sync) -> i64 {
        s.state
            .conn
            .query_row("SELECT count(*) FROM journal", [], |r| r.get(0))
            .unwrap()
    }
    #[tokio::test]
    async fn large_write_and_backfill_truncate_wal() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        insert(&w, 5001);
        s.poll(&db).await.unwrap();
        assert_eq!(
            std::fs::metadata(f.root.join("state.db-wal"))
                .unwrap()
                .len(),
            0
        );
        s.baseline(&db, Some(100000)).await.unwrap();
        assert_eq!(count(&s), 5001);
        assert_eq!(
            std::fs::metadata(f.root.join("state.db-wal"))
                .unwrap()
                .len(),
            0
        );
        let before = snapshot(&f.root);
        s.poll(&db).await.unwrap();
        assert_eq!(snapshot(&f.root), before);
    }
    #[tokio::test]
    async fn batch_late_wal_checkpoint_crash_restart_and_idle() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        insert(&w, 200);
        s.fail_before_hw = true;
        assert!(s.poll(&db).await.is_err());
        assert_eq!(count(&s), 0);
        assert_eq!(
            s.state
                .high_water("message/message_0.db", "Msg_synthetic")
                .unwrap(),
            None
        );
        drop(s);
        let mut s = Sync::new(State::open(&f.root.join("state.db"), "synthetic").unwrap());
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 200);
        w.execute("INSERT INTO Msg_synthetic(server_id,sort_seq,create_time,local_type) VALUES (201,0,0,1)",[]).unwrap();
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 201);
        w.execute_batch("PRAGMA wal_checkpoint(PASSIVE)").unwrap();
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 201);
        let before = snapshot(&f.root);
        for _ in 0..50 {
            s.poll(&db).await.unwrap();
        }
        assert_eq!(snapshot(&f.root), before);
        for p in [f.root.join("state.db"), f.root.join("state.db-wal")] {
            let bytes = std::fs::read(p).unwrap();
            assert!(!bytes
                .windows(b"UNIQUE_SYNTHETIC_BODY_MARKER".len())
                .any(|w| w == b"UNIQUE_SYNTHETIC_BODY_MARKER"));
        }
        let distinct: i64 = s
            .state
            .conn
            .query_row(
                "SELECT count(*) FROM (SELECT DISTINCT src_table_id,local_id FROM journal)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(distinct, 201);
        let ids: Vec<i64> = s
            .state
            .conn
            .prepare("SELECT local_id FROM journal WHERE event=0 ORDER BY local_id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(ids, (1..=201).collect::<Vec<_>>());
    }
    #[tokio::test]
    async fn writes_only_changed_table_tail_and_high_water() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        w.execute_batch("CREATE TABLE Msg_other(local_id INTEGER PRIMARY KEY AUTOINCREMENT,server_id INTEGER,create_time INTEGER,sort_seq INTEGER,local_type INTEGER); INSERT INTO Msg_other VALUES(1,1,1,1,1);").unwrap();
        s.poll(&db).await.unwrap();
        s.state.conn.execute_batch("UPDATE table_hw SET updated_at=-1 WHERE src_table_id IN (SELECT id FROM src_table WHERE tbl='Msg_other'); CREATE TEMP TRIGGER unchanged_tail BEFORE DELETE ON tail WHEN OLD.src_table_id IN (SELECT id FROM src_table WHERE tbl='Msg_other') BEGIN SELECT RAISE(ABORT,'unchanged tail must not be written'); END;").unwrap();
        insert(&w, 1);
        s.poll(&db).await.unwrap();
        assert_eq!(
            s.state
                .conn
                .query_row(
                    "SELECT updated_at FROM table_hw WHERE src_table_id IN (SELECT id FROM src_table WHERE tbl='Msg_other')",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            -1
        );
        assert_eq!(count(&s), 2);
    }
    fn snapshot(
        root: &std::path::Path,
    ) -> BTreeMap<std::path::PathBuf, (u64, std::time::SystemTime)> {
        let mut out = BTreeMap::new();
        for e in std::fs::read_dir(root).unwrap() {
            let p = e.unwrap().path();
            let m = p.metadata().unwrap();
            if m.is_dir() {
                out.extend(snapshot(&p));
            } else {
                out.insert(p, (m.len(), m.modified().unwrap()));
            }
        }
        out
    }
    #[tokio::test]
    async fn business_failure_is_status_error_but_one_nonblocking_pull_notice() {
        let (f, db, mut s) = setup().await;
        std::fs::write(
            f.root.join("message/biz_message_1.db"),
            b"synthetic encrypted db",
        )
        .unwrap();
        s.poll(&db).await.unwrap();
        assert_eq!(s.status().unwrap()["meta"]["complete"], false);
        let cursor = s.cursor(s.state.head().unwrap()).unwrap();
        let page = s
            .pull(&db, &names(), None, Some(&cursor), 10)
            .await
            .unwrap();
        assert!(page.meta.complete);
        assert_eq!(page.meta.warnings.len(), 1);
        assert_eq!(page.meta.warnings[0].code, "official_accounts_not_synced");
        s.statuses
            .insert("message/message_9.db".into(), "missing_key".into());
        let page = s
            .pull(&db, &names(), None, Some(&cursor), 10)
            .await
            .unwrap();
        assert!(!page.meta.complete);
    }

    #[tokio::test]
    async fn revoke_once_restart_new_table_shard_reset_and_missing_key() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        insert(&w, 2);
        s.poll(&db).await.unwrap();
        w.execute(
            "UPDATE Msg_synthetic SET local_type=10000 WHERE local_id=1",
            [],
        )
        .unwrap();
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 3);
        drop(s);
        let mut s = Sync::new(State::open(&f.root.join("state.db"), "synthetic").unwrap());
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 3);
        w.execute_batch("CREATE TABLE Msg_new(local_id INTEGER PRIMARY KEY AUTOINCREMENT,server_id INTEGER,create_time INTEGER,sort_seq INTEGER,local_type INTEGER); INSERT INTO Msg_new VALUES(1,3,1,1,1);").unwrap();
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 4);
        w.execute_batch("DELETE FROM Msg_synthetic; UPDATE sqlite_sequence SET seq=0 WHERE name='Msg_synthetic';").unwrap();
        s.poll(&db).await.unwrap();
        assert!(s.meta().warnings.iter().any(|w| w.code == "table_reset"));
        w.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        std::fs::copy(
            f.root.join("message/message_0.db"),
            f.root.join("message/message_3.db"),
        )
        .unwrap();
        std::fs::copy(
            f.root.join("message/message_0.db"),
            f.root.join("message/biz_message_1.db"),
        )
        .unwrap();
        db.replace_keys(HashMap::from([
            ("message/message_0.db".into(), crate::testutil::KEY.into()),
            ("message/message_3.db".into(), crate::testutil::KEY.into()),
        ]))
        .await;
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 5);
        assert!(!s.meta().complete);
        assert_eq!(s.statuses["message/biz_message_1.db"], "missing_key");
        db.replace_keys(HashMap::from([
            ("message/message_0.db".into(), crate::testutil::KEY.into()),
            ("message/message_3.db".into(), crate::testutil::KEY.into()),
            (
                "message/biz_message_1.db".into(),
                crate::testutil::KEY.into(),
            ),
        ]))
        .await;
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 6);
    }
    fn names() -> crate::query::Names {
        crate::query::Names {
            aliases: HashMap::new(),
            map: HashMap::new(),
            md5_to_uname: HashMap::new(),
            msg_db_keys: vec![],
            biz_msg_db_keys: vec![],
            verify_flags: HashMap::new(),
        }
    }
    #[tokio::test]
    async fn auto_ack_keeps_unread_events_and_advances_past_deleted_source_rows() {
        use crate::testutil::KEY;
        let (fixture, db, mut sync) = setup().await;
        let first_shard = "message/message_0.db";
        let second_shard = "message/message_1.db";
        std::fs::copy(
            fixture.root.join("message_0.db"),
            fixture.root.join(second_shard),
        )
        .unwrap();
        let first = writer(&fixture);
        let second = rusqlite::Connection::open(fixture.root.join(second_shard)).unwrap();
        second
            .execute_batch(&format!("PRAGMA key=\"x'{KEY}'\";"))
            .unwrap();
        let hash = format!("{:x}", md5::compute("synthetic_chat"));
        let table = format!("Msg_{hash}");
        let mut names = names();
        names.md5_to_uname.insert(hash, "synthetic_chat".into());
        let keys = HashMap::from([
            (first_shard.into(), KEY.into()),
            (second_shard.into(), KEY.into()),
        ]);
        db.replace_keys(keys.clone()).await;
        let consumer = "__watch__";
        sync.pull_for_auto_ack(&db, &names, consumer, 10)
            .await
            .unwrap();
        for (writer, time) in [(&first, 10), (&second, 20), (&first, 30)] {
            if time != 30 {
                writer.execute_batch(&format!("ALTER TABLE Msg_synthetic RENAME TO {table}; CREATE TABLE Name2Id(user_name TEXT); INSERT INTO Name2Id VALUES ('synthetic_sender');")).unwrap();
            }
            writer.execute(
                &format!("INSERT INTO {table}(server_id, sort_seq, create_time, local_type, real_sender_id, message_content) VALUES (?1,?1,?1,1,1,'synthetic text')"),
                [time],
            ).unwrap();
        }
        sync.poll(&db).await.unwrap();
        db.replace_keys(HashMap::from([(first_shard.into(), KEY.into())]))
            .await;
        sync.poll(&db).await.unwrap();

        let page = sync
            .pull_for_auto_ack(&db, &names, consumer, 10)
            .await
            .unwrap();
        assert_eq!(page.data.len(), 3);
        assert!(page.data[0].message.is_some());
        assert!(page.data[1].message.is_none());
        assert!(page.data[2].message.is_some());
        assert!(sync
            .page_cursors(&page)
            .unwrap()
            .iter()
            .all(|c| Some(c) == page.next_cursor.as_ref()));
        assert_eq!(
            sync.decode(page.next_cursor.as_deref().unwrap()).unwrap(),
            page.data[0].seq
        );
        assert!(page
            .meta
            .warnings
            .iter()
            .any(|w| w.code == "auto_ack_deferred"));
        sync.ack(consumer, page.next_cursor.as_deref().unwrap())
            .unwrap();
        let retry = sync
            .pull_for_auto_ack(&db, &names, consumer, 10)
            .await
            .unwrap();
        assert_eq!(
            retry.data.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [page.data[1].seq, page.data[2].seq]
        );
        let manual = sync
            .pull(&db, &names, Some(consumer), None, 10)
            .await
            .unwrap();
        assert_eq!(
            sync.decode(manual.next_cursor.as_deref().unwrap()).unwrap(),
            page.data[2].seq
        );

        first
            .execute(&format!("DELETE FROM {table} WHERE create_time=30"), [])
            .unwrap();
        db.replace_keys(keys).await;
        sync.poll(&db).await.unwrap();
        let retry = sync
            .pull_for_auto_ack(&db, &names, consumer, 10)
            .await
            .unwrap();
        assert_eq!(retry.data.len(), 2);
        assert!(retry.data[0].message.is_some());
        assert!(retry.data[1].message.is_none());
        assert!(retry
            .meta
            .warnings
            .iter()
            .any(|w| w.code == "message_missing"
                && w.source.as_deref() == Some(&retry.data[1].key.to_string())));
        assert_eq!(
            sync.decode(retry.next_cursor.as_deref().unwrap()).unwrap(),
            page.data[2].seq
        );
        sync.ack(consumer, retry.next_cursor.as_deref().unwrap())
            .unwrap();
        assert!(sync
            .pull_for_auto_ack(&db, &names, consumer, 10)
            .await
            .unwrap()
            .data
            .is_empty());

        first
            .execute(
                &format!("UPDATE {table} SET local_type=10000 WHERE create_time=10"),
                [],
            )
            .unwrap();
        sync.poll(&db).await.unwrap();
        let revoked = sync
            .pull_for_auto_ack(&db, &names, consumer, 10)
            .await
            .unwrap();
        assert_eq!(revoked.data.len(), 1);
        assert_eq!(revoked.data[0].event, "revoked");
        assert_eq!(
            sync.decode(revoked.next_cursor.as_deref().unwrap())
                .unwrap(),
            revoked.data[0].seq
        );
    }

    #[tokio::test]
    async fn new_messages_inherit_once_and_retry_independently() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        let n = names();
        let old = "__new_messages__";
        s.pull(&db, &n, Some(old), None, 10).await.unwrap();
        insert(&w, 3);
        s.poll(&db).await.unwrap();
        let cursor = s
            .pull(&db, &n, Some(old), None, 1)
            .await
            .unwrap()
            .next_cursor
            .unwrap();
        s.ack(old, &cursor).unwrap();
        for name in [CLI_NEW, CLI_NEW, MCP_NEW] {
            let page = s.pull_for_auto_ack(&db, &n, name, 10).await.unwrap();
            assert_eq!(page.data.len(), 2);
            assert_eq!(page.data[0].seq, s.decode(&cursor).unwrap() + 1);
        }
        let end = s.cursor(s.state.head().unwrap()).unwrap();
        s.ack(CLI_NEW, &end).unwrap();
        s.ack(old, &end).unwrap();
        assert!(s
            .pull_for_auto_ack(&db, &n, CLI_NEW, 10)
            .await
            .unwrap()
            .data
            .is_empty());
        assert_eq!(
            s.pull_for_auto_ack(&db, &n, MCP_NEW, 10)
                .await
                .unwrap()
                .data
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn consumer_retry_ack_stateless_expiration_epoch_and_account() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        let n = names();
        let first = s.pull(&db, &n, Some("agent"), None, 100).await.unwrap();
        assert!(first.data.is_empty());
        assert_eq!(first.meta.context.unwrap()["consumer_created"], true);
        let zero = first.next_cursor.unwrap();
        insert(&w, 3);
        s.poll(&db).await.unwrap();
        let a = s.pull(&db, &n, Some("agent"), None, 2).await.unwrap();
        let b = s.pull(&db, &n, Some("agent"), None, 2).await.unwrap();
        assert_eq!(
            a.data.iter().map(|r| r.seq).collect::<Vec<_>>(),
            b.data.iter().map(|r| r.seq).collect::<Vec<_>>()
        );
        assert_eq!(a.data.len(), 2);
        assert!(!a.meta.complete); // Synthetic non-md5 table cannot be decoded, but keys remain present.
        s.ack("agent", a.next_cursor.as_deref().unwrap()).unwrap();
        assert_eq!(
            crate::Error::from_anyhow(&s.ack("agent", &zero).unwrap_err()).code,
            "invalid_cursor"
        );
        let a = s.pull(&db, &n, Some("agent"), None, 100).await.unwrap();
        assert_eq!(a.data.len(), 1);
        s.ack("agent", a.next_cursor.as_deref().unwrap()).unwrap();
        assert!(s
            .pull(&db, &n, Some("agent"), None, 100)
            .await
            .unwrap()
            .data
            .is_empty());
        let head = s.cursor(s.state.head().unwrap()).unwrap();
        let before = snapshot(&f.root);
        assert_eq!(
            s.pull(&db, &n, None, Some(&zero), 100)
                .await
                .unwrap()
                .data
                .len(),
            3
        );
        assert_eq!(snapshot(&f.root), before);
        assert!(s
            .pull(&db, &n, Some("new_agent"), None, 100)
            .await
            .unwrap()
            .data
            .is_empty());
        s.journal_limit = 2;
        insert(&w, 5);
        s.poll(&db).await.unwrap();
        let err = s.pull(&db, &n, Some("agent"), None, 100).await.unwrap_err();
        assert_eq!(crate::Error::from_anyhow(&err).code, "cursor_expired");
        assert_eq!(
            crate::Error::from_anyhow(&s.pull(&db, &n, None, Some(&head), 100).await.unwrap_err())
                .code,
            "cursor_expired"
        );
        s.reset(Some("agent"), false, false).unwrap();
        assert!(s
            .pull(&db, &n, Some("agent"), None, 100)
            .await
            .unwrap()
            .data
            .is_empty());
        assert_eq!(
            crate::Error::from_anyhow(&s.ack("agent", &s.cursor(999999).unwrap()).unwrap_err())
                .code,
            "invalid_cursor"
        );
        let old = s.cursor(s.state.head().unwrap()).unwrap();
        s.reset(None, false, true).unwrap();
        s.poll(&db).await.unwrap();
        assert_eq!(
            crate::Error::from_anyhow(&s.pull(&db, &n, None, Some(&old), 100).await.unwrap_err())
                .code,
            "invalid_cursor"
        );
        assert_eq!(count(&s), 0);
        let foreign = Sync::new(State::open(&f.root.join("other.db"), "other").unwrap())
            .cursor(0)
            .unwrap();
        assert_eq!(
            crate::Error::from_anyhow(
                &s.pull(&db, &n, None, Some(&foreign), 100)
                    .await
                    .unwrap_err()
            )
            .code,
            "invalid_cursor"
        );
    }
    #[tokio::test]
    async fn keyed_message_body_missing_row_and_backfill() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        let table = format!("Msg_{:x}", md5::compute("synthetic_chat"));
        w.execute_batch(&format!("ALTER TABLE Msg_synthetic RENAME TO {table}; INSERT INTO {table}(server_id,sort_seq,create_time,local_type,real_sender_id,message_content) VALUES(1,1,{},1,1,'synthetic text');",chrono::Utc::now().timestamp())).unwrap();
        let zero = s.cursor(0).unwrap();
        s.poll(&db).await.unwrap();
        let n = names();
        let a = s.pull(&db, &n, None, Some(&zero), 100).await.unwrap();
        assert_eq!(a.data.len(), 1);
        assert!(a.data[0].message.is_some());
        assert!(a.data[0].message.as_ref().unwrap().chat.username.is_empty());
        assert!(a.meta.warnings.iter().any(|w| w.code == "chat_unknown"));
        assert!(a.meta.warnings.iter().any(|w| w.code == "sender_unknown"));
        w.execute(&format!("UPDATE {table} SET local_type=10000,message_content='synthetic recalled a message'"),[]).unwrap();
        w.execute_batch("CREATE TABLE Name2Id(user_name TEXT)")
            .unwrap();
        let mut n = n;
        n.md5_to_uname.insert(
            format!("{:x}", md5::compute("synthetic_chat")),
            "synthetic_chat".into(),
        );
        s.statuses
            .insert("message/biz_message_4.db".into(), "missing_key".into());
        let private = s.pull(&db, &n, None, Some(&zero), 1).await.unwrap();
        assert_eq!(private.data.len(), 1);
        assert!(private.meta.complete);
        assert_eq!(private.meta.warnings.len(), 1);
        n.verify_flags.insert("synthetic_chat".into(), 8);
        let official = s.pull(&db, &n, None, Some(&zero), 1).await.unwrap();
        assert!(!official.meta.complete);
        assert!(official
            .meta
            .warnings
            .iter()
            .any(|w| w.source.as_deref() == Some("message/biz_message_4.db")));
        n.verify_flags.clear();
        s.statuses.remove("message/biz_message_4.db");
        // Live revocation is visible even before ingest detects it.
        let a = s.pull(&db, &n, None, Some(&zero), 1).await.unwrap();
        assert!(a.data[0].revoked);
        assert!(a.meta.complete);
        assert!(!a.meta.warnings.iter().any(|w| w.code == "sender_unknown"));
        s.poll(&db).await.unwrap();
        // Matching revocation is outside this page; it still marks the original event.
        let a = s.pull(&db, &n, None, Some(&zero), 1).await.unwrap();
        assert!(a.data[0].revoked);
        w.execute(
            &format!(
                "UPDATE {table} SET local_type=10000,message_content='synthetic system notice'"
            ),
            [],
        )
        .unwrap();
        let a = s.pull(&db, &n, None, Some(&zero), 1).await.unwrap();
        assert!(a.data[0].revoked);
        assert!(a.meta.complete);
        assert!(!a.meta.warnings.iter().any(|w| w.code == "sender_unknown"));
        w.execute(&format!("DELETE FROM {table}"), []).unwrap();
        let a = s.pull(&db, &n, None, Some(&zero), 1).await.unwrap();
        assert!(a.data[0].revoked);
        let a = s.pull(&db, &n, None, Some(&zero), 100).await.unwrap();
        assert!(a.data[0].message.is_none());
        assert!(a.meta.warnings.iter().any(|w| w.code == "message_missing"));
        w.execute(&format!("INSERT INTO {table}(server_id,sort_seq,create_time,local_type,real_sender_id,message_content) VALUES(2,2,{},1,1,'synthetic text')",chrono::Utc::now().timestamp()),[]).unwrap();
        s.baseline(&db, None).await.unwrap();
        assert_eq!(count(&s), 0);
        s.baseline(&db, Some(1)).await.unwrap();
        assert_eq!(count(&s), 1);
    }
    #[tokio::test]
    async fn legacy_snapshots_import_boundary_second_and_delete_files() {
        let (f, db, s) = setup().await;
        drop(s);
        let w = writer(&f);
        let table = format!("Msg_{:x}", md5::compute("synthetic_chat"));
        w.execute_batch(&format!("ALTER TABLE Msg_synthetic RENAME TO {table}; INSERT INTO {table}(server_id,sort_seq,create_time,local_type,real_sender_id) VALUES(1,1,100,1,1),(2,2,101,1,1),(3,3,99,1,1);" )).unwrap();
        // Simulate an installation with only pre-M3 JSON state.
        std::fs::remove_file(f.root.join("state.db")).unwrap();
        for file in ["last_check.json", "watch_state.json"] {
            std::fs::write(f.root.join(file), br#"{"sessions":{"synthetic_chat":100}}"#).unwrap();
        }
        std::fs::write(f.root.join("shard-meta.json"), b"{}").unwrap();
        let mut s = Sync::new(State::open(&f.root.join("state.db"), "synthetic").unwrap());
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 2);
        for file in ["last_check.json", "watch_state.json", "shard-meta.json"] {
            assert!(!f.root.join(file).exists());
        }
        let a = s
            .pull(&db, &names(), Some("__new_messages__"), None, 100)
            .await
            .unwrap();
        assert_eq!(a.data.len(), 2);
    }
    #[tokio::test]
    async fn rebuild_rejects_empty_and_incomplete_shard_sets_after_restart() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        insert(&w, 1);
        s.poll(&db).await.unwrap();
        s.reset(Some("stable"), false, false).unwrap();
        let cursor = s.cursor(1).unwrap();
        drop(w);
        drop(db);
        drop(s);

        let mut s = Sync::new(State::open(&f.root.join("state.db"), "synthetic").unwrap());
        let dir = f.root.join("message");
        std::fs::rename(dir.join("message_0.db"), f.root.join("parked.db")).unwrap();
        let db = DbCache::new(
            f.root.clone(),
            HashMap::from([("message/message_1.db".into(), crate::testutil::KEY.into())]),
        )
        .await
        .unwrap();
        for other_shard in [false, true] {
            if other_shard {
                std::fs::copy(f.root.join("message_0.db"), dir.join("message_1.db")).unwrap();
            }
            assert!(s.baseline(&db, None).await.is_err());
            assert_eq!(s.decode(&cursor).unwrap(), 1);
            assert_eq!(count(&s), 1);
            assert_eq!(s.consumer_seq("stable").unwrap(), Some(1));
        }
    }

    #[tokio::test]
    async fn rebuild_rejects_a_readable_shard_with_a_broken_table() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        insert(&w, 1);
        s.poll(&db).await.unwrap();
        let old = s.cursor(1).unwrap();
        w.execute_batch(
            "CREATE TABLE Msg_incomplete(local_id INTEGER PRIMARY KEY AUTOINCREMENT);
                         INSERT INTO Msg_incomplete DEFAULT VALUES;",
        )
        .unwrap();
        assert!(s.baseline(&db, Some(100000)).await.is_err());
        assert_eq!(s.decode(&old).unwrap(), 1);
        assert_eq!(count(&s), 1);
        w.execute_batch("DROP TABLE Msg_incomplete").unwrap();
        insert(&w, 1);
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 2);
    }

    #[tokio::test]
    async fn rebuild_rolls_back_epoch_consumers_and_high_water_on_failure() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        insert(&w, 1);
        s.poll(&db).await.unwrap();
        s.reset(Some("stable"), false, false).unwrap();
        let cursor = s.cursor(1).unwrap();
        let stamps = s.stamps.clone();
        insert(&w, 1);
        s.fail_before_hw = true;
        assert!(s.baseline(&db, Some(100000)).await.is_err());
        assert_eq!(s.stamps, stamps);
        assert_eq!(s.decode(&cursor).unwrap(), 1);
        drop(s);

        let mut s = Sync::new(State::open(&f.root.join("state.db"), "synthetic").unwrap());
        assert_eq!(s.decode(&cursor).unwrap(), 1);
        assert_eq!(count(&s), 1);
        assert_eq!(s.consumer_seq("stable").unwrap(), Some(1));
        assert_eq!(
            s.state
                .high_water("message/message_0.db", "Msg_synthetic")
                .unwrap(),
            Some(1)
        );
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 2);
        s.baseline(&db, Some(100000)).await.unwrap();
        assert!(s.decode(&cursor).is_err());
        assert_eq!(s.consumer_seq("stable").unwrap(), None);
        assert_eq!(count(&s), 2);
        insert(&w, 1);
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 3);
    }

    #[tokio::test]
    async fn rebuild_reports_checkpoint_contention_after_commit() {
        let (f, db, mut s) = setup().await;
        let w = writer(&f);
        insert(&w, 1);
        s.poll(&db).await.unwrap();
        let cursor = s.cursor(1).unwrap();
        let reader = rusqlite::Connection::open(f.root.join("state.db")).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM journal;")
            .unwrap();
        s.state
            .conn
            .busy_timeout(std::time::Duration::ZERO)
            .unwrap();
        s.baseline(&db, None).await.unwrap();
        assert!(s.decode(&cursor).is_err());
        assert_eq!(count(&s), 0);
        let meta = s.meta();
        assert!(!meta.complete);
        assert!(meta.warnings.iter().any(|w| w.code == "checkpoint_failed"));
        reader.execute_batch("ROLLBACK").unwrap();
        s.state.checkpoint().unwrap();
        s.poll(&db).await.unwrap();
        assert!(s.meta().complete);
        assert_eq!(count(&s), 0);
    }

    #[tokio::test]
    async fn baseline_preserves_existing_state_when_source_unreadable() {
        let (f, db, mut s) = setup().await;
        s.poll(&db).await.unwrap();
        let w = writer(&f);
        w.execute(
            "INSERT INTO Msg_synthetic(server_id,sort_seq,create_time,local_type,real_sender_id) VALUES(1,1,100,1,1)",
            [],
        )
        .unwrap();
        s.poll(&db).await.unwrap();
        assert_eq!(count(&s), 1);
        let epoch_before = s.state.epoch.clone();
        // Remove keys so shard opening fails; baseline must abort before reset_all.
        db.replace_keys(HashMap::new()).await;
        assert!(s.baseline(&db, None).await.is_err());
        assert_eq!(s.state.epoch, epoch_before);
        assert_eq!(count(&s), 1);
    }
}
