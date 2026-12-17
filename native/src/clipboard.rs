//! 系统剪贴板的读写（文字、图片、文件清单），被控端和控制端共用。
//!
//! 图片在两端之间一律用 PNG 传；文件只传清单（路径、名字、大小），真要粘贴时再用文件传输引擎去取。
//! 这里的函数都是阻塞的，异步代码里请放进 spawn_blocking。
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

/// 图片（PNG 编码后）最大多少字节
pub const MAX_IMAGE: usize = 20 * 1024 * 1024;
/// 文字最多多少字节
pub const MAX_TEXT: usize = 1024 * 1024;
/// 图片最大边长（防止解出一张超大图把内存撑爆）
const MAX_SIDE: usize = 16384;

pub enum Content {
    Empty,
    Text(String),
    /// PNG 数据、宽、高
    Image(Vec<u8>, u32, u32),
    Files(Vec<PathBuf>),
}

impl Content {
    /// 内容指纹：用来认出“这就是刚从对面同步过来的那一份”，避免来回打转
    pub fn hash(&self) -> u64 {
        let mut h = DefaultHasher::new();
        match self {
            Content::Empty => 0u8.hash(&mut h),
            Content::Text(s) => (1u8, s).hash(&mut h),
            Content::Image(p, _, _) => (2u8, p).hash(&mut h),
            Content::Files(f) => (3u8, f).hash(&mut h),
        }
        h.finish()
    }
}

pub fn text_hash(s: &str) -> u64 {
    Content::Text(s.to_string()).hash()
}

/// 剪贴板的“变更计数”：内容一变它就变，读它几乎不花时间。拿不到（不支持的系统）时返回 None
pub fn change_count() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        mac::change_count()
    }
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn GetClipboardSequenceNumber() -> u32;
        }
        // Windows 2000 起就有，Windows 7 也能用
        Some(unsafe { GetClipboardSequenceNumber() } as u64)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void};
    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
    }
    /// [[NSPasteboard generalPasteboard] changeCount]
    pub fn change_count() -> Option<u64> {
        unsafe {
            let send: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let cls = objc_getClass(c"NSPasteboard".as_ptr());
            if cls.is_null() {
                return None;
            }
            let pb = send(cls, sel_registerName(c"generalPasteboard".as_ptr()));
            if pb.is_null() {
                return None;
            }
            let count: unsafe extern "C" fn(*mut c_void, *mut c_void) -> isize = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            Some(count(pb, sel_registerName(c"changeCount".as_ptr())) as u64)
        }
    }
}

fn board() -> Result<arboard::Clipboard, String> {
    arboard::Clipboard::new().map_err(|e| format!("打不开剪贴板：{e}"))
}

fn is_readable(p: &std::path::Path) -> bool {
    if p.is_dir() {
        std::fs::read_dir(p).is_ok()
    } else {
        std::fs::File::open(p).is_ok()
    }
}

/// 读出剪贴板里现在是什么。优先级：文件 > 文字 > 图片
/// （从 Office 里复制文字时剪贴板里往往也附带一张图片，这时要的是文字；在访达 / 资源管理器里复制文件时也会附带图标和文件名）
pub fn read() -> Content {
    let Ok(mut c) = board() else { return Content::Empty };
    if let Ok(files) = c.get().file_list() {
        if !files.is_empty() {
            let readable: Vec<PathBuf> = files.into_iter().filter(|p| is_readable(p)).collect();
            if !readable.is_empty() {
                return Content::Files(readable);
            }
            // 剪贴板里有文件路径但本程序无权读取（如 macOS 微信/QQ 沙盒 ~/Library/Containers/... 里的图片临时文件）：
            // 直接回退从剪贴板内存读图片，避免塞进文件传输队列刷出一堆“打不开”失败记录
            if let Some(Ok((png, w, h))) = read_image() {
                return Content::Image(png, w, h);
            }
            return Content::Empty;
        }
    }
    if let Ok(s) = c.get_text() {
        if !s.is_empty() {
            let mut s = s;
            if s.len() > MAX_TEXT {
                let mut end = MAX_TEXT;
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                s.truncate(end);
            }
            return Content::Text(s);
        }
    }
    match read_image() {
        Some(Ok((png, w, h))) => Content::Image(png, w, h),
        Some(Err(e)) => {
            log::info!("剪贴板里的图片没有同步：{e}");
            Content::Empty
        }
        None => Content::Empty,
    }
}

