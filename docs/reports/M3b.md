# M3b：同步空间治理与撤回回放

## 实现

1. state schema v2 新增 `account(id, hash)` 和 `src_table(id, account_id, shard, tbl)` 字典；journal、tail、table_hw 只存整数 `src_table_id`。event 使用 0（message）/1（revoked），对外仍输出字符串。
2. journal 保留 `seq,event,src_table_id,local_id,create_time`，删除 server_id、sort_seq、ingested_at。pull 本来就按稳定键实时读取 Message，server_id/sort_seq 由源行返回；ingest 的全局排序仍在内存中使用原始 sort_seq，再分配 seq。源行缺失时保留事件键并明确报告 message_missing，不伪造元数据。
3. 仅保留 journal 的整数 seq 主键及撤回行的 `(src_table_id,local_id) WHERE event=1` 部分索引。账号/来源唯一索引服务于字典定位；三个 read view 只做连接，不存重复数据。consumer、accounts 等低行数控制表保持原有结构。
4. v1→v2 在同一事务中复制数据、保留 seq、sqlite_sequence 历史最大值、epoch、consumer、head/floor、高水位及 tail；更新 user_version/meta 后提交，再 VACUUM 回收旧页并 TRUNCATE checkpoint。已有 v2 打开时不重复迁移或 VACUUM。迁移失败传播错误，不静默忽略。
5. 首次基线、显式 baseline/backfill、大事务（累计修改至少 5000 行）或写入后 WAL 达 1 MiB 时立即 TRUNCATE checkpoint，保留原每 1000 次写事务 checkpoint。SIGTERM/SIGINT 正常退出以及 serve 返回路径也 checkpoint；busy 状态明确视为失败。空闲 poll 不 checkpoint、不写入。异常终止不承诺退出 checkpoint，由 WAL 恢复事务。
6. 系统类型 10000/10002（包括 kind=revoked）不因空发送人产生 sender_unknown；普通消息仍产生该诊断。同步事件新增布尔 revoked：撤回事件、实时源行 kind=revoked，或 journal 中存在同键撤回事件均为 true，跨分页也可识别。更新 sync-pull、new-messages、watch schema 快照及 SKILL.md。

## 空间复测与默认配额

复用 M3 方法：普通 SQLite、10000 条合成消息、64 字符账号 hash、标准长度分片/表名、64 位 server_id、时间/排序整数。计算写入前后 `page_count × page_size` 差值；每轮先 VACUUM，包含本版本索引和新分配字典页。所有内容均合成，不读取真实数据。

| schema | 10000 行增量 | 字节/行 | 500000 行线性估算 |
|---|---:|---:|---:|
| v1 | 2580480 B | 258.048 | 约 123.05 MiB |
| v2 | 176128 B | 17.6128 | 约 8.40 MiB |

低于 ≤60 B/行目标。保留默认 journal_limit=500000：即便按验收上界 60 B/行，约 28.61 MiB，仍在 journal 约 30 MB 预算内。测量主要是 message 事件，撤回部分索引的占用随撤回比例增加；真实分片数、整数宽度、页碎片与多账号也会影响总体大小，不将线性估算当成完整 state.db 的硬上界。tail、控制表、WAL、logs 单独占用空间，现有全局 200 MiB 配额继续保护总量。真实库压缩后大小未验证。

## 验证

所有 cargo 命令都先设置：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
```

按步骤执行完整 `cargo test`：

- 步骤 1（字典化、迁移、空间测试）：193 通过，1 ignored。
- 步骤 2（WAL 截断）：194 通过，1 ignored。
- 步骤 3（撤回、schema、文档）及最终回归：194 通过，1 ignored。

最终检查命令与结果：

```sh
cargo fmt --check                         # 通过
cargo clippy --all-targets -- -D warnings # 通过，无警告
cargo test                               # CLI 12 + core 179 + daemon 3 通过；core 1 ignored
cargo test journal_storage_budget -- --nocapture # 通过，输出上表测量值
```

更新快照使用 `cargo run -p wx-core --example m2_schema`；快照一致性测试通过。`git diff --check` 通过。

覆盖要点：

- v1 fixture 迁移后原无状态游标可 pull，已有 consumer 可继续 pull/ack；seq、epoch、acked_seq、高水位、tail 均保留，历史删除后的 AUTOINCREMENT 最大值不回退。
- 合成 SQLCipher 活跃 WAL 库：初始基线、5001 条新消息事务和回灌后 state.db-wal 为 0。
- 50 次空闲 poll 全目录 size/mtime 不变；回灌后空闲 poll 同样无变化。
- 原消息实时撤回（尚未 ingest）、撤回事件位于后续页、源行变为普通系统提示、源行删除但 journal 尚存撤回事件，均标记 revoked。
- 合成会话可解析且系统发送人为空时 meta.complete=true；普通消息发送人未知仍报警。其他源库错误保持 partial/error 语义。

## 未完成项、遗留问题

- 真实库、Keychain、Unix socket、真实 daemon 信号退出及两分钟空闲观测：未验证，由 Claude 本机验收；没有绕过沙箱。
- 撤回检测仍受 M3 tail 窗口限制；journal 被裁剪且源行不再可读时，无法从已不存在的信息推断撤回。保持原 cursor_expired 语义。
- 迁移 VACUUM 为一次性额外工作，耗时及真实磁盘占用未验证；不在空闲期执行周期 VACUUM。
- 没有修改 refs、系统设置或微信应用；没有提交或 push。

## Claude 本机操作

1. 先正常停止旧 daemon，再构建与替换产物（先删除目标文件再复制）：

   ```sh
   export CARGO_TARGET_DIR=/tmp/wechatcli-target
   cargo build --release
   mkdir -p target/release
   rm -f target/release/wx
   cp /tmp/wechatcli-target/release/wx target/release/wx
   ```

2. 保留已有 state.db，启动新版并用原 consumer pull；禁止先 baseline/reset，以免破坏迁移验收状态。确认既有 cursor 可用、消费位置不变。仅在内存中处理响应，只输出事件计数、complete、warning code 和聚合大小。
3. 测量迁移前后 state.db/WAL 字节数及 journal 行数，确认迁移后 WAL 截断；观察正常停止 daemon 后 WAL 大小。
4. 在单独允许重建基线的测试窗口执行 baseline，确认 WAL 为 0 或很小；无消息时连续两分钟比较数据目录 size/mtime，预期 0 个文件变化。
5. 发送并撤回合成测试消息，确认原 message 回放与 revoked 事件的 revoked=true；可解析会话中不再有 sender_unknown 假警告。不要把响应正文、联系人、源键或密钥写入报告或日志。

建议提交信息：`fix(sync): compact journal and preserve cursors across v2 migration`

## Claude local acceptance (2026-11-12)

- fmt / clippy / test re-run all green (195 passed). User authorized once.
- v1 → v2 migration on the real database: the existing consumer `m3-acceptance` keeps pulling normally (receives new events); `sync status` is correct.
- After `sync baseline`, `state.db-wal` = 0 bytes; state.db went from 5.0MB (M3) to 380KB.
- Idle for 120 seconds: 0 changed files in the data directory.
- `scripts/m1a_acceptance.py`: 0 contract failures, 0 files outside the whitelist, source directory unchanged, no leftover daemon.
