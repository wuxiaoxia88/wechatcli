# M6g：冷分片密钥一次取全可行性研究

日期：2026-11-13。基线：`608ab8d`。交付仅本报告，未修改实现、版本、refs/，未提交、未 push。未访问真实微信数据、进程或钥匙串，未执行 sudo、重签名或系统设置修改。

## 结论与实施决定

**当前证据不足以确认可一次捕获的共同主密码或全量 raw key 来源，因此不增加实验性 master 模式。** 这不等同于证明“各库独立随机且无法一次取全”。可确定的是现有扫描器使用逐库可验证的页 AES key；其上游生成、保存和登录阶段可见性仍未验证。不同页 key 也可能来自共同主密码加不同 salt，不能用 key 不同排除该假设。

已按顺序阅读 AGENTS.md、ARCHITECTURE.md、M6g、deploy-new-mac.md 第 3 节，再研究 scanner/ 与两个 refs。未发现可直接复用且已证明适用于目标 macOS 微信 4.2.0 的一次取全方案。研究门槛未满足，故没有新增实现或合成派生测试。

## 1. 逐条研究回答

### 1.1 每库 32 字节 key 的来源与 hook 的含义

**确定（代码语义）：** `crates/wx-core/src/scanner/macos.rs:532` 起的 CommonCrypto hook 捕获 32 字节候选，`scanner/mod.rs:113` 的 `match_key_hexes` 把每个候选尝试匹配各库，不只按 salt 配对。`crypto/mod.rs:91` 的 `verify_hmac_page1` 直接用候选作为 AES key 的对应材料计算页 HMAC，没有先执行 256000 次 PBKDF2。校验通过意味着候选是该库的有效页加密 key，不意味着候选是原始主密码。

**确定（格式）：** `x'<64 hex key><32 hex salt>'` 是 32 字节页 key 和 16 字节 salt 的 SQLCipher raw-key 表示，不是另一种主密码。hook 捕获的本身是二进制 32 字节，而非包含 salt 的该字符串。如果应用用密码派生，hook 看到的是派生结果；如果应用直接提供 raw key，看到的是直接提供的 key。这两种描述并不互斥。

