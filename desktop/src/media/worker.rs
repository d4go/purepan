//! 独立视频解码线程:网络读取、解封装与音频解码不再被视频解码阻塞。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;

use anyhow::{bail, Result};
use tracing::debug;

use super::convert::SharedTarget;
use super::h264::{parse_avc_config, DecodedVideoFrame};
use super::video::{parse_hevc_config, VideoCodec, VideoDecoder};

pub(crate) struct WorkerConfig {
    pub codec: VideoCodec,
    pub extra_data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub target: SharedTarget,
    pub base_pts: f64,
    pub frame_duration: Arc<AtomicU64>,
}

pub(crate) enum VideoCmd {
    Packet { data: Vec<u8>, pts: f64 },
    Flush,
}

pub(crate) enum VideoOut {
    Frame { pts: f64, decoded: DecodedVideoFrame },
    Eof,
}

pub(crate) struct VideoWorker {
    cmd_tx: Option<SyncSender<VideoCmd>>,
    pub(crate) out_rx: Receiver<VideoOut>,
}

impl VideoWorker {
    pub fn spawn(config: WorkerConfig) -> Result<Self> {
        let (cmd_tx, cmd_rx) = sync_channel::<VideoCmd>(64);
        let (out_tx, out_rx) = sync_channel::<VideoOut>(4);
        let (ready_tx, ready_rx) = sync_channel::<std::result::Result<(), String>>(0);
        std::thread::Builder::new()
            .name("purepan-video".into())
            .spawn(move || worker_main(config, cmd_rx, out_tx, ready_tx))
            .map_err(|e| anyhow::anyhow!("启动视频解码线程失败: {e}"))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                cmd_tx: Some(cmd_tx),
                out_rx,
            }),
            Ok(Err(message)) => bail!("{message}"),
            Err(_) => bail!("视频解码线程初始化失败"),
        }
    }

    pub fn try_send_packet(
        &self,
        data: Vec<u8>,
        pts: f64,
    ) -> std::result::Result<(), (Vec<u8>, f64)> {
        let Some(tx) = &self.cmd_tx else {
            return Ok(());
        };
        match tx.try_send(VideoCmd::Packet { data, pts }) {
            Ok(()) => Ok(()),
            Err(std::sync::mpsc::TrySendError::Full(VideoCmd::Packet { data, pts })) => {
                Err((data, pts))
            }
            Err(_) => Ok(()),
        }
    }

    pub fn send_flush(&self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(VideoCmd::Flush);
        }
    }
}

impl Drop for VideoWorker {
    fn drop(&mut self) {
        self.cmd_tx.take();
    }
}

type OrderedFrame = BTreeMap<(i64, u64), (f64, DecodedVideoFrame)>;

fn emit_ready(
    ordered: &mut OrderedFrame,
    reorder_depth: usize,
    force: bool,
    out_tx: &SyncSender<VideoOut>,
) -> bool {
    while !ordered.is_empty() && (force || ordered.len() > reorder_depth) {
        let Some((_, (pts, decoded))) = ordered.pop_first() else {
            break;
        };
        if out_tx
            .send(VideoOut::Frame { pts, decoded })
            .is_err()
        {
            return false;
        }
    }
    true
}

fn queue_frame(
    ordered: &mut OrderedFrame,
    seq: &mut u64,
    mut frame: DecodedVideoFrame,
    fallback_pts: &mut f64,
    frame_duration: f64,
) {
    let pts = match frame.pts.take() {
        Some(pts) => {
            *fallback_pts = pts + frame_duration;
            pts
        }
        None => {
            let pts = *fallback_pts;
            *fallback_pts += frame_duration;
            pts
        }
    };
    let key = ((pts * 1_000_000.0).round() as i64, *seq);
    *seq += 1;
    ordered.insert(key, (pts, frame));
}

