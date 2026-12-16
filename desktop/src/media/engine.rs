//! 播放线程主循环:解封装、音视频解码、音画同步与命令处理。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use gpui_kit::RenderImage;
use purepan_backend::media::MediaStream;
use symphonia::core::codecs::audio::well_known as audio_codec;
use symphonia::core::codecs::audio::{
    AudioCodecParameters, AudioDecoder, AudioDecoderOptions,
};
use symphonia::core::codecs::subtitle::well_known as sub_codec;
use symphonia::core::codecs::video::well_known as video_codec;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{
    FormatOptions, FormatReader, SeekMode, SeekTo, Track, TrackType,
};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Duration as SphDuration, Time, TimeBase, Timestamp};
use tokio::runtime::Handle;
use tracing::{debug, info, warn};

use super::audio::AudioOutput;
use super::h264::DecodedVideoFrame;
use super::keyframes::{mkv_keyframe_times, mp4_keyframe_times};
use super::source::RemoteMediaSource;
use super::subtitle;
use super::video::{mp4_video_codec_hint, VideoCodec};
use super::worker::{VideoOut, VideoWorker, WorkerConfig};
use super::{
    EmbeddedSubtitleTrack, PlaybackState, PlayerCommand, PlayerShared,
};

const STATUS_INTERVAL: Duration = Duration::from_millis(100);
const AUDIO_BUFFER_LIMIT_SECS: f64 = 1.5;
const MAX_READY_FRAMES: usize = 4;

struct VideoTrackInfo {
    id: u32,
    time_base: Option<TimeBase>,
    codec: VideoCodec,
    extra_data: Vec<u8>,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmbeddedCodec {
    Utf8,
    Ass,
    Ssa,
    Vtt,
}

impl EmbeddedCodec {
    fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Ass => "ASS",
            Self::Ssa => "SSA",
            Self::Vtt => "WebVTT",
        }
    }
}

struct SubtitleTrackState {
    id: u32,
    codec: EmbeddedCodec,
    time_base: Option<TimeBase>,
}

struct TrueHdState {
    stream: truehd::process::stream::StreamDecoder,
}

impl TrueHdState {
    fn new() -> std::result::Result<Self, String> {
        Ok(Self {
            stream: truehd::process::stream::StreamDecoder::default(),
        })
    }

    fn reset(&mut self) {
        self.stream.reset();
    }
}

struct AacDecoderState {
    asc: Vec<u8>,
    decoder: syom::Decoder,
}

impl AacDecoderState {
    fn new(asc: Vec<u8>) -> std::result::Result<Self, String> {
        let decoder = syom::Decoder::from_asc(&asc, syom::DecodeOptions::audio())
            .map_err(|e| e.to_string())?;
        Ok(Self { asc, decoder })
    }

    fn reset(&mut self) {
        if let Ok(decoder) = syom::Decoder::from_asc(&self.asc, syom::DecodeOptions::audio()) {
            self.decoder = decoder;
        }
    }
}

enum AudioDecoderKind {
    Symphonia(Box<dyn AudioDecoder>),
    Aac(Box<AacDecoderState>),
    Dolby(Box<filmcraft_ac3::Decoder>),
    TrueHd(Box<TrueHdState>),
    Opus(Box<filmcraft_opus::Decoder>),
    Dts(Option<Box<oxideav_dts::CoreStreamDecoder>>),
}

fn create_audio_decoder(
    params: &AudioCodecParameters,
) -> std::result::Result<AudioDecoderKind, String> {
    if params.codec == audio_codec::CODEC_ID_AAC {
        let asc = aac_asc_from_params(params)
            .ok_or_else(|| "AAC 缺少音频配置信息".to_string())?;
        return AacDecoderState::new(asc).map(|state| AudioDecoderKind::Aac(Box::new(state)));
    }
    if params.codec == audio_codec::CODEC_ID_AC3 || params.codec == audio_codec::CODEC_ID_EAC3 {
        return Ok(AudioDecoderKind::Dolby(Box::new(filmcraft_ac3::Decoder::new())));
    }
    if params.codec == audio_codec::CODEC_ID_DCA {
        return Ok(AudioDecoderKind::Dts(None));
    }
    if params.codec == audio_codec::CODEC_ID_TRUEHD {
        return TrueHdState::new().map(|state| AudioDecoderKind::TrueHd(Box::new(state)));
    }
    if params.codec == audio_codec::CODEC_ID_OPUS {
        let head = match params.extra_data.as_deref() {
            Some(data) if data.starts_with(b"OpusHead") => {
                filmcraft_opus::OpusHead::parse(data).map_err(|e| e.to_string())?
            }
            Some(data) => filmcraft_opus::OpusHead::from_dops(data).map_err(|e| e.to_string())?,
            None => {
                let channels = params
                    .channels
                    .as_ref()
                    .map(|c| c.count())
                    .unwrap_or(2)
                    .clamp(1, 2);
                filmcraft_opus::OpusHead::simple(channels).map_err(|e| e.to_string())?
            }
        };
        let mut decoder =
            filmcraft_opus::Decoder::from_head(head, 48_000).map_err(|e| e.to_string())?;
        decoder.set_phase_inversion_disabled(true);
        return Ok(AudioDecoderKind::Opus(Box::new(decoder)));
    }
    symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map(AudioDecoderKind::Symphonia)
        .map_err(|e| e.to_string())
}

struct AudioState {
    track_id: u32,
    time_base: Option<TimeBase>,
    params: AudioCodecParameters,
    decoder: AudioDecoderKind,
    output: AudioOutput,
    resampler: LinearResampler,
    anchor_pts: f64,
    anchor_frame: u64,
    /// 下一包有效音频的容器 PTS 作为音频时钟起点(与视频真实 PTS 对齐)
    anchor_on_first_packet: bool,
}

struct PendingFrame {
    pts: f64,
    width: u32,
    height: u32,
    image: Arc<RenderImage>,
}

/// 线性重采样器(跨包保持状态),同时处理倍速播放。
struct LinearResampler {
    prev: Option<[f32; 2]>,
    pending_pos: f64,
}

impl LinearResampler {
    fn new() -> Self {
        Self {
            prev: None,
            pending_pos: 0.0,
        }
    }

    fn reset(&mut self) {
        self.prev = None;
        self.pending_pos = 0.0;
    }

    fn process(&mut self, frames: &[[f32; 2]], step: f64) -> Vec<f32> {
        let mut out = Vec::new();
        if frames.is_empty() || !step.is_finite() || step <= 0.0 {
            return out;
        }
        let n = frames.len();
        let nf = n as f64;
        let mut p = self.pending_pos;
        if self.prev.is_none() && p < 0.0 {
            p = 0.0;
        }
        loop {
            if p >= nf {
                break;
            }
            let i = p.floor() as i64;
            let frac = (p - i as f64) as f32;
            let a = if i < 0 {
                self.prev.unwrap_or(frames[0])
            } else if i as usize >= n {
                break;
            } else {
                frames[i as usize]
            };
            let next_i = i + 1;
            let b = if next_i < 0 {
                self.prev.unwrap_or(frames[0])
            } else if next_i as usize >= n {
                break;
            } else {
                frames[next_i as usize]
            };
            out.push(a[0] + (b[0] - a[0]) * frac);
            out.push(a[1] + (b[1] - a[1]) * frac);
            p += step;
        }
        self.pending_pos = p - nf;
        self.prev = Some(frames[n - 1]);
        out
    }
}

struct Engine {
    shared: Arc<PlayerShared>,
    cmd_rx: std::sync::mpsc::Receiver<PlayerCommand>,
    format: Box<dyn FormatReader>,
    video: VideoTrackInfo,
    video_worker: Option<VideoWorker>,
    pending_video_packet: Option<(Vec<u8>, f64)>,
    video_flush_sent: bool,
    video_worker_eof: bool,
    audio: Option<AudioState>,
    subtitle_tracks: Vec<SubtitleTrackState>,
    active_embedded_sub: Option<u32>,
    embedded_cues: VecDeque<(f64, f64, String)>,
    embedded_active_text: Option<String>,
    duration: f64,
    speed: f64,
    volume: f32,
    muted: bool,
    paused: bool,
    finished: bool,
    eof: bool,
    seeking: bool,
    pending_frame: Option<PendingFrame>,
    seek_drop_before: Option<f64>,
    force_show_paused_frame: bool,
    last_frame_pts: Option<f64>,
    frame_seq: u64,
    wall_anchor_pts: f64,
    wall_anchor_instant: Option<Instant>,
    keyframes: Option<Vec<f64>>,
    mkv_seek_quirks: bool,
    frame_duration: f64,
    frame_duration_shared: Arc<AtomicU64>,
    frame_duration_known: bool,
    ready_frames: VecDeque<PendingFrame>,
}

pub fn run(
    stream: MediaStream,
    extension: String,
    rt: Handle,
    cmd_rx: std::sync::mpsc::Receiver<PlayerCommand>,
    shared: Arc<PlayerShared>,
) -> Result<()> {
    let len = stream.size();
    let source = RemoteMediaSource::new(stream.clone(), rt.clone(), len);
    let (keyframes, codec_hint) = match extension.as_str() {
        "mp4" | "m4v" | "mov" => {
            let probe_source = RemoteMediaSource::with_cache(
                stream.clone(),
                rt.clone(),
                len,
                source.cache(),
            );
            let keyframes = mp4_keyframe_times(probe_source, len);
            let hint_source = RemoteMediaSource::with_cache(stream, rt, len, source.cache());
            let hint = mp4_video_codec_hint(hint_source);
            (keyframes, hint)
        }
        "mkv" => {
            let probe_source = RemoteMediaSource::with_cache(stream, rt, len, source.cache());
            (mkv_keyframe_times(probe_source), None)
        }
        _ => (None, None),
    };
    run_with_source(
        Box::new(source),
        extension,
        keyframes,
        codec_hint,
        cmd_rx,
        shared,
    )
}

