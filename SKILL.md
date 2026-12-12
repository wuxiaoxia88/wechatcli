---
name: wechatcli
description: 在 macOS 或 Windows 上通过 wx CLI 只读查询本机微信 4.x 的会话、联系人、群成员和消息。
---

# wechatcli：Agent 使用约定

完整对接手册（全部命令、MCP 工具、输出字段、增量同步与错误码）见 `docs/AGENT_GUIDE.md`。

适用于 macOS（Apple Silicon）与 Windows（x86_64）已登录的微信 4.x。单二进制 `wx`；密钥保存在 macOS Keychain 或 Windows DPAPI（`keys.dpapi`）。初始化和补密钥由用户在本机终端执行，绝不修改官方微信安装文件。不要输出或持久化真实消息、联系人标识或密钥到调试日志。

## 查询

```sh
wx sessions --json -n 20
wx sessions --include-folded --json -n 20
wx contacts --json -n 50
wx members '<chat>' --json
wx unread --json
wx history '<chat>' --json -n 50 --since '2026-11-01' --until '2026-11-11'
wx history '<chat>' --json -n 50 --cursor '<next_cursor>'
wx search '<keyword>' --in '<chat>' --json -n 20
wx search '<keyword>' --in '<chat>' --json -n 20 --cursor '<next_cursor>'
wx timeline --json -n 50
wx timeline --json -n 50 --cursor '<next_cursor>'
wx attachments '<chat>' --json
wx attachments '<chat>' --json --cursor '<next_cursor>'
wx ocr status --json  # 系统内置 OCR，Windows 需简体中文 OCR 语言包
wx ocr recognize '<chat>' '<msg_key|attachment_id>' --json
wx history '<chat>' --ocr --json -n 20
wx export '<chat>' --json
wx daemon status --json
wx doctor --json
wx doctor --disk --json
```

其他数据命令包括 `favorites`、`stats <chat>`、`sns-feed`、`sns-search <keyword>`、`sns-notifications`、`biz-articles`、`extract <attachment_id> -o <path>`。细节以 `wx <command> --help` 为准。默认输出简洁列表，Agent 必须使用 `--json`。

`biz-articles` 的 `url` 为空表示通知 / 模板类推送，没有可打开的文章链接。

占位文件夹的 `chat.kind=folded`、`is_placeholder=true`；对其查询 history/members 会返回 `folded_session`。使用 `wx sessions --include-folded --json` 补列联系人中的公众号和群，再选择具体 username。补列项没有最近会话数据时，时间和未读数为 0；该选项不推断文件夹归属。

M3 增量同步、M4 离线语音转写和 M5 MCP 已实现；本机接入说明见 `docs/integrations.md`。

## 推荐增量流程

每个 Agent 使用固定且独立的 consumer 名称。首次启动 daemon 建立当前基线，不自动导入历史；首次使用 consumer 也从 journal 当前头部开始。因此先注册 consumer，再等待新消息：

```sh
wx sync pull --consumer my-agent --limit 100 --json
# 处理 data；持久保存处理结果后，确认本次返回的 next_cursor
wx sync ack --consumer my-agent --cursor '<next_cursor>' --json
wx sync status --json
```

持续执行 pull → 处理 → ack。不 ack 会重拉同一批事件；按 `(account_id, key)` 幂等去重（account_id 从 sync status 获取）。每项为 `{seq,event,key,message}`：`message` 事件的正文在消费时在线读取；`revoked` 事件用原 key 删除或标记已同步内容。事件按 journal seq 消费，不要按 create_time 过滤，迟到消息的时间可能更早。

`message=null` 或 `meta.complete=false` 时必须检查 warnings，不能当作无消息。缺密钥的分片不会推进高水位，修复后会补读；源行已删除时会保留键并报告 `message_missing`。`chat_unknown` 表示新表尚无法解析会话，消息仍保留。`table_reset` 表示源表序列回退，该表已重新建立基线，需要 history 补数据；该警告在下一次成功 pull 中报告一次。

撤回检测仅覆盖每张表最近 50 行（可配置）。daemon 停止期间的新增消息可在重启后补齐；撤回只在旧、新 tail 重叠范围内可被发现，不能保证发现很久以前消息的撤回。首次基线之前已发生的撤回不会生成事件。

`cursor_expired` 表示位置落后于裁剪点（默认保留 50 万行）：先用 history 补齐缺失区间并按 key 去重，再执行 `wx sync reset --consumer my-agent --json` 移到当前头部。恢复期间应协调暂停处理，避免把补齐期间的新事件跳过；需要精确追赶时，先注册独立恢复 consumer 固定当前起点，再用 history 补到此起点，然后消费恢复 consumer。不要在不补数据的情况下无声 reset。`invalid_cursor` 可能由账号切换、重建基线、reset --all 或游标越界引起，核对账号后采用同样的恢复流程。

其他用法：

