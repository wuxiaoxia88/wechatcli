# MCP 接入

`wx mcp` 提供 stdio MCP，和 CLI 使用同一 daemon、DTO、错误码与游标。仅协议写入 stdout。所有示例路径均为绝对路径；安装到其他位置时替换整个路径。请替换 <你的用户名>；路径含空格时必须保留引号。

先在本机终端完成初始化和模型安装。若工具返回 `keychain_auth_required`，在终端运行：

```sh
'/Users/<你的用户名>/.local/bin/wx' keychain authorize
```

MCP 永远不弹 Keychain 对话框；不会暴露取钥、重建基线或 reset 工具。`wx mcp` 首次调用时沿用 CLI 的单实例 daemon 启动握手，启动错误作为工具错误返回。修改后应先停止旧 daemon，再启动新版客户端。

## Claude Code

```sh
claude mcp add --transport stdio wechat -- '/Users/<你的用户名>/.local/bin/wx' mcp
```

运行 `/mcp` 确认连接后，先调用 `wx_status` 和 `list_sessions`。

## Codex

在 `~/.codex/config.toml` 添加：

```toml
[mcp_servers.wechat]
command = "/Users/<你的用户名>/.local/bin/wx"
args = ["mcp"]
```

## Cursor

在项目 `.cursor/mcp.json` 或全局 `~/.cursor/mcp.json` 添加以下配置，再在 MCP 设置中启用。

## Claude Desktop

退出应用，修改 `~/Library/Application Support/Claude/claude_desktop_config.json`，使用相同配置，然后重新打开：

```json
{
  "mcpServers": {
    "wechat": {
      "command": "/Users/<你的用户名>/.local/bin/wx",
      "args": ["mcp"]
    }
  }
}
```

以上客户端的实际连接由 Claude 在本机验收，沙箱内未验证。

## 工具与分页

完整参数 schema 和中文说明见 [mcp-tools.json](schema/mcp-tools.json)。成功结果的 structuredContent 与唯一 text content 为相同 JSON；必须检查 `meta.complete` 和 warnings。失败返回 `isError=true` 和 `{error:{code,message,hint,details}}`，不能把错误当作空列表。重名会话返回 `ambiguous_chat`，选择候选 username 后重试。

`get_messages` / `search_messages` 的 next_cursor 原样传给相同查询继续翻页；日期格式和 CLI 相同（支持的全部格式见下方“时间参数与取钥错误”）。`types` 当前最多一种，与 CLI `--type` 一致。默认最多 200 条，可用 `mcp.max_limit` 调低；消息信封最多约 256 KiB，超限会缩小页并返回 `truncated` 警告与对应游标。单条消息超限、或无游标工具响应超限时返回 `response_too_large`，不丢弃数据。sessions/contacts/unread 仅支持 limit，无游标；members/status/transcribe 无分页。

增量同步每个 Agent 使用独立固定的 consumer：

1. `sync_pull({"consumer":"my-agent","limit":100})` 注册消费者；首次从当前头部开始，历史用 get_messages。
2. 持久处理返回的事件，按 account_id + 稳定消息键去重；revoked 事件删除或标记原消息。
3. `sync_ack({"consumer":"my-agent","cursor":"返回的 next_cursor"})` 确认后再拉。未 ack 会重拉相同事件。部分失败应先检查 warnings 再决定是否 ack。

`cursor_expired` / `invalid_cursor` 必须按 [SKILL.md](../SKILL.md) 的恢复流程处理。MCP 不提供 reset 或 baseline。

## 可选隐私限制

在现有 `~/.wechatcli/config.json` 合并以下字段（不要替换其他配置）：

```json
{"mcp":{"allow_chats":[],"deny_chats":[],"max_limit":200}}
```

allow/deny 只填 username，默认均为空表示不限制；deny 优先。配置修改后重启 MCP 进程。CLI 不受影响。显式 chat 先通过同一 daemon 的核心会话解析器解析到 username，再检查权限。全局 sessions、contacts、unread、search、sync 返回中若包含禁止会话或无法识别会话，整批返回 `chat_not_allowed`，不会静默省略或推进 ack。限制后推荐对明确允许的 chat 查询；全局 sync 遇到禁止会话会阻塞，应使用单会话 history 补读。status/ack 不输出聊天内容，members/transcribe 按请求会话授权。

## Claude 本机验收

先构建新版二进制，停止旧 daemon，再执行脚本。以下占位参数由 Claude 在本机选择，不能把真实标识和消息写入报告：

```sh
python3 scripts/acceptance.py \
  '/Users/<你的用户名>/.local/bin/wx' \
  --chat '<chat>' --group '<group>' --voice-message '<msg_key-or-server_id>'
```

脚本先执行 CLI 查询与 pull → ack，再执行 MCP initialize、tools/list、全部工具及 pull → ack；只打印统计与错误码，不保存正文或标识。首次 consumer 可能得到空批次；发送合成测试消息后再运行以检查非空增量和撤回。确认语音模型已安装，语音属于 --chat。还需 Claude Code 实际连接验收，沙箱内均未验证。

### 时间参数与取钥错误

接受本地时间 `YYYY-MM-DD`、`YYYY-MM-DD HH:MM`、`YYYY-MM-DD HH:MM:SS`、`YYYY-MM-DDTHH:MM`、`YYYY-MM-DDTHH:MM:SS`，以及整数 Unix 秒（绝对时间）。拒绝 `Z`、`+08:00` 等时区后缀；非法或有歧义的本地时间返回 `invalid_argument`，message 指明参数，hint 列出格式。日期型 `until` 表示当天 23:59:59，其他日期边界从当天 00:00:00 开始。

CLI 与 MCP 使用相同时间解析入口。`process_access_denied` 表示签名预检或进程访问被拒绝，请用户按 hint 检查 sudo / 签名及风险；`permission_denied` 请用户在系统自带“终端”App 中运行并确认完全磁盘访问权限。Agent 不执行 sudo 或重签。
