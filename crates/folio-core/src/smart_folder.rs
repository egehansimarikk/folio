use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::CoreError;
use crate::model::FolderId;
use crate::text::normalize_tag;

/// Current serialized schema version for [`SmartFolderRules`].
pub const SMART_FOLDER_RULES_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SmartFolderId(pub Uuid);

impl SmartFolderId {
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for SmartFolderId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SmartFolderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for SmartFolderId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Uuid::parse_str(s)?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    #[default]
    All,
    Any,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagMatchOp {
    #[default]
    Any,
    All,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateField {
    Created,
    #[default]
    Edited,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SmartFolderRule {
    Tags {
        op: TagMatchOp,
        tags: Vec<String>,
    },
    HasChecklist {
        value: bool,
    },
    HasAttachments {
        value: bool,
    },
    IsPinned {
        value: bool,
    },
    WithinDays {
        field: DateField,
        days: u32,
    },
    FolderScope {
        folder_id: FolderId,
        #[serde(default)]
        include_subfolders: bool,
    },
    SearchText {
        query: String,
    },
}

/// Versioned, structured rule set stored as JSON inside `smart_folders.rules_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmartFolderRules {
    pub version: u32,
    #[serde(default)]
    pub match_mode: MatchMode,
    #[serde(default)]
    pub rules: Vec<SmartFolderRule>,
}

impl Default for SmartFolderRules {
    fn default() -> Self {
        Self {
            version: SMART_FOLDER_RULES_VERSION,
            match_mode: MatchMode::All,
            rules: Vec::new(),
        }
    }
}

impl SmartFolderRules {
    pub fn new(match_mode: MatchMode, rules: Vec<SmartFolderRule>) -> Self {
        let mut set = Self {
            version: SMART_FOLDER_RULES_VERSION,
            match_mode,
            rules,
        };
        set.normalize();
        set
    }

    /// Normalizes tags (Turkish/Unicode-safe, deduplicated), clamps day windows to `>= 1`,
    /// and removes empty tag/search rules.
    pub fn normalize(&mut self) {
        self.rules.retain_mut(|rule| match rule {
            SmartFolderRule::Tags { tags, .. } => {
                let mut seen = HashSet::new();
                let mut clean = Vec::with_capacity(tags.len());
                for raw in tags.drain(..) {
                    let stripped = raw.trim().trim_start_matches('#');
                    let norm = normalize_tag(stripped);
                    if !norm.is_empty() && seen.insert(norm.clone()) {
                        clean.push(norm);
                    }
                }
                *tags = clean;
                !tags.is_empty()
            }
            SmartFolderRule::WithinDays { days, .. } => {
                *days = (*days).clamp(1, 36500);
                true
            }
            SmartFolderRule::SearchText { query } => {
                let trimmed = query.trim().to_string();
                *query = trimmed;
                !query.is_empty()
            }
            SmartFolderRule::HasChecklist { .. }
            | SmartFolderRule::HasAttachments { .. }
            | SmartFolderRule::IsPinned { .. }
            | SmartFolderRule::FolderScope { .. } => true,
        });
    }

    pub fn to_json(&self) -> Result<String, CoreError> {
        let mut normalized = self.clone();
        normalized.version = SMART_FOLDER_RULES_VERSION;
        normalized.normalize();
        Ok(serde_json::to_string(&normalized)?)
    }

    pub fn from_json(json: &str) -> Result<Self, CoreError> {
        let mut parsed: Self = serde_json::from_str(json)?;
        if parsed.version == 0 || parsed.version > SMART_FOLDER_RULES_VERSION {
            return Err(CoreError::UnsupportedSchemaVersion {
                found: parsed.version,
                supported: SMART_FOLDER_RULES_VERSION,
            });
        }
        parsed.normalize();
        Ok(parsed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmartFolder {
    pub id: SmartFolderId,
    pub name: String,
    pub rules: SmartFolderRules,
    pub sort_order: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartFolderSummary {
    pub folder: SmartFolder,
    pub note_count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_folder_rules_roundtrip_and_normalize_turkish_tags() {
        let folder_id = FolderId::new();
        let rules = SmartFolderRules::new(
            MatchMode::All,
            vec![
                SmartFolderRule::Tags {
                    op: TagMatchOp::Any,
                    tags: vec![
                        "#Işık".to_string(),
                        "işık".to_string(),
                        "#İŞ".to_string(),
                        "   ".to_string(),
                    ],
                },
                SmartFolderRule::HasChecklist { value: true },
                SmartFolderRule::HasAttachments { value: false },
                SmartFolderRule::IsPinned { value: true },
                SmartFolderRule::WithinDays {
                    field: DateField::Edited,
                    days: 0,
                },
                SmartFolderRule::FolderScope {
                    folder_id,
                    include_subfolders: true,
                },
                SmartFolderRule::SearchText {
                    query: "  İstanbul  ".to_string(),
                },
                SmartFolderRule::SearchText {
                    query: "   ".to_string(),
                },
            ],
        );

        let json = rules.to_json().unwrap();
        let decoded = SmartFolderRules::from_json(&json).unwrap();
        assert_eq!(decoded.version, SMART_FOLDER_RULES_VERSION);
        assert_eq!(decoded.match_mode, MatchMode::All);
        assert_eq!(decoded.rules.len(), 7);

        match &decoded.rules[0] {
            SmartFolderRule::Tags { op, tags } => {
                assert_eq!(*op, TagMatchOp::Any);
                assert_eq!(tags, &vec!["işık".to_string(), "iş".to_string()]);
            }
            other => panic!("expected Tags rule, got {other:?}"),
        }
        assert!(matches!(
            decoded.rules[4],
            SmartFolderRule::WithinDays {
                field: DateField::Edited,
                days: 1
            }
        ));
        assert!(matches!(
            &decoded.rules[6],
            SmartFolderRule::SearchText { query } if query == "İstanbul"
        ));
    }

    #[test]
    fn rejects_unsupported_smart_folder_version() {
        let err = SmartFolderRules::from_json(r#"{"version":99,"match_mode":"all","rules":[]}"#)
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::UnsupportedSchemaVersion {
                found: 99,
                supported: 1
            }
        ));
    }
}
