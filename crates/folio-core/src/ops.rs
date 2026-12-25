use unicode_segmentation::UnicodeSegmentation;

use crate::document::{
    Block, BlockId, BlockKind, Document, HighlightColor, InlineSpan, ListType, MarkFlags,
    TextStyle,
};
use crate::text::find_folded_matches;

/// Maximum indentation depth for nested list items.
pub const MAX_LIST_INDENT: u8 = 6;

/// Caret or selection endpoint within a [`Document`].
///
/// `offset` is always a valid UTF-8 byte boundary inside block `block`'s plain text
/// (or inside the active table cell's plain text when editing a table cell).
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

/// Snapshot of active block and inline formatting at the current caret or selection.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActiveFormatting {
    pub block_style: Option<TextStyle>,
    pub list_type: Option<ListType>,
    pub list_indent: u8,
    pub is_blockquote: bool,
    pub is_code_block: bool,
    pub is_divider: bool,
    pub is_table: bool,
    pub marks: MarkFlags,
    pub highlight: Option<HighlightColor>,
    pub link: Option<String>,
}

/// Location of an in-note search match (supports both normal blocks and table cells).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindMatch {
    pub block: usize,
    pub cell: Option<(usize, usize)>,
    pub start: usize,
    pub end: usize,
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
    pub before_cell: Option<(usize, usize)>,
    pub after_cell: Option<(usize, usize)>,
}

impl BlockPatch {
    pub fn new(
        start_block: usize,
        old_blocks: Vec<Block>,
        new_blocks: Vec<Block>,
        before_sel: Selection,
        after_sel: Selection,
    ) -> Self {
        Self {
            start_block,
            old_blocks,
            new_blocks,
            before_sel,
            after_sel,
            before_cell: None,
            after_cell: None,
        }
    }

    #[must_use]
    pub fn with_cells(
        mut self,
        before_cell: Option<(usize, usize)>,
        after_cell: Option<(usize, usize)>,
    ) -> Self {
        self.before_cell = before_cell;
        self.after_cell = after_cell;
        self
    }

    pub fn apply_forward(&self, doc: &mut Document) -> Selection {
        let end = (self.start_block + self.old_blocks.len()).min(doc.blocks.len());
        doc.blocks
            .splice(self.start_block..end, self.new_blocks.clone());
        ensure_non_empty(doc);
        clamp_selection_for_cell(doc, self.after_sel, self.after_cell)
    }

    pub fn apply_backward(&self, doc: &mut Document) -> Selection {
        let end = (self.start_block + self.new_blocks.len()).min(doc.blocks.len());
        doc.blocks
            .splice(self.start_block..end, self.old_blocks.clone());
        ensure_non_empty(doc);
        clamp_selection_for_cell(doc, self.before_sel, self.before_cell)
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
        BlockKind::Divider | BlockKind::Attachment { .. } => 0,
        _ => block.plain_text().len(),
    }
}

pub fn clamp_pos(doc: &Document, pos: DocPos) -> DocPos {
    clamp_pos_for_cell(doc, pos, None)
}

pub fn clamp_pos_for_cell(doc: &Document, pos: DocPos, cell: Option<(usize, usize)>) -> DocPos {
    if doc.blocks.is_empty() {
        return DocPos::new(0, 0);
    }
    let block_idx = pos.block.min(doc.blocks.len() - 1);
    if let (Some((row, col)), BlockKind::Table { rows, .. }) = (cell, &doc.blocks[block_idx].kind) {
        if let Some(cell_ref) = rows.get(row).and_then(|r| r.get(col)) {
            let text = spans_plain_text(&cell_ref.spans);
            let offset = clamp_to_char_boundary(&text, pos.offset);
            return DocPos::new(block_idx, offset);
        }
        return DocPos::new(block_idx, 0);
    }
    if matches!(
        doc.blocks[block_idx].kind,
        BlockKind::Divider | BlockKind::Attachment { .. }
    ) {
        return DocPos::new(block_idx, 0);
    }
    let text = doc.blocks[block_idx].plain_text();
    let offset = clamp_to_char_boundary(&text, pos.offset);
    DocPos::new(block_idx, offset)
}

pub fn clamp_selection(doc: &Document, sel: Selection) -> Selection {
    Selection::new(clamp_pos(doc, sel.anchor), clamp_pos(doc, sel.head))
}

