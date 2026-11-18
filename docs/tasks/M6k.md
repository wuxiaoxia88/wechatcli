# M6k：M6j 待审清单第一组（7 项）

前置：HEAD `a5441a3`。先读 `AGENTS.md`、`docs/ARCHITECTURE.md`（第 3 节硬约束）、`docs/reports/M6j.md`（B 类表与末尾补充）。用户已批准以下 7 项，其他 B 类条目不在本任务范围内。

**构建目录**：本任务起改用 `~/Library/Caches/wechatcli-target`（见第 1 项）。构建前执行 `export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"` 和 `source ~/.cargo/env`；沙箱已允许写该目录。首次构建会重新下载 sherpa-onnx 预编译库，需要联网。

## 1. 构建目录移出 `/tmp`

现状：`CARGO_TARGET_DIR=/tmp/wechatcli-target` 写在 `scripts/install.sh`、`CLAUDE.md`、`AGENTS.md`、`README.md`、`docs/` 多处。macOS 会定期清理 `/tmp` 中的旧文件、但保留目录，导致 sherpa-onnx 缓存“目录在、库文件没了”；`sherpa-onnx-sys` 的 build.rs 只判断目录是否存在，于是链接失败（2026-11-18 实际发生）。

要求：

- 统一改为 `$HOME/Library/Caches/wechatcli-target`。全仓库搜索 `wechatcli-target` 并逐处更新：脚本、`CLAUDE.md`、`AGENTS.md`、`README.md`、`docs/`（`docs/tasks/`、`docs/reports/` 历史文件不改）。
- `scripts/install.sh` 支持用环境变量 `CARGO_TARGET_DIR` 覆盖；不设置时用新默认值。
- 在 `install.sh` 构建前加一道检查：如果 `<target>/sherpa-onnx-prebuilt/<版本目录>/lib` 存在但里面没有 `.a` 文件，说明缓存已损坏，打印提示并删除该空目录，再执行 `cargo clean -p sherpa-onnx-sys --release`，让构建重新下载。只删除这一个确认为空的缓存目录。
- `README.md` 加一句说明：旧的 `/tmp/wechatcli-target` 可以手动删除。

## 2. `new-messages` / `watch` 自动确认可能越过未处理的事件

现状（见 M6j B 类第 2 条）：`new-messages` 在服务端先 ack 再输出；`watch` 在输出后 ack。两者都会把 `meta.complete=false` 或 `message=null` 的事件一起确认掉，事件就此永久跳过。

要求：

- 自动确认只推进到“可以安全确认”的位置为止：
  - **暂时性问题**（缺密钥、分片读取失败、`partial_read_failed` 等查询级问题，修好后能读到）：在第一个受影响的事件之前停止确认；本次输出中带上 warning，说明还有未确认的事件，下次调用会重新拿到它们。
  - **永久性问题**（`message_missing`：源行已删除，以后也读不到）：可以确认越过，但必须在输出中保留该事件及其 warning，不能悄悄吞掉。
  - 撤回事件照常确认。
- `new-messages` 改为先生成输出、再确认（服务端仍在同一次请求内完成，但确认位置按上一条规则计算）。如果改动涉及 IPC 字段，用 `serde(default)` 保持旧客户端兼容。
- 不改变 `sync pull` / `sync ack` 的手动语义。
- 合成测试：构造“正常、缺密钥分片中的事件、正常”三段事件，断言确认位置停在缺密钥事件之前，下次调用仍能拿到它；构造 `message_missing` 事件，断言它被输出、被确认，且带 warning。
- 更新 `docs/AGENT_GUIDE.md` 第 6 节与 `SKILL.md` 中对这两个命令确认行为的描述。

## 3. `install.sh` 先删旧程序再复制

现状：`rm -f ~/.local/bin/wx` 后再 `cp`；复制失败时旧程序也没了。（先删再复制的原因是：原地覆盖正在使用的二进制会被 macOS 以 SIGKILL 终止。）

要求：

