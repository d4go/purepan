//! 基于 FFmpeg(libavcodec + libswscale)的视频解码。
//!
//! 复用本项目已有的解封装/音频/字幕管线，仅把压缩视频包交给 FFmpeg 解码：
//! macOS 走 VideoToolbox 硬解、Linux 走 VAAPI(可用时)硬解，失败自动回退 FFmpeg 软件解码；
//! 输出帧由 libswscale 按目标显示尺寸缩放并转成 BGRA。

use std::ffi::{c_char, c_int, CStr};
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};

use anyhow::{bail, Result};
use ffmpeg_sys_fframes as ffi;
use tracing::{debug, info};

use super::convert::{self, SharedTarget};
use super::h264::DecodedVideoFrame;
use super::video::VideoCodec;

const AVERROR_EOF: c_int = -541_478_725;
const AV_NOPTS_VALUE: i64 = i64::MIN;
const SW_PIX_FMT_NONE: ffi::AVPixelFormat = ffi::AVPixelFormat::AV_PIX_FMT_NONE;

#[cfg(target_os = "macos")]
const HW_DEVICE_TYPE: ffi::AVHWDeviceType = ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX;
#[cfg(target_os = "macos")]
const HW_PIX_FMT: ffi::AVPixelFormat = ffi::AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX;
#[cfg(target_os = "linux")]
const HW_DEVICE_TYPE: ffi::AVHWDeviceType = ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI;
#[cfg(target_os = "linux")]
const HW_PIX_FMT: ffi::AVPixelFormat = ffi::AVPixelFormat::AV_PIX_FMT_VAAPI;

fn eagain() -> c_int {
    -libc::EAGAIN
}

fn error_text(code: c_int) -> String {
    let mut buffer = [0 as c_char; 128];
    unsafe {
        ffi::av_strerror(code, buffer.as_mut_ptr(), buffer.len());
    }
    unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

fn codec_id(codec: VideoCodec) -> ffi::AVCodecID {
    match codec {
        VideoCodec::H264 => ffi::AVCodecID::AV_CODEC_ID_H264,
        VideoCodec::Hevc => ffi::AVCodecID::AV_CODEC_ID_HEVC,
        VideoCodec::Vp9 => ffi::AVCodecID::AV_CODEC_ID_VP9,
        VideoCodec::Av1 => ffi::AVCodecID::AV_CODEC_ID_AV1,
    }
}

fn pix_fmt_from_i32(value: c_int) -> ffi::AVPixelFormat {
    unsafe { std::mem::transmute::<c_int, ffi::AVPixelFormat>(value) }
}

/// FFmpeg 默认把内部告警直接写到 stderr;接入 tracing 统一日志前先只保留致命级别,
/// 避免 seek 后少量参考帧缺失等噪声刷屏。
fn quiet_ffmpeg_logs() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        ffi::av_log_set_level(ffi::AV_LOG_FATAL);
    });
}

struct FormatState {
    allow_hw: bool,
    target_hw: ffi::AVPixelFormat,
    chosen: AtomicI32,
}

unsafe extern "C" fn get_format_cb(
    ctx: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    let state = unsafe { &*((*ctx).opaque as *const FormatState) };
    let mut index = 0usize;
    let mut first = SW_PIX_FMT_NONE;
    loop {
        let fmt = unsafe { *formats.add(index) };
        if fmt == SW_PIX_FMT_NONE {
            break;
        }
        if index == 0 {
            first = fmt;
        }
        if state.allow_hw && fmt == state.target_hw {
            state.chosen.store(fmt as i32, Ordering::Relaxed);
            return fmt;
        }
        index += 1;
    }
    state.chosen.store(first as i32, Ordering::Relaxed);
    first
}

pub struct FfmpegDecoder {
    ctx: *mut ffi::AVCodecContext,
    codec: VideoCodec,
    device_ref: *mut ffi::AVBufferRef,
    packet: *mut ffi::AVPacket,
    frame: *mut ffi::AVFrame,
    sw_frame: *mut ffi::AVFrame,
    format_state: Box<FormatState>,
    sws: *mut ffi::SwsContext,
    sws_key: Option<(usize, usize, c_int, usize, usize)>,
    target: SharedTarget,
    hw_logged: bool,
}

