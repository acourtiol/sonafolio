use super::{GIB, Graphics};
use ash::{Entry, vk};
use std::{ffi::CStr, fs, path::Path, sync::OnceLock};

pub(super) fn detect() -> Graphics {
    let mut graphics = Graphics::default();
    // Load the installed Vulkan loader at runtime. CPU-only machines need no loader.
    if let Ok(entry) = unsafe { Entry::load() }
        && let Ok(instance) =
            unsafe { entry.create_instance(&vk::InstanceCreateInfo::default(), None) }
    {
        if let Ok(devices) = unsafe { instance.enumerate_physical_devices() } {
            for device in devices {
                let properties = unsafe { instance.get_physical_device_properties(device) };
                if !matches!(
                    properties.device_type,
                    vk::PhysicalDeviceType::DISCRETE_GPU
                        | vk::PhysicalDeviceType::INTEGRATED_GPU
                        | vk::PhysicalDeviceType::VIRTUAL_GPU
                ) {
                    continue;
                }
                let name =
                    unsafe { CStr::from_ptr(properties.device_name.as_ptr()) }.to_string_lossy();
                if name.to_ascii_lowercase().contains("llvmpipe") {
                    continue;
                }
                let memory = unsafe { instance.get_physical_device_memory_properties(device) };
                let heap_count = (memory.memory_heap_count as usize).min(memory.memory_heaps.len());
                let bytes = memory.memory_heaps[..heap_count]
                    .iter()
                    .filter(|heap| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
                    .map(|heap| heap.size)
                    .max()
                    .filter(|bytes| *bytes > 0);
                if let Some(bytes) = bytes {
                    let budget = Some(
                        if properties.device_type == vk::PhysicalDeviceType::INTEGRATED_GPU {
                            bytes / 2
                        } else {
                            bytes
                        },
                    );
                    graphics.available = graphics.available.max(budget);
                    match properties.vendor_id {
                        0x1002 => graphics.amd = graphics.amd.max(budget),
                        0x8086 => graphics.intel = graphics.intel.max(budget),
                        _ => {}
                    }
                }
                graphics.adapter_names.push(name.into_owned());
                graphics.adapters.push(format!(
                    "vulkan:{:04x}:{:04x}:{}",
                    properties.vendor_id, properties.device_id, properties.driver_version
                ));
            }
        }
        unsafe { instance.destroy_instance(None) };
    }
    if let Some((version, memory)) = cuda_memory() {
        graphics.nvidia = Some(memory);
        graphics.adapters.push(format!("cuda:{version}:{memory}"));
    }
    if fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kfd")
        .is_ok()
    {
        graphics.amd_architectures =
            kfd_architectures(Path::new("/sys/class/kfd/kfd/topology/nodes"));
    }
    graphics.adapters.sort_unstable();
    graphics
}

fn cuda_memory() -> Option<(i32, u64)> {
    type Init = unsafe extern "C" fn(u32) -> i32;
    type IntOut = unsafe extern "C" fn(*mut i32) -> i32;
    type Device = unsafe extern "C" fn(*mut i32, i32) -> i32;
    type Memory = unsafe extern "C" fn(*mut usize, i32) -> i32;
    // Keep the initialized driver loaded across hardware refreshes.
    static DRIVER: OnceLock<Option<libloading::Library>> = OnceLock::new();
    unsafe {
        let driver = DRIVER
            .get_or_init(|| libloading::Library::new("libcuda.so.1").ok())
            .as_ref()?;
        let init = driver.get::<Init>(b"cuInit\0").ok()?;
        let version = driver.get::<IntOut>(b"cuDriverGetVersion\0").ok()?;
        let count = driver.get::<IntOut>(b"cuDeviceGetCount\0").ok()?;
        let get = driver.get::<Device>(b"cuDeviceGet\0").ok()?;
        let total = driver.get::<Memory>(b"cuDeviceTotalMem_v2\0").ok()?;
        let (mut driver_version, mut devices) = (0, 0);
        if init(0) != 0
            || version(&mut driver_version) != 0
            || driver_version < 12_080
            || count(&mut devices) != 0
        {
            return None;
        }
        (0..devices.min(64))
            .filter_map(|index| {
                let (mut device, mut memory) = (0, 0);
                (get(&mut device, index) == 0 && total(&mut memory, device) == 0)
                    .then_some(memory as u64)
            })
            .max()
            .filter(|memory| *memory >= 4 * GIB)
            .map(|memory| (driver_version, memory))
    }
}

pub(super) fn npu_present(vendor: &str) -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/accel") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(Path::new("/dev/accel").join(name))
            .is_ok()
            && fs::read_to_string(entry.path().join("device/vendor"))
                .is_ok_and(|value| value.trim() == vendor)
    })
}

fn kfd_architectures(root: &Path) -> Vec<String> {
    let Ok(nodes) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut arches: Vec<_> = nodes
        .flatten()
        .filter_map(|node| fs::read_to_string(node.path().join("properties")).ok())
        .filter_map(|properties| {
            let code: u32 = properties.lines().find_map(|line| {
                line.strip_prefix("gfx_target_version ")?
                    .trim()
                    .parse()
                    .ok()
            })?;
            let (major, minor, step) = (code / 10_000, code / 100 % 100, code % 100);
            (major > 0 && minor < 16 && step < 16).then(|| format!("gfx{major}{minor:x}{step:x}"))
        })
        .collect();
    arches.sort_unstable();
    arches.dedup();
    arches
}
