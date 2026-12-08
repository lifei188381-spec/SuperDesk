//! 组网：每台设备一个固定的虚拟 IP，程序直接用 IP 互访（docs/protocol.md 第 9 节）。
//!
//! 这里是和平台无关的部分：虚拟网卡上读到的 IP 包按目的地址找对端，和它之间按需建一条 WebRTC 连接
//! （只有一条不可靠、无序的数据通道，一条消息一个 IP 包），空闲了拆掉。打洞、TURN 中继、设备身份、授权名单
//! 都沿用远控那一套。虚拟网卡本身在 mesh_win.rs（Windows / Wintun）；别的系统还没做。
//!
//! 传输层以后要换（比如直接 UDP），只动 `link_run` 和它用的那条数据通道：上面的“按目的地址找对端、
//! 按需建、空闲拆、谁发起”都不变。
//!
//! 不记包的内容：日志里只有对端设备码、链路状态和包的个数。
use crate::tunnel::{self, Hold};
use anyhow::{anyhow, Result};
use bytes::BytesMut;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use webrtc::data_channel::{DataChannel, DataChannelEvent, RTCDataChannelInit};
use webrtc::peer_connection::{PeerConnection, RTCIceServer, RTCPeerConnectionState};

/// 数据通道的名字
pub const LABEL: &str = "sdnet";
/// 虚拟网卡的 MTU：留出 WebRTC（DTLS + SCTP）和中继的开销后，在 1280 字节的链路上也不用分片
#[cfg_attr(not(windows), allow(dead_code))]
pub const MTU: usize = 1200;
/// 两个方向都这么久没有包：拆链路
const IDLE: Duration = Duration::from_secs(300);
/// 建连接最多等这么久
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// 连不上之后这么久内不再试；被拒绝的更久（对方改了授权也得等这么久才生效，换来的是不反复敲门）
const COOL_FAIL: Duration = Duration::from_secs(20);
const COOL_DENY: Duration = Duration::from_secs(60);
/// 连接中最多攒这么多个包
const QUEUE: usize = 64;

/// 虚拟网卡：往里写一个 IP 包（系统会当成“从网上收到的”）。读的那一头是 `TunHandle::rx`。丢弃时关网卡
pub trait Tun: Send + Sync {
    fn send(&self, pkt: &[u8]);
}
pub struct TunHandle {
    pub dev: Arc<dyn Tun>,
    /// 系统要从这块网卡发出去的 IP 包
    pub rx: mpsc::Receiver<Vec<u8>>,
}

/// 节点依赖的外部东西。正式运行时见 `real_env`；测试里换成内存里的假网卡和固定的密钥
pub struct Env {
    /// 本机设备码
    pub me: String,
    /// 本机设备私钥
    pub sk: String,
    /// 开关开着没有（每两秒问一次）
    pub enabled: Box<dyn Fn() -> bool + Send + Sync>,
    /// 开虚拟网卡：地址、前缀长度
    pub open_tun: Box<dyn Fn(Ipv4Addr, u8) -> Result<TunHandle> + Send + Sync>,
    /// 对端过了签名校验之后：钉公钥、查授权名单。参数：对端设备码、它的公钥、显示名。不放行时返回给对方看的原因
    pub authorize: Box<dyn Fn(&str, &str, &str) -> Result<(), String> + Send + Sync>,
    /// 状态变了：给界面看的快照
    pub publish: Box<dyn Fn(&Value) + Send + Sync>,
}

/// 信令那边发过来的事
pub enum Cmd {
    /// 上线了：往服务器发消息的通道，和服务器给的 `ok.net`（{ip, bits}；老服务器没有）
    Up { out: mpsc::UnboundedSender<String>, net: Value },
    /// 和服务器断开了（已有的链路不受影响，只是建不了新的）
    Down,
    /// STUN / TURN 地址
    Ice(Vec<RTCIceServer>),
    /// `net-peers` 的 list
    Peers(Value),
    /// `net` 消息
    Net { from: String, data: Value },
}

#[derive(Clone, Debug, PartialEq)]
struct Peer {
    id: String,
    ip: Ipv4Addr,
    name: String,
    on: bool,
    /// 服务器给的设备公钥（可能为空：老记录）。只用来多核对一道，信任的根是本机钉住的那把
    pubkey: String,
}

/// 链路任务和主循环共用的计数
#[derive(Default)]
struct Shared {
    /// 最近一次有包（任一方向）的时刻：节点启动以来的毫秒数
    last: AtomicU64,
    /// 0 还不知道，1 直连，2 中继
    path: AtomicU8,
    rx: AtomicU64,
    tx: AtomicU64,
}

struct Link {
    sid: String,
    /// 对方发来的信令（{sdp, auth} / {candidate}）转给链路任务
    sig: mpsc::UnboundedSender<Value>,
    /// 数据通道开了才有
    dc: Option<Arc<dyn DataChannel>>,
    queue: Vec<Vec<u8>>,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Link {
    fn drop(&mut self) {
        // 任务被取消时，它手里的 PcGuard 负责关连接
        self.task.abort();
    }
}

enum Ev {
    Open { peer: String, sid: String, dc: Arc<dyn DataChannel> },
    End { peer: String, sid: String, why: String, denied: bool },
}

/// 链路 sid：n-<发起方设备码>-<应答方设备码>-<随机>
fn new_sid(from: &str, to: &str) -> String {
    format!("n-{from}-{to}-{:016x}", rand::random::<u64>())
}
/// sid 是不是 `from` 发起、`to` 应答的那种
fn sid_ok(sid: &str, from: &str, to: &str) -> bool {
    let mut it = sid.split('-');
    it.next() == Some("n")
        && it.next() == Some(from)
        && it.next() == Some(to)
        && it.next().is_some_and(|r| r.len() == 16 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        && it.next().is_none()
}
/// 谁发 offer：设备码小的一方
fn offerer(me: &str, peer: &str) -> bool {
    me < peer
}

/// IPv4 包头里的（源地址，目的地址）。不是 IPv4、长度不对的返回 None
fn addrs(pkt: &[u8]) -> Option<(Ipv4Addr, Ipv4Addr)> {
    if pkt.len() < 20 || pkt.len() > 1500 || pkt[0] >> 4 != 4 {
        return None;
    }
    Some((Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]), Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19])))
}

