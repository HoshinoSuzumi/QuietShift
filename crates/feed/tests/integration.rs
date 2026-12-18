use qs_feed::publisher::{PublishOptions, generate_key_file, publish_release, verify_feed};
use qs_feed::{MANIFEST_FILENAME, Version, parse_version, stage, verify};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static INT_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = INT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("qs-feed-int-{prefix}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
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

#[test]
fn end_to_end_local_feed_stage_incremental_reuse_and_verify() {
    let tmp = TempDir::new("e2e-local");
    let key_path = tmp.path().join("signing.key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let feed = tmp.path().join("feed");

    // Publish version 0.1.0+1
    let in1 = tmp.path().join("in1");
    write_release_inputs(
        &in1,
        b"MZ-runtime-v1",
        b"MZ-panel-v1",
        br#"{"agents":["a"]}"#,
        b"MZ-bridge-v1",
    );
    let r1 = publish_release(
        &key_path,
        &in1,
        &feed,
        PublishOptions {
            version: v("0.1.0+1"),
            ttl_secs: None,
        },
    )
    .unwrap();
    assert_eq!(r1.version, v("0.1.0+1"));
    assert_eq!(r1.blobs_written, 4);
    assert_eq!(r1.blobs_reused, 0);
    assert_eq!(verify_feed(&feed, &pubkey).unwrap(), v("0.1.0+1"));

    // Stage version 0.1.0+1 from fresh install (current_version = None, nonexistent current_dir)
    let active1 = tmp.path().join("active-1");
    let staged1 = stage(
        feed.to_str().unwrap(),
        &pubkey,
        None,
        &tmp.path().join("does-not-exist"),
        &active1,
    )
    .unwrap();
    assert_eq!(staged1, Some(v("0.1.0+1")));
    assert_eq!(verify(&active1, &pubkey).unwrap(), v("0.1.0+1"));

    // Re-staging with identical or higher-build-only version returns Ok(None) and does NOT create dest
    let dest_noop = tmp.path().join("dest-noop");
    let staged_same = stage(
        feed.to_str().unwrap(),
        &pubkey,
        Some(&v("0.1.0+1")),
        &active1,
        &dest_noop,
    )
    .unwrap();
    assert_eq!(staged_same, None);
    assert!(!dest_noop.exists());

    // Staging with current_version > latest (rollback protection) returns Ok(None)
    let dest_rollback = tmp.path().join("dest-rollback");
    let staged_older = stage(
        feed.to_str().unwrap(),
        &pubkey,
        Some(&v("9.0.0+99")),
        &active1,
        &dest_rollback,
    )
    .unwrap();
    assert_eq!(staged_older, None);
    assert!(!dest_rollback.exists());

    // Staging into an already-existing dest must fail
    let existing_dest = tmp.path().join("existing-dest");
    fs::create_dir(&existing_dest).unwrap();
    let err_exists = stage(
        feed.to_str().unwrap(),
        &pubkey,
        None,
        &active1,
        &existing_dest,
    )
    .unwrap_err();
    assert!(err_exists.contains("already exists"), "got: {err_exists}");

    // Publish version 0.1.1+2 with only agents.json changed
    let in2 = tmp.path().join("in2");
    write_release_inputs(
        &in2,
        b"MZ-runtime-v1",
        b"MZ-panel-v1",
        br#"{"agents":["a","b"]}"#,
        b"MZ-bridge-v1",
    );
    let r2 = publish_release(
        &key_path,
        &in2,
        &feed,
        PublishOptions {
            version: v("0.1.1+2"),
            ttl_secs: None,
        },
    )
    .unwrap();
    assert_eq!(r2.blobs_written, 1);
    assert_eq!(r2.blobs_reused, 3);

    // Build metadata alone (0.1.1+1 -> 0.1.1+2) must NOT be treated as a newer update!
    let dest_build_only = tmp.path().join("dest-build-only");
    assert_eq!(
        stage(
            feed.to_str().unwrap(),
            &pubkey,
            Some(&v("0.1.1+1")),
            &active1,
            &dest_build_only,
        )
        .unwrap(),
        None
    );
    assert!(!dest_build_only.exists());

    // Remove unchanged blobs from the local feed to PROVE stage() reuses verified copies from current_dir
    // without touching the feed for unchanged files!
    for unchanged in [
        sha256_hex(b"MZ-runtime-v1"),
        sha256_hex(b"MZ-panel-v1"),
        sha256_hex(b"MZ-bridge-v1"),
    ] {
        fs::remove_file(feed.join("blobs").join(unchanged)).unwrap();
    }

    let active2 = tmp.path().join("active-2");
    let staged2 = stage(
        feed.to_str().unwrap(),
        &pubkey,
        Some(&v("0.1.0+1")),
        &active1,
        &active2,
    )
    .unwrap();
    assert_eq!(staged2, Some(v("0.1.1+2")));
    assert_eq!(verify(&active2, &pubkey).unwrap(), v("0.1.1+2"));
    assert_eq!(
        fs::read(active2.join("agents.json")).unwrap(),
        br#"{"agents":["a","b"]}"#
    );

    // Prerelease -> stable upgrade precedence
    let in_rc = tmp.path().join("in-rc");
    write_release_inputs(
        &in_rc,
        b"MZ-runtime-rc",
        b"MZ-panel-v1",
        b"{}",
        b"MZ-bridge-v1",
    );
    publish_release(
        &key_path,
        &in_rc,
        &feed,
        PublishOptions {
            version: v("0.2.0-rc.1+3"),
            ttl_secs: None,
        },
    )
    .unwrap();
    let active_rc = tmp.path().join("active-rc");
    let staged_rc = stage(
        feed.to_str().unwrap(),
        &pubkey,
        Some(&v("0.1.1+2")),
        &active2,
        &active_rc,
    )
    .unwrap();
    assert_eq!(staged_rc, Some(v("0.2.0-rc.1+3")));

    let in_final = tmp.path().join("in-final");
    write_release_inputs(
        &in_final,
        b"MZ-runtime-rc",
        b"MZ-panel-v1",
        b"{\"ok\":1}",
        b"MZ-bridge-v1",
    );
    publish_release(
        &key_path,
        &in_final,
        &feed,
        PublishOptions {
            version: v("0.2.0+4"),
            ttl_secs: None,
        },
    )
    .unwrap();
    let active_final = tmp.path().join("active-final");
    let staged_final = stage(
        feed.to_str().unwrap(),
        &pubkey,
        Some(&v("0.2.0-rc.1+3")),
        &active_rc,
        &active_final,
    )
    .unwrap();
    assert_eq!(staged_final, Some(v("0.2.0+4")));
    assert_eq!(verify(&active_final, &pubkey).unwrap(), v("0.2.0+4"));
}

#[test]
fn corrupted_current_dir_file_falls_back_to_verified_feed_blob() {
    let tmp = TempDir::new("fallback");
    let key_path = tmp.path().join("key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let feed = tmp.path().join("feed");

    let in1 = tmp.path().join("in1");
    write_release_inputs(&in1, b"AAAA", b"BBBB", b"CCCC", b"DDDD");
    publish_release(
        &key_path,
        &in1,
        &feed,
        PublishOptions {
            version: v("0.1.0+1"),
            ttl_secs: None,
        },
    )
    .unwrap();

    // Create a current_dir with a corrupted same-size runtime.exe ("AXXA" instead of "AAAA")
    let cur = tmp.path().join("cur");
    write_release_inputs(&cur, b"AXXA", b"BBBB", b"CCCC", b"DDDD");

    let dest = tmp.path().join("staged");
    let res = stage(feed.to_str().unwrap(), &pubkey, None, &cur, &dest).unwrap();
    assert_eq!(res, Some(v("0.1.0+1")));
    assert_eq!(verify(&dest, &pubkey).unwrap(), v("0.1.0+1"));
    assert_eq!(fs::read(dest.join("runtime.exe")).unwrap(), b"AAAA");
}

#[test]
fn verify_rejects_every_kind_of_tampering() {
    let tmp = TempDir::new("tamper");
    let key1 = tmp.path().join("key1.json");
    let key2 = tmp.path().join("key2.json");
    let pub1 = generate_key_file(&key1, false).unwrap();
    let pub2 = generate_key_file(&key2, false).unwrap();

    let feed = tmp.path().join("feed");
    let in1 = tmp.path().join("in1");
    write_release_inputs(&in1, b"runtime-ok", b"panel-ok", b"{}", b"bridge-ok");
    publish_release(
        &key1,
        &in1,
        &feed,
        PublishOptions {
            version: v("0.1.4+5"),
            ttl_secs: None,
        },
    )
    .unwrap();

    let fresh_stage = |name: &str| -> PathBuf {
        let d = tmp.path().join(name);
        let rel = stage(
            feed.to_str().unwrap(),
            &pub1,
            None,
            &tmp.path().join("none"),
            &d,
        )
        .unwrap();
        assert_eq!(rel, Some(v("0.1.4+5")));
        d
    };

    // 1. Wrong public key
    let d1 = fresh_stage("d-wrong-key");
    assert!(verify(&d1, &pub2).is_err());

    // 2. Modified payload byte (same length)
    let d2 = fresh_stage("d-mod-byte");
    fs::write(d2.join("bridge.exe"), b"bridge-no").unwrap();
    assert!(verify(&d2, &pub1).is_err());

    // 3. Truncated payload file
    let d3 = fresh_stage("d-trunc");
    fs::write(d3.join("runtime.exe"), b"run").unwrap();
    assert!(verify(&d3, &pub1).is_err());

    // 4. Extra sideloaded file dropped into release directory
    let d4 = fresh_stage("d-extra-file");
    fs::write(d4.join("version.dll"), b"evil").unwrap();
    assert!(verify(&d4, &pub1).is_err());

    // 5. Extra subdirectory dropped into release directory
    let d5 = fresh_stage("d-extra-dir");
    fs::create_dir(d5.join("subdir")).unwrap();
    assert!(verify(&d5, &pub1).is_err());

    // 6. Missing required file
    let d6 = fresh_stage("d-missing-file");
    fs::remove_file(d6.join("panel.exe")).unwrap();
    assert!(verify(&d6, &pub1).is_err());

    // 7. Missing manifest.json
    let d7 = fresh_stage("d-missing-manifest");
    fs::remove_file(d7.join(MANIFEST_FILENAME)).unwrap();
    assert!(verify(&d7, &pub1).is_err());

    // 8. Tampered manifest.json payload (even changing only +build metadata)
    let d8 = fresh_stage("d-tamper-payload");
    let m = fs::read_to_string(d8.join(MANIFEST_FILENAME)).unwrap();
    let tampered = m.replacen(
        "\\\"version\\\":\\\"0.1.4+5\\\"",
        "\\\"version\\\":\\\"0.1.4+6\\\"",
        1,
    );
    assert_ne!(
        tampered, m,
        "tamper replacement must actually modify manifest"
    );
    fs::write(d8.join(MANIFEST_FILENAME), tampered).unwrap();
    assert!(verify(&d8, &pub1).is_err());

    // 9. Tampered 1 hex character in manifest.json signature
    let d9 = fresh_stage("d-tamper-sig");
    let m9 = fs::read_to_string(d9.join(MANIFEST_FILENAME)).unwrap();
    let mut env_json: serde_json::Value = serde_json::from_str(&m9).unwrap();
    let sig = env_json["signature"].as_str().unwrap().to_string();
    let flipped_first = if sig.starts_with('0') { '1' } else { '0' };
    let bad_sig = format!("{flipped_first}{}", &sig[1..]);
    env_json["signature"] = serde_json::Value::String(bad_sig);
    fs::write(
        d9.join(MANIFEST_FILENAME),
        serde_json::to_vec_pretty(&env_json).unwrap(),
    )
    .unwrap();
    assert!(verify(&d9, &pub1).is_err());

    // 10. Oversized manifest.json (> 64 KiB) rejected
    let d10 = fresh_stage("d-oversize-manifest");
    let mut huge = fs::read(d10.join(MANIFEST_FILENAME)).unwrap();
    huge.extend(std::iter::repeat_n(b' ', 70 * 1024));
    fs::write(d10.join(MANIFEST_FILENAME), huge).unwrap();
    assert!(verify(&d10, &pub1).is_err());
}

#[test]
fn publish_enforces_immutability_monotonicity_and_exact_input_set() {
    let tmp = TempDir::new("publish-rules");
    let key_path = tmp.path().join("key.json");
    let pubkey = generate_key_file(&key_path, false).unwrap();
    let feed = tmp.path().join("feed");

    let in1 = tmp.path().join("in1");
    write_release_inputs(&in1, b"r1", b"p1", b"{}", b"b1");

    // Missing required file rejected
    let in_missing = tmp.path().join("in-missing");
    fs::create_dir(&in_missing).unwrap();
    fs::write(in_missing.join("runtime.exe"), b"r").unwrap();
    fs::write(in_missing.join("panel.exe"), b"p").unwrap();
    fs::write(in_missing.join("agents.json"), b"{}").unwrap();
    assert!(
        publish_release(
            &key_path,
            &in_missing,
            &feed,
            PublishOptions {
                version: v("0.1.0+1"),
                ttl_secs: None,
            },
        )
        .is_err()
    );

    // Extra unexpected file in input dir rejected
    let in_extra = tmp.path().join("in-extra");
    write_release_inputs(&in_extra, b"r1", b"p1", b"{}", b"b1");
    fs::write(in_extra.join("notes.txt"), b"unexpected").unwrap();
    assert!(
        publish_release(
            &key_path,
            &in_extra,
            &feed,
            PublishOptions {
                version: v("0.1.0+1"),
                ttl_secs: None,
            },
        )
        .is_err()
    );

    // Publish version 0.1.0+4 succeeds
    publish_release(
        &key_path,
        &in1,
        &feed,
        PublishOptions {
            version: v("0.1.0+4"),
            ttl_secs: None,
        },
    )
    .unwrap();

    // Duplicate version 0.1.0+4 rejected (immutability)
    assert!(
        publish_release(
            &key_path,
            &in1,
            &feed,
            PublishOptions {
                version: v("0.1.0+4"),
                ttl_secs: None,
            },
        )
        .is_err()
    );

    // Build-metadata-only increment 0.1.0+5 rejected (equal SemVer precedence)
    assert!(
        publish_release(
            &key_path,
            &in1,
            &feed,
            PublishOptions {
                version: v("0.1.0+5"),
                ttl_secs: None,
            },
        )
        .is_err()
    );

    // Lower version 0.0.9+9 and prerelease 0.1.0-rc.1+9 rejected (monotonicity)
    for older in ["0.0.9+9", "0.1.0-rc.1+9"] {
        assert!(
            publish_release(
                &key_path,
                &in1,
                &feed,
                PublishOptions {
                    version: v(older),
                    ttl_secs: None,
                },
            )
            .is_err(),
            "expected older version {older} to be rejected"
        );
    }

    // Different key cannot publish to existing feed
    let key2 = tmp.path().join("key2.json");
    let _pub2 = generate_key_file(&key2, false).unwrap();
    assert!(
        publish_release(
            &key2,
            &in1,
            &feed,
            PublishOptions {
                version: v("0.1.1+5"),
                ttl_secs: None,
            },
        )
        .is_err()
    );

    // Corrupted existing blob in feed is detected before reusing
    let r1_blob = feed.join("blobs").join(sha256_hex(b"r1"));
    fs::write(&r1_blob, b"XX").unwrap();
    assert!(verify_feed(&feed, &pubkey).is_err());
    assert!(
        publish_release(
            &key_path,
            &in1,
            &feed,
            PublishOptions {
                version: v("0.1.1+5"),
                ttl_secs: None,
            },
        )
        .is_err()
    );
}

#[test]
fn cli_qs_publish_full_workflow() {
    let bin = env!("CARGO_BIN_EXE_qs-publish");
    let tmp = TempDir::new("cli");
    let key_path = tmp.path().join("offline.key.json");
    let in_dir = tmp.path().join("release-1");
    let feed_dir = tmp.path().join("feed");
    let stage_dir = tmp.path().join("staged-1");

    write_release_inputs(&in_dir, b"rt-1", b"pn-1", b"{\"ok\":true}", b"br-1");

    // 1. keygen
    let out = Command::new(bin)
        .args(["keygen", "--out", key_path.to_str().unwrap()])
        .output()
        .expect("run qs-publish keygen");
    assert!(
        out.status.success(),
        "keygen failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pubkey = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert_eq!(pubkey.len(), 64);

    // 2. keygen refuses overwrite without --force
    let out_dup = Command::new(bin)
        .args(["keygen", "--out", key_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out_dup.status.success());

    // 3. pubkey prints identical public key
    let out_pk = Command::new(bin)
        .args(["pubkey", "--key", key_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out_pk.status.success());
    assert_eq!(String::from_utf8(out_pk.stdout).unwrap().trim(), pubkey);

    // 4. publish version 0.1.0+4
    let out_pub = Command::new(bin)
        .args([
            "publish",
            "--key",
            key_path.to_str().unwrap(),
            "--input",
            in_dir.to_str().unwrap(),
            "--feed",
            feed_dir.to_str().unwrap(),
            "--version",
            "0.1.0+4",
        ])
        .output()
        .unwrap();
    assert!(
        out_pub.status.success(),
        "publish failed: {}",
        String::from_utf8_lossy(&out_pub.stderr)
    );

    // 5. verify-feed
    let out_vf = Command::new(bin)
        .args([
            "verify-feed",
            "--feed",
            feed_dir.to_str().unwrap(),
            "--pubkey",
            &pubkey,
        ])
        .output()
        .unwrap();
    assert!(
        out_vf.status.success(),
        "verify-feed failed: {}",
        String::from_utf8_lossy(&out_vf.stderr)
    );

    // 6. stage using library and verify-dir using CLI
    let staged = stage(
        feed_dir.to_str().unwrap(),
        &pubkey,
        None,
        &tmp.path().join("none"),
        &stage_dir,
    )
    .unwrap();
    assert_eq!(staged, Some(v("0.1.0+4")));

    let out_vd = Command::new(bin)
        .args([
            "verify-dir",
            "--dir",
            stage_dir.to_str().unwrap(),
            "--pubkey",
            &pubkey,
        ])
        .output()
        .unwrap();
    assert!(
        out_vd.status.success(),
        "verify-dir failed: {}",
        String::from_utf8_lossy(&out_vd.stderr)
    );
}