pub(crate) fn run_with_source(
    source: Box<dyn symphonia::core::io::MediaSource>,
    extension: String,
    keyframes: Option<Vec<f64>>,
    codec_hint: Option<(u32, VideoCodec)>,
    cmd_rx: std::sync::mpsc::Receiver<PlayerCommand>,
    shared: Arc<PlayerShared>,
) -> Result<()> {
    let mss = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if !extension.is_empty() {
        hint.with_extension(&extension);
    }
    let format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| anyhow!("无法解析视频文件(容器不受支持或文件损坏): {e}"))?;

    let has_video_track = format
        .tracks()
        .iter()
        .any(|t| matches!(t.codec_params, Some(CodecParameters::Video(_))));
    if is_audio_only_extension(&extension) || !has_video_track {
        return run_audio_only(format, cmd_rx, shared);
    }

    // 视频轨道(优先选择已接入解码器的编码;MP4 的 av01/vp09 由 hint 补齐)
    let track_codec = |track: &Track| -> Option<VideoCodec> {
        let from_params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.video())
            .and_then(|v| supported_video_codec(v.codec));
        from_params.or_else(|| {
            codec_hint
                .filter(|(id, _)| *id == track.id)
                .map(|(_, codec)| codec)
        })
    };
    let video_track = format
        .tracks()
        .iter()
        .filter(|t| matches!(t.codec_params, Some(CodecParameters::Video(_))))
        .find(|t| track_codec(t).is_some())
        .or_else(|| format.default_track(TrackType::Video))
        .or_else(|| format.first_track(TrackType::Video))
        .cloned()
        .ok_or_else(|| anyhow!("文件中没有视频轨道"))?;
    let video_params = match video_track.codec_params.clone() {
        Some(CodecParameters::Video(p)) => p,
        _ => bail!("视频轨道缺少编码信息"),
    };
    let video_codec = track_codec(&video_track).ok_or_else(|| {
        anyhow!(
            "暂不支持该视频编码({}),当前支持 H.264/HEVC/VP9/AV1,可下载后使用本地播放器观看",
            video_codec_label(video_params.codec)
        )
    })?;
    let extra_data_id = match video_codec {
        VideoCodec::H264 => video_codec::extra_data::VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG,
        VideoCodec::Hevc => video_codec::extra_data::VIDEO_EXTRA_DATA_ID_HEVC_DECODER_CONFIG,
        VideoCodec::Vp9 => video_codec::extra_data::VIDEO_EXTRA_DATA_ID_VP9_DECODER_CONFIG,
        VideoCodec::Av1 => video_codec::extra_data::VIDEO_EXTRA_DATA_ID_AV1_DECODER_CONFIG,
    };
    let extra_data = video_params
        .extra_data
        .iter()
        .find(|e| e.id == extra_data_id)
        .or_else(|| video_params.extra_data.first())
        .map(|e| e.data.to_vec())
        .unwrap_or_default();
    let video = VideoTrackInfo {
        id: video_track.id,
        time_base: video_track.time_base,
        codec: video_codec,
        extra_data,
        width: video_params.width.unwrap_or(0) as u32,
        height: video_params.height.unwrap_or(0) as u32,
    };

    // 音频轨道(解码器/输出不可用时静音播放)
    let mut notice: Option<String> = None;
    let mut audio: Option<AudioState> = None;
    let audio_track = format
        .default_track(TrackType::Audio)
        .or_else(|| format.first_track(TrackType::Audio))
        .cloned();
    if let Some(track) = audio_track {
        if let Some(CodecParameters::Audio(params)) = track.codec_params.clone() {
            match create_audio_decoder(&params) {
                Ok(decoder) => match AudioOutput::new() {
                    Ok(output) => {
                        let anchor_frame = output.played_frames();
                        audio = Some(AudioState {
                            track_id: track.id,
                            time_base: track.time_base,
                            params,
                            decoder,
                            output,
                            resampler: LinearResampler::new(),
                            anchor_pts: 0.0,
                            anchor_frame,
                            anchor_on_first_packet: true,
                        });
                    }
                    Err(e) => {
                        warn!("音频输出设备不可用,静音播放: {e:#}");
                        notice = Some("音频输出不可用,已静音播放".into());
                    }
                },
                Err(e) => {
                    warn!("音频解码器不可用,静音播放: {e}");
                    notice = Some("音频编码不受支持,已静音播放".into());
                }
            }
        }
    }

    // 内嵌字幕轨道(MKV 常见)
    let mut subtitle_tracks = Vec::new();
    let mut embedded_tracks = Vec::new();
    for track in format.tracks() {
        let Some(params) = track.codec_params.as_ref().and_then(|p| p.subtitle()) else {
            continue;
        };
        let codec = if params.codec == sub_codec::CODEC_ID_TEXT_UTF8
            || params.codec == sub_codec::CODEC_ID_SRT
        {
            EmbeddedCodec::Utf8
        } else if params.codec == sub_codec::CODEC_ID_ASS {
            EmbeddedCodec::Ass
        } else if params.codec == sub_codec::CODEC_ID_SSA {
            EmbeddedCodec::Ssa
        } else if params.codec == sub_codec::CODEC_ID_WEBVTT {
            EmbeddedCodec::Vtt
        } else {
            continue;
        };
        let idx = subtitle_tracks.len() + 1;
        let language = track
            .language
            .clone()
            .filter(|l| !l.trim().is_empty());
        let name = match &language {
            Some(lang) => format!("内嵌字幕 {idx} ({lang})"),
            None => format!("内嵌字幕 {idx}"),
        };
        subtitle_tracks.push(SubtitleTrackState {
            id: track.id,
            codec,
            time_base: track.time_base,
        });
        embedded_tracks.push(EmbeddedSubtitleTrack {
            id: track.id,
            name,
            codec: codec.label().to_string(),
        });
    }

    // 总时长
    let mut duration = 0.0f64;
    let mut frame_duration = 1.0 / 25.0;
    let mut frame_duration_known = false;
    if let (Some(tb), Some(dur), Some(frames)) = (
        video_track.time_base,
        video_track.duration,
        video_track.num_frames,
    ) {
        if frames > 0 {
            if let Some(time) = tb.calc_duration(dur) {
                let candidate = time.as_secs_f64() / frames as f64;
                if candidate.is_finite() && candidate > 0.001 && candidate < 1.0 {
                    frame_duration = candidate;
                    frame_duration_known = true;
                }
            }
        }
    }
    for track in format.tracks() {
        if let Some(secs) = track_duration_secs(track) {
            if secs.is_finite() && secs > duration {
                duration = secs;
            }
        }
    }
    let info = format.media_info();
    if let (Some(tb), Some(dur)) = (info.time_base, info.duration) {
        if let Some(time) = tb.calc_duration(dur) {
            let secs = time.as_secs_f64();
            if secs.is_finite() && secs > duration {
                duration = secs;
            }
        }
    }
    info!(
        "视频播放初始化完成: duration={:.2}s, codec={:?}, video={}x{}, audio={}, 内嵌字幕={}",
        duration,
        video.codec,
        video.width,
        video.height,
        audio.is_some(),
        embedded_tracks.len()
    );

    let frame_duration_shared = Arc::new(AtomicU64::new(frame_duration.to_bits()));
    let video_worker = Some(VideoWorker::spawn(WorkerConfig {
        codec: video.codec,
        extra_data: video.extra_data.clone(),
        width: video.width,
        height: video.height,
        target: shared.target_px(),
        base_pts: 0.0,
        frame_duration: frame_duration_shared.clone(),
    })?);
    let mut engine = Engine {
        shared: shared.clone(),
        cmd_rx,
        format,
        video,
        video_worker,
        pending_video_packet: None,
        video_flush_sent: false,
        video_worker_eof: false,
        audio,
        subtitle_tracks,
        active_embedded_sub: None,
        embedded_cues: VecDeque::new(),
        embedded_active_text: None,
        duration,
        speed: 1.0,
        volume: shared
            .status
            .lock()
            .map(|s| s.volume)
            .unwrap_or(1.0),
        muted: false,
        paused: false,
        finished: false,
        eof: false,
        seeking: false,
        pending_frame: None,
        seek_drop_before: None,
        force_show_paused_frame: false,
        last_frame_pts: None,
        frame_seq: 0,
        wall_anchor_pts: 0.0,
        wall_anchor_instant: Some(Instant::now()),
        keyframes,
        mkv_seek_quirks: extension == "mkv",
        frame_duration,
        frame_duration_shared,
        frame_duration_known,
        ready_frames: VecDeque::new(),
    };
    engine.start_playing();
    shared.update(|st| {
        st.state = PlaybackState::Playing;
        st.audio_only = false;
        st.duration = engine.duration;
        st.video_width = engine.video.width;
        st.video_height = engine.video.height;
        st.embedded_tracks = embedded_tracks.clone();
        st.notice = notice;
        st.position = 0.0;
    });
    engine.run_loop()
}

fn is_audio_only_extension(extension: &str) -> bool {
    matches!(
        extension,
        "mp3" | "flac" | "wav" | "aac" | "m4a" | "m4b" | "m4r" | "ogg" | "oga" | "opus" | "mka"
    )
}

fn audio_codec_label(codec: symphonia::core::codecs::audio::AudioCodecId) -> &'static str {
    if codec == audio_codec::CODEC_ID_AAC {
        "AAC"
    } else if codec == audio_codec::CODEC_ID_MP3 {
        "MP3"
    } else if codec == audio_codec::CODEC_ID_MP2 {
        "MP2"
    } else if codec == audio_codec::CODEC_ID_MP1 {
        "MP1"
    } else if codec == audio_codec::CODEC_ID_FLAC {
        "FLAC"
    } else if codec == audio_codec::CODEC_ID_VORBIS {
        "Vorbis"
    } else if codec == audio_codec::CODEC_ID_OPUS {
        "Opus"
    } else if codec == audio_codec::CODEC_ID_ALAC {
        "ALAC"
    } else if codec == audio_codec::CODEC_ID_AC3 {
        "AC3"
    } else if codec == audio_codec::CODEC_ID_EAC3 {
        "EAC3"
    } else if codec == audio_codec::CODEC_ID_DCA {
        "DTS"
    } else {
        "未知音频编码"
    }
}

fn run_audio_only(
    format: Box<dyn FormatReader>,
    cmd_rx: std::sync::mpsc::Receiver<PlayerCommand>,
    shared: Arc<PlayerShared>,
) -> Result<()> {
    let audio_track = format
        .default_track(TrackType::Audio)
        .or_else(|| format.first_track(TrackType::Audio))
        .cloned()
        .ok_or_else(|| anyhow!("文件中没有音频轨道"))?;
    let params = match audio_track.codec_params.clone() {
        Some(CodecParameters::Audio(p)) => p,
        _ => bail!("音频轨道缺少编码信息"),
    };
    let decoder = create_audio_decoder(&params).map_err(|e| {
        anyhow!(
            "暂不支持该音频编码({}): {e}",
            audio_codec_label(params.codec)
        )
    })?;
    let output = AudioOutput::new().map_err(|e| anyhow!("音频输出设备不可用: {e:#}"))?;
    let anchor_frame = output.played_frames();
    let audio = AudioState {
        track_id: audio_track.id,
        time_base: audio_track.time_base,
        params,
        decoder,
        output,
        resampler: LinearResampler::new(),
        anchor_pts: 0.0,
        anchor_frame,
        anchor_on_first_packet: false,
    };
    let mut duration = track_duration_secs(&audio_track).unwrap_or(0.0);
    let info = format.media_info();
    if let (Some(tb), Some(dur)) = (info.time_base, info.duration) {
        if let Some(time) = tb.calc_duration(dur) {
            let secs = time.as_secs_f64();
            if secs.is_finite() && secs > duration {
                duration = secs;
            }
        }
    }
    let (volume, muted) = shared
        .status
        .lock()
        .map(|s| (s.volume, s.muted))
        .unwrap_or((1.0, false));
    let engine = AudioEngine {
        shared: shared.clone(),
        cmd_rx,
        format,
        audio,
        duration,
        speed: 1.0,
        volume,
        muted,
        paused: false,
        finished: false,
        eof: false,
        seek_drop_before: None,
        decode_errors: 0,
    };
    engine.audio.output.set_gain(engine.effective_gain());
    engine.audio.output.set_playing(true);
    info!("音频播放初始化完成: duration={:.2}s", duration);
    shared.update(|st| {
        st.state = PlaybackState::Playing;
        st.audio_only = true;
        st.duration = duration;
        st.video_width = 0;
        st.video_height = 0;
        st.embedded_tracks.clear();
        st.notice = None;
        st.position = 0.0;
        st.frame = None;
        st.frame_seq = 0;
        st.seeking = false;
    });
    engine.run_loop()
}