struct PcGuard(Option<Arc<dyn PeerConnection>>, Vec<tokio::task::JoinHandle<()>>);
impl Drop for PcGuard {
    fn drop(&mut self) {
        for t in self.1.drain(..) {
            t.abort();
        }
        if let Some(pc) = self.0.take() {
            tokio::spawn(async move {
                let _ = pc.close().await;
            });
        }
    }
}

struct LinkCtx {
    env: Arc<Env>,
    peer: Peer,
    my_ip: Ipv4Addr,
    sid: String,
    /// 应答方：对方的 offer
    offer: Option<Value>,
    ice: Vec<RTCIceServer>,
    sig: mpsc::UnboundedReceiver<Value>,
    out: mpsc::UnboundedSender<String>,
    tun: Arc<dyn Tun>,
    ev: mpsc::UnboundedSender<Ev>,
    shared: Arc<Shared>,
    t0: Instant,
}

enum Stop {
    Denied(String),
    Fail(String),
}
impl From<anyhow::Error> for Stop {
    fn from(e: anyhow::Error) -> Self {
        Stop::Fail(format!("{e:#}"))
    }
}
impl From<webrtc::error::Error> for Stop {
    fn from(e: webrtc::error::Error) -> Self {
        Stop::Fail(e.to_string())
    }
}

impl LinkCtx {
    fn say(&self, data: Value) {
        let _ = self.out.send(json!({ "type": "net", "to": self.peer.id, "data": data }).to_string());
    }
    /// 对方的 offer / answer：验签名、对服务器给的公钥、钉公钥并查授权名单
    fn check(&self, d: &Value, kind: &str) -> Result<(), Stop> {
        let pk = crate::identity::net_verify(&self.sid, d, kind).map_err(Stop::Denied)?;
        if !self.peer.pubkey.is_empty() && self.peer.pubkey != pk {
            return Err(Stop::Denied("设备出示的公钥和它在服务器上登记的不一样".into()));
        }
        (self.env.authorize)(&self.peer.id, &pk, &self.peer.name).map_err(Stop::Denied)
    }
    /// 数据通道的读循环：对方发来的 IP 包过滤后写进虚拟网卡
    fn reader(&self, dc: Arc<dyn DataChannel>, announce: bool, gone: mpsc::UnboundedSender<()>) -> tokio::task::JoinHandle<()> {
        let (tun, shared, t0, ev) = (self.tun.clone(), self.shared.clone(), self.t0, self.ev.clone());
        let (peer_ip, my_ip, peer, sid) = (self.peer.ip, self.my_ip, self.peer.id.clone(), self.sid.clone());
        let who = peer.clone();
        let open = move |dc: &Arc<dyn DataChannel>| {
            let _ = ev.send(Ev::Open { peer: who.clone(), sid: sid.clone(), dc: dc.clone() });
        };
        // 应答方拿到通道时它已经开了（对方的开通消息到了才会有这个通道），不一定再有 OnOpen
        let mut opened = announce;
        if opened {
            open(&dc);
        }
        tokio::spawn(async move {
            let mut bad = 0u64;
            while let Some(e) = dc.poll().await {
                match e {
                    DataChannelEvent::OnOpen if !opened => {
                        opened = true;
                        open(&dc);
                    }
                    DataChannelEvent::OnMessage(m) if !m.is_string => {
                        // 只收“对端的虚拟 IP 发给本机虚拟 IP”的包：对端冒充不了别的地址，也不能借本机转发
                        if addrs(&m.data) == Some((peer_ip, my_ip)) {
                            shared.rx.fetch_add(1, Ordering::Relaxed);
                            shared.last.store(t0.elapsed().as_millis() as u64, Ordering::Relaxed);
                            tun.send(&m.data);
                        } else {
                            bad += 1;
                            if bad == 1 || bad % 1000 == 0 {
                                log::warn!("组网：{peer} 发来的包地址不对，已丢弃（累计 {bad} 个）");
                            }
                        }
                    }
                    DataChannelEvent::OnClose => break,
                    _ => {}
                }
            }
            let _ = gone.send(());
        })
    }
}

/// 连通后看一眼选中的那对地址：有一头是中继地址就算中继
async fn detect_path(pc: Arc<dyn PeerConnection>, shared: Arc<Shared>, peer: String) {
    use rtc::statistics::report::RTCStatsReportEntry;
    use rtc::statistics::StatsSelector;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let report = pc.get_stats(Instant::now(), StatsSelector::None).await;
    let mut kinds: HashMap<String, String> = HashMap::new();
    let mut picked = None;
    for e in report.iter() {
        match e {
            RTCStatsReportEntry::LocalCandidate(c) | RTCStatsReportEntry::RemoteCandidate(c) => {
                if let Ok(v) = serde_json::to_value(c) {
                    kinds.insert(c.stats.id.clone(), v["candidateType"].as_str().unwrap_or("").to_string());
                }
            }
            RTCStatsReportEntry::IceCandidatePair(p) if p.nominated => picked = Some((p.local_candidate_id.clone(), p.remote_candidate_id.clone())),
            _ => {}
        }
    }
    let Some((l, r)) = picked else { return };
    let (l, r) = (kinds.get(&l).cloned().unwrap_or_default(), kinds.get(&r).cloned().unwrap_or_default());
    let relay = l == "relay" || r == "relay";
    shared.path.store(if relay { 2 } else { 1 }, Ordering::Relaxed);
    log::info!("组网：和 {peer} 的链路走{}（本端 {l}，对端 {r}）", if relay { "中继" } else { "直连" });
}

