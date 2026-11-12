#!/bin/sh
set -eu
keep=0
dry=0
for option in "$@"; do
  case "$option" in --keep-data) keep=1;; --dry-run) dry=1;;
    *) echo 'Usage: scripts/uninstall.sh [--keep-data] [--dry-run]' >&2; exit 2;; esac
done
confirm() {
  printf '%s [y/N] ' "$1"
  read -r answer || return 1
  [ "$answer" = y ] || [ "$answer" = Y ]
}
echo '删除清单：~/.local/bin/wx'
if [ "$keep" -eq 0 ]; then
  echo '删除清单：~/.wechatcli/（含模型、state.db、配置与日志）'
  echo '删除清单：登录钥匙串 service=wechatcli 的全部条目'
fi
[ "$dry" -eq 0 ] || exit 0
if [ -x "$HOME/.local/bin/wx" ]; then
  echo '删除前需要停止 wx daemon。'
  if confirm '停止 daemon 并删除二进制？'; then
    "$HOME/.local/bin/wx" daemon stop
    rm -f "$HOME/.local/bin/wx"
  else
    echo '已取消卸载。'
    exit 1
  fi
elif [ -e "$HOME/.wechatcli/daemon.pid" ]; then
  echo '缺少安装的 wx，但发现 daemon.pid；请先用已有 wx daemon stop，再重试。' >&2
  exit 1
elif confirm '删除二进制（若存在）？'; then
  rm -f "$HOME/.local/bin/wx"
else
  exit 1
fi
[ "$keep" -eq 0 ] || exit 0
if confirm '永久删除 ~/.wechatcli/ 中所有数据？'; then
  [ ! -L "$HOME/.wechatcli" ] || { echo '拒绝删除符号链接目录' >&2; exit 1; }
  rm -rf "$HOME/.wechatcli"
fi
if confirm '删除登录钥匙串所有 wechatcli 条目？'; then
  # Never request (-w/-g) or print secret attributes. security deletes one match per call.
  keychain="$HOME/Library/Keychains/login.keychain-db"
  while :; do
    status=0
    security find-generic-password -s wechatcli "$keychain" >/dev/null 2>&1 || status=$?
    [ "$status" -ne 44 ] || break
    [ "$status" -eq 0 ] || {
      echo '无法读取钥匙串；请解锁后重试，并在钥匙串访问中核查。' >&2
      exit 1
    }
    security delete-generic-password -s wechatcli "$keychain" >/dev/null 2>&1 || {
      echo '钥匙串删除失败，请在“钥匙串访问”中删除 wechatcli 条目。' >&2
      exit 1
    }
  done
  echo '钥匙串清理结束；若钥匙串锁定或拒绝访问，请解锁后在钥匙串访问中核查。'
fi
