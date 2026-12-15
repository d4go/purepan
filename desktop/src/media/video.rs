//! 多视频编码解码:HEVC(rusty_h265)、VP9(rusty_vp9)、AV1(rav1d/dav1d)统一输出 BGRA。

use std::io::{Read, Seek, SeekFrom};
use std::ptr::NonNull;

use anyhow::{bail, Result};
use tracing::{debug, warn};

use super::h264::{DecodedVideoFrame, H264Decoder};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
    Vp9,
    Av1,
}

pub enum VideoDecoder {
    H264(H264Decoder),
    Hevc(HevcDecoder),
    Vp9(Vp9Decoder),
    Av1(Av1Decoder),
}

impl VideoDecoder {
    pub fn new(codec: VideoCodec, extra_data: &[u8]) -> Result<Self> {
        Ok(match codec {
            VideoCodec::H264 => Self::H264(H264Decoder::new(extra_data)?),
            VideoCodec::Hevc => Self::Hevc(HevcDecoder::new(extra_data)?),
            VideoCodec::Vp9 => Self::Vp9(Vp9Decoder::new(extra_data)?),
            VideoCodec::Av1 => Self::Av1(Av1Decoder::new(extra_data)?),
        })
    }

    pub fn decode(&mut self, sample: &[u8]) -> Result<Vec<DecodedVideoFrame>> {
        match self {
            Self::H264(decoder) => Ok(decoder
                .decode(sample)?
                .into_iter()
                .collect::<Vec<_>>()),
            Self::Hevc(decoder) => decoder.decode(sample),
            Self::Vp9(decoder) => decoder.decode(sample),
            Self::Av1(decoder) => decoder.decode(sample),
        }
    }

    pub fn flush(&mut self) -> Vec<DecodedVideoFrame> {
        match self {
            Self::H264(decoder) => match decoder.flush() {
                Ok(frames) => frames,
                Err(e) => {
                    debug!("H.264 flush 失败(已忽略): {e:#}");
                    Vec::new()
                }
            },
            Self::Hevc(decoder) => decoder.flush(),
            Self::Vp9(decoder) => decoder.flush(),
            Self::Av1(decoder) => decoder.flush(),
        }
    }
}

// ───────────────────────── MP4 编码探测 ─────────────────────────

fn mp4_boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size32 = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let typ = [data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]];
        let (size, header) = if size32 == 1 {
            if pos + 16 > data.len() {
                break;
            }
            let size64 = u64::from_be_bytes([
                data[pos + 8],
                data[pos + 9],
                data[pos + 10],
                data[pos + 11],
                data[pos + 12],
                data[pos + 13],
                data[pos + 14],
                data[pos + 15],
            ]);
            if size64 > usize::MAX as u64 {
                break;
            }
            (size64 as usize, 16usize)
        } else if size32 == 0 {
            (data.len() - pos, 8usize)
        } else {
            (size32 as usize, 8usize)
        };
        if size < header || pos + size > data.len() {
            break;
        }
        out.push((typ, &data[pos + header..pos + size]));
        pos += size;
    }
    out
}

fn mp4_fourcc_codec(fourcc: &[u8; 4]) -> Option<VideoCodec> {
    match fourcc {
        b"av01" => Some(VideoCodec::Av1),
        b"vp09" => Some(VideoCodec::Vp9),
        b"hvc1" | b"hev1" => Some(VideoCodec::Hevc),
        b"avc1" | b"avc3" => Some(VideoCodec::H264),
        _ => None,
    }
}

