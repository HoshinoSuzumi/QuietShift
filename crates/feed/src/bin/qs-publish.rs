use qs_feed::publisher::{
    PublishOptions, generate_key_file, public_key_hex_from_key_file, publish_release, verify_feed,
};
use qs_feed::{Version, parse_version, verify};
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

fn print_usage() {
    eprintln!(
        "\
qs-publish {} — Offline signed release feed publisher for QuietShift

USAGE:
  qs-publish keygen      --out <KEY_FILE> [--force]
  qs-publish pubkey      --key <KEY_FILE>
  qs-publish publish     --key <KEY_FILE> --input <RELEASE_DIR> --feed <FEED_DIR> --version <SEMVER> [--ttl-secs <U64>]
  qs-publish verify-feed --feed <FEED_DIR> --pubkey <PUBLIC_KEY_HEX>
  qs-publish verify-dir  --dir <STAGED_DIR> --pubkey <PUBLIC_KEY_HEX>

REQUIRED FILES IN <RELEASE_DIR>:
  runtime.exe, panel.exe, agents.json, bridge.exe

NOTES:
  - 100% offline: never connects to the network or modifies system settings.
  - Versions use SemVer 2.0.0 (e.g. 0.1.0+4) with strictly increasing precedence and immutable archives.
  - Build metadata (+build) alone does not increase SemVer precedence.
  - Keep <KEY_FILE> offline with restricted OS permissions; never commit it to source.
",
        env!("CARGO_PKG_VERSION")
    );
}

fn next_value(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn set_once<T>(slot: &mut Option<T>, val: T, flag: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("duplicate flag {flag}"));
    }
    *slot = Some(val);
    Ok(())
}

fn cmd_keygen(args: &[String]) -> Result<(), String> {
    let mut out: Option<PathBuf> = None;
    let mut force = false;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--out" => set_once(
                &mut out,
                PathBuf::from(next_value(args, &mut i, "--out")?),
                "--out",
            )?,
            "--force" => force = true,
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other => return Err(format!("unknown argument for keygen: {other}")),
        }
        i += 1;
    }

    let out_path = out.ok_or_else(|| "keygen requires --out <KEY_FILE>".to_string())?;
    let pubkey_hex = generate_key_file(&out_path, force)?;
    println!("{pubkey_hex}");
    eprintln!(
        "Wrote Ed25519 signing key to '{}'. Keep this file offline and restrict file permissions.",
        out_path.display()
    );
    Ok(())
}

fn cmd_pubkey(args: &[String]) -> Result<(), String> {
    let mut key: Option<PathBuf> = None;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--key" => set_once(
                &mut key,
                PathBuf::from(next_value(args, &mut i, "--key")?),
                "--key",
            )?,
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other => return Err(format!("unknown argument for pubkey: {other}")),
        }
        i += 1;
    }

    let key_path = key.ok_or_else(|| "pubkey requires --key <KEY_FILE>".to_string())?;
    let pubkey_hex = public_key_hex_from_key_file(&key_path)?;
    println!("{pubkey_hex}");
    Ok(())
}

