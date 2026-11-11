// M0 preserves upstream interfaces and block iteration; refactoring belongs to M1.
#![allow(
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::chunks_exact_to_as_chunks
)]

mod cli;
pub use wx_core::event;
use wx_core::{config, crypto, disk, scanner};
use wx_daemon::{self as daemon, ipc};

fn main() {
    if disk::startup().is_err() {
        startup_error("permission_denied", "数据目录初始化失败（迁移或权限错误）");
        std::process::exit(1);
    }
    if wx_core::keystore::startup().is_err() {
        startup_error("internal", "密钥迁移失败");
        std::process::exit(1);
    }
    if std::env::var("WX_DAEMON_MODE").is_ok() {
        daemon::run();
    } else {
        cli::run();
    }
}

fn startup_error(code: &str, message: &str) {
    let error = wx_core::Error::new(code, message);
    if std::env::args().any(|a| a == "--json") {
        println!("{}", serde_json::json!({"error":error}));
    } else {
        eprintln!("{error}");
    }
}
