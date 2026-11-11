# ChatMe 只读调研报告

## 结论先行

- **不宜直接移植存储链路。** 自动解密是“文件变更 → 整库逐页解密 → 写完整 `.tmp` → rename 覆盖”，并非增量页同步；Windows 查询端还额外复制整库并 `Sync()`。这最能解释磁盘持续繁忙及写入放大。依据：`internal/chatlog/wechat/service.go:124-181`、`internal/wechatdb/datasource/dbm/dbm.go:114-138`、`pkg/filecopy/filecopy.go:819-875`。
- **空间暴涨最可疑的是 Windows 多版本整库临时副本及清理缺口。** 当前快照已有每分钟去重清理，不能断言“所有版本永远保留”；但仅按条目数限额，删除失败不重试排队，`.tmp.*` 与 SQLite 辅助文件被刻意跳过，应用也未调用 `filecopy.Shutdown()`。历史事故的实际版本、容量曲线及直接原因均**未确认**。依据：`pkg/filecopy/filecopy.go:29-45`、`:342-348`、`:434-450`、`:538-584`、`:922-958`；全仓 Go 调用检索仅见该 Shutdown 自身定义和内部调用。
- **Mac 没有 Windows 查询副本分支，仍有整库重写风险。** 不能因为切换平台就认为磁盘问题消失。应优先做支持一致性快照与 WAL 的按页即时解密只读 VFS；备选是受限内存快照或持久镜像的增量页解密，禁止每条消息触发整库物化。依据：`internal/wechatdb/datasource/dbm/dbm.go:122-130`、`internal/wechat/decrypt/darwin/v4.go:113-165`。
- **已有 CLI、TUI、HTTP、MCP SSE / Streamable HTTP；没有已接线的 stdio MCP，也没有 ASR。** 语音只完成 SILK → PCM → MP3；Mac v3 语音读取更不完整。依据：`internal/chatlog/http/mcp.go:20-28`、`internal/mcp/stdio.go:1`、`pkg/util/silk/silk.go:10-35`、`internal/wechatdb/datasource/darwinv3/datasource.go:595-648`。

范围：仅静态阅读本地 `refs/ChatMe`，未编译、未执行项目、未联网。以下代码路径均相对于 `refs/ChatMe/`；行号为此次本地快照。容量和频率均按代码推导，实测值**未确认**。

## 1. 架构、入口与数据流

```text
Cobra CLI / tview TUI → chatlog.Manager / Context
  ├─ wechat: 进程发现 → 内存取密钥 → 平台/版本解密器
  ├─ 原始 data_dir/*.db → 整库解密 → work_dir 明文目录
  ├─ fsnotify(data_dir) → 防抖 → 重解密 → rename
  └─ database.Service → wechatdb.DB → repository → datasource → DBManager → SQLite
       ├─ fsnotify(work_dir) → 连接失效/重建索引 → webhook
       └─ Gin HTTP + mcp-go → 统一 Message / Contact / ChatRoom / Session / Media
```

- CLI 默认打开 TUI；子命令有 `key`、`decrypt`、`server`、`dumpmemory`、`version`。依据：`cmd/chatlog/root.go:24-40`、`cmd/chatlog/cmd_key.go:25`、`cmd/chatlog/cmd_decrypt.go:30`、`cmd/chatlog/cmd_server.go:36`、`cmd/chatlog/cmd_dumpmemory.go:23-25`、`cmd/chatlog/cmd_version.go`。
- manager 组装微信、数据库和 HTTP 服务；server 初始化时工作目录为空或数据库启动失败会尝试全量解密，自动监听可同时已启动。依据：`internal/chatlog/manager.go:369-412`。
- datasource 接口提供消息、联系人、群、会话、媒体与回调，平台工厂分别选 Windows v3、Darwin v3、共享 v4；repository 位于其上层。依据：`internal/wechatdb/datasource/datasource.go:16-50`、`internal/wechatdb/wechatdb.go:46-65`。
- TUI 使用 `tview` / `tcell`，包括信息栏、菜单、帮助、页与弹窗，每秒刷新；可选账号、取密钥、解密、开关自动解密/HTTP、设置工作/临时目录。依据：`internal/chatlog/app.go:18-59`、`:23`、`:258`、`:355-450`、`:487`、`:581-601`。

### HTTP 路由全表

