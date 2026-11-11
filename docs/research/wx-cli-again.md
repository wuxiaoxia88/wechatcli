# wx-cli-again 二次开发调研（结论先行）

调研日期：2026-11-11。范围：仅本地静态阅读 `refs/wx-cli-again`；未编译、未运行程序、未联网。下文源码路径均相对该目录，`路径:行号` 为定位依据；建议与风险推断会明确标记。运行兼容性、性能和权限成功率均未确认。

## 结论与架构建议

**建议直接 fork 改，并先抽出内部 core 库，再增加 CLI / MCP 适配层。** 当前只有一个二进制 crate，不能原样作为 Rust 库依赖；但已有完整取钥、SQLCipher 查询、分片路由、图片解密和本地 daemon，全部重写会重复大量微信格式适配工作（`Cargo.toml:12`、`src/main.rs:1`、`src/daemon/cache.rs:309`、`src/daemon/query.rs:1294`）。

- 优势：Rust 单可执行文件入口；macOS ARM64 / Intel 构建目标；无需外部 SQLCipher 服务；按库独立 raw key；在线读取消息库；daemon + 本地 JSON IPC；已有大量解析单测与 freshness 提示（`src/main.rs:9`、`Cargo.toml:29`、`.github/workflows/release.yml:30`、`src/daemon/meta.rs:1`）。
- **不能宣称零明文整库落盘**：消息查询优先在线 SQLCipher，失败自动回退整库缓存；联系人、会话及 daemon 预热本身就直接走整库缓存（`src/daemon/cache.rs:306`、`src/daemon/query.rs:229`、`src/daemon/query.rs:288`、`src/daemon/mod.rs:106`）。
- **不能直接承诺可靠断点同步**：状态是每会话秒级时间戳，严格 `>` 查询，缺少稳定复合游标、消费确认、账号隔离与重放协议；同秒截断、迟到消息有遗漏风险（`src/daemon/query.rs:3640`、`src/daemon/query.rs:3731`、`src/daemon/query.rs:3806`）。
- **语音仅有原始数据导出**：没有 SILK 解码、转写服务或任务队列；MCP / HTTP server 也未实现（`src/cli/media.rs:9`、`src/cli/media.rs:89`、`src/daemon/server.rs:9`）。
- 风险：取钥需要调试权限与可能的交互，不能把“独立运行服务”理解为无需微信登录或无需授权即可首次取钥；旧说明混有 Frida / 3.x 方案，应以当前 Rust 实现为准（`src/scanner/macos.rs:3`、`docs/macos-3x-vs-4x-decryption-guide.md:53`）。

建议新增或重构模块（设计建议，不是现有能力）：

1. `core/account`、`core/schema`：账号隔离、版本探测、数据库 schema 适配；从巨型 query 模块抽离类型化 DTO 与仓储接口。
2. `core/key_store`、`macos/key_helper`：Keychain / 加密密钥存储，独立的最小权限取钥进程；保留手动导入及缺分片诊断。
3. `core/db_reader`、`cache_policy`：所有数据库优先只读 SQLCipher；明文缓存明确开关、配额、TTL、清理与权限；不要静默全量回退。
4. `sync/discovery`、`sync/cursor`、`sync/journal`：主库 + WAL 变化检测、新分片发现、复合游标、去重、回溯补偿、持久任务日志、多消费者 ACK / replay。
5. `media/voice`、`silk_decoder`、`transcription`：消息到 svr_id 的映射、动态枚举全部 media 分库、SILK→PCM、离线转写后端、幂等任务与结果缓存。
6. `api/mcp`、`api/cli`：共用 core；MCP stdio tools / resources、分页与错误 schema、能力与完整性元数据，输出和日志严格分流。
7. `service/macos`：launchd 生命周期、健康检查、日志轮转、重启恢复、配置迁移；增加真实加密 DB/WAL、并发与故障恢复测试。

## 1. 总体架构与数据流

单 package `wx-cli 0.6.3`，Rust 2021，bin 名 `wx`；无 workspace、无 `src/lib.rs` / `[lib]` 暴露（`Cargo.toml:1`、`Cargo.toml:12`）。

