# M6g：冷分片密钥一次取全的可行性研究

前置：M6f 已提交（HEAD `608ab8d`）。先读 `AGENTS.md`、`docs/ARCHITECTURE.md`（尤其第 3 节硬约束）、`docs/deploy-new-mac.md` 第 3 节。

## 背景（真实部署数据，2026-11-13，第二台 Mac，微信 4.2.0）

- 共 34 个加密库。内存扫描在 4.1.15 上命中 0 个，在 4.2.0 上命中 0～6 个。
- LLDB hook（`crates/wx-core/src/scanner/macos.rs`，hook CommonCrypto 的 `CCCryptorCreate` 等）只有在某个库**被打开的那一刻**，才能捕获该库的 32 字节 AES key。
- 冷分片（`message_1…N`、`media_0`）要等用户在 hook 等待期间翻到很早的聊天记录才会打开。第二台 Mac 跑了 4 轮、累计约 20 分钟人工操作，关键缺口才从 11 降到 0。`favorite.db`、`biz_media_0.db` 至今没抓到。

**目标：找到一种方式，在一次登录（或一次短时间等待）内拿到全部库的密钥，不再依赖人工翻旧记录。**

## 1. 研究问题

阅读 `refs/wx-cli-again`、`refs/ChatMe`（只读）和本仓库 `crates/wx-core/src/scanner/`，回答下列问题，结论写进报告。每条注明依据（代码位置或公开资料），并标明“确定”还是“推断”：

1. 微信 4.x（WCDB + SQLCipher 4）每个库的 32 字节 key 是怎么来的？
   - 是“同一个主密码 / 原始 key + 各库 salt”经 PBKDF2-HMAC-SHA512（SQLCipher 4 默认 256000 次）派生，还是每个库各有一个独立随机的 key？
   - 现在 hook 抓到的是派生后的 key，还是 raw key（`x'<64 hex key><32 hex salt>'` 形式，其中 salt 为文件头 16 字节）？
2. 如果存在共同的主密码，它在进程里**什么时候出现**、经过哪些函数？候选包括：`sqlite3_key` / `sqlite3_key_v2`、`CCKeyDerivationPBKDF`、WCDB 的 `setCipherKey` 一类、SQLCipher 的 `sqlcipher_codec_ctx_set_pass`。能不能在登录阶段 hook 一次就抓到？
3. 如果每个库的 key 互相独立（随机生成后另存），那它们存在哪里（某个 key 表、配置库、钥匙串）？能不能在登录时一次性读到？
4. `refs/` 里有没有已经实现“一次取全”的方案？如果有，说明原理，以及与我们约束（不落盘解密、只读、不改微信）的兼容性。

## 2. 实现（仅在研究结论支持时做）

如果第 1 节确认存在可以一次捕获的主密码 / raw key 来源：

- 增加实验性取钥模式（例如 `wx key extract --hook-mode master`），默认**不启用**，保留现有模式不变。
- 捕获到主密码后，对每个库：读文件头 16 字节 salt，在内存里派生候选 key，**只用第一页 HMAC 校验**（复用现有 `match_key_hexes` 一类逻辑）是否正确。校验通过的才写入 pending/钥匙串，流程与现有取钥相同。
- **严禁**把任何解密后的数据库内容写入磁盘，主密码也不得落盘或进日志（只在内存中使用，用完清零）。终端输出只给计数，例如“派生 34 个，校验通过 x 个”。
- 合成测试：用代码生成合成 SQLCipher 4 库，使用已知主密码与不同 salt，验证派生加 HMAC 校验能匹配全部库；错误主密码一个都不匹配。依赖真实进程的测试标 `#[ignore]` 并写明运行方式。

如果研究结论是“各库 key 独立、无法一次取全”：**不写实现代码**，只交报告，并给出替代建议。例如：能否通过程序化触发微信打开历史分片（不改微信、不注入代码的前提下），或者把人工步骤压缩到最少。

## 3. 本机实验设计（必须给出）

你在沙箱里没有真实微信，所以报告里要写一份**给 Claude 在本机执行的实验步骤**，用来验证你的关键推断。要求：

- 只输出计数、布尔值和函数是否命中，不打印任何密钥、密码、salt 原值或聊天内容；
- 能区分“主密码派生”和“各库独立”这两种假设；
- 写明需要 sudo 的步骤（由用户在系统“终端”App 执行）和预计耗时。

## 4. 约束

- 遵守 `docs/ARCHITECTURE.md` 第 3 节全部硬约束（D1–D6、S1–S2）。若任何方案需要把解密库落盘，停下来，只写进报告。
- `refs/` 只读，不修改、不提交。
- 不执行 sudo，不重签名微信，不访问真实微信数据和钥匙串。
- 版本号保持 0.7.0。

## 5. 验收与交付

- 若有代码改动：`export CARGO_TARGET_DIR=/tmp/wechatcli-target`，`source ~/.cargo/env`；`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 全部通过，`cargo build --release --locked` 成功。
- `docs/reports/M6g.md`：研究结论（逐条回答第 1 节）、是否实现及原因、第 3 节本机实验步骤、未验证项、建议提交信息。不要提交，不要 push。
