//! Zero-driver, non-admin CPU package (Windows EMI) and GPU (NVIDIA NVML) power telemetry.
use crate::{
    Mode,
    power::Level,
    stats::{MAX_VALID_WATTS, STATS_RETENTION_DAYS, StatsLedger, combine_opt_sum, round1},
};
use qs_common::{Handle, wide};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    ffi::c_void,
    path::PathBuf,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{FreeLibrary, GENERIC_READ, HANDLE, HMODULE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
        System::{
            IO::DeviceIoControl,
            LibraryLoader::{
                GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LOAD_WITH_ALTERED_SEARCH_PATH,
                LoadLibraryExW,
            },
        },
    },
    core::GUID,
};

const MIN_SAMPLE_GAP: Duration = Duration::from_millis(850);
const MAX_GPU_GAP: Duration = Duration::from_secs(60);
const MAX_RECENT_SAMPLES: usize = 16;

// {45BD8344-7ED6-49cf-A440-C276C933B053} from Windows SDK emi.h
const GUID_DEVICE_ENERGY_METER: GUID = GUID {
    data1: 0x45bd_8344,
    data2: 0x7ed6,
    data3: 0x49cf,
    data4: [0xa4, 0x40, 0xc2, 0x76, 0xc9, 0x33, 0xb0, 0x53],
};

const CM_GET_DEVICE_INTERFACE_LIST_PRESENT: u32 = 0;
const IOCTL_EMI_GET_VERSION: u32 = 0x0022_4000;
const IOCTL_EMI_GET_METADATA_SIZE: u32 = 0x0022_4004;
const IOCTL_EMI_GET_METADATA: u32 = 0x0022_4008;
const IOCTL_EMI_GET_MEASUREMENT: u32 = 0x0022_400C;
const EMI_VERSION_V1: u16 = 1;
const EMI_VERSION_V2: u16 = 2;
const EMI_UNIT_PICOWATT_HOURS: u32 = 0;
const EMI_MIN_TICKS: u64 = 1_000_000; // 100 ms in 100 ns ticks
const EMI_MAX_TICKS: u64 = 600_000_000; // 60 s in 100 ns ticks
const MAX_WATTS: f64 = MAX_VALID_WATTS;

type CmGetSizeFn = unsafe extern "system" fn(*mut u32, *const GUID, *const u16, u32) -> u32;
type CmGetListFn = unsafe extern "system" fn(*const GUID, *const u16, *mut u16, u32, u32) -> u32;

struct LibraryGuard(HMODULE);

impl Drop for LibraryGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                FreeLibrary(self.0);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum EmiStep {
    TooShort,
    Reset,
    Valid { watts: f64, wh: f64, dt_ms: u64 },
}

fn decode_utf16_z(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units).trim().to_owned()
}

fn is_cpu_package_channel(oem: &str, model: &str, channel: &str) -> bool {
    let oem = oem.trim().to_ascii_lowercase();
    let model = model.trim().to_ascii_lowercase();
    let ch = channel.trim().to_ascii_lowercase();
    if ch.is_empty() {
        return false;
    }
    if ch.contains("gpu")
        || ch.contains("psys")
        || ch.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| {
            matches!(
                tok,
                "pp0" | "pp1" | "dram" | "gt" | "core" | "cores" | "uncore" | "memory" | "mem"
            )
        })
    {
        return false;
    }
    ch.ends_with("_pkg")
        || matches!(ch.as_str(), "pkg" | "package" | "cpu_pkg" | "cpu_package")
        || (oem == "microsoft" && model == "ppm" && (ch.contains("package") || ch.contains("pkg")))
}

/// Parses `EMI_METADATA_V2` without unaligned pointer casts and returns
/// `(total_channel_count, selected_package_channel_indices)`.
fn parse_emi_v2_pkg_channels(meta: &[u8]) -> Option<(usize, Vec<usize>)> {
    if meta.len() < 68 {
        return None;
    }
    let oem = decode_utf16_z(&meta[0..32]);
    let model = decode_utf16_z(&meta[32..64]);
    let channel_count = u16::from_le_bytes([meta[66], meta[67]]) as usize;
    if channel_count == 0 || channel_count > 256 {
        return None;
    }
    let mut selected = Vec::new();
    let mut off = 68usize;
    for idx in 0..channel_count {
        let header_end = off.checked_add(6)?;
        if header_end > meta.len() {
            return None;
        }
        let unit = u32::from_le_bytes(meta[off..off + 4].try_into().ok()?);
        let name_bytes = u16::from_le_bytes([meta[off + 4], meta[off + 5]]) as usize;
        if !name_bytes.is_multiple_of(2) {
            return None;
        }
        let entry_end = header_end.checked_add(name_bytes)?;
        if entry_end > meta.len() {
            return None;
        }
        let name = decode_utf16_z(&meta[header_end..entry_end]);
        if unit == EMI_UNIT_PICOWATT_HOURS && is_cpu_package_channel(&oem, &model, &name) {
            selected.push(idx);
        }
        off = entry_end;
    }
    (!selected.is_empty()).then_some((channel_count, selected))
}

