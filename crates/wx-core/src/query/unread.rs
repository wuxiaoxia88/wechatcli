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
        let rows: Vec<(String, i64, Vec<u8>, i64, i64, String, String)> =
            observe::spawn_blocking(move || {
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
                let mut stmt = conn.prepare(sql).inspect_err(|_| observe::warn())?;
                let map_row = |row: &rusqlite::Row<'_>| {
                    Ok((
                        row.get::<_, String>(0)?,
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
                    ))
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
        for (username, unread, summary_bytes, ts, _msg_type, sender, sender_name) in rows {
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
            let summary = decompress_or_str(&summary_bytes);
            let summary = strip_group_prefix(&summary);
            let sender_display = if is_group && !sender.is_empty() {
                if !group_nickname_cache.contains_key(&username) {
                    let nicknames = load_group_nicknames(db, &username).await.warn_default();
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

pub async fn q_new_messages(
    db: &DbCache,
    names: &Names,
    state: Option<HashMap<String, i64>>,
    limit: usize,
    with_meta: bool,
    debug_source: bool,
) -> Result<Value> {
    let (result, warnings) = observe::capture(async {
        // 首次运行（state=None）或未见过的会话，用 24h 前作为起点，
        // 避免第一次运行时把全量历史消息涌入
        let fallback_ts = chrono::Utc::now().timestamp() - 86400;

        // 1. 从 session.db 读取所有会话的当前 last_timestamp
        let session_path = db
            .get("session/session.db")
            .await?
            .context("无法解密 session.db")?;

        let all_sessions: Vec<(String, i64)> = observe::spawn_blocking(move || {
            let conn = session_path.open()?;
            let mut stmt = conn.prepare(
                "SELECT username, last_timestamp FROM SessionTable WHERE last_timestamp > 0",
            )?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1).warn_or(0)))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, anyhow::Error>(rows)
        })
        .await??;

        // 2. 记录 session.db 的当前快照（用于构建 new_state 基础）
        let session_ts_map: HashMap<String, i64> = all_sessions
            .iter()
            .map(|(u, ts)| (u.clone(), *ts))
            .collect();

        // 3. 找出有新消息的会话
        // 不在 state 中的会话（首次运行或新会话）以 fallback_ts 为基准
        let changed: Vec<(String, i64)> = all_sessions
            .into_iter()
            .filter(|(uname, ts)| {
                let last_known = state
                    .as_ref()
                    .and_then(|m| m.get(uname))
                    .copied()
                    .unwrap_or(fallback_ts);
                *ts > last_known
            })
            .collect();

        let unknown_shards = current_unknown_shards(db, names);

        if changed.is_empty() {
            let meta = meta_for_global_query(
                0,
                0,
                unknown_shards,
                true,
                with_meta,
                debug_source,
                Some(HashMap::new()),
                Some(HashMap::new()),
            );
            return Ok(json!({
                "count": 0,
                "messages": [],
                "new_state": session_ts_map,
                "meta": meta,
            }));
        }

        // 4. 只查询有新消息的会话的消息表
        // per_table_limit 取 limit*5 防止单表截断，最终由全局 truncate 收尾
        let per_table_limit = limit.saturating_mul(5).max(200);
        let mut all_msgs: Vec<crate::model::Message> = Vec::new();
        let mut scanned_rel_keys: HashSet<String> = HashSet::new();
        let mut hit_rel_keys: HashSet<String> = HashSet::new();
        let mut cache_modes: HashMap<String, String> = HashMap::new();
        let mut shard_paths: HashMap<String, String> = HashMap::new();

        for (uname, _) in &changed {
            let since_ts = state
                .as_ref()
                .and_then(|m| m.get(uname))
                .copied()
                .unwrap_or(fallback_ts);
            // 用 since 做分片时间路由，跳过冷库
            let since_for_route = Some(since_ts.saturating_add(1));
            let (shards, _) = find_msg_shards(db, names, uname, since_for_route, None).await?;
            if shards.is_empty() {
                continue;
            }
            for shard in &shards {
                scanned_rel_keys.insert(shard.rel_key.clone());
                cache_modes.insert(shard.rel_key.clone(), shard.cache_mode.as_str().to_string());
                shard_paths.insert(
                    shard.rel_key.clone(),
                    shard.path.to_string_lossy().into_owned(),
                );
            }

            for shard in &shards {
                let rel = shard.rel_key.clone();
                let tname = shard.table.clone();
                let uname2 = uname.clone();
                let dto_names = names.clone();
                let dto_shard = std::path::Path::new(&rel)
                    .file_stem()
                    .context("invalid shard")?
                    .to_string_lossy()
                    .into_owned();
                let tname_for_log = tname.clone();
                let rel_key_for_hit = shard.rel_key.clone();

                let Some((conn, _)) = db.open_query_conn(&rel).await? else {
                    crate::event!("[new-messages] open failed for {}", rel);
                    continue;
                };

                let msgs: Vec<crate::model::Message> = match observe::spawn_blocking(move || {
                    let id2u = load_id2u(&conn);

                    let sql = format!(
                        "SELECT local_id, local_type, create_time, real_sender_id,
                            message_content, WCDB_CT_message_content,server_id,sort_seq
                     FROM [{}] WHERE create_time > ? ORDER BY create_time ASC LIMIT ?",
                        tname
                    );
                    let rows: Vec<_> = conn
                        .prepare(&sql)
                        .and_then(|mut stmt| {
                            stmt.query_map(
                                rusqlite::params![since_ts, per_table_limit as i64],
                                |row| {
                                    Ok((
                                        row.get::<_, i64>(0)?,
                                        row.get::<_, i64>(1)?,
                                        row.get::<_, i64>(2)?,
                                        row.get::<_, i64>(3)?,
                                        get_content_bytes(row, 4),
                                        row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                                        row.get::<_, i64>(6)?,
                                        row.get::<_, i64>(7)?,
                                    ))
                                },
                            )
                            .map(|it| it.filter_map(|r| r.warn_ok()).collect())
                        })
                        .warn_default();

                    let mut result = Vec::new();
                    for (
                        local_id,
                        local_type,
                        ts,
                        real_sender_id,
                        content_bytes,
                        ct,
                        server_id,
                        sort_seq,
                    ) in rows
                    {
                        let content = match crate::parse::typed::decode_message(&content_bytes, ct)
                        {
                            Ok(v) => v,
                            Err(_) => {
                                observe::warn();
                                format!(
                                    "base64:{}",
                                    base64::Engine::encode(
                                        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                                        &content_bytes
                                    )
                                )
                            }
                        };
                        let mut dto_meta = crate::model::Meta::default();
                        let dto = page::make_message(
                            &dto_shard,
                            &tname,
                            &uname2,
                            &dto_names,
                            page::RawMessage {
                                local_id,
                                server_id,
                                sort_seq,
                                ts,
                                local_type,
                                real_sender: real_sender_id,
                                raw: content.clone(),
                            },
                            &id2u,
                            &mut dto_meta,
                        )?;
                        if !dto_meta.complete {
                            observe::warn();
                        }
                        result.push(dto);
                    }
                    Ok::<_, anyhow::Error>(result)
                })
                .await
                {
                    Ok(Ok(v)) => v,
                    Ok(Err(e)) => {
                        observe::warn();
                        crate::event!("[new-messages] skip {}: {}", tname_for_log, e);
                        continue;
                    }
                    Err(e) => {
                        observe::warn();
                        crate::event!("[new-messages] task error: {}", e);
                        continue;
                    }
                };

                if !msgs.is_empty() {
                    hit_rel_keys.insert(rel_key_for_hit);
                }
                all_msgs.extend(msgs);
            }
        }

        all_msgs.sort_by_key(|m| {
            (
                m.create_time,
                m.sort_seq,
                m.key.shard.clone(),
                m.key.local_id,
                m.key.table.clone(),
            )
        });
        all_msgs.truncate(limit);

        // 5. 重建 new_state，防止全局 limit 截断导致消息永久丢失：
        //    - 未变化的会话：沿用 session.db 的 last_timestamp（即 session_ts_map）
        //    - 变化但全被截断（无消息在最终结果中）：
        //        * 后续调用 (state=Some)：保留旧 since_ts，下次重试拿这部分消息
        //        * 首次调用 (state=None)：advance 到 session_ts，避免 since_ts 锁死在
        //          fallback_ts 导致后续每次都回扫 24h。窗口会随调用次数 + 时间累积扩大，
        //          性能持续衰退。代价：首次 + 被截断会话的老消息看不到，需走 `wx history`。
        //    - 变化且有消息返回：advance 到该会话在结果中的最大 timestamp（增量 fetch 标准语义）
        let returned_max_ts: HashMap<String, i64> = {
            let mut m: HashMap<String, i64> = HashMap::new();
            for msg in &all_msgs {
                let e = m.entry(msg.chat.username.clone()).or_insert(0);
                *e = (*e).max(msg.create_time);
            }
            m
        };
        let mut new_state = session_ts_map;
        for (uname, _) in &changed {
            let in_results = returned_max_ts.contains_key(uname);
            let prev = state.as_ref().and_then(|m| m.get(uname)).copied();
            let next_ts = match (in_results, prev) {
                (true, _) => {
                    // 有消息返回：advance 到 returned_max；返回的最大 ts 通常 ≤ session_ts，
                    // 这样下次查 `since > returned_max` 仍能拿到 returned_max..session_ts 的截断尾巴。
                    returned_max_ts[uname]
                }
                (false, Some(prev)) => prev, // 后续 + 截断：保持旧 since
                (false, None) => {
                    // 首次 + 截断：advance 到 session_ts 兜底，避免 since_ts 锁死。
                    new_state.get(uname).copied().unwrap_or(fallback_ts)
                }
            };
            new_state.insert(uname.clone(), next_ts);
        }

        let meta = meta_for_global_query(
            scanned_rel_keys.len(),
            hit_rel_keys.len(),
            unknown_shards,
            true,
            with_meta,
            debug_source,
            Some(cache_modes),
            Some(shard_paths),
        );

        let mut canonical = Vec::new();
        let mut voice_meta = crate::model::Meta::default();
        for mut message in all_msgs {
            if let Some(voice) = message.voice.as_mut() {
                voice.available = page::voice_available(db, voice.server_id, &mut voice_meta).await;
                if !voice.available {
                    observe::warn();
                }
            }
            canonical.push(message);
        }
        if !voice_meta.complete {
            observe::warn();
        }
        let all_msgs = canonical;
        Ok(json!({
            "count": all_msgs.len(),
            "messages": all_msgs,
            "new_state": new_state,
            "meta": meta,
        }))
    })
    .await;
    let result: Result<Value> = result;
    let mut value = result?;
    observe::attach(&mut value, warnings);
    contract::envelope(value)
}
