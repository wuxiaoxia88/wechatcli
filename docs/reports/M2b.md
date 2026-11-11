# M2b 执行报告

## 完成内容

- Keychain 改为 service `wechatcli`、account 为账号目录 SHA-256 hash 的单个 generic password；JSON 保存 `version: 1`、`wechat_version` 与 `keys`。新密钥覆盖同路径，其他路径保留。
- 兼容 M1b 索引及逐库条目：终端在读取旧索引之前提示“即将迁移，可能出现多次钥匙串授权，请选择‘始终允许’”；完整读取、写入单条目、读回校验后，才删除旧条目及索引。中途删除失败可以重试；已存在的新条目优先，避免重试覆盖较新的密钥。原有待迁移文件仍只在校验成功后删除。
- daemon 与 stdin/stdout 均非 TTY 的进程在 Keychain 操作前关闭用户交互。`errSecInteractionNotAllowed` 映射为 `keychain_auth_required`，附任务书要求的 authorize hint；读取、写入和删除均有独立线程 10 秒超时保护，生产 `load_keys` 另有整次读取的 10 秒保护。
- 增加 `wx keychain authorize`，要求终端交互；成功打印“已授权”及重新编译或升级后可能再次授权的说明。`wx doctor` 跳过启动迁移，并以非交互方式检查钥匙串，区分可访问、需要授权、条目不存在及其他具体错误。
- 前台先以 `flock` 预留 `daemon.lock`，再在子进程 pre-exec 阶段传递同一文件描述符；daemon 全生命周期持锁。其他启动请求等待已有启动，最多 15 秒，不重复 spawn；直接运行的第二个 daemon 也立即退出。锁文件永久保留，不通过 unlink 解锁。
- daemon 在锁内执行磁盘初始化、交互策略设置、密钥迁移与数据库初始化。初始化失败原子写入 `daemon.status`，前台每 50ms 读取并保留结构化错误码及 hint。PID 由 daemon 自己写入；失败清理 socket/PID；前台回收其启动的子进程。锁与状态文件已加入磁盘白名单。
- 新增 `docs/dev-signing.md` 与 `scripts/dev-sign.sh`。脚本仅调用规定的 codesign 命令，不创建证书、不修改系统设置、不签名微信。移除了 daemon 的账号数据目录日志。

## 分步验证

按存储迁移、非交互访问与 CLI、单实例/握手、迁移失败与超时测试、启动流程整理、跨进程锁验证逐步推进；每步运行 `cargo test`。开发中发现的锁释放测试竞态、测试类型推断与 clippy 模块顺序问题均已修复，并在后续步骤重跑通过。

最终命令（每次 cargo 均设置目标目录）：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
sh -n scripts/dev-sign.sh
git diff --check
```

结果：全部通过。全量测试：CLI 8 passed；core 164 passed、1 ignored；daemon 3 passed；doc tests 通过。core 的子进程锁测试另外启动一个测试子进程（1 passed，不重复计入总数）。合计 175 个常规测试通过，1 个真实 Keychain 测试保持 ignored。

新增测试验证：单条目合并与账号隔离；旧条目迁移、写入/读回失败时保留源数据、部分删除后重试；10 秒保护的短时等价测试及错误码；五路竞争只有一个锁持有者；父进程关闭描述符后子进程仍持锁、退出后释放；模拟启动失败序列化后在两秒内返回原始 `keychain_auth_required` 与 hint；等待已有启动的客户端不另起实例。

未访问真实微信数据或登录钥匙串；未创建真实 Unix socket；未执行 sudo、签名、提交或 push；未修改 refs/；未生成明文数据库或音频中间文件。

## 未完成项 / 未验证

真实 Keychain 的授权弹框、旧条目迁移后实际条目数量、重编译后的授权失效行为、真实库查询、五个实际 CLI 并发只产生一个 daemon、失败时实际耗时与残留进程检查，均为**未验证**，由 Claude 本机执行。当前的两秒错误传播测试注入了启动状态，不代表已验证 macOS Keychain 的实际返回时间。

## Claude 本机验收步骤

在普通用户本机终端执行；不要将钥匙串值、账号标识、聊天内容或原始查询响应复制进报告。

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo build --release
mkdir -p target/release
rm -f target/release/wx
cp /tmp/wechatcli-target/release/wx target/release/wx
target/release/wx daemon stop
target/release/wx keychain authorize
target/release/wx doctor --json
python3 scripts/m1a_acceptance.py
```

