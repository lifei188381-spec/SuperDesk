//! 弱网相关：前向纠错（FlexFEC）、重传缓存、自动码率 / 帧率的决策。
//!
//! - 前向纠错：按对端回报的丢包率自适应地发 FlexFEC-03 修复包（单独的 SSRC，浏览器原生支持），
//!   线路干净时不发、一点开销都没有；丢包越多修复包占比越高。每帧结束（RTP marker）就出一组修复包，
//!   不等凑满固定个数，丢的包当场就能补回来，不用等一个往返去重传。
//! - 重传缓存：默认的 1024 个包在高码率时只够存几百毫秒，关键帧一大、往返一长，对端要重传的包已经被挤掉了，
//!   只能再要关键帧。这里加到 4096。
//! - 自动码率：区分“线路被挤爆了”（往返时间涨、丢包随码率涨）和“线路本来就有随机丢包”（无线、跨境线路），
//!   前者快速降，后者不降码率、交给前向纠错和重传去扛。
use rtc::interceptor::{AttributedPacket, FlexFec03Encoder, Interceptor, Packet, Registry, Slot, StreamInfo, TaggedPacket};
use rtc::interceptor::{NackGeneratorBuilder, NackResponderBuilder, ReceiverReportBuilder, SenderReportBuilder};
use rtc::peer_connection::configuration::interceptor_registry::{configure_simulcast_extension_headers, configure_twcc_receiver_only};
use rtc::peer_connection::configuration::media_engine::{MediaEngine, MIME_TYPE_FLEX_FEC03};
use rtc::rtp_transceiver::rtp_sender::{RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use rtc::rtcp::transport_feedbacks::transport_layer_nack::TransportLayerNack;
use rtc::sansio::Protocol;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// 重传缓存的包数（必须是 2 的幂）。1500 字节一个包时约 6MB，20Mbps 下能存 2 秒多
const NACK_BUFFER: u16 = 4096;
/// 一组修复包最多保护这么多个媒体包（关键帧会被切成几组）
const FEC_MAX_BLOCK: usize = 48;
/// 前向纠错用的负载类型（和其他编码的编号不冲突即可）
const FEC_PT: u8 = 118;

/// 自动码率和前向纠错之间共享的控制量
#[derive(Default)]
pub struct FecCtl {
    /// 修复包相对媒体包的比例（百分比），0 表示不发
    pub pct: AtomicU32,
    /// 累计发出的修复包数（给监测卡片看）
    pub sent: AtomicU64,
    /// 累计发出的媒体包数、对端要求重传过的不同包数。两者之比就是线路的原始丢包率：
    /// 对端的接收报告里的丢包是重传补上之后的，往返短时几乎总是 0，用它决定纠错强度会一直不开
    pub media: AtomicU64,
    pub nacked: AtomicU64,
}

/// 告诉媒体引擎我们能发 FlexFEC-03：offer 里会多出一条修复流（a=ssrc-group:FEC-FR）。
/// 浏览器不支持的话应答里没有它，下面的拦截器就不会绑定，等于没开
pub fn register_fec(media: &mut MediaEngine) -> rtc::shared::error::Result<()> {
    media.register_codec(
        RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec {
                mime_type: MIME_TYPE_FLEX_FEC03.to_owned(),
                clock_rate: 90000,
                channels: 0,
                sdp_fmtp_line: "repair-window=10000000".to_owned(),
                rtcp_feedback: vec![],
            },
            payload_type: FEC_PT,
        },
        RtpCodecKind::Video,
    )
}

/// 和 rtc 自带的 register_default_interceptors 一样（重传、接收端带宽反馈、收发报告），
/// 只是重传缓存更大，并多一个自适应前向纠错
pub fn registry(media: &mut MediaEngine, fec: Arc<FecCtl>) -> rtc::shared::error::Result<Registry> {
    for p in ["", "pli"] {
        media.register_feedback(RTCPFeedback { typ: "nack".into(), parameter: p.into() }, RtpCodecKind::Video);
    }
    configure_simulcast_extension_headers(media)?;
    let r = Registry::new()
        .with(Slot::NackResponder, NackResponderBuilder::new().with_size(NACK_BUFFER).build())
        .with(Slot::NackGenerator, NackGeneratorBuilder::new().build());
    let r = configure_twcc_receiver_only(r, media)?;
    Ok(r.with(Slot::ReceiverReport, ReceiverReportBuilder::new().build())
        .with(Slot::SenderReport, SenderReportBuilder::new().build())
        .with(Slot::FecEncoder, AdaptiveFec::new(fec)))
}

