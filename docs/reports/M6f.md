# M6f 实现报告

## 完成内容

基于 HEAD 02c4a16，版本保持 0.7.0。未提交、未 push；未修改 refs/，未访问真实微信数据、登录钥匙串，未执行 sudo 或修改系统设置。

- timeline 增加 CLI --cursor，并通过 Request::Timeline.cursor 传递；IPC 字段使用 serde(default)，旧请求省略该字段仍可解析。
- CLI 拒绝 cursor 与显式 offset（包括 0）或 after 混用，返回 invalid_argument 及移除冲突参数的 hint。服务端同样检查非零 offset 与 after。旧 IPC 的 offset 为数值且默认 0，服务端无法区分省略与显式 0；CLI 完整检查这一情况。
- 保留 offset 与 after 的兼容语义，帮助文字推荐改用 cursor；未新增 MCP 工具。
- extract 对预期失败提供结构化错误，并去除资源错误和 image-key 日志里的账号标识。
- 更新 docs/AGENT_GUIDE.md 和 SKILL.md；重新生成 docs/schema/，输出 schema 无差异。

## timeline 游标设计

直接复用 history/search 的 page::messages_page、Cursor v1 编解码和 scope 校验，没有新增游标格式。scope 包含数据库目录、时间窗、类型等条件的摘要，不输出账号路径。排序按 (create_time, sort_seq, shard, local_id, table) 降序，table 为最终同值区分项；最后一页 next_cursor 为 null。

移除原先随 limit/offset 变化、最多 48 个候选会话的截取，改由现有全局分页器读取各消息分片中的消息表。这样不同页大小不会改变游标绑定的会话集合，也不会翻到冷会话时遗漏记录。全局分片不可读仍通过 meta 报告。

## extract 错误码映射

| 情况 | code |
|---|---|
| 目标已存在，未 overwrite（包括悬空符号链接） | output_exists；message 使用 <输出路径>，hint 提示 --overwrite 或换路径 |
| 输出目录不存在、父路径不是目录、目标是目录 | invalid_argument |
| 输出目录不可写或源文件读取权限不足 | permission_denied |
| attachment_id 编码/版本无效 | invalid_argument |
| attachment_id 对应资源行不存在或已过期 | invalid_argument |
| 本地源文件未下载、已清理或读取时消失 | source_not_found |
| 其他源文件读取失败 | media_read_failed |
| 其他输出写入、同步或原子发布失败 | output_write_failed |
| 资源库缺密钥 | missing_key |

写入在目标同目录创建 0600、create_new 的临时文件，写完并 sync_all 后发布。overwrite 使用 rename；未 overwrite 使用 macOS renamex_np(RENAME_EXCL)，防止校验后被并发创建的目标遭覆盖。RAII 清理临时文件，常规错误路径不留下半成品；原目标在发布前保持原样。进程被强制杀死或断电时的临时文件回收未验证。

## 验证

所有 cargo 命令均先执行：

    source ~/.cargo/env
    export CARGO_TARGET_DIR=/tmp/wechatcli-target

- 分步 cargo test：最终通过；早期测试将夹具自带数据库文件计入输出文件数，已改为检查无临时文件残留。
- cargo fmt --check：通过。
- cargo clippy --all-targets -- -D warnings：通过。
- cargo test：通过。wx-core 202 passed、4 ignored；wx-cli 单测 25 passed；wx-daemon 4 passed；其余集成测试和 doc-tests 全部通过。4 个既有 ignored 项未运行。
- cargo run -p wx-core --example m2_schema：通过，docs/schema/ 无变化。
- cargo build --release --locked：通过（optimized release，46.74 秒）；产物 /tmp/wechatcli-target/release/wx，未安装或替换现有产物。
- release wx timeline --help：通过，显示 --cursor，offset/after 均注明推荐改用 cursor。
- git diff --check：通过。

新增测试覆盖：

- 合成 SQLCipher 库、两个会话、两个分片、同秒同 sort_seq 的 20 条消息；每页 3 条与一次读取 100 条的 key 序列完全相同，最终游标为空。
- 改变 since 拒绝旧游标；cursor 与 offset/after 冲突及 hint；CLI 显式 offset 0 也拒绝。
- 旧 IPC timeline 请求默认 cursor=None。
- 输出已存在时不改原内容；目录不存在；无效 attachment_id；正常 overwrite。
- 合成输出目录不可写、错误码映射和临时文件清理。

## 未验证项、遗留问题及本机操作

真实微信查询、真实 Keychain、安装替换后的 daemon/CLI 端到端交互、Intel macOS 均未验证，由 Claude 在本机执行。不绕过沙箱限制。全局 timeline 遍历更多消息表的真实数据性能未验证；本任务不改查询器的其他性能策略。无其他未完成实现项。

