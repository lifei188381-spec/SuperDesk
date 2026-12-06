//! 隧道的多路复用：在一条可靠有序的通道（WebRTC 数据通道，或经服务器中继的 WebSocket）上跑很多条 TCP 连接。
//!
//! 帧格式：4 字节流编号（大端）+ 1 字节类型 + 内容。
//! 流量控制：每条流有一个发送额度（窗口），发数据扣额度，对端把数据真正写进 TCP 之后再把额度还回来。
//! 这样某条连接的接收方慢了，只会让这一条的发送方停下来，不会把别的连接或整条通道的内存撑爆。
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch, Semaphore};

/// 这个进程里所有隧道通道上、当前开着的连接总数。被控端用它判断“隧道是不是正有人在用”：
/// 有的话自动升级先等一等（升级要重启被控端，会把这些连接全部掐断）
pub static STREAMS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub type Frame = Vec<u8>;

const OPEN: u8 = 1; // 控制端 → 被控端：请连接 “主机:端口”
const OPEN_OK: u8 = 2;
const OPEN_ERR: u8 = 3; // 内容是失败原因
const DATA: u8 = 4;
const CLOSE: u8 = 5; // 这条流彻底结束
const WINDOW: u8 = 6; // 归还发送额度（4 字节）
const EOF: u8 = 7; // 我这边不再发数据了（对应 TCP 的半关闭）

const WINDOW_SIZE: usize = 512 * 1024;
const CHUNK: usize = 16 * 1024; // 数据通道单条消息不宜太大

enum Item {
    Data(Vec<u8>),
    Eof,
}

struct Entry {
    data: mpsc::UnboundedSender<Item>,
    credit: Arc<Semaphore>,
    open: Option<oneshot::Sender<Result<(), String>>>,
    _cancel: watch::Sender<bool>, // 条目被移除时一起丢弃，流的两个方向据此收工
}

pub struct Mux {
    out: mpsc::Sender<Frame>,
    streams: Mutex<HashMap<u32, Entry>>,
    next: AtomicU32,
    closed: AtomicBool,
    /// 本机 → 对端 / 对端 → 本机 的累计字节数
    pub sent: AtomicU64,
    pub received: AtomicU64,
    pub active: AtomicU32,
    /// shutdown() 时置真：维持这条通道的任务据此把底层连接真正关掉（否则只是不再用它，连接还挂着）
    stop: watch::Sender<bool>,
    /// 被控端一侧：这条通道是谁开的（显示在“经由本机的端口隧道”里）
    origin: Mutex<String>,
}

// ---------------- 经由本机的端口隧道（被控端一侧的记录，给界面看） ----------------

/// 一条经本机转出去的连接：谁、连到哪、什么时候开始、各方向多少字节
pub struct Flow {
    from: String,
    target: String,
    since: u64,
    up: AtomicU64,
    down: AtomicU64,
}

struct FlowLog {
    next: u64,
    active: Vec<(u64, Arc<Flow>)>,
    /// 最近结束的（最多 30 条）：(编号, 记录, 结束时间)
    ended: std::collections::VecDeque<(u64, Arc<Flow>, u64)>,
    /// 开着的隧道通道：(编号, 谁, 走什么路, 开始时间)
    links: Vec<(u64, String, String, u64)>,
}

static FLOWS: Mutex<FlowLog> = Mutex::new(FlowLog { next: 1, active: Vec::new(), ended: std::collections::VecDeque::new(), links: Vec::new() });
static FLOW_WRITER: AtomicBool = AtomicBool::new(false);

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn flows_path() -> std::path::PathBuf {
    crate::config::path().with_file_name("tunnels-in.json")
}

