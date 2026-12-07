//! 端口隧道，控制端一侧（跑在界面进程里）：
//! 在本机 127.0.0.1 上开端口，把连进来的 TCP 连接经隧道送到被控端，由被控端去连它内网里的目标。
//! 两种用法：固定转发（本机端口 → 对端内网的某个 主机:端口），和 SOCKS5 代理（浏览器等工具走它即可访问对端整个内网）。
//! 通道优先点对点（WebRTC，打不通自动走 TURN 中继）；15 秒连不上再改走服务器的 WebSocket 转发。
use crate::mux::{self, Mux};
use crate::tunnel::{apply_signal, new_pc, Handler};
use crate::{config, update};
use futures_util::{SinkExt, StreamExt};
use rtc::statistics::StatsSelector;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_tungstenite::tungstenite::Message;
use webrtc::peer_connection::{RTCIceServer, RTCPeerConnectionState};

#[derive(Serialize, Deserialize, Clone)]
pub struct Def {
    pub id: u64,
    /// forward：固定转发；socks：SOCKS5 代理
    pub kind: String,
    pub device: String,
    #[serde(default)]
    pub device_name: String,
    pub local_port: u16,
    /// 固定转发的目标 “主机:端口”；SOCKS5 时为空
    #[serde(default)]
    pub target: String,
    /// 自己起的名字（比如“财务数据库”）
    #[serde(default)]
    pub name: String,
}

#[derive(Clone)]
struct Link {
    mux: Arc<Mux>,
    /// direct 点对点直连 / relay 经 UDP 中继 / tcp 经服务器 TCP 转发
    kind: &'static str,
    /// 对方限时授权的到期时间（Unix 秒）；对方设置了免同意时为空
    until: Option<u64>,
}

struct Running {
    task: tokio::task::JoinHandle<()>,
    error: String,
}

#[derive(Default)]
struct Inner {
    token: String,
    /// need_login / connecting / online
    state: String,
    message: String,
    devices: Vec<Value>,
    ice: Vec<RTCIceServer>,
    out: Option<mpsc::UnboundedSender<String>>,
    pending_session: Option<oneshot::Sender<Result<String, String>>>,
    routes: HashMap<String, mpsc::UnboundedSender<Value>>,
    defs: Vec<Def>,
    running: HashMap<u64, Running>,
    links: HashMap<String, Link>,
    /// 正在等对方点“同意”的设备
    waiting: std::collections::HashSet<String>,
    /// 当前登录的账号：{id, name, role}
    user: Value,
    /// 发给服务器、等回执的请求
    replies: HashMap<String, oneshot::Sender<Result<Value, String>>>,
    /// 等设备回话的访客密码核对（按这一轮的编号认，见 guest_proof）
    pair_wait: HashMap<String, oneshot::Sender<Value>>,
}

struct Client {
    inner: Mutex<Inner>,
    wake: Notify,
    connect_lock: tokio::sync::Mutex<()>,
    rt: tokio::runtime::Runtime,
}

static CLIENT: OnceLock<Arc<Client>> = OnceLock::new();

fn client() -> &'static Arc<Client> {
    CLIENT.get_or_init(|| {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().thread_name("tunnel").build().expect("tokio");
        Arc::new(Client { inner: Mutex::default(), wake: Notify::new(), connect_lock: Default::default(), rt })
    })
}

fn file(name: &str) -> std::path::PathBuf {
    config::path().with_file_name(name)
}

fn save_defs(defs: &[Def]) {
    let _ = std::fs::write(file("tunnels.json"), serde_json::to_vec_pretty(defs).unwrap_or_default());
}

fn save_token(token: &str) {
    let p = file("console-token");
    if token.is_empty() {
        let _ = std::fs::remove_file(p);
        return;
    }
    let _ = std::fs::write(&p, token);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
}

