# M6j 全项目审计

基线为 `1f14d7a`。开始时工作区已有未跟踪的 `docs/tasks/M6j.md`。审计依据 AGENTS、架构第 3 节、Agent 手册、README 和 M6j。版本为 0.7.0。

## 方法与覆盖

- 以 Git 文件清单核对范围。三个 crate 包含 104 个受跟踪文件，审查入口覆盖 CLI 参数、输出和 JSON 测试，MCP 工具、stdio、名单和分页，daemon IPC 与同步调度，以及 core 的配置、密钥迁移、只读库、各查询、解析、附件、同步状态、配额和 ASR。采用模块、符号和调用点交叉检索，对下面列出的问题逐项追到生产实现。未完成所有源码及历史资料的逐行通读。
- 核对九个受跟踪的脚本，以及根目录安装转发器、配置示例、忽略规则、workspace 清单、锁文件和第三方通知。配置示例的字段与默认值对应 `SyncConfig` 和 `McpConfig`；账号路径是合成占位。Cargo 锁文件中的包名与版本对全部出现在许可清单，未逐个复核许可表达式和原生传递许可。
- 对照了 README、Agent 手册、技能卡、架构、部署与签名资料、接入手册、schema 索引及部分具体 schema。任务书、历史报告和研究资料通过索引及相关引用核对。28 份 schema 均能解析。Cargo 测试对生成的 CLI schema 和 MCP 工具清单执行快照比对，未逐字段核对每份 schema 与实际运行响应。
- 根安装器以 `exec` 转发所有参数，当前是兼容入口。取钥快捷指引只打印现行流程，开发签名脚本签默认或显式 wx 路径，安装器传入显式 release 路径；均保留。
- 排除 `refs/`、构建产物及本机工具私有状态。未访问真实微信数据或钥匙串，未运行安装、卸载或权限变更命令。

## A 类已修复

| 问题 | 证据与改动 | 验证 |
|---|---|---|
| 磁盘采样器依赖对象回收关闭 SQLite 连接 | `scripts/disk_watch.py` 的连接上下文原先仅管理事务。改为显式关闭，只读 URI、超时、PRAGMA 及输出不变。 | 合成 journal 验证两行可读。测试故意持有连接对象，采样后应报告连接已关闭。 |
| 配置路径测试验证了只在测试中编译的旧查找机制 | `wx-core/src/config.rs` 的生产路径只使用应用数据目录，两条旧测试分别验证 CWD 优先和旧默认写入顺序。移除四个旧测试辅助函数，用生产路径拼接函数验证含空格的合成应用数据目录，并更新函数注释。 | `cargo test -p wx-core config::tests`。 |
| 搜索热路径重复计算关键词小写 | `wx-core/src/query/page.rs` 原先逐行计算，匹配原始与格式化文本时最多两次。改成每张表一次，两个匹配点共用结果。 | `cargo test -p wx-core query::page::tests`，含合成压缩内容搜索与跨分片游标。真实耗时未测。 |
| README 误述同步错误码与已知缺钥 | `sync.rs` 将账号或 epoch 不匹配归为 `invalid_cursor`，只有越过裁剪边界才是 `cursor_expired`。`acceptance.py` 会将仅由缺钥造成的缺口记入 `known_key_gaps`。README 改为对应行为。 | 合成同步测试和 `test_acceptance.py` 已覆盖这两项语义。 |
| watch 帮助仍描述轮询 session.db | `cli/watch.rs` 实际使用 `SyncPull`，成功输出后执行 `SyncAck`。更新子命令说明。 | release 产物的 `wx watch --help` 已显示新说明。 |
| 根忽略规则重复 | `target/`、`.DS_Store` 各出现两次。保留首条，移除重复行。 | Git 忽略规则与工作区差异检查。 |
| 旧指南容易被视为现行操作说明 | 3.x/4.x 对比和旧权限手册引用仓库根目录中不存在的工具。old-main 审计的版本基准为 0.1.11 与 0.5.0。三份资料加历史定位和现行入口。 | 对照根目录清单、现行部署手册与架构。 |

