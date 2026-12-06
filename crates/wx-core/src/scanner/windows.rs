/// Windows WeChat 4.x 进程内存密钥扫描器（无需修改或重签名微信安装包）
///
/// 使用标准 Windows API：
/// - CreateToolhelp32Snapshot + Process32Next: 枚举进程找 Weixin.exe / WeChat.exe
/// - OpenProcess: 获取只读内存访问句柄（PROCESS_VM_READ | PROCESS_QUERY_INFORMATION）
/// - VirtualQueryEx + ReadProcessMemory: 单遍扫描已提交可读写内存页
///   1. 搜索传统 WCDB `x'<64hex_key><32hex_salt>'` 格式
///   2. 搜索微信 4.x 中与 16-byte DB salt 相邻的 32-byte raw AES key
use anyhow::Result;
use std::collections::HashSet;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32First, Process32Next, PROCESSENTRY32, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Memory::{VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};

use super::{
    collect_db_salts, collect_salt_adjacent_keys, decode_salt_hex, is_writable_readable_page,
    match_key_hexes, scan_key_patterns, unique_key_hexes, KeyEntry, MAX_PATTERN_BYTES,
};

const CHUNK_SIZE: usize = 2 * 1024 * 1024;

/// 查找微信进程 PID（优先 Weixin.exe，兼容 WeChat.exe）
fn find_wechat_pid() -> Option<u32> {
    // SAFETY: CreateToolhelp32Snapshot 标准 Windows API
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()? };

    let mut entry = PROCESSENTRY32 {
        dwSize: std::mem::size_of::<PROCESSENTRY32>() as u32,
        ..Default::default()
    };

    let mut fallback_pid = None;
    // SAFETY: Process32First/Process32Next 标准快照遍历
    unsafe {
        if Process32First(snap, &mut entry).is_err() {
            let _ = CloseHandle(snap);
            return None;
        }
        loop {
            let name =
                std::ffi::CStr::from_ptr(entry.szExeFile.as_ptr() as *const i8).to_string_lossy();
            if name.eq_ignore_ascii_case("Weixin.exe") {
                let pid = entry.th32ProcessID;
                let _ = CloseHandle(snap);
                return Some(pid);
            }
            if fallback_pid.is_none() && name.eq_ignore_ascii_case("WeChat.exe") {
                fallback_pid = Some(entry.th32ProcessID);
            }
            if Process32Next(snap, &mut entry).is_err() {
                break;
            }
        }
        let _ = CloseHandle(snap);
    }
    fallback_pid
}

#[allow(dead_code)]
pub fn scan_keys(db_dir: &Path) -> Result<Vec<KeyEntry>> {
    scan_keys_with_options(db_dir, &[])
}

pub fn scan_keys_with_options(db_dir: &Path, known: &[KeyEntry]) -> Result<Vec<KeyEntry>> {
    let pid = find_wechat_pid().ok_or_else(|| {
        crate::Error::new(
            "process_not_found",
            "找不到 Weixin.exe 进程，请确认微信 4.x 正在运行并已登录",
        )
    })?;
    eprintln!("WeChat PID: {}", pid);

    // SAFETY: OpenProcess 仅请求只读内存与进程信息权限，不修改微信进程或安装包
    let process = unsafe {
        OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, false, pid).map_err(|_| {
            let mut err = crate::Error::new(
                "process_access_denied",
                "无法读取微信进程内存，请以管理员身份运行终端后重试",
            );
            err.hint = Some("右键“终端 / PowerShell”选择“以管理员身份运行”，再执行 wx key extract（无需修改微信安装文件）".into());
            err
        })?
    };

    let db_salts = collect_db_salts(db_dir);
    eprintln!("找到 {} 个加密数据库", db_salts.len());
    if db_salts.is_empty() {
        unsafe {
            let _ = CloseHandle(process);
        }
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

    eprintln!("扫描进程内存（含 4.x salt 相邻密钥）...");
    let (raw_keys, adjacent_keys) = scan_memory(process, &salt_bytes)?;
    eprintln!(
        "找到 {} 个模式候选与 {} 个 salt 相邻候选密钥",
        raw_keys.len(),
        adjacent_keys.len()
    );

    // SAFETY: 关闭进程句柄
    unsafe {
        let _ = CloseHandle(process);
    }

    let mut all_candidates = unique_key_hexes(&raw_keys);
    let mut seen: HashSet<String> = all_candidates.iter().cloned().collect();
    for key in adjacent_keys {
        if seen.insert(key.clone()) {
            all_candidates.push(key);
        }
    }
    for entry in known {
        let k = entry.enc_key.to_ascii_lowercase();
        if k.len() == 64 && seen.insert(k.clone()) {
            all_candidates.push(k);
        }
    }

    let entries = match_key_hexes(db_dir, &all_candidates, &raw_keys, &db_salts);
    eprintln!(
        "匹配到 {}/{} 个数据库密钥（来自 {} 个去重候选）",
        entries.len(),
        db_salts.len(),
        all_candidates.len()
    );
    Ok(entries)
}

fn scan_memory(
    process: HANDLE,
    salt_bytes: &[[u8; 16]],
) -> Result<(Vec<(String, String)>, Vec<String>)> {
    let mut raw_keys: Vec<(String, String)> = Vec::new();
    let mut adjacent_keys: Vec<String> = Vec::new();
    let mut seen_adjacent: HashSet<[u8; 32]> = HashSet::new();
    let mut addr: usize = 0;

    loop {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: VirtualQueryEx 枚举进程内存区域
        let ret = unsafe {
            VirtualQueryEx(
                process,
                Some(addr as *const _),
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if ret == 0 {
            break;
        }

        let region_size = mbi.RegionSize;
        let base = mbi.BaseAddress as usize;

        if mbi.State == MEM_COMMIT && is_writable_readable_page(mbi.Protect.0) {
            scan_region(
                process,
                base,
                region_size,
                salt_bytes,
                &mut raw_keys,
                &mut adjacent_keys,
                &mut seen_adjacent,
            );
        }

        addr = base.saturating_add(region_size);
        if addr == 0 {
            break; // overflow
        }
    }

    Ok((raw_keys, adjacent_keys))
}

fn scan_region(
    process: HANDLE,
    base: usize,
    size: usize,
    salt_bytes: &[[u8; 16]],
    raw_keys: &mut Vec<(String, String)>,
    adjacent_keys: &mut Vec<String>,
    seen_adjacent: &mut HashSet<[u8; 32]>,
) {
    let overlap = MAX_PATTERN_BYTES.max(256);
    let mut offset = 0usize;

    loop {
        if offset >= size {
            break;
        }
        let chunk_size = std::cmp::min(CHUNK_SIZE, size - offset);
        let addr = base + offset;
        let mut buf = vec![0u8; chunk_size];
        let mut bytes_read: usize = 0;

        // SAFETY: ReadProcessMemory 读取目标进程内存
        let ok = unsafe {
            ReadProcessMemory(
                process,
                addr as *const _,
                buf.as_mut_ptr() as *mut _,
                chunk_size,
                Some(&mut bytes_read),
            )
            .is_ok()
        };

        if ok && bytes_read > 0 {
            buf.truncate(bytes_read);
            scan_key_patterns(&buf, raw_keys);
            if !salt_bytes.is_empty() {
                collect_salt_adjacent_keys(&buf, salt_bytes, adjacent_keys, seen_adjacent);
            }
        }

        if chunk_size > overlap {
            offset += chunk_size - overlap;
        } else {
            offset += chunk_size;
        }
    }
}
