use std::collections::HashMap;
use std::str::FromStr;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use folio_core::{
    CollectionFilter, Document, Folder, FolderId, FolderTreeItem, Note, NoteId, NoteSummary,
    SidebarCounts, SortOrder, build_fts5_query, fold_for_search,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params, params_from_iter};
use tracing::warn;

use crate::error::StorageError;
use crate::paths::StoragePaths;
use crate::schema::run_migrations;
use crate::tags_repo::{cleanup_orphan_tags, clear_note_tags, sync_note_tags};

/// Soft-deleted notes are retained in Recently Deleted for 30 days before auto-purge.
pub const SOFT_DELETE_RETENTION_DAYS: i64 = 30;

/// Primary SQLite + FTS5 persistence repository for Folio.
pub struct NoteRepository {
    pub(crate) conn: Connection,
    pub(crate) paths: StoragePaths,
}

impl NoteRepository {
    /// Opens or initializes the Folio SQLite database under `paths`, applies migrations,
    /// enforces `0700`/`0600` file permissions, and purges soft-deleted notes older than 30 days.
    pub fn open(paths: StoragePaths) -> Result<Self, StorageError> {
        paths.ensure_directories()?;

        let mut conn = Connection::open(&paths.db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             PRAGMA secure_delete = ON;
             PRAGMA busy_timeout = 5000;",
        )?;

        run_migrations(&mut conn)?;
        paths.enforce_db_permissions()?;

        let mut repo = Self { conn, paths };
        let _ = repo.purge_expired_deleted_notes(Utc::now())?;
        repo.backfill_tags_if_needed()?;
        repo.paths.enforce_db_permissions()?;
        Ok(repo)
    }

    pub fn paths(&self) -> &StoragePaths {
        &self.paths
    }

    /// Truncates the SQLite WAL file back into the main database file so cleared plaintext
    /// (e.g., when transitioning a note to locked state) does not linger inside `folio.db-wal`.
    pub fn scrub_wal_truncate(&self) -> Result<(), StorageError> {
        let (busy, _log_frames, _checkpointed): (i64, i64, i64) = self.conn.query_row(
            "PRAGMA wal_checkpoint(TRUNCATE)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if busy != 0 {
            warn!("SQLite wal_checkpoint(TRUNCATE) reported busy={busy}");
        }
        self.paths.enforce_db_permissions()?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Folders
    // -------------------------------------------------------------------------

    pub fn create_folder(
        &mut self,
        name: &str,
        parent_id: Option<FolderId>,
    ) -> Result<Folder, StorageError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(StorageError::Core(folio_core::CoreError::EmptyName));
        }

        if let Some(pid) = parent_id {
            let parent_exists: bool = self
                .conn
                .query_row(
                    "SELECT 1 FROM folders WHERE id = ?1 AND deleted_at IS NULL",
                    [pid.to_string()],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if !parent_exists {
                return Err(StorageError::NotFound(format!("parent folder {pid}")));
            }
        }

        let now = Utc::now();
        let now_str = format_ts(now);
        let id = FolderId::new();
        let next_order: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM folders WHERE deleted_at IS NULL",
            [],
            |row| row.get(0),
        )?;

        self.conn.execute(
            "INSERT INTO folders (id, parent_id, name, sort_order, created_at, updated_at, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL)",
            params![
                id.to_string(),
                parent_id.map(|p| p.to_string()),
                trimmed,
                next_order,
                now_str
            ],
        )?;