pub fn clamp_selection_for_cell(
    doc: &Document,
    sel: Selection,
    cell: Option<(usize, usize)>,
) -> Selection {
    Selection::new(
        clamp_pos_for_cell(doc, sel.anchor, cell),
        clamp_pos_for_cell(doc, sel.head, cell),
    )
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
    let len = block_text_len(&doc.blocks[pos.block]);
    if pos.offset < len {
        let text = doc.blocks[pos.block].plain_text();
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
// Span-Preserving Helpers
// -----------------------------------------------------------------------------

pub(crate) fn spans_plain_text(spans: &[InlineSpan]) -> String {
    let cap: usize = spans.iter().map(|s| s.text.len()).sum();
    let mut out = String::with_capacity(cap);
    for s in spans {
        out.push_str(&s.text);
    }
    out
}

pub(crate) fn coalesce_spans(spans: Vec<InlineSpan>) -> Vec<InlineSpan> {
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

pub(crate) fn block_style(block: &Block) -> TextStyle {
    match &block.kind {
        BlockKind::Paragraph { style, .. } => *style,
        BlockKind::CodeBlock { .. } => TextStyle::Monospaced,
        _ => TextStyle::Body,
    }
}

pub(crate) fn block_spans_owned(block: &Block) -> Vec<InlineSpan> {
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
        BlockKind::Divider | BlockKind::Table { .. } | BlockKind::Attachment { .. } => Vec::new(),
        BlockKind::LinkCard { .. } => {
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

pub(crate) fn style_at_insertion(spans: &[InlineSpan], offset: usize) -> SpanStyle {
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

pub(crate) fn concat_spans(parts: impl IntoIterator<Item = Vec<InlineSpan>>) -> Vec<InlineSpan> {
    let mut combined = Vec::new();
    for part in parts {
        combined.extend(part);
    }
    coalesce_spans(combined)
}

pub(crate) fn transform_spans_range(
    spans: &[InlineSpan],
    start: usize,
    end: usize,
    mut f: impl FnMut(&mut InlineSpan),
) -> Vec<InlineSpan> {
    let total: usize = spans.iter().map(|s| s.text.len()).sum();
    let start = start.min(total);
    let end = end.min(total);
    if start >= end {
        return coalesce_spans(spans.to_vec());
    }
    let left = slice_spans(spans, 0, start);
    let mut mid = slice_spans(spans, start, end);
    let right = slice_spans(spans, end, total);
    for span in &mut mid {
        f(span);
    }
    concat_spans([left, mid, right])
}

fn continuation_style(style: TextStyle) -> TextStyle {
    match style {
        // Pressing Enter after a Title, Heading, or Subheading naturally transitions to Body.
        TextStyle::Title | TextStyle::Heading | TextStyle::Subheading => TextStyle::Body,
        other => other,
    }
}

pub(crate) fn make_paragraph(style: TextStyle, spans: Vec<InlineSpan>) -> Block {
    Block {
        id: BlockId::new(),
        kind: BlockKind::Paragraph {
            style,
            spans: coalesce_spans(spans),
        },
    }
}

/// Validates and normalizes user-entered URLs for clickable links.
///
/// Rejects control characters and unsafe schemes such as `javascript:` while allowing
/// `https://`, `http://`, and `mailto:` (automatically prepending `https://` to bare domains).
pub fn normalize_link_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
    {
        return Some(trimmed.to_string());
    }
    if lower.contains("://") || lower.starts_with("javascript:") || lower.starts_with("data:") {
        return None;
    }
    Some(format!("https://{trimmed}"))
}

// -----------------------------------------------------------------------------
// Formatting Inspection
// -----------------------------------------------------------------------------

fn spans_for_pos(
    doc: &Document,
    pos: DocPos,
    table_cell: Option<(usize, usize)>,
) -> Option<&[InlineSpan]> {
    let block = doc.blocks.get(pos.block)?;
    match &block.kind {
        BlockKind::Paragraph { spans, .. }
        | BlockKind::ListItem { spans, .. }
        | BlockKind::Blockquote { spans } => Some(spans.as_slice()),
        BlockKind::Table { rows, .. } => {
            let (r, c) = table_cell?;
            rows.get(r).and_then(|row| row.get(c)).map(|cell| cell.spans.as_slice())
        }
        _ => None,
    }
}

/// Returns the effective inline [`SpanStyle`] at a single document position (or table cell).
pub fn style_at_pos(doc: &Document, pos: DocPos, table_cell: Option<(usize, usize)>) -> SpanStyle {
    spans_for_pos(doc, pos, table_cell).map_or_default(|spans| style_at_insertion(spans, pos.offset))
}

/// If `pos` sits inside (or adjacent to) a linked span, returns `(start_byte, end_byte, url)`.
pub fn link_span_range_at(
    doc: &Document,
    pos: DocPos,
    table_cell: Option<(usize, usize)>,
) -> Option<(usize, usize, String)> {
    let spans = spans_for_pos(doc, pos, table_cell)?;
    let mut cursor = 0usize;
    for span in spans {
        let end = cursor + span.text.len();
        if let Some(ref url) = span.link
            && pos.offset >= cursor
            && pos.offset <= end
            && !span.text.is_empty()
        {
            return Some((cursor, end, url.clone()));
        }
        cursor = end;
    }
    None
}

/// Inspects active block style, list type, structured block kind, and inline formatting across `sel`.
pub fn inspect_formatting(
    doc: &Document,
    sel: Selection,
    table_cell: Option<(usize, usize)>,
) -> ActiveFormatting {
    if doc.blocks.is_empty() {
        return ActiveFormatting::default();
    }
    let sel = clamp_selection_for_cell(doc, sel, table_cell);
    let (start, end) = sel.ordered();
    let head_block = &doc.blocks[sel.head.block];

    let mut out = ActiveFormatting::default();
    match &head_block.kind {
        BlockKind::Paragraph { style, .. } => out.block_style = Some(*style),
        BlockKind::ListItem {
            list_type, indent, ..
        } => {
            out.list_type = Some(*list_type);
            out.list_indent = *indent;
        }
        BlockKind::Blockquote { .. } => out.is_blockquote = true,
        BlockKind::CodeBlock { .. } => out.is_code_block = true,
        BlockKind::Divider => out.is_divider = true,
        BlockKind::Table { .. } => out.is_table = true,
        BlockKind::Attachment { .. } | BlockKind::LinkCard { .. } => {}
    }

    if sel.is_collapsed() {
        let style = style_at_pos(doc, sel.head, table_cell);
        out.marks = style.marks;
        out.highlight = style.highlight;
        out.link = style.link;
        return out;
    }

    let selected_spans = collect_selected_spans(doc, start, end, table_cell);
    if selected_spans.is_empty() {
        let style = style_at_pos(doc, start, table_cell);
        out.marks = style.marks;
        out.highlight = style.highlight;
        out.link = style.link;
        return out;
    }

    let mut common_marks = MarkFlags::all();
    let first_hl = selected_spans[0].highlight;
    let mut same_hl = true;
    let first_link = selected_spans[0].link.as_deref();
    let mut same_link = true;

    for span in &selected_spans {
        common_marks &= span.marks;
        if span.highlight != first_hl {
            same_hl = false;
        }
        if span.link.as_deref() != first_link {
            same_link = false;
        }
    }

    out.marks = common_marks;
    out.highlight = if same_hl { first_hl } else { None };
    out.link = if same_link {
        first_link.map(ToString::to_string)
    } else {
        None
    };
    out
}

fn collect_selected_spans(
    doc: &Document,
    start: DocPos,
    end: DocPos,
    table_cell: Option<(usize, usize)>,
) -> Vec<InlineSpan> {
    if let (Some((row, col)), Some(BlockKind::Table { rows, .. })) = (
        table_cell,
        doc.blocks.get(start.block).map(|b| &b.kind),
    ) {
        if start.block == end.block
            && let Some(cell) = rows.get(row).and_then(|r| r.get(col))
        {
            return slice_spans(&cell.spans, start.offset, end.offset);
        }
        return Vec::new();
    }

    let mut out = Vec::new();
    for (rel, block) in doc.blocks[start.block..=end.block].iter().enumerate() {
        let b_idx = start.block + rel;
        let (BlockKind::Paragraph { spans, .. }
        | BlockKind::ListItem { spans, .. }
        | BlockKind::Blockquote { spans }) = &block.kind
        else {
            continue;
        };
        let len: usize = spans.iter().map(|s| s.text.len()).sum();
        let s0 = if b_idx == start.block { start.offset } else { 0 };
        let s1 = if b_idx == end.block { end.offset } else { len };
        out.extend(slice_spans(spans, s0, s1));
    }
    out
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

    let mut merged = if matches!(
        old_blocks[0].kind,
        BlockKind::Divider | BlockKind::Table { .. } | BlockKind::Attachment { .. }
    ) {
        make_paragraph(TextStyle::Body, Vec::new())
    } else {
        old_blocks[0].clone()
    };
    set_block_spans(&mut merged, concat_spans([left_spans, right_spans]));

    let new_blocks = vec![merged];
    let after_sel = Selection::caret(start);
    let patch = BlockPatch::new(start.block, old_blocks, new_blocks, before_sel, after_sel);
    patch.apply_forward(doc);
    Some(patch)
}

/// Inserts plain UTF-8 text (including newlines) at `sel`, preserving inline styling around the caret.
pub fn insert_text(doc: &mut Document, sel: Selection, raw_text: &str) -> Option<BlockPatch> {
    insert_text_styled(doc, sel, raw_text, None)
}

/// Inserts UTF-8 text at `sel`, using `override_style` when provided (for pending caret marks).
pub fn insert_text_styled(
    doc: &mut Document,
    sel: Selection,
    raw_text: &str,
    override_style: Option<&SpanStyle>,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    if raw_text.is_empty() && before_sel.is_collapsed() {
        return None;
    }

    let (start, end) = before_sel.ordered();

    // Typing when caret is collapsed on a Divider or Attachment inserts a Body paragraph after it.
    if before_sel.is_collapsed()
        && matches!(
            doc.blocks[start.block].kind,
            BlockKind::Divider | BlockKind::Attachment { .. }
        )
    {
        let normalized = raw_text.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<&str> = normalized.split('\n').collect();
        let style = override_style.cloned().unwrap_or_default();
        let old_blocks = vec![doc.blocks[start.block].clone()];
        let mut new_blocks = vec![old_blocks[0].clone()];
        for line in &lines {
            let spans = if line.is_empty() {
                Vec::new()
            } else {
                vec![InlineSpan {
                    text: (*line).to_string(),
                    marks: style.marks,
                    highlight: style.highlight,
                    link: style.link.clone(),
                }]
            };
            new_blocks.push(make_paragraph(TextStyle::Body, spans));
        }
        let after_pos = DocPos::new(start.block + lines.len(), lines.last().map_or(0, |l| l.len()));
        let patch = BlockPatch::new(
            start.block,
            old_blocks,
            new_blocks,
            before_sel,
            Selection::caret(after_pos),
        );
        patch.apply_forward(doc);
        return Some(patch);
    }

    // Never flatten a Table through generic block-level insert_text.
    if before_sel.is_collapsed() && matches!(doc.blocks[start.block].kind, BlockKind::Table { .. })
    {
        return None;
    }

    let normalized = raw_text.replace("\r\n", "\n").replace('\r', "\n");
    let old_blocks = doc.blocks[start.block..=end.block].to_vec();

    // Inside a CodeBlock, newlines stay inside the same CodeBlock as literal '\n'.
    if start.block == end.block
        && let BlockKind::CodeBlock { ref code, .. } = old_blocks[0].kind
    {
        let mut updated = old_blocks[0].clone();
        if let BlockKind::CodeBlock {
            code: ref mut dst, ..
        } = updated.kind
        {
            let mut next_code = String::with_capacity(code.len() + normalized.len());
            next_code.push_str(&code[..start.offset]);
            next_code.push_str(&normalized);
            next_code.push_str(&code[end.offset..]);
            *dst = next_code;
        }
        let after_pos = DocPos::new(start.block, start.offset + normalized.len());
        let patch = BlockPatch::new(
            start.block,
            old_blocks,
            vec![updated],
            before_sel,
            Selection::caret(after_pos),
        );
        patch.apply_forward(doc);
        return Some(patch);
    }

    let lines: Vec<&str> = normalized.split('\n').collect();

    let first_spans = block_spans_owned(&old_blocks[0]);
    let inherited = override_style
        .cloned()
        .unwrap_or_else(|| style_at_insertion(&first_spans, start.offset));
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
            blocks_out.push(make_continuation_block(&old_blocks[0], next_style, make_styled(mid)));
        }

        let last_line = lines[lines.len() - 1];
        let final_offset = last_line.len();
        blocks_out.push(make_continuation_block(
            &old_blocks[0],
            next_style,
            concat_spans([make_styled(last_line), right_spans]),
        ));

        let final_block = start.block + lines.len() - 1;
        (blocks_out, DocPos::new(final_block, final_offset))
    };

    let patch = BlockPatch::new(
        start.block,
        old_blocks,
        new_blocks,
        before_sel,
        Selection::caret(after_pos),
    );
    patch.apply_forward(doc);
    Some(patch)
}

fn make_continuation_block(
    template: &Block,
    paragraph_style: TextStyle,
    spans: Vec<InlineSpan>,
) -> Block {
    match &template.kind {
        BlockKind::ListItem {
            list_type, indent, ..
        } => Block {
            id: BlockId::new(),
            kind: BlockKind::ListItem {
                list_type: *list_type,
                indent: *indent,
                checked: (*list_type == ListType::Checklist).then_some(false),
                spans: coalesce_spans(spans),
            },
        },
        BlockKind::Blockquote { .. } => Block {
            id: BlockId::new(),
            kind: BlockKind::Blockquote {
                spans: coalesce_spans(spans),
            },
        },
        _ => make_paragraph(paragraph_style, spans),
    }
}

/// Smart `Enter` handler:
/// - Empty `ListItem`: outdents if `indent > 0`, otherwise exits the list into a `Body` paragraph.
/// - Non-empty `ListItem`: splits into a new `ListItem` of the same type/indent (unchecked for checklists).
/// - Empty `Blockquote`: exits into a `Body` paragraph.
/// - `CodeBlock`: inserts a literal `\n` (or exits when `exit_code == true`).
/// - `Divider`: inserts a new `Body` paragraph below.
pub fn insert_newline(doc: &mut Document, sel: Selection, exit_code: bool) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    let pos = before_sel.head;

    if before_sel.is_collapsed() {
        match &doc.blocks[pos.block].kind {
            BlockKind::ListItem {
                list_type,
                indent,
                checked,
                spans,
            } if spans.is_empty() => {
                let old_blocks = vec![doc.blocks[pos.block].clone()];
                let replacement = if *indent > 0 {
                    Block {
                        id: old_blocks[0].id,
                        kind: BlockKind::ListItem {
                            list_type: *list_type,
                            indent: *indent - 1,
                            checked: *checked,
                            spans: Vec::new(),
                        },
                    }
                } else {
                    Block {
                        id: old_blocks[0].id,
                        kind: BlockKind::Paragraph {
                            style: TextStyle::Body,
                            spans: Vec::new(),
                        },
                    }
                };
                let patch = BlockPatch::new(
                    pos.block,
                    old_blocks,
                    vec![replacement],
                    before_sel,
                    Selection::caret(DocPos::new(pos.block, 0)),
                );
                patch.apply_forward(doc);
                return Some(patch);
            }
            BlockKind::Blockquote { spans } if spans.is_empty() => {
                let old_blocks = vec![doc.blocks[pos.block].clone()];
                let replacement = Block {
                    id: old_blocks[0].id,
                    kind: BlockKind::Paragraph {
                        style: TextStyle::Body,
                        spans: Vec::new(),
                    },
                };
                let patch = BlockPatch::new(
                    pos.block,
                    old_blocks,
                    vec![replacement],
                    before_sel,
                    Selection::caret(DocPos::new(pos.block, 0)),
                );
                patch.apply_forward(doc);
                return Some(patch);
            }
            BlockKind::CodeBlock { code, .. } => {
                if exit_code || (pos.offset == code.len() && code.ends_with("\n\n")) {
                    let old_blocks = vec![doc.blocks[pos.block].clone()];
                    let mut trimmed_block = old_blocks[0].clone();
                    if !exit_code
                        && let BlockKind::CodeBlock {
                            code: ref mut dst, ..
                        } = trimmed_block.kind
                        && dst.ends_with("\n\n")
                    {
                        dst.truncate(dst.len() - 2);
                    }
                    let new_para = make_paragraph(TextStyle::Body, Vec::new());
                    let patch = BlockPatch::new(
                        pos.block,
                        old_blocks,
                        vec![trimmed_block, new_para],
                        before_sel,
                        Selection::caret(DocPos::new(pos.block + 1, 0)),
                    );
                    patch.apply_forward(doc);
                    return Some(patch);
                }
            }
            BlockKind::Divider | BlockKind::Attachment { .. } => {
                let old_blocks = vec![doc.blocks[pos.block].clone()];
                let new_para = make_paragraph(TextStyle::Body, Vec::new());
                let patch = BlockPatch::new(
                    pos.block,
                    old_blocks.clone(),
                    vec![old_blocks[0].clone(), new_para],
                    before_sel,
                    Selection::caret(DocPos::new(pos.block + 1, 0)),
                );
                patch.apply_forward(doc);
                return Some(patch);
            }
            _ => {}
        }
    }

    insert_text(doc, before_sel, "\n")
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
    if before_sel.is_collapsed()
        && matches!(
            doc.blocks[start.block].kind,
            BlockKind::Table { .. } | BlockKind::Attachment { .. }
        )
    {
        return None;
    }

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

    let patch = BlockPatch::new(
        start.block,
        old_blocks,
        new_blocks,
        before_sel,
        Selection::caret(after_pos),
    );
    patch.apply_forward(doc);
    Some(patch)
}

/// Deletes backward by one grapheme cluster or one word, outdents/exits structured blocks at
/// offset 0, removes dividers/attachments safely, or merges with the previous text block.
pub fn backspace(doc: &mut Document, sel: Selection, word: bool) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    if !before_sel.is_collapsed() {
        return delete_selection(doc, before_sel);
    }

    let pos = before_sel.head;

    // Deleting a Divider or Attachment directly removes it.
    if matches!(
        doc.blocks[pos.block].kind,
        BlockKind::Divider | BlockKind::Attachment { .. }
    ) {
        return remove_block_at(doc, pos.block, before_sel);
    }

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

    // At offset 0: smart outdent/unwrap for ListItem, Blockquote, and empty CodeBlock.
    match &doc.blocks[pos.block].kind {
        BlockKind::ListItem {
            list_type,
            indent,
            checked,
            spans,
        } => {
            let old_blocks = vec![doc.blocks[pos.block].clone()];
            let replacement = if *indent > 0 {
                Block {
                    id: old_blocks[0].id,
                    kind: BlockKind::ListItem {
                        list_type: *list_type,
                        indent: *indent - 1,
                        checked: *checked,
                        spans: spans.clone(),
                    },
                }
            } else {
                Block {
                    id: old_blocks[0].id,
                    kind: BlockKind::Paragraph {
                        style: TextStyle::Body,
                        spans: spans.clone(),
                    },
                }
            };
            let patch = BlockPatch::new(
                pos.block,
                old_blocks,
                vec![replacement],
                before_sel,
                Selection::caret(DocPos::new(pos.block, 0)),
            );
            patch.apply_forward(doc);
            return Some(patch);
        }
        BlockKind::Blockquote { spans } => {
            let old_blocks = vec![doc.blocks[pos.block].clone()];
            let replacement = Block {
                id: old_blocks[0].id,
                kind: BlockKind::Paragraph {
                    style: TextStyle::Body,
                    spans: spans.clone(),
                },
            };
            let patch = BlockPatch::new(
                pos.block,
                old_blocks,
                vec![replacement],
                before_sel,
                Selection::caret(DocPos::new(pos.block, 0)),
            );
            patch.apply_forward(doc);
            return Some(patch);
        }
        BlockKind::CodeBlock { code, .. } if code.is_empty() => {
            let old_blocks = vec![doc.blocks[pos.block].clone()];
            let replacement = Block {
                id: old_blocks[0].id,
                kind: BlockKind::Paragraph {
                    style: TextStyle::Body,
                    spans: Vec::new(),
                },
            };
            let patch = BlockPatch::new(
                pos.block,
                old_blocks,
                vec![replacement],
                before_sel,
                Selection::caret(DocPos::new(pos.block, 0)),
            );
            patch.apply_forward(doc);
            return Some(patch);
        }
        _ => {}
    }

    if pos.block > 0 {
        let prev_block = pos.block - 1;
        // If previous block is a Divider, delete the Divider cleanly instead of merging.
        if matches!(doc.blocks[prev_block].kind, BlockKind::Divider) {
            let old_blocks = vec![doc.blocks[prev_block].clone()];
            let patch = BlockPatch::new(
                prev_block,
                old_blocks,
                Vec::new(),
                before_sel,
                Selection::caret(DocPos::new(prev_block, 0)),
            );
            patch.apply_forward(doc);
            return Some(patch);
        }
        // Never flatten a Table or destroy an Attachment by backspacing from the paragraph below.
        if matches!(
            doc.blocks[prev_block].kind,
            BlockKind::Table { .. } | BlockKind::Attachment { .. }
        ) {
            return None;
        }
        let prev_len = block_text_len(&doc.blocks[prev_block]);
        let range_sel = Selection::new(DocPos::new(prev_block, prev_len), pos);
        let mut patch = delete_selection(doc, range_sel)?;
        patch.before_sel = before_sel;
        return Some(patch);
    }

    None
}

/// Deletes forward by one grapheme cluster or one word, removes dividers/attachments cleanly, or
/// merges with the next text block.
pub fn delete_forward(doc: &mut Document, sel: Selection, word: bool) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    if !before_sel.is_collapsed() {
        return delete_selection(doc, before_sel);
    }

    let pos = before_sel.head;

    if matches!(
        doc.blocks[pos.block].kind,
        BlockKind::Divider | BlockKind::Attachment { .. }
    ) {
        return remove_block_at(doc, pos.block, before_sel);
    }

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
        let next_block = pos.block + 1;
        if matches!(doc.blocks[next_block].kind, BlockKind::Divider) {
            let old_blocks = vec![doc.blocks[next_block].clone()];
            let patch = BlockPatch::new(next_block, old_blocks, Vec::new(), before_sel, before_sel);
            patch.apply_forward(doc);
            return Some(patch);
        }
        if matches!(
            doc.blocks[next_block].kind,
            BlockKind::Table { .. } | BlockKind::Attachment { .. }
        ) {
            return None;
        }
        let range_sel = Selection::new(pos, DocPos::new(next_block, 0));
        let mut patch = delete_selection(doc, range_sel)?;
        patch.before_sel = before_sel;
        return Some(patch);
    }

    None
}

