//! 会议共享：在客户端的会议窗口里，把这台电脑的一块屏幕、或者选中的几个应用（和系统声音）推进会议（docs/protocol.md 第 10.5 节）。
//!
//! 只有本机的客户端能发起：会议窗口（客户端自带的本地页面，见 ui.rs 的 open_meet）里点“共享屏幕”，选好屏幕或应用，
//! 页面向服务器要一个一次性的共享码，交给这里（`start`）。服务器不能叫任何设备共享，网页参会也不能共享屏幕。
//!
//! 开始之后：另开一条到服务器 `/meet` 的连接，凭共享码进去（`companion`），发一份 SDP offer（`publish`），
//! 一条 H.264 视频轨 + 一条 Opus 声音轨。采集和编码用的就是远控那一套（video::open），所以文字比浏览器共享清楚，
//! 也带得上系统声音。只共享应用时别的地方是黑的（sharepick.rs）。码率固定，不做自适应：会议转发端会按各个观看者的线路自己处理。
//!
//! 共享期间本机“谁在看”的浮窗里有一项“会议共享”，点断开就停；会议窗口里点停止、关掉会议窗口、会议结束、连接断了也都会停。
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

/// 画面：最高 1440 线、30 帧、6 兆。兼顾高分屏文字清晰度与滚动流畅度，也和 Mac 静止补帧节奏（33ms）一致
const MAX_HEIGHT: u32 = 1440;
const FPS: u32 = 30;
const KBPS: u32 = 6000;
/// 超过这么久一直没拿到新帧（例如采集源失效、窗口关闭或编码器卡住），自动重建流水线
const STALL_REBUILD: Duration = Duration::from_secs(5);

/// 共享什么：一块屏幕（显示器编号，空 = 主屏），或者几个应用（进程号）；带不带系统声音
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct Sel {
    #[serde(default)]
    pub screen: String,
    #[serde(default)]
    pub apps: Vec<i32>,
    #[serde(default = "yes")]
    pub audio: bool,
}
fn yes() -> bool {
    true
}

/// 同一时间只推一场；正在推的那一场的“停止”开关
static CUR: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>> = std::sync::Mutex::new(None);

struct Busy;
impl Drop for Busy {
    fn drop(&mut self) {
        *CUR.lock().unwrap() = None;
    }
}

/// 正在共享的话停掉（会议窗口关掉时）
pub fn stop() {
    if let Some(n) = CUR.lock().unwrap().as_ref() {
        n.notify_one();
    }
}

