use crate::io_util::{
    ensure_child_dir_inside, ensure_regular_file_inside, is_symlink_or_reparse,
    read_bounded_to_vec, stream_copy_and_verify,
};
use crate::manifest::{
    LATEST_MANIFEST_FILENAME, MAX_FILE_BYTES, MAX_MANIFEST_BYTES, MAX_TOTAL_RELEASE_BYTES,
    is_valid_sha256_hex,
};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;
use ureq::Agent;
use ureq::config::Config;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// Default TCP/TLS connection timeout for HTTPS feed fetches (seconds).
pub const CONNECT_TIMEOUT_SECS: u64 = 10;

/// Default total timeout for fetching `latest.json` (seconds).
pub const MANIFEST_TIMEOUT_SECS: u64 = 15;

/// Default total timeout for fetching a single payload blob (seconds).
pub const BLOB_TIMEOUT_SECS: u64 = 120;

/// Maximum number of HTTPS redirects followed per request.
pub const MAX_REDIRECTS: u32 = 5;

fn prefers_flat_blob_layout(base_url: &str) -> bool {
    base_url.ends_with("/releases/latest/download") || base_url.contains("/releases/download/")
}

#[derive(Debug, Clone)]
pub(crate) struct Limits {
    pub max_manifest_bytes: u64,
    pub max_file_bytes: u64,
    pub max_total_release_bytes: u64,
    pub connect_timeout: Duration,
    pub manifest_timeout: Duration,
    pub blob_timeout: Duration,
    pub max_redirects: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_manifest_bytes: MAX_MANIFEST_BYTES,
            max_file_bytes: MAX_FILE_BYTES,
            max_total_release_bytes: MAX_TOTAL_RELEASE_BYTES,
            connect_timeout: Duration::from_secs(CONNECT_TIMEOUT_SECS),
            manifest_timeout: Duration::from_secs(MANIFEST_TIMEOUT_SECS),
            blob_timeout: Duration::from_secs(BLOB_TIMEOUT_SECS),
            max_redirects: MAX_REDIRECTS,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum FeedSource {
    Remote { base_url: String, https_only: bool },
    LocalDir { canonical_root: PathBuf },
}

fn validate_remote_base_url(url: &str, scheme_prefix: &str) -> Result<String, String> {
    if url
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("feed URL must not contain whitespace or control characters".to_string());
    }
    if url.contains('\\') || url.contains('?') || url.contains('#') {
        return Err(
            "feed URL must not contain backslashes, query strings, or fragments".to_string(),
        );
    }

    let rest = url
        .strip_prefix(scheme_prefix)
        .ok_or_else(|| format!("feed URL must start with {scheme_prefix}"))?;

    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    if authority.is_empty() {
        return Err("feed URL is missing a host".to_string());
    }
    if authority.contains('@') {
        return Err("feed URL must not contain embedded credentials".to_string());
    }

    let host = if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or_else(|| "feed URL has malformed IPv6 host".to_string())?;
        &authority[1..close]
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err("feed URL has empty host".to_string());
    }

    // Reject path traversal segments and percent-encoded separators/dots in base path.
    let lower_path = path_part.to_ascii_lowercase();
    if lower_path.contains("%2e") || lower_path.contains("%2f") || lower_path.contains("%5c") {
        return Err(
            "feed URL path must not contain percent-encoded traversal sequences".to_string(),
        );
    }
    for seg in path_part.split('/') {
        if seg == "." || seg == ".." {
            return Err("feed URL path must not contain '.' or '..' segments".to_string());
        }
    }

    let trimmed = url.trim_end_matches('/');
    Ok(trimmed.to_string())
}

impl FeedSource {
    pub(crate) fn parse(source: &str, allow_loopback_http_for_test: bool) -> Result<Self, String> {
        if source.is_empty() {
            return Err("feed source must not be empty".to_string());
        }
        if source.contains('\0') {
            return Err("feed source must not contain NUL bytes".to_string());
        }
        if source != source.trim() {
            return Err("feed source must not have leading or trailing whitespace".to_string());
        }

        if source.contains("://") {
            if source.starts_with("https://") {
                let base_url = validate_remote_base_url(source, "https://")?;
                return Ok(Self::Remote {
                    base_url,
                    https_only: true,
                });
            }
            if cfg!(test) && allow_loopback_http_for_test && source.starts_with("http://127.0.0.1:")
            {
                let base_url = validate_remote_base_url(source, "http://")?;
                return Ok(Self::Remote {
                    base_url,
                    https_only: false,
                });
            }
            return Err(
                "unsupported feed URL scheme: only https:// URLs or local directory paths are allowed"
                    .to_string(),
            );
        }

        let path = Path::new(source);
        let meta = fs::symlink_metadata(path).map_err(|e| {
            format!(
                "local feed directory '{}' cannot be accessed: {e}",
                path.display()
            )
        })?;
        if is_symlink_or_reparse(&meta) {
            return Err(format!(
                "local feed directory '{}' must not be a symlink or reparse point",
                path.display()
            ));
        }
        if !meta.file_type().is_dir() {
            return Err(format!(
                "local feed path '{}' is not a directory",
                path.display()
            ));
        }
        let canonical_root = fs::canonicalize(path).map_err(|e| {
            format!(
                "failed to canonicalize local feed directory '{}': {e}",
                path.display()
            )
        })?;
        Ok(Self::LocalDir { canonical_root })
    }