fn remove_block_at(doc: &mut Document, idx: usize, before_sel: Selection) -> Option<BlockPatch> {
    if idx >= doc.blocks.len() {
        return None;
    }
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

// -----------------------------------------------------------------------------
// Phase 2B.1 — Block Styles, Inline Marks, Highlights & Links
// -----------------------------------------------------------------------------

/// Sets the [`TextStyle`] (`Title`, `Heading`, `Subheading`, `Body`, `Monospaced`) on every
/// text-capable block in `sel` (converting lists/blockquotes/codeblocks cleanly to styled paragraphs).
pub fn set_block_style(doc: &mut Document, sel: Selection, style: TextStyle) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    let (start, end) = before_sel.ordered();
    let old_blocks = doc.blocks[start.block..=end.block].to_vec();
    let mut new_blocks = old_blocks.clone();
    let mut changed = false;

    for block in &mut new_blocks {
        match &block.kind {
            BlockKind::Paragraph {
                style: cur, spans, ..
            } => {
                if *cur != style {
                    block.kind = BlockKind::Paragraph {
                        style,
                        spans: coalesce_spans(spans.clone()),
                    };
                    changed = true;
                }
            }
            BlockKind::ListItem { spans, .. } | BlockKind::Blockquote { spans } => {
                block.kind = BlockKind::Paragraph {
                    style,
                    spans: coalesce_spans(spans.clone()),
                };
                changed = true;
            }
            BlockKind::CodeBlock { code, .. } => {
                let spans = if code.is_empty() {
                    Vec::new()
                } else {
                    vec![InlineSpan::plain(code.clone())]
                };
                block.kind = BlockKind::Paragraph { style, spans };
                changed = true;
            }
            BlockKind::Divider
            | BlockKind::Table { .. }
            | BlockKind::Attachment { .. }
            | BlockKind::LinkCard { .. } => {}
        }
    }

    if !changed {
        return None;
    }

    let patch = BlockPatch::new(start.block, old_blocks, new_blocks, before_sel, before_sel);
    patch.apply_forward(doc);
    Some(patch)
}

