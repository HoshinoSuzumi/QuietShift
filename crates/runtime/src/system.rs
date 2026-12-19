//! Native event reconciliation. No process memory is read. Windows 11 x64 only.
use qs_common::*;
use std::{ffi::c_void, path::PathBuf};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        Diagnostics::ToolHelp::*, ProcessStatus::*, SystemInformation::GetTickCount, Threading::*,
        WindowsProgramming::SYSTEM_PROCESS_INFORMATION as Spi,
    },
    UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, buffer: *mut c_void, size: u32, used: *mut u32) -> i32;
    fn NtQueryInformationProcess(
        handle: HANDLE,
        class: u32,
        buffer: *mut c_void,
        size: u32,
        used: *mut u32,
    ) -> i32;
}
#[derive(Debug, Clone)]
pub struct Sample {
    pub pid: u32,
    pub parent: u32,
    pub born: u64,
    pub ticks: u64,
    pub name: String,
    pub mem: usize,
}
pub struct Snapshot {
    pub rows: Vec<Sample>,
    pub foreign: Vec<(u32, u64)>,
}
fn ft(f: FILETIME) -> u64 {
    (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
}
pub fn now_filetime() -> u64 {
    let mut t = FILETIME::default();
    unsafe {
        windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime(&mut t);
    }
    ft(t)
}
pub fn opened(pid: u32, write: bool) -> Option<Handle> {
    let h = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | if write { PROCESS_SET_INFORMATION } else { 0 },
            0,
            pid,
        )
    };
    (!h.is_null()).then(|| Handle(h))
}
pub fn times(handle: HANDLE) -> Option<(u64, u64)> {
    unsafe {
        let (mut a, mut b, mut c, mut d) = Default::default();
        (GetProcessTimes(handle, &mut a, &mut b, &mut c, &mut d) != 0)
            .then(|| (ft(a), ft(c) + ft(d)))
    }
}
pub fn checked(pid: u32, born: u64, write: bool) -> Option<Handle> {
    let h = opened(pid, write)?;
    if times(h.0)?.0 != born {
        return None;
    }
    Some(h)
}
pub fn sample(pid: u32, parent: u32) -> Option<Sample> {
    let h = opened(pid, false)?;
    let (born, ticks) = times(h.0)?;
    let mut basic = [0usize; 6];
    let mut size = 0;
    let status = unsafe {
        NtQueryInformationProcess(
            h.0,
            0,
            basic.as_mut_ptr().cast(),
            size_of_val(&basic) as _,
            &mut size,
        )
    };
    if status < 0 || basic[4] as u32 != pid || basic[5] as u32 != parent {
        return None;
    }
    let name = image_handle(&h)?
        .file_name()?
        .to_string_lossy()
        .to_lowercase();
    Some(Sample {
        pid,
        parent,
        born,
        ticks,
        name,
        mem: 0,
    })
}
pub fn path(pid: u32, born: u64) -> Option<PathBuf> {
    image_handle(&checked(pid, born, false)?)
}
fn text_in(buf: &[usize], s: &UNICODE_STRING) -> Option<String> {
    let st = s.Buffer as usize;
    let base = buf.as_ptr() as usize;
    let len = s.Length as usize;
    if st < base
        || !st.is_multiple_of(2)
        || !len.is_multiple_of(2)
        || st.checked_add(len)? > base + size_of_val(buf)
    {
        return None;
    }
    Some(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(s.Buffer, len / 2)
    }))
}
// Only inspect the executable entry point of supported interpreters. Discard the line immediately.
pub fn command(pid: u32, born: u64) -> Option<String> {
    let h = checked(pid, born, false)?;
    let mut words = vec![0usize; 8194];
    let mut used = 0;
    unsafe {
        if NtQueryInformationProcess(
            h.0,
            60,
            words.as_mut_ptr().cast(),
            size_of_val(words.as_slice()) as u32,
            &mut used,
        ) < 0
        {
            return None;
        }
        text_in(&words, &*words.as_ptr().cast())
    }
}
#[derive(Default)]
pub struct Scanner {
    buf: Vec<usize>,
    pub fallback: bool,
}
impl Scanner {
    pub fn snapshot(&mut self, session_id: u32) -> Res<Snapshot> {
        if !self.fallback {
            if let Some(snap) = self.fast(session_id) {
                return Ok(snap);
            }
            self.fallback = true
        }
        self.toolhelp(session_id)
    }
    fn fast(&mut self, sid: u32) -> Option<Snapshot> {
        let mut n = 0;
        loop {
            let code = unsafe {
                NtQuerySystemInformation(
                    5,
                    self.buf.as_mut_ptr().cast(),
                    (self.buf.len() * 8) as _,
                    &mut n,
                )
            };
            if code >= 0 {
                break;
            }
            if code != 0xc0000004u32 as i32 || n > 32 * 1024 * 1024 {
                return None;
            }
            let len = n as usize / 8 + 8192;
            if len <= self.buf.len() {
                return None;
            }
            self.buf.resize(len, 0);
        }
        let mut rows = Vec::with_capacity(256);
        let mut foreign = Vec::new();
        let mut off = 0;
        let me = std::process::id();
        let mut validated = false;
        loop {
            if off + size_of::<Spi>() > n as usize
                || n as usize > self.buf.len() * 8
                || off % 8 != 0
            {
                return None;
            }
            let p = unsafe { &*self.buf.as_ptr().byte_add(off).cast::<Spi>() };
            let pid = p.UniqueProcessId as u32;
            if pid != 0 {
                // Win11 SYSTEM_PROCESS_INFORMATION offsets for creation, user, kernel and parent.
                // Validate this ABI against the current process every snapshot and fall back to ToolHelp.
                let ticks =
                    |i: usize| u64::from_ne_bytes(p.Reserved1[i..i + 8].try_into().unwrap());
                let born = ticks(24);
                if p.SessionId == sid {
                    if pid == me {
                        validated = times(unsafe { GetCurrentProcess() })?.0 == born;
                    }
                    if let Some(s) = text_in(&self.buf, &p.ImageName) {
                        rows.push(Sample {
                            pid,
                            parent: p.Reserved2 as u32,
                            born,
                            ticks: ticks(32).saturating_add(ticks(40)),
                            name: s.to_lowercase(),
                            mem: p.WorkingSetSize,
                        })
                    }
                } else if born != 0 {
                    foreign.push((pid, born));
                }
            }
            if p.NextEntryOffset == 0 {
                break;
            }
            off += p.NextEntryOffset as usize;
        }
        validated.then_some(Snapshot { rows, foreign })
    }
    fn toolhelp(&self, sid: u32) -> Res<Snapshot> {
        unsafe {
            let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if raw == INVALID_HANDLE_VALUE {
                return Err(last());
            }
            let h = Handle(raw);
            let mut row = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as _,
                ..Default::default()
            };
            let mut rows = vec![];
            if Process32FirstW(h.0, &mut row) == 0 {
                return Err(last());
            }
            loop {
                if session(row.th32ProcessID) == Some(sid)
                    && let Some(r) = sample(row.th32ProcessID, row.th32ParentProcessID)
                {
                    rows.push(r)
                }
                if Process32NextW(h.0, &mut row) == 0 {
                    break;
                }
            }
            Ok(Snapshot {
                rows,
                foreign: Vec::new(),
            })
        }
    }
}
pub fn fg() -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    pid
}
pub fn idle_secs() -> u32 {
    let mut i = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as _,
        dwTime: 0,
    };
    unsafe {
        if GetLastInputInfo(&mut i) == 0 {
            return 0;
        }
        let age = GetTickCount().wrapping_sub(i.dwTime);
        if age > 0x80000000 { 0 } else { age / 1000 }
    }
}
pub fn fullscreen() -> bool {
    let mut state = 0;
    unsafe {
        SHQueryUserNotificationState(&mut state) >= 0
            && matches!(
                state,
                QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE | QUNS_BUSY
            )
    }
}
pub fn memory() -> usize {
    let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
    unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut mem as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            size_of_val(&mem) as u32,
        )
    };
    mem.PrivateUsage / 1024
}
pub fn cpu_ticks() -> (u64, u64) {
    let (mut idle, mut k, mut u) = Default::default();
    unsafe { GetSystemTimes(&mut idle, &mut k, &mut u) };
    (ft(idle), ft(k) + ft(u))
}
pub fn time() -> String {
    unsafe {
        let mut t = SYSTEMTIME::default();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
    }
}
pub fn locked() -> Option<bool> {
    use windows_sys::Win32::System::RemoteDesktop::*;
    unsafe {
        let mut p = std::ptr::null_mut();
        let mut n = 0;
        if WTSQuerySessionInformationW(
            std::ptr::null_mut(),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut p,
            &mut n,
        ) == 0
        {
            return None;
        }
        let state = if n as usize >= size_of::<WTSINFOEXW>() {
            let info = &*p.cast::<WTSINFOEXW>();
            (info.Level == 1)
                .then_some(info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK)
        } else {
            None
        };
        WTSFreeMemory(p.cast());
        state
    }
}
pub fn ac() -> bool {
    use windows_sys::Win32::System::Power::*;
    let mut p = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut p) != 0 && p.ACLineStatus == 1 }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity() {
        let me = std::process::id();
        let mut s = Scanner::default();
        let rows = s.snapshot(session(me).unwrap()).unwrap().rows;
        let row = rows.iter().find(|p| p.pid == me).unwrap();
        let slow = s.toolhelp(session(me).unwrap()).unwrap().rows;
        assert_eq!(
            slow.iter().find(|p| p.pid == me).unwrap().parent,
            row.parent
        );
        assert!(!s.fallback);
        assert!(row.born <= now_filetime());
        assert!(checked(me, row.born + 1, false).is_none());
        assert!(checked(me, row.born, false).is_some());
    }
}
