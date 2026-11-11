# M2b：钥匙串授权不得阻塞、daemon 单实例

前置：M2 已提交但真实库验收未通过。本机复现（2026-11-12）：

- 重新编译后 `wx` 的 ad-hoc 签名变化，读取钥匙串条目时 macOS 弹出授权对话框。
- 后台 daemon（setsid、无界面）在“DB_DIR”日志之后卡在读钥匙串，永不返回；前台 `wx key list` 同样卡住。
- 每个数据库一个钥匙串条目（14 个 + 索引），意味着每次重编译要点 15 次授权。
- 每个前台命令等 15 秒后报 `daemon_unavailable`，但不处理已在启动中的 daemon，结果累积了 7 个卡住的 daemon 进程。

## 1. 每账号单条目

- 改为每个账号一个 generic password：service `wechatcli`，account `<账号目录 hash>`，值为 JSON `{ "version": 1, "wechat_version": ..., "keys": { "<rel_path>": "<hex>" } }`。
- 首次运行时从 M1b 的逐库条目迁移：读全部旧条目 → 写新条目 → 读回校验 → 删除旧条目与 `__index__`。迁移本身会触发多次授权，只做一次；在迁移前于终端打印提示“即将迁移，可能出现多次钥匙串授权，请选择‘始终允许’”。
- 合并写入语义保持：新取的密钥覆盖同路径旧值，其他路径保留。

## 2. 非交互进程不得弹框

- daemon 与任何 stdin/stdout 都不是 TTY 的进程，在访问钥匙串前调用 `SecKeychainSetUserInteractionAllowed(false)`（security-framework 或 security-framework-sys 中对应 API），使需要授权时立即返回 `errSecInteractionNotAllowed`。
- 映射为错误码 `keychain_auth_required`，hint：`在终端运行 wx keychain authorize，并在弹框中选择“始终允许”`。daemon 启动失败要把这个错误通过 IPC 或启动握手传给前台命令，前台以结构化错误输出，**不能**表现为 15 秒超时后的 `daemon_unavailable`。
- 新命令 `wx keychain authorize`：前台、允许交互地读取一次本账号条目，成功后打印“已授权”，并说明“程序重新编译或升级后可能需要再次授权”。
- `wx doctor` 新增“钥匙串访问”检查：以非交互方式尝试读取，区分 ok / 需要授权 / 条目不存在。
- 读钥匙串的所有调用设置总超时保护（例如在独立线程中执行，10 秒未返回即报错），作为最后防线。

## 3. daemon 单实例与启动握手

- 用 `~/.wechatcli/daemon.lock`（加入白名单）上的 `flock` 保证同一时刻只有一个 daemon；第二个实例拿不到锁立即退出。
- 前台 transport：已有 daemon 在启动中时等待其 socket 就绪（上限 15 秒），不要重复 spawn；启动失败时从启动握手（例如 daemon 写入 `daemon.status` 小文件或通过管道回传，自行选择，并纳入白名单）读取失败原因并以对应错误码输出。
- 测试：并发启动 5 个前台命令只产生 1 个 daemon；daemon 初始化失败时前台在 2 秒内拿到具体错误码。

## 4. 开发期签名（文档即可）

在 `docs/dev-signing.md` 说明：ad-hoc 签名每次编译都会变，钥匙串授权随之失效；可选地由用户在“钥匙串访问”中创建一个自签名“代码签名”证书，然后用 `scripts/dev-sign.sh <证书名>` 对 `target/release/wx` 签名，使授权跨编译保持。脚本只调用 `codesign --force --sign "<证书名>" --identifier com.wechatcli.wx`，不创建证书、不修改系统设置。

## 验收

- fmt / clippy / test 全绿。
- 真实钥匙串与真实库验收由 Claude 在本机执行：迁移到单条目、`keychain authorize` 一次授权、`scripts/m1a_acceptance.py` 全部通过、重编译后 daemon 立即返回 `keychain_auth_required` 而非挂起、无残留 daemon。

## 交付

`docs/reports/M2b.md`，含建议提交信息。不要提交。
