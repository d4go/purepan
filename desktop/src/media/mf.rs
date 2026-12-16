//! Windows Media Foundation 硬件解码(H.264 / HEVC / VP9 / AV1)。
//!
//! 优先枚举硬件 MFT,并给 D3D11 感知的解码器挂上 GPU 设备管理器(启用 DXVA);
//! 输出 NV12/P010 经 copy-back 后在 CPU 侧缩放转换为 BGRA。

use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use tracing::{debug, info};
use windows::core::{GUID, Interface};
use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};

use super::convert::{self, SharedTarget};
use super::h264::{
    parse_avc_config, split_sample_nals as split_h264_nals, DecodedVideoFrame,
};
use super::video::{parse_hevc_config, split_sample_nals as split_hevc_nals, VideoCodec};

const STREAM_ID: u32 = 0;

struct Gpu {
    manager: IMFDXGIDeviceManager,
    _device: ID3D11Device,
}

// D3D11 设备已开启 multithread 保护,DXGI 设备管理器本身线程安全。
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

fn gpu() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(|| match create_gpu() {
        Ok(gpu) => Some(gpu),
        Err(e) => {
            debug!("创建 D3D11 视频设备失败: {e}");
            None
        }
    })
    .as_ref()
}

fn create_gpu() -> windows::core::Result<Gpu> {
    let mut device = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
    }
    let device: ID3D11Device =
        device.ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
    unsafe {
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let mut token = 0u32;
        let mut manager = None;
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager =
            manager.ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
        manager.ResetDevice(&device, token)?;
        Ok(Gpu {
            manager,
            _device: device,
        })
    }
}

fn ensure_runtime() -> Result<()> {
    static STARTED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    let result = STARTED.get_or_init(|| unsafe {
        // 播放线程是我们自己的线程;COM 单元保持到线程结束,不再反初始化
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)
            .map_err(|e| e.to_string())
    });
    match result {
        Ok(()) => Ok(()),
        Err(e) => bail!("Media Foundation 启动失败: {e}"),
    }
}

struct Activations {
    pointer: *mut Option<IMFActivate>,
    count: u32,
}

impl Activations {
    fn enumerate(flags: MFT_ENUM_FLAG, subtype: GUID) -> Result<Self> {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        let mut result = Self {
            pointer: ptr::null_mut(),
            count: 0,
        };
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_DECODER,
                flags,
                Some(&input),
                None,
                &mut result.pointer,
                &mut result.count,
            )?;
        }
        Ok(result)
    }

    fn entries(&self) -> &[Option<IMFActivate>] {
        if self.count == 0 || self.pointer.is_null() {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.pointer, self.count as usize) }
        }
    }
}

impl Drop for Activations {
    fn drop(&mut self) {
        if !self.pointer.is_null() {
            unsafe {
                ptr::drop_in_place(ptr::slice_from_raw_parts_mut(
                    self.pointer,
                    self.count as usize,
                ));
                CoTaskMemFree(Some(self.pointer.cast()));
            }
        }
    }
}

fn friendly_name(activation: &IMFActivate) -> String {
    unsafe {
        let Ok(len) = activation.GetStringLength(&MFT_FRIENDLY_NAME_Attribute) else {
            return "unknown".to_string();
        };
        let mut buffer = vec![0u16; len as usize + 1];
        match activation.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buffer, None) {
            Ok(()) => String::from_utf16_lossy(&buffer[..len as usize]),
            Err(_) => "unknown".to_string(),
        }
    }
}

fn input_subtype(codec: VideoCodec) -> Option<GUID> {
    match codec {
        VideoCodec::H264 => Some(MFVideoFormat_H264),
        VideoCodec::Hevc => Some(MFVideoFormat_HEVC),
        VideoCodec::Vp9 => Some(MFVideoFormat_VP90),
        VideoCodec::Av1 => Some(MFVideoFormat_AV1),
    }
}

#[derive(Clone, Copy)]
struct OutFormat {
    coded_width: u32,
    coded_height: u32,
    visible_width: u32,
    visible_height: u32,
    stride: usize,
    p010: bool,
}

struct State {
    transform: IMFTransform,
    activation: IMFActivate,
    events: Option<IMFMediaEventGenerator>,
    input_requests: usize,
    drained: bool,
    out: OutFormat,
    gpu: bool,
    stream_width: u32,
    stream_height: u32,
}

