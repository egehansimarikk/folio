use crate::document::{
    Block, BlockId, BlockKind, Document, InlineSpan, TableCell, TextStyle,
    normalize_table_col_widths,
};
use crate::ops::{
    BlockPatch, ClipboardBlock, DocPos, RichClipboardFragment, Selection, SpanStyle,
    clamp_selection_for_cell, clamp_to_char_boundary, concat_spans, ensure_non_empty,
    make_paragraph, next_grapheme, next_word_boundary, prev_grapheme, prev_word_boundary,
    slice_spans, spans_plain_text, style_at_insertion,
};

/// Minimum allowed normalized fraction for any single table column.
pub const MIN_TABLE_COL_FRAC: f32 = 0.08;

/// Maximum columns allowed in a table to keep column layout readable.
pub const MAX_TABLE_COLS: usize = 10;

/// Returns `(row_count, col_count)` if `doc.blocks[block_idx]` is a table.
pub fn table_dimensions(doc: &Document, block_idx: usize) -> Option<(usize, usize)> {
    let BlockKind::Table { rows, .. } = &doc.blocks.get(block_idx)?.kind else {
        return None;
    };
    let row_count = rows.len();
    let col_count = rows.first().map_or(0, Vec::len);
    if row_count == 0 || col_count == 0 {
        None
    } else {
        Some((row_count, col_count))
    }
}

/// Returns the plain text inside cell `(row, col)` of table block `block_idx`.
pub fn cell_plain_text(doc: &Document, block_idx: usize, row: usize, col: usize) -> String {
    let Some(BlockKind::Table { rows, .. }) = doc.blocks.get(block_idx).map(|b| &b.kind) else {
        return String::new();
    };
    rows.get(row)
        .and_then(|r| r.get(col))
        .map_or_else(String::new, |c| spans_plain_text(&c.spans))
}

/// Returns the UTF-8 byte length of cell `(row, col)` inside table block `block_idx`.
pub fn cell_text_len(doc: &Document, block_idx: usize, row: usize, col: usize) -> usize {
    let Some(BlockKind::Table { rows, .. }) = doc.blocks.get(block_idx).map(|b| &b.kind) else {
        return 0;
    };
    rows.get(row)
        .and_then(|r| r.get(col))
        .map_or(0, |c| c.spans.iter().map(|s| s.text.len()).sum())
}

/// Extracts the selected text inside a table cell as a [`RichClipboardFragment`].
pub fn extract_cell_selection_fragment(
    doc: &Document,
    block_idx: usize,
    row: usize,
    col: usize,
    sel: Selection,
) -> Option<RichClipboardFragment> {
    let sel = clamp_selection_for_cell(doc, sel, Some((row, col)));
    if sel.is_collapsed() {
        return None;
    }
    let (start, end) = sel.ordered();
    if start.block != block_idx || end.block != block_idx {
        return None;
    }
    let BlockKind::Table { rows, .. } = &doc.blocks.get(block_idx)?.kind else {
        return None;
    };
    let cell = rows.get(row)?.get(col)?;
    Some(RichClipboardFragment {
        blocks: vec![ClipboardBlock {
            style: TextStyle::Body,
            spans: slice_spans(&cell.spans, start.offset, end.offset),
        }],
    })
}

