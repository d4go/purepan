//! 视频帧转换与缩放:各种 YUV/NV12/P010 平面统一转成按显示尺寸缩放的 BGRA。
//!
//! 4K 播放时避免全分辨率逐像素浮点运算和大尺寸上传,转换按目标窗口尺寸输出。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// 目标显示尺寸(设备像素):(宽 << 32) | 高,0 表示按源尺寸输出。
pub type SharedTarget = Arc<AtomicU64>;

pub fn shared_target(width: u32, height: u32) -> SharedTarget {
    Arc::new(AtomicU64::new(encode_target(width, height)))
}

pub fn encode_target(width: u32, height: u32) -> u64 {
    ((width as u64) << 32) | height as u64
}

pub fn decode_target(value: u64) -> (u32, u32) {
    ((value >> 32) as u32, value as u32)
}

pub fn target_of(shared: &AtomicU64) -> (u32, u32) {
    decode_target(shared.load(Ordering::Relaxed))
}

pub struct ConvertedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// 等比缩放到目标框内(不放大),宽高向下取偶。
pub fn fit_output(src_w: usize, src_h: usize, target: (u32, u32)) -> (usize, usize) {
    if src_w == 0 || src_h == 0 {
        return (0, 0);
    }
    let (tw, th) = (target.0 as usize, target.1 as usize);
    let (mut w, mut h) = if tw == 0 || th == 0 || (src_w <= tw && src_h <= th) {
        (src_w, src_h)
    } else {
        let sx = tw as f64 / src_w as f64;
        let sy = th as f64 / src_h as f64;
        let s = sx.min(sy).min(1.0);
        let w = ((src_w as f64 * s).round() as usize).clamp(2, src_w);
        let h = ((src_h as f64 * s).round() as usize).clamp(2, src_h);
        (w, h)
    };
    w &= !1;
    h &= !1;
    (w.max(2), h.max(2))
}

// ───────────────────────── 平面采样器 ─────────────────────────

trait SamplePlane {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn sample(&self, row: usize, col: usize) -> u8;
}

struct Plane8<'a> {
    data: &'a [u8],
    stride: usize,
    x0: usize,
    y0: usize,
    width: usize,
    height: usize,
}

impl<'a> Plane8<'a> {
    fn new(
        data: &'a [u8],
        stride: usize,
        x0: usize,
        y0: usize,
        width: usize,
        height: usize,
    ) -> Option<Self> {
        if width == 0 || height == 0 || stride < x0 + width {
            return None;
        }
        let last = (y0 + height - 1).checked_mul(stride)?.checked_add(x0 + width)?;
        if last > data.len() {
            return None;
        }
        Some(Self {
            data,
            stride,
            x0,
            y0,
            width,
            height,
        })
    }
}

impl SamplePlane for Plane8<'_> {
    #[inline(always)]
    fn width(&self) -> usize {
        self.width
    }
    #[inline(always)]
    fn height(&self) -> usize {
        self.height
    }
    #[inline(always)]
    fn sample(&self, row: usize, col: usize) -> u8 {
        self.data[(self.y0 + row) * self.stride + self.x0 + col]
    }
}

struct PlaneU16<'a> {
    data: &'a [u16],
    stride: usize,
    x0: usize,
    y0: usize,
    width: usize,
    height: usize,
    bit_depth: u8,
}

impl<'a> PlaneU16<'a> {
    fn new(
        data: &'a [u16],
        stride: usize,
        x0: usize,
        y0: usize,
        width: usize,
        height: usize,
        bit_depth: u8,
    ) -> Option<Self> {
        if width == 0 || height == 0 || stride < x0 + width {
            return None;
        }
        let last = (y0 + height - 1).checked_mul(stride)?.checked_add(x0 + width)?;
        if last > data.len() {
            return None;
        }
        Some(Self {
            data,
            stride,
            x0,
            y0,
            width,
            height,
            bit_depth,
        })
    }
}

impl SamplePlane for PlaneU16<'_> {
    #[inline(always)]
    fn width(&self) -> usize {
        self.width
    }
    #[inline(always)]
    fn height(&self) -> usize {
        self.height
    }
    #[inline(always)]
    fn sample(&self, row: usize, col: usize) -> u8 {
        let v = self.data[(self.y0 + row) * self.stride + self.x0 + col] as u32;
        scale_to_8(v, self.bit_depth)
    }
}