| 模块 | 职责与依据 |
|---|---|
| `main` | `WX_DAEMON_MODE` 存在则启动 daemon，否则进入 CLI（`src/main.rs:9`） |
| `cli` | clap 定义、各查询命令、输出、初始化、密钥与媒体导出、watch；transport 自动启动 daemon（`src/cli/mod.rs:1`、`src/cli/transport.rs:110`） |
| `config` | 配置发现、账号库目录、密钥路径、socket / pid / log / cache 路径、sudo 用户 home（`src/config.rs:37`、`src/config.rs:146`） |
| `scanner` | 按平台扫描进程内存、匹配各 DB salt / key；macOS 额外 LLDB hook（`src/scanner/mod.rs:55`、`src/scanner/macos.rs:3`） |
| `crypto` | AES 页解密、HMAC 验证、流式整库解密、手工 WAL 回放、SQLCipher 在线打开（`src/crypto/mod.rs:17`、`src/crypto/mod.rs:139`、`src/crypto/wal.rs:16`） |
| `daemon/cache` | 在线连接及明文缓存、mtime 失效、同库互斥、key epoch、持久化缓存索引（`src/daemon/cache.rs:67`、`src/daemon/cache.rs:130`） |
| `daemon/query` | 联系人 / 群 / 消息 / 收藏 / 朋友圈 / 公众号 / 附件查询、zstd / XML / protobuf 子集解析（`src/daemon/query.rs:228`、`:1839`、`:2217`、`:5036`） |
| `daemon/meta`、`shard_meta` | 结果完整性 / 新鲜度提示；按表 min/max 时间窗做分片路由（`src/daemon/meta.rs:1`、`src/daemon/shard_meta.rs:1`） |
| `ipc`、`daemon/server` | serde Request/Response；Unix socket / Windows named pipe，单行 JSON 请求响应（`src/ipc.rs:215`、`src/daemon/server.rs:9`、`:60`） |
| `attachment` | base64url 附件 ID、资源表及 .dat 定位、图片格式检测 / 解密、平台图片 key provider（`src/attachment/attachment_id.rs:1`、`src/attachment/image_key/mod.rs:1`） |

主要数据流：

1. `init` 解析 `<account>/db_storage` → 遍历 `.db` 取 salt → 扫微信内存 / 可选 hook → 验证、合并旧有效 key → 写 `all_keys.json` 与 `config.json`（`src/cli/init.rs:59`、`:86`、`:114`、`src/scanner/mod.rs:75`）。
2. CLI → transport 确保 daemon → 本地 JSON IPC → query；daemon 启动加载 key / 联系人和分片清单（`src/daemon/mod.rs:74`、`:86`、`src/daemon/server.rs:65`）。
3. 消息查询：username → `Msg_<md5(username)>` → 多 message_N 分片时间路由 → SQLCipher 只读连接；失败则整库解密缓存 → SQL → zstd / 内容格式化 → JSON Value（`src/daemon/query.rs:1301`、`:1333`、`:1510`、`:1537`）。
4. 结果由 CLI 输出 YAML / JSON；export 输出格式化文本；附件 extract 由 daemon 直接写目标文件；voice 命令绕过 daemon 直接打开加密 media 库（`src/cli/output.rs:22`、`src/cli/export.rs:96`、`src/daemon/query.rs:5344`、`src/cli/media.rs:43`）。

### CLI 全量清单

表中 `J` = `--json`（默认 false），普通数据命令默认 YAML，JSON 为 pretty JSON，**不是表格**（`src/cli/output.rs:22`）。`n` = `-n/--limit`；S/U = `--since/--until`，日期格式 YYYY-MM-DD。全局 `--with-meta` 和隐藏 `--debug-source`；实际仅接入相关请求的命令有效，后者会暴露路径（`src/cli/mod.rs:44`、`src/cli/output.rs:16`）。clap 同时提供帮助及顶层版本参数（`src/cli/mod.rs:43`）。