fn parse_mp4_moov(moov: &[u8]) -> Option<(u32, VideoCodec)> {
    for (typ, trak) in mp4_boxes(moov) {
        if &typ != b"trak" {
            continue;
        }
        let children = mp4_boxes(trak);
        let Some((_, tkhd)) = children.iter().find(|(t, _)| t == b"tkhd") else {
            continue;
        };
        if tkhd.len() < 4 {
            continue;
        }
        let version = tkhd[0];
        let id_off = if version == 1 { 20 } else { 12 };
        if tkhd.len() < id_off + 4 {
            continue;
        }
        let track_id =
            u32::from_be_bytes([tkhd[id_off], tkhd[id_off + 1], tkhd[id_off + 2], tkhd[id_off + 3]]);
        let Some((_, mdia)) = children.iter().find(|(t, _)| t == b"mdia") else {
            continue;
        };
        let mdia_children = mp4_boxes(mdia);
        let Some((_, hdlr)) = mdia_children.iter().find(|(t, _)| t == b"hdlr") else {
            continue;
        };
        if hdlr.len() < 12 || &hdlr[8..12] != b"vide" {
            continue;
        }
        let Some((_, minf)) = mdia_children.iter().find(|(t, _)| t == b"minf") else {
            continue;
        };
        let Some((_, stbl)) = mp4_boxes(minf).into_iter().find(|(t, _)| t == b"stbl") else {
            continue;
        };
        let Some((_, stsd)) = mp4_boxes(stbl).into_iter().find(|(t, _)| t == b"stsd") else {
            continue;
        };
        if stsd.len() < 16 {
            continue;
        }
        let fourcc = [stsd[12], stsd[13], stsd[14], stsd[15]];
        if let Some(codec) = mp4_fourcc_codec(&fourcc) {
            return Some((track_id, codec));
        }
    }
    None
}

/// 读取 MP4/MOV 的 moov,识别 Symphonia 尚未映射的 av01/vp09 视频轨道编码。
pub fn mp4_video_codec_hint<R: Read + Seek>(mut reader: R) -> Option<(u32, VideoCodec)> {
    let file_len = reader.seek(SeekFrom::End(0)).ok()?;
    if file_len < 16 {
        return None;
    }
    let mut pos = 0u64;
    while pos + 8 <= file_len {
        reader.seek(SeekFrom::Start(pos)).ok()?;
        let mut head = [0u8; 8];
        if reader.read_exact(&mut head).is_err() {
            return None;
        }
        let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let typ = [head[4], head[5], head[6], head[7]];
        let (size, header) = if size32 == 1 {
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext).ok()?;
            (u64::from_be_bytes(ext), 16u64)
        } else if size32 == 0 {
            (file_len - pos, 8u64)
        } else {
            (u64::from(size32), 8u64)
        };
        if size < header || pos.checked_add(size)? > file_len {
            return None;
        }
        if &typ == b"moov" {
            let payload_len = usize::try_from(size - header).ok()?;
            if payload_len == 0 || payload_len > 64 * 1024 * 1024 {
                return None;
            }
            let mut moov = vec![0u8; payload_len];
            reader.read_exact(&mut moov).ok()?;
            return parse_mp4_moov(&moov);
        }
        pos += size;
    }
    None
}

// ───────────────────────── 通用 YUV → BGRA ─────────────────────────

#[inline(always)]
fn scale8(v: u16, bit_depth: u8) -> i32 {
    if bit_depth <= 8 {
        v as i32
    } else {
        let shift = bit_depth - 8;
        ((v as i32 + (1 << (shift - 1))) >> shift).clamp(0, 255)
    }
}

#[inline(always)]
fn yuv_pixel_bgra(y: i32, u: i32, v: i32, bt709: bool) -> [u8; 4] {
    let c = (y - 16).max(0) as f32;
    let d = (u - 128) as f32;
    let e = (v - 128) as f32;
    let (r, g, b) = if bt709 {
        (
            1.164 * c + 1.793 * e,
            1.164 * c - 0.213 * d - 0.533 * e,
            1.164 * c + 2.112 * d,
        )
    } else {
        (
            1.164 * c + 1.596 * e,
            1.164 * c - 0.392 * d - 0.813 * e,
            1.164 * c + 2.017 * d,
        )
    };
    [
        b.clamp(0.0, 255.0) as u8,
        g.clamp(0.0, 255.0) as u8,
        r.clamp(0.0, 255.0) as u8,
        255,
    ]
}

#[allow(clippy::too_many_arguments)]
fn convert_yuv<FY, FU, FV>(
    width: usize,
    height: usize,
    ss_x: usize,
    ss_y: usize,
    bit_depth: u8,
    mono: bool,
    mut get_y: FY,
    mut get_u: FU,
    mut get_v: FV,
) -> Vec<u8>
where
    FY: FnMut(usize, usize) -> u16,
    FU: FnMut(usize, usize) -> u16,
    FV: FnMut(usize, usize) -> u16,
{
    let bt709 = width >= 1280 || height >= 720;
    let neutral = 1u16 << (bit_depth.saturating_sub(1));
    let mut out = vec![0u8; width * height * 4];
    for row in 0..height {
        for col in 0..width {
            let y = scale8(get_y(col, row), bit_depth);
            let (u, v) = if mono {
                (scale8(neutral, bit_depth), scale8(neutral, bit_depth))
            } else {
                (
                    scale8(get_u(col / ss_x, row / ss_y), bit_depth),
                    scale8(get_v(col / ss_x, row / ss_y), bit_depth),
                )
            };
            let px = yuv_pixel_bgra(y, u, v, bt709);
            let idx = (row * width + col) * 4;
            out[idx..idx + 4].copy_from_slice(&px);
        }
    }
    out
}

