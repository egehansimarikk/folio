use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use uuid::Uuid;

use crate::error::StorageError;

/// Canonical XDG directory layout for Folio.
#[derive(Debug, Clone)]
pub struct StoragePaths {
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub db_path: PathBuf,
    pub blobs_dir: PathBuf,
    pub config_path: PathBuf,
    pub thumbs_dir: PathBuf,
}

impl StoragePaths {
    /// Resolves standard Linux XDG directories:
    /// - Data:   `$XDG_DATA_HOME/folio` (`~/.local/share/folio`)
    /// - Config: `$XDG_CONFIG_HOME/folio` (`~/.config/folio`)
    /// - Cache:  `$XDG_CACHE_HOME/folio` (`~/.cache/folio`)
    pub fn xdg() -> Result<Self, StorageError> {
        let proj = ProjectDirs::from("", "", "folio").ok_or(StorageError::MissingHomeDir)?;
        let data_dir = proj.data_local_dir().to_path_buf();
        let config_dir = proj.config_dir().to_path_buf();
        let cache_dir = proj.cache_dir().to_path_buf();

        Ok(Self::from_dirs(data_dir, config_dir, cache_dir))
    }

    /// Creates an isolated path set rooted under `root` (for tests or portable runs).
    pub fn from_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        Self::from_dirs(root.join("data"), root.join("config"), root.join("cache"))
    }

    fn from_dirs(data_dir: PathBuf, config_dir: PathBuf, cache_dir: PathBuf) -> Self {
        let db_path = data_dir.join("folio.db");
        let blobs_dir = data_dir.join("blobs");
        let config_path = config_dir.join("config.toml");
        let thumbs_dir = cache_dir.join("thumbs");
        Self {
            data_dir,
            config_dir,
            cache_dir,
            db_path,
            blobs_dir,
            config_path,
            thumbs_dir,
        }
    }

    /// Ensures all Folio directories exist with restrictive `0700` permissions.
    pub fn ensure_directories(&self) -> Result<(), StorageError> {
        for dir in [
            &self.data_dir,
            &self.config_dir,
            &self.cache_dir,
            &self.blobs_dir,
            &self.thumbs_dir,
        ] {
            ensure_private_dir(dir)?;
        }
        Ok(())
    }

    /// Enforces `0600` permissions on the SQLite database and its WAL/SHM sidecars if present.
    pub fn enforce_db_permissions(&self) -> Result<(), StorageError> {
        let mut wal_os = self.db_path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_path = PathBuf::from(wal_os);

        let mut shm_os = self.db_path.as_os_str().to_os_string();
        shm_os.push("-shm");
        let shm_path = PathBuf::from(shm_os);

        for path in [&self.db_path, &wal_path, &shm_path] {
            if path.exists() {
                enforce_private_file_permissions(path)?;
            }
        }
        Ok(())
    }
}

/// Ensures `dir` exists and has `0700` permissions on Unix.
pub fn ensure_private_dir(dir: &Path) -> Result<(), StorageError> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Enforces `0600` (owner read/write only) on an existing file.
pub fn enforce_private_file_permissions(path: &Path) -> Result<(), StorageError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Atomically writes `bytes` to `path` with `0600` permissions via sibling temp file + `fsync` + `rename`.
pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    let parent = path.parent().ok_or_else(|| {
        StorageError::InvalidOperation(format!("path has no parent directory: {}", path.display()))
    })?;
    ensure_private_dir(parent)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("folio");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", Uuid::now_v7()));

    let write_res = (|| -> Result<(), StorageError> {
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut tmp_file = opts.open(&tmp_path)?;
        tmp_file.write_all(bytes)?;
        tmp_file.sync_all()?;
        drop(tmp_file);

        fs::rename(&tmp_path, path)?;
        enforce_private_file_permissions(path)?;

        // Sync parent directory so the rename is crash-durable.
        if let Ok(dir_handle) = File::open(parent) {
            let _ = dir_handle.sync_all();
        }
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}
