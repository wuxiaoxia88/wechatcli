# M6j：全项目审计——坏掉的、不一致的、低效的、不再需要的

前置：HEAD `1f14d7a`，工作区干净。先读 `AGENTS.md`、`docs/ARCHITECTURE.md`（第 3 节硬约束）、`docs/AGENT_GUIDE.md`、`README.md`。

## 目标

通读整个仓库（`crates/`、`scripts/`、`docs/`、根目录文件；`refs/` 只读、不在审计范围内），找出四类问题：

1. **坏掉的**：逻辑错误、错误处理不当（可预期的失败落成 `internal`、吞掉错误、返回伪装成空结果）、边界条件、资源泄漏、竞争、失效的路径或命令、测试名不副实。
2. **不一致的**：代码与文档不一致（README / AGENT_GUIDE / SKILL / integrations / deploy-new-mac / dev-signing / ARCHITECTURE / schema / `--help` 文案）；文档之间互相矛盾；同一概念在不同命令中行为、参数名、错误码、默认值不同；CLI 与 MCP 行为不一致。
3. **低效的**：重复查询或重复打开数据库、不必要的全量扫描、热路径上的多余分配或拷贝、daemon 空闲时的无谓工作、明显可以复用却重复实现的代码。
4. **不再需要的**：从上游继承、本项目已不用的代码、依赖、文件和配置；死代码；过时注释；只针对 Windows/Linux 或微信 3.x 的遗留（本项目只支持 macOS + 微信 4.x，见 ARCHITECTURE）；`.gitignore` 中与本项目无关的条目；重复文件。

线索（先核实，不要预设结论）：

- 根目录的 `install.sh` 与 `scripts/install.sh`；
- `docs/old-main-port-audit.md`、`docs/macos-3x-vs-4x-decryption-guide.md`；
- `crates/wx-core/src/scanner/windows.rs`、`linux.rs`；
- `.gitignore` 里的 Windows hook 文件条目；
- `scripts/extract-key.command`、`scripts/dev-sign.sh` 是否仍与现行流程一致；
- `config.example.json` 的字段是否与实际配置解析一致；
- `THIRD_PARTY_NOTICES.md` 是否与当前 `Cargo.lock` 一致；
- `history`/`attachments`/`timeline` 已废弃的 `--offset`、`--after`/`--before`；`new-messages` 与 `watch` 的定位重叠。

## 处理规则

### A. 可以直接修（必须同时满足：有把握 + 有证据 + 不改变对外契约）

- 明确的 bug，并附回归测试（合成数据）；
- 文档与代码不一致时，**以代码的实际行为为准改文档**。如果代码行为本身才是错的，归入 B；
- 有证据证明未被使用的私有代码、函数、模块、依赖：用编译器、clippy 或 `grep` 全仓库证明没有引用。删依赖后必须 `cargo build --locked` 通过；如果 `Cargo.lock` 变化，在报告里列出；
- 过时注释、错别字、明显的重复代码合并（行为不变，测试覆盖）；
- 低效但改法局部、行为等价、有测试覆盖的优化。

### B. 只列出、不修改（交给用户审）

- 任何会改变对外契约的改动：CLI 参数或子命令的增删改、JSON 字段、错误码、默认值、MCP 工具；
- 删除整个文件（文档、脚本、源文件模块），**即使你认为它没用**；
- 删除或弃用用户可见的功能（例如 `--offset`、`watch`、`new-messages`）；
- 需要真实数据、真实微信或性能测量才能确认的问题；
- 架构层面的取舍、较大的重构。

B 类每一条写清：**位置**、**问题**、**证据**、**影响**、**建议做法**、**风险**、**工作量（小/中/大）**，以及**是否需要真机验证**。

## 约束

- 遵守 `docs/ARCHITECTURE.md` 第 3 节全部硬约束。不访问真实微信数据或钥匙串，不执行 sudo。`refs/` 只读。
- 不修改 `docs/tasks/`、`docs/reports/` 里已有的历史文件（它们是历史记录）。
- 版本号保持 0.7.0。

## 验收

- `export CARGO_TARGET_DIR=/tmp/wechatcli-target`，`source ~/.cargo/env`；`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 全部通过，`cargo build --release --locked` 成功；`python3 -B scripts/test_acceptance.py`、`python3 scripts/test_wechat_after_upgrade.py` 通过。
- 真实数据验收由 Claude 在本机执行。

## 交付：`docs/reports/M6j.md`

1. 审计方法与覆盖范围（读了哪些文件，用了哪些检查手段）；
2. **A 类：已修复清单**，每条写明问题、证据、改动、测试；
3. **B 类：待审清单**，按影响从大到小排序，字段按上文要求；
4. 测试命令与结果摘要、未验证项、建议提交信息。

不要提交，不要 push。

## 返工（Claude 本机验收发现，属于 A 类）

真实数据上，`wx biz-articles -n 5 --json` 返回 `complete=false`，warnings 里只有一条 `partial_read_failed`（message：“部分字段或辅助查询失败，结果不完整”，source 为空），端到端验收因此失败 1 项。`biz.rs` 自 M6b 后没有改动，推断是近几天收到的某篇公众号推送 XML 无法解析或缺少字段，触发了 `parse_biz_xml_items` 里的 `observe::warn()` / `warn_default()`。

这与 M6f 定下的规则不一致：在 history/search/timeline 中，单条消息的解析问题（`xml_parse_failed`、`xml_field_invalid`、`sender_unknown`）只作为提示性 warning，**不影响 complete**，并且只报告本页返回的条目。

要求：

1. 盘点 `crates/wx-core` 中所有通过通用 `observe::warn()`、`warn_default()`、`warn_ok()`、`warn_or()` 等机制产生 `partial_read_failed` 的位置。逐个归类：
   - **单条记录的解析或字段问题**（某篇文章、某条朋友圈、某条收藏的 XML 或字段异常）：改为与 M6f 一致的提示性 warning（复用 `xml_parse_failed` / `xml_field_invalid` 等已有代码），不影响 `complete`；source 用该条记录的稳定标识或相对库路径，不得包含账号标识或内容。只报告实际返回给调用方的那些条目。
   - **查询级问题**（表或库打不开、prepare 失败、整批读取失败、辅助查询失败）：保持 `partial_read_failed` 和 `complete=false`，并尽量补上相对库路径作为 source。
   - 在报告里列出每个位置的归类结果。
2. 至少覆盖 `biz.rs`、sns、favorites、contacts/members、stats、attachments。
3. 合成测试：一个 biz 库里放一篇 XML 损坏的文章和若干正常文章，断言 `complete=true`、warning 为提示性代码，且正常文章都能返回；再构造一个表读取失败的场景，断言 `complete=false`。sns、favorites 各补一个同类用例。
4. 同步检查 `scripts/acceptance.py` 的分类逻辑与新规则一致；`docs/AGENT_GUIDE.md` 第 7 节的 warnings 说明如有需要一并更新。
5. 在 `docs/reports/M6j.md` 追加“返工”一节。不要提交。