/// 界面启动时调用一次：读回登录令牌和隧道列表，连上服务器，把本地端口开起来
pub fn start() {
    let c = client();
    {
        let mut g = c.inner.lock().unwrap();
        g.token = std::fs::read_to_string(file("console-token")).unwrap_or_default().trim().to_string();
        g.defs = std::fs::read(file("tunnels.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        g.state = if g.token.is_empty() { "need_login".into() } else { "connecting".into() };
    }
    c.rt.spawn(signaling_loop());
    c.rt.spawn(idle_reaper());
    let defs = c.inner.lock().unwrap().defs.clone();
    for d in defs {
        start_listener(d);
    }
}

/// 到某台设备的通道连续 10 分钟没有任何连接在用，就把它关掉；下次有人用隧道时再建（一两秒的事）。
/// 不关的话通道会一直挂着：对方那台电脑会一直被当成“有人在用”，白占着连接，老版本的被控端还会因此一直不升级
async fn idle_reaper() {
    let mut idle: HashMap<String, std::time::Instant> = HashMap::new();
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let mut close = Vec::new();
        {
            let mut g = client().inner.lock().unwrap();
            idle.retain(|d, _| g.links.contains_key(d));
            for (d, l) in g.links.iter() {
                if l.mux.is_closed() || l.mux.active.load(Ordering::Relaxed) > 0 {
                    idle.remove(d);
                } else if idle.entry(d.clone()).or_insert_with(std::time::Instant::now).elapsed() > Duration::from_secs(600) {
                    close.push(d.clone());
                }
            }
            for d in &close {
                if let Some(l) = g.links.remove(d) {
                    l.mux.shutdown();
                }
                idle.remove(d);
            }
        }
        for d in close {
            log::info!("到 {d} 的隧道通道已空闲 10 分钟，先关掉，下次用到时再建");
        }
    }
}

// ---------------- 信令（以控制端身份）----------------

async fn signaling_loop() {
    let c = client();
    loop {
        let token = c.inner.lock().unwrap().token.clone();
        if token.is_empty() {
            c.inner.lock().unwrap().state = "need_login".into();
            c.wake.notified().await;
            continue;
        }
        let server = config::read().server;
        if server.is_empty() {
            c.inner.lock().unwrap().message = "还没有设置服务器地址".into();
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }
        if let Err(e) = signaling_once(&server, &token).await {
            let mut g = c.inner.lock().unwrap();
            g.message = e;
            if g.state != "need_login" {
                g.state = "connecting".into();
            }
        }
        {
            let mut g = c.inner.lock().unwrap();
            g.out = None;
            g.routes.clear();
            g.devices.clear();
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

async fn signaling_once(server: &str, token: &str) -> Result<(), String> {
    let c = client();
    let url = format!("{}/ws", server.trim_end_matches('/'));
    let (ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(&url))
        .await
        .map_err(|_| "连接服务器超时".to_string())?
        .map_err(|e| format!("连不上服务器：{e}"))?;
    let (mut sink, mut stream) = ws.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(s) = out_rx.recv().await {
            if sink.send(Message::Text(s.into())).await.is_err() {
                break;
            }
        }
    });
    let _ = out_tx.send(json!({ "type": "auth", "token": token }).to_string());
    let result = loop {
        // 100 秒没有任何消息（服务器每 30 秒有心跳）就当连接已失效，断开重连
        let Ok(next) = tokio::time::timeout(Duration::from_secs(100), stream.next()).await else { break Err("与服务器的连接已失效".to_string()) };
        let Some(Ok(msg)) = next else { break Err("与服务器的连接断开".to_string()) };
        let Message::Text(text) = msg else { continue };
        let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
        let mut g = c.inner.lock().unwrap();
        match m["type"].as_str().unwrap_or_default() {
            "ok" => {
                g.ice = crate::signaling::parse_ice(&m["ice"]);
                g.out = Some(out_tx.clone());
                g.state = "online".into();
                g.message.clear();
                g.user = m["user"].clone();
                // 把本机登记到这个账号名下（“我的设备”里的同账号设备就是这么来的）
                let cfg = config::read();
                if cfg.id.len() == 9 && !cfg.secret.is_empty() {
                    let _ = out_tx.send(json!({ "type": "device-bind", "rid": format!("bind{}", rand::random::<u32>()), "device": cfg.id, "secret": cfg.secret }).to_string());
                }
                drop(g);
                sync_userdata(&m["userdata"]);
                continue;
            }
            "reply" => {
                if let Some(w) = m["rid"].as_str().and_then(|r| g.replies.remove(r)) {
                    let _ = w.send(if m["ok"] == true { Ok(m["data"].clone()) } else { Err(m["error"].as_str().unwrap_or("请求失败").to_string()) });
                }
            }
            "denied" => {
                // 令牌过期或密码改过了：要重新登录
                g.token.clear();
                g.state = "need_login".into();
                save_token("");
                break Err("登录已失效，请重新登录".into());
            }
            "devices" => g.devices = m["list"].as_array().cloned().unwrap_or_default(),
            "ice" => g.ice = crate::signaling::parse_ice(&m["ice"]),
            "session" => {
                if let (Some(w), Some(sid)) = (g.pending_session.take(), m["sid"].as_str()) {
                    let _ = w.send(Ok(sid.to_string()));
                }
            }
            "pair" => {
                if let Some(w) = m["data"]["sid"].as_str().and_then(|s| g.pair_wait.remove(s)) {
                    let _ = w.send(m["data"].clone());
                }
            }
            "error" => {
                if let Some(w) = g.pending_session.take() {
                    let _ = w.send(Err(m["message"].as_str().unwrap_or("服务器拒绝了请求").to_string()));
                }
            }
            "signal" => {
                if let Some(tx) = m["sid"].as_str().and_then(|s| g.routes.get(s)) {
                    let _ = tx.send(m["data"].clone());
                }
            }
            "end" => {
                if let Some(sid) = m["sid"].as_str() {
                    g.routes.remove(sid);
                }
            }
            _ => {}
        }
    };
    writer.abort();
    result
}

/// 收藏和隧道配置跟着账号走：服务器上有就以服务器为准（换了电脑登录能拿回来），没有就把本机现有的传上去
fn sync_userdata(ud: &Value) {
    match ud.get("book").filter(|v| v.is_object()) {
        Some(b) => {
            let _ = std::fs::write(file("book.json"), b.to_string());
        }
        None => {
            // 第一次用设备簿：把以前的“收藏”搬进来，归到“常用”这个分组
            let mut b = book();
            let favs = ud.get("favorites").and_then(|v| v.as_array()).cloned().unwrap_or_else(old_favorites);
            for f in favs {
                if let Some(id) = f["id"].as_str() {
                    b[id] = json!({ "name": f["name"], "platform": f["platform"], "tag": "常用" });
                }
            }
            save_book(&b);
        }
    }
    match ud.get("tunnels").and_then(|v| serde_json::from_value::<Vec<Def>>(v.clone()).ok()) {
        Some(remote) => {
            let (stop, start) = {
                let mut g = client().inner.lock().unwrap();
                let stop: Vec<u64> = g.defs.iter().filter(|d| !remote.iter().any(|r| r.id == d.id)).map(|d| d.id).collect();
                let start: Vec<Def> = remote.iter().filter(|r| !g.defs.iter().any(|d| d.id == r.id)).cloned().collect();
                for id in &stop {
                    if let Some(r) = g.running.remove(id) {
                        r.task.abort();
                    }
                }
                g.defs = remote;
                save_defs(&g.defs);
                (stop, start)
            };
            let _ = stop;
            for d in start {
                start_listener(d);
            }
        }
        None => {
            let defs = client().inner.lock().unwrap().defs.clone();
            push_userdata("tunnels", json!(defs));
        }
    }
}

fn push_userdata(key: &str, value: Value) {
    let g = client().inner.lock().unwrap();
    if let Some(out) = &g.out {
        let _ = out.send(json!({ "type": "userdata-set", "rid": format!("ud{}", rand::random::<u32>()), "key": key, "value": value }).to_string());
    }
}

/// 向服务器发一个带回执的请求（账号管理、设备授权、改密码等），等结果
pub async fn request(mut msg: Value) -> Result<Value, String> {
    let rid = format!("r{}", rand::random::<u64>());
    msg["rid"] = json!(rid);
    let (tx, rx) = oneshot::channel();
    {
        let mut g = client().inner.lock().unwrap();
        let out = g.out.clone().ok_or("还没有连上服务器")?;
        g.replies.insert(rid.clone(), tx);
        out.send(msg.to_string()).map_err(|_| "还没有连上服务器")?;
    }
    let is_pw = msg["type"] == "password-change";
    let r = match tokio::time::timeout(Duration::from_secs(10), rx).await {
        Ok(Ok(r)) => r,
        _ => {
            client().inner.lock().unwrap().replies.remove(&rid);
            Err("服务器没有回应".into())
        }
    };
    // 改完密码旧令牌作废：换上服务器给的新令牌，不用重新登录
    if let (true, Ok(v)) = (is_pw, &r) {
        if let Some(t) = v["token"].as_str() {
            save_token(t);
            client().inner.lock().unwrap().token = t.to_string();
        }
    }
    r
}

/// 用账号密码换登录令牌（阻塞调用，放在后台线程里）
pub fn login(username: &str, password: &str) -> Result<(), String> {
    let base = update::http_base(&config::read().server);
    let resp = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .build()
        .post(&format!("{base}/api/login"))
        .set("Content-Type", "application/json")
        .send_string(&json!({ "username": if username.trim().is_empty() { "admin" } else { username.trim() }, "password": password }).to_string());
    let text = match resp {
        Ok(r) => r.into_string().map_err(|e| e.to_string())?,
        Err(ureq::Error::Status(_, r)) => {
            let v: Value = serde_json::from_str(&r.into_string().unwrap_or_default()).unwrap_or_default();
            return Err(v["error"].as_str().unwrap_or("登录失败").to_string());
        }
        Err(e) => return Err(format!("连不上服务器：{e}")),
    };
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let token = v["token"].as_str().ok_or("服务器没有返回令牌")?.to_string();
    save_token(&token);
    let c = client();
    {
        let mut g = c.inner.lock().unwrap();
        g.token = token;
        g.state = "connecting".into();
        g.message.clear();
    }
    c.wake.notify_one();
    Ok(())
}

/// 凭邀请码注册一个新账号，成功后直接登录
pub fn register(username: &str, password: &str, invite: &str) -> Result<(), String> {
    let base = update::http_base(&config::read().server);
    let resp = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .build()
        .post(&format!("{base}/api/register"))
        .set("Content-Type", "application/json")
        .send_string(&json!({ "username": username.trim(), "password": password, "invite": invite.trim() }).to_string());
    let text = match resp {
        Ok(r) => r.into_string().map_err(|e| e.to_string())?,
        Err(ureq::Error::Status(code, r)) => {
            let v: Value = serde_json::from_str(&r.into_string().unwrap_or_default()).unwrap_or_default();
            return Err(v["error"].as_str().map(String::from).unwrap_or_else(|| if code == 404 { "服务器版本太旧，不支持注册".into() } else { "注册失败".into() }));
        }
        Err(e) => return Err(format!("连不上服务器：{e}")),
    };
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let token = v["token"].as_str().ok_or("服务器没有返回令牌")?.to_string();
    save_token(&token);
    let c = client();
    {
        let mut g = c.inner.lock().unwrap();
        g.token = token;
        g.state = "connecting".into();
        g.message.clear();
    }
    c.wake.notify_one();
    Ok(())
}

pub fn logout() {
    let c = client();
    let mut g = c.inner.lock().unwrap();
    // 退出登录：本机不再算这个账号名下的设备
    let cfg = config::read();
    if let Some(out) = &g.out {
        let _ = out.send(json!({ "type": "device-unbind", "rid": format!("unbind{}", rand::random::<u32>()), "device": cfg.id, "secret": cfg.secret }).to_string());
    }
    g.token.clear();
    g.state = "need_login".into();
    // 稍等一下再断开，让上面那条退绑请求发得出去
    let out = g.out.take();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop(out);
    });
    g.links.clear();
    g.user = Value::Null;
    g.devices.clear();
    save_token("");
}

