# Third-party notices

本项目基于 wx-cli / wx-cli-again（Apache-2.0），保留根目录 LICENSE。
上游源码参考位于 refs/，不随二进制分发。

以下 Rust 清单由 cargo-license 0.7.0 生成：
`export CARGO_TARGET_DIR="$HOME/Library/Caches/wechatcli-target"; cargo license --json`。
基于本仓库 Cargo.lock，包含构建、开发以及条件依赖；不是仅运行时依赖清单。
SPDX 表达式中的 OR 表示可选许可，AND 表示同时适用；未知项明确列出。

## 原生库与模型

| 组件 | 许可 / 来源 |
|---|---|
| Skype SILK SDK 1.0.9（silk-codec 内置） | Skype BSD 三条款式许可，包含不授予专利权声明；保留 SDK SILK_SDK_SRC 源文件头 |
| sherpa-onnx 2.0.1 | Apache-2.0；k2-fsa/sherpa-onnx |
| ONNX Runtime（sherpa 静态包内） | MIT；microsoft/onnxruntime，包含其 ThirdPartyNotices |
| kaldi-native-fbank、kaldi-decoder | Apache-2.0；csukuangfj/kaldi-native-fbank、k2-fsa/kaldi-decoder |
| OpenFst / kaldifst | Apache-2.0；OpenFst、csukuangfj/kaldifst |
| kissfft | BSD-3-Clause；mborgerding/kissfft |
| sentencepiece | Apache-2.0；google/sentencepiece |
| utf8proc | MIT，Unicode 数据另附 Unicode 许可；JuliaStrings/utf8proc |
| SQLCipher | BSD-style，基于 SQLite（public domain）；sqlcipher/sqlcipher |
| OpenSSL 3.x（vendored） | Apache-2.0；openssl/openssl |
| zstd | BSD-3-Clause OR GPL-2.0；facebook/zstd |
| bzip2 | bzip2-1.0.6；libarchive/bzip2 |

原生静态包的完整传递通知需与其固定版本源包一同保留；本表不替代各组件许可全文。
当前只提供本地源码安装，没有远程 release 或 npm 发布。对外分发前应复核原生包
完整通知与上游许可链（见架构风险），不以本清单视为分发法律审查。

**SenseVoice 模型权重单独适用 FunASR model license，不随本程序分发。**
代码许可与权重许可不同；模型由 `wx asr install` 独立下载并校验 SHA256，
模型许可信息随安装保留。具体来源见 docs/research/m4-asr.md 与模型包 LICENSE。

## Cargo 依赖清单