/// 字节步长的 16-bit 小端平面(VP9/AV1 高位深、P010)。
struct PlaneU16Le<'a> {
    data: &'a [u8],
    stride: usize,
    x0: usize,
    y0: usize,
    width: usize,
    height: usize,
    bit_depth: u8,
    extra_shift: u8,
}

impl<'a> PlaneU16Le<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        data: &'a [u8],
        stride: usize,
        x0: usize,
        y0: usize,
        width: usize,
        height: usize,
        bit_depth: u8,
        extra_shift: u8,
    ) -> Option<Self> {
        if width == 0 || height == 0 || stride < (x0 + width) * 2 {
            return None;
        }
        let last = (y0 + height - 1).checked_mul(stride)?.checked_add((x0 + width) * 2)?;
        if last > data.len() {
            return None;
        }
        Some(Self {
            data,
            stride,
            x0,
            y0,
            width,
            height,
            bit_depth,
            extra_shift,
        })
    }
}

impl SamplePlane for PlaneU16Le<'_> {
    #[inline(always)]
    fn width(&self) -> usize {
        self.width
    }
    #[inline(always)]
    fn height(&self) -> usize {
        self.height
    }
    #[inline(always)]
    fn sample(&self, row: usize, col: usize) -> u8 {
        let idx = (self.y0 + row) * self.stride + (self.x0 + col) * 2;
        let raw = u16::from_le_bytes([self.data[idx], self.data[idx + 1]]) as u32;
        scale_to_8(raw >> self.extra_shift, self.bit_depth)
    }
}

/// 交错 UV 平面第 `parity` 个分量(0=Cb/U, 1=Cr/V)。
struct PlaneUv8<'a> {
    data: &'a [u8],
    stride: usize,
    width: usize,
    height: usize,
    parity: usize,
}

impl<'a> PlaneUv8<'a> {
    fn new(data: &'a [u8], stride: usize, width: usize, height: usize, parity: usize) -> Option<Self> {
        if width == 0 || height == 0 || stride < width * 2 {
            return None;
        }
        let last = (height - 1).checked_mul(stride)?.checked_add(width * 2)?;
        if last > data.len() {
            return None;
        }
        Some(Self {
            data,
            stride,
            width,
            height,
            parity,
        })
    }
}

impl SamplePlane for PlaneUv8<'_> {
    #[inline(always)]
    fn width(&self) -> usize {
        self.width
    }
    #[inline(always)]
    fn height(&self) -> usize {
        self.height
    }
    #[inline(always)]
    fn sample(&self, row: usize, col: usize) -> u8 {
        self.data[row * self.stride + col * 2 + self.parity]
    }
}

/// 交错 16-bit 小端 UV 平面(P010,MSB 对齐)。
struct PlaneUv16Le<'a> {
    data: &'a [u8],
    stride: usize,
    width: usize,
    height: usize,
    parity: usize,
    bit_depth: u8,
    extra_shift: u8,
}

impl<'a> PlaneUv16Le<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        data: &'a [u8],
        stride: usize,
        width: usize,
        height: usize,
        parity: usize,
        bit_depth: u8,
        extra_shift: u8,
    ) -> Option<Self> {
        if width == 0 || height == 0 || stride < width * 4 {
            return None;
        }
        let last = (height - 1).checked_mul(stride)?.checked_add(width * 4)?;
        if last > data.len() {
            return None;
        }
        Some(Self {
            data,
            stride,
            width,
            height,
            parity,
            bit_depth,
            extra_shift,
        })
    }
}

impl SamplePlane for PlaneUv16Le<'_> {
    #[inline(always)]
    fn width(&self) -> usize {
        self.width
    }
    #[inline(always)]
    fn height(&self) -> usize {
        self.height
    }
    #[inline(always)]
    fn sample(&self, row: usize, col: usize) -> u8 {
        let idx = row * self.stride + (col * 2 + self.parity) * 2;
        let raw = u16::from_le_bytes([self.data[idx], self.data[idx + 1]]) as u32;
        scale_to_8(raw >> self.extra_shift, self.bit_depth)
    }
}