/// 丢包率 → 修复包比例。按“扛得住这么多随机丢包”来配，略留余量
pub fn fec_pct_for(loss: f64) -> u32 {
    match loss {
        l if l < 0.005 => 0,
        l if l < 0.02 => 10,
        l if l < 0.05 => 20,
        l if l < 0.10 => 30,
        l if l < 0.20 => 45,
        _ => 50,
    }
}

/// 纠错强度的调节：要加立刻加；要减得连续 8 秒都觉得该减才减一档。
/// 开了纠错以后被它补回来的包对端不再要求重传，量出来的丢包会变少，不这样就会开了关、关了开
#[derive(Default)]
pub struct FecLevel {
    pub pct: u32,
    calm: u32,
}

impl FecLevel {
    pub fn update(&mut self, loss: f64) -> u32 {
        let want = fec_pct_for(loss);
        if want >= self.pct {
            self.pct = want;
            self.calm = 0;
        } else {
            self.calm += 1;
            if self.calm >= 8 {
                self.calm = 0;
                self.pct = fec_pct_for_step_down(self.pct);
            }
        }
        self.pct
    }
}

fn fec_pct_for_step_down(pct: u32) -> u32 {
    match pct {
        p if p > 30 => 30,
        p if p > 20 => 20,
        p if p > 10 => 10,
        _ => 0,
    }
}

struct Protected {
    enc: FlexFec03Encoder,
    block: Vec<rtc::rtp::Packet>,
}

/// 自适应 FlexFEC 发送端。和 rtc 自带的 FlexFec03SendInterceptor 的区别：
/// 保护比例运行中可调（为 0 时完全不发），每帧结束就出修复包，不等凑满固定个数
pub struct AdaptiveFec {
    ctl: Arc<FecCtl>,
    streams: HashMap<u32, Protected>,
    nacked_seen: std::collections::HashSet<u16>,
    nacked_order: VecDeque<u16>,
    read_queue: VecDeque<TaggedPacket>,
    write_queue: VecDeque<TaggedPacket>,
}

impl AdaptiveFec {
    pub fn new(ctl: Arc<FecCtl>) -> Self {
        Self { ctl, streams: HashMap::new(), nacked_seen: Default::default(), nacked_order: VecDeque::new(), read_queue: VecDeque::new(), write_queue: VecDeque::new() }
    }
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for AdaptiveFec {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        // 数一数对端要求重传了多少个不同的包（同一个包没等到会再要，只算一次）
        if let Packet::Rtcp(pkts) = &msg.message.packet {
            for p in pkts {
                let Some(n) = p.as_any().downcast_ref::<TransportLayerNack>() else { continue };
                if !self.streams.contains_key(&n.media_ssrc) {
                    continue;
                }
                for pair in &n.nacks {
                    for seq in pair.packet_list() {
                        if self.nacked_seen.insert(seq) {
                            self.nacked_order.push_back(seq);
                            self.ctl.nacked.fetch_add(1, Ordering::Relaxed);
                            if self.nacked_order.len() > 4096 {
                                if let Some(old) = self.nacked_order.pop_front() {
                                    self.nacked_seen.remove(&old);
                                }
                            }
                        }
                    }
                }
            }
        }
        self.read_queue.push_back(msg);
        Ok(())
    }
    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read_queue.pop_front()
    }
    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        let Packet::Rtp(p) = &msg.message.packet else {
            self.write_queue.push_back(msg);
            return Ok(());
        };
        let Some(s) = self.streams.get_mut(&p.header.ssrc) else {
            self.write_queue.push_back(msg);
            return Ok(());
        };
        self.ctl.media.fetch_add(1, Ordering::Relaxed);
        let pct = self.ctl.pct.load(Ordering::Relaxed);
        if pct == 0 {
            s.block.clear();
            self.write_queue.push_back(msg);
            return Ok(());
        }
        // 序号不连续（不该发生，保险起见）就从这个包重新开始一组
        if s.block.last().is_some_and(|l| l.header.sequence_number.wrapping_add(1) != p.header.sequence_number) {
            s.block.clear();
        }
        // 只记长度为 0 的“推进时钟”空包不需要保护（实际上打包器不会为空帧出包）
        if !p.payload.is_empty() {
            s.block.push(p.clone());
        }
        let (now, transport, marker) = (msg.now, msg.transport, p.header.marker);
        self.write_queue.push_back(msg);
        if !s.block.is_empty() && (marker || s.block.len() >= FEC_MAX_BLOCK) {
            let n = s.block.len() as u32;
            let k = (n * pct).div_ceil(100).clamp(1, n);
            let repair = s.enc.encode(&s.block, k);
            s.block.clear();
            self.ctl.sent.fetch_add(repair.len() as u64, Ordering::Relaxed);
            for r in repair {
                self.write_queue.push_back(TaggedPacket { now, transport, message: AttributedPacket::new(Packet::Rtp(r)) });
            }
        }
        Ok(())
    }
    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write_queue.pop_front()
    }
}

