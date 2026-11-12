# M5b：MCP 流水线请求与 EOF

## 做了什么

- 新增 `crates/wx-cli/src/mcp_stdio.rs`，实现 rmcp `Transport<RoleServer>`；业务处理、工具 schema 和并发调用仍交给 rmcp。
- stdin 全生命周期使用同一个 `BufReader::lines()`，保留流水线缓冲和 EOF 前无换行的最后一条请求。
- 对交给 rmcp 的请求计数，只在响应写入 stdout 并 flush 后扣减。EOF 等待计数归零再通知 rmcp 关闭，不用固定延迟猜测处理完成时间。
- 初始化前不符合顺序的请求返回 JSON-RPC `-32000`，连接继续接受后续合法握手；初始化期 ping 直接回应。重复 initialize 明确报错。无法解析的 JSON 返回 parse error；无法反序列化的带 id 请求返回明确错误，不交给 rmcp 使连接提前终止。
- 本地错误响应在独立任务中完成并纳入待完成计数，避免 rmcp `select!` 取消 receive future 时中断输出。共享输出锁避免并发响应交错。不记录请求内容。

## 根因

检查当前固定依赖 rmcp 0.8.5 的 `src/service/server.rs`、`src/service.rs` 和 `src/transport/async_rw.rs`：

1. initialize、initialized 和运行阶段复用同一个 transport，没有发现切换读缓冲的证据，也没有涉及 daemon 启动。
2. rmcp 服务循环在 `transport.receive()` 返回 None 时立即退出，而工具调用和响应发送在异步任务中执行。stdin EOF 可以先于已接收请求的响应输出，服务关闭导致响应丢失。
3. rmcp 的握手要求第一个消息是 initialize、第二个消息是 initialized notification，提前收到其他请求会直接返回初始化错误，没有逐请求错误恢复。

回归对照：临时恢复原 `rmcp::transport::stdio()`，运行新增的 `pipeline_tool_calls_drain_on_eof`，收到 64/65 个响应，测试失败；恢复修复后通过。原描述中保持 stdin 开启 5 秒的具体环境现象未单独复现，不能据此声称所有仅发生在初始化期的丢包现象均有相同根因。

协议依据：[MCP 2025-06-18 lifecycle](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle)。初始化后客户端发送 initialized notification；初始化阶段允许 ping；提前到达的普通请求明确报错，正常顺序的流水线请求保留处理。

## 如何验证

每个实现/测试步骤后均运行全量 `cargo test`，均通过；回归对照的原实现测试失败是预期结果。所有 cargo 命令先设置：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

最终结果：fmt 通过；clippy 通过、无警告；cargo test 共 218 项通过、3 项既有测试 ignored、0 失败（另有 191 项被既有独立测试进程过滤，不是失败）。

子进程测试无需 daemon、Keychain 或真实数据：

- 一次写入 initialize、initialized、两个不存在工具的 tools/call 后立即关闭 stdin，每个 id 恰好一个响应。
- 批量 64 个工具调用后 EOF，每个 id 恰好一个响应。
- 同样批量输入，最后一行不带换行，仍完整响应并退出。
- initialize 前和 initialized 前的请求得到明确错误，随后合法请求正常返回。
- 仅 initialize 后 EOF，初始化响应仍完整输出，进程退出。
- 既有逐步握手 stdout 协议检查仍通过。
- 子进程有 15 秒退出期限，超时会终止并回收，避免测试无限挂起。

## 未完成项与遗留问题

- 任务范围内无未完成项。
- 真实微信库、真实 Keychain、真实 daemon IPC 和 Claude Code 接入：未验证，由 Claude 本机验收；本次修改不触及上述链路。
- stdout 写入失败或输入 I/O 错误属于连接故障，无法保证向已断开的对端送达响应；正常 stdin EOF 已单独处理。
- 未修改 refs、未读取真实聊天、未修改系统设置、未提交、未 push。

## 需要用户操作的步骤

代码验收不需要额外系统操作。若需复核已有 release 二进制，由 Claude 在本机按仓库既有构建/安装流程更新，再执行任务书复现；本次只验证测试构建，未替换 release 产物。

建议提交信息：`fix(mcp): drain pipelined requests before stdin EOF shutdown`

## Claude 本机验收（2026-11-12）

- fmt / clippy / test 复跑全绿（218 通过，3 ignored）。用户授权一次。
- 原复现命令（initialize + initialized + 3 个 tools/call 一次写入）：保持 stdin 打开 8 秒与立即 EOF 两种方式，id 1–4 全部收到响应（错误路径 `chat_not_found` / `invalid_argument`，成功路径返回 3 条）。
- `scripts/m5_acceptance.py` 真实库 11 个工具全部成功。