路由注册集中于 `internal/chatlog/http/route.go:26-74`。

| 方法 | 路径 | 行为 |
|---|---|---|
| GET / HEAD（Gin 静态注册） | `/`、`/favicon.ico`、`/static/*filepath` | embed 内置页面/资源，`:33-38` |
| GET | `/health` | `{status:ok}`，`:40-42` |
| GET | `/api/v1/chatlog` | time、talker、sender、keyword、limit、offset、format；JSON/CSV/文本，`:90-155` |
| GET | `/api/v1/contact` | 联系人查询，`:58-61`、`:163-203` |
| GET | `/api/v1/chatroom` | 群查询，`:60`、`:206-247` |
| GET | `/api/v1/session` | 最近会话，`:61`、`:250-292` |
| GET | `/image/*key`、`/video/*key`、`/file/*key`、`/voice/*key` | 查媒体；`info` 返回元信息；语音直接响应，其他重定向 `/data/`，`:47-52`、`:295-331` |
| GET | `/data/*path` | 原数据目录文件；dat 动态解密，其他直接返回，`:363-423` |
| Any | `/mcp` | mcp-go Streamable HTTP，`:65-68` |
| Any | `/sse`、`/message` | mcp-go SSE 服务及消息端点，`:69-74` |

未匹配 `/api`、`/static` 返回 JSON 404，其余重定向 `/`，`route.go:77-87`。API 组带数据库状态检查，媒体/MCP 不在此组内，`:47-74`。

### MCP：全部已注册 tool

实际使用 `github.com/mark3labs/mcp-go` v0.38.0（`go.mod:13`），初始化注册以下五个工具并同时创建 SSE、Streamable HTTP 服务（`internal/chatlog/http/mcp.go:20-28`）。

| tool | 输入定义 | 功能与输出 | 定义依据 |
|---|---|---|---|
| `query_contact` | 可选 `keyword:string` | 按姓名/备注/ID 查联系人；文本 CSV，UserName,Alias,Remark,NickName | `internal/chatlog/http/mcp.go:31-35`、`:163-190` |
| `query_chat_room` | 可选 `keyword:string` | 按群名/ID/关键词查群；文本 CSV，Name,Remark,NickName,Owner,UserCount | 同文件 `:37-41`、`:197-225` |
| `query_recent_chat` | 无参数 | 最近个人/群会话，PlainText(120) 文本 | 同文件 `:43-46`、`:232-260` |
| `query_chat_log` | **必填** `time:string`；可选 `talker/sender/keyword:string` | 时间范围检索，talker/sender 支持逗号列表、keyword 为正则；返回消息纯文本 | 同文件 `:48-144`、`:271-317` |
| `current_time` | 无参数 | 本地时区 RFC3339 时间文本 | 同文件 `:146-155`、`:319-329` |

`time` 支持年/月/日、`YYYY-MM-DD/HH:mm`、`~` 范围；tool 描述要求先定位再移除 sender/keyword 查上下文，这是提示词约束，不是服务端强制流程（同文件 `:50-105`、`:106-143`）。联系人请求结构虽含 limit/offset，但未在工具 schema 暴露（`:157-160`）；聊天工具也未定义分页输入。
`internal/mcp/stdio.go:1` 只有 package 声明；该目录不是实际传输实现。未见 `ServeStdio` 等启动链路，stdio 支持**未确认（当前代码未实现接线）**。

## 2. 写磁盘全清单与根因分析（重点）

记单个数据库大小为 B、所选全部库大小之和为 S，媒体字节数为 M。这些是逻辑写入估算，不含文件系统放大与系统 swap。

