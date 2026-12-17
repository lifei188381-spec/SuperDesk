//! 把图层画成“贴片”（预乘透明度的 BGRA 小图），再把贴片盖到画面上（docs/compositor.md 第 3 节）。
//! 纯 CPU、和平台无关：Mac、Windows 的流水线都用这里的结果，在 Linux 上也能跑单元测试。
//! 贴片只有图层那么大（摄像头小窗、图片），不碰整幅画面，1080p 下一帧的合成是毫秒以内的事
use std::sync::Arc;

/// 一块贴片：画布上的位置 (x, y)（可以是负数、可以超出画布，盖的时候再裁），w×h 的预乘 BGRA
#[derive(Clone, Debug)]
pub struct Tile {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub px: Arc<Vec<u8>>,
}

/// 来源图里取哪一块：左上角和宽高（来源像素，可以是小数）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Crop {
    pub fn full(w: u32, h: u32) -> Self {
        Crop { x: 0.0, y: 0.0, w: w as f32, h: h as f32 }
    }

    /// 铺满目标、居中裁掉多出来的部分（摄像头画面放进 16:9 或圆形小窗）
    pub fn cover(sw: u32, sh: u32, tw: u32, th: u32) -> Self {
        let (sw, sh) = (sw.max(1) as f32, sh.max(1) as f32);
        let ta = tw.max(1) as f32 / th.max(1) as f32;
        if sw / sh > ta {
            let w = sh * ta;
            Crop { x: (sw - w) / 2.0, y: 0.0, w, h: sh }
        } else {
            let h = sw / ta;
            Crop { x: 0.0, y: (sh - h) / 2.0, w: sw, h }
        }
    }

    /// 同一块区域换到另一个尺寸的图上（摄像头画面 → 分辨率更低的人像遮罩）
    pub fn rescale(&self, from: (u32, u32), to: (u32, u32)) -> Self {
        let (fx, fy) = (to.0 as f32 / from.0.max(1) as f32, to.1 as f32 / from.1.max(1) as f32);
        Crop { x: self.x * fx, y: self.y * fy, w: self.w * fx, h: self.h * fy }
    }
}

