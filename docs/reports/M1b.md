# M1b 实施报告

日期：2026-11-11。

状态：实现已落地，**尚未满足最终验收标准**。workspace 搬移后的正式测试通过；新增原生 Keychain 依赖无法下载，最终正式 test / clippy 被依赖解析阻塞。下文的临时副本验证不能替代正式验收。没有提交或 push，没有修改 refs/，没有执行 sudo、系统设置变更或应用重签名。

## 做了什么

### 1. Cargo workspace

- 根 Cargo.toml 改为 workspace，保留 release profile。
- wx-core：config、scanner、crypto、attachment、disk，以及整体搬移的 query、cache、meta、shard_meta。查询模块没有按业务进一步拆分。
- wx-daemon：daemon 入口、IPC 协议和 socket server；以库形式供单一 wx 二进制调用。
- wx-cli：CLI、main，二进制仍叫 wx，通过依赖调用 wx-core / wx-daemon。
- wx-core 不依赖 clap 或 IPC，直接启用的 Tokio features 仅为 rt-multi-thread、sync、fs、macros，不启用 net、io-util 或 signal。
- 两个验收示例迁至 crates/wx-core/examples/，调用库中的 SQLCipher 和 Keychain API。常规读取不再读取密钥 JSON。根目录下原有 cargo 示例命令仍可按唯一示例名定位，也可明确指定 -p wx-core。

### 2. Keychain

- 新增 wx-core::keystore::KeyStore trait 和 macOS security-framework 适配器；generic password 的 service 固定为 wechatcli，account 为账号目录 SHA-256 / 数据库相对路径。没有将明文账号标识写入 Keychain account。
- 另一个账号 hash / __index__ 的 generic-password 条目只保存相对库路径列表，用于列举，不在磁盘增加索引文件。写入会合并原有路径，拒绝非法路径及保留索引名。
- daemon 启动、配置重载、key list、key set、媒体读取和示例均从 Keychain 读取；不存在明文文件读取回退。key set 直接写 Keychain。非 show-secrets 的 key list 不再输出密钥前缀，显式 --show-secrets 才返回密钥。
- sudo 取钥完成后沿用降权流程，以调用用户身份写 pending_keys.json，权限收紧为 0600，并提示“下一次普通运行会把密钥移入钥匙串”。待迁移文件附带账号 hash，拒绝跨账号导入。
- 每次普通 wx 启动，在命令分发前迁移旧 keys_file / all_keys.json，再迁移 pending_keys.json，新提取的密钥优先。所有密钥及索引均须写入并读回相同字节后才删除源文件。写入失败、读回不一致或账号不匹配均保留源文件、返回错误。
- all_keys.json 从磁盘审计白名单移除；pending_keys.json 是任务书明确允许的临时交接文件。旧 all_keys.json 若仍被审计发现即失败。
- 真实 Keychain 测试标记 #[ignore]；普通测试使用内存实现。

