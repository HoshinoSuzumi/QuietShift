use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
pub use semver::Version;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

/// Current signed feed protocol version.
pub const PROTOCOL_VERSION: u32 = 2;

/// Maximum accepted SemVer string length in bytes.
pub const MAX_VERSION_LEN: usize = 128;

/// Outer signed envelope format identifier.
pub const ENVELOPE_FORMAT: &str = "qs-feed-envelope-v1";

/// Domain separation prefix prepended to manifest payload bytes before Ed25519 signing.
pub const SIGNATURE_DOMAIN: &[u8] = b"quietshift-feed-manifest-v1\n";

/// Filename of the signed manifest stored inside a staged release directory and per-release archive.
pub const MANIFEST_FILENAME: &str = "manifest.json";

/// Filename of the latest signed manifest at the root of a feed.
pub const LATEST_MANIFEST_FILENAME: &str = "latest.json";

/// Exact required filename set for every QuietShift release.
pub const REQUIRED_FILES: [&str; 4] = ["runtime.exe", "panel.exe", "agents.json", "bridge.exe"];

/// Maximum accepted manifest envelope size in bytes (64 KiB).
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// Maximum accepted size for a single release file (256 MiB).
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum accepted total size across all files in a release (512 MiB).
pub const MAX_TOTAL_RELEASE_BYTES: u64 = 512 * 1024 * 1024;

/// Signed manifest envelope stored as `latest.json` and `manifest.json`.
///
/// The Ed25519 signature covers `SIGNATURE_DOMAIN || payload.as_bytes()`,
/// authenticating the exact raw payload string before JSON deserialization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignedEnvelope {
    pub format: String,
    pub payload: String,
    pub signature: String,
}

/// Inner signed release manifest payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestPayload {
    pub protocol: u32,
    pub version: Version,
    pub published_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    pub files: Vec<ManifestFile>,
}

/// Metadata for a single file within a release.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// Parse and validate a 64-character hex-encoded Ed25519 public key.
pub fn parse_verifying_key(public_key_hex: &str) -> Result<VerifyingKey, String> {
    if public_key_hex.len() != 64 || !public_key_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(
            "invalid public key: expected exactly 64 ASCII hex characters (32 bytes)".to_string(),
        );
    }
    let decoded =
        hex::decode(public_key_hex).map_err(|e| format!("invalid public key hex encoding: {e}"))?;
    let key_bytes: [u8; 32] = decoded
        .try_into()
        .map_err(|_| "invalid public key length: expected 32 bytes".to_string())?;
    let vk = VerifyingKey::from_bytes(&key_bytes)
        .map_err(|e| format!("invalid Ed25519 public key point: {e}"))?;
    if vk.is_weak() {
        return Err("invalid Ed25519 public key: weak small-order key rejected".to_string());
    }
    Ok(vk)
}

/// Returns true iff `s` is strictly 64 lowercase ASCII hexadecimal characters.
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns true iff `s` is strictly 128 lowercase ASCII hexadecimal characters.
pub fn is_valid_signature_hex(s: &str) -> bool {
    s.len() == 128 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns the index in `REQUIRED_FILES` if `name` is an exact required release filename.
pub fn required_file_index(name: &str) -> Option<usize> {
    if name.contains('/') || name.contains('\\') || name.contains('\0') || name.contains("..") {
        return None;
    }
    REQUIRED_FILES.iter().position(|&req| req == name)
}

/// Validate path-safety and length invariants for a SemVer `Version`.
pub fn validate_version(version: &Version) -> Result<(), String> {
    let s = version.to_string();
    if s.is_empty()
        || s.len() > MAX_VERSION_LEN
        || s.contains('/')
        || s.contains('\\')
        || s.contains('\0')
        || s.contains("..")
    {
        return Err(format!("invalid manifest SemVer version: {s:?}"));
    }
    Ok(())
}

/// Parse and validate a canonical SemVer 2.0.0 version string.
pub fn parse_version(raw: &str) -> Result<Version, String> {
    if raw.is_empty() || raw.len() > MAX_VERSION_LEN {
        return Err(format!("invalid SemVer version {raw:?}"));
    }
    let version =
        Version::parse(raw).map_err(|e| format!("invalid SemVer version {raw:?}: {e}"))?;
    validate_version(&version)?;
    if version.to_string() != raw {
        return Err(format!("non-canonical SemVer version {raw:?}"));
    }
    Ok(version)
}

/// Returns true iff `candidate` has strictly higher SemVer 2.0.0 precedence than `current`.
///
/// Build metadata (`+...`) is ignored per SemVer 2.0.0 §11.
pub fn is_newer_version(candidate: &Version, current: &Version) -> bool {
    candidate.cmp_precedence(current) == Ordering::Greater
}

/// Validate all semantic invariants of a parsed `ManifestPayload`.
pub fn validate_payload(
    payload: &ManifestPayload,
    max_file_bytes: u64,
    max_total_bytes: u64,
) -> Result<(), String> {
    if payload.protocol != PROTOCOL_VERSION {
        return Err(format!(
            "unsupported manifest protocol version: got {}, expected {}",
            payload.protocol, PROTOCOL_VERSION
        ));
    }
    validate_version(&payload.version)?;
    if payload.published_at == 0 {
        return Err("invalid manifest published_at timestamp: must be > 0".to_string());
    }
    if let Some(exp) = payload.expires_at
        && exp < payload.published_at
    {
        return Err(format!(
            "invalid manifest expires_at ({exp}) < published_at ({})",
            payload.published_at
        ));
    }
    if payload.files.len() != REQUIRED_FILES.len() {
        return Err(format!(
            "invalid manifest file count: got {}, expected exactly {}",
            payload.files.len(),
            REQUIRED_FILES.len()
        ));
    }

    let mut seen = [false; REQUIRED_FILES.len()];
    let mut total_bytes: u64 = 0;

    for file in &payload.files {
        let Some(idx) = required_file_index(&file.name) else {
            return Err(format!(
                "manifest contains unexpected or disallowed filename: {:?}",
                file.name
            ));
        };
        if seen[idx] {
            return Err(format!(
                "manifest contains duplicate filename: {}",
                file.name
            ));
        }
        seen[idx] = true;

        if !is_valid_sha256_hex(&file.sha256) {
            return Err(format!(
                "manifest file '{}' has invalid sha256 (expected 64 lowercase hex chars)",
                file.name
            ));
        }
        if file.size > max_file_bytes {
            return Err(format!(
                "manifest file '{}' size {} exceeds limit {} bytes",
                file.name, file.size, max_file_bytes
            ));
        }
        total_bytes = total_bytes
            .checked_add(file.size)
            .ok_or_else(|| "manifest total release size overflow".to_string())?;
        if total_bytes > max_total_bytes {
            return Err(format!(
                "manifest total release size {} exceeds limit {} bytes",
                total_bytes, max_total_bytes
            ));
        }
    }

    for (idx, was_seen) in seen.iter().enumerate() {
        if !was_seen {
            return Err(format!(
                "manifest missing required release file: {}",
                REQUIRED_FILES[idx]
            ));
        }
    }

    Ok(())
}

/// Check optional manifest expiration timestamp against `now_unix` (seconds since Unix epoch).
pub fn check_not_expired(payload: &ManifestPayload, now_unix: u64) -> Result<(), String> {
    if let Some(exp) = payload.expires_at
        && now_unix > exp
    {
        return Err(format!(
            "manifest version {} expired at unix timestamp {} (current {})",
            payload.version, exp, now_unix
        ));
    }
    Ok(())
}

/// Current UTC time as whole seconds since the Unix epoch.
pub fn current_unix_secs() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|e| format!("system clock is before Unix epoch: {e}"))
}

