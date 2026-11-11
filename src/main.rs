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
mod ipc;
mod scanner;

fn main() {
    if std::env::var("WX_DAEMON_MODE").is_ok() {
        daemon::run();
    } else {
        cli::run();
    }
}
