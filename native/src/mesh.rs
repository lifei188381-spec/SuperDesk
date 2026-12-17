//! 组网：每台设备一个固定的虚拟 IP，程序直接用 IP 互访（docs/protocol.md 第 9 节）。
//!
//! 这里是和平台无关的部分：虚拟网卡上读到的 IP 包按目的地址找对端，和它之间按需建一条 WebRTC 连接
//! （只有一条不可靠、无序的数据通道，一条消息一个 IP 包），空闲了拆掉。打洞、TURN 中继、设备身份、授权名单
//! 都沿用远控那一套。虚拟网卡本身在 mesh_win.rs（Windows / Wintun）、mesh_linux.rs（内核 TUN）、mesh_mac.rs（utun + root 小组件）。
//!
//! 传输层以后要换（比如直接 UDP），只动 `link_run` 和它用的那条数据通道：上面的“按目的地址找对端、
//! 按需建、空闲拆、谁发起”都不变。
//!
//! 开放网段（子网路由，协议 9.6）：一台设备可以把它所在的内网网段开放出来。开放方在 `net-on` 里报给服务器，
//! 服务器在 `net-peers` 里转给别的成员；接收方自己再核对一遍，把选中的网段的路由指到虚拟网卡上，发往这些网段的
//! 包走到开放方那条链路。开放方收到后交给系统转发（Linux）或程序里的用户态 NAT（mesh_nat.rs，Windows、macOS）。
//!
//! 不记包的内容：日志里只有对端设备码、链路状态和包的个数。
use crate::tunnel::{self, Hold};
use anyhow::{anyhow, Result};
use bytes::BytesMut;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, RwLock};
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
/// 一台设备最多开放这么多个网段
pub const MAX_SUBNETS: usize = 8;

/// 一个 IPv4 网段
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Net {
    pub ip: Ipv4Addr,
    pub bits: u8,
}
impl Net {
    fn mask(bits: u8) -> u32 {
        if bits == 0 {
            0
        } else {
            u32::MAX << (32 - bits.min(32) as u32)
        }
    }
    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & Self::mask(self.bits) == u32::from(self.ip)
    }
    pub fn overlaps(&self, o: &Net) -> bool {
        let m = Self::mask(self.bits.min(o.bits));
        u32::from(self.ip) & m == u32::from(o.ip) & m
    }
    /// 网卡地址 + 前缀 → 所在网段
    pub fn of(ip: Ipv4Addr, bits: u8) -> Net {
        Net { ip: Ipv4Addr::from(u32::from(ip) & Self::mask(bits)), bits }
    }
}
impl std::fmt::Display for Net {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.ip, self.bits)
    }
}

/// 可以开放的网段只在这几个私有网段里：不能借组网劫持公网流量，也就排除了 0.0.0.0/0
const PRIVATE: [(Ipv4Addr, u8); 4] =
    [(Ipv4Addr::new(10, 0, 0, 0), 8), (Ipv4Addr::new(172, 16, 0, 0), 12), (Ipv4Addr::new(192, 168, 0, 0), 16), (Ipv4Addr::new(100, 64, 0, 0), 10)];

/// 核对一个开放网段（协议 9.6）：`a.b.c.d/n`，n 在 8～32，主机位为 0，在私有网段里，不和组网自己的网段重叠。
/// `loose`：主机位不为 0 时归一（本机设置里手写的 192.168.3.1/24 当 192.168.3.0/24）；收别人的一律从严
pub fn check_subnet(s: &str, mesh: Option<Net>, loose: bool) -> Result<Net, String> {
    let s = s.trim();
    let (a, b) = s.split_once('/').ok_or_else(|| format!("{s}：要写成 网段/前缀长度，例如 192.168.3.0/24"))?;
    let ip: Ipv4Addr = a.trim().parse().map_err(|_| format!("{s}：地址不对"))?;
    let bits: u8 = b.trim().parse().ok().filter(|b| (8..=32).contains(b)).ok_or_else(|| format!("{s}：前缀长度要在 8～32 之间"))?;
    let n = Net::of(ip, bits);
    if n.ip != ip && !loose {
        return Err(format!("{s}：主机位不为 0"));
    }
    if !PRIVATE.iter().any(|&(p, pb)| bits >= pb && Net { ip: p, bits: pb }.contains(n.ip)) {
        return Err(format!("{n}：只能开放私有网段（10.0.0.0/8、172.16.0.0/12、192.168.0.0/16、100.64.0.0/10 里的）"));
    }
    if let Some(m) = mesh.filter(|m| m.overlaps(&n)) {
        return Err(format!("{n}：和组网自己的网段 {m} 重叠"));
    }
    Ok(n)
}
/// 逗号 / 分号 / 空白分隔的一串网段，逐个核对（loose），去重，最多 MAX_SUBNETS 个。有一个不对就整串不对
pub fn parse_subnets(s: &str, mesh: Option<Net>) -> Result<Vec<Net>, String> {
    let mut out: Vec<Net> = Vec::new();
    for x in s.split(|c: char| c == ',' || c == ';' || c == '，' || c == '；' || c.is_whitespace()).filter(|x| !x.is_empty()) {
        let n = check_subnet(x, mesh, true)?;
        if let Some(o) = out.iter().find(|o| o.overlaps(&n)) {
            return Err(format!("{n} 和 {o} 重叠"));
        }
        out.push(n);
    }
    if out.len() > MAX_SUBNETS {
        return Err(format!("最多开放 {MAX_SUBNETS} 个网段"));
    }
    Ok(out)
}
/// 写进配置的形式：逗号分隔
pub fn join_subnets(v: &[Net]) -> String {
    v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",")
}

/// 本机的组网设置（每两秒读一次）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Want {
    pub on: bool,
    /// 本机开放的网段（配置里的原文，节点自己核对）
    pub offer: String,
    /// 本机接受的别人开放的网段（配置里的原文，`网段@设备码` 逗号分隔）。默认空 = 一个都不用
    pub accept: String,
}

/// 接受列表里的一条：`192.168.3.0/24@123456789`
pub fn parse_accept(s: &str) -> Vec<(Net, String)> {
    let mut v: Vec<(Net, String)> = Vec::new();
    for x in s.split([',', ';', ' ']).filter(|x| !x.is_empty()) {
        let Some((n, id)) = x.split_once('@') else { continue };
        let id = id.trim();
        if id.is_empty() || id.len() > 20 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            continue;
        }
        if let Ok(n) = check_subnet(n, None, false) {
            if !v.iter().any(|(a, b)| *a == n && b == id) {
                v.push((n, id.to_string()));
            }
        }
    }
    v
}
pub fn join_accept(v: &[(Net, String)]) -> String {
    v.iter().map(|(n, id)| format!("{n}@{id}")).collect::<Vec<_>>().join(",")
}