struct AudioEngine {
    shared: Arc<PlayerShared>,
    cmd_rx: std::sync::mpsc::Receiver<PlayerCommand>,
    format: Box<dyn FormatReader>,
    audio: AudioState,
    duration: f64,
    speed: f64,
    volume: f32,
    muted: bool,
    paused: bool,
    finished: bool,
    eof: bool,
    seek_drop_before: Option<f64>,
    decode_errors: u32,
}

impl AudioEngine {
    fn effective_gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.volume
        }
    }

    fn position(&self) -> f64 {
        let played = self.audio.output.played_frames();
        let frames = played.saturating_sub(self.audio.anchor_frame);
        (self.audio.anchor_pts
            + frames as f64 / self.audio.output.output_rate() as f64 * self.speed)
            .max(0.0)
    }

    fn audio_can_decode_more(&self) -> bool {
        let limit =
            (self.audio.output.output_rate() as f64 * AUDIO_BUFFER_LIMIT_SECS) as usize;
        self.audio.output.buffered_frames() < limit
    }

    fn audio_drained(&self) -> bool {
        self.audio.output.buffered_frames() == 0
    }

    fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.audio.output.set_playing(!paused);
        self.paused = paused;
        let pos = self.position();
        let display = if self.duration > 0.0 {
            pos.min(self.duration)
        } else {
            pos
        };
        self.shared.update(|st| {
            st.state = if paused {
                PlaybackState::Paused
            } else {
                PlaybackState::Playing
            };
            st.position = display;
        });
    }

    fn perform_seek(&mut self, target: f64) -> Result<()> {
        let target = target.clamp(0.0, self.duration.max(0.0));
        self.finished = false;
        self.eof = false;
        self.seek_drop_before = Some(target);
        if let Ok(decoder) = create_audio_decoder(&self.audio.params) {
            self.audio.decoder = decoder;
        }
        self.audio.output.clear_buffer();
        self.audio.resampler.reset();
        self.audio.anchor_pts = target;
        self.audio.anchor_frame = self.audio.output.played_frames();
        self.audio.output.set_playing(!self.paused);
        self.shared.update(|st| {
            st.seeking = true;
            st.position = target;
            st.state = if self.paused {
                PlaybackState::Paused
            } else {
                PlaybackState::Playing
            };
        });
        let time = Time::try_from_secs_f64(target + 0.0002)
            .ok_or_else(|| anyhow!("无效的定位时间"))?;
        let attempts = [
            (SeekMode::Accurate, Some(self.audio.track_id)),
            (SeekMode::Accurate, None),
            (SeekMode::Coarse, Some(self.audio.track_id)),
            (SeekMode::Coarse, None),
        ];
        let mut last_error = None;
        let mut seeked = false;
        for (mode, track_id) in attempts {
            match self
                .format
                .seek(mode, SeekTo::Time { time, track_id })
            {
                Ok(_) => {
                    seeked = true;
                    break;
                }
                Err(e) => last_error = Some(e),
            }
        }
        if !seeked {
            if let Some(e) = last_error {
                return Err(anyhow!("音频定位失败: {e}"));
            }
        }
        self.shared.update(|st| st.seeking = false);
        Ok(())
    }

    fn decode_next(&mut self) -> Result<()> {
        match self.format.next_packet() {
            Ok(Some(packet)) => {
                if packet.track_id == self.audio.track_id {
                    if let Some(drop_before) = self.seek_drop_before {
                        let pts = ts_secs(self.audio.time_base, packet.pts.get());
                        let dur = dur_secs(self.audio.time_base, packet.dur.get());
                        if pts + dur <= drop_before - 0.002 {
                            return Ok(());
                        }
                        self.seek_drop_before = None;
                    }
                    let speed = self.speed;
                    if let Err(e) = self.audio.decode_packet(&packet, speed) {
                        self.decode_errors += 1;
                        if self.decode_errors <= 3 {
                            debug!("音频解码失败(已跳过): {e:#}");
                        }
                    }
                }
                Ok(())
            }
            Ok(None) => {
                self.eof = true;
                Ok(())
            }
            Err(SymphoniaError::ResetRequired) => {
                bail!("音频轨道在播放中发生变化,暂不支持")
            }
            Err(SymphoniaError::IoError(e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                self.eof = true;
                Ok(())
            }
            Err(e) => Err(anyhow!("读取音频数据失败: {e}")),
        }
    }

    fn finish(&mut self) {
        self.finished = true;
        self.audio.output.set_playing(false);
        let duration = self.duration.max(0.0);
        self.shared.update(|st| {
            st.state = PlaybackState::Finished;
            st.position = duration;
            st.seeking = false;
        });
        self.shared.notify();
    }

    fn handle_commands(&mut self) -> Result<bool> {
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                PlayerCommand::Stop => return Ok(false),
                PlayerCommand::TogglePlay => {
                    if self.finished {
                        self.paused = false;
                        self.perform_seek(0.0)?;
                    } else {
                        let next = !self.paused;
                        self.set_paused(next);
                    }
                }
                PlayerCommand::SeekMs(ms) => {
                    self.perform_seek(ms as f64 / 1000.0)?;
                }
                PlayerCommand::SeekByMs(delta) => {
                    let target = self.position() + delta as f64 / 1000.0;
                    self.perform_seek(target)?;
                }
                PlayerCommand::SetVolume(v) => {
                    self.volume = v.clamp(0.0, 1.0);
                    self.audio.output.set_gain(self.effective_gain());
                    let volume = self.volume;
                    self.shared.update(|st| st.volume = volume);
                }
                PlayerCommand::ToggleMute => {
                    self.muted = !self.muted;
                    self.audio.output.set_gain(self.effective_gain());
                    let muted = self.muted;
                    self.shared.update(|st| st.muted = muted);
                }
                PlayerCommand::SetSpeed(speed) => {
                    let speed = speed.clamp(0.5, 4.0);
                    if (speed - self.speed).abs() > 0.001 {
                        let pos = self.position();
                        self.speed = speed;
                        self.perform_seek(pos)?;
                        self.shared.update(|st| st.speed = speed);
                    }
                }
                PlayerCommand::SelectEmbeddedSubtitle(_) => {}
            }
        }
        Ok(true)
    }

    fn run_loop(mut self) -> Result<()> {
        let mut last_status = Instant::now();
        loop {
            if !self.handle_commands()? {
                break;
            }
            if self.finished {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            if self.paused {
                std::thread::sleep(Duration::from_millis(12));
                continue;
            }
            while !self.eof && self.audio_can_decode_more() {
                self.decode_next()?;
            }
            let pos = self.position();
            if self.eof && self.audio_drained() {
                self.finish();
                continue;
            }
            if last_status.elapsed() >= STATUS_INTERVAL {
                let display = if self.duration > 0.0 {
                    pos.min(self.duration)
                } else {
                    pos
                };
                self.shared.update(|st| {
                    st.position = display;
                    st.state = PlaybackState::Playing;
                });
                last_status = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        self.audio.output.set_cancelled();
        Ok(())
    }
}

impl Engine {
    fn start_playing(&mut self) {
        self.paused = false;
        if let Some(audio) = &self.audio {
            audio.output.set_gain(self.effective_gain());
            audio.output.set_playing(true);
        } else {
            self.wall_anchor_pts = 0.0;
            self.wall_anchor_instant = Some(Instant::now());
        }
    }

    fn effective_gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.volume
        }
    }

    fn apply_gain(&self) {
        if let Some(audio) = &self.audio {
            audio.output.set_gain(self.effective_gain());
        }
    }

    fn position(&self) -> f64 {
        let pos = if let Some(audio) = &self.audio {
            let played = audio.output.played_frames();
            let frames = played.saturating_sub(audio.anchor_frame);
            audio.anchor_pts
                + frames as f64 / audio.output.output_rate() as f64 * self.speed
        } else if let Some(t) = self.wall_anchor_instant {
            self.wall_anchor_pts + t.elapsed().as_secs_f64() * self.speed
        } else {
            self.wall_anchor_pts
        };
        pos.max(0.0)
    }

    fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        if paused {
            if let Some(audio) = &self.audio {
                audio.output.set_playing(false);
            } else {
                self.wall_anchor_pts = self.position();
                self.wall_anchor_instant = None;
            }
        } else if let Some(audio) = &self.audio {
            audio.output.set_playing(true);
        } else {
            self.wall_anchor_instant = Some(Instant::now());
        }
        self.paused = paused;
        let pos = self.position();
        self.shared.update(|st| {
            st.state = if paused {
                PlaybackState::Paused
            } else {
                PlaybackState::Playing
            };
            st.position = pos.min(self.duration.max(0.0));
        });
    }

    fn perform_seek(&mut self, target: f64) -> Result<()> {
        let target = target.clamp(0.0, self.duration.max(0.0));
        self.seeking = true;
        self.finished = false;
        self.eof = false;
        self.pending_frame = None;
        self.ready_frames.clear();
        self.video_worker = None;
        self.pending_video_packet = None;
        self.video_flush_sent = false;
        self.video_worker_eof = false;
        self.seek_drop_before = Some(target);
        self.embedded_cues.clear();
        self.embedded_active_text = None;
        self.force_show_paused_frame = self.paused;
        self.shared.update(|st| {
            st.seeking = true;
            st.position = target;
            st.embedded_text = None;
            st.state = if self.paused {
                PlaybackState::Paused
            } else {
                PlaybackState::Playing
            };
        });
        let mut base_pts = target;
        if self.video.time_base.is_some() {
            // MP4 stss / MKV Cues 关键帧索引:先定位到不晚于目标时间的最近关键帧,
            // 再解码丢弃到目标时间,避免从非 IDR 帧开始导致连续解码失败。
            let mut candidates: Vec<f64> = Vec::new();
            if let Some(keyframes) = &self.keyframes {
                for &kf in keyframes.iter().rev() {
                    if kf <= target + 0.001 {
                        candidates.push(kf);
                        if candidates.len() >= 4 {
                            break;
                        }
                    }
                }
                if candidates.last().is_none_or(|last| *last > 1e-6) {
                    candidates.push(0.0);
                }
            } else {
                candidates.push(target);
                candidates.push(0.0);
            }
            let mut seeked: Option<(f64, f64)> = None;
            let mut last_error: Option<(f64, String)> = None;
            for seek_time in candidates {
                // Symphonia 的 MKV seek 会按精确时间向前跳到目标帧,直接请求关键帧时间会越过关键帧;
                // 提前极短时间请求,让解封装停在包含关键帧的 GOP 起点,再由解码器从 IDR 开始解码。
                let request_time = if self.mkv_seek_quirks && seek_time > 0.0 {
                    (seek_time - 0.004).max(0.0)
                } else {
                    seek_time
                };
                let Some(time) = Time::try_from_secs_f64(request_time + 0.0002) else {
                    continue;
                };
                match self.format.seek(
                    SeekMode::Accurate,
                    SeekTo::Time {
                        time,
                        track_id: Some(self.video.id),
                    },
                ) {
                    Ok(result) => {
                        let actual = self
                            .video
                            .time_base
                            .map(|tb| ts_secs(Some(tb), result.actual_ts.get()))
                            .unwrap_or(seek_time);
                        let base = if self.mkv_seek_quirks {
                            seek_time
                        } else if actual.is_finite()
                            && actual >= 0.0
                            && actual <= target + 0.5
                        {
                            actual
                        } else {
                            seek_time
                        };
                        seeked = Some((base, seek_time));
                        break;
                    }
                    Err(e) => {
                        last_error = Some((seek_time, format!("{e}")));
                    }
                }
            }
            if let Some((base, seek_time)) = seeked {
                base_pts = base;
                debug!("视频定位成功: target={:.2}s base={:.2}s seek_time={:.2}s", target, base, seek_time);
            } else if let Some((seek_time, error)) = last_error {
                warn!(
                    "媒体定位失败 target={:.2}s seek={:.2}s: {}",
                    target, seek_time, error
                );
                base_pts = seek_time;
            }
        }
        self.restart_video_worker(base_pts.max(0.0))?;
        if let Some(audio) = &mut self.audio {
            if let Ok(decoder) = create_audio_decoder(&audio.params) {
                audio.decoder = decoder;
            }
            audio.output.clear_buffer();
            audio.resampler.reset();
            audio.anchor_pts = target;
            audio.anchor_frame = audio.output.played_frames();
            audio.anchor_on_first_packet = true;
            // 定位解码追帧期间先冻结音频时钟,目标帧就绪后再恢复。
            audio.output.set_playing(false);
        } else {
            self.wall_anchor_pts = target;
            self.wall_anchor_instant = None;
        }
        Ok(())
    }

    fn restart_video_worker(&mut self, base_pts: f64) -> Result<()> {
        let config = WorkerConfig {
            codec: self.video.codec,
            extra_data: self.video.extra_data.clone(),
            width: self.video.width,
            height: self.video.height,
            target: self.shared.target_px(),
            base_pts,
            frame_duration: self.frame_duration_shared.clone(),
        };
        self.video_worker = Some(VideoWorker::spawn(config)?);
        self.video_flush_sent = false;
        self.video_worker_eof = false;
        Ok(())
    }

    fn resume_clock_after_seek(&mut self) {
        if self.paused {
            return;
        }
        if let Some(audio) = &self.audio {
            audio.output.set_playing(true);
        } else {
            self.wall_anchor_instant = Some(Instant::now());
        }
    }

    fn restart_or_toggle(&mut self) -> Result<()> {
        if self.finished {
            self.perform_seek(0.0)?;
            self.set_paused(false);
        } else {
            let next = !self.paused;
            self.set_paused(next);
        }
        Ok(())
    }

    fn handle_commands(&mut self) -> Result<bool> {
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                PlayerCommand::Stop => return Ok(false),
                PlayerCommand::TogglePlay => self.restart_or_toggle()?,
                PlayerCommand::SeekMs(ms) => {
                    self.perform_seek(ms as f64 / 1000.0)?;
                }
                PlayerCommand::SeekByMs(delta) => {
                    let target = self.position() + delta as f64 / 1000.0;
                    self.perform_seek(target)?;
                }
                PlayerCommand::SetVolume(v) => {
                    self.volume = v.clamp(0.0, 1.0);
                    self.apply_gain();
                    let volume = self.volume;
                    self.shared.update(|st| st.volume = volume);
                }
                PlayerCommand::ToggleMute => {
                    self.muted = !self.muted;
                    self.apply_gain();
                    let muted = self.muted;
                    self.shared.update(|st| st.muted = muted);
                }
                PlayerCommand::SetSpeed(speed) => {
                    let speed = speed.clamp(0.5, 4.0);
                    if (speed - self.speed).abs() > 0.001 {
                        let pos = self.position();
                        self.speed = speed;
                        self.perform_seek(pos)?;
                        self.shared.update(|st| st.speed = speed);
                    }
                }
                PlayerCommand::SelectEmbeddedSubtitle(id) => {
                    let valid = id.filter(|id| {
                        self.subtitle_tracks.iter().any(|track| track.id == *id)
                    });
                    self.active_embedded_sub = valid;
                    self.embedded_cues.clear();
                    self.embedded_active_text = None;
                    self.shared.update(|st| st.embedded_text = None);
                }
            }
        }
        Ok(true)
    }

    fn audio_can_decode_more(&self) -> bool {
        match &self.audio {
            Some(audio) => {
                let limit =
                    (audio.output.output_rate() as f64 * AUDIO_BUFFER_LIMIT_SECS) as usize;
                audio.output.buffered_frames() < limit
            }
            None => true,
        }
    }

    fn audio_drained(&self) -> bool {
        match &self.audio {
            Some(audio) => audio.output.buffered_frames() == 0,
            None => true,
        }
    }

    fn finish(&mut self) {
        self.finished = true;
        self.seeking = false;
        self.force_show_paused_frame = false;
        self.video_worker = None;
        let duration = self.duration.max(0.0);
        if let Some(audio) = &self.audio {
            audio.output.set_playing(false);
        } else {
            self.wall_anchor_pts = duration;
            self.wall_anchor_instant = None;
        }
        self.embedded_active_text = None;
        self.shared.update(|st| {
            st.state = PlaybackState::Finished;
            st.position = duration;
            st.seeking = false;
            st.embedded_text = None;
        });
    }

    fn run_loop(mut self) -> Result<()> {
        let mut last_status = Instant::now();
        loop {
            if !self.handle_commands()? {
                break;
            }
            self.ingest_worker_frames();
            if self.finished {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            if self.paused {
                if self.force_show_paused_frame {
                    if self.pending_frame.is_none() && !self.eof {
                        self.pump_packets_until_video()?;
                    }
                    self.ingest_worker_frames();
                    if self.pending_frame.is_none() {
                        if let Some(frame) = self.ready_frames.pop_front() {
                            self.pending_frame = Some(frame);
                        }
                    }
                    if let Some(frame) = self.pending_frame.take() {
                        self.emit_frame(frame);
                        self.force_show_paused_frame = false;
                        let was_seeking = self.seeking;
                        self.seeking = false;
                        if was_seeking {
                            self.shared.update(|st| st.seeking = false);
                            self.resume_clock_after_seek();
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(12));
                continue;
            }

            // 显示到期帧;按 mpv 的追帧思路:落后超过一帧 + 10ms 的迟到帧直接丢弃
            let pos = self.position();
            loop {
                self.ingest_worker_frames();
                if self.pending_frame.is_none() {
                    if let Some(frame) = self.ready_frames.pop_front() {
                        self.pending_frame = Some(frame);
                    }
                }
                let Some(frame) = &self.pending_frame else {
                    break;
                };
                if !self.seeking && frame.pts > pos + 0.010 {
                    break;
                }
                let frame = self.pending_frame.take().expect("pending frame checked");
                self.last_frame_pts = Some(frame.pts);
                let late = pos - frame.pts;
                let drop_threshold = self.frame_duration + 0.010;
                // 有更新的帧排队时丢弃迟到帧追帧;若解码器本身慢到只有这一帧,仍显示它保持画面更新
                let drop_late =
                    !self.seeking && late > drop_threshold && !self.ready_frames.is_empty();
                if !drop_late {
                    self.emit_frame(frame);
                    if self.seeking {
                        self.seeking = false;
                        self.shared.update(|st| st.seeking = false);
                        self.resume_clock_after_seek();
                    }
                    break;
                }
            }

            if (!self.eof && self.audio_buffer_low())
                || (self.pending_frame.is_none()
                    && (!self.eof || !self.ready_frames.is_empty()))
            {
                self.pump_packets_until_video()?;
            }

            if self.eof
                && self.video_worker_eof
                && self.pending_frame.is_none()
                && self.ready_frames.is_empty()
                && self.audio_drained()
            {
                self.finish();
                continue;
            }

            if last_status.elapsed() >= STATUS_INTERVAL {
                let pos = self.position().min(self.duration.max(0.0));
                self.refresh_embedded(pos);
                let embedded = self.embedded_active_text.clone();
                self.shared.update(|st| {
                    st.position = pos;
                    st.state = if self.paused {
                        PlaybackState::Paused
                    } else {
                        PlaybackState::Playing
                    };
                    st.embedded_text = embedded;
                });
                last_status = Instant::now();
            }

            let pos = self.position();
            let sleep_ms = if let Some(frame) = &self.pending_frame {
                let due = ((frame.pts - pos) * 1000.0).clamp(0.0, 10.0);
                due as u64
            } else {
                4
            };
            std::thread::sleep(Duration::from_millis(sleep_ms.max(1)));
        }
        self.video_worker = None;
        if let Some(audio) = &self.audio {
            audio.output.set_cancelled();
        }
        Ok(())
    }

    fn audio_buffer_low(&self) -> bool {
        self.audio.as_ref().is_some_and(|audio| {
            let threshold = (audio.output.output_rate() as usize) / 5;
            audio.output.buffered_frames() < threshold
        })
    }

    fn pump_packets_until_video(&mut self) -> Result<()> {
        loop {
            self.ingest_worker_frames();
            let paused_drain = self.paused && self.force_show_paused_frame;
            if self.pending_frame.is_none() {
                if let Some(frame) = self.ready_frames.pop_front() {
                    self.pending_frame = Some(frame);
                }
            }
            let need_audio = self.audio_buffer_low();
            if self.pending_frame.is_some() && (paused_drain || !need_audio || self.eof) {
                return Ok(());
            }
            if self.eof {
                return Ok(());
            }
            if !paused_drain && !self.audio_can_decode_more() {
                return Ok(());
            }
            if let Some((data, pts)) = self.pending_video_packet.take() {
                if let Some(worker) = &self.video_worker {
                    if let Err(pair) = worker.try_send_packet(data, pts) {
                        self.pending_video_packet = Some(pair);
                        return Ok(());
                    }
                }
            }
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    self.signal_video_eof();
                    self.on_eof();
                    continue;
                }
                Err(SymphoniaError::ResetRequired) => {
                    bail!("媒体轨道在播放中发生变化,暂不支持");
                }
                Err(SymphoniaError::IoError(e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    self.signal_video_eof();
                    self.on_eof();
                    continue;
                }
                Err(e) => return Err(anyhow!("读取媒体数据失败: {e}")),
            };

            if packet.track_id == self.video.id {
                let pkt_dur = dur_secs(self.video.time_base, packet.dur.get());
                if !self.frame_duration_known
                    && pkt_dur.is_finite()
                    && pkt_dur > 0.001
                    && pkt_dur < 1.0
                {
                    self.frame_duration = pkt_dur;
                    self.frame_duration_known = true;
                    self.frame_duration_shared
                        .store(pkt_dur.to_bits(), Ordering::Relaxed);
                }
                let pkt_pts = ts_secs(self.video.time_base, packet.pts.get());
                if let Some(worker) = &self.video_worker {
                    if let Err(pair) = worker.try_send_packet(packet.data.to_vec(), pkt_pts) {
                        self.pending_video_packet = Some(pair);
                        return Ok(());
                    }
                }
                continue;
            }

            if let Some(audio_track_id) = self.audio.as_ref().map(|a| a.track_id) {
                if packet.track_id == audio_track_id {
                    let packet_pts = self
                        .audio
                        .as_ref()
                        .map(|a| ts_secs(a.time_base, packet.pts.get()))
                        .unwrap_or(0.0);
                    if let Some(drop_before) = self.seek_drop_before {
                        let dur = self
                            .audio
                            .as_ref()
                            .map(|a| dur_secs(a.time_base, packet.dur.get()))
                            .unwrap_or(0.0);
                        if packet_pts + dur <= drop_before - 0.002 {
                            continue;
                        }
                    }
                    if let Some(audio) = &mut self.audio {
                        if audio.anchor_on_first_packet {
                            audio.anchor_pts = packet_pts;
                            audio.anchor_frame = audio.output.played_frames();
                            audio.anchor_on_first_packet = false;
                        }
                        let speed = self.speed;
                        if let Err(e) = audio.decode_packet(&packet, speed) {
                            debug!("音频解码失败(已跳过): {e:#}");
                        }
                    }
                    continue;
                }
            }

            if let Some(active) = self.active_embedded_sub {
                if packet.track_id == active {
                    self.handle_embedded_packet(&packet);
                }
            }
        }
    }

    fn ingest_worker_frames(&mut self) {
        loop {
            // 严格按队列顺序:pending 只能从 ready 队首取,新收帧只入队尾
            if self.pending_frame.is_none() {
                if let Some(frame) = self.ready_frames.pop_front() {
                    self.pending_frame = Some(frame);
                }
            }
            let has_room =
                self.pending_frame.is_none() || self.ready_frames.len() < MAX_READY_FRAMES;
            if !has_room {
                break;
            }
            let mut disconnected = false;
            let message = match &self.video_worker {
                Some(worker) => match worker.out_rx.try_recv() {
                    Ok(message) => Some(message),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        None
                    }
                },
                None => None,
            };
            if disconnected {
                self.video_worker_eof = true;
            }
            let Some(message) = message else {
                break;
            };
            match message {
                VideoOut::Frame { pts, decoded } => {
                    if let Some(drop_before) = self.seek_drop_before {
                        if pts < drop_before - 0.002 {
                            continue;
                        }
                        self.seek_drop_before = None;
                    }
                    let frame = self.make_pending_frame(pts, decoded);
                    self.ready_frames.push_back(frame);
                }
                VideoOut::Eof => {
                    self.video_worker_eof = true;
                }
            }
        }
        if self.pending_frame.is_none() {
            if let Some(frame) = self.ready_frames.pop_front() {
                self.pending_frame = Some(frame);
            }
        }
    }

    fn signal_video_eof(&mut self) {
        if self.video_flush_sent {
            return;
        }
        self.video_flush_sent = true;
        if let Some(worker) = &self.video_worker {
            worker.send_flush();
        }
    }

    fn on_eof(&mut self) {
        self.eof = true;
    }

    fn make_pending_frame(&self, pts: f64, decoded: DecodedVideoFrame) -> PendingFrame {
        let source_width = if decoded.source_width > 0 {
            decoded.source_width
        } else {
            decoded.width
        };
        let source_height = if decoded.source_height > 0 {
            decoded.source_height
        } else {
            decoded.height
        };
        let Some(buffer) =
            image::RgbaImage::from_raw(decoded.width, decoded.height, decoded.bgra)
        else {
            return PendingFrame {
                pts,
                width: source_width,
                height: source_height,
                image: self
                    .shared
                    .status
                    .lock()
                    .ok()
                    .and_then(|st| st.frame.clone())
                    .unwrap_or_else(empty_render_image),
            };
        };
        let render = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        PendingFrame {
            pts,
            width: source_width,
            height: source_height,
            image: render,
        }
    }

    fn emit_frame(&mut self, frame: PendingFrame) {
        self.frame_seq += 1;
        let seq = self.frame_seq;
        let pos = self.position();
        self.refresh_embedded(pos);
        let embedded = self.embedded_active_text.clone();
        let PendingFrame {
            pts: _,
            width,
            height,
            image,
        } = frame;
        self.shared.update(|st| {
            st.frame = Some(image);
            st.frame_seq = seq;
            st.position = pos.min(self.duration.max(0.0));
            st.video_width = width;
            st.video_height = height;
            st.embedded_text = embedded;
        });
    }

    fn refresh_embedded(&mut self, pos: f64) {
        while let Some((_, end, _)) = self.embedded_cues.front() {
            if *end <= pos {
                self.embedded_cues.pop_front();
            } else {
                break;
            }
        }
        let active = self
            .embedded_cues
            .iter()
            .find(|(start, end, text)| *start <= pos && pos < *end && !text.is_empty())
            .map(|(_, _, text)| text.clone());
        self.embedded_active_text = active;
    }

    fn handle_embedded_packet(&mut self, packet: &symphonia::core::packet::Packet) {
        let Some(track) = self
            .subtitle_tracks
            .iter()
            .find(|t| t.id == packet.track_id)
        else {
            return;
        };
        let pts = ts_secs(track.time_base, packet.pts.get());
        let mut dur = dur_secs(track.time_base, packet.dur.get());
        if dur <= 0.0 || !dur.is_finite() {
            dur = 3.0;
        }
        let text = decode_embedded_text(track.codec, &packet.data).unwrap_or_default();
        self.embedded_cues.push_back((pts, pts + dur, text));
        while self.embedded_cues.len() > 256 {
            self.embedded_cues.pop_front();
        }
    }
}

