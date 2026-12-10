//! 桥接点上的精简中继（TURN 协议的一个子集）。
//!
//! 背景：借桥上线的设备没有外网，以前它们的画面只能绕道服务器的中继：设备 → 桥 → 服务器 → 控制端，
//! 又慢又占服务器的带宽和中继端口。有了这个中继，通路变成 设备 ⇄ 桥（局域网）⇄ 控制端（桥和控制端之间打洞直连），
//! 不再经过服务器。
//!
//! 做法：设备把这里当成一台 TURN 服务器来用。每来一个分配请求，就在桥上开一个专用的 UDP 端口替它收发；
//! 报给设备的“中继地址”不是桥的内网地址，而是这个端口在桥的路由器上映射出来的公网地址（向 STUN 服务器问来的），
//! 这样控制端才打得进来——和桥自己被直连时的打洞是同一回事。
//!
//! 只在桥的路由器“对不同目的地用同一个映射”时才有用（否则问来的公网地址对控制端无效），所以开工前先测一下，
//! 不满足就不对外宣布这个能力，设备照旧走服务器中继。
//!
//! 只给内网地址用，并且要用接入密钥派生出来的口令通过校验：同一套部署的设备才用得了。
use crate::netdiag::is_private;
use hmac::{Hmac, Mac};
use md5::{Digest as _, Md5};
use sha1::Sha1;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

pub const USER: &str = "bridge";
const REALM: &str = "superdesk-bridge";
const COOKIE: u32 = 0x2112_A442;
const LIFETIME: u32 = 600;

// 方法（都小于 16，类别位可以直接或上去）
const BINDING: u16 = 0x001;
const ALLOCATE: u16 = 0x003;
const REFRESH: u16 = 0x004;
const SEND: u16 = 0x006;
const DATA: u16 = 0x007;
const CREATE_PERMISSION: u16 = 0x008;
const CHANNEL_BIND: u16 = 0x009;
const REQUEST: u16 = 0x000;
const INDICATION: u16 = 0x010;
const SUCCESS: u16 = 0x100;
const ERROR: u16 = 0x110;

const A_MAPPED: u16 = 0x0001;
const A_USERNAME: u16 = 0x0006;
const A_INTEGRITY: u16 = 0x0008;
const A_ERROR: u16 = 0x0009;
const A_CHANNEL: u16 = 0x000C;
const A_LIFETIME: u16 = 0x000D;
const A_PEER: u16 = 0x0012;
const A_DATA: u16 = 0x0013;
const A_REALM: u16 = 0x0014;
const A_NONCE: u16 = 0x0015;
const A_RELAYED: u16 = 0x0016;
const A_XOR_MAPPED: u16 = 0x0020;

/// 设备连这个中继用的口令：从接入密钥派生，桥和设备各算各的，不在网上传
pub fn credential(key: &str) -> String {
    use sha2::Sha256;
    Sha256::digest(format!("superdesk-bridge-turn|{key}").as_bytes()).iter().take(12).map(|b| format!("{b:02x}")).collect()
}

fn auth_key(pass: &str) -> Vec<u8> {
    Md5::digest(format!("{USER}:{REALM}:{pass}").as_bytes()).to_vec()
}

// ---------------- STUN 报文的最小读写 ----------------

struct Msg<'a> {
    typ: u16,
    txid: &'a [u8],
    raw: &'a [u8],
    /// (类型, 内容, 这个属性头在报文里的偏移)
    attrs: Vec<(u16, &'a [u8], usize)>,
}

fn parse(buf: &[u8]) -> Option<Msg<'_>> {
    if buf.len() < 20 || buf[0] & 0xC0 != 0 || u32::from_be_bytes(buf[4..8].try_into().ok()?) != COOKIE {
        return None;
    }
    let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if buf.len() < 20 + len {
        return None;
    }
    let mut attrs = Vec::new();
    let mut i = 20;
    while i + 4 <= 20 + len {
        let t = u16::from_be_bytes([buf[i], buf[i + 1]]);
        let l = u16::from_be_bytes([buf[i + 2], buf[i + 3]]) as usize;
        if i + 4 + l > 20 + len {
            return None;
        }
        attrs.push((t, &buf[i + 4..i + 4 + l], i));
        i += 4 + l.div_ceil(4) * 4;
    }
    Some(Msg { typ: u16::from_be_bytes([buf[0], buf[1]]), txid: &buf[8..20], raw: buf, attrs })
}

