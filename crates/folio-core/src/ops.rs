use unicode_segmentation::UnicodeSegmentation;

use crate::document::{Block, BlockId, BlockKind, Document, HighlightColor, InlineSpan, MarkFlags, TextStyle};

/// Caret or selection endpoint within a [`Document`].
///
/// `offset` is always a valid UTF-8 byte boundary inside block `block`'s plain text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct DocPos {
    pub block: usize,
    pub offset: usize,
}

impl DocPos {
    pub const fn new(block: usize, offset: usize) -> Self {
        Self { block, offset }
    }
}

/// Directed selection range (`anchor` is where selection began; `head` is the active caret).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Selection {
    pub anchor: DocPos,
    pub head: DocPos,
}

impl Selection {
    pub const fn caret(pos: DocPos) -> Self {
        Self {
            anchor: pos,
            head: pos,
        }
    }

    pub const fn new(anchor: DocPos, head: DocPos) -> Self {
        Self { anchor, head }
    }

    pub const fn is_collapsed(self) -> bool {
        self.anchor.block == self.head.block && self.anchor.offset == self.head.offset
    }

    pub fn ordered(self) -> (DocPos, DocPos) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

/// Inline styling attributes shared by a span.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SpanStyle {
    pub marks: MarkFlags,
    pub highlight: Option<HighlightColor>,
    pub link: Option<String>,
}

/// A single styled block captured in the internal rich clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardBlock {
    pub style: TextStyle,
    pub spans: Vec<InlineSpan>,
}

/// Rich internal clipboard payload that preserves block styles and inline spans across copy/paste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RichClipboardFragment {
    pub blocks: Vec<ClipboardBlock>,
}