- 改为：复制到同目录的临时文件（例如 `~/.local/bin/.wx.new.$$`）→ `chmod +x` → 用新文件运行 `--version` 校验；如果带了 `--sign`，再执行 `codesign -v` 校验 → 用 `mv -f` 原子替换。rename 会换成新的 inode，同样能避开 SIGKILL 问题。任何一步失败都删掉临时文件，旧程序保持不动，并以非 0 退出。
- 替换成功后，如果 daemon 在运行，执行 `wx daemon stop`，让下次调用启动新版本；打印一行说明。
- 同步更新 `CLAUDE.md`、`AGENTS.md`、部署清单里“先 rm -f 再复制”的约定说明：手动替换时也推荐“复制到临时文件再 mv”。
- 补一个 shell 层面的测试（可以用临时 HOME、伪造的 cargo 或 wx），覆盖校验失败时旧程序保留、成功时被替换两种情况。

## 4. 公众号推送 XML 无法提取文章时被静默跳过

现状：M6j 返工后，公众号 XML 完全无法提取出文章时，不产生任何提示。如果那条推送本来就是文章，就等于悄悄丢了数据，违反 S2。

要求：

- 先从代码和合成数据弄清楚：`biz_message` 表里有哪些消息类型，哪些本该包含文章（例如 appmsg 图文推送），哪些本来就不是文章（系统通知、卡片等）。
- **本该包含文章、却提取不出任何文章**的推送：返回 `complete=false`，带 warning（可以新增 `biz_article_unparsed`，source 为相对库路径），并在 warning 里给出跳过的条数。**本来就不是文章**的类型继续跳过，并在代码注释里写明依据。
- 合成测试覆盖这两种情况。在报告里写明判断依据；无法从代码确定的地方，写“推断，需真机验证”。

## 5. MCP 空闲 stdin 压测偶发超时

现状：M6j 返工期间，MCP 空闲 stdin 相关的压力测试 50 次中有 1 次超时。M6i 修复的是 `mcp_no_followup::status_without_followup_input` 的目录清理竞争，这是另一个现象。

要求：先确认是哪个测试、在什么条件下超时，再找到根因并修复，不要靠加大超时或重试来掩盖。修复后连续运行该测试至少 100 次全部通过，在报告里给出命令和结果。如果根因在测试本身（例如等待条件写错），就改测试；如果在 `mcp_stdio.rs`，就改实现并补回归测试。

## 6. 部分搜索测试只覆盖测试专用的旧实现

现状：多个搜索测试调用只在测试中编译的 `search_in_table`（以及 `query_messages_conn`）；生产路径是 `page::messages_page`。

要求：逐个比对这些旧测试的断言（发送人、复合类型、格式化文本、压缩内容等），把它们迁移到生产路径上（通过 `messages_page` 或公开的查询函数）。确认生产路径已有等价覆盖后，删除只在测试中编译的旧辅助实现。报告中列出每个旧测试迁移到了哪里。如果迁移过程中发现生产路径行为与旧实现不同，不要改生产行为，在报告中列出交给 Claude 判断。

## 7. 配置里遗留的 `decrypted_dir`

现状：`decrypted_dir` 仍是公开配置字段，并由 `init` 写入，但全仓库没有任何生产代码使用它，容易让人以为存在明文缓存。

要求：`init` 不再写入这个字段；读取时继续兼容，旧配置里有这个字段时不报错，直接忽略（用 `serde(default)` 或 `skip_serializing`）。`config.example.json`、文档中如有提及，一并删除。补测试：含该字段的旧配置能正常加载；新写出的配置里不含该字段。

## 约束

- 遵守 `docs/ARCHITECTURE.md` 第 3 节。不访问真实微信数据或钥匙串，不执行 sudo。`refs/` 只读。版本号保持 0.7.0。
- 只做以上 7 项；发现的其他问题写进报告的“遗留问题”。

## 验收与交付

- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 全部通过，`cargo build --release --locked` 成功；`python3 -B scripts/test_acceptance.py`、`python3 scripts/test_wechat_after_upgrade.py`，以及新增的 install 测试通过。
- `docs/reports/M6k.md`：逐项说明改动、设计取舍、测试命令与结果、未验证项、建议提交信息。不要提交，不要 push。

