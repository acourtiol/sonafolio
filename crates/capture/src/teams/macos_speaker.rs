//! Selected-window-only visible speaking-label lookup for ScreenCaptureKit windows.
//!
//! ScreenCaptureKit exposes a stable window number and owner PID; the public Accessibility API
//! does not expose a documented window-number attribute. To avoid app-wide scraping, this module
//! accepts an AX window only when its title and full position/size uniquely match the current
//! selected ScreenCaptureKit window for that same Teams process. Any ambiguity returns no label.

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2_core_foundation::CFRetained;
use objc2_core_foundation::{CFArray, CFBoolean, CFGetTypeID, CFString, CFType, CGPoint, CGSize};
use objc2_foundation::NSError;
use objc2_screen_capture_kit::SCShareableContent;
use std::{
    collections::{BTreeSet, VecDeque},
    ffi::c_void,
    io,
    ptr::NonNull,
    sync::mpsc,
    time::{Duration, Instant},
};

use super::super::TeamsWindow;

const TEAMS_BUNDLES: &[&str] = &["com.microsoft.teams2", "com.microsoft.teams"];
const SC_TIMEOUT: Duration = Duration::from_secs(3);
const AX_SCAN_BUDGET: Duration = Duration::from_secs(5);
const AX_TIMEOUT_SECONDS: f32 = 0.12;
const MAX_APP_WINDOWS: usize = 64;
const MAX_AX_NODES: usize = 512;
const MAX_AX_DEPTH: usize = 24;
const MAX_CHILDREN: usize = 256;
const AX_SUCCESS: i32 = 0;
const AX_ATTRIBUTE_UNSUPPORTED: i32 = -25205;
const AX_NO_VALUE: i32 = -25212;
const AX_INVALID_ELEMENT: i32 = -25202;
const AX_VALUE_CGPOINT: i32 = 1;
const AX_VALUE_CGSIZE: i32 = 2;

type AXUIElementRef = *mut c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementGetTypeID() -> usize;
    fn AXValueGetTypeID() -> usize;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout: f32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: *const c_void,
        value: *mut *const c_void,
    ) -> i32;
    fn AXValueGetValue(value: *const c_void, value_type: i32, output: *mut c_void) -> u8;
}

pub(in crate::teams) fn speaker_name(target: &TeamsWindow) -> io::Result<Option<String>> {
    if !matches!(
        target.application_id(),
        "com.microsoft.teams2" | "com.microsoft.teams"
    ) {
        return Ok(None);
    }
    if !crate::app_mute::per_app_permissions() && unsafe { AXIsProcessTrusted() } == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Enable Accessibility access for Sonafolio in System Settings, then retry speaker hints.",
        ));
    }
    let frame = selected_window_frame(target)?;
    autoreleasepool(|_| read_selected_ax_name(target, frame))
}

type WindowFrame = (f64, f64, f64, f64);

fn selected_window_frame(target: &TeamsWindow) -> io::Result<WindowFrame> {
    let (sender, receiver) = mpsc::channel();
    let target_id = target.id();
    let target_pid = target.process_id();
    let expected_title = target.title().to_owned();
    let callback = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let result = autoreleasepool(|_| {
                if !error.is_null() {
                    // SAFETY: ScreenCaptureKit owns the error for this completion callback.
                    let message = unsafe { (&*error).localizedDescription().to_string() };
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("Could not revalidate the selected Teams window: {message}"),
                    ));
                }
                let Some(content) = (unsafe { content.as_ref() }) else {
                    return Err(invalid_data(
                        "ScreenCaptureKit returned no window metadata.",
                    ));
                };
                let mut selected = None;
                let windows = unsafe { content.windows() };
                for window in windows.iter() {
                    if u64::from(unsafe { window.windowID() }) != target_id
                        || !unsafe { window.isOnScreen() }
                    {
                        continue;
                    }
                    let Some(application) = (unsafe { window.owningApplication() }) else {
                        continue;
                    };
                    if u32::try_from(unsafe { application.processID() }).ok() != Some(target_pid)
                        || !TEAMS_BUNDLES.contains(
                            &unsafe { application.bundleIdentifier() }
                                .to_string()
                                .as_str(),
                        )
                    {
                        continue;
                    }
                    let Some(title) = (unsafe { window.title() }) else {
                        continue;
                    };
                    if title.to_string() != expected_title {
                        continue;
                    }
                    let frame = unsafe { window.frame() };
                    let candidate = (
                        frame.origin.x,
                        frame.origin.y,
                        frame.size.width,
                        frame.size.height,
                    );
                    if !valid_frame(candidate) || selected.is_some() {
                        return Err(invalid_data(
                            "The selected Teams window identity is ambiguous or invalid.",
                        ));
                    }
                    selected = Some(candidate);
                }
                selected.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "The selected Teams window is no longer available.",
                    )
                })
            });
            let _ = sender.send(result);
        },
    );
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true,
            true,
            &callback,
        );
    }
    receiver
        .recv_timeout(SC_TIMEOUT)
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => io::Error::new(
                io::ErrorKind::TimedOut,
                "Revalidating the selected Teams window timed out.",
            ),
            mpsc::RecvTimeoutError::Disconnected => io::Error::new(
                io::ErrorKind::BrokenPipe,
                "ScreenCaptureKit ended before returning Teams window metadata.",
            ),
        })?
}

