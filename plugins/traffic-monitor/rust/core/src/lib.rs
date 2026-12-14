//! Reusable traffic capture and history components for the Veyrix host and Worker.

pub mod history;
pub mod model;

#[cfg(windows)]
pub mod capture;

pub use model::Bytes;

/// Directory below the caller's application-local data directory.
pub const DATA_DIRECTORY_NAME: &str = "traffic";
/// SQLite database filename below [`DATA_DIRECTORY_NAME`].
pub const DATABASE_FILE_NAME: &str = "tun.sqlite3";
/// Single-writer lock filename below [`DATA_DIRECTORY_NAME`].
pub const WRITER_LOCK_FILE_NAME: &str = "writer.lock";
