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
        eprintln!("数据目录初始化失败（迁移或权限错误）");
        std::process::exit(1);
    }
    if let Err(e) = wx_core::keystore::startup() {
        eprintln!("密钥迁移失败: {e}");
        std::process::exit(1);
    }
    if std::env::var("WX_DAEMON_MODE").is_ok() {
        daemon::run();
    } else {
        cli::run();
    }
}