async fn link_run(c: &mut LinkCtx) -> Result<(), Stop> {
    let offering = c.offer.is_none();
    // 应答方先验身份和授权，不过就不费事建连接了
    if let Some(o) = &c.offer {
        c.check(o, "offer")?;
    }
    let (cand_tx, mut cand_rx) = mpsc::unbounded_channel::<String>();
    let (state_tx, mut state_rx) = mpsc::unbounded_channel();
    let (dc_tx, mut dc_rx) = mpsc::unbounded_channel();
    let (gone_tx, mut gone_rx) = mpsc::unbounded_channel::<()>();
    // 组网没有“经服务器转发”的退路，打不了洞只能靠 TURN 中继：留着中继地址
    let handler = tunnel::Handler { sid: c.sid.clone(), out: cand_tx, state: state_tx, dc: (!offering).then_some(dc_tx) };
    let pc = tunnel::new_pc_keep_turn(c.ice.clone(), handler).await?;
    let mut guard = PcGuard(Some(pc.clone()), Vec::new());
    let mut hold = Hold::default();
    let mut answered = false;
    if offering {
        // 不可靠、无序：IP 包丢了、乱了由上层协议（TCP 等）自己处理，不在这里重传排队
        let init = RTCDataChannelInit { ordered: false, max_retransmits: Some(0), ..Default::default() };
        let dc = pc.create_data_channel(LABEL, Some(init)).await?;
        guard.1.push(c.reader(dc, false, gone_tx.clone()));
        let offer = pc.create_offer(None).await?;
        pc.set_local_description(offer).await?;
        let local = pc.local_description().await.ok_or_else(|| anyhow!("没有本地 SDP"))?;
        c.say(json!({ "k": "sig", "sid": c.sid, "d": crate::identity::net_data(&c.env.sk, &c.sid, &local) }));
    } else {
        let o = c.offer.take().unwrap();
        tunnel::apply_signal(&pc, &o, &mut hold).await?;
        let answer = pc.create_answer(None).await?;
        pc.set_local_description(answer).await?;
        let local = pc.local_description().await.ok_or_else(|| anyhow!("没有本地 SDP"))?;
        c.say(json!({ "k": "sig", "sid": c.sid, "d": crate::identity::net_data(&c.env.sk, &c.sid, &local) }));
        answered = true;
    }
    let deadline = tokio::time::sleep(CONNECT_TIMEOUT);
    tokio::pin!(deadline);
    let mut have_dc = offering;
    let mut connected = false;
    loop {
        tokio::select! {
            d = c.sig.recv() => {
                let Some(d) = d else { return Ok(()) };
                if d["sdp"].is_object() {
                    // 发起方只认一次 answer，而且先过身份和授权再交给底层；应答方不该再收到连接描述
                    if !offering || answered {
                        continue;
                    }
                    c.check(&d, "answer")?;
                    answered = true;
                }
                tunnel::apply_signal(&pc, &d, &mut hold).await?;
            }
            s = cand_rx.recv() => {
                // tunnel::Handler 发出来的是整条 signal 消息，这里只要里面的 data（{candidate}）
                if let Some(v) = s.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
                    c.say(json!({ "k": "sig", "sid": c.sid, "d": v["data"] }));
                }
            }
            s = state_rx.recv() => match s {
                Some(RTCPeerConnectionState::Connecting) => hold.release(&pc),
                Some(RTCPeerConnectionState::Connected) if !connected => {
                    connected = true;
                    guard.1.push(tokio::spawn(detect_path(pc.clone(), c.shared.clone(), c.peer.id.clone())));
                }
                Some(RTCPeerConnectionState::Failed) | Some(RTCPeerConnectionState::Closed) | None => {
                    return Err(Stop::Fail(if connected { "连接断开".into() } else { "打洞和中继都没连上".into() }));
                }
                _ => {}
            },
            dc = dc_rx.recv(), if !have_dc => {
                let Some(dc) = dc else { continue };
                if dc.label().await.unwrap_or_default() != LABEL {
                    continue;
                }
                have_dc = true;
                guard.1.push(c.reader(dc, true, gone_tx.clone()));
            }
            _ = gone_rx.recv() => return Err(Stop::Fail("数据通道关闭".into())),
            _ = &mut deadline, if !connected => return Err(Stop::Fail(format!("{} 秒没连上", CONNECT_TIMEOUT.as_secs()))),
        }
    }
}

async fn link_task(mut c: LinkCtx) {
    let (why, denied) = match link_run(&mut c).await {
        Ok(()) => return,
        Err(Stop::Denied(w)) => {
            // 告诉对方为什么，它那边好显示、好按“被拒绝”退避
            c.say(json!({ "k": "deny", "sid": c.sid, "why": w }));
            (w, true)
        }
        Err(Stop::Fail(w)) => (w, false),
    };
    let _ = c.ev.send(Ev::End { peer: c.peer.id.clone(), sid: c.sid.clone(), why, denied });
}

/// 等一个可能没有的接收端：没有就一直等下去（给 select 用）
async fn recv_opt(rx: &mut Option<mpsc::Receiver<Vec<u8>>>) -> Option<Vec<u8>> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