| crate | version | license |
|---|---|---|
| adler2 | 2.0.1 | 0BSD OR Apache-2.0 OR MIT |
| aes | 0.8.4 | Apache-2.0 OR MIT |
| aes | 0.9.4 | Apache-2.0 OR MIT |
| ahash | 0.8.12 | Apache-2.0 OR MIT |
| aho-corasick | 1.1.4 | MIT OR Unlicense |
| android_system_properties | 0.1.5 | Apache-2.0 OR MIT |
| anstream | 1.0.0 | Apache-2.0 OR MIT |
| anstyle | 1.0.14 | Apache-2.0 OR MIT |
| anstyle-parse | 1.0.0 | Apache-2.0 OR MIT |
| anstyle-query | 1.1.5 | Apache-2.0 OR MIT |
| anstyle-wincon | 3.0.11 | Apache-2.0 OR MIT |
| anyhow | 1.0.102 | Apache-2.0 OR MIT |
| autocfg | 1.5.0 | Apache-2.0 OR MIT |
| base64 | 0.22.1 | Apache-2.0 OR MIT |
| bindgen | 0.72.1 | BSD-3-Clause |
| bitflags | 2.11.1 | Apache-2.0 OR MIT |
| block-buffer | 0.10.4 | Apache-2.0 OR MIT |
| block-buffer | 0.12.1 | Apache-2.0 OR MIT |
| block-padding | 0.3.3 | Apache-2.0 OR MIT |
| bumpalo | 3.20.3 | Apache-2.0 OR MIT |
| bytemuck | 1.25.2 | Apache-2.0 OR MIT OR Zlib |
| byteorder-lite | 0.1.0 | MIT OR Unlicense |
| bytes | 1.11.1 | MIT |
| bzip2 | 0.4.4 | Apache-2.0 OR MIT |
| bzip2 | 0.6.1 | Apache-2.0 OR MIT |
| bzip2-sys | 0.1.13+1.0.8 | Apache-2.0 OR MIT |
| cbc | 0.1.2 | Apache-2.0 OR MIT |
| cc | 1.2.60 | Apache-2.0 OR MIT |
| cexpr | 0.6.0 | Apache-2.0 OR MIT |
| cfg-if | 1.0.4 | Apache-2.0 OR MIT |
| cfg_aliases | 0.2.2 | MIT |
| chrono | 0.4.44 | Apache-2.0 OR MIT |
| cipher | 0.4.4 | Apache-2.0 OR MIT |
| cipher | 0.5.2 | Apache-2.0 OR MIT |
| clang-sys | 1.9.1 | Apache-2.0 |
| clap | 4.6.1 | Apache-2.0 OR MIT |
| clap_builder | 4.6.0 | Apache-2.0 OR MIT |
| clap_derive | 4.6.1 | Apache-2.0 OR MIT |
| clap_lex | 1.1.0 | Apache-2.0 OR MIT |
| cmov | 0.5.4 | Apache-2.0 OR MIT |
| color_quant | 1.1.0 | MIT |
| colorchoice | 1.0.5 | Apache-2.0 OR MIT |
| const-oid | 0.10.3 | Apache-2.0 OR MIT |
| constant_time_eq | 0.4.2 | Apache-2.0 OR CC0-1.0 OR MIT-0 |
| core-foundation | 0.10.1 | Apache-2.0 OR MIT |
| core-foundation-sys | 0.8.7 | Apache-2.0 OR MIT |
| cpubits | 0.1.1 | Apache-2.0 OR MIT |
| cpufeatures | 0.2.17 | Apache-2.0 OR MIT |
| cpufeatures | 0.3.1 | Apache-2.0 OR MIT |
| crc32fast | 1.5.5 | Apache-2.0 OR MIT |
| crossbeam-channel | 0.5.17 | Apache-2.0 OR MIT |
| crossbeam-utils | 0.8.23 | Apache-2.0 OR MIT |
| crunchy | 0.2.4 | MIT |
| crypto-common | 0.1.7 | Apache-2.0 OR MIT |
| crypto-common | 0.2.2 | Apache-2.0 OR MIT |
| ctutils | 0.4.8 | Apache-2.0 OR MIT |
| darling | 0.21.3 | MIT |
| darling_core | 0.21.3 | MIT |
| darling_macro | 0.21.3 | MIT |
| deflate64 | 0.1.12 | MIT |
| deranged | 0.5.9 | Apache-2.0 OR MIT |
| digest | 0.10.7 | Apache-2.0 OR MIT |
| digest | 0.11.3 | Apache-2.0 OR MIT |
| dirs | 5.0.1 | Apache-2.0 OR MIT |
| dirs-sys | 0.4.1 | Apache-2.0 OR MIT |
| displaydoc | 0.2.7 | Apache-2.0 OR MIT |
| dyn-clone | 1.0.20 | Apache-2.0 OR MIT |
| either | 1.19.0 | Apache-2.0 OR MIT |
| equivalent | 1.0.2 | Apache-2.0 OR MIT |
| errno | 0.3.14 | Apache-2.0 OR MIT |
| fallible-iterator | 0.3.0 | Apache-2.0 OR MIT |
| fallible-streaming-iterator | 0.1.9 | Apache-2.0 OR MIT |
| fax | 0.2.7 | MIT |
| fdeflate | 0.3.7 | Apache-2.0 OR MIT |
| filetime | 0.2.29 | Apache-2.0 OR MIT |
| find-msvc-tools | 0.1.9 | Apache-2.0 OR MIT |
| flate2 | 1.1.11 | Apache-2.0 OR MIT |
| fnv | 1.0.7 | Apache-2.0 OR MIT |
| form_urlencoded | 1.2.2 | Apache-2.0 OR MIT |
| futures | 0.3.32 | Apache-2.0 OR MIT |
| futures-channel | 0.3.32 | Apache-2.0 OR MIT |
| futures-core | 0.3.32 | Apache-2.0 OR MIT |
| futures-executor | 0.3.32 | Apache-2.0 OR MIT |
| futures-io | 0.3.34 | Apache-2.0 OR MIT |
| futures-macro | 0.3.32 | Apache-2.0 OR MIT |
| futures-sink | 0.3.34 | Apache-2.0 OR MIT |
| futures-task | 0.3.34 | Apache-2.0 OR MIT |
| futures-util | 0.3.32 | Apache-2.0 OR MIT |
| generic-array | 0.14.7 | MIT |
| getrandom | 0.2.17 | Apache-2.0 OR MIT |
| getrandom | 0.3.4 | Apache-2.0 OR MIT |
| getrandom | 0.4.3 | Apache-2.0 OR MIT |
| gif | 0.14.2 | Apache-2.0 OR MIT |
| glob | 0.3.4 | Apache-2.0 OR MIT |
| half | 2.7.1 | Apache-2.0 OR MIT |
| hashbrown | 0.14.5 | Apache-2.0 OR MIT |
| hashbrown | 0.17.0 | Apache-2.0 OR MIT |
| hashlink | 0.9.1 | Apache-2.0 OR MIT |
| heck | 0.5.0 | Apache-2.0 OR MIT |
| hmac | 0.12.1 | Apache-2.0 OR MIT |
| hmac | 0.13.0 | Apache-2.0 OR MIT |
| hybrid-array | 0.4.10 | Apache-2.0 OR MIT |
| iana-time-zone | 0.1.65 | Apache-2.0 OR MIT |
| iana-time-zone-haiku | 0.1.2 | Apache-2.0 OR MIT |
| icu_collections | 2.4.0 | Unicode-3.0 |
| icu_locale_core | 2.4.0 | Unicode-3.0 |
| icu_normalizer | 2.4.0 | Unicode-3.0 |
| icu_normalizer_data | 2.4.0 | Unicode-3.0 |
| icu_properties | 2.4.0 | Unicode-3.0 |
| icu_properties_data | 2.4.0 | Unicode-3.0 |
| icu_provider | 2.4.0 | Unicode-3.0 |
| ident_case | 1.0.1 | Apache-2.0 OR MIT |
| idna | 1.1.0 | Apache-2.0 OR MIT |
| idna_adapter | 1.2.2 | Apache-2.0 OR MIT |
| image | 0.25.10 | Apache-2.0 OR MIT |
| image-webp | 0.2.5 | Apache-2.0 OR MIT |
| indexmap | 2.14.0 | Apache-2.0 OR MIT |
| inout | 0.1.4 | Apache-2.0 OR MIT |
| inout | 0.2.6 | Apache-2.0 OR MIT |
| is_terminal_polyfill | 1.70.2 | Apache-2.0 OR MIT |
| itertools | 0.13.0 | Apache-2.0 OR MIT |
| itoa | 1.0.18 | Apache-2.0 OR MIT |
| jobserver | 0.1.34 | Apache-2.0 OR MIT |
| js-sys | 0.3.95 | Apache-2.0 OR MIT |
| libbz2-rs-sys | 0.2.6 | bzip2-1.0.6 |
| libc | 0.2.191 | Apache-2.0 OR MIT |
| libloading | 0.8.9 | ISC |
| libredox | 0.1.16 | MIT |
| libsqlite3-sys | 0.28.0 | MIT |
| linux-raw-sys | 0.12.1 | Apache-2.0 OR Apache-2.0 WITH LLVM-exception OR MIT |
| litemap | 0.8.3 | Unicode-3.0 |
| lock_api | 0.4.14 | Apache-2.0 OR MIT |
| log | 0.4.35 | Apache-2.0 OR MIT |
| lzma-rust2 | 0.21.0 | Apache-2.0 |
| md5 | 0.7.0 | Apache-2.0 OR MIT |
| memchr | 2.8.0 | MIT OR Unlicense |
| minimal-lexical | 0.2.1 | Apache-2.0 OR MIT |
| miniz_oxide | 0.8.9 | Apache-2.0 OR MIT OR Zlib |
| miniz_oxide | 0.9.1 | Apache-2.0 OR MIT OR Zlib |
| mio | 1.2.0 | MIT |
| moxcms | 0.8.1 | Apache-2.0 OR BSD-3-Clause |
| nix | 0.31.3 | MIT |
| nom | 7.1.3 | MIT |
| num-conv | 0.2.2 | Apache-2.0 OR MIT |
| num-traits | 0.2.19 | Apache-2.0 OR MIT |
| once_cell | 1.21.4 | Apache-2.0 OR MIT |
| once_cell_polyfill | 1.70.2 | Apache-2.0 OR MIT |
| openssl-src | 300.5.0+3.5.0 | Apache-2.0 OR MIT |
| openssl-sys | 0.9.112 | MIT |
| option-ext | 0.2.0 | MPL-2.0 |
| opus1 | 0.3.0 | BSD-3-Clause |
| parking_lot | 0.12.5 | Apache-2.0 OR MIT |
| parking_lot_core | 0.9.12 | Apache-2.0 OR MIT |
| paste | 1.0.15 | Apache-2.0 OR MIT |
| pbkdf2 | 0.12.2 | Apache-2.0 OR MIT |
| pbkdf2 | 0.13.0 | Apache-2.0 OR MIT |
| percent-encoding | 2.3.2 | Apache-2.0 OR MIT |
| pin-project-lite | 0.2.17 | Apache-2.0 OR MIT |
| pkg-config | 0.3.33 | Apache-2.0 OR MIT |
| png | 0.18.1 | Apache-2.0 OR MIT |
| potential_utf | 0.1.6 | Unicode-3.0 |
| powerfmt | 0.2.1 | Apache-2.0 OR MIT |
| ppmd-rust | 1.5.2 | CC0-1.0 OR MIT-0 |
| prettyplease | 0.2.37 | Apache-2.0 OR MIT |
| proc-macro2 | 1.0.106 | Apache-2.0 OR MIT |
| pxfm | 0.1.30 | Apache-2.0 OR BSD-3-Clause |
| quick-error | 2.0.1 | Apache-2.0 OR MIT |
| quote | 1.0.45 | Apache-2.0 OR MIT |
| r-efi | 5.3.0 | Apache-2.0 OR LGPL-2.1-or-later OR MIT |
| r-efi | 6.0.0 | Apache-2.0 OR LGPL-2.1-or-later OR MIT |
| redox_syscall | 0.5.18 | MIT |
| redox_users | 0.4.6 | MIT |
| ref-cast | 1.0.27 | Apache-2.0 OR MIT |
| ref-cast-impl | 1.0.27 | Apache-2.0 OR MIT |
| regex | 1.12.3 | Apache-2.0 OR MIT |
| regex-automata | 0.4.14 | Apache-2.0 OR MIT |
| regex-syntax | 0.8.10 | Apache-2.0 OR MIT |
| ring | 0.17.14 | Apache-2.0 AND ISC |
| rmcp | 0.8.5 | MIT |
| rmcp-macros | 0.8.5 | MIT |
| roxmltree | 0.20.0 | Apache-2.0 OR MIT |
| rusqlite | 0.31.0 | MIT |
| rustc-hash | 2.1.3 | Apache-2.0 OR MIT |
| rustix | 1.1.6 | Apache-2.0 OR Apache-2.0 WITH LLVM-exception OR MIT |
| rustls | 0.23.46 | Apache-2.0 OR ISC OR MIT |
| rustls-pki-types | 1.16.0 | Apache-2.0 OR MIT |
| rustls-webpki | 0.103.16 | ISC |
| rustversion | 1.0.22 | Apache-2.0 OR MIT |
| ryu | 1.0.23 | Apache-2.0 OR BSL-1.0 |
| schemars | 0.8.22 | MIT |
| schemars | 1.2.3 | MIT |
| schemars_derive | 0.8.22 | MIT |
| schemars_derive | 1.2.3 | MIT |
| scopeguard | 1.2.0 | Apache-2.0 OR MIT |
| security-framework | 3.7.0 | Apache-2.0 OR MIT |
| security-framework-sys | 2.17.0 | Apache-2.0 OR MIT |
| serde | 1.0.228 | Apache-2.0 OR MIT |
| serde_core | 1.0.228 | Apache-2.0 OR MIT |
| serde_derive | 1.0.228 | Apache-2.0 OR MIT |
| serde_derive_internals | 0.29.1 | Apache-2.0 OR MIT |
| serde_derive_internals | 0.30.0 | Apache-2.0 OR MIT |
| serde_json | 1.0.140 | Apache-2.0 OR MIT |
| serde_yaml | 0.9.34+deprecated | Apache-2.0 OR MIT |
| sha1 | 0.11.0 | Apache-2.0 OR MIT |
| sha2 | 0.10.9 | Apache-2.0 OR MIT |
| sha2 | 0.11.1 | Apache-2.0 OR MIT |
| sherpa-onnx | 2.0.1 | Apache-2.0 |
| sherpa-onnx-sys | 2.0.1 | Apache-2.0 |
| shlex | 1.3.0 | Apache-2.0 OR MIT |
| signal-hook-registry | 1.4.8 | Apache-2.0 OR MIT |
| silk-codec | 0.3.1 | MIT |
| simd-adler32 | 0.3.10 | MIT |
| slab | 0.4.12 | MIT |
| smallvec | 1.15.1 | Apache-2.0 OR MIT |
| socket2 | 0.6.3 | Apache-2.0 OR MIT |
| stable_deref_trait | 1.2.1 | Apache-2.0 OR MIT |
| strsim | 0.11.1 | MIT |
| subtle | 2.6.1 | BSD-3-Clause |
| syn | 2.0.117 | Apache-2.0 OR MIT |
| syn | 3.0.10 | Apache-2.0 OR MIT |
| synstructure | 0.14.0 | MIT |
| tar | 0.4.46 | Apache-2.0 OR MIT |
| thiserror | 1.0.69 | Apache-2.0 OR MIT |
| thiserror | 2.0.21 | Apache-2.0 OR MIT |
| thiserror-impl | 1.0.69 | Apache-2.0 OR MIT |
| thiserror-impl | 2.0.21 | Apache-2.0 OR MIT |
| tiff | 0.11.3 | MIT |
| time | 0.3.55 | Apache-2.0 OR MIT |
| time-core | 0.1.9 | Apache-2.0 OR MIT |
| tinystr | 0.8.5 | Unicode-3.0 |
| tokio | 1.52.1 | MIT |
| tokio-macros | 2.7.0 | MIT |
| tokio-stream | 0.1.19 | MIT |
| tokio-util | 0.7.20 | MIT |
| tracing | 0.1.44 | MIT |
| tracing-attributes | 0.1.31 | MIT |
| tracing-core | 0.1.36 | MIT |
| typed-path | 0.12.4 | Apache-2.0 OR MIT |
| typenum | 1.19.0 | Apache-2.0 OR MIT |
| unicode-ident | 1.0.24 | (Apache-2.0 OR MIT) AND Unicode-3.0 |
| unsafe-libyaml | 0.2.11 | MIT |
| untrusted | 0.9.0 | ISC |
| ureq | 2.12.1 | Apache-2.0 OR MIT |
| url | 2.5.8 | Apache-2.0 OR MIT |
| utf8_iter | 1.1.0 | Apache-2.0 OR MIT |
| utf8parse | 0.2.2 | Apache-2.0 OR MIT |
| utf_types | 1.0.0 | Apache-2.0 OR MIT |
| vcpkg | 0.2.15 | Apache-2.0 OR MIT |
| version_check | 0.9.5 | Apache-2.0 OR MIT |
| wasi | 0.11.1+wasi-snapshot-preview1 | Apache-2.0 OR Apache-2.0 WITH LLVM-exception OR MIT |
| wasip2 | 1.0.2+wasi-0.2.9 | Apache-2.0 OR Apache-2.0 WITH LLVM-exception OR MIT |
| wasm-bindgen | 0.2.118 | Apache-2.0 OR MIT |
| wasm-bindgen-macro | 0.2.118 | Apache-2.0 OR MIT |
| wasm-bindgen-macro-support | 0.2.118 | Apache-2.0 OR MIT |
| wasm-bindgen-shared | 0.2.118 | Apache-2.0 OR MIT |
| webpki-roots | 0.26.11 | CDLA-Permissive-2.0 |
| webpki-roots | 1.0.12 | CDLA-Permissive-2.0 |
| weezl | 0.1.12 | Apache-2.0 OR MIT |
| windows | 0.58.0 | Apache-2.0 OR MIT |
| windows-core | 0.58.0 | Apache-2.0 OR MIT |
| windows-core | 0.62.2 | Apache-2.0 OR MIT |
| windows-implement | 0.58.0 | Apache-2.0 OR MIT |
| windows-implement | 0.60.2 | Apache-2.0 OR MIT |
| windows-interface | 0.58.0 | Apache-2.0 OR MIT |
| windows-interface | 0.59.3 | Apache-2.0 OR MIT |
| windows-link | 0.2.1 | Apache-2.0 OR MIT |
| windows-result | 0.2.0 | Apache-2.0 OR MIT |
| windows-result | 0.4.1 | Apache-2.0 OR MIT |
| windows-strings | 0.1.0 | Apache-2.0 OR MIT |
| windows-strings | 0.5.1 | Apache-2.0 OR MIT |
| windows-sys | 0.48.0 | Apache-2.0 OR MIT |
| windows-sys | 0.52.0 | Apache-2.0 OR MIT |
| windows-sys | 0.61.2 | Apache-2.0 OR MIT |
| windows-targets | 0.48.5 | Apache-2.0 OR MIT |
| windows-targets | 0.52.6 | Apache-2.0 OR MIT |
| windows_aarch64_gnullvm | 0.48.5 | Apache-2.0 OR MIT |
| windows_aarch64_gnullvm | 0.52.6 | Apache-2.0 OR MIT |
| windows_aarch64_msvc | 0.48.5 | Apache-2.0 OR MIT |
| windows_aarch64_msvc | 0.52.6 | Apache-2.0 OR MIT |
| windows_i686_gnu | 0.48.5 | Apache-2.0 OR MIT |
| windows_i686_gnu | 0.52.6 | Apache-2.0 OR MIT |
| windows_i686_gnullvm | 0.52.6 | Apache-2.0 OR MIT |
| windows_i686_msvc | 0.48.5 | Apache-2.0 OR MIT |
| windows_i686_msvc | 0.52.6 | Apache-2.0 OR MIT |
| windows_x86_64_gnu | 0.48.5 | Apache-2.0 OR MIT |
| windows_x86_64_gnu | 0.52.6 | Apache-2.0 OR MIT |
| windows_x86_64_gnullvm | 0.48.5 | Apache-2.0 OR MIT |
| windows_x86_64_gnullvm | 0.52.6 | Apache-2.0 OR MIT |
| windows_x86_64_msvc | 0.48.5 | Apache-2.0 OR MIT |
| windows_x86_64_msvc | 0.52.6 | Apache-2.0 OR MIT |
| wit-bindgen | 0.51.0 | Apache-2.0 OR Apache-2.0 WITH LLVM-exception OR MIT |
| writeable | 0.6.4 | Unicode-3.0 |
| wx-cli | 0.9.0 | Apache-2.0 |
| wx-core | 0.9.0 | Apache-2.0 |
| wx-daemon | 0.9.0 | Apache-2.0 |
| xattr | 1.7.0 | Apache-2.0 OR MIT |
| yoke | 0.8.4 | Unicode-3.0 |
| yoke-derive | 0.8.4 | Unicode-3.0 |
| zerocopy | 0.8.48 | Apache-2.0 OR BSD-2-Clause OR MIT |
| zerocopy-derive | 0.8.48 | Apache-2.0 OR BSD-2-Clause OR MIT |
| zerofrom | 0.1.8 | Unicode-3.0 |
| zerofrom-derive | 0.1.8 | Unicode-3.0 |
| zeroize | 1.9.1 | Apache-2.0 OR MIT |
| zerotrie | 0.2.5 | Unicode-3.0 |
| zerovec | 0.11.9 | Unicode-3.0 |
| zerovec-derive | 0.11.7 | Unicode-3.0 |
| zip | 9.0.1 | MIT |
| zlib-rs | 0.6.8 | Zlib |
| zopfli | 0.8.4 | Apache-2.0 |
| zstd | 0.13.3 | MIT |
| zstd-safe | 7.2.4 | Apache-2.0 OR MIT |
| zstd-sys | 2.0.16+zstd.1.5.7 | Apache-2.0 OR MIT |
| zune-core | 0.5.4 | Apache-2.0 OR MIT OR Zlib |
| zune-jpeg | 0.5.15 | Apache-2.0 OR MIT OR Zlib |

