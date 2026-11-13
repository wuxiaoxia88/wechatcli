# M6e：时间参数与取钥失败提示

## 实现

- 版本保持 0.7.0；未提交、未 push；未修改 refs/，未替换已安装 wx。
- CLI / MCP 共用 `parse_time_argument`。已逐项核对 history、search、timeline、stats、export、attachments、sns-feed、sns-search、sns-notifications、biz-articles 的 since/until，history 的 after/before 与 timeline 的 after。sync pull 的 after 是不透明同步游标，不是时间，保持原样。
- 接受日期、空格或 T 分隔的分钟/秒级本地时间、整数 Unix 秒。Unix 秒表示绝对时间，不重新加本地偏移；日期型 until 仍为当天 23:59:59，since/after/before 日期仍为当天 00:00:00。查询边界及排序逻辑不变。
- 明确拒绝 Z、+08:00 等时区后缀。非法日期、空字符串和有歧义/不存在的本地时间返回 invalid_argument；message 标明参数，hint 列出格式，不回显输入。MCP 不再覆盖共享解析器的提示。
- 官方 Hardened Runtime 签名在扫描前直接返回 process_access_denied：避免已知签名限制下继续扫描后才失败。hint 含用户手动重签命令和风险，以及非 root 时的 sudo 提示；ad-hoc 分支明确不要重复重签。没有执行 sudo 或重签。
- task_for_pid 失败保留安全的 Mach 返回值；完全没有读到内存时返回 process_access_denied。未改变候选搜索、匹配、解密及 LLDB hook 算法。
- 取钥专用数据库枚举不再静默吞掉权限/文件读取错误；其他查询及通用参考枚举保持原样。EPERM/EACCES 与现有容器检查返回 permission_denied，提示系统自带终端及完全磁盘访问权限。
- 更新 AGENT_GUIDE 第 3.3 / 7 节、SKILL.md、integrations.md、deploy-new-mac.md。error.json 的 code 是任意 string，没有枚举，不需变更 schema。

## A / B 根因审查

全部为静态代码分析；真实环境复现均为**推断，未验证**。

- A：若确实已输出“扫描加密密钥…”但没有 WeChat PID，当前 HEAD 的扫描器在该位置只有 PID 查找会返回错误：`pgrep -x WeChat` 失败、输出为空或不能解析为单个 PID（包括多个 PID）会统一成为 None，原 anyhow 中文错误经 Error::from_anyhow 落为 internal。此处尚未调用 task_for_pid、mach_vm_read，也尚未枚举数据库，不能仅凭现象认定为完全磁盘访问权限。现改为 process_not_found；需要本机确认 pgrep 状态及 PID 数量，不采集账号或聊天内容。
- A 的另一路权限风险：init 的 resolve_db_dir / config::check_container 在容器枚举出现 EPERM/EACCES 时抛中文 anyhow，原错误分类仅匹配英文 Permission denied，故也可能报 internal；但这些检查在“扫描加密密钥…”之前，与给定完整输出顺序不符。现在返回带终端/FDA 指引的 permission_denied。扫描中的文件枚举原来静默吞错，现在有独立诊断。
- B：打印数据库数量之后，root 分支下一步是 obtain_task_port -> task_for_pid；其失败原为中文 anyhow，最终被映射为 internal。与官方 Hardened Runtime 被拒绝、ad-hoc 后恢复一致。没有 Mach 返回码实测，不能确定具体 kr 值。mach_vm_read 在成功拿到 task port 后才执行；按给出的输出，更可能尚未到该步。现在签名预检先明确报错。

## 错误码

| code | 使用位置 |
|---|---|
| invalid_argument（已有） | 所有时间参数解析失败 |
| permission_denied（已有） | EPERM/EACCES、容器/数据库文件访问权限不足 |
| process_access_denied（新增） | Hardened Runtime 预检、task_for_pid 失败、内存总读取为零 |
| process_not_found（新增） | 无法获得唯一 WeChat PID |
| encrypted_database_not_found（新增） | 枚举成功但没有加密数据库 |
| database_scan_failed（新增） | 取钥枚举/读取失败且不是权限错误 |