/// Inserts a new `rows × cols` table after the current block (or replaces an empty non-title
/// Body paragraph), ensuring a trailing `Body` paragraph exists below it and placing the caret in
/// cell `(0, 0)`.
pub fn insert_table(
    doc: &mut Document,
    sel: Selection,
    num_rows: usize,
    num_cols: usize,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection_for_cell(doc, sel, None);
    let block_idx = before_sel.head.block;
    let r_count = num_rows.max(1);
    let c_count = num_cols.clamp(1, MAX_TABLE_COLS);

    let mut col_widths = vec![1.0 / (c_count as f32); c_count];
    normalize_table_col_widths(&mut col_widths, c_count);

    let table_block = Block {
        id: BlockId::new(),
        kind: BlockKind::Table {
            col_widths,
            rows: vec![vec![TableCell::default(); c_count]; r_count],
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

    let (start_block, old_blocks, new_blocks, table_idx) = if replace_current {
        let old = vec![doc.blocks[block_idx].clone()];
        let need_trailing = block_idx + 1 >= doc.blocks.len()
            || matches!(
                doc.blocks[block_idx + 1].kind,
                BlockKind::Divider | BlockKind::Table { .. }
            );
        let mut inserted = vec![table_block];
        if need_trailing {
            inserted.push(make_paragraph(TextStyle::Body, Vec::new()));
        }
        (block_idx, old, inserted, block_idx)
    } else {
        let insert_at = block_idx + 1;
        let need_trailing = insert_at >= doc.blocks.len()
            || matches!(
                doc.blocks[insert_at].kind,
                BlockKind::Divider | BlockKind::Table { .. }
            );
        let mut inserted = vec![table_block];
        if need_trailing {
            inserted.push(make_paragraph(TextStyle::Body, Vec::new()));
        }
        (insert_at, Vec::new(), inserted, insert_at)
    };

    let patch = BlockPatch::new(
        start_block,
        old_blocks,
        new_blocks,
        before_sel,
        Selection::caret(DocPos::new(table_idx, 0)),
    )
    .with_cells(None, Some((0, 0)));
    patch.apply_forward(doc);
    Some(patch)
}

/// Inserts text (preserving inline styling or `override_style`) inside table cell `(row, col)`.
pub fn insert_text_in_cell(
    doc: &mut Document,
    block_idx: usize,
    row: usize,
    col: usize,
    sel: Selection,
    raw_text: &str,
    override_style: Option<&SpanStyle>,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let cell_pos = Some((row, col));
    let before_sel = clamp_selection_for_cell(doc, sel, cell_pos);
    if raw_text.is_empty() && before_sel.is_collapsed() {
        return None;
    }

    let (start, end) = before_sel.ordered();
    if start.block != block_idx || end.block != block_idx {
        return None;
    }

    let normalized = raw_text.replace("\r\n", "\n").replace('\r', "\n");
    let old_blocks = vec![doc.blocks[block_idx].clone()];
    let mut updated = old_blocks[0].clone();
    let BlockKind::Table { ref mut rows, .. } = updated.kind else {
        return None;
    };
    let cell = rows.get_mut(row)?.get_mut(col)?;
    let total: usize = cell.spans.iter().map(|s| s.text.len()).sum();
    let s0 = start.offset.min(total);
    let s1 = end.offset.min(total);

    let inherited = override_style
        .cloned()
        .unwrap_or_else(|| style_at_insertion(&cell.spans, s0));
    let left = slice_spans(&cell.spans, 0, s0);
    let right = slice_spans(&cell.spans, s1, total);
    let mid = if normalized.is_empty() {
        Vec::new()
    } else {
        vec![InlineSpan {
            text: normalized.clone(),
            marks: inherited.marks,
            highlight: inherited.highlight,
            link: inherited.link,
        }]
    };
    cell.spans = concat_spans([left, mid, right]);

    let after_sel = Selection::caret(DocPos::new(block_idx, s0 + normalized.len()));
    let patch = BlockPatch::new(block_idx, old_blocks, vec![updated], before_sel, after_sel)
        .with_cells(cell_pos, cell_pos);
    patch.apply_forward(doc);
    Some(patch)
}

/// Inserts a rich fragment (flattening multiple blocks with spaces) inside table cell `(row, col)`.
pub fn insert_rich_in_cell(
    doc: &mut Document,
    block_idx: usize,
    row: usize,
    col: usize,
    sel: Selection,
    fragment: &RichClipboardFragment,
) -> Option<BlockPatch> {
    if fragment.blocks.is_empty() {
        return None;
    }
    let cell_pos = Some((row, col));
    let before_sel = clamp_selection_for_cell(doc, sel, cell_pos);
    let (start, end) = before_sel.ordered();
    if start.block != block_idx || end.block != block_idx {
        return None;
    }

    let mut pasted_spans = Vec::new();
    for (i, blk) in fragment.blocks.iter().enumerate() {
        if i > 0 {
            pasted_spans.push(InlineSpan::plain(" "));
        }
        pasted_spans.extend(blk.spans.iter().cloned());
    }
    let pasted_len: usize = pasted_spans.iter().map(|s| s.text.len()).sum();

    let old_blocks = vec![doc.blocks[block_idx].clone()];
    let mut updated = old_blocks[0].clone();
    let BlockKind::Table { ref mut rows, .. } = updated.kind else {
        return None;
    };
    let cell = rows.get_mut(row)?.get_mut(col)?;
    let total: usize = cell.spans.iter().map(|s| s.text.len()).sum();
    let left = slice_spans(&cell.spans, 0, start.offset.min(total));
    let right = slice_spans(&cell.spans, end.offset.min(total), total);
    cell.spans = concat_spans([left, pasted_spans, right]);

    let after_sel = Selection::caret(DocPos::new(block_idx, start.offset + pasted_len));
    let patch = BlockPatch::new(block_idx, old_blocks, vec![updated], before_sel, after_sel)
        .with_cells(cell_pos, cell_pos);
    patch.apply_forward(doc);
    Some(patch)
}

/// Deletes the selected text range inside table cell `(row, col)`.
pub fn delete_selection_in_cell(
    doc: &mut Document,
    block_idx: usize,
    row: usize,
    col: usize,
    sel: Selection,
) -> Option<BlockPatch> {
    let cell_pos = Some((row, col));
    let before_sel = clamp_selection_for_cell(doc, sel, cell_pos);
    if before_sel.is_collapsed() {
        return None;
    }
    insert_text_in_cell(doc, block_idx, row, col, before_sel, "", None)
}

/// Deletes backward by one grapheme or word inside table cell `(row, col)`.
pub fn backspace_in_cell(
    doc: &mut Document,
    block_idx: usize,
    row: usize,
    col: usize,
    sel: Selection,
    word: bool,
) -> Option<BlockPatch> {
    let cell_pos = Some((row, col));
    let before_sel = clamp_selection_for_cell(doc, sel, cell_pos);
    if !before_sel.is_collapsed() {
        return delete_selection_in_cell(doc, block_idx, row, col, before_sel);
    }
    let pos = before_sel.head;
    if pos.offset == 0 {
        return None;
    }
    let text = cell_plain_text(doc, block_idx, row, col);
    let target = if word {
        prev_word_boundary(&text, pos.offset)
    } else {
        prev_grapheme(&text, pos.offset)
    };
    let range_sel = Selection::new(DocPos::new(block_idx, target), pos);
    let mut patch = delete_selection_in_cell(doc, block_idx, row, col, range_sel)?;
    patch.before_sel = before_sel;
    Some(patch)
}

/// Deletes forward by one grapheme or word inside table cell `(row, col)`.
pub fn delete_forward_in_cell(
    doc: &mut Document,
    block_idx: usize,
    row: usize,
    col: usize,
    sel: Selection,
    word: bool,
) -> Option<BlockPatch> {
    let cell_pos = Some((row, col));
    let before_sel = clamp_selection_for_cell(doc, sel, cell_pos);
    if !before_sel.is_collapsed() {
        return delete_selection_in_cell(doc, block_idx, row, col, before_sel);
    }
    let pos = before_sel.head;
    let text = cell_plain_text(doc, block_idx, row, col);
    if pos.offset >= text.len() {
        return None;
    }
    let target = if word {
        next_word_boundary(&text, pos.offset)
    } else {
        next_grapheme(&text, pos.offset)
    };
    let range_sel = Selection::new(pos, DocPos::new(block_idx, target));
    let mut patch = delete_selection_in_cell(doc, block_idx, row, col, range_sel)?;
    patch.before_sel = before_sel;
    Some(patch)
}

/// Moves left by one grapheme or word inside table cell `(row, col)`.
pub fn move_left_in_cell(
    doc: &Document,
    block_idx: usize,
    row: usize,
    col: usize,
    offset: usize,
    word: bool,
) -> Option<usize> {
    if offset == 0 {
        return None;
    }
    let text = cell_plain_text(doc, block_idx, row, col);
    let clamped = clamp_to_char_boundary(&text, offset);
    if clamped == 0 {
        return None;
    }
    Some(if word {
        prev_word_boundary(&text, clamped)
    } else {
        prev_grapheme(&text, clamped)
    })
}

/// Moves right by one grapheme or word inside table cell `(row, col)`.
pub fn move_right_in_cell(
    doc: &Document,
    block_idx: usize,
    row: usize,
    col: usize,
    offset: usize,
    word: bool,
) -> Option<usize> {
    let text = cell_plain_text(doc, block_idx, row, col);
    let clamped = clamp_to_char_boundary(&text, offset);
    if clamped >= text.len() {
        return None;
    }
    Some(if word {
        next_word_boundary(&text, clamped)
    } else {
        next_grapheme(&text, clamped)
    })
}

/// Inserts a new empty row at index `at_row` (clamped to `0..=rows.len()`), focusing `(at_row, col)`.
pub fn add_row(
    doc: &mut Document,
    block_idx: usize,
    at_row: usize,
    before_sel: Selection,
    before_cell: (usize, usize),
) -> Option<BlockPatch> {
    let (_, cols) = table_dimensions(doc, block_idx)?;
    let old_blocks = vec![doc.blocks[block_idx].clone()];
    let mut updated = old_blocks[0].clone();
    let BlockKind::Table { ref mut rows, .. } = updated.kind else {
        return None;
    };
    let insert_idx = at_row.min(rows.len());
    rows.insert(insert_idx, vec![TableCell::default(); cols]);

    let target_col = before_cell.1.min(cols.saturating_sub(1));
    let patch = BlockPatch::new(
        block_idx,
        old_blocks,
        vec![updated],
        before_sel,
        Selection::caret(DocPos::new(block_idx, 0)),
    )
    .with_cells(Some(before_cell), Some((insert_idx, target_col)));
    patch.apply_forward(doc);
    Some(patch)
}

/// Removes row `row_idx` from the table (no-op if only 1 row remains).
pub fn remove_row(
    doc: &mut Document,
    block_idx: usize,
    row_idx: usize,
    before_sel: Selection,
    before_cell: (usize, usize),
) -> Option<BlockPatch> {
    let (row_count, cols) = table_dimensions(doc, block_idx)?;
    if row_count <= 1 || row_idx >= row_count {
        return None;
    }
    let old_blocks = vec![doc.blocks[block_idx].clone()];
    let mut updated = old_blocks[0].clone();
    let BlockKind::Table { ref mut rows, .. } = updated.kind else {
        return None;
    };
    rows.remove(row_idx);

    let next_row = row_idx.min(rows.len() - 1);
    let next_col = before_cell.1.min(cols - 1);
    let patch = BlockPatch::new(
        block_idx,
        old_blocks,
        vec![updated],
        before_sel,
        Selection::caret(DocPos::new(block_idx, 0)),
    )
    .with_cells(Some(before_cell), Some((next_row, next_col)));
    patch.apply_forward(doc);
    Some(patch)
}

/// Inserts a new empty column at `at_col` (up to [`MAX_TABLE_COLS`]), rebalancing column widths.
pub fn add_column(
    doc: &mut Document,
    block_idx: usize,
    at_col: usize,
    before_sel: Selection,
    before_cell: (usize, usize),
) -> Option<BlockPatch> {
    let (row_count, cols) = table_dimensions(doc, block_idx)?;
    if cols >= MAX_TABLE_COLS {
        return None;
    }
    let old_blocks = vec![doc.blocks[block_idx].clone()];
    let mut updated = old_blocks[0].clone();
    let BlockKind::Table {
        ref mut col_widths,
        ref mut rows,
    } = updated.kind
    else {
        return None;
    };
    normalize_table_col_widths(col_widths, cols);
    let insert_idx = at_col.min(cols);
    for row in rows.iter_mut() {
        row.insert(insert_idx, TableCell::default());
    }
    let new_col_share = 1.0 / ((cols + 1) as f32);
    let scale = 1.0 - new_col_share;
    for w in col_widths.iter_mut() {
        *w *= scale;
    }
    col_widths.insert(insert_idx, new_col_share);
    normalize_table_col_widths(col_widths, cols + 1);

    let next_row = before_cell.0.min(row_count - 1);
    let patch = BlockPatch::new(
        block_idx,
        old_blocks,
        vec![updated],
        before_sel,
        Selection::caret(DocPos::new(block_idx, 0)),
    )
    .with_cells(Some(before_cell), Some((next_row, insert_idx)));
    patch.apply_forward(doc);
    Some(patch)
}

/// Removes column `col_idx` from the table (no-op if only 1 column remains), rebalancing widths.
pub fn remove_column(
    doc: &mut Document,
    block_idx: usize,
    col_idx: usize,
    before_sel: Selection,
    before_cell: (usize, usize),
) -> Option<BlockPatch> {
    let (row_count, cols) = table_dimensions(doc, block_idx)?;
    if cols <= 1 || col_idx >= cols {
        return None;
    }
    let old_blocks = vec![doc.blocks[block_idx].clone()];
    let mut updated = old_blocks[0].clone();
    let BlockKind::Table {
        ref mut col_widths,
        ref mut rows,
    } = updated.kind
    else {
        return None;
    };
    normalize_table_col_widths(col_widths, cols);
    for row in rows.iter_mut() {
        row.remove(col_idx);
    }
    col_widths.remove(col_idx);
    normalize_table_col_widths(col_widths, cols - 1);

    let next_row = before_cell.0.min(row_count - 1);
    let next_col = col_idx.min(cols - 2);
    let patch = BlockPatch::new(
        block_idx,
        old_blocks,
        vec![updated],
        before_sel,
        Selection::caret(DocPos::new(block_idx, 0)),
    )
    .with_cells(Some(before_cell), Some((next_row, next_col)));
    patch.apply_forward(doc);
    Some(patch)
}

/// Deletes the entire table block at `block_idx` cleanly and moves the caret to an adjacent block.
pub fn delete_table(
    doc: &mut Document,
    block_idx: usize,
    before_sel: Selection,
    before_cell: Option<(usize, usize)>,
) -> Option<BlockPatch> {
    if !matches!(doc.blocks.get(block_idx).map(|b| &b.kind), Some(BlockKind::Table { .. })) {
        return None;
    }
    let old_blocks = vec![doc.blocks[block_idx].clone()];
    let (new_blocks, after_pos) = if doc.blocks.len() == 1 {
        (
            vec![make_paragraph(TextStyle::Title, Vec::new())],
            DocPos::new(0, 0),
        )
    } else if block_idx > 0 {
        let prev = block_idx - 1;
        (
            Vec::new(),
            DocPos::new(prev, crate::ops::block_text_len(&doc.blocks[prev])),
        )
    } else {
        (Vec::new(), DocPos::new(0, 0))
    };

    let patch = BlockPatch::new(
        block_idx,
        old_blocks,
        new_blocks,
        before_sel,
        Selection::caret(after_pos),
    )
    .with_cells(before_cell, None);
    patch.apply_forward(doc);
    Some(patch)
}

/// Commits resized column width fractions for `block_idx` as a single undoable [`BlockPatch`].
pub fn commit_column_widths(
    doc: &mut Document,
    block_idx: usize,
    original_widths: Vec<f32>,
    new_widths: Vec<f32>,
    before_sel: Selection,
    before_cell: Option<(usize, usize)>,
) -> Option<BlockPatch> {
    let (_, cols) = table_dimensions(doc, block_idx)?;
    if new_widths.len() != cols {
        return None;
    }

    let mut norm_old = original_widths;
    normalize_table_col_widths(&mut norm_old, cols);
    let mut norm_new = new_widths;
    normalize_table_col_widths(&mut norm_new, cols);

    let changed = norm_old
        .iter()
        .zip(norm_new.iter())
        .any(|(a, b)| (a - b).abs() > 0.001);
    if !changed {
        return None;
    }

    let mut old_block = doc.blocks[block_idx].clone();
    if let BlockKind::Table {
        ref mut col_widths, ..
    } = old_block.kind
    {
        *col_widths = norm_old;
    }

    let mut new_block = old_block.clone();
    if let BlockKind::Table {
        ref mut col_widths, ..
    } = new_block.kind
    {
        *col_widths = norm_new;
    }

    let patch = BlockPatch::new(
        block_idx,
        vec![old_block],
        vec![new_block],
        before_sel,
        before_sel,
    )
    .with_cells(before_cell, before_cell);
    patch.apply_forward(doc);
    Some(patch)
}

/// Computes adjusted column widths when dragging divider `divider_idx` (between `divider_idx`
/// and `divider_idx + 1`) by `delta_frac` (in normalized `[0..1]` table width coordinates).
pub fn resize_column_pair(initial_widths: &[f32], divider_idx: usize, delta_frac: f32) -> Vec<f32> {
    let mut widths = initial_widths.to_vec();
    if divider_idx + 1 >= widths.len() {
        return widths;
    }
    let pair_sum = widths[divider_idx] + widths[divider_idx + 1];
    let min_w = MIN_TABLE_COL_FRAC.min(pair_sum * 0.45);
    let left = (widths[divider_idx] + delta_frac).clamp(min_w, pair_sum - min_w);
    let right = pair_sum - left;
    widths[divider_idx] = left;
    widths[divider_idx + 1] = right;
    widths
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HighlightColor, MarkFlags, UndoHistory, ops};

    #[test]
    fn table_insert_edit_rows_cols_resize_undo_and_json_roundtrip() {
        let mut doc = Document::from_title_and_plain_body("Q1 Plan", "");
        let mut history = UndoHistory::new();
        let now = std::time::Instant::now();

        let p_insert = insert_table(&mut doc, Selection::caret(DocPos::new(0, 7)), 2, 2).unwrap();
        assert_eq!(p_insert.after_cell, Some((0, 0)));
        assert_eq!(table_dimensions(&doc, 1), Some((2, 2)));
        history.push(p_insert, crate::EditKind::Discrete, now);

        // Type into (0, 0) and format with Bold + Yellow highlight.
        let p_type = insert_text_in_cell(
            &mut doc,
            1,
            0,
            0,
            Selection::caret(DocPos::new(1, 0)),
            "Görev",
            None,
        )
        .unwrap();
        history.push(p_type, crate::EditKind::Discrete, now);

        let sel_cell = Selection::new(DocPos::new(1, 0), DocPos::new(1, "Görev".len()));
        let p_bold = ops::toggle_inline_mark(&mut doc, sel_cell, MarkFlags::BOLD, Some((0, 0))).unwrap();
        history.push(p_bold, crate::EditKind::Discrete, now);
        let p_hl = ops::set_highlight(&mut doc, sel_cell, Some(HighlightColor::Yellow), Some((0, 0))).unwrap();
        history.push(p_hl, crate::EditKind::Discrete, now);

        // Add row and add column.
        let p_row = add_row(&mut doc, 1, 2, sel_cell, (0, 0)).unwrap();
        assert_eq!(table_dimensions(&doc, 1), Some((3, 2)));
        history.push(p_row, crate::EditKind::Discrete, now);

        let p_col = add_column(&mut doc, 1, 2, Selection::caret(DocPos::new(1, 0)), (2, 0)).unwrap();
        assert_eq!(table_dimensions(&doc, 1), Some((3, 3)));
        history.push(p_col, crate::EditKind::Discrete, now);

        // Resize divider 0 and commit.
        let orig_widths = match &doc.blocks[1].kind {
            BlockKind::Table { col_widths, .. } => col_widths.clone(),
            _ => panic!("expected table"),
        };
        let resized = resize_column_pair(&orig_widths, 0, 0.12);
        let p_res = commit_column_widths(
            &mut doc,
            1,
            orig_widths.clone(),
            resized.clone(),
            Selection::caret(DocPos::new(1, 0)),
            Some((2, 2)),
        )
        .unwrap();
        history.push(p_res, crate::EditKind::Discrete, now);

        // JSON round-trip preserves structure, spans, and column widths.
        let json = doc.to_json().expect("serialize");
        let parsed = Document::from_json(&json).expect("deserialize");
        assert_eq!(table_dimensions(&parsed, 1), Some((3, 3)));
        assert_eq!(cell_plain_text(&parsed, 1, 0, 0), "Görev");
        let BlockKind::Table { col_widths, rows } = &parsed.blocks[1].kind else {
            panic!("expected table");
        };
        assert!((col_widths[0] - resized[0]).abs() < 1e-4);
        assert_eq!(rows[0][0].spans[0].marks, MarkFlags::BOLD);
        assert_eq!(rows[0][0].spans[0].highlight, Some(HighlightColor::Yellow));

        // Undo resize restores original widths and cell focus.
        let (_, cell_after_undo) = history.undo_with_cell(&mut doc).unwrap();
        assert_eq!(cell_after_undo, Some((2, 2)));
        let BlockKind::Table { col_widths: restored_w, .. } = &doc.blocks[1].kind else {
            panic!("expected table");
        };
        assert!((restored_w[0] - orig_widths[0]).abs() < 1e-4);

        // Remove column and row cleanly.
        let _ = remove_column(&mut doc, 1, 2, Selection::caret(DocPos::new(1, 0)), (0, 2)).unwrap();
        assert_eq!(table_dimensions(&doc, 1), Some((3, 2)));
        let _ = remove_row(&mut doc, 1, 2, Selection::caret(DocPos::new(1, 0)), (2, 0)).unwrap();
        assert_eq!(table_dimensions(&doc, 1), Some((2, 2)));
    }
}