impl RichClipboardFragment {
    pub fn to_plain_text(&self) -> String {
        self.blocks
            .iter()
            .map(|b| spans_plain_text(&b.spans))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Reversible block-range edit delta suitable for undo/redo and incremental layout invalidation.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockPatch {
    pub start_block: usize,
    pub old_blocks: Vec<Block>,
    pub new_blocks: Vec<Block>,
    pub before_sel: Selection,
    pub after_sel: Selection,
}

impl BlockPatch {
    pub fn apply_forward(&self, doc: &mut Document) -> Selection {
        let end = (self.start_block + self.old_blocks.len()).min(doc.blocks.len());
        doc.blocks
            .splice(self.start_block..end, self.new_blocks.clone());
        ensure_non_empty(doc);
        clamp_selection(doc, self.after_sel)
    }

    pub fn apply_backward(&self, doc: &mut Document) -> Selection {
        let end = (self.start_block + self.new_blocks.len()).min(doc.blocks.len());
        doc.blocks
            .splice(self.start_block..end, self.old_blocks.clone());
        ensure_non_empty(doc);
        clamp_selection(doc, self.before_sel)
    }
}

// -----------------------------------------------------------------------------
// UTF-8 Grapheme & Word Boundary Helpers
// -----------------------------------------------------------------------------

/// Clamps `offset` to the nearest valid UTF-8 character boundary `<= offset.min(text.len())`.
pub fn clamp_to_char_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Returns the UTF-8 byte offset of the previous extended grapheme cluster boundary.
pub fn prev_grapheme(text: &str, offset: usize) -> usize {
    let clamped = clamp_to_char_boundary(text, offset);
    if clamped == 0 {
        return 0;
    }
    let prefix = &text[..clamped];
    prefix
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(idx, _)| idx)
}

/// Returns the UTF-8 byte offset of the next extended grapheme cluster boundary.
pub fn next_grapheme(text: &str, offset: usize) -> usize {
    let clamped = clamp_to_char_boundary(text, offset);
    if clamped >= text.len() {
        return text.len();
    }
    let suffix = &text[clamped..];
    suffix
        .graphemes(true)
        .next()
        .map_or(text.len(), |g| clamped + g.len())
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Moves backward to the start of the previous word (skipping trailing spaces/punctuation first).
pub fn prev_word_boundary(text: &str, offset: usize) -> usize {
    let clamped = clamp_to_char_boundary(text, offset);
    if clamped == 0 {
        return 0;
    }
    let chars: Vec<(usize, char)> = text[..clamped].char_indices().collect();
    let mut i = chars.len();
    while i > 0 && !is_word_char(chars[i - 1].1) {
        i -= 1;
    }
    while i > 0 && is_word_char(chars[i - 1].1) {
        i -= 1;
    }
    if i < chars.len() { chars[i].0 } else { 0 }
}

/// Moves forward to the end of the next word (skipping leading spaces/punctuation first).
pub fn next_word_boundary(text: &str, offset: usize) -> usize {
    let clamped = clamp_to_char_boundary(text, offset);
    if clamped >= text.len() {
        return text.len();
    }
    let mut iter = text[clamped..].char_indices().peekable();
    while let Some(&(_, ch)) = iter.peek() {
        if is_word_char(ch) {
            break;
        }
        iter.next();
    }
    while let Some(&(_, ch)) = iter.peek() {
        if !is_word_char(ch) {
            break;
        }
        iter.next();
    }
    iter.peek().map_or(text.len(), |&(rel, _)| clamped + rel)
}

/// Computes the `(start, end)` byte range of the word (or non-word run) at `offset`
/// for double-click word selection.
pub fn word_range_at(text: &str, offset: usize) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let mut clamped = clamp_to_char_boundary(text, offset);
    if clamped == text.len() {
        clamped = prev_grapheme(text, clamped);
    }

    let target_ch = text[clamped..].chars().next().unwrap_or(' ');
    let kind = char_class(target_ch);

    let mut start = clamped;
    for (idx, ch) in text[..clamped].char_indices().rev() {
        if char_class(ch) != kind {
            break;
        }
        start = idx;
    }

    let mut end = clamped;
    for (rel, ch) in text[clamped..].char_indices() {
        if char_class(ch) != kind {
            break;
        }
        end = clamped + rel + ch.len_utf8();
    }
    (start, end)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Whitespace,
    Punct,
}

fn char_class(ch: char) -> CharClass {
    if is_word_char(ch) {
        CharClass::Word
    } else if ch.is_whitespace() {
        CharClass::Whitespace
    } else {
        CharClass::Punct
    }
}

// -----------------------------------------------------------------------------
// Document Inspection & Clamping
// -----------------------------------------------------------------------------

pub fn ensure_non_empty(doc: &mut Document) {
    if doc.blocks.is_empty() {
        doc.blocks.push(Block::paragraph(TextStyle::Title, ""));
    }
}

pub fn block_plain_text(block: &Block) -> String {
    block.plain_text()
}

pub fn block_text_len(block: &Block) -> usize {
    match &block.kind {
        BlockKind::Paragraph { spans, .. }
        | BlockKind::ListItem { spans, .. }
        | BlockKind::Blockquote { spans } => spans.iter().map(|s| s.text.len()).sum(),
        BlockKind::CodeBlock { code, .. } => code.len(),
        _ => block.plain_text().len(),
    }
}

pub fn clamp_pos(doc: &Document, pos: DocPos) -> DocPos {
    if doc.blocks.is_empty() {
        return DocPos::new(0, 0);
    }
    let block_idx = pos.block.min(doc.blocks.len() - 1);
    let text = doc.blocks[block_idx].plain_text();
    let offset = clamp_to_char_boundary(&text, pos.offset);
    DocPos::new(block_idx, offset)
}

pub fn clamp_selection(doc: &Document, sel: Selection) -> Selection {
    Selection::new(clamp_pos(doc, sel.anchor), clamp_pos(doc, sel.head))
}

pub fn select_all(doc: &Document) -> Selection {
    if doc.blocks.is_empty() {
        return Selection::caret(DocPos::new(0, 0));
    }
    let last_block = doc.blocks.len() - 1;
    let last_len = block_text_len(&doc.blocks[last_block]);
    Selection::new(DocPos::new(0, 0), DocPos::new(last_block, last_len))
}

pub fn doc_end(doc: &Document) -> DocPos {
    if doc.blocks.is_empty() {
        return DocPos::new(0, 0);
    }
    let last_block = doc.blocks.len() - 1;
    DocPos::new(last_block, block_text_len(&doc.blocks[last_block]))
}

pub fn move_left(doc: &Document, pos: DocPos, word: bool) -> DocPos {
    let pos = clamp_pos(doc, pos);
    if pos.offset > 0 {
        let text = doc.blocks[pos.block].plain_text();
        let next_off = if word {
            prev_word_boundary(&text, pos.offset)
        } else {
            prev_grapheme(&text, pos.offset)
        };
        DocPos::new(pos.block, next_off)
    } else if pos.block > 0 {
        let prev_block = pos.block - 1;
        DocPos::new(prev_block, block_text_len(&doc.blocks[prev_block]))
    } else {
        pos
    }
}

pub fn move_right(doc: &Document, pos: DocPos, word: bool) -> DocPos {
    let pos = clamp_pos(doc, pos);
    let text = doc.blocks[pos.block].plain_text();
    if pos.offset < text.len() {
        let next_off = if word {
            next_word_boundary(&text, pos.offset)
        } else {
            next_grapheme(&text, pos.offset)
        };
        DocPos::new(pos.block, next_off)
    } else if pos.block + 1 < doc.blocks.len() {
        DocPos::new(pos.block + 1, 0)
    } else {
        pos
    }
}

// -----------------------------------------------------------------------------
// Span-Preserving Operations
// -----------------------------------------------------------------------------

fn spans_plain_text(spans: &[InlineSpan]) -> String {
    let cap: usize = spans.iter().map(|s| s.text.len()).sum();
    let mut out = String::with_capacity(cap);
    for s in spans {
        out.push_str(&s.text);
    }
    out
}

fn coalesce_spans(spans: Vec<InlineSpan>) -> Vec<InlineSpan> {
    let mut merged: Vec<InlineSpan> = Vec::with_capacity(spans.len());
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && last.has_same_style(&span)
        {
            last.text.push_str(&span.text);
            continue;
        }
        merged.push(span);
    }
    merged
}

