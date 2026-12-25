use std::rc::Rc;

use folio_core::{
    DateField, FolderId, MatchMode, SmartFolderId, SmartFolderRule, SmartFolderRules, TagMatchOp,
};
use slint::{ModelRc, SharedString, VecModel};

use crate::state::{AppController, ConfirmAction};
use crate::worker::WorkerCommand;
use crate::{FolderOptionRow, MainWindow};

impl AppController {
    pub(crate) fn open_new_smart_folder_dialog(&mut self) {
        self.editing_smart_folder_id = None;
        let options = self.build_folder_options();
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_smart_folder_dialog_title("New Smart Folder".into());
            ui.set_smart_folder_dialog_confirm_label("Create".into());
            ui.set_smart_folder_dialog_name(SharedString::new());
            ui.set_smart_folder_dialog_error(SharedString::new());
            ui.set_smart_folder_match_mode(0);
            ui.set_smart_folder_tag_op(0);
            ui.set_smart_folder_tags_text(SharedString::new());
            ui.set_smart_folder_checklist_mode(0);
            ui.set_smart_folder_attachment_mode(0);
            ui.set_smart_folder_pinned_mode(0);
            ui.set_smart_folder_date_mode(0);
            ui.set_smart_folder_date_days_text("7".into());
            ui.set_smart_folder_folder_options(ModelRc::from(Rc::new(VecModel::from(options))));
            ui.set_smart_folder_folder_option_index(0);
            ui.set_smart_folder_include_subfolders(true);
            ui.set_smart_folder_search_text(SharedString::new());
            ui.set_smart_folder_dialog_open(true);
            ui.invoke_focus_smart_folder_dialog_input();
        }
        self.request_smart_folder_preview();
    }

    pub(crate) fn open_edit_smart_folder_dialog(&mut self, id: SmartFolderId) {
        let Some(existing) = self
            .smart_folders
            .iter()
            .find(|s| s.folder.id == id)
            .map(|s| s.folder.clone())
        else {
            return;
        };
        self.editing_smart_folder_id = Some(id);
        let options = self.build_folder_options();

        let mut tag_op = 0;
        let mut tags_text = String::new();
        let mut checklist_mode = 0;
        let mut attachment_mode = 0;
        let mut pinned_mode = 0;
        let mut date_mode = 0;
        let mut date_days_text = "7".to_string();
        let mut folder_option_index = 0i32;
        let mut include_subfolders = true;
        let mut search_text = String::new();

        for rule in &existing.rules.rules {
            match rule {
                SmartFolderRule::Tags { op, tags } => {
                    tag_op = match op {
                        TagMatchOp::Any => 1,
                        TagMatchOp::All => 2,
                        TagMatchOp::None => 3,
                    };
                    tags_text = tags.join(", ");
                }
                SmartFolderRule::HasChecklist { value } => {
                    checklist_mode = if *value { 1 } else { 2 };
                }
                SmartFolderRule::HasAttachments { value } => {
                    attachment_mode = if *value { 1 } else { 2 };
                }
                SmartFolderRule::IsPinned { value } => {
                    pinned_mode = if *value { 1 } else { 2 };
                }
                SmartFolderRule::WithinDays { field, days } => {
                    date_mode = match field {
                        DateField::Edited => 1,
                        DateField::Created => 2,
                    };
                    date_days_text = days.to_string();
                }
                SmartFolderRule::FolderScope {
                    folder_id,
                    include_subfolders: inc,
                } => {
                    if let Some(pos) = self.folders.iter().position(|f| f.folder.id == *folder_id) {
                        folder_option_index = (pos + 1) as i32;
                        include_subfolders = *inc;
                    }
                }
                SmartFolderRule::SearchText { query } => {
                    search_text.clone_from(query);
                }
            }
        }

        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_smart_folder_dialog_title("Edit Smart Folder".into());
            ui.set_smart_folder_dialog_confirm_label("Save".into());
            ui.set_smart_folder_dialog_name(existing.name.into());
            ui.set_smart_folder_dialog_error(SharedString::new());
            ui.set_smart_folder_match_mode(match existing.rules.match_mode {
                MatchMode::All => 0,
                MatchMode::Any => 1,
            });
            ui.set_smart_folder_tag_op(tag_op);
            ui.set_smart_folder_tags_text(tags_text.into());
            ui.set_smart_folder_checklist_mode(checklist_mode);
            ui.set_smart_folder_attachment_mode(attachment_mode);
            ui.set_smart_folder_pinned_mode(pinned_mode);
            ui.set_smart_folder_date_mode(date_mode);
            ui.set_smart_folder_date_days_text(date_days_text.into());
            ui.set_smart_folder_folder_options(ModelRc::from(Rc::new(VecModel::from(options))));
            ui.set_smart_folder_folder_option_index(folder_option_index);
            ui.set_smart_folder_include_subfolders(include_subfolders);
            ui.set_smart_folder_search_text(search_text.into());
            ui.set_smart_folder_dialog_open(true);
            ui.invoke_focus_smart_folder_dialog_input();
        }
        self.request_smart_folder_preview();
    }

    pub(crate) fn close_smart_folder_dialog(&mut self) {
        self.editing_smart_folder_id = None;
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_smart_folder_dialog_open(false);
            ui.set_smart_folder_dialog_error(SharedString::new());
            if self.selected_note.is_some() {
                ui.invoke_focus_editor_canvas();
            }
        }
    }

    pub(crate) fn request_smart_folder_preview(&mut self) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };
        let rules = self.build_rules_from_dialog(&ui);
        self.smart_folder_preview_gen += 1;
        let preview_gen = self.smart_folder_preview_gen;
        self.worker.send(WorkerCommand::PreviewSmartFolderCount {
            rules,
            preview_gen,
        });
    }

    pub(crate) fn on_smart_folder_preview_count(&self, count: usize, preview_gen: u64) {
        if preview_gen < self.smart_folder_preview_gen {
            return;
        }
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_smart_folder_preview_count(count as i32);
        }
    }

    pub(crate) fn submit_smart_folder_dialog(&mut self) {
        let Some(ui) = self.ui_weak.upgrade() else {
            return;
        };
        let name = ui.get_smart_folder_dialog_name().trim().to_string();
        if name.is_empty() {
            ui.set_smart_folder_dialog_error("Please enter a Smart Folder name.".into());
            return;
        }
        let rules = self.build_rules_from_dialog(&ui);
        let editing_id = self.editing_smart_folder_id.take();
        self.close_smart_folder_dialog();

        self.flush_pending_save();
        self.search_gen += 1;

        if let Some(id) = editing_id {
            self.worker.send(WorkerCommand::UpdateSmartFolder {
                id,
                name,
                rules,
                sort_order: self.config.sort_order,
                search_query: self.search_query.clone(),
                search_gen: self.search_gen,
            });
        } else {
            self.worker.send(WorkerCommand::CreateSmartFolder {
                name,
                rules,
                sort_order: self.config.sort_order,
                search_query: self.search_query.clone(),
                search_gen: self.search_gen,
            });
        }
    }

    pub(crate) fn prompt_delete_smart_folder(&mut self, id: SmartFolderId, name: &str) {
        self.confirm_action = Some(ConfirmAction::DeleteSmartFolder { id });
        if let Some(ui) = self.ui_weak.upgrade() {
            ui.set_confirm_dialog_title(format!("Delete Smart Folder \"{name}\"?").into());
            ui.set_confirm_dialog_message(
                "Only the Smart Folder rule will be removed. None of your notes will be deleted."
                    .into(),
            );
            ui.set_confirm_dialog_label("Delete".into());
            ui.set_confirm_dialog_open(true);
        }
    }

    fn build_folder_options(&self) -> Vec<FolderOptionRow> {
        let mut opts = Vec::with_capacity(self.folders.len() + 1);
        opts.push(FolderOptionRow {
            id: SharedString::new(),
            name: "Any Folder".into(),
        });
        for item in &self.folders {
            let prefix = "  ".repeat(item.depth);
            opts.push(FolderOptionRow {
                id: item.folder.id.to_string().into(),
                name: format!("{prefix}{}", item.folder.name).into(),
            });
        }
        opts
    }

    fn build_rules_from_dialog(&self, ui: &MainWindow) -> SmartFolderRules {
        let match_mode = if ui.get_smart_folder_match_mode() == 1 {
            MatchMode::Any
        } else {
            MatchMode::All
        };
        let mut rules = Vec::new();

        let tag_op = ui.get_smart_folder_tag_op();
        if tag_op != 0 {
            let op = match tag_op {
                2 => TagMatchOp::All,
                3 => TagMatchOp::None,
                _ => TagMatchOp::Any,
            };
            let tags: Vec<String> = ui
                .get_smart_folder_tags_text()
                .split(|c: char| c == ',' || c.is_whitespace())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            if !tags.is_empty() {
                rules.push(SmartFolderRule::Tags { op, tags });
            }
        }

        match ui.get_smart_folder_checklist_mode() {
            1 => rules.push(SmartFolderRule::HasChecklist { value: true }),
            2 => rules.push(SmartFolderRule::HasChecklist { value: false }),
            _ => {}
        }

        match ui.get_smart_folder_attachment_mode() {
            1 => rules.push(SmartFolderRule::HasAttachments { value: true }),
            2 => rules.push(SmartFolderRule::HasAttachments { value: false }),
            _ => {}
        }

        match ui.get_smart_folder_pinned_mode() {
            1 => rules.push(SmartFolderRule::IsPinned { value: true }),
            2 => rules.push(SmartFolderRule::IsPinned { value: false }),
            _ => {}
        }

        let date_mode = ui.get_smart_folder_date_mode();
        if date_mode != 0 {
            let field = if date_mode == 2 {
                DateField::Created
            } else {
                DateField::Edited
            };
            let days = ui
                .get_smart_folder_date_days_text()
                .trim()
                .parse::<u32>()
                .unwrap_or(7)
                .clamp(1, 36500);
            rules.push(SmartFolderRule::WithinDays { field, days });
        }

        let folder_idx = ui.get_smart_folder_folder_option_index();
        if folder_idx > 0
            && let Some(item) = self.folders.get((folder_idx - 1) as usize)
        {
            let folder_id: FolderId = item.folder.id;
            rules.push(SmartFolderRule::FolderScope {
                folder_id,
                include_subfolders: ui.get_smart_folder_include_subfolders(),
            });
        }

        let query = ui.get_smart_folder_search_text().trim().to_string();
        if !query.is_empty() {
            rules.push(SmartFolderRule::SearchText { query });
        }

        SmartFolderRules::new(match_mode, rules)
    }
}
