//! One system sampler with an explicit owner and read-only output handles.
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use xrtranslate_client_core::text_output::TextOutputHandle;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MetricsDemand {
    pub time: bool,
    pub cpu: bool,
    pub gpu: bool,
}

impl MetricsDemand {
    pub(crate) const ALL: Self = Self {
        time: true,
        cpu: true,
        gpu: true,
    };

    pub(crate) const fn is_empty(self) -> bool {
        !self.time && !self.cpu && !self.gpu
    }

    pub(crate) const fn union(self, other: Self) -> Self {
        Self {
            time: self.time || other.time,
            cpu: self.cpu || other.cpu,
            gpu: self.gpu || other.gpu,
        }
    }
}

enum MonitorControl {
    SetDemand(MetricsDemand),
    Stop,
}

pub(crate) struct SystemMonitor {
    handle: TextOutputHandle,
    demand: MetricsDemand,
    control: mpsc::Sender<MonitorControl>,
    worker: Option<JoinHandle<()>>,
}

impl SystemMonitor {
    pub(crate) fn new() -> Self {
        let handle = TextOutputHandle::default();
        let metrics = handle.clone();
        let (control, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("text-output-metrics".into())
            .spawn(move || {
                let mut demand = MetricsDemand::default();
                let mut cpu_name: Option<String> = None;
                let mut gpu_name: Option<String> = None;
                let mut cpu_sampler: Option<CpuUsageSampler> = None;
                let mut gpu_sampler: Option<Option<GpuUsageSampler>> = None;

                loop {
                    if demand.is_empty() {
                        // Drop active PDH handles while no consumer requests GPU metrics.
                        gpu_sampler = None;
                        cpu_sampler = None;
                        match rx.recv() {
                            Ok(MonitorControl::SetDemand(next)) => {
                                demand = next;
                                while let Ok(queued) = rx.try_recv() {
                                    match queued {
                                        MonitorControl::SetDemand(later) => demand = later,
                                        MonitorControl::Stop => return,
                                    }
                                }
                                continue;
                            }
                            Ok(MonitorControl::Stop) | Err(_) => break,
                        }
                    }

                    let mut value = metrics.snapshot();
                    if demand.time {
                        value.time_str = get_formatted_time();
                    }
                    if demand.cpu {
                        let resolved_name = cpu_name.get_or_insert_with(detect_cpu_name);
                        value.cpu_name.clone_from(resolved_name);
                        let sampler = cpu_sampler.get_or_insert_with(CpuUsageSampler::new);
                        if let Some(usage) = sampler.sample() {
                            value.cpu_usage = usage;
                        }
                    }
                    if demand.gpu {
                        let resolved_name = gpu_name.get_or_insert_with(detect_gpu_name);
                        value.gpu_name.clone_from(resolved_name);
                        let sampler = gpu_sampler.get_or_insert_with(GpuUsageSampler::new);
                        if let Some(usage) = sampler.as_mut().and_then(GpuUsageSampler::sample) {
                            value.gpu_usage = usage;
                        }
                    } else {
                        gpu_sampler = None;
                    }
                    metrics.update(value);

                    match rx.recv_timeout(Duration::from_secs(1)) {
                        Ok(MonitorControl::SetDemand(next)) => {
                            demand = next;
                            while let Ok(queued) = rx.try_recv() {
                                match queued {
                                    MonitorControl::SetDemand(later) => demand = later,
                                    MonitorControl::Stop => return,
                                }
                            }
                        }
                        Ok(MonitorControl::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            })
            .map_err(|error| log::warn!("Cannot start text-output sampler: {error}"))
            .ok();
        Self {
            handle,
            demand: MetricsDemand::default(),
            control,
            worker,
        }
    }

    pub(crate) fn set_demand(&mut self, demand: MetricsDemand) {
        if self.demand != demand {
            self.demand = demand;
            let _ = self.control.send(MonitorControl::SetDemand(demand));
        }
    }

    pub(crate) fn handle(&self) -> TextOutputHandle {
        self.handle.clone()
    }

    pub(crate) fn shutdown(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = self.control.send(MonitorControl::Stop);
            let _ = worker.join();
        }
    }
}

impl Drop for SystemMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
fn get_formatted_time() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;

    let mut local = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    unsafe { GetLocalTime(&mut local) };
    format!(
        "{:02}:{:02}:{:02}",
        local.wHour, local.wMinute, local.wSecond
    )
}

#[cfg(unix)]
fn get_formatted_time() -> String {
    let timestamp = unsafe { libc::time(std::ptr::null_mut()) };
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::localtime_r(&timestamp, local.as_mut_ptr()) }.is_null() {
        return String::new();
    }
    let local = unsafe { local.assume_init() };
    format!(
        "{:02}:{:02}:{:02}",
        local.tm_hour, local.tm_min, local.tm_sec
    )
}

#[cfg(not(any(windows, unix)))]
fn get_formatted_time() -> String {
    String::new()
}

#[cfg(target_os = "windows")]
type SystemTimes = (u64, u64, u64);

struct CpuUsageSampler {
    #[cfg(target_os = "windows")]
    previous: Option<SystemTimes>,
}

impl CpuUsageSampler {
    fn new() -> Self {
        Self {
            #[cfg(target_os = "windows")]
            previous: read_system_times(),
        }
    }

