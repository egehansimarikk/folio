use std::ops::Range;

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, Weight, Wrap};
use folio_core::{
    Block, BlockId, BlockKind, DocPos, Document, HighlightColor, InlineSpan, MarkFlags, Selection,
    TextStyle,
};

use crate::theme::{BlockMetrics, EditorPalette};

/// Maximum readable text column width (logical px), centered cleanly in wide viewports.
pub const MAX_COLUMN_WIDTH: f32 = 740.0;
/// Minimum horizontal padding on each side of the text column (logical px).
pub const MIN_HORIZONTAL_PADDING: f32 = 28.0;
/// Top padding above the first block (logical px).
pub const TOP_PADDING: f32 = 16.0;
/// Bottom breathing space below the last block (logical px).
pub const BOTTOM_PADDING: f32 = 140.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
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
}

/// Cached `cosmic-text` layout for a single document block.
pub struct BlockLayout {
    pub block_id: BlockId,
    pub style: TextStyle,
    pub metrics: BlockMetrics,
    pub y_top: f32,
    pub text_y: f32,
    pub content_height: f32,
    pub total_height: f32,
    pub text_len: usize,
    pub buffer: Buffer,
    pub decorations: Vec<SpanDecoration>,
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
        let theme_changed = self.palette_dark != palette.dark;
        self.palette_dark = palette.dark;

        // Resize or rebuild block entries when block count or IDs differ.
        if self.blocks.len() == doc.blocks.len() {
            for (idx, block) in doc.blocks.iter().enumerate() {
                let needs_rebuild = theme_changed
                    || self.blocks[idx].dirty
                    || self.blocks[idx].block_id != block.id
                    || self.blocks[idx].text_len != folio_core::ops::block_text_len(block)
                    || self.blocks[idx].style != block_text_style(block);

                if needs_rebuild {
                    self.blocks[idx] = self.build_block_layout(block, palette);
                }
            }
        } else {
            self.blocks.clear();
            for block in &doc.blocks {
                let entry = self.build_block_layout(block, palette);
                self.blocks.push(entry);
            }
        }

