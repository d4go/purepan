#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod app;
mod backend_embed;
mod bridge;
mod components;
mod design;
mod file_icons;
mod media;
mod shell;
mod state;
mod theme;
mod util;
mod views;
mod ws;

use gpui_kit::AppContext as _;
use state::{AuthStore, BackendHealth, TaskCache, UiPrefs};

fn main() {
    // 日志由进程内后端统一初始化(tracing-appender → logs/),桌面端不再单独设置
    // 全局 subscriber,避免与后端 init_logging 冲突。

    // 后端所有数据路径都相对 CWD,必须先切换数据目录再启动内嵌后端
    let data_dir = shell::data_dir::init();
    eprintln!("PurePan 数据目录: {}", data_dir.display());

    let (ui_tx, ui_rx) = async_channel::bounded::<bridge::UiEvent>(256);

    // 单实例:二次启动通知主实例聚焦后退出
    #[cfg(unix)]
    if !shell::single_instance::ensure_single_instance(ui_tx.clone()) {
        return;
    }

    // 系统托盘(Linux)
    #[cfg(target_os = "linux")]
    shell::tray::spawn(ui_tx.clone());

    // 系统托盘(Windows):退出入口,避免关闭到托盘/最小化后无法完全退出
    #[cfg(target_os = "windows")]
    shell::tray_windows::spawn(ui_tx.clone());

    let reopen_tx = ui_tx.clone();
    let backend = backend_embed::spawn(ui_tx);

    // macOS 点击程序坞图标会触发 reopen:通过事件队列异步恢复窗口,
    // 避免在 App 已被借用的回调里直接重入 controller.update。
    let application = gpui_kit::application().with_assets(file_icons::AppAssets);
    application.on_reopen(move |_cx| {
        let _ = reopen_tx.try_send(bridge::UiEvent::ActivateWindow);
    });
    application.run(move |cx| {
            gpui_kit::init(cx);
            theme::init(cx);
            cx.set_global(backend);
            cx.set_global(AuthStore::default());
            cx.set_global(BackendHealth::default());
            cx.set_global(TaskCache::default());
            cx.set_global(UiPrefs::default());

            let controller = cx.new(|cx| app::AppController::new(cx, ui_rx));
            app::open_initial(cx, controller);
    });
}