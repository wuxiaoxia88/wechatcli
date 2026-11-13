# M6e：时间参数与取钥失败的错误提示

前置：M6d 已提交，当前 HEAD 为 `011452b`。先读 `AGENTS.md`、`docs/ARCHITECTURE.md`，以及 `docs/AGENT_GUIDE.md` 第 3.3 节和第 7 节。

本任务只改错误分类、提示文案和时间解析，不改变查询语义，不改动取钥算法本身。

## 1. 时间参数报 `internal`

现象（2026-11-12 本机实测，wx 0.7.0）：

| 输入 | 结果 |
|---|---|
| `history <chat> --since 2026-11-01` | 正常 |
| `history <chat> --since '2026-11-01 08:00:00'` | 正常 |
| `history <chat> --since 2026-11-01T08:00:00` | 报错 `internal` |
| `history <chat> --since 1794000000` | 报错 `internal` |

要求：

- 统一时间解析入口，覆盖所有接受时间的地方：CLI 的 `--since`/`--until`（history、search、timeline、stats、export、attachments、sns-feed、sns-search、sns-notifications、biz-articles 等）、`--after`/`--before`，以及 MCP 的 `since`/`until`。逐个核对，不要遗漏。
- 接受以下格式，一律按**本地时区**解析：
  - `YYYY-MM-DD`
  - `YYYY-MM-DD HH:MM`、`YYYY-MM-DD HH:MM:SS`
  - `YYYY-MM-DDTHH:MM`、`YYYY-MM-DDTHH:MM:SS`
  - 纯整数 Unix 秒（10 位左右）
- 现有 `--after` 已经接受“Unix 秒或日期”，保持兼容。
- `--until` 只给日期时的含义（当天结束还是开始）保持现状不变，并在测试里固定下来。
- 无法解析的输入返回 `invalid_argument`，不得返回 `internal`。`message` 要写明是哪个参数；`hint` 列出可接受的格式。CLI 和 MCP 返回同一个错误码。
- 单元测试：每种合法格式各一例；非法输入（`2026-13-01`、`abc`、空字符串、带时区后缀 `2026-11-01T08:00:00Z`）都返回 `invalid_argument`。对 `Z` 和 `+08:00` 这类后缀，可以选择支持或明确拒绝，在报告里写明选了哪种。
- 更新 `docs/AGENT_GUIDE.md` 第 3.3 节和第 7 节中关于时间格式与 `internal` 的说明，删除“时间格式写错会报 internal”这类描述。同步更新 `SKILL.md` 与 `docs/integrations.md` 中的相关描述。

## 2. 取钥失败只显示 `internal: 查询失败`

现象（2026-11-13 在第二台 Mac 实测，均为 `sudo wx init` 或 `sudo wx key extract`）：

- **A**：在 IDE 或 Claude 内置终端面板（没有完全磁盘访问权限）里执行 sudo。输出“数据目录: …”“扫描加密密钥…”后，直接 `错误: internal: 查询失败`，没有打印 WeChat PID。
- **B**：微信是官方签名（Hardened Runtime，`flags=0x10000(runtime)`），在系统“终端”App 里执行 sudo。输出 PID、“WeChat 签名: 官方 Hardened Runtime”、“找到 34 个加密数据库”后，`错误: internal: 查询失败`。
- 对照：微信 ad-hoc 重签名后，在系统“终端”App 里执行一切正常。

要求：

- 阅读 `crates/wx-core/src/scanner/macos.rs`、`crates/wx-cli/src/cli/init.rs`、`key_cmd.rs`，找出 A、B 两种情况分别在哪一步失败、底层错误是什么（task_for_pid、mach_vm_read、文件枚举、权限检查等）。在报告里写明结论；无法在沙箱内确认的写“推断，未验证”。
- 新增明确的错误码（命名供参考，可调整，但要在报告里列出）：
  - `process_access_denied`：拿不到微信进程的 task port 或读不了内存。hint 里区分说明：微信仍是官方 Hardened Runtime 签名时，需要先重签名（给出 `sudo codesign --force --deep --sign - /Applications/WeChat.app` 并提示风险）；没有用 sudo 时，需要 sudo。
  - `permission_denied`（已有）：用于 A 这类权限问题。hint 说明要在系统自带“终端”App 中运行，并确认终端已开启“完全磁盘访问权限”；IDE 或 Agent 内置终端面板通常没有这项权限。
  - 如果实际原因不是以上两种，就按真实原因命名，不要套用。
- 已经检测到“官方 Hardened Runtime”签名时，在开始扫描之前就给出明确提示（警告或直接报错，二选一，在报告里说明理由）。不要让它跑到底再报 `internal`。
- 新错误码加入 `docs/AGENT_GUIDE.md` 第 7 节和 `docs/schema/error.json`（如果其中有枚举），并更新 `docs/deploy-new-mac.md` 第 4 节末尾关于 `internal: 查询失败` 的说明。
- 能用合成方式测试的部分（错误映射、hint 内容、签名检测分支）补上单元测试。依赖真实进程和 sudo 的部分标 `#[ignore]`，并写明本机运行方式。

## 3. 约束

- 遵守 `docs/ARCHITECTURE.md` 第 3 节全部硬约束。不执行 sudo，不对微信重签名，不访问真实微信数据和钥匙串。
- 错误信息里不得包含密钥、wxid、聊天内容或数据目录中的账号目录名。错误信息中的路径一律用相对库路径，或用 `<账号目录>` 代替。
- 版本号保持 0.7.0。

## 4. 验收

- `export CARGO_TARGET_DIR=/tmp/wechatcli-target`；`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 全部通过，`cargo build --release --locked` 成功。
- 真实环境复现（A、B 两种情况，以及时间格式的真实查询）由 Claude 在本机和第二台 Mac 上执行。

## 5. 交付

`docs/reports/M6e.md`：做了什么、A/B 根因结论、新错误码列表、测试命令与结果摘要、未验证项、建议提交信息。不要提交，不要 push。
