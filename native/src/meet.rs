//! 会议共享：把这台电脑的屏幕和系统声音推进一场会议（docs/protocol.md 第 10.5 节）。
//!
//! 怎么开始：参会的人在会议页面上选“用客户端共享”，选自己账号下的这台设备；服务器经信令连接发来
//! `meet-share`（带一次性的共享码）。服务器是不可信的邮差，所以这条消息本身什么都不算数——
//! **必须本机的人在弹窗上点了允许才推**（没人在电脑前就超时当拒绝），不然等于给了服务器一条不用访问密码就能看屏幕的路。
//!
//! 允许之后：另开一条到服务器 `/meet` 的连接，凭共享码进去（`companion`），发一份 SDP offer（`publish`），
//! 一条 H.264 视频轨 + 一条 Opus 声音轨。采集和编码用的就是远控那一套（video::open），所以文字比浏览器共享清楚，
//! 也带得上系统声音。码率固定，不做自适应：会议转发端会按各个观看者的线路自己处理。
//!
//! 共享期间本机“谁在看”的浮窗里有一项“会议共享”，点断开就停；页面上点停止、会议结束、连接断了也都会停。
use anyhow::{anyhow, bail, Context, Result};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use rtc::ice::mdns::MulticastDnsMode;
use rtc::interceptor::Slot;
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::media_engine::{MediaEngine, MIME_TYPE_H264};
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::rtp_transceiver::rtp_sender::{RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::media_stream::Track;
use webrtc::peer_connection::{PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCPeerConnectionState, SettingEngineBuilder};

/// 画面：最高 1080 线、15 帧、3 兆。屏幕内容多是文字和静止画面，帧率低一点换清晰度
const MAX_HEIGHT: u32 = 1080;
const FPS: u32 = 15;
const KBPS: u32 = 3000;

/// 同一时间只推一场
static BUSY: AtomicBool = AtomicBool::new(false);

struct Busy;
impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

/// 信令连接收到 `meet-share`：问本机的人，同意了就开始推。马上返回，活在后台任务里干
pub fn start(server: &str, m: &Value) {
    let token = m["token"].as_str().unwrap_or_default().to_string();
    if token.is_empty() {
        return;
    }
    // 服务器给的说法（会议名、谁要共享）只用来显示，不当真
    let clip = |v: &Value, n: usize| v.as_str().unwrap_or_default().chars().filter(|c| !c.is_control()).take(n).collect::<String>();
    let (title, who) = (clip(&m["title"], 60), clip(&m["from"], 40));
    let url = format!("{}/meet", server.trim_end_matches('/'));
    if BUSY.swap(true, Ordering::SeqCst) {
        log::warn!("会议共享：已经有一场在共享（或在等本机确认），这次不理");
        tokio::spawn(async move { decline(&url, &token, "busy").await });
        return;
    }
    tokio::spawn(async move {
        let _busy = Busy;
        let text = format!("{} 想把这台电脑的屏幕和声音共享到会议“{}”。\n\n会议里的人都会看到这块屏幕上的全部内容，直到你停止共享。", if who.is_empty() { "有人" } else { &who }, title);
        let ok = tokio::task::spawn_blocking(move || crate::localask::ask_yes_no("共享屏幕到会议？", &text)).await.unwrap_or(false);
        if !ok {
            log::info!("会议共享：本机没有允许");
            decline(&url, &token, "denied").await;
            return;
        }
        match run(&url, &token, &title).await {
            Ok(why) => log::info!("会议共享结束：{why}"),
            Err(e) => log::warn!("会议共享失败：{e:#}"),
        }
    });
}

struct Handler(mpsc::UnboundedSender<RTCPeerConnectionState>);

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let _ = self.0.send(state);
    }
}

fn video_codec() -> RTCRtpCodecParameters {
    let fb = |typ: &str, parameter: &str| RTCPFeedback { typ: typ.into(), parameter: parameter.into() };
    RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: MIME_TYPE_H264.to_owned(),
            clock_rate: 90000,
            channels: 0,
            // 约束基线档：会议转发端和各家浏览器都认这一种
            sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".to_owned(),
            rtcp_feedback: vec![fb("nack", ""), fb("nack", "pli"), fb("ccm", "fir")],
        },
        payload_type: 102,
        ..Default::default()
    }
}

