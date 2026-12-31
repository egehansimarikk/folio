use std::cell::RefCell;
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::str::FromStr;
use std::time::{Duration, Instant};

use chrono::{Local, Utc};
use folio_core::{
    ActiveFormatting, AppConfig, AttachmentId, CollectionFilter, Document, FolderId,
    FolderTreeItem, HighlightColor, ListType, MarkFlags, Note, NoteId, NoteSummary, SidebarCounts,
    SmartFolderId, SmartFolderSummary, SortOrder, TagInfo, TextStyle, classify_note_group,
    format_note_timestamp, ops::normalize_link_url,
};
use folio_editor::{EditorKey, EditorOutcome, KeyModifiers, RichEditor};
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode,
    VecModel, Weak, platform::Key,
};

use crate::attachments_ui::{document_has_attachment_block, toast_saved_copy};
use crate::clipboard::ClipboardBridge;
use crate::quick_switcher::QuickSwitcherState;
use crate::updater::UpdateInfo;
use crate::worker::{SelectionUpdate, StorageWorker, ViewSnapshot, WorkerCommand, WorkerEvent};
use crate::{
    FolderRow, FormattingState, MainWindow, MoveTargetRow, NoteRow, SmartFolderRow, TagChipLine,
    TagRow, Theme,
};

const AUTOSAVE_DEBOUNCE_MS: u64 = 350;
const SEARCH_DEBOUNCE_MS: u64 = 40;
const TOAST_DURATION_MS: u64 = 4200;
const CARET_BLINK_MS: u64 = 530;

#[derive(Debug, Clone)]
struct PendingSave {
    id: NoteId,
    doc: Document,
    revision: u64,
}

#[derive(Debug, Clone)]
enum FolderDialogMode {
    Create { parent_id: Option<FolderId> },
    Rename { id: FolderId },
}

#[derive(Debug, Clone)]
pub(crate) enum ConfirmAction {
    DeleteFolder { id: FolderId },
    DeleteSmartFolder { id: SmartFolderId },
    PermanentlyDeleteNote { id: NoteId },
    EmptyRecentlyDeleted,
}

pub struct AppController {
    pub(crate) ui_weak: Weak<MainWindow>,
    pub(crate) worker: StorageWorker,
    pub(crate) editor: RichEditor,
    clipboard: ClipboardBridge,
    pub(crate) config: AppConfig,
    pub(crate) filter: CollectionFilter,
    pub(crate) search_query: String,
    pub(crate) search_gen: u64,
    pub(crate) folders: Vec<FolderTreeItem>,
    pub(crate) smart_folders: Vec<SmartFolderSummary>,
    pub(crate) tags: Vec<TagInfo>,
    pub(crate) counts: SidebarCounts,
    pub(crate) notes: Vec<NoteSummary>,
    pub(crate) selected_note: Option<Note>,
    edit_revision: u64,
    pending_save: Option<PendingSave>,
    folder_dialog_mode: Option<FolderDialogMode>,
    pub(crate) confirm_action: Option<ConfirmAction>,
    pub(crate) editing_smart_folder_id: Option<SmartFolderId>,
    pub(crate) smart_folder_preview_gen: u64,
    pub(crate) quick_switcher: QuickSwitcherState,
    pub(crate) active_menu_attachment: Option<AttachmentId>,
    pub(crate) active_caption_attachment: Option<AttachmentId>,
    pub(crate) lightbox_attachment: Option<AttachmentId>,
    autosave_timer: Timer,
    search_timer: Timer,
    toast_timer: Timer,
    caret_blink_timer: Timer,
    note_transition_timer: Timer,
    editor_focused: bool,
    pending_update: Option<UpdateInfo>,
}