fn block_style(block: &Block) -> TextStyle {
    match &block.kind {
        BlockKind::Paragraph { style, .. } => *style,
        BlockKind::CodeBlock { .. } => TextStyle::Monospaced,
        _ => TextStyle::Body,
    }
}

fn block_spans_owned(block: &Block) -> Vec<InlineSpan> {
    match &block.kind {
        BlockKind::Paragraph { spans, .. }
        | BlockKind::ListItem { spans, .. }
        | BlockKind::Blockquote { spans } => spans.clone(),
        BlockKind::CodeBlock { code, .. } => {
            if code.is_empty() {
                Vec::new()
            } else {
                vec![InlineSpan::plain(code.clone())]
            }
        }
        _ => {
            let text = block.plain_text();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![InlineSpan::plain(text)]
            }
        }
    }
}

fn set_block_spans(block: &mut Block, spans: Vec<InlineSpan>) {
    let normalized = coalesce_spans(spans);
    match &mut block.kind {
        BlockKind::Paragraph { spans: dst, .. }
        | BlockKind::ListItem { spans: dst, .. }
        | BlockKind::Blockquote { spans: dst } => {
            *dst = normalized;
        }
        BlockKind::CodeBlock { code, .. } => {
            *code = spans_plain_text(&normalized);
        }
        _ => {
            block.kind = BlockKind::Paragraph {
                style: TextStyle::Body,
                spans: normalized,
            };
        }
    }
}

