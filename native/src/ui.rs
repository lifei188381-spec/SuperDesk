//! 界面（Tauri，使用系统自带的网页内核，不打包浏览器）：
//! 主窗口显示设备码、在线状态和设置；“控制台”窗口直接打开服务器上的网页控制端。
use crate::{config, status, update};
use serde_json::{json, Value};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

/// Windows 上 WebView2（Edge 内核）的启动参数：wry 默认关掉的三项照旧关掉。
/// 不要加 WebRtcAllowH265Receive：0.12.71 加过，WebView2 报能收 H.265，可真收到 H.265 画面渲染进程就崩，窗口变成浏览器错误页。
/// 同一个数据目录下所有窗口的启动参数必须完全一样，不然后建的窗口建不出来，所以每个窗口都要带上这一串。Mac 上不起作用
const WV2_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";

type R<T> = Result<T, String>;
fn es(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

/// 这台机器上被控端装好了没有；needs_move 表示程序还在安装盘 / 下载位置里，要先拖进“应用程序”
fn install_state() -> (bool, bool) {
    #[cfg(windows)]
    return (crate::setup_win::is_installed(), false);
    #[cfg(target_os = "macos")]
    {
        let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        let needs_move = exe.contains("/AppTranslocation/") || exe.starts_with("/Volumes/SuperDesk/") || exe.starts_with("/Volumes/SuperDesk ");
        let want = crate::service::mac::agent_program().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        let installed = crate::service::mac::installed_program().is_some_and(|p| p == want);
        return (installed, needs_move);
    }
    #[allow(unreachable_code)]
    (false, false)
}

#[tauri::command]
fn get_state() -> Value {
    let cfg = config::read();
    let (installed, needs_move) = install_state();
    let mut st = status::read();
    // 状态文件超过 15 分钟没动且不在线：多半是被控端已经不在了
    if !installed {
        st = json!({ "state": "stopped", "message": "", "sessions": 0 });
    }
    // 写状态文件的那个被控端进程已经不在了（被杀毒软件杀掉、崩了）：文件里的“在线”是过时的
    if let Some(pid) = st["pid"].as_u64() {
        if !pid_alive(pid as u32) {
            st = json!({ "state": "stopped", "message": "被控端程序没有在运行（可能被安全软件拦截或结束了）", "sessions": 0 });
        }
    }
    // 授权状态以被控端自己看到的为准；它没在运行时用界面查到的（两者在系统里算同一个应用）
    #[cfg(target_os = "macos")]
    let perms = if st["perms"].is_object() {
        st["perms"].clone()
    } else {
        let (screen, access) = crate::perms::status();
        json!({ "screen": screen, "access": access })
    };
    #[cfg(not(target_os = "macos"))]
    let perms = Value::Null;
    // 本机在当桥时：同内网的电脑用这个地址就能打开下载页（请求由本机原样转给服务器）
    let lan_get = match st["bridge"].as_u64() {
        Some(port) if port > 0 => if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|i| match i.addr {
                if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() && crate::netdiag::is_private(std::net::IpAddr::V4(v4.ip)) => Some(v4.ip),
                _ => None,
            })
            // 198.18 段是代理软件的虚拟网卡，别人连不到
            .find(|ip| ip.octets()[0] != 198)
            .map(|ip| format!("http://{ip}:{port}/get.html"))
            .unwrap_or_default(),
        _ => String::new(),
    };
    json!({
        "version": update::VERSION,
        "lanGet": lan_get,
        "platform": if cfg!(windows) { "windows" } else { "macos" },
        "id": cfg.id, "name": cfg.name, "server": cfg.server, "keySet": !cfg.key.is_empty(),
        "fp": crate::identity::fingerprint(&cfg.sk).unwrap_or_default(),
        "tunnelPolicy": crate::consent::policy(&cfg),
        "termPolicy": crate::perm::word(crate::perm::term_on(&cfg)),
        "privacyPolicy": crate::session::privacy_policy(&cfg),
        "privacyMode": crate::session::privacy_look(&cfg, false).0,
        "privacyBlock": cfg.privacy_block,
        "privacyAuto": cfg.privacy_auto,
        "privacyText": cfg.privacy_text,
        "privacyImage": crate::overlay::privacy_image().is_some(),
        "lockConnect": cfg.lock_on_connect,
        "indicator": !cfg.hide_indicator,
        "ask": !cfg.no_ask,
        "askOk": crate::ask::supported(),
        "wallShare": crate::wallpaper::share_mode(&cfg),
        "muteLocal": cfg.mute_local,
        // 远控用虚拟屏时摘掉物理屏：只有装得了虚拟屏驱动的 Windows（不含 Windows 7 兼容版）有这个功能
        "blankOk": cfg!(all(windows, not(feature = "win7"))),
        "blankPhysical": cfg.blank_physical,
        // 显示设置被别的程序改了（不是本机的人在系统设置里改的）：首页提示恢复 / 保留
        "displayChanged": crate::vdisplay::guard_changed().map(|(from, to)| json!({ "from": from, "to": to })),
        "lockDisconnect": cfg.lock_on_disconnect,
        "controlMode": status::control_mode_ui(),
        "access": { "mode": crate::access::mode(&cfg), "fixed": !cfg.access_hash.is_empty(), "code": st["access"]["code"].as_str().unwrap_or_default() },
        "installed": installed, "needsMove": needs_move,
        "perms": perms, "status": st,
    })
}

fn console_url() -> R<String> {
    let cfg = config::read();
    if cfg.server.is_empty() {
        return Err("还没有设置服务器地址".into());
    }
    Ok(format!("{}/?self={}", update::http_base(&cfg.server), cfg.id))
}

#[tauri::command]
async fn open_console(app: tauri::AppHandle) -> R<()> {
    let url = console_url()?;
    if let Some(w) = app.get_webview_window("console") {
        let _ = w.set_focus();
        return Ok(());
    }
    WebviewWindowBuilder::new(&app, "console", WebviewUrl::External(url.parse().map_err(es)?))
        .additional_browser_args(WV2_ARGS)
        .title("SuperDesk 控制台")
        .inner_size(1280.0, 820.0)
        .min_inner_size(640.0, 420.0)
        .build()
        .map_err(es)?;
    Ok(())
}

#[tauri::command]
fn open_browser() -> R<()> {
    let url = console_url()?;
    #[cfg(target_os = "macos")]
    std::process::Command::new("open").arg(&url).spawn().map_err(es)?;
    #[cfg(windows)]
    std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", &url]).spawn().map_err(es)?;
    Ok(())
}

#[tauri::command]
async fn latest_version() -> R<Value> {
    let server = config::read().server;
    tauri::async_runtime::spawn_blocking(move || update::fetch_manifest(&server))
        .await
        .map_err(es)?
        .map(|m| json!({ "version": m["version"], "newer": m["version"].as_str().is_some_and(|v| update::newer(v, update::VERSION)) }))
        .map_err(es)
}

#[tauri::command]
async fn save_settings(server: String, key: String, name: String) -> R<()> {
    let server = server.trim().trim_end_matches('/').to_string();
    if !(server.starts_with("ws://") || server.starts_with("wss://")) {
        return Err("服务器地址要以 ws:// 或 wss:// 开头，例如 ws://example.com:8765".into());
    }
    let (name, key) = (name.trim().to_string(), key.trim().to_string());
    tauri::async_runtime::spawn_blocking(move || apply_settings(server, key, name)).await.map_err(es)?
}

fn apply_settings(server: String, key: String, name: String) -> R<()> {
    #[cfg(windows)]
    if crate::setup_win::is_installed() {
        let mut args = vec!["--apply".to_string(), "--server".into(), server];
        if !name.is_empty() {
            args.extend(["--name".into(), name]);
        }
        if !key.is_empty() {
            args.extend(["--key".into(), key]);
        }
        let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
        return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
    }
    let mut cfg = config::load().map_err(es)?;
    cfg.server = server;
    if !key.is_empty() {
        cfg.key = key;
    }
    if !name.is_empty() {
        cfg.name = name;
    }
    cfg.save().map_err(es)?;
    #[cfg(target_os = "macos")]
    if install_state().0 {
        crate::service::mac::restart().map_err(es)?;
    }
    Ok(())
}

