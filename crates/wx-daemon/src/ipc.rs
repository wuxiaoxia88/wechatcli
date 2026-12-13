use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

pub const MAX_LINE: usize = 8 * 1024 * 1024;

pub fn line_error() -> wx_core::Error {
    wx_core::Error::new("invalid_argument", "输入行无效或超过 8 MiB")
}

// Keep the unread suffix in the buffered reader, even when discarding a frame.
#[derive(Default)]
pub struct Frame {
    bytes: Vec<u8>,
    invalid: bool,
    newline: bool,
}
impl Frame {
    pub fn consume(&mut self, buf: &[u8]) -> (usize, bool) {
        let n = buf.iter().position(|b| *b == b'\n').unwrap_or(buf.len());
        self.newline = n < buf.len();
        if self.bytes.len() + n > MAX_LINE + 1 {
            self.invalid = true;
        }
        if !self.invalid {
            self.bytes.extend_from_slice(&buf[..n]);
        }
        (
            n + usize::from(self.newline),
            self.newline || buf.is_empty(),
        )
    }
    pub fn finish(mut self) -> Option<Result<String, wx_core::Error>> {
        if !self.newline && self.bytes.is_empty() && !self.invalid {
            return None;
        }
        if self.newline && self.bytes.last() == Some(&b'\r') {
            self.bytes.pop();
        }
        Some(if self.invalid || self.bytes.len() > MAX_LINE {
            Err(line_error())
        } else {
            String::from_utf8(self.bytes).map_err(|_| line_error())
        })
    }
}
pub fn read_frame(
    reader: &mut impl std::io::BufRead,
) -> std::io::Result<Option<Result<String, wx_core::Error>>> {
    let mut frame = Frame::default();
    loop {
        let buf = reader.fill_buf()?;
        let (n, done) = frame.consume(buf);
        reader.consume(n);
        if done {
            return Ok(frame.finish());
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct McpPage {
    pub reduced: bool,
}

pub const MCP_BYTES: usize = 256 * 1024;

/// Size the public JSON envelope after enrichment, before sending it over IPC.
/// Each boundary resumes just after the corresponding row.
pub fn fit_mcp_page(value: &mut Value, reduced: bool, boundaries: &[String]) -> anyhow::Result<()> {
    use serde_json::json;
    use wx_core::Error;
    fn size(v: &Value) -> serde_json::Result<usize> {
        // Avoid allocating a second copy of the full enriched response.
        #[derive(Default)]
        struct Count(usize);
        impl std::io::Write for Count {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0 += b.len();
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut count = Count::default();
        serde_json::to_writer(&mut count, v)?;
        Ok(count.0)
    }
    if !reduced && size(value)? <= MCP_BYTES {
        return Ok(());
    }
    if value["meta"]["truncated"] != true {
        value["meta"]["truncated"] = json!(true);
        value["meta"]["warnings"]
            .as_array_mut()
            .ok_or_else(|| Error::new("internal", "meta 无效"))?
            .push(
                json!({"code":"truncated","message":"响应达到上限；如有 next_cursor，请继续分页"}),
            );
    }
    if reduced && size(value)? <= MCP_BYTES {
        return Ok(());
    }
    let too_large = || Error::new("response_too_large", "响应过大，请缩小查询范围");
    if boundaries.is_empty() {
        return Err(too_large().into());
    }
    let mut rows = std::mem::replace(&mut value["data"], json!([]));
    let data = rows.as_array_mut().ok_or_else(too_large)?;
    if data.len() != boundaries.len() {
        return Err(Error::new("internal", "分页边界无效").into());
    }
    value["next_cursor"] = Value::Null;
    let mut bytes = size(value)? - 4; // Replace null with the encoded cursor.
    let mut keep = 0;
    for (i, row) in data.iter().take(data.len().saturating_sub(1)).enumerate() {
        bytes += size(row)? + usize::from(i > 0);
        if bytes > MCP_BYTES {
            break;
        }
        if bytes + serde_json::to_vec(&boundaries[i])?.len() <= MCP_BYTES {
            keep = i + 1;
        }
    }
    if keep == 0 {
        return Err(too_large().into());
    }
    data.truncate(keep);
    value["data"] = rows;
    value["next_cursor"] = json!(boundaries[keep - 1]);
    Ok(())
}

/// CLI 向 daemon 发送的请求（换行符分隔 JSON，与 Python 版兼容）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    OcrStatus,
    TranscribeVoice {
        chat: String,
        id: String,
    },
    OcrRecognize {
        chat: String,
        id: String,
    },
    SyncPull {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mcp: Option<McpPage>,
        #[serde(default)]
        transcribe: bool,
        #[serde(default)]
        ocr: bool,
        consumer: Option<String>,
        after: Option<String>,
        #[serde(default = "default_limit_100")]
        limit: usize,
    },
    WatchPull {
        #[serde(default = "default_limit_100")]
        limit: usize,
    },
    SyncAck {
        consumer: String,
        cursor: String,
    },
    SyncStatus,
    McpStatus,
    ResolveChat {
        chat: String,
    },
    SyncReset {
        consumer: Option<String>,
        #[serde(default)]
        delete: bool,
        #[serde(default)]
        all: bool,
    },
    SyncBaseline {
        backfill_days: Option<u32>,
    },
    Sessions {
        #[serde(default)]
        include_folded: bool,
        #[serde(default = "default_limit_20")]
        limit: usize,
        #[serde(default, skip_serializing_if = "is_false")]
        with_meta: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        debug_source: bool,
    },
    History {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mcp: Option<McpPage>,
        #[serde(default)]
        transcribe: bool,
        #[serde(default)]
        ocr: bool,
        chat: String,
        #[serde(default = "default_limit_50")]
        limit: usize,
        #[serde(default)]
        offset: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        /// 游标：create_time < after_ts（向更旧翻页，传上一页最旧一条的 timestamp）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_ts: Option<i64>,
        /// 游标：create_time > before_ts（向更新翻页）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_ts: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        msg_type: Option<i64>,
        #[serde(default, skip_serializing_if = "is_false")]
        with_meta: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        debug_source: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    Search {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mcp: Option<McpPage>,
        keyword: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        chats: Option<Vec<String>>,
        #[serde(default = "default_limit_20")]
        limit: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        msg_type: Option<i64>,
        #[serde(default, skip_serializing_if = "is_false")]
        with_meta: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        debug_source: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    Contacts {
        #[serde(skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default = "default_limit_50")]
        limit: usize,
    },
    Unread {
        #[serde(default = "default_limit_20")]
        limit: usize,
        /// 按会话类型过滤：private / group / official / folded / all，支持多选
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "is_false")]
        with_meta: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        debug_source: bool,
    },
    Members {
        chat: String,
    },
    NewMessagesPull {
        limit: usize,
        mcp: Option<McpPage>,
        cursor: Option<String>,
    },
    NewMessages {
        /// Deprecated wire field; ignored. Incremental state lives in state.db.
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<HashMap<String, i64>>,
        #[serde(default = "default_limit_200")]
        limit: usize,
        #[serde(default, skip_serializing_if = "is_false")]
        with_meta: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        debug_source: bool,
    },
    Stats {
        chat: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        #[serde(default, skip_serializing_if = "is_false")]
        with_meta: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        debug_source: bool,
    },
    Favorites {
        #[serde(default = "default_limit_50")]
        limit: usize,
        /// 类型过滤：1=文本,2=图片,5=文章,19=名片,20=视频
        #[serde(skip_serializing_if = "Option::is_none")]
        fav_type: Option<i64>,
        /// 内容关键词搜索
        #[serde(skip_serializing_if = "Option::is_none")]
        query: Option<String>,
    },
    /// 朋友圈互动通知（点赞 + 评论）
    SnsNotifications {
        #[serde(default = "default_limit_50")]
        limit: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        /// 包含已读通知（默认仅未读）
        #[serde(default)]
        include_read: bool,
    },
    /// 朋友圈时间线（按时间 / 作者筛选帖子）
    SnsFeed {
        #[serde(default = "default_limit_20")]
        limit: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        /// 作者昵称 / 备注名 / 微信 username，模糊匹配
        #[serde(skip_serializing_if = "Option::is_none")]
        user: Option<String>,
    },
    /// 查询公众号文章推送（biz_message_*.db 分片）
    BizArticles {
        #[serde(default = "default_limit_50")]
        limit: usize,
        /// 公众号名称过滤（模糊匹配 display name，None = 全部）
        #[serde(skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        /// 只看有未读消息的公众号，每个公众号取最新 1 篇
        #[serde(default)]
        unread: bool,
    },
    /// 朋友圈全文搜索（匹配 contentDesc）
    SnsSearch {
        keyword: String,
        #[serde(default = "default_limit_20")]
        limit: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        user: Option<String>,
    },
    /// 重新加载配置和密钥（key extract / key set 后 daemon 不会自动重读时用）
    ReloadConfig,
    /// 列出某个会话里的图片附件
    /// 输出每条带 `attachment_id`（不透明 base64url 句柄），传给 `Extract` 时取回本体
    Attachments {
        chat: String,
        /// 类型过滤：当前仅支持 image
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kinds: Option<Vec<String>>,
        #[serde(default = "default_limit_50")]
        limit: usize,
        #[serde(default)]
        offset: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        #[serde(default, skip_serializing_if = "is_false")]
        with_meta: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        debug_source: bool,
    },
    /// 提取（解密）单个附件的本体到指定路径
    Extract {
        /// `Attachments` 返回的不透明 ID
        attachment_id: String,
        /// 写入的绝对路径（daemon 直接写盘，不经 socket 传 binary）
        output: String,
        /// 已存在时是否覆盖
        #[serde(default)]
        overwrite: bool,
    },
    /// 跨会话时间线（按时间合并多 chat 消息）
    Timeline {
        #[serde(default = "default_limit_50")]
        limit: usize,
        #[serde(default)]
        offset: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_ts: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        msg_type: Option<i64>,
        #[serde(default, skip_serializing_if = "is_false")]
        with_meta: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        debug_source: bool,
    },
}

/// daemon 的响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<wx_core::Error>,
    #[serde(flatten)]
    pub data: Value,
}

impl Response {
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            error: None,
            data,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(wx_core::Error::new("internal", &msg.into())),
            data: Value::Null,
        }
    }

    pub fn from_error(e: &anyhow::Error) -> Self {
        // 仅本机排障：前台运行 daemon 且显式设置 WX_DEBUG_ERRORS 时，把完整错误链写到 stderr。
        // 后台 daemon 的 stderr 不落盘；绝不写日志或 stdout。
        if std::env::var_os("WX_DEBUG_ERRORS").is_some() {
            eprintln!("[debug-error] {e:#}");
        }
        Self {
            ok: false,
            error: Some(wx_core::Error::from_anyhow(e)),
            data: Value::Null,
        }
    }

    pub fn to_json_line(&self) -> anyhow::Result<String> {
        if let Some(error) = &self.error {
            if error.code == "internal" {
                let category = error
                    .details
                    .get("cause_kind")
                    .and_then(Value::as_str)
                    .unwrap_or("unclassified");
                // cause_kind is generated from typed error metadata, never Display/Debug.
                wx_core::disk::event(
                    "daemon",
                    format_args!("[daemon] internal cause_kind={category}"),
                );
            }
        }
        let s = serde_json::to_string(self)?;
        Ok(s + "\n")
    }
}

