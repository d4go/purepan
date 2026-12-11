//! 主窗口最小化时显示独立的任务进度悬浮条。

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, FontWeight, IntoElement,
    ParentElement as _, Render, Styled as _, Task, Window, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, div, img, point, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::Value;

use crate::app::AppController;
use crate::components::task_ui::{is_active_status, progress_bar};
use crate::design::{self, font, radius, space};
use crate::state::TaskCache;
use crate::state::task_cache::{v_f64, v_u64};
use crate::util::app_logo;

pub fn is_supported(window: &Window) -> bool {
    HasWindowHandle::window_handle(window).is_ok_and(|handle| {
        matches!(
            handle.as_raw(),
            RawWindowHandle::Win32(_)
                | RawWindowHandle::AppKit(_)
                | RawWindowHandle::Xcb(_)
                | RawWindowHandle::Xlib(_)
        )
    })
}

/// GPUI 的可见性在 macOS/X11 上也会因被遮挡而变化，需查原生最小化状态。
#[derive(Default)]
struct MinimizedState {
    #[cfg(target_os = "linux")]
    x11: std::cell::OnceCell<Option<X11State>>,
}

impl MinimizedState {
    fn check(&self, window: &Window) -> bool {
        if window.visibility().is_visible() {
            return false;
        }
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return false;
        };
        match handle.as_raw() {
            #[cfg(target_os = "windows")]
            RawWindowHandle::Win32(_) => true,
            #[cfg(target_os = "macos")]
            RawWindowHandle::AppKit(_) => {
                with_appkit_window(window, |native| native.isMiniaturized()).unwrap_or(false)
            }
            #[cfg(target_os = "linux")]
            RawWindowHandle::Xcb(handle) => self.x11_minimized(handle.window.get()),
            #[cfg(target_os = "linux")]
            RawWindowHandle::Xlib(handle) => self.x11_minimized(handle.window as u32),
            _ => false,
        }
    }

    #[cfg(target_os = "linux")]
    fn x11_minimized(&self, window: u32) -> bool {
        self.x11
            .get_or_init(X11State::connect)
            .as_ref()
            .is_some_and(|state| state.is_minimized(window) == Some(true))
    }
}

#[cfg(target_os = "macos")]
fn with_appkit_window<T>(
    window: &Window,
    action: impl FnOnce(&objc2_app_kit::NSWindow) -> T,
) -> Option<T> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // GPUI 在主线程提供有效的内容视图，借用不超过窗口句柄的生命周期。
    let view = unsafe { handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };
    view.window().as_deref().map(action)
}

#[cfg(target_os = "linux")]
struct X11State {
    connection: x11rb::rust_connection::RustConnection,
    wm_state: u32,
}

#[cfg(target_os = "linux")]
impl X11State {
    fn connect() -> Option<Self> {
        let (connection, _) = x11rb::connect(None).ok()?;
        let state = x11rb::protocol::xproto::intern_atom(&connection, false, b"WM_STATE")
            .ok()?
            .reply()
            .ok()?;
        Some(Self {
            connection,
            wm_state: state.atom,
        })
    }

