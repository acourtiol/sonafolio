use std::{
    ffi::OsString,
    io,
    marker::PhantomData,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use windows::{
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::{
                D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
                D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
                ID3D11Texture2D,
            },
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Dxgi::{
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                IDXGIDevice,
            },
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
            WinRT::{
                Graphics::Capture::IGraphicsCaptureItemInterop, RO_INIT_MULTITHREADED,
                RoInitialize, RoUninitialize,
            },
        },
        UI::Accessibility::{
            CUIAutomation8, IUIAutomation2, IUIAutomationElement, IUIAutomationTreeWalker,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GW_OWNER, GWL_EXSTYLE, GetDesktopWindow, GetShellWindow, GetWindow,
            GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
            GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, WS_EX_TOOLWINDOW,
        },
    },
    core::{Interface, PWSTR},
};

use super::{CaptureWindow, PixelRegion, SlideFrame, SlideRegion, validate_frame_dimensions};

const TEAMS_IMAGE: &str = "ms-teams";
const LEGACY_TEAMS_IMAGE: &str = "Teams";
const MAX_FRAME_DRAIN: usize = 8;
const MAX_SPEAKER_NODES: usize = 512;
const MAX_SPEAKER_DEPTH: usize = 24;
const UIA_CONNECTION_TIMEOUT_MS: u32 = 300;
const UIA_TRANSACTION_TIMEOUT_MS: u32 = 400;
const SPEAKER_SCAN_BUDGET: Duration = Duration::from_secs(5);

pub(super) fn speaker_name(target: &CaptureWindow) -> io::Result<Option<String>> {
    if !is_teams_application(target.application_id()) {
        return Ok(None);
    }
    let hwnd = HWND(target.id() as usize as *mut _);
    verify_target(
        hwnd,
        target.process_id(),
        target.application_id(),
        target.title(),
    )?;
    let result = read_speaker_name(hwnd, target.title())?;
    verify_target(
        hwnd,
        target.process_id(),
        target.application_id(),
        target.title(),
    )?;
    Ok(result)
}

fn read_speaker_name(hwnd: HWND, expected_title: &str) -> io::Result<Option<String>> {
    let _apartment = ComApartment::initialize().map_err(win_error)?;
    let automation = unsafe {
        let automation: IUIAutomation2 =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(win_error)?;
        automation
            .SetConnectionTimeout(UIA_CONNECTION_TIMEOUT_MS)
            .map_err(win_error)?;
        automation
            .SetTransactionTimeout(UIA_TRANSACTION_TIMEOUT_MS)
            .map_err(win_error)?;
        automation
    };
    let root = unsafe { automation.ElementFromHandle(hwnd) }.map_err(win_error)?;
    let title = unsafe { root.CurrentName() }.map_err(win_error)?;
    if title != expected_title {
        return Ok(None);
    }
    let walker = unsafe { automation.ControlViewWalker() }.map_err(win_error)?;
    let deadline = Instant::now() + SPEAKER_SCAN_BUDGET;
    let mut names = Vec::new();
    let mut visited = 0usize;
    collect_speaker_names(&root, &walker, 0, deadline, &mut visited, &mut names)?;
    Ok((names.len() == 1).then(|| names.into_iter().next().unwrap()))
}

#[cfg(test)]
pub(super) fn fixture_speaker_name(target: &CaptureWindow) -> io::Result<Option<String>> {
    read_speaker_name(HWND(target.id() as usize as *mut _), target.title())
}