| 写入点 | 触发与单次写入量 | 清理与长期增长 | 代码依据 |
|---|---|---|---|
| work_dir 明文数据库 | 手动 decrypt/TUI、server 初始化；单库约 B，全量约 S；保留相对目录 | 固定路径替换，无账号/旧库淘汰；随源库/分片/账号增长，不是每次累加 S | `internal/chatlog/wechat/service.go:153-181`、`:186-202`；`internal/chatlog/manager.go:383-409` |
| 自动解密 `.tmp` | 每个变更库防抖后完整写 B，再 rename；新旧同时存在时峰值多一个 B | 正常 rename 后不保留历史；崩溃/rename 失败可残留固定 `.tmp`，无专门清扫 | `internal/chatlog/wechat/service.go:124-181` |
| Windows 查询整库副本 | DBManager 缓存未命中时 GetTempCopy；内容哈希变化生成新文件，写 B 并 fsync；缓存命中仍整库读哈希 | 分钟级去重，约两分钟保护窗；无总字节上限；旧文件删除失败可积累 | `internal/wechatdb/datasource/dbm/dbm.go:114-138`；`pkg/filecopy/filecopy.go:632-695`、`:819-875`、`:29-45`、`:466-496` |
| 副本原子复制中间文件 `.tmp.<纳秒>` | 每次新副本先完整复制 B | 常规报错 defer 删除；进程崩溃遗留者被所有周期清理跳过，可随异常次数无界增长 | `pkg/filecopy/filecopy.go:821-840`、`:438-440`、`:342-345` |
| SQLite 隐式辅助/临时文件 | `sql.Open("sqlite3", path)` 未设 mode=ro/immutable/temp_store；查询排序等是否落盘取决于 SQLite 状态/数据规模 | 实际 journal/WAL/SHM 生成量与删除时机**未确认**；副本清理明确跳过扩展名不符的辅助文件 | `internal/wechatdb/datasource/dbm/dbm.go:130`；`pkg/filecopy/filecopy.go:237`、`:442-446` |
| 图片缓存 | 普通 dat 每次 HTTP 请求读 M、在内存转换后响应，无持久解密图片缓存 | 未见解密图片文件积累；重复请求重复计算 | `internal/chatlog/http/route.go:386-413` |
| 语音缓存 | 每次 `/voice` 从 DB 取 BLOB，内存 SILK→PCM→MP3 | 未见 PCM/MP3 写盘或缓存 | `internal/chatlog/http/route.go:416-423`；`pkg/util/silk/silk.go:10-35` |
| 视频/文件缓存 | 从源目录直接 `c.File`；不下载、不复制到新缓存 | 无新增持久缓存；源微信自己的文件增长不应归于服务 | `internal/chatlog/http/route.go:325-331`、`:375-381` |
| WXGF 动画临时帧 | 每次动画转换写 `$TMPDIR/anime-<uuid>` 两份（动画流+mask），合计约对应帧 M | 成功取得路径后 defer 删除；writeTempFile 写入中出错、崩溃可遗留，无周期回收 | `pkg/util/dat2img/wxgf.go:198-240` |
| 日志 | 普通 CLI/server 写 stderr；TUI `--debug` 写 `~/Documents/chatlog/chatlog.log` 追加，量随事件/请求 | 无轮转/容量/保留期，可无限增长；非 debug TUI 丢弃日志；stderr 被外部重定向的容量管理**未确认** | `cmd/chatlog/log.go:19-44`；`pkg/util/os.go:72-88` |
| TUI 配置 | 首次加载 SafeWriteConfig、每次 SetConfig 整体重写；默认 `~/.chatme/` | 单文件覆盖，但 history 随账号数增加，无淘汰 | `pkg/config/config.go:50-76`、`:97-104`、`:125-132`；`internal/chatlog/ctx/context.go:281-305` |
| 源数据目录 `chatlog.json` | 保存 Context 时写 ProcessConfig（含密钥），单次配置 JSON 大小 | 固定文件覆盖、无清理；意味着服务并非绝对只读源目录 | `internal/chatlog/ctx/context.go:266-278`、`:310-315` |
| Mac 取密钥 FIFO | 每次内存扫描创建 `$TMPDIR/chatlog_pipe_*`；LLDB 把内存写到命名管道 | FIFO 不保存整份内存载荷，正常 defer unlink；崩溃可能留节点，非 GB 级内存 dump 文件 | `internal/wechat/key/darwin/glance/glance.go:34-37`、`:58-88`、`:296-323` |
| 手动 dumpmemory | 显式命令向 cwd 写时间戳 `.bin`、session.db 副本、`.zip`；约内存区域大小+库+压缩包 | 三者均无自动删除，重复执行可无界增长；非日常自动解密路径 | `cmd/chatlog/cmd_dumpmemory.go:31-101`、`:108-144` |
| Account.DecryptDatabase 输出 | 显式调用创建指定 outputPath，写单库 B | 不自动删除，路径是否唯一由调用者决定；主服务走另一链路 | `internal/wechat/wechat.go:118-140` |
| 目录创建 | work、配置与 filecopy 根目录按需 MkdirAll；filecopy 默认系统 temp 下 `filecopy_<进程名>`，可自定义 | 无目录整体淘汰，数据容量见上项 | `pkg/util/os.go:118-134`；`pkg/config/config.go:142-149`；`pkg/filecopy/filecopy.go:301-318` |

