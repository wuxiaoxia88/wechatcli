# M6i：小毛病清理报告

日期：2026-11-13。版本保持 0.7.0。仅处理任务书中的 6 项；未提交、未 push。

## 逐项改动

1. **远程与发布约定**
   - 更新 README.md、CLAUDE.md、AGENTS.md：有私有 GitHub 远程
     `wuxiaoxia88/wechatcli`；Codex 不提交、不 push；Claude 仅在用户要求时提交和推送；
     没有公开 release / npm 发布。其他约定保留。
2. **安装与升级提示**
   - 安装前以 `$HOME/.wechatcli/config.json` 判断是否已部署。
   - 升级输出安装版本、是否使用 `--sign`、doctor 建议；未签名时提示每次重编译
     需要重新授权钥匙串，并给出 `scripts/install.sh --sign "<certificate>"`
     和 docs/dev-signing.md。
   - 首次安装保留原步骤，补充 docs/deploy-new-mac.md。
3. **doctor 的 daemon 状态**
   - 共用只读状态探测：socket Ping + PID 所属进程检查，不启动 daemon。
   - 未运行（包括过期 PID/socket）为正常状态；detail 为“未运行（下次查询自动启动）”。
     进程仍运行但 socket 无响应时才失败，提示停止 daemon、重试查询和查看日志。
   - 更新 DoctorCheck.ok 的语义注释并重新生成 docs/schema/doctor.json。
   - 检查 scripts/acceptance.py：它按 `ok is True` 判断普通检查，原逻辑可保持。
     Python 合成验收新增“未运行通过”和“无响应失败”两个场景。
4. **JSON 入口一致性**
   - `export --json` 与 `-f json` 走相同标准信封输出路径。
     显式 `-f markdown|txt|yaml` 与 `--json` 冲突时返回 invalid_argument 和 hint；
     缺省格式仍为 markdown，冲突检查先于钥匙串初始化。
   - `daemon status --json` 返回标准信封，data 一项有 running、pid、socket_ok；
     未运行 pid=null，不报错。不返回路径或账号信息，也不读取钥匙串。
     当前 daemon 没有可直接复用的启动时间等状态字段，因此未新增推测字段。
   - 更新 AGENT_GUIDE.md 与 SKILL.md。
5. **MCP 测试清理竞争**
   - 原测试只 kill/wait MCP，未等待它启动的 detached daemon；后者仍可能写启动失败
     状态和日志，与 remove_dir_all 竞争。
   - MCP 和读取线程结束后，阻塞获取同一 daemon.lock 的排他 flock，再持锁清理目录。
     daemon 的启动锁从父进程继承，覆盖启动及失败写入，直到退出才释放。
     未启动 daemon 的请求也兼容。未添加 sleep 或重试来掩盖竞争。
6. **LLDB 密钥不落盘**
   - 删除临时 keys.txt、done 文件与 Python 脚本文件链路。无密钥的脚本以
     `-o 'script exec(...)'` 传入 LLDB，无需临时文件，因此中断也不会遗留脚本或密钥文件。
   - stdout 用管道在内存读取，仅解析固定前缀后 64 位十六进制 key，统一小写并去重。
     候选匹配完成后立即释放候选集合，匹配失败项不持久化。
   - stderr 直接丢弃；错误仅报告退出状态，避免 stderr 摘要泄露 key；stdout 噪声
     不回显、不记录。保留超时终止及子进程回收。
   - fake-lldb 合成测试覆盖噪声、非法行、重复、大小写、stderr 隐私；运行中检查
     测试目录内文件不含合成 key，结束后检查只有无密钥的假程序文件。
     另检查脚本无文件打开操作、调用参数不包含旧临时文件路径。
   - 新增真实 hook 的 ignored 测试；修正 crypto/sqlcipher.rs 的 all_keys.json 过时注释。

## 验证

所有 Rust 构建和测试命令均先执行：

```sh
source ~/.cargo/env
export CARGO_TARGET_DIR=/tmp/wechatcli-target
```

开发期间运行了 `cargo test` 和 `cargo test -p wx-cli --bin wx`。
首次修复迭代发现“未启动 daemon 的请求没有目录”的清理分支，已补齐；
最终结果如下：

| 命令 | 结果 |
|---|---|
| `cargo run -p wx-core --example m2_schema` | 通过，仅 doctor.json 发生变化 |
| `cargo fmt --check` | 通过 |
| `cargo clippy --all-targets -- -D warnings` | 通过，无警告 |
| `cargo test` | 全部通过；CLI 单测 26，新增 JSON 集成测试 1，MCP 无后续输入测试 2；core 单测 204 通过、5 ignored，其他集成测试和 doc-tests 通过 |
| `cargo build --release --locked` | 通过，release 构建用时约 44 秒 |
| `python3 -B scripts/test_acceptance.py` | 通过：7 + 6 + 6 + 4 个合成检查 |
| `sh -n scripts/install.sh` | 通过 |
| `git diff --check` | 通过 |

MCP 连续回归：

```sh
for run in {1..20}; do
  cargo test -p wx-cli --test mcp_no_followup status_without_followup_input -- --exact || exit 1
done
```

20/20 全部通过，每次内部执行 50 次 wx_status 请求，共 1000 次；未出现 DirectoryNotEmpty。
export 合成契约测试分别经过 `-f json`、`--json`、`--json -f json` 的实际 clap +
dispatch 路径，保留 data、meta、next_cursor。JSON 集成测试还覆盖三种格式冲突，
以及未运行、过期 PID/socket；doctor 单测覆盖未运行、正常响应、运行但无响应。

