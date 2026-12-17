//! 视频流水线：采集 + 编码合成一条，输出 Annex-B 格式的 H.264 帧。
//! - macOS：ScreenCaptureKit → VideoToolbox 硬件编码，像素缓冲区零拷贝直通
//! - Windows：Windows.Graphics.Capture → NV12 → Media Foundation（有显卡走硬件，没有走系统自带软件编码）
//! - 可选的 software-fallback 功能：采集 → I420 → OpenH264（默认不编译）
use crate::capture;
#[cfg(feature = "software-fallback")]
use crate::capture::Frame;
#[cfg(feature = "software-fallback")]
use crate::encoder::H264;
use std::time::Duration;
#[cfg(feature = "software-fallback")]
use std::time::Instant;

pub mod hevcwrap;
// AV1 码流整理（去 IVF 包装、补序列头）：Windows 的 Media Foundation 编码输出用；纯函数，各平台都编、能测
#[cfg_attr(not(windows), allow(dead_code))]
mod av1obu;
#[cfg(target_os = "macos")]
mod mac_vt;
#[cfg(windows)]
mod win_mf;
#[cfg(all(windows, not(feature = "win7")))]
mod nvenc;

/// 视频编码格式。H.265 同画质下码率省三成左右，控制端能解、本机能硬件编时才用
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
    /// 同画质下码率比 H.265 再省两三成，要新显卡才能硬件编（NVIDIA RTX 40 系、Intel Arc、AMD RX 7000 起）。
    /// 控制端要了、本机又能硬件编时才用；不做 4:4:4
    Av1,
}
impl Codec {
    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::H265 => "H.265",
            Codec::Av1 => "AV1",
        }
    }
}

/// 本机能不能硬件编 AV1（结果缓存；可用环境变量 SUPERDESK_NO_AV1=1 关掉）
pub fn av1_available() -> bool {
    if std::env::var_os("SUPERDESK_NO_AV1").is_some() {
        return false;
    }
    #[cfg(all(windows, not(feature = "win7")))]
    return win_mf::av1_available();
    #[allow(unreachable_code)]
    false
}

/// 本机能不能硬件编 H.265（结果缓存；可用环境变量 SUPERDESK_NO_HEVC=1 关掉）
pub fn hevc_available() -> bool {
    if std::env::var_os("SUPERDESK_NO_HEVC").is_some() {
        return false;
    }
    #[cfg(target_os = "macos")]
    return mac_vt::hevc_available();
    #[cfg(all(windows, not(feature = "win7")))]
    return win_mf::hevc_available();
    #[allow(unreachable_code)]
    false
}

pub struct Encoded {
    pub data: Vec<u8>,
    #[allow(dead_code)]
    pub key: bool,
}

pub trait Pipeline {
    /// 等下一帧编码结果；画面静止时会定期补发关键帧，平时没有新画面就超时返回 None
    fn next(&mut self, timeout: Duration) -> Option<Encoded>;
    /// 下一帧编成关键帧（新连接、丢包恢复、设置变更时用）
    fn force_keyframe(&mut self);
    /// 实际输出尺寸
    fn size(&self) -> (u32, u32);
    /// 是否硬件编码
    fn hardware(&self) -> bool;
    /// 不重建编码器，直接改目标码率（按线路状况自动调节时用）
    fn set_bitrate(&mut self, kbps: u32);
    /// 各环节最近的平均耗时等排障信息（给控制端的监测卡片看）
    fn detail(&mut self) -> String {
        String::new()
    }
    /// 限帧率（码率低或丢包重时降帧率保清晰度），0 表示不限。
    /// 默认不做：采集出帧时就编码的流水线（macOS）自己实现，其余的由调用方在取帧前等待
    fn set_max_fps(&mut self, _fps: u32) {}
    /// 采集时就编码、限帧率要在流水线内部做
    fn throttles_itself(&self) -> bool {
        false
    }
    /// 这一帧是不是 4:4:4（真彩）编码的（显卡直编退回普通编码器时会变）
    fn chroma444(&self) -> bool {
        false
    }
    /// 实际在编的格式（None：就是谈定的那种）。只有真彩会话（码流装在外壳里）的退路可能和谈定的不同
    fn out_codec(&self) -> Option<Codec> {
        None
    }
    /// 这一路是不是在发 HDR（10 位、BT.2020、PQ）。谈定了 HDR 而这一路建不起来时是 false（发的是换算后的普通画面）
    fn hdr(&self) -> bool {
        false
    }
}