首次 authorize 可能出现多次旧条目授权，选择“始终允许”。在“钥匙串访问”中确认该账号仅剩一个 `wechatcli` 条目，旧逐库项与 `__index__` 消失；不要导出密码值。再次 authorize 应只涉及单账号条目。

停止 daemon 后并发执行五个 CLI，响应只在内存解析，输出仅汇总：

```sh
target/release/wx daemon stop
python3 - <<'PY'
import json
import subprocess
from concurrent.futures import ThreadPoolExecutor

def run(_):
    p = subprocess.run(['target/release/wx', 'sessions', '--json'], capture_output=True)
    value = json.loads(p.stdout)
    return p.returncode == 0 and 'error' not in value

with ThreadPoolExecutor(max_workers=5) as pool:
    results = list(pool.map(run, range(5)))
print({'commands': len(results), 'successful': sum(results)})
PY
pgrep -x wx
target/release/wx daemon stop
pgrep -x wx
```

确认五个命令成功，结束后只有一个 daemon PID，stop 后无残留（验收期间不要运行其他 wx 命令）。

为验证重新编译后的行为，先停止 daemon，做一次确实改变二进制内容的本机构建并按上述 rm/cp 步骤替换；暂不执行 authorize，也不要使用稳定证书签名。捕获 `wx sessions --json` 的 stdout/stderr 到内存，确认两秒内返回 `keychain_auth_required` 及 hint，而非 `daemon_unavailable`，并确认无残留 daemon。随后在终端运行 authorize，再执行验收脚本。仅重建完全相同产物未必改变签名。

可选稳定签名按 `docs/dev-signing.md` 由用户创建证书后执行，实际跨编译授权保持情况**未验证**。真实 Keychain 合成条目往返测试可单独运行：

```sh
export CARGO_TARGET_DIR=/tmp/wechatcli-target
cargo test -p wx-core real_keychain -- --ignored
```

## 遗留问题

- 独立线程超时不能取消已经进入 macOS Security API 的系统调用；调用方按时返回，CLI/daemon 失败退出后系统回收线程。没有尝试以其他方式绕过沙箱。
- `daemon.status` 需要数据目录可写；目录本身不可写时无法持久化失败握手，前台的锁/目录预检会直接返回错误。状态仅存结构化错误，不存密钥或查询正文。
- 架构明确只支持 macOS；本次未验证 Windows/Linux 构建。

## 建议提交信息

`fix: consolidate Keychain storage and serialize daemon startup`

未提交，由 Claude 本机验收后提交；不要 push。

## Claude 本机验收（2026-11-12）

- fmt / clippy / test 复跑全绿。
- 验收中修正两处（Claude 直接修改 `keystore.rs`）：
  1. 真机上禁用交互且签名不匹配 ACL 时返回 `-25293 errSecAuthFailed`（而非 `-25308`），一并映射为 `keychain_auth_required`；其他钥匙串错误在 `details.os_status` 中带出系统状态码。
  2. 10 秒超时也作用于交互式 `wx keychain authorize`，用户逐个点 15 个迁移弹框时超时退出、迁移未发生。改为：非交互进程 10 秒，交互终端 300 秒。
- 重编译后未授权：后台 daemon 0.9 秒内返回 `keychain_auth_required` 及 hint，无残留进程。
- 迁移：用户授权后钥匙串只剩 1 个 `wechatcli` 条目，旧逐库条目与 `__index__` 已删除；doctor “钥匙串访问”通过。
- 并发 5 个 `sessions --json`：全部成功，只产生 1 个 daemon，stop 后 0 残留。
- 真实库验收：sessions / history / 游标翻页 / search / new-messages 正常，源目录无变化、无 cache。**发现 M2 遗留缺陷**：`contacts` 等 8 个命令的 CLI 仍按旧字段取值，静默返回空数组；验收脚本白名单未含 `daemon.lock`/`daemon.status`。转 M2c 修复。
