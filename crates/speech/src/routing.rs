//! Device preference for compatible, qualified local inference routes.

/// Bound the extra completion time paid to reserve CPU capacity for foreground apps.
pub const OFFLINE_OFFLOAD_LIMIT: u32 = 2;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Device {
    Npu,
    Gpu,
    Cpu,
}

/// Classify a reported device label. Frameworks like Core ML can execute on
/// several devices, so their provider label alone gives no device preference.
pub fn reported_device(backend: &str) -> Option<Device> {
    match backend {
        "npu" | "openvino-npu" | "fastflowlm-npu" => Some(Device::Npu),
        "vulkan" | "cuda" | "rocm" | "metal" | "mlx" | "openvino-gpu" => Some(Device::Gpu),
        "cpu" => Some(Device::Cpu),
        _ => None,
    }
}