/// 一问一答：发一个请求，等带同一个 rid 的应答（中间来的事件里只认 closed）
async fn ask<S>(ws: &mut S, rid: u64, mut req: Value) -> Result<Value>
where
    S: futures_util::Sink<Message> + futures_util::Stream<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
    <S as futures_util::Sink<Message>>::Error: std::error::Error + Send + Sync + 'static,
{
    req["rid"] = json!(rid);
    ws.send(Message::Text(req.to_string().into())).await.context("发请求")?;
    let wait = async {
        while let Some(msg) = ws.next().await {
            let Message::Text(t) = msg.context("读应答")? else { continue };
            let Ok(m) = serde_json::from_str::<Value>(&t) else { continue };
            if m["ev"] == "closed" {
                bail!("{}", m["reason"].as_str().unwrap_or("服务器关掉了共享"));
            }
            if m["rid"] == json!(rid) {
                if m["ok"] == true {
                    return Ok(m["data"].clone());
                }
                bail!("{}", m["error"].as_str().unwrap_or("服务器拒绝了"));
            }
        }
        bail!("连接断了")
    };
    tokio::time::timeout(Duration::from_secs(15), wait).await.map_err(|_| anyhow!("服务器没有回应"))?
}

/// 没开始共享（本机没允许，或者正忙）：告诉服务器一声，发起的人那边的页面才不会干等。告诉不到就算了
async fn decline(url: &str, token: &str, why: &str) {
    let r = async {
        let (mut ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(url)).await.map_err(|_| anyhow!("连接会议服务器超时"))?.context("连接会议服务器")?;
        ask(&mut ws, 1, json!({ "type": "companion-no", "token": token, "why": why })).await.map(|_| ())
    };
    if let Err(e) = r.await {
        log::debug!("会议共享：没能告诉服务器这次不共享：{e:#}");
    }
}