fn parse_emi_v1_pkg_channel(meta: &[u8]) -> bool {
    if meta.len() < 72 {
        return false;
    }
    let unit = u32::from_le_bytes(meta[0..4].try_into().unwrap_or([0; 4]));
    if unit != EMI_UNIT_PICOWATT_HOURS {
        return false;
    }
    let oem = decode_utf16_z(&meta[4..36]);
    let model = decode_utf16_z(&meta[36..68]);
    let name_bytes = u16::from_le_bytes([meta[70], meta[71]]) as usize;
    if !name_bytes.is_multiple_of(2) {
        return false;
    }
    let Some(end) = 72usize.checked_add(name_bytes) else {
        return false;
    };
    if end > meta.len() {
        return false;
    }
    let hw_name = decode_utf16_z(&meta[72..end]);
    is_cpu_package_channel(&oem, &model, &hw_name)
}

fn compute_emi_interval(prev: (u64, u64), cur: (u64, u64)) -> EmiStep {
    if cur.1 <= prev.1 {
        return EmiStep::Reset;
    }
    let dt_ticks = cur.1 - prev.1;
    if dt_ticks < EMI_MIN_TICKS {
        return EmiStep::TooShort;
    }
    if cur.0 < prev.0 || dt_ticks > EMI_MAX_TICKS {
        return EmiStep::Reset;
    }
    let de_pwh = cur.0 - prev.0;
    let watts = (de_pwh as f64 * 0.036) / (dt_ticks as f64);
    if !watts.is_finite() || !(0.0..=MAX_WATTS).contains(&watts) {
        return EmiStep::Reset;
    }
    let wh = de_pwh as f64 * 1e-12;
    let dt_ms = (dt_ticks / 10_000).max(1);
    EmiStep::Valid { watts, wh, dt_ms }
}

fn ioctl_read(handle: HANDLE, code: u32, out: &mut [u8]) -> Option<usize> {
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            code,
            null(),
            0,
            out.as_mut_ptr().cast(),
            out.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    (ok != 0).then_some(returned as usize)
}

struct EmiDevice {
    handle: Handle,
    channel_count: usize,
    channels: Vec<usize>,
    prev: Vec<Option<(u64, u64)>>,
}

impl EmiDevice {
    fn open(path: &[u16]) -> Option<Self> {
        let raw = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE || raw.is_null() {
            return None;
        }
        let handle = Handle(raw);
        let mut ver_buf = [0u8; 2];
        if ioctl_read(handle.0, IOCTL_EMI_GET_VERSION, &mut ver_buf)? < 2 {
            return None;
        }
        let version = u16::from_le_bytes(ver_buf);
        let mut size_buf = [0u8; 4];
        if ioctl_read(handle.0, IOCTL_EMI_GET_METADATA_SIZE, &mut size_buf)? < 4 {
            return None;
        }
        let meta_size = u32::from_le_bytes(size_buf) as usize;
        if meta_size == 0 || meta_size > 65_536 {
            return None;
        }
        let mut meta = vec![0u8; meta_size];
        let got = ioctl_read(handle.0, IOCTL_EMI_GET_METADATA, &mut meta)?;
        if got < meta_size {
            meta.truncate(got);
        }
        let (channel_count, channels) = match version {
            EMI_VERSION_V2 => parse_emi_v2_pkg_channels(&meta)?,
            EMI_VERSION_V1 if parse_emi_v1_pkg_channel(&meta) => (1, vec![0]),
            _ => return None,
        };
        let prev = vec![None; channels.len()];
        let mut dev = Self {
            handle,
            channel_count,
            channels,
            prev,
        };
        // Prime initial baseline so the first runtime tick (>= 850ms later) has an energy delta.
        let _ = dev.sample();
        Some(dev)
    }

