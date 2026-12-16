//! 信令：连服务端 /ws，以被控端身份注册，转发 WebRTC 会话的 SDP / ICE
use crate::config::Config;
use crate::session;
use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use webrtc::peer_connection::RTCIceServer;

static EFFECTIVE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// 当前实际使用的服务器地址：借桥上线时指向桥，否则为空
#[cfg_attr(windows, allow(dead_code))]
pub fn effective_server() -> String {
    EFFECTIVE.lock().unwrap().clone()
}

/// 探测服务器：3 秒内收到真实的 HTTP 回应则返回耗时。
/// 只看 TCP 连不连得上不够：开着代理软件（虚拟网卡）时任何地址都“连得上”，所以要等到一个 HTTP 回应才算数
pub async fn probe(server: &str) -> Option<Duration> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let hp = server.split("://").nth(1).unwrap_or(server).trim_end_matches('/').to_string();
    let start = std::time::Instant::now();
    let probe = async {
        let mut s = tokio::net::TcpStream::connect(&hp).await.ok()?;
        s.write_all(format!("GET /manifest.webmanifest HTTP/1.0\r\nHost: {hp}\r\n\r\n").as_bytes()).await.ok()?;
        let mut buf = [0u8; 5];
        s.read_exact(&mut buf).await.ok()?;
        (&buf == b"HTTP/").then_some(())
    };
    matches!(tokio::time::timeout(Duration::from_secs(3), probe).await, Ok(Some(()))).then(|| start.elapsed())
}

/// 连续两次探测（间隔 2 秒）都失败才算不通：刚开机、刚换网时常有几秒的瞬时不通，不值得为此去借桥
async fn reachable(server: &str) -> bool {
    if probe(server).await.is_some() {
        return true;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    probe(server).await.is_some()
}

/// 本机能不能编真彩 4:4:4：上线时就告诉服务器，控制端在连接前就知道（不支持的直接不请求、开关置灰），
/// 不用每次连上试一下再关。查询本身出错（不是“不支持”）时不报，控制端照旧连上后再看
fn c444_value() -> &'static Value {
    static C444: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    C444.get_or_init(|| match crate::video::c444_caps() {
        Ok((h264, h265)) => json!({ "h264": h264, "h265": h265 }),
        Err(e) if e.starts_with("查询") => Value::Null,
        Err(e) => json!({ "h264": false, "h265": false, "why": e }),
    })
}

// ================= 另外挂靠的服务方 =================
// 一台设备可以同时在几家服务方注册（协议第 7 节）：哪家的用户来连，都由本机核对验证码 / 固定密码后放行。
// 主服务器（配置里的 server）之外的这些只做“被找到、被连接”：不借桥、不当桥、不组网、不上报诊断、不听升级通知

/// 配置里的 `servers_extra` 整理成规范写法：多条用分号隔开，每条 `ws://主机:端口 接入密钥`
/// （`wss://` 也行；写成 http(s):// 的自动换成 ws(s)://）。输入里可以用换行或分号分条。写法不对返回原因
pub fn normalize_servers_extra(text: &str) -> std::result::Result<String, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.split(|c| c == '\n' || c == ';').map(str::trim).filter(|l| !l.is_empty()) {
        let mut parts: Vec<&str> = line.split_whitespace().collect();
        if parts.is_empty() || parts.len() > 2 {
            return Err(format!("“{line}”：写成“服务器地址”，那台服务器要接入密钥的话写成“服务器地址 接入密钥”"));
        }
        // 接入密钥可以不写（大多数服务器不要）
        if parts.len() == 1 {
            parts.push("");
        }
        let url = parts[0].trim_end_matches('/');
        let url = if let Some(r) = url.strip_prefix("https://") {
            format!("wss://{r}")
        } else if let Some(r) = url.strip_prefix("http://") {
            format!("ws://{r}")
        } else {
            url.to_string()
        };
        let host = url.strip_prefix("wss://").or_else(|| url.strip_prefix("ws://")).ok_or_else(|| format!("“{line}”：地址要以 ws:// 或 wss:// 开头，例如 ws://example.com:8765"))?;
        let ok_host = !host.is_empty() && host.len() <= 255 && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
        if !ok_host {
            return Err(format!("“{line}”：地址写法不对，例如 ws://example.com:8765"));
        }
        if parts[1].len() > 200 || parts[1].contains('"') {
            return Err(format!("“{line}”：接入密钥写法不对"));
        }
        if !out.iter().any(|x| x.0 == url) {
            out.push((url, parts[1].to_string()));
        }
        if out.len() > 4 {
            return Err("最多加 4 家".into());
        }
    }
    Ok(out.iter().map(|(u, k)| if k.is_empty() { u.clone() } else { format!("{u} {k}") }).collect::<Vec<_>>().join(";"))
}

/// 规范写法的 `servers_extra` → (地址, 接入密钥)
pub fn parse_servers_extra(norm: &str) -> Vec<(String, String)> {
    norm.split(';').map(str::trim).filter(|l| !l.is_empty()).map(|l| l.split_once(' ').unwrap_or((l, ""))).map(|(u, k)| (u.to_string(), k.trim().to_string())).collect()
}

/// 读服务方的声明（`/.well-known/superdesk`，协议第 7 节），取它的信令地址。读不到、没写就返回空，调用方按 `<地址>/ws` 连
async fn discover_ws(server: &str) -> Option<String> {
    let url = format!("{}/.well-known/superdesk", crate::update::http_base(server));
    let body = tokio::task::spawn_blocking(move || {
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
        agent.get(&url).call().ok()?.into_string().ok()
    })
    .await
    .ok()??;
    let v: Value = serde_json::from_str(&body).ok()?;
    let ws = v["rendezvous"]["ws"].as_str()?.trim_end_matches('/').to_string();
    (ws.starts_with("ws://") || ws.starts_with("wss://")).then_some(ws)
}

