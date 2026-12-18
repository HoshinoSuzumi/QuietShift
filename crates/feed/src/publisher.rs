use crate::io_util::{
    atomic_copy_file_hashed, atomic_write_file, ensure_child_dir_inside,
    ensure_regular_file_inside, hash_and_measure_file, is_symlink_or_reparse, read_bounded_to_vec,
};
use crate::manifest::{
    LATEST_MANIFEST_FILENAME, MANIFEST_FILENAME, MAX_FILE_BYTES, MAX_MANIFEST_BYTES,
    MAX_TOTAL_RELEASE_BYTES, ManifestFile, ManifestPayload, PROTOCOL_VERSION, REQUIRED_FILES,
    Version, current_unix_secs, is_newer_version, required_file_index, sign_payload,
    validate_version, verify_manifest_bytes,
};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use zeroize::Zeroize;

/// Format identifier stored inside `qs-publish` Ed25519 private key files.
pub const KEY_FILE_FORMAT: &str = "qs-feed-signing-key-v1";

const MAX_KEY_FILE_BYTES: u64 = 4096;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile {
    format: String,
    private_key_hex: String,
    public_key_hex: String,
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        self.private_key_hex.zeroize();
    }
}

/// Options for publishing a new release into a local immutable feed directory.
#[derive(Debug, Clone)]
pub struct PublishOptions {
    pub version: Version,
    pub ttl_secs: Option<u64>,
}

/// Summary returned after publishing a release.
#[derive(Debug, Clone)]
pub struct PublishReport {
    pub version: Version,
    pub public_key_hex: String,
    pub published_at: u64,
    pub expires_at: Option<u64>,
    pub files: Vec<ManifestFile>,
    pub blobs_written: usize,
    pub blobs_reused: usize,
}

/// Generate a fresh Ed25519 signing key using the OS CSPRNG and write it to `out_path`.
///
/// Refuses to overwrite an existing file unless `force` is `true`.
/// Returns the derived 64-character lowercase hex public key.
pub fn generate_key_file(out_path: &Path, force: bool) -> Result<String, String> {
    if out_path.as_os_str().is_empty() {
        return Err("key output path must not be empty".to_string());
    }
    if !force {
        match fs::symlink_metadata(out_path) {
            Ok(_) => {
                return Err(format!(
                    "key file '{}' already exists (pass --force to overwrite)",
                    out_path.display()
                ));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "failed to inspect key path '{}': {e}",
                    out_path.display()
                ));
            }
        }
    }

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create parent directory '{}': {e}",
                parent.display()
            )
        })?;
    }

    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed)
        .map_err(|e| format!("failed to obtain OS random bytes for Ed25519 key: {e}"))?;

    let signing_key = SigningKey::from_bytes(&seed);
    let verifying_key = signing_key.verifying_key();
    if verifying_key.is_weak() {
        seed.zeroize();
        return Err("generated Ed25519 key was unexpectedly weak; retry keygen".to_string());
    }

    let public_key_hex = hex::encode(verifying_key.to_bytes());
    let key_file = KeyFile {
        format: KEY_FILE_FORMAT.to_string(),
        private_key_hex: hex::encode(seed),
        public_key_hex: public_key_hex.clone(),
    };
    seed.zeroize();

    let mut raw = serde_json::to_vec_pretty(&key_file)
        .map_err(|e| format!("failed to serialize key file: {e}"))?;
    raw.push(b'\n');

    let write_res = if force {
        atomic_write_file(out_path, &raw)
    } else {
        (|| -> Result<(), String> {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(out_path)
                .map_err(|e| format!("failed to create key file '{}': {e}", out_path.display()))?;
            f.write_all(&raw)
                .map_err(|e| format!("failed to write key file '{}': {e}", out_path.display()))?;
            f.sync_data()
                .map_err(|e| format!("failed to sync key file '{}': {e}", out_path.display()))?;
            Ok(())
        })()
    };

    raw.zeroize();
    write_res?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(out_path, fs::Permissions::from_mode(0o600));
    }

    Ok(public_key_hex)
}

