# 开发期签名与钥匙串授权

Rust 构建的 ad-hoc 签名会随编译产物变化，旧钥匙串授权可能失效。
在普通用户的本机终端运行 `wx keychain authorize`，在弹框中选择“始终允许”。
程序重新编译或升级后可能需要再次授权。后台与无 TTY 命令禁止弹框，
需要授权时返回 `keychain_auth_required`；兜底读取超时为 10 秒。

可选：用户在 macOS“钥匙串访问”的证书助理中创建自签名证书，证书类型选择
“代码签名”。使用同一个证书和 identifier 签名，可使授权跨编译保持；仍需本机验证。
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
