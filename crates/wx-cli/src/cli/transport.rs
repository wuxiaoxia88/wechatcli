use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config;
use crate::ipc::{Request, Response};

const STARTUP_TIMEOUT_SECS: u64 = 15;
#[cfg(unix)]
const STOP_TIMEOUT_MS: u64 = 2_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PidFile {
    pid: u32,
    #[serde(default)]
    exe: Option<PathBuf>,
}

/// 检查 daemon 是否存活
pub fn is_alive() -> bool {
    #[cfg(unix)]
    {
        ping_unix().unwrap_or(false)
    }
    #[cfg(windows)]
    {
        ping_windows().unwrap_or(false)
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// Read-only status; never starts a daemon or exposes paths/account identifiers.
pub fn daemon_status() -> serde_json::Value {
    let socket_ok = is_alive();
    let pid = read_pid_file(&config::pid_path())
        .ok()
        .flatten()
        .filter(|p| pid_belongs_to_daemon(p).unwrap_or(false))
        .map(|p| p.pid);
    serde_json::json!({"running": socket_ok || pid.is_some(), "pid": pid, "socket_ok": socket_ok})
}

/// 确保 daemon 运行，必要时自动启动
pub fn ensure_daemon() -> Result<()> {
    if is_alive() {
        return Ok(());
    }
    wx_core::event!("[daemon] starting");
    start_daemon()?;
    Ok(())
}

/// 停止 daemon（如果正在运行）
pub fn stop_daemon() -> Result<()> {
    let pid_path = config::pid_path();
    let pid_file = read_pid_file(&pid_path)?;
    let daemon_alive = is_alive();

    match pid_file {
        Some(pid_file) => {
            let belongs = pid_belongs_to_daemon(&pid_file)?;
            if daemon_alive && !belongs {
                bail!(
                    "daemon 正在运行，但 {} 指向的 PID {} 无法确认属于当前 wx-daemon",
                    pid_path.display(),
                    pid_file.pid
                );
            }
            if belongs {
                terminate_pid(pid_file.pid)?;
            }
        }
        None if daemon_alive => {
            bail!(
                "daemon 正在运行，但 {} 缺失或损坏，无法安全停止",
                pid_path.display()
            );
        }
        None => {}
    }

    cleanup_ipc_files();
    Ok(())
}

/// 启动 daemon 前检查 `~/.wx-cli/` 可写，给出比"超时"更明确的错误。
///
/// 典型坑：旧版本 `sudo wx init` 把目录留成 root 属主，非 root 的 daemon
/// 连 socket/log 都建不了，会静默失败 15s 超时。
fn preflight_cli_dir_writable() -> Result<()> {
    let cli_dir = config::cli_dir();
    std::fs::create_dir_all(&cli_dir)
        .with_context(|| format!("创建 {} 失败", cli_dir.display()))?;

    let probe = cli_dir.join(".daemon_probe");
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let dir = cli_dir.display();
            if cfg!(unix) {
                bail!(
                    "无法写入 {dir}（权限不足）\n\n\
                     这通常是老版本的 `sudo wx init` 把目录属主留成了 root。\n\
                     修复：\n\n    \
                     sudo chown -R $(whoami) {dir}\n\n\
                     （新版已修复此问题，下次 init 不会再发生）",
                )
            } else {
                bail!("无法写入 {dir}: {e}")
            }
        }
        Err(e) => bail!("无法写入 {}: {}", cli_dir.display(), e),
    }
}

