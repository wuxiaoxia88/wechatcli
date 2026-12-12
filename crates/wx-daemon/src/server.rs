pub async fn checkpoint_sync() -> Result<()> {
    if let Some(sync) = SYNC.get() {
        sync.lock().await.state.checkpoint()?;
    }
    Ok(())
}

use anyhow::{Context, Result};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::cache::DbCache;
use super::query::Names;
use crate::ipc::{Request, Response};

static VOICE: std::sync::OnceLock<wx_core::voice::service::Service> = std::sync::OnceLock::new();
static OCR: std::sync::OnceLock<wx_core::ocr::service::Service> = std::sync::OnceLock::new();
static SYNC: std::sync::OnceLock<tokio::sync::Mutex<wx_core::sync::Sync>> =
    std::sync::OnceLock::new();
pub async fn start_sync(db: Arc<DbCache>) -> Result<()> {
    let state = wx_core::state::State::open(
        &crate::config::cli_dir().join("state.db"),
        &wx_core::keystore::account_hash(db.db_dir()),
    )?;
    let mut engine = wx_core::sync::Sync::new(state);
    let cfg = crate::config::load_config()?;
    VOICE
        .set(wx_core::voice::service::Service::new(
            wx_core::voice::asr::Queue::new(crate::config::cli_dir().join("models"), cfg.asr)?,
            crate::config::cli_dir().join("state.db"),
            wx_core::keystore::account_hash(db.db_dir()),
        ))
        .map_err(|_| anyhow::anyhow!("voice already initialized"))?;
    OCR.set(wx_core::ocr::service::Service::new(
        wx_core::ocr::engine::Queue::new(cfg.ocr)?,
        crate::config::cli_dir().join("state.db"),
        wx_core::keystore::account_hash(db.db_dir()),
    ))
    .map_err(|_| anyhow::anyhow!("ocr already initialized"))?;
    let settings = cfg.sync;
    engine.journal_limit = settings.journal_limit;
    engine.tail_limit = settings.tail_rows;
    engine.poll(&db).await?;
    SYNC.set(tokio::sync::Mutex::new(engine))
        .map_err(|_| anyhow::anyhow!("sync already initialized"))?;
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(settings.poll_ms)).await;
            let result = { SYNC.get().unwrap().lock().await.poll(&db).await };
            if let Err(e) = result {
                SYNC.get().unwrap().lock().await.record_failure();
                crate::event!(
                    "[sync] ingest failed: {}",
                    wx_core::Error::from_anyhow(&e).code
                );
            }
        }
    });
    Ok(())
}

/// 启动 IPC server（Unix socket / Windows named pipe）
pub async fn serve(db: Arc<DbCache>, names: Arc<tokio::sync::RwLock<Arc<Names>>>) -> Result<()> {
    #[cfg(unix)]
    serve_unix(db, names).await?;
    #[cfg(windows)]
    serve_windows(db, names).await?;
    Ok(())
}

#[cfg(unix)]
async fn serve_unix(db: Arc<DbCache>, names: Arc<tokio::sync::RwLock<Arc<Names>>>) -> Result<()> {
    use tokio::net::UnixListener;
    let sock_path = crate::config::sock_path();

    // 删除旧 socket 文件
    if sock_path.exists() {
        let _ = tokio::fs::remove_file(&sock_path).await;
    }

    let listener = UnixListener::bind(&sock_path)?;
    // 设置权限 0600
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;
    }

    crate::event!("[server] 监听 {}", sock_path.display());

    loop {
        let (stream, _) = listener.accept().await?;
        let db2 = Arc::clone(&db);
        let names2 = Arc::clone(&names);

        tokio::spawn(async move {
            if let Err(e) = handle_connection_unix(stream, db2, names2, OCR.get()).await {
                crate::event!("[server] 连接处理错误: {}", e);
            }
        });
    }
}

