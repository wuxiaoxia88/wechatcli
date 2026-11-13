# M6h：微信升级后恢复脚本

## 完成内容

新增独立脚本 `scripts/wechat-after-upgrade.sh`，用 POSIX sh 启动内嵌 Python 3，不依赖仓库其他文件。需要 python3 和 macOS 自带工具；默认 wx 为 `$HOME/.local/bin/wx`，可用 `WX` 覆盖。版本保持 0.7.0；没有修改 Rust、refs/、数据库链路或任何真实微信数据。

- 默认 `--check`：版本、签名 flags、隔离标记数量、进程、只读 TCC 查询、诊断失败项；TCC 不可读明确输出“无法检查”。用 csreq 解码签名要求，区分 cdhash 与官方证书要求。cdhash 仅说明登记类型，不声称已经核对当前签名哈希。
- `--fix`：从 `/dev/tty` 逐步请求 y/N 确认，支持跳步；退出最多等待 30 秒，adhoc 跳过重签名；隔离标记逐个处理，只读文件在 finally 中恢复原始权限，符号链接使用 `xattr -s`；重置后打开设置并等待手动删除、重新添加；启动等待 8 秒验证；最后诊断。命令失败停止，诊断失败非零退出；关键分片缺钥仅打印取钥摘要，不自动取钥。
- `--dry-run`：输出恢复命令和条件说明，不运行检查或修改命令。

不输出外部 stderr、完整 doctor JSON、TCC 要求正文或账号路径。doctor 名称使用源码内置名称白名单；未知名称统一显示“其他检查项”。脚本没有枚举或输出账号目录。没有直接写 TCC、关闭 SIP 或修改其他系统设置。

更新部署清单第 2 节开头、日常维护表格和 README 入口；保留手动恢复步骤。

## 验证

以下 cargo 命令均先执行 `export CARGO_TARGET_DIR=/tmp/wechatcli-target`：

| 命令 | 结果 |
|---|---|
| `python3 scripts/test_wechat_after_upgrade.py` | 7 项测试通过；检查矩阵包含 24 组组合 |
| `sh -n scripts/wechat-after-upgrade.sh` | 通过 |
| `cargo fmt --check` | 通过 |
| `cargo clippy --all-targets -- -D warnings` | 通过 |
| `cargo test` | 首次已有 MCP 测试偶发超时；完整复跑退出 0，全部通过，4 项忽略 |
| `cargo build --release` | 通过 |

stub 测试把所有检查子进程强制映射到临时 PATH 命令（包括绝对路径 PlistBuddy），覆盖 runtime/adhoc、隔离标记有无、进程有无、TCC 不可读/无条目/cdhash/官方证书、doctor 缺钥与隐私过滤、检查命令失败停止、dry-run 无命令执行；内存注入验证 fix 跳步、启动失败后停止，以及隔离处理失败仍恢复只读文件权限。没有执行真实 sudo、codesign、tccutil、osascript、open。

本机没有 shellcheck，未运行。未替换任何 wx 产物，没有提交或 push。

## 未验证项与遗留问题

- 真实 macOS 签名、隔离标记、TCC 读取与修复、微信退出/启动、真实 Keychain/微信诊断均未验证。
- 首次 `cargo test` 的 `unknown_tool_without_followup_input` 在 200 次中出现 1 次 idle stdin 超时；无源码改动复跑通过。属于任务范围外的现有测试稳定性问题，未修改。
- TCC 格式异常或签名要求无法解码时明确报告无法检查，仍需人工核验；读取 TCC 要求终端具备完全磁盘访问权限。

## 本机操作

Claude 仅在本机执行以下只读验收（输出仍应按隐私约定处理）：

```sh
sh scripts/wechat-after-upgrade.sh --check
sh scripts/wechat-after-upgrade.sh --dry-run
```

由用户本人在系统自带“终端”App 执行：

```sh
sh scripts/wechat-after-upgrade.sh --fix
```

每步确认后才操作；系统设置必须删除旧 WeChat 条目、点 + 重新添加并打开开关。密钥失败按 `docs/deploy-new-mac.md` 第 3 节本人手动取钥。脚本独立复制后仍可运行，提示的文档位置需另行保留部署清单。

建议提交信息：`feat: add interactive post-upgrade WeChat recovery script`。

## 返工（2026-11-13）

以上为首轮记录；本节更新返工后的行为与验证结果。

