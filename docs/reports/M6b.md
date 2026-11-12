# M6b：M6 验收问题修复

## 状态与范围

实现和合成验证已完成；真实数据库验收未验证，由 Claude 本机执行。
特别是第 4 项真实 SNS 失败的根因尚未确认，不能宣称真实 acceptance 已退出 0。
本次没有读取真实微信库或访问真实 Keychain，没有安装/替换现用二进制，未提交、未 push。

## 修改

1. 恢复 acceptance 的 `known_key_gaps`。纯 missing_key 的不完整响应、missing_key
   错误单列命令标签和数据库相对路径，不计 failure；混合告警、无告警的不完整响应、
   其他错误、普通非 envelope 输出、非零成功响应仍失败。
   CLI 与 MCP 共用分类。输出命令标签，不输出带聊天参数的完整 argv。
   doctor 增加结构化 `missing_sources` / `known_key_gap`，仅可选库或公众号库缺钥
   单列；混有普通消息库缺钥仍失败。不解析可能含敏感信息的 detail/fix 字符串。
   MCP 状态的核心缺钥告警补充相对 source。
2. biz-articles 从磁盘枚举公众号分片，不能只遍历已有密钥列表。
   缺钥由 DbCache 返回带 `details.source` 的 typed `missing_key`；没有任何公众号源
   则明确 `source_not_found`。增加缺钥码和相对路径断言。
3. 旧 `find_msg_shards` 按目标会话应用 M3c 相关性规则；stats、attachments 的
   unknown_shards 同样按会话过滤，members 的群成员响应忽略无关公众号分片。
   history、定向 search、export 已共用 messages_page；voice 读取指定消息使用同一路径。
   unread 当前没有 `<chat>` 参数（只有会话类型 filter），仍按全局命令处理；
   sessions、global unread、timeline 保留全局完整性诊断。
4. SNS XML 无效或没有 TimelineObject 使用 `sns_unsupported_format`，保留既有回退
   结果与 complete=false，不将未知格式静默视为成功；README 记录限制。
   媒体尺寸、大小、时长原先只解析整数，新增小数支持，保留小数精度；
   非法数字使用 `sns_invalid_numeric_field`。合成小数时长/尺寸测试通过。
   扩展 sns_counts：除各表行数外，对 SnsTimeLine 输出总行数与各错误类别涉及的行数；
   单行多种告警可分别计入类别，同一类别每行只计一次。类型不匹配单列
   `sns_column_type_mismatch`。不输出行标识、正文、作者、密钥或源目录绝对路径。
   小数支持是代码中可复现的格式修复，未验证其是否就是真实库失败原因。
5. 主程序在启动迁移/Keychain 配置之前解析参数，帮助和版本直接退出；
   asr、daemon stop、doctor --disk 提前分流，不进入迁移与 Keychain 读取。
   保留原有 --json 参数错误输出路径。
   子进程用临时 HOME、合成配置和损坏的 pending_keys.json 验证独立入口成功且
   交接文件未变化；离线 install 用缺失模型目录验证进入模型错误路径
   `asr_install_failed`，没有进入迁移路径。安装帮助入口成功。

## 缺钥映射审计

| 命令/路径 | 审计结果 |
| --- | --- |
| biz-articles | 已修复空密钥列表绕过数据库访问后返回 internal 的路径；合成缺钥测试通过 |
| sessions / unread | session 库走 DbCache::get，typed missing_key 经 anyhow 保留；消息分片失败为结构化告警 |
| contacts / members | 联系人库加载走 DbCache::get；members 回退分片诊断保留错误类别 |
| history / search / export / timeline / new-messages / voice | messages_page / message_by_key 路径保留 typed 错误或带 source 的告警 |
| stats / attachments | open_query_conn 缺钥告警保留 missing_key；会话范围已过滤无关公众号分片 |
| extract | message_resource 库走 DbCache::get；后续 context 不覆盖 typed missing_key |
| favorites | favorite 库走 DbCache::get，typed missing_key 保留 |
| sns-feed / sns-search / sns-notifications | sns 库走 DbCache::get，typed missing_key 保留；XML 解析是独立问题 |
| sync / MCP 查询 | ingest/pull/status 及共用查询保留 missing_key；MCP status 核心缺钥增加 source |
| key list / doctor | Keychain 自身错误沿既有结构化错误链；缺库覆盖检查增加结构化分类 |

审计为代码检查，未对以上所有命令逐一运行真实缺钥场景。DbCache::get 本身在缺钥时
返回 Err，而非 Ok(None)，因此调用处旧 `.context("无法解密...")` 不会覆盖该错误。
未发现第二个与 biz-articles 相同的“空密钥列表直接 internal”路径。

## 验证

所有 cargo 命令均先设置：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
```

- 每步运行 `cargo test`。中间修正过新增测试参数和夹具告警；最终全部通过。
- `cargo fmt --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过。
- `cargo test`：222 passed、3 ignored、0 failed（包括既有隔离子进程测试）。
- `cargo build --release`：通过；产物 `/tmp/wechatcli-target/release/wx`，0.7.0。
- `python3 scripts/test_acceptance.py`：17 项合成检查通过，含 CLI/MCP 流程、
  doctor 已知缺钥单列、纯缺钥与混合失败、隐私标记不泄露、磁盘/卸载检查。
