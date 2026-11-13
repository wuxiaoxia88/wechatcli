# M6f：timeline 游标翻页与 extract 目标已存在的报错

前置：M6e 已提交，当前 HEAD 为 `02c4a16`。先读 `AGENTS.md`、`docs/ARCHITECTURE.md`，以及 `docs/AGENT_GUIDE.md` 的 3.2、5.2、5.5、5.8 节。

本任务只修下面两处缺陷，不改变其他命令的语义。

## 1. timeline 的 `next_cursor` 无法回传

现象（2026-11-13 本机实测，wx 0.7.0）：

- `wx timeline -n 3 --json` 返回非空的 `next_cursor`（约 220 字符的不透明字符串）。
- CLI 没有 `--cursor` 参数；把它传给 `--after` 会返回 `invalid_argument`，因为 `--after` 只接受时间。
- 目前只能用 `--offset` 翻页，或者用 `--after <上一页最旧时间>` 翻页。后者在同一秒有多条消息时会漏掉。

要求：

- 给 `wx timeline` 增加 `--cursor <CURSOR>`，语义与 `history` / `search` 的 `--cursor` 保持一致：
  - 不透明游标；
  - 绑定账号数据目录与查询条件（`--since`、`--until`、`--type`）；条件变化时返回 `invalid_cursor`；
  - 按与第一页相同的稳定排序键继续，同秒多条不重复、不遗漏；
  - 最后一页的 `next_cursor` 为 `null`。
- 如果 timeline 现有的 `next_cursor` 编码与 history/search 不一致，统一成同一套机制；不要自行发明第三种格式。
- `--cursor` 与 `--offset`、`--after` 不能混用：同时传入时返回 `invalid_argument`，并在 hint 里说明。`--offset` 和 `--after` 保留兼容，在 `--help` 中注明推荐改用 `--cursor`。
- IPC 的 `Request::Timeline` 加上 cursor 字段，保持旧客户端兼容（`serde(default)`）。
- 合成库测试：
  - 跨多个会话、跨多个分片，构造同一秒内有多条消息的情形，用 `--cursor` 逐页读完，结果与一次性大 `-n` 读取的序列完全一致（按 `key` 比对，无重复、无遗漏）；
  - 改变 `--since` 后使用旧游标，返回 `invalid_cursor`；
  - `--cursor` 与 `--offset` 同时传入，返回 `invalid_argument`。
- MCP 目前没有 timeline 工具，本任务**不新增 MCP 工具**。

## 2. extract 目标文件已存在时报 `internal`

现象：`wx extract <attachment_id> -o <已存在的路径> --json`，未加 `--overwrite` 时返回 `internal`。

要求：

- 返回明确的错误码 `output_exists`。`message` 说明目标已存在；`hint` 提示加 `--overwrite` 或换一个路径。错误信息里不回显完整路径：只给文件名，或用 `<输出路径>` 代替。
- 同时检查 extract 的其他可预期失败，同样不要落成 `internal`，各给明确的错误码：输出目录不存在、输出目录不可写、`attachment_id` 无效或过期、源文件找不到。已有合适的错误码就复用（如 `invalid_argument`、`permission_denied`、`source_not_found`），在报告里列出最终映射。
- 加了 `--overwrite` 时，行为保持不变。
- 写入过程要保证**不留下半成品**：如果当前实现是直接写目标文件，改为先写同目录的临时文件，再原子 rename。失败时清理临时文件。
- 补测试：目标已存在且未加 overwrite、目录不存在、无效 attachment_id、overwrite 正常覆盖。使用合成数据，不读取真实微信文件。

## 3. 文档

- 更新 `docs/AGENT_GUIDE.md`：
  - 3.2 节 timeline 一行加上 `--cursor`；
  - 5.5 节改为推荐用 `--cursor` 翻页，删掉“timeline 返回的 next_cursor 目前不能回传”这段说明；
  - 5.8 节删掉“当前版本会返回 internal”，改为 `output_exists`；
  - 第 7 节错误码表加入 `output_exists`，以及第 2 节里新增的其他错误码。
- 同步更新 `SKILL.md` 与 `docs/schema/`：timeline 的 schema 如有变化，就用 `cargo run -p wx-core --example m2_schema` 重新生成。

## 4. 约束

- 遵守 `docs/ARCHITECTURE.md` 第 3 节全部硬约束。不访问真实微信数据或钥匙串，不执行 sudo。
- 错误信息不得包含密钥、wxid、聊天内容或账号目录名。
- 版本号保持 0.7.0。

## 5. 验收

- `export CARGO_TARGET_DIR=/tmp/wechatcli-target`，`source ~/.cargo/env`；`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 全部通过，`cargo build --release --locked` 成功。
- 真实数据验收由 Claude 在本机执行。

## 6. 交付

`docs/reports/M6f.md`：做了什么、timeline 游标设计（与 history 是否共用）、extract 错误码映射、测试命令与结果摘要、未验证项、建议提交信息。不要提交，不要 push。

## 7. 返工：timeline 的 complete 回归（Claude 本机验收发现）

真实数据上，改版后的 `wx timeline -n 5 --json` 返回 `meta.complete=false`，warnings 有 45 条：8 条 `sender_unknown`，37 条 `xml_parse_failed`。其中不少 `sender_unknown` 的 source 指向**不在本页结果里**的消息。改版前同一命令是 `complete=true`。`history` 与全局 `search` 在同一份数据上，遇到同类提示性警告时 `complete=true`。端到端验收因此多出 1 项失败。

要求：

- timeline 的 `complete` 判定与 history/search 保持一致：`sender_unknown`、`xml_parse_failed`、`xml_field_invalid` 这类单条消息的解析提示，不得把 `complete` 置为 false。只有分片不可读、缺密钥、表读取失败等“可能漏数据”的情况，才置为 false。先确认 history/search 的现行规则，直接复用，不要另立一套。
- warnings 只报告**本页实际返回的消息**相关的条目，以及影响本次查询完整性的分片级问题。不要把为了排序而扫描、但没有返回的消息的解析警告带出来。同样检查 history/search 是否有这个问题；如有，一并修正，并在报告里说明。
- 补合成测试：构造会产生 `sender_unknown` 和 `xml_parse_failed` 的消息，其中一部分落在本页之外；断言 `complete=true`，且 warnings 只涉及本页消息。另外再构造一个缺密钥的分片，断言 `complete=false`。
- 在 `docs/reports/M6f.md` 追加“返工”一节，写明根因和修复方式。仍然不要提交。