/// 安装被控端：Windows 弹 UAC 后装成系统服务并换到已安装的那一份界面；macOS 装成登录自启
#[tauri::command]
async fn install_agent(app: tauri::AppHandle) -> R<()> {
    // 自测用的界面实例（和正式版并存）绝不能动后台服务的登记：
    // 实测过它会把系统里正式的登录自启项换成指向测试程序的那一份
    if std::env::var_os("SUPERDESK_NO_SINGLE").is_some() {
        return Err("自测模式下不安装被控端".into());
    }
    #[cfg(windows)]
    {
        let code = tauri::async_runtime::spawn_blocking(|| {
            crate::setup_win::run_elevated(&std::env::current_exe()?, "--setup")
        })
        .await
        .map_err(es)?
        .map_err(es)?;
        if code != 0 {
            return Err("安装没有完成".into());
        }
        if !crate::setup_win::running_installed() {
            std::process::Command::new(crate::setup_win::installed_exe()).spawn().map_err(es)?;
            app.exit(0);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = &app;
        if install_state().1 {
            return Err("请先把 SuperDesk 拖进“应用程序”文件夹，再从那里打开".into());
        }
        crate::service::install().map_err(es)?;
    }
    Ok(())
}

#[tauri::command]
async fn uninstall_agent(app: tauri::AppHandle) -> R<()> {
    #[cfg(windows)]
    {
        std::process::Command::new(crate::setup_win::installed_exe()).arg("--uninstall").spawn().map_err(es)?;
        app.exit(0);
    }
    #[cfg(target_os = "macos")]
    {
        let _ = &app;
        crate::service::uninstall().map_err(es)?;
    }
    Ok(())
}

/// 网络检测（要跑十来秒，放到后台线程）
#[tauri::command]
async fn net_diagnose() -> R<Value> {
    let server = config::read().server;
    let ice: Vec<String> = status::read()["ice"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || crate::netdiag::run(&server, &ice)).await.map_err(es)
}

/// 端口隧道开 / 关：on / off（统一权限，见 perm.rs）
#[tauri::command]
async fn set_tunnel_policy(policy: String) -> R<()> {
    if !matches!(policy.as_str(), "on" | "off") {
        return Err("参数不对".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let args = vec!["--apply".to_string(), "--tunnel-policy".into(), policy];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        let mut cfg = config::load().map_err(es)?;
        cfg.tunnel_policy = policy;
        cfg.save().map_err(es)?;
        #[cfg(target_os = "macos")]
        if install_state().0 {
            crate::service::mac::restart().map_err(es)?;
        }
        Ok(())
    })
    .await
    .map_err(es)?
}

/// 凭设备码访问的校验方式；pass 给了就同时改固定密码（空串不改）
#[tauri::command]
async fn set_access(mode: String, pass: String) -> R<()> {
    if !matches!(mode.as_str(), "temp" | "fixed" | "both" | "off") {
        return Err("参数不对".into());
    }
    let pass = pass.trim().to_string();
    if !pass.is_empty() && pass.chars().count() < 6 {
        return Err("固定密码至少 6 位".into());
    }
    if matches!(mode.as_str(), "fixed" | "both") && pass.is_empty() && config::read().access_hash.is_empty() {
        return Err("先设一个固定密码（至少 6 位）".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let mut args = vec!["--apply".to_string(), "--access-mode".into(), mode];
            if !pass.is_empty() {
                args.extend(["--access-pass".into(), pass]);
            }
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        let mut cfg = config::load().map_err(es)?;
        cfg.access_mode = mode;
        if !pass.is_empty() {
            cfg.set_access_pass(&pass);
        }
        cfg.save().map_err(es)?;
        #[cfg(target_os = "macos")]
        if install_state().0 {
            crate::service::mac::restart().map_err(es)?;
        }
        Ok(())
    })
    .await
    .map_err(es)?
}

/// 打开 / 关闭这台电脑的被控能力
#[tauri::command]
fn set_control(mode: String) -> R<()> {
    if !matches!(mode.as_str(), "all" | "account" | "off") {
        return Err("参数不对".into());
    }
    status::set_control_mode(&mode).map_err(|e| format!("没能保存：{e}"))
}

/// 用合适的程序直接打开一条隧道：远程桌面、终端、浏览器等。返回做了什么；没有对应程序时返回 Err，界面改为复制地址
#[tauri::command]
async fn tunnel_open(app: tauri::AppHandle, id: u64, title: Option<String>, plugin: Option<bool>) -> R<String> {
    let (kind, port, target) = crate::tunnel_client::def_of(id).ok_or("隧道不存在")?;
    if kind == "socks" {
        return Err("SOCKS5 代理没有可直接打开的程序".into());
    }
    let tport: u16 = target.rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let local = format!("127.0.0.1:{port}");
    // 远程桌面默认交给系统的远程桌面程序（macOS 的 Windows App、Windows 的 mstsc）。
    // 只有界面明确要求（plugin = true，“远程桌面”插件页里点的）才用 RDP 插件在 SuperDesk 自己的窗口里打开
    if tport == 3389 && plugin == Some(true) && crate::plugins::installed("rdp").is_some() {
        let title = title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| target.clone());
        let (l2, t2) = (local.clone(), title.clone());
        let url = tauri::async_runtime::spawn_blocking(move || crate::plugins::launch("rdp", &l2, &t2)).await.map_err(es)?.map_err(es)?;
        let label = format!("plugin-rdp-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0));
        WebviewWindowBuilder::new(&app, label, WebviewUrl::External(url.parse().map_err(es)?))
            .additional_browser_args(WV2_ARGS)
            .title(format!("{title} - 远程桌面"))
            .inner_size(1280.0, 800.0)
            .min_inner_size(800.0, 560.0)
            .build()
            .map_err(es)?;
        return Ok(format!("已在 SuperDesk 里打开远程桌面 {target}"));
    }
    // (系统里要打开的地址, 说明)
    let (url, what): (String, &str) = match tport {
        80 | 8080 | 8000 | 3000 | 5000 | 9200 => (format!("http://{local}"), "浏览器"),
        443 | 8443 | 5001 => (format!("https://{local}"), "浏览器"),
        21 => (format!("ftp://{local}"), "FTP"),
        22 => (format!("ssh://{local}"), "终端（SSH）"),
        5900 | 5901 => (format!("vnc://{local}"), "屏幕共享（VNC）"),
        3389 => (String::new(), "远程桌面"),
        _ => return Err("这种应用没有可直接打开的程序".into()),
    };
    #[cfg(target_os = "macos")]
    {
        if tport == 3389 && crate::winapp_mac::installed() {
            // 远程桌面：直接打开 Windows App 里“已保存的那台电脑”（地址就是这条隧道固定的本机端口），用的是 Windows App
            // 自己保存的账号密码。没有对应的就先替用户建一条。详见 winapp_mac.rs
            let t2 = title.clone().unwrap_or_else(|| target.clone());
            let l2 = local.clone();
            let r = tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<String> {
                let (name, created) = crate::winapp_mac::ensure_bookmark(&l2, &t2)?;
                crate::winapp_mac::launch(&name)?;
                Ok(if created {
                    format!("已在 Windows App 里新建并打开“{name}”。第一次连接要输入账号密码；在 Windows App 里编辑这台电脑、选好账号后，以后就不用再输")
                } else {
                    format!("已在 Windows App 里打开“{name}”")
                })
            })
            .await
            .map_err(es)?;
            match r {
                Ok(m) => return Ok(m),
                // 没有辅助功能权限、或者在列表里没找到：退回用连接文件打开（这种方式 Windows App 不会带上已保存的密码）
                Err(e) => log::warn!("直接打开 Windows App 里已保存的电脑没成功，改用连接文件：{e:#}"),
            }
        }
        if tport == 3389 {
            // 远程桌面：给这条隧道生成一个专属的 .rdp 文件再交给 Windows App 打开。
            // 文件名就是“隧道名 · 设备名”（Windows App 的窗口标题会显示它），地址是这条隧道固定的本机端口——
            // 同一条隧道每次打开都是同一个文件、同一个地址，和 Windows App 那边形成稳定的一一对应
            let name: String = title.as_deref().unwrap_or(&target).chars().map(|c| if matches!(c, '/' | ':' | '\\' | '\0') { '-' } else { c }).take(60).collect();
            let dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("SuperDesk").join("rdp");
            std::fs::create_dir_all(&dir).map_err(es)?;
            let file = dir.join(format!("{}.rdp", if name.trim().is_empty() { format!("tunnel-{port}") } else { name }));
            let body = format!("full address:s:{local}\r\nprompt for credentials on client:i:1\r\nscreen mode id:i:1\r\nuse multimon:i:0\r\nsmart sizing:i:1\r\ndynamic resolution:i:1\r\n");
            std::fs::write(&file, body).map_err(es)?;
            // 优先指名 Windows App；没装它就让系统用登记了 .rdp 的程序打开
            let ok = std::process::Command::new("open").args(["-a", "Windows App"]).arg(&file).status().map(|s| s.success()).unwrap_or(false)
                || std::process::Command::new("open").arg(&file).status().map(|s| s.success()).unwrap_or(false);
            if !ok {
                return Err("没有找到远程桌面程序，请先在 App Store 安装“Windows App”".into());
            }
            return Ok(if crate::winapp_mac::installed() && !crate::winapp_mac::trusted() {
                format!("已用连接文件交给 Windows App 打开 {local}（这种方式要重新输入密码）。给 SuperDesk 打开“辅助功能”权限后，可以直接用 Windows App 里保存的账号")
            } else {
                format!("已交给 Windows App 打开 {local}")
            });
        }
        let st = std::process::Command::new("open").arg(&url).status().map_err(es)?;
        if !st.success() {
            return Err(format!("没有能打开 {what} 的程序"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        match tport {
            3389 => {
                std::process::Command::new("mstsc").arg(format!("/v:{local}")).spawn().map_err(es)?;
            }
            // Windows 没有登记 ssh:// 的默认程序：开一个命令行窗口直接跑 ssh
            22 => {
                std::process::Command::new("cmd").raw_arg(format!("/c start \"SSH {local}\" cmd /k ssh -p {port} 127.0.0.1")).creation_flags(0x0800_0000).spawn().map_err(es)?;
            }
            5900 | 5901 => return Err("这台电脑上没有登记 VNC 程序".into()),
            _ => {
                std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", &url]).spawn().map_err(es)?;
            }
        }
    }
    let _ = url;
    Ok(format!("已用{what}打开 {local}"))
}

/// 取一台设备的桌面壁纸（“我的设备”里的大图）：只读本机缓存。壁纸是远控那台设备时它直接发来的（clipnative 的 /wall），
/// 不经服务器，所以没连过的设备没有图，不登录也照样能看以前缓存的
#[tauri::command]
fn wall_get(id: String) -> R<Value> {
    let file = crate::wallpaper::cache_file(&id).ok_or("设备码不对")?;
    match std::fs::read_to_string(&file) {
        Ok(data) if data.starts_with("data:image/") => {
            let at = std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
            Ok(json!({ "at": at, "data": data }))
        }
        _ => Ok(Value::Null),
    }
}

// ---------- 插件 ----------
/// 用插件直接连一个地址（不经过隧道卡片）：远程桌面插件的“自由输入地址”页面用
#[tauri::command]
async fn plugin_open(app: tauri::AppHandle, id: String, target: String, title: Option<String>) -> R<()> {
    let target = target.trim().to_string();
    // 只收“主机:端口”或单独的主机（补上默认端口）；不让奇怪的字符混进命令行参数
    let ok = !target.is_empty() && target.len() <= 255 && target.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_' | '[' | ']'));
    if !ok {
        return Err("地址格式不对，请写成 主机 或 主机:端口，例如 192.168.1.50 或 192.168.1.50:3389".into());
    }
    let default_port = if id == "rdp" { 3389 } else { 0 };
    let has_port = target.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && !h.ends_with(':') && p.parse::<u16>().is_ok());
    let target = if has_port || default_port == 0 { target } else { format!("{target}:{default_port}") };
    let title = title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| target.clone());
    let (i2, t2, n2) = (id.clone(), target.clone(), title.clone());
    let url = tauri::async_runtime::spawn_blocking(move || crate::plugins::launch(&i2, &t2, &n2)).await.map_err(es)?.map_err(es)?;
    let label = format!("plugin-{id}-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0));
    WebviewWindowBuilder::new(&app, label, WebviewUrl::External(url.parse().map_err(es)?))
        .additional_browser_args(WV2_ARGS)
        .title(format!("{title} - 远程桌面"))
        .inner_size(1280.0, 800.0)
        .min_inner_size(800.0, 560.0)
        .build()
        .map_err(es)?;
    Ok(())
}
#[tauri::command]
async fn plugins_list() -> R<Value> {
    tauri::async_runtime::spawn_blocking(crate::plugins::list).await.map_err(es)?.map_err(es)
}
#[tauri::command]
async fn plugin_install(id: String) -> R<()> {
    tauri::async_runtime::spawn_blocking(move || crate::plugins::install(&id)).await.map_err(es)?.map_err(es)
}
#[tauri::command]
async fn plugin_remove(id: String) -> R<()> {
    tauri::async_runtime::spawn_blocking(move || crate::plugins::remove(&id)).await.map_err(es)?.map_err(es)
}

/// 换一个临时验证码
#[tauri::command]
fn refresh_code() -> R<()> {
    crate::access::request_refresh().map_err(|e| format!("换验证码失败：{e}"))
}

/// 轻量网络检测（给信号图标定时用，两三秒出结果，不测速）
#[tauri::command]
async fn net_quick() -> R<Value> {
    let server = config::read().server;
    let ice: Vec<String> = status::read()["ice"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || crate::netdiag::run_with(&server, &ice, true)).await.map_err(es)
}

// ---------- 设备与远控 ----------

/// 在程序自己的窗口里远程控制一台设备：窗口直接进入会话，不经过登录页和设备列表。
/// mode：office 办公 / game 游戏；view 只看不操作；files 连上后直接打开文件面板
#[tauri::command]
async fn open_remote(app: tauri::AppHandle, device: String, name: String, mode: String, view: bool, files: bool, pass: Option<String>, remember: Option<bool>, ask: Option<bool>) -> R<()> {
    let cfg = config::read();
    // “设备码@站点”：连别家站点上的设备（协议 8.3 第 4 步）。读那一家的声明，走它的免登录入口；
    // 本机登录的账号、令牌都不给它。写的就是本机这一家时当普通设备码处理
    let key = device.clone();
    let (device, mut site) = match key.split_once('@') {
        Some((d, s)) => (d.trim().to_string(), s.trim().to_lowercase()),
        None => (key.clone(), String::new()),
    };
    if !device.bytes().all(|b| b.is_ascii_digit()) || device.is_empty() {
        return Err("设备码不对".into());
    }
    let mut site_server = String::new();
    let mut site_ws = String::new();
    let mut site_token = String::new();
    if !site.is_empty() {
        // 记过的站点直接用；没记过的现读它的声明并记下来（之后在“服务中心”页里能看到、能登录）
        let s = site.clone();
        let found = match crate::sites::get(&site) {
            Some(x) => Ok(Some(x)),
            None => match tauri::async_runtime::spawn_blocking(move || crate::sites::add(&s)).await.map_err(es)? {
                Ok(x) => Ok(Some(x)),
                // 写的就是本机这一家：当普通设备码处理
                Err(e) if e.contains("不用另外添加") => Ok(None),
                Err(e) => Err(e),
            },
        }?;
        match found {
            None => site.clear(),
            Some(x) if x.token.is_empty() && !x.guest => {
                return Err(format!("{} 要登录后才能连接：到“服务中心”页里登录这一家", x.site));
            }
            Some(x) => {
                log::info!("连别家站点上的设备：{}（{}，{}）", x.site, x.base, if x.token.is_empty() { "免登录" } else { "已登录" });
                site = x.site;
                (site_server, site_ws, site_token) = (x.base, x.ws, x.token);
            }
        }
    }
    let key = if site.is_empty() { device.clone() } else { format!("{device}@{site}") };
    // 别家的设备只带那一家的令牌（没登录就是空的，走它的免登录入口）；主服务方的令牌不给别家
    let token = if site.is_empty() { crate::tunnel_client::token() } else { site_token };
    if site.is_empty() && !crate::tunnel_client::can_connect() {
        return Err("请先登录".into());
    }
    if site.is_empty() && device == cfg.id {
        return Err("不能连接本机".into());
    }
    let mode = if mode == "game" { "game" } else { "office" };
    // 连接参数（含登录令牌）在页面加载前直接注入到窗口里，不放进地址：
    // 既不会出现在发给服务器的请求里，也不受代理软件改写地址的影响（之前放在 # 后面，经系统代理时页面会打不开）
    let server = if site.is_empty() { update::http_base(&cfg.server) } else { site_server };
    // 远控页面打包在程序里（ui/r/，见 build.rs）：从本地加载，不依赖服务器上的网页，服务器只用来交换信令。
    // 本地页面还算“安全上下文”（Windows 上是 http://tauri.localhost），WebCodecs 硬解 H.265 只在安全上下文里能用。
    // 程序里没有这一页（开发时没复制过来）才退回从服务器加载
    let page = if app.asset_resolver().get("r/remote.html".into()).is_some() {
        WebviewUrl::App("r/remote.html".into())
    } else {
        WebviewUrl::External(format!("{server}/").parse().map_err(es)?)
    };
    // 谁的设备都要带验证码 / 固定密码：界面给了就用界面给的，否则用本机记住的。
    // remember：密码不对时窗口里重新问，那个“记住密码”框默认勾不勾（记住过的、这次勾了的都默认勾上）
    // 别家站点上的设备，设备簿和记住的密码都按“设备码@站点”存
    let saved = crate::tunnel_client::saved_pass(&key);
    let remember = remember.unwrap_or(false) || !saved.is_empty();
    // ask：界面上点了“不知道密码？请对方同意”——不带密码（记住的也不用），窗口打开后直接向对方发请求（规范 3.5）
    let ask = ask.unwrap_or(false);
    let pass = if ask { String::new() } else { pass.filter(|p| !p.is_empty()).unwrap_or(saved) };
    let _ = files; // 老的“远控窗口里的文件面板”已经去掉，文件传输走独立窗口
    // tb：页面最上面那条工具栏怎么和窗口配合。macOS 上它就是窗口的标题栏（系统标题栏透明、不显示文字）；
    // 其他系统保留系统标题栏，那一条排在它下面
    let embed = serde_json::json!({ "token": token, "device": device, "mode": mode, "view": view, "pass": pass, "ask": ask, "remember": remember, "tb": if cfg!(target_os = "macos") { "mac" } else { "win" },
        // server：信令和诊断上报往哪里连（本地页面没法按自己的地址推算）
        "server": server,
        // clip：本机程序可以替页面读写系统剪贴板（页面自己做不到，只能弹输入框）
        "clip": true,
        // anon：没登录，走服务器的免登录入口（协议第 4.1 节）
        "anon": token.is_empty(),
        // site / ws：这台设备在别家站点上。钉公钥按“设备码@站点”记（两家可以有相同的设备码）；信令地址按那一家声明里写的
        "site": site, "ws": site_ws,
        // ice：本机设置里自己加的打洞 / 中继服务器，页面接在服务器下发的后面用
        "ice": crate::signaling::parse_ice_extra(&config::read().ice_extra).iter().map(|s| json!({ "urls": s.urls, "username": s.username, "credential": s.credential })).collect::<Vec<_>>(),
        // clipBase：读写本机剪贴板里的图片、文件（见 clipnative.rs）
        "clipBase": crate::clipnative::base(),
        // idn：控制端身份用本程序的钥匙（clipBase 的 /id、/sign），和隧道、文件、终端是同一个身份
        "idn": true,
        // name：标题栏上显示的名字（有备注就是备注）。命令行直达时传进来的“名字”就是设备码，这时改查设备簿里的备注；
        // 查不到就留空，页面会用设备自己报的名字
        "name": if name.is_empty() || name == device { crate::tunnel_client::book()[key.as_str()]["remark"].as_str().unwrap_or_default().to_string() } else { name.clone() } });
    // 记下上次连接的时间（设备列表里显示）
    crate::tunnel_client::book_set(&key, &json!({ "last": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }));
    let mut init = format!("window.__SD_EMBED = {embed};");
    // 全屏由这里做（macOS 简易全屏 + 藏菜单栏，Windows 无边框铺满，见下面的 fs-*），页面看到 nfs 才走这条路：
    // 不用网页全屏，Esc 就不会被拿去退出全屏，原样发给远端（游戏里 Esc 有自己的用处）
    #[cfg(any(target_os = "macos", windows))]
    init.push_str("window.__SD_EMBED.nfs = true;");
    // Windows：游戏模式接管系统按键（见 gamekeys.rs），页面看到 gk 才发 keys-*
    #[cfg(windows)]
    init.push_str("window.__SD_EMBED.gk = true;");
    // 当前本机经由组网虚拟网卡转发出去的网段（虚拟网段 + 已生效的远端路由，不含真实局域网）：
    // 远控页面跳过落在这些网段里的非中继 ICE 候选，避免 WebRTC 套娃走组网（MTU 1200 触发 WSAEMSGSIZE 黑屏）
    let mesh_nets = crate::mesh::active_cidrs();
    if !mesh_nets.is_empty() {
        init.push_str(&format!(
            "window.__SD_EMBED.meshNets = {};",
            serde_json::to_string(&mesh_nets).unwrap_or_else(|_| "[]".into())
        ));
    }
    // 自测：页面加载几秒后自己触发一次“读本机剪贴板发给远端”，再把标题栏上的几样状态报回来
    if std::env::var_os("SUPERDESK_TB_TEST").is_some() {
        init.push_str("setTimeout(()=>{location.href='sdapp://clip-get'},5000);setTimeout(()=>{document.title='TBTEST 名字='+document.getElementById('r-name').textContent+' 剪贴板列表条数='+document.querySelectorAll('#r-clip-list .clip-it').length+' 文件按钮可见='+!document.getElementById('r-ft').hidden},7500);");
    }
    // 剪贴板自测（会改写本机剪贴板）：连上后在页面里把 sdclip 协议的读写走一遍，结果经窗口标题打印出来
    if std::env::var_os("SUPERDESK_CLIP_TEST").is_some() {
        init.push_str(include_str!("cliptest.js"));
    }
    // 同一台设备只开一个远控窗口：已经开着就把它拿到前面来，不再新开一个。
    // （以前每次都新开：两个会话抢同一路采集，旧窗口画面停住、键鼠却还在往对面发，很容易误操作）
    // 标签里记着是操作还是观看（c / v）：同类就直接切过去；要从观看换成操作（或反过来）就关掉旧的重新开
    let kind = if view { 'v' } else { 'c' };
    // 窗口标签只能用字母、数字和 - / : _，站点里的点换掉
    let prefix = format!("remote-{}-", key.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect::<String>());
    let existing: Vec<(String, tauri::WebviewWindow)> = app.webview_windows().into_iter().filter(|(l, _)| l.starts_with(&prefix)).collect();
    if let Some((_, w)) = existing.iter().find(|(l, _)| l[prefix.len()..].starts_with(kind)) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    for (_, w) in existing {
        let _ = w.close();
    }
    let label = format!("{prefix}{kind}{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0));
    let name = if !site.is_empty() && (name.is_empty() || name == device) { key.clone() } else { name };
    crate::sites::window_set(&label, &key);
    let title = format!("{name}{}", if view { "（观看）" } else { "" });
    // 原生解码：画面由本机程序用系统解码器（显卡）解、画在窗口上，页面盖在上面（见 ndec/）。Windows 上还是试验功能（H.265）。
    // Windows：窗口建成透明的（不带重定向位图，画面才能从 WebView2 下面透出来），并把本机服务的端口和令牌交给页面
    // macOS：画面由 VideoToolbox 解、垫在 WKWebView 下面（窗口本身不用透明，WKWebView 不画底色就行），真彩只能走这条路
    #[cfg(any(windows, target_os = "macos"))]
    let ndec = crate::ndec::register(&app, &label);
    #[cfg(not(any(windows, target_os = "macos")))]
    let ndec: Option<serde_json::Value> = None;
    if let Some(v) = &ndec {
        init.push_str(&format!("window.__SD_EMBED.ndec = {v};"));
    }
    // 远控页面不给调用本机程序的权限（capabilities 里没有 remote-* 窗口；以前它是从服务器加载的网页，退回时也还是）。
    // 它需要本机配合的只有三件小事——拖动窗口、放大 / 还原、打开文件传输窗口——
    // 约定成跳转到 sdapp://动作 这样的地址：这里拦下这次跳转（页面不会真的离开），只认这三个动作，别的一概不理
    let (app2, label2, dev2, name2) = (app.clone(), label.clone(), key.clone(), name.clone());
    let builder = WebviewWindowBuilder::new(&app, label, page)
        .additional_browser_args(WV2_ARGS)
        .title(title)
        .initialization_script(&init)
        .inner_size(1280.0, 800.0)
        .min_inner_size(640.0, 400.0)
        .transparent(cfg!(windows) && ndec.is_some())
        .no_redirection_bitmap(cfg!(windows) && ndec.is_some())
        .on_navigation(move |url| {
            if url.scheme() != "sdapp" {
                return true;
            }
            let act = url.host_str().unwrap_or_default().to_string();
            log::info!("远控窗口的标题栏动作：{act}");
            match act.as_str() {
                // 全屏（macOS）：“简易全屏”——窗口铺满当前屏幕，不另开桌面空间（切换没有动画，也不会把别的窗口挤走）。
                // 锁定（游戏模式全屏默认）时把菜单栏和程序坞彻底藏起来：鼠标推到屏幕边上也不会滑出来
                "fs-on" | "fs-on-lock" | "fs-off" | "fs-lock" | "fs-unlock" => {
                    let (app, label) = (app2.clone(), label2.clone());
                    let _ = app2.run_on_main_thread(move || {
                        let Some(w) = app.get_webview_window(&label) else { return };
                        match act.as_str() {
                            "fs-on" | "fs-on-lock" => {
                                #[cfg(target_os = "macos")]
                                let _ = w.set_simple_fullscreen(true);
                                #[cfg(not(target_os = "macos"))]
                                let _ = w.set_fullscreen(true);
                                SIMPLE_FS.lock().unwrap().insert(label.clone());
                                #[cfg(target_os = "macos")]
                                mac_menu_bar_locked(act == "fs-on-lock");
                            }
                            "fs-off" => {
                                // 退出时系统的显示选项由简易全屏自己恢复成进入前的样子
                                #[cfg(target_os = "macos")]
                                let _ = w.set_simple_fullscreen(false);
                                #[cfg(not(target_os = "macos"))]
                                let _ = w.set_fullscreen(false);
                                SIMPLE_FS.lock().unwrap().remove(&label);
                            }
                            #[cfg(target_os = "macos")]
                            _ if SIMPLE_FS.lock().unwrap().contains(&label) => mac_menu_bar_locked(act == "fs-lock"),
                            _ => {}
                        }
                    });
                }
                // 游戏模式开 / 关（Windows）：远控窗口在前台时接管系统按键，拦下的键交回页面发给远端
                #[cfg(windows)]
                "keys-1" | "keys-0" => {
                    let (app, label) = (app2.clone(), label2.clone());
                    let _ = app2.run_on_main_thread(move || {
                        let Some(w) = app.get_webview_window(&label) else { return };
                        let Ok(hwnd) = w.hwnd() else { return };
                        let win = w.clone();
                        crate::gamekeys::set(hwnd.0 as isize, act == "keys-1", move |code, down| {
                            let _ = win.eval(&format!("window.__sdKey&&window.__sdKey('{code}',{down})"));
                        });
                    });
                }
                "drag" | "zoom" => {
                    let (app, label) = (app2.clone(), label2.clone());
                    // 窗口操作要在主线程上做
                    let _ = app2.run_on_main_thread(move || {
                        if let Some(w) = app.get_webview_window(&label) {
                            if act == "drag" {
                                let _ = w.start_dragging();
                            } else if w.is_maximized().unwrap_or(false) {
                                let _ = w.unmaximize();
                            } else {
                                let _ = w.maximize();
                            }
                        }
                    });
                }
                // 读本机剪贴板里的文字，交回给页面（页面再发给远端）。只在页面里用户点了“本机剪贴板 → 远端”时才会来
                "clip-get" => {
                    let (app, label) = (app2.clone(), label2.clone());
                    std::thread::spawn(move || {
                        let text = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
                        let text: String = text.chars().take(60_000).collect();
                        if let Some(w) = app.get_webview_window(&label) {
                            let _ = w.eval(&format!("window.__sdNative&&window.__sdNative('clip',{})", serde_json::to_string(&text).unwrap_or_else(|_| "\"\"".into())));
                        }
                    });
                }
                // 把远端取回来的文字写进本机剪贴板。内容跟在地址的 # 后面（按网址的规矩转过码）
                "clip-set" => {
                    let text = unescape(url.fragment().unwrap_or_default());
                    std::thread::spawn(move || {
                        if let Err(e) = arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
                            log::warn!("写本机剪贴板失败：{e}");
                        }
                    });
                }
                // 远控标题栏“更多”里的“远程终端”：开独立的终端窗口（自己一条不带画面的连接）
                "term" => {
                    let (app, dev, name) = (app2.clone(), dev2.clone(), name2.clone());
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) = open_term(app, dev, name).await {
                            log::warn!("打开终端窗口失败：{e}");
                        }
                    });
                }
                "files" => {
                    let (app, dev, name) = (app2.clone(), dev2.clone(), name2.clone());
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) = open_files(app, dev, name).await {
                            log::warn!("打开文件传输窗口失败：{e}");
                        }
                    });
                }
                _ => {}
            }
            false
        })
        // 页面把连接状态写进它的标题（“设备名 · 直连 8ms”）：跟着改窗口标题，Windows 的系统标题栏上就能看到
        .on_document_title_changed(|window, title| {
            if !title.is_empty() && title.chars().count() < 120 {
                log::debug!("远控窗口标题：{title}");
                if title.starts_with("TBTEST") || title.starts_with("CLIPTEST") {
                    println!("自测：{title}");
                }
                let _ = window.set_title(&title);
            }
        });
    // macOS：系统标题栏透明、不显示文字，页面最上面那一条就是标题栏（红黄绿按钮浮在它左端）
    #[cfg(target_os = "macos")]
    let builder = builder.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true);
    let w = builder.build().map_err(es)?;
    #[cfg(target_os = "macos")]
    apply_mac_unified_header(&w);
    #[cfg(not(target_os = "macos"))]
    let _ = w;
    Ok(())
}

