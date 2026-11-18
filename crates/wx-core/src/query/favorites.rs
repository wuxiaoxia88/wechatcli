use super::*;
pub async fn q_favorites(
    db: &DbCache,
    limit: usize,
    fav_type: Option<i64>,
    query: Option<String>,
) -> Result<Value> {
    let (result, warnings) = observe::capture(async {
        let path = db
            .get("favorite/favorite.db")
            .await?
            .context("找不到 favorite.db，请确认微信数据目录")?;

        let rows: Vec<crate::model::Favorite> = observe::spawn_blocking(move || {
            let conn = path.open()?;

            let mut clauses: Vec<&'static str> = Vec::new();
            let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

            if let Some(t) = fav_type {
                clauses.push("type = ?");
                params.push(Box::new(t));
            }
            let like_str: Option<String> = query.map(|q| {
                let esc = q
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                format!("%{}%", esc)
            });
            if let Some(ref s) = like_str {
                clauses.push("content LIKE ? ESCAPE '\\'");
                params.push(Box::new(s.clone()));
            }

            let where_clause = if clauses.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", clauses.join(" AND "))
            };
            params.push(Box::new(limit as i64));

            let sql = format!(
                "SELECT local_id, type, update_time, content, fromusr, realchatname
             FROM fav_db_item {} ORDER BY update_time DESC LIMIT ?",
                where_clause
            );

            let params_ref: Vec<&dyn rusqlite::types::ToSql> =
                params.iter().map(|p| p.as_ref()).collect();
            let mut stmt = conn
                .prepare(&sql)
                .inspect_err(|_| observe::partial("favorite/favorite.db"))?;
            let rows: Vec<crate::model::Favorite> = stmt
                .query_map(params_ref.as_slice(), |row| {
                    Ok(observe::row("favorite/favorite.db", || {
                        (
                            row.get::<_, i64>(0).warn_or(0),
                            row.get::<_, i64>(1).warn_or(0),
                            row.get::<_, i64>(2).warn_or(0),
                            row.get::<_, Option<String>>(3)
                                .warn_default()
                                .unwrap_or_default(),
                            row.get::<_, Option<String>>(4)
                                .warn_default()
                                .unwrap_or_default(),
                            row.get::<_, Option<String>>(5)
                                .warn_default()
                                .unwrap_or_default(),
                        )
                    }))
                })?
                .filter_map(|r| {
                    r.inspect_err(|_| observe::partial("favorite/favorite.db"))
                        .ok()
                })
                .map(
                    |((local_id, ftype, ts, content, fromusr, chatname), warnings)| {
                        observe::publish(warnings);
                        let type_str = match ftype {
                            1 => "文本",
                            2 => "图片",
                            5 => "文章",
                            19 => "名片",
                            20 => "视频",
                            _ => "其他",
                        };
                        // 安全截断（按 Unicode 字符而非字节）
                        let preview: String = content.chars().take(100).collect();
                        let preview = if content.chars().count() > 100 {
                            format!("{}...", preview)
                        } else {
                            preview
                        };
                        // WeChat 部分版本的 update_time 为毫秒，10位以上判定为毫秒后转秒
                        let ts_secs = if ts > 9_999_999_999 { ts / 1000 } else { ts };
                        crate::model::Favorite {
                            id: local_id,
                            r#type: type_str.into(),
                            type_num: ftype,
                            time: fmt_time(ts_secs, "%Y-%m-%d %H:%M"),
                            timestamp: ts_secs,
                            preview,
                            from: fromusr,
                            chat: chatname,
                            url: if ftype == 5 {
                                let url = extract_favorite_url(&content);
                                if Document::parse(&content).is_err() {
                                    observe::warn_source(
                                        "xml_parse_failed",
                                        "favorite/favorite.db",
                                        "收藏文章 XML 解析失败",
                                    );
                                } else if url.is_none() {
                                    observe::warn_source(
                                        "xml_field_invalid",
                                        "favorite/favorite.db",
                                        "收藏文章链接字段无效",
                                    );
                                }
                                url
                            } else {
                                None
                            },
                        }
                    },
                )
                .collect();

            Ok::<_, anyhow::Error>(rows)
        })
        .await??;

        Ok(json!({
            "count": rows.len(),
            "items": rows,
        }))
    })
    .await;
    let result: Result<Value> = result;
    let mut value = result?;
    observe::attach(&mut value, warnings);
    contract::envelope(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Fixture, KEY};

    #[tokio::test]
    async fn favorite_hints_follow_limit_and_filter() {
        let f = Fixture::new();
        let source = "favorite/favorite.db";
        std::fs::create_dir(f.root.join("favorite")).unwrap();
        let writer = Connection::open(f.root.join(source)).unwrap();
        writer
            .execute_batch(&format!(
                "PRAGMA key=\"x'{KEY}'\";
             CREATE TABLE fav_db_item(local_id INTEGER, type INTEGER, update_time INTEGER,
                content TEXT, fromusr TEXT, realchatname TEXT);
             INSERT INTO fav_db_item VALUES
                (1, 5, 2, '<item><link>https://example.invalid/valid</link></item>', NULL, NULL),
                (2, 5, 1, '<item><link>https://example.invalid/recovered</link>', NULL, NULL);"
            ))
            .unwrap();
        let db = DbCache::new(f.root.clone(), HashMap::from([(source.into(), KEY.into())]))
            .await
            .unwrap();

        let full = q_favorites(&db, 2, None, None).await.unwrap();
        assert_eq!(full["meta"]["complete"], true);
        assert_eq!(full["data"].as_array().unwrap().len(), 2);
        assert_eq!(full["meta"]["warnings"][0]["code"], "xml_parse_failed");
        assert_eq!(full["meta"]["warnings"][0]["source"], source);
        for page in [
            q_favorites(&db, 1, None, None).await.unwrap(),
            q_favorites(&db, 2, None, Some("/valid".into()))
                .await
                .unwrap(),
        ] {
            assert_eq!(page["meta"]["complete"], true);
            assert_eq!(page["meta"]["warnings"], json!([]));
            assert_eq!(page["data"].as_array().unwrap().len(), 1);
        }
    }
}
