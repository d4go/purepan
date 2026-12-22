//! 跨平台原生窗口帧读取与设置:用于大框缩小到进度悬浮条时逐帧驱动窗口 bounds。

use gpui_kit::{Bounds, Pixels, Window};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Frame {
    pub fn lerp(self, to: &Frame, t: f32) -> Frame {
        let t = t as f64;
        Frame {
            x: self.x + (to.x - self.x) * t,
            y: self.y + (to.y - self.y) * t,
            w: self.w + (to.w - self.w) * t,
            h: self.h + (to.h - self.h) * t,
        }
    }

    pub fn approx_eq(&self, other: &Frame) -> bool {
        (self.x - other.x).abs() < 0.5
            && (self.y - other.y).abs() < 0.5
            && (self.w - other.w).abs() < 0.5
            && (self.h - other.h).abs() < 0.5
    }
}

pub use platform::NativeHandle;

pub fn handle(window: &Window) -> Option<NativeHandle> {
    platform::handle(window)
}

pub fn capture(window: &Window) -> Option<Frame> {
    platform::capture(window)
}

pub fn set_frame(handle: &NativeHandle, frame: Frame) {
    platform::set_frame(handle, frame);
}

/// 由起点原生帧与 GPUI 逻辑坐标差推算目标原生帧。
/// `scale` 为逻辑像素到原生单位的比例(macOS 为 1,Windows/X11 为显示器缩放)。
pub fn target_frame(
    from: Frame,
    start_bounds: Bounds<Pixels>,
    target_bounds: Bounds<Pixels>,
    scale: f32,
) -> Frame {
    platform::target_frame(from, start_bounds, target_bounds, scale)
}

/// 隐藏主窗口(从任务栏/Dock 移除),保留进程与托盘常驻。
pub fn hide(window: &Window) -> bool {
    #[cfg(target_os = "windows")]
    {
        return platform::set_visible(window, false);
    }
    #[cfg(target_os = "macos")]
    {
        return platform::set_visible(window, false);
    }
    #[cfg(target_os = "linux")]
    {
        return platform::set_mapped(window, false);
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = window;
        false
    }
}

/// 显示被隐藏的主窗口。
pub fn show(window: &Window) -> bool {
    #[cfg(target_os = "windows")]
    {
        return platform::set_visible(window, true);
    }
    #[cfg(target_os = "macos")]
    {
        return platform::set_visible(window, true);
    }
    #[cfg(target_os = "linux")]
    {
        return platform::set_mapped(window, true);
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = window;
        false
    }
}

/// 开始拖动窗口:Windows 通过系统非客户区拖动循环,其余平台走 GPUI 原生实现。
pub fn begin_move(window: &Window) -> bool {
    #[cfg(target_os = "windows")]
    {
        platform::begin_move(window)
    }
    #[cfg(not(target_os = "windows"))]
    {
        window.start_window_move();
        true
    }
}

/// 悬浮条窗口打开后的平台收尾(macOS 需跨应用/跨桌面保持可见)。
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn after_popup_open(_window: &Window) {}

#[cfg(target_os = "windows")]
pub use platform::after_popup_open;

#[cfg(target_os = "macos")]
pub fn after_popup_open(window: &Window) {
    platform::with_window(window, |native| {
        if let Some(content) = native.contentView() {
            content.setWantsLayer(true);
            if let Some(layer) = content.layer() {
                layer.setCornerRadius(12.0);
                layer.setMasksToBounds(true);
            }
        }
        native.setHidesOnDeactivate(false);
        native.setHasShadow(false);
        native.orderFrontRegardless();
    });
}

/// 恢复最小化的主窗口(macOS 需要显式 deminiaturize)。
#[cfg(not(target_os = "macos"))]
pub fn deminiaturize(_window: &Window) {}

#[cfg(target_os = "macos")]
pub fn deminiaturize(window: &Window) {
    platform::with_window(window, |native| native.deminiaturize(None));
}

#[cfg(target_os = "macos")]
pub fn is_minimized(window: &Window) -> Option<bool> {
    platform::with_window(window, |native| native.isMiniaturized())
}

