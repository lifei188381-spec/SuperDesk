//! 声音：被控端把系统声音（扬声器里放的）采下来编成 Opus 发给控制端；
//! 控制端的麦克风声音发过来，被控端解码后用系统默认的输出设备放出来。
//!
//! 平台部分（采集 / 播放）各自在 mac.rs、win.rs，对外统一成：
//!   open_capture(tx)：开始采集，把 48kHz 交错立体声的 f32 采样一块块送进 tx；返回值丢掉即停止
//!   Player::open()：打开默认输出设备；push 48kHz 交错立体声的 f32 采样
pub mod opus;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac as platform;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as platform;

use anyhow::Result;
use bytes::Bytes;
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};

pub const MIME_TYPE_OPUS: &str = "audio/opus";

/// 在 SDP 里登记的 Opus：48kHz 立体声、带内纠错
pub fn codec() -> RTCRtpCodecParameters {
    RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: MIME_TYPE_OPUS.to_owned(),
            clock_rate: 48000,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1".to_owned(),
            rtcp_feedback: vec![],
        },
        payload_type: 111,
        ..Default::default()
    }
}

/// 被控端发出去的声音轨。流标识和视频轨一样（"superdesk"），浏览器那边两条轨落在同一个 MediaStream 里，
/// 由同一个 <video> 元素播放，音画天然同步
pub fn new_track() -> Result<Arc<TrackLocalStaticSample>> {
    Ok(Arc::new(TrackLocalStaticSample::new(
        Instant::now(),
        MediaStreamTrack::new(
            "superdesk".into(),
            "sound".into(),
            "sound".into(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(rand::random::<u32>()), ..Default::default() },
                codec: codec().rtp_codec,
                ..Default::default()
            }],
        ),
    )?))
}

/// 编好的一个包；gap 是它前面那段“没有声音、没发包”的时长（RTP 时间戳要跟着跳过去）
struct Pkt {
    data: Vec<u8>,
    gap: Duration,
}

/// 开始发送系统声音。on：控制端的开关（关掉时连采集都停）；stop：会话结束
pub fn start_send(track: Arc<TrackLocalStaticSample>, pt: u8, ssrc: u32, on: Arc<AtomicBool>, stop: Arc<AtomicBool>) {
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (track, pt, ssrc, on, stop);
        return;
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        let (tx, mut rx) = mpsc::channel::<Pkt>(50);
        let stop2 = stop.clone();
        if let Err(e) = std::thread::Builder::new().name("audio-cap".into()).spawn(move || capture_thread(tx, on, stop2)) {
            log::warn!("启动声音线程失败：{e}");
            return;
        }
        tokio::spawn(async move {
            let frame = Duration::from_millis(20);
            while let Some(p) = rx.recv().await {
                let now = Instant::now();
                let w = track.sample_writer(ssrc, pt);
                if !p.gap.is_zero() {
                    // 空的样本不发包，只把时间戳往前推（和视频那边的做法一样）
                    let _ = w.write_sample(&Sample { data: Bytes::new(), duration: p.gap, ..Sample::new(now) }).await;
                }
                if let Err(e) = track.sample_writer(ssrc, pt).write_sample(&Sample { data: Bytes::from(p.data), duration: frame, ..Sample::new(now) }).await {
                    log::debug!("写声音包失败：{e}");
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                }
            }
        });
    }
}

