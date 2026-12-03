//! Best-effort peak resource observations for an owned calibration child.

use std::process::Child;

pub struct ProcessUsage {
    peak_ram: Option<u64>,
    peak_gpu: Option<u64>,
    #[cfg(windows)]
    gpu_sampler: Option<windows_gpu::GpuSampler>,
}

impl ProcessUsage {
    pub fn new(track_gpu: bool) -> Self {
        #[cfg(not(windows))]
        let _ = track_gpu;
        Self {
            peak_ram: None,
            peak_gpu: None,
            #[cfg(windows)]
            gpu_sampler: track_gpu.then(windows_gpu::GpuSampler::new).flatten(),
        }
    }

    pub fn sample(&mut self, child: &Child) {
        #[cfg(windows)]
        {
            if let Some(value) = windows_ram::peak_working_set(child) {
                observe_max(&mut self.peak_ram, value);
            }
            if let Some(value) = self
                .gpu_sampler
                .as_ref()
                .and_then(|sampler| sampler.current_usage(child))
            {
                observe_max(&mut self.peak_gpu, value);
            }
        }

        #[cfg(target_os = "macos")]
        if let Some(value) = macos_ram::lifetime_max_footprint(child) {
            observe_max(&mut self.peak_ram, value);
        }

        #[cfg(target_os = "linux")]
        if let Some(value) = linux_ram::memory_bytes(child.id()) {
            observe_max(&mut self.peak_ram, value);
        }
    }

    pub fn peak_ram(&self) -> Option<u64> {
        self.peak_ram
    }

    /// Currently available only on Windows through D3DKMT per-process local
    /// video-memory accounting. All other platforms report unknown.
    pub fn peak_gpu(&self) -> Option<u64> {
        self.peak_gpu
    }
}

fn observe_max(value: &mut Option<u64>, sample: u64) {
    *value = Some(value.map_or(sample, |current| current.max(sample)));
}

#[cfg(target_os = "linux")]
mod linux_ram {
    use std::{fs, path::PathBuf};

    pub(super) fn memory_bytes(pid: u32) -> Option<u64> {
        let process = PathBuf::from("/proc").join(pid.to_string());
        let status = fs::read_to_string(process.join("status")).ok();
        status.as_deref().and_then(parse_vmhwm_bytes).or_else(|| {
            let statm = fs::read_to_string(process.join("statm")).ok()?;
            parse_resident_statm_bytes(&statm, rustix::param::page_size() as u64)
        })
    }

    fn parse_vmhwm_bytes(contents: &str) -> Option<u64> {
        let line = contents.lines().find(|line| line.starts_with("VmHWM:"))?;
        let mut fields = line.split_whitespace();
        let _label = fields.next()?;
        let kib = fields.next()?.parse::<u64>().ok()?;
        if fields.next()? != "kB" {
            return None;
        }
        kib.checked_mul(1024)
    }

    fn parse_resident_statm_bytes(contents: &str, page_size: u64) -> Option<u64> {
        if page_size == 0 {
            return None;
        }
        let resident_pages = contents.split_whitespace().nth(1)?.parse::<u64>().ok()?;
        resident_pages.checked_mul(page_size)
    }

    #[cfg(test)]
    mod tests {
        use super::{parse_resident_statm_bytes, parse_vmhwm_bytes};

        #[test]
        fn parses_vmhwm_kib_as_bytes() {
            assert_eq!(
                parse_vmhwm_bytes("VmPeak:\t500 kB\nVmHWM:\t12 kB\n"),
                Some(12 * 1024)
            );
            assert_eq!(parse_vmhwm_bytes("VmRSS:\t12 kB\n"), None);
            assert_eq!(parse_vmhwm_bytes("VmHWM:\tnope kB\n"), None);
        }

        #[test]
        fn parses_statm_resident_pages_only_as_fallback() {
            assert_eq!(
                parse_resident_statm_bytes("10 3 2 0 0 1 0\n", 4096),
                Some(12288)
            );
            assert_eq!(parse_resident_statm_bytes("10 3\n", 0), None);
            assert_eq!(parse_resident_statm_bytes("10 invalid\n", 4096), None);
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_ram {
    use std::process::Child;

    pub(super) fn lifetime_max_footprint(child: &Child) -> Option<u64> {
        let pid = i32::try_from(child.id()).ok()?;
        // libc exposes Apple's v4 ABI and names this specific lifetime peak
        // field. The OS fills the caller-provided struct buffer.
        let mut usage = unsafe { std::mem::zeroed::<libc::rusage_info_v4>() };
        let result = unsafe {
            libc::proc_pid_rusage(
                pid,
                libc::RUSAGE_INFO_V4,
                (&mut usage as *mut libc::rusage_info_v4).cast(),
            )
        };
        (result == 0).then_some(usage.ri_lifetime_max_phys_footprint)
    }

    const _: [(); 296] = [(); std::mem::size_of::<libc::rusage_info_v4>()];
    const _: [(); 240] =
        [(); std::mem::offset_of!(libc::rusage_info_v4, ri_lifetime_max_phys_footprint)];
}

#[cfg(windows)]
mod windows_ram {
    use std::process::Child;
    use std::{mem::size_of, os::windows::io::AsRawHandle};
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };

    pub(super) fn peak_working_set(child: &Child) -> Option<u64> {
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).ok()?,
            ..Default::default()
        };
        let success =
            unsafe { GetProcessMemoryInfo(child.as_raw_handle(), &mut counters, counters.cb) };
        (success != 0).then_some(counters.PeakWorkingSetSize as u64)
    }
}