| 命令 | 参数（括号为默认） | 输出 / 定义依据 |
|---|---|---|
| `init` | `--force`、`--hook-seconds <u64>`（未指定使用扫描器默认；0 禁用 hook） | 人类可读进度 / 诊断；`src/cli/mod.rs:58`、`src/cli/init.rs:76` |
| `sessions` | n(20)、J | 会话 wrapper；`src/cli/mod.rs:68` |
| `history <chat>` | n(50)、`--offset`(0)、S/U、`--after`、`--before`、`--type`、J | messages/meta wrapper；after=严格更旧，before=严格更新；`src/cli/mod.rs:77` |
| `search <keyword>` | 可重复 `--in <chat>`、n(20)、S/U、`--type`、J | 搜索 wrapper；`src/cli/mod.rs:105` |
| `contacts` | `-q/--query`、n(50)、J | 联系人数据；`src/cli/mod.rs:127` |
| `export <chat>` | S/U、n(500)、`-f/--format`(markdown，另 txt/json/yaml)、`-o/--output` | 默认 stdout，指定路径则写文件；`src/cli/mod.rs:139`、`src/cli/export.rs:90` |
| `unread` | n(20)、`--filter`（逗号多选 all/private/group/official/folded）、J | 未读会话 wrapper；`src/cli/mod.rs:159` |
| `members <chat>` | J | 群成员数据；`src/cli/mod.rs:172` |
| `new-messages` | n(200)、J | count/messages/new_state/meta；`src/cli/mod.rs:180`、`src/daemon/query.rs:3859` |
| `stats <chat>` | S/U、J | 统计 wrapper；`src/cli/mod.rs:189` |
| `favorites` | n(50)、`--type`(text/image/article/card/video)、`-q/--query`、J | 收藏数据；`src/cli/mod.rs:203` |
| `sns-notifications` | n(50)、S/U、`--include-read`、J | 朋友圈通知；`src/cli/mod.rs:219` |
| `sns-feed` | n(20)、S/U、`--user`、J | 本地朋友圈时间线；`src/cli/mod.rs:237` |
| `biz-articles` | n(50)、`--account`、S/U、`--unread`、J | 本地公众号文章；`src/cli/mod.rs:255` |
| `sns-search <keyword>` | n(20)、S/U、`--user`、J | 本地朋友圈搜索；`src/cli/mod.rs:276` |
| `attachments <chat>` | 可重复 `--kind`(image/img，仅图片)、n(50)、`--offset`(0)、S/U、J | attachment_id/meta 等；`src/cli/mod.rs:296` |
| `extract <attachment_id>` | 必填 `-o/--output`、`--overwrite`、J | 写图片本体，stdout 返回路径 / 大小 / decoder 报告；`src/cli/mod.rs:320`、`src/daemon/query.rs:5351` |
| `doctor` | J、`--fix` | 文本或 JSON 诊断，fix 的声明是打印修复建议命令；`src/cli/mod.rs:339` |
| `key extract` | `--hook-seconds` | 取钥进度文本；`src/cli/mod.rs:391` |
| `key list` | J、`--show-secrets` | 默认文本列表及 key 预览，JSON 为 keys/missing 等；`src/cli/mod.rs:396`、`src/cli/key_cmd.rs:72` |
| `key set <db> <enc_key>` | db 相对路径，enc_key 为 64 位 hex | 写 key 并尝试热重载，文本确认；`src/cli/mod.rs:404`、`src/cli/key_cmd.rs:166` |
| `timeline` | n(50)、`--offset`(0)、S/U、`--after`（更旧）、`--type`、J | 多会话合并数据；`src/cli/mod.rs:353` |
| `watch` | `--interval`(1500ms，运行时最低 200ms)、n(50)、J | 默认逐条单行摘要；J 为每批 pretty JSON 数组，非 NDJSON / 单个完整 JSON 文档；`src/cli/mod.rs:371`、`src/cli/watch.rs:69`、`:133` |
| `media voice <svr_id>` | `--chat`、必填 `-o/--output` | 原始语音文件 + 文本确认，无 J；`src/cli/mod.rs:415`、`src/cli/media.rs:89` |
| `daemon status` | 无 | 文本运行状态；`src/cli/mod.rs:430`、`src/cli/daemon_cmd.rs:14` |
| `daemon stop` | 无 | 文本停止结果；`src/cli/mod.rs:432`、`src/cli/daemon_cmd.rs:33` |
| `daemon logs` | `-f/--follow`、`-n/--lines`(50) | 原始日志文本（follow 是日志 tail，不是消息 tail）；`src/cli/mod.rs:434`、`src/cli/daemon_cmd.rs:44` |

`--type` 接受 text/image/voice/video/card/sticker/location/link/file/appmsg/call/system/revoke 及数字 code，不是封闭枚举；校验复用 history 类型解析（`src/cli/mod.rs:31`）。SKILL 的“所有命令默认 YAML”概括不准确，上表以代码为准（`SKILL.md:112`）。

## 2. macOS 支持、权限及跨平台占比

