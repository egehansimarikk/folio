use bitflags::bitflags;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::CoreError;

/// Current structured document schema version.
pub const DOCUMENT_SCHEMA_VERSION: u32 = 1;

/// Maximum characters stored for a derived note title.
const MAX_TITLE_CHARS: usize = 200;

/// Maximum characters stored for a derived single-line preview snippet.
const MAX_SNIPPET_CHARS: usize = 180;

/// Fallback display title for notes with no text yet.
pub const UNTITLED_NOTE_TITLE: &str = "New Note";

/// Stable block identifier for diffing, undo history, and layout caching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BlockId(pub Uuid);

impl BlockId {
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for BlockId {
    fn default() -> Self {
        Self::new()
    }
}

/// Stable identifier for a binary attachment referenced by a document block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AttachmentId(pub Uuid);

impl AttachmentId {
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for AttachmentId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for AttachmentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for AttachmentId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Uuid::parse_str(s)?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextStyle {
    Title,
    Heading,
    Subheading,
    Body,
    Monospaced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListType {
    Bulleted,
    Dashed,
    Numbered,
    Checklist,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HighlightColor {
    Yellow,
    Green,
    Blue,
    Pink,
    Purple,
    Orange,
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct MarkFlags: u16 {
        const BOLD          = 0b0000_0001;
        const ITALIC        = 0b0000_0010;
        const UNDERLINE     = 0b0000_0100;
        const STRIKETHROUGH = 0b0000_1000;
        const CODE          = 0b0001_0000;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineSpan {
    pub text: String,
    #[serde(default)]
    pub marks: MarkFlags,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight: Option<HighlightColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

impl InlineSpan {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            marks: MarkFlags::empty(),
            highlight: None,
            link: None,
        }
    }

    pub fn has_same_style(&self, other: &Self) -> bool {
        self.marks == other.marks && self.highlight == other.highlight && self.link == other.link
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TableCell {
    pub spans: Vec<InlineSpan>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentDisplay {
    #[default]
    Inline,
    Card,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BlockKind {
    Paragraph {
        style: TextStyle,
        spans: Vec<InlineSpan>,
    },
    ListItem {
        list_type: ListType,
        indent: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checked: Option<bool>,
        spans: Vec<InlineSpan>,
    },
    CodeBlock {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        code: String,
    },
    Blockquote {
        spans: Vec<InlineSpan>,
    },
    Divider,
    Table {
        col_widths: Vec<f32>,
        rows: Vec<Vec<TableCell>>,
    },
    Attachment {
        attachment_id: AttachmentId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
        #[serde(default)]
        display: AttachmentDisplay,
    },
    LinkCard {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        site_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thumbnail_id: Option<AttachmentId>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub id: BlockId,
    pub kind: BlockKind,
}

impl Block {
    pub fn paragraph(style: TextStyle, text: impl Into<String>) -> Self {
        let text = text.into();
        let spans = if text.is_empty() {
            Vec::new()
        } else {
            vec![InlineSpan::plain(text)]
        };
        Self {
            id: BlockId::new(),
            kind: BlockKind::Paragraph { style, spans },
        }
    }

    pub fn plain_text(&self) -> String {
        match &self.kind {
            BlockKind::Paragraph { spans, .. }
            | BlockKind::ListItem { spans, .. }
            | BlockKind::Blockquote { spans } => spans_to_plain_text(spans),
            BlockKind::CodeBlock { code, .. } => code.clone(),
            BlockKind::Divider => String::new(),
            BlockKind::Table { rows, .. } => rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|cell| spans_to_plain_text(&cell.spans))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect::<Vec<_>>()
                .join("\n"),
            BlockKind::Attachment { caption, .. } => caption.clone().unwrap_or_default(),
            BlockKind::LinkCard {
                title,
                description,
                url,
                ..
            } => {
                let mut parts = Vec::new();
                if let Some(t) = title
                    && !t.trim().is_empty()
                {
                    parts.push(t.as_str());
                }
                if let Some(d) = description
                    && !d.trim().is_empty()
                {
                    parts.push(d.as_str());
                }
                if parts.is_empty() {
                    url.clone()
                } else {
                    parts.join(" — ")
                }
            }
        }
    }
}

/// Derived metadata computed from an unlocked [`Document`] on save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentMetadata {
    pub title: String,
    pub snippet: String,
    pub body_plain_text: String,
    pub has_checklist: bool,
    pub has_attachments: bool,
    pub word_count: usize,
    pub char_count: usize,
}

/// Versioned structured rich-text document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Document {
    pub schema_version: u32,
    pub blocks: Vec<Block>,
}

impl Default for Document {
    fn default() -> Self {
        Self::empty()
    }
}

impl Document {
    /// Creates an empty document with a single Title block.
    pub fn empty() -> Self {
        Self {
            schema_version: DOCUMENT_SCHEMA_VERSION,
            blocks: vec![Block::paragraph(TextStyle::Title, "")],
        }
    }

    /// Constructs a structured `Document` from a title line and multi-line plain body text.
    ///
    /// Used by Phase 1's clean title/body inputs and plain-text import while keeping the
    /// persisted representation 100% structured JSON.
    pub fn from_title_and_plain_body(title: &str, body: &str) -> Self {
        let mut blocks = Vec::new();
        blocks.push(Block::paragraph(
            TextStyle::Title,
            title.replace(['\r', '\n'], " "),
        ));

        if !body.is_empty() {
            let normalized_body = body.replace("\r\n", "\n").replace('\r', "\n");
            for line in normalized_body.split('\n') {
                blocks.push(Block::paragraph(TextStyle::Body, line));
            }
        }

        Self {
            schema_version: DOCUMENT_SCHEMA_VERSION,
            blocks,
        }
    }

    /// Extracts `(title, plain_body)` for simple two-field editors (Phase 1).
    pub fn to_title_and_plain_body(&self) -> (String, String) {
        if self.blocks.is_empty() {
            return (String::new(), String::new());
        }

        let first_is_title = matches!(
            &self.blocks[0].kind,
            BlockKind::Paragraph {
                style: TextStyle::Title,
                ..
            }
        );

        if first_is_title {
            let title = self.blocks[0].plain_text();
            let body = self.blocks[1..]
                .iter()
                .map(Block::plain_text)
                .collect::<Vec<_>>()
                .join("\n");
            (title, body)
        } else {
            let body = self
                .blocks
                .iter()
                .map(Block::plain_text)
                .collect::<Vec<_>>()
                .join("\n");
            (String::new(), body)
        }
    }

    /// Merges adjacent inline spans with identical styling and drops redundant empty spans.
    pub fn normalize(&mut self) {
        for block in &mut self.blocks {
            match &mut block.kind {
                BlockKind::Paragraph { spans, .. }
                | BlockKind::ListItem { spans, .. }
                | BlockKind::Blockquote { spans } => normalize_spans(spans),
                BlockKind::Table { col_widths, rows } => {
                    let cols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
                    if rows.is_empty() {
                        rows.push(vec![TableCell::default(); cols]);
                    }
                    for row in rows {
                        row.resize_with(cols, TableCell::default);
                        for cell in row {
                            normalize_spans(&mut cell.spans);
                        }
                    }
                    normalize_table_col_widths(col_widths, cols);
                }
                BlockKind::CodeBlock { .. }
                | BlockKind::Divider
                | BlockKind::Attachment { .. }
                | BlockKind::LinkCard { .. } => {}
            }
        }

        if self.blocks.is_empty() {
            self.blocks.push(Block::paragraph(TextStyle::Title, ""));
        }
    }

    /// Serializes the normalized document to JSON.
    pub fn to_json(&self) -> Result<String, CoreError> {
        let mut normalized = self.clone();
        normalized.normalize();
        Ok(serde_json::to_string(&normalized)?)
    }

    /// Deserializes a document from JSON, validating the schema version.
    pub fn from_json(json: &str) -> Result<Self, CoreError> {
        let mut doc: Self = serde_json::from_str(json)?;
        if doc.schema_version == 0 || doc.schema_version > DOCUMENT_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedSchemaVersion {
                found: doc.schema_version,
                supported: DOCUMENT_SCHEMA_VERSION,
            });
        }
        doc.normalize();
        Ok(doc)
    }

    /// Computes derived title, preview snippet, searchable plain text, structural flags,
    /// and word/character counts.
    pub fn extract_metadata(&self) -> DocumentMetadata {
        let mut title: Option<String> = None;
        let mut snippet_parts: Vec<String> = Vec::new();
        let mut body_lines: Vec<String> = Vec::new();
        let mut all_text_lines: Vec<String> = Vec::new();
        let mut has_checklist = false;
        let mut has_attachments = false;

        for block in &self.blocks {
            match &block.kind {
                BlockKind::ListItem {
                    list_type: ListType::Checklist,
                    ..
                } => has_checklist = true,
                BlockKind::Attachment { .. } => has_attachments = true,
                _ => {}
            }

            let raw_text = block.plain_text();
            if !raw_text.is_empty() {
                all_text_lines.push(raw_text.clone());
            }

            for line in raw_text.lines() {
                let cleaned = collapse_whitespace(line);
                if cleaned.is_empty() {
                    continue;
                }
                if title.is_none() {
                    title = Some(truncate_chars(&cleaned, MAX_TITLE_CHARS));
                } else {
                    body_lines.push(cleaned.clone());
                    if snippet_parts.iter().map(String::len).sum::<usize>() < MAX_SNIPPET_CHARS * 2
                    {
                        snippet_parts.push(cleaned);
                    }
                }
            }
        }

        let resolved_title = title.unwrap_or_else(|| UNTITLED_NOTE_TITLE.to_string());
        let snippet = truncate_chars(&snippet_parts.join(" "), MAX_SNIPPET_CHARS);
        let body_plain_text = body_lines.join("\n");
        let full_text = all_text_lines.join("\n");
        let word_count = full_text.split_whitespace().count();
        let char_count = full_text.chars().count();

        DocumentMetadata {
            title: resolved_title,
            snippet,
            body_plain_text,
            has_checklist,
            has_attachments,
            word_count,
            char_count,
        }
    }
}

fn spans_to_plain_text(spans: &[InlineSpan]) -> String {
    let total_len: usize = spans.iter().map(|s| s.text.len()).sum();
    let mut out = String::with_capacity(total_len);
    for span in spans {
        out.push_str(&span.text);
    }
    out
}

fn normalize_spans(spans: &mut Vec<InlineSpan>) {
    let mut merged: Vec<InlineSpan> = Vec::with_capacity(spans.len());
    for span in spans.drain(..) {
        if span.text.is_empty() {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && last.has_same_style(&span)
        {
            last.text.push_str(&span.text);
            continue;
        }
        merged.push(span);
    }
    *spans = merged;
}

/// Ensures `col_widths` has length `cols` with finite positive fractions summing to `1.0`.
pub fn normalize_table_col_widths(col_widths: &mut Vec<f32>, cols: usize) {
    let cols = cols.max(1);
    if col_widths.len() != cols
        || col_widths
            .iter()
            .any(|w| !w.is_finite() || *w <= 0.0)
    {
        let even = 1.0 / (cols as f32);
        *col_widths = vec![even; cols];
        return;
    }

    let sum: f32 = col_widths.iter().sum();
    if !sum.is_finite() || sum <= f32::EPSILON {
        let even = 1.0 / (cols as f32);
        *col_widths = vec![even; cols];
        return;
    }

    for w in col_widths.iter_mut() {
        *w /= sum;
    }
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let trimmed = truncated.trim_end();
        format!("{trimmed}…")
    } else {
        truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_and_body_roundtrip_preserves_blank_lines() {
        let title = "İstanbul Gezi Planı";
        let body = "Birinci gün: Kadıköy\n\nİkinci gün: Karaköy\nÜçüncü gün: Adalar";
        let doc = Document::from_title_and_plain_body(title, body);
        let (out_title, out_body) = doc.to_title_and_plain_body();
        assert_eq!(out_title, title);
        assert_eq!(out_body, body);

        let json = doc.to_json().expect("serialize");
        let parsed = Document::from_json(&json).expect("deserialize");
        assert_eq!(parsed.to_title_and_plain_body(), (title.to_string(), body.to_string()));
    }

    #[test]
    fn normalizes_adjacent_identical_spans_and_drops_empty_ones() {
        let mut doc = Document {
            schema_version: DOCUMENT_SCHEMA_VERSION,
            blocks: vec![Block {
                id: BlockId::new(),
                kind: BlockKind::Paragraph {
                    style: TextStyle::Body,
                    spans: vec![
                        InlineSpan {
                            text: "Hello ".to_string(),
                            marks: MarkFlags::BOLD,
                            highlight: None,
                            link: None,
                        },
                        InlineSpan {
                            text: String::new(),
                            marks: MarkFlags::BOLD,
                            highlight: None,
                            link: None,
                        },
                        InlineSpan {
                            text: "world".to_string(),
                            marks: MarkFlags::BOLD,
                            highlight: None,
                            link: None,
                        },
                        InlineSpan {
                            text: "!".to_string(),
                            marks: MarkFlags::ITALIC,
                            highlight: Some(HighlightColor::Yellow),
                            link: None,
                        },
                    ],
                },
            }],
        };

        doc.normalize();
        let BlockKind::Paragraph { spans, .. } = &doc.blocks[0].kind else {
            panic!("expected paragraph");
        };
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].text, "Hello world");
        assert_eq!(spans[0].marks, MarkFlags::BOLD);
        assert_eq!(spans[1].text, "!");
        assert_eq!(spans[1].highlight, Some(HighlightColor::Yellow));
    }

    #[test]
    fn extracts_metadata_flags_counts_and_snippet() {
        let doc = Document {
            schema_version: DOCUMENT_SCHEMA_VERSION,
            blocks: vec![
                Block::paragraph(TextStyle::Title, "  Weekly   Sync  "),
                Block {
                    id: BlockId::new(),
                    kind: BlockKind::ListItem {
                        list_type: ListType::Checklist,
                        indent: 0,
                        checked: Some(false),
                        spans: vec![InlineSpan::plain("Review storage schema")],
                    },
                },
                Block {
                    id: BlockId::new(),
                    kind: BlockKind::Attachment {
                        attachment_id: AttachmentId::new(),
                        caption: Some("architecture.png".to_string()),
                        display: AttachmentDisplay::Inline,
                    },
                },
            ],
        };

        let meta = doc.extract_metadata();
        assert_eq!(meta.title, "Weekly Sync");
        assert_eq!(meta.snippet, "Review storage schema architecture.png");
        assert!(meta.has_checklist);
        assert!(meta.has_attachments);
        assert_eq!(meta.word_count, 6);
        assert!(meta.char_count > 30);
    }

    #[test]
    fn rejects_future_schema_version() {
        let err = Document::from_json(r#"{"schema_version": 99, "blocks": []}"#).unwrap_err();
        assert!(matches!(
            err,
            CoreError::UnsupportedSchemaVersion { found: 99, .. }
        ));
    }

    #[test]
    fn empty_document_uses_untitled_fallback() {
        let meta = Document::empty().extract_metadata();
        assert_eq!(meta.title, UNTITLED_NOTE_TITLE);
        assert_eq!(meta.snippet, "");
        assert_eq!(meta.word_count, 0);
        assert_eq!(meta.char_count, 0);
    }
}