#[cfg(unix)]
async fn handle_connection_unix(
    stream: tokio::net::UnixStream,
    db: Arc<DbCache>,
    names: Arc<tokio::sync::RwLock<Arc<Names>>>,
    ocr_service: Option<&wx_core::ocr::service::Service>,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    let line = match lines.next_line().await? {
        Some(l) => l,
        None => return Ok(()),
    };

    // 解析请求
    let req: Request = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(e) => {
            let resp = Response::err(format!("JSON 解析错误: {}", e));
            writer.write_all(resp.to_json_line()?.as_bytes()).await?;
            return Ok(());
        }
    };

    // Dropping the dispatch future cancels queued voice/OCR jobs when a client exits.
    let cancelable_request = matches!(
        &req,
        Request::TranscribeVoice { .. }
            | Request::OcrRecognize { .. }
            | Request::History {
                transcribe: true,
                ..
            }
            | Request::History { ocr: true, .. }
            | Request::SyncPull {
                transcribe: true,
                ..
            }
            | Request::SyncPull { ocr: true, .. }
    );
    let resp = if cancelable_request {
        tokio::select! {
            response = dispatch(req, &db, &names, ocr_service) => response,
            _ = lines.next_line() => return Ok(()),
        }
    } else {
        dispatch(req, &db, &names, ocr_service).await
    };
    writer.write_all(resp.to_json_line()?.as_bytes()).await?;
    Ok(())
}

#[cfg(windows)]
const WINDOWS_PIPE_NAME: &str = r"\\.\pipe\wx-cli-daemon";

#[cfg(windows)]
async fn serve_windows(
    db: Arc<DbCache>,
    names: Arc<tokio::sync::RwLock<Arc<Names>>>,
) -> Result<()> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(WINDOWS_PIPE_NAME)?;
    crate::event!("[server] 监听 {}", WINDOWS_PIPE_NAME);

    loop {
        server.connect().await?;
        let connected = server;
        server = ServerOptions::new().create(WINDOWS_PIPE_NAME)?;

        let db2 = Arc::clone(&db);
        let names2 = Arc::clone(&names);
        tokio::spawn(async move {
            if let Err(e) = handle_connection_windows(connected, db2, names2).await {
                crate::event!("[server] 连接处理错误: {}", e);
            }
        });
    }
}

#[cfg(windows)]
async fn handle_connection_windows(
    conn: tokio::net::windows::named_pipe::NamedPipeServer,
    db: Arc<DbCache>,
    names: Arc<tokio::sync::RwLock<Arc<Names>>>,
) -> Result<()> {
    let (reader, mut writer) = tokio::io::split(conn);
    let mut lines = BufReader::new(reader).lines();

    let line = match lines.next_line().await? {
        Some(l) => l,
        None => return Ok(()),
    };

    let req: Request = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(e) => {
            let resp = Response::err(format!("JSON 解析错误: {}", e));
            writer.write_all(resp.to_json_line()?.as_bytes()).await?;
            return Ok(());
        }
    };

    // Dropping the dispatch future cancels queued voice/OCR jobs when a client exits.
    let cancelable_request = matches!(
        &req,
        Request::TranscribeVoice { .. }
            | Request::OcrRecognize { .. }
            | Request::History {
                transcribe: true,
                ..
            }
            | Request::History { ocr: true, .. }
            | Request::SyncPull {
                transcribe: true,
                ..
            }
            | Request::SyncPull { ocr: true, .. }
    );
    let resp = if cancelable_request {
        tokio::select! {
            response = dispatch(req, &db, &names, OCR.get()) => response,
            _ = lines.next_line() => return Ok(()),
        }
    } else {
        dispatch(req, &db, &names, OCR.get()).await
    };
    writer.write_all(resp.to_json_line()?.as_bytes()).await?;
    Ok(())
}