/// 本机发 HDR 的条件：(采集的那块显示器现在开着 HDR, 能编 10 位 H.265, 能编 10 位 AV1)。
/// 目前只有 Windows 上的 NVIDIA 显卡直编这条路；别的机器三项都是 false，HDR 画面照旧换算成普通画面发
pub fn hdr_caps() -> (bool, bool, bool) {
    if std::env::var_os("SUPERDESK_NO_HDR").is_some() {
        return (false, false, false);
    }
    #[cfg(all(windows, not(feature = "win7")))]
    if let Some((h265, av1)) = win_mf::win_nv::hdr10_direct() {
        return (win_mf::win_nv::display_hdr_on(), h265, av1);
    }
    (false, false, false)
}

/// 本机能编哪几种 4:4:4 真彩：(H.264, H.265)，至少一种能；不能时是原因（给控制端显示）。
/// Windows 上靠 NVIDIA 显卡（H.264 / H.265 4:4:4），Mac 上靠 Apple 芯片的硬件编码器（只有 H.265 4:4:4）
pub fn c444_caps() -> Result<(bool, bool), String> {
    #[cfg(all(windows, not(feature = "win7")))]
    return match win_mf::win_nv::caps()? {
        (false, false) => Err("对方的 NVIDIA 显卡编不了 4:4:4（较老的显卡没有这个功能）".into()),
        c => Ok(c),
    };
    #[cfg(all(windows, feature = "win7"))]
    return Err("对方是 Windows 7 版被控端，不支持真彩".into());
    #[cfg(target_os = "macos")]
    return mac_vt::c444_caps();
    #[allow(unreachable_code)]
    Err("这个系统的被控端暂不支持真彩".into())
}

/// 这台机器的显卡和硬件编码器清单（Windows；别的系统为空）。第一次调用时在后台去问，问完之前返回空
pub fn encoder_inventory() -> Vec<String> {
    #[cfg(windows)]
    return win_mf::encoder_inventory();
    #[cfg(not(windows))]
    Vec::new()
}

/// `--probe-encoders` 子进程的活儿（见 win_mf::probe_encoders）
#[cfg(windows)]
pub fn probe_encoders() -> Vec<String> {
    win_mf::probe_encoders()
}

/// `--capture-test [秒数]`：桌面复制几种取帧方式各跑几秒，打印实际帧率（见 win_captest.rs）
#[cfg(all(windows, not(feature = "win7")))]
pub fn capture_test(secs: u64) {
    win_mf::capture_test(secs)
}

/// `--wgc-helper …`：作为以登录用户身份运行的 WGC 采集辅助进程（见 win_wgchelper.rs）
#[cfg(all(windows, not(feature = "win7")))]
pub fn wgc_helper(args: &[String]) {
    win_mf::wgc_helper(args)
}

/// `--hdr-selftest`：在显卡上跑一遍 HDR 转换并核对数值（见 win_nv::hdr_selftest）
#[cfg(all(windows, not(feature = "win7")))]
pub fn hdr_selftest() -> Vec<String> {
    win_mf::win_nv::hdr_selftest()
}

thread_local! {
    /// 本线程（视频线程）在 Pipeline::next 里“没在干活”的时间（微秒）：限帧率睡的、等新画面等的。见 take_wait
    static WAITED: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}
/// 流水线在 next 里睡眠、等画面时记一笔。上报的“编码耗时”要扣掉它：
/// 以前把等画面也算成编码耗时，连续出帧时“耗时 × 帧率”恒等于一秒，控制端据此总是判成“编码跟不上”
pub fn note_wait(d: std::time::Duration) {
    WAITED.with(|w| w.set(w.get() + d.as_micros() as i64));
}
/// 编码不在 next 里做的流水线（Mac：采集回调里提交，另一个线程编）把这一帧实际的编码耗时补记进来
pub fn note_work(us: u64) {
    WAITED.with(|w| w.set(w.get() - us as i64));
}
/// 取走并清零
pub fn take_wait() -> i64 {
    WAITED.with(|w| w.replace(0))
}

/// 要了真彩、这一路却没编成 4:4:4 的原因（给控制端显示）；空 = 不知道具体原因
pub fn why_no444() -> String {
    #[cfg(all(windows, not(feature = "win7")))]
    return win_mf::win_nv::why_no444();
    #[allow(unreachable_code)]
    String::new()
}

