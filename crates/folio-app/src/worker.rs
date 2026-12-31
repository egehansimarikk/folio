use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Sender, unbounded};
use folio_core::{
    AppConfig, AttachmentId, CollectionFilter, Document, FolderId, FolderTreeItem, Note, NoteId,
    NoteSummary, SidebarCounts, SmartFolderId, SmartFolderRules, SmartFolderSummary, SortOrder,
    TagInfo, is_image_mime,
};
use folio_storage::{
    NoteRepository, StorageError, StoragePaths, encode_rgba_to_png, load_config, save_config,
};
use tracing::{error, info};

use crate::updater::{UpdateInfo, check_for_updates};

#[derive(Debug, Clone)]
pub struct AttachmentPreviewPayload {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct LoadedAttachment {
    pub id: AttachmentId,
    pub filename: String,
    pub mime_type: String,
    pub byte_size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_image: bool,
    pub preview: Option<AttachmentPreviewPayload>,
}

#[derive(Debug)]
pub enum WorkerCommand {
    Bootstrap,
    RefreshView {
        filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
        preferred_note_id: Option<NoteId>,
        load_selected_note: bool,
    },
    SelectNote {
        id: NoteId,
    },
    CreateNote {
        folder_id: Option<FolderId>,
        filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    SaveNote {
        id: NoteId,
        doc: Document,
        revision: u64,
        filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    TogglePin {
        id: NoteId,
        pinned: bool,
        filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    MoveNote {
        id: NoteId,
        folder_id: Option<FolderId>,
        filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    SoftDeleteNote {
        id: NoteId,
        filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    RestoreNote {
        id: NoteId,
        filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    PermanentlyDeleteNote {
        id: NoteId,
        filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    EmptyRecentlyDeleted {
        filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    CreateFolder {
        name: String,
        parent_id: Option<FolderId>,
    },
    RenameFolder {
        id: FolderId,
        name: String,
    },
    DeleteFolder {
        id: FolderId,
        active_filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    CreateSmartFolder {
        name: String,
        rules: SmartFolderRules,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    UpdateSmartFolder {
        id: SmartFolderId,
        name: String,
        rules: SmartFolderRules,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    DeleteSmartFolder {
        id: SmartFolderId,
        active_filter: CollectionFilter,
        sort_order: SortOrder,
        search_query: String,
        search_gen: u64,
    },
    PreviewSmartFolderCount {
        rules: SmartFolderRules,
        preview_gen: u64,
    },
    LoadQuickSwitcherIndex,
    ImportAttachmentFiles {
        note_id: NoteId,
        paths: Vec<PathBuf>,
    },
    ImportClipboardImage {
        note_id: NoteId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    LoadNoteAttachments {
        note_id: NoteId,
    },
    LoadLightboxImage {
        attachment_id: AttachmentId,
    },
    OpenAttachmentExternal {
        attachment_id: AttachmentId,
    },
    SaveAttachmentCopy {
        attachment_id: AttachmentId,
        dest_path: PathBuf,
    },
    SaveConfig(AppConfig),
    CheckForUpdates {
        force: bool,
    },
    ShutdownFlush {
        pending_save: Option<(NoteId, Document)>,
        ack: Sender<()>,
    },
}

#[derive(Debug)]
pub struct ViewSnapshot {
    pub counts: SidebarCounts,
    pub folders: Vec<FolderTreeItem>,
    pub smart_folders: Vec<SmartFolderSummary>,
    pub tags: Vec<TagInfo>,
    pub notes: Vec<NoteSummary>,
    pub search_gen: u64,
}

#[derive(Debug)]
pub enum SelectionUpdate {
    Unchanged,
    Set(Option<Note>),
}

#[derive(Debug)]
pub enum WorkerEvent {
    Bootstrapped {
        config: AppConfig,
        snapshot: ViewSnapshot,
        selected_note: Option<Note>,
    },
    ViewRefreshed {
        snapshot: ViewSnapshot,
        selection: SelectionUpdate,
    },
    NoteLoaded {
        note: Option<Note>,
    },
    NoteCreated {
        note: Note,
        snapshot: ViewSnapshot,
    },
    NoteSaved {
        note: Note,
        revision: u64,
        snapshot: ViewSnapshot,
    },
    FoldersUpdated {
        folders: Vec<FolderTreeItem>,
        counts: SidebarCounts,
    },
    FolderDeleted {
        deleted_id: FolderId,
        snapshot: ViewSnapshot,
        selected_note: Option<Note>,
    },
    SmartFolderSaved {
        id: SmartFolderId,
        snapshot: ViewSnapshot,
        selected_note: Option<Note>,
    },
    SmartFolderDeleted {
        deleted_id: SmartFolderId,
        snapshot: ViewSnapshot,
        selected_note: Option<Note>,
    },
    SmartFolderPreviewCount {
        count: usize,
        preview_gen: u64,
    },
    QuickSwitcherIndexLoaded {
        notes: Vec<NoteSummary>,
        folders: Vec<FolderTreeItem>,
        smart_folders: Vec<SmartFolderSummary>,
        tags: Vec<TagInfo>,
    },
    NoteAttachmentsLoaded {
        note_id: NoteId,
        items: Vec<LoadedAttachment>,
    },
    AttachmentsImported {
        note_id: NoteId,
        items: Vec<LoadedAttachment>,
    },
    LightboxImageLoaded {
        attachment_id: AttachmentId,
        filename: String,
        byte_size: u64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    AttachmentOpenReady {
        path: PathBuf,
    },
    AttachmentSaved {
        filename: String,
    },
    UpdateAvailable(UpdateInfo),
    Error {
        message: String,
    },
}

pub struct StorageWorker {
    tx: Sender<WorkerCommand>,
    handle: Option<JoinHandle<()>>,
}

impl StorageWorker {
    pub fn spawn<F>(paths: StoragePaths, on_event: F) -> Result<Self, StorageError>
    where
        F: Fn(WorkerEvent) + Send + Sync + 'static,
    {
        let on_event = Arc::new(on_event);
        let (tx, rx) = unbounded::<WorkerCommand>();
        let handle = thread::Builder::new()
            .name("folio-storage-worker".to_string())
            .spawn(move || {
                let mut repo = match NoteRepository::open(paths.clone()) {
                    Ok(repo) => repo,
                    Err(err) => {
                        error!("failed to open storage repository: {err}");
                        on_event(WorkerEvent::Error {
                            message: format!("Failed to open local storage: {err}"),
                        });
                        return;
                    }
                };

                while let Ok(cmd) = rx.recv() {
                    if let WorkerCommand::ShutdownFlush { pending_save, ack } = cmd {
                        if let Some((note_id, doc)) = pending_save
                            && let Err(err) = repo.save_note_document(note_id, &doc)
                        {
                            error!("failed to flush note {note_id} on shutdown: {err}");
                        }
                        let _ = ack.send(());
                        break;
                    }

                    if let WorkerCommand::CheckForUpdates { force } = cmd {
                        let emit = Arc::clone(&on_event);
                        let _ = thread::Builder::new()
                            .name("folio-update-check".to_string())
                            .spawn(move || {
                                if let Some(info) = check_for_updates(force) {
                                    emit(WorkerEvent::UpdateAvailable(info));
                                }
                            });
                        continue;
                    }

                    if let Err(err) = handle_command(&mut repo, &paths, cmd, on_event.as_ref()) {
                        error!("storage worker command failed: {err}");
                        on_event(WorkerEvent::Error {
                            message: err.to_string(),
                        });
                    }
                }
                info!("folio storage worker exited cleanly");
            })?;

        Ok(Self {
            tx,
            handle: Some(handle),
        })
    }

    pub fn sender(&self) -> Sender<WorkerCommand> {
        self.tx.clone()
    }

    pub fn send(&self, cmd: WorkerCommand) {
        if let Err(err) = self.tx.send(cmd) {
            error!("failed to enqueue worker command: {err}");
        }
    }

    pub fn shutdown_and_flush(&mut self, pending_save: Option<(NoteId, Document)>) {
        let (ack_tx, ack_rx) = unbounded();
        let _ = self.tx.send(WorkerCommand::ShutdownFlush {
            pending_save,
            ack: ack_tx,
        });
        let _ = ack_rx.recv_timeout(std::time::Duration::from_secs(3));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_command<F>(
    repo: &mut NoteRepository,
    paths: &StoragePaths,
    cmd: WorkerCommand,
    on_event: &F,
) -> Result<(), StorageError>
where
    F: Fn(WorkerEvent),
{
    match cmd {
        WorkerCommand::Bootstrap => {
            let config = load_config(&paths.config_path).unwrap_or_default();
            seed_welcome_note_if_brand_new(repo)?;
            let snapshot =
                build_snapshot(repo, &CollectionFilter::AllNotes, config.sort_order, "", 0)?;
            let selected_note = match snapshot.notes.first() {
                Some(first) => repo.get_note(first.id)?,
                None => None,
            };
            on_event(WorkerEvent::Bootstrapped {
                config,
                snapshot,
                selected_note,
            });
        }
        WorkerCommand::RefreshView {
            filter,
            sort_order,
            search_query,
            search_gen,
            preferred_note_id,
            load_selected_note,
        } => {
            let snapshot = build_snapshot(repo, &filter, sort_order, &search_query, search_gen)?;
            let selection = if load_selected_note {
                let target_id = preferred_note_id
                    .filter(|pid| snapshot.notes.iter().any(|n| n.id == *pid))
                    .or_else(|| snapshot.notes.first().map(|n| n.id));
                let loaded = match target_id {
                    Some(id) => repo.get_note(id)?,
                    None => None,
                };
                SelectionUpdate::Set(loaded)
            } else {
                SelectionUpdate::Unchanged
            };
            on_event(WorkerEvent::ViewRefreshed {
                snapshot,
                selection,
            });
        }
        WorkerCommand::SelectNote { id } => {
            let note = repo.get_note(id)?;
            on_event(WorkerEvent::NoteLoaded { note });
        }
        WorkerCommand::CreateNote {
            folder_id,
            filter,
            sort_order,
            search_query,
            search_gen,
        } => {
            let note = repo.create_note(folder_id, Some(Document::empty()))?;
            let snapshot = build_snapshot(repo, &filter, sort_order, &search_query, search_gen)?;
            on_event(WorkerEvent::NoteCreated { note, snapshot });
        }
        WorkerCommand::SaveNote {
            id,
            doc,
            revision,
            filter,
            sort_order,
            search_query,
            search_gen,
        } => {
            let saved = repo.save_note_document(id, &doc)?;
            let snapshot = build_snapshot(repo, &filter, sort_order, &search_query, search_gen)?;
            on_event(WorkerEvent::NoteSaved {
                note: saved,
                revision,
                snapshot,
            });
        }
        WorkerCommand::TogglePin {
            id,
            pinned,
            filter,
            sort_order,
            search_query,
            search_gen,
        } => {
            repo.set_note_pinned(id, pinned)?;
            let snapshot = build_snapshot(repo, &filter, sort_order, &search_query, search_gen)?;
            let next_note = resolve_selected_after_mutation(repo, &snapshot.notes, Some(id))?;
            on_event(WorkerEvent::ViewRefreshed {
                snapshot,
                selection: SelectionUpdate::Set(next_note),
            });
        }
        WorkerCommand::MoveNote {
            id,
            folder_id,
            filter,
            sort_order,
            search_query,
            search_gen,
        } => {
            repo.move_note_to_folder(id, folder_id)?;
            let snapshot = build_snapshot(repo, &filter, sort_order, &search_query, search_gen)?;
            let next_note = resolve_selected_after_mutation(repo, &snapshot.notes, Some(id))?;
            on_event(WorkerEvent::ViewRefreshed {
                snapshot,
                selection: SelectionUpdate::Set(next_note),
            });
        }
        WorkerCommand::SoftDeleteNote {
            id,
            filter,
            sort_order,
            search_query,
            search_gen,
        } => {
            repo.soft_delete_note(id)?;
            let snapshot = build_snapshot(repo, &filter, sort_order, &search_query, search_gen)?;
            let next_note = resolve_selected_after_mutation(repo, &snapshot.notes, None)?;
            on_event(WorkerEvent::ViewRefreshed {
                snapshot,
                selection: SelectionUpdate::Set(next_note),
            });
        }
        WorkerCommand::RestoreNote {
            id,
            filter,
            sort_order,
            search_query,
            search_gen,
        } => {
            repo.restore_note(id)?;
            let snapshot = build_snapshot(repo, &filter, sort_order, &search_query, search_gen)?;
            let next_note = resolve_selected_after_mutation(repo, &snapshot.notes, None)?;
            on_event(WorkerEvent::ViewRefreshed {
                snapshot,
                selection: SelectionUpdate::Set(next_note),
            });
        }
        WorkerCommand::PermanentlyDeleteNote {
            id,
            filter,
            sort_order,
            search_query,
            search_gen,
        } => {
            repo.permanently_delete_note(id)?;
            let snapshot = build_snapshot(repo, &filter, sort_order, &search_query, search_gen)?;
            let next_note = resolve_selected_after_mutation(repo, &snapshot.notes, None)?;
            on_event(WorkerEvent::ViewRefreshed {
                snapshot,
                selection: SelectionUpdate::Set(next_note),
            });
        }
        WorkerCommand::EmptyRecentlyDeleted {
            filter,
            sort_order,
            search_query,
            search_gen,
        } => {
            let _ = repo.empty_recently_deleted()?;
            let snapshot = build_snapshot(repo, &filter, sort_order, &search_query, search_gen)?;
            let next_note = resolve_selected_after_mutation(repo, &snapshot.notes, None)?;
            on_event(WorkerEvent::ViewRefreshed {
                snapshot,
                selection: SelectionUpdate::Set(next_note),
            });
        }
        WorkerCommand::CreateFolder { name, parent_id } => {
            let _ = repo.create_folder(&name, parent_id)?;
            let folders = repo.list_folder_tree()?;
            let counts = repo.sidebar_counts()?;
            on_event(WorkerEvent::FoldersUpdated { folders, counts });
        }
        WorkerCommand::RenameFolder { id, name } => {
            let _ = repo.rename_folder(id, &name)?;
            let folders = repo.list_folder_tree()?;
            let counts = repo.sidebar_counts()?;
            on_event(WorkerEvent::FoldersUpdated { folders, counts });
        }
        WorkerCommand::DeleteFolder {
            id,
            active_filter,
            sort_order,
            search_query,
            search_gen,
        } => {
            let _ = repo.delete_folder(id)?;
            let effective_filter = match active_filter {
                CollectionFilter::Folder(fid) if fid == id => CollectionFilter::AllNotes,
                other => other,
            };
            let snapshot =
                build_snapshot(repo, &effective_filter, sort_order, &search_query, search_gen)?;
            let selected_note = resolve_selected_after_mutation(repo, &snapshot.notes, None)?;
            on_event(WorkerEvent::FolderDeleted {
                deleted_id: id,
                snapshot,
                selected_note,
            });
        }
        WorkerCommand::CreateSmartFolder {
            name,
            rules,
            sort_order,
            search_query,
            search_gen,
        } => {
            let created = repo.create_smart_folder(&name, &rules)?;
            let next_filter = CollectionFilter::SmartFolder(created.id);
            let snapshot =
                build_snapshot(repo, &next_filter, sort_order, &search_query, search_gen)?;
            let selected_note = resolve_selected_after_mutation(repo, &snapshot.notes, None)?;
            on_event(WorkerEvent::SmartFolderSaved {
                id: created.id,
                snapshot,
                selected_note,
            });
        }
        WorkerCommand::UpdateSmartFolder {
            id,
            name,
            rules,
            sort_order,
            search_query,
            search_gen,
        } => {
            let updated = repo.update_smart_folder(id, &name, &rules)?;
            let next_filter = CollectionFilter::SmartFolder(updated.id);
            let snapshot =
                build_snapshot(repo, &next_filter, sort_order, &search_query, search_gen)?;
            let selected_note = resolve_selected_after_mutation(repo, &snapshot.notes, None)?;
            on_event(WorkerEvent::SmartFolderSaved {
                id: updated.id,
                snapshot,
                selected_note,
            });
        }
        WorkerCommand::DeleteSmartFolder {
            id,
            active_filter,
            sort_order,
            search_query,
            search_gen,
        } => {
            repo.delete_smart_folder(id)?;
            let effective_filter = match active_filter {
                CollectionFilter::SmartFolder(sfid) if sfid == id => CollectionFilter::AllNotes,
                other => other,
            };
            let snapshot =
                build_snapshot(repo, &effective_filter, sort_order, &search_query, search_gen)?;
            let selected_note = resolve_selected_after_mutation(repo, &snapshot.notes, None)?;
            on_event(WorkerEvent::SmartFolderDeleted {
                deleted_id: id,
                snapshot,
                selected_note,
            });
        }
        WorkerCommand::PreviewSmartFolderCount { rules, preview_gen } => {
            let count = repo.preview_smart_folder_count(&rules)?;
            on_event(WorkerEvent::SmartFolderPreviewCount { count, preview_gen });
        }
        WorkerCommand::LoadQuickSwitcherIndex => {
            let notes =
                repo.list_notes(&CollectionFilter::AllNotes, SortOrder::DateEdited, "")?;
            let folders = repo.list_folder_tree()?;
            let smart_folders = repo.list_smart_folders_with_counts()?;
            let tags = repo.list_tags()?;
            on_event(WorkerEvent::QuickSwitcherIndexLoaded {
                notes,
                folders,
                smart_folders,
                tags,
            });
        }
        WorkerCommand::ImportAttachmentFiles { note_id, paths } => {
            let mut imported = Vec::new();
            let mut last_err: Option<String> = None;
            for path in paths {
                match repo.add_attachment_from_file(note_id, &path) {
                    Ok((meta, preview)) => imported.push(to_loaded_attachment(meta, preview)),
                    Err(err) => {
                        error!("failed to import attachment {}: {err}", path.display());
                        last_err = Some(err.to_string());
                    }
                }
            }
            if !imported.is_empty() {
                on_event(WorkerEvent::AttachmentsImported {
                    note_id,
                    items: imported,
                });
            }
            if let Some(msg) = last_err {
                on_event(WorkerEvent::Error {
                    message: format!("Attachment import error: {msg}"),
                });
            }
        }
        WorkerCommand::ImportClipboardImage {
            note_id,
            width,
            height,
            rgba,
        } => {
            let png_bytes = encode_rgba_to_png(width, height, rgba)?;
            let filename = format!(
                "pasted-image-{}.png",
                chrono::Utc::now().format("%Y%m%d-%H%M%S")
            );
            let (meta, preview) =
                repo.add_attachment_from_bytes(note_id, &filename, Some("image/png"), &png_bytes)?;
            on_event(WorkerEvent::AttachmentsImported {
                note_id,
                items: vec![to_loaded_attachment(meta, preview)],
            });
        }
        WorkerCommand::LoadNoteAttachments { note_id } => {
            let rows = repo.load_note_attachment_previews(note_id)?;
            let items = rows
                .into_iter()
                .map(|(meta, preview)| to_loaded_attachment(meta, preview))
                .collect();
            on_event(WorkerEvent::NoteAttachmentsLoaded { note_id, items });
        }
        WorkerCommand::LoadLightboxImage { attachment_id } => {
            let Some(meta) = repo.get_attachment(attachment_id)? else {
                return Err(StorageError::NotFound(format!("attachment {attachment_id}")));
            };
            if meta.is_encrypted {
                return Err(StorageError::InvalidOperation(
                    "cannot preview encrypted attachment".to_string(),
                ));
            }
            let decoded = repo.blob_store().decode_full_image(&meta.sha256)?;
            on_event(WorkerEvent::LightboxImageLoaded {
                attachment_id,
                filename: meta.filename,
                byte_size: meta.byte_size,
                width: decoded.width,
                height: decoded.height,
                rgba: decoded.rgba,
            });
        }
        WorkerCommand::OpenAttachmentExternal { attachment_id } => {
            let Some(meta) = repo.get_attachment(attachment_id)? else {
                return Err(StorageError::NotFound(format!("attachment {attachment_id}")));
            };
            if meta.is_encrypted {
                return Err(StorageError::InvalidOperation(
                    "cannot open encrypted attachment externally".to_string(),
                ));
            }
            let path = repo
                .blob_store()
                .prepare_external_open_copy(attachment_id, &meta.sha256, &meta.filename)?;
            on_event(WorkerEvent::AttachmentOpenReady { path });
        }
        WorkerCommand::SaveAttachmentCopy {
            attachment_id,
            dest_path,
        } => {
            let Some(meta) = repo.get_attachment(attachment_id)? else {
                return Err(StorageError::NotFound(format!("attachment {attachment_id}")));
            };
            repo.blob_store()
                .export_blob_to_path(&meta.sha256, &dest_path)?;
            on_event(WorkerEvent::AttachmentSaved {
                filename: meta.filename,
            });
        }
        WorkerCommand::SaveConfig(cfg) => {
            save_config(&paths.config_path, &cfg)?;
        }
        WorkerCommand::CheckForUpdates { .. } | WorkerCommand::ShutdownFlush { .. } => {}
    }

    Ok(())
}

fn to_loaded_attachment(
    meta: folio_core::AttachmentMeta,
    preview: Option<folio_storage::DecodedImageRgba>,
) -> LoadedAttachment {
    let is_image = is_image_mime(&meta.mime_type);
    LoadedAttachment {
        id: meta.id,
        filename: meta.filename,
        mime_type: meta.mime_type,
        byte_size: meta.byte_size,
        width: meta.width,
        height: meta.height,
        is_image,
        preview: preview.map(|p| AttachmentPreviewPayload {
            width: p.width,
            height: p.height,
            rgba: p.rgba,
        }),
    }
}

fn build_snapshot(
    repo: &NoteRepository,
    filter: &CollectionFilter,
    sort_order: SortOrder,
    search_query: &str,
    search_gen: u64,
) -> Result<ViewSnapshot, StorageError> {
    let counts = repo.sidebar_counts()?;
    let folders = repo.list_folder_tree()?;
    let smart_folders = repo.list_smart_folders_with_counts()?;
    let tags = repo.list_tags()?;
    let notes = repo.list_notes(filter, sort_order, search_query)?;
    Ok(ViewSnapshot {
        counts,
        folders,
        smart_folders,
        tags,
        notes,
        search_gen,
    })
}

fn resolve_selected_after_mutation(
    repo: &NoteRepository,
    notes: &[NoteSummary],
    preferred_id: Option<NoteId>,
) -> Result<Option<Note>, StorageError> {
    let target = preferred_id
        .filter(|pid| notes.iter().any(|n| n.id == *pid))
        .or_else(|| notes.first().map(|n| n.id));
    match target {
        Some(id) => repo.get_note(id),
        None => Ok(None),
    }
}

fn seed_welcome_note_if_brand_new(repo: &mut NoteRepository) -> Result<(), StorageError> {
    let counts = repo.sidebar_counts()?;
    let folders = repo.list_folder_tree()?;
    if counts.all_notes == 0 && counts.recently_deleted == 0 && folders.is_empty() {
        let doc = Document::from_title_and_plain_body(
            "Welcome to Folio",
            "A fast, local-first, native Linux notes app.\n\nEverything stays on your machine inside your XDG data directory with restrictive 0600 permissions, instant SQLite FTS5 search, and zero telemetry.\n\nTry these shortcuts:\n• Ctrl+N to create a new note\n• Ctrl+Shift+N to create a folder\n• Ctrl+F to find & replace in the current note\n• Ctrl+Shift+F to search across all notes instantly\n• Ctrl+\\ to collapse or expand the sidebar",
        );
        let note = repo.create_note(None, Some(doc))?;
        repo.set_note_pinned(note.id, true)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crossbeam_channel::unbounded;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn worker_bootstraps_saves_searches_and_flushes_on_shutdown() {
        let tmp = TempDir::new().unwrap();
        let paths = StoragePaths::from_root(tmp.path());
        let (ev_tx, ev_rx) = unbounded();

        let mut worker = StorageWorker::spawn(paths.clone(), move |ev| {
            let _ = ev_tx.send(ev);
        })
        .unwrap();

        worker.send(WorkerCommand::Bootstrap);
        let first_ev = ev_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let WorkerEvent::Bootstrapped {
            snapshot,
            selected_note,
            ..
        } = first_ev
        else {
            panic!("expected Bootstrapped event, got {first_ev:?}");
        };
        assert_eq!(snapshot.counts.all_notes, 1);
        assert_eq!(snapshot.counts.pinned, 1);
        assert!(selected_note.is_some());

        // Create a note and save Turkish + English content.
        worker.send(WorkerCommand::CreateNote {
            folder_id: None,
            filter: CollectionFilter::AllNotes,
            sort_order: SortOrder::DateEdited,
            search_query: String::new(),
            search_gen: 1,
        });
        let created_ev = ev_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let WorkerEvent::NoteCreated { note, .. } = created_ev else {
            panic!("expected NoteCreated, got {created_ev:?}");
        };
        let created_id = note.id;

        // Flush pending edits cleanly via shutdown_and_flush.
        worker.shutdown_and_flush(Some((
            created_id,
            Document::from_title_and_plain_body(
                "İzmir Toplantısı",
                "Işık hızında autosave doğrulaması",
            ),
        )));

        // Reopen repository directly to verify atomic persistence & Turkish FTS5 search.
        let repo = NoteRepository::open(paths).unwrap();
        let hits = repo
            .list_notes(&CollectionFilter::AllNotes, SortOrder::DateEdited, "isik")
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, created_id);
        assert_eq!(hits[0].title, "İzmir Toplantısı");
    }
}
