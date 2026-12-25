use crossbeam_channel::Sender;
use folio_core::{AttachmentId, NoteId};

use crate::worker::WorkerCommand;

/// Opens a native Linux file picker on a background thread (via XDG Desktop Portal)
/// and sends `WorkerCommand::ImportAttachmentFiles` directly to the storage worker
/// without blocking the Slint UI thread.
pub fn spawn_pick_attachments(note_id: NoteId, worker_tx: Sender<WorkerCommand>) {
    let _ = std::thread::Builder::new()
        .name("folio-file-picker".to_string())
        .spawn(move || {
            let paths = rfd::FileDialog::new()
                .set_title("Attach Files")
                .pick_files()
                .unwrap_or_default();
            if !paths.is_empty() {
                let _ = worker_tx.send(WorkerCommand::ImportAttachmentFiles { note_id, paths });
            }
        });
}

/// Opens a native Linux save dialog on a background thread (via XDG Desktop Portal)
/// and sends `WorkerCommand::SaveAttachmentCopy` directly to the storage worker
/// without blocking the Slint UI thread.
pub fn spawn_save_attachment_copy(
    default_name: String,
    attachment_id: AttachmentId,
    worker_tx: Sender<WorkerCommand>,
) {
    let _ = std::thread::Builder::new()
        .name("folio-save-dialog".to_string())
        .spawn(move || {
            let dest = rfd::FileDialog::new()
                .set_title("Save Attachment Copy")
                .set_file_name(&default_name)
                .save_file();
            if let Some(dest_path) = dest {
                let _ = worker_tx.send(WorkerCommand::SaveAttachmentCopy {
                    attachment_id,
                    dest_path,
                });
            }
        });
}
