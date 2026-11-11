// M0 preserves upstream interfaces and block iteration; refactoring belongs to M1.
#![allow(
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::chunks_exact_to_as_chunks
)]

mod attachment;
mod cli;
mod config;
mod crypto;
mod daemon;
mod disk;
mod ipc;
mod scanner;
#[cfg(test)]
mod testutil;

fn main() {
    if disk::startup().is_err() {
        eprintln!("数据目录初始化失败（迁移或权限错误）");
        std::process::exit(1);
    }
    if std::env::var("WX_DAEMON_MODE").is_ok() {
        daemon::run();
    } else {
        cli::run();
    }
}