struct PlaneConst {
    value: u8,
}

impl SamplePlane for PlaneConst {
    #[inline(always)]
    fn width(&self) -> usize {
        1
    }
    #[inline(always)]
    fn height(&self) -> usize {
        1
    }
    #[inline(always)]
    fn sample(&self, _row: usize, _col: usize) -> u8 {
        self.value
    }
}

#[inline(always)]
fn scale_to_8(v: u32, bit_depth: u8) -> u8 {
    if bit_depth <= 8 {
        v.min(255) as u8
    } else {
        let shift = (bit_depth - 8) as u32;
        ((v + (1 << (shift - 1))) >> shift).min(255) as u8
    }
}

// ───────────────────────── 重采样与转换 ─────────────────────────

/// 把 `plane` 重采样到 `out_w x out_h` 的 8-bit 单通道平面。
/// 下采样时若宽/高缩小超过 1.5 倍,使用 2x2 盒式平均减少锯齿。
fn resample_plane<P: SamplePlane>(plane: &P, out_w: usize, out_h: usize) -> Vec<u8> {
    let sw = plane.width();
    let sh = plane.height();
    let mut out = vec![0u8; out_w * out_h];
    if sw == 0 || sh == 0 || out_w == 0 || out_h == 0 {
        return out;
    }
    if out_w == sw && out_h == sh {
        for y in 0..sh {
            let dst = &mut out[y * out_w..(y + 1) * out_w];
            for (x, slot) in dst.iter_mut().enumerate() {
                *slot = plane.sample(y, x);
            }
        }
        return out;
    }
    let box_x = sw >= out_w + out_w / 2 && sw > out_w;
    let box_y = sh >= out_h + out_h / 2 && sh > out_h;
    let xs: Vec<usize> = (0..out_w)
        .map(|x| {
            let v = ((2 * x as u64 + 1) * sw as u64) / (2 * out_w as u64);
            (v as usize).min(sw - 1)
        })
        .collect();
    let ys: Vec<usize> = (0..out_h)
        .map(|y| {
            let v = ((2 * y as u64 + 1) * sh as u64) / (2 * out_h as u64);
            (v as usize).min(sh - 1)
        })
        .collect();
    for oy in 0..out_h {
        let sy0 = ys[oy];
        let dst = &mut out[oy * out_w..(oy + 1) * out_w];
        match (box_x, box_y) {
            (true, true) => {
                let sy1 = (sy0 + 1).min(sh - 1);
                for ox in 0..out_w {
                    let sx0 = xs[ox];
                    let sx1 = (sx0 + 1).min(sw - 1);
                    let sum = plane.sample(sy0, sx0) as u32
                        + plane.sample(sy0, sx1) as u32
                        + plane.sample(sy1, sx0) as u32
                        + plane.sample(sy1, sx1) as u32;
                    dst[ox] = ((sum + 2) >> 2) as u8;
                }
            }
            (true, false) => {
                for ox in 0..out_w {
                    let sx0 = xs[ox];
                    let sx1 = (sx0 + 1).min(sw - 1);
                    let sum = plane.sample(sy0, sx0) as u32 + plane.sample(sy0, sx1) as u32;
                    dst[ox] = ((sum + 1) >> 1) as u8;
                }
            }
            (false, true) => {
                let sy1 = (sy0 + 1).min(sh - 1);
                for ox in 0..out_w {
                    let sx = xs[ox];
                    let sum = plane.sample(sy0, sx) as u32 + plane.sample(sy1, sx) as u32;
                    dst[ox] = ((sum + 1) >> 1) as u8;
                }
            }
            (false, false) => {
                for ox in 0..out_w {
                    dst[ox] = plane.sample(sy0, xs[ox]);
                }
            }
        }
    }
    out
}

#[inline(always)]
fn write_bgra_px(y: u8, r_add: i32, g_add: i32, b_add: i32, dst: &mut [u8]) {
    let luma = (y as i32 - 16).max(0) * 1192 + 512;
    dst[0] = ((luma + b_add) >> 10).clamp(0, 255) as u8;
    dst[1] = ((luma + g_add) >> 10).clamp(0, 255) as u8;
    dst[2] = ((luma + r_add) >> 10).clamp(0, 255) as u8;
    dst[3] = 255;
}

