//! 组网开放网段时的用户态 NAT（协议 9.6）：组网对端发来、目的地址在本机开放网段里的包，不交给系统转发，
//! 而是在程序里“替它去连”——TCP 在这里终结（smoltcp），再用普通套接字连真正的目标；UDP 按（源，目的）
//! 各开一个普通 UDP 套接字；ping 用系统的 ICMP 接口（只有 Windows 有，见 `ping`）。回来的数据拼成
//! “目标主机 → 对端虚拟 IP”的 IP 包交回组网。
//!
//! 为什么不让系统转发：Windows 上要打开全局的 IP 路由（注册表 IPEnableRouter）再配 NAT（只有 Hyper-V 的
//! WinNAT 或 ICS，都改系统全局设置、和别的软件打架）。这里的办法只用普通套接字，目标看到的来源是本机的
//! 内网地址，等于源地址伪装；本机防火墙对出站连接照常生效；关掉开放网段 = 丢掉这个对象，什么也不留下。
//! Linux 默认走系统转发（mesh_linux.rs），iptables 不可用时也退回这里。macOS 也用这里（mesh_mac.rs）。
//!
//! 不认的包（IP 分片、别的协议、ping 以外的 ICMP）直接丢；目的地址是本机自己（任一网卡的地址）的也丢——
//! 替对端连本机等于从本机内部进来，绕过了本机防火墙对外来连接的限制。日志里不记内容，只记个数。
use crate::mesh::Tun;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpListenEndpoint};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, Semaphore};

/// 同时转着的 TCP 连接、正在连的、UDP 流的上限：超了的新连接直接不理（TCP 那头会重试 / 超时）
const MAX_TCP: usize = 512;
const MAX_PENDING: usize = 128;
const MAX_UDP: usize = 512;
const MAX_PING: usize = 32;
/// 每个对端（按源地址）最多占这么多：一台设备占不满整个 NAT
const PEER_TCP: usize = 128;
const PEER_PENDING: usize = 32;
const PEER_UDP: usize = 128;
/// 连目标最多等这么久，连不上回 RST
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// UDP 流这么久没动静就关
const UDP_IDLE: Duration = Duration::from_secs(120);
/// TCP 每个连接两头各自的缓冲
const TCP_BUF: usize = 64 * 1024;
const CHUNK: usize = 16 * 1024;
/// 目标发来、还没塞进 smoltcp 的数据块上限（每块最多 CHUNK）：控制端那头收得慢时，目标那头跟着慢下来
const AHEAD: usize = 4;