原生接口依据：[security-framework generic password API](https://docs.rs/security-framework/latest/security_framework/passwords/index.html)。原生适配器本轮未编译、未实测，不能据接口文档认定验收通过。

### 3. M1a 遗留

- event! 在格式化前处理动态参数：保留静态事件描述，数值计数、布尔值及数值耗时可读；动态字符串、错误对象、路径、标识、正文和密钥默认脱敏。错误详情可能携带隐私，因此保守脱敏，事件位置与静态错误阶段仍保留。
- 取钥配置继续保存 CFBundleShortVersionString。doctor 在版本未记录时显示“未记录，下次取钥时写入”，不计失败；记录相同版本通过，不同或当前无法读取时失败，保留重签名和重新取钥命令。
- 会话解析先精确匹配 username，再匹配备注或昵称；同时保留昵称与备注供匹配。精确名称或后续模糊匹配出现多个候选时返回 ambiguous_chat，不再排序取第一个。
- 歧义错误列出 display_name、type、last_message_time、username 并要求使用 username 重试；最后消息时间从只读 session 库读取，无法取得时为 null。
- 所有已有解析调用点传播歧义错误，search 在 FTS 前先检查聊天条件，避免错误上下文遮住 ambiguous_chat；voice-export 的聊天条件也使用同一解析器。
- scripts/m1a_acceptance.py 保留原有查询数量、退出码、源目录与缓存断言，仅将密钥文件白名单替换为 pending_keys.json。

## 分步验证

所有 cargo 命令执行前均设置：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
```

| 步骤 | 命令 | 结果 |
| --- | --- | --- |
| workspace 搬移与可见性调整 | cargo test | 通过：wx-cli 5、wx-core 139、wx-daemon 2，共 146 个，与 M1a 一致 |
| Keychain 接入后 | cargo test | 失败于依赖下载，尚未开始编译；代理不可达 |
| 日志、版本和歧义解析修正后 | cargo test | 同样被依赖下载阻塞 |
| 排查本地缓存 | cargo test --offline | security-framework 未缓存，退出 101 |
| 最终格式 | cargo fmt --check | 通过，退出 0 |
| 最终正式静态检查 | CARGO_NET_OFFLINE=true cargo clippy --all-targets -- -D warnings | 退出 101，缺少 security-framework，未验证通过 |
| 最终正式测试 | CARGO_NET_OFFLINE=true cargo test | 退出 101，同上，未验证通过 |
| 补充检查 | git diff --check；Python ast.parse 验收脚本 | 通过 |

正常联网模式首先遇到现有代理不可达；仅在该次子进程中不使用代理重试 cargo fetch 后，仍因 crates.io 域名无法解析而失败。没有修改代理或网络设置。Cargo.lock 已反映第一步 workspace 拆分，**尚未完成包含 security-framework 的最终依赖解析**，联网后须由 Cargo 更新并审查。

### 临时副本验证（不作为正式通过依据）

为检查其余代码，在 /tmp/m1b-validation 复制 Cargo.toml、Cargo.lock 和 crates/。仅在副本中移除 security-framework 依赖，将 macOS Keychain 适配器及真实 Keychain 测试的 cfg 改为禁用，启用原有“需要 macOS Keychain”的错误适配器。主仓库没有这种替换，也没有加入运行时绕过机制。

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo test --offline --manifest-path /tmp/m1b-validation/Cargo.toml
cargo clippy --offline --manifest-path /tmp/m1b-validation/Cargo.toml --all-targets -- -D warnings
```

最终副本结果：154 passed、0 failed；clippy 退出 0。包含示例的 all-targets 检查通过。原生适配器及真实 Keychain 测试不在此结果内。

测试总数由 146 增至 154，保留原测试，并新增 8 个：Keychain 内存读写/合并/账号隔离、迁移失败保留与重试、pending 权限与账号绑定、非法条目和缺失密钥、日志脱敏、未记录/变化版本、匹配优先级、歧义错误候选与合成 SQLCipher 会话时间。正式 macOS 测试另有 1 个真实 Keychain 测试应为 ignored。

中间副本检查发现并修复了 JSON 类型推断、跨 crate 类型推断以及旧白名单测试预期。每轮相关修正后再次运行 cargo test；最终副本中全部通过。旧白名单测试现在明确断言 all_keys.json 被审计拒绝，而不是删除该测试。

## 未完成项与遗留问题

1. **未验证**：新增 security-framework 的实际编译、最终 Cargo.lock、正式 cargo clippy 和 cargo test。依赖不在缓存且沙箱无法联网，不能声称三项全绿。
2. **未验证**：真实登录 Keychain 的写入、读回、迁移删除，以及 sudo 取钥文件实际 owner。内存实现和合成文件测试通过；没有运行真实 Keychain，也没有执行 sudo。
3. **未验证**：本机真实库查询与 M0/M1a 基线一致。本沙箱不能创建 Unix socket，查询验收预期失败，这是用户说明的已知限制；本轮没有运行旧 release 二进制冒充新实现，也没有尝试绕过该限制。新增依赖同时阻止了本轮 release 构建，因此未运行真实验收脚本。
4. 架构 D2 的其他 M1a 临时白名单项仍保留；此次只按任务书移除 all_keys.json，不扩展到其他治理任务。已有查询中的其他吞错路径仍留待 M2；此次处理范围是按名字解析的歧义。
5. sudo 无法读取用户 Keychain，增量扫描时只能从尚未迁移文件获得已知密钥。迁移写入 Keychain 会合并路径，不会因本次扫描不全删除之前存储的其他密钥。

## 需要用户/验收者操作

在可联网、允许 Unix socket 且能访问登录钥匙串的普通 macOS 终端执行。此处命令尚未执行，不要将真实查询输出或 show-secrets 输出复制进报告。

```sh
cd '/Users/fanyunfei/Projects/AI  AGENT/wechatcli'
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo fetch
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo test -p wx-core real_keychain -- --ignored
cargo build --release -p wx-cli
cargo build -p wx-core --example m0_probe --example m1a_recent_history
mkdir -p target/release
cp /tmp/wechatcli-target/release/wx target/release/wx
```

审查 Cargo.lock 的新增原生依赖。随后普通用户运行以下命令触发迁移并审计，确认原密钥文件已删除；失败时源文件应保留。

```sh
target/release/wx key list --json
target/release/wx doctor --disk --json
python3 -I scripts/m1a_acceptance.py
```

若要验证新的 sudo 交接流程，需要用户自行执行以下命令；随后立即以普通用户运行 key list 触发迁移。等待期间按提示打开相关聊天。本轮未执行这些命令。

```sh
sudo target/release/wx key extract --hook-seconds 90
target/release/wx key list --json
```

真实同名验收：在本机确认有同名候选后，history 按显示名应返回 ambiguous_chat 和候选；使用其中的 username 应查询成功。不要将候选标识、名称或查询正文写入报告。

建议提交信息（通过上述验收后，由 Claude 提交）：

```text
refactor: split workspace, migrate keys to Keychain and reject ambiguous chats
```

## Claude 验收（2026-11-11）

本机联网复跑：`cargo fetch` 新增 core-foundation / security-framework(-sys)；fmt、clippy 通过；`cargo test` 154 passed + 1 ignored；`real_keychain`（合成条目，测试后删除）通过。release 构建后普通用户运行 `wx key list` 完成迁移：14 个密钥进入钥匙串，`all_keys.json` 已删除。`scripts/m1a_acceptance.py` 8 条命令全部退出 0，白名单外文件 0、cache 0、源目录变化 0。同名联系人返回 `ambiguous_chat` 与 2 个候选。日志可读且不含 wxid、密钥。结论：**M1b 通过**。

发现并转入后续：
- 用 `cp` 覆盖已运行过的二进制会导致 macOS 以 SIGKILL（退出码 137）终止进程，须先 `rm` 再 `cp`。已写入 AGENTS.md。
- `--json` 模式下错误仍以 `错误: ambiguous_chat: [...]` 文本写到 stderr，Agent 难以解析。M2 统一为结构化 JSON 错误。
