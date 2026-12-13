# wechatcli Agent 对接手册

> 本文写给 **AI Agent** 阅读。读完即可通过 MCP 或命令行，只读访问本机微信的历史聊天记录、增量新消息以及本项目提供的全部功能。
> 适用版本：wx 0.9.0，macOS（Apple Silicon）与 Windows（x86_64），微信 4.x。字段定义以 `docs/schema/*.json` 为准。

---

## 0. 先读这 10 条规则

1. **只读**：本项目不能发送消息，不能修改、删除微信里的任何内容。
2. **两种接入方式**：支持 MCP 的客户端用 MCP 工具（第 2 节）；其他情况用命令行 `wx <命令> --json`（第 3 节）。两者返回的 JSON 结构完全相同。
3. **程序路径**：`wx` 安装在 `$HOME/.local/bin/wx`。在配置文件、子进程调用里一律写**绝对路径**（例如 `/Users/<用户名>/.local/bin/wx`）。
4. **命令行必须加 `--json`**，否则输出的是给人看的文本。`export --json` 等同于 `-f json`；`daemon status --json` 返回状态信封。
5. **每次都检查 `meta.complete`**。为 `false` 时必须读 `meta.warnings`，不能把空的 `data` 当成“没有消息”。`complete=true` 时也可能带 warnings（例如个别消息 XML 解析失败、发送人未知），这类是提示性的：结果可以使用，但相关消息的字段可能不全。
6. **出错看 `error.code`**，按第 7 节的表格处理，不要靠猜。
7. **翻页只用 `next_cursor`**：原样传回，直到它为 `null`。不要自己拼游标，也不要解码。
8. **去重键是 `key`**（形如 `message_0:Msg_<32位哈希>:<local_id>`），不是 `local_id`，也不是 `server_id`。
9. **隐私**：不要把聊天正文、联系人名、wxid 写进日志、调试输出或公开位置；只在完成用户任务所必需的范围内使用数据。
10. **不要自行执行**以下操作，需要时请让用户自己在本机终端运行：`sudo`、`wx init`、`wx key extract`、`wx key set`、`wx keychain authorize`、`wx sync reset`、`wx sync baseline`、`wx asr install`。

---

## 1. 快速上手（三步）

```bash
WX="$HOME/.local/bin/wx"

# ① 健康检查：确认密钥、权限、后台服务都正常
"$WX" doctor --json

# ② 列出最近会话，拿到会话的 username
"$WX" sessions -n 20 --json

# ③ 读某个会话最近 50 条消息（会话名支持模糊匹配，也可直接用 username）
"$WX" history '<会话名或 username>' -n 50 --json
```

使用 MCP 时，对应的三步是：`wx_status` → `list_sessions` → `get_messages`。

---

## 2. MCP 接入

### 2.1 启动配置

- 传输方式：**stdio**
- 命令：`/Users/<用户名>/.local/bin/wx`
- 参数：`["mcp"]`
- 不需要环境变量，也不需要 API Key。

通用 JSON 配置（Claude Desktop、Cursor、Cline、Windsurf、Cherry Studio 等）：

```json
{
  "mcpServers": {
    "wechat": {
      "command": "/Users/<用户名>/.local/bin/wx",
      "args": ["mcp"]
    }
  }
}
```

Claude Code：

```bash
claude mcp add --scope user --transport stdio wechat -- /Users/<用户名>/.local/bin/wx mcp
```

Codex：

```bash
codex mcp add wechat -- /Users/<用户名>/.local/bin/wx mcp
```

如果 Codex 版本没有 `mcp add`，就在 `~/.codex/config.toml` 中加入：

```toml
[mcp_servers.wechat]
command = "/Users/<用户名>/.local/bin/wx"
args = ["mcp"]
```

### 2.2 工具清单（共 12 个）

带 `*` 的是必填参数。时间格式见 3.3 节。

