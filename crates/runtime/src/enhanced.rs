//! Optional elevated observer. Only emits process lifecycle metadata, never accepts commands.
use qs_common::*;
use serde_json::json;
use std::{sync::mpsc::sync_channel, time::Duration};
use windows_sys::Win32::{Foundation::*, System::Threading::*};
pub fn send_to(parent: u32) -> Res<()> {
    let _only = single("observer")?;
    let p = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            parent,
        )
    };
    if p.is_null() {
        return Err(last());
    }
    let guard = Handle(p);
    if image_handle(&guard) != std::env::current_exe().ok() {
        return Err("核心身份不匹配".into());
    }
    let (tx, rx) = sync_channel(2048);
    let _watch = match qs_watch::subscribe(tx) {
        Ok(s) => s,
        Err(e) => {
            let _ = rpc(json!({"op":"event_error","detail":e}));
            return Err(e);
        }
    };
    rpc(json!({"op":"events","events":[]}))?;
    while unsafe { WaitForSingleObject(guard.0, 0) } == WAIT_TIMEOUT {
        let mut events = vec![];
        if let Ok(ev) = rx.recv_timeout(Duration::from_secs(3)) {
            for e in std::iter::once(ev).chain(rx.try_iter()).take(256) {
                events.push(match e {
                    qs_watch::Event::Start { pid, parent } => [1, pid, parent],
                    qs_watch::Event::Exit { pid } => [2, pid, 0],
                    qs_watch::Event::Lost => [0, 0, 0],
                })
            }
        }
        let request = json!({"op":"events","events":events});
        let res = rpc(request.clone()).or_else(|_| rpc(request))?;
        if res["parent"].as_u64() != Some(parent as u64) {
            break;
        }
    }
    Ok(())
}
