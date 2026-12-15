//! 系统音频输出:cpal 回调从环形缓冲消费立体声 f32 样本。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};

struct AudioShared {
    ring: Mutex<VecDeque<f32>>,
    playing: AtomicBool,
    cancelled: AtomicBool,
    gain: AtomicU32,
    played_frames: AtomicU64,
}

impl AudioShared {
    fn new() -> Self {
        Self {
            ring: Mutex::new(VecDeque::new()),
            playing: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            gain: AtomicU32::new(1.0f32.to_bits()),
            played_frames: AtomicU64::new(0),
        }
    }
}

pub struct AudioOutput {
    shared: Arc<AudioShared>,
    stream: Stream,
    output_rate: u32,
}

impl AudioOutput {
    pub fn new() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("未找到音频输出设备"))?;
        let supported = device
            .default_output_config()
            .map_err(|e| anyhow!("获取音频输出配置失败: {e}"))?;
        let format = supported.sample_format();
        let config: StreamConfig = supported.config();
        let output_rate = config.sample_rate;
        let shared = Arc::new(AudioShared::new());
        let stream = match format {
            SampleFormat::F32 => build_stream::<f32>(&device, config, shared.clone())?,
            SampleFormat::F64 => build_stream::<f64>(&device, config, shared.clone())?,
            SampleFormat::I16 => build_stream::<i16>(&device, config, shared.clone())?,
            SampleFormat::U16 => build_stream::<u16>(&device, config, shared.clone())?,
            SampleFormat::I32 => build_stream::<i32>(&device, config, shared.clone())?,
            SampleFormat::U32 => build_stream::<u32>(&device, config, shared.clone())?,
            SampleFormat::I8 => build_stream::<i8>(&device, config, shared.clone())?,
            SampleFormat::U8 => build_stream::<u8>(&device, config, shared.clone())?,
            SampleFormat::I64 => build_stream::<i64>(&device, config, shared.clone())?,
            SampleFormat::U64 => build_stream::<u64>(&device, config, shared.clone())?,
            other => bail!("不支持的音频采样格式: {other:?}"),
        };
        stream
            .play()
            .map_err(|e| anyhow!("启动音频输出失败: {e}"))?;
        Ok(Self {
            shared,
            stream,
            output_rate,
        })
    }

    pub fn output_rate(&self) -> u32 {
        self.output_rate
    }

    pub fn set_playing(&self, playing: bool) {
        self.shared.playing.store(playing, Ordering::Relaxed);
    }

    pub fn set_gain(&self, gain: f32) {
        self.shared
            .gain
            .store(gain.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    pub fn set_cancelled(&self) {
        self.shared.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn played_frames(&self) -> u64 {
        self.shared.played_frames.load(Ordering::Relaxed)
    }

    pub fn buffered_frames(&self) -> usize {
        self.shared
            .ring
            .lock()
            .map(|ring| ring.len() / 2)
            .unwrap_or(0)
    }

    pub fn clear_buffer(&self) {
        if let Ok(mut ring) = self.shared.ring.lock() {
            ring.clear();
        }
    }

    /// 写入立体声 f32 样本(交错 L/R),非阻塞。
    pub fn push_stereo(&self, samples: &[f32]) {
        if samples.len() < 2 {
            return;
        }
        if let Ok(mut ring) = self.shared.ring.lock() {
            ring.extend(samples.iter().copied());
            // 上限 4 秒,防止异常情况下无限堆积
            let max_samples = (self.output_rate as usize) * 4 * 2;
            while ring.len() > max_samples {
                ring.pop_front();
            }
        }
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        self.shared.cancelled.store(true, Ordering::Relaxed);
        let _ = self.stream.pause();
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    shared: Arc<AudioShared>,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32> + Sample,
{
    let channels = config.channels as usize;
    let callback_shared = shared.clone();
    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [T], _| fill_output(data, channels, &callback_shared),
            |err| {
                tracing::warn!("音频输出流错误: {err}");
            },
            None,
        )
        .context("创建音频输出流失败")?;
    Ok(stream)
}

fn fill_output<T>(data: &mut [T], channels: usize, shared: &AudioShared)
where
    T: SizedSample + FromSample<f32> + Sample,
{
    let zero = T::from_sample(0.0f32);
    if channels == 0 || shared.cancelled.load(Ordering::Relaxed) || !shared.playing.load(Ordering::Relaxed)
    {
        for sample in data.iter_mut() {
            *sample = zero;
        }
        return;
    }
    let gain = f32::from_bits(shared.gain.load(Ordering::Relaxed));
    let Ok(mut ring) = shared.ring.lock() else {
        for sample in data.iter_mut() {
            *sample = zero;
        }
        return;
    };
    let frames = data.len() / channels;
    let mut played = 0u64;
    let mut idx = 0usize;
    for _ in 0..frames {
        let (left, right) = if ring.len() >= 2 {
            let l = ring.pop_front().unwrap_or(0.0);
            let r = ring.pop_front().unwrap_or(0.0);
            played += 1;
            (l * gain, r * gain)
        } else {
            (0.0, 0.0)
        };
        for ch in 0..channels {
            let value = match channels {
                1 => (left + right) * 0.5,
                _ => match ch {
                    0 => left,
                    1 => right,
                    _ => 0.0,
                },
            };
            data[idx] = T::from_sample(value);
            idx += 1;
        }
    }
    if played > 0 {
        shared.played_frames.fetch_add(played, Ordering::Relaxed);
    }
}