## Native license notices from locked sources

### Skype SILK SDK 1.0.9

*********************************************************************
Copyright (c) 2006-2012, Skype Limited. All rights reserved. 
Redistribution and use in source and binary forms, with or without 
modification, (subject to the limitations in the disclaimer below) 
are permitted provided that the following conditions are met:
- Redistributions of source code must retain the above copyright notice,
this list of conditions and the following disclaimer.
- Redistributions in binary form must reproduce the above copyright 
notice, this list of conditions and the following disclaimer in the 
documentation and/or other materials provided with the distribution.
- Neither the name of Skype Limited, nor the names of specific 
contributors, may be used to endorse or promote products derived from 
this software without specific prior written permission.
NO EXPRESS OR IMPLIED LICENSES TO ANY PARTY'S PATENT RIGHTS ARE GRANTED 
BY THIS LICENSE. THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND 
CONTRIBUTORS ''AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING,
BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND 
FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE 
COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, 
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT
NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF 
USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON 
ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT 
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE 
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
**********************************************************************

### silk-codec bundled SILK wrapper

Copyright (c) 2016, Russell
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

* Redistributions of source code must retain the above copyright notice, this
  list of conditions and the following disclaimer.

* Redistributions in binary form must reproduce the above copyright notice,
  this list of conditions and the following disclaimer in the documentation
  and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.


