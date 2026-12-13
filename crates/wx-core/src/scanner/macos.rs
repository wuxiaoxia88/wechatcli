/// macOS WeChat 进程内存密钥扫描器
///
/// 两阶段提取（**都不依赖关闭 SIP**；SIP 保护的是系统组件，不是读微信内存的开关）：
/// 1. **内存扫描**（需要 `task_for_pid`：通常 = 本机 GUI Terminal + sudo + 开发者工具 TCC）
///    - 搜索 `x'<64hex_key><32hex_salt>'` 传统 WCDB 缓存格式
///    - 按每个 DB 的 16-byte salt 在堆中找相邻 32-byte raw key
/// 2. **LLDB hook**（补齐冷分片密钥：用户滚动/打开会话时触发 DB 打开）
///    - attach 到 WeChat，hook CommonCrypto `CCCryptorCreate` 等
///    - 捕获 32-byte AES key，用 SQLCipher 4 HMAC 与磁盘 DB 匹配
///    - Hardened Runtime 官方包在扫描前拒绝并提示用户处理签名；ad-hoc 可用户态 LLDB
///
/// 官方 Hardened Runtime 包可能拒绝 `task_for_pid`，sudo 不能保证成功；
/// 部分官网包本身就是 ad-hoc，无需也不应再重签。
use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::{
    collect_salt_adjacent_keys, decode_salt_hex, match_key_hexes, scan_key_patterns,
    unique_key_hexes, KeyEntry, MAX_PATTERN_BYTES,
};

// Mach 相关常量
const KERN_SUCCESS: i32 = 0;
const VM_PROT_READ: i32 = 1;
const VM_PROT_WRITE: i32 = 2;
const VM_REGION_BASIC_INFO_64: i32 = 9;
const CHUNK_SIZE: usize = 2 * 1024 * 1024; // 2MB

// vm_region_basic_info_64 结构体
#[repr(C)]
struct VmRegionBasicInfo64 {
    protection: i32,
    max_protection: i32,
    inheritance: u32,
    shared: u32,
    reserved: u32,
    _offset: u64,
    behavior: i32,
    user_wired_count: u16,
}

// Mach FFI 声明
#[allow(non_camel_case_types)]
type kern_return_t = i32;
#[allow(non_camel_case_types)]
type mach_port_t = u32;
#[allow(non_camel_case_types)]
type mach_vm_address_t = u64;
#[allow(non_camel_case_types)]
type mach_vm_size_t = u64;
#[allow(non_camel_case_types)]
type mach_msg_type_number_t = u32;
#[allow(non_camel_case_types)]
type vm_offset_t = usize;
#[allow(non_camel_case_types, dead_code)]
type vm_prot_t = i32;

#[derive(Clone, Copy)]
enum SignatureKind {
    AdHoc,
    HardenedRuntime,
    Unknown,
}

extern "C" {
    fn mach_task_self() -> mach_port_t;
    fn task_for_pid(host: mach_port_t, pid: libc::pid_t, task: *mut mach_port_t) -> kern_return_t;
    fn mach_vm_region(
        task: mach_port_t,
        address: *mut mach_vm_address_t,
        size: *mut mach_vm_size_t,
        flavor: i32,
        info: *mut VmRegionBasicInfo64,
        info_count: *mut mach_msg_type_number_t,
        obj_name: *mut mach_port_t,
    ) -> kern_return_t;
    fn mach_vm_read(
        task: mach_port_t,
        addr: mach_vm_address_t,
        size: mach_vm_size_t,
        data: *mut vm_offset_t,
        data_cnt: *mut mach_msg_type_number_t,
    ) -> kern_return_t;
    fn mach_vm_deallocate(
        task: mach_port_t,
        addr: mach_vm_address_t,
        size: mach_vm_size_t,
    ) -> kern_return_t;
}