/// Extracts a styled slice `[start..end)` from `spans`.
pub fn slice_spans(spans: &[InlineSpan], start: usize, end: usize) -> Vec<InlineSpan> {
    if start >= end {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cursor = 0usize;

    for span in spans {
        let span_end = cursor + span.text.len();
        if span_end <= start {
            cursor = span_end;
            continue;
        }
        if cursor >= end {
            break;
        }
        let local_start = clamp_to_char_boundary(&span.text, start.saturating_sub(cursor));
        let local_end = clamp_to_char_boundary(&span.text, (end - cursor).min(span.text.len()));
        if local_start < local_end {
            out.push(InlineSpan {
                text: span.text[local_start..local_end].to_string(),
                marks: span.marks,
                highlight: span.highlight,
                link: span.link.clone(),
            });
        }
        cursor = span_end;
    }

    coalesce_spans(out)
}

/// Splits `spans` at UTF-8 byte `offset` into `(left, right)`.
pub fn split_spans(spans: &[InlineSpan], offset: usize) -> (Vec<InlineSpan>, Vec<InlineSpan>) {
    let total: usize = spans.iter().map(|s| s.text.len()).sum();
    let left = slice_spans(spans, 0, offset.min(total));
    let right = slice_spans(spans, offset.min(total), total);
    (left, right)
}

fn style_at_insertion(spans: &[InlineSpan], offset: usize) -> SpanStyle {
    if spans.is_empty() {
        return SpanStyle::default();
    }
    let mut cursor = 0usize;
    for span in spans {
        let end = cursor + span.text.len();
        if offset <= end {
            return SpanStyle {
                marks: span.marks,
                highlight: span.highlight,
                link: span.link.clone(),
            };
        }
        cursor = end;
    }
    spans.last().map_or_default(|s| SpanStyle {
        marks: s.marks,
        highlight: s.highlight,
        link: s.link.clone(),
    })
}

fn concat_spans(parts: impl IntoIterator<Item = Vec<InlineSpan>>) -> Vec<InlineSpan> {
    let mut combined = Vec::new();
    for part in parts {
        combined.extend(part);
    }
    coalesce_spans(combined)
}

fn continuation_style(style: TextStyle) -> TextStyle {
    match style {
        // Pressing Enter after a Title naturally transitions to Body (Apple Notes feel).
        TextStyle::Title => TextStyle::Body,
        other => other,
    }
}

fn make_paragraph(style: TextStyle, spans: Vec<InlineSpan>) -> Block {
    Block {
        id: BlockId::new(),
        kind: BlockKind::Paragraph {
            style,
            spans: coalesce_spans(spans),
        },
    }
}

// -----------------------------------------------------------------------------
// Clipboard Extraction
// -----------------------------------------------------------------------------

pub fn extract_selection_fragment(doc: &Document, sel: Selection) -> Option<RichClipboardFragment> {
    let sel = clamp_selection(doc, sel);
    if sel.is_collapsed() {
        return None;
    }
    let (start, end) = sel.ordered();
    let mut blocks = Vec::with_capacity(end.block - start.block + 1);

    for (rel_idx, block) in doc.blocks[start.block..=end.block].iter().enumerate() {
        let b_idx = start.block + rel_idx;
        let spans = block_spans_owned(block);
        let len = spans.iter().map(|s| s.text.len()).sum();
        let slice_start = if b_idx == start.block { start.offset } else { 0 };
        let slice_end = if b_idx == end.block { end.offset } else { len };
        blocks.push(ClipboardBlock {
            style: block_style(block),
            spans: slice_spans(&spans, slice_start, slice_end),
        });
    }

    Some(RichClipboardFragment { blocks })
}

// -----------------------------------------------------------------------------
// High-Level Document Edits (returning reversible BlockPatch)
// -----------------------------------------------------------------------------

/// Deletes the selected range (single- or multi-block) and returns the reversible patch.
pub fn delete_selection(doc: &mut Document, sel: Selection) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    if before_sel.is_collapsed() {
        return None;
    }
    let (start, end) = before_sel.ordered();
    let old_blocks = doc.blocks[start.block..=end.block].to_vec();

    let left_spans = slice_spans(&block_spans_owned(&old_blocks[0]), 0, start.offset);
    let last_spans = block_spans_owned(old_blocks.last().expect("non-empty old_blocks"));
    let last_len: usize = last_spans.iter().map(|s| s.text.len()).sum();
    let right_spans = slice_spans(&last_spans, end.offset, last_len);

    let mut merged = old_blocks[0].clone();
    set_block_spans(&mut merged, concat_spans([left_spans, right_spans]));

    let new_blocks = vec![merged];
    let after_sel = Selection::caret(start);
    let patch = BlockPatch {
        start_block: start.block,
        old_blocks,
        new_blocks,
        before_sel,
        after_sel,
    };
    patch.apply_forward(doc);
    Some(patch)
}

