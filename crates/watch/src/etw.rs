use std::collections::hash_map::RandomState;
use std::ffi::c_void;
use std::hash::{BuildHasher, Hasher};
use std::mem::{align_of, size_of};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER,
    ERROR_NO_SYSTEM_RESOURCES, ERROR_NOT_SUPPORTED, ERROR_SUCCESS, GetLastError,
};
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, ENABLE_TRACE_PARAMETERS,
    ENABLE_TRACE_PARAMETERS_VERSION_2, EVENT_CONTROL_CODE_DISABLE_PROVIDER,
    EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_FILTER_DESCRIPTOR, EVENT_FILTER_TYPE_EVENT_ID,
    EVENT_RECORD, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW,
    EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING, EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE,
    EnableTraceEx2, OpenTraceW, PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME,
    PROCESSTRACE_HANDLE, PROPERTY_DATA_DESCRIPTOR, ProcessTrace, StartTraceW,
    TRACE_LEVEL_INFORMATION, TdhGetProperty, WNODE_FLAG_TRACED_GUID,
};
use windows_sys::core::GUID;

use crate::Event;
use crate::dispatch::EventDispatcher;
use crate::parse::{
    EVENT_ID_PROCESS_START, EVENT_ID_PROCESS_STOP, KERNEL_PROCESS_PROVIDER_GUID,
    MAX_KNOWN_START_VERSION, MAX_KNOWN_STOP_VERSION, RawGuid, WINEVENT_KEYWORD_PROCESS,
    parse_kernel_process_payload, parse_record,
};

#[cfg(target_pointer_width = "64")]
const INVALID_PROCESSTRACE_HANDLE: u64 = u64::MAX;
#[cfg(target_pointer_width = "32")]
const INVALID_PROCESSTRACE_HANDLE: u64 = u32::MAX as u64;

/// Maximum UTF-16 code units reserved in `EVENT_TRACE_PROPERTIES` for the logger name.
/// Our generated names are ~45 UTF-16 units; 256 leaves ample space for `ControlTraceW`.
const MAX_SESSION_NAME_CHARS: usize = 256;

/// Minimal real-time session buffering: 16 KB per buffer, 2 min / 8 max (32 KB..128 KB).
const SESSION_BUFFER_SIZE_KB: u32 = 16;
const SESSION_MIN_BUFFERS: u32 = 2;
const SESSION_MAX_BUFFERS: u32 = 8;
const SESSION_FLUSH_TIMER_SECS: u32 = 1;

/// Maximum retries if a generated session name collides (`ERROR_ALREADY_EXISTS`).
const MAX_NAME_COLLISION_RETRIES: usize = 4;

static SESSION_SEQ: AtomicU64 = AtomicU64::new(0);

#[inline]
const fn to_win_guid(g: RawGuid) -> GUID {
    GUID {
        data1: g.data1,
        data2: g.data2,
        data3: g.data3,
        data4: g.data4,
    }
}

#[inline]
const fn from_win_guid(g: GUID) -> RawGuid {
    RawGuid {
        data1: g.data1,
        data2: g.data2,
        data3: g.data3,
        data4: g.data4,
    }
}

const WIN_KERNEL_PROCESS_PROVIDER_GUID: GUID = to_win_guid(KERNEL_PROCESS_PROVIDER_GUID);

/// `EVENT_FILTER_EVENT_ID` specialized for 2 event IDs (`ProcessStart = 1`, `ProcessStop = 2`).
#[repr(C)]
struct EventIdFilter2 {
    filter_in: u8,
    reserved: u8,
    count: u16,
    events: [u16; 2],
}

/// 8-byte aligned buffer holding `EVENT_TRACE_PROPERTIES` plus trailing room for the
/// wide session name.
struct SessionProperties {
    words: Vec<u64>,
}