| 工具 | 用途 | 参数 | 上限 / 分页 |
|---|---|---|---|
| `wx_status` | 账号、密钥完整性、同步新鲜度、磁盘占用 | 无 | 不返回密钥或路径 |
| `list_sessions` | 最近会话列表 | `limit`，`include_folded` | 默认 20，最多 200；无游标 |
| `list_contacts` | 查联系人 | `query`，`limit` | 默认 50，最多 200；无游标 |
| `get_chat_members` | 群成员 | `chat*` | 无分页 |
| `get_unread` | 有未读消息的会话 | `limit` | 默认 20，最多 200；无游标 |
| `get_messages` | 读某个会话的消息（从新到旧） | `chat*`，`limit`，`cursor`，`since`，`until`，`types`，`transcribe`，`ocr` | 默认 50，最多 200；用 `next_cursor` 翻页 |
| `search_messages` | 关键词搜索消息 | `keyword*`，`chat`，`since`，`until`，`limit`，`cursor` | 默认 20，最多 200；用 `next_cursor` 翻页 |
| `sync_pull` | 拉取增量新消息 | `consumer*`，`limit`，`transcribe`，`ocr` | 默认 100，最多 200 |
| `sync_ack` | 确认已处理到的位置 | `consumer*`，`cursor*` | 幂等 |
| `sync_status` | 同步状态与各消费者位置 | 无 | — |
| `transcribe_voice` | 离线把一条语音转成文字 | `chat*`，`message*`（`key` 或 `server_id`） | 需要已安装语音模型 |
| `ocr_image` | 离线识别单条图片文字（系统内置 OCR） | `chat*`，`message*`（`key` 或 `attachment_id`） | 全程内存解密；Windows 需简体中文 OCR 语言包，处理 HEVC 需 ffmpeg |

补充说明：

- `limit` 超过上限时**不会报错**，而是按上限（默认 200，可由用户配置 `mcp.max_limit` 调低）返回，并带 `truncated` 警告；有 `next_cursor` 时继续翻页即可。
- `types` 是数组，**目前最多只能填一种**，取值见 3.4 节，例如 `["voice"]`。填两种及以上会返回 `invalid_argument`。
- `transcribe: true` 会把结果里语音消息的 `content.transcript` 填上转写文字（离线，较慢）。
- 成功时，`structuredContent` 和唯一一条 text content 是相同的 JSON；失败时 `isError=true`，内容为 `{"error":{...}}`。
- `wx_status` 返回一项，字段包括 `account_id`、`daemon_ready`、`keychain_authorized`、`keys_complete`、`missing_critical_key_count`、`missing_optional_key_count`、`last_ingest`、`consumers`、`shards`、`disk` 等，可以用来判断能否开始工作。
- `transcribe_voice` 返回一项：`{text, lang, duration_ms, cached, elapsed_ms, model_id}`，转写文字在 `text`。
- 单次返回的信封约 256 KiB 封顶。超过时会自动缩小本页，并带 `truncated` 警告和 `next_cursor`，继续翻页即可。没有游标的工具超限时返回 `response_too_large`。
- MCP **不提供**取钥、sudo、reset、baseline、导出文件、附件解密这类操作；需要这些功能时改用命令行（第 3 节）。

### 2.3 MCP 与命令行对照

| MCP 工具 | 等价命令行 |
|---|---|
| `wx_status` | `wx doctor --json` + `wx sync status --json` + `wx doctor --disk --json` 的摘要 |
| `list_sessions` | `wx sessions -n N [--include-folded] --json` |
| `list_contacts` | `wx contacts [-q QUERY] -n N --json` |
| `get_chat_members` | `wx members CHAT --json` |
| `get_unread` | `wx unread -n N --json` |
| `get_messages` | `wx history CHAT -n N [--cursor C] [--since D] [--until D] [--type T] [--transcribe] --json` |
| `search_messages` | `wx search KEYWORD [--in CHAT] [--since D] [--until D] [--cursor C] -n N --json` |
| `sync_pull` | `wx sync pull --consumer NAME --limit N [--transcribe] --json` |
| `sync_ack` | `wx sync ack --consumer NAME --cursor C --json` |
| `sync_status` | `wx sync status --json` |
| `transcribe_voice` | `wx voice transcribe CHAT KEY_OR_SERVER_ID --json` |

---

## 3. 命令行接入

### 3.1 调用约定

- 用法：`"$HOME/.local/bin/wx" <命令> [参数] --json`
- **成功**：stdout 输出 JSON 信封，退出码为 0。
- **失败**：stdout 输出 `{"error":{...}}`，退出码非 0。
- stderr 可能有中文提示（例如 `[wx] 警告：…`），解析时**只读 stdout**。
- 后台服务（daemon）在第一次调用时自动启动，无需手动管理。
- 建议的子进程超时：普通查询 60 秒；语音转写、大批量导出 180 秒以上。

### 3.2 全部命令

**读取类（Agent 常用）**

