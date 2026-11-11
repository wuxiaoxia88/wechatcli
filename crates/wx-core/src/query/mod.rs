pub mod observe;
use observe::Observed;
mod sessions;
pub use sessions::*;
mod contacts;
pub use contacts::*;
mod members;
pub use members::*;
mod history;
pub use history::*;
mod search;
pub use search::*;
mod timeline;
pub use timeline::*;
mod unread;
pub use unread::*;
mod stats;
pub use stats::*;
mod favorites;
pub use favorites::*;
mod sns;
pub use sns::*;
mod biz;
pub use biz::*;
mod attachments;
pub(crate) use crate::parse::*;
use anyhow::{Context, Result};
pub use attachments::*;
use chrono::{Local, TimeZone, Timelike};
use regex::Regex;
pub(crate) use roxmltree::{Document, Node};
use rusqlite::Connection;
pub(crate) use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use super::cache::{CacheMode, DbCache};
use super::meta::{derive_status, discover_unknown_shards, Meta};

// 静态编译的 Msg 表名正则，避免在热路径中重复编译
pub(crate) fn msg_table_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^Msg_[0-9a-f]{32}$").unwrap())
}

// 判定会话类型。返回值固定为 `group` / `official_account` / `folded` / `private` 之一。
//
// 判据次序：
// 1. `@chatroom` / 折叠入口特殊 username
// 2. `contact.verify_flag` 非 0 —— 覆盖所有被微信官方打了认证标的账号，
//    包括 username 为 `wxid_*` 但实为公众号的情况（如"人物"），
//    以及品牌服务号 `cmb4008205555`、系统号 `qqsafe` / `mphelper` 等
// 3. username 前缀兜底（`gh_*` / `biz_*` / `@*` 等）—— 在 contact 表未加载或没记录时
//    仍能给出正确结果
pub fn is_placeholder(username: &str) -> bool {
    matches!(
        username,
        "brandsessionholder" | "brandservicesessionholder" | "@placeholder_foldgroup"
    )
}
fn reject_placeholder(username: &str) -> Result<()> {
    if is_placeholder(username) {
        let mut error = crate::Error::new("folded_session", "这是文件夹占位条目，并非会话");
        error.hint =
            Some("运行 wx sessions --include-folded 展开会话，再使用具体 username 查询".into());
        return Err(error.into());
    }
    Ok(())
}
pub fn chat_type_of(username: &str, names: &Names) -> &'static str {
    if username.contains("@chatroom") {
        return "group";
    }
    if is_placeholder(username) {
        return "folded";
    }
    if names.is_verified(username) {
        return "official_account";
    }
    if username.starts_with("gh_") || username.starts_with("biz_") {
        return "official_account";
    }
    // `@` 开头的剩余 username（如 `@opencustomerservicemsg`）是微信内部系统账号，
    // 通常不落在 contact 表里，verify_flag 兜不住，按前缀兜底。
    if username.starts_with('@') {
        return "official_account";
    }
    "private"
}

// 联系人名称缓存
#[derive(Clone)]
pub struct Names {
    // username -> remark and nickname, both eligible for name resolution.
    pub aliases: HashMap<String, Vec<String>>,
    // username -> display_name
    pub map: HashMap<String, String>,
    // md5(username) -> username（用于从 Msg_<md5> 表名反推联系人）
    pub md5_to_uname: HashMap<String, String>,
    // 消息 DB 的相对路径列表（message/message_N.db）
    pub msg_db_keys: Vec<String>,
    // 公众号推送 DB 的相对路径列表（message/biz_message_N.db）
    pub biz_msg_db_keys: Vec<String>,
    // username -> contact.verify_flag（0=真人，非 0 通常为公众号/服务号/认证账号）
    pub verify_flags: HashMap<String, i64>,
}

#[derive(Debug, Clone)]
pub(crate) struct MessageShard {
    rel_key: String,
    path: std::path::PathBuf,
    table: String,
    max_ts: i64,
    cache_mode: CacheMode,
}

impl Names {
    pub fn display(&self, username: &str) -> String {
        self.map
            .get(username)
            .cloned()
            .unwrap_or_else(|| username.to_string())
    }

    // 是否被微信官方标了认证/服务号 flag。未在 contact 表中的 username 返回 false。
    pub fn is_verified(&self, username: &str) -> bool {
        self.verify_flags.get(username).copied().warn_or(0) != 0
    }
}

/// Enumerate named shards and detect additional readable databases with message tables.
pub(crate) async fn message_shards(db: &DbCache, names: &Names) -> Vec<String> {
    let mut keys = names.msg_db_keys.clone();
    keys.extend(names.biz_msg_db_keys.clone());
    if let Ok(entries) = std::fs::read_dir(db.db_dir().join("message")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".db") {
                continue;
            }
            let rel = format!("message/{name}");
            if crate::meta::is_message_shard(&name) {
                keys.push(rel);
            } else if let Ok(Some((conn, _))) = db.open_query_conn(&rel).await {
                let has_messages = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name GLOB 'Msg_*')", [], |r| r.get::<_, bool>(0)).unwrap_or(false);
                if has_messages {
                    keys.push(rel);
                }
            }
        }
    }
    keys.sort();
    keys.dedup();
    keys
}
pub(crate) fn current_unknown_shards(db: &DbCache, names: &Names) -> Vec<String> {
    discover_unknown_shards(db.db_dir(), &names.msg_db_keys)
        .into_iter()
        .filter(|rel| db.key_hex(rel).is_none())
        .collect()
}

pub(crate) fn meta_for_shards(
    scanned: usize,
    shards: &[MessageShard],
    shard_hits: usize,
    unknown_shards: Vec<String>,
    session_last_timestamp: Option<i64>,
    windowed: bool,
    with_meta: bool,
    debug_source: bool,
) -> Meta {
    let latest = shards.first();
    let chat_latest_timestamp = latest.map(|s| s.max_ts);
    Meta {
        chat_latest_timestamp,
        chat_latest_db: latest.map(|s| s.rel_key.clone()),
        session_last_timestamp,
        shards_scanned: scanned,
        shards_hit: shard_hits,
        unknown_shards: unknown_shards.clone(),
        status: derive_status(
            chat_latest_timestamp,
            session_last_timestamp,
            &unknown_shards,
            windowed,
        ),
        per_shard_latest: if with_meta || debug_source {
            Some(
                shards
                    .iter()
                    .map(|s| (s.rel_key.clone(), s.max_ts))
                    .collect(),
            )
        } else {
            None
        },
        cache_mode_per_shard: if with_meta || debug_source {
            Some(
                shards
                    .iter()
                    .map(|s| (s.rel_key.clone(), s.cache_mode.as_str().to_string()))
                    .collect(),
            )
        } else {
            None
        },
        shard_paths: if debug_source {
            Some(
                shards
                    .iter()
                    .map(|s| (s.rel_key.clone(), s.path.to_string_lossy().into_owned()))
                    .collect(),
            )
        } else {
            None
        },
    }
}

pub(crate) fn meta_for_global_query(
    scanned: usize,
    hit: usize,
    unknown_shards: Vec<String>,
    windowed: bool,
    with_meta: bool,
    debug_source: bool,
    cache_modes: Option<HashMap<String, String>>,
    shard_paths: Option<HashMap<String, String>>,
) -> Meta {
    Meta {
        chat_latest_timestamp: None,
        chat_latest_db: None,
        session_last_timestamp: None,
        shards_scanned: scanned,
        shards_hit: hit,
        unknown_shards: unknown_shards.clone(),
        status: derive_status(None, None, &unknown_shards, windowed),
        per_shard_latest: if with_meta || debug_source {
            Some(HashMap::new())
        } else {
            None
        },
        cache_mode_per_shard: if with_meta || debug_source {
            cache_modes
        } else {
            None
        },
        shard_paths: if debug_source { shard_paths } else { None },
    }
}

pub(crate) async fn session_last_timestamp(db: &DbCache, username: &str) -> Option<i64> {
    let path = match db.get("session/session.db").await {
        Ok(Some(path)) => path,
        Ok(None) => return None,
        Err(e) => {
            observe::warn();
            crate::event!(
                "[freshness] skip session_last_timestamp {}: {}",
                username,
                e
            );
            return None;
        }
    };

    let username = username.to_string();
    let username_for_query = username.clone();
    match observe::spawn_blocking(move || -> Result<Option<i64>> {
        let conn = path.open()?;
        let ts = conn
            .query_row(
                "SELECT last_timestamp FROM SessionTable WHERE username = ?",
                [&username_for_query],
                |row| row.get::<_, i64>(0),
            )
            .warn_ok();
        Ok(ts)
    })
    .await
    {
        Ok(Ok(ts)) => ts,
        Ok(Err(e)) => {
            observe::warn();
            crate::event!(
                "[freshness] skip session_last_timestamp {}: {}",
                username,
                e
            );
            None
        }
        Err(e) => {
            observe::warn();
            crate::event!(
                "[freshness] task error session_last_timestamp {}: {}",
                username,
                e
            );
            None
        }
    }
}

// 加载联系人缓存（从 contact/contact.db）
pub async fn load_names(db: &DbCache) -> Result<Names> {
    let path = db.get("contact/contact.db").await?;
    let mut aliases = HashMap::new();
    let mut map = HashMap::new();
    let mut verify_flags: HashMap<String, i64> = HashMap::new();
    if let Some(p) = path {
        let p2 = p.clone();
        let rows: Vec<(String, String, String, i64)> = observe::spawn_blocking(move || {
            let conn = p2.open().context("打开 contact.db 失败")?;
            let mut stmt = conn
                .prepare("SELECT username, nick_name, remark, verify_flag FROM contact")
                .inspect_err(|_| observe::warn())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, anyhow::Error>(rows)
        })
        .await??;

        for (uname, nick, remark, vf) in rows {
            aliases.insert(uname.clone(), vec![remark.clone(), nick.clone()]);
            let display = if !remark.is_empty() {
                remark
            } else if !nick.is_empty() {
                nick
            } else {
                uname.clone()
            };
            verify_flags.insert(uname.clone(), vf);
            map.insert(uname, display);
        }
    }

    let md5_to_uname: HashMap<String, String> = map
        .keys()
        .map(|u| (format!("{:x}", md5::compute(u.as_bytes())), u.clone()))
        .collect();

    Ok(Names {
        aliases,
        map,
        md5_to_uname,
        msg_db_keys: Vec::new(),
        biz_msg_db_keys: Vec::new(),
        verify_flags,
    })
}

// 查询最近会话列表

// 查询聊天记录

