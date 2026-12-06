//! Startup reservation shared by the launcher and daemon. Never unlink the lock inode.
use anyhow::Result;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

pub fn status_path() -> PathBuf {
    crate::config::cli_dir().join("daemon.status")
}

#[allow(dead_code)]
pub struct Lock(File);

impl Lock {
    #[cfg(unix)]
    pub fn acquire(dir: &Path) -> Result<Option<Self>> {
        use std::os::fd::AsRawFd;
        std::fs::create_dir_all(dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("daemon.lock"))?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::WouldBlock {
                return Ok(None);
            }
            return Err(e.into());
        }
        Ok(Some(Self(file)))
    }

    #[cfg(windows)]
    pub fn acquire(dir: &Path) -> Result<Option<Self>> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
        };
        use windows::Win32::System::IO::OVERLAPPED;

        std::fs::create_dir_all(dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("daemon.lock"))?;
        let handle = HANDLE(file.as_raw_handle() as *mut core::ffi::c_void);
        let mut overlapped = OVERLAPPED::default();
        // SAFETY: standard Win32 non-blocking exclusive byte-range lock on daemon.lock.
        let res = unsafe {
            LockFileEx(
                handle,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        match res {
            Ok(()) => Ok(Some(Self(file))),
            Err(_) => {
                // ERROR_LOCK_VIOLATION (33) means another launcher/daemon holds the reservation.
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(33) {
                    Ok(None)
                } else {
                    Err(err.into())
                }
            }
        }
    }

    #[cfg(not(any(unix, windows)))]
    pub fn acquire(dir: &Path) -> Result<Option<Self>> {
        std::fs::create_dir_all(dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("daemon.lock"))?;
        Ok(Some(Self(file)))
    }

    /// The child inherits the same open file description and therefore the reservation.
    #[cfg(unix)]
    pub fn inherited_fd(&self) -> Result<i32> {
        use std::os::fd::AsRawFd;
        let fd = self.0.as_raw_fd();
        Ok(fd)
    }

    pub fn from_environment() -> Result<Option<Self>> {
        Self::from_directory(&crate::config::cli_dir())
    }

    #[cfg(unix)]
    fn from_directory(dir: &Path) -> Result<Option<Self>> {
        use std::os::fd::{AsRawFd, FromRawFd};
        if let Ok(fd) = std::env::var("WX_DAEMON_LOCK_FD") {
            let fd: i32 = fd.parse()?;
            if fd < 3 {
                anyhow::bail!("invalid daemon lock descriptor");
            }
            let file = unsafe { File::from_raw_fd(fd) };
            let expected = std::fs::metadata(dir.join("daemon.lock"))?;
            use std::os::unix::fs::MetadataExt;
            let actual = file.metadata()?;
            if actual.dev() != expected.dev() || actual.ino() != expected.ino() {
                anyhow::bail!("invalid daemon lock file");
            }
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                anyhow::bail!("daemon lock unavailable");
            }
            unsafe {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(Some(Self(file)))
        } else {
            Self::acquire(dir)
        }
    }

    #[cfg(not(unix))]
    fn from_directory(dir: &Path) -> Result<Option<Self>> {
        // On Windows the launcher drops its reservation before waiting; retry briefly
        // so the newly spawned daemon acquires the lock cleanly.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Some(lock) = Self::acquire(dir)? {
                return Ok(Some(lock));
            }
            if std::time::Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
}

pub fn failure(error: &anyhow::Error) -> Result<()> {
    crate::disk::atomic_write(
        &status_path(),
        serde_json::to_vec(&crate::Error::from_anyhow(error))?,
    )
}

pub fn read_failure() -> Result<Option<crate::Error>> {
    match std::fs::read(status_path()) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn inherited_lock_child() {
        let Some(dir) = std::env::var_os("WX_TEST_LOCK_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let _lock = Lock::from_directory(&dir).unwrap().unwrap();
        std::fs::write(dir.join("ready"), b"ready").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !dir.join("release").exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[cfg(unix)]
    #[test]
    fn reservation_survives_launcher_close_until_child_exits() {
        use std::os::unix::process::CommandExt;
        let dir = std::env::temp_dir().join(format!("m2b-transfer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lock = Lock::acquire(&dir).unwrap().unwrap();
        let fd = lock.inherited_fd().unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "daemon_start::tests::inherited_lock_child"])
            .env("WX_TEST_LOCK_DIR", &dir)
            .env("WX_DAEMON_LOCK_FD", fd.to_string());
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        drop(lock);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !dir.join("ready").exists() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("lock child exited: {status}");
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(Lock::acquire(&dir).unwrap().is_none());
        std::fs::write(dir.join("release"), b"release").unwrap();
        assert!(child.wait().unwrap().success());
        assert!(Lock::acquire(&dir).unwrap().is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn five_concurrent_launchers_have_one_owner() {
        let dir = std::env::temp_dir().join(format!("m2b-lock-{}", std::process::id()));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(5));
        let handles: Vec<_> = (0..5)
            .map(|_| {
                let dir = dir.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let lock = Lock::acquire(&dir).unwrap();
                    barrier.wait();
                    lock.is_some()
                })
            })
            .collect();
        assert_eq!(
            handles
                .into_iter()
                .map(|h| usize::from(h.join().unwrap()))
                .sum::<usize>(),
            1
        );
        // Other tests can fork briefly before exec closes CLOEXEC descriptors.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            if Lock::acquire(&dir).unwrap().is_some() {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
