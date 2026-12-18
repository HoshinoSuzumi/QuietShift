use crate::io_util::{
    ensure_regular_file_inside, hash_and_measure_file, is_symlink_or_reparse, read_bounded_to_vec,
    stream_copy_and_verify,
};
use crate::manifest::{
    MANIFEST_FILENAME, REQUIRED_FILES, Version, check_not_expired, current_unix_secs,
    is_newer_version, parse_verifying_key, required_file_index, validate_version,
    verify_manifest_bytes,
};
use crate::source::{FeedSource, Limits};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Stage a newer signed QuietShift release from an HTTPS base URL or local directory feed
/// into a caller-provided non-existing staging directory `dest`.
///
/// Returns:
/// - `Ok(Some(new_version))` if a newer signed release (strictly higher SemVer precedence than
///   `current_version`, or any valid release when `current_version` is `None`) was verified and
///   staged into `dest`.
/// - `Ok(None)` if the feed's latest verified release is not newer than `current_version`
///   (`dest` is not created).
/// - `Err(msg)` on any verification, network, policy, or I/O failure (`dest` is cleaned up if created).
pub fn stage(
    source: &str,
    public_key_hex: &str,
    current_version: Option<&Version>,
    current_dir: &Path,
    dest: &Path,
) -> Result<Option<Version>, String> {
    let now = current_unix_secs()?;
    stage_internal(
        source,
        public_key_hex,
        current_version,
        current_dir,
        dest,
        &Limits::default(),
        now,
        false,
    )
}

/// Verify an already-staged or installed release directory at activation time.
///
/// Confirms that `dir` contains a validly signed `manifest.json` and the exact set of
/// required release files (`runtime.exe`, `panel.exe`, `agents.json`, `bridge.exe`)
/// with matching sizes and SHA-256 digests, and no extra files, subdirectories, or symlinks.
///
/// Returns `Ok(version)` on success, or `Err(msg)` if tampered or invalid.
pub fn verify(dir: &Path, public_key_hex: &str) -> Result<Version, String> {
    verify_internal(dir, public_key_hex, &Limits::default())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stage_internal(
    source: &str,
    public_key_hex: &str,
    current_version: Option<&Version>,
    current_dir: &Path,
    dest: &Path,
    limits: &Limits,
    now_unix: u64,
    allow_loopback_http_for_test: bool,
) -> Result<Option<Version>, String> {
    // Validate public key and optional current version upfront before touching network or filesystem.
    parse_verifying_key(public_key_hex)?;
    if let Some(cur) = current_version {
        validate_version(cur)?;
    }

    if dest.as_os_str().is_empty() {
        return Err("destination staging directory path must not be empty".to_string());
    }
    match fs::symlink_metadata(dest) {
        Ok(_) => {
            return Err(format!(
                "destination staging directory '{}' already exists",
                dest.display()
            ));
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "failed to inspect destination staging directory '{}': {e}",
                dest.display()
            ));
        }
    }

    let feed = FeedSource::parse(source, allow_loopback_http_for_test)?;
    let manifest_bytes = feed.fetch_latest_manifest(limits)?;
    let (payload, _envelope) = verify_manifest_bytes(
        &manifest_bytes,
        public_key_hex,
        limits.max_manifest_bytes,
        limits.max_file_bytes,
        limits.max_total_release_bytes,
    )?;

    check_not_expired(&payload, now_unix)?;

    if current_version.is_some_and(|cur| !is_newer_version(&payload.version, cur)) {
        return Ok(None);
    }

    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create parent directory '{}' for staging dir: {e}",
                parent.display()
            )
        })?;
    }

    // Atomically create the non-existing staging directory.
    fs::create_dir(dest).map_err(|e| {
        format!(
            "failed to create destination staging directory '{}': {e}",
            dest.display()
        )
    })?;

    let stage_result = (|| -> Result<Version, String> {
        let canonical_current = resolve_reusable_current_dir(current_dir);

        for file in &payload.files {
            let dest_file = dest.join(&file.name);
            let mut reused = false;

            if let Some(ref canon_cur) = canonical_current {
                reused = try_reuse_from_current_dir(
                    canon_cur,
                    &file.name,
                    file.size,
                    &file.sha256,
                    &dest_file,
                    limits.max_file_bytes,
                );
            }

            if !reused {
                feed.fetch_blob_to_file(&file.sha256, file.size, &dest_file, limits)?;
            }
        }

        // Persist the verified signed manifest envelope alongside the staged files.
        let manifest_dest = dest.join(MANIFEST_FILENAME);
        let mut mf = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&manifest_dest)
            .map_err(|e| {
                format!(
                    "failed to create staged manifest '{}': {e}",
                    manifest_dest.display()
                )
            })?;
        mf.write_all(&manifest_bytes).map_err(|e| {
            format!(
                "failed to write staged manifest '{}': {e}",
                manifest_dest.display()
            )
        })?;
        mf.flush().map_err(|e| {
            format!(
                "failed to flush staged manifest '{}': {e}",
                manifest_dest.display()
            )
        })?;
        drop(mf);

        // Final end-to-end verification of the completed staging directory.
        let verified_version = verify_internal(dest, public_key_hex, limits)?;
        if verified_version != payload.version {
            return Err(format!(
                "staged directory verification returned unexpected version {verified_version}, expected {}",
                payload.version
            ));
        }

        Ok(verified_version)
    })();

    match stage_result {
        Ok(rel) => Ok(Some(rel)),
        Err(e) => {
            let _ = fs::remove_dir_all(dest);
            Err(e)
        }
    }
}