pub struct MfDecoder {
    codec: VideoCodec,
    target: SharedTarget,
    state: Option<State>,
    /// H.264/HEVC 的 Annex B 参数集前缀与 NAL 长度前缀宽度
    header: Vec<u8>,
    length_size: usize,
    scratch: Vec<u8>,
    ten_bit_hint: bool,
}

impl MfDecoder {
    pub fn new(
        codec: VideoCodec,
        extra_data: &[u8],
        width: u32,
        height: u32,
        target: SharedTarget,
    ) -> Result<Self> {
        let subtype = input_subtype(codec).ok_or_else(|| anyhow::anyhow!("不支持的视频编码"))?;
        ensure_runtime()?;
        let (header, length_size, ten_bit_hint) = match codec {
            VideoCodec::H264 => {
                let cfg = parse_avc_config(extra_data)?;
                let mut header = Vec::new();
                for sps in &cfg.sps {
                    header.extend_from_slice(&[0, 0, 0, 1]);
                    header.extend_from_slice(sps);
                }
                for pps in &cfg.pps {
                    header.extend_from_slice(&[0, 0, 0, 1]);
                    header.extend_from_slice(pps);
                }
                (header, cfg.length_size, false)
            }
            VideoCodec::Hevc => {
                let cfg = parse_hevc_config(extra_data)?;
                if cfg.parameter_sets.is_empty() {
                    bail!("HEVC 缺少参数集");
                }
                let mut header = Vec::new();
                for nal in &cfg.parameter_sets {
                    header.extend_from_slice(&[0, 0, 0, 1]);
                    header.extend_from_slice(nal);
                }
                let ten_bit = extra_data.len() > 1 && (extra_data[1] & 0x1f) == 2;
                (header, cfg.length_size, ten_bit)
            }
            _ => (Vec::new(), 4, false),
        };
        let mut last_error = String::from("未找到可用的解码器 MFT");
        // 1) 硬件 MFT 优先;2) 全部解码器 MFT(含可挂 D3D 管理器的系统解码器)
        for flags in [
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
        ] {
            let candidates = match Activations::enumerate(flags, subtype) {
                Ok(candidates) => candidates,
                Err(e) => {
                    last_error = format!("枚举解码器失败: {e}");
                    continue;
                }
            };
            for activation in candidates.entries().iter().flatten() {
                let name = friendly_name(activation);
                let mut attempts = Vec::new();
                if gpu().is_some() {
                    attempts.push(true);
                }
                attempts.push(false);
                for with_gpu in attempts {
                    match create_state(
                        activation,
                        subtype,
                        width,
                        height,
                        ten_bit_hint,
                        with_gpu,
                    ) {
                        Ok(state) => {
                            info!(
                                "已启用 Media Foundation 解码: {codec:?} ({name}, {})",
                                if state.gpu { "GPU/DXVA" } else { "系统解码器" }
                            );
                            return Ok(Self {
                                codec,
                                target,
                                state: Some(state),
                                header,
                                length_size,
                                scratch: Vec::new(),
                                ten_bit_hint,
                            });
                        }
                        Err(e) => {
                            last_error = format!("{name}: {e:#}");
                            unsafe {
                                let _ = activation.ShutdownObject();
                            }
                        }
                    }
                }
            }
        }
        bail!("{last_error}")
    }

