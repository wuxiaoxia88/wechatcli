//! 把 `AttachmentId` 翻译成本地 `.dat` 路径。
//!
//! 流程：
//!   1. `chat` username → `ChatName2Id.rowid`（资源库）
//!   2. `(chat_id, local_id)` + `ORDER BY message_create_time DESC LIMIT 1` →
//!      `MessageResourceInfo.packed_info`
//!   3. 从 `packed_info` (protobuf) 提取 32 字节 ASCII hex MD5
//!   4. 在 `<wxchat_base>/msg/attach/<md5(chat)>/<YYYY-MM>/Img/<md5>[_t|_h].dat`
//!      下找对应文件，按 full > _h > _t 优先级选一个
//!
//! `<wxchat_base>` 由 daemon 已知（同 `db_dir` 的父目录），路径 layout 平台差异：
//! - macOS: `~/Library/Containers/com.tencent.xinWeChat/Data/Documents/xwechat_files/<wxid>`
//!   ⚠️  msg/attach/... 子树 layout 待我用真实账号验证；上游 docstring 只写了 Windows
//! - Windows: `<root>\xwechat_files\<wxid>`（root 从 `%APPDATA%\Tencent\xwechat\config\*.ini` 读）

use anyhow::Result;
use chrono::TimeZone;
use rusqlite::{Connection, OptionalExtension};
use std::path::{Path, PathBuf};

use super::AttachmentId;

pub(crate) fn lookup_failed<E>(_: E) -> crate::Error {
    crate::Error::new(
        "attachment_lookup_failed",
        "附件索引或资源目录读取失败，请检查访问权限和资源库结构",
    )
}

pub(crate) fn resource_error(err: anyhow::Error) -> crate::Error {
    if err
        .downcast_ref::<crate::Error>()
        .is_some_and(|e| e.code == "missing_key")
    {
        crate::Error::new("missing_key", "附件资源库缺少密钥")
    } else {
        lookup_failed(err)
    }
}

/// 单条 attachment 在资源库 + 本地 attach 树下的解析结果。
#[derive(Debug, Clone)]
pub struct ResolvedAttachment {
    pub id: AttachmentId,
    /// 从 `packed_info` 提取出的资源 MD5（小写 hex）
    pub md5: String,
    /// 命中的本地 .dat 路径（按 full > _h > _t 优先级选一个）
    pub dat_path: PathBuf,
    /// 文件 size（字节）
    pub size: u64,
}

/// 仅 schema lookup（不去找本地 .dat）。
/// 用于 `wx attachments` 列表时填 `md5` 字段——文件可能根本不在本地。
#[derive(Debug, Clone)]
pub struct AttachmentMetadata {
    pub md5: String,
}

/// 用 `(chat, local_id)` 查 message_resource.db 拿 file md5。
///
/// 调用方传入资源库的在线只读连接。
/// 同步函数 — caller 在 `spawn_blocking` 里跑。
pub fn lookup_md5_blocking(
    conn: &Connection,
    chat: &str,
    local_id: i64,
    create_time: i64,
    msg_local_type_lo32: i64,
) -> Result<Option<AttachmentMetadata>> {
    // 1) ChatName2Id: user_name -> rowid
    let chat_id: Option<i64> = conn
        .query_row(
            "SELECT rowid FROM ChatName2Id WHERE user_name = ?1",
            [chat],
            |row| row.get(0),
        )
        .optional()
        .map_err(lookup_failed)?;
    let Some(chat_id) = chat_id else {
        return Ok(None);
    };

    // 2) MessageResourceInfo:
    //    同 chat 内 local_id 会复用，所以先用 create_time 精确命中；
    //    若资源库里的时间戳跟 message_N.db 不完全对齐，再 fallback 到“同 local_id/type 取最新”
    //    message_local_type 高 32 bit 是版本/会话 flag，低 32 bit 才是真实类型
    let packed_exact: Option<Vec<u8>> = conn
        .query_row(
            "SELECT packed_info FROM MessageResourceInfo
             WHERE chat_id = ?1
               AND message_local_id = ?2
               AND (message_local_type = ?3 OR message_local_type % 4294967296 = ?3)
               AND message_create_time = ?4
             ORDER BY rowid DESC
             LIMIT 1",
            rusqlite::params![chat_id, local_id, msg_local_type_lo32, create_time],
            |row| row.get(0),
        )
        .optional()
        .map_err(lookup_failed)?;

    let packed: Option<Vec<u8>> = if packed_exact.is_some() {
        packed_exact
    } else {
        conn.query_row(
            "SELECT packed_info FROM MessageResourceInfo
             WHERE chat_id = ?1
               AND message_local_id = ?2
               AND (message_local_type = ?3 OR message_local_type % 4294967296 = ?3)
             ORDER BY message_create_time DESC
             LIMIT 1",
            rusqlite::params![chat_id, local_id, msg_local_type_lo32],
            |row| row.get(0),
        )
        .optional()
        .map_err(lookup_failed)?
    };

    let Some(blob) = packed else {
        return Ok(None);
    };
    Ok(extract_md5_from_packed_info(&blob).map(|md5| AttachmentMetadata { md5 }))
}

