#![forbid(unsafe_code)]

mod attachments_repo;
pub mod blobs;
pub mod config_store;
pub mod error;
pub mod paths;
pub mod repository;
mod schema;
mod smart_folders_repo;
mod tags_repo;

pub use blobs::{BlobStore, DecodedImageRgba, encode_rgba_to_png};
pub use config_store::{load_config, save_config};
pub use error::StorageError;
pub use paths::{StoragePaths, atomic_write_private, enforce_private_file_permissions};
pub use repository::{NoteRepository, SOFT_DELETE_RETENTION_DAYS};
