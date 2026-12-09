//! 被控端把当前状态写到配置目录下的 status.json，界面定时读它来显示“在线 / 离线 / 正在被控”
use serde_json::{json, Value};
use std::path::PathBuf;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

static ICE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// 服务器下发的 STUN / TURN 地址（只记地址，不记中继口令），界面做网络检测时用
pub fn set_ice(urls: Vec<String>) {
    *ICE.lock().unwrap() = urls;
}

static VIA: std::sync::Mutex<(String, String)> = std::sync::Mutex::new((String::new(), String::new()));

/// 借同内网的桥上线时：桥的地址，以及实际使用的服务器地址（指向桥）
pub fn set_via(bridge: &str, effective: &str) {
    *VIA.lock().unwrap() = (bridge.into(), effective.into());
}

/// 想主动报给服务器的诊断（不属于哪个远控会话的，比如桥接中继的统计）。信令循环每秒取走发出去
static REPORTS: std::sync::Mutex<Vec<(String, serde_json::Value)>> = std::sync::Mutex::new(Vec::new());

pub fn report(ev: &str, d: serde_json::Value) {
    let mut g = REPORTS.lock().unwrap();
    if g.len() < 50 {
        g.push((ev.to_string(), d));
    }
}

pub fn take_reports() -> Vec<(String, serde_json::Value)> {
    std::mem::take(&mut *REPORTS.lock().unwrap())
}

/// 本机正在当桥时的转发端口（0 = 没在当桥）。同内网的电脑可以经这个端口打开下载页装 SuperDesk
static BRIDGE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub fn set_bridge(port: u16) {
    BRIDGE.store(port as u32, std::sync::atomic::Ordering::Relaxed);
    touch();
}

/// 另外挂靠的服务方各自的状态：(地址, 状态, 说明, 正在被远控的会话数)
static EXTRA: std::sync::Mutex<Vec<(String, String, String, usize)>> = std::sync::Mutex::new(Vec::new());

pub fn set_extra(server: &str, state: &str, message: &str, sessions: usize) {
    {
        let mut g = EXTRA.lock().unwrap();
        let row = (server.to_string(), state.to_string(), message.to_string(), sessions);
        match g.iter_mut().find(|r| r.0 == server) {
            Some(r) if *r == row => return,
            Some(r) => *r = row,
            None => g.push(row),
        }
    }
    write();
}

/// 本机在各家用的设备码（和主服务方不一样时界面要显示出来）
static EXTRA_IDS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
pub fn set_extra_id(server: &str, id: &str) {
    let mut g = EXTRA_IDS.lock().unwrap();
    match g.iter_mut().find(|r| r.0 == server) {
        Some(r) => r.1 = id.to_string(),
        None => g.push((server.to_string(), id.to_string())),
    }
}

/// 只留下还在配置里的那几家
pub fn keep_extra(servers: &[String]) {
    let mut g = EXTRA.lock().unwrap();
    let n = g.len();
    g.retain(|r| servers.contains(&r.0));
    let changed = g.len() != n;
    drop(g);
    if changed {
        write();
    }
}

static LAST: std::sync::Mutex<(String, String, usize)> = std::sync::Mutex::new((String::new(), String::new(), 0));

/// state：online / connecting / offline
pub fn set(state: &str, message: &str, sessions: usize) {
    *LAST.lock().unwrap() = (state.into(), message.into(), sessions);
    write();
}