| 命令 | 作用 | 主要参数 |
|---|---|---|
| `sessions` | 最近会话 | `-n`（默认 20），`--include-folded` |
| `contacts` | 联系人 | `-q` 按名字过滤，`-n`（默认 50） |
| `members <群>` | 群成员 | — |
| `unread` | 有未读的会话 | `-n`，`--filter private,group,official,folded,all` |
| `history <会话>` | 某个会话的消息（从新到旧） | `-n`（默认 50），`--cursor`，`--since`，`--until`，`--type`，`--transcribe` |
| `search <关键词>` | 搜索消息 | `--in <会话>`（可重复），`-n`（默认 20），`--cursor`，`--since`，`--until`，`--type` |
| `timeline` | 跨会话按时间合并的消息流（从新到旧） | `-n`（默认 50），`--cursor`，`--offset`，`--since`，`--until`，`--after`，`--type`；翻页见 5.5 节 |
| `stats <会话>` | 统计：总数、按类型、按小时、发言最多的人 | `--since`，`--until` |
| `export <会话>` | 导出聊天记录 | `-f markdown\|txt\|json\|yaml`，`-n`（默认 500），`-o 文件`，`--since`，`--until` |
| `attachments <会话>` | 列出图片附件，返回 `attachment_id` | `-n`，`--offset`，`--since`，`--until` |
| `extract <attachment_id> -o <路径>` | 把一张图片解密写到指定文件 | `--overwrite` |
| `voice transcribe <会话> <key或server_id>` | 单条语音转文字 | — |
| `favorites` | 微信收藏 | `-n`，`--type text\|image\|article\|card\|video`，`-q` |
| `sns-feed` | 朋友圈时间线 | `-n`，`--since`，`--until`，`--user` |
| `sns-search <关键词>` | 朋友圈全文搜索 | `-n`，`--since`，`--until`，`--user` |
| `sns-notifications` | 朋友圈互动通知（点赞、评论） | `-n`，`--since`，`--until`，`--include-read` |
| `biz-articles` | 公众号文章推送 | `-n`，`--account`，`--since`，`--until`，`--unread` |

**增量同步类**（见第 6 节）

| 命令 | 作用 |
|---|---|
| `sync pull --consumer NAME --limit N` | 拉取该消费者尚未确认的新事件（limit 1–1000，默认 100） |
| `sync ack --consumer NAME --cursor C` | 确认已处理到 C |
| `sync status` | 同步状态、账号 ID、各消费者位置 |
| `sync pull --after C --limit N` | 无状态拉取：不读也不写消费者位置 |
| `new-messages` | 简易增量：内置消费者，**服务端自动确认** |
| `watch` | 持续输出新消息（每 1.5 秒轮询，每批一个 JSON 信封） |

**状态与运维类**（只读，可以安全调用）

| 命令 | 作用 |
|---|---|
| `doctor --json` | 环境、权限、密钥、分片健康检查 |
| `doctor --disk --json` | 磁盘占用与白名单审计 |
| `asr status --json` | 语音模型是否已安装 |
| `key list --json` | 已有密钥覆盖哪些库（不输出密钥本身） |
| `daemon status --json` / `daemon logs -n 50` | 后台服务状态与日志 |

### 3.3 时间格式

- CLI 的 `--since` / `--until` / `--after` / `--before` 与 MCP 的 `since` / `until` 共用解析器。接受本地时间 `YYYY-MM-DD`、`YYYY-MM-DD HH:MM`、`YYYY-MM-DD HH:MM:SS`、`YYYY-MM-DDTHH:MM`、`YYYY-MM-DDTHH:MM:SS`，以及整数 Unix 秒（绝对时间）。拒绝 `Z`、`+08:00` 等时区后缀；非法或有歧义的本地时间返回 `invalid_argument`，message 指明参数，hint 列出格式。日期型 `until` 表示当天 23:59:59，其他日期边界从当天 00:00:00 开始。
- 输出中的 `create_time` 是 Unix 秒；`time` 是带本地时区的 RFC3339 字符串。

### 3.4 消息类型过滤（`--type` / `types`）

`text`、`image`、`voice`、`video`、`card`、`sticker`、`location`、`link`、`file`、`appmsg`、`call`、`system`、`revoke`，也可以直接传微信的数字类型码。

---

## 4. 输出格式

### 4.1 成功信封

```json
{
  "data": [ ... ],
  "meta": {
    "complete": true,
    "warnings": [ {"code": "...", "message": "中文说明", "source": "message/message_2.db"} ],
    "sources": { "message/message_0.db": "online" },
    "freshness": { ... },
    "context": { ... }
  },
  "next_cursor": "不透明字符串或 null"
}
```

- `data`：结果列表。即使只有一个对象（如 `stats`、`sync status`），也放在列表里。
- `meta.complete`：数据是否完整。为 `false` 时必须看 `warnings`。
- `meta.sources`：本次实际读取了哪些数据库。
- `meta.freshness`：会话类命令附带的新鲜度信息。
- `meta.context`：附加上下文，例如新消费者的起始提示。
- `next_cursor`：还有下一页时不为 `null`。