fn build_signing_message(payload_json: &str) -> Vec<u8> {
    let mut msg = Vec::with_capacity(SIGNATURE_DOMAIN.len() + payload_json.len());
    msg.extend_from_slice(SIGNATURE_DOMAIN);
    msg.extend_from_slice(payload_json.as_bytes());
    msg
}

/// Sign a validated `ManifestPayload` and serialize the resulting `SignedEnvelope` as JSON bytes.
pub fn sign_payload(
    signing_key: &SigningKey,
    payload: &ManifestPayload,
) -> Result<(SignedEnvelope, Vec<u8>), String> {
    validate_payload(payload, MAX_FILE_BYTES, MAX_TOTAL_RELEASE_BYTES)?;
    let payload_json = serde_json::to_string(payload)
        .map_err(|e| format!("failed to serialize manifest payload: {e}"))?;
    let msg = build_signing_message(&payload_json);
    let sig = signing_key.sign(&msg);
    let envelope = SignedEnvelope {
        format: ENVELOPE_FORMAT.to_string(),
        payload: payload_json,
        signature: hex::encode(sig.to_bytes()),
    };
    let mut raw = serde_json::to_vec_pretty(&envelope)
        .map_err(|e| format!("failed to serialize signed envelope: {e}"))?;
    raw.push(b'\n');
    if raw.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!(
            "serialized signed manifest ({} bytes) exceeds limit ({} bytes)",
            raw.len(),
            MAX_MANIFEST_BYTES
        ));
    }
    Ok((envelope, raw))
}

/// Verify raw signed manifest envelope bytes against `public_key_hex` and enforce size/schema rules.
pub fn verify_manifest_bytes(
    raw: &[u8],
    public_key_hex: &str,
    max_manifest_bytes: u64,
    max_file_bytes: u64,
    max_total_bytes: u64,
) -> Result<(ManifestPayload, SignedEnvelope), String> {
    if raw.is_empty() {
        return Err("manifest is empty".to_string());
    }
    if raw.len() as u64 > max_manifest_bytes {
        return Err(format!(
            "manifest size {} exceeds limit {} bytes",
            raw.len(),
            max_manifest_bytes
        ));
    }

    let vk = parse_verifying_key(public_key_hex)?;

    let envelope: SignedEnvelope = serde_json::from_slice(raw)
        .map_err(|e| format!("failed to parse signed manifest envelope: {e}"))?;

    if envelope.format != ENVELOPE_FORMAT {
        return Err(format!(
            "unsupported manifest envelope format: got {:?}, expected {:?}",
            envelope.format, ENVELOPE_FORMAT
        ));
    }
    if !is_valid_signature_hex(&envelope.signature) {
        return Err(
            "invalid manifest signature encoding: expected 128 lowercase hex characters"
                .to_string(),
        );
    }

    let sig_bytes_vec = hex::decode(&envelope.signature)
        .map_err(|e| format!("failed to decode manifest signature hex: {e}"))?;
    let sig_bytes: [u8; 64] = sig_bytes_vec
        .try_into()
        .map_err(|_| "invalid signature byte length".to_string())?;
    let sig = Signature::from_bytes(&sig_bytes);

    let msg = build_signing_message(&envelope.payload);
    vk.verify_strict(&msg, &sig)
        .map_err(|_| "manifest Ed25519 signature verification failed".to_string())?;

    let payload: ManifestPayload = serde_json::from_str(&envelope.payload)
        .map_err(|e| format!("failed to parse verified manifest payload: {e}"))?;

    validate_payload(&payload, max_file_bytes, max_total_bytes)?;
    Ok((payload, envelope))
}
