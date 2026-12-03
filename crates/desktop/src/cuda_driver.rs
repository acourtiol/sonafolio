//! CUDA driver capability probe for the short-lived Windows hardware helper.
use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library};

/// Driver API version (major × 1000 + minor × 10), with at least one usable device.
pub(super) fn version() -> Option<i32> {
    type Init = unsafe extern "system" fn(u32) -> i32;
    type Query = unsafe extern "system" fn(*mut i32) -> i32;
    // The driver installs nvcuda.dll in System32. These functions are part of its
    // stable C ABI. The probe never creates a GPU context or loads a user-supplied DLL.
    unsafe {
        let library = Library::load_with_flags("nvcuda.dll", LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let init = library.get::<Init>(b"cuInit\0").ok()?;
        let version = library.get::<Query>(b"cuDriverGetVersion\0").ok()?;
        let devices = library.get::<Query>(b"cuDeviceGetCount\0").ok()?;
        let (mut driver, mut count) = (0, 0);
        (init(0) == 0 && version(&mut driver) == 0 && devices(&mut count) == 0 && count > 0)
            .then_some(driver)
    }
}
