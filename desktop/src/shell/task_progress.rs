//! 主窗口最小化/关闭到托盘时显示独立的任务进度悬浮条。
//! 主窗口旧位置 → 右下角小卡片的缩放动画由原生窗口帧驱动。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures::future::Either;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, AnyWindowHandle, App, AppContext as _, Bounds,
    BoxShadow, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, PlatformDisplay, Render, StatefulInteractiveElement as _, Styled as _,
    Task, Window, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, img,
    point, px, relative, rgb, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::Value;

use crate::api::{self, download::BatchOperationRequest};
use crate::app::AppController;
use crate::components::task_ui::{is_active_status, status_label};
use crate::design::{self, Palette};
use crate::shell::native_window::{self, Frame, NativeHandle};
use crate::state::task_cache::{v_f64, v_str, v_u64};
use crate::state::{Backend, TaskCache};
use crate::util::{self, app_logo};

const CARD_W: f32 = 364.;
const CARD_H: f32 = 104.;
const CARD_SHADOW_PAD: f32 = 20.;
const POPUP_W: f32 = CARD_W + CARD_SHADOW_PAD * 2.;
const POPUP_H: f32 = CARD_H + CARD_SHADOW_PAD * 2.;
const POPUP_MARGIN: f32 = 16.;
const MORPH_DURATION: Duration = Duration::from_millis(360);
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const PENDING_START_TTL: Duration = Duration::from_millis(900);
const RETRY_OPEN_INTERVAL: Duration = Duration::from_secs(1);
const CLOSED_POLL_INTERVAL: Duration = Duration::from_millis(280);
const OPEN_POLL_INTERVAL: Duration = Duration::from_millis(100);
const PENDING_POLL_INTERVAL: Duration = Duration::from_millis(16);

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

/// 唤醒进度悬浮条监听任务:关闭到托盘时携带主窗口原始 bounds,保证动画起点准确。
#[derive(Clone, Copy, Debug)]
pub enum ProgressWake {
    Sync,
    Minimize(Bounds<gpui_kit::Pixels>),
}

