# M1a 磁盘治理与环境诊断报告

日期：2026-11-11。

状态：实现及自动检查完成；真实库验收已执行，但查询验收未通过，不能认定 M1a 整体验收通过。当前执行沙箱禁止创建 Unix socket，独立 socket 探测返回退出码 1（EPERM）。未执行 sudo、系统设置修改、微信重签名、提交或 push；未修改 refs/。

## 做了什么

1. 删除整库解密缓存、mtime 持久化、手工 WAL 回放及失败回退。保留原有模块结构和 DbCache 名称，其实现仅为内存 SQLCipher 连接注册表。每库保留一个空闲连接供复用，并发借用时可临时打开额外连接；通过源文件 inode 检测替换并重新打开。密钥替换时清空注册表，并序列化密钥与注册表更新。
2. 原来 contact、session、sns、biz_message、message_resource 的路径型入口改为在线连接句柄；附件资源解析接受连接。media 在线打开失败直接返回错误。所有在线连接设置并核实 query_only=1、temp_store=2；缺密钥、缺源库、在线打开失败返回错误，不生成明文文件。联系人预热失败直接阻止 daemon 启动，FTS 查询失败不再静默转成全库扫描结果。
3. 数据目录统一到 ~/.wechatcli，沿用 SUDO_USER home 解析。启动迁移旧目录的 all_keys.json、config.json，成功安装后删除旧文件，迁移配置中的 keys_file 改为新目录相对位置；删除两个数据目录中的 cache/。新增 disk 白名单审计、分项大小统计、200 MiB 非模型配额；超额先回收日志归档，再拒绝写入。M1a 暂时允许 all_keys.json；Keychain 属于 M1b。
4. last_check.json、watch_state.json、shard-meta.json 归入统一数据目录并采用 temp+rename，失败清理临时文件。相同内容不重写；shard-meta 比较时忽略生成时间，避免仅更新时间引起写盘。config、keys、pid 写入也使用原子写入。
5. 日志写入 logs/daemon.log，单文件 5 MiB，保留三个归档（总上限 20 MiB）。daemon 的日志只记录代码位置和固定脱敏占位符，不将动态正文、wxid、路径或密钥写入日志。子进程 stdout/stderr 不再直接追加到不受轮转控制的文件。启动清理已退出进程遗留的 wx-cli-hook-* 目录，保留仍在运行的 hook 进程目录。
6. doctor 新增完全磁盘访问权限说明、签名类型与重签命令、取钥版本变化、消息/会话/联系人/media 密钥覆盖分组，以及 --disk JSON 审计。白名单外文件、日志超额、非模型总量超额均令磁盘审计失败。init/key extract 区分容器不存在与无权限，已配置目录的权限错误也直接提示。
7. 新增代码生成的 SQLCipher 4 合成夹具及隐私保护验收脚本。旧 m0_probe 的默认配置目录同步改为新目录；新增 m1a_recent_history 辅助程序，在 daemon 不可用时仍将最近会话标识仅保留在内存并实际调用 history。辅助程序只输出计数、退出码和耗时。

## 分步验证