#[cfg(any(target_os = "macos", windows))]
fn capture_thread(tx: mpsc::Sender<Pkt>, on: Arc<AtomicBool>, stop: Arc<AtomicBool>) {
    let mut enc = match opus::Encoder::new(96_000) {
        Ok(e) => e,
        Err(e) => {
            log::warn!("{e:#}");
            return;
        }
    };
    let frame_len = opus::FRAME * opus::CHANNELS;
    let frame_dur = Duration::from_millis(20);
    let mut fails = 0u32;
    while !stop.load(Ordering::Relaxed) {
        if !on.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let (ctx, crx) = std::sync::mpsc::channel::<Vec<f32>>();
        let started = Instant::now();
        let cap = match platform::open_capture(ctx) {
            Ok(c) => {
                if fails == 0 {
                    log::info!("开始采集系统声音");
                }
                c
            }
            Err(e) => {
                fails += 1;
                if fails <= 3 {
                    log::warn!("采集系统声音失败：{e:#}");
                }
                // 过一会儿再试（比如默认输出设备刚被拔掉）
                for _ in 0..30 {
                    if stop.load(Ordering::Relaxed) || !on.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                continue;
            }
        };
        let mut buf: Vec<f32> = Vec::with_capacity(frame_len * 4);
        // 已经发出去的声音“播到”的时刻：新来的声音明显晚于它，说明中间有一段没声音（Windows 上没东西在放时采集不出数据）
        let mut media_end: Option<Instant> = None;
        let mut gap = Duration::ZERO;
        let mut silent = 0u32;
        loop {
            if stop.load(Ordering::Relaxed) || !on.load(Ordering::Relaxed) {
                break;
            }
            let chunk = match crx.recv_timeout(Duration::from_millis(200)) {
                Ok(c) => c,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => {
                    log::info!("系统声音采集中断，稍后重开");
                    break;
                }
            };
            let now = Instant::now();
            let chunk_dur = Duration::from_secs_f64(chunk.len() as f64 / 2.0 / 48_000.0);
            match media_end {
                None => media_end = Some(now.checked_sub(chunk_dur).unwrap_or(now)),
                Some(end) if now > end + chunk_dur + Duration::from_millis(150) => {
                    let skip = now - chunk_dur - end;
                    gap += skip;
                    media_end = Some(end + skip);
                }
                _ => {}
            }
            buf.extend_from_slice(&chunk);
            let mut off = 0;
            while buf.len() - off >= frame_len {
                let pcm = &buf[off..off + frame_len];
                off += frame_len;
                media_end = media_end.map(|e| e + frame_dur);
                // 连续 1 秒全是静音就不再发包（只记下时长），省流量
                if pcm.iter().all(|v| v.abs() < 1e-5) {
                    silent += 1;
                } else {
                    silent = 0;
                }
                if silent > 50 {
                    gap += frame_dur;
                    continue;
                }
                match enc.encode(pcm) {
                    Ok(data) => {
                        if tx.blocking_send(Pkt { data, gap: std::mem::take(&mut gap) }).is_err() {
                            return;
                        }
                    }
                    Err(e) => log::debug!("{e:#}"),
                }
            }
            buf.drain(..off);
        }
        drop(cap);
        // 刚开就断（比如这台电脑没有声音输出设备）：越等越久再试，最长 1 分钟，日志也只在第一次记
        if started.elapsed() < Duration::from_secs(3) {
            fails += 1;
            let wait = Duration::from_secs((1u64 << fails.min(6)).min(60));
            let until = Instant::now() + wait;
            while Instant::now() < until && !stop.load(Ordering::Relaxed) && on.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
            }
        } else {
            fails = 0;
            log::info!("停止采集系统声音");
        }
    }
}

/// 播放控制端发来的麦克风声音（会话里每条收到的音轨调一次）
pub async fn play_remote(track: Arc<dyn TrackRemote>) {
    if track.kind().await != RtpCodecKind::Audio {
        return;
    }
    log::info!("对端发来了一条音轨（麦克风）");
    let (tx, rx) = std::sync::mpsc::channel::<(u16, Vec<u8>)>();
    if std::thread::Builder::new().name("audio-play".into()).spawn(move || playback_thread(rx)).is_err() {
        return;
    }
    while let Some(ev) = track.poll().await {
        if let TrackRemoteEvent::OnRtpPacket(p) = ev {
            if p.payload.is_empty() || tx.send((p.header.sequence_number, p.payload.to_vec())).is_err() {
                continue;
            }
        }
    }
}

