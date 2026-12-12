# 开发约定（codex 必读）

本仓库是 `wechatcli`：macOS 上读取本机微信数据的单二进制服务（CLI + MCP）。先读 `docs/ARCHITECTURE.md`，再读分配给你的 `docs/tasks/Mx.md`。

## 硬规则

1. 遵守 `docs/ARCHITECTURE.md` 第 3 节全部硬约束（D1–D6、S1–S2）。任何实现如果需要把微信库解密成文件落盘，停下来在报告里说明，不要实现。
2. `refs/` 是只读参考源码，不要修改，不要提交。
3. 只做任务书范围内的事；发现范围外的问题写进报告的“遗留问题”，不要顺手改。
4. 真实微信数据属于隐私：不要把聊天正文、联系人姓名、wxid、密钥写进任何文档、日志、测试夹具或提交信息。调研结论只写表结构、字段类型、行数统计。
5. 不要执行 `sudo`，不要修改系统设置，不要对微信应用做重签名。需要这些步骤时，在报告里给出需要用户执行的确切命令。
6. 测试夹具用代码生成的合成 SQLCipher 库，不依赖真实数据；依赖真实数据的测试标 `#[ignore]` 并说明运行方式。

## 构建环境

- 仓库路径含空格，vendored OpenSSL 在默认 `target/` 下会构建失败。所有 cargo 命令前先 `export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"`，手动替换 `target/release/wx` 时，先复制到同目录的临时文件，校验后用 `mv -f` 原子替换。
- 沙箱内无法创建 Unix socket、访问登录钥匙串：真实库查询和真实 Keychain 验收由 Claude 在本机执行，报告里写明即可，不要绕过。
- 沙箱内无法写 `.git`：不要尝试提交，把建议的提交信息写在报告里，由 Claude 验收后提交。

## 完成标准

- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 全部通过，并在报告中贴出命令和结果摘要。
- 在 `docs/reports/Mx.md` 写报告：做了什么、如何验证、未完成项、遗留问题、需要用户操作的步骤。未验证的内容明确写“未验证”。
- 不要 push。

## M6–M10 协作约定

支持 macOS（Apple Silicon；Intel 构建与原生库兼容性需本机验证）与 Windows（x86_64；Windows 真机需在 Windows 环境验证）。
所有 crate 统一版本 0.8.0；改版本运行 cargo update --workspace。
绝不对 macOS `/Applications/WeChat.app` 执行原地重签名，保留官方微信截图与系统权限。
有公开 GitHub 仓库 `wuxiaoxia88/wechatcli`（源码公开，因此提交内容同样不得含隐私数据）；Codex 不提交、不 push，提交和推送由 Claude 在用户要求时执行。没有公开 release / npm 发布。refs/ 只读且不进入产物。
Codex 分步实现，每步 cargo test，最终 fmt/clippy/test/release 并写报告；
Claude 在本机执行安装、真实 Keychain/微信查询、MCP 与卸载验收。
手动替换 wx 时，先复制到同目录的临时文件，校验后用 mv 原子替换。禁止 sudo、系统设置修改或微信重签名；
必要命令仅写在报告中，由用户本机执行。