    fn sample(&mut self) -> Option<(f64, f64, u64)> {
        let mut buf = vec![0u8; self.channel_count.checked_mul(16)?];
        let got = ioctl_read(self.handle.0, IOCTL_EMI_GET_MEASUREMENT, &mut buf)?;
        if got < buf.len() {
            return None;
        }
        let mut sum_w = 0.0;
        let mut sum_wh = 0.0;
        let mut max_dt_ms = 0u64;
        let mut valid_count = 0usize;

        for (slot, &ch_idx) in self.channels.iter().enumerate() {
            let off = ch_idx * 16;
            let energy = u64::from_le_bytes(buf[off..off + 8].try_into().ok()?);
            let time = u64::from_le_bytes(buf[off + 8..off + 16].try_into().ok()?);
            let cur = (energy, time);
            match self.prev[slot] {
                None => self.prev[slot] = Some(cur),
                Some(prev) => match compute_emi_interval(prev, cur) {
                    EmiStep::TooShort => {}
                    EmiStep::Reset => self.prev[slot] = Some(cur),
                    EmiStep::Valid { watts, wh, dt_ms } => {
                        self.prev[slot] = Some(cur);
                        sum_w += watts;
                        sum_wh += wh;
                        max_dt_ms = max_dt_ms.max(dt_ms);
                        valid_count += 1;
                    }
                },
            }
        }
        (valid_count > 0 && max_dt_ms > 0).then_some((sum_w, sum_wh, max_dt_ms))
    }
}

struct EmiCpuSensor {
    devices: Vec<EmiDevice>,
}