// history 跨分片早停：堆已满 `needed` 且下一分片 max_ts 严格小于堆内最旧消息。
//
// 若 `next_shard_max_ts` 为 None（无更多分片），可停。
// 重叠时间窗时禁止「凑够条数就停」，否则会丢掉仍可能进入 top-N 的消息。

// timeline 最多拉多少会话（按 last_timestamp 降序），避免 200×history。

// 每个会话最多取几条（history limit）。

// 全局堆已满 `needed` 条，且剩余会话的 last_timestamp 都严格小于堆内最旧消息 → 可早停。

// 从已收集消息中取时间最新的 `needed` 条的最小 timestamp（用于早停判定）。

// 跨会话时间线：按时间合并多会话消息（适合日报 / Agent 记忆补全）。

// 通过 message_fts.db 的 `*_content` 表做关键词搜索（不依赖 MMFtsTokenizer）。
//
// 列布局：c0=acontent, c1=message_local_id, c2=sort_seq, c3=local_type,
// c4=session_id, c5=sender_id, c6=create_time

// 搜索消息

// 查询联系人
//
// 只返回真实联系人（`chat_type_of == "private"`）。`names.map` 是从 `contact` 表
// 全量加载的，里面同时包含群（`@chatroom`）、公众号（`gh_*` / `biz_*` / verify_flag != 0）、
// 折叠入口（`brandsessionholder` / `@placeholder_foldgroup`）以及微信内部 `@xxx` 系统账号。
// 这些都不应该出现在 `wx contacts` 输出里，统一走 `chat_type_of` 这条同样的真相判定。

// ─── 内部辅助函数 ────────────────────────────────────────────────────────────

pub(crate) fn matching_usernames(chat: &str, names: &Names) -> Vec<String> {
    if names.map.contains_key(chat) {
        return vec![chat.into()];
    }
    let low = chat.to_lowercase();
    let matches = |exact: bool| -> Vec<String> {
        let mut found: Vec<_> = names
            .map
            .iter()
            .filter(|(u, display)| {
                let test = |v: &str| {
                    !v.is_empty()
                        && if exact {
                            v.to_lowercase() == low
                        } else {
                            v.to_lowercase().contains(&low)
                        }
                };
                test(display)
                    || names
                        .aliases
                        .get(*u)
                        .is_some_and(|a| a.iter().any(|v| test(v)))
            })
            .map(|(u, _)| u.clone())
            .collect();
        found.sort();
        found
    };
    let exact = matches(true);
    if !exact.is_empty() {
        return exact;
    }
    let fuzzy = matches(false);
    if !fuzzy.is_empty() {
        return fuzzy;
    }
    if chat.contains("@chatroom")
        || chat.starts_with("wxid_")
        || chat.starts_with("gh_")
        || chat.starts_with("biz_")
    {
        return vec![chat.into()];
    }
    vec![]
}
pub async fn resolve_username(db: &DbCache, chat: &str, names: &Names) -> Result<Option<String>> {
    reject_placeholder(chat)?;
    let candidates = matching_usernames(chat, names);
    match candidates.len() {
        0 => Err(crate::Error::new("chat_not_found", "找不到会话").into()),
        1 => {
            reject_placeholder(&candidates[0])?;
            Ok(candidates.into_iter().next())
        }
        _ => {
            let mut rows = Vec::new();
            for username in candidates {
                rows.push(json!({"display_name":names.display(&username), "type":chat_type_of(&username,names),
                    "last_message_time":session_last_timestamp(db,&username).await, "username":username}));
            }
            let mut error =
                crate::Error::new("ambiguous_chat", "多个会话匹配，请使用 username 重试");
            error.hint = Some("使用 details.candidates 中的 username".into());
            error.details = json!({"candidates":rows});
            Err(error.into())
        }
    }
}

// 定位 talker 所在消息分片。
//
// 优化点（对齐 other-wx-cli / 用户反馈）：
// 1. 加密源 mtime 降序：优先热分片，避免先解密冷库
// 2. `shard-meta.json` **按表** 时间窗过滤：since/until 可跳过不重叠分片
// 3. 打开后写回 per-table min/max create_time + Timestamp 表
pub(crate) async fn find_msg_shards(
    db: &DbCache,
    names: &Names,
    username: &str,
    since: Option<i64>,
    until: Option<i64>,
) -> Result<(Vec<MessageShard>, usize)> {
    let table_name = format!("Msg_{:x}", md5::compute(username.as_bytes()));
    if !msg_table_re().is_match(&table_name) {
        return Ok((Vec::new(), 0));
    }

    let mut meta_file = super::shard_meta::load();
    let keys = message_shards(db, names).await;
    let ordered = super::shard_meta::sort_rel_keys_by_mtime(db.db_dir(), &keys);

    let mut scanned = 0usize;
    let mut results: Vec<MessageShard> = Vec::new();
    let mut meta_dirty = false;

    for rel_key in &ordered {
        let src_path = db
            .db_dir()
            .join(rel_key.replace('/', std::path::MAIN_SEPARATOR_STR));
        let src_mtime = super::shard_meta::source_mtime_ns(&src_path);
        let entry = meta_file.shards.get(rel_key);
        if !super::shard_meta::may_overlap(entry, src_mtime, &table_name, since, until) {
            continue;
        }
        if entry
            .map(|e| e.missing_tables.iter().any(|t| t == &table_name))
            .warn_or(false)
            && entry
                .map(|e| e.source_mtime_ns == src_mtime || e.source_mtime_ns == 0)
                .warn_or(false)
        {
            // 上次确认该 talker 表不在此分片，且源文件未变
            continue;
        }

        let opened = match db.open_query_conn(rel_key).await {
            Ok(Some(v)) => v,
            Ok(None) => {
                observe::warn_source("missing_key", rel_key, "消息分片缺少密钥");
                continue;
            }
            Err(e) => {
                let e = crate::Error::from_anyhow(&e);
                observe::warn_source(&e.code, rel_key, &e.message);
                continue;
            }
        };
        scanned += 1;
        let (conn, cache_mode) = opened;
        let tname = table_name.clone();
        let stats: (bool, Option<i64>, Option<i64>, Option<i64>) =
            observe::spawn_blocking(move || {
                let table_exists: bool = conn
                    .query_row(
                        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
                        [&tname],
                        |row| row.get::<_, i64>(0),
                    )
                    .warn_ok()
                    .is_some();
                if !table_exists {
                    return Ok::<_, anyhow::Error>((false, None, None, None));
                }
                let max_ts: Option<i64> = conn
                    .query_row(
                        &format!("SELECT MAX(create_time) FROM [{}]", tname),
                        [],
                        |row| row.get(0),
                    )
                    .warn_ok()
                    .flatten();
                let min_ts: Option<i64> = conn
                    .query_row(
                        &format!("SELECT MIN(create_time) FROM [{}]", tname),
                        [],
                        |row| row.get(0),
                    )
                    .warn_ok()
                    .flatten();
                let shard_start: Option<i64> = conn
                    .query_row("SELECT timestamp FROM Timestamp LIMIT 1", [], |row| {
                        row.get(0)
                    })
                    .warn_ok();
                Ok((true, min_ts, max_ts, shard_start))
            })
            .await??;

        let (exists, min_ts, max_ts, shard_start) = stats;
        if !exists {
            let e = meta_file.shards.entry(rel_key.clone()).or_default();
            if !e.missing_tables.iter().any(|t| t == &table_name) {
                e.missing_tables.push(table_name.clone());
            }
            e.source_mtime_ns = src_mtime;
            meta_dirty = true;
            continue;
        }

        super::shard_meta::record_open(
            &mut meta_file,
            rel_key,
            &src_path,
            &table_name,
            min_ts,
            max_ts,
            shard_start,
        );
        meta_dirty = true;

        // 打开后二次时间窗过滤（meta 可能首次建立）
        if let (Some(s), Some(hi)) = (since, max_ts) {
            if hi < s {
                continue;
            }
        }
        if let (Some(u), Some(lo)) = (until, min_ts.or(shard_start)) {
            if lo > u {
                continue;
            }
        }

        if let Some(ts) = max_ts {
            results.push(MessageShard {
                rel_key: rel_key.clone(),
                path: src_path.clone(),
                table: table_name.clone(),
                max_ts: ts,
                cache_mode,
            });
        }
    }

    if meta_dirty {
        super::shard_meta::save(&meta_file);
    }

    // 按最大时间戳降序排列（最新的优先）
    results.sort_by_key(|s| std::cmp::Reverse(s.max_ts));
    Ok((results, scanned))
}

#[cfg(test)]
pub(crate) fn query_messages(
    db_path: &std::path::Path,
    table: &str,
    chat_username: &str,
    is_group: bool,
    names_map: &HashMap<String, String>,
    group_nicknames: &HashMap<String, String>,
    since: Option<i64>,
    until: Option<i64>,
    msg_type: Option<i64>,
    limit: usize,
    offset: usize,
) -> Result<Vec<Value>> {
    let conn = Connection::open(db_path)?;
    query_messages_conn(
        &conn,
        table,
        chat_username,
        is_group,
        names_map,
        group_nicknames,
        since,
        until,
        None,
        None,
        msg_type,
        limit,
        offset,
    )
}

#[cfg(test)]
pub(crate) fn query_messages_conn(
    conn: &Connection,
    table: &str,
    chat_username: &str,
    is_group: bool,
    names_map: &HashMap<String, String>,
    group_nicknames: &HashMap<String, String>,
    since: Option<i64>,
    until: Option<i64>,
    // create_time < after_ts（向更旧翻页）
    after_ts: Option<i64>,
    // create_time > before_ts（向更新翻页）
    before_ts: Option<i64>,
    msg_type: Option<i64>,
    limit: usize,
    offset: usize,
) -> Result<Vec<Value>> {
    let id2u = load_id2u(conn);

    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(s) = since {
        clauses.push("create_time >= ?".into());
        params.push(Box::new(s));
    }
    if let Some(u) = until {
        clauses.push("create_time <= ?".into());
        params.push(Box::new(u));
    }
    if let Some(a) = after_ts {
        clauses.push("create_time < ?".into());
        params.push(Box::new(a));
    }
    if let Some(b) = before_ts {
        clauses.push("create_time > ?".into());
        params.push(Box::new(b));
    }
    if let Some(t) = msg_type {
        push_msg_type_filter(&mut clauses, &mut params, t);
    }
    let where_clause = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };

    let sql = format!(
        "SELECT local_id, local_type, create_time, real_sender_id,
                message_content, WCDB_CT_message_content
         FROM [{}] {} ORDER BY create_time DESC LIMIT ? OFFSET ?",
        table, where_clause
    );

    params.push(Box::new(limit as i64));
    params.push(Box::new(offset as i64));

    let params_ref: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    let mut stmt = conn.prepare(&sql).inspect_err(|_| observe::warn())?;
    let rows = stmt
        .query_map(params_ref.as_slice(), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                get_content_bytes(row, 4),
                row.get::<_, i64>(5).warn_or(0),
            ))
        })?
        .filter_map(|r| r.warn_ok())
        .collect::<Vec<_>>();

    let mut result = Vec::new();
    for (local_id, local_type, ts, real_sender_id, content_bytes, ct) in rows {
        let content = decompress_message(&content_bytes, ct);
        let sender_username =
            sender_username(real_sender_id, &content, is_group, chat_username, &id2u);
        let sender = sender_label(
            real_sender_id,
            &content,
            is_group,
            chat_username,
            &id2u,
            names_map,
            group_nicknames,
        );
        let text = fmt_content(local_id, local_type, &content, is_group);
        let url = appmsg_url_for_message(local_type, &content);

        let mut msg = json!({
            "timestamp": ts,
            "time": fmt_time(ts, "%Y-%m-%d %H:%M"),
            "sender": sender,
            "content": text,
            "type": fmt_type(local_type),
            "local_id": local_id,
        });
        attach_type_fields(&mut msg, local_type, &content);
        add_sender_identity(
            &mut msg,
            is_group,
            &sender_username,
            names_map,
            group_nicknames,
        );
        if let Some(u) = url {
            msg["url"] = serde_json::Value::String(u);
        }
        result.push(msg);
    }
    Ok(result)
}

