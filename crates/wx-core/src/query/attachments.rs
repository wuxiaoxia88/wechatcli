use super::*;
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachmentCursor {
    v: u8,
    scope: String,
    ts: i64,
    shard: String,
    local_id: i64,
}

fn invalid_attachment_cursor() -> crate::Error {
    crate::Error::new("invalid_cursor", "游标无效或与当前查询不匹配")
}

fn decode_attachment_cursor(s: &str, scope: &str) -> Result<(i64, String, i64)> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    if s.len() > 4096 {
        return Err(invalid_attachment_cursor().into());
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(s)
        .map_err(|_| invalid_attachment_cursor())?;
    let c: AttachmentCursor =
        serde_json::from_slice(&bytes).map_err(|_| invalid_attachment_cursor())?;
    if c.v != 1 || c.scope != scope {
        return Err(invalid_attachment_cursor().into());
    }
    Ok((c.ts, c.shard, c.local_id))
}

fn encode_attachment_cursor(
    scope: String,
    ts: i64,
    shard: String,
    local_id: i64,
) -> Result<String> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    Ok(
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&AttachmentCursor {
            v: 1,
            scope,
            ts,
            shard,
            local_id,
        })?),
    )
}

pub async fn q_attachments(
    db: &DbCache,
    names: &Names,
    chat: &str,
    kinds: Option<Vec<String>>,
    limit: usize,
    offset: usize,
    cursor: Option<&str>,
    since: Option<i64>,
    until: Option<i64>,
    with_meta: bool,
    debug_source: bool,
) -> Result<Value> {
    let (result, warnings) = observe::capture(async {
        use crate::attachment::{AttachmentId, AttachmentKind};

        if limit == 0 || limit > 10000 {
            return Err(
                crate::Error::new("invalid_argument", "limit 必须在 1 到 10000 之间").into(),
            );
        }
        if offset > 0 && cursor.is_some() {
            return Err(
                crate::Error::new("invalid_argument", "不能同时使用 offset 和 cursor").into(),
            );
        }

        let username = resolve_username(db, chat, names)
            .await?
            .with_context(|| format!("找不到联系人: {}", chat))?;
        let display = names.display(&username);
        let chat_type = chat_type_of(&username, names);
        let is_group = chat_type == "group";

        // 解析 kinds → 低 32 bit local_type 集合
        let kind_filters: Vec<(AttachmentKind, i64)> = parse_attachment_kinds(kinds.as_deref())?;
        if kind_filters.is_empty() {
            anyhow::bail!("kinds 为空 — 当前至少传一种 image");
        }
        let lo32_types: Vec<i64> = kind_filters.iter().map(|(_, t)| *t).collect();
        // local_type → AttachmentKind 反查（mask 完后定 kind）
        let type_to_kind: HashMap<i64, AttachmentKind> =
            kind_filters.iter().map(|(k, t)| (*t, *k)).collect();

        let scope = format!(
            "{:x}",
            md5::compute(serde_json::to_vec(&(
                db.db_dir(),
                &username,
                &lo32_types,
                since,
                until,
            ))?)
        );
        let cursor_key = cursor
            .map(|c| decode_attachment_cursor(c, &scope))
            .transpose()?;

        let (shards, scanned) = find_msg_shards(db, names, &username, None, None).await?;
        if shards.is_empty() {
            anyhow::bail!("找不到 {} 的消息记录", display);
        }

        // 群聊需要 sender 显示名
        let group_nicknames = if is_group {
            load_group_nicknames(db, &username)
                .await
                .inspect_err(|_| observe::partial("contact/contact.db"))
                .unwrap_or_default()
        } else {
            HashMap::new()
        };

        type AttachmentRow = (
            (i64, String, i64, i64, String, String),
            Vec<crate::model::Warning>,
        );
        let mut all_rows: Vec<AttachmentRow> = Vec::new();
        let mut shard_hits = 0usize;
        // sender_username 是稳定 wxid，用来让 sender_contact_display / sender_group_nickname
        // 落在 attachment row 上（消除"两个同名成员的图分不清谁发的"歧义）。
        for shard in &shards {
            let rel = shard.rel_key.clone();
            let tname = shard.table.clone();
            let uname = username.clone();
            let is_group2 = is_group;
            let names_map = names.map.clone();
            let group_nicknames2 = group_nicknames.clone();
            let lo32_types2 = lo32_types.clone();
            let since2 = since;
            let until2 = until;
            let cursor_key2 = cursor_key.clone();
            // per-DB 软上限避免巨群全量加载
            let per_db_cap = (offset + limit + 1).max(limit + 1) * 2;

            let Some((conn, _)) = db.open_query_conn(&rel).await? else {
                continue;
            };

            let rows: Vec<AttachmentRow> = observe::spawn_blocking(move || {
                let id2u = conn.cached_id2u(&rel);

                // local_type 在 DB 里可能带高位 flag，过滤要 mask 低 32 bit
                let placeholders = lo32_types2
                    .iter()
                    .map(|_| "?")
                    .collect::<Vec<_>>()
                    .join(",");
                let mut clauses: Vec<String> =
                    vec![format!("(local_type & 4294967295) IN ({})", placeholders)];
                let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = lo32_types2
                    .iter()
                    .map(|t| Box::new(*t) as Box<dyn rusqlite::types::ToSql>)
                    .collect();
                if let Some(s) = since2 {
                    clauses.push("create_time >= ?".into());
                    params.push(Box::new(s));
                }
                if let Some(u) = until2 {
                    clauses.push("create_time <= ?".into());
                    params.push(Box::new(u));
                }
                if let Some((c_ts, c_shard, c_id)) = cursor_key2 {
                    clauses.push("(create_time, ?, local_id) < (?, ?, ?)".into());
                    params.push(Box::new(rel.clone()));
                    params.push(Box::new(c_ts));
                    params.push(Box::new(c_shard));
                    params.push(Box::new(c_id));
                }
                let where_clause = format!("WHERE {}", clauses.join(" AND "));

                let sql = format!(
                    "SELECT local_id, local_type, create_time, real_sender_id,
                            message_content, WCDB_CT_message_content
                     FROM [{}] {} ORDER BY create_time DESC, local_id DESC LIMIT ?",
                    tname, where_clause
                );
                params.push(Box::new(per_db_cap as i64));

                let params_ref: Vec<&dyn rusqlite::types::ToSql> =
                    params.iter().map(|p| p.as_ref()).collect();
                let mut stmt = conn.prepare(&sql).inspect_err(|_| observe::partial(&rel))?;
                let rows: Vec<AttachmentRow> = stmt
                    .query_map(params_ref.as_slice(), |row| {
                        let local_id: i64 = row.get(0)?;
                        let raw_type: i64 = row.get(1)?;
                        let lo32 = (raw_type as u64 & 0xFFFFFFFF) as i64;
                        let ts: i64 = row.get(2)?;
                        let real_sender_id: i64 = row.get(3)?;
                        Ok(observe::row(&rel, || {
                            let content_bytes = get_content_bytes(row, 4);
                            let ct: i64 = row.get::<_, i64>(5).warn_or(0);
                            let content = decompress_message(&content_bytes, ct);
                            let (sender, sender_uname) = if is_group2 {
                                (
                                    sender_label(
                                        real_sender_id,
                                        &content,
                                        true,
                                        &uname,
                                        &id2u,
                                        &names_map,
                                        &group_nicknames2,
                                    ),
                                    sender_username(real_sender_id, &content, true, &uname, &id2u),
                                )
                            } else {
                                (String::new(), String::new())
                            };
                            (local_id, rel.clone(), lo32, ts, sender, sender_uname)
                        }))
                    })?
                    .filter_map(|r| r.inspect_err(|_| observe::partial(&rel)).ok())
                    .collect();
                Ok::<_, anyhow::Error>(rows)
            })
            .await??;
            if !rows.is_empty() {
                shard_hits += 1;
            }
            all_rows.extend(rows);
        }

        // 全局按 (ts, shard, local_id) DESC 确定性排序后分页
        all_rows.sort_by(|(a, _), (b, _)| (b.3, &b.1, b.0).cmp(&(a.3, &a.1, a.0)));
        let mut paged: Vec<_> = all_rows.into_iter().skip(offset).take(limit + 1).collect();
        let has_more = paged.len() > limit;
        paged.truncate(limit);
        let next_cursor = if has_more {
            paged
                .last()
                .map(|((local_id, shard, _, ts, _, _), _)| {
                    encode_attachment_cursor(scope, *ts, shard.clone(), *local_id)
                })
                .transpose()?
        } else {
            None
        };

        // 翻成 JSON
        let mut results: Vec<Value> = Vec::with_capacity(paged.len());
        for ((local_id, _shard, lo32, ts, sender, sender_uname), warnings) in paged {
            observe::publish(warnings);
            let kind = type_to_kind
                .get(&lo32)
                .copied()
                .unwrap_or(AttachmentKind::Image); // 理论不会 fallthrough
            let id = AttachmentId {
                v: 1,
                chat: username.clone(),
                local_id,
                create_time: ts,
                kind,
                db: None,
            };
            let id_str = id.encode()?;

            let mut row = json!({
                "attachment_id": id_str,
                "kind": kind.as_str(),
                "type": fmt_type(lo32),
                "local_id": local_id,
                "timestamp": ts,
                "time": fmt_time(ts, "%Y-%m-%d %H:%M"),
            });
            if is_group && !sender.is_empty() {
                row["sender"] = Value::String(sender);
            }
            add_sender_identity(
                &mut row,
                is_group,
                &sender_uname,
                &names.map,
                &group_nicknames,
            );
            results.push(row);
        }
        let unknown_shards = chat_unknown_shards(db, names, &username);
        let session_ts = session_last_timestamp(db, &username).await;
        let meta = meta_for_shards(
            scanned,
            &shards,
            shard_hits,
            unknown_shards,
            session_ts,
            true,
            with_meta,
            debug_source,
        );

        Ok(json!({
            "chat": display,
            "username": username,
            "is_group": is_group,
            "chat_type": chat_type,
            "count": results.len(),
            "attachments": results,
            "next_cursor": next_cursor,
            "meta": meta,
        }))
    })
    .await;
    let result: Result<Value> = result;
    let mut value = result?;
    observe::attach(&mut value, warnings);
    contract::envelope(value)
}

