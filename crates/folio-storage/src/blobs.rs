use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use folio_core::{AttachmentId, is_image_mime};
use image::imageops::FilterType;
use image::{ImageFormat, ImageReader, Limits, RgbaImage};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::StorageError;
use crate::paths::{
    StoragePaths, atomic_write_private, enforce_private_file_permissions, ensure_private_dir,
};

/// Hard cap on a single attachment file size (100 MiB).
pub const MAX_ATTACHMENT_BYTES: u64 = 100 * 1024 * 1024;
/// Maximum edge length (pixels) for cached inline image thumbnails.
pub const THUMB_MAX_DIM: u32 = 1480;
/// Maximum edge length (pixels) for in-window Lightbox image rendering.
pub const LIGHTBOX_MAX_DIM: u32 = 2560;
/// Maximum memory allocation allowed during image decoding (256 MiB).
const MAX_IMAGE_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

/// Decoded straight RGBA8 image pixels returned to the editor canvas or Lightbox.
#[derive(Debug, Clone)]
pub struct DecodedImageRgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Content-addressed local blob store rooted at `~/.local/share/folio/blobs/<xx>/<sha256>`.
///
/// All blobs and cached thumbnails are written atomically with restrictive `0600` permissions
/// inside `0700` shard directories.
#[derive(Debug, Clone)]
pub struct BlobStore {
    paths: StoragePaths,
}

impl BlobStore {
    pub fn new(paths: StoragePaths) -> Self {
        Self { paths }
    }

    /// Returns the validated shard path `blobs_dir/<sha[0..2]>/<sha256>`.
    pub fn blob_path(&self, sha256: &str) -> Result<PathBuf, StorageError> {
        validate_sha256_hex(sha256)?;
        Ok(self.paths.blobs_dir.join(&sha256[0..2]).join(sha256))
    }

    /// Returns the validated thumbnail cache path `thumbs_dir/<sha256>.png`.
    pub fn thumb_path(&self, sha256: &str) -> Result<PathBuf, StorageError> {
        validate_sha256_hex(sha256)?;
        Ok(self.paths.thumbs_dir.join(format!("{sha256}.png")))
    }

    /// Persists `bytes` into the content-addressed store, deduplicating identical payloads.
    /// Returns `(sha256_hex, byte_size)`.
    pub fn put_bytes(&self, bytes: &[u8]) -> Result<(String, u64), StorageError> {
        let size = bytes.len() as u64;
        if size > MAX_ATTACHMENT_BYTES {
            return Err(StorageError::InvalidOperation(format!(
                "attachment exceeds maximum allowed size ({} MiB)",
                MAX_ATTACHMENT_BYTES / (1024 * 1024)
            )));
        }

        let sha = sha256_hex(&Sha256::digest(bytes));
        let dest = self.blob_path(&sha)?;
        if dest.exists() {
            enforce_private_file_permissions(&dest)?;
            return Ok((sha, size));
        }

        atomic_write_private(&dest, bytes)?;
        Ok((sha, size))
    }