impl Interceptor for AdaptiveFec {
    fn bind_local_stream(&mut self, info: &StreamInfo) {
        if let (Some(ssrc), Some(pt)) = (info.ssrc_fec, info.payload_type_fec) {
            log::info!("前向纠错已协商：媒体 SSRC {} → 修复 SSRC {ssrc}（负载类型 {pt}）", info.ssrc);
            let enc = FlexFec03Encoder::new(pt, ssrc).with_base_sequence_number(rand::random());
            self.streams.insert(info.ssrc, Protected { enc, block: Vec::new() });
        }
    }
    fn unbind_local_stream(&mut self, info: &StreamInfo) {
        self.streams.remove(&info.ssrc);
    }
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}

/// 自动码率的决策（纯计算，便于单测）。每收到一份新的接收报告调用一次 `on_report`
pub struct RateCtl {
    pub cur: f64,
    /// 上一份报告之后码率的去向（见 on_report）
    pub why: &'static str,
    /// 上次因为拥塞降码率时的码率：线路大概就能扛这么多。接近它时放慢试探
    ceiling: f64,
    min_rtt: f64,
    clean: u32,
    /// 连续几份报告的丢包比随机丢包多出一截（拥塞造成的丢包是持续的，随机波动不会接连出现）
    over: u32,
    /// 连续几份报告的往返时间明显变长（见 on_report 里的 queued）
    q_run: u32,
    /// 最近几份报告的丢包率：取其中最小的当作“线路本身的随机丢包”
    recent: VecDeque<f64>,
    /// 平滑后的丢包率（给前向纠错和帧率用）
    pub loss_avg: f64,
    /// 因丢包降码率之后的“验证”：降之前的码率和丢包水平，以及降之后攒了几份报告、丢包合计
    probe: Option<(f64, f64, u32, f64)>,
    /// “丢包与码率无关”模式还剩几份报告，以及这种情况下线路本身的丢包水平
    nc: u32,
    nc_level: f64,
    /// 最近几秒实际发出去的码率（kbps）里最高的那个；0 = 调用方没给（按老规矩走）。见 `set_sent`
    sent: f64,
    /// 现在这个分辨率跑满目标帧率要多少码率（kbps）；0 = 调用方没给（快车道按老的固定门槛走）。见 `set_need`
    need: f64,
}

/// 判定“丢包与码率无关”后，这么多份报告（约每秒一份）里不因丢包降码率
const NC_REPORTS: u32 = 30;

impl RateCtl {
    pub fn new(start: f64) -> Self {
        Self { cur: start, why: "", ceiling: f64::MAX, min_rtt: f64::MAX, clean: 0, over: 0, q_run: 0, recent: VecDeque::new(), loss_avg: 0.0, probe: None, nc: 0, nc_level: 0.0, sent: 0.0, need: 0.0 }
    }

    /// 告诉它最近实际发了多少（kbps，取最近几秒的峰值）。目标码率只是上限，画面不怎么动时编码器用不到：
    /// 实测过目标一路涨到 50M、实际只发几百 k，画面一动瞬间冲到十几 M，把只有 8M 上行的线路打穿（一半的包要重传），
    /// 而这时“降码率”是从 50M 往下降，实际发的一点没少，丢包不见好，又被判成“丢包与码率无关”、码率恢复到顶，画面彻底卡死。
    /// 所以：往上加不超过实际用到的两倍（没被用到的码率等于没验证过）；往下降从实际在发的码率算起
    pub fn set_sent(&mut self, kbps: f64) {
        self.sent = kbps.max(0.0);
    }

    /// 告诉它现在这个分辨率跑满目标帧率要多少码率（kbps，用 `need_kbps` 算）。快车道的门槛据此放宽：
    /// 固定的 12M 是按 2K 定的，4K 每帧要的码率是 2K 的两倍多，画面不动时目标停在 12M，帧率上限只有 48
    pub fn set_need(&mut self, kbps: f64) {
        self.need = kbps.max(0.0);
    }

    /// 快车道里“没用到也允许加到”的码率：一般是 FAST_FREE_KBPS；往返极短（局域网）而这个分辨率跑满帧率要得更多时，
    /// 放到够跑满帧率为止（封顶 FAST_FREE_MAX_KBPS）。同城公网（十几到几十毫秒）上行未必有这么多，仍用老门槛
    fn fast_free(&self, rtt: f64) -> f64 {
        if rtt < FAST_LAN_RTT && self.need > FAST_FREE_KBPS {
            self.need.min(FAST_FREE_MAX_KBPS)
        } else {
            FAST_FREE_KBPS
        }
    }