### 4.2 错误信封

```json
{"error": {"code": "ambiguous_chat", "message": "中文说明", "hint": "修复建议或 null", "details": {"candidates": [ ... ]}}}
```

### 4.3 会话对象（`sessions` / `unread`）

| 字段 | 说明 |
|---|---|
| `chat.username` | 会话唯一标识。**后续调用优先用它**，避免重名 |
| `chat.display_name` | 显示名（备注名优先） |
| `chat.kind` | `private` 私聊 / `group` 群 / `official` 公众号 / `folded` 折叠文件夹 / `other` |
| `is_placeholder` | `true` 表示这是“订阅号/折叠群”这类文件夹，不是真会话 |
| `unread` | 未读数 |
| `create_time` | 最后一条消息的 Unix 秒 |
| `summary` | 最后一条消息的摘要 |
| `sender` | 最后一条消息的发送人 `{username, display_name}` |

联系人（`contacts`）：`{username, display_name, kind}`。
`ambiguous_chat` 的候选项（`error.details.candidates[]`）：`{username, display_name, type, last_message_time}`。
群成员（`members`）：`{username, display_name, nickname, contact_display_name, is_owner}`。

### 4.4 消息对象（`history` / `timeline` / `search` / 同步事件里的 `message`）

| 字段 | 说明 |
|---|---|
| `key` | **稳定唯一键**，用于去重和引用 |
| `server_id` | 微信服务器消息 ID，语音转写时可代替 key 使用 |
| `sort_seq` | 同一秒内的排序序号 |
| `create_time` / `time` | Unix 秒 / 本地时区 RFC3339 |
| `chat` | `{username, display_name, kind}` |
| `sender` | `{username, display_name}` |
| `is_self` | 是否是本机账号自己发的 |
| `kind` | 消息类型（见下表） |
| `type_code` / `sub_type` | 微信原始类型码 |
| `text` | 可读文本：文字消息为正文，其他类型为摘要；可能为 `null` |
| `content` | 按 `kind` 区分的结构化内容（见下表） |
| `voice` | 语音消息时为 `{available, duration_ms, server_id}`，否则为 `null`。`available` 只表示找到了语音数据，不表示已经转写 |
| `attachment_id` | 图片消息的附件句柄，可传给 `wx extract`；其他类型为 `null` |

`search` 的每一项外面多包了一层：`{"message": <消息对象>}`。

**`content` 的各种 `kind`**：

| kind | 主要字段 |
|---|---|
| `text` | `text` |
| `image` / `video` | `md5`，`raw` |
| `voice` | `duration_ms`，`transcript`（转写文字，未转写时为 `null`），`cached`，`raw` |
| `file` | `title`，`size`，`md5`，`raw` |
| `link` | `title`，`description`，`url`，`raw` |
| `quote`（引用回复） | `title`（回复内容），`content`（被引用的内容），`sender`，`server_id`（被引用消息），`raw` |
| `forward`（合并转发） | `title`，`description`，`items`（逐条，可嵌套 `children`），`record`，`raw` |
| `card`（名片） | `nickname`，`username`，`raw` |
| `location` | `label`，`city`，`latitude`，`longitude`，`raw` |
| `emoji` | `url`，`raw` |
| `miniapp` | `title`，`app_id`，`path`，`url`，`username`，`raw` |
| `transfer`（转账） | `amount`，`memo`，`pay_sub_type`，`raw` |
| `redpacket` | `title`，`raw` |
| `call` / `system` / `revoked` / `unknown` | `raw` |

遇到未知的字段或 `kind`，要能兼容处理，并保留 `raw`。XML 解析失败时，原文会保留在 `raw` 里，同时附带 `xml_parse_failed` 一类的警告。

---

## 5. 典型任务配方

下面的例子统一设 `WX="$HOME/.local/bin/wx"`。

### 5.1 找到正确的会话

```bash
"$WX" sessions -n 50 --json                  # 最近会话
"$WX" contacts -q '张' -n 20 --json          # 按名字查联系人
"$WX" sessions --include-folded -n 200 --json  # 展开折叠在文件夹里的群和公众号
```

- 会话名支持模糊匹配。匹配到多个时返回 `ambiguous_chat`，候选列表在 `error.details.candidates` 里。**要从中选出正确的 `username` 再重试，不要随便选第一个**；拿不准时问用户。
- 对 `is_placeholder: true` 的文件夹条目查询会返回 `folded_session`。这时用 `--include-folded` 找到里面具体的会话。

