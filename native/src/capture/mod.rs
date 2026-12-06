//! 屏幕信息与像素格式转换；软件兜底流水线用的 I420 采集器在 soft 子模块里（默认不编译）

#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

#[cfg(feature = "software-fallback")]
pub use soft::*;

#[cfg(target_os = "macos")]
pub use mac::main_display_id;

/// 采集目标显示器的物理像素尺寸。采集目标按线程设定（见 `displays::set_capture_target`），
/// 没设过的线程（输入、界面等）拿到的就是主显示器
pub fn native_size() -> (u32, u32) {
    let d = crate::displays::capture_target();
    if d.pw > 0 && d.ph > 0 {
        return (d.pw, d.ph);
    }
    #[cfg(target_os = "macos")]
    return mac::native_size();
    #[cfg(windows)]
    return win::native_size();
    #[allow(unreachable_code)]
    (1920, 1080)
}

/// 根据分辨率上限算出采集尺寸：保持宽高比，宽高取偶数。
/// 上限管的是短边（横屏就是高度，和以前一样）：竖屏按高度封顶的话，手机的虚拟屏 1080×2400 在 1080p 档会被压成 486×1080，糊得没法看
pub fn target_size(native: (u32, u32), max_height: u32) -> (u32, u32) {
    let (nw, nh) = native;
    let short = nw.min(nh).max(1);
    if max_height == 0 || short <= max_height {
        return (nw & !1, nh & !1);
    }
    let (w, h) = ((nw as u64 * max_height as u64 / short as u64) as u32, (nh as u64 * max_height as u64 / short as u64) as u32);
    (w & !1, h & !1)
}

