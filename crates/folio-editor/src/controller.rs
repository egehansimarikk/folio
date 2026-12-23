use std::time::{Duration, Instant};

use folio_core::{
    DocPos, Document, EditKind, RichClipboardFragment, Selection, UndoHistory, ops,
};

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
    pub clipboard_write: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollMetrics {
    pub scroll_y: f32,
    pub content_height: f32,
    pub viewport_height: f32,
}

/// Stateful, headless-testable rich-text editor engine powering Folio's canvas.
pub struct RichEditor {
    doc: Document,
    selection: Selection,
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
    caret_visible: bool,
    dragging: bool,
    last_click: Option<(Instant, f32, f32, u8)>,
    internal_clipboard: Option<(String, RichClipboardFragment)>,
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
            caret_visible: true,
            dragging: false,
            last_click: None,
            internal_clipboard: None,
            needs_render: true,
        }
    }

    pub fn document(&self) -> &Document {
        &self.doc
    }

    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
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

    /// Replaces the active document (e.g., on note selection) and resets scroll/history.
    pub fn load_document(&mut self, mut doc: Document, read_only: bool) {
        ops::ensure_non_empty(&mut doc);
        self.doc = doc;
        self.read_only = read_only;
        self.selection = Selection::caret(DocPos::new(0, 0));
        self.preferred_x = None;
        self.history.clear();
        self.scroll_y = 0.0;
        self.dragging = false;
        self.last_click = None;
        self.caret_visible = true;
        self.layout.invalidate_all();
        self.layout.sync_document(&self.doc, self.palette);
        self.needs_render = true;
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
            self.layout.sync_document(&self.doc, self.palette);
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
        self.layout.sync_document(&self.doc, self.palette);
        self.needs_render = true;
        true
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

    /// Handles pointer press at viewport-local logical coordinates `(x, y)`.
    /// Supports single-click caret placement, Shift+click range extension, double-click word
    /// selection, and triple-click paragraph selection.
    pub fn pointer_down(&mut self, x: f32, y: f32, shift: bool, now: Instant) -> EditorOutcome {
        self.history.break_coalescing();
        self.caret_visible = true;
        self.preferred_x = None;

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

        let hit = self.layout.hit_test(&self.doc, x, y + self.scroll_y);

        match click_count {
            1 => {
                if shift {
                    self.selection.head = hit;
                } else {
                    self.selection = Selection::caret(hit);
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
            ..Default::default()
        }
    }

    /// Extends drag selection while pointer button is held.
    pub fn pointer_move(&mut self, x: f32, y: f32) -> EditorOutcome {
        if !self.dragging {
            return EditorOutcome::default();
        }
        let mut scroll_changed = false;
        if y < 12.0 {
            scroll_changed = self.scroll_by(-18.0);
        } else if y > self.viewport_height - 12.0 {
            scroll_changed = self.scroll_by(18.0);
        }

        let hit = self.layout.hit_test(&self.doc, x, y + self.scroll_y);
        if self.selection.head != hit || scroll_changed {
            self.selection.head = hit;
            self.caret_visible = true;
            self.needs_render = true;
            return EditorOutcome {
                consumed: true,
                needs_render: true,
                scroll_changed,
                ..Default::default()
            };
        }
        EditorOutcome::default()
    }

    pub fn pointer_up(&mut self) {
        self.dragging = false;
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
        let mut outcome = EditorOutcome::default();
        let primary_ctrl = mods.ctrl && !mods.alt;

        // Shortcut actions (Ctrl+A / C / X / V / Z / Y)
        if primary_ctrl && let EditorKey::Text(ref t) = *key {
            let lower = t.to_ascii_lowercase();
            match lower.as_str() {
                "a" => {
                    self.history.break_coalescing();
                    self.selection = ops::select_all(&self.doc);
                    self.preferred_x = None;
                    self.caret_visible = true;
                    self.needs_render = true;
                    outcome.consumed = true;
                    outcome.needs_render = true;
                    return outcome;
                }
                "c" => {
                    if let Some(frag) = ops::extract_selection_fragment(&self.doc, self.selection) {
                        let plain = frag.to_plain_text();
                        self.internal_clipboard = Some((plain.clone(), frag));
                        outcome.clipboard_write = Some(plain);
                    }
                    outcome.consumed = true;
                    return outcome;
                }
                "x" => {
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
                "v" => {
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
                        && let Some(restored_sel) = self.history.undo(&mut self.doc)
                    {
                        self.finish_history_restore(restored_sel, &mut outcome);
                    }
                    return outcome;
                }
                "z" if mods.shift => {
                    outcome.consumed = true;
                    if !self.read_only
                        && let Some(restored_sel) = self.history.redo(&mut self.doc)
                    {
                        self.finish_history_restore(restored_sel, &mut outcome);
                    }
                    return outcome;
                }
                "y" => {
                    outcome.consumed = true;
                    if !self.read_only
                        && let Some(restored_sel) = self.history.redo(&mut self.doc)
                    {
                        self.finish_history_restore(restored_sel, &mut outcome);
                    }
                    return outcome;
                }
                _ => {
                    // Let app-level shortcuts (Ctrl+N, Ctrl+F, Ctrl+\, etc.) bubble up.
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
                self.update_navigation(next, mods.shift, false, &mut outcome);
            }
            EditorKey::Right => {
                self.history.break_coalescing();
                let next = if !mods.shift && !self.selection.is_collapsed() {
                    self.selection.ordered().1
                } else {
                    ops::move_right(&self.doc, self.selection.head, mods.ctrl)
                };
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
                    && let Some(patch) = ops::insert_text(&mut self.doc, self.selection, "\n")
                {
                    self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
                }
            }
            EditorKey::Tab => {
                outcome.consumed = true;
                if !self.read_only
                    && let Some(patch) = ops::insert_text(&mut self.doc, self.selection, "    ")
                {
                    self.finish_edit(patch, EditKind::Discrete, now, &mut outcome);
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
                            && let Some(patch) =
                                ops::insert_text(&mut self.doc, self.selection, &cleaned)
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

    /// Renders a fresh RGBA8 `HiDPI` viewport frame if needed (or always when `force == true`).
    pub fn render(&mut self, force: bool) -> Option<RenderedFrame> {
        if !force && !self.needs_render {
            return None;
        }
        self.needs_render = false;
        render_viewport(
            &self.doc,
            &mut self.layout,
            self.palette,
            self.selection,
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
            let x = self.layout.caret_rect(self.selection.head).x;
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
        if !keep_preferred_x {
            self.preferred_x = None;
        }
        self.caret_visible = true;
        let scrolled = self.ensure_caret_visible();
        self.needs_render = true;
        outcome.consumed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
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
        self.preferred_x = None;
        self.caret_visible = true;
        self.history.push(patch, kind, now);

        if self.layout.block_count() == self.doc.blocks.len() {
            self.layout.mark_blocks_dirty(dirty_start..dirty_end);
        } else {
            self.layout.invalidate_all();
        }
        self.layout.sync_document(&self.doc, self.palette);
        let scrolled = self.ensure_caret_visible();
        self.needs_render = true;

        outcome.consumed = true;
        outcome.doc_changed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
    }

    fn finish_history_restore(&mut self, restored_sel: Selection, outcome: &mut EditorOutcome) {
        self.selection = restored_sel;
        self.preferred_x = None;
        self.caret_visible = true;
        self.layout.invalidate_all();
        self.layout.sync_document(&self.doc, self.palette);
        let scrolled = self.ensure_caret_visible();
        self.needs_render = true;

        outcome.consumed = true;
        outcome.doc_changed = true;
        outcome.needs_render = true;
        outcome.scroll_changed = scrolled;
    }

    fn ensure_caret_visible(&mut self) -> bool {
        let caret = self.layout.caret_rect(self.selection.head);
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
}