### 5.2 读取一个会话的完整历史（翻页循环）

消息**从新到旧**返回。把 `next_cursor` 原样传给下一次**完全相同的查询**，直到它为 `null`：

```python
import json, os, subprocess

WX = os.path.expanduser("~/.local/bin/wx")

def wx(*args):
    out = subprocess.run([WX, *args, "--json"], capture_output=True, text=True, timeout=120)
    resp = json.loads(out.stdout)
    if "error" in resp:
        raise RuntimeError(resp["error"]["code"])
    return resp

def read_all(chat, since=None, until=None, page=200):
    seen, cursor = set(), None
    while True:
        args = ["history", chat, "-n", str(page)]
        if since: args += ["--since", since]
        if until: args += ["--until", until]
        if cursor: args += ["--cursor", cursor]
        resp = wx(*args)
        if not resp["meta"]["complete"]:
            print("数据不完整：", [w["code"] for w in resp["meta"]["warnings"]])
        for m in resp["data"]:
            if m["key"] not in seen:
                seen.add(m["key"])
                yield m
        cursor = resp.get("next_cursor")
        if not cursor:
            break
```

- 游标绑定了“会话 + 时间窗 + 类型过滤”这组条件。条件一变，就从第一页重新查。
- 翻页期间到达的新消息不会打乱已读的页；想看最新消息，重新查第一页。
- MCP 用法相同：`get_messages({"chat": "...", "limit": 200, "cursor": "<上一页 next_cursor>"})`。

### 5.3 按时间段读取

```bash
"$WX" history '<会话>' --since '2026-11-01' --until '2026-11-07' -n 200 --json
"$WX" history '<会话>' --since '2026-11-12 09:00:00' --until '2026-11-12 18:00:00' -n 200 --json
```

### 5.4 搜索

```bash
"$WX" search '发票' -n 50 --json                         # 所有会话
"$WX" search '发票' --in '<会话A>' --in '<会话B>' --json   # 限定会话
"$WX" search '会议' --since '2026-11-01' --type text -n 50 --json
```

结果每一项是 `{"message": {...}}`，翻页方式与 history 相同。

### 5.5 跨会话时间线、未读、统计

```bash
"$WX" timeline -n 100 --since '2026-11-12' --json             # 所有会话按时间合并（从新到旧）
"$WX" timeline -n 100 --cursor '<next_cursor>' --since '2026-11-12' --json  # 第二页
"$WX" unread --filter private,group --json           # 只看真人的未读
"$WX" stats '<会话>' --since '2026-10-01' --json      # total / by_type / by_hour / top_senders
```

timeline 推荐用 `--cursor <next_cursor>` 翻页，原样回传直到为 null；固定 `--since`、`--until`、`--type` 和账号数据目录，改变条件会返回 `invalid_cursor`。稳定排序保证同秒消息不重复、不遗漏。`--offset` 和 `--after` 保留兼容，但不能与 `--cursor` 混用（包括显式 `--offset 0`）；混用返回 `invalid_argument` 及 hint。

### 5.6 群成员

```bash
"$WX" members '<群名或 xxx@chatroom>' --json
```

### 5.7 语音转文字（离线）

先用 `"$WX" asr status --json` 确认 `installed: true`。没装时让用户执行 `wx asr install`。

```bash
# 读历史时顺带转写其中的语音
"$WX" history '<会话>' --type voice --transcribe -n 20 --json
# 转写单条语音：第二个参数用消息的 key 或 server_id
"$WX" voice transcribe '<会话>' '<key 或 server_id>' --json
```

`history --transcribe` 的结果写在每条语音消息的 `content.transcript` 里；`voice transcribe` 的结果在 `data[0].text`（另有 `lang`、`duration_ms`、`cached`）。转写结果有缓存，同一条语音重复转写很快。

### 5.8 图片附件

```bash
"$WX" attachments '<会话>' -n 20 --json                    # 拿到 attachment_id
"$WX" extract '<attachment_id>' -o /tmp/wx-img-1 --json      # 解密写到指定文件
```

- `extract` 返回一项：`{output, output_size, format, kind, md5, ...}`。实际图片格式看 `format` 字段（可能是 png、jpg 等），需要时按它重命名扩展名。
- 输出目录必须已存在且可写；不存在返回 `invalid_argument`，权限不足返回 `permission_denied`。无效或过期 attachment_id 返回 `invalid_argument`，源文件缺失返回 `source_not_found`。写入通过同目录临时文件原子发布，失败清理临时文件。
- 目标文件已存在时，必须加 `--overwrite`，或者换一个新路径。否则返回 `output_exists`，hint 提示覆盖或换路径。
- 只有在用户要求时才导出图片。导出的文件由 Agent 负责妥善保管，用完删除。

