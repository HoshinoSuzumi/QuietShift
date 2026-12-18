//! Stable, local-only interface shared by the launcher, panel and MCP adapter.
mod tray;
pub use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
    ptr::*,
    time::{Duration, Instant},
};
pub use tray::{TRAY_TIP_MAGIC, inherit_tray_pin, tray_class};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{Pipes::*, RemoteDesktop::ProcessIdToSessionId, Threading::*},
};
pub type Res<T> = Result<T, String>;
pub fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub fn last() -> String {
    err(io::Error::last_os_error())
}
pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
pub fn here() -> PathBuf {
    std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned()
}
pub fn base() -> PathBuf {
    let p = here();
    if p.parent().and_then(Path::file_name) == Some("versions".as_ref()) {
        p.parent().unwrap().parent().unwrap().to_owned()
    } else {
        p
    }
}
pub fn data() -> PathBuf {
    base().join("state")
}
pub const MAX_VERSION_LEN: usize = 128;
pub fn validate_version(v: &Version) -> Res<()> {
    let s = v.to_string();
    if s.is_empty()
        || s.len() > MAX_VERSION_LEN
        || s.contains('/')
        || s.contains('\\')
        || s.contains('\0')
        || s.contains("..")
    {
        return Err(format!("无效的版本号: {s}"));
    }
    Ok(())
}
pub fn parse_version(raw: &str) -> Res<Version> {
    if raw.is_empty() || raw.len() > MAX_VERSION_LEN {
        return Err(format!("版本号格式无效: {raw:?}"));
    }
    let v = Version::parse(raw).map_err(|e| format!("无效的 SemVer 版本号 {raw:?}: {e}"))?;
    validate_version(&v)?;
    if v.to_string() != raw {
        return Err(format!("版本号格式不规范: {raw:?}"));
    }
    Ok(v)
}
pub fn is_newer(candidate: &Version, baseline: &Version) -> bool {
    candidate.cmp_precedence(baseline) == std::cmp::Ordering::Greater
}
pub fn max_precedence<'a>(a: &'a Version, b: &'a Version) -> &'a Version {
    if is_newer(b, a) { b } else { a }
}
pub fn version_dir(v: &Version) -> PathBuf {
    base().join("versions").join(v.to_string())
}
pub fn read_json<T: serde::de::DeserializeOwned>(path: impl AsRef<Path>) -> Res<T> {
    serde_json::from_slice(&fs::read(path).map_err(err)?).map_err(err)
}
pub fn atomic(path: &Path, bytes: &[u8]) -> Res<()> {
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(err)?
    }
    let tmp = path.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = fs::File::create(&tmp).map_err(err)?;
    file.write_all(bytes).map_err(err)?;
    file.sync_all().map_err(err)?;
    drop(file);
    if unsafe {
        MoveFileExW(
            wide(&tmp).as_ptr(),
            wide(path).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(last());
    }
    Ok(())
}
pub fn save(path: &Path, value: &impl Serialize) -> Res<()> {
    atomic(path, &serde_json::to_vec_pretty(value).map_err(err)?)
}
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Versions {
    pub active: Version,
    pub previous: Option<Version>,
    pub highest: Version,
}
impl Versions {
    pub fn validate(&self) -> Res<()> {
        validate_version(&self.active)?;
        if let Some(prev) = &self.previous {
            validate_version(prev)?;
        }
        validate_version(&self.highest)?;
        Ok(())
    }
    pub fn load() -> Res<Self> {
        let versions: Self = read_json(data().join("versions.json"))?;
        versions.validate()?;
        Ok(versions)
    }
    pub fn persist(&self) -> Res<()> {
        self.validate()?;
        save(&data().join("versions.json"), self)
    }
}
pub fn key() -> Res<String> {
    fs::read_to_string(base().join("publisher.pub"))
        .map(|s| s.trim().to_owned())
        .map_err(err)
}
pub fn session(pid: u32) -> Option<u32> {
    let mut s = 0;
    (unsafe { ProcessIdToSessionId(pid, &mut s) } != 0).then_some(s)
}
pub fn instance() -> String {
    // The installation and login session define one independent runtime.
    let mut h = 0xcbf29ce484222325u64;
    for b in base().to_string_lossy().to_lowercase().bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!(
        "QuietShift.v1.{}.{h:x}",
        session(std::process::id()).unwrap_or(0)
    )
}
fn pipe_name() -> Vec<u16> {
    wide(format!(r"\\.\pipe\{}", instance()))
}
pub struct Handle(pub HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
pub fn single(name: &str) -> Res<Handle> {
    unsafe {
        let h = CreateMutexW(
            null(),
            0,
            wide(format!("Local\\{}.{}", instance(), name)).as_ptr(),
        );
        if h.is_null() {
            return Err(last());
        }
        let already = GetLastError() == ERROR_ALREADY_EXISTS;
        let h = Handle(h);
        if already {
            Err("已运行".into())
        } else {
            Ok(h)
        }
    }
}
pub fn image(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let h = Handle(h);
        image_handle(&h)
    }
}
pub fn image_handle(handle: &Handle) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buf = [0u16; 2048];
    let mut n = buf.len() as u32;
    if unsafe { QueryFullProcessImageNameW(handle.0, 0, buf.as_mut_ptr(), &mut n) } == 0 {
        return None;
    }
    Some(std::ffi::OsString::from_wide(&buf[..n as usize]).into())
}
fn sid_sddl() -> Res<Vec<u16>> {
    unsafe {
        let mut t = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t) == 0 {
            return Err(last());
        }
        let token = Handle(t);
        let mut buf = [0usize; 128];
        let mut n = 0;
        if GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut n,
        ) == 0
        {
            return Err(last());
        }
        let user = &*buf.as_ptr().cast::<TOKEN_USER>();
        let mut sid = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid) == 0 {
            return Err(last());
        }
        let mut n = 0;
        while *sid.add(n) != 0 {
            n += 1
        }
        let id = String::from_utf16_lossy(std::slice::from_raw_parts(sid, n));
        LocalFree(sid.cast());
        Ok(wide(format!("D:P(A;;GA;;;{id})")))
    }
}
const MAX_REPLY: usize = 512 * 1024;
const MAX_REQUEST: usize = 16 * 1024;
fn read_frame(f: &mut fs::File, limit: usize, wait: u64) -> Res<Vec<u8>> {
    let until = Instant::now() + Duration::from_millis(wait);
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    let mut delay = 1;
    loop {
        let mut n = 0;
        if unsafe {
            PeekNamedPipe(
                f.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut n,
                null_mut(),
            )
        } == 0
        {
            return Err(last());
        }
        if n > 0 {
            let size = (n as usize).min(chunk.len());
            let n = f.read(&mut chunk[..size]).map_err(err)?;
            bytes.extend_from_slice(&chunk[..n]);
            if bytes.len() > limit {
                return Err("消息过长".into());
            }
            if bytes.ends_with(b"\n") {
                return Ok(bytes);
            }
        } else {
            std::thread::sleep(Duration::from_millis(delay));
            delay = (delay * 2).min(16);
        }
        if Instant::now() >= until {
            return Err("本地通信超时".into());
        }
    }
}
fn send(f: &mut fs::File, v: &Value) -> Res<()> {
    let mut data = serde_json::to_vec(v).map_err(err)?;
    data.push(10);
    f.write_all(&data).map_err(err)
}
pub fn rpc(request: Value) -> Res<Value> {
    unsafe {
        let until = Instant::now() + Duration::from_millis(1700);
        let name = pipe_name();
        let mut h = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        );
        while h == INVALID_HANDLE_VALUE
            && GetLastError() == ERROR_PIPE_BUSY
            && Instant::now() < until
        {
            WaitNamedPipeW(name.as_ptr(), 100);
            h = CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            );
        }
        if h == INVALID_HANDLE_VALUE {
            return Err(format!("核心未连接，{}", last()));
        }
        let mut f = fs::File::from_raw_handle(h);
        let mut server = 0;
        if GetNamedPipeServerProcessId(h, &mut server) == 0
            || !image(server).is_some_and(|p| component(&p, "runtime.exe").is_some())
        {
            return Err("无法验证核心身份".into());
        }
        if serde_json::to_vec(&request).map_err(err)?.len() >= MAX_REQUEST {
            return Err("请求过长".into());
        }
        send(&mut f, &request)?;
        let buf = read_frame(&mut f, MAX_REPLY, 4500)?;
        let _ = f.write_all(b"+\n");
        let v: Value = serde_json::from_slice(&buf).map_err(err)?;
        if let Some(e) = v["error"].as_str() {
            Err(e.into())
        } else {
            Ok(v["ok"].clone())
        }
    }
}
pub struct Listener(fs::File);
impl Listener {
    pub fn new() -> Res<Self> {
        unsafe {
            let mut sd = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sid_sddl()?.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            ) == 0
            {
                return Err(last());
            }
            let sa = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as _,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            let h = CreateNamedPipeW(
                pipe_name().as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                MAX_REPLY as _,
                MAX_REQUEST as _,
                500,
                &sa,
            );
            let result = if h == INVALID_HANDLE_VALUE {
                Err(last())
            } else {
                Ok(Self(fs::File::from_raw_handle(h)))
            };
            LocalFree(sd);
            result
        }
    }
    pub fn serve(mut self, mut handler: impl FnMut(u32, Value) -> Res<Value>) {
        unsafe {
            let h = self.0.as_raw_handle();
            loop {
                if ConnectNamedPipe(h, null_mut()) == 0 && GetLastError() != ERROR_PIPE_CONNECTED {
                    DisconnectNamedPipe(h);
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                let mut pid = 0;
                let result = if GetNamedPipeClientProcessId(h, &mut pid) != 0 {
                    read_frame(&mut self.0, MAX_REQUEST, 600)
                        .and_then(|s| serde_json::from_slice(&s).map_err(err))
                        .and_then(|req| handler(pid, req))
                } else {
                    Err(last())
                };
                let mut v = match result {
                    Ok(v) => json!({"ok":v}),
                    Err(e) => json!({"error":e}),
                };
                if v.to_string().len() + 1 > MAX_REPLY {
                    v = json!({"error":"响应太大，请缩小查询范围"})
                }
                if send(&mut self.0, &v).is_ok() {
                    let _ = read_frame(&mut self.0, 4, 500);
                }
                DisconnectNamedPipe(h);
            }
        }
    }
}
pub fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
}
pub fn component(path: &Path, name: &str) -> Option<Version> {
    let v = parse_version(path.parent()?.file_name()?.to_str()?).ok()?;
    same_path(&version_dir(&v).join(name), path).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_semver_and_rejects_invalid_strings() {
        let v = parse_version("0.1.0+4").unwrap();
        assert_eq!(v.major, 0);
        assert_eq!(v.minor, 1);
        assert_eq!(v.patch, 0);
        assert_eq!(v.build.as_str(), "4");

        let pre = parse_version("0.2.0-rc.1+5").unwrap();
        assert_eq!(pre.pre.as_str(), "rc.1");
        assert_eq!(pre.build.as_str(), "5");

        let too_long = format!("0.1.0+{}", "1".repeat(MAX_VERSION_LEN));
        for bad in [
            "", "1", "0.1.0.4", "v0.1.0", "01.0.0", " 0.1.0", "0.1.0 ", &too_long,
        ] {
            assert!(
                parse_version(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn semver_precedence_ignores_build_metadata() {
        let v010_4 = parse_version("0.1.0+4").unwrap();
        let v010_5 = parse_version("0.1.0+5").unwrap();
        let v010_rc1_9 = parse_version("0.1.0-rc.1+9").unwrap();
        let v011_2 = parse_version("0.1.1+2").unwrap();

        assert!(!is_newer(&v010_5, &v010_4));
        assert!(!is_newer(&v010_4, &v010_5));
        assert!(is_newer(&v010_4, &v010_rc1_9));
        assert!(!is_newer(&v010_rc1_9, &v010_4));
        assert!(is_newer(&v011_2, &v010_5));
        assert_eq!(max_precedence(&v010_4, &v011_2), &v011_2);
        assert_eq!(max_precedence(&v010_4, &v010_5), &v010_4);
    }

    #[test]
    fn versions_json_roundtrip_and_legacy_rejection() {
        let v = Versions {
            active: parse_version("0.1.0+4").unwrap(),
            previous: Some(parse_version("0.1.0-rc.1+3").unwrap()),
            highest: parse_version("0.1.1+5").unwrap(),
        };
        let encoded = serde_json::to_string(&v).unwrap();
        let decoded: Versions = serde_json::from_str(&encoded).unwrap();
        decoded.validate().unwrap();
        assert_eq!(decoded, v);

        let legacy = r#"{"active":3,"previous":2,"highest":3}"#;
        assert!(serde_json::from_str::<Versions>(legacy).is_err());

        let unknown_field = r#"{"active":"0.1.0+4","previous":null,"highest":"0.1.0+4","extra":1}"#;
        assert!(serde_json::from_str::<Versions>(unknown_field).is_err());
    }
}
