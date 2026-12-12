// M0 preserves upstream interfaces and block iteration; refactoring belongs to M1.
#![allow(
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::chunks_exact_to_as_chunks
)]

mod cli;
mod mcp;
pub use wx_core::event;
use wx_core::{config, crypto, disk, scanner};
use wx_daemon::{self as daemon, ipc};

fn main() {
    if std::env::var("WX_DAEMON_MODE").is_ok() {
        daemon::run();
        return;
    }
    if std::env::args()
        .skip(1)
        .find(|arg| !arg.starts_with('-'))
        .as_deref()
        == Some("mcp")
    {
        // Validate CLI arguments before entering protocol mode (also supports --help).
        use clap::Parser;
        if let Err(error) = cli::Cli::try_parse() {
            error.exit();
        }
        std::panic::set_hook(Box::new(|_| wx_core::event!("[mcp] panic")));
        if mcp::run().is_err() {
            wx_core::event!("[mcp] server stopped with error");
        }
        return;
    }
    use clap::Parser;
    // Parse before any filesystem migration or Keychain interaction, including help/version.
    let parsed = match cli::Cli::try_parse() {
        Ok(parsed) => parsed,
        Err(_) => {
            cli::run();
            return;
        }
    };
    if parsed.needs_no_keys() {
        cli::run();
        return;
    }
    // Fast path for steady-state daemon queries: skip `/tmp` scan & Keychain migration check
    // when daemon socket already exists and no pending migration files exist.
    let cli_dir = config::cli_dir();
    let legacy_has_files = cli_dir
        .parent()
        .map(|home| home.join(".wx-cli"))
        .and_then(|p| std::fs::read_dir(p).ok())
        .is_some_and(|mut it| it.next().is_some());
    let fast_daemon_query = parsed.is_daemon_query()
        && config::sock_path().exists()
        && !cli_dir.join("pending_keys.json").exists()
        && !cli_dir.join("all_keys.json").exists()
        && !legacy_has_files;
    if fast_daemon_query {
        cli::run();
        return;
    }
    if disk::startup().is_err() {
        startup_error("permission_denied", "数据目录初始化失败（迁移或权限错误）");
        std::process::exit(1);
    }
    use std::io::IsTerminal;
    if let Err(e) = wx_core::keystore::configure_interaction(
        std::io::stdin().is_terminal() || std::io::stdout().is_terminal(),
    ) {
        startup_error("internal", &e.to_string());
        std::process::exit(1);
    }
    let doctor = std::env::args().any(|a| a == "doctor");
    if !doctor {
        if let Err(e) = wx_core::keystore::startup() {
            let error = wx_core::Error::from_anyhow(&e);
            if std::env::args().any(|a| a == "--json") {
                println!("{}", serde_json::json!({"error":error}));
            } else {
                eprintln!("{error}\n{}", error.hint.as_deref().unwrap_or(""));
            }
            std::process::exit(1);
        }
    }
    cli::run();
}

fn startup_error(code: &str, message: &str) {
    let error = wx_core::Error::new(code, message);
    if std::env::args().any(|a| a == "--json") {
        println!("{}", serde_json::json!({"error":error}));
    } else {
        eprintln!("{error}");
    }
}