/// Toggles an inline [`MarkFlags`] bit across a non-collapsed selection (including table cells).
///
/// If every non-empty span in the selection already carries `mark`, removes it; otherwise adds it.
/// Adjacent spans with identical styling are automatically coalesced.
pub fn toggle_inline_mark(
    doc: &mut Document,
    sel: Selection,
    mark: MarkFlags,
    table_cell: Option<(usize, usize)>,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection_for_cell(doc, sel, table_cell);
    if before_sel.is_collapsed() {
        return None;
    }
    let (start, end) = before_sel.ordered();
    let selected = collect_selected_spans(doc, start, end, table_cell);
    if selected.is_empty() {
        return None;
    }
    let all_have_mark = selected.iter().all(|s| s.marks.contains(mark));

    apply_span_transform(doc, before_sel, table_cell, |span| {
        if all_have_mark {
            span.marks.remove(mark);
        } else {
            span.marks.insert(mark);
        }
    })
}

/// Sets or clears a [`HighlightColor`] across a non-collapsed selection (including table cells).
pub fn set_highlight(
    doc: &mut Document,
    sel: Selection,
    color: Option<HighlightColor>,
    table_cell: Option<(usize, usize)>,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection_for_cell(doc, sel, table_cell);
    if before_sel.is_collapsed() {
        return None;
    }

    apply_span_transform(doc, before_sel, table_cell, |span| {
        span.highlight = color;
    })
}

/// Sets, updates, or removes a hyperlink URL at `sel` (supporting both normal blocks and table cells).
///
/// - When `sel` is non-collapsed: applies `url` (or removes when `None`) across the selected text.
/// - When `sel` is collapsed inside an existing link: updates/removes that entire link span.
/// - When `sel` is collapsed outside a link and `url` is `Some`: inserts a linked span using
///   `display_text` (defaulting to the URL itself).
pub fn set_link(
    doc: &mut Document,
    sel: Selection,
    raw_url: Option<&str>,
    display_text: Option<&str>,
    table_cell: Option<(usize, usize)>,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection_for_cell(doc, sel, table_cell);
    let normalized_url = raw_url.and_then(normalize_link_url);

    if !before_sel.is_collapsed() {
        return apply_span_transform(doc, before_sel, table_cell, |span| {
            span.link.clone_from(&normalized_url);
        });
    }

    let pos = before_sel.head;
    if let Some((ls, le, _)) = link_span_range_at(doc, pos, table_cell) {
        let range_sel = Selection::new(DocPos::new(pos.block, ls), DocPos::new(pos.block, le));
        // If user also supplied replacement display text while editing a link, update text + URL.
        if let Some(label) = display_text.map(str::trim).filter(|s| !s.is_empty())
            && normalized_url.is_some()
        {
            return replace_span_range_in_block(
                doc,
                pos.block,
                table_cell,
                ls,
                le,
                label,
                |base| SpanStyle {
                    marks: base.marks,
                    highlight: base.highlight,
                    link: normalized_url.clone(),
                },
                before_sel,
            );
        }
        let mut patch = apply_span_transform(doc, range_sel, table_cell, |span| {
            span.link.clone_from(&normalized_url);
        })?;
        patch.before_sel = before_sel;
        patch.after_sel = before_sel;
        return Some(patch);
    }

    let url = normalized_url?;
    let label = display_text
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(url.as_str());
    replace_span_range_in_block(
        doc,
        pos.block,
        table_cell,
        pos.offset,
        pos.offset,
        label,
        |base| SpanStyle {
            marks: base.marks,
            highlight: base.highlight,
            link: Some(url.clone()),
        },
        before_sel,
    )
}

fn apply_span_transform(
    doc: &mut Document,
    before_sel: Selection,
    table_cell: Option<(usize, usize)>,
    mut f: impl FnMut(&mut InlineSpan),
) -> Option<BlockPatch> {
    let (start, end) = before_sel.ordered();

    // Table cell isolated transform.
    if let Some((row, col)) = table_cell {
        if start.block != end.block {
            return None;
        }
        let old_blocks = vec![doc.blocks[start.block].clone()];
        let mut updated = old_blocks[0].clone();
        let BlockKind::Table { ref mut rows, .. } = updated.kind else {
            return None;
        };
        let cell = rows.get_mut(row).and_then(|r| r.get_mut(col))?;
        let next_spans = transform_spans_range(&cell.spans, start.offset, end.offset, &mut f);
        if next_spans == cell.spans {
            return None;
        }
        cell.spans = next_spans;
        let patch = BlockPatch::new(
            start.block,
            old_blocks,
            vec![updated],
            before_sel,
            before_sel,
        )
        .with_cells(table_cell, table_cell);
        patch.apply_forward(doc);
        return Some(patch);
    }

    let old_blocks = doc.blocks[start.block..=end.block].to_vec();
    let mut new_blocks = old_blocks.clone();
    let mut changed = false;

    for (rel, block) in new_blocks.iter_mut().enumerate() {
        let b_idx = start.block + rel;
        let (BlockKind::Paragraph { spans, .. }
        | BlockKind::ListItem { spans, .. }
        | BlockKind::Blockquote { spans }) = &mut block.kind
        else {
            continue;
        };
        let len: usize = spans.iter().map(|s| s.text.len()).sum();
        let s0 = if b_idx == start.block { start.offset } else { 0 };
        let s1 = if b_idx == end.block { end.offset } else { len };
        if s0 >= s1 {
            continue;
        }
        let next = transform_spans_range(spans, s0, s1, &mut f);
        if next != *spans {
            *spans = next;
            changed = true;
        }
    }

    if !changed {
        return None;
    }

    let patch = BlockPatch::new(start.block, old_blocks, new_blocks, before_sel, before_sel);
    patch.apply_forward(doc);
    Some(patch)
}

