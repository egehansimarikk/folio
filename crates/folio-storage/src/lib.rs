#![forbid(unsafe_code)]

pub mod config_store;
pub mod error;
pub mod paths;
pub mod repository;
mod schema;

pub use config_store::{load_config, save_config};
pub use error::StorageError;
pub use paths::{StoragePaths, atomic_write_private, enforce_private_file_permissions};
pub use repository::{NoteRepository, SOFT_DELETE_RETENTION_DAYS};