    /// Streams `source` into the content-addressed store atomically using a temp file + `fsync` +
    /// `rename`, deduplicating identical SHA-256 content.
    pub fn put_file(&self, source: &Path) -> Result<(String, u64), StorageError> {
        let meta = fs::metadata(source)?;
        if !meta.is_file() {
            return Err(StorageError::InvalidOperation(format!(
                "attachment source is not a regular file: {}",
                source.display()
            )));
        }
        if meta.len() > MAX_ATTACHMENT_BYTES {
            return Err(StorageError::InvalidOperation(format!(
                "attachment exceeds maximum allowed size ({} MiB)",
                MAX_ATTACHMENT_BYTES / (1024 * 1024)
            )));
        }

        ensure_private_dir(&self.paths.blobs_dir)?;
        let tmp_path = self
            .paths
            .blobs_dir
            .join(format!(".ingest.tmp.{}", Uuid::now_v7()));

        let res = (|| -> Result<(String, u64), StorageError> {
            let mut reader = File::open(source)?;
            let mut opts = OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut writer = opts.open(&tmp_path)?;
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 64 * 1024];
            let mut total = 0u64;

            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                total += n as u64;
                if total > MAX_ATTACHMENT_BYTES {
                    return Err(StorageError::InvalidOperation(format!(
                        "attachment exceeds maximum allowed size ({} MiB)",
                        MAX_ATTACHMENT_BYTES / (1024 * 1024)
                    )));
                }
                hasher.update(&buf[..n]);
                writer.write_all(&buf[..n])?;
            }
            writer.sync_all()?;
            drop(writer);

            let sha = sha256_hex(&hasher.finalize());
            let dest = self.blob_path(&sha)?;
            if dest.exists() {
                let _ = fs::remove_file(&tmp_path);
                enforce_private_file_permissions(&dest)?;
                return Ok((sha, total));
            }

            let shard_dir = dest.parent().expect("blob path has shard parent");
            ensure_private_dir(shard_dir)?;
            fs::rename(&tmp_path, &dest)?;
            enforce_private_file_permissions(&dest)?;
            if let Ok(dir_handle) = File::open(shard_dir) {
                let _ = dir_handle.sync_all();
            }
            Ok((sha, total))
        })();

        if res.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        res
    }

    /// Reads the raw bytes of a stored blob.
    pub fn read_blob(&self, sha256: &str) -> Result<Vec<u8>, StorageError> {
        let path = self.blob_path(sha256)?;
        Ok(fs::read(path)?)
    }

    /// Ensures a downscaled PNG thumbnail exists in `thumbs_dir` strictly for an **unlocked**
    /// image attachment, returning `(orig_width, orig_height, thumb_rgba)`.
    pub fn ensure_thumbnail_for_unlocked(
        &self,
        sha256: &str,
        mime_type: &str,
    ) -> Result<Option<(u32, u32, DecodedImageRgba)>, StorageError> {
        if !is_image_mime(mime_type) {
            return Ok(None);
        }

        let blob_path = self.blob_path(sha256)?;
        let thumb_path = self.thumb_path(sha256)?;
        let orig_img = decode_image_path(&blob_path)?;
        let orig_w = orig_img.width();
        let orig_h = orig_img.height();

        if thumb_path.exists()
            && let Ok(cached) = decode_image_path(&thumb_path)
        {
            enforce_private_file_permissions(&thumb_path)?;
            let rgba = cached.to_rgba8();
            return Ok(Some((
                orig_w,
                orig_h,
                DecodedImageRgba {
                    width: rgba.width(),
                    height: rgba.height(),
                    rgba: rgba.into_raw(),
                },
            )));
        }

        let thumb = if orig_w > THUMB_MAX_DIM || orig_h > THUMB_MAX_DIM {
            orig_img.resize(THUMB_MAX_DIM, THUMB_MAX_DIM, FilterType::Triangle)
        } else {
            orig_img
        };
        let rgba = thumb.to_rgba8();
        let mut png_bytes = Vec::new();
        thumb
            .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .map_err(|e| StorageError::InvalidOperation(format!("failed to encode thumbnail: {e}")))?;
        atomic_write_private(&thumb_path, &png_bytes)?;

        Ok(Some((
            orig_w,
            orig_h,
            DecodedImageRgba {
                width: rgba.width(),
                height: rgba.height(),
                rgba: rgba.into_raw(),
            },
        )))
    }

    /// Decodes a stored image for the in-window Lightbox viewer (capped at [`LIGHTBOX_MAX_DIM`]).
    pub fn decode_full_image(&self, sha256: &str) -> Result<DecodedImageRgba, StorageError> {
        let blob_path = self.blob_path(sha256)?;
        let img = decode_image_path(&blob_path)?;
        let fitted = if img.width() > LIGHTBOX_MAX_DIM || img.height() > LIGHTBOX_MAX_DIM {
            img.resize(LIGHTBOX_MAX_DIM, LIGHTBOX_MAX_DIM, FilterType::Triangle)
        } else {
            img
        };
        let rgba = fitted.to_rgba8();
        Ok(DecodedImageRgba {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        })
    }

    /// Writes a `0600` temporary copy preserving the sanitized original filename and extension
    /// so `xdg-open` launches the right desktop handler.
    pub fn prepare_external_open_copy(
        &self,
        attachment_id: AttachmentId,
        sha256: &str,
        filename: &str,
    ) -> Result<PathBuf, StorageError> {
        let bytes = self.read_blob(sha256)?;
        let dir = self
            .paths
            .cache_dir
            .join("open")
            .join(attachment_id.to_string());
        ensure_private_dir(&dir)?;
        let safe_name = sanitize_filename(filename);
        let target = dir.join(safe_name);
        atomic_write_private(&target, &bytes)?;
        Ok(target)
    }

    /// Exports a stored blob to a user-chosen filesystem path.
    pub fn export_blob_to_path(&self, sha256: &str, dest: &Path) -> Result<(), StorageError> {
        let bytes = self.read_blob(sha256)?;
        let mut file = File::create(dest)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    }

    /// Deletes any blobs, empty shard directories, and cached thumbnails whose SHA-256 hash is
    /// not in `referenced_shas`. Returns the number of removed files.
    pub fn gc_unreferenced(&self, referenced_shas: &HashSet<String>) -> Result<usize, StorageError> {
        let mut removed = 0usize;

        if self.paths.blobs_dir.exists() {
            for shard_entry in fs::read_dir(&self.paths.blobs_dir)? {
                let shard_entry = shard_entry?;
                let shard_path = shard_entry.path();
                if !shard_path.is_dir() {
                    continue;
                }
                let mut remaining = 0usize;
                for blob_entry in fs::read_dir(&shard_path)? {
                    let blob_entry = blob_entry?;
                    let blob_path = blob_entry.path();
                    if !blob_path.is_file() {
                        remaining += 1;
                        continue;
                    }
                    let name = blob_entry.file_name();
                    let name_str = name.to_string_lossy();
                    if name_str.starts_with('.') {
                        continue;
                    }
                    if referenced_shas.contains(name_str.as_ref()) {
                        remaining += 1;
                    } else if fs::remove_file(&blob_path).is_ok() {
                        removed += 1;
                    }
                }
                if remaining == 0 {
                    let _ = fs::remove_dir(&shard_path);
                }
            }
        }

        if self.paths.thumbs_dir.exists() {
            for entry in fs::read_dir(&self.paths.thumbs_dir)? {
                let entry = entry?;
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if stem.starts_with('.') {
                    continue;
                }
                if !referenced_shas.contains(stem) && fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            }
        }

        Ok(removed)
    }
}