/// 写给界面看的文件：当前开着的隧道通道、正在转发的连接（含流量）、最近结束的连接
fn write_flows() {
    let g = FLOWS.lock().unwrap();
    let flow = |id: &u64, f: &Flow| json!({ "id": id, "from": f.from, "target": f.target, "since": f.since, "up": f.up.load(Ordering::Relaxed), "down": f.down.load(Ordering::Relaxed) });
    let v = json!({
        "ts": now_ms(),
        "links": g.links.iter().map(|(id, from, via, since)| json!({ "id": id, "from": from, "via": via, "since": since })).collect::<Vec<_>>(),
        "active": g.active.iter().map(|(id, f)| flow(id, f)).collect::<Vec<_>>(),
        "ended": g.ended.iter().rev().map(|(id, f, end)| { let mut x = flow(id, f); x["end"] = json!(end); x }).collect::<Vec<_>>(),
    });
    drop(g);
    let _ = std::fs::write(flows_path(), v.to_string());
}

/// 有连接在转发时每 2 秒刷新一次流量；没有了就停
fn ensure_flow_writer() {
    if FLOW_WRITER.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new().name("tunnel-flows".into()).spawn(|| loop {
        std::thread::sleep(Duration::from_secs(2));
        write_flows();
        let idle = {
            let g = FLOWS.lock().unwrap();
            g.active.is_empty()
        };
        if idle {
            FLOW_WRITER.store(false, Ordering::SeqCst);
            return;
        }
    });
}

/// 被控端：登记一条开着的隧道通道（谁、走什么路），返回的守卫丢弃时注销
pub fn track_link(from: &str, via: &str) -> LinkTrack {
    let id = {
        let mut g = FLOWS.lock().unwrap();
        let id = g.next;
        g.next += 1;
        g.links.push((id, from.to_string(), via.to_string(), now_ms()));
        id
    };
    write_flows();
    LinkTrack(id)
}

pub struct LinkTrack(u64);
impl Drop for LinkTrack {
    fn drop(&mut self) {
        FLOWS.lock().unwrap().links.retain(|l| l.0 != self.0);
        write_flows();
    }
}

struct FlowGuard(u64, Arc<Flow>);
impl Drop for FlowGuard {
    fn drop(&mut self) {
        let mut g = FLOWS.lock().unwrap();
        g.active.retain(|f| f.0 != self.0);
        g.ended.push_back((self.0, self.1.clone(), now_ms()));
        while g.ended.len() > 30 {
            g.ended.pop_front();
        }
        drop(g);
        write_flows();
    }
}

fn start_flow(from: &str, target: &str) -> FlowGuard {
    let f = Arc::new(Flow { from: from.to_string(), target: target.to_string(), since: now_ms(), up: AtomicU64::new(0), down: AtomicU64::new(0) });
    let id = {
        let mut g = FLOWS.lock().unwrap();
        let id = g.next;
        g.next += 1;
        g.active.push((id, f.clone()));
        id
    };
    log::info!("隧道：{from} 经本机连接 {target}");
    write_flows();
    ensure_flow_writer();
    FlowGuard(id, f)
}

fn frame(id: u32, typ: u8, payload: &[u8]) -> Frame {
    let mut f = Vec::with_capacity(5 + payload.len());
    f.extend_from_slice(&id.to_be_bytes());
    f.push(typ);
    f.extend_from_slice(payload);
    f
}

/// 一条已经建立的流在本端的把手：交给 `pump` 去和一条 TCP 连接对接
pub struct MuxStream {
    id: u32,
    data: mpsc::UnboundedReceiver<Item>,
    credit: Arc<Semaphore>,
    cancel: watch::Receiver<bool>,
}

impl Mux {
    pub fn new(out: mpsc::Sender<Frame>) -> Arc<Self> {
        Arc::new(Self {
            out,
            streams: Mutex::default(),
            next: AtomicU32::new(1),
            closed: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            active: AtomicU32::new(0),
            stop: watch::channel(false).0,
            origin: Mutex::new(String::new()),
        })
    }

    /// 被控端：记下这条通道是谁开的
    pub fn set_origin(&self, who: &str) {
        *self.origin.lock().unwrap() = who.to_string();
    }

