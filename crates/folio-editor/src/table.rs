use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, Weight, Wrap};
use folio_core::{
    FindMatch, InlineSpan, MarkFlags, Selection, TableCell, normalize_table_col_widths, ops,
};
use tiny_skia::Pixmap;

use crate::layout::{
    CaretRect, RectF, SpanDecoration, collect_buffer_range_rects,
};
use crate::renderer::{fill_rect, fill_rounded_rect, rasterize_buffer, stroke_rounded_rect};
use crate::theme::EditorPalette;

pub const TABLE_CELL_PAD_X: f32 = 10.0;
pub const TABLE_CELL_PAD_Y: f32 = 8.0;
pub const TABLE_MIN_ROW_HEIGHT: f32 = 34.0;
pub const TABLE_DIVIDER_HIT_RADIUS: f32 = 6.0;
pub const TABLE_FONT_SIZE: f32 = 14.0;
pub const TABLE_LINE_HEIGHT: f32 = 20.5;
pub const TABLE_SPACING_BEFORE: f32 = 8.0;
pub const TABLE_SPACING_AFTER: f32 = 10.0;

/// Cached `cosmic-text` layout for a single table cell.
pub struct TableCellLayout {
    pub buffer: Buffer,
    pub text_len: usize,
    pub line_byte_starts: Vec<usize>,
    pub decorations: Vec<SpanDecoration>,
    pub content_height: f32,
}

/// Isolated grid layout engine for a single `BlockKind::Table`.
pub struct TableLayout {
    pub col_widths: Vec<f32>,
    pub col_x_offsets: Vec<f32>,
    pub row_y_offsets: Vec<f32>,
    pub cells: Vec<Vec<TableCellLayout>>,
    pub total_width: f32,
    pub total_height: f32,
}

impl TableLayout {
    pub fn build(
        raw_col_widths: &[f32],
        rows: &[Vec<TableCell>],
        table_width: f32,
        font_system: &mut FontSystem,
        palette: EditorPalette,
    ) -> Self {
        let num_rows = rows.len().max(1);
        let num_cols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let width = table_width.max(120.0);

        let mut col_widths = raw_col_widths.to_vec();
        normalize_table_col_widths(&mut col_widths, num_cols);

        let mut col_x_offsets = Vec::with_capacity(num_cols + 1);
        let mut cx = 0.0f32;
        col_x_offsets.push(0.0);
        for &frac in &col_widths {
            cx += frac * width;
            col_x_offsets.push(cx);
        }
        if let Some(last) = col_x_offsets.last_mut() {
            *last = width;
        }

        let mut cells = Vec::with_capacity(num_rows);
        let mut row_y_offsets = Vec::with_capacity(num_rows + 1);
        let mut cy = 0.0f32;
        row_y_offsets.push(0.0);

        for r_idx in 0..num_rows {
            let mut row_cells = Vec::with_capacity(num_cols);
            let mut row_h = TABLE_MIN_ROW_HEIGHT;
            let is_header = r_idx == 0;

            for c_idx in 0..num_cols {
                let col_w = (col_x_offsets[c_idx + 1] - col_x_offsets[c_idx]).max(28.0);
                let text_w = (col_w - TABLE_CELL_PAD_X * 2.0).max(16.0);
                let spans = rows
                    .get(r_idx)
                    .and_then(|r| r.get(c_idx))
                    .map_or(&[][..], |c| c.spans.as_slice());

                let cell_layout =
                    build_cell_layout(spans, text_w, is_header, font_system, palette);
                let needed_h = (cell_layout.content_height + TABLE_CELL_PAD_Y * 2.0)
                    .max(TABLE_MIN_ROW_HEIGHT);
                if needed_h > row_h {
                    row_h = needed_h;
                }
                row_cells.push(cell_layout);
            }

            cells.push(row_cells);
            cy += row_h;
            row_y_offsets.push(cy);
        }

        Self {
            col_widths,
            col_x_offsets,
            row_y_offsets,
            cells,
            total_width: width,
            total_height: cy,
        }
    }

    pub fn num_rows(&self) -> usize {
        self.cells.len()
    }

    pub fn num_cols(&self) -> usize {
        self.col_widths.len()
    }

