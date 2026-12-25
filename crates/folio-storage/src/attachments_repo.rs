use std::collections::HashSet;
use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, SecondsFormat, Utc};
use folio_core::{AttachmentId, AttachmentMeta, NoteId, is_image_mime};
use rusqlite::{OptionalExtension, Row, params};

use crate::blobs::{BlobStore, DecodedImageRgba, infer_mime_type, sanitize_filename};
use crate::error::StorageError;
use crate::repository::NoteRepository;

impl NoteRepository {
    /// Returns a handle to the local content-addressed [`BlobStore`].
    pub fn blob_store(&self) -> BlobStore {
        BlobStore::new(self.paths.clone())
    }

    /// Stores a local file in the content-addressed blob store, generates a cached thumbnail
    /// if the file is an image and the note is unlocked, and inserts an `attachments` row.
    pub fn add_attachment_from_file(
        &mut self,
        note_id: NoteId,
        path: &Path,
    ) -> Result<(AttachmentMeta, Option<DecodedImageRgba>), StorageError> {
        self.assert_note_writable_unlocked(note_id)?;
        let store = self.blob_store();
        let (sha256, byte_size) = store.put_file(path)?;

        let filename = sanitize_filename(
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("attachment"),
        );
        let sample = read_prefix(&store.blob_path(&sha256)?, 32)?;
        let mime_type = infer_mime_type(&filename, &sample);

        self.insert_attachment_record(note_id, sha256, filename, mime_type, byte_size)
    }

    /// Stores raw attachment bytes (e.g., PNG-encoded clipboard images) in the content-addressed
    /// blob store, generates a thumbnail if unlocked image, and inserts an `attachments` row.
    pub fn add_attachment_from_bytes(
        &mut self,
        note_id: NoteId,
        filename: &str,
        mime_hint: Option<&str>,
        bytes: &[u8],
    ) -> Result<(AttachmentMeta, Option<DecodedImageRgba>), StorageError> {
        self.assert_note_writable_unlocked(note_id)?;
        let store = self.blob_store();
        let (sha256, byte_size) = store.put_bytes(bytes)?;
        let clean_name = sanitize_filename(filename);
        let mime_type = mime_hint
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map_or_else(
                || infer_mime_type(&clean_name, &bytes[..bytes.len().min(32)]),
                ToString::to_string,
            );

        self.insert_attachment_record(note_id, sha256, clean_name, mime_type, byte_size)
    }

    fn insert_attachment_record(
        &mut self,
        note_id: NoteId,
        sha256: String,
        filename: String,
        mime_type: String,
        byte_size: u64,
    ) -> Result<(AttachmentMeta, Option<DecodedImageRgba>), StorageError> {
        let store = self.blob_store();
        let thumb_info = if is_image_mime(&mime_type) {
            store.ensure_thumbnail_for_unlocked(&sha256, &mime_type)?
        } else {
            None
        };
        let (width, height, preview) = match thumb_info {
            Some((w, h, rgba)) => (Some(w), Some(h), Some(rgba)),
            None => (None, None, None),
        };

        let id = AttachmentId::new();
        let now = Utc::now();
        let now_str = now.to_rfc3339_opts(SecondsFormat::Micros, true);

        self.conn.execute(
            "INSERT INTO attachments (
                id, note_id, sha256, filename, mime_type, byte_size,
                width, height, is_encrypted, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9)",
            params![
                id.to_string(),
                note_id.to_string(),
                sha256,
                filename,
                mime_type,
                byte_size as i64,
                width.map(i64::from),
                height.map(i64::from),
                now_str,
            ],
        )?;