- `--check` 先读取微信进程及父 PID：父 PID 为 1 视为 launchd 启动。系统正常启动时明确输出“微信当前由系统正常启动，隔离标记和权限无需处理”，数量与 TCC 结果标为“仅供参考”。未运行时要求先双击再检查；终端直接运行明确不能证明双击可用。本次选择任务书允许的手动双击方案，`--check` 不启动微信。runtime 仍明确建议 `--fix` 重签名。
- TCC 的 csreq 经解码后提取 cdhash 列表，与 `codesign -d -r-` designated requirement 的实际 cdhash 列表作不区分大小写的交集比较；支持多个 hash，不使用 CandidateCDHashFull 等候选字段，不输出 hash 原值。输出匹配、不匹配或无法核验；无法核验不视为有效登记。
- `--fix` 隔离标记数为 0 时不询问、不清除；TCC 授权值为 2 且 cdhash 匹配时提示“当前登记有效，跳过”，保留默认 N 的强制重置选项。其他操作仍逐步确认，失败停止。
- 检测 `SSH_CONNECTION` 或 `SSH_TTY`，提示 SSH 钥匙串失败属正常现象；“钥匙串访问”（以及兼容名称 Keychain）失败仍显示，但不计入退出码。其他失败继续非零退出，未知失败名称继续过滤。
- 更新部署入口提示，避免把可正常系统启动的微信引导到不必要的权限修复。保留首轮未提交改动，没有修改 Rust、版本、refs/ 或 M6i 任务。

### 验证命令与结果

所有 cargo 命令均先设置 `export CARGO_TARGET_DIR=/tmp/wechatcli-target`。

| 命令 | 结果 |
|---|---|
| `python3 scripts/test_wechat_after_upgrade.py` | 12 项测试通过；包含 24 组检查矩阵 |
| `sh -n scripts/wechat-after-upgrade.sh` | 通过 |
| `cargo fmt --check` | 通过 |
| `cargo clippy --all-targets -- -D warnings` | 通过 |
| `cargo test` | 全部通过，4 项原有测试忽略 |
| `cargo build --release` | 通过 |

新增 stub 覆盖 launchd 启动且有隔离标记、无 TCC 时无需处理且退出 0；终端启动提示；多个 cdhash、大小写、匹配与不匹配；两种 SSH 环境变量下仅钥匙串失败退出 0、本机失败退出 1、SSH 其他失败仍退出 1；fix 无标记与有效登记跳步。测试中的所有子进程均重定向为临时 PATH stub，包括 ps 和绝对路径 PlistBuddy；fix 路径使用内存 stub。没有执行真实 sudo、codesign 修改、tccutil、osascript、open。本机 shellcheck 未安装，未运行。

### 未验证项、遗留问题与本机操作

真实微信启动来源、真实 designated requirement/TCC 匹配、SSH Keychain 行为和恢复效果均未验证；由 Claude 在本机重新执行 `--check` / `--dry-run` 验收，`--fix` 仍仅由用户本人执行。父 PID 判定遵循任务要求，但被系统收养的进程也可能父 PID 为 1，不能严格证明历史上通过双击启动。没有新增范围外修复，没有替换 wx 产物，没有提交或 push。

建议提交信息：`fix: base WeChat recovery advice on launch behavior and signature requirements`。

## Claude 本机验收（2026-11-13）

- 逐行审阅脚本：每步执行前都需确认，每个返回值都会检查，只读文件的权限在异常时也会恢复，不回显外部命令的原始输出。
- `python3 scripts/test_wechat_after_upgrade.py`：12 项通过；`sh -n` 语法检查通过。
- **第一轮真机发现问题，已返工**：Mac Mini（macOS 27.2）上微信带 932 个隔离标记、没有 TCC 条目，但双击正常，脚本却建议修复；cdhash 未真正核验；SSH 下钥匙串失败被计为错误。
- **返工后真机 `--check`**：
  - Mac Mini：识别为“由系统 launchd 正常启动，无需处理”，隔离标记与权限仅供参考，exit 0。
  - MacBook Pro（通过 SSH）：cdhash 实际比对结果为“匹配当前版本”；钥匙串失败被识别为 SSH 正常现象，exit 0。
- `--dry-run` 只打印命令，未执行任何操作。`--fix` 按约定未由 Claude 执行，留给用户在下次微信升级时本人运行。
