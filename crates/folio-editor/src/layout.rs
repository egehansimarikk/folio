use std::collections::HashMap;
use std::ops::Range;

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, Weight, Wrap,
};
use folio_core::{
    AttachmentDisplay, AttachmentId, Block, BlockId, BlockKind, DocPos, Document, FindMatch,
    HighlightColor, InlineSpan, InlineTagMatch, ListType, MarkFlags, Selection, TextStyle,
    find_inline_tags_in_spans, ops,
};

use crate::attachments::{
    ATTACHMENT_SPACING_AFTER, ATTACHMENT_SPACING_BEFORE, AttachmentBlockLayout, AttachmentHit,
    AttachmentRenderData, build_attachment_layout,
};
use crate::table::{
    TABLE_FONT_SIZE, TABLE_LINE_HEIGHT, TABLE_SPACING_AFTER, TABLE_SPACING_BEFORE, TableLayout,
};
use crate::theme::{BlockMetrics, EditorPalette};

/// Maximum readable text column width (logical px), centered cleanly in wide viewports.
pub const MAX_COLUMN_WIDTH: f32 = 740.0;
/// Minimum horizontal padding on each side of the text column (logical px).
pub const MIN_HORIZONTAL_PADDING: f32 = 32.0;
/// Top padding above the first block (logical px).
pub const TOP_PADDING: f32 = 16.0;
/// Bottom breathing space below the last block (logical px).
pub const BOTTOM_PADDING: f32 = 140.0;