### WAL 到底做了什么

- 没有显式解密 WAL、回放 frame、checkpoint 或将源 WAL 合并进明文镜像的实现。输入筛选 `.*\.db$`，FileGroup 按 basename 正则匹配，`-wal`/`-shm` 不匹配；解密器只顺序读取主库至 TotalPages。依据：`internal/chatlog/wechat/service.go:72`、`:187`、`pkg/filemonitor/filegroup.go:90-99`、`internal/wechat/decrypt/darwin/v4.go:100-126`。
- 因而“WAL 写入驱动即时消息同步”不能成立；仅 WAL 更新且主库未变化时可能不可见，何时 checkpoint 后触发重解密**未确认**。也不能把缺少 WAL 支持误说成“WAL 被无限复制”：这里恰恰未见主动复制源 WAL。
- 查询端 SQLite 是默认可写打开，辅助文件是否出现需实测；filecopy 扫描却明确不删除 `.db-wal/.db-shm` 类扩展不符文件，潜在残留应纳入新实现测试。依据：`internal/wechatdb/datasource/dbm/dbm.go:130`、`pkg/filecopy/filecopy.go:442-446`。

### 最可能根因排序

1. **若“磁盘占用”指 Windows 任务管理器活动时间/吞吐：首因是整库重写叠加整库哈希、复制与 fsync。** 一次小改动可导致约 B 明文重写 + B 查询副本写入，另有整库读与密钥派生；并非按消息大小写入。两者触发并非严格一一对应，查询连接缓存命中时不会再复制。依据：`internal/chatlog/wechat/service.go:139-170`、`internal/wechat/decrypt/windows/v4.go:113-165`、`internal/wechatdb/datasource/dbm/dbm.go:114-130`、`pkg/filecopy/filecopy.go:642`、`:845-850`。
2. **若指磁盘空间：最可疑是内容寻址的整库多版本副本。** 高更新频率下保护窗内并存许多 B 级版本，粗估额外空间约 `B × 窗口内实际新副本数`，不是硬上界；再叠加 work 原件、解密临时文件。10000 是文件条目数，不是 MB/GB，少量大库就可很大。依据：`pkg/filecopy/filecopy.go:38-45`、`:673-695`、`:813-814`、`:476-496`。
3. **长期残留风险确凿，但历史事故归因未确认。** `.tmp.*` 永久跳过；辅助文件跳过；Windows 被打开旧副本删除可能失败（平台行为及发生率未实测）；删除只 Debug 日志，失败后没有保证回收机制。Shutdown 虽会删除索引文件，未见业务退出调用，且同样跳过 `.tmp.*`。依据：`pkg/filecopy/filecopy.go:342-348`、`:438-446`、`:937-958`；旧 SQL 连接延迟五秒关闭：`internal/wechatdb/datasource/dbm/dbm.go:141-153`。
4. TUI debug 追加日志是另一条明确无界增长路径；webhook 还在 Info 记录完整消息请求体，可能显著放大日志，但是否导致曾经事故**未确认**。依据：`cmd/chatlog/log.go:32-44`、`internal/chatlog/webhook/webhook.go:185-190`。

### 新项目避免方案（设计建议，非现有能力）

