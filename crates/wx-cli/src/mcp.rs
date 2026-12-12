//! MCP adapts typed parameters to the existing daemon transport only.
#[path = "mcp_stdio.rs"]
mod stdio;
use crate::{cli::transport, ipc::Request};
use rmcp::{model::*, service::RequestContext, ErrorData, RoleServer, ServerHandler, ServiceExt};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use wx_core::{config::McpConfig, Error};

const MAX_BYTES: usize = 256 * 1024;
type Sender = Arc<dyn Fn(Request) -> anyhow::Result<Value> + Send + Sync>;
#[derive(Clone)]
struct Server {
    send: Sender,
    policy: McpConfig,
}

macro_rules! params {
    ($name:ident { $($field:ident : $ty:ty),* $(,)? }) => {
        #[derive(Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        struct $name { $( $field: $ty, )* }
    };
}
params!(Empty {});
params!(Sessions { limit: Option<usize>, include_folded: Option<bool> });
params!(Contacts { query: Option<String>, limit: Option<usize> });
params!(Chat { chat: String });
params!(Limit { limit: Option<usize> });
params!(Messages { chat: String, since: Option<String>, until: Option<String>, cursor: Option<String>, limit: Option<usize>, types: Option<Vec<String>>, transcribe: Option<bool>, ocr: Option<bool> });
params!(Search { keyword: String, chat: Option<String>, since: Option<String>, until: Option<String>, cursor: Option<String>, limit: Option<usize> });
params!(Pull { consumer: String, limit: Option<usize>, transcribe: Option<bool>, ocr: Option<bool> });
params!(Ack {
    consumer: String,
    cursor: String
});
params!(Voice {
    chat: String,
    message: String
});
params!(ImageOcr {
    chat: String,
    message: String
});

