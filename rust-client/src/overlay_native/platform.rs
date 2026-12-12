//! Native windows and input regions for the shared desktop overlay.
use eframe::egui::{self, Rect};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::{monitor::MonitorHandle, window::Window};

#[cfg(target_os = "linux")]
fn software_threads() -> &'static str {
    match std::thread::available_parallelism().map_or(4, usize::from) {
        0..=4 => "4",
        5 => "5",
        6 => "6",
        7 => "7",
        _ => "8",
    }
}

#[cfg(target_os = "linux")]
fn software_environment() -> std::io::Result<[(&'static str, &'static str); 5]> {
    let mesa = [
        "/usr/share/glvnd/egl_vendor.d/50_mesa.json",
        "/usr/local/share/glvnd/egl_vendor.d/50_mesa.json",
        "/etc/glvnd/egl_vendor.d/50_mesa.json",
    ]
    .into_iter()
    .find(|path| {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|manifest| {
                manifest["ICD"]["library_path"]
                    .as_str()
                    .is_some_and(|library| {
                        std::path::Path::new(library)
                            .file_name()
                            .is_some_and(|name| {
                                name.to_string_lossy().starts_with("libEGL_mesa.so")
                            })
                    })
            })
    })
    .ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Mesa software rendering is unavailable.",
        )
    })?;
    Ok([
        ("LIBGL_ALWAYS_SOFTWARE", "1"),
        ("__GLX_VENDOR_LIBRARY_NAME", "mesa"),
        ("GALLIUM_DRIVER", "llvmpipe"),
        ("LP_NUM_THREADS", software_threads()),
        ("__EGL_VENDOR_LIBRARY_FILENAMES", mesa),
    ])
}

pub(crate) fn configure_overlay_command(
    command: &mut std::process::Command,
) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    command
        .env_remove("WAYLAND_DISPLAY")
        .envs(software_environment()?);
    #[cfg(windows)]
    let _ = command;
    Ok(())
}