impl FfmpegDecoder {
    pub fn new(
        codec: VideoCodec,
        extra_data: &[u8],
        width: u32,
        height: u32,
        target: SharedTarget,
    ) -> Result<Self> {
        quiet_ffmpeg_logs();
        let allow_hw = std::env::var_os("PUREPAN_DISABLE_HW").is_none();
        match Self::create(codec, extra_data, width, height, target.clone(), allow_hw) {
            Ok(decoder) => Ok(decoder),
            Err(err) if allow_hw => {
                debug!("FFmpeg 硬解初始化失败,回退软件路径({codec:?}): {err:#}");
                Self::create(codec, extra_data, width, height, target, false)
            }
            Err(err) => Err(err),
        }
    }

    fn create(
        codec: VideoCodec,
        extra_data: &[u8],
        width: u32,
        height: u32,
        target: SharedTarget,
        allow_hw: bool,
    ) -> Result<Self> {
        let mut decoder = Self {
            ctx: ptr::null_mut(),
            codec,
            device_ref: ptr::null_mut(),
            packet: ptr::null_mut(),
            frame: ptr::null_mut(),
            sw_frame: ptr::null_mut(),
            format_state: Box::new(FormatState {
                allow_hw,
                target_hw: HW_PIX_FMT,
                chosen: AtomicI32::new(SW_PIX_FMT_NONE as i32),
            }),
            sws: ptr::null_mut(),
            sws_key: None,
            target,
            hw_logged: false,
        };
        unsafe {
            let codec_ptr = ffi::avcodec_find_decoder(codec_id(codec));
            if codec_ptr.is_null() {
                bail!("FFmpeg 未内置该视频编码的解码器");
            }
            decoder.ctx = ffi::avcodec_alloc_context3(codec_ptr);
            if decoder.ctx.is_null() {
                bail!("FFmpeg 分配解码上下文失败");
            }
            decoder.packet = ffi::av_packet_alloc();
            decoder.frame = ffi::av_frame_alloc();
            decoder.sw_frame = ffi::av_frame_alloc();
            if decoder.packet.is_null() || decoder.frame.is_null() || decoder.sw_frame.is_null() {
                bail!("FFmpeg 分配帧/包结构失败");
            }
            if !extra_data.is_empty() {
                let len = extra_data.len();
                let size = len + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize;
                let buffer = ffi::av_mallocz(size) as *mut u8;
                if buffer.is_null() {
                    bail!("FFmpeg 分配 extradata 失败");
                }
                ptr::copy_nonoverlapping(extra_data.as_ptr(), buffer, len);
                (*decoder.ctx).extradata = buffer;
                (*decoder.ctx).extradata_size = len as c_int;
            }
            if width > 0 && height > 0 {
                (*decoder.ctx).width = width as c_int;
                (*decoder.ctx).height = height as c_int;
            }
            (*decoder.ctx).pkt_timebase = ffi::AVRational {
                num: 1,
                den: 1_000_000,
            };
            if allow_hw {
                let mut device: *mut ffi::AVBufferRef = ptr::null_mut();
                let ret = ffi::av_hwdevice_ctx_create(
                    &mut device,
                    HW_DEVICE_TYPE,
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                );
                if ret >= 0 && !device.is_null() {
                    decoder.device_ref = device;
                    (*decoder.ctx).hw_device_ctx = ffi::av_buffer_ref(device);
                    (*decoder.ctx).get_format = Some(get_format_cb);
                    (*decoder.ctx).opaque =
                        &mut *decoder.format_state as *mut FormatState as *mut std::ffi::c_void;
                } else {
                    debug!("FFmpeg 创建硬件设备失败: {}", error_text(ret));
                }
            }
            let ret = ffi::avcodec_open2(decoder.ctx, codec_ptr, ptr::null_mut());
            if ret < 0 {
                bail!("FFmpeg 打开解码器失败: {}", error_text(ret));
            }
            info!(
                "FFmpeg 视频解码器已就绪: {codec:?} ({})",
                if decoder.device_ref.is_null() {
                    "软件解码"
                } else {
                    "请求硬件加速"
                }
            );
        }
        Ok(decoder)
    }