    /// 等到这条通道被 shutdown()。维持底层连接的任务和 run() 一起 select 它
    pub async fn stopped(&self) {
        let mut rx = self.stop.subscribe();
        let _ = rx.wait_for(|v| *v).await;
    }

    /// 立刻结束所有流（授权到期、会话被取消时用）
    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.streams.lock().unwrap().clear();
        let _ = self.stop.send_replace(true);
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed) || self.out.is_closed()
    }

    fn register(&self, id: u32, open: Option<oneshot::Sender<Result<(), String>>>) -> MuxStream {
        let (data_tx, data_rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let credit = Arc::new(Semaphore::new(WINDOW_SIZE));
        self.streams.lock().unwrap().insert(id, Entry { data: data_tx, credit: credit.clone(), open, _cancel: cancel_tx });
        MuxStream { id, data: data_rx, credit, cancel: cancel_rx }
    }

    fn remove(&self, id: u32) -> bool {
        self.streams.lock().unwrap().remove(&id).is_some()
    }

    /// 处理对端发来的帧，直到通道断开。`accept` 为真时响应对端的“打开”请求（被控端一侧）
    pub async fn run(self: Arc<Self>, mut rx: mpsc::Receiver<Frame>, accept: bool) {
        while let Some(f) = rx.recv().await {
            if f.len() < 5 {
                continue;
            }
            let id = u32::from_be_bytes([f[0], f[1], f[2], f[3]]);
            let payload = &f[5..];
            match f[4] {
                OPEN if accept => {
                    let target = String::from_utf8_lossy(payload).to_string();
                    let stream = self.register(id, None);
                    let me = self.clone();
                    tokio::spawn(async move {
                        match tokio::time::timeout(Duration::from_secs(8), TcpStream::connect(&target)).await {
                            Ok(Ok(tcp)) => {
                                let _ = me.out.send(frame(id, OPEN_OK, &[])).await;
                                let who = me.origin.lock().unwrap().clone();
                                let guard = start_flow(if who.is_empty() { "未知" } else { &who }, &target);
                                me.pump_counted(stream, tcp, Some(guard.1.clone())).await;
                                drop(guard);
                            }
                            other => {
                                let why = match other {
                                    Ok(Err(e)) => e.to_string(),
                                    _ => "连接超时".into(),
                                };
                                log::debug!("隧道：连接 {target} 失败：{why}");
                                me.remove(id);
                                let _ = me.out.send(frame(id, OPEN_ERR, why.as_bytes())).await;
                            }
                        }
                    });
                }
                OPEN_OK | OPEN_ERR => {
                    let waiter = self.streams.lock().unwrap().get_mut(&id).and_then(|e| e.open.take());
                    if let Some(w) = waiter {
                        let _ = w.send(if f[4] == OPEN_OK { Ok(()) } else { Err(String::from_utf8_lossy(payload).to_string()) });
                    }
                    if f[4] == OPEN_ERR {
                        self.remove(id);
                    }
                }
                DATA => {
                    if let Some(e) = self.streams.lock().unwrap().get(&id) {
                        let _ = e.data.send(Item::Data(payload.to_vec()));
                    }
                }
                EOF => {
                    if let Some(e) = self.streams.lock().unwrap().get(&id) {
                        let _ = e.data.send(Item::Eof);
                    }
                }
                WINDOW if payload.len() == 4 => {
                    if let Some(e) = self.streams.lock().unwrap().get(&id) {
                        e.credit.add_permits(u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize);
                    }
                }
                CLOSE => {
                    self.remove(id);
                }
                _ => {}
            }
        }
        // 通道断了：所有流一起结束
        self.closed.store(true, Ordering::Relaxed);
        self.streams.lock().unwrap().clear();
    }

    /// 控制端一侧：请对端连接 `target`（“主机:端口”），成功后返回流
    pub async fn open(self: &Arc<Self>, target: &str) -> Result<MuxStream, String> {
        if self.is_closed() {
            return Err("隧道通道已断开".into());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let stream = self.register(id, Some(tx));
        if self.out.send(frame(id, OPEN, target.as_bytes())).await.is_err() {
            self.remove(id);
            return Err("隧道通道已断开".into());
        }
        match tokio::time::timeout(Duration::from_secs(12), rx).await {
            Ok(Ok(Ok(()))) => Ok(stream),
            Ok(Ok(Err(e))) => Err(format!("对端连不上 {target}：{e}")),
            _ => {
                self.remove(id);
                let _ = self.out.send(frame(id, CLOSE, &[])).await;
                // 对端自己连目标最多等 8 秒，连不上也会回一句失败。12 秒什么都没回，只能是这条通道已经死了
                // （比如空闲太久被路由器掐掉，两头都还以为连着）：整条关掉，下一次连接会重新建立
                self.shutdown();
                Err(format!("隧道通道没有回应（连接 {target} 时），已断开，请重试"))
            }
        }
    }

    /// 把一条流和一条 TCP 连接对接，直到任意一方结束
    pub async fn pump(self: &Arc<Self>, stream: MuxStream, tcp: TcpStream) {
        self.pump_counted(stream, tcp, None).await
    }

    /// 同 `pump`，另外把这条连接的流量记到 `flow` 上（被控端一侧，给“经由本机的端口隧道”看）
    async fn pump_counted(self: &Arc<Self>, stream: MuxStream, tcp: TcpStream, flow: Option<Arc<Flow>>) {
        let _ = tcp.set_nodelay(true);
        let MuxStream { id, mut data, credit, cancel } = stream;
        let (mut rd, mut wr) = tcp.into_split();
        // 计数用“守卫”来减：这个任务不管是正常跑完还是半路被取消（通道断了、会话被结束），都会减回去。
        // 以前是在函数末尾手动减的，半路被取消就漏减，“隧道上还有连接”会一直是真的，自动升级被无限期推迟
        struct Counted<'a>(&'a AtomicU32);
        impl Drop for Counted<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
                STREAMS.fetch_sub(1, Ordering::Relaxed);
            }
        }
        self.active.fetch_add(1, Ordering::Relaxed);
        STREAMS.fetch_add(1, Ordering::Relaxed);
        let _counted = Counted(&self.active);

        // TCP → 通道
        let mut c1 = cancel.clone();
        let up = async {
            let mut buf = vec![0u8; CHUNK];
            loop {
                let n = tokio::select! {
                    r = rd.read(&mut buf) => match r { Ok(0) => break true, Ok(n) => n, Err(_) => break false },
                    _ = c1.changed() => break false,
                };
                // 等对端还回额度
                let permit = tokio::select! {
                    p = credit.acquire_many(n as u32) => p,
                    _ = c1.changed() => break false,
                };
                match permit {
                    Ok(p) => p.forget(),
                    Err(_) => break false,
                }
                if self.out.send(frame(id, DATA, &buf[..n])).await.is_err() {
                    break false;
                }
                self.sent.fetch_add(n as u64, Ordering::Relaxed);
                if let Some(f) = &flow {
                    f.down.fetch_add(n as u64, Ordering::Relaxed);
                }
            }
        };
        // 通道 → TCP
        let mut c2 = cancel.clone();
        let down = async {
            let mut pending = 0usize;
            loop {
                let item = tokio::select! {
                    i = data.recv() => i,
                    _ = c2.changed() => None,
                };
                match item {
                    Some(Item::Data(d)) => {
                        if wr.write_all(&d).await.is_err() {
                            break false;
                        }
                        self.received.fetch_add(d.len() as u64, Ordering::Relaxed);
                        if let Some(f) = &flow {
                            f.up.fetch_add(d.len() as u64, Ordering::Relaxed);
                        }
                        pending += d.len();
                        if pending >= 64 * 1024 {
                            let _ = self.out.send(frame(id, WINDOW, &(pending as u32).to_be_bytes())).await;
                            pending = 0;
                        }
                    }
                    Some(Item::Eof) => {
                        let _ = wr.shutdown().await;
                        break true;
                    }
                    None => break false,
                }
            }
        };
        // 一个方向正常读完（半关闭）时另一个方向继续；任何一方出错则整条流结束
        tokio::pin!(up, down);
        let (mut up_done, mut down_done) = (false, false);
        while !(up_done && down_done) {
            tokio::select! {
                clean = &mut up, if !up_done => {
                    up_done = true;
                    if !clean { break; }
                    let _ = self.out.send(frame(id, EOF, &[])).await;
                }
                clean = &mut down, if !down_done => {
                    down_done = true;
                    if !clean { break; }
                }
            }
        }
        if self.remove(id) {
            let _ = self.out.send(frame(id, CLOSE, &[])).await;
        }
    }
}