/// Horizontal indent per list nesting level (logical px).
pub const LIST_INDENT_STEP: f32 = 24.0;
/// Gutter width reserved for bullet / dash / number / checkbox marker (logical px).
pub const LIST_MARKER_GUTTER: f32 = 26.0;
/// Left text inset inside a blockquote (logical px).
pub const BLOCKQUOTE_INSET: f32 = 18.0;
/// Inner horizontal padding inside a code block card (logical px).
pub const CODE_BLOCK_PAD_X: f32 = 14.0;
/// Inner vertical padding inside a code block card (logical px).
pub const CODE_BLOCK_PAD_Y: f32 = 11.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl RectF {
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaretRect {
    pub x: f32,
    pub y: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct SpanDecoration {
    pub start: usize,
    pub end: usize,
    pub underline: bool,
    pub strikethrough: bool,
    pub highlight: Option<HighlightColor>,
    pub is_link: bool,
    pub is_code: bool,
    pub is_tag: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockVisualKind {
    Paragraph(TextStyle),
    ListItem {
        list_type: ListType,
        indent: u8,
        checked: bool,
        ordinal: usize,
    },
    Blockquote,
    CodeBlock {
        language: Option<String>,
    },
    Divider,
    Table {
        rows: usize,
        cols: usize,
        width_bits: Vec<u32>,
    },
    Attachment {
        attachment_id: AttachmentId,
        display: AttachmentDisplay,
        caption: Option<String>,
        has_meta: bool,
        has_preview: bool,
    },
}

/// Cached `cosmic-text` layout for a single document block.
pub struct BlockLayout {
    pub block_id: BlockId,
    pub visual_kind: BlockVisualKind,
    pub metrics: BlockMetrics,
    pub y_top: f32,
    pub text_y: f32,
    pub text_x_offset: f32,
    pub text_width: f32,
    pub content_height: f32,
    pub total_height: f32,
    pub text_len: usize,
    pub line_byte_starts: Vec<usize>,
    pub checkbox_rect: Option<RectF>,
    pub card_rect: Option<RectF>,
    pub table_layout: Option<Box<TableLayout>>,
    pub attachment_layout: Option<Box<AttachmentBlockLayout>>,
    pub buffer: Buffer,
    pub decorations: Vec<SpanDecoration>,
    pub inline_tags: Vec<InlineTagMatch>,
    pub dirty: bool,
}

/// Cached visual line bounds inside a shaped `BlockLayout`.
#[derive(Debug, Clone, Copy)]
struct VisualLineInfo {
    line_top: f32,
    line_height: f32,
    start_byte: usize,
    end_byte: usize,
    max_x: f32,
}

/// Incremental, virtualizable rich-text layout engine powered by `cosmic-text`.
pub struct DocumentLayout {
    pub(crate) font_system: FontSystem,
    pub(crate) swash_cache: SwashCache,
    pub(crate) blocks: Vec<BlockLayout>,
    viewport_width: f32,
    column_x: f32,
    column_width: f32,
    total_height: f32,
    palette_dark: bool,
}

impl Default for DocumentLayout {
    fn default() -> Self {
        Self::new()
    }
}

impl DocumentLayout {
    pub fn new() -> Self {
        let font_system = FontSystem::new();
        let swash_cache = SwashCache::new();
        let mut layout = Self {
            font_system,
            swash_cache,
            blocks: Vec::new(),
            viewport_width: 720.0,
            column_x: MIN_HORIZONTAL_PADDING,
            column_width: 720.0 - MIN_HORIZONTAL_PADDING * 2.0,
            total_height: TOP_PADDING + BOTTOM_PADDING,
            palette_dark: false,
        };
        layout.recompute_column_geometry(720.0);
        layout
    }

    pub fn column_x(&self) -> f32 {
        self.column_x
    }

    pub fn column_width(&self) -> f32 {
        self.column_width
    }

    pub fn total_height(&self) -> f32 {
        self.total_height
    }

    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    pub fn set_viewport_width(&mut self, width: f32) -> bool {
        let clamped = width.max(180.0);
        if (self.viewport_width - clamped).abs() < 0.5 {
            return false;
        }
        let prev_col_w = self.column_width;
        self.recompute_column_geometry(clamped);
        if (prev_col_w - self.column_width).abs() >= 0.5 {
            for blk in &mut self.blocks {
                blk.dirty = true;
            }
        } else {
            self.recompute_vertical_positions();
        }
        true
    }

    fn recompute_column_geometry(&mut self, viewport_width: f32) {
        self.viewport_width = viewport_width;
        let available = (viewport_width - MIN_HORIZONTAL_PADDING * 2.0).max(140.0);
        self.column_width = available.min(MAX_COLUMN_WIDTH);
        self.column_x = ((viewport_width - self.column_width) * 0.5).max(MIN_HORIZONTAL_PADDING);
    }

    /// Marks all blocks dirty (e.g., on Light/Dark theme switch or document load).
    pub fn invalidate_all(&mut self) {
        for blk in &mut self.blocks {
            blk.dirty = true;
        }
    }

    /// Synchronizes block layouts with `doc`, reshaping only blocks that changed or are dirty.
    pub fn sync_document(&mut self, doc: &Document, palette: EditorPalette) {
        let empty = HashMap::new();
        self.sync_document_with_attachments(doc, palette, &empty);
    }

    /// Synchronizes block layouts with `doc` and attachment metadata/preview cache.
    pub fn sync_document_with_attachments(
        &mut self,
        doc: &Document,
        palette: EditorPalette,
        attachments: &HashMap<AttachmentId, AttachmentRenderData>,
    ) {
        let theme_changed = self.palette_dark != palette.dark;
        self.palette_dark = palette.dark;

        let visual_kinds = compute_visual_kinds(&doc.blocks, attachments);

        if self.blocks.len() == doc.blocks.len() {
            for (idx, block) in doc.blocks.iter().enumerate() {
                let expected_kind = &visual_kinds[idx];
                let needs_rebuild = theme_changed
                    || self.blocks[idx].dirty
                    || self.blocks[idx].block_id != block.id
                    || self.blocks[idx].text_len != ops::block_text_len(block)
                    || self.blocks[idx].visual_kind != *expected_kind;

                if needs_rebuild {
                    self.blocks[idx] = self.build_block_layout(
                        block,
                        expected_kind.clone(),
                        palette,
                        attachments,
                    );
                }
            }
        } else {
            self.blocks.clear();
            for (idx, block) in doc.blocks.iter().enumerate() {
                let entry = self.build_block_layout(
                    block,
                    visual_kinds[idx].clone(),
                    palette,
                    attachments,
                );
                self.blocks.push(entry);
            }
        }

        self.recompute_vertical_positions();
    }

    /// Explicitly marks a block range dirty so the next `sync_document` reshapes them
    /// (important when a block's text changed length-neutrally or inline marks changed).
    pub fn mark_blocks_dirty(&mut self, range: Range<usize>) {
        let start = range.start.min(self.blocks.len());
        let end = range.end.min(self.blocks.len());
        for blk in &mut self.blocks[start..end] {
            blk.dirty = true;
        }
    }

    fn build_block_layout(
        &mut self,
        block: &Block,
        visual_kind: BlockVisualKind,
        palette: EditorPalette,
        attachments: &HashMap<AttachmentId, AttachmentRenderData>,
    ) -> BlockLayout {
        let metrics = metrics_for_visual_kind(&visual_kind);
        let (text_x_offset, right_pad, extra_top, extra_bottom) = match &visual_kind {
            BlockVisualKind::ListItem { indent, .. } => (
                f32::from(*indent) * LIST_INDENT_STEP + LIST_MARKER_GUTTER,
                0.0,
                0.0,
                0.0,
            ),
            BlockVisualKind::Blockquote => (BLOCKQUOTE_INSET, 10.0, 6.0, 6.0),
            BlockVisualKind::CodeBlock { .. } => (
                CODE_BLOCK_PAD_X,
                CODE_BLOCK_PAD_X,
                CODE_BLOCK_PAD_Y,
                CODE_BLOCK_PAD_Y,
            ),
            BlockVisualKind::Paragraph(_)
            | BlockVisualKind::Divider
            | BlockVisualKind::Table { .. }
            | BlockVisualKind::Attachment { .. } => (0.0, 0.0, 0.0, 0.0),
        };

        let text_width = (self.column_width - text_x_offset - right_pad).max(100.0);

        // Table delegates layout to isolated TableLayout.
        if let BlockKind::Table { col_widths, rows } = &block.kind {
            let tbl = TableLayout::build(
                col_widths,
                rows,
                self.column_width,
                &mut self.font_system,
                palette,
            );
            let content_height = tbl.total_height;
            let total_height = metrics.spacing_before + content_height + metrics.spacing_after;
            let buffer = Buffer::new(
                &mut self.font_system,
                Metrics::new(TABLE_FONT_SIZE, TABLE_LINE_HEIGHT),
            );
            return BlockLayout {
                block_id: block.id,
                visual_kind,
                metrics,
                y_top: 0.0,
                text_y: 0.0,
                text_x_offset: 0.0,
                text_width: self.column_width,
                content_height,
                total_height,
                text_len: ops::block_text_len(block),
                line_byte_starts: vec![0],
                checkbox_rect: None,
                card_rect: None,
                table_layout: Some(Box::new(tbl)),
                attachment_layout: None,
                buffer,
                decorations: Vec::new(),
                inline_tags: Vec::new(),
                dirty: false,
            };
        }

        // Divider has no shaped text buffer.
        if matches!(visual_kind, BlockVisualKind::Divider) {
            let buffer = Buffer::new(
                &mut self.font_system,
                Metrics::new(metrics.font_size, metrics.line_height),
            );
            let content_height = 6.0;
            let total_height = metrics.spacing_before + content_height + metrics.spacing_after;
            return BlockLayout {
                block_id: block.id,
                visual_kind,
                metrics,
                y_top: 0.0,
                text_y: 0.0,
                text_x_offset: 0.0,
                text_width: self.column_width,
                content_height,
                total_height,
                text_len: 0,
                line_byte_starts: vec![0],
                checkbox_rect: None,
                card_rect: None,
                table_layout: None,
                attachment_layout: None,
                buffer,
                decorations: Vec::new(),
                inline_tags: Vec::new(),
                dirty: false,
            };
        }

        // Attachment block delegates layout to attachments.rs.
        if let BlockKind::Attachment {
            attachment_id,
            caption,
            display,
        } = &block.kind
        {
            let att_layout = build_attachment_layout(
                *attachment_id,
                caption.as_deref(),
                *display,
                attachments.get(attachment_id),
                self.column_width,
                &mut self.font_system,
                palette,
            );
            let content_height = att_layout.total_height;
            let total_height = metrics.spacing_before + content_height + metrics.spacing_after;
            let buffer = Buffer::new(
                &mut self.font_system,
                Metrics::new(metrics.font_size, metrics.line_height),
            );
            return BlockLayout {
                block_id: block.id,
                visual_kind,
                metrics,
                y_top: 0.0,
                text_y: 0.0,
                text_x_offset: 0.0,
                text_width: self.column_width,
                content_height,
                total_height,
                text_len: 0,
                line_byte_starts: vec![0],
                checkbox_rect: None,
                card_rect: None,
                table_layout: None,
                attachment_layout: Some(Box::new(att_layout)),
                buffer,
                decorations: Vec::new(),
                inline_tags: Vec::new(),
                dirty: false,
            };
        }

        let spans = extract_block_spans(block);
        let plain = block.plain_text();
        let text_len = plain.len();
        let line_byte_starts = compute_line_byte_starts(&plain);
        let inline_tags = if matches!(visual_kind, BlockVisualKind::CodeBlock { .. }) {
            Vec::new()
        } else {
            find_inline_tags_in_spans(&spans)
        };

        let mut buffer = Buffer::new(
            &mut self.font_system,
            Metrics::new(metrics.font_size, metrics.line_height),
        );
        buffer.set_wrap(Wrap::WordOrGlyph);
        buffer.set_size(Some(text_width), None);

        let base_family = if metrics.monospace {
            Family::Monospace
        } else {
            Family::SansSerif
        };
        let is_checked_item = matches!(
            visual_kind,
            BlockVisualKind::ListItem {
                list_type: ListType::Checklist,
                checked: true,
                ..
            }
        );
        let base_color = if is_checked_item || matches!(visual_kind, BlockVisualKind::Blockquote) {
            palette.text_secondary
        } else {
            palette.text_primary
        };
        let mut default_attrs = Attrs::new()
            .family(base_family)
            .weight(metrics.weight)
            .color(base_color.to_cosmic());
        if matches!(visual_kind, BlockVisualKind::Blockquote) {
            default_attrs = default_attrs.style(Style::Italic);
        }

        let mut decorations = Vec::new();
        let mut cursor = 0usize;

        if spans.is_empty() {
            buffer.set_text("", &default_attrs, Shaping::Advanced, None);
        } else if matches!(visual_kind, BlockVisualKind::CodeBlock { .. }) {
            buffer.set_text(&plain, &default_attrs, Shaping::Advanced, None);
        } else {
            for tag in &inline_tags {
                decorations.push(SpanDecoration {
                    start: tag.start,
                    end: tag.end,
                    underline: false,
                    strikethrough: is_checked_item,
                    highlight: None,
                    is_link: false,
                    is_code: false,
                    is_tag: true,
                });
            }

            let mut rich_runs: Vec<(&str, Attrs<'_>)> = Vec::with_capacity(spans.len());
            for span in &spans {
                let start = cursor;
                cursor += span.text.len();

                let mut attrs = default_attrs.clone();
                if span.marks.contains(MarkFlags::BOLD) {
                    attrs = attrs.weight(Weight::BOLD);
                }
                if span.marks.contains(MarkFlags::ITALIC) {
                    attrs = attrs.style(Style::Italic);
                }
                if span.marks.contains(MarkFlags::CODE) {
                    attrs = attrs.family(Family::Monospace);
                }
                if span.link.is_some() {
                    attrs = attrs.color(palette.link.to_cosmic());
                }

                let is_code = span.marks.contains(MarkFlags::CODE);
                if span.marks.contains(MarkFlags::UNDERLINE)
                    || span.marks.contains(MarkFlags::STRIKETHROUGH)
                    || span.highlight.is_some()
                    || span.link.is_some()
                    || is_code
                    || is_checked_item
                {
                    decorations.push(SpanDecoration {
                        start,
                        end: cursor,
                        underline: span.marks.contains(MarkFlags::UNDERLINE) || span.link.is_some(),
                        strikethrough: span.marks.contains(MarkFlags::STRIKETHROUGH)
                            || is_checked_item,
                        highlight: span.highlight,
                        is_link: span.link.is_some(),
                        is_code,
                        is_tag: false,
                    });
                }

                if inline_tags.is_empty() || is_code || span.link.is_some() {
                    rich_runs.push((span.text.as_str(), attrs));
                } else {
                    let mut tag_attrs = attrs.clone().color(palette.tag_text.to_cosmic());
                    if !span.marks.contains(MarkFlags::BOLD) {
                        tag_attrs = tag_attrs.weight(Weight::MEDIUM);
                    }
                    push_span_split_by_tags(
                        span.text.as_str(),
                        start,
                        &inline_tags,
                        &attrs,
                        &tag_attrs,
                        &mut rich_runs,
                    );
                }
            }
            buffer.set_rich_text(rich_runs, &default_attrs, Shaping::Advanced, None);
        }

        buffer.shape_until_scroll(&mut self.font_system, false);

        let mut content_height = metrics.line_height;
        for run in buffer.layout_runs() {
            let bottom = run.line_top + run.line_height;
            if bottom > content_height {
                content_height = bottom;
            }
        }

        let total_height =
            metrics.spacing_before + extra_top + content_height + extra_bottom + metrics.spacing_after;

        BlockLayout {
            block_id: block.id,
            visual_kind,
            metrics,
            y_top: 0.0,
            text_y: 0.0,
            text_x_offset,
            text_width,
            content_height,
            total_height,
            text_len,
            line_byte_starts,
            checkbox_rect: None,
            card_rect: None,
            table_layout: None,
            attachment_layout: None,
            buffer,
            decorations,
            inline_tags,
            dirty: false,
        }
    }

    fn recompute_vertical_positions(&mut self) {
        let mut y = TOP_PADDING;
        let col_x = self.column_x;
        let col_w = self.column_width;

        for blk in &mut self.blocks {
            blk.y_top = y;
            match &blk.visual_kind {
                BlockVisualKind::CodeBlock { .. } => {
                    let card_y = y + blk.metrics.spacing_before;
                    let card_h = blk.content_height + CODE_BLOCK_PAD_Y * 2.0;
                    blk.text_y = card_y + CODE_BLOCK_PAD_Y;
                    blk.card_rect = Some(RectF {
                        x: col_x,
                        y: card_y,
                        width: col_w,
                        height: card_h,
                    });
                    blk.checkbox_rect = None;
                }
                BlockVisualKind::Blockquote => {
                    let card_y = y + blk.metrics.spacing_before;
                    let card_h = blk.content_height + 12.0;
                    blk.text_y = card_y + 6.0;
                    blk.card_rect = Some(RectF {
                        x: col_x,
                        y: card_y,
                        width: col_w,
                        height: card_h,
                    });
                    blk.checkbox_rect = None;
                }
                BlockVisualKind::ListItem {
                    list_type: ListType::Checklist,
                    indent,
                    ..
                } => {
                    blk.text_y = y + blk.metrics.spacing_before;
                    blk.card_rect = None;
                    let cb_x = col_x + f32::from(*indent) * LIST_INDENT_STEP + 1.0;
                    let cb_y = blk.text_y + (blk.metrics.line_height - 20.0) * 0.5;
                    blk.checkbox_rect = Some(RectF {
                        x: cb_x,
                        y: cb_y,
                        width: 22.0,
                        height: 22.0,
                    });
                }
                _ => {
                    blk.text_y = y + blk.metrics.spacing_before;
                    blk.card_rect = None;
                    blk.checkbox_rect = None;
                }
            }
            y += blk.total_height;
        }
        self.total_height = y + BOTTOM_PADDING;
    }

    /// Returns the half-open range of blocks intersecting `[scroll_y, scroll_y + viewport_height]`
    /// in O(log N) time for virtualized rendering.
    pub fn visible_block_range(&self, scroll_y: f32, viewport_height: f32) -> Range<usize> {
        if self.blocks.is_empty() {
            return 0..0;
        }
        let view_top = (scroll_y - 40.0).max(0.0);
        let view_bottom = scroll_y + viewport_height + 40.0;

        let start = self
            .blocks
            .partition_point(|b| b.y_top + b.total_height < view_top);
        let end = self.blocks.partition_point(|b| b.y_top <= view_bottom);
        start.min(self.blocks.len())..end.min(self.blocks.len())
    }

    /// Returns the isolated [`TableLayout`] for `block_idx` if that block is a table.
    pub fn table_layout_at(&self, block_idx: usize) -> Option<&TableLayout> {
        self.blocks.get(block_idx)?.table_layout.as_deref()
    }

    /// Checks whether document-space coordinates `(x, y)` hit an interactive checklist checkbox.
    pub fn hit_test_checkbox(&self, x: f32, y: f32) -> Option<usize> {
        if self.blocks.is_empty() {
            return None;
        }
        let idx = self.blocks.partition_point(|b| b.y_top + b.total_height <= y);
        let candidate = idx.min(self.blocks.len() - 1);
        if let Some(rect) = self.blocks[candidate].checkbox_rect
            && rect.contains(x, y)
        {
            return Some(candidate);
        }
        None
    }

    /// Checks whether document-space coordinates `(x, y)` hit a draggable table column divider.
    /// Returns `(block_idx, divider_idx)`.
    pub fn hit_test_table_divider(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        if self.blocks.is_empty() {
            return None;
        }
        let idx = self.blocks.partition_point(|b| b.y_top + b.total_height <= y);
        if idx >= self.blocks.len() {
            return None;
        }
        let blk = &self.blocks[idx];
        let tbl = blk.table_layout.as_deref()?;
        let div = tbl.hit_test_divider(self.column_x, blk.text_y, x, y)?;
        Some((idx, div))
    }

    /// Checks whether document-space coordinates `(x, y)` hit a table cell, returning
    /// `(block_idx, row, col, clamped_byte_offset)`.
    pub fn hit_test_table_cell(
        &self,
        doc: &Document,
        x: f32,
        y: f32,
    ) -> Option<(usize, usize, usize, usize)> {
        if self.blocks.is_empty() {
            return None;
        }
        let idx = self.blocks.partition_point(|b| b.y_top + b.total_height <= y);
        if idx >= self.blocks.len() {
            return None;
        }
        let blk = &self.blocks[idx];
        let tbl = blk.table_layout.as_deref()?;
        if y < blk.text_y || y > blk.text_y + tbl.total_height {
            return None;
        }
        let (row, col, raw_off) = tbl.hit_test_cell(self.column_x, blk.text_y, x, y);
        let text = folio_core::table_ops::cell_plain_text(doc, idx, row, col);
        let offset = ops::clamp_to_char_boundary(&text, raw_off);
        Some((idx, row, col, offset))
    }

    /// Checks whether document-space coordinates `(x, doc_y)` hit an attachment block or its
    /// `•••` menu pill.
    pub fn hit_test_attachment(&self, x: f32, doc_y: f32, scroll_y: f32) -> Option<AttachmentHit> {
        if self.blocks.is_empty() {
            return None;
        }
        let idx = self
            .blocks
            .partition_point(|b| b.y_top + b.total_height <= doc_y);
        if idx >= self.blocks.len() {
            return None;
        }
        let blk = &self.blocks[idx];
        let att = blk.attachment_layout.as_deref()?;
        let local_x = x - self.column_x;
        let local_y = doc_y - blk.text_y;
        if !att.content_rect.contains(local_x, local_y) {
            return None;
        }
        let hit_menu_button = att.menu_btn_rect.contains(local_x, local_y);
        let screen_rect = RectF {
            x: self.column_x + att.content_rect.x,
            y: blk.text_y - scroll_y + att.content_rect.y,
            width: att.content_rect.width,
            height: att.content_rect.height,
        };
        Some(AttachmentHit {
            block_idx: idx,
            attachment_id: att.attachment_id,
            is_image: att.is_image && att.display == AttachmentDisplay::Inline,
            hit_menu_button,
            screen_rect,
        })
    }

    /// Checks whether document-space coordinates `(x, y)` directly hit a linked text span
    /// (including links inside table cells).
    pub fn link_at_point(&self, doc: &Document, x: f32, y: f32) -> Option<String> {
        if self.blocks.is_empty() || doc.blocks.is_empty() {
            return None;
        }
        let idx = self.blocks.partition_point(|b| b.y_top + b.total_height <= y);
        if idx >= self.blocks.len() {
            return None;
        }
        let blk = &self.blocks[idx];
        if blk.attachment_layout.is_some() {
            return None;
        }
        if let Some(tbl) = blk.table_layout.as_deref() {
            let (row, col, raw_off) = tbl.hit_test_cell_glyph(self.column_x, blk.text_y, x, y)?;
            let text = folio_core::table_ops::cell_plain_text(doc, idx, row, col);
            let clamped = ops::clamp_to_char_boundary(&text, raw_off);
            return ops::link_span_range_at(doc, DocPos::new(idx, clamped), Some((row, col)))
                .map(|(_, _, url)| url);
        }

        let local_x = x - (self.column_x + blk.text_x_offset);
        let local_y = y - blk.text_y;
        if local_x < 0.0 || local_y < 0.0 || local_y > blk.content_height {
            return None;
        }

        // Verify pointer x falls within an actual glyph run (not trailing whitespace on line).
        let mut inside_glyph = false;
        for run in blk.buffer.layout_runs() {
            if local_y >= run.line_top && local_y < run.line_top + run.line_height {
                let max_x = run
                    .glyphs
                    .iter()
                    .map(|g| g.x + g.w)
                    .fold(0.0f32, f32::max);
                if local_x <= max_x + 2.0 {
                    inside_glyph = true;
                }
                break;
            }
        }
        if !inside_glyph {
            return None;
        }

        let offset = hit_test_block(blk, local_x, local_y);
        let text = doc.blocks[idx].plain_text();
        let clamped = ops::clamp_to_char_boundary(&text, offset);
        ops::link_span_range_at(doc, DocPos::new(idx, clamped), None).map(|(_, _, url)| url)
    }

    /// Checks whether document-space coordinates `(x, y)` directly hit an inline `#tag` token,
    /// returning its canonical normalized tag key (`name_norm`).
    pub fn tag_at_point(&self, doc: &Document, x: f32, y: f32) -> Option<String> {
        if self.blocks.is_empty() || doc.blocks.is_empty() {
            return None;
        }
        let idx = self.blocks.partition_point(|b| b.y_top + b.total_height <= y);
        if idx >= self.blocks.len() {
            return None;
        }
        let blk = &self.blocks[idx];
        if blk.inline_tags.is_empty()
            || blk.table_layout.is_some()
            || blk.attachment_layout.is_some()
        {
            return None;
        }

        let local_x = x - (self.column_x + blk.text_x_offset);
        let local_y = y - blk.text_y;
        if local_x < 0.0 || local_y < 0.0 || local_y > blk.content_height {
            return None;
        }

        let mut inside_glyph = false;
        for run in blk.buffer.layout_runs() {
            if local_y >= run.line_top && local_y < run.line_top + run.line_height {
                let max_x = run
                    .glyphs
                    .iter()
                    .map(|g| g.x + g.w)
                    .fold(0.0f32, f32::max);
                if local_x <= max_x + 3.0 {
                    inside_glyph = true;
                }
                break;
            }
        }
        if !inside_glyph {
            return None;
        }

        let offset = hit_test_block(blk, local_x, local_y);
        blk.inline_tags
            .iter()
            .find(|t| offset >= t.start && offset <= t.end)
            .map(|t| t.name_norm.clone())
    }

    /// Maps document-space logical coordinates `(x, y)` (where `y` already includes `scroll_y`)
    /// to a valid [`DocPos`] caret location.
    pub fn hit_test(&self, doc: &Document, x: f32, y: f32) -> DocPos {
        if self.blocks.is_empty() || doc.blocks.is_empty() {
            return DocPos::new(0, 0);
        }

        let block_idx = if y <= self.blocks[0].y_top {
            0
        } else {
            let idx = self.blocks.partition_point(|b| b.y_top + b.total_height <= y);
            idx.min(self.blocks.len() - 1)
        };

        let blk = &self.blocks[block_idx];
        if matches!(
            blk.visual_kind,
            BlockVisualKind::Divider
                | BlockVisualKind::Table { .. }
                | BlockVisualKind::Attachment { .. }
        ) {
            return DocPos::new(block_idx, 0);
        }
        let local_x = x - (self.column_x + blk.text_x_offset);
        let local_y = y - blk.text_y;
        let offset = hit_test_block(blk, local_x, local_y);
        let text = doc.blocks[block_idx].plain_text();
        DocPos::new(block_idx, ops::clamp_to_char_boundary(&text, offset))
    }

    /// Computes the logical caret rectangle `(x, y, height)` in document coordinates.
    pub fn caret_rect(&self, pos: DocPos) -> CaretRect {
        self.caret_rect_for_cell(pos, None)
    }

    /// Computes the logical caret rectangle `(x, y, height)` supporting active table cells.
    pub fn caret_rect_for_cell(&self, pos: DocPos, cell: Option<(usize, usize)>) -> CaretRect {
        if self.blocks.is_empty() {
            return CaretRect {
                x: self.column_x,
                y: TOP_PADDING,
                height: BlockMetrics::for_style(TextStyle::Title).line_height,
            };
        }

        let block_idx = pos.block.min(self.blocks.len() - 1);
        let blk = &self.blocks[block_idx];
        if let Some(tbl) = blk.table_layout.as_deref() {
            let (r, c) = cell.unwrap_or((0, 0));
            return tbl.caret_rect_in_cell(self.column_x, blk.text_y, r, c, pos.offset);
        }
        if let Some(att) = blk.attachment_layout.as_deref() {
            return CaretRect {
                x: self.column_x,
                y: blk.text_y,
                height: att.total_height.max(18.0),
            };
        }
        if matches!(blk.visual_kind, BlockVisualKind::Divider) {
            return CaretRect {
                x: self.column_x,
                y: blk.y_top + blk.metrics.spacing_before - 6.0,
                height: 18.0,
            };
        }
        let (local_x, local_y, line_h) = caret_local_rect(blk, pos.offset);

        // Slightly inset caret vertically for crisp Apple-Notes proportions.
        let caret_h = (line_h * 0.86).max(blk.metrics.font_size + 2.0);
        let y_pad = (line_h - caret_h) * 0.5;
        CaretRect {
            x: self.column_x + blk.text_x_offset + local_x,
            y: blk.text_y + local_y + y_pad,
            height: caret_h,
        }
    }

    /// Moves the caret vertically by one visual wrapped line (`delta = -1` for Up, `+1` for Down),
    /// maintaining `preferred_x` across lines and blocks.
    pub fn move_vertical(&self, doc: &Document, pos: DocPos, delta: i32, preferred_x: f32) -> DocPos {
        if self.blocks.is_empty() || doc.blocks.is_empty() {
            return DocPos::new(0, 0);
        }

        let block_idx = pos.block.min(self.blocks.len() - 1);
        let blk = &self.blocks[block_idx];
        let runs = collect_visual_lines(blk);
        let cur_run = find_visual_line_for_offset(&runs, pos.offset);
        let local_x = preferred_x - (self.column_x + blk.text_x_offset);

        if delta < 0 {
            if cur_run > 0 {
                let target = runs[cur_run - 1];
                let off = hit_test_block(blk, local_x, target.line_top + target.line_height * 0.5);
                let text = doc.blocks[block_idx].plain_text();
                return DocPos::new(block_idx, ops::clamp_to_char_boundary(&text, off));
            }
            if block_idx > 0 {
                let prev_idx = block_idx - 1;
                let prev_blk = &self.blocks[prev_idx];
                if matches!(
                    prev_blk.visual_kind,
                    BlockVisualKind::Divider | BlockVisualKind::Attachment { .. }
                ) {
                    return DocPos::new(prev_idx, 0);
                }
                let prev_runs = collect_visual_lines(prev_blk);
                let target_y = prev_runs
                    .last()
                    .map_or(0.0, |r| r.line_top + r.line_height * 0.5);
                let prev_local_x = preferred_x - (self.column_x + prev_blk.text_x_offset);
                let off = hit_test_block(prev_blk, prev_local_x, target_y);
                let text = doc.blocks[prev_idx].plain_text();
                return DocPos::new(prev_idx, ops::clamp_to_char_boundary(&text, off));
            }
            return DocPos::new(0, 0);
        }

        // delta > 0
        if cur_run + 1 < runs.len() {
            let target = runs[cur_run + 1];
            let off = hit_test_block(blk, local_x, target.line_top + target.line_height * 0.5);
            let text = doc.blocks[block_idx].plain_text();
            return DocPos::new(block_idx, ops::clamp_to_char_boundary(&text, off));
        }
        if block_idx + 1 < self.blocks.len() {
            let next_idx = block_idx + 1;
            let next_blk = &self.blocks[next_idx];
            if matches!(
                next_blk.visual_kind,
                BlockVisualKind::Divider | BlockVisualKind::Attachment { .. }
            ) {
                return DocPos::new(next_idx, 0);
            }
            let next_runs = collect_visual_lines(next_blk);
            let target_y = next_runs
                .first()
                .map_or(0.0, |r| r.line_top + r.line_height * 0.5);
            let next_local_x = preferred_x - (self.column_x + next_blk.text_x_offset);
            let off = hit_test_block(next_blk, next_local_x, target_y);
            let text = doc.blocks[next_idx].plain_text();
            return DocPos::new(next_idx, ops::clamp_to_char_boundary(&text, off));
        }

        ops::doc_end(doc)
    }

    /// Returns `(start_byte, end_byte)` of the visual wrapped line containing `pos` (for Home/End).
    pub fn visual_line_bounds(&self, doc: &Document, pos: DocPos) -> (usize, usize) {
        if self.blocks.is_empty() || doc.blocks.is_empty() {
            return (0, 0);
        }
        let block_idx = pos.block.min(self.blocks.len() - 1);
        let blk = &self.blocks[block_idx];
        let runs = collect_visual_lines(blk);
        if runs.is_empty() {
            return (0, 0);
        }
        let cur = find_visual_line_for_offset(&runs, pos.offset);
        let info = runs[cur];
        let text = doc.blocks[block_idx].plain_text();
        (
            ops::clamp_to_char_boundary(&text, info.start_byte),
            ops::clamp_to_char_boundary(&text, info.end_byte),
        )
    }

    /// Computes selection highlight rectangles in document coordinates for visible blocks only.
    pub fn selection_rects(&self, sel: Selection, visible: Range<usize>) -> Vec<RectF> {
        if sel.is_collapsed() || self.blocks.is_empty() {
            return Vec::new();
        }
        let (start, end) = sel.ordered();
        let range_start = start.block.max(visible.start);
        let range_end = end.block.min(visible.end.saturating_sub(1));
        if range_start > range_end || range_start >= self.blocks.len() {
            return Vec::new();
        }

        let mut rects = Vec::new();
        for b_idx in range_start..=range_end {
            let blk = &self.blocks[b_idx];
            if matches!(blk.visual_kind, BlockVisualKind::Divider) {
                rects.push(RectF {
                    x: self.column_x,
                    y: blk.y_top + blk.metrics.spacing_before - 2.0,
                    width: self.column_width,
                    height: 10.0,
                });
                continue;
            }
            if matches!(blk.visual_kind, BlockVisualKind::Attachment { .. }) {
                if let Some(att) = blk.attachment_layout.as_deref() {
                    rects.push(RectF {
                        x: self.column_x - 3.0,
                        y: blk.text_y - 3.0,
                        width: att.content_rect.width + 6.0,
                        height: att.content_rect.height + 6.0,
                    });
                }
                continue;
            }
            let sel_start = if b_idx == start.block { start.offset } else { 0 };
            let sel_end = if b_idx == end.block {
                end.offset
            } else {
                blk.text_len
            };
            let extends_to_next_block = b_idx < end.block;
            collect_block_range_rects(
                blk,
                self.column_x + blk.text_x_offset,
                sel_start,
                sel_end,
                extends_to_next_block,
                &mut rects,
            );
        }
        rects
    }

    /// Computes highlight/underline/strikethrough/find rectangles for a byte range in a single block.
    pub(crate) fn range_rects_in_block(
        &self,
        block_idx: usize,
        start: usize,
        end: usize,
        out: &mut Vec<RectF>,
    ) {
        if let Some(blk) = self.blocks.get(block_idx) {
            collect_block_range_rects(
                blk,
                self.column_x + blk.text_x_offset,
                start,
                end,
                false,
                out,
            );
        }
    }

    /// Computes document-space bounding rectangles for a [`FindMatch`] (including table cells).
    pub fn match_rects(&self, m: FindMatch, out: &mut Vec<RectF>) {
        if let Some((row, col)) = m.cell {
            if let Some(blk) = self.blocks.get(m.block)
                && let Some(tbl) = blk.table_layout.as_deref()
            {
                tbl.range_rects_in_cell(
                    self.column_x,
                    blk.text_y,
                    row,
                    col,
                    m.start,
                    m.end,
                    out,
                );
            }
        } else {
            self.range_rects_in_block(m.block, m.start, m.end, out);
        }
    }
}

/// Formats a numbered list marker cleanly per indent depth (`1.`, `a.`, `i.`).
pub(crate) fn format_list_ordinal(indent: u8, ordinal: usize) -> String {
    match indent % 3 {
        0 => format!("{ordinal}."),
        1 => {
            let idx = (ordinal.saturating_sub(1)) % 26;
            let ch = char::from(b'a' + idx as u8);
            format!("{ch}.")
        }
        _ => format!("{}.", to_roman_lower(ordinal)),
    }
}

fn to_roman_lower(mut n: usize) -> String {
    const TABLE: &[(usize, &str)] = &[
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    if n == 0 || n > 3999 {
        return n.to_string();
    }
    let mut out = String::new();
    for &(val, sym) in TABLE {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
    out
}

fn compute_visual_kinds(
    blocks: &[Block],
    attachments: &HashMap<AttachmentId, AttachmentRenderData>,
) -> Vec<BlockVisualKind> {
    let mut out = Vec::with_capacity(blocks.len());
    let mut numbered_stack: Vec<(u8, usize)> = Vec::new();

    for block in blocks {
        match &block.kind {
            BlockKind::Paragraph { style, .. } => {
                numbered_stack.clear();
                out.push(BlockVisualKind::Paragraph(*style));
            }
            BlockKind::ListItem {
                list_type,
                indent,
                checked,
                ..
            } => {
                let ordinal = if *list_type == ListType::Numbered {
                    while let Some(&(lvl, _)) = numbered_stack.last() {
                        if lvl > *indent {
                            numbered_stack.pop();
                        } else {
                            break;
                        }
                    }
                    if let Some(&mut (lvl, ref mut count)) = numbered_stack.last_mut()
                        && lvl == *indent
                    {
                        *count += 1;
                        *count
                    } else {
                        numbered_stack.push((*indent, 1));
                        1
                    }
                } else {
                    while let Some(&(lvl, _)) = numbered_stack.last() {
                        if lvl >= *indent {
                            numbered_stack.pop();
                        } else {
                            break;
                        }
                    }
                    0
                };
                out.push(BlockVisualKind::ListItem {
                    list_type: *list_type,
                    indent: *indent,
                    checked: checked.unwrap_or(false),
                    ordinal,
                });
            }
            BlockKind::Blockquote { .. } => {
                numbered_stack.clear();
                out.push(BlockVisualKind::Blockquote);
            }
            BlockKind::CodeBlock { language, .. } => {
                numbered_stack.clear();
                out.push(BlockVisualKind::CodeBlock {
                    language: language.clone(),
                });
            }
            BlockKind::Divider => {
                numbered_stack.clear();
                out.push(BlockVisualKind::Divider);
            }
            BlockKind::Table { col_widths, rows } => {
                numbered_stack.clear();
                let r_len = rows.len();
                let c_len = rows.first().map_or(0, Vec::len);
                let width_bits = col_widths.iter().map(|w| w.to_bits()).collect();
                out.push(BlockVisualKind::Table {
                    rows: r_len,
                    cols: c_len,
                    width_bits,
                });
            }
            BlockKind::Attachment {
                attachment_id,
                caption,
                display,
            } => {
                numbered_stack.clear();
                let meta = attachments.get(attachment_id);
                out.push(BlockVisualKind::Attachment {
                    attachment_id: *attachment_id,
                    display: *display,
                    caption: caption.clone(),
                    has_meta: meta.is_some(),
                    has_preview: meta.is_some_and(|m| m.preview.is_some()),
                });
            }
            BlockKind::LinkCard { .. } => {
                numbered_stack.clear();
                out.push(BlockVisualKind::Paragraph(TextStyle::Body));
            }
        }
    }
    out
}

fn metrics_for_visual_kind(kind: &BlockVisualKind) -> BlockMetrics {
    match kind {
        BlockVisualKind::Paragraph(style) => BlockMetrics::for_style(*style),
        BlockVisualKind::ListItem { .. } => BlockMetrics {
            font_size: 15.0,
            line_height: 23.0,
            spacing_before: 1.5,
            spacing_after: 4.0,
            weight: Weight::NORMAL,
            monospace: false,
        },
        BlockVisualKind::Blockquote => BlockMetrics {
            font_size: 15.0,
            line_height: 23.0,
            spacing_before: 6.0,
            spacing_after: 8.0,
            weight: Weight::NORMAL,
            monospace: false,
        },
        BlockVisualKind::CodeBlock { .. } => BlockMetrics {
            font_size: 13.5,
            line_height: 20.5,
            spacing_before: 7.0,
            spacing_after: 9.0,
            weight: Weight::NORMAL,
            monospace: true,
        },
        BlockVisualKind::Divider => BlockMetrics {
            font_size: 14.0,
            line_height: 18.0,
            spacing_before: 10.0,
            spacing_after: 10.0,
            weight: Weight::NORMAL,
            monospace: false,
        },
        BlockVisualKind::Table { .. } => BlockMetrics {
            font_size: TABLE_FONT_SIZE,
            line_height: TABLE_LINE_HEIGHT,
            spacing_before: TABLE_SPACING_BEFORE,
            spacing_after: TABLE_SPACING_AFTER,
            weight: Weight::NORMAL,
            monospace: false,
        },
        BlockVisualKind::Attachment { .. } => BlockMetrics {
            font_size: 13.0,
            line_height: 18.0,
            spacing_before: ATTACHMENT_SPACING_BEFORE,
            spacing_after: ATTACHMENT_SPACING_AFTER,
            weight: Weight::NORMAL,
            monospace: false,
        },
    }
}

fn compute_line_byte_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn extract_block_spans(block: &Block) -> Vec<InlineSpan> {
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

fn collect_visual_lines(blk: &BlockLayout) -> Vec<VisualLineInfo> {
    let mut lines = Vec::new();
    for run in blk.buffer.layout_runs() {
        let base = blk.line_byte_starts.get(run.line_i).copied().unwrap_or(0);
        let mut start_byte = usize::MAX;
        let mut end_byte = base;
        let mut max_x = 0.0f32;
        for glyph in run.glyphs {
            start_byte = start_byte.min(base + glyph.start);
            end_byte = end_byte.max(base + glyph.end);
            max_x = max_x.max(glyph.x + glyph.w);
        }
        if start_byte == usize::MAX {
            start_byte = base;
            end_byte = base;
        }
        lines.push(VisualLineInfo {
            line_top: run.line_top,
            line_height: run.line_height,
            start_byte,
            end_byte,
            max_x,
        });
    }
    if lines.is_empty() {
        lines.push(VisualLineInfo {
            line_top: 0.0,
            line_height: blk.metrics.line_height,
            start_byte: 0,
            end_byte: 0,
            max_x: 0.0,
        });
    }
    lines
}

fn find_visual_line_for_offset(runs: &[VisualLineInfo], offset: usize) -> usize {
    for (i, run) in runs.iter().enumerate() {
        if offset >= run.start_byte && offset <= run.end_byte {
            // If offset sits on the exact boundary between two wrapped visual lines of the same
            // logical line, prefer the start of the next wrapped line.
            if offset == run.end_byte
                && i + 1 < runs.len()
                && runs[i + 1].start_byte == offset
                && run.end_byte > run.start_byte
            {
                continue;
            }
            return i;
        }
    }
    runs.len().saturating_sub(1)
}

fn hit_test_block(blk: &BlockLayout, local_x: f32, local_y: f32) -> usize {
    let mut chosen_run_idx: Option<usize> = None;
    let runs: Vec<_> = blk.buffer.layout_runs().collect();
    if runs.is_empty() {
        return 0;
    }

    if local_y <= runs[0].line_top {
        chosen_run_idx = Some(0);
    } else {
        for (i, run) in runs.iter().enumerate() {
            if local_y >= run.line_top && local_y < run.line_top + run.line_height {
                chosen_run_idx = Some(i);
                break;
            }
        }
    }

    let run = &runs[chosen_run_idx.unwrap_or(runs.len() - 1)];
    let base = blk.line_byte_starts.get(run.line_i).copied().unwrap_or(0);
    if run.glyphs.is_empty() {
        return base;
    }

    if local_x <= 0.0 {
        return base + run.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
    }

    for glyph in run.glyphs {
        let mid = glyph.x + glyph.w * 0.5;
        if local_x < mid {
            return base + glyph.start;
        }
        if local_x < glyph.x + glyph.w {
            return base + glyph.end;
        }
    }

    base + run.glyphs.iter().map(|g| g.end).max().unwrap_or(0)
}

fn caret_local_rect(blk: &BlockLayout, offset: usize) -> (f32, f32, f32) {
    let runs: Vec<_> = blk.buffer.layout_runs().collect();
    if runs.is_empty() {
        return (0.0, 0.0, blk.metrics.line_height);
    }

    let visual_lines = collect_visual_lines(blk);
    let target_idx = find_visual_line_for_offset(&visual_lines, offset);
    let run = &runs[target_idx.min(runs.len() - 1)];
    let base = blk.line_byte_starts.get(run.line_i).copied().unwrap_or(0);

    if run.glyphs.is_empty() {
        return (0.0, run.line_top, run.line_height);
    }

    let local_off = offset.saturating_sub(base);
    for glyph in run.glyphs {
        if local_off <= glyph.start {
            return (glyph.x, run.line_top, run.line_height);
        }
        if local_off < glyph.end {
            let span = (glyph.end - glyph.start).max(1) as f32;
            let frac = (local_off - glyph.start) as f32 / span;
            return (glyph.x + glyph.w * frac, run.line_top, run.line_height);
        }
        if local_off == glyph.end {
            return (glyph.x + glyph.w, run.line_top, run.line_height);
        }
    }

    let end_x = visual_lines[target_idx].max_x;
    (end_x, run.line_top, run.line_height)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_buffer_range_rects(
    buffer: &Buffer,
    line_byte_starts: &[usize],
    text_len: usize,
    line_height_fallback: f32,
    origin_x: f32,
    origin_y: f32,
    start: usize,
    end: usize,
    extends_to_next_block: bool,
    out: &mut Vec<RectF>,
) {
    if text_len == 0 {
        if extends_to_next_block {
            out.push(RectF {
                x: origin_x,
                y: origin_y,
                width: 8.0,
                height: line_height_fallback,
            });
        }
        return;
    }

    let runs: Vec<_> = buffer.layout_runs().collect();
    let run_count = runs.len();

    for (idx, run) in runs.iter().enumerate() {
        let base = line_byte_starts.get(run.line_i).copied().unwrap_or(0);
        if run.glyphs.is_empty() {
            if start <= base && base < end {
                out.push(RectF {
                    x: origin_x,
                    y: origin_y + run.line_top,
                    width: 7.0,
                    height: run.line_height,
                });
            }
            continue;
        }

        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;

        for glyph in run.glyphs {
            let g_start = base + glyph.start;
            let g_end = base + glyph.end;
            if g_end <= start || g_start >= end {
                continue;
            }
            let glyph_len = (g_end - g_start).max(1) as f32;
            let gx0 = if start > g_start {
                glyph.x + glyph.w * ((start - g_start) as f32 / glyph_len)
            } else {
                glyph.x
            };
            let gx1 = if end < g_end {
                glyph.x + glyph.w * ((end - g_start) as f32 / glyph_len)
            } else {
                glyph.x + glyph.w
            };
            min_x = min_x.min(gx0);
            max_x = max_x.max(gx1);
        }

        if min_x.is_finite() && max_x.is_finite() {
            let is_last_run = idx + 1 == run_count;
            let trailing_pad = if is_last_run && extends_to_next_block {
                7.0
            } else {
                0.0
            };
            let width = (max_x - min_x + trailing_pad).max(3.0);
            out.push(RectF {
                x: origin_x + min_x,
                y: origin_y + run.line_top,
                width,
                height: run.line_height,
            });
        }
    }
}

fn collect_block_range_rects(
    blk: &BlockLayout,
    origin_x: f32,
    start: usize,
    end: usize,
    extends_to_next_block: bool,
    out: &mut Vec<RectF>,
) {
    collect_buffer_range_rects(
        &blk.buffer,
        &blk.line_byte_starts,
        blk.text_len,
        blk.metrics.line_height,
        origin_x,
        blk.text_y,
        start,
        end,
        extends_to_next_block,
        out,
    );
}

fn push_span_split_by_tags<'a>(
    text: &'a str,
    span_start: usize,
    tags: &[InlineTagMatch],
    normal_attrs: &Attrs<'a>,
    tag_attrs: &Attrs<'a>,
    out: &mut Vec<(&'a str, Attrs<'a>)>,
) {
    let span_end = span_start + text.len();
    let mut cursor = span_start;

    for tag in tags {
        if tag.end <= cursor {
            continue;
        }
        if tag.start >= span_end {
            break;
        }

        let ov_start = tag.start.max(cursor);
        let ov_end = tag.end.min(span_end);

        if ov_start > cursor {
            let s0 = ops::clamp_to_char_boundary(text, cursor - span_start);
            let s1 = ops::clamp_to_char_boundary(text, ov_start - span_start);
            if s0 < s1 {
                out.push((&text[s0..s1], normal_attrs.clone()));
            }
        }
        if ov_end > ov_start {
            let s0 = ops::clamp_to_char_boundary(text, ov_start - span_start);
            let s1 = ops::clamp_to_char_boundary(text, ov_end - span_start);
            if s0 < s1 {
                out.push((&text[s0..s1], tag_attrs.clone()));
            }
        }
        cursor = ov_end;
    }

    if cursor < span_end {
        let s0 = ops::clamp_to_char_boundary(text, cursor - span_start);
        if s0 < text.len() {
            out.push((&text[s0..], normal_attrs.clone()));
        }
    }
}