#[cfg(test)]
pub(crate) fn push_msg_type_filter(
    clauses: &mut Vec<String>,
    params: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
    msg_type: i64,
) {
    clauses.push("(local_type & 4294967295) = ?".into());
    params.push(Box::new(msg_type));
}

pub(crate) fn load_id2u(conn: &Connection) -> HashMap<i64, String> {
    let mut map = HashMap::new();
    if let Ok(mut stmt) = conn
        .prepare("SELECT rowid, user_name FROM Name2Id")
        .inspect_err(|_| observe::warn())
    {
        let _ = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map(|rows| {
                for r in rows.filter_map(|r| r.warn_ok()) {
                    map.insert(r.0, r.1);
                }
            })
            .inspect_err(|_| observe::warn());
    }
    map
}

pub(crate) async fn load_group_nicknames(
    db: &DbCache,
    chat_username: &str,
) -> Result<HashMap<String, String>> {
    if !chat_username.contains("@chatroom") {
        return Ok(HashMap::new());
    }
    let Some(contact_p) = db.get("contact/contact.db").await? else {
        return Ok(HashMap::new());
    };
    let chat = chat_username.to_string();
    observe::spawn_blocking(move || {
        let conn = contact_p.open()?;
        Ok::<_, anyhow::Error>(load_group_nickname_map_from_conn(&conn, &chat, None))
    })
    .await?
}

pub(crate) fn load_group_nickname_map_from_conn(
    conn: &Connection,
    chat_username: &str,
    targets: Option<&HashSet<String>>,
) -> HashMap<String, String> {
    if !chat_username.contains("@chatroom") {
        return HashMap::new();
    }
    let ext = load_group_ext_buffer(conn, chat_username);

    let owned_targets = if targets.is_none() {
        load_group_member_username_set(conn, chat_username)
    } else {
        None
    };
    let targets = targets.or(owned_targets.as_ref());

    ext.as_deref()
        .map(|buf| parse_group_nickname_map(buf, targets))
        .warn_default()
}

pub(crate) fn room_name_column(conn: &Connection) -> Option<&'static str> {
    let mut stmt = conn.prepare("PRAGMA table_info(chat_room)").warn_ok()?;
    let columns = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .warn_ok()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .warn_ok()?;
    let column = ["username", "chat_room_name", "name"]
        .into_iter()
        .find(|c| columns.iter().any(|s| s == c));
    if column.is_none() {
        observe::warn();
    }
    column
}
pub(crate) fn load_group_ext_buffer(conn: &Connection, chat_username: &str) -> Option<Vec<u8>> {
    let column = room_name_column(conn)?;
    conn.query_row(
        &format!("SELECT ext_buffer FROM chat_room WHERE [{column}]=? LIMIT 1"),
        [chat_username],
        |r| r.get::<_, Option<Vec<u8>>>(0),
    )
    .warn_ok()
    .flatten()
}

pub(crate) fn load_group_member_username_set(
    conn: &Connection,
    chat_username: &str,
) -> Option<HashSet<String>> {
    let column = room_name_column(conn)?;
    let room_id = conn
        .query_row(
            &format!("SELECT id FROM chat_room WHERE [{column}]=?"),
            [chat_username],
            |r| r.get::<_, i64>(0),
        )
        .warn_ok()?;

    if room_id == 0 {
        return None;
    }

    let mut stmt = conn
        .prepare(
            "SELECT c.username
         FROM chatroom_member cm
         LEFT JOIN contact c ON c.id = cm.member_id
         WHERE cm.room_id = ?",
        )
        .warn_ok()?;
    let usernames: HashSet<String> = stmt
        .query_map([room_id], |row| row.get::<_, String>(0))
        .warn_ok()?
        .filter_map(|r| r.warn_ok())
        .filter(|uid| !uid.is_empty())
        .collect();

    if usernames.is_empty() {
        None
    } else {
        Some(usernames)
    }
}

pub(crate) fn is_strong_username_hint(value: &str) -> bool {
    value.starts_with("wxid_")
        || value.ends_with("@chatroom")
        || value.starts_with("gh_")
        || value.contains('@')
}