pub fn has_tasks(cache: &TaskCache) -> bool {
    summarize(cache).is_some()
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
            RawWindowHandle::AppKit(_) => native_window::is_minimized(window).unwrap_or(false),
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

struct OpenPopup {
    main: AnyWindowHandle,
    handle: AnyWindowHandle,
    view: Entity<ProgressView>,
    summary: TaskProgress,
}

fn valid_start_bounds(bounds: Bounds<gpui_kit::Pixels>) -> bool {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    (200.0..=12_000.0).contains(&w) && (120.0..=12_000.0).contains(&h)
}

fn target_bounds(
    display: Option<&std::rc::Rc<dyn PlatformDisplay>>,
    cx: &App,
) -> Bounds<gpui_kit::Pixels> {
    let popup_size = size(px(POPUP_W), px(POPUP_H));
    if let Some(display) = display {
        let area = display.visible_bounds();
        let origin = point(
            (area.right() - popup_size.width - px(POPUP_MARGIN)).max(area.origin.x),
            (area.bottom() - popup_size.height - px(POPUP_MARGIN)).max(area.origin.y),
        );
        Bounds::new(origin, popup_size)
    } else {
        Bounds::centered(None, popup_size, cx)
    }
}

pub fn watch(
    cx: &mut Context<AppController>,
    wake_rx: async_channel::Receiver<ProgressWake>,
) -> Task<()> {
    cx.spawn(async move |controller, cx| {
        let state = MinimizedState::default();
        let mut popup: Option<OpenPopup> = None;
        let mut pending_start: Option<(Bounds<gpui_kit::Pixels>, Instant)> = None;
        let mut last_bounds: Option<Bounds<gpui_kit::Pixels>> = None;
        let mut opened_for: Option<gpui_kit::WindowId> = None;
        let mut last_attempt: Option<Instant> = None;

        loop {
            let mut interval = if popup.is_some() {
                OPEN_POLL_INTERVAL
            } else {
                CLOSED_POLL_INTERVAL
            };
            let watching = cx.update(|cx| {
                let Some(controller) = controller.upgrade() else {
                    return false;
                };
                while let Ok(wake) = wake_rx.try_recv() {
                    if let ProgressWake::Minimize(bounds) = wake
                        && valid_start_bounds(bounds)
                    {
                        pending_start = Some((bounds, Instant::now()));
                    }
                }
                if pending_start
                    .as_ref()
                    .is_some_and(|(_, at)| at.elapsed() > PENDING_START_TTL)
                {
                    pending_start = None;
                }
                if let Some(open) = &popup
                    && open.handle.update(cx, |_, _, _| {}).is_err()
                {
                    popup = None;
                    opened_for = None;
                }

                let (target, background_hidden) = {
                    let controller = controller.read(cx);
                    (
                        controller.minimized_progress_target(),
                        controller.is_background_hidden(),
                    )
                };
                let mut visible: Option<(
                    AnyWindowHandle,
                    TaskProgress,
                    Option<Bounds<gpui_kit::Pixels>>,
                )> = None;
                if let Some(main) = target
                    && let Ok((platform_minimized, bounds)) =
                        main.update(cx, |_, window, _| (state.check(window), window.bounds()))
                {
                    if background_hidden || platform_minimized {
                        if let Some(summary) = summarize(cx.global::<TaskCache>()) {
                            let start = pending_start
                                .take()
                                .map(|(bounds, _)| bounds)
                                .or(last_bounds)
                                .filter(|bounds| valid_start_bounds(*bounds));
                            visible = Some((main, summary, start));
                        }
                    } else if valid_start_bounds(bounds) {
                        last_bounds = Some(bounds);
                    }
                }

                match visible {
                    Some((main, summary, start)) => {
                        if let Some(open) = popup.as_mut() {
                            if open.main.window_id() != main.window_id() {
                                let _ = open
                                    .handle
                                    .update(cx, |_, window, _| window.remove_window());
                                popup = None;
                                opened_for = None;
                            } else if open.summary != summary {
                                open.summary = summary.clone();
                                let view_summary = summary.clone();
                                let _ = open.view.update(cx, |view, cx| {
                                    view.summary = view_summary;
                                    cx.notify();
                                });
                            }
                        }
                        if popup.is_none() {
                            let window_id = main.window_id();
                            let can_retry = opened_for != Some(window_id)
                                || last_attempt.is_none_or(|at| at.elapsed() > RETRY_OPEN_INTERVAL);
                            if can_retry {
                                opened_for = Some(window_id);
                                last_attempt = Some(Instant::now());
                                match open(main, summary, start, controller.clone(), cx) {
                                    Ok(opened) => popup = Some(opened),
                                    Err(error) => {
                                        tracing::warn!("任务进度悬浮条打开失败: {error:#}");
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        if let Some(open) = popup.take() {
                            let _ = open
                                .handle
                                .update(cx, |_, window, _| window.remove_window());
                        }
                        opened_for = None;
                    }
                }
                if popup.is_some() {
                    interval = OPEN_POLL_INTERVAL;
                } else if pending_start.is_some() {
                    interval = PENDING_POLL_INTERVAL;
                }
                true
            });
            if !watching {
                break;
            }

            let wake = Box::pin(wake_rx.recv());
            let timer = Box::pin(cx.background_executor().timer(interval));
            match futures::future::select(wake, timer).await {
                Either::Left((Ok(wake), _)) => {
                    if let ProgressWake::Minimize(bounds) = wake
                        && valid_start_bounds(bounds)
                    {
                        pending_start = Some((bounds, Instant::now()));
                    }
                }
                Either::Left((Err(_), _)) => break,
                Either::Right(_) => {}
            }
        }
    })
}

fn open(
    main: AnyWindowHandle,
    summary: TaskProgress,
    start_bounds: Option<Bounds<gpui_kit::Pixels>>,
    controller: Entity<AppController>,
    cx: &mut App,
) -> anyhow::Result<OpenPopup> {
    let (display, final_bounds, native_supported) = main.update(cx, |_, window, cx| {
        let display = window.display(cx);
        let final_bounds = target_bounds(display.as_ref(), cx);
        (
            display,
            final_bounds,
            native_window::handle(window).is_some() && native_window::capture(window).is_some(),
        )
    })?;
    let start_bounds = start_bounds.filter(|_| native_supported);
    let initial_bounds = start_bounds.unwrap_or(final_bounds);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(initial_bounds)),
        display_id: display.as_ref().map(|display| display.id()),
        kind: WindowKind::PopUp,
        titlebar: None,
        window_background: WindowBackgroundAppearance::Transparent,
        focus: false,
        is_resizable: false,
        is_minimizable: false,
        is_movable: false,
        ..Default::default()
    };
    // 直接 open_window(不经 gpui_kit 的 Root 包装):Root 会铺一层主题背景,
    // 在透明悬浮窗上形成一圈白色外框。
    let mut built: Option<Entity<ProgressView>> = None;
    let popup = cx.open_window(options, |window, cx| {
        let native = native_window::handle(window);
        let native_start = native_window::capture(window);
        let scale_factor = window.scale_factor();
        let view = cx.new(|cx| {
            let mut view = ProgressView {
                controller: controller.clone(),
                summary: summary.clone(),
                native,
                native_start,
                final_bounds,
                start_bounds,
                scale_factor,
                pause_pending: false,
                _morph: None,
            };
            view.start_morph(cx);
            view
        });
        built = Some(view.clone());
        view
    })?;
    let handle: AnyWindowHandle = popup.into();
    let view = built.expect("悬浮条视图已创建");
    let _ = handle.update(cx, |_, window, _| native_window::after_popup_open(window));
    Ok(OpenPopup {
        main,
        handle,
        view,
        summary,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimaryKind {
    Download,
    Upload,
    Transfer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PrimaryTask {
    name: String,
    status: String,
    kind: PrimaryKind,
    speed: u64,
    done: u64,
    total: u64,
    /// 文件夹(已完成/总数)或转存(已转存/总数)。
    counter: Option<(u64, u64)>,
    is_folder: bool,
    created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TaskProgress {
    downloads: usize,
    uploads: usize,
    transfers: usize,
    paused_downloads: usize,
    percent: Option<u8>,
    paused_percent: Option<u8>,
    primary: Option<PrimaryTask>,
}

impl TaskProgress {
    fn has_active(&self) -> bool {
        self.downloads + self.uploads + self.transfers > 0
    }

    fn only_paused_downloads(&self) -> bool {
        !self.has_active() && self.paused_downloads > 0
    }

    fn total_tasks(&self) -> usize {
        self.downloads + self.uploads + self.transfers + self.paused_downloads
    }
}

fn progress_fraction(task: &Value, status: &str, done: &str, total: &str) -> Option<f64> {
    match status {
        "decrypting" => Some(v_f64(task, "decrypt_progress") / 100.0),
        "encrypting" => Some(v_f64(task, "encrypt_progress") / 100.0),
        _ => {
            let total = v_u64(task, total);
            (total > 0).then(|| v_u64(task, done) as f64 / total as f64)
        }
    }
}

fn prefer_task(candidate: PrimaryTask, current: &mut Option<PrimaryTask>) {
    let better = current.as_ref().is_none_or(|current| {
        candidate.speed > current.speed
            || (candidate.speed == current.speed && candidate.created_at > current.created_at)
    });
    if better {
        *current = Some(candidate);
    }
}

fn summarize(cache: &TaskCache) -> Option<TaskProgress> {
    let files = cache.downloads.values().filter(|task| {
        !task
            .get("group_id")
            .and_then(Value::as_str)
            .is_some_and(|id| cache.folders.contains_key(id))
    });
    let mut folder_speeds: HashMap<String, u64> = HashMap::new();
    for task in cache.downloads.values() {
        if let Some(group_id) = task.get("group_id").and_then(Value::as_str) {
            *folder_speeds.entry(group_id.to_string()).or_default() += v_u64(task, "speed");
        }
    }

    let mut downloads = 0usize;
    let mut uploads = 0usize;
    let mut transfers = 0usize;
    let mut paused_downloads = 0usize;
    let mut progress = 0.0;
    let mut measured = 0usize;
    let mut paused_progress = 0.0;
    let mut paused_measured = 0usize;
    let mut best_download: Option<PrimaryTask> = None;
    let mut best_upload: Option<PrimaryTask> = None;
    let mut best_transfer: Option<PrimaryTask> = None;
    let mut best_paused_download: Option<PrimaryTask> = None;

    for (task, is_folder) in files
        .map(|task| (task, false))
        .chain(cache.folders.values().map(|task| (task, true)))
    {
        let status = v_str(task, "status");
        if !is_active_status(&status) && status != "paused" {
            continue;
        }
        let name = if is_folder {
            v_str(task, "name")
        } else {
            let name = crate::api::file::basename(&v_str(task, "remote_path"));
            if name.is_empty() {
                v_str(task, "name")
            } else {
                name
            }
        };
        let speed = if is_folder {
            folder_speeds.get(&v_str(task, "id")).copied().unwrap_or(0)
        } else {
            v_u64(task, "speed")
        };
        let total_files = v_u64(task, "total_files");
        let candidate = PrimaryTask {
            name,
            status: status.clone(),
            kind: PrimaryKind::Download,
            speed,
            done: v_u64(task, "downloaded_size"),
            total: v_u64(task, "total_size"),
            counter: (is_folder && total_files > 0)
                .then(|| (v_u64(task, "completed_count"), total_files)),
            is_folder,
            created_at: v_u64(task, "created_at") as i64,
        };
        if is_active_status(&status) {
            downloads += 1;
            if let Some(fraction) =
                progress_fraction(task, &status, "downloaded_size", "total_size")
            {
                measured += 1;
                progress += fraction.clamp(0.0, 1.0);
            }
            prefer_task(candidate, &mut best_download);
        } else if status == "paused" {
            paused_downloads += 1;
            if let Some(fraction) =
                progress_fraction(task, &status, "downloaded_size", "total_size")
            {
                paused_measured += 1;
                paused_progress += fraction.clamp(0.0, 1.0);
            }
            prefer_task(candidate, &mut best_paused_download);
        }
    }

    for task in cache.uploads.values() {
        let status = v_str(task, "status");
        if !is_active_status(&status) {
            continue;
        }
        uploads += 1;
        if let Some(fraction) = progress_fraction(task, &status, "uploaded_size", "total_size") {
            measured += 1;
            progress += fraction.clamp(0.0, 1.0);
        }
        let local_path = v_str(task, "local_path");
        let name = crate::api::file::basename(&local_path);
        let candidate = PrimaryTask {
            name: if name.is_empty() { local_path } else { name },
            status,
            kind: PrimaryKind::Upload,
            speed: v_u64(task, "speed"),
            done: v_u64(task, "uploaded_size"),
            total: v_u64(task, "total_size"),
            counter: None,
            is_folder: false,
            created_at: v_u64(task, "created_at") as i64,
        };
        prefer_task(candidate, &mut best_upload);
    }

    for task in cache.transfers.values() {
        let status = v_str(task, "status");
        if !is_active_status(&status) {
            continue;
        }
        transfers += 1;
        let done = v_u64(task, "transferred_count");
        let total = v_u64(task, "total_count");
        if let Some(fraction) = progress_fraction(task, &status, "transferred_count", "total_count")
        {
            measured += 1;
            progress += fraction.clamp(0.0, 1.0);
        }
        let mut name = v_str(task, "file_name");
        if name.is_empty() {
            name = v_str(task, "share_url");
        }
        let candidate = PrimaryTask {
            name,
            status,
            kind: PrimaryKind::Transfer,
            speed: 0,
            done,
            total: 0,
            counter: (total > 0).then_some((done, total)),
            is_folder: false,
            created_at: v_u64(task, "created_at") as i64,
        };
        prefer_task(candidate, &mut best_transfer);
    }

    if downloads + uploads + transfers == 0 && paused_downloads == 0 {
        return None;
    }
    let primary = best_download
        .or(best_upload)
        .or(best_transfer)
        .or(best_paused_download);
    Some(TaskProgress {
        downloads,
        uploads,
        transfers,
        paused_downloads,
        percent: (measured > 0).then(|| (100.0 * progress / measured as f64).round() as u8),
        paused_percent: (paused_measured > 0)
            .then(|| (100.0 * paused_progress / paused_measured as f64).round() as u8),
        primary,
    })
}

fn primary_detail(summary: &TaskProgress) -> String {
    let mut parts: Vec<String> = Vec::new();
    match &summary.primary {
        Some(primary) => {
            parts.push(status_label(&primary.status).to_string());
            if primary.is_folder
                && let Some((done, total)) = primary.counter
            {
                parts.push(format!("{done}/{total} 文件"));
            }
            match primary.kind {
                PrimaryKind::Transfer => {
                    if let Some((done, total)) = primary.counter {
                        parts.push(format!("{done}/{total}"));
                    }
                }
                PrimaryKind::Download | PrimaryKind::Upload => {
                    if primary.speed > 0 {
                        parts.push(util::format_speed(primary.speed));
                        if primary.total > primary.done {
                            let eta = (primary.total - primary.done) / primary.speed;
                            parts.push(format!("剩余 {}", util::format_eta(Some(eta))));
                        }
                    } else if primary.total > 0 {
                        if primary.done > 0 {
                            parts.push(format!(
                                "{} / {}",
                                util::format_size(primary.done),
                                util::format_size(primary.total)
                            ));
                        } else {
                            parts.push(util::format_size(primary.total));
                        }
                    }
                }
            }
            if summary.total_tasks() > 1 {
                parts.push(format!("另有 {} 个任务", summary.total_tasks() - 1));
            }
        }
        None => {
            if summary.downloads > 0 {
                parts.push(format!("下载 {}", summary.downloads));
            }
            if summary.uploads > 0 {
                parts.push(format!("上传 {}", summary.uploads));
            }
            if summary.transfers > 0 {
                parts.push(format!("转存 {}", summary.transfers));
            }
            if summary.paused_downloads > 0 {
                parts.push(format!("已暂停 {}", summary.paused_downloads));
            }
        }
    }
    parts.join(" · ")
}

fn primary_icon(summary: &TaskProgress, p: &Palette, s: f32) -> Option<AnyElement> {
    let primary = summary.primary.as_ref()?;
    if primary.is_folder {
        Some(
            Icon::new(IconName::Folder)
                .size(px(14. * s))
                .text_color(p.folder_icon)
                .into_any_element(),
        )
    } else {
        let (icon, _bg, fg) = design::file_visual(&primary.name, p.is_dark);
        Some(
            Icon::new(icon)
                .size(px(14. * s))
                .text_color(fg)
                .into_any_element(),
        )
    }
}

struct ProgressView {
    controller: Entity<AppController>,
    summary: TaskProgress,
    native: Option<NativeHandle>,
    native_start: Option<Frame>,
    final_bounds: Bounds<gpui_kit::Pixels>,
    start_bounds: Option<Bounds<gpui_kit::Pixels>>,
    scale_factor: f32,
    pause_pending: bool,
    _morph: Option<Task<()>>,
}

impl ProgressView {
    fn start_morph(&mut self, cx: &mut Context<Self>) {
        let Some(native) = self.native.clone() else {
            return;
        };
        let (Some(from), Some(start_bounds)) = (self.native_start, self.start_bounds) else {
            return;
        };
        let to =
            native_window::target_frame(from, start_bounds, self.final_bounds, self.scale_factor);
        if from.approx_eq(&to) {
            return;
        }
        self._morph = Some(cx.spawn(async move |this, cx| {
            let started = Instant::now();
            loop {
                let progress = (started.elapsed().as_secs_f32() / MORPH_DURATION.as_secs_f32())
                    .clamp(0.0, 1.0);
                let eased = 1.0 - (1.0 - progress).powi(3);
                native_window::set_frame(&native, from.lerp(&to, eased));
                let alive = this.update(cx, |_, cx| cx.notify()).is_ok();
                if !alive || progress >= 1.0 {
                    break;
                }
                cx.background_executor().timer(FRAME_INTERVAL).await;
            }
        }));
    }

    fn restore(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let controller = self.controller.clone();
        controller.update(cx, |controller, cx| controller.restore_window(cx));
    }

    fn set_downloads_paused(&mut self, pause: bool, cx: &mut Context<Self>) {
        if self.pause_pending {
            return;
        }
        self.pause_pending = true;
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let req = BatchOperationRequest {
                all: Some(true),
                ..Default::default()
            };
            let (api2, req2) = (api.clone(), req.clone());
            let result = if pause {
                api::call_api(&rt, move || async move {
                    api2.batch_pause_downloads(req2).await.map(|_| ())
                })
                .await
            } else {
                api::call_api(&rt, move || async move {
                    api2.batch_resume_downloads(req2).await.map(|_| ())
                })
                .await
            };
            if let Err(error) = result {
                tracing::warn!(
                    "悬浮条{}下载失败: {error}",
                    if pause { "暂停" } else { "继续" }
                );
            }
            let _ = this.update(cx, |this, cx| {
                this.pause_pending = false;
                cx.notify();
            });
        })
        .detach();
    }
}

fn progress_fill(percent: Option<u8>, paused: bool, p: &Palette, s: f32) -> AnyElement {
    let track = div()
        .w_full()
        .h(px(6. * s))
        .rounded_full()
        .bg(p.track)
        .overflow_hidden()
        .relative();
    let fill_color = if paused { p.paused_fill } else { p.primary };
    let track = match percent {
        Some(percent) => track.child(
            div()
                .h_full()
                .rounded_full()
                .bg(fill_color)
                .w(relative((f32::from(percent) / 100.).clamp(0.0, 1.0))),
        ),
        None if paused => track,
        None => {
            let fill = p.primary;
            track.child(div().size_full().relative().with_animation(
                "task-progress-indeterminate",
                Animation::new(Duration::from_millis(1300)).repeat(),
                move |_, delta| {
                    let width = 0.36;
                    let x = (delta * (1.0 - width)).clamp(0.0, 1.0);
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(x))
                        .w(relative(width))
                        .rounded_full()
                        .bg(fill)
                },
            ))
        }
    };
    track.into_any_element()
}

impl Render for ProgressView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = design::palette(cx);
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width).max(1.0);
        let height = f32::from(viewport.height).max(1.0);
        let final_w = f32::from(self.final_bounds.size.width).max(1.0);
        let final_h = f32::from(self.final_bounds.size.height).max(1.0);
        let s = ((width / final_w) * (height / final_h))
            .sqrt()
            .clamp(1.0, 4.2);

        let only_paused = self.summary.only_paused_downloads();
        let detail = primary_detail(&self.summary);
        let title = self
            .summary
            .primary
            .as_ref()
            .map(|primary| primary.name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| {
                if only_paused {
                    "下载已暂停".to_string()
                } else {
                    "任务进行中".to_string()
                }
            });
        let title_icon = primary_icon(&self.summary, &p, s);
        let percent = if only_paused {
            self.summary.paused_percent
        } else {
            self.summary.percent
        };
        let value_color = if only_paused {
            p.warning_text
        } else {
            p.primary_text
        };

        let pad = CARD_SHADOW_PAD * s;
        let corner = (18.0 * s).min(44.0);
        let shadow_color: gpui_kit::Hsla = rgb(0x0F172A)
            .alpha(if p.is_dark { 0.5 } else { 0.16 })
            .into();
        let shadow =
            vec![BoxShadow::new(px(0.), px(6. * s), shadow_color).blur_radius(px(22. * s))];
        let hover_border = p.primary.alpha(0.45);
        let hover_bg = p.selected_bg;

        let value = match (percent, only_paused) {
            (Some(percent), _) => div()
                .flex_shrink_0()
                .text_size(px(18. * s))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(value_color)
                .child(format!("{percent}%"))
                .into_any_element(),
            (None, true) => div()
                .flex_shrink_0()
                .text_size(px(12. * s))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.warning_text)
                .child("已暂停")
                .into_any_element(),
            (None, false) => div()
                .flex_shrink_0()
                .text_size(px(12. * s))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.muted)
                .child("准备中")
                .into_any_element(),
        };

        let download_action = if self.summary.downloads > 0 {
            Some((IconName::Pause, true))
        } else if self.summary.paused_downloads > 0 {
            Some((IconName::Play, false))
        } else {
            None
        };
        let pause_pending = self.pause_pending;
        let pause_button = download_action.map(|(icon, pause)| {
            let on_click = cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.set_downloads_paused(pause, cx);
            });
            div()
                .id("task-progress-pause")
                .size(px(30. * s))
                .flex_shrink_0()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .opacity(if pause_pending { 0.4 } else { 1.0 })
                .hover(move |style| style.bg(hover_bg))
                .child(Icon::new(icon).size(px(15. * s)).text_color(p.muted))
                .on_click(on_click)
        });

        div().size_full().p(px(pad)).child(
            div()
                .id("task-progress-card")
                .size_full()
                .relative()
                .overflow_hidden()
                .rounded(px(corner))
                .bg(p.card)
                .border(px(1.))
                .border_color(p.border)
                .shadow(shadow)
                .cursor_pointer()
                .px(px(16. * s))
                .py(px(13. * s))
                .flex()
                .flex_col()
                .on_click(cx.listener(|this, _, window, cx| this.restore(window, cx)))
                .hover(move |style| style.border_color(hover_border))
                .child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .items_center()
                        .gap(px(12. * s))
                        .child(img(app_logo()).size(px(40. * s)).flex_shrink_0())
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2. * s))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8. * s))
                                        .child(
                                            h_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .items_center()
                                                .gap(px(5. * s))
                                                .children(title_icon)
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(13.5 * s))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(p.text)
                                                        .child(title),
                                                ),
                                        )
                                        .child(value),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12. * s))
                                        .text_color(p.muted)
                                        .child(detail),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(2. * s))
                                .children(pause_button)
                                .child(
                                    div()
                                        .id("task-progress-restore")
                                        .size(px(30. * s))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |style| style.bg(hover_bg))
                                        .child(
                                            Icon::new(IconName::Maximize2)
                                                .size(px(15. * s))
                                                .text_color(p.muted),
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.restore(window, cx);
                                        })),
                                ),
                        ),
                )
                .child(
                    div()
                        .mt(px(10. * s))
                        .child(progress_fill(percent, only_paused, &p, s)),
                ),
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
            &[json!({"id":"folder", "name":"资料", "status":"downloading", "total_size":100, "downloaded_size":50})],
        );
        let summary = summarize(&cache).unwrap();
        assert_eq!(summary.downloads, 1);
        assert_eq!(summary.uploads, 1);
        assert_eq!(summary.transfers, 1);
        assert_eq!(summary.paused_downloads, 1);
        assert_eq!(summary.percent, Some(50));
        assert_eq!(summary.paused_percent, Some(5));
        let primary = summary.primary.as_ref().unwrap();
        assert_eq!(primary.kind, PrimaryKind::Download);
        assert_eq!(primary.name, "资料");
        assert!(has_tasks(&cache));
    }

    #[test]
    fn primary_task_prefers_download_name_and_details() {
        let mut cache = TaskCache::default();
        cache.apply_snapshot(
            &[json!({"id":"dl", "status":"downloading", "remote_path":"/docs/report.pdf", "total_size":1000, "downloaded_size":250, "speed":100, "created_at":1})],
            &[json!({"id":"up", "status":"uploading", "local_path":"/Users/me/photo.jpg", "total_size":500, "uploaded_size":100, "speed":50, "created_at":2})],
            &[],
            &[],
        );
        let summary = summarize(&cache).unwrap();
        let primary = summary.primary.as_ref().unwrap();
        assert_eq!(primary.kind, PrimaryKind::Download);
        assert_eq!(primary.name, "report.pdf");
        assert_eq!(primary.speed, 100);
        let detail = primary_detail(&summary);
        assert!(detail.contains("下载中"));
        assert!(detail.contains("100 B/s"));
        assert!(detail.contains("剩余"));
        assert!(detail.contains("另有 1 个任务"));
    }

    #[test]
    fn keeps_summary_while_downloads_are_paused() {
        let mut cache = TaskCache::default();
        cache.apply_snapshot(
            &[json!({"id":"dl", "status":"paused", "remote_path":"/movies/demo.mp4", "total_size":200, "downloaded_size":50})],
            &[],
            &[],
            &[],
        );
        let summary = summarize(&cache).unwrap();
        assert_eq!(summary.downloads, 0);
        assert_eq!(summary.paused_downloads, 1);
        assert_eq!(summary.paused_percent, Some(25));
        assert!(summary.only_paused_downloads());
        assert_eq!(summary.primary.as_ref().unwrap().name, "demo.mp4");
        assert_eq!(primary_detail(&summary), "已暂停 · 50 B / 200 B");
        assert!(has_tasks(&cache));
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
        assert!(!has_tasks(&cache));
    }

    #[test]
    fn validates_start_bounds() {
        assert!(valid_start_bounds(Bounds::new(
            point(px(10.), px(20.)),
            size(px(960.), px(640.))
        )));
        assert!(!valid_start_bounds(Bounds::new(
            point(px(0.), px(0.)),
            size(px(0.), px(0.))
        )));
    }
}
