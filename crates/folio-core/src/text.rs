use std::ops::Range;

use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

/// Maximum number of query tokens sent to SQLite FTS5 to prevent pathological queries.
const MAX_SEARCH_TOKENS: usize = 32;

/// Returns true if `ch` is a Unicode combining diacritical mark that should be stripped
/// when folding text for accent-insensitive full-text search.
pub(crate) fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Folds Unicode text for accent- and case-insensitive full-text search indexing and querying.
///
/// Explicitly handles Turkish dotted/dotless I (`İ`, `i`, `I`, `ı`) so queries like
/// `"ışık"`, `"Işık"`, `"IŞIK"`, and `"isik"` (as well as `"İstanbul"` and `"istanbul"`)
/// match consistently despite SQLite `unicode61`'s lack of Turkish case-folding support.
pub fn fold_for_search(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.nfd() {
        if is_combining_mark(ch) {
            continue;
        }
        match ch {
            'ı' | 'İ' | 'I' => out.push('i'),
            'ß' | 'ẞ' => out.push_str("ss"),
            'ø' | 'Ø' => out.push('o'),
            'ł' | 'Ł' => out.push('l'),
            'đ' | 'Đ' => out.push('d'),
            'æ' | 'Æ' => out.push_str("ae"),
            'œ' | 'Œ' => out.push_str("oe"),
            other => {
                for lower in other.to_lowercase() {
                    if !is_combining_mark(lower) {
                        out.push(lower);
                    }
                }
            }
        }
    }
    out
}