    pub fn decode(&mut self, sample: &[u8], pts: f64) -> Result<Vec<DecodedVideoFrame>> {
        if sample.is_empty() || self.state.is_none() {
            return Ok(Vec::new());
        }
        let payload: &[u8] = match self.codec {
            VideoCodec::H264 | VideoCodec::Hevc => {
                let nals = if self.codec == VideoCodec::H264 {
                    split_h264_nals(sample, self.length_size)
                } else {
                    split_hevc_nals(sample, self.length_size)
                };
                if nals.is_empty() {
                    return Ok(Vec::new());
                }
                self.scratch.clear();
                self.scratch.reserve(self.header.len() + sample.len() + nals.len() * 4);
                self.scratch.extend_from_slice(&self.header);
                for nal in &nals {
                    self.scratch.extend_from_slice(&[0, 0, 0, 1]);
                    self.scratch.extend_from_slice(nal);
                }
                &self.scratch
            }
            _ => sample,
        };
        let mf_pts = (pts.max(0.0) * 10_000_000.0) as i64;
        let imf_sample = make_sample(payload, mf_pts)?;
        let mut frames = Vec::new();
        let is_async = self.state.as_ref().is_some_and(|s| s.events.is_some());
        if is_async {
            self.wait_events(&mut frames, false)?;
            let transform = self.state.as_ref().unwrap().transform.clone();
            unsafe { transform.ProcessInput(STREAM_ID, &imf_sample, 0)? };
            if let Some(state) = self.state.as_mut() {
                state.input_requests = state.input_requests.saturating_sub(1);
            }
            self.poll_events(&mut frames)?;
        } else {
            let transform = self.state.as_ref().unwrap().transform.clone();
            match unsafe { transform.ProcessInput(STREAM_ID, &imf_sample, 0) } {
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    self.read_available(&mut frames)?;
                    let transform = self.state.as_ref().unwrap().transform.clone();
                    unsafe { transform.ProcessInput(STREAM_ID, &imf_sample, 0)? };
                }
                result => result?,
            }
            self.read_available(&mut frames)?;
        }
        Ok(frames)
    }

    pub fn flush(&mut self) -> Vec<DecodedVideoFrame> {
        let mut frames = Vec::new();
        let Some(state) = self.state.as_ref() else {
            return frames;
        };
        let is_async = state.events.is_some();
        let transform = state.transform.clone();
        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        if is_async {
            let _ = self.wait_events(&mut frames, true);
        } else {
            let _ = self.read_available(&mut frames);
        }
        frames
    }

    fn wait_events(&mut self, frames: &mut Vec<DecodedVideoFrame>, draining: bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            self.poll_events(frames)?;
            let ready = match self.state.as_ref() {
                Some(state) => {
                    (draining && state.drained) || (!draining && state.input_requests > 0)
                }
                None => true,
            };
            if ready {
                return Ok(());
            }
            if Instant::now() >= deadline {
                if draining {
                    return Ok(());
                }
                bail!("Media Foundation 解码器等待输入事件超时");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn poll_events(&mut self, frames: &mut Vec<DecodedVideoFrame>) -> Result<()> {
        loop {
            let event = {
                let Some(state) = self.state.as_ref() else {
                    return Ok(());
                };
                let Some(events) = &state.events else {
                    return Ok(());
                };
                match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                    Ok(event) => event,
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                    Err(e) => return Err(e.into()),
                }
            };
            unsafe {
                event.GetStatus()?.ok()?;
            }
            let kind = unsafe { event.GetType()? } as i32;
            if kind == METransformNeedInput.0 {
                if let Some(state) = self.state.as_mut() {
                    state.input_requests += 1;
                }
            } else if kind == METransformHaveOutput.0 {
                if let Some(frame) = self.read_output()? {
                    frames.push(frame);
                }
            } else if kind == METransformDrainComplete.0 {
                if let Some(state) = self.state.as_mut() {
                    state.drained = true;
                }
            }
        }
    }

    fn read_available(&mut self, frames: &mut Vec<DecodedVideoFrame>) -> Result<()> {
        while let Some(frame) = self.read_output()? {
            frames.push(frame);
        }
        Ok(())
    }

    fn read_output(&mut self) -> Result<Option<DecodedVideoFrame>> {
        let transform = self.state.as_ref().unwrap().transform.clone();
        for _ in 0..64 {
            let info = unsafe { transform.GetOutputStreamInfo(STREAM_ID)? };
            let provides_samples = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                    | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
                != 0;
            let sample = if provides_samples {
                None
            } else {
                let size = if info.cbSize > 0 {
                    info.cbSize
                } else {
                    let (cw, ch) = {
                        let out = self.state.as_ref().unwrap().out;
                        (out.coded_width, out.coded_height)
                    };
                    cw.saturating_mul(ch).saturating_mul(3).max(1 << 20)
                };
                let sample = unsafe { MFCreateSample()? };
                let buffer = unsafe {
                    MFCreateAlignedMemoryBuffer(size, info.cbAlignment.saturating_sub(1))?
                };
                unsafe { sample.AddBuffer(&buffer)? };
                Some(sample)
            };
            let mut output = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: STREAM_ID,
                pSample: ManuallyDrop::new(sample),
                ..Default::default()
            };
            let mut status = 0u32;
            let result = unsafe {
                transform.ProcessOutput(0, std::slice::from_mut(&mut output), &mut status)
            };
            let produced = unsafe { ManuallyDrop::take(&mut output.pSample) };
            drop(unsafe { ManuallyDrop::take(&mut output.pEvents) });
            match result {
                Ok(()) => {
                    if output.dwStatus & MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32
                        == MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32
                    {
                        return Ok(None);
                    }
                    return match produced {
                        Some(sample) => self.sample_to_frame(&sample),
                        None => Ok(None),
                    };
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e)
                    if e.code() == MF_E_TRANSFORM_STREAM_CHANGE
                        || e.code() == MF_E_TRANSFORM_TYPE_NOT_SET =>
                {
                    let out = {
                        let state = self.state.as_ref().unwrap();
                        negotiate_output(
                            &transform,
                            state.stream_width,
                            state.stream_height,
                            self.ten_bit_hint,
                        )?
                    };
                    if let Some(state) = self.state.as_mut() {
                        state.out = out;
                    }
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
        }
        bail!("Media Foundation 输出格式反复变化")
    }

    fn sample_to_frame(&self, sample: &IMFSample) -> Result<Option<DecodedVideoFrame>> {
        let state = self.state.as_ref().unwrap();
        let out = state.out;
        let target = convert::target_of(&self.target);
        let pts = unsafe { sample.GetSampleTime() }
            .ok()
            .map(|time| time as f64 / 10_000_000.0);
        let chunk = unsafe { sample.ConvertToContiguousBuffer()? };
        let convert_from_raw = |base: *const u8, pitch: usize| -> Option<DecodedVideoFrame> {
            if base.is_null() || pitch == 0 || out.visible_width < 2 || out.visible_height < 2 {
                return None;
            }
            let coded_h = out.coded_height as usize;
            let y_len = pitch.checked_mul(coded_h)?;
            let uv_len = pitch.checked_mul(coded_h / 2)?;
            let converted = unsafe {
                let y = std::slice::from_raw_parts(base, y_len);
                let uv = std::slice::from_raw_parts(base.add(y_len), uv_len);
                if out.p010 {
                    convert::p010_u16_le(
                        y,
                        pitch,
                        uv,
                        pitch,
                        out.visible_width as usize,
                        out.visible_height as usize,
                        target,
                    )
                } else {
                    convert::nv12_u8(
                        y,
                        pitch,
                        uv,
                        pitch,
                        out.visible_width as usize,
                        out.visible_height as usize,
                        target,
                    )
                }
            }?;
            Some(DecodedVideoFrame {
                width: converted.width,
                height: converted.height,
                source_width: out.visible_width,
                source_height: out.visible_height,
                pts,
                bgra: converted.bgra,
            })
        };
        if let Ok(buffer2d) = chunk.cast::<IMF2DBuffer>() {
            let mut pointer = ptr::null_mut();
            let mut pitch = 0i32;
            unsafe { buffer2d.Lock2D(&mut pointer, &mut pitch)? };
            let result = if pitch > 0 {
                convert_from_raw(pointer as *const u8, pitch as usize)
            } else {
                None
            };
            unsafe {
                let _ = buffer2d.Unlock2D();
            }
            return Ok(result);
        }
        let mut pointer = ptr::null_mut();
        let mut length = 0u32;
        unsafe { chunk.Lock(&mut pointer, None, Some(&mut length))? };
        let bytes_per_sample = if out.p010 { 2usize } else { 1usize };
        let minimum_pitch = out.coded_width as usize * bytes_per_sample;
        let pitch = if out.stride >= minimum_pitch {
            out.stride
        } else {
            minimum_pitch
        };
        let result = convert_from_raw(pointer as *const u8, pitch);
        unsafe {
            let _ = chunk.Unlock();
        }
        Ok(result)
    }
}

impl Drop for MfDecoder {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            unsafe {
                let _ = state
                    .transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
                let _ = state.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                let _ = state.activation.ShutdownObject();
            }
        }
    }
}