/// 正处在简易全屏的远控窗口（只在它们里面改菜单栏的藏法：普通窗口时藏菜单栏会把整个系统的菜单栏藏掉）
static SIMPLE_FS: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

/// 简易全屏时菜单栏和程序坞怎么藏：锁定 = 彻底藏起来（鼠标到边上也不出来），不锁 = 自动隐藏（碰到边上滑出来）。
/// 只能在主线程、简易全屏里调：两种组合都是系统允许的（藏菜单栏必须同时藏程序坞）
#[cfg(target_os = "macos")]
fn mac_menu_bar_locked(lock: bool) {
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    // NSApplicationPresentationOptions：AutoHideDock 1、HideDock 2、AutoHideMenuBar 4、HideMenuBar 8
    let opts: usize = if lock { 2 | 8 } else { 1 | 4 };
    unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![&app, setPresentationOptions: opts];
    }
    log::info!("全屏：菜单栏和程序坞{}", if lock { "锁定隐藏" } else { "自动隐藏" });
}

/// 把网址里 %XX 这样转过码的内容还原成原文
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------- 独立的文件传输窗口 ----------------

/// 自测时要窗口自动进入的本机目录（平时为空）
static FILES_TEST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// 界面页面的入口切换：新界面（Vue，构建在 ui/v/ 下）打进程序里了就用它，否则退回旧的手写页面。
/// 设环境变量 SUPERDESK_UI=legacy 可强制用旧页面（新旧并行期间对照用；旧页面删掉后这个函数一起去掉）
fn ui_page<R: tauri::Runtime>(app: &tauri::AppHandle<R>, page: &str) -> String {
    let legacy = std::env::var("SUPERDESK_UI").is_ok_and(|v| v == "legacy");
    let vue = format!("v/{page}");
    if !legacy && app.asset_resolver().get(vue.clone()).is_some() {
        vue
    } else {
        page.to_string()
    }
}