fn playback_thread(rx: std::sync::mpsc::Receiver<(u16, Vec<u8>)>) {
    let mut dec = match opus::Decoder::new() {
        Ok(d) => d,
        Err(e) => {
            log::warn!("{e:#}");
            return;
        }
    };
    let mut player: Option<Player> = None;
    let mut last_seq: Option<u16> = None;
    let mut last_frames = opus::FRAME;
    let mut last_pkt = Instant::now();
    let (mut decoded, mut recovered, mut report_at) = (0u64, 0u64, Instant::now());
    let mut pcm = Vec::with_capacity(opus::FRAME * 2 * 4);
    loop {
        let (seq, data) = match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(x) => x,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // 控制端关了麦克风：过一会儿把输出设备也关掉
                if player.is_some() && last_pkt.elapsed() > Duration::from_secs(3) {
                    player = None;
                    last_seq = None;
                    log::info!("麦克风声音停了，关闭播放（共解出 {decoded} 帧）");
                }
                continue;
            }
            Err(_) => break,
        };
        last_pkt = Instant::now();
        pcm.clear();
        let frames = opus::packet_frames(&data);
        if let Some(prev) = last_seq {
            let lost = seq.wrapping_sub(prev).wrapping_sub(1);
            if lost >= 0x8000 {
                continue; // 迟到的旧包，已经补过了
            }
            if lost > 0 && lost < 10 {
                // 前面丢的几个先用丢包补偿填上，紧挨着的最后一个用这个包里带的冗余数据恢复
                for _ in 1..lost {
                    let _ = dec.decode(None, false, last_frames, &mut pcm);
                }
                if dec.decode(Some(&data), true, frames, &mut pcm).is_ok() {
                    recovered += 1;
                }
            }
        }
        last_seq = Some(seq);
        last_frames = frames;
        if let Err(e) = dec.decode(Some(&data), false, frames, &mut pcm) {
            log::debug!("{e:#}");
            continue;
        }
        decoded += 1;
        if report_at.elapsed() > Duration::from_secs(5) {
            report_at = Instant::now();
            log::info!("麦克风声音：已解出 {decoded} 帧（纠错恢复 {recovered} 帧），播放{}", if player.is_some() { "中" } else { "设备没打开" });
        }
        if player.is_none() {
            match Player::open() {
                Ok(p) => {
                    log::info!("开始播放控制端的麦克风声音");
                    player = Some(p);
                }
                Err(e) => {
                    log::warn!("打开声音输出设备失败：{e:#}");
                    // 隔一阵再试，别每个包都试一次
                    last_pkt = Instant::now();
                }
            }
        }
        if let Some(p) = &player {
            p.push(&pcm);
        }
    }
}

/// 播放用的缓冲：解码线程往里放，系统的播放回调从里面取。
/// 里面存的已经是输出设备要的格式（采样率、声道数），f32
pub(crate) struct Ring {
    q: Mutex<VecDeque<f32>>,
    /// 设备的声道数和采样率
    pub channels: usize,
    pub rate: u32,
    /// 还没开始放（攒够一点再放，避免一开始就断断续续）
    primed: AtomicBool,
}

impl Ring {
    pub fn new(channels: usize, rate: u32) -> Self {
        Self { q: Mutex::new(VecDeque::new()), channels, rate, primed: AtomicBool::new(false) }
    }
    fn ms(&self, n: usize) -> usize {
        self.rate as usize * self.channels * n / 1000
    }
    pub fn push(&self, data: &[f32]) {
        let mut q = self.q.lock().unwrap();
        q.extend(data.iter().copied());
        // 积压超过 200 毫秒（网络抖完一阵子集中到达，或者设备时钟偏慢）：丢掉旧的，只留 60 毫秒，保证延迟不越积越大
        if q.len() > self.ms(200) {
            let keep = self.ms(60) / self.channels * self.channels;
            let drop = q.len() - keep;
            q.drain(..drop);
        }
    }
    /// 取满 out（不够就补静音）
    pub fn pull(&self, out: &mut [f32]) {
        let mut q = self.q.lock().unwrap();
        if !self.primed.load(Ordering::Relaxed) {
            if q.len() < self.ms(40) {
                out.fill(0.0);
                return;
            }
            self.primed.store(true, Ordering::Relaxed);
        }
        let n = out.len().min(q.len());
        for (o, v) in out.iter_mut().zip(q.drain(..n)) {
            *o = v;
        }
        out[n..].fill(0.0);
        if n < out.len() {
            // 放空了：重新攒一点再放
            self.primed.store(false, Ordering::Relaxed);
        }
    }
}

