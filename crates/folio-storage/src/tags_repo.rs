use chrono::{SecondsFormat, Utc};
use folio_core::{Document, NoteId, TagInfo, extract_document_tags};
use rusqlite::{OptionalExtension, Transaction, params};

use crate::error::StorageError;
use crate::repository::{NoteRepository, sync_note_fts};

/// Synchronizes `tags` and `note_tags` atomically for `note_id` inside `tx`, cleans up
/// orphaned tags, and returns space-joined tag display names for `notes_fts.tags_folded`.
///
/// Locked notes NEVER persist plaintext tags in `tags`, `note_tags`, or `notes_fts`.
pub(crate) fn sync_note_tags(
    tx: &Transaction<'_>,
    note_id: NoteId,
    doc: &Document,
    is_locked: bool,
) -> Result<String, StorageError> {
    let id_str = note_id.to_string();
    tx.execute("DELETE FROM note_tags WHERE note_id = ?1", [&id_str])?;

    if is_locked {
        cleanup_orphan_tags(tx)?;
        return Ok(String::new());
    }

    let extracted = extract_document_tags(doc);
    let mut display_names = Vec::with_capacity(extracted.len());

    for tag in &extracted {
        tx.execute(
            "INSERT INTO tags (name_norm, display_name, search_key)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(name_norm) DO UPDATE SET search_key = excluded.search_key",
            params![tag.name_norm, tag.display_name, tag.search_key],
        )?;

        let tag_id: i64 = tx.query_row(
            "SELECT id FROM tags WHERE name_norm = ?1",
            [&tag.name_norm],
            |row| row.get(0),
        )?;

        tx.execute(
            "INSERT OR IGNORE INTO note_tags (note_id, tag_id) VALUES (?1, ?2)",
            params![id_str, tag_id],
        )?;

        display_names.push(tag.display_name.as_str());
    }

    cleanup_orphan_tags(tx)?;
    Ok(display_names.join(" "))
}

/// Removes all `note_tags` associations for `note_id` and prunes orphaned tags.
pub(crate) fn clear_note_tags(tx: &Transaction<'_>, note_id: NoteId) -> Result<(), StorageError> {
    tx.execute(
        "DELETE FROM note_tags WHERE note_id = ?1",
        [note_id.to_string()],
    )?;
    cleanup_orphan_tags(tx)?;
    Ok(())
}

/// Deletes any row in `tags` that is no longer referenced by any active, unlocked note.
pub(crate) fn cleanup_orphan_tags(tx: &Transaction<'_>) -> Result<(), StorageError> {
    tx.execute(
        "DELETE FROM tags
         WHERE NOT EXISTS (
             SELECT 1
             FROM note_tags nt
             INNER JOIN notes n ON n.id = nt.note_id
             WHERE nt.tag_id = tags.id
               AND n.deleted_at IS NULL
               AND n.is_locked = 0
         )",
        [],
    )?;
    Ok(())
}