// ---------------- 建立到某台设备的通道 ----------------

// 通路的选择是全自动的，原则是“能直连就直连，不能直连也别让人等”：
//   1. 先在后台建点对点直连（最多等 20 秒；有的机器打洞慢，5 秒不够）。
//   2. 前 3 秒等它；3 秒还没通，就先用服务器转发顶上，隧道立刻可用，直连继续在后台建。
//   3. 直连一建成就把它换成这台设备的当前通道：之后的新连接都走直连；
//      还在转发通道上的旧连接不打断，等它们自己结束后转发通道自动关闭。
//   4. 直连这次没建成：只要转发通道还在用，就隔一阵再试（30 秒起，逐次加倍，最长 10 分钟）。
/// 对方锁定、本机不在它的授权名单里：记下来，一分钟内不再去敲门。
/// 以前每来一条本地连接就重新握手一次，对方的日志、服务器的会话记录被几秒一次地刷（实测一分钟十几次），
/// 0.12.91 起对方还会为被拒的控制端在屏幕上亮配对码
static NOT_LISTED: std::sync::LazyLock<Mutex<HashMap<String, (Instant, String)>>> = std::sync::LazyLock::new(Default::default);

/// 把“对方明确拒绝”的原因交给调用方；是“不在授权名单里”就顺手记下
fn denied(device: &str, e: &str) -> String {
    let why = e[DENIED.len()..].to_string();
    if why.starts_with(crate::authz::NOT_LISTED) {
        let msg = format!("对方还没有授权这台电脑：先远程控制它一次，按提示输入配对码，之后隧道就能用（{why}）");
        NOT_LISTED.lock().unwrap().insert(device.to_string(), (Instant::now(), msg.clone()));
        return msg;
    }
    why
}

