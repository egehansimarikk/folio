use crate::text::fold_for_search;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickSwitcherKind {
    Note,
    Folder,
    SmartFolder,
    Tag,
    Action,
}

impl QuickSwitcherKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Folder => "folder",
            Self::SmartFolder => "smart_folder",
            Self::Tag => "tag",
            Self::Action => "action",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickActionId {
    NewNote,
    NewFolder,
    NewSmartFolder,
    ToggleTheme,
    ToggleSidebar,
    EmptyTrash,
}

impl QuickActionId {
    pub fn id(self) -> &'static str {
        match self {
            Self::NewNote => "action:new_note",
            Self::NewFolder => "action:new_folder",
            Self::NewSmartFolder => "action:new_smart_folder",
            Self::ToggleTheme => "action:toggle_theme",
            Self::ToggleSidebar => "action:toggle_sidebar",
            Self::EmptyTrash => "action:empty_trash",
        }
    }

    pub fn from_item_id(raw: &str) -> Option<Self> {
        match raw {
            "action:new_note" => Some(Self::NewNote),
            "action:new_folder" => Some(Self::NewFolder),
            "action:new_smart_folder" => Some(Self::NewSmartFolder),
            "action:toggle_theme" => Some(Self::ToggleTheme),
            "action:toggle_sidebar" => Some(Self::ToggleSidebar),
            "action:empty_trash" => Some(Self::EmptyTrash),
            _ => None,
        }
    }

    pub fn all() -> &'static [Self] {
        &[
            Self::NewNote,
            Self::NewFolder,
            Self::NewSmartFolder,
            Self::ToggleTheme,
            Self::ToggleSidebar,
            Self::EmptyTrash,
        ]
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::NewNote => "New Note",
            Self::NewFolder => "New Folder",
            Self::NewSmartFolder => "New Smart Folder",
            Self::ToggleTheme => "Toggle Theme",
            Self::ToggleSidebar => "Toggle Sidebar",
            Self::EmptyTrash => "Empty Trash",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::NewNote => "Create a blank note (Ctrl+N)",
            Self::NewFolder => "Add a folder to organize notes (Ctrl+Shift+N)",
            Self::NewSmartFolder => "Create a dynamic rule-based collection",
            Self::ToggleTheme => "Switch between Light and Dark mode",
            Self::ToggleSidebar => "Show or hide the sidebar (Ctrl+\\)",
            Self::EmptyTrash => "Permanently erase notes in Recently Deleted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickSwitcherItem {
    pub id: String,
    pub kind: QuickSwitcherKind,
    pub title: String,
    pub subtitle: String,
    pub badge: String,
    pub search_extra: String,
}

/// Turkish/Unicode-safe fuzzy match score using [`fold_for_search`].
///
/// Higher is better: exact > prefix > word-boundary > contiguous substring > ordered subsequence.
pub fn fuzzy_match_score(query: &str, target: &str) -> Option<i32> {
    let q = fold_for_search(query.trim());
    if q.is_empty() {
        return Some(0);
    }
    let t = fold_for_search(target);
    if t.is_empty() {
        return None;
    }

    if t == q {
        return Some(10_000);
    }
    if t.starts_with(&q) {
        let len_penalty = (t.chars().count().saturating_sub(q.chars().count())) as i32;
        return Some(8_000 - len_penalty.min(500));
    }
    if let Some(pos) = t.find(&q) {
        let boundary_bonus = if pos == 0
            || t[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_alphanumeric())
        {
            1_500
        } else {
            0
        };
        let char_pos = t[..pos].chars().count() as i32;
        return Some(5_000 + boundary_bonus - char_pos.min(400));
    }

    // Ordered subsequence scoring with consecutive-match bonus and gap penalty.
    let q_chars: Vec<char> = q.chars().collect();
    let t_chars: Vec<char> = t.chars().collect();
    let mut qi = 0usize;
    let mut score = 1_200i32;
    let mut prev_match: Option<usize> = None;

    for (ti, &ch) in t_chars.iter().enumerate() {
        if qi < q_chars.len() && ch == q_chars[qi] {
            if let Some(prev) = prev_match {
                let gap = (ti - prev - 1) as i32;
                if gap == 0 {
                    score += 80;
                } else {
                    score -= gap.min(20) * 6;
                }
            } else {
                score -= (ti as i32).min(40) * 3;
            }
            if ti == 0 || !t_chars[ti - 1].is_alphanumeric() {
                score += 65;
            }
            prev_match = Some(ti);
            qi += 1;
        }
    }

    if qi == q_chars.len() {
        Some(score.max(1))
    } else {
        None
    }
}