pub async fn q_extract(
    db: &DbCache,
    _names: &Names,
    attachment_id: &str,
    output: &str,
    overwrite: bool,
) -> Result<Value> {
    let (result, warnings) = observe::capture(async {
        use crate::attachment::{
            attachment_id::AttachmentId,
            decoder::{self, V2KeyMaterial},
            image_key, resolver,
        };

        let id = AttachmentId::decode(attachment_id)
            .map_err(|_| crate::Error::new("invalid_argument", "attachment_id 无效"))?;
        let output_path = std::path::PathBuf::from(output);
        validate_output(&output_path, overwrite)?;

        // 1) 拿 message_resource.db
        let resource_path = db
            .get("message/message_resource.db")
            .await
            .map_err(resolver::resource_error)?
            .ok_or_else(|| crate::Error::new("missing_key", "附件资源库不可用，请检查密钥"))?;

        // 2) 推 wxchat_base = db_dir.parent()，再拼 attach_root
        let wxchat_base = db
            .db_dir()
            .parent()
            .ok_or_else(|| anyhow::anyhow!("db_dir 没有 parent，无法推断 xwechat_files 根目录"))?
            .to_path_buf();
        let attach_root = resolver::attach_root_for(&wxchat_base);

        // 3) blocking pool 跑 resolver + 读盘 + 解码
        let id_for_task = id.clone();
        let resource_path2 = resource_path.clone();
        let attach_root2 = attach_root.clone();
        let wxchat_base2 = wxchat_base.clone();
        let output_path2 = output_path.clone();

        let report: Value = observe::spawn_blocking(move || -> Result<Value> {
            let resolved =
                resolver::resolve_blocking(&id_for_task, &resource_path2, &attach_root2)?;

            let dat_bytes =
                std::fs::read(&resolved.dat_path).map_err(|e| extract_io_error(&e, true))?;

            // V2 image key — 平台相关。`ImageKeyMaterial` 同时给 aes_key + xor_key。
            // xor_key 不能硬编码 0x88：实测 macOS 真实账号上是 `uin & 0xff` 派生的（0xa2 等），
            // 所以这里桥接时必须把 provider 的 xor_key 透传给 V2KeyMaterial。
            // 缺 key 时让 decoder 自己抛带诊断的错。
            let provider = image_key::default_provider();
            let key_material = if let Some(p) = provider.as_ref() {
                // 从 wxchat_base 末段拿 wxid
                let wxid = wxchat_base2
                    .file_name()
                    .and_then(|s| s.to_str())
                    .warn_default()
                    .to_string();
                if wxid.is_empty() {
                    None
                } else {
                    match p.get_key(&wxid) {
                        Ok(km) => Some(km),
                        Err(e) => {
                            observe::partial("message/message_resource.db");
                            let _ = e;
                            crate::event!("[extract] image key 提取失败，V2 文件将无法解码");
                            None
                        }
                    }
                }
            } else {
                None
            };
            let v2_key = match key_material.as_ref() {
                Some(km) => V2KeyMaterial {
                    aes_key: Some(&km.aes_key),
                    xor_key: km.xor_key,
                },
                None => V2KeyMaterial::default(),
            };

            let decoded = decoder::dispatch(&dat_bytes, v2_key)?;

            // 写盘
            atomic_output(&output_path2, &decoded.data, overwrite)?;

            // 注意：不要在这里塞 `ok: true`。dispatch 会用 Response::ok(v) 包一层，
            // Response 的 `data: Value` 字段是 #[serde(flatten)] 写出的，本 payload
            // 的 `ok` 会和 Response 自带的 `ok` 在线上拼成两个同名 key，CLI 反序列化时
            // serde_json 直接报 "duplicate field"，业务请求看上去像 daemon 解析失败。
            Ok(json!({
                "kind": id_for_task.kind.as_str(),
                "md5": resolved.md5,
                "dat_path": resolved.dat_path.display().to_string(),
                "dat_size": resolved.size,
                "output": output_path2.display().to_string(),
                "output_size": decoded.data.len(),
                "format": decoded.format,
                "decoder": decoded.decoder,
            }))
        })
        .await??;

        Ok(report)
    })
    .await;
    let result: Result<Value> = result;
    let mut value = result?;
    observe::attach(&mut value, warnings);
    contract::envelope(value)
}