async fn ensure_link(device: &str) -> Result<Link, String> {
    let c = client();
    let live = || c.inner.lock().unwrap().links.get(device).filter(|l| !l.mux.is_closed()).cloned();
    if let Some(l) = live() {
        return Ok(l);
    }
    if let Some((_, msg)) = NOT_LISTED.lock().unwrap().get(device).filter(|(t, _)| t.elapsed() < Duration::from_secs(60)) {
        return Err(msg.clone());
    }
    // 同一台设备同时只让一个任务去建通道，其余的等它建好直接用
    let lock = BUILDING.lock().unwrap().entry(device.to_string()).or_default().clone();
    let _guard = lock.lock().await;
    if let Some(l) = live() {
        return Ok(l);
    }
    let adopt = |l: Link| {
        c.inner.lock().unwrap().links.insert(device.to_string(), l.clone());
        l
    };
    // 调试开关：跳过点对点，直接走服务器转发
    if std::env::var_os("SUPERDESK_TUNNEL_FORCE_TCP").is_some() {
        return relay(device).await.map(adopt);
    }
    let dev = device.to_string();
    let mut direct = c.rt.spawn(async move { p2p(&dev, P2P_WAIT).await });
    let flat = |r: Result<Result<Link, String>, tokio::task::JoinError>| r.unwrap_or_else(|_| Err("建立直连的任务意外结束".into()));
    let first = match tokio::time::timeout(Duration::from_secs(3), &mut direct).await {
        Ok(r) => Some(flat(r)),
        // 对方电脑上正在弹窗等人确认：这时不另开转发（那会再弹一次），等它出结果
        Err(_) if c.inner.lock().unwrap().waiting.contains(device) => Some(flat((&mut direct).await)),
        Err(_) => None,
    };
    match first {
        Some(Ok(l)) => Ok(adopt(l)),
        // 对方明确拒绝了：不再换别的路去试
        Some(Err(e)) if e.starts_with(DENIED) => Err(denied(device, &e)),
        Some(Err(e)) => {
            log::info!("到 {device} 的点对点通道没建成（{e}），先走服务器转发，稍后在后台再试直连");
            let l = relay(device).await.map_err(|e2| format!("点对点失败：{e}；服务器转发也失败：{e2}"))?;
            spawn_upgrade(device, None);
            Ok(adopt(l))
        }
        None => match relay(device).await {
            Ok(l) => {
                log::info!("到 {device} 的直连 3 秒内还没通，先走服务器转发，直连继续在后台建");
                spawn_upgrade(device, Some(direct));
                Ok(adopt(l))
            }
            // 转发也走不了：那就只能等直连的结果
            Err(e2) => match flat(direct.await) {
                Ok(l) => Ok(adopt(l)),
                Err(e) if e.starts_with(DENIED) => Err(denied(device, &e)),
                Err(e) => Err(format!("点对点失败：{e}；服务器转发也失败：{e2}")),
            },
        },
    }
}

/// 建直连最多等多久
const P2P_WAIT: Duration = Duration::from_secs(20);
/// 每台设备一把“正在建通道”的锁
static BUILDING: std::sync::LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = std::sync::LazyLock::new(Default::default);
/// 正在后台争取直连的设备（每台只跑一个任务）
static UPGRADING: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());

/// 后台把一台设备的通道从“服务器转发”换成直连。`pending` 是已经在建的那次直连（有的话先等它）
fn spawn_upgrade(device: &str, pending: Option<tokio::task::JoinHandle<Result<Link, String>>>) {
    if !UPGRADING.lock().unwrap().insert(device.to_string()) {
        if let Some(h) = pending {
            h.abort();
        }
        return;
    }
    let device = device.to_string();
    client().rt.spawn(async move {
        let mut pending = pending;
        let mut delay = Duration::from_secs(30);
        loop {
            let r = match pending.take() {
                Some(h) => h.await.unwrap_or_else(|_| Err("建立直连的任务意外结束".into())),
                None => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(600));
                    // 转发通道已经不在了（断了，或已经换成直连）：不用再试，下次有人用隧道时会从头再走一遍
                    let on_relay = client().inner.lock().unwrap().links.get(&device).is_some_and(|l| l.kind == "tcp" && !l.mux.is_closed());
                    if !on_relay {
                        break;
                    }
                    p2p(&device, P2P_WAIT).await
                }
            };
            match r {
                Ok(l) => {
                    log::info!("到 {device} 的直连已建成（{}），之后的新连接改走它", l.kind);
                    let old = client().inner.lock().unwrap().links.insert(device.clone(), l);
                    if let Some(old) = old {
                        retire(old);
                    }
                    break;
                }
                Err(e) if e.starts_with(DENIED) => break,
                Err(e) => log::info!("后台再试到 {device} 的直连没成（{e}），{} 秒后再试", delay.as_secs()),
            }
        }
        UPGRADING.lock().unwrap().remove(&device);
    });
}

/// 被换下来的旧通道：上面的连接都结束后把它关掉（最长留一天）
fn retire(old: Link) {
    client().rt.spawn(async move {
        let mut idle = 0;
        for _ in 0..28800 {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if old.mux.is_closed() {
                return;
            }
            idle = if old.mux.active.load(Ordering::Relaxed) == 0 { idle + 1 } else { 0 };
            if idle >= 2 {
                break;
            }
        }
        old.mux.shutdown();
    });
}

const DENIED: &str = "DENIED:";

async fn p2p(device: &str, wait: Duration) -> Result<Link, String> {
    let r = p2p_inner(device, wait).await;
    client().inner.lock().unwrap().waiting.remove(device);
    r
}

/// 以控制端身份向某台设备发起一次会话（文件传输窗口用）。
/// 返回：会话号、往服务器发消息的通道、打洞 / 中继服务器、对端发来的信令
pub async fn open_session(
    device: &str,
    opts: Value,
) -> Result<(String, mpsc::UnboundedSender<String>, Vec<webrtc::peer_connection::RTCIceServer>, mpsc::UnboundedReceiver<Value>), String> {
    let c = client();
    let (out, ice) = {
        let g = c.inner.lock().unwrap();
        (g.out.clone().ok_or("还没有连上服务器")?, g.ice.clone())
    };
    let sid = {
        let _one = c.connect_lock.lock().await;
        let (stx, srx) = oneshot::channel();
        c.inner.lock().unwrap().pending_session = Some(stx);
        let mut msg = json!({ "type": "connect", "device": device, "opts": opts });
        guest_proof(device, &out).await?.put(&mut msg);
        out.send(msg.to_string()).map_err(|_| "还没有连上服务器")?;
        tokio::time::timeout(Duration::from_secs(8), srx).await.map_err(|_| "服务器没有回应")?.map_err(|_| "已取消")??
    };
    let (sig_tx, sig_rx) = mpsc::unbounded_channel();
    c.inner.lock().unwrap().routes.insert(sid.clone(), sig_tx);
    Ok((sid, out, ice, sig_rx))
}