/// 往里送包：丢弃时整个 NAT 停掉，所有转着的连接一起断
pub struct Nat {
    tx: mpsc::Sender<Vec<u8>>,
    task: tokio::task::JoinHandle<()>,
}
impl Tun for Nat {
    fn send(&self, pkt: &[u8]) {
        // 忙不过来就丢：这是 IP 层，上层协议会重传
        let _ = self.tx.try_send(pkt.to_vec());
    }
}
impl Drop for Nat {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// 起一个 NAT。`me`：本机的虚拟 IP（只当 smoltcp 自己的地址用，不出现在发出去的包里）；
/// `out`：回给组网的包（源地址是网段里的主机，目的地址是对端的虚拟 IP）
/// `local`：本机各网卡的地址（每 10 秒问一次），发往这些地址的包不替对端连
pub fn start(me: Ipv4Addr, out: mpsc::UnboundedSender<Vec<u8>>, local: Arc<dyn Fn() -> Vec<Ipv4Addr> + Send + Sync>) -> Nat {
    let (tx, rx) = mpsc::channel(1024);
    let task = tokio::spawn(run(me, rx, out, local));
    Nat { tx, task }
}

// ---------- 包的拆和拼 ----------

struct Ip<'a> {
    src: Ipv4Addr,
    dst: Ipv4Addr,
    proto: u8,
    /// IP 头之后的部分
    body: &'a [u8],
}
fn parse(pkt: &[u8]) -> Option<Ip<'_>> {
    if pkt.len() < 20 || pkt[0] >> 4 != 4 {
        return None;
    }
    let ihl = (pkt[0] & 15) as usize * 4;
    let total = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    // 分片（MF 置位或者偏移不为 0）不处理
    let frag = u16::from_be_bytes([pkt[6], pkt[7]]);
    if ihl < 20 || total < ihl || total > pkt.len() || frag & 0x3fff != 0 {
        return None;
    }
    Some(Ip { src: Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]), dst: Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]), proto: pkt[9], body: &pkt[ihl..total] })
}
fn sum(data: &[u8], mut acc: u32) -> u32 {
    let mut i = 0;
    while i + 1 < data.len() {
        acc += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        i += 2;
    }
    if i < data.len() {
        acc += (data[i] as u32) << 8;
    }
    acc
}
fn fold(mut acc: u32) -> u16 {
    while acc >> 16 != 0 {
        acc = (acc & 0xffff) + (acc >> 16);
    }
    !(acc as u16)
}
/// 拼一个 IPv4 包（头 20 字节，不分片，TTL 64）
fn build(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, body: &[u8]) -> Vec<u8> {
    let total = 20 + body.len();
    let mut p = vec![0u8; total];
    p[0] = 0x45;
    p[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    p[6] = 0x40; // DF
    p[8] = 64;
    p[9] = proto;
    p[12..16].copy_from_slice(&src.octets());
    p[16..20].copy_from_slice(&dst.octets());
    let c = fold(sum(&p[..20], 0));
    p[10..12].copy_from_slice(&c.to_be_bytes());
    p[20..].copy_from_slice(body);
    p
}
fn udp_packet(src: SocketAddrV4, dst: SocketAddrV4, payload: &[u8]) -> Vec<u8> {
    let len = 8 + payload.len();
    let mut u = vec![0u8; len];
    u[0..2].copy_from_slice(&src.port().to_be_bytes());
    u[2..4].copy_from_slice(&dst.port().to_be_bytes());
    u[4..6].copy_from_slice(&(len as u16).to_be_bytes());
    u[8..].copy_from_slice(payload);
    // 伪首部 + UDP
    let mut acc = sum(&src.ip().octets(), 0);
    acc = sum(&dst.ip().octets(), acc);
    acc += 17 + len as u32;
    let mut c = fold(sum(&u, acc));
    if c == 0 {
        c = 0xffff;
    }
    u[6..8].copy_from_slice(&c.to_be_bytes());
    build(*src.ip(), *dst.ip(), 17, &u)
}
#[cfg_attr(not(windows), allow(dead_code))]
fn echo_reply(from: Ipv4Addr, to: Ipv4Addr, id_seq: [u8; 4], data: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; 8 + data.len()];
    b[4..8].copy_from_slice(&id_seq);
    b[8..].copy_from_slice(data);
    let c = fold(sum(&b, 0));
    b[2..4].copy_from_slice(&c.to_be_bytes());
    build(from, to, 1, &b)
}

// ---------- smoltcp 用的内存网卡 ----------

#[derive(Default)]
struct Queue {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
}
struct Rx(Vec<u8>);
struct Tx<'a>(&'a mut VecDeque<Vec<u8>>);
impl RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}
impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut b = vec![0u8; len];
        let r = f(&mut b);
        self.0.push_back(b);
        r
    }
}
impl Device for Queue {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;
    fn receive(&mut self, _: smoltcp::time::Instant) -> Option<(Rx, Tx<'_>)> {
        let p = self.rx.pop_front()?;
        Some((Rx(p), Tx(&mut self.tx)))
    }
    fn transmit(&mut self, _: smoltcp::time::Instant) -> Option<Tx<'_>> {
        Some(Tx(&mut self.tx))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ip;
        c.max_transmission_unit = crate::mesh::MTU;
        c
    }
}