```sh
wx sync pull --after '<next_cursor>' --limit 100 --json  # 无状态，不读写 consumer
wx sync reset --consumer my-agent --delete --json       # 删除该 consumer
wx sync baseline --backfill-days 7 --json               # 重建当前账号 epoch 和基线，回灌近 7 天
wx sync reset --all --json                              # 仅重置当前账号，不删除其他账号数据
```

`baseline` 会清除当前账号的 journal/consumer、高水位和 tail，并使旧游标失效。其返回的 next_cursor 指向回灌起点，可传给 `pull --after` 读取回灌；在回灌后新建 consumer 仍从当前头部开始。若回灌超过 journal 上限，起点游标也会明确返回 cursor_expired，应缩小回灌窗口或用 history。

`new-messages` 保留原参数，使用内置 `__new_messages__` consumer，并在服务端生成响应后自动 ack；需要处理成功后才确认的场景应使用 sync。`watch` 保留原参数，使用独立 `__watch__` consumer，输出成功后 ack，逐批输出完整 M2 信封。两个命令只自动确认第一个暂时不可读事件之前的连续事件。收到 `auto_ack_deferred` 时，剩余事件会重拉。源行已删除的 `message_missing` 事件及撤回事件可确认，事件和已有 warning 保留在输出中。两个内置名称应留给对应命令。多个 watch 进程共享同一消费位置。

旧 JSON 状态首次启动时导入 state.db 后删除。旧时间戳只能保守重放边界秒，可能包含之前已读的消息，应按 key 去重。

可在 config.json 中加入 `"sync":{"journal_limit":500000,"tail_rows":50,"poll_ms":1500}`；正整数，poll_ms 至少 200，修改后重启 daemon。换账号目录后也须重启 daemon，确保 Keychain、查询连接和同步身份一致。

## JSON 契约

成功列表统一为 `{"data": [...], "meta": {"complete": true, "warnings": [], "sources": {}}, "next_cursor": null}`。

- 必须检查 `meta.complete`。为 false 时，warnings 会说明分片缺密钥、表读取失败、内容解码失败或语音未匹配等原因；不能把空 data 当成“没有消息”。
- `sources` 是本次实际打开的数据源及读取方式。辅助命令的新鲜度信息在 `meta.freshness`；新 consumer 的起始提示在 `meta.context`。
- sessions / unread 的每项包含 `is_placeholder`、`chat`、`unread`、`create_time`、`summary`、`sender`。联系人使用 `username`、`display_name`、`kind`；成员还含 `nickname`、`is_owner`、`contact_display_name`。
- history / timeline 的每项是 Message；sync pull / new-messages / watch 每项是同步事件；search 的每项是 `{"message": Message}`。
- Message 稳定键 `key` 是 `<分片名>:Msg_<32位哈希>:local_id` 字符串。不能只用 local_id 去重；它会跨分片、跨表重复。
- Message 始终有 `server_id`、`sort_seq`、`create_time`（Unix 秒）、`time`（本地时区 RFC3339）、`chat`、`sender`、`is_self`、`kind`、`type_code`、`sub_type`、`text`、`content`、`voice`、`attachment_id`。可空字段输出 null。
- `content` 是带 kind 标签的结构化对象。引用有被引用消息的 server_id；合并转发有 items；无法解析的 XML 保留在 raw。解压失败的原字节以 `base64:` 形式保留，并标记不完整。
- `voice.available` 表示动态枚举的 media 分片中是否找到语音数据，不表示已转写。`duration_ms` 可能为 null。

## 分页

history / search / timeline 按 `(create_time, sort_seq, shard, local_id)` 从新到旧输出。同一全局搜索中多个表的四元组完全相同时，以 table 作最终稳定区分。把 next_cursor 原样传给下一次同样的查询，直到它为 null。

游标绑定账号数据目录、已解析会话、关键词、时间窗和类型过滤；换条件时必须从第一页重查。游标不是认证凭证，也不是增量同步游标。不应解码或自行拼装。并发新增消息不改变已读页的位置；后续新消息请重新查询第一页。`--offset` 已 deprecated，仍兼容；不要与 cursor 混用。`--after` / `--before` 保留旧秒级时间边界语义，不保证同秒分页完整性。

## 错误

JSON 错误在 stdout 输出 `{"error":{"code":"...","message":"中文说明","hint":null,"details":null}}`，退出码非 0。普通模式错误在 stderr。IPC 保留同一个结构化错误对象。

| code | Agent 行为 |
|---|---|
| ambiguous_chat | 从 details.candidates 选择 username 后重试，不能任选第一个 |
| chat_not_found | 核对会话名称或 username |
| missing_key | 提示用户在本机补密钥 |
| db_open_failed | 检查源库可读性和密钥；禁止解密落盘回退 |
| permission_denied | 提示用户检查终端的完全磁盘访问权限 |
| invalid_cursor | history/search/timeline 重新从第一页查询；sync 核对账号和 epoch 后按增量恢复流程处理 |
| cursor_expired | 使用 history 补齐，再重建 consumer 基线，禁止静默跳过 |
| account_changed | 重启 daemon 后核对 sync status 中的账号身份 |
| invalid_argument | 修正参数；history/search 的 limit 范围 1–10000；sync 为 1–1000 |
| daemon_unavailable | 检查 daemon 状态与本机日志 |
| output_exists | 加 --overwrite 或更换输出路径；错误不回显完整路径 |
| output_write_failed | 检查输出目录和磁盘空间后重试 |
| source_not_found | 附件源文件未下载或已清理 |
| internal | 保留错误码，向用户报告失败 |