## 返工一：公众号“无法提取文章”的真机诊断工具

真机结果：`wx biz-articles` 报 `biz_article_unparsed`，“8 条公众号推送无法提取文章”，`complete=false`，端到端验收因此失败 1 项。需要判断这 8 条是真正的图文推送（数据确实丢失，警告正确），还是不该算作图文的推送（判定条件过宽，属于误报）。

要求：

- 新增 `crates/wx-core/examples/biz_unparsed_shapes.rs`，复用 `biz.rs` 的判定逻辑，只处理被判为 `biz_article_unparsed` 的推送。对每条**只输出结构**：
  - 低 32 位类型、appmsg 子类型（`<type>` 数值）；
  - XML 能否解析；
  - 去重后的标签路径骨架（例如 `msg/appmsg/mmreader/category/item`），以及每个路径的出现次数；
  - `item` 数量；每个 item 下有哪些子标签名、哪些子标签为空（只给标签名和“空/非空”）。
- **绝对不能输出**任何文本内容、属性值、URL、标题、账号名、gh_ id、时间戳或 wxid。只允许输出标签名、计数、布尔值和类型数值。按“结构签名”分组输出，每组给出条数。
- 运行方式与 `examples/sns_counts.rs` 一致（读取配置和钥匙串，在线只读打开数据库，不落盘）。在报告里写明本机运行命令。
- 补一个合成测试，确认该工具的输出里不会出现文本内容。
- 不修改 `biz.rs` 的判定逻辑；等 Claude 在真机上看过结构后再决定。在 `docs/reports/M6k.md` 追加“返工一”一节。不要提交。

## 返工二：公众号通知类推送（依据真机结构诊断）

Claude 用 `biz_unparsed_shapes` 在真机上跑了诊断，结论是 8 条全部同一类结构：

- `base_type=49`、`appmsg_type=5`，XML 可以解析，`msg/appmsg/mmreader/category/item` 存在且只有 1 个 item；
- `mmreader` 下另有 `template_header`、`template_detail`、`notify_msg`、`publisher`、`forbid_forward`；
- item 中 `title`、`digest`、`pub_time`、`del_flag`、`itemshowtype` **有值**；`url`、`shorturl`、`longurl`、`cover`、`summary` **为空**。

判断：这些是公众号的**通知 / 模板类推送**，有标题和摘要，但没有可以打开的文章链接。现有解析要求“标题 + 链接”才算文章，于是把它们丢掉了，再按 M6k 第 4 项报成 `biz_article_unparsed`，属于误报。

要求：

1. 解析 mmreader item 时，**有标题、但链接为空**的条目也作为结果返回：`url` 为空字符串，`cover_url` 照旧（可以为空），`digest`、时间等字段照常填写。不新增字段，不改变 schema。
2. `biz_article_unparsed` 只在一条图文推送中**连一个带标题的 item 都提取不出来**时才产生（保持 `complete=false` 和条数统计）。
3. 合成测试：用上面描述的结构（`template_header`、`template_detail`、`notify_msg`，item 有 title/digest/pub_time，url 为空）构造夹具，断言它作为一条 `url` 为空的结果返回、`complete=true`；另构造 item 中连 title 都没有的图文推送，断言仍然产生 `biz_article_unparsed`。
4. 文档：`docs/AGENT_GUIDE.md` 中 biz-articles 相关位置（3.2 节表格或 5.10 节）补一句“`url` 为空表示通知 / 模板类推送，没有可打开的文章链接”，`SKILL.md` 同步。
5. `biz_unparsed_shapes` 诊断工具保留，并在 `docs/reports/M6k.md` 里写明：本机运行时需要用与 wx 相同的证书和 identifier 签名（`codesign --force --sign <SHA-1> --identifier com.wechatcli.wx <文件>`），否则读不了钥匙串。
6. 在 `docs/reports/M6k.md` 追加“返工二”一节。不要提交。