/// Inserts plain UTF-8 text (including newlines) at `sel`, preserving inline styling around the caret.
pub fn insert_text(doc: &mut Document, sel: Selection, raw_text: &str) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    if raw_text.is_empty() && before_sel.is_collapsed() {
        return None;
    }

    let normalized = raw_text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let (start, end) = before_sel.ordered();
    let old_blocks = doc.blocks[start.block..=end.block].to_vec();

    let first_spans = block_spans_owned(&old_blocks[0]);
    let inherited = style_at_insertion(&first_spans, start.offset);
    let left_spans = slice_spans(&first_spans, 0, start.offset);

    let last_spans = block_spans_owned(old_blocks.last().expect("non-empty old_blocks"));
    let last_len: usize = last_spans.iter().map(|s| s.text.len()).sum();
    let right_spans = slice_spans(&last_spans, end.offset, last_len);

    let base_style = block_style(&old_blocks[0]);
    let next_style = continuation_style(base_style);

    let make_styled = |s: &str| -> Vec<InlineSpan> {
        if s.is_empty() {
            Vec::new()
        } else {
            vec![InlineSpan {
                text: s.to_string(),
                marks: inherited.marks,
                highlight: inherited.highlight,
                link: inherited.link.clone(),
            }]
        }
    };

    let (new_blocks, after_pos) = if lines.len() == 1 {
        let mut updated = old_blocks[0].clone();
        set_block_spans(
            &mut updated,
            concat_spans([left_spans, make_styled(lines[0]), right_spans]),
        );
        (vec![updated], DocPos::new(start.block, start.offset + lines[0].len()))
    } else {
        let mut blocks_out = Vec::with_capacity(lines.len());

        let mut first_block = old_blocks[0].clone();
        set_block_spans(
            &mut first_block,
            concat_spans([left_spans, make_styled(lines[0])]),
        );
        blocks_out.push(first_block);

        for mid in &lines[1..lines.len() - 1] {
            blocks_out.push(make_paragraph(next_style, make_styled(mid)));
        }

        let last_line = lines[lines.len() - 1];
        let final_offset = last_line.len();
        blocks_out.push(make_paragraph(
            next_style,
            concat_spans([make_styled(last_line), right_spans]),
        ));

        let final_block = start.block + lines.len() - 1;
        (blocks_out, DocPos::new(final_block, final_offset))
    };

    let patch = BlockPatch {
        start_block: start.block,
        old_blocks,
        new_blocks,
        before_sel,
        after_sel: Selection::caret(after_pos),
    };
    patch.apply_forward(doc);
    Some(patch)
}