pub(crate) fn looks_like_username(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    if is_strong_username_hint(value) {
        return true;
    }
    if value.len() < 6 || value.len() > 32 || value.chars().any(char::is_whitespace) {
        return false;
    }
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub(crate) fn pick_member_username(
    strings: &[(u64, String)],
    targets: Option<&HashSet<String>>,
) -> Option<String> {
    if let Some(targets) = targets {
        return strings
            .iter()
            .find(|(_, value)| targets.contains(value))
            .map(|(_, value)| value.clone());
    }

    for field_no in [1u64, 4u64] {
        if let Some((_, value)) = strings
            .iter()
            .find(|(f, value)| *f == field_no && looks_like_username(value))
        {
            return Some(value.clone());
        }
    }

    strings
        .iter()
        .find(|(_, value)| is_strong_username_hint(value))
        .or_else(|| strings.iter().find(|(_, value)| looks_like_username(value)))
        .map(|(_, value)| value.clone())
}

pub(crate) fn pick_group_nickname(strings: &[(u64, String)], username: &str) -> Option<String> {
    let mut best_score = i64::MIN;
    let mut best = String::new();

    for (idx, (field_no, value)) in strings.iter().enumerate() {
        // In current WeChat 4.x ext_buffer member chunks, field 2 is the group
        // card/nickname. Field 4 is often another username-like value such as an
        // inviter/owner and must not be promoted to a nickname.
        if *field_no != 2 {
            continue;
        }
        let value = value.trim();
        if value.is_empty()
            || value == username
            || is_strong_username_hint(value)
            || value.contains('\n')
            || value.contains('\r')
            || value.len() > 64
        {
            continue;
        }

        let mut score = 0i64;
        if !looks_like_username(value) {
            score += 20;
        }
        score += (32usize.saturating_sub(value.len())) as i64;
        score = score * 1000 - idx as i64;

        if score > best_score {
            best_score = score;
            best = value.to_string();
        }
    }

    if best.is_empty() {
        None
    } else {
        Some(best)
    }
}

pub(crate) fn parse_group_nickname_map(
    ext_buffer: &[u8],
    targets: Option<&HashSet<String>>,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if ext_buffer.is_empty() {
        return out;
    }

    for (_, chunk) in proto_len_fields(ext_buffer) {
        let strings = proto_string_fields(chunk);
        if strings.is_empty() {
            continue;
        }
        let Some(username) = pick_member_username(&strings, targets) else {
            continue;
        };
        if out.contains_key(&username) {
            continue;
        }
        if let Some(nickname) = pick_group_nickname(&strings, &username) {
            out.insert(username, nickname);
        }
    }

    out
}

pub(crate) fn contact_display(
    uid: &str,
    nick: &str,
    remark: &str,
    names_map: &HashMap<String, String>,
) -> String {
    if !remark.is_empty() {
        remark.to_string()
    } else if !nick.is_empty() {
        nick.to_string()
    } else {
        names_map
            .get(uid)
            .cloned()
            .unwrap_or_else(|| uid.to_string())
    }
}

pub(crate) fn sender_display(
    username: &str,
    fallback_sender_name: &str,
    names: &HashMap<String, String>,
    group_nicknames: &HashMap<String, String>,
) -> String {
    if username.is_empty() {
        return String::new();
    }
    group_nicknames
        .get(username)
        .filter(|s| !s.is_empty())
        .cloned()
        .or_else(|| names.get(username).cloned())
        .or_else(|| {
            if fallback_sender_name.is_empty() {
                None
            } else {
                Some(fallback_sender_name.to_string())
            }
        })
        .unwrap_or_else(|| username.to_string())
}

pub(crate) fn group_top_senders(
    sender_counts: &HashMap<String, i64>,
    names: &HashMap<String, String>,
    group_nicknames: &HashMap<String, String>,
    limit: usize,
) -> Vec<Value> {
    let mut top_senders: Vec<Value> = sender_counts
        .iter()
        .map(|(username, count)| {
            let mut row = json!({
                "sender": sender_display(username, "", names, group_nicknames),
                "count": count,
            });
            add_sender_identity(&mut row, true, username, names, group_nicknames);
            row
        })
        .collect();
    top_senders.sort_by(|a, b| {
        b["count"]
            .as_i64()
            .warn_or(0)
            .cmp(&a["count"].as_i64().warn_or(0))
            .then_with(|| {
                a["sender"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["sender"].as_str().unwrap_or(""))
            })
    });
    top_senders.truncate(limit);
    top_senders
}

pub(crate) fn sender_username(
    real_sender_id: i64,
    content: &str,
    is_group: bool,
    chat_username: &str,
    id2u: &HashMap<i64, String>,
) -> String {
    let sender_uname = id2u.get(&real_sender_id).cloned().warn_default();
    if !is_group {
        if !sender_uname.is_empty() && sender_uname != chat_username {
            return sender_uname;
        }
        return String::new();
    }
    if !sender_uname.is_empty() && sender_uname != chat_username {
        return sender_uname;
    }
    if content.contains(":\n") {
        return content.split(":\n").next().unwrap_or("").to_string();
    }
    String::new()
}

pub(crate) fn add_sender_identity(
    row: &mut Value,
    is_group: bool,
    username: &str,
    names: &HashMap<String, String>,
    group_nicknames: &HashMap<String, String>,
) {
    if !is_group || username.is_empty() {
        return;
    }
    row["sender_username"] = Value::String(username.to_string());
    row["sender_contact_display"] = Value::String(
        names
            .get(username)
            .cloned()
            .unwrap_or_else(|| username.to_string()),
    );
    row["sender_group_nickname"] =
        Value::String(group_nicknames.get(username).cloned().warn_default());
}

pub(crate) fn sender_label(
    real_sender_id: i64,
    content: &str,
    is_group: bool,
    chat_username: &str,
    id2u: &HashMap<i64, String>,
    names: &HashMap<String, String>,
    group_nicknames: &HashMap<String, String>,
) -> String {
    let sender_uname = id2u.get(&real_sender_id).cloned().warn_default();
    if is_group {
        if !sender_uname.is_empty() && sender_uname != chat_username {
            return sender_display(&sender_uname, "", names, group_nicknames);
        }
        if content.contains(":\n") {
            let raw = content.split(":\n").next().unwrap_or("");
            return sender_display(raw, "", names, group_nicknames);
        }
        return String::new();
    }
    if !sender_uname.is_empty() && sender_uname != chat_username {
        return names.get(&sender_uname).cloned().unwrap_or(sender_uname);
    }
    String::new()
}

// 读取消息内容列（兼容 TEXT 和 BLOB 两种存储类型）
//
// SQLite 中 message_content 在未压缩时为 TEXT，zstd 压缩后为 BLOB。
// rusqlite 的 Vec<u8> FromSql 只接受 BLOB，读 TEXT 会静默返回空。

// WeChat `local_type` 低 32 位（高位常是 WCDB/业务 flag）。

// Agent 稳定英文 slug（与 CLI `--type` 对齐）；未知类型为 `type_<code>`。

// 从 appmsg XML 提取 `<type>` 子类型（57=引用, 6=文件, 5=链接…）。

// 写入 Agent 友好的类型字段（不覆盖已有 `type` 显示名）。

// 解析撤回消息 XML，提取被撤回的内容摘要
// `<sysmsg type="revokemsg"><revokemsg><content>...</content></revokemsg></sysmsg>`

// 解析系统消息 XML（群通知等）

// 从 appmsg XML 中提取链接 URL（优先取 <url>，fallback 到 <url1>）

#[cfg(test)]
mod type_fields_tests {
    use super::{appmsg_type_code, attach_type_fields, type_code, type_id};
    use serde_json::json;

    #[test]
    fn type_code_masks_high_bits() {
        // high flags set (common WCDB pattern)
        let raw = 1i64 | (1i64 << 32);
        assert_eq!(type_code(raw), 1);
        assert_eq!(type_id(raw), "text");
    }

    #[test]
    fn type_id_matches_cli_slugs() {
        assert_eq!(type_id(49), "appmsg");
        assert_eq!(type_id(10002), "revoke");
        assert_eq!(type_id(999), "type_999");
    }

    #[test]
    fn appmsg_type_from_xml() {
        let xml = r#"<msg><appmsg><type>57</type><title>hi</title></appmsg></msg>"#;
        assert_eq!(appmsg_type_code(xml), Some(57));
        assert_eq!(appmsg_type_code("plain text"), None);
    }

    #[test]
    fn attach_type_fields_sets_agent_keys() {
        let mut msg = json!({"type": "链接/文件"});
        let xml = r#"wxid_x:\n<msg><appmsg><type>6</type></appmsg></msg>"#;
        attach_type_fields(&mut msg, 49, xml);
        assert_eq!(msg["type_code"], 49);
        assert_eq!(msg["type_id"], "appmsg");
        assert_eq!(msg["appmsg_type"], 6);
    }
}

#[cfg(test)]
mod timeline_helpers_tests {
    use super::{
        history_can_early_stop, timeline_can_early_stop, timeline_per_chat, timeline_session_cap,
        timeline_top_needed_min_ts,
    };

    #[test]
    fn history_early_stop_requires_next_shard_colder_than_heap_floor() {
        // needed=2, heap full, next shard max still hot → must NOT stop
        assert!(!history_can_early_stop(2, 2, Some(10), Some(99)));
        // next shard strictly colder → safe
        assert!(history_can_early_stop(2, 2, Some(100), Some(99)));
        // no more shards → stop
        assert!(history_can_early_stop(2, 2, Some(100), None));
        // heap not full → never
        assert!(!history_can_early_stop(3, 2, Some(100), Some(1)));
    }

    #[test]
    fn session_cap_bounds_and_scales_with_needed() {
        assert_eq!(timeline_session_cap(1), 8);
        assert_eq!(timeline_session_cap(10), 20);
        assert_eq!(timeline_session_cap(1000), 48);
        assert!(timeline_session_cap(50) <= 48);
        assert!(timeline_session_cap(50) >= 8);
    }

    #[test]
    fn per_chat_bounds() {
        assert_eq!(timeline_per_chat(1), 10);
        assert_eq!(timeline_per_chat(40), 20);
        assert_eq!(timeline_per_chat(1000), 80);
    }

    #[test]
    fn top_needed_min_ts_requires_full_heap() {
        let ts = [100, 90, 80, 70];
        assert_eq!(timeline_top_needed_min_ts(&ts, 3), Some(80));
        assert_eq!(timeline_top_needed_min_ts(&ts, 5), None);
        assert_eq!(timeline_top_needed_min_ts(&[], 1), None);
    }

    #[test]
    fn early_stop_only_when_heap_full_and_remaining_colder() {
        assert!(!timeline_can_early_stop(10, 5, Some(100), 50));
        assert!(!timeline_can_early_stop(10, 10, None, 50));
        // remaining session still as hot as heap min → cannot stop
        assert!(!timeline_can_early_stop(10, 10, Some(100), 100));
        // remaining strictly colder than heap floor → stop
        assert!(timeline_can_early_stop(10, 10, Some(100), 99));
    }
}

#[cfg(test)]
mod appmsg_tests {
    use super::*;

    #[test]
    fn parse_forwarded_chat_record_expands_record_items() {
        let xml = r#"
<msg>
  <appmsg appid="" sdkver="0">
    <title>群聊的聊天记录</title>
    <des>张三: 早上好
李四: 收到</des>
    <type>19</type>
    <recorditem>&lt;recordinfo&gt;&lt;datalist count="2"&gt;&lt;dataitem datatype="1"&gt;&lt;sourcename&gt;张三&lt;/sourcename&gt;&lt;sourcetime&gt;1710000000&lt;/sourcetime&gt;&lt;datadesc&gt;早上好 &amp;amp; coffee&lt;/datadesc&gt;&lt;/dataitem&gt;&lt;dataitem datatype="2"&gt;&lt;sourcename&gt;李四&lt;/sourcename&gt;&lt;sourcetime&gt;1710000060&lt;/sourcetime&gt;&lt;datafmt&gt;图片&lt;/datafmt&gt;&lt;datadesc&gt;[图片]&lt;/datadesc&gt;&lt;/dataitem&gt;&lt;/datalist&gt;&lt;/recordinfo&gt;</recorditem>
  </appmsg>
</msg>
        "#;

        assert_eq!(
            parse_appmsg(xml).as_deref(),
            Some(
                "[合并聊天记录] 群聊的聊天记录 (2条)\n  - 张三: 早上好 & coffee\n  - 李四: [图片]"
            )
        );
    }

    #[test]
    fn parse_file_appmsg_includes_attachment_metadata() {
        let xml = r#"
<msg>
  <appmsg appid="" sdkver="0">
    <title>report.pdf</title>
    <type>6</type>
    <appattach>
      <totallen>1536</totallen>
      <fileext>pdf</fileext>
    </appattach>
    <md5>abcdef123456</md5>
  </appmsg>
</msg>
        "#;

        assert_eq!(
            parse_appmsg(xml).as_deref(),
            Some("[文件] report.pdf (1.5 KB, pdf)")
        );
    }

    #[test]
    fn parse_quote_appmsg_reads_refermsg_content() {
        let xml = r#"
<msg>
  <appmsg appid="" sdkver="0">
    <title>我也没有用ai啊</title>
    <type>57</type>
    <content />
    <refermsg>
      <type>1</type>
      <displayname>不再熬夜</displayname>
      <content>昨天用 claude 爬小红书数据来着</content>
    </refermsg>
  </appmsg>
</msg>
        "#;

        assert_eq!(
            parse_appmsg(xml).as_deref(),
            Some("[引用] 我也没有用ai啊\n  \u{21b3} 不再熬夜: 昨天用 claude 爬小红书数据来着")
        );
    }

    #[test]
    fn query_messages_filters_appmsg_by_base_type() {
        let path = temp_db_path("query_messages_filters_appmsg_by_base_type");
        {
            let conn = Connection::open(&path).expect("open temp db");
            conn.execute(
                "CREATE TABLE Msg_test (
                    local_id INTEGER,
                    local_type INTEGER,
                    create_time INTEGER,
                    real_sender_id INTEGER,
                    message_content TEXT,
                    WCDB_CT_message_content INTEGER
                )",
                [],
            )
            .expect("create message table");
            conn.execute(
                "INSERT INTO Msg_test VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    1_i64,
                    ((57_i64) << 32) | 49_i64,
                    1775146911_i64,
                    0_i64,
                    r#"<msg><appmsg><title>我也没有用ai啊</title><type>57</type><content /><refermsg><displayname>不再熬夜</displayname><content>昨天用 claude 爬小红书数据来着</content></refermsg></appmsg></msg>"#,
                    0_i64
                ],
            )
            .expect("insert quote message");
        }

        let rows = query_messages(
            &path,
            "Msg_test",
            "wxid_r605h38n08mv22",
            false,
            &HashMap::new(),
            &HashMap::new(),
            None,
            None,
            Some(49),
            10,
            0,
        )
        .expect("query messages");

        let _ = std::fs::remove_file(&path);

        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["content"].as_str(),
            Some("[引用] 我也没有用ai啊\n  \u{21b3} 不再熬夜: 昨天用 claude 爬小红书数据来着")
        );
    }

    #[test]
    fn query_messages_includes_stable_group_sender_identity() {
        let path = temp_db_path("query_messages_includes_stable_group_sender_identity");
        {
            let conn = Connection::open(&path).expect("open temp db");
            conn.execute(
                "CREATE TABLE Name2Id (
                    user_name TEXT
                )",
                [],
            )
            .expect("create Name2Id table");
            conn.execute(
                "INSERT INTO Name2Id(rowid, user_name) VALUES (?1, ?2)",
                rusqlite::params![42_i64, "wxid_alice"],
            )
            .expect("insert Name2Id row");
            conn.execute(
                "CREATE TABLE Msg_test (
                    local_id INTEGER,
                    local_type INTEGER,
                    create_time INTEGER,
                    real_sender_id INTEGER,
                    message_content TEXT,
                    WCDB_CT_message_content INTEGER
                )",
                [],
            )
            .expect("create message table");
            conn.execute(
                "INSERT INTO Msg_test VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![1_i64, 1_i64, 1775146911_i64, 42_i64, "hello", 0_i64],
            )
            .expect("insert text message");
        }

        let names = HashMap::from([("wxid_alice".to_string(), "Alice Contact".to_string())]);
        let group_nicknames = HashMap::from([("wxid_alice".to_string(), "同名".to_string())]);
        let rows = query_messages(
            &path,
            "Msg_test",
            "123@chatroom",
            true,
            &names,
            &group_nicknames,
            None,
            None,
            None,
            10,
            0,
        )
        .expect("query messages");

        let _ = std::fs::remove_file(&path);

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["sender"].as_str(), Some("同名"));
        assert_eq!(rows[0]["sender_username"].as_str(), Some("wxid_alice"));
        assert_eq!(
            rows[0]["sender_contact_display"].as_str(),
            Some("Alice Contact")
        );
        assert_eq!(rows[0]["sender_group_nickname"].as_str(), Some("同名"));
    }

    #[test]
    fn search_in_table_includes_stable_group_sender_identity() {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute(
            "CREATE TABLE Name2Id (
                user_name TEXT
            )",
            [],
        )
        .expect("create Name2Id table");
        conn.execute(
            "INSERT INTO Name2Id(rowid, user_name) VALUES (?1, ?2)",
            rusqlite::params![42_i64, "wxid_alice"],
        )
        .expect("insert Name2Id row");
        conn.execute(
            "CREATE TABLE Msg_test (
                local_id INTEGER,
                local_type INTEGER,
                create_time INTEGER,
                real_sender_id INTEGER,
                message_content TEXT,
                WCDB_CT_message_content INTEGER
            )",
            [],
        )
        .expect("create message table");
        conn.execute(
            "INSERT INTO Msg_test VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![1_i64, 1_i64, 1775146911_i64, 42_i64, "needle", 0_i64],
        )
        .expect("insert text message");

        let names = HashMap::from([("wxid_alice".to_string(), "Alice Contact".to_string())]);
        let group_nicknames = HashMap::from([("wxid_alice".to_string(), "同名".to_string())]);
        let rows = search_in_table(
            &conn,
            "Msg_test",
            "123@chatroom",
            true,
            &names,
            &group_nicknames,
            "needle",
            None,
            None,
            None,
            10,
        )
        .expect("search messages");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["sender"].as_str(), Some("同名"));
        assert_eq!(rows[0]["sender_username"].as_str(), Some("wxid_alice"));
        assert_eq!(
            rows[0]["sender_contact_display"].as_str(),
            Some("Alice Contact")
        );
        assert_eq!(rows[0]["sender_group_nickname"].as_str(), Some("同名"));
    }

    // q_attachments 是异步 + 依赖 DbCache，无法直接 unit-test 整条 pipeline。
    // 这里锁住 attachment row 复用 `add_sender_identity` 后的最终 JSON 形状：
    // 两个 group nickname 同为 "同名" 的成员，attachment 行可以通过 sender_username 区分。
    #[test]
    fn attachment_row_gets_stable_group_sender_identity_via_helper() {
        let names: HashMap<String, String> = HashMap::from([
            ("wxid_alice".to_string(), "Alice Contact".to_string()),
            ("wxid_bob".to_string(), "Bob Contact".to_string()),
        ]);
        let group_nicknames: HashMap<String, String> = HashMap::from([
            ("wxid_alice".to_string(), "同名".to_string()),
            ("wxid_bob".to_string(), "同名".to_string()),
        ]);

        let mut alice_row = json!({
            "attachment_id": "abc",
            "kind": "image",
            "type": "Image",
            "local_id": 1,
            "timestamp": 1775146911,
            "time": "2026-04-30 12:00",
            "sender": "同名",
        });
        add_sender_identity(&mut alice_row, true, "wxid_alice", &names, &group_nicknames);
        assert_eq!(alice_row["sender"].as_str(), Some("同名"));
        assert_eq!(alice_row["sender_username"].as_str(), Some("wxid_alice"));
        assert_eq!(
            alice_row["sender_contact_display"].as_str(),
            Some("Alice Contact")
        );
        assert_eq!(alice_row["sender_group_nickname"].as_str(), Some("同名"));

        let mut bob_row = json!({
            "attachment_id": "def",
            "kind": "image",
            "type": "Image",
            "local_id": 2,
            "timestamp": 1775146922,
            "time": "2026-04-30 12:00",
            "sender": "同名",
        });
        add_sender_identity(&mut bob_row, true, "wxid_bob", &names, &group_nicknames);
        assert_eq!(bob_row["sender_username"].as_str(), Some("wxid_bob"));
        // 同样 sender_group_nickname 都是 "同名"，但 sender_username 能区分
        assert_ne!(
            alice_row["sender_username"], bob_row["sender_username"],
            "sender_username 必须区分两位同名成员"
        );

        // 非群 chat 不该追加 identity 字段（行为对齐 history/search/new-messages）
        let mut private_row = json!({"attachment_id": "ghi", "sender": ""});
        add_sender_identity(
            &mut private_row,
            false,
            "wxid_alice",
            &names,
            &group_nicknames,
        );
        assert!(private_row.get("sender_username").is_none());
        assert!(private_row.get("sender_contact_display").is_none());
        assert!(private_row.get("sender_group_nickname").is_none());

        // group 但 sender_username 解析为空（非常老的格式、id2u 没命中、content 也没 wxid_xxx:\n 前缀）：
        // 不要伪造空字段，整段 identity 也不追加
        let mut unknown_row = json!({"attachment_id": "jkl", "sender": ""});
        add_sender_identity(&mut unknown_row, true, "", &names, &group_nicknames);
        assert!(unknown_row.get("sender_username").is_none());
        assert!(unknown_row.get("sender_contact_display").is_none());
        assert!(unknown_row.get("sender_group_nickname").is_none());
    }

    #[test]
    fn search_in_table_filters_appmsg_by_base_type() {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute(
            "CREATE TABLE Msg_test (
                local_id INTEGER,
                local_type INTEGER,
                create_time INTEGER,
                real_sender_id INTEGER,
                message_content TEXT,
                WCDB_CT_message_content INTEGER
            )",
            [],
        )
        .expect("create message table");
        conn.execute(
            "INSERT INTO Msg_test VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                1_i64,
                ((57_i64) << 32) | 49_i64,
                1775146911_i64,
                0_i64,
                r#"<msg><appmsg><title>我也没有用ai啊</title><type>57</type><content /><refermsg><displayname>不再熬夜</displayname><content>昨天用 claude 爬小红书数据来着</content></refermsg></appmsg></msg>"#,
                0_i64
            ],
        )
        .expect("insert quote message");

        let rows = search_in_table(
            &conn,
            "Msg_test",
            "wxid_r605h38n08mv22",
            false,
            &HashMap::new(),
            &HashMap::new(),
            "claude",
            None,
            None,
            Some(49),
            10,
        )
        .expect("search messages");

        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["content"].as_str(),
            Some("[引用] 我也没有用ai啊\n  \u{21b3} 不再熬夜: 昨天用 claude 爬小红书数据来着")
        );
    }

    #[test]
    fn search_in_table_matches_decompressed_formatted_appmsg_content() {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute(
            "CREATE TABLE Msg_test (
                local_id INTEGER,
                local_type INTEGER,
                create_time INTEGER,
                real_sender_id INTEGER,
                message_content BLOB,
                WCDB_CT_message_content INTEGER
            )",
            [],
        )
        .expect("create message table");
        let xml = r#"<msg><appmsg><title>我也没有用ai啊</title><type>57</type><content /><refermsg><displayname>不再熬夜</displayname><content>昨天用 claude 爬小红书数据来着</content></refermsg></appmsg></msg>"#;
        let compressed = zstd::encode_all(xml.as_bytes(), 0).expect("compress appmsg xml");
        conn.execute(
            "INSERT INTO Msg_test VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                1_i64,
                ((57_i64) << 32) | 49_i64,
                1775146911_i64,
                0_i64,
                compressed,
                4_i64
            ],
        )
        .expect("insert compressed quote message");

        let rows = search_in_table(
            &conn,
            "Msg_test",
            "wxid_r605h38n08mv22",
            false,
            &HashMap::new(),
            &HashMap::new(),
            "claude",
            None,
            None,
            Some(49),
            10,
        )
        .expect("search messages");

        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["content"].as_str(),
            Some("[引用] 我也没有用ai啊\n  \u{21b3} 不再熬夜: 昨天用 claude 爬小红书数据来着")
        );
    }

    fn temp_db_path(name: &str) -> std::path::PathBuf {
        let unique = format!(
            "wx-cli-{}-{}-{}.db",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock before unix epoch")
                .as_nanos()
        );
        std::env::temp_dir().join(unique)
    }
}