/// 自测：窗口把跑出来的结果交回来，打印后退出
#[tauri::command]
fn ft_test_report(app: tauri::AppHandle, text: String) {
    println!("窗口自测结果：{text}");
    app.exit(0);
}

/// 打开到某台设备的文件传输窗口：本机和远端各一栏，下面是传输列表
#[tauri::command]
async fn open_files(app: tauri::AppHandle, device: String, name: String) -> R<()> {
    if device.contains('@') {
        return Err("别家站点上的设备暂时只支持远程控制".into());
    }
    let cfg = config::read();
    if !crate::tunnel_client::can_connect() {
        return Err("请先登录".into());
    }
    if device == cfg.id {
        return Err("不能连接本机".into());
    }
    if !device.bytes().all(|b| b.is_ascii_digit()) {
        return Err("设备码不对".into());
    }
    // 这台设备的连接还在（窗口开着，或关了窗口任务还在后台传）就接回去
    let id = crate::ft::open(device.clone());
    if let Some(w) = app.get_webview_window(&format!("files-{id}")) {
        let _ = w.unminimize();
        let _ = w.set_focus();
        return Ok(());
    }
    let test = FILES_TEST.lock().unwrap().take();
    let init = format!("window.__SD_FT = {};", json!({ "id": id, "device": device, "remoteName": name, "localName": cfg.name, "test": test }));
    let built = WebviewWindowBuilder::new(&app, format!("files-{id}"), WebviewUrl::App(ui_page(&app, "files.html").into()))
        .additional_browser_args(WV2_ARGS)
        .title(format!("文件传输 · {name}"))
        .initialization_script(&init)
        .inner_size(1000.0, 680.0)
        .min_inner_size(760.0, 480.0)
        .build();
    if let Err(e) = built {
        crate::ft::detach(id);
        return Err(es(e));
    }
    Ok(())
}
// ---------------- 会议窗口（ui/v/meet.html，客户端自带的参会页） ----------------
//
// 会议的发起和共享屏幕只在客户端里：会议页打包在程序里（和网页上的参会页是同一份源码），从本地加载，
// 所以页面的代码服务器改不了；它连服务器的 /meet 交换信令、收发音视频。共享屏幕由本进程采集推流（meet.rs），
// 页面通过下面几个命令选屏幕 / 应用、开始、停止。同一时间只开一个会议窗口。

/// 打开会议窗口：room 进已有的会议（会议号），或者 create 新开一场（{title, pass}）
#[tauri::command]
async fn open_meet(app: tauri::AppHandle, room: Option<String>, pass: Option<String>, create: Option<Value>) -> R<()> {
    if let Some(w) = app.get_webview_window("meet") {
        let _ = w.unminimize();
        let _ = w.set_focus();
        return Err("已经在一场会议里了，先离开那一场".into());
    }
    let cfg = config::read();
    if cfg.server.is_empty() {
        return Err("还没有设置服务器地址".into());
    }
    let token = crate::tunnel_client::token();
    if create.is_some() && token.is_empty() {
        return Err("要先登录账号才能发起会议".into());
    }
    let room: String = room.unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric()).take(20).collect::<String>().to_ascii_lowercase();
    let embed = json!({ "meet": true, "server": update::http_base(&cfg.server), "token": token, "room": room, "pass": pass.unwrap_or_default(), "create": create, "share": cfg!(any(target_os = "macos", windows)), "tb": if cfg!(target_os = "macos") { "mac" } else { "win" } });
    let init = format!("window.__SD_EMBED = {embed};");
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut b = WebviewWindowBuilder::new(&app, "meet", WebviewUrl::App(ui_page(&app, "meet.html").into()))
        .additional_browser_args(WV2_ARGS)
        .title("SuperDesk 会议")
        .initialization_script(&init)
        .inner_size(1180.0, 760.0)
        .min_inner_size(720.0, 480.0)
        // 会议页要用麦克风、摄像头：本窗口直接放行（系统层面的授权还是由系统问）
        .on_permission_request(|_, kind| match kind {
            tauri::webview::PermissionKind::Microphone | tauri::webview::PermissionKind::Camera => tauri::webview::PermissionResponse::Allow,
            _ => tauri::webview::PermissionResponse::Default,
        });
    #[cfg(target_os = "macos")]
    {
        b = b.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true);
    }
    let w = b.build().map_err(es)?;
    #[cfg(target_os = "macos")]
    apply_mac_unified_header(&w);
    #[cfg(not(target_os = "macos"))]
    let _ = w;
    Ok(())
}

// ---------------- 会议室模式（会议大屏，ui/v/room.html；docs/meeting-room.md） ----------------
//
// 开着会议室模式时，程序一启动就打开全屏的会议室页面，不显示普通主界面；屏幕常亮（roommode.rs）。
// 页面凭本机换来的会议室票据向服务器报到，设备私钥不交给页面。退出：页面右下角长按 3 秒，确认后调 room_exit。

/// 打开（或叫到前面）会议室窗口
fn open_room(app: &tauri::AppHandle) -> R<()> {
    if let Some(w) = app.get_webview_window("room") {
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    let cfg = config::read();
    if cfg.server.is_empty() {
        return Err("还没有设置服务器地址".into());
    }
    let embed = json!({ "meet": true, "room": true, "server": update::http_base(&cfg.server), "device": cfg.id, "name": cfg.name });
    let init = format!("window.__SD_EMBED = {embed};");
    WebviewWindowBuilder::new(app, "room", WebviewUrl::App(ui_page(app, "room.html").into()))
        .additional_browser_args(WV2_ARGS)
        .title("SuperDesk 会议室")
        .initialization_script(&init)
        .inner_size(1280.0, 720.0)
        .fullscreen(true)
        .decorations(false)
        .on_permission_request(|_, kind| match kind {
            tauri::webview::PermissionKind::Microphone | tauri::webview::PermissionKind::Camera => tauri::webview::PermissionResponse::Allow,
            _ => tauri::webview::PermissionResponse::Default,
        })
        .build()
        .map_err(es)?;
    crate::roommode::keep_awake(true);
    Ok(())
}

/// 会议室页面报到用的票据（{ticket, ttl, claimed}）
#[tauri::command]
async fn room_ticket() -> R<Value> {
    tauri::async_runtime::spawn_blocking(crate::claim::room_ticket).await.map_err(es)?
}

/// 还没登记到账号下时，大屏上显示的认领码
#[tauri::command]
async fn room_claim_code() -> R<String> {
    tauri::async_runtime::spawn_blocking(|| crate::claim::code().map(|(c, _)| c)).await.map_err(es)?
}

/// 会议室模式开着没有（设置页用）
#[tauri::command]
fn room_mode() -> bool {
    crate::roommode::enabled()
}

/// 进入会议室模式：记下开关（下次开机直接进），收起主窗口，打开全屏的会议室页面。
/// 要是 async：Windows 上在同步命令里建窗口会卡死（和 open_meet 一样）
#[tauri::command]
async fn room_enter(app: tauri::AppHandle) -> R<()> {
    crate::roommode::set_enabled(true)?;
    open_room(&app)?;
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
    Ok(())
}

/// 退出会议室模式：关掉会议室窗口，屏幕常亮跟着关，回到普通主界面
#[tauri::command]
async fn room_exit(app: tauri::AppHandle) -> R<()> {
    crate::roommode::set_enabled(false)?;
    crate::roommode::keep_awake(false);
    if let Some(w) = app.get_webview_window("room") {
        let _ = w.destroy();
    }
    show_main(&app);
    Ok(())
}

/// 主窗口“会议”页直连服务器的 /meet（查我的会议、预约、录像、投屏）：给它服务器地址和登录令牌
#[tauri::command]
fn meet_auth() -> R<Value> {
    let cfg = config::read();
    if cfg.server.is_empty() {
        return Err("还没有设置服务器地址".into());
    }
    Ok(json!({ "server": update::http_base(&cfg.server), "token": crate::tunnel_client::token() }))
}

/// 主窗口里“投屏到会议室”要连服务器的 /meet：给它服务器的网页地址（http/https）
#[tauri::command]
fn meet_server() -> R<String> {
    let cfg = config::read();
    if cfg.server.is_empty() {
        return Err("还没有设置服务器地址".into());
    }
    Ok(update::http_base(&cfg.server))
}

/// 共享选择面板的内容：屏幕、正在运行的应用
#[tauri::command]
async fn meet_targets() -> R<Value> {
    #[cfg(any(target_os = "macos", windows))]
    return tauri::async_runtime::spawn_blocking(crate::sharepick::targets).await.map_err(es);
    #[allow(unreachable_code)]
    Err("这个系统不支持共享屏幕".into())
}

// ---------------- 会议悬浮窗（meet-float / meet-chat / meet-annotate） ----------------
static MEET_SHARING_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MEET_FORCE_CLOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MEET_CHAT_VISIBLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static MEET_FLOAT_VISIBLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MEET_HOVER_TASK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MEET_FLOAT_STATE: std::sync::OnceLock<std::sync::Mutex<Value>> = std::sync::OnceLock::new();

fn start_float_hover_watcher(app: tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    if MEET_HOVER_TASK.swap(true, Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        use tauri::Emitter;
        let mut last = false;
        while MEET_FLOAT_VISIBLE.load(Ordering::Relaxed) {
            if let Some(w) = app.get_webview_window("meet-float") {
                if let (Ok(cur), Ok(pos), Ok(sz)) = (w.cursor_position(), w.outer_position(), w.outer_size()) {
                    // 扣除透明阴影留白（仅在可见胶囊区域附近触发）
                    let pad = 6.0;
                    let inside = cur.x >= pos.x as f64 + pad
                        && cur.x <= (pos.x as f64 + sz.width as f64) - pad
                        && cur.y >= pos.y as f64 + pad
                        && cur.y <= (pos.y as f64 + sz.height as f64) - pad;
                    if inside != last {
                        last = inside;
                        let _ = app.emit_to("meet-float", "meet-float-hover", inside);
                    }
                }
            } else {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        }
        MEET_HOVER_TASK.store(false, Ordering::SeqCst);
    });
}

fn float_state_store() -> &'static std::sync::Mutex<Value> {
    MEET_FLOAT_STATE.get_or_init(|| std::sync::Mutex::new(json!({})))
}

