use super::*;
#[cfg(test)]
pub(crate) fn parse_biz_xml_items(
    recv_time: i64,
    account_username: &str,
    xml: &str,
) -> Vec<BizArticle> {
    parse_biz_items(recv_time, account_username, xml)
        .into_iter()
        .map(|(item, _)| item)
        .collect()
}

fn parse_biz_items(recv_time: i64, account_username: &str, xml: &str) -> Vec<(BizArticle, bool)> {
    let mut items = Vec::new();
    let mut search_from = 0;
    while let Some(item_start) = xml[search_from..].find("<item>") {
        let abs_start = search_from + item_start;
        let Some(item_end) = xml[abs_start..].find("</item>") else {
            break;
        };
        let abs_end = abs_start + item_end + 7;
        let item_xml = &xml[abs_start..abs_end];

        let title = extract_cdata(item_xml, "title").warn_default();
        let url = extract_cdata(item_xml, "url").warn_default();
        // Skip items with no URL or empty title (e.g. payment entries)
        if url.is_empty() || title.is_empty() {
            search_from = abs_end;
            continue;
        }
        let digest = extract_cdata(item_xml, "digest").warn_default();
        let cover = extract_cdata(item_xml, "cover").warn_default();
        let pub_time = extract_xml_text(item_xml, "pub_time").map(|s| s.parse::<i64>());
        let invalid_pub_time = pub_time.as_ref().is_some_and(|time| time.is_err());

        items.push((
            BizArticle {
                recv_time,
                account_username: account_username.to_string(),
                title,
                url,
                digest,
                cover,
                pub_time: pub_time.and_then(Result::ok).unwrap_or(recv_time),
            },
            invalid_pub_time,
        ));
        search_from = abs_end;
    }
    items
}

pub(crate) fn extract_cdata(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    let inner = xml[start..start + end].trim();
    if let Some(body) = inner.strip_prefix("<![CDATA[") {
        // inner = `<![CDATA[content]]>` → strip 9-char `<![CDATA[` prefix + 3-char `]]>` suffix
        // Strip `]]>` (normal) or `]]` (edge case)
        let cdata_end = b"]]>";
        let cdata_end2 = b"]]";
        let content: &str = if body.as_bytes().ends_with(cdata_end) {
            &body[..body.len() - 3]
        } else if body.as_bytes().ends_with(cdata_end2) {
            &body[..body.len() - 2]
        } else {
            body
        };
        let content = content.trim();
        if content.is_empty() {
            None
        } else {
            Some(content.to_string())
        }
    } else if inner.is_empty() {
        None
    } else {
        Some(unescape_html(inner))
    }
}

