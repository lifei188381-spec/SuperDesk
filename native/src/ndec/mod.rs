//! 原生解码（客户端的远控窗口）：画面不交给网页内核解，由本机程序用系统的解码器（显卡）解、直接画到窗口上。
//! Windows：Media Foundation + DirectComposition（win.rs，H.265）；macOS：VideoToolbox + CALayer（mac.rs，H.265 / H.264，含 4:4:4 真彩）。
//!
//! 为什么：WebView2 的 WebCodecs 在部分显卡上解 H.265 只有关键帧能解，紧跟着的增量帧就报“Decoding error.”
//! （例如部分 RTX 40 系显卡 + WebView2 158），而 WebRTC 自己的 H.265 在 Edge 内核里是关掉的。网易 UU 等原生客户端
//! 都是自己解码、自己显示。这里照同样的路子做，但只接管“解码 + 显示”这一段：
//!
//! - 连接、键鼠、声音、数据通道仍然是页面里的 RTCPeerConnection，不动。
//! - 被控端照旧把 H.265 装进“H.264 外壳”发来（见 video/hevcwrap.rs），页面在编码帧变换里拆壳（web/h265wc.js），
//!   拆出来的 H.265 帧经本机 WebSocket（只听 127.0.0.1，随机端口 + 每个窗口一个随机令牌）交给这里。
//! - 这里用 Media Foundation 的 HEVC 解码器（系统的“HEVC 视频扩展”，走显卡）解成 D3D11 纹理，
//!   经 D3D11 视频处理器画到 DirectComposition 交换链上；交换链挂在远控窗口上、排在 WebView2 子窗口的**下面**。
//!   远控窗口建成透明的，页面把画面区域的背景设成透明，于是看到的是下面的原生画面，工具栏、菜单、提示照旧盖在上面，
//!   键鼠也照旧由页面处理。
//!
//! 页面 → 这里：首条 `{"t":"hello","token":…}`；之后二进制帧 = [标志(bit0 关键帧, bit1 H.264), 序号高, 序号低, 帧(Annex-B)…]；
//! `{"t":"rect",x,y,w,h,d}` 画面元素在窗口里的位置（物理像素；d = 页面的缩放比例）；`{"t":"vis","on":bool}` 画面区域是否可见。
//! 这里 → 页面：`{"t":"ready",dec,hw}`、`{"t":"size",w,h}` 画面尺寸、`{"t":"kf"}` 要关键帧、`{"t":"stats",…}`、`{"t":"fail",why}`。
//!
//! Windows + NVIDIA 显卡：H.265 4:4:4（真彩）由显卡驱动的 NVDEC 硬解（nvdec.rs；系统的解码接口和 WebView2 在 NVIDIA 上都只能硬解 4:2:0）。
//! 这条路不用开试验开关：启动时在单独的进程里问一次显卡能不能解（warm），能的话远控窗口登记时带上 `only444`，
//! 页面只在真彩会话里把帧交过来，普通画质照旧由网页内核解。
//!
//! Windows 上其余的（普通 H.265 也交给本机解）是试验功能：环境变量 SUPERDESK_NDEC=1 或配置目录里有名为 `ndec` 的文件才开；macOS 上默认开（真彩只能走这里）。
//! SUPERDESK_NDEC=0 两边都强制关。
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::Manager;
use tokio_tungstenite::tungstenite::Message;

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod hevc;
#[cfg(any(all(windows, target_pointer_width = "64"), test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod nvdec;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;
#[cfg(target_os = "macos")]
use mac as plat;
#[cfg(windows)]
use win as plat;

/// 页面发来的东西（交给解码线程）。Windows 那边只解 H.265、不按缩放比例换算，h264 / d 用不上
#[cfg_attr(windows, allow(dead_code))]
pub enum Msg {
    Au { key: bool, h264: bool, data: Vec<u8> },
    Rect { x: f64, y: f64, w: f64, h: f64, d: f64 },
    Vis(bool),
    Close,
}

#[cfg(target_os = "macos")]
pub use mac::selftest;
#[cfg(all(windows, target_pointer_width = "64"))]
pub use win::selftest;

/// 本机能不能用 NVDEC 解真彩（warm 在后台问出来的；还没问完当作不能）
#[cfg(windows)]
static NV444: OnceLock<bool> = OnceLock::new();

