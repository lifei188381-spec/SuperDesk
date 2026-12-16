//! 隐私屏 + 画笔标注（被控端）。
//!
//! 隐私屏：控制端一键让这台电脑的物理屏幕变黑（或显示一行提示），坐在电脑前的人看不到远程操作，
//! 而我们采集、发给控制端的仍是真实桌面。做法是在每块屏幕上盖一个置顶的全屏窗口，并让采集把它排除掉：
//!   - Windows：`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`（Windows 10 2004 起才有）。
//!     DXGI 桌面复制、WGC、GDI 截屏都遵守这个标记。更老的系统（包括 Windows 7）设置会失败，
//!     这时窗口根本不显示，直接告诉控制端“这台不支持”，绝不出现把黑屏推给控制端的情况。
//!   - macOS：窗口 `sharingType = none`，并在 ScreenCaptureKit 的过滤器里按窗口号排除（见 video/mac_vt.rs）。
//!     遮罩窗口先以全透明的状态建出来，等采集按新的过滤器重建好之后才变黑。
//!
//! 画笔：控制端在画面上画线，笔迹用相对画面的 0~1 坐标发过来，这边在一个透明、鼠标穿透、置顶的窗口里画出来。
//! 这个窗口**进入**采集画面，控制端能看到确认。
//!
//! 两个功能的窗口都由一个子进程（同一个程序带 `--overlay` 启动）来开：macOS 上窗口必须在主线程上建，
//! 被控端主线程另有用处；而且子进程从标准输入读命令，被控端进程不管怎么退出（包括崩溃、被杀），
//! 管道一断子进程就自己退出，遮罩随之消失。
//!
//! 自动解除：开隐私屏的会话断开、线路掉线（WebRTC 进入 disconnected）时解除；
//! 被控端本机按 Ctrl+Alt+Shift+X（Mac 上 ⌃⌥⇧X）紧急解除并清掉笔迹。
//!
//! 协议（输入数据通道）：
//!   控制端 → `{t:'privacy', on:true|false, mode:'black'|'text', text?, block?}`
//!   被控端 → `{t:'privacy', on, supported, error, mode, block, reason?}`（reason：被动解除的原因）
//!   控制端 → `{t:'draw', op:'begin', id, x, y, c:'#rrggbb', w:相对画面高度的线宽, fade?:秒}`
//!            `{t:'draw', op:'move', id, p:[x1,y1,x2,y2,...]}` / `{op:'end', id}` / `{op:'del', id}` / `{op:'clear'}`
//!   被控端 → `{t:'draw', op:'cleared', reason}`（本机紧急解除时）
use serde_json::{json, Value};
#[cfg(any(windows, target_os = "macos"))]
use std::collections::{HashMap, HashSet};
#[cfg(any(windows, target_os = "macos"))]
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(any(windows, target_os = "macos"))]
use std::sync::Mutex;
use tokio::sync::mpsc::UnboundedSender;

/// 本机紧急解除的组合键（显示给人看的写法）
pub const HOTKEY: &str = if cfg!(target_os = "macos") { "⌃⌥⇧X（Control+Option+Shift+X）" } else { "Ctrl+Alt+Shift+X" };

/// macOS：采集要排除的窗口号，以及它每变一次加一的代数。采集按新代数重建好以后把 APPLIED 设成这一代
static EXCLUDE_GEN: AtomicU32 = AtomicU32::new(0);
/// 隐私屏开着（macOS 上遮罩进程会把本机的指针藏起来，但远端还要照常看到指针）
static PRIVACY_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn privacy_active() -> bool {
    PRIVACY_ON.load(std::sync::atomic::Ordering::Relaxed)
}

