# 新 Mac 部署清单

把 wechatcli 部署到另一台 Mac，并配合那台机器上登录的微信长期使用。
按顺序逐项完成，每项后面附有验证方法。标记“未验证”的步骤还没有在第二台 Mac 上实测过。

> 约定：带 `sudo` 的命令一律在 **系统自带“终端”App** 里执行，不要用 Claude 或 IDE 内置的终端面板。
> 后者通常没有“完全磁盘访问权限”，sudo 子进程会继承它的权限，导致取钥失败（`permission_denied`）。
> 不要把密钥、聊天内容或 `wx` 的真实输出贴到聊天、issue 或文档里。

## 0. 前提

- [ ] macOS，Apple Silicon（Intel 可以构建，但取钥和语音原生库未验证）。
- [ ] 已安装微信 4.x，且已登录要长期使用的账号。
- [ ] 准备好 wx 二进制，二选一：
  - **方案 A（推荐）**：从已部署的 Mac 复制签名好的二进制，新机不用装 Rust。
  - **方案 B**：在新机上从源码构建。

## 1A. 复制二进制（推荐）

在**已部署的 Mac**（构建机）上：

```bash
cd '/path/to/wechatcli'
sh scripts/install.sh --sign '<Apple Development 证书 SHA-1>'
codesign -dvv ~/.local/bin/wx 2>&1 | grep -E '^Authority=Apple Development|^TeamIdentifier'
scp ~/.local/bin/wx <新机用户>@<新机地址>:/tmp/wx
```

在**新 Mac** 上：

```bash
mkdir -p ~/.local/bin
rm -f ~/.local/bin/wx
cp /tmp/wx ~/.local/bin/wx && rm -f /tmp/wx
chmod +x ~/.local/bin/wx
xattr -d com.apple.quarantine ~/.local/bin/wx 2>/dev/null   # 通过 AirDrop/网盘/浏览器传输时需要
~/.local/bin/wx --version                                   # 应输出 wx 0.7.0
```

- 先 `rm -f` 再复制，直接覆盖正在使用的二进制可能被 macOS 以 SIGKILL 终止。
- 同一个签名二进制可以在多台 Mac 使用：每台首次读取钥匙串时授权一次（见第 5 步），之后替换成同一证书签名的新版本，不会再弹框（2026-11-13 已在第二台 Mac 实测）。

## 1B. 从源码构建（备选）

```bash
xcode-select --install                                      # 已装 Xcode 或 CLT 可跳过
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
gh auth login && gh repo clone wuxiaoxia88/wechatcli        # 私有仓库
cd wechatcli
sh scripts/install.sh --sign '<本机 Apple Development 证书 SHA-1>'
```

- 首次构建需要联网，下载 Rust 依赖与 sherpa-onnx 静态包。
- 证书：在 Xcode → Settings → Accounts 登录同一个 Apple ID，在 Manage Certificates 中点 + 新建 Apple Development，然后用 `security find-identity -v -p codesigning` 查 SHA-1。
- 如果显示 0 个有效身份、codesign 报 `unable to build chain`，导入 Xcode 自带的 G3 中间证书（详见 [dev-signing.md](dev-signing.md)）：
  ```bash
  security import /Applications/Xcode.app/Contents/SharedFrameworks/DVTFoundation.framework/Versions/A/Resources/AppleWWDRCA-2030.cer -k ~/Library/Keychains/login.keychain-db
  ```
- **不带 `--sign` 安装也能用**，但每次改代码重编译都要重新授权钥匙串。

## 2. PATH（可选）

```bash
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc && source ~/.zshrc
```

Agent 配置始终写绝对路径 `/Users/<用户名>/.local/bin/wx`，不依赖 PATH。

## 3. 系统权限

- [ ] 系统设置 → 隐私与安全性 → **完全磁盘访问权限**：添加“终端”App，然后完全退出并重新打开终端。
- [ ] 检查微信签名：
  ```bash
  codesign -dv /Applications/WeChat.app 2>&1 | grep -E 'flags|Authority'
  ```
  显示 `runtime`（Hardened Runtime）且后续取钥失败时，才需要重签名微信。重签名会替换官方签名，可能影响微信更新；恢复方法是重新安装官方微信。不需要关闭 SIP。先退出微信，再执行：
  ```bash
  sudo codesign --force --deep --sign - /Applications/WeChat.app
  ```
