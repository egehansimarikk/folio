#![forbid(unsafe_code)]

pub mod config;
pub mod document;
pub mod error;
pub mod history;
pub mod model;
pub mod ops;
pub mod text;

pub use config::{AppConfig, ThemeMode};
pub use document::{
    AttachmentDisplay, AttachmentId, Block, BlockId, BlockKind, DOCUMENT_SCHEMA_VERSION, Document,
    DocumentMetadata, HighlightColor, InlineSpan, ListType, MarkFlags, TableCell, TextStyle,
};
pub use error::CoreError;
pub use history::{EditKind, UndoHistory};
pub use model::{
    CollectionFilter, Folder, FolderId, FolderTreeItem, Note, NoteId, NoteSummary, SidebarCounts,
    SortOrder, classify_note_group, format_note_timestamp,
};
pub use ops::{BlockPatch, ClipboardBlock, DocPos, RichClipboardFragment, Selection, SpanStyle};
pub use text::{build_fts5_query, fold_for_search, normalize_tag, tag_search_key};