/// 读剪贴板里的图片并编码成 PNG。没有图片返回 None；有但太大 / 编码失败返回 Err
pub fn read_image() -> Option<Result<(Vec<u8>, u32, u32), String>> {
    let mut c = board().ok()?;
    let img = c.get_image().ok()?;
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return None;
    }
    if w > MAX_SIDE || h > MAX_SIDE {
        return Some(Err(format!("图片太大（{w}×{h}）")));
    }
    Some(encode_png(&img.bytes, w as u32, h as u32).and_then(|png| {
        if png.len() > MAX_IMAGE {
            Err(format!("图片压缩后有 {} MB，超过 {} MB 的上限", png.len() / 1048576, MAX_IMAGE / 1048576))
        } else {
            Ok((png, w as u32, h as u32))
        }
    }))
}

pub fn encode_png(rgba: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut wr = enc.write_header().map_err(|e| format!("PNG 编码失败：{e}"))?;
        wr.write_image_data(rgba).map_err(|e| format!("PNG 编码失败：{e}"))?;
    }
    Ok(out)
}

/// PNG → RGBA 像素、宽、高
pub fn decode_png(data: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let mut dec = png::Decoder::new_with_limits(std::io::Cursor::new(data), png::Limits { bytes: MAX_SIDE * MAX_SIDE });
    dec.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut rd = dec.read_info().map_err(|e| format!("图片解不开：{e}"))?;
    let size = rd.output_buffer_size().ok_or("图片太大")?;
    let mut buf = vec![0u8; size];
    let info = rd.next_frame(&mut buf).map_err(|e| format!("图片解不开：{e}"))?;
    let (w, h) = (info.width, info.height);
    if w as usize > MAX_SIDE || h as usize > MAX_SIDE {
        return Err(format!("图片太大（{w}×{h}）"));
    }
    buf.truncate(info.buffer_size());
    let n = (w * h) as usize;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks_exact(3).take(n).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.chunks_exact(2).take(n).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Grayscale => buf.iter().take(n).flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err("不支持的图片格式".into()),
    };
    if rgba.len() < n * 4 {
        return Err("图片数据不完整".into());
    }
    Ok((rgba, w, h))
}

pub fn set_text(s: &str) -> Result<(), String> {
    board()?.set_text(s.to_string()).map_err(|e| format!("写剪贴板失败：{e}"))
}

pub fn set_png(png: &[u8]) -> Result<(), String> {
    let (rgba, w, h) = decode_png(png)?;
    let img = arboard::ImageData { width: w as usize, height: h as usize, bytes: rgba.into() };
    board()?.set_image(img).map_err(|e| format!("写剪贴板失败：{e}"))
}

pub fn set_files(paths: &[PathBuf]) -> Result<(), String> {
    board()?.set().file_list(paths).map_err(|e| format!("写剪贴板失败：{e}"))
}

/// 文件清单：每一项的完整路径、名字、是不是文件夹、大小
pub fn manifest(files: &[PathBuf]) -> Vec<serde_json::Value> {
    files
        .iter()
        .take(500)
        .map(|p| {
            let md = std::fs::metadata(p).ok();
            let dir = md.as_ref().is_some_and(|m| m.is_dir());
            serde_json::json!({
                "path": p.to_string_lossy(),
                "name": p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| p.to_string_lossy().to_string()),
                "dir": dir,
                "size": if dir { 0 } else { md.map(|m| m.len()).unwrap_or(0) },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_来回编解码() {
        let rgba: Vec<u8> = (0..4 * 3 * 2).map(|i| i as u8 * 7).collect();
        let png = encode_png(&rgba, 3, 2).unwrap();
        let (back, w, h) = decode_png(&png).unwrap();
        assert_eq!((w, h), (3, 2));
        assert_eq!(back, rgba);
    }
}