/// 隐私屏开着时，本机指针藏不藏：所有会话都由控制端自己画指针才藏；
/// 有人要把指针画进画面（观看、游戏视角、老客户端）就放出来，不然他画面里就没有指针了。
/// 指针画法变了（cursor.rs 里 BAKED 变化）时调用
pub fn sync_cursor() {
    #[cfg(target_os = "macos")]
    {
        if !privacy_active() {
            return;
        }
        let mut st = ST.lock().unwrap();
        if st.privacy.is_none() || st.proc.is_none() {
            return;
        }
        let _ = write_cmd(&mut st, &json!({ "cmd": "cursor", "hide": !crate::cursor::need_baked() }));
    }
}
static APPLIED_GEN: AtomicU32 = AtomicU32::new(0);
/// 正在跑的屏幕采集个数（macOS）：没有采集时就不用等它重建
static STREAMS: AtomicU32 = AtomicU32::new(0);
#[cfg(target_os = "macos")]
static EXCLUDE: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// 采集要排除的窗口号（macOS 采集建过滤器时调用）
#[cfg(target_os = "macos")]
pub fn excluded_windows() -> (u32, Vec<u32>) {
    let list = EXCLUDE.lock().unwrap();
    (EXCLUDE_GEN.load(Ordering::SeqCst), list.clone())
}
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn exclude_generation() -> u32 {
    EXCLUDE_GEN.load(Ordering::SeqCst)
}
/// 采集已按这一代的排除名单开始出画面
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn mark_applied(gen: u32) {
    APPLIED_GEN.fetch_max(gen, Ordering::SeqCst);
}
/// 一个屏幕采集的登记（建好时 +1，结束时 -1）
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct StreamGuard;
impl StreamGuard {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn new() -> Self {
        STREAMS.fetch_add(1, Ordering::SeqCst);
        StreamGuard
    }
}
impl Drop for StreamGuard {
    fn drop(&mut self) {
        STREAMS.fetch_sub(1, Ordering::SeqCst);
    }
}

// ---------------- 子进程管理 ----------------

#[cfg(any(windows, target_os = "macos"))]
struct Proc {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    serial: u64,
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Default)]
struct State {
    proc: Option<Proc>,
    serial: u64,
    next_rid: u64,
    waiting: HashMap<u64, std::sync::mpsc::Sender<Value>>,
    /// 开着隐私屏的会话
    privacy: Option<String>,
    privacy_mode: String,
    /// 画过笔迹的会话
    drawers: HashSet<String>,
    /// 各会话发消息给控制端的口子
    notify: HashMap<String, UnboundedSender<String>>,
    /// 本机浮窗（谁在观看 / 控制）开着
    indicator: bool,
    /// 会议共享的图层（摄像头小窗、图片）摆在屏幕上
    meet: bool,
}

#[cfg(any(windows, target_os = "macos"))]
static ST: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(|| Mutex::new(State::default()));

/// 图层 / 遮罩子进程的进程号（在跑的话）。会议里共享应用时它的窗口（摄像头小窗、图片）也要采进去，见 sharepick.rs
pub fn child_pid() -> Option<u32> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let mut st = ST.lock().unwrap();
        let p = st.proc.as_mut()?;
        if matches!(p.child.try_wait(), Ok(None)) {
            return Some(p.child.id());
        }
    }
    None
}

