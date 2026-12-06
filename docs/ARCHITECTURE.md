# wechatcli 架构与里程碑

状态：M0–M6k（v0.7.0）已完成并通过本机端到端验收；正在推进 **v0.8.0（M7–M10）** 全面升级：性能与资源治理、Windows 全面支持、PaddleOCR 离线图片识别（方案 A）、以及 macOS 零修改官方微信取钥方案。依据见 `docs/research/wx-cli-again.md`、`docs/research/chatme.md`。

## 1. 目标

在 **macOS（Apple Silicon，微信 4.x）** 与 **Windows（x86_64，微信 4.x）** 上提供一个独立的单二进制服务 `wx`，让任意 AI Agent 通过 **CLI** 或 **MCP (stdio)** 读取本机微信数据：

1. 解密读取：会话、联系人、群、消息（含引用/链接/文件/系统消息的结构化解析）。
2. 增量同步：可断点续传、不丢不重（至少一次 + 稳定消息键去重）。
3. 语音转文字：本地 SenseVoice，完全离线。
4. 图片文字识别（OCR，v0.8 新增）：本地 PaddleOCR（PP-OCRv4/v5 ONNX，`ort` 动态加载方案 A），完全离线、全程内存解密与识别。
5. 磁盘占用有硬上界，空闲时零写入；macOS 不原地修改或重签名 `/Applications/WeChat.app`。

不做：HTTP API、launchd/Windows Service 常驻、Webhook、Linux 适配、微信 3.x、发消息。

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
| D6 | 音频解码/语音转写与图片 `.dat` 解密/OCR 推理全程在内存完成，不落 PCM/WAV/MP3 或明文 PNG/JPG 中间文件。 | 代码审查 + 测试 |
| S1 | 密钥存系统安全存储（macOS Keychain / Windows DPAPI 保护凭据），不落长期明文文件；日志不含消息正文和密钥。 | grep + 测试 |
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
- 无远程 release/npm 发布；仅本地源码安装。v0.7.0 已完成验收。

## 11. v0.8.0 升级架构与里程碑（M7–M10）

### 11.1 M7：性能、功能与资源占用优化

1. **连接租借消重**：重构 `DbCache::open_query_conn`，消除 `get()` 内部预 `open()` 后再次 `open()` 的双次 `stat` 与锁开销，支持单次租借与按分片复用 `Name2Id` 映射缓存。
2. **搜索性能治理**：
   - 在 `query::page` 中按分片级只读一次 `Name2Id`，避免同一分片下数百张 `Msg_*` 表重复加载。
   - 对带时间/类型过滤及全局关键词搜索做分片与表级元信息预剪枝，并评估优先利用 `message_fts.db`（存在且有密钥时缩小候选表集合，缺失或失败时无缝回退全表扫描，保持 S2 完整性语义）。
3. **Daemon 同步与原子性优化**：
   - `Sync` 在内存中缓存已持久化分片列表与表高水位快照，避免空闲轮询反复查询 `state.db`。
   - `Sync::baseline` 先在隔离状态/事务边界完成采集校验或提供失败恢复，避免采集失败导致旧游标不可逆损坏。
4. **推理资源复用（ASR & OCR 通用）**：
   - `voice::service::Service` 复用持久 `state.db` 连接（而非每条转写开关一次连接），并引入按 key 的并发合并（singleflight），防止并发请求对同一条语音重复解码与推理。
5. **契约与依赖清理**：
   - 清理 `crates/wx-cli/Cargo.toml` 中 M1 拆分遗留的 10 个未直接使用的 crate 依赖。
   - 为 `attachments` 补齐稳定不透明游标分页（兼容旧 `offset` 参数）。

### 11.2 M8：Windows 全面支持

1. **密钥存储（S1）**：`wx-core::keystore` 在 Windows 下实现基于 **DPAPI（`CryptProtectData` / `CryptUnprotectData`）** 的当前用户密钥库（加密密文存入 `~/.wechatcli/keys.dpapi`，仅当前 Windows 登录用户可解密，受白名单允许），保持 `KeyStore` trait 统一接口。
2. **Windows 微信 4.x 取钥器**：升级 `scanner::windows`，除传统 `x'<key><salt>'` 扫描外，补齐与 macOS 对齐的 **salt 相邻 32-byte raw key 堆扫描**、已有密钥合并与结构化错误码；Windows 无需重签名或修改微信安装包。
3. **跨平台进程锁、IPC 与文件语义**：
   - `daemon_start` 在 Windows 上通过 Named Mutex / LockFileEx 实现单实例启动预留，配合 `CREATE_NO_WINDOW` 拉起后台 daemon，接入已有 Windows Named Pipe（`\\.\pipe\wechatcli-...`）IPC。
   - `cache.rs` 与 `sync.rs` 替换 Unix 专属 `MetadataExt::ino()` / `mtime_nsec()`，采用跨平台文件指纹（Windows 使用文件大小 + 创建/修改纳秒时间与文件索引/体积组合）；`disk::atomic_write` 在 Windows 上使用 `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` 或安全替换并避免同进程临时文件名冲突。
   - `config.rs` 完善 Windows `%APPDATA%\Tencent\xwechat\config\*.ini` 及 `%USERPROFILE%\Documents\xwechat_files` 数据目录自动探测。