        self.recompute_vertical_positions();
    }

    /// Explicitly marks a block range dirty so the next `sync_document` reshapes them
    /// (important when a block's text changed length-neutrally, e.g., replacing `"a"` with `"b"`).
    pub fn mark_blocks_dirty(&mut self, range: Range<usize>) {
        let start = range.start.min(self.blocks.len());
        let end = range.end.min(self.blocks.len());
        for blk in &mut self.blocks[start..end] {
            blk.dirty = true;
        }
    }

    fn build_block_layout(&mut self, block: &Block, palette: EditorPalette) -> BlockLayout {
        let style = block_text_style(block);
        let metrics = BlockMetrics::for_style(style);
        let spans = extract_block_spans(block);
        let text_len: usize = spans.iter().map(|s| s.text.len()).sum();

        let mut buffer = Buffer::new(
            &mut self.font_system,
            Metrics::new(metrics.font_size, metrics.line_height),
        );
        buffer.set_wrap(Wrap::WordOrGlyph);
        buffer.set_size(Some(self.column_width), None);

        let base_family = if metrics.monospace {
            Family::Monospace
        } else {
            Family::SansSerif
        };
        let default_attrs = Attrs::new()
            .family(base_family)
            .weight(metrics.weight)
            .color(palette.text_primary.to_cosmic());

        let mut decorations = Vec::new();
        let mut cursor = 0usize;

        if spans.is_empty() {
            buffer.set_text("", &default_attrs, Shaping::Advanced, None);
        } else {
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

                if span.marks.contains(MarkFlags::UNDERLINE)
                    || span.marks.contains(MarkFlags::STRIKETHROUGH)
                    || span.highlight.is_some()
                    || span.link.is_some()
                {
                    decorations.push(SpanDecoration {
                        start,
                        end: cursor,
                        underline: span.marks.contains(MarkFlags::UNDERLINE) || span.link.is_some(),
                        strikethrough: span.marks.contains(MarkFlags::STRIKETHROUGH),
                        highlight: span.highlight,
                        is_link: span.link.is_some(),
                    });
                }

                rich_runs.push((span.text.as_str(), attrs));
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

        let total_height = metrics.spacing_before + content_height + metrics.spacing_after;

        BlockLayout {
            block_id: block.id,
            style,
            metrics,
            y_top: 0.0,
            text_y: 0.0,
            content_height,
            total_height,
            text_len,
            buffer,
            decorations,
            dirty: false,
        }
    }

    fn recompute_vertical_positions(&mut self) {
        let mut y = TOP_PADDING;
        for blk in &mut self.blocks {
            blk.y_top = y;
            blk.text_y = y + blk.metrics.spacing_before;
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
        let local_x = x - self.column_x;
        let local_y = y - blk.text_y;
        let offset = hit_test_block(blk, local_x, local_y);
        let text = doc.blocks[block_idx].plain_text();
        DocPos::new(
            block_idx,
            folio_core::ops::clamp_to_char_boundary(&text, offset),
        )
    }

    /// Computes the logical caret rectangle `(x, y, height)` in document coordinates.
    pub fn caret_rect(&self, pos: DocPos) -> CaretRect {
        if self.blocks.is_empty() {
            return CaretRect {
                x: self.column_x,
                y: TOP_PADDING,
                height: BlockMetrics::for_style(TextStyle::Title).line_height,
            };
        }

        let block_idx = pos.block.min(self.blocks.len() - 1);
        let blk = &self.blocks[block_idx];
        let (local_x, local_y, line_h) = caret_local_rect(blk, pos.offset);

        // Slightly inset caret vertically for crisp Apple-Notes proportions.
        let caret_h = (line_h * 0.86).max(blk.metrics.font_size + 2.0);
        let y_pad = (line_h - caret_h) * 0.5;
        CaretRect {
            x: self.column_x + local_x,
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
        let local_x = preferred_x - self.column_x;

        if delta < 0 {
            if cur_run > 0 {
                let target = runs[cur_run - 1];
                let off = hit_test_block(blk, local_x, target.line_top + target.line_height * 0.5);
                let text = doc.blocks[block_idx].plain_text();
                return DocPos::new(
                    block_idx,
                    folio_core::ops::clamp_to_char_boundary(&text, off),
                );
            }
            if block_idx > 0 {
                let prev_idx = block_idx - 1;
                let prev_blk = &self.blocks[prev_idx];
                let prev_runs = collect_visual_lines(prev_blk);
                let target_y = prev_runs
                    .last()
                    .map_or(0.0, |r| r.line_top + r.line_height * 0.5);
                let off = hit_test_block(prev_blk, local_x, target_y);
                let text = doc.blocks[prev_idx].plain_text();
                return DocPos::new(
                    prev_idx,
                    folio_core::ops::clamp_to_char_boundary(&text, off),
                );
            }
            return DocPos::new(0, 0);
        }

        // delta > 0
        if cur_run + 1 < runs.len() {
            let target = runs[cur_run + 1];
            let off = hit_test_block(blk, local_x, target.line_top + target.line_height * 0.5);
            let text = doc.blocks[block_idx].plain_text();
            return DocPos::new(
                block_idx,
                folio_core::ops::clamp_to_char_boundary(&text, off),
            );
        }
        if block_idx + 1 < self.blocks.len() {
            let next_idx = block_idx + 1;
            let next_blk = &self.blocks[next_idx];
            let next_runs = collect_visual_lines(next_blk);
            let target_y = next_runs
                .first()
                .map_or(0.0, |r| r.line_top + r.line_height * 0.5);
            let off = hit_test_block(next_blk, local_x, target_y);
            let text = doc.blocks[next_idx].plain_text();
            return DocPos::new(
                next_idx,
                folio_core::ops::clamp_to_char_boundary(&text, off),
            );
        }

        folio_core::ops::doc_end(doc)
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
            folio_core::ops::clamp_to_char_boundary(&text, info.start_byte),
            folio_core::ops::clamp_to_char_boundary(&text, info.end_byte),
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
            let sel_start = if b_idx == start.block { start.offset } else { 0 };
            let sel_end = if b_idx == end.block {
                end.offset
            } else {
                blk.text_len
            };
            let extends_to_next_block = b_idx < end.block;
            collect_block_range_rects(
                blk,
                self.column_x,
                sel_start,
                sel_end,
                extends_to_next_block,
                &mut rects,
            );
        }
        rects
    }

    /// Computes highlight/underline/strikethrough rectangles for a byte range in a single block.
    pub(crate) fn range_rects_in_block(
        &self,
        block_idx: usize,
        start: usize,
        end: usize,
        out: &mut Vec<RectF>,
    ) {
        if let Some(blk) = self.blocks.get(block_idx) {
            collect_block_range_rects(blk, self.column_x, start, end, false, out);
        }
    }
}

fn block_text_style(block: &Block) -> TextStyle {
    match &block.kind {
        BlockKind::Paragraph { style, .. } => *style,
        BlockKind::CodeBlock { .. } => TextStyle::Monospaced,
        _ => TextStyle::Body,
    }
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
        let mut start_byte = usize::MAX;
        let mut end_byte = 0usize;
        let mut max_x = 0.0f32;
        for glyph in run.glyphs {
            start_byte = start_byte.min(glyph.start);
            end_byte = end_byte.max(glyph.end);
            max_x = max_x.max(glyph.x + glyph.w);
        }
        if start_byte == usize::MAX {
            start_byte = 0;
            end_byte = 0;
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
            // If offset sits on the exact boundary between two wrapped lines, prefer the
            // earlier line unless it's strictly the start of the next line.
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
    if run.glyphs.is_empty() {
        return 0;
    }

    if local_x <= 0.0 {
        return run.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
    }

    for glyph in run.glyphs {
        let mid = glyph.x + glyph.w * 0.5;
        if local_x < mid {
            return glyph.start;
        }
        if local_x < glyph.x + glyph.w {
            return glyph.end;
        }
    }

    run.glyphs.iter().map(|g| g.end).max().unwrap_or(0)
}

fn caret_local_rect(blk: &BlockLayout, offset: usize) -> (f32, f32, f32) {
    let runs: Vec<_> = blk.buffer.layout_runs().collect();
    if runs.is_empty() {
        return (0.0, 0.0, blk.metrics.line_height);
    }

    let visual_lines = collect_visual_lines(blk);
    let target_idx = find_visual_line_for_offset(&visual_lines, offset);
    let run = &runs[target_idx.min(runs.len() - 1)];

    if run.glyphs.is_empty() {
        return (0.0, run.line_top, run.line_height);
    }

    for glyph in run.glyphs {
        if offset <= glyph.start {
            return (glyph.x, run.line_top, run.line_height);
        }
        if offset < glyph.end {
            // Inside a multi-byte cluster / ligature: interpolate linearly across glyph width.
            let span = (glyph.end - glyph.start).max(1) as f32;
            let frac = (offset - glyph.start) as f32 / span;
            return (glyph.x + glyph.w * frac, run.line_top, run.line_height);
        }
        if offset == glyph.end {
            // Continue checking only if another glyph starts at `offset` on the same run.
            return (glyph.x + glyph.w, run.line_top, run.line_height);
        }
    }

    let end_x = visual_lines[target_idx].max_x;
    (end_x, run.line_top, run.line_height)
}

fn collect_block_range_rects(
    blk: &BlockLayout,
    column_x: f32,
    start: usize,
    end: usize,
    extends_to_next_block: bool,
    out: &mut Vec<RectF>,
) {
    if blk.text_len == 0 {
        if extends_to_next_block {
            out.push(RectF {
                x: column_x,
                y: blk.text_y,
                width: 8.0,
                height: blk.metrics.line_height,
            });
        }
        return;
    }

    let runs: Vec<_> = blk.buffer.layout_runs().collect();
    let run_count = runs.len();

    for (idx, run) in runs.iter().enumerate() {
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;

        for glyph in run.glyphs {
            if glyph.end <= start || glyph.start >= end {
                continue;
            }
            let glyph_len = (glyph.end - glyph.start).max(1) as f32;
            let gx0 = if start > glyph.start {
                glyph.x + glyph.w * ((start - glyph.start) as f32 / glyph_len)
            } else {
                glyph.x
            };
            let gx1 = if end < glyph.end {
                glyph.x + glyph.w * ((end - glyph.start) as f32 / glyph_len)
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
                x: column_x + min_x,
                y: blk.text_y + run.line_top,
                width,
                height: run.line_height,
            });
        }
    }
}