/// 结束一次由 `open_session` 发起的会话
pub fn close_session(sid: &str) {
    let mut g = client().inner.lock().unwrap();
    if let Some(out) = &g.out {
        let _ = out.send(json!({ "type": "end", "sid": sid }).to_string());
    }
    g.routes.remove(sid);
}

/// 后台任务跑在哪个运行时上
pub fn runtime() -> &'static tokio::runtime::Runtime {
    &client().rt
}

async fn p2p_inner(device: &str, wait: Duration) -> Result<Link, String> {
    let c = client();
    let (out, ice) = {
        let g = c.inner.lock().unwrap();
        (g.out.clone().ok_or("还没有连上服务器")?, g.ice.clone())
    };
    let sid = {
        // 向服务器要会话这一小段一次只能有一个在进行，回来的会话号才对得上号
        let _one = c.connect_lock.lock().await;
        let (stx, srx) = oneshot::channel();
        c.inner.lock().unwrap().pending_session = Some(stx);
        let mut msg = json!({ "type": "connect", "device": device, "opts": { "tunnel": true } });
        guest_proof(device, &out).await?.put(&mut msg);
        out.send(msg.to_string()).map_err(|_| "还没有连上服务器")?;
        tokio::time::timeout(Duration::from_secs(8), srx).await.map_err(|_| "服务器没有回应")?.map_err(|_| "已取消")??
    };
    let (sig_tx, mut sig_rx) = mpsc::unbounded_channel();
    c.inner.lock().unwrap().routes.insert(sid.clone(), sig_tx);
    let end = |sid: &str| {
        let _ = out.send(json!({ "type": "end", "sid": sid }).to_string());
        client().inner.lock().unwrap().routes.remove(sid);
    };

    let (state_tx, mut state_rx) = mpsc::unbounded_channel();
    let (dc_tx, mut dc_rx) = mpsc::unbounded_channel();
    let handler = Handler { sid: sid.clone(), out: out.clone(), state: state_tx, dc: Some(dc_tx) };
    let pc = match new_pc(ice, handler).await {
        Ok(pc) => pc,
        Err(e) => {
            end(&sid);
            return Err(e.to_string());
        }
    };

    // 第一阶段：交换 SDP / 候选，等数据通道真正打开
    let setup = async {
        let mut channels = None;
        let mut opened: Option<oneshot::Receiver<()>> = None;
        let mut until: Option<u64> = None;
        // 点对点多数一两秒就通，但有的机器打洞要好几秒：给足时间（这段时间里隧道已经先走服务器转发，不耽误用）
        let mut deadline = tokio::time::Instant::now() + wait;
        let mut hold = crate::tunnel::Hold::default();
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => return Err::<_, String>(format!("{} 秒内没有连通", wait.as_secs())),
                d = sig_rx.recv() => {
                    let d = d.ok_or("对端结束了会话")?;
                    // 对方核对访问密码没通过
                    if let Some(why) = d["denied"].as_str() {
                        return Err(format!("{DENIED}{why}"));
                    }
                    // 对方那边的授权进度
                    match d["consent"].as_str() {
                        Some("pending") => {
                            // 对方电脑上正在弹窗等人点：多等一会儿
                            deadline = tokio::time::Instant::now() + Duration::from_secs(90);
                            c.inner.lock().unwrap().waiting.insert(device.to_string());
                            continue;
                        }
                        Some("granted") => {
                            until = d["until"].as_u64();
                            deadline = tokio::time::Instant::now() + wait;
                            c.inner.lock().unwrap().waiting.remove(device);
                            continue;
                        }
                        Some("denied") => return Err(format!("{DENIED}{}", d["message"].as_str().unwrap_or("对方拒绝了"))),
                        _ => {}
                    }
                    crate::identity::check_offer(device, &sid, &d)?;
                    if apply_signal(&pc, &d, &mut hold).await.map_err(|e| e.to_string())? {
                        let answer = pc.create_answer(None).await.map_err(|e| e.to_string())?;
                        pc.set_local_description(answer).await.map_err(|e| e.to_string())?;
                        let local = pc.local_description().await.ok_or("没有本地 SDP")?;
                        let _ = out.send(json!({ "type": "signal", "sid": sid, "data": crate::identity::answer_data(&sid, &local) }).to_string());
                    }
                }
                dc = dc_rx.recv() => {
                    if let Some(dc) = dc {
                        let (tx, rx, o, guard) = mux::link_dc(dc);
                        channels = Some((tx, rx, guard));
                        opened = Some(o);
                    }
                }
                s = state_rx.recv() => {
                    if matches!(s, Some(RTCPeerConnectionState::Connecting)) {
                        hold.release(&pc);
                    }
                    if matches!(s, Some(RTCPeerConnectionState::Failed) | Some(RTCPeerConnectionState::Closed) | None) {
                        return Err::<_, String>("打洞失败".into());
                    }
                }
                r = async { opened.as_mut().unwrap().await }, if opened.is_some() => {
                    r.map_err(|_| "数据通道被关闭")?;
                    let (tx, rx, guard) = channels.take().unwrap();
                    return Ok((tx, rx, guard, until));
                }
            }
        }
    };
    let (tx, rx, link_guard, until) = match setup.await {
        Ok(v) => v,
        Err(e) => {
            let _ = pc.close().await;
            end(&sid);
            return Err(e);
        }
    };

    // 走的是直连还是 TURN 中继：看最终选中的那对候选地址里有没有中继类型
    let report = pc.get_stats(Instant::now(), StatsSelector::None).await;
    let relayed = report.candidate_pairs().filter(|p| p.nominated).any(|p| {
        format!("{:?}{:?}", report.get(&p.local_candidate_id), report.get(&p.remote_candidate_id)).contains("Relay")
    });
    let m = Mux::new(tx);
    let m2 = m.clone();
    // 第二阶段：后台维持这条通道，断了就收尾
    tokio::spawn(async move {
        let _link = link_guard;
        let m3 = m2.clone();
        let mut pump = tokio::spawn(m2.run(rx, false));
        loop {
            tokio::select! {
                d = sig_rx.recv() => match d {
                    Some(d) => { let _ = apply_signal(&pc, &d, &mut crate::tunnel::Hold::started()).await; }
                    None => break,
                },
                s = state_rx.recv() => {
                    if matches!(s, Some(RTCPeerConnectionState::Failed) | Some(RTCPeerConnectionState::Closed) | None) { break; }
                }
                _ = &mut pump => break,
                _ = m3.stopped() => break,
            }
        }
        pump.abort();
        m3.shutdown();
        let _ = pc.close().await;
        let _ = out.send(json!({ "type": "end", "sid": sid }).to_string());
        client().inner.lock().unwrap().routes.remove(&sid);
    });
    Ok(Link { mux: m, kind: if relayed { "relay" } else { "direct" }, until })
}