// ---------- 主循环 ----------

type Key = (SocketAddrV4, SocketAddrV4);

enum Ev {
    /// 连目标的结果。syn：对端最初的那个 SYN，连上了就交给新建的监听套接字，连不上就交给 smoltcp 回 RST
    Connected { key: Key, syn: Vec<u8>, res: std::io::Result<tokio::net::TcpStream> },
    Data { key: Key, data: Vec<u8> },
    Eof { key: Key },
    /// 目标那头出错（读或写）
    Broken { key: Key },
    /// 往目标写完了一块：队列有了空位，主循环再从 smoltcp 取
    Wrote,
}

struct Conn {
    handle: SocketHandle,
    /// 往目标写：None = 对端那头已经关了写方向（已经给目标发过关闭）
    to_up: Option<mpsc::Sender<Vec<u8>>>,
    /// 目标发来、还没塞进 smoltcp 的
    pending: VecDeque<Vec<u8>>,
    /// 写进去的块数还回去，读目标的任务才能接着读
    credit: Arc<Semaphore>,
    up_eof: bool,
    closing: bool,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}
impl Drop for Conn {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

struct Udp {
    sock: Arc<tokio::net::UdpSocket>,
    /// 最近一次有包（任一方向）：NAT 启动以来的秒数
    last: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Udp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct State {
    t0: Instant,
    out: mpsc::UnboundedSender<Vec<u8>>,
    ev: mpsc::UnboundedSender<Ev>,
    dev: Queue,
    iface: Interface,
    sockets: SocketSet<'static>,
    conns: HashMap<Key, Conn>,
    pending: HashSet<Key>,
    udp: HashMap<Key, Udp>,
    pings: Arc<AtomicUsize>,
    dropped: u64,
    me: Ipv4Addr,
    local: Arc<dyn Fn() -> Vec<Ipv4Addr> + Send + Sync>,
    local_addrs: HashSet<Ipv4Addr>,
    local_at: Option<Instant>,
}

fn now(t0: Instant) -> smoltcp::time::Instant {
    smoltcp::time::Instant::from_millis(t0.elapsed().as_millis() as i64)
}

async fn run(me: Ipv4Addr, mut rx: mpsc::Receiver<Vec<u8>>, out: mpsc::UnboundedSender<Vec<u8>>, local: Arc<dyn Fn() -> Vec<Ipv4Addr> + Send + Sync>) {
    let t0 = Instant::now();
    let mut dev = Queue::default();
    let mut iface = Interface::new(Config::new(HardwareAddress::Ip), &mut dev, now(t0));
    // 目的地址是谁都收（any_ip），条件是有路由指向自己的地址：加一条指向自己的默认路由
    iface.set_any_ip(true);
    iface.update_ip_addrs(|a| {
        let _ = a.push(IpCidr::new(IpAddress::Ipv4(me), 32));
    });
    let _ = iface.routes_mut().add_default_ipv4_route(me);
    let (ev, mut ev_rx) = mpsc::unbounded_channel();
    let mut s = State {
        t0,
        out,
        ev,
        dev,
        iface,
        sockets: SocketSet::new(vec![]),
        conns: HashMap::new(),
        pending: HashSet::new(),
        udp: HashMap::new(),
        pings: Arc::new(AtomicUsize::new(0)),
        dropped: 0,
        me,
        local,
        local_addrs: HashSet::new(),
        local_at: None,
    };
    s.sweep();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        let delay = s.iface.poll_delay(now(t0), &s.sockets).map(|d| Duration::from_millis(d.total_millis())).unwrap_or(Duration::from_secs(1));
        tokio::select! {
            p = rx.recv() => {
                let Some(p) = p else { break };
                s.input(p);
                // 一口气把排着的都收进来再处理
                while let Ok(p) = rx.try_recv() {
                    s.input(p);
                }
            }
            e = ev_rx.recv() => {
                if let Some(e) = e {
                    s.on_ev(e);
                }
            }
            _ = tokio::time::sleep(delay) => {}
            _ = tick.tick() => s.sweep(),
        }
        s.pump();
    }
    log::info!("组网：开放网段的转发已停（转着的 TCP {} 个、UDP {} 个一并断开）", s.conns.len(), s.udp.len());
}

impl State {
    fn secs(&self) -> u64 {
        self.t0.elapsed().as_secs()
    }

