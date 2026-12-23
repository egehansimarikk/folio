use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("unsupported document schema version {found} (max supported: {supported})")]
    UnsupportedSchemaVersion { found: u32, supported: u32 },

    #[error("failed to serialize or deserialize document: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("invalid identifier: {0}")]
    InvalidId(#[from] uuid::Error),

    #[error("name cannot be empty")]
    EmptyName,
}