pub(crate) fn fmt_time(ts: i64, fmt: &str) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|dt| dt.format(fmt).to_string())
        .unwrap_or_else(|| ts.to_string())
}

// ─── 新增命令查询函数 ──────────────────────────────────────────────────────────

// 查询有未读消息的会话
//
// `filter`：按 chat_type 过滤，None 或空 Vec 等价于 "all"。
// 可选值：`private` / `group` / `official` / `folded` / `all`。
// 多选支持在 CLI 层用逗号分隔后传入多个元素。

// 查询群成员：优先从 contact.db 的 chatroom_member/chat_room 表获取完整列表，
// 若表不存在则退化为从消息记录聚合有发言记录的成员

// 查询新消息：以 session.db 的 last_timestamp 作为 inbox 索引，
// 只查询 last_timestamp > state[username] 的会话，精确且高效

// 查询收藏内容（favorite/favorite.db 的 fav_db_item 表）

// 聊天统计：消息总数、类型分布、发言排行、24小时分布

// 查询朋友圈互动通知（点赞 + 评论），对应微信 app 右上角的红点入口。
// 空 `content` 是点赞，非空是评论正文。

// 朋友圈扫描的硬上限：单次查询最多解析这么多行 SnsTimeLine，
// 防止用户传超大 limit 或者底层数据异常时把 daemon 卡住。
// 当前账号 ~10k+ 帖子，5w 上限留足缓冲。
const SNS_MAX_LIMIT: usize = 10_000;
const SNS_MAX_SCAN: usize = 50_000;