## B 类待审

下表按数据连续性、资源与兼容影响排序。证据来自静态检查，真机项均未验证。

| 位置 | 问题与证据 | 影响 | 建议做法 | 风险 | 工作量 | 真机 |
|---|---|---|---|---|---|---|
| `wx-core/src/sync.rs`，`Sync::baseline` | 重建先提交 `reset_all`，再 ingest 和 checkpoint。后续错误可能发生在旧游标及消费位置已经失效之后。 | 失败的基线命令可能没有可继续消费的旧位置。 | 先定义失败时的恢复语义，给重建增加可原子发布的状态或事务边界。 | 长事务、磁盘峰值、账号 epoch 迁移。 | 大 | 是 |
| `wx-cli/src/cli/new_messages.rs`、`wx-daemon/src/server.rs`、`cli/watch.rs` | `new-messages` 服务端先 ack 再输出，`watch` 输出后 ack，但两者都可确认 `meta.complete=false` 的事件。内置 consumer 由同命令的并发进程共享。 | 传输失败或暂时无法读取源行时，自动消费入口可能越过未处理事件。 | 决定自动确认对各类 warning 的策略，明确内置入口与显式 pull/ack 的迁移方案。 | 变更后可能反复收到永久缺失事件，现有脚本行为会变。 | 中 | 合成可验证，真实应用验收建议做 |
| `wx-core/src/keystore.rs`、架构第 10 节 | 既有 root 至用户的迁移使用临时明文交接文件。这是架构已记录的 S1 差异。 | 迁移失败时敏感文件继续留存。 | 评估现有交接约束，设计不依赖明文文件的交接并保留可理解的失败恢复。 | 登录钥匙串跨用户交接与旧版迁移兼容性。 | 大 | 是 |
| `wx-core/src/disk.rs`，`atomic_write` 和日志轮转 | 同一进程对同一目标共用基于 PID 的暂存路径，创建失败的分支也尝试删除暂存路径。日志轮转锁及磁盘预算检查只在当前进程内生效。 | 并发写同一目标可能互相影响。多进程同时轮转或分配空间时，配额为近似约束。 | 区分暂存文件所有权与跨进程预算，先确定 D2 的暂存文件和恢复规则，再建立合成并发验证。 | 影响配置、状态文件及迁移路径，需确认旧暂存文件处理和硬配额要求。 | 中 | 合成可验证，真实多进程效果未验证 |
| `wx-core/src/sync.rs`、`disk.rs`、`scripts/disk_watch.py` | ingest 先按事件数量估算整个批次空间，再写入和裁剪。裁剪按账号和配置，采样器用全局 500000 行固定阈值。 | 大积压可能触发批次拒写。改过限额或含多账号的数据目录可能触发不一致的验收。 | 明确全局与每账号预算，验证分批提交、裁剪和限制告警的一致性。 | 游标裁剪时序、空闲写入、迁移与老配置。 | 大 | 是 |
| `wx-core/src/sync.rs`，`Sync::ingest` | 每轮即使源文件没有变化，仍查 baseline 和持久分片清单，每个变化分片还逐表比较状态与 tail。 | 空闲零业务写入目标下仍产生读操作，活动繁忙时成本随表数增加。 | 先测冷启动、空闲与活跃分片；评估缓存持久清单及批量读高水位。 | 缓存失效会影响源缺失告警和撤回检测。 | 中 | 是 |
| `wx-core/src/cache.rs`、`query/page.rs` | `DbCache::get` 持 registry 锁并预开连接，`open_query_conn` 随后再 open。命中通常复用连接，仍有重复 stat 和锁操作。每张消息表再次读 Name2Id，搜索要解压候选文本。 | 并发竞争、跨表及稀疏关键词查询的耗时可能增加。 | 采集连接打开次数与搜索分布，随后评估一次租借、每分片复用 Name2Id 及保守下推查询。 | 错误上下文、源库替换检测和压缩文本搜索完整性。 | 中 | 是 |
| `wx-cli/src/mcp.rs` | 256 KiB 限制下，history、search、sync pull 逐次减半后重新请求。其他工具超出大小直接报错。`mcp.max_limit` 压低默认条数时，只有显式请求 limit 超出才产生按条数截断的警告。 | 极长结果可能重复查询；省略 limit 时客户端无法单凭 warning 判断默认条数是否因配置调低。 | 评估是否需要统一默认 limit 的提示语义，并用基准测量重试开销。 | 工具警告契约、实时数据变化与游标生成。 | 中 | 语义可合成验证，性能需真机 |
| `wx-core/src/voice/service.rs` | 每条转写打开状态库查缓存，未命中后读取音频、解码、推理，再次打开状态库写入。写入用冲突忽略，同一缓存缺口的并发推理没有合并。 | 一批语音或一条热门语音存在重复打开和计算的可能。 | 测量缓存命中、未命中和并发，评估复用状态读连接或合并同键任务。 | 队列取消、内存占用和转录失败分发。 | 中 | 是 |
| `wx-cli/src/cli/mod.rs`、`wx-core/src/query/{history,timeline,attachments}.rs` | history 和 timeline 同时有旧偏移/时间边界与不透明游标，attachments 仍依赖 offset。watch 与 new-messages 都是 journal 便捷入口，确认位置与时机不同。 | 参数近似但边界行为不同；删除旧入口会破坏调用方。 | 盘点使用方，先为 attachments 设计稳定翻页方案，再决定是否弃用旧参数和自动消费入口。 | CLI 与脚本兼容、跨页重复或遗漏。 | 中 | 合成可验证，兼容性需实际调用方核对 |
| `wx-core/src/query/search.rs`、`query/mod.rs` | 多个搜索测试调用仅在测试中编译的 `search_in_table`。生产搜索使用 `page::messages_page`，且已有分页及压缩文本测试。 | 旧测试通过时，生产路径仍可能有对应行为退化。 | 比对 sender、复合类型和格式化文本的断言后，迁移剩余用例，再清理旧辅助实现。 | 遗失尚未覆盖的旧行为。 | 小 | 否 |
| `wx-core/src/config.rs`、`wx-cli/src/cli/init.rs` | `decrypted_dir` 仍是公开配置字段并由 init 写入。全仓引用只见声明、读写配置和历史资料。 | 误导维护者预期存在明文缓存。删除字段影响已写出的配置契约。 | 决定配置兼容期，先保持可读，再决定停止写入。 | 外部配置消费者依赖旧键。 | 小 | 否 |
| 非 macOS scanner、attachment image_key、Windows IPC 及根忽略规则 | Windows 和 Linux scanner 源文件仍由平台条件编译引用，附件与 IPC 也有平台分支。忽略表中的 `run_hook.bat` 无现行生产引用。 | 维护范围扩大。零散删除会破坏条件编译路径或历史本地工具。 | 一并决策平台遗留源码和专用忽略项。敏感数据库与密钥文件忽略规则应保留。 | 整文件删除，历史构建行为变动。 | 中 | 若清理，重验 macOS |
| `scripts/install.sh` | 先移除已安装二进制再复制。如果复制失败，旧程序无法继续从原路径启动。 | 本机升级临时不可用，既有 daemon 与新程序的切换也需真机确认。 | 评估在目标目录先校验新文件，再原子发布并验证签名与运行中 daemon 的切换。 | 仓库有明确的 wx 替换约定，需先确认新流程符合签名和发布语义。 | 中 | 是 |
| 根 `install.sh`、三份历史指南 | 安装器是有效转发器。旧 3.x/4.x 指南仍被研究资料引用，历史权限手册与旧主分支审计均属当时记录。 | 删除会丢失入口或使历史引用悬空。 | 保留入口及历史标识，或经确认后统一归档并同步修正引用。 | 外部链接与旧脚本可能依赖原路径。 | 小 | 否 |

