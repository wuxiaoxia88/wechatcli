# M1b：workspace 拆分、Keychain 与 M1a 遗留

前置：M1a 已提交（`6ed7744`）。本任务不改变对外命令行为，除非下文明确要求。

## 1. 拆分 Cargo workspace

按 `docs/ARCHITECTURE.md` 第 4 节拆为 `crates/wx-core`（库）、`crates/wx-daemon`、`crates/wx-cli`（二进制仍叫 `wx`）。

- 这一步只做搬移和可见性调整，不改业务逻辑；`daemon/query.rs` 先整体搬入 `wx-core::query`，拆成更小模块是 M2 的工作。
- `wx-core` 不得依赖 clap、IPC、tokio 的 server 部分。
- `examples/m0_probe.rs`、`examples/m1a_recent_history.rs` 迁到合适的 crate 下并保持可用。
- 所有现有测试迁移后仍需通过；数量变化要在报告中解释。

## 2. 密钥存入 macOS Keychain（S1）

- 使用 `security-framework` crate，generic password，service 固定为 `wechatcli`，account 为 `<账号目录 hash>/<db 相对路径>`（不要用明文 wxid）。
- 取钥在 `sudo` 下运行，root 无法写入用户的登录钥匙串。处理方式：sudo 下仍写 `~/.wechatcli/pending_keys.json`（0600，owner 为 SUDO_USER）；之后任何非 root 的 `wx` 调用若发现该文件，就把密钥导入 Keychain、校验可读回、再删除文件。`init` 结束时提示用户“下一次普通运行会把密钥移入钥匙串”。
- 读取密钥时只从 Keychain 读；若 Keychain 中没有而存在旧 `all_keys.json`，执行同样的迁移后删除。迁移完成后 `all_keys.json` 从白名单移除，`doctor --disk` 若发现它即报失败。
- `wx key list --show-secrets` 从 Keychain 读取；`wx key set` 直接写 Keychain。
- 测试：Keychain 访问抽象成 trait，单测用内存实现；真实 Keychain 的集成测试标 `#[ignore]`。

## 3. M1a 遗留修正

- **日志**：现在只有 `文件:行号 [redacted]`，排障不可用。改为保留静态事件描述（如“daemon 预热完成，3 个消息分片，耗时 120ms”），只对动态值中可能含隐私的部分（正文、wxid、路径中的账号目录、密钥）脱敏。为脱敏函数补测试。
- **doctor 版本检查**：取钥时把微信版本（`CFBundleShortVersionString`）记入 config。未记录时显示“未记录，下次取钥时写入”，不计为失败；已记录且不同才失败，并给出重签名和重新取钥命令。
- **按名字解析会话不得静默选错**（S2）：真机发现两个联系人显示名相同时，`history <名字>` 直接返回了其中一个。所有接受 `<chat>` 的命令：先精确匹配 username，再匹配备注/昵称；若显示名命中多个，返回错误 `ambiguous_chat`，列出候选（显示名、类型、最后消息时间、username），要求用 username 重试。补测试。

## 4. 验收

- fmt / clippy / test 全绿。
- 本机真实库验收复用 `scripts/m1a_acceptance.py`（如有路径变化同步更新），断言不变。Keychain 迁移需要非沙箱环境，若沙箱阻止就在报告中写明，由 Claude 验收时执行。

## 交付

`docs/reports/M1b.md`，含建议提交信息。不要提交。
