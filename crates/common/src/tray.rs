//! Preserves Windows 11 taskbar tray icon pin state (`IsPromoted`) across updates.
use crate::{Version, base, instance, parse_version};
use std::{cmp::Ordering, path::Path, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD,
        REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW,
    },
};

pub const TRAY_TIP_MAGIC: usize = 0x5153_5450;

pub fn tray_class() -> String {
    format!("{}.tray", instance())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrayEntry {
    key_name: String,
    exe_path: String,
    promoted: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TrayDecision {
    Pending,
    AlreadyConfigured,
    NoChange,
    Promote(String),
}

fn normalize_win_path(p: &str) -> String {
    p.trim()
        .trim_start_matches(r"\\?\")
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn extract_sibling_version(reg_path: &str, base_dir: &Path) -> Option<Version> {
    let clean = reg_path
        .trim()
        .trim_start_matches(r"\\?\")
        .replace('/', "\\");
    let p = Path::new(&clean);
    if !p.file_name()?.to_str()?.eq_ignore_ascii_case("runtime.exe") {
        return None;
    }
    let ver_dir = p.parent()?;
    let ver_name = ver_dir.file_name()?.to_str()?;
    let versions_dir = ver_dir.parent()?;
    if !versions_dir
        .file_name()?
        .to_str()?
        .eq_ignore_ascii_case("versions")
    {
        return None;
    }
    let parent_base = versions_dir.parent()?;
    if normalize_win_path(&parent_base.to_string_lossy())
        != normalize_win_path(&base_dir.to_string_lossy())
    {
        return None;
    }
    parse_version(ver_name).ok()
}

fn compare_version_recency(a: &Version, b: &Version) -> Ordering {
    match a.cmp_precedence(b) {
        Ordering::Equal => match (
            a.build.as_str().parse::<u64>(),
            b.build.as_str().parse::<u64>(),
        ) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            _ => a.build.as_str().cmp(b.build.as_str()),
        },
        ord => ord,
    }
}

fn decide_tray_promotion(
    entries: &[TrayEntry],
    current_exe: &Path,
    base_dir: &Path,
) -> TrayDecision {
    let current_norm = normalize_win_path(&current_exe.to_string_lossy());
    let Some(current) = entries
        .iter()
        .find(|e| normalize_win_path(&e.exe_path) == current_norm)
    else {
        return TrayDecision::Pending;
    };
    if current.promoted.is_some() {
        return TrayDecision::AlreadyConfigured;
    }

    let mut latest: Option<(Version, Option<u32>)> = None;
    for e in entries {
        if normalize_win_path(&e.exe_path) == current_norm || e.promoted.is_none() {
            continue;
        }
        let Some(ver) = extract_sibling_version(&e.exe_path, base_dir) else {
            continue;
        };
        let is_newer_candidate = match &latest {
            None => true,
            Some((best, _)) => compare_version_recency(&ver, best) == Ordering::Greater,
        };
        if is_newer_candidate {
            latest = Some((ver, e.promoted));
        }
    }

    match latest {
        Some((_, Some(1))) => TrayDecision::Promote(current.key_name.clone()),
        _ => TrayDecision::NoChange,
    }
}

struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
}

fn open_subkey(parent: HKEY, subkey: &[u16], access: u32) -> Option<RegKey> {
    let mut handle = null_mut();
    let rc = unsafe { RegOpenKeyExW(parent, subkey.as_ptr(), 0, access, &mut handle) };
    (rc == 0 && !handle.is_null()).then_some(RegKey(handle))
}

fn query_reg_string(key: HKEY, name: &[u16]) -> Option<String> {
    let mut ty = 0u32;
    let mut bytes = 0u32;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            null_mut(),
            &mut ty,
            null_mut(),
            &mut bytes,
        )
    };
    if rc != 0 || (ty != REG_SZ && ty != REG_EXPAND_SZ) || !(2..=16_384).contains(&bytes) {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut actual = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            null_mut(),
            &mut ty,
            buf.as_mut_ptr().cast(),
            &mut actual,
        )
    };
    if rc != 0 {
        return None;
    }
    let units = (actual as usize / 2).min(buf.len());
    let len = buf[..units].iter().position(|&c| c == 0).unwrap_or(units);
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn query_reg_dword(key: HKEY, name: &[u16]) -> Option<u32> {
    let mut ty = 0u32;
    let mut val = 0u32;
    let mut size = size_of::<u32>() as u32;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            null_mut(),
            &mut ty,
            (&mut val as *mut u32).cast(),
            &mut size,
        )
    };
    (rc == 0 && ty == REG_DWORD && size == size_of::<u32>() as u32).then_some(val)
}

