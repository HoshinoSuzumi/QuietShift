//! Stable command for launchers and local stdio clients, independent of release paths.
use qs_common::*;
use serde_json::{Value, json};
use std::process::{self, Command};
fn activate(raw: &str) -> Res<()> {
    let target = parse_version(raw)?;
    let _host = single("host").map_err(|_| "请先退出正在运行的 QuietShift 再执行激活")?;
    let dir = version_dir(&target);
    let pubkey = key()?;
    let verified = qs_feed::verify(&dir, &pubkey)?;
    if verified != target {
        return Err("待激活版本签名不匹配".into());
    }
    let next = match Versions::load() {
        Ok(old) => {
            let previous = if old.active != target
                && is_newer(&target, &old.active)
                && qs_feed::verify(&version_dir(&old.active), &pubkey)
                    .is_ok_and(|v| v == old.active)
            {
                Some(old.active.clone())
            } else if old.active == target {
                old.previous.filter(|prev| {
                    prev != &target
                        && qs_feed::verify(&version_dir(prev), &pubkey).is_ok_and(|v| &v == prev)
                })
            } else {
                None
            };
            Versions {
                highest: max_precedence(&old.highest, &target).clone(),
                active: target.clone(),
                previous,
            }
        }
        Err(_) => Versions {
            active: target.clone(),
            previous: None,
            highest: target.clone(),
        },
    };
    next.persist()?;
    let _ = std::fs::remove_file(data().join("pending.json"));
    println!("Activated version {target}");
    Ok(())
}
fn run() -> Res<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let verb = args.first().map(String::as_str).unwrap_or("status");
    match verb {
        "--mcp" | "mcp" => {
            let v = Versions::load()?;
            let p = version_dir(&v.active);
            if qs_feed::verify(&p, &key()?)? != v.active {
                return Err("MCP 组件签名异常".into());
            }
            let mut cmd = Command::new(p.join("bridge.exe"));
            cmd.arg("--mcp");
            let code = cmd.status().map_err(err)?.code().unwrap_or(1);
            process::exit(code)
        }
        "verify" => {
            let v = Versions::load()?;
            let ver = qs_feed::verify(&version_dir(&v.active), &key()?)?;
            if ver != v.active {
                return Err("版本不匹配".into());
            }
            println!("Verified version {ver}");
            return Ok(());
        }
        "activate" => {
            let raw = args.get(1).map(String::as_str).ok_or("缺少版本号")?;
            return activate(raw);
        }
        "-V" | "--version" => {
            println!("qs {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        "help" | "--help" => {
            println!(
                "qs status | open | auto | observe | pause | scene smart|daily|away|work|game | power [today|7d|30d|reset] | history [limit] | check | apply | rollback | quit | verify | activate <version> | --mcp | --version | set <JSON-object>"
            );
            return Ok(());
        }
        _ => (),
    }
    let request = match verb {
        "status" | "open" | "check" | "apply" | "rollback" | "quit" | "ping" => json!({"op":verb}),
        "history" => {
            let limit = match args.get(1) {
                None => 80u64,
                Some(raw) if args.len() == 2 => raw
                    .parse::<u64>()
                    .ok()
                    .filter(|&n| (1..=500).contains(&n))
                    .ok_or("用法: qs history [1..500]")?,
                _ => return Err("用法: qs history [1..500]".into()),
            };
            json!({"op":"history","offset":0,"limit":limit})
        }
        "power" => match args.get(1).map(String::as_str) {
            None => json!({"op":"power"}),
            Some("reset") if args.len() == 2 => json!({"op":"reset_power"}),
            Some(range @ ("today" | "7d" | "30d")) if args.len() == 2 => {
                let full = rpc(json!({"op":"power"}))?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&full["ranges"][range]).map_err(err)?
                );
                return Ok(());
            }
            _ => return Err("用法: qs power [today|7d|30d|reset]".into()),
        },
        "auto" | "pause" | "observe" => json!({"op":"set","patch":{"control":verb}}),
        "scene" => {
            let arg = args.get(1).ok_or("缺少场景")?;
            json!({"op":"set","patch":{"force":if arg=="smart"{None}else{Some(arg)}}})
        }
        "set" => {
            json!({"op":"set","patch":serde_json::from_str::<Value>(args.get(1).ok_or("缺少选项")?).map_err(err)?})
        }
        _ => return Err("Unknown command. See qs help".into()),
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&rpc(request)?).map_err(err)?
    );
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        process::exit(1)
    }
}