### 5.9 导出聊天记录

```bash
"$WX" export '<会话>' -f markdown -n 1000 -o ~/Desktop/chat.md
"$WX" export '<会话>' --json --since '2026-11-01' -n 5000 -o /tmp/chat.json
```

`--json` 不能与 `-f markdown|txt|yaml` 同时使用。

不加 `-o` 时，结果输出到 stdout。`--json` 或 `-f json` 输出标准 JSON 信封 `{data, meta, next_cursor}`。

### 5.10 朋友圈、收藏、公众号

```bash
"$WX" sns-feed -n 20 --json
"$WX" sns-feed --user '<昵称或备注>' --since '2026-10-01' --json
"$WX" sns-search '旅行' -n 20 --json
"$WX" sns-notifications --include-read -n 50 --json
"$WX" favorites -n 20 --type article --json
"$WX" biz-articles --unread --json
```

朋友圈、收藏、公众号读的是**本机缓存**，只包含微信客户端里加载过的内容。某台机器缺少对应数据库的密钥时，会返回 `missing_key`，或者 `complete=false`。这是那台机器的已知状态，如实告诉用户即可。

`biz-articles` 的 `url` 为空表示通知 / 模板类推送，没有可打开的文章链接。

---

## 6. 增量同步：持续读取新消息

### 6.1 选哪种方式

| 方式 | 适用场景 | 确认方式 |
|---|---|---|
| `sync pull` + `sync ack`（**推荐**） | 可靠处理：处理成功后才确认，崩溃后能重拉 | 手动 ack |
| `new-messages` | 简单看一眼“自上次以来的新消息” | 服务端生成响应后自动确认可安全推进的位置 |
| `watch` | 需要常驻进程持续输出（阻塞运行；只有新消息到达时才输出，每批一个 JSON 信封） | 输出成功后自动确认可安全推进的位置 |
| `sync pull --after C` | 自己保存游标，无状态 | 不用 ack |

自动确认遇到暂时不可读的事件时停在该事件之前，响应带 `auto_ack_deferred`。该事件及之后的事件会再次返回，请按稳定消息键去重。源行已删除的 `message_missing` 事件和撤回事件均可确认，事件及已有 warning 会保留在输出中。需要处理成功后再确认时，使用 `sync pull` 与 `sync ack`。

### 6.2 推荐循环：pull → 处理 → ack

```python
import json, os, subprocess, time

WX = os.path.expanduser("~/.local/bin/wx")
CONSUMER = "my-agent"          # 每个 Agent 一个固定、唯一的名字

def wx(*args):
    out = subprocess.run([WX, *args, "--json"], capture_output=True, text=True, timeout=180)
    return json.loads(out.stdout)

account = wx("sync", "status")["data"][0]["account_id"]

while True:
    resp = wx("sync", "pull", "--consumer", CONSUMER, "--limit", "100")
    if "error" in resp:
        code = resp["error"]["code"]
        if code in ("cursor_expired", "invalid_cursor"):
            raise SystemExit(f"{code}: 需要按 6.4 节恢复")
        time.sleep(10); continue
    if not resp["meta"]["complete"]:
        print("警告：", [w["code"] for w in resp["meta"]["warnings"]])
    for ev in resp["data"]:
        uid = (account, ev["key"])                # 幂等去重键
        if ev["event"] == "revoked" or ev["revoked"]:
            pass   # 删除或标记 uid 对应的已存消息
        elif ev["message"] is not None:
            pass   # 保存 / 处理 ev["message"]
        else:
            pass   # message 为 null：看 warnings（例如 message_missing），不要当作空消息
    # 处理结果持久化之后再确认
    if resp.get("next_cursor"):
        wx("sync", "ack", "--consumer", CONSUMER, "--cursor", resp["next_cursor"])
    if not resp["data"]:
        time.sleep(5)          # 没有新事件时退避
```

MCP 版本：循环调用 `sync_pull({"consumer": "my-agent", "limit": 100})`，处理后调用 `sync_ack({"consumer": "my-agent", "cursor": "<next_cursor>"})`。

### 6.3 关键语义