/// Inserts a [`RichClipboardFragment`], preserving inline marks and block styles.
pub fn insert_rich_fragment(
    doc: &mut Document,
    sel: Selection,
    fragment: &RichClipboardFragment,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    if fragment.blocks.is_empty() {
        return None;
    }

    let before_sel = clamp_selection(doc, sel);
    let (start, end) = before_sel.ordered();
    let old_blocks = doc.blocks[start.block..=end.block].to_vec();

    let first_spans = block_spans_owned(&old_blocks[0]);
    let left_spans = slice_spans(&first_spans, 0, start.offset);

    let last_spans = block_spans_owned(old_blocks.last().expect("non-empty old_blocks"));
    let last_len: usize = last_spans.iter().map(|s| s.text.len()).sum();
    let right_spans = slice_spans(&last_spans, end.offset, last_len);

    let (new_blocks, after_pos) = if fragment.blocks.len() == 1 {
        let pasted_spans = fragment.blocks[0].spans.clone();
        let pasted_len: usize = pasted_spans.iter().map(|s| s.text.len()).sum();
        let mut updated = old_blocks[0].clone();
        set_block_spans(
            &mut updated,
            concat_spans([left_spans, pasted_spans, right_spans]),
        );
        (vec![updated], DocPos::new(start.block, start.offset + pasted_len))
    } else {
        let mut blocks_out = Vec::with_capacity(fragment.blocks.len());

        let mut first_block = old_blocks[0].clone();
        set_block_spans(
            &mut first_block,
            concat_spans([left_spans, fragment.blocks[0].spans.clone()]),
        );
        blocks_out.push(first_block);

        for mid in &fragment.blocks[1..fragment.blocks.len() - 1] {
            blocks_out.push(make_paragraph(mid.style, mid.spans.clone()));
        }

        let last_frag = fragment.blocks.last().expect("len >= 2");
        let final_offset: usize = last_frag.spans.iter().map(|s| s.text.len()).sum();
        let last_style = if last_frag.style == TextStyle::Title {
            TextStyle::Body
        } else {
            last_frag.style
        };
        blocks_out.push(make_paragraph(
            last_style,
            concat_spans([last_frag.spans.clone(), right_spans]),
        ));

        let final_block = start.block + fragment.blocks.len() - 1;
        (blocks_out, DocPos::new(final_block, final_offset))
    };

    let patch = BlockPatch {
        start_block: start.block,
        old_blocks,
        new_blocks,
        before_sel,
        after_sel: Selection::caret(after_pos),
    };
    patch.apply_forward(doc);
    Some(patch)
}

/// Deletes backward by one grapheme cluster or one word, or merges with the previous block.
pub fn backspace(doc: &mut Document, sel: Selection, word: bool) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    if !before_sel.is_collapsed() {
        return delete_selection(doc, before_sel);
    }

    let pos = before_sel.head;
    if pos.offset > 0 {
        let text = doc.blocks[pos.block].plain_text();
        let target_offset = if word {
            prev_word_boundary(&text, pos.offset)
        } else {
            prev_grapheme(&text, pos.offset)
        };
        let range_sel = Selection::new(DocPos::new(pos.block, target_offset), pos);
        let mut patch = delete_selection(doc, range_sel)?;
        patch.before_sel = before_sel;
        return Some(patch);
    }

    if pos.block > 0 {
        let prev_block = pos.block - 1;
        let prev_len = block_text_len(&doc.blocks[prev_block]);
        let range_sel = Selection::new(DocPos::new(prev_block, prev_len), pos);
        let mut patch = delete_selection(doc, range_sel)?;
        patch.before_sel = before_sel;
        return Some(patch);
    }

    None
}