/// 查找 WeChat 进程的 PID
fn find_wechat_pid() -> Option<libc::pid_t> {
    // 使用 pgrep -x WeChat 查找（与 C 版本一致）
    let output = std::process::Command::new("pgrep")
        .args(["-x", "WeChat"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&output.stdout);
    s.trim().parse().ok()
}

/// 默认 LLDB hook 等待秒数（给用户时间在微信里滚动历史、打开会话）。
pub const DEFAULT_HOOK_SECONDS: u64 = 45;

#[allow(dead_code)]
pub fn scan_keys(db_dir: &Path) -> Result<Vec<KeyEntry>> {
    scan_keys_with_options(db_dir, DEFAULT_HOOK_SECONDS, true, &[])
}

/// `hook_seconds == 0` 时跳过 LLDB hook；`auto_hook` 为 false 时即使匹配不全也不 hook。
/// `known` 为已有仍有效的密钥，用于判断是否还需要 hook 补齐。
pub fn scan_keys_with_options(
    db_dir: &Path,
    hook_seconds: u64,
    auto_hook: bool,
    known: &[KeyEntry],
) -> Result<Vec<KeyEntry>> {
    let is_root = unsafe { libc::geteuid() } == 0;

    // 1. 查找 WeChat PID
    let pid = find_wechat_pid().ok_or_else(|| {
        crate::Error::new(
            "process_not_found",
            "找不到 WeChat 进程，请确认 WeChat 正在运行",
        )
    })?;
    eprintln!("WeChat PID: {}", pid);
    let signature = detect_signature(pid);
    match signature {
        SignatureKind::AdHoc => {
            eprintln!("WeChat 签名: ad-hoc（无需再次签名；用户态 LLDB 通常可附加）")
        }
        SignatureKind::HardenedRuntime => {
            return Err(process_access_error(signature, is_root, "签名预检", None).into());
        }
        SignatureKind::Unknown => eprintln!("WeChat 签名: 未能识别（继续尝试）"),
    }

    eprintln!("扫描数据库文件...");
    let db_salts = collect_scan_salts(db_dir)?;
    eprintln!("找到 {} 个加密数据库", db_salts.len());
    if db_salts.is_empty() {
        return Err(crate::Error::new(
            "encrypted_database_not_found",
            "<账号目录> 中没有加密的 .db 文件",
        )
        .into());
    }

    let salt_bytes: Vec<[u8; 16]> = db_salts
        .iter()
        .filter_map(|(s, _)| decode_salt_hex(s))
        .collect();

    let mut raw_keys: Vec<(String, String)> = Vec::new();
    let mut extra_keys: Vec<String> = Vec::new();
    let mut seen_extra: HashSet<String> = HashSet::new();

    // ── Phase 1: 进程内存扫描（需要 task_for_pid） ─────────────────────
    if is_root {
        let task = obtain_task_port(pid, signature)?;
        eprintln!("Got task port: {}", task);
        eprintln!("扫描进程内存寻找密钥（x'hex' + salt 邻接）...");
        let scanned = scan_memory(
            task,
            &salt_bytes,
            &mut raw_keys,
            &mut extra_keys,
            &mut seen_extra,
        )?;
        if scanned == 0 {
            return Err(process_access_error(signature, is_root, "mach_vm_read", None).into());
        }
        eprintln!(
            "内存扫描完成：x'hex' 候选 {} 个，salt 邻接候选 {} 个（读取约 {:.1} MB）",
            raw_keys.len(),
            extra_keys.len(),
            scanned as f64 / (1024.0 * 1024.0)
        );
    } else {
        eprintln!(
            "当前非 root：跳过 Mach 内存扫描。若 WeChat 为 ad-hoc 签名，将仅依赖 LLDB hook。"
        );
        if !matches!(signature, SignatureKind::AdHoc) && hook_seconds == 0 {
            return Err(process_access_error(signature, is_root, "权限预检", None).into());
        }
    }

    // 合并候选并匹配
    let mut all_key_hexes = unique_key_hexes(&raw_keys);
    for k in &extra_keys {
        if !all_key_hexes.iter().any(|x| x == k) {
            all_key_hexes.push(k.clone());
        }
    }

    let mut entries = if raw_keys.is_empty() && all_key_hexes.is_empty() {
        Vec::new()
    } else {
        match_key_hexes(db_dir, &all_key_hexes, &raw_keys, &db_salts)
    };

    // 把已有有效密钥并入，避免已配齐时还去 hook
    if !known.is_empty() {
        let mut by_name: std::collections::BTreeMap<String, KeyEntry> = known
            .iter()
            .cloned()
            .map(|e| (e.db_name.clone(), e))
            .collect();
        for e in entries {
            by_name.insert(e.db_name.clone(), e);
        }
        entries = by_name.into_values().collect();
    }

    eprintln!(
        "内存阶段匹配到 {}/{} 个数据库密钥（候选 key {} 个，含已有密钥）",
        entries.len(),
        db_salts.len(),
        all_key_hexes.len()
    );

    // ── Phase 2: LLDB CommonCrypto hook 补齐冷分片 ───────────────────
    let covered: HashSet<&str> = entries.iter().map(|e| e.db_name.as_str()).collect();
    let still_missing: Vec<&(String, String)> = db_salts
        .iter()
        .filter(|(_, name)| !covered.contains(name.as_str()))
        .collect();
    if auto_hook && hook_seconds > 0 && !still_missing.is_empty() {
        eprintln!(
            "仍有 {} 个数据库未匹配密钥，准备启动 LLDB hook（就绪后监测 {}s）…",
            still_missing.len(),
            hook_seconds
        );
        match hook_keys_via_lldb(
            pid,
            hook_seconds,
            is_root || matches!(signature, SignatureKind::AdHoc),
        ) {
            Ok(hooked) => {
                eprintln!("LLDB hook 捕获到 {} 个 32-byte key", hooked.len());
                // 只对仍缺的 DB 做匹配，加快速度
                let missing_salts: Vec<(String, String)> = still_missing
                    .iter()
                    .map(|(s, n)| ((*s).clone(), (*n).clone()))
                    .collect();
                let hooked_entries = match_key_hexes(db_dir, &hooked, &[], &missing_salts);
                drop(hooked); // Do not retain unmatched candidates after validation.
                for e in &hooked_entries {
                    // Database paths only; never key material.
                    eprintln!("[hook] 已匹配: {}", e.db_name);
                }
                let mut by_name: std::collections::BTreeMap<String, KeyEntry> = entries
                    .into_iter()
                    .map(|e| (e.db_name.clone(), e))
                    .collect();
                for e in hooked_entries {
                    by_name.insert(e.db_name.clone(), e);
                }
                entries = by_name.into_values().collect();
            }
            Err(e) => {
                eprintln!("LLDB hook 未成功: {:#}", e);
                eprintln!(
                    "提示: 确认已安装 Xcode CLT（xcode-select --install），\n\
                     Hardened Runtime 包请使用 sudo；ad-hoc 包可直接用户态 lldb。"
                );
            }
        }
    }

    eprintln!(
        "最终匹配到 {}/{} 个数据库密钥",
        entries.len(),
        db_salts.len()
    );

    // 兼容旧返回路径：若完全失败且非 root，给出清晰错误
    if entries.is_empty() && !is_root && !matches!(signature, SignatureKind::AdHoc) {
        bail!(
            "未能提取任何密钥。请从本机 Terminal 运行：\n\
             {}\n\
             已打开的数据库不会触发 hook；请在微信登录界面启动提取，再登录。\n\
             SIP 无需关闭；不要预先 ad-hoc 重签官方包。",
            crate::config::RECOMMENDED_KEY_EXTRACT_HINT
        );
    }

    Ok(entries)
}

fn obtain_task_port(pid: libc::pid_t, signature: SignatureKind) -> Result<mach_port_t> {
    // SAFETY: task_for_pid 是标准 Mach API，参数合法
    let mut task: mach_port_t = 0;
    let kr = unsafe { task_for_pid(mach_task_self(), pid, &mut task) };
    if kr == KERN_SUCCESS {
        return Ok(task);
    }
    Err(process_access_error(
        signature,
        unsafe { libc::geteuid() } == 0,
        "task_for_pid",
        Some(kr),
    )
    .into())
}

fn process_access_error(
    signature: SignatureKind,
    is_root: bool,
    stage: &str,
    kr: Option<i32>,
) -> crate::Error {
    let mut e = crate::Error::new("process_access_denied", "无法访问微信进程内存");
    let mut hint =
        String::from("请在系统自带的“终端”App 运行，并检查完全磁盘访问及开发者工具权限。");
    if !is_root {
        hint.push_str("内存扫描需要 sudo：sudo wx key extract。");
    }
    match signature {
        SignatureKind::HardenedRuntime => hint.push_str("检测到官方 Hardened Runtime 签名。切勿原地重签名 /Applications/WeChat.app（会破坏截图、自动更新和系统权限）。请运行 sh scripts/macos-temp-extract.sh --run 使用隔离临时副本完成一次性取钥（取完自动删除副本），日常始终使用未修改的官方微信。"),
        SignatureKind::AdHoc => hint.push_str("微信已是 ad-hoc 签名，不要重复重签。"),
        SignatureKind::Unknown => hint.push_str("签名未知，请先确认微信签名与进程访问权限。"),
    }
    e.hint = Some(hint);
    e.details = serde_json::json!({"stage":stage,"kern_return":kr});
    e
}

/// 取钥专用枚举：权限及读取失败不能静默变成空库集合。
fn collect_scan_salts(base: &Path) -> Result<Vec<(String, String)>> {
    fn visit(base: &Path, dir: &Path, out: &mut Vec<(String, String)>) -> std::io::Result<()> {
        use std::io::Read;
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                visit(base, &path, out)?;
            } else if path.extension().is_some_and(|e| e == "db") {
                let mut header = [0; 16];
                let mut file = std::fs::File::open(&path)?;
                match file.read_exact(&mut header) {
                    Ok(()) if &header[..15] != b"SQLite format 3" => out.push((
                        header.iter().map(|b| format!("{b:02x}")).collect(),
                        path.strip_prefix(base)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                    )),
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    visit(base, base, &mut out).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(1) {
            crate::Error::permission_denied()
        } else {
            crate::Error::new(
                "database_scan_failed",
                "无法枚举或读取 <账号目录> 中的数据库",
            )
        }
    })?;
    Ok(out)
}

fn detect_signature(pid: libc::pid_t) -> SignatureKind {
    let process = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output();
    let Ok(process) = process else {
        return SignatureKind::Unknown;
    };
    let executable = String::from_utf8_lossy(&process.stdout);
    let executable = executable.trim();
    if executable.is_empty() {
        return SignatureKind::Unknown;
    }

    let output = std::process::Command::new("codesign")
        .args(["-dvv", executable])
        .output();
    let Ok(output) = output else {
        return SignatureKind::Unknown;
    };
    let details = String::from_utf8_lossy(&output.stderr);
    parse_signature_details(&details)
}

fn parse_signature_details(details: &str) -> SignatureKind {
    if details.contains("Signature=adhoc") || details.contains("(adhoc)") {
        SignatureKind::AdHoc
    } else if details.contains("(runtime)") || details.contains("flags=0x10000") {
        SignatureKind::HardenedRuntime
    } else {
        SignatureKind::Unknown
    }
}

/// 扫描进程内存。
///
/// - `raw_keys`: `x'<key><salt>'` 字符串模式
/// - `extra_keys`: salt 邻接的 binary 32-byte key
/// - 返回值：成功读取的总字节数
fn scan_memory(
    task: mach_port_t,
    salts: &[[u8; 16]],
    raw_keys: &mut Vec<(String, String)>,
    extra_keys: &mut Vec<String>,
    seen_extra: &mut HashSet<String>,
) -> Result<u64> {
    let mut addr: mach_vm_address_t = 0;
    let mut bytes_read: u64 = 0;

    // VM_REGION_BASIC_INFO_COUNT_64 = 9（来自 <mach/vm_region.h>，固定值，不能用 sizeof 计算）
    let info_count_expected: mach_msg_type_number_t = 9;

    loop {
        let mut size: mach_vm_size_t = 0;
        let mut info = VmRegionBasicInfo64 {
            protection: 0,
            max_protection: 0,
            inheritance: 0,
            shared: 0,
            reserved: 0,
            _offset: 0,
            behavior: 0,
            user_wired_count: 0,
        };
        let mut info_count: mach_msg_type_number_t = info_count_expected;
        let mut obj_name: mach_port_t = 0;

        // SAFETY: mach_vm_region 枚举虚拟内存区域，所有参数合法
        let kr = unsafe {
            mach_vm_region(
                task,
                &mut addr,
                &mut size,
                VM_REGION_BASIC_INFO_64,
                &mut info,
                &mut info_count,
                &mut obj_name,
            )
        };

        if kr != KERN_SUCCESS {
            break;
        }
        if size == 0 {
            addr = addr.saturating_add(1);
            continue;
        }

        // 堆上密钥：优先 RW；也扫只读区域中较小的块（部分缓存）
        let readable = (info.protection & VM_PROT_READ) != 0;
        let writable = (info.protection & VM_PROT_WRITE) != 0;
        let scan_it = readable
            && (writable || size <= 64 * 1024 * 1024)
            && size > 0
            && size < 512 * 1024 * 1024;
        if scan_it {
            bytes_read += scan_region(task, addr, size, salts, raw_keys, extra_keys, seen_extra);
        }

        addr = addr.saturating_add(size);
    }

    Ok(bytes_read)
}

/// 扫描单个内存区域，按 CHUNK_SIZE 分块读取
fn scan_region(
    task: mach_port_t,
    addr: mach_vm_address_t,
    size: mach_vm_size_t,
    salts: &[[u8; 16]],
    raw_keys: &mut Vec<(String, String)>,
    extra_keys: &mut Vec<String>,
    seen_extra: &mut HashSet<String>,
) -> u64 {
    let end = addr + size;
    let mut ca = addr;
    let mut bytes_read: u64 = 0;

    while ca < end {
        let cs = std::cmp::min(end - ca, CHUNK_SIZE as u64);

        let mut data: vm_offset_t = 0;
        let mut dc: mach_msg_type_number_t = 0;

        // SAFETY: mach_vm_read 读取目标进程内存到内核缓冲区，
        // 返回的 data 指针指向通过 vm_allocate 分配的内存，
        // 必须用 mach_vm_deallocate 释放
        let kr = unsafe { mach_vm_read(task, ca, cs, &mut data, &mut dc) };

        if kr == KERN_SUCCESS {
            // SAFETY: data 是 mach_vm_read 返回的有效指针，dc 是字节数
            let buf: &[u8] = unsafe { std::slice::from_raw_parts(data as *const u8, dc as usize) };

            search_pattern(buf, raw_keys);
            collect_salt_adjacent_keys(buf, salts, extra_keys, seen_extra);
            bytes_read += dc as u64;

            // SAFETY: 释放 mach_vm_read 分配的内核内存
            unsafe {
                mach_vm_deallocate(mach_task_self(), data as u64, dc as u64);
            }
        }

        // 保留最大 pattern 长度以处理跨块边界
        let overlap = MAX_PATTERN_BYTES;
        if cs as usize > overlap {
            ca += cs - overlap as u64;
        } else {
            ca += cs;
        }
    }
    bytes_read
}

/// 通过 LLDB 在用户/root 态 hook CommonCrypto，捕获 AES-256 key。
///
/// 微信 4.x（尤其是 Tencent 官网 ad-hoc 包）在打开加密 DB 时会调用
/// `CCCryptorCreate` / `CCCryptorCreateWithMode`；此时 keyLength==32。
///
/// 脚本在 `seconds` 后自动 `process detach`，避免强杀 lldb 把微信留在 SIGSTOP。
fn hook_keys_via_lldb(pid: libc::pid_t, seconds: u64, allow_user: bool) -> Result<Vec<String>> {
    let lldb = find_lldb()
        .context("找不到 lldb。请安装 Xcode Command Line Tools：xcode-select --install")?;

    if !allow_user && unsafe { libc::geteuid() } != 0 {
        bail!("LLDB hook 需要 root 或 ad-hoc 签名的 WeChat");
    }
    run_lldb_hook(&lldb, pid, seconds)
}

const HOOK_PREFIX: &str = "[wx-cli hook] ";
const HOOK_KEY_PREFIX: &str = "[wx-cli hook] key ";

const CC_KEY_SYMBOLS: [&str; 4] = [
    "CCCryptorCreate",
    "CCCrypt",
    "CCCryptorCreateWithMode",
    "CCCryptorCreateFromData",
];

const COUNT_ONLY_SYMBOLS: [&str; 8] = [
    "CCKeyDerivationPBKDF",
    "CCHmacInit",
    "CCHmac",
    "EVP_CipherInit_ex",
    "EVP_EncryptInit_ex",
    "EVP_DecryptInit_ex",
    "sqlite3_key",
    "sqlite3_key_v2",
];

const HOOK_ATTACH_READY_TIMEOUT: Duration = Duration::from_secs(60);
const HOOK_RUN_GRACE: Duration = Duration::from_secs(10);
const HOOK_DETACH_TIMEOUT: Duration = Duration::from_secs(20);
const HOOK_TERM_GRACE: Duration = Duration::from_secs(2);
const HOOK_STDERR_MAX_CHARS: usize = 200;

#[derive(Debug, Clone, Copy)]
struct HookTimeouts {
    attach_ready: Duration,
    run_grace: Duration,
    detach: Duration,
    term_grace: Duration,
}

impl Default for HookTimeouts {
    fn default() -> Self {
        Self {
            attach_ready: HOOK_ATTACH_READY_TIMEOUT,
            run_grace: HOOK_RUN_GRACE,
            detach: HOOK_DETACH_TIMEOUT,
            term_grace: HOOK_TERM_GRACE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HookStage {
    Attaching,
    Running,
    Detaching,
    Detached,
}

impl HookStage {
    fn label(self) -> &'static str {
        match self {
            HookStage::Attaching => "未就绪",
            HookStage::Running => "运行中",
            HookStage::Detaching => "detach 中",
            HookStage::Detached => "detach 中（等待 lldb 退出）",
        }
    }
}

type DiagSink = std::sync::Arc<std::sync::Mutex<Box<dyn std::io::Write + Send>>>;

struct HookProgress {
    stage: HookStage,
    stage_started: std::time::Instant,
    attached: bool,
    ready: bool,
    detach_done: bool,
    attach_failure_category: Option<&'static str>,
    cc_resolved: usize,
    cc_skipped: usize,
    probe_resolved: usize,
    probe_skipped: usize,
}

impl HookProgress {
    fn new(now: std::time::Instant) -> Self {
        Self {
            stage: HookStage::Attaching,
            stage_started: now,
            attached: false,
            ready: false,
            detach_done: false,
            attach_failure_category: None,
            cc_resolved: 0,
            cc_skipped: 0,
            probe_resolved: 0,
            probe_skipped: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HookHitStat {
    Cc {
        symbol: String,
        len32: u64,
        other: u64,
    },
    Probe {
        symbol: String,
        count: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HookProtocolEvent {
    Attached,
    AttachFailed(String),
    BreakpointResolved {
        symbol: String,
        locs: usize,
    },
    BreakpointSkipped {
        symbol: String,
    },
    Ready,
    Heartbeat {
        elapsed: u64,
        remaining: u64,
        keys: u64,
        hits: Vec<HookHitStat>,
    },
    Summary {
        elapsed: u64,
        keys: u64,
        hits: Vec<HookHitStat>,
    },
    DetachStart,
    DetachDone,
    DetachErr(String),
    ScriptErr(String),
}

fn parse_hook_key(line: &str) -> Option<String> {
    let key = line.strip_prefix(HOOK_KEY_PREFIX)?.trim();
    (key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| key.to_ascii_lowercase())
}

fn contains_long_hex(s: &str) -> bool {
    let mut run = 0usize;
    for b in s.bytes() {
        if b.is_ascii_hexdigit() {
            run += 1;
            if run >= 64 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let keep = max_chars.saturating_sub(1);
        let mut out: String = head.chars().take(keep).collect();
        out.push('…');
        out
    } else {
        head
    }
}

fn filter_lldb_stderr_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with("error:") {
        return None;
    }
    if contains_long_hex(trimmed) {
        return None;
    }
    Some(truncate_chars(trimmed, HOOK_STDERR_MAX_CHARS))
}

fn sanitize_hook_message(msg: &str) -> String {
    let trimmed = msg.trim();
    if trimmed.is_empty() {
        return "未知异常".to_string();
    }
    if contains_long_hex(trimmed) {
        return "（已过滤含敏感十六进制串的输出）".to_string();
    }
    truncate_chars(trimmed, HOOK_STDERR_MAX_CHARS)
}

fn is_valid_symbol_name(sym: &str) -> bool {
    !sym.is_empty()
        && sym.len() <= 64
        && sym
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
        && !contains_long_hex(sym)
}

fn classify_attach_error(line: &str) -> Option<&'static str> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("not allowed to attach")
        || lower.contains("permission denied")
        || lower.contains("operation not permitted")
        || lower.contains("task_for_pid")
        || lower.contains("developer mode")
        || lower.contains("entitlement")
        || lower.contains("hardened")
        || lower.contains("codesign")
        || lower.contains("unable to attach")
    {
        Some("权限不足或签名受限")
    } else if lower.contains("no such process")
        || lower.contains("could not find a process")
        || lower.contains("process does not exist")
        || lower.contains("invalid pid")
    {
        Some("目标进程不存在")
    } else if lower.contains("lost connection")
        || lower.contains("debugserver")
        || lower.contains("timed out")
    {
        Some("调试服务连接中断或超时")
    } else if lower.contains("attach") {
        Some("附加失败（其他原因）")
    } else {
        None
    }
}

fn classify_script_attach_failure(reason: &str) -> &'static str {
    match reason {
        "no_target" | "no_process" => "未获取到有效目标进程",
        _ => "附加失败（脚本初始化异常）",
    }
}

fn parse_hits_field(raw: &str) -> Vec<HookHitStat> {
    if raw.is_empty() || raw == "none" {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in raw.split(',') {
        let Some((sym, counts)) = item.split_once(':') else {
            continue;
        };
        if !is_valid_symbol_name(sym) {
            continue;
        }
        if let Some((l32_s, other_s)) = counts.split_once('/') {
            if let (Ok(len32), Ok(other)) = (l32_s.parse::<u64>(), other_s.parse::<u64>()) {
                out.push(HookHitStat::Cc {
                    symbol: sym.to_string(),
                    len32,
                    other,
                });
            }
        } else if let Ok(count) = counts.parse::<u64>() {
            out.push(HookHitStat::Probe {
                symbol: sym.to_string(),
                count,
            });
        }
    }
    out
}

fn format_hit_stats(hits: &[HookHitStat]) -> String {
    if hits.is_empty() {
        return "暂无命中".to_string();
    }
    hits.iter()
        .map(|h| match h {
            HookHitStat::Cc {
                symbol,
                len32,
                other,
            } => format!("{symbol}(32B:{len32}, 其他:{other})"),
            HookHitStat::Probe { symbol, count } => format!("{symbol}({count})"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_hook_event(line: &str) -> Option<HookProtocolEvent> {
    let rest = line.strip_prefix(HOOK_PREFIX)?.trim();
    if rest.starts_with("key ") || rest == "key" {
        return None;
    }
    if rest == "attached" {
        return Some(HookProtocolEvent::Attached);
    }
    if let Some(reason) = rest.strip_prefix("attach_failed") {
        return Some(HookProtocolEvent::AttachFailed(reason.trim().to_string()));
    }
    if rest == "ready" || rest.starts_with("ready ") {
        return Some(HookProtocolEvent::Ready);
    }
    if let Some(sym) = rest.strip_prefix("skip ") {
        let sym = sym.trim();
        if is_valid_symbol_name(sym) {
            return Some(HookProtocolEvent::BreakpointSkipped {
                symbol: sym.to_string(),
            });
        }
        return None;
    }
    if rest == "detach start" {
        return Some(HookProtocolEvent::DetachStart);
    }
    if rest == "detach done" {
        return Some(HookProtocolEvent::DetachDone);
    }
    if let Some(msg) = rest.strip_prefix("detach err") {
        return Some(HookProtocolEvent::DetachErr(sanitize_hook_message(msg)));
    }
    if let Some(msg) = rest.strip_prefix("err ") {
        return Some(HookProtocolEvent::ScriptErr(sanitize_hook_message(msg)));
    }
    if let Some(fields) = rest.strip_prefix("heartbeat ") {
        let mut elapsed = 0u64;
        let mut remaining = 0u64;
        let mut keys = 0u64;
        let mut hits = Vec::new();
        for tok in fields.split_whitespace() {
            if let Some(v) = tok.strip_prefix("elapsed=") {
                elapsed = v.parse().unwrap_or(elapsed);
            } else if let Some(v) = tok.strip_prefix("remaining=") {
                remaining = v.parse().unwrap_or(remaining);
            } else if let Some(v) = tok.strip_prefix("keys=") {
                keys = v.parse().unwrap_or(keys);
            } else if let Some(v) = tok.strip_prefix("hits=") {
                hits = parse_hits_field(v);
            }
        }
        return Some(HookProtocolEvent::Heartbeat {
            elapsed,
            remaining,
            keys,
            hits,
        });
    }
    if let Some(fields) = rest.strip_prefix("summary ") {
        let mut elapsed = 0u64;
        let mut keys = 0u64;
        let mut hits = Vec::new();
        for tok in fields.split_whitespace() {
            if let Some(v) = tok.strip_prefix("elapsed=") {
                elapsed = v.parse().unwrap_or(elapsed);
            } else if let Some(v) = tok.strip_prefix("keys=") {
                keys = v.parse().unwrap_or(keys);
            } else if let Some(v) = tok.strip_prefix("hits=") {
                hits = parse_hits_field(v);
            }
        }
        return Some(HookProtocolEvent::Summary {
            elapsed,
            keys,
            hits,
        });
    }
    // `<symbol> locs=<n>`
    let mut parts = rest.split_whitespace();
    let sym = parts.next()?;
    let locs_tok = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let locs_str = locs_tok.strip_prefix("locs=")?;
    let locs = locs_str.parse::<usize>().ok()?;
    if !is_valid_symbol_name(sym) {
        return None;
    }
    Some(HookProtocolEvent::BreakpointResolved {
        symbol: sym.to_string(),
        locs,
    })
}

fn emit_diag(sink: &DiagSink, msg: &str) {
    use std::io::Write;
    if let Ok(mut w) = sink.lock() {
        let _ = writeln!(w, "{msg}");
        let _ = w.flush();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetProcessState {
    Running,
    Stopped,
    Exited,
}

fn is_ps_state_stopped(state: &str) -> bool {
    state.trim().starts_with('T')
}

fn query_target_process_state_via_ps(pid: libc::pid_t) -> TargetProcessState {
    let Ok(output) = Command::new("ps")
        .args(["-o", "state=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()
    else {
        return TargetProcessState::Exited;
    };
    if !output.status.success() {
        return TargetProcessState::Exited;
    }
    let state = String::from_utf8_lossy(&output.stdout);
    let state = state.trim();
    if state.is_empty() || state.starts_with('Z') {
        TargetProcessState::Exited
    } else if is_ps_state_stopped(state) {
        TargetProcessState::Stopped
    } else {
        TargetProcessState::Running
    }
}

fn query_target_process_state(pid: libc::pid_t) -> TargetProcessState {
    if pid <= 0 {
        return TargetProcessState::Exited;
    }
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let expected = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most `expected` bytes into `info` for PROC_PIDTBSDINFO.
    let ret = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast::<libc::c_void>(),
            expected,
        )
    };
    if ret == expected {
        if info.pbi_status == libc::SSTOP {
            return TargetProcessState::Stopped;
        }
        if info.pbi_status == libc::SZOMB {
            return TargetProcessState::Exited;
        }
        return TargetProcessState::Running;
    }
    if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        return TargetProcessState::Exited;
    }
    query_target_process_state_via_ps(pid)
}

/// 看门狗强杀或 lldb 异常退出后的兜底：若目标进程仍停在暂停（T）状态，发送 SIGCONT 恢复。
/// 目标进程已退出或非暂停状态时直接忽略。
fn resume_stopped_target_if_needed(pid: libc::pid_t) -> bool {
    if pid <= 1 {
        return false;
    }
    if query_target_process_state(pid) != TargetProcessState::Stopped {
        return false;
    }
    // SAFETY: sending SIGCONT to a verified stopped target pid (> 1) so it is not left in T state.
    unsafe { libc::kill(pid, libc::SIGCONT) == 0 }
}

fn terminate_lldb_gracefully(
    child: &mut std::process::Child,
    term_grace: Duration,
) -> Result<std::process::ExitStatus> {
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: sending SIGTERM to our own child process pid before escalating to SIGKILL.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    let deadline = std::time::Instant::now() + term_grace;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                return child.wait().context("回收 lldb 失败");
            }
        }
    }
}

fn run_lldb_hook(lldb: &std::path::Path, pid: libc::pid_t, seconds: u64) -> Result<Vec<String>> {
    let sink: DiagSink = std::sync::Arc::new(std::sync::Mutex::new(Box::new(std::io::stderr())));
    run_lldb_hook_with(lldb, pid, seconds, HookTimeouts::default(), sink)
}

fn run_lldb_hook_with(
    lldb: &std::path::Path,
    pid: libc::pid_t,
    seconds: u64,
    timeouts: HookTimeouts,
    diag: DiagSink,
) -> Result<Vec<String>> {
    // Script contains no secrets and is passed in memory: no temporary files to
    // leave behind on interruption. Never include raw debugger output in errors.
    let script = serde_json::to_string(&lldb_hook_script(seconds))?;
    let mut child = Command::new(lldb)
        .args([
            "-p",
            &pid.to_string(),
            "--batch",
            "-o",
            &format!("script exec({script})"),
            "-o",
            "script _wx_run()",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("启动 lldb 失败")?;

    let progress = std::sync::Arc::new(std::sync::Mutex::new(HookProgress::new(
        std::time::Instant::now(),
    )));
    emit_diag(&diag, "[hook] lldb 已启动，正在附加 lldb…");

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let stdout_progress = std::sync::Arc::clone(&progress);
    let stdout_diag = std::sync::Arc::clone(&diag);
    let stdout_reader = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        let mut keys = Vec::new();
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(key) = parse_hook_key(&line) {
                if !keys.contains(&key) {
                    keys.push(key);
                }
                continue;
            }
            let Some(event) = parse_hook_event(&line) else {
                continue;
            };
            handle_hook_event(event, seconds, &stdout_progress, &stdout_diag);
        }
        keys
    });

    let stderr_progress = std::sync::Arc::clone(&progress);
    let stderr_diag = std::sync::Arc::clone(&diag);
    let stderr_reader = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let Some(filtered) = filter_lldb_stderr_line(&line) else {
                continue;
            };
            if let Some(cat) = classify_attach_error(&filtered) {
                if let Ok(mut p) = stderr_progress.lock() {
                    if p.attach_failure_category.is_none() {
                        p.attach_failure_category = Some(cat);
                    }
                }
            }
            emit_diag(&stderr_diag, &format!("[hook] lldb stderr: {filtered}"));
        }
    });

    let mut killed_stage: Option<(HookStage, u64)> = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let (stage, elapsed) = {
                    let p = progress.lock().unwrap();
                    (p.stage, p.stage_started.elapsed())
                };
                let limit = match stage {
                    HookStage::Attaching => timeouts.attach_ready,
                    HookStage::Running => {
                        Duration::from_secs(seconds).saturating_add(timeouts.run_grace)
                    }
                    HookStage::Detaching | HookStage::Detached => timeouts.detach,
                };
                if elapsed > limit {
                    killed_stage = Some((stage, elapsed.as_secs()));
                    match stage {
                        HookStage::Attaching => emit_diag(
                            &diag,
                            &format!(
                                "[hook] 附加/就绪超时（已等待 {}s，卡在阶段：{}），正在结束 lldb…",
                                elapsed.as_secs(),
                                stage.label()
                            ),
                        ),
                        HookStage::Running => emit_diag(
                            &diag,
                            &format!(
                                "[hook] 看门狗超时，正在强制结束 lldb（卡在阶段：{}，阶段已耗时 {}s）",
                                stage.label(),
                                elapsed.as_secs()
                            ),
                        ),
                        HookStage::Detaching | HookStage::Detached => emit_diag(
                            &diag,
                            &format!(
                                "[hook] detach 超时，正在强制结束 lldb（卡在阶段：{}，阶段已耗时 {}s）",
                                stage.label(),
                                elapsed.as_secs()
                            ),
                        ),
                    }
                    break terminate_lldb_gracefully(&mut child, timeouts.term_grace)?;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let stage = progress.lock().unwrap().stage;
                killed_stage = Some((stage, 0));
                break terminate_lldb_gracefully(&mut child, timeouts.term_grace)?;
            }
        }
    };

    let keys = stdout_reader
        .join()
        .map_err(|_| anyhow::anyhow!("读取 lldb stdout 失败"))?;
    let _ = stderr_reader.join();

    let snapshot = {
        let p = progress.lock().unwrap();
        (
            p.stage,
            p.attached,
            p.ready,
            p.detach_done,
            p.attach_failure_category,
        )
    };
    let (final_stage, attached, ready, detach_done, attach_cat) = snapshot;

    if let Some((stage, _)) = killed_stage {
        let resumed_target = resume_stopped_target_if_needed(pid);
        let resume_note = if resumed_target {
            "，已恢复被暂停的进程"
        } else {
            ""
        };
        if !attached && stage == HookStage::Attaching {
            let cat = attach_cat.unwrap_or("附加或初始化超时");
            emit_diag(&diag, &format!("[hook] 附加失败（原因类别：{cat}）"));
        }
        emit_diag(
            &diag,
            &format!(
                "[hook] 退出原因：看门狗超时强杀（卡在阶段：{}，{status}{resume_note}）",
                stage.label()
            ),
        );
        if keys.is_empty() {
            match stage {
                HookStage::Attaching => {
                    bail!("lldb 附加/就绪超时（未收到就绪信号{resume_note}）")
                }
                HookStage::Running => {
                    bail!("lldb 运行阶段超时被强杀（卡在运行中{resume_note}）")
                }
                HookStage::Detaching | HookStage::Detached => {
                    bail!("lldb detach 超时被强杀（卡在 detach 中{resume_note}）")
                }
            }
        }
        return Ok(keys);
    }

    if !attached {
        if let Some(cat) = attach_cat {
            emit_diag(&diag, &format!("[hook] 附加失败（原因类别：{cat}）"));
        } else if !status.success() {
            emit_diag(&diag, "[hook] 附加失败（原因类别：未知原因）");
        }
    }

    if status.success() {
        if detach_done {
            emit_diag(
                &diag,
                &format!("[hook] 退出原因：正常结束（detach 完成，{status}）"),
            );
        } else if !ready {
            emit_diag(&diag, &format!("[hook] 退出原因：未就绪即退出（{status}）"));
        } else {
            let resumed_target = resume_stopped_target_if_needed(pid);
            let resume_note = if resumed_target {
                "，已恢复被暂停的进程"
            } else {
                ""
            };
            emit_diag(
                &diag,
                &format!(
                    "[hook] 退出原因：进程提前结束（未收到 detach 完成，{status}{resume_note}）"
                ),
            );
        }
        return Ok(keys);
    }

    let resumed_target = resume_stopped_target_if_needed(pid);
    let resume_note = if resumed_target {
        "，已恢复被暂停的进程"
    } else {
        ""
    };
    emit_diag(
        &diag,
        &format!(
            "[hook] 退出原因：lldb 异常退出（{status}，最后阶段：{}{resume_note}）",
            final_stage.label()
        ),
    );
    if keys.is_empty() {
        if !attached {
            if let Some(cat) = attach_cat {
                bail!("lldb 附加失败（{cat}，{status}）");
            }
            bail!("lldb 未附加即退出（{status}）");
        }
        if !ready {
            bail!("lldb 未就绪即退出（{status}）");
        }
        bail!("lldb 退出异常: {status}");
    }
    Ok(keys)
}

fn handle_hook_event(
    event: HookProtocolEvent,
    seconds: u64,
    progress: &std::sync::Arc<std::sync::Mutex<HookProgress>>,
    diag: &DiagSink,
) {
    match event {
        HookProtocolEvent::Attached => {
            if let Ok(mut p) = progress.lock() {
                p.attached = true;
            }
            emit_diag(diag, "[hook] 已附加到微信进程，正在解析断点符号…");
        }
        HookProtocolEvent::AttachFailed(reason) => {
            let cat = classify_script_attach_failure(&reason);
            if let Ok(mut p) = progress.lock() {
                p.attach_failure_category = Some(cat);
            }
            emit_diag(diag, &format!("[hook] 附加失败（原因类别：{cat}）"));
        }
        HookProtocolEvent::BreakpointResolved { symbol, locs } => {
            let is_core = CC_KEY_SYMBOLS.contains(&symbol.as_str());
            if let Ok(mut p) = progress.lock() {
                p.attached = true;
                if locs == 0 {
                    if is_core {
                        p.cc_skipped += 1;
                    } else {
                        p.probe_skipped += 1;
                    }
                } else if is_core {
                    p.cc_resolved += 1;
                } else {
                    p.probe_resolved += 1;
                }
            }
            let role = if is_core {
                "取钥+计数"
            } else {
                "仅计数"
            };
            emit_diag(
                diag,
                &format!("[hook] 断点已解析: {symbol} (位置数={locs}, {role})"),
            );
        }
        HookProtocolEvent::BreakpointSkipped { symbol } => {
            let is_core = CC_KEY_SYMBOLS.contains(&symbol.as_str());
            if let Ok(mut p) = progress.lock() {
                p.attached = true;
                if is_core {
                    p.cc_skipped += 1;
                } else {
                    p.probe_skipped += 1;
                }
            }
            emit_diag(diag, &format!("[hook] 断点跳过: {symbol} (位置数=0)"));
        }
        HookProtocolEvent::Ready => {
            let (resolved, skipped, cc_resolved) = {
                let mut p = progress.lock().unwrap();
                p.attached = true;
                p.ready = true;
                p.stage = HookStage::Running;
                p.stage_started = std::time::Instant::now();
                (
                    p.cc_resolved + p.probe_resolved,
                    p.cc_skipped + p.probe_skipped,
                    p.cc_resolved,
                )
            };
            emit_diag(
                diag,
                &format!(
                    "[hook] 已就绪（已解析 {resolved} 个符号，跳过 {skipped} 个），开始计时 {seconds}s（到期自动 detach）。"
                ),
            );
            if cc_resolved == 0 {
                emit_diag(
                    diag,
                    "[hook] 警告：4 个核心 CommonCrypto 取钥符号均为 locs=0，本次无法通过 CommonCrypto 捕获密钥，仅统计其他命中。",
                );
            }
            emit_diag(
                diag,
                &format!(
                    "[hook] 请现在在微信里操作：如果微信还停在登录界面，现在扫码登录；然后打开有图片的会话、点开大图（hook 就绪前已打开的库不会再被捕获），剩余 {seconds}s。"
                ),
            );
        }
        HookProtocolEvent::Heartbeat {
            elapsed,
            remaining,
            keys,
            hits,
        } => {
            emit_diag(
                diag,
                &format!(
                    "[hook] 心跳（已运行 {elapsed}s，剩余 {remaining}s，捕获候选 {keys} 个）：{}",
                    format_hit_stats(&hits)
                ),
            );
        }
        HookProtocolEvent::Summary {
            elapsed,
            keys,
            hits,
        } => {
            emit_diag(
                diag,
                &format!(
                    "[hook] 命中汇总（共监测 {elapsed}s，捕获候选 {keys} 个）：{}",
                    format_hit_stats(&hits)
                ),
            );
        }
        HookProtocolEvent::DetachStart => {
            if let Ok(mut p) = progress.lock() {
                p.stage = HookStage::Detaching;
                p.stage_started = std::time::Instant::now();
            }
            emit_diag(diag, "[hook] 监测结束，开始 detach…");
        }
        HookProtocolEvent::DetachDone => {
            if let Ok(mut p) = progress.lock() {
                p.detach_done = true;
                p.stage = HookStage::Detached;
                p.stage_started = std::time::Instant::now();
            }
            emit_diag(diag, "[hook] detach 完成。");
        }
        HookProtocolEvent::DetachErr(msg) => {
            emit_diag(diag, &format!("[hook] detach 异常：{msg}"));
        }
        HookProtocolEvent::ScriptErr(msg) => {
            emit_diag(diag, &format!("[hook] 脚本异常：{msg}"));
        }
    }
}

fn find_lldb() -> Option<PathBuf> {
    let candidates = [
        "lldb",
        "/usr/bin/lldb",
        "/Library/Developer/CommandLineTools/usr/bin/lldb",
        "/Applications/Xcode.app/Contents/Developer/usr/bin/lldb",
        "/opt/homebrew/opt/llvm/bin/lldb",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if c == "lldb" {
            if Command::new("which")
                .arg("lldb")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
            {
                return Some(PathBuf::from("lldb"));
            }
        } else if p.exists() {
            return Some(p);
        }
    }
    None
}

fn lldb_hook_script(seconds: u64) -> String {
    // arm64 ABI:
    //   CCCryptorCreate(op, alg, options, key, keyLength, iv, cryptorRef)
    //     x3=key, x4=keyLength
    //   CCCryptorCreateWithMode(op, mode, alg, padding, iv, key, keyLength, ...)
    //     x5=key, x6=keyLength
    //
    // Only the 4 original CommonCrypto symbols read memory (32 bytes when keyLength == 32).
    // All 8 additional symbols are strictly count-only (no register/memory reads).
    let cc_list = CC_KEY_SYMBOLS
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let probe_list = COUNT_ONLY_SYMBOLS
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"# auto-generated by wx-cli
import lldb
import threading
import time

SECONDS = {seconds}
HEARTBEAT_INTERVAL = 10
STOP_WAIT_TIMEOUT = 5.0
STOP_RETRY_INTERVAL = 0.25
CC_KEY_SYMBOLS = [{cc_list}]
COUNT_ONLY_SYMBOLS = [{probe_list}]

captured = set()
cc_counts = dict()
probe_counts = dict()
resolved_symbols = set()
_bp_names = dict()
_lock = threading.Lock()

_debugger = None
_target = None
_process = None
_attached = False
_expired = False
_summary_emitted = False
_detach_started = False
_detached = False
_start_ts = 0.0

def _try_read(process, key_ptr, key_len):
    if key_len != 32 or not key_ptr:
        return
    err = lldb.SBError()
    data = process.ReadMemory(key_ptr, 32, err)
    if not err.Success() or not data or len(data) != 32:
        return
    hx = bytes(data).hex()
    with _lock:
        if hx in captured:
            return
        captured.add(hx)
    print("[wx-cli hook] key " + hx, flush=True)

def _record_cc(sym, is_len32):
    with _lock:
        pair = cc_counts.get(sym)
        if pair is None:
            pair = [0, 0]
            cc_counts[sym] = pair
        if is_len32:
            pair[0] += 1
        else:
            pair[1] += 1

def on_cc(frame, bp_loc, _dict):
    if _expired:
        return False
    try:
        sym = _bp_names.get(bp_loc.GetBreakpoint().GetID(), "unknown")
        process = frame.GetThread().GetProcess()
        arch = process.GetTarget().GetTriple()
        if "arm64" in arch or "aarch64" in arch:
            x3 = frame.FindRegister("x3").GetValueAsUnsigned()
            x4 = frame.FindRegister("x4").GetValueAsUnsigned()
            x5 = frame.FindRegister("x5").GetValueAsUnsigned()
            x6 = frame.FindRegister("x6").GetValueAsUnsigned()
            is_len32 = (x6 == 32) if sym == "CCCryptorCreateWithMode" else (x4 == 32)
            _record_cc(sym, is_len32)
            _try_read(process, x3, x4)
            _try_read(process, x5, x6)
        else:
            rcx = frame.FindRegister("rcx").GetValueAsUnsigned()
            r8 = frame.FindRegister("r8").GetValueAsUnsigned()
            r9 = frame.FindRegister("r9").GetValueAsUnsigned()
            is_len32 = True if sym == "CCCryptorCreateWithMode" else (r8 == 32)
            _record_cc(sym, is_len32)
            _try_read(process, rcx, r8)
            _try_read(process, r9, 32)
    except Exception as e:
        print("[wx-cli hook] err " + str(e), flush=True)
    return False

def on_count(frame, bp_loc, _dict):
    if _expired:
        return False
    try:
        sym = _bp_names.get(bp_loc.GetBreakpoint().GetID(), "unknown")
        with _lock:
            probe_counts[sym] = probe_counts.get(sym, 0) + 1
    except Exception as e:
        print("[wx-cli hook] err " + str(e), flush=True)
    return False

def _format_hits(include_resolved_zeros):
    parts = []
    with _lock:
        for name in CC_KEY_SYMBOLS:
            l32, other = cc_counts.get(name, [0, 0])
            if include_resolved_zeros or l32 > 0 or other > 0:
                parts.append(name + ":" + str(l32) + "/" + str(other))
        for name in COUNT_ONLY_SYMBOLS:
            cnt = probe_counts.get(name, 0)
            if (include_resolved_zeros and name in resolved_symbols) or cnt > 0:
                parts.append(name + ":" + str(cnt))
    return ",".join(parts) if parts else "none"

def _emit_heartbeat(now, deadline):
    elapsed = int(max(0.0, now - _start_ts))
    remaining = int(max(0.0, deadline - now))
    with _lock:
        nkeys = len(captured)
    print(
        "[wx-cli hook] heartbeat elapsed="
        + str(elapsed)
        + " remaining="
        + str(remaining)
        + " keys="
        + str(nkeys)
        + " hits="
        + _format_hits(False),
        flush=True,
    )

def _emit_summary():
    global _summary_emitted
    if _summary_emitted:
        return
    _summary_emitted = True
    elapsed = int(max(0.0, time.monotonic() - _start_ts)) if _start_ts > 0.0 else 0
    with _lock:
        nkeys = len(captured)
    print(
        "[wx-cli hook] summary elapsed="
        + str(elapsed)
        + " keys="
        + str(nkeys)
        + " hits="
        + _format_hits(True),
        flush=True,
    )

def _emit_detach_start():
    global _detach_started
    if _detach_started:
        return
    _detach_started = True
    print("[wx-cli hook] detach start", flush=True)

def _is_breakpoint_stop(process):
    try:
        n = process.GetNumThreads()
        for i in range(n):
            th = process.GetThreadAtIndex(i)
            if th is not None and th.IsValid() and th.GetStopReason() == lldb.eStopReasonBreakpoint:
                return True
    except Exception:
        pass
    return False

def _handle_process_event(event):
    if hasattr(lldb.SBProcess, "EventIsProcessEvent") and not lldb.SBProcess.EventIsProcessEvent(event):
        return False
    state = lldb.SBProcess.GetStateFromEvent(event)
    if state in (lldb.eStateExited, lldb.eStateCrashed):
        print("[wx-cli hook] err target process ended early state=" + str(state), flush=True)
        return True
    if state == lldb.eStateDetached:
        return True
    if state == lldb.eStateStopped:
        restarted = False
        if hasattr(lldb.SBProcess, "GetRestartedFromEvent"):
            restarted = bool(lldb.SBProcess.GetRestartedFromEvent(event))
        if restarted:
            return False
        if _process.GetState() == lldb.eStateStopped:
            if _is_breakpoint_stop(_process):
                _process.Continue()
                return False
            print("[wx-cli hook] err process stopped early before timer expired", flush=True)
            return True
    return False

def _wait_stopped(listener, timeout_s):
    if _process is None or not _process.IsValid():
        return True
    state = _process.GetState()
    if state in (lldb.eStateStopped, lldb.eStateDetached, lldb.eStateExited, lldb.eStateInvalid):
        return True
    stop_deadline = time.monotonic() + timeout_s
    next_retry = 0.0
    ev = lldb.SBEvent()
    while True:
        now = time.monotonic()
        if now >= next_retry:
            try:
                _process.Stop()
            except Exception as e:
                print("[wx-cli hook] detach err stop failed: " + str(e), flush=True)
            next_retry = time.monotonic() + STOP_RETRY_INTERVAL
        if listener is not None:
            while listener.WaitForEvent(0, ev):
                if hasattr(lldb.SBProcess, "EventIsProcessEvent") and not lldb.SBProcess.EventIsProcessEvent(ev):
                    continue
                ev_state = lldb.SBProcess.GetStateFromEvent(ev)
                if ev_state in (lldb.eStateDetached, lldb.eStateExited, lldb.eStateInvalid):
                    return True
                if ev_state == lldb.eStateStopped:
                    restarted = False
                    if hasattr(lldb.SBProcess, "GetRestartedFromEvent"):
                        restarted = bool(lldb.SBProcess.GetRestartedFromEvent(ev))
                    if not restarted and _process.GetState() == lldb.eStateStopped:
                        return True
        state = _process.GetState()
        if state in (lldb.eStateStopped, lldb.eStateDetached, lldb.eStateExited, lldb.eStateInvalid):
            return True
        now = time.monotonic()
        if now >= stop_deadline:
            return False
        time.sleep(min(0.05, stop_deadline - now))

def _do_detach(listener):
    global _detached
    if _detached:
        return
    _detached = True
    try:
        if _process is None or not _process.IsValid():
            if _target is not None and _target.IsValid():
                _target.DeleteAllBreakpoints()
            print("[wx-cli hook] detach done", flush=True)
            return
        state = _process.GetState()
        if state in (lldb.eStateDetached, lldb.eStateExited, lldb.eStateInvalid):
            if _target is not None and _target.IsValid():
                _target.DeleteAllBreakpoints()
            print("[wx-cli hook] detach done", flush=True)
            return
        stopped = _wait_stopped(listener, STOP_WAIT_TIMEOUT)
        if not stopped:
            print("[wx-cli hook] detach err process did not stop within timeout", flush=True)
        if _target is not None and _target.IsValid():
            _target.DeleteAllBreakpoints()
        state = _process.GetState()
        if state in (lldb.eStateDetached, lldb.eStateExited, lldb.eStateInvalid):
            print("[wx-cli hook] detach done", flush=True)
            return
        err = _process.Detach(False)
        if err.Success():
            print("[wx-cli hook] detach done", flush=True)
        else:
            msg = err.GetCString() if hasattr(err, "GetCString") else str(err)
            print("[wx-cli hook] detach err " + str(msg or "unknown"), flush=True)
            if _process.GetState() == lldb.eStateStopped:
                _process.Continue()
    except Exception as e:
        print("[wx-cli hook] detach err " + str(e), flush=True)
        try:
            if _process is not None and _process.IsValid() and _process.GetState() == lldb.eStateStopped:
                _process.Continue()
        except Exception:
            pass

def _wx_run():
    global _expired, _start_ts
    if not _attached or _process is None or not _process.IsValid() or _debugger is None:
        return
    listener = None
    broadcaster = None
    try:
        _debugger.SetAsync(True)
        listener = lldb.SBListener("wx_hook")
        broadcaster = _process.GetBroadcaster()
        broadcaster.AddListener(listener, lldb.SBProcess.eBroadcastBitStateChanged)
        _start_ts = time.monotonic()
        continue_ok = True
        if SECONDS > 0 and _process.GetState() == lldb.eStateStopped:
            err = _process.Continue()
            if err is not None and hasattr(err, "Fail") and err.Fail():
                msg = err.GetCString() if hasattr(err, "GetCString") else str(err)
                print("[wx-cli hook] err continue failed: " + str(msg or "unknown"), flush=True)
                continue_ok = False
        deadline = _start_ts + SECONDS
        next_hb = _start_ts + HEARTBEAT_INTERVAL
        event = lldb.SBEvent()
        while continue_ok:
            now = time.monotonic()
            if now >= deadline:
                break
            if now >= next_hb:
                _emit_heartbeat(now, deadline)
                while next_hb <= now:
                    next_hb += HEARTBEAT_INTERVAL
            remaining = deadline - now
            if remaining >= 1.0:
                got = listener.WaitForEvent(1, event)
            else:
                got = listener.WaitForEvent(0, event)
                if not got:
                    time.sleep(min(0.05, remaining))
            if not got:
                state = _process.GetState()
                if state in (lldb.eStateExited, lldb.eStateCrashed, lldb.eStateDetached):
                    if state in (lldb.eStateExited, lldb.eStateCrashed):
                        print("[wx-cli hook] err target process ended early state=" + str(state), flush=True)
                    break
                continue
            if _handle_process_event(event):
                break
    except Exception as e:
        print("[wx-cli hook] err " + str(e), flush=True)
    finally:
        _expired = True
        _emit_summary()
        _emit_detach_start()
        _do_detach(listener)
        if broadcaster is not None and listener is not None:
            try:
                broadcaster.RemoveListener(listener, lldb.SBProcess.eBroadcastBitStateChanged)
            except Exception:
                pass
        try:
            _debugger.SetAsync(False)
        except Exception:
            pass

def _bind_callback(bp, fn_name, sym):
    try:
        err = bp.SetScriptCallbackFunction(fn_name, lldb.SBStructuredData())
        if err is not None and hasattr(err, "Fail") and err.Fail():
            msg = err.GetCString() if hasattr(err, "GetCString") else str(err)
            print("[wx-cli hook] err callback bind failed " + sym + ": " + str(msg or "unknown"), flush=True)
            return False
        return True
    except TypeError:
        bp.SetScriptCallbackFunction(fn_name)
        return True

def __lldb_init_module(debugger, _internal_dict):
    global _debugger, _target, _process, _attached, _start_ts
    _debugger = debugger
    _target = debugger.GetSelectedTarget()
    if not _target or not _target.IsValid():
        print("[wx-cli hook] attach_failed no_target", flush=True)
        return
    _process = _target.GetProcess()
    if not _process or not _process.IsValid() or _process.GetProcessID() == lldb.LLDB_INVALID_PROCESS_ID:
        print("[wx-cli hook] attach_failed no_process", flush=True)
        return
    _attached = True
    print("[wx-cli hook] attached", flush=True)
    for name in CC_KEY_SYMBOLS:
        bp = _target.BreakpointCreateByName(name)
        n = bp.GetNumLocations()
        if n == 0:
            print("[wx-cli hook] skip " + name, flush=True)
            continue
        _bp_names[bp.GetID()] = name
        resolved_symbols.add(name)
        _bind_callback(bp, "on_cc", name)
        bp.SetAutoContinue(True)
        print("[wx-cli hook] " + name + " locs=" + str(n), flush=True)
    for name in COUNT_ONLY_SYMBOLS:
        bp = _target.BreakpointCreateByName(name)
        n = bp.GetNumLocations()
        if n == 0:
            print("[wx-cli hook] skip " + name, flush=True)
            continue
        _bp_names[bp.GetID()] = name
        resolved_symbols.add(name)
        _bind_callback(bp, "on_count", name)
        bp.SetAutoContinue(True)
        print("[wx-cli hook] " + name + " locs=" + str(n), flush=True)
    _start_ts = time.monotonic()
    print("[wx-cli hook] ready", flush=True)

__lldb_init_module(lldb.debugger, dict())
"#
    )
}

pub(crate) fn search_pattern(buf: &[u8], results: &mut Vec<(String, String)>) {
    scan_key_patterns(buf, results);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_pipe_is_private_and_deduplicated() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("wx-hook-synthetic-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let program = root.join("fake-lldb");
        // Generate synthetic keys at runtime, including duplicates and stderr noise.
        // The fake also checks during execution that no hook files were created.
        std::fs::write(
            &program,
            r#"#!/bin/sh
for arg in "$@"; do
  case "$arg" in *keys.txt*|*wx_hook.py*) exit 8;; esac
done
key=$(printf '%064d' 0)
for file in "$(dirname "$0")"/*; do
  if /usr/bin/grep -q "$key" "$file"; then exit 9; fi
done
printf 'noise\n[wx-cli hook] key invalid\n'
printf '[wx-cli hook] key %064d\n' 0 0
printf '%064d\n' 0 >&2
"#,
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let keys = run_lldb_hook(&program, 1, 0).unwrap();
        assert_eq!(keys, vec!["0".repeat(64)]);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        assert!(!String::from_utf8(std::fs::read(&program).unwrap())
            .unwrap()
            .contains(&keys[0]));
        assert!(parse_hook_key(&format!("noise {}", keys[0])).is_none());
        assert_eq!(
            parse_hook_key(&format!("{HOOK_KEY_PREFIX}{}", "AB".repeat(32))),
            Some("ab".repeat(32))
        );
        std::fs::write(&program, "#!/bin/sh\nprintf '%064d\\n' 0 >&2\nexit 1\n").unwrap();
        let error = run_lldb_hook(&program, 1, 0).unwrap_err().to_string();
        assert!(!error.contains(&keys[0]));
        let script = lldb_hook_script(1);
        assert!(!script.contains("open("));
        assert!(!script.contains("keys.txt"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hook_spawn_notice_stderr() {
        const CHILD_ENV: &str = "WX_TEST_HOOK_NOTICE_CHILD";
        if std::env::var_os(CHILD_ENV).is_some() {
            // A harmless fake debugger: no real process is attached.
            run_lldb_hook(std::path::Path::new("/usr/bin/true"), 987654321, 180).unwrap();
            return;
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "scanner::macos::tests::hook_spawn_notice_stderr",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .output()
            .unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("正在附加 lldb…"), "got stderr: {stderr}");
        assert!(stderr.contains("未就绪即退出"), "got stderr: {stderr}");
        assert!(
            !stderr.contains("请现在在微信里操作"),
            "must not prompt user before ready: {stderr}"
        );
        assert!(!stderr.contains("987654321"));
        assert!(!stderr.contains("/usr/bin/true"));
        assert!(!stderr.contains(&std::process::id().to_string()));
    }

    struct SharedBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for SharedBuffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn make_test_diag() -> (DiagSink, std::sync::Arc<std::sync::Mutex<Vec<u8>>>) {
        let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink: DiagSink = std::sync::Arc::new(std::sync::Mutex::new(Box::new(SharedBuffer(
            std::sync::Arc::clone(&buf),
        ))));
        (sink, buf)
    }

    fn take_diag_string(buf: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>) -> String {
        String::from_utf8(buf.lock().unwrap().clone()).unwrap()
    }

    fn make_fake_lldb(label: &str, body: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "wx-hook-m13-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let program = root.join("fake-lldb");
        std::fs::write(&program, body).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        (root, program)
    }

    #[test]
    fn hook_normal_ready_heartbeat_summary_and_detach() {
        let (root, program) = make_fake_lldb(
            "normal",
            r#"#!/bin/sh
printf '(lldb) process attach --pid 1\n'
printf '[wx-cli hook] attached\n'
printf '[wx-cli hook] CCCryptorCreate locs=2\n'
printf '[wx-cli hook] CCCrypt locs=1\n'
printf '[wx-cli hook] skip CCCryptorCreateWithMode\n'
printf '[wx-cli hook] CCCryptorCreateFromData locs=1\n'
printf '[wx-cli hook] CCKeyDerivationPBKDF locs=1\n'
printf '[wx-cli hook] CCHmacInit locs=1\n'
printf '[wx-cli hook] CCHmac locs=1\n'
printf '[wx-cli hook] skip EVP_CipherInit_ex\n'
printf '[wx-cli hook] skip sqlite3_key\n'
printf '[wx-cli hook] ready\n'
printf '[wx-cli hook] key %064d\n' 7
printf '[wx-cli hook] heartbeat elapsed=10 remaining=35 keys=1 hits=CCCryptorCreate:2/5,CCHmac:14\n'
printf '[wx-cli hook] summary elapsed=45 keys=1 hits=CCCryptorCreate:3/7,CCCrypt:0/2,CCCryptorCreateWithMode:0/0,CCCryptorCreateFromData:0/0,CCHmac:20\n'
printf '[wx-cli hook] detach start\n'
printf '[wx-cli hook] detach done\n'
"#,
        );
        let (diag, buf) = make_test_diag();
        let keys = run_lldb_hook_with(&program, 1, 45, HookTimeouts::default(), diag).unwrap();
        let expected_key = format!("{:064}", 7);
        assert_eq!(keys, vec![expected_key.clone()]);

        let out = take_diag_string(&buf);
        assert!(out.contains("正在附加 lldb…"), "{out}");
        assert!(out.contains("已附加到微信进程"), "{out}");
        assert!(
            out.contains("断点已解析: CCCryptorCreate (位置数=2, 取钥+计数)"),
            "{out}"
        );
        assert!(
            out.contains("断点已解析: CCHmac (位置数=1, 仅计数)"),
            "{out}"
        );
        assert!(
            out.contains("断点跳过: CCCryptorCreateWithMode (位置数=0)"),
            "{out}"
        );
        let ready_idx = out.find("[hook] 已就绪").unwrap();
        let action_idx = out.find("请现在在微信里操作").unwrap();
        assert!(action_idx > ready_idx, "action prompt must follow ready");
        assert!(out.contains("剩余 45s"), "{out}");
        assert!(
            out.contains("心跳（已运行 10s，剩余 35s，捕获候选 1 个）：CCCryptorCreate(32B:2, 其他:5), CCHmac(14)"),
            "{out}"
        );
        assert!(
            out.contains("命中汇总（共监测 45s，捕获候选 1 个）：CCCryptorCreate(32B:3, 其他:7), CCCrypt(32B:0, 其他:2), CCCryptorCreateWithMode(32B:0, 其他:0), CCCryptorCreateFromData(32B:0, 其他:0), CCHmac(20)"),
            "{out}"
        );
        assert!(out.contains("开始 detach"), "{out}");
        assert!(out.contains("detach 完成"), "{out}");
        assert!(out.contains("退出原因：正常结束（detach 完成"), "{out}");
        assert!(
            !out.contains(&expected_key),
            "diagnostic output must never leak keys: {out}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hook_all_symbols_skipped_warns_at_ready() {
        let (root, program) = make_fake_lldb(
            "all-skip",
            r#"#!/bin/sh
printf '[wx-cli hook] attached\n'
printf '[wx-cli hook] skip CCCryptorCreate\n'
printf '[wx-cli hook] skip CCCrypt\n'
printf '[wx-cli hook] skip CCCryptorCreateWithMode\n'
printf '[wx-cli hook] skip CCCryptorCreateFromData\n'
printf '[wx-cli hook] skip CCKeyDerivationPBKDF\n'
printf '[wx-cli hook] skip CCHmacInit\n'
printf '[wx-cli hook] skip CCHmac\n'
printf '[wx-cli hook] skip EVP_CipherInit_ex\n'
printf '[wx-cli hook] skip EVP_EncryptInit_ex\n'
printf '[wx-cli hook] skip EVP_DecryptInit_ex\n'
printf '[wx-cli hook] skip sqlite3_key\n'
printf '[wx-cli hook] skip sqlite3_key_v2\n'
printf '[wx-cli hook] ready\n'
printf '[wx-cli hook] heartbeat elapsed=10 remaining=20 keys=0 hits=none\n'
printf '[wx-cli hook] summary elapsed=30 keys=0 hits=CCCryptorCreate:0/0,CCCrypt:0/0,CCCryptorCreateWithMode:0/0,CCCryptorCreateFromData:0/0\n'
printf '[wx-cli hook] detach start\n'
printf '[wx-cli hook] detach done\n'
"#,
        );
        let (diag, buf) = make_test_diag();
        let keys = run_lldb_hook_with(&program, 1, 30, HookTimeouts::default(), diag).unwrap();
        assert!(keys.is_empty());

        let out = take_diag_string(&buf);
        assert!(out.contains("已解析 0 个符号，跳过 12 个"), "{out}");
        assert!(
            out.contains("4 个核心 CommonCrypto 取钥符号均为 locs=0"),
            "{out}"
        );
        assert!(out.contains("暂无命中"), "{out}");
        assert!(out.contains("detach 完成"), "{out}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hook_never_ready_times_out_in_attaching_stage() {
        let (root, program) = make_fake_lldb(
            "never-ready",
            r#"#!/bin/sh
exec /bin/sleep 10
"#,
        );
        let (diag, buf) = make_test_diag();
        let timeouts = HookTimeouts {
            attach_ready: Duration::from_millis(180),
            run_grace: Duration::from_millis(200),
            detach: Duration::from_millis(200),
            term_grace: Duration::from_millis(50),
        };
        let err = run_lldb_hook_with(&program, 1, 30, timeouts, diag)
            .unwrap_err()
            .to_string();
        assert!(err.contains("附加/就绪超时"), "got err: {err}");

        let out = take_diag_string(&buf);
        assert!(out.contains("附加/就绪超时"), "{out}");
        assert!(out.contains("卡在阶段：未就绪"), "{out}");
        assert!(out.contains("退出原因：看门狗超时强杀"), "{out}");
        assert!(
            !out.contains("请现在在微信里操作"),
            "must never prompt action when never ready: {out}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hook_attach_error_classified_from_stderr() {
        let (root, program) = make_fake_lldb(
            "attach-denied",
            r#"#!/bin/sh
printf 'error: attach failed: Not allowed to attach to process.\n' >&2
exit 1
"#,
        );
        let (diag, buf) = make_test_diag();
        let err = run_lldb_hook_with(&program, 1, 30, HookTimeouts::default(), diag)
            .unwrap_err()
            .to_string();
        assert!(err.contains("权限不足或签名受限"), "got err: {err}");
        assert!(
            !err.contains("Not allowed to attach"),
            "raw lldb stderr must not leak into anyhow error: {err}"
        );

        let out = take_diag_string(&buf);
        assert!(
            out.contains("lldb stderr: error: attach failed: Not allowed to attach to process."),
            "{out}"
        );
        assert!(
            out.contains("附加失败（原因类别：权限不足或签名受限）"),
            "{out}"
        );
        assert!(!out.contains("请现在在微信里操作"), "{out}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hook_detach_stuck_killed_by_watchdog() {
        let (root, program) = make_fake_lldb(
            "detach-stuck",
            r#"#!/bin/sh
trap '' TERM
printf '[wx-cli hook] attached\n'
printf '[wx-cli hook] CCCryptorCreate locs=1\n'
printf '[wx-cli hook] ready\n'
printf '[wx-cli hook] summary elapsed=1 keys=0 hits=CCCryptorCreate:0/0\n'
printf '[wx-cli hook] detach start\n'
i=0
while [ $i -lt 30 ]; do
  /bin/sleep 0.1
  i=$((i + 1))
done
"#,
        );
        let (diag, buf) = make_test_diag();
        let timeouts = HookTimeouts {
            attach_ready: Duration::from_secs(2),
            run_grace: Duration::from_secs(2),
            detach: Duration::from_millis(180),
            term_grace: Duration::from_millis(50),
        };
        let err = run_lldb_hook_with(&program, 1, 1, timeouts, diag)
            .unwrap_err()
            .to_string();
        assert!(err.contains("detach 超时"), "got err: {err}");

        let out = take_diag_string(&buf);
        assert!(out.contains("已就绪"), "{out}");
        assert!(out.contains("开始 detach"), "{out}");
        assert!(out.contains("卡在阶段：detach 中"), "{out}");
        assert!(out.contains("退出原因：看门狗超时强杀"), "{out}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hook_running_stuck_killed_by_watchdog() {
        let (root, program) = make_fake_lldb(
            "running-stuck",
            r#"#!/bin/sh
printf '[wx-cli hook] attached\n'
printf '[wx-cli hook] CCCryptorCreate locs=1\n'
printf '[wx-cli hook] ready\n'
exec /bin/sleep 10
"#,
        );
        let (diag, buf) = make_test_diag();
        let timeouts = HookTimeouts {
            attach_ready: Duration::from_secs(2),
            run_grace: Duration::from_millis(180),
            detach: Duration::from_millis(200),
            term_grace: Duration::from_millis(50),
        };
        let err = run_lldb_hook_with(&program, 1, 0, timeouts, diag)
            .unwrap_err()
            .to_string();
        assert!(err.contains("运行阶段超时"), "got err: {err}");

        let out = take_diag_string(&buf);
        assert!(out.contains("卡在阶段：运行中"), "{out}");
        assert!(out.contains("退出原因：看门狗超时强杀"), "{out}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hook_stderr_filtering_hex_and_truncation() {
        let syn_hex = "a1".repeat(32); // 64 hex chars (32 bytes), synthetic
        assert!(filter_lldb_stderr_line("warning: ignored").is_none());
        assert!(filter_lldb_stderr_line("plain noise").is_none());
        assert_eq!(
            filter_lldb_stderr_line("error: attach failed: no such process").as_deref(),
            Some("error: attach failed: no such process")
        );
        // Any >=64 hex string anywhere in the line drops the entire line, even past char 200.
        assert!(filter_lldb_stderr_line(&format!("error: dump {syn_hex}")).is_none());
        let long_prefix_with_tail_hex = format!("error: {} {syn_hex}", "z".repeat(220));
        assert!(filter_lldb_stderr_line(&long_prefix_with_tail_hex).is_none());
        // Long non-hex error line is truncated to <=200 chars safely.
        let long_safe = format!("error: {}", "z".repeat(250));
        let truncated = filter_lldb_stderr_line(&long_safe).unwrap();
        assert_eq!(truncated.chars().count(), HOOK_STDERR_MAX_CHARS);
        assert!(truncated.ends_with('…'));
        // UTF-8 multibyte truncation must not panic.
        let long_utf8 = format!("error: {}", "错".repeat(220));
        let truncated_utf8 = filter_lldb_stderr_line(&long_utf8).unwrap();
        assert_eq!(truncated_utf8.chars().count(), HOOK_STDERR_MAX_CHARS);

        // End-to-end through fake-lldb stderr pipe
        let (root, program) = make_fake_lldb(
            "stderr-filter",
            r#"#!/bin/sh
hex=$(printf '%064d' 9)
printf 'warning: should not appear\n' >&2
printf 'error: secret %s\n' "$hex" >&2
printf 'error: %s %s\n' "$(printf 'z%.0s' $(seq 1 210))" "$hex" >&2
printf 'error: attach failed: no such process\n' >&2
exit 1
"#,
        );
        let (diag, buf) = make_test_diag();
        let err = run_lldb_hook_with(&program, 1, 10, HookTimeouts::default(), diag)
            .unwrap_err()
            .to_string();
        let leaked_hex = format!("{:064}", 9);
        assert!(!err.contains(&leaked_hex));
        assert!(err.contains("目标进程不存在"), "got err: {err}");

        let out = take_diag_string(&buf);
        assert!(
            out.contains("lldb stderr: error: attach failed: no such process"),
            "{out}"
        );
        assert!(!out.contains("should not appear"), "{out}");
        assert!(!out.contains(&leaked_hex), "hex must be dropped: {out}");
        assert!(!out.contains("error: secret"), "{out}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hook_count_and_protocol_lines_never_parsed_as_keys() {
        let lines = [
            "[wx-cli hook] attached",
            "[wx-cli hook] CCCryptorCreate locs=2",
            "[wx-cli hook] skip sqlite3_key",
            "[wx-cli hook] ready",
            "[wx-cli hook] heartbeat elapsed=10 remaining=35 keys=0 hits=CCCryptorCreate:1/2,CCHmac:3",
            "[wx-cli hook] summary elapsed=45 keys=0 hits=CCCryptorCreate:1/2,CCCrypt:0/0,CCHmac:3",
            "[wx-cli hook] detach start",
            "[wx-cli hook] detach done",
            "[wx-cli hook] detach err failed",
            "[wx-cli hook] err something",
            // Even a 64-hex string on a non-key line must NOT be parsed as a key.
            &format!("[wx-cli hook] heartbeat elapsed=10 remaining=10 keys=0 hits={}", "ab".repeat(32)),
            &format!("[wx-cli hook] summary elapsed=10 keys=0 hits={}", "cd".repeat(32)),
        ];
        for line in lines {
            assert!(
                parse_hook_key(line).is_none(),
                "must not parse as key: {line}"
            );
        }
        // Verify heartbeat and summary parsing explicitly
        let hb = parse_hook_event(
            "[wx-cli hook] heartbeat elapsed=20 remaining=160 keys=2 hits=CCCryptorCreate:4/1,EVP_CipherInit_ex:9",
        )
        .unwrap();
        assert_eq!(
            hb,
            HookProtocolEvent::Heartbeat {
                elapsed: 20,
                remaining: 160,
                keys: 2,
                hits: vec![
                    HookHitStat::Cc {
                        symbol: "CCCryptorCreate".into(),
                        len32: 4,
                        other: 1,
                    },
                    HookHitStat::Probe {
                        symbol: "EVP_CipherInit_ex".into(),
                        count: 9,
                    },
                ],
            }
        );
        let sum = parse_hook_event("[wx-cli hook] summary elapsed=180 keys=0 hits=none").unwrap();
        assert_eq!(
            sum,
            HookProtocolEvent::Summary {
                elapsed: 180,
                keys: 0,
                hits: vec![],
            }
        );
    }

    #[test]
    fn hook_script_preserves_memory_read_and_detach_invariants() {
        let script = lldb_hook_script(60);
        // No disk I/O
        assert!(!script.contains("open("));
        assert!(!script.contains("keys.txt"));
        // Must not use `__name__ + ".on_cc"` which resolves to `builtins.on_cc` under `script exec(...)`.
        assert!(!script.contains("__name__"));
        // lldb evaluates `...` inside a command line as an expression, which
        // breaks the whole `script exec(...)` command.
        assert!(!script.contains('`'));
        assert!(script.contains("_bind_callback(bp, \"on_cc\", name)"));
        assert!(script.contains("_bind_callback(bp, \"on_count\", name)"));
        // Replaced unsafe background HandleCommand and cross-thread SendAsyncInterrupt + _monitor
        assert!(!script.contains("HandleCommand(\"process detach\")"));
        assert!(!script.contains("SendAsyncInterrupt"));
        assert!(!script.contains("threading.Thread"));
        assert!(!script.contains("_wx_finish"));
        // Single-threaded async event loop invariants
        assert!(script.contains("SetAsync(True)"));
        assert!(script.contains("SBListener("));
        assert!(script.contains("def _wx_run():"));
        assert!(script.contains("_process.Stop()"));
        assert!(script.contains("DeleteAllBreakpoints()"));
        assert!(script.contains("Detach(False)"));
        // All 4 original symbols + 8 count-only symbols present
        for sym in CC_KEY_SYMBOLS.iter().chain(COUNT_ONLY_SYMBOLS.iter()) {
            assert!(script.contains(sym), "missing symbol {sym}");
        }
        // Exactly one ReadMemory site (the original _try_read for key_len == 32)
        assert_eq!(script.matches("ReadMemory").count(), 1);
        // Expiry gate at the top of on_cc (before register/memory reads)
        let on_cc_start = script.find("def on_cc(").unwrap();
        let on_cc_end = script[on_cc_start..].find("\ndef ").unwrap() + on_cc_start;
        let on_cc_body = &script[on_cc_start..on_cc_end];
        let expired_idx = on_cc_body
            .find("if _expired:\n        return False")
            .unwrap();
        let reg_idx = on_cc_body.find("FindRegister").unwrap();
        assert!(
            expired_idx < reg_idx,
            "on_cc must short-circuit on _expired before touching registers"
        );
        // Count-only callback must short-circuit on _expired and must not access registers or memory
        let on_count_start = script.find("def on_count(").unwrap();
        let on_count_end = script[on_count_start..].find("\ndef ").unwrap() + on_count_start;
        let on_count_body = &script[on_count_start..on_count_end];
        assert!(on_count_body.contains("if _expired:\n        return False"));
        assert!(!on_count_body.contains("ReadMemory"));
        assert!(!on_count_body.contains("FindRegister"));
    }

    #[test]
    fn hook_lldb_args_use_single_thread_wx_run() {
        let (root, program) = make_fake_lldb(
            "args-check",
            r#"#!/bin/sh
found_exec=0
found_run=0
for arg in "$@"; do
  case "$arg" in
    "process continue"|*"_wx_finish"*)
      printf 'error: unexpected legacy arg %s\n' "$arg" >&2
      exit 7
      ;;
    "script exec("*)
      found_exec=1
      ;;
    "script _wx_run()")
      found_run=1
      ;;
  esac
done
if [ "$found_exec" -ne 1 ] || [ "$found_run" -ne 1 ]; then
  printf 'error: missing expected script args\n' >&2
  exit 8
fi
printf '[wx-cli hook] attached\n'
printf '[wx-cli hook] CCCryptorCreate locs=1\n'
printf '[wx-cli hook] ready\n'
printf '[wx-cli hook] summary elapsed=1 keys=0 hits=CCCryptorCreate:0/0\n'
printf '[wx-cli hook] detach start\n'
printf '[wx-cli hook] detach done\n'
"#,
        );
        let (diag, buf) = make_test_diag();
        let keys = run_lldb_hook_with(&program, 1, 1, HookTimeouts::default(), diag).unwrap();
        assert!(keys.is_empty());
        let out = take_diag_string(&buf);
        assert!(out.contains("退出原因：正常结束（detach 完成"), "{out}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hook_ps_state_stopped_parsing_and_guards() {
        assert!(is_ps_state_stopped("T"));
        assert!(is_ps_state_stopped("T+"));
        assert!(is_ps_state_stopped("Ts"));
        assert!(is_ps_state_stopped(" TX "));
        assert!(!is_ps_state_stopped("S"));
        assert!(!is_ps_state_stopped("Ss"));
        assert!(!is_ps_state_stopped("R"));
        assert!(!is_ps_state_stopped("R+"));
        assert!(!is_ps_state_stopped("Z"));
        assert!(!is_ps_state_stopped(""));
        assert!(!resume_stopped_target_if_needed(0));
        assert!(!resume_stopped_target_if_needed(1));
        assert!(!resume_stopped_target_if_needed(-1));
    }

    #[test]
    fn hook_watchdog_resumes_stopped_target_and_ignores_exited() {
        struct ChildGuard(Option<std::process::Child>);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                if let Some(mut c) = self.0.take() {
                    let pid = c.id() as libc::pid_t;
                    unsafe {
                        libc::kill(pid, libc::SIGCONT);
                    }
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        }

        // 1. Stopped target process (T state) must receive SIGCONT after watchdog kills lldb.
        let child = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let target_pid = child.id() as libc::pid_t;
        let mut guard = ChildGuard(Some(child));

        unsafe {
            assert_eq!(libc::kill(target_pid, libc::SIGSTOP), 0);
        }
        let stop_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < stop_deadline {
            if query_target_process_state(target_pid) == TargetProcessState::Stopped {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            query_target_process_state(target_pid),
            TargetProcessState::Stopped,
            "test target should enter T state after SIGSTOP"
        );

        let (root, program) = make_fake_lldb(
            "watchdog-resume",
            r#"#!/bin/sh
trap '' TERM
printf '[wx-cli hook] attached\n'
printf '[wx-cli hook] CCCryptorCreate locs=1\n'
printf '[wx-cli hook] ready\n'
printf '[wx-cli hook] summary elapsed=1 keys=0 hits=CCCryptorCreate:0/0\n'
printf '[wx-cli hook] detach start\n'
i=0
while [ $i -lt 30 ]; do
  /bin/sleep 0.1
  i=$((i + 1))
done
"#,
        );
        let (diag, buf) = make_test_diag();
        let timeouts = HookTimeouts {
            attach_ready: Duration::from_secs(2),
            run_grace: Duration::from_secs(2),
            detach: Duration::from_millis(150),
            term_grace: Duration::from_millis(50),
        };
        let err = run_lldb_hook_with(&program, target_pid, 1, timeouts, diag)
            .unwrap_err()
            .to_string();
        assert!(err.contains("detach 超时"), "got err: {err}");
        assert!(err.contains("已恢复被暂停的进程"), "got err: {err}");

        let out = take_diag_string(&buf);
        assert!(out.contains("看门狗超时强杀"), "{out}");
        assert!(out.contains("已恢复被暂停的进程"), "{out}");

        let resume_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < resume_deadline {
            if query_target_process_state(target_pid) == TargetProcessState::Running {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            query_target_process_state(target_pid),
            TargetProcessState::Running,
            "target must not remain in T state"
        );
        assert!(
            guard.0.as_mut().unwrap().try_wait().unwrap().is_none(),
            "target should still be alive"
        );
        drop(guard);
        std::fs::remove_dir_all(root).unwrap();

        // 2. Exited target process must be ignored without claiming recovery.
        let mut short_child = Command::new("/usr/bin/true").spawn().unwrap();
        let dead_pid = short_child.id() as libc::pid_t;
        let _ = short_child.wait();
        let (root2, program2) = make_fake_lldb(
            "watchdog-dead-target",
            r#"#!/bin/sh
exec /bin/sleep 5
"#,
        );
        let (diag2, buf2) = make_test_diag();
        let timeouts2 = HookTimeouts {
            attach_ready: Duration::from_millis(150),
            run_grace: Duration::from_millis(150),
            detach: Duration::from_millis(150),
            term_grace: Duration::from_millis(50),
        };
        let err2 = run_lldb_hook_with(&program2, dead_pid, 1, timeouts2, diag2)
            .unwrap_err()
            .to_string();
        assert!(!err2.contains("已恢复被暂停的进程"), "got err: {err2}");
        let out2 = take_diag_string(&buf2);
        assert!(!out2.contains("已恢复被暂停的进程"), "{out2}");
        std::fs::remove_dir_all(root2).unwrap();
    }

    #[test]
    fn hook_script_python_mock_execution_and_detach_safety() {
        let script_json = serde_json::to_string(&lldb_hook_script(30)).unwrap();
        let harness = format!(
            r#"
import io, sys, types

class SBError:
    def __init__(self, ok=True, msg=""):
        self._ok = ok
        self._msg = msg
    def Success(self): return self._ok
    def Fail(self): return not self._ok
    def GetCString(self): return self._msg

class SBStructuredData:
    pass

class SBEvent:
    def __init__(self):
        self.state = None
        self.restarted = False
        self.is_process = True

class FakeReg:
    def __init__(self, val): self._v = val
    def GetValueAsUnsigned(self): return self._v

class FakeBp:
    def __init__(self, bid, locs):
        self._id = bid
        self._locs = locs
        self.cb = None
        self.auto_continue = False
    def GetID(self): return self._id
    def GetNumLocations(self): return self._locs
    def SetScriptCallbackFunction(self, fn, extra=None):
        self.cb = fn
        return SBError(True)
    def SetAutoContinue(self, v): self.auto_continue = v

class FakeBpLoc:
    def __init__(self, bp): self._bp = bp
    def GetBreakpoint(self): return self._bp

class FakeFrame:
    def __init__(self, process, regs, forbid_regs=False):
        self._p = process
        self._regs = regs
        self._forbid = forbid_regs
    def GetThread(self):
        p = self._p
        return types.SimpleNamespace(GetProcess=lambda: p)
    def FindRegister(self, name):
        if self._forbid:
            raise AssertionError("callback must not read registers here")
        return FakeReg(self._regs.get(name, 0))

class FakeBroadcaster:
    def __init__(self):
        self.listeners = []
    def AddListener(self, listener, mask):
        self.listeners.append(listener)
        return mask
    def RemoveListener(self, listener, mask):
        if listener in self.listeners:
            self.listeners.remove(listener)
        return True
    def push(self, state, restarted=False):
        for l in self.listeners:
            l.queue.append((state, restarted))

class FakeClock:
    def __init__(self):
        self.t = 100.0
    def monotonic(self):
        return self.t
    def sleep(self, dt):
        self.t += max(0.0, dt)

class FakeListener:
    def __init__(self, name, clock, step_on_wait=10.5):
        self.name = name
        self.clock = clock
        self.step_on_wait = step_on_wait
        self.queue = []
    def WaitForEvent(self, timeout_s, ev):
        assert isinstance(timeout_s, int), "WaitForEvent timeout must be int uint32_t"
        if self.queue:
            st, restarted = self.queue.pop(0)
            ev.state = st
            ev.restarted = restarted
            ev.is_process = True
            return True
        if timeout_s > 0:
            self.clock.t += self.step_on_wait
        return False

class FakeProcess:
    eBroadcastBitStateChanged = 1
    def __init__(self, target, detach_ok=True, stop_succeed_on=1):
        self._t = target
        self._state = 5  # eStateStopped
        self.detach_ok = detach_ok
        self.stop_succeed_on = stop_succeed_on
        self.stop_calls = 0
        self.continued = 0
        self.detached = 0
        self.reads = 0
        self.broadcaster = FakeBroadcaster()
        self.actions = target.actions
        self._syn_key = bytes([0x12] * 32)
    def IsValid(self): return True
    def GetProcessID(self): return 42
    def GetTarget(self): return self._t
    def GetState(self): return self._state
    def GetBroadcaster(self): return self.broadcaster
    def GetNumThreads(self): return 0
    def ReadMemory(self, ptr, size, err):
        self.reads += 1
        assert size == 32
        return self._syn_key
    def Stop(self):
        self.stop_calls += 1
        self.actions.append("stop")
        if self.stop_calls >= self.stop_succeed_on:
            self._state = 5
            self.broadcaster.push(5, False)
            return SBError(True)
        return SBError(False, "transient busy")
    def Continue(self):
        self.continued += 1
        self.actions.append("continue")
        self._state = 6
        self.broadcaster.push(6, False)
        return SBError(True)
    def Detach(self, keep_stopped=False):
        assert keep_stopped is False
        self.detached += 1
        self.actions.append("detach")
        if self.detach_ok:
            self._state = 9
            return SBError(True)
        return SBError(False, "synthetic detach error")
    @staticmethod
    def EventIsProcessEvent(ev):
        return getattr(ev, "is_process", True)
    @staticmethod
    def GetStateFromEvent(ev):
        return ev.state
    @staticmethod
    def GetRestartedFromEvent(ev):
        return getattr(ev, "restarted", False)

class FakeTarget:
    def __init__(self, detach_ok=True, stop_succeed_on=1):
        self._next_id = 1
        self.bps = dict()
        self.deleted = 0
        self.actions = []
        self._p = FakeProcess(self, detach_ok=detach_ok, stop_succeed_on=stop_succeed_on)
    def IsValid(self): return True
    def GetProcess(self): return self._p
    def GetTriple(self): return "arm64-apple-macosx"
    def BreakpointCreateByName(self, name):
        locs = 1 if name in ("CCCryptorCreate", "CCCryptorCreateWithMode", "CCHmac") else 0
        bp = FakeBp(self._next_id, locs)
        self._next_id += 1
        self.bps[name] = bp
        return bp
    def DeleteAllBreakpoints(self):
        self.deleted += 1
        self.actions.append("delete_bps")
        return True

def run_case(detach_ok=True, stop_succeed_on=1, early_exit=False):
    clock = FakeClock()
    target = FakeTarget(detach_ok=detach_ok, stop_succeed_on=stop_succeed_on)
    mod = types.ModuleType("lldb")
    mod.SBError = SBError
    mod.SBStructuredData = SBStructuredData
    mod.SBEvent = SBEvent
    mod.SBProcess = FakeProcess
    mod.SBListener = lambda name: FakeListener(name, clock)
    mod.LLDB_INVALID_PROCESS_ID = 0
    mod.eStateInvalid = 0
    mod.eStateStopped = 5
    mod.eStateRunning = 6
    mod.eStateCrashed = 8
    mod.eStateDetached = 9
    mod.eStateExited = 10
    mod.eStopReasonBreakpoint = 3
    def set_async(v):
        target.actions.append("async:" + str(bool(v)))
    mod.debugger = types.SimpleNamespace(
        GetSelectedTarget=lambda: target,
        SetAsync=set_async,
    )
    sys.modules["lldb"] = mod
    ns = dict()
    buf = io.StringIO()
    old_stdout = sys.stdout
    sys.stdout = buf
    try:
        exec({script_json}, ns)
        ns["time"] = types.SimpleNamespace(monotonic=clock.monotonic, sleep=clock.sleep)
        p = target.GetProcess()
        bp_cc = target.bps["CCCryptorCreate"]
        assert bp_cc.cb == "on_cc"
        ns["on_cc"](FakeFrame(p, {{"x3": 0x1000, "x4": 32, "x5": 0, "x6": 0}}), FakeBpLoc(bp_cc), {{}})
        ns["on_cc"](FakeFrame(p, {{"x3": 0x1000, "x4": 16, "x5": 0, "x6": 0}}), FakeBpLoc(bp_cc), {{}})
        bp_mode = target.bps["CCCryptorCreateWithMode"]
        assert bp_mode.cb == "on_cc"
        ns["on_cc"](FakeFrame(p, {{"x3": 0, "x4": 0, "x5": 0x2000, "x6": 32}}), FakeBpLoc(bp_mode), {{}})
        reads_before = p.reads
        bp_hmac = target.bps["CCHmac"]
        assert bp_hmac.cb == "on_count"
        ns["on_count"](FakeFrame(p, {{}}, forbid_regs=True), FakeBpLoc(bp_hmac), {{}})
        ns["on_count"](FakeFrame(p, {{}}, forbid_regs=True), FakeBpLoc(bp_hmac), {{}})
        assert p.reads == reads_before
        if early_exit:
            orig_cont = p.Continue
            def cont_then_exit():
                r = orig_cont()
                p._state = 10
                p.broadcaster.push(10, False)
                return r
            p.Continue = cont_then_exit
        else:
            orig_cont = p.Continue
            def cont_with_restarted():
                r = orig_cont()
                p.broadcaster.push(5, True)
                return r
            p.Continue = cont_with_restarted
        ns["_wx_run"]()
        # Expiry gate check: after expiry, callbacks must immediately return False without reading or counting.
        assert ns["_expired"] is True
        reads_after = p.reads
        cc_before = dict((k, list(v)) for k, v in ns["cc_counts"].items())
        probe_before = dict(ns["probe_counts"])
        assert ns["on_cc"](FakeFrame(p, {{}}, forbid_regs=True), FakeBpLoc(bp_cc), {{}}) is False
        assert ns["on_count"](FakeFrame(p, {{}}, forbid_regs=True), FakeBpLoc(bp_hmac), {{}}) is False
        assert p.reads == reads_after
        assert ns["cc_counts"] == cc_before
        assert ns["probe_counts"] == probe_before
    finally:
        sys.stdout = old_stdout
    return buf.getvalue(), target

# Case 1: Normal run with heartbeats, restarted breakpoint events, stop -> delete_bps -> detach
out_ok, t_ok = run_case(detach_ok=True, stop_succeed_on=1)
assert "[wx-cli hook] attached" in out_ok, out_ok
assert "[wx-cli hook] ready" in out_ok, out_ok
assert "[wx-cli hook] key " + ("12" * 32) in out_ok, out_ok
assert "[wx-cli hook] heartbeat elapsed=10" in out_ok, out_ok
assert "CCCryptorCreate:1/1" in out_ok, out_ok
assert "CCCryptorCreateWithMode:1/0" in out_ok, out_ok
assert "CCHmac:2" in out_ok, out_ok
assert "[wx-cli hook] detach start" in out_ok, out_ok
assert "[wx-cli hook] detach done" in out_ok, out_ok
assert t_ok.actions == ["async:True", "continue", "stop", "delete_bps", "detach", "async:False"], t_ok.actions
assert t_ok.deleted == 1
assert t_ok.GetProcess().detached == 1
assert t_ok.GetProcess().continued == 1

# Case 2: Stop requires retries before reaching eStateStopped
out_retry, t_retry = run_case(detach_ok=True, stop_succeed_on=3)
assert "[wx-cli hook] detach done" in out_retry, out_retry
assert t_retry.GetProcess().stop_calls == 3, t_retry.GetProcess().stop_calls
assert t_retry.actions.index("delete_bps") > len(t_retry.actions) - 1 - t_retry.actions[::-1].index("stop"), t_retry.actions
assert t_retry.actions.index("detach") > t_retry.actions.index("delete_bps"), t_retry.actions

# Case 3: Detach failure while stopped MUST call process.Continue() so process is never left stopped
out_fail, t_fail = run_case(detach_ok=False, stop_succeed_on=1)
assert "[wx-cli hook] detach err synthetic detach error" in out_fail, out_fail
assert t_fail.actions == ["async:True", "continue", "stop", "delete_bps", "detach", "continue", "async:False"], t_fail.actions

# Case 4: Target exits early during monitoring
out_early, t_early = run_case(early_exit=True)
assert "[wx-cli hook] err target process ended early state=10" in out_early, out_early
assert "[wx-cli hook] detach done" in out_early, out_early
assert t_early.GetProcess().stop_calls == 0
assert t_early.GetProcess().detached == 0
"#
        );
        let output = Command::new("python3")
            .args(["-c", &harness])
            .output()
            .expect("python3 should be available on macOS");
        assert!(
            output.status.success(),
            "python mock failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "本机手动压力测试：编译签名合成 C 程序并用真实 lldb 附加；运行 cargo test -p wx-core real_lldb_high_frequency_detach_stress -- --ignored --nocapture"]
    fn real_lldb_high_frequency_detach_stress() {
        use std::io::{BufRead, BufReader, Write};
        use std::sync::{Arc, Mutex};
        use std::time::Instant;

        struct StressCleanup {
            child: Option<std::process::Child>,
            dir: PathBuf,
        }
        impl Drop for StressCleanup {
            fn drop(&mut self) {
                if let Some(mut child) = self.child.take() {
                    let pid = child.id() as libc::pid_t;
                    unsafe {
                        libc::kill(pid, libc::SIGCONT);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }

        struct TimingState {
            buf: Vec<u8>,
            ready_at: Option<Instant>,
            detach_start_at: Option<Instant>,
        }
        struct TimingDiag(Arc<Mutex<TimingState>>);
        impl Write for TimingDiag {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                let text = String::from_utf8_lossy(data);
                let _ = std::io::stderr().write_all(data);
                let _ = std::io::stderr().flush();
                let mut st = self.0.lock().unwrap();
                st.buf.extend_from_slice(data);
                if st.ready_at.is_none() && text.contains("[hook] 已就绪") {
                    st.ready_at = Some(Instant::now());
                }
                if st.detach_start_at.is_none() && text.contains("[hook] 监测结束，开始 detach")
                {
                    st.detach_start_at = Some(Instant::now());
                }
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                std::io::stderr().flush()
            }
        }

        let lldb = find_lldb().expect("lldb must be installed on macOS host");
        let dir = std::env::temp_dir().join(format!(
            "wx-m14a-stress-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cleanup = StressCleanup {
            child: None,
            dir: dir.clone(),
        };

        let c_path = dir.join("stress_target.c");
        let bin_path = dir.join("stress_target");
        let ent_path = dir.join("ent.plist");

        let c_src = r#"#include <CommonCrypto/CommonCrypto.h>
#include <CommonCrypto/CommonHMAC.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(void) {
    uint8_t key[32];
    uint8_t iv[16];
    uint8_t msg[32];
    uint8_t mac[CC_SHA256_DIGEST_LENGTH];
    volatile uint8_t sink = 0;
    volatile int running = 1;

    memset(key, 0x11, sizeof(key));
    memset(iv, 0x22, sizeof(iv));
    memset(msg, 0x33, sizeof(msg));

    printf("ready\n");
    fflush(stdout);

    while (running) {
        CCCryptorRef cryptor = NULL;
        CCCryptorStatus st = CCCryptorCreate(
            kCCEncrypt,
            kCCAlgorithmAES,
            kCCOptionPKCS7Padding,
            key,
            sizeof(key),
            iv,
            &cryptor);
        if (st == kCCSuccess && cryptor != NULL) {
            CCCryptorRelease(cryptor);
        }
        CCHmac(kCCHmacAlgSHA256, key, sizeof(key), msg, sizeof(msg), mac);
        sink ^= mac[0];
        usleep(1000);
    }
    return (int)sink;
}
"#;
        std::fs::write(&c_path, c_src).unwrap();

        let ent_plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>com.apple.security.get-task-allow</key>
    <true/>
</dict>
</plist>
"#;
        std::fs::write(&ent_path, ent_plist).unwrap();

        let cc_out = Command::new("cc")
            .args([
                "-O2",
                "-Wall",
                "-Wextra",
                c_path.to_str().unwrap(),
                "-o",
                bin_path.to_str().unwrap(),
            ])
            .output()
            .expect("failed to invoke cc");
        assert!(
            cc_out.status.success(),
            "cc failed: {}",
            String::from_utf8_lossy(&cc_out.stderr)
        );

        let sign_out = Command::new("codesign")
            .args([
                "-f",
                "-s",
                "-",
                "--entitlements",
                ent_path.to_str().unwrap(),
                bin_path.to_str().unwrap(),
            ])
            .output()
            .expect("failed to invoke codesign");
        assert!(
            sign_out.status.success(),
            "codesign failed: {}",
            String::from_utf8_lossy(&sign_out.stderr)
        );

        let mut child = Command::new(&bin_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("failed to spawn stress target");
        let target_pid = child.id() as libc::pid_t;
        let child_stdout = child.stdout.take().unwrap();
        cleanup.child = Some(child);

        let mut ready_line = String::new();
        BufReader::new(child_stdout)
            .read_line(&mut ready_line)
            .expect("failed to read ready line from stress target");
        assert_eq!(ready_line.trim(), "ready");

        let state = Arc::new(Mutex::new(TimingState {
            buf: Vec::new(),
            ready_at: None,
            detach_start_at: None,
        }));
        let diag: DiagSink = Arc::new(Mutex::new(Box::new(TimingDiag(Arc::clone(&state)))));

        let keys = run_lldb_hook_with(&lldb, target_pid, 3, HookTimeouts::default(), diag)
            .expect("run_lldb_hook_with should succeed under high-frequency CommonCrypto load");
        let exited_at = Instant::now();

        let (out, ready_at, detach_start_at) = {
            let st = state.lock().unwrap();
            (
                String::from_utf8(st.buf.clone()).unwrap(),
                st.ready_at,
                st.detach_start_at,
            )
        };

        let expected_key = "11".repeat(32);
        assert!(
            keys.iter().any(|k| k == &expected_key),
            "expected synthetic 0x11 key to be captured, captured count={}",
            keys.len()
        );
        assert!(
            out.contains("退出原因：正常结束（detach 完成"),
            "expected normal exit reason, got:\n{out}"
        );

        let ready_at = ready_at.expect("hook should have reached ready state");
        let detach_start_at = detach_start_at.expect("hook should have emitted detach start");
        let expire_to_exit = exited_at.saturating_duration_since(detach_start_at);
        let ready_to_exit = exited_at.saturating_duration_since(ready_at);
        eprintln!(
            "[stress] ready->exit={:.3}s, detach_start->exit={:.3}s",
            ready_to_exit.as_secs_f64(),
            expire_to_exit.as_secs_f64()
        );
        assert!(
            expire_to_exit < Duration::from_secs(5),
            "expiry to lldb exit took {:.3}s (must be < 5s)",
            expire_to_exit.as_secs_f64()
        );
        assert!(
            ready_to_exit < Duration::from_secs(8),
            "ready to lldb exit took {:.3}s (3s monitor + <5s detach)",
            ready_to_exit.as_secs_f64()
        );

        // Verify target process is still running and NOT in stopped (T) state.
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            cleanup
                .child
                .as_mut()
                .unwrap()
                .try_wait()
                .unwrap()
                .is_none(),
            "target process should still be running after detach"
        );
        assert_eq!(
            query_target_process_state(target_pid),
            TargetProcessState::Running,
            "target process must be running and not in T state after detach"
        );

        drop(cleanup);
        assert!(
            !dir.exists(),
            "temporary stress directory must be cleaned up"
        );
    }

    #[test]
    #[ignore = "real hook requires local WeChat PID and explicit process access; run on host only"]
    fn real_lldb_hook() {
        let pid = std::env::var("WX_TEST_HOOK_PID")
            .expect("set WX_TEST_HOOK_PID")
            .parse()
            .unwrap();
        assert!(!hook_keys_via_lldb(pid, 10, true).unwrap().is_empty());
    }

    #[test]
    fn access_errors_are_safe_and_actionable() {
        for root in [true, false] {
            let e = process_access_error(
                SignatureKind::HardenedRuntime,
                root,
                "task_for_pid",
                Some(5),
            );
            let public =
                crate::Error::from_anyhow(&anyhow::Error::new(e).context("PRIVATE_ACCOUNT"));
            assert_eq!(public.code, "process_access_denied");
            let hint = public.hint.as_ref().unwrap();
            assert!(hint.contains("macos-temp-extract.sh"));
            assert!(hint.contains("切勿原地重签名"));
            assert!(
                !hint.contains("sudo codesign --force --deep --sign - /Applications/WeChat.app")
            );
            if !root {
                assert!(hint.contains("sudo wx key extract"));
            }
            assert!(!serde_json::to_string(&public)
                .unwrap()
                .contains("PRIVATE_ACCOUNT"));
        }
        let e = process_access_error(SignatureKind::AdHoc, true, "mach_vm_read", None);
        assert!(!e.hint.unwrap().contains("sudo codesign"));
    }

    #[test]
    fn scan_enumeration_uses_synthetic_headers() {
        let dir = std::env::temp_dir().join(format!(
            "wx-m6e-salts-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(dir.as_path().join("message")).unwrap();
        std::fs::write(dir.as_path().join("message/message_0.db"), [0x11; 16]).unwrap();
        std::fs::write(dir.as_path().join("plain.db"), b"SQLite format 3\0").unwrap();
        let salts = collect_scan_salts(dir.as_path()).unwrap();
        assert_eq!(
            salts,
            vec![("11".repeat(16), "message/message_0.db".into())]
        );
        let e = collect_scan_salts(&dir.as_path().join("missing")).unwrap_err();
        assert_eq!(crate::Error::from_anyhow(&e).code, "database_scan_failed");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "本机手动验收：需运行微信，sudo 和进程访问权限；不读取微信数据目录"]
    fn real_process_access() {
        let pid = find_wechat_pid().expect("请先启动微信");
        let signature = detect_signature(pid);
        obtain_task_port(pid, signature).unwrap();
    }

    /// 构造一条合法的 x'<key><salt>' 模式字节串
    fn make_pattern(key: &[u8; 64], salt: &[u8; 32]) -> Vec<u8> {
        let mut v = vec![b'x', b'\''];
        v.extend_from_slice(key);
        v.extend_from_slice(salt);
        v.push(b'\'');
        v
    }

    #[test]
    fn test_search_pattern_basic() {
        let key = [b'a'; 64];
        let salt = [b'b'; 32];
        let buf = make_pattern(&key, &salt);
        let mut results = Vec::new();
        search_pattern(&buf, &mut results);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "a".repeat(64));
        assert_eq!(results[0].1, "b".repeat(32));
    }

    #[test]
    fn test_search_pattern_uppercase_lowercased() {
        // 大写十六进制字符应被统一转为小写
        let key = [b'A'; 64];
        let salt = [b'B'; 32];
        let buf = make_pattern(&key, &salt);
        let mut results = Vec::new();
        search_pattern(&buf, &mut results);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "a".repeat(64));
        assert_eq!(results[0].1, "b".repeat(32));
    }

    #[test]
    fn test_search_pattern_not_all_hex() {
        // 96 个十六进制字符中有一个非法字符 → 不匹配
        let mut buf = vec![b'x', b'\''];
        buf.extend_from_slice(&[b'a'; 95]);
        buf.push(b'g'); // 'g' 不是合法十六进制字符
        buf.push(b'\'');
        let mut results = Vec::new();
        search_pattern(&buf, &mut results);
        assert!(results.is_empty());
    }

    #[test]
    fn test_search_pattern_wrong_closing_quote() {
        // 结尾引号错误 → 不匹配
        let mut buf = vec![b'x', b'\''];
        buf.extend_from_slice(&[b'a'; 96]);
        buf.push(b'"'); // 应为 b'\''
        let mut results = Vec::new();
        search_pattern(&buf, &mut results);
        assert!(results.is_empty());
    }

    #[test]
    fn test_search_pattern_dedup() {
        // 相同模式出现两次 → 只保留一条
        let key = [b'1'; 64];
        let salt = [b'2'; 32];
        let pattern = make_pattern(&key, &salt);
        let mut buf = pattern.clone();
        buf.extend_from_slice(&pattern);
        let mut results = Vec::new();
        search_pattern(&buf, &mut results);
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_search_pattern_multiple_distinct() {
        // 两个不同的合法模式 → 各自独立捕获
        let key1 = [b'a'; 64];
        let salt1 = [b'b'; 32];
        let key2 = [b'c'; 64];
        let salt2 = [b'd'; 32];
        let mut buf = make_pattern(&key1, &salt1);
        buf.extend_from_slice(&make_pattern(&key2, &salt2));
        let mut results = Vec::new();
        search_pattern(&buf, &mut results);
        assert_eq!(results.len(), 2);
        let keys: Vec<&str> = results.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys.contains(&"a".repeat(64).as_str()));
        assert!(keys.contains(&"c".repeat(64).as_str()));
    }

    #[test]
    fn test_search_pattern_embedded_in_garbage() {
        // 模式夹在垃圾字节中间，仍应找到
        let mut buf = vec![0xFFu8; 50];
        let key = [b'e'; 64];
        let salt = [b'f'; 32];
        buf.extend_from_slice(&make_pattern(&key, &salt));
        buf.extend_from_slice(&[0x00u8; 50]);
        let mut results = Vec::new();
        search_pattern(&buf, &mut results);
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_search_pattern_too_short() {
        // 缓冲区太小，无法容纳完整模式
        let buf = *b"x'ab";
        let mut results = Vec::new();
        search_pattern(&buf, &mut results);
        assert!(results.is_empty());
    }

    #[test]
    fn test_search_pattern_empty_buf() {
        let mut results = Vec::new();
        search_pattern(&[], &mut results);
        assert!(results.is_empty());
    }

    #[test]
    fn test_search_pattern_real_hex_mix() {
        // 合法的混合大小写十六进制（0-9, a-f, A-F）
        let mut key = [b'0'; 64];
        for (i, c) in b"0123456789abcdefABCDEF0123456789abcdef0123456789abcdef01234567"
            .iter()
            .enumerate()
        {
            if i < 64 {
                key[i] = *c;
            }
        }
        let salt = [b'9'; 32];
        let buf = make_pattern(&key, &salt);
        let mut results = Vec::new();
        search_pattern(&buf, &mut results);
        assert_eq!(results.len(), 1);
        // 结果应全小写
        assert!(results[0]
            .0
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
    }

    #[test]
    fn test_parse_signature_details() {
        assert!(matches!(
            parse_signature_details("flags=0x2(adhoc) Signature=adhoc"),
            SignatureKind::AdHoc
        ));
        assert!(matches!(
            parse_signature_details("flags=0x10000(runtime) Signature size=9174"),
            SignatureKind::HardenedRuntime
        ));
        assert!(matches!(
            parse_signature_details("Identifier=com.tencent.xinWeChat"),
            SignatureKind::Unknown
        ));
    }
}
