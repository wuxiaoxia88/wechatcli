#!/bin/zsh
# 仅打印本机取钥指引，不自动提权、签名或修改权限。
cat <<'NEXT'
请按 README 在本机终端完成权限设置，手动执行：
sudo "$HOME/.local/bin/wx" init
"$HOME/.local/bin/wx" keychain authorize

内存扫描未命中时：先停留微信登录界面，再启动：
sudo "$HOME/.local/bin/wx" key extract --hook-seconds 120
等待期间登录微信，再用普通用户运行 keychain authorize。
NEXT
read -k1 "?按任意键关闭…"
