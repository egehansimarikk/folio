use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension};

use crate::error::StorageError;

const MIGRATION_1_SQL: &str = r"
CREATE TABLE IF NOT EXISTS folders (
    id          TEXT PRIMARY KEY NOT NULL,
    parent_id   TEXT REFERENCES folders(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    sort_order  INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    deleted_at  TEXT
);

CREATE INDEX IF NOT EXISTS idx_folders_parent ON folders(parent_id);
CREATE INDEX IF NOT EXISTS idx_folders_deleted ON folders(deleted_at);

CREATE TABLE IF NOT EXISTS notes (
    id                 TEXT PRIMARY KEY NOT NULL,
    folder_id          TEXT REFERENCES folders(id) ON DELETE SET NULL,
    title              TEXT NOT NULL,
    snippet            TEXT NOT NULL DEFAULT '',
    content_json       TEXT,
    encrypted_payload  BLOB,
    is_locked          INTEGER NOT NULL DEFAULT 0,
    is_pinned          INTEGER NOT NULL DEFAULT 0,
    has_checklist      INTEGER NOT NULL DEFAULT 0,
    has_attachments    INTEGER NOT NULL DEFAULT 0,
    word_count         INTEGER NOT NULL DEFAULT 0,
    char_count         INTEGER NOT NULL DEFAULT 0,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL,
    deleted_at         TEXT
);

CREATE INDEX IF NOT EXISTS idx_notes_folder ON notes(folder_id);
CREATE INDEX IF NOT EXISTS idx_notes_deleted ON notes(deleted_at);
CREATE INDEX IF NOT EXISTS idx_notes_pinned_updated ON notes(is_pinned DESC, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_notes_updated ON notes(updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_notes_created ON notes(created_at DESC);

CREATE TABLE IF NOT EXISTS tags (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    name_norm    TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    search_key   TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tags_search_key ON tags(search_key);

CREATE TABLE IF NOT EXISTS note_tags (
    note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    tag_id  INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (note_id, tag_id)
);

CREATE INDEX IF NOT EXISTS idx_note_tags_tag ON note_tags(tag_id);

CREATE TABLE IF NOT EXISTS smart_folders (
    id         TEXT PRIMARY KEY NOT NULL,
    name       TEXT NOT NULL,
    rules_json TEXT NOT NULL,
    sort_order INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS attachments (
    id           TEXT PRIMARY KEY NOT NULL,
    note_id      TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    sha256       TEXT NOT NULL,
    filename     TEXT NOT NULL,
    mime_type    TEXT NOT NULL,
    byte_size    INTEGER NOT NULL,
    width        INTEGER,
    height       INTEGER,
    is_encrypted INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_attachments_note ON attachments(note_id);
CREATE INDEX IF NOT EXISTS idx_attachments_sha256 ON attachments(sha256);

CREATE TABLE IF NOT EXISTS note_snapshots (
    id                TEXT PRIMARY KEY NOT NULL,
    note_id           TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    content_json      TEXT,
    encrypted_payload BLOB,
    is_locked         INTEGER NOT NULL DEFAULT 0,
    reason            TEXT NOT NULL DEFAULT 'autosave',
    created_at        TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_snapshots_note_created ON note_snapshots(note_id, created_at DESC);

CREATE TABLE IF NOT EXISTS vault_meta (
    id                  INTEGER PRIMARY KEY CHECK (id = 1),
    kdf_salt            BLOB NOT NULL,
    kdf_m_cost          INTEGER NOT NULL,
    kdf_t_cost          INTEGER NOT NULL,
    kdf_p_cost          INTEGER NOT NULL,
    wrapped_master_key  BLOB NOT NULL,
    master_key_nonce    BLOB NOT NULL,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

-- FTS5 index stores pre-folded Unicode/Turkish-safe text produced by folio_core::fold_for_search.
-- Locked notes MUST NEVER store body_folded or tags_folded here.
CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
    note_id UNINDEXED,
    title_folded,
    body_folded,
    tags_folded,
    tokenize = 'unicode61 remove_diacritics 0'
);
";

/// Applies all pending versioned SQLite migrations atomically.
pub fn run_migrations(conn: &mut Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version    INTEGER PRIMARY KEY NOT NULL,
            applied_at TEXT NOT NULL
        );",
    )?;

    let current_version: i64 = conn
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get::<_, Option<i64>>(0)
        })
        .optional()?
        .flatten()
        .unwrap_or(0);

    if current_version < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_1_SQL)?;
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true);
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
            [now],
        )?;
        tx.commit()?;
    }

    Ok(())
}