    fn build_agent(
        https_only: bool,
        connect_timeout: Duration,
        total_timeout: Duration,
        max_redirects: u32,
    ) -> Agent {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::NativeTls)
            .root_certs(RootCerts::PlatformVerifier)
            .build();

        let config = Config::builder()
            .https_only(https_only)
            .tls_config(tls)
            .max_redirects(max_redirects)
            .max_redirects_will_error(true)
            .http_status_as_error(true)
            .timeout_connect(Some(connect_timeout))
            .timeout_recv_response(Some(total_timeout))
            .timeout_global(Some(total_timeout))
            .build();

        Agent::new_with_config(config)
    }

    pub(crate) fn fetch_latest_manifest(&self, limits: &Limits) -> Result<Vec<u8>, String> {
        match self {
            Self::LocalDir { canonical_root } => {
                let path = canonical_root.join(LATEST_MANIFEST_FILENAME);
                let safe_path =
                    ensure_regular_file_inside(canonical_root, &path, "feed latest.json")?;
                let mut f = File::open(&safe_path)
                    .map_err(|e| format!("failed to open '{}': {e}", safe_path.display()))?;
                read_bounded_to_vec(&mut f, limits.max_manifest_bytes, "feed latest.json")
            }
            Self::Remote {
                base_url,
                https_only,
            } => {
                let url = format!("{base_url}/{LATEST_MANIFEST_FILENAME}");
                let agent = Self::build_agent(
                    *https_only,
                    limits.connect_timeout,
                    limits.manifest_timeout,
                    limits.max_redirects,
                );
                let response = agent
                    .get(&url)
                    .call()
                    .map_err(|e| format!("failed to fetch manifest from '{url}': {e}"))?;

                if let Some(len) = response.body().content_length()
                    && len > limits.max_manifest_bytes
                {
                    return Err(format!(
                        "remote manifest Content-Length {len} exceeds limit {} bytes",
                        limits.max_manifest_bytes
                    ));
                }

                let mut reader = response.into_body().into_reader();
                read_bounded_to_vec(&mut reader, limits.max_manifest_bytes, "remote latest.json")
            }
        }
    }

    pub(crate) fn fetch_blob_to_file(
        &self,
        sha256: &str,
        expected_size: u64,
        dest_path: &Path,
        limits: &Limits,
    ) -> Result<(), String> {
        if !is_valid_sha256_hex(sha256) {
            return Err("refusing to fetch blob with invalid sha256 digest".to_string());
        }

        match self {
            Self::LocalDir { canonical_root } => {
                let blobs_dir = canonical_root.join("blobs");
                let safe_blob = match fs::symlink_metadata(&blobs_dir) {
                    Ok(_) => {
                        let canonical_blobs = ensure_child_dir_inside(
                            canonical_root,
                            &blobs_dir,
                            "feed blobs directory",
                        )?;
                        let blob_path = canonical_blobs.join(sha256);
                        ensure_regular_file_inside(&canonical_blobs, &blob_path, "feed blob")?
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        let flat_path = canonical_root.join(format!("blob-{sha256}"));
                        ensure_regular_file_inside(canonical_root, &flat_path, "feed blob")?
                    }
                    Err(e) => {
                        return Err(format!(
                            "failed to inspect feed blobs directory '{}': {e}",
                            blobs_dir.display()
                        ));
                    }
                };
                let mut f = File::open(&safe_blob).map_err(|e| {
                    format!("failed to open feed blob '{}': {e}", safe_blob.display())
                })?;
                stream_copy_and_verify(
                    &mut f,
                    dest_path,
                    expected_size,
                    sha256,
                    limits.max_file_bytes,
                    &format!("feed blob {sha256}"),
                )
            }
            Self::Remote {
                base_url,
                https_only,
            } => {
                let urls = if prefers_flat_blob_layout(base_url) {
                    [
                        format!("{base_url}/blob-{sha256}"),
                        format!("{base_url}/blobs/{sha256}"),
                    ]
                } else {
                    [
                        format!("{base_url}/blobs/{sha256}"),
                        format!("{base_url}/blob-{sha256}"),
                    ]
                };
                let agent = Self::build_agent(
                    *https_only,
                    limits.connect_timeout,
                    limits.blob_timeout,
                    limits.max_redirects,
                );
                let response = match agent.get(&urls[0]).call() {
                    Ok(resp) => resp,
                    Err(ureq::Error::StatusCode(404)) => {
                        agent.get(&urls[1]).call().map_err(|e| {
                            format!(
                                "failed to fetch blob from '{}' (or fallback '{}'): {e}",
                                urls[0], urls[1]
                            )
                        })?
                    }
                    Err(e) => return Err(format!("failed to fetch blob from '{}': {e}", urls[0])),
                };

                if let Some(len) = response.body().content_length() {
                    if len > limits.max_file_bytes {
                        return Err(format!(
                            "remote blob '{sha256}' Content-Length {len} exceeds limit {} bytes",
                            limits.max_file_bytes
                        ));
                    }
                    if len != expected_size {
                        return Err(format!(
                            "remote blob '{sha256}' Content-Length {len} does not match expected size {expected_size}"
                        ));
                    }
                }

                let mut reader = response.into_body().into_reader();
                stream_copy_and_verify(
                    &mut reader,
                    dest_path,
                    expected_size,
                    sha256,
                    limits.max_file_bytes,
                    &format!("remote blob {sha256}"),
                )
            }
        }
    }
}