    fn input(&mut self, pkt: Vec<u8>) {
        let Some(ip) = parse(&pkt) else {
            self.dropped += 1;
            return;
        };
        if ip.dst == self.me || self.local_addrs.contains(&ip.dst) {
            self.dropped += 1;
            return;
        }
        match ip.proto {
            6 if ip.body.len() >= 20 => {
                let b = ip.body;
                let key = (SocketAddrV4::new(ip.src, u16::from_be_bytes([b[0], b[1]])), SocketAddrV4::new(ip.dst, u16::from_be_bytes([b[2], b[3]])));
                let (syn, ack) = (b[13] & 0x02 != 0, b[13] & 0x10 != 0);
                if self.conns.contains_key(&key) {
                    self.dev.rx.push_back(pkt);
                } else if syn && !ack {
                    // 新连接：先替它连目标，连上了再让 smoltcp 回 SYN-ACK；重发的 SYN 在连的过程中不管
                    if self.pending.contains(&key) || self.pending.len() >= MAX_PENDING || self.conns.len() >= MAX_TCP {
                        return;
                    }
                    let src = ip.src;
                    if self.pending.iter().filter(|k| *k.0.ip() == src).count() >= PEER_PENDING || self.conns.keys().filter(|k| *k.0.ip() == src).count() >= PEER_TCP {
                        return;
                    }
                    self.pending.insert(key);
                    let ev = self.ev.clone();
                    tokio::spawn(async move {
                        let res = match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(key.1)).await {
                            Ok(r) => r,
                            Err(_) => Err(std::io::ErrorKind::TimedOut.into()),
                        };
                        let _ = ev.send(Ev::Connected { key, syn: pkt, res });
                    });
                } else if !self.pending.contains(&key) {
                    // 不认识的连接上的包：交给 smoltcp，它会回 RST
                    self.dev.rx.push_back(pkt);
                }
            }
            17 if ip.body.len() >= 8 => self.udp_out(&ip),
            1 if ip.body.len() >= 8 && ip.body[0] == 8 => self.ping(&ip),
            _ => self.dropped += 1,
        }
    }