    fn sample(&mut self) -> Option<u32> {
        #[cfg(target_os = "windows")]
        {
            let current = read_system_times()?;
            let previous = self.previous.replace(current)?;
            let idle = current.0.saturating_sub(previous.0);
            let kernel = current.1.saturating_sub(previous.1);
            let user = current.2.saturating_sub(previous.2);
            let total = kernel.saturating_add(user);
            if total == 0 {
                return None;
            }
            let busy = total.saturating_sub(idle);
            return Some(((busy as f64 * 100.0 / total as f64).round() as u32).min(100));
        }
        #[cfg(not(target_os = "windows"))]
        None
    }
}

#[cfg(target_os = "windows")]
fn read_system_times() -> Option<SystemTimes> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    fn as_u64(value: FILETIME) -> u64 {
        ((value.dwHighDateTime as u64) << 32) | value.dwLowDateTime as u64
    }

    unsafe {
        let mut idle = std::mem::zeroed();
        let mut kernel = std::mem::zeroed();
        let mut user = std::mem::zeroed();
        (GetSystemTimes(&mut idle, &mut kernel, &mut user) != 0)
            .then(|| (as_u64(idle), as_u64(kernel), as_u64(user)))
    }
}

#[cfg(target_os = "windows")]
struct GpuUsageSampler {
    query: windows_sys::Win32::System::Performance::PDH_HQUERY,
    counter: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
}

#[cfg(target_os = "windows")]
impl GpuUsageSampler {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Performance::{
            PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
            PdhOpenQueryW,
        };

        unsafe {
            let mut query: PDH_HQUERY = std::ptr::null_mut();
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                return None;
            }
            let path = "\\GPU Engine(*)\\Utilization Percentage\0"
                .encode_utf16()
                .collect::<Vec<_>>();
            let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
            if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0 {
                PdhCloseQuery(query);
                return None;
            }
            if PdhCollectQueryData(query) != 0 {
                PdhCloseQuery(query);
                return None;
            }
            Some(Self { query, counter })
        }
    }

    fn sample(&mut self) -> Option<u32> {
        use std::collections::HashMap;
        use windows_sys::Win32::System::Performance::{
            PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W,
            PDH_FMT_DOUBLE, PDH_MORE_DATA, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
        };

        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let mut byte_count = 0;
            let mut item_count = 0;
            let status = PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut byte_count,
                &mut item_count,
                std::ptr::null_mut(),
            );
            if status != PDH_MORE_DATA || byte_count == 0 || item_count == 0 {
                return None;
            }

            let word_size = std::mem::size_of::<usize>();
            let mut buffer = vec![0usize; (byte_count as usize).div_ceil(word_size)];
            let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            if PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut byte_count,
                &mut item_count,
                items,
            ) != 0
            {
                return None;
            }

            let mut engines = HashMap::<String, f64>::new();
            for item in std::slice::from_raw_parts(items, item_count as usize) {
                if !matches!(
                    item.FmtValue.CStatus,
                    PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                ) {
                    continue;
                }
                let name = wide_ptr_to_string(item.szName);
                let Some(engine) = gpu_engine_key(&name) else {
                    continue;
                };
                let usage = item.FmtValue.Anonymous.doubleValue;
                if usage.is_finite() && usage >= 0.0 {
                    *engines.entry(engine).or_default() += usage;
                }
            }
            let usage = engines.values().copied().fold(0.0_f64, f64::max);
            Some(usage.round().clamp(0.0, 100.0) as u32)
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for GpuUsageSampler {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Performance::PdhCloseQuery(self.query);
        }
    }
}

