use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::Instant;

use folio_core::{
    AttachmentDisplay, AttachmentId, BlockKind, Document, NoteId, human_readable_size,
};
use folio_editor::{AttachmentPreviewPixels, AttachmentRenderData};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

use crate::file_dialog;
use crate::state::AppController;
use crate::worker::{LoadedAttachment, WorkerCommand};

pub(crate) fn document_has_attachment_block(doc: &Document) -> bool {
    doc.blocks
        .iter()
        .any(|b| matches!(b.kind, BlockKind::Attachment { .. }))
}

fn to_render_data(item: LoadedAttachment) -> AttachmentRenderData {
    AttachmentRenderData {
        id: item.id,
        filename: item.filename,
        mime_type: item.mime_type,
        byte_size: item.byte_size,
        width: item.width,
        height: item.height,
        is_image: item.is_image,
        preview: item.preview.map(|p| AttachmentPreviewPixels {
            width: p.width,
            height: p.height,
            rgba: p.rgba,
        }),
    }
}

impl AppController {
    pub(crate) fn pick_attachments(controller: &Rc<RefCell<Self>>) {
        let (note_id, tx) = {
            let state = controller.borrow();
            let Some(ref note) = state.selected_note else {
                return;
            };
            if note.deleted_at.is_some() || note.is_locked {
                return;
            }
            (note.id, state.worker.sender())
        };
        file_dialog::spawn_pick_attachments(note_id, tx);
    }

    pub(crate) fn import_dropped_files(controller: &Rc<RefCell<Self>>, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let state = controller.borrow();
        if let Some(ui) = state.ui_weak.upgrade() {
            ui.set_file_drop_hovering(false);
        }
        let Some(ref note) = state.selected_note else {
            return;
        };
        if note.deleted_at.is_some() || note.is_locked {
            drop(state);
            Self::show_toast(
                controller,
                "Attachments cannot be added to read-only or locked notes.",
            );
            return;
        }
        state.worker.send(WorkerCommand::ImportAttachmentFiles {
            note_id: note.id,
            paths,
        });
    }

    pub(crate) fn request_load_note_attachments(&self, note_id: NoteId) {
        self.worker
            .send(WorkerCommand::LoadNoteAttachments { note_id });
    }

    pub(crate) fn on_attachments_loaded(&mut self, note_id: NoteId, items: Vec<LoadedAttachment>) {
        if self.selected_note.as_ref().is_none_or(|n| n.id != note_id) {
            return;
        }
        let mut cache: HashMap<AttachmentId, AttachmentRenderData> =
            HashMap::with_capacity(items.len());
        for item in items {
            cache.insert(item.id, to_render_data(item));
        }
        if self.editor.set_attachment_cache(cache) {
            self.render_canvas(true);
        }
    }

    pub(crate) fn on_attachments_imported(
        controller: &Rc<RefCell<Self>>,
        note_id: NoteId,
        items: Vec<LoadedAttachment>,
    ) {
        if items.is_empty() {
            return;
        }
        let mut any_changed = false;
        let last_outcome = {
            let mut state = controller.borrow_mut();
            if !state
                .selected_note
                .as_ref()
                .is_some_and(|n| n.id == note_id && n.deleted_at.is_none() && !n.is_locked)
            {
                return;
            }
            let mut outcome = folio_editor::EditorOutcome::default();
            for item in items {
                let id = item.id;
                let display = if item.is_image {
                    AttachmentDisplay::Inline
                } else {
                    AttachmentDisplay::Card
                };
                state.editor.upsert_attachment_data(to_render_data(item));
                let out = state
                    .editor
                    .insert_attachment(id, display, None, Instant::now());
                any_changed |= out.doc_changed;
                outcome = out;
            }
            outcome.doc_changed |= any_changed;
            outcome.needs_render = true;
            outcome
        };
        Self::finish_editor_outcome(controller, &last_outcome, true);
    }

