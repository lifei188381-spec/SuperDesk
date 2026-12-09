//! 一次远程会话：WebRTC 连接 + 视频流水线 + 输入通道 + 文件通道
use crate::capture;
use crate::video;
use crate::files;
use crate::authz::Scope;
use crate::input::{Input, Job};
use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use rtc::ice::mdns::MulticastDnsMode;
use rtc::interceptor::{Attribute, Interceptor, Packet, Slot, StreamInfo, TaggedPacket};
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::sansio::Protocol;
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::media_engine::{MediaEngine, MIME_TYPE_AV1, MIME_TYPE_H264, MIME_TYPE_HEVC};
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::peer_connection::transport::RTCIceCandidateInit;
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::media_stream::Track;
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceConnectionState, RTCIceGatheringState,
    RTCIceServer, RTCPeerConnectionIceErrorEvent, RTCPeerConnectionIceEvent, RTCPeerConnectionState, SettingEngineBuilder,
};

/// 诊断上报，分两类：
/// - 详细（`say`）：控制端打开“诊断模式”后，被控端也把这次会话的连接过程实时报给服务器
///   （本机收集到的地址、每条通路的打洞结果、状态变化、线路数据），和控制端报的对照着看。
/// - 常开（`always`）：会话的开始、结束、连接状态变化、采集 / 编码报错这几样，不管开没开诊断都经飞行记录仪
///   （flight.rs）报上去——出了问题事后查得到，不用让人“打开诊断再复现一次”。
/// 走的都是信令连接，所以点对点通路断了也报得出去。
#[derive(Clone)]
struct Diag {
    on: Arc<AtomicBool>,
    sid: String,
    out: mpsc::UnboundedSender<String>,
}

impl Diag {
    fn say(&self, ev: &str, d: Value) {
        if self.on.load(Ordering::Relaxed) {
            let _ = self.out.send(json!({ "type": "diag", "sid": self.sid, "ev": ev, "d": d }).to_string());
        }
    }

    /// 常开的那几样：`tele` 是飞行记录仪里的事件名（sess.*）。开着诊断时照旧也发一份详细的
    fn always(&self, ev: &str, tele: &str, lvl: &str, d: Value) {
        crate::flight::event(lvl, tele, d.clone(), Some(&self.sid));
        self.say(ev, d);
    }
}

/// 每 2 秒报一次各条候选通路的状态（哪对地址在试、通没通、收发了多少）
async fn diag_loop(pc: Arc<dyn PeerConnection>, diag: Diag, stop: Arc<AtomicBool>) {
    use rtc::statistics::report::RTCStatsReportEntry;
    use rtc::statistics::StatsSelector;
    let brief = |v: &Value| format!("{} {}:{}", v["candidateType"].as_str().unwrap_or("?"), v["address"].as_str().unwrap_or("?"), v["port"]);
    // 会话开始前 1 分钟内的报错也带上（序号从 0 起，第一次会把缓冲里现有的都发出去）
    let mut seen = 0u64;
    while !stop.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if !diag.on.load(Ordering::Relaxed) {
            continue;
        }
        // 这台电脑自己日志里的警告和错误：不用到现场翻日志就能看到
        let (last, lines) = crate::flight::problems_since(seen);
        seen = last;
        if !lines.is_empty() {
            diag.say("log", json!(lines));
        }
        let report = pc.get_stats(Instant::now(), StatsSelector::None).await;
        let mut cands = std::collections::HashMap::new();
        let mut pairs = Vec::new();
        for e in report.iter() {
            match e {
                RTCStatsReportEntry::LocalCandidate(c) | RTCStatsReportEntry::RemoteCandidate(c) => {
                    if let Ok(v) = serde_json::to_value(c) {
                        cands.insert(c.stats.id.clone(), brief(&v));
                    }
                }
                RTCStatsReportEntry::IceCandidatePair(p) => pairs.push(p),
                _ => {}
            }
        }
        let list: Vec<Value> = pairs
            .iter()
            .take(24)
            .map(|p| {
                let st = serde_json::to_value(&p.state).unwrap_or(Value::Null);
                json!({
                    "l": cands.get(&p.local_candidate_id), "r": cands.get(&p.remote_candidate_id),
                    "st": st, "nom": p.nominated,
                    "tx": p.requests_sent, "rx": p.responses_received, "reqIn": p.requests_received,
                    "rtt": (p.current_round_trip_time * 1000.0).round(),
                    "out": p.bytes_sent, "in": p.bytes_received,
                })
            })
            .collect();
        diag.say("pairs", json!(list));
    }
}

#[derive(Clone, Debug, PartialEq)]
struct VideoCfg {
    fps: u32,
    kbps: u32,
    res: u32,
}

impl VideoCfg {
    fn from_json(m: &Value) -> Self {
        // 最高 240 帧：实际能到多少还看屏幕刷新率（见 displays::refresh_hz）和编码器跟不跟得上
        let fps = m["fps"].as_u64().unwrap_or(30).clamp(5, 240) as u32;
        let kbps = m["kbps"].as_u64().unwrap_or(10_000).clamp(500, 80_000) as u32;
        let res = m["res"].as_u64().unwrap_or(1440) as u32;
        Self { fps, kbps, res }
    }
}

/// RTCP 拦截器：把浏览器发来的“请求关键帧”（PLI / FIR）交给应用层，
/// 其余 RTCP 已经被前面的默认拦截器（重传、码率反馈等）处理过，这里不再往上送
#[derive(Default)]
struct KeyframeRequestForwarder {
    read_queue: VecDeque<TaggedPacket>,
    write_queue: VecDeque<TaggedPacket>,
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for KeyframeRequestForwarder {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, mut msg: TaggedPacket) -> std::result::Result<(), Self::Error> {
        if let Packet::Rtcp(packets) = &msg.message.packet {
            let requests: Vec<Box<dyn rtc::rtcp::Packet>> = packets
                .iter()
                .filter(|p| {
                    let a = p.as_any();
                    a.is::<PictureLossIndication>() || a.is::<FullIntraRequest>()
                })
                .cloned()
                .collect();
            if requests.is_empty() {
                return Ok(());
            }
            msg.message.packet = Packet::Rtcp(requests);
            msg.message.add(Attribute::DeliverToApplication);
        }
        self.read_queue.push_back(msg);
        Ok(())
    }
    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read_queue.pop_front()
    }
    fn handle_write(&mut self, msg: TaggedPacket) -> std::result::Result<(), Self::Error> {
        self.write_queue.push_back(msg);
        Ok(())
    }
    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write_queue.pop_front()
    }
}

/// 调试用：紧贴网络一侧，按百分比随机丢掉发出去的媒体包（重传的包也一样会丢），在本机模拟线路丢包。
/// 只在设置了环境变量 SUPERDESK_DROP_PCT 时才装上
#[derive(Default)]
struct LossSim {
    read_queue: VecDeque<TaggedPacket>,
    write_queue: VecDeque<TaggedPacket>,
    /// 限速模拟（SUPERDESK_CAP_KBPS）：令牌桶里剩余的字节数和上次加令牌的时刻
    tokens: f64,
    refilled: Option<Instant>,
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for LossSim {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, msg: TaggedPacket) -> std::result::Result<(), Self::Error> {
        self.read_queue.push_back(msg);
        Ok(())
    }
    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read_queue.pop_front()
    }
    fn handle_write(&mut self, msg: TaggedPacket) -> std::result::Result<(), Self::Error> {
        if let Packet::Rtp(p) = &msg.message.packet {
            if rand::random_range(0..100u32) < drop_pct().unwrap_or(0) {
                return Ok(());
            }
            // 模拟上行带宽只有这么多的线路：超出的包直接丢（真实的窄带线路就是这样表现的）
            if let Some(cap) = cap_kbps() {
                let rate = cap as f64 * 125.0; // 字节 / 秒
                let now = Instant::now();
                let dt = self.refilled.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.2);
                self.refilled = Some(now);
                self.tokens = (self.tokens + rate * dt).min(rate * 0.2);
                let len = p.payload.len() as f64 + 12.0;
                if self.tokens < len {
                    return Ok(());
                }
                self.tokens -= len;
            }
        }
        self.write_queue.push_back(msg);
        Ok(())
    }
    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write_queue.pop_front()
    }
}

impl Interceptor for LossSim {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}

fn dump_file() -> Option<&'static std::sync::Mutex<std::fs::File>> {
    static F: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> = std::sync::OnceLock::new();
    F.get_or_init(|| std::env::var("SUPERDESK_DUMP_H264").ok().and_then(|p| std::fs::File::create(p).ok()).map(std::sync::Mutex::new)).as_ref()
}

fn cap_kbps() -> Option<u32> {
    static CAP: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| std::env::var("SUPERDESK_CAP_KBPS").ok().and_then(|v| v.parse().ok()))
}

fn drop_pct() -> Option<u32> {
    static PCT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *PCT.get_or_init(|| std::env::var("SUPERDESK_DROP_PCT").ok().and_then(|v| v.parse().ok()))
}

impl Interceptor for KeyframeRequestForwarder {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}

struct Handler {
    sid: String,
    out: mpsc::UnboundedSender<String>,
    state: mpsc::UnboundedSender<RTCPeerConnectionState>,
    /// 打洞真正开始（进入“探测中”）时通知一声
    checking: mpsc::UnboundedSender<()>,
    diag: Diag,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(init) = event.candidate.to_json() {
            self.diag.say("lcand", json!(init.candidate));
            let _ = self.out.send(json!({ "type": "signal", "sid": self.sid, "data": { "candidate": init } }).to_string());
        }
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        self.diag.always("conn-state", "sess.conn", "info", json!(state.to_string()));
        let _ = self.state.send(state);
    }
    async fn on_ice_connection_state_change(&self, state: RTCIceConnectionState) {
        self.diag.say("ice-state", json!(state.to_string()));
        if state == RTCIceConnectionState::Checking {
            let _ = self.checking.send(());
        }
    }
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        self.diag.say("gather-state", json!(state.to_string()));
    }
    async fn on_ice_candidate_error(&self, e: RTCPeerConnectionIceErrorEvent) {
        self.diag.say("cand-error", json!({ "url": e.url, "code": e.error_code, "text": e.error_text, "addr": e.address, "port": e.port }));
    }
    // 控制端发来的音轨（麦克风）：解码后用本机默认输出设备放出来
    async fn on_track(&self, track: Arc<dyn webrtc::media_stream::track_remote::TrackRemote>) {
        tokio::spawn(crate::audio::play_remote(track));
    }
}

pub async fn run(
    sid: String,
    opts: Value,
    ice: Vec<RTCIceServer>,
    out: mpsc::UnboundedSender<String>,
    signals: mpsc::UnboundedReceiver<Value>,
) {
    let diag = Diag { on: Arc::new(AtomicBool::new(opts["diag"] == true)), sid: sid.clone(), out: out.clone() };
    let started = Instant::now();
    if let Err(e) = run_inner(&sid, opts, ice, &out, signals, diag.clone()).await {
        log::warn!("会话 {sid} 异常结束：{e:#}");
        diag.always("end", "sess.end", "warn", json!({ "error": format!("{e:#}"), "dur": started.elapsed().as_secs() }));
        // 会话以错误结束：把出事前后的日志整包传上去
        crate::flight::request_incident("sess.error");
    } else {
        log::info!("会话 {sid} 结束");
        diag.always("end", "sess.end", "info", json!({ "error": "", "dur": started.elapsed().as_secs() }));
    }
    let _ = out.send(json!({ "type": "end", "sid": sid }).to_string());
}