/// Deletes forward by one grapheme cluster or one word, or merges with the next block.
pub fn delete_forward(doc: &mut Document, sel: Selection, word: bool) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    if !before_sel.is_collapsed() {
        return delete_selection(doc, before_sel);
    }

    let pos = before_sel.head;
    let text = doc.blocks[pos.block].plain_text();
    if pos.offset < text.len() {
        let target_offset = if word {
            next_word_boundary(&text, pos.offset)
        } else {
            next_grapheme(&text, pos.offset)
        };
        let range_sel = Selection::new(pos, DocPos::new(pos.block, target_offset));
        let mut patch = delete_selection(doc, range_sel)?;
        patch.before_sel = before_sel;
        return Some(patch);
    }

    if pos.block + 1 < doc.blocks.len() {
        let range_sel = Selection::new(pos, DocPos::new(pos.block + 1, 0));
        let mut patch = delete_selection(doc, range_sel)?;
        patch.before_sel = before_sel;
        return Some(patch);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_turkish_graphemes_and_word_boundaries() {
        let s = "İstanbul ışık çağında";
        let end = s.len();

        let p1 = prev_word_boundary(s, end);
        assert_eq!(&s[p1..], "çağında");

        let p2 = prev_word_boundary(s, p1);
        assert_eq!(&s[p2..p1], "ışık ");

        let p3 = prev_word_boundary(s, p2);
        assert_eq!(p3, 0);

        let n1 = next_word_boundary(s, 0);
        assert_eq!(&s[..n1], "İstanbul");

        let n2 = next_word_boundary(s, n1);
        assert_eq!(&s[..n2], "İstanbul ışık");

        let (ws, we) = word_range_at(s, p2 + 1);
        assert_eq!(&s[ws..we], "ışık");
    }

    #[test]
    fn enter_splits_title_into_body_and_backspace_merges_cleanly() {
        let mut doc = Document::from_title_and_plain_body("Başlık", "");
        let end_title = DocPos::new(0, "Başlık".len());

        let patch = insert_text(&mut doc, Selection::caret(end_title), "\nİçerik satırı").unwrap();
        assert_eq!(doc.blocks.len(), 2);
        assert_eq!(block_style(&doc.blocks[0]), TextStyle::Title);
        assert_eq!(block_style(&doc.blocks[1]), TextStyle::Body);
        assert_eq!(doc.blocks[1].plain_text(), "İçerik satırı");
        assert_eq!(
            patch.after_sel.head,
            DocPos::new(1, "İçerik satırı".len())
        );

        // Backspace at start of block 1 merges back into block 0.
        let merge_patch = backspace(&mut doc, Selection::caret(DocPos::new(1, 0)), false).unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.blocks[0].plain_text(), "Başlıkİçerik satırı");
        assert_eq!(merge_patch.after_sel.head, DocPos::new(0, "Başlık".len()));
    }

    #[test]
    fn rich_clipboard_preserves_inline_marks_across_copy_and_paste() {
        let mut doc = Document {
            schema_version: crate::DOCUMENT_SCHEMA_VERSION,
            blocks: vec![Block {
                id: BlockId::new(),
                kind: BlockKind::Paragraph {
                    style: TextStyle::Body,
                    spans: vec![
                        InlineSpan::plain("Normal "),
                        InlineSpan {
                            text: "Kalın".to_string(),
                            marks: MarkFlags::BOLD,
                            highlight: Some(HighlightColor::Yellow),
                            link: None,
                        },
                        InlineSpan::plain(" son"),
                    ],
                },
            }],
        };

        let sel = Selection::new(DocPos::new(0, 7), DocPos::new(0, 7 + "Kalın".len()));
        let frag = extract_selection_fragment(&doc, sel).unwrap();
        assert_eq!(frag.to_plain_text(), "Kalın");

        let end = doc_end(&doc);
        let _ = insert_text(&mut doc, Selection::caret(end), " ").unwrap();
        let end2 = doc_end(&doc);
        let _ = insert_rich_fragment(&mut doc, Selection::caret(end2), &frag).unwrap();

        let BlockKind::Paragraph { spans, .. } = &doc.blocks[0].kind else {
            panic!("expected paragraph");
        };
        assert_eq!(spans.last().unwrap().text, "Kalın");
        assert_eq!(spans.last().unwrap().marks, MarkFlags::BOLD);
        assert_eq!(spans.last().unwrap().highlight, Some(HighlightColor::Yellow));
    }

    #[test]
    fn multi_block_selection_delete_and_patch_reversal() {
        let mut doc = Document::from_title_and_plain_body("Line One", "Line Two\nLine Three");
        let snapshot = doc.clone();

        let sel = Selection::new(DocPos::new(0, 5), DocPos::new(2, 5));
        let patch = delete_selection(&mut doc, sel).unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.blocks[0].plain_text(), "Line Three");

        let restored_sel = patch.apply_backward(&mut doc);
        assert_eq!(restored_sel, sel);
        assert_eq!(doc.blocks.len(), snapshot.blocks.len());
        for (a, b) in doc.blocks.iter().zip(snapshot.blocks.iter()) {
            assert_eq!(a.plain_text(), b.plain_text());
        }
    }
}
