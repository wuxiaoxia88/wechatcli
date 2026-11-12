# M4 ASR 选型（2026-11-12）

先完成本调研，再实现。没有读取真实语音或真实数据库。

## SILK

| 候选 | 许可和维护情况 | 构建与内存接口 | 结论 |
|---|---|---|---|
| Skype SILK SDK 1.0.9 / Tencent 容器 | Skype BSD 三条款式许可，含不授予专利权声明；老的稳定 C 参考实现 | C 编译为静态库；SDK 直接接受内存 packet | 可用，须保留底层许可 |
| silk-rs 0.2.0 | Rust MIT + SDK 上述许可；发布版本较老 | cc + bindgen，静态 C；Vec 输入输出 | 未选：源码只调用一次 Decode，未循环 moreInternalDecoderFrames |
| silk-v3-sys 0.1.0 | MIT 绑定 + SDK 许可，较老的裸绑定 | cc + bindgen；需要自行管理 FFI 状态 | 可用但增加 unsafe 维护量 |
| silk-codec 0.3.1 | MIT 绑定 + SDK 许可；当前发布版有 builder、截断检查和内部帧循环 | cc + bindgen，禁用 ffmpeg；decode(&[u8]) -> Vec<i16>，编码器也完全内存 | **选用，固定版本** |
| rust-silk 0.1.4 | BSD-3-Clause，近期发布 | cc 静态 SDK，但仅提供命令行 binary | 不引入子进程/音频文件链路 |
| 纯 Rust Opus/SILK 实现 | 如 opus-rs 等实现 Opus 中的 SILK；不是 Skype 独立 SILK v3 文件格式 | 纯 Rust 静态 | 没有证明能解码微信 v3 容器，不选 |

源：各 crates.io 下载的上述版本 Cargo.toml、build.rs、解码源码及 SDK 文件头；[silk-codec](https://github.com/Redmomn/silk-codec)、[silk-rs](https://github.com/lz1998/silk-rs)、[rust-silk](https://github.com/Wangnov/rust-silk)。arm64 macOS 使用 clang/cc 和 libclang 生成绑定，无需重签微信、sudo 或系统更改。构建实测结果后补到 M4 报告。

## ASR 与链接

- **选官方 sherpa-onnx =2.0.1（Apache-2.0），默认 static feature**。源码 sherpa-onnx-sys/build.rs 明确支持 macOS arm64 的预构建静态包，并静态链接 sherpa C API/core、onnxruntime、kaldi、fst、fbank、kissfft、sentencepiece、utf8proc。运行时只依赖 macOS 系统 framework/C++ runtime，不依赖 Homebrew 或私有 dylib。可生成单二进制；构建期下载 native archive 到 CARGO_TARGET_DIR，离线构建可用 SHERPA_ONNX_ARCHIVE_DIR / SHERPA_ONNX_LIB_DIR。
- sherpa-rs 0.6.8（MIT）也是可行社区方案，支持 static + download-binaries，固定 sherpa 1.12.9，macOS universal2 静态包；默认特性可能使用动态链接，必须显式 static。官方现已有维护中的 Rust API，因此不选社区中间层。
- ONNX Runtime 为 MIT；Kaldi/fbank/fst 相关 Apache-2.0，kissfft BSD-3-Clause，sentencepiece Apache-2.0，utf8proc MIT（另含 Unicode 数据许可）。分发需保留上游 native 包 notices。
- 原生库包及最终 binary 大小在实际链接后记录，不把模型大小当作 binary 大小。若静态构建验证失败，停止实现并报告，不默默切换动态。

源：[官方 Rust API](https://github.com/k2-fsa/sherpa-onnx/tree/master/sherpa-onnx/rust)、[sherpa-rs](https://github.com/thewh1teagle/sherpa-rs)；另已检查下载的 2.0.1/0.6.8 crate 的构建脚本。

## 模型：实际下载并自行计算 SHA256

选择官方 int8 SenseVoice-small 2024-07-17，固定版本避免自动追新。

URL：https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17.tar.bz2

下载位置：`/tmp/wechatcli-models/sensevoice.tar.bz2`，163002883 bytes。

| 文件 | bytes | 本次 shasum -a 256 |
|---|---:|---|
| 完整 tar.bz2 | 163002883 | 7d1efa2138a65b0b488df37f8b89e3d91a60676e416f515b952358d83dfd347e |
| model.int8.onnx | 239233841 | c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51 |
| tokens.txt | 315894 | f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc |

包内另有 LICENSE (71 B)、README.md (104 B)、export-onnx.py (5905 B)、test_wavs/{en,ja,ko,yue,zh}.wav（分别 228908/230444/147500/164780/178988 B）。运行只安装模型、tokens 和许可信息，不解包示例音频。

模型包 LICENSE 指向 FunASR license，**模型不能标成 Apache-2.0**。当前 [FunASR MODEL_LICENSE](https://github.com/modelscope/FunASR/blob/main/MODEL_LICENSE) 为独立模型许可 1.1，包含署名、行为及自动更新条款；[SenseVoice 代码许可](https://github.com/FunAudioLLM/SenseVoice/blob/main/LICENSE) 为 MIT，与权重许可分别处理。权重独立下载，不并入 Apache 源码或二进制再许可。公共再分发仍需单独确认权重条款。

## 决策

采用 silk-codec 静态 SDK + 官方 sherpa-onnx 静态 CPU + 上述固定模型；整个音频链路只用内存。模型安装校验 archive 与两个运行文件的 SHA256，所有 partial 位于 models/。本任务依用户要求，调研和验收下载只位于 /tmp/wechatcli-models；生产默认路径仍是 ~/.wechatcli/models/。

## 构建验证补充

已在 arm64 macOS 实际通过 cargo test、clippy 与 release 静态构建；原生包为 `sherpa-onnx-v2.0.1-osx-arm64-static-lib.tar.bz2`（20,829,454 bytes），`libonnxruntime.a` 为 75,070,504 bytes。最终 wx 为 29,518,240 bytes（基线 9,818,880 bytes）；otool -L 仅列 macOS 系统库，无私有 dylib。合成 SILK 音频经真实 SenseVoice 模型返回成功，模型目录及系统 temp 顶层无新增文件。详见 M4 报告。