/// Finds all non-overlapping occurrences of `query` in `haystack` using [`fold_for_search`],
/// returning exact valid UTF-8 byte ranges in the original `haystack`.
///
/// Preserves Turkish `İ`/`i`/`I`/`ı`, combining diacritics, and multi-byte ligatures (`ß` ↔ `ss`)
/// without ever slicing mid-UTF-8-codepoint.
pub fn find_folded_matches(haystack: &str, query: &str) -> Vec<Range<usize>> {
    let needle = fold_for_search(query);
    if needle.is_empty() || haystack.is_empty() {
        return Vec::new();
    }

    let mut folded = String::with_capacity(haystack.len());
    let mut byte_to_orig_start: Vec<usize> = Vec::with_capacity(haystack.len());
    let mut byte_to_orig_end: Vec<usize> = Vec::with_capacity(haystack.len());

    for (g_start, grapheme) in haystack.grapheme_indices(true) {
        let g_end = g_start + grapheme.len();
        let folded_g = fold_for_search(grapheme);
        if folded_g.is_empty() {
            continue;
        }
        for _ in 0..folded_g.len() {
            byte_to_orig_start.push(g_start);
            byte_to_orig_end.push(g_end);
        }
        folded.push_str(&folded_g);
    }

    if folded.len() < needle.len() {
        return Vec::new();
    }

    let mut matches = Vec::new();
    let mut search_from = 0usize;
    let mut last_orig_end = 0usize;

    while search_from + needle.len() <= folded.len() {
        let Some(rel_idx) = folded[search_from..].find(&needle) else {
            break;
        };
        let match_start = search_from + rel_idx;
        let match_end = match_start + needle.len();

        let orig_start = byte_to_orig_start[match_start];
        let orig_end = byte_to_orig_end[match_end - 1];

        if orig_start >= last_orig_end && orig_start < orig_end {
            matches.push(orig_start..orig_end);
            last_orig_end = orig_end;
            // Advance past any remaining folded bytes belonging to the matched original range.
            let mut next = match_end;
            while next < byte_to_orig_start.len() && byte_to_orig_start[next] < orig_end {
                next += 1;
            }
            search_from = next;
        } else {
            // Advance by one UTF-8 char in folded string to avoid overlapping original graphemes.
            let step = folded[match_start..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
            search_from = match_start + step;
        }
    }

    matches
}

/// Normalizes a `#tag` display string into its canonical storage key.
///
/// Uses NFC normalization and avoids Rust's default `'İ'.to_lowercase() == "i\u{0307}"`
/// pitfall by mapping `İ` cleanly to `'i'`, while preserving distinct non-ASCII letters
/// such as `ı`, `ş`, `ğ`, `ç`, `ö`, and `ü` and keeping ASCII English tags untouched.
pub fn normalize_tag(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('#');
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.nfc() {
        match ch {
            'İ' => out.push('i'),
            other => {
                for lower in other.to_lowercase() {
                    if lower != '\u{0307}' {
                        out.push(lower);
                    }
                }
            }
        }
    }
    out
}

/// Returns the accent- and Turkish-I-folded search key for a tag so `#ışık` matches
/// queries for `"isik"`, `"Işık"`, or `"IŞIK"`.
pub fn tag_search_key(raw: &str) -> String {
    fold_for_search(raw.trim().trim_start_matches('#'))
}

/// Converts arbitrary user search text into a safe, injection-proof FTS5 prefix query.
///
/// Every token is folded via [`fold_for_search`], stripped of FTS5 operator syntax, and
/// wrapped as `"token"*` so keywords like `OR`, `AND`, `NOT`, `NEAR`, quotes, and colons
/// can never trigger FTS5 syntax errors.
pub fn build_fts5_query(user_query: &str) -> Option<String> {
    let folded = fold_for_search(user_query);
    let mut query = String::new();
    let mut token_count = 0usize;

    for token in folded.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if token.is_empty() {
            continue;
        }
        if token_count >= MAX_SEARCH_TOKENS {
            break;
        }
        if !query.is_empty() {
            query.push(' ');
        }
        query.push('"');
        query.push_str(token);
        query.push_str("\"*");
        token_count += 1;
    }

    if token_count == 0 {
        None
    } else {
        Some(query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_turkish_dotted_and_dotless_i_consistently() {
        assert_eq!(fold_for_search("İstanbul"), "istanbul");
        assert_eq!(fold_for_search("istanbul"), "istanbul");
        assert_eq!(fold_for_search("ISTANBUL"), "istanbul");
        assert_eq!(fold_for_search("İZMİR"), "izmir");

        assert_eq!(fold_for_search("Işık"), "isik");
        assert_eq!(fold_for_search("ışık"), "isik");
        assert_eq!(fold_for_search("IŞIK"), "isik");
        assert_eq!(fold_for_search("isik"), "isik");

        assert_eq!(fold_for_search("Şehir ve Özgürlük Çağı"), "sehir ve ozgurluk cagi");
    }

    #[test]
    fn folds_european_accents_and_ligatures() {
        assert_eq!(fold_for_search("Café naïve Straße Łódź"), "cafe naive strasse lodz");
    }

    #[test]
    fn finds_exact_original_byte_ranges_for_turkish_and_diacritics() {
        let text = "İstanbul'da Işık ve ışık, ayrıca İSTANBUL ve Straße";

        let isik_hits = find_folded_matches(text, "isik");
        let isik_slices: Vec<&str> = isik_hits.iter().map(|r| &text[r.clone()]).collect();
        assert_eq!(isik_slices, vec!["Işık", "ışık"]);

        let ist_hits = find_folded_matches(text, "istanbul");
        let ist_slices: Vec<&str> = ist_hits.iter().map(|r| &text[r.clone()]).collect();
        assert_eq!(ist_slices, vec!["İstanbul", "İSTANBUL"]);

        let strasse_hits = find_folded_matches(text, "strasse");
        let strasse_slices: Vec<&str> = strasse_hits.iter().map(|r| &text[r.clone()]).collect();
        assert_eq!(strasse_slices, vec!["Straße"]);

        // Single-char query against multi-byte ligature should not duplicate overlapping ranges.
        let s_hits = find_folded_matches("Straße", "s");
        let s_slices: Vec<&str> = s_hits.iter().map(|r| &"Straße"[r.clone()]).collect();
        assert_eq!(s_slices, vec!["S", "ß"]);

        // Decomposed combining mark stays whole.
        let decomposed = "Cafe\u{0301} bar";
        let cafe_hits = find_folded_matches(decomposed, "cafe");
        assert_eq!(cafe_hits.len(), 1);
        assert_eq!(&decomposed[cafe_hits[0].clone()], "Cafe\u{0301}");
    }

    #[test]
    fn normalizes_tags_without_combining_dot_bug() {
        assert_eq!(normalize_tag("#İstanbul"), "istanbul");
        assert_eq!(normalize_tag("I\u{0307}stanbul"), "istanbul");
        assert_eq!(normalize_tag("#istanbul"), "istanbul");
        assert_eq!(normalize_tag("#ışık"), "ışık");
        assert_eq!(normalize_tag("#Ideas"), "ideas");
        assert_eq!(tag_search_key("#Işık"), tag_search_key("#ışık"));
        assert_eq!(tag_search_key("#İstanbul"), tag_search_key("#istanbul"));
    }

    #[test]
    fn builds_safe_fts5_queries_from_adversarial_input() {
        assert_eq!(build_fts5_query("   "), None);
        assert_eq!(build_fts5_query(r#"*** """ ::: ---"#), None);
        assert_eq!(
            build_fts5_query("NOT OR AND NEAR title:İstanbul"),
            Some(r#""not"* "or"* "and"* "near"* "title"* "istanbul"*"#.to_string())
        );
        assert_eq!(
            build_fts5_query("Işık-notu (2026)"),
            Some(r#""isik"* "notu"* "2026"*"#.to_string())
        );
    }
}