/// 32 位 BGRA 缩放并转成 NV12（Y 平面 + UV 交错平面，BT.601 有限范围）。硬件编码器普遍只收 NV12
#[allow(dead_code)]
pub fn bgra_to_nv12(src: &[u8], sw: usize, sh: usize, stride: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * 3 / 2];
    let (yp, uvp) = out.split_at_mut(dw * dh);
    let xs: Vec<usize> = (0..dw).map(|x| (x * sw / dw).min(sw - 1) * 4).collect();
    // 这一步是纯 CPU 的逐像素运算，2K 画面单线程要十来毫秒，是高帧率时最大的一块耗时。
    // 按行切成几段分给多个核去算（每段从偶数行开始，亮度两行对应色度一行）
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 6);
    let band = (dh / threads + 1) & !1;
    let band = band.max(2);
    let xs = &xs;
    std::thread::scope(|scope| {
        let mut y0 = 0;
        for (ychunk, uvchunk) in yp.chunks_mut(band * dw).zip(uvp.chunks_mut(band / 2 * dw)) {
            let uvchunk: &mut [u8] = uvchunk;
            let start = y0;
            y0 += band;
            scope.spawn(move || {
                for (i, o) in ychunk.chunks_mut(dw).enumerate() {
                    let y = start + i;
                    let row = &src[(y * sh / dh).min(sh - 1) * stride..];
                    for (x, &sx) in xs.iter().enumerate() {
                        let (b, g, r) = (row[sx] as i32, row[sx + 1] as i32, row[sx + 2] as i32);
                        o[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
                    }
                    if y % 2 == 0 {
                        // 每个线程只写自己那一段色度行
                        if let Some(uv) = uvchunk.get_mut(i / 2 * dw..i / 2 * dw + dw) {
                            for cx in 0..dw / 2 {
                                let sx = xs[cx * 2];
                                let (b, g, r) = (row[sx] as i32, row[sx + 1] as i32, row[sx + 2] as i32);
                                uv[cx * 2] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                                uv[cx * 2 + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
                            }
                        }
                    }
                }
            });
        }
    });
    out
}

/// 软件兜底流水线用的采集：输出 I420 帧
#[cfg(feature = "software-fallback")]
mod soft {
    #[allow(unused_imports)]
    use super::*;
    use std::time::Duration;

    /// 一帧 I420：Y 平面 w*h，U、V 平面各 (w/2)*(h/2)，宽高均为偶数
    #[derive(Clone)]
    pub struct Frame {
        pub width: usize,
        pub height: usize,
        pub data: Vec<u8>,
    }

    impl Frame {
        pub fn planes(&self) -> (&[u8], &[u8], &[u8]) {
            let y = self.width * self.height;
            let c = (self.width / 2) * (self.height / 2);
            (&self.data[..y], &self.data[y..y + c], &self.data[y + c..y + 2 * c])
        }
    }

    /// 采集器只在视频线程里创建和使用，不需要跨线程
    pub trait Capturer {
        /// 等下一帧；画面静止时采集源可能不出帧，超时返回 None
        fn next_frame(&mut self, timeout: Duration) -> Option<Frame>;
    }

    /// 按目标尺寸开始采集主显示器
    pub fn open(width: u32, height: u32, fps: u32) -> anyhow::Result<Box<dyn Capturer>> {
        #[cfg(target_os = "macos")]
        return Ok(Box::new(super::mac::MacCapturer::new(width, height, fps)?));
        #[cfg(windows)]
        return Ok(Box::new(super::win::WinCapturer::new(width, height, fps)?));
        #[allow(unreachable_code)]
        {
            let _ = (width, height, fps);
            anyhow::bail!("当前平台暂不支持屏幕采集")
        }
    }

    /// 32 位像素（RGBA 或 BGRA）缩放并转成 I420（BT.601 有限范围，H.264 解码端的默认解释）
    #[allow(dead_code)]
    pub fn rgba_to_i420(src: &[u8], sw: usize, sh: usize, stride: usize, bgra: bool, dw: usize, dh: usize) -> Frame {
        let (ri, bi) = if bgra { (2, 0) } else { (0, 2) };
        let mut data = vec![0u8; dw * dh * 3 / 2];
        let (yp, uv) = data.split_at_mut(dw * dh);
        let (up, vp) = uv.split_at_mut((dw / 2) * (dh / 2));
        let xs: Vec<usize> = (0..dw).map(|x| (x * sw / dw).min(sw - 1) * 4).collect();
        for y in 0..dh {
            let row = &src[(y * sh / dh).min(sh - 1) * stride..];
            let out = &mut yp[y * dw..(y + 1) * dw];
            for (x, &sx) in xs.iter().enumerate() {
                let (r, g, b) = (row[sx + ri] as i32, row[sx + 1] as i32, row[sx + bi] as i32);
                out[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
            }
            if y % 2 == 0 {
                let cy = y / 2;
                for cx in 0..dw / 2 {
                    let sx = xs[cx * 2];
                    let (r, g, b) = (row[sx + ri] as i32, row[sx + 1] as i32, row[sx + bi] as i32);
                    up[cy * (dw / 2) + cx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                    vp[cy * (dw / 2) + cx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
                }
            }
        }
        Frame { width: dw, height: dh, data }
    }

}

// ---------------- HDR → 普通画面 ----------------
//
// 显示器开着 HDR 时，系统给出的原始桌面是 scRGB：线性光、16 位半精度浮点，1.0 代表 80 尼特。
// 普通（SDR）内容在 HDR 桌面上被放在“SDR 内容亮度”那么亮的位置（比如 240 尼特，数值就是 3.0）。
// 换回普通画面：除以这个倍数 → 截到 0–1 → 套 sRGB 曲线 → 8 位。
// 半精度浮点一共只有 65536 种取值，所以把整条换算做成一张表，逐像素只是查表。

/// 半精度浮点（IEEE 754 binary16）转 f32
#[cfg_attr(not(windows), allow(dead_code))]
pub fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let (exp, frac) = (((h >> 10) & 0x1f) as i32, (h & 0x3ff) as f32);
    match exp {
        0 => sign * frac * 2f32.powi(-24),
        31 => if frac == 0.0 { sign * f32::INFINITY } else { f32::NAN },
        _ => sign * (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

/// 生成“半精度浮点的位模式 → 8 位 sRGB”的查找表。`white_nits` 是系统设置里的 SDR 内容亮度
#[cfg_attr(not(windows), allow(dead_code))]
pub fn hdr_lut(white_nits: f32) -> Vec<u8> {
    let scale = (white_nits / 80.0).max(0.1);
    (0..=u16::MAX)
        .map(|h| {
            let v = half_to_f32(h) / scale;
            // 负数（广色域里超出 sRGB 的颜色）和非数都当 0，超过白点的高光截到白
            let v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
            let s = if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
            (s * 255.0 + 0.5) as u8
        })
        .collect()
}

/// 把一帧 scRGB（每像素 8 字节：R、G、B、A 各一个半精度浮点，小端）换成 BGRA
#[cfg_attr(not(windows), allow(dead_code))]
pub fn scrgb_to_bgra(src: &[u8], stride: usize, w: usize, h: usize, lut: &[u8], dst: &mut [u8]) {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 6);
    let band = (h / threads + 1).max(1);
    std::thread::scope(|scope| {
        for (i, chunk) in dst.chunks_mut(band * w * 4).enumerate() {
            scope.spawn(move || {
                for (r, row) in chunk.chunks_mut(w * 4).enumerate() {
                    let s = &src[(i * band + r) * stride..];
                    for x in 0..w {
                        let p = &s[x * 8..x * 8 + 6];
                        let o = &mut row[x * 4..x * 4 + 4];
                        o[0] = lut[u16::from_le_bytes([p[4], p[5]]) as usize];
                        o[1] = lut[u16::from_le_bytes([p[2], p[3]]) as usize];
                        o[2] = lut[u16::from_le_bytes([p[0], p[1]]) as usize];
                        o[3] = 255;
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod hdr_tests {
    use super::*;

    #[test]
    fn half_values() {
        assert_eq!(half_to_f32(0x0000), 0.0);
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0x4000), 2.0);
        assert_eq!(half_to_f32(0x3800), 0.5);
        assert_eq!(half_to_f32(0xBC00), -1.0);
        assert!(half_to_f32(0x7E00).is_nan());
    }

    #[test]
    fn white_point_maps_to_255() {
        // SDR 内容亮度 240 尼特 → 白是 3.0（半精度 0x4200）
        let lut = hdr_lut(240.0);
        assert_eq!(lut[0x4200], 255);
        assert_eq!(lut[0x0000], 0);
        assert_eq!(lut[0xBC00], 0); // 负数
        assert_eq!(lut[0x7E00], 0); // 非数
        assert_eq!(lut[0x4400], 255); // 4.0，超过白点
        // 线性 0.2140 对应 sRGB 中灰 128：在白点 80 尼特时就是 0.2140 本身
        let lut80 = hdr_lut(80.0);
        let mid = (0..=u16::MAX).filter(|h| (half_to_f32(*h) - 0.2140).abs() < 0.0005).map(|h| lut80[h as usize]).next().unwrap();
        assert!((127..=129).contains(&mid), "中灰换算出来是 {mid}");
    }

    #[test]
    fn frame_conversion() {
        // 2x1 的画面：一个白点（3.0, 3.0, 3.0），一个纯红（3.0, 0, 0）
        let px = |r: u16, g: u16, b: u16| [r.to_le_bytes(), g.to_le_bytes(), b.to_le_bytes(), 0x3C00u16.to_le_bytes()].concat();
        let src = [px(0x4200, 0x4200, 0x4200), px(0x4200, 0, 0)].concat();
        let mut dst = vec![0u8; 8];
        scrgb_to_bgra(&src, 16, 2, 1, &hdr_lut(240.0), &mut dst);
        assert_eq!(dst, [255, 255, 255, 255, 0, 0, 255, 255]); // BGRA
    }
}

/// 主显示器能切的分辨率（目前只有 Windows 支持；别的系统返回空）
#[cfg_attr(not(windows), allow(dead_code))]
pub fn modes() -> Vec<(u32, u32)> {
    #[cfg(windows)]
    return win::modes();
    #[cfg(not(windows))]
    Vec::new()
}

/// 主显示器能切的全部分辨率（不截断；见 win.rs 的 all_modes）
#[cfg_attr(not(windows), allow(dead_code))]
pub fn all_modes() -> Vec<(u32, u32)> {
    #[cfg(windows)]
    return win::all_modes();
    #[cfg(not(windows))]
    Vec::new()
}

pub fn set_mode(_w: u32, _h: u32) -> Result<(), String> {
    #[cfg(windows)]
    return win::set_mode(_w, _h);
    #[cfg(not(windows))]
    Err("这个系统暂不支持切换分辨率".into())
}
