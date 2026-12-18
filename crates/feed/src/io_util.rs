use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const IO_CHUNK_BYTES: usize = 64 * 1024;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
fn is_reparse_point(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &Metadata) -> bool {
    false
}

/// Returns true if metadata represents a symlink or Windows reparse point (junction/mount point).
pub fn is_symlink_or_reparse(meta: &Metadata) -> bool {
    meta.file_type().is_symlink() || is_reparse_point(meta)
}

/// Read up to `max_bytes` from `reader` into a `Vec<u8>`.
/// Returns an error immediately if more than `max_bytes` are present.
pub fn read_bounded_to_vec(
    reader: &mut impl Read,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total: u64 = 0;

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("failed reading {label}: {e}"))?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| format!("{label} size overflow"))?;
        if total > max_bytes {
            return Err(format!(
                "{label} exceeds maximum allowed size of {max_bytes} bytes"
            ));
        }
        out.extend_from_slice(&buf[..n]);
    }

    Ok(out)
}

/// Stream from `reader` into a brand-new file at `dest_path`, enforcing `max_bytes`,
/// exact byte length `expected_size`, and exact SHA-256 hex digest `expected_sha256`.
/// Removes any partial `dest_path` on failure.
pub fn stream_copy_and_verify(
    reader: &mut impl Read,
    dest_path: &Path,
    expected_size: u64,
    expected_sha256: &str,
    max_bytes: u64,
    label: &str,
) -> Result<(), String> {
    if expected_size > max_bytes {
        return Err(format!(
            "{label} expected size {expected_size} exceeds maximum allowed size {max_bytes} bytes"
        ));
    }

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest_path)
        .map_err(|e| {
            format!(
                "failed to create staged file '{}': {e}",
                dest_path.display()
            )
        })?;

    let result = (|| -> Result<(), String> {
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; IO_CHUNK_BYTES];
        let mut written: u64 = 0;

        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("failed reading {label}: {e}"))?;
            if n == 0 {
                break;
            }
            written = written
                .checked_add(n as u64)
                .ok_or_else(|| format!("{label} byte count overflow"))?;
            if written > max_bytes {
                return Err(format!(
                    "{label} exceeds maximum allowed size of {max_bytes} bytes"
                ));
            }
            if written > expected_size {
                return Err(format!(
                    "{label} exceeded expected size of {expected_size} bytes"
                ));
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n]).map_err(|e| {
                format!("failed writing staged file '{}': {e}", dest_path.display())
            })?;
        }

        if written != expected_size {
            return Err(format!(
                "{label} size mismatch: got {written} bytes, expected {expected_size} bytes"
            ));
        }

        let actual_sha256 = hex::encode(hasher.finalize());
        if actual_sha256 != expected_sha256 {
            return Err(format!(
                "{label} sha256 mismatch: got {actual_sha256}, expected {expected_sha256}"
            ));
        }

        file.flush()
            .map_err(|e| format!("failed flushing staged file '{}': {e}", dest_path.display()))?;
        Ok(())
    })();

    drop(file);

    if result.is_err() {
        let _ = fs::remove_file(dest_path);
    }

    result
}

/// Stream a file from disk, computing its exact byte size and lowercase SHA-256 hex digest,
/// aborting immediately if the file exceeds `max_bytes`.
pub fn hash_and_measure_file(path: &Path, max_bytes: u64) -> Result<(u64, String), String> {
    let mut file =
        File::open(path).map_err(|e| format!("failed to open '{}': {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; IO_CHUNK_BYTES];
    let mut total: u64 = 0;

    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("failed reading '{}': {e}", path.display()))?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| format!("size overflow reading '{}'", path.display()))?;
        if total > max_bytes {
            return Err(format!(
                "file '{}' exceeds maximum allowed size of {max_bytes} bytes",
                path.display()
            ));
        }
        hasher.update(&buf[..n]);
    }

    Ok((total, hex::encode(hasher.finalize())))
}