        Ok(Folder {
            id,
            parent_id,
            name: trimmed.to_string(),
            sort_order: next_order,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        })
    }

    pub fn rename_folder(&mut self, id: FolderId, new_name: &str) -> Result<Folder, StorageError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(StorageError::Core(folio_core::CoreError::EmptyName));
        }

        let now = Utc::now();
        let updated = self.conn.execute(
            "UPDATE folders SET name = ?1, updated_at = ?2 WHERE id = ?3 AND deleted_at IS NULL",
            params![trimmed, format_ts(now), id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(format!("folder {id}")));
        }

        self.get_folder(id)?
            .ok_or_else(|| StorageError::NotFound(format!("folder {id}")))
    }

    pub fn get_folder(&self, id: FolderId) -> Result<Option<Folder>, StorageError> {
        self.conn
            .query_row(
                "SELECT id, parent_id, name, sort_order, created_at, updated_at, deleted_at
                 FROM folders WHERE id = ?1 AND deleted_at IS NULL",
                [id.to_string()],
                row_to_folder,
            )
            .optional()
            .map_err(StorageError::from)
    }

    /// Moves a folder under `new_parent_id` (`None` for top-level), rejecting cycles.
    pub fn move_folder(
        &mut self,
        id: FolderId,
        new_parent_id: Option<FolderId>,
    ) -> Result<(), StorageError> {
        if new_parent_id == Some(id) {
            return Err(StorageError::InvalidOperation(
                "cannot move a folder into itself".to_string(),
            ));
        }

        let tx = self.conn.transaction()?;
        let exists: bool = tx
            .query_row(
                "SELECT 1 FROM folders WHERE id = ?1 AND deleted_at IS NULL",
                [id.to_string()],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if !exists {
            return Err(StorageError::NotFound(format!("folder {id}")));
        }

        if let Some(target_parent) = new_parent_id {
            let parent_exists: bool = tx
                .query_row(
                    "SELECT 1 FROM folders WHERE id = ?1 AND deleted_at IS NULL",
                    [target_parent.to_string()],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if !parent_exists {
                return Err(StorageError::NotFound(format!("parent folder {target_parent}")));
            }

            let is_descendant: bool = tx
                .query_row(
                    "WITH RECURSIVE descendants(fid) AS (
                        SELECT id FROM folders WHERE parent_id = ?1 AND deleted_at IS NULL
                        UNION ALL
                        SELECT f.id FROM folders f
                        INNER JOIN descendants d ON f.parent_id = d.fid
                        WHERE f.deleted_at IS NULL
                    )
                    SELECT 1 FROM descendants WHERE fid = ?2 LIMIT 1",
                    params![id.to_string(), target_parent.to_string()],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if is_descendant {
                return Err(StorageError::InvalidOperation(
                    "cannot move a folder into one of its own subfolders".to_string(),
                ));
            }
        }

        tx.execute(
            "UPDATE folders SET parent_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![
                new_parent_id.map(|p| p.to_string()),
                format_ts(Utc::now()),
                id.to_string()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Deletes a folder and its descendant subfolders, moving all active notes inside them
    /// safely to Recently Deleted (never silently destroying note data).
    pub fn delete_folder(&mut self, id: FolderId) -> Result<usize, StorageError> {
        let tx = self.conn.transaction()?;
        let now_str = format_ts(Utc::now());

        let subtree_ids: Vec<String> = {
            let mut stmt = tx.prepare(
                "WITH RECURSIVE subtree(fid) AS (
                    SELECT id FROM folders WHERE id = ?1 AND deleted_at IS NULL
                    UNION ALL
                    SELECT f.id FROM folders f
                    INNER JOIN subtree s ON f.parent_id = s.fid
                    WHERE f.deleted_at IS NULL
                )
                SELECT fid FROM subtree",
            )?;
            let rows = stmt.query_map([id.to_string()], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        if subtree_ids.is_empty() {
            return Err(StorageError::NotFound(format!("folder {id}")));
        }

        let placeholders = vec!["?"; subtree_ids.len()].join(", ");

        // Soft-delete all active notes within this folder subtree and detach folder_id.
        let mut soft_delete_params: Vec<rusqlite::types::Value> = Vec::with_capacity(subtree_ids.len() + 1);
        soft_delete_params.push(rusqlite::types::Value::Text(now_str.clone()));
        for fid in &subtree_ids {
            soft_delete_params.push(rusqlite::types::Value::Text(fid.clone()));
        }
        let notes_sql = format!(
            "UPDATE notes
             SET deleted_at = ?1, is_pinned = 0, folder_id = NULL, updated_at = ?1
             WHERE deleted_at IS NULL AND folder_id IN ({placeholders})"
        );
        let clear_tags_sql = format!(
            "DELETE FROM note_tags
             WHERE note_id IN (SELECT id FROM notes WHERE deleted_at IS NULL AND folder_id IN ({placeholders}))"
        );
        let clear_fts_tags_sql = format!(
            "UPDATE notes_fts SET tags_folded = ''
             WHERE note_id IN (SELECT id FROM notes WHERE deleted_at IS NULL AND folder_id IN ({placeholders}))"
        );
        tx.execute(
            &clear_tags_sql,
            params_from_iter(subtree_ids.iter().cloned()),
        )?;
        tx.execute(
            &clear_fts_tags_sql,
            params_from_iter(subtree_ids.iter().cloned()),
        )?;
        cleanup_orphan_tags(&tx)?;

        let moved_notes = tx.execute(&notes_sql, params_from_iter(soft_delete_params))?;

        // Detach any already soft-deleted notes referencing deleted folders.
        let detach_sql = format!(
            "UPDATE notes SET folder_id = NULL WHERE folder_id IN ({placeholders})"
        );
        tx.execute(
            &detach_sql,
            params_from_iter(subtree_ids.iter().cloned()),
        )?;

        // Delete the root folder (ON DELETE CASCADE cleans child folders).
        tx.execute("DELETE FROM folders WHERE id = ?1", [id.to_string()])?;

        tx.commit()?;
        Ok(moved_notes)
    }

    /// Lists all active folders in hierarchical depth-first order with direct note counts.
    pub fn list_folder_tree(&self) -> Result<Vec<FolderTreeItem>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT
                f.id, f.parent_id, f.name, f.sort_order, f.created_at, f.updated_at, f.deleted_at,
                (SELECT COUNT(*) FROM notes n WHERE n.folder_id = f.id AND n.deleted_at IS NULL) AS note_count
             FROM folders f
             WHERE f.deleted_at IS NULL
             ORDER BY f.sort_order ASC, f.name COLLATE NOCASE ASC",
        )?;

        let rows = stmt.query_map([], |row| {
            let folder = row_to_folder(row)?;
            let count: i64 = row.get(7)?;
            Ok((folder, count.max(0) as usize))
        })?;

        let mut all_folders: Vec<(Folder, usize)> = Vec::new();
        let mut children_map: HashMap<Option<FolderId>, Vec<usize>> = HashMap::new();
        let mut existing_ids: HashMap<FolderId, usize> = HashMap::new();

        for item in rows {
            let (folder, count) = item?;
            let idx = all_folders.len();
            existing_ids.insert(folder.id, idx);
            all_folders.push((folder, count));
        }

        for (idx, (folder, _)) in all_folders.iter().enumerate() {
            let parent = folder.parent_id.filter(|pid| existing_ids.contains_key(pid));
            children_map.entry(parent).or_default().push(idx);
        }

        let mut result = Vec::with_capacity(all_folders.len());
        append_folder_subtree(&all_folders, &children_map, None, 0, &mut result);
        Ok(result)
    }

    // -------------------------------------------------------------------------
    // Notes CRUD, Soft Delete & Search
    // -------------------------------------------------------------------------

    pub fn create_note(
        &mut self,
        folder_id: Option<FolderId>,
        doc: Option<Document>,
    ) -> Result<Note, StorageError> {
        let mut document = doc.unwrap_or_default();
        document.normalize();
        let meta = document.extract_metadata();
        let content_json = document.to_json()?;

        let tx = self.conn.transaction()?;
        if let Some(fid) = folder_id {
            let folder_exists: bool = tx
                .query_row(
                    "SELECT 1 FROM folders WHERE id = ?1 AND deleted_at IS NULL",
                    [fid.to_string()],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if !folder_exists {
                return Err(StorageError::NotFound(format!("folder {fid}")));
            }
        }

        let id = NoteId::new();
        let now = Utc::now();
        let now_str = format_ts(now);

        tx.execute(
            "INSERT INTO notes (
                id, folder_id, title, snippet, content_json, encrypted_payload,
                is_locked, is_pinned, has_checklist, has_attachments,
                word_count, char_count, created_at, updated_at, deleted_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, NULL,
                0, 0, ?6, ?7,
                ?8, ?9, ?10, ?10, NULL
             )",
            params![
                id.to_string(),
                folder_id.map(|f| f.to_string()),
                meta.title,
                meta.snippet,
                content_json,
                i64::from(meta.has_checklist),
                i64::from(meta.has_attachments),
                meta.word_count as i64,
                meta.char_count as i64,
                now_str,
            ],
        )?;

        let tags_text = sync_note_tags(&tx, id, &document, false)?;
        sync_note_fts(&tx, id, &meta.title, &meta.body_plain_text, &tags_text, false)?;
        tx.commit()?;

        Ok(Note {
            id,
            folder_id,
            title: meta.title,
            snippet: meta.snippet,
            document: Some(document),
            is_locked: false,
            is_pinned: false,
            has_checklist: meta.has_checklist,
            has_attachments: meta.has_attachments,
            word_count: meta.word_count,
            char_count: meta.char_count,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        })
    }

    pub fn get_note(&self, id: NoteId) -> Result<Option<Note>, StorageError> {
        self.conn
            .query_row(
                "SELECT
                    id, folder_id, title, snippet, content_json,
                    is_locked, is_pinned, has_checklist, has_attachments,
                    word_count, char_count, created_at, updated_at, deleted_at
                 FROM notes WHERE id = ?1",
                [id.to_string()],
                row_to_note,
            )
            .optional()?
            .transpose()
    }

    /// Persists an updated structured [`Document`] and atomically updates the FTS5 index.
    ///
    /// Leaves `updated_at` untouched if the serialized document JSON is byte-identical.
    pub fn save_note_document(&mut self, id: NoteId, doc: &Document) -> Result<Note, StorageError> {
        let mut normalized = doc.clone();
        normalized.normalize();
        let content_json = normalized.to_json()?;
        let meta = normalized.extract_metadata();

        let tx = self.conn.transaction()?;
        let existing: Option<(Option<String>, i64, Option<String>)> = tx
            .query_row(
                "SELECT content_json, is_locked, deleted_at FROM notes WHERE id = ?1",
                [id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        let Some((prev_json, is_locked_i, deleted_at)) = existing else {
            return Err(StorageError::NotFound(format!("note {id}")));
        };

        if deleted_at.is_some() {
            return Err(StorageError::InvalidOperation(
                "cannot edit a note in Recently Deleted; restore it first".to_string(),
            ));
        }
        if is_locked_i != 0 {
            return Err(StorageError::InvalidOperation(
                "cannot save plaintext document to a locked note".to_string(),
            ));
        }

        if prev_json.as_deref() != Some(content_json.as_str()) {
            let now_str = format_ts(Utc::now());
            tx.execute(
                "UPDATE notes
                 SET title = ?1,
                     snippet = ?2,
                     content_json = ?3,
                     has_checklist = ?4,
                     has_attachments = ?5,
                     word_count = ?6,
                     char_count = ?7,
                     updated_at = ?8
                 WHERE id = ?9",
                params![
                    meta.title,
                    meta.snippet,
                    content_json,
                    i64::from(meta.has_checklist),
                    i64::from(meta.has_attachments),
                    meta.word_count as i64,
                    meta.char_count as i64,
                    now_str,
                    id.to_string(),
                ],
            )?;

            let tags_text = sync_note_tags(&tx, id, &normalized, false)?;
            sync_note_fts(&tx, id, &meta.title, &meta.body_plain_text, &tags_text, false)?;
        }

        tx.commit()?;

        self.get_note(id)?
            .ok_or_else(|| StorageError::NotFound(format!("note {id}")))
    }

    pub fn set_note_pinned(&mut self, id: NoteId, pinned: bool) -> Result<(), StorageError> {
        let updated = self.conn.execute(
            "UPDATE notes SET is_pinned = ?1 WHERE id = ?2 AND deleted_at IS NULL",
            params![i64::from(pinned), id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(format!("active note {id}")));
        }
        Ok(())
    }

    pub fn move_note_to_folder(
        &mut self,
        id: NoteId,
        folder_id: Option<FolderId>,
    ) -> Result<(), StorageError> {
        let tx = self.conn.transaction()?;
        if let Some(fid) = folder_id {
            let folder_exists: bool = tx
                .query_row(
                    "SELECT 1 FROM folders WHERE id = ?1 AND deleted_at IS NULL",
                    [fid.to_string()],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if !folder_exists {
                return Err(StorageError::NotFound(format!("folder {fid}")));
            }
        }

        let updated = tx.execute(
            "UPDATE notes SET folder_id = ?1 WHERE id = ?2 AND deleted_at IS NULL",
            params![folder_id.map(|f| f.to_string()), id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(format!("active note {id}")));
        }
        tx.commit()?;
        Ok(())
    }

    /// Soft-deletes a note into Recently Deleted (unpinned, retained for 30 days).
    pub fn soft_delete_note(&mut self, id: NoteId) -> Result<(), StorageError> {
        let now_str = format_ts(Utc::now());
        let id_str = id.to_string();
        let tx = self.conn.transaction()?;
        let updated = tx.execute(
            "UPDATE notes SET deleted_at = ?1, is_pinned = 0 WHERE id = ?2 AND deleted_at IS NULL",
            params![now_str, id_str],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(format!("active note {id}")));
        }
        clear_note_tags(&tx, id)?;
        tx.execute(
            "UPDATE notes_fts SET tags_folded = '' WHERE note_id = ?1",
            [&id_str],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Restores a soft-deleted note back to its folder (or All Notes if its folder was removed).
    pub fn restore_note(&mut self, id: NoteId) -> Result<(), StorageError> {
        let id_str = id.to_string();
        let tx = self.conn.transaction()?;
        let existing: Option<(Option<String>, Option<String>, i64)> = tx
            .query_row(
                "SELECT folder_id, content_json, is_locked
                 FROM notes
                 WHERE id = ?1 AND deleted_at IS NOT NULL",
                [&id_str],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        let Some((prev_folder, content_json, is_locked)) = existing else {
            return Err(StorageError::NotFound(format!("deleted note {id}")));
        };

        let valid_folder = match prev_folder {
            Some(fid) => {
                let exists: bool = tx
                    .query_row(
                        "SELECT 1 FROM folders WHERE id = ?1 AND deleted_at IS NULL",
                        [&fid],
                        |_| Ok(true),
                    )
                    .optional()?
                    .unwrap_or(false);
                if exists { Some(fid) } else { None }
            }
            None => None,
        };

        tx.execute(
            "UPDATE notes SET deleted_at = NULL, folder_id = ?1 WHERE id = ?2",
            params![valid_folder, id_str],
        )?;

        if is_locked == 0
            && let Some(json) = content_json
            && let Ok(doc) = Document::from_json(&json)
        {
            let meta = doc.extract_metadata();
            let tags_text = sync_note_tags(&tx, id, &doc, false)?;
            sync_note_fts(&tx, id, &meta.title, &meta.body_plain_text, &tags_text, false)?;
        }

        tx.commit()?;
        Ok(())
    }

    /// Permanently removes a note and its FTS5 index entry.
    pub fn permanently_delete_note(&mut self, id: NoteId) -> Result<(), StorageError> {
        let tx = self.conn.transaction()?;
        let id_str = id.to_string();
        tx.execute("DELETE FROM notes_fts WHERE note_id = ?1", [&id_str])?;
        let deleted = tx.execute("DELETE FROM notes WHERE id = ?1", [&id_str])?;
        if deleted == 0 {
            return Err(StorageError::NotFound(format!("note {id}")));
        }
        cleanup_orphan_tags(&tx)?;
        tx.commit()?;
        let _ = self.gc_unreferenced_blobs()?;
        Ok(())
    }

    /// Permanently removes all notes currently in Recently Deleted.
    pub fn empty_recently_deleted(&mut self) -> Result<usize, StorageError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM notes_fts
             WHERE note_id IN (SELECT id FROM notes WHERE deleted_at IS NOT NULL)",
            [],
        )?;
        let count = tx.execute("DELETE FROM notes WHERE deleted_at IS NOT NULL", [])?;
        cleanup_orphan_tags(&tx)?;
        tx.commit()?;
        let _ = self.gc_unreferenced_blobs()?;
        Ok(count)
    }

    /// Permanently purges soft-deleted notes whose `deleted_at` is at least 30 days before `now`.
    pub fn purge_expired_deleted_notes(&self, now: DateTime<Utc>) -> Result<usize, StorageError> {
        let cutoff = format_ts(now - Duration::days(SOFT_DELETE_RETENTION_DAYS));
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM notes_fts
             WHERE note_id IN (
                 SELECT id FROM notes WHERE deleted_at IS NOT NULL AND deleted_at <= ?1
             )",
            [&cutoff],
        )?;
        let deleted = tx.execute(
            "DELETE FROM notes WHERE deleted_at IS NOT NULL AND deleted_at <= ?1",
            [&cutoff],
        )?;
        cleanup_orphan_tags(&tx)?;
        tx.commit()?;
        let _ = self.gc_unreferenced_blobs()?;
        Ok(deleted)
    }

    pub fn sidebar_counts(&self) -> Result<SidebarCounts, StorageError> {
        let (all_notes, pinned, recently_deleted): (i64, i64, i64) = self.conn.query_row(
            "SELECT
                COALESCE(SUM(CASE WHEN deleted_at IS NULL THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN deleted_at IS NULL AND is_pinned = 1 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN deleted_at IS NOT NULL THEN 1 ELSE 0 END), 0)
             FROM notes",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;

        Ok(SidebarCounts {
            all_notes: all_notes.max(0) as usize,
            pinned: pinned.max(0) as usize,
            recently_deleted: recently_deleted.max(0) as usize,
        })
    }

    /// Lists notes matching `filter`, ordered by `sort_order`, optionally filtered & ranked via FTS5.
    pub fn list_notes(
        &self,
        filter: &CollectionFilter,
        sort_order: SortOrder,
        search_query: &str,
    ) -> Result<Vec<NoteSummary>, StorageError> {
        let fts_query = build_fts5_query(search_query);

        let mut where_clauses: Vec<String> = Vec::new();
        let mut bound_params: Vec<rusqlite::types::Value> = Vec::new();

        match filter {
            CollectionFilter::AllNotes => {
                where_clauses.push("n.deleted_at IS NULL".to_string());
            }
            CollectionFilter::Pinned => {
                where_clauses.push("n.deleted_at IS NULL".to_string());
                where_clauses.push("n.is_pinned = 1".to_string());
            }
            CollectionFilter::RecentlyDeleted => {
                where_clauses.push("n.deleted_at IS NOT NULL".to_string());
            }
            CollectionFilter::Folder(fid) => {
                where_clauses.push("n.deleted_at IS NULL".to_string());
                where_clauses.push("n.folder_id = ?".to_string());
                bound_params.push(rusqlite::types::Value::Text(fid.to_string()));
            }
            CollectionFilter::SmartFolder(sfid) => {
                where_clauses.push("n.deleted_at IS NULL".to_string());
                if let Some(sf) = self.get_smart_folder(*sfid)? {
                    let pred = crate::smart_folders_repo::compile_smart_folder_where(
                        &self.conn,
                        &sf.rules,
                        Utc::now(),
                        &mut bound_params,
                    )?;
                    where_clauses.push(pred);
                } else {
                    where_clauses.push("0 = 1".to_string());
                }
            }
            CollectionFilter::Tag(tag_norm) => {
                where_clauses.push("n.deleted_at IS NULL".to_string());
                where_clauses.push("n.is_locked = 0".to_string());
                where_clauses.push(
                    "EXISTS (
                        SELECT 1 FROM note_tags nt
                        INNER JOIN tags t ON t.id = nt.tag_id
                        WHERE nt.note_id = n.id AND t.name_norm = ?
                    )"
                    .to_string(),
                );
                bound_params.push(rusqlite::types::Value::Text(tag_norm.clone()));
            }
        }

        let in_deleted = matches!(filter, CollectionFilter::RecentlyDeleted);

        let sql = if let Some(ref fts) = fts_query {
            where_clauses.push("notes_fts MATCH ?".to_string());
            bound_params.push(rusqlite::types::Value::Text(fts.clone()));
            let where_sql = where_clauses.join(" AND ");
            let pin_order = if in_deleted { "" } else { "n.is_pinned DESC, " };
            format!(
                "SELECT
                    n.id, n.folder_id, f.name, n.title, n.snippet,
                    n.is_locked, n.is_pinned, n.has_checklist, n.has_attachments,
                    n.word_count, n.char_count, n.created_at, n.updated_at, n.deleted_at
                 FROM notes n
                 INNER JOIN notes_fts ON notes_fts.note_id = n.id
                 LEFT JOIN folders f ON f.id = n.folder_id AND f.deleted_at IS NULL
                 WHERE {where_sql}
                 ORDER BY {pin_order} bm25(notes_fts, 0.0, 5.0, 1.0, 2.0) ASC, n.updated_at DESC"
            )
        } else {
            let where_sql = where_clauses.join(" AND ");
            let order_sql = if in_deleted {
                "n.deleted_at DESC, n.updated_at DESC"
            } else {
                match sort_order {
                    SortOrder::DateEdited => "n.is_pinned DESC, n.updated_at DESC",
                    SortOrder::DateCreated => "n.is_pinned DESC, n.created_at DESC",
                    SortOrder::Title => "n.is_pinned DESC, n.title COLLATE NOCASE ASC, n.updated_at DESC",
                }
            };
            format!(
                "SELECT
                    n.id, n.folder_id, f.name, n.title, n.snippet,
                    n.is_locked, n.is_pinned, n.has_checklist, n.has_attachments,
                    n.word_count, n.char_count, n.created_at, n.updated_at, n.deleted_at
                 FROM notes n
                 LEFT JOIN folders f ON f.id = n.folder_id AND f.deleted_at IS NULL
                 WHERE {where_sql}
                 ORDER BY {order_sql}"
            )
        };

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bound_params), row_to_note_summary)?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    }
}

/// Atomically updates the FTS5 index row for `note_id`.
///
/// Locked notes NEVER have their body or tags written into `notes_fts`.
pub(crate) fn sync_note_fts(
    tx: &Transaction<'_>,
    note_id: NoteId,
    title: &str,
    body_plain_text: &str,
    tags_text: &str,
    is_locked: bool,
) -> Result<(), StorageError> {
    let id_str = note_id.to_string();
    tx.execute("DELETE FROM notes_fts WHERE note_id = ?1", [&id_str])?;

    let title_folded = fold_for_search(title);
    let body_folded = if is_locked {
        String::new()
    } else {
        fold_for_search(body_plain_text)
    };
    let tags_folded = if is_locked {
        String::new()
    } else {
        fold_for_search(tags_text)
    };

    tx.execute(
        "INSERT INTO notes_fts (note_id, title_folded, body_folded, tags_folded)
         VALUES (?1, ?2, ?3, ?4)",
        params![id_str, title_folded, body_folded, tags_folded],
    )?;
    Ok(())
}

fn append_folder_subtree(
    all_folders: &[(Folder, usize)],
    children_map: &HashMap<Option<FolderId>, Vec<usize>>,
    parent: Option<FolderId>,
    depth: usize,
    out: &mut Vec<FolderTreeItem>,
) {
    if depth > 32 {
        return;
    }
    let Some(indices) = children_map.get(&parent) else {
        return;
    };
    for &idx in indices {
        let (folder, count) = &all_folders[idx];
        let has_children = children_map
            .get(&Some(folder.id))
            .is_some_and(|kids| !kids.is_empty());
        out.push(FolderTreeItem {
            folder: folder.clone(),
            depth,
            note_count: *count,
            has_children,
        });
        append_folder_subtree(all_folders, children_map, Some(folder.id), depth + 1, out);
    }
}

fn format_ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn parse_ts(raw: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })
}

