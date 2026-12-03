//! Optional, out-of-process OpenCL device query. Opening an ICD can start vendor driver code.
use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library};
use std::{
    collections::BTreeSet,
    ffi::{CStr, c_void},
    io, ptr,
};

type Handle = *mut c_void;
type Platforms = unsafe extern "system" fn(u32, *mut Handle, *mut u32) -> i32;
type Devices = unsafe extern "system" fn(Handle, u64, u32, *mut Handle, *mut u32) -> i32;
type DeviceInfo = unsafe extern "system" fn(Handle, u32, usize, *mut c_void, *mut usize) -> i32;
const MAX_DEVICES: usize = 32;
const CL_DEVICE_TYPE_GPU: u64 = 1 << 2;
const CL_DEVICE_VENDOR_ID: u32 = 0x1001;
const CL_DEVICE_NAME: u32 = 0x102b;
const AMD: u32 = 0x1002;

fn gfx_name(raw: &[u8]) -> Option<String> {
    let name = CStr::from_bytes_until_nul(raw)
        .ok()?
        .to_str()
        .ok()?
        .trim()
        .to_ascii_lowercase();
    let arch = name.split(':').next()?;
    let suffix = arch.strip_prefix("gfx")?;
    ((3..=5).contains(&suffix.len()) && suffix.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| arch.to_owned())
}

pub(super) fn architectures() -> io::Result<Vec<String>> {
    // All symbols use the OpenCL 1.0 C ABI. The trusted system loader owns driver dispatch and
    // remains alive until the last device query returns. No buffers or device contexts escape.
    unsafe {
        let library = Library::load_with_flags("OpenCL.dll", LOAD_LIBRARY_SEARCH_SYSTEM32)
            .map_err(io::Error::other)?;
        let platforms = library
            .get::<Platforms>(b"clGetPlatformIDs\0")
            .map_err(io::Error::other)?;
        let devices = library
            .get::<Devices>(b"clGetDeviceIDs\0")
            .map_err(io::Error::other)?;
        let info = library
            .get::<DeviceInfo>(b"clGetDeviceInfo\0")
            .map_err(io::Error::other)?;
        let mut ids = [ptr::null_mut(); MAX_DEVICES];
        let mut count = 0;
        if platforms(MAX_DEVICES as u32, ids.as_mut_ptr(), &mut count) != 0
            || count as usize > ids.len()
        {
            return Err(io::Error::other("OpenCL platform enumeration failed"));
        }
        let mut names = BTreeSet::new();
        for &platform in &ids[..count as usize] {
            let mut gpus = [ptr::null_mut(); MAX_DEVICES];
            let mut count = 0;
            let status = devices(
                platform,
                CL_DEVICE_TYPE_GPU,
                MAX_DEVICES as u32,
                gpus.as_mut_ptr(),
                &mut count,
            );
            // Platforms for other device types may validly contain no GPUs.
            if status == -1 {
                continue;
            }
            if status != 0 || count as usize > gpus.len() {
                return Err(io::Error::other("OpenCL GPU enumeration failed"));
            }
            for &gpu in &gpus[..count as usize] {
                let mut vendor = 0u32;
                if info(
                    gpu,
                    CL_DEVICE_VENDOR_ID,
                    size_of::<u32>(),
                    (&mut vendor as *mut u32).cast(),
                    ptr::null_mut(),
                ) != 0
                    || vendor != AMD
                {
                    continue;
                }
                let mut buffer = [0u8; 512];
                if info(
                    gpu,
                    CL_DEVICE_NAME,
                    buffer.len(),
                    buffer.as_mut_ptr().cast(),
                    ptr::null_mut(),
                ) == 0
                    && let Some(name) = gfx_name(&buffer)
                {
                    names.insert(name);
                }
            }
        }
        Ok(names.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_complete_driver_isa_identifiers_are_accepted() {
        assert_eq!(
            super::gfx_name(b"gfx1201:xnack-\0").as_deref(),
            Some("gfx1201")
        );
        assert_eq!(super::gfx_name(b"GFX90A\0").as_deref(), Some("gfx90a"));
        assert!(super::gfx_name(b"Radeon RX 9070 XT\0").is_none());
        assert!(super::gfx_name(b"gfx1201 extra\0").is_none());
        assert!(super::gfx_name(b"gfx1201").is_none());
    }
}