/// 软件编码时的分辨率上限：再高 OpenH264 跟不上
#[cfg(feature = "software-fallback")]
pub const SOFTWARE_MAX_HEIGHT: u32 = 1440;

/// 打开主显示器的视频流水线；`max_height` 为 0 表示原生分辨率
/// c444：真彩会话（码流装在外壳里，要 4:4:4）
/// hdr：这一场谈定了发 HDR（只有显卡直编能发；别的流水线照旧发换算后的普通画面，Pipeline::hdr 如实报）
pub fn open(max_height: u32, fps: u32, kbps: u32, codec: Codec, c444: bool, hdr: bool) -> anyhow::Result<Box<dyn Pipeline>> {
    let native = capture::native_size();
    // NVIDIA 显卡：画面不离开显卡直接编码（能编 4:4:4）；不行再走下面的 Media Foundation
    #[cfg(all(windows, not(feature = "win7")))]
    {
        let (w, h) = capture::target_size(native, max_height);
        // 支持显卡直编的机器优先走这条路；建不起来会记 error 上报，这一路退回下面的 Media Foundation，不让会话没画面
        // 会议里只共享应用：要在内存画面上涂黑别的地方，不走画面不离开显卡的直编（见 sharepick.rs）；
        // 会议合成器要把图层叠到内存画面上，也一样（见 compose/mod.rs）
        if crate::displays::capture_apps().is_empty() && crate::compose::for_thread().is_none() {
            if let Some(p) = win_mf::win_nv::open(w, h, fps, kbps, codec, c444, hdr) {
                return Ok(Box::new(p?));
            }
        }
    }
    let _ = (c444, hdr);
    // AV1 只走硬件编码，建不起来就报错（格式已经和控制端谈定）。走显卡直编的机器上面已经试过了：
    // 不退到 Media Foundation 的 AV1（那会把 NVIDIA 的编码组件加载进进程，之后显卡直编的会话都开不了）
    if codec == Codec::Av1 {
        #[cfg(all(windows, not(feature = "win7")))]
        {
            if win_mf::win_nv::av1_direct().is_some() {
                anyhow::bail!("显卡直编的 AV1 编码器建不起来");
            }
            let (w, h) = capture::target_size(native, max_height);
            return Ok(Box::new(win_mf::WinPipeline::new(w, h, fps, kbps, codec)?));
        }
        #[allow(unreachable_code)]
        {
            anyhow::bail!("本机不支持 AV1 编码");
        }
    }
    // H.265 只走硬件编码；建不起来就报错（码流格式已经和控制端谈定，不能悄悄换成 H.264）
    if codec == Codec::H265 {
        #[cfg(target_os = "macos")]
        {
            let (w, h) = capture::target_size(native, max_height);
            return Ok(Box::new(mac_vt::VtPipeline::new(w, h, fps, kbps, true, c444)?));
        }
        #[cfg(all(windows, not(feature = "win7")))]
        {
            let (w, h) = capture::target_size(native, max_height);
            return Ok(Box::new(win_mf::WinPipeline::new(w, h, fps, kbps, codec)?));
        }
        #[allow(unreachable_code)]
        {
            anyhow::bail!("本机不支持 H.265 编码");
        }
    }
    #[cfg(target_os = "macos")]
    {
        let (w, h) = capture::target_size(native, max_height);
        match mac_vt::VtPipeline::new(w, h, fps, kbps, false, false) {
            Ok(p) => return Ok(Box::new(p)),
            Err(e) => log::warn!("硬件编码不可用，退回软件编码：{e:#}"),
        }
    }
    // Windows 7 兼容版：一律用内置的软件编码器。
    // 实测老系统上显卡的硬件编码器会被选中却一帧都不出（黑屏），系统自带的软件编码器也不支持运行时调参；
    // 内置编码器是在真机上验证过能出画面的那条路，所以不再去试系统的编码器
    #[cfg(all(windows, feature = "win7"))]
    {
        let (w, h) = capture::target_size(native, if max_height == 0 { 1080 } else { max_height.min(1080) });
        return Ok(Box::new(win_mf::SoftWinPipeline::new(w, h, fps.min(20), kbps)?));
    }
    #[cfg(all(windows, not(feature = "win7")))]
    {
        let (w, h) = capture::target_size(native, max_height);
        let mut r = win_mf::WinPipeline::new(w, h, fps, kbps, codec);
        // 老系统自带的编码器最大只到 1080p：屏幕更大时按 1080p 再试一次
        if r.is_err() && h > 1088 {
            let (w2, h2) = capture::target_size(native, 1080);
            if let Ok(p) = win_mf::WinPipeline::new(w2, h2, fps, kbps, codec) {
                log::info!("编码器不支持 {w}x{h}，改用 {w2}x{h2}");
                r = Ok(p);
            }
        }
        // 系统里没有可用的 H.264 编码器（没装“桌面体验”的 Windows Server、N 版和精简版系统）：用内置的软件编码器
        #[cfg(feature = "soft-h264")]
        if let Err(e) = &r {
            log::warn!("系统的视频编码不可用（{e:#}），改用内置的软件编码器");
            let (w2, h2) = capture::target_size(native, if max_height == 0 { 1080 } else { max_height.min(1080) });
            return Ok(Box::new(win_mf::SoftWinPipeline::new(w2, h2, fps.min(20), kbps)?));
        }
        match r {
            Ok(p) => return Ok(Box::new(p)),
            Err(e) => {
                log::warn!("Media Foundation 流水线不可用：{e:#}");
                #[cfg(not(feature = "software-fallback"))]
                anyhow::bail!("{e:#}");
            }
        }
    }
    #[cfg(feature = "software-fallback")]
    {
        let cap_h = if max_height == 0 { native.1 } else { max_height }.min(SOFTWARE_MAX_HEIGHT);
        let (w, h) = capture::target_size(native, cap_h);
        return Ok(Box::new(SoftwarePipeline::new(w, h, fps, kbps)?));
    }
    #[allow(unreachable_code)]
    {
        let _ = (native, max_height, fps, kbps, codec);
        anyhow::bail!("没有可用的视频编码器（需要 macOS VideoToolbox 或 Windows Media Foundation）")
    }
}

