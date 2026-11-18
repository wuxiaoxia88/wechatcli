# wechatcli 0.7.0

面向 Agent 的 macOS 微信消息读取器：单二进制 wx，提供 CLI 和 MCP stdio，
支持会话、联系人、群成员、消息搜索、可确认的增量同步和离线语音转写。不发送消息。

在上游 wx-cli / wx-cli-again 的读取解析能力上重构，ChatMe 仅作参考：
SQLCipher 在线只读访问加密库，不解密整库落盘；密钥进入 macOS Keychain；
空闲 ingest 只检查文件状态、不写盘；语音解码与识别在内存进行。
普通查询可能更新必要状态或日志，“空闲零写入”指 daemon 无新消息时的 ingest 循环。

## 要求与安装

微信升级后恢复：在系统自带“终端”运行 `sh scripts/wechat-after-upgrade.sh --check`；本人使用 `--fix` 逐步确认，详见 [部署清单](docs/deploy-new-mac.md#2-系统权限与微信重签名你在新-mac-上做)。

部署到另一台 Mac：按 [新 Mac 部署清单](docs/deploy-new-mac.md) 逐项执行。
给 AI Agent 对接：把 [Agent 对接手册](docs/AGENT_GUIDE.md) 交给 Agent 阅读。

- macOS、微信 4.x 已安装且已登录。主要验收平台为 Apple Silicon。
  安装器接受 arm64/x86_64，Intel 的取钥和语音原生库仍需独立本机验收。
- Rust stable（cargo/rustc）、Xcode Command Line Tools、Python 3（验收脚本）。
- 首次构建联网下载 Rust 依赖与 sherpa-onnx 原生静态包；查询与已安装模型识别离线运行。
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

### 首次权限和取钥

以下由用户在本机 GUI 终端执行，安装器只打印指引。

1. 系统设置 → 隐私与安全性 → 完全磁盘访问权限，添加终端，重新打开终端。
2. 检查微信签名（命令如下）。Hardened Runtime 可能阻止内存读取与 LLDB hook。
   如果取钥被阻止，可以退出微信后决定是否重签名。
   这会替换官方签名，降低代码完整性保障，可能影响更新、权限和启动；
   **恢复方法是从 App Store 或微信官网下载并重新安装官方微信**。
   不需要关闭 SIP，不建议修改 TCC 数据库。
3. 重新打开微信并登录，提取密钥，再用普通用户授权 Keychain。

    codesign -dv /Applications/WeChat.app 2>&1

    # 可选且有上述风险；用户手动执行，先退出微信
    sudo codesign --force --deep --sign - /Applications/WeChat.app

    # 首次提取
    sudo "$HOME/.local/bin/wx" init
    # 后续命令均使用普通用户
    "$HOME/.local/bin/wx" keychain authorize
    wx doctor --json
    wx doctor --disk --json

内存扫描未命中时，可使用 LLDB hook 捕获数据库打开时的密钥：

    sudo "$HOME/.local/bin/wx" key extract --hook-seconds 120
    wx keychain authorize

已打开的数据库不会重新触发 hook：先停留在微信登录界面，启动提取，看到“LLDB 正在附加，等待 120s（到期自动 detach）…”后再登录；
该提示仅表示子进程已启动，若随后报告附加错误，需处理后重试。
必要时在等待期间打开相关会话。不要假定 SSH 与本机终端的取钥权限相同。
升级或重新构建的 ad-hoc 签名可能使 Keychain 授权失效，再运行
wx keychain authorize 并选择“始终允许”。稳定证书签名见
[开发签名](docs/dev-signing.md)。
keychain_auth_required 需授权；keychain_timeout 需检查登录钥匙串是否解锁。
不要将密钥或真实查询输出复制到 issue、日志或报告。

## 常用命令

    wx sessions --json -n 10
    wx contacts --json -n 10
    wx members '<群名>' --json
    wx unread --json
    wx history '<会话>' --json -n 20
    wx search '<关键词>' --in '<会话>' --json -n 20
    wx sync status --json
    wx asr install                  # 可选，独立下载并校验模型
    wx asr status --json
    wx voice transcribe '<会话>' '<msg_key 或 server_id>' --json
    wx history '<会话>' --transcribe --json -n 10
    wx attachments '<会话>' --json
    wx daemon status
    wx daemon stop

history 翻页传回上页 next_cursor：--cursor '<cursor>'。
输出包含 data、meta.complete、meta.warnings，部分接口带 next_cursor。
始终检查完整性与错误码，部分失败不能当成“成功的空结果”。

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
daemon.pid、daemon.sock、实现所需 daemon.lock、daemon.status、
root 提取后等待迁移的 pending_keys.json。
pending_keys.json 是既有 sudo 取钥交接机制的临时敏感文件，不是长期存储；
普通用户成功迁移到 Keychain 后删除，失败时保留以便重试。

日志最多 20 MiB；journal 默认最多 50 万行；模型约 230 MB，独立下载，
权重采用 FunASR 模型许可，不随程序分发。除模型外默认总配额 200 MiB，
超限先回收日志再拒绝写入。转写只缓存文本与元数据，不写音频中间文件。
wx doctor --disk --json 检查白名单和配额。
所有读取使用只读 SQLCipher、query_only=ON、temp_store=MEMORY；
微信目录唯一可能产生的文件是 SQLite 读 WAL 所需 -shm。
用户主动 extract/export 的输出写在指定位置，需自行保护。

已知限制：

- 公众号 biz_message 分片可能缺钥：全局查询/状态报告不完整；
  私聊/群聊跳过无关公众号分片，同步会提示公众号消息未同步。
- SNS 无效 XML 或缺少 TimelineObject 时保留回退结果，并以 `sns_unsupported_format` 标记不完整；不会静默视为成功。
  `sns_counts` 示例可输出逐类失败行数，真实数据库原因需本机诊断。
- 撤回检测限于活跃表最近默认 50 行；更早原地修改可能无法发现。
- 仅本机 macOS 微信 4.x，不支持 Windows/Linux 或微信 3.x。
- ad-hoc 升级后可能需重新授权；取钥可能需重新 hook 登录。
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
项目有私有 GitHub 远程 `wuxiaoxia88/wechatcli`；Codex 不提交、不 push，提交和推送由 Claude 在用户要求时执行；没有公开 release / npm 发布；refs/ 只读，不进入构建产物。