async fn run_inner(
    sid: &str,
    opts: Value,
    ice: Vec<RTCIceServer>,
    out: &mpsc::UnboundedSender<String>,
    mut signals: mpsc::UnboundedReceiver<Value>,
    diag: Diag,
) -> Result<()> {
    diag.always("begin", "sess.begin", "info", json!({
        "ver": crate::update::VERSION, "os": std::env::consts::OS,
        "ice": ice.iter().flat_map(|s| s.urls.clone()).collect::<Vec<_>>(),
        "server": crate::signaling::effective_server(),
        "mode": opts["mode"], "fps": opts["fps"], "kbps": opts["kbps"], "res": opts["res"],
        "h265": opts["h265"], "h265wc": opts["h265wc"], "av1": opts["av1"], "hdr": opts["hdr"], "c444": opts["c444"], "view": opts["view"], "guest": opts["_guest"],
    }));
    let fb = |typ: &str, parameter: &str| RTCPFeedback { typ: typ.into(), parameter: parameter.into() };
    // 编码格式：控制端声明能解 H.265（opts.h265）、本机又能硬件编时用 H.265，否则 H.264。
    // 只放一种进 offer，免得应答选中我们编不了的那个
    let hevc = opts["h265"] == true && opts["noVideo"] != true && tokio::task::spawn_blocking(video::hevc_available).await.unwrap_or(false);
    // 控制端的 WebRTC 不认 H.265、但能用 WebCodecs 硬解（Windows 上的 Edge 内核，见 video/hevcwrap.rs）：
    // 编 H.265，装进 H.264 外壳发送，视频轨照常按 H.264 协商
    let wrap = !hevc && opts["h265wc"] == true && opts["noVideo"] != true && tokio::task::spawn_blocking(video::hevc_available).await.unwrap_or(false);
    let mut video_codec = if hevc || wrap { video::Codec::H265 } else { video::Codec::H264 };
    // 真彩（4:4:4）：控制端打开了“真彩”、并实测过自己能解哪几种 4:4:4（opts.c444 = {h265, h264, prefer}：WebCodecs、客户端自带解码器或网页里的软件解码器），
    // 本机又能硬件编（Windows 的 NVIDIA 显卡；Apple 芯片的 Mac 只编 H.265 4:4:4）时启用。码流一律装进 H.264 外壳（浏览器的 WebRTC 解码器都只出 4:2:0），
    // 里面优先放 H.265 4:4:4（控制端能硬解），否则 H.264 4:4:4（Chromium 软解，也保留全部色度）
    let c444_want = opts["c444"].is_object() && opts["noVideo"] != true;
    // 本机能不能编真彩每次都查（结果缓存）：控制端没开真彩时也告诉它，开关能提前置灰并说明原因
    let c444_caps = if opts["noVideo"] != true {
        tokio::task::spawn_blocking(video::c444_caps).await.unwrap_or_else(|e| Err(format!("查询显卡出错：{e}")))
    } else {
        Err("这次连接不传画面".into())
    };
    // 控制端可以说偏向哪种（opts.c444.prefer = "h264"）：比如浏览器自己能解 H.264 4:4:4、H.265 4:4:4 只能用网页里的软件解码器（WebAssembly）时
    let c444_codec = c444_caps.as_ref().ok().filter(|_| c444_want).and_then(|&(h264, h265)| {
        let ok265 = opts["c444"]["h265"] == true && h265;
        let ok264 = opts["c444"]["h264"] == true && h264;
        match (ok265, ok264) {
            (true, true) if opts["c444"]["prefer"] == "h264" => Some(video::Codec::H264),
            (true, _) => Some(video::Codec::H265),
            (_, true) => Some(video::Codec::H264),
            _ => None,
        }
    });
    // 不能用真彩的原因（控制端开关上显示）：本机编不了，或者本机能编的格式控制端都解不了
    let c444_why = match (&c444_caps, c444_codec) {
        (Err(why), _) => why.clone(),
        (Ok(_), Some(_)) => String::new(),
        // 控制端常常能解普通 H.265、却解不了 H.265 4:4:4（另一档，手机硬件解码器大多不支持），要说清楚是“4:4:4”那一档
        (Ok((h264, h265)), None) if c444_want => {
            let enc = match (h264, h265) { (true, true) => "H.264 / H.265", (true, false) => "H.264", _ => "H.265" };
            let dec = match (opts["c444"]["h264"] == true, opts["c444"]["h265"] == true) { (true, _) => "（只能解 H.264 4:4:4）", (_, true) => "（只能解 H.265 4:4:4）", _ => "" };
            format!("对方电脑只能编 {enc} 的 4:4:4，本机浏览器解不了这一档{dec}；普通 H.264 / H.265 画面不受影响")
        }
        (Ok(_), None) => String::new(),
    };
    if c444_want {
        log::info!("控制端要真彩：{}", match c444_codec {
            Some(video::Codec::H265) => "用 H.265 4:4:4".to_string(),
            Some(_) => "用 H.264 4:4:4".to_string(),
            None => format!("不启用（{c444_why}）"),
        });
        diag.always("c444", "sess.c444", "info", json!({
            "ctrl": opts["c444"], "caps": c444_caps.as_ref().ok().map(|(a, b)| json!({"h264": a, "h265": b})),
            "use": c444_codec.map(|c| if c == video::Codec::H265 { "h265" } else { "h264" }),
            "why": c444_why,
        }));
    }
    let hevc = hevc && c444_codec.is_none();
    let wrap = wrap || c444_codec.is_some();
    if let Some(c) = c444_codec {
        video_codec = c;
    }
    // AV1：控制端要（opts.av1：它的 WebRTC 能解、用户也选了）、本机又能硬件编时用，走标准的 AV1 视频轨，不装外壳。
    // 这一场用了真彩就不用它（AV1 不编 4:4:4）。本机能不能编每次都查（结果缓存）并告诉控制端，它的选项能提前置灰
    let av1_can = opts["noVideo"] != true && tokio::task::spawn_blocking(video::av1_available).await.unwrap_or(false);
    let av1 = av1_can && opts["av1"] == true && c444_codec.is_none();
    let (hevc, wrap) = if av1 { (false, false) } else { (hevc, wrap) };
    if av1 {
        video_codec = video::Codec::Av1;
        log::info!("控制端要 AV1：用 AV1");
    } else if opts["av1"] == true {
        log::info!("控制端要 AV1：不启用（{}）", if c444_codec.is_some() { "这一场用真彩" } else { "本机不能硬件编 AV1" });
    }
    // HDR：控制端的屏幕是 HDR、又能解 10 位（opts.hdr = {av1, h265w}：标准 AV1 视频轨 / 装在外壳里的 H.265 各能不能），
    // 本机的显示器开着 HDR、显卡能编 10 位时，画面原样按 HDR10（10 位、BT.2020、PQ）发，不再换算成普通画面。
    // 条件不满足就和以前一样换算成普通画面发。这一场用了真彩就不发 HDR（不编 10 位 4:4:4）
    let hdr_caps = if opts["noVideo"] != true { tokio::task::spawn_blocking(video::hdr_caps).await.unwrap_or_default() } else { (false, false, false) };
    let hdr_want = opts["hdr"].is_object();
    let hdr = hdr_want
        && hdr_caps.0
        && c444_codec.is_none()
        && ((av1 && opts["hdr"]["av1"] == true && hdr_caps.2) || (!av1 && wrap && video_codec == video::Codec::H265 && opts["hdr"]["h265w"] == true && hdr_caps.1));
    if hdr_want || hdr_caps.0 {
        let why = if hdr {
            ""
        } else if !hdr_want {
            "控制端的屏幕不是 HDR 或解不了 10 位"
        } else if !hdr_caps.0 {
            "本机显示器没开 HDR"
        } else if c444_codec.is_some() {
            "这一场用真彩"
        } else if !hdr_caps.1 && !hdr_caps.2 {
            "本机没有能编 10 位的显卡直编"
        } else {
            "这一场的编码格式控制端解不了 10 位"
        };
        log::info!("HDR：{}", if hdr { format!("原样发（{} 10 位）", video_codec.label()) } else { format!("换算成普通画面发（{why}）") });
        diag.always("hdr", "sess.hdr", "info", json!({
            "ctrl": opts["hdr"], "disp": hdr_caps.0, "h265": hdr_caps.1, "av1": hdr_caps.2, "use": hdr, "codec": video_codec.label(), "why": why,
        }));
    }
    let codec = RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: if av1 { MIME_TYPE_AV1 } else if hevc { MIME_TYPE_HEVC } else { MIME_TYPE_H264 }.to_owned(),
            clock_rate: 90000,
            channels: 0,
            // H.265 不写 level-id：rtc 要求两边都写了的参数必须完全相同，各家浏览器报的 level 不一样
            // AV1 只写档次：级别各家浏览器报的不一样（同上）
            sdp_fmtp_line: if av1 { "profile=0" } else if hevc { "profile-id=1;tier-flag=0;tx-mode=SRST" } else { "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f" }.to_owned(),
            rtcp_feedback: vec![fb("nack", ""), fb("nack", "pli"), fb("ccm", "fir")],
        },
        payload_type: if av1 { 45 } else if hevc { 126 } else { 102 },
        ..Default::default()
    };
    // 前向纠错（FlexFEC）：控制端不支持时应答里不会有，等于没开；SUPERDESK_NO_FEC=1 可强制关掉（对比测试用）
    let fec = Arc::new(crate::netq::FecCtl::default());
    // 媒体引擎和拦截器链：建连接失败要重试时得再造一份（旧的已经交给了失败的那次）
    let make_media = || -> Result<_> {
        let mut media = MediaEngine::default();
        media.register_codec(codec.clone(), RtpCodecKind::Video)?;
        media.register_codec(crate::audio::codec(), RtpCodecKind::Audio)?;
        // 播放延迟扩展：每个视频包里带“最小 0、最大 0”，浏览器（Chrome 和 Safari 的 WebKit 都认）就不再为了平滑攒缓冲，
        // 解出来马上显示。实测 Mac 客户端不带它时接收缓冲 55~90 毫秒，鼠标、镜头明显拖手；线路很稳（直连、零丢包）时这是大头
        media.register_header_extension(
            rtc::rtp_transceiver::rtp_sender::RTCRtpHeaderExtensionCapability { uri: PLAYOUT_DELAY_URI.to_owned() },
            RtpCodecKind::Video,
            None,
        )?;
        if std::env::var_os("SUPERDESK_NO_FEC").is_none() {
            crate::netq::register_fec(&mut media)?;
        }
        let registry = crate::netq::registry(&mut media, fec.clone())?
            .with(Slot::from(14_000), KeyframeRequestForwarder::default());
        let registry = if drop_pct().is_some() || cap_kbps().is_some() { registry.with(Slot::from(500), LossSim::default()) } else { registry };
        Ok((media, registry))
    };

    let (state_tx, mut state_rx) = mpsc::unbounded_channel();
    let (checking_tx, mut checking_rx) = mpsc::unbounded_channel::<()>();
    // mDNS：浏览器会把自己的局域网地址包装成 xxx.local，需要解析出来才能主动连过去。
    // Windows 防火墙默认挡新程序的入站 UDP，只能靠我们主动出站打洞，所以要“只查询”模式；
    // macOS 上组播要额外的“本地网络”权限，且默认不挡入站，关掉即可（浏览器会连我们的真实地址）。
    // 有的电脑没有组播路由（某些 VPN、虚拟网卡），开着 mDNS 建连接会直接失败（os error 10065，pudonglai 就是）：
    // 那就关掉 mDNS 再建一次，并记住，之后的会话直接不开
    let mut mdns_off = cfg!(target_os = "macos") || crate::tunnel::mdns_broken();
    let pc = loop {
        let (media, registry) = make_media()?;
        let mdns = if mdns_off { MulticastDnsMode::Disabled } else { MulticastDnsMode::QueryOnly };
        // 有公网 IPv6 时也绑 IPv6，多一条打洞的路（见 tunnel::udp_addrs）
        let addrs = crate::tunnel::udp_addrs();
        let r = PeerConnectionBuilder::new()
            .with_setting_engine(SettingEngineBuilder::new().with_multicast_dns_mode(mdns).build())
            .with_configuration(RTCConfigurationBuilder::new().with_ice_servers(ice.clone()).build())
            .with_media_engine(media)
            .with_interceptor_registry(registry)
            .with_handler(Arc::new(Handler { sid: sid.to_string(), out: out.clone(), state: state_tx.clone(), checking: checking_tx.clone(), diag: diag.clone() }))
            .with_udp_addrs(addrs.clone())
            .with_data_channel_send_buffer_limit(4 * 1024 * 1024)
            .build()
            .await;
        match r {
            Ok(pc) => break pc,
            Err(e) if addrs.len() > 1 => {
                log::warn!("绑 IPv6 建连接失败（{e}），之后只用 IPv4");
                crate::tunnel::set_v6_broken();
            }
            Err(e) if !mdns_off => {
                log::warn!("建连接失败（{e}），关掉 mDNS 再试一次");
                crate::tunnel::set_mdns_broken();
                mdns_off = true;
            }
            Err(e) => return Err(anyhow::Error::from(e).context("建连接（已关掉 mDNS 重试过）")),
        }
    };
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
                codec: codec.rtp_codec.clone(),
                ..Default::default()
            }],
        ),
    )?);
    // 只传文件的会话（独立的文件传输窗口）：不加视频轨，也不采集、不编码
    let no_video = opts["noVideo"] == true;
    // 谁连上来的（服务器给的说法）、是不是只观看：本机浮窗上显示；只观看的会话不执行键鼠
    let who_name = opts["_from"].as_str().unwrap_or("未知").to_string();
    let view_only = opts["view"] == true;
    let sender = if no_video { None } else { Some(pc.add_track(Arc::clone(&track) as Arc<dyn TrackLocal>).await.context("加视频轨")?) };
    // 声音轨（双向：被控端发系统声音，控制端可以在同一条上发麦克风过来）。只传文件的会话不加
    let audio_track = crate::audio::new_track()?;
    let audio_sender = if no_video { None } else { Some(pc.add_track(Arc::clone(&audio_track) as Arc<dyn TrackLocal>).await?) };
    // 控制端可以随时关掉声音（{t:'audio',on:false}），关掉时连采集都停；默认开
    let audio_on = Arc::new(AtomicBool::new(opts["audio"] != false));

    // 数据通道由被控端创建，标签与网页端约定一致
    let input_dc = pc.create_data_channel("input", None).await.context("建键鼠通道")?;
    let file_dc = pc.create_data_channel("file", None).await.context("建文件通道")?;
    // 剪贴板同步（文字、图片、文件清单）：只有认识这条通道的控制端才开，老网页会把多出来的通道当成键鼠通道
    let clip_dc = if opts["clip2"] == true && !no_video { Some(pc.create_data_channel("clip", None).await?) } else { None };
    // 远程终端（term.rs）：只在控制端明确要时才开这条通道——老版本网页端会把认不出的通道当成键鼠通道
    let term_dc = if opts["term"] == true { Some(pc.create_data_channel("term", None).await?) } else { None };

    let offer = pc.create_offer(None).await.context("生成连接描述")?;
    pc.set_local_description(offer).await.context("设置本地连接描述（开始收集地址）")?;
    let local = pc.local_description().await.ok_or_else(|| anyhow!("没有本地 SDP"))?;
    out.send(json!({ "type": "signal", "sid": sid, "data": crate::identity::offer_data(&sid, &local) }).to_string())?;

    let (cfg_tx, cfg_rx) = watch::channel(VideoCfg::from_json(&opts));
    crate::vdisplay::set_fps(cfg_rx.borrow().fps);
    // 自动码率：起步保守一点（不超过 2.5M），线路干净再逐步加到用户选的上限
    let live = Arc::new(Live {
        codec: video_codec,
        wrap,
        c444: c444_codec.is_some(),
        c444_can: c444_caps.is_ok(),
        c444_fmt: c444_caps.as_ref().ok().copied().unwrap_or_default(),
        c444_on: AtomicBool::new(c444_codec.is_some()),
        c444_why: std::sync::Mutex::new(c444_why),
        av1_can,
        hdr,
        hdr_can: hdr_caps.0 && (hdr_caps.1 || hdr_caps.2),
        hdr_on: AtomicBool::new(hdr),
        fec,
        ..Default::default()
    });
    live.target.store(cfg_rx.borrow().kbps.min(2500), Ordering::Relaxed);
    let key_req = Arc::new(AtomicBool::new(true));
    let stop = Arc::new(AtomicBool::new(false));
    // 这个会话选中的显示器（多显示器）：输入、指针、视频共用
    let sel = crate::displays::Selection::default();
    let input = Input::start(sel.clone());

    let input_stat_dc = input_dc.clone();
    // 只传文件的会话没有画面，不参与“指针怎么画”的登记
    let cursor_share = if no_video { None } else { Some(crate::cursor::Share::new(sel.clone())) };
    // 权限范围（authz.rs，协议第 3.5 节）：收到控制端的应答、过了授权名单才知道。
    // 各条通道的服务先等它——应答到之前 DTLS 握不上，通道里不会有消息，等待不耽误什么
    let (grant_tx, grant_rx) = watch::channel::<Option<Scope>>(None);
    {
        let who = Who { guest: opts["_guest"] == true, from: opts["_from"].as_str().unwrap_or("未知").to_string(), out: out.clone(), view: view_only, ext: opts["extend"] == true, scope: Scope::ALL };
        let (input, key_req, diag, audio_on, sid, sel, rx, live) = (input.clone(), key_req.clone(), diag.clone(), audio_on.clone(), sid.to_string(), sel.clone(), grant_rx.clone(), live.clone());
        tokio::spawn(async move {
            let Some(scope) = granted(rx).await else { return };
            // 范围里没有“键鼠控制”：和只观看的会话一样，凡是改动这台电脑的操作都不执行
            let who = Who { view: who.view || !scope.has(Scope::CONTROL), scope, ..who };
            input_loop(input_dc, input, cfg_tx, key_req, diag, cursor_share, audio_on, sid, sel, who, live).await
        });
    }
    tokio::spawn(diag_loop(pc.clone(), diag.clone(), stop.clone()));
    tokio::spawn(gated(grant_rx.clone(), Scope::FILE, file_dc, |dc| files::serve(dc)));
    if let Some(dc) = clip_dc {
        // 剪贴板算在“键鼠控制”里：读得到对方复制的东西，也能往里写
        tokio::spawn(gated(grant_rx.clone(), Scope::CONTROL, dc, |dc| crate::clipsync::serve(dc)));
    }
    if let Some(dc) = term_dc {
        let ctx = crate::term::Ctx { sid: sid.to_string(), out: out.clone(), guest: opts["_guest"] == true, from: opts["_from"].as_str().unwrap_or("未知").to_string() };
        tokio::spawn(gated(grant_rx.clone(), Scope::TERM, dc, move |dc| crate::term::serve(dc, ctx)));
    }
    // 这次会话至少要的权限：带画面的要“看画面”，只开终端的要“远程终端”，其余（独立的文件传输窗口）要“文件传输”
    let need = if !no_video { Scope::VIEW } else if opts["term"] == true { Scope::TERM } else { Scope::FILE };

    let mut media_started = false;
    // 对端的地址先攒着，等本端打洞开始、自己的地址也收集出来之后再交给底层。
    // 诊断数据显示：在那之前交进去的对端地址不会被拿去探测——浏览器的直连地址 0.2 秒内就到，
    // 每次都落在这个空档里，结果只有故意晚发 2 秒的中继地址能用上：隔着 NAT 的设备永远只能走中继，
    // 固定走中继时更是一条通路都建不起来。
    let mut held: Vec<RTCIceCandidateInit> = Vec::new();
    let mut release_at: Option<tokio::time::Instant> = None; // 到点就放行
    let mut released = false;
    let far = || tokio::time::Instant::now() + Duration::from_secs(86400);
    // 本机浮窗上点了“断开”
    let mut viewer: Option<crate::viewers::Guard> = None;
    let mut kick_rx: Option<mpsc::UnboundedReceiver<()>> = None;
    let result = loop {
        tokio::select! {
            Some(()) = async { match kick_rx.as_mut() { Some(r) => r.recv().await, None => std::future::pending().await } } => {
                let _ = input_stat_dc.send_text(&json!({ "t": "notice", "text": "对方在本机断开了这次连接" }).to_string()).await;
                tokio::time::sleep(Duration::from_millis(300)).await;
                break Err(anyhow!("被控端本机断开了连接"));
            }
            _ = checking_rx.recv(), if !released => {
                // 进入“探测中”后再等 300 毫秒，让本端的公网地址、中继地址也收集到
                release_at = Some(tokio::time::Instant::now() + Duration::from_millis(300));
            }
            _ = tokio::time::sleep_until(release_at.unwrap_or_else(far)), if !released && release_at.is_some() => {
                released = true;
                diag.say("rcand-release", json!(held.len()));
                for c in held.drain(..) {
                    if let Err(e) = pc.add_ice_candidate(c).await {
                        log::debug!("添加 ICE 候选失败：{e}");
                        diag.say("rcand-error", json!(e.to_string()));
                    }
                }
            }
            d = signals.recv() => {
                let Some(d) = d else { break Ok(()) };
                if d["sdp"].is_object() {
                    diag.say("rsdp", d["sdp"]["type"].clone());
                    // 控制端身份 + 密码核对时拿到的通行票：签名不对、没核对过密码，告诉对方原因后结束
                    match crate::identity::check_answer(sid, &d, &who_name, need) {
                        Err(why) => {
                            diag.say("authz-deny", json!(why));
                            let _ = out.send(json!({ "type": "signal", "sid": sid, "data": { "denied": why } }).to_string());
                            break Err(anyhow!("{why}"));
                        }
                        Ok(scope) => {
                            if !scope.is_all() {
                                diag.say("authz-scope", scope.to_json());
                            }
                            let _ = grant_tx.send(Some(scope));
                        }
                    }
                    let desc: RTCSessionDescription = serde_json::from_value(d["sdp"].clone())?;
                    pc.set_remote_description(desc).await?;
                } else if d["candidate"].is_object() {
                    if crate::tunnel::is_fake_candidate(&d["candidate"]) {
                        diag.say("rcand-skip", d["candidate"]["candidate"].clone());
                        continue;
                    }
                    diag.say("rcand", d["candidate"]["candidate"].clone());
                    let c: RTCIceCandidateInit = serde_json::from_value(d["candidate"].clone())?;
                    if !released {
                        // 只等“探测中”这个信号，不设短的超时兜底：有的机器从收到应答到真正开始打洞要十几秒，
                        // 0.11.0 里 3 秒兜底会在那之前就把地址交出去，等于白攒（实测康莱主机就是这样连不上的）。
                        // 万一 60 秒都没开始，这次会话本来也已经没救了
                        held.push(c);
                        if release_at.is_none() && held.len() == 1 {
                            release_at = Some(tokio::time::Instant::now() + Duration::from_secs(60));
                        }
                    } else if let Err(e) = pc.add_ice_candidate(c).await {
                        log::debug!("添加 ICE 候选失败：{e}");
                        diag.say("rcand-error", json!(e.to_string()));
                    }
                }
            }
            s = state_rx.recv() => match s {
                Some(RTCPeerConnectionState::Connected) if !media_started && no_video => {
                    media_started = true;
                    log::info!("会话 {sid} 已连通（只传文件，不推画面）");
                    let (g, rx) = crate::viewers::join(sid, &who_name, if opts["term"] == true { "使用远程终端" } else { "传文件" });
                    viewer = Some(g);
                    kick_rx = Some(rx);
                }
                Some(RTCPeerConnectionState::Connected) if !media_started => {
                    media_started = true;
                    log::info!("会话 {sid} 已连通，开始推流");
                    let (g, rx) = crate::viewers::join(sid, &who_name, if view_only { "观看" } else { "控制" });
                    viewer = Some(g);
                    kick_rx = Some(rx);
                    // 安全设置“连接时先锁屏”：第一个远控连上时锁一次，控制方要输入这台电脑的登录密码才能进桌面
                    if VIDEO_SESSIONS.fetch_add(1, Ordering::SeqCst) == 0 {
                        let c = crate::config::read();
                        if c.lock_on_connect {
                            log::info!("安全设置：远控连上来，先锁屏");
                            tokio::task::spawn_blocking(crate::screenlock::lock);
                        }
                        // 被控静音：远控期间这台电脑不外放（无线副屏模式除外，人就在电脑前）
                        if c.mute_local && !view_only && opts["extend"] != true {
                            tokio::task::spawn_blocking(|| if let Err(e) = crate::localmute::set(true) { log::warn!("被控静音失败：{e}") });
                        }
                    }
                    let sender = sender.as_ref().ok_or_else(|| anyhow!("没有视频轨"))?;
                    let pt = sender.get_parameters().await?.rtp_parameters.codecs.first().map(|c| c.payload_type)
                        .ok_or_else(|| anyhow!("没有协商出视频编码"))?;
                    let ssrc = *track.ssrcs().await.first().ok_or_else(|| anyhow!("视频轨没有 SSRC"))?;
                    start_video(track.clone(), pt, ssrc, cfg_rx.clone(), key_req.clone(), stop.clone(), live.clone(), sel.clone());
                    tokio::spawn(rate_control(pc.clone(), input_stat_dc.clone(), cfg_rx.clone(), live.clone(), stop.clone(), diag.clone()));
                    if let Some(s) = audio_sender.as_ref() {
                        let apt = s.get_parameters().await.ok().and_then(|p| p.rtp_parameters.codecs.first().map(|c| c.payload_type));
                        let assrc = audio_track.ssrcs().await.first().copied();
                        match (apt, assrc) {
                            (Some(pt), Some(ssrc)) => crate::audio::start_send(audio_track.clone(), pt, ssrc, audio_on.clone(), stop.clone()),
                            _ => log::warn!("没有协商出声音编码，不发声音"),
                        }
                    }
                    // 浏览器解码出错（丢包）时会请求关键帧，收到就让编码器立刻出一个
                    let (t, k, wrapped) = (track.clone(), key_req.clone(), live.wrap);
                    tokio::spawn(async move {
                        while let Some(ev) = t.poll().await {
                            if let TrackLocalEvent::OnRtcpPacket(_) = ev {
                                if wrapped {
                                    continue;
                                }
                                log::info!("收到关键帧请求");
                                k.store(true, Ordering::Relaxed);
                            }
                        }
                    });
                }
                Some(RTCPeerConnectionState::Failed) | Some(RTCPeerConnectionState::Closed) | None => {
                    break Err(anyhow!("连接已断开"));
                }
                // 线路掉线：隐私屏马上解除，不等到彻底断开（那要二三十秒）
                Some(RTCPeerConnectionState::Disconnected) => {
                    log::debug!("会话 {sid} 连接状态 disconnected");
                    let sid = sid.to_string();
                    tokio::task::spawn_blocking(move || crate::overlay::connection_lost(&sid));
                }
                Some(s) => log::debug!("会话 {sid} 连接状态 {s}"),
            }
        }
    };
    drop(viewer);
    stop.store(true, Ordering::Relaxed);
    input.send(Job::ReleaseAll);
    // 安全设置“断开后锁屏”：最后一个带画面的远控结束时锁屏
    if media_started && !no_video && VIDEO_SESSIONS.fetch_sub(1, Ordering::SeqCst) == 1 {
        // 最后一个远控结束：还原被控静音
        tokio::task::spawn_blocking(crate::localmute::restore);
        if crate::config::read().lock_on_disconnect {
            log::info!("安全设置：最后一个远控已断开，锁屏");
            tokio::task::spawn_blocking(crate::screenlock::lock);
        }
    }
    // 这个会话开的隐私屏、画的笔迹都撤掉
    {
        let sid = sid.to_string();
        let _ = tokio::task::spawn_blocking(move || crate::overlay::session_end(&sid)).await;
    }
    let _ = pc.close().await;
    result
}