/// 启动 daemon 进程（自身二进制，设置 WX_DAEMON_MODE=1）
fn start_daemon() -> Result<()> {
    let exe = std::env::current_exe().context("无法获取当前可执行文件路径")?;
    let reservation = wx_core::daemon_start::Lock::acquire(&config::cli_dir())?;
    if reservation.is_none() {
        return wait_for_startup();
    }
    if is_alive() {
        return Ok(());
    }
    let reservation = reservation.unwrap();
    let _ = std::fs::remove_file(wx_core::daemon_start::status_path());

    // 预检：当前用户是否能写 ~/.wx-cli/。如果不能，给出可操作的错误信息，
    // 而不是 spawn 一个注定失败的 daemon 然后超时 15s。
    preflight_cli_dir_writable()?;

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let stdout_stdio = std::process::Stdio::null();
        let stderr_stdio = std::process::Stdio::null();
        let mut cmd = std::process::Command::new(&exe);
        let lock_fd = reservation.inherited_fd()?;
        cmd.env("WX_DAEMON_LOCK_FD", lock_fd.to_string())
            .env("WX_DAEMON_MODE", "1")
            .stdin(std::process::Stdio::null())
            .stdout(stdout_stdio)
            .stderr(stderr_stdio);
        // SAFETY: setsid() 在 fork 后的子进程中调用，使 daemon 脱离控制终端
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(lock_fd, libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::setsid();
                Ok(())
            });
        }
        let mut child = cmd.spawn().context("无法启动 daemon 进程")?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let stdout_stdio = std::process::Stdio::null();
        let stderr_stdio = std::process::Stdio::null();
        let _child = std::process::Command::new(&exe)
            .env("WX_DAEMON_MODE", "1")
            .stdin(std::process::Stdio::null())
            .stdout(stdout_stdio)
            .stderr(stderr_stdio)
            .creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW)
            .spawn()
            .context("无法启动 daemon 进程")?;
    }

    drop(reservation);
    wait_for_startup()
}

fn wait_for_startup() -> Result<()> {
    wait_for_startup_with(wx_core::daemon_start::read_failure, is_alive)
}
fn wait_for_startup_with(
    mut failure: impl FnMut() -> Result<Option<wx_core::Error>>,
    mut alive: impl FnMut() -> bool,
) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(STARTUP_TIMEOUT_SECS);
    while std::time::Instant::now() < deadline {
        if let Some(error) = failure()? {
            return Err(error.into());
        }
        if alive() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(wx_core::Error::new("daemon_unavailable", "后台服务启动超时，请检查 daemon 日志").into())
}

fn read_pid_file(path: &Path) -> Result<Option<PidFile>> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("读取 {} 失败", path.display())),
    };
    if let Ok(pid_file) = serde_json::from_str::<PidFile>(&content) {
        return Ok(Some(pid_file));
    }
    if let Ok(pid) = content.trim().parse::<u32>() {
        return Ok(Some(PidFile {
            pid,
            exe: std::env::current_exe().ok(),
        }));
    }
    bail!("{} 不是合法的 PID 文件", path.display())
}

fn cleanup_ipc_files() {
    let _ = std::fs::remove_file(config::sock_path());
    let _ = std::fs::remove_file(config::pid_path());
}

#[cfg(unix)]
fn ping_unix() -> Result<bool> {
    use std::os::unix::net::UnixStream;
    let sock_path = config::sock_path();
    if !sock_path.exists() {
        return Ok(false);
    }
    let mut stream = UnixStream::connect(&sock_path)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;

    let req = serde_json::to_string(&Request::Ping)? + "\n";
    stream.write_all(req.as_bytes())?;

    let mut reader = BufReader::new(&stream);
    let line = crate::ipc::read_frame(&mut reader)?.context("后台响应为空")??;

    let resp: Response = serde_json::from_str(&line)?;
    Ok(resp.ok && resp.data.get("pong").and_then(|p| p.as_bool()) == Some(true))
}

#[cfg(windows)]
const WINDOWS_PIPE_NAME: &str = r"\\.\pipe\wx-cli-daemon";

#[cfg(windows)]
fn open_windows_pipe() -> Result<std::fs::File> {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(WINDOWS_PIPE_NAME)
        {
            Ok(file) => return Ok(file),
            // ERROR_PIPE_BUSY (231): briefly retry while server rotates pipe instance.
            Err(e) if e.raw_os_error() == Some(231) && std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e).context("连接 daemon named pipe 失败"),
        }
    }
}

#[cfg(windows)]
fn ping_windows() -> Result<bool> {
    let mut stream = open_windows_pipe()?;
    let req = serde_json::to_string(&Request::Ping)? + "\n";
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let line = crate::ipc::read_frame(&mut reader)?.context("后台响应为空")??;

    let resp: Response = serde_json::from_str(&line)?;
    Ok(resp.ok && resp.data.get("pong").and_then(|p| p.as_bool()) == Some(true))
}