fn cmd_publish(args: &[String]) -> Result<(), String> {
    let mut key: Option<PathBuf> = None;
    let mut input: Option<PathBuf> = None;
    let mut feed: Option<PathBuf> = None;
    let mut version: Option<Version> = None;
    let mut ttl_secs: Option<u64> = None;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--key" => set_once(
                &mut key,
                PathBuf::from(next_value(args, &mut i, "--key")?),
                "--key",
            )?,
            "--input" => set_once(
                &mut input,
                PathBuf::from(next_value(args, &mut i, "--input")?),
                "--input",
            )?,
            "--feed" => set_once(
                &mut feed,
                PathBuf::from(next_value(args, &mut i, "--feed")?),
                "--feed",
            )?,
            "--version" => {
                let raw = next_value(args, &mut i, "--version")?;
                let parsed = parse_version(&raw)?;
                set_once(&mut version, parsed, "--version")?;
            }
            "--ttl-secs" => {
                let raw = next_value(args, &mut i, "--ttl-secs")?;
                let parsed: u64 = raw
                    .parse()
                    .map_err(|_| format!("invalid --ttl-secs value '{raw}': expected u64"))?;
                set_once(&mut ttl_secs, parsed, "--ttl-secs")?;
            }
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other => return Err(format!("unknown argument for publish: {other}")),
        }
        i += 1;
    }

    let key_path = key.ok_or_else(|| "publish requires --key <KEY_FILE>".to_string())?;
    let input_dir = input.ok_or_else(|| "publish requires --input <RELEASE_DIR>".to_string())?;
    let feed_dir = feed.ok_or_else(|| "publish requires --feed <FEED_DIR>".to_string())?;
    let ver = version.ok_or_else(|| "publish requires --version <SEMVER>".to_string())?;

    let report = publish_release(
        &key_path,
        &input_dir,
        &feed_dir,
        PublishOptions {
            version: ver,
            ttl_secs,
        },
    )?;

    println!("Published version {}", report.version);
    println!("  public_key:   {}", report.public_key_hex);
    println!("  published_at: {}", report.published_at);
    if let Some(exp) = report.expires_at {
        println!("  expires_at:   {exp}");
    }
    println!(
        "  blobs:        {} written, {} reused",
        report.blobs_written, report.blobs_reused
    );
    for f in &report.files {
        println!(
            "  file:         {} ({} bytes) sha256={}",
            f.name, f.size, f.sha256
        );
    }
    Ok(())
}

fn cmd_verify_feed(args: &[String]) -> Result<(), String> {
    let mut feed: Option<PathBuf> = None;
    let mut pubkey: Option<String> = None;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--feed" => set_once(
                &mut feed,
                PathBuf::from(next_value(args, &mut i, "--feed")?),
                "--feed",
            )?,
            "--pubkey" => set_once(
                &mut pubkey,
                next_value(args, &mut i, "--pubkey")?,
                "--pubkey",
            )?,
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other => return Err(format!("unknown argument for verify-feed: {other}")),
        }
        i += 1;
    }

    let feed_dir = feed.ok_or_else(|| "verify-feed requires --feed <FEED_DIR>".to_string())?;
    let pubkey_hex =
        pubkey.ok_or_else(|| "verify-feed requires --pubkey <PUBLIC_KEY_HEX>".to_string())?;
    let ver = verify_feed(&feed_dir, &pubkey_hex)?;
    println!("Verified feed version {ver}");
    Ok(())
}

fn cmd_verify_dir(args: &[String]) -> Result<(), String> {
    let mut dir: Option<PathBuf> = None;
    let mut pubkey: Option<String> = None;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--dir" => set_once(
                &mut dir,
                PathBuf::from(next_value(args, &mut i, "--dir")?),
                "--dir",
            )?,
            "--pubkey" => set_once(
                &mut pubkey,
                next_value(args, &mut i, "--pubkey")?,
                "--pubkey",
            )?,
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other => return Err(format!("unknown argument for verify-dir: {other}")),
        }
        i += 1;
    }

    let dir_path = dir.ok_or_else(|| "verify-dir requires --dir <STAGED_DIR>".to_string())?;
    let pubkey_hex =
        pubkey.ok_or_else(|| "verify-dir requires --pubkey <PUBLIC_KEY_HEX>".to_string())?;
    let ver = verify(&dir_path, &pubkey_hex)?;
    println!("Verified release directory {ver}");
    Ok(())
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print_usage();
        return Err("missing subcommand".to_string());
    }

    match args[0].as_str() {
        "-h" | "--help" => {
            print_usage();
            Ok(())
        }
        "-V" | "--version" => {
            println!("qs-publish {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "keygen" => cmd_keygen(&args[1..]),
        "pubkey" => cmd_pubkey(&args[1..]),
        "publish" => cmd_publish(&args[1..]),
        "verify-feed" => cmd_verify_feed(&args[1..]),
        "verify-dir" => cmd_verify_dir(&args[1..]),
        other => {
            print_usage();
            Err(format!("unknown subcommand: {other}"))
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}