/// 正在进行的带画面的远控会话数（“连接时锁屏 / 断开后锁屏”按第一个 / 最后一个算）
static VIDEO_SESSIONS: AtomicU32 = AtomicU32::new(0);

/// 会话里各个任务共享的实时数据
struct Live {
    /// 和控制端谈定的编码格式
    codec: video::Codec,
    /// H.265 装进 H.264 外壳发送（见 video/hevcwrap.rs）。这时浏览器的 H.264 解码器一帧都拿不到，
    /// 会不停地发关键帧请求（RTCP PLI），要忽略；关键帧改由页面经数据通道要（"kf"）
    wrap: bool,
    /// 真彩会话：外壳里装 4:4:4（编码格式随流水线实际情况，每帧在外壳标志里标明）
    c444: bool,
    /// 本机能不能编真彩；画面实际是不是 4:4:4；不能用真彩的原因（都发给控制端，开关上显示）
    c444_can: bool,
    /// 本机能编哪几种 4:4:4（H.264, H.265）：控制端拿去和自己能解的比，对不上就把开关置灰
    c444_fmt: (bool, bool),
    c444_on: AtomicBool,
    c444_why: std::sync::Mutex<String>,
    /// 本机能不能硬件编 AV1（发给控制端，选项上显示）
    av1_can: bool,
    /// HDR：这一场谈定了原样发 HDR；本机具备发 HDR 的条件（显示器开着 HDR、显卡能编 10 位）；这一路实际在发 HDR
    hdr: bool,
    hdr_can: bool,
    hdr_on: AtomicBool,
    /// 前向纠错的保护比例（自动码率按丢包率调）
    fec: Arc<crate::netq::FecCtl>,
    /// 最近的往返时间（毫秒）、平滑后的丢包率（千分比），视频线程据此限制关键帧频率、决定帧率
    rtt_ms: AtomicU32,
    loss_permille: AtomicU32,
    /// 当前实际限到的帧率（给监测卡片看）
    fps_cap: AtomicU32,
    /// 正在采的屏幕的刷新率（Hz，0 = 不知道）：屏幕采集每秒最多出这么多帧
    screen_hz: AtomicU32,
    /// 最近几秒实际发出去的码率峰值（kbps）。视频线程据此判断目标码率有没有被用起来（见按码率限帧率那里）
    sent_kbps: AtomicU32,
    /// 现在这个分辨率跑满目标帧率要多少码率（kbps，0 = 还不知道）：自动码率的快车道据此放宽门槛
    need_kbps: AtomicU32,
    /// 自动码率算出来的当前目标（kbps）
    target: AtomicU32,
    /// 累计发出的帧数、字节数、取帧加编码的耗时（微秒）
    frames: AtomicU32,
    bytes: AtomicU64,
    encode_us: AtomicU64,
    hardware: AtomicBool,
    /// 画面出不来的原因（采集或编码器起不来）。发给控制端显示，不然对方只看到黑屏
    error: std::sync::Mutex<String>,
    /// 这台机器的画面是怎么采、怎么编的（排障用）
    pipeline: std::sync::Mutex<String>,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            codec: video::Codec::H264,
            wrap: false,
            c444: false,
            c444_can: false,
            c444_fmt: (false, false),
            c444_on: AtomicBool::new(false),
            c444_why: Default::default(),
            av1_can: false,
            hdr: false,
            hdr_can: false,
            hdr_on: AtomicBool::new(false),
            fec: Default::default(),
            rtt_ms: AtomicU32::new(0),
            loss_permille: AtomicU32::new(0),
            fps_cap: AtomicU32::new(0),
            screen_hz: AtomicU32::new(0),
            sent_kbps: AtomicU32::new(0),
            need_kbps: AtomicU32::new(0),
            target: AtomicU32::new(0),
            frames: AtomicU32::new(0),
            bytes: AtomicU64::new(0),
            encode_us: AtomicU64::new(0),
            hardware: AtomicBool::new(false),
            error: Default::default(),
            pipeline: Default::default(),
        }
    }
}