fn write() {
    let (state, message, sessions) = LAST.lock().unwrap().clone();
    if state.is_empty() {
        return;
    }
    let p = crate::config::path().with_file_name("status.json");
    // macOS 的录屏 / 辅助功能授权是给被控端这个后台组件的，只有它自己查得到，所以由它写进状态里给界面看
    #[cfg(target_os = "macos")]
    let perms = {
        let (screen, access) = crate::perms::status();
        json!({ "screen": screen, "access": access })
    };
    #[cfg(not(target_os = "macos"))]
    let perms = Value::Null;
    // 经别家服务方连进来的会话也算“有人在用”（自动升级据此让路）
    let extra = EXTRA.lock().unwrap().clone();
    let sessions = sessions + extra.iter().map(|r| r.3).sum::<usize>();
    let ids = EXTRA_IDS.lock().unwrap().clone();
    let extra: Vec<Value> = extra.iter().map(|r| json!({ "server": r.0, "state": r.1, "message": r.2, "sessions": r.3, "id": ids.iter().find(|i| i.0 == r.0).map(|i| i.1.clone()).unwrap_or_default() })).collect();
    let v = json!({ "extra": extra, "state": state, "message": message, "sessions": sessions, "perms": perms, "ice": *ICE.lock().unwrap(), "via": VIA.lock().unwrap().0, "effective": VIA.lock().unwrap().1, "bridge": BRIDGE.load(std::sync::atomic::Ordering::Relaxed), "access": crate::access::status(), "tunnelConns": crate::mux::STREAMS.load(std::sync::atomic::Ordering::Relaxed), "version": env!("CARGO_PKG_VERSION"), "pid": std::process::id(), "ts": now() });
    let _ = std::fs::write(p, v.to_string());
}

/// “关闭被控”的开关：配置目录下放一个标记文件。被控端看到它就断开服务器、不再接受任何连接，
/// 标记拿掉再连回去。用文件而不是改配置，是因为界面（普通权限）和被控端（Windows 上是系统服务）要都够得着
pub fn control_off() -> bool {
    control_mode_at(&crate::config::path()) == "off"
}

/// 被控的三档：all 全部可控（凭设备码 + 验证码也能连）/ account 仅同账号的设备可控 / off 关闭。
/// 存在配置目录下的 control-mode 文件里；老版本只有“关闭”一个开关（control-off 文件），也认
fn control_mode_at(cfg: &std::path::Path) -> &'static str {
    match std::fs::read_to_string(cfg.with_file_name("control-mode")).unwrap_or_default().trim() {
        "account" => "account",
        "off" => "off",
        "all" => "all",
        _ if cfg.with_file_name("control-off").exists() => "off",
        _ => "all",
    }
}

/// 被控端自己用
pub fn control_mode() -> &'static str {
    control_mode_at(&crate::config::path())
}

/// 界面用
pub fn control_mode_ui() -> &'static str {
    control_mode_at(&crate::config::effective_path())
}

pub fn set_control_mode(mode: &str) -> std::io::Result<()> {
    let cfg = crate::config::effective_path();
    let _ = std::fs::remove_file(cfg.with_file_name("control-off"));
    std::fs::write(cfg.with_file_name("control-mode"), mode)
}

/// 立刻重写一次（验证码换了之类）
pub fn touch() {
    write();
}

/// 每 5 秒重写一次：授权开关变了、界面能及时看到；时间戳也让界面知道被控端还活着
pub fn spawn_refresher() {
    std::thread::spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_secs(5));
        write();
    });
}

/// 界面读取；被控端进程不在了（文件太旧也算）就当作没运行
pub fn read() -> Value {
    let p: PathBuf = crate::config::effective_path().with_file_name("status.json");
    std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({ "state": "stopped", "message": "被控端没有运行", "sessions": 0 }))
}

/// 系统名 + 版本号 + 版次，如 “macOS 15.2 (24C101)” / “Windows 10 Pro 22H2 (19045.3803)”。取不到的部分留空
pub fn os_version() -> String {
    static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHE.get_or_init(os_version_now).clone()
}

#[cfg(target_os = "macos")]
fn os_version_now() -> String {
    let sysctl = |name: &std::ffi::CStr| {
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        let r = unsafe { libc::sysctlbyname(name.as_ptr(), buf.as_mut_ptr() as *mut libc::c_void, &mut len, std::ptr::null_mut(), 0) };
        if r != 0 {
            return String::new();
        }
        String::from_utf8_lossy(&buf[..len.min(buf.len())]).trim_end_matches('\0').to_string()
    };
    let (ver, build) = (sysctl(c"kern.osproductversion"), sysctl(c"kern.osversion"));
    match (ver.is_empty(), build.is_empty()) {
        (true, _) => "macOS".into(),
        (false, true) => format!("macOS {ver}"),
        (false, false) => format!("macOS {ver} ({build})"),
    }
}

