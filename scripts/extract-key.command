#!/bin/zsh
# 在 Terminal.app 中运行：取微信数据库密钥（需要 Terminal 已获得“完全磁盘访问权限”）
cd "$(dirname "$0")/.." || exit 1
B="$HOME/Library/Containers/com.tencent.xinWeChat/Data/Documents/xwechat_files"
if ! ls "$B" >/dev/null 2>&1; then
  echo "❌ 终端没有完全磁盘访问权限：系统设置 → 隐私与安全性 → 完全磁盘访问权限 → 打开“终端”，然后完全退出终端再双击本脚本。"
  read -k1 "?按任意键关闭…"; exit 1
fi
echo "✅ 磁盘权限正常。接下来输入 Mac 登录密码（输入时不显示字符）。"
echo "取钥期间请保持微信登录，并在 90 秒内随手点开几个聊天。"
sudo ./target/release/wx init --hook-seconds 90
echo
./target/release/wx doctor
echo
read -k1 "?完成。按任意键关闭…"