impl Msg<'_> {
    fn attr(&self, t: u16) -> Option<&[u8]> {
        self.attrs.iter().find(|a| a.0 == t).map(|a| a.1)
    }
    fn addrs(&self, t: u16) -> Vec<SocketAddr> {
        self.attrs.iter().filter(|a| a.0 == t).filter_map(|a| unxor(a.1)).collect()
    }
    /// 报文里的完整性校验对不对
    fn verify(&self, key: &[u8]) -> bool {
        let Some(&(_, mac, off)) = self.attrs.iter().find(|a| a.0 == A_INTEGRITY) else { return false };
        // 算校验时，头里的长度要写成“到校验属性结束为止”
        let mut head = self.raw[..off].to_vec();
        head[2..4].copy_from_slice(&((off - 20 + 24) as u16).to_be_bytes());
        let mut h = Hmac::<Sha1>::new_from_slice(key).expect("任意长度的密钥都可以");
        h.update(&head);
        h.verify_slice(mac).is_ok()
    }
}

fn xor_addr(a: SocketAddr) -> Option<Vec<u8>> {
    let IpAddr::V4(ip) = a.ip() else { return None };
    let mut v = vec![0, 1];
    v.extend_from_slice(&(a.port() ^ (COOKIE >> 16) as u16).to_be_bytes());
    v.extend_from_slice(&(u32::from(ip) ^ COOKIE).to_be_bytes());
    Some(v)
}

fn unxor(v: &[u8]) -> Option<SocketAddr> {
    if v.len() < 8 || v[1] != 1 {
        return None;
    }
    let port = u16::from_be_bytes([v[2], v[3]]) ^ (COOKIE >> 16) as u16;
    let ip = u32::from_be_bytes([v[4], v[5], v[6], v[7]]) ^ COOKIE;
    Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port))
}

struct Builder(Vec<u8>);

impl Builder {
    fn new(typ: u16, txid: &[u8]) -> Self {
        let mut v = Vec::with_capacity(128);
        v.extend_from_slice(&typ.to_be_bytes());
        v.extend_from_slice(&[0, 0]);
        v.extend_from_slice(&COOKIE.to_be_bytes());
        v.extend_from_slice(txid);
        Self(v)
    }
    fn attr(mut self, t: u16, val: &[u8]) -> Self {
        self.0.extend_from_slice(&t.to_be_bytes());
        self.0.extend_from_slice(&(val.len() as u16).to_be_bytes());
        self.0.extend_from_slice(val);
        self.0.resize(self.0.len().div_ceil(4) * 4, 0);
        self
    }
    fn error(self, code: u16, reason: &str) -> Self {
        let mut v = vec![0, 0, (code / 100) as u8, (code % 100) as u8];
        v.extend_from_slice(reason.as_bytes());
        self.attr(A_ERROR, &v)
    }
    fn finish(mut self, key: Option<&[u8]>) -> Vec<u8> {
        if let Some(key) = key {
            let len = (self.0.len() - 20 + 24) as u16;
            self.0[2..4].copy_from_slice(&len.to_be_bytes());
            let mut h = Hmac::<Sha1>::new_from_slice(key).expect("任意长度的密钥都可以");
            h.update(&self.0);
            let mac = h.finalize().into_bytes();
            self = self.attr(A_INTEGRITY, &mac);
        }
        let len = (self.0.len() - 20) as u16;
        self.0[2..4].copy_from_slice(&len.to_be_bytes());
        self.0
    }
}