/// 按线路状况自动调码率，并把被控端这边的真实数据报给控制端显示。
///
/// 依据是对端回报的丢包率和往返时间（RTCP 接收报告），规则见 netq::RateCtl：
///   往返时间明显变长（排队了）或丢包比线路本身的随机丢包多出一截 → 降；丢得很凶 → 按丢包率砍；
///   线路本身就有的随机丢包（无线、跨境）不降码率，交给前向纠错和重传；连续干净 → 逐步加到用户选的上限。
/// 固定码率在好线路上没问题，但线路上行不够时会一直丢包、越重传越堵；这是和线路“商量”出一个它扛得住的码率
async fn rate_control(
    pc: Arc<dyn PeerConnection>,
    dc: Arc<dyn DataChannel>,
    cfg_rx: watch::Receiver<VideoCfg>,
    live: Arc<Live>,
    stop: Arc<AtomicBool>,
    diag: Diag,
) {
    use rtc::statistics::report::RTCStatsReportEntry;
    use rtc::statistics::StatsSelector;
    const FLOOR: u32 = 300;
    let mut last_reports = 0u64;
    let mut rc = crate::netq::RateCtl::new(live.target.load(Ordering::Relaxed) as f64);
    let mut fec_level = crate::netq::FecLevel::default();
    let (mut last_media, mut last_nacked, mut raw_avg) = (0u64, 0u64, 0.0f64);
    let (mut last_frames, mut last_bytes, mut last_us) = (0u32, 0u64, 0u64);
    // 每秒实际发出的视频码率（kbps），留最近 5 秒：自动码率按其中的峰值约束目标（见 RateCtl::set_sent）
    let (mut sent_at, mut sent_bytes, mut sent_win) = (Instant::now(), 0u64, std::collections::VecDeque::<f64>::new());
    let (mut loss_pct, mut rtt_ms, mut raw_pct) = (0.0f64, 0.0f64, 0.0f64);
    let (mut seen_err, mut seen_pipe) = (String::new(), String::new());
    // 上次告诉控制端的状态（连上时 "host" 里已经带了一份；这里第一次比对可能重复发一次，无妨）
    let mut seen_state = Value::Null;
    let mut tick = 0u32;
    while !stop.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        tick += 1;
        let st = host_state(&live);
        if st != seen_state {
            let mut m = st.clone();
            m["t"] = json!("state");
            if dc.send_text(&m.to_string()).await.is_ok() {
                if st["c444"] != seen_state["c444"] && live.c444 {
                    diag.always("c444", "sess.c444", "info", json!({ "state": st["c444"] }));
                }
                seen_state = st;
            }
        }
        let max = cfg_rx.borrow().kbps;
        let mut cur = live.target.load(Ordering::Relaxed).clamp(FLOOR.min(max), max);
        {
            let (b, dt) = (live.bytes.load(Ordering::Relaxed), sent_at.elapsed().as_secs_f64().max(0.2));
            sent_win.push_back(b.wrapping_sub(sent_bytes) as f64 * 8.0 / 1000.0 / dt);
            (sent_at, sent_bytes) = (Instant::now(), b);
            while sent_win.len() > 5 {
                sent_win.pop_front();
            }
            let peak = sent_win.iter().copied().fold(0.0, f64::max).max(1.0);
            live.sent_kbps.store(peak as u32, Ordering::Relaxed);
            rc.set_sent(peak);
            rc.set_need(live.need_kbps.load(Ordering::Relaxed) as f64);
        }
        let report = pc.get_stats(Instant::now(), StatsSelector::None).await;
        // 只看视频；开了前向纠错时修复流也可能有一份接收报告：取收包最多的那份（媒体流）
        let remote = report
            .iter()
            .filter_map(|e| match e {
                RTCStatsReportEntry::RemoteInboundRtp(s) if s.received_rtp_stream_stats.rtp_stream_stats.kind == RtpCodecKind::Video => Some(s),
                _ => None,
            })
            .max_by_key(|s| s.received_rtp_stream_stats.packets_received)
            .map(|s| (s.fraction_lost, s.round_trip_time, s.round_trip_time_measurements));
        // 接收报告里的往返时间在浏览器对端上实测一直是 0（没算出来），自动码率的“快车道”和“排队”判断都靠它，
        // 一直没生效。拿正在用的那条打洞线路自己测的往返时间顶上（连通检查每几秒一次，够用）
        let ice_rtt = report
            .iter()
            .filter_map(|e| match e {
                RTCStatsReportEntry::IceCandidatePair(p) if p.nominated && p.current_round_trip_time > 0.0 => Some(p),
                _ => None,
            })
            .max_by_key(|p| p.bytes_sent)
            .map(|p| p.current_round_trip_time)
            .unwrap_or(0.0);
        if let Some((loss, rtt, n)) = remote {
            let rtt = if rtt > 0.0 { rtt } else { ice_rtt };
            // 只有来了新的接收报告才动，不拿旧数据反复调（决策规则见 netq::RateCtl）
            if n != last_reports {
                last_reports = n;
                // 两种丢包各管各的：
                // - 接收报告里的丢包是重传补上之后还缺的（真正影响画面的那部分；线路被挤爆时重传也会丢，它就会涨），
                //   连同往返时间交给自动码率；也照旧报给控制端（控制端据此判断要不要改走中继）。
                // - 线路原始丢包：发出的媒体包里有多少被对端要求过重传。往返短时接收报告几乎总是 0，
                //   纠错强度要按这个配，否则永远不开
                let (m, k) = (live.fec.media.load(Ordering::Relaxed), live.fec.nacked.load(Ordering::Relaxed));
                let raw = if m > last_media + 50 { ((k - last_nacked) as f64 / (m - last_media) as f64).min(1.0) } else { 0.0 };
                (last_media, last_nacked) = (m, k);
                raw_avg = raw_avg * 0.6 + raw * 0.4;
                loss_pct = loss * 100.0;
                raw_pct = raw * 100.0;
                rtt_ms = rtt * 1000.0;
                // 接收报告里的丢包是重传补上之后的，线路被挤爆的头几秒重传还补得回来，它是 0；等它涨起来画面已经卡了。
                // 所以原始丢包持续很高（平滑后超过 15%：一成半的包要重传）时按原始丢包算。
                // 无线线路几个点的随机丢包到不了这个数；真是与码率无关的大丢包，RateCtl 降过一次发现没用会自己恢复
                let seen = if raw_avg > 0.15 { loss.max(raw_avg) } else { loss };
                cur = rc.on_report(seen, rtt, FLOOR.min(max) as f64, max as f64) as u32;
                live.fec.pct.store(fec_level.update(raw_avg), Ordering::Relaxed);
                // 视频线程按往返时间限制关键帧频率、按（补不回来的）丢包决定要不要再降帧率
                live.rtt_ms.store(rtt_ms as u32, Ordering::Relaxed);
                live.loss_permille.store((rc.loss_avg * 1000.0) as u32, Ordering::Relaxed);
            }
        }
        rc.cur = cur as f64;
        live.target.store(cur, Ordering::Relaxed);
        // 每 2 秒把这边的真实情况发给控制端（浏览器内核不同，对端自己的统计不一定取得到）
        if tick % 2 == 0 {
            let (f, b, us) = (live.frames.load(Ordering::Relaxed), live.bytes.load(Ordering::Relaxed), live.encode_us.load(Ordering::Relaxed));
            let frames = f.wrapping_sub(last_frames);
            let msg = json!({
                "t": "hstat",
                "fps": frames as f64 / 2.0,
                "kbps": (b - last_bytes) * 8 / 2000,
                "target": cur, "max": max,
                "loss": (loss_pct * 10.0).round() / 10.0,
                "rawLoss": (raw_pct * 10.0).round() / 10.0,
                "rtt": rtt_ms.round(),
                "encMs": if frames > 0 { ((us - last_us) as f64 / frames as f64 / 100.0).round() / 10.0 } else { 0.0 },
                "reports": last_reports,
                "rc": rc.why,
                "fec": live.fec.pct.load(Ordering::Relaxed),
                "fecPkts": live.fec.sent.load(Ordering::Relaxed),
                "fpsCap": live.fps_cap.load(Ordering::Relaxed),
                "err": *live.error.lock().unwrap(),
                "pipe": *live.pipeline.lock().unwrap(),
            });
            (last_frames, last_bytes, last_us) = (f, b, us);
            log::debug!("线路：{msg}");
            // 采集 / 编码的报错、流水线说明：只在变了的时候常开报一条（每 2 秒一条的 hstat 仍只在开着诊断时发）
            let (err, pipe) = (msg["err"].as_str().unwrap_or_default(), msg["pipe"].as_str().unwrap_or_default());
            let codec_name = live.codec.label();
            if err != seen_err {
                seen_err = err.to_string();
                if !err.is_empty() {
                    diag.always("err", "sess.err", "warn", json!({ "err": err, "pipe": pipe, "codec": codec_name, "hw": live.hardware.load(Ordering::Relaxed) }));
                }
            }
            if pipe != seen_pipe {
                seen_pipe = pipe.to_string();
                diag.always("pipe", "sess.pipe", "info", json!({ "pipe": pipe, "codec": codec_name, "hw": live.hardware.load(Ordering::Relaxed) }));
            }
            diag.say("hstat", msg.clone());
            if let Err(e) = dc.send_text(&msg.to_string()).await {
                diag.say("dc-send-error", json!(e.to_string()));
            }
        }
    }
}