- 优先实现**只读 VFS + 按页即时解密 + 有界 LRU 页缓存**：原库只读，按需读页、校验 HMAC、解密，不写整库明文。不能直接以 immutable 忽略变化中的 WAL；必须定义一致性快照、WAL commit/frame 校验、读者可见版本及源文件替换处理。
- 可复用 `internal/wechat/decrypt/common/common.go` 的页算法和版本参数，但要从整库循环抽出 ReadAt/page codec；页大小、盐、保留区与 WAL frame 的关系需验证。依据：`internal/wechat/decrypt/darwin/v3.go:18-60`、`internal/wechat/decrypt/darwin/v4.go:19-64`、`:155-162`。
- 备选**内存库**：适合小库/限定时间范围；严格内存预算、拒绝超限、确认 SQLite 临时存储策略。全量载入仍有 S 级读放大，不能默认解决大历史库，也不能承诺系统绝不 swap。
- 备选**增量页镜像**：首次 S，后续只改脏页；以 WAL commit 为边界，同步处理截断、checkpoint、盐变化/换库；崩溃恢复日志有界，不能直接覆盖正在被读的镜像。性能目标按脏页数量计量。
- 同一路径解密串行、在途期间合并 dirty 标记，避免 `.tmp` 竞争；成功校验后才发布，新失败保留旧快照；限制并发和每秒写入字节预算。
- 任何磁盘缓存都设**总字节/单项/TTL/最小剩余空间**限额；启动与退出清理、租约跟踪、失败删除重试、崩溃遗留回收。源库消失/账号删除也有淘汰策略。日志轮转且不落消息正文/密钥。
- ASR 使用有界队列和可取消任务；默认 PCM 直接送转写器，结果按账号+稳定消息 ID+音频哈希+模型版本去重，避免持久 PCM/MP3 中间副本。

## 3. 增量与实时能力及缺陷

- 文件监听使用 fsnotify；FileGroup 递归枚举匹配文件，监控根目录与包含匹配文件的目录，新建目录事件追加 watch。依据：`pkg/filemonitor/filegroup.go:105-154`、`pkg/filemonitor/filemonitor.go:278-303`、`:366-399`。
- 自动解密忽略路径含 `fts` 的库，只处理 Write/Create；每路径静默 1 秒触发，持续变化最多等 10 秒；一次只重解密该文件，但文件内部是**全页**。依据：`internal/chatlog/wechat/service.go:21-24`、`:70-79`、`:106-139`。
- pending 标志在真正解密之前清零；下一批事件可再开 goroutine，长耗时解密可能同库并发写同一 `.tmp`；没有同步快照/写入期间一致性保证。错误路径也执行 defer rename，可能发布半成品。依据：同文件 `:134-139`、`:158-178`。
- 明文库 Create 事件使连接缓存失效，旧连接延迟五秒关；数据源重建消息索引。DBManager 的 dbPaths 一旦缓存未见新增库列表失效，新增分片发现存在隐患。依据：`internal/wechatdb/datasource/dbm/dbm.go:88-111`、`:141-153`、`internal/wechatdb/datasource/v4/datasource.go:95-103`。
- API 是时间范围 + limit/offset 查询，未见持久化消息游标或同步状态库。统一 Message 虽有 Seq/ServerID，并未组成可恢复的增量协议。依据：`internal/wechatdb/datasource/datasource.go:19`、`internal/model/message.go:108-122`。
- **有 webhook**：database.Service 注册消息组回调；仅 Create 进入容量为 1 的事件通道，满时丢事件，延迟后并发 Do。依据：`internal/chatlog/database/service.go:111-124`、`internal/chatlog/webhook/webhook.go:88-109`、`:117-137`。
- webhook 内存 lastTime 初始化为 now，查 `[lastTime, now+10min]`；取到消息后先推进到最后消息时间+1秒，再 POST。重启丢游标，同秒迟到消息可能漏，POST 失败不回退/不重试，且并发访问 lastTime 未见锁；HTTP 失败后仍访问 resp 存在空指针风险。依据：`internal/chatlog/webhook/webhook.go:148-170`、`:185-197`。
- 新项目应采用分片+稳定 ID 的持久游标、重叠窗口去重、提交后 outbox、ACK 成功再推进，以及分片新增/替换/回放恢复；不能把当前 webhook 当可靠同步通道。

## 4. macOS 密钥与数据源

