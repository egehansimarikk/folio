use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::document::{AttachmentDisplay, AttachmentId, Block, BlockId, BlockKind, Document, TextStyle};
use crate::model::NoteId;
use crate::ops::{
    BlockPatch, DocPos, Selection, block_text_len, clamp_selection, ensure_non_empty,
    make_paragraph,
};

/// Persistent metadata record for a content-addressed note attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub id: AttachmentId,
    pub note_id: NoteId,
    pub sha256: String,
    pub filename: String,
    pub mime_type: String,
    pub byte_size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_encrypted: bool,
    pub created_at: DateTime<Utc>,
}

/// Returns true when `mime` represents a raster image renderable inline inside the canvas.
pub fn is_image_mime(mime: &str) -> bool {
    matches!(
        mime.trim().to_ascii_lowercase().as_str(),
        "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp"
    )
}

/// Formats a byte count into a compact human-readable size string (e.g., `842 B`, `14.2 KB`, `3.1 MB`).
pub fn human_readable_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

/// Returns every [`AttachmentId`] currently referenced by a [`BlockKind::Attachment`] block in `doc`.
pub fn referenced_attachment_ids(doc: &Document) -> Vec<AttachmentId> {
    doc.blocks
        .iter()
        .filter_map(|block| match block.kind {
            BlockKind::Attachment { attachment_id, .. } => Some(attachment_id),
            _ => None,
        })
        .collect()
}

/// Inserts a [`BlockKind::Attachment`] block at `sel` (replacing an empty `Body` paragraph
/// when `idx > 0`), ensures a writable `Body` paragraph follows it, and returns a reversible
/// [`BlockPatch`].
pub fn insert_attachment(
    doc: &mut Document,
    sel: Selection,
    attachment_id: AttachmentId,
    caption: Option<String>,
    display: AttachmentDisplay,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    let block_idx = before_sel.head.block;

    let clean_caption = caption
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());

    let attachment_block = Block {
        id: BlockId::new(),
        kind: BlockKind::Attachment {
            attachment_id,
            caption: clean_caption,
            display,
        },
    };

    let replace_current = block_idx > 0
        && matches!(
            &doc.blocks[block_idx].kind,
            BlockKind::Paragraph {
                style: TextStyle::Body,
                spans,
            } if spans.is_empty()
        );

    let (start_block, old_blocks, new_blocks, next_caret_block) = if replace_current {
        let old = vec![doc.blocks[block_idx].clone()];
        let need_trailing = block_idx + 1 >= doc.blocks.len()
            || matches!(
                doc.blocks[block_idx + 1].kind,
                BlockKind::Divider | BlockKind::Table { .. } | BlockKind::Attachment { .. }
            );
        let mut inserted = vec![attachment_block];
        if need_trailing {
            inserted.push(make_paragraph(TextStyle::Body, Vec::new()));
        }
        (block_idx, old, inserted, block_idx + 1)
    } else {
        let insert_at = block_idx + 1;
        let need_trailing = insert_at >= doc.blocks.len()
            || matches!(
                doc.blocks[insert_at].kind,
                BlockKind::Divider | BlockKind::Table { .. } | BlockKind::Attachment { .. }
            );
        let mut inserted = vec![attachment_block];
        if need_trailing {
            inserted.push(make_paragraph(TextStyle::Body, Vec::new()));
        }
        (insert_at, Vec::new(), inserted, insert_at + 1)
    };

    let patch = BlockPatch::new(
        start_block,
        old_blocks,
        new_blocks,
        before_sel,
        Selection::caret(DocPos::new(next_caret_block, 0)),
    );
    patch.apply_forward(doc);
    Some(patch)
}

/// Updates (or clears) the optional caption of an existing attachment block as a single
/// undoable [`BlockPatch`].
pub fn update_attachment_caption(
    doc: &mut Document,
    attachment_id: AttachmentId,
    caption: Option<String>,
    current_sel: Selection,
) -> Option<BlockPatch> {
    let idx = doc.blocks.iter().position(|b| {
        matches!(
            b.kind,
            BlockKind::Attachment { attachment_id: id, .. } if id == attachment_id
        )
    })?;
    let clean_caption = caption
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());

    let old_blocks = vec![doc.blocks[idx].clone()];
    let mut updated = old_blocks[0].clone();
    if let BlockKind::Attachment {
        caption: ref mut dst,
        ..
    } = updated.kind
    {
        if *dst == clean_caption {
            return None;
        }
        *dst = clean_caption;
    }

    let before_sel = clamp_selection(doc, current_sel);
    let patch = BlockPatch::new(idx, old_blocks, vec![updated], before_sel, before_sel);
    patch.apply_forward(doc);
    Some(patch)
}

