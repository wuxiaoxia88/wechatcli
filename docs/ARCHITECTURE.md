# wechatcli 架构与里程碑

状态：M0–M5b 已完成；M6 实现完成，本机安装与端到端验收待 Claude 执行（2026-11-12）。依据见 `docs/research/wx-cli-again.md`、`docs/research/chatme.md`。

## 1. 目标

在 macOS（Apple Silicon，微信 4.x）上提供一个独立的单二进制服务 `wx`，让任意 AI Agent 通过 **CLI** 或 **MCP (stdio)** 读取本机微信数据：

1. 解密读取：会话、联系人、群、消息（含引用/链接/文件/系统消息的结构化解析）。
2. 增量同步：可断点续传、不丢不重（至少一次 + 稳定消息键去重）。
3. 语音转文字：本地 SenseVoice，完全离线。
4. 磁盘占用有硬上界，空闲时零写入。

不做：HTTP API、launchd 常驻、Webhook、Windows/Linux 适配、微信 3.x、发消息。

## 2. 基座决策

**fork `jackwener/wx-cli-again`（Rust，Apache-2.0）**，源码导入本仓库根目录后改造。

- 复用：macOS 取钥（Mach 内存扫描 + LLDB hook）、SQLCipher 在线只读连接、分片路由、消息/XML/zstd/protobuf 解析、图片 .dat 解密、daemon + Unix socket IPC、158 个现有单测。
- 必须改掉：明文整库缓存回退、秒级时间戳增量、明文密钥 JSON、无轮转日志、只导出原始 SILK 的语音命令。
- ChatMe 只作参考（消息类型解析表、SILK 流程、v4 表结构），不移植其存储链路。

## 3. 硬约束（任何任务不得违反）

| # | 约束 | 验证方式 |
|---|---|---|
| D1 | **禁止把微信数据库解密成明文文件落盘**（整库、分片、tmp 都不行）。所有读取走 SQLCipher 只读连接，`query_only=ON`、`temp_store=MEMORY`。上游 `full_decrypt`/明文 cache 路径从服务链路中删除，不保留静默回退。 | 集成测试断言数据目录内无白名单外文件 |
| D2 | 数据目录 `~/.wechatcli/` 只允许白名单文件：`config.json`、`state.db`(+wal/shm)、`logs/`、`models/`、`daemon.pid`、`daemon.sock`。 | `wx doctor --disk` + 测试 |
| D3 | 配额：`logs/` ≤ 20MB（按大小轮转）；`state.db` 中同步日志有行数上限（默认 50 万行，约 30MB）；转写结果只存文本；`models/` 一次性约 230MB。除模型外总占用默认上限 200MB，超限时先回收再拒绝写入。 | 配额单测 |
| D4 | 空闲（微信无新消息）时不写磁盘；每条新消息的写入量与消息数成正比，与数据库大小无关。 | 压测脚本统计写入字节 |
| D5 | 不向微信数据目录写入任何业务文件。SQLite 只读打开 WAL 库时可能生成的 `-shm` 是唯一例外，M0 必须实测并记录。 | M0 报告 |
| D6 | 音频解码与转写全程在内存完成，不落 PCM/WAV/MP3 中间文件。 | 代码审查 + 测试 |
| S1 | 密钥存 macOS Keychain，不落明文文件；日志不含消息正文和密钥。 | grep + 测试 |
| S2 | 错误不得降级为“成功的空结果”；部分失败必须在响应 `meta` 中标出。 | 单测 |

## 4. 模块划分

单仓库 Cargo workspace：

