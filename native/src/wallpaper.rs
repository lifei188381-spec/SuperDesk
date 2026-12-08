//! 这台电脑的桌面壁纸：控制端“我的设备”里用它做这台设备的大图（比截图清楚，也不会把桌面上开着的东西露出去）。
//! 不经服务器：远控会话里控制端要一次（控制通道的 {t:"wall"}），本机按设置决定给不给（默认只给同账号的），
//! 给了以后由控制端缓存在它自己那台电脑上。
//!
//! Windows：系统把当前壁纸转存在每个用户的 Themes\\TranscodedWallpaper（一般是 JPEG）。被控端可能以系统服务身份运行，
//! 所以不查注册表，直接在各用户目录里找最近改过的那份。
//! macOS：不去问“壁纸文件是哪个”（问访达要“自动化”授权、会弹系统提示；NSWorkspace 给的路径在轮换文件夹、动态壁纸、
//! 视频壁纸时不是一张图），而是把系统画壁纸的那个窗口截下来：它在桌面图标的下面，是单独的一层，截到的只有壁纸本身，
//! 没有图标、小组件和任何开着的窗口。用的是被控端本来就有的录屏权限，不多要授权。要 macOS 14 及以上。
use crate::config::Config;
use std::path::PathBuf;

#[cfg(windows)]
fn find() -> Option<PathBuf> {
    let users = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()) + "\\Users";
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    let mut consider = |p: PathBuf| {
        if let Ok(t) = std::fs::metadata(&p).and_then(|m| m.modified()) {
            if best.as_ref().map_or(true, |b| t > b.0) {
                best = Some((t, p));
            }
        }
    };
    if let Ok(rd) = std::fs::read_dir(users) {
        for e in rd.flatten() {
            consider(e.path().join("AppData\\Roaming\\Microsoft\\Windows\\Themes\\TranscodedWallpaper"));
        }
    }
    // 有的系统没有转存的那份（或很久没更新）：再看各用户注册表里登记的壁纸文件（HKEY_USERS\<用户>\Control Panel\Desktop\WallPaper）
    let hku = winreg::RegKey::predef(winreg::enums::HKEY_USERS);
    for sid in hku.enum_keys().flatten().filter(|k| k.starts_with("S-1-5-21-") && !k.ends_with("_Classes")) {
        if let Ok(v) = hku.open_subkey(format!("{sid}\\Control Panel\\Desktop")).and_then(|k| k.get_value::<String, _>("WallPaper")) {
            if !v.trim().is_empty() {
                consider(PathBuf::from(v.trim()));
            }
        }
    }
    best.map(|b| b.1)
}