struct Node {
    env: Arc<Env>,
    t0: Instant,
    out: Option<mpsc::UnboundedSender<String>>,
    ice: Vec<RTCIceServer>,
    /// 服务器分的地址
    my: Option<(Ipv4Addr, u8)>,
    /// 连上过服务器、但它没给地址（老服务器）
    no_server: bool,
    want_on: bool,
    tun: Option<Arc<dyn Tun>>,
    tun_rx: Option<mpsc::Receiver<Vec<u8>>>,
    tun_err: String,
    tun_retry: Option<Instant>,
    peers: HashMap<String, Peer>,
    by_ip: HashMap<Ipv4Addr, String>,
    links: HashMap<String, Link>,
    /// 退避：到什么时候、为什么
    cool: HashMap<String, (Instant, String, bool)>,
    /// 上次给它发 want 的时刻
    wanted: HashMap<String, Instant>,
    ev_tx: mpsc::UnboundedSender<Ev>,
    last_pub: String,
    /// 上次告诉服务器的开关状态
    told: Option<bool>,
    dropped: u64,
}

impl Node {
    fn say(&self, v: Value) {
        if let Some(o) = &self.out {
            let _ = o.send(v.to_string());
        }
    }
    fn on(&self) -> bool {
        self.tun.is_some()
    }

    fn close_tun(&mut self, why: &str) {
        if self.tun.is_none() {
            return;
        }
        for (peer, l) in self.links.drain() {
            if let Some(o) = &self.out {
                let _ = o.send(json!({ "type": "net", "to": peer, "data": { "k": "bye", "sid": l.sid } }).to_string());
            }
        }
        self.tun = None;
        self.tun_rx = None;
        self.cool.clear();
        log::info!("组网：虚拟网卡已关（{why}）");
    }

    /// 开关、地址和网卡对齐：该开就开，该关就关
    fn sync(&mut self) {
        let should = self.want_on && self.my.is_some();
        if !should {
            self.close_tun(if self.want_on { "服务器没给地址" } else { "开关关了" });
            self.tun_err.clear();
            self.tun_retry = None;
        } else if self.tun.is_none() && self.tun_retry.is_none_or(|t| Instant::now() >= t) {
            let (ip, bits) = self.my.unwrap();
            match (self.env.open_tun)(ip, bits) {
                Ok(h) => {
                    log::info!("组网：虚拟网卡已开，本机地址 {ip}/{bits}");
                    self.tun = Some(h.dev);
                    self.tun_rx = Some(h.rx);
                    self.tun_err.clear();
                    self.tun_retry = None;
                }
                Err(e) => {
                    let e = format!("{e:#}");
                    if e != self.tun_err {
                        log::warn!("组网：开虚拟网卡失败：{e}");
                    }
                    self.tun_err = e;
                    self.tun_retry = Some(Instant::now() + Duration::from_secs(30));
                }
            }
        }
        // 服务器那边的“开着组网”跟着网卡走：网卡没开成也算没开，别人就不会来连
        if self.out.is_some() && self.told != Some(self.on()) {
            self.told = Some(self.on());
            self.say(json!({ "type": "net-on", "on": self.on() }));
        }
    }

    fn start_link(&mut self, peer: &Peer, sid: String, offer: Option<Value>) {
        let (Some(out), Some(tun), Some((my_ip, _))) = (self.out.clone(), self.tun.clone(), self.my) else { return };
        let (sig_tx, sig_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared::default());
        shared.last.store(self.t0.elapsed().as_millis() as u64, Ordering::Relaxed);
        log::info!("组网：和 {}（{}）建链路，{}", peer.id, peer.ip, if offer.is_none() { "本机发起" } else { "对方发起" });
        let ctx = LinkCtx {
            env: self.env.clone(),
            peer: peer.clone(),
            my_ip,
            sid: sid.clone(),
            offer,
            ice: self.ice.clone(),
            sig: sig_rx,
            out,
            tun,
            ev: self.ev_tx.clone(),
            shared: shared.clone(),
            t0: self.t0,
        };
        let task = tokio::spawn(link_task(ctx));
        self.links.insert(peer.id.clone(), Link { sid, sig: sig_tx, dc: None, queue: Vec::new(), shared, task });
    }

    fn cooling(&mut self, peer: &str) -> bool {
        match self.cool.get(peer) {
            Some((until, _, _)) if Instant::now() < *until => true,
            Some(_) => {
                self.cool.remove(peer);
                false
            }
            None => false,
        }
    }