- 目标是 **微信桌面 4.x / SQLCipher 4**，不是完整的 3.x / 4.x 双栈。3.x 对比文档介绍 SQLCipher 3、1024 页，但 Rust 解密常量固定 4096 页 / 80 reserve / SHA512，查询使用 4.x 表结构；3.x 可用性未确认，不能视为已支持（`Cargo.toml:5`、`src/crypto/mod.rs:17`、`src/daemon/query.rs:237`、`docs/macos-3x-vs-4x-decryption-guide.md:7`）。
- 支持 macOS Apple Silicon / Intel 的声明及 release 构建目标存在；未看到按微信具体 build 的可执行兼容矩阵，具体 4.x 小版本成功率未确认（`SKILL.md:23`、`.github/workflows/release.yml:30`）。
- 取钥：Mach `task_for_pid` → `mach_vm_region` / `mach_vm_read` 扫内存，搜索 `x'<key><salt>'` 或 salt 邻接 raw key；再验证第一页。冷分片补充 LLDB attach，CommonCrypto 断点读取寄存器 / 指针中的 AES key，按 DB HMAC 匹配；默认 hook 45 秒（`src/scanner/macos.rs:3`、`:70`、`:109`、`:378`、`:437`、`:645`）。
- 当前 Rust 路径**没有 Frida 依赖，也没有 dylib 注入实现**；LLDB 是外部进程与生成的 Python hook，不是 dylib 注入（`src/scanner/macos.rs:470`、`:508`、`:606`、`Cargo.toml:16`）。对比文档中的 Frida 是其他方案说明，不代表本工具运行要求（`docs/macos-3x-vs-4x-decryption-guide.md:57`）。
- 仓库明确说无需关闭 SIP，无需预先重签微信；`codesign` 用于检查签名。官方 Hardened Runtime 包推荐本机 GUI Terminal + sudo + 开发者工具 TCC；部分官网 ad-hoc 包可用户态 LLDB；这些是仓库声明，实际 macOS / 微信组合是否授权成功未确认（`README.md:127`、`:153`、`src/scanner/macos.rs:282`、`:323`、`:504`）。
- 首次取钥需微信运行且登录，冷分片需用户打开对应聊天触发；日常查询无需 sudo，也不要求微信持续运行。需 LLDB 时要 Xcode Command Line Tools；未发现明确强制“完全磁盘访问”、辅助功能或录屏权限的实现检查，这些权限是否在用户具体环境需要：未确认（`SKILL.md:24`、`:75`、`:97`、`src/scanner/macos.rs:471`）。
- init 扫描后 setgid/setuid 降权，sudo 路径 umask 077，迁移 home 下旧 root 文件并收紧权限；非 root 路径直接返回，故不能把 0600 当作所有写钥路径均有的保证；`key set` 直接 write 无独立 chmod（`src/cli/init.rs:103`、`:312`、`:325`、`:334`、`src/cli/key_cmd.rs:170`）。
- 密钥为明文 hex JSON，通常 `~/.wx-cli/all_keys.json`；配置搜索 cwd → 可执行文件目录 → 用户 home，已有配置可覆盖 keys_file；init 实际固定写“配置同目录/all_keys.json”，与自定义 keys_file 存在不一致风险。sudo home 用 SUDO_USER 解析（`src/config.rs:53`、`:118`、`:165`、`src/cli/init.rs:64`、`:181`）。未实现 Keychain。
- 占比口径：静态物理行（含注释 / 单测）`src/**/*.rs` 共 16,973 行；Linux 专用文件 137+11=148 行（0.87%），Windows 专用文件 169+238=407 行（2.40%），合计 555 行（3.27%）。依据文件范围 `src/scanner/linux.rs:1–137`、`src/attachment/image_key/linux.rs:1–11`、`src/scanner/windows.rs:1–169`、`src/attachment/image_key/windows.rs:1–238`。
- 上述不是所有平台专属代码的精确占比：共享文件仍含 cfg Windows / Linux 分支，实际比例略高、未精确拆分；macOS 专用两文件 869+423=1,292 行（7.61%）。主体查询 / crypto 可复用（`src/scanner/mod.rs:55`、`src/config.rs:207`、`src/cli/transport.rs:154`、`src/daemon/server.rs:80`）。Linux 的 V2 图片 key 明确未实现（`src/attachment/image_key/mod.rs:8`）。

## 3. 解密机制、WAL 与磁盘占用

**双路径混合设计，不是纯内存 / 自定义 VFS，也不是所有库一律在线读取。**

- `open_query_conn` 优先 `sqlite3_key` + SQLCipher READ_ONLY / NO_MUTEX，query_only 后 probe sqlite_master，raw key 不走密码 KDF，必要时试 key+salt；由 SQLCipher 页级透明读取加密库（`src/crypto/sqlcipher.rs:13`、`:21`、`:27`、`:48`）。未见自定义 VFS。
- 在线连接失败自动 `get_with_mode`，返回普通 SQLite 明文缓存连接。另有多个调用直接 `db.get`，包括 contact、session、sns 预热和 message_resource，**即使在线路径可用仍会落盘这些库**（`src/daemon/cache.rs:337`、`src/daemon/mod.rs:90`、`src/daemon/query.rs:5277`）。
- 全量解密是逐页流式读写，不把整库装进内存，但会生成整库明文文件；页大小 4096、AES-256-CBC、reserve 80；第一页有 salt / SQLite header 特殊处理；key 验证优先 HMAC-SHA512，也允许解密页头结构兜底（`src/crypto/mod.rs:17`、`:35`、`:69`、`:139`）。
- 缓存策略：DB 与 WAL mtime 都相同复用；仅 WAL 变更先复制整份明文库到 `.tmp` 再 apply_wal；主 DB 变更重做 full_decrypt + apply_wal；最后 probe + 原子 rename。所谓“WAL 增量”**仍有整库复制 IO 和临时额外磁盘**，并非只拷贝新增页（`src/daemon/cache.rs:446`、`:531`、`:543`、`:580`）。
- 同分片互斥与 key epoch 防旧 key 产物提交；Unix rename 后旧连接仍持旧 inode，峰值可能超过“当前库+tmp”两份，取决于并发读者（`src/daemon/cache.rs:130`、`:158`、`:254`）。
- 在线 WAL 交给 SQLCipher / SQLite 原生处理；是否在特定系统创建/写入源目录 `-shm` 或 SQLite 临时排序文件，未确认；代码未显式配置 memory temp_store / immutable，因此不能保证读取全过程绝对零额外落盘（`src/crypto/sqlcipher.rs:21`）。
- 手工 WAL：一次性读全 WAL 入内存；按 32B header、24B frame header + 4096B 页，校验 frame salt 和页号范围，解密后随机覆盖缓存；pgno=1 按普通页解密（`src/crypto/wal.rs:16`、`:21`、`:44`、`:64`）。
- **一致性缺口（代码判断）**：手工回放未校验 WAL magic / checksum / 页 HMAC，未按 commit_pgcnt 截断到最后提交事务，也未按最终页数收缩 DB；并发源库与 WAL 读取无一致快照握手。因此不能等同 SQLite 的完整事务恢复，活跃库与损坏 WAL 的行为未确认（`src/crypto/wal.rs:26`、`:39`、`:50`、`src/crypto/mod.rs:35`）。