/// Checks `HKCU\Control Panel\NotifyIconSettings` and copies `IsPromoted = 1`
/// from the most recent sibling version in the same installation if the current
/// executable's entry has no explicit `IsPromoted` value yet.
/// Returns `true` when done (no retry needed), or `false` if Explorer has not
/// written the entry yet (`Pending`).
pub fn inherit_tray_pin() -> bool {
    let Ok(current_exe) = std::env::current_exe() else {
        return true;
    };
    let Some(root) = open_subkey(
        HKEY_CURRENT_USER,
        &crate::wide(r"Control Panel\NotifyIconSettings"),
        KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
    ) else {
        return true;
    };

    let exe_val_name = crate::wide("ExecutablePath");
    let promoted_val_name = crate::wide("IsPromoted");
    let mut entries = Vec::new();
    let mut index = 0u32;
    let mut name_buf = [0u16; 256];

    loop {
        let mut name_len = name_buf.len() as u32;
        let rc = unsafe {
            RegEnumKeyExW(
                root.0,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        index = index.saturating_add(1);
        if rc == ERROR_NO_MORE_ITEMS {
            break;
        }
        if rc == ERROR_MORE_DATA {
            continue;
        }
        if rc != 0 {
            break;
        }
        let len = (name_len as usize).min(name_buf.len().saturating_sub(1));
        let key_name = String::from_utf16_lossy(&name_buf[..len]);
        let mut sub_z = Vec::with_capacity(len + 1);
        sub_z.extend_from_slice(&name_buf[..len]);
        sub_z.push(0);
        if let Some(sub) = open_subkey(root.0, &sub_z, KEY_QUERY_VALUE)
            && let Some(exe_path) = query_reg_string(sub.0, &exe_val_name)
        {
            let promoted = query_reg_dword(sub.0, &promoted_val_name);
            entries.push(TrayEntry {
                key_name,
                exe_path,
                promoted,
            });
        }
    }

    match decide_tray_promotion(&entries, &current_exe, &base()) {
        TrayDecision::Pending => false,
        TrayDecision::AlreadyConfigured | TrayDecision::NoChange => true,
        TrayDecision::Promote(subkey) => {
            if let Some(target) = open_subkey(root.0, &crate::wide(&subkey), KEY_SET_VALUE) {
                let one: u32 = 1;
                unsafe {
                    let _ = RegSetValueExW(
                        target.0,
                        promoted_val_name.as_ptr(),
                        0,
                        REG_DWORD,
                        (&one as *const u32).cast(),
                        size_of::<u32>() as u32,
                    );
                }
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(key: &str, exe: &str, promoted: Option<u32>) -> TrayEntry {
        TrayEntry {
            key_name: key.into(),
            exe_path: exe.into(),
            promoted,
        }
    }

    #[test]
    fn inherits_pin_from_highest_previous_version_for_runtime_and_launcher() {
        let base = PathBuf::from(r"C:\Users\demo\AppData\Local\Programs\QuietShift");
        let entries = vec![
            entry(
                "k1",
                r"C:\Users\demo\AppData\Local\Programs\QuietShift\versions\0.1.0+1\runtime.exe",
                Some(0),
            ),
            entry(
                "k2",
                r"C:\Users\demo\AppData\Local\Programs\QuietShift\versions\0.2.0+3\runtime.exe",
                Some(1),
            ),
            entry(
                "k3",
                r"C:\Users\demo\AppData\Local\Programs\QuietShift\versions\0.2.1+4\runtime.exe",
                None,
            ),
            entry(
                "k_host",
                r"C:\Users\demo\AppData\Local\Programs\QuietShift\QuietShift.exe",
                None,
            ),
        ];

        assert_eq!(
            decide_tray_promotion(
                &entries,
                Path::new(
                    r"C:\Users\demo\AppData\Local\Programs\QuietShift\versions\0.2.1+4\runtime.exe"
                ),
                &base,
            ),
            TrayDecision::Promote("k3".into())
        );

        assert_eq!(
            decide_tray_promotion(
                &entries,
                Path::new(r"C:\Users\demo\AppData\Local\Programs\QuietShift\QuietShift.exe"),
                &base,
            ),
            TrayDecision::Promote("k_host".into())
        );
    }

    #[test]
    fn respects_explicit_unpin_on_current_or_latest_previous_version() {
        let base = PathBuf::from(r"C:\Users\demo\AppData\Local\Programs\QuietShift");
        let entries = vec![
            entry(
                "k1",
                r"C:\Users\demo\AppData\Local\Programs\QuietShift\versions\0.2.0+3\runtime.exe",
                Some(1),
            ),
            entry(
                "k2",
                r"C:\Users\demo\AppData\Local\Programs\QuietShift\versions\0.2.1+4\runtime.exe",
                Some(0),
            ),
            entry(
                "k3",
                r"C:\Users\demo\AppData\Local\Programs\QuietShift\versions\0.2.2+5\runtime.exe",
                None,
            ),
        ];

        // Explicit 0 on current entry must never be overridden.
        assert_eq!(
            decide_tray_promotion(
                &entries,
                Path::new(
                    r"C:\Users\demo\AppData\Local\Programs\QuietShift\versions\0.2.1+4\runtime.exe"
                ),
                &base,
            ),
            TrayDecision::AlreadyConfigured
        );

        // Latest sibling (0.2.1+4) was explicitly unpinned (0), so 0.2.2+5 stays unpromoted.
        assert_eq!(
            decide_tray_promotion(
                &entries,
                Path::new(
                    r"C:\Users\demo\AppData\Local\Programs\QuietShift\versions\0.2.2+5\runtime.exe"
                ),
                &base,
            ),
            TrayDecision::NoChange
        );
    }

    #[test]
    fn ignores_other_install_directories_and_handles_pending() {
        let base = PathBuf::from(r"C:\Users\demo\AppData\Local\Programs\QuietShift");
        let entries = vec![
            entry(
                "other",
                r"D:\Portable\QuietShift\versions\9.9.9+99\runtime.exe",
                Some(1),
            ),
            entry(
                "nested",
                r"C:\Users\demo\AppData\Local\Programs\QuietShift\versions\0.2.0+3\sub\runtime.exe",
                Some(1),
            ),
            entry(
                "cur",
                r"C:\Users\demo\AppData\Local\Programs\QuietShift\QuietShift.exe",
                None,
            ),
        ];

        assert_eq!(
            decide_tray_promotion(
                &entries,
                Path::new(r"C:\Users\demo\AppData\Local\Programs\QuietShift\QuietShift.exe"),
                &base,
            ),
            TrayDecision::NoChange
        );

        assert_eq!(
            decide_tray_promotion(
                &entries,
                Path::new(r"C:\Users\demo\AppData\Local\Programs\QuietShift\missing.exe"),
                &base,
            ),
            TrayDecision::Pending
        );
    }

    #[test]
    fn tie_breaks_same_precedence_by_numeric_build() {
        let base = PathBuf::from(r"C:\QS");
        let entries = vec![
            entry("b2", r"C:\QS\versions\0.2.0+2\runtime.exe", Some(1)),
            entry("b10", r"C:\QS\versions\0.2.0+10\runtime.exe", Some(0)),
            entry("cur", r"C:\QS\QuietShift.exe", None),
        ];
        // +10 > +2 numerically even though "10" < "2" lexicographically, so +10 (unpinned) wins.
        assert_eq!(
            decide_tray_promotion(&entries, Path::new(r"C:\QS\QuietShift.exe"), &base),
            TrayDecision::NoChange
        );
    }
}