/// 从 `sock` 向一台 STUN 服务器问“我在公网上是什么地址”
async fn mapped(sock: &UdpSocket, server: SocketAddr, wait: Duration) -> Option<SocketAddr> {
    let txid: [u8; 12] = rand::random();
    let req = Builder::new(BINDING | REQUEST, &txid).finish(None);
    let mut buf = [0u8; 512];
    for _ in 0..3 {
        sock.send_to(&req, server).await.ok()?;
        let deadline = tokio::time::Instant::now() + wait;
        while let Ok(Ok((n, from))) = tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
            if from.ip() != server.ip() {
                continue;
            }
            if let Some(m) = parse(&buf[..n]).filter(|m| m.txid == txid && m.typ == (BINDING | SUCCESS)) {
                if let Some(a) = m.attr(A_XOR_MAPPED).and_then(unxor) {
                    return Some(a);
                }
                // 老式服务器只给不异或的地址
                if let Some(v) = m.attr(A_MAPPED).filter(|v| v.len() >= 8 && v[1] == 1) {
                    return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(v[4], v[5], v[6], v[7])), u16::from_be_bytes([v[2], v[3]])));
                }
            }
        }
    }
    None
}

async fn resolve(hostport: &str) -> Option<SocketAddr> {
    tokio::net::lookup_host(hostport).await.ok()?.find(|a| a.is_ipv4())
}

/// 这台机器的路由器是不是“对不同目的地用同一个映射”：同一个端口向两台不同的 STUN 服务器问，两边看到的公网端口一样才算。
/// 只有这样，向服务器问来的公网地址对控制端才同样有效。问不到两台就当作不满足
pub async fn nat_friendly(stun: &[String]) -> bool {
    let (_, seen) = nat_probe(stun).await;
    seen.len() >= 2 && seen[0] == seen[1]
}

/// 从同一个端口向最多两台不同 IP 的 STUN 服务器问公网映射地址。
/// 返回（解析出地址的服务器个数，问到的映射地址，按应答顺序）。reach.rs 据此判断能不能打洞
pub async fn nat_probe(stun: &[String]) -> (usize, Vec<SocketAddr>) {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await else { return (0, vec![]) };
    let mut tried: Vec<IpAddr> = Vec::new();
    let mut seen: Vec<SocketAddr> = Vec::new();
    for s in stun {
        let Some(server) = resolve(s).await else { continue };
        if tried.contains(&server.ip()) {
            continue;
        }
        tried.push(server.ip());
        if let Some(m) = mapped(&sock, server, Duration::from_millis(600)).await {
            seen.push(m);
            if seen.len() >= 2 {
                break;
            }
        }
    }
    (tried.len(), seen)
}

// ---------------- 中继本体 ----------------

/// 一次分配的流水账，结束时写进日志：打洞没成时靠它看包到底卡在哪一步
#[derive(Default)]
struct Stats {
    /// 设备经中继发给各个对端地址的包数
    out: HashMap<SocketAddr, u32>,
    /// 各个对端地址打进来、已转给设备的包数
    inn: HashMap<SocketAddr, u32>,
    /// 各个对端地址打进来、但因为没有许可被丢掉的包数
    dropped: HashMap<SocketAddr, u32>,
    perm_reqs: u32,
    chan_binds: u32,
}

impl Stats {
    fn bump(m: &mut HashMap<SocketAddr, u32>, a: SocketAddr) {
        if m.len() < 24 || m.contains_key(&a) {
            *m.entry(a).or_default() += 1;
        }
    }
    fn summary(&self, perms: &HashSet<IpAddr>) -> String {
        let f = |m: &HashMap<SocketAddr, u32>| {
            let mut v: Vec<String> = m.iter().map(|(a, n)| format!("{a}×{n}")).collect();
            v.sort();
            if v.is_empty() { "无".to_string() } else { v.join(" ") }
        };
        let mut p: Vec<String> = perms.iter().map(|i| i.to_string()).collect();
        p.sort();
        format!("许可 [{}]（申请 {} 次，绑通道 {} 次）；发出 {}；收进 {}；丢弃 {}", p.join(" "), self.perm_reqs, self.chan_binds, f(&self.out), f(&self.inn), f(&self.dropped))
    }
}

