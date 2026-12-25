use std::collections::BTreeMap;

use crate::document::{BlockKind, Document, InlineSpan, MarkFlags};
use crate::text::{is_combining_mark, normalize_tag, tag_search_key};

/// Maximum character count allowed in a single inline `#tag` body (excluding `#`).
pub const MAX_TAG_CHARS: usize = 64;

/// Canonical tag metadata extracted from an unlocked [`Document`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedTag {
    pub name_norm: String,
    pub display_name: String,
    pub search_key: String,
}

/// Byte-range match of an inline `#tag` token within a slice of [`InlineSpan`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineTagMatch {
    /// UTF-8 byte offset of the leading `#` in the reconstructed plain text.
    pub start: usize,
    /// Exclusive UTF-8 byte offset right after the tag body.
    pub end: usize,
    /// Canonical Turkish/Unicode-safe normalized key (without leading `#`).
    pub name_norm: String,
    /// Original tag body (without leading `#`).
    pub display_name: String,
}

fn is_valid_tag_preceder(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '(' | '[' | '{' | '"' | '\'' | '«' | '“' | '‘')
}

fn is_tag_body_char(ch: char) -> bool {
    ch.is_alphanumeric() || is_combining_mark(ch) || ch == '_' || ch == '-'
}

fn is_url_terminator(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, ')' | ']' | '}' | '>' | '"' | '\'')
}

fn is_url_prefix_at(text: &str, byte_idx: usize) -> bool {
    let slice = &text[byte_idx..];
    let prefixes = ["https://", "http://", "mailto:", "ftp://", "www."];
    for prefix in prefixes {
        if slice.len() >= prefix.len()
            && slice.is_char_boundary(prefix.len())
            && slice[..prefix.len()].eq_ignore_ascii_case(prefix)
        {
            return true;
        }
    }
    false
}

/// Masks out bare URL byte ranges so fragments like `https://example.com#section` are never
/// misclassified as inline `#tags`.
fn mask_bare_urls(text: &str, eligible: &mut [bool]) {
    let mut i = 0usize;
    let bytes = text.as_bytes();
    while i < bytes.len() {
        let prev_ok = if i == 0 {
            true
        } else {
            text[..i]
                .chars()
                .next_back()
                .is_some_and(is_valid_tag_preceder)
        };
        if prev_ok && is_url_prefix_at(text, i) {
            let mut end = i;
            for (rel, ch) in text[i..].char_indices() {
                if is_url_terminator(ch) {
                    break;
                }
                end = i + rel + ch.len_utf8();
            }
            for slot in &mut eligible[i..end] {
                *slot = false;
            }
            i = end;
            continue;
        }
        let step = text[i..].chars().next().map_or(1, char::len_utf8);
        i += step;
    }
}

