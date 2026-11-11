# M2d：公众号分片、折叠会话与 sns 空结果

前置：M2c 已提交（`4569b48`）。真实库验收（2026-11-12）发现以下问题，均与 S2（失败不得伪装成空结果）有关。

## 1. 公众号消息分片（S2）

现象：对 `gh_` 公众号会话执行 `history`，返回 0 条、`meta.complete=true`，`meta.sources` 只列出 `message_0/1/2`。本机 `message/` 目录中还有 `biz_message_0.db`，没有密钥（M0：缺密钥库之一）。

要求：
- 分片发现统一枚举所有消息类分片：`message_\d+\.db` 与 `biz_message_\d+\.db`（以及目录中其他符合消息表结构的分片，自行确认，不要硬编码数量）。两类分片的 `Msg_*` 表结构以合成夹具为准（参照 M0 findings 中 message 分片结构）。
- `history`、`search`、`timeline`、`unread`、`stats` 等跨分片查询：任何一个**可能**包含目标会话消息的分片无法读取（缺密钥、打开失败）时，`meta.complete=false`，并在 `warnings` 中列出分片与原因。对于 `history <chat>`：能通过 `Msg_<md5(username)>` 判断表存在与否的分片按实际判断；无法打开的分片无法判断，按“可能包含”处理。
- 有密钥时公众号消息能正常读出（合成库测试：`biz_message_0.db` 中的表与 `message_N` 合并排序）。
- doctor 的“关键分片密钥”检查中给出具体缺失的分片名和影响（“公众号消息不可读”）。

## 2. 折叠占位会话

现象：会话列表中的订阅号/服务号文件夹等占位条目（例如 `brandsessionholder`、`brandservicesessionholder`、`@placeholder_foldgroup` 一类，以真实上游代码和合成数据为准），`history` 返回 `chat_not_found`；其中一个 `chat.kind` 被标为 `private`。

要求：
- 所有占位条目 `chat.kind = folded`，并在 `Session` 中标注 `is_placeholder: true`。
- 对占位条目执行 `history`/`members` 等，返回专门错误码 `folded_session`，hint 说明它是文件夹而非会话，并提示如何列出其中的会话（如提供 `wx sessions --folded <占位名>` 或在 `sessions` 中以 `--include-folded` 展开；二选一实现并写入 SKILL.md）。
- 补测试。更新 schema 快照。

## 3. sns-feed 0 条

现象：真实库 `sns-feed --json -n 5` 返回 0 条、`complete=true`。sns.db 有密钥且在线打开成功。

要求：
- 新增只输出计数的 example（如 `examples/sns_counts.rs`）：打印 sns.db 各表名与行数，不输出任何内容。Claude 会在本机运行它判断真伪。
- 审查 sns 查询：表名、列名、过滤条件（作者、时间、类型）是否与微信 4.x 实际结构一致；无法匹配预期表结构时报错（`schema_mismatch`），不得返回空结果。
- 合成库测试：有数据时 sns-feed 非空；表结构不符时报 `schema_mismatch`。

## 4. 验收脚本

- `scripts/m1a_acceptance.py`：history 选取第一个 `kind ∈ {private, group}` 且非占位的会话；另对一个 `official` 会话跑 history，断言要么有数据，要么 `meta.complete=false` 且 warnings 非空。
- 已知的密钥缺口（`missing_key`）单列为 `known_key_gaps`（只记命令名与库相对路径），不计入 contract failure；但输出不是信封也不是结构化错误时仍计为 contract failure。
- 运行 `examples/sns_counts.rs` 的逻辑不放进脚本（Claude 单独运行）。

## 验收

- fmt / clippy / test 全绿。
- 真实库验收由 Claude 本机执行。

## 交付

`docs/reports/M2d.md`，含建议提交信息。不要提交。
