# 新 Mac 部署清单

把 wechatcli 部署到另一台 Mac，配合那台机器上登录的微信长期使用。
本清单按 2026-11-13 在第二台 Mac（MacBook Pro，macOS 27.0，微信 4.2.0）上的完整部署过程整理，本次更新的临时副本取钥流程尚未在新机复验。

> **三条约定**
> 1. 带 `sudo` 的命令，一律在新 Mac 的 **系统自带“终端”App** 里执行。不要用 Claude、IDE 或其他 Agent 内置的终端面板：它们通常没有“完全磁盘访问权限”，sudo 子进程会继承这个限制。
> 2. 密码、系统设置、sudo 这几类操作只能由你本人在新 Mac 上完成。其余步骤可以在构建机上通过 SSH 远程完成。
> 3. 不要把密钥、聊天内容、wxid、数据目录名贴到聊天、issue 或文档里。

## 总览

| 步骤 | 内容 | 谁来做 | 大约耗时 |
|---|---|---|---|
| 0 | 前提检查 | — | 2 分钟 |
| 1 | 把 wx 和仓库装到新 Mac | 构建机远程推送（推荐），或新机自行构建 | 5 分钟 |
| 2 | 检查终端权限与官方微信 | **你**（sudo、系统设置） | 10 分钟 |
| 3 | 临时副本登录前启动取钥 | **你**（sudo、在微信里翻旧记录） | 15～30 分钟 |
| 4 | 钥匙串授权 | **你**（点“始终允许”） | 1 分钟 |
| 5 | 语音模型 | 远程即可 | 3 分钟 |
| 6 | 接入 AI Agent | 你或远程 | 2 分钟 |
| 7 | 验收 | **你**（在新 Mac 终端执行，SSH 里读不了钥匙串） | 2 分钟 |

---

## 0. 前提

- [ ] macOS，Apple Silicon。Intel 可以构建，但取钥和语音原生库未验证。
- [ ] 已安装官方微信 4.x，能在本机登录目标账号。
- [ ] 构建机（已部署好的那台 Mac）上的 wx 已用 Apple Development 证书签名，见 [dev-signing.md](dev-signing.md)。检查方法：
  ```bash
  codesign -dvv ~/.local/bin/wx 2>&1 | grep -E '^Authority=Apple Development'
  ```

## 1. 安装 wx 和仓库

### 1A. 从构建机通过局域网推送（推荐，已实测）

**新 Mac 上（你来做）**：打开 系统设置 → 通用 → 共享 → **远程登录**，并记下用户名和局域网 IP。

**构建机上**（下文用 `<用户>@<IP>` 代表新 Mac）：

```bash
# ① 生成一把专门用于局域网的密钥（只需一次），并装到新 Mac。需要输入一次新 Mac 的登录密码
[ -f ~/.ssh/id_ed25519_lan ] || ssh-keygen -q -t ed25519 -N '' -C wechatcli-lan -f ~/.ssh/id_ed25519_lan
ssh-copy-id -i ~/.ssh/id_ed25519_lan.pub <用户>@<IP>
```

```bash
# ② 推送签名好的二进制和仓库（仓库只包含已提交的内容，不含 refs/ 和构建产物）
cd '/path/to/wechatcli'
git bundle create /tmp/wechatcli.bundle main
scp -i ~/.ssh/id_ed25519_lan ~/.local/bin/wx /tmp/wechatcli.bundle <用户>@<IP>:/tmp/
rm -f /tmp/wechatcli.bundle
```

```bash
# ③ 在新 Mac 上安装（通过 SSH 执行）
ssh -i ~/.ssh/id_ed25519_lan <用户>@<IP> '
  set -e
  mkdir -p ~/.local/bin ~/Projects
  staged=$(mktemp ~/.local/bin/.wx.new.XXXXXX)
  trap "rm -f \"$staged\"" EXIT
  cp /tmp/wx "$staged"
  chmod +x "$staged"
  "$staged" --version
  codesign -v "$staged"
  mv -f "$staged" ~/.local/bin/wx
  rm -f /tmp/wx
  git clone -q /tmp/wechatcli.bundle ~/Projects/wechatcli && rm -f /tmp/wechatcli.bundle
  cd ~/Projects/wechatcli && git remote set-url origin https://github.com/wuxiaoxia88/wechatcli.git
'
```

- 手动替换二进制时，先复制到目标目录中的临时文件，校验后用 `mv -f` 原子替换，以避免 macOS 终止原地覆盖的程序。
- 用 scp 传输不会带隔离标记。如果改用 AirDrop、网盘或浏览器传输，需要在新 Mac 上执行 `xattr -d com.apple.quarantine ~/.local/bin/wx`。
- 以后更新：重复第 ② 步，然后在新 Mac 上执行 `cd ~/Projects/wechatcli && git pull --ff-only /tmp/wechatcli.bundle main`；二进制按第 ③ 步复制、校验和替换。用同一证书签名的新版本**不会再要求钥匙串授权**（已在第二台 Mac 实测）。

