# M5b：MCP 流水线请求被丢弃

前置：M5 已提交。

## 现象（本机复现）

向 `wx mcp` 的 stdin 一次性写入 `initialize`、`notifications/initialized`、两个 `tools/call`（不等待 initialize 响应），只收到 id=1 的响应，id=2/3 永远没有响应。若在 initialize 响应后再发送，则全部正常。

复现：

```sh
( printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}'; sleep 5 ) | wx mcp
```

## 要求

- 找到根因（例如初始化阶段与后续阶段使用了不同的读缓冲、启动 daemon 期间丢弃了已缓冲行、rmcp 用法问题），修复后任何已到达 stdin 的请求都必须得到响应（结果或 JSON-RPC 错误），不得静默丢弃。
- 在 initialize 完成前收到的非 initialize 请求：按 MCP 规范处理（排队等待或返回明确错误），不得丢弃。
- stdin EOF 时：先处理完已收到的请求并输出响应，再退出。
- 测试：子进程测试覆盖上面的复现（一次性写入后关闭 stdin，断言每个 id 都有响应），以及 EOF 前已缓冲请求的处理。

## 交付

`docs/reports/M5b.md`，含根因与建议提交信息。不要提交。