### 应用运行时全部显式落盘点及增长特性

下表范围为 Rust 应用正常路径；目录创建、chmod/chown 一并考虑。安装 / 构建 / 单测会写其他目录，但本次均未执行。SQLite 库内部潜在 sidecar 另见上文。

| 位置 | 内容 / 生命周期 / 增长 | 依据 |
|---|---|---|
| 配置目录 `config.json` | init 覆写小配置；优先已有 cwd / exe 配置，否则 ~/.wx-cli | `src/cli/init.rs:186`、`:387` |
| 配置同目录 `all_keys.json`；或配置 `keys_file` | init / key set 覆写明文 key 集合；随分库数增长，非 append 日志 | `src/cli/init.rs:64`、`:124`、`src/cli/key_cmd.rs:170` |
| `~/.wx-cli/cache/<md5(rel_key)>.db` | 每相对库一份明文副本，按库大小增长；不是每轮新增快照；无总配额 / TTL / LRU | `src/config.rs:199`、`src/daemon/cache.rs:349`、`:446` |
| 同目录 `<hash>.db.tmp` | 全量解密或整库复制+WAL 的中间产物，成功 rename；下次同库重建先删旧 tmp；错误/崩溃可能遗留 | `src/daemon/cache.rs:138`、`:543`、`:597` |
| `cache/_mtimes.json`、`_mtimes.json.tmp` | 缓存索引，temp+rename 覆写，随缓存条目数增长 | `src/config.rs:203`、`src/daemon/cache.rs:414` |
| `~/.wx-cli/shard-meta.json`、`shard-meta.json.tmp` | 分片 × 会话表时间范围 / 缺表列表，覆写；无已删分片回收机制保证 | `src/daemon/shard_meta.rs:13`、`:24`、`:65` |
| `~/.wx-cli/last_check.json` | new-messages 会话时间戳，覆写；这里直接 dirs::home_dir，sudo 下与 cli_dir 可能不一致 | `src/cli/new_messages.rs:7`、`:32` |
| `~/.wx-cli/watch_state.json` | watch 会话状态，覆写；无账号 / 消费者 namespace，随会话数增长 | `src/cli/watch.rs:12`、`:33` |
| `~/.wx-cli/daemon.log` | stdout/stderr **append，无轮转 / 上限**，是明确可随时间无限增长点 | `src/config.rs:195`、`src/cli/transport.rs:125` |
| `~/.wx-cli/daemon.pid`、`daemon.sock`、`.daemon_probe` | pid 小文件、socket 节点、可写性探针；探针即删，正常退出清理 pid/socket，非内容累积 | `src/cli/transport.rs:89`、`:196`、`src/daemon/mod.rs:202` |
| 系统临时目录 `wx-cli-hook-<pid>/{wx_hook.py,keys.txt,done}` | hook 脚本、去重后的候选 raw key、完成标记；目录0700/key0600；正常尾部清理，早退/崩溃可能残留 | `src/scanner/macos.rs:474`、`:486`、`:574`、`:627`、`:675` |
| 用户指定 export / extract / media voice 路径 | 明文聊天、图片、原始语音；按请求文件数 / 内容增长，不自动清理；extract 有 overwrite 保护，voice 直接覆写 | `src/cli/export.rs:96`、`src/daemon/query.rs:5262`、`:5344`、`src/cli/media.rs:89` |

补充：`Config.decrypted_dir` 默认配置同目录/decrypted，但当前 daemon 实际使用全局 cache_dir，没有看到生产路径向该配置目录输出解密库，不能据名称估算占用（`src/config.rs:66`、`src/daemon/cache.rs:94`）。

