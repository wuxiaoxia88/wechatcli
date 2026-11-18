# 开发期签名与钥匙串授权

Rust 构建的 ad-hoc 签名会随编译产物变化，旧钥匙串授权可能失效。
在普通用户的本机终端运行 `wx keychain authorize`，在弹框中选择“始终允许”。
程序重新编译或升级后可能需要再次授权。后台与无 TTY 命令禁止弹框，
需要授权时返回 `keychain_auth_required`；兜底读取超时为 10 秒。

**本机验证结论（2026-11-12，macOS 27.2）：自签名证书无效。** 用自签名“代码签名”证书
（`install.sh --sign '<证书名>'`）签名后，designated requirement 稳定为
`identifier "com.wechatcli.wx" and certificate leaf = H"…"`。但修改源码重编译后，
非交互读取仍返回 `keychain_auth_required`。原因是登录钥匙串条目的 partition list：
没有 Apple Team ID 的程序按二进制 cdhash 记入，每次编译都会变化。源码不变的确定性重编译，
cdhash 相同，不需要重新授权。

要让授权跨编译保持，需要带 Team ID 的证书：在 Xcode → Settings → Accounts 登录 Apple ID
（免费 Personal Team 即可），Manage Certificates 中新建 “Apple Development” 证书，
然后 `sh scripts/install.sh --sign '<证书 SHA-1 或完整名称>'`。

**已在本机验证（2026-11-12）：** 使用 Apple Development 证书签名后，修改源码重编译（二进制哈希已变化），
非交互读取钥匙串仍然成功，不弹框。designated requirement 为
`anchor apple generic and certificate leaf[subject.CN] = "Apple Development: …"`，证书续期后仍保持一致。
如果 `security find-identity -v -p codesigning` 显示 0 个有效身份、codesign 报
`unable to build chain`，说明缺少 G3 中间证书。Xcode 自带此证书，可直接导入：
`security import /Applications/Xcode.app/Contents/SharedFrameworks/DVTFoundation.framework/Versions/A/Resources/AppleWWDRCA-2030.cer -k ~/Library/Keychains/login.keychain-db`。
多台 Mac：在一台机器上签名后复制同一个二进制即可；各台首次使用时授权一次。
脚本不创建证书、不修改系统设置，也不签名微信。

## 证书续期

免费 Personal Team 的 Apple Development 证书**有效期 1 年**。查看到期时间：

```sh
security find-certificate -a -c "Apple Development" -p ~/Library/Keychains/login.keychain-db \
  | openssl x509 -noout -subject -enddate
```

**到期前后的影响**：

- 已经安装的 wx **不受影响**，证书过期后照常运行，也照常读取钥匙串。代码签名只在签名那一刻检查证书是否有效。
- 受影响的只有**重新编译安装**：证书过期后，`install.sh --sign` 会签名失败。所以不必卡着到期日处理，下次要更新 wx 之前续期即可。

**续期步骤**（在构建机上操作）：

1. 打开 Xcode → Settings（⌘,）→ **Accounts**，选中你的 Apple ID。如果提示需要重新登录，就重新登录。
2. 点 **Manage Certificates…** → 左下角 **+** → **Apple Development**，生成一张新证书，然后点 Done。旧证书可以留着，过期后可在“钥匙串访问”里删除。
3. 查新证书的 SHA-1。如果同时有新旧两张，选到期时间较晚的那一张：
   ```sh
   security find-identity -v -p codesigning
   ```
   如果显示 0 个有效身份、报 `unable to build chain`，按上文导入 G3 中间证书。
4. 用新证书签名安装：
   ```sh
   sh scripts/install.sh --sign '<新证书 SHA-1>'
   ```
5. 验证本机读取钥匙串不弹框：
   ```sh
   ~/.local/bin/wx doctor --json </dev/null | python3 -c 'import json,sys;print([(r["name"],r["ok"]) for r in json.load(sys.stdin)["data"] if r["name"]=="钥匙串访问"])'
   ```
   如果弹框或显示 False，运行 `~/.local/bin/wx keychain authorize`，选“始终允许”。
6. 按 [部署清单](deploy-new-mac.md) 1A，把新二进制复制到其他 Mac。每台运行第 5 步验证一次。

**会不会要求重新授权**：钥匙串的授权按 Team ID 记录，designated requirement 只校验证书名（`subject.CN`）和 Apple 签发链，不绑定具体某一张证书。续期后 Team ID 和证书名通常不变，因此**预期不需要重新授权**。这一点按机制推断，尚未在真实续期中验证；如果弹框，在每台 Mac 上授权一次即可。

**会让授权失效的情况**：换了 Apple ID（Team ID 变化）、证书名变化，或者改回 ad-hoc 签名（安装时漏了 `--sign`）。出现这些情况时，每台 Mac 需要重新授权一次。

```sh
export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"
cargo build --release
mkdir -p target/release
staged=$(mktemp target/release/.wx.new.XXXXXX)
cp "$CARGO_TARGET_DIR/release/wx" "$staged" && chmod +x "$staged" && "$staged" --version && mv -f "$staged" target/release/wx
rm -f "$staged"
scripts/dev-sign.sh '你的代码签名证书名'
target/release/wx keychain authorize
```

首次迁移旧的逐库条目时会提示可能出现多次授权。迁移先完整读取旧条目，再写入
单账号 JSON 条目并读回校验，最后删除旧条目和索引；失败后可重试。
不要手工删除 `daemon.lock`：运行中删除锁文件会破坏单实例保证。