async fn relay(device: &str) -> Result<Link, String> {
    // 这条路上的数据经服务器转发、没有端到端加密：对方锁定时不接受（设备列表里的 norelay），不去试；
    // 凭密码访问、而对方能不经服务器核对密码的设备也不走——走的话密码得写在地址里交给服务器
    let (norelay, mine) = {
        let g = client().inner.lock().unwrap();
        let d = g.devices.iter().find(|d| d["id"] == device);
        (d.is_some_and(|d| d["norelay"] == true), d.is_some_and(|d| d["acc"] == true || d["mine"] == true || d["admin"] == true))
    };
    if norelay {
        return Err("对方开了锁定模式，端口隧道只走点对点".into());
    }
    if !mine && !saved_pass(device).is_empty() && gp_seen(device) {
        return Err("凭密码访问的设备只走点对点（不把密码交给服务器）".into());
    }
    let token = client().inner.lock().unwrap().token.clone();
    let server = config::read().server;
    let pass: String = saved_pass(device).bytes().map(|b| format!("%{b:02X}")).collect();
    let url = format!("{}/tunnel?token={token}&device={device}&pass={pass}", server.trim_end_matches('/'));
    let (ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(&url))
        .await
        .map_err(|_| "连接服务器超时".to_string())?
        .map_err(|e| e.to_string())?;
    let (tx, rx, guard) = mux::link_ws(ws);
    let m = Mux::new(tx);
    let m2 = m.clone();
    tokio::spawn(async move {
        let _link = guard;
        // 通道被 shutdown()（换成了直连、或者发现它已经死了）时也要退出，底层连接才会真正关掉
        tokio::select! {
            _ = m2.clone().run(rx, false) => {}
            _ = m2.stopped() => {}
        }
        m2.shutdown();
    });
    Ok(Link { mux: m, kind: "tcp", until: None })
}

// ---------------- 本地端口 ----------------

fn start_listener(def: Def) {
    let c = client();
    let id = def.id;
    let task = c.rt.spawn(async move {
        let listener = match TcpListener::bind(("127.0.0.1", def.local_port)).await {
            Ok(l) => l,
            Err(e) => {
                let msg = if e.kind() == std::io::ErrorKind::AddrInUse { format!("本机端口 {} 已被别的程序占用", def.local_port) } else { e.to_string() };
                if let Some(r) = client().inner.lock().unwrap().running.get_mut(&def.id) {
                    r.error = msg;
                }
                return;
            }
        };
        loop {
            let Ok((sock, _)) = listener.accept().await else { break };
            tokio::spawn(handle_conn(def.clone(), sock));
        }
    });
    c.inner.lock().unwrap().running.insert(id, Running { task, error: String::new() });
}

fn note_error(id: u64, msg: &str) {
    if let Some(r) = client().inner.lock().unwrap().running.get_mut(&id) {
        r.error = msg.to_string();
    }
}

/// SOCKS5 握手（只支持不认证、CONNECT），返回客户端想去的 “主机:端口”
async fn socks_handshake(sock: &mut TcpStream) -> std::io::Result<String> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    let mut h = [0u8; 2];
    sock.read_exact(&mut h).await?;
    if h[0] != 5 {
        return Err(bad("不是 SOCKS5"));
    }
    let mut methods = vec![0u8; h[1] as usize];
    sock.read_exact(&mut methods).await?;
    sock.write_all(&[5, 0]).await?;
    let mut req = [0u8; 4];
    sock.read_exact(&mut req).await?;
    if req[1] != 1 {
        sock.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Err(bad("只支持 CONNECT"));
    }
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            sock.read_exact(&mut a).await?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        3 => {
            let mut n = [0u8; 1];
            sock.read_exact(&mut n).await?;
            let mut d = vec![0u8; n[0] as usize];
            sock.read_exact(&mut d).await?;
            String::from_utf8_lossy(&d).to_string()
        }
        4 => {
            let mut a = [0u8; 16];
            sock.read_exact(&mut a).await?;
            format!("[{}]", std::net::Ipv6Addr::from(a))
        }
        _ => return Err(bad("地址类型不支持")),
    };
    let mut p = [0u8; 2];
    sock.read_exact(&mut p).await?;
    Ok(format!("{host}:{}", u16::from_be_bytes(p)))
}

async fn handle_conn(def: Def, mut sock: TcpStream) {
    let socks = def.kind == "socks";
    let target = if socks {
        match tokio::time::timeout(Duration::from_secs(10), socks_handshake(&mut sock)).await {
            Ok(Ok(t)) => t,
            _ => return,
        }
    } else {
        def.target.clone()
    };
    // 通道可能刚好断了：失败后重建一次再试
    let mut last = String::new();
    for _ in 0..2 {
        let link = match ensure_link(&def.device).await {
            Ok(l) => l,
            Err(e) => {
                last = e;
                break;
            }
        };
        match link.mux.open(&target).await {
            Ok(stream) => {
                note_error(def.id, "");
                if socks {
                    let _ = sock.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await;
                }
                link.mux.pump(stream, sock).await;
                return;
            }
            Err(e) => {
                let dead = link.mux.is_closed();
                last = e;
                if !dead {
                    break; // 通道是好的，是目标连不上：不用重试
                }
                client().inner.lock().unwrap().links.remove(&def.device);
            }
        }
    }
    note_error(def.id, &last);
    if socks {
        let _ = sock.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await;
    }
}