fn collect_speaker_names(
    root: &IUIAutomationElement,
    walker: &IUIAutomationTreeWalker,
    depth: usize,
    deadline: Instant,
    visited: &mut usize,
    names: &mut Vec<String>,
) -> io::Result<()> {
    if Instant::now() >= deadline || *visited >= MAX_SPEAKER_NODES {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "The selected Teams accessibility tree exceeded its scan limit.",
        ));
    }
    *visited += 1;
    let offscreen = unsafe { root.CurrentIsOffscreen() }.map_err(win_error)?;
    if offscreen.as_bool() {
        return Ok(());
    }
    let label = unsafe { root.CurrentName() }.map_err(win_error)?;
    let label = String::from_utf16_lossy(&label);
    if super::is_speaking_label(&label) {
        if let Some(name) = super::parse_speaking_label(&label) {
            names.push(name);
        } else {
            names.resize(2, String::new());
        }
        if names.len() > 1 {
            return Ok(());
        }
    }

    let mut child = match unsafe { walker.GetFirstChildElement(root) } {
        Ok(child) => Some(child),
        Err(error) if error.code() == windows::core::HRESULT(0) => None,
        Err(error) => return Err(win_error(error)),
    };
    if depth >= MAX_SPEAKER_DEPTH && child.is_some() {
        return Err(invalid_data(
            "The selected Teams accessibility tree exceeded its depth limit.",
        ));
    }
    let mut sibling_count = 0;
    while let Some(element) = child {
        if Instant::now() >= deadline || *visited + sibling_count >= MAX_SPEAKER_NODES {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The selected Teams accessibility tree exceeded its scan limit.",
            ));
        }
        sibling_count += 1;
        collect_speaker_names(&element, walker, depth + 1, deadline, visited, names)?;
        if names.len() > 1 {
            return Ok(());
        }
        child = match unsafe { walker.GetNextSiblingElement(&element) } {
            Ok(sibling) => Some(sibling),
            Err(error) if error.code() == windows::core::HRESULT(0) => None,
            Err(error) => return Err(win_error(error)),
        };
    }
    Ok(())
}

struct ComApartment;

impl ComApartment {
    fn initialize() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[repr(transparent)]
#[derive(Clone)]
struct IFramePoolStatics2(windows::core::IUnknown);

unsafe impl Interface for IFramePoolStatics2 {
    type Vtable = IFramePoolStatics2Vtbl;
    const IID: windows::core::GUID =
        windows::core::GUID::from_u128(0x589b103f_6bbc_5df5_a991_02e28b3b66d5);
}

#[repr(C)]
struct IFramePoolStatics2Vtbl {
    base__: windows::core::IInspectable_Vtbl,
    create_free_threaded: unsafe extern "system" fn(
        *mut core::ffi::c_void,
        *mut core::ffi::c_void,
        DirectXPixelFormat,
        i32,
        windows::Graphics::SizeInt32,
        *mut *mut core::ffi::c_void,
    ) -> windows::core::HRESULT,
}

fn create_uncached_frame_pool(
    device: &IDirect3DDevice,
    format: DirectXPixelFormat,
    size: windows::Graphics::SizeInt32,
) -> io::Result<Direct3D11CaptureFramePool> {
    let factory = windows::core::factory::<Direct3D11CaptureFramePool, IFramePoolStatics2>()
        .map_err(win_error)?;
    let mut result = core::ptr::null_mut();
    let hr = unsafe {
        let vtable = Interface::vtable(&factory);
        (vtable.create_free_threaded)(
            Interface::as_raw(&factory),
            Interface::as_raw(device),
            format,
            2,
            size,
            &mut result,
        )
    };
    hr.ok().map_err(win_error)?;
    if result.is_null() {
        return Err(invalid_data("Windows did not create a capture frame pool."));
    }
    Ok(unsafe { Direct3D11CaptureFramePool::from_raw(result) })
}

pub(super) fn list(teams_only: bool) -> io::Result<Vec<CaptureWindow>> {
    struct Enumeration {
        windows: Vec<CaptureWindow>,
        error: Option<io::Error>,
        teams_only: bool,
    }

    unsafe extern "system" fn visit(hwnd: HWND, context: LPARAM) -> windows::core::BOOL {
        let context = unsafe { &mut *(context.0 as *mut Enumeration) };
        match describe_window(hwnd, context.teams_only) {
            Ok(Some(window)) => context.windows.push(window),
            Ok(None) => {}
            Err(error) => context.error = Some(error),
        }
        windows::core::BOOL(1)
    }

    let mut state = Enumeration {
        windows: Vec::new(),
        error: None,
        teams_only,
    };
    unsafe {
        EnumWindows(
            Some(visit),
            LPARAM((&mut state as *mut Enumeration) as isize),
        )
    }
    .map_err(win_error)?;
    if let Some(error) = state.error {
        return Err(error);
    }
    state
        .windows
        .sort_by(|a, b| a.title.cmp(&b.title).then(a.id.cmp(&b.id)));
    Ok(state.windows)
}

pub(super) struct Source {
    hwnd: HWND,
    process_id: u32,
    application_id: String,
    title: String,
    width: u32,
    height: u32,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    closed: std::sync::Arc<AtomicBool>,
    closed_token: i64,
    // WinRT capture objects and the immediate D3D context remain on the worker
    // which initialized their MTA. They must be dropped there as well.
    _not_send: PhantomData<Rc<()>>,
    // Keep COM initialized until every capture and D3D interface has released.
    _apartment: Apartment,
}

impl Source {
    pub(super) fn open(target: &CaptureWindow, cancelled: &AtomicBool) -> io::Result<Self> {
        check_cancelled(cancelled)?;
        let hwnd = HWND(target.id as *mut _);
        verify_target(
            hwnd,
            target.process_id(),
            target.application_id(),
            target.title(),
        )?;
        let apartment = Apartment::new()?;
        check_cancelled(cancelled)?;

        let item_interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(win_error)?;
        let item: GraphicsCaptureItem =
            unsafe { item_interop.CreateForWindow(hwnd).map_err(win_error)? };
        let size = item.Size().map_err(win_error)?;
        let (width, height) = checked_dimensions(size.Width, size.Height)?;

        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(win_error)?;
        }
        let device = device.ok_or_else(|| invalid_data("Direct3D did not provide a device."))?;
        let context =
            context.ok_or_else(|| invalid_data("Direct3D did not provide a device context."))?;
        let dxgi_device: IDXGIDevice = device.cast().map_err(win_error)?;
        let inspectable = unsafe {
            windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice(
                &dxgi_device,
            )
            .map_err(win_error)?
        };
        let capture_device: IDirect3DDevice = inspectable.cast().map_err(win_error)?;
        let pool = create_uncached_frame_pool(
            &capture_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            windows::Graphics::SizeInt32 {
                Width: size.Width,
                Height: size.Height,
            },
        )?;
        let session = pool.CreateCaptureSession(&item).map_err(win_error)?;
        session
            .SetIsCursorCaptureEnabled(false)
            .map_err(win_error)?;