/// 8-bit 4:2:0 连续平面 → BGRA,`w`/`h` 必须是偶数。
fn yuv420_to_bgra(y: &[u8], u: &[u8], v: &[u8], w: usize, h: usize, bt709: bool) -> Vec<u8> {
    let cw = w / 2;
    let ch = h / 2;
    debug_assert!(y.len() >= w * h && u.len() >= cw * ch && v.len() >= cw * ch);
    let (cr_v, cg_u, cg_v, cb_u) = if bt709 {
        (1836, 218, 546, 2163)
    } else {
        (1634, 401, 833, 2065)
    };
    let mut out = vec![0u8; w * h * 4];
    let row_bytes = w * 4;
    let mut by = 0usize; // 当前处理的色度行
    while by < ch {
        let out_base = by * 2 * row_bytes;
        let (top_half, bottom_half) = out[out_base..out_base + 2 * row_bytes].split_at_mut(row_bytes);
        let y_top = &y[by * 2 * w..(by * 2 + 1) * w];
        let y_bot = &y[(by * 2 + 1) * w..(by * 2 + 2) * w];
        let u_row = &u[by * cw..(by + 1) * cw];
        let v_row = &v[by * cw..(by + 1) * cw];
        for cx in 0..cw {
            let d = u_row[cx] as i32 - 128;
            let e = v_row[cx] as i32 - 128;
            let r_add = cr_v * e;
            let g_add = -(cg_u * d + cg_v * e);
            let b_add = cb_u * d;
            let p = cx * 2;
            let o = cx * 8;
            write_bgra_px(y_top[p], r_add, g_add, b_add, &mut top_half[o..o + 4]);
            write_bgra_px(y_top[p + 1], r_add, g_add, b_add, &mut top_half[o + 4..o + 8]);
            write_bgra_px(y_bot[p], r_add, g_add, b_add, &mut bottom_half[o..o + 4]);
            write_bgra_px(y_bot[p + 1], r_add, g_add, b_add, &mut bottom_half[o + 4..o + 8]);
        }
        by += 1;
    }
    out
}

fn convert_planes<PY, PU, PV>(
    y: &PY,
    u: &PU,
    v: &PV,
    target: (u32, u32),
) -> Option<ConvertedFrame>
where
    PY: SamplePlane,
    PU: SamplePlane,
    PV: SamplePlane,
{
    let src_w = y.width();
    let src_h = y.height();
    if src_w == 0 || src_h == 0 {
        return None;
    }
    let (out_w, out_h) = fit_output(src_w, src_h, target);
    if out_w == 0 || out_h == 0 {
        return None;
    }
    let bt709 = src_w >= 1280 || src_h >= 720;
    let y8 = resample_plane(y, out_w, out_h);
    let cw = out_w / 2;
    let ch = out_h / 2;
    let u8 = resample_plane(u, cw, ch);
    let v8 = resample_plane(v, cw, ch);
    let bgra = yuv420_to_bgra(&y8, &u8, &v8, out_w, out_h, bt709);
    Some(ConvertedFrame {
        width: out_w as u32,
        height: out_h as u32,
        bgra,
    })
}

/// 8-bit 4:2:0 平面(H.264 等)。
#[allow(clippy::too_many_arguments)]
pub fn planar_u8(
    y: &[u8],
    y_stride: usize,
    u: &[u8],
    u_stride: usize,
    v: &[u8],
    v_stride: usize,
    width: usize,
    height: usize,
    ss_x: usize,
    ss_y: usize,
    mono: bool,
    target: (u32, u32),
) -> Option<ConvertedFrame> {
    let cw = width.div_ceil(ss_x);
    let ch = height.div_ceil(ss_y);
    let yp = Plane8::new(y, y_stride, 0, 0, width, height)?;
    if mono {
        return convert_planes(&yp, &PlaneConst { value: 128 }, &PlaneConst { value: 128 }, target);
    }
    let up = Plane8::new(u, u_stride, 0, 0, cw, ch)?;
    let vp = Plane8::new(v, v_stride, 0, 0, cw, ch)?;
    convert_planes(&yp, &up, &vp, target)
}

