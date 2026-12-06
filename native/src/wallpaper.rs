//! 把这台电脑的桌面壁纸传给服务器，控制端“我的设备”里用它做这台设备的大图（比截图清楚，也不会把桌面上开着的东西露出去）。
//!
//! Windows：系统把当前壁纸转存在每个用户的 Themes\\TranscodedWallpaper（一般是 JPEG）。被控端可能以系统服务身份运行，
//! 所以不查注册表，直接在各用户目录里找最近改过的那份。
//! macOS：读当前壁纸需要“自动化”授权（会弹系统提示），这里不做；控制端会退回显示最后一帧画面。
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

#[cfg(not(windows))]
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
                log::info!("没找到桌面壁纸文件（纯色背景或系统没有转存），设备卡片会显示最后一帧画面");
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