```
crates/
  wx-core/        库：无 CLI/IPC 依赖
    account/      账号发现、数据目录、版本探测
    keystore/     Keychain 读写、密钥校验
    scanner/      取钥（沿用上游 macOS 实现）
    db/           SQLCipher 只读连接池、分片发现（message_N / media_N 动态枚举）
    model/        类型化 DTO：Message / Contact / Chat / Session / VoiceRef
    parse/        zstd、XML appmsg、protobuf、系统消息
    query/        history / search / sessions / contacts / members（由上游 query.rs 拆分）
    sync/         ingest（高水位扫描）、journal、consumer 游标
    voice/        VoiceInfo 读取、SILK→PCM、ASR 后端 trait、SenseVoice 实现、转写缓存
    state/        state.db schema 与迁移、配额回收
    disk/         白名单审计、配额
  wx-daemon/      后台进程：持有连接池、跑 ingest 循环、Unix socket IPC
  wx-cli/         二进制 `wx`：clap 命令、输出、`wx mcp`（stdio MCP server）
```

数据流：

```
微信加密库(只读) ──SQLCipher 只读连接──▶ wx-core::db ──▶ query / sync / voice
                                                    │
                         state.db（游标、日志键、转写文本）
                                                    │
                 wx-daemon(IPC) ◀── wx CLI ／ wx mcp(stdio) ◀── Agent
```

`wx mcp` 与 CLI 都只是 daemon 的客户端，业务逻辑全部在 `wx-core`，保证两个接口行为一致。

## 5. 增量同步设计

上游用“每会话秒级时间戳 + 严格大于”，同秒截断和迟到消息会漏。改为：

**消息稳定键** `msg_key = (account_id, shard, table, local_id)`，同时输出 `server_id`、`sort_seq`、`create_time`。

M0 真实库结论（`docs/research/m0-findings.md`）：

- 全部 807 张 `Msg_*` 表为 `INTEGER PRIMARY KEY AUTOINCREMENT`，`sqlite_sequence` 与每表 `MAX(local_id)` 完全一致。→ 高水位扫描可行且廉价。
- 同一会话的表会出现在多个分片（154 对），`local_id` 跨分片大量复用。→ 键必须含 shard；`history` 必须跨分片合并。
- `server_id` 无 0/NULL、表内唯一；`create_time` 与 `sort_seq` 表内都有重复。→ 排序键为 `(create_time, sort_seq, shard, local_id)`。

**Ingest（单写者，在 daemon 内）**

1. 变化检测：轮询各 `message_N.db` 及其 `-wal` 的 mtime/size（默认 1.5s，空闲时只做 stat，不写盘）。同时重新枚举分片目录以发现新库。
2. 对变化的分片执行一次 `SELECT name, seq FROM sqlite_sequence`，与 state.db 中保存的每表高水位比较，得到推进的表。
3. 对每张推进的表取 `local_id > high_water` 的行，把**键**（不存正文）按排序键追加到 `journal`，分配全局单调 `seq`，在同一事务内推进 `high_water`。

**消费**

- `wx sync pull --consumer <name> [--limit N] [--transcribe]`：返回 `seq > 已确认位置` 的消息（正文按键实时从微信库读取）和 `next_cursor`。
- `wx sync ack --consumer <name> --cursor <c>`：确认后才推进。未 ack 重拉会得到相同消息，即至少一次语义，消费方用 `msg_key` 去重。
- 也支持无状态用法：`wx sync pull --after <cursor>`，由调用方自己保存游标。
- 首次建立基线：高水位设为当前最大值，不回灌历史；`--backfill-days N` 可选回灌。历史消息走 `history`/`search`。
- journal 超过行数上限时裁剪最旧的行；落后于裁剪点的 consumer 得到明确的 `cursor_expired` 错误和重建基线指引，绝不静默跳过。
- 游标带 `account_id` 和 journal epoch，换账号或源库重建时判为失效。

**撤回**：2026-11-11 真机测试确认，撤回是把原消息行**原地改为** `local_type=10000` 的系统消息，`local_id` 不变，不产生新行（发出的消息为 61，撤回后 61 变为系统消息，序列中无空号）。因此高水位扫描看不到撤回。M3 需要对每张活跃表最近 N 行（默认 50）记录 `(local_id, local_type)`，在该表所在分片变化时比对，发现变为 10000 的行就发出 `revoked` 事件（携带原 `msg_key`）。消费方应据此删除或标记已同步的原消息。

