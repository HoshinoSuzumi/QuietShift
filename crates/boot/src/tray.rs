//! Permanent tray icon hosted by the fixed-path `QuietShift.exe` launcher.
use qs_common::{TRAY_TIP_MAGIC, inherit_tray_pin, rpc, tray_class, wide};
use serde_json::json;
use std::{
    ptr::{null, null_mut},
    sync::{Mutex, OnceLock, mpsc},
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::{DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW},
    UI::{
        Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
            Shell_NotifyIconW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
            DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW,
            IDI_APPLICATION, KillTimer, LoadIconW, MF_SEPARATOR, MF_STRING, PostMessageW,
            PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
            TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE,
            WM_COPYDATA, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
        },
    },
};

const TRAY_MSG: u32 = WM_APP + 4;
const PIN_TIMER_ID: usize = 1;

static RECREATE: OnceLock<u32> = OnceLock::new();
static TIP: Mutex<String> = Mutex::new(String::new());
static ACTIONS: Mutex<Option<mpsc::Sender<i32>>> = Mutex::new(None);

pub struct HostTray {
    window_thread: Option<JoinHandle<()>>,
    action_thread: Option<JoinHandle<()>>,
}

impl HostTray {
    pub fn start() -> Option<Self> {
        let (action_tx, action_rx) = mpsc::channel::<i32>();
        if let Ok(mut guard) = ACTIONS.lock() {
            *guard = Some(action_tx);
        }
        let action_thread = thread::spawn(move || {
            for cmd in action_rx {
                let req = match cmd {
                    1 => json!({ "op": "open" }),
                    3 => json!({ "op": "set", "patch": { "control": "auto" } }),
                    4 => json!({ "op": "set", "patch": { "control": "observe" } }),
                    5 => json!({ "op": "pause15" }),
                    7 => json!({ "op": "set", "patch": { "force": null } }),
                    8 => json!({ "op": "set", "patch": { "force": "away" } }),
                    9 => json!({ "op": "set", "patch": { "force": "game" } }),
                    11 => json!({ "op": "quit" }),
                    _ => continue,
                };
                let _ = rpc(req);
            }
        });

        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
        let window_thread = thread::spawn(move || run_window(ready_tx));
        if ready_rx.recv().unwrap_or(false) {
            Some(Self {
                window_thread: Some(window_thread),
                action_thread: Some(action_thread),
            })
        } else {
            if let Ok(mut guard) = ACTIONS.lock() {
                *guard = None;
            }
            let _ = window_thread.join();
            let _ = action_thread.join();
            None
        }
    }
}

impl Drop for HostTray {
    fn drop(&mut self) {
        unsafe {
            let h = FindWindowW(wide(tray_class()).as_ptr(), null());
            if !h.is_null() {
                PostMessageW(h, WM_CLOSE, 0, 0);
            }
        }
        if let Some(t) = self.window_thread.take() {
            let _ = t.join();
        }
        if let Ok(mut guard) = ACTIONS.lock() {
            *guard = None;
        }
        if let Some(t) = self.action_thread.take() {
            let _ = t.join();
        }
    }
}

fn dispatch(cmd: i32) {
    if let Ok(guard) = ACTIONS.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(cmd);
    }
}

fn icon(hwnd: HWND, cmd: u32) -> bool {
    unsafe {
        let mut n = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as _,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: TRAY_MSG,
            hIcon: LoadIconW(GetModuleHandleW(null()), 1usize as _),
            ..Default::default()
        };
        if n.hIcon.is_null() {
            n.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        }
        let tip = wide(
            TIP.lock()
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
            dispatch(v);
        }
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            TRAY_MSG => {
                match l as u32 {
                    WM_LBUTTONUP => dispatch(1),
                    WM_RBUTTONUP => menu(h),
                    _ => (),
                }
                0
            }
            WM_COPYDATA => {
                if l == 0 {
                    return 0;
                }
                let cds = &*(l as *const COPYDATASTRUCT);
                if cds.dwData == TRAY_TIP_MAGIC
                    && !cds.lpData.is_null()
                    && cds.cbData > 0
                    && cds.cbData <= 512
                    && (cds.cbData as usize).is_multiple_of(2)
                {
                    let units = std::slice::from_raw_parts(
                        cds.lpData.cast::<u16>(),
                        cds.cbData as usize / 2,
                    );
                    let len = units.iter().position(|&c| c == 0).unwrap_or(units.len());
                    let next = String::from_utf16_lossy(&units[..len]);
                    if let Ok(mut tip) = TIP.lock()
                        && *tip != next
                    {
                        *tip = next;
                        drop(tip);
                        let _ = icon(h, NIM_MODIFY);
                    }
                    return 1;
                }
                0
            }
            WM_TIMER if w == PIN_TIMER_ID => {
                KillTimer(h, PIN_TIMER_ID);
                let _ = inherit_tray_pin();
                0
            }
            WM_CLOSE => {
                DestroyWindow(h);
                0
            }
            WM_DESTROY => {
                KillTimer(h, PIN_TIMER_ID);
                let _ = icon(h, NIM_DELETE);
                PostQuitMessage(0);
                0
            }
            _ if Some(&msg) == RECREATE.get() => {
                if icon(h, NIM_ADD) && !inherit_tray_pin() {
                    SetTimer(h, PIN_TIMER_ID, 350, None);
                }
                0
            }
            _ => DefWindowProcW(h, msg, w, l),
        }
    }
}

fn run_window(ready: mpsc::SyncSender<bool>) {
    unsafe {
        let cls = wide(tray_class());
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
            let _ = ready.send(false);
            return;
        }
        let _ = RECREATE.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
        if icon(h, NIM_ADD) && !inherit_tray_pin() {
            SetTimer(h, PIN_TIMER_ID, 350, None);
        }
        let _ = ready.send(true);
        let mut msg = windows_sys::Win32::UI::WindowsAndMessaging::MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