        Ok((
            AttachmentMeta {
                id,
                note_id,
                sha256,
                filename,
                mime_type,
                byte_size,
                width,
                height,
                is_encrypted: false,
                created_at: now,
            },
            preview,
        ))
    }

    fn assert_note_writable_unlocked(&self, note_id: NoteId) -> Result<(), StorageError> {
        let row: Option<(i64, Option<String>)> = self
            .conn
            .query_row(
                "SELECT is_locked, deleted_at FROM notes WHERE id = ?1",
                [note_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((is_locked, deleted_at)) = row else {
            return Err(StorageError::NotFound(format!("note {note_id}")));
        };
        if deleted_at.is_some() {
            return Err(StorageError::InvalidOperation(
                "cannot attach files to a note in Recently Deleted".to_string(),
            ));
        }
        if is_locked != 0 {
            return Err(StorageError::InvalidOperation(
                "cannot store plaintext attachments on a locked note".to_string(),
            ));
        }
        Ok(())
    }

    pub fn get_attachment(&self, id: AttachmentId) -> Result<Option<AttachmentMeta>, StorageError> {
        self.conn
            .query_row(
                "SELECT id, note_id, sha256, filename, mime_type, byte_size, width, height, is_encrypted, created_at
                 FROM attachments WHERE id = ?1",
                [id.to_string()],
                row_to_attachment,
            )
            .optional()
            .map_err(StorageError::from)
    }

    pub fn list_attachments_for_note(
        &self,
        note_id: NoteId,
    ) -> Result<Vec<AttachmentMeta>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, note_id, sha256, filename, mime_type, byte_size, width, height, is_encrypted, created_at
             FROM attachments
             WHERE note_id = ?1
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([note_id.to_string()], row_to_attachment)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Loads attachment metadata and (strictly for unlocked notes) cached/generated image
    /// thumbnails for rendering inside the editor canvas.
    pub fn load_note_attachment_previews(
        &self,
        note_id: NoteId,
    ) -> Result<Vec<(AttachmentMeta, Option<DecodedImageRgba>)>, StorageError> {
        let is_locked: Option<i64> = self
            .conn
            .query_row(
                "SELECT is_locked FROM notes WHERE id = ?1",
                [note_id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        if is_locked.unwrap_or(1) != 0 {
            return Ok(Vec::new());
        }

        let metas = self.list_attachments_for_note(note_id)?;
        let store = self.blob_store();
        let mut out = Vec::with_capacity(metas.len());
        for meta in metas {
            let preview = if !meta.is_encrypted && is_image_mime(&meta.mime_type) {
                store
                    .ensure_thumbnail_for_unlocked(&meta.sha256, &meta.mime_type)
                    .ok()
                    .flatten()
                    .map(|(_, _, img)| img)
            } else {
                None
            };
            out.push((meta, preview));
        }
        Ok(out)
    }

    /// Runs garbage collection deleting blobs and thumbnails no longer referenced by any row
    /// in `attachments`.
    pub fn gc_unreferenced_blobs(&self) -> Result<usize, StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT sha256 FROM attachments")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut referenced = HashSet::new();
        for row in rows {
            referenced.insert(row?);
        }
        self.blob_store().gc_unreferenced(&referenced)
    }
}

fn read_prefix(path: &Path, len: usize) -> Result<Vec<u8>, StorageError> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; len];
    let n = file.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

fn row_to_attachment(row: &Row<'_>) -> rusqlite::Result<AttachmentMeta> {
    let id_str: String = row.get(0)?;
    let note_str: String = row.get(1)?;
    let byte_size_i: i64 = row.get(5)?;
    let width_i: Option<i64> = row.get(6)?;
    let height_i: Option<i64> = row.get(7)?;
    let is_enc: i64 = row.get(8)?;
    let created_str: String = row.get(9)?;

    let id = AttachmentId::from_str(&id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let note_id = NoteId::from_str(&note_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let created_at = DateTime::parse_from_rfc3339(&created_str)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
        })?;

    Ok(AttachmentMeta {
        id,
        note_id,
        sha256: row.get(2)?,
        filename: row.get(3)?,
        mime_type: row.get(4)?,
        byte_size: byte_size_i.max(0) as u64,
        width: width_i.map(|w| w.max(0) as u32),
        height: height_i.map(|h| h.max(0) as u32),
        is_encrypted: is_enc != 0,
        created_at,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use folio_core::Document;
    use tempfile::TempDir;

    use crate::blobs::encode_rgba_to_png;
    use crate::{NoteRepository, StoragePaths};

    fn test_repo() -> (TempDir, NoteRepository) {
        let tmp = TempDir::new().unwrap();
        let paths = StoragePaths::from_root(tmp.path());
        let repo = NoteRepository::open(paths).unwrap();
        (tmp, repo)
    }

    #[test]
    fn blob_store_deduplicates_enforces_0600_generates_thumb_and_gcs() {
        let (_tmp, mut repo) = test_repo();
        let n1 = repo
            .create_note(None, Some(Document::from_title_and_plain_body("N1", "body")))
            .unwrap();
        let n2 = repo
            .create_note(None, Some(Document::from_title_and_plain_body("N2", "body")))
            .unwrap();

        // Create a tiny 4x4 RGBA PNG image.
        let rgba = vec![220u8; 4 * 4 * 4];
        let png = encode_rgba_to_png(4, 4, rgba).unwrap();

        let (m1, p1) = repo
            .add_attachment_from_bytes(n1.id, "shot.png", Some("image/png"), &png)
            .unwrap();
        let (m2, p2) = repo
            .add_attachment_from_bytes(n2.id, "copy.png", Some("image/png"), &png)
            .unwrap();

        // Identical files deduplicate to the same SHA-256 while keeping per-note rows.
        assert_eq!(m1.sha256, m2.sha256);
        assert_ne!(m1.id, m2.id);
        assert!(p1.is_some());
        assert!(p2.is_some());
        assert_eq!(m1.width, Some(4));
        assert_eq!(m1.height, Some(4));

        let store = repo.blob_store();
        let blob_path = store.blob_path(&m1.sha256).unwrap();
        let thumb_path = store.thumb_path(&m1.sha256).unwrap();
        assert!(blob_path.exists());
        assert!(thumb_path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let blob_mode = fs::metadata(&blob_path).unwrap().permissions().mode() & 0o777;
            let thumb_mode = fs::metadata(&thumb_path).unwrap().permissions().mode() & 0o777;
            let shard_mode = fs::metadata(blob_path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(blob_mode, 0o600);
            assert_eq!(thumb_mode, 0o600);
            assert_eq!(shard_mode, 0o700);
        }

        // Deleting n1 leaves n2's shared blob & thumb intact.
        repo.permanently_delete_note(n1.id).unwrap();
        assert!(blob_path.exists());
        assert!(thumb_path.exists());

        // Deleting n2 removes the last reference and GC deletes blob + thumb + empty shard dir.
        repo.permanently_delete_note(n2.id).unwrap();
        assert!(!blob_path.exists());
        assert!(!thumb_path.exists());
        assert!(!blob_path.parent().unwrap().exists());
    }

    #[test]
    fn empty_recently_deleted_triggers_blob_gc_and_pdf_skips_thumb() {
        let (tmp, mut repo) = test_repo();
        let note = repo
            .create_note(None, Some(Document::from_title_and_plain_body("PDF", "doc")))
            .unwrap();
        let pdf_path = tmp.path().join("report.pdf");
        fs::write(&pdf_path, b"%PDF-1.4\nhello world").unwrap();

        let (meta, preview) = repo.add_attachment_from_file(note.id, &pdf_path).unwrap();
        assert_eq!(meta.mime_type, "application/pdf");
        assert!(preview.is_none());

        let blob_path = repo.blob_store().blob_path(&meta.sha256).unwrap();
        assert!(blob_path.exists());

        repo.soft_delete_note(note.id).unwrap();
        assert!(blob_path.exists(), "soft delete must retain blob for restore");

        repo.empty_recently_deleted().unwrap();
        assert!(!blob_path.exists(), "empty trash must GC unreferenced blob");
    }

    #[test]
    fn path_traversal_sha256_is_rejected() {
        let (_tmp, repo) = test_repo();
        assert!(repo.blob_store().blob_path("../etc/passwd").is_err());
        assert!(repo.blob_store().thumb_path("ABCDEF").is_err());
    }
}