#[allow(clippy::too_many_arguments)]
fn replace_span_range_in_block(
    doc: &mut Document,
    block_idx: usize,
    table_cell: Option<(usize, usize)>,
    start: usize,
    end: usize,
    replacement: &str,
    build_style: impl FnOnce(&SpanStyle) -> SpanStyle,
    before_sel: Selection,
) -> Option<BlockPatch> {
    if block_idx >= doc.blocks.len() {
        return None;
    }
    let old_blocks = vec![doc.blocks[block_idx].clone()];
    let mut updated = old_blocks[0].clone();

    if let Some((row, col)) = table_cell {
        let BlockKind::Table { ref mut rows, .. } = updated.kind else {
            return None;
        };
        let cell = rows.get_mut(row).and_then(|r| r.get_mut(col))?;
        let total: usize = cell.spans.iter().map(|s| s.text.len()).sum();
        let s0 = start.min(total);
        let s1 = end.min(total);
        let base = style_at_insertion(&cell.spans, s0);
        let style = build_style(&base);
        let left = slice_spans(&cell.spans, 0, s0);
        let right = slice_spans(&cell.spans, s1, total);
        let mid = if replacement.is_empty() {
            Vec::new()
        } else {
            vec![InlineSpan {
                text: replacement.to_string(),
                marks: style.marks,
                highlight: style.highlight,
                link: style.link,
            }]
        };
        cell.spans = concat_spans([left, mid, right]);
        let after_sel = Selection::caret(DocPos::new(block_idx, s0 + replacement.len()));
        let patch = BlockPatch::new(block_idx, old_blocks, vec![updated], before_sel, after_sel)
            .with_cells(table_cell, table_cell);
        patch.apply_forward(doc);
        return Some(patch);
    }

    match &mut updated.kind {
        BlockKind::Paragraph { spans, .. }
        | BlockKind::ListItem { spans, .. }
        | BlockKind::Blockquote { spans } => {
            let total: usize = spans.iter().map(|s| s.text.len()).sum();
            let s0 = start.min(total);
            let s1 = end.min(total);
            let base = style_at_insertion(spans, s0);
            let style = build_style(&base);
            let left = slice_spans(spans, 0, s0);
            let right = slice_spans(spans, s1, total);
            let mid = if replacement.is_empty() {
                Vec::new()
            } else {
                vec![InlineSpan {
                    text: replacement.to_string(),
                    marks: style.marks,
                    highlight: style.highlight,
                    link: style.link,
                }]
            };
            *spans = concat_spans([left, mid, right]);
        }
        BlockKind::CodeBlock { code, .. } => {
            let s0 = clamp_to_char_boundary(code, start);
            let s1 = clamp_to_char_boundary(code, end);
            let mut next = String::with_capacity(code.len() + replacement.len());
            next.push_str(&code[..s0]);
            next.push_str(replacement);
            next.push_str(&code[s1..]);
            *code = next;
        }
        _ => return None,
    }

    let after_sel = Selection::caret(DocPos::new(block_idx, start + replacement.len()));
    let patch = BlockPatch::new(block_idx, old_blocks, vec![updated], before_sel, after_sel);
    patch.apply_forward(doc);
    Some(patch)
}

// -----------------------------------------------------------------------------
// Phase 2B.2 — Lists & Interactive Checklists
// -----------------------------------------------------------------------------

/// Toggles the requested [`ListType`] across all text-capable blocks in `sel`.
///
/// If every targeted block is already a list item of `list_type`, unwraps them back to
/// `Paragraph(Body)`. Otherwise converts them to `ListItem { list_type, .. }`.
pub fn toggle_list_type(doc: &mut Document, sel: Selection, list_type: ListType) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    let (start, end) = before_sel.ordered();
    let old_blocks = doc.blocks[start.block..=end.block].to_vec();

    let convertible_count = old_blocks
        .iter()
        .filter(|b| {
            matches!(
                b.kind,
                BlockKind::Paragraph { .. }
                    | BlockKind::ListItem { .. }
                    | BlockKind::Blockquote { .. }
                    | BlockKind::CodeBlock { .. }
            )
        })
        .count();
    if convertible_count == 0 {
        return None;
    }

    let all_same_list = old_blocks.iter().all(|b| {
        matches!(
            b.kind,
            BlockKind::ListItem { list_type: lt, .. } if lt == list_type
        ) || matches!(
            b.kind,
            BlockKind::Divider
                | BlockKind::Table { .. }
                | BlockKind::Attachment { .. }
                | BlockKind::LinkCard { .. }
        )
    });

    let mut new_blocks = old_blocks.clone();
    for block in &mut new_blocks {
        if all_same_list {
            if let BlockKind::ListItem { spans, .. } = &block.kind {
                block.kind = BlockKind::Paragraph {
                    style: TextStyle::Body,
                    spans: coalesce_spans(spans.clone()),
                };
            }
        } else {
            let (indent, checked, spans) = match &block.kind {
                BlockKind::ListItem {
                    indent,
                    checked,
                    spans,
                    ..
                } => (
                    *indent,
                    if list_type == ListType::Checklist {
                        Some(checked.unwrap_or(false))
                    } else {
                        None
                    },
                    spans.clone(),
                ),
                BlockKind::Paragraph { spans, .. } | BlockKind::Blockquote { spans } => (
                    0,
                    (list_type == ListType::Checklist).then_some(false),
                    spans.clone(),
                ),
                BlockKind::CodeBlock { code, .. } => (
                    0,
                    (list_type == ListType::Checklist).then_some(false),
                    if code.is_empty() {
                        Vec::new()
                    } else {
                        vec![InlineSpan::plain(code.clone())]
                    },
                ),
                _ => continue,
            };
            block.kind = BlockKind::ListItem {
                list_type,
                indent,
                checked,
                spans: coalesce_spans(spans),
            };
        }
    }

    let patch = BlockPatch::new(start.block, old_blocks, new_blocks, before_sel, before_sel);
    patch.apply_forward(doc);
    Some(patch)
}

/// Indents (`delta > 0`) or outdents (`delta < 0`) every `ListItem` inside `sel`.
pub fn indent_list_items(doc: &mut Document, sel: Selection, delta: i8) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    let (start, end) = before_sel.ordered();
    let old_blocks = doc.blocks[start.block..=end.block].to_vec();
    let mut new_blocks = old_blocks.clone();
    let mut changed = false;

    for block in &mut new_blocks {
        if let BlockKind::ListItem {
            ref mut indent, ..
        } = block.kind
        {
            let next = if delta >= 0 {
                indent.saturating_add(delta as u8).min(MAX_LIST_INDENT)
            } else {
                indent.saturating_sub(delta.unsigned_abs())
            };
            if next != *indent {
                *indent = next;
                changed = true;
            }
        }
    }

    if !changed {
        return None;
    }

    let patch = BlockPatch::new(start.block, old_blocks, new_blocks, before_sel, before_sel);
    patch.apply_forward(doc);
    Some(patch)
}

