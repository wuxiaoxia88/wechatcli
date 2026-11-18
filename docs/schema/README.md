# JSON Schema

本目录中的 JSON 文件是 `wx-core::schema::command_schemas()` 生成的命令契约快照，使用 JSON Schema draft-07。`error.json` 描述所有 JSON 错误。watch 是每次事件输出一个完整列表包装；export 指 JSON 格式。管理命令 init、daemon stop/logs 不属于数据列表。

明确更新快照：

```sh
export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"
cargo run -p wx-core --example m2_schema
cargo test
```

普通测试只比对，不自动更新文件。schema 变化需要审查对应 DTO 与命令行为。所有样例和测试使用代码生成的合成数据。

M3 新增 `sync-pull`、`sync-ack`、`sync-status`、`sync-reset`、`sync-baseline`。文件名中的连字符对应 CLI 子命令空格，例如 `wx sync pull`。`new-messages` 和 `watch` 改为同步事件列表（seq/event/key/message），不再是纯 Message 列表；调用者必须迁移。`message` 可以为 null，撤回和源行丢失都会保留事件键。sync-pull 总是返回 next_cursor（即使 data 为空），用于显式确认或无状态续读。baseline 的 next_cursor 指向回灌起点。

`doctor-disk` 增加 state_db_bytes、journal_rows；后者在 state.db 尚不存在时为 null。所有快照均由 DTO 生成，不含真实微信数据。

M5 的 `mcp-tools.json` 是 MCP tools/list 快照，参数由 schemars 1 生成（JSON Schema 2020-12），不属于 M2 的 command_schemas。包含 11 个工具及其 annotations；普通测试只比较。明确更新后再重跑：

```sh
export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"
WX_UPDATE_MCP_SCHEMA=1 cargo test -p wx-cli schema_snapshot
cargo test -p wx-cli schema_snapshot
```

更新命令会先写文件；因 include_str 在编译时读取旧快照，第一次可能比对失败，第二次重新编译后应通过。