/// macOS：截壁纸窗口，存成配置目录里的 wallpaper.jpg。
/// 壁纸窗口：桌面层（层号是很大的负数）里名字以 Wallpaper / Desktop Picture 开头的那个——新系统属于 WindowManager，
/// 老系统属于程序坞（名字后面还带一串编号）。接着几块屏时每块屏一个，取最大的
#[cfg(target_os = "macos")]
fn find() -> Option<PathBuf> {
    use screencapturekit::screenshot_manager::{CGImageExt, ImageFormat, SCScreenshotManager};
    use screencapturekit::shareable_content::SCShareableContent;
    use screencapturekit::stream::{configuration::SCStreamConfiguration, content_filter::SCContentFilter};
    // 后台进程没建过图形连接时，截图接口会直接断言崩溃；先问一次主屏把连接建起来
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
    }
    unsafe { CGMainDisplayID() };
    let content = match SCShareableContent::create().with_exclude_desktop_windows(false).with_on_screen_windows_only(true).get() {
        Ok(c) => c,
        Err(e) => {
            log::info!("取桌面壁纸：读不到窗口列表（{e:?}），多半是还没有录屏权限");
            return None;
        }
    };
    let windows = content.windows();
    let wall = windows
        .iter()
        .filter(|w| w.window_layer() < -1_000_000)
        .filter(|w| w.title().is_some_and(|t| t.starts_with("Wallpaper") || t.starts_with("Desktop Picture")))
        .max_by(|a, b| {
            let area = |w: &&screencapturekit::shareable_content::SCWindow| w.frame().size.width * w.frame().size.height;
            area(a).partial_cmp(&area(b)).unwrap_or(std::cmp::Ordering::Equal)
        });
    let Some(wall) = wall else {
        log::info!("取桌面壁纸：桌面层里没找到壁纸窗口");
        return None;
    };
    let f = wall.frame().size;
    let f = (f.width as f64, f.height as f64);
    if f.0 < 320.0 || f.1 < 200.0 {
        return None;
    }
    // 窗口大小是“点”：高分屏按 2 倍取，再封顶到宽 2560（设备卡片上用不着更大的，文件也小）
    let scale = (2560.0 / f.0).min(2.0);
    let (w, h) = ((f.0 * scale).round() as u32 & !1, (f.1 * scale).round() as u32 & !1);
    let filter = match SCContentFilter::create().with_window(wall).build() {
        Ok(x) => x,
        Err(e) => {
            log::info!("取桌面壁纸：建不了截图过滤器（{e:?}）");
            return None;
        }
    };
    let config = SCStreamConfiguration::new().with_width(w).with_height(h).with_shows_cursor(false);
    let image = match SCScreenshotManager::capture_image(&filter, &config) {
        Ok(i) => i,
        Err(e) => {
            log::info!("取桌面壁纸：截壁纸窗口失败（{e:?}；要 macOS 14 及以上和录屏权限）");
            return None;
        }
    };
    let out = crate::config::path().with_file_name("wallpaper.jpg");
    match image.save(&out.to_string_lossy(), ImageFormat::Jpeg(0.85)) {
        Ok(()) => Some(out),
        Err(e) => {
            log::info!("取桌面壁纸：存不下来（{e:?}）");
            None
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn find() -> Option<PathBuf> {
    None
}

/// 控制端这边的缓存：连过的设备的壁纸（已经缩成小图的 data:image/… 文本），一台设备一个文件。
/// 放在当前用户自己的缓存目录里（Windows 上配置在全机共享目录，普通用户不一定能写）。设备码可以是 `设备码@站点`
pub fn cache_file(device: &str) -> Option<PathBuf> {
    if !crate::sites::valid_key(device) && !(device.len() == 9 && device.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let name: String = device.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    let dir = dirs::cache_dir().map(|d| d.join("SuperDesk")).unwrap_or_else(|| crate::config::effective_path().with_file_name("cache")).join("wallcache");
    Some(dir.join(format!("{name}.wall")))
}

/// 远控窗口收齐了对方发来的壁纸、缩成小图后报上来：存进缓存
pub fn cache_put(device: &str, data: &str) -> Result<(), String> {
    if !data.starts_with("data:image/jpeg;base64,") && !data.starts_with("data:image/png;base64,") || data.len() > 900 * 1024 {
        return Err("图片不对".into());
    }
    let f = cache_file(device).ok_or("设备码不对")?;
    std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&f, data).map_err(|e| e.to_string())
}

/// 设置里的“桌面壁纸给谁”：account = 只给同账号的控制端（默认），all = 凭验证码 / 固定密码连进来的也给，off = 都不给
pub fn share_mode(cfg: &Config) -> &'static str {
    match cfg.wall_share.as_str() {
        "all" => "all",
        "off" => "off",
        _ => "account",
    }
}

/// 会话里控制端来要壁纸：按设置把关，给的话返回（图片内容, 类型）。`guest`：对方不是同账号的
pub fn for_session(guest: bool) -> Result<(Vec<u8>, &'static str), String> {
    let cfg = crate::config::read();
    match share_mode(&cfg) {
        "off" => return Err("这台设备设置了不提供桌面壁纸".into()),
        "account" if guest => return Err("这台设备的桌面壁纸只给同账号的控制端".into()),
        _ => {}
    }
    let p = find().ok_or("没取到桌面壁纸")?;
    let bytes = std::fs::read(&p).map_err(|e| e.to_string())?;
    let mime = if bytes.starts_with(&[0xff, 0xd8]) {
        "image/jpeg"
    } else if bytes.starts_with(&[0x89, 0x50]) {
        "image/png"
    } else {
        return Err("桌面壁纸不是 JPEG / PNG".into());
    };
    if bytes.len() < 1000 || bytes.len() >= 8 * 1024 * 1024 {
        return Err("桌面壁纸太大或是空的".into());
    }
    Ok((bytes, mime))
}

#[cfg(test)]
mod share_tests {
    #[test]
    fn default_is_account_only() {
        let mut c = crate::config::Config::default();
        assert_eq!(super::share_mode(&c), "account");
        for (v, want) in [("all", "all"), ("off", "off"), ("account", "account"), ("乱写", "account")] {
            c.wall_share = v.into();
            assert_eq!(super::share_mode(&c), want);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    // 要录屏权限、会真的截一张：平时不跑，手动 cargo test wallpaper -- --ignored --nocapture
    #[test]
    #[ignore]
    fn mac_capture() {
        let p = super::find().expect("没截到壁纸");
        let b = std::fs::read(&p).unwrap();
        assert!(b.starts_with(&[0xff, 0xd8]), "不是 JPEG");
        println!("壁纸：{}（{} KB）", p.display(), b.len() / 1024);
    }
}