/// 缩放：来源 src（每像素 C 个字节，行宽 stride 字节，sw×sh）的 crop 区域缩放成 tw×th。
/// 缩小时按覆盖的整像素块求平均（不丢细节、不闪），放大时双线性。
/// 有透明度的图要先预乘再缩放，否则透明边缘会带出底下的杂色
pub fn resample<const C: usize>(src: &[u8], sw: u32, sh: u32, stride: usize, crop: Crop, tw: u32, th: u32) -> Vec<u8> {
    let (sw, sh, tw, th) = (sw as usize, sh as usize, tw as usize, th as usize);
    let mut out = vec![0u8; tw * th * C];
    if sw == 0 || sh == 0 || tw == 0 || th == 0 || stride < sw * C || src.len() < stride * (sh - 1) + sw * C {
        return out;
    }
    let (fx, fy) = (crop.w / tw as f32, crop.h / th as f32);
    let at = |x: usize, y: usize, k: usize| src[y.min(sh - 1) * stride + x.min(sw - 1) * C + k] as f32;
    let mut acc = [0f32; C];
    for ty in 0..th {
        let sy0 = crop.y + ty as f32 * fy;
        for tx in 0..tw {
            let sx0 = crop.x + tx as f32 * fx;
            if fx > 1.0 || fy > 1.0 {
                let x0 = (sx0.max(0.0) as usize).min(sw - 1);
                let x1 = ((sx0 + fx).ceil().max(0.0) as usize).clamp(x0 + 1, sw);
                let y0 = (sy0.max(0.0) as usize).min(sh - 1);
                let y1 = ((sy0 + fy).ceil().max(0.0) as usize).clamp(y0 + 1, sh);
                acc = [0.0; C];
                for y in y0..y1 {
                    let row = &src[y * stride..];
                    for x in x0..x1 {
                        for (k, a) in acc.iter_mut().enumerate() {
                            *a += row[x * C + k] as f32;
                        }
                    }
                }
                let n = ((x1 - x0) * (y1 - y0)) as f32;
                for a in acc.iter_mut() {
                    *a /= n;
                }
            } else {
                let sx = (sx0 + fx / 2.0 - 0.5).max(0.0);
                let sy = (sy0 + fy / 2.0 - 0.5).max(0.0);
                let (x0, y0) = (sx as usize, sy as usize);
                let (ax, ay) = (sx - x0 as f32, sy - y0 as f32);
                for (k, a) in acc.iter_mut().enumerate() {
                    let top = at(x0, y0, k) * (1.0 - ax) + at(x0 + 1, y0, k) * ax;
                    let bot = at(x0, y0 + 1, k) * (1.0 - ax) + at(x0 + 1, y0 + 1, k) * ax;
                    *a = top * (1.0 - ay) + bot * ay;
                }
            }
            let o = (ty * tw + tx) * C;
            for k in 0..C {
                out[o + k] = (acc[k] + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// 圆角矩形（radius 像素）里一个像素的覆盖率：角上按到圆心的距离算，边缘约 1 像素的抗锯齿
pub fn corner_cov(tx: u32, ty: u32, tw: u32, th: u32, radius: f32) -> f32 {
    if radius <= 0.0 {
        return 1.0;
    }
    let (px, py) = (tx as f32 + 0.5, ty as f32 + 0.5);
    let dx = (radius - px).max(px - (tw as f32 - radius)).max(0.0);
    let dy = (radius - py).max(py - (th as f32 - radius)).max(0.0);
    if dx > 0.0 && dy > 0.0 {
        (radius - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// 给预乘的贴片乘上覆盖率：圆角，再加上人像遮罩（mask 和贴片同尺寸、每像素 1 字节，255 = 人）
pub fn apply_alpha(px: &mut [u8], tw: u32, th: u32, radius: f32, mask: Option<&[u8]>) {
    if radius <= 0.0 && mask.is_none() {
        return;
    }
    for ty in 0..th {
        for tx in 0..tw {
            let i = (ty * tw + tx) as usize;
            let mut a = corner_cov(tx, ty, tw, th, radius);
            if let Some(m) = mask {
                a *= m.get(i).copied().unwrap_or(0) as f32 / 255.0;
            }
            if a >= 1.0 {
                continue;
            }
            for v in &mut px[i * 4..i * 4 + 4] {
                *v = (*v as f32 * a + 0.5) as u8;
            }
        }
    }
}

/// 不透明（或直通透明度）的 BGRA 换成预乘
pub fn premultiply(px: &mut [u8]) {
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a == 255 {
            continue;
        }
        for v in &mut p[..3] {
            *v = ((*v as u32 * a + 127) / 255) as u8;
        }
    }
}

/// 把贴片按顺序盖到画面上（dst：cw×ch 的 BGRA，行宽 stride 字节，按不透明处理）。
/// 预乘的“盖上去”：dst = src + dst × (1 − src.a)
pub fn blend(dst: &mut [u8], stride: usize, cw: u32, ch: u32, tiles: &[Tile]) {
    if stride < cw as usize * 4 || dst.len() < stride * (ch as usize).saturating_sub(1) + cw as usize * 4 {
        return;
    }
    for t in tiles {
        if t.px.len() < (t.w * t.h * 4) as usize {
            continue;
        }
        let r = crate::compose::spec::Rect { x: t.x, y: t.y, w: t.w, h: t.h };
        let Some(c) = r.clip(cw, ch) else { continue };
        let (sx, sy) = ((c.x - t.x) as usize, (c.y - t.y) as usize);
        for row in 0..c.h as usize {
            let s = &t.px[((sy + row) * t.w as usize + sx) * 4..][..c.w as usize * 4];
            let d = &mut dst[(c.y as usize + row) * stride + c.x as usize * 4..][..c.w as usize * 4];
            for (dp, sp) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
                let a = sp[3] as u32;
                if a == 255 {
                    dp.copy_from_slice(sp);
                } else if a != 0 || sp[..3] != [0, 0, 0] {
                    let k = 255 - a;
                    for i in 0..3 {
                        dp[i] = (sp[i] as u32 + (dp[i] as u32 * k + 127) / 255).min(255) as u8;
                    }
                    dp[3] = 255;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crop_centers() {
        // 4:3 的摄像头放进 16:9：上下裁
        let c = Crop::cover(640, 480, 160, 90);
        assert_eq!((c.x, c.w), (0.0, 640.0));
        assert!((c.h - 360.0).abs() < 0.01 && (c.y - 60.0).abs() < 0.01);
        // 16:9 放进圆形（1:1）：左右裁
        let c = Crop::cover(1280, 720, 100, 100);
        assert_eq!((c.y, c.h, c.w), (0.0, 720.0, 720.0));
        assert_eq!(c.x, 280.0);
        let m = c.rescale((1280, 720), (256, 144));
        assert!((m.x - 56.0).abs() < 0.01 && (m.w - 144.0).abs() < 0.01);
    }

    #[test]
    fn resample_down_averages_and_up_interpolates() {
        // 2×2 黑白棋盘缩成 1×1：平均成灰
        let src = [0u8, 255, 255, 0];
        let out = resample::<1>(&src, 2, 2, 2, Crop::full(2, 2), 1, 1);
        assert_eq!(out, vec![128]);
        // 纯色放大还是纯色
        let src = [10u8, 20, 30, 255];
        let out = resample::<4>(&src, 1, 1, 4, Crop::full(1, 1), 3, 2);
        assert!(out.chunks(4).all(|p| p == [10, 20, 30, 255]));
        // 横向渐变放大：单调
        let src = [0u8, 255];
        let out = resample::<1>(&src, 2, 1, 2, Crop::full(2, 1), 8, 1);
        assert!(out.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!((out[0], out[7]), (0, 255));
        // 行宽大于像素宽（带填充）也对
        let src = [1u8, 2, 99, 3, 4, 99];
        let out = resample::<1>(&src, 2, 2, 3, Crop::full(2, 2), 2, 2);
        assert_eq!(out, vec![1, 2, 3, 4]);
        // 来源太短：不越界，给全 0
        assert_eq!(resample::<4>(&[0u8; 3], 1, 1, 4, Crop::full(1, 1), 2, 2), vec![0; 16]);
    }

    #[test]
    fn corners_are_transparent() {
        assert_eq!(corner_cov(0, 0, 100, 100, 50.0), 0.0);
        assert_eq!(corner_cov(50, 50, 100, 100, 50.0), 1.0);
        assert!(corner_cov(0, 50, 100, 100, 50.0) > 0.99);
        assert_eq!(corner_cov(0, 0, 100, 100, 0.0), 1.0);
        let mut px = vec![200u8; 4 * 4 * 4];
        apply_alpha(&mut px, 4, 4, 2.0, None);
        assert!(px[3] < 200 && px[(5 * 4) + 3] == 200);
    }

    #[test]
    fn mask_scales_premultiplied() {
        let mut px = vec![200u8, 100, 50, 255, 200, 100, 50, 255];
        apply_alpha(&mut px, 2, 1, 0.0, Some(&[255, 0]));
        assert_eq!(&px[..4], &[200, 100, 50, 255]);
        assert_eq!(&px[4..], &[0, 0, 0, 0]);
    }

    #[test]
    fn premultiply_works() {
        let mut p = vec![255u8, 128, 0, 128, 9, 9, 9, 255];
        premultiply(&mut p);
        assert_eq!(p, vec![128, 64, 0, 128, 9, 9, 9, 255]);
    }

    #[test]
    fn blend_over_with_clip_and_stride() {
        // 4×2 的画面，行宽 20 字节（多 4 字节填充），底色 (100,100,100)
        let mut dst = vec![100u8; 20 * 2];
        // 一块 2×2 贴片，一半在画布左外边：左列不透明红，右列半透明白（预乘 128）
        let px = vec![0, 0, 255, 255, 128, 128, 128, 128, 0, 0, 255, 255, 128, 128, 128, 128];
        let t = Tile { x: -1, y: 0, w: 2, h: 2, px: Arc::new(px) };
        blend(&mut dst, 20, 4, 2, &[t]);
        // 只有贴片的右列落在画布的第 0 列：128 + 100 × 127 / 255 ≈ 178
        assert_eq!(&dst[0..4], &[178, 178, 178, 255]);
        assert_eq!(&dst[20..24], &[178, 178, 178, 255]);
        assert_eq!(&dst[4..8], &[100, 100, 100, 100]);
        // 填充字节不碰
        assert_eq!(dst[16..20], [100, 100, 100, 100]);
        // 完全透明的像素不改画面
        let t = Tile { x: 2, y: 1, w: 1, h: 1, px: Arc::new(vec![0, 0, 0, 0]) };
        blend(&mut dst, 20, 4, 2, &[t]);
        assert_eq!(&dst[28..32], &[100, 100, 100, 100]);
        // 画布太短：什么都不做、不越界
        let mut short = vec![0u8; 10];
        blend(&mut short, 20, 4, 2, &[Tile { x: 0, y: 0, w: 1, h: 1, px: Arc::new(vec![1, 2, 3, 255]) }]);
        assert_eq!(short, vec![0; 10]);
    }
}