/// Toggles a checklist item's checked state at `block_idx`, optionally sorting checked items
/// stably to the bottom of the contiguous checklist run as a single undoable [`BlockPatch`].
pub fn toggle_checklist_item(
    doc: &mut Document,
    block_idx: usize,
    auto_sort: bool,
    current_sel: Selection,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    if block_idx >= doc.blocks.len() {
        return None;
    }
    if !matches!(
        doc.blocks[block_idx].kind,
        BlockKind::ListItem {
            list_type: ListType::Checklist,
            ..
        }
    ) {
        return None;
    }

    let before_sel = clamp_selection(doc, current_sel);
    let (run_start, run_end) = if auto_sort {
        checklist_run_bounds(doc, block_idx)
    } else {
        (block_idx, block_idx + 1)
    };

    let old_blocks = doc.blocks[run_start..run_end].to_vec();
    let mut new_blocks = old_blocks.clone();
    let target_rel = block_idx - run_start;
    let target_id = new_blocks[target_rel].id;

    if let BlockKind::ListItem {
        ref mut checked, ..
    } = new_blocks[target_rel].kind
    {
        *checked = Some(!checked.unwrap_or(false));
    }

    let mut after_sel = before_sel;
    if auto_sort {
        let caret_in_run_id = if before_sel.head.block >= run_start && before_sel.head.block < run_end
        {
            Some(old_blocks[before_sel.head.block - run_start].id)
        } else {
            None
        };
        let _ = sort_checklist_slice(&mut new_blocks);
        if let Some(cid) = caret_in_run_id
            && let Some(new_rel) = new_blocks.iter().position(|b| b.id == cid)
        {
            let new_block_idx = run_start + new_rel;
            let len = block_text_len(&new_blocks[new_rel]);
            after_sel = Selection::caret(DocPos::new(new_block_idx, before_sel.head.offset.min(len)));
        } else if let Some(new_rel) = new_blocks.iter().position(|b| b.id == target_id)
            && before_sel.head.block == block_idx
        {
            let new_block_idx = run_start + new_rel;
            let len = block_text_len(&new_blocks[new_rel]);
            after_sel = Selection::caret(DocPos::new(new_block_idx, before_sel.head.offset.min(len)));
        }
    }

    let patch = BlockPatch::new(run_start, old_blocks, new_blocks, before_sel, after_sel);
    patch.apply_forward(doc);
    Some(patch)
}

/// Sorts all contiguous checklist runs in `doc` so checked items move to the bottom of each run.
pub fn sort_all_checklists(doc: &mut Document, current_sel: Selection) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, current_sel);
    let old_blocks = doc.blocks.clone();
    let mut new_blocks = old_blocks.clone();
    let caret_id = old_blocks.get(before_sel.head.block).map(|b| b.id);

    let mut changed = false;
    let mut i = 0usize;
    while i < new_blocks.len() {
        if is_checklist_block(&new_blocks[i]) {
            let start = i;
            while i < new_blocks.len() && is_checklist_block(&new_blocks[i]) {
                i += 1;
            }
            if sort_checklist_slice(&mut new_blocks[start..i]) {
                changed = true;
            }
        } else {
            i += 1;
        }
    }

    if !changed {
        return None;
    }

    let after_sel = caret_id
        .and_then(|cid| new_blocks.iter().position(|b| b.id == cid))
        .map_or(before_sel, |new_idx| {
            let len = block_text_len(&new_blocks[new_idx]);
            Selection::caret(DocPos::new(new_idx, before_sel.head.offset.min(len)))
        });

    let patch = BlockPatch::new(0, old_blocks, new_blocks, before_sel, after_sel);
    patch.apply_forward(doc);
    Some(patch)
}

fn is_checklist_block(block: &Block) -> bool {
    matches!(
        block.kind,
        BlockKind::ListItem {
            list_type: ListType::Checklist,
            ..
        }
    )
}

fn checklist_run_bounds(doc: &Document, idx: usize) -> (usize, usize) {
    let mut start = idx;
    while start > 0 && is_checklist_block(&doc.blocks[start - 1]) {
        start -= 1;
    }
    let mut end = idx + 1;
    while end < doc.blocks.len() && is_checklist_block(&doc.blocks[end]) {
        end += 1;
    }
    (start, end)
}

/// Stably partitions a contiguous checklist slice so unchecked top-level items precede checked ones,
/// keeping nested child checklist items attached to their parent item.
fn sort_checklist_slice(slice: &mut [Block]) -> bool {
    if slice.len() <= 1 {
        return false;
    }
    let min_indent = slice
        .iter()
        .filter_map(|b| match b.kind {
            BlockKind::ListItem { indent, .. } => Some(indent),
            _ => None,
        })
        .min()
        .unwrap_or(0);

    let mut groups: Vec<(bool, Vec<Block>)> = Vec::new();
    for block in slice.iter() {
        let (indent, is_checked) = match block.kind {
            BlockKind::ListItem {
                indent, checked, ..
            } => (indent, checked == Some(true)),
            _ => (min_indent, false),
        };
        if indent == min_indent || groups.is_empty() {
            groups.push((is_checked, vec![block.clone()]));
        } else if let Some(last) = groups.last_mut() {
            last.1.push(block.clone());
        }
    }

    let mut reordered: Vec<Block> = Vec::with_capacity(slice.len());
    for (checked, grp) in &groups {
        if !checked {
            reordered.extend(grp.iter().cloned());
        }
    }
    for (checked, grp) in &groups {
        if *checked {
            reordered.extend(grp.iter().cloned());
        }
    }

    let changed = slice
        .iter()
        .zip(reordered.iter())
        .any(|(a, b)| a.id != b.id);
    if changed {
        slice.clone_from_slice(&reordered);
    }
    changed
}

// -----------------------------------------------------------------------------
// Phase 2B.3 — Structured Blocks (Blockquote, CodeBlock, Divider)
// -----------------------------------------------------------------------------

/// Toggles `Blockquote` across all text-capable blocks in `sel`.
pub fn toggle_blockquote(doc: &mut Document, sel: Selection) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    let (start, end) = before_sel.ordered();
    let old_blocks = doc.blocks[start.block..=end.block].to_vec();

    let convertible = old_blocks.iter().any(|b| {
        matches!(
            b.kind,
            BlockKind::Paragraph { .. }
                | BlockKind::ListItem { .. }
                | BlockKind::Blockquote { .. }
                | BlockKind::CodeBlock { .. }
        )
    });
    if !convertible {
        return None;
    }

    let all_quotes = old_blocks.iter().all(|b| {
        matches!(
            b.kind,
            BlockKind::Blockquote { .. }
                | BlockKind::Divider
                | BlockKind::Table { .. }
                | BlockKind::Attachment { .. }
                | BlockKind::LinkCard { .. }
        )
    });

    let mut new_blocks = old_blocks.clone();
    for block in &mut new_blocks {
        if all_quotes {
            if let BlockKind::Blockquote { spans } = &block.kind {
                block.kind = BlockKind::Paragraph {
                    style: TextStyle::Body,
                    spans: coalesce_spans(spans.clone()),
                };
            }
        } else {
            let spans = match &block.kind {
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
                _ => continue,
            };
            block.kind = BlockKind::Blockquote {
                spans: coalesce_spans(spans),
            };
        }
    }

    let patch = BlockPatch::new(start.block, old_blocks, new_blocks, before_sel, before_sel);
    patch.apply_forward(doc);
    Some(patch)
}

/// Toggles `CodeBlock` for the selected block(s).
///
/// - When selecting a single `CodeBlock`: unwraps it into `Paragraph(Body)` block(s).
/// - Otherwise: merges the selected text blocks into a single `CodeBlock` joined by `\n`.
pub fn toggle_code_block(
    doc: &mut Document,
    sel: Selection,
    language: Option<String>,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    let (start, end) = before_sel.ordered();
    let old_blocks = doc.blocks[start.block..=end.block].to_vec();

    if old_blocks.len() == 1
        && let BlockKind::CodeBlock { ref code, .. } = old_blocks[0].kind
    {
        let mut new_blocks = Vec::new();
        for (i, line) in code.split('\n').enumerate() {
            let id = if i == 0 {
                old_blocks[0].id
            } else {
                BlockId::new()
            };
            let spans = if line.is_empty() {
                Vec::new()
            } else {
                vec![InlineSpan::plain(line)]
            };
            new_blocks.push(Block {
                id,
                kind: BlockKind::Paragraph {
                    style: TextStyle::Body,
                    spans,
                },
            });
        }
        let after_sel = Selection::caret(DocPos::new(start.block, 0));
        let patch = BlockPatch::new(start.block, old_blocks, new_blocks, before_sel, after_sel);
        patch.apply_forward(doc);
        return Some(patch);
    }

    if old_blocks.len() == 1
        && matches!(
            old_blocks[0].kind,
            BlockKind::Divider | BlockKind::Table { .. } | BlockKind::Attachment { .. }
        )
    {
        let code_block = Block {
            id: BlockId::new(),
            kind: BlockKind::CodeBlock {
                language,
                code: String::new(),
            },
        };
        let insert_idx = start.block + 1;
        let patch = BlockPatch::new(
            insert_idx,
            Vec::new(),
            vec![code_block],
            before_sel,
            Selection::caret(DocPos::new(insert_idx, 0)),
        );
        patch.apply_forward(doc);
        return Some(patch);
    }

    let joined = old_blocks
        .iter()
        .map(Block::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    let end_off = joined.len();
    let code_block = Block {
        id: old_blocks[0].id,
        kind: BlockKind::CodeBlock {
            language,
            code: joined,
        },
    };
    let patch = BlockPatch::new(
        start.block,
        old_blocks,
        vec![code_block],
        before_sel,
        Selection::caret(DocPos::new(start.block, end_off)),
    );
    patch.apply_forward(doc);
    Some(patch)
}

/// Outdents up to 4 leading spaces on the current line of a `CodeBlock` (for `Shift+Tab`).
pub fn outdent_code_block_line(doc: &mut Document, sel: Selection) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    let pos = before_sel.head;
    let BlockKind::CodeBlock { ref code, .. } = doc.blocks[pos.block].kind else {
        return None;
    };

    let line_start = code[..pos.offset].rfind('\n').map_or(0, |idx| idx + 1);
    let spaces = code[line_start..]
        .bytes()
        .take(4)
        .take_while(|&b| b == b' ')
        .count();
    if spaces == 0 {
        return None;
    }

    let old_blocks = vec![doc.blocks[pos.block].clone()];
    let mut updated = old_blocks[0].clone();
    if let BlockKind::CodeBlock {
        code: ref mut dst, ..
    } = updated.kind
    {
        dst.drain(line_start..line_start + spaces);
    }

    let shift_pos = |p: DocPos| -> DocPos {
        if p.block == pos.block && p.offset > line_start {
            DocPos::new(p.block, p.offset.saturating_sub(spaces).max(line_start))
        } else {
            p
        }
    };
    let after_sel = Selection::new(shift_pos(before_sel.anchor), shift_pos(before_sel.head));
    let patch = BlockPatch::new(pos.block, old_blocks, vec![updated], before_sel, after_sel);
    patch.apply_forward(doc);
    Some(patch)
}