// ---------------- 通道适配 ----------------

use bytes::BytesMut;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;
use webrtc::data_channel::{DataChannel, DataChannelEvent};

/// 通道的收发任务。持有它期间通道有效；丢弃时两个任务立刻停止，底层连接随之关闭。
/// 这样上层的会话不管是正常结束还是被中途取消（比如授权到期），都不会留下还在偷偷转发的任务
pub struct LinkGuard(Vec<tokio::task::JoinHandle<()>>);
impl Drop for LinkGuard {
    fn drop(&mut self) {
        for t in &self.0 {
            t.abort();
        }
    }
}

/// 把 WebRTC 数据通道包成一对帧通道。第三个返回值在通道真正打开时触发
pub fn link_dc(dc: Arc<dyn DataChannel>) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>, oneshot::Receiver<()>, LinkGuard) {
    let (out_tx, mut out_rx) = mpsc::channel::<Frame>(64);
    let (in_tx, in_rx) = mpsc::channel::<Frame>(256);
    let (open_tx, open_rx) = oneshot::channel();
    let dc2 = dc.clone();
    let writer = tokio::spawn(async move {
        while let Some(f) = out_rx.recv().await {
            // 发送缓冲满了就等，背压一路传回到读 TCP 的那一头
            if dc2.writable().await.is_err() || dc2.send(BytesMut::from(&f[..])).await.is_err() {
                break;
            }
        }
    });
    let w2 = writer.abort_handle();
    let reader = tokio::spawn(async move {
        let mut open_tx = Some(open_tx);
        while let Some(ev) = dc.poll().await {
            match ev {
                DataChannelEvent::OnOpen => {
                    if let Some(t) = open_tx.take() {
                        let _ = t.send(());
                    }
                }
                DataChannelEvent::OnMessage(m) if !m.is_string => {
                    if let Some(t) = open_tx.take() {
                        let _ = t.send(());
                    }
                    if in_tx.send(m.data.to_vec()).await.is_err() {
                        break;
                    }
                }
                DataChannelEvent::OnClose => break,
                _ => {}
            }
        }
        w2.abort();
    });
    (out_tx, in_rx, open_rx, LinkGuard(vec![writer, reader]))
}

/// 把一条 WebSocket（经服务器中继）包成一对帧通道
pub fn link_ws<S>(ws: tokio_tungstenite::WebSocketStream<S>) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>, LinkGuard)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::channel::<Frame>(64);
    let (in_tx, in_rx) = mpsc::channel::<Frame>(256);
    let (mut sink, mut stream) = ws.split();
    let writer = tokio::spawn(async move {
        while let Some(f) = out_rx.recv().await {
            if sink.send(Message::Binary(f.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let w2 = writer.abort_handle();
    let reader = tokio::spawn(async move {
        while let Some(Ok(m)) = stream.next().await {
            match m {
                Message::Binary(d) => {
                    if in_tx.send(d.to_vec()).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        w2.abort();
    });
    (out_tx, in_rx, LinkGuard(vec![writer, reader]))
}