impl SessionProperties {
    const TOTAL_BYTES: usize = {
        const {
            assert!(align_of::<EVENT_TRACE_PROPERTIES>() <= align_of::<u64>());
        }
        let raw = size_of::<EVENT_TRACE_PROPERTIES>() + MAX_SESSION_NAME_CHARS * size_of::<u16>();
        let word = size_of::<u64>();
        raw.div_ceil(word) * word
    };

    fn new_zeroed() -> Self {
        Self {
            words: vec![0u64; Self::TOTAL_BYTES / size_of::<u64>()],
        }
    }

    fn new_start(session_guid: GUID, no_per_processor_buffering: bool) -> Self {
        let mut this = Self::new_zeroed();
        let props = this.as_mut();
        props.Wnode.BufferSize = Self::TOTAL_BYTES as u32;
        props.Wnode.Guid = session_guid;
        props.Wnode.ClientContext = 1; // QPC clock
        props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        props.BufferSize = SESSION_BUFFER_SIZE_KB;
        props.MinimumBuffers = SESSION_MIN_BUFFERS;
        props.MaximumBuffers = SESSION_MAX_BUFFERS;
        props.FlushTimer = SESSION_FLUSH_TIMER_SECS;
        props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE
            | if no_per_processor_buffering {
                EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING
            } else {
                0
            };
        props.LogFileNameOffset = 0;
        props.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
        this
    }

    fn new_stop() -> Self {
        let mut this = Self::new_zeroed();
        let props = this.as_mut();
        props.Wnode.BufferSize = Self::TOTAL_BYTES as u32;
        props.LogFileNameOffset = 0;
        props.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
        this
    }

    fn as_mut_ptr(&mut self) -> *mut EVENT_TRACE_PROPERTIES {
        self.words.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>()
    }

    fn as_mut(&mut self) -> &mut EVENT_TRACE_PROPERTIES {
        // SAFETY: `words` is zero-initialized, properly aligned (>= align_of::<EVENT_TRACE_PROPERTIES>()),
        // and strictly larger than `size_of::<EVENT_TRACE_PROPERTIES>()`.
        unsafe { &mut *self.as_mut_ptr() }
    }
}

/// Shared shutdown flag accessed by both `EtwSubscription::drop` and the ETW consumer thread.
struct SharedControl {
    stop_requested: AtomicBool,
}

/// Context owned exclusively by the `ProcessTrace` worker thread and passed via
/// `EVENT_TRACE_LOGFILEW.Context`.
struct ConsumerContext {
    control: Arc<SharedControl>,
    dispatcher: EventDispatcher,
}

/// Owned heap pointer to `ConsumerContext` preserving raw pointer provenance across moves
/// into the consumer thread until after `ProcessTrace` returns.
struct RawContext(*mut ConsumerContext);

// SAFETY: `ConsumerContext` is `Send`, and `RawContext` enforces unique ownership:
// it is created before `OpenTraceW`, moved once into the worker thread, accessed only
// synchronously by ETW callbacks on that thread during `ProcessTrace`, and freed on Drop
// after `ProcessTrace` returns.
unsafe impl Send for RawContext {}

impl RawContext {
    fn new(ctx: ConsumerContext) -> Self {
        Self(Box::into_raw(Box::new(ctx)))
    }

    fn as_void_ptr(&self) -> *mut c_void {
        self.0.cast::<c_void>()
    }

    fn as_mut(&mut self) -> &mut ConsumerContext {
        // SAFETY: Only called on the worker thread when `ProcessTrace` is not active.
        unsafe { &mut *self.0 }
    }
}

impl Drop for RawContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Allocated with `Box::into_raw` in `RawContext::new` and dropped once
            // after `ProcessTrace` has returned (or if startup fails before `ProcessTrace`).
            unsafe {
                drop(Box::from_raw(self.0));
            }
            self.0 = ptr::null_mut();
        }
    }
}

