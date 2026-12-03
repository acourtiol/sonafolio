//! Scoped, native notifications for system suspend, resume, and shutdown.
//!
//! The subscription is deliberately owned by the UI thread. Notifications run
//! synchronously through the supplied callback; the callback must remain short.

use std::io;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(super) enum PowerEvent {
    Suspend,
    Resume,
    Shutdown,
}

#[cfg(windows)]
mod platform {
    use super::{Arc, PhantomData, PowerEvent, Rc, io};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use windows::Win32::Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
        GetWindowLongPtrW, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, RegisterClassW,
        SetWindowLongPtrW, WINDOW_EX_STYLE, WM_ENDSESSION, WM_NCCREATE, WM_NCDESTROY,
        WM_POWERBROADCAST, WM_QUERYENDSESSION, WNDCLASSW, WS_OVERLAPPED,
    };
    use windows::core::PCWSTR;

    const CLASS_NAME: &[u16] = &[
        76, 111, 99, 97, 108, 83, 99, 114, 105, 98, 101, 80, 111, 119, 101, 114, 69, 118, 101, 110,
        116, 87, 105, 110, 100, 111, 119, 0,
    ];
    const WINDOW_NAME: &[u16] = &[0];

    struct WindowState {
        handler: Arc<dyn Fn(PowerEvent) + Send + Sync>,
    }

    pub struct SystemPowerEvents {
        hwnd: HWND,
        // The WndProc points into this allocation from WM_NCCREATE through
        // DestroyWindow in Drop.
        _state: Box<WindowState>,
        // A window and its WndProc state must be destroyed on the creating
        // thread. This marker makes accidental cross-thread moves impossible.
        _ui_thread_only: PhantomData<Rc<()>>,
    }

    impl SystemPowerEvents {
        pub fn new(handler: Arc<dyn Fn(PowerEvent) + Send + Sync>) -> io::Result<Self> {
            unsafe {
                let module = GetModuleHandleW(PCWSTR::null())
                    .map_err(|error| io::Error::other(error.to_string()))?;
                let instance = HINSTANCE(module.0);
                let class_name = PCWSTR(CLASS_NAME.as_ptr());
                let class = WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance,
                    lpszClassName: class_name,
                    ..Default::default()
                };
                if RegisterClassW(&class) == 0 {
                    let error = GetLastError();
                    if error != ERROR_CLASS_ALREADY_EXISTS {
                        return Err(io::Error::other(format!(
                            "could not register system power notification window class: {error:?}"
                        )));
                    }
                }

                // A top-level window is required for broadcast messages. It is
                // never shown, and unlike HWND_MESSAGE it receives broadcasts.
                let mut state = Box::new(WindowState { handler });
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class_name,
                    PCWSTR(WINDOW_NAME.as_ptr()),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(instance),
                    Some((&mut *state as *mut WindowState).cast()),
                )
                .map_err(|error| {
                    io::Error::other(format!(
                        "could not create system power notification window: {error}"
                    ))
                })?;
                Ok(Self {
                    hwnd,
                    _state: state,
                    _ui_thread_only: PhantomData,
                })
            }
        }
    }

    impl Drop for SystemPowerEvents {
        fn drop(&mut self) {
            unsafe {
                // WM_NCDESTROY runs synchronously before `_state` is dropped.
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_NCCREATE {
            let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            let state = create.lpCreateParams.cast::<WindowState>();
            if !state.is_null() {
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };
            }
        }

        let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState };
        if !state.is_null() {
            let handler = &unsafe { &*state }.handler;
            match message {
                WM_POWERBROADCAST => {
                    let event = match wparam.0 as u32 {
                        PBT_APMSUSPEND => Some(PowerEvent::Suspend),
                        // This automatic notification is sent for every wake;
                        // PBT_APMRESUMESUSPEND may follow it for user wakes.
                        PBT_APMRESUMEAUTOMATIC => Some(PowerEvent::Resume),
                        _ => None,
                    };
                    if let Some(event) = event {
                        let _ = catch_unwind(AssertUnwindSafe(|| handler(event)));
                        return LRESULT(1);
                    }
                }
                WM_QUERYENDSESSION => return LRESULT(1),
                WM_ENDSESSION if wparam.0 != 0 => {
                    let _ = catch_unwind(AssertUnwindSafe(|| handler(PowerEvent::Shutdown)));
                }
                _ => {}
            }
        }

        if message == WM_NCDESTROY {
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        }

        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{Arc, PhantomData, PowerEvent, Rc, io};
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, ProtocolObject};
    use objc2_app_kit::{
        NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillPowerOffNotification,
        NSWorkspaceWillSleepNotification,
    };
    use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr::NonNull;

    pub struct SystemPowerEvents {
        center: Retained<NSNotificationCenter>,
        observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
        _ui_thread_only: PhantomData<Rc<()>>,
    }

    impl SystemPowerEvents {
        pub fn new(handler: Arc<dyn Fn(PowerEvent) + Send + Sync>) -> io::Result<Self> {
            let workspace = NSWorkspace::sharedWorkspace();
            let center = workspace.notificationCenter();
            let mut observers = Vec::with_capacity(3);

            let notifications = unsafe {
                [
                    (NSWorkspaceWillSleepNotification, PowerEvent::Suspend),
                    (NSWorkspaceDidWakeNotification, PowerEvent::Resume),
                    (NSWorkspaceWillPowerOffNotification, PowerEvent::Shutdown),
                ]
            };
            for (name, event) in notifications {
                let handler = Arc::clone(&handler);
                let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                    let _ = catch_unwind(AssertUnwindSafe(|| handler(event)));
                });
                // A nil operation queue makes the notification center invoke
                // this block synchronously on the posting thread. The handler
                // is Send + Sync and all captured state has static ownership.
                let observer = unsafe {
                    center.addObserverForName_object_queue_usingBlock(
                        Some(name),
                        None::<&AnyObject>,
                        None,
                        &block,
                    )
                };
                observers.push(observer);
            }

            Ok(Self {
                center,
                observers,
                _ui_thread_only: PhantomData,
            })
        }
    }

    impl Drop for SystemPowerEvents {
        fn drop(&mut self) {
            for observer in self.observers.drain(..) {
                // The observer tokens are returned by NSNotificationCenter and
                // are valid NSObject instances for removeObserver:.
                unsafe { self.center.removeObserver(observer.as_ref()) };
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use super::{Arc, PhantomData, PowerEvent, Rc, io};

    pub struct SystemPowerEvents {
        _ui_thread_only: PhantomData<Rc<()>>,
    }

    impl SystemPowerEvents {
        pub fn new(_handler: Arc<dyn Fn(PowerEvent) + Send + Sync>) -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "system power notifications are unsupported on this platform",
            ))
        }
    }
}

pub(super) use platform::SystemPowerEvents;
