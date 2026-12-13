# M14 B/C 验收报告

## 变更

- 临时副本脚本用匿名管道交接。仅管道所在的子 shell 启用 Bash pipefail，任一端失败即退出。dry-run 已同步，复制、签名、启动与清理流程未改。
- 导出仅允许 root，Unix 下还要求 stdout 为管道，拒绝终端和普通文件重定向。导出跳过启动迁移、配置写入和旧暂存流程，stdout 只传一行带账号哈希的 JSON。普通用户从 stdin 最多接收 1 MiB，校验账号、相对路径和十六进制格式后合并写入并读回验证，更新配置路径索引。首次使用时补建配置。
- 兼容路径仍会生成临时明文文件。迁移失败保留源文件并报错。doctor 对残留项报告 ok=false，doctor --disk 在白名单内通过 meta.warnings 标记临时文件。已同步 D2 与 README，SKILL.md 未提到该文件。
- MCP 验收用 CLI 查询最多五张图片，选首个附件调用 ocr_image。仅报告数量、字数、完整性及错误码。空列表跳过，工具错误（包括缺钥）和 JSON-RPC 错误计入 failure_count。
- 未改 A 部分、refs 或版本号，未安装、提交或推送。

## 验证

以下命令在仓库根目录运行，共用同一构建目录。

```sh
export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target-m14bc"
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
python3 scripts/test_acceptance.py
python3 scripts/test_wechat_after_upgrade.py
sh scripts/test_install.sh
sh -n scripts/macos-temp-extract.sh
sh scripts/macos-temp-extract.sh --dry-run
git diff --check
```

- fmt、Clippy、release 构建和 git diff --check 通过。Rust 顶层测试汇总 284 通过，0 失败，7 忽略，不重复统计子进程重跑的单测。
- 合成测试覆盖整行交接、root 导入拒绝、1 MiB 边界、超长输入、账号不符、非法 hex、迁移失败保留及重试、残留检查和磁盘提示。临时 HOME 子进程验证成功序列化及非 root 导出拒绝均未新增文件。
- Python 验收脚本测试通过，含首图选择、无图跳过、识别内容脱敏、工具和协议错误。升级脚本 8 项通过，安装脚本测试通过。脚本语法和 dry-run 通过。将管道两端替换为合成退出码后，四种成功与失败组合均符合预期。

## 未验证与遗留问题

真实登录钥匙串、真实微信、提权端到端管道、真实 MCP 图片识别、Windows 和 Intel macOS 未验证。未执行 sudo、重签名或系统设置修改。管道导入失败不会另存明文供重试。旧路径仍存在失败后留存明文的风险，doctor 只提示，不自动删除。

## 本机验收步骤

由 Claude 在本机使用验收版本执行。先确认官方微信已退出，临时副本操作需用户明确确认。下列命令仅供本机验收，聊天参数由本机提供，不保存原始输出。

```sh
export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target-m14bc"
WX="$CARGO_TARGET_DIR/release/wx"
WX="$WX" sh scripts/macos-temp-extract.sh --run
"$WX" doctor --disk --json
"$WX" doctor --json
python3 scripts/acceptance.py "$WX" --chat "$CHAT" --group "$GROUP" --voice-message "$VOICE_MESSAGE"
```

确认未新增 pending_keys.json，分别用含图片和无图片的会话检查字数与 skipped。若发现旧文件，确认账号一致后执行 `"$WX" keychain authorize`，再复查 doctor。

建议提交信息为 `Harden macOS key handoff and exercise image OCR in MCP acceptance`。

## Claude 本机验收（2026-12-13）

- 合并 A、B/C 后：fmt、clippy 通过；`cargo test` 288 通过、0 失败；三个脚本测试通过；已签名安装。
- 修正：交接相关错误原为无类型 anyhow 错误，被 CLI 统一显示为 `internal: 查询失败`，看不出原因。改为 `invalid_argument` 类型错误并给出原因（账号不符、格式错误、需 sudo、标准输出必须是管道），文案不含密钥。
- 真实钥匙串：`wx key import --stdin` 导入现有 22 个密钥，导入前后指纹一致；错误账号、非 JSON、非 root 输出均被拒绝；`~/.wechatcli/` 无 `pending_keys.json`。`sudo … --emit-keys-stdout` 端未在真实取钥中运行（需 sudo），待下次取钥时验证。
- 真实数据验收 `scripts/acceptance.py`：CLI 25 行、MCP 12 次全部成功，`ocr_image` 首次真实调用成功，`failure_count=0`，`known_key_gaps=[]`，源文件零改动。
- 新发现（未处理）：某会话最新一条 12 秒语音 `voice_decode_failed`，同会话较早语音与其他会话 10 条语音均正常。与 M14 无关，可能是 4.2.1 新语音格式，待单独排查。