impl NoteRepository {
    /// Lists all active tags (referenced by non-deleted unlocked notes) with live note counts.
    pub fn list_tags(&self) -> Result<Vec<TagInfo>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT t.name_norm, t.display_name, COUNT(nt.note_id) AS note_count
             FROM tags t
             INNER JOIN note_tags nt ON nt.tag_id = t.id
             INNER JOIN notes n ON n.id = nt.note_id
             WHERE n.deleted_at IS NULL AND n.is_locked = 0
             GROUP BY t.id
             HAVING note_count > 0
             ORDER BY note_count DESC, t.name_norm ASC",
        )?;

        let rows = stmt.query_map([], |row| {
            let count: i64 = row.get(2)?;
            Ok(TagInfo {
                name_norm: row.get(0)?,
                display_name: row.get(1)?,
                note_count: count.max(0) as usize,
            })
        })?;

        let mut tags = Vec::new();
        for row in rows {
            tags.push(row?);
        }
        Ok(tags)
    }

    /// Backfills `tags`, `note_tags`, and `notes_fts.tags_folded` once for existing unlocked notes.
    pub(crate) fn backfill_tags_if_needed(&mut self) -> Result<(), StorageError> {
        let has_v2: bool = self
            .conn
            .query_row(
                "SELECT 1 FROM schema_migrations WHERE version = 2",
                [],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if has_v2 {
            return Ok(());
        }

        let tx = self.conn.transaction()?;
        let pending: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, content_json
                 FROM notes
                 WHERE deleted_at IS NULL AND is_locked = 0 AND content_json IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        for (id_str, json) in pending {
            let Ok(note_id) = id_str.parse::<NoteId>() else {
                continue;
            };
            let Ok(doc) = Document::from_json(&json) else {
                continue;
            };
            let meta = doc.extract_metadata();
            let tags_text = sync_note_tags(&tx, note_id, &doc, false)?;
            sync_note_fts(
                &tx,
                note_id,
                &meta.title,
                &meta.body_plain_text,
                &tags_text,
                false,
            )?;
        }

        cleanup_orphan_tags(&tx)?;
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true);
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (2, ?1)",
            [now],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use folio_core::{CollectionFilter, Document, SortOrder};
    use tempfile::TempDir;

    use crate::{NoteRepository, StoragePaths};

    fn test_repo() -> (TempDir, NoteRepository) {
        let tmp = TempDir::new().unwrap();
        let paths = StoragePaths::from_root(tmp.path());
        let repo = NoteRepository::open(paths).unwrap();
        (tmp, repo)
    }

    #[test]
    fn syncs_tags_fts_soft_delete_restore_and_orphan_cleanup() {
        let (_tmp, mut repo) = test_repo();

        let doc1 = Document::from_title_and_plain_body(
            "İstanbul Gezisi",
            "Gözlem #İstanbul #ışık ve #rust",
        );
        let n1 = repo.create_note(None, Some(doc1)).unwrap();

        let doc2 = Document::from_title_and_plain_body(
            "Başka Not",
            "Sadece #rust etiketi",
        );
        let n2 = repo.create_note(None, Some(doc2)).unwrap();

        let tags = repo.list_tags().unwrap();
        assert_eq!(tags.len(), 3);
        assert_eq!(tags[0].name_norm, "rust");
        assert_eq!(tags[0].note_count, 2);

        // Turkish FTS search on tags_folded finds #ışık via "isik".
        let hits = repo
            .list_notes(&CollectionFilter::AllNotes, SortOrder::DateEdited, "isik")
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, n1.id);

        // Filtering by normalized tag returns matching notes only.
        let by_tag = repo
            .list_notes(
                &CollectionFilter::Tag("istanbul".to_string()),
                SortOrder::DateEdited,
                "",
            )
            .unwrap();
        assert_eq!(by_tag.len(), 1);
        assert_eq!(by_tag[0].id, n1.id);

        // Soft-deleting n1 removes #istanbul and #ışık as orphans and drops #rust count to 1.
        repo.soft_delete_note(n1.id).unwrap();
        let tags_after_delete = repo.list_tags().unwrap();
        assert_eq!(tags_after_delete.len(), 1);
        assert_eq!(tags_after_delete[0].name_norm, "rust");
        assert_eq!(tags_after_delete[0].note_count, 1);

        // Restoring n1 brings its tags and FTS tags_folded back atomically.
        repo.restore_note(n1.id).unwrap();
        let tags_after_restore = repo.list_tags().unwrap();
        assert_eq!(tags_after_restore.len(), 3);
        let restored_hits = repo
            .list_notes(&CollectionFilter::AllNotes, SortOrder::DateEdited, "isik")
            .unwrap();
        assert_eq!(restored_hits.len(), 1);
        assert_eq!(restored_hits[0].id, n1.id);

        // Updating n2 to remove #rust drops count to 1; updating n1 removes all orphans.
        repo.save_note_document(
            n2.id,
            &Document::from_title_and_plain_body("Başka Not", "Etiket yok"),
        )
        .unwrap();
        let tags_mid = repo.list_tags().unwrap();
        assert_eq!(tags_mid.iter().find(|t| t.name_norm == "rust").unwrap().note_count, 1);

        repo.permanently_delete_note(n1.id).unwrap();
        assert_eq!(repo.list_tags().unwrap(), []);
    }

    #[test]
    fn folder_delete_clears_tags_and_orphans() {
        let (_tmp, mut repo) = test_repo();
        let folder = repo.create_folder("Projeler", None).unwrap();
        let doc = Document::from_title_and_plain_body("Taslak", "Etiket #geçici");
        let note = repo.create_note(Some(folder.id), Some(doc)).unwrap();
        assert_eq!(repo.list_tags().unwrap().len(), 1);

        repo.delete_folder(folder.id).unwrap();
        assert_eq!(repo.list_tags().unwrap(), []);

        repo.restore_note(note.id).unwrap();
        let restored_tags = repo.list_tags().unwrap();
        assert_eq!(restored_tags.len(), 1);
        assert_eq!(restored_tags[0].name_norm, "geçici");
    }
}