fn parse_opt_ts(raw: Option<&str>) -> rusqlite::Result<Option<DateTime<Utc>>> {
    raw.map(parse_ts).transpose()
}

fn parse_folder_id(raw: &str) -> rusqlite::Result<FolderId> {
    FolderId::from_str(raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn parse_note_id(raw: &str) -> rusqlite::Result<NoteId> {
    NoteId::from_str(raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn row_to_folder(row: &Row<'_>) -> rusqlite::Result<Folder> {
    let id_str: String = row.get(0)?;
    let parent_str: Option<String> = row.get(1)?;
    let created_str: String = row.get(4)?;
    let updated_str: String = row.get(5)?;
    let deleted_str: Option<String> = row.get(6)?;

    Ok(Folder {
        id: parse_folder_id(&id_str)?,
        parent_id: parent_str.as_deref().map(parse_folder_id).transpose()?,
        name: row.get(2)?,
        sort_order: row.get(3)?,
        created_at: parse_ts(&created_str)?,
        updated_at: parse_ts(&updated_str)?,
        deleted_at: parse_opt_ts(deleted_str.as_deref())?,
    })
}

fn row_to_note_summary(row: &Row<'_>) -> rusqlite::Result<NoteSummary> {
    let id_str: String = row.get(0)?;
    let folder_str: Option<String> = row.get(1)?;
    let is_locked: i64 = row.get(5)?;
    let is_pinned: i64 = row.get(6)?;
    let has_checklist: i64 = row.get(7)?;
    let has_attachments: i64 = row.get(8)?;
    let word_count: i64 = row.get(9)?;
    let char_count: i64 = row.get(10)?;
    let created_str: String = row.get(11)?;
    let updated_str: String = row.get(12)?;
    let deleted_str: Option<String> = row.get(13)?;

    Ok(NoteSummary {
        id: parse_note_id(&id_str)?,
        folder_id: folder_str.as_deref().map(parse_folder_id).transpose()?,
        folder_name: row.get(2)?,
        title: row.get(3)?,
        snippet: row.get(4)?,
        is_locked: is_locked != 0,
        is_pinned: is_pinned != 0,
        has_checklist: has_checklist != 0,
        has_attachments: has_attachments != 0,
        word_count: word_count.max(0) as usize,
        char_count: char_count.max(0) as usize,
        created_at: parse_ts(&created_str)?,
        updated_at: parse_ts(&updated_str)?,
        deleted_at: parse_opt_ts(deleted_str.as_deref())?,
    })
}

fn row_to_note(row: &Row<'_>) -> rusqlite::Result<Result<Note, StorageError>> {
    let id_str: String = row.get(0)?;
    let folder_str: Option<String> = row.get(1)?;
    let title: String = row.get(2)?;
    let snippet: String = row.get(3)?;
    let content_json: Option<String> = row.get(4)?;
    let is_locked: i64 = row.get(5)?;
    let is_pinned: i64 = row.get(6)?;
    let has_checklist: i64 = row.get(7)?;
    let has_attachments: i64 = row.get(8)?;
    let word_count: i64 = row.get(9)?;
    let char_count: i64 = row.get(10)?;
    let created_str: String = row.get(11)?;
    let updated_str: String = row.get(12)?;
    let deleted_str: Option<String> = row.get(13)?;

    let id = parse_note_id(&id_str)?;
    let folder_id = folder_str.as_deref().map(parse_folder_id).transpose()?;
    let created_at = parse_ts(&created_str)?;
    let updated_at = parse_ts(&updated_str)?;
    let deleted_at = parse_opt_ts(deleted_str.as_deref())?;

    let document = match content_json {
        Some(json) if is_locked == 0 => match Document::from_json(&json) {
            Ok(doc) => Some(doc),
            Err(err) => return Ok(Err(StorageError::Core(err))),
        },
        _ => None,
    };

    Ok(Ok(Note {
        id,
        folder_id,
        title,
        snippet,
        document,
        is_locked: is_locked != 0,
        is_pinned: is_pinned != 0,
        has_checklist: has_checklist != 0,
        has_attachments: has_attachments != 0,
        word_count: word_count.max(0) as usize,
        char_count: char_count.max(0) as usize,
        created_at,
        updated_at,
        deleted_at,
    }))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn test_repo() -> (TempDir, NoteRepository) {
        let tmp = TempDir::new().unwrap();
        let paths = StoragePaths::from_root(tmp.path());
        let repo = NoteRepository::open(paths).unwrap();
        (tmp, repo)
    }

    #[test]
    fn enforces_restrictive_directory_and_database_permissions() {
        let (_tmp, repo) = test_repo();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let data_mode = fs::metadata(&repo.paths().data_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let db_mode = fs::metadata(&repo.paths().db_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(data_mode, 0o700);
            assert_eq!(db_mode, 0o600);
        }
    }

    #[test]
    fn folder_nesting_cycle_rejection_and_safe_delete() {
        let (_tmp, mut repo) = test_repo();

        let work = repo.create_folder("Work", None).unwrap();
        let rust = repo.create_folder("Rust", Some(work.id)).unwrap();
        let slint = repo.create_folder("Slint", Some(rust.id)).unwrap();

        // Moving parent into descendant must fail.
        assert!(repo.move_folder(work.id, Some(slint.id)).is_err());

        let doc = Document::from_title_and_plain_body("UI Architecture", "3-pane native app");
        let note = repo.create_note(Some(slint.id), Some(doc)).unwrap();

        let tree = repo.list_folder_tree().unwrap();
        assert_eq!(tree.len(), 3);
        assert_eq!(tree[0].folder.name, "Work");
        assert_eq!(tree[0].depth, 0);
        assert!(tree[0].has_children);
        assert_eq!(tree[1].folder.name, "Rust");
        assert_eq!(tree[1].depth, 1);
        assert_eq!(tree[2].folder.name, "Slint");
        assert_eq!(tree[2].depth, 2);
        assert_eq!(tree[2].note_count, 1);

        // Deleting Work moves descendant note safely to Recently Deleted.
        let moved = repo.delete_folder(work.id).unwrap();
        assert_eq!(moved, 1);
        assert_eq!(repo.list_folder_tree().unwrap().len(), 0);

        let deleted_note = repo.get_note(note.id).unwrap().unwrap();
        assert!(deleted_note.deleted_at.is_some());
        assert!(deleted_note.folder_id.is_none());

        // Restoring returns note to All Notes even though its old folder is gone.
        repo.restore_note(note.id).unwrap();
        let restored = repo.get_note(note.id).unwrap().unwrap();
        assert!(restored.deleted_at.is_none());
        assert!(restored.folder_id.is_none());
    }

    #[test]
    fn note_crud_soft_delete_and_30_day_auto_purge() {
        let (_tmp, mut repo) = test_repo();

        let doc = Document::from_title_and_plain_body("Draft", "Initial content");
        let note = repo.create_note(None, Some(doc)).unwrap();
        assert_eq!(note.title, "Draft");
        assert_eq!(note.snippet, "Initial content");

        let updated_doc = Document::from_title_and_plain_body("Final Plan", "Ready for launch");
        let saved = repo.save_note_document(note.id, &updated_doc).unwrap();
        assert_eq!(saved.title, "Final Plan");
        assert_eq!(saved.snippet, "Ready for launch");

        repo.set_note_pinned(note.id, true).unwrap();
        assert_eq!(repo.sidebar_counts().unwrap().pinned, 1);

        repo.soft_delete_note(note.id).unwrap();
        let counts = repo.sidebar_counts().unwrap();
        assert_eq!(counts.all_notes, 0);
        assert_eq!(counts.pinned, 0);
        assert_eq!(counts.recently_deleted, 1);

        // Editing a soft-deleted note must be rejected until restored.
        assert!(repo.save_note_document(note.id, &updated_doc).is_err());

        // Still retained at day 29.
        let purged_early = repo
            .purge_expired_deleted_notes(Utc::now() + Duration::days(29))
            .unwrap();
        assert_eq!(purged_early, 0);

        // Purged after 30 days.
        let purged = repo
            .purge_expired_deleted_notes(Utc::now() + Duration::days(31))
            .unwrap();
        assert_eq!(purged, 1);
        assert!(repo.get_note(note.id).unwrap().is_none());
    }

    #[test]
    fn fts5_search_handles_turkish_casing_prefix_ranking_and_special_chars() {
        let (_tmp, mut repo) = test_repo();

        let n1 = repo
            .create_note(
                None,
                Some(Document::from_title_and_plain_body(
                    "İstanbul Notları",
                    "Işık hızında çalışan yerli not uygulaması",
                )),
            )
            .unwrap();

        let n2 = repo
            .create_note(
                None,
                Some(Document::from_title_and_plain_body(
                    "Shopping List",
                    "Coffee beans, olive oil, and İstanbul sourdough bread",
                )),
            )
            .unwrap();

        // Title match ("İstanbul Notları") ranks above body-only match ("Shopping List").
        let hits = repo
            .list_notes(&CollectionFilter::AllNotes, SortOrder::DateEdited, "istanbul")
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].id, n1.id);
        assert_eq!(hits[1].id, n2.id);

        // Turkish dotted/dotless I matching across "Işık", "ışık", "IŞIK", and "isik".
        for q in ["ışık", "Işık", "IŞIK", "isik", "hiz"] {
            let res = repo
                .list_notes(&CollectionFilter::AllNotes, SortOrder::DateEdited, q)
                .unwrap();
            assert_eq!(res.len(), 1, "expected match for query '{q}'");
            assert_eq!(res[0].id, n1.id);
        }

        // Adversarial FTS5 syntax characters never error.
        let weird = repo
            .list_notes(
                &CollectionFilter::AllNotes,
                SortOrder::DateEdited,
                r#"NOT OR "title:foo" *** ---"#,
            )
            .unwrap();
        assert_eq!(weird.len(), 0);
    }

    #[test]
    fn wal_truncate_scrubs_wal_file_cleanly() {
        let (_tmp, mut repo) = test_repo();
        let doc = Document::from_title_and_plain_body("Secret Candidate", "SUPER_SECRET_MARKER_12345");
        let note = repo.create_note(None, Some(doc)).unwrap();
        repo.permanently_delete_note(note.id).unwrap();
        repo.scrub_wal_truncate().unwrap();

        let mut wal_os = repo.paths().db_path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_path = std::path::PathBuf::from(wal_os);
        if wal_path.exists() {
            let wal_bytes = fs::read(&wal_path).unwrap();
            assert_eq!(wal_bytes.len(), 0, "WAL file should be truncated to 0 bytes");
        }
    }
}