/// 过渡用的软件流水线：采集 I420 帧 + OpenH264
#[cfg(feature = "software-fallback")]
pub struct SoftwarePipeline {
    cap: Box<dyn capture::Capturer>,
    enc: Option<H264>,
    fps: u32,
    kbps: u32,
    size: (u32, u32),
    last: Option<Frame>,
    last_sent: Instant,
    force_key: bool,
}

#[cfg(feature = "software-fallback")]
impl SoftwarePipeline {
    fn new(w: u32, h: u32, fps: u32, kbps: u32) -> anyhow::Result<Self> {
        Ok(Self {
            cap: capture::open(w, h, fps)?,
            enc: None,
            fps,
            kbps,
            size: (w, h),
            last: None,
            last_sent: Instant::now(),
            force_key: true,
        })
    }
}

#[cfg(feature = "software-fallback")]
impl Pipeline for SoftwarePipeline {
    fn next(&mut self, timeout: Duration) -> Option<Encoded> {
        let (frame, idle) = match self.cap.next_frame(timeout) {
            Some(f) => (f, false),
            // 画面静止时采集源不出帧：每 2 秒补发一次上一帧（作为关键帧），便于对端恢复
            None => match &self.last {
                Some(f) if self.last_sent.elapsed() > Duration::from_secs(2) => (f.clone(), true),
                _ => return None,
            },
        };
        if self.enc.as_ref().map(|e| (e.width, e.height)) != Some((frame.width, frame.height)) {
            match H264::new(frame.width, frame.height, self.fps, self.kbps) {
                Ok(e) => self.enc = Some(e),
                Err(e) => {
                    log::error!("创建编码器失败：{e:#}");
                    return None;
                }
            }
            self.size = (frame.width as u32, frame.height as u32);
            self.force_key = true;
        }
        let key = std::mem::take(&mut self.force_key) || idle;
        let out = match self.enc.as_mut().unwrap().encode(&frame, key) {
            Ok(d) if !d.is_empty() => Some(Encoded { data: d, key }),
            Ok(_) => None,
            Err(e) => {
                log::warn!("编码失败：{e:#}");
                None
            }
        };
        self.last_sent = Instant::now();
        if !idle {
            self.last = Some(frame);
        }
        out
    }
    fn force_keyframe(&mut self) {
        self.force_key = true;
    }
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn hardware(&self) -> bool {
        false
    }
    fn set_bitrate(&mut self, _kbps: u32) {}
}