// ---------------- 给界面的接口 ----------------

/// 当前登录令牌（界面开远控窗口时要带上）
pub fn token() -> String {
    client().inner.lock().unwrap().token.clone()
}

fn old_favorites() -> Vec<Value> {
    std::fs::read(file("favorites.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// 设备簿：这个账号对每台设备记的东西——备注名 remark、分组标记 tag、最近连接时间 last、
/// 记住的访问密码 pass（别人的设备才有）、以及设备离线时用来显示的 name / platform。跟着账号走
pub fn book() -> Value {
    std::fs::read(file("book.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).filter(|v| v.is_object()).unwrap_or_else(|| json!({}))
}

fn save_book(b: &Value) {
    let _ = std::fs::write(file("book.json"), b.to_string());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(file("book.json"), std::fs::Permissions::from_mode(0o600));
    }
    push_userdata("book", b.clone());
}

/// 改一台设备在设备簿里的记录：patch 里给了的字段覆盖，值为 null 的字段删掉
pub fn book_set(id: &str, patch: &Value) {
    if id.len() != 9 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return;
    }
    let mut b = book();
    let mut e = b.get(id).cloned().filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    for (k, v) in patch.as_object().into_iter().flatten() {
        if !matches!(k.as_str(), "name" | "platform" | "remark" | "tag" | "pass" | "last") {
            continue;
        }
        if v.is_null() || v == "" {
            e.as_object_mut().unwrap().remove(k);
        } else {
            e[k.as_str()] = match v {
                Value::String(x) => json!(x.chars().take(64).collect::<String>()),
                other => other.clone(),
            };
        }
    }
    b[id] = e;
    save_book(&b);
}

pub fn book_remove(id: &str) {
    let mut b = book();
    if let Some(o) = b.as_object_mut() {
        o.remove(id);
    }
    save_book(&b);
}

/// 连别人的设备时用的、记住的访问密码（自己账号的设备不需要）
fn saved_pass(device: &str) -> String {
    book()[device]["pass"].as_str().unwrap_or_default().to_string()
}

/// 连别人的设备前怎么证明自己知道密码
enum GuestProof {
    /// 自己账号的设备，或者没记密码：什么都不带
    None,
    /// 密码已经和对方直接核对过（不经服务器），connect 里只带个标记
    Proved,
    /// 对方版本太旧，只会让服务器把密码带过去
    Plain(String),
}
impl GuestProof {
    fn put(self, msg: &mut Value) {
        match self {
            Self::None => {}
            Self::Proved => msg["gp"] = json!(true),
            Self::Plain(p) => msg["pass"] = json!(p),
        }
    }
}

/// 核对过一次“不经服务器”的设备记在本机（不跟着账号同步）：之后服务器再说“这台设备太旧、把密码明文发来”就不信了
fn gp_seen(device: &str) -> bool {
    std::fs::read(file("gp-seen.json")).ok().and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok()).is_some_and(|v| v.iter().any(|d| d == device))
}
fn gp_mark(device: &str) {
    if gp_seen(device) {
        return;
    }
    let mut v: Vec<String> = std::fs::read(file("gp-seen.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    v.push(device.to_string());
    let _ = std::fs::write(file("gp-seen.json"), json!(v).to_string());
}

/// 访客密码核对里的一问一答：经服务器转给设备，按这一轮的编号等应答
async fn pair_ask(device: &str, out: &mpsc::UnboundedSender<String>, data: Value) -> Result<Value, String> {
    let sid = data["sid"].as_str().unwrap_or_default().to_string();
    let (tx, rx) = oneshot::channel();
    client().inner.lock().unwrap().pair_wait.insert(sid.clone(), tx);
    let sent = out.send(json!({ "type": "pair", "device": device, "data": data }).to_string());
    let r = match sent {
        Ok(()) => tokio::time::timeout(Duration::from_secs(10), rx).await.map_err(|_| "对方设备没有回应".to_string()).and_then(|r| r.map_err(|_| "已取消".to_string())),
        Err(_) => Err("还没有连上服务器".to_string()),
    };
    client().inner.lock().unwrap().pair_wait.remove(&sid);
    r
}

/// 连别人的设备前：拿记住的验证码 / 访问密码和对方跑一轮 CPace（协议第 3.6 节），密码不经过服务器。
/// 对方核对通过后给本机的公钥记一张通行票，随后的会话凭 answer 上的身份签名兑掉
async fn guest_proof(device: &str, out: &mpsc::UnboundedSender<String>) -> Result<GuestProof, String> {
    let pass = saved_pass(device).trim().to_string();
    let mine = client().inner.lock().unwrap().devices.iter().any(|d| d["id"] == device && (d["acc"] == true || d["mine"] == true || d["admin"] == true));
    if pass.is_empty() || mine {
        return Ok(GuestProof::None);
    }
    let Some(ctl) = crate::identity::public(&config::read().sk) else { return Ok(GuestProof::Plain(pass)) };
    let sid = crate::pake::new_sid();
    let hello = pair_ask(device, out, json!({ "v": 1, "k": "guest", "step": 0, "sid": sid })).await?;
    if hello["code"] == "nogp" {
        if gp_seen(device) {
            return Err("这台设备以前是不经服务器核对密码的，现在服务器却说它不支持：为了不把密码交给服务器，已中止".into());
        }
        return Ok(GuestProof::Plain(pass));
    }
    if let Some(e) = hello["err"].as_str() {
        return Err(e.to_string());
    }
    let has = |k: &str| hello["kinds"].as_array().is_some_and(|a| a.iter().any(|x| x == k));
    let digits: String = pass.chars().filter(|c| !c.is_whitespace()).collect();
    let looks_temp = digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_digit());
    // 6 位数字先当验证码试；对方两种都认时不对再当固定密码试一次
    let mut tries: Vec<(&str, String)> = Vec::new();
    if has("temp") && looks_temp {
        tries.push(("temp", format!("t:{digits}")));
    }
    if has("fixed") {
        tries.push(("fixed", format!("f:{}", crate::access::hash(hello["salt"].as_str().unwrap_or_default(), &pass))));
    }
    if tries.is_empty() {
        return Err(if has("temp") { "对方只认 6 位数字的验证码" } else { "对方不接受凭设备码访问" }.into());
    }
    let mut last = String::from("验证码或访问密码不对");
    for (kind, secret) in tries {
        let sid = crate::pake::new_sid();
        let b = crate::pake::begin_as("guest", &secret, device, &sid, &ctl, &crate::pake::random_scalar());
        let r = pair_ask(device, out, json!({ "v": 1, "k": "guest", "step": 1, "sid": sid, "ctl": ctl, "kind": kind, "y": b.y })).await?;
        if let Some(e) = r["err"].as_str() {
            return Err(e.to_string());
        }
        let dev = r["dev"].as_str().unwrap_or_default();
        let Some(mac) = crate::pake::finish_as("guest", &b, &sid, &ctl, dev, r["y"].as_str().unwrap_or_default(), r["mac"].as_str().unwrap_or_default()) else {
            continue;
        };
        let done = pair_ask(device, out, json!({ "v": 1, "k": "guest", "step": 3, "sid": sid, "mac": mac })).await?;
        if done["ok"] == true {
            gp_mark(device);
            return Ok(GuestProof::Proved);
        }
        if let Some(e) = done["err"].as_str() {
            last = e.to_string();
        }
    }
    Err(last)
}

pub fn state() -> Value {
    let g = client().inner.lock().unwrap();
    let tunnels: Vec<Value> = g
        .defs
        .iter()
        .map(|d| {
            let link = g.links.get(&d.device).filter(|l| !l.mux.is_closed());
            let online = g.devices.iter().any(|x| x["id"] == d.device.as_str() && x["online"] != false);
            let name = g.devices.iter().find(|x| x["id"] == d.device.as_str()).and_then(|x| x["name"].as_str()).unwrap_or(&d.device_name);
            json!({
                "id": d.id, "kind": d.kind, "device": d.device, "deviceName": name, "name": d.name, "localPort": d.local_port, "target": d.target,
                "online": online,
                "error": g.running.get(&d.id).map(|r| r.error.clone()).unwrap_or_default(),
                "link": link.map(|l| l.kind).unwrap_or(""),
                "waiting": g.waiting.contains(&d.device),
                "until": link.and_then(|l| l.until),
                "conns": link.map(|l| l.mux.active.load(Ordering::Relaxed)).unwrap_or(0),
                "sent": link.map(|l| l.mux.sent.load(Ordering::Relaxed)).unwrap_or(0),
                "received": link.map(|l| l.mux.received.load(Ordering::Relaxed)).unwrap_or(0),
            })
        })
        .collect();
    json!({ "state": g.state, "message": g.message, "devices": g.devices, "tunnels": tunnels, "book": book(), "user": g.user })
}

/// 一条隧道的类型、本机端口和目标（“打开”按钮用）
pub fn def_of(id: u64) -> Option<(String, u16, String)> {
    client().inner.lock().unwrap().defs.iter().find(|d| d.id == id).map(|d| (d.kind.clone(), d.local_port, d.target.clone()))
}

/// 给隧道改名
pub fn rename(id: u64, name: &str) {
    let all = {
        let mut g = client().inner.lock().unwrap();
        if let Some(d) = g.defs.iter_mut().find(|d| d.id == id) {
            d.name = name.trim().chars().take(30).collect();
        }
        save_defs(&g.defs);
        g.defs.clone()
    };
    push_userdata("tunnels", json!(all));
}

pub fn add(kind: &str, device: &str, local_port: u16, target: &str, label: &str) -> Result<(), String> {
    let kind = if kind == "socks" { "socks" } else { "forward" };
    let target = target.trim();
    if kind == "forward" {
        let ok = target.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok_and(|p| p > 0));
        if !ok {
            return Err("目标要写成 主机:端口，例如 192.168.1.50:3389".into());
        }
    }
    // 本机端口不用人填：给 0 就随机挑一个没被占用的（20000–59999），之后一直用它
    let auto = local_port == 0;
    if !auto && local_port < 1024 {
        return Err("本机端口请用 1024 以上的".into());
    }
    let def = {
        let mut g = client().inner.lock().unwrap();
        let local_port = if auto {
            let used: Vec<u16> = g.defs.iter().map(|d| d.local_port).collect();
            (0..200)
                .map(|_| rand::random_range(20000u16..60000))
                .find(|p| !used.contains(p) && std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok())
                .ok_or("没找到可用的本机端口")?
        } else {
            local_port
        };
        if g.defs.iter().any(|d| d.local_port == local_port) {
            return Err(format!("本机端口 {local_port} 已经用在另一条隧道上"));
        }
        let name = g.devices.iter().find(|x| x["id"] == device).and_then(|x| x["name"].as_str()).unwrap_or_default().to_string();
        if name.is_empty() {
            return Err("请选择一台在线的设备".into());
        }
        // 隧道能进到对方内网：只给自己账号的设备，以及自己主动加了分组标记的设备
        // （管理员对所有登记过的设备都有权限）
        let mine = g.devices.iter().any(|x| x["id"] == device && (x["mine"] == true || x["admin"] == true));
        if !mine && book()[device]["tag"].as_str().unwrap_or_default().is_empty() {
            return Err("只有自己账号的设备，或者加了分组标记的设备才能开隧道".into());
        }
        let def = Def {
            id: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
            kind: kind.into(),
            device: device.into(),
            device_name: name,
            local_port,
            target: if kind == "socks" { String::new() } else { target.into() },
            name: label.trim().chars().take(30).collect(),
        };
        g.defs.push(def.clone());
        save_defs(&g.defs);
        (def, g.defs.clone())
    };
    let (def, all) = def;
    push_userdata("tunnels", json!(all));
    start_listener(def);
    Ok(())
}

pub fn remove(id: u64) {
    let all = {
        let mut g = client().inner.lock().unwrap();
        g.defs.retain(|d| d.id != id);
        save_defs(&g.defs);
        if let Some(r) = g.running.remove(&id) {
            r.task.abort(); // 停止监听；已经建立的连接跑到自己结束
        }
        g.defs.clone()
    };
    push_userdata("tunnels", json!(all));
}