struct Alloc {
    stats: Arc<Mutex<Stats>>,
    relay: Arc<UdpSocket>,
    public: SocketAddr,
    perms: HashSet<IpAddr>,
    chan_peer: HashMap<u16, SocketAddr>,
    peer_chan: HashMap<SocketAddr, u16>,
    expires: Instant,
}

type Table = Arc<Mutex<HashMap<SocketAddr, Alloc>>>;

/// 当中继：一直运行到被取消。`sock` 是已经绑好的对内端口，`stun` 是用来问公网映射的服务器（“主机:端口”）
pub async fn serve(sock: UdpSocket, key: String, stun: String) {
    let sock = Arc::new(sock);
    let akey = auth_key(&credential(&key));
    let nonce: String = (0..16).map(|_| format!("{:x}", rand::random::<u8>() & 15)).collect();
    let table: Table = Arc::default();
    // 正在办分配的客户端：分配要先去问公网映射，期间重发的请求不重复办
    let pending: Arc<Mutex<HashSet<SocketAddr>>> = Arc::default();
    let mut buf = vec![0u8; 2048];
    loop {
        let Ok((n, from)) = sock.recv_from(&mut buf).await else { continue };
        if !is_private(from.ip()) || n < 4 {
            continue;
        }
        let pkt = &buf[..n];
        // 通道数据：4 字节头（通道号 + 长度）后面直接是内容，是数据量最大的一类，放在最前面处理
        if pkt[0] & 0xC0 == 0x40 {
            let ch = u16::from_be_bytes([pkt[0], pkt[1]]);
            let len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
            if n >= 4 + len {
                let target = table.lock().unwrap().get(&from).and_then(|a| a.chan_peer.get(&ch).map(|p| (a.relay.clone(), *p, a.stats.clone())));
                if let Some((relay, peer, stats)) = target {
                    Stats::bump(&mut stats.lock().unwrap().out, peer);
                    let _ = relay.send_to(&pkt[4..4 + len], peer).await;
                }
            }
            continue;
        }
        let Some(m) = parse(pkt) else { continue };
        let method = m.typ & 0x00F;
        let class = m.typ & 0x110;
        // 设备 → 对端的数据（没绑通道时用这种）
        if class == INDICATION {
            if method == SEND {
                if let (Some(peer), Some(data)) = (m.addrs(A_PEER).first().copied(), m.attr(A_DATA)) {
                    let relay = table.lock().unwrap().get(&from).map(|a| (a.relay.clone(), a.stats.clone()));
                    if let Some((relay, stats)) = relay {
                        Stats::bump(&mut stats.lock().unwrap().out, peer);
                        let _ = relay.send_to(data, peer).await;
                    }
                }
            }
            continue;
        }
        if class != REQUEST {
            continue;
        }
        let reply = |b: Builder, signed: bool| b.finish(signed.then_some(akey.as_slice()));
        if method == BINDING {
            if let Some(x) = xor_addr(from) {
                let _ = sock.send_to(&reply(Builder::new(BINDING | SUCCESS, m.txid).attr(A_XOR_MAPPED, &x), false), from).await;
            }
            continue;
        }
        // 其余请求都要过校验：第一次不带校验来，回 401 并告诉它域和随机串，它会带着校验重发
        if m.attr(A_USERNAME) != Some(USER.as_bytes()) || !m.verify(&akey) {
            let b = Builder::new(method | ERROR, m.txid).error(401, "Unauthorized").attr(A_REALM, REALM.as_bytes()).attr(A_NONCE, nonce.as_bytes());
            let _ = sock.send_to(&reply(b, false), from).await;
            continue;
        }
        let ok = |extra: Builder| reply(extra, true);
        match method {
            ALLOCATE => {
                // 已经有了（重发的请求）：把原来的结果再回一遍
                let existing = table.lock().unwrap().get(&from).map(|a| a.public);
                if let Some(public) = existing {
                    if let (Some(r), Some(x)) = (xor_addr(public), xor_addr(from)) {
                        let b = Builder::new(ALLOCATE | SUCCESS, m.txid).attr(A_RELAYED, &r).attr(A_XOR_MAPPED, &x).attr(A_LIFETIME, &LIFETIME.to_be_bytes());
                        let _ = sock.send_to(&ok(b), from).await;
                    }
                    continue;
                }
                if !pending.lock().unwrap().insert(from) {
                    continue;
                }
                // 开端口、问公网映射要花点时间，放到后台去办，不耽误别的设备的数据转发
                let (sock2, table2, pending2, stun2, akey2) = (sock.clone(), table.clone(), pending.clone(), stun.clone(), akey.clone());
                let txid = m.txid.to_vec();
                tokio::spawn(async move {
                    let made = async {
                        let relay = UdpSocket::bind("0.0.0.0:0").await.ok()?;
                        let server = resolve(&stun2).await?;
                        // 自测开关：不问公网映射，直接报本机地址（单机上模拟“对端打进中继端口”时用）
                        let public = if std::env::var_os("SUPERDESK_TURN_LOCAL").is_some() {
                            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), relay.local_addr().ok()?.port())
                        } else {
                            mapped(&relay, server, Duration::from_millis(500)).await?
                        };
                        Some((Arc::new(relay), server, public))
                    }
                    .await;
                    pending2.lock().unwrap().remove(&from);
                    let Some((relay, server, public)) = made else {
                        log::warn!("桥接中继：给 {from} 分配失败（问不到公网映射）");
                        let b = Builder::new(ALLOCATE | ERROR, &txid).error(508, "Insufficient Capacity");
                        let _ = sock2.send_to(&b.finish(Some(&akey2)), from).await;
                        return;
                    };
                    log::info!("桥接中继：为 {from} 开了中继，公网地址 {public}");
                    crate::status::report("bridge-turn-open", serde_json::json!({ "client": from.to_string(), "public": public.to_string() }));
                    let stats: Arc<Mutex<Stats>> = Arc::default();
                    table2.lock().unwrap().insert(
                        from,
                        Alloc { stats: stats.clone(), relay: relay.clone(), public, perms: HashSet::new(), chan_peer: HashMap::new(), peer_chan: HashMap::new(), expires: Instant::now() + Duration::from_secs(LIFETIME as u64) },
                    );
                    if let (Some(r), Some(x)) = (xor_addr(public), xor_addr(from)) {
                        let b = Builder::new(ALLOCATE | SUCCESS, &txid).attr(A_RELAYED, &r).attr(A_XOR_MAPPED, &x).attr(A_LIFETIME, &LIFETIME.to_be_bytes());
                        let _ = sock2.send_to(&b.finish(Some(&akey2)), from).await;
                    }
                    let perms = pump(relay, sock2, table2, from, server, stats.clone()).await;
                    let summary = stats.lock().unwrap().summary(&perms);
                    log::info!("桥接中继统计 {from}（公网 {public}）：{summary}");
                    // 同时报给服务器：打洞没成时，不用到这台电脑上翻日志就能看到包卡在哪一步
                    crate::status::report("bridge-turn", serde_json::json!({ "client": from.to_string(), "public": public.to_string(), "stats": summary }));
                });
            }
            REFRESH => {
                let want = m.attr(A_LIFETIME).filter(|v| v.len() == 4).map(|v| u32::from_be_bytes([v[0], v[1], v[2], v[3]])).unwrap_or(LIFETIME).min(LIFETIME);
                {
                    let mut t = table.lock().unwrap();
                    if want == 0 {
                        t.remove(&from);
                    } else if let Some(a) = t.get_mut(&from) {
                        a.expires = Instant::now() + Duration::from_secs(want as u64);
                    }
                }
                let _ = sock.send_to(&ok(Builder::new(REFRESH | SUCCESS, m.txid).attr(A_LIFETIME, &want.to_be_bytes())), from).await;
            }
            CREATE_PERMISSION => {
                let peers = m.addrs(A_PEER);
                let found = {
                    let mut t = table.lock().unwrap();
                    t.get_mut(&from)
                        .map(|a| {
                            a.stats.lock().unwrap().perm_reqs += 1;
                            a.perms.extend(peers.iter().filter(|p| !p.ip().is_loopback()).map(|p| p.ip()))
                        })
                        .is_some()
                };
                let b = if found { Builder::new(CREATE_PERMISSION | SUCCESS, m.txid) } else { Builder::new(CREATE_PERMISSION | ERROR, m.txid).error(437, "Allocation Mismatch") };
                let _ = sock.send_to(&ok(b), from).await;
            }
            CHANNEL_BIND => {
                let ch = m.attr(A_CHANNEL).filter(|v| v.len() >= 2).map(|v| u16::from_be_bytes([v[0], v[1]]));
                let peer = m.addrs(A_PEER).first().copied().filter(|p| !p.ip().is_loopback());
                let bound = match (ch, peer) {
                    (Some(ch), Some(peer)) if (0x4000..=0x7FFF).contains(&ch) => {
                        let mut t = table.lock().unwrap();
                        t.get_mut(&from)
                            .map(|a| {
                                a.stats.lock().unwrap().chan_binds += 1;
                                a.perms.insert(peer.ip());
                                a.chan_peer.insert(ch, peer);
                                a.peer_chan.insert(peer, ch);
                            })
                            .is_some()
                    }
                    _ => false,
                };
                let b = if bound { Builder::new(CHANNEL_BIND | SUCCESS, m.txid) } else { Builder::new(CHANNEL_BIND | ERROR, m.txid).error(400, "Bad Request") };
                let _ = sock.send_to(&ok(b), from).await;
            }
            _ => {}
        }
    }
}