        let closed = std::sync::Arc::new(AtomicBool::new(false));
        let closed_for_event = closed.clone();
        let handler = windows::Foundation::TypedEventHandler::<
            GraphicsCaptureItem,
            windows::core::IInspectable,
        >::new(move |_, _| {
            closed_for_event.store(true, Ordering::Release);
            Ok(())
        });
        let closed_token = item.Closed(&handler).map_err(win_error)?;
        verify_target(
            hwnd,
            target.process_id(),
            target.application_id(),
            target.title(),
        )?;
        check_cancelled(cancelled)?;
        session.StartCapture().map_err(win_error)?;

        Ok(Self {
            hwnd,
            process_id: target.process_id(),
            application_id: target.application_id().to_owned(),
            title: target.title().to_owned(),
            width,
            height,
            device,
            context,
            item,
            pool,
            session,
            closed,
            closed_token,
            _not_send: PhantomData,
            _apartment: apartment,
        })
    }

    pub(super) fn frame(
        &mut self,
        region: Option<SlideRegion>,
        cancelled: &AtomicBool,
    ) -> io::Result<Option<SlideFrame>> {
        check_cancelled(cancelled)?;
        verify_target(
            self.hwnd,
            self.process_id,
            &self.application_id,
            &self.title,
        )?;
        if self.closed.load(Ordering::Acquire) {
            return Err(invalid_data("The selected window was closed."));
        }
        let item_size = self.item.Size().map_err(win_error)?;
        if (item_size.Width, item_size.Height) != (self.width as i32, self.height as i32) {
            return Err(invalid_data(
                "The selected window changed size. Reopen presentation capture to continue.",
            ));
        }

        // WGC may have several queued frames after the UI has been busy. Keep
        // only the newest one, with a cap so a continuously updating window
        // cannot starve the consumer.
        let mut latest: Option<Direct3D11CaptureFrame> = None;
        for _ in 0..MAX_FRAME_DRAIN {
            if let Err(error) = check_cancelled(cancelled) {
                if let Some(frame) = latest.take() {
                    let _ = frame.Close();
                }
                return Err(error);
            }
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    if let Some(previous) = latest.replace(frame) {
                        let _ = previous.Close();
                    }
                }
                Err(error) if is_no_frame(&error) => break,
                Err(error) => {
                    if let Some(frame) = latest.take() {
                        let _ = frame.Close();
                    }
                    return Err(win_error_context("reading a Windows capture frame", error));
                }
            }
        }
        let Some(frame) = latest else {
            check_cancelled(cancelled)?;
            verify_target(
                self.hwnd,
                self.process_id,
                &self.application_id,
                &self.title,
            )?;
            if self.closed.load(Ordering::Acquire) {
                return Err(invalid_data("The selected window was closed."));
            }
            let size = self.item.Size().map_err(win_error)?;
            if (size.Width, size.Height) != (self.width as i32, self.height as i32) {
                return Err(invalid_data(
                    "The selected window changed size. Reopen presentation capture to continue.",
                ));
            }
            return Ok(None);
        };
        let result = self.copy_frame(&frame, region, cancelled);
        let _ = frame.Close();
        result.map(Some)
    }

    fn copy_frame(
        &self,
        frame: &Direct3D11CaptureFrame,
        region: Option<SlideRegion>,
        cancelled: &AtomicBool,
    ) -> io::Result<SlideFrame> {
        check_cancelled(cancelled)?;
        verify_target(
            self.hwnd,
            self.process_id,
            &self.application_id,
            &self.title,
        )?;
        let content = frame.ContentSize().map_err(win_error)?;
        if (content.Width, content.Height) != (self.width as i32, self.height as i32) {
            return Err(invalid_data(
                "The selected window changed size. Reopen presentation capture to continue.",
            ));
        }
        let source_size = (self.width, self.height);
        let crop = match region {
            Some(region) => region.pixels(self.width, self.height)?,
            None => PixelRegion {
                x: 0,
                y: 0,
                width: self.width,
                height: self.height,
            },
        };
        validate_frame_dimensions(crop.width, crop.height)?;
        let surface = frame.Surface().map_err(win_error)?;
        let access: windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess =
            surface.cast().map_err(win_error)?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface().map_err(win_error)? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        if desc.Width != self.width
            || desc.Height != self.height
            || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
        {
            return Err(invalid_data(
                "Windows returned an unexpected capture surface.",
            ));
        }
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: crop.width,
            Height: crop.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        unsafe {
            self.device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .map_err(win_error)?;
        }
        let staging = staging
            .ok_or_else(|| invalid_data("Direct3D could not create the readback surface."))?;
        let box_ = D3D11_BOX {
            left: crop.x,
            top: crop.y,
            front: 0,
            right: crop.x + crop.width,
            bottom: crop.y + crop.height,
            back: 1,
        };
        unsafe {
            self.context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &texture, 0, Some(&box_));
        }
        check_cancelled(cancelled)?;
        verify_target(
            self.hwnd,
            self.process_id,
            &self.application_id,
            &self.title,
        )?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(win_error)?;
        }
        let copied = copy_rows(mapped, crop.width, crop.height);
        unsafe {
            self.context.Unmap(&staging, 0);
        }
        let bgra = copied?;
        let captured_at = instant_from_system_relative_time(
            frame.SystemRelativeTime().map_err(win_error)?.duration,
        )?;
        check_cancelled(cancelled)?;
        verify_target(
            self.hwnd,
            self.process_id,
            &self.application_id,
            &self.title,
        )?;
        Ok(SlideFrame {
            width: crop.width,
            height: crop.height,
            source_size,
            bgra,
            captured_at,
        })
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct Apartment;