- README 声称兼容 3.x/4.x，取数据/图片密钥要求 macOS **< 4.0.3.80**；这只是项目声明，具体已验证 patch 版本与 Intel/Apple Silicon 覆盖矩阵**未确认**。依据：`README.md:19-26`。检测器根据 plist 主版本选 3/4，失败默认 3.0.0，`internal/wechat/process/darwin/detector.go:76-86`。
- 查 `WeChat` / `Weixin` 进程，用 `lsof -p PID -F n` 查打开文件，v3 找 `Message/msg_0.db`、v4 找 `db_storage/session/session.db` 推导账号根目录。依据：`internal/wechat/process/darwin/detector.go:17-21`、`:98-142`。
- v3/v4 Extract 都先检查 SIP，否则 ErrSIPEnabled；`csrutil status` 支持完全关闭或含 disabled+debugging 的部分关闭判断。这是实现前提，非证明所有取密钥手段都必须关闭 SIP。已有密钥的解密读取不走内存扫描；README 称拿密钥后可恢复 SIP。依据：`internal/wechat/key/darwin/v3.go:40-48`、`v4.go:55-63`、`glance/sip.go:10-36`、`README.md:154-176`。
- 手段：`vmmap -wide PID` 筛内存区域，默认 MALLOC_NANO、Darwin 25 改 MALLOC_SMALL；单 LLDB attach，`memory read --binary --force --outfile FIFO` 读内存，经 channel 分块搜索、对数据库首页校验候选密钥。依据：`internal/wechat/key/darwin/glance/vmmap.go:37`、`:125-139`、`glance.go:230-323`；v3 搜 `rtree_i32`+24 字节处的 32 字节 key：`v3.go:22-26`、`:155-179`；v4 使用 fts5/零块模式多个偏移并另查图片 key：`v4.go:22-38`、`:179-203`。
- v3 加密页 1024、SHA1、原始 key 直接作 AES key，MAC key PBKDF2 两轮；v4 页 4096、SHA512、PBKDF2 256000 轮。依据：`internal/wechat/decrypt/darwin/v3.go:18-60`、`v4.go:19-64`。

| 数据 | Darwin v3 | Darwin v4（共享 v4） |
|---|---|---|
| 账号根目录示例 | `~/Library/Containers/com.tencent.xinWeChat/Data/Library/Application Support/com.tencent.xinWeChat/2.0b4.0.9/<id>/` | `~/Library/Containers/com.tencent.xWeChat/Data/Documents/xwechat_files/<id>/`；均为源码示例，实际由 lsof 推导 |
| 消息库/分表 | `Message/msg_*.db`；`Chat_<md5(talker)>`；扫描表→单个库映射 | `db_storage/message/message_*.db`；`Msg_<md5(talker)>`；Timestamp 推导库时间范围 |
| 消息字段 | msgCreateTime,msgContent,messageType,mesDes；群 sender 来自 `sender:\n` | sort_seq,server_id,local_type,real_sender_id,create_time,message_content,packed_info_data,status；LEFT JOIN Name2Id |
| 联系人 | `wccontact_new2.db` / WCContact | `contact.db` / contact |
| 群 | `group_new.db` / GroupContact、GroupMember | `contact.db` / chat_room；ext_buffer protobuf |
| 会话 | `Session/session_new.db` / SessionAbstract | `db_storage/session/session.db` / SessionTable |
| 媒体 | `hldata.db` / HlinkMediaRecord、HlinkMediaDetail | `hardlink.db` / image/video/file_hardlink_info_v3 或 v4 + dir2id；语音 media_*.db / VoiceInfo |

依据：根目录示例 `internal/wechat/process/darwin/detector.go:119-130`；v3 文件匹配及表 `internal/wechatdb/datasource/darwinv3/datasource.go:31-56`、`:116-158`、`:172`、`:243-254`、`:373-380`、`:431-438`、`:532-539`、`:595-611`；v4 匹配/时间范围同目录 `v4/datasource.go:32-57`、`:134-163`、`:243-294`、`:408-414`、`:471`、`:584-592`、`:643-678`。
注意：datasource 递归按文件名发现，联系人/群/hardlink/media 的精确父目录不被匹配规则限定；上表未给出的父目录**未确认**。v3 talker 只映射一个库，若同表跨多个库后者覆盖；v4 正则只允许最多两位分片编号，实际是否超过此范围**未确认**。

## 5. 语音与其他媒体