- [ ] **重签名后必须做（否则双击微信会闪退）**。2026-11-13 在 macOS 27.0 上实测：
  1. 如果微信是用浏览器下载的，清掉隔离标记。包内有只读文件和符号链接，直接 `xattr -dr` 会中途失败，需要先临时加写权限：
     ```bash
     A=/Applications/WeChat.app; L=$(mktemp); find $A -xattrname com.apple.quarantine ! -perm -u+w -print0 > $L; xargs -0 chmod u+w < $L; xattr -dr com.apple.quarantine $A; find $A -type l -xattrname com.apple.quarantine -exec xattr -s -d com.apple.quarantine {} +; xargs -0 chmod u-w < $L; rm -f $L
     ```
  2. 给重签名后的微信**重新登记**完全磁盘访问权限：
     ```bash
     tccutil reset SystemPolicyAllFiles com.tencent.xinWeChat
     ```
     然后在 系统设置 → 隐私与安全性 → 完全磁盘访问权限 里，删掉旧的 WeChat 条目，再点“+”重新添加 WeChat 并打开开关。
  - 原因：重签名后，微信不再被系统认作它自己数据目录的主人，访问自己的数据会被“App 数据保护”拒绝（EPERM），然后它会直接退出（`lstat: No such file or directory`，退出码 255）。旧的授权条目登记的是腾讯官方签名，对重签名版本不生效，必须删掉重加。
  - 在“终端”里直接运行 `/Applications/WeChat.app/Contents/MacOS/WeChat` 不受影响（权限算在终端头上），可以作为临时启动方法。
  - **每次微信升级都会恢复官方签名，需要重复：重签名 → 第 1、2 步。**

验证：`~/.local/bin/wx doctor --json` 中的“完全磁盘访问权限”“WeChat 签名”“SIP”“lldb”为 ok；双击微信能正常打开。

## 4. 取钥（sudo，在“终端”App 中）

**推荐直接用登录界面 hook 流程**，一次拿全所有库（含公众号、收藏）：

1. 微信 ⌘Q 完全退出，再打开并停在**登录界面**，先不要登录。
2. 运行：
   ```bash
   sudo "$HOME/.local/bin/wx" key extract --hook-seconds 180
   ```
3. 命令开始等待后**登录微信**。在 3 分钟内打开一个**公众号会话**和**收藏**页，各滑动几下。
4. 命令结束后，用普通用户运行一次（把临时密钥迁入钥匙串）：
   ```bash
   ~/.local/bin/wx key list --json
   ```

原理：已经打开的数据库不会再触发 hook。登录后才取钥，会漏掉启动时就打开的库（例如 `biz_message_0.db`）。
也可以先运行 `sudo "$HOME/.local/bin/wx" init`（内存扫描），缺库时再走上面的 hook 流程。

**补齐历史分片 `message_N.db` 和语音库 `media_0.db`**（2026-11-13 在第二台 Mac 上实测有效）：
这些冷分片只有在微信真正读到那段历史时才会打开，所以必须在 hook **等待期间**去翻。微信保持登录，运行：
```bash
sudo "$HOME/.local/bin/wx" key extract --hook-seconds 600
```
看到“等待 600s”后再操作：
- 在老会话里点“…”→ 查找聊天记录 → **日期**，选能选到的最早一天，对 5～10 个最老的私聊和群都做一遍；
- 全局搜索一个常见字，点“查看更多聊天记录”，再点开最早的结果；
- 播放一条语音（触发 `media_0.db`），打开一次朋友圈。

每轮拿到的密钥都会累积保存；缺哪个分片，就针对更早的时间段再翻一轮。
在微信 4.1.15 上内存扫描完全无效，4.2.0 上命中也很少，主要靠这种 hook 方式。
报错 `permission_denied` 时，请在系统自带“终端”App 运行并确认终端有完全磁盘访问权限，IDE / Agent 面板通常没有。`process_access_denied` 表示签名预检或 task_for_pid / 内存读取失败：官方 Hardened Runtime 会在扫描前报错，按 hint 由用户处理签名（重签会改变签名及授权，更新后可能需重做）；非 root 时 hint 提示 sudo。`process_not_found` 表示未找到唯一 WeChat PID，不能据此断言是磁盘权限问题。