- **同步事件**：`{seq, event, key, revoked, message}`。`event` 为 `"message"`（新消息）或 `"revoked"`（撤回）。
- **首次使用一个 consumer 时，从“当前”开始**，不会回灌历史。历史数据请用 `history` 读取。
- **至少一次投递**：没有 ack 的事件下次会重新拉到，所以要按 `(account_id, key)` 去重。
- **按 `seq` 顺序处理，不要按 `create_time` 过滤**：晚到的消息，`create_time` 可能更早。
- 每个 Agent 使用**独立、固定**的 consumer 名称，互不影响。`__new_messages__` 和 `__watch__` 是内置名字，不要占用。
- 撤回检测只覆盖每张表最近约 50 行，很久以前的消息被撤回可能发现不了。
- 新消息要等**微信客户端在运行并完成同步**之后，wx 才能读到。

### 6.4 异常恢复

| 情况 | 处理方式 |
|---|---|
| `cursor_expired` | 消费位置太旧，已被清理（默认保留 50 万行）。先用 `history` 补齐缺口并按 key 去重，再**请用户**执行 `wx sync reset --consumer <名字> --json` 把位置移到当前 |
| `invalid_cursor` | 可能换了微信账号或重建了基线。用 `sync status` 核对 `account_id`，然后按上一行处理 |
| `account_changed` | 请用户重启 daemon（`wx daemon stop`，下次调用会自动启动），再核对账号 |
| `official_accounts_not_synced` | 提示性警告：公众号消息未同步，不影响私聊和群聊 |
| `table_reset` | 某张源表被重建，该表需要用 `history` 补数据 |

需要一次性回灌最近 N 天时，可以请用户执行 `wx sync baseline --backfill-days 7 --json`。注意：这会**清空当前账号所有 consumer 的位置**。

---

## 7. 错误码

| code | 含义 | Agent 应该怎么做 |
|---|---|---|
| `ambiguous_chat` | 会话名匹配到多个 | 从 `details.candidates` 选 `username` 重试；拿不准就问用户 |
| `chat_not_found` | 找不到会话 | 用 `sessions` / `contacts` 核对名字或 username |
| `folded_session` | 查询的是文件夹占位条目 | 用 `sessions --include-folded` 找到具体会话 |
| `chat_not_allowed` | 被隐私名单拦截（仅 MCP） | 不要绕过；只查询允许的会话 |
| `missing_key` | 对应数据库缺少密钥 | 告诉用户哪个功能不可用；补密钥需要用户在本机终端操作 |
| `keychain_auth_required` | 需要钥匙串授权 | 请用户在本机终端运行 `wx keychain authorize` |
| `keychain_timeout` | 钥匙串没响应 | 请用户确认已登录、登录钥匙串已解锁 |
| `process_access_denied` | 签名预检或进程内存访问被拒绝 | 请用户在系统终端按下方临时副本流程操作，保留官方签名 |
| `process_not_found` | 找不到唯一 WeChat PID | 请用户确认微信正在运行 |
| `encrypted_database_not_found` | 没找到加密数据库 | 请用户检查账号配置及登录状态 |
| `database_scan_failed` | 枚举或读取数据库失败 | 请用户检查数据目录状态；权限问题另报 permission_denied |
| `permission_denied` | 数据或输出目录访问权限不足 | 请用户在系统自带“终端”App 运行，并确认终端有“完全磁盘访问权限”；IDE / Agent 面板通常没有此权限 |
| `db_open_failed` / `online_open_failed` / `key_or_cipher_invalid` | 数据库打不开或密钥不对 | 先运行 `doctor --json`：如果“完全磁盘访问权限”失败、而“钥匙串访问”“数据库密钥”正常，**是权限问题而不是密钥问题**，请用户给**当前运行你的这个 App** 开启完全磁盘访问权限并重启它，然后运行 `wx daemon stop`（见第 8 节）；否则报告结果，微信升级后常需重新取钥 |
| `invalid_argument` / `invalid_timestamp` / `invalid_table` / `invalid_message_key` | 参数错误 | 修正参数后重试 |
| `invalid_cursor` / `cursor_expired` | 游标无效或过期 | 分页查询：从第一页重查；同步：见 6.4 节 |
| `response_too_large` | 结果超出大小上限 | 缩小 limit、时间窗或范围 |
| `daemon_unavailable` | 后台服务不可用 | 稍后重试；仍失败就看 `wx daemon logs -n 50` |
| `asr_model_missing` | 没装语音模型 | 请用户运行 `wx asr install` |
| `asr_busy` / `asr_install_busy` / `asr_timeout` | 转写繁忙或超时 | 稍后重试，并降低并发 |
| `voice_not_found` / `not_voice` / `invalid_voice_id` | 语音找不到或不是语音 | 核对消息的 key / server_id 和会话 |
| `voice_decode_failed` / `asr_failed` / `asr_invalid_audio` / `asr_load_failed` | 转写失败 | 报告失败，不要编造转写内容 |
| `schema_mismatch` | 数据库结构与预期不符（常见于微信升级后） | 报告给用户，不要当成空结果 |
| `source_not_found` / `media_read_failed` | 源文件或媒体读取失败 | 报告；必要时运行 `doctor` |
| `output_exists` | 输出目标已存在 | 加 `--overwrite` 或换路径 |
| `output_write_failed` | 输出写入或原子发布失败 | 检查磁盘空间及输出目录状态后重试 |
| `internal` | 未分类的内部错误 | 保留错误码并报告；时间格式错误返回 `invalid_argument` |