/// 读一家站点的声明，给控制端“设备码@站点”用（协议第 7 节、8.3 第 4 步）。阻塞调用。
/// addr：`host[:port]`，或者带 http(s):// 的完整地址；不带协议时先试 https、再试 http（内网自建的常常没有证书）。
/// 返回 (网页地址, 信令地址, 开不开放免登录)
pub fn site_info(addr: &str) -> Result<(String, String, bool), String> {
    let addr = addr.trim().trim_end_matches('/');
    let host = addr.split_once("://").map(|x| x.1).unwrap_or(addr);
    if host.is_empty() || host.len() > 200 || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)) {
        return Err("站点地址不对，写成 域名 或 域名:端口".into());
    }
    let bases: Vec<String> = if addr.starts_with("http://") || addr.starts_with("https://") { vec![addr.to_string()] } else { vec![format!("https://{host}"), format!("http://{host}")] };
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
    for base in bases {
        let Some(body) = agent.get(&format!("{base}/.well-known/superdesk")).call().ok().and_then(|r| r.into_string().ok()) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&body) else { continue };
        if !v["rendezvous"].is_object() {
            continue;
        }
        let ws = v["rendezvous"]["ws"].as_str().unwrap_or_default().trim_end_matches('/').to_string();
        let ws = if ws.starts_with("ws://") || ws.starts_with("wss://") { ws } else { format!("{}/ws", base.replacen("http", "ws", 1)) };
        return Ok((base, ws, v["rendezvous"]["guest"] == true));
    }
    Err(format!("读不到 {host} 的服务声明：地址不对，或者那不是 SuperDesk 协议的站点"))
}

