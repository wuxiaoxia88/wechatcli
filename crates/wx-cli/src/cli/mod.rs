pub mod daemon_cmd;
pub mod doctor;
pub mod export;
pub mod history;
pub(crate) mod init;
pub mod key_cmd;
pub mod media;
pub mod ocr;
pub mod output;
pub mod sync;
pub mod timeline;
pub mod transport;
pub mod voice;

use self::output::OutputOpts;
use anyhow::Result;
use clap::{Parser, Subcommand};

/// Clap `value_parser` for `--type`: must accept every slug/`type_id` and numeric codes
/// that `history::parse_msg_type` knows — closed string lists reject agent round-trips.
fn clap_parse_msg_type(s: &str) -> std::result::Result<String, String> {
    history::parse_msg_type_required(s)
        .map(|_| s.to_string())
        .map_err(|e| e.to_string())
}

const MSG_TYPE_HELP: &str = "消息类型过滤 [text|image|voice|video|card|sticker|location|link|file|appmsg|call|system|revoke|数字code]";

/// wx — 微信本地数据 CLI
#[derive(Parser)]
#[command(name = "wx", version = env!("CARGO_PKG_VERSION"), about = "wx — 微信本地数据 CLI")]
pub struct Cli {
    /// 返回更重的 freshness/source 元数据（如 per-shard latest、cache modes）
    #[arg(long, global = true)]
    with_meta: bool,
    /// 在 meta 里暴露真实 shard 路径（调试用）
    #[arg(long, global = true, hide = true)]
    debug_source: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// MCP stdio 服务
    Mcp,
    Asr {
        #[command(subcommand)]
        command: voice::AsrCommand,
    },
    Voice {
        #[command(subcommand)]
        command: voice::VoiceCommand,
    },
    /// 离线图片文字识别（系统内置 OCR）
    Ocr {
        #[command(subcommand)]
        command: ocr::OcrCommand,
    },
    /// 增量同步：pull → 处理 → ack
    Sync {
        #[command(subcommand)]
        command: sync::SyncCommand,
    },
    /// 初始化：检测数据目录并扫描加密密钥
    Init {
        /// 强制重新扫描（与已有有效密钥合并，不会因部分失败而清空）
        #[arg(long)]
        force: bool,
        /// macOS: LLDB hook 等待秒数（0=禁用）。内存扫描配不齐冷分片时，
        /// 在等待期间打开微信会话可捕获 per-DB AES key。
        #[arg(long)]
        hook_seconds: Option<u64>,
    },
    /// 列出最近会话
    Sessions {
        /// 展开联系人中未出现在最近会话列表中的公众号和群
        #[arg(long)]
        include_folded: bool,
        /// 会话数量
        #[arg(short = 'n', long, default_value = "20")]
        limit: usize,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 查看聊天记录
    History {
        /// 聊天对象名称（支持模糊匹配）
        chat: String,
        #[arg(long)]
        transcribe: bool,
        /// 对图片消息执行系统内置 OCR 文字识别
        #[arg(long)]
        ocr: bool,
        /// 消息数量
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        /// 分页偏移（deprecated；优先用 --cursor）
        #[arg(long, default_value = "0")]
        offset: usize,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// 游标：只返回比该时间更旧的消息（Unix 秒或日期；通常传上一页最旧 timestamp）
        #[arg(long)]
        after: Option<String>,
        /// 游标：只返回比该时间更新的消息
        #[arg(long)]
        before: Option<String>,
        #[arg(long = "type", value_name = "TYPE", help = MSG_TYPE_HELP, value_parser = clap_parse_msg_type)]
        msg_type: Option<String>,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
        /// 不透明分页游标（上一页 next_cursor）
        #[arg(long)]
        cursor: Option<String>,
    },
    /// 搜索消息
    Search {
        /// 搜索关键词
        keyword: String,
        /// 限定聊天（可多次指定）
        #[arg(long = "in", value_name = "CHAT")]
        chats: Vec<String>,
        /// 结果数量
        #[arg(short = 'n', long, default_value = "20")]
        limit: usize,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        #[arg(long = "type", value_name = "TYPE", help = MSG_TYPE_HELP, value_parser = clap_parse_msg_type)]
        msg_type: Option<String>,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
        /// 不透明分页游标（上一页 next_cursor）
        #[arg(long)]
        cursor: Option<String>,
    },
    /// 查看联系人
    Contacts {
        /// 按名字过滤
        #[arg(short = 'q', long)]
        query: Option<String>,
        /// 显示数量
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 导出聊天记录到文件
    Export {
        /// 聊天对象名称
        chat: String,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// 最多导出条数
        #[arg(short = 'n', long, default_value = "500")]
        limit: usize,
        /// 输出格式 [markdown|txt|json|yaml]
        #[arg(short = 'f', long, value_parser = ["markdown", "txt", "json", "yaml"])]
        format: Option<String>,
        /// 输出标准 JSON 信封
        #[arg(long)]
        json: bool,
        /// 输出文件（默认 stdout）
        #[arg(short = 'o', long)]
        output: Option<String>,
    },
    /// 显示有未读消息的会话
    Unread {
        /// 显示数量
        #[arg(short = 'n', long, default_value = "20")]
        limit: usize,
        /// 按会话类型过滤，逗号分隔。示例：--filter private,group 只看真人的未读
        #[arg(long, value_name = "TYPES", value_delimiter = ',',
              value_parser = ["all", "private", "group", "official", "folded"])]
        filter: Vec<String>,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 查看群成员
    Members {
        /// 群聊名称（支持模糊匹配）
        chat: String,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 获取自上次检查以来的新消息
    NewMessages {
        /// 显示数量上限
        #[arg(short = 'n', long, default_value = "200")]
        limit: usize,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 聊天统计分析
    Stats {
        /// 聊天对象名称（支持模糊匹配）
        chat: String,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 查看微信收藏内容
    Favorites {
        /// 显示数量
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        /// 类型过滤 [text|image|article|card|video]
        #[arg(long = "type", value_name = "TYPE",
              value_parser = ["text","image","article","card","video"])]
        fav_type: Option<String>,
        /// 内容关键词搜索
        #[arg(short = 'q', long)]
        query: Option<String>,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 朋友圈互动通知：别人对我的朋友圈点赞/评论 + 我评过的帖子下的跟帖
    SnsNotifications {
        /// 显示数量
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// 包含已读通知（默认仅未读）
        #[arg(long)]
        include_read: bool,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 朋友圈时间线：按时间/作者筛选本地缓存的朋友圈
    SnsFeed {
        /// 显示数量
        #[arg(short = 'n', long, default_value = "20")]
        limit: usize,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// 只看指定作者（昵称 / 备注名 / 微信 ID，模糊匹配）
        #[arg(long)]
        user: Option<String>,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 查询公众号文章推送（本地缓存）
    BizArticles {
        /// 显示数量
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        /// 限定公众号（名称模糊匹配）
        #[arg(long)]
        account: Option<String>,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// 只看有未读的公众号，每个公众号取最新 1 篇
        #[arg(long)]
        unread: bool,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 朋友圈全文搜索：匹配正文关键词
    SnsSearch {
        /// 关键词
        keyword: String,
        /// 结果数量
        #[arg(short = 'n', long, default_value = "20")]
        limit: usize,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// 限定作者（昵称 / 备注名 / 微信 ID）
        #[arg(long)]
        user: Option<String>,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 列出某会话的图片附件，返回不透明 attachment_id
    Attachments {
        /// 会话名称（联系人显示名 / wxid / @chatroom username 都可以）
        chat: String,
        /// 类型（当前仅支持 image）
        #[arg(long = "kind", value_name = "KIND",
              value_parser = ["image", "img"])]
        kinds: Vec<String>,
        /// 显示数量
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        /// 分页偏移
        #[arg(long, default_value = "0")]
        offset: usize,
        /// 翻页游标（原样传回上页 next_cursor）
        #[arg(long)]
        cursor: Option<String>,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 把单个 attachment_id 对应的资源解密写到指定文件路径
    Extract {
        /// 由 `wx attachments` 输出的不透明 ID（base64url 字符串）
        attachment_id: String,
        /// 输出文件路径（绝对或相对当前工作目录均可；扩展名建议保留为 .jpg 等）
        #[arg(short = 'o', long)]
        output: String,
        /// 目标已存在时覆盖
        #[arg(long)]
        overwrite: bool,
        /// 输出 JSON（默认列表文本）
        #[arg(long)]
        json: bool,
    },
    /// 管理 wx-daemon
    Daemon {
        #[command(subcommand)]
        cmd: DaemonCommands,
    },
    /// 环境 / 密钥 / 分片健康检查
    Doctor {
        #[arg(long)]
        disk: bool,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
        /// 打印修复建议命令
        #[arg(long)]
        fix: bool,
    },
    /// 密钥管理
    Keychain {
        #[command(subcommand)]
        action: KeychainAction,
    },
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },
    /// 跨会话时间线（按时间合并多 chat 消息）
    Timeline {
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        /// 兼容偏移分页，推荐改用 --cursor
        #[arg(long)]
        offset: Option<usize>,
        /// 不透明 next_cursor，继续读取下一页
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
        /// 兼容时间边界，推荐改用 --cursor（同秒消息不会遗漏）
        #[arg(long)]
        after: Option<String>,
        #[arg(long = "type", value_name = "TYPE", help = MSG_TYPE_HELP, value_parser = clap_parse_msg_type)]
        msg_type: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 持续从同步日志拉取新消息，输出后自动确认
    Watch {
        /// 轮询间隔毫秒
        #[arg(long, default_value = "1500")]
        interval: u64,
        /// 每轮最多拉取条数
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// 媒体工具（语音等）
    Media {
        #[command(subcommand)]
        action: MediaAction,
    },
}

#[derive(Subcommand)]
enum KeychainAction {
    Authorize,
}

#[derive(Subcommand)]
enum KeyAction {
    /// 扫描进程内存 / LLDB hook 提取密钥（建议 sudo）
    Extract {
        #[arg(long)]
        hook_seconds: Option<u64>,
        /// 仅 root，通过管道交给普通用户导入
        #[arg(long)]
        emit_keys_stdout: bool,
    },
    Import {
        #[arg(long, required = true)]
        stdin: bool,
    },
    /// 列出 Keychain 中的密钥
    List {
        #[arg(long)]
        json: bool,
        /// 输出完整 enc_key（默认仅 preview，防误粘贴泄露）
        #[arg(long)]
        show_secrets: bool,
    },
    /// 手动写入某个 DB 的密钥
    Set {
        /// 相对路径，如 message/message_1.db
        db: String,
        /// 64 位 hex
        enc_key: String,
    },
}

#[derive(Subcommand)]
enum MediaAction {
    /// 按 svr_id 从 message/media_0.db 导出语音 silk 原始数据
    Voice {
        /// 消息 server id / svr_id
        svr_id: i64,
        /// 可选 chat username（加速定位）
        #[arg(long)]
        chat: Option<String>,
        /// 输出路径（.silk）
        #[arg(short = 'o', long)]
        output: String,
    },
}

#[derive(Subcommand)]
pub enum DaemonCommands {
    /// 查看 daemon 运行状态
    Status {
        #[arg(long)]
        json: bool,
    },
    /// 停止 daemon
    Stop,
    /// 查看 daemon 日志
    Logs {
        /// 持续输出（tail -f）
        #[arg(short = 'f', long)]
        follow: bool,
        /// 显示最近 N 行
        #[arg(short = 'n', long, default_value = "50")]
        lines: usize,
    },
}

pub fn run() {
    let json = std::env::args().any(|a| a == "--json");
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            if json && e.use_stderr() {
                println!(
                    "{}",
                    serde_json::json!({"error":wx_core::Error::new("invalid_argument","命令参数无效")})
                );
                std::process::exit(2);
            }
            e.exit()
        }
    };
    if let Err(e) = dispatch(cli) {
        let error = wx_core::Error::from_anyhow(&e);
        if json {
            println!("{}", serde_json::json!({"error":error}));
        } else {
            eprintln!("错误: {}", error);
        }
        std::process::exit(1);
    }
}

fn send_and_print(req: crate::ipc::Request, opts: OutputOpts) -> Result<()> {
    let resp = transport::send(req)?;
    output::emit_warnings(&resp.data);
    output::print_response(&resp.data, &opts)
}

fn plain_opts(json: bool) -> OutputOpts {
    OutputOpts {
        json,
        with_meta: false,
        debug_source: false,
    }
}

fn parse_time_range(
    since: Option<String>,
    until: Option<String>,
) -> Result<(Option<i64>, Option<i64>)> {
    Ok((
        since.as_deref().map(history::parse_time).transpose()?,
        until.as_deref().map(history::parse_time_end).transpose()?,
    ))
}

fn dispatch(cli: Cli) -> Result<()> {
    use crate::ipc::Request;
    let base_with_meta = cli.with_meta;
    let base_debug_source = cli.debug_source;
    let opts_for = |json: bool| OutputOpts {
        json,
        with_meta: base_with_meta,
        debug_source: base_debug_source,
    };
    match cli.command {
        Commands::Mcp => crate::mcp::run(),
        Commands::Init {
            force,
            hook_seconds,
        } => init::cmd_init(force, hook_seconds),
        Commands::Sessions {
            limit,
            json,
            include_folded,
        } => {
            let opts = opts_for(json);
            let (with_meta, debug_source) = opts.request_flags();
            send_and_print(
                Request::Sessions {
                    include_folded,
                    limit,
                    with_meta,
                    debug_source,
                },
                opts,
            )
        }
        Commands::History {
            chat,
            transcribe,
            ocr,
            cursor,
            limit,
            offset,
            since,
            until,
            after,
            before,
            msg_type,
            json,
        } => history::cmd_history(
            chat,
            transcribe,
            ocr,
            cursor,
            limit,
            offset,
            since,
            until,
            after,
            before,
            msg_type,
            opts_for(json),
        ),
        Commands::Search {
            keyword,
            cursor,
            chats,
            limit,
            since,
            until,
            msg_type,
            json,
        } => {
            let (since, until) = parse_time_range(since, until)?;
            let msg_type = msg_type
                .as_deref()
                .map(history::parse_msg_type_required)
                .transpose()?;
            let opts = opts_for(json);
            let (with_meta, debug_source) = opts.request_flags();
            send_and_print(
                Request::Search {
                    mcp: None,
                    keyword,
                    cursor,
                    chats: (!chats.is_empty()).then_some(chats),
                    limit,
                    since,
                    until,
                    msg_type,
                    with_meta,
                    debug_source,
                },
                opts,
            )
        }
        Commands::Contacts { query, limit, json } => {
            send_and_print(Request::Contacts { query, limit }, plain_opts(json))
        }
        Commands::Export {
            chat,
            since,
            until,
            limit,
            format,
            json,
            output,
        } => {
            if json && format.as_deref().is_some_and(|f| f != "json") {
                let mut error = wx_core::Error::new("invalid_argument", "--json 与导出格式冲突");
                error.hint =
                    Some("使用 --json 或 -f json；不要同时指定 -f markdown|txt|yaml".into());
                return Err(error.into());
            }
            let format = format.unwrap_or_else(|| if json { "json" } else { "markdown" }.into());
            let export_json = format == "json";
            export::cmd_export(
                chat,
                since,
                until,
                limit,
                format,
                output,
                opts_for(export_json),
            )
        }
        Commands::Unread {
            limit,
            filter,
            json,
        } => {
            let opts = opts_for(json);
            let (with_meta, debug_source) = opts.request_flags();
            let filter = if filter.is_empty() || filter.iter().any(|s| s == "all") {
                None
            } else {
                Some(filter)
            };
            send_and_print(
                Request::Unread {
                    limit,
                    filter,
                    with_meta,
                    debug_source,
                },
                opts,
            )
        }
        Commands::Members { chat, json } => {
            send_and_print(Request::Members { chat }, plain_opts(json))
        }
        Commands::Sync { command } => sync::run(command),
        Commands::Asr { command } => voice::asr(command),
        Commands::Voice { command } => voice::voice(command),
        Commands::Ocr { command } => ocr::run(command),
        Commands::NewMessages { limit, json } => {
            let response = transport::send(Request::NewMessagesPull {
                limit,
                mcp: None,
                cursor: None,
            })?;
            output::emit_warnings(&response.data);
            output::deliver_new(&response.data, json, std::io::stdout().lock(), |cursor| {
                transport::send(Request::SyncAck {
                    consumer: wx_core::sync::CLI_NEW.into(),
                    cursor: cursor.into(),
                })?;
                Ok(())
            })
        }
        Commands::Stats {
            chat,
            since,
            until,
            json,
        } => {
            let (since, until) = parse_time_range(since, until)?;
            let opts = opts_for(json);
            let (with_meta, debug_source) = opts.request_flags();
            send_and_print(
                Request::Stats {
                    chat,
                    since,
                    until,
                    with_meta,
                    debug_source,
                },
                opts,
            )
        }
        Commands::Favorites {
            limit,
            fav_type,
            query,
            json,
        } => {
            let fav_type = fav_type.as_deref().and_then(|s| match s {
                "text" => Some(1),
                "image" => Some(2),
                "article" => Some(5),
                "card" => Some(19),
                "video" => Some(20),
                _ => None,
            });
            send_and_print(
                Request::Favorites {
                    limit,
                    fav_type,
                    query,
                },
                plain_opts(json),
            )
        }
        Commands::SnsNotifications {
            limit,
            since,
            until,
            include_read,
            json,
        } => {
            let (since, until) = parse_time_range(since, until)?;
            send_and_print(
                Request::SnsNotifications {
                    limit,
                    since,
                    until,
                    include_read,
                },
                plain_opts(json),
            )
        }
        Commands::SnsFeed {
            limit,
            since,
            until,
            user,
            json,
        } => {
            let (since, until) = parse_time_range(since, until)?;
            send_and_print(
                Request::SnsFeed {
                    limit,
                    since,
                    until,
                    user,
                },
                plain_opts(json),
            )
        }
        Commands::SnsSearch {
            keyword,
            limit,
            since,
            until,
            user,
            json,
        } => {
            let (since, until) = parse_time_range(since, until)?;
            send_and_print(
                Request::SnsSearch {
                    keyword,
                    limit,
                    since,
                    until,
                    user,
                },
                plain_opts(json),
            )
        }
        Commands::BizArticles {
            limit,
            account,
            since,
            until,
            unread,
            json,
        } => {
            let (since, until) = parse_time_range(since, until)?;
            send_and_print(
                Request::BizArticles {
                    limit,
                    account,
                    since,
                    until,
                    unread,
                },
                plain_opts(json),
            )
        }
        Commands::Attachments {
            chat,
            kinds,
            limit,
            offset,
            cursor,
            since,
            until,
            json,
        } => {
            let (since, until) = parse_time_range(since, until)?;
            let opts = opts_for(json);
            let (with_meta, debug_source) = opts.request_flags();
            send_and_print(
                Request::Attachments {
                    chat,
                    kinds: (!kinds.is_empty()).then_some(kinds),
                    limit,
                    offset,
                    cursor,
                    since,
                    until,
                    with_meta,
                    debug_source,
                },
                opts,
            )
        }
        Commands::Extract {
            attachment_id,
            output,
            overwrite,
            json,
        } => send_and_print(
            Request::Extract {
                attachment_id,
                output,
                overwrite,
            },
            plain_opts(json),
        ),
        Commands::Daemon { cmd } => daemon_cmd::cmd_daemon(cmd),
        Commands::Doctor { json, fix, disk } => doctor::cmd_doctor(json, fix, disk),
        Commands::Keychain {
            action: KeychainAction::Authorize,
        } => wx_core::keystore::authorize(),
        Commands::Key { action } => match action {
            KeyAction::Extract {
                hook_seconds,
                emit_keys_stdout: true,
            } => init::extract(true, hook_seconds, true),
            KeyAction::Extract { hook_seconds, .. } => key_cmd::cmd_key_extract(hook_seconds),
            KeyAction::Import { .. } => init::import_stdin(),
            KeyAction::List { json, show_secrets } => key_cmd::cmd_key_list(json, show_secrets),
            KeyAction::Set { db, enc_key } => key_cmd::cmd_key_set(&db, &enc_key),
        },
        Commands::Timeline {
            limit,
            offset,
            cursor,
            since,
            until,
            after,
            msg_type,
            json,
        } => timeline::cmd_timeline(
            limit,
            offset,
            cursor,
            since,
            until,
            after,
            msg_type,
            OutputOpts {
                json,
                with_meta: base_with_meta,
                debug_source: base_debug_source,
            },
        ),
        Commands::Watch {
            interval,
            limit,
            json,
        } => {
            let opts = OutputOpts {
                json,
                with_meta: false,
                debug_source: false,
            };
            loop {
                let response = transport::send(crate::ipc::Request::WatchPull { limit })?;
                output::emit_warnings(&response.data);
                if !output::response_rows(&response.data)?.is_empty() {
                    output::print_response(&response.data, &opts)?;
                }
                let cursor = response.data["next_cursor"]
                    .as_str()
                    .ok_or_else(|| wx_core::Error::new("internal", "后台响应缺少游标"))?;
                transport::send(crate::ipc::Request::SyncAck {
                    consumer: "__watch__".into(),
                    cursor: cursor.into(),
                })?;
                std::thread::sleep(std::time::Duration::from_millis(interval.max(200)));
            }
        }
        Commands::Media { action } => match action {
            MediaAction::Voice {
                svr_id,
                chat,
                output,
            } => media::cmd_voice_export(svr_id, chat, output),
        },
    }
}

#[cfg(test)]
mod clap_msg_type_wiring_tests {
    use super::Cli;
    use clap::Parser;

    /// Real CLI parse path (not just parse_msg_type helper): clap value_parser must accept
    /// agent type_id round-trips and numeric codes.
    #[test]
    fn history_accepts_appmsg_card_revoke_and_digit_type() {
        for ty in ["appmsg", "card", "revoke", "49", "link", "text"] {
            let cli = Cli::try_parse_from(["wx", "history", "someone", "--type", ty])
                .unwrap_or_else(|e| panic!("--type {ty} must parse: {e}"));
            match cli.command {
                super::Commands::History { msg_type, .. } => {
                    assert_eq!(msg_type.as_deref(), Some(ty));
                }
                _ => panic!("expected History for --type {ty}"),
            }
        }
    }

    #[test]
    fn search_and_timeline_accept_appmsg() {
        let s = Cli::try_parse_from(["wx", "search", "kw", "--type", "appmsg"])
            .expect("search --type appmsg");
        match s.command {
            super::Commands::Search { msg_type, .. } => {
                assert_eq!(msg_type.as_deref(), Some("appmsg"));
            }
            _ => panic!("expected Search"),
        }
        let t =
            Cli::try_parse_from(["wx", "timeline", "--type", "57"]).expect("timeline --type 57");
        match t.command {
            super::Commands::Timeline { msg_type, .. } => {
                assert_eq!(msg_type.as_deref(), Some("57"));
            }
            _ => panic!("expected Timeline"),
        }
    }

    #[test]
    fn clap_rejects_unknown_type_before_dispatch() {
        let err = match Cli::try_parse_from(["wx", "history", "x", "--type", "nope"]) {
            Ok(_) => panic!("unknown --type must fail at clap parse"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(
            msg.contains("未知消息类型") || msg.contains("nope"),
            "unexpected error: {msg}"
        );
    }
}

#[cfg(test)]
mod contract_tests;

impl Cli {
    pub fn needs_no_keys(&self) -> bool {
        matches!(
            self.command,
            Commands::Asr { .. }
                | Commands::Ocr {
                    command: ocr::OcrCommand::Install { .. } | ocr::OcrCommand::Status { .. }
                }
                | Commands::Daemon {
                    cmd: DaemonCommands::Stop | DaemonCommands::Status { .. }
                }
                | Commands::Doctor { disk: true, .. }
                | Commands::Key {
                    action: KeyAction::Extract {
                        emit_keys_stdout: true,
                        ..
                    } | KeyAction::Import { .. }
                }
        ) || matches!(&self.command, Commands::Export { json: true, format: Some(f), .. } if f != "json")
    }

    pub fn is_daemon_query(&self) -> bool {
        matches!(
            self.command,
            Commands::Sessions { .. }
                | Commands::History { .. }
                | Commands::Search { .. }
                | Commands::Contacts { .. }
                | Commands::Unread { .. }
                | Commands::Members { .. }
                | Commands::Sync { .. }
                | Commands::Voice { .. }
                | Commands::Ocr {
                    command: ocr::OcrCommand::Recognize { .. }
                }
                | Commands::NewMessages { .. }
                | Commands::Stats { .. }
                | Commands::Watch { .. }
                | Commands::Export { .. }
                | Commands::Favorites { .. }
                | Commands::SnsNotifications { .. }
                | Commands::SnsFeed { .. }
                | Commands::SnsSearch { .. }
                | Commands::BizArticles { .. }
                | Commands::Attachments { .. }
                | Commands::Extract { .. }
                | Commands::Timeline { .. }
        )
    }
}