// ───────────────────────── HEVC (rusty_h265) ─────────────────────────

struct HevcConfig {
    length_size: usize,
    parameter_sets: Vec<Vec<u8>>,
}

fn parse_hevc_config(data: &[u8]) -> Result<HevcConfig> {
    if data.len() < 23 {
        bail!("HEVC 解码配置过短");
    }
    let length_size = ((data[21] & 0x03) + 1) as usize;
    let num_arrays = data[22] as usize;
    let mut cursor = 23usize;
    let mut parameter_sets = Vec::new();
    for _ in 0..num_arrays {
        if cursor + 3 > data.len() {
            break;
        }
        let nal_type = data[cursor] & 0x3f;
        let count = u16::from_be_bytes([data[cursor + 1], data[cursor + 2]]) as usize;
        cursor += 3;
        for _ in 0..count {
            if cursor + 2 > data.len() {
                bail!("HEVC 参数集长度缺失");
            }
            let len = u16::from_be_bytes([data[cursor], data[cursor + 1]]) as usize;
            cursor += 2;
            if len == 0 || cursor + len > data.len() {
                bail!("HEVC 参数集数据越界");
            }
            if matches!(nal_type, 32 | 33 | 34) {
                parameter_sets.push(data[cursor..cursor + len].to_vec());
            }
            cursor += len;
        }
    }
    Ok(HevcConfig {
        length_size,
        parameter_sets,
    })
}

fn split_annexb(sample: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i = 0usize;
    let mut start: Option<usize> = None;
    while i + 3 <= sample.len() {
        let start_len = if sample[i] == 0 && sample[i + 1] == 0 && sample[i + 2] == 1 {
            Some(3)
        } else if i + 4 <= sample.len()
            && sample[i] == 0
            && sample[i + 1] == 0
            && sample[i + 2] == 0
            && sample[i + 3] == 1
        {
            Some(4)
        } else {
            None
        };
        if let Some(len) = start_len {
            if let Some(s) = start {
                let end = i.min(sample.len());
                if end > s {
                    nals.push(&sample[s..end]);
                }
            }
            i += len;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        if s < sample.len() {
            nals.push(&sample[s..]);
        }
    }
    nals
}

fn try_split_length_prefixed<'a>(sample: &'a [u8], length_size: usize) -> Option<Vec<&'a [u8]>> {
    let n = length_size.clamp(1, 4);
    let mut nals = Vec::new();
    let mut cursor = 0usize;
    while cursor < sample.len() {
        if cursor + n > sample.len() {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | sample[cursor + i] as usize;
        }
        cursor += n;
        if len == 0 || cursor + len > sample.len() {
            return None;
        }
        nals.push(&sample[cursor..cursor + len]);
        cursor += len;
    }
    (cursor == sample.len() && !nals.is_empty()).then_some(nals)
}

fn split_sample_nals(sample: &[u8], length_size: usize) -> Vec<&[u8]> {
    if sample.is_empty() {
        return Vec::new();
    }
    let looks_annexb = sample.len() >= 4
        && sample[0] == 0
        && sample[1] == 0
        && (sample[2] == 1 || (sample[2] == 0 && sample[3] == 1));
    if looks_annexb {
        let nals = split_annexb(sample);
        if !nals.is_empty() {
            return nals;
        }
    }
    if let Some(nals) = try_split_length_prefixed(sample, length_size) {
        return nals;
    }
    split_annexb(sample)
}

pub struct HevcDecoder {
    decoder: rusty_h265::Decoder,
    length_size: usize,
    error_count: usize,
}

impl HevcDecoder {
    pub fn new(extra_data: &[u8]) -> Result<Self> {
        let (length_size, parameter_sets) = if extra_data.len() >= 23 {
            let cfg = parse_hevc_config(extra_data)?;
            (cfg.length_size, cfg.parameter_sets)
        } else {
            (4, Vec::new())
        };
        let mut decoder = rusty_h265::Decoder::new();
        for nal in &parameter_sets {
            if let Err(e) = decoder.push_nal(nal, None) {
                debug!("HEVC 参数集解析失败: {e}");
            }
        }
        Ok(Self {
            decoder,
            length_size,
            error_count: 0,
        })
    }

