use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Datelike, Duration, FixedOffset, Local, Timelike, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::document::Document;
use crate::error::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NoteId(pub Uuid);

impl NoteId {
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for NoteId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for NoteId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for NoteId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Uuid::parse_str(s)?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FolderId(pub Uuid);

impl FolderId {
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for FolderId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for FolderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for FolderId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Uuid::parse_str(s)?))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: FolderId,
    pub parent_id: Option<FolderId>,
    pub name: String,
    pub sort_order: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
}

/// Flattened folder row ready for hierarchical sidebar display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderTreeItem {
    pub folder: Folder,
    pub depth: usize,
    pub note_count: usize,
    pub has_children: bool,
}

/// Lightweight note projection for middle-pane lists and search results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteSummary {
    pub id: NoteId,
    pub folder_id: Option<FolderId>,
    pub folder_name: Option<String>,
    pub title: String,
    pub snippet: String,
    pub is_locked: bool,
    pub is_pinned: bool,
    pub has_checklist: bool,
    pub has_attachments: bool,
    pub word_count: usize,
    pub char_count: usize,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
}

/// Full note record loaded into the editor canvas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub id: NoteId,
    pub folder_id: Option<FolderId>,
    pub title: String,
    pub snippet: String,
    pub document: Option<Document>,
    pub is_locked: bool,
    pub is_pinned: bool,
    pub has_checklist: bool,
    pub has_attachments: bool,
    pub word_count: usize,
    pub char_count: usize,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    #[default]
    DateEdited,
    DateCreated,
    Title,
}