    /// 降码率的起点：目标比实际发的高出一截时，从实际发的算
    fn cut_base(&self, cur: f64) -> f64 {
        // 画面静止时实际发的接近 0：不能因此把目标一下砍到底，起点最低按起步码率算
        if self.sent > 0.0 { cur.min((self.sent * 1.1).max(START_KBPS)) } else { cur }
    }

    /// 线路本身的随机丢包率估计：最近 6 份报告（含这一份之前的）里最小的那个。
    /// 码率冲过了线路容量时丢包会随码率涨上去，降下来以后又会回到 0，最小值留在低处，不会把拥塞误当成随机丢包；
    /// 无线、跨境线路的随机丢包降了码率也不会消失，最小值就停在那个水平
    pub fn base_loss(&self) -> f64 {
        // 刚开始报告还少，看不出线路本身丢多少：按 0 算（一上来就冲过线路容量时要能降下来）
        if self.recent.len() < 3 {
            return 0.0;
        }
        self.recent.iter().copied().fold(f64::MAX, f64::min)
    }

    /// loss：这一段的丢包率（0~1），rtt：往返时间（秒，0 表示还没测出来），返回新码率
    pub fn on_report(&mut self, loss: f64, rtt: f64, floor: f64, max: f64) -> f64 {
        let before = self.cur;
        let r = self.decide(loss, rtt, floor, max);
        // 这一份报告之后码率为什么没往上走，随 hstat 报给控制端和诊断（查“码率升得慢”用）
        self.why = if r > before {
            "加"
        } else if r < before {
            "降"
        } else if r >= max {
            "到上限"
        } else if loss > 0.0 {
            "有丢包不加"
        } else if self.ceiling < f64::MAX {
            "出过问题慢加"
        } else if rtt <= 0.0 {
            "没测到往返"
        } else if rtt >= FAST_RTT {
            "往返长没用到不加"
        } else {
            "没用到不加"
        };
        r
    }