清理：key reload 删除已知旧/新 key 对应缓存和 tmp；启动可删除 key 不匹配缓存；正常 daemon stop 仅清 pid/socket，**不会清空明文缓存**（`src/daemon/cache.rs:205`、`:368`、`src/daemon/mod.rs:202`）。因此固定分片不会按轮询次数无限复制，但源库扩张、新分片/孤儿文件会累积；无统一 GC。缓存仅按 rel_key 哈希，未包含账号/源路径，切账号的命名空间隔离需要重做（`src/daemon/cache.rs:349`）。

## 4. 增量能力与断点同步缺口

- 有 `watch`、`new-messages`、S/U、history 的 after/before、timeline after；没有消息 tail 子命令，`daemon logs -f` 仅追日志（`src/cli/mod.rs:77`、`:179`、`:352`、`:370`、`:434`）。
- watch 定时轮询 **session.db / -wal / -shm 最大 mtime**，默认1.5秒，变化后 Request::NewMessages；不是 FSEvents，也不是 WAL 订阅；底层缓存单独检查每库 DB/WAL mtime（`src/cli/watch.rs:55`、`:96`、`src/daemon/cache.rs:471`）。
- new-messages 状态 `{username: timestamp}`；先读取 SessionTable.last_timestamp，只有严格增大的会话才查消息表 `create_time > since`；首次 / 新会话只回看24小时；全局时间升序截断，已返回会话推进到返回最大 ts，后续被完全截断会话保留旧 ts，首次完全截断会话直接推进到 session ts（`src/daemon/query.rs:3606`、`:3636`、`:3673`、`:3729`、`:3809`）。
- watch 无旧状态时调用一次 new-messages 建 baseline，但忽略该次 messages，再保存 new_state；状态在输出前保存。故初始化不保证回补历史，输出失败 / 消费者未提交也可能已推进（`src/cli/watch.rs:78`、`:115`、`:123`）。new-messages 同样在输出前保存，保存失败还被忽略（`src/cli/new_messages.rs:54`）。
- 多分库：从 keys 收集 message/message_N.db（排除 fts/resource），同一会话可能跨多库；按 username MD5 定表，按主库 mtime 排序、按每表 min/max 路由，查询后跨库合并（`src/daemon/mod.rs:17`、`:86`、`src/daemon/query.rs:1290`、`:1426`）。缺 key 新库仅告警，需重新取钥 / reload 更新清单（`src/daemon/mod.rs:123`、`src/daemon/server.rs:400`）。
- **WAL-only 路由缺口（推断）**：分片 meta 使用主 `.db` mtime，不含 `-wal`；若主库不变而 WAL 新增消息或新表，旧时间窗 / missing_tables 可在打开 SQLCipher 前跳过分片，即使 watch 已被 session WAL 唤醒也可能漏读（`src/daemon/query.rs:1317`、`:1322`、`src/daemon/shard_meta.rs:83`、`:109`）。

稳定键判断：

| 字段 | 当前实现与可用性 |
|---|---|
| `local_id` | history 输出，但附件模块明确记录同 chat 内可复用，单独不能唯一（`src/daemon/query.rs:1557`、`src/attachment/attachment_id.rs:9`） |
| `server_id / svr_id` | voice 按 svr_id 定位，但普通 history/new-messages 查询未选该列，无法从现有输出直接串联语音；是否所有消息均有稳定非零 svr_id：未确认（`src/cli/media.rs:63`、`src/daemon/query.rs:1510`、`:3729`） |
| `create_time` | 秒级时间用于排序和游标，不唯一；同秒截断后严格 > 会漏剩余行（`src/daemon/query.rs:3731`、`:3806`） |
| `sort_seq` | FTS content 表读取并用于内部命中信息，但没有作为通用持久游标或输出主键；全局唯一性未确认（`src/daemon/query.rs:732`、`:873`） |
| 复合定位 | 附件使用 `(chat, local_id, create_time)`，作者称资源行最小定位集；不能据此证明所有消息全局唯一，跨账号/分片迁移稳定性未确认（`src/attachment/attachment_id.rs:9`、`:55`） |

必须补齐：以账号+源库身份+会话+可验证行标识建立消息键；验证 svr_id / sort_seq 语义，复合排序解决同秒分页；保留去重窗口处理迟到/历史回补；每消费者独立游标和 ACK 后提交；新库/key 自动发现；schema/源库重建识别；完整性错误不可降级为空成功。现状 new-messages 甚至不输出 local_id，且部分 SQL 错误 / 行错误吞掉后仍构造状态（`src/daemon/query.rs:3747`、`:3766`）。

## 5. 数据覆盖与多媒体