impl AudioState {
    fn decode_packet(
        &mut self,
        packet: &symphonia::core::packet::Packet,
        speed: f64,
    ) -> Result<()> {
        let AudioState {
            decoder,
            output,
            resampler,
            ..
        } = self;
        match decoder {
            AudioDecoderKind::Symphonia(decoder) => {
                let decoded = match decoder.decode(packet) {
                    Ok(decoded) => decoded,
                    Err(SymphoniaError::DecodeError(_)) | Err(SymphoniaError::IoError(_)) => {
                        return Ok(());
                    }
                    Err(e) => return Err(anyhow!("音频解码失败: {e}")),
                };
                let rate = decoded.spec().rate();
                let planes = decoded.num_planes();
                if planes == 0 || decoded.frames() == 0 {
                    return Ok(());
                }
                let mut interleaved: Vec<f32> = Vec::new();
                decoded.copy_to_vec_interleaved(&mut interleaved);
                let frames = decoded.frames();
                if interleaved.len() < frames * planes {
                    return Ok(());
                }
                let mut stereo: Vec<[f32; 2]> = Vec::with_capacity(frames);
                if planes == 1 {
                    for frame in 0..frames {
                        let s = interleaved[frame];
                        stereo.push([s, s]);
                    }
                } else {
                    for frame in 0..frames {
                        let l = interleaved[frame * planes];
                        let r = interleaved[frame * planes + 1];
                        stereo.push([l, r]);
                    }
                }
                push_audio(resampler, output, stereo, rate, speed);
                Ok(())
            }
            AudioDecoderKind::Aac(state) => {
                let mut stereo: Vec<[f32; 2]> = Vec::new();
                let mut rate = 0u32;
                let failed = state
                    .decoder
                    .decode_au(&packet.data, |frame| {
                        let frames = frame
                            .samples
                            .min(frame.planar.iter().map(|p| p.len()).min().unwrap_or(0));
                        if frames > 0 {
                            let mixed = downmix_aac(frame.planar, frames);
                            if !mixed.is_empty() {
                                if rate == 0 {
                                    rate = frame.sample_rate;
                                }
                                stereo.extend(mixed);
                            }
                        }
                        Ok(())
                    })
                    .is_err();
                if failed {
                    debug!("AAC 帧解码失败(已跳过)");
                    state.reset();
                }
                if !stereo.is_empty() && rate > 0 {
                    push_audio(resampler, output, stereo, rate, speed);
                }
                Ok(())
            }
            AudioDecoderKind::Dolby(decoder) => {
                decode_dolby_packet(resampler, output, decoder, &packet.data, speed)
            }
            AudioDecoderKind::TrueHd(state) => {
                match state.stream.push_bytes(&packet.data) {
                    Ok(frames) => {
                        let mut stereo: Vec<[f32; 2]> = Vec::new();
                        let mut rate = 0u32;
                        for frame in frames {
                            let Some(presentation) = frame
                                .presentations
                                .iter()
                                .max_by_key(|p| p.presentation)
                            else {
                                continue;
                            };
                            let decoded = presentation.decoded;
                            if decoded.is_duplicate || decoded.sample_length == 0 {
                                continue;
                            }
                            let count = decoded.sample_length.min(decoded.pcm_data.len());
                            if count == 0 {
                                continue;
                            }
                            let mixed = downmix_truehd(
                                &decoded.pcm_data[..count],
                                &decoded.channel_labels,
                            );
                            if !mixed.is_empty() {
                                if rate == 0 {
                                    rate = decoded.sampling_frequency;
                                }
                                stereo.extend(mixed);
                            }
                        }
                        if !stereo.is_empty() && rate > 0 {
                            push_audio(resampler, output, stereo, rate, speed);
                        }
                    }
                    Err(e) => {
                        debug!("TrueHD 解码失败(已跳过): {e}");
                        state.reset();
                    }
                }
                Ok(())
            }
            AudioDecoderKind::Dts(decoder) => {
                decode_dts_packet(resampler, output, decoder, &packet.data, speed)
            }
            AudioDecoderKind::Opus(decoder) => {
                if packet.data.is_empty() {
                    return Ok(());
                }
                match decoder.decode(Some(&packet.data)) {
                    Ok(planes) => {
                        let frames = planes.first().map(|c| c.len()).unwrap_or(0);
                        if frames == 0 {
                            return Ok(());
                        }
                        let stereo = downmix_opus(&planes, frames, decoder.head());
                        push_audio(resampler, output, stereo, decoder.sample_rate(), speed);
                    }
                    Err(e) => {
                        debug!("Opus 包解码失败(已跳过): {e}");
                    }
                }
                Ok(())
            }
        }
    }
}

