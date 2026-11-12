# M6d 报告

## 原因与实现

Tokio stdin 的阻塞读取与 tools/call 共用 blocking pool；池中空闲线程计数竞态可能让唯一线程开始下一次 stdin read，而工具任务留在队列中，直到下一行输入才恢复。

- `mcp_stdio.rs` 改用命名为 `wx-mcp-stdin` 的专用标准线程读取行，经容量 32 的 Tokio mpsc 通道传递。EOF 用 `Ok(None)` 单独传递；通道关闭也进入 EOF 排空逻辑。`receive()` 用 cancel-safe 的 `recv()`，收到行后至返回协议消息之间没有 await，不会因 rmcp select 取消而丢行。
- 保留 EOF 等待 pending 清零的 M5b 行为，以及 ping、初始化阶段和错误分支。stdout 继续使用 Tokio Stdout。
- tools/call 保留 `spawn_blocking`。stdin 不再永久占住池线程；池任务（工具调用及 stdout 写入）完成后会继续消费队列，因此该 stdin 竞态不会再把工具任务卡到下一次输入。Keychain 读取仍有超时保护。原有 JoinError（包括工具 panic）转为 `internal / 工具执行失败` 的处理不变，不会因工具 panic 退出服务器。客户端不读 stdout、业务调用自身阻塞等不属于本次竞态的保证范围。
- `startup()` 和 `load_keys()` 共用 `read_all_bounded`，用 `access_timeout()` 包住整次 read_all，包括旧条目迁移。后台默认 10 秒，交互终端默认 300 秒；超时返回 `keychain_timeout`。单测注入阻塞 KeyStore 验证这条路径，不访问真实 Keychain。
- 未修改 Tokio 版本、M6c 功能、refs、版本号或安装产物。

## 修复前后回归

新增非 ignore 集成测试 `crates/wx-cli/tests/mcp_no_followup.rs`，通过 `env!("CARGO_BIN_EXE_wx")` 启动真实二进制，每次使用空临时 HOME。10 个工作线程各自反复启动子进程；每次 initialize → initialized → 单次 tools/call，随后保持 stdin 打开，不发送任何内容。stdout 直接从子进程管道逐字节读取、按换行解析 JSON，经通道交付并以 5 秒截止等待；没有 select 与缓冲读取混用。每次完成或超时都 kill/wait 子进程并清理临时 HOME。

在修改生产代码前运行同一测试一次，确认编译完成并开始运行后才修改生产代码。结果：

| 调用 | 次数 | 修复前失败 | 修复后失败 |
| --- | ---: | ---: | ---: |
| no_such_tool | 200 | 23 | 0 |
| wx_status | 50 | 7 | 0 |

修复前测试退出码 101（2 个测试失败），运行 21.01 秒；修复后两个测试全部通过，运行 1.19 秒。测试还要求工具响应是错误结果，符合未知工具及空配置预期。既有 EOF/管线/初始化测试全部通过。

## 验证

所有 cargo 调用均先设置 `export CARGO_TARGET_DIR=/tmp/wechatcli-target`。

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo test -p wx-cli --test mcp_no_followup -- --nocapture  # 修复前，预期失败，见上表
cargo fmt
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo build --release
```

- `cargo test`：通过；CLI 单测 21，新增回归 2，stdio 集成 4，no_keys 1；core 单测 195 通过、3 ignore，另有嵌套子进程测试 1；quota 集成 1；daemon 单测 3。无失败，doc tests 通过。
- `cargo fmt --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过。
- `cargo build --release`：通过，44.05 秒；产物 `/tmp/wechatcli-target/release/wx`。
- `git diff --check`：通过。

## 未完成项、遗留问题

- 真实 Keychain、安装后的 release 二进制、Claude Code 的真实 get_messages、`scripts/acceptance.py`：未验证；按仓库约定由 Claude 在本机执行，沙箱内不绕过 Keychain/Unix socket 限制。
- 保留当前 Tokio 依赖及锁文件；未通过升级或降级规避问题，无需为此另加版本锁定。
- 专用 stdin 线程在输入不关闭时可一直阻塞；它不占 Tokio blocking pool，也不 join，因此不会阻止 MCP 进程退出。
- 超时不会强行终止底层 Keychain 标准线程，沿用既有 bounded 机制。
- 开始时 `git status --short` 只显示未跟踪的 `docs/tasks/M6d.md`，没有显示 M6c 的未提交文件。本次以当前文件为基线，仅修改上述 M6d 路径，没有回退已有内容。

## Claude 本机验收步骤

构建产物位于 `/tmp/wechatcli-target/release/wx`。用户本机替换时必须先删除再复制：

```sh
mkdir -p "$HOME/.local/bin"
rm -f "$HOME/.local/bin/wx"
cp /tmp/wechatcli-target/release/wx "$HOME/.local/bin/wx"
```

1. 对安装的 release 使用 raw-fd 探针执行 50 次 initialize + 单次 tools/call，保持 stdin 打开且无后续输入，确认 0 挂起。
2. 在 Claude Code 中调用一次真实 get_messages，确认正常返回（验收报告不记录聊天内容）。
3. 在本机填入会话与群参数执行现有验收脚本，确认退出码 0：

```sh
python3 scripts/acceptance.py "$HOME/.local/bin/wx" --chat '<本机会话>' --group '<本机群>'
# 如已安装语音模型，按脚本要求追加 --voice-message '<本机消息标识>'。
```

本次没有提交、push 或执行安装。建议提交信息：`fix(mcp): isolate stdin reader and bound startup keychain reads`。

## Claude 本机验收（2026-11-12）

- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`：本机复跑全部通过。
- release 安装到 `~/.local/bin/wx`（先 rm -f 再复制），重启 daemon；新签名需重新 `wx keychain authorize`（用户点击“始终允许”后通过）。
- raw-fd 探针（initialize + 单次 tools/call，之后不再写 stdin）：`no_such_tool` 50/50、`wx_status` 30/30 均在 4 秒内响应，0 挂起（修复前约 40% 挂起）。
- 真实 `get_messages`（新起 MCP 进程，单次调用无后续输入）：10/10 正常返回，`complete=true`，耗时 0.04–0.37 秒。
- `scripts/acceptance.py`：exit 0，failure_count 0；`favorites`/`biz-articles` 的 `missing_key` 及 doctor 缺失的可选分片计入 known_key_gaps。