依据：[SQLCipher 官方 API](https://www.zetetic.net/sqlcipher/sqlcipher-api/) 的 raw-key 两种格式；本仓库 `crypto/sqlcipher.rs:27`、`:49` 用 raw-key keyspec 调用 sqlite3_key。官方 [design](https://www.zetetic.net/sqlcipher/design/) 说明密码路径默认 PBKDF2-HMAC-SHA512、256000 次；默认参数不能证明微信选择了密码路径。

**确定（两层 KDF）：** 页 HMAC key 为 `PBKDF2-HMAC-SHA512(K_page, salt XOR 0x3a, 2, 32)`；这 2 次与密码到页 key 的 256000 次是不同阶段。第一页 HMAC 输入为跳过 salt 的加密正文、IV、页码 1 的小端 4 字节，末尾存储 64 字节 HMAC；见 `crypto/mod.rs:91–121`。

补充核对本机 Cargo 缓存 `libsqlite3-sys-0.28.0/sqlcipher/sqlite3.c` 中 `sqlcipher_cipher_ctx_key_derive`（104525 行起）：64/96 hex raw-key 分支直接解码；其他输入才调用 provider KDF；之后两种路径都构造 key+salt keyspec。因此内存存在该字符串，也不能证明最初输入就是 raw key。该开源依赖是机制证据，不是微信内置版本证据。

**推断：** wx-cli-again README.md:399 声称每库独立 32 字节 AES key，扫描设计也按逐库候选处理。但 refs 没有微信生成密钥的源码，不能把“独立”进一步确定成“独立随机生成”。真实 4.2.0 是否共同密码派生、不同密码派生、独立随机或应用层自定义派生：**未验证**。

### 1.2 共同密码何时出现、可 hook 哪些函数

**确定（接口能力）：** sqlite3_key(db,p,n) 的 arm64 参数在 x0/x1/x2；sqlite3_key_v2(db,name,p,n) 在 x0/x1/x2/x3。两者输入可能是密码，也可能是 raw-key 文本；不能只按输入长度 32 分类。SQLCipher 常延迟到首次页面操作才派生，设置密钥不等于立即触发 CommonCrypto。依据官方 API 的 just-in-time 说明。

`sqlcipher_codec_ctx_set_pass` 是另一个待查符号，不能假定目标版本导出或参数稳定。`CCKeyDerivationPBKDF` 可观察密码输入、算法、轮数、salt 及输出缓冲区；也会捕获其他业务 KDF 和 2 次 HMAC 派生，必须以输出与第一页 HMAC 的匹配建立关联，不能单凭函数命中判定。WCDB `setCipherKey`/`setCipher` 是待查的上层候选，存在重载、Objective-C/C++ ABI 差异，不应照搬 sqlite3_key 的寄存器读取法。

依据：[腾讯 WCDB 接口说明](https://tencent.github.io/wcdb/references/apple_swift/Instance%20Methods.html) 要求在其他操作前设置 cipher key，且配置可能在 handle 下一次操作才应用。公开接口不能证明微信的具体调用时机。

**推断：** 若登录时某个共享密码确实进入上述接口，且可解析其实际参数和 KDF，可在登录窗口捕获一次并对所有库派生验证。但共同密码可能在更早的启动阶段出现，或只在微信自定义层出现，也可能根本不存在。当前 scanner 只 hook CommonCrypto AES 系列，没有这些密码入口。登录能一次捕获：**未验证**。

### 1.3 若 key 各自独立，存在哪里

**确定（证据边界）：** refs 和 scanner 没有定位微信侧全量 key 表、配置库、钥匙串条目，也没有解包该存储的实现。仓库自己的 Keychain/pending 是提取后的去向，不能当成微信原生来源。

**推断：** 为以后重开历史库，应用必须能重新取得或重建其 key；可能来自加密元数据、本地存储、账号凭据派生或服务端流程。无法据此确定某个文件或 Keychain。即使页 key 不同，仍可能存在共同包装密钥；反过来，登录只恢复少量活跃库也不证明其他 key 永远不进入内存。一次性读取全量来源：**未验证**。

### 1.4 refs 有没有一次取全

| 参考 | 确定的实现 | 对本任务的结论 |
|---|---|---|
| wx-cli-again | `src/scanner/macos.rs:467` 起 AES hook；`src/scanner/mod.rs:113` 逐候选匹配；内存字符串与 salt 邻接扫描 | 与当前 scanner 同类，没有 master 入口；冷 key 尚未加载就不能保证取到 |
| ChatMe | `internal/wechat/key/darwin/v4.go` 的 Extract/SearchKey 扫内存，返回一个 dataKey 和一个图片 key；`decrypt/darwin/v4.go:57` 先 PBKDF2 256000 次，再派生 HMAC key | 确有“一个输入为各库派生”的代码模型，是重要实验假设，不能直接断言各库独立随机 |
| ChatMe 验证范围 | `decrypt/validator.go` 的 GetSimpleDBFile 只选 message_0.db；Validate 只验证该样本第一页 | 没有证明一个候选可覆盖目标版本所有库；代码中的 darwin v4 注释也写与 Windows v4 相同，不能充当版本实测证据 |

**确定（不兼容链路）：** ChatMe `internal/chatlog/wechat/service.go:146–170` 创建明文输出 `.tmp` 再重命名；wx-cli-again `src/daemon/cache.rs` 保留 FullDecrypt/WAL 明文缓存路径。禁止运行或移植这些解密存储链路（D1）。ChatMe 提取器还要求 SIP disabled 且有 key 调试日志，不可照搬。这里只阅读，不运行 refs。

可兼容的局部思路是内存候选扫描、内存 KDF 和只读第一页 HMAC 验证；它们本身不要求解密库落盘，但目前不足以实现一次取全。

## 2. Claude 本机实验设计（未执行）

### 2.1 前提、限制与耗时

由用户在系统“终端”App 执行需要 sudo 的附加；Claude 准备和审核调试回调。仅针对用户授权的本机账号。不得修改微信签名、系统设置或关闭 SIP；现有权限无法附加则停止，记录 `attach_ok=false`。软件断点是调试器的临时机制；若要求连这种临时代码页更改也不允许，使用硬件断点分批测，资源不足则停止，不通过注入替代。

只读库文件前 4096 字节，不打开真实库做 SQL 查询、不读钥匙串、不导出进程内存、不生成明文库。关闭终端录制；不启用 SQLCipher debug 日志，不执行 LLDB `register read`、`memory read`、`frame variable`、表达式调用或 bt。回调只用 SB API ReadMemory/寄存器读取，不在目标进程执行函数。

预计准备回调与合成自检 1–2 小时；每个真实窗口 180 秒，初始/登录/冷分片三个窗口加手动操作约 10–20 分钟；符号缺失则可能无法完成关键验证。

### 2.2 第一步：仅符号可见性与命中（可先执行）

先停在登录页，不点登录。用户在终端执行以下命令（只显示函数是否存在，不打印符号地址或寄存器）。PID 留在本机 shell，不抄入报告：

```sh
probe_pid=$(pgrep -x WeChat)
sudo /usr/bin/lldb --no-lldbinit -p "$probe_pid"
```

在 LLDB 中用 Python SB API 为下列名字调用 `BreakpointCreateByName`，只输出 `GetNumLocations()>0` 布尔值：sqlite3_key、sqlite3_key_v2、sqlcipher_codec_ctx_set_pass、CCKeyDerivationPBKDF、CCCryptorCreate、CCCryptorCreateWithMode；WCDB 名字需先从目标模块定位实际方法，再按实际 ABI 设置，不能猜地址。设置仅增加命中计数、返回 False 自动继续的 callback，禁用 frame/参数自动显示，运行 180 秒后 interrupt、删除断点、detach、quit。登录完成后汇总函数命中次数。

无位置或无命中只记为不可观测；静态链接、隐藏符号、其他 provider、错过启动窗口都可能造成阴性。**这一阶段不能区分两种 key 假设。**

### 2.3 第二步：准备内存诊断回调，再执行判别实验

本次没有提供可直接运行的秘密采集脚本或新 CLI 开关；以下是 Claude 实验回调的明确规格，完成并通过合成自检后才运行真实窗口，不能用现有 wx hook 代替。该准备工作与真实结果均为**未验证**。

1. 给数据库只分配内存序号，缓存第一页；不输出路径、salt、key、密码、wxid、正文，也不输出这些值的 hash。设置读取长度上限（例如密码 4096 字节），读取失败单独累加，不视为不匹配。
2. 对 sqlite3_key/key_v2 输入按准确字节长度读取，识别完整 `x'64hex'` 与 `x'96hex'`，分别解析页 key、可选 salt；其余为密码候选，保留二进制精确长度，不按 C 字符串截断。去重和相等比较只在内存完成。
3. arm64 CCKeyDerivationPBKDF 的 x0=algorithm、x1=password、x2=passwordLen、x3=salt、x4=saltLen、x5=prf、x6=rounds、x7=derivedKey；第九参数 derivedKeyLen 按入口栈 ABI 核实。只记录算法、轮数分类和命中计数。返回成功时读取输出须用线程限定的返回断点，保存每次调用状态，避免递归/并发串线；不能在入口就把输出当作派生结果。未能可靠配对则标实验不可判定。
4. 候选 P 对每个库算 `K_i=PBKDF2-HMAC-SHA512(P,salt_i,256000,32)`，再执行 **verify_hmac_page1** 的算法；同时测试候选作为 direct raw key 的覆盖。若观察到其他 KDF 参数，以实际参数另分实验，不能把默认参数阴性判为不存在主密码。2 次 HMAC KDF 不算密码派生命中。支持在新候选出现时扫描所有库，包含本窗口没有打开的冷库。
5. AES 回调按具体函数签名过滤 AES/32 字节长度，再做第一页 HMAC 匹配。只算验证成功的 key 数与库覆盖数；不可把其他业务 AES key 当作 DB key。所有 KDF 比对在调试器侧进行，不在回调停住微信时长时间跑批，尽快恢复进程。
6. 匹配必须只用严格 HMAC。`match_key_hexes` 当前调用的 validate_raw_key_for_db 在 HMAC 失败后还有页头解密启发式回退，不宜原样用于本实验或未来 master 模式。
7. 内存候选使用可擦除缓冲区，结束后清零。Python bytes/str 不保证原地清零，严格秘密处理不能仅靠 del；若 Python SB API 导致不可控秘密副本，应先改成可审计的原生诊断 helper，否则不宣称满足清零要求。禁用 core dump，不写临时 key 文件或 pending，不调用现有打印 key 的 callback。
8. 先用合成 SQLCipher 4 库自检：相同密码不同 salt 全覆盖、错误密码零覆盖；独立 raw key 的合成库在 direct 路径逐库覆盖；加入一个密码控制组证明捕获/KDF 路径可用。只输出计数/布尔值。真实实验仅在该自检成功后进行。

三个窗口分别记录：启动到登录前、登录后不翻历史、保持 attach 后选最早日期并播放旧语音/打开收藏/公众号。为排除错过启动，可另做一次由调试器启动到登录的窗口（需用户明确操作现有应用，禁止修改启动设置）。调试完成必须 detach；微信卡住先 interrupt 后 detach，不强杀 LLDB 遗留暂停进程。

允许的汇总字段：`attach_ok`、`symbols_resolved_count`、各函数 `hit_count`、`encrypted_db_count`、`input_unique_count`、`raw_verified_db_count`、`best_password_verified_db_count`、`cold_verified_without_open_count`、`read_error_count`、`hmac_checked_count`、`synthetic_control_ok`。全部值为计数或布尔值。

### 2.4 判定标准

| 观察 | 可支持的结论 |
|---|---|
| 同一个 P 按正确参数对全部 N 个库严格 HMAC 成功，且包含未打开冷库 | 当前账号/版本的共同密码派生假设成立；才支持实现默认关闭的 master 模式 |
| 一个 direct key 对全部 N 库严格 HMAC 成功 | 当前账号/版本存在共享 raw key；不需再做 256000 次密码派生 |
| 部分页 key 各不相同，但某个 P 仍派生全覆盖 | 共同密码假设成立；不同页 key 不代表独立随机 |
| 各接口只见不同 raw key，候选 P 全不匹配 | 仅支持“观察到逐库 raw key”；不能证明随机独立、没有上层主密码或没有共同包装来源 |
| 无密码入口命中、只见两次 KDF、符号缺失、读取失败或覆盖不足 | 不可判定，不输出“已证明独立” |

如需证明独立生成及全量存储位置，后续必须定位微信实际生成/恢复调用路径：在获授权的调试中只记录“生成函数是否命中、是否先于逐库 set-key、恢复条目数与库匹配数”等计数。仅命中 SecRandomCopyBytes 或 SecItemCopyMatching 也不够，必须关联到已通过 HMAC 的 key，且不访问真实钥匙串内容。本轮不提供此来源的未经证实路径。

## 3. 替代建议

在 master 来源证实前，保留现有模式。把一次等待窗口安排为：登录前挂 hook → 登录 → 全局搜索并打开最早结果/日期跳到最早历史 → 播放旧语音 → 收藏和公众号。优先统计影响聊天完整性的缺口，非关键库不无限重复。覆盖是否改善需本机验证，不能承诺搜索一定打开所有分片。

可研究 Accessibility UI 自动点击日期/搜索结果以减少重复操作；须用户已有授权，不修改系统设置，不发送消息、不删除数据、不注入代码。不存在经本轮证明可直接命令微信打开任意指定冷分片的公共 API；从外部打开 SQLite 文件不会令微信提供 key。禁止通过注入调用 WCDB 打开库来替代研究。

## 4. 验证、未完成项与遗留问题

所有构建命令先执行：

```sh
source ~/.cargo/env
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release --locked
```

结果：fmt、clippy、test、release 均通过；测试共 241 项通过、0 失败、4 项 ignored（另有子进程筛选运行）；ignored 的真实环境验收未执行。仅作既有仓库回归，不代表本机假设验证。未替换或安装任何 wx 产物。

未完成/未验证：微信真实 key 生成及存储、共同密码是否存在、登录时机与符号可见性、全量覆盖、诊断回调实现及清零验收、真实 Keychain/微信/MCP 验收。交由 Claude 按上述实验验证；本次研究不声称一次取全已解决。

遗留（范围外，未修改）：`scanner/macos.rs:539–571` 的现有 hook 使用临时 keys.txt；`:694–718` 的生成 Python 脚本会构造 hex、打印 key 并保存（外层虽丢弃 stdout，仍存在秘密文本和临时文件）。这与 S1 严格无明文落盘存在差异，不能复制为新主密码捕获路径，也不能把现有 hook 当作本报告的仅计数实验。`crypto/sqlcipher.rs` 的 all_keys.json 模块注释亦属旧说明，不是微信存储位置证据。后续另立修复任务，不在研究任务顺手修改。

需要用户操作：仅本机实验附加命令含 sudo，由用户本人在系统终端执行。权限被拒绝即停止，本报告不要求重签名或修改系统设置。

建议提交信息：`docs: research cold-shard key acquisition feasibility (M6g)`。本轮不提交、不 push。