| 数据 | 实现程度与边界 |
|---|---|
| 联系人 | contact 表 username/nick_name/remark/verify_flag，备注优先昵称，再 username；内存 Names，启动或 reload 更新（`src/daemon/query.rs:228`、`src/daemon/server.rs:400`） |
| 群与会话 | SessionTable 最近会话 / 未读；群成员、群昵称、稳定 sender_username 等身份字段；群昵称从扩展 buffer 解析，非只按展示名归因（`src/daemon/query.rs:280`、`:1719`、`:2035`、`:2161`、`:3388`） |
| 文本与压缩 | message_content 可 TEXT/BLOB；WCDB_CT_message_content==4 时 zstd 解包，失败回退 UTF-8 lossy；没有解压大小上限保证（`src/daemon/query.rs:2210`） |
| 图片 | 消息正文仅占位 `[图片] local_id=...`；attachments→不透明ID→message_resource→本地 msg/attach/.dat→解密文件（`src/daemon/query.rs:2317`、`:5026`、`:5245`） |
| 语音 / 视频 | 消息摘要仅 `[语音]` / `[视频]`，不是转写或视频正文提取（`src/daemon/query.rs:2318`） |
| 文件 / 链接 / 引用 | appmsg XML DOM + legacy 回退；文件元信息、链接 URL、引用原文、合并转发摘要；文件/视频没有通用 extract 入口（`src/daemon/query.rs:2375`、`:2433`、`:2461`、`:2551`、`:5367`） |
| 系统 / 撤回 / 其他 | 系统与撤回 XML 摘要；表情/通话占位，卡片/位置有类型分类，不代表所有类型都被结构化完整解析（`src/daemon/query.rs:2254`、`:2314`、`:2343`） |
| protobuf | 自写 varint / length-delimited 字段读取及启发式群昵称识别，非带完整 .proto schema 的通用解析器；不应理解成全消息 protobuf 完整覆盖（`src/daemon/query.rs:1839`、`:1858`、`:1966`、`:2035`） |
| 额外覆盖 | 收藏、朋友圈通知/本地 feed/搜索、公众号推送；仅本地缓存，朋友圈 media 元信息不代表已下载本体（`src/daemon/query.rs:3867`、`:4177`、`:4366`、`:4538`、`:4782`） |

语音重点：`media voice` 从 `VoiceInfo.voice_data` 按 svr_id 导出，代码仅硬编码 media_0 至 media_3；chat 过滤失败还回退只按 svr_id 查询。只是原始字节 write，没有验证 SILK header、没有 SILK→PCM、没有 ASR / Whisper / 系统听写后端。超出 media_3 的分库、chat_name_id 与传入 username 的 schema 对应、所有语音格式兼容性均未确认（`src/cli/media.rs:17`、`:61`、`:85`、`Cargo.toml:16`）。

图片重点：legacy 单字节 XOR、V1 固定 AES key、V2 AES-128-ECB(PKCS7)+raw+XOR 三段都有实际分发与解码；V2 代码中仍有“骨架/尚未填充”的过时注释和错误文案，不能以注释断言未实现（`src/attachment/decoder/mod.rs:48`、`src/attachment/decoder/v2.rs:13`、`:62`）。macOS V2 key 从磁盘 statistic 文件名 uin 与 wxid 派生，或枚举 2^24 fallback，XOR 来自 uin 低8位；不额外扫进程。Linux provider 未实现；输出可能为 wxgf/HEVC 而非标准 JPG，未提供自动转码（`src/attachment/image_key/mod.rs:3`、`src/attachment/decoder/mod.rs:80`）。

## 6. Agent 接入与服务形态

- **已有 daemon**：同一 wx 二进制加环境变量启动，Unix setsid 脱离终端；首次 CLI 查询自动拉起。只有 daemon status/stop/logs，未提供 launchd 安装或独立 start 子命令（`src/main.rs:10`、`src/cli/transport.rs:138`、`src/cli/mod.rs:427`）。
- **没有现成 MCP / HTTP server**：server 是本地 socket / named pipe，一连接读取一行 JSON 并返回一行，Request/Response 是自定义 serde 协议，没有 MCP initialize/tools/list、JSON-RPC 或 HTTP listener；响应有 ok/error 与 flatten data（`src/daemon/server.rs:9`、`:60`、`src/ipc.rs:215`）。
- socket 设置0600，适合同用户 Agent 调 CLI；现有 IPC 不是可以直接填入 MCP 配置的 server（`src/daemon/server.rs:28`）。
- `SKILL.md` 是 Agent 的操作说明：按微信查询触发，指导安装/init、推荐 `doctor --json` / `key list --json`、缺分片统一 key extract hook；说明 chat_type / sender 稳定身份、wrapper 和 freshness 警告，Agent 不能把局部/过期结果当全量（`SKILL.md:8`、`:99`、`:143`、`:156`、`:158`）。
- `AGENTS.md` / `CLAUDE.md` 是开发约定：改 Rust 后 cargo check、跨平台检查、版本修改更新 lock、提交后 push；CLAUDE 还要求 IPC 两端使用同库同API。这不是用户数据 API 契约，文档里 msvc / gnu 检查目标也存在差别（`AGENTS.md:3`、`:29`、`CLAUDE.md:13`、`:29`、`:39`）。本次仅在其目录外写调研文档，不改 Rust，不触发这些构建/提交操作。