pub(crate) fn parse_attachment_kinds(
    kinds: Option<&[String]>,
) -> Result<Vec<(crate::attachment::AttachmentKind, i64)>> {
    use crate::attachment::AttachmentKind;
    let raw = kinds.unwrap_or(&[]);
    if raw.is_empty() {
        return Ok(vec![(AttachmentKind::Image, 3)]);
    }
    let mut out: Vec<(AttachmentKind, i64)> = Vec::with_capacity(raw.len());
    let mut seen = HashSet::<&'static str>::new();
    for k in raw {
        let (kind, t): (AttachmentKind, i64) = match k.to_ascii_lowercase().as_str() {
            "image" | "img" => (AttachmentKind::Image, 3),
            "voice" | "audio" | "video" | "file" => {
                anyhow::bail!(
                    "当前只支持 image 提取；video/file/voice 的资源路径与 decoder 还没接通"
                )
            }
            other => anyhow::bail!("未知附件类型：{}（当前仅支持 image）", other),
        };
        if seen.insert(kind.as_str()) {
            out.push((kind, t));
        }
    }
    Ok(out)
}

fn output_exists() -> crate::Error {
    let mut e = crate::Error::new("output_exists", "目标 <输出路径> 已存在");
    e.hint = Some("请加 --overwrite 覆盖，或换一个输出路径。".into());
    e
}