/// Encodes a straight RGBA8 clipboard image buffer into PNG bytes.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: Vec<u8>) -> Result<Vec<u8>, StorageError> {
    let img = RgbaImage::from_raw(width, height, rgba).ok_or_else(|| {
        StorageError::InvalidOperation("invalid clipboard RGBA image dimensions".to_string())
    })?;
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .map_err(|e| StorageError::InvalidOperation(format!("failed to encode PNG: {e}")))?;
    Ok(out)
}

/// Infers a MIME type from magic bytes first, falling back to the file extension.
pub fn infer_mime_type(filename: &str, sample: &[u8]) -> String {
    if sample.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return "image/png".to_string();
    }
    if sample.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg".to_string();
    }
    if sample.starts_with(b"GIF87a") || sample.starts_with(b"GIF89a") {
        return "image/gif".to_string();
    }
    if sample.len() >= 12 && &sample[0..4] == b"RIFF" && &sample[8..12] == b"WEBP" {
        return "image/webp".to_string();
    }
    if sample.starts_with(b"%PDF-") {
        return "application/pdf".to_string();
    }
    if sample.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
        return "application/zip".to_string();
    }
    if sample.starts_with(&[0x1F, 0x8B]) {
        return "application/gzip".to_string();
    }

    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map_or_default(str::to_ascii_lowercase);

    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "csv" => "text/csv",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "gz" | "tgz" => "application/gzip",
        _ => "application/octet-stream",
    }
    .to_string()
}

pub(crate) fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "attachment".to_string()
    } else {
        trimmed.to_string()
    }
}

fn decode_image_path(path: &Path) -> Result<image::DynamicImage, StorageError> {
    let mut reader = ImageReader::open(path)?
        .with_guessed_format()
        .map_err(|e| StorageError::InvalidOperation(format!("failed to detect image format: {e}")))?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_IMAGE_DECODE_ALLOC);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|e| StorageError::InvalidOperation(format!("failed to decode image: {e}")))
}

fn validate_sha256_hex(sha256: &str) -> Result<(), StorageError> {
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(StorageError::InvalidOperation(format!(
            "invalid SHA-256 digest: {sha256}"
        )));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
