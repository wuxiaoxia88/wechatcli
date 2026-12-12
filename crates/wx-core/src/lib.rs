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
pub mod state;
pub mod sync;
#[cfg(test)]
mod testutil;

pub mod error;
pub mod model;
pub mod parse;
pub use error::Error;

pub mod schema;

pub mod daemon_start;

pub mod ocr;
pub mod voice;
pub(crate) mod worker;