#[cfg(target_os = "windows")]
unsafe fn wide_ptr_to_string(value: *const u16) -> String {
    if value.is_null() {
        return String::new();
    }
    let mut length = 0;
    unsafe {
        while *value.add(length) != 0 {
            length += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(value, length))
    }
}

#[cfg(target_os = "windows")]
fn gpu_engine_key(instance: &str) -> Option<String> {
    let lower = instance.to_ascii_lowercase();
    let luid = lower.find("luid_")?;
    let engine = lower.find("_eng_")?;
    let engine_type = lower.find("_engtype_").unwrap_or(lower.len());
    (luid < engine && engine < engine_type).then(|| lower[luid..engine_type].to_owned())
}

#[cfg(not(target_os = "windows"))]
struct GpuUsageSampler;

#[cfg(not(target_os = "windows"))]
impl GpuUsageSampler {
    fn new() -> Option<Self> {
        None
    }

    fn sample(&mut self) -> Option<u32> {
        None
    }
}

fn detect_cpu_name() -> String {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        if let Ok(output) = crate::child_process::hide_console(&mut Command::new("reg"))
            .args([
                "query",
                "HKLM\\HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0",
                "/v",
                "ProcessorNameString",
            ])
            .output()
        {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                if line.contains("ProcessorNameString")
                    && let Some(pos) = line.find("REG_SZ")
                {
                    let name = line[pos + 6..].trim();
                    if !name.is_empty() {
                        return clean_hardware_name(name);
                    }
                }
            }
        }
    }
    String::new()
}

fn detect_gpu_name() -> String {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        for index in ["0000", "0001", "0002"] {
            let key = format!(
                "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Class\\{{4d36e968-e325-11ce-bfc1-08002be10318}}\\{index}"
            );
            if let Ok(output) = crate::child_process::hide_console(&mut Command::new("reg"))
                .args(["query", &key, "/v", "DriverDesc"])
                .output()
            {
                let stdout = String::from_utf8_lossy(&output.stdout);
                for line in stdout.lines() {
                    if line.contains("DriverDesc")
                        && let Some(pos) = line.find("REG_SZ")
                    {
                        let name = line[pos + 6..].trim();
                        if !name.is_empty() {
                            return clean_hardware_name(name);
                        }
                    }
                }
            }
        }
    }
    String::new()
}

#[cfg(target_os = "windows")]
fn clean_hardware_name(raw: &str) -> String {
    let name = raw
        .replace("(R)", "")
        .replace("(TM)", "")
        .replace("CPU @ ", "")
        .replace("  ", " ");

    let mut parts = Vec::new();
    for p in name.split_whitespace() {
        if p.ends_with("GHz") || p.ends_with("MHz") || p == "@" {
            continue;
        }
        parts.push(p);
    }
    let cleaned = parts.join(" ");
    if cleaned.len() > 18 {
        cleaned
            .replace("NVIDIA GeForce ", "")
            .replace("AMD Radeon ", "")
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_stays_parked_until_demand_is_requested() {
        let mut monitor = SystemMonitor::new();
        let handle = monitor.handle();
        thread::sleep(Duration::from_millis(40));
        assert!(handle.snapshot().time_str.is_empty());

        monitor.set_demand(MetricsDemand {
            time: true,
            cpu: false,
            gpu: false,
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while handle.snapshot().time_str.is_empty() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!handle.snapshot().time_str.is_empty());
        monitor.set_demand(MetricsDemand::default());
        monitor.shutdown();
    }
}