/// 给悬浮窗配置 macOS 跨桌面置顶 + 防截屏（Windows 走 set_window_no_capture）
fn configure_overlay_window(w: &tauri::WebviewWindow) {
    set_window_no_capture(w, true);
    #[cfg(target_os = "macos")]
    {
        let w2 = w.clone();
        let _ = w.run_on_main_thread(move || {
            if let Ok(ptr) = w2.ns_window() {
                if !ptr.is_null() {
                    use objc2::msg_send;
                    use objc2::runtime::AnyObject;
                    unsafe {
                        let obj = ptr as *mut AnyObject;
                        // CanJoinAllSpaces (1) | Stationary (16) | IgnoresCycle (64) | FullScreenAuxiliary (256)
                        let behavior: usize = 1 | 16 | 64 | 256;
                        let _: () = msg_send![obj, setCollectionBehavior: behavior];
                        let _: () = msg_send![obj, setHasShadow: false];
                        let _: () = msg_send![obj, setHidesOnDeactivate: false];
                        let _: () = msg_send![obj, setAcceptsMouseMovedEvents: true];
                    }
                }
            }
        });
    }
}

/// 获取主显示器逻辑尺寸（宽, 高）与起始偏移（x, y），用于默认右上角/左下角定位
fn primary_work_rect(app: &tauri::AppHandle) -> (f64, f64, f64, f64) {
    if let Ok(Some(m)) = app.primary_monitor() {
        let sf = m.scale_factor().max(1.0);
        let pos = m.position();
        let sz = m.size();
        return (pos.x as f64 / sf, pos.y as f64 / sf, sz.width as f64 / sf, sz.height as f64 / sf);
    }
    (0.0, 0.0, 1440.0, 900.0)
}

/// 关闭所有会议附属浮层窗口（悬浮条、聊天浮层、批注层）
fn close_meet_overlays(app: &tauri::AppHandle) {
    MEET_FLOAT_VISIBLE.store(false, std::sync::atomic::Ordering::Relaxed);
    for label in ["meet-float", "meet-chat", "meet-annotate"] {
        if let Some(w) = app.get_webview_window(label) {
            let _ = w.close();
        }
    }
}

/// 进入悬浮模式：隐藏会议主窗口（不断开音视频），显示右上角悬浮小气泡与左下角聊天浮层
#[tauri::command]
async fn meet_float_enter(app: tauri::AppHandle) -> R<()> {
    if let Some(m) = app.get_webview_window("meet") {
        let _ = m.hide();
    }
    let (mx, my, mw, mh) = primary_work_rect(&app);
    // 1. 右上角悬浮窗（一级小气泡默认尺寸 252x52）
    if let Some(w) = app.get_webview_window("meet-float") {
        let _ = w.show();
        let _ = w.set_always_on_top(true);
        configure_overlay_window(&w);
    } else {
        let bw = 248.0;
        let bh = 64.0;
        let x = (mx + mw - bw - 14.0).max(mx + 8.0);
        let y = my + 36.0;
        let w = WebviewWindowBuilder::new(&app, "meet-float", WebviewUrl::App(ui_page(&app, "meet-float.html").into()))
            .additional_browser_args(WV2_ARGS)
            .title("SuperDesk 会议悬浮窗")
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .resizable(false)
            .skip_taskbar(true)
            .inner_size(bw, bh)
            .position(x, y)
            .build()
            .map_err(es)?;
        configure_overlay_window(&w);
    }
    // 2. 左下角自动滚动透明聊天浮层（默认鼠标穿透）
    let show_chat = MEET_CHAT_VISIBLE.load(std::sync::atomic::Ordering::Relaxed);
    if let Some(w) = app.get_webview_window("meet-chat") {
        if show_chat {
            let _ = w.show();
            let _ = w.set_always_on_top(true);
            let _ = w.set_ignore_cursor_events(true);
            configure_overlay_window(&w);
        }
    } else if show_chat {
        let cw = 360.0;
        let ch = 260.0;
        let x = mx + 20.0;
        let y = (my + mh - ch - 56.0).max(my + 40.0);
        let w = WebviewWindowBuilder::new(&app, "meet-chat", WebviewUrl::App(ui_page(&app, "meet-chat.html").into()))
            .additional_browser_args(WV2_ARGS)
            .title("SuperDesk 会议聊天")
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .resizable(false)
            .skip_taskbar(true)
            .inner_size(cw, ch)
            .position(x, y)
            .build()
            .map_err(es)?;
        let _ = w.set_ignore_cursor_events(true);
        configure_overlay_window(&w);
    }
    MEET_FLOAT_VISIBLE.store(true, std::sync::atomic::Ordering::Relaxed);
    start_float_hover_watcher(app);
    Ok(())
}

/// 退出悬浮模式：隐藏悬浮条与聊天浮层，按需恢复会议主窗口（三级全览态）
#[tauri::command]
fn meet_float_exit(app: tauri::AppHandle, show_meet: bool) -> R<()> {
    MEET_FLOAT_VISIBLE.store(false, std::sync::atomic::Ordering::Relaxed);
    for label in ["meet-float", "meet-chat"] {
        if let Some(w) = app.get_webview_window(label) {
            let _ = w.hide();
        }
    }
    if show_meet {
        if let Some(m) = app.get_webview_window("meet") {
            let _ = m.unminimize();
            let _ = m.show();
            let _ = m.set_focus();
        }
    }
    Ok(())
}

/// 一级/二级/子菜单切换时动态调整悬浮窗尺寸，按屏幕左右半区自动贴边锚定，避免展开到屏幕外
#[tauri::command]
fn meet_float_resize(app: tauri::AppHandle, width: f64, height: f64) -> R<bool> {
    let Some(w) = app.get_webview_window("meet-float") else {
        return Ok(true);
    };
    let sf = w.scale_factor().unwrap_or(1.0).max(1.0);
    let cur_pos = w.outer_position().map(|p| (p.x as f64 / sf, p.y as f64 / sf)).unwrap_or((100.0, 42.0));
    let cur_sz = w.inner_size().map(|s| (s.width as f64 / sf, s.height as f64 / sf)).unwrap_or((252.0, 52.0));
    let (mx, my, mw, mh) = w
        .current_monitor()
        .ok()
        .flatten()
        .map(|m| {
            let msf = m.scale_factor().max(1.0);
            (m.position().x as f64 / msf, m.position().y as f64 / msf, m.size().width as f64 / msf, m.size().height as f64 / msf)
        })
        .unwrap_or_else(|| primary_work_rect(&app));
    let center_x = cur_pos.0 + cur_sz.0 * 0.5;
    let anchor_right = center_x >= mx + mw * 0.5;
    let new_x = if anchor_right {
        (cur_pos.0 + cur_sz.0 - width).clamp(mx + 6.0, (mx + mw - width - 6.0).max(mx + 6.0))
    } else {
        cur_pos.0.clamp(mx + 6.0, (mx + mw - width - 6.0).max(mx + 6.0))
    };
    let new_y = cur_pos.1.clamp(my + 6.0, (my + mh - height - 6.0).max(my + 6.0));
    let _ = w.set_size(tauri::LogicalSize::new(width, height));
    let _ = w.set_position(tauri::LogicalPosition::new(new_x, new_y));
    Ok(anchor_right)
}

/// 会议主窗口同步状态给悬浮窗和聊天浮层
#[tauri::command]
fn meet_float_sync(app: tauri::AppHandle, state: Value) -> R<()> {
    use tauri::Emitter;
    if let Ok(mut g) = float_state_store().lock() {
        *g = state.clone();
    }
    for label in ["meet-float", "meet-chat", "meet-annotate"] {
        if app.get_webview_window(label).is_some() {
            let _ = app.emit_to(label, "meet-float-state", &state);
        }
    }
    Ok(())
}

/// 悬浮窗/聊天浮层初始化时拉取最新会议状态
#[tauri::command]
fn meet_float_get_state() -> Value {
    float_state_store().lock().map(|g| g.clone()).unwrap_or_else(|_| json!({}))
}

/// 悬浮窗/聊天浮层向会议主窗口回传操作指令
#[tauri::command]
fn meet_float_action(app: tauri::AppHandle, action: Value) -> R<()> {
    use tauri::Emitter;
    let _ = app.emit_to("meet", "meet-float-action", action);
    Ok(())
}

/// 控制左下角聊天浮层的显隐与鼠标穿透/回复交互态
#[tauri::command]
async fn meet_chat_mode(app: tauri::AppHandle, visible: bool, interactive: bool) -> R<()> {
    use tauri::Emitter;
    MEET_CHAT_VISIBLE.store(visible, std::sync::atomic::Ordering::Relaxed);
    if !visible {
        if let Some(w) = app.get_webview_window("meet-chat") {
            let _ = w.set_ignore_cursor_events(true);
            let _ = w.hide();
        }
        return Ok(());
    }
    let w = if let Some(w) = app.get_webview_window("meet-chat") {
        let _ = w.show();
        w
    } else {
        let (mx, my, _mw, mh) = primary_work_rect(&app);
        let cw = 360.0;
        let ch = 260.0;
        let x = mx + 20.0;
        let y = (my + mh - ch - 56.0).max(my + 40.0);
        let w = WebviewWindowBuilder::new(&app, "meet-chat", WebviewUrl::App(ui_page(&app, "meet-chat.html").into()))
            .additional_browser_args(WV2_ARGS)
            .title("SuperDesk 会议聊天")
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .resizable(false)
            .skip_taskbar(true)
            .inner_size(cw, ch)
            .position(x, y)
            .build()
            .map_err(es)?;
        configure_overlay_window(&w);
        w
    };
    let _ = w.set_always_on_top(true);
    let _ = w.set_ignore_cursor_events(!interactive);
    if interactive {
        let _ = w.set_focus();
    }
    let _ = app.emit_to("meet-chat", "meet-chat-interactive", interactive);
    Ok(())
}

/// 控制共享者本机全屏透明桌面批注层（防截屏隔离；平时鼠标穿透只看全员笔迹，draw=true 时可直接在桌面圈画）
#[tauri::command]
async fn meet_annotate_mode(app: tauri::AppHandle, visible: bool, draw: bool) -> R<()> {
    use tauri::Emitter;
    if !visible {
        if let Some(w) = app.get_webview_window("meet-annotate") {
            let _ = w.set_ignore_cursor_events(true);
            let _ = w.hide();
        }
        return Ok(());
    }
    let w = if let Some(w) = app.get_webview_window("meet-annotate") {
        let _ = w.show();
        w
    } else {
        let (mx, my, mw, mh) = primary_work_rect(&app);
        let w = WebviewWindowBuilder::new(&app, "meet-annotate", WebviewUrl::App(ui_page(&app, "meet-annotate.html").into()))
            .additional_browser_args(WV2_ARGS)
            .title("SuperDesk 桌面批注")
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .resizable(false)
            .skip_taskbar(true)
            .inner_size(mw, mh)
            .position(mx, my)
            .build()
            .map_err(es)?;
        configure_overlay_window(&w);
        w
    };
    let _ = w.set_always_on_top(true);
    let _ = w.set_ignore_cursor_events(!draw);
    if draw {
        let _ = w.set_focus();
    }
    let _ = app.emit_to("meet-annotate", "meet-annotate-draw", draw);
    Ok(())
}

/// 会议主窗口展开/收起右侧栏时，向外扩展或还原窗口宽度（不挤压视频主画面）
#[tauri::command]
fn meet_side_resize(app: tauri::AppHandle, delta: f64) -> R<()> {
    let Some(w) = app.get_webview_window("meet") else {
        return Ok(());
    };
    if w.is_maximized().unwrap_or(false) || w.is_fullscreen().unwrap_or(false) {
        return Ok(());
    }
    let sf = w.scale_factor().unwrap_or(1.0).max(1.0);
    let Ok(pos) = w.outer_position() else { return Ok(()); };
    let Ok(sz) = w.inner_size() else { return Ok(()); };
    let cur_x = pos.x as f64 / sf;
    let cur_y = pos.y as f64 / sf;
    let cur_w = sz.width as f64 / sf;
    let cur_h = sz.height as f64 / sf;
    let (mx, _my, mw, _mh) = w
        .current_monitor()
        .ok()
        .flatten()
        .map(|m| {
            let msf = m.scale_factor().max(1.0);
            (m.position().x as f64 / msf, m.position().y as f64 / msf, m.size().width as f64 / msf, m.size().height as f64 / msf)
        })
        .unwrap_or_else(|| primary_work_rect(&app));
    let new_w = (cur_w + delta).clamp(720.0, (mw - 16.0).max(720.0));
    let mut new_x = cur_x;
    if delta > 0.0 && cur_x + new_w > mx + mw - 8.0 {
        new_x = (mx + mw - new_w - 8.0).max(mx + 8.0);
    }
    let _ = w.set_size(tauri::LogicalSize::new(new_w, cur_h));
    if (new_x - cur_x).abs() > 1.0 {
        let _ = w.set_position(tauri::LogicalPosition::new(new_x, cur_y));
    }
    Ok(())
}