## 7. 代码质量、依赖、构建与活跃度

- 静态扫描有 **158 个 `#[test]` / `#[tokio::test]`**（按属性计数，未执行），涵盖 crypto 短读、key 匹配、cache 命中/WAL/epoch 并发、SQL/群昵称/引用/zstd/朋友圈/附件 ID 等（`src/crypto/mod.rs:217`、`src/daemon/cache.rs:754`、`:866`、`:1084`、`src/daemon/query.rs:2705`、`:3156`、`:5529`、`src/attachment/attachment_id.rs:107`）。
- 测试强度边界：cache 的若干 WAL 测试只用31字节 noop WAL，不能证明真实事务恢复；未看到端到端真实微信取钥/活跃加密 WAL/ASR 测试（`src/daemon/cache.rs:780`、`:1096`）。没有编译或运行，测试是否通过未确认。
- CI 只有 release workflow：tag / workflow_dispatch 触发，check job 实际仅 Linux target，再构建五平台；没有 cargo test 步骤。CLAUDE 所描述 check 多平台与实际 workflow 不一致，不能据文档声称 CI 全覆盖（`.github/workflows/release.yml:3`、`:12`、`:30`、`:82`、`CLAUDE.md:58`）。
- 错误处理大量 anyhow Result/Context，CLI 报错退出1，IPC 有 ok/error；也大量 `unwrap_or_default`、`.ok()`、filter_map 丢坏行，部分错误变空数据。面向可靠同步需改为可观测的 partial/error 状态，避免成功空结果（`src/cli/mod.rs:444`、`src/ipc.rs:234`、`src/daemon/query.rs:1532`、`:3747`）。
- 可扩展性：平台扫描与图片 provider 边界清楚；但 query.rs 6,052 行（含大量单测），查询/解析/业务输出耦合于 serde_json::Value；公开函数仍处于私有 bin 模块，没有稳定库 API；需要先内部模块化（`src/main.rs:1`、`src/daemon/query.rs:228`、`src/attachment/image_key/mod.rs:35`）。

关键直接依赖（准确版本约束以 Cargo.toml 为准）：

| 类别 | 依赖 | 依据 |
|---|---|---|
| CLI / 异步 | clap 4 derive；tokio 1 full | `Cargo.toml:18`、`:21` |
| 序列化 | serde 1 derive；serde_json 精确 =1.0.140；serde_yaml 0.9 | `Cargo.toml:24` |
| 数据库 | rusqlite 0.31，bundled-sqlcipher-vendored-openssl | `Cargo.toml:29` |
| 密码 | aes 0.8、cbc 0.1 alloc、hmac 0.12、sha2 0.10、pbkdf2 0.12 | `Cargo.toml:32` |
| 内容 | zstd 0.13、regex 1、roxmltree 0.20、md5 0.7、base64 0.22 | `Cargo.toml:39`、`:51`、`:54`、`:57` |
| 基础 | anyhow 1、chrono 0.4 serde、dirs 5 | `Cargo.toml:42`、`:45`、`:48` |
| 平台 | Unix libc 0.2；Windows interprocess 2 tokio、windows 0.58 Win32 特性 | `Cargo.toml:60` |

构建要求：Rust/Cargo（edition2021，未声明 rust-version/MSRV）；SQLCipher/OpenSSL/zstd 有原生编译部分，通常需 C 工具链，vendored OpenSSL 的完整宿主工具要求本次未实测确认；macOS LLDB hook 另需 Xcode CLT。发布 profile opt-level3/LTO/单 codegen unit/strip。README 用 cargo build --release，CI 用 --locked；npm/Node 是分发包装，不是 Rust 本体运行必需（`Cargo.toml:4`、`:29`、`:78`、`README.md:52`、`.github/workflows/release.yml:82`、`src/scanner/macos.rs:471`、`SKILL.md:25`）。

License：包声明 Apache-2.0，LICENSE 为 Apache 2.0 全文；代码借鉴来源与整个依赖树的分发合规性未确认。Agent 文档提到旧 jackwener/wx-cli 已 DMCA，不宜把该说明等同当前仓库权利链已核验，需在正式分发前另行确认（`Cargo.toml:6`、`LICENSE:2`、`AGENTS.md:32`）。

活跃度：本地 shallow clone depth 1，仅可见提交 `077a54cbfe679bda963cd038d8440422907fc797`，2026-09-14 15:43:35 +0800，标题 `Initial commit: wx-cli again`，提交说明称从 botiverse/wx-cli 工作树重新开始，无旧历史；不能推断持续维护频率或此前演进。依据：只读 `git log -1 --format=fuller`；`.git/shallow:1` 为该提交。未联网核实上游后续活跃度。