impl AppController {
    pub fn new(ui_weak: Weak<MainWindow>, worker: StorageWorker) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            ui_weak,
            worker,
            editor: RichEditor::new(),
            clipboard: ClipboardBridge::new(),
            config: AppConfig::default(),
            filter: CollectionFilter::AllNotes,
            search_query: String::new(),
            search_gen: 0,
            folders: Vec::new(),
            smart_folders: Vec::new(),
            tags: Vec::new(),
            counts: SidebarCounts::default(),
            notes: Vec::new(),
            selected_note: None,
            edit_revision: 0,
            pending_save: None,
            folder_dialog_mode: None,
            confirm_action: None,
            editing_smart_folder_id: None,
            smart_folder_preview_gen: 0,
            quick_switcher: QuickSwitcherState::default(),
            active_menu_attachment: None,
            active_caption_attachment: None,
            lightbox_attachment: None,
            autosave_timer: Timer::default(),
            search_timer: Timer::default(),
            toast_timer: Timer::default(),
            caret_blink_timer: Timer::default(),
            note_transition_timer: Timer::default(),
            editor_focused: false,
            pending_update: None,
        }))
    }

    #[allow(clippy::too_many_lines)]
    pub fn bind_ui_callbacks(controller: &Rc<RefCell<Self>>, ui: &MainWindow) {
        {
            let ctrl = Rc::clone(controller);
            ui.on_toggle_sidebar(move || {
                ctrl.borrow_mut().toggle_sidebar();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_toggle_theme(move || {
                ctrl.borrow_mut().toggle_theme();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_toggle_word_count(move || {
                ctrl.borrow_mut().toggle_word_count();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_select_all_notes(move || {
                ctrl.borrow_mut().set_filter(CollectionFilter::AllNotes);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_select_pinned_notes(move || {
                ctrl.borrow_mut().set_filter(CollectionFilter::Pinned);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_select_recently_deleted(move || {
                ctrl.borrow_mut()
                    .set_filter(CollectionFilter::RecentlyDeleted);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_select_smart_folder(move |id_str| {
                if let Ok(sfid) = SmartFolderId::from_str(id_str.as_str()) {
                    ctrl.borrow_mut()
                        .set_filter(CollectionFilter::SmartFolder(sfid));
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_select_folder(move |id_str| {
                if let Ok(fid) = FolderId::from_str(id_str.as_str()) {
                    ctrl.borrow_mut().set_filter(CollectionFilter::Folder(fid));
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_select_tag(move |tag_norm| {
                let mut state = ctrl.borrow_mut();
                let target = tag_norm.to_string();
                if state.filter == CollectionFilter::Tag(target.clone()) {
                    state.set_filter(CollectionFilter::AllNotes);
                } else {
                    state.set_filter(CollectionFilter::Tag(target));
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_clear_tag_filter(move || {
                ctrl.borrow_mut().set_filter(CollectionFilter::AllNotes);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_select_sort_order(move |idx| {
                ctrl.borrow_mut().set_sort_order(SortOrder::from_index(idx));
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_search_changed(move |query| {
                AppController::schedule_search(&ctrl, query.to_string());
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_create_note(move || {
                ctrl.borrow_mut().create_note();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_select_note(move |id_str| {
                if let Ok(nid) = NoteId::from_str(id_str.as_str()) {
                    ctrl.borrow_mut().select_note(nid);
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_toggle_pin_selected(move || {
                ctrl.borrow_mut().toggle_pin_selected();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_delete_selected_note(move || {
                ctrl.borrow_mut().soft_delete_selected();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_restore_selected_note(move || {
                ctrl.borrow_mut().restore_selected();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_request_permanent_delete_selected(move || {
                ctrl.borrow_mut().prompt_permanent_delete_selected();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_request_empty_trash(move || {
                ctrl.borrow_mut().prompt_empty_trash();
            });
        }

        // Phase 2B Formatting, List, Structured Block, Link, Table & Find callbacks
        {
            let ctrl = Rc::clone(controller);
            ui.on_set_block_style(move |style_str| {
                if let Some(style) = parse_text_style(style_str.as_str()) {
                    AppController::run_editor_cmd(&ctrl, true, |ed| {
                        ed.set_block_style(style, Instant::now())
                    });
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_toggle_mark(move |mark_str| {
                if let Some(mark) = parse_mark_flag(mark_str.as_str()) {
                    AppController::run_editor_cmd(&ctrl, true, |ed| {
                        ed.toggle_mark(mark, Instant::now())
                    });
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_set_highlight(move |color_str| {
                let color = parse_highlight_color(color_str.as_str());
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.set_highlight(color, Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_link_popover(move || {
                ctrl.borrow_mut().open_link_popover();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_apply_link(move |url, label| {
                AppController::apply_link(&ctrl, url.as_str(), label.as_str());
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_remove_link(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.set_link(None, None, Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_external_url(move |url| {
                AppController::open_external_url(&ctrl, url.as_str());
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_toggle_list(move |kind_str| {
                if let Some(list_type) = parse_list_type(kind_str.as_str()) {
                    AppController::run_editor_cmd(&ctrl, true, |ed| {
                        ed.toggle_list(list_type, Instant::now())
                    });
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_indent_list(move |delta| {
                let step = if delta >= 0 { 1 } else { -1 };
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.indent_list(step, Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_toggle_auto_sort_checked(move || {
                AppController::toggle_auto_sort_checked(&ctrl);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_toggle_code_block(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.toggle_code_block(None, Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_toggle_blockquote(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.toggle_blockquote(Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_insert_divider(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| ed.insert_divider(Instant::now()));
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_pick_attachments(move || {
                AppController::pick_attachments(&ctrl);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_table_button_clicked(move || {
                AppController::on_table_button_clicked(&ctrl);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_table_add_row_above(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.table_add_row_above(Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_table_add_row_below(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.table_add_row_below(Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_table_remove_row(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.table_remove_row(Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_table_add_col_left(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.table_add_col_left(Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_table_add_col_right(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.table_add_col_right(Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_table_remove_col(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| {
                    ed.table_remove_col(Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_table_delete(move || {
                AppController::run_editor_cmd(&ctrl, true, |ed| ed.table_delete(Instant::now()));
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_find_bar(move || {
                ctrl.borrow_mut().open_find_bar();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_close_find_bar(move || {
                ctrl.borrow_mut().close_find_bar();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_find_query_changed(move |query| {
                ctrl.borrow_mut().on_find_query_changed(query.as_str());
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_find_next(move || {
                ctrl.borrow_mut().on_find_next();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_find_prev(move || {
                ctrl.borrow_mut().on_find_prev();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_replace_current(move |replacement| {
                AppController::run_editor_cmd(&ctrl, false, |ed| {
                    ed.replace_current(replacement.as_str(), Instant::now())
                });
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_replace_all(move |replacement| {
                AppController::run_editor_cmd(&ctrl, false, |ed| {
                    let (outcome, _count) = ed.replace_all(replacement.as_str(), Instant::now());
                    outcome
                });
            });
        }

        // Rich-text canvas callbacks
        {
            let ctrl = Rc::clone(controller);
            ui.on_canvas_resized(move |w, h| {
                ctrl.borrow_mut().on_canvas_resized(w, h);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_canvas_focus_changed(move |focused| {
                AppController::on_canvas_focus_changed(&ctrl, focused);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_canvas_pointer_down(move |x, y, shift, ctrl_held| {
                AppController::on_canvas_pointer_down(&ctrl, x, y, shift, ctrl_held);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_canvas_secondary_click(move |x, y| {
                let outcome = {
                    let mut state = ctrl.borrow_mut();
                    if state.selected_note.is_none() {
                        return;
                    }
                    state.editor.secondary_click(x, y)
                };
                AppController::finish_editor_outcome(&ctrl, &outcome, false);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_canvas_pointer_hover(move |x, y| {
                ctrl.borrow_mut().on_canvas_pointer_hover(x, y);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_canvas_pointer_move(move |x, y| {
                ctrl.borrow_mut().on_canvas_pointer_move(x, y);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_canvas_pointer_up(move || {
                AppController::on_canvas_pointer_up(&ctrl);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_canvas_scroll(move |dy| {
                ctrl.borrow_mut().on_canvas_scroll(dy);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_canvas_set_scroll(move |y| {
                ctrl.borrow_mut().on_canvas_set_scroll(y);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_canvas_key_pressed(move |text, ctrl_m, shift_m, alt_m, meta_m| {
                AppController::on_canvas_key_pressed(
                    &ctrl,
                    text.as_str(),
                    KeyModifiers {
                        ctrl: ctrl_m,
                        shift: shift_m,
                        alt: alt_m,
                        meta: meta_m,
                    },
                )
            });
        }

        // Attachment overlay callbacks
        {
            let ctrl = Rc::clone(controller);
            ui.on_attachment_menu_edit_caption(move || {
                ctrl.borrow_mut().open_caption_dialog();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_attachment_menu_open_external(move || {
                let mut state = ctrl.borrow_mut();
                if let Some(id) = state.active_menu_attachment {
                    state.close_attachment_menu();
                    state.request_open_attachment_external(id);
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_attachment_menu_save_copy(move || {
                let id_opt = {
                    let mut state = ctrl.borrow_mut();
                    let id = state.active_menu_attachment;
                    state.close_attachment_menu();
                    id
                };
                if let Some(id) = id_opt {
                    AppController::request_save_attachment_copy(&ctrl, id);
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_attachment_menu_delete(move || {
                AppController::remove_active_attachment(&ctrl);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_close_attachment_menu(move || {
                ctrl.borrow_mut().close_attachment_menu();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_submit_caption_dialog(move |text| {
                AppController::submit_caption_dialog(&ctrl, text.as_str());
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_cancel_caption_dialog(move || {
                ctrl.borrow_mut().close_caption_dialog();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_lightbox_open_external(move || {
                let state = ctrl.borrow();
                if let Some(id) = state.lightbox_attachment {
                    state.request_open_attachment_external(id);
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_lightbox_save_copy(move || {
                let id_opt = ctrl.borrow().lightbox_attachment;
                if let Some(id) = id_opt {
                    AppController::request_save_attachment_copy(&ctrl, id);
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_close_lightbox(move || {
                ctrl.borrow_mut().close_lightbox();
            });
        }

        // Smart Folder dialog callbacks
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_new_smart_folder_dialog(move || {
                ctrl.borrow_mut().open_new_smart_folder_dialog();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_edit_smart_folder_dialog(move |id_str| {
                if let Ok(sfid) = SmartFolderId::from_str(id_str.as_str()) {
                    ctrl.borrow_mut().open_edit_smart_folder_dialog(sfid);
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_delete_smart_folder_dialog(move |id_str, name| {
                if let Ok(sfid) = SmartFolderId::from_str(id_str.as_str()) {
                    ctrl.borrow_mut()
                        .prompt_delete_smart_folder(sfid, name.as_str());
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_smart_folder_rules_changed(move || {
                ctrl.borrow_mut().request_smart_folder_preview();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_submit_smart_folder_dialog(move || {
                ctrl.borrow_mut().submit_smart_folder_dialog();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_cancel_smart_folder_dialog(move || {
                ctrl.borrow_mut().close_smart_folder_dialog();
            });
        }

        // Quick Switcher (Ctrl+P) callbacks
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_quick_switcher(move || {
                ctrl.borrow_mut().open_quick_switcher();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_quick_switcher_query_changed(move |q| {
                ctrl.borrow_mut()
                    .on_quick_switcher_query_changed(q.to_string());
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_quick_switcher_move_selection(move |delta| {
                ctrl.borrow_mut().on_quick_switcher_move_selection(delta);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_quick_switcher_select_index(move |idx| {
                if idx >= 0 {
                    ctrl.borrow_mut().activate_quick_switcher_index(idx as usize);
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_quick_switcher_activate_selected(move || {
                ctrl.borrow_mut().activate_quick_switcher_selected();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_close_quick_switcher(move || {
                ctrl.borrow_mut().close_quick_switcher();
            });
        }

        // Folder & modal callbacks
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_new_folder_dialog(move |parent_str| {
                let parent_id = if parent_str.is_empty() {
                    None
                } else {
                    FolderId::from_str(parent_str.as_str()).ok()
                };
                ctrl.borrow_mut().open_new_folder_dialog(parent_id);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_rename_folder_dialog(move |id_str, current_name| {
                if let Ok(fid) = FolderId::from_str(id_str.as_str()) {
                    ctrl.borrow_mut()
                        .open_rename_folder_dialog(fid, current_name.to_string());
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_delete_folder_dialog(move |id_str, folder_name| {
                if let Ok(fid) = FolderId::from_str(id_str.as_str()) {
                    ctrl.borrow_mut()
                        .prompt_delete_folder(fid, folder_name.as_str());
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_submit_folder_dialog(move |name| {
                ctrl.borrow_mut().submit_folder_dialog(name.as_str());
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_cancel_folder_dialog(move || {
                ctrl.borrow_mut().close_folder_dialog();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_move_note_dialog(move || {
                ctrl.borrow_mut().open_move_note_dialog();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_move_note_to_folder(move |folder_str| {
                let target = if folder_str.is_empty() {
                    None
                } else {
                    FolderId::from_str(folder_str.as_str()).ok()
                };
                ctrl.borrow_mut().move_selected_note(target);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_close_move_note_dialog(move || {
                ctrl.borrow_mut().close_move_note_dialog();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_confirm_action(move || {
                ctrl.borrow_mut().execute_confirm_action();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_cancel_confirm(move || {
                ctrl.borrow_mut().close_confirm_dialog();
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_dismiss_toast(move || {
                if let Some(ui) = ctrl.borrow().ui_weak.upgrade() {
                    ui.set_toast_message(SharedString::new());
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_open_update_release(move || {
                let url = ctrl
                    .borrow()
                    .pending_update
                    .as_ref()
                    .map(|u| u.release_url.clone());
                if let Some(url) = url {
                    AppController::open_external_url(&ctrl, &url);
                }
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_copy_update_command(move || {
                AppController::copy_update_command(&ctrl);
            });
        }
        {
            let ctrl = Rc::clone(controller);
            ui.on_dismiss_update(move || {
                ctrl.borrow_mut().dismiss_update();
            });
        }
    }

    pub fn bootstrap(&self) {
        self.worker.send(WorkerCommand::Bootstrap);
    }

    pub fn shutdown(&mut self) {
        self.autosave_timer.stop();
        self.search_timer.stop();
        self.caret_blink_timer.stop();
        let pending = self.pending_save.take().map(|p| (p.id, p.doc));
        self.worker.shutdown_and_flush(pending);
    }

    pub fn handle_worker_event(controller: &Rc<RefCell<Self>>, event: WorkerEvent) {
        match event {
            WorkerEvent::Bootstrapped {
                config,
                snapshot,
                selected_note,
            } => {
                let mut state = controller.borrow_mut();
                state.config = config;
                state.apply_config_to_ui();
                state.apply_snapshot(snapshot);
                let should_focus = selected_note.is_some();
                state.set_selected_note_in_ui(selected_note, should_focus);
                if state.config.check_updates_enabled {
                    state
                        .worker
                        .send(WorkerCommand::CheckForUpdates { force: false });
                }
            }
            WorkerEvent::ViewRefreshed {
                snapshot,
                selection,
            } => {
                let mut state = controller.borrow_mut();
                if snapshot.search_gen < state.search_gen {
                    return;
                }
                state.apply_snapshot(snapshot);
                if let SelectionUpdate::Set(note_opt) = selection {
                    let should_skip = note_opt.as_ref().is_some_and(|loaded| {
                        state
                            .pending_save
                            .as_ref()
                            .is_some_and(|p| p.id == loaded.id)
                    });
                    if !should_skip {
                        state.set_selected_note_in_ui(note_opt, false);
                    }
                }
            }
            WorkerEvent::NoteLoaded { note } => {
                let mut state = controller.borrow_mut();
                if let Some(ref loaded) = note
                    && state
                        .pending_save
                        .as_ref()
                        .is_some_and(|p| p.id == loaded.id)
                {
                    return;
                }
                state.set_selected_note_in_ui(note, false);
                state.sync_note_list_model();
            }
            WorkerEvent::NoteCreated { note, snapshot } => {
                let mut state = controller.borrow_mut();
                state.apply_snapshot(snapshot);
                state.set_selected_note_in_ui(Some(note), true);
            }
            WorkerEvent::NoteSaved {
                note,
                revision,
                snapshot,
            } => {
                let mut state = controller.borrow_mut();
                if snapshot.search_gen >= state.search_gen {
                    state.apply_snapshot(snapshot);
                }
                let is_current = state
                    .selected_note
                    .as_ref()
                    .is_some_and(|cur| cur.id == note.id);
                if is_current {
                    state.selected_note = Some(note.clone());
                    if let Some(ui) = state.ui_weak.upgrade() {
                        ui.set_editor_meta_timestamp(format_editor_meta_timestamp(&note).into());
                        if revision >= state.edit_revision && state.pending_save.is_none() {
                            ui.set_editor_save_status("Saved".into());
                        }
                    }
                }
                state.sync_note_list_model();
            }
            WorkerEvent::FoldersUpdated { folders, counts } => {
                let mut state = controller.borrow_mut();
                state.folders = folders;
                state.counts = counts;
                state.sync_sidebar_ui();
                state.sync_editor_folder_label();
            }
            WorkerEvent::FolderDeleted {
                deleted_id,
                snapshot,
                selected_note,
            } => {
                let mut state = controller.borrow_mut();
                if state.filter == CollectionFilter::Folder(deleted_id) {
                    state.filter = CollectionFilter::AllNotes;
                }
                state.apply_snapshot(snapshot);
                state.set_selected_note_in_ui(selected_note, false);
            }
            WorkerEvent::SmartFolderSaved {
                id,
                snapshot,
                selected_note,
            } => {
                let mut state = controller.borrow_mut();
                state.filter = CollectionFilter::SmartFolder(id);
                state.apply_snapshot(snapshot);
                state.set_selected_note_in_ui(selected_note, false);
            }
            WorkerEvent::SmartFolderDeleted {
                deleted_id,
                snapshot,
                selected_note,
            } => {
                let mut state = controller.borrow_mut();
                if state.filter == CollectionFilter::SmartFolder(deleted_id) {
                    state.filter = CollectionFilter::AllNotes;
                }
                state.apply_snapshot(snapshot);
                state.set_selected_note_in_ui(selected_note, false);
            }
            WorkerEvent::SmartFolderPreviewCount { count, preview_gen } => {
                controller
                    .borrow()
                    .on_smart_folder_preview_count(count, preview_gen);
            }
            WorkerEvent::QuickSwitcherIndexLoaded {
                notes,
                folders,
                smart_folders,
                tags,
            } => {
                controller.borrow_mut().on_quick_switcher_index_loaded(
                    notes,
                    folders,
                    smart_folders,
                    tags,
                );
            }
            WorkerEvent::NoteAttachmentsLoaded { note_id, items } => {
                controller
                    .borrow_mut()
                    .on_attachments_loaded(note_id, items);
            }
            WorkerEvent::AttachmentsImported { note_id, items } => {
                Self::on_attachments_imported(controller, note_id, items);
            }
            WorkerEvent::LightboxImageLoaded {
                attachment_id,
                filename,
                byte_size,
                width,
                height,
                rgba,
            } => {
                controller.borrow_mut().on_lightbox_loaded(
                    attachment_id,
                    filename,
                    byte_size,
                    width,
                    height,
                    &rgba,
                );
            }
            WorkerEvent::AttachmentOpenReady { path } => {
                Self::launch_external_path(controller, &path);
            }
            WorkerEvent::AttachmentSaved { filename } => {
                toast_saved_copy(controller, &filename);
            }
            WorkerEvent::UpdateAvailable(info) => {
                let mut state = controller.borrow_mut();
                if state.config.dismissed_update_version.as_deref() == Some(info.tag_name.as_str())
                {
                    return;
                }
                if let Some(ui) = state.ui_weak.upgrade() {
                    ui.set_update_version(info.version.clone().into());
                    ui.set_update_has_command(info.suggested_command.is_some());
                    ui.set_update_available(true);
                }
                state.pending_update = Some(info);
            }
            WorkerEvent::Error { message } => {
                Self::show_toast(controller, &message);
            }
        }
    }

    // -------------------------------------------------------------------------
    // Phase 2B Formatting, Links, Tables & In-Note Find Bridge
    // -------------------------------------------------------------------------

    pub(crate) fn run_editor_cmd<F>(
        controller: &Rc<RefCell<Self>>,
        refocus_canvas: bool,
        f: F,
    ) -> EditorOutcome
    where
        F: FnOnce(&mut RichEditor) -> EditorOutcome,
    {
        let outcome = {
            let mut state = controller.borrow_mut();
            if state.selected_note.is_none() {
                return EditorOutcome::default();
            }
            f(&mut state.editor)
        };
        Self::finish_editor_outcome(controller, &outcome, refocus_canvas);
        outcome
    }

    pub(crate) fn finish_editor_outcome(
        controller: &Rc<RefCell<Self>>,
        outcome: &EditorOutcome,
        refocus_canvas: bool,
    ) {
        {
            let mut state = controller.borrow_mut();
            if outcome.needs_render || outcome.scroll_changed {
                state.render_canvas(false);
            }
            if outcome.formatting_changed || outcome.doc_changed {
                state.sync_formatting_ui();
            }
            if outcome.doc_changed {
                state.sync_find_status_ui();
            }
            if let Some(ui) = state.ui_weak.upgrade() {
                ui.set_over_table_divider(state.editor.over_table_divider());
                ui.set_over_interactive(state.editor.over_interactive());
                if refocus_canvas && !outcome.request_open_link {
                    ui.invoke_focus_editor_canvas();
                }
            }
            if outcome.consumed && state.editor_focused && !state.editor.is_read_only() {
                Self::restart_caret_blink_locked(controller, &mut state);
            }
        }

        if outcome.doc_changed {
            Self::on_editor_document_mutated(controller);
        }
        if outcome.request_open_link {
            controller.borrow_mut().open_link_popover();
        }
        if let Some(ref url) = outcome.open_url {
            Self::open_external_url(controller, url);
        }
        if let Some(ref tag_norm) = outcome.filter_tag {
            controller
                .borrow_mut()
                .set_filter(CollectionFilter::Tag(tag_norm.clone()));
        }
        if let Some(att_id) = outcome.open_lightbox {
            controller.borrow_mut().open_lightbox(att_id);
        }
        if let Some(att_id) = outcome.open_attachment_external {
            controller
                .borrow()
                .request_open_attachment_external(att_id);
        }
        if let Some((att_id, cx, cy)) = outcome.open_attachment_menu {
            controller
                .borrow_mut()
                .open_attachment_menu(att_id, cx, cy);
        }
    }

    fn open_link_popover(&mut self) {
        if self.selected_note.is_none() || self.editor.is_read_only() {
            return;
        }
        let (url, label) = self.editor.active_link_info();
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_link_dialog_editing(!url.is_empty());
            ui.set_link_dialog_url(url.into());
            ui.set_link_dialog_label(label.into());
            ui.set_link_popover_open(true);
            ui.invoke_focus_link_dialog_input();
        }
    }

    fn apply_link(controller: &Rc<RefCell<Self>>, raw_url: &str, raw_label: &str) {
        let trimmed_url = raw_url.trim();
        if trimmed_url.is_empty() {
            Self::run_editor_cmd(controller, true, |ed| {
                ed.set_link(None, None, Instant::now())
            });
            return;
        }
        let Some(safe_url) = normalize_link_url(trimmed_url) else {
            Self::show_toast(
                controller,
                "Please enter a valid http://, https://, or mailto: URL.",
            );
            return;
        };
        let label = raw_label.trim();
        let display = (!label.is_empty()).then_some(label);
        Self::run_editor_cmd(controller, true, |ed| {
            ed.set_link(Some(&safe_url), display, Instant::now())
        });
    }

    fn open_external_url(controller: &Rc<RefCell<Self>>, raw_url: &str) {
        let Some(safe_url) = normalize_link_url(raw_url) else {
            Self::show_toast(controller, "Blocked unsafe or invalid link URL.");
            return;
        };
        if let Err(err) = Command::new("xdg-open")
            .arg(&safe_url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Self::show_toast(
                controller,
                &format!("Could not open link via xdg-open: {err}"),
            );
        }
    }

    fn toggle_auto_sort_checked(controller: &Rc<RefCell<Self>>) {
        let outcome = {
            let mut state = controller.borrow_mut();
            let next = !state.config.auto_sort_checked;
            state.config.auto_sort_checked = next;
            if let Some(ui) = state.ui_weak.upgrade() {
                ui.set_auto_sort_checked(next);
            }
            state.save_config();
            state.editor.set_auto_sort_checked(next, Instant::now())
        };
        Self::finish_editor_outcome(controller, &outcome, false);
    }

    fn on_table_button_clicked(controller: &Rc<RefCell<Self>>) {
        let inside_table = {
            let state = controller.borrow();
            if state.selected_note.is_none() || state.editor.is_read_only() {
                return;
            }
            state.editor.active_table_info().is_some()
        };

        if inside_table {
            let state = controller.borrow();
            state.sync_formatting_ui();
            if let Some(ui) = state.ui_weak.upgrade() {
                ui.set_table_popover_open(true);
            }
        } else {
            Self::run_editor_cmd(controller, true, |ed| {
                ed.insert_table(2, 2, Instant::now())
            });
        }
    }

    fn open_find_bar(&mut self) {
        if self.selected_note.is_none() {
            return;
        }
        if let Some(selected) = self.editor.selected_single_line_text() {
            let outcome = self.editor.set_find_query(&selected);
            if let Some(ui) = self.ui_weak.upgrade() {
                ui.set_find_query(selected.into());
            }
            if outcome.needs_render || outcome.scroll_changed {
                self.render_canvas(false);
            }
        } else if !self.editor.find_query().is_empty() {
            let existing = self.editor.find_query().to_string();
            let outcome = self.editor.set_find_query(&existing);
            if outcome.needs_render || outcome.scroll_changed {
                self.render_canvas(false);
            }
        }

        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_find_bar_open(true);
            if self.editor.is_read_only() {
                ui.set_find_replace_expanded(false);
            }
            self.sync_find_status_ui();
            ui.invoke_focus_find_bar();
        }
    }

    fn close_find_bar(&mut self) {
        let outcome = self.editor.clear_find();
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_find_bar_open(false);
            ui.set_find_match_label(SharedString::new());
            ui.invoke_focus_editor_canvas();
        }
        if outcome.needs_render {
            self.render_canvas(false);
        }
    }

    fn on_find_query_changed(&mut self, query: &str) {
        let outcome = self.editor.set_find_query(query);
        self.sync_find_status_ui();
        if outcome.needs_render || outcome.scroll_changed {
            self.render_canvas(false);
        }
    }

    fn on_find_next(&mut self) {
        let outcome = self.editor.find_next();
        self.sync_find_status_ui();
        if outcome.needs_render || outcome.scroll_changed {
            self.render_canvas(false);
        }
    }

    fn on_find_prev(&mut self) {
        let outcome = self.editor.find_prev();
        self.sync_find_status_ui();
        if outcome.needs_render || outcome.scroll_changed {
            self.render_canvas(false);
        }
    }

    fn sync_formatting_ui(&self) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };
        let fmt = self.editor.active_formatting();
        let (table_rows, table_cols) = self
            .editor
            .active_table_info()
            .map_or((0, 0), |(_, _, rows, cols)| (rows as i32, cols as i32));
        ui.set_formatting(formatting_to_slint(&fmt, table_rows, table_cols));
    }

    fn sync_find_status_ui(&self) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };
        if self.editor.find_query().is_empty() {
            ui.set_find_match_label(SharedString::new());
        } else {
            let (cur, total) = self.editor.find_status();
            ui.set_find_match_label(format!("{cur} / {total}").into());
        }
    }

    // -------------------------------------------------------------------------
    // Rich-Text Canvas Bridge
    // -------------------------------------------------------------------------

    fn on_canvas_resized(&mut self, width: f32, height: f32) {
        if width < 10.0 || height < 10.0 {
            return;
        }
        let scale = self
            .ui_weak
            .upgrade()
            .map_or(1.0, |ui| ui.window().scale_factor());
        if self.editor.set_viewport(width, height, scale) {
            self.render_canvas(true);
        }
    }

    fn on_canvas_focus_changed(controller: &Rc<RefCell<Self>>, focused: bool) {
        let mut state = controller.borrow_mut();
        state.editor_focused = focused;
        if let Some(ui) = state.ui_weak.upgrade() {
            ui.set_canvas_focused(focused);
        }
        if state.editor.set_focused(focused) {
            state.render_canvas(false);
        }

        if focused && !state.editor.is_read_only() {
            Self::restart_caret_blink_locked(controller, &mut state);
        } else {
            state.caret_blink_timer.stop();
        }
    }

    fn restart_caret_blink_locked(controller: &Rc<RefCell<Self>>, state: &mut Self) {
        let ctrl_weak = Rc::downgrade(controller);
        state.caret_blink_timer.start(
            TimerMode::Repeated,
            Duration::from_millis(CARET_BLINK_MS),
            move || {
                if let Some(ctrl_rc) = ctrl_weak.upgrade() {
                    let mut st = ctrl_rc.borrow_mut();
                    if st.editor.blink_caret() {
                        st.render_canvas(false);
                    }
                }
            },
        );
    }

    fn on_canvas_pointer_down(
        controller: &Rc<RefCell<Self>>,
        x: f32,
        y: f32,
        shift: bool,
        ctrl: bool,
    ) {
        let outcome = {
            let mut state = controller.borrow_mut();
            if state.selected_note.is_none() {
                return;
            }
            state
                .editor
                .pointer_down_with_mods(x, y, shift, ctrl, Instant::now())
        };
        Self::finish_editor_outcome(controller, &outcome, false);
    }

    fn on_canvas_pointer_hover(&mut self, x: f32, y: f32) {
        if self.selected_note.is_none() {
            return;
        }
        let outcome = self.editor.pointer_hover(x, y);
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_over_table_divider(self.editor.over_table_divider());
            ui.set_over_interactive(self.editor.over_interactive());
        }
        if outcome.needs_render {
            self.render_canvas(false);
        }
    }

    fn on_canvas_pointer_move(&mut self, x: f32, y: f32) {
        let outcome = self.editor.pointer_move(x, y);
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_over_table_divider(self.editor.over_table_divider());
            ui.set_over_interactive(self.editor.over_interactive());
        }
        if outcome.needs_render || outcome.scroll_changed {
            self.render_canvas(false);
        }
        if outcome.formatting_changed {
            self.sync_formatting_ui();
        }
    }

    fn on_canvas_pointer_up(controller: &Rc<RefCell<Self>>) {
        let outcome = {
            let mut state = controller.borrow_mut();
            state.editor.pointer_up_with_time(Instant::now())
        };
        Self::finish_editor_outcome(controller, &outcome, false);
    }

    fn on_canvas_scroll(&mut self, delta_y: f32) {
        if self.editor.scroll_by(delta_y) {
            self.render_canvas(false);
        }
    }

    fn on_canvas_set_scroll(&mut self, y: f32) {
        if self.editor.set_scroll_y(y) {
            self.render_canvas(false);
        }
    }

    fn on_canvas_key_pressed(
        controller: &Rc<RefCell<Self>>,
        raw_text: &str,
        mods: KeyModifiers,
    ) -> bool {
        let Some(editor_key) = translate_slint_key(raw_text) else {
            return false;
        };

        let outcome = {
            let mut state = controller.borrow_mut();
            let Some(active_note) = state.selected_note.as_ref() else {
                return false;
            };
            let active_note_id = active_note.id;
            let writable_unlocked =
                active_note.deleted_at.is_none() && !active_note.is_locked;

            let is_paste = mods.ctrl
                && !mods.alt
                && !mods.shift
                && matches!(editor_key, EditorKey::Text(ref t) if t.eq_ignore_ascii_case("v"));

            let prefetched_text = if is_paste {
                let txt = state.clipboard.get_text();
                if writable_unlocked
                    && txt.as_deref().is_none_or(str::is_empty)
                    && let Some(img) = state.clipboard.get_image()
                {
                    state.worker.send(WorkerCommand::ImportClipboardImage {
                        note_id: active_note_id,
                        width: img.width,
                        height: img.height,
                        rgba: img.rgba,
                    });
                    return true;
                }
                Some(txt)
            } else {
                None
            };

            let Self {
                editor, clipboard, ..
            } = &mut *state;

            let outcome = editor.key_pressed(
                &editor_key,
                mods,
                || match prefetched_text {
                    Some(txt) => txt,
                    None => clipboard.get_text(),
                },
                Instant::now(),
            );

            if let Some(ref clip_text) = outcome.clipboard_write {
                clipboard.set_text(clip_text);
            }

            outcome
        };

        Self::finish_editor_outcome(controller, &outcome, false);
        outcome.consumed
    }

    fn on_editor_document_mutated(controller: &Rc<RefCell<Self>>) {
        let mut state = controller.borrow_mut();
        let Some(ref active) = state.selected_note else {
            return;
        };
        if active.deleted_at.is_some() || active.is_locked {
            return;
        }

        let note_id = active.id;
        let doc_clone = state.editor.document().clone();
        let meta = doc_clone.extract_metadata();
        state.edit_revision += 1;
        let rev = state.edit_revision;

        if let Some(ui) = state.ui_weak.upgrade() {
            ui.set_editor_word_count(meta.word_count as i32);
            ui.set_editor_char_count(meta.char_count as i32);
            ui.set_editor_save_status("Saving…".into());
        }

        state.pending_save = Some(PendingSave {
            id: note_id,
            doc: doc_clone,
            revision: rev,
        });

        let ctrl_weak = Rc::downgrade(controller);
        state.autosave_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(AUTOSAVE_DEBOUNCE_MS),
            move || {
                if let Some(ctrl_rc) = ctrl_weak.upgrade() {
                    ctrl_rc.borrow_mut().flush_pending_save();
                }
            },
        );
    }

    fn sync_canvas_viewport_from_ui(&mut self) {
        if let Some(ui) = self.ui_weak.upgrade() {
            let w = ui.get_canvas_width();
            let h = ui.get_canvas_height();
            let scale = ui.window().scale_factor();
            if w >= 10.0 && h >= 10.0 {
                let _ = self.editor.set_viewport(w, h, scale);
            }
        }
    }

    pub(crate) fn render_canvas(&mut self, force: bool) {
        self.sync_canvas_viewport_from_ui();
        let Some(frame) = self.editor.render(force) else {
            return;
        };
        let metrics = self.editor.scroll_metrics();
        if let Some(ui) = self.ui_weak.upgrade() {
            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(frame.width, frame.height);
            buf.make_mut_bytes().copy_from_slice(&frame.rgba_bytes);
            ui.set_canvas_image(Image::from_rgba8(buf));
            ui.set_canvas_scroll_y(metrics.scroll_y);
            ui.set_canvas_content_height(metrics.content_height);
            ui.set_canvas_viewport_height(metrics.viewport_height);
        }
    }

    // -------------------------------------------------------------------------
    // App State & Navigation Actions
    // -------------------------------------------------------------------------

    pub(crate) fn set_toast_message_direct(&self, message: &str) {
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_toast_message(message.into());
        }
        let weak = self.ui_weak.clone();
        self.toast_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(TOAST_DURATION_MS),
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_toast_message(SharedString::new());
                }
            },
        );
    }

    pub(crate) fn show_toast(controller: &Rc<RefCell<Self>>, message: &str) {
        let state = controller.borrow();
        state.set_toast_message_direct(message);
    }

    fn copy_update_command(controller: &Rc<RefCell<Self>>) {
        let copied = {
            let mut state = controller.borrow_mut();
            let Some(cmd) = state
                .pending_update
                .as_ref()
                .and_then(|u| u.suggested_command.clone())
            else {
                return;
            };
            state.clipboard.set_text(&cmd);
            cmd
        };
        Self::show_toast(controller, &format!("Copied: {copied}"));
    }

    fn dismiss_update(&mut self) {
        if let Some(info) = self.pending_update.take() {
            self.config.dismissed_update_version = Some(info.tag_name);
            self.save_config();
        }
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_update_available(false);
        }
    }

    fn apply_config_to_ui(&mut self) {
        let dark = self.config.theme.is_dark();
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.global::<Theme>().set_dark(dark);
            ui.set_sidebar_collapsed(self.config.sidebar_collapsed);
            ui.set_sort_order_index(self.config.sort_order.as_index());
            ui.set_sort_order_label(self.config.sort_order.label().into());
            ui.set_show_word_count(self.config.show_word_count);
            ui.set_auto_sort_checked(self.config.auto_sort_checked);
        }
        let _ = self
            .editor
            .set_auto_sort_checked(self.config.auto_sort_checked, Instant::now());
        if self.editor.set_dark_mode(dark) && self.selected_note.is_some() {
            self.render_canvas(true);
        }
    }

    fn save_config(&self) {
        self.worker.send(WorkerCommand::SaveConfig(self.config.clone()));
    }

    pub(crate) fn toggle_sidebar(&mut self) {
        self.config.sidebar_collapsed = !self.config.sidebar_collapsed;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_sidebar_collapsed(self.config.sidebar_collapsed);
        }
        self.save_config();
    }

    pub(crate) fn toggle_theme(&mut self) {
        self.config.theme = self.config.theme.toggle();
        let dark = self.config.theme.is_dark();
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.global::<Theme>().set_dark(dark);
        }
        if self.editor.set_dark_mode(dark) && self.selected_note.is_some() {
            self.render_canvas(true);
        }
        self.save_config();
    }

    fn toggle_word_count(&mut self) {
        self.config.show_word_count = !self.config.show_word_count;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_show_word_count(self.config.show_word_count);
        }
        self.save_config();
    }

    pub(crate) fn set_filter(&mut self, filter: CollectionFilter) {
        if self.filter == filter {
            return;
        }
        self.flush_pending_save();
        self.filter = filter;
        self.search_gen += 1;
        self.sync_sidebar_ui();
        self.worker.send(WorkerCommand::RefreshView {
            filter: self.filter.clone(),
            sort_order: self.config.sort_order,
            search_query: self.search_query.clone(),
            search_gen: self.search_gen,
            preferred_note_id: self.selected_note.as_ref().map(|n| n.id),
            load_selected_note: true,
        });
    }

    fn set_sort_order(&mut self, order: SortOrder) {
        if self.config.sort_order == order {
            return;
        }
        self.config.sort_order = order;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_sort_order_index(order.as_index());
            ui.set_sort_order_label(order.label().into());
        }
        self.save_config();
        self.search_gen += 1;
        self.worker.send(WorkerCommand::RefreshView {
            filter: self.filter.clone(),
            sort_order: self.config.sort_order,
            search_query: self.search_query.clone(),
            search_gen: self.search_gen,
            preferred_note_id: self.selected_note.as_ref().map(|n| n.id),
            load_selected_note: false,
        });
    }

    fn schedule_search(controller: &Rc<RefCell<Self>>, query: String) {
        let mut state = controller.borrow_mut();
        state.search_query = query;
        state.search_gen += 1;
        let generation = state.search_gen;

        let ctrl_weak = Rc::downgrade(controller);
        state.search_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(SEARCH_DEBOUNCE_MS),
            move || {
                let Some(ctrl_rc) = ctrl_weak.upgrade() else {
                    return;
                };
                let mut st = ctrl_rc.borrow_mut();
                if st.search_gen != generation {
                    return;
                }
                st.flush_pending_save();
                st.worker.send(WorkerCommand::RefreshView {
                    filter: st.filter.clone(),
                    sort_order: st.config.sort_order,
                    search_query: st.search_query.clone(),
                    search_gen: st.search_gen,
                    preferred_note_id: st.selected_note.as_ref().map(|n| n.id),
                    load_selected_note: true,
                });
            },
        );
    }

    pub(crate) fn create_note(&mut self) {
        self.flush_pending_save();

        let target_folder = match self.filter {
            CollectionFilter::Folder(fid) => Some(fid),
            CollectionFilter::RecentlyDeleted => {
                self.filter = CollectionFilter::AllNotes;
                None
            }
            CollectionFilter::AllNotes
            | CollectionFilter::Pinned
            | CollectionFilter::SmartFolder(_)
            | CollectionFilter::Tag(_) => None,
        };

        if !self.search_query.is_empty() {
            self.search_query.clear();
            if let Some(ui) = self.ui_weak.upgrade() {
                ui.set_search_query(SharedString::new());
            }
        }

        if matches!(
            self.filter,
            CollectionFilter::Pinned | CollectionFilter::SmartFolder(_) | CollectionFilter::Tag(_)
        ) {
            self.filter = CollectionFilter::AllNotes;
        }

        self.search_gen += 1;
        self.sync_sidebar_ui();
        self.worker.send(WorkerCommand::CreateNote {
            folder_id: target_folder,
            filter: self.filter.clone(),
            sort_order: self.config.sort_order,
            search_query: self.search_query.clone(),
            search_gen: self.search_gen,
        });
    }

    pub(crate) fn select_note(&mut self, id: NoteId) {
        if self.selected_note.as_ref().is_some_and(|n| n.id == id) {
            return;
        }
        self.flush_pending_save();
        self.worker.send(WorkerCommand::SelectNote { id });
    }

    pub(crate) fn flush_pending_save(&mut self) {
        self.autosave_timer.stop();
        let Some(pending) = self.pending_save.take() else {
            return;
        };
        self.worker.send(WorkerCommand::SaveNote {
            id: pending.id,
            doc: pending.doc,
            revision: pending.revision,
            filter: self.filter.clone(),
            sort_order: self.config.sort_order,
            search_query: self.search_query.clone(),
            search_gen: self.search_gen,
        });
    }

    fn toggle_pin_selected(&mut self) {
        self.flush_pending_save();
        let Some(ref note) = self.selected_note else {
            return;
        };
        if note.deleted_at.is_some() {
            return;
        }
        let id = note.id;
        let next_pinned = !note.is_pinned;
        self.search_gen += 1;
        self.worker.send(WorkerCommand::TogglePin {
            id,
            pinned: next_pinned,
            filter: self.filter.clone(),
            sort_order: self.config.sort_order,
            search_query: self.search_query.clone(),
            search_gen: self.search_gen,
        });
    }

    fn soft_delete_selected(&mut self) {
        self.flush_pending_save();
        let Some(ref note) = self.selected_note else {
            return;
        };
        if note.deleted_at.is_some() {
            return;
        }
        let id = note.id;
        self.search_gen += 1;
        self.worker.send(WorkerCommand::SoftDeleteNote {
            id,
            filter: self.filter.clone(),
            sort_order: self.config.sort_order,
            search_query: self.search_query.clone(),
            search_gen: self.search_gen,
        });
    }

    fn restore_selected(&mut self) {
        let Some(ref note) = self.selected_note else {
            return;
        };
        if note.deleted_at.is_none() {
            return;
        }
        let id = note.id;
        self.search_gen += 1;
        self.worker.send(WorkerCommand::RestoreNote {
            id,
            filter: self.filter.clone(),
            sort_order: self.config.sort_order,
            search_query: self.search_query.clone(),
            search_gen: self.search_gen,
        });
    }

    fn prompt_permanent_delete_selected(&mut self) {
        let Some(ref note) = self.selected_note else {
            return;
        };
        self.confirm_action = Some(ConfirmAction::PermanentlyDeleteNote { id: note.id });
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_confirm_dialog_title("Delete Note Permanently?".into());
            ui.set_confirm_dialog_message(
                format!(
                    "\"{}\" will be permanently erased and cannot be recovered.",
                    note.title
                )
                .into(),
            );
            ui.set_confirm_dialog_label("Delete Forever".into());
            ui.set_confirm_dialog_open(true);
        }
    }

    pub(crate) fn prompt_empty_trash(&mut self) {
        if self.counts.recently_deleted == 0 {
            return;
        }
        self.confirm_action = Some(ConfirmAction::EmptyRecentlyDeleted);
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_confirm_dialog_title("Empty Recently Deleted?".into());
            ui.set_confirm_dialog_message(
                format!(
                    "All {} notes in Recently Deleted will be permanently erased.",
                    self.counts.recently_deleted
                )
                .into(),
            );
            ui.set_confirm_dialog_label("Empty Trash".into());
            ui.set_confirm_dialog_open(true);
        }
    }

    fn prompt_delete_folder(&mut self, id: FolderId, name: &str) {
        self.confirm_action = Some(ConfirmAction::DeleteFolder { id });
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_confirm_dialog_title(format!("Delete Folder \"{name}\"?").into());
            ui.set_confirm_dialog_message(
                "This folder and any subfolders will be removed. Notes inside will be moved safely to Recently Deleted for 30 days."
                    .into(),
            );
            ui.set_confirm_dialog_label("Delete Folder".into());
            ui.set_confirm_dialog_open(true);
        }
    }

    fn execute_confirm_action(&mut self) {
        let action = self.confirm_action.take();
        self.close_confirm_dialog();
        let Some(action) = action else {
            return;
        };

        self.flush_pending_save();
        self.search_gen += 1;

        match action {
            ConfirmAction::DeleteFolder { id } => {
                self.worker.send(WorkerCommand::DeleteFolder {
                    id,
                    active_filter: self.filter.clone(),
                    sort_order: self.config.sort_order,
                    search_query: self.search_query.clone(),
                    search_gen: self.search_gen,
                });
            }
            ConfirmAction::DeleteSmartFolder { id } => {
                self.worker.send(WorkerCommand::DeleteSmartFolder {
                    id,
                    active_filter: self.filter.clone(),
                    sort_order: self.config.sort_order,
                    search_query: self.search_query.clone(),
                    search_gen: self.search_gen,
                });
            }
            ConfirmAction::PermanentlyDeleteNote { id } => {
                self.worker.send(WorkerCommand::PermanentlyDeleteNote {
                    id,
                    filter: self.filter.clone(),
                    sort_order: self.config.sort_order,
                    search_query: self.search_query.clone(),
                    search_gen: self.search_gen,
                });
            }
            ConfirmAction::EmptyRecentlyDeleted => {
                self.worker.send(WorkerCommand::EmptyRecentlyDeleted {
                    filter: self.filter.clone(),
                    sort_order: self.config.sort_order,
                    search_query: self.search_query.clone(),
                    search_gen: self.search_gen,
                });
            }
        }
    }

    fn close_confirm_dialog(&mut self) {
        self.confirm_action = None;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_confirm_dialog_open(false);
        }
    }

    pub(crate) fn open_new_folder_dialog(&mut self, parent_id: Option<FolderId>) {
        let title = if let Some(pid) = parent_id {
            let parent_name = self
                .folders
                .iter()
                .find(|f| f.folder.id == pid)
                .map_or("Folder", |f| f.folder.name.as_str());
            format!("New Subfolder in {parent_name}")
        } else {
            "New Folder".to_string()
        };

        self.folder_dialog_mode = Some(FolderDialogMode::Create { parent_id });
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_folder_dialog_title(title.into());
            ui.set_folder_dialog_confirm_label("Create".into());
            ui.set_folder_dialog_value(SharedString::new());
            ui.set_folder_dialog_error(SharedString::new());
            ui.set_folder_dialog_open(true);
            ui.invoke_focus_folder_dialog_input();
        }
    }

    fn open_rename_folder_dialog(&mut self, id: FolderId, current_name: String) {
        self.folder_dialog_mode = Some(FolderDialogMode::Rename { id });
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_folder_dialog_title("Rename Folder".into());
            ui.set_folder_dialog_confirm_label("Save".into());
            ui.set_folder_dialog_value(current_name.into());
            ui.set_folder_dialog_error(SharedString::new());
            ui.set_folder_dialog_open(true);
            ui.invoke_focus_folder_dialog_input();
        }
    }

    fn submit_folder_dialog(&mut self, raw_name: &str) {
        let trimmed = raw_name.trim().to_string();
        if trimmed.is_empty() {
            if let Some(ui) = self.ui_weak.upgrade() {
                ui.set_folder_dialog_error("Please enter a folder name.".into());
            }
            return;
        }

        let mode = self.folder_dialog_mode.take();
        self.close_folder_dialog();

        match mode {
            Some(FolderDialogMode::Create { parent_id }) => {
                self.worker.send(WorkerCommand::CreateFolder {
                    name: trimmed,
                    parent_id,
                });
            }
            Some(FolderDialogMode::Rename { id }) => {
                self.worker
                    .send(WorkerCommand::RenameFolder { id, name: trimmed });
            }
            None => {}
        }
    }

    fn close_folder_dialog(&mut self) {
        self.folder_dialog_mode = None;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_folder_dialog_open(false);
            ui.set_folder_dialog_error(SharedString::new());
        }
    }

    fn open_move_note_dialog(&mut self) {
        let Some(ref note) = self.selected_note else {
            return;
        };
        if note.deleted_at.is_some() {
            return;
        }

        let mut rows = Vec::with_capacity(self.folders.len() + 1);
        rows.push(MoveTargetRow {
            id: SharedString::new(),
            name: "All Notes (No Folder)".into(),
            depth: 0,
            is_current: note.folder_id.is_none(),
        });
        for item in &self.folders {
            rows.push(MoveTargetRow {
                id: item.folder.id.to_string().into(),
                name: item.folder.name.clone().into(),
                depth: (item.depth + 1) as i32,
                is_current: note.folder_id == Some(item.folder.id),
            });
        }

        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_move_targets(ModelRc::from(Rc::new(VecModel::from(rows))));
            ui.set_move_dialog_open(true);
        }
    }

    fn move_selected_note(&mut self, folder_id: Option<FolderId>) {
        self.close_move_note_dialog();
        self.flush_pending_save();
        let Some(ref note) = self.selected_note else {
            return;
        };
        if note.folder_id == folder_id {
            return;
        }
        let id = note.id;
        self.search_gen += 1;
        self.worker.send(WorkerCommand::MoveNote {
            id,
            folder_id,
            filter: self.filter.clone(),
            sort_order: self.config.sort_order,
            search_query: self.search_query.clone(),
            search_gen: self.search_gen,
        });
    }

    fn close_move_note_dialog(&self) {
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_move_dialog_open(false);
        }
    }

    fn apply_snapshot(&mut self, snapshot: ViewSnapshot) {
        self.counts = snapshot.counts;
        self.folders = snapshot.folders;
        self.smart_folders = snapshot.smart_folders;
        self.tags = snapshot.tags;
        self.notes = snapshot.notes;
        self.sync_sidebar_ui();
        self.sync_note_list_model();
    }

    pub(crate) fn sync_sidebar_ui(&self) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };

        let (active_nav, collection_title, active_tag_label) = match &self.filter {
            CollectionFilter::AllNotes => ("all", "All Notes".to_string(), String::new()),
            CollectionFilter::Pinned => ("pinned", "Pinned".to_string(), String::new()),
            CollectionFilter::RecentlyDeleted => {
                ("deleted", "Recently Deleted".to_string(), String::new())
            }
            CollectionFilter::Folder(fid) => {
                let name = self
                    .folders
                    .iter()
                    .find(|f| f.folder.id == *fid)
                    .map_or_else(|| "Folder".to_string(), |f| f.folder.name.clone());
                ("folder", name, String::new())
            }
            CollectionFilter::SmartFolder(sfid) => {
                let name = self
                    .smart_folders
                    .iter()
                    .find(|s| s.folder.id == *sfid)
                    .map_or_else(|| "Smart Folder".to_string(), |s| s.folder.name.clone());
                ("smart", name, String::new())
            }
            CollectionFilter::Tag(tag_norm) => {
                let display = self
                    .tags
                    .iter()
                    .find(|t| t.name_norm == *tag_norm)
                    .map_or_else(|| tag_norm.clone(), |t| t.display_name.clone());
                ("tag", format!("#{display}"), display)
            }
        };

        ui.set_active_nav(active_nav.into());
        ui.set_collection_title(collection_title.into());
        ui.set_active_tag_label(active_tag_label.into());
        ui.set_collection_note_count(self.notes.len() as i32);
        ui.set_all_count(self.counts.all_notes as i32);
        ui.set_pinned_count(self.counts.pinned as i32);
        ui.set_deleted_count(self.counts.recently_deleted as i32);

        let folder_rows: Vec<FolderRow> = self
            .folders
            .iter()
            .map(|item| FolderRow {
                id: item.folder.id.to_string().into(),
                name: item.folder.name.clone().into(),
                depth: item.depth as i32,
                note_count: item.note_count as i32,
                selected: self.filter == CollectionFilter::Folder(item.folder.id),
            })
            .collect();

        ui.set_folders(ModelRc::from(Rc::new(VecModel::from(folder_rows))));

        let sf_rows: Vec<SmartFolderRow> = self
            .smart_folders
            .iter()
            .map(|item| SmartFolderRow {
                id: item.folder.id.to_string().into(),
                name: item.folder.name.clone().into(),
                note_count: item.note_count as i32,
                selected: self.filter == CollectionFilter::SmartFolder(item.folder.id),
            })
            .collect();
        ui.set_smart_folders(ModelRc::from(Rc::new(VecModel::from(sf_rows))));

        let chip_lines = pack_tag_chip_lines(&self.tags, &self.filter);
        ui.set_tag_chip_lines(ModelRc::from(Rc::new(VecModel::from(chip_lines))));
    }

    fn sync_note_list_model(&self) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };

        let now = Utc::now();
        let in_deleted = matches!(self.filter, CollectionFilter::RecentlyDeleted);
        let show_folder_badge = matches!(
            self.filter,
            CollectionFilter::AllNotes
                | CollectionFilter::Pinned
                | CollectionFilter::SmartFolder(_)
                | CollectionFilter::Tag(_)
        );
        let selected_id = self.selected_note.as_ref().map(|n| n.id);

        let mut last_section: Option<String> = None;
        let mut rows = Vec::with_capacity(self.notes.len());

        for summary in &self.notes {
            let section = if self.search_query.trim().is_empty() {
                classify_note_group(summary, now, self.config.sort_order, in_deleted)
            } else {
                "Top Hits".to_string()
            };

            let section_header = if last_section.as_deref() == Some(section.as_str()) {
                String::new()
            } else {
                last_section = Some(section.clone());
                section
            };

            let ts_ref = match self.config.sort_order {
                SortOrder::DateCreated => summary.created_at,
                SortOrder::DateEdited | SortOrder::Title => summary.updated_at,
            };

            rows.push(NoteRow {
                id: summary.id.to_string().into(),
                title: summary.title.clone().into(),
                snippet: summary.snippet.clone().into(),
                timestamp: format_note_timestamp(ts_ref, now).into(),
                folder_name: if show_folder_badge {
                    summary.folder_name.clone().unwrap_or_default().into()
                } else {
                    SharedString::new()
                },
                section_header: section_header.into(),
                is_pinned: summary.is_pinned,
                is_locked: summary.is_locked,
                selected: selected_id == Some(summary.id),
            });
        }

        ui.set_collection_note_count(rows.len() as i32);
        ui.set_notes(ModelRc::from(Rc::new(VecModel::from(rows))));
    }

    fn set_selected_note_in_ui(&mut self, note: Option<Note>, focus_canvas: bool) {
        let prev_id = self.selected_note.as_ref().map(|n| n.id);
        let next_id = note.as_ref().map(|n| n.id);
        let switching_note = next_id.is_some() && prev_id != next_id;

        self.selected_note = note;
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };

        if switching_note || self.selected_note.is_none() {
            ui.set_format_popover_open(false);
            ui.set_list_popover_open(false);
            ui.set_blocks_popover_open(false);
            ui.set_table_popover_open(false);
            ui.set_link_popover_open(false);
            ui.set_attachment_menu_open(false);
            ui.set_caption_dialog_open(false);
            ui.set_lightbox_open(false);
            ui.set_lightbox_loading(false);
            ui.set_lightbox_image(Image::default());
            self.active_menu_attachment = None;
            self.active_caption_attachment = None;
            self.lightbox_attachment = None;
            ui.set_over_table_divider(false);
            ui.set_over_interactive(false);
        }

        if let Some(ref note) = self.selected_note {
            let doc = note.document.clone().unwrap_or_default();
            let read_only = note.deleted_at.is_some() || note.is_locked;
            let should_load_attachments = !note.is_locked
                && (note.has_attachments || document_has_attachment_block(&doc));
            let active_note_id = note.id;
            self.editor.load_document(doc, read_only);

            if switching_note {
                ui.set_note_transitioning(true);
                let weak = self.ui_weak.clone();
                self.note_transition_timer.start(
                    TimerMode::SingleShot,
                    Duration::from_millis(18),
                    move || {
                        if let Some(win) = weak.upgrade() {
                            win.set_note_transitioning(false);
                        }
                    },
                );
            }

            if read_only {
                ui.set_find_replace_expanded(false);
            }

            ui.set_has_selected_note(true);
            ui.set_selected_note_pinned(note.is_pinned);
            ui.set_selected_note_deleted(note.deleted_at.is_some());
            ui.set_editor_meta_timestamp(format_editor_meta_timestamp(note).into());
            ui.set_editor_word_count(note.word_count as i32);
            ui.set_editor_char_count(note.char_count as i32);
            ui.set_editor_save_status(if note.deleted_at.is_some() {
                SharedString::new()
            } else {
                "Saved".into()
            });
            self.sync_editor_folder_label();
            self.sync_note_list_model();
            self.sync_formatting_ui();
            self.sync_find_status_ui();
            self.render_canvas(true);

            if should_load_attachments {
                self.request_load_note_attachments(active_note_id);
            }

            if focus_canvas {
                ui.invoke_focus_editor_canvas();
            }
        } else {
            self.caret_blink_timer.stop();
            self.note_transition_timer.stop();
            ui.set_note_transitioning(false);
            ui.set_find_bar_open(false);
            ui.set_find_match_label(SharedString::new());
            let _ = self.editor.clear_find();
            self.editor.load_document(Document::empty(), true);
            ui.set_has_selected_note(false);
            ui.set_selected_note_pinned(false);
            ui.set_selected_note_deleted(false);
            ui.set_editor_meta_timestamp(SharedString::new());
            ui.set_editor_folder_name(SharedString::new());
            ui.set_editor_word_count(0);
            ui.set_editor_char_count(0);
            ui.set_editor_save_status(SharedString::new());
            self.sync_formatting_ui();
            self.sync_note_list_model();
        }
    }

    fn sync_editor_folder_label(&self) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };
        let folder_names: HashMap<FolderId, &str> = self
            .folders
            .iter()
            .map(|f| (f.folder.id, f.folder.name.as_str()))
            .collect();
        let label = self
            .selected_note
            .as_ref()
            .and_then(|n| n.folder_id)
            .and_then(|fid| folder_names.get(&fid).copied())
            .unwrap_or("");
        ui.set_editor_folder_name(label.into());
    }
}

fn formatting_to_slint(
    fmt: &ActiveFormatting,
    table_rows: i32,
    table_cols: i32,
) -> FormattingState {
    let block_style = match fmt.block_style {
        Some(TextStyle::Title) => "title",
        Some(TextStyle::Heading) => "heading",
        Some(TextStyle::Subheading) => "subheading",
        Some(TextStyle::Body) => "body",
        Some(TextStyle::Monospaced) => "monospaced",
        None => "",
    };
    let list_type = match fmt.list_type {
        Some(ListType::Checklist) => "checklist",
        Some(ListType::Bulleted) => "bulleted",
        Some(ListType::Dashed) => "dashed",
        Some(ListType::Numbered) => "numbered",
        None => "",
    };
    let highlight = match fmt.highlight {
        Some(HighlightColor::Yellow) => "yellow",
        Some(HighlightColor::Green) => "green",
        Some(HighlightColor::Blue) => "blue",
        Some(HighlightColor::Pink) => "pink",
        Some(HighlightColor::Purple) => "purple",
        Some(HighlightColor::Orange) => "orange",
        None => "",
    };

    FormattingState {
        block_style: block_style.into(),
        list_type: list_type.into(),
        is_blockquote: fmt.is_blockquote,
        is_code_block: fmt.is_code_block,
        is_table: fmt.is_table,
        table_rows,
        table_cols,
        bold: fmt.marks.contains(MarkFlags::BOLD),
        italic: fmt.marks.contains(MarkFlags::ITALIC),
        underline: fmt.marks.contains(MarkFlags::UNDERLINE),
        strikethrough: fmt.marks.contains(MarkFlags::STRIKETHROUGH),
        code: fmt.marks.contains(MarkFlags::CODE),
        highlight: highlight.into(),
        has_link: fmt.link.is_some(),
        link_url: fmt.link.as_deref().unwrap_or("").into(),
    }
}

fn parse_text_style(raw: &str) -> Option<TextStyle> {
    match raw {
        "title" => Some(TextStyle::Title),
        "heading" => Some(TextStyle::Heading),
        "subheading" => Some(TextStyle::Subheading),
        "body" => Some(TextStyle::Body),
        "monospaced" => Some(TextStyle::Monospaced),
        _ => None,
    }
}

fn parse_mark_flag(raw: &str) -> Option<MarkFlags> {
    match raw {
        "bold" => Some(MarkFlags::BOLD),
        "italic" => Some(MarkFlags::ITALIC),
        "underline" => Some(MarkFlags::UNDERLINE),
        "strikethrough" => Some(MarkFlags::STRIKETHROUGH),
        "code" => Some(MarkFlags::CODE),
        _ => None,
    }
}

fn parse_highlight_color(raw: &str) -> Option<HighlightColor> {
    match raw {
        "yellow" => Some(HighlightColor::Yellow),
        "green" => Some(HighlightColor::Green),
        "blue" => Some(HighlightColor::Blue),
        "pink" => Some(HighlightColor::Pink),
        "purple" => Some(HighlightColor::Purple),
        "orange" => Some(HighlightColor::Orange),
        _ => None,
    }
}

fn parse_list_type(raw: &str) -> Option<ListType> {
    match raw {
        "checklist" => Some(ListType::Checklist),
        "bulleted" => Some(ListType::Bulleted),
        "dashed" => Some(ListType::Dashed),
        "numbered" => Some(ListType::Numbered),
        _ => None,
    }
}

fn translate_slint_key(raw: &str) -> Option<EditorKey> {
    if raw.is_empty() {
        return None;
    }

    let mut chars = raw.chars();
    let first = chars.next()?;
    if chars.next().is_none() {
        if first == char::from(Key::LeftArrow) {
            return Some(EditorKey::Left);
        }
        if first == char::from(Key::RightArrow) {
            return Some(EditorKey::Right);
        }
        if first == char::from(Key::UpArrow) {
            return Some(EditorKey::Up);
        }
        if first == char::from(Key::DownArrow) {
            return Some(EditorKey::Down);
        }
        if first == char::from(Key::Home) {
            return Some(EditorKey::Home);
        }
        if first == char::from(Key::End) {
            return Some(EditorKey::End);
        }
        if first == char::from(Key::PageUp) {
            return Some(EditorKey::PageUp);
        }
        if first == char::from(Key::PageDown) {
            return Some(EditorKey::PageDown);
        }
        if first == char::from(Key::Backspace) {
            return Some(EditorKey::Backspace);
        }
        if first == char::from(Key::Delete) {
            return Some(EditorKey::Delete);
        }
        if first == char::from(Key::Return) || first == '\r' || first == '\n' {
            return Some(EditorKey::Enter);
        }
        if first == char::from(Key::Tab) || first == '\t' {
            return Some(EditorKey::Tab);
        }
        if first == char::from(Key::Escape) {
            return None;
        }
    }

    Some(EditorKey::Text(raw.to_string()))
}

fn format_editor_meta_timestamp(note: &Note) -> String {
    let local_dt = note.updated_at.with_timezone(&Local);
    if note.deleted_at.is_some() {
        local_dt
            .format("Deleted · Last edited %b %-d, %Y at %H:%M")
            .to_string()
    } else {
        local_dt.format("Edited %b %-d, %Y at %H:%M").to_string()
    }
}

pub(crate) fn pack_tag_chip_lines(tags: &[TagInfo], filter: &CollectionFilter) -> Vec<TagChipLine> {
    const MAX_LINE_WIDTH: f32 = 194.0;
    const CHIP_GAP: f32 = 5.0;

    let mut lines: Vec<TagChipLine> = Vec::new();
    let mut current: Vec<TagRow> = Vec::new();
    let mut current_w = 0.0f32;

    for tag in tags {
        let count_digits = tag.note_count.to_string().len();
        let display_chars = tag.display_name.chars().count().min(18);
        let est_w = (36.0 + (display_chars as f32) * 6.6 + (count_digits as f32) * 6.2).min(188.0);
        let needed = if current.is_empty() {
            est_w
        } else {
            current_w + CHIP_GAP + est_w
        };
        if !current.is_empty() && needed > MAX_LINE_WIDTH {
            lines.push(TagChipLine {
                items: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut current)))),
            });
            current_w = 0.0;
        }
        let selected = matches!(filter, CollectionFilter::Tag(norm) if norm == &tag.name_norm);
        current_w = if current.is_empty() {
            est_w
        } else {
            current_w + CHIP_GAP + est_w
        };
        current.push(TagRow {
            name_norm: tag.name_norm.clone().into(),
            display_name: tag.display_name.clone().into(),
            note_count: tag.note_count as i32,
            selected,
        });
    }

    if !current.is_empty() {
        lines.push(TagChipLine {
            items: ModelRc::from(Rc::new(VecModel::from(current))),
        });
    }
    lines
}
