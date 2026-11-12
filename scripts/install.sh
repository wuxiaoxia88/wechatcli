#!/bin/sh
set -eu
certificate=
case "${1-}" in
  --sign) [ "$#" -eq 2 ] || { echo 'Usage: scripts/install.sh [--sign certificate]' >&2; exit 2; }; certificate=$2 ;;
  '') ;;
  *) echo 'Usage: scripts/install.sh [--sign certificate]' >&2; exit 2 ;;
esac
[ "$(uname -s)" = Darwin ] || { echo 'Requires macOS' >&2; exit 1; }
case "$(uname -m)" in arm64|x86_64) ;; *) echo 'Unsupported architecture' >&2; exit 1;; esac
command -v cargo >/dev/null
command -v rustc >/dev/null
cargo --version >/dev/null
rustc --version >/dev/null
xcode-select -p >/dev/null
xcrun --find clang >/dev/null
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo build --release --locked
if [ -n "$certificate" ]; then
  scripts/dev-sign.sh "$certificate" "$CARGO_TARGET_DIR/release/wx"
fi
mkdir -p "$HOME/.local/bin"
rm -f "$HOME/.local/bin/wx"
cp "$CARGO_TARGET_DIR/release/wx" "$HOME/.local/bin/wx"
case ":${PATH}:" in *":$HOME/.local/bin:"*) ;; *)
  echo '请自行在 shell 配置中添加：export PATH="$HOME/.local/bin:$PATH"' ;;
esac
cat <<'NEXT'
安装完成。下一步由你在本机操作（详见 README）：
1. 授予终端“完全磁盘访问权限”。
2. 若 Hardened Runtime 阻止取钥，按 README 了解风险后重签名微信。
3. sudo "$HOME/.local/bin/wx" init
4. "$HOME/.local/bin/wx" keychain authorize
5. "$HOME/.local/bin/wx" asr install（可选）
6. 按 docs/integrations.md 配置 Agent，使用 wx 的绝对路径。
NEXT
