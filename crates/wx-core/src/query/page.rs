use super::*;
use crate::model::{self, ListResponse, Message, Meta as ResponseMeta};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct SortKey(pub i64, pub i64, pub String, pub i64, pub String);
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    version: u8,
    direction: String,
    scope: String,
    key: SortKey,
}
fn invalid_cursor() -> crate::Error {
    crate::Error::new("invalid_cursor", "游标无效或与当前查询不匹配")
}
fn decode_cursor(s: &str, scope: &str) -> Result<SortKey> {
    if s.len() > 4096 {
        return Err(invalid_cursor().into());
    }
    let bytes = URL_SAFE_NO_PAD.decode(s).map_err(|_| invalid_cursor())?;
    let c: Cursor = serde_json::from_slice(&bytes).map_err(|_| invalid_cursor())?;
    if c.version != 1 || c.direction != "older" || c.scope != scope {
        return Err(invalid_cursor().into());
    }
    Ok(c.key)
}
fn encode_cursor(key: SortKey, scope: String) -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&Cursor {
        version: 1,
        direction: "older".into(),
        scope,
        key,
    })?))
}
fn sort_key(m: &Message) -> SortKey {
    SortKey(
        m.create_time,
        m.sort_seq,
        m.key.shard.clone(),
        m.key.local_id,
        m.key.table.clone(),
    )
}
pub(crate) fn chat_ref(username: &str, names: &Names) -> model::ChatRef {
    model::ChatRef {
        username: username.into(),
        display_name: names.display(username),
        kind: match chat_type_of(username, names) {
            "group" => model::ChatKind::Group,
            "official_account" => model::ChatKind::Official,
            "folded" => model::ChatKind::Folded,
            _ => model::ChatKind::Private,
        },
    }
}
#[derive(Default)]
pub struct PageOptions<'a> {
    pub global_scope: bool,
    pub limit: usize,
    pub offset: usize,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub msg_type: Option<i64>,
    pub cursor: Option<&'a str>,
}

pub async fn messages_page(
    db: &DbCache,
    names: &Names,
    chats: Option<Vec<String>>,
    keyword: Option<&str>,
    opts: PageOptions<'_>,
) -> Result<ListResponse<Message>> {
    messages_page_with_cursors(db, names, chats, keyword, opts, None).await
}

/// Optional boundaries for MCP byte-budget pagination, including the final page.
pub async fn messages_page_with_cursors(
    db: &DbCache,
    names: &Names,
    chats: Option<Vec<String>>,
    keyword: Option<&str>,
    opts: PageOptions<'_>,
    boundaries: Option<&mut Vec<String>>,
) -> Result<ListResponse<Message>> {
    let (response, warnings) = observe::capture(messages_page_inner(
        db, names, chats, keyword, opts, boundaries,
    ))
    .await;
    let mut response = response?;
    for warning in warnings {
        response.meta.complete &= observe::is_informational(&warning.code);
        response.meta.warnings.push(warning);
    }
    Ok(response)
}
async fn messages_page_inner(
    db: &DbCache,
    names: &Names,
    chats: Option<Vec<String>>,
    keyword: Option<&str>,
    opts: PageOptions<'_>,
    boundaries: Option<&mut Vec<String>>,
) -> Result<ListResponse<Message>> {
    if opts.limit == 0 || opts.limit > 10000 {
        return Err(crate::Error::new("invalid_argument", "limit 必须在 1 到 10000 之间").into());
    }
    if opts.offset > 0 && opts.cursor.is_some() {
        return Err(crate::Error::new("invalid_argument", "不能同时使用 offset 和 cursor").into());
    }
    let chats_were_specified = chats.is_some();
    let mut usernames = Vec::new();
    if let Some(chats) = chats {
        for chat in chats {
            let u = resolve_username(db, &chat, names)
                .await?
                .ok_or_else(|| crate::Error::new("chat_not_found", "找不到会话"))?;
            if !usernames.contains(&u) {
                usernames.push(u);
            }
        }
    }
    if usernames.is_empty() && chats_were_specified {
        let mut meta = ResponseMeta::default();
        for rel in message_shards(db, names).await {
            if let Err(e) = db.open_query_conn(&rel).await {
                let e = crate::Error::from_anyhow(&e);
                meta.warn(&e.code, Some(rel), &e.message);
            }
        }
        return Ok(ListResponse {
            data: vec![],
            meta,
            next_cursor: None,
        });
    }
    let official_scope = (chats_were_specified && !opts.global_scope).then(|| {
        usernames
            .iter()
            .any(|u| chat_type_of(u, names) == "official_account")
    });
    usernames.sort();
    let scope = format!(
        "{:x}",
        md5::compute(serde_json::to_vec(&(
            db.db_dir(),
            &usernames,
            keyword,
            opts.since,
            opts.until,
            opts.msg_type
        ))?)
    );
    let cursor = opts.cursor.map(|s| decode_cursor(s, &scope)).transpose()?;
    let mut meta = ResponseMeta::default();
    if std::fs::read_dir(db.db_dir().join("message")).is_err() {
        meta.warn("source_discovery_failed", None, "消息分片目录不可读");
    }
    for source in current_unknown_shards(db, names)
        .into_iter()
        .filter(|s| crate::meta::shard_relevant(s, official_scope))
    {
        meta.warn(
            "missing_key",
            Some(source),
            "新分片缺少密钥，请重新提取密钥",
        );
    }
    let mut messages = Vec::new();
    let cap = opts.offset.saturating_add(opts.limit).saturating_add(1);
    let matcher = keyword.map(SearchMatcher::new);
    let target_tables: Option<Vec<(String, String)>> = if !usernames.is_empty() {
        Some(
            usernames
                .iter()
                .map(|u| (format!("Msg_{:x}", md5::compute(u.as_bytes())), u.clone()))
                .collect(),
        )
    } else {
        None
    };

    let shards: Vec<String> = message_shards(db, names)
        .await
        .into_iter()
        .filter(|s| crate::meta::shard_relevant(s, official_scope))
        .collect();

    // Open shard connections up front so missing-key diagnostics stay deterministic.
    let mut open_shards = Vec::with_capacity(shards.len());
    for rel in shards {
        match db.open_query_conn(&rel).await {
            Ok(Some((c, _))) => {
                meta.sources.insert(rel.clone(), "online".into());
                open_shards.push((rel, c));
            }
            Ok(None) => {
                meta.warn("missing_key", Some(rel), "分片不可用");
            }
            Err(e) => {
                let e = crate::Error::from_anyhow(&e);
                meta.warn(&e.code, Some(rel), &e.message);
            }
        }
    }

    // Dynamic Top-K create_time floor shared across all shards/tables: once we hold `cap`
    // candidate messages, older rows cannot enter the top `cap` page and are pruned in SQL.
    let min_ts = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(
        opts.since.unwrap_or(i64::MIN),
    ));

    if open_shards.len() > 1 && usernames.is_empty() {
        // Parallel multi-shard execution on blocking pool for global timeline & search.
        let names_cloned = std::sync::Arc::new(names.clone());
        let matcher_arc = matcher.map(std::sync::Arc::new);
        let cursor_arc = cursor.clone().map(std::sync::Arc::new);
        let until_opt = opts.until;
        let msg_type_opt = opts.msg_type;
        let since_opt = opts.since;

        let mut handles = Vec::with_capacity(open_shards.len());
        for (rel, conn) in open_shards {
            let names_ref = std::sync::Arc::clone(&names_cloned);
            let matcher_ref = matcher_arc.clone();
            let cursor_ref = cursor_arc.clone();
            let min_ts_ref = std::sync::Arc::clone(&min_ts);
            handles.push(observe::spawn_blocking(
                move || -> Result<(Vec<(Message, ResponseMeta)>, Vec<(String, String)>)> {
                    scan_shard_tables(
                        &conn,
                        &rel,
                        None,
                        &names_ref,
                        matcher_ref.as_deref(),
                        since_opt,
                        until_opt,
                        msg_type_opt,
                        cursor_ref.as_deref(),
                        cap,
                        &min_ts_ref,
                    )
                },
            ));
        }
        for handle in handles {
            let (rows, failed_tables) = handle.await??;
            messages.extend(rows);
            for (shard, table) in failed_tables {
                meta.warn(
                    "table_read_failed",
                    Some(format!("{shard}:{table}")),
                    "消息表读取失败",
                );
            }
        }
    } else {
        for (rel, conn) in open_shards {
            let (rows, failed_tables) = scan_shard_tables(
                &conn,
                &rel,
                target_tables.as_deref(),
                names,
                matcher.as_ref(),
                opts.since,
                opts.until,
                opts.msg_type,
                cursor.as_ref(),
                cap,
                &min_ts,
            )?;
            messages.extend(rows);
            for (shard, table) in failed_tables {
                meta.warn(
                    "table_read_failed",
                    Some(format!("{shard}:{table}")),
                    "消息表读取失败",
                );
            }
        }
    }
    messages.sort_by_key(|(m, _)| std::cmp::Reverse(sort_key(m)));
    let mut data: Vec<_> = messages
        .into_iter()
        .skip(opts.offset)
        .take(opts.limit + 1)
        .collect();
    let more = data.len() > opts.limit;
    data.truncate(opts.limit);
    let mut data: Vec<_> = data
        .into_iter()
        .map(|(message, diagnostics)| {
            meta.complete &= diagnostics.complete;
            meta.warnings.extend(diagnostics.warnings);
            message
        })
        .collect();
    if let Some(out) = boundaries {
        for message in &data {
            out.push(encode_cursor(sort_key(message), scope.clone())?);
        }
    }
    let next_cursor = if more {
        data.last()
            .map(|m| encode_cursor(sort_key(m), scope))
            .transpose()?
    } else {
        None
    };
    let group_rooms: Vec<String> = data
        .iter()
        .filter(|m| matches!(m.chat.kind, model::ChatKind::Group))
        .map(|m| m.chat.username.clone())
        .collect();
    let nickname_cache = if group_rooms.is_empty() {
        HashMap::new()
    } else {
        match load_group_nicknames_batch(db, group_rooms).await {
            Ok(map) => map,
            Err(_) => {
                meta.warn("member_names_unavailable", None, "群昵称不可读");
                HashMap::new()
            }
        }
    };
    for m in &mut data {
        if matches!(m.chat.kind, model::ChatKind::Group) {
            if let Some(nick) = nickname_cache
                .get(&m.chat.username)
                .and_then(|map| map.get(&m.sender.username))
            {
                m.sender.display_name = nick.clone();
            }
            let sender = &m.sender.username;
            if !sender.is_empty() {
                m.is_self = db
                    .db_dir()
                    .ancestors()
                    .filter_map(|p| p.file_name())
                    .filter_map(|s| s.to_str())
                    .any(|s| {
                        s == sender
                            || s.strip_prefix(sender)
                                .is_some_and(|suffix| suffix.starts_with('_'))
                    });
            }
        }
        if m.voice.is_some() {
            let available = voice_available(db, m.server_id, &mut meta).await;
            if let Some(v) = m.voice.as_mut() {
                v.available = available;
            }
            if !available {
                meta.warn(
                    "voice_not_found",
                    Some(m.key.to_string()),
                    "语音未匹配到媒体数据",
                );
            }
        }
    }
    Ok(ListResponse {
        data,
        meta,
        next_cursor,
    })
}

