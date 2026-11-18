# M0 真实库结构与统计（第二阶段）

日期：2026-11-11。仅使用 `examples/m0_probe.rs`，直接编译复用 `src/crypto/sqlcipher.rs`；不连接 daemon，不调用上游查询或 cache/full_decrypt 路径。真实数据只在内存处理；本文件不记录消息标识值、正文或账号路径。

## 分片与表结构

发现 22 个数据库，14 个有密钥且全部在线只读打开成功，8 个缺密钥。消息分片为 `message_0.db`、`message_1.db`、`message_2.db`；媒体分片为 `media_0.db`。缺密钥库：`bizchat.db`、`chatbot_message.db`、`favorite.db`、`favorite_fts.db`、`biz_message_0.db`、`weclaw.db`、`solitaire.db`、`third_app_icon.db`。这些库未读取，结论不覆盖其内容。

807 张消息表只有一种建表语句（表名哈希统一打码）。以下均直接来自 sqlite_master：

```sql
CREATE TABLE Msg_<hash>(local_id INTEGER PRIMARY KEY AUTOINCREMENT, server_id INTEGER, local_type INTEGER, sort_seq INTEGER, real_sender_id INTEGER, create_time INTEGER, status INTEGER, upload_status INTEGER, download_status INTEGER, server_seq INTEGER, origin_source INTEGER, source TEXT, message_content TEXT, compress_content TEXT, packed_info_data BLOB, WCDB_CT_message_content INTEGER DEFAULT NULL, WCDB_CT_source INTEGER DEFAULT NULL);
```

```sql
CREATE TABLE VoiceInfo(chat_name_id INTEGER, create_time INTEGER, local_id INTEGER, svr_id INTEGER, voice_data BLOB, data_index TEXT DEFAULT '0');
```

所有 807 张消息表均为 AUTOINCREMENT，sqlite_sequence 均有对应项，且全部等于该表 MAX(local_id)。未发现不一致。

| 分片 | 消息表数 | 行数 |
| --- | ---: | ---: |
| message_0.db | 41 | 2274 |
| message_1.db | 410 | 87639 |
| message_2.db | 356 | 187664 |

## 消息标识统计

总行数 277,577。下表唯一性为逐表检查，重复数为各表非 NULL 行数减 COUNT(DISTINCT) 的总和，不代表跨表全局唯一性。

| 字段 | SQLite 实际类型 / 行数 | NULL | 0 | 0 占比 | 表内重复数 | 有重复的表数 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| local_id | integer: 277577 | 0 | 0 | 0.0000% | 0 | 0 |
| server_id | integer: 277577 | 0 | 0 | 0.0000% | 0 | 0 |
| sort_seq | integer: 277577 | 0 | 0 | 0.0000% | 5956 | 158 |
| create_time | integer: 277577 | 0 | 0 | 0.0000% | 5965 | 158 |

同名消息表跨分片共有 154 对，local_id 集合交集计数合计 72,068（按表对计数，可能重复计入）。因此不能单独以 local_id 去重，必须包含分片和表。该检查用同名表对应同一会话的现有路由约定，未读取会话身份字段。

`local_type & 65535 = 10002` 的行数为 0。仅凭现有静态行和类型无法判断撤回前后是否原地修改或插入新行；撤回行为 **未验证**，未读取正文查找样本。

## 只读 WAL 与磁盘观察

所有成功连接均实测 `query_only=1`、`temp_store=2`（MEMORY）、`journal_mode=wal`。SQLCipher 打开函数先读 sqlite_master 校验密钥，然后探针显式设置并核实这两个 PRAGMA；没有执行写 SQL。

最终探测前目录中有 27 个 `-wal`、27 个 `-shm`。递归文件名/大小快照仅在内存比较；前后新增、删除或大小变化为 0。未输出账号目录名。已有 shm 场景下未观察到新建 shm；缺失 shm 时的行为 **未验证**。本快照不比较时间戳或同大小文件内容，因此不能证明没有同大小写入；也不能将活跃微信的变动归因于探针。

首轮最新消息距采样 253 秒；最终轮最小间隔 284 秒。没有受控新消息及进程状态证据，微信运行时几秒内新消息可见、WAL-only 新行可见均 **未验证**。未退出或启动微信，退出后只读打开 **未验证**。

## 语音

VoiceInfo 的不同 svr_id 数为 1131。前 10 字节头分布：`02232153494C4B5F5633` 共 1131 行，即 `02` + `#!SILK_V3`，未导出语音数据。

消息表低 16 位类型为 34 的语音行 1133 条，按 server_id 在全部可读媒体分片的 svr_id 集合中匹配 1131 条，匹配率 99.8235%。未匹配 2 条，原因未验证；不静默视作完整成功。

## 缓存与复现

`~/.wx-cli/cache` 在探测前后均不存在，没有需要删除的缓存；未创建真实库明文副本。

```sh
export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"
cargo run --example m0_probe
```

此命令显式读取真实库，不属于默认 cargo test；stdout 仅含打码结构和统计。失败时只输出固定错误，不输出路径或底层 SQL 错误。跨分片标识集合只保留在内存。不要把密钥文件或原始库附到报告中。