    /// 虚拟网卡上要发出去的一个包
    async fn outbound(&mut self, pkt: Vec<u8>) {
        let Some((my_ip, _)) = self.my else { return };
        // 只发“本机虚拟 IP → 某个对端的虚拟 IP”的 IPv4 包；广播、组播、别的网段的一概不走
        let Some(peer) = addrs(&pkt).filter(|a| a.0 == my_ip).and_then(|a| self.by_ip.get(&a.1)).cloned() else {
            self.dropped += 1;
            return;
        };
        if let Some(l) = self.links.get_mut(&peer) {
            l.shared.last.store(self.t0.elapsed().as_millis() as u64, Ordering::Relaxed);
            match &l.dc {
                Some(dc) => {
                    // 发送缓冲满了直接丢：这是 IP 层，丢包由上层协议处理，不能在这里排队憋着
                    if dc.try_send(BytesMut::from(&pkt[..])).await.is_ok() {
                        l.shared.tx.fetch_add(1, Ordering::Relaxed);
                    }
                }
                None if l.queue.len() < QUEUE => l.queue.push(pkt),
                None => {}
            }
            return;
        }
        let Some(p) = self.peers.get(&peer).filter(|p| p.on).cloned() else { return };
        if self.out.is_none() || self.cooling(&peer) {
            return;
        }
        if offerer(&self.env.me, &peer) {
            let sid = new_sid(&self.env.me, &peer);
            self.start_link(&p, sid, None);
            if let Some(l) = self.links.get_mut(&peer) {
                l.queue.push(pkt);
            }
        } else if self.wanted.get(&peer).is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            // 不归本机发起：催对方来连。这几个包就不攒了，上层会重发
            self.wanted.insert(peer.clone(), Instant::now());
            self.say(json!({ "type": "net", "to": peer, "data": { "k": "want" } }));
        }
    }

    fn end_link(&mut self, peer: &str, why: &str, denied: bool) {
        self.links.remove(peer);
        let d = if denied { COOL_DENY } else { COOL_FAIL };
        self.cool.insert(peer.to_string(), (Instant::now() + d, why.to_string(), denied));
        if denied {
            log::warn!("组网：和 {peer} 的链路被拒绝：{why}");
        } else {
            log::info!("组网：和 {peer} 的链路结束：{why}");
        }
    }

    fn on_net(&mut self, from: String, data: Value) {
        if !self.on() {
            return;
        }
        let sid = data["sid"].as_str().unwrap_or_default();
        let same = self.links.get(&from).is_some_and(|l| l.sid == sid);
        match data["k"].as_str().unwrap_or_default() {
            // 服务器回的：对方不在线 / 没开组网（这条的 from 是我们想找的那台）
            "err" => {
                let why = data["why"].as_str().unwrap_or("对方不可达").chars().take(100).collect::<String>();
                if self.links.get(&from).is_some_and(|l| l.dc.is_none()) || !self.links.contains_key(&from) {
                    self.end_link(&from, &why, false);
                }
            }
            "want" => {
                let Some(p) = self.peers.get(&from).cloned() else { return };
                if offerer(&self.env.me, &from) && !self.links.contains_key(&from) && !self.cooling(&from) {
                    let sid = new_sid(&self.env.me, &from);
                    self.start_link(&p, sid, None);
                }
            }
            "sig" if same => {
                if let Some(l) = self.links.get(&from) {
                    let _ = l.sig.send(data["d"].clone());
                }
            }
            "sig" => {
                // 新 sid 只认 offer，而且得是该它发起、sid 里写的就是它和本机
                let Some(p) = self.peers.get(&from).cloned() else { return };
                if data["d"]["sdp"]["type"] != "offer" || !sid_ok(sid, &from, &self.env.me) || offerer(&self.env.me, &from) {
                    return;
                }
                // 对方重新发起：旧链路作废（它那边已经没了）。被拒绝过的在退避期内不再理
                if self.cool.get(&from).is_some_and(|c| c.2 && Instant::now() < c.0) {
                    let why = self.cool[&from].1.clone();
                    self.say(json!({ "type": "net", "to": from, "data": { "k": "deny", "sid": sid, "why": why } }));
                    return;
                }
                self.links.remove(&from);
                self.cool.remove(&from);
                self.start_link(&p, sid.to_string(), Some(data["d"].clone()));
            }
            "deny" if same => {
                let why = data["why"].as_str().unwrap_or("对方拒绝了").chars().take(300).collect::<String>();
                self.end_link(&from, &format!("对方拒绝：{why}"), true);
            }
            "bye" if same => {
                self.links.remove(&from);
                log::info!("组网：{from} 拆了链路");
            }
            _ => {}
        }
    }

    fn set_peers(&mut self, list: &Value) {
        let mut peers = HashMap::new();
        for p in list.as_array().into_iter().flatten() {
            let (Some(id), Some(ip)) = (p["id"].as_str(), p["ip"].as_str().and_then(|s| s.parse::<Ipv4Addr>().ok())) else { continue };
            if id == self.env.me {
                continue;
            }
            peers.insert(
                id.to_string(),
                Peer {
                    id: id.to_string(),
                    ip,
                    name: p["name"].as_str().unwrap_or_default().chars().take(40).collect(),
                    on: p["on"] == true,
                    pubkey: p["pub"].as_str().unwrap_or_default().to_string(),
                },
            );
        }
        // 不在名单里了（改了归属、被删了）、或者地址变了的：链路拆掉
        self.links.retain(|id, _| peers.get(id).is_some_and(|p| self.peers.get(id).is_some_and(|o| o.ip == p.ip)));
        self.by_ip = peers.values().map(|p| (p.ip, p.id.clone())).collect();
        self.peers = peers;
    }

    async fn on_ev(&mut self, ev: Ev) {
        match ev {
            Ev::Open { peer, sid, dc } => {
                let Some(l) = self.links.get_mut(&peer).filter(|l| l.sid == sid) else { return };
                log::info!("组网：和 {peer} 的链路通了");
                for pkt in l.queue.drain(..) {
                    if dc.try_send(BytesMut::from(&pkt[..])).await.is_ok() {
                        l.shared.tx.fetch_add(1, Ordering::Relaxed);
                    }
                }
                l.dc = Some(dc);
            }
            Ev::End { peer, sid, why, denied } => {
                if self.links.get(&peer).is_some_and(|l| l.sid == sid) {
                    self.end_link(&peer, &why, denied);
                }
            }
        }
    }

    fn tick(&mut self) {
        // 空闲的链路拆掉，告诉对方一声
        let now = self.t0.elapsed().as_millis() as u64;
        let idle: Vec<String> =
            self.links.iter().filter(|(_, l)| now.saturating_sub(l.shared.last.load(Ordering::Relaxed)) > IDLE.as_millis() as u64).map(|(k, _)| k.clone()).collect();
        for peer in idle {
            if let Some(l) = self.links.remove(&peer) {
                log::info!("组网：和 {peer} 的链路空闲 {} 分钟，拆掉（收 {} 发 {} 个包）", IDLE.as_secs() / 60, l.shared.rx.load(Ordering::Relaxed), l.shared.tx.load(Ordering::Relaxed));
                self.say(json!({ "type": "net", "to": peer, "data": { "k": "bye", "sid": l.sid } }));
            }
        }
        self.cool.retain(|_, c| Instant::now() < c.0);
        self.wanted.retain(|_, t| t.elapsed() < Duration::from_secs(60));
        self.publish();
    }

    fn snapshot(&self) -> Value {
        let mut peers: Vec<Value> = self
            .peers
            .values()
            .map(|p| {
                let (state, why) = match (self.links.get(&p.id), self.cool.get(&p.id)) {
                    (Some(l), _) if l.dc.is_some() => ("up", String::new()),
                    (Some(_), _) => ("connecting", String::new()),
                    (None, Some(c)) => (if c.2 { "denied" } else { "failed" }, c.1.clone()),
                    (None, None) => ("idle", String::new()),
                };
                let l = self.links.get(&p.id);
                json!({
                    "id": p.id, "name": p.name, "ip": p.ip.to_string(), "on": p.on, "state": state, "why": why,
                    "path": l.map(|l| match l.shared.path.load(Ordering::Relaxed) { 1 => "direct", 2 => "relay", _ => "" }).unwrap_or(""),
                    "rx": l.map(|l| l.shared.rx.load(Ordering::Relaxed)).unwrap_or(0),
                    "tx": l.map(|l| l.shared.tx.load(Ordering::Relaxed)).unwrap_or(0),
                })
            })
            .collect();
        peers.sort_by(|a, b| a["ip"].as_str().unwrap_or("").len().cmp(&b["ip"].as_str().unwrap_or("").len()).then(a["ip"].as_str().cmp(&b["ip"].as_str())));
        let err = if !self.want_on {
            String::new()
        } else if !self.tun_err.is_empty() {
            self.tun_err.clone()
        } else if self.my.is_none() && self.no_server {
            "服务器版本太旧，还不支持组网".to_string()
        } else {
            String::new()
        };
        json!({
            "want": self.want_on, "on": self.on(), "online": self.out.is_some(),
            "ip": self.my.map(|m| m.0.to_string()).unwrap_or_default(), "bits": self.my.map(|m| m.1).unwrap_or(0),
            "err": err, "peers": peers,
        })
    }

    /// 变了才写；`force` = 没变也写一次（每 5 秒，刷新里面的时间戳，界面靠它知道被控端还活着）
    fn publish_if(&mut self, force: bool) {
        let mut v = self.snapshot();
        let s = v.to_string();
        if force || s != self.last_pub {
            self.last_pub = s;
            v["t"] = json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
            (self.env.publish)(&v);
        }
    }
    fn publish(&mut self) {
        self.publish_if(false);
    }
}