fn worker_main(
    config: WorkerConfig,
    cmd_rx: Receiver<VideoCmd>,
    out_tx: SyncSender<VideoOut>,
    ready_tx: SyncSender<std::result::Result<(), String>>,
) {
    let mut decoder = match VideoDecoder::new(
        config.codec,
        &config.extra_data,
        config.width,
        config.height,
        config.target.clone(),
    ) {
        Ok(decoder) => {
            let _ = ready_tx.send(Ok(()));
            decoder
        }
        Err(e) => {
            let _ = ready_tx.send(Err(format!("{e:#}")));
            return;
        }
    };
    // Windows Media Foundation 按解码顺序输出含 B 帧的帧,按 SPS 重排深度缓存后按显示顺序输出;
    // FFmpeg 内部已处理 B 帧重排,无需二次缓存
    let reorder_depth = if decoder.needs_reorder() {
        compute_reorder_depth(config.codec, &config.extra_data)
    } else {
        0
    };
    if reorder_depth > 0 {
        debug!("视频重排深度: {reorder_depth}");
    }
    let mut fallback_pts = config.base_pts.max(0.0);
    let mut ordered: OrderedFrame = BTreeMap::new();
    let mut seq = 0u64;
    loop {
        match cmd_rx.recv() {
            Ok(VideoCmd::Packet { data, pts }) => match decoder.decode(&data, pts) {
                Ok(frames) => {
                    let frame_duration =
                        f64::from_bits(config.frame_duration.load(Ordering::Relaxed));
                    for frame in frames {
                        queue_frame(
                            &mut ordered,
                            &mut seq,
                            frame,
                            &mut fallback_pts,
                            frame_duration,
                        );
                    }
                    if !emit_ready(&mut ordered, reorder_depth, false, &out_tx) {
                        return;
                    }
                }
                Err(e) => debug!("视频帧解码失败(已跳过): {e:#}"),
            },
            Ok(VideoCmd::Flush) => {
                let frames = decoder.flush();
                let frame_duration =
                    f64::from_bits(config.frame_duration.load(Ordering::Relaxed));
                for frame in frames {
                    queue_frame(
                        &mut ordered,
                        &mut seq,
                        frame,
                        &mut fallback_pts,
                        frame_duration,
                    );
                }
                if !emit_ready(&mut ordered, reorder_depth, true, &out_tx) {
                    return;
                }
                let _ = out_tx.send(VideoOut::Eof);
                return;
            }
            Err(_) => return,
        }
    }
}

fn compute_reorder_depth(codec: VideoCodec, extra_data: &[u8]) -> usize {
    match codec {
        VideoCodec::Hevc => hevc_reorder_depth(extra_data).unwrap_or(8),
        VideoCodec::H264 => h264_reorder_depth(extra_data).unwrap_or(4),
        _ => 0,
    }
}

fn hevc_reorder_depth(extra_data: &[u8]) -> Option<usize> {
    let config = parse_hevc_config(extra_data).ok()?;
    let sps_nal = config.parameter_sets.iter().find(|nal| {
        nal.len() > 2 && ((nal[0] >> 1) & 0x3f) == 33
    })?;
    let rbsp = rusty_h265::nal::unescape(&sps_nal[2..]);
    let sps = rusty_h265::ps::parse_sps(&rbsp.data).ok()?;
    let layers = (sps.max_sub_layers_minus1 as usize + 1).min(8);
    let depth = sps.ordering[..layers]
        .iter()
        .map(|ordering| ordering.max_num_reorder_pics)
        .max()
        .unwrap_or(0);
    Some((depth as usize).min(16))
}

struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    fn bits(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            if self.bit >= self.data.len() * 8 {
                return None;
            }
            let byte = self.data[self.bit / 8];
            let bit = (byte >> (7 - (self.bit % 8))) & 1;
            value = (value << 1) | bit as u32;
            self.bit += 1;
        }
        Some(value)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0u32;
        while self.bits(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let rest = self.bits(zeros)? as u64;
        Some(((1u64 << zeros) - 1 + rest) as u32)
    }

    fn se(&mut self) -> Option<i32> {
        let code = self.ue()? as i64;
        Some(if code % 2 == 1 {
            ((code + 1) / 2) as i32
        } else {
            (-(code / 2)) as i32
        })
    }
}