## 验证结果

在 Apple Silicon macOS 上运行。首次 Clippy 构建遇到 sherpa-onnx 预构建缓存目录存在但为空，链接报缺少 `sherpa-onnx-c-api`。重新获取依赖指定版本的 macOS arm64 静态包，解压到临时目录，再用 `SHERPA_ONNX_LIB_DIR` 指定该目录。未修改 workspace 清单或锁文件。

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
source ~/.cargo/env
export SHERPA_ONNX_LIB_DIR=/tmp/m6j-sherpa/sherpa-onnx-v2.0.1-osx-arm64-static-lib/lib
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test -p wx-core config::tests
cargo test -p wx-core query::page::tests
cargo test
cargo build --release --locked
python3 -B scripts/test_acceptance.py
python3 scripts/test_wechat_after_upgrade.py
git diff --check
```

| 检查 | 结果 |
|---|---|
| fmt、Clippy | 通过 |
| 配置、分页搜索定向测试 | 分别 3、13 项通过 |
| workspace 测试 | 243 项通过，5 项忽略。另有 1 项子进程复测通过，未重复计数 |
| release locked | 通过，42.86 秒。release 产物的 `wx watch --help` 通过 |
| `test_acceptance.py` | 四组分别 7、6、6、4 项通过，磁盘分组含连接关闭断言 |
| `test_wechat_after_upgrade.py` | 12 项通过 |
| 静态辅助检查 | Shell/Zsh 语法、JSON 解析、Git 忽略规则和 `git diff --check` 通过 |

## 未完成及本机验收

- 未完成全量逐行检查，覆盖限制见上文。B 类列项待审。
- 未验证真实 Keychain、微信查询、安装升级、卸载、真实 MCP 接入、Intel 构建、真实负载性能及 24 小时磁盘观测。Claude 按部署手册与 README 在本机验收。合成测试通过属于本次可验证范围。
- 建议提交信息为 `audit: fix M6j sampler lifecycle and contract documentation`。本次未提交或推送。


## 返工

Claude 本机验收发现 `wx biz-articles -n 5 --json` 返回 `complete=false`，仅有一条无来源的 `partial_read_failed`。合成库复现了损坏 XML 仍可提取文章时触发的误报。真实数据中触发警告的具体字段未验证。

公众号、朋友圈、收藏、附件、会话和未读结果把可回退的字段诊断保留到筛选和分页完成后再发布。公众号 XML 完全无法提取出可返回文章时不发布条目提示。整条原始记录因核心字段无法转换而丢失时，仍标记不完整，符合 S2。所有新增条目提示均使用相对库路径。整条查询无法生成响应时，保留原有错误返回。

### 通用警告调用点

| 位置 | 归类与处理 |
|---|---|
| `query/biz.rs` 的 `parse_biz_items` 和文章结果组装 | 单条。坏 XML 能回退提取时发 `xml_parse_failed`。无效发布时间回退到接收时间，只为该篇文章发 `xml_field_invalid`。可选摘要、封面、发布时间缺省以及缺标题或链接而跳过的项沿用原行为。 |
| `query/biz.rs` 的文章 content 字节、压缩标记和解码 | 单条。在发布返回文章时组装提示，来源为公众号分片相对路径。 |
| `query/biz.rs` 的未读会话、`Name2Id`、表枚举、内层表 prepare / query / 迭代、必需接收时间 | 查询级。可恢复的失败发带 session 或公众号分片相对路径的 `partial_read_failed`。直接返回错误的路径维持原行为。 |
| `query/sns.rs` 的 notifications 字段和关联原帖预览 | 单条。通知字段和原帖字段回退只为实际使用它们的返回通知发布提示。缺少关联行的 `Option` 默认值沿用原行为。 |
| `query/sns.rs` 的 feed/search 时间、媒体数字、XML 格式 | 单条。`xml_field_invalid`、`sns_invalid_numeric_field`、`sns_unsupported_format` 仅在对应帖子通过作者、时间、关键词与条数筛选后汇总。诊断命令继续提供分类计数。 |
| `query/sns.rs` 的通知、关联原帖、feed/search prepare、读游标和扫描上限 | 查询级。中途读取失败或达到扫描上限使用带 `sns/sns.db` 的 `partial_read_failed`。无法转换的帖子行无法进入筛选和分页，仍以 `sns_column_type_mismatch` 报告丢失行数，且结果不完整。 |
| `query/favorites.rs` 的六列转换和文章链接 | 单条。可回退的字段转换、坏 XML 和链接无效仅对 SQL 选中的结果发提示。为空的可选列沿用原默认值。 |
| `query/favorites.rs` 的 prepare 和结果迭代 | 查询级。来源为 `favorite/favorite.db`。 |
| `query/mod.rs` 的 `load_names`，`query/contacts.rs` | 查询级。联系人表 prepare 的诊断定位到 `contact/contact.db`。联系人列表只处理已加载的名称映射，自身无通用警告调用。 |
| `query/members.rs` 的 owner 列、群记录读取、无关联联系人的成员、按发言人回退 | 查询级。群成员丢失或辅助信息不可用仍影响完整性，来源为 `contact/contact.db`。发言人映射读取失败带消息分片相对路径。 |
| `query/mod.rs` 的 `load_id2u`、`room_name_column`、`load_group_ext_buffer`、`load_group_member_username_set` | 查询级。分别定位消息分片的 `Name2Id` 与 `contact/contact.db` 的群信息查找。SQLite 无匹配行沿用原有缺省语义。 |
| `query/stats.rs` 的群昵称、总数、类型分布、小时分布、发言排行 | 查询级。聚合结果和辅助映射受影响时仍不完整，附联系人库或消息分片相对路径。对已组装 JSON 的计数兜底属于 `Option`，原本就不产生警告。 |
| `query/attachments.rs` 的 content 字节、压缩标记和解码 | 单条。仅为全局排序和分页选中的附件保留字段回退提示。 |
| `query/attachments.rs` 的群昵称、prepare、结果迭代、提取时的图片密钥辅助查询 | 查询级。定位联系人库、分片或附件资源库。附件路径组件的 `Option` 回退不产生警告。 |
| `query/sessions.rs`、`query/unread.rs` 的会话列、摘要字节和解码；群昵称及未读表 prepare | 会话列和摘要为单条提示，未读先过滤再发布。群昵称和表 prepare 为查询级，定位联系人库或会话库。 |
| `query/mod.rs` 的 `session_last_timestamp`、`find_msg_shards` 中的表存在性、时间边界及 Timestamp 读取 | 查询级。分别使用会话库和消息分片相对路径。表存在性读取出错时不会把该错误写入缺表缓存。 |
| `meta.rs` 的消息目录及目录项枚举、`shard_meta.rs` 的状态库载入和保存 | 查询级。来源分别为相对的 `message` 目录和 `state.db`。 |
| `parse/content.rs` 的 `get_content_bytes`、`decompress_message`、`decompress_or_str` | 单条。生产调用均在记录级诊断作用域内。独立的 history/search/timeline 生产路径使用类型化解析和既有消息诊断。 |
| `query/search.rs::search_in_table`、`query/mod.rs::query_messages_conn` | 仅测试编译。prepare 和行迭代是查询级，content、压缩标记和解码属于单条数据。保留旧辅助函数的测试行为。 |
| 其他 `Observed<Option<_>>` 调用 | `None` 表示可选值缺省，原本就不产生警告。包括公众号可选字段与名称映射、朋友圈可选 XML 字段、群昵称映射、会话类型与分片条件、统计排序与发送者显示等。 |

验收分类仍要求成功响应带 `complete=true`。缺钥响应允许同时包含条目提示，`known_key_gaps` 只报告缺钥相关来源。另有阻断诊断时计入失败。已更新 Agent 手册第 7 节。

### 返工验证

使用恢复后的 sherpa-onnx 缓存。执行前设置 `CARGO_TARGET_DIR=/tmp/wechatcli-target` 并加载 `~/.cargo/env`。

| 命令 | 结果 |
|---|---|
| `cargo fmt --check` | 通过 |
| `cargo clippy --all-targets -- -D warnings` | 通过 |
| `cargo test -p wx-core query::` | 79 项通过，覆盖公众号损坏 XML、页外提示、坏表、朋友圈 feed/search、收藏筛选和分页 |
| `cargo test` | 245 项通过，5 项忽略。此前一次中间验证中的既有 MCP 空闲 stdin 压测有 1/50 次超时，最终全量测试通过 |
| `cargo build --release --locked` | 通过，43.56 秒。产物为 `/tmp/wechatcli-target/release/wx`，版本为 0.7.0，`wx biz-articles --help` 正常 |
| `python3 -B scripts/test_acceptance.py` | 五组分别 5、7、6、6、4 项通过 |
| `python3 scripts/test_wechat_after_upgrade.py` | 12 项通过 |
| `git diff --check` | 通过 |

真实微信数据、Keychain 和端到端验收未验证，由 Claude 本机使用 release 产物复核 `wx biz-articles -n 5 --json` 及原验收命令。未安装或替换本机 `wx`。建议提交信息为 `fix: scope M6j read warnings to returned records`。

## Claude 本机验收与补充发现（2026-11-18）

- 审阅 A 类改动：`config.rs` 中删除的 `find_config_file` 与替代的 `config_path_in(&cli_dir())` 行为等价；搜索关键词小写只算一次；`.gitignore` 去重后保留首条。
- **真机发现一：构建目录被系统清理**。`/tmp/wechatcli-target` 下 sherpa-onnx 预编译库的文件被 macOS 定期清理（超过 3 天的 `/tmp` 文件），但目录还在；build.rs 只判断目录存在，于是链接失败。本次手动删除空缓存目录并 `cargo clean -p sherpa-onnx-sys` 后恢复。长期方案见下方补充的 B 类条目。
- **真机发现二：公众号文章被误判不完整**。`biz-articles` 因单篇文章 XML 异常返回 `complete=false`，端到端验收失败 1 项；已按返工统一 warning 分类，修复后 biz-articles、sns、favorites、sessions、unread、contacts、history、search、timeline 在真实数据上均为 `complete=true`，且没有误报。
- **Schema 与真实输出逐字段对比**：20 个命令的输出与 `docs/schema/` 一致；消息 `content` 按 kind 核对，2887 条、12 种类型（返工后复核 887 条）不一致数为 0。
- **性能（热 daemon，5 次中位数）**：全局搜索常见字从 0.74s 降到 0.46s；全局搜索稀有词需 1.23s；timeline 50 条 0.46s、500 条 0.59s；其他查询 0.03～0.07s。daemon 空闲 60 秒，CPU 几乎为 0，无写入。
- fmt、clippy、`cargo test`、两个 Python 测试全部通过；`scripts/acceptance.py` 端到端 failure_count 0。

### 补充 B 类（Claude 发现）

| 位置 | 问题与证据 | 建议 | 工作量 |
|---|---|---|---|
| `scripts/install.sh`、CLAUDE.md、AGENTS.md 等约定的 `CARGO_TARGET_DIR=/tmp/wechatcli-target` | macOS 定期清理 `/tmp` 中的旧文件、保留目录，导致 sherpa-onnx 缓存“目录在、文件没了”，构建失败（本次已真实发生） | 改到不会被自动清理的位置，例如 `~/Library/Caches/wechatcli-target`；同步更新脚本、文档与 codex 派发命令 | 小 |
| 全局搜索稀有关键词 | 真机 1.23s：几乎要扫描并解压所有消息表 | 评估 `message_fts.db`（已有密钥）或按表预筛 | 中 |
| MCP 空闲 stdin 压测 | M6j 返工期间 1/50 次超时，M6i 修的是另一个测试 | 查明是否同类竞争 | 小 |
| 公众号 XML 完全无法提取文章时不发提示 | 如果那条推送本身是文章，会被静默跳过（S2） | 确认这类推送的实际类型；若是文章，应计数并提示 | 小 |