/// 本机在另外挂靠的各家那里用的设备码（协议 7.2）：默认和主服务方的一样，只有在那一家被别的设备占了才单独换一个，
/// 记在配置文件旁边的 extra-ids.json 里。主服务方上的设备码不受影响
fn extra_ids() -> HashMap<String, String> {
    std::fs::read(crate::config::path().with_file_name("extra-ids.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn extra_id(cfg: &Config, server: &str) -> String {
    extra_ids().remove(server).filter(|i| i.len() == 9 && i.bytes().all(|b| b.is_ascii_digit())).unwrap_or_else(|| cfg.id.clone())
}

/// 在这一家换一个新设备码，返回新码
fn extra_id_renew(server: &str) -> String {
    let id = rand::random_range(100_000_000u32..1_000_000_000u32).to_string();
    let mut m = extra_ids();
    m.insert(server.to_string(), id.clone());
    if let Err(e) = std::fs::write(crate::config::path().with_file_name("extra-ids.json"), serde_json::to_vec_pretty(&m).unwrap_or_default()) {
        log::warn!("记不下在 {server} 的设备码：{e}");
    }
    id
}

/// 每 5 秒对一下配置：多出来的服务方起一条连接，去掉的断开。在设置里改了不用重启
async fn extras(cfg: Config) {
    let mut tasks: HashMap<(String, String), tokio::task::JoinHandle<()>> = HashMap::new();
    loop {
        let fresh = crate::config::read();
        let main = fresh.server.trim_end_matches('/').to_string();
        let want: Vec<(String, String)> = parse_servers_extra(&fresh.servers_extra).into_iter().filter(|(s, _)| *s != main).collect();
        tasks.retain(|k, t| {
            let keep = want.contains(k);
            if !keep {
                log::info!("不再挂靠 {}", k.0);
                t.abort();
            }
            keep
        });
        crate::status::keep_extra(&want.iter().map(|w| w.0.clone()).collect::<Vec<_>>());
        for k in want {
            if !tasks.contains_key(&k) {
                tasks.insert(k.clone(), tokio::spawn(run_extra(cfg.clone(), k.0, k.1)));
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn run_extra(cfg: Config, server: String, key: String) {
    let mut backoff = Duration::from_secs(2);
    loop {
        if crate::status::control_off() {
            crate::status::set_extra(&server, "disabled", "被控已关闭", 0);
            while crate::status::control_off() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            backoff = Duration::from_secs(2);
        }
        crate::status::set_extra(&server, "connecting", "正在连接…", 0);
        match extra_once(&cfg, &server, &key).await {
            Ok(()) => {
                backoff = Duration::from_secs(2);
                crate::status::set_extra(&server, "connecting", "连接已断开，正在重连…", 0);
            }
            Err(e) => {
                log::warn!("挂靠的服务方 {server} 连接结束：{e:#}");
                crate::status::set_extra(&server, "offline", &format!("{e:#}"), 0);
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

/// 任务被取消（服务方从配置里去掉了）时把写出任务一起停掉
struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn extra_once(cfg: &Config, server: &str, key: &str) -> Result<()> {
    // 这一家用的设备码可能和主服务方的不一样：下面注册、核对密码、握手都按这一家的码来
    let mut own = cfg.clone();
    own.id = extra_id(cfg, server);
    let cfg = &own;
    crate::status::set_extra_id(server, &cfg.id);
    let default_url = format!("{server}/ws");
    let found = discover_ws(server).await.filter(|u| *u != default_url);
    let ws = match &found {
        Some(u) => match tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(u)).await {
            Ok(Ok(x)) => x.0,
            // 声明里的地址连不上（比如反向代理后面报错了协议）：退回约定的地址
            _ => tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(&default_url)).await??.0,
        },
        None => tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(&default_url)).await??.0,
    };
    let (mut sink, mut stream) = ws.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let _writer = AbortOnDrop(tokio::spawn(async move {
        while let Some(s) = out_rx.recv().await {
            if sink.send(Message::Text(s.into())).await.is_err() {
                break;
            }
        }
    }));
    let platform = if cfg!(target_os = "macos") { "darwin" } else if cfg!(windows) { "win32" } else { "linux" };
    out_tx.send(
        json!({ "type": "host", "key": key, "id": cfg.id, "secret": cfg.secret, "name": cfg.name, "platform": platform, "version": crate::update::VERSION,
                "via": "", "lans": [], "os": crate::status::os_version(), "arch": std::env::consts::ARCH, "caps": if crate::ask::supported() { json!(["gpake1", "norelay", "ask1"]) } else { json!(["gpake1", "norelay"]) }, "c444": c444_value(), "net": false,
                "reach": crate::reach::current(),
                "ident": crate::identity::register_proof(&cfg.sk, &cfg.id) })
            .to_string(),
    )?;
    // 网络可达性（规范 5.4）：上线时报了当时的结论，之后变了再报
    let mut reach_gen = crate::reach::gen();
    let mut ice: Vec<RTCIceServer> = Vec::new();
    let mut sessions: HashMap<String, mpsc::UnboundedSender<Value>> = HashMap::new();
    let mut tunnel_sids: std::collections::HashSet<String> = Default::default();
    let mut online = false;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut last_rx = std::time::Instant::now();
    loop {
        let next = tokio::select! {
            _ = tick.tick() => {
                if crate::status::control_off() {
                    return Ok(());
                }
                if last_rx.elapsed() > Duration::from_secs(100) {
                    return Err(anyhow!("100 秒没有收到服务器的任何消息，连接已失效"));
                }
                sessions.retain(|_, tx| !tx.is_closed());
                tunnel_sids.retain(|s| sessions.contains_key(s));
                if online {
                    crate::status::set_extra(server, "online", "", sessions.len() - tunnel_sids.len());
                    if crate::reach::gen() != reach_gen {
                        reach_gen = crate::reach::gen();
                        if let Some(r) = crate::reach::current() {
                            let _ = out_tx.send(json!({ "type": "reach", "nat": r["nat"], "v6": r["v6"] }).to_string());
                        }
                    }
                }
                continue;
            }
            m = stream.next() => m,
        };
        let msg = match next {
            Some(Ok(m)) => m,
            Some(Err(e)) => return Err(anyhow!(e)),
            None => return Err(anyhow!("服务器关闭了连接")),
        };
        last_rx = std::time::Instant::now();
        let Message::Text(text) = msg else { continue };
        let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
        match m["type"].as_str() {
            Some("ok") | Some("ice") => {
                ice = parse_ice(&m["ice"]);
                if m["type"] == "ok" {
                    online = true;
                    log::info!("已在 {server} 上线，ICE 服务器 {} 个", ice.len());
                }
            }
            Some("denied") => {
                // 设备码在这一家被别的设备占了：只在这一家换一个（主服务方上的不动），马上重连
                if m["reason"] == "id-taken" {
                    let id = extra_id_renew(server);
                    log::warn!("设备码 {} 在 {server} 上已被别的设备占用，在这一家改用 {id}", cfg.id);
                    return Ok(());
                }
                return Err(anyhow!("服务器拒绝接入：{}", m["message"].as_str().unwrap_or("这台服务器要接入密钥，或者填的接入密钥不对")));
            }
            Some("pair") => on_pair(cfg, &m, &out_tx),
            Some("session") => start_session(cfg, &m, &ice, &out_tx, &mut sessions, &mut tunnel_sids),
            Some("tunnel-relay") => {
                let _ = out_tx.send(json!({ "type": "tunnel-relay-deny", "rid": m["rid"], "message": "对方的端口隧道只走点对点" }).to_string());
            }
            Some("signal") => {
                if let Some(tx) = m["sid"].as_str().and_then(|s| sessions.get(s)) {
                    let _ = tx.send(m["data"].clone());
                }
            }
            Some("end") => {
                if let Some(sid) = m["sid"].as_str() {
                    sessions.remove(sid);
                }
            }
            _ => {}
        }
    }
}

/// 断线后按 1s、2s、4s… 最长 15s 退避重连，永不退出
pub async fn run(mut cfg: Config) {
    tokio::spawn(extras(cfg.clone()));
    let mut backoff = Duration::from_secs(1);
    loop {
        // 被控被关掉了：不连服务器，谁也连不进来；每秒看一眼开关有没有打开
        if crate::status::control_off() {
            crate::status::set("disabled", "被控已关闭", 0);
            crate::status::set_via("", "");
            while crate::status::control_off() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            backoff = Duration::from_secs(1);
        }
        crate::status::set("connecting", "正在连接服务器…", 0);
        // 直连不通时，在局域网里找一台能出去的被控端借道
        let via = if cfg.no_bridge || reachable(&cfg.server).await { None } else { crate::bridge::discover(&crate::bridge::group(&cfg)).await };
        match &via {
            Some(b) => {
                let eff = format!("ws://{}:{}", b.ip, b.tcp);
                log::info!("直连服务器不通，经同内网的 {} 桥接", b.ip);
                crate::status::set_via(&b.ip.to_string(), &eff);
                *EFFECTIVE.lock().unwrap() = eff;
            }
            None => {
                crate::status::set_via("", "");
                EFFECTIVE.lock().unwrap().clear();
            }
        }
        match connect_once(&mut cfg, via).await {
            Ok(()) => {
                backoff = Duration::from_secs(1);
                crate::status::set("connecting", "连接已断开，正在重连…", 0);
            }
            Err(e) => {
                log::warn!("信令连接结束：{e:#}");
                crate::status::set("offline", &format!("{e:#}"), 0);
            }
        }
        if crate::status::control_off() {
            continue;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(15));
    }
}

/// 见 `connect_once` 里的说明：把发给对方的候选地址里的“中继类型”改标成“公网映射类型”。只动打洞信令，别的消息原样返回
fn relabel_bridge_candidate(s: String) -> String {
    if s.contains("\"type\":\"signal\"") && s.contains(" typ relay") {
        s.replace(" typ relay", " typ srflx")
    } else {
        s
    }
}

/// 用户自己加的打洞 / 中继服务器（配置里的 `ice_extra`）整理成规范写法：多条用分号隔开，每条
/// `stun:主机:端口` 或 `turn:主机:端口 用户名 口令`（`turns:`、带 `?transport=tcp` 也行）。
/// 输入里可以用换行或分号分条。写法不对返回原因（给界面显示）
pub fn normalize_ice_extra(text: &str) -> std::result::Result<String, String> {
    let mut out = Vec::new();
    for line in text.split(|c| c == '\n' || c == ';').map(str::trim).filter(|l| !l.is_empty()) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let url = parts[0];
        let (scheme, rest) = url.split_once(':').ok_or_else(|| format!("“{line}”：要以 stun: 或 turn: 开头"))?;
        let scheme = scheme.to_ascii_lowercase();
        let host = rest.split('?').next().unwrap_or_default();
        let ok_host = !host.is_empty() && host.len() <= 255 && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
        let ok_query = rest.split_once('?').map(|(_, q)| matches!(q, "transport=udp" | "transport=tcp")).unwrap_or(true);
        if !ok_host || !ok_query || url.len() > 300 {
            return Err(format!("“{line}”：地址写法不对，例如 stun:example.com:3478"));
        }
        match (scheme.as_str(), parts.len()) {
            ("stun" | "stuns", 1) => out.push(format!("{scheme}:{rest}")),
            ("stun" | "stuns", _) => return Err(format!("“{line}”：stun 地址后面不用写别的")),
            ("turn" | "turns", 3) if parts[1].len() <= 200 && parts[2].len() <= 200 => out.push(format!("{scheme}:{rest} {} {}", parts[1], parts[2])),
            ("turn" | "turns", _) => return Err(format!("“{line}”：turn 地址后面要跟用户名和口令，用空格隔开")),
            _ => return Err(format!("“{line}”：要以 stun: 或 turn: 开头")),
        }
        if out.len() > 8 {
            return Err("最多加 8 条".into());
        }
    }
    out.dedup();
    Ok(out.join(";"))
}

/// 规范写法的 `ice_extra`（normalize_ice_extra 的结果）→ 一条条服务器
pub fn parse_ice_extra(norm: &str) -> Vec<RTCIceServer> {
    norm.split(';')
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut p = l.split_whitespace();
            RTCIceServer {
                urls: vec![p.next().unwrap_or_default().to_string()],
                username: p.next().unwrap_or_default().into(),
                credential: p.next().unwrap_or_default().into(),
                ..Default::default()
            }
        })
        .collect()
}

/// 会合服务下发的打洞 / 中继服务器，后面接上用户自己在本机加的（协议第 5 节：传输管道可以自己配、可以换）
pub fn parse_ice(v: &Value) -> Vec<RTCIceServer> {
    let mut list = parse_ice_served(v);
    for s in parse_ice_extra(&crate::config::read().ice_extra) {
        if !list.iter().any(|x| x.urls == s.urls) {
            list.push(s);
        }
    }
    list
}

fn parse_ice_served(v: &Value) -> Vec<RTCIceServer> {
    v.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    let urls = match &s["urls"] {
                        Value::String(u) => vec![u.clone()],
                        Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
                        _ => return None,
                    };
                    Some(RTCIceServer {
                        urls,
                        username: s["username"].as_str().unwrap_or_default().into(),
                        credential: s["credential"].as_str().unwrap_or_default().into(),
                        ..Default::default()
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 服务器转来的 `pair` 消息（data.k = "guest"）：验证码 / 固定密码的核对（access.rs），或者不知道密码的人发来的
/// “请求连接”（step 以 ask 开头，ask.rs）。算完原路回给那个控制端。主服务器和另外注册的服务器共用
fn on_pair(cfg: &Config, m: &Value, out_tx: &mpsc::UnboundedSender<String>) {
    let (who, acct, d) = (m["who"].as_str().unwrap_or_default(), m["acct"] == true, &m["data"]);
    let reply = if d["k"] != "guest" {
        Some(json!({ "v": 1, "sid": d["sid"], "err": "短码配对已经停用，请用这台设备的验证码或固定密码连接" }))
    } else if d["step"].as_str().is_some_and(|s| s.starts_with("ask")) {
        crate::ask::handle(cfg, who, acct, d, &m["from"], out_tx)
    } else {
        Some(crate::access::pake(cfg, who, acct, d))
    };
    if let Some(reply) = reply {
        let _ = out_tx.send(json!({ "type": "pair", "to": m["from"], "data": reply }).to_string());
    }
}

/// 服务器转来一次新会话：先过“核对过密码没有”这一关，再按种类交给隧道或远控会话。主服务器和另外注册的服务器共用
fn start_session(cfg: &Config, m: &Value, ice: &[RTCIceServer], out_tx: &mpsc::UnboundedSender<String>, sessions: &mut HashMap<String, mpsc::UnboundedSender<Value>>, tunnel_sids: &mut std::collections::HashSet<String>) {
        let sid = m["sid"].as_str().unwrap_or_default().to_string();
        // 谁来都要先和本机核对过验证码 / 固定密码（gp，不经服务器，access::pake），回 answer 时凭身份签名兑通行票
        // （identity::check_answer）。guest = 服务器说来的人不是这台设备自己账号的：据此挡外人（“仅同账号”）、弹同意
        let gp = m["gp"] == true;
        {
            let pass_ok = if !gp {
                Err("这台设备要求先输验证码或固定密码，本控制端版本太旧。请升级后再试".to_string())
            } else {
                crate::access::gate(cfg, m["guest"] != true)
            };
            // Linux 服务器版没有画面：要画面的会话直接回绝并说明，不等它建到一半才失败
            let pass_ok = pass_ok.and_then(|_| {
                if cfg!(target_os = "linux") && m["opts"]["noVideo"] != true && m["opts"]["tunnel"] != true {
                    Err("这台设备是 Linux 服务器版，没有画面，只能用远程终端、文件传输和端口隧道".to_string())
                } else {
                    Ok(())
                }
            });
            if let Err(why) = pass_ok {
                log::warn!("拒绝会话 {sid}（{}）：{why}", m["from"].as_str().unwrap_or("未知"));
                let _ = out_tx.send(json!({ "type": "signal", "sid": sid, "data": { "denied": why } }).to_string());
                let _ = out_tx.send(json!({ "type": "end", "sid": sid }).to_string());
                return;
            }
        }
        let (tx, rx) = mpsc::unbounded_channel();
        sessions.insert(sid.clone(), tx);
        if m["opts"]["tunnel"] == true {
            tunnel_sids.insert(sid.clone());
            log::info!("新隧道会话 {sid}");
            let from = m["from"].as_str().unwrap_or("未知").to_string();
            let guest = m["guest"] == true;
            let (cfg2, ice2, out2) = (cfg.clone(), ice.to_vec(), out_tx.clone());
            // 先过授权这一关（可能要弹窗等人点），通过了才真正建立通道
            let task = tokio::spawn(async move {
                let say = |v: Value| {
                    let _ = out2.send(json!({ "type": "signal", "sid": sid, "data": v }).to_string());
                };
                if crate::consent::needs_prompt(&cfg2, guest) {
                    say(json!({ "consent": "pending" }));
                }
                match crate::consent::check(&cfg2, &from, guest).await {
                    crate::consent::Decision::Allow(until) => {
                        say(json!({ "consent": "granted", "until": until }));
                        crate::tunnel::host_session(sid, from.clone(), ice2, out2.clone(), rx).await;
                    }
                    crate::consent::Decision::Deny(why) => {
                        log::warn!("拒绝隧道会话 {sid}：{why}");
                        say(json!({ "consent": "denied", "message": why }));
                        let _ = out2.send(json!({ "type": "end", "sid": sid }).to_string());
                    }
                }
            });
            crate::consent::register(task.abort_handle());
        } else {
            log::info!("新会话 {sid}");
            // 来访者是不是同账号、是谁：以服务器的说法为准，盖掉控制端自己可能带的同名字段（远程终端据此判断要不要弹同意）
            // opts 不是对象（控制端乱填）时当成空的：不能因此漏掉下面这几个字段，把访客当成同账号
            let mut opts = if m["opts"].is_object() { m["opts"].clone() } else { json!({}) };
            opts["_guest"] = json!(m["guest"] == true);
            opts["_gp"] = json!(gp);
            opts["_from"] = m["from"].clone();
            tokio::spawn(session::run(sid, opts, ice.to_vec(), out_tx.clone(), rx));
        }
}

async fn connect_once(cfg: &mut Config, via: Option<crate::bridge::Found>) -> Result<()> {
    let server = match &via {
        Some(b) => format!("ws://{}:{}", b.ip, b.tcp),
        None => cfg.server.trim_end_matches('/').to_string(),
    };
    let url = format!("{server}/ws");
    let mut bridge_task: Option<tokio::task::JoinHandle<()>> = None;
    log::info!("连接信令服务器 {url}");
    let (ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(&url)).await??;
    let (mut sink, mut stream) = ws.split();

    // 各会话通过 out_tx 往服务端发消息，由这个任务统一写出
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    // 借桥上线并且用的是桥上的精简中继时，报给对方的那个“中继地址”其实是桥的路由器上的公网映射，
    // 要靠两边同时互发探测才能打通（和普通的打洞一样）。但控制端会把所有“中继类型”的地址晚 2 秒才拿去探测
    // （本意是让直连优先于服务器中继），等它开始发的时候我们这边的探测早就发完了，两边永远错开——
    // 诊断里看到的就是桥发出 8 个探测、一个回应都收不到，最后只能落到服务器中继上。
    // 所以把这个地址按“公网映射地址”（srflx）报出去：对方会立刻开始探测，和我们这边对上
    let relabel = via.as_ref().is_some_and(|b| b.turn > 0);
    let writer = tokio::spawn(async move {
        while let Some(s) = out_rx.recv().await {
            let s = if relabel { relabel_bridge_candidate(s) } else { s };
            if sink.send(Message::Text(s.into())).await.is_err() {
                break;
            }
        }
    });

    // 本机的内网地址（可能有几块网卡）：给设备列表显示，也让服务器把经本机桥接的子内网设备挂到本机下面。
    // 代理软件虚拟网卡的假地址（198.18.x）不算
    let lans: Vec<String> = if_addrs::get_if_addrs()
        .map(|l| l.into_iter().filter(|i| !i.is_loopback()).filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(v) if v.is_private() => Some(v.to_string()),
            _ => None,
        }).collect())
        .unwrap_or_default();
    let platform = if cfg!(target_os = "macos") { "darwin" } else if cfg!(windows) { "win32" } else { "linux" };
    // caps：告诉服务器本机认得哪些新消息。tele1 = 诊断上报（tele）、远程调级（debug）、拉日志（logs）；
    // 配置里关了上传就不报这个能力，服务器也就不会来要
    let mut caps: Vec<&str> = if cfg.no_telemetry { vec![] } else { vec!["tele1"] };
    // gpake1 = 验证码 / 固定密码不经服务器核对（access::pake，协议第 3.6 节）。所有连接都要过这一关
    caps.push("gpake1");
    // norelay = 不接受“经服务器转发”的端口隧道（见下面的 tunnel-relay）：控制端看到就不去试，直接等点对点
    caps.push("norelay");
    // ask1 = 受理“请求连接”（ask.rs，规范 3.5）：有界面、弹得出询问的版本才报；没报的，服务器直接替本机回绝，对方不用干等。
    // 设置里关了也照报，关没关由本机在收到请求时回答（随时能改，不用重新上线）
    if crate::ask::supported() {
        caps.push("ask1");
    }
    // net1 = 能组网（mesh.rs，协议第 9 节）。只有带了虚拟网卡实现的才报
    if crate::mesh::supported() {
        caps.push("net1");
    }
    // meet1 = 能把屏幕共享进会议（meet.rs，协议第 10.5 节）。要有画面采集
    #[cfg(any(target_os = "macos", windows))]
    caps.push("meet1");
    // noscreen = 没有画面（Linux 服务器版）：只能开终端、传文件、开隧道、组网，控制端据此不给“远程控制”
    if cfg!(target_os = "linux") {
        caps.push("noscreen");
    }
    log::info!("设备身份指纹 {}", crate::identity::fingerprint(&cfg.sk).unwrap_or_default());
    // 本机能不能编真彩 4:4:4：上线时就告诉服务器，控制端在连接前就知道（不支持的直接不请求、开关置灰），
    // 不用每次连上试一下再关。查询本身出错（不是“不支持”）时不报，控制端照旧连上后再看
    let c444 = c444_value();
    out_tx.send(
        json!({ "type": "host", "key": cfg.key, "id": cfg.id, "secret": cfg.secret, "name": cfg.name, "platform": platform, "version": crate::update::VERSION,
                "via": via.as_ref().map(|b| b.ip.to_string()).unwrap_or_default(), "lans": lans, "nics": crate::wol::nics_json(),
                "os": crate::status::os_version(), "arch": std::env::consts::ARCH, "caps": caps, "c444": c444,
                // 组网开关的当前值；网卡真开起来之后 mesh.rs 还会用 net-on 报一次
                "net": cfg.net && crate::mesh::supported(),
                // 网络可达性（规范 5.4）：适不适合点对点直连。刚启动还没测出来时是 null，测出来后用 reach 消息再报
                "reach": crate::reach::current(),
                "ident": crate::identity::register_proof(&cfg.sk, &cfg.id) })
            .to_string(),
    )?;
    let mut reach_gen = crate::reach::gen();

    let mut ice: Vec<RTCIceServer> = Vec::new();
    let mut sessions: HashMap<String, mpsc::UnboundedSender<Value>> = HashMap::new();
    let mut tunnel_sids: std::collections::HashSet<String> = Default::default();
    let mut online = false;

    // 借桥上线后 30 秒复查一次，之后每 5 分钟一次：直连恢复了，或者出现了明显更好的桥，就在没有会话时切过去
    let mut recheck = tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_secs(30), Duration::from_secs(300));
    let mut off_tick = tokio::time::interval(Duration::from_secs(1));
    // 上次从服务器收到东西（包括心跳）的时刻。服务器每 30 秒发一次心跳，100 秒什么都没收到就说明
    // 这条连接已经断了而本端不知道（服务器换了公网 IP、中间的路由器把连接忘了等，都不会有任何通知）。
    // 不主动断开重连的话，设备会一直以为自己在线，实际上谁也连不上它。
    // 注意：这个判断必须放在每秒一次的检查里。以前写成给“等下一条消息”套一个 100 秒超时，
    // 但那个等待每秒都会因为别的分支被重新开始，超时永远到不了——0.11.7 到 0.12.6 这个保护实际上是失效的
    let mut last_rx = std::time::Instant::now();
    let result = loop {
        let next = tokio::select! {
            _ = off_tick.tick() => {
                // 界面上关掉了被控：马上断开（正在进行的会话也随之结束）
                if crate::status::control_off() {
                    log::info!("被控已被关闭，断开服务器");
                    break Ok(());
                }
                if last_rx.elapsed() > Duration::from_secs(100) {
                    break Err(anyhow!("100 秒没有收到服务器的任何消息，连接已失效"));
                }
                // 被控端自己结束的会话（出错、对方掉线）服务器不会再发 end 回来：会话任务一结束就从表里去掉。
                // 以前一直留着，“正在被远控”的计数永远不归零，自动升级就以“有人在用”为由一推再推（最多 12 小时）
                let before = sessions.len();
                sessions.retain(|_, tx| !tx.is_closed());
                if online && sessions.len() != before {
                    tunnel_sids.retain(|s| sessions.contains_key(s));
                    crate::status::set("online", "", sessions.len() - tunnel_sids.len());
                }
                // 不属于某个会话的诊断（桥接中继的统计等）：归在 “bridge” 名下报给服务器
                if online {
                    // 网络可达性变了（换了网络、刚测出来）：报给服务器，设备列表里的“直连 / 中继”跟着变
                    if crate::reach::gen() != reach_gen {
                        reach_gen = crate::reach::gen();
                        if let Some(r) = crate::reach::current() {
                            let _ = out_tx.send(json!({ "type": "reach", "nat": r["nat"], "v6": r["v6"] }).to_string());
                        }
                    }
                    for (ev, d) in crate::status::take_reports() {
                        let _ = out_tx.send(json!({ "type": "diag", "sid": "bridge", "ev": ev, "d": d }).to_string());
                    }
                    // 飞行记录仪：攒批的警告 / 错误、事故、崩溃记录（老服务器不认 tele，那边没启用时这里什么都不返回）
                    for s in crate::flight::tick() {
                        let _ = out_tx.send(s);
                    }
                }
                continue;
            }
            m = stream.next() => m,
            _ = recheck.tick(), if via.is_some() => {
                sessions.retain(|_, tx| !tx.is_closed());
                if sessions.is_empty() {
                    if reachable(&cfg.server).await {
                        log::info!("直连服务器恢复了，离开桥接");
                        break Ok(());
                    }
                    let cur = via.as_ref().unwrap().ip;
                    let all = crate::bridge::discover_all(&crate::bridge::group(cfg)).await;
                    if let (Some(best), Some(mine)) = (all.first(), all.iter().find(|b| b.ip == cur)) {
                        // 常开的桥（网关）分数更好就换；其余要明显更好才换（bridge::should_switch）
                        if crate::bridge::should_switch(mine, best) {
                            log::info!("发现更好的桥 {}（{}），当前 {}（{}），切换", best.ip, best.describe(), cur, mine.describe());
                            break Ok(());
                        }
                    }
                }
                continue;
            }
        };
        let msg = match next {
            Some(Ok(m)) => m,
            Some(Err(e)) => break Err(anyhow!(e)),
            None => break Err(anyhow!("服务器关闭了连接")),
        };
        last_rx = std::time::Instant::now();
        let Message::Text(text) = msg else { continue };
        let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
        // 服务器换了打洞 / 中继地址（只对直连上线的设备；借桥上线的地址是指向桥的，不受影响）
        if m["type"] == "ice" && via.is_none() {
            ice = parse_ice(&m["ice"]);
            crate::status::set_ice(ice.iter().flat_map(|s| s.urls.clone()).collect());
            crate::mesh::send(cfg, crate::mesh::Cmd::Ice(ice.clone()));
            continue;
        }
        sessions.retain(|_, tx| !tx.is_closed());
        let kind = m["type"].as_str().unwrap_or_default().to_string();
        match m["type"].as_str() {
            Some("ok") => {
                ice = parse_ice(&m["ice"]);
                // 上线时服务器顺带告知最新版本号：落后就马上升级
                crate::update::request_check(m["latest"].as_str().unwrap_or_default());
                let relay_hp = ice.iter().flat_map(|s| s.urls.iter()).find_map(|u| u.strip_prefix("stun:")).map(|u| u.split('?').next().unwrap_or(u).to_string());
                match &via {
                    // 借桥上线：STUN / TURN 也改成指向桥，由桥转给服务器
                    // 桥上有精简中继：只用它。画面走 本机 ⇄ 桥（局域网）⇄ 控制端（打洞），不经服务器，也不占服务器的中继端口。
                    // 控制端打不了洞时，它那边还有服务器中继可用，一样连得通
                    Some(b) if b.turn > 0 => {
                        log::info!("桥 {} 提供中继，画面经它直连控制端", b.ip);
                        ice = vec![RTCIceServer {
                            urls: vec![format!("turn:{}:{}?transport=udp", b.ip, b.turn)],
                            username: crate::bridge_turn::USER.into(),
                            credential: crate::bridge_turn::credential(&crate::bridge::group(cfg)),
                            ..Default::default()
                        }];
                    }
                    Some(b) => {
                        for s in ice.iter_mut() {
                            for u in s.urls.iter_mut() {
                                if let Some((scheme, rest)) = u.split_once(':') {
                                    let query = rest.split_once('?').map(|x| format!("?{}", x.1)).unwrap_or_default();
                                    *u = format!("{scheme}:{}:{}{query}", b.ip, b.udp);
                                }
                            }
                        }
                    }
                    // 直连上线：顺便给同内网里出不去的设备当桥
                    None if !cfg.no_bridge && bridge_task.is_none() => {
                        let stun: Vec<String> = ice.iter().flat_map(|s| s.urls.iter()).filter_map(|u| u.strip_prefix("stun:")).map(|u| u.split('?').next().unwrap_or(u).to_string()).collect();
                        bridge_task = Some(tokio::spawn(crate::bridge::serve(cfg.server.clone(), crate::bridge::group(cfg), relay_hp, stun)));
                    }
                    None => {}
                }
                crate::status::set_ice(ice.iter().flat_map(|s| s.urls.clone()).collect());
                // 测网络可达性用服务器给的 STUN；借桥上线的不测（结论由桥定）
                let stun: Vec<String> = parse_ice(&m["ice"]).iter().flat_map(|s| s.urls.iter()).filter_map(|u| u.strip_prefix("stun:")).map(|u| u.split('?').next().unwrap_or(u).to_string()).collect();
                crate::reach::start(stun, via.as_ref().map(|b| b.turn > 0));
                online = true;
                log::info!("已上线，设备码 {}，ICE 服务器 {} 个", cfg.id, ice.len());
                // 组网：把打洞 / 中继地址和服务器分的虚拟 IP 交给它（借桥上线时地址已经改成指向桥的了）
                crate::mesh::send(cfg, crate::mesh::Cmd::Ice(ice.clone()));
                crate::mesh::send(cfg, crate::mesh::Cmd::Up { out: out_tx.clone(), net: m["net"].clone() });
                // 服务器的诊断上报要求（老服务器的应答里没有这一项：整条上报通道不启用）
                crate::flight::on_online(&m["tele"], cfg.no_telemetry);
                if crate::flight::uploading() {
                    // 环境指纹要枚举显示器、查授权，放到阻塞线程里做；好了随下一批发出去
                    let via_ip = via.as_ref().map(|b| b.ip.to_string()).unwrap_or_default();
                    tokio::task::spawn_blocking(move || crate::flight::set_boot(crate::status::boot_info(&via_ip)));
                }
            }
            Some("denied") => {
                if m["reason"] == "id-taken" {
                    log::warn!("设备码 {} 已被其他设备占用，换一个新设备码", cfg.id);
                    cfg.reset_identity()?;
                    break Ok(());
                }
                break Err(anyhow!("服务器拒绝接入：{}", m["message"].as_str().unwrap_or("这台服务器要接入密钥，或者填的接入密钥不对")));
            }
            // 验证码 / 固定密码的核对：服务器转来的控制端消息，算完原路回给它（access.rs，data.k = "guest"）
            Some("pair") => on_pair(cfg, &m, &out_tx),
            Some("session") => start_session(cfg, &m, &ice, &out_tx, &mut sessions, &mut tunnel_sids),
            Some("tunnel-relay") => {
                // 这条路上的数据经服务器转发、没有端到端加密，也不带控制端身份、核对不了密码：一律不接受，端口隧道只走点对点
                log::warn!("拒绝隧道中继（{}）：端口隧道只走点对点", m["from"].as_str().unwrap_or("未知"));
                let _ = out_tx.send(json!({ "type": "tunnel-relay-deny", "rid": m["rid"], "message": "对方的端口隧道只走点对点" }).to_string());
            }
            // 服务器让本机替同一局域网里关着的电脑发开机魔术包
            Some("wake") => {
                let (cmd, out) = (m.clone(), out_tx.clone());
                tokio::task::spawn_blocking(move || {
                    let sent = crate::wol::send(&cmd);
                    // 测试绑定时服务器带了 token，要知道这边到底发出去没有
                    if let Some(t) = cmd["token"].as_str() {
                        let _ = out.send(json!({ "type": "wol-sent", "token": t, "sent": sent }).to_string());
                    }
                });
            }
            // 测试绑定代发设备：本机（要被叫醒的那台）先听几秒，看能不能收到代发设备发来的魔术包
            Some("wol-listen") => {
                let (token, secs, out) = (m["token"].as_str().unwrap_or_default().to_string(), m["secs"].as_u64().unwrap_or(6), out_tx.clone());
                tokio::task::spawn_blocking(move || {
                    let o2 = out.clone();
                    let t2 = token.clone();
                    let mut r = crate::wol::listen(secs, move || {
                        let _ = o2.send(json!({ "type": "wol-ready", "token": t2 }).to_string());
                    });
                    r["type"] = json!("wol-heard");
                    r["token"] = json!(token);
                    let _ = out.send(r.to_string());
                });
            }
            // 管理员远程调高 / 调回这台设备的诊断上报级别
            Some("debug") => {
                log::info!("服务器调整诊断上报：级别 {}，实时 {}", m["level"].as_str().unwrap_or("info"), m["live"] == true);
                crate::flight::set_remote(&m);
            }
            // 管理员拉最近的日志：从内存里的缓冲取，分块回传
            Some("logs") => {
                let (req, off, out) = (m.clone(), cfg.no_telemetry, out_tx.clone());
                tokio::task::spawn_blocking(move || {
                    for s in crate::flight::logs_reply(&req, off) {
                        let _ = out.send(s);
                    }
                });
            }
            // 组网：可以互通的设备名单、对端经服务器转来的信令
            Some("net-peers") => {
                // need：没登录账号的设备不组网（协议 9.1）。先定能不能开网卡，再给名单
                crate::mesh::send(cfg, crate::mesh::Cmd::Gate(m["need"].as_str().unwrap_or_default().to_string()));
                crate::mesh::send(cfg, crate::mesh::Cmd::Peers(m["list"].clone()));
            }
            Some("net") => crate::mesh::send(cfg, crate::mesh::Cmd::Net { from: m["from"].as_str().unwrap_or_default().to_string(), data: m["data"].clone() }),
            // 账号下的人想把这台电脑的屏幕共享进会议：本机弹窗点了允许才推（meet.rs）
            #[cfg(any(target_os = "macos", windows))]
            Some("meet-share") => crate::meet::start(&cfg.server, &m),
            // 服务器上发布了新版本
            Some("update") => crate::update::request_check(m["version"].as_str().unwrap_or_default()),
            Some("signal") => {
                if let Some(tx) = m["sid"].as_str().and_then(|s| sessions.get(s)) {
                    let _ = tx.send(m["data"].clone());
                }
            }
            Some("end") => {
                if let Some(sid) = m["sid"].as_str() {
                    // 丢掉发送端，会话任务收到通道关闭后自行清理
                    sessions.remove(sid);
                    log::info!("会话 {sid} 被对方结束");
                }
            }
            _ => {}
        }
        if online && matches!(kind.as_str(), "ok" | "session" | "end") {
            // “正在被远控的会话数”不算隧道通道：对方的隧道通道哪怕空闲也会一直挂着，
            // 把它算进去的话这台电脑就永远“有人在用”，自动升级永远轮不到。隧道是否在用看的是上面开着的连接数
            tunnel_sids.retain(|s| sessions.contains_key(s));
            crate::status::set("online", "", sessions.len() - tunnel_sids.len());
        }
    };
    writer.abort();
    crate::flight::on_offline();
    crate::mesh::send(cfg, crate::mesh::Cmd::Down);
    if let Some(t) = bridge_task {
        t.abort();
    }
    if online {
        log::info!("与服务器断开");
    }
    result
}

#[cfg(test)]
mod ice_extra_tests {
    use super::*;

    #[test]
    fn normalize() {
        assert_eq!(normalize_ice_extra("").unwrap(), "");
        assert_eq!(normalize_ice_extra(" STUN:a.example.com:3478 \n\nturn:1.2.3.4:3478?transport=tcp  bob   s3cret ").unwrap(), "stun:a.example.com:3478;turn:1.2.3.4:3478?transport=tcp bob s3cret");
        assert_eq!(normalize_ice_extra("stun:a:1;stun:a:1").unwrap(), "stun:a:1");
        assert!(normalize_ice_extra("http://a").is_err());
        assert!(normalize_ice_extra("turn:a:3478").is_err(), "turn 必须带用户名和口令");
        assert!(normalize_ice_extra("stun:a:3478 x").is_err());
        assert!(normalize_ice_extra("stun:a b:3478").is_err());
        assert!(normalize_ice_extra("turn:a:3478?x=1 u p").is_err());
        assert!(normalize_ice_extra(&"stun:a:1\n".repeat(1).repeat(1)).is_ok());
        let many: String = (0..9).map(|i| format!("stun:h{i}:1\n")).collect();
        assert!(normalize_ice_extra(&many).is_err());
    }

    #[test]
    fn parse() {
        let v = parse_ice_extra("stun:a:1;turn:b:2 u p");
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].urls[0].as_str(), v[0].username.as_str()), ("stun:a:1", ""));
        assert_eq!((v[1].urls[0].as_str(), v[1].username.as_str(), v[1].credential.as_str()), ("turn:b:2", "u", "p"));
    }
}

#[cfg(test)]
mod servers_extra_tests {
    use super::*;

    #[test]
    fn normalize() {
        assert_eq!(normalize_servers_extra("").unwrap(), "");
        assert_eq!(normalize_servers_extra(" https://a.example.com/  k1 \nws://b:8765 k2;ws://b:8765 k3").unwrap(), "wss://a.example.com k1;ws://b:8765 k2");
        assert_eq!(normalize_servers_extra("ws://a:1; ws://b:2 k").unwrap(), "ws://a:1;ws://b:2 k", "接入密钥可以不写");
        assert_eq!(parse_servers_extra("ws://a:1;ws://b:2 k"), vec![("ws://a:1".to_string(), String::new()), ("ws://b:2".to_string(), "k".to_string())]);
        assert!(normalize_servers_extra("ws://a:1 k extra").is_err());
        assert!(normalize_servers_extra("ftp://a k").is_err());
        assert!(normalize_servers_extra("ws://a/b k").is_err());
        let many: String = (0..5).map(|i| format!("ws://h{i}:1 k\n")).collect();
        assert!(normalize_servers_extra(&many).is_err());
        assert_eq!(parse_servers_extra("wss://a.example.com k1;ws://b:8765 k2"), vec![("wss://a.example.com".to_string(), "k1".to_string()), ("ws://b:8765".to_string(), "k2".to_string())]);
        assert!(parse_servers_extra("").is_empty());
    }
}