### SQLCipher

Copyright (c) 2008-2020 Zetetic LLC
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:
    * Redistributions of source code must retain the above copyright
      notice, this list of conditions and the following disclaimer.
    * Redistributions in binary form must reproduce the above copyright
      notice, this list of conditions and the following disclaimer in the
      documentation and/or other materials provided with the distribution.
    * Neither the name of the ZETETIC LLC nor the
      names of its contributors may be used to endorse or promote products
      derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY ZETETIC LLC ''AS IS'' AND ANY
EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL ZETETIC LLC BE LIABLE FOR ANY
DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND
ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

## opus1 0.3.0 (COPYING)

```text

Copyright 2026 restsend.com
Copyright 2026 gaojiangjie <gaojiangjie@live.com>

Copyright 2001-2023 Xiph.Org, Skype Limited, Octasic,
                    Jean-Marc Valin, Timothy B. Terriberry,
                    CSIRO, Gregory Maxwell, Mark Borgerding,
                    Erik de Castro Lopo, Mozilla, Amazon
Copyright 2013 Koen Vos
Copyright 2014-2020 Cisco Systems, Inc.
Copyright 2014-2015 Vidyo
Copyright 2017, 2021 Google Inc.
Copyright 2018 David Rowe
Copyright 2024 Arm Limited

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

- Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

- Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

- Neither the name of Internet Society, IETF or IETF Trust, nor the
names of specific contributors, may be used to endorse or promote
products derived from this software without specific prior written
permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER
OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

The function cos_fdlibm in src/pvq.rs is translated from fdlibm
(FreeBSD msun k_cos.c, k_sin.c and e_rem_pio2.c). k_cos.c and k_sin.c
carry this notice:

====================================================
Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.

Developed at SunSoft, a Sun Microsystems, Inc. business.
Permission to use, copy, modify, and distribute this
software is freely granted, provided that this notice
is preserved.
====================================================

e_rem_pio2.c carries this one:

====================================================
Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.

Developed at SunPro, a Sun Microsystems, Inc. business.
Permission to use, copy, modify, and distribute this
software is freely granted, provided that this notice
is preserved.
====================================================

Opus is subject to the royalty-free patent licenses which are
specified at:

Xiph.Org Foundation:
https://datatracker.ietf.org/ipr/1524/

Microsoft Corporation:
https://datatracker.ietf.org/ipr/1914/

Broadcom Corporation:
https://datatracker.ietf.org/ipr/1526/
```
