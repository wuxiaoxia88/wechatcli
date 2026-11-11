# M2c：CLI 契约漏改修复（静默空结果）

前置：M2b 已提交（`b94a270`）。真实库验收发现 M2 遗留缺陷，违反 S2（失败不得伪装成空结果）。

## 现象

M2 把 daemon 响应统一为 `{ "data": [...], "meta": {...}, "next_cursor": ... }`，但以下 CLI 命令仍按旧字段取值，取不到就 `unwrap_or(Value::Array(vec![]))`，于是**静默输出空数组**、退出码 0、没有 `meta`：

`crates/wx-cli/src/cli/` 下的 `contacts.rs`（取 `"contacts"`）、`members.rs`（`"members"`）、`favorites.rs`（`"items"`）、`biz_articles.rs`（`"articles"`）、`sns_feed.rs`、`sns_search.rs`（`"posts"`）、`sns_notifications.rs`（`"notifications"`）、`watch.rs`（`"sessions"` 等）。

真机：`wx contacts --json -n 5` 输出 `[]`，实际有联系人。

## 要求

1. 以上命令全部改为与 `sessions.rs` 相同的模式：`emit_warnings` + `print_response`，`--json` 输出完整信封（`data`/`meta`/`next_cursor`）。逐个核对 daemon 端对应 handler 的实际返回结构，不要猜。
2. 全仓库排查同类问题：CLI 层任何 `.get("<字段>")...unwrap_or(...)` 从响应中取值的写法，取不到时必须报错（`internal`，说明缺少字段），不得回退为空值。在报告中列出每处位置与处理。
3. 回归测试：对**每一个**数据命令（以 `docs/schema/` 列出的命令为准），用合成库端到端（或以 daemon handler 输出喂给 CLI 输出层）断言：`--json` 输出是带 `data` 与 `meta` 的对象；合成库中有数据时 `data` 非空。这条测试必须能抓住本次缺陷（先在修复前确认它失败）。
4. 对照 `docs/schema/*.json` 快照，确认 schema 与修复后的实际输出一致；不一致就以信封为准更新 schema。
5. `scripts/m1a_acceptance.py`：白名单加入 `daemon.lock`、`daemon.status`（与 `disk` 模块白名单保持一致，最好从一处来源读取或在脚本注释中标注同步点）；命令列表补上 `members <最近一个群>`、`favorites -n 5`、`sns-feed -n 5`（只计数）。凡 `--json` 输出不是带 `data` 的对象即计为 contract failure。

## 验收

- fmt / clippy / test 全绿。
- 真实库验收由 Claude 本机执行：`scripts/m1a_acceptance.py` 全部通过、contract failure 为 0、无白名单外文件。

## 交付

`docs/reports/M2c.md`，含排查清单与建议提交信息。不要提交。
