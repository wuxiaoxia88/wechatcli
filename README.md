# wechatcli 0.9.0

面向 Agent 的 **macOS + Windows** 微信 4.x 消息读取器：单二进制 `wx`，提供 CLI 和 MCP stdio，
支持会话、联系人、群成员、消息搜索、可确认的增量同步、离线语音转写（SenseVoice）以及离线图片文字识别（系统内置 OCR）。不发送消息。

在上游 wx-cli / wx-cli-again 的读取解析能力上重构，ChatMe 仅作参考：
SQLCipher 在线只读访问加密库，不解密整库落盘；密钥进入系统安全存储（macOS Keychain / Windows DPAPI）；
空闲 ingest 只检查文件状态、不写盘；语音解码/转写与图片 `.dat` 解密/OCR 全程在内存进行，不落盘明文媒体文件。
**绝不原地重签名或修改官方微信安装文件**，完整保留微信自带截图、自动更新和系统权限。

## 要求与安装

- **macOS（Apple Silicon，微信 4.x）**：`sh scripts/install.sh`（支持 `--sign '<证书>'`）；微信升级后运行 `sh scripts/wechat-after-upgrade.sh --check` 检查。如需取钥，**切勿原地重签名 `/Applications/WeChat.app`**，请使用零修改隔离临时副本脚本 `sh scripts/macos-temp-extract.sh --run`。
- **Windows（x86_64，微信 4.x）**：在 PowerShell 运行 `.\scripts\install.ps1`；Windows 下通过标准管理员内存只读扫描取钥，**天然无需修改微信安装文件**，密钥以 Windows DPAPI 加密存储在 `~/.wechatcli/keys.dpapi`。
- 部署到另一台 Mac：按 [新 Mac 部署清单](docs/deploy-new-mac.md) 逐项执行。
- 给 AI Agent 对接：把 [Agent 对接手册](docs/AGENT_GUIDE.md) 交给 Agent 阅读。
- Rust stable（cargo/rustc）、macOS 需 Xcode Command Line Tools、Windows 需 MSVC Build Tools、Python 3（验收脚本）。
- 首次构建联网下载 Rust 依赖与 sherpa-onnx 原生静态包；查询、已安装的语音模型和系统 OCR 均可离线运行。
- 本项目仅本地源码安装，没有远程 release 或 npm 包。

在仓库根目录运行：

    xcode-select --install # 尚未安装 CLT 时，由用户手动执行
    scripts/install.sh
    # 可选：已有的代码签名证书，只签 wx
    scripts/install.sh --sign '你的代码签名证书名'

安装器默认使用 `$HOME/Library/Caches/wechatcli-target` 构建 release，可用 `CARGO_TARGET_DIR` 覆盖。
安装器先校验同目录的临时副本，再原子替换 `~/.local/bin/wx`，并停止正在运行的旧 daemon。
如 PATH 缺少该目录，请手动添加：

    export PATH="$HOME/.local/bin:$PATH"

### 首次权限和取钥（绝不修改官方微信安装文件）

#### macOS（隔离临时副本方案，保护截图与官方权限）

1. 系统设置 → 隐私与安全性 → 完全磁盘访问权限，添加系统自带“终端”，重新打开终端。
2. **切勿对 `/Applications/WeChat.app` 原地执行 `codesign`**（会破坏微信截图功能、自动更新与 TCC 权限）。
3. 先完全退出官方微信（⌘Q），运行隔离临时副本取钥脚本（取钥完成后自动删除临时副本，官方微信保持原样）：

    sh scripts/macos-temp-extract.sh --dry-run   # 预览步骤
    sh scripts/macos-temp-extract.sh --run       # 临时副本一次性取钥并自动清理
    wx keychain authorize
    wx doctor --json
    wx doctor --disk --json

#### Windows（原生无需修改微信）

Windows OCR 未经真机验证。安装脚本不提供应用包标识。请安装简体中文 OCR 语言功能，并运行 `wx ocr status --json` 检查能否创建引擎。若返回 `ocr_unavailable`，请检查包标识和语言功能。wxgf / HEVC 图片需要 PATH 中的 ffmpeg.exe，遇到 `hevc_decoder_missing` 时请安装或修复 PATH 后重启 daemon。