    pub fn decode(&mut self, sample: &[u8]) -> Result<Vec<DecodedVideoFrame>> {
        let nals = split_sample_nals(sample, self.length_size);
        if nals.is_empty() {
            return Ok(Vec::new());
        }
        let mut last_error = None;
        for nal in nals {
            if let Err(e) = self.decoder.push_nal(nal, None) {
                self.error_count += 1;
                if self.error_count <= 6 {
                    debug!("HEVC push_nal error (type {}): {e}", (nal[0] >> 1) & 0x3f);
                }
                if last_error.is_none() {
                    last_error = Some(e.to_string());
                }
            }
        }
        let mut out = Vec::new();
        loop {
            match self.decoder.next_frame() {
                Ok(frame) => {
                    if let Some(decoded) = convert_hevc_frame(&frame) {
                        out.push(decoded);
                    }
                }
                Err(rusty_h265::Error::Again) | Err(rusty_h265::Error::Eof) => break,
                Err(e) => {
                    if last_error.is_none() {
                        last_error = Some(e.to_string());
                    }
                    break;
                }
            }
        }
        if out.is_empty() {
            if let Some(err) = last_error {
                debug!("HEVC 帧解码失败(已跳过): {err}");
            }
        }
        Ok(out)
    }

    pub fn flush(&mut self) -> Vec<DecodedVideoFrame> {
        self.decoder.flush();
        let mut out = Vec::new();
        loop {
            match self.decoder.next_frame() {
                Ok(frame) => {
                    if let Some(decoded) = convert_hevc_frame(&frame) {
                        out.push(decoded);
                    }
                }
                Err(_) => break,
            }
        }
        out
    }
}