#[allow(clippy::too_many_arguments)]
fn scan_shard_tables(
    conn: &crate::cache::Lease,
    rel: &str,
    target_tables: Option<&[(String, String)]>,
    names: &Names,
    matcher: Option<&SearchMatcher>,
    since: Option<i64>,
    until: Option<i64>,
    msg_type: Option<i64>,
    cursor: Option<&SortKey>,
    cap: usize,
    global_min_ts: &std::sync::atomic::AtomicI64,
) -> Result<(Vec<(Message, ResponseMeta)>, Vec<(String, String)>)> {
    use std::sync::atomic::Ordering;

    let shard = std::path::Path::new(rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| crate::Error::new("internal", "分片名无效"))?
        .to_owned();
    let id2u = conn.cached_id2u(rel);
    let cached_tables = conn.cached_msg_tables()?;

    let mut shard_msgs: Vec<(Message, ResponseMeta)> = Vec::new();
    let mut failed = Vec::new();
    let mut zstd_buf = Vec::new();

    // Build `(table, username, max_ts)` iterator ordered newest-first.
    let work: Vec<(&str, String, i64)> = if let Some(targets) = target_tables {
        let mut list = Vec::with_capacity(targets.len());
        for (table, uname) in targets {
            if let Some((_, max_ts)) = cached_tables.iter().find(|(t, _)| t == table) {
                list.push((table.as_str(), uname.clone(), *max_ts));
            }
        }
        list.sort_by_key(|(_, _, ts)| std::cmp::Reverse(*ts));
        list
    } else {
        cached_tables
            .iter()
            .map(|(table, max_ts)| {
                let username = names
                    .md5_to_uname
                    .get(&table[4..])
                    .cloned()
                    .unwrap_or_default();
                (table.as_str(), username, *max_ts)
            })
            .collect()
    };

    for (table, username, table_max_ts) in work {
        if table_max_ts == i64::MIN {
            // Remaining tables are also empty (sorted descending by max_ts).
            break;
        }
        let floor = global_min_ts.load(Ordering::Relaxed);
        let eff_since = match (since, floor > i64::MIN) {
            (Some(s), true) => Some(s.max(floor)),
            (Some(s), false) => Some(s),
            (None, true) => Some(floor),
            (None, false) => None,
        };
        if let Some(s) = eff_since {
            if table_max_ts < s {
                // Tables are sorted by exact MAX(create_time) DESC; no later table can match.
                break;
            }
        }
        let opts = PageOptions {
            global_scope: false,
            limit: cap,
            offset: 0,
            since: eff_since,
            until,
            msg_type,
            cursor: None,
        };
        match read_table(
            conn,
            &shard,
            table,
            &username,
            names,
            &id2u,
            matcher,
            &opts,
            cursor,
            cap,
            None,
            Some(global_min_ts),
            &mut zstd_buf,
        ) {
            Ok(rows) => {
                if !rows.is_empty() {
                    shard_msgs.extend(rows);
                    if shard_msgs.len() >= cap {
                        // At exactly cap the last appended row need not be the oldest:
                        // batches from different tables can interleave in time.
                        shard_msgs.sort_by_key(|(m, _)| std::cmp::Reverse(sort_key(m)));
                        shard_msgs.truncate(cap);
                        if let Some((oldest_kept, _)) = shard_msgs.last() {
                            global_min_ts.fetch_max(oldest_kept.create_time, Ordering::Relaxed);
                        }
                    }
                }
            }
            Err(_) => failed.push((shard.clone(), table.to_owned())),
        }
    }
    Ok((shard_msgs, failed))
}