/// Finds all inline `#tag` occurrences in `spans`, ignoring `CODE` spans, linked spans,
/// bare URLs, headings (`##foo`), mid-word hashes (`C#`, `foo#bar`), standalone `#`,
/// and numeric-only hashes (`#42`, `#2026`).
pub fn find_inline_tags_in_spans(spans: &[InlineSpan]) -> Vec<InlineTagMatch> {
    if spans.is_empty() {
        return Vec::new();
    }

    let total_len: usize = spans.iter().map(|s| s.text.len()).sum();
    if total_len == 0 {
        return Vec::new();
    }

    let mut plain = String::with_capacity(total_len);
    let mut eligible = Vec::with_capacity(total_len);

    for span in spans {
        let is_eligible = !span.marks.contains(MarkFlags::CODE) && span.link.is_none();
        plain.push_str(&span.text);
        eligible.resize(eligible.len() + span.text.len(), is_eligible);
    }

    if !plain.contains('#') {
        return Vec::new();
    }

    mask_bare_urls(&plain, &mut eligible);

    let mut matches = Vec::new();
    let mut idx = 0usize;

    while idx < plain.len() {
        let ch = plain[idx..].chars().next().expect("idx < plain.len()");
        let ch_len = ch.len_utf8();

        if ch == '#' && eligible[idx] {
            let prev_ok = if idx == 0 {
                true
            } else {
                plain[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(is_valid_tag_preceder)
            };

            let body_start = idx + ch_len;
            if prev_ok && body_start < plain.len() {
                let first_after = plain[body_start..]
                    .chars()
                    .next()
                    .expect("body_start < plain.len()");
                if first_after != '#' && !first_after.is_whitespace() && eligible[body_start] {
                    let mut end = body_start;
                    for (rel, bc) in plain[body_start..].char_indices() {
                        let abs = body_start + rel;
                        if !eligible[abs] || !is_tag_body_char(bc) {
                            break;
                        }
                        end = abs + bc.len_utf8();
                    }

                    // Trim trailing hyphens/underscores so `#rust-` parses as `#rust`.
                    let raw_body = plain[body_start..end].trim_end_matches(['-', '_']);
                    let trimmed_end = body_start + raw_body.len();

                    if !raw_body.is_empty()
                        && raw_body.chars().count() <= MAX_TAG_CHARS
                        && raw_body.chars().any(char::is_alphabetic)
                    {
                        let name_norm = normalize_tag(raw_body);
                        if !name_norm.is_empty() {
                            matches.push(InlineTagMatch {
                                start: idx,
                                end: trimmed_end,
                                name_norm,
                                display_name: raw_body.to_string(),
                            });
                            idx = trimmed_end;
                            continue;
                        }
                    }

                    idx = end.max(body_start);
                    continue;
                }
            }
        }

        idx += ch_len;
    }

    matches
}

/// Extracts all unique inline `#tags` from an unlocked [`Document`], sorted deterministically
/// by normalized key while strictly ignoring `CodeBlock`, `Divider`, `Attachment`, and `LinkCard`.
pub fn extract_document_tags(doc: &Document) -> Vec<ExtractedTag> {
    let mut by_norm: BTreeMap<String, String> = BTreeMap::new();

    let mut collect_spans = |spans: &[InlineSpan]| {
        for m in find_inline_tags_in_spans(spans) {
            by_norm.entry(m.name_norm).or_insert(m.display_name);
        }
    };

    for block in &doc.blocks {
        match &block.kind {
            BlockKind::Paragraph { spans, .. }
            | BlockKind::ListItem { spans, .. }
            | BlockKind::Blockquote { spans } => {
                collect_spans(spans);
            }
            BlockKind::Table { rows, .. } => {
                for row in rows {
                    for cell in row {
                        collect_spans(&cell.spans);
                    }
                }
            }
            BlockKind::CodeBlock { .. }
            | BlockKind::Divider
            | BlockKind::Attachment { .. }
            | BlockKind::LinkCard { .. } => {}
        }
    }

    by_norm
        .into_iter()
        .map(|(name_norm, display_name)| ExtractedTag {
            search_key: tag_search_key(&display_name),
            name_norm,
            display_name,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Block, BlockId, DOCUMENT_SCHEMA_VERSION, TableCell, TextStyle};

    #[test]
    fn extracts_turkish_and_unicode_tags_without_combining_dot_bug() {
        let spans = vec![InlineSpan::plain(
            "Plan #İstanbul #I\u{0307}stanbul #istanbul #ışık #Işık #proje-2026 (#notlar) #rust_",
        )];
        let matches = find_inline_tags_in_spans(&spans);
        let norms: Vec<&str> = matches.iter().map(|m| m.name_norm.as_str()).collect();
        assert_eq!(
            norms,
            vec![
                "istanbul",
                "istanbul",
                "istanbul",
                "ışık",
                "işık",
                "proje-2026",
                "notlar",
                "rust",
            ]
        );
        // Verify exact byte slicing matches reconstructed plain text.
        let plain = &spans[0].text;
        assert_eq!(&plain[matches[0].start..matches[0].end], "#İstanbul");
        assert_eq!(&plain[matches[1].start..matches[1].end], "#I\u{0307}stanbul");
        assert_eq!(&plain[matches[6].start..matches[6].end], "#notlar");
        assert_eq!(&plain[matches[7].start..matches[7].end], "#rust");
        // Verify no combining dot U+0307 slipped into normalized key.
        assert!(!matches[0].name_norm.contains('\u{0307}'));
        assert!(!matches[1].name_norm.contains('\u{0307}'));
    }

    #[test]
    fn ignores_code_links_urls_headings_numbers_and_midword_hashes() {
        let doc = Document {
            schema_version: DOCUMENT_SCHEMA_VERSION,
            blocks: vec![
                Block {
                    id: BlockId::new(),
                    kind: BlockKind::Paragraph {
                        style: TextStyle::Body,
                        spans: vec![
                            InlineSpan::plain("# #123 #2026 #12-34 #___ ##heading C# foo#bar "),
                            InlineSpan {
                                text: "#in_code".to_string(),
                                marks: MarkFlags::CODE,
                                highlight: None,
                                link: None,
                            },
                            InlineSpan::plain(" "),
                            InlineSpan {
                                text: "#in_link".to_string(),
                                marks: MarkFlags::empty(),
                                highlight: None,
                                link: Some("https://example.com".to_string()),
                            },
                            InlineSpan::plain(
                                " https://example.com/doc#frag www.test.org/#sec #valid_tag",
                            ),
                        ],
                    },
                },
                Block {
                    id: BlockId::new(),
                    kind: BlockKind::CodeBlock {
                        language: Some("rust".to_string()),
                        code: "#[derive(Debug)] // #codeblock_tag".to_string(),
                    },
                },
                Block {
                    id: BlockId::new(),
                    kind: BlockKind::Table {
                        col_widths: vec![1.0],
                        rows: vec![vec![TableCell {
                            spans: vec![InlineSpan::plain("Inside #table_tag")],
                        }]],
                    },
                },
            ],
        };

        let tags = extract_document_tags(&doc);
        let norms: Vec<&str> = tags.iter().map(|t| t.name_norm.as_str()).collect();
        assert_eq!(norms, vec!["table_tag", "valid_tag"]);
        assert_eq!(tags[0].search_key, "table_tag");
    }

    #[test]
    fn rejects_tags_longer_than_max_chars() {
        let long_tag = format!("#{}", "a".repeat(MAX_TAG_CHARS + 1));
        assert_eq!(find_inline_tags_in_spans(&[InlineSpan::plain(long_tag)]), []);

        let exact_tag = format!("#{}", "a".repeat(MAX_TAG_CHARS));
        assert_eq!(
            find_inline_tags_in_spans(&[InlineSpan::plain(exact_tag)]).len(),
            1
        );
    }
}