/// Inserts a horizontal [`BlockKind::Divider`] at the current position and moves the caret
/// into the `Body` paragraph immediately following it.
pub fn insert_divider(doc: &mut Document, sel: Selection) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection(doc, sel);
    let block_idx = before_sel.head.block;

    let divider = Block {
        id: BlockId::new(),
        kind: BlockKind::Divider,
    };

    // If on an empty Body paragraph (and not the Title at block 0), replace it with Divider + Body.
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
        let mut inserted = vec![divider];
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
        let mut inserted = vec![divider];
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

// -----------------------------------------------------------------------------
// Phase 2B.4 — In-Note Find & Replace (Turkish/Unicode-safe)
// -----------------------------------------------------------------------------

/// Finds all matches of `query` across all text blocks and table cells in `doc` using
/// [`find_folded_matches`] (`fold_for_search` semantics: Turkish `İ`/`i`/`I`/`ı` & accent safe).
pub fn find_all_matches(doc: &Document, query: &str) -> Vec<FindMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for (b_idx, block) in doc.blocks.iter().enumerate() {
        match &block.kind {
            BlockKind::Paragraph { spans, .. }
            | BlockKind::ListItem { spans, .. }
            | BlockKind::Blockquote { spans } => {
                let text = spans_plain_text(spans);
                for range in find_folded_matches(&text, query) {
                    matches.push(FindMatch {
                        block: b_idx,
                        cell: None,
                        start: range.start,
                        end: range.end,
                    });
                }
            }
            BlockKind::CodeBlock { code, .. } => {
                for range in find_folded_matches(code, query) {
                    matches.push(FindMatch {
                        block: b_idx,
                        cell: None,
                        start: range.start,
                        end: range.end,
                    });
                }
            }
            BlockKind::Table { rows, .. } => {
                for (r_idx, row) in rows.iter().enumerate() {
                    for (c_idx, cell) in row.iter().enumerate() {
                        let text = spans_plain_text(&cell.spans);
                        for range in find_folded_matches(&text, query) {
                            matches.push(FindMatch {
                                block: b_idx,
                                cell: Some((r_idx, c_idx)),
                                start: range.start,
                                end: range.end,
                            });
                        }
                    }
                }
            }
            BlockKind::Divider | BlockKind::Attachment { .. } | BlockKind::LinkCard { .. } => {}
        }
    }
    matches
}

/// Replaces a single [`FindMatch`] with `replacement`, preserving inline styling at the match start,
/// and returns a reversible [`BlockPatch`].
pub fn replace_match(
    doc: &mut Document,
    m: FindMatch,
    replacement: &str,
    before_sel: Selection,
    before_cell: Option<(usize, usize)>,
) -> Option<BlockPatch> {
    ensure_non_empty(doc);
    let before_sel = clamp_selection_for_cell(doc, before_sel, before_cell);
    let mut patch = replace_span_range_in_block(
        doc,
        m.block,
        m.cell,
        m.start,
        m.end,
        replacement,
        Clone::clone,
        before_sel,
    )?;
    patch.before_cell = before_cell;
    patch.after_cell = m.cell;
    Some(patch)
}

/// Replaces every occurrence of `query` in `doc` with `replacement` as a single undoable
/// [`BlockPatch`], returning `(patch, replaced_count)`.
pub fn replace_all_matches(
    doc: &mut Document,
    query: &str,
    replacement: &str,
    before_sel: Selection,
    before_cell: Option<(usize, usize)>,
) -> Option<(BlockPatch, usize)> {
    ensure_non_empty(doc);
    let matches = find_all_matches(doc, query);
    if matches.is_empty() {
        return None;
    }

    let before_sel = clamp_selection_for_cell(doc, before_sel, before_cell);
    let min_block = matches.iter().map(|m| m.block).min()?;
    let max_block = matches.iter().map(|m| m.block).max()?;
    let old_blocks = doc.blocks[min_block..=max_block].to_vec();
    let mut new_blocks = old_blocks.clone();

    // Apply replacements in reverse order so earlier byte offsets within each block/cell stay valid.
    for m in matches.iter().rev() {
        let block = &mut new_blocks[m.block - min_block];
        match (&mut block.kind, m.cell) {
            (
                BlockKind::Paragraph { spans, .. }
                | BlockKind::ListItem { spans, .. }
                | BlockKind::Blockquote { spans },
                None,
            ) => {
                replace_in_spans(spans, m.start, m.end, replacement);
            }
            (BlockKind::CodeBlock { code, .. }, None) => {
                let s0 = clamp_to_char_boundary(code, m.start);
                let s1 = clamp_to_char_boundary(code, m.end);
                code.replace_range(s0..s1, replacement);
            }
            (BlockKind::Table { rows, .. }, Some((r, c))) => {
                if let Some(cell) = rows.get_mut(r).and_then(|row| row.get_mut(c)) {
                    replace_in_spans(&mut cell.spans, m.start, m.end, replacement);
                }
            }
            _ => {}
        }
    }

    let last = matches.last().copied()?;
    let after_sel = Selection::caret(DocPos::new(last.block, last.start + replacement.len()));
    let patch = BlockPatch::new(min_block, old_blocks, new_blocks, before_sel, after_sel)
        .with_cells(before_cell, last.cell);
    patch.apply_forward(doc);
    Some((patch, matches.len()))
}