/// 16-bit 平面(rusty_h265,步长以 u16 元素计),支持裁剪偏移。
#[allow(clippy::too_many_arguments)]
pub fn planar_u16(
    y: &[u16],
    y_stride: usize,
    u: &[u16],
    u_stride: usize,
    v: &[u16],
    v_stride: usize,
    x0: usize,
    y0: usize,
    width: usize,
    height: usize,
    bit_depth: u8,
    ss_x: usize,
    ss_y: usize,
    mono: bool,
    target: (u32, u32),
) -> Option<ConvertedFrame> {
    let ux0 = x0 / ss_x;
    let uy0 = y0 / ss_y;
    let cw = width.div_ceil(ss_x);
    let ch = height.div_ceil(ss_y);
    let yp = PlaneU16::new(y, y_stride, x0, y0, width, height, bit_depth)?;
    if mono {
        return convert_planes(&yp, &PlaneConst { value: 128 }, &PlaneConst { value: 128 }, target);
    }
    let up = PlaneU16::new(u, u_stride, ux0, uy0, cw, ch, bit_depth)?;
    let vp = PlaneU16::new(v, v_stride, ux0, uy0, cw, ch, bit_depth)?;
    convert_planes(&yp, &up, &vp, target)
}

/// 字节步长 16-bit 小端平面(VP9/AV1 高位深)。
#[allow(clippy::too_many_arguments)]
pub fn planar_u16_le(
    y: &[u8],
    y_stride: usize,
    u: &[u8],
    u_stride: usize,
    v: &[u8],
    v_stride: usize,
    width: usize,
    height: usize,
    bit_depth: u8,
    ss_x: usize,
    ss_y: usize,
    mono: bool,
    target: (u32, u32),
) -> Option<ConvertedFrame> {
    let cw = width.div_ceil(ss_x);
    let ch = height.div_ceil(ss_y);
    let yp = PlaneU16Le::new(y, y_stride, 0, 0, width, height, bit_depth, 0)?;
    if mono {
        return convert_planes(&yp, &PlaneConst { value: 128 }, &PlaneConst { value: 128 }, target);
    }
    let up = PlaneU16Le::new(u, u_stride, 0, 0, cw, ch, bit_depth, 0)?;
    let vp = PlaneU16Le::new(v, v_stride, 0, 0, cw, ch, bit_depth, 0)?;
    convert_planes(&yp, &up, &vp, target)
}

/// 8-bit NV12(交错 UV,VideoToolbox '420v')。
#[allow(clippy::too_many_arguments)]
pub fn nv12_u8(
    y: &[u8],
    y_stride: usize,
    uv: &[u8],
    uv_stride: usize,
    width: usize,
    height: usize,
    target: (u32, u32),
) -> Option<ConvertedFrame> {
    let cw = width / 2;
    let ch = height / 2;
    let yp = Plane8::new(y, y_stride, 0, 0, width, height)?;
    let up = PlaneUv8::new(uv, uv_stride, cw, ch, 0)?;
    let vp = PlaneUv8::new(uv, uv_stride, cw, ch, 1)?;
    convert_planes(&yp, &up, &vp, target)
}