1. 正常登录 Windows 微信 4.x（`Weixin.exe`）。
2. 右键“终端 / PowerShell”选择“以管理员身份运行”，执行取钥：

    wx init
    # 后续查询均在普通用户终端运行
    wx doctor --json
    wx doctor --disk --json

升级或重新构建的 ad-hoc 签名可能使 macOS Keychain 授权失效，再运行
`wx keychain authorize` 并选择“始终允许”。稳定证书签名见 [开发签名](docs/dev-signing.md)。
不要将密钥或真实查询输出复制到 issue、日志或报告。

## 常用命令

    wx sessions --json -n 10
    wx contacts --json -n 10
    wx members '<群名>' --json
    wx unread --json
    wx history '<会话>' --json -n 20
    wx search '<关键词>' --in '<会话>' --json -n 20
    wx sync status --json
    wx asr install                  # 可选，独立下载并校验 SenseVoice 语音模型
    wx asr status --json
    wx voice transcribe '<会话>' '<msg_key 或 server_id>' --json
    wx history '<会话>' --transcribe --json -n 10
    wx ocr status --json
    wx ocr recognize '<会话>' '<msg_key 或 attachment_id>' --json
    wx history '<会话>' --ocr --json -n 10
    wx attachments '<会话>' --json  # 支持 --cursor 稳定翻页
    wx daemon status
    wx daemon stop

history 翻页传回上页 next_cursor：--cursor '<cursor>'。
输出包含 data、meta.complete、meta.warnings，部分接口带 next_cursor。
始终检查完整性与错误码，部分失败不能当成“成功的空结果”。

### 图片 OCR

macOS 使用系统 Vision 识别简体中文和英文，通过 VideoToolbox 在内存中解码 wxgf / HEVC。Windows 使用 Windows.Media.Ocr。微软将该 API 的桌面支持限定在具有包标识的应用，当前 PowerShell 安装路径的 OCR 可用性待真机验证。已具备运行条件时，需在「设置 → 时间和语言 → 语言 → 中文（简体）」安装「光学字符识别」语言功能。Windows 的 wxgf / HEVC 输入还需 PATH 中的 ffmpeg，帧数据只通过内存管道传输。[Microsoft Learn](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr?view=winrt-26100)

`wx ocr status --json` 显示后端、识别语言和 HEVC 解码器。`wx ocr install` 仍可在旧脚本中调用，系统 OCR 无需下载模型，`--from` 会被忽略。`wx doctor` 会提示可手动清理旧版 `~/.wechatcli/models/ocr/`。

### MCP 与同步

Agent 配置使用 /Users/<你的用户名>/.local/bin/wx 绝对路径，参数 ["mcp"]；
stdout 只承载协议内容。Claude Code、Codex 等示例见
[接入文档](docs/integrations.md) 与 [Agent skill](SKILL.md)。
CLI 和 MCP 通过 Unix socket 连接同一个按需启动的 daemon，不安装 launchd。

    wx sync pull --consumer my-agent --limit 100 --json
    # 处理 data，持久保存结果，按消息 key 去重，再确认 next_cursor
    wx sync ack --consumer my-agent --cursor '<next_cursor>' --json