impl EmiCpuSensor {
    fn new() -> Option<Self> {
        let dll = unsafe {
            LoadLibraryExW(
                wide("cfgmgr32.dll").as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if dll.is_null() {
            return None;
        }
        let _guard = LibraryGuard(dll);
        let get_size: CmGetSizeFn = unsafe {
            let p = GetProcAddress(dll, c"CM_Get_Device_Interface_List_SizeW".as_ptr().cast())?;
            std::mem::transmute::<unsafe extern "system" fn() -> isize, CmGetSizeFn>(p)
        };
        let get_list: CmGetListFn = unsafe {
            let p = GetProcAddress(dll, c"CM_Get_Device_Interface_ListW".as_ptr().cast())?;
            std::mem::transmute::<unsafe extern "system" fn() -> isize, CmGetListFn>(p)
        };

        let mut len = 0u32;
        let rc = unsafe {
            get_size(
                &mut len,
                &GUID_DEVICE_ENERGY_METER,
                null(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if rc != 0 || len <= 1 || len > 1024 * 64 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let rc = unsafe {
            get_list(
                &GUID_DEVICE_ENERGY_METER,
                null(),
                buf.as_mut_ptr(),
                len,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if rc != 0 {
            return None;
        }
        let mut devices = Vec::new();
        for slice in buf.split(|&c| c == 0) {
            if slice.is_empty() {
                continue;
            }
            let mut z = Vec::with_capacity(slice.len() + 1);
            z.extend_from_slice(slice);
            z.push(0);
            if let Some(dev) = EmiDevice::open(&z) {
                devices.push(dev);
            }
        }
        (!devices.is_empty()).then_some(Self { devices })
    }

    fn sample(&mut self) -> Option<(f64, f64, u64)> {
        let mut sum_w = 0.0;
        let mut sum_wh = 0.0;
        let mut max_dt_ms = 0u64;
        let mut valid = 0usize;
        for dev in &mut self.devices {
            if let Some((w, wh, dt_ms)) = dev.sample() {
                sum_w += w;
                sum_wh += wh;
                max_dt_ms = max_dt_ms.max(dt_ms);
                valid += 1;
            }
        }
        (valid > 0 && max_dt_ms > 0).then_some((sum_w, sum_wh, max_dt_ms))
    }
}

type NvmlInitFn = unsafe extern "C" fn() -> i32;
type NvmlShutdownFn = unsafe extern "C" fn() -> i32;
type NvmlGetCountFn = unsafe extern "C" fn(*mut u32) -> i32;
type NvmlGetHandleFn = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type NvmlGetPowerFn = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type NvmlGetNameFn = unsafe extern "C" fn(*mut c_void, *mut u8, u32) -> i32;

struct NvmlGpuSensor {
    module: HMODULE,
    shutdown: NvmlShutdownFn,
    get_power: NvmlGetPowerFn,
    handles: Vec<*mut c_void>,
    name: Option<String>,
}

impl NvmlGpuSensor {
    fn load_module() -> Option<HMODULE> {
        let sys = unsafe {
            LoadLibraryExW(
                wide("nvml.dll").as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if !sys.is_null() {
            return Some(sys);
        }
        let pf = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles"))?;
        let path: PathBuf = PathBuf::from(pf)
            .join("NVIDIA Corporation")
            .join("NVSMI")
            .join("nvml.dll");
        if !path.is_file() {
            return None;
        }
        let alt = unsafe {
            LoadLibraryExW(
                wide(path).as_ptr(),
                null_mut(),
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        };
        (!alt.is_null()).then_some(alt)
    }

    fn new() -> Option<Self> {
        let module = Self::load_module()?;
        let guard = LibraryGuard(module);
        unsafe {
            let init_ptr = GetProcAddress(module, c"nvmlInit_v2".as_ptr().cast())
                .or_else(|| GetProcAddress(module, c"nvmlInit".as_ptr().cast()))?;
            let shutdown_ptr = GetProcAddress(module, c"nvmlShutdown".as_ptr().cast())?;
            let count_ptr = GetProcAddress(module, c"nvmlDeviceGetCount_v2".as_ptr().cast())
                .or_else(|| GetProcAddress(module, c"nvmlDeviceGetCount".as_ptr().cast()))?;
            let handle_ptr =
                GetProcAddress(module, c"nvmlDeviceGetHandleByIndex_v2".as_ptr().cast()).or_else(
                    || GetProcAddress(module, c"nvmlDeviceGetHandleByIndex".as_ptr().cast()),
                )?;
            let power_ptr = GetProcAddress(module, c"nvmlDeviceGetPowerUsage".as_ptr().cast())?;
            let name_ptr = GetProcAddress(module, c"nvmlDeviceGetName".as_ptr().cast());

            let init =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, NvmlInitFn>(init_ptr);
            let shutdown = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                NvmlShutdownFn,
            >(shutdown_ptr);
            let get_count = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                NvmlGetCountFn,
            >(count_ptr);
            let get_handle = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                NvmlGetHandleFn,
            >(handle_ptr);
            let get_power = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                NvmlGetPowerFn,
            >(power_ptr);
            let get_name = name_ptr.map(|p| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, NvmlGetNameFn>(p)
            });

            if init() != 0 {
                return None;
            }
            let mut count = 0u32;
            if get_count(&mut count) != 0 || count == 0 {
                let _ = shutdown();
                return None;
            }
            let mut handles = Vec::new();
            for i in 0..count.min(16) {
                let mut dev = null_mut();
                if get_handle(i, &mut dev) == 0 && !dev.is_null() {
                    handles.push(dev);
                }
            }
            if handles.is_empty() {
                let _ = shutdown();
                return None;
            }
            let first_name = get_name.and_then(|f| {
                let mut buf = [0u8; 96];
                if f(handles[0], buf.as_mut_ptr(), buf.len() as u32) == 0 {
                    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                    let s = String::from_utf8_lossy(&buf[..end]).trim().to_owned();
                    (!s.is_empty()).then_some(s)
                } else {
                    None
                }
            });
            let name = first_name.map(|n| {
                if handles.len() > 1 {
                    format!("{n} 等 {} 张", handles.len())
                } else {
                    n
                }
            });
            // Ownership of module transferred to Self; prevent LibraryGuard from freeing it.
            std::mem::forget(guard);
            Some(Self {
                module,
                shutdown,
                get_power,
                handles,
                name,
            })
        }
    }

    fn sample(&self) -> Option<f64> {
        let mut sum_w = 0.0;
        let mut ok = 0usize;
        for &dev in &self.handles {
            let mut mw = 0u32;
            if unsafe { (self.get_power)(dev, &mut mw) } == 0 {
                let w = mw as f64 / 1000.0;
                if w.is_finite() && (0.0..=MAX_WATTS).contains(&w) {
                    sum_w += w;
                    ok += 1;
                }
            }
        }
        (ok > 0).then_some(sum_w)
    }
}

impl Drop for NvmlGpuSensor {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.shutdown)();
            FreeLibrary(self.module);
        }
    }
}

// SAFETY: NVML device handles and HMODULE are owned exclusively by Telemetry on the runtime core thread.
unsafe impl Send for NvmlGpuSensor {}

#[derive(Debug, Default)]
struct LivePower {
    has_cpu: bool,
    has_gpu: bool,
    cpu_w: Option<f64>,
    gpu_w: Option<f64>,
    prev_gpu_w: Option<f64>,
    recent_w: VecDeque<f64>,
}

impl LivePower {
    fn new(has_cpu: bool, has_gpu: bool) -> Self {
        Self {
            has_cpu,
            has_gpu,
            ..Default::default()
        }
    }

    fn reset(&mut self) {
        let (has_cpu, has_gpu) = (self.has_cpu, self.has_gpu);
        *self = Self::new(has_cpu, has_gpu);
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        today: &str,
        level: Level,
        mode: Mode,
        cpu: Option<(f64, f64, u64)>,
        gpu_w: Option<f64>,
        gpu_dt_ms: Option<u64>,
        stats: &mut StatsLedger,
    ) {
        let prev_gpu_w = self.prev_gpu_w;

        if let Some((w, _, _)) = cpu {
            self.cpu_w = Some(w);
        } else if self.has_cpu {
            self.cpu_w = None;
        }

        if let Some(w) = gpu_w {
            self.gpu_w = Some(w);
            self.prev_gpu_w = Some(w);
        } else {
            self.gpu_w = None;
            self.prev_gpu_w = None;
        }

        // Avoid pushing an incomplete GPU-only point on the very first pre-baseline sample when CPU EMI exists.
        let waiting_first_cpu = self.has_cpu && cpu.is_none() && gpu_dt_ms.is_none();
        let total_w = if !waiting_first_cpu {
            self.total_w()
        } else {
            None
        };
        if let Some(w) = total_w {
            if self.recent_w.len() >= MAX_RECENT_SAMPLES {
                self.recent_w.pop_front();
            }
            self.recent_w.push_back(round1(w));
        }

        stats.record_power(
            today, level, mode, cpu, gpu_w, prev_gpu_w, gpu_dt_ms, total_w,
        );
    }

    fn total_w(&self) -> Option<f64> {
        combine_opt_sum(self.cpu_w, self.gpu_w)
    }

    fn snapshot(
        &self,
        stats: &StatsLedger,
        today: &str,
        cpu_source: Option<&'static str>,
        gpu_source: Option<&'static str>,
        gpu_name: Option<&str>,
    ) -> Value {
        let agg_today = stats.aggregate(today, 1);
        let agg_7d = stats.aggregate(today, 7);
        let agg_30d = stats.aggregate(today, 30);
        let today_json = agg_today.to_json();
        let json_7d = agg_7d.to_json();
        let json_30d = agg_30d.to_json();
        json!({
            "available": self.has_cpu || self.has_gpu,
            "retention_days": STATS_RETENTION_DAYS,
            "cpu_w": self.cpu_w.map(round1),
            "gpu_w": self.gpu_w.map(round1),
            "total_w": self.total_w().map(round1),
            "cpu_avg_w": today_json["cpu_avg_w"],
            "gpu_avg_w": today_json["gpu_avg_w"],
            "avg_w": today_json["avg_w"],
            "cpu_peak_w": today_json["cpu_peak_w"],
            "gpu_peak_w": today_json["gpu_peak_w"],
            "peak_w": today_json["peak_w"],
            "cpu_wh": today_json["cpu_wh"],
            "gpu_wh": today_json["gpu_wh"],
            "total_wh": today_json["total_wh"],
            "sample_seconds": today_json["sample_seconds"],
            "cpu_source": cpu_source,
            "gpu_source": gpu_source,
            "gpu_name": gpu_name,
            "by_level": today_json["by_level"],
            "by_mode": today_json["by_mode"],
            "recent_w": self.recent_w,
            "ranges": {
                "today": today_json,
                "7d": json_7d,
                "30d": json_30d,
            },
        })
    }
}

pub struct Telemetry {
    cpu: Option<EmiCpuSensor>,
    gpu: Option<NvmlGpuSensor>,
    cpu_source: Option<&'static str>,
    gpu_source: Option<&'static str>,
    gpu_name: Option<String>,
    last_sample: Option<Instant>,
    live: LivePower,
}

impl Telemetry {
    pub fn new() -> Self {
        let cpu = EmiCpuSensor::new();
        let gpu = NvmlGpuSensor::new();
        let cpu_source = cpu.as_ref().map(|_| "Windows EMI");
        let gpu_source = gpu.as_ref().map(|_| "NVIDIA NVML");
        let gpu_name = gpu.as_ref().and_then(|g| g.name.clone());
        let live = LivePower::new(cpu.is_some(), gpu.is_some());
        Self {
            cpu,
            gpu,
            cpu_source,
            gpu_source,
            gpu_name,
            last_sample: None,
            live,
        }
    }

    pub fn sample(
        &mut self,
        now: Instant,
        today: &str,
        level: Level,
        mode: Mode,
        stats: &mut StatsLedger,
    ) {
        if self.cpu.is_none() && self.gpu.is_none() {
            return;
        }
        let wall_dt = match self.last_sample {
            Some(prev) => {
                let dt = now.saturating_duration_since(prev);
                if dt < MIN_SAMPLE_GAP {
                    return;
                }
                (dt <= MAX_GPU_GAP).then(|| (dt.as_millis() as u64).max(1))
            }
            None => None,
        };
        self.last_sample = Some(now);
        let cpu_sample = self.cpu.as_mut().and_then(EmiCpuSensor::sample);
        let gpu_sample = self.gpu.as_ref().and_then(NvmlGpuSensor::sample);
        self.live
            .record(today, level, mode, cpu_sample, gpu_sample, wall_dt, stats);
    }

    pub fn reset(&mut self, stats: &mut StatsLedger) {
        self.live.reset();
        stats.reset();
        if let Some(cpu) = &mut self.cpu {
            // Drain pending counter delta into baseline so reset starts cleanly from now.
            let _ = cpu.sample();
        }
        self.last_sample = None;
    }

    pub fn snapshot(&self, stats: &StatsLedger, today: &str) -> Value {
        self.live.snapshot(
            stats,
            today,
            self.cpu_source,
            self.gpu_source,
            self.gpu_name.as_deref(),
        )
    }

    pub fn brief_json(&self) -> Option<Value> {
        let total = self.live.total_w()?;
        Some(json!({
            "cpu_w": self.live.cpu_w.map(round1),
            "gpu_w": self.live.gpu_w.map(round1),
            "total_w": round1(total),
        }))
    }

    pub fn summary_text(&self) -> Option<String> {
        match (self.live.cpu_w, self.live.gpu_w) {
            (Some(c), Some(g)) => Some(format!("{:.1}W (CPU {c:.1}W / GPU {g:.1}W)", c + g)),
            (Some(c), None) => Some(format!("CPU {c:.1}W")),
            (None, Some(g)) => Some(format!("GPU {g:.1}W")),
            (None, None) => None,
        }
    }

    pub fn tray_line(&self) -> Option<String> {
        match (self.live.cpu_w, self.live.gpu_w) {
            (Some(c), Some(g)) => Some(format!("功耗 {:.0}W (CPU {c:.0}W · GPU {g:.0}W)", c + g)),
            (Some(c), None) => Some(format!("CPU 功耗 {c:.0}W")),
            (None, Some(g)) => Some(format!("GPU 功耗 {g:.0}W")),
            (None, None) => None,
        }
    }

    pub fn eco_avg_w(&self, stats: &StatsLedger, today: &str) -> Option<f64> {
        stats.aggregate(today, 1).by_level[Level::Eco as usize].avg_w()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_utf16_fixed(s: &str, bytes: usize) -> Vec<u8> {
        let mut out = vec![0u8; bytes];
        for (idx, unit) in s.encode_utf16().take(bytes / 2).enumerate() {
            out[idx * 2..idx * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
        out
    }

    fn build_emi_v2(oem: &str, model: &str, channels: &[(u32, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&encode_utf16_fixed(oem, 32));
        out.extend_from_slice(&encode_utf16_fixed(model, 32));
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(channels.len() as u16).to_le_bytes());
        for &(unit, name) in channels {
            let mut utf16: Vec<u16> = name.encode_utf16().collect();
            utf16.push(0);
            let name_bytes = (utf16.len() * 2) as u16;
            out.extend_from_slice(&unit.to_le_bytes());
            out.extend_from_slice(&name_bytes.to_le_bytes());
            for u in utf16 {
                out.extend_from_slice(&u.to_le_bytes());
            }
        }
        out
    }

    #[test]
    fn emi_v2_metadata_parsing_and_channel_selection() {
        let intel = build_emi_v2(
            "Microsoft",
            "PPM",
            &[
                (0, "RAPL_Package0_PKG"),
                (0, "RAPL_Package0_DRAM"),
                (0, "RAPL_Package0_PP0"),
                (0, "RAPL_Package0_PP1"),
                (0, "RAPL_Package0_PSYS"),
                (0, "RAPL_Package1_PKG"),
                (1, "RAPL_Package2_PKG"),
            ],
        );
        assert_eq!(parse_emi_v2_pkg_channels(&intel), Some((7, vec![0, 5])));

        let amd = build_emi_v2(
            "Microsoft",
            "PPM",
            &[(0, "AMD_Package0"), (0, "AMD_Core0"), (0, "GPU_PKG")],
        );
        assert_eq!(parse_emi_v2_pkg_channels(&amd), Some((3, vec![0])));

        let non_cpu = build_emi_v2("Vendor", "Battery", &[(0, "Battery0")]);
        assert_eq!(parse_emi_v2_pkg_channels(&non_cpu), None);

        assert!(parse_emi_v2_pkg_channels(&[]).is_none());
        assert!(parse_emi_v2_pkg_channels(&intel[..67]).is_none());
        assert!(parse_emi_v2_pkg_channels(&intel[..intel.len() - 3]).is_none());
    }

    #[test]
    fn emi_energy_to_watts_and_anomaly_guards() {
        // 1 second (10_000_000 ticks) at 36.0 W => 0.01 Wh = 10_000_000_000 pWh
        let step = compute_emi_interval((1_000, 5_000_000), (10_000_001_000, 15_000_000));
        match step {
            EmiStep::Valid { watts, wh, dt_ms } => {
                assert!((watts - 36.0).abs() < 1e-6);
                assert!((wh - 0.01).abs() < 1e-12);
                assert_eq!(dt_ms, 1000);
            }
            other => panic!("unexpected step: {other:?}"),
        }

        // Too short (< 100 ms): preserves baseline
        assert_eq!(
            compute_emi_interval((100, 1_000_000), (500_000, 1_500_000)),
            EmiStep::TooShort
        );

        // Counter wrap / reset
        assert_eq!(
            compute_emi_interval((500, 1_000_000), (400, 11_000_000)),
            EmiStep::Reset
        );

        // Time gap > 60s (sleep)
        assert_eq!(
            compute_emi_interval((500, 1_000_000), (1_000_500, 602_000_000)),
            EmiStep::Reset
        );

        // Unphysical spike (> 2000W)
        assert_eq!(
            compute_emi_interval((0, 0), (1_000_000_000_000, 10_000_000)),
            EmiStep::Reset
        );
    }

    #[test]
    fn ledger_time_weighted_accounting_buckets_and_reset() {
        let mut live = LivePower::new(true, true);
        let mut stats = StatsLedger::default();
        let today = "2026-12-19";
        let yesterday = "2026-12-18";

        // Seed previous day data to verify multi-range snapshot separation.
        stats.record_power(
            yesterday,
            Level::Eco,
            Mode::Away,
            Some((20.0, 20.0 * 5.0 / 3600.0, 5000)),
            Some(10.0),
            Some(10.0),
            Some(5000),
            Some(30.0),
        );

        // Initial pre-baseline warm-up sample (GPU only, no dt)
        live.record(
            today,
            Level::Original,
            Mode::Daily,
            None,
            Some(20.0),
            None,
            &mut stats,
        );
        assert!(live.recent_w.is_empty());
        assert_eq!(live.gpu_w, Some(20.0));

        // 1s in Daily + Original: CPU 36W (0.01 Wh), GPU 20->20W
        live.record(
            today,
            Level::Original,
            Mode::Daily,
            Some((36.0, 0.01, 1000)),
            Some(20.0),
            Some(1000),
            &mut stats,
        );
        // 6s in Away + Eco: CPU 15W, GPU 10W (trapezoid 20->10 = 15W over 6s)
        live.record(
            today,
            Level::Eco,
            Mode::Away,
            Some((15.0, 15.0 * 6.0 / 3600.0, 6000)),
            Some(10.0),
            Some(6000),
            &mut stats,
        );
        // 10s in Game + Burst: CPU 60W, GPU 100W (trapezoid 10->100 = 55W over 10s)
        live.record(
            today,
            Level::Burst,
            Mode::Game,
            Some((60.0, 60.0 * 10.0 / 3600.0, 10000)),
            Some(100.0),
            Some(10000),
            &mut stats,
        );

        let snap = live.snapshot(
            &stats,
            today,
            Some("Windows EMI"),
            Some("NVIDIA NVML"),
            Some("RTX Test"),
        );
        assert_eq!(snap["available"], true);
        assert_eq!(snap["retention_days"], STATS_RETENTION_DAYS);
        assert_eq!(snap["sample_seconds"], 17);
        assert_eq!(snap["cpu_w"], 60.0);
        assert_eq!(snap["gpu_w"], 100.0);
        assert_eq!(snap["total_w"], 160.0);
        assert_eq!(snap["peak_w"], 160.0);
        assert_eq!(snap["by_level"]["eco"]["seconds"], 6);
        assert_eq!(snap["by_level"]["eco"]["cpu_avg_w"], 15.0);
        assert_eq!(snap["by_level"]["eco"]["gpu_avg_w"], 15.0);
        assert_eq!(snap["by_level"]["eco"]["avg_w"], 30.0);
        assert_eq!(snap["by_mode"]["game"]["seconds"], 10);
        assert_eq!(snap["recent_w"].as_array().unwrap().len(), 3);
        assert_eq!(snap["ranges"]["today"]["sample_seconds"], 17);
        assert_eq!(snap["ranges"]["today"]["days"], 1);
        assert_eq!(snap["ranges"]["7d"]["sample_seconds"], 22);
        assert_eq!(snap["ranges"]["7d"]["days"], 2);
        assert_eq!(snap["ranges"]["30d"]["sample_seconds"], 22);

        // Exceed 16 samples and verify rolling cap
        for _ in 0..20 {
            live.record(
                today,
                Level::Eco,
                Mode::Away,
                Some((10.0, 10.0 / 3600.0, 1000)),
                Some(10.0),
                Some(1000),
                &mut stats,
            );
        }
        assert_eq!(live.recent_w.len(), MAX_RECENT_SAMPLES);

        live.reset();
        stats.reset();
        let after = live.snapshot(
            &stats,
            today,
            Some("Windows EMI"),
            Some("NVIDIA NVML"),
            Some("RTX Test"),
        );
        assert_eq!(after["sample_seconds"], 0);
        assert_eq!(after["total_wh"], 0.0);
        assert_eq!(after["ranges"]["30d"]["sample_seconds"], 0);
        assert_eq!(after["recent_w"], json!([]));
        assert!(after["total_w"].is_null());

        // CPU-only & GPU-only modes
        let mut cpu_only = LivePower::new(true, false);
        let mut cpu_stats = StatsLedger::default();
        cpu_only.record(
            today,
            Level::Original,
            Mode::Daily,
            Some((25.5, 25.5 / 3600.0, 1000)),
            None,
            Some(1000),
            &mut cpu_stats,
        );
        let c = cpu_only.snapshot(&cpu_stats, today, Some("Windows EMI"), None, None);
        assert_eq!(c["total_w"], 25.5);
        assert!(c["gpu_w"].is_null());

        let mut gpu_only = LivePower::new(false, true);
        let mut gpu_stats = StatsLedger::default();
        gpu_only.record(
            today,
            Level::Original,
            Mode::Daily,
            None,
            Some(18.0),
            None,
            &mut gpu_stats,
        );
        gpu_only.record(
            today,
            Level::Original,
            Mode::Daily,
            None,
            Some(18.0),
            Some(1000),
            &mut gpu_stats,
        );
        let g = gpu_only.snapshot(&gpu_stats, today, None, Some("NVIDIA NVML"), Some("RTX"));
        assert_eq!(g["total_w"], 18.0);
        assert!(g["cpu_w"].is_null());
    }

    #[test]
    fn live_telemetry_smoke() {
        let mut t = Telemetry::new();
        let mut stats = StatsLedger::default();
        let today = crate::system::local_date();
        let start = Instant::now();
        t.sample(start, &today, Level::Original, Mode::Daily, &mut stats);
        std::thread::sleep(Duration::from_millis(900));
        t.sample(
            Instant::now(),
            &today,
            Level::Original,
            Mode::Daily,
            &mut stats,
        );
        let snap = t.snapshot(&stats, &today);
        assert!(snap["available"].is_boolean());
        if snap["available"] == true {
            if let Some(cpu) = snap["cpu_w"].as_f64() {
                assert!((0.0..=MAX_WATTS).contains(&cpu), "cpu_w={cpu}");
            }
            if let Some(gpu) = snap["gpu_w"].as_f64() {
                assert!((0.0..=MAX_WATTS).contains(&gpu), "gpu_w={gpu}");
            }
            assert!(snap["total_w"].as_f64().is_some());
        }
    }
}
