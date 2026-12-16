//! 内置视频播放引擎:网盘 Range 流 + Symphonia 解封装 + FFmpeg/Media Foundation 视频硬解 + CPAL 输出。

pub mod audio;
pub mod convert;
pub mod engine;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod ffmpeg;
pub mod h264;
pub mod keyframes;
#[cfg(target_os = "windows")]
pub mod mf;
pub mod source;
pub mod subtitle;
pub mod video;
pub(crate) mod worker;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use async_channel::{Receiver, Sender};
use gpui_kit::RenderImage;
use purepan_backend::media::MediaStream;
use tokio::runtime::Handle;
use tracing::error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Loading,
    Playing,
    Paused,
    Finished,
    Error,
}

#[derive(Debug, Clone)]
pub struct EmbeddedSubtitleTrack {
    pub id: u32,
    pub name: String,
    pub codec: String,
}

#[derive(Clone)]
pub struct PlayerStatus {
    pub state: PlaybackState,
    pub position: f64,
    pub duration: f64,
    pub volume: f32,
    pub muted: bool,
    pub speed: f64,
    pub video_width: u32,
    pub video_height: u32,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub embedded_tracks: Vec<EmbeddedSubtitleTrack>,
    pub embedded_text: Option<String>,
    pub frame_seq: u64,
    pub frame: Option<Arc<RenderImage>>,
    pub seeking: bool,
    /// 纯音频播放(音乐):无视频轨道,界面展示音频封面而非视频画面。
    pub audio_only: bool,
}

impl Default for PlayerStatus {
    fn default() -> Self {
        Self {
            state: PlaybackState::Loading,
            position: 0.0,
            duration: 0.0,
            volume: 1.0,
            muted: false,
            speed: 1.0,
            video_width: 0,
            video_height: 0,
            error: None,
            notice: None,
            embedded_tracks: Vec::new(),
            embedded_text: None,
            frame_seq: 0,
            frame: None,
            seeking: false,
            audio_only: false,
        }
    }
}

pub enum PlayerCommand {
    TogglePlay,
    SeekMs(u64),
    SeekByMs(i64),
    SetVolume(f32),
    ToggleMute,
    SetSpeed(f64),
    SelectEmbeddedSubtitle(Option<u32>),
    Stop,
}

pub struct PlayerShared {
    pub(crate) status: Mutex<PlayerStatus>,
    target_px: convert::SharedTarget,
    wake_tx: Sender<()>,
}

impl PlayerShared {
    fn new(wake_tx: Sender<()>) -> Self {
        Self {
            status: Mutex::new(PlayerStatus::default()),
            target_px: convert::shared_target(1920, 1080),
            wake_tx,
        }
    }

    pub(crate) fn target_px(&self) -> convert::SharedTarget {
        self.target_px.clone()
    }

    pub fn set_target_size(&self, width: u32, height: u32) {
        self.target_px
            .store(convert::encode_target(width, height), Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> PlayerStatus {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub(crate) fn update<F: FnOnce(&mut PlayerStatus)>(&self, f: F) {
        if let Ok(mut guard) = self.status.lock() {
            f(&mut guard);
        }
        self.notify();
    }

    pub(crate) fn notify(&self) {
        let _ = self.wake_tx.try_send(());
    }

    pub(crate) fn set_error(&self, message: String) {
        self.update(|st| {
            st.state = PlaybackState::Error;
            st.error = Some(message);
            st.seeking = false;
        });
    }
}

pub struct PlayerHandle {
    shared: Arc<PlayerShared>,
    cmd_tx: std::sync::mpsc::Sender<PlayerCommand>,
    wake_rx: Receiver<()>,
}

impl PlayerHandle {
    pub fn status(&self) -> PlayerStatus {
        self.shared.snapshot()
    }

    pub fn wake_receiver(&self) -> Receiver<()> {
        self.wake_rx.clone()
    }

    pub fn send(&self, cmd: PlayerCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn toggle_play(&self) {
        self.send(PlayerCommand::TogglePlay);
    }

    /// 通知播放线程当前显示区域尺寸(设备像素),用于按窗口分辨率缩放解码输出。
    pub fn set_target_size(&self, width: u32, height: u32) {
        self.shared.set_target_size(width, height);
    }
    pub fn seek_ms(&self, ms: u64) {
        self.send(PlayerCommand::SeekMs(ms));
    }
    pub fn seek_by_ms(&self, delta: i64) {
        self.send(PlayerCommand::SeekByMs(delta));
    }
    pub fn set_volume(&self, volume: f32) {
        self.send(PlayerCommand::SetVolume(volume));
    }
    pub fn toggle_mute(&self) {
        self.send(PlayerCommand::ToggleMute);
    }
    pub fn set_speed(&self, speed: f64) {
        self.send(PlayerCommand::SetSpeed(speed));
    }
    pub fn select_embedded_subtitle(&self, id: Option<u32>) {
        self.send(PlayerCommand::SelectEmbeddedSubtitle(id));
    }
    pub fn stop(&self) {
        let _ = self.cmd_tx.send(PlayerCommand::Stop);
    }
}

impl Drop for PlayerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start_player(stream: MediaStream, extension: String, rt: Handle) -> PlayerHandle {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
    let (wake_tx, wake_rx) = async_channel::bounded(1);
    let shared = Arc::new(PlayerShared::new(wake_tx));
    let thread_shared = shared.clone();
    let spawn_result = std::thread::Builder::new()
        .name("purepan-player".into())
        .spawn(move || {
            if let Err(err) = engine::run(stream, extension, rt, cmd_rx, thread_shared.clone()) {
                error!("媒体播放失败: {err:#}");
                thread_shared.set_error(format!("{err:#}"));
            }
            thread_shared.notify();
        });
    if let Err(err) = spawn_result {
        shared.set_error(format!("启动播放线程失败: {err}"));
    }
    PlayerHandle {
        shared,
        cmd_tx,
        wake_rx,
    }
}
