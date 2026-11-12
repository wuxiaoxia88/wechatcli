#!/bin/sh
set -eu
if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
    echo 'Usage: scripts/dev-sign.sh <证书名> [binary]' >&2
    exit 2
fi
codesign --force --sign "$1" --identifier com.wechatcli.wx "${2:-target/release/wx}"