fn push_audio(
    resampler: &mut LinearResampler,
    output: &AudioOutput,
    stereo: Vec<[f32; 2]>,
    src_rate: u32,
    speed: f64,
) {
    let output_rate = output.output_rate();
    if src_rate == 0 || output_rate == 0 || stereo.is_empty() {
        return;
    }
    let step = src_rate as f64 / output_rate as f64 * speed;
    let samples = resampler.process(&stereo, step);
    if !samples.is_empty() {
        output.push_stereo(&samples);
    }
}

/// 从容器提供的 AudioSpecificConfig 或 ADTS 参数合成 ASC。
fn aac_asc_from_params(params: &AudioCodecParameters) -> Option<Vec<u8>> {
    if let Some(data) = params.extra_data.as_deref() {
        if data.len() >= 2 {
            return Some(data.to_vec());
        }
    }
    let rate = params.sample_rate?;
    let rate_idx: u16 = match rate {
        96_000 => 0,
        88_200 => 1,
        64_000 => 2,
        48_000 => 3,
        44_100 => 4,
        32_000 => 5,
        24_000 => 6,
        22_050 => 7,
        16_000 => 8,
        12_000 => 9,
        11_025 => 10,
        8_000 => 11,
        7_350 => 12,
        _ => return None,
    };
    let channels = params
        .channels
        .as_ref()
        .map(|c| c.count())
        .unwrap_or(2)
        .clamp(1, 7) as u16;
    // AAC-LC(object type 2) + 采样率索引 + 声道配置 + 3 位 GASpecificConfig(全 0)
    let cfg: u16 = (2u16 << 11) | (rate_idx << 7) | (channels << 3);
    Some(cfg.to_be_bytes().to_vec())
}

