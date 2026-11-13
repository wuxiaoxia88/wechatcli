# M6h：微信升级后的一键恢复脚本

前置：先读 `AGENTS.md`、`docs/ARCHITECTURE.md` 和 `docs/deploy-new-mac.md` 第 2、3 节、“日常维护”与“常见问题”。

## 背景

每次微信升级都会恢复官方签名。目前恢复要手动做 4 件事，第二台 Mac 实测踩过所有坑：

1. 退出微信后重签名：`sudo codesign --force --deep --sign - /Applications/WeChat.app`；
2. 清除隔离标记（浏览器下载时才有；包内有只读文件和符号链接，直接 `xattr -dr` 会失败，需用部署清单 2.3 节第 1 步那条命令）；
3. `tccutil reset SystemPolicyAllFiles com.tencent.xinWeChat`，然后**手动**在系统设置里删掉旧的 WeChat 条目、再重新添加；不这样做，双击微信会在约 0.5 秒后自行退出；
4. 运行 `wx doctor`，如果密钥失效再取钥。

## 要求

新增 `scripts/wechat-after-upgrade.sh`（POSIX sh 或 zsh 均可），供**用户在系统自带“终端”App 中运行**。

### 模式

- `--check`（默认）：只检查、不改动，逐项输出状态和下一步建议：
  - 微信版本、签名类型（runtime / adhoc，用 `codesign -dv` 的 flags 判断）；
  - 包内带隔离标记的文件数；
  - 微信是否在运行；
  - 微信的“完全磁盘访问权限”登记情况：能读 `/Library/Application Support/com.apple.TCC/TCC.db` 时（需要终端有完全磁盘访问权限），判断条目是否存在、`auth_value`、登记的签名要求是 cdhash（匹配重签名版本）还是官方证书要求（对重签名版本不生效）；读不到时明确说明“无法检查”，不要猜；
  - `wx doctor --json` 的失败项名称（不含任何内容）。
- `--fix`：按顺序执行恢复，**每一步执行前说明要做什么并请求确认**（`y/N`），用户可以跳过单步：
  1. 微信在运行时，提示用户手动退出，或经确认后用 `osascript -e 'quit app "WeChat"'` 退出，并等待进程消失；
  2. 已是 adhoc 时跳过；否则说明风险后执行 `sudo codesign --force --deep --sign - /Applications/WeChat.app`。sudo 由脚本在用户终端里调用，会提示用户输入密码；
  3. 清除隔离标记（不需要 sudo，复用部署清单那条命令的逻辑，保证只读文件的权限恢复原样）；
  4. 执行 `tccutil reset SystemPolicyAllFiles com.tencent.xinWeChat`，再用 `open "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"` 打开设置页，提示用户“删掉 WeChat 条目后点 + 重新添加并打开开关”，等用户按回车继续；
  5. 验证：`open -a WeChat`，等 8 秒检查进程是否仍在运行。仍在运行则报告成功；否则提示回到第 4 步，并给出临时启动方法（直接运行 `/Applications/WeChat.app/Contents/MacOS/WeChat`）；
  6. 运行 `wx doctor --json`。如果“关键分片密钥”失败，打印部署清单第 3 节的取钥步骤摘要和文档位置，**不自动取钥**。
- `--dry-run`：打印 `--fix` 会执行的每条命令，但不执行。

### 通用要求

- 输出全部中文，不打印 wxid、账号目录名、聊天内容或密钥；路径中的账号目录用 `<账号目录>` 代替。
- 每一步都要检查返回值；失败时说明原因和手动处理方法，然后停止（不要带着错误继续）。
- `wx` 路径默认 `$HOME/.local/bin/wx`，可以用环境变量 `WX` 覆盖。
- 不修改 TCC 数据库文件本身（只用 `tccutil` 和系统设置界面），不关闭 SIP，不改其他系统设置。
- 脚本可独立复制到没有源码的机器上运行（不依赖仓库其他文件）。

### 测试