    pub(crate) fn open_attachment_menu(&mut self, id: AttachmentId, canvas_x: i32, canvas_y: i32) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };
        self.active_menu_attachment = Some(id);
        let sidebar_w = if self.config.sidebar_collapsed {
            0.0
        } else {
            238.0
        };
        let filename = self
            .editor
            .attachment_meta(id)
            .map_or("Attachment", |m| m.filename.as_str())
            .to_string();
        let anchor_x = sidebar_w + 304.0 + (canvas_x as f32);
        let anchor_y = 96.0 + (canvas_y as f32);
        ui.set_attachment_menu_filename(filename.into());
        ui.set_attachment_menu_anchor_x(anchor_x);
        ui.set_attachment_menu_anchor_y(anchor_y);
        ui.set_attachment_menu_read_only(self.editor.is_read_only());
        ui.set_attachment_menu_open(true);
    }

    pub(crate) fn close_attachment_menu(&mut self) {
        self.active_menu_attachment = None;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_attachment_menu_open(false);
        }
    }

    pub(crate) fn open_caption_dialog(&mut self) {
        let Some(id) = self.active_menu_attachment else {
            return;
        };
        self.close_attachment_menu();
        if self.editor.is_read_only() {
            return;
        }
        self.active_caption_attachment = Some(id);
        let current_caption = self.editor.attachment_caption(id);
        let filename = self
            .editor
            .attachment_meta(id)
            .map_or("Attachment", |m| m.filename.as_str())
            .to_string();
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_caption_dialog_filename(filename.into());
            ui.set_caption_dialog_value(current_caption.into());
            ui.set_caption_dialog_open(true);
            ui.invoke_focus_caption_dialog_input();
        }
    }

    pub(crate) fn close_caption_dialog(&mut self) {
        self.active_caption_attachment = None;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_caption_dialog_open(false);
            ui.invoke_focus_editor_canvas();
        }
    }

    pub(crate) fn submit_caption_dialog(controller: &Rc<RefCell<Self>>, raw_caption: &str) {
        let id_opt = {
            let mut state = controller.borrow_mut();
            let id = state.active_caption_attachment.take();
            if let Some(ui) = state.ui_weak.upgrade() {
                ui.set_caption_dialog_open(false);
            }
            id
        };
        let Some(id) = id_opt else {
            return;
        };
        let trimmed = raw_caption.trim();
        let caption = (!trimmed.is_empty()).then(|| trimmed.to_string());
        Self::run_editor_cmd(controller, true, |ed| {
            ed.update_attachment_caption(id, caption, Instant::now())
        });
    }

    pub(crate) fn open_lightbox(&mut self, id: AttachmentId) {
        self.lightbox_attachment = Some(id);
        let (filename, meta_label) = match self.editor.attachment_meta(id) {
            Some(m) => {
                let dims = match (m.width, m.height) {
                    (Some(w), Some(h)) => format!("{w}×{h} · "),
                    _ => String::new(),
                };
                (
                    m.filename.clone(),
                    format!("{dims}{}", human_readable_size(m.byte_size)),
                )
            }
            None => ("Image".to_string(), String::new()),
        };
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_lightbox_filename(filename.into());
            ui.set_lightbox_meta_label(meta_label.into());
            ui.set_lightbox_image(Image::default());
            ui.set_lightbox_loading(true);
            ui.set_lightbox_open(true);
            ui.invoke_focus_lightbox();
        }
        self.worker
            .send(WorkerCommand::LoadLightboxImage { attachment_id: id });
    }

    pub(crate) fn on_lightbox_loaded(
        &mut self,
        attachment_id: AttachmentId,
        filename: String,
        byte_size: u64,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) {
        if self.lightbox_attachment != Some(attachment_id) {
            return;
        }
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };
        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
        buf.make_mut_bytes().copy_from_slice(rgba);
        ui.set_lightbox_filename(filename.into());
        ui.set_lightbox_meta_label(
            format!("{width}×{height} · {}", human_readable_size(byte_size)).into(),
        );
        ui.set_lightbox_image(Image::from_rgba8(buf));
        ui.set_lightbox_loading(false);
    }

    pub(crate) fn close_lightbox(&mut self) {
        self.lightbox_attachment = None;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_lightbox_open(false);
            ui.set_lightbox_loading(false);
            ui.set_lightbox_image(Image::default());
            if self.selected_note.is_some() {
                ui.invoke_focus_editor_canvas();
            }
        }
    }

    pub(crate) fn request_open_attachment_external(&self, id: AttachmentId) {
        self.worker
            .send(WorkerCommand::OpenAttachmentExternal { attachment_id: id });
    }

    pub(crate) fn launch_external_path(controller: &Rc<RefCell<Self>>, path: &Path) {
        if let Err(err) = Command::new("xdg-open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Self::show_toast(
                controller,
                &format!("Could not open attachment via xdg-open: {err}"),
            );
        }
    }

    pub(crate) fn request_save_attachment_copy(controller: &Rc<RefCell<Self>>, id: AttachmentId) {
        let (default_name, tx) = {
            let state = controller.borrow();
            let name = state
                .editor
                .attachment_meta(id)
                .map_or_else(|| "attachment".to_string(), |m| m.filename.clone());
            (name, state.worker.sender())
        };
        file_dialog::spawn_save_attachment_copy(default_name, id, tx);
    }

    pub(crate) fn remove_active_attachment(controller: &Rc<RefCell<Self>>) {
        let id_opt = {
            let mut state = controller.borrow_mut();
            let id = state.active_menu_attachment;
            state.close_attachment_menu();
            id
        };
        let Some(id) = id_opt else {
            return;
        };
        Self::run_editor_cmd(controller, true, |ed| {
            ed.remove_attachment_block(id, Instant::now())
        });
    }
}

pub(crate) fn toast_saved_copy(controller: &Rc<RefCell<AppController>>, filename: &str) {
    AppController::show_toast(controller, &format!("Saved copy of \"{filename}\"."));
}
