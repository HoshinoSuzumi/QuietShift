use crate::manifest::{
    ENVELOPE_FORMAT, LATEST_MANIFEST_FILENAME, MAX_FILE_BYTES, MAX_MANIFEST_BYTES,
    MAX_TOTAL_RELEASE_BYTES, MAX_VERSION_LEN, ManifestFile, ManifestPayload, PROTOCOL_VERSION,
    SIGNATURE_DOMAIN, SignedEnvelope, Version, current_unix_secs, parse_verifying_key,
    parse_version, sign_payload, verify_manifest_bytes,
};
use crate::publisher::{PublishOptions, generate_key_file, load_signing_key, publish_release};
use crate::source::{FeedSource, Limits};
use crate::stage::{stage, stage_internal, verify};
use ed25519_dalek::Signer;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qs-feed-unit-{prefix}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_release_inputs(dir: &Path, runtime: &[u8], panel: &[u8], agents: &[u8], bridge: &[u8]) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("runtime.exe"), runtime).unwrap();
    fs::write(dir.join("panel.exe"), panel).unwrap();
    fs::write(dir.join("agents.json"), agents).unwrap();
    fs::write(dir.join("bridge.exe"), bridge).unwrap();
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn v(raw: &str) -> Version {
    parse_version(raw).unwrap()
}

fn spawn_static_http_server(
    feed_root: PathBuf,
    expected_requests: usize,
    delay: Duration,
) -> (String, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);

    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                continue;
            }
            // Drain headers
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line == "\r\n" || line == "\n" => break,
                    Ok(_) => {}
                }
            }

            let req_path = request_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("/")
                .to_string();
            seen_clone.lock().unwrap().push(req_path.clone());

            if !delay.is_zero() {
                thread::sleep(delay);
            }

            let rel = req_path.trim_start_matches('/');
            let file_path = feed_root.join(rel);
            match fs::read(&file_path) {
                Ok(body) => {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&body);
                }
                Err(_) => {
                    let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found";
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
            let _ = stream.flush();
        }
    });

    (format!("http://127.0.0.1:{}", addr.port()), seen, handle)
}

#[test]
fn rejects_non_https_and_malformed_urls() {
    let bad_urls = [
        "",
        "   ",
        " http://example.com/feed",
        "http://example.com/feed",
        "http://127.0.0.1:8080/feed",
        "ftp://example.com/feed",
        "file:///C:/feed",
        "https://",
        "https://user:pass@example.com/feed",
        "https://example.com/feed?foo=bar",
        "https://example.com/feed#frag",
        "https://example.com/a/../b",
        "https://example.com/a/%2e%2e/b",
        "https://example.com/a/%2f/b",
        "https://example.com\\feed",
        "https://example.com/feed\n",
    ];
    for url in bad_urls {
        let res = FeedSource::parse(url, false);
        assert!(res.is_err(), "expected URL to be rejected: {url:?}");
    }

    assert!(FeedSource::parse("https://updates.example.com/quietshift", false).is_ok());
    assert!(FeedSource::parse("https://updates.example.com/quietshift/", false).is_ok());
    assert!(FeedSource::parse("https://updates.example.com:8443/v1", false).is_ok());
}

#[test]
fn rejects_invalid_and_weak_public_keys() {
    assert!(parse_verifying_key("").is_err());
    assert!(parse_verifying_key("deadbeef").is_err());
    assert!(parse_verifying_key(&"zz".repeat(32)).is_err());
    // Identity point (order 1, weak small-order Ed25519 point: 0x01 followed by 31 zero bytes).
    let identity_point_hex = format!("01{}", "00".repeat(31));
    assert!(parse_verifying_key(&identity_point_hex).is_err());
    // 0x00 * 32 is order-4 small-order point (also weak).
    let zero_point_hex = "00".repeat(32);
    assert!(parse_verifying_key(&zero_point_hex).is_err());
}