未 ack 可重拉，至少一次语义；也支持 --after '<cursor>' 自管游标。
首次按当前库建立基线，不回灌历史；历史用 history，
或首次执行 wx sync baseline --backfill-days 7 --json。
`cursor_expired` 表示落后于裁剪点。账号或 journal epoch 不匹配会返回
`invalid_cursor`。恢复步骤见 [Agent 对接手册](docs/AGENT_GUIDE.md#64-异常恢复)。

## 隐私、磁盘与限制

~/.wechatcli/ 白名单：config.json、state.db（含 -wal/-shm）、logs/、models/、
daemon.pid、daemon.sock、daemon.lock、quota.lock、daemon.status、Windows 的 keys.dpapi、
旧版 sudo 取钥路径的临时文件 pending_keys.json。
临时副本脚本通过进程管道将密钥直接交给普通用户导入 Keychain。
旧路径的明文文件迁移成功后删除，失败时保留。若 wx doctor 报告残留，
运行 wx keychain authorize 重试。账号变更时先确认旧密钥不再需要，再删除该文件。

日志最多 20 MiB；journal 每账号默认最多 50 万行（`sync.journal_limit`）；模型约 230 MB，独立下载，
权重采用 FunASR 模型许可，不随程序分发。除模型外默认总配额 200 MiB，
超限先回收日志再拒绝写入。转写只缓存文本与元数据，不写音频中间文件。
wx doctor --disk --json 检查白名单和配额。
所有读取使用只读 SQLCipher、query_only=ON、temp_store=MEMORY；
微信目录唯一可能产生的文件是 SQLite 读 WAL 所需 -shm。
用户主动 extract/export 的输出写在指定位置，需自行保护。

已知限制：

- 公众号 biz_message 分片可能缺钥：全局查询/状态报告不完整；
  私聊/群聊跳过无关公众号分片，同步会提示公众号消息未同步。
- SNS 无效 XML 或缺少 TimelineObject 时保留回退结果，并附上 `sns_unsupported_format` 条目提示。
  `sns_counts` 示例可输出逐类失败行数，真实数据库原因需本机诊断。
- 撤回检测限于活跃表最近默认 50 行；更早原地修改可能无法发现。
- 支持本机 macOS（Apple Silicon）和 Windows（x86_64）的微信 4.x。Linux 和微信 3.x 不在支持范围内。
- macOS 上升级 ad-hoc 签名的 wx 后，可能需要重新授权钥匙串访问。
- 首次构建与模型安装联网；测试使用合成库，真实数据与 Keychain 测试默认忽略。

## 验收与 24 小时观测

Claude 在本机执行（选微信无新消息的稳定时段；源文件变化会导致严格验收失败）：

    python3 scripts/acceptance.py "$HOME/.local/bin/wx" --chat '<会话>' --group '<群>' --voice-message '<该会话语音 msg_key 或 server_id>'
    python3 scripts/disk_watch.py --output /tmp/wechatcli-disk-24h.jsonl
    # 立即采样，再间隔一分钟采样，总计三次
    python3 scripts/disk_watch.py --interval-minutes 1 --samples 3 --output /tmp/wechatcli-disk-short.jsonl

acceptance 覆盖 doctor、白名单、有限查询、CLI/MCP sync pull/ack、MCP 所有工具。
有模型必须提供语音标识并完成转写；无模型仍验证 transcribe_voice 错误契约。
不会自动取钥、安装模型、重置同步或导出真实附件。
仅由缺钥造成的缺口单列在 `known_key_gaps` 中，可与退出码 0 同时出现。
其他失败、无法通过的协议检查和配额问题计入 `failure_count`。
输出仅统计与错误码，例如（示意，非本机实测）：

    {"command":"history","count":5,"complete":true,"error_code":null,"exit_code":0,"seconds":0.12}
    {"failure_count":0,"exit_code":0}
    {"sample_count":3,"quota_failure_count":0,"exit_code":0}

disk_watch 默认每 60 分钟采样，持续 24h（含初始样本共 25 次），记录各白名单项大小、
总量、白名单外数量与 journal 行数。默认输出系统临时文件 wechatcli-disk-*.jsonl，
也可指定不存在的路径。拒绝输出到数据目录，不遍历符号链接。
读取活动 WAL 可能由 SQLite 更新 -shm；观测脚本不用于证明 D4 零写入。
D4 由合成回归测试验证，真实 24h 观测仍需本机执行。

## 卸载与开发

    scripts/uninstall.sh --dry-run    # 只列清单
    scripts/uninstall.sh --keep-data  # 确认停止 daemon 后只删二进制
    scripts/uninstall.sh              # 每项确认：二进制、数据目录、Keychain 条目

不触碰微信文件。数据删除不可恢复；钥匙串锁定时需解锁并在“钥匙串访问”核查。
完整卸载只在 dry-run 模式验收。

    export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test --offline
    cargo build --release --locked
    python3 -B scripts/test_acceptance.py

默认 target 路径含空格会影响 vendored OpenSSL。
如需仓库内产物，先复制到目标目录中的临时文件，校验后用 `mv -f` 原子替换。旧的 `/tmp/wechatcli-target` 可手动删除。
[架构](docs/ARCHITECTURE.md) · [第三方许可](THIRD_PARTY_NOTICES.md)
项目有公开 GitHub 仓库 `wuxiaoxia88/wechatcli`（源码公开，因此提交内容同样不得含隐私数据）；Codex 不提交、不 push，提交和推送由 Claude 在用户要求时执行；没有公开 release / npm 发布；refs/ 只读，不进入构建产物。