/// 10-bit P010(交错 16-bit UV,MSB 对齐,VideoToolbox 'x420')。
#[allow(clippy::too_many_arguments)]
pub fn p010_u16_le(
    y: &[u8],
    y_stride: usize,
    uv: &[u8],
    uv_stride: usize,
    width: usize,
    height: usize,
    target: (u32, u32),
) -> Option<ConvertedFrame> {
    let cw = width / 2;
    let ch = height / 2;
    let yp = PlaneU16Le::new(y, y_stride, 0, 0, width, height, 10, 6)?;
    let up = PlaneUv16Le::new(uv, uv_stride, cw, ch, 0, 10, 6)?;
    let vp = PlaneUv16Le::new(uv, uv_stride, cw, ch, 1, 10, 6)?;
    convert_planes(&yp, &up, &vp, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_yuv420(w: usize, h: usize, y: u8, u: u8, v: u8) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        (
            vec![y; w * h],
            vec![u; (w / 2) * (h / 2)],
            vec![v; (w / 2) * (h / 2)],
        )
    }

    #[test]
    fn fit_output_scales_to_target_box() {
        assert_eq!(fit_output(3840, 2076, (2240, 1440)), (2240, 1210));
        assert_eq!(fit_output(3840, 2076, (3840, 2076)), (3840, 2076));
        assert_eq!(fit_output(1280, 720, (2240, 1440)), (1280, 720));
        assert_eq!(fit_output(3840, 2076, (0, 0)), (3840, 2076));
    }

    #[test]
    fn converts_bt709_limited_gray_and_white() {
        let (y, u, v) = solid_yuv420(16, 16, 235, 128, 128);
        let frame = planar_u8(&y, 16, &u, 8, &v, 8, 16, 16, 2, 2, false, (0, 0)).unwrap();
        assert_eq!((frame.width, frame.height), (16, 16));
        assert_eq!(&frame.bgra[0..4], &[255, 255, 255, 255]);

        let (y, u, v) = solid_yuv420(16, 16, 16, 128, 128);
        let frame = planar_u8(&y, 16, &u, 8, &v, 8, 16, 16, 2, 2, false, (0, 0)).unwrap();
        assert_eq!(&frame.bgra[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn converts_bt601_color_channels() {
        // 标清尺寸走 BT.601;纯红:Y=81, U=90, V=240
        let (y, u, v) = solid_yuv420(64, 64, 81, 90, 240);
        let frame = planar_u8(&y, 64, &u, 32, &v, 32, 64, 64, 2, 2, false, (0, 0)).unwrap();
        let px = &frame.bgra[0..4];
        assert!(px[2] > 240 && px[0] < 20 && px[1] < 30, "expect red: {px:?}");
    }

    #[test]
    fn downscale_averages_and_outputs_target_size() {
        let (w, h) = (64usize, 36usize);
        let (mut y, u, v) = solid_yuv420(w, h, 100, 128, 128);
        // 右边一半更亮,盒式下采样后应介于两者之间
        for row in 0..h {
            for col in w / 2..w {
                y[row * w + col] = 200;
            }
        }
        let frame = planar_u8(&y, w, &u, w / 2, &v, w / 2, w, h, 2, 2, false, (32, 36)).unwrap();
        assert_eq!((frame.width, frame.height), (32, 18));
        let mid_left = &frame.bgra[(9 * 32 + 8) * 4..(9 * 32 + 8) * 4 + 4];
        let mid_right = &frame.bgra[(9 * 32 + 24) * 4..(9 * 32 + 24) * 4 + 4];
        assert!(mid_left[1] < mid_right[1], "left={mid_left:?} right={mid_right:?}");
    }

    #[test]
    fn p010_matches_8bit_nv12_levels() {
        let w = 16usize;
        let h = 16usize;
        // 8-bit 白(Y=235,UV=128) 对应 10-bit MSB 对齐 P010: Y=940<<6, UV=512<<6
        let y8 = vec![235u8; w * h];
        let uv8 = vec![128u8; (w / 2) * h];
        let f8 = nv12_u8(&y8, w, &uv8, w, w, h, (0, 0)).unwrap();

        let mut y10 = Vec::with_capacity(w * h * 2);
        for _ in 0..w * h {
            y10.extend_from_slice(&((940u16 << 6).to_le_bytes()));
        }
        let mut uv10 = Vec::with_capacity((w / 2) * h * 4);
        for _ in 0..(w / 2) * h * 2 {
            uv10.extend_from_slice(&((512u16 << 6).to_le_bytes()));
        }
        let f10 = p010_u16_le(&y10, w * 2, &uv10, w * 2, w, h, (0, 0)).unwrap();
        assert_eq!((f10.width, f10.height), (16, 16));
        for i in 0..4 {
            assert!((f8.bgra[i] as i32 - f10.bgra[i] as i32).abs() <= 1, "8bit={:?} 10bit={:?}", &f8.bgra[0..4], &f10.bgra[0..4]);
        }
    }

    #[test]
    fn mono_produces_gray() {
        let (w, h) = (16usize, 16usize);
        let y = vec![126u8; w * h];
        let frame = planar_u8(&y, w, &[], 0, &[], 0, w, h, 2, 2, true, (0, 0)).unwrap();
        let px = &frame.bgra[0..4];
        assert!(px[0] == px[1] && px[1] == px[2] && px[0] > 50, "expect gray: {px:?}");
    }

}