impl Apartment {
    fn new() -> io::Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED).map_err(win_error)?;
        }
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            RoUninitialize();
        }
    }
}

fn describe_window(hwnd: HWND, teams_only: bool) -> io::Result<Option<CaptureWindow>> {
    unsafe {
        if !eligible_window(hwnd) {
            return Ok(None);
        }
        let mut process_id = 0;
        if GetWindowThreadProcessId(hwnd, Some(&mut process_id)) == 0 || process_id == 0 {
            return Ok(None);
        }
        if process_id == std::process::id() {
            return Ok(None);
        }
        let Some(application_id) = process_image_stem(process_id) else {
            return Ok(None);
        };
        if teams_only && !is_teams_application(&application_id) {
            return Ok(None);
        }
        let length = GetWindowTextLengthW(hwnd).max(0) as usize;
        if length == 0 {
            return Ok(None);
        }
        let mut title = vec![0u16; length + 1];
        let count = GetWindowTextW(hwnd, &mut title);
        if count <= 0 {
            return Ok(None);
        }
        title.truncate(count as usize);
        let title = OsString::from_wide(&title).to_string_lossy().into_owned();
        if title.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(CaptureWindow {
            id: hwnd.0 as usize as u64,
            process_id,
            title,
            application: application_name(&application_id),
            application_id,
        }))
    }
}