/// 节点主循环：一直跑到命令通道关掉
pub async fn run(env: Env, mut cmds: mpsc::UnboundedReceiver<Cmd>) {
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let mut n = Node {
        env: Arc::new(env),
        t0: Instant::now(),
        out: None,
        ice: Vec::new(),
        my: None,
        no_server: false,
        want_on: false,
        tun: None,
        tun_rx: None,
        tun_err: String::new(),
        tun_retry: None,
        peers: HashMap::new(),
        by_ip: HashMap::new(),
        links: HashMap::new(),
        cool: HashMap::new(),
        wanted: HashMap::new(),
        ev_tx,
        last_pub: String::new(),
        told: None,
        dropped: 0,
    };
    n.want_on = (n.env.enabled)();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut ticks = 0u32;
    loop {
        tokio::select! {
            c = cmds.recv() => match c {
                None => break,
                Some(Cmd::Up { out, net }) => {
                    n.out = Some(out);
                    n.told = None;
                    let my = net["ip"].as_str().and_then(|s| s.parse::<Ipv4Addr>().ok()).zip(net["bits"].as_u64().filter(|b| (8..=30).contains(b)).map(|b| b as u8));
                    n.no_server = my.is_none();
                    if my.is_some() && my != n.my {
                        // 地址变了（正常不会）：网卡按新地址重开
                        n.close_tun("地址变了");
                        n.my = my;
                    }
                    n.sync();
                    n.publish();
                }
                Some(Cmd::Down) => {
                    n.out = None;
                    n.publish();
                }
                Some(Cmd::Ice(ice)) => n.ice = ice,
                Some(Cmd::Peers(list)) => {
                    n.set_peers(&list);
                    n.publish();
                }
                Some(Cmd::Net { from, data }) => n.on_net(from, data),
            },
            p = recv_opt(&mut n.tun_rx) => match p {
                Some(pkt) => n.outbound(pkt).await,
                None => {
                    // 网卡的读线程没了（网卡被别人删了等）：关掉，过一会儿重开
                    n.close_tun("网卡读不出来了");
                    n.tun_retry = Some(Instant::now() + Duration::from_secs(5));
                }
            },
            e = ev_rx.recv() => {
                if let Some(e) = e {
                    n.on_ev(e).await;
                    n.publish();
                }
            }
            _ = tick.tick() => {
                ticks += 1;
                if ticks % 2 == 0 {
                    let w = (n.env.enabled)();
                    if w != n.want_on {
                        log::info!("组网：开关{}", if w { "打开" } else { "关闭" });
                        n.want_on = w;
                    }
                }
                n.sync();
                n.tick();
                if ticks % 5 == 0 {
                    n.publish_if(true);
                }
            }
        }
    }
    n.close_tun("退出");
}

// ---------- 正式运行：全局的一个节点，信令循环往里送消息 ----------

static CTL: std::sync::OnceLock<mpsc::UnboundedSender<Cmd>> = std::sync::OnceLock::new();