async fn run(url: &str, token: &str, title: &str) -> Result<String> {
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(url)).await.map_err(|_| anyhow!("连接会议服务器超时"))?.context("连接会议服务器")?;
    // layers：能把主讲人在页面上摆的图层（摄像头小窗、图片）显示在本机屏幕上（overlay.rs 的 meet_layers）
    ask(&mut ws, 1, json!({ "type": "companion", "token": token, "layers": 1 })).await.context("凭共享码进会议")?;

    // 连接：只发不收。转发端有公网地址，这边主动连过去，不用中继、不用 mDNS
    let mut media = MediaEngine::default();
    media.register_codec(video_codec(), RtpCodecKind::Video)?;
    media.register_codec(crate::audio::codec(), RtpCodecKind::Audio)?;
    let registry = crate::netq::registry(&mut media, Arc::new(crate::netq::FecCtl::default()))?.with(Slot::from(14_000), crate::session::KeyframeRequestForwarder::default());
    let (state_tx, mut state_rx) = mpsc::unbounded_channel();
    let pc = PeerConnectionBuilder::new()
        .with_setting_engine(SettingEngineBuilder::new().with_multicast_dns_mode(MulticastDnsMode::Disabled).build())
        .with_configuration(RTCConfigurationBuilder::new().build())
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_handler(Arc::new(Handler(state_tx)))
        .with_udp_addrs(crate::tunnel::udp_addrs())
        .build()
        .await
        .context("建连接")?;
    let pc: Arc<dyn PeerConnection> = Arc::new(pc);

    let track = Arc::new(TrackLocalStaticSample::new(
        Instant::now(),
        MediaStreamTrack::new(
            "superdesk".into(),
            "screen".into(),
            "screen".into(),
            RtpCodecKind::Video,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(rand::random::<u32>()), ..Default::default() },
                codec: video_codec().rtp_codec,
                ..Default::default()
            }],
        ),
    )?);
    let sender = pc.add_track(Arc::clone(&track) as Arc<dyn TrackLocal>).await.context("加视频轨")?;
    let audio_track = crate::audio::new_track()?;
    let audio_sender = pc.add_track(Arc::clone(&audio_track) as Arc<dyn TrackLocal>).await.context("加声音轨")?;

    let offer = pc.create_offer(None).await.context("生成连接描述")?;
    pc.set_local_description(offer).await.context("设置本地连接描述")?;
    let local = pc.local_description().await.ok_or_else(|| anyhow!("没有本地 SDP"))?;
    let reply = ask(&mut ws, 2, json!({ "type": "publish", "sdp": local.sdp })).await.context("推流协商")?;
    let answer: RTCSessionDescription = serde_json::from_value(json!({ "type": "answer", "sdp": reply["sdp"] })).context("服务器回的连接描述")?;
    pc.set_remote_description(answer).await.context("设置对端连接描述")?;

    let stop = Arc::new(AtomicBool::new(false));
    let key_req = Arc::new(AtomicBool::new(true));
    let sid = format!("meet-{:08x}", rand::random::<u32>());
    let mut viewer = None;
    let mut kick_rx: Option<mpsc::UnboundedReceiver<()>> = None;
    let deadline = tokio::time::sleep(Duration::from_secs(20));
    tokio::pin!(deadline);
    let mut started = false;
    let mut cam_state = String::new();
    let why = loop {
        tokio::select! {
            _ = &mut deadline, if !started => break Err(anyhow!("20 秒内没连上会议的转发端口（服务器的会议端口可能没放行）")),
            Some(()) = async { match kick_rx.as_mut() { Some(r) => r.recv().await, None => std::future::pending().await } } => break Ok("本机停止了共享".to_string()),
            s = state_rx.recv() => match s {
                Some(RTCPeerConnectionState::Connected) if !started => {
                    started = true;
                    log::info!("会议共享：已连通，开始推屏幕");
                    let (g, rx) = crate::viewers::join(&sid, &format!("会议“{title}”"), "会议共享");
                    viewer = Some(g);
                    kick_rx = Some(rx);
                    let pt = sender.get_parameters().await?.rtp_parameters.codecs.first().map(|c| c.payload_type).ok_or_else(|| anyhow!("没有协商出视频编码"))?;
                    let ssrc = *track.ssrcs().await.first().ok_or_else(|| anyhow!("视频轨没有 SSRC"))?;
                    start_video(track.clone(), pt, ssrc, key_req.clone(), stop.clone());
                    let apt = audio_sender.get_parameters().await.ok().and_then(|p| p.rtp_parameters.codecs.first().map(|c| c.payload_type));
                    match (apt, audio_track.ssrcs().await.first().copied()) {
                        (Some(pt), Some(ssrc)) => crate::audio::start_send(audio_track.clone(), pt, ssrc, Arc::new(AtomicBool::new(true)), stop.clone()),
                        _ => log::warn!("会议共享：没有协商出声音编码，不发声音"),
                    }
                    // 有新的人开始看、有人丢包：转发端来要关键帧
                    let (t, k) = (track.clone(), key_req.clone());
                    tokio::spawn(async move {
                        while let Some(ev) = t.poll().await {
                            if let TrackLocalEvent::OnRtcpPacket(_) = ev {
                                k.store(true, Ordering::Relaxed);
                            }
                        }
                    });
                }
                Some(RTCPeerConnectionState::Failed) | Some(RTCPeerConnectionState::Closed) | None => break Err(anyhow!("和会议转发端的连接断了")),
                _ => {}
            },
            msg = ws.next() => match msg {
                Some(Ok(Message::Text(t))) => {
                    let m: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
                    if m["ev"] == "closed" {
                        break Ok(m["reason"].as_str().unwrap_or("共享结束了").to_string());
                    }
                    // 主讲人在页面上摆的图层：真的显示在这台电脑的屏幕上，采集到的屏幕自然带着
                    if m["ev"] == "layers" {
                        let layers = m["layers"].clone();
                        let cam = tokio::task::spawn_blocking(move || crate::overlay::meet_layers(layers)).await.unwrap_or_default();
                        if cam != cam_state {
                            log::info!("会议图层：摄像头小窗 {}", if cam.is_empty() { "已去掉" } else { cam.as_str() });
                            cam_state = cam;
                            let _ = ws.send(Message::Text(json!({ "type": "layers-state", "cam": cam_state }).to_string().into())).await;
                        }
                    } else if m["ev"] == "img" {
                        use base64::Engine;
                        if let (Some(id), Ok(bytes)) = (m["id"].as_str(), base64::engine::general_purpose::STANDARD.decode(m["data"].as_str().unwrap_or_default())) {
                            let id = id.to_string();
                            let _ = tokio::task::spawn_blocking(move || crate::overlay::meet_image(&id, &bytes)).await;
                        }
                    }
                }
                Some(Ok(Message::Ping(p))) => { let _ = ws.send(Message::Pong(p)).await; }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break Ok("和会议服务器的连接断了".to_string()),
            },
        }
    };
    stop.store(true, Ordering::Relaxed);
    // 图层随共享一起收掉（没摆过时这里什么都不做）
    let _ = tokio::task::spawn_blocking(|| crate::overlay::meet_layers(json!([]))).await;
    drop(viewer);
    let _ = ws.close(None).await;
    let _ = pc.close().await;
    why
}

