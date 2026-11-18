use super::*;
pub async fn q_unread(
    db: &DbCache,
    names: &Names,
    limit: usize,
    filter: Option<Vec<String>>,
    with_meta: bool,
    debug_source: bool,
) -> Result<Value> {
    let (result, warnings) = observe::capture(async {
        for rel in message_shards(db, names).await {
            match db.open_query_conn(&rel).await {
                Ok(Some(_)) => {}
                Ok(None) => observe::warn_source("missing_key", &rel, "消息分片缺少密钥"),
                Err(e) => {
                    let e = crate::Error::from_anyhow(&e);
                    observe::warn_source(&e.code, &rel, &e.message);
                }
            }
        }
        let path = db
            .get("session/session.db")
            .await?
            .context("无法解密 session.db")?;

        // 归一化 filter：小写 + 去除别名。返回 None 代表"不过滤"。
        let filter_set: Option<std::collections::HashSet<&'static str>> = filter.and_then(|v| {
            let mut set = std::collections::HashSet::new();
            for raw in v {
                match raw.trim().to_lowercase().as_str() {
                    "" | "all" => return None,
                    "private" => {
                        set.insert("private");
                    }
                    "group" => {
                        set.insert("group");
                    }
                    "official" | "official_account" => {
                        set.insert("official_account");
                    }
                    "folded" | "fold" => {
                        set.insert("folded");
                    }
                    _ => {} // 未知值忽略，避免拼错导致什么都不返回
                }
            }
            if set.is_empty() {
                None
            } else {
                Some(set)
            }
        });

        // 有 filter 时必须全表扫：SQL LIMIT 会把想要的公众号先筛掉。
        // 无 filter 时保留 LIMIT，避免重度用户的大量未读会话拖慢默认路径。
        let has_filter = filter_set.is_some();
        let limit_val = limit;
        let rows: Vec<_> = observe::spawn_blocking(move || {
            let conn = path.open()?;
            let sql = if has_filter {
                "SELECT username, unread_count, summary, last_timestamp,
                    last_msg_type, last_msg_sender, last_sender_display_name
             FROM SessionTable WHERE unread_count > 0
             ORDER BY last_timestamp DESC"
            } else {
                "SELECT username, unread_count, summary, last_timestamp,
                    last_msg_type, last_msg_sender, last_sender_display_name
             FROM SessionTable WHERE unread_count > 0
             ORDER BY last_timestamp DESC LIMIT ?"
            };
            let mut stmt = conn
                .prepare(sql)
                .inspect_err(|_| observe::partial("session/session.db"))?;
            let map_row = |row: &rusqlite::Row<'_>| {
                let username = row.get::<_, String>(0)?;
                Ok(observe::row("session/session.db", || {
                    (
                        username,
                        row.get::<_, i64>(1).warn_or(0),
                        get_content_bytes(row, 2),
                        row.get::<_, i64>(3).warn_or(0),
                        row.get::<_, i64>(4).warn_or(0),
                        row.get::<_, Option<String>>(5)
                            .warn_default()
                            .unwrap_or_default(),
                        row.get::<_, Option<String>>(6)
                            .warn_default()
                            .unwrap_or_default(),
                    )
                }))
            };
            let rows = if has_filter {
                stmt.query_map([], map_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                stmt.query_map([limit_val as i64], map_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            Ok::<_, anyhow::Error>(rows)
        })
        .await??;

        let mut results: Vec<crate::model::Session> = Vec::new();
        let mut group_nickname_cache: HashMap<String, HashMap<String, String>> = HashMap::new();
        for ((username, unread, summary_bytes, ts, _msg_type, sender, sender_name), warnings) in
            rows
        {
            let chat_type = chat_type_of(&username, names);
            if let Some(ref set) = filter_set {
                if !set.contains(chat_type) {
                    continue;
                }
            }
            if results.len() >= limit {
                break;
            }

            let is_group = chat_type == "group";
            observe::publish(warnings);
            let (summary, warnings) =
                observe::row("session/session.db", || decompress_or_str(&summary_bytes));
            observe::publish(warnings);
            let summary = strip_group_prefix(&summary);
            let sender_display = if is_group && !sender.is_empty() {
                if !group_nickname_cache.contains_key(&username) {
                    let nicknames = load_group_nicknames(db, &username)
                        .await
                        .inspect_err(|_| observe::partial("contact/contact.db"))
                        .unwrap_or_default();
                    group_nickname_cache.insert(username.clone(), nicknames);
                }
                let empty = HashMap::new();
                let group_nicknames = group_nickname_cache.get(&username).unwrap_or(&empty);
                sender_display(&sender, &sender_name, &names.map, group_nicknames)
            } else {
                String::new()
            };
            results.push(crate::model::Session {
                is_placeholder: is_placeholder(&username),
                chat: page::chat_ref(&username, names),
                unread,
                create_time: ts,
                summary,
                sender: crate::model::SenderRef {
                    username: sender,
                    display_name: sender_display,
                },
            });
        }
        let latest_ts = results.first().map(|v| v.create_time);
        let unknown_shards = current_unknown_shards(db, names);
        let meta = Meta {
            chat_latest_timestamp: latest_ts,
            chat_latest_db: latest_ts.map(|_| "session/session.db".to_string()),
            session_last_timestamp: None,
            shards_scanned: 0,
            shards_hit: 0,
            unknown_shards: unknown_shards.clone(),
            status: derive_status(latest_ts, None, &unknown_shards, false),
            per_shard_latest: if with_meta || debug_source {
                Some(HashMap::new())
            } else {
                None
            },
            cache_mode_per_shard: None,
            shard_paths: None,
        };
        contract::typed_list(results, meta)
    })
    .await;
    let result: Result<Value> = result;
    let mut value = result?;
    observe::attach(&mut value, warnings);
    Ok(value)
}