/// 客户端启动时调用：后台问一次“NVIDIA 显卡能不能硬解 H.265 4:4:4”。问的过程要加载显卡驱动的库、建 CUDA 上下文
/// （占一百多兆内存，驱动有毛病时还可能崩），所以放在单独的进程里（--nvdec-probe），本进程只看它说了什么
pub fn warm() {
    #[cfg(all(windows, target_pointer_width = "64"))]
    {
        if std::env::var("SUPERDESK_NDEC").as_deref() == Ok("0") {
            return;
        }
        std::thread::Builder::new()
            .name("nvdec-probe".into())
            .spawn(|| {
                let ok = nv_probe_child();
                let _ = NV444.set(ok);
            })
            .ok();
    }
}

#[cfg(all(windows, target_pointer_width = "64"))]
fn nv_probe_child() -> bool {
    use std::os::windows::process::CommandExt;
    // 没装 NVIDIA 驱动的机器：不用起进程
    let sys = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into()).join("System32");
    if !sys.join("nvcuvid.dll").exists() || !sys.join("nvcuda.dll").exists() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let child = std::process::Command::new(exe)
        .arg("--nvdec-probe")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            log::info!("NVDEC 真彩硬解：起不了检测进程（{e}）");
            return false;
        }
    };
    // 最多等 20 秒（驱动卡住时不能让它一直挂着）
    let t0 = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if t0.elapsed() < Duration::from_secs(20) => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                log::warn!("NVDEC 真彩硬解：检测进程 20 秒没有结果，按不可用处理");
                return false;
            }
        }
    }
    let mut out = String::new();
    if let Some(mut o) = child.stdout.take() {
        use std::io::Read;
        let _ = o.read_to_string(&mut out);
    }
    let out = out.trim();
    match out.strip_prefix("OK ") {
        Some(desc) => {
            log::info!("NVDEC 真彩硬解可用：{desc}");
            true
        }
        None => {
            // 检测进程崩了的话什么都没输出
            log::info!("NVDEC 真彩硬解不可用：{}", if out.is_empty() { "检测进程没有输出（可能崩溃了）" } else { out.trim_start_matches("NO ") });
            false
        }
    }
}

/// --nvdec-probe：在这个进程里真的问一次，结果打到标准输出（"OK 说明" / "NO 原因"）
#[cfg(all(windows, target_pointer_width = "64"))]
pub fn nv_probe_print() {
    match nvdec::probe() {
        Ok(d) => println!("OK {d}"),
        Err(e) => println!("NO {e:#}"),
    }
}

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static PORT: OnceLock<Option<u16>> = OnceLock::new();
/// （令牌，窗口标签）
static TOKENS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// 开关：Windows 试验阶段默认关，macOS 默认开
fn enabled() -> bool {
    match std::env::var("SUPERDESK_NDEC").as_deref() {
        Ok("0") => false,
        Ok(_) => true,
        Err(_) => cfg!(target_os = "macos") || crate::config::path().with_file_name("ndec").exists(),
    }
}

/// 给一个将要打开的远控窗口登记原生解码：开关打开、本机有 HEVC 解码器时返回交给页面的 `{port, token}`，否则 None
/// （页面就走原来的路：WebCodecs 或普通 H.264）
pub fn register(app: &tauri::AppHandle, label: &str) -> Option<Value> {
    // all：所有画面都交给本机解（Mac 默认；Windows 是试验开关）。nv：只有真彩交给本机（Windows + NVIDIA）
    let all = enabled() && plat::available();
    #[cfg(windows)]
    let nv = std::env::var("SUPERDESK_NDEC").as_deref() != Ok("0") && NV444.get().copied().unwrap_or(false);
    #[cfg(not(windows))]
    let nv = false;
    if !all && !nv {
        return None;
    }
    let _ = APP.set(app.clone());
    let port = (*PORT.get_or_init(start))?;
    let token: String = (0..32).map(|_| format!("{:x}", rand::random::<u8>() & 15)).collect();
    let mut t = TOKENS.lock().unwrap();
    // 关掉的窗口留下的令牌顺手清掉
    t.retain(|(_, l)| app.get_webview_window(l).is_some());
    t.push((token.clone(), label.to_string()));
    // c444：这边的解码器能解 4:4:4（真彩），页面就不用自己再检测；c444h264：H.264 的 4:4:4 也能解（Mac 两种都行，NVDEC 只有 H.265）；
    // only444：只有真彩会话才把帧交过来，普通画质页面照旧自己解
    Some(json!({ "port": port, "token": token, "c444": cfg!(target_os = "macos") || nv, "c444h264": cfg!(target_os = "macos"), "only444": !all }))
}

