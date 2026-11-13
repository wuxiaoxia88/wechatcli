# M6i：小毛病清理

前置：先读 `AGENTS.md`、`docs/ARCHITECTURE.md`、`docs/AGENT_GUIDE.md`。本任务只做下列 6 项，不扩大范围。

## 1. 文档里过时的“无远程、不 push”

现状：项目已有私有 GitHub 远程 `wuxiaoxia88/wechatcli`，由 Claude 在用户要求时推送。但 `README.md`、`CLAUDE.md`、`AGENTS.md` 里仍写着“无远程发布流程，不提交、不 push”之类的话。

要求：把这些描述更新为实际情况：

- 有私有 GitHub 远程；
- **codex 仍然不提交、不 push**（这条规则保留）；
- 提交和推送由 Claude 在用户要求时执行；
- 没有公开 release / npm 发布。

只改这一处语义，其他约定原样保留。

## 2. `install.sh` 升级时也打印首次安装步骤

现状：`scripts/install.sh` 每次结束都打印“下一步：授予完全磁盘访问权限、sudo wx init…”，升级时会误导。

要求：

- 安装前检测是否已经部署过（例如存在 `~/.wechatcli/config.json`）。已部署时只打印简短的升级完成提示：
  - 版本号；
  - 是否带 `--sign` 签名（未带时提醒：每次改代码重编译都要重新授权钥匙串，并给出 `--sign` 用法与 `docs/dev-signing.md`）；
  - 建议运行 `wx doctor --json` 检查。
- 首次安装时保留现有引导，并加上指向 `docs/deploy-new-mac.md` 的提示。

## 3. `doctor` 把“daemon 未运行”报成失败

现状：后台服务没在运行时，`wx doctor` 的“daemon socket”项为 `ok:false`。但下一次查询会自动启动它，这是正常状态，会误导用户和 Agent。

要求：

- 未运行（没有 socket，或只有过期的 pid/socket 文件且进程不存在）时：`ok:true`，detail 写明“未运行（下次查询自动启动）”。
- 只有**socket 存在、进程在运行但无响应**等真正异常时，才 `ok:false`，并给出 fix 建议。
- 更新 doctor 的测试和 `docs/schema/doctor.json`（如有变化，用 `cargo run -p wx-core --example m2_schema` 重新生成）。
- 同步检查 `scripts/acceptance.py` 对 doctor 失败项的判断，确保不受影响。

## 4. `export` 和 `daemon status` 的 JSON 不一致

现状：

- `wx export … --json` 报参数错误（exit 2），只能用 `-f json`；
- `wx daemon status --json` 报参数错误，只有文本输出。

要求：

- `export` 接受 `--json`，等同于 `-f json`，输出标准信封。与 `-f markdown|txt|yaml` 同时使用时返回 `invalid_argument`，并在 hint 里说明。
- `daemon status` 接受 `--json`，输出标准信封。`data` 中一项包含：`running`、`pid`（未运行为 null）、`socket_ok`；以及不含路径和账号信息的其他状态字段（如版本、启动时间、账号是否就绪，有就给）。未运行不算错误。
- 补测试。更新 `docs/AGENT_GUIDE.md`：删掉规则 4 和 5.9 节里“export 不接受 --json”“daemon status 只有文本输出”的例外说明，改为新用法；`SKILL.md` 同步。

## 5. MCP 测试偶发失败

现状：`mcp_no_followup::status_without_followup_input` 偶发 `DirectoryNotEmpty`，原因是测试清理临时目录时，daemon 仍在写入，形成竞争。重跑能过。

要求：找到竞争根因并修复，例如测试结束时先确认 daemon 已退出或停止写入，再清理目录；或者改用不会冲突的独立目录。不要靠加 sleep 或重试掩盖。修复后连续跑该测试 20 次全部通过，在报告里给出命令和结果。


## 6. LLDB hook 把捕获的密钥写进临时文件（M6g 研究发现）

现状：`crates/wx-core/src/scanner/macos.rs` 的 `hook_keys_via_lldb` 会把生成的 Python 脚本写入临时目录 `wx-cli-hook-<pid>/`，脚本把捕获的 32 字节 key 以十六进制**追加写入 `keys.txt`**，并 print 到 lldb 的 stdout；hook 结束后 wx 再读取该文件，然后删除目录。文件虽是 0600，但取钥中途被打断（Ctrl+C、崩溃、关闭终端）时，明文 key 会留在磁盘上，违反“密钥不落盘”的原则（S1）。

要求：

- 改为**不经过文件**传递 key：例如脚本只把 key 写到 lldb 的 stdout（带固定前缀的行），wx 用管道读取 stdout 并在内存中解析；或者使用其他不落盘的 IPC。Python 脚本文件本身不含密钥，可以继续用临时文件，但要保证中断时也会被清理（例如 RAII 守卫、信号处理），或者改为通过 stdin / `-o` 参数传给 lldb。
- 去掉 `keys.txt`。lldb 的 stderr 摘要（出错时最多 400 字符）不得包含 key。
- 捕获到的 key 在 wx 侧只存在于内存，匹配失败的候选不保留。
- 合成测试：模拟 lldb 输出（可以把 lldb 路径替换为测试用的假程序，输出带前缀的 key 行和噪声行），验证解析正确、去重，且运行期间与结束后临时目录中都不存在任何包含 key 的文件。真实 hook 测试标 `#[ignore]`。
- 同时检查 `crypto/sqlcipher.rs` 中提到 `all_keys.json` 的过时注释，改为与现状一致的说明。

## 约束

- 遵守 `docs/ARCHITECTURE.md` 第 3 节。不访问真实微信数据和钥匙串，不执行 sudo。版本号保持 0.7.0。

## 验收与交付

- `export CARGO_TARGET_DIR=/tmp/wechatcli-target`，`source ~/.cargo/env`；`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 全部通过，`cargo build --release --locked` 成功；`python3 -B scripts/test_acceptance.py` 通过。
- `docs/reports/M6i.md`：逐项说明改动、测试命令与结果、未验证项、建议提交信息。不要提交，不要 push。

## 返工（Claude 本机验收发现）

第 6 项改写 `hook_keys_via_lldb` 时，删掉了 lldb 启动后的提示 `LLDB: … -p … （等待 {}s，到期自动 detach）`。部署清单和用户操作指引都写着“看到‘等待 180s’后再登录”，用户依赖这一行判断何时开始操作。

要求：

- 在 lldb 子进程**成功 spawn 之后**恢复提示，改为不含路径和 PID：`LLDB 已附加，等待 {seconds}s（到期自动 detach）…`。如果附加尚未确认，就措辞为“正在附加”，不要误导。
- 核对 `docs/deploy-new-mac.md` 第 3 节、`scripts/wechat-after-upgrade.sh` 中的取钥指引，以及 `README.md`，确保对这行提示的描述与新输出一致。
- 补一个测试，断言 stderr 中出现该提示且不含 PID 或路径（可以用现有的假 lldb 测试框架）。
- 在 `docs/reports/M6i.md` 追加“返工”一节。不要提交。