/// 默认输出设备
pub struct Player {
    ring: Arc<Ring>,
    resampler: Mutex<Resampler>,
    _dev: platform_player::Handle,
}

#[cfg(any(target_os = "macos", windows))]
use platform as platform_player;
#[cfg(not(any(target_os = "macos", windows)))]
mod platform_player {
    pub struct Handle;
    pub fn open_player() -> anyhow::Result<(Handle, std::sync::Arc<super::Ring>)> {
        Err(anyhow::anyhow!("这个系统还不支持播放声音"))
    }
}

impl Player {
    pub fn open() -> Result<Self> {
        let (dev, ring) = platform_player::open_player()?;
        let resampler = Mutex::new(Resampler::new(48_000, ring.rate));
        Ok(Self { ring, resampler, _dev: dev })
    }
    /// pcm：48kHz 交错立体声
    pub fn push(&self, pcm: &[f32]) {
        let mut st = Vec::with_capacity(pcm.len() * 2);
        self.resampler.lock().unwrap().process(pcm, &mut st);
        let ch = self.ring.channels;
        if ch == 2 {
            self.ring.push(&st);
            return;
        }
        // 设备不是立体声：单声道取平均，多声道把左右放进前两个声道、其余补零
        let mut out = Vec::with_capacity(st.len() / 2 * ch);
        for f in st.chunks_exact(2) {
            if ch == 1 {
                out.push((f[0] + f[1]) * 0.5);
            } else {
                out.extend_from_slice(f);
                out.extend(std::iter::repeat_n(0.0, ch - 2));
            }
        }
        self.ring.push(&out);
    }
}

/// 交错立体声的线性插值重采样（语音、提示音这类用途足够了）
pub(crate) struct Resampler {
    step: f64,
    pos: f64,
    prev: [f32; 2],
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self { step: from as f64 / to.max(1) as f64, pos: 0.0, prev: [0.0; 2] }
    }
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if (self.step - 1.0).abs() < 1e-9 {
            out.extend_from_slice(input);
            return;
        }
        let n = input.len() / 2;
        if n == 0 {
            return;
        }
        let frame = |i: isize, c: usize| if i < 0 { self.prev[c] } else { input[i as usize * 2 + c] };
        // pos 是相对本块开头的位置，-1 表示上一块的最后一帧
        while self.pos < (n - 1) as f64 {
            let i = self.pos.floor();
            let t = (self.pos - i) as f32;
            let i = i as isize;
            for c in 0..2 {
                let (a, b) = (frame(i, c), frame(i + 1, c));
                out.push(a + (b - a) * t);
            }
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.prev = [input[(n - 1) * 2], input[(n - 1) * 2 + 1]];
    }
}

/// 把设备采到的任意声道数的交错数据转成立体声
#[allow(dead_code)]
pub(crate) fn to_stereo(data: &[f32], channels: usize, out: &mut Vec<f32>) {
    match channels {
        0 => {}
        1 => data.iter().for_each(|v| out.extend_from_slice(&[*v, *v])),
        2 => out.extend_from_slice(data),
        n => data.chunks_exact(n).for_each(|f| out.extend_from_slice(&f[..2])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resample_len() {
        let mut r = Resampler::new(44_100, 48_000);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.process(&vec![0.5f32; 441 * 2], &mut out);
        }
        let frames = out.len() / 2;
        assert!((frames as i64 - 48_000).abs() < 5, "{frames}");
        assert!(out.iter().all(|v| (*v - 0.5).abs() < 1e-6 || *v == 0.0));
    }
}