fn resolve_reusable_current_dir(current_dir: &Path) -> Option<PathBuf> {
    if current_dir.as_os_str().is_empty() {
        return None;
    }
    let meta = fs::symlink_metadata(current_dir).ok()?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return None;
    }
    fs::canonicalize(current_dir).ok()
}

fn try_reuse_from_current_dir(
    canonical_current: &Path,
    filename: &str,
    expected_size: u64,
    expected_sha256: &str,
    dest_file: &Path,
    max_file_bytes: u64,
) -> bool {
    let candidate = canonical_current.join(filename);
    let Ok(safe_path) = ensure_regular_file_inside(canonical_current, &candidate, "current file")
    else {
        return false;
    };
    let Ok(meta) = fs::metadata(&safe_path) else {
        return false;
    };
    if meta.len() != expected_size {
        return false;
    }
    let Ok(mut reader) = File::open(&safe_path) else {
        return false;
    };
    stream_copy_and_verify(
        &mut reader,
        dest_file,
        expected_size,
        expected_sha256,
        max_file_bytes,
        &format!("reused current_dir/{filename}"),
    )
    .is_ok()
}

pub(crate) fn verify_internal(
    dir: &Path,
    public_key_hex: &str,
    limits: &Limits,
) -> Result<Version, String> {
    parse_verifying_key(public_key_hex)?;

    let dir_meta = fs::symlink_metadata(dir).map_err(|e| {
        format!(
            "failed to inspect release directory '{}': {e}",
            dir.display()
        )
    })?;
    if is_symlink_or_reparse(&dir_meta) {
        return Err(format!(
            "release directory '{}' must not be a symlink or reparse point",
            dir.display()
        ));
    }
    if !dir_meta.file_type().is_dir() {
        return Err(format!(
            "release path '{}' is not a directory",
            dir.display()
        ));
    }

    let canonical_dir = fs::canonicalize(dir).map_err(|e| {
        format!(
            "failed to canonicalize release directory '{}': {e}",
            dir.display()
        )
    })?;

    // Read and cryptographically verify manifest.json first.
    let manifest_path = canonical_dir.join(MANIFEST_FILENAME);
    let safe_manifest =
        ensure_regular_file_inside(&canonical_dir, &manifest_path, "release manifest.json")?;
    let mut mf = File::open(&safe_manifest)
        .map_err(|e| format!("failed to open '{}': {e}", safe_manifest.display()))?;
    let manifest_bytes =
        read_bounded_to_vec(&mut mf, limits.max_manifest_bytes, "release manifest.json")?;
    drop(mf);

    let (payload, _envelope) = verify_manifest_bytes(
        &manifest_bytes,
        public_key_hex,
        limits.max_manifest_bytes,
        limits.max_file_bytes,
        limits.max_total_release_bytes,
    )?;

    // Audit every directory entry: exact set {manifest.json} U REQUIRED_FILES, regular files only.
    let mut seen_manifest = false;
    let mut seen_required = [false; REQUIRED_FILES.len()];

    let entries = fs::read_dir(&canonical_dir).map_err(|e| {
        format!(
            "failed to list release directory '{}': {e}",
            canonical_dir.display()
        )
    })?;

    for entry_res in entries {
        let entry = entry_res.map_err(|e| {
            format!(
                "failed reading entry in release directory '{}': {e}",
                canonical_dir.display()
            )
        })?;
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            return Err(format!(
                "release directory '{}' contains non-UTF-8 filename",
                canonical_dir.display()
            ));
        };

        let entry_path = entry.path();
        let meta = fs::symlink_metadata(&entry_path).map_err(|e| {
            format!(
                "failed inspecting entry '{}' in release directory: {e}",
                entry_path.display()
            )
        })?;
        if is_symlink_or_reparse(&meta) {
            return Err(format!(
                "release directory entry '{name}' must not be a symlink or reparse point"
            ));
        }
        if !meta.file_type().is_file() {
            return Err(format!(
                "release directory contains non-file entry '{name}'"
            ));
        }

        if name == MANIFEST_FILENAME {
            seen_manifest = true;
        } else if let Some(idx) = required_file_index(name) {
            seen_required[idx] = true;
        } else {
            return Err(format!(
                "release directory contains unexpected extra file '{name}'"
            ));
        }
    }

    if !seen_manifest {
        return Err(format!(
            "release directory is missing '{MANIFEST_FILENAME}'"
        ));
    }
    for (idx, present) in seen_required.iter().enumerate() {
        if !present {
            return Err(format!(
                "release directory is missing required file '{}'",
                REQUIRED_FILES[idx]
            ));
        }
    }

    // Stream-verify exact byte size and SHA-256 of every required release file.
    for file in &payload.files {
        let file_path = canonical_dir.join(&file.name);
        let safe_file = ensure_regular_file_inside(&canonical_dir, &file_path, &file.name)?;
        let (actual_size, actual_sha256) =
            hash_and_measure_file(&safe_file, limits.max_file_bytes)?;
        if actual_size != file.size {
            return Err(format!(
                "release file '{}' size mismatch: got {actual_size} bytes, expected {} bytes",
                file.name, file.size
            ));
        }
        if actual_sha256 != file.sha256 {
            return Err(format!(
                "release file '{}' sha256 mismatch: got {actual_sha256}, expected {}",
                file.name, file.sha256
            ));
        }
    }

    Ok(payload.version)
}