/// RAII guard for a tracing session created by THIS process via `StartTraceW`.
///
/// Guarantees we only ever stop our own uniquely named session, including on partial startup
/// failure (e.g., if `EnableTraceEx2`, `OpenTraceW`, or thread spawn fails).
struct OwnedSession {
    handle: CONTROLTRACE_HANDLE,
    name_w: Vec<u16>,
    name: String,
    stopped: bool,
}

impl OwnedSession {
    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;

        // Best-effort disable of our provider before stopping the session.
        if self.handle.Value != 0 {
            // SAFETY: `self.handle` is a valid session handle created by our `StartTraceW`.
            unsafe {
                let _ = EnableTraceEx2(
                    self.handle,
                    &WIN_KERNEL_PROCESS_PROVIDER_GUID,
                    EVENT_CONTROL_CODE_DISABLE_PROVIDER,
                    0,
                    0,
                    0,
                    0,
                    ptr::null(),
                );
            }
        }

        let mut props = SessionProperties::new_stop();
        // SAFETY: `props` is validly initialized for `ControlTraceW(..., EVENT_TRACE_CONTROL_STOP)`.
        let status = unsafe {
            ControlTraceW(
                self.handle,
                ptr::null(),
                props.as_mut_ptr(),
                EVENT_TRACE_CONTROL_STOP,
            )
        };

        // If the handle was invalidated, fall back strictly to our own unique session name.
        if status == ERROR_INVALID_HANDLE {
            let mut fallback_props = SessionProperties::new_stop();
            // SAFETY: `self.name_w` is NUL-terminated UTF-16 for the session we started.
            unsafe {
                let _ = ControlTraceW(
                    CONTROLTRACE_HANDLE { Value: 0 },
                    self.name_w.as_ptr(),
                    fallback_props.as_mut_ptr(),
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
        }
    }
}

impl Drop for OwnedSession {
    fn drop(&mut self) {
        self.stop();
    }
}

/// RAII guard for a consumer handle returned by `OpenTraceW`.
struct OwnedTraceHandle(PROCESSTRACE_HANDLE);

// SAFETY: `PROCESSTRACE_HANDLE` is an opaque OS handle transferred once to the consumer thread
// and closed once on drop after `ProcessTrace` returns.
unsafe impl Send for OwnedTraceHandle {}

impl Drop for OwnedTraceHandle {
    fn drop(&mut self) {
        if self.0.Value != INVALID_PROCESSTRACE_HANDLE {
            // SAFETY: Handle came from `OpenTraceW` and is closed exactly once.
            unsafe {
                let _ = CloseTrace(self.0);
            }
            self.0.Value = INVALID_PROCESSTRACE_HANDLE;
        }
    }
}

/// Active Windows ETW process start/exit subscription.
pub(crate) struct EtwSubscription {
    control: Arc<SharedControl>,
    session: OwnedSession,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for EtwSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EtwSubscription")
            .field("session", &self.session.name)
            .field("active", &!self.session.stopped)
            .finish()
    }
}