/// 被控端的状态：只在流水线重建、换屏时才会变（硬件 / 软件编码、屏幕刷新率、真彩），
/// 连上时随 "host" 发一次，之后变了才发 "state"
fn host_state(live: &Live) -> Value {
    json!({
        "hw": live.hardware.load(Ordering::Relaxed),
        "hz": live.screen_hz.load(Ordering::Relaxed),
        "c444": {
            "can": live.c444_can, "on": live.c444_on.load(Ordering::Relaxed), "why": *live.c444_why.lock().unwrap(),
            "h264": live.c444_fmt.0, "h265": live.c444_fmt.1,
        },
        // can：本机具备发 HDR 的条件；on：这一路正在按 HDR10 发
        "hdr": { "can": live.hdr_can, "on": live.hdr_on.load(Ordering::Relaxed) },
    })
}

/// 刚把窗口铺到手机的虚拟屏上：窗口比屏幕大（应用有最小尺寸）时只告诉控制端“放不下”，由用户自己决定要不要把字调小一档。
/// 以前这里会自动换到更宽的“显示大小”，字说小就小，用户不想要。始终返回 false（不用再铺一次）。
/// `on_virt`：这次铺的是不是这个会话的虚拟屏（铺到物理屏上的只把量到的数取走）
async fn grow_for_window(_fol: &Option<crate::vdisplay::FollowerWeak>, dc: &Arc<dyn DataChannel>, on_virt: bool) -> bool {
    let need = crate::winplace::take_need();
    if need <= 1.02 || !on_virt {
        return false;
    }
    log::info!("窗口放不下虚拟屏（要 {need:.2} 倍），显示大小不自动换，只提示控制端");
    let _ = dc.send_text(&json!({ "t": "space-need", "need": need }).to_string()).await;
    false
}

