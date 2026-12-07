//! 端口隧道，被控端一侧：控制端要访问这台机器所在内网的某个 “主机:端口” 时，由这里去连。
//! 通道有两种：WebRTC 数据通道（点对点，打不通走 TURN 中继），和经服务器转发的 WebSocket（连 UDP 都不通时的兜底）。
use crate::mux::{self, Mux};
use anyhow::{anyhow, Result};
use rtc::ice::mdns::MulticastDnsMode;
use rtc::peer_connection::configuration::media_engine::MediaEngine;
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::peer_connection::transport::RTCIceCandidateInit;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::mpsc;
use webrtc::data_channel::DataChannel;
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceServer, RTCPeerConnectionIceEvent,
    RTCPeerConnectionState, SettingEngineBuilder,
};

pub struct Handler {
    pub sid: String,
    pub out: mpsc::UnboundedSender<String>,
    pub state: mpsc::UnboundedSender<RTCPeerConnectionState>,
    pub dc: Option<mpsc::UnboundedSender<Arc<dyn DataChannel>>>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(init) = event.candidate.to_json() {
            let _ = self.out.send(json!({ "type": "signal", "sid": self.sid, "data": { "candidate": init } }).to_string());
        }
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let _ = self.state.send(state);
    }
    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        if let Some(tx) = &self.dc {
            let _ = tx.send(dc);
        }
    }
}

/// 会话结束或被取消时的收尾：停掉多路复用、关掉连接。
/// 写成“丢弃时自动执行”，是因为授权到期时会话任务是被直接取消的，走不到函数末尾的清理代码
pub struct SessionGuard {
    pub mux: Arc<Mux>,
    pub pc: Option<Arc<dyn PeerConnection>>,
    pub pump: Option<tokio::task::JoinHandle<()>>,
}
impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.mux.shutdown();
        if let Some(p) = self.pump.take() {
            p.abort();
        }
        if let Some(pc) = self.pc.take() {
            tokio::spawn(async move {
                let _ = pc.close().await;
            });
        }
    }
}

/// 只带数据通道、不带音视频的连接（两端共用）
pub async fn new_pc(ice: Vec<RTCIceServer>, handler: Handler) -> Result<Arc<dyn PeerConnection>> {
    new_pc_with(ice, handler, false).await
}

/// 文件传输用的连接：和隧道一样只有数据通道，但保留服务器中继（它没有“经服务器转发”那条退路，打不了洞时只能靠中继）
pub async fn new_pc_keep_turn(ice: Vec<RTCIceServer>, handler: Handler) -> Result<Arc<dyn PeerConnection>> {
    build_pc(ice, handler, false).await
}

/// `relay_only`：只用中继地址，不用本机地址（自测中继时用，保证数据真的是从中继走的）
pub async fn new_pc_with(ice: Vec<RTCIceServer>, handler: Handler, relay_only: bool) -> Result<Arc<dyn PeerConnection>> {
    // 隧道不用 UDP 中继（TURN）：点对点打不通时有“经服务器转发”这条更稳的退路。
    // 而每次尝试都会在服务器上占住中继端口 10 分钟，隧道反复重连能把那几十个端口占光，连带远控也用不了中继。
    // 例外：桥上的精简中继不在服务器上、不占那些端口，而且借桥上线的设备只有靠它才能打洞，留着
    let ice: Vec<RTCIceServer> =
        ice.into_iter().filter(|s| s.username == crate::bridge_turn::USER || !s.urls.iter().any(|u| u.starts_with("turn"))).collect();
    build_pc(ice, handler, relay_only).await
}

static MDNS_BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 这台电脑开 mDNS 建连接会失败（没有组播路由）：之后都不开
pub fn mdns_broken() -> bool {
    MDNS_BROKEN.load(std::sync::atomic::Ordering::Relaxed)
}
pub fn set_mdns_broken() {
    MDNS_BROKEN.store(true, std::sync::atomic::Ordering::Relaxed);
}

static V6_BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 本机有没有公网 IPv6（2000::/3）：对着一个国内的 IPv6 地址“连接”一个 UDP 套接字（不发包），看系统选了哪个本地地址
pub fn has_global_v6() -> bool {
    let Ok(s) = std::net::UdpSocket::bind("[::]:0") else { return false };
    if s.connect("[2400:3200::1]:53").is_err() {
        return false;
    }
    matches!(s.local_addr().map(|a| a.ip()), Ok(std::net::IpAddr::V6(v)) if (v.segments()[0] & 0xe000) == 0x2000)
}