产物：`/tmp/wechatcli-target/release/wx`。没有安装或替换现有 wx。

## 未完成项、未验证项与遗留问题

- 六项代码与合成验收均已完成；未扩展任务范围。
- 真实微信查询、真实 Keychain、真实 LLDB attach/hook：**未验证**，由 Claude 本机验收。
- 真机首次安装、升级、开发证书签名提示及实际钥匙串授权效果：**未验证**。
- Intel macOS 与真实 MCP 客户端端到端：**未验证**。
- ignored 的真实 Keychain、进程访问、hook、模型测试未执行。
- 本次移除的是 LLDB hook 的密钥文件；架构中既有 pending_keys.json 提取交接机制
  不在本次范围，未修改。无新增范围外修复。
- 未访问真实微信数据和钥匙串，未执行 sudo，未修改系统设置或重签微信，refs/ 未改动。

## 需要本机执行的步骤

由 Claude 在用户要求时执行真实安装、查询与 MCP 验收。可先检查：

```sh
scripts/install.sh --sign '<开发签名证书名称>'
"$HOME/.local/bin/wx" daemon status --json
"$HOME/.local/bin/wx" doctor --json
```

真实 hook 测试需要本机运行微信并具备明确授权的进程访问条件；使用合适的微信 PID：

```sh
source ~/.cargo/env
export CARGO_TARGET_DIR=/tmp/wechatcli-target
WX_TEST_HOOK_PID='<微信 PID>' cargo test -p wx-core scanner::macos::tests::real_lldb_hook -- --ignored --exact
```

该命令只输出测试结果和计数，不输出密钥；签名/权限步骤继续按现有部署文档由用户处理。

## 建议提交信息

`fix: polish install diagnostics and JSON commands; keep LLDB hook keys in memory`

由 Claude 验收后，仅在用户要求时提交和推送。

## 返工

日期：2026-11-13。在已有未提交的 M6i 改动基础上，仅修复任务书末尾的提示回归。

- 在 LLDB 子进程成功 spawn 后立即向 stderr 输出：
  `LLDB 正在附加，等待 {seconds}s（到期自动 detach）…`。
  spawn 尚未确认实际 attach 成功，因此使用“正在附加”，不输出路径或 PID。
  spawn 失败时直接返回原错误，不输出等待提示。
- 同步 docs/deploy-new-mac.md 第 3 节、scripts/wechat-after-upgrade.sh 与 README.md，
  按各自命令的 180/600/120 秒展示新提示，并说明子进程启动不代表附加成功。
- 新增 `scanner::macos::tests::hook_spawn_notice_stderr`：通过独立测试子进程运行
  `/usr/bin/true` 假 LLDB，捕获实际 stderr，精确断言提示文本，并断言不含传入的
  合成 PID、假程序路径或测试父进程 PID。不访问微信或钥匙串。

验证命令均先执行 `source ~/.cargo/env` 与
`export CARGO_TARGET_DIR=/tmp/wechatcli-target`：

| 命令 | 结果 |
|---|---|
| `cargo test -p wx-core hook_spawn_notice_stderr` | 通过，新增测试 1/1 |
| `cargo fmt --check` | 通过（首次检查指出新增断言格式，执行 cargo fmt 后重跑通过） |
| `cargo clippy --all-targets -- -D warnings` | 通过，无警告 |
| `cargo test` | 通过；core 205 通过、5 ignored，其余单测、集成测试与 doc-tests 全部通过 |
| `cargo build --release --locked` | 通过，43.87 秒 |
| `python3 -B scripts/test_acceptance.py` | 通过，7 + 6 + 6 + 4 个合成检查 |
| `sh -n scripts/wechat-after-upgrade.sh` | 通过 |
| `git diff --check` | 通过 |

产物为 `/tmp/wechatcli-target/release/wx`；未安装、未替换现有 wx。
真实 LLDB attach/hook 和用户登录操作时序：**未验证**，由 Claude 本机验收。
无未完成代码项，无新增范围外修复；未执行 sudo、未修改系统设置、未提交、未 push。
建议返工提交信息：`fix: restore private LLDB hook waiting notice`。

## Claude 本机验收（2026-11-13）

- 审阅 CLAUDE.md、AGENTS.md、install.sh 与 LLDB hook 的改动。hook 通过 lldb stdout 管道在内存中传递 key，脚本也通过内存传入，不再创建任何临时文件；超时保护（seconds+15 后 kill）和 root / adhoc 权限检查都保留。
- **第一轮发现**：改写时删掉了“等待 Ns”提示，而用户操作指引依赖这行。返工后改为“LLDB 正在附加，等待 Ns（到期自动 detach）…”，不含 PID 和路径，三处文档同步更新。
- fmt、clippy、cargo test（11 组全部 ok）、`scripts/test_acceptance.py`、`scripts/test_wechat_after_upgrade.py` 全部通过。
- 真机：升级安装只打印 3 行；doctor 在 daemon 未运行时无失败项；`daemon status --json` 的运行与未运行两种状态都正确；`export --json` 输出标准信封，与 `-f markdown` 同用时返回 `invalid_argument`；文档中已无“无远程、不 push”的过时描述。
- `scripts/acceptance.py` 端到端：failure_count 0。
- 未验证：真实 LLDB hook 的管道传递（需要 sudo 和用户在微信中配合），留到用户下次实际取钥时确认。
