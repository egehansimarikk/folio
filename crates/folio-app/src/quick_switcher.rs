use std::rc::Rc;
use std::str::FromStr;

use folio_core::{
    CollectionFilter, FolderId, FolderTreeItem, NoteId, NoteSummary, QuickActionId,
    QuickSwitcherItem, QuickSwitcherKind, SmartFolderId, SmartFolderSummary, TagInfo,
    rank_quick_switcher_items,
};
use slint::{ModelRc, SharedString, VecModel};

use crate::QuickSwitcherRow;
use crate::state::AppController;
use crate::worker::WorkerCommand;

const QUICK_SWITCHER_LIMIT: usize = 24;

#[derive(Default)]
pub(crate) struct QuickSwitcherState {
    pub(crate) all_notes: Vec<NoteSummary>,
    pub(crate) all_folders: Vec<FolderTreeItem>,
    pub(crate) all_smart_folders: Vec<SmartFolderSummary>,
    pub(crate) all_tags: Vec<TagInfo>,
    pub(crate) results: Vec<QuickSwitcherItem>,
    pub(crate) selected_index: usize,
    pub(crate) query: String,
    pub(crate) open: bool,
}

impl AppController {
    pub(crate) fn open_quick_switcher(&mut self) {
        self.close_attachment_menu();
        if self.quick_switcher.all_notes.is_empty() && !self.notes.is_empty() {
            self.quick_switcher.all_notes.clone_from(&self.notes);
        }
        self.quick_switcher.all_folders.clone_from(&self.folders);
        self.quick_switcher
            .all_smart_folders
            .clone_from(&self.smart_folders);
        self.quick_switcher.all_tags.clone_from(&self.tags);
        self.quick_switcher.query.clear();
        self.quick_switcher.selected_index = 0;
        self.quick_switcher.open = true;

        self.refresh_quick_switcher_results();
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_format_popover_open(false);
            ui.set_list_popover_open(false);
            ui.set_blocks_popover_open(false);
            ui.set_table_popover_open(false);
            ui.set_sort_menu_open(false);
            ui.set_quick_switcher_query(SharedString::new());
            ui.set_quick_switcher_open(true);
            ui.invoke_focus_quick_switcher_input();
        }
        self.worker.send(WorkerCommand::LoadQuickSwitcherIndex);
    }

    pub(crate) fn on_quick_switcher_index_loaded(
        &mut self,
        notes: Vec<NoteSummary>,
        folders: Vec<FolderTreeItem>,
        smart_folders: Vec<SmartFolderSummary>,
        tags: Vec<TagInfo>,
    ) {
        self.quick_switcher.all_notes = notes;
        self.quick_switcher.all_folders = folders;
        self.quick_switcher.all_smart_folders = smart_folders;
        self.quick_switcher.all_tags = tags;
        if self.quick_switcher.open {
            self.refresh_quick_switcher_results();
        }
    }

    pub(crate) fn on_quick_switcher_query_changed(&mut self, query: String) {
        self.quick_switcher.query = query;
        self.quick_switcher.selected_index = 0;
        self.refresh_quick_switcher_results();
    }

    pub(crate) fn on_quick_switcher_move_selection(&mut self, delta: i32) {
        let len = self.quick_switcher.results.len();
        if len == 0 {
            return;
        }
        let cur = self.quick_switcher.selected_index as isize;
        let next = (cur + delta as isize).rem_euclid(len as isize) as usize;
        self.quick_switcher.selected_index = next;
        self.sync_quick_switcher_rows();
    }

    pub(crate) fn close_quick_switcher(&mut self) {
        self.quick_switcher.open = false;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_quick_switcher_open(false);
            if self.selected_note.is_some() {
                ui.invoke_focus_editor_canvas();
            }
        }
    }

    pub(crate) fn activate_quick_switcher_selected(&mut self) {
        let idx = self.quick_switcher.selected_index;
        self.activate_quick_switcher_index(idx);
    }

    pub(crate) fn activate_quick_switcher_index(&mut self, idx: usize) {
        let Some(item) = self.quick_switcher.results.get(idx).cloned() else {
            self.close_quick_switcher();
            return;
        };
        self.quick_switcher.open = false;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_quick_switcher_open(false);
        }

        match item.kind {
            QuickSwitcherKind::Note => {
                if let Ok(nid) = NoteId::from_str(&item.id) {
                    if self.notes.iter().any(|n| n.id == nid) {
                        self.select_note(nid);
                    } else {
                        self.flush_pending_save();
                        self.filter = CollectionFilter::AllNotes;
                        if !self.search_query.is_empty() {
                            self.search_query.clear();
                            if let Some(ui) = self.ui_weak.upgrade() {
                                ui.set_search_query(SharedString::new());
                            }
                        }
                        self.search_gen += 1;
                        self.sync_sidebar_ui();
                        self.worker.send(WorkerCommand::RefreshView {
                            filter: CollectionFilter::AllNotes,
                            sort_order: self.config.sort_order,
                            search_query: String::new(),
                            search_gen: self.search_gen,
                            preferred_note_id: Some(nid),
                            load_selected_note: true,
                        });
                    }
                }
            }
            QuickSwitcherKind::Folder => {
                if let Ok(fid) = FolderId::from_str(&item.id) {
                    self.set_filter(CollectionFilter::Folder(fid));
                }
            }
            QuickSwitcherKind::SmartFolder => {
                if let Ok(sfid) = SmartFolderId::from_str(&item.id) {
                    self.set_filter(CollectionFilter::SmartFolder(sfid));
                }
            }
            QuickSwitcherKind::Tag => {
                self.set_filter(CollectionFilter::Tag(item.id));
            }
            QuickSwitcherKind::Action => match QuickActionId::from_item_id(&item.id) {
                Some(QuickActionId::NewNote) => self.create_note(),
                Some(QuickActionId::NewFolder) => self.open_new_folder_dialog(None),
                Some(QuickActionId::NewSmartFolder) => self.open_new_smart_folder_dialog(),
                Some(QuickActionId::ToggleTheme) => self.toggle_theme(),
                Some(QuickActionId::ToggleSidebar) => self.toggle_sidebar(),
                Some(QuickActionId::EmptyTrash) => {
                    if self.counts.recently_deleted == 0 {
                        self.set_toast_message_direct("Recently Deleted is already empty.");
                    } else {
                        self.prompt_empty_trash();
                    }
                }
                None => {}
            },
        }
    }

    fn refresh_quick_switcher_results(&mut self) {
        let mut corpus = Vec::new();

        for n in &self.quick_switcher.all_notes {
            corpus.push(QuickSwitcherItem {
                id: n.id.to_string(),
                kind: QuickSwitcherKind::Note,
                title: n.title.clone(),
                subtitle: n.snippet.clone(),
                badge: n.folder_name.clone().unwrap_or_default(),
                search_extra: String::new(),
            });
        }
        for sf in &self.quick_switcher.all_smart_folders {
            let count_label = if sf.note_count == 1 {
                "1 note".to_string()
            } else {
                format!("{} notes", sf.note_count)
            };
            corpus.push(QuickSwitcherItem {
                id: sf.folder.id.to_string(),
                kind: QuickSwitcherKind::SmartFolder,
                title: sf.folder.name.clone(),
                subtitle: count_label,
                badge: "Smart".to_string(),
                search_extra: "smart folder".to_string(),
            });
        }
        for f in &self.quick_switcher.all_folders {
            let count_label = if f.note_count == 1 {
                "1 note".to_string()
            } else {
                format!("{} notes", f.note_count)
            };
            corpus.push(QuickSwitcherItem {
                id: f.folder.id.to_string(),
                kind: QuickSwitcherKind::Folder,
                title: f.folder.name.clone(),
                subtitle: count_label,
                badge: "Folder".to_string(),
                search_extra: "folder".to_string(),
            });
        }
        for t in &self.quick_switcher.all_tags {
            let count_label = if t.note_count == 1 {
                "1 note".to_string()
            } else {
                format!("{} notes", t.note_count)
            };
            corpus.push(QuickSwitcherItem {
                id: t.name_norm.clone(),
                kind: QuickSwitcherKind::Tag,
                title: format!("#{}", t.display_name),
                subtitle: count_label,
                badge: "Tag".to_string(),
                search_extra: t.name_norm.clone(),
            });
        }
        for action in QuickActionId::all() {
            corpus.push(QuickSwitcherItem {
                id: action.id().to_string(),
                kind: QuickSwitcherKind::Action,
                title: action.title().to_string(),
                subtitle: action.subtitle().to_string(),
                badge: "Action".to_string(),
                search_extra: "command action".to_string(),
            });
        }

        let ranked =
            rank_quick_switcher_items(&self.quick_switcher.query, &corpus, QUICK_SWITCHER_LIMIT);
        self.quick_switcher.results = ranked.into_iter().cloned().collect();
        if self.quick_switcher.selected_index >= self.quick_switcher.results.len() {
            self.quick_switcher.selected_index = 0;
        }
        self.sync_quick_switcher_rows();
    }

    fn sync_quick_switcher_rows(&self) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };
        let rows: Vec<QuickSwitcherRow> = self
            .quick_switcher
            .results
            .iter()
            .enumerate()
            .map(|(idx, item)| QuickSwitcherRow {
                id: item.id.clone().into(),
                kind: item.kind.as_str().into(),
                title: item.title.clone().into(),
                subtitle: item.subtitle.clone().into(),
                badge: item.badge.clone().into(),
                selected: idx == self.quick_switcher.selected_index,
            })
            .collect();
        ui.set_quick_switcher_items(ModelRc::from(Rc::new(VecModel::from(rows))));
    }
}