未知字段或未知 kind 应兼容处理，保留 raw。schema 见 `docs/schema/`。涉及真实库、Keychain 和 Unix socket 的验收由本机执行；不要尝试绕过沙箱限制。

同步事件的 `revoked: true` 表示该稳定键已撤回（journal 中有撤回事件，或实时源行已标记撤回）。原 `message` 事件回放也会带此标记，Agent 应删除或标记原消息；系统消息没有发送人时不会产生 `sender_unknown`，普通消息仍保留该诊断。

## 公众号分片缺失的完整性语义

`biz_message_N.db` 仅影响公众号会话和全局查询（无 `--in` 的 search、timeline、stats、unread）。私聊/群聊的 history 和指定会话 search 不因公众号分片缺钥而报不完整；普通 `message_N.db` 缺失仍影响所有会话。

`sync status` 保留具体公众号分片的失败状态。若 `sync pull` 批次没有公众号事件，公众号分片不可读只产生一条 `official_accounts_not_synced` 非阻断提示，不单独令 `complete=false`：**official-account messages are not synced（公众号消息未同步）**。这不表示公众号同步完整；请通过 `sync status` 检查。包含公众号事件的批次仍报告相关失败。

取钥时，已打开的数据库不会再次触发 hook；需要捕获时，请在微信登录界面启动提取，再登录。工具不会自动重启微信。`config.json.key_paths` 只记录已有密钥的相对数据库路径；sudo 无法访问登录钥匙串时以此辅助汇总，路径索引不代表密钥已重新校验。


## MCP 与 CLI 对照

MCP 启动命令为绝对路径 `wx mcp`，不需要 `--json`。所有工具的 structuredContent 和 text content 保持相同 JSON 信封，错误检查 isError 和 error.code。

| MCP tool | CLI |
|---|---|
| wx_status | doctor 摘要 + sync status + doctor --disk（不返回密钥或账号路径） |
| list_sessions | sessions --limit N [--include-folded] |
| list_contacts | contacts [--query QUERY] --limit N |
| get_chat_members | members CHAT |
| get_unread | unread --limit N |
| get_messages | history CHAT --cursor C --limit N [--since DATE --until DATE --type TYPE --transcribe] |
| search_messages | search KEYWORD [--in CHAT --since DATE --until DATE --cursor C] --limit N |
| sync_pull | sync pull --consumer NAME --limit N [--transcribe] |
| sync_ack | sync ack --consumer NAME --cursor C |
| sync_status | sync status |
| transcribe_voice | voice transcribe CHAT MSG_KEY_OR_SERVER_ID |

MCP 最多 200 条消息/约 256 KiB 信封。truncated 警告时使用 next_cursor 继续；无游标工具超限返回 response_too_large。mcp.allow_chats / deny_chats 生效时，含禁止会话的整批结果返回 chat_not_allowed，不静默省略。keychain_auth_required 时让用户在本机终端执行 `wx keychain authorize`。MCP 不提供任何取钥、sudo、reset 或 baseline 操作。

MCP 补充错误：`chat_not_allowed` 表示隐私策略拒绝整批结果，应限定允许的 chat；`response_too_large` 表示无游标结果或单条消息超过上限，应缩小查询范围；`keychain_auth_required` 需要本机终端授权，不能通过 MCP 取钥。

### 时间参数与取钥错误

接受本地时间 `YYYY-MM-DD`、`YYYY-MM-DD HH:MM`、`YYYY-MM-DD HH:MM:SS`、`YYYY-MM-DDTHH:MM`、`YYYY-MM-DDTHH:MM:SS`，以及整数 Unix 秒（绝对时间）。拒绝 `Z`、`+08:00` 等时区后缀；非法或有歧义的本地时间返回 `invalid_argument`，message 指明参数，hint 列出格式。日期型 `until` 表示当天 23:59:59，其他日期边界从当天 00:00:00 开始。

CLI 与 MCP 使用相同时间解析入口。`process_access_denied` 表示签名预检或进程访问被拒绝，请用户按 hint 检查 sudo / 签名及风险；`permission_denied` 请用户在系统自带“终端”App 中运行并确认完全磁盘访问权限。Agent 不执行 sudo 或重签。

extract 输出目录必须已存在且可写；无效或过期 attachment_id、目录不存在返回 invalid_argument，权限不足返回 permission_denied。输出采用同目录临时文件和原子 rename，失败清理临时文件。timeline 的 --cursor 不可与 --offset（包括 0）或 --after 混用，返回 invalid_argument 及 hint。

`export --json` 等同于 `-f json`，不能与 `-f markdown|txt|yaml` 混用。daemon 未运行是正常状态，下次查询自动启动。