async fn dispatch(
    req: Request,
    db: &DbCache,
    names: &tokio::sync::RwLock<Arc<Names>>,
    ocr_service: Option<&wx_core::ocr::service::Service>,
) -> Response {
    let transcribe = matches!(
        &req,
        Request::History {
            transcribe: true,
            ..
        } | Request::SyncPull {
            transcribe: true,
            ..
        }
    );
    let ocr = matches!(
        &req,
        Request::History { ocr: true, .. } | Request::SyncPull { ocr: true, .. }
    );
    if let Request::TranscribeVoice { chat, id } = &req {
        let result: Result<serde_json::Value> = async {
            let service = VOICE
                .get()
                .ok_or_else(|| anyhow::anyhow!("voice unavailable"))?;
            let names = names.read().await.clone();
            let server_id = wx_core::voice::service::resolve(db, &names, chat, id).await?;
            let result = service.transcribe(db, server_id).await?;
            Ok(serde_json::json!({"data":[result],"meta":wx_core::model::Meta::default()}))
        }
        .await;
        return match result {
            Ok(v) => Response::ok(v),
            Err(e) => Response::from_error(&e),
        };
    }
    if let Request::OcrRecognize { chat, id } = &req {
        let result: Result<serde_json::Value> = async {
            let service = ocr_service.ok_or_else(|| anyhow::anyhow!("ocr unavailable"))?;
            let names = names.read().await.clone();
            let attachment_id = wx_core::ocr::service::resolve(db, &names, chat, id).await?;
            let result = service.recognize_attachment(db, &attachment_id).await?;
            Ok(serde_json::json!({"data":[result],"meta":wx_core::model::Meta::default()}))
        }
        .await;
        return match result {
            Ok(v) => Response::ok(v),
            Err(e) => Response::from_error(&e),
        };
    }
    let mut response = dispatch_query(req, db, names).await;
    if transcribe && response.ok {
        let result = match VOICE.get() {
            Some(service) => service.enrich_response(db, &mut response.data).await,
            None => Err(anyhow::anyhow!("voice unavailable")),
        };
        if let Err(e) = result {
            return Response::from_error(&e);
        }
    }
    if ocr && response.ok {
        let result = match ocr_service {
            Some(service) => service.enrich_response(db, &mut response.data).await,
            None => Err(anyhow::anyhow!("ocr unavailable")),
        };
        if let Err(e) = result {
            return Response::from_error(&e);
        }
    }
    response
}

