use std::str::FromStr;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use folio_core::{
    DateField, FolderId, MatchMode, SmartFolder, SmartFolderId, SmartFolderRule, SmartFolderRules,
    SmartFolderSummary, TagMatchOp, fold_for_search,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};

use crate::error::StorageError;
use crate::repository::NoteRepository;

/// Compiles a [`SmartFolderRules`] definition into a strictly parameterized SQL predicate
/// fragment evaluated against alias `n` (the `notes` table).
///
/// Zero user values are interpolated into SQL text — every tag, timestamp, folder ID, count,
/// and search substring is pushed to `params`.
pub(crate) fn compile_smart_folder_where(
    conn: &Connection,
    rules: &SmartFolderRules,
    now: DateTime<Utc>,
    params: &mut Vec<Value>,
) -> Result<String, StorageError> {
    let mut normalized = rules.clone();
    normalized.normalize();

    if normalized.rules.is_empty() {
        return Ok("1 = 1".to_string());
    }

    let mut clauses: Vec<String> = Vec::with_capacity(normalized.rules.len());

    for rule in &normalized.rules {
        match rule {
            SmartFolderRule::Tags { op, tags } => {
                if tags.is_empty() {
                    continue;
                }
                let placeholders = vec!["?"; tags.len()].join(", ");
                match op {
                    TagMatchOp::Any => {
                        clauses.push(format!(
                            "(n.is_locked = 0 AND EXISTS (
                                SELECT 1 FROM note_tags nt
                                INNER JOIN tags t ON t.id = nt.tag_id
                                WHERE nt.note_id = n.id AND t.name_norm IN ({placeholders})
                            ))"
                        ));
                        for tag in tags {
                            params.push(Value::Text(tag.clone()));
                        }
                    }
                    TagMatchOp::All => {
                        clauses.push(format!(
                            "(n.is_locked = 0 AND (
                                SELECT COUNT(DISTINCT t.name_norm) FROM note_tags nt
                                INNER JOIN tags t ON t.id = nt.tag_id
                                WHERE nt.note_id = n.id AND t.name_norm IN ({placeholders})
                            ) = ?)"
                        ));
                        for tag in tags {
                            params.push(Value::Text(tag.clone()));
                        }
                        params.push(Value::Integer(tags.len() as i64));
                    }
                    TagMatchOp::None => {
                        clauses.push(format!(
                            "(n.is_locked = 0 AND NOT EXISTS (
                                SELECT 1 FROM note_tags nt
                                INNER JOIN tags t ON t.id = nt.tag_id
                                WHERE nt.note_id = n.id AND t.name_norm IN ({placeholders})
                            ))"
                        ));
                        for tag in tags {
                            params.push(Value::Text(tag.clone()));
                        }
                    }
                }
            }
            SmartFolderRule::HasChecklist { value } => {
                clauses.push("n.has_checklist = ?".to_string());
                params.push(Value::Integer(i64::from(*value)));
            }
            SmartFolderRule::HasAttachments { value } => {
                clauses.push("n.has_attachments = ?".to_string());
                params.push(Value::Integer(i64::from(*value)));
            }
            SmartFolderRule::IsPinned { value } => {
                clauses.push("n.is_pinned = ?".to_string());
                params.push(Value::Integer(i64::from(*value)));
            }
            SmartFolderRule::WithinDays { field, days } => {
                let col = match field {
                    DateField::Created => "n.created_at",
                    DateField::Edited => "n.updated_at",
                };
                let cutoff = (now - Duration::days(i64::from(*days)))
                    .to_rfc3339_opts(SecondsFormat::Micros, true);
                clauses.push(format!("{col} >= ?"));
                params.push(Value::Text(cutoff));
            }
            SmartFolderRule::FolderScope {
                folder_id,
                include_subfolders,
            } => {
                if *include_subfolders {
                    let ids = expand_folder_descendants(conn, *folder_id)?;
                    if ids.is_empty() {
                        clauses.push("0 = 1".to_string());
                    } else {
                        let placeholders = vec!["?"; ids.len()].join(", ");
                        clauses.push(format!("n.folder_id IN ({placeholders})"));
                        for id in ids {
                            params.push(Value::Text(id));
                        }
                    }
                } else {
                    clauses.push("n.folder_id = ?".to_string());
                    params.push(Value::Text(folder_id.to_string()));
                }
            }
            SmartFolderRule::SearchText { query } => {
                let folded = fold_for_search(query);
                if folded.is_empty() {
                    continue;
                }
                let pattern = format!("%{}%", escape_like_pattern(&folded));
                clauses.push(
                    "(n.is_locked = 0 AND EXISTS (
                        SELECT 1 FROM notes_fts f
                        WHERE f.note_id = n.id
                          AND (
                              f.title_folded LIKE ? ESCAPE '\\'
                              OR f.body_folded LIKE ? ESCAPE '\\'
                              OR f.tags_folded LIKE ? ESCAPE '\\'
                          )
                    ))"
                    .to_string(),
                );
                params.push(Value::Text(pattern.clone()));
                params.push(Value::Text(pattern.clone()));
                params.push(Value::Text(pattern));
            }
        }
    }

    if clauses.is_empty() {
        return Ok("1 = 1".to_string());
    }

    let joiner = match normalized.match_mode {
        MatchMode::All => " AND ",
        MatchMode::Any => " OR ",
    };
    Ok(format!("({})", clauses.join(joiner)))
}

