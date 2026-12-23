use std::time::{Duration, Instant};

use crate::document::Document;
use crate::ops::{BlockPatch, Selection};

/// Maximum undo entries kept per open note.
const MAX_UNDO_ENTRIES: usize = 256;

/// Consecutive typing/deleting edits within this window coalesce into one undo step.
const COALESCE_WINDOW: Duration = Duration::from_millis(800);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    InsertChar { is_whitespace: bool },
    Backspace,
    DeleteForward,
    Discrete,
}

#[derive(Debug, Clone)]
struct HistoryEntry {
    patch: BlockPatch,
    kind: EditKind,
    timestamp: Instant,
    sealed: bool,
}

/// Command-based Undo/Redo stack with smart typing coalescing.
#[derive(Debug, Default)]
pub struct UndoHistory {
    undo_stack: Vec<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
}

impl UndoHistory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Seals the top undo entry so subsequent typing starts a fresh undo group.
    pub fn break_coalescing(&mut self) {
        if let Some(top) = self.undo_stack.last_mut() {
            top.sealed = true;
        }
    }

    /// Pushes a completed [`BlockPatch`], coalescing contiguous single-block typing or
    /// backspacing within [`COALESCE_WINDOW`] when appropriate.
    pub fn push(&mut self, patch: BlockPatch, kind: EditKind, now: Instant) {
        self.redo_stack.clear();

        if let Some(top) = self.undo_stack.last_mut()
            && can_coalesce(top, &patch, kind, now)
        {
            top.patch.new_blocks = patch.new_blocks;
            top.patch.after_sel = patch.after_sel;
            top.patch.after_cell = patch.after_cell;
            top.kind = kind;
            top.timestamp = now;
            return;
        }

        self.undo_stack.push(HistoryEntry {
            patch,
            kind,
            timestamp: now,
            sealed: kind == EditKind::Discrete,
        });

        if self.undo_stack.len() > MAX_UNDO_ENTRIES {
            let overflow = self.undo_stack.len() - MAX_UNDO_ENTRIES;
            self.undo_stack.drain(0..overflow);
        }
    }

    /// Undoes the latest edit group and returns the restored selection.
    pub fn undo(&mut self, doc: &mut Document) -> Option<Selection> {
        self.undo_with_cell(doc).map(|(sel, _)| sel)
    }

    /// Redoes the latest undone edit group and returns the restored selection.
    pub fn redo(&mut self, doc: &mut Document) -> Option<Selection> {
        self.redo_with_cell(doc).map(|(sel, _)| sel)
    }

    /// Undoes the latest edit group and returns both the restored selection and optional table cell.
    pub fn undo_with_cell(
        &mut self,
        doc: &mut Document,
    ) -> Option<(Selection, Option<(usize, usize)>)> {
        let mut entry = self.undo_stack.pop()?;
        entry.sealed = true;
        let sel = entry.patch.apply_backward(doc);
        let cell = entry.patch.before_cell;
        self.redo_stack.push(entry);
        Some((sel, cell))
    }

    /// Redoes the latest undone edit group and returns both the restored selection and optional table cell.
    pub fn redo_with_cell(
        &mut self,
        doc: &mut Document,
    ) -> Option<(Selection, Option<(usize, usize)>)> {
        let mut entry = self.redo_stack.pop()?;
        entry.sealed = true;
        let sel = entry.patch.apply_forward(doc);
        let cell = entry.patch.after_cell;
        self.undo_stack.push(entry);
        Some((sel, cell))
    }
}

fn can_coalesce(prev: &HistoryEntry, next: &BlockPatch, next_kind: EditKind, now: Instant) -> bool {
    if prev.sealed || next_kind == EditKind::Discrete {
        return false;
    }
    if now.saturating_duration_since(prev.timestamp) > COALESCE_WINDOW {
        return false;
    }
    // Only coalesce edits staying inside the same single block without structural split/merge.
    if prev.patch.start_block != next.start_block
        || prev.patch.old_blocks.len() != 1
        || prev.patch.new_blocks.len() != 1
        || next.old_blocks.len() != 1
        || next.new_blocks.len() != 1
    {
        return false;
    }
    if prev.patch.after_sel != next.before_sel || prev.patch.after_cell != next.before_cell {
        return false;
    }

    match (prev.kind, next_kind) {
        // Coalesce word typing and trailing spaces; break when a new word starts after whitespace.
        (
            EditKind::InsertChar {
                is_whitespace: prev_ws,
            },
            EditKind::InsertChar {
                is_whitespace: next_ws,
            },
        ) => !prev_ws || next_ws,
        (EditKind::Backspace, EditKind::Backspace)
        | (EditKind::DeleteForward, EditKind::DeleteForward) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{DocPos, insert_text};

    #[test]
    fn coalesces_contiguous_word_typing_and_splits_on_new_word_or_pause() {
        let mut doc = Document::empty();
        let mut history = UndoHistory::new();
        let mut sel = Selection::caret(DocPos::new(0, 0));
        let t0 = Instant::now();

        for (i, ch) in "Merhaba ".chars().enumerate() {
            let s = ch.to_string();
            let patch = insert_text(&mut doc, sel, &s).unwrap();
            sel = patch.after_sel;
            history.push(
                patch,
                EditKind::InsertChar {
                    is_whitespace: ch.is_whitespace(),
                },
                t0 + Duration::from_millis((i as u64) * 40),
            );
        }

        // Starting a second word after whitespace starts a fresh undo group.
        let t_word2 = t0 + Duration::from_millis(400);
        for (i, ch) in "İstanbul".chars().enumerate() {
            let s = ch.to_string();
            let patch = insert_text(&mut doc, sel, &s).unwrap();
            sel = patch.after_sel;
            history.push(
                patch,
                EditKind::InsertChar {
                    is_whitespace: ch.is_whitespace(),
                },
                t_word2 + Duration::from_millis((i as u64) * 40),
            );
        }

        assert_eq!(doc.blocks[0].plain_text(), "Merhaba İstanbul");

        // First undo reverts "İstanbul" as one clean group.
        let sel_after_undo1 = history.undo(&mut doc).unwrap();
        assert_eq!(doc.blocks[0].plain_text(), "Merhaba ");
        assert_eq!(sel_after_undo1.head, DocPos::new(0, "Merhaba ".len()));

        // Second undo reverts "Merhaba ".
        let sel_after_undo2 = history.undo(&mut doc).unwrap();
        assert_eq!(doc.blocks[0].plain_text(), "");
        assert_eq!(sel_after_undo2.head, DocPos::new(0, 0));
        assert!(!history.can_undo());

        // Redo replays both groups cleanly.
        assert!(history.can_redo());
        let _ = history.redo(&mut doc).unwrap();
        assert_eq!(doc.blocks[0].plain_text(), "Merhaba ");
        let _ = history.redo(&mut doc).unwrap();
        assert_eq!(doc.blocks[0].plain_text(), "Merhaba İstanbul");
    }
}
