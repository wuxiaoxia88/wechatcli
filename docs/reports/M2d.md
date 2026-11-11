# M2d 交付报告

## 已完成

1. 消息分片统一支持动态编号的 `message_N.db`、`biz_message_N.db`。查询时重新枚举目录；其他有密钥且可打开的数据库通过 `sqlite_master` 中的消息表识别，不硬编码分片数量。辅助索引/资源库不按命名误认作消息分片。
   - history/search 跨分片合并排序；缺密钥、打开失败按分片写入 warnings，complete=false。可打开分片按实际 `Msg_<md5(username)>` 表匹配。
   - timeline 跳过折叠占位条目；unread 检查消息分片可读性；stats 使用统一分片发现并保留部分失败警告。没有可读消息表时仍返回带警告的统计结果。
   - doctor 列出全部缺失关键分片名，并说明公众号分片缺失影响。
   - 消息键解析和 JSON schema 支持公众号及其他识别出的分片名，保留跨分片稳定键。
2. 统一识别订阅号、服务号、折叠群占位名，Session 增加必填 `is_placeholder`，占位项 kind=folded。history/members 等通过统一解析入口返回 `folded_session` 和操作提示。
   - 实现 `wx sessions --include-folded`：补列联系人中的公众号、群，选择具体 username 后查询。联系人补列项没有会话摘要时，时间/未读数为 0、摘要为空；不推断文件夹归属。此选项会在最近会话 limit 之后追加候选，因而总项数可超过 limit。
   - 已更新 SKILL.md、IPC 和 schema 快照。
3. SNS 查询显式校验 `SnsTimeLine(tid,user_name,content)`，不匹配返回 `schema_mismatch`；扫描达到上限标为不完整。
   - 审查本仓库及只读上游参考：feed 无类型过滤，作者从列或 XML 获取，时间从 XML 获取，再在解析后过滤排序；未指定筛选条件不会过滤掉已有行。
   - 新增 `crates/wx-core/examples/sns_counts.rs`，只输出各表名和行数，错误使用固定提示，不输出内容、账号路径或密钥。
4. 验收脚本跳过占位/非私聊群聊条目后选取 history 对象；额外检查 official history。全量会话扫描使用 include-folded。移除无法保证会话类别的历史 helper 回退调用。
   - `known_key_gaps` 只包含命令标签和数据库相对路径，缺密钥不算契约失败；非信封且非结构化错误仍算失败。
   - 新增合成脚本检查，覆盖占位跳过、公众号分支、结构化缺密钥以及无效 JSON。

## 验证

所有 cargo 命令均先设置：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
```

分步运行 `cargo test`：
- 分片命名/daemon/doctor 修改后：通过。
- 占位识别、展开入口、Session/schema 修改后：通过。
- SNS 校验及计数 example 后：通过。
- 补合成回归时发现新发现分片补钥后仍被旧 Names 标为缺密钥；已改为检查当前密钥注册表，重新测试通过。
- 验收脚本及消息键修复后：通过。
- 追加跨命令和额外分片回归后：通过。

最终检查：
- `cargo fmt --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过，包括计数 example。
- `cargo test`：通过，CLI 12、core 169、daemon 3 项通过，core 1 项既有 ignored；隔离子进程测试另通过 1 项。
- `python3 -B scripts/test_m1a_acceptance.py`：2 个合成场景通过，无真实数据访问。
- `git diff --check`：通过。

新增合成 SQLCipher 覆盖：公众号与普通分片合并排序、缺密钥、打不开的公众号分片、额外消息表分片发现、消息键序列化往返、三类占位 history/members 错误、展开列表、SNS 有数据非空及结构不符报错。测试只使用代码生成的数据，不依赖真实微信库。

## 未完成项 / 未验证

- 真实库、Keychain、Unix socket CLI 验收：**未验证**，按任务约定由 Claude 本机执行，未尝试绕过沙箱。
- 真实 SNS 为 0 的原因：**未验证**。现有参考仅支持上述表结构，不能凭代码审查断言真实库确实为空；需计数工具输出判断是否存在不同存储表。
- 未执行 release 构建或复制本机运行二进制，未提交、未 push。

## 遗留问题

- 无本次范围外修改。真实库若出现另一种 SNS 表结构，需依据仅含结构和计数的验收结果确定适配方式；当前显式报 schema_mismatch。
- 不同命名的其他数据库仅在可打开且检测到消息表时纳入；已知两类消息分片无密钥时一定报告不完整。

## Claude 本机操作

在仓库根目录执行（不得将真实查询输出写入报告或提交）：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo build --release -p wx-cli
mkdir -p target/release
rm -f target/release/wx
cp /tmp/wechatcli-target/release/wx target/release/wx
target/release/wx daemon stop
cargo run -p wx-core --example sns_counts
python3 -B scripts/m1a_acceptance.py
```

daemon stop 用于让新二进制启动新的 daemon；此前若未运行可忽略其非零退出码。计数工具必须单独运行，未加入验收脚本。计数为 0 时确认真实空表；若其他表有行而预期表无行，继续仅检查表结构。另在本机交互检查 include-folded、占位错误和 doctor 提示，勿持久化真实联系人或消息输出。

## 建议提交信息

`fix(query): include business shards and expose folded and SNS failures`

## Claude 本机验收（2026-11-12）

- fmt / clippy / test 复跑全绿（185 通过）；用户重新授权一次（单弹框）。
- `scripts/m1a_acceptance.py`：contract failure 0，白名单外文件 0，无 cache，源目录无变化，无残留 daemon。contacts 5、members 31、history 5 + 游标翻页 5（无重复）、search 5、公众号 history 正确报告缺 `biz_message_0.db`。
- `sns_counts`（在用户终端运行，只输出计数）：`SnsTimeLine` 0 行，sns-feed 为空属实（本机微信未缓存朋友圈）。
- 遗留：`biz_message_0.db` 无密钥，按“可能包含”规则，所有跨分片消息查询都带 `complete=false`。根本解决是补取该库密钥（需用户在终端执行取钥，并在取钥期间浏览公众号消息）。