/// Load an Ed25519 `SigningKey` from a key file created by `generate_key_file`.
pub fn load_signing_key(key_path: &Path) -> Result<SigningKey, String> {
    let meta = fs::symlink_metadata(key_path)
        .map_err(|e| format!("failed to inspect key file '{}': {e}", key_path.display()))?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
        return Err(format!(
            "key file '{}' must be a regular file (not a symlink or directory)",
            key_path.display()
        ));
    }

    let mut f = File::open(key_path)
        .map_err(|e| format!("failed to open key file '{}': {e}", key_path.display()))?;
    let mut raw = read_bounded_to_vec(&mut f, MAX_KEY_FILE_BYTES, "signing key file")?;
    let parse_res: Result<KeyFile, _> = serde_json::from_slice(&raw);
    raw.zeroize();

    let key_file = parse_res.map_err(|e| {
        format!(
            "failed to parse signing key file '{}': {e}",
            key_path.display()
        )
    })?;

    if key_file.format != KEY_FILE_FORMAT {
        return Err(format!(
            "unsupported signing key file format: got {:?}, expected {:?}",
            key_file.format, KEY_FILE_FORMAT
        ));
    }
    if key_file.private_key_hex.len() != 64
        || !key_file
            .private_key_hex
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(
            "invalid private_key_hex in key file (expected 64 lowercase hex chars)".to_string(),
        );
    }

    let mut seed_vec = hex::decode(&key_file.private_key_hex)
        .map_err(|e| format!("failed to decode private_key_hex: {e}"))?;
    let mut seed = [0u8; 32];
    if seed_vec.len() != 32 {
        seed_vec.zeroize();
        return Err("invalid private key length in key file".to_string());
    }
    seed.copy_from_slice(&seed_vec);
    seed_vec.zeroize();

    let signing_key = SigningKey::from_bytes(&seed);
    seed.zeroize();

    let verifying_key = signing_key.verifying_key();
    if verifying_key.is_weak() {
        return Err("signing key derives a weak Ed25519 public key".to_string());
    }
    let derived_pub_hex = hex::encode(verifying_key.to_bytes());
    if derived_pub_hex != key_file.public_key_hex {
        return Err("signing key file public_key_hex does not match private_key_hex".to_string());
    }

    Ok(signing_key)
}

/// Derive and return the 64-character lowercase hex public key from a signing key file.
pub fn public_key_hex_from_key_file(key_path: &Path) -> Result<String, String> {
    let sk = load_signing_key(key_path)?;
    Ok(hex::encode(sk.verifying_key().to_bytes()))
}