- `git diff --check`：通过。

新增分片测试验证普通会话 stats/attachments 不产生无关 biz 分片告警、群成员响应
在 biz 缺钥时仍 complete=true，全局 unread/timeline 保留 biz 打开失败告警。
旧查询的测试环境缺少持久化查询元数据配置会产生独立 partial_read_failed，
故 stats/attachments 测试断言无 biz 来源告警，不屏蔽其他错误来强求 complete=true。

## 未完成项与遗留问题

- **未验证**：真实 SNS 失败根因及修复效果；需要下面的 count-only 本机诊断。
  如果仍有 partial_read_failed 或其他类别，不能把它归入已知缺钥，也不能宣称 M6b
  已通过完整验收。需根据诊断类别继续修复或明确上游不支持的格式。
- **未验证**：实际模型安装成功路径（需要校验通过的模型）；本次验证帮助、状态、
  安装失败的模型错误路径均不触发迁移，未下载模型。
- **未验证**：真实 Keychain、CLI/MCP 查询、安装和 acceptance 退出 0。
- 未修改微信源库、系统设置、refs/；未解密落盘，未生成音频中间文件。
- Intel 构建与原生语音库仍需独立本机验证；本次未扩展支持范围。

## Claude 本机操作

先运行 count-only 诊断，只将表结构、计数和错误类别写入验收记录：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo run -p wx-core --example sns_counts
```

查看 `failed_rows_by_category`：为空表示该诊断未复现行级解析告警；
unsupported_format 表示 XML 或 TimelineObject 不支持；column_type_mismatch
表示列值类型不符合预期；其他类别需继续定位。表读取或结构检查失败时示例非零退出，
仅输出通用失败标签，不打印数据库异常文本。

然后安装，停止持有旧代码的 daemon，执行真实验收（真实参数不复制到报告）：

```sh
scripts/install.sh
"$HOME/.local/bin/wx" daemon stop
python3 scripts/acceptance.py "$HOME/.local/bin/wx" --chat '<会话>' --group '<群>' --voice-message '<语音标识>'
```

要求 exit 0、failure_count=0；known_key_gaps 单列，不能有 SNS 或其他非缺钥失败。
若需仓库内产物，先 `mkdir -p target/release`，再 `rm -f target/release/wx`，
最后 `cp /tmp/wechatcli-target/release/wx target/release/wx`。
本次不操作现用产物或真实密钥，不执行 sudo。

建议提交信息：

```text
fix: classify known key gaps and isolate per-chat shard failures
```

## Claude local acceptance (2026-11-12, not passed)

- fmt / clippy / test rerun all green; reinstalled `~/.local/bin/wx`; `wx --version` no longer touches the Keychain; user re-authorized.
- members / history / search / export are `complete=true` for non-official chats (relevance rule in effect); biz-articles returns `missing_key`.
- **Regression**: on the real database, `sns-feed` / `sns-search` return `internal` "查询失败" (before M6b they returned data with a warning). Suspected cause: the new full-table read `SELECT tid, user_name, content FROM SnsTimeLine` reads `tid` as `i64`, but the real column type does not match. The internal error discards the underlying cause, so it cannot be diagnosed.
- **Script crash**: `scripts/acceptance.py` `classify()` raises AttributeError when `error.details` is `null`.

## M6c（2026-11-12）

### 原因与修复

- SNS 回归的代码原因：feed/search 将 `SnsTimeLine.tid` 强制读为 i64，任一行类型不符就由 `row?` 中止整次查询。真实库各列存储类型尚未验证，不能确认真实库具体触发类型。
- feed/search 统一使用宽容字段读取：INTEGER 转字符串，TEXT/BLOB 按 UTF-8 转换，tid 再解析为 i64；NULL 作者/内容为空，NULL 或不可转换 tid、无效 UTF-8、其他不可转换类型跳过该行。跳过行汇总为 `sns_column_type_mismatch` warning，消息只含计数；保留完整性标记，不返回伪装完整的空结果。search 对 content 使用 `CAST(... AS TEXT)`，使 BLOB XML 同样可搜索。
- internal 响应补充 `details.cause_kind`：仅使用类型匹配后的固定类别、列索引、SQLite 实际类型或 extended code；不使用错误 Display/Debug 中的私有字符串。未知原因标为 `unclassified`。daemon 在序列化每个 internal 响应时向既有轮转日志写一行同类诊断；使用安全生成的类别，不经过会遮盖所有字符串的通用日志宏。
- acceptance.py 的 details/meta/error 连续 `.get()` 读取均处理 null；warnings 为 null 也不会崩溃。新增分类测试，并让合成 MCP 错误带 `details: null`、`meta: null`，覆盖实际脚本运行路径。
- `crates/wx-core/examples/sns_counts.rs` 调用的计数诊断增加 `column_storage_types`：枚举 SnsTimeLine 所有列，输出每列 `typeof()` 名称到行数的分布。只输出结构和统计，不输出行值。

### 验证

所有 cargo 命令均先执行：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
```