/// 用户在关闭确认弹窗里选择“停止共享并离开会议”后，强制关闭会议窗口
#[tauri::command]
fn meet_force_close(app: tauri::AppHandle) -> R<()> {
    MEET_FORCE_CLOSE.store(true, std::sync::atomic::Ordering::Relaxed);
    MEET_SHARING_ACTIVE.store(false, std::sync::atomic::Ordering::Relaxed);
    #[cfg(any(target_os = "macos", windows))]
    crate::meet::stop();
    close_meet_overlays(&app);
    if let Some(m) = app.get_webview_window("meet") {
        let _ = m.close();
    }
    Ok(())
}

/// 开始共享：页面向服务器要来的共享码 + 选择（{screen} 或 {apps}，audio）。状态用 meet-share 事件回给页面（会议窗口，或主窗口里的投屏到会议室）
#[tauri::command]
fn meet_share(app: tauri::AppHandle, token: String, title: String, sel: Value) -> R<()> {
    #[cfg(any(target_os = "macos", windows))]
    {
        let sel: crate::meet::Sel = serde_json::from_value(sel).map_err(es)?;
        if sel.apps.len() > 16 {
            return Err("最多同时共享 16 个应用".into());
        }
        // 共享期间会议窗口自己不进截屏（共享整块屏时不会拍到自己，画面里不会一层套一层）
        no_capture(&app, true);
        MEET_SHARING_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
        let a = app.clone();
        let notify: std::sync::Arc<dyn Fn(Value) + Send + Sync> = std::sync::Arc::new(move |v: Value| {
            use tauri::Emitter;
            if v["on"] == false {
                no_capture(&a, false);
                MEET_SHARING_ACTIVE.store(false, std::sync::atomic::Ordering::Relaxed);
                let _ = meet_float_exit(a.clone(), true);
                if let Some(ann) = a.get_webview_window("meet-annotate") {
                    let _ = ann.hide();
                }
            }
            // 发给所有窗口：会议窗口里的共享、主窗口“会议”页的投屏到会议室都走这里
            let _ = a.emit("meet-share", v);
        });
        let r = crate::meet::start(&config::read().server, token, title, sel, notify);
        if r.is_err() {
            no_capture(&app, false);
            MEET_SHARING_ACTIVE.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        return r;
    }
    #[allow(unreachable_code)]
    {
        let _ = (app, token, title, sel);
        Err("这个系统不支持共享屏幕".into())
    }
}

/// macOS：挂一个空的 UnifiedCompact NSToolbar（38px），让红绿灯原生垂直居中在 38px 标题栏内
#[cfg(target_os = "macos")]
fn apply_mac_unified_header(w: &tauri::WebviewWindow) {
    let w2 = w.clone();
    let _ = w.run_on_main_thread(move || {
        if let Ok(ptr) = w2.ns_window() {
            if !ptr.is_null() {
                use objc2::msg_send;
                use objc2::runtime::{AnyClass, AnyObject};
                unsafe {
                    let win = ptr as *mut AnyObject;
                    if let (Some(tb_cls), Some(str_cls)) = (AnyClass::get(c"NSToolbar"), AnyClass::get(c"NSString")) {
                        let id: *mut AnyObject = msg_send![str_cls, stringWithUTF8String: c"sd-unified-tb".as_ptr()];
                        let alloc: *mut AnyObject = msg_send![tb_cls, alloc];
                        let tb: *mut AnyObject = msg_send![alloc, initWithIdentifier: id];
                        let _: () = msg_send![tb, setShowsBaselineSeparator: false];
                        let _: () = msg_send![win, setToolbar: tb];
                        // NSWindowToolbarStyleUnifiedCompact = 4（标准 38px 顶栏，红绿灯垂直居中）
                        let style: isize = 4;
                        let _: () = msg_send![win, setToolbarStyle: style];
                    }
                }
            }
        }
    });
}

/// 指定窗口进不进截屏（Windows: SetWindowDisplayAffinity；macOS: NSWindow.setSharingType）
fn set_window_no_capture(w: &tauri::WebviewWindow, on: bool) {
    #[cfg(windows)]
    {
        if let Ok(h) = w.hwnd() {
            use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};
            let _ = unsafe { SetWindowDisplayAffinity(windows::Win32::Foundation::HWND(h.0 as _), if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) };
        }
    }
    #[cfg(target_os = "macos")]
    {
        let w2 = w.clone();
        let _ = w.run_on_main_thread(move || {
            if let Ok(ptr) = w2.ns_window() {
                if !ptr.is_null() {
                    use objc2::msg_send;
                    use objc2::runtime::AnyObject;
                    // NSWindowSharingNone = 0, NSWindowSharingReadOnly = 1
                    let st: usize = if on { 0 } else { 1 };
                    unsafe {
                        let obj = ptr as *mut AnyObject;
                        let _: () = msg_send![obj, setSharingType: st];
                    }
                }
            }
        });
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (w, on);
}

/// 会议窗口进不进截屏
fn no_capture(app: &tauri::AppHandle, on: bool) {
    if let Some(w) = app.get_webview_window("meet") {
        set_window_no_capture(&w, on);
    }
}

#[tauri::command]
fn meet_stop() {
    #[cfg(any(target_os = "macos", windows))]
    crate::meet::stop();
}

// ---------------- 独立的远程终端窗口（ui/term.html，引擎在 termc.rs） ----------------

/// 打开到某台设备的终端窗口。每次点都开一个新窗口（窗口里还可以再开标签页）
#[tauri::command]
async fn open_term(app: tauri::AppHandle, device: String, name: String) -> R<()> {
    if device.contains('@') {
        return Err("别家站点上的设备暂时只支持远程控制".into());
    }
    let cfg = config::read();
    if !crate::tunnel_client::can_connect() {
        return Err("请先登录".into());
    }
    if device == cfg.id {
        return Err("不能连接本机".into());
    }
    if !device.bytes().all(|b| b.is_ascii_digit()) {
        return Err("设备码不对".into());
    }
    let name = if name.is_empty() || name == device { crate::tunnel_client::book()[device.as_str()]["remark"].as_str().filter(|s| !s.is_empty()).unwrap_or(&device).to_string() } else { name };
    let id = crate::termc::open(app.clone(), device.clone());
    let init = format!("window.__SD_TERM = {};", json!({ "id": id, "device": device, "name": name, "test": std::env::var("SUPERDESK_TERM_TEST").ok() }));
    let built = WebviewWindowBuilder::new(&app, format!("term-{id}"), WebviewUrl::App("term.html".into()))
        .additional_browser_args(WV2_ARGS)
        .title(format!("终端 · {name}"))
        .initialization_script(&init)
        .inner_size(920.0, 580.0)
        .min_inner_size(480.0, 300.0)
        .build();
    if let Err(e) = built {
        crate::termc::close(id);
        return Err(es(e));
    }
    Ok(())
}
#[tauri::command]
fn term_state(id: u32) -> R<Value> {
    crate::termc::state(id)
}
#[tauri::command]
async fn term_send(id: u32, msg: Value) -> R<()> {
    crate::tunnel_client::runtime().spawn(crate::termc::send(id, msg)).await.map_err(es)?
}
#[tauri::command]
async fn term_input(id: u32, term: u32, data: String) -> R<()> {
    crate::tunnel_client::runtime().spawn(crate::termc::input(id, term, data)).await.map_err(es)?
}
/// 终端窗口的复制 / 粘贴（只在用户按了复制、粘贴时调用）
#[tauri::command]
fn term_clip(set: Option<String>) -> R<String> {
    let mut c = arboard::Clipboard::new().map_err(es)?;
    match set {
        Some(t) => c.set_text(t).map(|_| String::new()).map_err(es),
        None => c.get_text().map_err(es),
    }
}
/// 自测：终端窗口把跑出来的结果交回来，打印后退出
#[tauri::command]
fn term_test_report(app: tauri::AppHandle, text: String) {
    println!("终端自测结果：{text}");
    app.exit(0);
}

/// 自己加的打洞 / 中继服务器（设置页）：读出来是一行一条
#[tauri::command]
fn ice_extra_get() -> String {
    config::read().ice_extra.replace(';', "\n")
}

/// 保存自己加的打洞 / 中继服务器。text 一行一条；写法不对返回原因。下一次建立连接时生效
#[tauri::command]
async fn ice_extra_set(text: String) -> R<()> {
    let norm = crate::signaling::normalize_ice_extra(&text)?;
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let args = vec!["--apply".to_string(), "--ice-extra".into(), norm];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        let mut cfg = config::load().map_err(es)?;
        cfg.ice_extra = norm;
        cfg.save().map_err(es)
    })
    .await
    .map_err(es)?
}

/// 另外挂靠的服务方（设置页）：text 一行一条“地址 接入密钥”，states 是被控端报的各家连接状态
#[tauri::command]
fn servers_extra_get() -> Value {
    json!({ "text": config::read().servers_extra.replace(';', "\n"), "states": status::read()["extra"] })
}

/// 保存另外挂靠的服务方。写法不对返回原因。被控端几秒内自己对上，不用重启
#[tauri::command]
async fn servers_extra_set(text: String) -> R<()> {
    let norm = crate::signaling::normalize_servers_extra(&text)?;
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let args = vec!["--apply".to_string(), "--servers-extra".into(), norm];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        let mut cfg = config::load().map_err(es)?;
        cfg.servers_extra = norm;
        cfg.save().map_err(es)
    })
    .await
    .map_err(es)?
}

/// 远程终端开 / 关：on / off
#[tauri::command]
async fn set_term_policy(policy: String) -> R<()> {
    if !matches!(policy.as_str(), "on" | "off") {
        return Err("参数不对".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let args = vec!["--apply".to_string(), "--term-policy".into(), policy];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        // 被控端每次开终端时现读配置文件，不用重启
        let mut cfg = config::load().map_err(es)?;
        cfg.term_policy = policy;
        cfg.save().map_err(es)
    })
    .await
    .map_err(es)?
}

/// 被控端的开关类设置：indicator（本机浮窗）/ mute（被控静音）/ ask（允许别人“请求连接”）
#[tauri::command]
async fn set_host_option(name: String, on: bool) -> R<()> {
    let flag = match name.as_str() {
        "indicator" => "--indicator",
        "ask" => "--ask",
        "mute" => "--mute-local",
        "blank" => "--blank-physical",
        "net" => "--net",
        _ => return Err("参数不对".into()),
    };
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let args = vec!["--apply".to_string(), flag.into(), if on { "on" } else { "off" }.into()];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        let _ = flag;
        let mut cfg = config::load().map_err(es)?;
        match name.as_str() {
            "indicator" => cfg.hide_indicator = !on,
            "ask" => cfg.no_ask = !on,
            "net" => cfg.net = on,
            "blank" => cfg.blank_physical = on,
            _ => cfg.mute_local = on,
        }
        cfg.save().map_err(es)
    })
    .await
    .map_err(es)?
}

/// 组网开放网段（协议 9.6）：本机开放给组网的网段，逗号分隔；空串 = 不开放。只在本机改，服务器改不了
#[tauri::command]
async fn set_net_subnets(subnets: String) -> R<String> {
    let norm = crate::mesh::join_subnets(&crate::mesh::parse_subnets(&subnets, None)?);
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let args = vec!["--apply".to_string(), "--net-subnets".into(), norm.clone()];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(norm) } else { Err("保存失败".into()) };
        }
        let mut cfg = config::load().map_err(es)?;
        cfg.net_subnets = norm.clone();
        cfg.save().map_err(es)?;
        Ok(norm)
    })
    .await
    .map_err(es)?
}

/// 别的设备（via）开放的某个网段：本机接不接受（on = 接受）。默认都不接受
#[tauri::command]
async fn set_net_route(net: String, via: String, on: bool) -> R<()> {
    let item = crate::mesh::parse_accept(&format!("{net}@{via}")).pop().ok_or("参数不对")?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut list: Vec<_> = crate::mesh::parse_accept(&config::read().net_routes).into_iter().filter(|x| *x != item).collect();
        if on {
            list.push(item);
        }
        let off = crate::mesh::join_accept(&list);
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let args = vec!["--apply".to_string(), "--net-routes".into(), off];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        let mut cfg = config::load().map_err(es)?;
        cfg.net_routes = off;
        cfg.save().map_err(es)
    })
    .await
    .map_err(es)?
}