#[cfg(any(windows, target_os = "macos"))]
fn ensure_proc(st: &mut State) -> Result<(), String> {
    if let Some(p) = st.proc.as_mut() {
        if matches!(p.child.try_wait(), Ok(None)) {
            return Ok(());
        }
        st.proc = None;
    }
    let exe = std::env::current_exe().map_err(|e| format!("找不到程序自身：{e}"))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--overlay")
        .arg(std::process::id().to_string())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|e| format!("启动遮罩进程失败：{e}"))?;
    let stdin = child.stdin.take().ok_or("遮罩进程没有输入管道")?;
    let stdout = child.stdout.take().ok_or("遮罩进程没有输出管道")?;
    st.serial += 1;
    let serial = st.serial;
    std::thread::Builder::new()
        .name("overlay-out".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    log::debug!("遮罩进程：{line}");
                    continue;
                };
                if let Some(rid) = v["rid"].as_u64() {
                    if let Some(tx) = ST.lock().unwrap().waiting.remove(&rid) {
                        let _ = tx.send(v);
                    }
                } else if v["ev"] == "hotkey" {
                    log::info!("本机按了紧急解除键：关掉隐私屏、清除笔迹");
                    local_release("被控端本机按了紧急解除键");
                } else if v["ev"] == "ask" {
                    // 本机的人在浮窗上回答了“请求连接”（ask.rs）
                    crate::ask::decide(v["sid"].as_str().unwrap_or_default(), v["ok"] == true);
                } else if v["ev"] == "kick" {
                    // 本机的人在浮窗上点了“断开”（sid 为空 = 全部断开）
                    crate::viewers::kick(v["sid"].as_str().unwrap_or_default());
                } else if v["ev"] == "privacy-rewin" {
                    // 屏幕块数变了，子进程按新布局另建了一套遮罩：让采集排除新窗口后再变黑（不能在读输出的线程里等回话）
                    #[cfg(target_os = "macos")]
                    {
                        let wins: Vec<u32> = v["wins"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u32)).collect()).unwrap_or_default();
                        std::thread::spawn(move || rewin(wins));
                    }
                } else if v["ev"] == "log" {
                    log::info!("遮罩进程：{}", v["s"].as_str().unwrap_or_default());
                }
            }
            // 子进程没了：如果隐私屏还算开着，告诉控制端已经解除
            let mut st = ST.lock().unwrap();
            if st.proc.as_ref().is_some_and(|p| p.serial == serial) {
                st.proc = None;
                st.waiting.clear();
                PRIVACY_ON.store(false, std::sync::atomic::Ordering::Relaxed);
                if let Some(owner) = st.privacy.take() {
                    log::warn!("遮罩进程意外退出，隐私屏已解除");
                    clear_exclude();
                    if let Some(tx) = st.notify.get(&owner) {
                        let _ = tx.send(json!({ "t": "privacy", "on": false, "supported": true, "error": "遮罩进程意外退出", "reason": "遮罩进程意外退出" }).to_string());
                    }
                }
                st.drawers.clear();
                st.meet = false;
            }
        })
        .map_err(|e| e.to_string())?;
    st.proc = Some(Proc { child, stdin, serial });
    log::info!("遮罩进程已启动");
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn write_cmd(st: &mut State, v: &Value) -> Result<(), String> {
    ensure_proc(st)?;
    let p = st.proc.as_mut().unwrap();
    let mut s = v.to_string();
    s.push('\n');
    p.stdin.write_all(s.as_bytes()).and_then(|_| p.stdin.flush()).map_err(|e| format!("给遮罩进程发命令失败：{e}"))
}

/// 发一条命令并等它回话
#[cfg(any(windows, target_os = "macos"))]
fn request(mut v: Value, timeout: std::time::Duration) -> Result<Value, String> {
    let rx = {
        let mut st = ST.lock().unwrap();
        st.next_rid += 1;
        let rid = st.next_rid;
        v["rid"] = json!(rid);
        let (tx, rx) = std::sync::mpsc::channel();
        st.waiting.insert(rid, tx);
        if let Err(e) = write_cmd(&mut st, &v) {
            st.waiting.remove(&rid);
            return Err(e);
        }
        rx
    };
    rx.recv_timeout(timeout).map_err(|_| "遮罩进程没有回应".to_string())
}

