use crate::Msg;
use qs_common::*;
use std::{
    process::Command,
    ptr::*,
    sync::{OnceLock, mpsc::SyncSender},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{DataExchange::*, LibraryLoader::*, Registry::*, RemoteDesktop::*},
    UI::{Accessibility::*, Input::*, Shell::*, WindowsAndMessaging::*},
};
const PIN_TIMER_ID: usize = 1;
static EVENTS: OnceLock<SyncSender<Msg>> = OnceLock::new();
static RECREATE: OnceLock<u32> = OnceLock::new();
static ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static HOST_TRAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn set_host_tray(on: bool) {
    HOST_TRAY.store(on, std::sync::atomic::Ordering::Relaxed);
}
// Request only the first device activity notification while idle. No key codes,
// coordinates or raw input payloads are read or retained.
pub fn wake_on_activity(arm: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if ARMED.load(Relaxed) == arm {
        return;
    }
    unsafe {
        let h = if arm {
            FindWindowW(wide(instance()).as_ptr(), null())
        } else {
            null_mut()
        };
        if arm && h.is_null() {
            return;
        }
        let devices = [2u16, 6].map(|usage| RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: usage,
            dwFlags: if arm { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
            hwndTarget: h,
        });
        if RegisterRawInputDevices(devices.as_ptr(), 2, size_of::<RAWINPUTDEVICE>() as _) != 0 {
            ARMED.store(arm, Relaxed)
        }
    }
}
static STATUS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
pub fn set_status(
    control: crate::Control,
    mode: crate::Mode,
    power: crate::Level,
    managed: usize,
    power_line: Option<&str>,
) {
    let control = match control {
        crate::Control::Auto => "智能调度",
        crate::Control::Observe => "仅观察",
        crate::Control::Pause => "已暂停",
    };
    let power = match power {
        crate::Level::Eco => "节能",
        crate::Level::Burst => "临时加速",
        crate::Level::Original => "原计划",
    };
    let mut text = format!(
        "QuietShift   {control}\n{}   {power}\n已调整 {managed} 个进程",
        mode.label()
    );
    if let Some(line) = power_line
        && !line.is_empty()
    {
        text.push('\n');
        text.push_str(line);
    }
    if let Ok(mut status) = STATUS.lock() {
        if *status == text {
            return;
        }
        *status = text.clone();
    }
    unsafe {
        if HOST_TRAY.load(std::sync::atomic::Ordering::Relaxed) {
            let host = FindWindowW(wide(tray_class()).as_ptr(), null());
            if !host.is_null() {
                let tip = wide(&text);
                let cds = COPYDATASTRUCT {
                    dwData: TRAY_TIP_MAGIC,
                    cbData: (tip.len() * 2) as u32,
                    lpData: tip.as_ptr().cast_mut().cast(),
                };
                let mut result = 0usize;
                let _ = SendMessageTimeoutW(
                    host,
                    WM_COPYDATA,
                    0,
                    &cds as *const _ as LPARAM,
                    SMTO_ABORTIFHUNG | SMTO_NORMAL,
                    250,
                    &mut result,
                );
            }
            return;
        }
        let h = FindWindowW(wide(instance()).as_ptr(), null());
        if !h.is_null() {
            PostMessageW(h, WM_APP + 5, 0, 0);
        }
    }
}
const TRAY: u32 = WM_APP + 4;
fn post(m: Msg) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.try_send(m);
    }
}
pub fn panel() -> Res<()> {
    Command::new(here().join("panel.exe"))
        .spawn()
        .map_err(err)?;
    Ok(())
}
pub fn autostart(on: bool) -> Res<()> {
    unsafe {
        let mut key = null_mut();
        let code = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(r"Software\Microsoft\Windows\CurrentVersion\Run").as_ptr(),
            0,
            null(),
            0,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        );
        if code != 0 {
            return Err(err(std::io::Error::from_raw_os_error(code as _)));
        }
        let value = wide(format!(
            "\"{}\" --tray",
            base().join("QuietShift.exe").display()
        ));
        let name = wide("QuietShift");
        let code = if on {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as _,
            )
        } else {
            RegDeleteValueW(key, name.as_ptr())
        };
        RegCloseKey(key);
        if code != 0 && (on || code != ERROR_FILE_NOT_FOUND) {
            return Err(err(std::io::Error::from_raw_os_error(code as _)));
        }
        Ok(())
    }
}
fn icon(hwnd: HWND, cmd: u32) -> bool {
    unsafe {
        let mut n = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as _,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: TRAY,
            hIcon: LoadIconW(GetModuleHandleW(null()), 1usize as _),
            ..Default::default()
        };
        if n.hIcon.is_null() {
            n.hIcon = LoadIconW(null_mut(), IDI_APPLICATION)
        }
        let tip = wide(
            STATUS
                .lock()
                .ok()
                .map(|t| t.clone())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "打开 QuietShift".into()),
        );
        let len = tip.len().min(n.szTip.len().saturating_sub(1));
        n.szTip[..len].copy_from_slice(&tip[..len]);
        n.szTip[len] = 0;
        Shell_NotifyIconW(cmd, &n) != 0
    }
}
unsafe extern "system" fn foreground(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    post(Msg::Focus)
}
fn menu(h: HWND) {
    unsafe {
        let m = CreatePopupMenu();
        for (i, label) in [
            "打开 QuietShift",
            "",
            "智能调度",
            "仅观察并还原",
            "暂停 15 分钟",
            "",
            "自动识别场景",
            "切换到挂机",
            "切换到游戏",
            "",
            "还原并退出",
        ]
        .iter()
        .enumerate()
        {
            AppendMenuW(
                m,
                if label.is_empty() {
                    MF_SEPARATOR
                } else {
                    MF_STRING
                },
                i + 1,
                wide(label).as_ptr(),
            );
        }
        let mut p = POINT::default();
        GetCursorPos(&mut p);
        SetForegroundWindow(h);
        let v = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, h, null());
        DestroyMenu(m);
        PostMessageW(h, WM_NULL, 0, 0);
        if v > 0 {
            post(Msg::Tray(v))
        }
    }
}
unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            TRAY => {
                match l as u32 {
                    WM_LBUTTONUP => post(Msg::Tray(1)),
                    WM_RBUTTONUP => menu(h),
                    _ => (),
                }
                0
            }
            n if n == WM_APP + 5 => {
                if !HOST_TRAY.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = icon(h, NIM_MODIFY);
                }
                0
            }
            WM_TIMER if w == PIN_TIMER_ID => {
                KillTimer(h, PIN_TIMER_ID);
                if !HOST_TRAY.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = inherit_tray_pin();
                }
                0
            }
            WM_INPUT => {
                if ARMED.load(std::sync::atomic::Ordering::Relaxed) {
                    wake_on_activity(false);
                    post(Msg::Focus)
                }
                DefWindowProcW(h, msg, w, l)
            }
            WM_WTSSESSION_CHANGE => {
                match w as u32 {
                    WTS_SESSION_LOCK => post(Msg::Locked(true)),
                    WTS_SESSION_UNLOCK | WTS_REMOTE_CONNECT => post(Msg::Locked(false)),
                    _ => (),
                }
                0
            }
            WM_POWERBROADCAST => {
                post(Msg::Focus);
                1
            }
            WM_QUERYENDSESSION => {
                post(Msg::Tray(11));
                1
            }
            WM_CLOSE => {
                DestroyWindow(h);
                0
            }
            WM_DESTROY => {
                KillTimer(h, PIN_TIMER_ID);
                if !HOST_TRAY.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = icon(h, NIM_DELETE);
                }
                PostQuitMessage(0);
                0
            }
            _ if Some(&msg) == RECREATE.get() => {
                if !HOST_TRAY.load(std::sync::atomic::Ordering::Relaxed)
                    && icon(h, NIM_ADD)
                    && !inherit_tray_pin()
                {
                    SetTimer(h, PIN_TIMER_ID, 350, None);
                }
                0
            }
            _ => DefWindowProcW(h, msg, w, l),
        }
    }
}
pub fn run(tx: SyncSender<Msg>) {
    let _ = EVENTS.set(tx);
    unsafe {
        let cls = wide(instance());
        let inst = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            hInstance: inst,
            lpszClassName: cls.as_ptr(),
            lpfnWndProc: Some(proc),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let h = CreateWindowExW(
            0,
            cls.as_ptr(),
            cls.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            inst,
            null(),
        );
        if h.is_null() {
            post(Msg::Error(last()));
            return;
        }
        if !HOST_TRAY.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = RECREATE.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
            if icon(h, NIM_ADD) && !inherit_tray_pin() {
                SetTimer(h, PIN_TIMER_ID, 350, None);
            }
        }
        post(Msg::Focus);
        WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION);
        let hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            null_mut(),
            Some(foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if !hook.is_null() {
            UnhookWinEvent(hook);
        }
        WTSUnRegisterSessionNotification(h);
    }
}
pub fn close() {
    unsafe {
        let h = FindWindowW(wide(instance()).as_ptr(), null());
        if !h.is_null() {
            PostMessageW(h, WM_CLOSE, 0, 0);
        }
    }
}
pub fn elevate(tx: SyncSender<Msg>) {
    std::thread::spawn(move || unsafe {
        let exe = here().join("runtime.exe");
        let r = ShellExecuteW(
            null_mut(),
            wide("runas").as_ptr(),
            wide(&exe).as_ptr(),
            wide(format!("--events {}", std::process::id())).as_ptr(),
            null(),
            SW_HIDE,
        );
        if r as usize <= 32 {
            let _ = tx.send(Msg::Error("增强监听未授权，继续使用普通模式".into()));
        }
    });
}