/// 桌面壁纸给谁：account（只给同账号的控制端）/ all / off。被控端每次会话里现读配置，不用重启
#[tauri::command]
async fn set_wall_share(mode: String) -> R<()> {
    if !matches!(mode.as_str(), "account" | "all" | "off") {
        return Err("参数不对".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let args = vec!["--apply".to_string(), "--wall-share".into(), mode.clone()];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        let mut cfg = config::load().map_err(es)?;
        cfg.wall_share = mode;
        cfg.save().map_err(es)
    })
    .await
    .map_err(es)?
}

/// 隐私屏开 / 关：on / off
#[tauri::command]
async fn set_privacy_policy(policy: String) -> R<()> {
    if !matches!(policy.as_str(), "on" | "off") {
        return Err("参数不对".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let args = vec!["--apply".to_string(), "--privacy-policy".into(), policy];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        let mut cfg = config::load().map_err(es)?;
        cfg.privacy_policy = policy;
        cfg.save().map_err(es)
    })
    .await
    .map_err(es)?
}

/// 安全设置：连接时先锁屏 / 断开后自动锁屏
#[tauri::command]
async fn set_lock_policy(connect: bool, disconnect: bool) -> R<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let onoff = |b: bool| if b { "on" } else { "off" }.to_string();
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let args = vec!["--apply".to_string(), "--lock-connect".into(), onoff(connect), "--lock-disconnect".into(), onoff(disconnect)];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        let _ = onoff;
        // 被控端每次会话开始 / 结束时现读配置文件，不用重启
        let mut cfg = config::load().map_err(es)?;
        cfg.lock_on_connect = connect;
        cfg.lock_on_disconnect = disconnect;
        cfg.save().map_err(es)
    })
    .await
    .map_err(es)?
}

/// 隐私屏的样式：显示什么、是否禁用本机键鼠、有人连上是否自动开（被控端每次开隐私屏时现读配置，不用重启）
#[tauri::command]
async fn set_privacy_look(mode: String, block: bool, auto: bool, text: Option<String>) -> R<()> {
    let mode = crate::overlay::privacy_mode(&mode).to_string();
    let text: String = text.unwrap_or_default().chars().take(40).collect();
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        if crate::setup_win::is_installed() {
            let onoff = |b: bool| if b { "on" } else { "off" }.to_string();
            let args = vec!["--apply".to_string(), "--privacy-mode".into(), mode, "--privacy-block".into(), onoff(block), "--privacy-auto".into(), onoff(auto), "--privacy-text".into(), text];
            let code = crate::setup_win::run_elevated(&crate::setup_win::installed_exe(), &crate::setup_win::quote(&args)).map_err(es)?;
            return if code == 0 { Ok(()) } else { Err("保存失败".into()) };
        }
        let mut cfg = config::load().map_err(es)?;
        cfg.privacy_mode = mode;
        cfg.privacy_block = block;
        cfg.privacy_auto = auto;
        cfg.privacy_text = text;
        cfg.save().map_err(es)
    })
    .await
    .map_err(es)?
}

/// 主界面切换深浅色：记一份给被控端的本机浮窗用
#[tauri::command]
fn set_ui_theme(mode: String) -> R<()> {
    crate::overlay::save_ui_theme(&mode)
}

/// 隐私屏动态场景的预览图（data: 地址的 PNG）；不是动态场景就返回空
#[tauri::command]
async fn privacy_preview(mode: String, text: Option<String>) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || crate::scene::preview_png(mode.strip_prefix("scene:")?, &text.unwrap_or_default())).await.ok().flatten()
}

/// 显示设置被改动后，本机的人选“恢复原来的”（restore=true）还是“保留现在的”
#[tauri::command]
fn display_guard(restore: bool) -> Result<String, String> {
    crate::vdisplay::guard_act(restore)
}

/// 经由本机的端口隧道：当前开着的通道、正在转发的连接（含流量）、最近结束的连接（被控端写的 tunnels-in.json）
#[tauri::command]
fn tunnels_in() -> Value {
    let p = config::effective_path().with_file_name("tunnels-in.json");
    std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({ "links": [], "active": [], "ended": [] }))
}

#[tauri::command]
fn ft_state(id: u32) -> R<Value> {
    crate::ft::state(id)
}
#[tauri::command]
async fn ft_ls(id: u32, remote: bool, path: Option<String>) -> R<Value> {
    // 界面的命令跑在界面自己的运行时上，而连接在隧道那个运行时上：切过去再做
    crate::tunnel_client::runtime().spawn(crate::ft::ls(id, remote, path)).await.map_err(es)?
}
#[tauri::command]
async fn ft_places(id: u32, remote: bool) -> R<Value> {
    crate::tunnel_client::runtime().spawn(crate::ft::places(id, remote)).await.map_err(es)?
}
#[tauri::command]
async fn ft_mkdir(id: u32, remote: bool, dir: String, name: String) -> R<String> {
    crate::tunnel_client::runtime().spawn(crate::ft::mkdir(id, remote, dir, name)).await.map_err(es)?
}
#[tauri::command]
fn ft_send(id: u32, up: bool, from: String, to: String, items: Vec<Value>, sep: String) -> R<usize> {
    crate::ft::enqueue(id, up, from, to, items, sep)
}
#[tauri::command]
fn ft_cancel(id: u32, task: u32) -> R<()> {
    crate::ft::cancel(id, task)
}
#[tauri::command]
fn ft_pause(id: u32, paused: bool) -> R<()> {
    crate::ft::pause(id, paused)
}
#[tauri::command]
fn ft_clear(id: u32) -> R<()> {
    crate::ft::clear(id)
}

#[tauri::command]
fn book_set(id: String, patch: Value) {
    crate::tunnel_client::book_set(&id, &patch)
}
/// 组网（mesh.rs）：开关、本机虚拟 IP、能互通的设备和各条链路的状态
#[tauri::command]
fn mesh_state() -> Value {
    crate::mesh::state()
}
/// macOS：安装组网组件（mesh_mac.rs；弹一次系统的管理员密码框）。别的系统用不着
#[tauri::command]
async fn mesh_helper_install() -> R<()> {
    #[cfg(target_os = "macos")]
    {
        tauri::async_runtime::spawn_blocking(crate::mesh_mac::install_helper_elevated).await.map_err(es)?.map_err(es)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("这个系统不需要组网组件".into())
    }
}
/// 输密码的窗口点了“连接”：先和对方核对这个验证码 / 固定密码，对了并且勾了“记住密码”才记在本机（不同步到服务器）
#[tauri::command]
async fn pass_check(device: String, pass: String, remember: bool) -> R<()> {
    crate::tunnel_client::check_pass(&device, &pass, remember).await
}
/// 改 / 清掉本机记住的某台设备的访问密码（pass 为空 = 清掉）
#[tauri::command]
fn pass_set(device: String, pass: String) {
    crate::tunnel_client::pass_set(&device, &pass)
}
/// 忘掉钉住的这台设备的身份公钥（对方重装 / 重置后，核对过新指纹再点）
#[tauri::command]
fn ident_forget(id: String) {
    crate::identity::forget(&id)
}
#[tauri::command]
fn book_remove(id: String) {
    crate::tunnel_client::book_remove(&id)
}
#[tauri::command]
async fn tunnel_register(username: String, password: String, invite: String) -> R<()> {
    tauri::async_runtime::spawn_blocking(move || crate::tunnel_client::register(&username, &password, &invite)).await.map_err(es)?
}

// ---------- 别家站点（sites.rs） ----------
#[tauri::command]
fn sites_list() -> Value {
    crate::sites::list()
}
#[tauri::command]
async fn site_add(addr: String) -> R<()> {
    tauri::async_runtime::spawn_blocking(move || crate::sites::add(&addr).map(|_| ())).await.map_err(es)?
}
/// 检测一个地址是哪种服务中心、有哪些能力（不记任何东西）
#[tauri::command]
async fn center_probe(addr: String) -> R<Value> {
    tauri::async_runtime::spawn_blocking(move || crate::sites::probe(&addr)).await.map_err(es)?
}
#[tauri::command]
fn site_remove(site: String) {
    crate::sites::remove(&site)
}
/// invite 不为空 = 凭邀请码在那一家注册新账号
#[tauri::command]
async fn site_login(site: String, username: String, password: String, invite: String) -> R<()> {
    tauri::async_runtime::spawn_blocking(move || crate::sites::login(&site, &username, &password, &invite)).await.map_err(es)?
}
#[tauri::command]
fn site_logout(site: String) {
    crate::sites::logout(&site)
}
#[tauri::command]
async fn site_devices(site: String) -> R<Value> {
    crate::tunnel_client::runtime().spawn(async move { crate::sites::devices(&site).await }).await.map_err(es)?
}

// ---------- 端口隧道 ----------
#[tauri::command]
fn tunnel_state() -> Value {
    crate::tunnel_client::state()
}
#[tauri::command]
async fn tunnel_login(username: String, password: String) -> R<()> {
    tauri::async_runtime::spawn_blocking(move || crate::tunnel_client::login(&username, &password)).await.map_err(es)?
}
/// 账号管理、设备授权、改密码、操作记录：原样转给服务器，由服务器按当前账号的角色决定给不给做
#[tauri::command]
async fn server_call(msg: Value) -> R<Value> {
    if !msg["type"].is_string() {
        return Err("请求格式不对".into());
    }
    crate::tunnel_client::request(msg).await
}
#[tauri::command]
fn tunnel_logout() {
    crate::tunnel_client::logout()
}
#[tauri::command]
fn tunnel_add(kind: String, device: String, local_port: u16, target: String, name: Option<String>) -> R<()> {
    crate::tunnel_client::add(&kind, &device, local_port, &target, name.as_deref().unwrap_or_default())
}
#[tauri::command]
fn tunnel_rename(id: u64, name: String) {
    crate::tunnel_client::rename(id, &name)
}
/// “我的设备”页内预览用：在页面里嵌一个只看不操作的小画面需要的参数
#[tauri::command]
fn embed_params(app: tauri::AppHandle, device: String) -> R<Value> {
    let cfg = config::read();
    let token = crate::tunnel_client::token();
    if token.is_empty() {
        return Err("请先登录".into());
    }
    let pass = crate::tunnel_client::saved_pass(&device);
    let server = update::http_base(&cfg.server);
    // 和远控窗口一样用打包在程序里的页面（主窗口同源的 /r/），没有才从服务器加载
    let url = if app.asset_resolver().get("r/remote.html".into()).is_some() { "/r/remote.html?frame=1".to_string() } else { format!("{server}/?frame=1") };
    Ok(json!({ "url": url, "embed": { "token": token, "device": device, "mode": "office", "view": true, "files": false, "pass": pass, "preview": true, "server": server } }))
}
#[tauri::command]
fn tunnel_remove(id: u64) {
    crate::tunnel_client::remove(id)
}

#[tauri::command]
fn open_perm(kind: String) {
    #[cfg(target_os = "macos")]
    crate::perms::request(&kind);
    let _ = kind;
}

/// 后台已经把程序升级到新版本，而这个界面进程还是旧的：没有远控窗口开着时自动重启界面，换成新版。
///
/// 不用框架自带的 restart：实测它在这里不生效（旧进程一直活着，界面永远停在“正在自动升级”）。
/// 改成自己来——先交代系统“2 秒后把程序重新打开”，再退出当前进程。隔 2 秒是因为程序只允许运行一份，
/// 新的那份如果在旧的还没退干净时启动，会把自己当成重复启动而退出。
#[tauri::command]
fn restart_if_updated(app: tauri::AppHandle) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DONE: AtomicBool = AtomicBool::new(false);
    let on_disk = status::read()["version"].as_str().unwrap_or_default().to_string();
    if !update::newer(&on_disk, update::VERSION) || app.webview_windows().keys().any(|l| l.starts_with("remote-") || l.starts_with("plugin-") || l.starts_with("files-") || l.starts_with("term-")) || crate::ft::busy() {
        return false;
    }
    if DONE.swap(true, Ordering::SeqCst) {
        return true;
    }
    log::info!("界面版本 {} 落后于已安装的 {on_disk}，重启界面", update::VERSION);
    // 原来窗口是收在托盘里的，重启后也不弹出来
    let hidden = app.get_webview_window("main").is_some_and(|w| !w.is_visible().unwrap_or(true));
    if let Err(e) = relaunch_later(hidden) {
        log::warn!("安排重新打开失败：{e}");
        DONE.store(false, Ordering::SeqCst);
        return false;
    }
    app.exit(0);
    // 兜底：正常退出没走完的话，1 秒后直接结束进程
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(1));
        std::process::exit(0);
    });
    true
}

