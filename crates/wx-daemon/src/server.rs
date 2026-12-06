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
        wx_core::ocr::engine::Queue::new(crate::config::cli_dir().join("models"), cfg.ocr)?,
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
            if let Err(e) = handle_connection_unix(stream, db2, names2).await {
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
            response = dispatch(req, &db, &names) => response,
            _ = lines.next_line() => return Ok(()),
        }
    } else {
        dispatch(req, &db, &names).await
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
            response = dispatch(req, &db, &names) => response,
            _ = lines.next_line() => return Ok(()),
        }
    } else {
        dispatch(req, &db, &names).await
    };
    writer.write_all(resp.to_json_line()?.as_bytes()).await?;
    Ok(())
}

async fn dispatch(req: Request, db: &DbCache, names: &tokio::sync::RwLock<Arc<Names>>) -> Response {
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
            let service = OCR
                .get()
                .ok_or_else(|| anyhow::anyhow!("ocr unavailable"))?;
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
        let result = match OCR.get() {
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
            sync.poll(db).await?;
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