    pub fn decode(&mut self, sample: &[u8], pts: f64) -> Result<Vec<DecodedVideoFrame>> {
        if sample.is_empty() || self.ctx.is_null() {
            return Ok(Vec::new());
        }
        let Ok(size) = c_int::try_from(sample.len()) else {
            return Ok(Vec::new());
        };
        let pts_us = (pts * 1_000_000.0).round() as i64;
        let mut out = Vec::new();
        unsafe {
            ffi::av_packet_unref(self.packet);
            let ret = ffi::av_new_packet(self.packet, size);
            if ret < 0 {
                debug!("FFmpeg 分配视频包失败: {}", error_text(ret));
                return Ok(out);
            }
            ptr::copy_nonoverlapping(sample.as_ptr(), (*self.packet).data, sample.len());
            (*self.packet).pts = pts_us;
            (*self.packet).dts = AV_NOPTS_VALUE;
            let mut send_result = eagain();
            for attempt in 0..16 {
                send_result = ffi::avcodec_send_packet(self.ctx, self.packet);
                if send_result != eagain() {
                    break;
                }
                if attempt == 15 {
                    break;
                }
                self.drain_frames(&mut out);
            }
            ffi::av_packet_unref(self.packet);
            if send_result == eagain() {
                debug!("FFmpeg 解码器持续繁忙,丢弃视频包");
                return Ok(out);
            }
            if send_result < 0 {
                debug!("FFmpeg 视频包解码失败(已跳过): {}", error_text(send_result));
                return Ok(out);
            }
            self.drain_frames(&mut out);
        }
        Ok(out)
    }

    pub fn flush(&mut self) -> Vec<DecodedVideoFrame> {
        let mut out = Vec::new();
        if self.ctx.is_null() {
            return out;
        }
        unsafe {
            let mut ret = eagain();
            for attempt in 0..16 {
                ret = ffi::avcodec_send_packet(self.ctx, ptr::null());
                if ret != eagain() {
                    break;
                }
                if attempt == 15 {
                    break;
                }
                self.drain_frames(&mut out);
            }
            if ret < 0 && ret != AVERROR_EOF {
                debug!("FFmpeg 冲刷解码器失败: {}", error_text(ret));
            }
        }
        self.drain_frames(&mut out);
        out
    }

    fn drain_frames(&mut self, out: &mut Vec<DecodedVideoFrame>) {
        loop {
            let ret = unsafe { ffi::avcodec_receive_frame(self.ctx, self.frame) };
            if ret == 0 {
                let converted = self.convert_frame();
                unsafe {
                    ffi::av_frame_unref(self.sw_frame);
                    ffi::av_frame_unref(self.frame);
                }
                if let Some(frame) = converted {
                    out.push(frame);
                }
            } else if ret == eagain() || ret == AVERROR_EOF {
                break;
            } else {
                debug!("FFmpeg 取帧失败(已跳过): {}", error_text(ret));
                unsafe { ffi::av_frame_unref(self.frame) };
                break;
            }
        }
    }