    fn decide(&mut self, loss: f64, rtt: f64, floor: f64, max: f64) -> f64 {
        let cur = self.cur.clamp(floor, max);
        self.loss_avg = if self.loss_avg == 0.0 { loss } else { self.loss_avg * 0.6 + loss * 0.4 };
        let base = self.base_loss();
        self.recent.push_back(loss);
        while self.recent.len() > 6 {
            self.recent.pop_front();
        }
        if rtt > 0.0 {
            self.min_rtt = self.min_rtt.min(rtt);
        }
        // 排队了：往返时间比最低时多出 100 毫秒以上、且超过一倍半，说明线路上积了包
        // 两种情况不算：
        // - 我们几乎没在发（画面静止，每秒不到 1M）：这点流量积不出 100 毫秒的队，往返变长是线路自己的事（无线网抖一下）；
        // - 只有一份报告这样：无线网偶尔一个包晚到很常见，真排队是持续的。
        // 实测小米平板连局域网里的电脑：画面静止时往返从 30 毫秒跳了一下到 127 毫秒，目标码率从 12M 被砍到 1.8M，
        // 而且记成了“线路上限”，之后再也回不去，帧率上限一直压在 12 帧
        let slow = rtt > 0.0 && self.min_rtt < f64::MAX && rtt - self.min_rtt > 0.1 && rtt > self.min_rtt * 1.5;
        // 第三种不算的情况（0.12.100 实测，局域网 2K）：目标 13.7M、实际只发 1.2M，无线网顿了两秒（连着两次往返 102、607 毫秒，
        // 一个包没丢），被当成排队把目标砍到 2.1M，还记成了线路上限，帧率上限从 120 掉到 21 再也没回去。
        // 实际发的还不到目标的三成时，线路上的队不是我们的流量排出来的，降目标码率也不会让实际发的变少
        let idle = self.sent > 0.0 && self.sent < (cur * 0.3).max(1000.0);
        self.q_run = if slow && !idle { self.q_run + 1 } else { 0 };
        let queued = self.q_run >= 2;
        let excess = loss - base;
        let mean = self.recent.iter().sum::<f64>() / self.recent.len() as f64;
        // 丢包与码率无关（运营商对 UDP 一阵一阵地丢、无线干扰）：降码率换不来丢包减少，只会让画面糊。
        // 这段时间里只在真排队（往返变长）或丢包明显高过那时的水平（码率涨过了线路容量）时才降，丢的包交给纠错
        if self.nc > 0 {
            self.nc -= 1;
            let next = if queued || loss > 0.6 {
                self.clean = 0;
                cur * 0.85
            } else if self.recent.len() >= 4 && mean > self.nc_level * 1.5 + 0.05 {
                // 丢包随码率涨上去了：这回是真拥塞，退出这个模式，按拥塞处理
                self.nc = 0;
                self.clean = 0;
                self.ceiling = cur;
                cur * 0.85
            } else {
                self.clean += 1;
                let step = if cur > self.ceiling * 0.8 { 1.04 } else { 1.08 };
                let unused = self.sent > 0.0 && cur > (self.sent * 2.0).max(START_KBPS);
                if self.clean > 2 && !unused { cur * step } else { cur }
            };
            self.cur = next.clamp(floor, max);
            return self.cur;
        }
        // 验证上一次因丢包降码率是否管用：降之后 6 份报告的平均丢包没比降之前少多少，就是“与码率无关”
        if let Some((rate, before, n, sum)) = self.probe.as_mut() {
            *n += 1;
            *sum += loss;
            if queued {
                self.probe = None;
            } else if *n >= 6 {
                let (rate, before, after) = (*rate, *before, *sum / *n as f64);
                self.probe = None;
                if before > 0.03 && after >= before * 0.6 {
                    log::info!("降码率后丢包没有减少（{:.0}% → {:.0}%）：判定为与码率无关的丢包，恢复到 {:.0}k，靠纠错扛", before * 100.0, after * 100.0, rate);
                    self.nc = NC_REPORTS;
                    self.nc_level = after.max(before);
                    self.ceiling = f64::MAX;
                    self.clean = 0;
                    self.cur = rate.max(cur).clamp(floor, max);
                    return self.cur;
                }
            }
        }
        // “多出一截”的门槛随线路本身的丢包水平放宽：随机丢包越多，每秒量出来的数跳得越厉害
        let over = loss > base * 2.0 + 0.02;
        self.over = if over { self.over + 1 } else { 0 };
        let next = if loss > 0.25 || excess > 0.10_f64.max(base * 2.0) {
            // 丢得很凶：按丢包率砍，最多砍一半
            self.clean = 0;
            self.ceiling = cur;
            let cur = self.cut_base(cur);
            self.ceiling = cur;
            if self.probe.is_none() {
                self.probe = Some((cur, mean, 0, 0.0));
            }
            cur * (1.0 - loss * 0.5).max(0.5)
        } else if queued {
            self.clean = 0;
            let cur = self.cut_base(cur);
            self.ceiling = cur;
            cur * 0.85
        } else if self.over >= 2 {
            // 比线路本身的随机丢包多了一截：码率可能刚好冲过了线路容量，小幅回退。
            // 门槛不能太低：每秒量出来的随机丢包本身就在上下跳（3% 的线路实测 2.5%~4.7%）。
            // 头几份报告还没学到随机丢包的水平，这时的回退不记成“线路上限”，免得之后一直小步慢涨
            self.clean = 0;
            let cur = self.cut_base(cur);
            if self.recent.len() > 3 {
                self.ceiling = cur;
            }
            if self.probe.is_none() {
                self.probe = Some((cur, mean, 0, 0.0));
            }
            cur * 0.92
        } else {
            if over {
                // 只多出来一次：先不动，看下一份
                self.clean = 0;
                return self.cur.clamp(floor, max);
            }
            self.clean += 1;
            // 线路状况会变，记住的上限每次放宽 2%
            self.ceiling *= 1.02;
            // 刚降过之后先稳两秒再往上探；离上次出问题的码率还远时每次加 8%，接近了只加 4%
            // 一次都没出过问题、这一份也一个包没丢（局域网、好线路）：起步阶段放开步子，每次加 20%，
            // 2.5M 到 10M 十来秒；以前每次 8% 要将近半分钟，开头那段画面是糊的
            let step = if self.ceiling >= f64::MAX && loss == 0.0 {
                1.2
            } else if cur > self.ceiling * 0.8 {
                1.04
            } else {
                1.08
            };
            // 快车道：往返很短、一个包没丢、从没出过问题（同城直连、局域网）。这种线路几乎总扛得住十几兆，
            // 却要从 2.5M 起步、画面不动时还不许加，实测连上后 60 秒帧率上限才从 22 爬到 120（2K 每帧要的码率高），
            // 一重连又从头来。快车道直接跳到 FAST_START_KBPS、每份报告都加，“没用到不加”的门槛也放到 FAST_FREE_KBPS
            // （局域网上按分辨率再放宽，见 fast_free）；
            // 真冲过了线路容量会丢包，上面的分支照常降下来
            let fast = self.ceiling >= f64::MAX && loss == 0.0 && rtt > 0.0 && rtt < FAST_RTT;
            let free = if fast { self.fast_free(rtt) } else { START_KBPS };
            // 第一份报告跳到门槛的一半（老门槛下就是 FAST_START_KBPS）。取整往上：调用方按整数 kbps 存目标再传回来，
            // 不取整时 4K 局域网的 7464.5 被截成 7464，下一份又判成“没到起步”跳回 7464.5，目标原地打转、
            // 帧率上限一直压在 30（0.12.112 实测 Mac mini 4K，卡了近三分钟，直到往返抖过 10 毫秒才脱出来）
            let start = (free / 2.0).max(FAST_START_KBPS).ceil();
            // 目标已经是实际用到的两倍以上：再加也没人用，先停在这儿，等画面动起来、真用上了再接着加
            let unused = self.sent > 0.0 && cur > (self.sent * 2.0).max(free);
            if fast && cur < start {
                start
            } else if (self.clean > 2 || fast) && !unused {
                cur * step
            } else {
                cur
            }
        };
        self.cur = next.clamp(floor, max);
        self.cur
    }
}