// 转义 SQL LIKE 模式中的元字符。配合 `ESCAPE '\\'` 使用。
// 反斜杠必须最先转义，否则后续替换出的 `\%` / `\_` 会被再次吞掉。
pub(crate) fn escape_like_pattern(s: &str) -> String {
    s.replace('\\', r"\\")
        .replace('%', r"\%")
        .replace('_', r"\_")
}

pub(crate) fn xml_child<'a, 'input>(node: Node<'a, 'input>, tag: &str) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|child| child.is_element() && child.has_tag_name(tag))
}

pub(crate) fn xml_text<'a, 'input>(node: Option<Node<'a, 'input>>) -> Option<String> {
    node.and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn xml_attr<'a, 'input>(node: Option<Node<'a, 'input>>, attr: &str) -> Option<String> {
    node.and_then(|n| n.attribute(attr))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn insert_media_string(
    out: &mut serde_json::Map<String, Value>,
    key: &str,
    value: Option<String>,
) {
    if let Some(value) = value {
        out.insert(key.to_string(), Value::String(value));
    }
}

pub(crate) fn insert_media_i64(
    out: &mut serde_json::Map<String, Value>,
    key: &str,
    value: Option<i64>,
) {
    if let Some(value) = value {
        out.insert(key.to_string(), Value::from(value));
    }
}

// 从已经定位到的 `<TimelineObject>` 节点里抽 `<mediaList>/<media>` 数组。
// 字段名与 artifacts 仓库 `wechat_sns_dump.py::_parse_media` 对齐，
// 便于跨实现 diff。缺失字段直接省略（不输出 null），供下游代理图片 / 离线渲染。

// 从 `SnsTimeLine.content` 整段 XML 抽 media[]。仅供单测使用 —— 生产路径走
// `parse_post_xml`，那边已经把整份 doc parse 一次直接复用 timeline 节点。
// SnsTimeLine 行解析产物。不含 display name（依赖 Names，需要出 spawn_blocking 再补）。
pub(crate) struct ParsedPost {
    tid: i64,
    create_time: i64,
    author_username: String,
    content: String,
    media: Vec<Value>,
    location: String,
}

// 纯 XML 解析，无 Names 依赖，可以在 spawn_blocking 里跑。
// user_name_column 为空时从 TimelineObject/<username> 兜底（转发帖）。
//
// 单 roxmltree DOM 解析一次出全部字段（createTime / contentDesc / username / media / location），
// 取代旧版 regex + DOM 双解析。XML entity 解码（`&lt;` / `&amp;` 等）由 roxmltree 自动处理，
// 旧版 `extract_xml_text` 是字符串扫描不解码 —— 因此 `content` / `location` / `username` 字段
// 现在会输出解码后的文本，对下游是更正确的语义。
// 如果 XML 已损坏到无法 DOM parse，或缺少 `TimelineObject`，则退回轻量 string
// fallback，尽量保住 createTime / contentDesc / username / location，避免一条帖子
// 因为局部坏 XML 被整体打成零值，影响排序 / 搜索 / 作者过滤语义。

// 查询朋友圈时间线：按时间/作者筛选。用于浏览自己或好友的朋友圈。

// 搜索朋友圈全文：在 contentDesc（正文）里匹配 keyword，可叠加时间 / 作者过滤。

// ─── 公众号文章查询 ───────────────────────────────────────────────────────────

// 一条公众号文章的解析产物
#[derive(Debug)]
pub(crate) struct BizArticle {
    // 接收该推送的时间戳（即消息的 create_time）
    recv_time: i64,
    // 公众号 username
    account_username: String,
    // 文章标题
    title: String,
    // 文章链接
    url: String,
    // 摘要
    digest: String,
    // 封面图
    cover: String,
    // 文章发布时间（pub_time，单位秒）
    pub_time: i64,
}

// 从 biz_message 表的单条 XML 解析出全部 article items

// 提取 CDATA 或普通文本内容： `<tag><![CDATA[...]]></tag>` 或 `<tag>...</tag>`
//
// 注意: 内容匹配到 `</tag>` 之前的内容。CDATA 块中的 "]]"已在 "]]\x3e" 之前，
// 所以 inner 为 `<![CDATA[content]]>` 或 `<![CDATA[content]]` （如果 ">" 被 close tag 吸掉）

// 查询公众号文章推送（biz_message_*.db 分片）
//
// 每条消息可能包含多篇文章（多图文推送）。返回所有文章展开就的平底列表。

// ─── 附件（当前先支持图片）查询与提取 ─────────────────────────────────
//
// 设计要点：
// - `q_attachments` 只走 `Msg_<chat_md5>` 表，按 `local_type & 0xFFFFFFFF IN (...)` 过滤
//   出附件消息行，再编出 `attachment_id`。**不**去翻 `message_resource.db`，因为列出动作
//   要可枚举几千条；resource lookup 留到 `q_extract` 才做。
// - `q_extract` 走完整链：`AttachmentId` → `message_resource.db` 查 md5 →
//   `<wxchat_base>/msg/attach/...` 找 .dat → 按 magic 分发到 v1/v2 decoder → 写盘。
// - V2 image AES key 通过 `image_key::default_provider()` 拿（codex 后续填实现）。
//   缺 key 时 V2 解码会返回明确错误，CLI 直接抛给用户。

// 列出某会话内的附件消息（当前仅 image）。返回每条的 `attachment_id`，
// 后续传给 `Extract` 才真正读 message_resource.db + 解密 .dat。

// 解码 attachment_id → 查 message_resource.db → 找本地 .dat → 解密 → 写盘。

// 解析 `kinds` 参数到 `(AttachmentKind, lo32_local_type)` 列表。
// 当前只支持 image；命令名保留成 `attachments` 是为了后续扩到其他附件类型时不 break CLI。

#[cfg(test)]
mod biz_tests {
    use super::*;

    #[test]
    fn extract_cdata_normal() {
        let xml = "<title><![CDATA[TencentResearch]]></title>";
        assert_eq!(extract_cdata(xml, "title"), Some("TencentResearch".into()));
    }

    #[test]
    fn extract_cdata_empty() {
        let xml = "<cover><![CDATA[]]></cover>";
        assert_eq!(extract_cdata(xml, "cover"), None);
    }

    #[test]
    fn extract_cdata_url() {
        let xml = "<url><![CDATA[http://mp.weixin.qq.com/s?__biz=abc&mid=123]]></url>";
        let result = extract_cdata(xml, "url");
        assert!(result.is_some());
        let url = result.unwrap();
        assert!(url.starts_with("http://mp.weixin.qq.com"));
        assert!(!url.contains("CDATA"));
    }

    #[test]
    fn extract_cdata_no_cdata_wrapper() {
        let xml = "<pub_time>1700000000</pub_time>";
        assert_eq!(extract_cdata(xml, "pub_time"), Some("1700000000".into()));
    }

    #[test]
    fn parse_biz_xml_items_single_article() {
        let xml = r#"<msg><appmsg><mmreader><category><item>
            <title><![CDATA[Test Article Title]]></title>
            <url><![CDATA[http://mp.weixin.qq.com/s?test=1]]></url>
            <digest><![CDATA[Test Digest]]></digest>
            <cover><![CDATA[https://example.com/cover.jpg]]></cover>
            <pub_time>1700000000</pub_time>
        </item></category></mmreader></appmsg></msg>"#;

        let items = parse_biz_xml_items(1699999999, "gh_test123", xml);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Test Article Title");
        assert_eq!(items[0].url, "http://mp.weixin.qq.com/s?test=1");
        assert_eq!(items[0].digest, "Test Digest");
        assert_eq!(items[0].pub_time, 1700000000);
        assert_eq!(items[0].account_username, "gh_test123");
    }

    #[test]
    fn parse_biz_xml_items_skips_no_url() {
        let xml = r#"<msg><mmreader><category><item>
            <title><![CDATA[Has Title No URL]]></title>
            <url><![CDATA[]]></url>
            <pub_time>1700000001</pub_time>
        </item></category></mmreader></msg>"#;
        let items = parse_biz_xml_items(1700000001, "gh_test", xml);
        assert_eq!(items.len(), 0);
    }

    #[test]
    fn parse_biz_xml_items_multi_article() {
        let xml = r#"<msg><mmreader><category>
        <item>
            <title><![CDATA[Article 1]]></title>
            <url><![CDATA[http://mp.weixin.qq.com/s?a=1]]></url>
            <pub_time>1700000010</pub_time>
        </item>
        <item>
            <title><![CDATA[Article 2]]></title>
            <url><![CDATA[http://mp.weixin.qq.com/s?a=2]]></url>
            <pub_time>1700000020</pub_time>
        </item>
        </category></mmreader></msg>"#;
        let items = parse_biz_xml_items(1700000000, "gh_multi", xml);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Article 1");
        assert_eq!(items[1].title, "Article 2");
    }

    #[test]
    fn parse_biz_xml_items_pub_time_fallback() {
        // When pub_time is missing, should fall back to recv_time
        let xml = r#"<item>
            <title><![CDATA[No PubTime]]></title>
            <url><![CDATA[http://mp.weixin.qq.com/s?x=1]]></url>
        </item>"#;
        let items = parse_biz_xml_items(1700000099, "gh_fallback", xml);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].pub_time, 1700000099); // falls back to recv_time
    }
}

#[cfg(test)]
mod group_nickname_tests {
    use super::*;

    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                return out;
            }
        }
    }

    fn len_field(field_no: u64, bytes: &[u8]) -> Vec<u8> {
        let mut out = varint((field_no << 3) | 2);
        out.extend(varint(bytes.len() as u64));
        out.extend(bytes);
        out
    }

    fn string_field(field_no: u64, value: &str) -> Vec<u8> {
        len_field(field_no, value.as_bytes())
    }

    fn member_chunk(username: &str, group_nickname: &str) -> Vec<u8> {
        let mut member = Vec::new();
        member.extend(string_field(1, username));
        member.extend(string_field(2, group_nickname));
        len_field(1, &member)
    }

    #[test]
    fn parses_group_nickname_member_chunks() {
        let mut ext_buffer = Vec::new();
        ext_buffer.extend(member_chunk("wxid_alice", "Alice In Group"));
        ext_buffer.extend(member_chunk("bob_123456", "Bob Card"));

        let nicknames = parse_group_nickname_map(&ext_buffer, None);

        assert_eq!(
            nicknames.get("wxid_alice").map(String::as_str),
            Some("Alice In Group")
        );
        assert_eq!(
            nicknames.get("bob_123456").map(String::as_str),
            Some("Bob Card")
        );
    }

    #[test]
    fn target_filter_anchors_member_username_choice() {
        let mut member = Vec::new();
        member.extend(string_field(3, "candidate_name"));
        member.extend(string_field(4, "wxid_target"));
        member.extend(string_field(2, "Target Card"));
        let ext_buffer = len_field(1, &member);
        let targets = HashSet::from(["wxid_target".to_string()]);

        let nicknames = parse_group_nickname_map(&ext_buffer, Some(&targets));

        assert_eq!(
            nicknames.get("wxid_target").map(String::as_str),
            Some("Target Card")
        );
        assert!(!nicknames.contains_key("candidate_name"));
    }

    #[test]
    fn ignores_non_card_string_fields_as_group_nicknames() {
        let mut ext_buffer = Vec::new();

        let mut member_without_card = Vec::new();
        member_without_card.extend(string_field(1, "wxid_alice"));
        member_without_card.extend(string_field(4, "owner_or_inviter"));
        ext_buffer.extend(len_field(1, &member_without_card));

        let mut member_with_card = Vec::new();
        member_with_card.extend(string_field(1, "wxid_bob"));
        member_with_card.extend(string_field(2, "Bob In Group"));
        member_with_card.extend(string_field(4, "owner_or_inviter"));
        ext_buffer.extend(len_field(1, &member_with_card));

        let nicknames = parse_group_nickname_map(&ext_buffer, None);

        assert!(!nicknames.contains_key("wxid_alice"));
        assert_eq!(
            nicknames.get("wxid_bob").map(String::as_str),
            Some("Bob In Group")
        );
    }

    #[test]
    fn group_top_senders_keeps_duplicate_display_names_separate() {
        let sender_counts =
            HashMap::from([("wxid_alice".to_string(), 7), ("wxid_bob".to_string(), 3)]);
        let names = HashMap::from([
            ("wxid_alice".to_string(), "Alice Contact".to_string()),
            ("wxid_bob".to_string(), "Bob Contact".to_string()),
        ]);
        let group_nicknames = HashMap::from([
            ("wxid_alice".to_string(), "同名".to_string()),
            ("wxid_bob".to_string(), "同名".to_string()),
        ]);

        let top = group_top_senders(&sender_counts, &names, &group_nicknames, 10);

        assert_eq!(top.len(), 2);
        assert_eq!(top[0]["sender"].as_str(), Some("同名"));
        assert_eq!(top[0]["sender_username"].as_str(), Some("wxid_alice"));
        assert_eq!(
            top[0]["sender_contact_display"].as_str(),
            Some("Alice Contact")
        );
        assert_eq!(top[0]["sender_group_nickname"].as_str(), Some("同名"));
        assert_eq!(top[0]["count"].as_i64(), Some(7));
        assert_eq!(top[1]["sender"].as_str(), Some("同名"));
        assert_eq!(top[1]["sender_username"].as_str(), Some("wxid_bob"));
        assert_eq!(
            top[1]["sender_contact_display"].as_str(),
            Some("Bob Contact")
        );
        assert_eq!(top[1]["sender_group_nickname"].as_str(), Some("同名"));
        assert_eq!(top[1]["count"].as_i64(), Some(3));
    }
}

#[cfg(test)]
mod sns_tests {
    use super::*;

    fn make_post_xml(
        create_time: &str,
        desc: &str,
        username_tag: Option<&str>,
        media: usize,
        location: Option<&str>,
    ) -> String {
        let username = username_tag
            .map(|u| format!("<username>{}</username>", u))
            .unwrap_or_default();
        let media_tags = "<media><type>2</type></media>".repeat(media);
        let content_object = if media > 0 {
            format!(
                "<ContentObject><mediaList>{}</mediaList></ContentObject>",
                media_tags
            )
        } else {
            String::new()
        };
        let loc = location
            .map(|p| format!(r#"<location poiName="{}" longitude="0" latitude="0" />"#, p))
            .unwrap_or_default();
        format!(
            "<TimelineObject>{}<createTime>{}</createTime><contentDesc>{}</contentDesc>{}{}</TimelineObject>",
            username, create_time, desc, content_object, loc
        )
    }

    #[test]
    fn parse_uses_user_name_column_when_present() {
        let xml = make_post_xml("1700000000", "hello", Some("wxid_xml"), 0, None);
        let p = parse_post_xml(1, "wxid_column", &xml);
        assert_eq!(p.author_username, "wxid_column");
        assert_eq!(p.create_time, 1700000000);
        assert_eq!(p.content, "hello");
        assert_eq!(p.media.len(), 0);
        assert_eq!(p.location, "");
    }

    #[test]
    fn parse_falls_back_to_xml_username_when_column_empty() {
        let xml = make_post_xml("1700000001", "world", Some("wxid_xml_only"), 0, None);
        let p = parse_post_xml(2, "", &xml);
        assert_eq!(p.author_username, "wxid_xml_only");
    }

    #[test]
    fn parse_handles_missing_create_time() {
        let xml = "<TimelineObject><contentDesc>x</contentDesc></TimelineObject>";
        let p = parse_post_xml(3, "wxid", xml);
        assert_eq!(p.create_time, 0);
        assert_eq!(p.content, "x");
    }

    #[test]
    fn parse_counts_media_and_extracts_location() {
        let xml = make_post_xml("1700000002", "post", None, 3, Some("Wuxi"));
        let p = parse_post_xml(4, "wxid", &xml);
        assert_eq!(p.media.len(), 3);
        assert_eq!(p.location, "Wuxi");
    }

    #[test]
    fn parse_when_both_column_and_xml_username_empty_returns_empty_author() {
        let xml = "<TimelineObject><createTime>1700000003</createTime><contentDesc>orphan</contentDesc></TimelineObject>";
        let p = parse_post_xml(5, "", xml);
        assert_eq!(p.author_username, "");
    }

    #[test]
    fn parse_decodes_xml_entities_in_content() {
        // 单 DOM 解析的副作用：roxmltree 自动把 &lt; / &amp; / &quot; 等还原成原字符；
        // 旧版 extract_xml_text 字符串扫描不解码，会把 "&lt;world&gt;" 原样输出。
        // 新版语义对下游更正确（拿到的就是用户真实内容），把这个行为锁进测试。
        let xml = "<TimelineObject><contentDesc>Hello &lt;world&gt; &amp; friends</contentDesc></TimelineObject>";
        let p = parse_post_xml(6, "wxid", xml);
        assert_eq!(p.content, "Hello <world> & friends");
    }

    #[test]
    fn parse_malformed_xml_falls_back_to_string_fields_when_column_present() {
        let xml = "<TimelineObject><createTime>1700000007</createTime><contentDesc>A &amp; B</contentDesc><location poiName=\"Wuxi &amp; Lake\" /><not valid xml";
        let p = parse_post_xml(7, "wxid_fallback", xml);
        assert_eq!(p.create_time, 1700000007);
        assert_eq!(p.content, "A & B");
        assert_eq!(p.author_username, "wxid_fallback");
        assert!(p.media.is_empty());
        assert_eq!(p.location, "Wuxi & Lake");
    }

    #[test]
    fn parse_malformed_xml_can_still_use_xml_username_when_column_empty() {
        let xml = "<TimelineObject><createTime>1700000008</createTime><contentDesc>broken</contentDesc><username>wxid_xml_only</username><not valid xml";
        let p = parse_post_xml(8, "", xml);
        assert_eq!(p.create_time, 1700000008);
        assert_eq!(p.content, "broken");
        assert_eq!(p.author_username, "wxid_xml_only");
        assert!(p.media.is_empty());
    }

    #[test]
    fn parse_without_timeline_object_falls_back_to_string_fields() {
        let xml = "<SnsDataItem><createTime>1700000009</createTime><contentDesc>still here</contentDesc><username>wxid_outer</username></SnsDataItem>";
        let p = parse_post_xml(9, "", xml);
        assert_eq!(p.create_time, 1700000009);
        assert_eq!(p.content, "still here");
        assert_eq!(p.author_username, "wxid_outer");
        assert!(p.media.is_empty());
    }

    #[test]
    fn escape_like_pattern_escapes_backslash_first() {
        // 反斜杠必须在 % / _ 之前转义；否则后面塞进去的 \% / \_ 会被再次双转义吃掉
        assert_eq!(escape_like_pattern("a\\b"), "a\\\\b");
        assert_eq!(escape_like_pattern("100%"), "100\\%");
        assert_eq!(escape_like_pattern("foo_bar"), "foo\\_bar");
    }

    #[test]
    fn escape_like_pattern_combined() {
        // \%_ 三个元字符同时出现
        let escaped = escape_like_pattern("a\\b%c_d");
        assert_eq!(escaped, "a\\\\b\\%c\\_d");
    }

    #[test]
    fn escape_like_pattern_no_special_chars_unchanged() {
        assert_eq!(escape_like_pattern("hello world"), "hello world");
        assert_eq!(escape_like_pattern("中文关键词"), "中文关键词");
        assert_eq!(escape_like_pattern(""), "");
    }

    #[test]
    fn extract_appmsg_url_unescapes_html_entities() {
        let xml = concat!(
            "<appmsg>",
            "<type>5</type>",
            "<url>https://mp.weixin.qq.com/s?__biz=MzI4&amp;mid=2247&amp;idx=1</url>",
            "</appmsg>"
        );
        assert_eq!(
            extract_appmsg_url(xml).as_deref(),
            Some("https://mp.weixin.qq.com/s?__biz=MzI4&mid=2247&idx=1")
        );
    }

    #[test]
    fn extract_appmsg_url_strips_group_prefix_and_cdata() {
        let xml = concat!(
            "wxid_sender:\n",
            "<appmsg>",
            "<type>5</type>",
            "<url><![CDATA[https://example.com/x?a=1&b=2]]></url>",
            "</appmsg>"
        );
        assert_eq!(
            extract_appmsg_url(xml).as_deref(),
            Some("https://example.com/x?a=1&b=2")
        );
    }

    #[test]
    fn extract_appmsg_url_falls_back_to_url1() {
        let xml = concat!(
            "<appmsg>",
            "<type>5</type>",
            "<url1>https://example.com/fallback</url1>",
            "</appmsg>"
        );
        assert_eq!(
            extract_appmsg_url(xml).as_deref(),
            Some("https://example.com/fallback")
        );
    }

    #[test]
    fn extract_appmsg_url_ignores_non_http_values() {
        let xml = concat!(
            "<appmsg>",
            "<type>5</type>",
            "<url>weixin://bizmsgmenu?msgmenucontent=foo</url>",
            "</appmsg>"
        );
        assert_eq!(extract_appmsg_url(xml), None);
    }

    #[test]
    fn extract_appmsg_url_ignores_refermsg() {
        let xml = concat!(
            "<appmsg>",
            "<type>57</type>",
            "<url>https://example.com/nested</url>",
            "</appmsg>"
        );
        assert_eq!(extract_appmsg_url(xml), None);
    }

    #[test]
    fn extract_favorite_url_reads_link_tag() {
        let xml = concat!(
            "<favitem>",
            "<type>5</type>",
            "<link><![CDATA[https://mp.weixin.qq.com/s?__biz=foo&mid=1]]></link>",
            "</favitem>"
        );
        assert_eq!(
            extract_favorite_url(xml).as_deref(),
            Some("https://mp.weixin.qq.com/s?__biz=foo&mid=1")
        );
    }

    #[test]
    fn extract_favorite_url_ignores_non_http_values() {
        let xml = concat!(
            "<favitem>",
            "<type>5</type>",
            "<link>weixin://favorites/item/1</link>",
            "</favitem>"
        );
        assert_eq!(extract_favorite_url(xml), None);
    }

    fn media_object(value: &Value) -> &serde_json::Map<String, Value> {
        value.as_object().expect("media entry should be an object")
    }

    #[test]
    fn single_image_media() {
        let xml = r#"
<SnsDataItem>
  <TimelineObject>
    <ContentObject>
      <mediaList>
        <media>
          <type>2</type>
          <url enc_idx="1" key="placeholder-key" token="placeholder-token" md5="placeholder-md5">https://szmmsns.qpic.cn/&lt;redacted&gt;/image.jpg</url>
          <thumb enc_idx="0" key="placeholder-thumb-key" token="placeholder-thumb-token">https://szmmsns.qpic.cn/&lt;redacted&gt;/thumb.jpg</thumb>
          <size width="1440" height="1080" totalSize="123456" />
        </media>
      </mediaList>
    </ContentObject>
  </TimelineObject>
</SnsDataItem>
        "#;

        let media = parse_post_media(xml);
        assert_eq!(media.len(), 1);

        let item = media_object(&media[0]);
        assert_eq!(item.get("type").and_then(Value::as_str), Some("2"));
        assert_eq!(
            item.get("url").and_then(Value::as_str),
            Some("https://szmmsns.qpic.cn/<redacted>/image.jpg")
        );
        assert_eq!(
            item.get("thumb").and_then(Value::as_str),
            Some("https://szmmsns.qpic.cn/<redacted>/thumb.jpg")
        );
        assert_eq!(item.get("url_enc_idx").and_then(Value::as_str), Some("1"));
        assert_eq!(
            item.get("url_key").and_then(Value::as_str),
            Some("placeholder-key")
        );
        assert_eq!(
            item.get("url_token").and_then(Value::as_str),
            Some("placeholder-token")
        );
        assert_eq!(
            item.get("md5").and_then(Value::as_str),
            Some("placeholder-md5")
        );
        assert_eq!(item.get("width").and_then(Value::as_i64), Some(1440));
        assert_eq!(item.get("height").and_then(Value::as_i64), Some(1080));
        assert_eq!(item.get("total_size").and_then(Value::as_i64), Some(123456));
    }

    #[test]
    fn three_images_media() {
        let xml = r#"
<SnsDataItem>
  <TimelineObject>
    <ContentObject>
      <mediaList>
        <media>
          <type>2</type>
          <sub_type>10</sub_type>
          <url enc_idx="1" key="placeholder-key-1" token="placeholder-token-1">https://szmmsns.qpic.cn/&lt;redacted&gt;/image-1.jpg</url>
          <thumb>https://szmmsns.qpic.cn/&lt;redacted&gt;/thumb-1.jpg</thumb>
          <size width="100" height="200" totalSize="111" />
        </media>
        <media>
          <type>2</type>
          <sub_type>11</sub_type>
          <url enc_idx="0" key="placeholder-key-2" token="placeholder-token-2">https://szmmsns.qpic.cn/&lt;redacted&gt;/image-2.jpg</url>
          <thumb>https://szmmsns.qpic.cn/&lt;redacted&gt;/thumb-2.jpg</thumb>
          <size width="300" height="400" totalSize="222" />
        </media>
        <media>
          <type>6</type>
          <url>https://szmmsns.qpic.cn/&lt;redacted&gt;/image-3.jpg</url>
          <thumb enc_idx="1" key="placeholder-thumb-key-3" token="placeholder-thumb-token-3">https://szmmsns.qpic.cn/&lt;redacted&gt;/thumb-3.jpg</thumb>
          <size width="500" height="600" totalSize="333" />
        </media>
      </mediaList>
    </ContentObject>
  </TimelineObject>
</SnsDataItem>
        "#;

        let media = parse_post_media(xml);
        assert_eq!(media.len(), 3);

        let first = media_object(&media[0]);
        assert_eq!(first.get("sub_type").and_then(Value::as_str), Some("10"));
        assert_eq!(
            first.get("url_key").and_then(Value::as_str),
            Some("placeholder-key-1")
        );

        let second = media_object(&media[1]);
        assert_eq!(second.get("sub_type").and_then(Value::as_str), Some("11"));
        assert_eq!(second.get("width").and_then(Value::as_i64), Some(300));

        let third = media_object(&media[2]);
        assert_eq!(third.get("type").and_then(Value::as_str), Some("6"));
        assert_eq!(
            third.get("thumb_key").and_then(Value::as_str),
            Some("placeholder-thumb-key-3")
        );
    }

    #[test]
    fn video_media() {
        let xml = r#"
<SnsDataItem>
  <TimelineObject>
    <ContentObject>
      <mediaList>
        <media>
          <type>15</type>
          <url enc_idx="1" key="placeholder-video-key" token="placeholder-video-token">https://szmmsns.qpic.cn/&lt;redacted&gt;/video.mp4</url>
          <thumb>https://szmmsns.qpic.cn/&lt;redacted&gt;/video-thumb.jpg</thumb>
          <size width="720" height="1280" />
          <videomd5>&lt;placeholder-video-md5&gt;</videomd5>
          <videoDuration>37</videoDuration>
        </media>
      </mediaList>
    </ContentObject>
  </TimelineObject>
</SnsDataItem>
        "#;

        let media = parse_post_media(xml);
        assert_eq!(media.len(), 1);

        let item = media_object(&media[0]);
        assert_eq!(
            item.get("video_md5").and_then(Value::as_str),
            Some("<placeholder-video-md5>")
        );
        assert_eq!(item.get("video_duration").and_then(Value::as_i64), Some(37));
        assert!(!item.contains_key("total_size"));
    }

    #[test]
    fn text_only_post() {
        let without_media_list = r#"
<SnsDataItem>
  <TimelineObject>
    <ContentObject>
      <type>1</type>
    </ContentObject>
  </TimelineObject>
</SnsDataItem>
        "#;
        let empty_media_list = r#"
<SnsDataItem>
  <TimelineObject>
    <ContentObject>
      <mediaList />
    </ContentObject>
  </TimelineObject>
</SnsDataItem>
        "#;

        assert!(parse_post_media(without_media_list).is_empty());
        assert!(parse_post_media(empty_media_list).is_empty());
    }

    #[test]
    fn malformed_xml() {
        let xml = r#"
<SnsDataItem>
  <TimelineObject>
    <ContentObject>
      <mediaList>
        <media>
          <type>2</type>
      </mediaList>
    </ContentObject>
  </TimelineObject>
</SnsDataItem>
        "#;

        assert!(parse_post_media(xml).is_empty());
    }

    #[test]
    fn size_without_total_size_omits_total_size_key() {
        let xml = r#"
<SnsDataItem>
  <TimelineObject>
    <ContentObject>
      <mediaList>
        <media>
          <type>2</type>
          <size width="640" height="480" />
        </media>
      </mediaList>
    </ContentObject>
  </TimelineObject>
</SnsDataItem>
        "#;

        let media = parse_post_media(xml);
        assert_eq!(media.len(), 1);
        let item = media_object(&media[0]);
        assert_eq!(item.get("width").and_then(Value::as_i64), Some(640));
        assert_eq!(item.get("height").and_then(Value::as_i64), Some(480));
        assert!(!item.contains_key("total_size"));
    }
}

#[cfg(test)]
mod chat_resolution_tests {
    use super::*;
    fn names() -> Names {
        Names {
            map: HashMap::from([
                ("synthetic_a".into(), "同名".into()),
                ("synthetic_b".into(), "同名".into()),
                ("同名".into(), "另一名称".into()),
            ]),
            aliases: HashMap::from([
                ("synthetic_a".into(), vec!["备注".into(), "昵称".into()]),
                (
                    "synthetic_b".into(),
                    vec!["另一个备注".into(), "昵称".into()],
                ),
            ]),
            md5_to_uname: Default::default(),
            msg_db_keys: vec![],
            biz_msg_db_keys: vec![],
            verify_flags: Default::default(),
        }
    }
    #[test]
    fn username_precedes_names_and_aliases_preserve_all_candidates() {
        let mut n = names();
        assert_eq!(matching_usernames("同名", &n), vec!["同名"]);
        n.map.remove("同名");
        assert_eq!(
            matching_usernames("同名", &n),
            vec!["synthetic_a", "synthetic_b"]
        );
        assert_eq!(matching_usernames("昵称", &n).len(), 2);
        assert_eq!(matching_usernames("备注", &n), vec!["synthetic_a"]);
        assert!(matching_usernames("absent", &n).is_empty());
    }
    #[tokio::test]
    async fn ambiguity_is_an_error_with_retry_candidates() {
        let mut n = names();
        n.map.remove("同名");
        let f = crate::testutil::Fixture::new();
        std::fs::create_dir(f.root.join("session")).unwrap();
        let writer = rusqlite::Connection::open(f.root.join("session/session.db")).unwrap();
        writer
            .execute_batch(&format!(
                "PRAGMA key=\"x'{}'\"; PRAGMA cipher_page_size=4096; PRAGMA journal_mode=WAL;
            CREATE TABLE SessionTable(username TEXT, last_timestamp INTEGER);
            INSERT INTO SessionTable VALUES('synthetic_a',120),('synthetic_b',240);",
                crate::testutil::KEY
            ))
            .unwrap();
        let db = DbCache::new(
            f.root.clone(),
            HashMap::from([("session/session.db".into(), crate::testutil::KEY.into())]),
        )
        .await
        .unwrap();
        let error = resolve_username(&db, "同名", &n).await.unwrap_err();
        let error = serde_json::to_string(&crate::Error::from_anyhow(&error)).unwrap();
        assert!(error.contains("120") && error.contains("240"));
        for expected in [
            "ambiguous_chat",
            "synthetic_a",
            "synthetic_b",
            "display_name",
            "last_message_time",
            "type",
            "username",
        ] {
            assert!(error.contains(expected));
        }
        assert_eq!(
            resolve_username(&db, "synthetic_b", &n).await.unwrap(),
            Some("synthetic_b".into())
        );
    }
}

pub mod page;

pub mod contract;