fn replace_in_spans(spans: &mut Vec<InlineSpan>, start: usize, end: usize, replacement: &str) {
    let total: usize = spans.iter().map(|s| s.text.len()).sum();
    let s0 = start.min(total);
    let s1 = end.min(total);
    let style = style_at_insertion(spans, s0);
    let left = slice_spans(spans, 0, s0);
    let right = slice_spans(spans, s1, total);
    let mid = if replacement.is_empty() {
        Vec::new()
    } else {
        vec![InlineSpan {
            text: replacement.to_string(),
            marks: style.marks,
            highlight: style.highlight,
            link: style.link,
        }]
    };
    *spans = concat_spans([left, mid, right]);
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

    #[test]
    fn block_styles_inline_marks_highlights_links_and_span_merging_with_undo() {
        let mut doc = Document::from_title_and_plain_body("Başlık", "Merhaba dünya");
        let mut history = crate::UndoHistory::new();
        let now = std::time::Instant::now();

        // Change Body -> Heading -> Subheading -> Monospaced -> Body.
        let p_head = set_block_style(&mut doc, Selection::caret(DocPos::new(1, 0)), TextStyle::Heading).unwrap();
        assert_eq!(block_style(&doc.blocks[1]), TextStyle::Heading);
        history.push(p_head, crate::EditKind::Discrete, now);

        // Apply Bold to "Merhaba", then Bold to " dünya" -> spans must merge into ONE bold span!
        let sel_left = Selection::new(DocPos::new(1, 0), DocPos::new(1, "Merhaba".len()));
        let p_b1 = toggle_inline_mark(&mut doc, sel_left, MarkFlags::BOLD, None).unwrap();
        history.push(p_b1, crate::EditKind::Discrete, now);

        let sel_right = Selection::new(
            DocPos::new(1, "Merhaba".len()),
            DocPos::new(1, "Merhaba dünya".len()),
        );
        let p_b2 = toggle_inline_mark(&mut doc, sel_right, MarkFlags::BOLD, None).unwrap();
        history.push(p_b2, crate::EditKind::Discrete, now);

        let BlockKind::Paragraph { spans, .. } = &doc.blocks[1].kind else {
            panic!("expected paragraph");
        };
        assert_eq!(spans.len(), 1, "adjacent identical bold spans must merge");
        assert_eq!(spans[0].text, "Merhaba dünya");
        assert_eq!(spans[0].marks, MarkFlags::BOLD);

        // Toggle Bold again across whole line removes it.
        let sel_all_line = Selection::new(DocPos::new(1, 0), DocPos::new(1, "Merhaba dünya".len()));
        let p_unbold = toggle_inline_mark(&mut doc, sel_all_line, MarkFlags::BOLD, None).unwrap();
        history.push(p_unbold, crate::EditKind::Discrete, now);
        assert_eq!(inspect_formatting(&doc, sel_all_line, None).marks, MarkFlags::empty());

        // Highlight & link on "dünya", verify inspect + link_span_range_at + undo.
        let sel_word = Selection::new(
            DocPos::new(1, "Merhaba ".len()),
            DocPos::new(1, "Merhaba dünya".len()),
        );
        let p_hl = set_highlight(&mut doc, sel_word, Some(HighlightColor::Blue), None).unwrap();
        history.push(p_hl, crate::EditKind::Discrete, now);
        let p_link = set_link(&mut doc, sel_word, Some("folio.app"), None, None).unwrap();
        history.push(p_link, crate::EditKind::Discrete, now);

        let found_link = link_span_range_at(&doc, DocPos::new(1, "Merhaba d".len()), None).unwrap();
        assert_eq!(found_link.2, "https://folio.app");
        assert_eq!(normalize_link_url("javascript:alert(1)"), None);

        // Undo removes link cleanly.
        let _ = history.undo(&mut doc).unwrap();
        assert!(link_span_range_at(&doc, DocPos::new(1, "Merhaba d".len()), None).is_none());
    }

    #[test]
    fn lists_indent_outdent_smart_enter_backspace_and_checklist_autosort() {
        let mut doc = Document::from_title_and_plain_body("Tasks", "First\nSecond\nThird");
        let sel_all_tasks = Selection::new(DocPos::new(1, 0), DocPos::new(3, 5));

        let _ = toggle_list_type(&mut doc, sel_all_tasks, ListType::Checklist).unwrap();
        assert!(matches!(
            doc.blocks[1].kind,
            BlockKind::ListItem {
                list_type: ListType::Checklist,
                indent: 0,
                checked: Some(false),
                ..
            }
        ));

        // Indent Second item (Tab) and outdent (Shift+Tab).
        let _ = indent_list_items(&mut doc, Selection::caret(DocPos::new(2, 0)), 1).unwrap();
        assert!(matches!(doc.blocks[2].kind, BlockKind::ListItem { indent: 1, .. }));

        // Check First item with auto-sort enabled: First (and its indented child Second) move below Third!
        let patch_sort = toggle_checklist_item(
            &mut doc,
            1,
            true,
            Selection::caret(DocPos::new(1, 0)),
        )
        .unwrap();
        assert_eq!(doc.blocks[1].plain_text(), "Third");
        assert_eq!(doc.blocks[2].plain_text(), "First");
        assert_eq!(doc.blocks[3].plain_text(), "Second");

        // Undo reverses both check & sort in one step.
        let _ = patch_sort.apply_backward(&mut doc);
        assert_eq!(doc.blocks[1].plain_text(), "First");
        assert!(matches!(
            doc.blocks[1].kind,
            BlockKind::ListItem { checked: Some(false), .. }
        ));

        // Smart Enter on empty indented list item outdents first, then exits to Body.
        let _ = insert_newline(&mut doc, Selection::caret(DocPos::new(2, "Second".len())), false).unwrap();
        assert_eq!(doc.blocks.len(), 5);
        assert!(matches!(
            doc.blocks[3].kind,
            BlockKind::ListItem {
                list_type: ListType::Checklist,
                indent: 1,
                checked: Some(false),
                ..
            }
        ));
        let _ = insert_newline(&mut doc, Selection::caret(DocPos::new(3, 0)), false).unwrap();
        assert!(matches!(doc.blocks[3].kind, BlockKind::ListItem { indent: 0, .. }));
        let _ = insert_newline(&mut doc, Selection::caret(DocPos::new(3, 0)), false).unwrap();
        assert!(matches!(
            doc.blocks[3].kind,
            BlockKind::Paragraph {
                style: TextStyle::Body,
                ..
            }
        ));
    }

    #[test]
    fn structured_blocks_codeblock_blockquote_and_divider() {
        let mut doc = Document::from_title_and_plain_body("Notes", "let x = 1;");

        // CodeBlock supports multi-line Enter, Shift+Tab outdent, and Ctrl+Enter exit.
        let _ = toggle_code_block(&mut doc, Selection::caret(DocPos::new(1, 0)), Some("rust".into())).unwrap();
        let _ = insert_newline(&mut doc, Selection::caret(DocPos::new(1, "let x = 1;".len())), false).unwrap();
        let _ = insert_text(&mut doc, Selection::caret(DocPos::new(1, "let x = 1;\n".len())), "    let y = 2;").unwrap();
        assert_eq!(doc.blocks.len(), 2);
        assert_eq!(doc.blocks[1].plain_text(), "let x = 1;\n    let y = 2;");

        let _ = outdent_code_block_line(&mut doc, Selection::caret(DocPos::new(1, "let x = 1;\n    let".len()))).unwrap();
        assert_eq!(doc.blocks[1].plain_text(), "let x = 1;\nlet y = 2;");

        let _ = insert_newline(&mut doc, Selection::caret(DocPos::new(1, 0)), true).unwrap();
        assert_eq!(doc.blocks.len(), 3);
        assert!(matches!(doc.blocks[2].kind, BlockKind::Paragraph { style: TextStyle::Body, .. }));

        // Blockquote toggle and empty-enter exit.
        let _ = toggle_blockquote(&mut doc, Selection::caret(DocPos::new(2, 0))).unwrap();
        assert!(matches!(doc.blocks[2].kind, BlockKind::Blockquote { .. }));
        let _ = insert_newline(&mut doc, Selection::caret(DocPos::new(2, 0)), false).unwrap();
        assert!(matches!(doc.blocks[2].kind, BlockKind::Paragraph { style: TextStyle::Body, .. }));

        // Insert Divider and backspace deletes divider cleanly without crashing.
        let _ = insert_divider(&mut doc, Selection::caret(DocPos::new(2, 0))).unwrap();
        assert!(matches!(doc.blocks[2].kind, BlockKind::Divider));
        assert!(matches!(doc.blocks[3].kind, BlockKind::Paragraph { .. }));
        let _ = backspace(&mut doc, Selection::caret(DocPos::new(3, 0)), false).unwrap();
        assert!(!matches!(doc.blocks[2].kind, BlockKind::Divider));
    }

    #[test]
    fn find_and_replace_all_handles_turkish_and_tables_with_single_undo() {
        let mut doc = Document::from_title_and_plain_body(
            "İstanbul Notu",
            "Işık hızında çalışan ışık editörü",
        );
        let _ = crate::table_ops::insert_table(&mut doc, Selection::caret(DocPos::new(1, 0)), 1, 2).unwrap();
        let _ = crate::table_ops::insert_text_in_cell(
            &mut doc,
            2,
            0,
            1,
            Selection::caret(DocPos::new(2, 0)),
            "IŞIK",
            None,
        )
        .unwrap();

        let matches = find_all_matches(&doc, "isik");
        assert_eq!(matches.len(), 3);
        assert_eq!(matches[2].cell, Some((0, 1)));

        let (patch, count) = replace_all_matches(
            &mut doc,
            "isik",
            "nur",
            Selection::caret(DocPos::new(0, 0)),
            None,
        )
        .unwrap();
        assert_eq!(count, 3);
        assert_eq!(doc.blocks[1].plain_text(), "nur hızında çalışan nur editörü");
        assert_eq!(crate::table_ops::cell_plain_text(&doc, 2, 0, 1), "nur");

        // Single undo reverts all 3 matches across paragraph + table!
        let _ = patch.apply_backward(&mut doc);
        assert_eq!(doc.blocks[1].plain_text(), "Işık hızında çalışan ışık editörü");
        assert_eq!(crate::table_ops::cell_plain_text(&doc, 2, 0, 1), "IŞIK");
    }
}