async fn dispatch_query(
    req: Request,
    db: &DbCache,
    names: &tokio::sync::RwLock<Arc<Names>>,
) -> Response {
    use super::query;
    use crate::ipc::Request::*;

    // 取 guard → O(1) clone Arc → 立即 drop 锁。后续 await 期间不持有锁，
    // 多个并发 IPC 请求可以真正并行。Names 本身不可变（由 daemon 启动时
    // 一次性构建），共享 Arc 即可。
    let names_arc: Arc<Names> = {
        let guard = names.read().await;
        Arc::clone(&*guard)
    };

    if matches!(
        req,
        SyncPull { .. }
            | WatchPull { .. }
            | SyncAck { .. }
            | McpStatus
            | SyncStatus
            | SyncReset { .. }
            | SyncBaseline { .. }
            | NewMessages { .. }
    ) {
        let result: Result<serde_json::Value> = async {
            let mut sync = SYNC
                .get()
                .ok_or_else(|| anyhow::anyhow!("sync unavailable"))?
                .lock()
                .await;
            // The rebuild performs its own source scan. An ordinary poll could
            // trim the old journal before the rebuild has a chance to fail.
            if !matches!(req, SyncBaseline { .. }) {
                sync.poll(db).await?;
            }
            match req {
                SyncPull {
                    consumer,
                    after,
                    limit,
                    ..
                } => Ok(serde_json::to_value(
                    sync.pull(db, &names_arc, consumer.as_deref(), after.as_deref(), limit)
                        .await?,
                )?),
                WatchPull { limit } => Ok(serde_json::to_value(
                    sync.pull_for_auto_ack(db, &names_arc, "__watch__", limit).await?,
                )?),
                SyncAck { consumer, cursor } => sync.ack(&consumer, &cursor),
                SyncStatus => sync.status(),
                McpStatus => {
                    let mut value = sync.status()?;
                    let audit = wx_core::disk::audit(&crate::config::cli_dir())?;
                    value["data"][0]["disk"] = serde_json::json!({"total_bytes":audit.total_bytes,"state_db_bytes":audit.state_db_bytes,"logs_over_quota":audit.logs_over_quota,"data_over_quota":audit.data_over_quota});
                    value["data"][0]["daemon_ready"] = serde_json::json!(true);
                    value["data"][0]["keychain_authorized"] = serde_json::json!(true);
                    let known = wx_core::keystore::load_keys(db.db_dir())?.into_keys().collect();
                    let missing = wx_core::scanner::list_missing_encrypted_db_paths(db.db_dir(), &known);
                    let critical_missing = missing.iter().filter(|m| wx_core::scanner::is_critical_missing_db(&m.rel)).count();
                    value["data"][0]["keys_complete"] = serde_json::json!(critical_missing == 0);
                    value["data"][0]["missing_critical_key_count"] = serde_json::json!(critical_missing);
                    value["data"][0]["missing_optional_key_count"] = serde_json::json!(missing.len() - critical_missing);
                    if critical_missing > 0 {
                        value["meta"]["complete"] = serde_json::json!(false);
                        if let Some(warnings) = value["meta"]["warnings"].as_array_mut() {
                            for source in missing.iter().filter(|m| wx_core::scanner::is_critical_missing_db(&m.rel)) {
                                warnings.push(serde_json::json!({"code":"missing_key","source":source.rel,"message":"核心数据库缺少密钥"}));
                            }
                        }
                    }
                    Ok(value)
                },
                SyncReset {
                    consumer,
                    delete,
                    all,
                } => sync.reset(consumer.as_deref(), delete, all),
                SyncBaseline { backfill_days } => {
                    sync.baseline(db, backfill_days).await?;
                    let mut response = sync.status()?;
                    response["next_cursor"] = serde_json::json!(sync.cursor(0)?);
                    Ok(response)
                }
                NewMessages { limit, .. } => {
                    let response = sync
                        .pull_for_auto_ack(db, &names_arc, "__new_messages__", limit)
                        .await?;
                    let output = serde_json::to_value(response)?;
                    let cursor = output["next_cursor"].as_str().context("后台响应缺少游标")?;
                    sync.ack("__new_messages__", cursor)?;
                    Ok(output)
                }
                _ => unreachable!(),
            }
        }
        .await;
        return match result {
            Ok(v) => Response::ok(v),
            Err(e) => Response::from_error(&e),
        };
    }
    match req {
        McpStatus
        | SyncPull { .. }
        | WatchPull { .. }
        | SyncAck { .. }
        | SyncStatus
        | SyncReset { .. }
        | SyncBaseline { .. } => {
            unreachable!()
        }
        OcrStatus => match wx_core::query::contract::envelope(wx_core::ocr::status()) {
            Ok(value) => Response::ok(value),
            Err(error) => Response::from_error(&error),
        },
        TranscribeVoice { .. } | OcrRecognize { .. } => unreachable!(),
        ResolveChat { chat } => match query::resolve_username(db, &chat, &names_arc).await {
            Ok(Some(username)) => Response::ok(
                serde_json::json!({"data":[{"username":username}],"meta":wx_core::model::Meta::default(),"next_cursor":null}),
            ),
            Ok(None) => {
                Response::from_error(&wx_core::Error::new("chat_not_found", "未找到会话").into())
            }
            Err(e) => Response::from_error(&e),
        },
        Ping => Response::ok(serde_json::json!({ "pong": true })),
        Sessions {
            include_folded,
            limit,
            with_meta,
            debug_source,
        } => match query::q_sessions_expanded(
            db,
            &names_arc,
            limit,
            with_meta,
            debug_source,
            include_folded,
        )
        .await
        {
            Ok(v) => Response::ok(v),
            Err(e) => Response::from_error(&e),
        },
        History {
            chat,
            limit,
            offset,
            since,
            until,
            after_ts,
            before_ts,
            msg_type,
            cursor,
            ..
        } => {
            let since = match (since, before_ts) {
                (Some(s), Some(b)) => Some(s.max(b.saturating_add(1))),
                (s, None) => s,
                (None, Some(b)) => Some(b.saturating_add(1)),
            };
            let until = match (until, after_ts) {
                (Some(u), Some(a)) => Some(u.min(a.saturating_sub(1))),
                (u, None) => u,
                (None, Some(a)) => Some(a.saturating_sub(1)),
            };
            match query::page::messages_page(
                db,
                &names_arc,
                Some(vec![chat]),
                None,
                query::page::PageOptions {
                    global_scope: false,
                    limit,
                    offset,
                    since,
                    until,
                    msg_type,
                    cursor: cursor.as_deref(),
                },
            )
            .await
            .and_then(|v| Ok(serde_json::to_value(v)?))
            {
                Ok(v) => Response::ok(v),
                Err(e) => Response::from_error(&e),
            }
        }
        Search {
            keyword,
            chats,
            limit,
            since,
            until,
            msg_type,
            cursor,
            ..
        } => {
            match query::page::messages_page(
                db,
                &names_arc,
                chats,
                Some(&keyword),
                query::page::PageOptions {
                    global_scope: false,
                    limit,
                    offset: 0,
                    since,
                    until,
                    msg_type,
                    cursor: cursor.as_deref(),
                },
            )
            .await
            .and_then(|v| {
                let out = wx_core::model::ListResponse {
                    data: v
                        .data
                        .into_iter()
                        .map(|message| wx_core::model::SearchHit { message })
                        .collect::<Vec<_>>(),
                    meta: v.meta,
                    next_cursor: v.next_cursor,
                };
                Ok(serde_json::to_value(out)?)
            }) {
                Ok(v) => Response::ok(v),
                Err(e) => Response::from_error(&e),
            }
        }
        Contacts { query, limit } => {
            match query::q_contacts(&names_arc, query.as_deref(), limit).await {
                Ok(v) => Response::ok(v),
                Err(e) => Response::from_error(&e),
            }
        }
        Unread {
            limit,
            filter,
            with_meta,
            debug_source,
        } => match query::q_unread(db, &names_arc, limit, filter, with_meta, debug_source).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::from_error(&e),
        },
        Members { chat } => match query::q_members(db, &names_arc, &chat).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::from_error(&e),
        },
        NewMessages { .. } => unreachable!(),
        Favorites {
            limit,
            fav_type,
            query,
        } => match query::q_favorites(db, limit, fav_type, query).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::from_error(&e),
        },
        Stats {
            chat,
            since,
            until,
            with_meta,
            debug_source,
        } => {
            match query::q_stats(db, &names_arc, &chat, since, until, with_meta, debug_source).await
            {
                Ok(v) => Response::ok(v),
                Err(e) => Response::from_error(&e),
            }
        }
        SnsNotifications {
            limit,
            since,
            until,
            include_read,
        } => {
            match query::q_sns_notifications(db, &names_arc, limit, since, until, include_read)
                .await
            {
                Ok(v) => Response::ok(v),
                Err(e) => Response::from_error(&e),
            }
        }
        SnsFeed {
            limit,
            since,
            until,
            user,
        } => match query::q_sns_feed(db, &names_arc, limit, since, until, user.as_deref()).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::from_error(&e),
        },
        SnsSearch {
            keyword,
            limit,
            since,
            until,
            user,
        } => {
            match query::q_sns_search(
                db,
                &names_arc,
                &keyword,
                limit,
                since,
                until,
                user.as_deref(),
            )
            .await
            {
                Ok(v) => Response::ok(v),
                Err(e) => Response::from_error(&e),
            }
        }
        Timeline {
            limit,
            offset,
            cursor,
            since,
            until,
            after_ts,
            msg_type,
            with_meta,
            debug_source,
        } => {
            match query::q_timeline(
                db,
                &names_arc,
                limit,
                offset,
                cursor.as_deref(),
                since,
                until,
                after_ts,
                msg_type,
                with_meta,
                debug_source,
            )
            .await
            {
                Ok(v) => Response::ok(v),
                Err(e) => Response::from_error(&e),
            }
        }
        ReloadConfig => match reload_config(db, names).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::from_error(&e),
        },
        BizArticles {
            limit,
            account,
            since,
            until,
            unread,
        } => {
            match query::q_biz_articles(db, &names_arc, limit, account, since, until, unread).await
            {
                Ok(v) => Response::ok(v),
                Err(e) => Response::from_error(&e),
            }
        }
        Attachments {
            chat,
            kinds,
            limit,
            offset,
            cursor,
            since,
            until,
            with_meta,
            debug_source,
        } => {
            match query::q_attachments(
                db,
                &names_arc,
                &chat,
                kinds,
                limit,
                offset,
                cursor.as_deref(),
                since,
                until,
                with_meta,
                debug_source,
            )
            .await
            {
                Ok(v) => Response::ok(v),
                Err(e) => Response::from_error(&e),
            }
        }
        Extract {
            attachment_id,
            output,
            overwrite,
        } => match query::q_extract(db, &names_arc, &attachment_id, &output, overwrite).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::from_error(&e),
        },
    }
}