fn extract_io_error(e: &std::io::Error, source: bool) -> crate::Error {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::AlreadyExists => output_exists(),
        ErrorKind::PermissionDenied => crate::Error::new("permission_denied", "文件访问权限不足"),
        ErrorKind::NotFound if source => {
            crate::Error::new("source_not_found", "附件源文件不存在或已清理")
        }
        ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::IsADirectory => {
            crate::Error::new("invalid_argument", "输出目录不存在或输出路径类型不正确")
        }
        _ => crate::Error::new(
            if source {
                "media_read_failed"
            } else {
                "output_write_failed"
            },
            "文件读写失败",
        ),
    }
}

fn output_parent(path: &std::path::Path) -> &std::path::Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
}

fn validate_output(path: &std::path::Path, overwrite: bool) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(_) if !overwrite => return Err(output_exists().into()),
        Ok(m) if m.is_dir() => {
            return Err(crate::Error::new("invalid_argument", "输出路径不能是目录").into())
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(extract_io_error(&e, false).into()),
    }
    let m = std::fs::metadata(output_parent(path)).map_err(|e| extract_io_error(&e, false))?;
    if !m.is_dir() {
        return Err(crate::Error::new("invalid_argument", "输出目录不存在").into());
    }
    Ok(())
}

// Same-directory staging; the guard removes temporary files on every error path.
fn atomic_output(path: &std::path::Path, data: &[u8], overwrite: bool) -> Result<()> {
    use std::io::Write;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    validate_output(path, overwrite)?;
    let (mut file, cleanup) = loop {
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp =
            output_parent(path).join(format!(".wx-extract-{}-{seq}.tmp", std::process::id()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&temp) {
            Ok(file) => break (file, Cleanup(temp)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(extract_io_error(&e, false).into()),
        }
    };
    file.write_all(data)
        .and_then(|_| file.sync_all())
        .map_err(|e| extract_io_error(&e, false))?;
    drop(file);
    if overwrite {
        crate::disk::replace_file(&cleanup.0, path).map_err(|e| {
            if let Some(io) = e.downcast_ref::<std::io::Error>() {
                extract_io_error(io, false).into()
            } else {
                e
            }
        })?;
    } else {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt;
            let from = std::ffi::CString::new(cleanup.0.as_os_str().as_bytes())
                .map_err(|_| crate::Error::new("invalid_argument", "输出路径无效"))?;
            let to = std::ffi::CString::new(path.as_os_str().as_bytes())
                .map_err(|_| crate::Error::new("invalid_argument", "输出路径无效"))?;
            // RENAME_EXCL prevents replacing a destination created after validation.
            // SAFETY: both pointers are valid NUL-terminated paths for the call.
            if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } != 0 {
                return Err(extract_io_error(&std::io::Error::last_os_error(), false).into());
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            // hard_link fails atomically with AlreadyExists if `path` exists.
            std::fs::hard_link(&cleanup.0, path).map_err(|e| extract_io_error(&e, false))?;
            let _ = std::fs::remove_file(&cleanup.0);
        }
    }
    Ok(())
}

#[cfg(test)]
mod output_tests {
    use super::*;
    #[test]
    fn output_failures_and_atomic_overwrite() {
        let f = crate::testutil::Fixture::new();
        let path = f.root.join("output");
        atomic_output(&path, b"first", false).unwrap();
        let e = atomic_output(&path, b"second", false).unwrap_err();
        let e = crate::Error::from_anyhow(&e);
        assert_eq!(e.code, "output_exists");
        assert!(e.hint.unwrap().contains("--overwrite"));
        assert!(!e.message.contains(f.root.to_str().unwrap()));
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        atomic_output(&path, b"second", true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        assert_eq!(
            crate::Error::from_anyhow(
                &atomic_output(&f.root.join("missing/out"), b"x", false).unwrap_err()
            )
            .code,
            "invalid_argument"
        );
        assert!(std::fs::read_dir(&f.root).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".wx-extract-")));
    }
    #[test]
    fn output_permissions_and_error_mapping() {
        use std::os::unix::fs::PermissionsExt;
        let f = crate::testutil::Fixture::new();
        let dir = f.root.join("readonly");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = atomic_output(&dir.join("out"), b"synthetic", false);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            crate::Error::from_anyhow(&result.unwrap_err()).code,
            "permission_denied"
        );
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
        for (kind, source, code) in [
            (std::io::ErrorKind::NotFound, true, "source_not_found"),
            (std::io::ErrorKind::Other, false, "output_write_failed"),
            (std::io::ErrorKind::Other, true, "media_read_failed"),
        ] {
            assert_eq!(
                extract_io_error(&std::io::Error::from(kind), source).code,
                code
            );
        }
    }
    #[tokio::test]
    async fn invalid_id_is_argument_error() {
        let f = crate::testutil::Fixture::new();
        let db = DbCache::new(f.root.clone(), Default::default())
            .await
            .unwrap();
        let names = Names {
            aliases: Default::default(),
            map: Default::default(),
            md5_to_uname: Default::default(),
            msg_db_keys: vec![],
            biz_msg_db_keys: vec![],
            verify_flags: Default::default(),
        };
        let e = q_extract(&db, &names, "invalid!", "unused", false)
            .await
            .unwrap_err();
        assert_eq!(crate::Error::from_anyhow(&e).code, "invalid_argument");
    }

    #[tokio::test]
    async fn attachments_cursor_paginates_deterministically() {
        let f = crate::testutil::Fixture::new();
        let msg_dir = f.root.join("message");
        std::fs::create_dir_all(&msg_dir).unwrap();
        let uname = "synthetic_att_user";
        let table = format!("Msg_{:x}", md5::compute(uname.as_bytes()));
        let conn = rusqlite::Connection::open(msg_dir.join("message_0.db")).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA key=\"x'{}'\";
             CREATE TABLE Name2Id(rowid INTEGER PRIMARY KEY, user_name TEXT);
             INSERT INTO Name2Id VALUES (1, '{uname}');
             CREATE TABLE [{table}](
               local_id INTEGER PRIMARY KEY AUTOINCREMENT,
               local_type INTEGER,
               create_time INTEGER,
               real_sender_id INTEGER,
               message_content TEXT,
               WCDB_CT_message_content INTEGER
             );
             INSERT INTO [{table}](local_type, create_time, real_sender_id, message_content, WCDB_CT_message_content)
             VALUES (3, 100, 1, '<msg/>', 0),
                    (3, 100, 1, '<msg/>', 0),
                    (3, 200, 1, '<msg/>', 0);",
            crate::testutil::KEY
        ))
        .unwrap();
        let db = DbCache::new(
            f.root.clone(),
            HashMap::from([("message/message_0.db".into(), crate::testutil::KEY.into())]),
        )
        .await
        .unwrap();
        let names = Names {
            aliases: Default::default(),
            map: HashMap::from([(uname.into(), "Peer".into())]),
            md5_to_uname: HashMap::from([(table[4..].into(), uname.into())]),
            msg_db_keys: vec!["message/message_0.db".into()],
            biz_msg_db_keys: vec![],
            verify_flags: Default::default(),
        };
        let p1 = q_attachments(
            &db, &names, uname, None, 2, 0, None, None, None, false, false,
        )
        .await
        .unwrap();
        assert_eq!(p1["data"].as_array().unwrap().len(), 2);
        let c1 = p1["next_cursor"].as_str().unwrap();
        let p2 = q_attachments(
            &db,
            &names,
            uname,
            None,
            2,
            0,
            Some(c1),
            None,
            None,
            false,
            false,
        )
        .await
        .unwrap();
        assert_eq!(p2["data"].as_array().unwrap().len(), 1);
        assert!(p2["next_cursor"].is_null());
        let mut ids: Vec<i64> = p1["data"]
            .as_array()
            .unwrap()
            .iter()
            .chain(p2["data"].as_array().unwrap().iter())
            .map(|v| v["local_id"].as_i64().unwrap())
            .collect();
        ids.sort();
        assert_eq!(ids, vec![1, 2, 3]);
        let bad = q_attachments(
            &db,
            &names,
            uname,
            None,
            2,
            0,
            Some("not-a-cursor"),
            None,
            None,
            false,
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(crate::Error::from_anyhow(&bad).code, "invalid_cursor");
    }
}