pub async fn q_biz_articles(
    db: &DbCache,
    names: &Names,
    limit: usize,
    account: Option<String>,
    since: Option<i64>,
    until: Option<i64>,
    unread: bool,
) -> Result<Value> {
    let (result, warnings) = observe::capture(async {
        let mut biz_paths = Vec::new();
        for rel_key in message_shards(db, names)
            .await
            .iter()
            .filter(|s| !crate::meta::shard_relevant(s, Some(false)))
        {
            if let Some(path) = db.get(rel_key).await? {
                biz_paths.push((rel_key.clone(), path));
            }
        }
        if biz_paths.is_empty() {
            return Err(crate::Error::new("source_not_found", "未发现公众号消息库").into());
        }

        // 开启 --unread：从 session.db 拿“公众号 + unread_count>0”的 username 子集，
        // 作为合集过滤（与 --account 取交集），后续结果按 account_username 去重取顶 1 篇。
        let unread_usernames: Option<std::collections::HashSet<String>> = if unread {
            let session_path = db
                .get("session/session.db")
                .await?
                .context("无法解密 session.db")?;
            let session_path2 = session_path.clone();
            let unread_rows: Vec<String> = observe::spawn_blocking(move || {
                let conn = session_path2.open()?;
                let mut stmt = conn
                    .prepare("SELECT username FROM SessionTable WHERE unread_count > 0")
                    .inspect_err(|_| observe::partial("session/session.db"))?;
                let rows: Vec<String> = stmt
                    .query_map([], |row| row.get::<_, String>(0))?
                    .filter_map(|r| {
                        r.inspect_err(|_| observe::partial("session/session.db"))
                            .ok()
                    })
                    .collect();
                Ok::<_, anyhow::Error>(rows)
            })
            .await??;
            // 仅保留公众号类型的未读会话
            let set: std::collections::HashSet<String> = unread_rows
                .into_iter()
                .filter(|u| chat_type_of(u, names) == "official_account")
                .collect();
            if set.is_empty() {
                // 没有未读公众号 → 直接空返回，避免打 biz 表扫描
                return Ok(json!({ "count": 0, "articles": [] }));
            }
            Some(set)
        } else {
            None
        };

        // 1. 从全部 biz shard 的 Name2Id 表收集 username，再推导 md5 -> username
        let biz_paths2 = biz_paths.clone();
        let biz_usernames: HashSet<String> = observe::spawn_blocking(move || {
            let mut usernames = HashSet::new();
            for (source, biz_path) in biz_paths2 {
                let conn = biz_path.open()?;
                let mut stmt = conn.prepare(
                    "SELECT DISTINCT user_name FROM Name2Id \
                 WHERE user_name IS NOT NULL AND user_name != ''",
                )?;
                let rows: Vec<String> = stmt
                    .query_map([], |row| row.get::<_, String>(0))?
                    .filter_map(|r| r.inspect_err(|_| observe::partial(&source)).ok())
                    .collect();
                usernames.extend(rows);
            }
            Ok::<_, anyhow::Error>(usernames)
        })
        .await??;

        // 构建 md5(username) -> username 映射
        let md5_to_uname: HashMap<String, String> = biz_usernames
            .iter()
            .map(|u| (format!("{:x}", md5::compute(u.as_bytes())), u.clone()))
            .collect();

        // 2. 如果 指定了 --account，找到匹配的 username 列表
        let account_low = account.as_deref().map(|s| s.to_lowercase());
        let mut target_usernames: Option<Vec<String>> = account_low.as_ref().map(|low| {
            biz_usernames
                .iter()
                .filter(|u| {
                    let display = names.display(u);
                    display.to_lowercase().contains(low.as_str())
                        || u.to_lowercase().contains(low.as_str())
                })
                .cloned()
                .collect()
        });

        // --unread 与 --account 取交集（进一步缩小范围）
        if let Some(ref unread_set) = unread_usernames {
            target_usernames = Some(match target_usernames.take() {
                Some(acc_list) => acc_list
                    .into_iter()
                    .filter(|u| unread_set.contains(u))
                    .collect(),
                None => unread_set.iter().cloned().collect(),
            });
            // 交集为空 → 提前返回
            if target_usernames
                .as_ref()
                .map(|v| v.is_empty())
                .warn_or(false)
            {
                return Ok(json!({ "count": 0, "articles": [] }));
            }
        }

        // 3. 进行数据库查询
        let biz_paths3 = biz_paths;
        let since2 = since;
        let until2 = until;
        let target_hashes: Option<Vec<String>> = target_usernames.as_ref().map(|unames| {
            unames
                .iter()
                .map(|u| format!("{:x}", md5::compute(u.as_bytes())))
                .collect()
        });

        type ArticleRow = (
            String,
            String,
            i64,
            i64,
            Vec<u8>,
            Vec<crate::model::Warning>,
        );
        let rows: Vec<ArticleRow> = observe::spawn_blocking(move || {
            let re = regex::Regex::new(r"^Msg_[0-9a-f]{32}$").unwrap();
            let mut all_rows: Vec<ArticleRow> = Vec::new();

            for (source, biz_path) in biz_paths3 {
                let conn = biz_path.open()?;
                let mut stmt = conn.prepare(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'Msg_%'",
                )?;
                let table_names: Vec<String> = stmt
                    .query_map([], |row| row.get(0))?
                    .filter_map(|r| r.inspect_err(|_| observe::partial(&source)).ok())
                    .collect();

                for tname in &table_names {
                    if !re.is_match(tname) {
                        continue;
                    }
                    let hash = &tname[4..];

                    // account 过滤
                    if let Some(ref hashes) = target_hashes {
                        if !hashes.iter().any(|h| h == hash) {
                            continue;
                        }
                    }

                    let username = md5_to_uname.get(hash).cloned().warn_default();

                    // 构建过滤条件
                    let mut clauses: Vec<String> = Vec::new();
                    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
                    // local_type & 0xFFFFFFFF = 49 是 appmsg（公众号文章）
                    clauses.push("(local_type & 4294967295) = 49".to_string());
                    if let Some(s) = since2 {
                        clauses.push("create_time >= ?".to_string());
                        params.push(Box::new(s));
                    }
                    if let Some(u) = until2 {
                        clauses.push("create_time <= ?".to_string());
                        params.push(Box::new(u));
                    }
                    let where_clause = format!("WHERE {}", clauses.join(" AND "));

                    let sql = format!(
                        "SELECT create_time, WCDB_CT_message_content, message_content \
                     FROM [{}] {} ORDER BY create_time DESC",
                        tname, where_clause
                    );

                    let params_ref: Vec<&dyn rusqlite::types::ToSql> =
                        params.iter().map(|p| p.as_ref()).collect();
                    if let Ok(mut inner_stmt) = conn
                        .prepare(&sql)
                        .inspect_err(|_| observe::partial(&source))
                    {
                        let msg_rows: Vec<_> = inner_stmt
                            .query_map(params_ref.as_slice(), |row| {
                                let recv_time = row.get::<_, i64>(0)?;
                                let ((ct, bytes), warnings) = observe::row(&source, || {
                                    (row.get::<_, i64>(1).warn_or(0), get_content_bytes(row, 2))
                                });
                                Ok((
                                    source.clone(),
                                    username.clone(),
                                    recv_time,
                                    ct,
                                    bytes,
                                    warnings,
                                ))
                            })
                            .map(|it| {
                                it.filter_map(|r| r.inspect_err(|_| observe::partial(&source)).ok())
                                    .collect()
                            })
                            .inspect_err(|_| observe::partial(&source))
                            .unwrap_or_default();
                        all_rows.extend(msg_rows);
                    }
                }
            }
            Ok::<_, anyhow::Error>(all_rows)
        })
        .await??;

        // 4. 解压并解析 XML
        let mut articles = Vec::new();
        for (source, username, recv_time, ct, content_bytes, mut warnings) in rows {
            let (content, decode_warnings) =
                observe::row(&source, || decompress_message(&content_bytes, ct));
            warnings.extend(decode_warnings);
            let invalid_xml = Document::parse(&content).is_err();
            articles.extend(
                parse_biz_items(recv_time, &username, &content)
                    .into_iter()
                    .map(|(item, invalid_pub_time)| {
                        (
                            item,
                            warnings.clone(),
                            source.clone(),
                            invalid_xml,
                            invalid_pub_time,
                        )
                    }),
            );
        }

        // 5. 按 pub_time DESC 排序
        articles.sort_by_key(|(a, ..)| std::cmp::Reverse(a.pub_time));

        // --unread 语义 A：每个公众号只保留最新 1 篇（已按 pub_time 排序，取首条即可）
        if unread {
            let mut seen = std::collections::HashSet::<String>::new();
            articles.retain(|(a, ..)| seen.insert(a.account_username.clone()));
        }

        articles.truncate(limit);

        let results: Vec<Value> = articles
            .into_iter()
            .map(|(a, warnings, source, invalid_xml, invalid_pub_time)| {
                observe::publish(warnings);
                if invalid_xml {
                    observe::warn_source("xml_parse_failed", &source, "公众号文章 XML 解析失败");
                }
                if invalid_pub_time {
                    observe::warn_source("xml_field_invalid", &source, "公众号文章发布时间无效");
                }
                let account_display = names.display(&a.account_username);
                json!({
                    "time": fmt_time(a.pub_time, "%Y-%m-%d %H:%M"),
                    "timestamp": a.pub_time,
                    "recv_time": a.recv_time,
                    "recv_time_str": fmt_time(a.recv_time, "%Y-%m-%d %H:%M"),
                    "account": account_display,
                    "account_username": a.account_username,
                    "title": a.title,
                    "url": a.url,
                    "digest": a.digest,
                    "cover_url": a.cover,
                })
            })
            .collect();

        Ok(json!({ "count": results.len(), "articles": results }))
    })
    .await;
    let result: Result<Value> = result;
    let mut value = result?;
    observe::attach(&mut value, warnings);
    contract::envelope(value)
}

