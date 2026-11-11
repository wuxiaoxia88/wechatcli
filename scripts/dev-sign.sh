#!/bin/sh
set -eu
if [ "$#" -ne 1 ]; then
    echo 'Usage: scripts/dev-sign.sh <证书名>' >&2
    exit 2
fi
codesign --force --sign "$1" --identifier com.wechatcli.wx target/release/wx
