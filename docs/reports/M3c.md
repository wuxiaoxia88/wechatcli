# M3c 实现报告

## 做了什么

- 在 `wx-core::meta::shard_relevant` 集中定义公众号分片相关性，消息分页和同步复用。普通 `message_N.db` 维持原行为。
- 私聊/群聊 history、指定会话 search 跳过无关 `biz_message_N.db` 的发现警告和打开操作。公众号依据 `gh_` 前缀或现有联系人认证分类识别，保留具体分片警告和 `complete=false`。全局 search、timeline、stats、unread 保留完整性检查；timeline 候选会话筛选不收窄其全局完整性范围。
- `sync status` 保留所有 ingest 分片失败。`sync pull` 无公众号事件时过滤无关公众号分片错误，返回一条 `official_accounts_not_synced` 非阻断提示；其他错误仍使批次不完整。有公众号事件（包括普通消息分片中的公众号表）时仍保留相关错误。提示含义是 **official-account messages are not synced（公众号消息未同步）**，不是公众号同步成功。SKILL.md 已说明。
- 配置增加向后兼容的 `key_paths`，只允许数据库相对路径，校验绝对路径、父目录跳转等非法输入。Keychain bundle 写入且读回成功后更新索引；迁移走同一路径。普通用户启动会为旧配置补齐已有 Keychain 路径，索引内容无变化时不写盘。
- sudo 提取汇总按“本次匹配路径 ∪ 已有 key_paths”计算缺失，分别输出本次新增、已有、仍缺少数量；重复捕获已有路径时明确提示“本次未获得新密钥”。路径索引不当作已重新验证的密钥值，也不用于数据库解密。
- 更新 hook 提示：已打开的数据库不会触发 hook，需要在微信登录界面启动提取后再登录；没有自动重启微信。

## 如何验证

所有 cargo 命令均先设置：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

结果：fmt 通过；clippy 通过、无警告；最终 cargo test 通过（CLI 12 项、core 181 项、daemon 3 项，另有隔离子进程测试通过；真实 Keychain 测试 1 项 ignored）。

按步骤运行了 cargo test：查询/同步改动首轮发现 timeline 全局语义回归，修正后新增选项需要补齐 daemon 调用点；补齐后全套通过。密钥索引步骤全套通过；扩展回归测试时发现合成认证联系人未加入名称映射，补齐夹具后通过；之后各轮和最终全套均通过。

覆盖内容：

- 合成 SQLCipher/WAL 库：私聊/群聊 history、指定会话 search 不受公众号缺钥影响；gh_ 和认证联系人公众号查询、全局 search 保留具体分片错误；可读公众号分片参与全局合并。
- unread、timeline、stats 对不可读公众号库保持不完整。
- 同步：空批次、普通事件批次收到单条非阻断提示；公众号事件批次保持不完整；普通消息分片缺钥仍阻断完整性。
- 配置索引只含路径、保留其他配置、拒绝非法路径、避免跨账号更新；sudo 路径覆盖汇总不依赖密钥值。
- 原有同步重试、撤回、分页、空闲磁盘写入等测试持续通过。

测试未使用真实微信内容、Keychain 或真实账号数据。

## 未完成项和本机验收（Claude 执行）

真实数据库、真实登录 Keychain、sudo hook 交互：**未验证**，按约定由 Claude 在本机执行。没有重新提取 biz_message_0.db 密钥。

1. 如需构建验收二进制，执行：

   ```sh
   export CARGO_TARGET_DIR=/tmp/wechatcli-target
   cargo build --release
   mkdir -p target/release
   rm -f target/release/wx
   cp /tmp/wechatcli-target/release/wx target/release/wx
   ```

2. 普通用户运行一次现有命令，以便启动迁移补齐旧配置的 key_paths；若旧 daemon 仍运行，使用 `target/release/wx daemon stop` 后再运行查询。检查配置中只有相对数据库路径，无密钥值。
3. 用真实私聊和群聊分别运行 `target/release/wx history '<chat>' --json -n 5`，以及 `target/release/wx search '<keyword>' --in '<chat>' --json -n 5`：仅缺公众号分片时应 `meta.complete=true` 且无该分片警告。用真实公众号运行 history：应 `complete=false` 且警告指向具体公众号分片。不要把真实输出复制进报告或夹具。
4. 检查 `target/release/wx sync status --json` 保留公众号分片失败；无公众号事件的 pull 批次应有单条非阻断提示。其他真实错误可能独立导致 `complete=false`，需分辨来源。
5. 真实 sudo 提取汇总和 Keychain 写入/迁移的索引联动仍需本机交互验收；本任务不要求重新取公众号密钥或执行 sudo。后续确需捕获时，提示要求用户在登录界面启动提取，再登录，不自动操作微信。

## 已知限制 / 遗留问题

- 已知真实运行记录：微信 4.2.0 内存扫描 0 个匹配，270 个 salt-adjacent 候选。本任务只记录，未修复、未复测，不包含任何内存内容。
- key_paths 是已有路径索引，不证明密钥当前有效。sudo 无法重新校验登录 Keychain；升级后应先普通运行一次补齐旧索引，再依赖 sudo 汇总。
- Keychain 与 config.json 属于不同存储，无法跨存储原子提交。Keychain 成功而索引写入失败会返回错误；后续普通用户启动可以重建索引。
- 仓库原有 sudo 待迁移文件机制未在本任务扩展或重设计；本次新增索引不包含密钥值。
- 未修改 refs、系统设置或微信签名；未提交、未 push。

## 建议提交信息

`fix: scope official-account shard warnings and track key path coverage`

## Claude local acceptance (2026-11-12)

- fmt / clippy / test rerun, all green.
- Real database: `history` on private and group chats is `complete=true` with no warnings; official-account `history` is `complete=false` + `missing_key`; `search --in <private chat>` is `complete=true`; global `search` and `sync status` keep `missing_key`.
- `config.json` `key_paths` has 14 entries, relative paths only, no key values.
- `scripts/m1a_acceptance.py`: 0 contract failures, 0 files outside the whitelist, source directory unchanged, no leftover daemon.
