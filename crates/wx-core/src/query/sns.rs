use super::*;
pub async fn q_sns_notifications(
    db: &DbCache,
    names: &Names,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    include_read: bool,
) -> Result<Value> {
    let (result, warnings) = observe::capture(async {
        let (conn, _) = db
            .open_query_conn("sns/sns.db")
            .await?
            .context("无法解密 sns.db")?;

        let (rows, conn) = observe::spawn_blocking(move || {
            let mut clauses: Vec<&str> = Vec::new();
            let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
            if !include_read {
                clauses.push("is_unread = 1");
            }
            if let Some(s) = since {
                clauses.push("create_time >= ?");
                params.push(Box::new(s));
            }
            if let Some(u) = until {
                clauses.push("create_time <= ?");
                params.push(Box::new(u));
            }
            let where_clause = if clauses.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", clauses.join(" AND "))
            };
            let sql = format!(
                "SELECT local_id, create_time, type, feed_id, from_username, from_nickname, content
             FROM SnsMessage_tmp3 {} ORDER BY create_time DESC LIMIT ?",
                where_clause
            );
            params.push(Box::new(limit as i64));
            let params_ref: Vec<&dyn rusqlite::types::ToSql> =
                params.iter().map(|p| p.as_ref()).collect();
            let mut stmt = conn
                .prepare(&sql)
                .inspect_err(|_| observe::partial("sns/sns.db"))?;
            let rows = stmt
                .query_map(params_ref.as_slice(), |row| {
                    let _local_id = row.get::<_, i64>(0)?;
                    let timestamp = row.get::<_, i64>(1)?;
                    Ok(observe::row("sns/sns.db", || {
                        (
                            timestamp,
                            row.get::<_, i64>(2).warn_or(0),
                            row.get::<_, i64>(3).warn_or(0),
                            row.get::<_, Option<String>>(4)
                                .warn_default()
                                .unwrap_or_default(),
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
            drop(stmt);
            Ok::<_, anyhow::Error>((rows, conn))
        })
        .await??;

        // 一次性取出涉及的 feed 原帖，避免 N+1 查询
        let feed_ids: Vec<i64> = {
            let mut v: Vec<i64> = rows
                .iter()
                .map(|((_, _, feed_id, ..), _)| *feed_id)
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };

        let feed_ids_clone = feed_ids.clone();
        let feeds: HashMap<i64, _> = observe::spawn_blocking(move || {
            if feed_ids_clone.is_empty() {
                return Ok::<_, anyhow::Error>(HashMap::new());
            }

            let placeholders = std::iter::repeat_n("?", feed_ids_clone.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT tid, user_name, content FROM SnsTimeLine WHERE tid IN ({})",
                placeholders
            );
            let params: Vec<&dyn rusqlite::types::ToSql> = feed_ids_clone
                .iter()
                .map(|id| id as &dyn rusqlite::types::ToSql)
                .collect();
            let mut stmt = conn
                .prepare(&sql)
                .inspect_err(|_| observe::partial("sns/sns.db"))?;
            let mut map = HashMap::new();
            let mut rows2 = stmt.query(params.as_slice())?;
            while let Some(row) = rows2.next()? {
                let tid: i64 = row.get(0)?;
                let feed = observe::row("sns/sns.db", || {
                    let author: String = row
                        .get::<_, Option<String>>(1)
                        .warn_default()
                        .unwrap_or_default();
                    let content: String = row
                        .get::<_, Option<String>>(2)
                        .warn_default()
                        .unwrap_or_default();
                    if !content.is_empty() && Document::parse(&content).is_err() {
                        observe::warn_source(
                            "xml_parse_failed",
                            "sns/sns.db",
                            "通知关联的朋友圈 XML 解析失败",
                        );
                    }
                    let preview = extract_xml_text(&content, "contentDesc")
                        .map(|s| s.chars().take(60).collect::<String>())
                        .warn_default();
                    // 原帖 user_name 偶尔为空（转发帖），再从 XML 兜一下
                    let author = if author.is_empty() {
                        extract_xml_text(&content, "username").warn_default()
                    } else {
                        author
                    };
                    (author, preview)
                });
                map.insert(tid, feed);
            }
            Ok(map)
        })
        .await??;

        let mut out = Vec::with_capacity(rows.len());
        for ((ct, _typ, fid, from_u, from_nick, content), warnings) in rows {
            observe::publish(warnings);
            let kind = if content.trim().is_empty() {
                "like"
            } else {
                "comment"
            };
            let display = if !from_nick.is_empty() {
                from_nick.clone()
            } else {
                names.display(&from_u)
            };
            let ((feed_author_u, feed_preview), feed_warnings) =
                feeds.get(&fid).cloned().unwrap_or_default();
            observe::publish(feed_warnings);
            let feed_author_display = if feed_author_u.is_empty() {
                String::new()
            } else {
                names.display(&feed_author_u)
            };
            out.push(json!({
                "type": kind,
                "time": fmt_time(ct, "%m-%d %H:%M"),
                "timestamp": ct,
                "from_username": from_u,
                "from_nickname": display,
                "content": content,
                "feed_id": fid,
                "feed_author_username": feed_author_u,
                "feed_author": feed_author_display,
                "feed_preview": feed_preview,
            }));
        }
        let total = out.len();
        Ok(json!({ "notifications": out, "total": total }))
    })
    .await;
    let result: Result<Value> = result;
    let mut value = result?;
    observe::attach(&mut value, warnings);
    contract::envelope(value)
}

// WeChat media metadata may contain decimal dimensions, sizes and durations.
fn insert_sns_number(out: &mut serde_json::Map<String, Value>, key: &str, raw: Option<String>) {
    let Some(raw) = raw else {
        return;
    };
    let value = raw
        .parse::<i64>()
        .map(serde_json::Number::from)
        .ok()
        .or_else(|| {
            raw.parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
        });
    if let Some(value) = value {
        out.insert(key.into(), Value::Number(value));
    } else {
        observe::warn_source(
            "sns_invalid_numeric_field",
            "sns/sns.db",
            "SnsTimeLine 媒体数字字段无效",
        );
    }
}

pub(crate) fn parse_media_from_timeline(timeline: Node) -> Vec<Value> {
    let Some(media_list) =
        xml_child(timeline, "ContentObject").and_then(|node| xml_child(node, "mediaList"))
    else {
        return Vec::new();
    };

    media_list
        .children()
        .filter(|node| node.is_element() && node.has_tag_name("media"))
        .map(|media| {
            let url_el = xml_child(media, "url");
            let thumb_el = xml_child(media, "thumb");
            let size_el = xml_child(media, "size");
            let mut out = serde_json::Map::new();

            insert_media_string(&mut out, "type", xml_text(xml_child(media, "type")));
            insert_media_string(&mut out, "sub_type", xml_text(xml_child(media, "sub_type")));
            insert_media_string(&mut out, "url", xml_text(url_el));
            insert_media_string(&mut out, "thumb", xml_text(thumb_el));
            insert_media_string(&mut out, "md5", xml_attr(url_el, "md5"));
            insert_media_string(&mut out, "url_key", xml_attr(url_el, "key"));
            insert_media_string(&mut out, "url_token", xml_attr(url_el, "token"));
            insert_media_string(&mut out, "url_enc_idx", xml_attr(url_el, "enc_idx"));
            insert_media_string(&mut out, "thumb_key", xml_attr(thumb_el, "key"));
            insert_media_string(&mut out, "thumb_token", xml_attr(thumb_el, "token"));
            insert_media_string(&mut out, "thumb_enc_idx", xml_attr(thumb_el, "enc_idx"));
            insert_sns_number(&mut out, "width", xml_attr(size_el, "width"));
            insert_sns_number(&mut out, "height", xml_attr(size_el, "height"));
            insert_sns_number(&mut out, "total_size", xml_attr(size_el, "totalSize"));
            insert_media_string(
                &mut out,
                "video_md5",
                xml_text(xml_child(media, "videomd5")),
            );
            insert_sns_number(
                &mut out,
                "video_duration",
                xml_text(xml_child(media, "videoDuration")),
            );

            Value::Object(out)
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn parse_post_media(xml: &str) -> Vec<Value> {
    let Ok(doc) = Document::parse(xml) else {
        return Vec::new();
    };
    let Some(timeline) = doc.descendants().find(|n| n.has_tag_name("TimelineObject")) else {
        return Vec::new();
    };
    parse_media_from_timeline(timeline)
}

pub(crate) fn parse_post_xml_fallback(
    tid: i64,
    user_name_column: &str,
    content: &str,
) -> ParsedPost {
    let create_time = extract_xml_text(content, "createTime")
        .and_then(|s| s.parse::<i64>().warn_ok())
        .warn_or(0);
    let text = extract_xml_text(content, "contentDesc")
        .map(|s| unescape_html(&s))
        .warn_default();
    let author_username = if user_name_column.is_empty() {
        extract_xml_text(content, "username")
            .map(|s| unescape_html(&s))
            .warn_default()
    } else {
        user_name_column.to_string()
    };
    let location = extract_xml_attr(content, "location", "poiName")
        .map(|s| unescape_html(&s))
        .warn_default();

    ParsedPost {
        tid,
        create_time,
        author_username,
        content: text,
        media: Vec::new(),
        location,
    }
}

pub(crate) fn parse_post_xml(tid: i64, user_name_column: &str, content: &str) -> ParsedPost {
    let Ok(doc) = Document::parse(content) else {
        observe::warn_source(
            "sns_unsupported_format",
            "sns/sns.db",
            "SnsTimeLine XML 格式不受支持",
        );
        return parse_post_xml_fallback(tid, user_name_column, content);
    };
    let Some(timeline) = doc.descendants().find(|n| n.has_tag_name("TimelineObject")) else {
        observe::warn_source(
            "sns_unsupported_format",
            "sns/sns.db",
            "SnsTimeLine XML 格式不受支持",
        );
        return parse_post_xml_fallback(tid, user_name_column, content);
    };

    let create_time = xml_text(xml_child(timeline, "createTime"))
        .and_then(|s| s.parse::<i64>().warn_ok())
        .warn_or(0);
    let text = xml_text(xml_child(timeline, "contentDesc")).warn_default();
    let author_username = if user_name_column.is_empty() {
        xml_text(xml_child(timeline, "username")).warn_default()
    } else {
        user_name_column.to_string()
    };
    let media = parse_media_from_timeline(timeline);
    let location = xml_child(timeline, "location")
        .and_then(|n| n.attribute("poiName"))
        .map(str::to_string)
        .warn_default();

    ParsedPost {
        tid,
        create_time,
        author_username,
        content: text,
        media,
        location,
    }
}

pub(crate) fn post_to_value(p: ParsedPost, names: &Names) -> Value {
    let author = if p.author_username.is_empty() {
        String::new()
    } else {
        names.display(&p.author_username)
    };
    json!({
        "tid": p.tid,
        "timestamp": p.create_time,
        "time": fmt_time(p.create_time, "%Y-%m-%d %H:%M"),
        "author_username": p.author_username,
        "author": author,
        "content": p.content,
        "media_count": p.media.len() as i64,
        "media": p.media,
        "location": p.location,
    })
}

// SQLite storage classes vary across WeChat versions. Never include values in diagnostics.
fn timeline_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, String, String)> {
    use rusqlite::types::ValueRef;
    fn text(value: ValueRef<'_>) -> rusqlite::Result<String> {
        match value {
            ValueRef::Integer(n) => Ok(n.to_string()),
            ValueRef::Text(b) | ValueRef::Blob(b) => {
                String::from_utf8(b.to_vec()).map_err(|_| rusqlite::Error::InvalidQuery)
            }
            ValueRef::Null => Ok(String::new()),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
    let tid = text(row.get_ref(0)?)?
        .parse()
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok((tid, text(row.get_ref(1)?)?, text(row.get_ref(2)?)?))
}

fn warn_timeline_rows(count: usize) {
    if count > 0 {
        observe::warn_source(
            "sns_column_type_mismatch",
            "sns/sns.db",
            &format!("无法转换的行数: {count}"),
        );
    }
}

fn validate_timeline(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(SnsTimeLine)")?;
    let columns = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !["tid", "user_name", "content"]
        .iter()
        .all(|name| columns.iter().any(|c| c.eq_ignore_ascii_case(name)))
    {
        return Err(
            crate::Error::new("schema_mismatch", "sns.db 的 SnsTimeLine 表结构不匹配").into(),
        );
    }
    Ok(())
}

pub async fn q_sns_feed(
    db: &DbCache,
    names: &Names,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    user: Option<&str>,
) -> Result<Value> {
    let (result, warnings) = observe::capture(async {
    let (conn,_) = db.open_query_conn("sns/sns.db").await?.context("无法解密 sns.db")?;

    let limit = limit.min(SNS_MAX_LIMIT);
    let user_uname = match user {
        Some(q) => Some(
            resolve_username(db, q, names)
                .await?
                .with_context(|| format!("找不到联系人: {}", q))?,
        ),
        None => None,
    };

    // user 过滤不在 SQL 层做：SnsTimeLine.user_name 列对部分（转发）帖子是空，
    // 真正作者只在 XML <username> 里。SQL 层 `user_name = ?` 会把这部分提前漏掉，
    // 让 parse_post_xml 的 fallback 失效。所以扫全表 → parse → 用 ParsedPost.author_username 过滤。
    // (createTime 也不是列，本来就要扫全表 parse XML 才能正确按时间排序。)

    let parsed: Vec<_> = observe::spawn_blocking(move || {
        validate_timeline(&conn)?;
        let sql = "SELECT tid, user_name, content FROM SnsTimeLine ORDER BY tid DESC";
        let mut stmt = conn.prepare(sql).inspect_err(|_|observe::partial("sns/sns.db"))?;
        let mut rows = stmt.query([])?;

        let mut failed_rows = 0usize;
        let mut scanned = 0usize;
        let mut out = Vec::new();
        loop {
            let row = match rows.next() {
                Ok(Some(row)) => row,
                Ok(None) => break,
                Err(_) => {
                    observe::partial("sns/sns.db");
                    break;
                }
            };
            scanned += 1;
            if scanned > SNS_MAX_SCAN {
                observe::partial("sns/sns.db");
                crate::event!(
                    "[sns_feed] scan 超过硬上限 {}，结果可能不完整。建议加 --user / --since 缩小范围。",
                    SNS_MAX_SCAN
                );
                break;
            }
            let (tid, uname, content) = match timeline_row(row) { Ok(fields) => fields, Err(_) => { failed_rows += 1; continue; } };
            let (p, warnings) = observe::row("sns/sns.db", || parse_post_xml(tid, &uname, &content));
            if let Some(u) = user_uname.as_ref() { if &p.author_username != u { continue; } }
            if let Some(s) = since { if p.create_time < s { continue; } }
            if let Some(u) = until { if p.create_time > u { continue; } }
            out.push((p, warnings));
        }
        // tid DESC 不严格等于 createTime DESC（不同账号 tid 生成算法不同），
        // 所以要先收齐全部匹配的、按 create_time 排序，再 truncate —— 否则会丢帖。
        warn_timeline_rows(failed_rows);
        out.sort_by_key(|(p, _)| std::cmp::Reverse(p.create_time));
        out.truncate(limit);
        Ok::<_, anyhow::Error>(out)
    }).await??;

    let posts: Vec<Value> = parsed
        .into_iter()
        .map(|(p, warnings)| {
            observe::publish(warnings);
            post_to_value(p, names)
        })
        .collect();
    let total = posts.len();
    Ok(json!({ "posts": posts, "total": total }))

    }).await;
    let result: Result<Value> = result;
    let mut value = result?;
    observe::attach(&mut value, warnings);
    contract::envelope(value)
}

pub async fn q_sns_search(
    db: &DbCache,
    names: &Names,
    keyword: &str,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    user: Option<&str>,
) -> Result<Value> {
    let (result, warnings) = observe::capture(async {
    if keyword.trim().is_empty() {
        anyhow::bail!("搜索关键词不能为空");
    }
    let (conn,_) = db.open_query_conn("sns/sns.db").await?.context("无法解密 sns.db")?;

    let limit = limit.min(SNS_MAX_LIMIT);
    let user_uname = match user {
        Some(q) => Some(
            resolve_username(db, q, names)
                .await?
                .with_context(|| format!("找不到联系人: {}", q))?,
        ),
        None => None,
    };

    // SQL LIKE 在 content 上粗筛 keyword（这步省掉绝大多数行的 XML parse 开销）。
    // user 不在 SQL 层过滤，原因同 q_sns_feed：SnsTimeLine.user_name 列对部分（转发）
    // 帖子为空，真实作者只在 XML <username> 里。
    let like_pattern = format!("%{}%", escape_like_pattern(keyword));
    let keyword_owned = keyword.to_string();


    let parsed: Vec<_> = observe::spawn_blocking(move || {
        validate_timeline(&conn)?;
        let sql = "SELECT tid, user_name, content FROM SnsTimeLine \
                   WHERE CAST(content AS TEXT) LIKE ? ESCAPE '\\' ORDER BY tid DESC";
        let mut stmt = conn.prepare(sql).inspect_err(|_|observe::partial("sns/sns.db"))?;
        let mut rows = stmt.query([&like_pattern])?;

        let needle = keyword_owned.to_lowercase();
        let mut failed_rows = 0usize;
        let mut scanned = 0usize;
        let mut out = Vec::new();
        loop {
            let row = match rows.next() {
                Ok(Some(row)) => row,
                Ok(None) => break,
                Err(_) => {
                    observe::partial("sns/sns.db");
                    break;
                }
            };
            scanned += 1;
            if scanned > SNS_MAX_SCAN {
                observe::partial("sns/sns.db");
                crate::event!(
                    "[sns_search] scan 超过硬上限 {}，结果可能不完整。建议缩小 keyword 或加 --user / --since。",
                    SNS_MAX_SCAN
                );
                break;
            }
            let (tid, uname, content) = match timeline_row(row) { Ok(fields) => fields, Err(_) => { failed_rows += 1; continue; } };
            let desc = extract_xml_text(&content, "contentDesc").warn_default();
            if !desc.to_lowercase().contains(&needle) { continue; }

            let (p, warnings) = observe::row("sns/sns.db", || parse_post_xml(tid, &uname, &content));
            if let Some(u) = user_uname.as_ref() { if &p.author_username != u { continue; } }
            if let Some(s) = since { if p.create_time < s { continue; } }
            if let Some(u) = until { if p.create_time > u { continue; } }
            out.push((p, warnings));
        }
        warn_timeline_rows(failed_rows);
        out.sort_by_key(|(p, _)| std::cmp::Reverse(p.create_time));
        out.truncate(limit);
        Ok::<_, anyhow::Error>(out)
    }).await??;

    let posts: Vec<Value> = parsed
        .into_iter()
        .map(|(p, warnings)| {
            observe::publish(warnings);
            post_to_value(p, names)
        })
        .collect();
    let total = posts.len();
    Ok(json!({ "keyword": keyword, "posts": posts, "total": total }))

    }).await;
    let result: Result<Value> = result;
    let mut value = result?;
    observe::attach(&mut value, warnings);
    contract::envelope(value)
}

#[cfg(test)]
mod feed_tests {
    use super::*;
    use crate::testutil::{Fixture, KEY};
    #[tokio::test]
    async fn synthetic_feed_and_schema_mismatch() {
        let f = Fixture::new();
        std::fs::create_dir(f.root.join("sns")).unwrap();
        let conn = Connection::open(f.root.join("sns/sns.db")).unwrap();
        conn.execute_batch(&format!("PRAGMA key=\"x'{KEY}'\"; CREATE TABLE SnsTimeLine(tid INTEGER,user_name TEXT,content TEXT); INSERT INTO SnsTimeLine VALUES(1,'synthetic_author','<TimelineObject><createTime>1700000000</createTime><contentDesc>synthetic</contentDesc></TimelineObject>');")).unwrap();
        let db = DbCache::new(
            f.root.clone(),
            HashMap::from([("sns/sns.db".into(), KEY.into())]),
        )
        .await
        .unwrap();
        let names = Names {
            aliases: HashMap::new(),
            map: HashMap::new(),
            md5_to_uname: HashMap::new(),
            msg_db_keys: vec![],
            biz_msg_db_keys: vec![],
            verify_flags: HashMap::new(),
        };
        let page = q_sns_feed(&db, &names, 5, None, None, None).await.unwrap();
        assert_eq!(db.open_count("sns/sns.db"), 1);
        conn.execute_batch("CREATE TABLE SnsMessage_tmp3(local_id,create_time,type,feed_id,from_username,from_nickname,content); INSERT INTO SnsMessage_tmp3 VALUES(1,1,1,1,NULL,NULL,NULL)").unwrap();
        q_sns_notifications(&db, &names, 5, None, None, true)
            .await
            .unwrap();
        assert_eq!(db.open_count("sns/sns.db"), 2);
        assert_eq!(page["data"].as_array().unwrap().len(), 1);
        conn.execute(
            "INSERT INTO SnsTimeLine VALUES(2,'synthetic_author', ?)",
            ["<TimelineObject><createTime>1</createTime><contentDesc>synthetic</contentDesc>"],
        )
        .unwrap();
        for (full, short) in [
            (
                q_sns_feed(&db, &names, 2, None, None, None).await.unwrap(),
                q_sns_feed(&db, &names, 1, None, None, None).await.unwrap(),
            ),
            (
                q_sns_search(&db, &names, "synthetic", 2, None, None, None)
                    .await
                    .unwrap(),
                q_sns_search(&db, &names, "synthetic", 1, None, None, None)
                    .await
                    .unwrap(),
            ),
        ] {
            assert_eq!(full["data"].as_array().unwrap().len(), 2);
            assert_eq!(full["meta"]["complete"], true);
            assert_eq!(
                full["meta"]["warnings"][0]["code"],
                "sns_unsupported_format"
            );
            assert_eq!(full["meta"]["warnings"][0]["source"], "sns/sns.db");
            assert_eq!(short["meta"]["warnings"], json!([]));
        }
        assert_eq!(db.open_count("sns/sns.db"), 6);
        conn.execute_batch(
            "DROP TABLE SnsTimeLine; CREATE TABLE SnsTimeLine(tid,user_name,content);",
        )
        .unwrap();
        let xml = "<TimelineObject><createTime>1</createTime><contentDesc>synthetic</contentDesc></TimelineObject>";
        for tid in [
            rusqlite::types::Value::Text("2".into()),
            rusqlite::types::Value::Blob(b"3".to_vec()),
            rusqlite::types::Value::Null,
        ] {
            conn.execute(
                "INSERT INTO SnsTimeLine VALUES(?1,NULL,?2)",
                rusqlite::params![tid, xml.as_bytes()],
            )
            .unwrap();
        }
        conn.execute("INSERT INTO SnsTimeLine VALUES(4,5,NULL)", [])
            .unwrap();
        let stats = sns_diagnostics(&conn).await.unwrap();
        assert_eq!(stats["column_storage_types"]["tid"]["text"], 1);
        assert_eq!(stats["column_storage_types"]["tid"]["blob"], 1);
        assert_eq!(stats["column_storage_types"]["tid"]["null"], 1);
        assert_eq!(
            stats["failed_rows_by_category"]["sns_column_type_mismatch"],
            1
        );
        for page in [
            q_sns_feed(&db, &names, 10, None, None, None).await.unwrap(),
            q_sns_search(&db, &names, "synthetic", 10, None, None, None)
                .await
                .unwrap(),
        ] {
            assert!(page["data"].as_array().unwrap().len() >= 2);
            assert!(page.to_string().contains("sns_column_type_mismatch"));
            assert_eq!(page["meta"]["complete"], false);
        }
        conn.execute_batch("DROP TABLE SnsTimeLine; CREATE TABLE SnsTimeLine(unexpected TEXT);")
            .unwrap();
        let err = q_sns_feed(&db, &names, 5, None, None, None)
            .await
            .unwrap_err();
        assert_eq!(crate::Error::from_anyhow(&err).code, "schema_mismatch");
    }
}

/// Count-only local diagnostic. No row identifiers or content leave this function.
pub async fn sns_diagnostics(conn: &Connection) -> Result<Value> {
    validate_timeline(conn)?;
    let columns = conn
        .prepare("PRAGMA table_info(SnsTimeLine)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut storage_types = serde_json::Map::new();
    for column in columns {
        let quoted = column.replace('"', "\"\"");
        let sql = format!(
            "SELECT typeof(\"{quoted}\"), COUNT(*) FROM SnsTimeLine GROUP BY typeof(\"{quoted}\")"
        );
        let mut stmt = conn.prepare(&sql)?;
        let distribution = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<std::collections::BTreeMap<_, _>>>()?;
        storage_types.insert(column, serde_json::to_value(distribution)?);
    }
    let mut stmt = conn.prepare("SELECT tid, user_name, content FROM SnsTimeLine")?;
    let mut rows = stmt.query([])?;
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    let mut total = 0usize;
    while let Some(row) = rows.next()? {
        total += 1;
        match timeline_row(row) {
            Ok((tid, user, content)) => {
                let (_, warnings) =
                    observe::row("sns/sns.db", || parse_post_xml(tid, &user, &content));
                let codes = warnings
                    .into_iter()
                    .map(|w| w.code)
                    .collect::<std::collections::BTreeSet<_>>();
                for code in codes {
                    *counts.entry(code).or_default() += 1;
                }
            }
            _ => {
                *counts.entry("sns_column_type_mismatch".into()).or_default() += 1;
            }
        }
    }
    Ok(
        json!({"table":"SnsTimeLine", "rows":total,"failed_rows_by_category":counts,"column_storage_types":storage_types}),
    )
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;
    #[tokio::test]
    async fn decimal_media_metadata_is_supported() {
        let (media, warnings) = observe::capture(async {
            parse_post_media(r#"<TimelineObject><ContentObject><mediaList><media><size width="1080.0" height="720.5" totalSize="123.0"/><videoDuration>1.5</videoDuration></media></mediaList></ContentObject></TimelineObject>"#)
        }).await;
        assert!(warnings.is_empty());
        assert_eq!(media[0]["video_duration"], 1.5);
        assert_eq!(media[0]["height"], 720.5);
    }
    #[tokio::test]
    async fn unsupported_xml_is_specific_and_counted_without_content() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE SnsTimeLine(tid INTEGER,user_name TEXT,content TEXT); INSERT INTO SnsTimeLine VALUES(1,'synthetic','broken'),(2,'','<TimelineObject><createTime>1</createTime></TimelineObject>');").unwrap();
        let stats = sns_diagnostics(&conn).await.unwrap();
        assert_eq!(stats["rows"], 2);
        assert_eq!(stats["column_storage_types"]["tid"]["integer"], 2);
        assert_eq!(stats["column_storage_types"]["content"]["text"], 2);
        assert_eq!(
            stats["failed_rows_by_category"]["sns_unsupported_format"],
            1
        );
        assert!(!stats.to_string().contains("broken"));
    }
}