    pub fn cell_rect(
        &self,
        table_x: f32,
        table_y: f32,
        row: usize,
        col: usize,
    ) -> Option<RectF> {
        let x0 = *self.col_x_offsets.get(col)?;
        let x1 = *self.col_x_offsets.get(col + 1)?;
        let y0 = *self.row_y_offsets.get(row)?;
        let y1 = *self.row_y_offsets.get(row + 1)?;
        Some(RectF {
            x: table_x + x0,
            y: table_y + y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    /// Checks whether document-space point `(x, y)` lies near an internal column divider.
    /// Returns the divider index `d` (separating column `d` and column `d + 1`).
    pub fn hit_test_divider(&self, table_x: f32, table_y: f32, x: f32, y: f32) -> Option<usize> {
        if y < table_y || y > table_y + self.total_height {
            return None;
        }
        let cols = self.num_cols();
        if cols < 2 {
            return None;
        }
        let mut best: Option<(usize, f32)> = None;
        for d in 0..(cols - 1) {
            let div_x = table_x + self.col_x_offsets[d + 1];
            let dist = (x - div_x).abs();
            if dist <= TABLE_DIVIDER_HIT_RADIUS
                && best.is_none_or(|(_, best_d)| dist < best_d)
            {
                best = Some((d, dist));
            }
        }
        best.map(|(d, _)| d)
    }

    /// Maps document-space point `(x, y)` to `(row, col, byte_offset)` within this table.
    pub fn hit_test_cell(
        &self,
        table_x: f32,
        table_y: f32,
        x: f32,
        y: f32,
    ) -> (usize, usize, usize) {
        let local_x = (x - table_x).clamp(0.0, self.total_width);
        let local_y = (y - table_y).clamp(0.0, self.total_height);

        let num_rows = self.num_rows();
        let num_cols = self.num_cols();
        if num_rows == 0 || num_cols == 0 {
            return (0, 0, 0);
        }

        let mut row = num_rows - 1;
        for r in 0..num_rows {
            if local_y < self.row_y_offsets[r + 1] {
                row = r;
                break;
            }
        }

        let mut col = num_cols - 1;
        for c in 0..num_cols {
            if local_x < self.col_x_offsets[c + 1] {
                col = c;
                break;
            }
        }

        let cell = &self.cells[row][col];
        let cell_local_x = local_x - self.col_x_offsets[col] - TABLE_CELL_PAD_X;
        let cell_local_y = local_y - self.row_y_offsets[row] - TABLE_CELL_PAD_Y;
        let offset = hit_test_buffer(&cell.buffer, &cell.line_byte_starts, cell_local_x, cell_local_y);
        (row, col, offset)
    }

    /// Checks whether document-space point `(x, y)` directly hits a glyph in a cell.
    pub fn hit_test_cell_glyph(
        &self,
        table_x: f32,
        table_y: f32,
        x: f32,
        y: f32,
    ) -> Option<(usize, usize, usize)> {
        if x < table_x
            || x > table_x + self.total_width
            || y < table_y
            || y > table_y + self.total_height
        {
            return None;
        }
        let (row, col, offset) = self.hit_test_cell(table_x, table_y, x, y);
        let cell = &self.cells[row][col];
        let local_x = x - table_x - self.col_x_offsets[col] - TABLE_CELL_PAD_X;
        let local_y = y - table_y - self.row_y_offsets[row] - TABLE_CELL_PAD_Y;
        if local_x < 0.0 || local_y < 0.0 || local_y > cell.content_height {
            return None;
        }
        for run in cell.buffer.layout_runs() {
            if local_y >= run.line_top && local_y < run.line_top + run.line_height {
                let max_x = run
                    .glyphs
                    .iter()
                    .map(|g| g.x + g.w)
                    .fold(0.0f32, f32::max);
                if local_x <= max_x + 2.0 {
                    return Some((row, col, offset));
                }
                return None;
            }
        }
        None
    }

    pub fn caret_rect_in_cell(
        &self,
        table_x: f32,
        table_y: f32,
        row: usize,
        col: usize,
        offset: usize,
    ) -> CaretRect {
        let r = row.min(self.num_rows().saturating_sub(1));
        let c = col.min(self.num_cols().saturating_sub(1));
        let cell = &self.cells[r][c];
        let (lx, ly, lh) = caret_local_in_buffer(&cell.buffer, &cell.line_byte_starts, offset);
        let caret_h = (lh * 0.86).max(TABLE_FONT_SIZE + 2.0);
        let y_pad = (lh - caret_h) * 0.5;
        CaretRect {
            x: table_x + self.col_x_offsets[c] + TABLE_CELL_PAD_X + lx,
            y: table_y + self.row_y_offsets[r] + TABLE_CELL_PAD_Y + ly + y_pad,
            height: caret_h,
        }
    }

    pub fn visual_line_bounds_in_cell(
        &self,
        row: usize,
        col: usize,
        offset: usize,
    ) -> (usize, usize) {
        let Some(cell) = self.cells.get(row).and_then(|r| r.get(col)) else {
            return (0, 0);
        };
        let runs = collect_cell_visual_lines(&cell.buffer, &cell.line_byte_starts);
        let idx = find_cell_visual_line(&runs, offset);
        (runs[idx].start_byte, runs[idx].end_byte)
    }

    /// Moves vertically within wrapped visual lines of cell `(row, col)`.
    /// Returns `None` when already on the first (for `delta < 0`) or last (`delta > 0`) visual line.
    pub fn move_vertical_in_cell(
        &self,
        table_x: f32,
        row: usize,
        col: usize,
        offset: usize,
        delta: i32,
        preferred_x: f32,
    ) -> Option<usize> {
        let cell = self.cells.get(row)?.get(col)?;
        let runs = collect_cell_visual_lines(&cell.buffer, &cell.line_byte_starts);
        let cur = find_cell_visual_line(&runs, offset);
        let local_x = preferred_x - (table_x + self.col_x_offsets[col] + TABLE_CELL_PAD_X);

        if delta < 0 {
            if cur == 0 {
                return None;
            }
            let target = runs[cur - 1];
            Some(hit_test_buffer(
                &cell.buffer,
                &cell.line_byte_starts,
                local_x,
                target.line_top + target.line_height * 0.5,
            ))
        } else {
            if cur + 1 >= runs.len() {
                return None;
            }
            let target = runs[cur + 1];
            Some(hit_test_buffer(
                &cell.buffer,
                &cell.line_byte_starts,
                local_x,
                target.line_top + target.line_height * 0.5,
            ))
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn range_rects_in_cell(
        &self,
        table_x: f32,
        table_y: f32,
        row: usize,
        col: usize,
        start: usize,
        end: usize,
        out: &mut Vec<RectF>,
    ) {
        let Some(cell) = self.cells.get(row).and_then(|r| r.get(col)) else {
            return;
        };
        let ox = table_x + self.col_x_offsets[col] + TABLE_CELL_PAD_X;
        let oy = table_y + self.row_y_offsets[row] + TABLE_CELL_PAD_Y;
        collect_buffer_range_rects(
            &cell.buffer,
            &cell.line_byte_starts,
            cell.text_len,
            TABLE_LINE_HEIGHT,
            ox,
            oy,
            start,
            end,
            false,
            out,
        );
    }
}

/// Renders an entire table block (card background, header row tint, active cell tint, gridlines,
/// cell decorations, find highlights, cell selection, text glyphs, and resize divider highlight).
#[allow(clippy::too_many_arguments)]
pub fn render_table(
    table: &TableLayout,
    block_idx: usize,
    table_x: f32,
    table_y_doc: f32,
    scroll_y: f32,
    scale: f32,
    palette: EditorPalette,
    selection: Selection,
    active_cell: Option<(usize, usize)>,
    active_divider: Option<usize>,
    find_matches: &[FindMatch],
    find_active_index: Option<usize>,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    pixmap: &mut Pixmap,
) {
    let screen_y = table_y_doc - scroll_y;
    let outer = RectF {
        x: table_x,
        y: screen_y,
        width: table.total_width,
        height: table.total_height,
    };

    // 1. Subtle rounded outer card background + header row subtle tint.
    fill_rounded_rect(pixmap, outer, 8.0, scale, palette.bg);
    if table.row_y_offsets.len() >= 2 {
        let header_h = table.row_y_offsets[1];
        fill_rounded_rect(
            pixmap,
            RectF {
                x: table_x + 1.0,
                y: screen_y + 1.0,
                width: (table.total_width - 2.0).max(1.0),
                height: (header_h - 1.0).max(1.0),
            },
            7.0,
            scale,
            palette.table_header_bg,
        );
    }

    // 2. Active cell subtle highlight tint.
    if let Some((ar, ac)) = active_cell
        && let Some(cell_r) = table.cell_rect(table_x, screen_y, ar, ac)
    {
        fill_rect(
            pixmap,
            RectF {
                x: cell_r.x + 1.0,
                y: cell_r.y + 1.0,
                width: (cell_r.width - 2.0).max(1.0),
                height: (cell_r.height - 2.0).max(1.0),
            },
            scale,
            palette.table_active_cell_bg,
        );
    }

    // 3. Internal horizontal & vertical gridlines.
    for r in 1..table.num_rows() {
        let gy = screen_y + table.row_y_offsets[r];
        fill_rect(
            pixmap,
            RectF {
                x: table_x,
                y: gy,
                width: table.total_width,
                height: 1.0,
            },
            scale,
            palette.table_border,
        );
    }
    for c in 1..table.num_cols() {
        let gx = table_x + table.col_x_offsets[c];
        fill_rect(
            pixmap,
            RectF {
                x: gx,
                y: screen_y,
                width: 1.0,
                height: table.total_height,
            },
            scale,
            palette.table_border,
        );
    }

    // 4. Outer crisp rounded border.
    stroke_rounded_rect(pixmap, outer, 8.0, 1.0, scale, palette.table_border);

    // 5. Per-cell highlights, inline code pills, find matches, selection, text glyphs, and lines.
    let mut rects = Vec::new();
    let (sel_start, sel_end) = selection.ordered();
    let has_cell_sel = active_cell.is_some()
        && !selection.is_collapsed()
        && sel_start.block == block_idx
        && sel_end.block == block_idx;

    for r in 0..table.num_rows() {
        for c in 0..table.num_cols() {
            let cell = &table.cells[r][c];
            let text_x = table_x + table.col_x_offsets[c] + TABLE_CELL_PAD_X;
            let text_y = screen_y + table.row_y_offsets[r] + TABLE_CELL_PAD_Y;

            // Inline code & span highlights
            for dec in &cell.decorations {
                if dec.is_code {
                    rects.clear();
                    table.range_rects_in_cell(
                        table_x,
                        table_y_doc,
                        r,
                        c,
                        dec.start,
                        dec.end,
                        &mut rects,
                    );
                    for rect in &rects {
                        fill_rounded_rect(
                            pixmap,
                            RectF {
                                x: rect.x - 1.5,
                                y: rect.y - scroll_y + 1.0,
                                width: rect.width + 3.0,
                                height: (rect.height - 2.0).max(4.0),
                            },
                            3.5,
                            scale,
                            palette.code_bg,
                        );
                    }
                }
                if let Some(hl) = dec.highlight {
                    rects.clear();
                    table.range_rects_in_cell(
                        table_x,
                        table_y_doc,
                        r,
                        c,
                        dec.start,
                        dec.end,
                        &mut rects,
                    );
                    let color = palette.highlight_fill(hl);
                    for rect in &rects {
                        fill_rounded_rect(
                            pixmap,
                            RectF {
                                x: rect.x,
                                y: rect.y - scroll_y,
                                width: rect.width,
                                height: rect.height,
                            },
                            3.0,
                            scale,
                            color,
                        );
                    }
                }
            }

            // Find matches in this cell
            for (m_idx, m) in find_matches.iter().enumerate() {
                if m.block == block_idx && m.cell == Some((r, c)) {
                    rects.clear();
                    table.range_rects_in_cell(
                        table_x,
                        table_y_doc,
                        r,
                        c,
                        m.start,
                        m.end,
                        &mut rects,
                    );
                    let is_active = find_active_index == Some(m_idx);
                    let fill_col = if is_active {
                        palette.find_active_bg
                    } else {
                        palette.find_match_bg
                    };
                    for rect in &rects {
                        let sr = RectF {
                            x: rect.x - 1.0,
                            y: rect.y - scroll_y,
                            width: rect.width + 2.0,
                            height: rect.height,
                        };
                        fill_rounded_rect(pixmap, sr, 3.0, scale, fill_col);
                        if is_active {
                            stroke_rounded_rect(
                                pixmap,
                                sr,
                                3.0,
                                1.3,
                                scale,
                                palette.find_active_border,
                            );
                        }
                    }
                }
            }

            // Active cell text selection
            if has_cell_sel && active_cell == Some((r, c)) {
                rects.clear();
                table.range_rects_in_cell(
                    table_x,
                    table_y_doc,
                    r,
                    c,
                    sel_start.offset,
                    sel_end.offset,
                    &mut rects,
                );
                for rect in &rects {
                    fill_rounded_rect(
                        pixmap,
                        RectF {
                            x: rect.x,
                            y: rect.y - scroll_y,
                            width: rect.width,
                            height: rect.height,
                        },
                        2.5,
                        scale,
                        palette.selection_bg,
                    );
                }
            }

            // Cell text glyphs
            rasterize_buffer(
                &cell.buffer,
                font_system,
                swash_cache,
                pixmap,
                text_x,
                text_y,
                scale,
                palette.text_primary,
            );

            // Cell underline / strikethrough
            for dec in &cell.decorations {
                if !dec.underline && !dec.strikethrough {
                    continue;
                }
                rects.clear();
                table.range_rects_in_cell(
                    table_x,
                    table_y_doc,
                    r,
                    c,
                    dec.start,
                    dec.end,
                    &mut rects,
                );
                let stroke_color = if dec.is_link {
                    palette.link
                } else {
                    palette.text_primary
                };
                for rect in &rects {
                    if dec.underline {
                        fill_rect(
                            pixmap,
                            RectF {
                                x: rect.x,
                                y: rect.y - scroll_y + rect.height * 0.84,
                                width: rect.width,
                                height: 1.1,
                            },
                            scale,
                            stroke_color,
                        );
                    }
                    if dec.strikethrough {
                        fill_rect(
                            pixmap,
                            RectF {
                                x: rect.x,
                                y: rect.y - scroll_y + rect.height * 0.50,
                                width: rect.width,
                                height: 1.1,
                            },
                            scale,
                            stroke_color,
                        );
                    }
                }
            }
        }
    }

    // 6. Active/hovered column resize divider indicator.
    if let Some(div_idx) = active_divider
        && let Some(&rel_x) = table.col_x_offsets.get(div_idx + 1)
    {
        fill_rounded_rect(
            pixmap,
            RectF {
                x: table_x + rel_x - 1.0,
                y: screen_y + 1.0,
                width: 2.5,
                height: (table.total_height - 2.0).max(2.0),
            },
            1.25,
            scale,
            palette.table_resize_bar,
        );
    }
}

fn build_cell_layout(
    spans: &[InlineSpan],
    text_width: f32,
    is_header: bool,
    font_system: &mut FontSystem,
    palette: EditorPalette,
) -> TableCellLayout {
    let mut plain = String::new();
    for s in spans {
        plain.push_str(&s.text);
    }
    let text_len = plain.len();
    let mut line_byte_starts = vec![0usize];
    for (idx, b) in plain.bytes().enumerate() {
        if b == b'\n' {
            line_byte_starts.push(idx + 1);
        }
    }

    let mut buffer = Buffer::new(
        font_system,
        Metrics::new(TABLE_FONT_SIZE, TABLE_LINE_HEIGHT),
    );
    buffer.set_wrap(Wrap::WordOrGlyph);
    buffer.set_size(Some(text_width), None);

    let default_attrs = Attrs::new()
        .family(Family::SansSerif)
        .weight(if is_header {
            Weight::SEMIBOLD
        } else {
            Weight::NORMAL
        })
        .color(palette.text_primary.to_cosmic());

    let mut decorations = Vec::new();
    let mut cursor = 0usize;

    if spans.is_empty() {
        buffer.set_text("", &default_attrs, Shaping::Advanced, None);
    } else {
        let mut rich_runs: Vec<(&str, Attrs<'_>)> = Vec::with_capacity(spans.len());
        for span in spans {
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
            {
                decorations.push(SpanDecoration {
                    start,
                    end: cursor,
                    underline: span.marks.contains(MarkFlags::UNDERLINE) || span.link.is_some(),
                    strikethrough: span.marks.contains(MarkFlags::STRIKETHROUGH),
                    highlight: span.highlight,
                    is_link: span.link.is_some(),
                    is_code,
                    is_tag: false,
                });
            }

            rich_runs.push((span.text.as_str(), attrs));
        }
        buffer.set_rich_text(rich_runs, &default_attrs, Shaping::Advanced, None);
    }

    buffer.shape_until_scroll(font_system, false);

    let mut content_height = TABLE_LINE_HEIGHT;
    for run in buffer.layout_runs() {
        let bottom = run.line_top + run.line_height;
        if bottom > content_height {
            content_height = bottom;
        }
    }

    TableCellLayout {
        buffer,
        text_len,
        line_byte_starts,
        decorations,
        content_height,
    }
}

#[derive(Clone, Copy)]
struct CellVisualLine {
    line_top: f32,
    line_height: f32,
    start_byte: usize,
    end_byte: usize,
    max_x: f32,
}

fn collect_cell_visual_lines(buffer: &Buffer, line_byte_starts: &[usize]) -> Vec<CellVisualLine> {
    let mut lines = Vec::new();
    for run in buffer.layout_runs() {
        let base = line_byte_starts.get(run.line_i).copied().unwrap_or(0);
        let mut start_byte = usize::MAX;
        let mut end_byte = base;
        let mut max_x = 0.0f32;
        for g in run.glyphs {
            start_byte = start_byte.min(base + g.start);
            end_byte = end_byte.max(base + g.end);
            max_x = max_x.max(g.x + g.w);
        }
        if start_byte == usize::MAX {
            start_byte = base;
            end_byte = base;
        }
        lines.push(CellVisualLine {
            line_top: run.line_top,
            line_height: run.line_height,
            start_byte,
            end_byte,
            max_x,
        });
    }
    if lines.is_empty() {
        lines.push(CellVisualLine {
            line_top: 0.0,
            line_height: TABLE_LINE_HEIGHT,
            start_byte: 0,
            end_byte: 0,
            max_x: 0.0,
        });
    }
    lines
}

fn find_cell_visual_line(runs: &[CellVisualLine], offset: usize) -> usize {
    for (i, run) in runs.iter().enumerate() {
        if offset >= run.start_byte && offset <= run.end_byte {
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

fn hit_test_buffer(buffer: &Buffer, line_byte_starts: &[usize], local_x: f32, local_y: f32) -> usize {
    let runs: Vec<_> = buffer.layout_runs().collect();
    if runs.is_empty() {
        return 0;
    }
    let mut chosen = None;
    if local_y <= runs[0].line_top {
        chosen = Some(0);
    } else {
        for (i, run) in runs.iter().enumerate() {
            if local_y >= run.line_top && local_y < run.line_top + run.line_height {
                chosen = Some(i);
                break;
            }
        }
    }
    let run = &runs[chosen.unwrap_or(runs.len() - 1)];
    let base = line_byte_starts.get(run.line_i).copied().unwrap_or(0);
    if run.glyphs.is_empty() {
        return base;
    }
    if local_x <= 0.0 {
        return base + run.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
    }
    for g in run.glyphs {
        let mid = g.x + g.w * 0.5;
        if local_x < mid {
            return base + g.start;
        }
        if local_x < g.x + g.w {
            return base + g.end;
        }
    }
    base + run.glyphs.iter().map(|g| g.end).max().unwrap_or(0)
}

fn caret_local_in_buffer(
    buffer: &Buffer,
    line_byte_starts: &[usize],
    offset: usize,
) -> (f32, f32, f32) {
    let runs: Vec<_> = buffer.layout_runs().collect();
    if runs.is_empty() {
        return (0.0, 0.0, TABLE_LINE_HEIGHT);
    }
    let vlines = collect_cell_visual_lines(buffer, line_byte_starts);
    let idx = find_cell_visual_line(&vlines, offset);
    let run = &runs[idx.min(runs.len() - 1)];
    let base = line_byte_starts.get(run.line_i).copied().unwrap_or(0);
    if run.glyphs.is_empty() {
        return (0.0, run.line_top, run.line_height);
    }
    let local_off = offset.saturating_sub(base);
    for g in run.glyphs {
        if local_off <= g.start {
            return (g.x, run.line_top, run.line_height);
        }
        if local_off < g.end {
            let span = (g.end - g.start).max(1) as f32;
            let frac = (local_off - g.start) as f32 / span;
            return (g.x + g.w * frac, run.line_top, run.line_height);
        }
        if local_off == g.end {
            return (g.x + g.w, run.line_top, run.line_height);
        }
    }
    (vlines[idx].max_x, run.line_top, run.line_height)
}

/// Clamps byte offset for cell text safely.
pub fn clamp_cell_offset(text: &str, offset: usize) -> usize {
    ops::clamp_to_char_boundary(text, offset)
}