/// Publish a complete, immutable release into `feed_dir` using `input_dir` and `key_path`.
///
/// Feed layout produced:
/// - `<feed_dir>/blobs/<sha256>` (immutable content-addressed files)
/// - `<feed_dir>/releases/<version>/manifest.json` (immutable archived signed envelope)
/// - `<feed_dir>/latest.json` (signed envelope of the newest release)
pub fn publish_release(
    key_path: &Path,
    input_dir: &Path,
    feed_dir: &Path,
    opts: PublishOptions,
) -> Result<PublishReport, String> {
    validate_version(&opts.version)?;
    let version_str = opts.version.to_string();

    let signing_key = load_signing_key(key_path)?;
    let public_key_hex = hex::encode(signing_key.verifying_key().to_bytes());

    // Validate input_dir contains the exact required set of 4 regular files.
    let input_meta = fs::symlink_metadata(input_dir).map_err(|e| {
        format!(
            "failed to inspect input release directory '{}': {e}",
            input_dir.display()
        )
    })?;
    if is_symlink_or_reparse(&input_meta) || !input_meta.file_type().is_dir() {
        return Err(format!(
            "input path '{}' must be a real directory (not a symlink)",
            input_dir.display()
        ));
    }
    let canonical_input = fs::canonicalize(input_dir).map_err(|e| {
        format!(
            "failed to canonicalize input directory '{}': {e}",
            input_dir.display()
        )
    })?;

    let mut seen_input = [false; REQUIRED_FILES.len()];
    for entry_res in fs::read_dir(&canonical_input).map_err(|e| {
        format!(
            "failed to list input directory '{}': {e}",
            canonical_input.display()
        )
    })? {
        let entry = entry_res.map_err(|e| format!("failed reading input directory entry: {e}"))?;
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            return Err("input directory contains non-UTF-8 filename".to_string());
        };
        let Some(idx) = required_file_index(name) else {
            return Err(format!(
                "input directory contains unexpected entry '{name}' (expected exact set: {})",
                REQUIRED_FILES.join(", ")
            ));
        };
        let meta = fs::symlink_metadata(entry.path())
            .map_err(|e| format!("failed inspecting input file '{name}': {e}"))?;
        if is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
            return Err(format!(
                "input entry '{name}' must be a regular file (not a symlink or directory)"
            ));
        }
        seen_input[idx] = true;
    }
    for (idx, present) in seen_input.iter().enumerate() {
        if !present {
            return Err(format!(
                "input directory '{}' is missing required file '{}'",
                canonical_input.display(),
                REQUIRED_FILES[idx]
            ));
        }
    }

    // Measure and hash all 4 required input files in canonical order.
    let mut files = Vec::with_capacity(REQUIRED_FILES.len());
    let mut total_bytes: u64 = 0;
    for &name in &REQUIRED_FILES {
        let path = canonical_input.join(name);
        let safe_input = ensure_regular_file_inside(&canonical_input, &path, name)?;
        let (size, sha256) = hash_and_measure_file(&safe_input, MAX_FILE_BYTES)?;
        total_bytes = total_bytes
            .checked_add(size)
            .ok_or_else(|| "total release size overflow".to_string())?;
        if total_bytes > MAX_TOTAL_RELEASE_BYTES {
            return Err(format!(
                "total release size {total_bytes} exceeds limit {MAX_TOTAL_RELEASE_BYTES} bytes"
            ));
        }
        files.push(ManifestFile {
            name: name.to_string(),
            size,
            sha256,
        });
    }

    // Prepare or validate feed_dir.
    match fs::symlink_metadata(feed_dir) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                return Err(format!(
                    "feed path '{}' must be a real directory (not a symlink)",
                    feed_dir.display()
                ));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            fs::create_dir_all(feed_dir).map_err(|e| {
                format!(
                    "failed to create feed directory '{}': {e}",
                    feed_dir.display()
                )
            })?;
        }
        Err(e) => {
            return Err(format!(
                "failed to inspect feed directory '{}': {e}",
                feed_dir.display()
            ));
        }
    }

    let canonical_feed = fs::canonicalize(feed_dir).map_err(|e| {
        format!(
            "failed to canonicalize feed directory '{}': {e}",
            feed_dir.display()
        )
    })?;

    let blobs_dir = canonical_feed.join("blobs");
    if !blobs_dir.exists() {
        fs::create_dir(&blobs_dir)
            .map_err(|e| format!("failed to create '{}': {e}", blobs_dir.display()))?;
    }
    let canonical_blobs = ensure_child_dir_inside(&canonical_feed, &blobs_dir, "feed blobs dir")?;

    let releases_dir = canonical_feed.join("releases");
    if !releases_dir.exists() {
        fs::create_dir(&releases_dir)
            .map_err(|e| format!("failed to create '{}': {e}", releases_dir.display()))?;
    }
    let canonical_releases =
        ensure_child_dir_inside(&canonical_feed, &releases_dir, "feed releases dir")?;

    // Enforce immutability: release archive directory must not already exist.
    let release_archive_dir = canonical_releases.join(&version_str);
    if fs::symlink_metadata(&release_archive_dir).is_ok() {
        return Err(format!(
            "version {} already exists in feed '{}'; releases are immutable",
            opts.version,
            canonical_feed.display()
        ));
    }

    // Enforce strictly monotonic SemVer precedence against existing latest.json.
    let latest_path = canonical_feed.join(LATEST_MANIFEST_FILENAME);
    if fs::symlink_metadata(&latest_path).is_ok() {
        let safe_latest =
            ensure_regular_file_inside(&canonical_feed, &latest_path, "existing latest.json")?;
        let mut lf = File::open(&safe_latest)
            .map_err(|e| format!("failed to open '{}': {e}", safe_latest.display()))?;
        let existing_raw =
            read_bounded_to_vec(&mut lf, MAX_MANIFEST_BYTES, "existing latest.json")?;
        let (existing_payload, _) = verify_manifest_bytes(
            &existing_raw,
            &public_key_hex,
            MAX_MANIFEST_BYTES,
            MAX_FILE_BYTES,
            MAX_TOTAL_RELEASE_BYTES,
        )
        .map_err(|e| {
            format!("existing latest.json failed verification with the provided signing key: {e}")
        })?;
        if !is_newer_version(&opts.version, &existing_payload.version) {
            return Err(format!(
                "version {} must have strictly greater SemVer precedence than existing latest version {} (build metadata alone does not increase precedence)",
                opts.version, existing_payload.version
            ));
        }
    }

    // Write deduplicated, immutable blobs first before publishing manifest.
    let mut blobs_written = 0usize;
    let mut blobs_reused = 0usize;
    let mut processed_digests = HashSet::new();

    for file in &files {
        if !processed_digests.insert(file.sha256.clone()) {
            // Identical content already stored during this publish call.
            blobs_reused += 1;
            continue;
        }
        let blob_dest = canonical_blobs.join(&file.sha256);
        match fs::symlink_metadata(&blob_dest) {
            Ok(_) => {
                let safe_existing =
                    ensure_regular_file_inside(&canonical_blobs, &blob_dest, "existing feed blob")?;
                let (existing_size, existing_sha) =
                    hash_and_measure_file(&safe_existing, MAX_FILE_BYTES)?;
                if existing_size != file.size || existing_sha != file.sha256 {
                    return Err(format!(
                        "existing feed blob '{}' is corrupted (got size {existing_size}, sha256 {existing_sha})",
                        blob_dest.display()
                    ));
                }
                blobs_reused += 1;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let src_path = canonical_input.join(&file.name);
                let (copied_size, copied_sha) =
                    atomic_copy_file_hashed(&src_path, &blob_dest, MAX_FILE_BYTES)?;
                if copied_size != file.size || copied_sha != file.sha256 {
                    let _ = fs::remove_file(&blob_dest);
                    return Err(format!(
                        "input file '{}' changed while publishing (expected {}/{}, copied {copied_size}/{copied_sha})",
                        file.name, file.size, file.sha256
                    ));
                }
                blobs_written += 1;
            }
            Err(e) => {
                return Err(format!(
                    "failed inspecting blob path '{}': {e}",
                    blob_dest.display()
                ));
            }
        }
    }

    let published_at = current_unix_secs()?;
    let expires_at = match opts.ttl_secs {
        Some(ttl) => Some(
            published_at
                .checked_add(ttl)
                .ok_or_else(|| "expires_at timestamp overflow".to_string())?,
        ),
        None => None,
    };

    let payload = ManifestPayload {
        protocol: PROTOCOL_VERSION,
        version: opts.version.clone(),
        published_at,
        expires_at,
        files: files.clone(),
    };

    let (_envelope, raw_manifest) = sign_payload(&signing_key, &payload)?;

    // Write immutable per-release manifest archive first.
    fs::create_dir(&release_archive_dir).map_err(|e| {
        format!(
            "failed to create release archive directory '{}': {e}",
            release_archive_dir.display()
        )
    })?;
    let archive_manifest_path = release_archive_dir.join(MANIFEST_FILENAME);
    let archive_res = (|| -> Result<(), String> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&archive_manifest_path)
            .map_err(|e| {
                format!(
                    "failed to create archived manifest '{}': {e}",
                    archive_manifest_path.display()
                )
            })?;
        f.write_all(&raw_manifest).map_err(|e| {
            format!(
                "failed to write archived manifest '{}': {e}",
                archive_manifest_path.display()
            )
        })?;
        f.sync_data().map_err(|e| {
            format!(
                "failed to sync archived manifest '{}': {e}",
                archive_manifest_path.display()
            )
        })?;
        Ok(())
    })();
    if let Err(e) = archive_res {
        let _ = fs::remove_dir_all(&release_archive_dir);
        return Err(e);
    }

    // Atomically update latest.json last so readers never observe a half-published release.
    if let Err(e) = atomic_write_file(&latest_path, &raw_manifest) {
        let _ = fs::remove_dir_all(&release_archive_dir);
        return Err(e);
    }

    // Self-check the published feed.
    let verified = verify_feed(&canonical_feed, &public_key_hex)?;
    if verified != opts.version {
        return Err(format!(
            "post-publish verification returned version {verified}, expected {}",
            opts.version
        ));
    }

    Ok(PublishReport {
        version: opts.version,
        public_key_hex,
        published_at,
        expires_at,
        files,
        blobs_written,
        blobs_reused,
    })
}

