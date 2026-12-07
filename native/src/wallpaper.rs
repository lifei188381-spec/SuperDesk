//! 把这台电脑的桌面壁纸传给服务器，控制端“我的设备”里用它做这台设备的大图（比截图清楚，也不会把桌面上开着的东西露出去）。
//!
//! Windows：系统把当前壁纸转存在每个用户的 Themes\\TranscodedWallpaper（一般是 JPEG）。被控端可能以系统服务身份运行，
//! 所以不查注册表，直接在各用户目录里找最近改过的那份。
//! macOS：不去问“壁纸文件是哪个”（问访达要“自动化”授权、会弹系统提示；NSWorkspace 给的路径在轮换文件夹、动态壁纸、
//! 视频壁纸时不是一张图），而是把系统画壁纸的那个窗口截下来：它在桌面图标的下面，是单独的一层，截到的只有壁纸本身，
//! 没有图标、小组件和任何开着的窗口。用的是被控端本来就有的录屏权限，不多要授权。要 macOS 14 及以上。
use crate::config::Config;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::Duration;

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

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 被控端启动后调用：先等半分钟，之后每 30 分钟看一次，壁纸换了（或还没传过）就上传
pub fn spawn(cfg: &Config) {
    let (server, id, secret) = (cfg.server.clone(), cfg.id.clone(), cfg.secret.clone());
    std::thread::spawn(move || {
        let mark = crate::config::path().with_file_name("wallpaper.sent");
        std::thread::sleep(Duration::from_secs(30));
        loop {
            let mut failed = false;
            let found = find();
            if found.is_none() {
                log::info!("没取到桌面壁纸（Windows：纯色背景或系统没有转存；macOS：见上一条），设备卡片会显示最后一帧画面");
            }
            if let Some(p) = found {
                if let Ok(bytes) = std::fs::read(&p) {
                    let ok_type = bytes.starts_with(&[0xff, 0xd8]) || bytes.starts_with(&[0x89, 0x50]);
                    if !ok_type || bytes.len() >= 8 * 1024 * 1024 {
                        log::info!("桌面壁纸 {} 不能用（{} KB，{}）", p.display(), bytes.len() / 1024, if ok_type { "太大" } else { "不是 JPEG/PNG" });
                    }
                    let sum = hex(&Sha256::digest(&bytes));
                    // 标记里连服务器地址一起记：换了服务器要重新传
                    let want = format!("{server}|{sum}");
                    if ok_type && bytes.len() < 8 * 1024 * 1024 && std::fs::read_to_string(&mark).unwrap_or_default() != want {
                        // 借同内网的桥上线的设备自己连不到服务器，要经桥去传（和自动更新一样）；以前没走桥，这类设备一直传不上壁纸
                        let eff = crate::signaling::effective_server();
                        let via = if eff.is_empty() { server.as_str() } else { eff.as_str() };
                        let url = format!("{}/api/wallpaper", crate::update::http_base(via));
                        let r = ureq::AgentBuilder::new().timeout(Duration::from_secs(60)).build()
                            .post(&url).set("X-Device", &id).set("X-Secret", &secret).set("Content-Type", "application/octet-stream").send_bytes(&bytes);
                        match r {
                            Ok(_) => {
                                log::info!("桌面壁纸已上传（{} KB）", bytes.len() / 1024);
                                let _ = std::fs::write(&mark, want);
                            }
                            Err(e) => {
                                log::info!("上传桌面壁纸失败（经 {via}）：{e}");
                                failed = true;
                            }
                        }
                    }
                }
            }
            // 传失败了 5 分钟后再试，成功或没变化就半小时看一次
            std::thread::sleep(Duration::from_secs(if failed { 300 } else { 1800 }));
        }
    });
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
