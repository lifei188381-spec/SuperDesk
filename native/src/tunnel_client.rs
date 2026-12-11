//! 端口隧道，控制端一侧（跑在界面进程里）：
//! 在本机 127.0.0.1 上开端口，把连进来的 TCP 连接经隧道送到被控端，由被控端去连它内网里的目标。
//! 两种用法：固定转发（本机端口 → 对端内网的某个 主机:端口），和 SOCKS5 代理（浏览器等工具走它即可访问对端整个内网）。
//! 通道优先点对点（WebRTC，打不通自动走 TURN 中继）；15 秒连不上再改走服务器的 WebSocket 转发。
use crate::mux::{self, Mux};
use crate::tunnel::{apply_signal, new_pc, Handler};
use crate::{config, update};
use futures_util::{SinkExt, StreamExt};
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
    /// direct 点对点直连 / relay 经 UDP 中继 / up 已连通但查不出通路 / tcp 经服务器 TCP 转发（rtcpath 判断）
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
    /// 没登录，但这台服务器开放了免登录入口、并且已经连上：可以凭 设备码 + 密码 去连别人（协议第 4.1 节）。
    /// 这时 state 仍是 need_login，界面上账号下的东西照旧不显示
    anon: bool,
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
            // 没登录：试试免登录入口。连上了就一直挂着，直到断开或者登录了（wake）
            let server = config::read().server;
            if !server.is_empty() {
                let _ = signaling_once(&server, "").await;
            }
            {
                let mut g = c.inner.lock().unwrap();
                g.anon = false;
                g.out = None;
                g.routes.clear();
                if !g.token.is_empty() {
                    continue;
                }
            }
            // 服务器不开放（或者连不上）：过一分钟再试，登录了马上走
            let _ = tokio::time::timeout(Duration::from_secs(60), c.wake.notified()).await;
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
    let anon = token.is_empty();
    let _ = out_tx.send(if anon { json!({ "type": "anon" }) } else { json!({ "type": "auth", "token": token }) }.to_string());
    let result = loop {
        // 100 秒没有任何消息（服务器每 30 秒有心跳）就当连接已失效，断开重连
        let next = tokio::select! {
            n = tokio::time::timeout(Duration::from_secs(100), stream.next()) => n,
            // 免登录挂着的时候登录了：断开，换成带令牌的连接
            _ = c.wake.notified(), if anon => break Ok(()),
        };
        let Ok(next) = next else { break Err("与服务器的连接已失效".to_string()) };
        let Some(Ok(msg)) = next else { break Err("与服务器的连接断开".to_string()) };
        let Message::Text(text) = msg else { continue };
        let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
        let mut g = c.inner.lock().unwrap();
        match m["type"].as_str().unwrap_or_default() {
            "ok" if anon => {
                g.ice = crate::signaling::parse_ice(&m["ice"]);
                g.out = Some(out_tx.clone());
                g.anon = true;
                g.message.clear();
                continue;
            }
            "denied" if anon => break Err("这台服务器不开放免登录".into()),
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
                sync_userdata(&m["userdata"], &format!("{}|{}", server.trim_end_matches('/'), m["user"]["id"].as_str().unwrap_or_default()));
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
///
/// 设备簿以本机为主本（协议 8.3 第 5 步）：本机这本是没登录时记的、或者就是这个账号上次留下的，就和服务器那本合并——
/// 两边都有的条目用本机的，只有一边有的都留下——再把合并结果传回去。本机这本是另一个账号留下的，才整本换成服务器的。
/// 代价：在别的电脑上删掉的条目，这台电脑下次登录会把它带回来
fn sync_userdata(ud: &Value, owner: &str) {
    let owner_file = file("book-owner");
    let last_owner = std::fs::read_to_string(&owner_file).unwrap_or_default();
    let _ = std::fs::write(&owner_file, owner);
    match ud.get("book").filter(|v| v.is_object()) {
        Some(b) => {
            let local = std::fs::read(file("book.json")).ok().and_then(|x| serde_json::from_slice::<Value>(&x).ok()).filter(|v| v.is_object());
            let mut merged = b.clone();
            if let (Some(l), true) = (local.as_ref().and_then(|l| l.as_object()), last_owner.is_empty() || last_owner == owner) {
                for (k, v) in l {
                    merged[k.as_str()] = v.clone();
                }
            }
            let _ = std::fs::write(file("book.json"), merged.to_string());
            // 服务器上还留着老的密码（老服务器）：book() 会把它挪到本机、从设备簿里去掉并同步回去
            let now = book();
            if now != *b {
                push_userdata("book", now);
            }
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
/// 没有记住的密码、或者记住的密码已经不对：记下来，一分钟内不再去敲门。
/// 隧道每来一条本地连接就会建一次通道，拿着错的密码反复去试，会把对方的“连错 5 次锁 10 分钟”触发掉
static NEED_PASS: std::sync::LazyLock<Mutex<HashMap<String, (Instant, String)>>> = std::sync::LazyLock::new(Default::default);

/// 把“对方明确拒绝”的原因交给调用方
fn denied(_device: &str, e: &str) -> String {
    e[DENIED.len()..].to_string()
}

async fn ensure_link(device: &str) -> Result<Link, String> {
    let c = client();
    let live = || c.inner.lock().unwrap().links.get(device).filter(|l| !l.mux.is_closed()).cloned();
    if let Some(l) = live() {
        return Ok(l);
    }
    if let Some((_, msg)) = NEED_PASS.lock().unwrap().get(device).filter(|(t, _)| t.elapsed() < Duration::from_secs(60)) {
        return Err(msg.clone());
    }
    if let Some(msg) = backing_off(device) {
        return Err(msg);
    }
    // 同一台设备同时只让一个任务去建通道，其余的等它建好直接用
    let lock = BUILDING.lock().unwrap().entry(device.to_string()).or_default().clone();
    let _guard = lock.lock().await;
    if let Some(l) = live() {
        return Ok(l);
    }
    // 排队等锁的那些：前一个刚失败，不要接着再敲一遍门
    if let Some(msg) = backing_off(device) {
        return Err(msg);
    }
    // 经服务器转发的隧道已经停用（带不了控制端身份、核对不了密码）：只走点对点（含打洞失败时的 TURN 中继）
    let r = match p2p(device, P2P_WAIT).await {
        Ok(l) => {
            c.inner.lock().unwrap().links.insert(device.to_string(), l.clone());
            FAILS.lock().unwrap().remove(device);
            return Ok(l);
        }
        Err(e) if e.starts_with(DENIED) => denied(device, &e),
        Err(e) => e,
    };
    let n = {
        let mut f = FAILS.lock().unwrap();
        let e = f.entry(device.to_string()).or_insert((Instant::now(), 0, String::new()));
        *e = (Instant::now(), e.1 + 1, r.clone());
        e.1
    };
    log::warn!("到 {device} 的隧道通道没建成（第 {n} 次）：{r}；{} 秒内不再重试", backoff(n).as_secs());
    Err(r)
}

/// 建通道失败过的设备：(上次失败的时间, 连续失败次数, 原因)。
/// 隧道每来一条本地连接就建一次通道，本地程序自己隔几十秒重连一次的话，失败了就会一直重试：
/// 每次都要过一遍设备的密码核对，撞上服务器“每台设备每分钟 10 轮、每个账号 10 分钟 20 次”的限额后，连远控也会被挡
static FAILS: std::sync::LazyLock<Mutex<HashMap<String, (Instant, u32, String)>>> = std::sync::LazyLock::new(Default::default);

/// 连续失败 n 次后隔多久再试：15 秒起逐次加倍，最长 5 分钟
fn backoff(n: u32) -> Duration {
    Duration::from_secs((15u64 << n.saturating_sub(1).min(5)).min(300))
}

/// 还在退避期内就返回给调用方的说明
fn backing_off(device: &str) -> Option<String> {
    let f = FAILS.lock().unwrap();
    let (t, n, why) = f.get(device)?;
    let wait = backoff(*n).checked_sub(t.elapsed())?;
    Some(format!("{why}（{} 秒后再试）", wait.as_secs().max(1)))
}

/// 建直连最多等多久
const P2P_WAIT: Duration = Duration::from_secs(20);
/// 每台设备一把“正在建通道”的锁
static BUILDING: std::sync::LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = std::sync::LazyLock::new(Default::default);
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
        guest_proof(device, &out).await?;
        msg["gp"] = json!(true);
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
        guest_proof(device, &out).await?;
        msg["gp"] = json!(true);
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
        // 卡在哪一步（超时时写进原因）：收到对方的 offer 没有、连接状态到了哪
        let mut got_offer = false;
        let mut last_state: Option<RTCPeerConnectionState> = None;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {
                    let stage = match (got_offer, &last_state) {
                        (false, _) => "没收到对方的连接信息，对方可能没响应",
                        (true, None) => "交换了连接信息，但没开始连",
                        (true, Some(RTCPeerConnectionState::Connecting)) => "打洞和服务器中继都没通",
                        (true, Some(_)) => "通了但数据通道没打开",
                    };
                    return Err::<_, String>(format!("{} 秒内没有连通：{stage}", wait.as_secs()));
                }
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
                    if d["sdp"]["type"] == "offer" {
                        got_offer = true;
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
                    if let Some(st) = s {
                        last_state = Some(st);
                    }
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

    // 走的是直连还是 TURN 中继：统一由 rtcpath 判断（查不到时不冒充直连）
    let picked = crate::rtcpath::detect(&pc).await;
    log::info!("到 {device} 的隧道通道已连通，走{}（本端 {}，对端 {}）", match picked.path { crate::rtcpath::Path::Relay => "中继", crate::rtcpath::Path::Direct => "直连", _ => "未知通路" }, picked.local.brief(), picked.remote.brief());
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
    Ok(Link { mux: m, kind: if picked.path == crate::rtcpath::Path::Unknown { "up" } else { picked.path.word() }, until })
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
/// 能不能以控制端身份发起连接：登录了，或者免登录入口连着
pub fn can_connect() -> bool {
    let g = client().inner.lock().unwrap();
    !g.token.is_empty() || g.anon
}

pub fn token() -> String {
    client().inner.lock().unwrap().token.clone()
}

fn old_favorites() -> Vec<Value> {
    std::fs::read(file("favorites.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// 设备簿：这个账号对每台设备记的东西——备注名 remark、分组标记 tag、最近连接时间 last、
/// 以及设备离线时用来显示的 name / platform。跟着账号走。
/// 访问密码不在这里（以前在，跟着账号同步到了服务器）：记在本机的 passes.json，见 `saved_pass`
pub fn book() -> Value {
    let mut b = std::fs::read(file("book.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    // 老设备簿里的密码：挪到本机的密码表，设备簿里去掉，再同步一次（服务器那边也就没了）
    let old: Vec<(String, String)> = b.as_object().into_iter().flatten().filter_map(|(id, e)| Some((id.clone(), e["pass"].as_str()?.to_string()))).collect();
    if !old.is_empty() {
        let mut p = passes();
        for (id, pass) in &old {
            if p[id.as_str()].is_null() && !pass.is_empty() {
                p[id.as_str()] = json!(pass);
            }
            b[id.as_str()].as_object_mut().map(|o| o.remove("pass"));
        }
        save_passes(&p);
        save_book(&b);
    }
    b
}

/// 本机记住的访问密码（设备码 → 验证码或固定密码）。只存在这台电脑上，不跟着账号同步；文件只有本人能读。
/// 连接成功、并且输密码时勾了“记住密码”才记；核对时发现不对就忘掉
fn passes() -> Value {
    std::fs::read(file("passes.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).filter(|v| v.is_object()).unwrap_or_else(|| json!({}))
}
fn save_passes(p: &Value) {
    let _ = std::fs::write(file("passes.json"), p.to_string());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(file("passes.json"), std::fs::Permissions::from_mode(0o600));
    }
}
/// 输密码时没勾“记住密码”的：只留在内存里，这次运行期间文件、终端、隧道还能用，退出程序就没了
static SESSION_PASS: std::sync::LazyLock<Mutex<HashMap<String, String>>> = std::sync::LazyLock::new(Default::default);

/// 记住 / 忘掉一台设备的访问密码（pass 为空 = 忘掉，连同内存里的）
pub fn pass_set(device: &str, pass: &str) {
    // device 也可以是别家站点上的设备：`设备码@站点`
    if !crate::sites::valid_key(device) {
        return;
    }
    SESSION_PASS.lock().unwrap().remove(device);
    let mut p = passes();
    let pass = pass.trim();
    if pass.is_empty() {
        p.as_object_mut().map(|o| o.remove(device));
    } else {
        p[device] = json!(pass.chars().take(64).collect::<String>());
    }
    save_passes(&p);
    NEED_PASS.lock().unwrap().remove(device);
}
/// 核对通过的密码：勾了“记住密码”记进本机；没勾的忘掉以前记的，这次输的只留在内存里
pub fn pass_keep(device: &str, pass: &str, remember: bool) {
    if remember {
        pass_set(device, pass);
    } else {
        pass_set(device, "");
        if !pass.trim().is_empty() {
            SESSION_PASS.lock().unwrap().insert(device.to_string(), pass.trim().to_string());
        }
    }
}
/// 哪些设备有密码可用（记住的 + 这次运行里输过的；只给“有没有”，密码本身不交给界面）
fn pass_flags() -> Vec<String> {
    let mut v: Vec<String> = passes().as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    v.extend(SESSION_PASS.lock().unwrap().keys().filter(|k| !v.contains(k)).cloned().collect::<Vec<_>>());
    v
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
    // id 也可以是别家站点上的设备：`设备码@站点`（不带后缀的是主服务方的）
    if !crate::sites::valid_key(id) {
        return;
    }
    let mut b = book();
    let mut e = b.get(id).cloned().filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    for (k, v) in patch.as_object().into_iter().flatten() {
        // 密码不进设备簿：改记在本机（界面老写法还会把它放在 patch 里）
        if k == "pass" {
            pass_set(id, v.as_str().unwrap_or_default());
            continue;
        }
        if !matches!(k.as_str(), "name" | "platform" | "remark" | "tag" | "last") {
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

/// 连一台设备时用的、本机记住的访问密码
pub fn saved_pass(device: &str) -> String {
    if let Some(p) = SESSION_PASS.lock().unwrap().get(device) {
        return p.clone();
    }
    passes()[device].as_str().unwrap_or_default().to_string()
}

/// 没有密码时给的话（界面据此弹出输密码的窗口）
pub const NEED_PASS_MSG: &str = "需要这台设备的验证码或固定密码";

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

/// 连设备前：拿本机记住的验证码 / 固定密码和对方跑一轮 CPace（协议第 3.6 节），密码不经过服务器。
/// 对方核对通过后给本机的公钥记一张通行票，随后的会话凭 answer 上的身份签名兑掉；connect 里只带 gp 标记。
/// 自己账号的设备也一样要过这一关。没记密码、或者记的密码已经不对，返回 NEED_PASS_MSG 开头的话（记的不对的同时忘掉它）
async fn guest_proof(device: &str, out: &mpsc::UnboundedSender<String>) -> Result<(), String> {
    let pass = saved_pass(device);
    if pass.is_empty() {
        let msg = format!("{NEED_PASS_MSG}：在“我的设备”里连它一次，输密码时勾上“记住密码”");
        NEED_PASS.lock().unwrap().insert(device.to_string(), (Instant::now(), msg.clone()));
        return Err(msg);
    }
    match prove(device, &pass, out).await {
        Err(e) if e.wrong => {
            log::warn!("记住的 {device} 的访问密码不对了（{}），已经忘掉", e.msg);
            pass_set(device, "");
            let msg = format!("{NEED_PASS_MSG}：记住的密码不对了（{}），请重新输入", e.msg);
            NEED_PASS.lock().unwrap().insert(device.to_string(), (Instant::now(), msg.clone()));
            Err(msg)
        }
        r => r.map_err(|e| e.msg),
    }
}

/// 核对失败：wrong = 对方明确说密码不对（不是网络、版本这类问题）
struct ProveErr {
    msg: String,
    wrong: bool,
}
impl From<String> for ProveErr {
    fn from(msg: String) -> Self {
        Self { msg, wrong: false }
    }
}

/// 拿 pass 和对方核对一次
async fn prove(device: &str, pass: &str, out: &mpsc::UnboundedSender<String>) -> Result<(), ProveErr> {
    let pass = pass.trim().to_string();
    let Some(ctl) = crate::identity::public(&config::read().sk) else { return Err("本机还没有身份密钥".to_string().into()) };
    let sid = crate::pake::new_sid();
    let hello = pair_ask(device, out, json!({ "v": 1, "k": "guest", "step": 0, "sid": sid })).await?;
    if hello["code"] == "nogp" {
        return Err("对方的客户端版本太旧，请让对方先升级".to_string().into());
    }
    if let Some(e) = hello["err"].as_str() {
        return Err(e.to_string().into());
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
        return Err(ProveErr { msg: if has("temp") { "对方只认 6 位数字的验证码" } else { "对方没有可用的验证方式" }.into(), wrong: true });
    }
    let mut last = String::from("验证码或固定密码不对");
    for (kind, secret) in tries {
        let sid = crate::pake::new_sid();
        let b = crate::pake::begin_as("guest", &secret, device, &sid, &ctl, &crate::pake::random_scalar());
        let r = pair_ask(device, out, json!({ "v": 1, "k": "guest", "step": 1, "sid": sid, "ctl": ctl, "kind": kind, "y": b.y })).await?;
        if let Some(e) = r["err"].as_str() {
            return Err(e.to_string().into());
        }
        let dev = r["dev"].as_str().unwrap_or_default();
        let Some(mac) = crate::pake::finish_as("guest", &b, &sid, &ctl, dev, r["y"].as_str().unwrap_or_default(), r["mac"].as_str().unwrap_or_default()) else {
            continue;
        };
        let done = pair_ask(device, out, json!({ "v": 1, "k": "guest", "step": 3, "sid": sid, "mac": mac })).await?;
        if done["ok"] == true {
            return Ok(());
        }
        if let Some(e) = done["err"].as_str() {
            last = e.to_string();
        }
    }
    Err(ProveErr { msg: last, wrong: true })
}

/// 界面输密码的窗口：先拿这个密码和对方核对一次，对了（并且勾了“记住密码”）才记下来
pub async fn check_pass(device: &str, pass: &str, remember: bool) -> Result<(), String> {
    let out = client().inner.lock().unwrap().out.clone().ok_or("还没有连上服务器")?;
    if pass.trim().is_empty() {
        return Err("请输入验证码或固定密码".into());
    }
    prove(device, pass, &out).await.map_err(|e| e.msg)?;
    pass_keep(device, pass, remember);
    Ok(())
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
    json!({ "anon": g.anon, "state": g.state, "message": g.message, "devices": g.devices, "tunnels": tunnels, "book": book(), "passes": pass_flags(), "user": g.user })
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
