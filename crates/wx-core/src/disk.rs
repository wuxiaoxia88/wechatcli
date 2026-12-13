//! Data-directory policy and bounded, content-free event logging.
use anyhow::{bail, Result};
use serde::Serialize;
use std::path::Path;
pub const LOG_LIMIT: u64 = 5 * 1024 * 1024;
pub const DATA_LIMIT: u64 = 200 * 1024 * 1024;
const ALLOWED: &[&str] = &[
    "config.json",
    "pending_keys.json",
    "keys.dpapi",
    "state.db",
    "state.db-wal",
    "state.db-shm",
    "logs",
    "models",
    "daemon.pid",
    "daemon.lock",
    "quota.lock",
    "daemon.status",
    "daemon.sock",
];
#[derive(Serialize, schemars::JsonSchema)]
pub struct Audit {
    pub total_bytes: u64,
    pub state_db_bytes: u64,
    pub journal_rows: Option<u64>,
    pub items: std::collections::BTreeMap<String, u64>,
    pub unexpected: Vec<String>,
    pub logs_over_quota: bool,
    pub data_over_quota: bool,
}
fn size(path: &Path) -> Result<u64> {
    let m = std::fs::symlink_metadata(path)?;
    if m.is_dir() {
        let mut n = 0;
        for e in std::fs::read_dir(path)? {
            n += size(&e?.path())?;
        }
        Ok(n)
    } else {
        Ok(m.len())
    }
}
pub fn audit(root: &Path) -> Result<Audit> {
    let mut a = Audit {
        total_bytes: 0,
        state_db_bytes: 0,
        journal_rows: None,
        items: Default::default(),
        unexpected: vec![],
        logs_over_quota: false,
        data_over_quota: false,
    };
    if !root.exists() {
        return Ok(a);
    }
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let n = size(&entry.path())?;
        a.total_bytes += n;
        if !ALLOWED.contains(&name.as_str()) || entry.file_type()?.is_symlink() {
            a.unexpected.push(name.clone());
        }
        a.items.insert(name, n);
    }
    a.logs_over_quota = a.items.get("logs").copied().unwrap_or(0) > LOG_LIMIT * 4;
    a.data_over_quota = a
        .total_bytes
        .saturating_sub(a.items.get("models").copied().unwrap_or(0))
        > DATA_LIMIT;
    a.state_db_bytes = a.items.get("state.db").copied().unwrap_or(0);
    // Do not open SQLite in the quota hot path: it can touch shm even for reads.
    a.unexpected.sort();
    Ok(a)
}
/// Unlike daemon.lock, this lock is held only for the duration of one write.
/// Never unlink the inode while other processes may be waiting on it.
pub(crate) struct Budget<'a> {
    root: &'a Path,
    _file: std::fs::File,
}
impl<'a> Budget<'a> {
    pub(crate) fn lock(root: &'a Path) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("quota.lock"))?;
        file.lock()?;
        Ok(Self { root, _file: file })
    }
    pub(crate) fn check(&self, incoming: u64) -> Result<()> {
        let root = self.root;
        let usage = |a: Audit| {
            // A checkpoint may extend state.db before truncating the WAL.
            // Keep that space reserved even between separate transactions.
            a.total_bytes
                .saturating_sub(a.items.get("models").copied().unwrap_or(0))
                .saturating_add(a.items.get("state.db-wal").copied().unwrap_or(0))
        };
        if usage(audit(root)?).saturating_add(incoming) <= DATA_LIMIT {
            return Ok(());
        }
        for i in (1..=3).rev() {
            let p = root.join(format!("logs/daemon.log.{i}"));
            if p.exists() {
                std::fs::remove_file(p)?;
            }
            if usage(audit(root)?).saturating_add(incoming) <= DATA_LIMIT {
                return Ok(());
            }
        }
        bail!("data quota exceeded; remove old logs and retry")
    }
}
/// Early preflight only. A writer must recheck inside its own critical section.
pub fn ensure_capacity(root: &Path, incoming: u64) -> Result<()> {
    Budget::lock(root)?.check(incoming)
}
pub fn atomic_write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap_or(Path::new("."));
    let bytes = bytes.as_ref();
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    std::fs::create_dir_all(parent)?;
    let budget = Budget::lock(parent)?;
    budget.check(bytes.len() as u64)?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    let mut created = false;
    let result = (|| -> Result<()> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        created = true;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        replace_file(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() && created {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub(crate) fn replace_file(from: &Path, to: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        // Windows `std::fs::rename` fails if destination exists on older toolchains / locks;
        // MoveFileExW(MOVEFILE_REPLACE_EXISTING) replaces atomically on NTFS.
        use std::os::windows::ffi::OsStrExt;
        let src: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
        const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
        const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
        extern "system" {
            fn MoveFileExW(
                lpExistingFileName: *const u16,
                lpNewFileName: *const u16,
                dwFlags: u32,
            ) -> i32;
        }
        let ok = unsafe {
            MoveFileExW(
                src.as_ptr(),
                dst.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(from, to)?;
        Ok(())
    }
}
pub fn rotate(path: &Path, incoming: u64) -> Result<()> {
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) + incoming <= LOG_LIMIT {
        return Ok(());
    }
    let archive = |i| path.with_file_name(format!("daemon.log.{i}"));
    if archive(3).exists() {
        std::fs::remove_file(archive(3))?;
    }
    for i in (1..3).rev() {
        if archive(i).exists() {
            std::fs::rename(archive(i), archive(i + 1))?;
        }
    }
    if path.exists() {
        std::fs::rename(path, archive(1))?;
    }
    Ok(())
}
/// Dynamic strings (including errors and source paths) are private by default.
/// Numeric operational counters and timings retain their values.
pub fn redact<T: std::fmt::Display + ?Sized>(value: &T) -> String {
    match std::any::type_name::<T>() {
        "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64" | "i128"
        | "isize" | "f32" | "f64" | "bool" => value.to_string(),
        _ => "[redacted]".into(),
    }
}
pub fn event(location: &str, message: std::fmt::Arguments<'_>) {
    use std::io::Write;

    let line = format!("{location}: {}\n", message);
    let path = crate::config::log_path();
    let _ = (|| -> Result<()> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        let root = crate::config::cli_dir();
        let budget = Budget::lock(&root)?;
        let incoming = line.len() as u64;
        if incoming > LOG_LIMIT {
            bail!("log entry exceeds quota");
        }
        rotate(&path, incoming)?;
        budget.check(incoming)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        f.write_all(line.as_bytes())?;
        Ok(())
    })();
}
#[macro_export]
macro_rules! event {
    ($template:literal $(, $value:expr)* $(,)?) => {
        $crate::disk::event(concat!(file!(), ":", line!()),
            format_args!($template $(, $crate::disk::redact(&$value))*))
    };
}
pub fn migrate(old: &Path, new: &Path) -> Result<()> {
    std::fs::create_dir_all(new)?;
    for name in ["all_keys.json", "config.json"] {
        let src = old.join(name);
        let dst = new.join(name);
        if src.exists() && !dst.exists() {
            let mut bytes = std::fs::read(&src)?;
            if name == "config.json" {
                let mut v: serde_json::Value = serde_json::from_slice(&bytes)?;
                v["keys_file"] = serde_json::json!("all_keys.json");
                bytes = serde_json::to_vec_pretty(&v)?;
            }
            atomic_write(&dst, bytes)?;
            std::fs::remove_file(src)?;
        }
    }
    for root in [old, new] {
        let cache = root.join("cache");
        if cache.exists() {
            std::fs::remove_dir_all(cache)?;
        }
    }
    Ok(())
}
pub fn startup() -> Result<()> {
    let new = crate::config::cli_dir();
    let old = new.parent().unwrap().join(".wx-cli");
    migrate(&old, &new)?;
    for e in std::fs::read_dir(std::env::temp_dir())? {
        let e = e?;
        if e.file_name().to_string_lossy().starts_with("wx-cli-hook-") && e.file_type()?.is_dir() {
            let name = e.file_name();
            let pid = name
                .to_string_lossy()
                .trim_start_matches("wx-cli-hook-")
                .parse::<i32>()
                .ok();
            #[cfg(unix)]
            if pid.is_some_and(|pid| unsafe { libc::kill(pid, 0) } == 0) {
                continue;
            }
            std::fs::remove_dir_all(e.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod log_tests {
    use super::redact;
    #[test]
    fn private_values_are_redacted_but_operational_values_survive() {
        for value in [
            "synthetic body",
            "wxid_synthetic",
            "/synthetic/account/db_storage",
            &"ab".repeat(32),
        ] {
            assert_eq!(redact(value), "[redacted]");
        }
        let event = format!(
            "daemon 预热完成，{} 个消息分片，耗时 {}ms；路径 {}",
            redact(&3usize),
            redact(&120u128),
            redact("/synthetic/private")
        );
        assert_eq!(
            event,
            "daemon 预热完成，3 个消息分片，耗时 120ms；路径 [redacted]"
        );
        assert_eq!(redact(&anyhow::anyhow!("synthetic secret")), "[redacted]");
    }

    #[test]
    fn concurrent_writers_share_last_bytes() {
        let fixture = crate::testutil::Fixture::new();
        let root = fixture.root.join("data");
        std::fs::create_dir(&root).unwrap();
        std::fs::File::create(root.join("state.db"))
            .unwrap()
            .set_len(super::DATA_LIMIT - 8)
            .unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let write = |name: &str| {
                start.wait();
                super::atomic_write(&root.join(name), [0; 8]).is_ok()
            };
            let a = scope.spawn(move || write("config.json"));
            let b = scope.spawn(move || write("daemon.pid"));
            assert_ne!(a.join().unwrap(), b.join().unwrap());
        });
        let audit = super::audit(&root).unwrap();
        assert_eq!(audit.total_bytes, super::DATA_LIMIT);
        assert!(audit.unexpected.is_empty());
    }

    #[test]
    fn concurrent_atomic_writes_leave_no_temp_files() {
        let fixture = crate::testutil::Fixture::new();
        let target = fixture.root.join("concurrent.json");
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let target = target.clone();
                std::thread::spawn(move || {
                    for j in 0..5 {
                        super::atomic_write(&target, format!("{{\"t\":{i},\"n\":{j}}}")).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(target.exists());
        let leftovers: Vec<_> = std::fs::read_dir(&fixture.root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());
    }
}