fn tool<T: JsonSchema>(name: &'static str, description: &'static str) -> Tool {
    let schema = serde_json::to_value(schemars::schema_for!(T)).unwrap();
    Tool {
        name: name.into(),
        title: None,
        description: Some(description.into()),
        input_schema: Arc::new(schema.as_object().unwrap().clone()),
        output_schema: None,
        annotations: Some(ToolAnnotations {
            read_only_hint: Some(name != "sync_ack"),
            idempotent_hint: Some(true),
            destructive_hint: Some(false),
            open_world_hint: Some(false),
            ..Default::default()
        }),
        icons: None,
    }
}
fn tools() -> Vec<Tool> {
    vec![
    tool::<Empty>("wx_status", "检查账号、密钥完整性、同步新鲜度与磁盘占用；无分页，不返回密钥或账号路径。"),
    tool::<Sessions>("list_sessions", "列出最近会话；limit 默认20、最多200；无游标，可 include_folded 展开折叠会话。"),
    tool::<Contacts>("list_contacts", "按 query 查联系人；limit 默认50、最多200；无游标。"),
    tool::<Chat>("get_chat_members", "读取群成员；chat 接受 username 或名称，重名返回候选；无分页，超大小限制报错。"),
    tool::<Limit>("get_unread", "读取未读会话；limit 默认20、最多200；无游标。"),
    tool::<Messages>("get_messages", "读取会话消息；时间为本地日期/时间字符串；limit 默认50、最多200；原样传回 next_cursor 翻页；types 当前最多一种，可 transcribe 离线语音转写或 ocr 离线图片识别。"),
    tool::<Search>("search_messages", "搜索消息，可限定 chat 和时间；limit 默认20、最多200；原样传回 next_cursor 翻页。"),
    tool::<Pull>("sync_pull", "按独立 consumer 拉取增量；limit 默认100、最多200；处理成功后 sync_ack next_cursor，未确认可重拉；可 transcribe/ocr。"),
    tool::<Ack>("sync_ack", "确认 consumer 已处理的 next_cursor；仅改变本程序消费位置，幂等；无分页。"),
    tool::<Empty>("sync_status", "读取同步状态、消费者位置和完整性；无分页。"),
    tool::<Voice>("transcribe_voice", "离线转写单条语音，message 为完整 msg_key 或 server_id；chat 接受名称或 username；无分页，需安装模型。"),
    tool::<ImageOcr>("ocr_image", "离线识别单条图片文字（系统内置 OCR），message 为完整 msg_key 或 attachment_id；chat 接受名称或 username；无分页。"),
]
}
fn parse<T: serde::de::DeserializeOwned>(v: Value) -> anyhow::Result<T> {
    serde_json::from_value(v).map_err(|_| Error::new("invalid_argument", "工具参数无效").into())
}
fn result(value: Value, failed: bool) -> CallToolResult {
    CallToolResult {
        content: vec![Content::text(value.to_string())],
        structured_content: Some(value),
        is_error: Some(failed),
        meta: None,
    }
}
fn error(e: Error) -> CallToolResult {
    result(json!({"error":e}), true)
}
impl Server {
    fn limit(&self, value: Option<usize>, default: usize) -> anyhow::Result<usize> {
        let n = value.unwrap_or(default);
        if n == 0 {
            return Err(Error::new("invalid_argument", "limit 必须为正整数").into());
        }
        Ok(n.min(self.policy.max_limit.clamp(1, 200)))
    }
    fn request(&self, name: &str, args: Value) -> anyhow::Result<Request> {
        let flags = json!({"with_meta":false,"debug_source":false});
        let mut v = match name {
            "wx_status" | "sync_status" => {
                let _: Empty = parse(args)?;
                json!({"cmd":if name=="wx_status" {"mcp_status"} else {"sync_status"}})
            }
            "list_sessions" => {
                let p: Sessions = parse(args)?;
                json!({"cmd":"sessions","limit":self.limit(p.limit,20)?,"include_folded":p.include_folded.unwrap_or(false)})
            }
            "list_contacts" => {
                let p: Contacts = parse(args)?;
                json!({"cmd":"contacts","query":p.query,"limit":self.limit(p.limit,50)?})
            }
            "get_chat_members" => {
                let p: Chat = parse(args)?;
                json!({"cmd":"members","chat":p.chat})
            }
            "get_unread" => {
                let p: Limit = parse(args)?;
                json!({"cmd":"unread","limit":self.limit(p.limit,20)?})
            }
            "get_messages" => {
                let p: Messages = parse(args)?;
                let types = p.types.unwrap_or_default();
                if types.len() > 1 {
                    return Err(Error::new(
                        "invalid_argument",
                        "types 最多一种，与 CLI --type 一致",
                    )
                    .into());
                }
                let kind = types
                    .first()
                    .map(|s| crate::cli::history::parse_msg_type_required(s))
                    .transpose()
                    .map_err(|_| Error::new("invalid_argument", "未知消息类型"))?;
                json!({"cmd":"history","chat":p.chat,"since":time(p.since,false)?,"until":time(p.until,true)?,"cursor":p.cursor,"limit":self.limit(p.limit,50)?,"msg_type":kind,"transcribe":p.transcribe.unwrap_or(false),"ocr":p.ocr.unwrap_or(false)})
            }
            "search_messages" => {
                let p: Search = parse(args)?;
                json!({"cmd":"search","keyword":p.keyword,"chats":p.chat.map(|c|vec![c]),"since":time(p.since,false)?,"until":time(p.until,true)?,"cursor":p.cursor,"limit":self.limit(p.limit,20)?})
            }
            "sync_pull" => {
                let p: Pull = parse(args)?;
                json!({"cmd":"sync_pull","consumer":p.consumer,"limit":self.limit(p.limit,100)?,"transcribe":p.transcribe.unwrap_or(false),"ocr":p.ocr.unwrap_or(false)})
            }
            "sync_ack" => {
                let p: Ack = parse(args)?;
                json!({"cmd":"sync_ack","consumer":p.consumer,"cursor":p.cursor})
            }
            "transcribe_voice" => {
                let p: Voice = parse(args)?;
                json!({"cmd":"transcribe_voice","chat":p.chat,"id":p.message})
            }
            "ocr_image" => {
                let p: ImageOcr = parse(args)?;
                json!({"cmd":"ocr_recognize","chat":p.chat,"id":p.message})
            }
            _ => return Err(Error::new("invalid_argument", "未知工具").into()),
        };
        v.as_object_mut()
            .unwrap()
            .extend(flags.as_object().unwrap().clone());
        Ok(serde_json::from_value(v)?)
    }
    fn allowed(&self, chat: &str) -> bool {
        !self.policy.deny_chats.iter().any(|c| c == chat)
            && (self.policy.allow_chats.is_empty()
                || self.policy.allow_chats.iter().any(|c| c == chat))
    }
    fn restricted(&self) -> bool {
        !self.policy.allow_chats.is_empty() || !self.policy.deny_chats.is_empty()
    }
    fn check_rows(&self, value: &Value) -> anyhow::Result<()> {
        if !self.restricted() {
            return Ok(());
        }
        for row in value["data"].as_array().into_iter().flatten() {
            let chat = row
                .pointer("/chat/username")
                .or_else(|| row.pointer("/message/chat/username"))
                .or_else(|| row.get("username"))
                .and_then(Value::as_str);
            if chat.is_none_or(|c| !self.allowed(c)) {
                return Err(Error::new(
                    "chat_not_allowed",
                    "结果包含未获允许或无法识别的会话；请限定允许的 username",
                )
                .into());
            }
        }
        Ok(())
    }
    fn call(&self, name: &str, args: Value) -> anyhow::Result<Value> {
        let requested_limit = args.get("limit").and_then(Value::as_u64);
        let mut req = self.request(name, args)?;
        if self.restricted() {
            // Resolve via core, exactly as CLI does, before applying username policy.
            let chat = match &req {
                Request::History { chat, .. }
                | Request::Members { chat }
                | Request::TranscribeVoice { chat, .. }
                | Request::OcrRecognize { chat, .. } => Some(chat.clone()),
                Request::Search { chats: Some(c), .. } => c.first().cloned(),
                _ => None,
            };
            if let Some(chat) = chat {
                let resolved = (self.send)(Request::ResolveChat { chat }).map_err(|e| {
                    let mut error = Error::from_anyhow(&e);
                    if let Some(candidates) = error
                        .details
                        .get_mut("candidates")
                        .and_then(Value::as_array_mut)
                    {
                        candidates
                            .retain(|c| c["username"].as_str().is_some_and(|c| self.allowed(c)));
                    }
                    anyhow::Error::new(error)
                })?;
                let username = resolved
                    .pointer("/data/0/username")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::new("chat_not_allowed", "无法识别会话"))?;
                if !self.allowed(username) {
                    return Err(Error::new("chat_not_allowed", "该会话未获 MCP 允许").into());
                }
                match &mut req {
                    Request::History { chat, .. }
                    | Request::Members { chat }
                    | Request::TranscribeVoice { chat, .. }
                    | Request::OcrRecognize { chat, .. } => *chat = username.into(),
                    Request::Search { chats, .. } => *chats = Some(vec![username.into()]),
                    _ => {}
                }
            }
        }
        let mut reduced =
            requested_limit.is_some_and(|n| n > self.policy.max_limit.clamp(1, 200) as u64);
        loop {
            let mut value = (self.send)(req.clone())?;
            if !matches!(
                name,
                "wx_status"
                    | "sync_status"
                    | "sync_ack"
                    | "get_chat_members"
                    | "transcribe_voice"
                    | "ocr_image"
            ) {
                self.check_rows(&value)?;
            }
            if reduced {
                value["meta"]["warnings"].as_array_mut().ok_or_else(||Error::new("internal","meta 无效"))?.push(json!({"code":"truncated","message":"响应达到上限；如有 next_cursor，请继续分页"}));
            }
            if serde_json::to_vec(&value)?.len() <= MAX_BYTES {
                return Ok(value);
            }
            let limit = match &mut req {
                Request::History { limit, .. }
                | Request::Search { limit, .. }
                | Request::SyncPull { limit, .. } => limit,
                _ => {
                    return Err(Error::new("response_too_large", "响应过大，请缩小查询范围").into())
                }
            };
            if *limit <= 1 {
                return Err(Error::new("response_too_large", "单条消息超过响应限制").into());
            }
            *limit = (*limit / 2).max(1);
            reduced = true;
        }
    }
}
fn time(value: Option<String>, end: bool) -> anyhow::Result<Option<i64>> {
    value
        .map(|s| {
            if end {
                crate::cli::history::parse_time_end(&s)
            } else {
                crate::cli::history::parse_time(&s)
            }
        })
        .transpose()
}
impl ServerHandler for Server {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            ..Default::default()
        }
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParam>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult {
            tools: tools(),
            ..Default::default()
        })
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParam,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let server = self.clone();
        // Stdin uses a dedicated thread; this pool now runs only finite work
        // (including stdout writes), so idle input cannot strand tool calls.
        Ok(
            match tokio::task::spawn_blocking(move || {
                server.call(
                    &request.name,
                    Value::Object(request.arguments.unwrap_or_default()),
                )
            })
            .await
            {
                Ok(Ok(v)) => result(v, false),
                Ok(Err(e)) => error(Error::from_anyhow(&e)),
                Err(_) => error(Error::new("internal", "工具执行失败")),
            },
        )
    }
}
pub fn run() -> anyhow::Result<()> {
    // Initialization is lazy: even authorization failures are tool results, never stdout text.
    wx_core::keystore::configure_interaction(false)?;
    let (policy, config_error) = match crate::config::load_config() {
        Ok(c) => (c.mcp, None),
        Err(_) if crate::config::cli_dir().join("config.json").exists() => (
            McpConfig::default(),
            Some(Error::new(
                "invalid_argument",
                "配置无效，请检查 config.json；隐私规则未加载，已拒绝访问",
            )),
        ),
        Err(_) => (McpConfig::default(), None),
    };
    let server = Server {
        policy,
        send: Arc::new(move |req| {
            if let Some(e) = &config_error {
                return Err(e.clone().into());
            }
            wx_core::disk::startup()?;
            wx_core::keystore::startup()?;
            let response = transport::send(req)?;
            if !response.ok {
                return Err(response
                    .error
                    .unwrap_or_else(|| Error::new("internal", "后台服务失败"))
                    .into());
            }
            Ok(response.data)
        }),
    };
    tokio::runtime::Runtime::new()?.block_on(async {
        server.serve(stdio::Stdio::new()).await?.waiting().await?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::ServiceExt;
    fn mock() -> Server {
        Server {
            policy: McpConfig::default(),
            send: Arc::new(|req| {
                let wire = serde_json::to_vec(&req)?;
                let _: Request = serde_json::from_slice(&wire)?;
                let response = crate::ipc::Response::ok(
                    json!({"data":[],"meta":{"complete":true,"warnings":[]},"next_cursor":null}),
                );
                let response: crate::ipc::Response =
                    serde_json::from_str(&response.to_json_line()?)?;
                Ok(response.data)
            }),
        }
    }
    #[test]
    fn schema_snapshot() {
        let value = serde_json::to_string_pretty(&tools()).unwrap() + "\n";
        if std::env::var_os("WX_UPDATE_MCP_SCHEMA").is_some() {
            std::fs::write(
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../docs/schema/mcp-tools.json"
                ),
                &value,
            )
            .unwrap();
        }
        assert_eq!(value, include_str!("../../../docs/schema/mcp-tools.json"));
    }
    #[test]
    fn privacy_fails_closed_and_deny_wins() {
        let mut server = mock();
        server.policy.allow_chats = vec!["synthetic".into()];
        assert!(server
            .check_rows(&json!({"data":[{"chat":{"username":"synthetic"}}]}))
            .is_ok());
        for value in [
            json!({"data":[{"chat":{"username":"other"}}]}),
            json!({"data":[{"message":null}]}),
            json!({"data":[{"username":"other"}]}),
            json!({"data":[{"message":{"chat":{"username":"other"}}}]} ),
        ] {
            let e = server.check_rows(&value).unwrap_err();
            assert_eq!(Error::from_anyhow(&e).code, "chat_not_allowed");
        }
        server.policy.deny_chats = vec!["synthetic".into()];
        assert!(!server.allowed("synthetic"));
    }
    #[test]
    fn ocr_accepts_resolved_allowed_chat_and_denies_others_before_recognition() {
        let mut server = mock();
        server.policy.allow_chats = vec!["synthetic_allowed".into()];
        server.send = Arc::new(|req| match req {
            Request::ResolveChat { chat } => Ok(json!({
                "data": [{"username": if chat == "Alias" { "synthetic_allowed" } else { "synthetic_denied" }}]
            })),
            Request::OcrRecognize { chat, .. } => {
                assert_eq!(chat, "synthetic_allowed");
                Ok(json!({"data": [{"text": "synthetic"}], "meta": {"complete": true}}))
            }
            _ => panic!("unexpected request"),
        });
        let allowed = server
            .call(
                "ocr_image",
                json!({"chat":"Alias","message":"synthetic_att"}),
            )
            .unwrap();
        assert_eq!(allowed["data"][0]["text"], "synthetic");
        let denied = server
            .call(
                "ocr_image",
                json!({"chat":"Other","message":"synthetic_att"}),
            )
            .unwrap_err();
        assert_eq!(Error::from_anyhow(&denied).code, "chat_not_allowed");
    }

    #[test]
    fn truncation_requeries_cursor_without_dropping_rows() {
        let mut server = mock();
        server.send = Arc::new(|req| {
            let Request::History { limit, .. } = req else {
                panic!("unexpected request")
            };
            Ok(
                json!({"data":(0..limit).map(|_|json!({"text":"x".repeat(100000)})).collect::<Vec<_>>(),"meta":{"complete":true,"warnings":[]},"next_cursor":format!("cursor-{limit}")}),
            )
        });
        let v = server
            .call("get_messages", json!({"chat":"synthetic","limit":8}))
            .unwrap();
        assert_eq!(v["data"].as_array().unwrap().len(), 2);
        assert_eq!(v["next_cursor"], "cursor-2");
        assert_eq!(v["meta"]["warnings"][0]["code"], "truncated");
        assert!(serde_json::to_vec(&v).unwrap().len() <= MAX_BYTES);
    }
    #[tokio::test]
    async fn protocol_all_tools_and_errors() {
        let (a, b) = tokio::io::duplex(1024 * 1024);
        let task = tokio::spawn(async { mock().serve(a).await.unwrap().waiting().await.unwrap() });
        let client = ().serve(b).await.unwrap();
        let listed = client.list_all_tools().await.unwrap();
        assert_eq!(listed.len(), 12);
        let cases = [
            ("wx_status", json!({})),
            ("sync_status", json!({})),
            ("list_sessions", json!({})),
            ("list_contacts", json!({})),
            ("get_chat_members", json!({"chat":"synthetic"})),
            ("get_unread", json!({})),
            ("get_messages", json!({"chat":"synthetic"})),
            ("search_messages", json!({"keyword":"synthetic"})),
            ("sync_pull", json!({"consumer":"synthetic"})),
            (
                "sync_ack",
                json!({"consumer":"synthetic","cursor":"cursor"}),
            ),
            (
                "transcribe_voice",
                json!({"chat":"synthetic","message":"42"}),
            ),
            (
                "ocr_image",
                json!({"chat":"synthetic","message":"synthetic_att"}),
            ),
        ];
        for (name, args) in cases {
            let r = client
                .call_tool(CallToolRequestParam {
                    name: name.into(),
                    arguments: Some(args.as_object().unwrap().clone()),
                })
                .await
                .unwrap();
            assert_eq!(r.is_error, Some(false), "{name}");
            let text = r.content[0].as_text().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&text.text).unwrap(),
                r.structured_content.unwrap()
            );
        }
        for t in listed {
            let r = client
                .call_tool(CallToolRequestParam {
                    name: t.name,
                    arguments: Some(json!({"unexpected":true}).as_object().unwrap().clone()),
                })
                .await
                .unwrap();
            assert_eq!(r.is_error, Some(true));
            assert_eq!(
                r.structured_content.unwrap()["error"]["code"],
                "invalid_argument"
            );
        }
        client.cancel().await.unwrap();
        task.await.unwrap();
    }
    #[test]
    fn transport_errors_keep_cli_code() {
        let mut server = mock();
        server.send = Arc::new(|_| Err(wx_core::keystore::auth_required().into()));
        let e = server.call("sync_status", json!({})).unwrap_err();
        let r = error(Error::from_anyhow(&e));
        assert_eq!(r.is_error, Some(true));
        assert_eq!(
            r.structured_content.unwrap()["error"]["code"],
            "keychain_auth_required"
        );
    }
}

