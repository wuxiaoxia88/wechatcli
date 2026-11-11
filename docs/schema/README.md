# M2 JSON Schema

本目录中的 JSON 文件是 `wx-core::schema::command_schemas()` 生成的命令契约快照，使用 JSON Schema draft-07。`error.json` 描述所有 JSON 错误。watch 是每次事件输出一个完整列表包装；export 指 JSON 格式。管理命令 init、daemon stop/logs 不属于数据列表。

明确更新快照：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo run -p wx-core --example m2_schema
cargo test
```

普通测试只比对，不自动更新文件。schema 变化需要审查对应 DTO 与命令行为。所有样例和测试使用代码生成的合成数据。