/// 一个中继端口的收包循环：对端 → 设备。同时定期向 STUN 服务器发个包，保住路由器上的映射；分配到期或被释放就结束
/// 返回结束时的许可名单（写统计用）
async fn pump(relay: Arc<UdpSocket>, client_sock: Arc<UdpSocket>, table: Table, client: SocketAddr, stun: SocketAddr, stats: Arc<Mutex<Stats>>) -> HashSet<IpAddr> {
    let mut last_perms: HashSet<IpAddr> = HashSet::new();
    let mut ticks = 0u32;
    let mut buf = vec![0u8; 2048];
    let mut keep = tokio::time::interval(Duration::from_secs(15));
    let ping = Builder::new(BINDING | REQUEST, &rand::random::<[u8; 12]>()).finish(None);
    // 帮设备把洞撑住：设备对每个对端地址的探测只持续一两秒就停了，对方要是晚一点才开始发（或者它的路由器
    // 回了“端口不可达”把本机路由器上的放行记录冲掉了），两边就错开了。所以前 20 秒里，凡是设备发过包、
    // 但还没收到过回包的对端地址，由桥每 0.4 秒替它补发一个不需要应答的小包，让本机路由器一直放行那个地址
    let started = Instant::now();
    let mut punch = tokio::time::interval(Duration::from_millis(400));
    let nudge = Builder::new(BINDING | INDICATION, &rand::random::<[u8; 12]>()).finish(None);
    loop {
        tokio::select! {
            _ = punch.tick(), if started.elapsed() < Duration::from_secs(20) => {
                let targets: Vec<SocketAddr> = {
                    let s = stats.lock().unwrap();
                    s.out.keys().filter(|a| **a != stun && !s.inn.contains_key(*a)).copied().collect()
                };
                for a in targets {
                    let _ = relay.send_to(&nudge, a).await;
                }
            }
            _ = keep.tick() => {
                let alive = {
                    let mut t = table.lock().unwrap();
                    // 表里已经不是这个端口了（被释放后又重新分配）也算结束
                    let mine = t.get(&client).is_some_and(|a| Arc::ptr_eq(&a.relay, &relay));
                    if mine {
                        last_perms = t.get(&client).map(|a| a.perms.clone()).unwrap_or_default();
                    }
                    if mine && t.get(&client).is_some_and(|a| a.expires < Instant::now()) {
                        t.remove(&client);
                        false
                    } else {
                        mine
                    }
                };
                if !alive {
                    return last_perms;
                }
                // 开始 15 秒时先报一次：打洞成没成这时已经见分晓，不用等到会话结束
                ticks += 1;
                if ticks == 2 {
                    crate::status::report("bridge-turn-15s", serde_json::json!({ "client": client.to_string(), "stats": stats.lock().unwrap().summary(&last_perms) }));
                }
                let _ = relay.send_to(&ping, stun).await;
            }
            r = relay.recv_from(&mut buf) => {
                let Ok((n, peer)) = r else { continue };
                // 保活那个包的回应：不是给设备的
                if peer == stun && parse(&buf[..n]).is_some_and(|m| m.typ == (BINDING | SUCCESS)) {
                    continue;
                }
                let route = {
                    let t = table.lock().unwrap();
                    t.get(&client).filter(|a| Arc::ptr_eq(&a.relay, &relay)).map(|a| {
                        last_perms.clone_from(&a.perms);
                        a.perms.contains(&peer.ip()).then(|| a.peer_chan.get(&peer).copied())
                    })
                };
                let ch = match route {
                    Some(Some(ch)) => {
                        Stats::bump(&mut stats.lock().unwrap().inn, peer);
                        ch
                    }
                    _ => {
                        Stats::bump(&mut stats.lock().unwrap().dropped, peer);
                        continue;
                    }
                };
                let out = match ch {
                    Some(ch) => {
                        let mut v = Vec::with_capacity(n + 4);
                        v.extend_from_slice(&ch.to_be_bytes());
                        v.extend_from_slice(&(n as u16).to_be_bytes());
                        v.extend_from_slice(&buf[..n]);
                        v
                    }
                    None => match xor_addr(peer) {
                        Some(x) => Builder::new(DATA | INDICATION, &rand::random::<[u8; 12]>()).attr(A_PEER, &x).attr(A_DATA, &buf[..n]).finish(None),
                        None => continue,
                    },
                };
                let _ = client_sock.send_to(&out, client).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 地址异或往返() {
        let a: SocketAddr = "1.62.54.27:4140".parse().unwrap();
        assert_eq!(unxor(&xor_addr(a).unwrap()), Some(a));
    }

    #[test]
    fn 报文的校验自己能验过() {
        let key = auth_key(&credential("k"));
        let raw = Builder::new(ALLOCATE | SUCCESS, &[7; 12]).attr(A_LIFETIME, &600u32.to_be_bytes()).attr(A_USERNAME, USER.as_bytes()).finish(Some(&key));
        let m = parse(&raw).unwrap();
        assert!(m.verify(&key));
        assert!(!m.verify(&auth_key("别的口令")));
        assert_eq!(m.attr(A_USERNAME), Some(USER.as_bytes()));
        // 改一个字节就验不过
        let mut bad = raw.clone();
        bad[21] ^= 1;
        assert!(!parse(&bad).unwrap().verify(&key));
    }

    /// RFC 5769 2.4 的官方样例：长期凭据的请求，用户名 “マトリックス”、口令 “TheMatrIX”、域 “example.org”
    #[test]
    fn 校验算法和标准样例一致() {
        let raw: Vec<u8> = [
            "000100602112a44278ad3433c6ad72c029da412e",
            "00060012e3839ee38388e383aae38383e382afe382b90000",
            "0015001c662f2f3439396b39353464364f4c33346f4c39465354767936347341",
            "0014000b6578616d706c652e6f726700",
            "00080014f67024656dd64a3e02b8e0712e85c9a28ca89666",
        ]
        .concat()
        .as_bytes()
        .chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
        .collect();
        let key = Md5::digest("マトリックス:example.org:TheMatrIX".as_bytes()).to_vec();
        assert!(parse(&raw).unwrap().verify(&key));
    }
}