#[cfg(test)]
mod policy_integration_tests {
    use super::*;
    #[test]
    fn explicit_chat_uses_core_resolution_before_request() {
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let server = Server {
            policy: McpConfig {
                allow_chats: vec!["synthetic".into()],
                ..Default::default()
            },
            send: Arc::new(move |req| {
                recorded.lock().unwrap().push(req.clone());
                match req {
                    Request::ResolveChat { .. } => Ok(json!({"data":[{"username":"synthetic"}]})),
                    Request::History { chat, .. } => {
                        assert_eq!(chat, "synthetic");
                        Ok(
                            json!({"data":[{"chat":{"username":"synthetic"}}],"meta":{"complete":true,"warnings":[]},"next_cursor":null}),
                        )
                    }
                    _ => panic!("unexpected IPC"),
                }
            }),
        };
        server
            .call("get_messages", json!({"chat":"alias"}))
            .unwrap();
        assert_eq!(calls.lock().unwrap().len(), 2);
        let mut denied = server.clone();
        denied.policy.deny_chats = vec!["synthetic".into()];
        let e = denied
            .call("get_messages", json!({"chat":"alias"}))
            .unwrap_err();
        assert_eq!(Error::from_anyhow(&e).code, "chat_not_allowed");
        assert_eq!(calls.lock().unwrap().len(), 3);
    }
    #[tokio::test]
    async fn protocol_truncation_and_continuation() {
        let server = Server {
            policy: McpConfig::default(),
            send: Arc::new(|req| {
                let Request::History { limit, cursor, .. } = req else {
                    panic!("unexpected IPC")
                };
                let start = if cursor.is_some() { 1 } else { 0 };
                let n = if cursor.is_some() { 1 } else { limit };
                Ok(
                    json!({"data":(start..start+n).map(|id|json!({"id":id,"text":"x".repeat(140000)})).collect::<Vec<_>>(),"meta":{"complete":true,"warnings":[]},"next_cursor":if cursor.is_some(){Value::Null}else{json!("continue")}}),
                )
            }),
        };
        let (a, b) = tokio::io::duplex(1024 * 1024);
        let task =
            tokio::spawn(async move { server.serve(a).await.unwrap().waiting().await.unwrap() });
        let client = ().serve(b).await.unwrap();
        for (cursor, expected) in [(None, 0), (Some("continue"), 1)] {
            let value = client
                .call_tool(CallToolRequestParam {
                    name: "get_messages".into(),
                    arguments: Some(
                        json!({"chat":"synthetic","limit":2,"cursor":cursor})
                            .as_object()
                            .unwrap()
                            .clone(),
                    ),
                })
                .await
                .unwrap()
                .structured_content
                .unwrap();
            assert_eq!(value["data"].as_array().unwrap().len(), 1);
            assert_eq!(value["data"][0]["id"], expected);
            if cursor.is_none() {
                assert_eq!(value["next_cursor"], "continue");
                assert_eq!(value["meta"]["warnings"][0]["code"], "truncated");
            } else {
                assert!(value["next_cursor"].is_null());
            }
        }
        client.cancel().await.unwrap();
        task.await.unwrap();
    }
}

#[cfg(test)]
mod time_argument_tests {
    #[test]
    fn mcp_keeps_shared_time_error_and_hint() {
        for end in [false, true] {
            let err = super::time(Some("2026-13-01".into()), end).unwrap_err();
            let e = wx_core::Error::from_anyhow(&err);
            assert_eq!(e.code, "invalid_argument");
            assert!(e.message.contains(if end { "until" } else { "since" }));
            assert!(e.hint.unwrap().contains("Unix"));
            assert_eq!(
                super::time(Some("1794000000".into()), end).unwrap(),
                Some(1794000000)
            );
        }
    }
}