#[cfg(test)]
mod rework_tests {
    use super::*;
    use crate::testutil::{Fixture, KEY};

    #[tokio::test]
    async fn article_hints_follow_page_and_table_failure_is_blocking() {
        let f = Fixture::new();
        let source = "message/biz_message_0.db";
        std::fs::create_dir(f.root.join("message")).unwrap();
        let writer = Connection::open(f.root.join(source)).unwrap();
        let username = "synthetic_account";
        let table = format!("Msg_{:x}", md5::compute(username));
        writer
            .execute_batch(&format!(
                "PRAGMA key=\"x'{KEY}'\"; CREATE TABLE Name2Id(user_name TEXT);
             CREATE TABLE {table}(local_type INTEGER, create_time INTEGER,
                WCDB_CT_message_content INTEGER, message_content TEXT);"
            ))
            .unwrap();
        writer
            .execute("INSERT INTO Name2Id VALUES (?)", [username])
            .unwrap();
        for (time, xml) in [
            (
                3,
                "<msg><item><title>first</title><url>https://example.invalid/1</url></item></msg>",
            ),
            (
                2,
                "<msg><item><title>second</title><url>https://example.invalid/2</url></item></msg>",
            ),
            (
                1,
                "<msg><item><title>recoverable</title><url>https://example.invalid/3</url></item>",
            ),
            (0, "<msg>unrecoverable"),
        ] {
            writer
                .execute(
                    &format!("INSERT INTO {table} VALUES (49, ?, 0, ?)"),
                    rusqlite::params![time, xml],
                )
                .unwrap();
        }
        let db = DbCache::new(f.root.clone(), HashMap::from([(source.into(), KEY.into())]))
            .await
            .unwrap();
        let names = load_names_without_fixture_contacts(source);
        let short = q_biz_articles(&db, &names, 2, None, None, None, false)
            .await
            .unwrap();
        assert_eq!(short["meta"]["complete"], true);
        assert_eq!(short["meta"]["warnings"], json!([]));
        let full = q_biz_articles(&db, &names, 5, None, None, None, false)
            .await
            .unwrap();
        assert_eq!(full["meta"]["complete"], true);
        assert_eq!(full["data"].as_array().unwrap().len(), 3);
        assert_eq!(full["meta"]["warnings"][0]["code"], "xml_parse_failed");
        assert_eq!(full["meta"]["warnings"][0]["source"], source);
        writer
            .execute_batch("CREATE TABLE Msg_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa(local_type INTEGER);")
            .unwrap();
        let partial = q_biz_articles(&db, &names, 5, None, None, None, false)
            .await
            .unwrap();
        assert_eq!(partial["meta"]["complete"], false);
        assert_eq!(partial["data"], full["data"]);
        assert!(
            partial["meta"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning["code"] == "partial_read_failed"
                    && warning["source"] == source)
        );
    }

    fn load_names_without_fixture_contacts(source: &str) -> Names {
        Names {
            aliases: HashMap::new(),
            map: HashMap::new(),
            md5_to_uname: HashMap::new(),
            msg_db_keys: vec![],
            biz_msg_db_keys: vec![source.into()],
            verify_flags: HashMap::new(),
        }
    }
}
