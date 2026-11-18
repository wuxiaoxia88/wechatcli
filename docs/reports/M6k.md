# M6k 待审清单第一组

基线为 `a5441a3`，工作区已有未跟踪的任务书。三个项目 crate 版本仍为 0.7.0。数据库测试使用合成 SQLCipher 库。

## 1. 构建缓存

安装器默认使用 `$HOME/Library/Caches/wechatcli-target`，接受 `CARGO_TARGET_DIR` 覆盖。构建前检查 sherpa-onnx 的各版本 `lib` 目录，对确认没有任何内容的目录打印提示、用 `rmdir` 删除，然后执行 `cargo clean -p sherpa-onnx-sys --release`。照任务书的删除范围保留非空目录、归档和其他组件。更新了现行脚本和文档中的构建路径，README 说明旧的 `/tmp/wechatcli-target` 可以手动清理。

## 2. 增量自动确认

`new-messages` 和 `watch` 共用按事件计算安全游标的逻辑。读取缺钥分片、查询级读取错误及其他阻断诊断会截断可确认的连续前缀。分片级诊断只影响相应分片的事件。响应仍返回整批事件，并以 `auto_ack_deferred` 提示从阻断位置开始重拉。只有 `message_missing` 和可读性提示时，游标可以越过对应事件。撤回事件仍可确认，已有事件和提示都保留在响应中。

`new-messages` 在 daemon 中生成响应值后确认。`watch` 使用独立的内部 `watch_pull` 请求取得安全游标，输出成功后确认。旧 IPC 命令的字段结构保留，手动 `sync pull` / `sync ack` 的游标语义保留。升级后重启 daemon，确保新版 `watch` 使用新版 IPC。

合成测试创建「正常 → 缺钥 → 正常」三条已入 journal 的事件，验证安全游标、重拉和手动游标。补回密钥并删除末尾源行后，验证缺失事件及 warning 均返回、可确认且确认后不再出现。测试也覆盖撤回事件。Agent 手册第 6 节和技能卡已同步。

## 3. 原子安装

安装器在 `~/.local/bin/` 创建唯一临时文件，复制并设为可执行。使用 `--sign` 时对临时副本签名，然后校验 `--version` 和签名。校验完成后以 `mv -f` 发布新 inode。发布前任一步失败均以非零退出并清理临时文件，旧程序仍可用。发布后检查 daemon 状态，运行中则执行 `wx daemon stop` 并提示下次调用启动新版本。

Shell 测试使用临时 HOME、带空格的构建目录覆盖值和替身命令，验证版本校验失败、签名校验失败、成功替换、空缓存清理和停止 daemon 的命令调用。已同步更新开发约定、README、开发签名指南和部署清单。

## 4. 公众号推送

查询已有的低 32 位类型筛选保留 appmsg（49）。系统消息（10000）和联系人卡片（42）属于其他基础类型。普通链接卡片（appmsg 子类型 5）和文件等 appmsg 也可以出现在结果候选中，仅凭 49 或 5 无法断定它包含图文推送。

现有的单篇和多篇图文夹具用 `mmreader/category/item` 组织文章。以 `mmreader` 为图文集合依据，XML 损坏时允许从打开标签识别。整条已识别推送提取不到文章时，按相对库路径汇总 `biz_article_unparsed` 和跳过条数，返回 `complete=false`。普通链接卡片、文件、系统通知和联系人卡片的合成样本继续跳过。测试也覆盖可从坏 XML 回退的文章。

`mmreader` 是依据既有源码和夹具的推断，需真机验证。生产中是否还存在其他图文格式，或损坏至连类型标记也无法恢复的图文推送，未验证。

## 5. MCP 空闲 stdin

用基线二进制并发运行原有测试时，`unknown_tool_without_followup_input` 复现 1/200 失败，`status_without_followup_input` 同轮 0/50 失败。进一步用 20 个并行子进程、保持 stdin 打开的合成探针，捕获 `initialize` 已被 stdio 接收、Tokio stdout 写入未完成的超时。临时将 stdout 改用独立线程后，另一次超时已进入工具处理器，但 `spawn_blocking` 闭包未开始执行。这两个路径都使用 Tokio 的阻塞线程池。