/// 输入通道：控制端的键鼠、剪贴板、画质设置
async fn input_loop(
    dc: Arc<dyn DataChannel>,
    input: Input,
    cfg_tx: watch::Sender<VideoCfg>,
    key_req: Arc<AtomicBool>,
    diag: Diag,
    mut cursor: Option<crate::cursor::Share>,
    audio_on: Arc<AtomicBool>,
    sid: String,
    sel: crate::displays::Selection,
    who: Who,
    live: Arc<Live>,
) {
    // 指针形状是在另一个线程里取的，经这个通道转到这里发给控制端
    let (cur_tx, mut cur_rx) = mpsc::unbounded_channel::<String>();
    // 隐私屏被动解除（掉线、本机紧急解除）时的通知也走这里
    crate::overlay::register(&sid, cur_tx.clone());
    let mut notice_at = Instant::now() - Duration::from_secs(10);
    // 正在上传的隐私屏保图片
    let mut pimg: Vec<u8> = Vec::new();
    let mut wall_asked = false;
    let mut auto_privacy_done = false;
    let mut tfocus_on = false;
    let cur_dc = dc.clone();
    let forward = tokio::spawn(async move {
        while let Some(s) = cur_rx.recv().await {
            if cur_dc.send_text(&s).await.is_err() {
                break;
            }
        }
    });
    // 显示器插拔、改分辨率、虚拟屏增减时，把新的屏幕列表告诉控制端
    let watch_dc = dc.clone();
    let watch_sel = sel.clone();
    let watch_sid = sid.clone();
    let watch_key = key_req.clone();
    let displays_watch = tokio::spawn(async move {
        let mut last = tokio::task::spawn_blocking(crate::displays::signature).await.unwrap_or_default();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let now = tokio::task::spawn_blocking(crate::displays::signature).await.unwrap_or_default();
            if now != last {
                last = now;
                log::info!("显示器布局变了：{last}");
                watch_key.store(true, Ordering::Relaxed);
                let _ = watch_dc.send_text(&display_info(&watch_sel, &watch_sid, None).to_string()).await;
            }
        }
    });
    // 虚拟屏 / 分辨率跟随（只在带画面的会话里）：设完分辨率把新的屏幕信息发给控制端
    let follower = cursor.as_ref().map(|_| {
        let tx = cur_tx.clone();
        let fsel = sel.clone();
        let fsid = sid.clone();
        crate::vdisplay::Follower::start(sid.clone(), move |err| {
            // 有这个会话的虚拟屏（Mac）：画面和键鼠切到它上面（每次设完都切，重连、手动切走后再发要求也回得来）；
            // 虚拟屏撤了就回主屏
            let want = crate::vdisplay::dedicated_display_for(&fsid).unwrap_or_default();
            if fsel.id() != want {
                fsel.set(&want);
            }
            let _ = tx.send(display_info(&fsel, &fsid, err).to_string());
        })
    });
    // 手柄：控制端插了手柄才启动（Windows 走 ViGEmBus），状态回报也走上面的转发通道
    let mut pads = crate::gamepad::Pads::new({
        let tx = cur_tx.clone();
        move |s| {
            let _ = tx.send(s);
        }
    });
    while let Some(ev) = dc.poll().await {
        match ev {
            DataChannelEvent::OnOpen => {
                // 一连上就把这一场不会变的事（版本、编码格式）和当前状态（硬件编码、刷新率、真彩）一次说清；
                // 状态之后真变了才由 rate_control 发 "state"，不在每 2 秒的线路统计里反复带
                let mut hello = host_state(&live);
                hello["t"] = json!("host");
                hello["ver"] = json!(crate::update::VERSION);
                hello["codec"] = json!(live.codec.label());
                hello["av1"] = json!({ "can": live.av1_can, "on": live.codec == video::Codec::Av1 });
                hello["wrap"] = json!(live.wrap);
                let _ = dc.send_text(&hello.to_string()).await;
                let _ = dc.send_text(&display_info(&sel, &sid, None).to_string()).await;
                // 告诉控制端它在这台设备上的权限范围（协议第 3.5 节），界面据此收起用不了的功能；老控制端不认识会忽略
                let _ = dc.send_text(&json!({ "t": "scope", "scope": who.scope.to_json() }).to_string()).await;
                key_req.store(true, Ordering::Relaxed);
            }
            DataChannelEvent::OnMessage(msg) if msg.is_string => {
                let Ok(m) = serde_json::from_slice::<Value>(&msg.data) else { continue };
                // 被控端设了“有人连上就自动开隐私屏”：控制端发来第一条消息时（通道已通）打开，结果告诉控制端
                if !auto_privacy_done {
                    auto_privacy_done = true;
                    let cfg = crate::config::read();
                    if !who.view && !who.ext && cfg.privacy_auto && crate::perm::privacy_on(&cfg) {
                        let (dc, sid, who) = (dc.clone(), sid.clone(), who.clone());
                        tokio::spawn(async move {
                            let r = tokio::task::spawn_blocking(move || {
                                let (mode, block) = privacy_look(&cfg, who.guest);
                                privacy_open(&sid, mode, block, &who, "（连上自动开启）")
                            })
                            .await;
                            if let Ok(r) = r {
                                let _ = dc.send_text(&r.to_string()).await;
                            }
                        });
                    }
                }
                if crate::localask::pending() && matches!(m["t"].as_str(), Some("m" | "r" | "d" | "u" | "k" | "w" | "pad")) && notice_at.elapsed() > Duration::from_secs(3) {
                    notice_at = Instant::now();
                    let _ = dc.send_text(&crate::localask::notice()).await;
                }
                match m["t"].as_str().unwrap_or_default() {
                    // 只观看的会话（或权限范围里没有键鼠控制）：凡是会改动这台电脑的操作一律不执行，剪贴板也不给读
                    "privacy" | "draw" | "launch" | "pad" | "res" | "vd" | "fit" | "mute" | "pimg" | "wins" | "pcfg" | "getclip" if who.view => {}
                    // 同账号改隐私屏设置（存在被控端，之后谁开都按这个样式）；改完回一份最新的安全状态
                    "pcfg" => {
                        let (dc, who2) = (dc.clone(), who.clone());
                        tokio::spawn(async move {
                            let r = tokio::task::spawn_blocking({
                                let who3 = who2.clone();
                                move || privacy_settings(&m, &who3)
                            })
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()));
                            let _ = dc.send_text(&security_state(r.err(), &who2).to_string()).await;
                        });
                    }
                    // 上传隐私屏保图片：分块发来（base64），收齐后存到本机
                    "pimg" => {
                        use base64::Engine as _;
                        let (i, n) = (m["i"].as_u64().unwrap_or(0), m["n"].as_u64().unwrap_or(0));
                        if i == 0 {
                            pimg.clear();
                        }
                        if who.guest {
                            let _ = dc.send_text(&json!({ "t": "pimg", "ok": false, "error": "凭验证码访问时不能更换对方的隐私屏保图片" }).to_string()).await;
                        } else if let Ok(b) = base64::engine::general_purpose::STANDARD.decode(m["d"].as_str().unwrap_or_default()) {
                            pimg.extend_from_slice(&b);
                            if pimg.len() > 4 * 1024 * 1024 + 65536 {
                                pimg.clear();
                            }
                            if i + 1 == n {
                                let data = std::mem::take(&mut pimg);
                                let r = tokio::task::spawn_blocking(move || crate::overlay::save_privacy_image(&data)).await.unwrap_or_else(|e| Err(e.to_string()));
                                let _ = dc.send_text(&json!({ "t": "pimg", "ok": r.is_ok(), "error": r.err() }).to_string()).await;
                            }
                        }
                    }
                    // 安全状态面板：被控静音的临时开关、读一下这台电脑的安全设置
                    "mute" => {
                        let on = m["on"] == true;
                        let r = tokio::task::spawn_blocking(move || crate::localmute::set(on)).await.unwrap_or_else(|e| Err(e.to_string()));
                        let _ = dc.send_text(&security_state(r.err(), &who).to_string()).await;
                    }
                    // 控制端要这台电脑的桌面壁纸（它“我的设备”里的大图）：一场会话只给一次，给不给看本机设置（wallpaper.rs）。
                    // 分块发（base64），慢慢发，不和画面抢带宽；控制端收齐后缓存在它自己那边，不经服务器
                    "wall" if !wall_asked => {
                        wall_asked = true;
                        let (dc2, guest) = (dc.clone(), who.guest);
                        tokio::spawn(async move {
                            use base64::Engine as _;
                            let r = tokio::task::spawn_blocking(move || crate::wallpaper::for_session(guest)).await.unwrap_or_else(|e| Err(e.to_string()));
                            let (bytes, mime) = match r {
                                Ok(x) => x,
                                Err(why) => {
                                    let _ = dc2.send_text(&json!({ "t": "wall", "ok": false, "why": why }).to_string()).await;
                                    return;
                                }
                            };
                            const CHUNK: usize = 30_000;
                            let n = bytes.len().div_ceil(CHUNK);
                            for (i, c) in bytes.chunks(CHUNK).enumerate() {
                                let msg = json!({ "t": "wall", "ok": true, "i": i, "n": n, "mime": mime, "d": base64::engine::general_purpose::STANDARD.encode(c) });
                                if dc2.send_text(&msg.to_string()).await.is_err() {
                                    return;
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                            }
                        });
                    }
                    "sec" => {
                        let _ = dc.send_text(&security_state(None, &who).to_string()).await;
                    }
                    // 页面要关键帧（H.265 装 H.264 外壳时，页面自己解码，丢帧 / 解码出错由它经这里要）
                    "kf" => key_req.store(true, Ordering::Relaxed),
                    "cfg" => {
                        // 控制端中途开关诊断模式
                        if let Some(on) = m["diag"].as_bool() {
                            diag.on.store(on, Ordering::Relaxed);
                        }
                        let c = VideoCfg::from_json(&m);
                        crate::vdisplay::set_fps(c.fps);
                        cfg_tx.send_if_modified(|cur| {
                            let changed = *cur != c;
                            *cur = c;
                            changed
                        });
                        key_req.store(true, Ordering::Relaxed);
                    }
                    // 控制端切换要看的显示器：视频线程发现选择变了会按新屏幕重建流水线
                    "disp" => {
                        let id = m["id"].as_str().unwrap_or_default().to_string();
                        let ok = id.is_empty() || tokio::task::spawn_blocking({
                            let id = id.clone();
                            move || crate::displays::exists(&id)
                        })
                        .await
                        .unwrap_or(false);
                        if ok {
                            log::info!("控制端切换到显示器 {id:?}");
                            sel.set(&id);
                            key_req.store(true, Ordering::Relaxed);
                        }
                        let err = if ok { None } else { Some("这块显示器已经不在了".to_string()) };
                        let _ = dc.send_text(&display_info(&sel, &sid, err).to_string()).await;
                    }
                    // 控制端开关远端声音
                    "audio" => audio_on.store(m["on"] != false, Ordering::Relaxed),
                    // 控制端要把这台机器的屏幕切到另一个分辨率（没接显示器的机器默认分辨率很低时用）
                    "res" if follower.is_some() => {
                        let (w, h) = (m["w"].as_u64().unwrap_or(0) as u32, m["h"].as_u64().unwrap_or(0) as u32);
                        if let Some(f) = &follower {
                            f.want(crate::vdisplay::Want::Fixed(w, h));
                        }
                    }
                    // 远端分辨率：原始 / 跟随控制端窗口（带视口尺寸）
                    "fit" => {
                        // （老网页的 mode:"main"——手机横屏看原显示器——已经没有了，当普通的跟随处理）
                        let want = if m["mode"] == "orig" {
                            Some(crate::vdisplay::Want::Original)
                        } else {
                            crate::vdisplay::fit::FitReq::from_json(&m).map(crate::vdisplay::Want::Fit)
                        };
                        if let (Some(f), Some(w)) = (&follower, want) {
                            f.want(w);
                        }
                    }
                    // 手动开关虚拟屏 / 安装虚拟屏驱动（Windows）
                    "vd" => {
                        let (install, on) = (m["install"] == true, m["on"] == true);
                        let r = tokio::task::spawn_blocking(move || {
                            if install { crate::vdisplay::install() } else { crate::vdisplay::set_manual(on) }
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()));
                        if let Err(e) = &r {
                            log::warn!("虚拟屏操作失败：{e}");
                        }
                        let _ = dc.send_text(&display_info(&sel, &sid, r.err()).to_string()).await;
                        key_req.store(true, Ordering::Relaxed);
                    }
                    "res" => {
                        let (w, h) = (m["w"].as_u64().unwrap_or(0) as u32, m["h"].as_u64().unwrap_or(0) as u32);
                        let r = tokio::task::spawn_blocking(move || capture::set_mode(w, h)).await.unwrap_or_else(|e| Err(e.to_string()));
                        match &r {
                            Ok(()) => log::info!("控制端把屏幕分辨率切到 {w}x{h}"),
                            Err(e) => log::warn!("切换分辨率到 {w}x{h} 失败：{e}"),
                        }
                        // 把结果（新的当前分辨率，或失败原因）告诉控制端；采集那边发现尺寸变了会自己重建
                        let _ = dc.send_text(&display_info(&sel, &sid, r.err()).to_string()).await;
                        key_req.store(true, Ordering::Relaxed);
                    }
                    // 控制端说它自己画鼠标指针（或者又不画了）：之后画面里不再带指针，指针形状单独发给它
                    "cur" => {
                        if let Some(share) = cursor.as_mut() {
                            let tx = cur_tx.clone();
                            share.set_local(m["on"] == true, move |s| {
                                let _ = tx.send(s);
                            });
                            key_req.store(true, Ordering::Relaxed);
                        }
                    }
                    // 手机要知道远端焦点是不是在输入框里（好自动弹软键盘）：开始盯，每个会话一次
                    "tfocus" if !tfocus_on => {
                        tfocus_on = true;
                        crate::textfocus::watch(cur_tx.clone(), sel.clone());
                    }
                    // 隐私屏：开关要等遮罩窗口建好（macOS 还要等采集重建），放到后台做，不耽误键鼠
                    "privacy" => {
                        let (dc, sid, who) = (dc.clone(), sid.clone(), who.clone());
                        tokio::spawn(async move {
                            let r = tokio::task::spawn_blocking(move || privacy_request(&sid, m, &who)).await;
                            if let Ok(r) = r {
                                let _ = dc.send_text(&r.to_string()).await;
                            }
                        });
                    }
                    // 画笔标注：笔迹交给遮罩进程画
                    "draw" => crate::overlay::draw(&sid, &m),
                    // 控制端回报它那边实际解出了多少帧：只记日志，排查“发出去了但对方画面不动”
                    "cstat" => {
                        log::debug!("对端解码：{m}");
                        diag.say("cstat", m.clone());
                    }
                    // 控制端怎么解的（编码格式、是不是 4:4:4、谁在解）：变了才发来一次，常开记一笔
                    "cstate" => {
                        log::info!("对端解码方式：{m}");
                        diag.always("cdec", "sess.cdec", "info", m.clone());
                    }
                    "getclip" => {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        input.send(Job::GetClipboard(tx));
                        if let Ok(s) = rx.await {
                            let s: String = s.chars().take(60_000).collect();
                            let _ = dc.send_text(&json!({ "t": "clip", "s": s }).to_string()).await;
                        }
                    }
                    // 常用软件快捷启动：列出本机的应用 / 启动其中一个（见 apps.rs）
                    "apps" | "launch" => {
                        let dc2 = dc.clone();
                        // 打开的应用等窗口出来就铺满会话正在看的那块屏（有没有虚拟屏都铺）
                        let launch = m["t"] == "launch";
                        if launch {
                            crate::winplace::set_stage(m["fs"] == true);
                        }
                        let before = if launch { crate::winplace::frontmost_pid() } else { 0 };
                        let fol = follower.as_ref().map(|f| f.downgrade());
                        let (sid_l, sel_l) = (sid.clone(), sel.clone());
                        tokio::spawn(async move {
                            let mut ok = true;
                            for s in crate::apps::handle(&m).await {
                                // 没启动起来就不用等它的窗口了
                                if launch && s.contains("\"ok\":false") {
                                    ok = false;
                                }
                                if dc2.send_text(&s).await.is_err() {
                                    return;
                                }
                            }
                            if launch && ok {
                                let d = sel_l.display().id;
                                let d2 = d.clone();
                                let r = tokio::task::spawn_blocking(move || crate::winplace::after_launch(&d2, before)).await.unwrap_or_else(|e| Err(e.to_string()));
                                let on_virt = crate::vdisplay::dedicated_display_for(&sid_l).as_deref() == Some(d.as_str());
                                if let Err(e) = &r {
                                    log::info!("打开的应用没能铺满屏幕：{e}");
                                } else if grow_for_window(&fol, &dc2, on_virt).await {
                                    // 换了档：屏变宽了，再铺满一次（新开的应用就是最前面那个）
                                    let d3 = sel_l.display().id;
                                    let _ = tokio::task::spawn_blocking(move || crate::winplace::place_front(&d3)).await;
                                }
                            }
                        });
                    }
                    // 手机上的“应用”窗口：列出对方正在运行的应用。v:2 是带图标、每个应用一项的新格式（见 winplace::apps_messages）；
                    // 不带 v 的是老网页：回老格式的窗口列表
                    "wins" if !who.view => {
                        let (dc2, sid_w) = (dc.clone(), sid.clone());
                        let v2 = m["v"].as_u64().unwrap_or(0) >= 2;
                        tokio::spawn(async move {
                            if v2 {
                                let msgs = tokio::task::spawn_blocking(crate::winplace::apps_messages)
                                    .await
                                    .unwrap_or_else(|e| vec![json!({ "t": "wins", "v": 2, "apps": [], "part": 0, "last": true, "err": e.to_string() }).to_string()]);
                                for s in msgs {
                                    if dc2.send_text(&s).await.is_err() {
                                        break;
                                    }
                                }
                            } else {
                                let list = tokio::task::spawn_blocking(crate::winplace::list_windows).await.unwrap_or_default();
                                let on = crate::vdisplay::dedicated_display_for(&sid_w).is_some();
                                let _ = dc2.send_text(&json!({ "t": "wins", "list": list, "on": on }).to_string()).await;
                            }
                        });
                    }
                    // 把窗口带到最前并铺满会话正在看的那块屏（看的是自己的虚拟屏就是虚拟屏，否则是当前选的屏 / 主屏）：
                    // 只带 pid = 这个应用的当前窗口（新网页；成功不回话，失败才回 notice）；
                    // 带 idx / title = 指定的那个窗口，什么都不带 = 最前面的窗口（老网页；成功失败都回 notice）
                    "place" if !who.view => {
                        let (dc2, sid_p, sel_p) = (dc.clone(), sid.clone(), sel.clone());
                        let by_app = m["pid"].is_i64() && m["idx"].is_null() && m["title"].is_null();
                        // 调度模式（手机菜单里的开关）：窗口进全屏、各占一个桌面
                        crate::winplace::set_stage(m["fs"] == true);
                        let pick = m["pid"].as_i64().map(|p| (p as i32, m["idx"].as_u64().unwrap_or(0) as usize, m["title"].as_str().unwrap_or_default().to_string()));
                        let fol = follower.as_ref().map(|f| f.downgrade());
                        tokio::spawn(async move {
                            let place = |pick: Option<(i32, usize, String)>| {
                                // 每次现取：中途换了档 / 换了屏，按最新的来
                                let d = sel_p.display().id;
                                async move {
                                    tokio::task::spawn_blocking(move || match pick {
                                        Some((pid, ..)) if by_app => crate::winplace::place_app(&d, pid),
                                        Some((pid, idx, title)) => crate::winplace::place_window(&d, pid, idx, &title),
                                        None => crate::winplace::place_front(&d),
                                    })
                                    .await
                                    .unwrap_or_else(|e| Err(e.to_string()))
                                }
                            };
                            let mut r = place(pick.clone()).await;
                            let on_virt = crate::vdisplay::dedicated_display_for(&sid_p).is_some_and(|d| d == sel_p.display().id);
                            // 窗口放不下：换到更宽的一档再铺满一次（像 snug）
                            if grow_for_window(&fol, &dc2, on_virt && r.is_ok()).await {
                                r = place(pick).await.map(|t| format!("{t}（窗口较大，已自动换到更宽的显示大小）"));
                            }
                            let text = match r {
                                Ok(_) if by_app => return,
                                Ok(t) => t,
                                Err(e) => {
                                    log::warn!("铺满窗口失败：{e}");
                                    format!("没能把窗口铺满：{e}")
                                }
                            };
                            let _ = dc2.send_text(&json!({ "t": "notice", "text": text }).to_string()).await;
                        });
                    }
                    // 等本机确认期间手柄同样不执行
                    "pad" if crate::localask::pending() => {}
                    "pad" => pads.feed(m),
                    _ if who.view => {}
                    _ => input.send(Job::Event(m)),
                }
            }
            DataChannelEvent::OnClose => break,
            _ => {}
        }
    }
    forward.abort();
    displays_watch.abort();
    // 会话结束：放掉跟随器，最后一个会话结束时恢复原分辨率、移除虚拟屏
    drop(follower);
    // 会话结束：撤销“指针怎么画”的登记，盯指针的线程随之退出
    drop(cursor);
}