fn expand_folder_descendants(
    conn: &Connection,
    root: FolderId,
) -> Result<Vec<String>, StorageError> {
    let mut stmt = conn.prepare(
        "WITH RECURSIVE tree(id) AS (
            SELECT id FROM folders WHERE id = ?1 AND deleted_at IS NULL
            UNION ALL
            SELECT f.id FROM folders f
            INNER JOIN tree t ON f.parent_id = t.id
            WHERE f.deleted_at IS NULL
        )
        SELECT id FROM tree",
    )?;
    let rows = stmt.query_map([root.to_string()], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn escape_like_pattern(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

impl NoteRepository {
    pub fn create_smart_folder(
        &mut self,
        name: &str,
        rules: &SmartFolderRules,
    ) -> Result<SmartFolder, StorageError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(StorageError::InvalidOperation(
                "Smart Folder name cannot be empty".to_string(),
            ));
        }
        let mut normalized = rules.clone();
        normalized.normalize();
        let rules_json = normalized.to_json()?;

        let next_order: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM smart_folders",
            [],
            |r| r.get(0),
        )?;

        let id = SmartFolderId::new();
        let now = Utc::now();
        let now_str = now.to_rfc3339_opts(SecondsFormat::Micros, true);

        self.conn.execute(
            "INSERT INTO smart_folders (id, name, rules_json, sort_order, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![id.to_string(), trimmed, rules_json, next_order, now_str],
        )?;

        Ok(SmartFolder {
            id,
            name: trimmed.to_string(),
            rules: normalized,
            sort_order: next_order,
            created_at: now,
            updated_at: now,
        })
    }

    pub fn update_smart_folder(
        &mut self,
        id: SmartFolderId,
        name: &str,
        rules: &SmartFolderRules,
    ) -> Result<SmartFolder, StorageError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(StorageError::InvalidOperation(
                "Smart Folder name cannot be empty".to_string(),
            ));
        }
        let mut normalized = rules.clone();
        normalized.normalize();
        let rules_json = normalized.to_json()?;
        let now_str = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true);

        let updated = self.conn.execute(
            "UPDATE smart_folders
             SET name = ?1, rules_json = ?2, updated_at = ?3
             WHERE id = ?4",
            params![trimmed, rules_json, now_str, id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(format!("smart folder {id}")));
        }
        self.get_smart_folder(id)?
            .ok_or_else(|| StorageError::NotFound(format!("smart folder {id}")))
    }

    pub fn rename_smart_folder(
        &mut self,
        id: SmartFolderId,
        name: &str,
    ) -> Result<(), StorageError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(StorageError::InvalidOperation(
                "Smart Folder name cannot be empty".to_string(),
            ));
        }
        let now_str = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true);
        let updated = self.conn.execute(
            "UPDATE smart_folders SET name = ?1, updated_at = ?2 WHERE id = ?3",
            params![trimmed, now_str, id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(format!("smart folder {id}")));
        }
        Ok(())
    }

    pub fn reorder_smart_folders(&mut self, ordered_ids: &[SmartFolderId]) -> Result<(), StorageError> {
        let tx = self.conn.transaction()?;
        for (idx, sfid) in ordered_ids.iter().enumerate() {
            tx.execute(
                "UPDATE smart_folders SET sort_order = ?1 WHERE id = ?2",
                params![idx as i64, sfid.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Deletes a Smart Folder definition without touching any underlying notes.
    pub fn delete_smart_folder(&mut self, id: SmartFolderId) -> Result<(), StorageError> {
        let deleted = self.conn.execute(
            "DELETE FROM smart_folders WHERE id = ?1",
            [id.to_string()],
        )?;
        if deleted == 0 {
            return Err(StorageError::NotFound(format!("smart folder {id}")));
        }
        Ok(())
    }

    pub fn get_smart_folder(&self, id: SmartFolderId) -> Result<Option<SmartFolder>, StorageError> {
        self.conn
            .query_row(
                "SELECT id, name, rules_json, sort_order, created_at, updated_at
                 FROM smart_folders WHERE id = ?1",
                [id.to_string()],
                row_to_smart_folder,
            )
            .optional()
            .map_err(StorageError::from)
    }

    pub fn list_smart_folders_with_counts(&self) -> Result<Vec<SmartFolderSummary>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, rules_json, sort_order, created_at, updated_at
             FROM smart_folders
             ORDER BY sort_order ASC, name COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], row_to_smart_folder)?;
        let mut folders = Vec::new();
        for row in rows {
            folders.push(row?);
        }
        drop(stmt);

        let now = Utc::now();
        let mut out = Vec::with_capacity(folders.len());
        for folder in folders {
            let note_count = self.count_matching_notes(&folder.rules, now)?;
            out.push(SmartFolderSummary { folder, note_count });
        }
        Ok(out)
    }

    pub fn preview_smart_folder_count(
        &self,
        rules: &SmartFolderRules,
    ) -> Result<usize, StorageError> {
        self.count_matching_notes(rules, Utc::now())
    }

    fn count_matching_notes(
        &self,
        rules: &SmartFolderRules,
        now: DateTime<Utc>,
    ) -> Result<usize, StorageError> {
        let mut bound = Vec::new();
        let rule_sql = compile_smart_folder_where(&self.conn, rules, now, &mut bound)?;
        let sql = format!(
            "SELECT COUNT(*) FROM notes n WHERE n.deleted_at IS NULL AND {rule_sql}"
        );
        let count: i64 =
            self.conn
                .query_row(&sql, params_from_iter(bound.iter()), |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }
}

fn row_to_smart_folder(row: &Row<'_>) -> rusqlite::Result<SmartFolder> {
    let id_str: String = row.get(0)?;
    let name: String = row.get(1)?;
    let rules_json: String = row.get(2)?;
    let sort_order: i64 = row.get(3)?;
    let created_str: String = row.get(4)?;
    let updated_str: String = row.get(5)?;

    let id = SmartFolderId::from_str(&id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let rules = SmartFolderRules::from_json(&rules_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let created_at = DateTime::parse_from_rfc3339(&created_str)
        .map_or_else(|_| Utc::now(), |d| d.with_timezone(&Utc));
    let updated_at = DateTime::parse_from_rfc3339(&updated_str)
        .map_or_else(|_| Utc::now(), |d| d.with_timezone(&Utc));

    Ok(SmartFolder {
        id,
        name,
        rules,
        sort_order,
        created_at,
        updated_at,
    })
}

#[cfg(test)]
mod tests {
    use folio_core::{
        AttachmentDisplay, AttachmentId, Block, BlockKind, CollectionFilter, Document, ListType,
        SortOrder, TextStyle,
    };
    use tempfile::TempDir;

    use super::*;
    use crate::paths::StoragePaths;

    fn make_doc_with_flags(
        title: &str,
        body: &str,
        checklist: bool,
        attachment: bool,
    ) -> Document {
        let mut doc = Document::from_title_and_plain_body(title, body);
        if checklist {
            doc.blocks.push(Block {
                id: folio_core::BlockId::new(),
                kind: BlockKind::ListItem {
                    list_type: ListType::Checklist,
                    indent: 0,
                    checked: Some(false),
                    spans: vec![folio_core::InlineSpan::plain("Check item")],
                },
            });
        }
        if attachment {
            doc.blocks.push(Block {
                id: folio_core::BlockId::new(),
                kind: BlockKind::Attachment {
                    attachment_id: AttachmentId::new(),
                    caption: None,
                    display: AttachmentDisplay::Card,
                },
            });
        }
        doc
    }

    #[test]
    fn smart_folder_all_any_turkish_folder_scope_and_delete_preserves_notes() {
        let tmp = TempDir::new().unwrap();
        let mut repo = NoteRepository::open(StoragePaths::from_root(tmp.path())).unwrap();

        let parent = repo.create_folder("Work", None).unwrap();
        let child = repo.create_folder("Projects", Some(parent.id)).unwrap();

        let n1 = repo
            .create_note(
                Some(child.id),
                Some(make_doc_with_flags(
                    "İstanbul Planı",
                    "Işık ve #Seyahat #Foto",
                    true,
                    true,
                )),
            )
            .unwrap();
        repo.set_note_pinned(n1.id, true).unwrap();

        let n2 = repo
            .create_note(
                Some(parent.id),
                Some(make_doc_with_flags(
                    "Budget Review",
                    "Numbers #Seyahat",
                    false,
                    true,
                )),
            )
            .unwrap();

        let n3 = repo
            .create_note(
                None,
                Some(make_doc_with_flags(
                    "Shopping",
                    "Milk #Home",
                    true,
                    false,
                )),
            )
            .unwrap();

        // Backdate n3 to test WithinDays.
        let old_ts = (Utc::now() - Duration::days(45)).to_rfc3339_opts(SecondsFormat::Micros, true);
        repo.conn
            .execute(
                "UPDATE notes SET created_at = ?1, updated_at = ?1 WHERE id = ?2",
                params![old_ts, n3.id.to_string()],
            )
            .unwrap();

        // ALL rule: FolderScope(parent, include_subfolders=true) + HasAttachments + Tags(All: seyahat, foto)
        let sf_all = repo
            .create_smart_folder(
                "Photo Trips",
                &SmartFolderRules::new(
                    MatchMode::All,
                    vec![
                        SmartFolderRule::FolderScope {
                            folder_id: parent.id,
                            include_subfolders: true,
                        },
                        SmartFolderRule::HasAttachments { value: true },
                        SmartFolderRule::Tags {
                            op: TagMatchOp::All,
                            tags: vec!["#SEYAHAT".into(), "#foto".into()],
                        },
                        SmartFolderRule::WithinDays {
                            field: DateField::Edited,
                            days: 7,
                        },
                        SmartFolderRule::SearchText {
                            query: "isik".into(),
                        },
                    ],
                ),
            )
            .unwrap();

        let hits = repo
            .list_notes(
                &CollectionFilter::SmartFolder(sf_all.id),
                SortOrder::DateEdited,
                "",
            )
            .unwrap();
        assert_eq!(hits.iter().map(|h| h.id).collect::<Vec<_>>(), vec![n1.id]);

        // FolderScope without subfolders excludes n1 in child folder.
        let exact_scope = SmartFolderRules::new(
            MatchMode::All,
            vec![SmartFolderRule::FolderScope {
                folder_id: parent.id,
                include_subfolders: false,
            }],
        );
        assert_eq!(repo.preview_smart_folder_count(&exact_scope).unwrap(), 1);

        // ANY rule: IsPinned OR Tags(Any: home) matches n1 and n3.
        let sf_any = repo
            .create_smart_folder(
                "Pinned or Home",
                &SmartFolderRules::new(
                    MatchMode::Any,
                    vec![
                        SmartFolderRule::IsPinned { value: true },
                        SmartFolderRule::Tags {
                            op: TagMatchOp::Any,
                            tags: vec!["home".into()],
                        },
                    ],
                ),
            )
            .unwrap();
        let any_hits = repo
            .list_notes(&CollectionFilter::SmartFolder(sf_any.id), SortOrder::Title, "")
            .unwrap();
        let any_ids: Vec<_> = any_hits.iter().map(|h| h.id).collect();
        assert_eq!(any_ids.len(), 2);
        assert!(any_ids.contains(&n1.id));
        assert!(any_ids.contains(&n3.id));

        // Tags(None: seyahat) matches only n3.
        let none_rules = SmartFolderRules::new(
            MatchMode::All,
            vec![SmartFolderRule::Tags {
                op: TagMatchOp::None,
                tags: vec!["seyahat".into()],
            }],
        );
        assert_eq!(repo.preview_smart_folder_count(&none_rules).unwrap(), 1);

        // Reorder and rename.
        repo.reorder_smart_folders(&[sf_any.id, sf_all.id]).unwrap();
        repo.rename_smart_folder(sf_all.id, "Istanbul Trips").unwrap();
        let list = repo.list_smart_folders_with_counts().unwrap();
        assert_eq!(list[0].folder.id, sf_any.id);
        assert_eq!(list[0].note_count, 2);
        assert_eq!(list[1].folder.name, "Istanbul Trips");
        assert_eq!(list[1].note_count, 1);

        // Delete smart folder must preserve underlying notes!
        repo.delete_smart_folder(sf_all.id).unwrap();
        assert!(repo.get_note(n1.id).unwrap().is_some());
        assert!(repo.get_note(n2.id).unwrap().is_some());
        assert!(repo.get_note(n3.id).unwrap().is_some());

        // Suppress unused import lint if TextStyle unused in test helper.
        let _ = TextStyle::Body;
    }

    #[test]
    fn smart_folder_search_text_is_parameterized_and_escapes_like_wildcards() {
        let tmp = TempDir::new().unwrap();
        let mut repo = NoteRepository::open(StoragePaths::from_root(tmp.path())).unwrap();
        repo.create_note(
            None,
            Some(Document::from_title_and_plain_body(
                "Discount 100% off",
                "Use code foo_bar",
            )),
        )
        .unwrap();
        repo.create_note(
            None,
            Some(Document::from_title_and_plain_body("Normal", "Hello world")),
        )
        .unwrap();

        // SQL injection attempt must match 0 notes safely.
        let inj = SmartFolderRules::new(
            MatchMode::All,
            vec![SmartFolderRule::SearchText {
                query: "' OR 1=1 --".into(),
            }],
        );
        assert_eq!(repo.preview_smart_folder_count(&inj).unwrap(), 0);

        // Literal `%` wildcard must only match the note containing `%`.
        let pct = SmartFolderRules::new(
            MatchMode::All,
            vec![SmartFolderRule::SearchText {
                query: "100%".into(),
            }],
        );
        assert_eq!(repo.preview_smart_folder_count(&pct).unwrap(), 1);

        // Literal `_` wildcard must only match `foo_bar`, not arbitrary chars.
        let under = SmartFolderRules::new(
            MatchMode::All,
            vec![SmartFolderRule::SearchText {
                query: "foo_bar".into(),
            }],
        );
        assert_eq!(repo.preview_smart_folder_count(&under).unwrap(), 1);
    }
}