    fn convert_frame(&mut self) -> Option<DecodedVideoFrame> {
        unsafe {
            let frame = self.frame;
            if frame.is_null() {
                return None;
            }
            let mut src_frame = frame;
            let frame_fmt = (*frame).format;
            if frame_fmt == HW_PIX_FMT as c_int {
                ffi::av_frame_unref(self.sw_frame);
                let ret = ffi::av_hwframe_transfer_data(self.sw_frame, frame, 0);
                if ret < 0 {
                    debug!("FFmpeg 硬件帧回拷失败: {}", error_text(ret));
                    return None;
                }
                src_frame = self.sw_frame;
                if !self.hw_logged {
                    self.hw_logged = true;
                    info!(
                        "FFmpeg 硬件解码已生效: {:?} (回拷像素格式 {})",
                        self.codec,
                        (*self.sw_frame).format
                    );
                }
            } else if !self.hw_logged {
                self.hw_logged = true;
                info!("FFmpeg 使用软件解码: {:?} (像素格式 {frame_fmt})", self.codec);
            }
            let src_fmt = (*src_frame).format;
            let src_w = (*src_frame).width.max(0) as usize;
            let src_h = (*src_frame).height.max(0) as usize;
            if src_w == 0 || src_h == 0 {
                return None;
            }
            let pts = {
                let mut ts = (*frame).best_effort_timestamp;
                if ts == AV_NOPTS_VALUE {
                    ts = (*frame).pts;
                }
                if ts == AV_NOPTS_VALUE {
                    None
                } else {
                    Some(ts as f64 / 1_000_000.0)
                }
            };
            let target = convert::target_of(&self.target);
            let (out_w, out_h) = convert::fit_output(src_w, src_h, target);
            if out_w == 0 || out_h == 0 {
                return None;
            }
            let key = (src_w, src_h, src_fmt, out_w, out_h);
            if self.sws.is_null() || self.sws_key != Some(key) {
                if !self.sws.is_null() {
                    ffi::sws_freeContext(self.sws);
                    self.sws = ptr::null_mut();
                }
                let sws = ffi::sws_getContext(
                    src_w as c_int,
                    src_h as c_int,
                    pix_fmt_from_i32(src_fmt),
                    out_w as c_int,
                    out_h as c_int,
                    ffi::AVPixelFormat::AV_PIX_FMT_BGRA,
                    ffi::SwsFlags::SWS_BICUBIC as c_int,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                );
                if sws.is_null() {
                    debug!("FFmpeg sws_getContext 失败: {src_w}x{src_h} fmt={src_fmt}");
                    return None;
                }
                self.sws = sws;
                self.sws_key = Some(key);
            }
            let colorspace = match (*frame).colorspace {
                ffi::AVColorSpace::AVCOL_SPC_BT709 => ffi::SWS_CS_ITU709,
                ffi::AVColorSpace::AVCOL_SPC_BT2020_NCL
                | ffi::AVColorSpace::AVCOL_SPC_BT2020_CL => ffi::SWS_CS_BT2020,
                ffi::AVColorSpace::AVCOL_SPC_SMPTE170M
                | ffi::AVColorSpace::AVCOL_SPC_BT470BG => ffi::SWS_CS_ITU601,
                _ => {
                    if src_h >= 720 {
                        ffi::SWS_CS_ITU709
                    } else {
                        ffi::SWS_CS_ITU601
                    }
                }
            };
            let src_range = if (*frame).color_range == ffi::AVColorRange::AVCOL_RANGE_JPEG {
                1
            } else {
                0
            };
            let coeffs = ffi::sws_getCoefficients(colorspace);
            let _ = ffi::sws_setColorspaceDetails(
                self.sws,
                coeffs,
                src_range,
                coeffs,
                1,
                0,
                1 << 16,
                1 << 16,
            );
            let mut bgra = vec![0u8; out_w * out_h * 4];
            let mut dst_ptrs: [*mut u8; 4] = [
                bgra.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ];
            let dst_stride: [c_int; 4] = [(out_w * 4) as c_int, 0, 0, 0];
            let scaled = ffi::sws_scale(
                self.sws,
                (*src_frame).data.as_ptr() as *const *const u8,
                (*src_frame).linesize.as_ptr(),
                0,
                src_h as c_int,
                dst_ptrs.as_mut_ptr(),
                dst_stride.as_ptr(),
            );
            if scaled <= 0 {
                debug!("FFmpeg sws_scale 失败: {scaled}");
                return None;
            }
            Some(DecodedVideoFrame {
                width: out_w as u32,
                height: out_h as u32,
                source_width: src_w as u32,
                source_height: src_h as u32,
                pts,
                bgra,
            })
        }
    }
}

impl Drop for FfmpegDecoder {
    fn drop(&mut self) {
        unsafe {
            if !self.sws.is_null() {
                ffi::sws_freeContext(self.sws);
                self.sws = ptr::null_mut();
            }
            if !self.packet.is_null() {
                ffi::av_packet_free(&mut self.packet);
            }
            if !self.frame.is_null() {
                ffi::av_frame_free(&mut self.frame);
            }
            if !self.sw_frame.is_null() {
                ffi::av_frame_free(&mut self.sw_frame);
            }
            if !self.ctx.is_null() {
                ffi::avcodec_free_context(&mut self.ctx);
            }
            if !self.device_ref.is_null() {
                ffi::av_buffer_unref(&mut self.device_ref);
            }
        }
    }
}
