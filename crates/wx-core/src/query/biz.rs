use super::*;
use std::collections::BTreeMap;

// Base type 49 is appmsg. System notices and contact cards have other base types.
const APPMSG_FILTER: &str = "(local_type & 4294967295) = 49";
#[cfg(test)]
pub(crate) fn parse_biz_xml_items(
    recv_time: i64,
    account_username: &str,
    xml: &str,
) -> Vec<BizArticle> {
    let article_wrapper = has_article_wrapper(xml, &Document::parse(xml));
    parse_biz_items(recv_time, account_username, xml, article_wrapper)
        .into_iter()
        .map(|(item, _)| item)
        .collect()
}

fn parse_biz_items(
    recv_time: i64,
    account_username: &str,
    xml: &str,
    article_wrapper: bool,
) -> Vec<(BizArticle, bool)> {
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
        // mmreader also carries titled template notifications with no article URL.
        if title.is_empty() || (url.is_empty() && !article_wrapper) {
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

// mmreader wraps the article collection in the existing push fixtures.
// Ordinary appmsg links, cards and payment items do not imply a push.
// Fall back to the opening tag if truncation prevented XML parsing.
fn has_article_wrapper(content: &str, xml: &Result<Document<'_>, roxmltree::Error>) -> bool {
    match xml {
        Ok(doc) => doc.descendants().any(|node| node.has_tag_name("mmreader")),
        Err(_) => content.match_indices("<mmreader").any(|(start, tag)| {
            content[start + tag.len()..]
                .chars()
                .next()
                .is_none_or(|c| c.is_ascii_whitespace() || matches!(c, '>' | '/'))
        }),
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
struct ItemChild {
    tag: String,
    empty: bool,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
struct UnparsedShape {
    base_type: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    appmsg_type: Option<i32>,
    xml_parsed: bool,
    paths: BTreeMap<String, usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    item_count: Option<usize>,
    items: Vec<Vec<ItemChild>>,
}

fn shape_tag<'a>(node: Node<'a, '_>) -> &'a str {
    let name = node.tag_name().name();
    if name.contains("gh_") || name.contains("wxid_") {
        "redacted"
    } else {
        name
    }
}

impl UnparsedShape {
    fn from_xml(base_type: i64, xml: Result<Document<'_>, roxmltree::Error>) -> Self {
        let mut shape = Self {
            base_type,
            appmsg_type: None,
            xml_parsed: xml.is_ok(),
            paths: BTreeMap::new(),
            item_count: None,
            items: Vec::new(),
        };
        let Ok(doc) = xml else {
            return shape;
        };
        shape.appmsg_type = doc
            .descendants()
            .find(|node| node.has_tag_name("appmsg"))
            .and_then(|appmsg| appmsg.children().find(|node| node.has_tag_name("type")))
            .and_then(|kind| kind.text())
            .and_then(|value| value.trim().parse().ok());
        for node in doc.descendants().filter(Node::is_element) {
            let mut tags: Vec<_> = node
                .ancestors()
                .filter(Node::is_element)
                .map(shape_tag)
                .collect();
            tags.reverse();
            *shape.paths.entry(tags.join("/")).or_default() += 1;

            if node.has_tag_name("item") {
                let mut children: Vec<_> = node
                    .children()
                    .filter(Node::is_element)
                    .map(|child| ItemChild {
                        tag: shape_tag(child).to_owned(),
                        empty: !child.children().any(|part| {
                            part.is_element()
                                || part.is_text()
                                    && part.text().is_some_and(|text| !text.trim().is_empty())
                        }),
                    })
                    .collect();
                children.sort();
                shape.items.push(children);
            }
        }
        shape.items.sort();
        shape.item_count = Some(shape.items.len());
        shape
    }
}

/// Return grouped structural signatures for unparsed official-account pushes.
pub async fn biz_unparsed_shapes(db: &DbCache) -> Result<Value> {
    let mut groups = BTreeMap::<UnparsedShape, usize>::new();
    let mut found_shard = false;
    for entry in std::fs::read_dir(db.db_dir().join("message"))? {
        let name = entry?.file_name();
        let source = format!("message/{}", name.to_string_lossy());
        if crate::meta::shard_relevant(&source, Some(false)) {
            continue;
        }
        found_shard = true;
        let (conn, _) = db
            .open_query_conn(&source)
            .await?
            .context("missing shard")?;
        let mut tables = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
        let names = tables.query_map([], |row| row.get::<_, String>(0))?;
        for name in names {
            let name = name?;
            if !msg_table_re().is_match(&name) {
                continue;
            }
            let mut stmt = conn.prepare(&format!(
                "SELECT local_type, WCDB_CT_message_content, message_content
                 FROM [{name}] WHERE {APPMSG_FILTER}"
            ))?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let base_type = type_code(row.get(0)?);
                let ct = row.get(1).unwrap_or(0);
                let content = decompress_message(&get_content_bytes(row, 2), ct);
                let xml = Document::parse(&content);
                if has_article_wrapper(&content, &xml)
                    && parse_biz_items(0, "", &content, true).is_empty()
                {
                    *groups
                        .entry(UnparsedShape::from_xml(base_type, xml))
                        .or_default() += 1;
                }
            }
        }
    }
    anyhow::ensure!(found_shard, "no official-account shards");
    Ok(json!(groups
        .into_iter()
        .map(|(shape, count)| json!({ "count": count, "shape": shape }))
        .collect::<Vec<_>>()))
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
                    if !msg_table_re().is_match(tname) {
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
                    clauses.push(APPMSG_FILTER.to_string());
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
        let mut unparsed = std::collections::BTreeMap::<String, usize>::new();
        for (source, username, recv_time, ct, content_bytes, mut warnings) in rows {
            let (content, decode_warnings) =
                observe::row(&source, || decompress_message(&content_bytes, ct));
            warnings.extend(decode_warnings);
            let xml = Document::parse(&content);
            let article_wrapper = has_article_wrapper(&content, &xml);
            let items = parse_biz_items(recv_time, &username, &content, article_wrapper);
            if items.is_empty() && article_wrapper {
                *unparsed.entry(source.clone()).or_default() += 1;
            }
            articles.extend(items.into_iter().map(|(item, invalid_pub_time)| {
                (
                    item,
                    warnings.clone(),
                    source.clone(),
                    xml.is_err(),
                    invalid_pub_time,
                )
            }));
        }

        for (source, count) in unparsed {
            observe::warn_source(
                "biz_article_unparsed",
                &source,
                &format!("{count} 条公众号推送无法提取文章"),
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
                8,
                "<msg><appmsg><type>5</type><mmreader><template_header/><template_detail/>\
                 <notify_msg/><publisher/><forbid_forward/><category><item>\
                 <title>synthetic notification</title><digest>synthetic digest</digest>\
                 <pub_time>7</pub_time><del_flag>0</del_flag><itemshowtype>1</itemshowtype>\
                 <url></url><shorturl/><longurl/><cover/><summary/>\
                 </item></category></mmreader></appmsg></msg>",
            ),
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
            (0, "<msg>unclassified"),
            (
                -1,
                "<msg><appmsg><type>5</type><title>generic link card</title></appmsg></msg>",
            ),
            (
                -2,
                "<msg><appmsg><type>6</type><title>file</title></appmsg></msg>",
            ),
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
        let notification = &short["data"][0];
        assert_eq!(notification["title"], "synthetic notification");
        assert_eq!(notification["url"], "");
        assert_eq!(notification["cover_url"], "");
        assert_eq!(notification["digest"], "synthetic digest");
        assert_eq!(notification["timestamp"], 7);
        assert_eq!(notification["recv_time"], 8);
        let full = q_biz_articles(&db, &names, 5, None, None, None, false)
            .await
            .unwrap();
        assert_eq!(full["meta"]["complete"], true);
        assert_eq!(full["data"].as_array().unwrap().len(), 4);
        assert_eq!(full["meta"]["warnings"][0]["code"], "xml_parse_failed");
        assert_eq!(full["meta"]["warnings"][0]["source"], source);
        for (kind, time, xml) in [
            (49, 4, "<msg><appmsg><mmreader><category><item><title>truncated"),
            (49, 5, "<msg><appmsg><mmreader><category><item><url>https://example.invalid/no-title</url></item></category></mmreader></appmsg></msg>"),
            (10000, 6, "<sysmsg>synthetic notice</sysmsg>"),
            (42, 7, "<msg nickname=\"synthetic\"/>"),
        ] {
            writer.execute(
                &format!("INSERT INTO {table} VALUES (?, ?, 0, ?)"),
                rusqlite::params![kind, time, xml],
            ).unwrap();
        }
        let unparsed = q_biz_articles(&db, &names, 2, None, None, None, false)
            .await
            .unwrap();
        assert_eq!(unparsed["meta"]["complete"], false);
        assert_eq!(unparsed["data"], short["data"]);
        assert_eq!(
            unparsed["meta"]["warnings"],
            json!([{
                "code": "biz_article_unparsed", "source": source,
                "message": "2 条公众号推送无法提取文章"
            }])
        );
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

    #[tokio::test]
    async fn groups_only_unparsed_pushes_and_serializes_structure() {
        let fixture = Fixture::new();
        let source = "message/biz_message_0.db";
        std::fs::create_dir(fixture.root.join("message")).unwrap();
        let writer = Connection::open(fixture.root.join(source)).unwrap();
        let table = "Msg_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        writer
            .execute_batch(&format!(
                "PRAGMA key=\"x'{KEY}'\"; CREATE TABLE {table}(local_type INTEGER,
                 WCDB_CT_message_content INTEGER, message_content TEXT);"
            ))
            .unwrap();
        for secret in ["synthetic-first", "synthetic-second"] {
            let xml = format!(
                "<msg sender='synthetic-attribute'><appmsg><type>5</type>\
                 <mmreader><category><item><title/><digest><![CDATA[{secret}]]></digest><url />\
                 <url>  </url><gh_synthetic/><wxid_synthetic/></item><item><title/>\
                 <digest><b>synthetic-nested</b></digest></item></category>\
                 </mmreader></appmsg></msg>"
            );
            writer
                .execute(
                    &format!("INSERT INTO {table} VALUES (?, 0, ?)"),
                    rusqlite::params![(5_i64 << 32) | 49, xml],
                )
                .unwrap();
        }

        for (kind, xml) in [
            (49, "<msg><appmsg><mmreader>synthetic-truncated"),
            (49, "<msg><appmsg><type>5</type><title>ordinary card</title></appmsg></msg>"),
            (10000, "<msg><appmsg><mmreader/></appmsg></msg>"),
            (49, "<msg><appmsg><mmreader><item><title>synthetic-parsed</title><url/></item></mmreader></appmsg></msg>"),
        ] {
            writer
                .execute(
                    &format!("INSERT INTO {table} VALUES (?, 0, ?)"),
                    rusqlite::params![kind, xml],
                )
                .unwrap();
        }

        let db = DbCache::new(
            fixture.root.clone(),
            HashMap::from([(source.into(), KEY.into())]),
        )
        .await
        .unwrap();
        let output = biz_unparsed_shapes(&db).await.unwrap();
        assert_eq!(
            output,
            json!([
                {"count": 1, "shape": {"base_type": 49, "xml_parsed": false, "paths": {}, "items": []}},
                {"count": 2, "shape": {
                    "base_type": 49, "appmsg_type": 5, "xml_parsed": true, "item_count": 2,
                    "paths": {
                        "msg": 1,
                        "msg/appmsg": 1,
                        "msg/appmsg/type": 1,
                        "msg/appmsg/mmreader": 1,
                        "msg/appmsg/mmreader/category": 1,
                        "msg/appmsg/mmreader/category/item": 2,
                        "msg/appmsg/mmreader/category/item/digest": 2,
                        "msg/appmsg/mmreader/category/item/digest/b": 1,
                        "msg/appmsg/mmreader/category/item/redacted": 2,
                        "msg/appmsg/mmreader/category/item/title": 2,
                        "msg/appmsg/mmreader/category/item/url": 2
                    },
                    "items": [
                        [{"tag": "digest", "empty": false}, {"tag": "redacted", "empty": true},
                         {"tag": "redacted", "empty": true}, {"tag": "title", "empty": true},
                         {"tag": "url", "empty": true}, {"tag": "url", "empty": true}],
                        [{"tag": "digest", "empty": false}, {"tag": "title", "empty": true}]
                    ]
                }}
            ])
        );
        assert!(!serde_json::to_string(&output)
            .unwrap()
            .contains("synthetic"));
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