fn pid_belongs_to_daemon(pid_file: &PidFile) -> Result<bool> {
    let expected_exe = pid_file
        .exe
        .clone()
        .or_else(|| std::env::current_exe().ok());
    #[cfg(unix)]
    {
        unix_pid_matches_daemon(pid_file.pid, expected_exe.as_deref())
    }
    #[cfg(windows)]
    {
        windows_pid_matches_daemon(pid_file.pid, expected_exe.as_deref())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = expected_exe;
        Ok(true)
    }
}

#[cfg(unix)]
fn unix_pid_matches_daemon(pid: u32, expected_exe: Option<&Path>) -> Result<bool> {
    let Some(expected_exe) = expected_exe else {
        return Ok(false);
    };
    let output = std::process::Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .with_context(|| format!("读取 PID {} 的 command 失败", pid))?;
    if !output.status.success() {
        return Ok(false);
    }
    let command = String::from_utf8_lossy(&output.stdout);
    let expected = expected_exe.to_string_lossy();
    if command.contains(expected.as_ref()) {
        return Ok(true);
    }
    let Some(exe_name) = expected_exe.file_name().and_then(|name| name.to_str()) else {
        return Ok(false);
    };
    Ok(command
        .split_whitespace()
        .any(|part| part == exe_name || part.ends_with(&format!("/{}", exe_name))))
}

#[cfg(windows)]
fn windows_pid_matches_daemon(pid: u32, expected_exe: Option<&Path>) -> Result<bool> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let Some(expected_exe) = expected_exe else {
        return Ok(false);
    };
    let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => handle,
        Err(_) => return Ok(false),
    };

    let mut buf = vec![0u16; 260];
    let mut len = buf.len() as u32;
    let actual = unsafe {
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        result
    };
    if actual.is_err() {
        return Ok(false);
    }

    let actual_path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
    Ok(normalize_exe_path(&actual_path) == normalize_exe_path(expected_exe))
}

#[cfg(windows)]
fn normalize_exe_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase()
}