### 1B. 在新 Mac 上从源码构建（备选）

```bash
xcode-select --install                                     # 已装 Xcode 或 CLT 可跳过
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
gh auth login && gh repo clone wuxiaoxia88/wechatcli ~/Projects/wechatcli
cd ~/Projects/wechatcli
sh scripts/install.sh --sign '<本机 Apple Development 证书 SHA-1>'
```

- 首次构建需要联网，下载 Rust 依赖与 sherpa-onnx 静态包。
- 证书：在 Xcode → Settings → Accounts 登录同一个 Apple ID，在 Manage Certificates 中点 + 新建 Apple Development，然后用 `security find-identity -v -p codesigning` 查 SHA-1。如果显示 0 个有效身份、报 `unable to build chain`，按 [dev-signing.md](dev-signing.md) 导入 Xcode 自带的 G3 中间证书。
- 不带 `--sign` 也能用，但每次改代码重编译后都要重新授权钥匙串。

### PATH（可选）

```bash
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc && source ~/.zshrc
```

配置 Agent 时始终写绝对路径 `/Users/<用户名>/.local/bin/wx`，不依赖 PATH。

---

## 2. 系统权限与零修改官方微信取钥（你在新 Mac 上做）

> **重要（v0.8.0 起）**：**绝不要对 `/Applications/WeChat.app` 原地执行 `codesign` 重签名！** 原地重签名会破坏微信官方签名，导致微信自带截图功能失效、双击闪退及 TCC 权限损坏。如果此前曾原地重签过，建议重新安装官方微信以恢复全部原生功能。

### 2.1 给“终端”开完全磁盘访问权限

系统设置 → 隐私与安全性 → **完全磁盘访问权限** → 添加“终端”App → 完全退出终端（⌘Q）后重新打开。

## 3. 在新 Mac 的系统终端取钥

退出官方微信（⌘Q），在仓库根目录执行以下命令。

```sh
sh scripts/macos-temp-extract.sh --run
```

让临时副本停在登录界面，在终端按回车启动 hook，按提示完成授权。等 hook 就绪，出现“请现在在微信里操作”后再登录临时副本。等待期间可打开旧记录和大图，让微信加载相关分片。

脚本通过管道将密钥交给普通用户进程导入钥匙串，明文密钥不落盘。脚本退出时清理临时副本。重新打开官方微信，用 `wx doctor --json` 检查覆盖情况。

---

## 4. 钥匙串授权（你在新 Mac 上做）

```bash
~/.local/bin/wx keychain authorize
```