**实测补充**：
- 只在 WAL 中、尚未 checkpoint 的新消息可以被只读连接读到（约 1 分钟内的消息已验证可见）。
- 会话的新消息可能写进另一个分片中**新建**的表（文件传输助手的新消息 `local_id` 从 1 开始），ingest 必须把 `sqlite_sequence` 中新出现的表当作高水位为 0 的表处理，不能只看已知表。

## 6. 语音转写设计

1. 消息查询输出 `voice: {server_id, duration_ms}`；按 `server_id` 在**动态枚举**的所有 `media_*.db` 的 `VoiceInfo` 中取 `voice_data`（上游硬编码了 media_0..3）。
2. SILK v3 → 16kHz 单声道 PCM（内存）。M0 实测全部 1131 条 `voice_data` 均以 `0x02` + `#!SILK_V3` 开头（腾讯变体，解码前需去掉首字节）；语音消息按 `server_id = svr_id` 的匹配率 99.8%，未匹配的必须在响应中标出，不得静默。
3. ASR 后端 trait；默认实现为 sherpa-onnx + SenseVoice-small（int8）。模型用 `wx asr install` 一次性下载到 `~/.wechatcli/models/`，校验 SHA256。
4. 结果写入 `state.db.transcripts`，键为 `(account_id, server_id, model_id)`，只存文本和元数据；重复请求直接命中。
5. 入口：`wx voice transcribe <chat> <local_id|server_id>`、`history/sync pull --transcribe`（把语音消息正文替换为转写文本）、MCP `transcribe_voice`。转写任务走有界队列，可取消。

SILK 解码库和 sherpa-onnx 的 Rust 绑定选型由 M4 的前置调研确定，要求：静态链接进单二进制、arm64 macOS 可构建、许可证兼容 Apache-2.0。

## 7. 对外接口

**CLI**（均支持 `--json`，JSON 为稳定 schema）

```
wx init | doctor [--disk] | key {extract,list}
wx sessions | contacts | members <chat> | unread
wx history <chat> [--since --until --limit --cursor --transcribe]
wx search <kw> [--in <chat>]
wx sync {pull,ack,status,reset}
wx voice transcribe … | wx asr {install,status}
wx attachments / extract（沿用上游图片能力）
wx mcp            # stdio MCP server
wx daemon {status,stop,logs}
```

**MCP tools**（stdio，官方 Rust SDK `rmcp`）

| tool | 说明 |
|---|---|
| `wx_status` | 账号、密钥完整性、数据新鲜度、磁盘占用 |
| `list_sessions` / `list_contacts` / `get_chat_members` / `get_unread` | 基础查询，带分页 |
| `get_messages` | 按会话 + 时间范围/游标分页，可选 `transcribe` |
| `search_messages` | 关键词搜索 |
| `sync_pull` / `sync_ack` | 增量同步 |
| `transcribe_voice` | 单条语音转写 |

所有响应统一为 `{data, meta:{complete, freshness, warnings[]}, next_cursor?}`；stdout 只输出协议内容，日志走文件。

## 8. 里程碑

每个里程碑一份 codex 任务书（`docs/tasks/Mx.md`），完成后由 Claude 验收，通过才进入下一个。