/// 重新加载 Keychain，并刷新 Names（msg_db_keys / contact 显示名）。
async fn reload_config(
    db: &DbCache,
    names: &tokio::sync::RwLock<Arc<Names>>,
) -> Result<serde_json::Value> {
    use super::{collect_db_keys, is_biz_msg_db_key, is_msg_db_key};
    use crate::config;

    let cfg = config::load_config()?;
    if cfg.db_dir != db.db_dir() {
        return Err(wx_core::Error::new(
            "account_changed",
            "账号目录已变化，请重启 daemon 以切换同步账号",
        )
        .into());
    }
    let all_keys: std::collections::HashMap<String, String> =
        wx_core::keystore::load_keys(&cfg.db_dir)?
            .into_iter()
            .collect();
    let key_count = all_keys.len();
    db.replace_keys(all_keys.clone()).await;

    let msg_db_keys = collect_db_keys(&all_keys, is_msg_db_key);
    let biz_msg_db_keys = collect_db_keys(&all_keys, is_biz_msg_db_key);

    let names_raw = super::query::load_names(db).await?;
    let mut new_names = names_raw;
    new_names.msg_db_keys = msg_db_keys.clone();
    new_names.biz_msg_db_keys = biz_msg_db_keys;
    let contact_count = new_names.map.len();
    {
        let mut guard = names.write().await;
        *guard = Arc::new(new_names);
    }

    crate::event!(
        "[server] ReloadConfig: keys={} msg_shards={} contacts={}",
        key_count,
        msg_db_keys.len(),
        contact_count
    );

    Ok(serde_json::json!({
        "reloaded": true,
        "keys": key_count,
        "msg_shards": msg_db_keys.len(),
        "contacts": contact_count,
    }))
}