/// 没人用了就让子进程退出（关掉输入管道它就自己退出）
#[cfg(any(windows, target_os = "macos"))]
fn maybe_stop(st: &mut State) {
    if st.privacy.is_none() && st.drawers.is_empty() && !st.indicator && !st.meet {
        if let Some(mut p) = st.proc.take() {
            drop(p.stdin);
            std::thread::spawn(move || {
                // 给它一点时间自己退；不退就强制结束
                for _ in 0..20 {
                    if matches!(p.child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                let _ = p.child.kill();
                let _ = p.child.wait();
            });
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn clear_exclude() {
    #[cfg(target_os = "macos")]
    EXCLUDE.lock().unwrap().clear();
}

// ---------------- 给会话用的接口 ----------------

/// 登记一个会话发消息给控制端的口子（被动解除时通知它）
pub fn register(sid: &str, tx: UnboundedSender<String>) {
    #[cfg(any(windows, target_os = "macos"))]
    ST.lock().unwrap().notify.insert(sid.to_string(), tx);
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (sid, tx);
}

/// 处理控制端的 `{t:'privacy'}`，返回要回给它的消息。会阻塞（等子进程、等采集重建），放在阻塞线程里调用
pub fn privacy(sid: &str, m: &Value) -> Value {
    let on = m["on"] == true;
    let mode = privacy_mode(m["mode"].as_str().unwrap_or_default());
    #[cfg(any(windows, target_os = "macos"))]
    {
        if on {
            match privacy_on(sid, mode, m) {
                Ok(v) => v,
                Err((supported, e)) => {
                    log::warn!("开隐私屏失败：{e}");
                    json!({ "t": "privacy", "on": false, "supported": supported, "error": e, "mode": mode })
                }
            }
        } else {
            privacy_off(None);
            json!({ "t": "privacy", "on": false, "supported": true, "error": "", "mode": mode })
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (sid, on);
        json!({ "t": "privacy", "on": false, "supported": false, "error": "这个系统上的被控端不支持隐私屏", "mode": mode })
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn privacy_on(sid: &str, mode: &str, m: &Value) -> Result<Value, (bool, String)> {
    use std::time::{Duration, Instant};
    let text = m["text"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or("此电脑正在被远程协助，请勿操作").chars().take(200).collect::<String>();
    let block = m["block"] == true;
    let image = if mode == "image" { privacy_image().map(|p| p.to_string_lossy().to_string()) } else { None };
    if mode == "image" && image.is_none() {
        return Err((true, "还没有上传隐私屏保图片".into()));
    }
    let r = request(json!({ "cmd": "privacy", "on": true, "mode": mode, "text": text, "hint": format!("紧急解除：{HOTKEY}"), "block": block, "image": image }), Duration::from_secs(5))
        .map_err(|e| (true, e))?;
    if r["supported"] == false || r["ok"] != true {
        let supported = r["supported"] != false;
        let e = r["error"].as_str().unwrap_or("遮罩窗口没能建起来").to_string();
        let mut st = ST.lock().unwrap();
        if st.privacy.is_none() {
            maybe_stop(&mut st);
        }
        return Err((supported, e));
    }
    // macOS：把遮罩窗口加进采集的排除名单，等采集按新名单重建好再让它变黑
    #[cfg(target_os = "macos")]
    {
        let wins: Vec<u32> = r["wins"].as_array().map(|a| a.iter().filter_map(|v| v.as_u64().map(|n| n as u32)).collect()).unwrap_or_default();
        let gen = {
            let mut ex = EXCLUDE.lock().unwrap();
            *ex = wins.clone();
            EXCLUDE_GEN.fetch_add(1, Ordering::SeqCst) + 1
        };
        if STREAMS.load(Ordering::SeqCst) > 0 {
            let t0 = Instant::now();
            while APPLIED_GEN.load(Ordering::SeqCst) < gen {
                if t0.elapsed() > Duration::from_secs(6) {
                    let _ = request(json!({ "cmd": "privacy", "on": false }), Duration::from_secs(3));
                    clear_exclude();
                    return Err((true, "采集没能按时排除遮罩窗口，为避免把黑屏推给控制端，已取消".into()));
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            log::info!("采集已排除遮罩窗口 {wins:?}（等了 {} 毫秒）", t0.elapsed().as_millis());
        }
        let _ = request(json!({ "cmd": "show" }), Duration::from_secs(3)).map_err(|e| (true, e))?;
    }
    #[cfg(windows)]
    let _ = Instant::now();
    let mut st = ST.lock().unwrap();
    PRIVACY_ON.store(true, std::sync::atomic::Ordering::Relaxed);
    // 本机指针：都由控制端自己画时才藏（见 sync_cursor）。隐私屏真开成了才发，失败的路径上不会藏着收不回来
    #[cfg(target_os = "macos")]
    let _ = write_cmd(&mut st, &json!({ "cmd": "cursor", "hide": !crate::cursor::need_baked() }));
    if let Some(prev) = st.privacy.replace(sid.to_string()) {
        if prev != sid {
            if let Some(tx) = st.notify.get(&prev) {
                let _ = tx.send(json!({ "t": "privacy", "on": false, "supported": true, "reason": "另一个控制端接管了隐私屏" }).to_string());
            }
        }
    }
    st.privacy_mode = mode.to_string();
    log::info!("隐私屏已开启（{mode}{}）", if r["block"] == true { "，禁用本机键鼠" } else { "" });
    Ok(json!({
        "t": "privacy", "on": true, "supported": true, "error": r["blockError"].as_str().unwrap_or(""),
        "mode": mode, "block": r["block"] == true, "hotkey": HOTKEY,
    }))
}

/// 屏幕布局变了以后的新遮罩：加进采集排除名单，等采集按新名单重建后再让它变黑；超时就关掉隐私屏并告诉控制端
#[cfg(target_os = "macos")]
fn rewin(wins: Vec<u32>) {
    use std::time::{Duration, Instant};
    let gen = {
        let mut ex = EXCLUDE.lock().unwrap();
        *ex = wins.clone();
        EXCLUDE_GEN.fetch_add(1, Ordering::SeqCst) + 1
    };
    let t0 = Instant::now();
    while STREAMS.load(Ordering::SeqCst) > 0 && APPLIED_GEN.load(Ordering::SeqCst) < gen {
        if t0.elapsed() > Duration::from_secs(6) {
            log::warn!("屏幕布局变化后采集没能按时排除新遮罩，关掉隐私屏");
            local_release("屏幕布局变了，隐私屏没能跟上，已自动关闭");
            return;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    log::info!("屏幕布局变了：采集已排除新遮罩 {wins:?}");
    let _ = request(json!({ "cmd": "show" }), Duration::from_secs(3));
}

/// 浮窗弹不弹得出来（遮罩子进程起不起得来）。“请求连接”要本机的人回答，弹不出来就得马上告诉对方
pub fn ready() -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let mut st = ST.lock().unwrap();
        match ensure_proc(&mut st) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("本机浮窗弹不出来：{e}");
                false
            }
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    false
}

/// 本机浮窗：列出正在观看 / 控制这台电脑的人，以及等本机回答的“请求连接”（带 ask 的那一行）；空列表就收起。
/// head / mini：副标题和折起来时的文字，空 = 按连接数写
pub fn indicator(items: Value, head: &str, mini: &str) {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let mut st = ST.lock().unwrap();
        let list = items.as_array().cloned().unwrap_or_default();
        let mut cmd = json!({ "cmd": "indicator", "head": head, "mini": mini });
        let on = !list.is_empty();
        if !on && !st.indicator {
            return;
        }
        st.indicator = on;
        if on || st.proc.is_some() {
            cmd["items"] = Value::Array(list);
            let _ = write_cmd(&mut st, &cmd);
        }
        if !on {
            maybe_stop(&mut st);
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (items, head, mini);
}

/// 会议共享（meet.rs）时主讲人摆的图层：摄像头小窗、图片真的显示在这台电脑的屏幕上，采集到的屏幕自然带着它们。
/// layers 是 [{id, kind: 'cam' | 'img', x, y, w, round, img}]（位置和宽度是相对主屏的比例），空数组 = 全部收掉。
/// 返回摄像头的状态：ok / unsupported / denied / none / busy，没有摄像头图层时是空的
#[cfg_attr(not(feature = "ui"), allow(dead_code))]
pub fn meet_layers(layers: Value) -> String {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let on = layers.as_array().is_some_and(|a| !a.is_empty());
        {
            let mut st = ST.lock().unwrap();
            if !on && (!st.meet || st.proc.is_none()) {
                st.meet = false;
                return String::new();
            }
            st.meet = on;
        }
        // 第一次打开摄像头要一两秒（Windows 上在遮罩进程的界面线程里开）
        let r = request(json!({ "cmd": "meet-layers", "layers": layers }), std::time::Duration::from_secs(8));
        if !on {
            maybe_stop(&mut ST.lock().unwrap());
        }
        return match r {
            Ok(v) => v["cam"].as_str().unwrap_or_default().to_string(),
            Err(e) => {
                log::warn!("会议图层：{e}");
                String::new()
            }
        };
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = layers;
        String::new()
    }
}

/// 给图层用的一张图片（PNG / JPEG 的原始字节）。先传图片，再在 meet_layers 里用它的编号
#[cfg_attr(not(feature = "ui"), allow(dead_code))]
pub fn meet_image(id: &str, bytes: &[u8]) {
    #[cfg(any(windows, target_os = "macos"))]
    {
        use base64::Engine;
        let mut st = ST.lock().unwrap();
        st.meet = true;
        if let Err(e) = write_cmd(&mut st, &json!({ "cmd": "meet-img", "id": id, "data": base64::engine::general_purpose::STANDARD.encode(bytes) })) {
            log::warn!("会议图层：{e}");
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (id, bytes);
}

/// 关隐私屏。`only` 给了会话号时，只有它是开隐私屏的那个会话才关
#[cfg(any(windows, target_os = "macos"))]
fn privacy_off(only: Option<&str>) -> bool {
    {
        let st = ST.lock().unwrap();
        match (&st.privacy, only) {
            (None, _) => return false,
            (Some(o), Some(s)) if o != s => return false,
            _ => {}
        }
    }
    let _ = request(json!({ "cmd": "privacy", "on": false }), std::time::Duration::from_secs(3));
    clear_exclude();
    let mut st = ST.lock().unwrap();
    st.privacy = None;
    PRIVACY_ON.store(false, std::sync::atomic::Ordering::Relaxed);
    log::info!("隐私屏已关闭");
    maybe_stop(&mut st);
    true
}

/// 处理控制端的 `{t:'draw'}`（不等回话）
pub fn draw(sid: &str, m: &Value) {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let mut v = m.clone();
        v["cmd"] = json!("draw");
        v["owner"] = json!(sid);
        if let Some(id) = m["id"].as_str().map(String::from).or_else(|| m["id"].as_u64().map(|n| n.to_string())) {
            v["id"] = json!(format!("{sid}/{id}"));
        }
        let mut st = ST.lock().unwrap();
        if m["op"] == "clear" && !st.drawers.contains(sid) {
            return;
        }
        st.drawers.insert(sid.to_string());
        if let Err(e) = write_cmd(&mut st, &v) {
            log::warn!("画笔：{e}");
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (sid, m);
}

/// 线路掉线（还没彻底断开）：先把这个会话开的隐私屏解除，并告诉控制端（线路恢复后它能看到）
pub fn connection_lost(sid: &str) {
    #[cfg(any(windows, target_os = "macos"))]
    if privacy_off(Some(sid)) {
        log::info!("会话 {sid} 线路掉线，隐私屏已自动解除");
        if let Some(tx) = ST.lock().unwrap().notify.get(sid) {
            let _ = tx.send(json!({ "t": "privacy", "on": false, "supported": true, "reason": "线路掉线，隐私屏已自动解除" }).to_string());
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = sid;
}

/// 会话结束：解除它开的隐私屏、清掉它画的笔迹
pub fn session_end(sid: &str) {
    #[cfg(any(windows, target_os = "macos"))]
    {
        if privacy_off(Some(sid)) {
            log::info!("会话 {sid} 结束，隐私屏已自动解除");
        }
        let mut st = ST.lock().unwrap();
        st.notify.remove(sid);
        if st.drawers.remove(sid) {
            let _ = write_cmd(&mut st, &json!({ "cmd": "draw", "op": "clear", "owner": sid }));
        }
        maybe_stop(&mut st);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = sid;
}

/// 本机紧急解除（子进程那边已经把窗口都关了），通知所有控制端
#[cfg(any(windows, target_os = "macos"))]
fn local_release(reason: &str) {
    clear_exclude();
    let mut st = ST.lock().unwrap();
    let had_privacy = st.privacy.take().is_some();
    PRIVACY_ON.store(false, std::sync::atomic::Ordering::Relaxed);
    let had_draw = !st.drawers.is_empty();
    st.drawers.clear();
    for tx in st.notify.values() {
        if had_privacy {
            let _ = tx.send(json!({ "t": "privacy", "on": false, "supported": true, "reason": reason }).to_string());
        }
        if had_draw {
            let _ = tx.send(json!({ "t": "draw", "op": "cleared", "reason": reason }).to_string());
        }
    }
    maybe_stop(&mut st);
}

// ---------------- 子进程入口 ----------------

/// `--overlay 父进程号`：遮罩子进程。从标准输入读命令，标准输入断了（父进程退出）就退出
pub fn child_main() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    return crate::overlay_mac::run();
    #[cfg(windows)]
    return crate::overlay_win::run();
    #[cfg(not(any(windows, target_os = "macos")))]
    anyhow::bail!("这个系统不支持遮罩窗口")
}

/// 子进程往父进程回话（一行一条 JSON）
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn emit(v: Value) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

/// 笔迹颜色 `#rrggbb` → (r, g, b)，不认识的用红色
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn parse_color(s: &str) -> (u8, u8, u8) {
    let h = s.trim_start_matches('#');
    if h.len() == 6 {
        if let Ok(n) = u32::from_str_radix(h, 16) {
            return ((n >> 16) as u8, (n >> 8) as u8, n as u8);
        }
    }
    (255, 59, 48)
}

/// 控制端发来的点列（0~1 的相对坐标，成对）
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn points(m: &Value) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    if let (Some(x), Some(y)) = (m["x"].as_f64(), m["y"].as_f64()) {
        out.push((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)));
    }
    if let Some(a) = m["p"].as_array() {
        for c in a.chunks_exact(2) {
            if let (Some(x), Some(y)) = (c[0].as_f64(), c[1].as_f64()) {
                out.push((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)));
            }
        }
    }
    out
}

/// 隐私屏的显示方式：black 纯黑 / text 提示文字 / theme:xxx 预设主题（渐变底 + 提示文字）/ image 自己上传的图片
pub fn privacy_mode(m: &str) -> &'static str {
    match m {
        "text" => "text",
        "image" => "image",
        "theme:aurora" => "theme:aurora",
        "theme:ocean" => "theme:ocean",
        "theme:dusk" => "theme:dusk",
        "theme:mist" => "theme:mist",
        // 动态场景（scene.rs）
        "scene:update" => "scene:update",
        "scene:bsod" => "scene:bsod",
        "scene:chkdsk" => "scene:chkdsk",
        "scene:term" => "scene:term",
        "scene:matrix" => "scene:matrix",
        "scene:clock" => "scene:clock",
        "scene:nosignal" => "scene:nosignal",
        "scene:dnd" => "scene:dnd",
        _ => "black",
    }
}

/// 预设主题的渐变色（上、下，0xRRGGBB）
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn theme_colors(mode: &str) -> Option<(u32, u32)> {
    Some(match mode {
        "theme:aurora" => (0x0f2027, 0x2c5364),
        "theme:ocean" => (0x1e3c72, 0x0b1a3a),
        "theme:dusk" => (0x42275a, 0x1d1b2f),
        "theme:mist" => (0x3a6073, 0x16222a),
        _ => return None,
    })
}

/// 本机存的隐私屏保图片（控制端上传的），没有就是 None
pub fn privacy_image() -> Option<std::path::PathBuf> {
    ["jpg", "png"].iter().map(|e| crate::config::path().with_file_name(format!("privacy-image.{e}"))).find(|p| p.exists())
}

/// 保存控制端上传的隐私屏保图片（JPEG / PNG，不超过 4MB）
pub fn save_privacy_image(bytes: &[u8]) -> Result<(), String> {
    let ext = if bytes.starts_with(&[0xff, 0xd8]) {
        "jpg"
    } else if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47]) {
        "png"
    } else {
        return Err("只支持 JPG / PNG 图片".into());
    };
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("图片不能超过 4MB".into());
    }
    for e in ["jpg", "png"] {
        let _ = std::fs::remove_file(crate::config::path().with_file_name(format!("privacy-image.{e}")));
    }
    std::fs::write(crate::config::path().with_file_name(format!("privacy-image.{ext}")), bytes).map_err(|e| e.to_string())?;
    log::info!("隐私屏保图片已更新（{} KB）", bytes.len() / 1024);
    Ok(())
}


// ---------------- 浮窗跟随主界面的深浅色 ----------------
// 主界面切换主题时（ui.rs 的 set_ui_theme）记一份：Mac 写在配置目录的 ui-theme 文件里；
// Windows 写在当前用户的注册表 HKCU\Software\SuperDesk\UiTheme（被控端以 SYSTEM 身份运行，到 HKEY_USERS 下各用户里找）。
// 取值 dark（默认）/ light / system（跟随系统）

/// 浮窗用深色还是浅色
pub fn ui_dark() -> bool {
    match ui_theme().as_str() {
        "light" => false,
        "system" => system_dark(),
        _ => true,
    }
}

fn ui_theme() -> String {
    #[cfg(windows)]
    {
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_USERS};
        let read = |k: winreg::RegKey| k.get_value::<String, _>("UiTheme").ok();
        if let Some(v) = winreg::RegKey::predef(HKEY_CURRENT_USER).open_subkey("Software\\SuperDesk").ok().and_then(read) {
            return v;
        }
        let hku = winreg::RegKey::predef(HKEY_USERS);
        for sid in hku.enum_keys().flatten().filter(|k| k.starts_with("S-1-5-21-") && !k.ends_with("_Classes")) {
            if let Some(v) = hku.open_subkey(format!("{sid}\\Software\\SuperDesk")).ok().and_then(read) {
                return v;
            }
        }
        String::new()
    }
    #[cfg(not(windows))]
    std::fs::read_to_string(crate::config::path().with_file_name("ui-theme")).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// 系统现在是不是深色模式
fn system_dark() -> bool {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/defaults").args(["read", "-g", "AppleInterfaceStyle"]).output().map(|o| String::from_utf8_lossy(&o.stdout).contains("Dark")).unwrap_or(false)
    }
    #[cfg(windows)]
    {
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_USERS};
        const P: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
        let read = |k: winreg::RegKey| k.get_value::<u32, _>("AppsUseLightTheme").ok();
        let hku = winreg::RegKey::predef(HKEY_USERS);
        let light = winreg::RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(P)
            .ok()
            .and_then(read)
            .or_else(|| hku.enum_keys().flatten().filter(|k| k.starts_with("S-1-5-21-") && !k.ends_with("_Classes")).find_map(|sid| hku.open_subkey(format!("{sid}\\{P}")).ok().and_then(read)));
        light == Some(0)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    true
}

/// 界面切换主题时调用：记下来给浮窗用
pub fn save_ui_theme(mode: &str) -> Result<(), String> {
    let mode = match mode {
        "light" | "system" => mode,
        _ => "dark",
    };
    #[cfg(windows)]
    {
        let (k, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).create_subkey("Software\\SuperDesk").map_err(|e| e.to_string())?;
        k.set_value("UiTheme", &mode).map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    std::fs::write(crate::config::path().with_file_name("ui-theme"), mode).map_err(|e| e.to_string())
}
