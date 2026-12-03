use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, DeviceId, Host};
use std::{collections::HashMap, io, str::FromStr};

use crate::error;

/// A microphone identity backed by CPAL's persistent, backend-qualified device ID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Microphone {
    pub id: String,
    pub name: String,
    pub display_name: String,
}

/// The currently discoverable input devices and the system's current default.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MicrophoneInventory {
    pub microphones: Vec<Microphone>,
    pub default: Option<Microphone>,
}

/// The device actually opened for capture and how it relates to the requested choice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MicrophoneSelection {
    pub actual: Microphone,
    pub pinned: bool,
    pub fell_back_to_default: bool,
}

/// Enumerate input devices with stable CPAL IDs and identify the current default.
pub fn microphones() -> io::Result<MicrophoneInventory> {
    #[cfg(windows)]
    return crate::windows_audio::microphones();
    #[cfg(not(windows))]
    enumerate_microphones()
}

pub(super) fn enumerate_microphones() -> io::Result<MicrophoneInventory> {
    let host = crate::microphone_host();
    let default = default_microphone(&host).and_then(|device| microphone(&device).ok());

    let mut microphones = host
        .input_devices()
        .map_err(error)?
        .filter_map(|device| microphone(&device).ok())
        .collect::<Vec<_>>();
    microphones.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    microphones.dedup_by(|left, right| left.id == right.id);
    let mut totals = HashMap::new();
    for microphone in &microphones {
        *totals.entry(microphone.name.to_lowercase()).or_insert(0) += 1;
    }
    let mut positions = HashMap::new();
    for microphone in &mut microphones {
        let name = microphone.name.to_lowercase();
        if totals[&name] > 1 {
            let position = positions.entry(name).or_insert(0);
            *position += 1;
            microphone.display_name = format!("{} ({position})", microphone.name);
        }
    }

    Ok(MicrophoneInventory {
        microphones,
        default,
    })
}

pub(super) fn resolve(
    host: &Host,
    requested_id: Option<&str>,
) -> io::Result<(Device, MicrophoneSelection)> {
    let candidate = requested_id
        .and_then(|id| DeviceId::from_str(id).ok())
        .and_then(|id| host.device_by_id(&id));
    let (device, pinned, fell_back_to_default) = choose_device(
        requested_id.is_some(),
        candidate,
        || default_microphone(host),
        DeviceTrait::supports_input,
    )
    .ok_or_else(|| error("No available microphone"))?;
    let actual = microphone(&device)?;

    Ok((
        device,
        MicrophoneSelection {
            actual,
            pinned,
            fell_back_to_default,
        },
    ))
}

fn choose_device<D>(
    requested: bool,
    candidate: Option<D>,
    default: impl FnOnce() -> Option<D>,
    supports_input: impl Fn(&D) -> bool,
) -> Option<(D, bool, bool)> {
    if requested && let Some(candidate) = candidate.filter(supports_input) {
        return Some((candidate, true, false));
    }
    default().map(|device| (device, false, requested))
}

fn microphone(device: &Device) -> io::Result<Microphone> {
    let name = device.description().map_err(error)?.name().to_owned();
    Ok(Microphone {
        id: device.id().map_err(error)?.to_string(),
        display_name: name.clone(),
        name,
    })
}

fn default_microphone(host: &Host) -> Option<Device> {
    #[cfg(windows)]
    if let Some(device) = communications_microphone()
        .and_then(|id| host.device_by_id(&id))
        .filter(DeviceTrait::supports_input)
    {
        return Some(device);
    }
    host.default_input_device()
}

#[cfg(windows)]
fn communications_microphone() -> Option<DeviceId> {
    use wasapi::{DeviceEnumerator, Direction, Role};

    // Both Windows input entry points own an MTA apartment before consulting this role.
    let enumerator = DeviceEnumerator::new().ok()?;
    let endpoint = enumerator
        .get_default_device_for_role(Direction::Capture, Role::Communications)
        .ok()?;
    Some(DeviceId::new(cpal::HostId::Wasapi, endpoint.get_id().ok()?))
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_pinned_device_is_reported_as_default_fallback() {
        assert_eq!(
            super::choose_device(true, None::<&str>, || Some("default"), |_| true),
            Some(("default", false, true))
        );
        assert_eq!(
            super::choose_device(
                true,
                Some("pinned"),
                || panic!("a usable pin needs no default"),
                |_| true
            ),
            Some(("pinned", true, false))
        );
        assert_eq!(
            super::choose_device(
                true,
                Some("output-only"),
                || Some("default"),
                |id| *id != "output-only"
            ),
            Some(("default", false, true))
        );
        assert_eq!(
            super::choose_device(false, None::<&str>, || Some("default"), |_| true),
            Some(("default", false, false))
        );
        assert_eq!(
            super::choose_device(true, None::<&str>, || None, |_| true),
            None
        );
    }
}