    fn is_minimized(&self, window: u32) -> Option<bool> {
        use x11rb::protocol::xproto::ConnectionExt as _;

        const ICONIC_STATE: u32 = 3;
        let state = self
            .connection
            .get_property(false, window, self.wm_state, self.wm_state, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        Some(state.value32()?.next()? == ICONIC_STATE)
    }
}

pub fn watch(cx: &mut Context<AppController>) -> Task<()> {
    cx.spawn(async move |controller, cx| {
        let state = MinimizedState::default();
        let mut popup: Option<(AnyWindowHandle, Entity<ProgressView>)> = None;
        let mut attempted_for = None;
        loop {
            let watching = cx.update(|cx| {
                let Some(controller) = controller.upgrade() else {
                    return false;
                };
                let target = controller.read(cx).minimized_progress_target();
                let visible = target.and_then(|main| {
                    let minimized = main.update(cx, |_, window, _| state.check(window)).ok()?;
                    if !minimized {
                        return None;
                    }
                    summarize(cx.global::<TaskCache>()).map(|summary| (main, summary))
                });
                let current = visible.as_ref().map(|(main, _)| main.window_id());
                if current != attempted_for {
                    if let Some((handle, _)) = popup.take() {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                    attempted_for = None;
                }
                if let Some((main, summary)) = visible {
                    if let Some((_, view)) = &popup {
                        view.update(cx, |view, cx| {
                            if view.summary != summary {
                                view.summary = summary;
                                cx.notify();
                            }
                        });
                    } else if attempted_for.is_none() {
                        attempted_for = current;
                        match open(main, summary, cx) {
                            Ok(opened) => popup = Some(opened),
                            Err(error) => tracing::warn!("任务进度悬浮条打开失败: {error}"),
                        }
                    }
                }
                true
            });
            if !watching {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(350))
                .await;
        }
    })
}

fn open(
    main: AnyWindowHandle,
    summary: TaskProgress,
    cx: &mut App,
) -> anyhow::Result<(AnyWindowHandle, Entity<ProgressView>)> {
    let display = main.update(cx, |_, window, cx| window.display(cx))?;
    let size = size(px(340.), px(58.));
    let bounds = if let Some(display) = &display {
        let area = display.visible_bounds();
        let origin = point(
            (area.right() - size.width - px(16.)).max(area.origin.x),
            (area.bottom() - size.height - px(16.)).max(area.origin.y),
        );
        Bounds::new(origin, size)
    } else {
        Bounds::centered(None, size, cx)
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display.map(|display| display.id()),
        kind: WindowKind::PopUp,
        titlebar: None,
        window_background: WindowBackgroundAppearance::Transparent,
        focus: false,
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    let popup = gpui_kit::open_window(options, cx, |_window, cx| {
        cx.new(|_| ProgressView { main, summary })
    })?;
    #[cfg(target_os = "macos")]
    popup.0.update(cx, |_, window, _| {
        with_appkit_window(window, |native| {
            native.setHidesOnDeactivate(false);
            native.orderFrontRegardless();
        });
    })?;
    Ok(popup)
}

#[derive(Debug, PartialEq, Eq)]
struct TaskProgress {
    downloads: usize,
    uploads: usize,
    transfers: usize,
    percent: Option<u8>,
}

fn summarize(cache: &TaskCache) -> Option<TaskProgress> {
    let files = cache.downloads.values().filter(|task| {
        !task
            .get("group_id")
            .and_then(Value::as_str)
            .is_some_and(|id| cache.folders.contains_key(id))
    });
    let mut progress = 0.0;
    let mut measured = 0;
    let mut count = |tasks: &mut dyn Iterator<Item = &Value>, done, total| {
        let mut active = 0;
        for task in tasks {
            let status = task
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !is_active_status(status) {
                continue;
            }
            active += 1;
            let fraction = match status {
                "decrypting" => Some(v_f64(task, "decrypt_progress") / 100.0),
                "encrypting" => Some(v_f64(task, "encrypt_progress") / 100.0),
                _ => {
                    let total = v_u64(task, total);
                    (total > 0).then(|| v_u64(task, done) as f64 / total as f64)
                }
            };
            if let Some(fraction) = fraction {
                measured += 1;
                progress += fraction.clamp(0.0, 1.0);
            }
        }
        active
    };
    let downloads = count(
        &mut files.chain(cache.folders.values()),
        "downloaded_size",
        "total_size",
    );
    let uploads = count(&mut cache.uploads.values(), "uploaded_size", "total_size");
    let transfers = count(
        &mut cache.transfers.values(),
        "transferred_count",
        "total_count",
    );
    (downloads + uploads + transfers > 0).then(|| TaskProgress {
        downloads,
        uploads,
        transfers,
        percent: (measured > 0).then(|| (100.0 * progress / f64::from(measured)).round() as u8),
    })
}

struct ProgressView {
    main: AnyWindowHandle,
    summary: TaskProgress,
}

impl Render for ProgressView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = design::palette(cx);
        let detail = [
            ("下载", self.summary.downloads),
            ("上传", self.summary.uploads),
            ("转存", self.summary.transfers),
        ]
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(name, count)| format!("{name} {count}"))
        .collect::<Vec<_>>()
        .join(" · ");
        let percent = self.summary.percent;
        let value = percent.map_or_else(|| "准备中".to_string(), |percent| format!("{percent}%"));
        let main = self.main;

        h_flex()
            .size_full()
            .items_center()
            .gap(space::MD)
            .px(space::MD)
            .rounded(radius::LG)
            .border_1()
            .border_color(palette.border)
            .bg(palette.card)
            .child(img(app_logo()).size(px(28.)).flex_shrink_0())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(space::XS)
                    .child(
                        h_flex()
                            .justify_between()
                            .gap(space::SM)
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(font::SM)
                                    .text_color(palette.text)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(detail),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(font::SM)
                                    .text_color(palette.muted)
                                    .child(value),
                            ),
                    )
                    .child(progress_bar(
                        f32::from(percent.unwrap_or(0)) / 100.,
                        palette.primary,
                        palette.track,
                    )),
            )
            .child(
                Button::new("restore-main-window")
                    .small()
                    .ghost()
                    .icon(IconName::WindowRestore)
                    .tooltip("恢复主窗口")
                    .on_click(move |_, _, cx| {
                        let _ = main.update(cx, |_, window, _cx| {
                            #[cfg(target_os = "macos")]
                            {
                                with_appkit_window(window, |native| native.deminiaturize(None));
                                _cx.activate(true);
                            }
                            window.activate_window();
                        });
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn summarizes_active_download_upload_and_transfer_progress() {
        let mut cache = TaskCache::default();
        cache.apply_snapshot(
            &[
                json!({"id":"child", "group_id":"folder", "status":"downloading", "total_size":100, "downloaded_size":15}),
                json!({"id":"paused", "status":"paused", "total_size":100, "downloaded_size":5}),
            ],
            &[json!({"id":"upload", "status":"encrypting", "encrypt_progress":75.0})],
            &[json!({"id":"transfer", "status":"transferring", "transferred_count":1, "total_count":4})],
            &[json!({"id":"folder", "status":"downloading", "total_size":100, "downloaded_size":50})],
        );
        assert_eq!(
            summarize(&cache),
            Some(TaskProgress {
                downloads: 1,
                uploads: 1,
                transfers: 1,
                percent: Some(50),
            })
        );
    }

    #[test]
    fn clears_summary_when_last_task_stops() {
        let mut cache = TaskCache::default();
        cache.apply_event(
            1,
            "folder",
            &json!({"event_type":"created", "folder_id":"folder"}),
        );
        assert_eq!(summarize(&cache).unwrap().percent, None);
        cache.apply_event(
            2,
            "folder",
            &json!({"event_type":"completed", "folder_id":"folder"}),
        );
        assert_eq!(summarize(&cache), None);
    }
}