const PLAYOUT_DELAY_URI: &str = "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";

/// 请浏览器用的播放延迟（10 毫秒为单位）。默认 0~0：不攒缓冲，解出来就显示。
/// SUPERDESK_PLAYOUT_MAX=<毫秒> 可以放宽上限（对比测试、线路抖得厉害时用）
fn playout_delay() -> rtc::rtp::extension::HeaderExtension {
    static MAX: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    let max = *MAX.get_or_init(|| std::env::var("SUPERDESK_PLAYOUT_MAX").ok().and_then(|v| v.parse::<u16>().ok()).map(|ms| (ms / 10).min(400)).unwrap_or(0));
    rtc::rtp::extension::HeaderExtension::PlayoutDelay(rtc::rtp::extension::playout_delay_extension::PlayoutDelayExtension { min_delay: 0, max_delay: max })
}

/// 视频流水线：采集 + 编码放在独立线程（都是阻塞的 CPU 活），编码结果交给异步任务写进 WebRTC
fn start_video(
    track: Arc<TrackLocalStaticSample>,
    pt: u8,
    ssrc: u32,
    cfg_rx: watch::Receiver<VideoCfg>,
    key_req: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    live: Arc<Live>,
    sel: crate::displays::Selection,
) {
    let (tx, mut rx) = mpsc::channel::<(Vec<u8>, Duration)>(4);
    let stop2 = stop.clone();
    let (live2, live3) = (live.clone(), live);
    std::thread::Builder::new()
        .name("video".into())
        .spawn(move || video_thread(cfg_rx, tx, key_req, stop2, live2, sel))
        .expect("启动视频线程失败");
    tokio::spawn(async move {
        while let Some((data, duration)) = rx.recv().await {
            live3.frames.fetch_add(1, Ordering::Relaxed);
            live3.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
            // RTP 时间戳的规则是“写完一帧后按它的 duration 往前走”，也就是 duration 决定的是下一帧的时间。
            // 我们手里只有“距离上一帧过了多久”，所以先写一个不含数据的空帧把时钟推进这么多（不会发出任何包），
            // 再以 0 时长写真正的这一帧。这样每帧的时间戳都等于它真实产生的时刻；
            // 否则画面从静止转为活动时，时间轴会比实际超前，对端只能把后面的画面压住再播，表现为延迟大、掉帧
            let now = Instant::now();
            if !duration.is_zero() {
                let _ = track.sample_writer(ssrc, pt).write_sample(&Sample { data: Bytes::new(), duration, ..Sample::new(now) }).await;
            }
            let sample = Sample { data: Bytes::from(data), duration: Duration::ZERO, ..Sample::new(now) };
            let started = Instant::now();
            let r = track.sample_writer(ssrc, pt).with_extension(playout_delay()).write_sample(&sample).await;
            if started.elapsed() > Duration::from_millis(50) {
                log::debug!("写一帧（{} 字节）用了 {} 毫秒", sample.data.len(), started.elapsed().as_millis());
            }
            if let Err(e) = r {
                log::debug!("写视频帧失败：{e}");
                if stop.load(Ordering::Relaxed) {
                    break;
                }
            }
        }
    });
}

fn video_thread(
    mut cfg_rx: watch::Receiver<VideoCfg>,
    tx: mpsc::Sender<(Vec<u8>, Duration)>,
    key_req: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    live: Arc<Live>,
    sel: crate::displays::Selection,
) {
    // H.265 装 H.264 外壳时的帧序号：跨流水线重建也接着数，对端看到序号断了才知道真丢了帧
    let mut wrap_seq: u16 = 0;
    while !stop.load(Ordering::Relaxed) {
        // 多显示器：本线程接下来建的流水线采选中的那块屏幕（见 displays.rs）
        let sel_gen = sel.generation();
        crate::displays::set_capture_target(&sel.id());
        let mut cfg = cfg_rx.borrow_and_update().clone();
        let mut applied = live.target.load(Ordering::Relaxed).clamp(1, cfg.kbps);
        let mut pipe = match video::open(cfg.res, cfg.fps, applied, live.codec, live.c444, live.hdr) {
            Ok(p) => p,
            Err(e) => {
                log::error!("无法启动视频：{e:#}");
                *live.error.lock().unwrap() = format!("{e:#}");
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        let opened = Instant::now();
        let mut got_frame = false;
        let mut detail_at = Instant::now();
        // 主屏换了（虚拟屏接上/拿掉）或分辨率变了都要重建
        let (native0, mut size_at) = (crate::vdisplay::screen_key(), Instant::now());
        // 实际采的是哪块屏：选的是“主屏”（空编号）时，主屏本身可能换人。Windows 上没有活动显示器时主屏是占位的
        // “WinDisc”，几秒后虚拟屏接上成了新主屏，尺寸一样（都是 1920×1080），上面的分辨率检查看不出来，
        // 结果采集一直绑在已经不存在的 WinDisc 上，整场停在兼容截屏（实测 22 帧）
        let target0 = crate::displays::capture_target().id;
        // macOS：画面里带不带指针是建采集时定的，“指针怎么画”变了（控制端改成自己画指针，或反过来）要重建一次
        #[cfg(target_os = "macos")]
        let cursor_gen = crate::cursor::generation();
        // macOS：隐私屏的遮罩窗口要从采集里排除，排除名单变了也要重建
        #[cfg(target_os = "macos")]
        let exclude_gen = crate::overlay::exclude_generation();
        let (w, h) = pipe.size();
        log::info!(
            "视频：{w}x{h} @{}fps 上限 {}kbps（起步 {applied}），{}",
            cfg.fps,
            cfg.kbps,
            if pipe.hardware() { "硬件编码" } else { "软件编码" }
        );
        key_req.store(true, Ordering::Relaxed);
        live.hardware.store(pipe.hardware(), Ordering::Relaxed);
        live.c444_on.store(live.c444 && pipe.chroma444(), Ordering::Relaxed);
        live.hdr_on.store(live.hdr && pipe.hdr(), Ordering::Relaxed);
        if live.c444 && !pipe.chroma444() {
            // 照实说原因：以前这里一律说成“画面太大”，显卡直编根本没起来时也这么说，把人往调分辨率上引
            let why = video::why_no444();
            *live.c444_why.lock().unwrap() = if why.is_empty() { format!("对方这一路（{w}x{h}）没有编成 4:4:4，用普通画质") } else { why };
        } else if live.c444 {
            live.c444_why.lock().unwrap().clear();
        }
        *live.pipeline.lock().unwrap() = format!("{w}x{h} {}", if pipe.hardware() { "硬件编码" } else { "软件编码" });
        // 屏幕刷新率：控制端要的帧率比它高时，多出来的部分采不到（控制端据此提示“屏幕 60Hz”，而不是笼统的“限 60 帧”）
        let hz = crate::displays::refresh_hz(&crate::displays::capture_target());
        live.screen_hz.store(hz, Ordering::Relaxed);
        // 屏幕刷新率比要的帧率低时，按实际采得到的帧数算
        let reach = if hz > 0 { cfg.fps.min(hz) } else { cfg.fps };
        live.need_kbps.store(crate::netq::need_kbps(w, h, reach) as u32, Ordering::Relaxed);
        if hz > 0 && hz < cfg.fps {
            log::info!("屏幕刷新率 {hz}Hz，低于要的 {} 帧：最多只能采到 {hz} 帧", cfg.fps);
        }
        // 第一帧之前不推进时钟
        let mut first = true;
        let mut last_sent = Instant::now();
        let mut last_forced = Instant::now() - Duration::from_secs(1);
        let mut fps_cap = cfg.fps;

        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            #[cfg(target_os = "macos")]
            if crate::cursor::generation() != cursor_gen || crate::overlay::exclude_generation() != exclude_gen {
                break;
            }
            // 控制端换了要看的显示器：按新屏幕重建
            if sel.generation() != sel_gen {
                log::info!("切换显示器，重建视频流水线");
                break;
            }
            // 屏幕分辨率变了（控制端切的，或有人在本机改的）：按新尺寸重建
            if size_at.elapsed() > Duration::from_secs(1) {
                size_at = Instant::now();
                if crate::vdisplay::screen_key() != native0 {
                    log::info!("屏幕分辨率变了，重建视频流水线");
                    break;
                }
                if crate::displays::capture_target().id != target0 {
                    log::info!("要采的屏幕换了（{target0} → {}），重建视频流水线", crate::displays::capture_target().id);
                    break;
                }
            }
            if cfg_rx.has_changed().unwrap_or(false) {
                let new = cfg_rx.borrow_and_update().clone();
                if new.fps != cfg.fps || new.res != cfg.res {
                    break; // 帧率或分辨率变了：按新参数重建流水线
                }
                cfg = new; // 只是码率上限变了：不重建，由下面的自动码率去贴合
            }
            // 自动码率给出的目标变化超过 5% 才去动编码器。前向纠错的修复包也占带宽，从目标里扣掉
            let target = live.target.load(Ordering::Relaxed).clamp(1, cfg.kbps);
            let want = (target as u64 * 100 / (100 + live.fec.pct.load(Ordering::Relaxed) as u64)).max(1) as u32;
            if want.abs_diff(applied) * 20 > applied {
                pipe.set_bitrate(want);
                applied = want;
            }
            // 码率低或丢包重时降帧率：每帧分到的码率多一些，画面清楚，丢包时要补的帧也少
            let loss = live.loss_permille.load(Ordering::Relaxed) as f64 / 1000.0;
            // 只在码率真不够用时才压帧率：画面没怎么动、实际发的还不到目标的一半时，每帧本来就很小，压帧率换不来清晰度，
            // 只会白白变卡。而且目标码率在“没用到”时是不往上加的，两条规则叠在一起就成了死结：
            // 实测局域网里 2K 屏，目标停在 6.6M、实际只发 0.2M，帧率上限却一直压在 59，直到画面大动才松开
            let used = live.sent_kbps.load(Ordering::Relaxed) as u64 * 2 >= want as u64;
            let cap = if used || loss > 0.10 { crate::netq::fps_cap(want, w, h, cfg.fps, loss) } else { cfg.fps };
            if cap != fps_cap {
                log::info!("帧率上限 {fps_cap} → {cap}（码率 {want}k，丢包 {:.1}%）", loss * 100.0);
                fps_cap = cap;
                pipe.set_max_fps(if cap < cfg.fps { cap } else { 0 });
            }
            live.fps_cap.store(cap, Ordering::Relaxed);
            if cap < cfg.fps && !pipe.throttles_itself() {
                let gap = Duration::from_micros(1_000_000 / cap as u64);
                let since = last_sent.elapsed();
                if since < gap {
                    std::thread::sleep(gap - since);
                }
            }
            // 浏览器可能连发关键帧请求（关键帧还在路上时它会再要）。至少隔 300 毫秒、并且至少一个半往返才响应下一次，
            // 避免线路差时关键帧一个接一个、码率被打爆、越发越丢
            let rtt = live.rtt_ms.load(Ordering::Relaxed) as u64;
            let key_gap = Duration::from_millis((rtt * 3 / 2 + 100).clamp(300, 1500));
            if last_forced.elapsed() > key_gap && key_req.swap(false, Ordering::Relaxed) {
                pipe.force_keyframe();
                last_forced = Instant::now();
            }
            let t0 = Instant::now();
            video::take_wait();
            let Some(enc) = pipe.next(Duration::from_millis(300)) else {
                // 出过画面的流水线还活着，只是画面没变（远控时摘物理屏前要确认虚拟屏在出画面，见 vdisplay::blank）
                if got_frame {
                    crate::vdisplay::note_frame(&target0, false);
                }
                // 采集和编码器都建起来了，却一直没有画面出来
                if !got_frame && opened.elapsed() > Duration::from_secs(5) {
                    *live.error.lock().unwrap() = "采集已启动，但一直没有拿到画面（可能这个会话没有连接显示器，或显卡不支持桌面复制）".into();
                }
                continue;
            };
            if !got_frame {
                got_frame = true;
                live.error.lock().unwrap().clear();
            }
            crate::vdisplay::note_frame(&target0, true);
            // 每 2 秒更新一次各环节耗时，随监测数据发给控制端
            if detail_at.elapsed() > Duration::from_secs(2) {
                detail_at = Instant::now();
                let d = pipe.detail();
                if !d.is_empty() {
                    *live.pipeline.lock().unwrap() = d;
                }
            }
            // 取一帧里真正干活的耗时（转换 + 编码；限帧率睡的、等画面等的不算，见 video::note_wait），用来判断这台机器编不编得动
            live.encode_us.fetch_add((t0.elapsed().as_micros() as i64 - video::take_wait()).max(0) as u64, Ordering::Relaxed);
            // RTP 时间戳按真实间隔推进：画面静止时帧很稀疏，固定间隔会让对端播放节奏错乱
            let now = Instant::now();
            let dur = if std::mem::take(&mut first) { Duration::ZERO } else { now.duration_since(last_sent) };
            last_sent = now;
            // 网络发不动时在这里等，让编码线程停下来（期间桌面的变化会合并成下一帧）。
            // 绝不能丢已经编码好的帧：后面的帧都要参考它，丢一帧对端就整段解不出来，只能靠关键帧重来，
            // 而关键帧又大，更发不动，于是画面卡死、码率却居高不下
            // 调试开关：把发出去的 H.264 码流原样存盘，便于离线检查编码器输出
            if let Some(f) = dump_file() {
                use std::io::Write;
                let _ = f.lock().unwrap().write_all(&enc.data);
            }
            // HDR 这条路中途出错会退回普通画面（见 win_nv 的 drop_hdr）：状态跟着变，控制端的 HDR 标识随之去掉
            if live.hdr {
                live.hdr_on.store(pipe.hdr(), Ordering::Relaxed);
            }
            // H.265 装进 H.264 外壳（序号每帧加一，对端据此发现丢帧）
            let data = if live.wrap {
                wrap_seq = wrap_seq.wrapping_add(1);
                let inner = pipe.out_codec().unwrap_or(live.codec);
                video::hevcwrap::wrap_ex(&enc.data, wrap_seq, inner == video::Codec::H264, pipe.chroma444())
            } else {
                enc.data
            };
            if tx.blocking_send((data, dur)).is_err() {
                return; // 会话结束了
            }
        }
    }
}

/// 发给控制端的屏幕信息：有哪些屏幕、当前分辨率、能切到哪些分辨率
fn display_info(sel: &crate::displays::Selection, sid_key: &str, error: Option<String>) -> Value {
    // 分辨率切换只针对主显示器（modes / now 都是主屏的）
    let (w, h) = capture::native_size();
    let modes: Vec<[u32; 2]> = crate::vdisplay::modes().into_iter().map(|(w, h)| [w, h]).collect();
    let mut d = crate::displays::info_json(sel);
    // 标出哪块是这个会话的虚拟屏（协议字段沿用 dedi）
    // 按会话找不到时（被控端重启过、不是这个会话开的）也按“现在开着的虚拟屏”标，免得它显示成普通显示器、旁边再多一个“虚拟屏 ×”
    let dedi = crate::vdisplay::dedicated_display_for(sid_key).or_else(crate::vdisplay::virtual_display_name);
    if let (Some(dedi), Some(list)) = (dedi, d["displays"].as_array_mut()) {
        for x in list.iter_mut() {
            if x["id"].as_str() == Some(dedi.as_str()) || x["id"].as_u64().map(|n| n.to_string()) == Some(dedi.clone()) {
                x["dedi"] = json!(true);
            }
        }
    }
    // 别的会话开的虚拟屏（macOS 上每个会话各开各的）：标出来，控制端显示成“虚拟屏”而不是一块普通的外接显示器
    if let Some(list) = d["displays"].as_array_mut() {
        for x in list.iter_mut() {
            let id = x["id"].as_str().map(str::to_string).or_else(|| x["id"].as_u64().map(|n| n.to_string())).unwrap_or_default();
            if x["dedi"] != json!(true) && crate::vdisplay::is_virtual(&id) {
                x["virt"] = json!(true);
            }
        }
    }
    let mut v = json!({ "t": "info", "displays": d["displays"], "cur": d["cur"], "modes": modes, "now": [w, h],
        "vd": crate::vdisplay::status() });
    if let Some(e) = error {
        v["error"] = json!(e);
    }
    v
}

/// 发起会话的是谁：凭设备码来访（guest）还是同账号 / 管理员；审计记录经信令通道报给服务器
#[derive(Clone)]
struct Who {
    guest: bool,
    from: String,
    out: mpsc::UnboundedSender<String>,
    /// 只观看：键鼠一律不执行
    view: bool,
    /// 无线副屏：人就在主电脑前，不自动开隐私屏（会把主电脑自己的显示器遮黑）
    ext: bool,
    /// 这个控制端在本机授权名单里的权限范围（authz.rs）
    scope: Scope,
}

/// 等授权结果出来（会话结束前一直没出来就是 None）
async fn granted(mut rx: watch::Receiver<Option<Scope>>) -> Option<Scope> {
    loop {
        let cur = *rx.borrow_and_update();
        if cur.is_some() {
            return cur;
        }
        rx.changed().await.ok()?;
    }
}

/// 一条数据通道的服务：权限范围里有 bit 才开，没有就按那条通道自己的格式回绝（refuse）
async fn gated<F, Fut>(rx: watch::Receiver<Option<Scope>>, bit: u8, dc: Arc<dyn DataChannel>, serve: F)
where
    F: FnOnce(Arc<dyn DataChannel>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    match granted(rx).await {
        Some(s) if s.has(bit) => serve(dc).await,
        Some(_) => refuse(dc, bit).await,
        None => {}
    }
}

/// 没有这项权限：通道照常开着，但每个请求都回“没有权限”（文件、终端用各自的出错消息，控制端现有的界面就能显示），剪贴板静默丢掉
async fn refuse(dc: Arc<dyn DataChannel>, bit: u8) {
    let why = format!("这台设备没有给本控制端“{}”的权限", Scope::label(bit));
    while let Some(ev) = dc.poll().await {
        let msg = match ev {
            DataChannelEvent::OnMessage(m) if m.is_string => m,
            DataChannelEvent::OnClose => break,
            _ => continue,
        };
        let Ok(m) = serde_json::from_slice::<Value>(&msg.data) else { continue };
        let reply = match bit {
            Scope::TERM if m["t"] == "open" => json!({ "t": "error", "id": m["id"], "message": why }),
            Scope::FILE if m["op"].is_string() => json!({ "op": "err", "id": m["id"], "rid": m["rid"], "message": why }),
            _ => continue,
        };
        let _ = dc.send_text(&reply.to_string()).await;
    }
}

impl Who {
    fn audit(&self, sid: &str, action: &str, detail: &str) {
        let _ = self.out.send(json!({ "type": "audit", "sid": sid, "action": action, "detail": detail }).to_string());
    }
}

/// 隐私屏开没开：on / off（统一权限，见 perm.rs）
pub fn privacy_policy(cfg: &crate::config::Config) -> &'static str {
    crate::perm::word(crate::perm::privacy_on(cfg))
}

