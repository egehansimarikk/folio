use serde::{Deserialize, Serialize};

use crate::model::SortOrder;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
}

impl ThemeMode {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    #[must_use]
    pub fn toggle(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub theme: ThemeMode,
    pub sidebar_collapsed: bool,
    pub sort_order: SortOrder,
    pub show_word_count: bool,
    pub auto_lock_minutes: u32,
    pub auto_sort_checked: bool,
    pub link_previews_enabled: bool,
    pub check_updates_enabled: bool,
    pub dismissed_update_version: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Light,
            sidebar_collapsed: false,
            sort_order: SortOrder::DateEdited,
            show_word_count: true,
            auto_lock_minutes: 5,
            auto_sort_checked: false,
            link_previews_enabled: false,
            check_updates_enabled: true,
            dismissed_update_version: None,
        }
    }
}