#[cfg(not(target_os = "macos"))]
pub fn is_minimized(_window: &Window) -> Option<bool> {
    None
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::c_void;

    use gpui_kit::{Bounds, Pixels, Window};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetWindowRect, HTCAPTION, IsWindowVisible, PostMessageW, SW_HIDE, SW_SHOW,
        SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPos, ShowWindowAsync,
        WM_NCLBUTTONDOWN,
    };

    use super::Frame;

    #[derive(Clone, Copy)]
    pub struct NativeHandle {
        hwnd: isize,
    }

    fn hwnd(window: &Window) -> Option<HWND> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as *mut c_void),
            _ => None,
        }
    }

    pub fn handle(window: &Window) -> Option<NativeHandle> {
        let raw = HasWindowHandle::window_handle(window).ok()?;
        match raw.as_raw() {
            RawWindowHandle::Win32(handle) => Some(NativeHandle {
                hwnd: handle.hwnd.get(),
            }),
            _ => None,
        }
    }

    pub fn after_popup_open(window: &Window) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GWL_STYLE, GetWindowLongW, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SetWindowLongW,
            WS_CAPTION, WS_POPUP,
        };

        let Some(hwnd) = hwnd(window) else {
            return;
        };
        // GPUI 以零样式创建悬浮窗，Win32 会为普通顶层窗口补上标题栏和边框。
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let popup = (style & !WS_CAPTION) | WS_POPUP;
            if style != popup {
                SetWindowLongW(hwnd, GWL_STYLE, popup as i32);
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    pub fn set_visible(window: &Window, visible: bool) -> bool {
        let Some(hwnd) = hwnd(window) else {
            return false;
        };
        if visible {
            // 已可见(含仅最小化的窗口)交给 activate_window 处理,不干扰任务栏还原。
            if unsafe { IsWindowVisible(hwnd) } != 0 {
                return true;
            }
            unsafe {
                ShowWindowAsync(hwnd, SW_SHOW);
            }
        } else {
            unsafe {
                ShowWindowAsync(hwnd, SW_HIDE);
            }
        }
        true
    }

    pub fn capture(window: &Window) -> Option<Frame> {
        let hwnd = hwnd(window)?;
        let mut rect = RECT::default();
        let ok = unsafe { GetWindowRect(hwnd, &mut rect) };
        if ok == 0 {
            return None;
        }
        Some(Frame {
            x: rect.left as f64,
            y: rect.top as f64,
            w: (rect.right - rect.left) as f64,
            h: (rect.bottom - rect.top) as f64,
        })
    }

    pub fn begin_move(window: &Window) -> bool {
        let Some(hwnd) = hwnd(window) else {
            return false;
        };
        let mut point = POINT::default();
        unsafe {
            if GetCursorPos(&mut point) == 0 {
                return false;
            }
            ReleaseCapture();
            // WM_NCLBUTTONDOWN 的 lParam 为屏幕坐标
            let lparam = (((point.y as u16) as usize) << 16) | ((point.x as u16) as usize);
            PostMessageW(
                hwnd,
                WM_NCLBUTTONDOWN,
                HTCAPTION as WPARAM,
                lparam as LPARAM,
            ) != 0
        }
    }

    pub fn set_frame(handle: &NativeHandle, frame: Frame) {
        let hwnd = handle.hwnd as HWND;
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                frame.x.round() as i32,
                frame.y.round() as i32,
                frame.w.round() as i32,
                frame.h.round() as i32,
                flags,
            );
        }
    }

    pub fn target_frame(
        from: Frame,
        start_bounds: Bounds<Pixels>,
        target_bounds: Bounds<Pixels>,
        scale: f32,
    ) -> Frame {
        let dx = f32::from(target_bounds.origin.x - start_bounds.origin.x) * scale;
        let dy = f32::from(target_bounds.origin.y - start_bounds.origin.y) * scale;
        let w = f32::from(target_bounds.size.width) * scale;
        let h = f32::from(target_bounds.size.height) * scale;
        Frame {
            x: from.x + dx as f64,
            y: from.y + dy as f64,
            w: w as f64,
            h: h as f64,
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use gpui_kit::{Bounds, Pixels, Window};
    use objc2_app_kit::{NSView, NSWindow};
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::Frame;

    #[derive(Clone, Copy)]
    pub struct NativeHandle {
        window: usize,
    }

    pub(super) fn with_window<T>(
        window: &Window,
        action: impl FnOnce(&NSWindow) -> T,
    ) -> Option<T> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return None;
        };
        // GPUI 在主线程提供有效的内容视图，借用不超过窗口句柄的生命周期。
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        view.window().as_deref().map(action)
    }

    fn native_window(handle: &NativeHandle) -> &'static NSWindow {
        unsafe { &*(handle.window as *const NSWindow) }
    }

    pub fn handle(window: &Window) -> Option<NativeHandle> {
        with_window(window, |native| NativeHandle {
            window: native as *const NSWindow as usize,
        })
    }

    pub fn set_visible(window: &Window, visible: bool) -> bool {
        with_window(window, |native| {
            if !visible {
                native.orderOut(None);
            } else if !native.isVisible() {
                native.makeKeyAndOrderFront(None);
            }
            true
        })
        .unwrap_or(false)
    }

    pub fn capture(window: &Window) -> Option<Frame> {
        with_window(window, |native| {
            let rect = native.frame();
            Frame {
                x: rect.origin.x,
                y: rect.origin.y,
                w: rect.size.width,
                h: rect.size.height,
            }
        })
    }

    pub fn set_frame(handle: &NativeHandle, frame: Frame) {
        let rect = NSRect::new(
            NSPoint::new(frame.x, frame.y),
            NSSize::new(frame.w, frame.h),
        );
        native_window(handle).setFrame_display(rect, true);
    }

    pub fn target_frame(
        from: Frame,
        start_bounds: Bounds<Pixels>,
        target_bounds: Bounds<Pixels>,
        _scale: f32,
    ) -> Frame {
        let dx = f32::from(target_bounds.origin.x - start_bounds.origin.x) as f64;
        let dy = f32::from(target_bounds.origin.y - start_bounds.origin.y) as f64;
        let w = f32::from(target_bounds.size.width) as f64;
        let h = f32::from(target_bounds.size.height) as f64;
        // AppKit 坐标系原点在左下角:GPUI 向下移动对应原生 y 减小。
        Frame {
            x: from.x + dx,
            y: from.y + from.h - dy - h,
            w,
            h,
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::rc::Rc;

    use gpui_kit::{Bounds, Pixels, Window};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt as _, Window as XWindow};
    use x11rb::rust_connection::RustConnection;

    use super::Frame;

    #[derive(Clone)]
    pub struct NativeHandle {
        window: XWindow,
        conn: Rc<RustConnection>,
    }

    fn window_id(window: &Window) -> Option<XWindow> {
        let raw = HasWindowHandle::window_handle(window).ok()?;
        match raw.as_raw() {
            RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
            RawWindowHandle::Xlib(handle) => Some(handle.window as u32),
            _ => None,
        }
    }

    pub fn handle(window: &Window) -> Option<NativeHandle> {
        let window = window_id(window)?;
        let (conn, _) = x11rb::connect(None).ok()?;
        Some(NativeHandle {
            window,
            conn: Rc::new(conn),
        })
    }

    pub fn set_mapped(window: &Window, mapped: bool) -> bool {
        let Some(handle) = handle(window) else {
            return false;
        };
        let result = if mapped {
            handle.conn.map_window(handle.window)
        } else {
            handle.conn.unmap_window(handle.window)
        };
        if result.is_ok() {
            let _ = handle.conn.flush();
            true
        } else {
            false
        }
    }

    pub fn capture(window: &Window) -> Option<Frame> {
        let handle = handle(window)?;
        let root = handle.conn.setup().roots.first()?.root;
        let geometry = handle.conn.get_geometry(handle.window).ok()?.reply().ok()?;
        let translated = handle
            .conn
            .translate_coordinates(handle.window, root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        Some(Frame {
            x: i32::from(translated.dst_x) as f64,
            y: i32::from(translated.dst_y) as f64,
            w: f64::from(geometry.width),
            h: f64::from(geometry.height),
        })
    }

    pub fn set_frame(handle: &NativeHandle, frame: Frame) {
        let aux = ConfigureWindowAux::new()
            .x(frame.x.round() as i32)
            .y(frame.y.round() as i32)
            .width(frame.w.max(1.0).round() as u32)
            .height(frame.h.max(1.0).round() as u32);
        let _ = handle.conn.configure_window(handle.window, &aux);
        let _ = handle.conn.flush();
    }

    pub fn target_frame(
        from: Frame,
        start_bounds: Bounds<Pixels>,
        target_bounds: Bounds<Pixels>,
        scale: f32,
    ) -> Frame {
        let dx = f32::from(target_bounds.origin.x - start_bounds.origin.x) * scale;
        let dy = f32::from(target_bounds.origin.y - start_bounds.origin.y) * scale;
        let w = f32::from(target_bounds.size.width) * scale;
        let h = f32::from(target_bounds.size.height) * scale;
        Frame {
            x: from.x + dx as f64,
            y: from.y + dy as f64,
            w: w as f64,
            h: h as f64,
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod platform {
    use gpui_kit::{Bounds, Pixels, Window};

    use super::Frame;

    #[derive(Clone, Copy)]
    pub struct NativeHandle;

    pub fn handle(_window: &Window) -> Option<NativeHandle> {
        None
    }

    pub fn capture(_window: &Window) -> Option<Frame> {
        None
    }

    pub fn set_frame(_handle: &NativeHandle, _frame: Frame) {}

    pub fn target_frame(
        from: Frame,
        _start_bounds: Bounds<Pixels>,
        _target_bounds: Bounds<Pixels>,
        _scale: f32,
    ) -> Frame {
        from
    }
}