/// WebRTC 要绑定的本地 UDP 地址。有公网 IPv6 时再绑一组 IPv6（每个 IPv6 网卡地址一个套接字，跳过回环和链路本地）：
/// 家宽 IPv6 大多没有 NAT，只有光猫 / 路由器的状态防火墙，两边同时往对方的 IPv6 地址发包就能打通，
/// IPv4 两边都是对称型 NAT、打不通时多一条直连的路。绑 IPv6 建连接失败过的电脑之后不再绑
pub fn udp_addrs() -> Vec<&'static str> {
    if !V6_BROKEN.load(std::sync::atomic::Ordering::Relaxed) && has_global_v6() {
        vec!["0.0.0.0:0", "[::]:0"]
    } else {
        vec!["0.0.0.0:0"]
    }
}
pub fn set_v6_broken() {
    V6_BROKEN.store(true, std::sync::atomic::Ordering::Relaxed);
}

async fn build_pc(ice: Vec<RTCIceServer>, handler: Handler, relay_only: bool) -> Result<Arc<dyn PeerConnection>> {
    let mdns = if cfg!(target_os = "macos") || mdns_broken() { MulticastDnsMode::Disabled } else { MulticastDnsMode::QueryOnly };
    let handler = Arc::new(handler);
    loop {
        let addrs = udp_addrs();
        let r = PeerConnectionBuilder::new()
            .with_setting_engine(SettingEngineBuilder::new().with_multicast_dns_mode(mdns).build())
            .with_configuration({
                let b = RTCConfigurationBuilder::new().with_ice_servers(ice.clone());
                if relay_only { b.with_ice_transport_policy(rtc::peer_connection::configuration::RTCIceTransportPolicy::Relay).build() } else { b.build() }
            })
            .with_media_engine(MediaEngine::default())
            .with_handler(handler.clone())
            .with_udp_addrs(addrs.clone())
            .with_data_channel_send_buffer_limit(4 * 1024 * 1024)
            .build()
            .await;
        match r {
            Ok(pc) => return Ok(Arc::new(pc)),
            Err(e) if addrs.len() > 1 => {
                log::warn!("绑 IPv6 建连接失败（{e}），之后只用 IPv4");
                set_v6_broken();
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// 对端报来的候选地址是不是代理软件虚拟网卡上的假地址（198.18.0.0/15）。
/// 这种地址只在对方本机有意义，往它发包会发到公网上去，白白引来错误回报，直接忽略
pub fn is_fake_candidate(c: &Value) -> bool {
    c["candidate"].as_str().is_some_and(|s| s.split_whitespace().nth(4).is_some_and(|ip| ip.starts_with("198.18.") || ip.starts_with("198.19.")))
}

/// 对端的候选地址先攒着，等本端打洞真正开始（连接状态变成 Connecting）再交给底层。
/// 在那之前交进去的地址不会被拿去探测——远控会话里实测过，隔着 NAT 的设备因此永远打不通。隧道同理
#[derive(Default)]
pub struct Hold {
    started: bool,
    held: Vec<RTCIceCandidateInit>,
}

impl Hold {
    /// 打洞早就开始了的场合用：来了就直接交
    pub fn started() -> Self {
        Self { started: true, held: Vec::new() }
    }

    /// 打洞开始了：稍等 300 毫秒（让本端自己的地址也收集出来），把攒着的都交出去；之后再来的直接交
    pub fn release(&mut self, pc: &Arc<dyn PeerConnection>) {
        if self.started {
            return;
        }
        self.started = true;
        let (held, pc) = (std::mem::take(&mut self.held), pc.clone());
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            for c in held {
                if let Err(e) = pc.add_ice_candidate(c).await {
                    log::debug!("添加 ICE 候选失败：{e}");
                }
            }
        });
    }
}

/// 处理对端发来的 SDP / ICE 候选
pub async fn apply_signal(pc: &Arc<dyn PeerConnection>, d: &Value, hold: &mut Hold) -> Result<bool> {
    if d["sdp"].is_object() {
        let desc: RTCSessionDescription = serde_json::from_value(d["sdp"].clone())?;
        pc.set_remote_description(desc).await?;
        return Ok(true);
    }
    if d["candidate"].is_object() && !is_fake_candidate(&d["candidate"]) {
        let c: RTCIceCandidateInit = serde_json::from_value(d["candidate"].clone())?;
        if !hold.started {
            hold.held.push(c);
        } else if let Err(e) = pc.add_ice_candidate(c).await {
            log::debug!("添加 ICE 候选失败：{e}");
        }
    }
    Ok(false)
}

/// 点对点隧道会话（被控端发起 offer，和远控会话的角色一致）
pub async fn host_session(
    sid: String,
    from: String,
    guest: bool,
    ticket: bool,
    ice: Vec<RTCIceServer>,
    out: mpsc::UnboundedSender<String>,
    mut signals: mpsc::UnboundedReceiver<Value>,
) {
    let r: Result<()> = async {
        let (state_tx, mut state_rx) = mpsc::unbounded_channel();
        let pc = new_pc(ice, Handler { sid: sid.clone(), out: out.clone(), state: state_tx, dc: None }).await?;
        let dc = pc.create_data_channel("tunnel", None).await?;
        let offer = pc.create_offer(None).await?;
        pc.set_local_description(offer).await?;
        let local = pc.local_description().await.ok_or_else(|| anyhow!("没有本地 SDP"))?;
        out.send(json!({ "type": "signal", "sid": sid, "data": crate::identity::offer_data(&sid, &local) }).to_string())?;

        let (tx, rx, _opened, _link) = mux::link_dc(dc);
        let m = Mux::new(tx);
        m.set_origin(&from);
        let _track = mux::track_link(&from, "点对点");
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
        let m2 = m.clone();
        let pump = tokio::spawn(async move {
            m2.run(rx, true).await;
            let _ = done_tx.send(());
        });
        let _guard = SessionGuard { mux: m, pc: Some(pc.clone()), pump: Some(pump) };
        let mut hold = Hold::default();
        let result = loop {
            tokio::select! {
                d = signals.recv() => {
                    let Some(d) = d else { break Ok(()) };
                    // 带连接描述的才过授权（权限范围里要有“端口隧道”）；地址候选照常交给底层
                    if d["sdp"].is_object() {
                        if let Err(why) = crate::identity::check_answer(&sid, &d, &from, guest, ticket, crate::authz::Scope::TUNNEL) {
                            let _ = out.send(json!({ "type": "signal", "sid": sid, "data": { "denied": why } }).to_string());
                            break Err(anyhow!("{why}"));
                        }
                    }
                    apply_signal(&pc, &d, &mut hold).await?;
                }
                s = state_rx.recv() => match s {
                    Some(RTCPeerConnectionState::Connecting) => hold.release(&pc),
                    Some(RTCPeerConnectionState::Connected) => log::info!("隧道会话 {sid} 已连通"),
                    Some(RTCPeerConnectionState::Failed) | Some(RTCPeerConnectionState::Closed) | None => break Err(anyhow!("连接已断开")),
                    _ => {}
                },
                _ = &mut done_rx => break Ok(()),
            }
        };
        result
    }
    .await;
    match r {
        Ok(()) => log::info!("隧道会话 {sid} 结束"),
        Err(e) => log::info!("隧道会话 {sid} 结束：{e:#}"),
    }
    let _ = out.send(json!({ "type": "end", "sid": sid }).to_string());
}

/// 兜底：回连服务器的 /tunnel，由服务器把我们和控制端对接起来
pub async fn host_relay(server: String, id: String, secret: String, rid: String, from: String) {
    let url = format!("{}/tunnel?rid={rid}&id={id}&secret={secret}", server.trim_end_matches('/'));
    match tokio::time::timeout(std::time::Duration::from_secs(10), tokio_tungstenite::connect_async(&url)).await {
        Ok(Ok((ws, _))) => {
            log::info!("隧道中继 {rid} 已接通");
            let (tx, rx, _link) = mux::link_ws(ws);
            let m = Mux::new(tx);
            m.set_origin(&from);
            let _track = mux::track_link(&from, "经服务器转发");
            let _guard = SessionGuard { mux: m.clone(), pc: None, pump: None };
            m.run(rx, true).await;
            log::info!("隧道中继 {rid} 结束");
        }
        _ => log::warn!("隧道中继 {rid}：回连服务器失败"),
    }
}

/// 自测：用被控端自己的这套连接库，经指定的中继（只走中继）和本机的另一个连接对接，互发 `count` 条消息。
/// 用来验证桥接点上的精简中继和这套库的 TURN 客户端配得上。返回人能看懂的结果
pub async fn turn_selftest(turn_url: String, credential: String, count: usize) -> Result<String> {
    use bytes::BytesMut;
    let (out_a, mut sig_a) = mpsc::unbounded_channel::<String>();
    let (out_b, mut sig_b) = mpsc::unbounded_channel::<String>();
    let (st_a, mut state_a) = mpsc::unbounded_channel();
    let (st_b, mut state_b) = mpsc::unbounded_channel();
    let (dc_tx, mut dc_rx) = mpsc::unbounded_channel();
    let ice = vec![RTCIceServer { urls: vec![turn_url], username: crate::bridge_turn::USER.into(), credential, ..Default::default() }];
    let a = new_pc_with(ice, Handler { sid: "a".into(), out: out_a, state: st_a, dc: None }, true).await?;
    let b = new_pc_with(Vec::new(), Handler { sid: "b".into(), out: out_b, state: st_b, dc: Some(dc_tx) }, false).await?;
    let dc = a.create_data_channel("selftest", None).await?;
    let offer = a.create_offer(None).await?;
    a.set_local_description(offer).await?;
    b.set_remote_description(a.local_description().await.ok_or_else(|| anyhow!("没有本地 SDP"))?).await?;
    let answer = b.create_answer(None).await?;
    b.set_local_description(answer).await?;
    a.set_remote_description(b.local_description().await.ok_or_else(|| anyhow!("没有本地 SDP"))?).await?;
    let (tx_a, mut rx_a, opened, _la) = mux::link_dc(dc);
    let (mut hold_a, mut hold_b) = (Hold::default(), Hold::default());
    let mut cands_a = Vec::new();
    let mut opened = Some(opened);
    let mut echo: Option<(mpsc::Sender<mux::Frame>, mpsc::Receiver<mux::Frame>, mux::LinkGuard)> = None;
    let (mut sent, mut back) = (false, 0usize);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(25);
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return Err(anyhow!("25 秒内没有完成：本端候选 {cands_a:?}，收到回声 {back}/{count}")),
            Some(m) = sig_a.recv() => {
                let d: Value = serde_json::from_str(&m)?;
                if let Some(c) = d["data"]["candidate"]["candidate"].as_str() {
                    cands_a.push(c.split_whitespace().skip(4).take(4).collect::<Vec<_>>().join(" "));
                }
                apply_signal(&b, &d["data"], &mut hold_b).await?;
            }
            Some(m) = sig_b.recv() => {
                let mut d: Value = serde_json::from_str(&m)?;
                // 自测开关：把对面报来的地址的端口改错。这样本端只能靠“对面主动打进中继端口”认出它来，
                // 模拟真实网络里对端实际出口端口和它报的端口不一样的情况
                if std::env::var_os("SUPERDESK_TURN_PRFLX").is_some() {
                    if let Some(c) = d["data"]["candidate"]["candidate"].as_str() {
                        let mut p: Vec<String> = c.split(' ').map(String::from).collect();
                        if p.len() > 5 {
                            p[5] = (p[5].parse::<u32>().unwrap_or(1) % 60000 + 1).to_string();
                            d["data"]["candidate"]["candidate"] = json!(p.join(" "));
                        }
                    }
                }
                apply_signal(&a, &d["data"], &mut hold_a).await?;
            }
            Some(s) = state_a.recv() => if s == RTCPeerConnectionState::Connecting { hold_a.release(&a) },
            Some(s) = state_b.recv() => if s == RTCPeerConnectionState::Connecting { hold_b.release(&b) },
            Some(d) = dc_rx.recv() => {
                let (tx, rx, _o, g) = mux::link_dc(d);
                echo = Some((tx, rx, g));
            }
            // 对面那头：收到什么回什么
            Some(f) = async { echo.as_mut().unwrap().1.recv().await }, if echo.is_some() => {
                let _ = echo.as_ref().unwrap().0.send(f).await;
            }
            r = async { opened.as_mut().unwrap().await }, if opened.is_some() => {
                opened = None;
                r.map_err(|_| anyhow!("数据通道被关闭"))?;
                if !sent {
                    sent = true;
                    let tx = tx_a.clone();
                    tokio::spawn(async move {
                        for i in 0..count {
                            let mut v = BytesMut::from(&[b'x'; 1000][..]);
                            v.extend_from_slice(i.to_string().as_bytes());
                            if tx.send(v.to_vec()).await.is_err() { break; }
                        }
                    });
                }
            }
            Some(_) = rx_a.recv() => {
                back += 1;
                if back >= count {
                    let _ = a.close().await;
                    let _ = b.close().await;
                    return Ok(format!("通过：经中继往返 {back}/{count} 条；本端候选地址 {cands_a:?}"));
                }
            }
        }
    }
}