fn try_attach_gpu(transform: &IMFTransform, manager: &IMFDXGIDeviceManager) -> bool {
    unsafe {
        let aware = transform
            .GetAttributes()
            .ok()
            .and_then(|attrs| attrs.GetUINT32(&MF_SA_D3D11_AWARE).ok())
            .unwrap_or(0)
            != 0;
        aware
            && transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .is_ok()
    }
}

fn create_state(
    activation: &IMFActivate,
    subtype: GUID,
    width: u32,
    height: u32,
    ten_bit: bool,
    with_gpu: bool,
) -> Result<State> {
    unsafe {
        let transform: IMFTransform = activation.ActivateObject()?;
        let events = if let Ok(attrs) = transform.GetAttributes() {
            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                Some(transform.cast::<IMFMediaEventGenerator>()?)
            } else {
                None
            }
        } else {
            None
        };
        let used_gpu = with_gpu
            && gpu().is_some_and(|g| try_attach_gpu(&transform, &g.manager));
        let media_type = MFCreateMediaType()?;
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        if width > 0 && height > 0 {
            media_type.SetUINT64(
                &MF_MT_FRAME_SIZE,
                ((width as u64) << 32) | height as u64,
            )?;
        }
        transform.SetInputType(STREAM_ID, &media_type, 0)?;
        let out = negotiate_output(&transform, width, height, ten_bit)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(State {
            transform,
            activation: activation.clone(),
            events,
            input_requests: 0,
            drained: false,
            out,
            gpu: used_gpu,
            stream_width: width,
            stream_height: height,
        })
    }
}