/// AAC 解码结果(libavcodec 声道顺序)下混为立体声。
fn downmix_aac(planar: &[&[f32]], frames: usize) -> Vec<[f32; 2]> {
    let nch = planar.len();
    if nch == 0 || frames == 0 {
        return Vec::new();
    }
    let get = |ch: Option<usize>, i: usize| -> f32 {
        ch.and_then(|c| planar.get(c))
            .and_then(|p| p.get(i))
            .copied()
            .unwrap_or(0.0)
    };
    const DIR: f32 = 0.707_106_77;
    const LFE: f32 = 0.35;
    let mut out = Vec::with_capacity(frames);
    for i in 0..frames {
        let (l, r) = match nch {
            1 => {
                let s = get(Some(0), i);
                (s, s)
            }
            2 => (get(Some(0), i), get(Some(1), i)),
            3 => {
                let c = get(Some(2), i) * DIR;
                (get(Some(0), i) + c, get(Some(1), i) + c)
            }
            4 => {
                let c = get(Some(2), i) * DIR;
                let s = get(Some(3), i) * DIR;
                (get(Some(0), i) + c + s, get(Some(1), i) + c + s)
            }
            5 => {
                let c = get(Some(2), i) * DIR;
                (
                    get(Some(0), i) + c + get(Some(3), i) * DIR,
                    get(Some(1), i) + c + get(Some(4), i) * DIR,
                )
            }
            6 => {
                let c = get(Some(2), i) * DIR;
                let lf = get(Some(3), i) * LFE;
                (
                    get(Some(0), i) + c + lf + get(Some(4), i) * DIR,
                    get(Some(1), i) + c + lf + get(Some(5), i) * DIR,
                )
            }
            7 => {
                let c = get(Some(2), i) * DIR;
                let lf = get(Some(3), i) * LFE;
                let bc = get(Some(6), i) * 0.5;
                (
                    get(Some(0), i) + c + lf + get(Some(4), i) * DIR + bc,
                    get(Some(1), i) + c + lf + get(Some(5), i) * DIR + bc,
                )
            }
            8 => {
                let c = get(Some(2), i) * DIR;
                let lf = get(Some(3), i) * LFE;
                (
                    get(Some(0), i) + c + lf + (get(Some(4), i) + get(Some(6), i)) * DIR,
                    get(Some(1), i) + c + lf + (get(Some(5), i) + get(Some(7), i)) * DIR,
                )
            }
            _ => (get(Some(0), i), get(Some(1), i)),
        };
        out.push([l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)]);
    }
    out
}

/// TrueHD (MLP) 24-bit PCM 按声道标签下混为立体声。
fn downmix_truehd(
    pcm: &[[i32; 16]],
    labels: &[truehd::structs::channel::ChannelLabel],
) -> Vec<[f32; 2]> {
    use truehd::structs::channel::ChannelLabel as Ch;
    if pcm.is_empty() || labels.is_empty() {
        return Vec::new();
    }
    const DIR: f32 = 0.707_106_77;
    const LFE: f32 = 0.35;
    let mut out = Vec::with_capacity(pcm.len());
    for row in pcm {
        let mut l = 0.0f32;
        let mut r = 0.0f32;
        for (ch, label) in labels.iter().enumerate() {
            if ch >= 16 {
                break;
            }
            let v = row[ch] as f32 / 8_388_608.0;
            if v == 0.0 {
                continue;
            }
            match label {
                Ch::L | Ch::Lw | Ch::Lsc => l += v,
                Ch::R | Ch::Rw | Ch::Rsc => r += v,
                Ch::C | Ch::Tc | Ch::Tfc => {
                    l += v * DIR;
                    r += v * DIR;
                }
                Ch::LFE | Ch::LFE2 => {
                    l += v * LFE;
                    r += v * LFE;
                }
                Ch::Ls | Ch::Lb | Ch::Lsd | Ch::Tsl | Ch::Tbl | Ch::Tfl => l += v * DIR,
                Ch::Rs | Ch::Rb | Ch::Rsd | Ch::Tsr | Ch::Tbr | Ch::Tfr => r += v * DIR,
                Ch::Cb => {
                    l += v * 0.5;
                    r += v * 0.5;
                }
            }
        }
        out.push([l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)]);
    }
    out
}

/// AC-3 / E-AC-3 包(可能含多个 syncframe)解码并下混到立体声。
fn decode_dolby_packet(
    resampler: &mut LinearResampler,
    output: &AudioOutput,
    decoder: &mut filmcraft_ac3::Decoder,
    data: &[u8],
    speed: f64,
) -> Result<()> {
    let mut rest = data;
    while rest.len() >= 7 {
        let header = match filmcraft_ac3::parse_header(rest) {
            Ok(header) => header,
            Err(filmcraft_ac3::Error::NoSync) => {
                if let Some(pos) = rest.windows(2).position(|w| w == [0x0B, 0x77]) {
                    if pos == 0 {
                        break;
                    }
                    rest = &rest[pos..];
                    continue;
                }
                break;
            }
            Err(e) => return Err(anyhow!("AC3/EAC3 头解析失败: {e}")),
        };
        if header.frame_bytes == 0 || rest.len() < header.frame_bytes {
            break;
        }
        let frame = &rest[..header.frame_bytes];
        rest = &rest[header.frame_bytes..];
        if !header.is_primary() || header.sample_rate == 0 {
            continue;
        }
        match decoder.decode(frame) {
            Ok(decoded) => {
                if decoded.channels.is_empty() {
                    continue;
                }
                let frames = decoded.channels[0].len();
                if frames == 0 {
                    continue;
                }
                let stereo = downmix_dolby(&decoded.channels, &header, frames);
                push_audio(resampler, output, stereo, header.sample_rate, speed);
            }
            Err(e) => {
                debug!("AC3/EAC3 帧解码失败(已跳过): {e}");
            }
        }
    }
    Ok(())
}

/// DTS Core 包解码(包内可能包含多帧)并下混到立体声。
fn decode_dts_packet(
    resampler: &mut LinearResampler,
    output: &AudioOutput,
    decoder: &mut Option<Box<oxideav_dts::CoreStreamDecoder>>,
    data: &[u8],
    speed: f64,
) -> Result<()> {
    let mut rest = data;
    while rest.len() >= 16 {
        let header = match oxideav_dts::parse_frame_header(rest) {
            Ok(header) => header,
            Err(_) => match oxideav_dts::find_next_sync(rest, 0) {
                Some(found) if found.offset > 0 => {
                    rest = &rest[found.offset..];
                    continue;
                }
                _ => break,
            },
        };
        let size = header.frame_size_bytes as usize;
        if size < 16 || rest.len() < size {
            break;
        }
        let frame = &rest[..size];
        rest = &rest[size..];
        let Some(rate) = header.sample_rate_hz() else {
            continue;
        };
        let coding = match oxideav_dts::decode_audio_coding_header_at(
            frame,
            header.header_bit_length() as usize,
            header.crc_present,
        ) {
            Ok((coding, _)) => coding,
            Err(e) => {
                debug!("DTS 音频头解析失败: {e}");
                continue;
            }
        };
        let stream = decoder.get_or_insert_with(|| {
            Box::new(oxideav_dts::CoreStreamDecoder::new(coding.n_pchs))
        });
        if stream.channel_count() != coding.n_pchs {
            continue;
        }
        match stream.decode_frame(frame, &header) {
            Ok(block) => {
                let lfe = stream.take_last_lfe_pcm();
                let frames = block.first().map(|c| c.len()).unwrap_or(0);
                if frames == 0 {
                    continue;
                }
                let stereo = downmix_dts(&block, &lfe, frames, &header);
                push_audio(resampler, output, stereo, rate, speed);
            }
            Err(e) => {
                debug!("DTS 帧解码失败(已跳过): {e}");
            }
        }
    }
    Ok(())
}

fn downmix_dts(
    block: &[Vec<i32>],
    lfe: &[i32],
    frames: usize,
    header: &oxideav_dts::DtsFrameHeader,
) -> Vec<[f32; 2]> {
    let nch = block.len();
    if nch == 0 {
        return Vec::new();
    }
    let to_f32 = |v: i32| (v as f64 / 2_147_483_648.0) as f32;
    let get = |ch: Option<usize>, i: usize| -> f32 {
        ch.and_then(|c| block.get(c))
            .and_then(|plane| plane.get(i))
            .map(|&v| to_f32(v))
            .unwrap_or(0.0)
    };
    let lfe_at = |i: usize| -> f32 {
        lfe.get(i).map(|&v| to_f32(v) * 0.35).unwrap_or(0.0)
    };
    const DIR: f32 = 0.707_106_77;
    let mut out = Vec::with_capacity(frames);
    for i in 0..frames {
        let (mut l, mut r) = match header.amode_arrangement() {
            oxideav_dts::AmodeArrangement::Mono => {
                let m = get(Some(0), i);
                (m, m)
            }
            oxideav_dts::AmodeArrangement::ClR if nch >= 3 => {
                (get(Some(1), i) + get(Some(0), i) * DIR, get(Some(2), i) + get(Some(0), i) * DIR)
            }
            oxideav_dts::AmodeArrangement::LrS if nch >= 3 => {
                (get(Some(0), i) + get(Some(2), i) * DIR, get(Some(1), i) + get(Some(2), i) * DIR)
            }
            oxideav_dts::AmodeArrangement::ClRS if nch >= 4 => (
                get(Some(1), i) + get(Some(0), i) * DIR + get(Some(3), i) * DIR,
                get(Some(2), i) + get(Some(0), i) * DIR + get(Some(3), i) * DIR,
            ),
            oxideav_dts::AmodeArrangement::LrSlSr if nch >= 4 => (
                get(Some(0), i) + get(Some(2), i) * DIR,
                get(Some(1), i) + get(Some(3), i) * DIR,
            ),
            oxideav_dts::AmodeArrangement::ClRSlSr if nch >= 5 => (
                get(Some(1), i) + get(Some(0), i) * DIR + get(Some(3), i) * DIR,
                get(Some(2), i) + get(Some(0), i) * DIR + get(Some(4), i) * DIR,
            ),
            oxideav_dts::AmodeArrangement::ClCrLRSlSr if nch >= 6 => (
                get(Some(2), i) + get(Some(0), i) * DIR + get(Some(4), i) * DIR,
                get(Some(3), i) + get(Some(1), i) * DIR + get(Some(5), i) * DIR,
            ),
            oxideav_dts::AmodeArrangement::ClRLrRrOv if nch >= 6 => (
                get(Some(1), i) + get(Some(0), i) * DIR + get(Some(3), i) * DIR + get(Some(5), i) * 0.5,
                get(Some(2), i) + get(Some(0), i) * DIR + get(Some(4), i) * DIR + get(Some(5), i) * 0.5,
            ),
            oxideav_dts::AmodeArrangement::CfCrLfRfLrRr if nch >= 6 => (
                get(Some(0), i) + get(Some(2), i) + get(Some(4), i) * DIR,
                get(Some(1), i) + get(Some(3), i) + get(Some(5), i) * DIR,
            ),
            oxideav_dts::AmodeArrangement::ClCCrLRSlSr if nch >= 7 => (
                get(Some(3), i)
                    + get(Some(1), i) * DIR
                    + (get(Some(0), i) + get(Some(5), i)) * DIR,
                get(Some(4), i)
                    + get(Some(1), i) * DIR
                    + (get(Some(2), i) + get(Some(6), i)) * DIR,
            ),
            oxideav_dts::AmodeArrangement::ClCrLRSl1Sl2Sr1Sr2 if nch >= 8 => (
                get(Some(2), i)
                    + (get(Some(0), i) + get(Some(4), i) + get(Some(5), i)) * DIR,
                get(Some(3), i)
                    + (get(Some(1), i) + get(Some(6), i) + get(Some(7), i)) * DIR,
            ),
            oxideav_dts::AmodeArrangement::ClCCrLRSlSSr if nch >= 8 => (
                get(Some(3), i)
                    + (get(Some(0), i) + get(Some(1), i) + get(Some(5), i) + get(Some(6), i)) * DIR,
                get(Some(4), i)
                    + (get(Some(2), i) + get(Some(1), i) + get(Some(7), i) + get(Some(6), i)) * DIR,
            ),
            _ => (get(Some(0), i), get(Some(1), i)),
        };
        let low = lfe_at(i);
        l += low;
        r += low;
        out.push([l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)]);
    }
    out
}