fn h264_unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0usize;
    for &byte in data {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

fn skip_h264_hrd(reader: &mut BitReader) -> Option<()> {
    let cpb_count = reader.ue()? + 1;
    if cpb_count > 32 {
        return None;
    }
    reader.bits(4)?;
    reader.bits(4)?;
    for _ in 0..cpb_count {
        let _ = reader.ue()?;
        let _ = reader.ue()?;
        reader.bits(1)?;
    }
    reader.bits(5)?;
    reader.bits(5)?;
    reader.bits(5)?;
    reader.bits(5)?;
    Some(())
}

fn h264_reorder_depth(extra_data: &[u8]) -> Option<usize> {
    let config = parse_avc_config(extra_data).ok()?;
    let sps = config.sps.first()?;
    if sps.len() < 4 {
        return None;
    }
    let rbsp = h264_unescape(&sps[1..]);
    let mut reader = BitReader::new(&rbsp);
    let profile = reader.bits(8)?;
    reader.bits(8)?;
    reader.bits(8)?;
    let _ = reader.ue()?;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let chroma_format_idc = reader.ue()?;
        if chroma_format_idc == 3 {
            reader.bits(1)?;
        }
        let _ = reader.ue()?;
        let _ = reader.ue()?;
        reader.bits(1)?;
        if reader.bits(1)? != 0 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for index in 0..count {
                if reader.bits(1)? != 0 {
                    let size = if index < 6 { 16 } else { 64 };
                    let mut last = 8i32;
                    let mut next = 8i32;
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + reader.se()? + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    let _ = reader.ue()?;
    let poc_type = reader.ue()?;
    if poc_type == 0 {
        let _ = reader.ue()?;
    } else if poc_type == 1 {
        reader.bits(1)?;
        let _ = reader.se()?;
        let _ = reader.se()?;
        let count = reader.ue()?;
        for _ in 0..count {
            let _ = reader.se()?;
        }
    }
    let max_num_ref_frames = reader.ue()?;
    reader.bits(1)?;
    let _ = reader.ue()?;
    let _ = reader.ue()?;
    if reader.bits(1)? == 0 {
        reader.bits(1)?;
    }
    reader.bits(1)?;
    if reader.bits(1)? != 0 {
        for _ in 0..4 {
            let _ = reader.ue()?;
        }
    }
    let fallback = (max_num_ref_frames as usize).clamp(1, 16);
    if reader.bits(1)? == 0 {
        return Some(fallback);
    }
    if reader.bits(1)? != 0 {
        let aspect_ratio_idc = reader.bits(8)?;
        if aspect_ratio_idc == 255 {
            reader.bits(16)?;
            reader.bits(16)?;
        }
    }
    if reader.bits(1)? != 0 {
        reader.bits(1)?;
    }
    if reader.bits(1)? != 0 {
        reader.bits(3)?;
        reader.bits(1)?;
        if reader.bits(1)? != 0 {
            reader.bits(8)?;
            reader.bits(8)?;
            reader.bits(8)?;
        }
    }
    if reader.bits(1)? != 0 {
        let _ = reader.ue()?;
        let _ = reader.ue()?;
    }
    if reader.bits(1)? != 0 {
        reader.bits(32)?;
        reader.bits(32)?;
        reader.bits(1)?;
    }
    let mut has_hrd = false;
    if reader.bits(1)? != 0 {
        skip_h264_hrd(&mut reader)?;
        has_hrd = true;
    }
    if reader.bits(1)? != 0 {
        skip_h264_hrd(&mut reader)?;
        has_hrd = true;
    }
    if has_hrd {
        reader.bits(1)?;
    }
    reader.bits(1)?;
    if reader.bits(1)? != 0 {
        reader.bits(1)?;
        let _ = reader.ue()?;
        let _ = reader.ue()?;
        let _ = reader.ue()?;
        let _ = reader.ue()?;
        let max_num_reorder_frames = reader.ue()?;
        let _ = reader.ue()?;
        return Some((max_num_reorder_frames as usize).min(16));
    }
    Some(fallback)
}