/// 从 `MessageResourceInfo.packed_info` (protobuf) 提取 32 字节 ASCII hex md5。
///
/// 主路径：搜 4 字节 marker `12 22 0a 20`（field=2 LEN, length=34, sub field=1 LEN, length=32），
/// 紧跟 32 字节 ASCII hex。
/// Fallback：扫整个 blob 找连续 32 字节合法 hex 字符。
pub fn extract_md5_from_packed_info(blob: &[u8]) -> Option<String> {
    const MARKER: &[u8; 4] = &[0x12, 0x22, 0x0A, 0x20];

    // 主路径
    if let Some(pos) = find_subslice(blob, MARKER) {
        let start = pos + MARKER.len();
        if start + 32 <= blob.len() {
            if let Ok(s) = std::str::from_utf8(&blob[start..start + 32]) {
                if s.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Some(s.to_ascii_lowercase());
                }
            }
        }
    }

    // Fallback：连续 32 字节合法 hex
    if blob.len() >= 32 {
        for start in 0..=blob.len() - 32 {
            let chunk = &blob[start..start + 32];
            if let Ok(s) = std::str::from_utf8(chunk) {
                if s.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Some(s.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

/// 简单的子串扫描（避免拉 memchr/memmem 依赖；blob 通常 < 1KB）
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// 在 `<attach_root>/<md5(chat)>/<YYYY-MM>/Img/<md5>[_t|_h].dat` 下找文件。
///
/// 优先级：full > `_h`（HD thumbnail）> `_t`（thumbnail）。返回最优的一个；
/// 找不到返回 None。
///
/// `attach_root` = `<wxchat_base>/msg/attach`。
/// `create_time` 用于先定位 `<YYYY-MM>` 子目录；找不到时再 fallback 全月份扫描，
/// 因为 WeChat 的 `YYYY-MM` 目录有时跟消息时间差 1 个月（按收到时间归档）。
pub fn find_dat_file(
    attach_root: &Path,
    chat: &str,
    file_md5: &str,
    create_time: i64,
) -> Result<Option<PathBuf>> {
    let chat_dir = attach_root.join(format!("{:x}", md5::compute(chat.as_bytes())));
    for month in three_month_candidates(create_time) {
        if let Some(path) = pick_best_in_img_dir(&chat_dir.join(month).join("Img"), file_md5)? {
            return Ok(Some(path));
        }
    }
    let entries = match std::fs::read_dir(&chat_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(lookup_failed(e).into()),
    };
    let mut months = Vec::new();
    for entry in entries {
        let path = entry.map_err(lookup_failed)?.path();
        if metadata(&path)?.is_some_and(|m| m.is_dir()) {
            months.push(path);
        }
    }
    months.sort();
    for month in months {
        if let Some(path) = pick_best_in_img_dir(&month.join("Img"), file_md5)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn metadata(path: &Path) -> Result<Option<std::fs::Metadata>> {
    match std::fs::metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(lookup_failed(e).into()),
    }
}

fn pick_best_in_img_dir(img_dir: &Path, file_md5: &str) -> Result<Option<PathBuf>> {
    for suffix in ["", "_h", "_t"] {
        let path = img_dir.join(format!("{file_md5}{suffix}.dat"));
        if metadata(&path)?.is_some_and(|m| m.is_file()) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn three_month_candidates(unix_ts: i64) -> Vec<String> {
    use chrono::{Datelike, Duration};
    let dt = match chrono::Local.timestamp_opt(unix_ts, 0).single() {
        Some(d) => d,
        None => return Vec::new(),
    };
    let prev = dt - Duration::days(31);
    let next = dt + Duration::days(31);
    [prev, dt, next]
        .iter()
        .map(|d| format!("{:04}-{:02}", d.year(), d.month()))
        .collect()
}

/// 把 `<wxchat_base>` （即 `db_storage` 父目录）拼成 `<base>/msg/attach`。
pub fn attach_root_for(wxchat_base: &Path) -> PathBuf {
    wxchat_base.join("msg").join("attach")
}

/// 完整流程：用 `attachment_id` 拿 md5 + 找 .dat。失败返回带具体诊断信息的 `Err`。
///
/// `resource_db_path` 是 daemon 缓存的加密库句柄。
/// `attach_root` 由 caller 拼好（`attach_root_for(wxchat_base)`）。
/// 同步函数 — caller 在 `spawn_blocking` 里跑。
pub fn resolve_blocking(
    id: &AttachmentId,
    resource_db_path: &crate::cache::Database,
    attach_root: &Path,
) -> Result<ResolvedAttachment> {
    let lo32_type: i64 = match id.kind {
        super::AttachmentKind::Image => 3,
        super::AttachmentKind::Voice => 34,
        super::AttachmentKind::Video => 43,
        super::AttachmentKind::File => 49,
    };

    let meta = lookup_md5_blocking(
        &*resource_db_path.open().map_err(lookup_failed)?,
        &id.chat,
        id.local_id,
        id.create_time,
        lo32_type,
    )?
    .ok_or_else(|| {
        crate::Error::new(
            "source_not_found",
            "attachment_id 已过期或附件资源记录不存在",
        )
    })?;

    let dat_path = find_dat_file(attach_root, &id.chat, &meta.md5, id.create_time)?
        .ok_or_else(|| crate::Error::new("source_not_found", "附件源文件不存在或尚未下载"))?;
    let size = metadata(&dat_path)?
        .ok_or_else(|| crate::Error::new("source_not_found", "附件源文件已清理"))?
        .len();

    Ok(ResolvedAttachment {
        id: id.clone(),
        md5: meta.md5,
        dat_path,
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_distinguishes_absence_and_failure() -> Result<()> {
        let f = crate::testutil::Fixture::new();
        let c = &f.writer;
        let check = |err: anyhow::Error| {
            assert_eq!(
                crate::Error::from_anyhow(&err).code,
                "attachment_lookup_failed"
            )
        };
        check(lookup_md5_blocking(c, "", 1, 1, 3).unwrap_err());
        c.execute_batch("CREATE TABLE ChatName2Id(user_name TEXT)")?;
        assert!(lookup_md5_blocking(c, "", 1, 1, 3)?.is_none());
        c.execute_batch("INSERT INTO ChatName2Id VALUES('')")?;
        check(lookup_md5_blocking(c, "", 1, 1, 3).unwrap_err());
        assert!(find_dat_file(&f.root, "", "", 1)?.is_none());
        // ENOTDIR is deterministic even for privileged test runners.
        std::fs::write(f.root.join(format!("{:x}", md5::compute(""))), [])?;
        check(find_dat_file(&f.root, "", "", 1).unwrap_err());
        Ok(())
    }

    #[test]
    fn extract_md5_main_path() {
        // 构造一段含 12 22 0a 20 marker 的 blob
        let mut blob = vec![0xAA, 0xBB, 0xCC];
        blob.extend_from_slice(&[0x12, 0x22, 0x0A, 0x20]);
        blob.extend_from_slice(b"deadbeefcafebabe1234567890abcdef");
        blob.extend_from_slice(&[0xFF, 0xFF]);
        assert_eq!(
            extract_md5_from_packed_info(&blob),
            Some("deadbeefcafebabe1234567890abcdef".to_string())
        );
    }

    #[test]
    fn extract_md5_fallback_no_marker() {
        // 没有 marker，但 blob 里有合法 32 字节 hex
        let mut blob = vec![0xFF, 0x00];
        blob.extend_from_slice(b"00112233445566778899aabbccddeeff");
        blob.extend_from_slice(&[0x01]);
        assert_eq!(
            extract_md5_from_packed_info(&blob),
            Some("00112233445566778899aabbccddeeff".to_string())
        );
    }

    #[test]
    fn extract_md5_uppercase_normalized_to_lower() {
        let mut blob = vec![0x12, 0x22, 0x0A, 0x20];
        blob.extend_from_slice(b"DEADBEEFCAFEBABE1234567890ABCDEF");
        // 上游/CI/本地 file md5 都是 lowercase；强制小写化避免大小写不一致导致命中失败
        assert_eq!(
            extract_md5_from_packed_info(&blob),
            Some("deadbeefcafebabe1234567890abcdef".to_string())
        );
    }

    #[test]
    fn extract_md5_returns_none_on_garbage() {
        let blob = vec![0; 16];
        assert!(extract_md5_from_packed_info(&blob).is_none());
    }

    #[test]
    fn lookup_md5_prefers_exact_create_time_over_latest_reuse() {
        let dir = tempdir_for_test();
        let db_path = dir.join("message_resource.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("CREATE TABLE ChatName2Id (user_name TEXT)", [])
            .unwrap();
        conn.execute(
            "INSERT INTO ChatName2Id (rowid, user_name) VALUES (1, 'room@chatroom')",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE MessageResourceInfo (
                chat_id INTEGER,
                message_local_id INTEGER,
                message_local_type INTEGER,
                message_create_time INTEGER,
                packed_info BLOB
            )",
            [],
        )
        .unwrap();

        let old_blob = {
            let mut blob = vec![0x12, 0x22, 0x0A, 0x20];
            blob.extend_from_slice(b"11111111111111111111111111111111");
            blob
        };
        let new_blob = {
            let mut blob = vec![0x12, 0x22, 0x0A, 0x20];
            blob.extend_from_slice(b"22222222222222222222222222222222");
            blob
        };

        conn.execute(
            "INSERT INTO MessageResourceInfo
             (chat_id, message_local_id, message_local_type, message_create_time, packed_info)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![1i64, 7i64, 3i64, 1000i64, old_blob],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO MessageResourceInfo
             (chat_id, message_local_id, message_local_type, message_create_time, packed_info)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![1i64, 7i64, 3i64, 2000i64, new_blob],
        )
        .unwrap();

        let old = lookup_md5_blocking(
            &Connection::open(&db_path).unwrap(),
            "room@chatroom",
            7,
            1000,
            3,
        )
        .unwrap()
        .unwrap();
        let new = lookup_md5_blocking(
            &Connection::open(&db_path).unwrap(),
            "room@chatroom",
            7,
            2000,
            3,
        )
        .unwrap()
        .unwrap();
        assert_eq!(old.md5, "11111111111111111111111111111111");
        assert_eq!(new.md5, "22222222222222222222222222222222");
    }

    #[test]
    fn three_month_candidates_includes_prev_curr_next() {
        // 2025-08-15 (mid-month) → 2025-07, 2025-08, 2025-09
        let ts = chrono::Local
            .with_ymd_and_hms(2025, 8, 15, 12, 0, 0)
            .unwrap()
            .timestamp();
        let v = three_month_candidates(ts);
        assert!(v.contains(&"2025-07".to_string()));
        assert!(v.contains(&"2025-08".to_string()));
        assert!(v.contains(&"2025-09".to_string()));
    }

    #[test]
    fn pick_best_prefers_full_then_h_then_t() {
        let tmp = tempdir_for_test();
        let img = tmp.join("Img");
        std::fs::create_dir_all(&img).unwrap();
        let md5 = "abcd1234";
        std::fs::write(img.join(format!("{}_t.dat", md5)), b"thumb").unwrap();
        std::fs::write(img.join(format!("{}_h.dat", md5)), b"hd").unwrap();
        // 只有 _t / _h 时取 _h
        assert_eq!(
            pick_best_in_img_dir(&img, md5)
                .unwrap()
                .unwrap()
                .file_name()
                .unwrap(),
            format!("{}_h.dat", md5).as_str()
        );
        // 加 full 后取 full
        std::fs::write(img.join(format!("{}.dat", md5)), b"full").unwrap();
        assert_eq!(
            pick_best_in_img_dir(&img, md5)
                .unwrap()
                .unwrap()
                .file_name()
                .unwrap(),
            format!("{}.dat", md5).as_str()
        );
    }

    fn tempdir_for_test() -> PathBuf {
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("wx-cli-attach-test-{}-{}", pid, nanos));
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}