锁文件中的 Tokio 1.52.0 存在阻塞队列回归，上游 1.52.1 回退相关改动并修复挂起。最终只更新 Tokio 锁定版本和许可清单，保留原有 stdio 实现。压测现在区分握手和工具响应阶段，保留每阶段 5 秒期限和 10 路并发，`wx_status` 每轮由 50 个探针增加至 100 个。 [上游问题 #8056](https://github.com/tokio-rs/tokio/issues/8056) · [Tokio 1.52.1 发布说明](https://github.com/tokio-rs/tokio/releases/tag/tokio-1.52.1)

## 6. 搜索测试迁移

| 旧测试 | 生产路径覆盖 |
| --- | --- |
| `query_messages_filters_appmsg_by_base_type` | `history_and_search_filter_and_format_plain_and_compressed_quotes` 的无关键词分支 |
| `query_messages_includes_stable_group_sender_identity` | `history_and_search_expose_stable_group_sender_and_nickname` 的历史分支 |
| `search_in_table_includes_stable_group_sender_identity` | 同一群身份测试的关键词分支 |
| `search_in_table_filters_appmsg_by_base_type` | 复合 appmsg 类型过滤和引用格式测试的关键词分支 |
| `search_in_table_matches_decompressed_formatted_appmsg_content` | 同一测试中的 zstd 记录和仅出现在格式化文本中的关键词 |

上述测试均走 `page::messages_page` 和合成加密库。已删除 `search_in_table`、`query_messages`、`query_messages_conn` 及其无调用方的辅助函数。生产 DTO 的格式化文字为 `Message.text`，群发送者通过 `sender.username` 和 `sender.display_name` 提供，后者优先采用群昵称。旧辅助实现另有独立的 `sender_contact_display` 和 `sender_group_nickname` 字段，生产 DTO 无这两个独立字段。这个既有差异留给 Claude 判断。生产搜索逻辑保持原有行为。

## 7. 遗留配置键

配置加载器忽略旧配置里的 `decrypted_dir`，类型化配置已移除该字段。首次生成和重新初始化写入的配置均省略它，其他已有设置保留。测试覆盖旧配置加载、类型化配置序列化，以及初始化写入新文件和改写旧文件。示例配置本身已没有该字段。

## 验证

在 Apple Silicon macOS 上执行以下命令。

```sh
export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"
source ~/.cargo/env
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release --locked
python3 -B scripts/test_acceptance.py
python3 -B scripts/test_wechat_after_upgrade.py
sh scripts/test_install.sh
sh -n scripts/install.sh
sh -n scripts/test_install.sh
git diff --check
```

| 检查 | 结果 |
| --- | --- |
| fmt、Clippy | 通过 |
| workspace 测试 | 245 项通过，5 项忽略。另有 1 项子进程复测通过，未重复计数 |
| release locked | 通过，45.06 秒。产物为 `$HOME/Library/Caches/wechatcli-target/release/wx`，版本 0.7.0，`wx watch --help` 通过 |
| Python 验收测试 | 5、7、6、6、4 项分组通过 |
| Python 升级测试 | 12 项通过 |
| 安装器测试、Shell 语法和 diff 检查 | 通过 |

MCP 独立压测使用下面的命令。两项测试每轮分别执行 200 和 100 个探针，连续 100 轮共 30,000 个探针，全部通过。

```zsh
export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"
source ~/.cargo/env
cargo test -p wx-cli --test mcp_no_followup --no-run
for i in {1..100}; do
  "$CARGO_TARGET_DIR/debug/deps/mcp_no_followup-99b622e70033005f" --nocapture || exit 1
done
```

测试二进制名取自本次构建输出。

## 未验证项与遗留问题

- 真实微信库、真实 Keychain、安装签名与运行中 daemon 的切换、真实 MCP 接入及 Intel macOS 构建未验证。真机由 Claude 按部署指南执行。新版客户端与已运行的旧 daemon 混用未验证，安装器会在替换后尝试停止旧 daemon。
- 公众号真实图文类型、发送者附加字段的行为差异见第 4、6 节。M6j 的其他待审项保留原范围。
- 安装器仅处理已证实为空的 sherpa-onnx `lib`。目录里残留其他文件但缺静态库时，需要检查残留内容后再在本机修复缓存。

真机验收可在已有授权的终端按部署指南通过 `scripts/install.sh --sign '<现有证书名称>'` 升级，然后用 `wx doctor --json` 验证新版 daemon。公众号可运行 `wx biz-articles -n 5 --json` 核对警告计数和来源，验收记录仅保留类型、计数和相对库路径。

建议提交信息为 `fix: complete M6k audit follow-ups`。本次未提交或推送。

## 返工一

新增 `biz_unparsed_shapes` 示例。它从现有配置和登录钥匙串读取连接信息，通过 SQLCipher 在线只读扫描公众号分片，再按结构签名合并告警候选。它与 `wx biz-articles` 共用低 32 位类型过滤、内容解压、`mmreader` 判定和文章提取逻辑。生产告警规则保持不变。

每组输出推送条数、低 32 位类型、可解析的数值子类型、XML 解析状态、标签路径及其计数、item 数及其直接子标签的空值状态。路径使用标签本地名，包含 `gh_` 或 `wxid_` 的标签名统一写作 `redacted`。文本和属性不会序列化。XML 解析失败时记录 `xml_parsed=false`，路径和 item 列表为空，省略无法可靠确定的子类型和 item 数。示例直接读取既有钥匙串，不执行启动迁移。连接或扫描失败时以非零状态退出，只输出固定错误消息。

本机用已有钥匙串授权的普通用户运行以下命令。无需启动 daemon 或安装示例。

```sh
export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"
source ~/.cargo/env
cargo run -p wx-core --example biz_unparsed_shapes
```

按组汇总 `count`，与同一数据状态下 `wx biz-articles` 的告警条数核对。示例扫描所有公众号分片，不施加账号、日期或未读筛选。若需保存验收记录，仅保留示例生成的结构 JSON。8 条推送的实际结构、真实登录钥匙串读取和端到端验收均未验证，由 Claude 在本机执行。

在相同构建环境执行了以下验证。

| 命令 | 结果 |
| --- | --- |
| `cargo test -p wx-core query::biz` | 10 项通过。新增合成 SQLCipher 测试覆盖结构分组、重复路径、空标签、损坏 XML、排除非告警行和输出脱敏 |
| `cargo fmt --check` | 通过 |
| `cargo clippy --all-targets -- -D warnings` | 通过 |
| `cargo test` | 246 项通过，5 项忽略。另有 1 项子进程复测通过，未重复计数 |
| `cargo build --release --locked` | 通过，43.15 秒 |
| `git diff --check` | 通过 |

建议提交信息为 `feat: diagnose unparsed official-account push shapes`。本次未提交或推送。

## 返工二

Claude 的本机结构诊断显示，8 条告警候选均为带 `mmreader` 的模板通知。item 有标题、摘要和发布时间，链接字段为空。

- `biz-articles` 接受带 `mmreader` 的推送中有标题的无链接 item，沿用现有 schema 返回 `url: ""`、封面、摘要和时间。普通无 `mmreader` 的条目继续要求链接。
- 对带 `mmreader` 且提取不到任何带标题 item 的推送，继续按相对库路径统计 `biz_article_unparsed`，并返回 `complete=false`。
- `biz_unparsed_shapes` 保留并复用同一提取规则。合成 SQLCipher 测试覆盖通知的返回字段和 `complete=true`、缺标题推送的告警计数，以及诊断工具排除无链接通知并仅输出结构。
- `docs/AGENT_GUIDE.md` 和 `SKILL.md` 已说明空 `url` 的含义。

本机运行诊断工具时，必须使用与已获钥匙串授权的 `wx` 相同的签名证书和 identifier，否则诊断工具无法读取登录钥匙串。由 Claude 在本机将 `<SHA-1>` 替换为该证书指纹后执行以下命令。

```sh
export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"
source ~/.cargo/env
cargo build --locked -p wx-core --example biz_unparsed_shapes
codesign --force --sign '<SHA-1>' --identifier com.wechatcli.wx "$CARGO_TARGET_DIR/debug/examples/biz_unparsed_shapes"
"$CARGO_TARGET_DIR/debug/examples/biz_unparsed_shapes"
```

本次修改后的真实微信查询、签名及钥匙串读取未验证。由 Claude 在本机升级后运行 `wx biz-articles --json`，核对相关通知返回空链接、这 8 条不再计入 `biz_article_unparsed`，并复跑端到端验收。验收记录仅保留结构和统计。

在上述 Cargo 环境中执行验证。

| 命令 | 结果 |
| --- | --- |
| `cargo test -p wx-core biz` | 10 项通过 |
| `cargo fmt --check` | 通过 |
| `cargo clippy --all-targets -- -D warnings` | 通过 |
| `cargo test` | 246 项通过，5 项忽略 |
| `cargo build --release --locked` | 通过，43.47 秒 |
| `python3 -B scripts/test_acceptance.py` | 28 项合成检查通过 |
| `python3 -B scripts/test_wechat_after_upgrade.py` | 12 项通过 |
| `bash scripts/test_install.sh` | 通过 |
| `git diff --check` | 通过 |

建议提交信息为 `fix: retain official-account template notifications without links`。

## Claude 本机验收（2026-11-18）

- 审阅 `Cargo.lock`：只有 tokio 从 1.52.0 升到 1.52.1。审阅 `install.sh`：先在临时副本上签名、校验 `--version` 与 `codesign -v`，再 `mv -f`；失败时临时文件由 trap 清理。
- 在新构建目录 `~/Library/Caches/wechatcli-target` 中，fmt、clippy、`cargo test`（11 组 ok）、两组 Python 测试、`scripts/test_install.sh` 全部通过。
- 真机安装：旧 daemon 自动停止，无 `.wx.new.*` 残留，钥匙串未弹框，doctor 无失败项。
- **第 4 项两轮返工**：新规则在真机上报出 8 条 `biz_article_unparsed`。用 `biz_unparsed_shapes` 诊断（只输出结构），发现 8 条都是有标题、摘要、时间，但没有链接的通知 / 模板类推送。返工二改为把它们作为 `url` 为空的条目返回。真机上 biz-articles 从 194 条变为 202 条，`complete=true`。
- `new-messages` 真机输出正常；现有配置中的 `decrypted_dir` 被忽略，不影响加载。
- `scripts/acceptance.py` 端到端：failure_count 0。