#[cfg(all(test, target_os = "macos"))]
mod ocr_regression {
    use super::*;
    use std::{collections::HashMap, fs, path::PathBuf, time::Duration};
    use tokio::net::UnixStream;
    use wx_core::attachment::{AttachmentId, AttachmentKind};

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    async fn request(
        db: &Arc<DbCache>,
        names: &Arc<tokio::sync::RwLock<Arc<Names>>>,
        service: &Arc<wx_core::ocr::service::Service>,
        request: Request,
    ) -> serde_json::Value {
        let (client, server) = UnixStream::pair().unwrap();
        let (db, names, service) = (db.clone(), names.clone(), service.clone());
        let handler =
            tokio::spawn(
                async move { handle_connection_unix(server, db, names, Some(&service)).await },
            );
        let (reader, mut writer) = client.into_split();
        writer
            .write_all(format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes())
            .await
            .unwrap();
        let mut lines = BufReader::new(reader).lines();
        let response = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        handler.await.unwrap().unwrap();
        serde_json::from_str(&response).unwrap()
    }

    #[tokio::test]
    async fn malformed_ocr_does_not_interrupt_sessions_over_ipc() {
        const CHAT: &str = "synthetic_ocr_peer";
        const TS: i64 = 1_735_689_600;
        const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let root = Fixture(std::env::temp_dir().join(format!("wx-m11-ipc-{}", std::process::id())));
        let db_dir = root.0.join("db_storage");
        let resource_path = "message/message_resource.db";
        let session_path = "session/session.db";
        fs::create_dir_all(db_dir.join("message")).unwrap();
        fs::create_dir_all(db_dir.join("session")).unwrap();

        let session = rusqlite::Connection::open(db_dir.join(session_path)).unwrap();
        session.execute_batch(&format!(
            "PRAGMA key=\"x'{KEY}'\";
             CREATE TABLE SessionTable(username TEXT, unread_count INTEGER, summary BLOB,
               last_timestamp INTEGER, last_msg_type INTEGER, last_msg_sender TEXT, last_sender_display_name TEXT);
             INSERT INTO SessionTable VALUES('{CHAT}', 0, x'', {TS}, 3, '', '');"
        )).unwrap();
        let resource = rusqlite::Connection::open(db_dir.join(resource_path)).unwrap();
        resource
            .execute_batch(&format!(
                "PRAGMA key=\"x'{KEY}'\";
             CREATE TABLE ChatName2Id(rowid INTEGER PRIMARY KEY, user_name TEXT);
             INSERT INTO ChatName2Id VALUES(1, '{CHAT}');
             CREATE TABLE MessageResourceInfo(chat_id INTEGER, message_local_id INTEGER,
               message_local_type INTEGER, message_create_time INTEGER, packed_info BLOB);"
            ))
            .unwrap();
        let attach_dir = root
            .0
            .join("msg/attach")
            .join(format!("{:x}", md5::compute(CHAT)))
            .join("2025-01/Img");
        fs::create_dir_all(&attach_dir).unwrap();
        let db = Arc::new(
            DbCache::new(
                db_dir,
                HashMap::from([
                    (session_path.into(), KEY.into()),
                    (resource_path.into(), KEY.into()),
                ]),
            )
            .await
            .unwrap(),
        );
        let names = Arc::new(tokio::sync::RwLock::new(Arc::new(Names {
            aliases: HashMap::new(),
            map: HashMap::from([(CHAT.into(), "Synthetic OCR".into())]),
            md5_to_uname: HashMap::new(),
            msg_db_keys: Vec::new(),
            biz_msg_db_keys: Vec::new(),
            verify_flags: HashMap::new(),
        })));
        let service = Arc::new(wx_core::ocr::service::Service::new(
            wx_core::ocr::engine::Queue::new(Default::default()).unwrap(),
            root.0.join("state.db"),
            "synthetic".into(),
        ));
        let status = request(&db, &names, &service, Request::OcrStatus).await;
        assert_eq!(status["ok"], true);
        assert_eq!(status["data"][0]["backend"], "apple-vision");
        assert_eq!(status["data"][0]["hevc_decoder"], "videotoolbox");

        // Oversized BMP metadata in a tiny buffer, checked before allocating pixels.
        let mut huge = vec![0; 58];
        huge[..2].copy_from_slice(b"BM");
        huge[2..6].copy_from_slice(&58u32.to_le_bytes());
        huge[10..14].copy_from_slice(&54u32.to_le_bytes());
        huge[14..18].copy_from_slice(&40u32.to_le_bytes());
        huge[18..22].copy_from_slice(&20000u32.to_le_bytes());
        huge[22..26].copy_from_slice(&20000u32.to_le_bytes());
        huge[26..28].copy_from_slice(&1u16.to_le_bytes());
        huge[28..30].copy_from_slice(&24u16.to_le_bytes());
        for (i, invalid) in [
            &[0xff, 0xd8, 0xff, 0xe0, 0, 16][..],
            b"wxgf\0\0\x01\x26",
            b"",
            &huge,
        ]
        .into_iter()
        .enumerate()
        {
            let local_id = i as i64 + 1;
            let md5 = format!("{local_id:032x}");
            resource
                .execute(
                    "INSERT INTO MessageResourceInfo VALUES (1, ?1, 3, ?2, ?3)",
                    rusqlite::params![local_id, TS, md5.as_bytes()],
                )
                .unwrap();
            fs::write(
                attach_dir.join(format!("{md5}.dat")),
                invalid.iter().map(|byte| byte ^ 0x55).collect::<Vec<_>>(),
            )
            .unwrap();
            let id = AttachmentId {
                v: 1,
                chat: CHAT.into(),
                local_id,
                create_time: TS,
                kind: AttachmentKind::Image,
                db: None,
            }
            .encode()
            .unwrap();
            let response = request(
                &db,
                &names,
                &service,
                Request::OcrRecognize {
                    chat: CHAT.into(),
                    id,
                },
            )
            .await;
            assert_eq!(response["ok"], false);
            assert_eq!(response["error"]["code"], "ocr_invalid_image");
            let sessions = request(
                &db,
                &names,
                &service,
                Request::Sessions {
                    include_folded: true,
                    limit: 1,
                    with_meta: false,
                    debug_source: false,
                },
            )
            .await;
            assert_eq!(sessions["ok"], true);
            assert_eq!(sessions["data"][0]["chat"]["username"], CHAT);
        }
    }
}