如果弹出“wx 想要使用钥匙串中的机密信息”，输入登录密码，点“**始终允许**”。弹框可能藏在其他窗口后面，按 F3 或三指上推就能找到。
每台 Mac 只需授权一次。以后替换成同一证书签名的新版本不会再弹框；证书续期见 [dev-signing.md 的“证书续期”](dev-signing.md#证书续期)。

---

## 5. 语音模型

```bash
~/.local/bin/wx asr install          # 约 240MB，联网下载并校验
~/.local/bin/wx asr status --json    # 应显示 installed=true verified=true
```

这一步可以通过 SSH 远程执行，不需要钥匙串。

---

## 6. 接入 AI Agent

完整说明见 **[Agent 对接手册](AGENT_GUIDE.md)**，可以直接把这份文档交给 Agent 阅读。常用的几条：

```bash
# Claude Code（用户级，所有项目可用）
claude mcp add --scope user --transport stdio wechat -- /Users/<用户名>/.local/bin/wx mcp
```

```bash
# Codex
codex mcp add wechat -- /Users/<用户名>/.local/bin/wx mcp
```

通用 MCP 配置（Claude Desktop、Cursor、Cline、Windsurf、Cherry Studio 等）：

```json
{ "mcpServers": { "wechat": { "command": "/Users/<用户名>/.local/bin/wx", "args": ["mcp"] } } }
```

- 已打开的 Claude Code 会话需要运行 `/mcp` 重新连接。
- **每个会调用 wx 的 AI 应用，都必须开启“完全磁盘访问权限”**（2026-11-19 在第二台 Mac 上用 AntiGravity 实测确认）。macOS 的隐私权限跟着**发起调用的 App**走：从某个 App 里调用 wx 时，wx 以及它启动的后台服务都继承这个 App 的权限。
  - **症状**：`wx history` 等查询报 `db_open_failed`（“数据库密钥或格式无效”）；`wx doctor --json` 中“完全磁盘访问权限”为 `permission_denied`，“SQLCipher 在线打开”报 `Error code 14: Unable to open the database file`；但“钥匙串访问”和“数据库密钥”都正常。看起来像密钥坏了，其实是权限问题。
  - **处理**：系统设置 → 隐私与安全性 → 完全磁盘访问权限 → 找到该 App（不在列表里就点“+”添加）→ **打开开关** → **完全退出该 App（⌘Q）再重新打开**。然后在该 App 里运行一次 `~/.local/bin/wx daemon stop`，让下次查询以正确的权限重新启动后台服务。
  - 后台服务由**最先调用 wx 的那个 App** 启动，之后所有调用都共用它。如果它是由一个没有权限的 App 启动的，其他 App 也会跟着失败，这时同样先 `wx daemon stop`。
  - SSH 会话里启动的后台服务读不了登录钥匙串（报 `keychain_auth_required`），不要用 SSH 测试代替本机测试；测完记得 `wx daemon stop`。

---

## 7. 验收（你在新 Mac 的“终端”里执行）

SSH 会话读不了登录钥匙串，所以验收要在新 Mac 本机执行。下面这段只输出条数和完整性，不含任何内容：

```bash
W=~/.local/bin/wx
$W doctor --json </dev/null | /usr/bin/python3 -c 'import json,sys;print("doctor 失败项:",[r["name"] for r in json.load(sys.stdin)["data"] if not r["ok"]])'
for a in "sessions -n 5" "unread -n 5" "timeline -n 5" "sns-feed -n 5" "biz-articles -n 5" "favorites -n 5" "sync status" "asr status"; do
  $W ${=a} --json </dev/null 2>/dev/null | /usr/bin/python3 -c 'import json,sys;a=sys.argv[1];d=json.load(sys.stdin);m=d.get("meta") or {};print(a,"条数=",len(d.get("data") or []),"完整=",m.get("complete"),"错误=",(d.get("error") or {}).get("code"))' "$a"
done
```

预期结果：

- **doctor**：最多只剩“daemon socket”一项失败（后台服务当时没在运行，下次查询会自动启动）。
- **sessions、unread、timeline、sns-feed、sync status、asr status**：都有数据，且“完整=True”。
- **biz-articles、favorites**：如果对应库缺钥，会显示不完整或 `missing_key`，属于已知状态。

有源码时，还可以运行完整验收：

```bash
cd ~/Projects/wechatcli
python3 scripts/acceptance.py "$HOME/.local/bin/wx" --chat '<会话>' --group '<群>' --voice-message '<语音 msg_key>'
```

输出只含计数与错误码，最后一行应为 `{"failure_count": 0, "exit_code": 0}`。缺少密钥（`missing_key`）的库会列在 `known_key_gaps` 里，不计入失败；如果公众号文章不完整的原因不是缺密钥，可能会计为 1 项失败。

---

## 日常维护

| 事件 | 要做的事 |
|---|---|
| **微信升级** | 在系统自带“终端”运行 `sh scripts/wechat-after-upgrade.sh --check`，按检查建议由本人运行 `--fix` 逐步确认恢复（系统正常启动时无需处理隔离标记和权限）；可先用 `--dry-run` 查看命令。关键分片缺钥时见第 3 节 |
| **wx 升级** | 构建机签名安装后，按 1A 第 ② ③ 步推送；不需要重新授权 |
| **证书到期（每年）** | 已安装的 wx 不受影响。下次更新 wx 前，在构建机上续期证书，步骤见 [dev-signing.md 的“证书续期”](dev-signing.md#证书续期) |
| **换微信账号** | 新账号重做第 3、4 节。每个账号的钥匙串条目独立，互不影响 |
| **重启电脑** | 不需要任何操作：密钥在钥匙串里，后台服务按需自动启动，微信直接双击打开。（这是按机制推断的，尚未实测重启） |
| 提示 `keychain_auth_required` | 做第 4 节 |
| 提示 `cursor_expired` | Agent 的同步位置过期，按 [Agent 对接手册](AGENT_GUIDE.md) 6.4 节恢复 |

## 常见问题

| 现象 | 处理 |
|---|---|
| 钥匙串弹框找不到 | 按 F3 或三指上推查看所有窗口；它可能在别的桌面空间里 |
| 取钥只拿到十几个密钥 | 正常现象，按第 3 节在等待期间翻旧记录，多做几轮 |
| SSH 里运行 wx 报 `keychain_auth_required` | 正常。SSH 会话读不了登录钥匙串，验收要在新 Mac 本机执行 |

## 卸载

```bash
sh ~/Projects/wechatcli/scripts/uninstall.sh --dry-run      # 只列清单
sh ~/Projects/wechatcli/scripts/uninstall.sh --keep-data    # 只删二进制，保留数据与密钥
sh ~/Projects/wechatcli/scripts/uninstall.sh                # 逐项确认：二进制、~/.wechatcli、钥匙串条目（不可恢复）
claude mcp remove --scope user wechat
```

卸载不会触碰微信文件。要恢复微信的官方签名，重新安装官方微信即可。