/// 被控端设的隐私屏样式：(显示什么, 是否禁用本机键鼠)。非同账号来访时一律不禁用本机键鼠
pub fn privacy_look(cfg: &crate::config::Config, guest: bool) -> (&'static str, bool) {
    // 静态的“提示文字”已经去掉：没设过或设的是它，都用大时钟
    let mode = match cfg.privacy_mode.as_str() {
        "" | "text" => "scene:clock",
        m => crate::overlay::privacy_mode(m),
    };
    (mode, cfg.privacy_block && !guest)
}

/// 控制端要开 / 关隐私屏。按统一权限把关：关了一律拒绝；开着时同账号直接开，非同账号要本机点同意。
/// 显示什么、禁不禁本机键鼠都由被控端的设置决定，控制端发来的不算数。开、关、被拒都记进审计日志
fn privacy_request(sid: &str, m: Value, who: &Who) -> Value {
    if m["on"] != true {
        let r = crate::overlay::privacy(sid, &m);
        who.audit(sid, "privacy-off", "");
        return r;
    }
    let cfg = crate::config::read();
    let (mode, block) = privacy_look(&cfg, who.guest);
    let deny = |why: &str| json!({ "t": "privacy", "on": false, "supported": true, "error": why, "mode": mode });
    match crate::perm::gate(crate::perm::privacy_on(&cfg), who.guest) {
        crate::perm::Gate::Deny => {
            who.audit(sid, "privacy-denied", "被控端关闭了隐私屏");
            return deny("对方电脑关闭了隐私屏");
        }
        crate::perm::Gate::Ask => {
            let text = format!(
                "有人请求在这台电脑上打开“隐私屏”。\n请求来源：{}\n\n打开后，这台电脑的屏幕会被遮住，你看不到对方在做什么。\n\n随时可以按 {} 紧急解除。只有在你认识并信任对方时才同意。",
                who.from,
                if cfg!(target_os = "macos") { "⌃⌥⇧X" } else { "Ctrl+Alt+Shift+X" }
            );
            if !crate::localask::ask_yes_no("是否允许对方打开隐私屏？", &text) {
                who.audit(sid, "privacy-denied", "被控端拒绝或无人应答");
                return deny("对方没有同意（或无人应答）");
            }
        }
        crate::perm::Gate::Allow => {}
    }
    privacy_open(sid, mode, block, who, "")
}

/// 按被控端的样式打开隐私屏并记审计（note：附加说明，比如“连上自动开启”）
fn privacy_open(sid: &str, mode: &str, block: bool, who: &Who, note: &str) -> Value {
    let text = crate::config::read().privacy_text;
    let r = crate::overlay::privacy(sid, &json!({ "on": true, "mode": mode, "block": block, "text": text }));
    if r["on"] == true {
        let style = match mode {
            "image" => "自定义图片",
            "black" => "纯黑",
            m if m.starts_with("scene:") => "动态场景",
            _ => "预设主题",
        };
        let detail = format!("{style}{}{note}", if r["block"] == true { "，禁用本机键鼠" } else { "" });
        who.audit(sid, "privacy-on", &detail);
    }
    r
}

/// 同账号的控制端远程改隐私屏设置（显示什么、禁不禁本机键鼠、连上是否自动开）。非同账号无权改
fn privacy_settings(m: &Value, who: &Who) -> Result<(), String> {
    if who.guest {
        return Err("只有同账号才能改对方的隐私屏设置".into());
    }
    let mut cfg = crate::config::load().map_err(|e| e.to_string())?;
    if let Some(v) = m["mode"].as_str() {
        cfg.privacy_mode = crate::overlay::privacy_mode(v).to_string();
    }
    if let Some(v) = m["block"].as_bool() {
        cfg.privacy_block = v;
    }
    if let Some(v) = m["auto"].as_bool() {
        cfg.privacy_auto = v;
    }
    if let Some(v) = m["text"].as_str() {
        cfg.privacy_text = v.chars().take(40).collect();
    }
    cfg.save().map_err(|e| e.to_string())?;
    log::info!("{} 改了隐私屏设置：显示 {}，禁用本机键鼠 {}，连上自动开 {}", who.from, cfg.privacy_mode, cfg.privacy_block, cfg.privacy_auto);
    Ok(())
}

/// 发给控制端“安全状态”面板的信息。不是同账号的（guest）不能改隐私屏设置
fn security_state(error: Option<String>, who: &Who) -> Value {
    let guest = who.guest;
    let c = crate::config::read();
    let (mode, block) = privacy_look(&c, false);
    let mut v = json!({
        "t": "sec",
        "muted": crate::localmute::active(),
        "muteLocal": c.mute_local,
        "lockOnDisconnect": c.lock_on_disconnect,
        "lockOnConnect": c.lock_on_connect,
        "indicator": !c.hide_indicator,
        "privacyPolicy": privacy_policy(&c),
        "privacyMode": mode,
        "privacyBlock": block,
        "privacyAuto": c.privacy_auto,
        "privacyText": c.privacy_text,
        "canSet": !guest,
        "privacyImage": crate::overlay::privacy_image().is_some(),
    });
    if let Some(e) = error {
        v["error"] = json!(e);
    }
    v
}