/// 虚拟网卡：往里写一个 IP 包（系统会当成“从网上收到的”）。读的那一头是 `TunHandle::rx`。丢弃时关网卡
pub trait Tun: Send + Sync {
    fn send(&self, pkt: &[u8]);
    /// 把这些网段的路由指到这块网卡（整份替换：多的加、少的删）。网卡关掉时路由跟着没
    fn set_routes(&self, _nets: &[Net]) -> Result<()> {
        Ok(())
    }
    /// 本机开放这些网段（空 = 不开放）。`mesh`：组网的网段。返回 true = 由系统转发（对端发来的包直接写进这块网卡），
    /// false = 系统不转，由程序里的用户态 NAT 转
    fn set_forward(&self, _nets: &[Net], _mesh: Net) -> Result<bool> {
        Ok(false)
    }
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
    /// 本机的组网设置（每两秒问一次）
    pub want: Box<dyn Fn() -> Want + Send + Sync>,
    /// 本机已经能到的网段：各网卡所在的网段，加上系统路由表里比默认路由具体的路由（VPN、静态路由，经本程序网卡的除外；
    /// 前缀短于 /8 的是拆开写的默认路由，不算）。
    /// 别人开放的网段和这些重叠的不用，免得把本机原来就能到的网络劫走
    pub local_nets: Box<dyn Fn() -> Vec<Net> + Send + Sync>,
    /// 本机各网卡的地址：用户态 NAT 不替对端连本机自己（那等于绕过本机防火墙进来）
    pub local_addrs: Arc<dyn Fn() -> Vec<Ipv4Addr> + Send + Sync>,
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
    /// `net-peers` 的 need：服务器说这台设备现在组不了网的原因（`login` = 没登录账号），能组网时是空的
    Gate(String),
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
    /// 它开放的网段（本机核对过的）
    subnets: Vec<Net>,
    /// 对方是别的账号经邀请接进来的：那个账号的名字（同账号的为空）。只给界面看
    acct: String,
}