#[cfg(windows)]
mod windows_gpu {
    use std::{os::windows::io::AsRawHandle, process::Child};
    use windows_sys::Wdk::Graphics::Direct3D::{
        D3DKMT_ADAPTERINFO, D3DKMT_CLOSEADAPTER, D3DKMT_ENUMADAPTERS2,
        D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL, D3DKMT_QUERYVIDEOMEMORYINFO, D3DKMTCloseAdapter,
        D3DKMTEnumAdapters2, D3DKMTQueryVideoMemoryInfo,
    };

    const MAX_ADAPTERS: u32 = 128;

    pub(super) struct GpuSampler {
        adapters: Vec<u32>,
    }

    impl GpuSampler {
        pub(super) fn new() -> Option<Self> {
            let mut enumeration = D3DKMT_ENUMADAPTERS2 {
                NumAdapters: 0,
                pAdapters: std::ptr::null_mut(),
            };
            if unsafe { D3DKMTEnumAdapters2(&mut enumeration) } != 0
                || enumeration.NumAdapters == 0
                || enumeration.NumAdapters > MAX_ADAPTERS
            {
                return None;
            }

            let mut adapters =
                vec![D3DKMT_ADAPTERINFO::default(); enumeration.NumAdapters as usize];
            let mut enumeration = D3DKMT_ENUMADAPTERS2 {
                NumAdapters: enumeration.NumAdapters,
                pAdapters: adapters.as_mut_ptr(),
            };
            if unsafe { D3DKMTEnumAdapters2(&mut enumeration) } != 0
                || enumeration.NumAdapters == 0
                || enumeration.NumAdapters as usize > adapters.len()
            {
                // On error the API does not guarantee which adapter handles
                // were written, so no handles are assumed to be valid.
                return None;
            }
            adapters.truncate(enumeration.NumAdapters as usize);
            let handles: Vec<_> = adapters
                .into_iter()
                .map(|adapter| adapter.hAdapter)
                .filter(|handle| *handle != 0)
                .collect();
            if handles.is_empty() {
                return None;
            }
            Some(Self { adapters: handles })
        }

        pub(super) fn current_usage(&self, child: &Child) -> Option<u64> {
            let process = child.as_raw_handle();
            let mut total = 0u64;
            for adapter in &self.adapters {
                let mut query = D3DKMT_QUERYVIDEOMEMORYINFO {
                    hProcess: process,
                    hAdapter: *adapter,
                    MemorySegmentGroup: D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL,
                    PhysicalAdapterIndex: 0,
                    ..Default::default()
                };
                if unsafe { D3DKMTQueryVideoMemoryInfo(&mut query) } != 0 {
                    return None;
                }
                total = total.checked_add(query.CurrentUsage)?;
            }
            Some(total)
        }
    }

    impl Drop for GpuSampler {
        fn drop(&mut self) {
            for adapter in self.adapters.drain(..) {
                let close = D3DKMT_CLOSEADAPTER { hAdapter: adapter };
                unsafe {
                    D3DKMTCloseAdapter(&close);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::observe_max;

    #[test]
    fn peak_updates_are_monotonic_and_keep_unknown_until_observed() {
        let mut peak = None;
        observe_max(&mut peak, 12);
        observe_max(&mut peak, 5);
        observe_max(&mut peak, 19);
        assert_eq!(peak, Some(19));
    }

    #[cfg(windows)]
    #[test]
    fn samples_a_live_windows_child_and_keeps_gpu_optional() {
        use super::ProcessUsage;
        use std::{process::Command, thread, time::Duration};

        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping -n 4 127.0.0.1 >NUL"])
            .spawn()
            .expect("spawn a short-lived Windows sampling child");
        let mut usage = ProcessUsage::new(true);
        for _ in 0..12 {
            usage.sample(&child);
            if usage.peak_ram().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
        assert!(usage.peak_ram().is_some());
        // Drivers may not expose D3DKMT accounting, so this is deliberately
        // optional even though GPU collection was requested.
        let _ = usage.peak_gpu();
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn samples_a_live_macos_child_footprint() {
        use super::ProcessUsage;
        use std::{process::Command, thread, time::Duration};

        let mut child = Command::new("sleep")
            .arg("2")
            .spawn()
            .expect("spawn a short-lived macOS sampling child");
        thread::sleep(Duration::from_millis(40));
        let mut usage = ProcessUsage::new(false);
        usage.sample(&child);
        assert!(usage.peak_ram().is_some());
        assert_eq!(usage.peak_gpu(), None);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn samples_a_live_child_without_owning_or_reaping_it() {
        use super::ProcessUsage;
        use std::{process::Command, thread, time::Duration};

        let mut child = Command::new("sh")
            .args(["-c", "sleep 2"])
            .spawn()
            .expect("spawn a short-lived sampling child");
        thread::sleep(Duration::from_millis(30));
        let mut usage = ProcessUsage::new(false);
        usage.sample(&child);
        assert!(usage.peak_ram().is_some());
        assert_eq!(usage.peak_gpu(), None);
        let _ = child.kill();
        let _ = child.wait();
    }
}
