//! 人像遮罩的后处理（docs/compositor.md 第 4 节）：系统的人像分割每帧给一张低分辨率的灰度图（255 = 人），
//! 直接用会有两个毛病：边缘一格一格的硬边，和帧与帧之间轮廓抖动（头发、肩膀边上一闪一闪）。
//! 这里做三步：小范围模糊把边缘羽化 → 和上一帧按比例混合压住抖动 → 再用平滑阶梯把中间灰的一段拉开，
//! 免得模糊和混合把整个人变成半透明。纯 CPU、和平台无关，可以在 Linux 上测
#[derive(Default)]
pub struct Smoother {
    prev: Vec<f32>,
    size: (u32, u32),
}

/// 新一帧占多少（其余是上一帧）。0.5：动作快时轮廓大约晚一两帧跟上，但边缘基本不抖
const KEEP_NEW: f32 = 0.5;
/// 平滑阶梯的两端：低于 LO 当背景、高于 HI 当人，中间平滑过渡
const LO: f32 = 0.25;
const HI: f32 = 0.75;

impl Smoother {
    /// 换摄像头、分辨率变了：从头开始，不和旧的混
    pub fn reset(&mut self) {
        self.prev.clear();
        self.size = (0, 0);
    }

    /// 处理一帧遮罩（w×h，每像素 1 字节），返回同尺寸的结果
    pub fn push(&mut self, mask: &[u8], w: u32, h: u32) -> Vec<u8> {
        let n = (w * h) as usize;
        if w == 0 || h == 0 || mask.len() < n {
            return vec![0; n];
        }
        let r = (w.max(h) / 160).max(1) as usize;
        let cur = box_blur(&mask[..n], w as usize, h as usize, r);
        if self.size != (w, h) || self.prev.len() != n {
            self.prev = cur;
            self.size = (w, h);
        } else {
            for (p, c) in self.prev.iter_mut().zip(cur) {
                *p = *p * (1.0 - KEEP_NEW) + c * KEEP_NEW;
            }
        }
        self.prev
            .iter()
            .map(|v| {
                let t = ((v / 255.0 - LO) / (HI - LO)).clamp(0.0, 1.0);
                (t * t * (3.0 - 2.0 * t) * 255.0 + 0.5) as u8
            })
            .collect()
    }
}

/// 可分离的方框模糊（半径 r），边上按实际覆盖的像素数平均
fn box_blur(src: &[u8], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut tmp = vec![0f32; w * h];
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        for x in 0..w {
            let (a, b) = (x.saturating_sub(r), (x + r + 1).min(w));
            let s: u32 = row[a..b].iter().map(|&v| v as u32).sum();
            tmp[y * w + x] = s as f32 / (b - a) as f32;
        }
    }
    let mut out = vec![0f32; w * h];
    for x in 0..w {
        for y in 0..h {
            let (a, b) = (y.saturating_sub(r), (y + r + 1).min(h));
            let s: f32 = (a..b).map(|yy| tmp[yy * w + x]).sum();
            out[y * w + x] = s / (b - a) as f32;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solid_stays_solid() {
        let mut s = Smoother::default();
        assert!(s.push(&[255; 64], 8, 8).iter().all(|&v| v == 255));
        let mut s = Smoother::default();
        assert!(s.push(&[0; 64], 8, 8).iter().all(|&v| v == 0));
    }

    #[test]
    fn edge_is_feathered_but_core_kept() {
        // 左半是人，右半是背景
        let w = 16;
        let m: Vec<u8> = (0..w * w).map(|i| if i % w < w / 2 { 255 } else { 0 }).collect();
        let out = Smoother::default().push(&m, w as u32, w as u32);
        let row = &out[4 * w..5 * w];
        assert_eq!(row[0], 255);
        assert_eq!(row[w - 1], 0);
        assert!(row.windows(2).all(|p| p[0] >= p[1]));
    }

    #[test]
    fn flicker_is_damped() {
        let mut s = Smoother::default();
        s.push(&[255; 16], 4, 4);
        // 突然一帧全是背景（分割抖了一下）：混合后不会一下子全变透明
        let out = s.push(&[0; 16], 4, 4);
        assert!(out.iter().all(|&v| v > 64));
        // 一直是背景：几帧之内就跟上
        for _ in 0..4 {
            s.push(&[0; 16], 4, 4);
        }
        assert!(s.push(&[0; 16], 4, 4).iter().all(|&v| v == 0));
    }

    #[test]
    fn size_change_resets() {
        let mut s = Smoother::default();
        s.push(&[255; 16], 4, 4);
        assert!(s.push(&[0; 4], 2, 2).iter().all(|&v| v == 0));
        // 遮罩数据不够长：不越界
        assert_eq!(s.push(&[0; 3], 2, 2), vec![0; 4]);
    }
}
