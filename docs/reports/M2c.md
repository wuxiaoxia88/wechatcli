# M2c：CLI 契约漏改修复

## 完成内容

7 个漏改列表命令统一执行 `emit_warnings`、`print_response`，JSON 保留 `data`、`meta` 和 `next_cursor`。watch 事件也使用完整信封输出。缺失或类型错误的必需响应字段返回 `internal`，错误说明字段路径，不包含响应内容。

未读取真实聊天库、未访问真实 Keychain、未创建明文数据库、未修改 refs、未提交或 push。`keystore.rs` 仅有 cargo fmt 产生的闭包格式调整，无逻辑变化。

## daemon 对照及逐处排查

已核对 `crates/wx-daemon/src/server.rs` 对应请求分支及其调用的 core 查询：

| CLI 文件（均在 crates/wx-cli/src/cli/） | daemon/core 的实际返回路径 | 原问题与处理 |
| --- | --- | --- |
| contacts.rs | Contacts → q_contacts → ListResponse<Contact> | 删除 get("contacts") 空数组回退，打印完整信封 |
| members.rs | Members → q_members → ListResponse<ChatMember> | 删除 get("members") 空数组回退 |
| favorites.rs | Favorites → q_favorites → contract::envelope，items 转 data | 删除 get("items") 空数组回退 |
| biz_articles.rs | BizArticles → q_biz_articles → contract::envelope，articles 转 data | 删除 get("articles") 空数组回退 |
| sns_feed.rs | SnsFeed → q_sns_feed → contract::envelope，posts 转 data | 删除 get("posts") 空数组回退 |
| sns_search.rs | SnsSearch → q_sns_search → contract::envelope，posts 转 data | 删除 get("posts") 空数组回退 |
| sns_notifications.rs | SnsNotifications → q_sns_notifications → contract::envelope，notifications 转 data | 删除 get("notifications") 空数组回退 |
| watch.rs | NewMessages → q_new_messages，data 数组、meta.context.new_state 对象 | data 缺失/非数组不再当作零条；new_state 缺失、非对象或时间戳非整数报 internal；事件统一 print_response |
| new_messages.rs | 同上 | 先校验信封和 new_state 再保存状态；保存失败向上传递，不再忽略 |
| export.rs | History → messages_page → ListResponse<Message> | 删除 data 索引后 unwrap_or_default；必需的会话名称、时间、发送者字段缺失报 internal；JSON stdout 通过 print_response |
| key_cmd.rs（key set 后热重载） | ReloadConfig 返回 keys 计数 | 删除 get("keys") 的 0 回退；缺失或非无符号整数报 internal |
| extract.rs | Extract → 附件提取查询的完整信封 | 已保留完整返回值；补齐 warning 和 print_response 必需字段校验 |
| output.rs | 各列表共用输出 | print_response 强制 data 数组、meta 对象；必需字符串通过 required_string 校验 |

全 CLI 的 `get`、`pointer`、索引及 `unwrap_or*` 已复核。剩余回退分类如下，均不把缺失的必需 daemon 列表字段变成成功空结果：

- output.rs 的 `message`/原行选择对应 SearchHit 与 Message 两种 DTO；`text` 是 schema 允许缺省/null 的 Option<String>，纯文本格式显示为空。export.rs 同理。
- output.rs 的旧 freshness 警告字段（unknown_shards/status 等）与说明标签属于可选信息；缺省不生成旧警告。当前 meta.warnings 仍完整输出，JSON 信封原样保留。
- key_cmd.rs 的 enc_key、排序和文本展示回退用于本地构造的钥匙串列表，不是 daemon 列表响应。错误分支的 error 展示回退不改变失败为成功。
- watch.rs/new_messages.rs 的 sessions 读取来自旧本地状态文件；watch 的 mtime 回退和状态文件序列化不属于 daemon 响应提取。
- doctor.rs、init.rs、daemon_cmd.rs 的默认值用于本机探测、配置、时间或进程展示，不是 daemon 列表响应提取。
- transport.rs 的 ping 失败表示服务不存活；缺失后台错误转换为 internal，不转换成成功。

## 回归测试及 schema

新增 `cli/contract_tests.rs`，仅测试构建启用线程局部 transport 注入和 JSON 输出捕获，不连接 socket，不写真实状态。