/// 起步码率（kbps）：实际用量再低，目标也允许加到这个数
pub const START_KBPS: f64 = 2500.0;
/// 快车道（见 RateCtl::on_report）：往返低于这个（秒）且不丢包
const FAST_RTT: f64 = 0.04;
/// 快车道第一份报告就跳到的码率（kbps）：2K 下帧率上限约 54
const FAST_START_KBPS: f64 = 6000.0;
/// 快车道里“没用到也允许加到”的码率（kbps）：2K 下帧率上限约 108，画面一动就有足够的码率，不用再等爬升
const FAST_FREE_KBPS: f64 = 12000.0;
/// 往返低于这个（秒）算局域网：快车道的门槛按分辨率放宽到够跑满目标帧率（4K 60 帧约 15M，4K 120 帧约 30M）
const FAST_LAN_RTT: f64 = 0.01;
/// 按分辨率放宽后的封顶（kbps）
const FAST_FREE_MAX_KBPS: f64 = 30000.0;

/// 每帧至少分到这么多比特每像素（屏幕内容，经验值）：帧率上限和快车道门槛都按它算
const BPP: f64 = 0.03;

/// 这个分辨率跑满 fps 帧要多少码率（kbps）：再低 `fps_cap` 就会限帧率
pub fn need_kbps(w: u32, h: u32, fps: u32) -> f64 {
    (w.max(1) * h.max(1)) as f64 * BPP * fps as f64 / 1000.0
}