/// 起本机 WebSocket 服务，返回端口
fn start() -> Option<u16> {
    let l = match std::net::TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
            log::warn!("原生解码：本机服务起不来：{e}");
            return None;
        }
    };
    let port = l.local_addr().ok()?.port();
    l.set_nonblocking(true).ok()?;
    crate::tunnel_client::runtime().spawn(async move {
        let l = match tokio::net::TcpListener::from_std(l) {
            Ok(l) => l,
            Err(e) => return log::warn!("原生解码：本机服务起不来：{e}"),
        };
        loop {
            let Ok((s, _)) = l.accept().await else { continue };
            let _ = s.set_nodelay(true);
            tokio::spawn(conn(s));
        }
    });
    log::info!("原生解码：本机服务在 127.0.0.1:{port}");
    Some(port)
}

async fn conn(s: tokio::net::TcpStream) {
    let Ok(ws) = tokio_tungstenite::accept_async(s).await else { return };
    let (mut tx, mut rx) = ws.split();
    // 第一条必须是带令牌的 hello，5 秒内不来就断
    let Ok(Some(Ok(Message::Text(first)))) = tokio::time::timeout(Duration::from_secs(5), rx.next()).await else { return };
    let hello: Value = serde_json::from_str(first.as_str()).unwrap_or_default();
    let token = hello["token"].as_str().unwrap_or_default();
    let label = TOKENS.lock().unwrap().iter().find(|(t, _)| !token.is_empty() && t == token).map(|(_, l)| l.clone());
    let Some(label) = label else {
        log::warn!("原生解码：令牌不对，拒绝连接");
        return;
    };
    let (dtx, drx) = std::sync::mpsc::channel::<Msg>();
    let (otx, mut orx) = tokio::sync::mpsc::unbounded_channel::<String>();
    #[cfg(windows)]
    {
        let Some(hwnd) = APP.get().and_then(|a| a.get_webview_window(&label)).and_then(|w| w.hwnd().ok()).map(|h| h.0 as isize) else { return };
        std::thread::Builder::new().name("ndec".into()).spawn(move || win::run(hwnd, drx, otx)).ok();
    }
    #[cfg(target_os = "macos")]
    {
        let Some(app) = APP.get().cloned() else { return };
        let l = label.clone();
        std::thread::Builder::new().name("ndec".into()).spawn(move || mac::run(app, l, drx, otx)).ok();
    }
    log::info!("原生解码：窗口 {label} 接上了");
    tokio::spawn(async move {
        while let Some(m) = orx.recv().await {
            if tx.send(Message::text(m)).await.is_err() {
                break;
            }
        }
        let _ = tx.close().await;
    });
    while let Some(Ok(m)) = rx.next().await {
        let msg = match m {
            Message::Binary(b) if b.len() > 3 => Msg::Au { key: b[0] & 1 != 0, h264: b[0] & 2 != 0, data: b[3..].to_vec() },
            Message::Text(t) => {
                let v: Value = serde_json::from_str(t.as_str()).unwrap_or_default();
                match v["t"].as_str() {
                    Some("rect") => Msg::Rect {
                        x: v["x"].as_f64().unwrap_or(0.0),
                        y: v["y"].as_f64().unwrap_or(0.0),
                        w: v["w"].as_f64().unwrap_or(0.0),
                        h: v["h"].as_f64().unwrap_or(0.0),
                        d: v["d"].as_f64().unwrap_or(0.0),
                    },
                    Some("vis") => Msg::Vis(v["on"].as_bool().unwrap_or(true)),
                    Some("bye") => break,
                    _ => continue,
                }
            }
            Message::Close(_) => break,
            _ => continue,
        };
        if dtx.send(msg).is_err() {
            break; // 解码线程已经退出（出错时它会先告诉页面）
        }
    }
    let _ = dtx.send(Msg::Close);
    log::info!("原生解码：窗口 {label} 断开");
}
