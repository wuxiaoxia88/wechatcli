use super::*;
pub async fn q_sessions(
    db: &DbCache,
    names: &Names,
    limit: usize,
    with_meta: bool,
    debug_source: bool,
) -> Result<Value> {
    let (result, warnings) = observe::capture(async {
        let path = db
            .get("session/session.db")
            .await?
            .context("无法解密 session.db")?;

        let path2 = path.clone();
        let limit_val = limit;
        let rows: Vec<_> = observe::spawn_blocking(move || {
            let conn = path2.open()?;
            let mut stmt = conn.prepare(
                "SELECT username, unread_count, summary, last_timestamp,
                    last_msg_type, last_msg_sender, last_sender_display_name
             FROM SessionTable
             WHERE last_timestamp > 0
             ORDER BY last_timestamp DESC LIMIT ?",
            )?;
            let rows = stmt
                .query_map([limit_val as i64], |row| {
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
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, anyhow::Error>(rows)
        })
        .await??;

        let group_rooms: Vec<String> = rows
            .iter()
            .filter(|((username, _, _, _, _, sender, _), _)| {
                chat_type_of(username, names) == "group" && !sender.is_empty()
            })
            .map(|((username, _, _, _, _, _, _), _)| username.clone())
            .collect();
        let group_nickname_cache = load_group_nicknames_batch(db, group_rooms)
            .await
            .inspect_err(|_| observe::partial("contact/contact.db"))
            .unwrap_or_default();
        let empty = HashMap::new();
        let mut results: Vec<crate::model::Session> = Vec::with_capacity(rows.len());
        for ((username, unread, summary_bytes, ts, _msg_type, sender, sender_name), warnings) in
            rows
        {
            let chat_type = chat_type_of(&username, names);
            let is_group = chat_type == "group";

            // 尝试 zstd 解压 summary
            observe::publish(warnings);
            let (summary, warnings) =
                observe::row("session/session.db", || decompress_or_str(&summary_bytes));
            observe::publish(warnings);
            let summary = strip_group_prefix(&summary);

            let sender_display = if is_group && !sender.is_empty() {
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

/// Expand folder candidates from contacts; do not infer folder membership.
pub async fn q_sessions_expanded(
    db: &DbCache,
    names: &Names,
    limit: usize,
    with_meta: bool,
    debug_source: bool,
    include_folded: bool,
) -> Result<Value> {
    let mut value = q_sessions(db, names, limit, with_meta, debug_source).await?;
    if include_folded {
        let rows = value["data"].as_array_mut().context("invalid sessions")?;
        let seen: HashSet<String> = rows
            .iter()
            .filter_map(|r| r["chat"]["username"].as_str().map(str::to_owned))
            .collect();
        let mut candidates: Vec<_> = names
            .map
            .keys()
            .filter(|u| {
                !seen.contains(*u) && matches!(chat_type_of(u, names), "group" | "official_account")
            })
            .collect();
        candidates.sort();
        for u in candidates {
            rows.push(serde_json::to_value(crate::model::Session {
                is_placeholder: false,
                chat: page::chat_ref(u, names),
                unread: 0,
                create_time: 0,
                summary: String::new(),
                sender: crate::model::SenderRef {
                    username: String::new(),
                    display_name: String::new(),
                },
            })?);
        }
    }
    Ok(value)
}