/// Verify that `path` exists as a real directory (not a symlink/reparse point) and is contained
/// within `canonical_root` (when `canonical_root` is `Some`).
pub fn ensure_child_dir_inside(
    canonical_root: &Path,
    path: &Path,
    label: &str,
) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("failed to inspect {label} '{}': {e}", path.display()))?;
    if is_symlink_or_reparse(&meta) {
        return Err(format!(
            "{label} '{}' must not be a symlink or reparse point",
            path.display()
        ));
    }
    if !meta.file_type().is_dir() {
        return Err(format!("{label} '{}' is not a directory", path.display()));
    }
    let canonical = fs::canonicalize(path)
        .map_err(|e| format!("failed to canonicalize {label} '{}': {e}", path.display()))?;
    if !canonical.starts_with(canonical_root) {
        return Err(format!(
            "{label} '{}' escapes root directory '{}'",
            path.display(),
            canonical_root.display()
        ));
    }
    Ok(canonical)
}

/// Verify that `path` is a regular file (not a symlink/reparse point) located inside `canonical_root`.
pub fn ensure_regular_file_inside(
    canonical_root: &Path,
    path: &Path,
    label: &str,
) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("failed to inspect {label} '{}': {e}", path.display()))?;
    if is_symlink_or_reparse(&meta) {
        return Err(format!(
            "{label} '{}' must not be a symlink or reparse point",
            path.display()
        ));
    }
    if !meta.file_type().is_file() {
        return Err(format!(
            "{label} '{}' is not a regular file",
            path.display()
        ));
    }
    let canonical = fs::canonicalize(path)
        .map_err(|e| format!("failed to canonicalize {label} '{}': {e}", path.display()))?;
    if !canonical.starts_with(canonical_root) {
        return Err(format!(
            "{label} '{}' escapes root directory '{}'",
            path.display(),
            canonical_root.display()
        ));
    }
    Ok(canonical)
}

/// Write `contents` to a unique temporary file in the same directory as `dest`,
/// sync data to disk, and rename into `dest`.
pub fn atomic_write_file(dest: &Path, contents: &[u8]) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| format!("destination '{}' has no parent directory", dest.display()))?;
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("destination '{}' has invalid filename", dest.display()))?;

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{file_name}.tmp-{}-{seq}", std::process::id());
    let tmp_path = parent.join(tmp_name);

    let write_res = (|| -> Result<(), String> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| format!("failed to create temp file '{}': {e}", tmp_path.display()))?;
        f.write_all(contents)
            .map_err(|e| format!("failed to write temp file '{}': {e}", tmp_path.display()))?;
        f.sync_data()
            .map_err(|e| format!("failed to sync temp file '{}': {e}", tmp_path.display()))?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    if let Err(e) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to rename '{}' to '{}': {e}",
            tmp_path.display(),
            dest.display()
        ));
    }

    Ok(())
}

/// Stream a file from `src` to a brand-new file at `dest` atomically (via temp file + rename),
/// returning `(size, sha256_hex)` while enforcing `max_bytes`.
pub fn atomic_copy_file_hashed(
    src: &Path,
    dest: &Path,
    max_bytes: u64,
) -> Result<(u64, String), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| format!("destination '{}' has no parent directory", dest.display()))?;
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("destination '{}' has invalid filename", dest.display()))?;

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{file_name}.tmp-{}-{seq}", std::process::id());
    let tmp_path = parent.join(tmp_name);

    let copy_res = (|| -> Result<(u64, String), String> {
        let mut reader = File::open(src)
            .map_err(|e| format!("failed to open source '{}': {e}", src.display()))?;
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| format!("failed to create temp file '{}': {e}", tmp_path.display()))?;

        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; IO_CHUNK_BYTES];
        let mut total: u64 = 0;

        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("failed reading '{}': {e}", src.display()))?;
            if n == 0 {
                break;
            }
            total = total
                .checked_add(n as u64)
                .ok_or_else(|| format!("size overflow reading '{}'", src.display()))?;
            if total > max_bytes {
                return Err(format!(
                    "source file '{}' exceeds maximum allowed size of {max_bytes} bytes",
                    src.display()
                ));
            }
            hasher.update(&buf[..n]);
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("failed writing temp file '{}': {e}", tmp_path.display()))?;
        }

        writer
            .sync_data()
            .map_err(|e| format!("failed syncing temp file '{}': {e}", tmp_path.display()))?;
        Ok((total, hex::encode(hasher.finalize())))
    })();

    let (size, sha256) = match copy_res {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
    };

    if let Err(e) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to rename '{}' to '{}': {e}",
            tmp_path.display(),
            dest.display()
        ));
    }

    Ok((size, sha256))
}