    fn udp_out(&mut self, ip: &Ip) {
        let b = ip.body;
        let len = (u16::from_be_bytes([b[4], b[5]]) as usize).clamp(8, b.len());
        let key = (SocketAddrV4::new(ip.src, u16::from_be_bytes([b[0], b[1]])), SocketAddrV4::new(ip.dst, u16::from_be_bytes([b[2], b[3]])));
        let payload = &b[8..len];
        if !self.udp.contains_key(&key) {
            if self.udp.len() >= MAX_UDP || self.udp.keys().filter(|k| k.0.ip() == key.0.ip()).count() >= PEER_UDP {
                return;
            }
            let sock = match std::net::UdpSocket::bind(("0.0.0.0", 0)).and_then(|u| u.connect(key.1).map(|_| u)).and_then(|u| u.set_nonblocking(true).map(|_| u)) {
                Ok(u) => match tokio::net::UdpSocket::from_std(u) {
                    Ok(u) => Arc::new(u),
                    Err(_) => return,
                },
                Err(_) => return,
            };
            let last = Arc::new(AtomicU64::new(self.secs()));
            let (s2, l2, out, t0) = (sock.clone(), last.clone(), self.out.clone(), self.t0);
            let task = tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                loop {
                    let n = match s2.recv(&mut buf).await {
                        Ok(n) => n,
                        // Windows 上发出去的包收到 ICMP 端口不可达后，下一次 recv 报 10054（ConnectionReset）：
                        // 只是那一个包没人收，套接字还能用
                        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset || e.kind() == std::io::ErrorKind::ConnectionRefused => continue,
                        Err(_) => break,
                    };
                    // 回给组网的包不能超过组网的 MTU；大的直接丢（和 MTU 1200 的真网卡一样）
                    if n + 28 > crate::mesh::MTU {
                        continue;
                    }
                    l2.store(t0.elapsed().as_secs(), Ordering::Relaxed);
                    if out.send(udp_packet(key.1, key.0, &buf[..n])).is_err() {
                        break;
                    }
                }
                // 读任务结束：sweep 看到 is_finished 就删表项，下一个包会新开一个套接字
            });
            self.udp.insert(key, Udp { sock, last, task });
        }
        let secs = self.secs();
        if let Some(u) = self.udp.get(&key) {
            u.last.store(secs, Ordering::Relaxed);
            let _ = u.sock.try_send(payload);
        }
    }

    /// ping：Windows 用系统的 IcmpSendEcho（不需要原始套接字）。别的系统上开放网段默认由系统转发，这里不做
    fn ping(&mut self, ip: &Ip) {
        #[cfg(windows)]
        {
            if self.pings.load(Ordering::Relaxed) >= MAX_PING {
                return;
            }
            self.pings.fetch_add(1, Ordering::Relaxed);
            let (src, dst, out, n) = (ip.src, ip.dst, self.out.clone(), self.pings.clone());
            let id_seq = [ip.body[4], ip.body[5], ip.body[6], ip.body[7]];
            let data = ip.body[8..].to_vec();
            tokio::task::spawn_blocking(move || {
                if win_ping(dst, &data) {
                    let _ = out.send(echo_reply(dst, src, id_seq, &data));
                }
                n.fetch_sub(1, Ordering::Relaxed);
            });
        }
        #[cfg(not(windows))]
        {
            let _ = (ip, MAX_PING, &self.pings);
            self.dropped += 1;
        }
    }

    fn on_ev(&mut self, e: Ev) {
        match e {
            Ev::Connected { key, syn, res } => {
                self.pending.remove(&key);
                let up = match res {
                    Ok(up) if self.conns.len() < MAX_TCP => up,
                    _ => {
                        // 连不上（被拒绝、超时）：没有监听的套接字，smoltcp 收到这个 SYN 会回 RST
                        self.dev.rx.push_back(syn);
                        return;
                    }
                };
                // 先把排着的包都处理掉，保证这个 SYN 只会落到马上新建的这个监听套接字上
                self.poll();
                let mut sock = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; TCP_BUF]), tcp::SocketBuffer::new(vec![0; TCP_BUF]));
                sock.set_nagle_enabled(false);
                sock.set_keep_alive(Some(smoltcp::time::Duration::from_secs(60)));
                sock.set_timeout(Some(smoltcp::time::Duration::from_secs(180)));
                if sock.listen(IpListenEndpoint { addr: Some(IpAddress::Ipv4(*key.1.ip())), port: key.1.port() }).is_err() {
                    return;
                }
                let handle = self.sockets.add(sock);
                self.dev.rx.push_back(syn);
                self.poll();
                if self.sockets.get::<tcp::Socket>(handle).is_listening() {
                    self.sockets.remove(handle);
                    return;
                }
                let _ = up.set_nodelay(true);
                let (mut r, mut w) = up.into_split();
                let credit = Arc::new(Semaphore::new(AHEAD));
                let (to_up, mut from_nat) = mpsc::channel::<Vec<u8>>(4);
                let (ev, ev2, cr) = (self.ev.clone(), self.ev.clone(), credit.clone());
                let reader = tokio::spawn(async move {
                    let mut buf = vec![0u8; CHUNK];
                    loop {
                        let Ok(p) = cr.acquire().await else { break };
                        p.forget();
                        match r.read(&mut buf).await {
                            Ok(0) => {
                                let _ = ev.send(Ev::Eof { key });
                                break;
                            }
                            Ok(n) => {
                                if ev.send(Ev::Data { key, data: buf[..n].to_vec() }).is_err() {
                                    break;
                                }
                            }
                            Err(_) => {
                                let _ = ev.send(Ev::Broken { key });
                                break;
                            }
                        }
                    }
                });
                let writer = tokio::spawn(async move {
                    while let Some(d) = from_nat.recv().await {
                        if w.write_all(&d).await.is_err() {
                            let _ = ev2.send(Ev::Broken { key });
                            return;
                        }
                        let _ = ev2.send(Ev::Wrote);
                    }
                    // 对端关了写方向：也关掉往目标的写方向（半关闭），读的那头照常
                    let _ = w.shutdown().await;
                });
                self.conns.insert(key, Conn { handle, to_up: Some(to_up), pending: VecDeque::new(), credit, up_eof: false, closing: false, tasks: vec![reader, writer] });
            }
            Ev::Data { key, data } => {
                if let Some(c) = self.conns.get_mut(&key) {
                    c.pending.push_back(data);
                }
            }
            Ev::Eof { key } => {
                if let Some(c) = self.conns.get_mut(&key) {
                    c.up_eof = true;
                }
            }
            Ev::Broken { key } => {
                if let Some(c) = self.conns.get(&key) {
                    self.sockets.get_mut::<tcp::Socket>(c.handle).abort();
                }
            }
            // 什么也不用做：处理完事件后的 pump 会接着从 smoltcp 取数据
            Ev::Wrote => {}
        }
    }

    fn poll(&mut self) {
        let t = now(self.t0);
        self.iface.poll(t, &mut self.dev, &mut self.sockets);
        for p in self.dev.tx.drain(..) {
            let _ = self.out.send(p);
        }
    }

    /// 收发都推一把：smoltcp 收到的数据交给目标，目标来的数据塞进 smoltcp；关掉已经结束的连接
    fn pump(&mut self) {
        self.poll();
        let mut gone = Vec::new();
        let mut buf = vec![0u8; CHUNK];
        for (key, c) in self.conns.iter_mut() {
            let sock = self.sockets.get_mut::<tcp::Socket>(c.handle);
            // 对端 → 目标：目标那头的队列有空位才从 smoltcp 取（取慢了 smoltcp 的接收窗口就会关小）
            while sock.can_recv() {
                let Some(tx) = &c.to_up else { break };
                let Ok(permit) = tx.try_reserve() else { break };
                match sock.recv_slice(&mut buf) {
                    Ok(n) if n > 0 => permit.send(buf[..n].to_vec()),
                    _ => break,
                }
            }
            if !sock.may_recv() && !sock.can_recv() && c.to_up.is_some() && sock.state() != tcp::State::SynReceived {
                c.to_up = None;
            }
            // 目标 → 对端
            while let Some(front) = c.pending.front_mut() {
                match sock.send_slice(front) {
                    Ok(n) if n == front.len() => {
                        c.pending.pop_front();
                        c.credit.add_permits(1);
                    }
                    Ok(n) => {
                        front.drain(..n);
                        break;
                    }
                    Err(_) => {
                        // 发不了了（对端已经关了）：后面的都扔掉
                        c.pending.clear();
                        break;
                    }
                }
            }
            if c.up_eof && c.pending.is_empty() && !c.closing {
                c.closing = true;
                sock.close();
            }
            if matches!(sock.state(), tcp::State::Closed | tcp::State::TimeWait) {
                gone.push(*key);
            }
        }
        for key in gone {
            if let Some(c) = self.conns.remove(&key) {
                self.sockets.remove(c.handle);
            }
        }
        // 上面塞进去的数据、关闭，再推一次发出去
        self.poll();
    }

    fn sweep(&mut self) {
        let secs = self.secs();
        self.udp.retain(|_, u| !u.task.is_finished() && secs.saturating_sub(u.last.load(Ordering::Relaxed)) < UDP_IDLE.as_secs());
        if self.local_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
            self.local_at = Some(Instant::now());
            self.local_addrs = (self.local)().into_iter().collect();
        }
    }
}

