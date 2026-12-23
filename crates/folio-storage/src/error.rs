use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("core domain error: {0}")]
    Core(#[from] folio_core::CoreError),

    #[error("config serialization error: {0}")]
    TomlSerialize(#[from] toml::ser::Error),

    #[error("config deserialization error: {0}")]
    TomlDeserialize(#[from] toml::de::Error),

    #[error("item not found: {0}")]
    NotFound(String),

    #[error("invalid operation: {0}")]
    InvalidOperation(String),

    #[error("failed to resolve XDG directories")]
    MissingHomeDir,
}
