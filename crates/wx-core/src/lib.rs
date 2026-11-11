#![allow(
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::chunks_exact_to_as_chunks
)]
pub mod attachment;
pub mod cache;
pub mod config;
pub mod crypto;
pub mod disk;
pub mod keystore;
pub mod meta;
pub mod query;
pub mod scanner;
pub mod shard_meta;
#[cfg(test)]
mod testutil;

pub mod error;
pub mod model;
pub mod parse;
pub use error::Error;

pub mod schema;

#[cfg(unix)]
pub mod daemon_start;