#[cfg(windows)]
fn os_version_now() -> String {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    let Ok(k) = winreg::RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion") else { return "Windows".into() };
    let text = |name: &str| k.get_value::<String, _>(name).unwrap_or_default();
    let (mut product, build) = (text("ProductName"), text("CurrentBuildNumber"));
    // Windows 11 的注册表里产品名仍写着 Windows 10，靠内部版本号区分
    if build.parse::<u32>().is_ok_and(|b| b >= 22000) {
        product = product.replace("Windows 10", "Windows 11");
    }
    if product.is_empty() {
        product = "Windows".into();
    }
    // 版次：新系统是 DisplayVersion（22H2），老一点的是 ReleaseId（1909），Windows 7 是补丁包名（Service Pack 1）
    let edition = [text("DisplayVersion"), text("ReleaseId"), text("CSDVersion")].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
    let ubr = k.get_value::<u32, _>("UBR").map(|n| format!(".{n}")).unwrap_or_default();
    let mut s = product;
    if !edition.is_empty() {
        s.push(' ');
        s.push_str(&edition);
    }
    if !build.is_empty() {
        s.push_str(&format!(" ({build}{ubr})"));
    }
    s
}

#[cfg(not(any(target_os = "macos", windows)))]
fn os_version_now() -> String {
    // 发行版的名字和版本（如 "Ubuntu 24.04.1 LTS"）：/etc/os-release 的 PRETTY_NAME
    let pretty = std::fs::read_to_string("/etc/os-release").ok().and_then(|t| {
        t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim().trim_matches('"').to_string()))
    });
    pretty.filter(|v| !v.is_empty()).unwrap_or_else(|| std::env::consts::OS.to_string())
}

/// 被控端的环境指纹：注册成功后随第一批诊断数据发给服务器（等同网页端的 env）。
/// 会枚举显示器，放到阻塞线程里调。拿不到的字段留空
pub fn boot_info(via: &str) -> Value {
    let mut features: Vec<&str> = Vec::new();
    if cfg!(feature = "ui") {
        features.push("ui");
    }
    if cfg!(feature = "win7") {
        features.push("win7");
    }
    if cfg!(feature = "soft-h264") {
        features.push("soft-h264");
    }
    if cfg!(feature = "software-fallback") {
        features.push("software-fallback");
    }
    // 哪些是我们建的虚拟屏（macOS，可能不止一块；Windows 的虚拟屏是当主屏用的，看 vd.on）
    let displays: Vec<Value> = crate::displays::list()
        .iter()
        .map(|d| json!({
            "id": d.id, "name": d.name, "primary": d.primary, "w": d.pw, "h": d.ph,
            "scale": (d.scale * 100.0).round() / 100.0, "virtual": crate::vdisplay::is_virtual(&d.id),
        }))
        .collect();
    #[cfg(target_os = "macos")]
    let perms = {
        let (screen, access) = crate::perms::status();
        json!({ "screen": screen, "access": access })
    };
    #[cfg(not(target_os = "macos"))]
    let perms = Value::Null;
    // 采集方式和编码器按构建目标是定死的；实际用硬件还是软件编码、H.264 还是 H.265 要到会话里才知道（见会话的 sess.pipe 事件）
    let (capture, encoder) = if cfg!(target_os = "macos") {
        ("ScreenCaptureKit", "VideoToolbox")
    } else if cfg!(all(windows, feature = "win7")) {
        ("传统截屏", "Media Foundation / OpenH264")
    } else if cfg!(all(windows, feature = "soft-h264")) {
        ("Windows.Graphics.Capture", "Media Foundation / OpenH264")
    } else if cfg!(windows) {
        ("Windows.Graphics.Capture", "Media Foundation")
    } else {
        ("", "")
    };
    json!({
        "ver": env!("CARGO_PKG_VERSION"), "os": os_version(), "arch": std::env::consts::ARCH, "platform": crate::update::PLATFORM,
        "features": features, "debug": cfg!(debug_assertions),
        "displays": displays, "vd": crate::vdisplay::status(), "perms": perms,
        "capture": capture, "encoder": encoder, "encoders": crate::video::encoder_inventory(),
        "lastExit": crate::flight::last_exit(), "via": via, "pid": std::process::id(),
        "controlMode": control_mode(), "accessMode": crate::access::status()["mode"],
    })
}
