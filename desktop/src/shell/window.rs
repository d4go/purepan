use std::collections::HashMap;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::h_flex;
use gpui_kit::{App, ParentElement as _, Styled as _, Window, px};
use serde_json::Value;

use crate::components::task_ui;
use crate::state::TaskCache;

/// 恢复主窗口并从最小化状态还原(macOS 需显式 deminiaturize)。
pub fn restore_main(window: &mut Window, cx: &mut App) {
    crate::shell::native_window::show(window);
    crate::shell::native_window::deminiaturize(window);
    #[cfg(target_os = "macos")]
    cx.activate(true);
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
    window.activate_window();
}

/// 读取 `config/app.toml` 的 `[ui] close_behavior`(每次关闭都重读,设置改动即时生效)。
/// `"minimize_to_tray"` 对应设置里的「后台运行」:关闭后隐藏到托盘而非最小化。
pub fn read_close_behavior() -> String {
    if let Ok(content) = std::fs::read_to_string("config/app.toml") {
        if let Ok(value) = content.parse::<toml::Value>() {
            if let Some(behavior) = value
                .get("ui")
                .and_then(|ui| ui.get("close_behavior"))
                .and_then(|v| v.as_str())
            {
                return behavior.to_string();
            }
        }
    }
    "close".to_string()
}

/// 统一的退出入口:选择退出时结束进程;有活跃任务先弹确认框。
/// 托盘"退出"、任务栏关闭等显式退出入口都走这里。
pub fn quit_with_confirm(window: &mut Window, cx: &mut App) {
    let (downloads, uploads, transfers, folders) = active_task_counts(cx);
    let total = downloads + uploads + transfers + folders;
    if total == 0 {
        cx.quit();
        return;
    }
    if window.has_active_dialog(cx) {
        return;
    }
    let detail = [
        (downloads, "下载"),
        (uploads, "上传"),
        (transfers, "转存"),
        (folders, "备份"),
    ]
    .iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, name)| format!("{name} {n}"))
    .collect::<Vec<_>>()
    .join(" · ");
    restore_main(window, cx);
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        dialog
            .title("确认退出")
            .width(px(460.))
            .child(format!(
                "当前有 {total} 个任务进行中（{detail}），退出后将中断这些任务。"
            ))
            .footer(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("quit-cancel")
                            .label("取消")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(
                        Button::new("quit-ok")
                            .danger()
                            .label("退出")
                            .on_click(|_, _, cx| cx.quit()),
                    ),
            )
    });
}

fn active_task_counts(cx: &App) -> (usize, usize, usize, usize) {
    fn count(map: &HashMap<String, Value>) -> usize {
        map.values()
            .filter(|v| {
                v.get("status")
                    .and_then(|s| s.as_str())
                    .map(task_ui::is_active_status)
                    .unwrap_or(false)
            })
            .count()
    }
    let cache = cx.global::<TaskCache>();
    (
        count(&cache.downloads),
        count(&cache.uploads),
        count(&cache.transfers),
        count(&cache.folders),
    )
}