/// 2 秒后把程序重新打开（交给一个独立的系统进程去做，不随本进程退出而消失）
fn relaunch_later(hidden: bool) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        // …/SuperDesk.app/Contents/MacOS/SuperDesk → …/SuperDesk.app
        let exe = std::env::current_exe()?;
        let bundle = exe.ancestors().nth(3).map(|p| p.to_path_buf()).unwrap_or(exe);
        let script = format!("sleep 2; open -a \"$0\"{}", if hidden { " --args --hidden" } else { "" });
        std::process::Command::new("/bin/sh").arg("-c").arg(script).arg(bundle).spawn()?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let exe = if crate::setup_win::is_installed() { crate::setup_win::installed_exe() } else { std::env::current_exe()? };
        // ping 当作延时用（timeout 命令在没有控制台时不工作）；CREATE_NO_WINDOW 不闪黑框
        std::process::Command::new("cmd")
            .raw_arg(format!("/c ping -n 3 127.0.0.1 >nul & start \"\" \"{}\"{}", exe.display(), if hidden { " --hidden" } else { "" }))
            .creation_flags(0x0800_0000)
            .spawn()?;
    }
    let _ = hidden;
    Ok(())
}

/// 把主窗口叫出来（从托盘、从程序坞、或者再次双击图标时）
fn show_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

pub fn run() -> anyhow::Result<()> {
    // 自测时要和正在运行的正式版并存：设了这个环境变量就不做“只开一个”的检查
    let single = std::env::var_os("SUPERDESK_NO_SINGLE").is_none();
    // 后台问一次显卡能不能硬解真彩（Windows + NVIDIA），开远控窗口时要用
    #[cfg(any(windows, target_os = "macos"))]
    crate::ndec::warm();
    let builder = tauri::Builder::default();
    let builder = if !single {
        builder
    } else {
        // 已经在运行（多半是待在托盘里）时再次启动：不开第二个，把已有的窗口叫出来
        builder.plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if let Some(device) = args.iter().position(|a| a == "--connect").and_then(|i| args.get(i + 1)).cloned() {
                let (handle, view) = (app.clone(), args.iter().any(|a| a == "--view"));
                tauri::async_runtime::spawn(async move {
                    let _ = open_remote(handle, device.clone(), device, "office".into(), view, false, None, None, None).await;
                });
            } else if !args.iter().any(|a| a == "--hidden") {
                show_main(app);
            }
        }))
    };
    builder
        // 远控页面读写本机剪贴板（图片、文件）用的协议，只认远控窗口发来的请求（见 clipnative.rs）
        .register_asynchronous_uri_scheme_protocol(crate::clipnative::SCHEME, |ctx, req, responder| {
            use tauri::Manager;
            let wins = ctx.app_handle().webview_windows().keys().filter(|l| l.starts_with("remote-")).cloned().collect();
            crate::clipnative::handle(ctx.webview_label(), wins, req, move |r| responder.respond(r));
        })
        // 关掉主窗口不是退出，而是收进托盘（Windows 右下角 / macOS 菜单栏）。远控窗口照常关闭
        .on_window_event(|window, event| {
            if let (tauri::WindowEvent::CloseRequested { api, .. }, "main") = (event, window.label()) {
                api.prevent_close();
                let _ = window.hide();
            }
            // 文件传输窗口关了：断开它那条连接
            if let (tauri::WindowEvent::Destroyed, Some(id)) = (event, window.label().strip_prefix("files-").and_then(|s| s.parse::<u32>().ok())) {
                crate::ft::detach(id);
            }
            if let (tauri::WindowEvent::Destroyed, Some(id)) = (event, window.label().strip_prefix("term-").and_then(|s| s.parse::<u32>().ok())) {
                crate::termc::close(id);
            }
            // 会议窗口：共享期间点关闭弹窗确认；点最小化自动收起为悬浮窗；彻底销毁时停共享并关闭浮层
            if window.label() == "meet" {
                match event {
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        let sharing = MEET_SHARING_ACTIVE.load(std::sync::atomic::Ordering::Relaxed);
                        let force = MEET_FORCE_CLOSE.swap(false, std::sync::atomic::Ordering::Relaxed);
                        if sharing && !force {
                            api.prevent_close();
                            use tauri::Emitter;
                            let _ = window.app_handle().emit_to("meet", "meet-close-ask", true);
                        }
                    }
                    tauri::WindowEvent::Resized(_) => {
                        if MEET_SHARING_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
                            && window.is_minimized().unwrap_or(false)
                        {
                            let app_h = window.app_handle().clone();
                            tauri::async_runtime::spawn(async move {
                                let _ = meet_float_enter(app_h).await;
                            });
                        }
                    }
                    tauri::WindowEvent::Destroyed => {
                        MEET_SHARING_ACTIVE.store(false, std::sync::atomic::Ordering::Relaxed);
                        MEET_FORCE_CLOSE.store(false, std::sync::atomic::Ordering::Relaxed);
                        close_meet_overlays(window.app_handle());
                        #[cfg(any(target_os = "macos", windows))]
                        crate::meet::stop();
                    }
                    _ => {}
                }
            }
            // 会议室窗口被系统关掉了（不是从页面上退出）：屏幕常亮跟着关，把主窗口叫出来，主界面“设置”里能再进会议室模式
            if let (tauri::WindowEvent::Destroyed, "room") = (event, window.label()) {
                crate::roommode::keep_awake(false);
                show_main(window.app_handle());
            }
        })
        .invoke_handler(tauri::generate_handler![
            sites_list, site_add, center_probe, site_remove, site_login, site_logout, site_devices,
            get_state, open_console, open_browser, latest_version, save_settings, install_agent, uninstall_agent, open_perm, net_diagnose, tunnel_state, tunnel_login, tunnel_logout, tunnel_add, tunnel_remove, open_remote, book_set, book_remove, tunnel_register, set_access, refresh_code, net_quick, set_tunnel_policy, server_call, restart_if_updated, tunnel_rename, embed_params, set_control, tunnel_open, wall_get, plugins_list, plugin_install, plugin_remove, plugin_open,
            ident_forget, mesh_state, mesh_helper_install, set_net_subnets, set_net_route, pass_check, pass_set, open_files, ft_state, ft_ls, ft_mkdir, ft_send, ft_cancel, ft_pause, ft_clear, ft_test_report, ft_places,
            open_term, term_state, term_send, term_input, term_clip, term_test_report, set_term_policy, ice_extra_get, ice_extra_set, servers_extra_get, servers_extra_set, set_lock_policy, set_wall_share, tunnels_in, set_privacy_policy, set_host_option, display_guard, set_privacy_look, privacy_preview, set_ui_theme,
            open_meet, meet_targets, meet_share, meet_stop, meet_server, meet_auth, room_ticket, room_claim_code, room_mode, room_enter, room_exit,
            meet_float_enter, meet_float_exit, meet_float_resize, meet_float_sync, meet_float_get_state, meet_float_action, meet_chat_mode, meet_annotate_mode, meet_side_resize, meet_force_close
        ])
        .setup(|app| {
            crate::tunnel_client::start();
            // 命令行直达：superdesk --connect 设备码 [--view]，启动后直接打开那台设备的远控窗口（可用来做桌面快捷方式）
            let args: Vec<String> = std::env::args().collect();
            if let Some(device) = args.iter().position(|a| a == "--connect").and_then(|i| args.get(i + 1)).cloned() {
                let view = args.iter().any(|a| a == "--view");
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = open_remote(handle, device.clone(), device, "office".into(), view, false, None, None, None).await {
                        log::warn!("打开远控窗口失败：{e}");
                    }
                });
            }
            // --files 设备码：启动后直接打开那台设备的文件传输窗口。
            // 再加 --files-test 本机目录：窗口自己跑一遍“进目录、全选、发送、等完成”并把结果打印出来后退出（自测用）
            if let Some(device) = args.iter().position(|a| a == "--files").and_then(|i| args.get(i + 1)).cloned() {
                let handle = app.handle().clone();
                let test = args.iter().position(|a| a == "--files-test").and_then(|i| args.get(i + 1)).cloned();
                tauri::async_runtime::spawn(async move {
                    // 等登录状态连上服务器
                    for _ in 0..50 {
                        if crate::tunnel_client::state()["state"] == "online" {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                    *FILES_TEST.lock().unwrap() = test;
                    if let Err(e) = open_files(handle, device.clone(), device).await {
                        log::warn!("打开文件传输窗口失败：{e}");
                    }
                });
            }
            // --term 设备码：启动后直接打开那台设备的终端窗口（可做桌面快捷方式；环境变量 SUPERDESK_TERM_TEST 让窗口自测后退出）
            if let Some(device) = args.iter().position(|a| a == "--term").and_then(|i| args.get(i + 1)).cloned() {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    for _ in 0..50 {
                        if crate::tunnel_client::state()["state"] == "online" {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                    if let Err(e) = open_term(handle, device.clone(), device).await {
                        log::warn!("打开终端窗口失败：{e}");
                    }
                });
            }
            // --page 名字：启动后直接停在某一页（devices / favs / tunnels / net / local / settings）
            let page = args.iter().position(|a| a == "--page").and_then(|i| args.get(i + 1)).filter(|p| p.bytes().all(|b| b.is_ascii_lowercase() || b == b'~'));
            let url = match page {
                Some(p) => format!("{}#{p}", ui_page(app.handle(), "index.html")),
                None => ui_page(app.handle(), "index.html"),
            };
            let main = WebviewWindowBuilder::new(app, "main", WebviewUrl::App(url.into()))
                .additional_browser_args(WV2_ARGS)
                .title("SuperDesk")
                .inner_size(1000.0, 680.0)
                .min_inner_size(360.0, 480.0)
                // --hidden：登录后自启时只进托盘，不弹窗口
                .visible(!args.iter().any(|a| a == "--hidden"));
            // macOS：不要系统标题栏上的文字，内容铺到窗口最上面（红黄绿按钮浮在左侧栏上方），页头由页面自己画
            #[cfg(target_os = "macos")]
            let main = main.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true);
            main.build()?;
            // 会议室模式：主窗口收着，直接开全屏的会议室页面
            if crate::roommode::enabled() {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
                if let Err(e) = open_room(app.handle()) {
                    log::warn!("打开会议室页面失败：{e}");
                    show_main(app.handle());
                }
            }

            // 托盘图标：左键点击打开主界面，右键菜单里有“打开”和“退出”
            use tauri::menu::{Menu, MenuItem};
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
            let open = MenuItem::with_id(app, "open", "打开 SuperDesk", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出界面（被控端继续在后台运行）", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &quit])?;
            let mut tray = TrayIconBuilder::with_id("main").tooltip("SuperDesk").menu(&menu).show_menu_on_left_click(false);
            // macOS 菜单栏用单色模板图（系统按深浅自动染色，和系统图标一致）；Windows 托盘用彩色应用图标
            #[cfg(target_os = "macos")]
            let mono = crate::clipboard::decode_png(include_bytes!("../icons/tray-mac.png")).ok();
            #[cfg(not(target_os = "macos"))]
            let mono: Option<(Vec<u8>, u32, u32)> = None;
            if let Some((rgba, w, h)) = mono {
                tray = tray.icon(tauri::image::Image::new_owned(rgba, w, h)).icon_as_template(true);
            } else if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.on_menu_event(|app, e| match e.id.as_ref() {
                "open" => show_main(app),
                "quit" => app.exit(0),
                _ => {}
            })
            .on_tray_icon_event(|tray, e| {
                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                    show_main(tray.app_handle());
                }
            })
            .build(app)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .map_err(|e| anyhow::anyhow!("界面启动失败：{e}"))?
        .run(|_app, _event| {
            // macOS：窗口都收起来了，点程序坞图标时把主窗口叫出来
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _event {
                show_main(_app);
            }
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn 网址转码能还原() {
        assert_eq!(super::unescape("a%20b%E4%B8%AD%E6%96%87%0A%25"), "a b中文\n%");
        assert_eq!(super::unescape("100%"), "100%");
        assert_eq!(super::unescape("%zz%4"), "%zz%4");
        assert_eq!(super::unescape(""), "");
    }
}

/// 这个进程还在不在。查不了（权限不够，比如被控端是系统服务）的当作在
fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, STILL_ACTIVE};
        use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => {
                let mut code = 0u32;
                let alive = GetExitCodeProcess(h, &mut code).is_err() || code == STILL_ACTIVE.0 as u32;
                let _ = CloseHandle(h);
                alive
            }
            Err(_) => GetLastError() == ERROR_ACCESS_DENIED,
        }
    }
    #[cfg(unix)]
    unsafe {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // 0 号信号只查不发；EPERM（没权限）也说明进程在
        kill(pid as i32, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(1)
    }
}