#[test]
fn rejects_signed_manifest_with_path_traversal_or_bad_protocol_or_bad_files() {
    let tmp = TempDir::new("bad-signed");
    let key_path = tmp.path().join("key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let sk = load_signing_key(&key_path).unwrap();

    let sign_raw = |payload_json: &str| -> Vec<u8> {
        let mut msg = SIGNATURE_DOMAIN.to_vec();
        msg.extend_from_slice(payload_json.as_bytes());
        let sig = sk.sign(&msg);
        let env = SignedEnvelope {
            format: ENVELOPE_FORMAT.to_string(),
            payload: payload_json.to_string(),
            signature: hex::encode(sig.to_bytes()),
        };
        serde_json::to_vec(&env).unwrap()
    };

    let h = sha256_hex(b"abc");

    // Wrong protocol version
    let bad_proto = serde_json::json!({
        "protocol": PROTOCOL_VERSION + 1,
        "version": "0.1.0+1",
        "published_at": 1700000000,
        "files": [
            {"name": "runtime.exe", "size": 3, "sha256": h},
            {"name": "panel.exe", "size": 3, "sha256": h},
            {"name": "agents.json", "size": 3, "sha256": h},
            {"name": "bridge.exe", "size": 3, "sha256": h},
        ]
    });
    assert!(
        verify_manifest_bytes(
            &sign_raw(&bad_proto.to_string()),
            &pubkey,
            MAX_MANIFEST_BYTES,
            MAX_FILE_BYTES,
            MAX_TOTAL_RELEASE_BYTES
        )
        .is_err()
    );

    // Legacy v1 integer release payload rejected
    let legacy_v1 = serde_json::json!({
        "protocol": 1,
        "release": 1,
        "published_at": 1700000000,
        "files": [
            {"name": "runtime.exe", "size": 3, "sha256": h},
            {"name": "panel.exe", "size": 3, "sha256": h},
            {"name": "agents.json", "size": 3, "sha256": h},
            {"name": "bridge.exe", "size": 3, "sha256": h},
        ]
    });
    assert!(
        verify_manifest_bytes(
            &sign_raw(&legacy_v1.to_string()),
            &pubkey,
            MAX_MANIFEST_BYTES,
            MAX_FILE_BYTES,
            MAX_TOTAL_RELEASE_BYTES
        )
        .is_err()
    );

    // Invalid / non-SemVer / oversized versions rejected
    let too_long_ver = format!("0.1.0+{}", "1".repeat(MAX_VERSION_LEN));
    for bad_ver in ["", "1", "0.1.0.4", "v0.1.0", "01.0.0", &too_long_ver] {
        let bad_ver_payload = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "version": bad_ver,
            "published_at": 1700000000,
            "files": [
                {"name": "runtime.exe", "size": 3, "sha256": h},
                {"name": "panel.exe", "size": 3, "sha256": h},
                {"name": "agents.json", "size": 3, "sha256": h},
                {"name": "bridge.exe", "size": 3, "sha256": h},
            ]
        });
        assert!(
            verify_manifest_bytes(
                &sign_raw(&bad_ver_payload.to_string()),
                &pubkey,
                MAX_MANIFEST_BYTES,
                MAX_FILE_BYTES,
                MAX_TOTAL_RELEASE_BYTES
            )
            .is_err(),
            "expected version {bad_ver:?} to be rejected"
        );
    }

    // Path traversal filename
    let bad_traversal = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "version": "0.1.0+1",
        "published_at": 1700000000,
        "files": [
            {"name": "../runtime.exe", "size": 3, "sha256": h},
            {"name": "panel.exe", "size": 3, "sha256": h},
            {"name": "agents.json", "size": 3, "sha256": h},
            {"name": "bridge.exe", "size": 3, "sha256": h},
        ]
    });
    assert!(
        verify_manifest_bytes(
            &sign_raw(&bad_traversal.to_string()),
            &pubkey,
            MAX_MANIFEST_BYTES,
            MAX_FILE_BYTES,
            MAX_TOTAL_RELEASE_BYTES
        )
        .is_err()
    );

    // Duplicate filename
    let bad_dup = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "version": "0.1.0+1",
        "published_at": 1700000000,
        "files": [
            {"name": "runtime.exe", "size": 3, "sha256": h},
            {"name": "runtime.exe", "size": 3, "sha256": h},
            {"name": "agents.json", "size": 3, "sha256": h},
            {"name": "bridge.exe", "size": 3, "sha256": h},
        ]
    });
    assert!(
        verify_manifest_bytes(
            &sign_raw(&bad_dup.to_string()),
            &pubkey,
            MAX_MANIFEST_BYTES,
            MAX_FILE_BYTES,
            MAX_TOTAL_RELEASE_BYTES
        )
        .is_err()
    );

    // Extra 5th file
    let bad_extra = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "version": "0.1.0+1",
        "published_at": 1700000000,
        "files": [
            {"name": "runtime.exe", "size": 3, "sha256": h},
            {"name": "panel.exe", "size": 3, "sha256": h},
            {"name": "agents.json", "size": 3, "sha256": h},
            {"name": "bridge.exe", "size": 3, "sha256": h},
            {"name": "evil.dll", "size": 3, "sha256": h},
        ]
    });
    assert!(
        verify_manifest_bytes(
            &sign_raw(&bad_extra.to_string()),
            &pubkey,
            MAX_MANIFEST_BYTES,
            MAX_FILE_BYTES,
            MAX_TOTAL_RELEASE_BYTES
        )
        .is_err()
    );

    // Uppercase sha256 rejected
    let upper_h = h.to_ascii_uppercase();
    let bad_hash = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "version": "0.1.0+1",
        "published_at": 1700000000,
        "files": [
            {"name": "runtime.exe", "size": 3, "sha256": upper_h},
            {"name": "panel.exe", "size": 3, "sha256": h},
            {"name": "agents.json", "size": 3, "sha256": h},
            {"name": "bridge.exe", "size": 3, "sha256": h},
        ]
    });
    assert!(
        verify_manifest_bytes(
            &sign_raw(&bad_hash.to_string()),
            &pubkey,
            MAX_MANIFEST_BYTES,
            MAX_FILE_BYTES,
            MAX_TOTAL_RELEASE_BYTES
        )
        .is_err()
    );

    // Unknown field in payload rejected
    let unknown_field = serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "version": "0.1.0+1",
        "published_at": 1700000000,
        "sneaky": true,
        "files": [
            {"name": "runtime.exe", "size": 3, "sha256": h},
            {"name": "panel.exe", "size": 3, "sha256": h},
            {"name": "agents.json", "size": 3, "sha256": h},
            {"name": "bridge.exe", "size": 3, "sha256": h},
        ]
    });
    assert!(
        verify_manifest_bytes(
            &sign_raw(&unknown_field.to_string()),
            &pubkey,
            MAX_MANIFEST_BYTES,
            MAX_FILE_BYTES,
            MAX_TOTAL_RELEASE_BYTES
        )
        .is_err()
    );
}