- 四个实现步骤后各运行 `cargo test`：全部通过，0 failed。
- `cargo fmt --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过。
- 最终 `cargo test`：通过；覆盖合成 SQLCipher 中 TEXT/BLOB tid、NULL 字段、坏行跳过、feed/search、类型分布、带私有上下文的 rusqlite 类型错误脱敏。
- `python3 scripts/test_acceptance.py`：通过；5 项基础合成检查、6 项磁盘/卸载检查、6 项分类检查、4 项 nullable 诊断检查。
- `cargo build --release`：通过，产物 `/tmp/wechatcli-target/release/wx`；未复制或安装。

### 未完成项、遗留问题与本机操作

真实 SNS 数据、Keychain、daemon.log 实际写入、安装后 CLI/MCP 和真实 `acceptance.py` exit 0：**未验证**，由 Claude 在本机验收。真实数据未读取；未修改 refs、系统设置或微信签名，未提交、未 push，未替换现用 wx。

Claude 本机运行（实际会话参数不要写入报告）：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo run -p wx-core --example sns_counts
scripts/install.sh
"$HOME/.local/bin/wx" daemon stop
"$HOME/.local/bin/wx" sns-feed --json
"$HOME/.local/bin/wx" sns-search '<关键词>' --json
python3 scripts/acceptance.py "$HOME/.local/bin/wx" --chat '<会话>' --group '<群>' --voice-message '<语音标识>'
```

验收要求：SNS 不再返回 internal；无法转换行有类别与计数；验收脚本 exit 0。若仍有 internal，只记录脱敏 cause_kind 和类型统计，不记录行内容或标识。

遗留限制：无法转成 i64 的 tid（包括超范围数值）仍会明确跳过；不是静默回退。现有真实库/Keychain ignored 测试继续留给本机执行。本次保留既有 M6b 工作树修改。

建议提交信息：

```text
fix: tolerate SNS storage types and retain redacted internal diagnostics
```

## Claude 本机验收（2026-11-12）

环境：本机 WeChat 4.2.0，`sh scripts/install.sh` 安装到 `~/.local/bin/wx`，钥匙串已重新授权。

验收中 Claude 追加的修复（均已含测试）：

1. 朋友圈 internal 的真实根因：`PostMedia` 的 width/height/total_size/video_duration 声明为 `i64`，真实库中视频时长为小数，导致整条 sns 查询失败。改为 `serde_json::Number`，新增 `post_media_numbers` 测试，并更新 schema 快照（sns-feed/sns-search）。
2. `WX_DEBUG_ERRORS`：只有前台运行 daemon 并显式设置该变量时，才把完整错误链写到 stderr，供本机排障；后台运行时不落盘、不写日志。
3. doctor“关键分片密钥”失败分支：之前没有填 `missing_sources`，导致 `known_key_gap()` 恒为 false。另外 `DoctorCheck` DTO 缺少 `missing_sources` / `known_key_gap` 字段，envelope 转换时会把它们丢掉。现已补齐字段，新增 `doctor_check_fields` 回归测试，并更新 `docs/schema/doctor.json`。
4. `scripts/acceptance.py`：`sessions_incomplete` 只在与 `missing_key` 同时出现时才视为派生的已知缺口。

结果：

- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 全绿（wx-core 194 passed / 3 ignored，其余 crate 全部通过）。
- `scripts/acceptance.py` 跑 24 条 CLI 命令 + 11 个 MCP 工具：`failure_count 0`，exit 0。sns-feed / sns-search 均 complete；语音转写 complete；源目录变更文件数为 0；白名单外文件数为 0。
- 已知缺口（不计入失败）：`message/biz_message_0.db`（公众号）、`favorite/favorite.db` 等可选库缺密钥，涉及 sessions/unread/timeline/biz-articles/favorites/sync-status 及对应 MCP 工具。

补充验收（同日）：

- `scripts/disk_watch.py --interval-minutes 1 --samples 31`：quota_failure_count 0，白名单外文件 0。期间 3 分钟负载（1722 次调用，非零退出 0）没有新增日志。空闲时只有新消息到达才写入（每条约 20KB WAL）。增量路径按设计在 WAL ≥1MB、每 1000 次写入或单批 ≥5000 变更时 TRUNCATE，不是泄漏。
- `uninstall.sh`：两种模式的 dry-run 清单正确且不删除文件；非法参数 exit 2；回答 n 时取消（exit 1）且二进制保留；`--keep-data` 回答 y 时停止 daemon（pid/socket 已清理）并删除二进制，配置、模型、state.db、日志与钥匙串条目保留；`install.sh` 重装后二进制哈希与卸载前一致，无需重新授权，history / sync status / doctor / Claude Code MCP 均恢复。完整卸载（删数据与钥匙串）未实际执行：不可逆，且恢复需要 sudo 重新取钥，只验证了 dry-run 清单。
