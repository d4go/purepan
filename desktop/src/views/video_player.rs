//! 应用内视频播放页:百度网盘 Range 流式播放,支持播放/暂停、快进快退、倍速、字幕。

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, InteractiveElementExt as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, Entity, FocusHandle,
    FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, ObjectFit, ParentElement as _,
    Render, RenderImage, StatefulInteractiveElement as _, Styled as _, StyledImage as _,
    Subscription, Window, div, img, linear_color_stop, linear_gradient, px, rgb,
};

use purepan_backend::media::SubtitleFileInfo;

use crate::api::file::FileItemWithEncryption;
use crate::api::{self, ApiClient};
use crate::bridge::ToastKind;
use crate::components::{app_title_bar, toast};
use crate::design::{self, Palette, font, icon, radius, space};
use crate::file_icons;
use crate::media::subtitle::{self, SubtitleCue};
use crate::media::{start_player, PlaybackState, PlayerHandle, PlayerStatus};
use crate::state::Backend;
use crate::util;

const SUBTITLE_MAX_BYTES: u64 = 4 * 1024 * 1024;
const SEEK_STEP_MS: i64 = 10_000;
const SPEED_OPTIONS: [f64; 5] = [0.75, 1.0, 1.25, 1.5, 2.0];
/// 播放线程超过该时长没有心跳状态更新,判定为网络/解码缓冲卡顿并显示 loading。
const BUFFERING_STALL_DELAY: Duration = Duration::from_millis(600);
const BUFFERING_POLL_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Clone)]
struct LoadedSubtitle {
    cues: Arc<Vec<SubtitleCue>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveSubtitle {
    Off,
    External(usize),
    Embedded(u32),
}

pub struct VideoPlayerView {
    file_name: String,
    file_path: String,
    file_dir: String,
    file_size: u64,
    is_audio: bool,
    player: Option<PlayerHandle>,
    status: PlayerStatus,
    frame: Option<Arc<RenderImage>>,
    open_error: Option<String>,
    opening: bool,
    buffering: bool,
    last_seeking: bool,
    last_player_wake: Instant,
    playback_generation: u64,
    progress_slider: Entity<SliderState>,
    volume_slider: Entity<SliderState>,
    dragging_progress: Option<f32>,
    dragging_volume: Option<f32>,
    subtitle_candidates: Vec<SubtitleFileInfo>,
    subtitle_cache: Vec<Option<LoadedSubtitle>>,
    pending_subtitle_request: Option<usize>,
    active_subtitle: ActiveSubtitle,
    rt: tokio::runtime::Handle,
    api: Arc<ApiClient>,
    focus_handle: FocusHandle,
    window_handle: AnyWindowHandle,
    on_download: Rc<dyn Fn(&mut Window, &mut App)>,
    _subscriptions: Vec<Subscription>,
}

impl VideoPlayerView {
    pub fn new(
        file: &FileItemWithEncryption,
        on_download: Rc<dyn Fn(&mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        let file_name = util::display_name(file);
        let is_audio = util::is_audio_streamable(&file_name);
        let file_path = file.file.path.clone();
        let file_dir = api::file::dirname(&file_path);
        let progress_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(0.05)
                .default_value(0.0)
        });
        let volume_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.01)
                .default_value(1.0)
        });
        let focus_handle = cx.focus_handle();
        let mut subs = Vec::new();
        subs.push(cx.observe_window_bounds(window, |this, window, cx| {
            this.update_target_size(window);
            cx.notify();
        }));
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                window.focus(&this.focus_handle, cx);
            }
            cx.notify();
        }));
        subs.push(cx.subscribe_in(
            &progress_slider,
            window,
            |this, _, ev: &SliderEvent, _window, cx| match ev {
                SliderEvent::Change(value) => {
                    this.dragging_progress = Some(value.end().max(0.0));
                    cx.notify();
                }
                SliderEvent::Release(value) => {
                    let secs = value.end().max(0.0);
                    this.dragging_progress = None;
                    if let Some(player) = &this.player {
                        player.seek_ms((secs as f64 * 1000.0) as u64);
                    }
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &volume_slider,
            window,
            |this, _, ev: &SliderEvent, _window, cx| match ev {
                SliderEvent::Change(value) => {
                    let volume = value.end().clamp(0.0, 1.0);
                    this.dragging_volume = Some(volume);
                    if let Some(player) = &this.player {
                        player.set_volume(volume);
                    }
                    cx.notify();
                }
                SliderEvent::Release(value) => {
                    let volume = value.end().clamp(0.0, 1.0);
                    this.dragging_volume = None;
                    if let Some(player) = &this.player {
                        player.set_volume(volume);
                    }
                    cx.notify();
                }
            },
        ));

        let mut view = Self {
            file_name,
            file_path,
            file_dir,
            file_size: file.file.size,
            is_audio,
            player: None,
            status: PlayerStatus::default(),
            frame: None,
            open_error: None,
            opening: false,
            buffering: false,
            last_seeking: false,
            last_player_wake: Instant::now(),
            playback_generation: 0,
            progress_slider,
            volume_slider,
            dragging_progress: None,
            dragging_volume: None,
            subtitle_candidates: Vec::new(),
            subtitle_cache: Vec::new(),
            pending_subtitle_request: None,
            active_subtitle: ActiveSubtitle::Off,
            rt,
            api,
            focus_handle,
            window_handle: window.window_handle(),
            on_download,
            _subscriptions: subs,
        };
        view.start_playback(window, cx);
        if !view.is_audio {
            view.load_subtitle_candidates(cx);
        }
        cx.on_next_frame(window, |this, window, cx| {
            window.focus(&this.focus_handle, cx);
        });
        view
    }

    fn start_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.player = None;
        self.status = PlayerStatus::default();
        self.frame = None;
        self.open_error = None;
        self.opening = true;
        self.buffering = false;
        self.last_seeking = false;
        self.last_player_wake = Instant::now();
        self.playback_generation = self.playback_generation.wrapping_add(1);
        self.active_subtitle = ActiveSubtitle::Off;
        self.pending_subtitle_request = None;
        self.progress_slider.update(cx, |slider, cx| {
            slider.set_value(0.0f32, window, cx);
        });
        cx.notify();

        let rt = self.rt.clone();
        let api = self.api.clone();
        let path = self.file_path.clone();
        let size = self.file_size;
        let extension = self
            .file_name
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        cx.spawn_in(window, async move |this, cx| {
            let api2 = api.clone();
            let result = api::call_api(&rt, move || async move {
                api2.open_media_stream(&path, size).await
            })
            .await;
            match result {
                Ok(stream) => {
                    let handle = start_player(stream, extension, rt.clone());
                    let wake_rx = handle.wake_receiver();
                    let status = handle.status();
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.opening = false;
                        this.status = status;
                        this.player = Some(handle);
                        this.update_target_size(window);
                        this.spawn_event_loop(wake_rx, window, cx);
                        cx.notify();
                    });
                }
                Err(e) => {
                    let message = format!("打开视频流失败: {}", e.message());
                    let _ = this.update_in(cx, |this, _window, cx| {
                        this.opening = false;
                        this.open_error = Some(message);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn spawn_event_loop(
        &mut self,
        wake_rx: async_channel::Receiver<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.playback_generation;
        cx.spawn_in(window, async move |this, cx| {
            while wake_rx.recv().await.is_ok() {
                let alive = this
                    .update_in(cx, |this, window, cx| {
                        if this.playback_generation != generation {
                            return false;
                        }
                        this.on_player_wake(window, cx);
                        this.player.is_some()
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();

        // 播放线程同步读网络块时会阻塞,没有状态唤醒;独立轮询心跳判断缓冲卡顿
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(BUFFERING_POLL_INTERVAL).await;
                let alive = this
                    .update_in(cx, |this, _window, cx| {
                        if this.playback_generation != generation || this.player.is_none() {
                            return false;
                        }
                        let stalled = this.status.state == PlaybackState::Playing
                            && !this.opening
                            && this.last_player_wake.elapsed() >= BUFFERING_STALL_DELAY;
                        if this.buffering != stalled {
                            this.buffering = stalled;
                            if stalled {
                                tracing::info!(
                                    "缓冲 loading 生效: 播放线程超过 {:?} 无心跳, 显示缓冲提示",
                                    BUFFERING_STALL_DELAY
                                );
                            } else {
                                tracing::info!("缓冲 loading 结束: 隐藏缓冲提示");
                            }
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_player_wake(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(player) = &self.player else {
            return;
        };
        self.last_player_wake = Instant::now();
        if self.buffering {
            self.buffering = false;
            tracing::info!("缓冲 loading 结束: 收到播放线程心跳, 隐藏缓冲提示");
        }
        let status = player.status();
        if status.seeking != self.last_seeking {
            self.last_seeking = status.seeking;
            if status.seeking {
                tracing::info!("定位 loading 生效: 显示定位提示");
            } else {
                tracing::info!("定位 loading 结束: 隐藏定位提示");
            }
        }
        if status.frame_seq != self.status.frame_seq {
            self.frame = status.frame.clone();
        }
        let duration = status.duration.max(0.0) as f32;
        let position = if let Some(drag) = self.dragging_progress {
            drag
        } else {
            status.position.max(0.0) as f32
        };
        let progress = self.progress_slider.clone();
        let dragging_progress = self.dragging_progress.is_some();
        progress.update(cx, |slider, cx| {
            if duration > 0.0 && (slider.max_value() - duration).abs() > 0.05 {
                slider.set_max(duration, window, cx);
            }
            if !dragging_progress {
                slider.set_value(position.min(duration.max(0.0)), window, cx);
            }
        });
        let volume = if status.muted { 0.0 } else { status.volume };
        let dragging_volume = self.dragging_volume.is_some();
        if !dragging_volume {
            let volume_slider = self.volume_slider.clone();
            volume_slider.update(cx, |slider, cx| {
                slider.set_value(volume.clamp(0.0, 1.0), window, cx);
            });
        }
        self.status = status;
        cx.notify();
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if let Some(player) = &self.player {
            player.toggle_play();
        }
        cx.notify();
    }

    /// 按窗口显示尺寸(设备像素)通知播放线程缩放解码输出,避免 4K 帧整帧转换与上传。
    fn update_target_size(&self, window: &Window) {
        let Some(player) = &self.player else {
            return;
        };
        let viewport = window.viewport_size();
        let scale = window.scale_factor();
        let mut width = (f32::from(viewport.width) * scale).max(2.0);
        let mut height = (f32::from(viewport.height) * scale).max(2.0);
        const MAX_LONG_SIDE: f32 = 2560.0;
        let long_side = width.max(height);
        if long_side > MAX_LONG_SIDE {
            let factor = MAX_LONG_SIDE / long_side;
            width *= factor;
            height *= factor;
        }
        player.set_target_size(width.round() as u32, height.round() as u32);
    }

    fn seek_by(&mut self, delta_ms: i64, cx: &mut Context<Self>) {
        if let Some(player) = &self.player {
            player.seek_by_ms(delta_ms);
        }
        cx.notify();
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        if let Some(player) = &self.player {
            player.toggle_mute();
        }
        cx.notify();
    }

    fn set_speed(&mut self, speed: f64, cx: &mut Context<Self>) {
        if let Some(player) = &self.player {
            player.set_speed(speed);
        }
        cx.notify();
    }

    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_playback(window, cx);
        if self.is_audio {
            return;
        }
        if let Some(idx) = self.subtitle_candidates.iter().position(|item| item.same_name) {
            if matches!(self.active_subtitle, ActiveSubtitle::Off) {
                self.request_external_subtitle(idx, true, cx);
            }
        }
    }

    fn load_subtitle_candidates(&mut self, cx: &mut Context<Self>) {
        let rt = self.rt.clone();
        let api = self.api.clone();
        let dir = self.file_dir.clone();
        let name = self.file_name.clone();
        cx.spawn(async move |this, cx| {
            let api2 = api.clone();
            let result = api::call_api(&rt, move || async move {
                api2.list_subtitles(&dir, &name).await
            })
            .await;
            let Ok(list) = result else {
                return;
            };
            let auto_index = list.iter().position(|item| item.same_name);
            let _ = this.update(cx, |this, cx| {
                this.subtitle_candidates = list;
                this.subtitle_cache = vec![None; this.subtitle_candidates.len()];
                if let Some(idx) = auto_index {
                    this.request_external_subtitle(idx, true, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_subtitles_off(&mut self, cx: &mut Context<Self>) {
        self.active_subtitle = ActiveSubtitle::Off;
        self.pending_subtitle_request = None;
        if let Some(player) = &self.player {
            player.select_embedded_subtitle(None);
        }
        cx.notify();
    }

    fn select_embedded_subtitle(&mut self, id: u32, cx: &mut Context<Self>) {
        self.active_subtitle = ActiveSubtitle::Embedded(id);
        self.pending_subtitle_request = None;
        if let Some(player) = &self.player {
            player.select_embedded_subtitle(Some(id));
        }
        cx.notify();
    }

    fn request_external_subtitle(&mut self, index: usize, auto: bool, cx: &mut Context<Self>) {
        let Some(info) = self.subtitle_candidates.get(index).cloned() else {
            return;
        };
        if auto && !matches!(self.active_subtitle, ActiveSubtitle::Off) {
            return;
        }
        if matches!(self.subtitle_cache.get(index), Some(Some(_))) {
            self.active_subtitle = ActiveSubtitle::External(index);
            self.pending_subtitle_request = None;
            if let Some(player) = &self.player {
                player.select_embedded_subtitle(None);
            }
            cx.notify();
            return;
        }
        if self.pending_subtitle_request == Some(index) {
            return;
        }
        self.pending_subtitle_request = Some(index);
        if !auto {
            self.active_subtitle = ActiveSubtitle::External(index);
            if let Some(player) = &self.player {
                player.select_embedded_subtitle(None);
            }
        }
        cx.notify();
        let rt = self.rt.clone();
        let api = self.api.clone();
        let path = info.path.clone();
        let size = info.size;
        let name = info.name.clone();
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let api2 = api.clone();
            let result = api::call_api(&rt, move || async move {
                api2.read_text(&path, size, SUBTITLE_MAX_BYTES).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.pending_subtitle_request == Some(index) {
                    this.pending_subtitle_request = None;
                }
                match result {
                    Ok(text) => {
                        let cues = Arc::new(subtitle::parse_subtitle(&name, &text.content));
                        if this.subtitle_cache.len() <= index {
                            this.subtitle_cache.resize_with(index + 1, || None);
                        }
                        this.subtitle_cache[index] = Some(LoadedSubtitle { cues });
                        let still_selected = this.active_subtitle == ActiveSubtitle::External(index)
                            || (auto
                                && matches!(this.active_subtitle, ActiveSubtitle::Off)
                                && this.pending_subtitle_request.is_none());
                        if still_selected {
                            this.active_subtitle = ActiveSubtitle::External(index);
                            if let Some(player) = &this.player {
                                player.select_embedded_subtitle(None);
                            }
                        }
                    }
                    Err(e) => {
                        if this.active_subtitle == ActiveSubtitle::External(index) {
                            this.active_subtitle = ActiveSubtitle::Off;
                        }
                        let message = format!("字幕加载失败: {}", e.message());
                        let _ = window_handle.update(cx, |_, window, cx| {
                            toast::show(window, cx, ToastKind::Error, message);
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn effective_position(&self) -> f64 {
        if let Some(drag) = self.dragging_progress {
            drag as f64
        } else {
            self.status.position.max(0.0)
        }
    }

    fn current_subtitle_text(&self) -> Option<String> {
        match self.active_subtitle {
            ActiveSubtitle::Off => None,
            ActiveSubtitle::Embedded(_) => self.status.embedded_text.clone(),
            ActiveSubtitle::External(index) => {
                let loaded = self.subtitle_cache.get(index)?.as_ref()?;
                let pos_ms = (self.effective_position() * 1000.0) as u64;
                subtitle::active_text(&loaded.cues, pos_ms).map(str::to_string)
            }
        }
    }

    fn error_text(&self) -> Option<String> {
        if let Some(err) = &self.open_error {
            return Some(err.clone());
        }
        if self.status.state == PlaybackState::Error {
            return Some(
                self.status
                    .error
                    .clone()
                    .unwrap_or_else(|| "播放失败".into()),
            );
        }
        None
    }

    fn time_text(secs: f64) -> String {
        if !secs.is_finite() || secs <= 0.0 {
            return "00:00".into();
        }
        let total = secs.floor() as u64;
        let h = total / 3600;
        let m = (total % 3600) / 60;
        let s = total % 60;
        if h > 0 {
            format!("{h}:{m:02}:{s:02}")
        } else {
            format!("{m:02}:{s:02}")
        }
    }

    fn render_header(&self, p: &Palette) -> AnyElement {
        let download = self.on_download.clone();
        let mut meta = format!(
            "{} · {}",
            util::file_type(&self.file_name),
            util::format_size(self.file_size)
        );
        if self.is_audio {
            if self.status.duration > 0.0 {
                meta.push_str(&format!(" · {}", Self::time_text(self.status.duration)));
            }
        } else if self.status.video_width > 0 && self.status.video_height > 0 {
            meta.push_str(&format!(
                " · {}×{}",
                self.status.video_width, self.status.video_height
            ));
        }
        h_flex()
            .h(px(56.))
            .px(space::XL)
            .gap(space::SM)
            .items_center()
            .flex_shrink_0()
            .child(
                div()
                    .flex_shrink_0()
                    .child(file_icons::render_icon(&self.file_name, false, 22.)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .truncate()
                            .text_size(font::MD)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .child(self.file_name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(font::XS)
                            .text_color(p.muted)
                            .child(meta),
                    ),
            )
            .when_some(self.status.notice.clone(), |row, notice| {
                row.child(
                    div()
                        .max_w(px(240.))
                        .truncate()
                        .text_size(font::XS)
                        .text_color(p.warning_text)
                        .child(notice),
                )
            })
            .child(
                Button::new("video-download")
                    .secondary()
                    .small()
                    .icon(IconName::Download)
                    .label("下载")
                    .on_click(move |_, window, cx| download(window, cx)),
            )
            .into_any_element()
    }

    fn audio_mode(&self) -> bool {
        self.is_audio || self.status.audio_only
    }

    fn render_video_area(
        &self,
        p: &Palette,
        fullscreen: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let audio_mode = self.audio_mode();
        let error = self.error_text();
        let waiting_first_frame = !audio_mode
            && self.player.is_some()
            && self.frame.is_none()
            && error.is_none()
            && !matches!(
                self.status.state,
                PlaybackState::Paused | PlaybackState::Finished
            );
        let buffering_or_seeking = !audio_mode
            && self.player.is_some()
            && error.is_none()
            && (self.buffering || self.status.seeking)
            && !matches!(
                self.status.state,
                PlaybackState::Paused | PlaybackState::Finished
            );
        let show_loading = self.opening || waiting_first_frame || buffering_or_seeking;
        let loading_text = if audio_mode {
            "正在连接音频流…"
        } else if self.opening || waiting_first_frame {
            "正在连接视频流…"
        } else if self.status.seeking {
            "正在定位…"
        } else {
            "正在缓冲…"
        };
        let subtitle_text = if audio_mode {
            None
        } else {
            self.current_subtitle_text()
        };
        let subtitle_bottom = if fullscreen { px(132.) } else { px(22.) };

        let mut area = div().relative().flex_1().min_h_0().overflow_hidden();
        if audio_mode {
            area = area.bg(linear_gradient(
                145.,
                linear_color_stop(rgb(0x1E3A8A), 0.0),
                linear_color_stop(rgb(0x0B1020), 1.0),
            ));
        } else {
            area = area.bg(rgb(0x0B0D12));
        }

        if audio_mode {
            let (state_label, show_audio_spinner) = if self.opening || self.player.is_none() {
                if self.open_error.is_some() {
                    ("连接失败", false)
                } else {
                    ("正在连接音频流…", false)
                }
            } else if self.status.seeking {
                ("正在定位…", true)
            } else if self.buffering && self.status.state == PlaybackState::Playing {
                ("正在缓冲…", true)
            } else {
                match self.status.state {
                    PlaybackState::Playing => ("正在播放", false),
                    PlaybackState::Paused => ("已暂停", false),
                    PlaybackState::Finished => ("播放结束", false),
                    PlaybackState::Error => ("播放失败", false),
                    PlaybackState::Loading => ("正在缓冲…", true),
                }
            };
            area = area.child(
                v_flex()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .items_center()
                    .justify_center()
                    .gap(space::LG)
                    .px(space::XL)
                    .child(
                        div()
                            .size(px(148.))
                            .rounded_full()
                            .bg(rgb(0xFFFFFF).alpha(0.10))
                            .border_1()
                            .border_color(rgb(0xFFFFFF).alpha(0.16))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::Music2)
                                    .size(px(64.))
                                    .text_color(rgb(0xBFDBFE)),
                            ),
                    )
                    .child(
                        div()
                            .max_w(px(520.))
                            .truncate()
                            .text_size(font::LG)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xFFFFFF))
                            .child(self.file_name.clone()),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .when(show_audio_spinner, |row| {
                                row.child(
                                    Spinner::new()
                                        .with_size(px(14.))
                                        .color(rgb(0xFFFFFF).alpha(0.75).into()),
                                )
                            })
                            .child(
                                div()
                                    .text_size(font::SM)
                                    .text_color(rgb(0xFFFFFF).alpha(0.62))
                                    .child(state_label),
                            ),
                    ),
            );
        } else {
            let surface_view = cx.entity().downgrade();
            let mut surface = div()
                .id("video-surface")
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h_full()
                .on_double_click(move |_, window, cx| {
                    window.toggle_fullscreen();
                    let _ = surface_view.update(cx, |_, cx| cx.notify());
                });
            if let Some(frame) = &self.frame {
                surface = surface.child(
                    img(frame.clone())
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h_full()
                        .object_fit(ObjectFit::Contain),
                );
            }
            area = area.child(surface);
        }

        if let Some(text) = subtitle_text {
            area = area.child(
                div()
                    .absolute()
                    .bottom(subtitle_bottom)
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .max_w(px(840.))
                            .px(space::MD)
                            .py(px(6.))
                            .rounded(radius::SM)
                            .bg(rgb(0x000000).alpha(0.58))
                            .text_color(rgb(0xFFFFFF))
                            .text_size(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_center()
                            .child(text),
                    ),
            );
        }

        if show_loading {
            area = area.child(
                v_flex()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .items_center()
                    .justify_center()
                    .gap(space::MD)
                    .text_size(font::MD)
                    .text_color(rgb(0xFFFFFF).alpha(0.82))
                    .when(!audio_mode && self.frame.is_some(), |overlay| {
                        overlay.bg(rgb(0x000000).alpha(0.42))
                    })
                    .child(Spinner::new().with_size(px(28.)).color(rgb(0xFFFFFF).alpha(0.85).into()))
                    .child(loading_text),
            );
        } else if let Some(error) = error {
            let retry_view = cx.entity().downgrade();
            let download = self.on_download.clone();
            area = area.child(
                v_flex()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .items_center()
                    .justify_center()
                    .gap(space::MD)
                    .px(space::XL)
                    .child(
                        Icon::new(IconName::CircleAlert)
                            .size(icon::XL)
                            .text_color(rgb(0xFCA5A5)),
                    )
                    .child(
                        div()
                            .max_w(px(520.))
                            .text_center()
                            .text_size(font::MD)
                            .text_color(rgb(0xFFFFFF).alpha(0.9))
                            .child(error),
                    )
                    .child(
                        h_flex()
                            .gap(space::SM)
                            .child(
                                Button::new("video-retry")
                                    .secondary()
                                    .small()
                                    .icon(IconName::RefreshCw)
                                    .label("重试")
                                    .on_click(move |_, window, cx| {
                                        let _ = retry_view.update(cx, |this, cx| {
                                            this.retry(window, cx);
                                        });
                                    }),
                            )
                            .child(
                                Button::new("video-error-download")
                                    .primary()
                                    .small()
                                    .icon(IconName::Download)
                                    .label("下载文件")
                                    .on_click(move |_, window, cx| download(window, cx)),
                            ),
                    ),
            );
        } else {
            if self.status.seeking {
                area = area.child(
                    h_flex()
                        .absolute()
                        .top(px(16.))
                        .left_0()
                        .right_0()
                        .justify_center()
                        .child(
                            h_flex()
                                .gap(space::SM)
                                .items_center()
                                .px(space::MD)
                                .py(px(4.))
                                .rounded_full()
                                .bg(rgb(0x000000).alpha(0.55))
                                .text_size(font::XS)
                                .text_color(rgb(0xFFFFFF).alpha(0.88))
                                .child(Spinner::new().with_size(px(14.)).color(rgb(0xFFFFFF).into()))
                                .child("正在定位…"),
                        ),
                );
            }
            if matches!(
                self.status.state,
                PlaybackState::Paused | PlaybackState::Finished
            ) && (audio_mode || self.frame.is_some())
                && !self.status.seeking
            {
                let view = cx.entity().downgrade();
                area = area.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .id("video-center-play")
                                .size(px(64.))
                                .rounded_full()
                                .bg(rgb(0x000000).alpha(0.55))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(0x000000).alpha(0.72)))
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |this, cx| this.toggle_play(cx));
                                })
                                .child(
                                    Icon::new(if matches!(
                                        self.status.state,
                                        PlaybackState::Finished
                                    ) {
                                        IconName::RotateCcw
                                    } else {
                                        IconName::Play
                                    })
                                    .size(px(28.))
                                    .text_color(rgb(0xFFFFFF)),
                                ),
                        ),
                );
            }
        }

        if fullscreen {
            let controls = self.render_controls(p, true, cx);
            area = area.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .px(space::LG)
                    .pb(space::LG)
                    .child(controls),
            );
        }

        area.into_any_element()
    }

    fn render_controls(&self, p: &Palette, fullscreen: bool, cx: &mut Context<Self>) -> AnyElement {
        let playing = self.status.state == PlaybackState::Playing;
        let finished = self.status.state == PlaybackState::Finished;
        let position = self.effective_position();
        let duration = self.status.duration.max(0.0);
        let label_pos = if let Some(drag) = self.dragging_progress {
            drag as f64
        } else {
            position
        };

        let play_view = cx.entity().downgrade();
        let play_btn = Button::new("player-play")
            .ghost()
            .small()
            .icon(if playing { IconName::Pause } else { IconName::Play })
            .tooltip(if playing { "暂停" } else { "播放" })
            .on_click(move |_, _, cx| {
                let _ = play_view.update(cx, |this, cx| this.toggle_play(cx));
            });

        let back10_view = cx.entity().downgrade();
        let back10 = Button::new("player-back10")
            .ghost()
            .small()
            .icon(IconName::Rewind)
            .tooltip("快退 10 秒")
            .on_click(move |_, _, cx| {
                let _ = back10_view.update(cx, |this, cx| this.seek_by(-SEEK_STEP_MS, cx));
            });

        let fwd10_view = cx.entity().downgrade();
        let fwd10 = Button::new("player-fwd10")
            .ghost()
            .small()
            .icon(IconName::FastForward)
            .tooltip("快进 10 秒")
            .on_click(move |_, _, cx| {
                let _ = fwd10_view.update(cx, |this, cx| this.seek_by(SEEK_STEP_MS, cx));
            });

        let muted = self.status.muted || self.status.volume <= 0.001;
        let mute_view = cx.entity().downgrade();
        let mute_btn = Button::new("player-mute")
            .ghost()
            .small()
            .icon(if muted { IconName::VolumeX } else { IconName::Volume2 })
            .tooltip(if muted { "取消静音" } else { "静音" })
            .on_click(move |_, _, cx| {
                let _ = mute_view.update(cx, |this, cx| this.toggle_mute(cx));
            });

        let current_speed = self.status.speed;
        let speed_view = cx.entity().downgrade();
        let speed_btn = Button::new("player-speed")
            .ghost()
            .small()
            .label(format!("{current_speed:.2}x"))
            .tooltip("播放速度")
            .dropdown_menu_with_anchor(gpui_kit::Anchor::BottomRight, move |menu, _, _| {
                let item_for = |speed: f64| {
                    let view = speed_view.clone();
                    PopupMenuItem::new(format!("{speed:.2}x"))
                        .checked((current_speed - speed).abs() < 0.01)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| this.set_speed(speed, cx));
                        })
                };
                let mut menu = menu;
                for speed in SPEED_OPTIONS {
                    menu = menu.item(item_for(speed));
                }
                menu
            });

        let audio_mode = self.audio_mode();
        let subtitle_btn = (!audio_mode).then(|| {
            let subtitle_active = self.active_subtitle;
            let embedded_tracks = self.status.embedded_tracks.clone();
            let candidates = self.subtitle_candidates.clone();
            let cache_states: Vec<bool> = self
                .subtitle_cache
                .iter()
                .map(|item| item.is_some())
                .collect();
            let subtitle_loading = self.pending_subtitle_request.is_some();
            let subtitle_view = cx.entity().downgrade();
            Button::new("player-subtitle")
                .ghost()
                .small()
                .icon(IconName::Captions)
                .label(if subtitle_loading { "字幕…" } else { "字幕" })
                .tooltip("字幕")
                .dropdown_menu_with_anchor(gpui_kit::Anchor::BottomRight, move |menu, _, _| {
                    let view_off = subtitle_view.clone();
                    let mut menu = menu.item(
                        PopupMenuItem::new("关闭字幕")
                            .checked(matches!(subtitle_active, ActiveSubtitle::Off))
                            .on_click(move |_, _, cx| {
                                let _ = view_off.update(cx, |this, cx| this.select_subtitles_off(cx));
                            }),
                    );
                    if !embedded_tracks.is_empty() {
                        menu = menu.item(PopupMenuItem::separator()).item(PopupMenuItem::label("内嵌字幕"));
                        for track in &embedded_tracks {
                            let view = subtitle_view.clone();
                            let id = track.id;
                            let label = format!("{} · {}", track.name, track.codec);
                            menu = menu.item(
                                PopupMenuItem::new(label)
                                    .checked(matches!(subtitle_active, ActiveSubtitle::Embedded(x) if x == id))
                                    .on_click(move |_, _, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            this.select_embedded_subtitle(id, cx)
                                        });
                                    }),
                            );
                        }
                    }
                    if !candidates.is_empty() {
                        menu = menu.item(PopupMenuItem::separator()).item(PopupMenuItem::label("外挂字幕"));
                        for (index, info) in candidates.iter().enumerate() {
                            let view = subtitle_view.clone();
                            let label = if info.same_name {
                                format!("{}（同名）", info.name)
                            } else {
                                info.name.clone()
                            };
                            let loaded = cache_states.get(index).copied().unwrap_or(false);
                            let label = if loaded { label } else { format!("{label} · 加载") };
                            menu = menu.item(
                                PopupMenuItem::new(label)
                                    .checked(matches!(subtitle_active, ActiveSubtitle::External(i) if i == index))
                                    .on_click(move |_, _, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            this.request_external_subtitle(index, false, cx)
                                        });
                                    }),
                            );
                        }
                    }
                    menu
                })
        });

        let fullscreen_btn = {
            let fullscreen_view = cx.entity().downgrade();
            Button::new("player-fullscreen")
                .ghost()
                .small()
                .icon(if fullscreen { IconName::Minimize } else { IconName::Maximize })
                .tooltip(if fullscreen { "退出全屏" } else { "全屏" })
                .on_click(move |_, window, cx| {
                    window.toggle_fullscreen();
                    let _ = fullscreen_view.update(cx, |_, cx| cx.notify());
                })
        };

        let progress_slider = self.progress_slider.clone();
        let volume_slider = self.volume_slider.clone();

        let panel = v_flex()
            .gap(px(4.))
            .px(space::LG)
            .pt(px(8.))
            .pb(space::MD);
        let panel = if fullscreen {
            panel
                .rounded(radius::LG)
                .bg(p.card)
                .border_1()
                .border_color(p.border)
        } else {
            panel
                .flex_shrink_0()
                .bg(p.card)
                .border_t_1()
                .border_color(p.border)
        };
        panel
            .child(
                h_flex()
                    .gap(space::SM)
                    .items_center()
                    .child(
                        div()
                            .w(px(46.))
                            .text_right()
                            .text_size(font::XS)
                            .text_color(p.muted)
                            .child(Self::time_text(label_pos)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Slider::new(&progress_slider).horizontal().bg(p.primary).text_color(p.primary_text)),
                    )
                    .child(
                        div()
                            .w(px(46.))
                            .text_size(font::XS)
                            .text_color(p.muted)
                            .child(Self::time_text(duration)),
                    ),
            )
            .child(
                h_flex()
                    .gap(space::XXS)
                    .items_center()
                    .child(play_btn)
                    .child(back10)
                    .child(fwd10)
                    .when(finished, |row| {
                        row.child(
                            div()
                                .px(space::SM)
                                .text_size(font::XS)
                                .text_color(p.muted)
                                .child("播放结束"),
                        )
                    })
                    .child(div().flex_1())
                    .child(mute_btn)
                    .child(
                        div()
                            .w(px(84.))
                            .child(Slider::new(&volume_slider).horizontal().bg(p.primary).text_color(p.primary_text)),
                    )
                    .child(speed_btn)
                    .when_some(subtitle_btn, |row, btn| row.child(btn))
                    .child(fullscreen_btn),
            )
            .into_any_element()
    }

    fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            if window.is_fullscreen() {
                window.toggle_fullscreen();
                cx.notify();
            }
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        match key {
            "space" => self.toggle_play(cx),
            "left" => self.seek_by(-SEEK_STEP_MS, cx),
            "right" => self.seek_by(SEEK_STEP_MS, cx),
            "f" | "f11" => {
                window.toggle_fullscreen();
                cx.notify();
            }
            _ => {}
        }
    }
}

impl Render for VideoPlayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_target_size(window);
        let p = design::palette(cx);
        let fullscreen = window.is_fullscreen();
        let key_view = cx.entity().downgrade();
        let base = div()
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .overflow_hidden()
            .bg(if fullscreen { rgb(0x0B0D12).into() } else { p.card })
            .track_focus(&self.focus_handle)
            .on_key_down(move |event, window, cx| {
                let _ = key_view.update(cx, |this, cx| this.on_key_down(event, window, cx));
            });
        if fullscreen {
            base.child(self.render_video_area(&p, true, cx))
        } else {
            base.child(app_title_bar::render(p.card, |_, window, _| {
                window.remove_window()
            }))
            .child(self.render_header(&p))
            .child(self.render_video_area(&p, false, cx))
            .child(self.render_controls(&p, false, cx))
        }
    }
}
