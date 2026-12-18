//! Read-only Windows Registry access using `windows-sys`.
//!
//! All registry handles are opened strictly with `KEY_READ` (plus optional WOW64 view flags)
//! and closed immediately via RAII.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hive {
    CurrentUser,
    LocalMachine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegView {
    Default,
    Wow6432,
    Wow6464,
}

#[cfg(windows)]
mod imp {
    use super::{Hive, RegView};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
        REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
        RegQueryValueExW,
    };

    struct OwnedKey(HKEY);

    impl Drop for OwnedKey {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid key handle opened by `RegOpenKeyExW`.
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn hive_handle(hive: Hive) -> HKEY {
        match hive {
            Hive::CurrentUser => HKEY_CURRENT_USER,
            Hive::LocalMachine => HKEY_LOCAL_MACHINE,
        }
    }

    fn access_mask(view: RegView) -> u32 {
        match view {
            RegView::Default => KEY_READ,
            RegView::Wow6432 => KEY_READ | KEY_WOW64_32KEY,
            RegView::Wow6464 => KEY_READ | KEY_WOW64_64KEY,
        }
    }

    fn open_key(hive: Hive, subkey: &str, view: RegView) -> Option<OwnedKey> {
        let wide_subkey = to_wide_null(subkey);
        let mut hkey: HKEY = ptr::null_mut();
        // SAFETY: Read-only registry open with null-terminated UTF-16 subkey.
        let status = unsafe {
            RegOpenKeyExW(
                hive_handle(hive),
                wide_subkey.as_ptr(),
                0,
                access_mask(view),
                &mut hkey,
            )
        };
        if status == ERROR_SUCCESS && !hkey.is_null() {
            Some(OwnedKey(hkey))
        } else {
            None
        }
    }

    pub(crate) fn read_string(
        hive: Hive,
        subkey: &str,
        value_name: &str,
        view: RegView,
    ) -> Option<String> {
        let key = open_key(hive, subkey, view)?;
        read_string_from_hkey(key.0, value_name)
    }

    fn read_string_from_hkey(hkey: HKEY, value_name: &str) -> Option<String> {
        let wide_name = to_wide_null(value_name);
        let mut reg_type: REG_VALUE_TYPE = 0;
        let mut byte_len: u32 = 0;

        // First call queries the required buffer size in bytes.
        // SAFETY: Querying size with null data pointer is documented by Win32 API.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                wide_name.as_ptr(),
                ptr::null_mut(),
                &mut reg_type,
                ptr::null_mut(),
                &mut byte_len,
            )
        };
        if status != ERROR_SUCCESS || byte_len == 0 {
            return None;
        }
        if reg_type != REG_SZ && reg_type != REG_EXPAND_SZ {
            return None;
        }

        // Allocate UTF-16 buffer (round up to whole u16 elements + safety terminator).
        let u16_len = (byte_len as usize).div_ceil(2) + 1;
        let mut buf: Vec<u16> = vec![0; u16_len];
        let mut actual_bytes: u32 = (u16_len * 2) as u32;

        // SAFETY: `buf` has capacity `actual_bytes` bytes.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                wide_name.as_ptr(),
                ptr::null_mut(),
                &mut reg_type,
                buf.as_mut_ptr().cast::<u8>(),
                &mut actual_bytes,
            )
        };
        if status != ERROR_SUCCESS || (reg_type != REG_SZ && reg_type != REG_EXPAND_SZ) {
            return None;
        }

        let elem_count = ((actual_bytes as usize) / 2).min(buf.len());
        let slice = &buf[..elem_count];
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let raw = String::from_utf16_lossy(&slice[..end]);

        if reg_type == REG_EXPAND_SZ {
            Some(super::expand_env_vars(&raw))
        } else {
            Some(raw)
        }
    }

    pub(crate) fn list_subkeys(hive: Hive, subkey: &str, view: RegView) -> Vec<String> {
        let Some(key) = open_key(hive, subkey, view) else {
            return Vec::new();
        };

        let mut results = Vec::new();
        let mut index: u32 = 0;
        let mut buf: Vec<u16> = vec![0; 256];

        loop {
            let mut len: u32 = buf.len() as u32;
            // SAFETY: Enumerating subkeys into `buf` with explicit length.
            let status = unsafe {
                RegEnumKeyExW(
                    key.0,
                    index,
                    buf.as_mut_ptr(),
                    &mut len,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };

            if status == ERROR_SUCCESS {
                results.push(String::from_utf16_lossy(&buf[..len as usize]));
                index += 1;
            } else if status == ERROR_MORE_DATA {
                buf.resize(buf.len().saturating_mul(2).min(4096), 0);
                if buf.len() >= 4096 {
                    index += 1;
                }
            } else {
                // Covers `ERROR_NO_MORE_ITEMS` and any read/access error.
                break;
            }
        }

        results
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Hive, RegView};

    pub(crate) fn read_string(
        _hive: Hive,
        _subkey: &str,
        _value_name: &str,
        _view: RegView,
    ) -> Option<String> {
        None
    }

    pub(crate) fn list_subkeys(_hive: Hive, _subkey: &str, _view: RegView) -> Vec<String> {
        Vec::new()
    }
}

pub(crate) use imp::{list_subkeys, read_string};

/// Expand `%VAR%` environment placeholders using process environment variables.
pub(crate) fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        if let Some(end) = after_start.find('%') {
            let var_name = &after_start[..end];
            if !var_name.is_empty() {
                if let Ok(val) = std::env::var(var_name) {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(var_name);
                    out.push('%');
                }
            } else {
                out.push_str("%%");
            }
            rest = &after_start[end + 1..];
        } else {
            out.push('%');
            rest = after_start;
            break;
        }
    }
    out.push_str(rest);
    out
}