/// 这台电脑能不能组网（有没有虚拟网卡的实现）
pub fn supported() -> bool {
    #[cfg(windows)]
    {
        crate::mesh_win::available()
    }
    #[cfg(target_os = "linux")]
    {
        crate::mesh_linux::available()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

fn state_path() -> std::path::PathBuf {
    crate::config::path().with_file_name("mesh.json")
}

/// 界面读：组网状态（被控端每次变化时写的快照）。被控端没在跑、或者这个系统不支持时给个空壳
pub fn state() -> Value {
    let p = crate::config::effective_path().with_file_name("mesh.json");
    let mut v: Value = std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({ "peers": [] }));
    // 快照太旧 = 被控端没在跑（或者刚重启还没写）：不拿过时的链路状态给人看
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if now.saturating_sub(v["t"].as_u64().unwrap_or(0)) > 20 {
        v = json!({ "peers": [], "ip": v["ip"], "stale": true });
    }
    v["supported"] = json!(supported());
    v["want"] = json!(crate::config::read().net);
    v
}

fn real_env(cfg: &crate::config::Config) -> Env {
    Env {
        me: cfg.id.clone(),
        sk: cfg.sk.clone(),
        enabled: Box::new(|| crate::config::read().net),
        open_tun: Box::new(|_ip, _bits| {
            #[cfg(windows)]
            {
                crate::mesh_win::open(_ip, _bits)
            }
            #[cfg(target_os = "linux")]
            {
                crate::mesh_linux::open(_ip, _bits)
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                Err(anyhow!("这个系统的组网还没做"))
            }
        }),
        authorize: Box::new(|device, pk, name| {
            // 对方的公钥和以前钉住的一致（第一次见就钉住）。授权名单已经去掉：能不能互通由服务器按账号定
            // （net-peers 只给同账号、都开着组网的设备）。组网按账号划分是定下来的设计（协议 9.4），设备之间不另做认证
            let _ = name;
            crate::identity::pin_device(device, pk)?;
            if !crate::authz::valid_pub(pk) {
                return Err("对方出示的公钥格式不对".into());
            }
            Ok(())
        }),
        publish: Box::new(|v| {
            let _ = std::fs::write(state_path(), v.to_string());
        }),
    }
}

/// 信令循环用：往节点送消息。第一次调用时启动节点（要在 tokio 运行时里）。不支持组网的电脑上什么也不做
pub fn send(cfg: &crate::config::Config, c: Cmd) {
    if !supported() {
        return;
    }
    let tx = CTL.get_or_init(|| {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(run(real_env(cfg), rx));
        tx
    });
    let _ = tx.send(c);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sid_and_roles() {
        let s = new_sid("100000001", "100000002");
        assert!(sid_ok(&s, "100000001", "100000002"));
        assert!(!sid_ok(&s, "100000002", "100000001"));
        assert!(!sid_ok("n-100000001-100000002-xyz", "100000001", "100000002"));
        assert!(!sid_ok(&format!("{s}-1"), "100000001", "100000002"));
        assert!(offerer("100000001", "100000002") && !offerer("100000002", "100000001"));
    }

    #[test]
    fn packet_addrs() {
        let mut p = vec![0u8; 28];
        p[0] = 0x45;
        p[12..16].copy_from_slice(&[10, 126, 0, 2]);
        p[16..20].copy_from_slice(&[10, 126, 0, 3]);
        assert_eq!(addrs(&p), Some((Ipv4Addr::new(10, 126, 0, 2), Ipv4Addr::new(10, 126, 0, 3))));
        p[0] = 0x60; // IPv6
        assert_eq!(addrs(&p), None);
        assert_eq!(addrs(&[0x45; 10]), None);
        assert_eq!(addrs(&vec![0x45; 1600]), None);
    }

    struct FakeTun(mpsc::UnboundedSender<Vec<u8>>);
    impl Tun for FakeTun {
        fn send(&self, pkt: &[u8]) {
            let _ = self.0.send(pkt.to_vec());
        }
    }
    struct Side {
        cmd: mpsc::UnboundedSender<Cmd>,
        /// 往假网卡里“发包”（相当于本机程序发出去的）
        tun_in: mpsc::Sender<Vec<u8>>,
        /// 假网卡收到的（对端发来、写进网卡的）
        tun_out: mpsc::UnboundedReceiver<Vec<u8>>,
        state: Arc<std::sync::Mutex<Value>>,
    }
    /// 起一个节点：假网卡、固定密钥、`allow` 决定放不放行对端。它发往服务器的消息从 `wire` 出来（带上自己的设备码）
    fn side(id: &str, allow: bool, wire: mpsc::UnboundedSender<(String, Value)>) -> Side {
        let (cmd, cmd_rx) = mpsc::unbounded_channel();
        let (tun_in, rx) = mpsc::channel(256);
        let (out_tx, tun_out) = mpsc::unbounded_channel();
        let slot = Arc::new(std::sync::Mutex::new(Some(TunHandle { dev: Arc::new(FakeTun(out_tx)), rx })));
        let state = Arc::new(std::sync::Mutex::new(Value::Null));
        let st = state.clone();
        let env = Env {
            me: id.to_string(),
            sk: crate::identity::new_key(),
            enabled: Box::new(|| true),
            open_tun: Box::new(move |_, _| slot.lock().unwrap().take().ok_or_else(|| anyhow!("只能开一次"))),
            authorize: Box::new(move |_, _, _| if allow { Ok(()) } else { Err("不在授权名单里".to_string()) }),
            publish: Box::new(move |v| *st.lock().unwrap() = v.clone()),
        };
        tokio::spawn(run(env, cmd_rx));
        let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
        let me = id.to_string();
        tokio::spawn(async move {
            while let Some(s) = out_rx.recv().await {
                let _ = wire.send((me.clone(), serde_json::from_str(&s).unwrap()));
            }
        });
        let n: u8 = id[8..].parse().unwrap();
        let _ = cmd.send(Cmd::Up { out, net: json!({ "ip": format!("10.126.0.{n}"), "bits": 16 }) });
        Side { cmd, tun_in, tun_out, state }
    }
    fn pkt(from: u8, to: u8, n: u8) -> Vec<u8> {
        let mut p = vec![n; 60];
        p[0] = 0x45;
        p[12..16].copy_from_slice(&[10, 126, 0, from]);
        p[16..20].copy_from_slice(&[10, 126, 0, to]);
        p
    }
    /// 扮演服务器：把 net 消息在两个节点之间转交
    fn relay(mut wire: mpsc::UnboundedReceiver<(String, Value)>, sides: HashMap<String, mpsc::UnboundedSender<Cmd>>) {
        tokio::spawn(async move {
            while let Some((from, m)) = wire.recv().await {
                if m["type"] == "net" {
                    if let Some(t) = m["to"].as_str().and_then(|t| sides.get(t)) {
                        let _ = t.send(Cmd::Net { from, data: m["data"].clone() });
                    }
                }
            }
        });
    }
    fn peers_for(other: &str) -> Value {
        let n: u8 = other[8..].parse().unwrap();
        json!([{ "id": other, "ip": format!("10.126.0.{n}"), "name": "对端", "on": true, "pub": "" }])
    }
    async fn recv_pkt(rx: &mut mpsc::UnboundedReceiver<Vec<u8>>, secs: u64) -> Option<Vec<u8>> {
        tokio::time::timeout(Duration::from_secs(secs), rx.recv()).await.ok().flatten()
    }

    /// 两个节点在本机真的建一条 WebRTC 链路，IP 包两个方向都能过；地址不对的包过不去。
    /// 设备码大的一方先发包（它不负责发起，要靠 want 催对方）
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_nodes_exchange_packets() {
        let (a_id, b_id) = ("100000002", "100000003");
        let (wire_tx, wire_rx) = mpsc::unbounded_channel();
        let mut a = side(a_id, true, wire_tx.clone());
        let mut b = side(b_id, true, wire_tx);
        relay(wire_rx, HashMap::from([(a_id.to_string(), a.cmd.clone()), (b_id.to_string(), b.cmd.clone())]));
        let _ = a.cmd.send(Cmd::Peers(peers_for(b_id)));
        let _ = b.cmd.send(Cmd::Peers(peers_for(a_id)));
        tokio::time::sleep(Duration::from_millis(1200)).await; // 等网卡开起来（每秒对齐一次）

        // B → A：链路还没有，头几个包会丢，隔一会儿重发直到对面收到
        let mut got = None;
        for i in 0..40u8 {
            b.tun_in.send(pkt(3, 2, i)).await.unwrap();
            if let Some(p) = recv_pkt(&mut a.tun_out, 1).await {
                got = Some(p);
                break;
            }
        }
        let got = got.expect("B 发的包 A 没收到");
        assert_eq!(addrs(&got), Some((Ipv4Addr::new(10, 126, 0, 3), Ipv4Addr::new(10, 126, 0, 2))));
        // A → B 走同一条链路
        a.tun_in.send(pkt(2, 3, 200)).await.unwrap();
        let back = loop {
            let p = recv_pkt(&mut b.tun_out, 5).await.expect("A 发的包 B 没收到");
            if p[20] == 200 {
                break p;
            }
        };
        assert_eq!(back.len(), 60);
        // 源地址不是本机的包不发；目的地址不是对端的也不发
        a.tun_in.send(pkt(9, 3, 201)).await.unwrap();
        a.tun_in.send(pkt(2, 9, 202)).await.unwrap();
        a.tun_in.send(pkt(2, 3, 203)).await.unwrap();
        loop {
            let p = recv_pkt(&mut b.tun_out, 5).await.expect("后面的包没收到");
            assert!(p[20] != 201 && p[20] != 202);
            if p[20] == 203 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let s = a.state.lock().unwrap().clone();
        assert_eq!(s["on"], true);
        assert_eq!(s["peers"][0]["state"], "up");
        assert_eq!(b.state.lock().unwrap()["peers"][0]["state"], "up");
    }

    /// 应答方的授权名单里没有对方：链路建不起来，两边都记成“被拒绝”，包过不去
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn denied_when_not_authorized() {
        let (a_id, b_id) = ("100000004", "100000005");
        let (wire_tx, wire_rx) = mpsc::unbounded_channel();
        let a = side(a_id, true, wire_tx.clone());
        let mut b = side(b_id, false, wire_tx);
        relay(wire_rx, HashMap::from([(a_id.to_string(), a.cmd.clone()), (b_id.to_string(), b.cmd.clone())]));
        let _ = a.cmd.send(Cmd::Peers(peers_for(b_id)));
        let _ = b.cmd.send(Cmd::Peers(peers_for(a_id)));
        tokio::time::sleep(Duration::from_millis(1200)).await;
        for i in 0..3u8 {
            a.tun_in.send(pkt(4, 5, i)).await.unwrap();
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        assert!(recv_pkt(&mut b.tun_out, 2).await.is_none());
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let (sa, sb) = (a.state.lock().unwrap().clone(), b.state.lock().unwrap().clone());
        assert_eq!(sa["peers"][0]["state"], "denied", "{sa}");
        assert!(sa["peers"][0]["why"].as_str().unwrap().contains("不在授权名单里"), "{sa}");
        assert_eq!(sb["peers"][0]["state"], "denied", "{sb}");
    }
}