- v4 消息把 `server_id` 转成 Contents[voice]，GetVoice 遍历 `media_*.db`，执行 `SELECT voice_data FROM VoiceInfo WHERE svr_id=?`，返回原始 BLOB。依据：`internal/model/message_v4.go:87-90`、`internal/wechatdb/datasource/v4/datasource.go:740-777`。
- Windows v3 用 `SELECT Buf FROM Media` 按 Reserved0 关联消息服务端 ID；Darwin v3 GetMedia 仅通过 HlinkMediaRecord/Detail 返回磁盘路径，不按 voice 分支取 BLOB，MessageDarwinV3 也不取 server ID，因此 Mac v3 的端到端语音能力**未确认/当前链路不完整**。依据：`internal/wechatdb/datasource/windowsv3/datasource.go:740-771`、`darwinv3/datasource.go:595-648`、`internal/model/message_darwinv3.go:25-56`。
- 解码用 `github.com/sjzar/go-silk`，得到 PCM；编码用 `github.com/sjzar/go-lame`，24kHz 单声道、16kbps MP3，全在内存；失败返回原始 audio/silk。未见 ASR 模型、转写任务队列或文本持久化。依据：`pkg/util/silk/silk.go:6-35`、`internal/chatlog/http/route.go:416-423`；v3 表注释的 msgVoiceText 并未被查询，`internal/model/message_darwinv3.go:20`、`internal/wechatdb/datasource/darwinv3/datasource.go:247`。
- 旧 dat 从文件头推 XOR key；v4 V1/V2 使用分段 AES-ECB + 明文段 + XOR，V2 key 可从配置设置，XOR 可扫描缩略图尾部推导；WXGF 可经 ffmpeg 转 JPG/GIF。依据：`pkg/util/dat2img/dat2img.go:27-94`、`:125-159`、`:232-277`、`internal/chatlog/manager.go:360-365`、`pkg/util/dat2img/wxgf.go:172-240`。
- 媒体元数据只定位本地文件，不实现从微信 CDN 下载附件；v4 图片路径 `msg/attach/<talkerMD5>/<yyyy-mm>/Img/`，视频 `msg/video/<yyyy-mm>/`，文件 `msg/file/<目录>/`；Darwin v3 从 `Message/MessageTemp/<relativePath>/<fileName>` 定位。依据：`internal/model/media_v4.go:17-30`、`media_darwinv3.go:29-37`、`message_v4.go:92-102`。
- 图像路径可尝试 `_h.dat`、`.dat`、`_t.dat`；视频尝试 `.mp4`、`_thumb.jpg`；无通用视频解密/转码链路。依据：`internal/chatlog/http/route.go:341-359`。独立单体部署仍需处理 SQLite/SILK/LAME 的依赖与 ffmpeg/LLDB 等外部工具；跨架构打包结果**未确认**（依赖见 `go.mod:14-24`）。

## 6. 统一消息模型及解析覆盖

Message 全字段：Version（不输出 JSON）、Seq、ServerID、Time、Talker、TalkerName、IsChatRoom、Sender、SenderName、IsSelf、Type、SubType、Content、Contents、MediaMsg、SysMsg；末两者为 Debug 原始解析对象。依据：`internal/model/message.go:108-127`。
注意 Seq 注释并不代表跨平台可靠游标；Darwin v3 Wrap 没填 Seq/ServerID，v4 IsSelf 明确 FIXME 可能不准。依据：`internal/model/message_darwinv3.go:34-41`、`message_v4.go:61-66`。

| Type | 含义 | 当前解析 |
|---|---|---|
| 1 | 文本 | 直接 Content |
| 3 | 图片 | XML img.md5；v4 packed protobuf 可补路径 |
| 34 | 语音 | v3 Windows/v4 用 server ID 关联 BLOB，统一 XML 分支无语音专门字段 |
| 42 | 名片 | 常量定义，ParseMediaInfo 未专门提取名片字段 |
| 43 | 视频 | md5/rawmd5，v4 packed protobuf 补路径 |
| 47 | 表情 | emoji.cdnurl |
| 48 | 位置 | x/y/label/cityname |
| 49 | app 分享 | XML appmsg.type 重设 SubType，见下表 |
| 50 | 通话 | 常量定义，未见专门 XML 提取分支 |
| 10000 | 系统 | SysMsg XML→String，失败保留原文本 |

依据：`internal/model/message.go:20-49`、`:129-185`；除 Type=1/系统外先做 XML Unmarshal，失败返回 error；Wrap 常忽略此 error，可能丢内容，`message_v4.go:85`、`message_darwinv3.go:54`。