impl SortOrder {
    pub fn as_index(self) -> i32 {
        match self {
            Self::DateEdited => 0,
            Self::DateCreated => 1,
            Self::Title => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::DateCreated,
            2 => Self::Title,
            _ => Self::DateEdited,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::DateEdited => "Date Edited",
            Self::DateCreated => "Date Created",
            Self::Title => "Title",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CollectionFilter {
    #[default]
    AllNotes,
    Pinned,
    RecentlyDeleted,
    Folder(FolderId),
    SmartFolder(crate::smart_folder::SmartFolderId),
    Tag(String),
}

/// Active tag projection with non-deleted unlocked note count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagInfo {
    pub name_norm: String,
    pub display_name: String,
    pub note_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SidebarCounts {
    pub all_notes: usize,
    pub pinned: usize,
    pub recently_deleted: usize,
}

/// Classifies a note into an Apple-Notes-style section header (`Pinned`, `Today`,
/// `Previous 7 Days`, `Previous 30 Days`, or `Month Year`).
pub fn classify_note_group(
    note: &NoteSummary,
    now_utc: DateTime<Utc>,
    sort_order: SortOrder,
    in_recently_deleted: bool,
) -> String {
    let offset = *Local::now().offset();
    classify_note_group_with_offset(note, now_utc, sort_order, in_recently_deleted, offset)
}

/// Deterministic variant of [`classify_note_group`] accepting an explicit timezone offset.
pub fn classify_note_group_with_offset(
    note: &NoteSummary,
    now_utc: DateTime<Utc>,
    sort_order: SortOrder,
    in_recently_deleted: bool,
    offset: FixedOffset,
) -> String {
    if in_recently_deleted {
        return "Recently Deleted".to_string();
    }
    if note.is_pinned {
        return "Pinned".to_string();
    }
    if sort_order == SortOrder::Title {
        return "Notes".to_string();
    }

    let reference_ts = match sort_order {
        SortOrder::DateCreated => note.created_at,
        SortOrder::DateEdited | SortOrder::Title => note.updated_at,
    };

    let local_now = now_utc.with_timezone(&offset);
    let local_ts = reference_ts.with_timezone(&offset);

    let today = local_now.date_naive();
    let note_date = local_ts.date_naive();

    if note_date >= today {
        return "Today".to_string();
    }
    if note_date >= today - Duration::days(7) {
        return "Previous 7 Days".to_string();
    }
    if note_date >= today - Duration::days(30) {
        return "Previous 30 Days".to_string();
    }

    if note_date.year() == today.year() {
        month_name(note_date.month()).to_string()
    } else {
        format!("{} {}", month_name(note_date.month()), note_date.year())
    }
}

/// Formats a note timestamp for compact middle-pane rows (`HH:MM`, `Yesterday`, weekday, or date).
pub fn format_note_timestamp(ts_utc: DateTime<Utc>, now_utc: DateTime<Utc>) -> String {
    let offset = *Local::now().offset();
    format_note_timestamp_with_offset(ts_utc, now_utc, offset)
}

/// Deterministic variant of [`format_note_timestamp`] accepting an explicit timezone offset.
pub fn format_note_timestamp_with_offset(
    ts_utc: DateTime<Utc>,
    now_utc: DateTime<Utc>,
    offset: FixedOffset,
) -> String {
    let local_now = now_utc.with_timezone(&offset);
    let local_ts = ts_utc.with_timezone(&offset);
    let today = local_now.date_naive();
    let note_date = local_ts.date_naive();

    if note_date == today {
        format!("{:02}:{:02}", local_ts.hour(), local_ts.minute())
    } else if note_date == today - Duration::days(1) {
        "Yesterday".to_string()
    } else if note_date > today - Duration::days(7) && note_date < today {
        local_ts.format("%A").to_string()
    } else {
        local_ts.format("%b %-d, %Y").to_string()
    }
}

fn month_name(month: u32) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn sample_summary(updated_at: DateTime<Utc>, is_pinned: bool) -> NoteSummary {
        NoteSummary {
            id: NoteId::new(),
            folder_id: None,
            folder_name: None,
            title: "Sample".to_string(),
            snippet: String::new(),
            is_locked: false,
            is_pinned,
            has_checklist: false,
            has_attachments: false,
            word_count: 1,
            char_count: 6,
            created_at: updated_at,
            updated_at,
            deleted_at: None,
        }
    }

    #[test]
    fn classifies_time_buckets_and_pinned_correctly() {
        let offset = FixedOffset::east_opt(0).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 23, 15, 0, 0).unwrap();

        let pinned = sample_summary(now - Duration::days(40), true);
        assert_eq!(
            classify_note_group_with_offset(&pinned, now, SortOrder::DateEdited, false, offset),
            "Pinned"
        );

        let today = sample_summary(now - Duration::hours(2), false);
        assert_eq!(
            classify_note_group_with_offset(&today, now, SortOrder::DateEdited, false, offset),
            "Today"
        );

        let week = sample_summary(now - Duration::days(4), false);
        assert_eq!(
            classify_note_group_with_offset(&week, now, SortOrder::DateEdited, false, offset),
            "Previous 7 Days"
        );

        let month = sample_summary(now - Duration::days(15), false);
        assert_eq!(
            classify_note_group_with_offset(&month, now, SortOrder::DateEdited, false, offset),
            "Previous 30 Days"
        );

        let earlier_year = sample_summary(Utc.with_ymd_and_hms(2026, 6, 10, 10, 0, 0).unwrap(), false);
        assert_eq!(
            classify_note_group_with_offset(&earlier_year, now, SortOrder::DateEdited, false, offset),
            "June"
        );

        let prev_year = sample_summary(Utc.with_ymd_and_hms(2025, 11, 2, 10, 0, 0).unwrap(), false);
        assert_eq!(
            classify_note_group_with_offset(&prev_year, now, SortOrder::DateEdited, false, offset),
            "November 2025"
        );
    }

    #[test]
    fn formats_relative_timestamps_cleanly() {
        let offset = FixedOffset::east_opt(0).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 23, 15, 30, 0).unwrap();

        assert_eq!(
            format_note_timestamp_with_offset(
                Utc.with_ymd_and_hms(2026, 12, 23, 9, 5, 0).unwrap(),
                now,
                offset
            ),
            "09:05"
        );
        assert_eq!(
            format_note_timestamp_with_offset(now - Duration::days(1), now, offset),
            "Yesterday"
        );
        assert_eq!(
            format_note_timestamp_with_offset(
                Utc.with_ymd_and_hms(2026, 10, 5, 12, 0, 0).unwrap(),
                now,
                offset
            ),
            "Oct 5, 2026"
        );
    }
}
