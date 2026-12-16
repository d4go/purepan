//! H.264 解码:AVCC(长度前缀)转 Annex B + OpenH264 软解 + BGRA 输出。

use anyhow::{bail, Context, Result};
use openh264::decoder::{Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;
use openh264::OpenH264API;

use super::convert;

#[derive(Debug, Clone)]
pub struct AvcConfig {
    pub length_size: usize,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

#[derive(Clone)]
pub struct DecodedVideoFrame {
    /// BGRA 缓冲的像素尺寸(可能已缩放到显示尺寸)
    pub width: u32,
    pub height: u32,
    /// 源视频显示尺寸(用于界面元数据展示)
    pub source_width: u32,
    pub source_height: u32,
    /// 容器时间戳(秒);软解兜底时可能缺失,由解码线程按帧间隔补算
    pub pts: Option<f64>,
    /// BGRA 字节序(GPUI RenderImage 所需)
    pub bgra: Vec<u8>,
}

/// 解析 avcC(AVCDecoderConfigurationRecord),提取 NAL 长度字段宽度与参数集。
pub fn parse_avc_config(data: &[u8]) -> Result<AvcConfig> {
    if data.len() < 7 {
        bail!("H.264 解码配置过短");
    }
    let length_size = ((data[4] & 0x03) + 1) as usize;
    let num_sps = (data[5] & 0x1f) as usize;
    let mut cursor = 6usize;
    let mut sps = Vec::new();
    let mut pps = Vec::new();

    fn read_params(
        data: &[u8],
        cursor: &mut usize,
        count: usize,
        out: &mut Vec<Vec<u8>>,
    ) -> Result<()> {
        for _ in 0..count {
            if *cursor + 2 > data.len() {
                bail!("H.264 参数集长度缺失");
            }
            let len = u16::from_be_bytes([data[*cursor], data[*cursor + 1]]) as usize;
            *cursor += 2;
            if len == 0 || *cursor + len > data.len() {
                bail!("H.264 参数集数据越界");
            }
            out.push(data[*cursor..*cursor + len].to_vec());
            *cursor += len;
        }
        Ok(())
    }
    read_params(data, &mut cursor, num_sps, &mut sps)?;
    if cursor >= data.len() {
        bail!("H.264 配置缺少 PPS 数量");
    }
    let num_pps = data[cursor] as usize;
    cursor += 1;
    read_params(data, &mut cursor, num_pps, &mut pps)?;
    if sps.is_empty() || pps.is_empty() {
        bail!("H.264 解码配置未包含 SPS/PPS");
    }
    Ok(AvcConfig {
        length_size,
        sps,
        pps,
    })
}

fn split_annexb_nals(sample: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i = 0usize;
    let mut current_start: Option<usize> = None;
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
            if let Some(start) = current_start {
                let end = i.min(sample.len());
                if end > start {
                    nals.push(&sample[start..end]);
                }
            }
            i += len;
            current_start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(start) = current_start {
        if start < sample.len() {
            nals.push(&sample[start..]);
        }
    }
    nals
}

/// 尝试按 AVCC 长度前缀解析;解析不完整或 NAL 头非法时返回 None。
fn try_split_avcc_nals(sample: &[u8], length_size: usize) -> Option<Vec<&[u8]>> {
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
        let nal = &sample[cursor..cursor + len];
        let nal_type = nal[0] & 0x1f;
        if nal_type == 0 || nal_type > 23 {
            return None;
        }
        nals.push(nal);
        cursor += len;
    }
    if nals.is_empty() {
        None
    } else {
        Some(nals)
    }
}

/// 将 AVCC 长度前缀样本拆成 NAL 列表;已是 Annex B 则按起始码拆分。
pub(crate) fn split_sample_nals(sample: &[u8], length_size: usize) -> Vec<&[u8]> {
    if sample.is_empty() {
        return Vec::new();
    }
    // 优先按已知的长度前缀解析:小包首 NAL 长度在 256..511 时首字节恰好是 00 00 01 xx,
    // 不能据此误判为 Annex B。
    if let Some(nals) = try_split_avcc_nals(sample, length_size) {
        return nals;
    }
    split_annexb_nals(sample)
}

fn to_frame(
    yuv: &openh264::decoder::DecodedYUV<'_>,
    target: (u32, u32),
) -> Option<DecodedVideoFrame> {
    let (w, h) = yuv.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let (y_stride, u_stride, v_stride) = yuv.strides();
    let converted = convert::planar_u8(
        yuv.y(),
        y_stride,
        yuv.u(),
        u_stride,
        yuv.v(),
        v_stride,
        w,
        h,
        2,
        2,
        false,
        target,
    )?;
    Some(DecodedVideoFrame {
        width: converted.width,
        height: converted.height,
        source_width: w as u32,
        source_height: h as u32,
        pts: None,
        bgra: converted.bgra,
    })
}

pub struct H264Decoder {
    decoder: Decoder,
    config: AvcConfig,
    new_idr: bool,
    sps_seen: bool,
    pps_seen: bool,
}

impl H264Decoder {
    pub fn new(avcc: &[u8]) -> Result<Self> {
        let config = parse_avc_config(avcc)?;
        // 不做每帧自动 flush:否则 B 帧/参考帧链路会丢失参考导致 dsRefLost。
        // 输出帧由解码器内部重排,帧时间由调用方按显示顺序推进;EOF 时 flush_remaining。
        let decoder = Decoder::with_api_config(
            OpenH264API::from_source(),
            DecoderConfig::new().flush_after_decode(Flush::NoFlush),
        )
        .context("初始化 H.264 解码器失败")?;
        Ok(Self {
            decoder,
            config,
            new_idr: true,
            sps_seen: false,
            pps_seen: false,
        })
    }

    /// 解码一个访问单元样本,有可显示帧时返回(NoFlush 下可能延迟若干帧)。
    pub fn decode(
        &mut self,
        sample: &[u8],
        target: (u32, u32),
    ) -> Result<Option<DecodedVideoFrame>> {
        let nals = split_sample_nals(sample, self.config.length_size);
        if nals.is_empty() {
            return Ok(None);
        }
        let mut annexb = Vec::with_capacity(sample.len() + 64);
        for nal in nals {
            let Some(&header) = nal.first() else {
                continue;
            };
            let nal_type = header & 0x1f;
            match nal_type {
                7 => self.sps_seen = true,
                8 => self.pps_seen = true,
                5 => {
                    if !self.new_idr && nal.get(1).is_some_and(|b| b & 0x80 != 0) {
                        self.new_idr = true;
                    }
                    if self.new_idr && !self.sps_seen && !self.pps_seen {
                        self.new_idr = false;
                        for sps in &self.config.sps {
                            annexb.extend_from_slice(&[0, 0, 1]);
                            annexb.extend_from_slice(sps);
                        }
                        for pps in &self.config.pps {
                            annexb.extend_from_slice(&[0, 0, 1]);
                            annexb.extend_from_slice(pps);
                        }
                    } else if self.new_idr && self.sps_seen && !self.pps_seen {
                        for pps in &self.config.pps {
                            annexb.extend_from_slice(&[0, 0, 1]);
                            annexb.extend_from_slice(pps);
                        }
                    }
                }
                _ => {}
            }
            annexb.extend_from_slice(&[0, 0, 1]);
            annexb.extend_from_slice(nal);
            if !self.new_idr && nal_type == 1 {
                self.new_idr = true;
                self.sps_seen = false;
                self.pps_seen = false;
            }
        }
        if annexb.is_empty() {
            return Ok(None);
        }
        let yuv = self
            .decoder
            .decode(&annexb)
            .map_err(|e| anyhow::anyhow!("H.264 解码失败: {e}"))?;
        let Some(yuv) = yuv else {
            return Ok(None);
        };
        Ok(to_frame(&yuv, target))
    }

    /// 流结束时取出解码器内部缓存的剩余帧(显示顺序)。
    pub fn flush(&mut self, target: (u32, u32)) -> Result<Vec<DecodedVideoFrame>> {
        let frames = self
            .decoder
            .flush_remaining()
            .map_err(|e| anyhow::anyhow!("H.264 flush 失败: {e}"))?;
        Ok(frames.iter().filter_map(|yuv| to_frame(yuv, target)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_avcc_length_prefixed_nals() {
        let sample = [0, 0, 0, 2, 0x65, 0x88, 0, 0, 0, 1, 0x09];
        let nals = split_sample_nals(&sample, 4);
        assert_eq!(nals, vec![&[0x65u8, 0x88][..], &[0x09u8][..]]);
    }

    #[test]
    fn parses_avcc_config() {
        let avcc = [1, 0x42, 0, 0x1f, 0xff, 0xe1, 0, 2, 0x67, 0x42, 1, 0, 2, 0x68, 0xce];
        let cfg = parse_avc_config(&avcc).unwrap();
        assert_eq!(cfg.length_size, 4);
        assert_eq!(cfg.sps, vec![vec![0x67, 0x42]]);
        assert_eq!(cfg.pps, vec![vec![0x68, 0xce]]);
    }

    #[test]
    fn splits_small_length_prefixed_sample() {
        // 长度前缀 0x00000105 的字节形如 00 00 01 05,不能误判为 Annex B 起始码
        let mut sample = vec![0, 0, 1, 5, 0x65];
        sample.extend(std::iter::repeat_n(0xaa, 260));
        let nals = split_sample_nals(&sample, 4);
        assert_eq!(nals.len(), 1);
        assert_eq!(nals[0].len(), 261);
        assert_eq!(nals[0][0], 0x65);
    }

    #[test]
    fn splits_annexb_nals() {
        let stream = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0xce, 0, 0, 1, 0x65, 1];
        let nals = split_sample_nals(&stream, 4);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 0x42]);
        assert_eq!(nals[1], &[0x68, 0xce]);
        assert_eq!(nals[2], &[0x65, 1]);
    }
}