| Type=49 SubType | 含义/提取内容 |
|---|---|
| 1、4、5 | 文本分享/链接：title、desc、url |
| 6 | 文件：title、md5 |
| 8 | GIF：有常量，未见专门提取分支 |
| 19、24、87 | 合并转发、笔记、群公告：title、desc，recorditem CDATA 再 XML 解成 RecordInfo |
| 33、36 | 小程序：SourceDisplayName→title、url；不是完整小程序运行/下载支持 |
| 51 | 视频号：描述与首个媒体 URL |
| 57 | 引用：当前 title→Content，refermsg 递归 ParseMediaInfo 为 Contents[refer] |
| 62 | 拍一拍：记录的发送人、模板/标题 |
| 63 | 视频号直播：描述 |
| 92 | 音乐：title、desc、url |
| 2000 | 转账：PaySubType、金额、备注拼文本 |
| 2001、2003 | 红包、红包封面：有常量，未见专门提取分支 |

依据：`internal/model/message.go:52-105`、`:186-287`。Type/SubType 先从 64 位类型拆高低 32 位（`:131`、`pkg/util/strings.go:46`），49 再用 XML appmsg.type 覆盖。
引用结构含 svrid，但构造子 Message 未复制成 ServerID；合并转发 RecordInfo 有来源、时间、DataList；datatype=17 支持嵌套，2/4/8/5/6/22/23/32/37 分别输出图片/视频/文件/链接/位置/视频号/直播/音乐/表情，其他回退描述。依据：`internal/model/mediamessage.go:132-179`、`:221-235`、`:250-300`、`internal/model/message.go:228-240`。
v4 message_content 以 `28 b5 2f fd` 识别 zstd，使用 klauspost decoder.DecodeAll；解压失败 content 留空，未见输出大小限制。Windows v3 则使用 LZ4 解 CompressContent；Darwin v3 查询未读 CompressContent。依据：`internal/model/message_v4.go:68-75`、`pkg/util/zstd/zstd.go:7-10`、`internal/model/message_v3.go:75`、`internal/wechatdb/datasource/darwinv3/datasource.go:247`。

## 7. 移植建议与避免项

| 建议复用的边界/文件 | 用途与必要改造 |
|---|---|
| `internal/wechat/decrypt/common/common.go`；`decrypt/darwin/v3.go:18-71`、`v4.go:19-75` | 页解密/校验算法与版本参数；抽成无磁盘写入 codec，补 WAL 与快照验证 |
| `internal/wechatdb/datasource/datasource.go:16-50` | 按平台/版本隔离 schema；让 CLI/MCP 共用查询核心 |
| `internal/wechatdb/datasource/darwinv3/datasource.go:31-56`、`:243-254`；`v4/datasource.go:292-294` | 表/库发现与查询参考；补完整消息 ID、动态分片发现和稳定分页 |
| `internal/model/message.go:108-287`、`mediamessage.go:132-300`、`message_v4.go:68-114` | 统一模型、XML/嵌套转发、zstd/protobuf；保留未知原文、限制递归/解压大小、暴露解析错误 |
| `pkg/util/silk/silk.go:10-35` | SILK→PCM 可作 ASR 输入；拆开解码与 MP3 编码，验证采样率、音频完整性与依赖 |
| `pkg/util/dat2img/`、`internal/model/media_v4.go:17-30` | dat 格式和路径适配参考；去全局可变 key、限制内存、取消临时帧文件 |
| `internal/chatlog/http/mcp.go:20-46`、`:106-155` | mcp-go 注册模式；新增真正 stdio 入口，收敛工具说明并提供游标/分页 |

应避免：事件驱动整库物化、查询再复制整库、默认可写 SQLite、只按文件数缓存限额、全量哈希探测每次版本、失败也 rename 发布、未成功 ACK 就推进秒级时间游标。对应证据见第 2/3 节。
还应避免默认监听所有网卡、宽泛 CORS、明文密钥写源目录及配置/日志：默认 `0.0.0.0:5030`（`internal/chatlog/conf/server.go:4`），CORS `*`（`internal/chatlog/http/middleware.go:12-15`），配置日志含完整配置（`internal/chatlog/conf/conf.go:92-93`），Context 写 data_key/img_key（`internal/chatlog/ctx/context.go:273-274`、`:312`）。新项目默认 loopback、源目录只读、Keychain/用户授权密钥导入；保留当前 LLDB 方案作为显式兼容路径，其无需关闭 SIP 的替代实现**未确认**。

建议验收：空闲零整库重写；单消息写入与脏页/转写结果成比例；连续高频消息、WAL-only、checkpoint、库替换/新增分片、进程崩溃、磁盘不足、缓存文件被占用时保持容量上界；重启与 webhook 失败不丢消息。以上为后续验证计划，本次未运行。