fn terminate_pid(pid: u32) -> Result<()> {
    #[cfg(unix)]
    {
        terminate_pid_unix(pid)
    }
    #[cfg(windows)]
    {
        terminate_pid_windows(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        Ok(())
    }
}

#[cfg(unix)]
fn terminate_pid_unix(pid: u32) -> Result<()> {
    let rc = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        bail!("停止 PID {} 失败: {}", pid, err);
    }

    let deadline = std::time::Instant::now() + Duration::from_millis(STOP_TIMEOUT_MS);
    while std::time::Instant::now() < deadline {
        if !unix_process_exists(pid) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    bail!("等待 PID {} 退出超时", pid)
}

#[cfg(unix)]
fn unix_process_exists(pid: u32) -> bool {
    let rc = unsafe { libc::kill(pid as i32, 0) };
    if rc == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    err.raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn terminate_pid_windows(pid: u32) -> Result<()> {
    let status = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .status()
        .with_context(|| format!("执行 taskkill /PID {} 失败", pid))?;
    if !status.success() {
        bail!("停止 PID {} 失败: taskkill exit {:?}", pid, status.code());
    }
    Ok(())
}

/// 向 daemon 发送请求并返回响应（直连快路径：省略冗余 Ping，仅连接失败时拉起 daemon 重试）
pub fn send(req: Request) -> Result<Response> {
    #[cfg(test)]
    if let Some(value) = TEST_RESPONSE.with(|v| v.borrow().clone()) {
        return Ok(Response::ok(value));
    }

    #[cfg(unix)]
    {
        match try_send_unix(&req) {
            Ok(resp) => return Ok(resp),
            Err(SendAttempt::DaemonError(e)) => return Err(transport_error(e)),
            Err(SendAttempt::ConnectFailed) => {}
        }
        ensure_daemon().map_err(transport_error)?;
        send_unix(&req).map_err(transport_error)
    }
    #[cfg(windows)]
    {
        match try_send_windows(&req) {
            Ok(resp) => return Ok(resp),
            Err(SendAttempt::DaemonError(e)) => return Err(transport_error(e)),
            Err(SendAttempt::ConnectFailed) => {}
        }
        ensure_daemon().map_err(transport_error)?;
        send_windows(&req).map_err(transport_error)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = req;
        bail!("不支持当前平台")
    }
}

enum SendAttempt {
    ConnectFailed,
    DaemonError(anyhow::Error),
}

#[cfg(unix)]
fn try_send_unix(req: &Request) -> std::result::Result<Response, SendAttempt> {
    use std::os::unix::net::UnixStream;
    let sock_path = config::sock_path();
    let stream = match UnixStream::connect(&sock_path) {
        Ok(s) => s,
        Err(_) => return Err(SendAttempt::ConnectFailed),
    };
    send_on_unix_stream(stream, req).map_err(SendAttempt::DaemonError)
}

#[cfg(unix)]
fn send_unix(req: &Request) -> Result<Response> {
    use std::os::unix::net::UnixStream;
    let sock_path = config::sock_path();
    let stream = UnixStream::connect(&sock_path).context("连接 daemon socket 失败")?;
    send_on_unix_stream(stream, req)
}

#[cfg(unix)]
fn send_on_unix_stream(
    mut stream: std::os::unix::net::UnixStream,
    req: &Request,
) -> Result<Response> {
    stream.set_read_timeout(Some(Duration::from_secs(120)))?;
    stream.set_write_timeout(Some(Duration::from_secs(120)))?;

    let req_str = serde_json::to_string(req)? + "\n";
    stream.write_all(req_str.as_bytes())?;

    let mut reader = BufReader::new(&stream);
    let line = crate::ipc::read_frame(&mut reader)?.context("后台响应为空")??;

    let resp: Response = serde_json::from_str(&line).context("解析 daemon 响应失败")?;

    if !resp.ok {
        return Err(resp
            .error
            .unwrap_or_else(|| wx_core::Error::new("internal", "后台服务返回无效错误"))
            .into());
    }

    Ok(resp)
}

#[cfg(windows)]
fn try_send_windows(req: &Request) -> std::result::Result<Response, SendAttempt> {
    let stream = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(WINDOWS_PIPE_NAME)
    {
        Ok(s) => s,
        Err(_) => return Err(SendAttempt::ConnectFailed),
    };
    send_on_windows_pipe(stream, req).map_err(SendAttempt::DaemonError)
}

#[cfg(windows)]
fn send_windows(req: &Request) -> Result<Response> {
    let stream = open_windows_pipe()?;
    send_on_windows_pipe(stream, req)
}

#[cfg(windows)]
fn send_on_windows_pipe(mut stream: std::fs::File, req: &Request) -> Result<Response> {
    let req_str = serde_json::to_string(req)? + "\n";
    stream.write_all(req_str.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let line = crate::ipc::read_frame(&mut reader)?.context("后台响应为空")??;

    let resp: Response = serde_json::from_str(&line).context("解析 daemon 响应失败")?;

    if !resp.ok {
        return Err(resp
            .error
            .unwrap_or_else(|| wx_core::Error::new("internal", "后台服务返回无效错误"))
            .into());
    }

    Ok(resp)
}

fn transport_error(error: anyhow::Error) -> anyhow::Error {
    if error.downcast_ref::<wx_core::Error>().is_some() {
        error
    } else {
        wx_core::Error::new("daemon_unavailable", "后台服务通信失败").into()
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    #[test]
    fn initialization_failure_reaches_client_with_specific_code_within_two_seconds() {
        let start = std::time::Instant::now();
        let expected = wx_core::keystore::auth_required();
        let bytes = serde_json::to_vec(&expected).unwrap();
        let mut attempts = 0;
        let error = wait_for_startup_with(
            || {
                attempts += 1;
                if attempts < 2 {
                    Ok(None)
                } else {
                    Ok(Some(serde_json::from_slice(&bytes)?))
                }
            },
            || false,
        )
        .unwrap_err();
        let error = transport_error(error);
        assert!(start.elapsed() < Duration::from_secs(2));
        let error = wx_core::Error::from_anyhow(&error);
        assert_eq!(error.code, "keychain_auth_required");
        assert_eq!(error.hint, expected.hint);
    }
    #[test]
    fn waiting_client_uses_existing_startup() {
        let mut probes = 0;
        wait_for_startup_with(
            || Ok(None),
            || {
                probes += 1;
                probes == 2
            },
        )
        .unwrap();
        assert_eq!(probes, 2);
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_RESPONSE: std::cell::RefCell<Option<serde_json::Value>> = const { std::cell::RefCell::new(None) };
}