/// 链路的读循环和主循环共用的路由表
#[derive(Default)]
struct Routes {
    /// 本机开放、转发已经就绪的网段：对端发来的包目的地址可以落在这里
    mine: Vec<Net>,
    /// 开放网段的包交给谁：系统转发时是虚拟网卡本身，否则是用户态 NAT
    sink: Option<Arc<dyn Tun>>,
    /// 用着的别人开放的网段：（网段，经哪台设备）
    via: Vec<(Net, String)>,
}
impl Routes {
    /// 最长前缀匹配
    fn lookup(&self, ip: Ipv4Addr) -> Option<&String> {
        self.via.iter().filter(|(n, _)| n.contains(ip)).max_by_key(|(n, _)| n.bits).map(|(_, id)| id)
    }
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
    /// 对端在握手里签名声明的开放网段（协议 9.6）：只有声明里有的网段才经这条链路收发
    nets: RwLock<Vec<Net>>,
}
impl Shared {
    fn declared(&self, ip: Ipv4Addr) -> bool {
        self.nets.read().unwrap().iter().any(|n| n.contains(ip))
    }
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

/// 能不能经这条链路发：目的地址是对端的虚拟 IP、或者在对端签名声明的开放网段里（本机转发回去的应答，
/// 目的地址就是对端的虚拟 IP，也走第一条）
fn allowed(pkt: &[u8], peer_ip: Option<Ipv4Addr>, shared: &Shared) -> bool {
    addrs(pkt).is_some_and(|(_, d)| Some(d) == peer_ip || shared.declared(d))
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
    routes: Arc<RwLock<Routes>>,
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
        (self.env.authorize)(&self.peer.id, &pk, &self.peer.name).map_err(Stop::Denied)?;
        // 对方签名声明的开放网段：用刚核对过的公钥验，验不过当没声明
        let nets: Vec<Net> = crate::identity::net_subnets_verify(&pk, &self.sid, &d["nets"]).iter().filter_map(|x| check_subnet(x, None, false).ok()).take(MAX_SUBNETS).collect();
        *self.shared.nets.write().unwrap() = nets;
        Ok(())
    }
    /// 本机的信令数据（offer / answer），带上本机签名的开放网段声明
    fn data<T: serde::Serialize>(&self, local: &T) -> Value {
        let mine: Vec<String> = self.routes.read().unwrap().mine.iter().map(|n| n.to_string()).collect();
        let mut d = crate::identity::net_data(&self.env.sk, &self.sid, local);
        d["nets"] = crate::identity::net_subnets(&self.env.sk, &self.sid, &mine);
        d
    }
    /// 数据通道的读循环：对方发来的 IP 包过滤后写进虚拟网卡
    fn reader(&self, dc: Arc<dyn DataChannel>, announce: bool, gone: mpsc::UnboundedSender<()>) -> tokio::task::JoinHandle<()> {
        let (tun, shared, t0, ev, routes) = (self.tun.clone(), self.shared.clone(), self.t0, self.ev.clone(), self.routes.clone());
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
                        // 只收三种包，对端冒充不了别的地址，也不能借本机转发到没开放的地方：
                        // 对端虚拟 IP → 本机虚拟 IP；对端虚拟 IP → 本机开放的网段（转发）；
                        // 本机经它访问的网段里的主机 → 本机虚拟 IP（转发回来的应答）
                        let sink: Option<Arc<dyn Tun>> = match addrs(&m.data) {
                            Some((s, d)) if s == peer_ip && d == my_ip => Some(tun.clone()),
                            Some((s, d)) if s == peer_ip => {
                                let r = routes.read().unwrap();
                                r.sink.clone().filter(|_| r.mine.iter().any(|n| n.contains(d)))
                            }
                            Some((s, d)) if d == my_ip => {
                                let r = routes.read().unwrap();
                                (r.via.iter().any(|(n, id)| *id == peer && n.contains(s)) && shared.declared(s)).then(|| tun.clone())
                            }
                            _ => None,
                        };
                        if let Some(sink) = sink {
                            shared.rx.fetch_add(1, Ordering::Relaxed);
                            shared.last.store(t0.elapsed().as_millis() as u64, Ordering::Relaxed);
                            sink.send(&m.data);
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
    // 统一由 rtcpath 判断；查不到类型时保持“未知”，不冒充直连
    tokio::time::sleep(Duration::from_millis(800)).await;
    let p = crate::rtcpath::detect(&pc).await;
    let (code, word) = match p.path { crate::rtcpath::Path::Direct => (1, "直连"), crate::rtcpath::Path::Relay => (2, "中继"), crate::rtcpath::Path::Unknown => (0, "未知通路") };
    shared.path.store(code, Ordering::Relaxed);
    log::info!("组网：和 {peer} 的链路走{word}（本端 {}，对端 {}）", p.local.brief(), p.remote.brief());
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
        c.say(json!({ "k": "sig", "sid": c.sid, "d": c.data(&local) }));
    } else {
        let o = c.offer.take().unwrap();
        tunnel::apply_signal(&pc, &o, &mut hold).await?;
        let answer = pc.create_answer(None).await?;
        pc.set_local_description(answer).await?;
        let local = pc.local_description().await.ok_or_else(|| anyhow!("没有本地 SDP"))?;
        c.say(json!({ "k": "sig", "sid": c.sid, "d": c.data(&local) }));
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
    /// 服务器说组不了网的原因（见 `Cmd::Gate`）。不为空时不开网卡
    need: String,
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
    /// 上次告诉服务器的开关状态和开放的网段
    told: Option<(bool, Vec<Net>)>,
    dropped: u64,
    // ---- 开放网段（协议 9.6） ----
    routes: Arc<RwLock<Routes>>,
    /// 设置里要开放的网段（核对过的）；设置写错了时是空的，错误在 offer_err
    offer: Vec<Net>,
    offer_err: String,
    /// 设置里接受的别人的网段：（网段，设备码）
    accept: Vec<(Net, String)>,
    /// 已经交给网卡 / NAT 的开放网段，和怎么转的
    fwd_set: Vec<Net>,
    /// 上次声明出去的（已经就绪的）开放网段
    fwd_set_mine: Vec<Net>,
    fwd_kernel: bool,
    fwd_err: String,
    fwd_retry: Option<Instant>,
    nat: Option<Arc<crate::mesh_nat::Nat>>,
    nat_tx: mpsc::UnboundedSender<Vec<u8>>,
    /// 同一网段几台设备都开放时选中的那台（选了就不换，直到它不再提供）
    chosen: HashMap<Net, String>,
    /// 已经加到网卡上的路由
    route_set: Vec<Net>,
    route_err: String,
    route_retry: Option<Instant>,
    /// 本机各网卡所在的网段，和上次读的时刻
    local: Vec<Net>,
    local_at: Option<Instant>,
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
    fn mesh_net(&self) -> Option<Net> {
        self.my.map(|(ip, bits)| Net::of(ip, bits))
    }

    /// 读到的设置：开关、开放的网段、关掉的网段
    fn apply_want(&mut self, w: &Want) {
        if w.on != self.want_on {
            log::info!("组网：开关{}", if w.on { "打开" } else { "关闭" });
            self.want_on = w.on;
        }
        let mesh = self.mesh_net();
        let (offer, err) = match parse_subnets(&w.offer, mesh) {
            Ok(v) => (v, String::new()),
            Err(e) => (Vec::new(), e),
        };
        if offer != self.offer || err != self.offer_err {
            if !err.is_empty() {
                log::warn!("组网：开放网段的设置不对，先不开放：{err}");
            } else if !offer.is_empty() {
                log::info!("组网：设置里开放的网段 {}", join_subnets(&offer));
            }
            self.offer = offer;
            self.offer_err = err;
            self.recompute_routes();
        }
        let accept = parse_accept(&w.accept);
        if accept != self.accept {
            self.accept = accept;
            self.recompute_routes();
        }
    }

    /// 本机开放网段的转发和设置对齐：网卡开着就按设置开，网卡关了就全撤
    fn sync_forward(&mut self) {
        let (Some(tun), Some(mesh), Some((my_ip, _))) = (self.tun.clone(), self.mesh_net(), self.my) else { return };
        let want = self.offer.clone();
        if want == self.fwd_set && self.fwd_retry.is_none_or(|t| Instant::now() < t) {
            return;
        }
        self.fwd_retry = None;
        let res = tun.set_forward(&want, mesh);
        let mut r = self.routes.write().unwrap();
        match res {
            _ if want.is_empty() => {
                r.mine.clear();
                r.sink = None;
                self.nat = None;
                self.fwd_err.clear();
                if !self.fwd_set.is_empty() {
                    log::info!("组网：不再开放网段");
                }
            }
            Ok(kernel) => {
                if kernel {
                    self.nat = None;
                    r.sink = Some(tun.clone());
                } else {
                    let la = self.env.local_addrs.clone();
                    let nat = self.nat.get_or_insert_with(|| Arc::new(crate::mesh_nat::start(my_ip, self.nat_tx.clone(), la))).clone();
                    r.sink = Some(nat);
                }
                r.mine = want.clone();
                self.fwd_kernel = kernel;
                self.fwd_err.clear();
                log::info!("组网：开放网段 {}，{}", join_subnets(&want), if kernel { "由系统转发" } else { "由程序内的 NAT 转发" });
            }
            Err(e) => {
                let e = format!("{e:#}");
                if e != self.fwd_err {
                    log::warn!("组网：开放网段失败：{e}");
                }
                r.mine.clear();
                r.sink = None;
                self.nat = None;
                self.fwd_err = e;
                self.fwd_retry = Some(Instant::now() + Duration::from_secs(30));
            }
        }
        drop(r);
        // 开放的网段变了：已有链路上的声明是旧的，拆掉让它们按新声明重新握手（有包时自动重建）
        if self.routes.read().unwrap().mine != self.fwd_set_mine {
            self.fwd_set_mine = self.routes.read().unwrap().mine.clone();
            self.drop_links();
        }
        self.fwd_set = want;
    }
    fn drop_links(&mut self) {
        for (peer, l) in self.links.drain() {
            if let Some(o) = &self.out {
                let _ = o.send(json!({ "type": "net", "to": peer, "data": { "k": "bye", "sid": l.sid } }).to_string());
            }
        }
    }

    /// 别人开放的网段里选出要用的，路由指到虚拟网卡上
    fn recompute_routes(&mut self) {
        let mut cands: std::collections::BTreeMap<Net, Vec<String>> = Default::default();
        for p in self.peers.values().filter(|p| p.on) {
            for n in &p.subnets {
                cands.entry(*n).or_default().push(p.id.clone());
            }
        }
        let mut via = Vec::new();
        for (n, ids) in cands {
            // 只用本机接受了的（网段，设备）；和本机已经能到的网络重叠的不用
            let mut ids: Vec<String> = ids.into_iter().filter(|id| self.accept.iter().any(|(a, b)| *a == n && b == id)).collect();
            if ids.is_empty() || self.conflict(&n).is_some() {
                self.chosen.remove(&n);
                continue;
            }
            ids.sort();
            // 选中的那台连不上（在退避）而别的能连：换一台；否则选了就不换
            let bad = |id: &String| self.cool.get(id).is_some_and(|c| Instant::now() < c.0);
            let keep = self.chosen.get(&n).filter(|c| ids.contains(c) && !(bad(c) && ids.iter().any(|i| !bad(i)))).cloned();
            let pick = keep.unwrap_or_else(|| ids.iter().find(|i| !bad(i)).unwrap_or(&ids[0]).clone());
            if self.chosen.get(&n) != Some(&pick) {
                log::info!("组网：网段 {n} 经 {pick} 访问{}", if ids.len() > 1 { format!("（{} 台设备都开放了它）", ids.len()) } else { String::new() });
            }
            self.chosen.insert(n, pick.clone());
            via.push((n, pick));
        }
        self.chosen.retain(|n, _| via.iter().any(|(v, _)| v == n));
        self.routes.write().unwrap().via = via.clone();
        let mut nets: Vec<Net> = via.into_iter().map(|(n, _)| n).collect();
        nets.sort();
        let retry = self.route_retry.is_some_and(|t| Instant::now() >= t);
        if let Some(tun) = self.tun.clone().filter(|_| nets != self.route_set || retry) {
            self.route_retry = None;
            match tun.set_routes(&nets) {
                Ok(()) => self.route_err.clear(),
                Err(e) => {
                    let e = format!("{e:#}");
                    if e != self.route_err {
                        log::warn!("组网：给虚拟网卡加路由失败：{e}");
                    }
                    self.route_err = e;
                    // 30 秒后再整份对一次（网卡那边只记加成功的）
                    self.route_retry = Some(Instant::now() + Duration::from_secs(30));
                }
            }
            self.route_set = nets;
        }
    }
    /// 别人开放的网段和本机的网络撞了没有：撞了就不用（返回原因）
    fn conflict(&self, n: &Net) -> Option<String> {
        if let Some(o) = self.offer.iter().find(|o| o.overlaps(n)) {
            return Some(format!("和本机开放的 {o} 重叠"));
        }
        if let Some(l) = self.local.iter().find(|l| l.overlaps(n)) {
            return Some(format!("和本机已经能到的网络 {l} 重叠（网卡或系统路由表里有）"));
        }
        None
    }
    fn refresh_local(&mut self) {
        if self.local_at.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
            return;
        }
        self.local_at = Some(Instant::now());
        let mesh = self.mesh_net();
        // 本程序自己加的路由不算；比默认路由具体的都算（包括 VPN 全局模式的 0.0.0.0/1 这类）
        let mut local: Vec<Net> =
            (self.env.local_nets)().into_iter().filter(|n| !mesh.is_some_and(|m| m.overlaps(n)) && n.bits >= 1 && !self.route_set.contains(n)).collect();
        local.sort();
        local.dedup();
        if local != self.local {
            self.local = local;
            self.recompute_routes();
        }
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
        if let (Some(tun), Some(mesh)) = (&self.tun, self.mesh_net()) {
            if !self.fwd_set.is_empty() {
                let _ = tun.set_forward(&[], mesh);
            }
        }
        {
            let mut r = self.routes.write().unwrap();
            r.mine.clear();
            r.sink = None;
        }
        self.nat = None;
        self.fwd_set.clear();
        self.fwd_err.clear();
        self.route_set.clear();
        self.tun = None;
        self.tun_rx = None;
        self.cool.clear();
        log::info!("组网：虚拟网卡已关（{why}）");
    }

    /// 开关、地址和网卡对齐：该开就开，该关就关
    fn sync(&mut self) {
        let should = self.want_on && self.my.is_some() && self.need.is_empty();
        if !should {
            self.close_tun(if !self.want_on { "开关关了" } else if !self.need.is_empty() { "没登录账号" } else { "服务器没给地址" });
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
                    // 新网卡上还没有路由：按现有的名单重新加
                    self.route_set = vec![Net { ip: Ipv4Addr::UNSPECIFIED, bits: 0 }];
                    self.recompute_routes();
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
        self.sync_forward();
        // 服务器那边的“开着组网”跟着网卡走：网卡没开成也算没开，别人就不会来连。开放的网段只报转发已经就绪的
        let now = (self.on(), self.routes.read().unwrap().mine.clone());
        if self.out.is_some() && self.told.as_ref() != Some(&now) {
            let subnets: Vec<String> = now.1.iter().map(|n| n.to_string()).collect();
            self.say(json!({ "type": "net-on", "on": now.0, "subnets": subnets }));
            self.told = Some(now);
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
            routes: self.routes.clone(),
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
        // 只发这几种 IPv4 包，广播、组播、别的一概不走：本机虚拟 IP → 某个对端的虚拟 IP，或者 → 经它访问的网段；
        // 本机开放的网段里的主机 → 对端虚拟 IP（系统转发回来的应答）
        let peer = addrs(&pkt).and_then(|(s, d)| {
            if s == my_ip {
                self.by_ip.get(&d).cloned().or_else(|| self.routes.read().unwrap().lookup(d).cloned())
            } else if self.fwd_kernel && self.routes.read().unwrap().mine.iter().any(|n| n.contains(s)) {
                self.by_ip.get(&d).cloned()
            } else {
                None
            }
        });
        let Some(peer) = peer else {
            self.dropped += 1;
            return;
        };
        self.send_to(peer, pkt).await;
    }

    /// 用户态 NAT 回的包（目标主机 → 对端虚拟 IP）：链路开着就发，没开就丢
    async fn from_nat(&mut self, pkt: Vec<u8>) {
        let ok = addrs(&pkt).filter(|(s, _)| self.routes.read().unwrap().mine.iter().any(|n| n.contains(*s)));
        let Some(peer) = ok.and_then(|(_, d)| self.by_ip.get(&d).cloned()) else {
            self.dropped += 1;
            return;
        };
        self.send_to(peer, pkt).await;
    }

    /// 发给某个对端：链路通着就发，在连就攒着，没有就按规矩建（或者催对方建）
    async fn send_to(&mut self, peer: String, pkt: Vec<u8>) {
        let peer_ip = self.peers.get(&peer).map(|p| p.ip);
        if let Some(l) = self.links.get_mut(&peer) {
            l.shared.last.store(self.t0.elapsed().as_millis() as u64, Ordering::Relaxed);
            match &l.dc {
                // 发往开放网段的：对端在这条链路的握手里签名声明过这个网段才发（服务器说的不算）
                Some(_) if !allowed(&pkt, peer_ip, &l.shared) => {}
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
        // 它是某个网段选中的开放方的话，看看能不能换一台
        if self.routes.read().unwrap().via.iter().any(|(_, id)| id == peer) {
            self.recompute_routes();
        }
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
                    acct: p["acct"].as_str().unwrap_or_default().chars().take(40).collect(),
                    // 开放的网段：本机再按 9.6 核对一遍，不合格的不用（服务器不该下发，但不信它）
                    subnets: p["subnets"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|x| x.as_str())
                        .filter_map(|x| check_subnet(x, self.mesh_net(), false).ok())
                        .take(MAX_SUBNETS)
                        .collect(),
                },
            );
        }
        // 不在名单里了（改了归属、被删了）、或者地址变了的：链路拆掉
        self.links.retain(|id, _| peers.get(id).is_some_and(|p| self.peers.get(id).is_some_and(|o| o.ip == p.ip)));
        self.by_ip = peers.values().map(|p| (p.ip, p.id.clone())).collect();
        self.peers = peers;
        self.recompute_routes();
    }

    async fn on_ev(&mut self, ev: Ev) {
        match ev {
            Ev::Open { peer, sid, dc } => {
                let Some(l) = self.links.get_mut(&peer).filter(|l| l.sid == sid) else { return };
                log::info!("组网：和 {peer} 的链路通了");
                let peer_ip = self.peers.get(&peer).map(|p| p.ip);
                for pkt in l.queue.drain(..).filter(|p| allowed(p, peer_ip, &l.shared)).collect::<Vec<_>>() {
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
        let n = self.cool.len();
        self.cool.retain(|_, c| Instant::now() < c.0);
        if n != self.cool.len() || self.route_retry.is_some_and(|t| Instant::now() >= t) {
            self.recompute_routes();
        }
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
                    "id": p.id, "name": p.name, "acct": p.acct, "ip": p.ip.to_string(), "on": p.on, "state": state, "why": why,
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
        // 别人开放的网段：每个（网段，设备）一条，state = available 本机还没接受（默认）/ on 用着 /
        // standby 接受了、但另一台设备也开放了它、用的是那台 / conflict 和本机已经能到的网络重叠，接受了也不用。
        // on 的也可能实际不通：why 里写原因（链路连不上、对方握手时没声明这个网段）
        let via = self.routes.read().unwrap().via.clone();
        let mut routes: Vec<Value> = Vec::new();
        for p in self.peers.values().filter(|p| p.on) {
            for n in &p.subnets {
                let accepted = self.accept.iter().any(|(a, b)| a == n && *b == p.id);
                let (state, why) = if let Some(c) = self.conflict(n) {
                    ("conflict", c)
                } else if !accepted {
                    ("available", String::new())
                } else if via.iter().any(|(v, id)| v == n && *id == p.id) {
                    let why = match (self.links.get(&p.id), self.cool.get(&p.id)) {
                        (Some(l), _) if l.dc.is_some() && !l.shared.declared(n.ip) => "对方握手时没有签名声明这个网段，不经它转发".to_string(),
                        (None, Some(c)) => format!("连不上这台设备：{}", c.1),
                        _ => String::new(),
                    };
                    ("on", why)
                } else {
                    ("standby", String::new())
                };
                routes.push(json!({ "net": n.to_string(), "via": p.id, "viaName": p.name, "viaIp": p.ip.to_string(), "state": state, "why": why, "accepted": accepted }));
            }
        }
        routes.sort_by(|a, b| a["net"].as_str().cmp(&b["net"].as_str()).then(a["via"].as_str().cmp(&b["via"].as_str())));
        let mine = self.routes.read().unwrap().mine.clone();
        json!({
            "want": self.want_on, "on": self.on(), "online": self.out.is_some(), "need": self.need,
            "ip": self.my.map(|m| m.0.to_string()).unwrap_or_default(), "bits": self.my.map(|m| m.1).unwrap_or(0),
            "err": err, "peers": peers,
            "offer": self.offer.iter().map(|n| n.to_string()).collect::<Vec<_>>(), "offerErr": self.offer_err,
            "subnets": mine.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
            "fwd": if mine.is_empty() { "" } else if self.fwd_kernel { "kernel" } else { "nat" }, "fwdErr": self.fwd_err,
            "routes": routes, "routeErr": self.route_err,
            "accept": join_accept(&self.accept),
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
    let (nat_tx, mut nat_rx) = mpsc::unbounded_channel();
    let mut n = Node {
        env: Arc::new(env),
        t0: Instant::now(),
        out: None,
        ice: Vec::new(),
        my: None,
        no_server: false,
        want_on: false,
        need: String::new(),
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
        routes: Arc::new(RwLock::new(Routes::default())),
        offer: Vec::new(),
        offer_err: String::new(),
        accept: Vec::new(),
        fwd_set: Vec::new(),
        fwd_set_mine: Vec::new(),
        fwd_kernel: false,
        fwd_err: String::new(),
        fwd_retry: None,
        nat: None,
        nat_tx,
        chosen: HashMap::new(),
        route_set: Vec::new(),
        route_err: String::new(),
        route_retry: None,
        local: Vec::new(),
        local_at: None,
    };
    let w = (n.env.want)();
    n.apply_want(&w);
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
                        // 地址变了（正常不会）：网卡按新地址重开；开放的网段要按新的组网网段重新核对
                        n.close_tun("地址变了");
                        n.my = my;
                        let w = (n.env.want)();
                        n.offer_err.clear();
                        n.offer.clear();
                        n.apply_want(&w);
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
                Some(Cmd::Gate(need)) => {
                    if need != n.need {
                        log::info!("组网：{}", if need.is_empty() { "服务器放行了".to_string() } else { format!("服务器说现在组不了网（{need}）") });
                        n.need = need;
                        n.sync();
                        n.publish();
                    }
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
            p = nat_rx.recv() => {
                if let Some(p) = p {
                    n.from_nat(p).await;
                }
            }
            _ = tick.tick() => {
                ticks += 1;
                if ticks % 2 == 0 {
                    let w = (n.env.want)();
                    n.apply_want(&w);
                }
                n.refresh_local();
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
    #[cfg(target_os = "macos")]
    {
        crate::mesh_mac::available()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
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
    let c = crate::config::read();
    v["supported"] = json!(supported());
    // macOS：创建网卡要经 root 的组网组件，没装时界面给安装按钮
    #[cfg(target_os = "macos")]
    {
        v["helper"] = json!(if crate::mesh_mac::helper_ready() { "ok" } else { "none" });
    }
    v["want"] = json!(c.net);
    // 设置里的原文（被控端没在跑时界面也要能显示、能改）
    v["offerCfg"] = json!(c.net_subnets);
    v["acceptCfg"] = json!(c.net_routes);
    v
}

#[derive(Default)]
struct ActiveMeshNets {
    virt: Option<Net>,
    routed: Vec<Net>,
    at: Option<Instant>,
}

static ACTIVE_NETS: std::sync::OnceLock<std::sync::RwLock<ActiveMeshNets>> = std::sync::OnceLock::new();

fn active_nets_lock() -> &'static std::sync::RwLock<ActiveMeshNets> {
    ACTIVE_NETS.get_or_init(|| std::sync::RwLock::new(ActiveMeshNets::default()))
}

fn ensure_active_nets_fresh() {
    let fresh = active_nets_lock().read().ok().and_then(|g| g.at).is_some_and(|t| t.elapsed() < Duration::from_secs(5));
    if !fresh {
        update_active_nets(&state());
    }
}

fn parse_cidr_simple(s: &str) -> Option<Net> {
    let (a, b) = s.trim().split_once('/')?;
    let ip: Ipv4Addr = a.parse().ok()?;
    let bits: u8 = b.parse().ok()?;
    if bits == 0 || bits > 32 {
        return None;
    }
    Some(Net::of(ip, bits))
}

fn extract_active_nets(v: &Value) -> ActiveMeshNets {
    if v["on"] != true || v["stale"] == true {
        return ActiveMeshNets { virt: None, routed: Vec::new(), at: Some(Instant::now()) };
    }
    let virt = v["ip"]
        .as_str()
        .and_then(|s| s.parse::<Ipv4Addr>().ok())
        .zip(v["bits"].as_u64().filter(|&b| (1..=32).contains(&b)).map(|b| b as u8))
        .map(|(ip, bits)| Net::of(ip, bits));
    let mut routed = Vec::new();
    if let Some(m) = virt {
        routed.push(m);
    }
    if let Some(arr) = v["routes"].as_array() {
        for r in arr {
            if r["state"].as_str() == Some("on") {
                if let Some(n) = r["net"].as_str().and_then(parse_cidr_simple) {
                    if !routed.contains(&n) {
                        routed.push(n);
                    }
                }
            }
        }
    }
    ActiveMeshNets { virt, routed, at: Some(Instant::now()) }
}

fn update_active_nets(v: &Value) {
    let parsed = extract_active_nets(v);
    if let Ok(mut g) = active_nets_lock().write() {
        *g = parsed;
    }
}

/// 本机当前正经由组网虚拟网卡路由出去的网段（组网虚拟网段 + 已生效的远端路由）。
/// 用于远控控制端过滤对端候选，避免 WebRTC 套娃走组网虚拟网卡（不会包含本机真实物理局域网）。
pub fn active_cidrs() -> Vec<String> {
    let v = state();
    update_active_nets(&v);
    extract_active_nets(&v).routed.into_iter().map(|n| n.to_string()).collect()
}

/// 该 IP 是否属于本机当前已启用的组网虚拟网卡网段（如 10.126.0.0/16）。
/// 用于过滤本端上报的虚拟网卡 host 候选，绝不涉及物理局域网。
pub fn is_mesh_virtual_ip(ip: Ipv4Addr) -> bool {
    ensure_active_nets_fresh();
    active_nets_lock().read().ok().and_then(|g| g.virt).is_some_and(|n| n.contains(ip))
}

/// 该 IP 是否落在当前本机经由组网虚拟网卡路由出去的网段内（虚拟网段 + 已接管的远端路由）。
/// 用于过滤对端发来的非中继候选，防止远控 / 隧道 / 文件传输套娃走组网。
pub fn is_mesh_routed_ip(ip: Ipv4Addr) -> bool {
    ensure_active_nets_fresh();
    active_nets_lock().read().ok().is_some_and(|g| g.routed.iter().any(|n| n.contains(ip)))
}

/// 本机已经能到的网段：各网卡（本程序的虚拟网卡除外）所在的网段，加上系统路由表里的路由（含 VPN 的策略路由表）
fn local_nets() -> Vec<Net> {
    // macOS 的网卡名是系统分配的（utunN）
    #[cfg(target_os = "macos")]
    let mine = crate::mesh_mac::ifname();
    #[cfg(not(target_os = "macos"))]
    let mine: Option<String> = None;
    #[allow(unused_mut)]
    let mut v: Vec<Net> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.name != "superdesk0" && i.name != "SuperDesk" && Some(&i.name) != mine.as_ref())
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() => Some(Net::of(v4.ip, u32::from(v4.netmask).leading_ones() as u8)),
            _ => None,
        })
        .collect();
    #[cfg(target_os = "linux")]
    v.extend(crate::mesh_linux::route_nets());
    #[cfg(windows)]
    v.extend(crate::mesh_win::route_nets());
    #[cfg(target_os = "macos")]
    v.extend(crate::mesh_mac::route_nets());
    // 前缀比 /8 还短的不算“具体的网络”：那是 VPN / 代理软件拆开写的默认路由（0/1 + 128/1，或 2/7、4/6 … 128/1 一串），
    // 和真正的默认路由一样不该挡住别人开放的网段——能开放的网段最短也是 /8，比它们都具体，加了路由只接走那一段
    v.retain(|n| n.bits >= 8);
    v
}
/// 本机各网卡的 IPv4 地址
fn local_addrs() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) => Some(v4.ip),
            _ => None,
        })
        .collect()
}

fn real_env(cfg: &crate::config::Config) -> Env {
    Env {
        me: cfg.id.clone(),
        sk: cfg.sk.clone(),
        want: Box::new(|| {
            let c = crate::config::read();
            Want { on: c.net, offer: c.net_subnets, accept: c.net_routes }
        }),
        local_nets: Box::new(local_nets),
        local_addrs: Arc::new(local_addrs),
        open_tun: Box::new(|_ip, _bits| {
            #[cfg(windows)]
            {
                crate::mesh_win::open(_ip, _bits)
            }
            #[cfg(target_os = "linux")]
            {
                crate::mesh_linux::open(_ip, _bits)
            }
            #[cfg(target_os = "macos")]
            {
                crate::mesh_mac::open(_ip, _bits)
            }
            #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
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
            update_active_nets(v);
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
        // 上次进程被杀、升级时没撤掉的转发规则先清掉（关着组网时也清）
        #[cfg(target_os = "linux")]
        crate::mesh_linux::cleanup();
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

    /// 假网卡：写进来的包进 0；加的路由记在 1；开放网段时说“系统转发”（对端发来的转发包也写进 0，测试扮系统）
    struct FakeTun(mpsc::UnboundedSender<Vec<u8>>, Arc<std::sync::Mutex<Vec<Net>>>);
    impl Tun for FakeTun {
        fn send(&self, pkt: &[u8]) {
            let _ = self.0.send(pkt.to_vec());
        }
        fn set_routes(&self, nets: &[Net]) -> Result<()> {
            *self.1.lock().unwrap() = nets.to_vec();
            Ok(())
        }
        fn set_forward(&self, _: &[Net], _: Net) -> Result<bool> {
            Ok(true)
        }
    }
    struct Side {
        cmd: mpsc::UnboundedSender<Cmd>,
        /// 往假网卡里“发包”（相当于本机程序发出去的）
        tun_in: mpsc::Sender<Vec<u8>>,
        /// 假网卡收到的（对端发来、写进网卡的）
        tun_out: mpsc::UnboundedReceiver<Vec<u8>>,
        state: Arc<std::sync::Mutex<Value>>,
        /// 网卡上的路由
        routes: Arc<std::sync::Mutex<Vec<Net>>>,
    }
    fn side(id: &str, allow: bool, wire: mpsc::UnboundedSender<(String, Value)>) -> Side {
        side_with(id, allow, "", "", wire)
    }
    /// 起一个节点：假网卡、固定密钥、`allow` 决定放不放行对端、`offer` 开放的网段、`accept` 接受的别人的网段。它发往服务器的消息从 `wire` 出来（带上自己的设备码）
    fn side_with(id: &str, allow: bool, offer: &str, accept: &str, wire: mpsc::UnboundedSender<(String, Value)>) -> Side {
        let (offer, accept) = (offer.to_string(), accept.to_string());
        let (cmd, cmd_rx) = mpsc::unbounded_channel();
        let (tun_in, rx) = mpsc::channel(256);
        let (out_tx, tun_out) = mpsc::unbounded_channel();
        let routes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let slot = Arc::new(std::sync::Mutex::new(Some(TunHandle { dev: Arc::new(FakeTun(out_tx, routes.clone())), rx })));
        let state = Arc::new(std::sync::Mutex::new(Value::Null));
        let st = state.clone();
        let env = Env {
            me: id.to_string(),
            sk: crate::identity::new_key(),
            want: Box::new(move || Want { on: true, offer: offer.clone(), accept: accept.clone() }),
            local_nets: Box::new(Vec::new),
            local_addrs: Arc::new(Vec::new),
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
        Side { cmd, tun_in, tun_out, state, routes }
    }
    fn pkt(from: u8, to: u8, n: u8) -> Vec<u8> {
        pkt4([10, 126, 0, from], [10, 126, 0, to], n)
    }
    fn pkt4(from: [u8; 4], to: [u8; 4], n: u8) -> Vec<u8> {
        let mut p = vec![n; 60];
        p[0] = 0x45;
        p[12..16].copy_from_slice(&from);
        p[16..20].copy_from_slice(&to);
        p
    }
    /// 扮演服务器：把 net 消息在两个节点之间转交；net-on 记下来
    fn relay(wire: mpsc::UnboundedReceiver<(String, Value)>, sides: HashMap<String, mpsc::UnboundedSender<Cmd>>) {
        relay_log(wire, sides, Arc::default());
    }
    fn relay_log(mut wire: mpsc::UnboundedReceiver<(String, Value)>, sides: HashMap<String, mpsc::UnboundedSender<Cmd>>, log: Arc<std::sync::Mutex<Vec<(String, Value)>>>) {
        tokio::spawn(async move {
            while let Some((from, m)) = wire.recv().await {
                if m["type"] == "net-on" {
                    log.lock().unwrap().push((from.clone(), m.clone()));
                }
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

    #[test]
    fn subnet_rules() {
        let mesh = Some(Net::of(Ipv4Addr::new(10, 126, 0, 2), 16));
        assert_eq!(check_subnet("192.168.3.0/24", mesh, false), Ok(Net { ip: Ipv4Addr::new(192, 168, 3, 0), bits: 24 }));
        assert_eq!(check_subnet("192.168.3.7/24", mesh, true).unwrap().to_string(), "192.168.3.0/24");
        assert!(check_subnet("192.168.3.7/24", mesh, false).is_err());
        for bad in ["0.0.0.0/0", "8.8.8.0/24", "10.126.5.0/24", "10.0.0.0/8", "127.0.0.0/8", "192.168.3.0/7", "192.168.3.0", "x/24", "172.32.0.0/16", "224.0.0.0/8"] {
            assert!(check_subnet(bad, mesh, true).is_err(), "{bad} 不该通过");
        }
        assert!(check_subnet("100.64.1.0/24", mesh, false).is_ok() && check_subnet("172.20.1.7/32", mesh, false).is_ok());
        assert_eq!(join_subnets(&parse_subnets("192.168.3.0/24, 172.16.8.0/22", mesh).unwrap()), "192.168.3.0/24,172.16.8.0/22");
        assert!(parse_subnets("192.168.0.0/16,192.168.3.0/24", mesh).is_err());
        assert_eq!(parse_subnets("", mesh), Ok(vec![]));
        let acc = parse_accept("192.168.3.0/24@100000001, 192.168.3.1/24@x,10.0.0.0/8@,192.168.3.0/24@100000001");
        assert_eq!(join_accept(&acc), "192.168.3.0/24@100000001");
        let r = Routes { via: vec![(check_subnet("192.168.0.0/16", None, false).unwrap(), "a".into()), (check_subnet("192.168.3.0/24", None, false).unwrap(), "b".into())], ..Default::default() };
        assert_eq!(r.lookup(Ipv4Addr::new(192, 168, 3, 9)).map(|s| s.as_str()), Some("b"));
        assert_eq!(r.lookup(Ipv4Addr::new(192, 168, 4, 9)).map(|s| s.as_str()), Some("a"));
        assert_eq!(r.lookup(Ipv4Addr::new(10, 1, 1, 1)), None);
    }

    /// 开放网段：A 开放 192.168.77.0/24（假网卡说由系统转发，测试扮系统），B 经 A 访问这个网段，应答回得来；
    /// 没开放的网段的包 B 不发；A 报给服务器的 net-on 里带着网段
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subnet_via_peer() {
        let (a_id, b_id) = ("100000006", "100000007");
        let (wire_tx, wire_rx) = mpsc::unbounded_channel();
        let mut a = side_with(a_id, true, "192.168.77.0/24", "", wire_tx.clone());
        // B 接受了 A 的两个网段，但 A 实际只开放了 77：88 是“服务器伪造”的，A 的握手声明里没有，B 不经它发
        let mut b = side_with(b_id, true, "", "192.168.77.0/24@100000006,192.168.88.0/24@100000006", wire_tx);
        let ons = Arc::new(std::sync::Mutex::new(Vec::new()));
        relay_log(wire_rx, HashMap::from([(a_id.to_string(), a.cmd.clone()), (b_id.to_string(), b.cmd.clone())]), ons.clone());
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let said = ons.lock().unwrap().iter().filter(|(f, _)| f == a_id).map(|(_, m)| m["subnets"].clone()).last();
        assert_eq!(said, Some(json!(["192.168.77.0/24"])));
        let _ = a.cmd.send(Cmd::Peers(peers_for(b_id)));
        // 服务器转来的名单里 A 开放了两个网段，一个不合格（公网），B 不用它
        let mut pa = peers_for(a_id);
        pa[0]["subnets"] = json!(["192.168.77.0/24", "8.8.8.0/24", "192.168.88.0/24"]);
        let _ = b.cmd.send(Cmd::Peers(pa));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(join_subnets(&b.routes.lock().unwrap()), "192.168.77.0/24,192.168.88.0/24");

        let mut got = None;
        for i in 0..40u8 {
            b.tun_in.send(pkt4([10, 126, 0, 7], [192, 168, 77, 5], i)).await.unwrap();
            if let Some(p) = recv_pkt(&mut a.tun_out, 1).await {
                got = Some(p);
                break;
            }
        }
        let got = got.expect("B 发往网段的包没到 A");
        assert_eq!(addrs(&got), Some((Ipv4Addr::new(10, 126, 0, 7), Ipv4Addr::new(192, 168, 77, 5))));
        // A 这边“系统转发”回来的应答：网段里的主机 → B
        a.tun_in.send(pkt4([192, 168, 77, 5], [10, 126, 0, 7], 150)).await.unwrap();
        let back = loop {
            let p = recv_pkt(&mut b.tun_out, 5).await.expect("应答没回到 B");
            if p[20] == 150 {
                break p;
            }
        };
        assert_eq!(addrs(&back), Some((Ipv4Addr::new(192, 168, 77, 5), Ipv4Addr::new(10, 126, 0, 7))));
        // 没开放的网段：B 不发；A 冒充别的网段的应答：B 不收
        b.tun_in.send(pkt4([10, 126, 0, 7], [192, 168, 78, 5], 151)).await.unwrap();
        b.tun_in.send(pkt4([10, 126, 0, 7], [192, 168, 88, 5], 151)).await.unwrap();
        a.tun_in.send(pkt4([192, 168, 79, 5], [10, 126, 0, 7], 152)).await.unwrap();
        b.tun_in.send(pkt4([10, 126, 0, 7], [192, 168, 77, 6], 153)).await.unwrap();
        loop {
            let p = recv_pkt(&mut a.tun_out, 5).await.expect("后面的包没到 A");
            assert!(p[20] != 151, "没开放的网段的包发出去了");
            if p[20] == 153 {
                break;
            }
        }
        assert!(recv_pkt(&mut b.tun_out, 1).await.is_none(), "B 收了不该收的应答");
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let sb = b.state.lock().unwrap().clone();
        assert_eq!(sb["routes"][0]["state"], "on", "{sb}");
        assert_eq!(sb["routes"].as_array().unwrap().len(), 2, "{sb}");
        assert!(sb["routes"][1]["why"].as_str().unwrap().contains("没有签名声明"), "{sb}");
        assert_eq!(a.state.lock().unwrap()["subnets"], json!(["192.168.77.0/24"]));
        assert_eq!(a.state.lock().unwrap()["fwd"], "kernel");
    }

    #[test]
    fn active_nets_only_includes_virtual_and_on_routes() {
        let off = extract_active_nets(&json!({ "on": false, "ip": "10.126.0.2", "bits": 16, "routes": [{ "net": "192.168.0.0/24", "state": "on" }] }));
        assert!(off.virt.is_none() && off.routed.is_empty());

        let stale = extract_active_nets(&json!({ "on": true, "stale": true, "ip": "10.126.0.2", "bits": 16 }));
        assert!(stale.virt.is_none() && stale.routed.is_empty());

        let active = extract_active_nets(&json!({
            "on": true,
            "ip": "10.126.0.2",
            "bits": 16,
            "routes": [
                { "net": "192.168.0.0/24", "state": "on" },
                { "net": "192.168.3.0/24", "state": "conflict" },
                { "net": "192.168.9.0/24", "state": "available" },
                { "net": "192.168.10.0/24", "state": "standby" }
            ]
        }));
        assert_eq!(active.virt, Some(Net::of(Ipv4Addr::new(10, 126, 0, 0), 16)));
        assert!(active.routed.iter().any(|n| n.contains(Ipv4Addr::new(10, 126, 5, 6))));
        assert!(active.routed.iter().any(|n| n.contains(Ipv4Addr::new(192, 168, 0, 125))));
        // 本机真实局域网（conflict）、未启用（available/standby）绝不进入过滤名单
        assert!(!active.routed.iter().any(|n| n.contains(Ipv4Addr::new(192, 168, 3, 105))));
        assert!(!active.routed.iter().any(|n| n.contains(Ipv4Addr::new(192, 168, 9, 1))));
        assert!(!active.routed.iter().any(|n| n.contains(Ipv4Addr::new(192, 168, 10, 1))));
    }
}
