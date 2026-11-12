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
然后 `sh scripts/install.sh --sign 'Apple Development: …'`（尚未在本机验证）。
脚本不创建证书、不修改系统设置，也不签名微信。

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo build --release
mkdir -p target/release
rm -f target/release/wx
cp /tmp/wechatcli-target/release/wx target/release/wx
scripts/dev-sign.sh '你的代码签名证书名'
target/release/wx keychain authorize
```

首次迁移旧的逐库条目时会提示可能出现多次授权。迁移先完整读取旧条目，再写入
单账号 JSON 条目并读回校验，最后删除旧条目和索引；失败后可重试。
不要手工删除 `daemon.lock`：运行中删除锁文件会破坏单实例保证。