/// 码率太低时降帧率保清晰度：每帧至少分到 BPP 这么多比特每像素。
/// 例：1080p、2Mbps → 约 32 帧；1Mbps → 约 16 帧；1440p、2.5Mbps → 约 22 帧。丢包很重时再压到 20 帧以内，给纠错和重传腾出带宽
pub fn fps_cap(kbps: u32, w: u32, h: u32, want: u32, loss: f64) -> u32 {
    let px = (w.max(1) * h.max(1)) as f64;
    // 四舍五入：刚好够 60 帧的码率，除出来是 59.99，截断成 59 就对不上屏幕的节拍了
    let by_rate = (kbps as f64 * 1000.0 / (px * BPP)).round() as u32;
    let mut fps = by_rate.clamp(10, want.max(10));
    if loss > 0.10 {
        fps = fps.min(20);
    }
    fps.min(want)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtt_spike_while_barely_sending_does_not_cut() {
        // 局域网 2K 120 帧，目标 13.7M、实际 1.2M，往返从 6 毫秒连着两份跳到 102、607 毫秒，不丢包：不能降
        let mut rc = RateCtl::new(13756.0);
        rc.set_need(need_kbps(2560, 1440, 120));
        rc.set_sent(1200.0);
        for _ in 0..6 {
            rc.on_report(0.0, 0.006, 300.0, 50_000.0);
        }
        let before = rc.cur;
        for rtt in [0.102, 0.102, 0.607, 0.607, 0.607] {
            rc.on_report(0.0, rtt, 300.0, 50_000.0);
        }
        assert!(rc.cur >= before, "不该降：{} → {}", before, rc.cur);
        // 真在用目标码率（发了 10M）时同样的往返上涨要降
        let mut busy = RateCtl::new(13756.0);
        busy.set_sent(10_000.0);
        for _ in 0..6 {
            busy.on_report(0.0, 0.006, 300.0, 50_000.0);
        }
        let before = busy.cur;
        for rtt in [0.102, 0.607, 0.607] {
            busy.on_report(0.0, rtt, 300.0, 50_000.0);
        }
        assert!(busy.cur < before, "该降：{} → {}", before, busy.cur);
    }

    #[test]
    fn fast_lane_ramps_quickly_even_when_idle() {
        // 同城直连：往返 6 毫秒、不丢包，画面不怎么动（每秒只发 500k）。几秒内就要到 12M 附近，而不是停在 2.5M
        let mut rc = RateCtl::new(2500.0);
        rc.set_sent(500.0);
        rc.on_report(0.0, 0.006, 300.0, 50_000.0);
        assert_eq!(rc.cur, FAST_START_KBPS);
        for _ in 0..5 {
            rc.on_report(0.0, 0.006, 300.0, 50_000.0);
        }
        assert!(rc.cur >= 10_000.0 && rc.cur <= FAST_FREE_KBPS * 1.2, "快车道 6 份报告后 {}", rc.cur);
        // 用户上限低于起步码率时不能超过上限
        let mut low = RateCtl::new(2000.0);
        low.on_report(0.0, 0.006, 300.0, 3000.0);
        assert!(low.cur <= 3000.0);
        // 往返长（跨省）不走快车道：第一份报告不跳
        let mut far = RateCtl::new(2500.0);
        far.set_sent(500.0);
        far.on_report(0.0, 0.06, 300.0, 50_000.0);
        assert_eq!(far.cur, 2500.0);
    }

    #[test]
    fn fast_lane_scales_with_resolution_on_lan() {
        // 4K 60 帧、局域网（往返 3 毫秒）、画面不怎么动：门槛放到够跑满 60 帧，不再停在 12M（帧率上限 48）
        let need = need_kbps(3840, 2160, 60);
        let run = |need: f64, rtt: f64| {
            let mut rc = RateCtl::new(2500.0);
            rc.set_sent(500.0);
            rc.set_need(need);
            let first = rc.on_report(0.0, rtt, 300.0, 50_000.0);
            for _ in 0..9 {
                rc.on_report(0.0, rtt, 300.0, 50_000.0);
            }
            (first, rc.cur)
        };
        let (first, cur) = run(need, 0.003);
        assert_eq!(first, (need / 2.0).ceil());
        assert!(cur >= need && cur <= need * 1.2, "4K 局域网 10 份报告后 {cur}");
        assert_eq!(fps_cap(cur as u32, 3840, 2160, 60, 0.0), 60);
        // 4K 120 帧要 30M 左右：封顶 FAST_FREE_MAX_KBPS
        let (_, cur) = run(need_kbps(3840, 2160, 120), 0.003);
        assert!(cur >= 25_000.0 && cur <= FAST_FREE_MAX_KBPS * 1.2, "4K 120 帧 {cur}");
        // 同城公网（往返 20 毫秒）：4K 也还是老门槛
        let (first, cur) = run(need, 0.02);
        assert_eq!(first, FAST_START_KBPS);
        assert!(cur <= FAST_FREE_KBPS * 1.2, "同城 4K {cur}");
        // 2K 60 帧、1080p：要的不到 12M，局域网上和以前一样
        for n in [need_kbps(2560, 1440, 60), need_kbps(1920, 1080, 120)] {
            let (first, cur) = run(n, 0.003);
            assert_eq!(first, FAST_START_KBPS);
            assert!(cur >= 10_000.0 && cur <= FAST_FREE_KBPS * 1.2, "2K 及以下 {cur}");
        }
    }

    #[test]
    fn fast_start_survives_integer_target() {
        // session.rs 每轮把目标按 u32 存起来再写回 rc.cur：起步值是小数时不能因截断原地打转
        let mut rc = RateCtl::new(2500.0);
        rc.set_sent(2000.0);
        rc.set_need(need_kbps(3840, 2160, 60) as u32 as f64);
        let mut cur = 2500u32;
        for _ in 0..6 {
            cur = rc.on_report(0.0, 0.006, 300.0, 50_000.0) as u32;
            rc.cur = cur as f64;
        }
        assert!(cur as f64 > need_kbps(3840, 2160, 60) / 2.0 * 1.5, "4K 局域网 6 份报告后目标还在 {cur}");
        assert_eq!(fps_cap(cur, 3840, 2160, 60, 0.0), 60);
    }

    #[test]
    fn random_loss_does_not_starve_bitrate() {
        // 线路固定有 10% 随机丢包、往返稳定：码率不能一路被砍到底
        // 每秒量出来的丢包率在 0.6 倍到 1.4 倍之间跳
        for base in [0.03, 0.10] {
            let mut rc = RateCtl::new(2500.0);
            let mut seed = 7u32;
            for _ in 0..60 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let jitter = 0.6 + 0.8 * (seed >> 8) as f64 / (1u32 << 24) as f64;
                rc.on_report(base * jitter, 0.05, 300.0, 10_000.0);
            }
            assert!(rc.cur > 4000.0, "随机丢包 {base}：码率被砍到 {}", rc.cur);
        }
    }

    #[test]
    fn bursty_loss_does_not_starve_bitrate() {
        // 运营商对 UDP 一阵一阵地丢（实测 lf、FlyLi 晚上：几秒 0%，再几秒 30%~40%），和发多快无关、往返也不涨。
        // 降码率换不来丢包减少，只会让画面糊：码率不能一直被压在起步附近
        let mut rc = RateCtl::new(2500.0);
        for i in 0..180 {
            let loss = if i % 7 >= 4 { 0.3 } else { 0.0 };
            rc.on_report(loss, 0.04, 300.0, 20_000.0);
        }
        assert!(rc.cur > 6000.0, "阵发丢包把码率压到了 {}", rc.cur);
    }

    #[test]
    fn congestion_with_bursts_still_backs_off() {
        // 真拥塞（超出线路容量的部分全丢）叠加阵发随机丢包：仍然要收敛在容量附近
        let mut rc = RateCtl::new(2500.0);
        let mut over = 0;
        for i in 0..240 {
            let cong = if rc.cur > 3000.0 { (rc.cur - 3000.0) / rc.cur } else { 0.0 };
            let burst = if i % 7 >= 5 { 0.2 } else { 0.0 };
            rc.on_report((cong + burst).min(1.0), 0.04, 300.0, 20_000.0);
            if i > 60 && rc.cur > 4500.0 {
                over += 1;
            }
        }
        assert!(over < 40, "长期远超线路容量 {over} 次（当前 {}）", rc.cur);
    }

    #[test]
    fn congestion_converges_below_capacity() {
        // 线路只有 2000k：超过的部分全丢（丢包率 = 超出比例）
        let mut rc = RateCtl::new(2500.0);
        let mut over = 0;
        for i in 0..120 {
            let loss = if rc.cur > 2000.0 { (rc.cur - 2000.0) / rc.cur } else { 0.0 };
            rc.on_report(loss, 0.05, 300.0, 10_000.0);
            if i > 30 && rc.cur > 2200.0 {
                over += 1;
            }
        }
        assert!(over < 10, "长期超出线路容量 {over} 次");
        assert!(rc.cur > 1300.0, "收敛得太低：{}", rc.cur);
    }

    #[test]
    fn queueing_reduces() {
        let mut rc = RateCtl::new(5000.0);
        // 第一份是快车道（往返 30 毫秒、不丢包），码率会先往上跳；排队之后要比那时低
        let before = rc.on_report(0.0, 0.03, 300.0, 10_000.0);
        // 只有一份报告往返变长：先不动
        let one = rc.on_report(0.0, 0.25, 300.0, 10_000.0);
        assert!(one >= before);
        let r = rc.on_report(0.0, 0.25, 300.0, 10_000.0);
        assert!(r < before);
    }

    #[test]
    fn idle_rtt_spike_does_not_cut() {
        // 局域网、画面静止（每秒只发几 k）：往返时间跳几下不该动目标码率，更不该记成线路上限
        let mut rc = RateCtl::new(2500.0);
        rc.set_sent(10.0);
        for _ in 0..10 {
            rc.on_report(0.0, 0.03, 300.0, 50_000.0);
        }
        let before = rc.cur;
        for _ in 0..3 {
            rc.on_report(0.0, 0.2, 300.0, 50_000.0);
        }
        assert!(rc.cur >= before, "静止时往返抖动把码率从 {before} 砍到了 {}", rc.cur);
        assert!(rc.ceiling >= f64::MAX);
    }

    #[test]
    fn fps_policy() {
        assert_eq!(fps_cap(10_000, 1920, 1080, 30, 0.0), 30);
        assert!(fps_cap(1000, 1920, 1080, 30, 0.0) <= 17);
        assert_eq!(fps_cap(300, 1920, 1080, 30, 0.0), 10);
        assert_eq!(fps_cap(10_000, 1920, 1080, 60, 0.2), 20);
        assert_eq!(fps_cap(10_000, 1920, 1080, 5, 0.0), 5);
    }

    #[test]
    fn fec_level_sticky() {
        let mut l = FecLevel::default();
        assert_eq!(l.update(0.03), 20);
        for _ in 0..7 {
            assert_eq!(l.update(0.004), 20);
        }
        assert_eq!(l.update(0.004), 10);
    }

    #[test]
    fn fec_policy() {
        assert_eq!(fec_pct_for(0.0), 0);
        assert!(fec_pct_for(0.03) >= 10);
        assert!(fec_pct_for(0.10) >= 30);
    }
}