验证：`~/.local/bin/wx doctor --json` 中“关键分片密钥”为 ok；`~/.wechatcli/pending_keys.json` 已不存在。
剩下的“旁路库密钥”缺口（AI 助手、接龙、第三方图标等附属库）不影响任何 wx 命令。

## 5. 钥匙串授权

```bash
~/.local/bin/wx keychain authorize
```

如果弹出“wx 想要使用钥匙串中的机密信息”，输入登录密码，点“**始终允许**”。弹框可能藏在其他窗口后面，可按 F3 或用三指上推查找。
用 Apple Development 签名的二进制，之后升级不再弹框。证书每年续期一次，续期后预期也不需要重新授权，步骤见 [dev-signing.md 的“证书续期”](dev-signing.md#证书续期)。

验证：`~/.local/bin/wx doctor --json </dev/null` 中“钥匙串访问”为 ok。

## 6. 语音模型（可选）

```bash
~/.local/bin/wx asr install        # 约 240MB，联网下载并校验
~/.local/bin/wx asr status --json
```

## 7. 接入 Agent

Claude Code（用户级，所有项目可用）：

```bash
claude mcp add --scope user --transport stdio wechat -- "$HOME/.local/bin/wx" mcp
claude mcp list | grep wechat      # 应显示 Connected
```

已经打开的 Claude Code 会话需要运行 `/mcp` 重连。Codex、Cursor、Claude Desktop 的配置见 [integrations.md](integrations.md)。
如果 MCP 工具报权限或读库错误，说明 daemon 由没有完全磁盘访问权限的 App 启动。这时先在“终端”里运行一次 `~/.local/bin/wx sessions -n 1`，让 daemon 从终端启动；或者给该 Agent App 也授予完全磁盘访问权限。未验证。

## 8. 验收

```bash
~/.local/bin/wx doctor --json
~/.local/bin/wx doctor --disk --json
~/.local/bin/wx sessions -n 5 --json
~/.local/bin/wx biz-articles -n 5 --json
~/.local/bin/wx favorites -n 5 --json
~/.local/bin/wx sync status --json
```

逐项确认 `meta.complete` 为 true、`error` 为空。也可以运行仓库里的完整验收（需要源码）：

```bash
python3 scripts/acceptance.py "$HOME/.local/bin/wx" --chat '<会话>' --group '<群>' --voice-message '<语音 msg_key>'
```

输出只含计数与错误码，最后一行应为 `{"failure_count": 0, "exit_code": 0}`。

## 日常维护

| 事件 | 要做的事 |
|---|---|
| 微信升级 | 运行 `wx doctor --json`。签名或密钥失效时，重做第 3 步重签名和第 4 步取钥 |
| wx 升级 | 构建机签名安装后，按 1A 复制到各台 Mac；Apple Development 签名不需要重新授权 |
| 证书到期（每年） | 已安装的 wx 不受影响；下次更新 wx 前在 Xcode 中续期，用新 SHA-1 签名安装，再复制到各台。步骤见 [dev-signing.md 的“证书续期”](dev-signing.md#证书续期) |
| 换微信账号 | 新账号重做第 4 步。每个账号的钥匙串条目独立，互不影响 |
| 提示 `keychain_auth_required` | 运行第 5 步 |
| 提示 `cursor_expired` | Agent 的同步游标过期，需要重建基线，见 README“MCP 与同步” |

## 卸载

```bash
sh scripts/uninstall.sh --dry-run      # 只列清单
sh scripts/uninstall.sh --keep-data    # 只删二进制，保留数据与密钥
sh scripts/uninstall.sh                # 逐项确认：二进制、~/.wechatcli、钥匙串条目（不可恢复）
claude mcp remove --scope user wechat
```

没有源码时，`uninstall.sh` 可以从构建机复制过来，它不依赖仓库其他文件。卸载不会触碰微信文件；如果之前重签名过微信，要恢复官方签名需重新安装官方微信。