本机验收建议（仅用户/Claude 本机执行，避免记录真实输出）：

    # 如需替换仓库内产物，必须先删除再复制
    rm -f target/release/wx
    cp /tmp/wechatcli-target/release/wx target/release/wx
    target/release/wx daemon stop
    target/release/wx timeline --help
    target/release/wx timeline -n 3 --json
    # 把本机结果的 next_cursor 原样传回，保持原查询条件
    target/release/wx timeline -n 3 --cursor '<next_cursor>' --json
    target/release/wx timeline --cursor '<next_cursor>' --offset 0 --json
    # 使用本机有效附件 ID、可丢弃的合成输出文件检查覆盖行为
    target/release/wx extract '<attachment_id>' -o '<已存在的测试文件>' --json
    target/release/wx extract '<attachment_id>' -o '<已存在的测试文件>' --overwrite --json

建议提交信息：fix: support timeline cursors and atomic extract output errors

## 返工：timeline complete 与本页诊断

### 根因与修复

检查当前工作树后确认：timeline 已复用 history/search 的 `page::messages_page`，三者现行底层都是 `Meta::warn` 一律设置 complete=false，并没有可直接复用的“解析提示不影响完整性”分类规则。这与本机验收观察到的 history/search complete=true 有差异；本轮未访问真实数据，无法确认该差异来自安装产物还是输入消息。没有为 timeline 增设独立规则，修复统一放在三者共用的分页器中。

原分页器在逐表读取候选消息时就把诊断写入查询级 meta，之后才全局排序、offset 截取、去掉用于探测下一页的额外消息。因此页外候选的 sender_unknown、XML 解析提示也会污染本页 warnings 和 complete；history/search 共用此路径，同样有该问题，本轮一并修复。

现在每条候选消息携带自己的诊断，完成排序和截页后才合并本页诊断。单条消息诊断的 source 统一为该消息稳定 key（包含 shard/table/local_id），XML 提示也可准确关联消息。sender_unknown、xml_parse_failed、xml_field_invalid 保留 warnings，但不表示漏行，不影响分页响应的 complete。分片缺密钥、不可读、表读取失败等查询级诊断继续独立汇总，complete=false。其他已有非提示性诊断保持保守判定；按 journal key 读取的完整性语义保持原样。本轮未改游标格式、排序、extract、MCP 或版本号。

### 合成验证

新增合成 SQLCipher 回归测试：两个分片共 8 条消息同时触发 sender_unknown 和 xml_parse_failed，每页仅取 2 条。覆盖 history 范围、全局 search、timeline 共用分页入口及 offset=0/2，断言 complete=true、warnings 恰为本页两条消息各自的两条诊断，不含页外消息。再添加缺密钥分片，通过 q_timeline 验证 complete=false 且保留分片级 missing_key。既有坏表、坏压缩内容与缺密钥测试也保持通过。

所有构建/检查命令执行前均使用：

    source ~/.cargo/env
    export CARGO_TARGET_DIR=/tmp/wechatcli-target

- 分步 `cargo test -p wx-core --lib`：通过，203 passed、4 ignored。
- `cargo fmt --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过。
- `cargo test`：通过；wx-core 203 passed、4 ignored，wx-cli 单测 25 passed、wx-daemon 4 passed，其余集成测试和 doc-tests 全部通过。既有 4 个 ignored 测试未运行。
- `cargo build --release --locked`：通过；产物为 `/tmp/wechatcli-target/release/wx`，未安装或替换现有 wx。
- `git diff --check`：通过。

### 未验证项与交付

真实微信数据上的 timeline/history/search、真实 Keychain、安装后的端到端验收仍为**未验证**，由 Claude 本机执行；没有读取真实数据、执行 sudo、修改系统设置或修改 refs/。本轮无剩余实现项；保留此前报告列出的本机性能与安装验收限制。真实验收时可对相同条件分别执行 timeline/history/search，核对本页解析提示仍保留且 complete=true；缺密钥或分片读取失败应为 false，避免把真实响应写入报告。

保留已有未提交改动，未提交、未 push。建议提交信息：`fix: support timeline cursors and atomic extract errors with page-scoped diagnostics`。

## Claude 本机验收（2026-11-13）

- 复跑 fmt、clippy、test 全部通过；用 Apple Development 证书签名安装后，读取钥匙串不弹框。
- **timeline 游标**（真实数据）：每页 37 条逐页读取，结果与一次性读取的前 400 条顺序完全一致，无重复。改 `--since` 后用旧游标返回 `invalid_cursor`；`--cursor` 与 `--offset` 或 `--after` 同用返回 `invalid_argument`；单用 `--offset` 仍兼容。耗时：单次约 0.15s 变为约 0.5s，可接受。
- **extract**（真实附件）：目标已存在返回 `output_exists`，原文件未被改动；`--overwrite` 正常覆盖；目录不存在、无效 ID 返回 `invalid_argument`；目录不可写返回 `permission_denied`；目标是目录时，即使加 `--overwrite` 也拒绝。没有残留临时文件，错误信息不含路径。
- **第一轮发现回归**：timeline 返回 `complete=false`，并带出页外消息的警告，导致端到端验收失败 1 项。按第 7 节返工后，timeline、history、全局与限定会话的 search 均为 `complete=true`，页外警告为 0。
- `scripts/acceptance.py` 端到端：failure_count 0，exit 0。