impl Drop for EtwSubscription {
    fn drop(&mut self) {
        // 1. Tell callbacks to stop immediately.
        self.control.stop_requested.store(true, Ordering::Release);

        // 2. Disable provider and stop our dedicated ETW session. Stopping a real-time
        //    session immediately unblocks `ProcessTrace` on the consumer thread.
        self.session.stop();

        // 3. Join the consumer thread so no callback can run after `Subscription` is dropped
        //    and `CloseTrace` + `ConsumerContext` cleanup have completed.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Starts a dedicated, uniquely named real-time ETW session subscribed only to
/// `Microsoft-Windows-Kernel-Process` process start/exit events.
pub(crate) fn subscribe(tx: SyncSender<Event>) -> Result<EtwSubscription, String> {
    let mut session = start_unique_session()?;
    enable_kernel_process_provider(session.handle)?;

    let control = Arc::new(SharedControl {
        stop_requested: AtomicBool::new(false),
    });
    let raw_ctx = RawContext::new(ConsumerContext {
        control: Arc::clone(&control),
        dispatcher: EventDispatcher::new(tx),
    });

    let mut logfile = EVENT_TRACE_LOGFILEW {
        LoggerName: session.name_w.as_mut_ptr(),
        BufferCallback: Some(buffer_callback),
        Context: raw_ctx.as_void_ptr(),
        ..Default::default()
    };
    logfile.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    logfile.Anonymous2.EventRecordCallback = Some(event_record_callback);

    // SAFETY: `logfile` points to valid NUL-terminated UTF-16 `session.name_w`, valid static
    // callbacks, and `raw_ctx` which outlives `ProcessTrace`.
    let trace_handle = unsafe { OpenTraceW(&mut logfile) };
    if trace_handle.Value == INVALID_PROCESSTRACE_HANDLE {
        let err = unsafe { GetLastError() };
        return Err(format_win32_error("OpenTraceW", err));
    }
    let owned_handle = OwnedTraceHandle(trace_handle);

    let worker = thread::Builder::new()
        .name("qs-watch-etw".to_string())
        .spawn(move || {
            // Keep `raw_ctx` declared before `owned_handle` so `owned_handle` (`CloseTrace`)
            // drops before `raw_ctx` (`Box::from_raw`).
            let mut raw_ctx = raw_ctx;
            let owned_handle = owned_handle;

            if !raw_ctx
                .as_mut()
                .control
                .stop_requested
                .load(Ordering::Acquire)
            {
                let handle = owned_handle.0;
                // SAFETY: `handle` is open and valid, `raw_ctx` remains alive and unaliased
                // by this frame for the entire duration of `ProcessTrace`.
                let _status = unsafe { ProcessTrace(&handle, 1, ptr::null(), ptr::null()) };

                // If `ProcessTrace` exited while neither the caller requested drop nor the
                // receiver disconnected (e.g., external session stop), notify the caller.
                let ctx = raw_ctx.as_mut();
                if !ctx.control.stop_requested.load(Ordering::Acquire)
                    && !ctx.dispatcher.is_disconnected()
                {
                    let _ = ctx.dispatcher.send(Event::Lost);
                }
            }

            drop(owned_handle);
            drop(raw_ctx);
        })
        .map_err(|e| format!("failed to spawn ETW consumer thread: {e}"))?;

    Ok(EtwSubscription {
        control,
        session,
        worker: Some(worker),
    })
}

fn start_unique_session() -> Result<OwnedSession, String> {
    for _ in 0..MAX_NAME_COLLISION_RETRIES {
        let (name, name_w, guid) = generate_unique_session_identity();

        let mut props = SessionProperties::new_start(guid, true);
        let mut handle = CONTROLTRACE_HANDLE::default();

        // SAFETY: `name_w` is NUL-terminated UTF-16 and `props` is properly sized & aligned.
        let mut status = unsafe { StartTraceW(&mut handle, name_w.as_ptr(), props.as_mut_ptr()) };

        // Fall back if a Windows build rejects `EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING`.
        if status == ERROR_INVALID_PARAMETER {
            let mut fallback_props = SessionProperties::new_start(guid, false);
            handle = CONTROLTRACE_HANDLE::default();
            // SAFETY: same as above.
            status =
                unsafe { StartTraceW(&mut handle, name_w.as_ptr(), fallback_props.as_mut_ptr()) };
        }

        if status == ERROR_SUCCESS {
            return Ok(OwnedSession {
                handle,
                name_w,
                name,
                stopped: false,
            });
        }

        if status == ERROR_ALREADY_EXISTS {
            // Never touch or stop an existing session owned by someone else; retry with a new name.
            continue;
        }

        return Err(format_win32_error("StartTraceW", status));
    }

    Err(format_win32_error("StartTraceW", ERROR_ALREADY_EXISTS))
}

fn enable_kernel_process_provider(session_handle: CONTROLTRACE_HANDLE) -> Result<(), String> {
    // Request kernel-side Event ID filtering for ONLY ProcessStart (1) and ProcessStop (2),
    // with EnableProperty = 0 (no SID, stack walk, or extra extended metadata).
    let filter = EventIdFilter2 {
        filter_in: 1,
        reserved: 0,
        count: 2,
        events: [EVENT_ID_PROCESS_START, EVENT_ID_PROCESS_STOP],
    };
    let mut filter_desc = EVENT_FILTER_DESCRIPTOR {
        Ptr: (&raw const filter) as usize as u64,
        Size: size_of::<EventIdFilter2>() as u32,
        Type: EVENT_FILTER_TYPE_EVENT_ID,
    };
    let params = ENABLE_TRACE_PARAMETERS {
        Version: ENABLE_TRACE_PARAMETERS_VERSION_2,
        EnableProperty: 0,
        ControlFlags: 0,
        SourceId: GUID::from_u128(0),
        EnableFilterDesc: &raw mut filter_desc,
        FilterDescCount: 1,
    };

    // SAFETY: `session_handle` is our active session; pointers remain valid for the call.
    let mut status = unsafe {
        EnableTraceEx2(
            session_handle,
            &WIN_KERNEL_PROCESS_PROVIDER_GUID,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER,
            TRACE_LEVEL_INFORMATION as u8,
            WINEVENT_KEYWORD_PROCESS,
            0,
            0,
            &params,
        )
    };

    // If Event ID filtering is rejected on a host, fall back to keyword-only filtering
    // (still limited to `WINEVENT_KEYWORD_PROCESS` and filtered in `parse_record`).
    if status == ERROR_INVALID_PARAMETER || status == ERROR_NOT_SUPPORTED {
        // SAFETY: `session_handle` is our active session.
        status = unsafe {
            EnableTraceEx2(
                session_handle,
                &WIN_KERNEL_PROCESS_PROVIDER_GUID,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                TRACE_LEVEL_INFORMATION as u8,
                WINEVENT_KEYWORD_PROCESS,
                0,
                0,
                ptr::null(),
            )
        };
    }

    if status != ERROR_SUCCESS {
        return Err(format_win32_error("EnableTraceEx2", status));
    }
    Ok(())
}

fn generate_unique_session_identity() -> (String, Vec<u16>, GUID) {
    let pid = std::process::id();
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let r1 = hash_entropy(pid, seq, nanos, 0xA5A5_5A5A);
    let r2 = hash_entropy(pid, seq, nanos, 0x3C3C_C3C3);

    let name = format!("qs-watch-{pid}-{seq}-{r1:016x}");
    let mut name_w: Vec<u16> = name.encode_utf16().collect();
    name_w.push(0);

    // Construct an RFC 4122 version-4 UUID from the two entropy halves.
    let raw_uuid = ((((r1 as u128) << 64) | (r2 as u128))
        & !((0xF000u128 << 64) | (0xC000u128 << 48)))
        | (0x4000u128 << 64)
        | (0x8000u128 << 48);
    let guid = GUID::from_u128(raw_uuid);

    (name, name_w, guid)
}

fn hash_entropy(pid: u32, seq: u64, nanos: u128, salt: u64) -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(pid);
    hasher.write_u64(seq);
    hasher.write_u128(nanos);
    hasher.write_u64(salt);
    hasher.finish()
}

/// Rare-path fallback for hypothetical future Windows schema versions (> v5 Start / > v2 Stop).
/// Queries only the numeric `u32` property requested, never sensitive strings or SIDs.
unsafe fn tdh_read_u32(record: *const EVENT_RECORD, prop_name_w: &[u16]) -> Option<u32> {
    let desc = PROPERTY_DATA_DESCRIPTOR {
        PropertyName: prop_name_w.as_ptr() as usize as u64,
        ArrayIndex: u32::MAX,
        Reserved: 0,
    };
    let mut buf = [0u8; 4];
    // SAFETY: `record` is valid for the duration of `event_record_callback`, `prop_name_w`
    // is NUL-terminated UTF-16, and `buf` is 4 bytes.
    let status = unsafe {
        TdhGetProperty(
            record,
            0,
            ptr::null(),
            1,
            &desc,
            buf.len() as u32,
            buf.as_mut_ptr(),
        )
    };
    if status == ERROR_SUCCESS {
        Some(u32::from_le_bytes(buf))
    } else {
        None
    }
}

/// NUL-terminated UTF-16 `"ProcessID"`.
const PROP_PROCESS_ID: &[u16] = &[
    b'P' as u16,
    b'r' as u16,
    b'o' as u16,
    b'c' as u16,
    b'e' as u16,
    b's' as u16,
    b's' as u16,
    b'I' as u16,
    b'D' as u16,
    0,
];

/// NUL-terminated UTF-16 `"ParentProcessID"`.
const PROP_PARENT_PROCESS_ID: &[u16] = &[
    b'P' as u16,
    b'a' as u16,
    b'r' as u16,
    b'e' as u16,
    b'n' as u16,
    b't' as u16,
    b'P' as u16,
    b'r' as u16,
    b'o' as u16,
    b'c' as u16,
    b'e' as u16,
    b's' as u16,
    b's' as u16,
    b'I' as u16,
    b'D' as u16,
    0,
];

unsafe extern "system" fn event_record_callback(record_ptr: *mut EVENT_RECORD) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if record_ptr.is_null() {
            return;
        }
        // SAFETY: ETW guarantees `record_ptr` is valid for the duration of the callback.
        let record = unsafe { &*record_ptr };
        if record.UserContext.is_null() {
            return;
        }
        // SAFETY: `UserContext` is our `RawContext` pointer, accessed exclusively on the
        // `ProcessTrace` worker thread while `ProcessTrace` is running.
        let ctx = unsafe { &mut *record.UserContext.cast::<ConsumerContext>() };

