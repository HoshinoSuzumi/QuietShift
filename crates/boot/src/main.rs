#![windows_subsystem = "windows"]
//! The fixed launcher is intentionally small. Only a complete verified directory is bootable.
mod tray;
use qs_common::*;
use serde_json::json;
use std::{
    fs,
    process::{Child, Command},
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
fn verified(id: &Version) -> Res<()> {
    if &qs_feed::verify(&version_dir(id), &key()?)? != id {
        return Err("签名版本不匹配".into());
    }
    Ok(())
}
fn launch(id: &Version, host_tray: bool) -> Res<Child> {
    verified(id)?;
    let id_text = id.to_string();
    let mut cmd = Command::new(version_dir(id).join("runtime.exe"));
    cmd.arg("--hosted");
    if host_tray {
        cmd.arg("--host-tray");
    }
    let mut child = cmd.spawn().map_err(err)?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(15) {
        if let Some(s) = child.try_wait().map_err(err)? {
            return Err(format!("核心启动异常 {s}"));
        }
        if let Ok(v) = rpc(json!({"op":"ping"}))
            && v["pid"].as_u64() == Some(child.id() as u64)
            && v["version"].as_str() == Some(id_text.as_str())
        {
            return Ok(child);
        }
        std::thread::sleep(Duration::from_millis(90))
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("核心启动超时".into())
}
fn notify(msg: &str) {
    let _ = atomic(&data().join("notice.txt"), msg.as_bytes());
}
fn recover(id: &Version) {
    if verified(id).is_ok() {
        let _ = Command::new(version_dir(id).join("runtime.exe"))
            .arg("--recover")
            .status();
    }
}
fn run() -> Res<()> {
    let mut show = !std::env::args().any(|a| a == "--tray");
    let _host = match single("host") {
        Ok(lock) => lock,
        Err(_) => {
            if show {
                for _ in 0..25 {
                    if rpc(json!({"op":"open"})).is_ok() {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                return Err("正在启动，请稍后打开面板".into());
            }
            return Ok(());
        }
    };
    let host_tray = tray::HostTray::start();
    let mut v = Versions::load()?;
    let mut candidate: Option<(Version, bool)> = None;
    let mut retried = false;
    let pending = data().join("pending.json");
    loop {
        let old = v.active.clone();
        let (id, promotion) = candidate.take().unwrap_or_else(|| (old.clone(), false));
        let mut child = match launch(&id, host_tray.is_some()) {
            Ok(child) => child,
            Err(e) => {
                if id != old {
                    recover(&id);
                    if promotion {
                        let _ = fs::remove_file(&pending);
                        v.highest = max_precedence(&v.highest, &id).clone();
                        v.persist()?;
                    }
                    notify(&format!("版本 {id} 未通过启动检查，继续使用 {old}，{e}"));
                    continue;
                }
                if let Some(prev) = v.previous.clone()
                    && prev != old
                    && verified(&prev).is_ok()
                {
                    recover(&old);
                    notify(&format!("已自动回退至版本 {prev}，{e}"));
                    v.active = prev;
                    v.previous = None;
                    v.persist()?;
                    continue;
                }
                return Err(e);
            }
        };
        if id != old {
            v.active = id.clone();
            v.highest = max_precedence(&id, &v.highest).clone();
            v.previous = promotion.then_some(old);
            if let Err(e) = v.persist() {
                let _ = rpc(json!({"op":"quit"}));
                for _ in 0..25 {
                    if child.try_wait().map_err(err)?.is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(80));
                }
                let _ = child.kill();
                let _ = child.wait();
                recover(&id);
                return Err(e);
            }
            if promotion {
                let _ = fs::remove_file(&pending);
            }
        }
        if show {
            let _ = rpc(json!({"op":"open"}));
        }
        let started = Instant::now();
        let status = child.wait().map_err(err)?;
        if started.elapsed().as_secs() >= 60 {
            retried = false;
        }
        match status.code() {
            Some(0) => return Ok(()),
            Some(20) | Some(22) => {
                show = status.code() == Some(20);
                match read_json::<Version>(&pending) {
                    Ok(n) if validate_version(&n).is_ok() && is_newer(&n, &v.highest) => {
                        candidate = Some((n, true))
                    }
                    _ => {
                        let _ = fs::remove_file(&pending);
                        notify("更新状态已失效，保留原版本");
                    }
                }
            }
            Some(21) => {
                show = true;
                candidate = v.previous.clone().map(|n| (n, false));
            }
            _ => {
                recover(&id);
                if started.elapsed().as_secs() < 45
                    && let Some(prev) = v.previous.clone()
                    && verified(&prev).is_ok()
                {
                    v.active = prev;
                    v.previous = None;
                    v.persist()?;
                    notify("新版启动后异常退出，已回退");
                    continue;
                }
                if retried {
                    return Err(format!("核心异常退出 {status}"));
                }
                retried = true;
                notify("核心曾意外退出，已尝试还原设置并重新启动");
                show = false;
            }
        }
    }
}
fn main() {
    if let Err(e) = run() {
        notify(&e);
        if !std::env::args().any(|a| a == "--tray") {
            unsafe {
                MessageBoxW(
                    null_mut(),
                    wide(e).as_ptr(),
                    wide("QuietShift").as_ptr(),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
        std::process::exit(1)
    }
}