fn default_limit_20() -> usize {
    20
}
fn default_limit_50() -> usize {
    50
}
fn default_limit_200() -> usize {
    200
}
fn is_false(v: &bool) -> bool {
    !*v
}

fn default_limit_100() -> usize {
    100
}

#[cfg(test)]
mod contract_tests {
    #[test]
    fn frame_limit_excludes_line_ending_and_preserves_suffix() {
        let mut input = vec![b'a'; super::MAX_LINE];
        input.extend_from_slice(b"\r\n");
        input.extend(std::iter::repeat_n(b'b', super::MAX_LINE + 1));
        input.extend_from_slice(b"\n{}");
        let mut reader = std::io::BufReader::with_capacity(4097, input.as_slice());
        let mut next = || super::read_frame(&mut reader).unwrap();
        assert_eq!(next().unwrap().unwrap().len(), super::MAX_LINE);
        assert_eq!(next().unwrap().unwrap_err().code, "invalid_argument");
        assert_eq!(next().unwrap().unwrap(), "{}");
        assert!(next().is_none());
    }
    use super::*;
    #[test]
    fn structured_error_survives_ipc_roundtrip() {
        let mut e = wx_core::Error::new("ambiguous_chat", "多个会话匹配");
        e.details = serde_json::json!({"candidates":[{"username":"synthetic"}]});
        let r = Response::from_error(&anyhow::Error::new(e));
        let line = r.to_json_line().unwrap();
        let out: Response = serde_json::from_str(&line).unwrap();
        assert!(!out.ok);
        let e = out.error.unwrap();
        assert_eq!(e.code, "ambiguous_chat");
        assert_eq!(e.details["candidates"][0]["username"], "synthetic");
    }
}

#[cfg(test)]
mod timeline_compat_tests {
    use super::*;
    #[test]
    fn old_timeline_request_defaults_cursor() {
        let request: Request =
            serde_json::from_value(serde_json::json!({"cmd":"timeline"})).unwrap();
        assert!(matches!(request, Request::Timeline { cursor: None, .. }));
    }
}