#[inline]
fn static_type_label(base: i64) -> Option<&'static str> {
    match base {
        3 => Some("[图片]"),
        34 => Some("[语音]"),
        43 => Some("[视频]"),
        47 => Some("[表情]"),
        48 => Some("[位置]"),
        50 => Some("[通话]"),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn read_table(
    conn: &Connection,
    shard: &str,
    table: &str,
    username: &str,
    names: &Names,
    id2u: &HashMap<i64, String>,
    matcher: Option<&SearchMatcher>,
    opts: &PageOptions<'_>,
    cursor: Option<&SortKey>,
    cap: usize,
    local_id: Option<i64>,
    global_min_ts: Option<&std::sync::atomic::AtomicI64>,
    zstd_buf: &mut Vec<u8>,
) -> Result<Vec<(Message, ResponseMeta)>> {
    use std::sync::atomic::Ordering;

    let mut clauses = vec!["1=1".to_owned()];
    if let Some(id) = local_id {
        clauses.push(format!("local_id={id}"));
    }
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(s) = opts.since {
        clauses.push("create_time>=?".into());
        params.push(Box::new(s));
    }
    if let Some(s) = opts.until {
        clauses.push("create_time<=?".into());
        params.push(Box::new(s));
    }
    if let Some(t) = opts.msg_type {
        clauses.push("(local_type & 4294967295)=?".into());
        params.push(Box::new(t));
    }
    if let Some(c) = cursor {
        clauses.push("(create_time,sort_seq,?,local_id,?)<(?,?,?,?,?)".into());
        params.extend([
            Box::new(shard.to_owned()) as Box<dyn rusqlite::types::ToSql>,
            Box::new(table.to_owned()),
            Box::new(c.0),
            Box::new(c.1),
            Box::new(c.2.clone()),
            Box::new(c.3),
            Box::new(c.4.clone()),
        ]);
    }
    if let Some((sql_filter, arg)) = matcher.and_then(SearchMatcher::sql_prefilter) {
        clauses.push(sql_filter.into());
        params.push(Box::new(arg));
    }
    // For non-keyword queries, push LIMIT into SQL with exact sort order so SQLite uses
    // the create_time index and stops after `cap` rows. For keyword search, scan in reverse
    // clustered B-tree order (`rowid DESC`) to eliminate temp-B-tree BLOB sorting while
    // still encountering newest messages first and pruning via `global_min_ts`.
    let sql = if matcher.is_none() {
        format!(
            "SELECT local_id,server_id,sort_seq,create_time,local_type,real_sender_id,message_content,WCDB_CT_message_content FROM [{table}] WHERE {} ORDER BY create_time DESC,sort_seq DESC,local_id DESC LIMIT {cap}",
            clauses.join(" AND ")
        )
    } else {
        format!(
            "SELECT local_id,server_id,sort_seq,create_time,local_type,real_sender_id,message_content,WCDB_CT_message_content FROM [{table}] WHERE {} ORDER BY rowid DESC",
            clauses.join(" AND ")
        )
    };
    let values: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(values.as_slice())?;
    let mut out = Vec::new();
    let is_group = username.contains("@chatroom");
    while let Some(row) = rows.next()? {
        let ts: i64 = row.get(3)?;
        if let Some(floor_atom) = global_min_ts {
            let floor = floor_atom.load(Ordering::Relaxed);
            if floor > i64::MIN && ts < floor {
                continue;
            }
        }
        let local_id: i64 = row.get(0)?;
        let server_id: i64 = row.get(1)?;
        let sort_seq: i64 = row.get(2)?;
        let local_type: i64 = row.get(4)?;
        let real_sender: i64 = row.get(5)?;
        let bytes = match row.get_ref(6)? {
            rusqlite::types::ValueRef::Text(b) | rusqlite::types::ValueRef::Blob(b) => b,
            rusqlite::types::ValueRef::Null => b"",
            _ => anyhow::bail!("invalid content type"),
        };
        let ct: Option<i64> = row.get(7)?;
        let mut diagnostics = ResponseMeta::default();
        let meta = &mut diagnostics;
        let decoded = crate::parse::typed::decode_message_into(bytes, ct.unwrap_or(0), zstd_buf);
        let raw_owned: String;
        let raw_str: &str = match decoded {
            Ok(s) => s,
            Err(e) => {
                meta.warn(
                    &e.code,
                    Some(format!("{shard}:{table}:{local_id}")),
                    &e.message,
                );
                raw_owned = format!("base64:{}", URL_SAFE_NO_PAD.encode(bytes));
                &raw_owned
            }
        };
        if let Some(m) = matcher {
            if !m.matches(raw_str) {
                let base = crate::parse::type_code(local_type);
                if base == 1 {
                    // Plain text: formatted text is identical to (or a substring of) raw_str.
                    continue;
                }
                if let Some(label) = static_type_label(base) {
                    if !m.matches(label) {
                        continue;
                    }
                } else {
                    let text = fmt_content(local_id, local_type, raw_str, is_group);
                    if !m.matches(&text) {
                        continue;
                    }
                }
            }
        }
        let raw = raw_str.to_owned();
        let message = make_message(
            shard,
            table,
            username,
            names,
            RawMessage {
                local_id,
                server_id,
                sort_seq,
                ts,
                local_type,
                real_sender,
                raw,
            },
            id2u,
            meta,
        )?;
        for warning in &mut diagnostics.warnings {
            warning.source = Some(message.key.to_string());
        }
        // Parsing hints preserve the message and do not imply missing rows.
        diagnostics.complete = diagnostics
            .warnings
            .iter()
            .all(|warning| observe::is_informational(&warning.code));
        out.push((message, diagnostics));
        if matcher.is_none() {
            if out.len() >= cap {
                break;
            }
        } else if out.len() >= cap.saturating_mul(2) {
            out.sort_by_key(|(m, _)| std::cmp::Reverse(sort_key(m)));
            out.truncate(cap);
            if let (Some(floor_atom), Some((oldest, _))) = (global_min_ts, out.last()) {
                floor_atom.fetch_max(oldest.create_time, Ordering::Relaxed);
            }
        }
    }
    if matcher.is_some() && out.len() > cap {
        out.sort_by_key(|(m, _)| std::cmp::Reverse(sort_key(m)));
        out.truncate(cap);
    }
    Ok(out)
}
pub(crate) struct RawMessage {
    pub local_id: i64,
    pub server_id: i64,
    pub sort_seq: i64,
    pub ts: i64,
    pub local_type: i64,
    pub real_sender: i64,
    pub raw: String,
}
pub(crate) fn make_message(
    shard: &str,
    table: &str,
    username: &str,
    names: &Names,
    row: RawMessage,
    id2u: &HashMap<i64, String>,
    meta: &mut ResponseMeta,
) -> Result<Message> {
    let RawMessage {
        local_id,
        server_id,
        sort_seq,
        ts,
        local_type,
        real_sender,
        raw,
    } = row;
    let is_group = username.contains("@chatroom");
    let sender = if is_group {
        sender_username(real_sender, &raw, true, username, id2u)
    } else {
        id2u.get(&real_sender).cloned().unwrap_or_default()
    };
    if sender.is_empty() && !matches!(crate::parse::type_code(local_type), 10000 | 10002) {
        meta.warn(
            "sender_unknown",
            Some(format!("{shard}:{table}:{local_id}")),
            "无法确认消息发送人",
        );
    }
    let raw = if is_group {
        strip_group_prefix(&raw)
    } else {
        raw
    };
    let text = fmt_content(local_id, local_type, &raw, is_group);
    let (kind, sub_type, content) = crate::parse::typed::message_content(local_type, &raw, meta);
    let duration = if let model::MessageContent::Voice { duration_ms, .. } = &content {
        *duration_ms
    } else {
        None
    };
    let voice = (kind == model::MessageKind::Voice).then_some(model::VoiceRef {
        server_id,
        duration_ms: duration,
        available: false,
    });
    let time = Local
        .timestamp_opt(ts, 0)
        .single()
        .ok_or_else(|| crate::Error::new("invalid_timestamp", "消息时间无效"))?
        .to_rfc3339();
    let attachment_id = if kind == model::MessageKind::Image {
        Some(
            crate::attachment::attachment_id::AttachmentId {
                v: 1,
                chat: username.into(),
                local_id,
                create_time: ts,
                kind: crate::attachment::attachment_id::AttachmentKind::Image,
                db: shard.strip_prefix("message_").and_then(|n| n.parse().ok()),
            }
            .encode()?,
        )
    } else {
        None
    };
    let is_self = !is_group && !sender.is_empty() && sender != username;
    Ok(Message {
        key: model::MsgKey {
            shard: shard.into(),
            table: table.into(),
            local_id,
        },
        server_id,
        sort_seq,
        create_time: ts,
        time,
        chat: chat_ref(username, names),
        sender: model::SenderRef {
            display_name: names.display(&sender),
            username: sender,
        },
        is_self,
        kind,
        type_code: type_code(local_type),
        sub_type,
        text: Some(text),
        content,
        voice,
        attachment_id,
    })
}
pub(crate) async fn voice_available(db: &DbCache, id: i64, meta: &mut ResponseMeta) -> bool {
    let dir = db.db_dir().join("message");
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => {
            meta.warn("media_read_failed", None, "无法枚举媒体分片");
            return false;
        }
    };
    let mut found = false;
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                meta.warn("media_read_failed", None, "媒体目录读取失败");
                continue;
            }
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name
            .strip_prefix("media_")
            .and_then(|s| s.strip_suffix(".db"))
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        {
            continue;
        }
        let rel = format!("message/{name}");
        match db.open_query_conn(&rel).await {
            Ok(Some((c, _))) => match c.query_row(
                "SELECT EXISTS(SELECT 1 FROM VoiceInfo WHERE svr_id=? AND length(voice_data)>0)",
                [id],
                |r| r.get::<_, bool>(0),
            ) {
                Ok(true) => found = true,
                Ok(false) => {}
                Err(_) => meta.warn("media_read_failed", Some(rel), "语音索引读取失败"),
            },
            _ => meta.warn("media_read_failed", Some(rel), "媒体分片不可用"),
        }
    }
    found
}