4. **构建与脚本**：新增 `scripts/install.ps1`、`scripts/uninstall.ps1` 及 `windows-sys` 最小特性依赖，确保 Windows 条件编译与跨平台单测完整。

### 11.3 M9：PaddleOCR 离线图片识别服务（方案 A）

1. **架构选型（方案 A）**：
   - 使用 Rust `ort`（开启 `load-dynamic` 特性，**不静态链接 ONNX Runtime**，彻底避免与 `sherpa-onnx` 静态内置 `libonnxruntime` 发生符号冲突）。
   - `wx ocr install` 按需下载并校验 **PP-OCRv4/v5 ONNX 模型**（`det.onnx`、`rec.onnx`、可选 `cls.onnx`、字符字典 `ppocr_keys_v1.txt`）及对应平台的 `onnxruntime` 动态库（macOS `.dylib` / Windows `.dll`）到 `~/.wechatcli/models/ocr/`。
2. **全内存流水线（遵守 D1/D6）**：
   - 复用 `attachment::resolver` + `attachment::decoder` 直接将加密 `.dat` 在内存中解密为原始图片字节（JPEG/PNG/WEBP/GIF/BMP），经 `image` crate 解码为 RGB 像素缓冲，全程不落盘明文图片。
   - 推理管线：DBNet 文本检测（缩放归一化 → 概率图阈值化 → 连通域/外接框提取与扩张）→ 按阅读顺序排序裁切与透视/缩放归一化 → SVTR 文本识别 + CTC 贪心解码（映射词典）。
   - 有界异步队列 + 空闲超时自动释放模型内存（`idle_seconds`）+ 同键并发合并（singleflight）。
3. **缓存与接口**：
   - `state.db` 升级至 **schema v4**，新增 `ocr_result(account_id, image_md5, model_id, text, boxes_json, avg_confidence, created_at)` 表，仅存识别文本与轻量元数据。
   - CLI：`wx ocr install | status`、`wx ocr recognize <chat> <msg_key|attachment_id>`、`wx history/sync pull --ocr`。
   - MCP：新增 `ocr_image` 工具（共 12 个工具），`get_messages` / `sync_pull` 支持可选 `ocr: true`。

### 11.4 M10：macOS 零修改官方微信取钥与 v0.8 收口

1. **绝不原地修改 `/Applications/WeChat.app`**：
   - 严禁脚本或文档默认对 `/Applications/WeChat.app` 执行原地 `codesign`，保护微信官方签名、截图功能、自动更新与 TCC 权限。
   - 新增隔离临时副本辅助脚本 `scripts/macos-temp-extract.sh`：仅在用户明确确认下将微信复制到临时隔离目录，对临时副本完成一次性取钥后，通过 `trap` 自动彻底删除临时副本，官方 `/Applications/WeChat.app` 全程只读不改。
   - 更新 `scripts/wechat-after-upgrade.sh`、`scanner/macos.rs` 错误提示、[deploy-new-mac.md](deploy-new-mac.md)、[README.md](README.md)、[AGENT_GUIDE.md](AGENT_GUIDE.md) 与 [SKILL.md](SKILL.md)。
2. **版本与收口**：workspace 版本统一升级至 `0.8.0`，更新 JSON Schema 快照与 `THIRD_PARTY_NOTICES.md`，完成全量 `fmt` / `clippy` / `test` / Python 与 Shell 测试验收。

| 里程碑 | 内容 | 状态 |
|---|---|---|
| **M7** | 性能、连接租借、搜索加速、Sync 读放大与 baseline 原子性、ASR singleflight、attachments 游标、冗余依赖清理 | 已完成 |
| **M8** | Windows 全面支持（DPAPI keystore、4.x salt-adjacent 扫描、Windows daemon/IPC/文件原子写、PowerShell 脚本） | 已实现（Windows 真机运行待 Windows 环境验收） |
| **M9** | PaddleOCR 离线图片识别（方案 A：`ort` `load-dynamic`、PP-OCRv4/v5、全内存解密、state.db v4 缓存、CLI + MCP） | 已实现（真实 ONNX 模型下载与识别待本机联网验收） |
| **M10** | macOS 零修改官方微信取钥（临时副本脚本、移除原地重签名引导）、v0.8.0 文档/Schema 收口与全量验证 | 已完成 |
