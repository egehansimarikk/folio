use std::fs;
use std::path::Path;

use folio_core::AppConfig;

use crate::error::StorageError;
use crate::paths::atomic_write_private;

/// Loads Folio configuration from `path`, returning defaults if it does not exist yet.
pub fn load_config(path: &Path) -> Result<AppConfig, StorageError> {
    if !path.exists() {
        return Ok(AppConfig::default());
    }
    let raw = fs::read_to_string(path)?;
    let cfg: AppConfig = toml::from_str(&raw)?;
    Ok(cfg)
}

/// Atomically persists Folio configuration with `0600` permissions.
pub fn save_config(path: &Path, config: &AppConfig) -> Result<(), StorageError> {
    let serialized = toml::to_string_pretty(config)?;
    atomic_write_private(path, serialized.as_bytes())
}

#[cfg(test)]
mod tests {
    use folio_core::{SortOrder, ThemeMode};
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn config_roundtrips_atomically_with_0600_permissions() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config").join("config.toml");

        let default_loaded = load_config(&cfg_path).unwrap();
        assert_eq!(default_loaded, AppConfig::default());

        let updated = AppConfig {
            theme: ThemeMode::Dark,
            sidebar_collapsed: true,
            sort_order: SortOrder::Title,
            show_word_count: false,
            auto_lock_minutes: 15,
            auto_sort_checked: true,
            link_previews_enabled: false,
            check_updates_enabled: false,
            dismissed_update_version: Some("v0.2.0".to_string()),
        };
        save_config(&cfg_path, &updated).unwrap();

        let reloaded = load_config(&cfg_path).unwrap();
        assert_eq!(reloaded, updated);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