/// Ranks Quick Switcher items with Turkish/Unicode-safe fuzzy scoring.
///
/// Prefixing the query with `#` boosts tags; prefixing with `>` boosts quick actions.
pub fn rank_quick_switcher_items<'a>(
    raw_query: &str,
    items: &'a [QuickSwitcherItem],
    limit: usize,
) -> Vec<&'a QuickSwitcherItem> {
    let trimmed = raw_query.trim();
    if trimmed.is_empty() {
        // Curated initial view: recent notes first, then smart folders/folders/tags, then actions.
        let mut out: Vec<&'a QuickSwitcherItem> = Vec::with_capacity(limit);
        let mut push_kind = |kind: QuickSwitcherKind, max_n: usize| {
            for item in items.iter().filter(|i| i.kind == kind).take(max_n) {
                if out.len() >= limit {
                    break;
                }
                out.push(item);
            }
        };
        push_kind(QuickSwitcherKind::Note, 6);
        push_kind(QuickSwitcherKind::SmartFolder, 3);
        push_kind(QuickSwitcherKind::Folder, 3);
        push_kind(QuickSwitcherKind::Tag, 3);
        push_kind(QuickSwitcherKind::Action, 6);
        return out;
    }

    let (tag_mode, action_mode, needle) = if let Some(rest) = trimmed.strip_prefix('#') {
        (true, false, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix('>') {
        (false, true, rest.trim())
    } else {
        (false, false, trimmed)
    };

    let mut scored: Vec<(i32, usize, &'a QuickSwitcherItem)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let base_score = if needle.is_empty() {
            if (tag_mode && item.kind == QuickSwitcherKind::Tag)
                || (action_mode && item.kind == QuickSwitcherKind::Action)
            {
                Some(2_000)
            } else {
                None
            }
        } else {
            let title_score = fuzzy_match_score(needle, &item.title);
            let sub_score = fuzzy_match_score(needle, &item.subtitle).map(|s| s / 2);
            let extra_score = fuzzy_match_score(needle, &item.search_extra).map(|s| (s * 2) / 3);
            let badge_score = fuzzy_match_score(needle, &item.badge).map(|s| s / 2);
            [title_score, sub_score, extra_score, badge_score]
                .into_iter()
                .flatten()
                .max()
        };

        let Some(mut score) = base_score else {
            continue;
        };

        if tag_mode {
            if item.kind == QuickSwitcherKind::Tag {
                score += 4_000;
            } else {
                score -= 2_000;
            }
        } else if action_mode {
            if item.kind == QuickSwitcherKind::Action {
                score += 4_000;
            } else {
                score -= 2_000;
            }
        } else {
            score += match item.kind {
                QuickSwitcherKind::Note => 120,
                QuickSwitcherKind::SmartFolder => 90,
                QuickSwitcherKind::Folder => 80,
                QuickSwitcherKind::Tag => 70,
                QuickSwitcherKind::Action => 60,
            };
        }

        if score > 0 {
            scored.push((score, idx, item));
        }
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, item)| item)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_items() -> Vec<QuickSwitcherItem> {
        vec![
            QuickSwitcherItem {
                id: "n1".into(),
                kind: QuickSwitcherKind::Note,
                title: "İstanbul Gezisi".into(),
                subtitle: "Işık ve fotoğraf planı".into(),
                badge: "Seyahat".into(),
                search_extra: "gezi".into(),
            },
            QuickSwitcherItem {
                id: "n2".into(),
                kind: QuickSwitcherKind::Note,
                title: "Alışveriş Listesi".into(),
                subtitle: "Süt, ekmek, peynir".into(),
                badge: String::new(),
                search_extra: String::new(),
            },
            QuickSwitcherItem {
                id: "t1".into(),
                kind: QuickSwitcherKind::Tag,
                title: "#ışık".into(),
                subtitle: "2 notes".into(),
                badge: "Tag".into(),
                search_extra: "isik".into(),
            },
            QuickSwitcherItem {
                id: "a1".into(),
                kind: QuickSwitcherKind::Action,
                title: "Toggle Theme".into(),
                subtitle: "Switch between Light and Dark mode".into(),
                badge: "Action".into(),
                search_extra: String::new(),
            },
            QuickSwitcherItem {
                id: "a2".into(),
                kind: QuickSwitcherKind::Action,
                title: "New Note".into(),
                subtitle: "Create a blank note".into(),
                badge: "Action".into(),
                search_extra: String::new(),
            },
        ]
    }

    #[test]
    fn turkish_fuzzy_ranking_and_specificity_order() {
        let exact = fuzzy_match_score("isik", "ışık").unwrap();
        let prefix = fuzzy_match_score("isik", "ışık hızında").unwrap();
        let subseq = fuzzy_match_score("isk", "ışık hızında").unwrap();
        assert!(exact > prefix);
        assert!(prefix > subseq);
        assert!(fuzzy_match_score("istanbl", "İstanbul Gezisi").is_some());
        assert!(fuzzy_match_score("xyz", "İstanbul Gezisi").is_none());
    }

    #[test]
    fn tag_and_action_prefixes_boost_matching_kinds() {
        let items = sample_items();

        let tag_hits = rank_quick_switcher_items("#isik", &items, 10);
        assert_eq!(tag_hits[0].id, "t1");

        let action_hits = rank_quick_switcher_items(">theme", &items, 10);
        assert_eq!(action_hits[0].id, "a1");

        let note_hits = rank_quick_switcher_items("istanbul", &items, 10);
        assert_eq!(note_hits[0].id, "n1");
    }
}