/// Opus 多声道解码结果下混为立体声(声道顺序按 OpusHead 映射族/Vorbis 顺序)。
fn downmix_opus(
    channels: &[Vec<f32>],
    frames: usize,
    head: &filmcraft_opus::OpusHead,
) -> Vec<[f32; 2]> {
    let nch = channels.len();
    if nch == 0 {
        return Vec::new();
    }
    if nch == 1 {
        let mono = &channels[0];
        return (0..frames)
            .map(|i| {
                let s = mono.get(i).copied().unwrap_or(0.0).clamp(-1.0, 1.0);
                [s, s]
            })
            .collect();
    }
    let simple_stereo = nch == 2 || head.mapping_family == 0;
    if simple_stereo {
        let l = &channels[0];
        let r = &channels[1];
        return (0..frames)
            .map(|i| {
                [
                    l.get(i).copied().unwrap_or(0.0).clamp(-1.0, 1.0),
                    r.get(i).copied().unwrap_or(0.0).clamp(-1.0, 1.0),
                ]
            })
            .collect();
    }
    // (左, 中置, 右, 左环绕, 右环绕, 低音) 在 Vorbis 顺序中的下标。
    let plan: (usize, Option<usize>, usize, Option<usize>, Option<usize>, Option<usize>) =
        match nch {
            3 => (0, Some(1), 2, None, None, None),
            4 => (0, None, 1, Some(2), Some(3), None),
            5 => (0, Some(1), 2, Some(3), Some(4), None),
            6 => (0, Some(1), 2, Some(3), Some(4), Some(5)),
            7 => (0, Some(1), 2, Some(3), Some(4), Some(6)),
            8 => (0, Some(1), 2, Some(3), Some(4), Some(7)),
            _ => (0, None, 1, Some(2), Some(3), None),
        };
    const CENTER: f32 = 0.707_106_77;
    const SURROUND: f32 = 0.707_106_77;
    const LFE: f32 = 0.35;
    let mut out = Vec::with_capacity(frames);
    for i in 0..frames {
        let get = |idx: Option<usize>| {
            idx.and_then(|c| channels.get(c))
                .and_then(|ch| ch.get(i))
                .copied()
                .unwrap_or(0.0)
        };
        let mut l = get(Some(plan.0));
        let mut r = get(Some(plan.2));
        if let Some(c) = plan.1 {
            let v = get(Some(c)) * CENTER;
            l += v;
            r += v;
        }
        l += get(plan.3) * SURROUND;
        r += get(plan.4) * SURROUND;
        if let Some(lf) = plan.5 {
            let v = get(Some(lf)) * LFE;
            l += v;
            r += v;
        }
        out.push([l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)]);
    }
    out
}

/// 按声道布局(WAV/SMPTE 顺序 L R C [LFE] Ls Rs)下混为立体声。
fn downmix_dolby(
    channels: &[Vec<f32>],
    header: &filmcraft_ac3::Header,
    frames: usize,
) -> Vec<[f32; 2]> {
    let nch = channels.len();
    if nch == 0 {
        return Vec::new();
    }
    if nch == 1 {
        let mono = &channels[0];
        return (0..frames)
            .map(|i| {
                let s = mono.get(i).copied().unwrap_or(0.0).clamp(-1.0, 1.0);
                [s, s]
            })
            .collect();
    }
    let acmod = (header.acmod as usize) & 7;
    let fronts = match acmod {
        1 => 1,
        3 | 5 | 7 => 3,
        _ => 2.min(nch),
    };
    let left_idx = 0usize;
    let right_idx = (fronts >= 2).then_some(1usize);
    let center_idx = (fronts >= 3).then_some(2usize);
    let mut next = fronts.min(nch);
    let lfe_idx = if header.lfeon && next < nch {
        let idx = next;
        next += 1;
        Some(idx)
    } else {
        None
    };
    let surround_start = next.min(nch);
    let surround_count = nch.saturating_sub(surround_start);
    let s_left_idx = (surround_count >= 1).then_some(surround_start);
    let s_right_idx = if surround_count >= 2 {
        Some(surround_start + 1)
    } else {
        s_left_idx
    };
    const CENTER: f32 = 0.707_106_77;
    const SURROUND: f32 = 0.707_106_77;
    const LFE: f32 = 0.35;
    let mut out = Vec::with_capacity(frames);
    for i in 0..frames {
        let get = |idx: Option<usize>| {
            idx.and_then(|c| channels.get(c))
                .and_then(|ch| ch.get(i))
                .copied()
                .unwrap_or(0.0)
        };
        let mut l = get(Some(left_idx));
        let mut r = get(right_idx.or(Some(left_idx)));
        if let Some(c) = center_idx {
            let v = get(Some(c)) * CENTER;
            l += v;
            r += v;
        }
        l += get(s_left_idx) * SURROUND;
        r += get(s_right_idx) * SURROUND;
        if let Some(lf) = lfe_idx {
            let v = get(Some(lf)) * LFE;
            l += v;
            r += v;
        }
        out.push([l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)]);
    }
    out
}

fn track_duration_secs(track: &Track) -> Option<f64> {
    let tb = track.time_base?;
    let dur = track.duration?;
    let time = tb.calc_duration(dur)?;
    let secs = time.as_secs_f64();
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

fn ts_secs(tb: Option<TimeBase>, ts: i64) -> f64 {
    tb.and_then(|tb| tb.calc_time(Timestamp::new(ts)))
        .map(|t| t.as_secs_f64())
        .unwrap_or(0.0)
        .max(0.0)
}

fn dur_secs(tb: Option<TimeBase>, dur: u64) -> f64 {
    tb.and_then(|tb| tb.calc_duration(SphDuration::new(dur)))
        .map(|t| t.as_secs_f64())
        .unwrap_or(0.0)
        .max(0.0)
}

fn supported_video_codec(
    codec: symphonia::core::codecs::video::VideoCodecId,
) -> Option<VideoCodec> {
    if codec == video_codec::CODEC_ID_H264 {
        Some(VideoCodec::H264)
    } else if codec == video_codec::CODEC_ID_HEVC {
        Some(VideoCodec::Hevc)
    } else if codec == video_codec::CODEC_ID_VP9 {
        Some(VideoCodec::Vp9)
    } else if codec == video_codec::CODEC_ID_AV1 {
        Some(VideoCodec::Av1)
    } else {
        None
    }
}

fn video_codec_label(codec: symphonia::core::codecs::video::VideoCodecId) -> &'static str {
    if codec == video_codec::CODEC_ID_HEVC {
        "HEVC/H.265"
    } else if codec == video_codec::CODEC_ID_VP9 {
        "VP9"
    } else if codec == video_codec::CODEC_ID_AV1 {
        "AV1"
    } else if codec == video_codec::CODEC_ID_MPEG4 {
        "MPEG-4"
    } else {
        "不受支持的编码"
    }
}

fn decode_embedded_text(codec: EmbeddedCodec, data: &[u8]) -> Option<String> {
    let raw = String::from_utf8_lossy(data);
    let raw = raw.trim_matches('\0').trim();
    if raw.is_empty() {
        return None;
    }
    let text = match codec {
        EmbeddedCodec::Utf8 | EmbeddedCodec::Vtt => raw.to_string(),
        EmbeddedCodec::Ass | EmbeddedCodec::Ssa => {
            let mut chunks = Vec::new();
            for line in raw.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let line = line
                    .strip_prefix("Dialogue:")
                    .map(str::trim_start)
                    .unwrap_or(line);
                let fields: Vec<&str> = line.splitn(9, ',').collect();
                let text_field = if fields.len() >= 9 {
                    fields[8]
                } else {
                    line
                };
                chunks.push(text_field.to_string());
            }
            chunks.join("\n")
        }
    };
    let cleaned = subtitle::clean_subtitle_text(&text);
    if cleaned.trim().is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn empty_render_image() -> Arc<RenderImage> {
    let buffer = image::RgbaImage::new(1, 1);
    Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
}


#[cfg(test)]
mod tests {
    use super::LinearResampler;