#[test]
fn http_transport_fetches_only_changed_bytes_and_reuses_current_dir() {
    let tmp = TempDir::new("http-incremental");
    let key_path = tmp.path().join("key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let feed_dir = tmp.path().join("feed");

    // Publish release 0.1.0+1
    let in1 = tmp.path().join("in1");
    write_release_inputs(&in1, b"runtime-v1", b"panel-v1", b"{\"v\":1}", b"bridge-v1");
    publish_release(
        &key_path,
        &in1,
        &feed_dir,
        PublishOptions {
            version: v("0.1.0+1"),
            ttl_secs: None,
        },
    )
    .unwrap();

    // Stage release 0.1.0+1 locally into cur_dir
    let cur_dir = tmp.path().join("current-v1");
    let r1 = stage(
        feed_dir.to_str().unwrap(),
        &pubkey,
        None,
        &tmp.path().join("nonexistent"),
        &cur_dir,
    )
    .unwrap();
    assert_eq!(r1, Some(v("0.1.0+1")));

    // Publish release 0.1.1+2 with ONLY panel.exe changed
    let in2 = tmp.path().join("in2");
    let new_panel = b"panel-v2-changed-payload";
    write_release_inputs(&in2, b"runtime-v1", new_panel, b"{\"v\":1}", b"bridge-v1");
    let rep2 = publish_release(
        &key_path,
        &in2,
        &feed_dir,
        PublishOptions {
            version: v("0.1.1+2"),
            ttl_secs: None,
        },
    )
    .unwrap();
    assert_eq!(rep2.blobs_written, 1);
    assert_eq!(rep2.blobs_reused, 3);

    // Serve feed over local HTTP and count EXACT requests: must be ONLY latest.json + 1 changed blob!
    let (base_url, seen, server) = spawn_static_http_server(feed_dir.clone(), 2, Duration::ZERO);
    let dest2 = tmp.path().join("stage-v2");
    let now = current_unix_secs().unwrap();
    let res = stage_internal(
        &base_url,
        &pubkey,
        Some(&v("0.1.0+1")),
        &cur_dir,
        &dest2,
        &Limits::default(),
        now,
        true,
    )
    .unwrap();
    server.join().unwrap();

    assert_eq!(res, Some(v("0.1.1+2")));
    assert_eq!(verify(&dest2, &pubkey).unwrap(), v("0.1.1+2"));
    assert_eq!(fs::read(dest2.join("panel.exe")).unwrap(), new_panel);

    let reqs = seen.lock().unwrap().clone();
    assert_eq!(
        reqs,
        vec![
            format!("/{LATEST_MANIFEST_FILENAME}"),
            format!("/blobs/{}", sha256_hex(new_panel)),
        ],
        "client must fetch ONLY latest.json and the single changed blob"
    );
}

#[test]
fn http_transport_enforces_timeout_and_cleans_up_dest() {
    let tmp = TempDir::new("http-timeout");
    let key_path = tmp.path().join("key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let feed_dir = tmp.path().join("feed");
    let in1 = tmp.path().join("in1");
    write_release_inputs(&in1, b"r1", b"p1", b"{}", b"b1");
    publish_release(
        &key_path,
        &in1,
        &feed_dir,
        PublishOptions {
            version: v("0.1.0+1"),
            ttl_secs: None,
        },
    )
    .unwrap();

    // Server delays 400ms, client manifest timeout is 80ms -> must fail cleanly!
    let (base_url, _seen, server) =
        spawn_static_http_server(feed_dir.clone(), 1, Duration::from_millis(400));
    let dest = tmp.path().join("stage-timeout");
    let limits = Limits {
        connect_timeout: Duration::from_millis(100),
        manifest_timeout: Duration::from_millis(80),
        blob_timeout: Duration::from_millis(80),
        ..Limits::default()
    };
    let err = stage_internal(
        &base_url,
        &pubkey,
        None,
        &tmp.path().join("none"),
        &dest,
        &limits,
        current_unix_secs().unwrap(),
        true,
    )
    .unwrap_err();
    server.join().unwrap();

    assert!(
        err.to_lowercase().contains("timeout") || err.contains("failed to fetch"),
        "unexpected error: {err}"
    );
    assert!(!dest.exists(), "failed stage must not leave dest behind");
}

#[test]
fn enforces_file_size_and_manifest_size_limits_and_cleans_up_dest() {
    let tmp = TempDir::new("size-limits");
    let key_path = tmp.path().join("key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let feed_dir = tmp.path().join("feed");
    let in1 = tmp.path().join("in1");
    write_release_inputs(&in1, &[b'R'; 2048], b"p1", b"{}", b"b1");
    publish_release(
        &key_path,
        &in1,
        &feed_dir,
        PublishOptions {
            version: v("0.1.0+1"),
            ttl_secs: None,
        },
    )
    .unwrap();

    // Tiny file size limit (1024 bytes) rejects 2048-byte runtime.exe
    let dest1 = tmp.path().join("stage-too-big-file");
    let small_file_limits = Limits {
        max_file_bytes: 1024,
        ..Limits::default()
    };
    let err = stage_internal(
        feed_dir.to_str().unwrap(),
        &pubkey,
        None,
        &tmp.path().join("none"),
        &dest1,
        &small_file_limits,
        current_unix_secs().unwrap(),
        false,
    )
    .unwrap_err();
    assert!(err.contains("exceeds limit"), "unexpected error: {err}");
    assert!(!dest1.exists());

    // Tiny manifest limit (128 bytes) rejects manifest
    let dest2 = tmp.path().join("stage-too-big-manifest");
    let small_manifest_limits = Limits {
        max_manifest_bytes: 128,
        ..Limits::default()
    };
    let err2 = stage_internal(
        feed_dir.to_str().unwrap(),
        &pubkey,
        None,
        &tmp.path().join("none"),
        &dest2,
        &small_manifest_limits,
        current_unix_secs().unwrap(),
        false,
    )
    .unwrap_err();
    assert!(
        err2.contains("exceeds maximum allowed size"),
        "unexpected error: {err2}"
    );
    assert!(!dest2.exists());
}

#[test]
fn expiry_blocks_stale_stage_but_allows_activation_verify() {
    let tmp = TempDir::new("expiry");
    let key_path = tmp.path().join("key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let feed_dir = tmp.path().join("feed");
    let in1 = tmp.path().join("in1");
    write_release_inputs(&in1, b"r1", b"p1", b"{}", b"b1");

    let rep = publish_release(
        &key_path,
        &in1,
        &feed_dir,
        PublishOptions {
            version: v("0.1.0+1"),
            ttl_secs: Some(60),
        },
    )
    .unwrap();
    let exp = rep.expires_at.unwrap();

    // Staging after expires_at fails
    let dest_expired = tmp.path().join("stage-expired");
    let err = stage_internal(
        feed_dir.to_str().unwrap(),
        &pubkey,
        None,
        &tmp.path().join("none"),
        &dest_expired,
        &Limits::default(),
        exp + 1,
        false,
    )
    .unwrap_err();
    assert!(err.contains("expired"), "unexpected error: {err}");
    assert!(!dest_expired.exists());

    // Staging before expires_at succeeds
    let dest_ok = tmp.path().join("stage-ok");
    let staged = stage_internal(
        feed_dir.to_str().unwrap(),
        &pubkey,
        None,
        &tmp.path().join("none"),
        &dest_ok,
        &Limits::default(),
        exp,
        false,
    )
    .unwrap();
    assert_eq!(staged, Some(v("0.1.0+1")));

    // Activation verify() remains valid regardless of expires_at
    assert_eq!(verify(&dest_ok, &pubkey).unwrap(), v("0.1.0+1"));
}

#[test]
fn sign_payload_and_verify_roundtrip() {
    let tmp = TempDir::new("sign-rt");
    let key_path = tmp.path().join("k.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let sk = load_signing_key(&key_path).unwrap();

    let payload = ManifestPayload {
        protocol: PROTOCOL_VERSION,
        version: v("0.2.0-rc.1+7"),
        published_at: 1_750_000_000,
        expires_at: Some(1_750_086_400),
        files: vec![
            ManifestFile {
                name: "runtime.exe".into(),
                size: 2,
                sha256: sha256_hex(b"r7"),
            },
            ManifestFile {
                name: "panel.exe".into(),
                size: 2,
                sha256: sha256_hex(b"p7"),
            },
            ManifestFile {
                name: "agents.json".into(),
                size: 2,
                sha256: sha256_hex(b"{}"),
            },
            ManifestFile {
                name: "bridge.exe".into(),
                size: 2,
                sha256: sha256_hex(b"b7"),
            },
        ],
    };

    let (_env, raw) = sign_payload(&sk, &payload).unwrap();
    let (verified, _) = verify_manifest_bytes(
        &raw,
        &pubkey,
        MAX_MANIFEST_BYTES,
        MAX_FILE_BYTES,
        MAX_TOTAL_RELEASE_BYTES,
    )
    .unwrap();
    assert_eq!(verified, payload);
}

#[test]
fn http_transport_rejects_tampered_blob_and_cleans_up_dest() {
    let tmp = TempDir::new("http-tamper-blob");
    let key_path = tmp.path().join("key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let feed_dir = tmp.path().join("feed");
    let in1 = tmp.path().join("in1");
    write_release_inputs(&in1, b"runtime-good", b"panel-good", b"{}", b"bridge-good");
    publish_release(
        &key_path,
        &in1,
        &feed_dir,
        PublishOptions {
            version: v("0.1.0+1"),
            ttl_secs: None,
        },
    )
    .unwrap();

    // Corrupt panel.exe blob on the feed server (same byte length, different content).
    let panel_blob = feed_dir.join("blobs").join(sha256_hex(b"panel-good"));
    fs::write(&panel_blob, b"panel-EVIL").unwrap();

    let (base_url, _seen, server) = spawn_static_http_server(feed_dir.clone(), 5, Duration::ZERO);
    let dest = tmp.path().join("stage-tampered-remote");
    let err = stage_internal(
        &base_url,
        &pubkey,
        None,
        &tmp.path().join("none"),
        &dest,
        &Limits::default(),
        current_unix_secs().unwrap(),
        true,
    )
    .unwrap_err();
    // Server might still wait for remaining requests; detach or connect once?
    // Notice runtime.exe is first in REQUIRED_FILES, then panel.exe fails (3 requests total: latest.json, runtime, panel).
    drop(server);

    assert!(err.contains("sha256 mismatch"), "unexpected error: {err}");
    assert!(
        !dest.exists(),
        "partial staging dir must be removed on blob mismatch"
    );
}

#[test]
fn http_transport_rejects_oversized_streaming_manifest_without_content_length() {
    let tmp = TempDir::new("http-stream-oversize");
    let key_path = tmp.path().join("key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            loop {
                let mut hdr = String::new();
                match reader.read_line(&mut hdr) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if hdr == "\r\n" || hdr == "\n" => break,
                    Ok(_) => {}
                }
            }
            // Send HTTP/1.0 response with NO Content-Length header and > 512 bytes of body
            let _ = stream.write_all(b"HTTP/1.0 200 OK\r\nConnection: close\r\n\r\n");
            let chunk = [b'A'; 1024];
            let _ = stream.write_all(&chunk);
            let _ = stream.flush();
        }
    });

    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let dest = tmp.path().join("stage-oversize-stream");
    let limits = Limits {
        max_manifest_bytes: 512,
        ..Limits::default()
    };
    let err = stage_internal(
        &base_url,
        &pubkey,
        None,
        &tmp.path().join("none"),
        &dest,
        &limits,
        current_unix_secs().unwrap(),
        true,
    )
    .unwrap_err();
    handle.join().unwrap();

    assert!(
        err.contains("exceeds maximum allowed size"),
        "unexpected error: {err}"
    );
    assert!(!dest.exists());
}

#[test]
fn http_transport_supports_flat_blob_layout_for_github_releases() {
    let tmp = TempDir::new("http-flat-blobs");
    let key_path = tmp.path().join("key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let feed_dir = tmp.path().join("feed");
    let in1 = tmp.path().join("in1");
    write_release_inputs(&in1, b"rt-gh", b"pn-gh", b"{\"gh\":true}", b"br-gh");
    let rep = publish_release(
        &key_path,
        &in1,
        &feed_dir,
        PublishOptions {
            version: v("0.1.0+4"),
            ttl_secs: None,
        },
    )
    .unwrap();

    // Case 1: Flat GitHub Releases path (/releases/latest/download) fetches blob-<sha256> directly.
    let gh_root = tmp.path().join("gh-root");
    let gh_dl = gh_root.join("releases/latest/download");
    fs::create_dir_all(&gh_dl).unwrap();
    fs::copy(
        feed_dir.join(LATEST_MANIFEST_FILENAME),
        gh_dl.join(LATEST_MANIFEST_FILENAME),
    )
    .unwrap();
    for f in &rep.files {
        fs::copy(
            feed_dir.join("blobs").join(&f.sha256),
            gh_dl.join(format!("blob-{}", f.sha256)),
        )
        .unwrap();
    }

    let (base_url, seen, server) = spawn_static_http_server(gh_root, 5, Duration::ZERO);
    let gh_source = format!("{base_url}/releases/latest/download");
    let dest_gh = tmp.path().join("stage-gh");
    let staged = stage_internal(
        &gh_source,
        &pubkey,
        None,
        &tmp.path().join("none"),
        &dest_gh,
        &Limits::default(),
        current_unix_secs().unwrap(),
        true,
    )
    .unwrap();
    server.join().unwrap();
    assert_eq!(staged, Some(v("0.1.0+4")));
    assert_eq!(verify(&dest_gh, &pubkey).unwrap(), v("0.1.0+4"));
    let reqs = seen.lock().unwrap().clone();
    assert!(
        reqs.iter()
            .skip(1)
            .all(|r| r.starts_with("/releases/latest/download/blob-")),
        "expected flat blob-<sha256> requests without 404 probe: {reqs:?}"
    );

    // Case 2: Generic HTTP base URL tries blobs/<sha256> first and falls back to blob-<sha256> on 404.
    let (fb_url, fb_seen, fb_server) = spawn_static_http_server(gh_dl.clone(), 9, Duration::ZERO);
    let dest_fb = tmp.path().join("stage-fb");
    let staged_fb = stage_internal(
        &fb_url,
        &pubkey,
        None,
        &tmp.path().join("none"),
        &dest_fb,
        &Limits::default(),
        current_unix_secs().unwrap(),
        true,
    )
    .unwrap();
    fb_server.join().unwrap();
    assert_eq!(staged_fb, Some(v("0.1.0+4")));
    let fb_reqs = fb_seen.lock().unwrap().clone();
    assert!(fb_reqs.iter().any(|r| r.starts_with("/blobs/")));
    assert!(fb_reqs.iter().any(|r| r.starts_with("/blob-")));

    // Case 3: Local directory flat layout (latest.json + blob-<sha256>, no blobs/ dir).
    let dest_local = tmp.path().join("stage-local-flat");
    let staged_local = stage(
        gh_dl.to_str().unwrap(),
        &pubkey,
        None,
        &tmp.path().join("none"),
        &dest_local,
    )
    .unwrap();
    assert_eq!(staged_local, Some(v("0.1.0+4")));
    assert_eq!(verify(&dest_local, &pubkey).unwrap(), v("0.1.0+4"));
}
