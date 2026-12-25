#![forbid(unsafe_code)]

pub mod attachment_ops;
pub mod config;
pub mod document;
pub mod error;
pub mod history;
pub mod model;
pub mod ops;
pub mod quick_switcher;
pub mod smart_folder;
pub mod table_ops;
pub mod tags;
pub mod text;

pub use attachment_ops::{
    AttachmentMeta, human_readable_size, is_image_mime, referenced_attachment_ids,
};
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
    SortOrder, TagInfo, classify_note_group, format_note_timestamp,
};
pub use ops::{
    ActiveFormatting, BlockPatch, ClipboardBlock, DocPos, FindMatch, MAX_LIST_INDENT,
    RichClipboardFragment, Selection, SpanStyle,
};
pub use quick_switcher::{
    QuickActionId, QuickSwitcherItem, QuickSwitcherKind, fuzzy_match_score,
    rank_quick_switcher_items,
};
pub use smart_folder::{
    DateField, MatchMode, SMART_FOLDER_RULES_VERSION, SmartFolder, SmartFolderId, SmartFolderRule,
    SmartFolderRules, SmartFolderSummary, TagMatchOp,
};
pub use tags::{
    ExtractedTag, InlineTagMatch, MAX_TAG_CHARS, extract_document_tags, find_inline_tags_in_spans,
};
pub use text::{
    build_fts5_query, find_folded_matches, fold_for_search, normalize_tag, tag_search_key,
};