/// 采集 + 编码在独立线程，编好的帧交给异步任务写进 WebRTC（和远控的做法一样，见 session::start_video）
fn start_video(track: Arc<TrackLocalStaticSample>, pt: u8, ssrc: u32, key_req: Arc<AtomicBool>, stop: Arc<AtomicBool>) {
    let (tx, mut rx) = mpsc::channel::<(Vec<u8>, Duration)>(4);
    if let Err(e) = std::thread::Builder::new().name("meet-video".into()).spawn(move || video_thread(tx, key_req, stop)) {
        log::error!("会议共享：启动视频线程失败：{e}");
        return;
    }
    tokio::spawn(async move {
        while let Some((data, duration)) = rx.recv().await {
            // 先用一个不含数据的空帧把时钟推进“距上一帧过了多久”，再以 0 时长写这一帧：每帧的时间戳等于它真实产生的时刻
            let now = Instant::now();
            if !duration.is_zero() {
                let _ = track.sample_writer(ssrc, pt).write_sample(&Sample { data: Bytes::new(), duration, ..Sample::new(now) }).await;
            }
            let _ = track.sample_writer(ssrc, pt).write_sample(&Sample { data: Bytes::from(data), duration: Duration::ZERO, ..Sample::new(now) }).await;
        }
    });
}

fn video_thread(tx: mpsc::Sender<(Vec<u8>, Duration)>, key_req: Arc<AtomicBool>, stop: Arc<AtomicBool>) {
    let gap = Duration::from_millis(1000 / FPS as u64);
    while !stop.load(Ordering::Relaxed) {
        // 采主屏（空编号）
        crate::displays::set_capture_target("");
        let mut pipe = match crate::video::open(MAX_HEIGHT, FPS, KBPS, crate::video::Codec::H264, false, false) {
            Ok(p) => p,
            Err(e) => {
                log::error!("会议共享：无法启动视频：{e:#}");
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        let (w, h) = pipe.size();
        log::info!("会议共享：视频 {w}x{h}，{}", if pipe.hardware() { "硬件编码" } else { "软件编码" });
        pipe.set_max_fps(FPS);
        key_req.store(true, Ordering::Relaxed);
        // 主屏换了、分辨率变了都要重建
        let (screen0, mut checked) = (crate::vdisplay::screen_key(), Instant::now());
        let (mut last, mut last_key) = (Instant::now(), Instant::now() - Duration::from_secs(10));
        while !stop.load(Ordering::Relaxed) {
            if checked.elapsed() > Duration::from_secs(1) {
                checked = Instant::now();
                if crate::vdisplay::screen_key() != screen0 {
                    break;
                }
            }
            // 关键帧请求最多每秒应一次：人多的时候请求会扎堆
            if last_key.elapsed() > Duration::from_secs(1) && key_req.swap(false, Ordering::Relaxed) {
                pipe.force_keyframe();
                last_key = Instant::now();
            }
            // 不自己限帧率的流水线：在取帧前等够间隔
            if !pipe.throttles_itself() {
                let since = last.elapsed();
                if since < gap {
                    std::thread::sleep(gap - since);
                }
            }
            let Some(enc) = pipe.next(Duration::from_millis(300)) else { continue };
            let now = Instant::now();
            let d = now.duration_since(last);
            last = now;
            if tx.blocking_send((enc.data, d)).is_err() {
                return;
            }
        }
    }
}
