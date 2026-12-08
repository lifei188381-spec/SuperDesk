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

/// 断线后按 1s、2s、4s… 最长 15s 退避重连，永不退出
pub async fn run(mut cfg: Config) {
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
        let via = if cfg.no_bridge || reachable(&cfg.server).await { None } else { crate::bridge::discover(&cfg.key).await };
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

pub fn parse_ice(v: &Value) -> Vec<RTCIceServer> {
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
    // pair1 = 认得短码配对消息（pair，见 pair.rs）；scope1 = 授权名单按权限范围放行（authz.rs，协议第 3.5 节）
    let mut caps: Vec<&str> = if cfg.no_telemetry { vec![] } else { vec!["tele1"] };
    caps.push("pair1");
    caps.push("scope1");
    // gpake1 = 访客的验证码 / 访问密码可以不经服务器核对（access::pake，协议第 3.6 节）
    caps.push("gpake1");
    // norelay = 不接受“经服务器转发”的端口隧道（见下面的 tunnel-relay）：控制端看到就不去试，直接等点对点
    if cfg.auth_mode == "locked" {
        caps.push("norelay");
    }
    // net1 = 能组网（mesh.rs，协议第 9 节）。只有带了虚拟网卡实现的才报
    if crate::mesh::supported() {
        caps.push("net1");
    }
    log::info!("设备身份指纹 {}", crate::identity::fingerprint(&cfg.sk).unwrap_or_default());
    // 本机能不能编真彩 4:4:4：上线时就告诉服务器，控制端在连接前就知道（不支持的直接不请求、开关置灰），
    // 不用每次连上试一下再关。查询本身出错（不是“不支持”）时不报，控制端照旧连上后再看
    static C444: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    let c444 = C444.get_or_init(|| match crate::video::c444_caps() {
        Ok((h264, h265)) => json!({ "h264": h264, "h265": h265 }),
        Err(e) if e.starts_with("查询") => Value::Null,
        Err(e) => json!({ "h264": false, "h265": false, "why": e }),
    });
    out_tx.send(
        json!({ "type": "host", "key": cfg.key, "id": cfg.id, "secret": cfg.secret, "name": cfg.name, "platform": platform, "version": crate::update::VERSION,
                "via": via.as_ref().map(|b| b.ip.to_string()).unwrap_or_default(), "lans": lans, "nics": crate::wol::nics_json(),
                "os": crate::status::os_version(), "arch": std::env::consts::ARCH, "caps": caps, "c444": c444,
                // 组网开关的当前值；网卡真开起来之后 mesh.rs 还会用 net-on 报一次
                "net": cfg.net && crate::mesh::supported(),
                "ident": crate::identity::register_proof(&cfg.sk, &cfg.id) })
            .to_string(),
    )?;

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
                    let all = crate::bridge::discover_all(&cfg.key).await;
                    if let (Some(best), Some(mine)) = (all.first(), all.iter().find(|b| b.ip == cur)) {
                        // 至少好 30% 且差 20 分以上才换，避免在差不多的桥之间来回跳
                        if best.ip != cur && mine.score() - best.score() > 20.max(mine.score() * 3 / 10) {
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
                            credential: crate::bridge_turn::credential(&cfg.key),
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
                        bridge_task = Some(tokio::spawn(crate::bridge::serve(cfg.server.clone(), cfg.key.clone(), relay_hp, stun)));
                    }
                    None => {}
                }
                crate::status::set_ice(ice.iter().flat_map(|s| s.urls.clone()).collect());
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
                break Err(anyhow!("服务器拒绝接入：{}", m["message"].as_str().unwrap_or("接入密钥错误")));
            }
            // 短码配对：服务器转来的控制端消息，算完原路回给它（pair.rs）
            Some("pair") => {
                // 同一条转交通道上还走访客的密码核对（data.k = "guest"，access.rs）
                let who = m["who"].as_str().unwrap_or_default();
                let reply = if m["data"]["k"] == "guest" { crate::access::pake(cfg, who, &m["data"]) } else { crate::pair::handle(cfg, who, &m["data"]) };
                let _ = out_tx.send(json!({ "type": "pair", "to": m["from"], "data": reply }).to_string());
            }
            Some("session") => {
                let sid = m["sid"].as_str().unwrap_or_default().to_string();
                // 不是同账号的人凭设备码来访：验证码 / 访问密码由本机核对。
                // gp：控制端说密码已经和本机核对过了（不经服务器，access::pake），回 answer 时凭身份签名兑通行票（identity::check_answer）；
                // 没有 gp 的是老控制端，密码明文经服务器带过来，当场核对——锁定模式不认这种（服务器看得到密码，就能冒充访客）
                let gp = m["guest"] == true && m["gp"] == true;
                if m["guest"] == true {
                    let pass_ok = if gp {
                        crate::access::disabled(cfg)
                    } else if crate::config::read().auth_mode == "locked" {
                        Err("这台设备开了锁定模式，凭验证码访问需要新版的控制端（验证码不再经过服务器）。请升级后再试".to_string())
                    } else {
                        crate::access::check(cfg, m["pass"].as_str().unwrap_or_default())
                    };
                    if let Err(why) = pass_ok {
                        log::warn!("拒绝会话 {sid}（{}）：{why}", m["from"].as_str().unwrap_or("未知"));
                        let _ = out_tx.send(json!({ "type": "signal", "sid": sid, "data": { "denied": why } }).to_string());
                        let _ = out_tx.send(json!({ "type": "end", "sid": sid }).to_string());
                        continue;
                    }
                }
                let (tx, rx) = mpsc::unbounded_channel();
                sessions.insert(sid.clone(), tx);
                if m["opts"]["tunnel"] == true {
                    tunnel_sids.insert(sid.clone());
                    log::info!("新隧道会话 {sid}");
                    let from = m["from"].as_str().unwrap_or("未知").to_string();
                    let guest = m["guest"] == true;
                    let (cfg2, ice2, out2) = (cfg.clone(), ice.clone(), out_tx.clone());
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
                                crate::tunnel::host_session(sid, from.clone(), guest, gp, ice2, out2.clone(), rx).await;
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
                    tokio::spawn(session::run(sid, opts, ice.clone(), out_tx.clone(), rx));
                }
            }
            Some("tunnel-relay") => {
                // 这条路上的数据经服务器转发、没有端到端加密，也不带控制端身份（查不了授权名单和权限范围）：
                // 锁定模式下不接受，端口隧道只走点对点（协议第 8.1 节）
                if crate::config::read().auth_mode == "locked" {
                    log::warn!("拒绝隧道中继（{}）：锁定模式下端口隧道只走点对点", m["from"].as_str().unwrap_or("未知"));
                    let _ = out_tx.send(json!({ "type": "tunnel-relay-deny", "rid": m["rid"], "message": "对方开了锁定模式，端口隧道只走点对点" }).to_string());
                } else if m["guest"] == true && crate::access::check(cfg, m["pass"].as_str().unwrap_or_default()).is_err() {
                    log::warn!("拒绝隧道中继（{}）：访问密码不对", m["from"].as_str().unwrap_or("未知"));
                } else if let Some(rid) = m["rid"].as_str() {
                    let from = m["from"].as_str().unwrap_or("未知").to_string();
                    let guest = m["guest"] == true;
                    let (cfg2, server2, rid) = (cfg.clone(), server.clone(), rid.to_string());
                    let task = tokio::spawn(async move {
                        if let crate::consent::Decision::Allow(_) = crate::consent::check(&cfg2, &from, guest).await {
                            crate::tunnel::host_relay(server2, cfg2.id.clone(), cfg2.secret.clone(), rid, from.clone()).await;
                        }
                    });
                    crate::consent::register(task.abort_handle());
                }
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
            Some("net-peers") => crate::mesh::send(cfg, crate::mesh::Cmd::Peers(m["list"].clone())),
            Some("net") => crate::mesh::send(cfg, crate::mesh::Cmd::Net { from: m["from"].as_str().unwrap_or_default().to_string(), data: m["data"].clone() }),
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