    #[test]
    fn resampler_passthrough_at_step_one() {
        let mut r = LinearResampler::new();
        let frames = [[1.0, 2.0], [3.0, 4.0], [5.0, 6.0]];
        let mut out = r.process(&frames, 1.0);
        out.extend(r.process(&[[7.0, 8.0], [9.0, 10.0]], 1.0));
        // 流式重采样会延后一帧等待下一批数据的插值右端点
        assert_eq!(out, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    }

    #[test]
    fn resampler_continuity_across_buffers() {
        let mut r = LinearResampler::new();
        let a = r.process(&[[0.0, 0.0], [1.0, 1.0]], 0.5);
        let b = r.process(&[[2.0, 2.0], [3.0, 3.0]], 0.5);
        let l: Vec<f32> = a.chunks(2).chain(b.chunks(2)).map(|c| c[0]).collect();
        // 步长 0.5:流式输出 0, 0.5, 1, 1.5, 2, 2.5(尾帧延后到下一批)
        assert_eq!(l, vec![0.0, 0.5, 1.0, 1.5, 2.0, 2.5]);
    }

    #[test]
    #[ignore]
    fn plays_remote_baidu_video() {
        use super::*;
        use purepan_backend::auth::AccountsData;
        use purepan_backend::media::MediaStream;
        use purepan_backend::netdisk::NetdiskClient;

        let accounts_path = std::env::var("ACCOUNTS_JSON").expect("请设置 ACCOUNTS_JSON");
        let data: AccountsData =
            serde_json::from_str(&std::fs::read_to_string(&accounts_path).unwrap()).unwrap();
        let uid = data.active_uid.unwrap_or(data.users[0].uid);
        let user = data.users.into_iter().find(|u| u.uid == uid).unwrap();
        let client = NetdiskClient::new(user).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let rt_handle = rt.handle().clone();
        let (path, size) = rt.block_on(async {
            if let Ok(target) = std::env::var("PUREPAN_TEST_MEDIA_PATH") {
                let target = target.trim().to_string();
                let (dir, name) = match target.rsplit_once('/') {
                    Some((dir, name)) => (if dir.is_empty() { "/" } else { dir }, name),
                    None => ("/", target.as_str()),
                };
                let resp = client.get_file_list(dir, 1, 1000).await.unwrap();
                if let Some(item) = resp.list.iter().find(|item| item.server_filename == name) {
                    return (item.path.clone(), item.size);
                }
                panic!("未找到指定测试媒体: {target}");
            }
            let root = client.get_file_list("/", 1, 200).await.unwrap();
            let mut dirs: Vec<String> = root
                .list
                .iter()
                .filter(|f| f.isdir == 1)
                .take(6)
                .map(|f| f.path.clone())
                .collect();
            dirs.insert(0, "/".into());
            for dir in dirs {
                let resp = client.get_file_list(&dir, 1, 200).await.unwrap();
                for item in resp.list {
                    if item.isdir == 0 {
                        let lower = item.server_filename.to_lowercase();
                        let ext = lower.rsplit('.').next().unwrap_or("");
                        let want_audio = std::env::var("PUREPAN_TEST_MEDIA_KIND")
                            .map(|v| v == "audio")
                            .unwrap_or(false);
                        let matched = if want_audio {
                            matches!(ext, "mp3" | "flac" | "wav" | "aac" | "m4a" | "ogg" | "opus" | "mka")
                        } else {
                            matches!(ext, "mp4" | "mkv" | "mov" | "m4v")
                        };
                        if matched {
                            return (item.path, item.size);
                        }
                    }
                }
            }
            panic!("网盘中未找到测试视频");
        });
        println!("找到远程视频: size={}", size);
        let stream = rt
            .block_on(MediaStream::open_client(client.clone(), &path, size))
            .unwrap();
        let extension = path.rsplit('.').next().unwrap_or("mp4").to_ascii_lowercase();
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (wake_tx, _wake_rx) = async_channel::bounded(1);
        let shared = Arc::new(PlayerShared::new(wake_tx));
        shared.update(|st| {
            st.volume = 0.0;
            st.muted = true;
        });
        let shared2 = shared.clone();
        let thread = std::thread::spawn(move || {
            super::run(stream, extension, rt_handle, cmd_rx, shared2)
        });
        let start = Instant::now();
        loop {
            let st = shared.snapshot();
            if st.state == PlaybackState::Error {
                panic!("远程播放失败: {:?}", st.error);
            }
            if st.audio_only {
                if matches!(st.state, PlaybackState::Playing | PlaybackState::Finished)
                    && st.duration > 0.0
                    && (st.position > 0.15 || st.state == PlaybackState::Finished)
                {
                    break;
                }
            } else if st.frame_seq > 0 && st.duration > 0.0 && st.position > 0.05 {
                break;
            }
            if start.elapsed() > Duration::from_secs(60) {
                panic!(
                    "远程首帧超时: state={:?} duration={} frame_seq={} error={:?} notice={:?}",
                    st.state, st.duration, st.frame_seq, st.error, st.notice
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let first = shared.snapshot();
        println!(
            "远程首帧成功: audio_only={} {}x{} duration={:.2}s elapsed={}ms notice={:?}",
            first.audio_only,
            first.video_width,
            first.video_height,
            first.duration,
            start.elapsed().as_millis(),
            first.notice
        );
        let target = (first.duration * 0.25).clamp(1.0, 30.0);
        cmd_tx
            .send(PlayerCommand::SeekMs((target * 1000.0) as u64))
            .unwrap();
        let seek_start = Instant::now();
        let mut seeked = false;
        while seek_start.elapsed() < Duration::from_secs(60) {
            let st = shared.snapshot();
            if st.state == PlaybackState::Error {
                panic!("远程定位失败: {:?}", st.error);
            }
            let position_ok = if first.audio_only {
                st.position >= target - 1.5
            } else {
                st.frame_seq > first.frame_seq
            };
            if !st.seeking && (st.position - target).abs() < 1.5 && position_ok {
                seeked = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            seeked,
            "远程定位未生效: position={} target={} state={:?}",
            shared.snapshot().position,
            target,
            shared.snapshot().state
        );
        println!(
            "远程定位成功: {:.2}s elapsed={}ms",
            target,
            seek_start.elapsed().as_millis()
        );
        cmd_tx.send(PlayerCommand::Stop).unwrap();
        let result = thread.join().expect("播放线程 panic");
        assert!(result.is_ok(), "播放引擎错误: {:?}", result.err());
        drop(rt);
    }

    /// 本地样本端到端验证:`PUREPAN_TEST_VIDEO=/path/to/video.mp4 cargo test -p purepan-desktop
    /// plays_local_video -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn plays_local_video() {
        use super::*;
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .try_init();

        let path = std::env::var("PUREPAN_TEST_VIDEO").expect("请设置 PUREPAN_TEST_VIDEO");
        let file = std::fs::File::open(&path).expect("打开测试视频失败");
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let extension = path
            .rsplit('.')
            .next()
            .unwrap_or("mp4")
            .to_ascii_lowercase();
        let keyframes = match extension.as_str() {
            "mp4" | "m4v" | "mov" => {
                let probe = std::fs::File::open(&path).expect("打开测试视频失败");
                super::mp4_keyframe_times(probe, size)
            }
            "mkv" => {
                let probe = std::fs::File::open(&path).expect("打开测试视频失败");
                super::mkv_keyframe_times(probe)
            }
            _ => None,
        };
        let codec_hint = match extension.as_str() {
            "mp4" | "m4v" | "mov" => {
                let probe = std::fs::File::open(&path).expect("打开测试视频失败");
                super::mp4_video_codec_hint(probe)
            }
            _ => None,
        };
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (wake_tx, _wake_rx) = async_channel::bounded(1);
        let shared = Arc::new(PlayerShared::new(wake_tx));
        shared.update(|st| {
            st.volume = 0.0;
            st.muted = true;
        });
        let shared2 = shared.clone();
        let thread_shared = shared.clone();
        let thread = std::thread::spawn(move || {
            let result = super::run_with_source(
                Box::new(file),
                extension,
                keyframes,
                codec_hint,
                cmd_rx,
                shared2,
            );
            if let Err(e) = &result {
                thread_shared.set_error(format!("{e:#}"));
            }
            result
        });

        let start = Instant::now();
        loop {
            let st = shared.snapshot();
            if st.state == PlaybackState::Error {
                panic!("播放失败: {:?}", st.error);
            }
            if st.audio_only {
                if matches!(st.state, PlaybackState::Playing | PlaybackState::Finished)
                    && st.duration > 0.0
                    && st.position > 0.15
                {
                    break;
                }
            } else if st.frame_seq > 0 && st.duration > 0.0 {
                break;
            }
            if start.elapsed() > Duration::from_secs(20) {
                panic!(
                    "等待首帧超时: state={:?} duration={} frame_seq={} error={:?}",
                    st.state, st.duration, st.frame_seq, st.error
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let first = shared.snapshot();
        if first.audio_only {
            assert!(first.duration > 0.0);
            println!("音频解码成功: duration={:.2}s", first.duration);
        } else {
            assert!(first.frame.is_some());
            assert!(first.video_width > 0 && first.video_height > 0);
            println!(
                "首帧解码成功: {}x{} duration={:.2}s",
                first.video_width, first.video_height, first.duration
            );
        }

        let target = (first.duration * 0.3).clamp(0.5, (first.duration - 0.3).max(0.5));
        cmd_tx
            .send(PlayerCommand::SeekMs((target * 1000.0) as u64))
            .unwrap();
        let seek_start = Instant::now();
        let mut seeked = false;
        while seek_start.elapsed() < Duration::from_secs(20) {
            let st = shared.snapshot();
            if st.state == PlaybackState::Error {
                panic!("定位失败: {:?}", st.error);
            }
            let position_ok = if first.audio_only {
                st.position >= target - 1.5
            } else {
                st.frame_seq > first.frame_seq
            };
            if !st.seeking && (st.position - target).abs() < 1.5 && position_ok {
                seeked = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(
            seeked,
            "定位未生效: position={} target={} state={:?}",
            shared.snapshot().position,
            target,
            shared.snapshot().state
        );
        println!("定位成功: {:.2}s -> {:.2}s", target, shared.snapshot().position);

        cmd_tx.send(PlayerCommand::TogglePlay).unwrap();
        std::thread::sleep(Duration::from_millis(350));
        let paused = shared.snapshot();
        assert_eq!(paused.state, PlaybackState::Paused);
        std::thread::sleep(Duration::from_millis(300));
        let paused2 = shared.snapshot();
        assert!(
            (paused2.position - paused.position).abs() < 0.05,
            "暂停时位置漂移: {} -> {}",
            paused.position,
            paused2.position
        );

        cmd_tx.send(PlayerCommand::TogglePlay).unwrap();
        std::thread::sleep(Duration::from_millis(600));
        let resumed = shared.snapshot();
        assert_eq!(resumed.state, PlaybackState::Playing);
        assert!(resumed.position > paused2.position);
        println!("恢复播放成功: position={:.2}s", resumed.position);

        let duration = shared.snapshot().duration;
        let near_end = (duration - 0.8).max(0.0);
        cmd_tx
            .send(PlayerCommand::SeekMs((near_end * 1000.0) as u64))
            .unwrap();
        let end_start = Instant::now();
        let mut finished = false;
        while end_start.elapsed() < Duration::from_secs(20) {
            let st = shared.snapshot();
            if st.state == PlaybackState::Error {
                panic!("结尾播放失败: {:?}", st.error);
            }
            if st.state == PlaybackState::Finished {
                finished = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(
            finished,
            "未正常播放到结尾: state={:?} position={}",
            shared.snapshot().state,
            shared.snapshot().position
        );
        let ended = shared.snapshot();
        assert!((ended.position - duration).abs() < 0.2);
        println!("播放结束状态正常: position={:.2}s", ended.position);

        cmd_tx.send(PlayerCommand::Stop).unwrap();
        let result = thread.join().expect("播放线程 panic");
        assert!(result.is_ok(), "播放引擎错误: {:?}", result.err());
    }



}