1. 修复前运行 `cargo test -p wx-cli data_commands_keep_daemon_envelope`，确认失败：contacts 收到非空信封却输出 `Array []`。修复后通过。最终测试使用合成 Names 调用 daemon 实际使用的 q_contacts，再把真实 handler 形状的输出送入 7 个命令函数。
2. 遍历 `wx_core::schema::command_schemas()` 全部 21 个数据命令（排除 error），从对应 schema 生成合成行、反序列化到对应 DTO，再用 handler 使用的 typed_list 序列化，送入 CLI 输出路径。断言 JSON 对象与非空 data、meta、warning 和 cursor 完整保留。命令名无 fixture 时立即失败。
3. 常规 daemon 命令走 clap → dispatch → 命令函数；watch 测单次事件输出，export 使用 `--format json`。doctor/doctor-disk/key-list 是本地命令，测试共用输出边界；new-messages 为避免写消费状态，测试其共用输出边界。以上不是进程/socket 端到端验收。
4. 缺失 data/meta、data 为 null，以及缺失/无效 watch 状态均断言 internal；合法空状态仍可接受。
5. 对照 docs/schema 全部列表快照均已定义信封，现有 committed_command_schemas_match 通过，无需更新快照。export 的 JSON 入口按现有 CLI 为 `--format json`。

## 验收脚本

`scripts/m1a_acceptance.py`：

- 白名单补 daemon.lock、daemon.status，注释明确与 `crates/wx-core/src/disk.rs::ALLOWED` 同步。
- 新增 favorites、sns-feed，以及从 session 列表按最近顺序找到群后执行 members；只输出命令标签、计数、退出码和耗时，不输出标识或正文。未找到群明确以 125 标记未验收，不能默认为通过。
- 每个 --json 调用都检查对象、data、meta 等契约；解析失败和非零退出也计 contract failure，不仅检查退出码 0 的结果。
- 通过临时合成目录和 mock subprocess 验证正常对象、旧数组、无效 JSON 三种情况：正常 contract failure=0，后两种各为 1；新增命令均调用，新白名单文件不计异常。没有运行真实库脚本。

## 验证

所有 cargo 命令均先设置：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
```

分步执行：建立回归测试（预期失败）→ 修复命令/必需字段 → 更新脚本 → 扩展全部 schema 输出测试 → new-messages 状态校验 → DTO 夹具 → 必需文本字段校验。每步后均运行 cargo test，修复后的各步均通过。测试扩展中曾发现 export 不接受 --json，已按既有 --format json 接口修正测试。

最终检查：

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
git diff --check
```

全部通过。测试汇总：wx-cli 12 passed；wx-core 164 passed、1 ignored（另有隔离子进程测试 1 passed）；wx-daemon 3 passed；doc tests 通过。ignored 测试未执行。Python 合成验收脚本检查 3 组通过。

## 未完成项与需要 Claude 本机执行的步骤

真实库、登录钥匙串、daemon/socket 运行及真实磁盘变化：**未验证**，按任务要求由 Claude 本机执行。命令：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo build --release
mkdir -p target/release
rm -f target/release/wx
cp "$CARGO_TARGET_DIR/release/wx" target/release/wx
# 先停旧 daemon，保证验收运行本次二进制的后台服务。
target/release/wx daemon stop
python3 scripts/m1a_acceptance.py
```

期望脚本退出 0、contract_failure_count=0、unexpected_file_count=0。若没有近期群，members 项会明确失败，需要在本机选择可验收的群；不要把群标识写入报告。

## 遗留问题

- watch 既有本地状态读取/保存容错、基于 session 时间戳的轮询语义未在本任务重构；M3 的正式增量同步继续负责这些机制。
- 输出边界测试不覆盖真实 Keychain 权限、daemon 启动或 SQLCipher 真机兼容性；上述本机验收不可由合成测试替代。

建议提交信息：`fix(cli): preserve query envelopes and reject missing response fields (M2c)`。

## Claude 本机验收（2026-11-12）

- fmt / clippy / test 复跑全绿；重编译后命令立即返回 `keychain_auth_required`（M2b 机制有效），用户授权一次（单条目，单弹框）。
- 真实库：contacts 5、members 17、sessions、search 正常；白名单外文件 0、无 cache、源目录无变化、无残留 daemon。
- `favorites` 返回 `missing_key`（favorite.db 无密钥），行为正确。
- 新发现，转 M2d：
  1. 公众号（gh_）`history` 返回 0 条且 `complete=true`，未扫描 `biz_message_0.db`（缺密钥），违反 S2。
  2. 折叠占位会话（订阅号/服务号文件夹）`history` 报 `chat_not_found`，其中一个 `kind` 被标为 private。
  3. `sns-feed` 0 条 `complete=true`，待核实是否真无数据。
  4. 验收脚本取第一个会话做 history，碰到占位会话即失败。