错误响应不含密钥、账号标识、聊天内容或原始文件路径。库枚举错误仅用 `<账号目录>`。重签提示中的应用路径固定为 /Applications/WeChat.app。

## 验证

每次构建/测试前使用：

```sh
source ~/.cargo/env
export CARGO_TARGET_DIR=/tmp/wechatcli-target
```

- 分步 cargo test：第一轮遇到既有 mcp_no_followup::status_without_followup_input 清理目录竞争（DirectoryNotEmpty）；未修改范围外测试，第二轮完整通过。补测编译时发现未引入 tempfile，改用标准库生成临时合成目录后通过。
- `cargo fmt --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过。
- `cargo test`：通过。CLI 单测 24，MCP 无后续输入测试 2，其他 CLI 集成测试 4 + 1，core 单测 198 通过 / 4 ignored，语音集成 1，daemon 3；另有子进程隔离单测成功。真实进程新增测试默认 ignored。
- `cargo build --release --locked`：通过，release 优化构建完成（43.25 秒），产物位于 `/tmp/wechatcli-target/release/wx`。
- 合成测试覆盖全部时间格式、非法输入、日期 until 的 23:59:59、CLI/MCP 错误一致性、EPERM/EACCES 映射与隐私清洗、签名解析及不同签名/root 对 hint 的影响、合成数据库头枚举及缺失路径分类。

## 未完成项、未验证项与本机操作

实现已完成；真实 Keychain、微信查询、sudo、签名及 A/B 双机复现未验证，由 Claude 在本机执行。本轮未读取真实微信数据库或钥匙串，未修改系统设置。

仅由用户本机执行的命令（按需，报告中不自动运行）：

```sh
# 在系统自带终端并确认完全磁盘访问权限后：
sudo wx key extract
# 官方 Hardened Runtime 提示需要处理签名时：
# 风险：改变微信签名及已有授权，更新后可能需要重新操作。
sudo codesign --force --deep --sign - /Applications/WeChat.app
# 重启微信后再次提取。

# 只检查真实进程 task port，不枚举微信数据库：
source ~/.cargo/env
export CARGO_TARGET_DIR=/tmp/wechatcli-target
sudo -E "$HOME/.cargo/bin/cargo" test -p wx-core scanner::macos::tests::real_process_access -- --ignored --exact
```

真实时间查询由 Claude 用本机现有会话分别验证所有格式、until 日期边界以及非法输入；不要把结果正文/账号写进报告。

## 遗留问题

- PID 查找仍不支持多个同名进程自动选择；本任务仅分类，不改变选择算法。A 需要在原终端核对该情况与实际执行版本。
- 既有 MCP 测试目录清理存在偶发竞争，复跑通过，未在本任务修改。
- LLDB hook 的临时密钥交接、通用 collect_db_salts 吞错等既有机制未扩大改造范围。
- Intel macOS 与真实权限流程未验证。

建议提交信息：`fix: unify time parsing and clarify macOS key extraction errors`

## Claude 本机验收（2026-11-13）

- 复跑 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`、`scripts/test_acceptance.py`：全部通过。
- 使用 Apple Development 证书签名安装后，钥匙串读取未弹框，证书方案对本次改动同样有效。
- 真实数据（CLI）：`history --since` 的 6 种合法格式（日期、空格或 T 分隔的分钟/秒级时间、Unix 秒）全部正常返回；`2026-13-01`、`abc`、`…Z`、`…+08:00` 均返回 `invalid_argument`，并带 hint。search、timeline、stats、sns-feed、biz-articles 的 T 格式与 Unix 秒正常；日期型 `--until` 与显式 `23:59:59` 的结果条数一致。
- 真实数据（MCP）：`get_messages` 的 T 格式、Unix 秒、分钟级时间正常；非法日期返回 `isError=true` 和 `invalid_argument`，与 CLI 一致。
- `scripts/acceptance.py` 端到端：failure_count 0，exit 0。源目录无变化，白名单外文件为 0。
- 未在真实环境复现：取钥失败的 A（IDE 面板 + sudo）与 B（官方 Hardened Runtime）两种情况。B 需要让微信临时恢复官方签名，A 需要用户在 IDE 面板中执行 sudo，这两项留给用户在下次自然遇到时确认。错误映射已有合成测试覆盖。