**常见 warnings**（可能伴随 `complete=false`，也可能在 `complete=true` 时作为提示出现）：`missing_key`（某分片缺密钥）、`sender_unknown`（无法确认发送人）、`sessions_incomplete`、`partial_read_failed`、`message_missing`、`member_names_unavailable`、`xml_parse_failed`、`xml_field_invalid`、`truncated`（MCP 已截断，继续翻页即可）、`official_accounts_not_synced`、`chat_unknown`、`table_reset`。

`sender_unknown`、`xml_parse_failed`、`xml_field_invalid` 及朋友圈的 `sns_unsupported_format`、`sns_invalid_numeric_field` 是本页条目的提示，不单独影响 `complete`。提示的 `source` 可能是稳定消息键或相对库路径。`partial_read_failed` 表示整批读取、辅助查询失败或数据缺失，伴随 `complete=false`。朋友圈中无法转换并返回的行仍以 `sns_column_type_mismatch` 报告。

---

## 8. 限制与注意事项

- **数据范围**：只能读取本机微信客户端已下载到本地的数据。手机上有、电脑没同步过的历史消息读不到。
- **上限**：MCP 单次最多 200 条（超过时自动截断并带 `truncated` 警告），信封约 256 KiB。CLI 的 history / search `-n` 范围为 1–10000，sync pull 为 1–1000，超出范围返回 `invalid_argument`；sessions / contacts 等列表没有硬上限。
- **并发**：所有调用共享同一个后台服务，可以并发读取。语音转写比较耗 CPU，建议串行执行。
- **权限跟着宿主 App 走**：运行你（Agent）的那个 App（Claude Code、Codex、AntiGravity、Cursor、Claude Desktop 等）必须在 系统设置 → 隐私与安全性 → **完全磁盘访问权限** 中开启，开启后要完全退出并重新打开该 App 才生效。后台服务由第一个调用 wx 的 App 启动，并继承它的权限；如果出现权限类错误，开好权限、重启 App 后，运行一次 `wx daemon stop`，让下次查询重新启动后台服务。在 SSH 会话里启动的后台服务读不了钥匙串，不要通过 SSH 验证功能。
- **隐私名单**：用户可以在 `~/.wechatcli/config.json` 中设置 `mcp.allow_chats`（只放行）或 `mcp.deny_chats`（拒绝）。命中拒绝名单时，整批结果返回 `chat_not_allowed`，不会悄悄省略。
- **微信升级后**：先用 `wx doctor --json` 检查。macOS 缺钥时，由用户退出官方微信，在仓库根目录运行 `sh scripts/macos-temp-extract.sh --run`。临时副本停在登录界面时按回车启动 hook，等就绪提示后再登录。密钥通过管道导入钥匙串，明文不落盘。
- **不会写入微信目录**：所有读取都是只读的，不会产生解密后的数据库文件。

---

## 9. 状态检查与排障

```bash
"$WX" doctor --json          # 失败项会附带 fix 建议
"$WX" doctor --disk --json   # 磁盘占用是否超配额、是否有白名单外的文件
"$WX" sync status --json     # 同步是否在推进、各 consumer 的位置
"$WX" asr status --json      # 语音模型是否已安装
"$WX" key list --json        # 哪些数据库有密钥（不含密钥本身）
"$WX" daemon status --json
"$WX" daemon logs -n 50
```

后台服务未运行时，“daemon socket”检查正常，下一次查询会自动启动；进程运行但无响应才报告失败。

---

## 10. 参考

- 字段级 JSON Schema：`docs/schema/`（每个命令一份，MCP 工具见 `mcp-tools.json`）
- 接入示例：`docs/integrations.md`
- 简版技能卡：`SKILL.md`
- 新机器部署：`docs/deploy-new-mac.md`
- 架构与约束：`docs/ARCHITECTURE.md`