#[cfg(windows)]
fn win_ping(dst: Ipv4Addr, data: &[u8]) -> bool {
    use windows::Win32::NetworkManagement::IpHelper::{IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho, ICMP_ECHO_REPLY};
    let Ok(h) = (unsafe { IcmpCreateFile() }) else { return false };
    let mut reply = vec![0u8; std::mem::size_of::<ICMP_ECHO_REPLY>() + data.len() + 8 + 64];
    let n = unsafe {
        IcmpSendEcho(h, u32::from_ne_bytes(dst.octets()), data.as_ptr() as *const _, data.len() as u16, None, reply.as_mut_ptr() as *mut _, reply.len() as u32, 3000)
    };
    let ok = n > 0 && unsafe { (*(reply.as_ptr() as *const ICMP_ECHO_REPLY)).Status } == 0;
    unsafe {
        let _ = IcmpCloseHandle(h);
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 扮组网对端：另一个 smoltcp 接口，地址 10.126.0.3，发出的包进 NAT，NAT 回的包进它
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tcp_and_udp_through_nat() {
        // 目标：本机上的 TCP 回声服务和 UDP 回声服务
        let tl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tport = tl.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = tl.accept().await {
                tokio::spawn(async move {
                    let mut b = vec![0u8; 4096];
                    while let Ok(n) = s.read(&mut b).await {
                        if n == 0 {
                            break;
                        }
                        let _ = s.write_all(&b[..n]).await;
                    }
                });
            }
        });
        let us = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let uport = us.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut b = [0u8; 2048];
            while let Ok((n, a)) = us.recv_from(&mut b).await {
                let _ = us.send_to(&b[..n], a).await;
            }
        });

        let me = Ipv4Addr::new(10, 126, 0, 2);
        let peer = Ipv4Addr::new(10, 126, 0, 3);
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let nat = start(me, out_tx, Arc::new(Vec::new));

        // UDP：手拼一个包
        nat.send(&udp_packet(SocketAddrV4::new(peer, 5555), SocketAddrV4::new(Ipv4Addr::LOCALHOST, uport), b"hello"));
        let back = tokio::time::timeout(Duration::from_secs(5), out_rx.recv()).await.unwrap().unwrap();
        let ip = parse(&back).unwrap();
        assert_eq!((ip.src, ip.dst, ip.proto), (Ipv4Addr::LOCALHOST, peer, 17));
        assert_eq!(&ip.body[8..], b"hello");
        assert_eq!(u16::from_be_bytes([ip.body[0], ip.body[1]]), uport);
        assert_eq!(fold(sum(&back[..20], 0)), 0, "IP 头校验和不对");

        // TCP：对端用 smoltcp 连 127.0.0.1:tport，发 100 KB，收回来的要一样
        let t0 = Instant::now();
        let mut dev = Queue::default();
        let mut iface = Interface::new(Config::new(HardwareAddress::Ip), &mut dev, now(t0));
        iface.update_ip_addrs(|a| {
            let _ = a.push(IpCidr::new(IpAddress::Ipv4(peer), 16));
        });
        let _ = iface.routes_mut().add_default_ipv4_route(peer);
        let mut set = SocketSet::new(vec![]);
        let mut sock = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 65536]), tcp::SocketBuffer::new(vec![0; 65536]));
        sock.connect(iface.context(), (IpAddress::Ipv4(Ipv4Addr::LOCALHOST), tport), 40000).unwrap();
        let h = set.add(sock);
        let data: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let (mut sent, mut got) = (0usize, Vec::new());
        let deadline = Instant::now() + Duration::from_secs(20);
        while got.len() < data.len() {
            assert!(Instant::now() < deadline, "TCP 没转完：发了 {sent}，收回 {}", got.len());
            iface.poll(now(t0), &mut dev, &mut set);
            for p in dev.tx.drain(..) {
                nat.send(&p);
            }
            let s = set.get_mut::<tcp::Socket>(h);
            if s.can_send() && sent < data.len() {
                sent += s.send_slice(&data[sent..]).unwrap();
            }
            while s.can_recv() {
                let mut b = [0u8; 8192];
                let n = s.recv_slice(&mut b).unwrap();
                got.extend_from_slice(&b[..n]);
            }
            iface.poll(now(t0), &mut dev, &mut set);
            for p in dev.tx.drain(..) {
                nat.send(&p);
            }
            if let Ok(Some(p)) = tokio::time::timeout(Duration::from_millis(20), out_rx.recv()).await {
                dev.rx.push_back(p);
                while let Ok(p) = out_rx.try_recv() {
                    dev.rx.push_back(p);
                }
            }
        }
        assert!(got == data, "收回来的数据不一样");

        // 连一个没人听的端口：收到 RST
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dport = dead.local_addr().unwrap().port();
        drop(dead);
        let mut sock = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 1024]), tcp::SocketBuffer::new(vec![0; 1024]));
        sock.connect(iface.context(), (IpAddress::Ipv4(Ipv4Addr::LOCALHOST), dport), 40001).unwrap();
        let h2 = set.add(sock);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "连不存在的端口没有收到 RST");
            iface.poll(now(t0), &mut dev, &mut set);
            for p in dev.tx.drain(..) {
                nat.send(&p);
            }
            if set.get::<tcp::Socket>(h2).state() == tcp::State::Closed {
                break;
            }
            if let Ok(Some(p)) = tokio::time::timeout(Duration::from_millis(20), out_rx.recv()).await {
                dev.rx.push_back(p);
            }
        }
    }

    /// 目的地址是本机网卡地址的包不替对端连
    #[tokio::test]
    async fn refuses_local_addresses() {
        let us = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let uport = us.local_addr().unwrap().port();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let nat = start(Ipv4Addr::new(10, 126, 0, 2), out_tx, Arc::new(|| vec![Ipv4Addr::LOCALHOST]));
        tokio::time::sleep(Duration::from_millis(50)).await;
        nat.send(&udp_packet(SocketAddrV4::new(Ipv4Addr::new(10, 126, 0, 3), 5555), SocketAddrV4::new(Ipv4Addr::LOCALHOST, uport), b"hi"));
        let mut b = [0u8; 16];
        assert!(tokio::time::timeout(Duration::from_millis(500), us.recv_from(&mut b)).await.is_err(), "本机地址的包被转出去了");
        assert!(out_rx.try_recv().is_err());
    }

    #[test]
    fn packets() {
        // 分片的不认
        let mut p = udp_packet(SocketAddrV4::new(Ipv4Addr::new(10, 126, 0, 3), 1), SocketAddrV4::new(Ipv4Addr::new(192, 168, 3, 5), 53), b"x");
        assert!(parse(&p).is_some());
        p[6] |= 0x20;
        assert!(parse(&p).is_none());
        let r = echo_reply(Ipv4Addr::new(192, 168, 3, 5), Ipv4Addr::new(10, 126, 0, 3), [0, 1, 0, 2], b"abc");
        let ip = parse(&r).unwrap();
        assert_eq!((ip.proto, ip.body[0]), (1, 0));
        assert_eq!(fold(sum(ip.body, 0)), 0);
    }
}