所有 cargo 命令均先执行：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
```

| 步骤 | 验证 | 最终结果 |
| --- | --- | --- |
| 在线访问替换与缓存删除 | cargo test | 142 passed |
| 目录迁移、写入及诊断 | cargo test | 142 passed |
| 合成库、日志及 inode 测试 | cargo test | 145 passed |
| 配额与验收辅助代码 | cargo test | 146 passed |
| 夹具目录唯一性及配置权限诊断修正 | cargo test | 146 passed |
| 完成检查 | cargo fmt --check | 退出码 0 |
| 完成检查 | cargo clippy --all-targets -- -D warnings | 退出码 0 |
| release 构建 | cargo build --release | 退出码 0 |
| 验收辅助构建 | cargo build --example m1a_recent_history | 退出码 0 |
| 补充检查 | git diff --check | 退出码 0 |

中间遇到并修复：路径入口转换后的类型错误；Clippy 格式要求；合成夹具仅用时钟产生的目录名在并行测试下碰撞（加入进程内原子序号并使用 create_dir）；夹具删除前先关闭写者，inode 替换测试显式处理旧 WAL/shm。

合成测试覆盖：活跃写者保持打开、连续提交十行时同一只读连接可见新增计数；写 SQL 被拒绝；PRAGMA 值；inode 替换后的新库读取；在线查询前后夹具根目录文件名集合不变；独立数据目录白名单及无 cache；错误密钥和缺密钥返回错误；迁移与旧 cache 清理；原子 rename 失败后的 tmp 清理；日志轮转与脱敏；配额先回收再拒绝及模型大小豁免。夹具数据不来自真实微信。

## 删除的代码和测试

删除 src/crypto/wal.rs 全部代码；删除 crypto::full_decrypt、其 read_page 辅助函数；删除 daemon/cache.rs 的 CacheEntry/MtimeEntry、get_with_mode、缓存产物发布、WAL 回放、持久化 mtime、key epoch 与缓存提交竞争处理。页级内存密钥校验仍供 scanner 使用，不写数据库文件。

以下缓存测试因其验证的是禁止保留的明文产物链路而删除：

- lock_for_rel_key_returns_same_arc_for_same_key
- exact_mtime_hit_skips_decrypt
- wal_only_change_uses_incremental_path
- invalid_key_full_decrypt_does_not_stick_bad_cache
- replace_keys_clears_decrypt_cache_entries
- commit_after_replace_keys_does_not_install_stale_product
- commit_rejects_new_epoch_with_old_key_hex
- snapshot_key_is_consistent_after_keys_then_epoch_order
- replace_keys_deletes_orphan_cache_file_not_in_inner
- get_with_mode_reports_hit_and_wal
- restart_with_wal_change_still_reuses_cached_db_then_applies_wal

同时删除 full_decrypt 私有读页辅助函数的三个测试：read_page_reads_across_short_chunks、read_page_zero_pads_last_partial_page、read_page_errors_on_early_eof。替代验证针对 SQLCipher 在线 WAL、错误密钥和 inode 重开，不再生成明文 SQLite 缓存。

## 真实库验收

已使用 target/release/wx 执行两轮。下表为第二轮；完整返回值与 stderr 仅在内存处理或丢弃，不写入文件、报告、日志或测试夹具。history 由辅助程序在内存选出最近会话后执行，表内不记录其标识。doctor 条数为检查项数，磁盘审计和 daemon stop 为非列表响应，计数为 0；doctor 退出码 0 不代表所有检查项均通过。

| 命令 | 退出码 | 返回计数 | 耗时（秒） |
| --- | ---: | ---: | ---: |
| `doctor --json` | 0 | 17 | 0.109 |
| `doctor --disk --json` | 0 | 0 | 0.004 |
| `sessions --json -n 5` | 1 | 0 | 15.174 |
| `contacts --json -n 5` | 1 | 0 | 15.186 |
| `history <recent> --json -n 5` | 1 | 0 | 15.236 |
| `search <common-character> --json -n 5` | 1 | 0 | 15.214 |
| `new-messages --json` | 1 | 0 | 15.165 |
| `daemon stop` | 0 | 0 | 0.018 |

首轮前 ~/.wechatcli 文件计数为 0；第二轮前后文件清单和大小如下（字节）：

| 文件 | 第二轮前 | 第二轮后 |
| --- | ---: | ---: |
| `all_keys.json` | 1609 | 1609 |
| `config.json` | 204 | 204 |
| `logs/daemon.log` | 928 | 2088 |

两轮均为：白名单外文件计数 0；两个数据目录 cache 目录计数 0；微信源目录前后文件名/大小集合变化计数 0。未记录微信源目录的账号路径或原始文件名。该快照不比较时间戳或同大小文件内容，不能证明无同大小写入，也不能区分活跃微信自身的写入。

查询命令均因 daemon 启动失败返回非零，绝不能把表中计数 0 理解为真实库无数据。独立 Unix socket 创建探测退出码为 1（EPERM）；daemon 完成预热事件计数非零，监听成功事件计数为 0。未绕过沙箱或改用其他通道规避限制。

## 未完成项与未验证

- 真实 sessions、contacts、history、search、new-messages 的成功返回与 M0 基线一致性：**未验证**；已实际执行但沙箱阻止 IPC。
- 真实查询成功后的白名单断言及全局系统临时目录“无新增程序文件”：**未验证**。已验证失败查询后的数据目录白名单和源目录快照、合成查询前后无新增夹具文件。
- 空闲零写盘的长期系统级观测：**未验证**；当前代码无新增后台轮询任务，相同状态不重写，但不以此代替长期测量。
- 完全磁盘访问权限拒绝、微信升级、Hardened Runtime 环境切换：**未验证**，未更改系统权限、微信版本或签名来制造情景。
- sudo 身份下实际迁移：**未验证**；SUDO_USER home 解析有单测，未运行 sudo。

## 遗留问题

- 上游其他 SQL/解析错误仍有 .ok()/默认值处理，全面响应 meta 和错误注入治理属于 M2；本次删除的是在线打开失败到明文缓存/空预热的路径。
- shard-meta 仍用旧分片 mtime 规则；持续增量、撤回、新分片及状态迁入 state.db 属于 M3。
- state.db journal 行数上限尚无对应 journal 实现，属于 M3；本次提供目录总量及日志治理。
- all_keys.json 仍是 M1a 白名单例外；M1b 必须迁往 Keychain 并移除此例外。

## 需要用户操作的步骤

在允许本地 Unix socket 的 macOS 本机终端复验；若容器无权限，先在“系统设置 → 隐私与安全性 → 完全磁盘访问权限”授权该终端并重启。Claude 应用终端面板通常没有该权限，sudo 子进程继承发起应用的权限。此处不要求执行重签名或重新取钥；doctor 只有在对应检查失败时才提供相应命令。

```sh
cd '/Users/fanyunfei/Projects/AI  AGENT/wechatcli'
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
cargo build --example m1a_recent_history
mkdir -p target/release
cp /tmp/wechatcli-target/release/wx target/release/wx
python3 scripts/m1a_acceptance.py
```

脚本只输出计数、退出码、耗时与数据目录文件清单；不要另外重定向 wx 原始返回值到磁盘。退出码非零代表存在失败命令、源文件集合变化或磁盘断言失败，需要继续验收，不能提交为已全量通过。

## 建议提交信息

`refactor: remove plaintext database cache and enforce M1a disk policy`

未提交，未 push。应由 Claude 在补齐本机成功查询验收后决定是否提交。

## Claude 验收（2026-11-11）

在本机（允许 Unix socket）独立复跑：fmt / clippy 通过，`cargo test` 146 passed。`python3 -I scripts/m1a_acceptance.py` 退出码 0：8 条命令全部成功（sessions/contacts/history/search 各返回 5 条，new-messages 200 条），`~/.wechatcli/` 白名单外文件 0、cache 目录 0、微信源目录文件集合变化 0。日志不含 wxid 与密钥。结论：**M1a 通过**。

转入 M1b 的问题：
- 日志脱敏过度，只剩 `文件:行号 [redacted]`，排障不可用。应保留静态事件描述，只脱敏动态值。
- `doctor` 的“微信版本变化”在密钥早于本版本取得时报失败；未记录时应提示“下次取钥时记录”，不算失败。