fn valid_frame(frame: WindowFrame) -> bool {
    [frame.0, frame.1, frame.2, frame.3]
        .into_iter()
        .all(|coordinate| coordinate.is_finite())
        && frame.2 >= 1.0
        && frame.3 >= 1.0
}

fn read_selected_ax_name(
    target: &TeamsWindow,
    selected_frame: WindowFrame,
) -> io::Result<Option<String>> {
    let deadline = Instant::now() + AX_SCAN_BUDGET;
    let raw = unsafe { AXUIElementCreateApplication(target.process_id() as i32) };
    let app = take_cf(raw).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "The selected Teams process is no longer available to Accessibility.",
        )
    })?;
    let app_element = ax_element(&app)
        .ok_or_else(|| invalid_data("Accessibility returned an invalid Teams application."))?;
    set_timeout(app_element)?;
    let windows = copy_attribute(app_element, "AXWindows")?
        .ok_or_else(|| invalid_data("Teams does not expose accessible windows."))?;
    let windows = cf_array(windows)?;
    if windows.len() > MAX_APP_WINDOWS {
        return Err(invalid_data(
            "Teams exposed too many accessible windows to match safely.",
        ));
    }

    let mut matched = Vec::new();
    for window in windows.iter() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Matching the selected Teams accessibility window timed out.",
            ));
        }
        if ax_element(&window).is_none() {
            continue;
        }
        let element = ax_element(&window).expect("validated AX element");
        set_timeout(element)?;
        let title = string_attribute(element, "AXTitle")?;
        if title.as_deref() != Some(target.title()) {
            continue;
        }
        let Some(position) = point_attribute(element, "AXPosition")? else {
            continue;
        };
        let Some(size) = size_attribute(element, "AXSize")? else {
            continue;
        };
        let candidate = (position.x, position.y, size.width, size.height);
        if approximately_same_frame(candidate, selected_frame) {
            matched.push(window);
        }
    }
    if matched.len() != 1 {
        return Ok(None);
    }

    let root = matched.pop().expect("one matching AX window");
    let mut pending = VecDeque::from([(root, 0usize)]);
    let mut selected_name = None;
    let mut visited = 0usize;
    while let Some((node, depth)) = pending.pop_front() {
        if Instant::now() >= deadline || visited >= MAX_AX_NODES {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The selected Teams accessibility tree exceeded its scan limit.",
            ));
        }
        visited += 1;
        let element = ax_element(&node)
            .ok_or_else(|| invalid_data("Teams accessibility element became invalid."))?;
        set_timeout(element)?;
        if hidden_attribute(element)? {
            continue;
        }
        let mut node_names = BTreeSet::new();
        for attribute in ["AXTitle", "AXDescription", "AXValue", "AXHelp"] {
            if let Some(label) = string_attribute(element, attribute)?
                && super::super::is_speaking_label(&label)
            {
                let Some(name) = super::super::parse_speaking_label(&label) else {
                    return Ok(None);
                };
                node_names.insert(name);
            }
        }
        if node_names.len() > 1 || (selected_name.is_some() && !node_names.is_empty()) {
            return Ok(None);
        }
        if let Some(name) = node_names.into_iter().next() {
            selected_name = Some(name);
        }
        let Some(children) = copy_attribute(element, "AXChildren")? else {
            continue;
        };
        let children = cf_array(children)?;
        if depth >= MAX_AX_DEPTH && !children.is_empty() {
            return Err(invalid_data(
                "The selected Teams accessibility tree exceeded its depth limit.",
            ));
        }
        if children.len() > MAX_CHILDREN || pending.len() + visited + children.len() > MAX_AX_NODES
        {
            return Err(invalid_data(
                "The selected Teams accessibility tree is too large.",
            ));
        }
        for child in children.iter() {
            if ax_element(&child).is_some() {
                pending.push_back((child, depth + 1));
            }
        }
    }
    Ok(selected_name)
}

