//! Windows 系统托盘(Shell_NotifyIcon)。菜单:显示主窗口 / 退出程序;左键显示主窗口。
//! 独立消息线程承载隐藏顶层窗口与托盘回调,避免与 GPUI 主线程消息循环耦合。

use std::cell::RefCell;
use std::ffi::c_void;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION, NIN_SELECT,
    NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics, HICON, IDI_APPLICATION,
    LoadIconW, LoadImageW, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SetForegroundWindow,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WM_APP,
    WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
    WNDCLASSW,
};

use crate::bridge::UiEvent;

const TRAY_ICON_ID: u32 = 1;
const WM_TRAY_ICON: u32 = WM_APP + 1;
const MENU_SHOW: usize = 1;
const MENU_QUIT: usize = 2;
const TRAY_TIP: &str = "PurePan";
const NIN_KEYSELECT: u32 = 1025;

struct TrayContext {
    ui: async_channel::Sender<UiEvent>,
    hwnd: HWND,
    hicon: HICON,
    owned_icon: bool,
    taskbar_created: u32,
}

thread_local! {
    static TRAY: RefCell<Option<TrayContext>> = const { RefCell::new(None) };
}

/// 启动托盘(后台线程)。失败时记录日志并静默降级。
pub fn spawn(ui: async_channel::Sender<UiEvent>) {
    std::thread::Builder::new()
        .name("purepan-tray".into())
        .spawn(move || {
            if let Err(error) = unsafe { run(ui) } {
                tracing::warn!("Windows 托盘启动失败: {error:#}");
            }
        })
        .ok();
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn make_nid(hwnd: HWND, hicon: HICON) -> NOTIFYICONDATAW {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_ICON;
        nid.hIcon = hicon;
        for (dst, src) in nid.szTip.iter_mut().zip(TRAY_TIP.encode_utf16()) {
            *dst = src;
        }
        nid
    }
}

unsafe fn add_icon(hwnd: HWND, hicon: HICON) -> bool {
    unsafe {
        let nid = make_nid(hwnd, hicon);
        if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
            return false;
        }
        let mut version = nid;
        version.uFlags = 0;
        version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &version);
        true
    }
}

/// 优先使用 exe 内嵌图标资源(ID 1)按托盘小图标尺寸渲染。
unsafe fn load_tray_icon(hinstance: HINSTANCE) -> (HICON, bool) {
    unsafe {
        let dpi = GetDpiForSystem();
        let (cx, cy) = if dpi > 0 {
            (
                GetSystemMetricsForDpi(SM_CXSMICON, dpi),
                GetSystemMetricsForDpi(SM_CYSMICON, dpi),
            )
        } else {
            (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON))
        };
        let resource = 1usize as *const u16;
        let image = LoadImageW(hinstance, resource, 1, cx, cy, 0);
        if !image.is_null() {
            return (image as HICON, true);
        }
        let icon = LoadIconW(hinstance, resource);
        if !icon.is_null() {
            return (icon, false);
        }
        (LoadIconW(std::ptr::null_mut(), IDI_APPLICATION), false)
    }
}

unsafe fn run(ui: async_channel::Sender<UiEvent>) -> anyhow::Result<()> {
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let class_name = wide("PurePanTrayWindow");
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = hinstance;
        wc.lpszClassName = class_name.as_ptr();
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null::<c_void>(),
        );
        if hwnd.is_null() {
            anyhow::bail!("创建托盘消息窗口失败");
        }

        let (hicon, owned_icon) = load_tray_icon(hinstance);
        let taskbar_created = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        TRAY.with(|cell| {
            *cell.borrow_mut() = Some(TrayContext {
                ui,
                hwnd,
                hicon,
                owned_icon,
                taskbar_created,
            });
        });
        if !add_icon(hwnd, hicon) {
            tracing::warn!("Windows 托盘图标添加失败(Shell_NotifyIconW)");
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let nid = make_nid(hwnd, hicon);
        Shell_NotifyIconW(NIM_DELETE, &nid);
        if owned_icon && !hicon.is_null() {
            DestroyIcon(hicon);
        }
        TRAY.with(|cell| {
            cell.borrow_mut().take();
        });
        Ok(())
    }
}

fn handle_command(command: usize) {
    let event = match command {
        MENU_SHOW => UiEvent::ActivateWindow,
        MENU_QUIT => UiEvent::Quit,
        _ => return,
    };
    TRAY.with(|cell| {
        if let Some(context) = cell.borrow().as_ref() {
            let _ = context.ui.try_send(event);
        }
    });
}

unsafe fn show_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let show = wide("显示主窗口");
        let quit = wide("退出程序");
        AppendMenuW(menu, MF_STRING, MENU_SHOW, show.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, MENU_QUIT, quit.as_ptr());
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        // 先置前景再弹出菜单,点击菜单外部才能正常关闭。
        SetForegroundWindow(hwnd);
        let command = TrackPopupMenuEx(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            hwnd,
            std::ptr::null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        if command != 0 {
            handle_command(command as usize);
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let taskbar_created = TRAY.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|context| (context.taskbar_created, context.hicon))
        });
        if let Some((taskbar_created, hicon)) = taskbar_created
            && taskbar_created != 0
            && msg == taskbar_created
        {
            // 资源管理器重启后重新注册托盘图标。
            add_icon(hwnd, hicon);
            return 0;
        }
        match msg {
            WM_TRAY_ICON => {
                let event = (lparam as usize & 0xFFFF) as u32;
                match event {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_SELECT | NIN_KEYSELECT => {
                        TRAY.with(|cell| {
                            if let Some(context) = cell.borrow().as_ref() {
                                let _ = context.ui.try_send(UiEvent::ActivateWindow);
                            }
                        });
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                    _ => {}
                }
                0
            }
            WM_COMMAND => {
                handle_command(wparam & 0xFFFF);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