fn negotiate_output(
    transform: &IMFTransform,
    stream_width: u32,
    stream_height: u32,
    ten_bit: bool,
) -> Result<OutFormat> {
    unsafe {
        let mut candidates: Vec<(GUID, IMFMediaType)> = Vec::new();
        for index in 0..256 {
            let Ok(media_type) = transform.GetOutputAvailableType(STREAM_ID, index) else {
                break;
            };
            let Ok(subtype) = media_type.GetGUID(&MF_MT_SUBTYPE) else {
                continue;
            };
            if subtype == MFVideoFormat_NV12 || subtype == MFVideoFormat_P010 {
                candidates.push((subtype, media_type));
            }
        }
        let preferred = if ten_bit {
            MFVideoFormat_P010
        } else {
            MFVideoFormat_NV12
        };
        let fallback = if ten_bit {
            MFVideoFormat_NV12
        } else {
            MFVideoFormat_P010
        };
        for wanted in [preferred, fallback] {
            let Some((subtype, media_type)) =
                candidates.iter().find(|(sub, _)| *sub == wanted)
            else {
                continue;
            };
            if transform.SetOutputType(STREAM_ID, media_type, 0).is_err() {
                continue;
            }
            let (coded_width, coded_height) = match media_type.GetUINT64(&MF_MT_FRAME_SIZE) {
                Ok(size) => ((size >> 32) as u32, size as u32),
                Err(_) => (stream_width, stream_height),
            };
            if coded_width == 0 || coded_height == 0 {
                continue;
            }
            let mut visible_width = coded_width;
            let mut visible_height = coded_height;
            let mut area = MFVideoArea::default();
            let area_bytes = std::slice::from_raw_parts_mut(
                &mut area as *mut MFVideoArea as *mut u8,
                std::mem::size_of::<MFVideoArea>(),
            );
            if media_type
                .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, area_bytes, None)
                .is_ok()
                && area.Area.cx > 0
                && area.Area.cy > 0
                && area.Area.cx as u32 <= coded_width
                && area.Area.cy as u32 <= coded_height
            {
                visible_width = area.Area.cx as u32;
                visible_height = area.Area.cy as u32;
            } else if stream_width > 0
                && stream_height > 0
                && stream_width <= coded_width
                && stream_height <= coded_height
            {
                visible_width = stream_width;
                visible_height = stream_height;
            }
            let bytes_per_sample = if *subtype == MFVideoFormat_P010 { 2 } else { 1 };
            let default_stride = media_type.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(0) as i32;
            let stride = if default_stride > 0 {
                default_stride as usize
            } else {
                coded_width as usize * bytes_per_sample
            };
            return Ok(OutFormat {
                coded_width,
                coded_height,
                visible_width,
                visible_height,
                stride,
                p010: *subtype == MFVideoFormat_P010,
            });
        }
        bail!("解码器没有可用的 NV12/P010 输出类型")
    }
}

fn make_sample(data: &[u8], pts_100ns: i64) -> Result<IMFSample> {
    unsafe {
        let len = u32::try_from(data.len().max(1))?;
        let buffer = MFCreateMemoryBuffer(len)?;
        let mut pointer = ptr::null_mut();
        buffer.Lock(&mut pointer, None, None)?;
        if !data.is_empty() {
            ptr::copy_nonoverlapping(data.as_ptr(), pointer, data.len());
        }
        buffer.Unlock()?;
        buffer.SetCurrentLength(data.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        let _ = sample.SetSampleTime(pts_100ns);
        Ok(sample)
    }
}