        if ctx.control.stop_requested.load(Ordering::Acquire) || ctx.dispatcher.is_disconnected() {
            return;
        }

        let provider = from_win_guid(record.EventHeader.ProviderId);
        let desc = record.EventHeader.EventDescriptor;
        let user_data: &[u8] = if record.UserData.is_null() || record.UserDataLength == 0 {
            &[]
        } else {
            // SAFETY: ETW guarantees `UserData` has at least `UserDataLength` readable bytes.
            unsafe {
                std::slice::from_raw_parts(
                    record.UserData.cast::<u8>(),
                    record.UserDataLength as usize,
                )
            }
        };

        let event = if provider == KERNEL_PROCESS_PROVIDER_GUID
            && desc.Id == EVENT_ID_PROCESS_START
            && desc.Version > MAX_KNOWN_START_VERSION
        {
            // SAFETY: `record_ptr` is valid for the duration of the callback.
            let tdh = unsafe {
                tdh_read_u32(record_ptr, PROP_PROCESS_ID)
                    .zip(tdh_read_u32(record_ptr, PROP_PARENT_PROCESS_ID))
                    .map(|(pid, parent)| Event::Start { pid, parent })
            };
            tdh.or_else(|| parse_kernel_process_payload(desc.Id, desc.Version, user_data))
        } else if provider == KERNEL_PROCESS_PROVIDER_GUID
            && desc.Id == EVENT_ID_PROCESS_STOP
            && desc.Version > MAX_KNOWN_STOP_VERSION
        {
            // SAFETY: `record_ptr` is valid for the duration of the callback.
            let tdh =
                unsafe { tdh_read_u32(record_ptr, PROP_PROCESS_ID).map(|pid| Event::Exit { pid }) };
            tdh.or_else(|| parse_kernel_process_payload(desc.Id, desc.Version, user_data))
        } else {
            parse_record(provider, desc.Id, desc.Version, user_data)
        };