#[cfg(target_os = "linux")]
fn validate_software_environment() -> Result<(), Box<dyn std::error::Error + Send + Sync>>
{
    if software_environment()?
        .into_iter()
        .any(|(key, value)| std::env::var(key).as_deref() != Ok(value))
    {
        return Err(
            "The floating window requires software rendering. Reopen it from the application."
                .into(),
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn configure_native_options(
    mut options: eframe::NativeOptions,
) -> eframe::Result<eframe::NativeOptions> {
    validate_software_environment().map_err(eframe::Error::AppCreation)?;
    // Use XWayland for overlay positioning and stacking. The main window can
    // keep using native Wayland.
    use winit::platform::x11::EventLoopBuilderExtX11;
    options.event_loop_builder = Some(Box::new(|builder| {
        builder.with_x11();
    }));
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup
    {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::GL;
    }
    Ok(options)
}

#[cfg(windows)]
pub(super) fn configure_native_options(
    options: eframe::NativeOptions,
) -> eframe::Result<eframe::NativeOptions> {
    Ok(crate::configure_transparent_wgpu(
        options,
        crate::window_backdrop::WindowBackdrop::Transparent,
    ))
}

pub(super) fn prepare_overlay_window(
    context: &eframe::CreationContext<'_>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(target_os = "linux")]
    {
        let renderer = context
            .wgpu_render_state
            .as_ref()
            .ok_or("Avatar rendering is unavailable.")?
            .adapter
            .get_info();
        if !renderer.name.to_ascii_lowercase().contains("llvmpipe") {
            return Err("Software rendering is unavailable.".into());
        }
        log::info!("Floating window software renderer: {}", renderer.name);
    }
    #[cfg(windows)]
    crate::window_backdrop::apply(
        context,
        crate::window_backdrop::WindowBackdrop::Transparent,
    )?;
    Ok(())
}

#[cfg(windows)]
pub(super) fn prepare_transparent_viewport(title: &str) -> Result<(), String> {
    Platform::for_viewport(title)?.enable_per_pixel();
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn prepare_transparent_viewport(_: &str) -> Result<(), String> {
    Ok(())
}

pub(super) fn prepare_annotation_viewport(title: &str) -> Result<(), String> {
    let platform = Platform::for_viewport(title)?;
    #[cfg(target_os = "linux")]
    {
        use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt};
        // A reparenting WM may give even an input-transparent client a
        // full-monitor input frame. Keep this passive surface unmanaged.
        platform
            .connection
            .change_window_attributes(
                platform.window,
                &ChangeWindowAttributesAux::new().override_redirect(1),
            )
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| e.to_string())?;
        platform.apply(&[])?;
    }
    #[cfg(windows)]
    {
        platform.enable_per_pixel();
        platform.exclude_from_capture();
    }
    Ok(())
}

fn monitor_bounds(monitor: MonitorHandle) -> Rect {
    let position = monitor.position();
    let size = monitor.size();
    Rect::from_min_size(
        egui::pos2(position.x as f32, position.y as f32),
        egui::vec2(size.width as f32, size.height as f32),
    )
}

pub(super) fn monitor_for_region(window: &Window, region: Rect) -> Option<Rect> {
    let overlap = |monitor: &Rect| {
        let intersection = monitor.intersect(region);
        if intersection.is_positive() {
            intersection.area()
        } else {
            0.0
        }
    };
    let center = region.center();
    window.available_monitors().map(monitor_bounds).max_by(|a, b| {
        overlap(a).total_cmp(&overlap(b)).then_with(|| {
            b.distance_sq_to_pos(center)
                .total_cmp(&a.distance_sq_to_pos(center))
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct InputRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

pub(super) struct InputRegion {
    platform: Platform,
    rectangles: Vec<InputRect>,
    cached_work_area: std::cell::Cell<Option<(std::time::Instant, Rect)>>,
}

impl InputRegion {
    pub fn new(window: &Window) -> Result<Self, String> {
        Ok(Self {
            platform: Platform::new(window)?,
            rectangles: Vec::new(),
            cached_work_area: std::cell::Cell::new(None),
        })
    }

    /// Immediate viewports do not expose their winit window. Resolve our own
    /// named window once, then keep using the native input mask as it resizes.
    pub fn for_viewport(title: &str) -> Result<Self, String> {
        let platform = Platform::for_viewport(title)?;
        #[cfg(windows)]
        platform.enable_per_pixel();
        Ok(Self {
            platform,
            rectangles: Vec::new(),
            cached_work_area: std::cell::Cell::new(None),
        })
    }

    pub fn exclude_from_capture(&self) {
        #[cfg(windows)]
        self.platform.exclude_from_capture();
    }

    pub fn set_window_rect(&self, rect: Rect) {
        #[cfg(windows)]
        self.platform.set_window_rect(rect);
        #[cfg(target_os = "linux")]
        let _ = rect;
    }

    pub fn update(&mut self, regions: &[(Rect, f32)], scale: f32) -> Result<(), String> {
        let mut rectangles = Vec::new();
        for &(rect, radius) in regions {
            if !rect.is_positive() || !rect.is_finite() {
                continue;
            }
            let rect = rect * scale;
            let x = rect.left().ceil() as i32;
            let y = rect.top().ceil() as i32;
            let width = (rect.right().floor() as i32 - x).max(0) as u32;
            let height = (rect.bottom().floor() as i32 - y).max(0) as u32;
            let radius = (radius * scale).ceil().max(0.0) as u32;
            let radius = radius.min(width / 2).min(height / 2);
            // Matching rounded corners leave even the tiny transparent corners
            // click-through, without sampling pixels from the GPU.
            for row in 0..radius {
                let dy = radius as f32 - row as f32 - 0.5;
                let inset =
                    (radius as f32 - ((radius * radius) as f32 - dy * dy).sqrt()).ceil() as u32;
                for y in [y + row as i32, y + height as i32 - row as i32 - 1] {
                    rectangles.push(InputRect {
                        x: x + inset as i32,
                        y,
                        width: width.saturating_sub(inset * 2),
                        height: 1,
                    });
                }
            }
            if height > radius * 2 {
                rectangles.push(InputRect {
                    x,
                    y: y + radius as i32,
                    width,
                    height: height - radius * 2,
                });
            }
        }
        rectangles.retain(|rect| rect.width > 0 && rect.height > 0);
        if rectangles != self.rectangles {
            self.platform.apply(&rectangles)?;
            self.rectangles = rectangles;
        }
        Ok(())
    }

    pub fn pointer_position(&self, window: &Window, scale: f32) -> Option<egui::Pos2> {
        let origin = window.inner_position().ok()?;
        self.pointer_position_at(origin, scale)
    }

    pub fn pointer_position_at(
        &self,
        origin: winit::dpi::PhysicalPosition<i32>,
        scale: f32,
    ) -> Option<egui::Pos2> {
        self.platform.pointer_position().map(|point| {
            egui::pos2(
                (point.x - origin.x as f32) / scale,
                (point.y - origin.y as f32) / scale,
            )
        })
    }

    pub fn work_area(&self, window: &Window) -> Rect {
        let now = std::time::Instant::now();
        if let Some((at, rect)) = self.cached_work_area.get()
            && now.duration_since(at) < std::time::Duration::from_secs(2)
        {
            return rect;
        }
        let monitor = window
            .current_monitor()
            .or_else(|| window.available_monitors().next());
        let monitor = monitor
            .map(monitor_bounds)
            .unwrap_or(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1920.0, 1080.0),
            ));
        let resolved = self
            .platform
            .work_area()
            .map(|work| monitor.intersect(work))
            .filter(Rect::is_positive)
            .unwrap_or(monitor);
        self.cached_work_area.set(Some((now, resolved)));
        resolved
    }
}

#[cfg(target_os = "linux")]
struct Platform {
    connection: x11rb::rust_connection::RustConnection,
    window: u32,
    root: u32,
    current_desktop_atom: u32,
    workarea_atom: u32,
}

#[cfg(target_os = "linux")]
impl Platform {
    fn intern_workarea_atoms(connection: &x11rb::rust_connection::RustConnection) -> (u32, u32) {
        use x11rb::protocol::xproto::ConnectionExt;
        let intern = |name: &[u8]| {
            connection
                .intern_atom(false, name)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .map_or(0, |reply| reply.atom)
        };
        (intern(b"_NET_CURRENT_DESKTOP"), intern(b"_NET_WORKAREA"))
    }

    fn pointer_position(&self) -> Option<egui::Pos2> {
        use x11rb::protocol::xproto::ConnectionExt;
        let pointer = self
            .connection
            .query_pointer(self.root)
            .ok()?
            .reply()
            .ok()?;
        pointer
            .same_screen
            .then(|| egui::pos2(pointer.root_x as f32, pointer.root_y as f32))
    }

    fn new(window: &Window) -> Result<Self, String> {
        use x11rb::connection::Connection;
        let window = match window
            .window_handle()
            .map_err(|error| error.to_string())?
            .as_raw()
        {
            RawWindowHandle::Xlib(handle) => handle.window as u32,
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return Err("Floating windows require an X11 or XWayland display.".into()),
        };
        let (connection, screen) = x11rb::connect(None).map_err(|error| error.to_string())?;
        let root = connection.setup().roots[screen].root;
        let (current_desktop_atom, workarea_atom) = Self::intern_workarea_atoms(&connection);
        Ok(Self {
            connection,
            window,
            root,
            current_desktop_atom,
            workarea_atom,
        })
    }

    fn for_viewport(title: &str) -> Result<Self, String> {
        use x11rb::{
            connection::Connection,
            protocol::xproto::{AtomEnum, ConnectionExt},
        };
        let find = || -> Result<Self, Box<dyn std::error::Error>> {
            let (connection, screen) = x11rb::connect(None)?;
            let root = connection.setup().roots[screen].root;
            let atom = |name: &[u8]| -> Result<_, Box<dyn std::error::Error>> {
                Ok(connection.intern_atom(false, name)?.reply()?.atom)
            };
            let clients = atom(b"_NET_CLIENT_LIST")?;
            let pid = atom(b"_NET_WM_PID")?;
            let name = atom(b"_NET_WM_NAME")?;
            // Hidden windows are still direct children; mapped windows may
            // have been reparented by the window manager.
            let mut windows = connection.query_tree(root)?.reply()?.children;
            let managed = connection
                .get_property(false, root, clients, AtomEnum::WINDOW, 0, u32::MAX)?
                .reply()?;
            windows.extend(managed.value32().into_iter().flatten());
            for window in windows {
                let Ok(owner) = connection
                    .get_property(false, window, pid, AtomEnum::CARDINAL, 0, 1)?
                    .reply()
                else {
                    continue;
                };
                if owner.value32().and_then(|mut values| values.next()) != Some(std::process::id())
                {
                    continue;
                }
                let title_bytes = connection
                    .get_property(false, window, name, AtomEnum::ANY, 0, 256)?
                    .reply()?;
                if title_bytes.value == title.as_bytes() {
                    let (current_desktop_atom, workarea_atom) =
                        Self::intern_workarea_atoms(&connection);
                    return Ok(Self {
                        connection,
                        window,
                        root,
                        current_desktop_atom,
                        workarea_atom,
                    });
                }
            }
            Err(format!("Floating window '{title}' is unavailable").into())
        };
        find().map_err(|error| error.to_string())
    }

    fn apply(&self, rectangles: &[InputRect]) -> Result<(), String> {
        use x11rb::{
            connection::Connection,
            protocol::{
                shape::{ConnectionExt, SK, SO},
                xproto::{ClipOrdering, Rectangle},
            },
        };
        let rectangles: Vec<_> = rectangles
            .iter()
            .map(|rect| Rectangle {
                x: rect.x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                y: rect.y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                width: rect.width.min(u16::MAX as u32) as u16,
                height: rect.height.min(u16::MAX as u32) as u16,
            })
            .collect();
        self.connection
            .shape_rectangles(
                SO::SET,
                SK::INPUT,
                ClipOrdering::UNSORTED,
                self.window,
                0,
                0,
                &rectangles,
            )
            .map_err(|error| error.to_string())?
            .check()
            .map_err(|error| error.to_string())?;
        self.connection.flush().map_err(|error| error.to_string())
    }

    fn work_area(&self) -> Option<Rect> {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
        if self.current_desktop_atom == 0 || self.workarea_atom == 0 {
            return None;
        }
        let read = |atom: u32, offset: u32, count: u32| {
            let reply = self
                .connection
                .get_property(false, self.root, atom, AtomEnum::CARDINAL, offset, count)
                .ok()?
                .reply()
                .ok()?;
            Some(reply.value32()?.collect::<Vec<_>>())
        };
        let desktop = read(self.current_desktop_atom, 0, 1)?.first().copied()?;
        let work = read(self.workarea_atom, desktop * 4, 4)?;
        let [x, y, width, height] = work.as_slice() else {
            return None;
        };
        Some(Rect::from_min_size(
            egui::pos2(*x as i32 as f32, *y as i32 as f32),
            egui::vec2(*width as f32, *height as f32),
        ))
    }
}

#[cfg(windows)]
struct Platform(windows::Win32::Foundation::HWND);

#[cfg(windows)]
impl Platform {
    fn for_viewport(title: &str) -> Result<Self, String> {
        use windows::{
            Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId},
            core::PCWSTR,
        };
        let wide_title: Vec<_> = title.encode_utf16().chain(Some(0)).collect();
        let mut previous = None;
        unsafe {
            while let Ok(window) =
                FindWindowExW(None, previous, PCWSTR::null(), PCWSTR(wide_title.as_ptr()))
            {
                let mut pid = 0;
                GetWindowThreadProcessId(window, Some(&mut pid));
                if pid == std::process::id() {
                    return Ok(Self(window));
                }
                previous = Some(window);
            }
        }
        Err(format!("Floating window '{title}' is unavailable"))
    }

    fn enable_per_pixel(&self) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_NOREDIRECTIONBITMAP,
        };
        unsafe {
            let style = GetWindowLongPtrW(self.0, GWL_EXSTYLE);
            SetWindowLongPtrW(
                self.0,
                GWL_EXSTYLE,
                style | WS_EX_NOREDIRECTIONBITMAP.0 as isize,
            );
        }
    }

    fn exclude_from_capture(&self) {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
        };
        unsafe {
            let _ = SetWindowDisplayAffinity(self.0, WDA_EXCLUDEFROMCAPTURE);
        }
    }

    fn pointer_position(&self) -> Option<egui::Pos2> {
        use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
        let mut point = POINT::default();
        unsafe {
            GetCursorPos(&mut point).ok()?;
        }
        Some(egui::pos2(point.x as f32, point.y as f32))
    }

    fn new(window: &Window) -> Result<Self, String> {
        match window
            .window_handle()
            .map_err(|error| error.to_string())?
            .as_raw()
        {
            RawWindowHandle::Win32(handle) => Ok(Self(windows::Win32::Foundation::HWND(
                handle.hwnd.get() as *mut _,
            ))),
            _ => Err("Unable to open the floating window.".into()),
        }
    }

    fn apply(&self, rectangles: &[InputRect]) -> Result<(), String> {
        use windows::Win32::Graphics::Gdi::{
            CombineRgn, CreateRectRgn, DeleteObject, RGN_ERROR, RGN_OR, SetWindowRgn,
        };
        unsafe {
            let combined = CreateRectRgn(0, 0, 0, 0);
            if combined.0.is_null() {
                return Err(windows::core::Error::from_win32().to_string());
            }
            for rect in rectangles {
                let part = CreateRectRgn(
                    rect.x,
                    rect.y,
                    rect.x + rect.width as i32,
                    rect.y + rect.height as i32,
                );
                let result = CombineRgn(Some(combined), Some(combined), Some(part), RGN_OR);
                let _ = DeleteObject(part.into());
                if result == RGN_ERROR {
                    let _ = DeleteObject(combined.into());
                    return Err(windows::core::Error::from_win32().to_string());
                }
            }
            // Windows owns the region after success. The excluded pixels are
            // outside the window, so clicks reach applications in other processes.
            if SetWindowRgn(self.0, Some(combined), true) == 0 {
                let _ = DeleteObject(combined.into());
                return Err(windows::core::Error::from_win32().to_string());
            }
        }
        Ok(())
    }

    fn set_window_rect(&self, rect: Rect) {
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos,
        };
        let x = rect.left().round() as i32;
        let y = rect.top().round() as i32;
        let w = rect.width().round().max(1.0) as i32;
        let h = rect.height().round().max(1.0) as i32;
        unsafe {
            let _ = SetWindowPos(
                self.0,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn work_area(&self) -> Option<Rect> {
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        };
        unsafe {
            let monitor = MonitorFromWindow(self.0, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(monitor, &mut info).ok().ok()?;
            let rect = info.rcWork;
            Some(Rect::from_min_max(
                egui::pos2(rect.left as f32, rect.top as f32),
                egui::pos2(rect.right as f32, rect.bottom as f32),
            ))
        }
    }
}
