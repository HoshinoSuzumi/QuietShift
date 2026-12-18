//! Signed release feed staging, activation verification, and offline publishing
//! for the QuietShift Windows desktop application.

mod io_util;
pub mod manifest;
pub mod publisher;
mod source;
mod stage;

pub use manifest::{
    ENVELOPE_FORMAT, LATEST_MANIFEST_FILENAME, MANIFEST_FILENAME, MAX_FILE_BYTES,
    MAX_MANIFEST_BYTES, MAX_TOTAL_RELEASE_BYTES, MAX_VERSION_LEN, ManifestFile, ManifestPayload,
    PROTOCOL_VERSION, REQUIRED_FILES, SIGNATURE_DOMAIN, SignedEnvelope, Version, is_newer_version,
    parse_version, validate_version,
};
pub use source::{BLOB_TIMEOUT_SECS, CONNECT_TIMEOUT_SECS, MANIFEST_TIMEOUT_SECS, MAX_REDIRECTS};
pub use stage::{stage, verify};

#[cfg(test)]
mod tests;