fn verify_target(hwnd: HWND, process_id: u32, application_id: &str, title: &str) -> io::Result<()> {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err(invalid_data("The selected window was closed."));
        }
        if !eligible_window(hwnd) {
            return Err(invalid_data(
                "The selected window is hidden, minimized, or is not an application window.",
            ));
        }
        let mut actual_pid = 0;
        if GetWindowThreadProcessId(hwnd, Some(&mut actual_pid)) == 0 || actual_pid != process_id {
            return Err(invalid_data(
                "The selected window was replaced by another process.",
            ));
        }
        if process_image_stem(process_id)
            .is_none_or(|stem| !stem.eq_ignore_ascii_case(application_id))
        {
            return Err(invalid_data("The selected window changed applications."));
        }
        let title_length = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut current_title = vec![0u16; title_length.saturating_add(1)];
        let count = GetWindowTextW(hwnd, &mut current_title);
        current_title.truncate(count.max(0) as usize);
        if OsString::from_wide(&current_title).to_string_lossy() != title {
            return Err(invalid_data("The selected window was replaced or renamed."));
        }
    }
    Ok(())
}

unsafe fn eligible_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
            || GetWindow(hwnd, GW_OWNER).is_ok()
            || GetShellWindow() == hwnd
            || GetDesktopWindow() == hwnd
        {
            return false;
        }
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW.0 as isize != 0 {
            return false;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_err()
            || cloaked != 0
        {
            return false;
        }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).is_ok() && rect.right > rect.left && rect.bottom > rect.top
    }
}

fn process_image_stem(process_id: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?;
        let mut buffer = vec![0u16; 32768];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        result.ok()?;
        buffer.truncate(length as usize);
        PathBuf::from(OsString::from_wide(&buffer))
            .file_stem()?
            .to_str()
            .map(str::to_owned)
    }
}

fn is_teams_application(application_id: &str) -> bool {
    application_id.eq_ignore_ascii_case(TEAMS_IMAGE)
        || application_id.eq_ignore_ascii_case(LEGACY_TEAMS_IMAGE)
}

fn application_name(application_id: &str) -> String {
    match application_id.to_ascii_lowercase().as_str() {
        "ms-teams" | "teams" => "Microsoft Teams".to_owned(),
        "zoom" | "zoomrooms" => "Zoom".to_owned(),
        "chrome" => "Google Chrome".to_owned(),
        "msedge" => "Microsoft Edge".to_owned(),
        "firefox" => "Firefox".to_owned(),
        "slack" => "Slack".to_owned(),
        _ => application_id.to_owned(),
    }
}

fn checked_dimensions(width: i32, height: i32) -> io::Result<(u32, u32)> {
    let (width, height) = (
        u32::try_from(width)
            .map_err(|_| invalid_data("The selected window has invalid dimensions."))?,
        u32::try_from(height)
            .map_err(|_| invalid_data("The selected window has invalid dimensions."))?,
    );
    validate_frame_dimensions(width, height)?;
    Ok((width, height))
}

