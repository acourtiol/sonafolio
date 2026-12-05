use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io,
    os::fd::AsRawFd,
    path::Path,
};

/// Read-only AMD XDNA UAPI, defined in Linux's include/uapi/drm/amdxdna_accel.h.
#[repr(C)]
struct Query {
    param: u32,
    buffer_size: u32,
    buffer: u64,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Context {
    id: u32,
    start_col: u32,
    num_col: u32,
    pad: u32,
    pid: i64,
    submissions: u64,
    completions: u64,
    migrations: u64,
    preemptions: u64,
    errors: u64,
}

// _IOWR('d', DRM_COMMAND_BASE + DRM_AMDXDNA_GET_INFO, struct amdxdna_drm_get_info)
const GET_INFO: libc::c_ulong =
    (3 << 30) | ((size_of::<Query>() as libc::c_ulong) << 16) | (b'd' as libc::c_ulong) << 8 | 0x47;
const QUERY_HW_CONTEXTS: u32 = 5;

pub(super) struct ActivityProbe {
    pid: u32,
    devices: Vec<(File, BTreeMap<u32, u64>)>,
}

impl ActivityProbe {
    pub(super) fn begin(pid: u32) -> io::Result<Self> {
        let devices = fs::read_dir("/sys/class/accel")
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                fs::read_link(entry.path().join("device/driver"))
                    .is_ok_and(|driver| driver.ends_with("amdxdna"))
            })
            .filter_map(|entry| {
                let device = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(Path::new("/dev/accel").join(entry.file_name()))
                    .ok()?;
                let before = completions(&device, pid)?;
                Some((device, before))
            })
            .collect::<Vec<_>>();
        if devices.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "FastFlowLM needs access to a Linux AMD NPU that reports hardware activity.",
            ));
        }
        Ok(Self { pid, devices })
    }

    pub(super) fn completed_work(&self) -> bool {
        self.devices.iter().any(|(device, before)| {
            completions(device, self.pid).is_some_and(|after| increased(before, &after))
        })
    }
}

fn completions(device: &File, pid: u32) -> Option<BTreeMap<u32, u64>> {
    let mut contexts = [Context::default(); 256];
    let bytes = size_of_val(&contexts);
    let mut query = Query {
        param: QUERY_HW_CONTEXTS,
        buffer_size: bytes as u32,
        buffer: contexts.as_mut_ptr() as u64,
    };
    // Both pointers remain valid for the duration of the ioctl. This path is x86-64 Linux.
    if unsafe { libc::ioctl(device.as_raw_fd(), GET_INFO, &mut query) } != 0 {
        return None;
    }
    // The legacy query returns unused bytes, as consumed by AMD's XRT driver.
    let written = bytes.checked_sub(query.buffer_size as usize)?;
    let width = size_of::<Context>();
    if written == bytes || !written.is_multiple_of(width) {
        return None;
    }
    Some(process_completions(&contexts[..written / width], pid))
}

fn process_completions(contexts: &[Context], pid: u32) -> BTreeMap<u32, u64> {
    contexts
        .iter()
        .filter(|context| context.pid == i64::from(pid))
        .map(|context| (context.id, context.completions))
        .collect()
}

fn increased(before: &BTreeMap<u32, u64>, after: &BTreeMap<u32, u64>) -> bool {
    after
        .iter()
        .any(|(id, count)| *count > before.get(id).copied().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certifies_only_new_completions_from_the_private_child() {
        let mut contexts = [
            Context {
                id: 1,
                pid: 73,
                completions: 1,
                ..Context::default()
            },
            Context {
                id: 1,
                pid: 51,
                completions: 5,
                ..Context::default()
            },
        ];
        let before = process_completions(&contexts, 73);
        contexts[1].completions += 1;
        assert!(!increased(&before, &process_completions(&contexts, 73)));
        contexts[0].submissions += 1;
        assert!(!increased(&before, &process_completions(&contexts, 73)));
        contexts[0].completions += 1;
        assert!(increased(&before, &process_completions(&contexts, 73)));
        assert_eq!(size_of::<Query>(), 16);
        assert_eq!(size_of::<Context>(), 64);
        assert_eq!(GET_INFO, 0xc010_6447);
    }
}
