//! 内置视频播放引擎:网盘 Range 流 + Symphonia 解封装/音频解码 + OpenH264 视频解码 + CPAL 输出。

pub mod audio;
pub mod engine;
pub mod h264;
pub mod keyframes;
pub mod source;
pub mod subtitle;
pub mod video;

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
    wake_tx: Sender<()>,
}

impl PlayerShared {
    fn new(wake_tx: Sender<()>) -> Self {
        Self {
            status: Mutex::new(PlayerStatus::default()),
            wake_tx,
        }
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