fn copy_rows(mapped: D3D11_MAPPED_SUBRESOURCE, width: u32, height: u32) -> io::Result<Vec<u8>> {
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .ok_or_else(|| invalid_data("The capture row is too large."))?;
    if mapped.pData.is_null() || (mapped.RowPitch as usize) < row_bytes {
        return Err(invalid_data(
            "Direct3D returned an invalid readback buffer.",
        ));
    }
    let size = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| invalid_data("The capture image is too large."))?;
    let mut pixels = vec![0u8; size];
    for row in 0..height as usize {
        let source = unsafe {
            std::slice::from_raw_parts(
                mapped
                    .pData
                    .cast::<u8>()
                    .add(row * mapped.RowPitch as usize),
                row_bytes,
            )
        };
        pixels[row * row_bytes..(row + 1) * row_bytes].copy_from_slice(source);
    }
    Ok(pixels)
}

fn instant_from_system_relative_time(ticks: i64) -> io::Result<Instant> {
    if ticks <= 0 {
        return Err(invalid_data(
            "Windows returned an invalid capture timestamp.",
        ));
    }
    let mut counter = 0i64;
    let mut frequency = 0i64;
    unsafe {
        QueryPerformanceCounter(&mut counter).map_err(win_error)?;
        QueryPerformanceFrequency(&mut frequency).map_err(win_error)?;
    }
    if counter <= 0 || frequency <= 0 {
        return Err(invalid_data(
            "Windows did not provide a valid performance clock.",
        ));
    }
    let now_ticks = (counter as i128)
        .checked_mul(10_000_000)
        .ok_or_else(|| invalid_data("Windows performance clock overflowed."))?
        / frequency as i128;
    let age = now_ticks.saturating_sub(ticks as i128);
    let age_ns = age
        .checked_mul(100)
        .and_then(|v| u64::try_from(v).ok())
        .ok_or_else(|| {
            invalid_data("The capture timestamp is outside the supported clock range.")
        })?;
    Instant::now()
        .checked_sub(Duration::from_nanos(age_ns))
        .ok_or_else(|| {
            invalid_data("The capture timestamp predates the supported monotonic clock range.")
        })
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Presentation capture was cancelled.",
        ))
    } else {
        Ok(())
    }
}

fn is_no_frame(error: &windows::core::Error) -> bool {
    // The pinned windows-rs projection maps a successful HRESULT paired with
    // a null WinRT frame into Error(HRESULT(0)); WGC uses that result before
    // the first frame, in addition to E_PENDING on some Windows versions.
    error.code() == windows::core::HRESULT(0)
        || error.code() == windows::core::HRESULT(0x8000_000A_u32 as i32)
}

fn win_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn win_error_context(context: &str, error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{context}: {error}"))
}
fn invalid_data(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readback_copy_removes_d3d_row_padding() {
        // Two 1-pixel rows with an 8-byte GPU row pitch and 4-byte pixels.
        let padded = [1u8, 2, 3, 4, 90, 91, 92, 93, 5, 6, 7, 8, 94, 95, 96, 97];
        let mapped = D3D11_MAPPED_SUBRESOURCE {
            pData: padded.as_ptr() as *mut _,
            RowPitch: 8,
            DepthPitch: 16,
        };
        assert_eq!(copy_rows(mapped, 1, 2).unwrap(), [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn readback_copy_rejects_null_or_short_rows() {
        let null = D3D11_MAPPED_SUBRESOURCE {
            pData: core::ptr::null_mut(),
            RowPitch: 4,
            DepthPitch: 4,
        };
        assert!(copy_rows(null, 1, 1).is_err());
        let byte = 0u8;
        let short = D3D11_MAPPED_SUBRESOURCE {
            pData: &byte as *const _ as *mut _,
            RowPitch: 3,
            DepthPitch: 3,
        };
        assert!(copy_rows(short, 1, 1).is_err());
    }

    #[test]
    fn no_frame_projection_accepts_s_ok_null_and_e_pending_only() {
        assert!(is_no_frame(&windows::core::Error::from(
            windows::core::HRESULT(0)
        )));
        assert!(is_no_frame(&windows::core::Error::from(
            windows::core::HRESULT(0x8000_000A_u32 as i32,)
        )));
        assert!(!is_no_frame(&windows::core::Error::from(
            windows::core::HRESULT(0x8000_4005_u32 as i32,)
        )));
    }
}