/// Read precisely one journal key using the same decoder and DTO builder as history.
pub async fn message_by_key(
    db: &DbCache,
    names: &Names,
    key: &model::MsgKey,
    meta: &mut ResponseMeta,
) -> Result<Option<Message>> {
    if !msg_table_re().is_match(&key.table) {
        return Err(crate::Error::new("invalid_message_key", "消息表名无效").into());
    }
    let rel = format!("message/{}.db", key.shard);
    let username = names
        .md5_to_uname
        .get(&key.table[4..])
        .cloned()
        .unwrap_or_default();
    if username.is_empty() {
        meta.warn(
            "chat_unknown",
            Some(key.to_string()),
            "无法解析会话，保留消息键",
        );
    }
    let rows = {
        let conn = db
            .open_query_conn(&rel)
            .await?
            .ok_or_else(|| crate::Error::new("db_open_failed", "分片不可用"))?
            .0;
        let id2u = conn.cached_id2u(&rel);
        let mut zstd_buf = Vec::new();
        read_table(
            &conn,
            &key.shard,
            &key.table,
            &username,
            names,
            &id2u,
            None,
            &PageOptions::default(),
            None,
            1,
            Some(key.local_id),
            None,
            &mut zstd_buf,
        )?
    };
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|(message, diagnostics)| {
            // Keep journal-key reads conservative, as before pagination changed.
            meta.complete &= diagnostics.warnings.is_empty();
            meta.warnings.extend(diagnostics.warnings);
            message
        })
        .collect();
    if let Some(message) = rows.first_mut() {
        if matches!(message.chat.kind, model::ChatKind::Group) {
            match load_group_nicknames(db, &username).await {
                Ok(map) => {
                    if let Some(nick) = map.get(&message.sender.username) {
                        message.sender.display_name = nick.clone();
                    }
                }
                Err(_) => meta.warn("member_names_unavailable", None, "群昵称不可读"),
            }
            let sender = &message.sender.username;
            message.is_self = !sender.is_empty()
                && db
                    .db_dir()
                    .ancestors()
                    .filter_map(|p| p.file_name())
                    .filter_map(|s| s.to_str())
                    .any(|s| {
                        s == sender
                            || s.strip_prefix(sender)
                                .is_some_and(|suffix| suffix.starts_with('_'))
                    });
        }
        if let Some(voice) = message.voice.as_mut() {
            voice.available = voice_available(db, message.server_id, meta).await;
            if !voice.available {
                meta.warn(
                    "voice_not_found",
                    Some(key.to_string()),
                    "语音未匹配到媒体数据",
                );
            }
        }
    }
    Ok(rows.pop())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Fixture, KEY};
    fn names() -> Names {
        let username = "synthetic_peer".to_owned();
        Names {
            aliases: HashMap::new(),
            map: HashMap::from([(username.clone(), "合成会话".into())]),
            md5_to_uname: HashMap::from([(format!("{:x}", md5::compute(&username)), username)]),
            msg_db_keys: vec!["message/message_0.db".into(), "message/message_1.db".into()],
            biz_msg_db_keys: vec![],
            verify_flags: HashMap::new(),
        }
    }
    fn writer(root: &std::path::Path, name: &str) -> Connection {
        let c = Connection::open(root.join("message").join(name)).unwrap();
        c.execute_batch(&format!("PRAGMA key=\"x'{KEY}'\"; PRAGMA cipher_page_size=4096; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
        CREATE TABLE Timestamp(timestamp INTEGER); INSERT INTO Timestamp VALUES(1700000000); CREATE TABLE Name2Id(user_name TEXT); INSERT INTO Name2Id VALUES('synthetic_peer');
        CREATE TABLE Msg_{:x}(local_id INTEGER PRIMARY KEY AUTOINCREMENT,server_id INTEGER,sort_seq INTEGER,create_time INTEGER,local_type INTEGER,real_sender_id INTEGER,message_content BLOB,WCDB_CT_message_content INTEGER);",md5::compute("synthetic_peer"))).unwrap();
        c
    }
    async fn setup() -> (Fixture, Vec<Connection>, DbCache, Names) {
        let f = Fixture::new();
        std::fs::create_dir(f.root.join("message")).unwrap();
        let n = names();
        let writers = vec![
            writer(&f.root, "message_0.db"),
            writer(&f.root, "message_1.db"),
        ];
        let db = DbCache::new(
            f.root.clone(),
            n.msg_db_keys
                .iter()
                .map(|s| (s.clone(), KEY.into()))
                .collect(),
        )
        .await
        .unwrap();
        (f, writers, db, n)
    }
    #[tokio::test]
    async fn interleaved_tables_keep_the_true_time_floor_at_exact_capacity() {
        let (_f, writers, db, mut names) = setup().await;
        let mut expected = Vec::new();
        for (index, writer) in writers.iter().enumerate() {
            // First shard: A and B fill the 4 candidates of a 3-row page.
            // The last appended time (90) would prune C (80), even though A has older rows.
            let groups: &[(&str, &[i64])] = if index == 0 {
                &[
                    ("synthetic_peer", &[20, 100, 10]),
                    ("synthetic_b", &[90]),
                    ("synthetic_c", &[80]),
                ]
            } else {
                &[("synthetic_peer", &[80, 30, 80, 95, 5])]
            };
            for &(chat, times) in groups {
                let hash = format!("{:x}", md5::compute(chat));
                names.md5_to_uname.insert(hash.clone(), chat.into());
                let table = format!("Msg_{hash}");
                if chat != "synthetic_peer" {
                    writer
                        .execute_batch(&format!(
                            "CREATE TABLE {table} AS SELECT * FROM Msg_{:x} WHERE 0",
                            md5::compute("synthetic_peer")
                        ))
                        .unwrap();
                }
                for (i, &time) in times.iter().enumerate() {
                    let id = i as i64 + 1;
                    writer
                        .execute(
                            &format!("INSERT INTO {table} VALUES(?1,?1,1,?2,1,0,'synthetic',0)"),
                            rusqlite::params![id, time],
                        )
                        .unwrap();
                    expected.push(SortKey(
                        time,
                        1,
                        format!("message_{index}"),
                        id,
                        table.clone(),
                    ));
                }
            }
            expected.sort_by(|a, b| b.cmp(a));
            for keyword in [None, Some("SYNTHETIC")] {
                for limit in [3, 1, 2, 4, 5] {
                    let mut cursor = None;
                    let mut received = Vec::new();
                    loop {
                        let page = messages_page(
                            &db,
                            &names,
                            None,
                            keyword,
                            PageOptions {
                                limit,
                                global_scope: keyword.is_none(),
                                cursor: cursor.as_deref(),
                                ..Default::default()
                            },
                        )
                        .await
                        .unwrap();
                        assert!(page.meta.complete);
                        assert!(!page.data.is_empty());
                        received.extend(page.data.iter().map(sort_key));
                        assert!(received.len() <= expected.len());
                        cursor = page.next_cursor;
                        if cursor.is_none() {
                            break;
                        }
                    }
                    assert_eq!(
                        received, expected,
                        "shard={index}, keyword={keyword:?}, limit={limit}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn page_diagnostics_only_describe_returned_messages() {
        let (f, writers, db, n) = setup().await;
        for (index, writer) in writers.iter().enumerate() {
            for seq in 0..4 {
                insert(writer, seq + index as i64 * 4, 49, b"<broken needle", 0);
            }
            writer.execute_batch("DELETE FROM Name2Id").unwrap();
        }
        // Exercise history, global search, and timeline through their shared pager.
        for (chats, keyword, global_scope) in [
            (Some(vec!["synthetic_peer".into()]), None, false),
            (None, Some("needle"), false),
            (None, None, true),
        ] {
            for offset in [0, 2] {
                let page = messages_page(
                    &db,
                    &n,
                    chats.clone(),
                    keyword,
                    PageOptions {
                        limit: 2,
                        offset,
                        global_scope,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                assert!(page.meta.complete, "{:?}", page.meta.warnings);
                assert_eq!(page.data.len(), 2);
                assert_eq!(page.meta.warnings.len(), 4);
                for message in &page.data {
                    for code in ["sender_unknown", "xml_parse_failed"] {
                        assert!(page.meta.warnings.iter().any(|warning| warning.code == code
                            && warning.source.as_deref()
                                == Some(message.key.to_string().as_str())));
                    }
                }
                assert!(page.meta.warnings.iter().all(|warning| page
                    .data
                    .iter()
                    .any(|message| warning.source.as_deref()
                        == Some(message.key.to_string().as_str()))));
            }
        }
        std::fs::write(f.root.join("message/message_9.db"), b"synthetic").unwrap();
        let page = q_timeline(&db, &n, 2, 0, None, None, None, None, None, false, false)
            .await
            .unwrap();
        assert_eq!(page["meta"]["complete"], false);
        assert!(page["meta"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning["code"] == "missing_key"
                && warning["source"] == "message/message_9.db"));
    }

    #[tokio::test]
    async fn timeline_cursor_all_chats_shards_and_conditions() {
        let (_f, writers, db, mut n) = setup().await;
        for chat in ["synthetic_peer", "synthetic_other"] {
            let hash = format!("{:x}", md5::compute(chat));
            n.md5_to_uname.insert(hash.clone(), chat.into());
            for w in &writers {
                if chat != "synthetic_peer" {
                    w.execute_batch(&format!("CREATE TABLE Msg_{hash}(local_id INTEGER PRIMARY KEY AUTOINCREMENT,server_id INTEGER,sort_seq INTEGER,create_time INTEGER,local_type INTEGER,real_sender_id INTEGER,message_content BLOB,WCDB_CT_message_content INTEGER);")).unwrap();
                }
                for i in 1..=5 {
                    w.execute(
                        &format!(
                            "INSERT INTO Msg_{hash} VALUES(?1,?1,1,1700000000,1,0,'synthetic',0)"
                        ),
                        [i],
                    )
                    .unwrap();
                }
            }
        }
        let all = q_timeline(&db, &n, 100, 0, None, None, None, None, None, false, false)
            .await
            .unwrap();
        assert_eq!(all["data"].as_array().unwrap().len(), 20);
        let mut cursor = None;
        let mut keys = Vec::new();
        let first = q_timeline(&db, &n, 3, 0, None, None, None, None, None, false, false)
            .await
            .unwrap();
        let first_cursor = first["next_cursor"].as_str().unwrap().to_owned();
        loop {
            let page = q_timeline(
                &db,
                &n,
                3,
                0,
                cursor.as_deref(),
                None,
                None,
                None,
                None,
                false,
                false,
            )
            .await
            .unwrap();
            keys.extend(
                page["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|m| m["key"].clone()),
            );
            assert!(keys.len() <= 20);
            cursor = page["next_cursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(
            keys,
            all["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["key"].clone())
                .collect::<Vec<_>>()
        );
        for (offset, since, after, code) in [
            (0, Some(1), None, "invalid_cursor"),
            (1, None, None, "invalid_argument"),
            (0, None, Some(1700000001), "invalid_argument"),
        ] {
            let e = q_timeline(
                &db,
                &n,
                3,
                offset,
                Some(&first_cursor),
                since,
                None,
                after,
                None,
                false,
                false,
            )
            .await
            .unwrap_err();
            let e = crate::Error::from_anyhow(&e);
            assert_eq!(e.code, code);
            if code == "invalid_argument" {
                assert!(e.hint.is_some());
            }
        }
    }

    #[tokio::test]
    async fn business_shards_merge_and_missing_keys_are_partial() {
        let (f, w, db, n) = setup().await;
        insert(&w[0], 1, 1, b"synthetic", 0);
        let biz = writer(&f.root, "biz_message_7.db");
        insert(&biz, 2, 1, b"synthetic", 0);
        let opts = || PageOptions {
            limit: 10,
            ..Default::default()
        };
        for chat in ["synthetic_peer", "synthetic_group@chatroom"] {
            for keyword in [None, Some("synthetic")] {
                let page = messages_page(&db, &n, Some(vec![chat.into()]), keyword, opts())
                    .await
                    .unwrap();
                assert!(page.meta.complete, "{:?}", page.meta.warnings);
                assert!(page.meta.warnings.is_empty());
            }
        }
        let error = q_biz_articles(&db, &n, 5, None, None, None, false)
            .await
            .unwrap_err();
        let error = crate::Error::from_anyhow(&error);
        assert_eq!(error.code, "missing_key");
        assert_eq!(error.details["source"], "message/biz_message_7.db");
        let mut n = n;
        n.verify_flags.insert("synthetic_verified".into(), 8);
        n.map
            .insert("synthetic_verified".into(), "synthetic verified".into());
        for scope in [
            None,
            Some(vec!["gh_synthetic".into()]),
            Some(vec!["synthetic_verified".into()]),
        ] {
            for keyword in [None, Some("synthetic")] {
                let page = messages_page(&db, &n, scope.clone(), keyword, opts())
                    .await
                    .unwrap();
                assert!(!page.meta.complete);
                assert!(page
                    .meta
                    .warnings
                    .iter()
                    .any(|w| w.source.as_deref() == Some("message/biz_message_7.db")));
            }
        }
        db.replace_keys(
            n.msg_db_keys
                .iter()
                .cloned()
                .chain(["message/biz_message_7.db".into()])
                .map(|k| (k, KEY.into()))
                .collect(),
        )
        .await;
        let merged = messages_page(&db, &n, None, None, opts()).await.unwrap();
        assert!(merged.meta.complete, "{:?}", merged.meta.warnings);
        assert_eq!(merged.data.len(), 2);
        assert_eq!(merged.data[0].key.shard, "biz_message_7");
        let roundtrip: ListResponse<Message> =
            serde_json::from_value(serde_json::to_value(&merged).unwrap()).unwrap();
        assert_eq!(roundtrip.data[0].key, merged.data[0].key);
        for query in [None, Some("synthetic")] {
            let page = messages_page(&db, &n, None, query, opts()).await.unwrap();
            assert_eq!(page.data.len(), 2);
        }
        drop(biz);
    }
    #[tokio::test]
    async fn unread_timeline_and_stats_report_unreadable_business_shards() {
        let (f, w, db, n) = setup().await;
        insert(&w[0], 1, 1, b"synthetic", 0);
        std::fs::create_dir(f.root.join("session")).unwrap();
        let session = Connection::open(f.root.join("session/session.db")).unwrap();
        session.execute_batch(&format!(r#"PRAGMA key="x'{KEY}'"; CREATE TABLE SessionTable(username TEXT,unread_count INTEGER,summary BLOB,last_timestamp INTEGER,last_msg_type INTEGER,last_msg_sender TEXT,last_sender_display_name TEXT);
        INSERT INTO SessionTable VALUES('synthetic_peer',1,x'',1700000000,1,'','');
        INSERT INTO SessionTable VALUES('brandsessionholder',1,x'',1700000001,1,'','');"#)).unwrap();
        std::fs::write(
            f.root.join("message/biz_message_9.db"),
            b"synthetic invalid database",
        )
        .unwrap();
        let mut keys: HashMap<_, _> = n
            .msg_db_keys
            .iter()
            .map(|k| (k.clone(), KEY.into()))
            .collect();
        keys.insert("session/session.db".into(), KEY.into());
        keys.insert("message/biz_message_9.db".into(), KEY.into());
        db.replace_keys(keys).await;
        for page in [
            q_stats(&db, &n, "synthetic_peer", None, None, false, false)
                .await
                .unwrap(),
            q_attachments(
                &db,
                &n,
                "synthetic_peer",
                None,
                5,
                0,
                None,
                None,
                None,
                false,
                false,
            )
            .await
            .unwrap(),
        ] {
            assert!(
                page["meta"]["warnings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|w| w["source"] != "message/biz_message_9.db"),
                "{page}"
            );
        }
        for page in [
            q_unread(&db, &n, 5, None, false, false).await.unwrap(),
            q_timeline(&db, &n, 5, 0, None, None, None, None, None, false, false)
                .await
                .unwrap(),
        ] {
            assert_eq!(page["meta"]["complete"], false);
            assert!(page["meta"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(
                    |w| w["source"] == "message/biz_message_9.db" && w["code"] == "db_open_failed"
                ));
        }
    }
    #[tokio::test]
    async fn detects_other_message_table_shards() {
        let (f, _w, db, n) = setup().await;
        let writer = writer(&f.root, "additional_messages.db");
        insert(&writer, 1, 1, b"synthetic", 0);
        let keys = n
            .msg_db_keys
            .iter()
            .cloned()
            .chain(["message/additional_messages.db".into()])
            .map(|k| (k, KEY.into()))
            .collect();
        db.replace_keys(keys).await;
        let page = messages_page(
            &db,
            &n,
            Some(vec!["synthetic_peer".into()]),
            None,
            PageOptions {
                limit: 5,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(page.meta.complete);
        assert_eq!(page.data.len(), 1);
        assert_eq!(page.data[0].key.shard, "additional_messages");
    }
    #[tokio::test]
    async fn placeholder_errors_and_expansion() {
        let (f, _w, db, mut n) = setup().await;
        for u in [
            "brandsessionholder",
            "brandservicesessionholder",
            "@placeholder_foldgroup",
        ] {
            assert_eq!(chat_type_of(u, &n), "folded");
            let err = messages_page(
                &db,
                &n,
                Some(vec![u.into()]),
                None,
                PageOptions {
                    limit: 5,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
            assert_eq!(crate::Error::from_anyhow(&err).code, "folded_session");
            assert_eq!(
                crate::Error::from_anyhow(&q_members(&db, &n, u).await.unwrap_err()).code,
                "folded_session"
            );
        }
        std::fs::create_dir(f.root.join("session")).unwrap();
        let c = Connection::open(f.root.join("session/session.db")).unwrap();
        c.execute_batch(&format!("PRAGMA key=\"x'{KEY}'\"; CREATE TABLE SessionTable(username TEXT,unread_count INTEGER,summary BLOB,last_timestamp INTEGER,last_msg_type INTEGER,last_msg_sender TEXT,last_sender_display_name TEXT);
        INSERT INTO SessionTable VALUES('brandservicesessionholder',0,x'',1,0,'','');")).unwrap();
        let mut keys: HashMap<_, _> = n
            .msg_db_keys
            .iter()
            .map(|k| (k.clone(), KEY.into()))
            .collect();
        keys.insert("session/session.db".into(), KEY.into());
        db.replace_keys(keys).await;
        n.map.insert("gh_synthetic".into(), "合成公众号".into());
        let page = q_sessions_expanded(&db, &n, 10, false, false, true)
            .await
            .unwrap();
        assert_eq!(page["data"][0]["is_placeholder"], true);
        assert_eq!(page["data"][0]["chat"]["kind"], "folded");
        assert!(page["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["chat"]["username"] == "gh_synthetic" && r["is_placeholder"] == false));
    }
    fn insert(c: &Connection, seq: i64, kind: i64, raw: &[u8], ct: i64) {
        c.execute(&format!("INSERT INTO Msg_{:x}(server_id,sort_seq,create_time,local_type,real_sender_id,message_content,WCDB_CT_message_content) VALUES (?1,?2,1700000000,?3,1,?4,?5)",md5::compute("synthetic_peer")),rusqlite::params![100+seq,seq,kind,raw,ct]).unwrap();
    }
    #[tokio::test]
    async fn same_second_interleaved_shards_history_and_search_page_without_loss() {
        let (_f, w, db, n) = setup().await;
        for seq in 0..12 {
            insert(&w[(seq % 2) as usize], seq / 2, 1, b"synthetic needle", 0);
        }
        for keyword in [None, Some("needle")] {
            let mut cursor = None;
            let mut keys = Vec::new();
            let mut order = Vec::new();
            loop {
                let page = messages_page(
                    &db,
                    &n,
                    Some(vec!["synthetic_peer".into()]),
                    keyword,
                    PageOptions {
                        limit: 3,
                        cursor: cursor.as_deref(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                assert!(page.meta.complete, "{:?}", page.meta.warnings);
                for m in page.data {
                    keys.push(m.key.to_string());
                    order.push(sort_key(&m));
                    assert_eq!(m.create_time, 1700000000);
                    assert!(m.time.contains('T'));
                }
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            assert_eq!(keys.len(), 12);
            assert_eq!(keys.iter().collect::<HashSet<_>>().len(), 12);
            assert!(order.windows(2).all(|p| p[0] > p[1]));
        }
    }
    #[tokio::test]
    async fn global_search_equal_sort_keys_in_different_tables_are_not_skipped() {
        let (_f, w, db, mut n) = setup().await;
        insert(&w[0], 1, 1, b"synthetic needle", 0);
        let other = format!("{:x}", md5::compute("synthetic_other"));
        w[0].execute_batch(&format!(
            "CREATE TABLE Msg_{other} AS SELECT * FROM Msg_{:x};",
            md5::compute("synthetic_peer")
        ))
        .unwrap();
        n.map.insert("synthetic_other".into(), "合成会话二".into());
        n.md5_to_uname.insert(other, "synthetic_other".into());
        let first = messages_page(
            &db,
            &n,
            None,
            Some("needle"),
            PageOptions {
                limit: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let second = messages_page(
            &db,
            &n,
            None,
            Some("needle"),
            PageOptions {
                limit: 1,
                cursor: first.next_cursor.as_deref(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(first.data.len(), 1);
        assert_eq!(second.data.len(), 1);
        assert_ne!(first.data[0].key, second.data[0].key);
        let mut boundaries = vec![];
        let full = messages_page_with_cursors(
            &db,
            &n,
            None,
            Some("needle"),
            PageOptions {
                limit: 2,
                ..Default::default()
            },
            Some(&mut boundaries),
        )
        .await
        .unwrap();
        assert!(full.next_cursor.is_none());
        assert_eq!(boundaries[0], first.next_cursor.unwrap());
        assert_eq!(full.data[1].key, second.data[0].key);
        assert!(second.next_cursor.is_none());
    }
    #[tokio::test]
    async fn cursor_rejects_invalid_and_different_query() {
        let (_f, w, db, n) = setup().await;
        for i in 0..3 {
            insert(&w[0], i, 1, b"synthetic", 0);
        }
        let p = messages_page(
            &db,
            &n,
            None,
            None,
            PageOptions {
                limit: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for c in ["bad", p.next_cursor.as_deref().unwrap()] {
            let e = messages_page(
                &db,
                &n,
                None,
                Some("different"),
                PageOptions {
                    limit: 1,
                    cursor: Some(c),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
            assert_eq!(crate::Error::from_anyhow(&e).code, "invalid_cursor");
        }
    }
    #[tokio::test]
    async fn missing_key_bad_table_xml_and_zstd_never_complete_empty_success() {
        let (f, w, db, n) = setup().await;
        std::fs::write(f.root.join("message/message_2.db"), b"synthetic").unwrap();
        w[1].execute_batch(&format!(
            "DROP TABLE Msg_{:x}; CREATE TABLE Msg_{:x}(local_id INTEGER);",
            md5::compute("synthetic_peer"),
            md5::compute("synthetic_peer")
        ))
        .unwrap();
        insert(&w[0], 1, 49, b"<broken", 0);
        insert(&w[0], 2, 1, b"broken zstd", 4);
        let p = messages_page(
            &db,
            &n,
            None,
            None,
            PageOptions {
                limit: 20,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(!p.meta.complete);
        assert_eq!(p.data.len(), 2);
        for code in [
            "missing_key",
            "table_read_failed",
            "xml_parse_failed",
            "zstd_decode_failed",
        ] {
            assert!(
                p.meta.warnings.iter().any(|w| w.code == code),
                "missing {code}"
            );
        }
        assert!(matches!(&p.data[1].content,model::MessageContent::Unknown{raw} if raw=="<broken"));
    }
    #[tokio::test]
    async fn history_and_search_filter_and_format_plain_and_compressed_quotes() {
        let (_fixture, writers, db, names) = setup().await;
        let xml = b"<msg><appmsg><title>synthetic quote</title><type>57</type><refermsg><displayname>synthetic member</displayname><content>synthetic needle</content></refermsg></appmsg></msg>";
        let kind = (57_i64 << 32) | 49;
        insert(&writers[0], 1, kind, xml, 0);
        let compressed = zstd::encode_all(&xml[..], 0).unwrap();
        insert(&writers[1], 2, kind, &compressed, 4);
        insert(
            &writers[0],
            3,
            1,
            "[引用] synthetic unrelated".as_bytes(),
            0,
        );
        for keyword in [None, Some("needle"), Some("[引用]")] {
            let response = messages_page(
                &db,
                &names,
                None,
                keyword,
                PageOptions {
                    msg_type: Some(49),
                    limit: 10,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(
                response
                    .data
                    .iter()
                    .map(|message| message.sort_seq)
                    .collect::<Vec<_>>(),
                [2, 1]
            );
            for message in response.data {
                assert_eq!(message.type_code, 49);
                assert_eq!(message.sub_type, Some(57));
                assert_eq!(
                    message.text.as_deref(),
                    Some("[引用] synthetic quote\n  ↳ synthetic member: synthetic needle")
                );
            }
        }
    }

    #[tokio::test]
    async fn history_and_search_expose_stable_group_sender_and_nickname() {
        let (fixture, writers, db, mut names) = setup().await;
        let group = "synthetic@chatroom";
        let sender = "synthetic_peer";
        let nickname = "Synthetic nickname";
        let hash = format!("{:x}", md5::compute(group));
        insert(&writers[0], 1, 1, b"synthetic search needle", 0);
        writers[0]
            .execute_batch(&format!(
                "ALTER TABLE Msg_{:x} RENAME TO Msg_{hash}",
                md5::compute(sender)
            ))
            .unwrap();
        names.md5_to_uname.insert(hash, group.into());
        names.map.insert(group.into(), "Synthetic group".into());
        names.map.insert(sender.into(), "Synthetic contact".into());

        let rel = "contact/contact.db";
        std::fs::create_dir(fixture.root.join("contact")).unwrap();
        let contact = Connection::open(fixture.root.join(rel)).unwrap();
        contact.execute_batch(&format!(
            "PRAGMA key=\"x'{KEY}'\"; CREATE TABLE chat_room(id INTEGER, username TEXT, ext_buffer BLOB);
             CREATE TABLE chatroom_member(room_id INTEGER, member_id INTEGER);
             CREATE TABLE contact(id INTEGER, username TEXT);
             INSERT INTO chatroom_member VALUES (1, 1);"
        )).unwrap();
        contact
            .execute("INSERT INTO contact VALUES (1, ?)", [sender])
            .unwrap();
        contact
            .execute(
                "INSERT INTO chat_room VALUES (1, ?, ?)",
                rusqlite::params![
                    group,
                    super::super::group_nickname_tests::member_chunk(sender, nickname)
                ],
            )
            .unwrap();
        let mut keys: HashMap<String, String> = names
            .msg_db_keys
            .iter()
            .map(|rel| (rel.clone(), KEY.into()))
            .collect();
        keys.insert(rel.into(), KEY.into());
        db.replace_keys(keys).await;

        for keyword in [None, Some("needle")] {
            let response = messages_page(
                &db,
                &names,
                Some(vec![group.into()]),
                keyword,
                PageOptions {
                    limit: 10,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(response.meta.complete);
            assert_eq!(response.data.len(), 1);
            let sender_ref = &response.data[0].sender;
            assert_eq!(sender_ref.username, sender);
            assert_eq!(sender_ref.display_name, nickname);
        }
    }

    #[tokio::test]
    async fn compressed_search_and_dynamic_voice_media() {
        let (f, w, db, n) = setup().await;
        let compressed = zstd::encode_all(&b"synthetic compressed needle"[..], 1).unwrap();
        insert(&w[0], 1, 1, &compressed, 4);
        let p = messages_page(
            &db,
            &n,
            None,
            Some("needle"),
            PageOptions {
                limit: 5,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(p.data.len(), 1);
        assert!(p.meta.complete);
        insert(
            &w[0],
            2,
            34,
            b"<msg><voicemsg voicelength=\"2500\"/></msg>",
            0,
        );
        let media = Connection::open(f.root.join("message/media_17.db")).unwrap();
        media.execute_batch(&format!("PRAGMA key=\"x'{KEY}'\"; PRAGMA cipher_page_size=4096; CREATE TABLE VoiceInfo(svr_id INTEGER,voice_data BLOB); INSERT INTO VoiceInfo VALUES(102,x'01');")).unwrap();
        let mut keys = n
            .msg_db_keys
            .iter()
            .map(|s| (s.clone(), KEY.into()))
            .collect::<HashMap<_, _>>();
        keys.insert("message/media_17.db".into(), KEY.into());
        db.replace_keys(keys).await;
        let p = messages_page(
            &db,
            &n,
            None,
            None,
            PageOptions {
                limit: 5,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let v = p.data[0].voice.as_ref().unwrap();
        assert!(v.available);
        assert_eq!(v.duration_ms, Some(2500));
        assert!(p.meta.complete);
    }
    #[tokio::test]
    async fn sessions_contacts_and_members_serialize_their_typed_contracts() {
        let (f, _w, db, _n) = setup().await;
        std::fs::create_dir(f.root.join("contact")).unwrap();
        std::fs::create_dir(f.root.join("session")).unwrap();
        let contact = Connection::open(f.root.join("contact/contact.db")).unwrap();
        contact.execute_batch(&format!("PRAGMA key=\"x'{KEY}'\";PRAGMA cipher_page_size=4096;
            CREATE TABLE contact(id INTEGER,username TEXT,nick_name TEXT,remark TEXT,verify_flag INTEGER);
            INSERT INTO contact VALUES(1,'synthetic_peer','合成联系人',NULL,0),(2,'synthetic@chatroom','合成群',NULL,0);
            CREATE TABLE chat_room(id INTEGER,chat_room_name TEXT,owner TEXT,ext_buffer BLOB);
            INSERT INTO chat_room VALUES(7,'synthetic@chatroom','synthetic_peer',NULL);
            CREATE TABLE chatroom_member(room_id INTEGER,member_id INTEGER);INSERT INTO chatroom_member VALUES(7,1);")).unwrap();
        let session = Connection::open(f.root.join("session/session.db")).unwrap();
        session.execute_batch(&format!("PRAGMA key=\"x'{KEY}'\";PRAGMA cipher_page_size=4096;CREATE TABLE SessionTable(username TEXT,unread_count INTEGER,summary BLOB,last_timestamp INTEGER,last_msg_type INTEGER,last_msg_sender TEXT,last_sender_display_name TEXT);
            INSERT INTO SessionTable VALUES('synthetic_peer',1,'synthetic summary',1700000000,1,NULL,NULL);")).unwrap();
        db.replace_keys(HashMap::from([
            ("contact/contact.db".into(), KEY.into()),
            ("session/session.db".into(), KEY.into()),
        ]))
        .await;
        let mut n = load_names(&db).await.unwrap();
        n.msg_db_keys = names().msg_db_keys;
        let sessions = q_sessions(&db, &n, 5, false, false).await.unwrap();
        assert_eq!(sessions["data"][0]["chat"]["username"], "synthetic_peer");
        assert_eq!(sessions["meta"]["complete"], true);
        let contacts = q_contacts(&n, None, 5).await.unwrap();
        assert_eq!(contacts["data"].as_array().unwrap().len(), 1);
        assert_eq!(contacts["meta"]["complete"], true);
        std::fs::write(f.root.join("message/biz_message_99.db"), b"synthetic").unwrap();
        let members = q_members(&db, &n, "synthetic@chatroom").await.unwrap();
        assert_eq!(members["data"][0]["username"], "synthetic_peer");
        assert_eq!(members["data"][0]["is_owner"], true);
        assert_eq!(members["meta"]["complete"], true);
    }
    #[test]
    fn key_string_contract() {
        let key = "message_2:Msg_0123456789abcdef0123456789abcdef:61";
        let k: key_type::Key = key.parse().unwrap();
        assert_eq!(serde_json::to_string(&k).unwrap(), format!("\"{key}\""));
        for bad in [
            "message_2:Msg_bad:61",
            "../../:Msg_bad:1",
            "message_0:Msg_0123456789abcdef0123456789abcdef:-1",
        ] {
            assert!(bad.parse::<model::MsgKey>().is_err());
        }
    }
    mod key_type {
        pub type Key = crate::model::MsgKey;
    }
}
