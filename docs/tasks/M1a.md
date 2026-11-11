# M1a：磁盘治理（去除明文缓存）与环境诊断

目标：在不改变模块结构的前提下，先让现有程序满足硬约束 D1–D5。这是用户最关心的一点（ChatMe 在 Windows 上的磁盘占用问题），优先于其他重构。workspace 拆分和 Keychain 留给 M1b。

## 1. 删除明文缓存链路（D1）

- 所有数据库访问改为 `crypto::sqlcipher` 的在线只读连接，打开后设置并校验 `query_only=ON`、`temp_store=MEMORY`（参考 `examples/m0_probe.rs`）。
- 删除 `daemon/cache.rs` 中的整库解密缓存、`.tmp`、`_mtimes.json`、WAL 手工回放发布路径；删除 `get_with_mode` 回退。`crypto::full_decrypt` 与 `crypto/wal.rs` 若只剩测试使用则一并删除。
- 上游直接走 `db.get` 的地方（contact、session、sns 预热、message_resource、media 等）全部改走在线连接。
- 在线打开失败时返回明确错误（含库相对路径和原因类别），不回退、不返回空结果（S2）。
- 连接复用：每个库一个长期只读连接（或小连接池），源库被替换（inode 变化）时重开。

## 2. 数据目录与配额（D2/D3）

- 数据目录统一为 `~/.wechatcli/`（sudo 下解析为 `SUDO_USER` 的 home），首次运行时从 `~/.wx-cli/` 迁移 `config.json` 与 `all_keys.json`，迁移成功后删除旧文件；旧 `cache/` 目录如存在直接删除。
- 白名单：`config.json`、`all_keys.json`（M1b 迁 Keychain 后移除）、`state.db*`、`logs/`、`models/`、`daemon.pid`、`daemon.sock`。新增 `disk` 模块提供白名单审计和总量统计。
- `last_check.json`、`watch_state.json`、`shard-meta.json` 暂时保留功能但移到数据目录内并纳入白名单（M3 会改用 state.db）；写入一律 temp+rename 且失败时清理 tmp。
- 日志：`logs/daemon.log` 按大小轮转，单文件 5MB，保留 3 个；日志中不得出现消息正文、密钥、wxid（加脱敏辅助函数并测试）。
- hook 临时目录 `wx-cli-hook-*`：启动时清理残留。

## 3. 诊断（doctor）

在 `wx doctor`（及 `--json`）中新增检查项，每项都给出确切的修复步骤：

- **完全磁盘访问权限**：尝试读取微信容器目录；`Operation not permitted` 时提示到“隐私与安全性 → 完全磁盘访问权限”给运行 wx 的终端授权，并说明 Claude 应用的终端面板通常没有该权限、sudo 子进程继承发起应用的权限。
- **微信签名**：区分 Hardened Runtime 与 ad-hoc；Hardened Runtime 时说明需要重签名才能取钥，并给出命令。
- **微信版本变化**：config 中记录取钥时的微信版本，与当前版本不同时提示可能需要重签名和重新取钥。
- **密钥覆盖**：按“消息/会话/联系人/语音(media)”分组列出缺失。
- `wx doctor --disk`：数据目录总大小、各白名单项大小、白名单外文件列表（非空即失败）、日志是否超配额。

同时修正 `init`/`key extract` 在数据目录不可读时的报错：区分“目录不存在”和“没有权限”，不再统一报“未能自动检测到微信数据目录”。

## 4. 测试

- 用 rusqlite（bundled-sqlcipher）在测试中生成合成 SQLCipher 4 库（raw key、4096 页、WAL 模式），表结构照 `docs/research/m0-findings.md`。夹具代码放 `src/testutil/` 或 `tests/common/`。
- 必须覆盖：
  - 有一个活跃写者连接持续写入时，只读连接能读到已提交的新行。
  - 任意查询前后，数据目录只包含白名单文件；系统临时目录下没有新增本程序文件。
  - 查询任意命令后不存在 `cache/` 目录。
  - 在线打开失败时返回错误而非空结果。
  - 日志轮转与脱敏。
  - 旧目录迁移。
- 删除上游与明文缓存相关的测试，并在报告中列出删了哪些、为什么。

## 5. 真实库验收（只读，必须执行）

全部测试通过后，用 `target/release/wx` 在真实库上执行：`doctor --json`、`doctor --disk --json`、`sessions --json -n 5`、`contacts --json -n 5`、`history <最近一个会话> --json -n 5`、`search "的" --json -n 5`（用常见字只为得到非空结果）、`new-messages --json`、`daemon stop`。

- 只记录：命令退出码、返回条数、耗时、`~/.wechatcli/` 前后的文件清单与大小。不得记录任何返回内容。可以把输出管道给 `jq length` 之类只取计数。
- 断言：`~/.wechatcli/` 只有白名单文件，`~/.wx-cli/cache` 与 `~/.wechatcli/cache` 不存在，微信数据目录的文件名与大小集合没有变化（同 m0_probe 的快照方法）。

## 交付

- `docs/reports/M1a.md`（含删除的代码/测试清单、真实库验收表、建议提交信息）。不要提交。
