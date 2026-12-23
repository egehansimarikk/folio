#![forbid(unsafe_code)]

pub mod config;
pub mod document;
pub mod error;
pub mod history;
pub mod model;
pub mod ops;
pub mod table_ops;
pub mod text;

pub use config::{AppConfig, ThemeMode};
pub use document::{
    AttachmentDisplay, AttachmentId, Block, BlockId, BlockKind, DOCUMENT_SCHEMA_VERSION, Document,
    DocumentMetadata, HighlightColor, InlineSpan, ListType, MarkFlags, TableCell, TextStyle,
    normalize_table_col_widths,
};
pub use error::CoreError;
pub use history::{EditKind, UndoHistory};
pub use model::{
    CollectionFilter, Folder, FolderId, FolderTreeItem, Note, NoteId, NoteSummary, SidebarCounts,
    SortOrder, classify_note_group, format_note_timestamp,
};
pub use ops::{
    ActiveFormatting, BlockPatch, ClipboardBlock, DocPos, FindMatch, MAX_LIST_INDENT,
    RichClipboardFragment, Selection, SpanStyle,
};
pub use text::{
    build_fts5_query, find_folded_matches, fold_for_search, normalize_tag, tag_search_key,
};