/// Removes an attachment block from `doc` as a single undoable [`BlockPatch`].
pub fn remove_attachment_block(
    doc: &mut Document,
    attachment_id: AttachmentId,
    current_sel: Selection,
) -> Option<BlockPatch> {
    let idx = doc.blocks.iter().position(|b| {
        matches!(
            b.kind,
            BlockKind::Attachment { attachment_id: id, .. } if id == attachment_id
        )
    })?;

    let before_sel = clamp_selection(doc, current_sel);
    let old_blocks = vec![doc.blocks[idx].clone()];
    let (new_blocks, after_pos) = if doc.blocks.len() == 1 {
        (
            vec![make_paragraph(TextStyle::Title, Vec::new())],
            DocPos::new(0, 0),
        )
    } else if idx > 0 {
        let prev = idx - 1;
        (Vec::new(), DocPos::new(prev, block_text_len(&doc.blocks[prev])))
    } else {
        (Vec::new(), DocPos::new(0, 0))
    };

    let patch = BlockPatch::new(
        idx,
        old_blocks,
        new_blocks,
        before_sel,
        Selection::caret(after_pos),
    );
    patch.apply_forward(doc);
    Some(patch)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::history::{EditKind, UndoHistory};

    #[test]
    fn attachment_json_roundtrip_metadata_and_undo_redo() {
        let mut doc = Document::from_title_and_plain_body("Architecture", "See diagram:");
        let mut history = UndoHistory::new();
        let att_id = AttachmentId::new();
        let t0 = Instant::now();

        let p_insert = insert_attachment(
            &mut doc,
            Selection::caret(DocPos::new(1, 12)),
            att_id,
            Some("System diagram".to_string()),
            AttachmentDisplay::Inline,
        )
        .expect("insert attachment");
        history.push(p_insert, EditKind::Discrete, t0);

        assert!(doc.extract_metadata().has_attachments);
        assert_eq!(referenced_attachment_ids(&doc), vec![att_id]);

        // JSON round-trip preserves AttachmentId, caption, and display mode.
        let json = doc.to_json().expect("serialize");
        let parsed = Document::from_json(&json).expect("deserialize");
        assert!(parsed.extract_metadata().has_attachments);
        assert_eq!(referenced_attachment_ids(&parsed), vec![att_id]);
        assert!(matches!(
            &parsed.blocks[2].kind,
            BlockKind::Attachment {
                attachment_id,
                caption,
                display: AttachmentDisplay::Inline,
            } if *attachment_id == att_id && caption.as_deref() == Some("System diagram")
        ));

        // Rename caption with undo/redo.
        let p_cap = update_attachment_caption(
            &mut doc,
            att_id,
            Some("Updated v2 diagram".to_string()),
            Selection::caret(DocPos::new(3, 0)),
        )
        .expect("update caption");
        history.push(p_cap, EditKind::Discrete, t0);
        assert!(matches!(
            &doc.blocks[2].kind,
            BlockKind::Attachment { caption, .. } if caption.as_deref() == Some("Updated v2 diagram")
        ));

        // Delete attachment with undo/redo.
        let p_del = remove_attachment_block(&mut doc, att_id, Selection::caret(DocPos::new(3, 0)))
            .expect("remove attachment");
        history.push(p_del, EditKind::Discrete, t0);
        assert!(!doc.extract_metadata().has_attachments);
        assert_eq!(referenced_attachment_ids(&doc), vec![]);

        // Undo delete -> restores attachment with updated caption.
        let _ = history.undo(&mut doc).unwrap();
        assert!(doc.extract_metadata().has_attachments);
        assert!(matches!(
            &doc.blocks[2].kind,
            BlockKind::Attachment { caption, .. } if caption.as_deref() == Some("Updated v2 diagram")
        ));

        // Undo caption edit -> restores original caption.
        let _ = history.undo(&mut doc).unwrap();
        assert!(matches!(
            &doc.blocks[2].kind,
            BlockKind::Attachment { caption, .. } if caption.as_deref() == Some("System diagram")
        ));

        // Undo insert -> removes attachment completely.
        let _ = history.undo(&mut doc).unwrap();
        assert!(!doc.extract_metadata().has_attachments);

        // Redo insert -> brings it back.
        let _ = history.redo(&mut doc).unwrap();
        assert!(doc.extract_metadata().has_attachments);
    }

    #[test]
    fn formats_human_readable_sizes_and_detects_image_mimes() {
        assert_eq!(human_readable_size(842), "842 B");
        assert_eq!(human_readable_size(2048), "2.0 KB");
        assert_eq!(human_readable_size(3 * 1024 * 1024), "3.0 MB");
        assert!(is_image_mime("image/png"));
        assert!(is_image_mime("IMAGE/WEBP"));
        assert!(!is_image_mime("application/pdf"));
    }
}