fn hidden_attribute(element: AXUIElementRef) -> io::Result<bool> {
    let Some(value) = copy_attribute(element, "AXHidden")? else {
        return Ok(false);
    };
    let Ok(value) = value.downcast::<CFBoolean>() else {
        return Ok(false);
    };
    Ok(value.value())
}

fn approximately_same_frame(left: WindowFrame, right: WindowFrame) -> bool {
    [left.0, left.1, left.2, left.3]
        .into_iter()
        .zip([right.0, right.1, right.2, right.3])
        .all(|(left, right)| (left - right).abs() <= 2.0)
}

fn string_attribute(element: AXUIElementRef, name: &str) -> io::Result<Option<String>> {
    let Some(value) = copy_attribute(element, name)? else {
        return Ok(None);
    };
    let Ok(value) = value.downcast::<CFString>() else {
        return Ok(None);
    };
    if value.length() > 512 {
        return Ok(None);
    }
    Ok(Some(value.to_string()))
}

fn point_attribute(element: AXUIElementRef, name: &str) -> io::Result<Option<CGPoint>> {
    let Some(value) = copy_attribute(element, name)? else {
        return Ok(None);
    };
    let raw = CFRetained::as_ptr(&value).as_ptr().cast::<c_void>();
    if CFGetTypeID(Some(&value)) != unsafe { AXValueGetTypeID() } {
        return Ok(None);
    }
    let mut point = CGPoint::new(0.0, 0.0);
    let valid =
        unsafe { AXValueGetValue(raw, AX_VALUE_CGPOINT, (&mut point as *mut CGPoint).cast()) };
    Ok((valid != 0).then_some(point))
}

fn size_attribute(element: AXUIElementRef, name: &str) -> io::Result<Option<CGSize>> {
    let Some(value) = copy_attribute(element, name)? else {
        return Ok(None);
    };
    let raw = CFRetained::as_ptr(&value).as_ptr().cast::<c_void>();
    if CFGetTypeID(Some(&value)) != unsafe { AXValueGetTypeID() } {
        return Ok(None);
    }
    let mut size = CGSize::new(0.0, 0.0);
    let valid = unsafe { AXValueGetValue(raw, AX_VALUE_CGSIZE, (&mut size as *mut CGSize).cast()) };
    Ok((valid != 0).then_some(size))
}

fn copy_attribute(element: AXUIElementRef, name: &str) -> io::Result<Option<CFRetained<CFType>>> {
    let attribute = CFString::from_str(name);
    let mut raw = std::ptr::null();
    let status = unsafe {
        AXUIElementCopyAttributeValue(
            element,
            CFRetained::as_ptr(&attribute).as_ptr().cast(),
            &mut raw,
        )
    };
    let value = take_cf(raw.cast_mut());
    match status {
        AX_SUCCESS => Ok(value),
        // kAXErrorAPIDisabled can be specific to the selected application.
        -25211 => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Teams access denied",
        )),
        AX_ATTRIBUTE_UNSUPPORTED | AX_NO_VALUE => Ok(None),
        AX_INVALID_ELEMENT => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The selected Teams accessibility window was closed.",
        )),
        other => Err(io::Error::other(format!(
            "Could not read the selected Teams accessibility window (AX error {other})."
        ))),
    }
}

fn set_timeout(element: AXUIElementRef) -> io::Result<()> {
    let status = unsafe { AXUIElementSetMessagingTimeout(element, AX_TIMEOUT_SECONDS) };
    if status == AX_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Could not bound the Teams accessibility request (AX error {status})."
        )))
    }
}

fn ax_element(value: &CFType) -> Option<AXUIElementRef> {
    (CFGetTypeID(Some(value)) == unsafe { AXUIElementGetTypeID() })
        .then(|| (value as *const CFType).cast_mut().cast())
}

fn take_cf(raw: *mut c_void) -> Option<CFRetained<CFType>> {
    let raw = NonNull::<CFType>::new(raw.cast())?;
    Some(unsafe { CFRetained::from_raw(raw) })
}

fn cf_array(value: CFRetained<CFType>) -> io::Result<CFRetained<CFArray<CFType>>> {
    let array = value
        .downcast::<CFArray>()
        .map_err(|_| invalid_data("Teams returned an invalid accessibility array."))?;
    Ok(unsafe { CFRetained::cast_unchecked(array) })
}

fn invalid_data(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
