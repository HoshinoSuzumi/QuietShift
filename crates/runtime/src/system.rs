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
pub fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn local_date() -> String {
    local_stamp().1
}
pub fn local_stamp() -> (u64, String, String) {
    let ts = now_unix_secs();
    unsafe {
        let mut t = SYSTEMTIME::default();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        (
            ts,
            format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay),
            format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond),
        )
    }
}
/// Howard Hinnant's Gregorian `days_from_civil` algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // [0, 399]
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}
/// Howard Hinnant's Gregorian `civil_from_days` algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = mp + if mp < 10 { 3 } else { -9 }; // [1, 12]
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}
pub fn parse_date_days(raw: &str) -> Option<i64> {
    let bytes = raw.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    if !bytes[0..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let year: i64 = raw[0..4].parse().ok()?;
    let month: u32 = raw[5..7].parse().ok()?;
    let day: u32 = raw[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if civil_from_days(days) != (year, month, day) {
        return None;
    }
    Some(days)
}
#[cfg(test)]
pub fn format_days_date(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}
pub fn format_display_time(date: &str, clock: &str, today: &str, short: bool) -> String {
    if date == today || date.len() < 10 {
        return clock.to_owned();
    }
    let mm_dd = &date[5..10];
    if short && clock.len() >= 5 {
        format!("{mm_dd} {}", &clock[..5])
    } else {
        format!("{mm_dd} {clock}")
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
    #[test]
    fn calendar_and_display_time_helpers() {
        assert_eq!(parse_date_days("1970-01-01"), Some(0));
        assert_eq!(format_days_date(0), "1970-01-01");
        assert!(parse_date_days("2024-02-29").is_some());
        assert!(parse_date_days("2025-02-29").is_none());
        assert!(parse_date_days("2026-02-30").is_none());
        assert!(parse_date_days("2026-13-01").is_none());
        assert!(parse_date_days("2026-00-10").is_none());
        assert!(parse_date_days("2026-1-01").is_none());
        assert!(parse_date_days("2026/01/01").is_none());
        assert!(parse_date_days("202a-01-01").is_none());

        let d1 = parse_date_days("2026-12-31").unwrap();
        let d2 = parse_date_days("2027-01-01").unwrap();
        assert_eq!(d2 - d1, 1);
        assert_eq!(format_days_date(d1), "2026-12-31");
        assert_eq!(format_days_date(d2), "2027-01-01");

        let leap_start = parse_date_days("2024-02-28").unwrap();
        assert_eq!(format_days_date(leap_start + 1), "2024-02-29");
        assert_eq!(format_days_date(leap_start + 2), "2024-03-01");

        for offset in -400..=800 {
            let d = d1 + offset;
            let s = format_days_date(d);
            assert_eq!(parse_date_days(&s), Some(d), "roundtrip failed for {s}");
        }

        assert_eq!(
            format_display_time("2026-12-19", "08:30:45", "2026-12-19", false),
            "08:30:45"
        );
        assert_eq!(
            format_display_time("2026-12-19", "08:30:45", "2026-12-19", true),
            "08:30:45"
        );
        assert_eq!(
            format_display_time("2026-12-18", "08:30:45", "2026-12-19", false),
            "12-18 08:30:45"
        );
        assert_eq!(
            format_display_time("2026-12-18", "08:30:45", "2026-12-19", true),
            "12-18 08:30"
        );
        assert_eq!(
            format_display_time("bad", "08:30:45", "2026-12-19", true),
            "08:30:45"
        );
    }
}