/// 会议窗口里点了开始共享：凭共享码推流。马上返回，活在后台任务里干；`notify` 报状态给会议窗口
/// （{on:true} 开始了、{on:false, why} 结束或没开始）
pub fn start(server: &str, token: String, title: String, sel: Sel, notify: Arc<dyn Fn(Value) + Send + Sync>) -> std::result::Result<(), String> {
    if token.is_empty() {
        return Err("没有共享码".into());
    }
    let stop = Arc::new(tokio::sync::Notify::new());
    {
        let mut cur = CUR.lock().unwrap();
        if cur.is_some() {
            return Err("已经在共享了".into());
        }
        *cur = Some(stop.clone());
    }
    let title: String = title.chars().filter(|c| !c.is_control()).take(60).collect();
    let url = format!("{}/meet", server.trim_end_matches('/'));
    tauri::async_runtime::spawn(async move {
        let _busy = Busy;
        let r = run(&url, &token, &title, sel, stop, notify.clone()).await;
        let why = match r {
            Ok(why) => {
                log::info!("会议共享结束：{why}");
                why
            }
            Err(e) => {
                log::warn!("会议共享失败：{e:#}");
                format!("{e:#}")
            }
        };
        notify(json!({ "on": false, "why": why }));
    });
    Ok(())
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

async fn run(url: &str, token: &str, title: &str, sel: Sel, cancel: Arc<tokio::sync::Notify>, notify: Arc<dyn Fn(Value) + Send + Sync>) -> Result<String> {
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(url)).await.map_err(|_| anyhow!("连接会议服务器超时"))?.context("连接会议服务器")?;
    // 图层（摄像头小窗、图片）默认由合成器在编码前叠进画面（compose/mod.rs，docs/compositor.md）；
    // 设了 SUPERDESK_MEET_LAYERS=window 时还用旧做法：真的显示在本机屏幕上（overlay.rs 的 meet_layers）
    let comp = (!crate::compose::legacy_windows()).then(|| crate::compose::Compositor::new(crate::compose::matte_supported()));
    // layers：能摆图层；compose：图层叠在画面里（不在本机屏幕上）；matte：摄像头能去背景。
    // device：本机设备码，账号名下的话别人可以请求控制这台电脑（还要本人在会议里打开、本机点接受）
    let device = crate::config::read().id;
    let mut hello = json!({ "type": "companion", "token": token, "layers": 1, "device": device });
    if let Some(c) = &comp {
        hello["compose"] = json!(1);
        if c.matte_ok() {
            hello["matte"] = json!(1);
        }
    }
    ask(&mut ws, 1, hello).await.context("凭共享码进会议")?;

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
    // 合成器的摄像头（有摄像头图层时开着）
    let mut cam: Option<crate::compose::CamHandle> = None;
    let why = loop {
        tokio::select! {
            _ = &mut deadline, if !started => break Err(anyhow!("20 秒内没连上会议的转发端口（服务器的会议端口可能没放行）")),
            _ = cancel.notified() => break Ok("已停止共享".to_string()),
            Some(()) = async { match kick_rx.as_mut() { Some(r) => r.recv().await, None => std::future::pending().await } } => break Ok("本机停止了共享".to_string()),
            s = state_rx.recv() => match s {
                Some(RTCPeerConnectionState::Connected) if !started => {
                    started = true;
                    log::info!("会议共享：已连通，开始推屏幕");
                    notify(json!({ "on": true }));
                    let (g, rx) = crate::viewers::join(&sid, &format!("会议“{title}”"), "会议共享");
                    viewer = Some(g);
                    kick_rx = Some(rx);
                    let pt = sender.get_parameters().await?.rtp_parameters.codecs.first().map(|c| c.payload_type).ok_or_else(|| anyhow!("没有协商出视频编码"))?;
                    let ssrc = *track.ssrcs().await.first().ok_or_else(|| anyhow!("视频轨没有 SSRC"))?;
                    start_video(track.clone(), pt, ssrc, key_req.clone(), stop.clone(), sel.clone(), comp.clone());
                    let apt = audio_sender.get_parameters().await.ok().and_then(|p| p.rtp_parameters.codecs.first().map(|c| c.payload_type));
                    match (apt, audio_track.ssrcs().await.first().copied()) {
                        _ if !sel.audio => log::info!("会议共享：没选共享电脑声音"),
                        (Some(pt), Some(ssrc)) => crate::audio::start_send(audio_track.clone(), pt, ssrc, Arc::new(AtomicBool::new(true)), stop.clone()),
                        _ => log::warn!("会议共享：没有协商出声音编码，不发声音"),
                    }
                    // 有新的人开始看、有人丢包：转发端来要关键帧
                    let (t, k) = (track.clone(), key_req.clone());
                    tokio::spawn(async move {
                        while let Some(ev) = t.poll().await {
                            if let TrackLocalEvent::OnRtcpPacket(_) = ev {
                                log::debug!("会议共享：收到关键帧请求");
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
                    // 主讲人在页面上摆的图层：交给合成器叠进画面（旧做法：真的显示在这台电脑的屏幕上，采集到的屏幕自然带着）
                    if m["ev"] == "layers" {
                        let layers = m["layers"].clone();
                        let state = match &comp {
                            Some(c) => {
                                c.set_layers(&layers);
                                if !c.wants_cam() {
                                    if cam.take().is_some() {
                                        c.cam_gone();
                                    }
                                    String::new()
                                } else if cam.is_some() {
                                    "ok".to_string()
                                } else if !cam_state.is_empty() && cam_state != "ok" {
                                    // 已经试过打不开：拖动小窗时清单会连着发很多次，不要每次都重试
                                    cam_state.clone()
                                } else {
                                    // 第一次打开摄像头要一两秒，不占网络这边的线程
                                    let c = c.clone();
                                    match tokio::task::spawn_blocking(move || crate::compose::open_camera(&c)).await {
                                        Ok(Ok(h)) => {
                                            cam = Some(h);
                                            "ok".to_string()
                                        }
                                        Ok(Err(e)) => e.to_string(),
                                        Err(_) => "busy".to_string(),
                                    }
                                }
                            }
                            None => tokio::task::spawn_blocking(move || crate::overlay::meet_layers(layers)).await.unwrap_or_default(),
                        };
                        let cam = state;
                        if cam != cam_state {
                            log::info!("会议图层：摄像头小窗 {}", if cam.is_empty() { "已去掉" } else { cam.as_str() });
                            cam_state = cam;
                            let _ = ws.send(Message::Text(json!({ "type": "layers-state", "cam": cam_state }).to_string().into())).await;
                        }
                    } else if m["ev"] == "img" {
                        use base64::Engine;
                        if let (Some(id), Ok(bytes)) = (m["id"].as_str(), base64::engine::general_purpose::STANDARD.decode(m["data"].as_str().unwrap_or_default())) {
                            let id = id.to_string();
                            match &comp {
                                Some(c) => {
                                    let c = c.clone();
                                    let _ = tokio::task::spawn_blocking(move || c.set_image(&id, &bytes)).await;
                                }
                                None => {
                                    let _ = tokio::task::spawn_blocking(move || crate::overlay::meet_image(&id, &bytes)).await;
                                }
                            }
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
    // 摄像头随共享一起关；旧做法的图层窗口也收掉（没摆过时这里什么都不做）
    drop(cam);
    if comp.is_none() {
        let _ = tokio::task::spawn_blocking(|| crate::overlay::meet_layers(json!([]))).await;
    }
    drop(viewer);
    let _ = ws.close(None).await;
    let _ = pc.close().await;
    why
}

/// 采集 + 编码在独立线程，编好的帧交给异步任务写进 WebRTC（和远控的做法一样，见 session::start_video）
fn start_video(track: Arc<TrackLocalStaticSample>, pt: u8, ssrc: u32, key_req: Arc<AtomicBool>, stop: Arc<AtomicBool>, sel: Sel, comp: Option<Arc<crate::compose::Compositor>>) {
    let (tx, mut rx) = mpsc::channel::<(Vec<u8>, Duration)>(4);
    let stop_tx = stop.clone();
    if let Err(e) = std::thread::Builder::new().name("meet-video".into()).spawn(move || video_thread(tx, key_req, stop, sel, comp)) {
        log::error!("会议共享：启动视频线程失败：{e}");
        return;
    }
    tokio::spawn(async move {
        let mut errs = 0u32;
        while let Some((data, duration)) = rx.recv().await {
            // 先用一个不含数据的空帧把时钟推进“距上一帧过了多久”，再以 0 时长写这一帧：每帧的时间戳等于它真实产生的时刻
            let now = Instant::now();
            if !duration.is_zero() {
                let _ = track.sample_writer(ssrc, pt).write_sample(&Sample { data: Bytes::new(), duration, ..Sample::new(now) }).await;
            }
            if let Err(e) = track.sample_writer(ssrc, pt).write_sample(&Sample { data: Bytes::from(data), duration: Duration::ZERO, ..Sample::new(now) }).await {
                errs = errs.saturating_add(1);
                if errs <= 3 || errs % 100 == 0 {
                    log::warn!("会议共享：写视频帧失败（第 {errs} 次）：{e}");
                }
                if stop_tx.load(Ordering::Relaxed) {
                    break;
                }
            } else {
                errs = 0;
            }
        }
    });
}

fn video_thread(tx: mpsc::Sender<(Vec<u8>, Duration)>, key_req: Arc<AtomicBool>, stop: Arc<AtomicBool>, sel: Sel, comp: Option<Arc<crate::compose::Compositor>>) {
    let gap = Duration::from_millis(1000 / FPS as u64);
    // 这个线程上建的采集流水线把图层叠进画面（见 compose/mod.rs）
    crate::compose::set_for_thread(comp);
    while !stop.load(Ordering::Relaxed) {
        // 共享应用：采这些应用的窗口大多所在的那块屏，只要它们（加上图层）的窗口；共享屏幕：采选的那块屏
        if sel.apps.is_empty() {
            crate::displays::set_capture_target(&sel.screen);
        } else {
            crate::displays::set_capture_target(&crate::sharepick::best_display(&sel.apps));
        }
        crate::displays::set_capture_apps(&sel.apps);
        crate::displays::set_capture_no_self(true);
        // macOS 的应用过滤是建采集时定下的：要采的进程变了（图层出来了、应用退了）就重建
        let apps_key = if sel.apps.is_empty() { String::new() } else { crate::sharepick::alive_key(&sel.apps) };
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
        let mut first = true;
        let mut last_frame = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            if checked.elapsed() > Duration::from_secs(1) {
                checked = Instant::now();
                if crate::vdisplay::screen_key() != screen0 {
                    break;
                }
                if cfg!(target_os = "macos") && !sel.apps.is_empty() && crate::sharepick::alive_key(&sel.apps) != apps_key {
                    log::info!("会议共享：要采的应用变了，重建采集");
                    break;
                }
            }
            // 关键帧请求最多每 500ms 应一次：人多的时候请求会扎堆，但卡住时也能更快恢复
            if last_key.elapsed() > Duration::from_millis(500) && key_req.swap(false, Ordering::Relaxed) {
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
            let Some(enc) = pipe.next(Duration::from_millis(300)) else {
                if last_frame.elapsed() > STALL_REBUILD {
                    log::warn!("会议共享：超过 {} 秒未采集到画面，重建视频流水线", STALL_REBUILD.as_secs());
                    break;
                }
                continue;
            };
            let now = Instant::now();
            last_frame = now;
            let d = if std::mem::take(&mut first) { Duration::ZERO } else { now.duration_since(last).min(Duration::from_secs(1)) };
            last = now;
            if tx.blocking_send((enc.data, d)).is_err() {
                return;
            }
        }
    }
}