/// Verify a local feed directory's `latest.json`, archived manifest, and all referenced blobs.
pub fn verify_feed(feed_dir: &Path, public_key_hex: &str) -> Result<Version, String> {
    let meta = fs::symlink_metadata(feed_dir).map_err(|e| {
        format!(
            "failed to inspect feed directory '{}': {e}",
            feed_dir.display()
        )
    })?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(format!(
            "feed path '{}' must be a real directory (not a symlink)",
            feed_dir.display()
        ));
    }
    let canonical_feed = fs::canonicalize(feed_dir).map_err(|e| {
        format!(
            "failed to canonicalize feed directory '{}': {e}",
            feed_dir.display()
        )
    })?;

    let latest_path = canonical_feed.join(LATEST_MANIFEST_FILENAME);
    let safe_latest =
        ensure_regular_file_inside(&canonical_feed, &latest_path, "feed latest.json")?;
    let mut lf = File::open(&safe_latest)
        .map_err(|e| format!("failed to open '{}': {e}", safe_latest.display()))?;
    let latest_bytes = read_bounded_to_vec(&mut lf, MAX_MANIFEST_BYTES, "feed latest.json")?;
    drop(lf);

    let (payload, _) = verify_manifest_bytes(
        &latest_bytes,
        public_key_hex,
        MAX_MANIFEST_BYTES,
        MAX_FILE_BYTES,
        MAX_TOTAL_RELEASE_BYTES,
    )?;

    // Check immutable archive manifest matches latest.json.
    let releases_dir = canonical_feed.join("releases");
    let canonical_releases =
        ensure_child_dir_inside(&canonical_feed, &releases_dir, "feed releases dir")?;
    let rel_dir = canonical_releases.join(payload.version.to_string());
    let canonical_rel_dir =
        ensure_child_dir_inside(&canonical_releases, &rel_dir, "release archive dir")?;
    let archive_manifest_path = canonical_rel_dir.join(MANIFEST_FILENAME);
    let safe_archive = ensure_regular_file_inside(
        &canonical_rel_dir,
        &archive_manifest_path,
        "archived release manifest.json",
    )?;
    let mut af = File::open(&safe_archive)
        .map_err(|e| format!("failed to open '{}': {e}", safe_archive.display()))?;
    let archive_bytes = read_bounded_to_vec(
        &mut af,
        MAX_MANIFEST_BYTES,
        "archived release manifest.json",
    )?;
    if archive_bytes != latest_bytes {
        return Err(format!(
            "archived manifest for version {} does not match latest.json",
            payload.version
        ));
    }

    // Verify every referenced blob exists and matches size + SHA-256.
    let blobs_dir = canonical_feed.join("blobs");
    let canonical_blobs = ensure_child_dir_inside(&canonical_feed, &blobs_dir, "feed blobs dir")?;

    for file in &payload.files {
        let blob_path = canonical_blobs.join(&file.sha256);
        let safe_blob = ensure_regular_file_inside(&canonical_blobs, &blob_path, &file.name)?;
        let (actual_size, actual_sha) = hash_and_measure_file(&safe_blob, MAX_FILE_BYTES)?;
        if actual_size != file.size {
            return Err(format!(
                "blob for '{}' size mismatch: got {actual_size}, expected {}",
                file.name, file.size
            ));
        }
        if actual_sha != file.sha256 {
            return Err(format!(
                "blob for '{}' sha256 mismatch: got {actual_sha}, expected {}",
                file.name, file.sha256
            ));
        }
    }

    Ok(payload.version)
}
