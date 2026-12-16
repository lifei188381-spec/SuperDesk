//! 图片图层：主讲人传上来的 PNG / JPEG（服务器限 240KB、每次共享最多 16 张）解成预乘的 BGRA。
//! 解压后的大小也要限：小文件可以解出极大的图（压缩炸弹），所以 PNG 按字节数限、解完再按长边缩到 MAX_SIDE 以内
use super::raster::{premultiply, resample, Crop};

/// 解码后保留的最长边。图片图层最大也就铺满画布（1080p 共享时宽 1920），再大没有意义，只占内存
pub const MAX_SIDE: u32 = 2048;
/// 解码时允许的最多像素（超过直接不要）
const MAX_PIXELS: usize = 4096 * 4096;

/// 一张解好的图：预乘 BGRA
#[derive(Debug)]
pub struct Image {
    pub px: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

impl Image {
    pub fn aspect(&self) -> f64 {
        self.w as f64 / self.h.max(1) as f64
    }
}

pub fn decode(bytes: &[u8]) -> Result<Image, String> {
    let (px, w, h) = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        decode_png(bytes)?
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        decode_jpeg(bytes)?
    } else {
        return Err("只认 PNG、JPEG".into());
    };
    let (w, h) = (w as u32, h as u32);
    // 太大就缩：预乘以后再缩，透明边缘不带杂色
    let long = w.max(h);
    if long > MAX_SIDE {
        let k = MAX_SIDE as f64 / long as f64;
        let (tw, th) = (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1));
        let px = resample::<4>(&px, w, h, w as usize * 4, Crop::full(w, h), tw, th);
        return Ok(Image { px, w: tw, h: th });
    }
    Ok(Image { px, w, h })
}

fn decode_png(bytes: &[u8]) -> Result<(Vec<u8>, usize, usize), String> {
    let mut dec = png::Decoder::new_with_limits(std::io::Cursor::new(bytes), png::Limits { bytes: MAX_PIXELS * 4 });
    dec.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = dec.read_info().map_err(|e| format!("PNG 解不开：{e}"))?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("PNG 太大")?];
    let info = r.next_frame(&mut buf).map_err(|e| format!("PNG 解不开：{e}"))?;
    let (w, h) = (info.width as usize, info.height as usize);
    if w == 0 || h == 0 || w * h > MAX_PIXELS {
        return Err(format!("图片尺寸不行（{w}×{h}）"));
    }
    let ch = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        png::ColorType::Indexed => return Err("不支持的 PNG 格式".into()),
    };
    if buf.len() < w * h * ch {
        return Err("PNG 数据不完整".into());
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for p in buf[..w * h * ch].chunks_exact(ch) {
        let (r, g, b) = if ch >= 3 { (p[0], p[1], p[2]) } else { (p[0], p[0], p[0]) };
        let a = match ch {
            4 => p[3],
            2 => p[1],
            _ => 255,
        };
        out.extend_from_slice(&[b, g, r, a]);
    }
    premultiply(&mut out);
    Ok((out, w, h))
}

fn decode_jpeg(bytes: &[u8]) -> Result<(Vec<u8>, usize, usize), String> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA).set_max_width(8192).set_max_height(8192);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(bytes), opts);
    let mut px = dec.decode().map_err(|e| format!("JPEG 解不开：{e:?}"))?;
    let (w, h) = dec.dimensions().ok_or("JPEG 没有尺寸")?;
    if w == 0 || h == 0 || w * h > MAX_PIXELS || px.len() < w * h * 4 {
        return Err(format!("图片尺寸不行（{w}×{h}）"));
    }
    for a in px.iter_mut().skip(3).step_by(4) {
        *a = 255;
    }
    Ok((px, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes(w: u32, h: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut e = png::Encoder::new(&mut out, w, h);
            e.set_color(color);
            e.set_depth(png::BitDepth::Eight);
            let mut wr = e.write_header().unwrap();
            wr.write_image_data(data).unwrap();
        }
        out
    }

    #[test]
    fn png_rgba_is_premultiplied_bgra() {
        let b = png_bytes(2, 1, png::ColorType::Rgba, &[255, 0, 0, 255, 0, 0, 255, 128]);
        let im = decode(&b).unwrap();
        assert_eq!((im.w, im.h), (2, 1));
        assert_eq!(im.px, vec![0, 0, 255, 255, 128, 0, 0, 128]);
    }

    #[test]
    fn png_gray_and_rgb() {
        let im = decode(&png_bytes(1, 1, png::ColorType::Grayscale, &[77])).unwrap();
        assert_eq!(im.px, vec![77, 77, 77, 255]);
        let im = decode(&png_bytes(1, 1, png::ColorType::Rgb, &[1, 2, 3])).unwrap();
        assert_eq!(im.px, vec![3, 2, 1, 255]);
    }

    #[test]
    fn big_png_is_shrunk() {
        let (w, h) = (4096u32, 64u32);
        let im = decode(&png_bytes(w, h, png::ColorType::Grayscale, &vec![200; (w * h) as usize])).unwrap();
        assert_eq!((im.w, im.h), (MAX_SIDE, 32));
        assert!(im.px.chunks(4).all(|p| p == [200, 200, 200, 255]));
    }

    #[test]
    fn junk_is_rejected() {
        assert!(decode(b"GIF89a").is_err());
        assert!(decode(&[0x89, b'P', b'N', b'G', 0, 0]).is_err());
        assert!(decode(&[0xff, 0xd8, 0xff, 0x00]).is_err());
    }
}
