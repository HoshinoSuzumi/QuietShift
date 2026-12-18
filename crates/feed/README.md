# `qs-feed` (`crates/feed`)

Signed release feed library and offline publisher CLI (`qs-publish`) for the QuietShift Windows desktop app.

`qs-feed` handles cryptographic manifest signing, incremental staging from an HTTPS base URL or local directory feed, and activation-time directory verification. Activation, restart, and rollback are owned by the parent application.

## Release Contract

Every release is a complete set of **exact** filenames:

- `runtime.exe`
- `panel.exe`
- `agents.json`
- `bridge.exe`

A staged/active release directory contains those 4 files plus `manifest.json` (the signed envelope) and nothing else. Extra files, subdirectories, symlinks, and Windows reparse points/junctions are rejected.

## Feed Layout & HTTPS Endpoints

Publishing builds an immutable local directory tree suitable for static HTTPS hosting (S3, R2, Nginx, Caddy, GitHub Pages, etc.):

```text
<feed_root>/
  latest.json                       # Signed envelope for the latest release
  releases/
    <semver>/
      manifest.json                 # Immutable archived copy of that release's envelope
  blobs/
    <sha256_lowercase_hex>          # Content-addressed immutable file payloads
```

Flat GitHub Releases layout is also supported (both local directory and HTTPS):

```text
https://github.com/<owner>/<repo>/releases/latest/download/
  latest.json
  blob-<sha256_lowercase_hex>
```

HTTPS client endpoints:

- Static feed (given `https://updates.example.com/quietshift`):
  - `GET https://updates.example.com/quietshift/latest.json`
  - `GET https://updates.example.com/quietshift/blobs/<sha256>` (falls back to `/blob-<sha256>` on HTTP 404)
- GitHub Releases feed (given `https://github.com/<owner>/<repo>/releases/latest/download` or `/releases/download/<tag>`):
  - `GET .../latest.json`
  - `GET .../blob-<sha256>` (falls back to `/blobs/<sha256>` on HTTP 404)

Blobs are fetched **only** for files missing or changed relative to `current_dir`.

Recommended static hosting upload order & caching:

1. Upload new `blobs/*` and `releases/<semver>/manifest.json` first (safe to cache with `Cache-Control: public, max-age=31536000, immutable`).
2. Upload `latest.json` last (use short or `no-cache` TTL so clients see new releases promptly). For GitHub Releases, upload all assets to a draft release before publishing atomically.

## Offline Publisher CLI (`qs-publish`)

`qs-publish` is 100% offline: it never touches the network, modifies system settings, or shells out to external tools.

```powershell
# 1. Generate an offline Ed25519 signing keypair (prints 64-hex public key to stdout)
qs-publish keygen --out C:\offline-keys\qs-release.key.json

# 2. Print the public key for an existing key file (embed this hex string in the app)
qs-publish pubkey --key C:\offline-keys\qs-release.key.json

# 3. Publish a new strictly increasing SemVer 2.0.0 release from a dir containing the 4 files
qs-publish publish `
  --key C:\offline-keys\qs-release.key.json `
  --input C:\builds\release-0.1.0.4 `
  --feed C:\feeds\quietshift `
  --version 0.1.0+4

# Optional: attach a freshness expiration window (in seconds) enforced during stage()
qs-publish publish `
  --key C:\offline-keys\qs-release.key.json `
  --input C:\builds\release-0.1.1.5 `
  --feed C:\feeds\quietshift `
  --version 0.1.1+5 `
  --ttl-secs 2592000

# 4. Verify a local feed or a staged release directory
qs-publish verify-feed --feed C:\feeds\quietshift --pubkey <64_HEX_PUBLIC_KEY>
qs-publish verify-dir  --dir  C:\staging\rel-0.1.1.5 --pubkey <64_HEX_PUBLIC_KEY>
```

Keep `<KEY_FILE>` strictly offline with restricted NTFS ACLs and never commit real signing keys to source control.

## Library API

```rust
use qs_feed::Version;
use std::path::Path;

// Stage a newer verified release into a non-existing directory `dest`.
// Returns Ok(Some(new_version)) if staged, Ok(None) if feed precedence <= current_version.
let staged: Option<Version> = qs_feed::stage(
    "https://github.com/owner/QuietShift/releases/latest/download", // or static HTTPS / local dir
    PUBLIC_KEY_HEX,
    current_version.as_ref(),
    Path::new(r"C:\ProgramData\QuietShift\current"),
    Path::new(r"C:\ProgramData\QuietShift\staging-next"),
)?;

// Verify a staged or active release directory before activation.
// Returns Ok(version) or Err(...) on any tampering.
let verified_version: Version = qs_feed::verify(
    Path::new(r"C:\ProgramData\QuietShift\staging-next"),
    PUBLIC_KEY_HEX,
)?;
```

## Security Properties & Limits

- **Signature**: Ed25519 `verify_strict` over `b"quietshift-feed-manifest-v1\n" || canonical_payload_json` before parsing the inner payload; rejects weak/small-order public keys.
- **Schema & Protocol**: Requires `format == "qs-feed-envelope-v1"`, `protocol == 2`, canonical SemVer 2.0.0 `version` (max 128 bytes, path-safe), `#[serde(deny_unknown_fields)]`, exact 4 required filenames, lowercase 64-hex SHA-256 digests. Build metadata (`+build`) is signed and preserved identically, while SemVer precedence comparison ignores `+build`.
- **Transport**: Remote sources require `https://` (`https_only(true)` blocks redirects to `http://`), Windows Schannel TLS (`native-tls-no-default` + `PlatformVerifier`), max 5 redirects, timeouts (10s connect, 15s manifest, 120s per blob).
- **Size limits**: Manifest <= 64 KiB, single file <= 256 MiB, total release <= 512 MiB; streamed in 64 KiB chunks with hard byte ceilings.
- **Incremental reuse**: Unchanged files matching expected size and SHA-256 in `current_dir` are stream-copied and re-hashed directly into `dest` without fetching from the feed.
- **Path traversal & symlink defense**: Rejects `..`, separators, percent-encoded traversal in URLs, symlinks, and Windows reparse points/junctions; verifies canonical path containment.

## Limitations

- **Single embedded root key**: No online key rotation, revocation list, or multi-signature threshold scheme yet; rotating keys requires shipping a release signed by the old key that updates the embedded public key.
- **Optional expiry (`--ttl-secs`)**: Freeze-attack protection relies on operators publishing with `--ttl-secs` and accurate client UTC clocks. `verify()` intentionally ignores `expires_at` so already-installed releases continue to launch offline after a feed window expires.
- **Whole-file deduplication**: Incremental staging reuses unchanged whole files from `current_dir`; binary delta patching (bsdiff/zstd-dict) within a changed `.exe` is not performed.
- **Platform TLS**: Uses OS-native TLS (`Schannel` on Windows) with the platform certificate store; no custom certificate pinning beyond Ed25519 manifest signing.
- **Activation/rollback out of scope**: Parent process owns atomic directory swap, process restart, and rollback.
