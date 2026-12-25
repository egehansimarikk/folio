use std::collections::HashMap;
use std::time::{Duration, Instant};

use folio_core::{
    ActiveFormatting, AttachmentDisplay, AttachmentId, BlockKind, DocPos, Document, EditKind,
    FindMatch, HighlightColor, ListType, MarkFlags, RichClipboardFragment, Selection, SpanStyle,
    TextStyle, UndoHistory, attachment_ops, ops, table_ops,
};

use crate::attachments::{AttachmentHit, AttachmentRenderData};
use crate::layout::DocumentLayout;
use crate::renderer::{RenderedFrame, render_viewport};
use crate::theme::EditorPalette;

const MULTI_CLICK_WINDOW: Duration = Duration::from_millis(420);
const MULTI_CLICK_MAX_DIST: f32 = 8.0;
const SCROLL_MARGIN: f32 = 36.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorKey {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Backspace,
    Delete,
    Enter,
    Tab,
    Text(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditorOutcome {
    pub consumed: bool,
    pub doc_changed: bool,
    pub needs_render: bool,
    pub scroll_changed: bool,
    pub formatting_changed: bool,
    pub clipboard_write: Option<String>,
    pub open_url: Option<String>,
    pub request_open_link: bool,
    pub filter_tag: Option<String>,
    pub open_lightbox: Option<AttachmentId>,
    pub open_attachment_external: Option<AttachmentId>,
    pub open_attachment_menu: Option<(AttachmentId, i32, i32)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollMetrics {
    pub scroll_y: f32,
    pub content_height: f32,
    pub viewport_height: f32,
}

#[derive(Debug, Clone)]
struct TableResizeDrag {
    block: usize,
    divider_idx: usize,
    start_x: f32,
    initial_widths: Vec<f32>,
}

/// Stateful, headless-testable rich-text editor engine powering Folio's canvas.
pub struct RichEditor {
    doc: Document,
    selection: Selection,
    active_cell: Option<(usize, usize)>,
    pending_style: Option<SpanStyle>,
    preferred_x: Option<f32>,
    history: UndoHistory,
    layout: DocumentLayout,
    palette: EditorPalette,
    viewport_width: f32,
    viewport_height: f32,
    scale_factor: f32,
    scroll_y: f32,
    focused: bool,
    read_only: bool,
    auto_sort_checked: bool,
    caret_visible: bool,
    dragging: bool,
    table_resize: Option<TableResizeDrag>,
    hovered_table_divider: Option<(usize, usize)>,
    hovered_interactive: bool,
    pending_tag_click: Option<(String, f32, f32)>,
    pending_attachment_click: Option<(AttachmentHit, f32, f32)>,
    attachments: HashMap<AttachmentId, AttachmentRenderData>,
    last_click: Option<(Instant, f32, f32, u8)>,
    internal_clipboard: Option<(String, RichClipboardFragment)>,
    find_query: String,
    find_matches: Vec<FindMatch>,
    find_active_index: Option<usize>,
    needs_render: bool,
}

impl Default for RichEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl RichEditor {
    pub fn new() -> Self {
        let doc = Document::empty();
        let palette = EditorPalette::light();
        let mut layout = DocumentLayout::new();
        layout.sync_document(&doc, palette);

        Self {
            doc,
            selection: Selection::caret(DocPos::new(0, 0)),
            active_cell: None,
            pending_style: None,
            preferred_x: None,
            history: UndoHistory::new(),
            layout,
            palette,
            viewport_width: 720.0,
            viewport_height: 560.0,
            scale_factor: 1.0,
            scroll_y: 0.0,
            focused: false,
            read_only: false,
            auto_sort_checked: false,
            caret_visible: true,
            dragging: false,
            table_resize: None,
            hovered_table_divider: None,
            hovered_interactive: false,
            pending_tag_click: None,
            pending_attachment_click: None,
            attachments: HashMap::new(),
            last_click: None,
            internal_clipboard: None,
            find_query: String::new(),
            find_matches: Vec::new(),
            find_active_index: None,
            needs_render: true,
        }
    }

    pub fn document(&self) -> &Document {
        &self.doc
    }

    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub fn active_cell(&self) -> Option<(usize, usize)> {
        self.active_cell
    }

    /// Returns `(row, col, num_rows, num_cols)` if caret is currently focused inside a table cell.
    pub fn active_table_info(&self) -> Option<(usize, usize, usize, usize)> {
        let (r, c) = self.active_cell?;
        let (rows, cols) = table_ops::table_dimensions(&self.doc, self.selection.head.block)?;
        Some((r.min(rows - 1), c.min(cols - 1), rows, cols))
    }

    /// Returns true while hovering or dragging a resizable table column divider.
    pub fn over_table_divider(&self) -> bool {
        self.table_resize.is_some() || self.hovered_table_divider.is_some()
    }

    /// Returns true when hovering an interactive inline element (tag, link, checkbox, attachment).
    pub fn over_interactive(&self) -> bool {
        self.hovered_interactive
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn auto_sort_checked(&self) -> bool {
        self.auto_sort_checked
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn scroll_metrics(&self) -> ScrollMetrics {
        ScrollMetrics {
            scroll_y: self.scroll_y,
            content_height: self.layout.total_height(),
            viewport_height: self.viewport_height,
        }
    }

    /// Returns active block and inline formatting state (respecting pending caret marks).
    pub fn active_formatting(&self) -> ActiveFormatting {
        let mut fmt = ops::inspect_formatting(&self.doc, self.selection, self.active_cell);
        if self.selection.is_collapsed()
            && let Some(ref pending) = self.pending_style
        {
            fmt.marks = pending.marks;
            fmt.highlight = pending.highlight;
            fmt.link.clone_from(&pending.link);
        }
        fmt
    }

    /// Returns `(url, display_text)` if caret/selection sits on a link, or `("", selected_text)`
    /// to pre-populate the Link popover cleanly.
    pub fn active_link_info(&self) -> (String, String) {
        let block_text = |block_idx: usize| -> String {
            if let Some((r, c)) = self.active_cell {
                table_ops::cell_plain_text(&self.doc, block_idx, r, c)
            } else {
                self.doc
                    .blocks
                    .get(block_idx)
                    .map_or_else(String::new, folio_core::Block::plain_text)
            }
        };

        if !self.selection.is_collapsed() {
            let (start, end) = self.selection.ordered();
            let text = if start.block == end.block {
                let raw = block_text(start.block);
                let s0 = ops::clamp_to_char_boundary(&raw, start.offset);
                let s1 = ops::clamp_to_char_boundary(&raw, end.offset);
                raw[s0..s1].to_string()
            } else {
                String::new()
            };
            let url = ops::inspect_formatting(&self.doc, self.selection, self.active_cell)
                .link
                .unwrap_or_default();
            return (url, text);
        }
        if let Some((ls, le, url)) =
            ops::link_span_range_at(&self.doc, self.selection.head, self.active_cell)
        {
            let raw = block_text(self.selection.head.block);
            let s0 = ops::clamp_to_char_boundary(&raw, ls);
            let s1 = ops::clamp_to_char_boundary(&raw, le);
            return (url, raw[s0..s1].to_string());
        }
        (String::new(), String::new())
    }

    /// Returns the selected single-line text if the selection is non-empty and within a single block
    /// or table cell (used to pre-fill the Find bar on `Ctrl+F`).
    pub fn selected_single_line_text(&self) -> Option<String> {
        if self.selection.is_collapsed() {
            return None;
        }
        let (start, end) = self.selection.ordered();
        if start.block != end.block {
            return None;
        }
        let raw = if let Some((r, c)) = self.active_cell {
            table_ops::cell_plain_text(&self.doc, start.block, r, c)
        } else {
            self.doc.blocks.get(start.block)?.plain_text()
        };
        let s0 = ops::clamp_to_char_boundary(&raw, start.offset);
        let s1 = ops::clamp_to_char_boundary(&raw, end.offset);
        let slice = &raw[s0..s1];
        if slice.is_empty() || slice.contains('\n') {
            None
        } else {
            Some(slice.to_string())
        }
    }

    /// Replaces the active document (e.g., on note selection) and resets scroll/history.
    pub fn load_document(&mut self, mut doc: Document, read_only: bool) {
        ops::ensure_non_empty(&mut doc);
        self.doc = doc;
        self.read_only = read_only;
        self.selection = Selection::caret(DocPos::new(0, 0));
        self.active_cell = None;
        self.pending_style = None;
        self.preferred_x = None;
        self.history.clear();
        self.scroll_y = 0.0;
        self.dragging = false;
        self.table_resize = None;
        self.hovered_table_divider = None;
        self.hovered_interactive = false;
        self.pending_tag_click = None;
        self.pending_attachment_click = None;
        self.attachments.clear();
        self.last_click = None;
        self.caret_visible = true;
        self.layout.invalidate_all();
        self.layout
            .sync_document_with_attachments(&self.doc, self.palette, &self.attachments);
        self.recompute_find_matches(false);
        self.needs_render = true;
    }

    /// Replaces the attachment metadata/preview cache for the active document and re-syncs layout.
    pub fn set_attachment_cache(
        &mut self,
        cache: HashMap<AttachmentId, AttachmentRenderData>,
    ) -> bool {
        self.attachments = cache;
        self.layout.invalidate_all();
        self.layout
            .sync_document_with_attachments(&self.doc, self.palette, &self.attachments);
        self.clamp_scroll();
        self.needs_render = true;
        true
    }

    /// Inserts or refreshes a single attachment entry in the render cache and re-syncs layout.
    pub fn upsert_attachment_data(&mut self, data: AttachmentRenderData) {
        self.attachments.insert(data.id, data);
        self.layout.invalidate_all();
        self.layout
            .sync_document_with_attachments(&self.doc, self.palette, &self.attachments);
        self.clamp_scroll();
        self.needs_render = true;
    }

    /// Returns cached render metadata for an attachment if loaded.
    pub fn attachment_meta(&self, id: AttachmentId) -> Option<&AttachmentRenderData> {
        self.attachments.get(&id)
    }

    /// Returns the current caption stored on the first block referencing `id`.
    pub fn attachment_caption(&self, id: AttachmentId) -> String {
        self.doc
            .blocks
            .iter()
            .find_map(|b| match &b.kind {
                BlockKind::Attachment {
                    attachment_id,
                    caption,
                    ..
                } if *attachment_id == id => caption.clone(),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Inserts a `BlockKind::Attachment` node into the document with undo history support.
    pub fn insert_attachment(
        &mut self,
        attachment_id: AttachmentId,
        display: AttachmentDisplay,
        caption: Option<String>,
        now: Instant,
    ) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only {
            return outcome;
        }
        let target_sel = if self.active_cell.is_some() {
            Selection::caret(DocPos::new(self.selection.head.block, 0))
        } else {
            self.selection
        };
        if let Some(patch) = attachment_ops::insert_attachment(
            &mut self.doc,
            target_sel,
            attachment_id,
            caption,
            display,
        ) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    /// Updates the caption on an attachment block with undo history support.
    pub fn update_attachment_caption(
        &mut self,
        attachment_id: AttachmentId,
        caption: Option<String>,
        now: Instant,
    ) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only {
            return outcome;
        }
        if let Some(patch) = attachment_ops::update_attachment_caption(
            &mut self.doc,
            attachment_id,
            caption,
            self.selection,
        ) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    /// Removes the attachment block referencing `attachment_id` with undo history support.
    pub fn remove_attachment_block(
        &mut self,
        attachment_id: AttachmentId,
        now: Instant,
    ) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only {
            return outcome;
        }
        if let Some(patch) =
            attachment_ops::remove_attachment_block(&mut self.doc, attachment_id, self.selection)
        {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn set_viewport(&mut self, width: f32, height: f32, scale_factor: f32) -> bool {
        let w = width.max(180.0);
        let h = height.max(120.0);
        let s = scale_factor.clamp(0.5, 4.0);

        let changed = (self.viewport_width - w).abs() >= 0.5
            || (self.viewport_height - h).abs() >= 0.5
            || (self.scale_factor - s).abs() >= 0.01;
        if !changed {
            return false;
        }

        self.viewport_width = w;
        self.viewport_height = h;
        self.scale_factor = s;
        if self.layout.set_viewport_width(w) {
            self.layout
                .sync_document_with_attachments(&self.doc, self.palette, &self.attachments);
        }
        self.clamp_scroll();
        self.needs_render = true;
        true
    }

    pub fn set_dark_mode(&mut self, dark: bool) -> bool {
        if self.palette.dark == dark {
            return false;
        }
        self.palette = EditorPalette::for_dark_mode(dark);
        self.layout.invalidate_all();
        self.layout
            .sync_document_with_attachments(&self.doc, self.palette, &self.attachments);
        self.needs_render = true;
        true
    }

    pub fn set_auto_sort_checked(&mut self, enabled: bool, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        self.auto_sort_checked = enabled;
        if enabled && !self.read_only
            && let Some(patch) = ops::sort_all_checklists(&mut self.doc, self.selection)
        {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn set_focused(&mut self, focused: bool) -> bool {
        if self.focused == focused {
            return false;
        }
        self.focused = focused;
        self.caret_visible = focused;
        if !focused {
            self.dragging = false;
            self.history.break_coalescing();
        }
        self.needs_render = true;
        true
    }

    pub fn blink_caret(&mut self) -> bool {
        if !self.focused || self.read_only {
            return false;
        }
        self.caret_visible = !self.caret_visible;
        self.needs_render = true;
        true
    }

    pub fn scroll_by(&mut self, delta_y: f32) -> bool {
        let prev = self.scroll_y;
        self.scroll_y += delta_y;
        self.clamp_scroll();
        let moved = (self.scroll_y - prev).abs() >= 0.25;
        if moved {
            self.needs_render = true;
        }
        moved
    }

    pub fn set_scroll_y(&mut self, y: f32) -> bool {
        let prev = self.scroll_y;
        self.scroll_y = y;
        self.clamp_scroll();
        let moved = (self.scroll_y - prev).abs() >= 0.25;
        if moved {
            self.needs_render = true;
        }
        moved
    }

    // -------------------------------------------------------------------------
    // Phase 2B Formatting, List, Checklist & Structured Block Commands
    // -------------------------------------------------------------------------

    pub fn set_block_style(&mut self, style: TextStyle, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only {
            return outcome;
        }
        if let Some(patch) = ops::set_block_style(&mut self.doc, self.selection, style) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn toggle_mark(&mut self, mark: MarkFlags, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only {
            return outcome;
        }
        if self.selection.is_collapsed() {
            let mut style = self.pending_style.clone().unwrap_or_else(|| {
                ops::style_at_pos(&self.doc, self.selection.head, self.active_cell)
            });
            style.marks.toggle(mark);
            self.pending_style = Some(style);
            outcome.consumed = true;
            outcome.formatting_changed = true;
            return outcome;
        }
        if let Some(patch) =
            ops::toggle_inline_mark(&mut self.doc, self.selection, mark, self.active_cell)
        {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn set_highlight(
        &mut self,
        color: Option<HighlightColor>,
        now: Instant,
    ) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only {
            return outcome;
        }
        if self.selection.is_collapsed() {
            let mut style = self.pending_style.clone().unwrap_or_else(|| {
                ops::style_at_pos(&self.doc, self.selection.head, self.active_cell)
            });
            style.highlight = color;
            self.pending_style = Some(style);
            outcome.consumed = true;
            outcome.formatting_changed = true;
            return outcome;
        }
        if let Some(patch) =
            ops::set_highlight(&mut self.doc, self.selection, color, self.active_cell)
        {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn set_link(
        &mut self,
        raw_url: Option<&str>,
        display_text: Option<&str>,
        now: Instant,
    ) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only {
            return outcome;
        }
        if let Some(patch) = ops::set_link(
            &mut self.doc,
            self.selection,
            raw_url,
            display_text,
            self.active_cell,
        ) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn toggle_list(&mut self, list_type: ListType, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only || self.active_cell.is_some() {
            return outcome;
        }
        if let Some(patch) = ops::toggle_list_type(&mut self.doc, self.selection, list_type) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn indent_list(&mut self, delta: i8, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only || self.active_cell.is_some() {
            return outcome;
        }
        if let Some(patch) = ops::indent_list_items(&mut self.doc, self.selection, delta) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn toggle_blockquote(&mut self, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only || self.active_cell.is_some() {
            return outcome;
        }
        if let Some(patch) = ops::toggle_blockquote(&mut self.doc, self.selection) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn toggle_code_block(&mut self, language: Option<String>, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only || self.active_cell.is_some() {
            return outcome;
        }
        if let Some(patch) = ops::toggle_code_block(&mut self.doc, self.selection, language) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn insert_divider(&mut self, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only || self.active_cell.is_some() {
            return outcome;
        }
        if let Some(patch) = ops::insert_divider(&mut self.doc, self.selection) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    // -------------------------------------------------------------------------
    // Phase 2B.5 — Isolated Resizable Table Commands
    // -------------------------------------------------------------------------

    pub fn insert_table(&mut self, rows: usize, cols: usize, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only {
            return outcome;
        }
        let target_sel = if self.active_cell.is_some() {
            Selection::caret(DocPos::new(self.selection.head.block, 0))
        } else {
            self.selection
        };
        if let Some(patch) = table_ops::insert_table(&mut self.doc, target_sel, rows, cols) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn table_add_row_above(&mut self, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        let Some((row, col)) = self.active_cell else {
            return outcome;
        };
        if !self.read_only
            && let Some(patch) = table_ops::add_row(
                &mut self.doc,
                self.selection.head.block,
                row,
                self.selection,
                (row, col),
            )
        {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn table_add_row_below(&mut self, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        let Some((row, col)) = self.active_cell else {
            return outcome;
        };
        if !self.read_only
            && let Some(patch) = table_ops::add_row(
                &mut self.doc,
                self.selection.head.block,
                row + 1,
                self.selection,
                (row, col),
            )
        {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn table_remove_row(&mut self, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        let Some((row, col)) = self.active_cell else {
            return outcome;
        };
        if !self.read_only
            && let Some(patch) = table_ops::remove_row(
                &mut self.doc,
                self.selection.head.block,
                row,
                self.selection,
                (row, col),
            )
        {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn table_add_col_left(&mut self, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        let Some((row, col)) = self.active_cell else {
            return outcome;
        };
        if !self.read_only
            && let Some(patch) = table_ops::add_column(
                &mut self.doc,
                self.selection.head.block,
                col,
                self.selection,
                (row, col),
            )
        {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn table_add_col_right(&mut self, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        let Some((row, col)) = self.active_cell else {
            return outcome;
        };
        if !self.read_only
            && let Some(patch) = table_ops::add_column(
                &mut self.doc,
                self.selection.head.block,
                col + 1,
                self.selection,
                (row, col),
            )
        {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn table_remove_col(&mut self, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        let Some((row, col)) = self.active_cell else {
            return outcome;
        };
        if !self.read_only
            && let Some(patch) = table_ops::remove_column(
                &mut self.doc,
                self.selection.head.block,
                col,
                self.selection,
                (row, col),
            )
        {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    pub fn table_delete(&mut self, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.active_cell.is_none() || self.read_only {
            return outcome;
        }
        if let Some(patch) = table_ops::delete_table(
            &mut self.doc,
            self.selection.head.block,
            self.selection,
            self.active_cell,
        ) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
        }
        outcome
    }

    // -------------------------------------------------------------------------
    // Phase 2B.4 — In-Note Find & Replace
    // -------------------------------------------------------------------------

    pub fn find_query(&self) -> &str {
        &self.find_query
    }

    /// Returns `(current_1based, total_matches)`.
    pub fn find_status(&self) -> (usize, usize) {
        let total = self.find_matches.len();
        let cur = self.find_active_index.map_or(0, |i| i + 1);
        (cur, total)
    }

    pub fn set_find_query(&mut self, query: &str) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        self.find_query = query.to_string();
        let scrolled = self.recompute_find_matches(true);
        self.needs_render = true;
        outcome.consumed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
        outcome
    }

    pub fn clear_find(&mut self) -> EditorOutcome {
        if self.find_query.is_empty() && self.find_matches.is_empty() {
            return EditorOutcome::default();
        }
        self.find_query.clear();
        self.find_matches.clear();
        self.find_active_index = None;
        self.needs_render = true;
        EditorOutcome {
            consumed: true,
            needs_render: true,
            ..Default::default()
        }
    }

    pub fn find_next(&mut self) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.find_matches.is_empty() {
            return outcome;
        }
        let next = match self.find_active_index {
            Some(i) => (i + 1) % self.find_matches.len(),
            None => 0,
        };
        self.find_active_index = Some(next);
        let scrolled = self.scroll_to_active_match();
        self.needs_render = true;
        outcome.consumed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
        outcome
    }

    pub fn find_prev(&mut self) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.find_matches.is_empty() {
            return outcome;
        }
        let prev = match self.find_active_index {
            Some(0) | None => self.find_matches.len() - 1,
            Some(i) => i - 1,
        };
        self.find_active_index = Some(prev);
        let scrolled = self.scroll_to_active_match();
        self.needs_render = true;
        outcome.consumed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
        outcome
    }

    pub fn replace_current(&mut self, replacement: &str, now: Instant) -> EditorOutcome {
        let mut outcome = EditorOutcome::default();
        if self.read_only || self.find_matches.is_empty() {
            return outcome;
        }
        let active_idx = self.find_active_index.unwrap_or(0).min(self.find_matches.len() - 1);
        let target = self.find_matches[active_idx];
        if let Some(patch) = ops::replace_match(
            &mut self.doc,
            target,
            replacement,
            self.selection,
            self.active_cell,
        ) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
            if !self.find_matches.is_empty() {
                let next = active_idx.min(self.find_matches.len() - 1);
                self.find_active_index = Some(next);
                if self.scroll_to_active_match() {
                    outcome.scroll_changed = true;
                }
            }
        }
        outcome
    }

    pub fn replace_all(&mut self, replacement: &str, now: Instant) -> (EditorOutcome, usize) {
        let mut outcome = EditorOutcome::default();
        if self.read_only || self.find_query.is_empty() {
            return (outcome, 0);
        }
        let query = self.find_query.clone();
        if let Some((patch, count)) = ops::replace_all_matches(
            &mut self.doc,
            &query,
            replacement,
            self.selection,
            self.active_cell,
        ) {
            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
            return (outcome, count);
        }
        (outcome, 0)
    }

    fn recompute_find_matches(&mut self, jump_to_nearest: bool) -> bool {
        self.find_matches = ops::find_all_matches(&self.doc, &self.find_query);
        if self.find_matches.is_empty() {
            self.find_active_index = None;
            return false;
        }

        if jump_to_nearest {
            let caret = self.selection.head;
            let idx = self
                .find_matches
                .iter()
                .position(|m| {
                    m.block > caret.block || (m.block == caret.block && m.start >= caret.offset)
                })
                .unwrap_or(0);
            self.find_active_index = Some(idx);
            return self.scroll_to_active_match();
        }

        if let Some(cur) = self.find_active_index {
            self.find_active_index = Some(cur.min(self.find_matches.len() - 1));
        } else {
            self.find_active_index = Some(0);
        }
        false
    }

    fn scroll_to_active_match(&mut self) -> bool {
        let Some(idx) = self.find_active_index else {
            return false;
        };
        let Some(m) = self.find_matches.get(idx).copied() else {
            return false;
        };
        let mut rects = Vec::new();
        self.layout.match_rects(m, &mut rects);
        let Some(first) = rects.first().copied() else {
            return false;
        };
        let prev = self.scroll_y;
        let top_limit = self.scroll_y + SCROLL_MARGIN;
        let bot_limit = self.scroll_y + self.viewport_height - SCROLL_MARGIN;
        if first.y < top_limit || first.y + first.height > bot_limit {
            self.scroll_y = first.y - (self.viewport_height * 0.35);
            self.clamp_scroll();
        }
        (self.scroll_y - prev).abs() >= 0.25
    }

    // -------------------------------------------------------------------------
    // Pointer & Keyboard Input
    // -------------------------------------------------------------------------

    /// Tracks non-pressed pointer hover to highlight draggable table column dividers and
    /// interactive inline targets (`#tags`, checkboxes, links, attachments).
    pub fn pointer_hover(&mut self, x: f32, y: f32) -> EditorOutcome {
        if self.table_resize.is_some() {
            return EditorOutcome::default();
        }
        let doc_y = y + self.scroll_y;
        let interactive = self.layout.hit_test_checkbox(x, doc_y).is_some()
            || self
                .layout
                .hit_test_attachment(x, doc_y, self.scroll_y)
                .is_some()
            || self.layout.tag_at_point(&self.doc, x, doc_y).is_some()
            || self.layout.link_at_point(&self.doc, x, doc_y).is_some();
        self.hovered_interactive = interactive;

        if self.read_only {
            return EditorOutcome::default();
        }
        let hit = self.layout.hit_test_table_divider(x, doc_y);
        if hit != self.hovered_table_divider {
            self.hovered_table_divider = hit;
            self.needs_render = true;
            return EditorOutcome {
                needs_render: true,
                ..Default::default()
            };
        }
        EditorOutcome::default()
    }

    /// Handles secondary (right) click at viewport-local logical coordinates `(x, y)`.
    pub fn secondary_click(&mut self, x: f32, y: f32) -> EditorOutcome {
        let doc_y = y + self.scroll_y;
        if let Some(hit) = self.layout.hit_test_attachment(x, doc_y, self.scroll_y) {
            self.dragging = false;
            self.pending_tag_click = None;
            self.pending_attachment_click = None;
            self.active_cell = None;
            self.selection = Selection::caret(DocPos::new(hit.block_idx, 0));
            self.needs_render = true;
            return EditorOutcome {
                consumed: true,
                needs_render: true,
                open_attachment_menu: Some((hit.attachment_id, x.round() as i32, y.round() as i32)),
                ..Default::default()
            };
        }
        EditorOutcome::default()
    }

    /// Handles pointer press at viewport-local logical coordinates `(x, y)`.
    /// Supports table column divider drags, table cell editing, interactive checklist toggles,
    /// attachment cards/lightbox, inline `#tag` filtering, single-click caret placement,
    /// `Shift+Click` range extension, double-click word selection, and triple-click paragraph selection.
    pub fn pointer_down(&mut self, x: f32, y: f32, shift: bool, now: Instant) -> EditorOutcome {
        self.pointer_down_with_mods(x, y, shift, false, now)
    }

    /// Extended pointer press supporting `ctrl` for `Ctrl+Click` link and tag activation.
    pub fn pointer_down_with_mods(
        &mut self,
        x: f32,
        y: f32,
        shift: bool,
        ctrl: bool,
        now: Instant,
    ) -> EditorOutcome {
        self.history.break_coalescing();
        self.pending_style = None;
        self.pending_tag_click = None;
        self.pending_attachment_click = None;
        self.caret_visible = true;
        self.preferred_x = None;

        let doc_y = y + self.scroll_y;

        // 1. Draggable table column divider hit.
        if !self.read_only
            && let Some((blk_idx, div_idx)) = self.layout.hit_test_table_divider(x, doc_y)
            && let Some(BlockKind::Table { col_widths, .. }) =
                self.doc.blocks.get(blk_idx).map(|b| &b.kind)
        {
            self.dragging = false;
            self.last_click = None;
            self.hovered_table_divider = Some((blk_idx, div_idx));
            self.table_resize = Some(TableResizeDrag {
                block: blk_idx,
                divider_idx: div_idx,
                start_x: x,
                initial_widths: col_widths.clone(),
            });
            self.needs_render = true;
            return EditorOutcome {
                consumed: true,
                needs_render: true,
                ..Default::default()
            };
        }

        // 2. Interactive checklist circle click toggles checked state cleanly.
        if let Some(cb_block) = self.layout.hit_test_checkbox(x, doc_y) {
            self.dragging = false;
            self.last_click = None;
            self.active_cell = None;
            let mut outcome = EditorOutcome {
                consumed: true,
                needs_render: true,
                ..Default::default()
            };
            if !self.read_only
                && let Some(patch) = ops::toggle_checklist_item(
                    &mut self.doc,
                    cb_block,
                    self.auto_sort_checked,
                    self.selection,
                )
            {
                self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
            }
            return outcome;
        }

        // 2b. Attachment card / image / `•••` menu pill click.
        if let Some(hit) = self.layout.hit_test_attachment(x, doc_y, self.scroll_y) {
            self.dragging = false;
            self.last_click = None;
            self.active_cell = None;
            self.selection = Selection::caret(DocPos::new(hit.block_idx, 0));
            self.needs_render = true;
            if hit.hit_menu_button {
                return EditorOutcome {
                    consumed: true,
                    needs_render: true,
                    open_attachment_menu: Some((
                        hit.attachment_id,
                        x.round() as i32,
                        y.round() as i32,
                    )),
                    ..Default::default()
                };
            }
            self.pending_attachment_click = Some((hit, x, y));
            return EditorOutcome {
                consumed: true,
                needs_render: true,
                formatting_changed: true,
                ..Default::default()
            };
        }

        // 3. Ctrl+Click on a link opens the URL safely without disturbing selection.
        if ctrl && let Some(url) = self.layout.link_at_point(&self.doc, x, doc_y) {
            self.dragging = false;
            return EditorOutcome {
                consumed: true,
                open_url: Some(url),
                ..Default::default()
            };
        }

        // 3b. Ctrl+Click on an inline #tag filters immediately without disturbing selection.
        if ctrl && let Some(tag_norm) = self.layout.tag_at_point(&self.doc, x, doc_y) {
            self.dragging = false;
            return EditorOutcome {
                consumed: true,
                filter_tag: Some(tag_norm),
                ..Default::default()
            };
        }

        let click_count = match self.last_click {
            Some((prev_t, px, py, count))
                if now.saturating_duration_since(prev_t) <= MULTI_CLICK_WINDOW
                    && (px - x).hypot(py - y) <= MULTI_CLICK_MAX_DIST =>
            {
                if count >= 3 { 1 } else { count + 1 }
            }
            _ => 1,
        };
        self.last_click = Some((now, x, y, click_count));

        // 4. Table cell click / double-click / triple-click.
        if let Some((blk_idx, row, col, offset)) =
            self.layout.hit_test_table_cell(&self.doc, x, doc_y)
        {
            let same_cell =
                self.active_cell == Some((row, col)) && self.selection.head.block == blk_idx;
            self.active_cell = Some((row, col));
            let hit = DocPos::new(blk_idx, offset);
            match click_count {
                1 => {
                    if shift && same_cell {
                        self.selection.head = hit;
                    } else {
                        self.selection = Selection::caret(hit);
                    }
                    self.dragging = true;
                }
                2 => {
                    let text = table_ops::cell_plain_text(&self.doc, blk_idx, row, col);
                    let (ws, we) = ops::word_range_at(&text, offset);
                    self.selection =
                        Selection::new(DocPos::new(blk_idx, ws), DocPos::new(blk_idx, we));
                    self.dragging = false;
                }
                _ => {
                    let len = table_ops::cell_text_len(&self.doc, blk_idx, row, col);
                    self.selection =
                        Selection::new(DocPos::new(blk_idx, 0), DocPos::new(blk_idx, len));
                    self.dragging = false;
                }
            }
            self.needs_render = true;
            return EditorOutcome {
                consumed: true,
                needs_render: true,
                formatting_changed: true,
                ..Default::default()
            };
        }

        // 5. Regular block click.
        self.active_cell = None;
        let hit = self.layout.hit_test(&self.doc, x, doc_y);

        match click_count {
            1 => {
                if shift {
                    self.selection.head = hit;
                } else {
                    self.selection = Selection::caret(hit);
                    if let Some(tag_norm) = self.layout.tag_at_point(&self.doc, x, doc_y) {
                        self.pending_tag_click = Some((tag_norm, x, y));
                    }
                }
                self.dragging = true;
            }
            2 => {
                let text = self.doc.blocks[hit.block].plain_text();
                let (ws, we) = ops::word_range_at(&text, hit.offset);
                self.selection =
                    Selection::new(DocPos::new(hit.block, ws), DocPos::new(hit.block, we));
                self.dragging = false;
            }
            _ => {
                let len = ops::block_text_len(&self.doc.blocks[hit.block]);
                self.selection =
                    Selection::new(DocPos::new(hit.block, 0), DocPos::new(hit.block, len));
                self.dragging = false;
            }
        }

        self.needs_render = true;
        EditorOutcome {
            consumed: true,
            needs_render: true,
            formatting_changed: true,
            ..Default::default()
        }
    }

    /// Extends drag selection or updates live table column divider resizing while pointer is held.
    pub fn pointer_move(&mut self, x: f32, y: f32) -> EditorOutcome {
        if let Some((_, px, py)) = self.pending_tag_click
            && (x - px).hypot(y - py) > 5.0
        {
            self.pending_tag_click = None;
        }
        if let Some((_, px, py)) = self.pending_attachment_click
            && (x - px).hypot(y - py) > 5.0
        {
            self.pending_attachment_click = None;
        }
        if let Some(ref drag) = self.table_resize {
            let table_w = self.layout.column_width().max(120.0);
            let delta_frac = (x - drag.start_x) / table_w;
            let next_widths =
                table_ops::resize_column_pair(&drag.initial_widths, drag.divider_idx, delta_frac);
            if let Some(BlockKind::Table { col_widths, .. }) =
                self.doc.blocks.get_mut(drag.block).map(|b| &mut b.kind)
            {
                *col_widths = next_widths;
                self.layout.mark_blocks_dirty(drag.block..drag.block + 1);
                self.layout
                    .sync_document_with_attachments(&self.doc, self.palette, &self.attachments);
                self.needs_render = true;
                return EditorOutcome {
                    consumed: true,
                    needs_render: true,
                    ..Default::default()
                };
            }
            return EditorOutcome::default();
        }

        if !self.dragging {
            return self.pointer_hover(x, y);
        }

        let mut scroll_changed = false;
        if y < 12.0 {
            scroll_changed = self.scroll_by(-18.0);
        } else if y > self.viewport_height - 12.0 {
            scroll_changed = self.scroll_by(18.0);
        }

        let doc_y = y + self.scroll_y;

        if let Some((ar, ac)) = self.active_cell {
            let blk_idx = self.selection.head.block;
            if let Some(tbl) = self.layout.table_layout_at(blk_idx) {
                let table_y = self.layout.blocks[blk_idx].text_y;
                let (_, _, raw_off) = tbl.hit_test_cell(
                    self.layout.column_x(),
                    table_y,
                    x,
                    table_y + tbl.row_y_offsets[ar] + crate::table::TABLE_CELL_PAD_Y
                        + (doc_y - table_y - tbl.row_y_offsets[ar] - crate::table::TABLE_CELL_PAD_Y)
                            .clamp(0.0, tbl.cells[ar][ac].content_height),
                );
                // Re-hit strictly inside active cell (ar, ac) so drag selection stays inside the cell.
                let cell_x = x.clamp(
                    self.layout.column_x() + tbl.col_x_offsets[ac] + 1.0,
                    self.layout.column_x() + tbl.col_x_offsets[ac + 1] - 1.0,
                );
                let cell_y = doc_y.clamp(
                    table_y + tbl.row_y_offsets[ar] + 1.0,
                    table_y + tbl.row_y_offsets[ar + 1] - 1.0,
                );
                let (_, _, off) = tbl.hit_test_cell(self.layout.column_x(), table_y, cell_x, cell_y);
                let text = table_ops::cell_plain_text(&self.doc, blk_idx, ar, ac);
                let hit = DocPos::new(blk_idx, ops::clamp_to_char_boundary(&text, off.min(raw_off.max(off))));
                if self.selection.head != hit || scroll_changed {
                    self.selection.head = hit;
                    self.pending_style = None;
                    self.caret_visible = true;
                    self.needs_render = true;
                    return EditorOutcome {
                        consumed: true,
                        needs_render: true,
                        scroll_changed,
                        formatting_changed: true,
                        ..Default::default()
                    };
                }
            }
            return EditorOutcome::default();
        }

        let hit = self.layout.hit_test(&self.doc, x, doc_y);
        if self.selection.head != hit || scroll_changed {
            self.selection.head = hit;
            self.pending_style = None;
            self.caret_visible = true;
            self.needs_render = true;
            return EditorOutcome {
                consumed: true,
                needs_render: true,
                scroll_changed,
                formatting_changed: true,
                ..Default::default()
            };
        }
        EditorOutcome::default()
    }

    pub fn pointer_up(&mut self) {
        let _ = self.pointer_up_with_time(Instant::now());
    }

    /// Finishes drag selection, emits pending `#tag` filter or attachment activation, or commits table resize.
    pub fn pointer_up_with_time(&mut self, now: Instant) -> EditorOutcome {
        self.dragging = false;
        let mut outcome = EditorOutcome::default();
        if let Some((tag_norm, _, _)) = self.pending_tag_click.take()
            && self.selection.is_collapsed()
        {
            outcome.filter_tag = Some(tag_norm);
        }
        if let Some((hit, _, _)) = self.pending_attachment_click.take() {
            if hit.is_image {
                outcome.open_lightbox = Some(hit.attachment_id);
            } else {
                outcome.open_attachment_external = Some(hit.attachment_id);
            }
        }
        if let Some(drag) = self.table_resize.take() {
            self.hovered_table_divider = None;
            if let Some(BlockKind::Table { col_widths, .. }) =
                self.doc.blocks.get(drag.block).map(|b| &b.kind)
            {
                let final_widths = col_widths.clone();
                if let Some(patch) = table_ops::commit_column_widths(
                    &mut self.doc,
                    drag.block,
                    drag.initial_widths,
                    final_widths,
                    self.selection,
                    self.active_cell,
                ) {
                    self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                } else {
                    self.needs_render = true;
                    outcome.needs_render = true;
                }
            }
        }
        outcome
    }

    /// Processes keyboard input, returning whether the key was consumed, whether the document
    /// changed, and any clipboard text to write to the OS clipboard.
    pub fn key_pressed<F>(
        &mut self,
        key: &EditorKey,
        mods: KeyModifiers,
        read_clipboard: F,
        now: Instant,
    ) -> EditorOutcome
    where
        F: FnOnce() -> Option<String>,
    {
        if let Some((row, col)) = self.active_cell {
            return self.key_pressed_in_table_cell(row, col, key, mods, read_clipboard, now);
        }

        let mut outcome = EditorOutcome::default();
        let primary_ctrl = mods.ctrl && !mods.alt;

        // Shortcut actions (Ctrl+A / C / X / V / Z / Y + Phase 2B formatting shortcuts)
        if primary_ctrl && let EditorKey::Text(ref t) = *key {
            let lower = t.to_ascii_lowercase();
            match lower.as_str() {
                "a" if !mods.shift => {
                    self.history.break_coalescing();
                    self.pending_style = None;
                    self.selection = ops::select_all(&self.doc);
                    self.preferred_x = None;
                    self.caret_visible = true;
                    self.needs_render = true;
                    outcome.consumed = true;
                    outcome.needs_render = true;
                    outcome.formatting_changed = true;
                    return outcome;
                }
                "c" if !mods.shift => {
                    if let Some(frag) = ops::extract_selection_fragment(&self.doc, self.selection) {
                        let plain = frag.to_plain_text();
                        self.internal_clipboard = Some((plain.clone(), frag));
                        outcome.clipboard_write = Some(plain);
                    }
                    outcome.consumed = true;
                    return outcome;
                }
                "x" if !mods.shift => {
                    outcome.consumed = true;
                    if self.read_only {
                        return outcome;
                    }
                    if let Some(frag) = ops::extract_selection_fragment(&self.doc, self.selection) {
                        let plain = frag.to_plain_text();
                        self.internal_clipboard = Some((plain.clone(), frag));
                        outcome.clipboard_write = Some(plain);
                        if let Some(patch) = ops::delete_selection(&mut self.doc, self.selection) {
                            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                        }
                    }
                    return outcome;
                }
                "x" if mods.shift => {
                    return self.toggle_mark(MarkFlags::STRIKETHROUGH, now);
                }
                "v" if !mods.shift => {
                    outcome.consumed = true;
                    if self.read_only {
                        return outcome;
                    }
                    if let Some(os_text) = read_clipboard() {
                        let patch = match self.internal_clipboard {
                            Some((ref cached_plain, ref frag)) if *cached_plain == os_text => {
                                ops::insert_rich_fragment(&mut self.doc, self.selection, frag)
                            }
                            _ => ops::insert_text(&mut self.doc, self.selection, &os_text),
                        };
                        if let Some(patch) = patch {
                            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                        }
                    }
                    return outcome;
                }
                "z" if !mods.shift => {
                    outcome.consumed = true;
                    if !self.read_only
                        && let Some((restored_sel, restored_cell)) =
                            self.history.undo_with_cell(&mut self.doc)
                    {
                        self.finish_history_restore(restored_sel, restored_cell, &mut outcome);
                    }
                    return outcome;
                }
                "z" if mods.shift => {
                    outcome.consumed = true;
                    if !self.read_only
                        && let Some((restored_sel, restored_cell)) =
                            self.history.redo_with_cell(&mut self.doc)
                    {
                        self.finish_history_restore(restored_sel, restored_cell, &mut outcome);
                    }
                    return outcome;
                }
                "y" if !mods.shift => {
                    outcome.consumed = true;
                    if !self.read_only
                        && let Some((restored_sel, restored_cell)) =
                            self.history.redo_with_cell(&mut self.doc)
                    {
                        self.finish_history_restore(restored_sel, restored_cell, &mut outcome);
                    }
                    return outcome;
                }
                "b" if !mods.shift => {
                    return self.toggle_mark(MarkFlags::BOLD, now);
                }
                "i" if !mods.shift => {
                    return self.toggle_mark(MarkFlags::ITALIC, now);
                }
                "u" if !mods.shift => {
                    return self.toggle_mark(MarkFlags::UNDERLINE, now);
                }
                "e" if !mods.shift => {
                    return self.toggle_mark(MarkFlags::CODE, now);
                }
                "k" if !mods.shift => {
                    if !self.read_only {
                        outcome.consumed = true;
                        outcome.request_open_link = true;
                    }
                    return outcome;
                }
                "h" if mods.shift => {
                    let cur = self.active_formatting().highlight;
                    let next = if cur.is_some() {
                        None
                    } else {
                        Some(HighlightColor::Yellow)
                    };
                    return self.set_highlight(next, now);
                }
                "l" | "9" | "(" if mods.shift => {
                    return self.toggle_list(ListType::Checklist, now);
                }
                "m" if mods.shift => {
                    return self.set_block_style(TextStyle::Monospaced, now);
                }
                "1" | "!" if mods.shift => {
                    return self.set_block_style(TextStyle::Title, now);
                }
                "2" | "@" if mods.shift => {
                    return self.set_block_style(TextStyle::Heading, now);
                }
                "3" | "#" if mods.shift => {
                    return self.set_block_style(TextStyle::Subheading, now);
                }
                "0" | ")" if mods.shift => {
                    return self.set_block_style(TextStyle::Body, now);
                }
                "7" | "&" if mods.shift => {
                    return self.toggle_list(ListType::Numbered, now);
                }
                "8" | "*" if mods.shift => {
                    return self.toggle_list(ListType::Bulleted, now);
                }
                _ => {
                    // Let app-level shortcuts (Ctrl+N, Ctrl+F, Ctrl+Shift+F, Ctrl+\) bubble up.
                    return outcome;
                }
            }
        }

        // Ignore Alt-modified text so desktop/menu shortcuts bubble cleanly.
        if mods.alt && matches!(key, EditorKey::Text(_)) {
            return outcome;
        }

        match key {
            EditorKey::Left => {
                self.history.break_coalescing();
                let next = if !mods.shift && !self.selection.is_collapsed() {
                    self.selection.ordered().0
                } else {
                    ops::move_left(&self.doc, self.selection.head, mods.ctrl)
                };
                if !mods.shift && self.try_enter_table_block(next.block, true, &mut outcome) {
                    return outcome;
                }
                self.update_navigation(next, mods.shift, false, &mut outcome);
            }
            EditorKey::Right => {
                self.history.break_coalescing();
                let next = if !mods.shift && !self.selection.is_collapsed() {
                    self.selection.ordered().1
                } else {
                    ops::move_right(&self.doc, self.selection.head, mods.ctrl)
                };
                if !mods.shift && self.try_enter_table_block(next.block, false, &mut outcome) {
                    return outcome;
                }
                self.update_navigation(next, mods.shift, false, &mut outcome);
            }
            EditorKey::Up => {
                self.history.break_coalescing();
                let pref_x = self.ensure_preferred_x();
                let base = if !mods.shift && !self.selection.is_collapsed() {
                    self.selection.ordered().0
                } else {
                    self.selection.head
                };
                let next = self.layout.move_vertical(&self.doc, base, -1, pref_x);
                if !mods.shift && self.try_enter_table_block(next.block, true, &mut outcome) {
                    return outcome;
                }
                self.update_navigation(next, mods.shift, true, &mut outcome);
            }
            EditorKey::Down => {
                self.history.break_coalescing();
                let pref_x = self.ensure_preferred_x();
                let base = if !mods.shift && !self.selection.is_collapsed() {
                    self.selection.ordered().1
                } else {
                    self.selection.head
                };
                let next = self.layout.move_vertical(&self.doc, base, 1, pref_x);
                if !mods.shift && self.try_enter_table_block(next.block, false, &mut outcome) {
                    return outcome;
                }
                self.update_navigation(next, mods.shift, true, &mut outcome);
            }
            EditorKey::Home => {
                self.history.break_coalescing();
                let next = if mods.ctrl {
                    DocPos::new(0, 0)
                } else {
                    let (start, _) = self.layout.visual_line_bounds(&self.doc, self.selection.head);
                    DocPos::new(self.selection.head.block, start)
                };
                self.update_navigation(next, mods.shift, false, &mut outcome);
            }
            EditorKey::End => {
                self.history.break_coalescing();
                let next = if mods.ctrl {
                    ops::doc_end(&self.doc)
                } else {
                    let (_, end) = self.layout.visual_line_bounds(&self.doc, self.selection.head);
                    DocPos::new(self.selection.head.block, end)
                };
                self.update_navigation(next, mods.shift, false, &mut outcome);
            }
            EditorKey::PageUp => {
                self.history.break_coalescing();
                let pref_x = self.ensure_preferred_x();
                let caret = self.layout.caret_rect(self.selection.head);
                let step = (self.viewport_height * 0.85).max(80.0);
                let target_y = (caret.y - step).max(0.0);
                let next = self.layout.hit_test(&self.doc, pref_x, target_y);
                self.update_navigation(next, mods.shift, true, &mut outcome);
            }
            EditorKey::PageDown => {
                self.history.break_coalescing();
                let pref_x = self.ensure_preferred_x();
                let caret = self.layout.caret_rect(self.selection.head);
                let step = (self.viewport_height * 0.85).max(80.0);
                let target_y = caret.y + step;
                let next = self.layout.hit_test(&self.doc, pref_x, target_y);
                self.update_navigation(next, mods.shift, true, &mut outcome);
            }
            EditorKey::Backspace => {
                outcome.consumed = true;
                if !self.read_only
                    && let Some(patch) = ops::backspace(&mut self.doc, self.selection, mods.ctrl)
                {
                    let kind = if mods.ctrl {
                        EditKind::Discrete
                    } else {
                        EditKind::Backspace
                    };
                    self.finish_edit(patch, kind, now, &mut outcome);
                }
            }
            EditorKey::Delete => {
                outcome.consumed = true;
                if !self.read_only
                    && let Some(patch) =
                        ops::delete_forward(&mut self.doc, self.selection, mods.ctrl)
                {
                    let kind = if mods.ctrl {
                        EditKind::Discrete
                    } else {
                        EditKind::DeleteForward
                    };
                    self.finish_edit(patch, kind, now, &mut outcome);
                }
            }
            EditorKey::Enter => {
                outcome.consumed = true;
                if !self.read_only
                    && let Some(patch) =
                        ops::insert_newline(&mut self.doc, self.selection, mods.ctrl || mods.shift)
                {
                    self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                }
            }
            EditorKey::Tab => {
                outcome.consumed = true;
                if !self.read_only {
                    let (start, end) = self.selection.ordered();
                    let touches_list = self.doc.blocks[start.block..=end.block]
                        .iter()
                        .any(|b| matches!(b.kind, BlockKind::ListItem { .. }));
                    let in_code_block = matches!(
                        self.doc.blocks.get(self.selection.head.block).map(|b| &b.kind),
                        Some(BlockKind::CodeBlock { .. })
                    );

                    if touches_list {
                        let delta = if mods.shift { -1 } else { 1 };
                        if let Some(patch) =
                            ops::indent_list_items(&mut self.doc, self.selection, delta)
                        {
                            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                        }
                    } else if in_code_block && mods.shift {
                        if let Some(patch) =
                            ops::outdent_code_block_line(&mut self.doc, self.selection)
                        {
                            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                        }
                    } else if !mods.shift
                        && let Some(patch) = ops::insert_text_styled(
                            &mut self.doc,
                            self.selection,
                            "    ",
                            self.pending_style.as_ref(),
                        )
                    {
                        self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                    }
                }
            }
            EditorKey::Text(s) => {
                if !s.is_empty() && !s.chars().all(char::is_control) {
                    outcome.consumed = true;
                    if !self.read_only {
                        let cleaned: String = s
                            .chars()
                            .filter(|c| !c.is_control() || *c == '\t')
                            .collect();
                        if !cleaned.is_empty()
                            && let Some(patch) = ops::insert_text_styled(
                                &mut self.doc,
                                self.selection,
                                &cleaned,
                                self.pending_style.as_ref(),
                            )
                        {
                            let is_ws = cleaned.chars().all(char::is_whitespace);
                            let kind = if cleaned.chars().count() == 1 {
                                EditKind::InsertChar {
                                    is_whitespace: is_ws,
                                }
                            } else {
                                EditKind::Discrete
                            };
                            self.finish_edit(patch, kind, now, &mut outcome);
                        }
                    }
                }
            }
        }

        outcome
    }

    fn try_enter_table_block(
        &mut self,
        block_idx: usize,
        from_end: bool,
        outcome: &mut EditorOutcome,
    ) -> bool {
        let Some((rows, cols)) = table_ops::table_dimensions(&self.doc, block_idx) else {
            return false;
        };
        let (target_r, target_c, offset) = if from_end {
            let r = rows - 1;
            let c = cols - 1;
            (r, c, table_ops::cell_text_len(&self.doc, block_idx, r, c))
        } else {
            (0, 0, 0)
        };
        self.active_cell = Some((target_r, target_c));
        self.selection = Selection::caret(DocPos::new(block_idx, offset));
        self.pending_style = None;
        self.preferred_x = None;
        self.caret_visible = true;
        let scrolled = self.ensure_caret_visible();
        self.needs_render = true;
        outcome.consumed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
        outcome.formatting_changed = true;
        true
    }

    /// Isolated keyboard input handler when focused inside a `BlockKind::Table` cell.
    fn key_pressed_in_table_cell<F>(
        &mut self,
        row: usize,
        col: usize,
        key: &EditorKey,
        mods: KeyModifiers,
        read_clipboard: F,
        now: Instant,
    ) -> EditorOutcome
    where
        F: FnOnce() -> Option<String>,
    {
        let mut outcome = EditorOutcome::default();
        let block_idx = self.selection.head.block;
        let Some((num_rows, num_cols)) = table_ops::table_dimensions(&self.doc, block_idx) else {
            self.active_cell = None;
            return outcome;
        };
        let row = row.min(num_rows - 1);
        let col = col.min(num_cols - 1);
        let primary_ctrl = mods.ctrl && !mods.alt;

        if primary_ctrl && let EditorKey::Text(ref t) = *key {
            let lower = t.to_ascii_lowercase();
            match lower.as_str() {
                "a" if !mods.shift => {
                    self.history.break_coalescing();
                    let len = table_ops::cell_text_len(&self.doc, block_idx, row, col);
                    self.selection =
                        Selection::new(DocPos::new(block_idx, 0), DocPos::new(block_idx, len));
                    self.pending_style = None;
                    self.caret_visible = true;
                    self.needs_render = true;
                    outcome.consumed = true;
                    outcome.needs_render = true;
                    outcome.formatting_changed = true;
                    return outcome;
                }
                "c" if !mods.shift => {
                    if let Some(frag) = table_ops::extract_cell_selection_fragment(
                        &self.doc,
                        block_idx,
                        row,
                        col,
                        self.selection,
                    ) {
                        let plain = frag.to_plain_text();
                        self.internal_clipboard = Some((plain.clone(), frag));
                        outcome.clipboard_write = Some(plain);
                    }
                    outcome.consumed = true;
                    return outcome;
                }
                "x" if !mods.shift => {
                    outcome.consumed = true;
                    if self.read_only {
                        return outcome;
                    }
                    if let Some(frag) = table_ops::extract_cell_selection_fragment(
                        &self.doc,
                        block_idx,
                        row,
                        col,
                        self.selection,
                    ) {
                        let plain = frag.to_plain_text();
                        self.internal_clipboard = Some((plain.clone(), frag));
                        outcome.clipboard_write = Some(plain);
                        if let Some(patch) = table_ops::delete_selection_in_cell(
                            &mut self.doc,
                            block_idx,
                            row,
                            col,
                            self.selection,
                        ) {
                            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                        }
                    }
                    return outcome;
                }
                "x" if mods.shift => {
                    return self.toggle_mark(MarkFlags::STRIKETHROUGH, now);
                }
                "v" if !mods.shift => {
                    outcome.consumed = true;
                    if self.read_only {
                        return outcome;
                    }
                    if let Some(os_text) = read_clipboard() {
                        let patch = match self.internal_clipboard {
                            Some((ref cached_plain, ref frag)) if *cached_plain == os_text => {
                                table_ops::insert_rich_in_cell(
                                    &mut self.doc,
                                    block_idx,
                                    row,
                                    col,
                                    self.selection,
                                    frag,
                                )
                            }
                            _ => table_ops::insert_text_in_cell(
                                &mut self.doc,
                                block_idx,
                                row,
                                col,
                                self.selection,
                                &os_text,
                                self.pending_style.as_ref(),
                            ),
                        };
                        if let Some(patch) = patch {
                            self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                        }
                    }
                    return outcome;
                }
                "z" if !mods.shift => {
                    outcome.consumed = true;
                    if !self.read_only
                        && let Some((restored_sel, restored_cell)) =
                            self.history.undo_with_cell(&mut self.doc)
                    {
                        self.finish_history_restore(restored_sel, restored_cell, &mut outcome);
                    }
                    return outcome;
                }
                "z" if mods.shift => {
                    outcome.consumed = true;
                    if !self.read_only
                        && let Some((restored_sel, restored_cell)) =
                            self.history.redo_with_cell(&mut self.doc)
                    {
                        self.finish_history_restore(restored_sel, restored_cell, &mut outcome);
                    }
                    return outcome;
                }
                "y" if !mods.shift => {
                    outcome.consumed = true;
                    if !self.read_only
                        && let Some((restored_sel, restored_cell)) =
                            self.history.redo_with_cell(&mut self.doc)
                    {
                        self.finish_history_restore(restored_sel, restored_cell, &mut outcome);
                    }
                    return outcome;
                }
                "b" if !mods.shift => return self.toggle_mark(MarkFlags::BOLD, now),
                "i" if !mods.shift => return self.toggle_mark(MarkFlags::ITALIC, now),
                "u" if !mods.shift => return self.toggle_mark(MarkFlags::UNDERLINE, now),
                "e" if !mods.shift => return self.toggle_mark(MarkFlags::CODE, now),
                "k" if !mods.shift => {
                    if !self.read_only {
                        outcome.consumed = true;
                        outcome.request_open_link = true;
                    }
                    return outcome;
                }
                "h" if mods.shift => {
                    let cur = self.active_formatting().highlight;
                    let next = if cur.is_some() {
                        None
                    } else {
                        Some(HighlightColor::Yellow)
                    };
                    return self.set_highlight(next, now);
                }
                _ => return outcome,
            }
        }

        if mods.alt && matches!(key, EditorKey::Text(_)) {
            return outcome;
        }

        match key {
            EditorKey::Tab => {
                self.history.break_coalescing();
                outcome.consumed = true;
                if mods.shift {
                    if col > 0 {
                        self.focus_table_cell(block_idx, row, col - 1, true, &mut outcome);
                    } else if row > 0 {
                        self.focus_table_cell(block_idx, row - 1, num_cols - 1, true, &mut outcome);
                    }
                } else if col + 1 < num_cols {
                    self.focus_table_cell(block_idx, row, col + 1, false, &mut outcome);
                } else if row + 1 < num_rows {
                    self.focus_table_cell(block_idx, row + 1, 0, false, &mut outcome);
                } else if !self.read_only
                    && let Some(patch) = table_ops::add_row(
                        &mut self.doc,
                        block_idx,
                        num_rows,
                        self.selection,
                        (row, col),
                    )
                {
                    let mut p = patch;
                    p.after_cell = Some((num_rows, 0));
                    self.finish_edit(p, EditKind::Discrete, now, &mut outcome);
                }
            }
            EditorKey::Enter => {
                self.history.break_coalescing();
                outcome.consumed = true;
                if mods.shift {
                    if !self.read_only
                        && let Some(patch) = table_ops::insert_text_in_cell(
                            &mut self.doc,
                            block_idx,
                            row,
                            col,
                            self.selection,
                            "\n",
                            self.pending_style.as_ref(),
                        )
                    {
                        self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                    }
                } else if row + 1 < num_rows {
                    self.focus_table_cell(block_idx, row + 1, col, false, &mut outcome);
                } else if !self.read_only
                    && let Some(patch) = table_ops::add_row(
                        &mut self.doc,
                        block_idx,
                        num_rows,
                        self.selection,
                        (row, col),
                    )
                {
                    self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                }
            }
            EditorKey::Left => {
                self.history.break_coalescing();
                if !mods.shift && !self.selection.is_collapsed() {
                    let pos = self.selection.ordered().0;
                    self.update_navigation(pos, false, false, &mut outcome);
                } else if let Some(next_off) = table_ops::move_left_in_cell(
                    &self.doc,
                    block_idx,
                    row,
                    col,
                    self.selection.head.offset,
                    mods.ctrl,
                ) {
                    self.update_navigation(
                        DocPos::new(block_idx, next_off),
                        mods.shift,
                        false,
                        &mut outcome,
                    );
                } else if !mods.shift {
                    if col > 0 {
                        self.focus_table_cell(block_idx, row, col - 1, true, &mut outcome);
                    } else if row > 0 {
                        self.focus_table_cell(block_idx, row - 1, num_cols - 1, true, &mut outcome);
                    } else if block_idx > 0 {
                        self.active_cell = None;
                        let prev = block_idx - 1;
                        let len = ops::block_text_len(&self.doc.blocks[prev]);
                        self.update_navigation(DocPos::new(prev, len), false, false, &mut outcome);
                    }
                }
            }
            EditorKey::Right => {
                self.history.break_coalescing();
                if !mods.shift && !self.selection.is_collapsed() {
                    let pos = self.selection.ordered().1;
                    self.update_navigation(pos, false, false, &mut outcome);
                } else if let Some(next_off) = table_ops::move_right_in_cell(
                    &self.doc,
                    block_idx,
                    row,
                    col,
                    self.selection.head.offset,
                    mods.ctrl,
                ) {
                    self.update_navigation(
                        DocPos::new(block_idx, next_off),
                        mods.shift,
                        false,
                        &mut outcome,
                    );
                } else if !mods.shift {
                    if col + 1 < num_cols {
                        self.focus_table_cell(block_idx, row, col + 1, false, &mut outcome);
                    } else if row + 1 < num_rows {
                        self.focus_table_cell(block_idx, row + 1, 0, false, &mut outcome);
                    } else if block_idx + 1 < self.doc.blocks.len() {
                        self.active_cell = None;
                        self.update_navigation(
                            DocPos::new(block_idx + 1, 0),
                            false,
                            false,
                            &mut outcome,
                        );
                    }
                }
            }
            EditorKey::Up => {
                self.history.break_coalescing();
                let pref_x = self.ensure_preferred_x();
                let moved_inside = self.layout.table_layout_at(block_idx).and_then(|tbl| {
                    tbl.move_vertical_in_cell(
                        self.layout.column_x(),
                        row,
                        col,
                        self.selection.head.offset,
                        -1,
                        pref_x,
                    )
                });
                if let Some(off) = moved_inside {
                    let text = table_ops::cell_plain_text(&self.doc, block_idx, row, col);
                    let clamped = ops::clamp_to_char_boundary(&text, off);
                    self.update_navigation(
                        DocPos::new(block_idx, clamped),
                        mods.shift,
                        true,
                        &mut outcome,
                    );
                } else if !mods.shift {
                    if row > 0 {
                        self.focus_table_cell(block_idx, row - 1, col, true, &mut outcome);
                    } else if block_idx > 0 {
                        self.active_cell = None;
                        let prev = block_idx - 1;
                        let len = ops::block_text_len(&self.doc.blocks[prev]);
                        self.update_navigation(DocPos::new(prev, len), false, false, &mut outcome);
                    }
                }
            }
            EditorKey::Down => {
                self.history.break_coalescing();
                let pref_x = self.ensure_preferred_x();
                let moved_inside = self.layout.table_layout_at(block_idx).and_then(|tbl| {
                    tbl.move_vertical_in_cell(
                        self.layout.column_x(),
                        row,
                        col,
                        self.selection.head.offset,
                        1,
                        pref_x,
                    )
                });
                if let Some(off) = moved_inside {
                    let text = table_ops::cell_plain_text(&self.doc, block_idx, row, col);
                    let clamped = ops::clamp_to_char_boundary(&text, off);
                    self.update_navigation(
                        DocPos::new(block_idx, clamped),
                        mods.shift,
                        true,
                        &mut outcome,
                    );
                } else if !mods.shift {
                    if row + 1 < num_rows {
                        self.focus_table_cell(block_idx, row + 1, col, false, &mut outcome);
                    } else if block_idx + 1 < self.doc.blocks.len() {
                        self.active_cell = None;
                        self.update_navigation(
                            DocPos::new(block_idx + 1, 0),
                            false,
                            false,
                            &mut outcome,
                        );
                    }
                }
            }
            EditorKey::Home => {
                self.history.break_coalescing();
                let target = if mods.ctrl {
                    0
                } else {
                    self.layout
                        .table_layout_at(block_idx)
                        .map_or(0, |tbl| tbl.visual_line_bounds_in_cell(row, col, self.selection.head.offset).0)
                };
                self.update_navigation(DocPos::new(block_idx, target), mods.shift, false, &mut outcome);
            }
            EditorKey::End => {
                self.history.break_coalescing();
                let len = table_ops::cell_text_len(&self.doc, block_idx, row, col);
                let target = if mods.ctrl {
                    len
                } else {
                    self.layout
                        .table_layout_at(block_idx)
                        .map_or(len, |tbl| tbl.visual_line_bounds_in_cell(row, col, self.selection.head.offset).1)
                };
                self.update_navigation(DocPos::new(block_idx, target), mods.shift, false, &mut outcome);
            }
            EditorKey::PageUp | EditorKey::PageDown => {
                outcome.consumed = true;
            }
            EditorKey::Backspace => {
                outcome.consumed = true;
                if !self.read_only
                    && let Some(patch) = table_ops::backspace_in_cell(
                        &mut self.doc,
                        block_idx,
                        row,
                        col,
                        self.selection,
                        mods.ctrl,
                    )
                {
                    let kind = if mods.ctrl {
                        EditKind::Discrete
                    } else {
                        EditKind::Backspace
                    };
                    self.finish_edit(patch, kind, now, &mut outcome);
                }
            }
            EditorKey::Delete => {
                outcome.consumed = true;
                if !self.read_only
                    && let Some(patch) = table_ops::delete_forward_in_cell(
                        &mut self.doc,
                        block_idx,
                        row,
                        col,
                        self.selection,
                        mods.ctrl,
                    )
                {
                    let kind = if mods.ctrl {
                        EditKind::Discrete
                    } else {
                        EditKind::DeleteForward
                    };
                    self.finish_edit(patch, kind, now, &mut outcome);
                }
            }
            EditorKey::Text(s) => {
                if !s.is_empty() && !s.chars().all(char::is_control) {
                    outcome.consumed = true;
                    if !self.read_only {
                        let cleaned: String = s
                            .chars()
                            .filter(|c| !c.is_control() || *c == '\t')
                            .collect();
                        if !cleaned.is_empty()
                            && let Some(patch) = table_ops::insert_text_in_cell(
                                &mut self.doc,
                                block_idx,
                                row,
                                col,
                                self.selection,
                                &cleaned,
                                self.pending_style.as_ref(),
                            )
                        {
                            let is_ws = cleaned.chars().all(char::is_whitespace);
                            let kind = if cleaned.chars().count() == 1 {
                                EditKind::InsertChar {
                                    is_whitespace: is_ws,
                                }
                            } else {
                                EditKind::Discrete
                            };
                            self.finish_edit(patch, kind, now, &mut outcome);
                        }
                    }
                }
            }
        }

        outcome
    }

    fn focus_table_cell(
        &mut self,
        block_idx: usize,
        row: usize,
        col: usize,
        at_end: bool,
        outcome: &mut EditorOutcome,
    ) {
        self.active_cell = Some((row, col));
        let offset = if at_end {
            table_ops::cell_text_len(&self.doc, block_idx, row, col)
        } else {
            0
        };
        self.selection = Selection::caret(DocPos::new(block_idx, offset));
        self.pending_style = None;
        self.preferred_x = None;
        self.caret_visible = true;
        let scrolled = self.ensure_caret_visible();
        self.needs_render = true;
        outcome.consumed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
        outcome.formatting_changed = true;
    }

    /// Renders a fresh RGBA8 `HiDPI` viewport frame if needed (or always when `force == true`).
    pub fn render(&mut self, force: bool) -> Option<RenderedFrame> {
        if !force && !self.needs_render {
            return None;
        }
        self.needs_render = false;
        let active_divider = self
            .table_resize
            .as_ref()
            .map(|d| (d.block, d.divider_idx))
            .or(self.hovered_table_divider);
        render_viewport(
            &self.doc,
            &mut self.layout,
            self.palette,
            self.selection,
            self.active_cell,
            active_divider,
            &self.find_matches,
            self.find_active_index,
            self.scroll_y,
            self.viewport_width,
            self.viewport_height,
            self.scale_factor,
            self.focused && self.caret_visible,
            self.read_only,
        )
    }

    fn ensure_preferred_x(&mut self) -> f32 {
        if let Some(x) = self.preferred_x {
            x
        } else {
            let x = self
                .layout
                .caret_rect_for_cell(self.selection.head, self.active_cell)
                .x;
            self.preferred_x = Some(x);
            x
        }
    }

    fn update_navigation(
        &mut self,
        next_head: DocPos,
        extend_selection: bool,
        keep_preferred_x: bool,
        outcome: &mut EditorOutcome,
    ) {
        if extend_selection {
            self.selection.head = next_head;
        } else {
            self.selection = Selection::caret(next_head);
        }
        self.pending_style = None;
        if !keep_preferred_x {
            self.preferred_x = None;
        }
        self.caret_visible = true;
        let scrolled = self.ensure_caret_visible();
        self.needs_render = true;
        outcome.consumed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
        outcome.formatting_changed = true;
    }

    fn finish_edit(
        &mut self,
        patch: folio_core::BlockPatch,
        kind: EditKind,
        now: Instant,
        outcome: &mut EditorOutcome,
    ) {
        let dirty_start = patch.start_block;
        let dirty_end = patch.start_block + patch.new_blocks.len();
        self.selection = patch.after_sel;
        self.active_cell = patch.after_cell;
        self.pending_style = None;
        self.preferred_x = None;
        self.caret_visible = true;
        self.history.push(patch, kind, now);

        if self.layout.block_count() == self.doc.blocks.len() {
            self.layout.mark_blocks_dirty(dirty_start..dirty_end);
        } else {
            self.layout.invalidate_all();
        }
        self.layout
            .sync_document_with_attachments(&self.doc, self.palette, &self.attachments);
        if !self.find_query.is_empty() {
            let _ = self.recompute_find_matches(false);
        }
        let scrolled = self.ensure_caret_visible();
        self.needs_render = true;

        outcome.consumed = true;
        outcome.doc_changed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
        outcome.formatting_changed = true;
    }

    fn finish_history_restore(
        &mut self,
        restored_sel: Selection,
        restored_cell: Option<(usize, usize)>,
        outcome: &mut EditorOutcome,
    ) {
        self.selection = restored_sel;
        self.active_cell = restored_cell;
        self.pending_style = None;
        self.preferred_x = None;
        self.caret_visible = true;
        self.layout.invalidate_all();
        self.layout
            .sync_document_with_attachments(&self.doc, self.palette, &self.attachments);
        if !self.find_query.is_empty() {
            let _ = self.recompute_find_matches(false);
        }
        let scrolled = self.ensure_caret_visible();
        self.needs_render = true;

        outcome.consumed = true;
        outcome.doc_changed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
        outcome.formatting_changed = true;
    }

    fn ensure_caret_visible(&mut self) -> bool {
        let caret = self
            .layout
            .caret_rect_for_cell(self.selection.head, self.active_cell);
        let prev = self.scroll_y;
        let top_limit = self.scroll_y + SCROLL_MARGIN;
        let bot_limit = self.scroll_y + self.viewport_height - SCROLL_MARGIN;

        if caret.y < top_limit {
            self.scroll_y = caret.y - SCROLL_MARGIN;
        } else if caret.y + caret.height > bot_limit {
            self.scroll_y = caret.y + caret.height - self.viewport_height + SCROLL_MARGIN;
        }
        self.clamp_scroll();
        (self.scroll_y - prev).abs() >= 0.25
    }

    fn clamp_scroll(&mut self) {
        let max_scroll = (self.layout.total_height() - self.viewport_height).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_text(editor: &mut RichEditor, text: &str, mut t: Instant) -> Instant {
        for ch in text.chars() {
            let _ = editor.key_pressed(
                &EditorKey::Text(ch.to_string()),
                KeyModifiers::default(),
                || None,
                t,
            );
            t += Duration::from_millis(30);
        }
        t
    }

    #[test]
    fn types_turkish_utf8_navigates_selects_copies_pastes_and_undoes() {
        let mut editor = RichEditor::new();
        editor.set_viewport(640.0, 400.0, 2.0);
        editor.set_focused(true);

        let t0 = Instant::now();
        let t1 = type_text(&mut editor, "İstanbul Çağı", t0);
        assert_eq!(editor.document().blocks[0].plain_text(), "İstanbul Çağı");

        // Enter splits Title into a new Body paragraph.
        let _ = editor.key_pressed(&EditorKey::Enter, KeyModifiers::default(), || None, t1);
        let t2 = type_text(
            &mut editor,
            "ğüşıöç İŞIK",
            t1 + Duration::from_millis(50),
        );
        assert_eq!(editor.document().blocks.len(), 2);
        assert_eq!(editor.document().blocks[1].plain_text(), "ğüşıöç İŞIK");

        // Ctrl+Left jumps over "İŞIK".
        let _ = editor.key_pressed(
            &EditorKey::Left,
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t2,
        );
        assert_eq!(editor.selection().head, DocPos::new(1, "ğüşıöç ".len()));

        // Shift+Ctrl+Right selects "İŞIK", Ctrl+C copies it.
        let _ = editor.key_pressed(
            &EditorKey::Right,
            KeyModifiers {
                ctrl: true,
                shift: true,
                ..Default::default()
            },
            || None,
            t2,
        );
        let copy_out = editor.key_pressed(
            &EditorKey::Text("c".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t2,
        );
        assert_eq!(copy_out.clipboard_write.as_deref(), Some("İŞIK"));

        // Move to End and paste via Ctrl+V.
        let _ = editor.key_pressed(&EditorKey::End, KeyModifiers::default(), || None, t2);
        let paste_out = editor.key_pressed(
            &EditorKey::Text("v".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || Some("İŞIK".to_string()),
            t2,
        );
        assert!(paste_out.doc_changed);
        assert_eq!(editor.document().blocks[1].plain_text(), "ğüşıöç İŞIKİŞIK");

        // Ctrl+Z undoes the paste cleanly.
        let undo_out = editor.key_pressed(
            &EditorKey::Text("z".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t2,
        );
        assert!(undo_out.doc_changed);
        assert_eq!(editor.document().blocks[1].plain_text(), "ğüşıöç İŞIK");

        // Ctrl+Shift+Z redoes the paste cleanly.
        let redo_out = editor.key_pressed(
            &EditorKey::Text("z".to_string()),
            KeyModifiers {
                ctrl: true,
                shift: true,
                ..Default::default()
            },
            || None,
            t2,
        );
        assert!(redo_out.doc_changed);
        assert_eq!(editor.document().blocks[1].plain_text(), "ğüşıöç İŞIKİŞIK");

        // Renders a valid HiDPI RGBA8 frame in both Light and Dark themes.
        let light_frame = editor.render(true).expect("light frame");
        assert_eq!(light_frame.width, 1280);
        assert_eq!(light_frame.height, 800);
        assert_eq!(light_frame.rgba_bytes.len(), 1280 * 800 * 4);
        assert!(
            light_frame
                .rgba_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[3] == 255)
        );

        editor.set_dark_mode(true);
        let dark_frame = editor.render(true).expect("dark frame");
        assert_eq!(dark_frame.rgba_bytes[0], 0x1a);
        assert_eq!(dark_frame.rgba_bytes[1], 0x1a);
        assert_eq!(dark_frame.rgba_bytes[2], 0x1c);
    }

    #[test]
    fn double_click_and_triple_click_select_word_and_paragraph() {
        let mut editor = RichEditor::new();
        editor.set_viewport(640.0, 400.0, 1.0);
        editor.load_document(
            Document::from_title_and_plain_body("Merhaba İstanbul Dünyası", "İkinci paragraf"),
            false,
        );

        // Place caret inside "İstanbul" via layout caret_rect, then double-click & triple-click there.
        let probe = DocPos::new(0, "Merhaba İst".len());
        let rect = editor.layout.caret_rect(probe);
        let cx = rect.x;
        let cy = rect.y + rect.height * 0.5;
        let t0 = Instant::now();

        let _ = editor.pointer_down(cx, cy, false, t0);
        editor.pointer_up();
        let _ = editor.pointer_down(cx, cy, false, t0 + Duration::from_millis(120));
        editor.pointer_up();
        let (ws, we) = editor.selection().ordered();
        assert_eq!(ws.block, 0);
        assert_eq!(we.block, 0);
        assert_eq!(
            &editor.document().blocks[0].plain_text()[ws.offset..we.offset],
            "İstanbul"
        );

        // Triple click selects the whole paragraph.
        let _ = editor.pointer_down(cx, cy, false, t0 + Duration::from_millis(240));
        editor.pointer_up();
        let (ps, pe) = editor.selection().ordered();
        assert_eq!(ps, DocPos::new(0, 0));
        assert_eq!(
            pe,
            DocPos::new(0, "Merhaba İstanbul Dünyası".len())
        );
    }

    #[test]
    fn read_only_allows_selection_and_copy_but_blocks_mutation() {
        let mut editor = RichEditor::new();
        editor.load_document(
            Document::from_title_and_plain_body("Deleted Note", "Protected body"),
            true,
        );

        let t0 = Instant::now();
        let _ = editor.key_pressed(
            &EditorKey::Text("a".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0,
        );
        let copy = editor.key_pressed(
            &EditorKey::Text("c".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0,
        );
        assert_eq!(
            copy.clipboard_write.as_deref(),
            Some("Deleted Note\nProtected body")
        );

        let typed = editor.key_pressed(
            &EditorKey::Text("X".to_string()),
            KeyModifiers::default(),
            || None,
            t0,
        );
        assert!(!typed.doc_changed);
        assert_eq!(editor.document().blocks[0].plain_text(), "Deleted Note");
    }

    #[test]
    fn virtualized_visible_range_handles_large_document() {
        let mut editor = RichEditor::new();
        editor.set_viewport(640.0, 480.0, 1.0);
        let body = (0..600)
            .map(|i| format!("Paragraph {i}: Crisp native Linux note-taking with Folio."))
            .collect::<Vec<_>>()
            .join("\n");
        editor.load_document(Document::from_title_and_plain_body("Long Note", &body), false);

        let visible_top = editor.layout.visible_block_range(0.0, 480.0);
        assert!(visible_top.len() < 40, "only visible blocks should be rendered");

        editor.scroll_by(5000.0);
        let metrics = editor.scroll_metrics();
        assert!(metrics.scroll_y > 4000.0);
        let visible_mid = editor.layout.visible_block_range(metrics.scroll_y, 480.0);
        assert!(visible_mid.start > 100);
        assert!(visible_mid.len() < 40);

        let frame = editor.render(true).expect("mid-scroll frame");
        assert_eq!(frame.width, 640);
        assert_eq!(frame.height, 480);
    }

    #[test]
    fn cross_block_drag_selection_cut_and_ctrl_y_redo() {
        let mut editor = RichEditor::new();
        editor.set_viewport(640.0, 400.0, 1.0);
        editor.load_document(
            Document::from_title_and_plain_body("First Line", "Second Line\nThird Line"),
            false,
        );

        let start_rect = editor.layout.caret_rect(DocPos::new(0, 6));
        let end_rect = editor.layout.caret_rect(DocPos::new(2, 5));
        let t0 = Instant::now();

        let _ = editor.pointer_down(
            start_rect.x,
            start_rect.y + start_rect.height * 0.5,
            false,
            t0,
        );
        let move_out = editor.pointer_move(end_rect.x, end_rect.y + end_rect.height * 0.5);
        assert!(move_out.needs_render);
        editor.pointer_up();

        // Cut across 3 blocks with Ctrl+X.
        let cut = editor.key_pressed(
            &EditorKey::Text("x".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0 + Duration::from_millis(40),
        );
        assert!(cut.doc_changed);
        assert_eq!(cut.clipboard_write.as_deref(), Some("Line\nSecond Line\nThird"));
        assert_eq!(editor.document().blocks.len(), 1);
        assert_eq!(editor.document().blocks[0].plain_text(), "First  Line");

        // Undo restores all 3 blocks, then Ctrl+Y redoes the cut.
        let _ = editor.key_pressed(
            &EditorKey::Text("z".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0 + Duration::from_millis(80),
        );
        assert_eq!(editor.document().blocks.len(), 3);

        let _ = editor.key_pressed(
            &EditorKey::Text("y".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0 + Duration::from_millis(120),
        );
        assert_eq!(editor.document().blocks.len(), 1);
        assert_eq!(editor.document().blocks[0].plain_text(), "First  Line");
    }

    #[test]
    fn vertical_navigation_wrapped_home_end_page_keys_and_word_delete() {
        let mut editor = RichEditor::new();
        // Narrow viewport forces wrapping inside the body paragraph.
        editor.set_viewport(320.0, 260.0, 1.0);
        editor.load_document(
            Document::from_title_and_plain_body(
                "Heading",
                "Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi",
            ),
            false,
        );

        let t0 = Instant::now();
        // Move Down from Title into first visual line of Body, then Down again into second wrapped line.
        let _ = editor.key_pressed(&EditorKey::Down, KeyModifiers::default(), || None, t0);
        assert_eq!(editor.selection().head.block, 1);
        let first_line_off = editor.selection().head.offset;

        let _ = editor.key_pressed(&EditorKey::Down, KeyModifiers::default(), || None, t0);
        assert_eq!(editor.selection().head.block, 1);
        let second_line_off = editor.selection().head.offset;
        assert!(
            second_line_off > first_line_off,
            "Down should move into the next wrapped visual line"
        );

        // End jumps to end of current visual line (not necessarily end of entire paragraph).
        let _ = editor.key_pressed(&EditorKey::End, KeyModifiers::default(), || None, t0);
        let visual_end = editor.selection().head.offset;
        assert!(visual_end >= second_line_off);

        // Home jumps back to start of that visual line.
        let _ = editor.key_pressed(&EditorKey::Home, KeyModifiers::default(), || None, t0);
        assert_eq!(editor.selection().head.offset, second_line_off);

        // Ctrl+End jumps to document end; Ctrl+Backspace deletes the last word ("pi").
        let _ = editor.key_pressed(
            &EditorKey::End,
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0,
        );
        let _ = editor.key_pressed(
            &EditorKey::Backspace,
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0,
        );
        assert!(editor.document().blocks[1].plain_text().ends_with("omicron "));

        // Ctrl+Home jumps to (0, 0); Ctrl+Delete removes "Heading".
        let _ = editor.key_pressed(
            &EditorKey::Home,
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0,
        );
        assert_eq!(editor.selection().head, DocPos::new(0, 0));
        let _ = editor.key_pressed(
            &EditorKey::Delete,
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0,
        );
        assert_eq!(editor.document().blocks[0].plain_text(), "");

        // PageDown / PageUp execute cleanly without panics.
        let _ = editor.key_pressed(&EditorKey::PageDown, KeyModifiers::default(), || None, t0);
        let _ = editor.key_pressed(&EditorKey::PageUp, KeyModifiers::default(), || None, t0);
    }

    #[test]
    fn internal_clipboard_preserves_rich_spans_on_ctrl_c_ctrl_v() {
        use folio_core::{Block, BlockId, BlockKind, HighlightColor, InlineSpan, MarkFlags, TextStyle};

        let mut editor = RichEditor::new();
        editor.set_viewport(640.0, 400.0, 1.0);
        editor.load_document(
            Document {
                schema_version: folio_core::DOCUMENT_SCHEMA_VERSION,
                blocks: vec![Block {
                    id: BlockId::new(),
                    kind: BlockKind::Paragraph {
                        style: TextStyle::Body,
                        spans: vec![
                            InlineSpan::plain("Plain "),
                            InlineSpan {
                                text: "Styled".to_string(),
                                marks: MarkFlags::BOLD | MarkFlags::ITALIC,
                                highlight: Some(HighlightColor::Green),
                                link: None,
                            },
                        ],
                    },
                }],
            },
            false,
        );

        let t0 = Instant::now();
        // Select all, copy, move to end, paste.
        let _ = editor.key_pressed(
            &EditorKey::Text("a".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0,
        );
        let copied = editor
            .key_pressed(
                &EditorKey::Text("c".to_string()),
                KeyModifiers {
                    ctrl: true,
                    ..Default::default()
                },
                || None,
                t0,
            )
            .clipboard_write
            .unwrap();
        assert_eq!(copied, "Plain Styled");

        let _ = editor.key_pressed(&EditorKey::End, KeyModifiers::default(), || None, t0);
        let _ = editor.key_pressed(
            &EditorKey::Text("v".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || Some(copied.clone()),
            t0,
        );

        let BlockKind::Paragraph { spans, .. } = &editor.document().blocks[0].kind else {
            panic!("expected paragraph");
        };
        assert_eq!(spans.len(), 4);
        assert_eq!(spans[3].text, "Styled");
        assert_eq!(spans[3].marks, MarkFlags::BOLD | MarkFlags::ITALIC);
        assert_eq!(spans[3].highlight, Some(HighlightColor::Green));
    }

    #[test]
    fn pending_caret_marks_links_and_ctrl_click_open_url() {
        let mut editor = RichEditor::new();
        editor.set_viewport(640.0, 400.0, 1.0);
        editor.set_focused(true);
        let t0 = Instant::now();

        // Toggle Bold on collapsed caret, then type -> inserted span must be bold!
        let out_b = editor.toggle_mark(MarkFlags::BOLD, t0);
        assert!(out_b.formatting_changed);
        assert!(editor.active_formatting().marks.contains(MarkFlags::BOLD));
        let t1 = type_text(&mut editor, "Folio", t0 + Duration::from_millis(20));

        let BlockKind::Paragraph { spans, .. } = &editor.document().blocks[0].kind else {
            panic!("expected paragraph");
        };
        assert_eq!(spans[0].text, "Folio");
        assert!(spans[0].marks.contains(MarkFlags::BOLD));

        // Insert a link at the end and Ctrl+Click it to verify open_url outcome.
        let _ = editor.set_link(Some("https://rust-lang.org"), Some("Rust"), t1);
        let link_caret = editor.layout.caret_rect(DocPos::new(0, "FolioRu".len()));
        let click_out = editor.pointer_down_with_mods(
            link_caret.x,
            link_caret.y + link_caret.height * 0.5,
            false,
            true,
            t1 + Duration::from_millis(20),
        );
        assert_eq!(click_out.open_url.as_deref(), Some("https://rust-lang.org"));
    }

    #[test]
    fn interactive_checklist_click_autosort_and_structured_blocks_render_cleanly() {
        let mut editor = RichEditor::new();
        editor.set_viewport(680.0, 500.0, 2.0);
        editor.set_focused(true);
        let t0 = Instant::now();

        editor.load_document(
            Document::from_title_and_plain_body(
                "Checklist",
                "Alpha\nBeta\nQuote text\nfn main() {}\nAfter",
            ),
            false,
        );
        let _ = editor.set_auto_sort_checked(true, t0);

        // Turn Alpha and Beta into Checklist items.
        editor.selection = Selection::new(DocPos::new(1, 0), DocPos::new(2, 4));
        let _ = editor.toggle_list(ListType::Checklist, t0);

        // Turn block 3 into Blockquote, block 4 into CodeBlock, and insert a Divider.
        editor.selection = Selection::caret(DocPos::new(3, 0));
        let _ = editor.toggle_blockquote(t0);
        editor.selection = Selection::caret(DocPos::new(4, 0));
        let _ = editor.toggle_code_block(Some("rust".into()), t0);
        editor.selection = Selection::caret(DocPos::new(5, 0));
        let _ = editor.insert_divider(t0);

        // Click checkbox of "Alpha" (block 1): should check it AND auto-sort it below "Beta".
        let cb_rect = editor.layout.blocks[1]
            .checkbox_rect
            .expect("checkbox rect on checklist block");
        let click_out = editor.pointer_down(
            cb_rect.x + cb_rect.width * 0.5,
            cb_rect.y + cb_rect.height * 0.5,
            false,
            t0 + Duration::from_millis(50),
        );
        assert!(click_out.doc_changed);
        assert_eq!(editor.document().blocks[1].plain_text(), "Beta");
        assert_eq!(editor.document().blocks[2].plain_text(), "Alpha");

        // Render in both Light and Dark themes without panics.
        let light = editor.render(true).expect("light frame");
        assert_eq!(light.width, 1360);
        editor.set_dark_mode(true);
        let dark = editor.render(true).expect("dark frame");
        assert_eq!(dark.height, 1000);
    }

    #[test]
    fn find_and_replace_turkish_autoscroll_and_undo() {
        let mut editor = RichEditor::new();
        editor.set_viewport(640.0, 260.0, 1.0);
        let mut lines = vec!["İstanbul başlangıç".to_string()];
        for i in 0..40 {
            lines.push(format!("Satır {i}: filler content"));
        }
        lines.push("Son satırda Işık ve İSTANBUL var".to_string());
        editor.load_document(
            Document::from_title_and_plain_body("Başlık", &lines.join("\n")),
            false,
        );

        // Find "istanbul" -> 2 matches (line 1 and line 42), auto-scrolling on next!
        let _ = editor.set_find_query("istanbul");
        assert_eq!(editor.find_status(), (1, 2));

        let next_out = editor.find_next();
        assert_eq!(editor.find_status(), (2, 2));
        assert!(next_out.scroll_changed, "jumping to bottom match must auto-scroll");
        assert!(editor.scroll_metrics().scroll_y > 200.0);

        // Render with find highlights active.
        let frame = editor.render(true).expect("find highlight frame");
        assert_eq!(frame.width, 640);

        // Replace All and verify single Ctrl+Z undo restores both Turkish spellings.
        let t0 = Instant::now();
        let (rep_out, count) = editor.replace_all("İzmir", t0);
        assert!(rep_out.doc_changed);
        assert_eq!(count, 2);
        assert_eq!(editor.find_status(), (0, 0));
        assert!(editor.document().blocks[1].plain_text().starts_with("İzmir"));
        assert!(editor.document().blocks[42].plain_text().contains("İzmir"));

        let _ = editor.key_pressed(
            &EditorKey::Text("z".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0,
        );
        assert!(editor.document().blocks[1].plain_text().starts_with("İstanbul"));
        assert!(editor.document().blocks[42].plain_text().contains("İSTANBUL"));
    }

    #[test]
    fn resizable_tables_edit_tab_nav_drag_resize_and_json_roundtrip() {
        let mut editor = RichEditor::new();
        editor.set_viewport(720.0, 520.0, 2.0);
        editor.set_focused(true);
        editor.load_document(Document::from_title_and_plain_body("Planlama", ""), false);
        let t0 = Instant::now();

        // Insert a 2x2 table -> caret lands in (0, 0).
        let ins = editor.insert_table(2, 2, t0);
        assert!(ins.doc_changed);
        assert_eq!(editor.active_table_info(), Some((0, 0, 2, 2)));

        // Type in (0, 0), Tab to (0, 1), type in (0, 1), Tab -> (1, 0), Tab -> (1, 1), Tab -> appends row 2!
        let t1 = type_text(&mut editor, "Şehir", t0 + Duration::from_millis(20));
        let _ = editor.key_pressed(&EditorKey::Tab, KeyModifiers::default(), || None, t1);
        assert_eq!(editor.active_cell(), Some((0, 1)));
        let t2 = type_text(&mut editor, "Işık", t1 + Duration::from_millis(20));
        let _ = editor.key_pressed(&EditorKey::Tab, KeyModifiers::default(), || None, t2);
        assert_eq!(editor.active_cell(), Some((1, 0)));
        let _ = editor.key_pressed(&EditorKey::Tab, KeyModifiers::default(), || None, t2);
        assert_eq!(editor.active_cell(), Some((1, 1)));
        let tab_add = editor.key_pressed(&EditorKey::Tab, KeyModifiers::default(), || None, t2);
        assert!(tab_add.doc_changed);
        assert_eq!(editor.active_table_info(), Some((2, 0, 3, 2)));

        // Shift+Tab navigates back to (1, 1).
        let _ = editor.key_pressed(
            &EditorKey::Tab,
            KeyModifiers {
                shift: true,
                ..Default::default()
            },
            || None,
            t2,
        );
        assert_eq!(editor.active_cell(), Some((1, 1)));

        // Drag internal column divider 0 to the right and commit resize.
        let tbl_y = editor.layout.blocks[1].text_y;
        let div_x = editor.layout.column_x()
            + editor
                .layout
                .table_layout_at(1)
                .expect("table layout")
                .col_x_offsets[1];
        let _ = editor.pointer_hover(div_x, tbl_y + 16.0);
        assert!(editor.over_table_divider());

        let _ = editor.pointer_down(div_x, tbl_y + 16.0, false, t2 + Duration::from_millis(50));
        let drag_move = editor.pointer_move(div_x + 80.0, tbl_y + 16.0);
        assert!(drag_move.needs_render);
        let commit_out = editor.pointer_up_with_time(t2 + Duration::from_millis(90));
        assert!(commit_out.doc_changed);

        let BlockKind::Table { col_widths, .. } = &editor.document().blocks[1].kind else {
            panic!("expected table");
        };
        assert!(col_widths[0] > 0.55, "left column should widen after drag");
        assert!((col_widths[0] + col_widths[1] - 1.0).abs() < 1e-4);

        // Find inside table cell ("isik" matches "Işık" in (0, 1)) and render Light & Dark frames.
        let _ = editor.set_find_query("isik");
        assert_eq!(editor.find_status(), (1, 1));
        let light = editor.render(true).expect("light table frame");
        assert_eq!(light.width, 1440);
        editor.set_dark_mode(true);
        let dark = editor.render(true).expect("dark table frame");
        assert_eq!(dark.height, 1040);

        // JSON round-trip preserves resized column widths and Turkish cell text.
        let json = editor.document().to_json().expect("serialize");
        let parsed = Document::from_json(&json).expect("deserialize");
        assert_eq!(table_ops::cell_plain_text(&parsed, 1, 0, 0), "Şehir");
        assert_eq!(table_ops::cell_plain_text(&parsed, 1, 0, 1), "Işık");
        let BlockKind::Table {
            col_widths: parsed_w,
            ..
        } = &parsed.blocks[1].kind
        else {
            panic!("expected table");
        };
        assert!(parsed_w[0] > 0.55);

        // Ctrl+Z undoes the column resize cleanly back to 50/50.
        let _ = editor.key_pressed(
            &EditorKey::Text("z".to_string()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t2 + Duration::from_millis(120),
        );
        let BlockKind::Table {
            col_widths: undone_w,
            ..
        } = &editor.document().blocks[1].kind
        else {
            panic!("expected table");
        };
        assert!((undone_w[0] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn inline_tag_click_and_ctrl_click_filter_without_breaking_drag_selection() {
        let mut editor = RichEditor::new();
        editor.set_viewport(640.0, 400.0, 1.0);
        editor.load_document(
            Document::from_title_and_plain_body("Başlık", "Bugün #Işık testi yapılıyor"),
            false,
        );

        let tag_start = "Bugün #Iş".len();
        let rect = editor.layout.caret_rect(DocPos::new(1, tag_start));
        let tx = rect.x;
        let ty = rect.y + rect.height * 0.5;
        let t0 = Instant::now();

        // Plain click + release without drag filters by canonical Turkish tag key ("işık").
        let _ = editor.pointer_down(tx, ty, false, t0);
        let up = editor.pointer_up_with_time(t0 + Duration::from_millis(40));
        assert_eq!(up.filter_tag.as_deref(), Some("işık"));

        // Ctrl+Click filters immediately on pointer_down.
        let ctrl_down = editor.pointer_down_with_mods(
            tx,
            ty,
            false,
            true,
            t0 + Duration::from_millis(500),
        );
        assert_eq!(ctrl_down.filter_tag.as_deref(), Some("işık"));

        // Dragging across the tag selects text and must NOT emit filter_tag.
        let _ = editor.pointer_down(tx, ty, false, t0 + Duration::from_millis(1100));
        let _ = editor.pointer_move(tx + 90.0, ty);
        let drag_up = editor.pointer_up_with_time(t0 + Duration::from_millis(1150));
        assert_eq!(drag_up.filter_tag, None);
        assert!(!editor.selection().is_collapsed());
    }

    #[test]
    fn attachment_insert_caption_remove_hit_test_render_and_undo_redo() {
        use crate::attachments::AttachmentPreviewPixels;

        let mut editor = RichEditor::new();
        editor.set_viewport(720.0, 640.0, 2.0);
        editor.set_focused(true);
        editor.load_document(Document::from_title_and_plain_body("Attachments", ""), false);

        let t0 = Instant::now();
        let img_id = AttachmentId::new();
        editor.upsert_attachment_data(AttachmentRenderData {
            id: img_id,
            filename: "photo.png".into(),
            mime_type: "image/png".into(),
            byte_size: 4096,
            width: Some(120),
            height: Some(80),
            is_image: true,
            preview: Some(AttachmentPreviewPixels {
                width: 2,
                height: 2,
                rgba: vec![
                    255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
                ],
            }),
        });
        let ins_img = editor.insert_attachment(img_id, AttachmentDisplay::Inline, None, t0);
        assert!(ins_img.doc_changed);

        let pdf_id = AttachmentId::new();
        editor.upsert_attachment_data(AttachmentRenderData {
            id: pdf_id,
            filename: "report.pdf".into(),
            mime_type: "application/pdf".into(),
            byte_size: 2048,
            width: None,
            height: None,
            is_image: false,
            preview: None,
        });
        let ins_pdf = editor.insert_attachment(
            pdf_id,
            AttachmentDisplay::Card,
            Some("Q4 Summary".into()),
            t0 + Duration::from_millis(20),
        );
        assert!(ins_pdf.doc_changed);

        // Renders valid opaque HiDPI RGBA8 frame containing both inline image & file card.
        let frame = editor.render(true).expect("attachment frame");
        assert_eq!(frame.width, 1440);
        assert_eq!(frame.height, 1280);
        assert!(
            frame
                .rgba_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[3] == 255)
        );

        // Find block screen rects for hit-testing.
        let img_idx = editor
            .document()
            .blocks
            .iter()
            .position(|b| {
                matches!(
                    b.kind,
                    BlockKind::Attachment {
                        attachment_id, ..
                    } if attachment_id == img_id
                )
            })
            .expect("image block");
        let img_blk = &editor.layout.blocks[img_idx];
        let img_att = img_blk.attachment_layout.as_deref().unwrap();
        let ix = editor.layout.column_x() + 20.0;
        let iy = img_blk.text_y + 20.0;
        let mx = editor.layout.column_x() + img_att.menu_btn_rect.x + 6.0;
        let my = img_blk.text_y + img_att.menu_btn_rect.y + 6.0;

        // Clicking image opens lightbox.
        let _ = editor.pointer_down(ix, iy, false, t0 + Duration::from_millis(40));
        let up = editor.pointer_up_with_time(t0 + Duration::from_millis(60));
        assert_eq!(up.open_lightbox, Some(img_id));

        // Clicking menu pill on image opens attachment menu.
        let menu_out = editor.pointer_down(mx, my, false, t0 + Duration::from_millis(500));
        assert_eq!(menu_out.open_attachment_menu.map(|m| m.0), Some(img_id));

        // Clicking PDF card opens external app; right-clicking opens menu.
        let pdf_idx = editor
            .document()
            .blocks
            .iter()
            .position(|b| {
                matches!(
                    b.kind,
                    BlockKind::Attachment {
                        attachment_id, ..
                    } if attachment_id == pdf_id
                )
            })
            .expect("pdf block");
        let pdf_blk = &editor.layout.blocks[pdf_idx];
        let px = editor.layout.column_x() + 40.0;
        let py = pdf_blk.text_y + 25.0;
        let _ = editor.pointer_down(px, py, false, t0 + Duration::from_millis(900));
        let pdf_up = editor.pointer_up_with_time(t0 + Duration::from_millis(920));
        assert_eq!(pdf_up.open_attachment_external, Some(pdf_id));
        let rclick = editor.secondary_click(px, py);
        assert_eq!(rclick.open_attachment_menu.map(|m| m.0), Some(pdf_id));

        // Caption update + undo/redo.
        let cap_out = editor.update_attachment_caption(
            img_id,
            Some("Updated Caption".into()),
            t0 + Duration::from_millis(1000),
        );
        assert!(cap_out.doc_changed);
        assert_eq!(editor.attachment_caption(img_id), "Updated Caption");

        let _ = editor.key_pressed(
            &EditorKey::Text("z".into()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0 + Duration::from_millis(1010),
        );
        assert_eq!(editor.attachment_caption(img_id), "");

        // Remove block + undo restores it.
        let rm = editor.remove_attachment_block(img_id, t0 + Duration::from_millis(1020));
        assert!(rm.doc_changed);
        assert_eq!(editor.attachment_meta(img_id).map(|m| m.id), Some(img_id));
        let _ = editor.key_pressed(
            &EditorKey::Text("z".into()),
            KeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            || None,
            t0 + Duration::from_millis(1030),
        );
        assert!(
            editor
                .document()
                .blocks
                .iter()
                .any(|b| matches!(b.kind, BlockKind::Attachment { attachment_id, .. } if attachment_id == img_id))
        );
    }
}