- 加入 `scripts/test_wechat_after_upgrade.sh` 或 Python 测试：用假的 `codesign`、`xattr`、`pgrep`、`tccutil`、`open`、`wx` 等命令（通过 PATH 注入 stub），覆盖 `--check` 各分支（runtime / adhoc、有无隔离标记、TCC 可读或不可读、cdhash 或官方证书要求）以及 `--dry-run` 的命令列表。测试不得调用真实的 sudo、codesign、tccutil。
- 如果本机有 `shellcheck`，跑一遍并修掉警告；没有就在报告里注明。

## 文档

- `docs/deploy-new-mac.md`：“日常维护”表格中的“微信升级”一行，以及第 2 节开头，改为推荐运行此脚本（保留手动步骤作为备选）。
- `README.md` 加一行入口。

## 约束

- 你（codex）在沙箱里**不得执行** sudo、codesign、tccutil、osascript、open 的真实操作；只能通过 stub 测试。真实验收由 Claude 用 `--check` / `--dry-run` 执行，`--fix` 由用户本人执行。
- 遵守 `docs/ARCHITECTURE.md` 第 3 节。版本号保持 0.7.0。

## 交付

`docs/reports/M6h.md`：做了什么、各模式行为、测试命令与结果、未验证项、建议提交信息。不要提交，不要 push。

## 返工（Claude 本机验收发现，2026-11-13）

真实运行 `--check` 的结果：

- **Mac Mini（macOS 27.2，微信 4.2.0 adhoc）**：932 个隔离标记文件，系统 TCC 中**没有** WeChat 的完全磁盘访问权限条目；但微信**双击启动完全正常**（当前由 launchd 启动并在运行）。脚本却建议“有标记时使用 --fix 清除”“没有登记，请手动添加”，会诱导不必要的改动。
- **MacBook Pro（macOS 27.0，同版本微信）**：条目是 cdhash 要求，脚本只说“需与当前重签名版本核验”，没有真的核验。
- 通过 SSH 运行时，`wx doctor` 的“钥匙串访问”必然失败（SSH 会话读不了登录钥匙串），脚本把它当成诊断失败并 exit 1。

要求：

1. **以实际行为为准给建议**。`--check` 先判断微信是否在运行，以及它的父进程是不是 launchd（即通过双击 / 系统启动，而不是从终端直接运行）。
   - 在运行且由 launchd 启动：输出“微信当前由系统正常启动，隔离标记和权限无需处理”。隔离标记数和 TCC 状态仍然列出，但标为“仅供参考”，不建议修复。
   - 不在运行：建议用户先双击启动一次，再重跑 `--check`；或者经用户确认后，在 `--check` 中加可选的启动验证（`open -a WeChat`，等 8 秒检查是否仍在运行。需要确认，因为会启动微信）。只有启动失败时，才建议修复隔离标记和权限。
   - 从终端直接运行（父进程不是 launchd）：说明这种方式不能证明双击可用。
2. **真正核验 cdhash**：从 `codesign -dvvv /Applications/WeChat.app` 取当前 CDHash（注意可能同时有 sha1 和 sha256，以及 `CandidateCDHashFull` 等字段；以 designated requirement 实际使用的为准，可直接比较 `codesign -d -r-` 里的 cdhash 列表）。与 TCC 条目 csreq 文本中的 `cdhash H"…"` 列表比较，输出“匹配当前版本”或“与当前版本不匹配（需删掉条目重新添加）”。不打印 hash 原值。
3. **签名为 runtime 时**：明确建议运行 `--fix` 重签名（这是唯一必须处理的情况）。
4. **`--fix` 跳过不需要的步骤**：隔离标记数为 0 时跳过该步；TCC 条目存在、授权值为 2 且 cdhash 匹配当前版本时，默认跳过重置（提示“当前登记有效，跳过”，仍允许用户选择执行）。
5. **SSH 会话**：检测到 `SSH_CONNECTION` 或 `SSH_TTY` 时，说明钥匙串相关检查在 SSH 中必然失败、属于正常现象；“钥匙串访问”这一项失败不计入 exit code。
6. 更新 stub 测试，覆盖：launchd 启动且有隔离标记、无 TCC 条目，应为“无需处理”且 exit 0；cdhash 匹配与不匹配；SSH 下钥匙串失败时 exit 0；`--fix` 跳步。
7. 在 `docs/reports/M6h.md` 追加“返工”一节。不要提交。