fn convert_hevc_frame(frame: &rusty_h265::Frame) -> Option<DecodedVideoFrame> {
    let pic = &frame.picture;
    let width = frame.width;
    let height = frame.height;
    if width == 0 || height == 0 {
        return None;
    }
    let (cx, cy, _, _) = pic.crop;
    let bit_depth = pic.bit_depth_luma.max(1);
    let chroma_format = pic.chroma_format_idc;
    let mono = chroma_format == 0;
    let (ss_x, ss_y) = match chroma_format {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    let y_plane = &pic.planes[0];
    let u_plane = &pic.planes[1];
    let v_plane = &pic.planes[2];
    let ux0 = cx / ss_x;
    let uy0 = cy / ss_y;
    let bgra = convert_yuv(
        width,
        height,
        ss_x,
        ss_y,
        bit_depth,
        mono,
        |x, y| {
            let row = cy + y;
            let col = cx + x;
            if row < y_plane.height && col < y_plane.width {
                y_plane.data[row * y_plane.stride + col]
            } else {
                0
            }
        },
        |x, y| {
            let row = uy0 + y;
            let col = ux0 + x;
            if row < u_plane.height && col < u_plane.width {
                u_plane.data[row * u_plane.stride + col]
            } else {
                1 << (bit_depth - 1)
            }
        },
        |x, y| {
            let row = uy0 + y;
            let col = ux0 + x;
            if row < v_plane.height && col < v_plane.width {
                v_plane.data[row * v_plane.stride + col]
            } else {
                1 << (bit_depth - 1)
            }
        },
    );
    Some(DecodedVideoFrame {
        width: width as u32,
        height: height as u32,
        bgra,
    })
}

// ───────────────────────── VP9 (rusty_vp9) ─────────────────────────

pub struct Vp9Decoder {
    decoder: rusty_vp9::Vp9Decoder,
}

impl Vp9Decoder {
    pub fn new(_extra_data: &[u8]) -> Result<Self> {
        Ok(Self {
            decoder: rusty_vp9::Vp9Decoder::new(),
        })
    }

    pub fn decode(&mut self, sample: &[u8]) -> Result<Vec<DecodedVideoFrame>> {
        if sample.is_empty() {
            return Ok(Vec::new());
        }
        if let Err(e) = self.decoder.push(sample, None) {
            debug!("VP9 包解析失败(已跳过): {e}");
            return Ok(Vec::new());
        }
        Ok(self.drain())
    }

    pub fn flush(&mut self) -> Vec<DecodedVideoFrame> {
        self.decoder.flush();
        self.drain()
    }

    fn drain(&mut self) -> Vec<DecodedVideoFrame> {
        let mut out = Vec::new();
        loop {
            match self.decoder.next_frame() {
                Ok(frame) => {
                    if let Some(decoded) = convert_vp9_frame(&frame) {
                        out.push(decoded);
                    }
                }
                Err(rusty_vp9::Error::Again) | Err(rusty_vp9::Error::Eof) => break,
                Err(e) => {
                    debug!("VP9 帧解码失败(已跳过): {e}");
                    break;
                }
            }
        }
        out
    }
}

fn convert_vp9_frame(frame: &rusty_vp9::DecodedFrame) -> Option<DecodedVideoFrame> {
    let width = frame.width as usize;
    let height = frame.height as usize;
    if width == 0 || height == 0 || frame.planes.len() < 3 {
        return None;
    }
    let bit_depth = frame.bit_depth.clamp(8, 12) as u8;
    let ss_x = if frame.subsampling_x != 0 { 2 } else { 1 };
    let ss_y = if frame.subsampling_y != 0 { 2 } else { 1 };
    let y_plane = &frame.planes[0];
    let u_plane = &frame.planes[1];
    let v_plane = &frame.planes[2];
    let y_stride = *frame.strides.first().unwrap_or(&width);
    let u_stride = *frame.strides.get(1).unwrap_or(&0);
    let v_stride = *frame.strides.get(2).unwrap_or(&0);
    let read = |plane: &[u8], stride: usize, x: usize, y: usize| -> u16 {
        if bit_depth <= 8 {
            plane.get(y * stride + x).copied().unwrap_or(0) as u16
        } else {
            let idx = y * stride + x * 2;
            match (plane.get(idx), plane.get(idx + 1)) {
                (Some(lo), Some(hi)) => u16::from_le_bytes([*lo, *hi]),
                _ => 0,
            }
        }
    };
    let bgra = convert_yuv(
        width,
        height,
        ss_x,
        ss_y,
        bit_depth,
        false,
        |x, y| read(y_plane, y_stride, x, y),
        |x, y| read(u_plane, u_stride, x, y),
        |x, y| read(v_plane, v_stride, x, y),
    );
    Some(DecodedVideoFrame {
        width: frame.width,
        height: frame.height,
        bgra,
    })
}

// ───────────────────────── AV1 (rav1d / dav1d) ─────────────────────────

mod av1_ffi {
    pub use rav1d::include::dav1d::data::Dav1dData;
    pub use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
    pub use rav1d::include::dav1d::headers::{
        Dav1dPixelLayout, DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420,
        DAV1D_PIXEL_LAYOUT_I422,
    };
    pub use rav1d::include::dav1d::picture::Dav1dPicture;
    pub use rav1d::src::lib::{
        dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings,
        dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data,
    };
}

pub struct Av1Decoder {
    ctx: Option<av1_ffi::Dav1dContext>,
}

impl Av1Decoder {
    pub fn new(_extra_data: &[u8]) -> Result<Self> {
        use std::mem::MaybeUninit;
        let mut settings = MaybeUninit::<av1_ffi::Dav1dSettings>::uninit();
        let mut ctx: Option<av1_ffi::Dav1dContext> = None;
        unsafe {
            av1_ffi::dav1d_default_settings(NonNull::new_unchecked(settings.as_mut_ptr()));
            let mut settings = settings.assume_init();
            settings.n_threads = 0;
            settings.apply_grain = 0;
            let res = av1_ffi::dav1d_open(
                Some(NonNull::from(&mut ctx)),
                Some(NonNull::from(&mut settings)),
            );
            if res.0 != 0 || ctx.is_none() {
                bail!("AV1 解码器初始化失败 (err {})", res.0);
            }
        }
        Ok(Self { ctx })
    }

    pub fn decode(&mut self, sample: &[u8]) -> Result<Vec<DecodedVideoFrame>> {
        if sample.is_empty() {
            return Ok(Vec::new());
        }
        let Some(ctx) = self.ctx else {
            bail!("AV1 解码器已关闭");
        };
        let mut out = Vec::new();
        let mut data = av1_ffi::Dav1dData::default();
        let ptr = unsafe {
            av1_ffi::dav1d_data_create(Some(NonNull::from(&mut data)), sample.len())
        };
        if ptr.is_null() {
            bail!("AV1 分配解码缓冲失败");
        }
        unsafe {
            std::ptr::copy_nonoverlapping(sample.as_ptr(), ptr, sample.len());
        }
        let mut attempts = 0usize;
        let mut fatal: Option<i32> = None;
        loop {
            attempts += 1;
            if attempts > 10000 {
                fatal = Some(-libc::EAGAIN);
                break;
            }
            let res = unsafe {
                av1_ffi::dav1d_send_data(Some(ctx), Some(NonNull::from(&mut data)))
            };
            self.drain_pictures(&mut out);
            if res.0 == 0 {
                break;
            }
            if res.0 == -libc::EAGAIN {
                if data.sz == 0 {
                    break;
                }
                continue;
            }
            fatal = Some(res.0);
            break;
        }
        unsafe {
            av1_ffi::dav1d_data_unref(Some(NonNull::from(&mut data)));
        }
        if let Some(code) = fatal {
            if code != -libc::EAGAIN {
                bail!("AV1 解码失败 (err {code})");
            }
        }
        Ok(out)
    }

    pub fn flush(&mut self) -> Vec<DecodedVideoFrame> {
        let mut out = Vec::new();
        let Some(ctx) = self.ctx else {
            return out;
        };
        let mut data = av1_ffi::Dav1dData::default();
        unsafe {
            let _ = av1_ffi::dav1d_send_data(Some(ctx), Some(NonNull::from(&mut data)));
        }
        self.drain_pictures(&mut out);
        // 再拉取一次,确保多线程帧缓冲全部吐出
        self.drain_pictures(&mut out);
        unsafe {
            av1_ffi::dav1d_data_unref(Some(NonNull::from(&mut data)));
        }
        out
    }

    fn drain_pictures(&mut self, out: &mut Vec<DecodedVideoFrame>) {
        let Some(ctx) = self.ctx else {
            return;
        };
        loop {
            let mut pic = av1_ffi::Dav1dPicture::default();
            let res = unsafe {
                av1_ffi::dav1d_get_picture(Some(ctx), Some(NonNull::from(&mut pic)))
            };
            if res.0 == 0 {
                if let Some(frame) = convert_av1_picture(&pic) {
                    out.push(frame);
                }
                unsafe {
                    av1_ffi::dav1d_picture_unref(Some(NonNull::from(&mut pic)));
                }
            } else if res.0 == -libc::EAGAIN {
                break;
            } else {
                warn!("AV1 取帧失败 (err {})", res.0);
                break;
            }
        }
    }
}

impl Drop for Av1Decoder {
    fn drop(&mut self) {
        if let Some(ctx) = self.ctx.take() {
            unsafe {
                av1_ffi::dav1d_close(Some(NonNull::from(&mut Some(ctx))));
            }
        }
    }
}

fn convert_av1_picture(pic: &av1_ffi::Dav1dPicture) -> Option<DecodedVideoFrame> {
    let width = pic.p.w.max(0) as usize;
    let height = pic.p.h.max(0) as usize;
    if width == 0 || height == 0 {
        return None;
    }
    let bit_depth = (pic.p.bpc as u8).clamp(8, 16);
    let layout: av1_ffi::Dav1dPixelLayout = pic.p.layout;
    let mono = layout == av1_ffi::DAV1D_PIXEL_LAYOUT_I400;
    let (ss_x, ss_y) = if layout == av1_ffi::DAV1D_PIXEL_LAYOUT_I420 {
        (2, 2)
    } else if layout == av1_ffi::DAV1D_PIXEL_LAYOUT_I422 {
        (2, 1)
    } else {
        (1, 1)
    };
    let y_stride = pic.stride[0].max(0) as usize;
    let uv_stride = pic.stride[1].max(0) as usize;
    let y_ptr = pic.data[0].map(|p| p.as_ptr() as *const u8);
    let u_ptr = pic.data[1].map(|p| p.as_ptr() as *const u8);
    let v_ptr = pic.data[2].map(|p| p.as_ptr() as *const u8);
    let read = |base: *const u8, stride: usize, x: usize, y: usize| -> u16 {
        if base.is_null() {
            return 1 << (bit_depth - 1);
        }
        unsafe {
            if bit_depth <= 8 {
                *base.add(y * stride + x) as u16
            } else {
                let p = base.add(y * stride + x * 2) as *const u16;
                u16::from_le(p.read_unaligned())
            }
        }
    };
    let Some(y_base) = y_ptr else {
        return None;
    };
    let neutral = 1u16 << (bit_depth - 1);
    let bgra = convert_yuv(
        width,
        height,
        ss_x,
        ss_y,
        bit_depth,
        mono,
        |x, y| read(y_base, y_stride, x, y),
        |x, y| {
            if mono {
                neutral
            } else {
                u_ptr
                    .map(|p| read(p, uv_stride, x, y))
                    .unwrap_or(neutral)
            }
        },
        |x, y| {
            if mono {
                neutral
            } else {
                v_ptr
                    .map(|p| read(p, uv_stride, x, y))
                    .unwrap_or(neutral)
            }
        },
    );
    Some(DecodedVideoFrame {
        width: width as u32,
        height: height as u32,
        bgra,
    })
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mp4_codec_hint_finds_av01_and_vp09() {
        fn trak(track_id: u32, handler: &[u8; 4], fourcc: &[u8; 4]) -> Vec<u8> {
            fn bx(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
                let mut v = Vec::new();
                v.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
                v.extend_from_slice(typ);
                v.extend_from_slice(payload);
                v
            }
            let mut tkhd = vec![0u8; 84];
            tkhd[0] = 0; // version 0
            tkhd[12..16].copy_from_slice(&track_id.to_be_bytes());
            let mut hdlr = vec![0u8; 24];
            hdlr[8..12].copy_from_slice(handler);
            let mut stsd = vec![0u8; 16];
            stsd[4..8].copy_from_slice(&1u32.to_be_bytes());
            stsd[8..12].copy_from_slice(&16u32.to_be_bytes());
            stsd[12..16].copy_from_slice(fourcc);
            let minf = bx(b"minf", &bx(b"stbl", &bx(b"stsd", &stsd)));
            let mdia = bx(b"mdia", &[bx(b"hdlr", &hdlr), minf].concat());
            bx(b"trak", &[bx(b"tkhd", &tkhd), mdia].concat())
        }
        let moov = [
            trak(1, b"soun", b"mp4a"),
            trak(2, b"vide", b"av01"),
        ]
        .concat();
        let moov_box = {
            let mut v = Vec::new();
            v.extend_from_slice(&((8 + moov.len()) as u32).to_be_bytes());
            v.extend_from_slice(b"moov");
            v.extend_from_slice(&moov);
            v
        };
        let cursor = std::io::Cursor::new(moov_box);
        assert_eq!(mp4_video_codec_hint(cursor), Some((2, VideoCodec::Av1)));
    }

    #[test]
    fn decodes_vp9_encoded_frames_to_bgra() {
        use rusty_vp9::{Vp9Encoder, Vp9EncoderConfig};
        let (w, h) = (64u32, 32u32);
        let y = vec![110u8; (w * h) as usize];
        let u = vec![128u8; ((w / 2) * (h / 2)) as usize];
        let v = vec![128u8; ((w / 2) * (h / 2)) as usize];
        let mut encoder = Vp9Encoder::default();
        encoder
            .configure(&Vp9EncoderConfig {
                crf: Some(40),
                lag: Some(0),
                speed: Some(6),
                keyframe_interval: Some(10),
                ..Default::default()
            })
            .unwrap();
        for _ in 0..3 {
            encoder
                .push_frame(
                    [y.as_slice(), u.as_slice(), v.as_slice()],
                    [w as usize, (w / 2) as usize, (w / 2) as usize],
                    w,
                    h,
                )
                .unwrap();
        }
        encoder.flush();
        let mut decoder = Vp9Decoder::new(&[]).unwrap();
        let mut frames = Vec::new();
        loop {
            match encoder.next_packet() {
                Ok(packet) => frames.extend(decoder.decode(&packet.data).unwrap()),
                Err(rusty_vp9::Error::Eof) => break,
                Err(rusty_vp9::Error::Again) => break,
                Err(e) => panic!("VP9 编码失败: {e}"),
            }
        }
        frames.extend(decoder.flush());
        assert!(!frames.is_empty(), "VP9 解码应输出帧");
        let frame = &frames[0];
        assert_eq!((frame.width, frame.height), (w, h));
        assert_eq!(frame.bgra.len(), (w * h * 4) as usize);
        let px = &frame.bgra[0..4];
        assert_eq!(px[3], 255);
        assert!(px[0] > 60 && px[1] > 60 && px[2] > 60, "期望非黑画面: {px:?}");
    }
}