| 里程碑 | 内容 | 验收要点 / 状态 |
|---|---|---|
| **M0 可行性** | 装 Rust；导入上游源码并构建；在本机微信 4.2.0 上跑通 `init`（需用户执行 sudo 一步）；用真实库核实：表是否 AUTOINCREMENT、`local_id`/`server_id`/`sort_seq` 语义、只读连接读 WAL 的行为与 `-shm` 落盘、VoiceInfo 结构。产出 `docs/research/m0-findings.md`（只写结构和统计，不含聊天内容）。 | 上游测试通过；能读到最新消息；findings 回答全部问题  已完成。 |
| **M1 重构 + 磁盘治理** | 拆 workspace；删除明文缓存链路（D1）；数据目录白名单与配额（D2/D3）；日志轮转；密钥迁 Keychain（S1）；`wx doctor --disk`；合成 SQLCipher 测试库夹具（含 WAL + 活跃写者）。 | 约束 D1–D5、S1 的测试全绿；真实库查询结果与 M0 基线一致  已完成。 |
| **M2 类型化查询** | DTO 化输出，稳定 JSON schema；`msg_key`/`server_id` 全量输出；消除吞错（S2）；游标分页。 | schema 快照测试；错误注入测试  已完成。 |
| **M3 增量同步** | state.db、ingest、journal、consumer、`wx sync *`、撤回处理、新分片发现、游标失效。 | 合成库上：同秒批量、迟到消息、WAL-only、新分片、崩溃重启、未 ack 重拉，均不丢不重；空闲零写入（D4）  已完成。 |
| **M4 语音转写** | 选型调研 → SILK 解码 → SenseVoice → 缓存 → CLI。 | 真实语音转写可读；无中间文件（D6）；重复请求命中缓存  已完成。 |
| **M5 MCP** | `wx mcp` stdio server、全部 tools、SKILL.md 与各 Agent 接入示例。 | MCP 协议一致性测试；用 Claude Code 实际接入跑通  已完成。 |
| **M6 打包** | release 构建、安装脚本、README、端到端验收脚本（含 24h 磁盘占用观测）。 | 全新环境按 README 可装可用  实现完成；本机验收未验证。 |

## 9. 主要风险

1. **微信 4.2.0 取钥是否可用**：上游未给出小版本兼容矩阵，这是 M0 的首要验证项；不通则先修取钥再做其他。
2. **只读连接读活跃 WAL 的一致性**：依赖 SQLCipher 原生 WAL 支持；微信未运行、`-shm` 缺失时的行为待 M0 实测。
3. **sherpa-onnx 静态链接体积与构建复杂度**：M4 前置调研决定是静态链接还是随包附带 dylib。
4. **上游许可链**：仓库声明 Apache-2.0，但其前身曾被 DMCA；公开分发前需另行确认，自用不受影响。

## 10. 实现确认与最终交付状态

- M1a/b、M2b/c/d、M3b/c、M5b 均已完成；具体本机验收见对应 docs/reports。
  M6 打包、脚本和文档完成；真实安装/卸载与 24h 观测未验证，由 Claude 本机执行。
- journal schema v2 使用账号/来源字典与整数键；10000 条合成消息增量
  176128 B，即 17.6128 B/行，50 万行线性估计约 8.40 MiB。
  不代表完整 state.db 大小；撤回索引、tail、WAL、碎片与多账号另占空间。
- 实现白名单除 D2 所列，还需 daemon.lock、daemon.status 和临时 pending_keys.json。
  后者为既有 sudo 提取交接文件，普通用户成功迁移 Keychain 后删除，不作长期密钥存储。
  这是当前实现与 S1 字面“无明文文件”的已知差异，本次未扩展交接机制。
- 公众号 biz_message 分片对公众号和全局查询保留缺钥诊断；
  私聊/群聊定向查询忽略无关公众号分片；sync pull 无公众号事件时给出非阻断
  official_accounts_not_synced，sync status 保留所有 ingest 错误。
- Keychain -25300 视为未找到；-25308 与 -25293 映射 keychain_auth_required；
  其他状态返回 keychain_unavailable 并带 OSStatus；读取超时返回 keychain_timeout。
  后台禁止交互，普通终端 wx keychain authorize 可授权。
- sherpa-onnx 2.0.1 默认静态链接，SILK、PCM、ASR 全程内存。
  模型独立安装，FunASR 模型许可；Intel macOS 仍需独立本机验证。
- 无远程 release/npm 发布；仅本地源码安装。版本统一 0.7.0。