        if let Some(ev) = event {
            let _ = ctx.dispatcher.send(ev);
        }
    }));
}

unsafe extern "system" fn buffer_callback(logfile_ptr: *mut EVENT_TRACE_LOGFILEW) -> u32 {
    let keep_going = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if logfile_ptr.is_null() {
            return false;
        }
        // SAFETY: ETW guarantees `logfile_ptr` is valid for the duration of the callback.
        let logfile = unsafe { &*logfile_ptr };
        if logfile.Context.is_null() {
            return false;
        }
        // SAFETY: `Context` is our `RawContext` pointer, accessed exclusively on the
        // `ProcessTrace` worker thread while `ProcessTrace` is running.
        let ctx = unsafe { &mut *logfile.Context.cast::<ConsumerContext>() };

        if ctx.control.stop_requested.load(Ordering::Acquire) {
            return false;
        }

        ctx.dispatcher
            .on_buffer_callback(logfile.EventsLost, logfile.LogfileHeader.BuffersLost)
    }))
    .unwrap_or(false);

    u32::from(keep_going)
}

fn format_win32_error(op: &str, code: u32) -> String {
    match code {
        ERROR_ACCESS_DENIED => format!(
            "ETW {op} failed: ERROR_ACCESS_DENIED ({code}) - real-time kernel process tracing requires Administrator or Performance Log Users privileges; fall back to process snapshots"
        ),
        ERROR_NO_SYSTEM_RESOURCES => format!(
            "ETW {op} failed: ERROR_NO_SYSTEM_RESOURCES ({code}) - maximum ETW session limit reached"
        ),
        ERROR_ALREADY_EXISTS => {
            format!("ETW {op} failed: ERROR_ALREADY_EXISTS ({code}) - session name collision")
        }
        ERROR_INVALID_PARAMETER => format!("ETW {op} failed: ERROR_INVALID_PARAMETER ({code})"),
        ERROR_NOT_SUPPORTED => format!("ETW {op} failed: ERROR_NOT_SUPPORTED ({code})"),
        _ => format!("ETW {op} failed with Win32 error {code}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_session_identities_are_distinct_and_bounded() {
        let (n1, w1, g1) = generate_unique_session_identity();
        let (n2, w2, g2) = generate_unique_session_identity();

        assert_ne!(n1, n2);
        assert_ne!(w1, w2);
        assert_ne!(
            (g1.data1, g1.data2, g1.data3, g1.data4),
            (g2.data1, g2.data2, g2.data3, g2.data4)
        );
        assert!(n1.starts_with("qs-watch-"));
        assert!(w1.len() < MAX_SESSION_NAME_CHARS);
        assert_eq!(*w1.last().unwrap(), 0);
        // RFC 4122 version 4 and variant bits
        assert_eq!(g1.data3 >> 12, 4);
        assert_eq!(g1.data4[0] >> 6, 0b10);
    }

    #[test]
    fn session_properties_layout_is_valid() {
        let (_, _, guid) = generate_unique_session_identity();
        let mut props = SessionProperties::new_start(guid, true);
        let p = props.as_mut();

        assert_eq!(p.Wnode.BufferSize as usize, SessionProperties::TOTAL_BYTES);
        assert_eq!(p.Wnode.Flags, WNODE_FLAG_TRACED_GUID);
        assert_eq!(p.BufferSize, SESSION_BUFFER_SIZE_KB);
        assert_eq!(p.MinimumBuffers, SESSION_MIN_BUFFERS);
        assert_eq!(p.MaximumBuffers, SESSION_MAX_BUFFERS);
        assert_eq!(p.FlushTimer, SESSION_FLUSH_TIMER_SECS);
        assert_eq!(p.LogFileNameOffset, 0);
        assert_eq!(
            p.LoggerNameOffset as usize,
            size_of::<EVENT_TRACE_PROPERTIES>()
        );
        assert_ne!(p.LogFileMode & EVENT_TRACE_REAL_TIME_MODE, 0);
        assert_ne!(p.LogFileMode & EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING, 0);
    }

    #[test]
    fn access_denied_error_message_is_clear() {
        let msg = format_win32_error("StartTraceW", ERROR_ACCESS_DENIED);
        assert!(msg.contains("ERROR_ACCESS_DENIED"));
        assert!(msg.contains("(5)"));
    }

    #[test]
    fn event_record_and_buffer_callbacks_end_to_end() {
        use std::sync::mpsc;

        use crate::parse::RT_LOST_EVENT_GUID;

        let (tx, rx) = mpsc::sync_channel(8);
        let control = Arc::new(SharedControl {
            stop_requested: AtomicBool::new(false),
        });
        let raw_ctx = RawContext::new(ConsumerContext {
            control: Arc::clone(&control),
            dispatcher: EventDispatcher::new(tx),
        });

        // Build a synthetic v5 ProcessStart payload
        let mut start_payload = Vec::new();
        start_payload.extend_from_slice(&4321u32.to_le_bytes()); // ProcessID
        start_payload.extend_from_slice(&11u64.to_le_bytes()); // ProcessSequenceNumber
        start_payload.extend_from_slice(&22u64.to_le_bytes()); // CreateTime
        start_payload.extend_from_slice(&1234u32.to_le_bytes()); // ParentProcessID

        let mut start_rec = EVENT_RECORD::default();
        start_rec.EventHeader.ProviderId = WIN_KERNEL_PROCESS_PROVIDER_GUID;
        start_rec.EventHeader.EventDescriptor.Id = EVENT_ID_PROCESS_START;
        start_rec.EventHeader.EventDescriptor.Version = 5;
        start_rec.UserData = start_payload.as_mut_ptr().cast::<c_void>();
        start_rec.UserDataLength = start_payload.len() as u16;
        start_rec.UserContext = raw_ctx.as_void_ptr();

        let mut stop_payload = 4321u32.to_le_bytes();
        let mut stop_rec = EVENT_RECORD::default();
        stop_rec.EventHeader.ProviderId = WIN_KERNEL_PROCESS_PROVIDER_GUID;
        stop_rec.EventHeader.EventDescriptor.Id = EVENT_ID_PROCESS_STOP;
        stop_rec.EventHeader.EventDescriptor.Version = 2;
        stop_rec.UserData = stop_payload.as_mut_ptr().cast::<c_void>();
        stop_rec.UserDataLength = stop_payload.len() as u16;
        stop_rec.UserContext = raw_ctx.as_void_ptr();

        let mut lost_rec = EVENT_RECORD::default();
        lost_rec.EventHeader.ProviderId = to_win_guid(RT_LOST_EVENT_GUID);
        lost_rec.UserContext = raw_ctx.as_void_ptr();

        let mut logfile = EVENT_TRACE_LOGFILEW {
            Context: raw_ctx.as_void_ptr(),
            ..Default::default()
        };

        unsafe {
            // Null safety
            event_record_callback(ptr::null_mut());
            assert_eq!(buffer_callback(ptr::null_mut()), 0);

            // Real event delivery
            event_record_callback(&mut start_rec);
            event_record_callback(&mut stop_rec);
            event_record_callback(&mut lost_rec);

            // Buffer callback continues while active and emits Lost on BuffersLost bump
            assert_eq!(buffer_callback(&mut logfile), 1);
            logfile.LogfileHeader.BuffersLost = 1;
            assert_eq!(buffer_callback(&mut logfile), 1);

            // Stop request stops both callbacks immediately
            control.stop_requested.store(true, Ordering::Release);
            assert_eq!(buffer_callback(&mut logfile), 0);
            event_record_callback(&mut stop_rec);
        }

        assert_eq!(
            rx.try_recv().unwrap(),
            Event::Start {
                pid: 4321,
                parent: 1234
            }
        );
        assert_eq!(rx.try_recv().unwrap(), Event::Exit { pid: 4321 });
        assert_eq!(rx.try_recv().unwrap(), Event::Lost);
        assert_eq!(rx.try_recv().unwrap(), Event::Lost);
        assert!(rx.try_recv().is_err());

        drop(raw_ctx);
    }
}
