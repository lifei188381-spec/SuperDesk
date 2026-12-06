//! 显卡直编流水线（NVIDIA）：共享采集线程把桌面画面留在显卡上（见 win_mf.rs 的 Hub），
//! 这里在同一个 D3D 设备上拷贝 / 缩放到自己的纹理，直接交给 NVENC（见 nvenc.rs）。
//! 整条路上画面不进内存：省掉每帧几十毫秒的读回和 CPU 转格式，还能编 4:4:4（真彩）。
//!
//! 任何一环不行（采集退到兼容截屏、HDR 浮点画面、驱动报错）都退回原来的 Media Foundation 流水线（4:2:0），
//! 画面不断；采集恢复后再自动切回来。编码器本身出过错的，本进程后面不再用显卡直编。
use super::*;
use crate::video::nvenc::{self, NvCodec, NvEncoder};
use std::sync::atomic::AtomicBool;
use std::sync::OnceLock;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_QUALITY, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_RATIONAL, DXGI_SAMPLE_DESC};

/// 编码器本身出过错（不是采集的原因）：本进程后面的会话不再走显卡直编
static NV_BAD: AtomicBool = AtomicBool::new(false);

/// 本机 NVIDIA 显卡能编哪几种 4:4:4：(H.264, H.265)。不是 NVIDIA、驱动太旧、显卡直编被停用时为 None。结果缓存
pub fn caps() -> Option<(bool, bool)> {
    static C: OnceLock<Option<(bool, bool)>> = OnceLock::new();
    if nvenc::guard::allowed().is_err() || NV_BAD.load(Ordering::Relaxed) {
        return None;
    }
    *C.get_or_init(|| {
        let mut dev = None;
        let r = unsafe {
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None)
        };
        let caps = r.ok().and(dev).and_then(|d| nvenc::caps444(&d).map_err(|e| log::debug!("显卡直编不可用：{e:#}")).ok());
        log::info!("显卡直编：{}", match caps {
            Some((a, b)) => format!("NVENC 可用，4:4:4 真彩 H.264 {} / H.265 {}", if a { "能" } else { "不能" }, if b { "能" } else { "不能" }),
            None => "不可用".into(),
        });
        caps
    })
}

// ---------------- 从共享采集取显卡画面 ----------------

enum Got {
    Frame,
    Timeout,
    /// 采集给不出显卡画面了（附原因）；换了设备时 bool 为真（可以在新设备上重建编码器）
    Lost(String, bool),
}

struct GpuSub {
    hub: Arc<Hub>,
    dev_gen: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vdev: Option<ID3D11VideoDevice>,
    vctx: Option<ID3D11VideoContext>,
    /// 缩放用的视频处理器（按来源尺寸建），它对自己纹理的输出视图，以及来源纹理的输入视图缓存
    vp: Option<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor, (u32, u32), ID3D11VideoProcessorOutputView)>,
    views: Vec<(usize, ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    out: (u32, u32),
    /// 编码器的输入：本会话尺寸的 BGRA 纹理，存着最近一帧（画面静止时拿它再编、出关键帧）
    own: ID3D11Texture2D,
    last_seq: u64,
    since: Instant,
    min_interval: Duration,
    last_out: Instant,
    /// 累计耗时（微秒）：限速等待、等新画面、拷贝 / 缩放；以及帧数
    timing: [u64; 3],
    timed_frames: u32,
    scaled: bool,
}

impl GpuSub {
    fn new(out_w: u32, out_h: u32, fps: u32) -> Result<Self> {
        let hub = hub_open(fps, crate::displays::capture_target().id)?;
        // 采集线程每轮开头登记设备：刚建好的采集要等它转一圈
        let t0 = Instant::now();
        let (dev_gen, device, context) = loop {
            if let Some(d) = hub.dev.lock().unwrap().clone() {
                break d;
            }
            if t0.elapsed() > Duration::from_secs(1) {
                bail!("采集没有可共用的显卡设备（{}）", if hub.hdr.lock().unwrap().is_empty() { "桌面复制不可用或设备不支持多线程" } else { "HDR 或兼容截屏" });
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let d = D3D11_TEXTURE2D_DESC {
            Width: out_w,
            Height: out_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut own = None;
        unsafe { device.CreateTexture2D(&d, None, Some(&mut own))? };
        let own = own.ok_or_else(|| anyhow!("建编码纹理失败"))?;
        // 登记成显卡直编，并让采集线程马上补一帧显卡画面
        hub.gpu_subs.fetch_add(1, Ordering::Relaxed);
        hub.regen.store(true, Ordering::Relaxed);
        Ok(Self {
            vdev: device.cast().ok(),
            vctx: context.cast().ok(),
            hub,
            dev_gen,
            device,
            context,
            vp: None,
            views: Vec::new(),
            out: (out_w, out_h),
            own,
            last_seq: 0,
            since: Instant::now(),
            min_interval: Duration::from_secs_f64(1.0 / fps.max(1) as f64),
            last_out: Instant::now() - Duration::from_secs(1),
            timing: [0; 3],
            timed_frames: 0,
            scaled: false,
        })
    }

    /// 采集现在能不能给显卡画面（MF 退路里定期看一眼，决定要不要切回来）
    fn hub_ready(hub: &Hub) -> bool {
        hub.gpu_ok.load(Ordering::Relaxed) && hub.dev.lock().unwrap().is_some()
    }

    fn next(&mut self, timeout: Duration) -> Got {
        let t0 = Instant::now();
        let since = self.last_out.elapsed();
        if since < self.min_interval {
            std::thread::sleep(self.min_interval - since);
        }
        let t1 = Instant::now();
        let (tex, w, h, gen) = {
            let guard = self.hub.frame.lock().unwrap();
            let last = self.last_seq;
            let (guard, _) = self.hub.cv.wait_timeout_while(guard, timeout, |f| f.as_ref().is_none_or(|f| f.seq <= last)).unwrap();
            let Some(f) = guard.as_ref().filter(|f| f.seq > last) else {
                return Got::Timeout;
            };
            self.last_seq = f.seq;
            (f.tex.clone(), f.w as u32, f.h as u32, f.dev_gen)
        };
        let Some(tex) = tex else {
            // 只有内存画面：刚登记时采集线程这一轮还没看到我们，等一会儿；采集确实给不出了就退回
            if !self.hub.gpu_ok.load(Ordering::Relaxed) && self.since.elapsed() > Duration::from_secs(1) {
                return Got::Lost(format!("采集给不出显卡画面（{}）", self.hub.hdr.lock().unwrap()), false);
            }
            return Got::Timeout;
        };
        if gen != self.dev_gen {
            return Got::Lost("采集重建换了显卡设备".into(), true);
        }
        let t2 = Instant::now();
        self.last_out = t2;
        let r = if (w, h) == self.out {
            self.scaled = false;
            unsafe { self.context.CopyResource(&self.own, &tex) };
            Ok(())
        } else {
            self.scaled = true;
            self.scale(&tex, w, h)
        };
        if let Err(e) = r {
            return Got::Lost(format!("显卡缩放失败（{w}x{h} → {}x{}）：{e:#}", self.out.0, self.out.1), false);
        }
        for (slot, d) in self.timing.iter_mut().zip([t1 - t0, t2 - t1, t2.elapsed()]) {
            *slot += d.as_micros() as u64;
        }
        self.timed_frames += 1;
        Got::Frame
    }

    /// 用显卡的视频处理器把桌面画面缩放到本会话尺寸（RGB 进 RGB 出，不转颜色）
    fn scale(&mut self, src: &ID3D11Texture2D, sw: u32, sh: u32) -> Result<()> {
        let (Some(vdev), Some(vctx)) = (self.vdev.clone(), self.vctx.clone()) else {
            bail!("这个显卡设备不支持视频处理器");
        };
        unsafe {
            if self.vp.as_ref().map(|v| v.2) != Some((sw, sh)) {
                self.vp = None;
                self.views.clear();
                let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
                    InputWidth: sw,
                    InputHeight: sh,
                    OutputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
                    OutputWidth: self.out.0,
                    OutputHeight: self.out.1,
                    Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
                };
                let e = vdev.CreateVideoProcessorEnumerator(&desc).context("建视频处理器")?;
                let p = vdev.CreateVideoProcessor(&e, 0).context("建视频处理器")?;
                // 进出都是全范围 RGB
                let rgb = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
                vctx.VideoProcessorSetStreamColorSpace(&p, 0, &rgb);
                vctx.VideoProcessorSetOutputColorSpace(&p, &rgb);
                vctx.VideoProcessorSetStreamFrameFormat(&p, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
                vctx.VideoProcessorSetStreamAutoProcessingMode(&p, 0, false);
                let od = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
                };
                let mut ov = None;
                vdev.CreateVideoProcessorOutputView(&self.own, &e, &od, Some(&mut ov)).context("建输出视图")?;
                let ov = ov.ok_or_else(|| anyhow!("建输出视图失败"))?;
                let target = RECT { left: 0, top: 0, right: self.out.0 as i32, bottom: self.out.1 as i32 };
                vctx.VideoProcessorSetOutputTargetRect(&p, true, Some(&target));
                self.vp = Some((e, p, (sw, sh), ov));
            }
            let (e, p, _, ov) = self.vp.clone().unwrap();
            // 来源在“不带指针”和“画上指针”两张纹理之间换：输入视图按纹理缓存
            let k = src.as_raw() as usize;
            let iv = match self.views.iter().find(|v| v.0 == k) {
                Some(v) => v.2.clone(),
                None => {
                    let id = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                        FourCC: 0,
                        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
                    };
                    let mut iv = None;
                    vdev.CreateVideoProcessorInputView(src, &e, &id, Some(&mut iv)).context("建输入视图")?;
                    let iv = iv.ok_or_else(|| anyhow!("建输入视图失败"))?;
                    if self.views.len() >= 4 {
                        self.views.clear();
                    }
                    self.views.push((k, src.clone(), iv.clone()));
                    iv
                }
            };
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: ManuallyDrop::new(Some(iv)), ..Default::default() };
            let r = vctx.VideoProcessorBlt(&p, &ov, 0, std::slice::from_ref(&stream));
            drop(ManuallyDrop::take(&mut stream.pInputSurface));
            r.context("视频处理器缩放")?;
        }
        Ok(())
    }
}

impl Drop for GpuSub {
    fn drop(&mut self) {
        self.hub.gpu_subs.fetch_sub(1, Ordering::Relaxed);
    }
}

// ---------------- 流水线 ----------------

struct NvState {
    sub: GpuSub,
    enc: NvEncoder,
    _live: nvenc::guard::Live,
}

impl NvState {
    fn new(w: u32, h: u32, fps: u32, kbps: u32, codec: Codec, c444: bool) -> Result<Self> {
        let sub = GpuSub::new(w, h, fps)?;
        let nc = if codec == Codec::H265 { NvCodec::H265 } else { NvCodec::H264 };
        let _live = nvenc::guard::Live::new();
        let enc = match NvEncoder::new(&sub.device, w, h, fps, kbps, nc, c444) {
            Ok(e) => e,
            // 这块显卡编不了这种 4:4:4：先用 4:2:0 直编（仍然省掉读回）
            Err(e) if c444 => {
                log::warn!("NVENC 4:4:4 建不起来（{e:#}），改用 4:2:0");
                NvEncoder::new(&sub.device, w, h, fps, kbps, nc, false)?
            }
            Err(e) => return Err(e),
        };
        Ok(Self { sub, enc, _live })
    }
}

pub struct NvPipeline {
    nv: Option<NvState>,
    /// 退路：Media Foundation 流水线（4:2:0、读回内存）
    mf: Option<WinPipeline>,
    /// 退到 MF 的原因（监测卡片上显示），以及下次试着切回显卡直编的时间
    fell_back: String,
    retry_at: Instant,
    w: u32,
    h: u32,
    fps: u32,
    kbps: u32,
    codec: Codec,
    want444: bool,
    /// 码流装在外壳里（真彩会话）：外壳每帧带编码格式，退路可以换成别的格式（MF 编不了 H.265 时用 H.264）
    flexible: bool,
    pending: VecDeque<Encoded>,
    force_key: bool,
    have_frame: bool,
    last_sent: Instant,
    refine_left: u32,
    refine_small: u32,
    errs: u32,
    enc_us: u64,
    enc_frames: u32,
}

/// 能走显卡直编就建一条显卡直编流水线；不能返回 None（调用方照旧建 MF 流水线）。
/// c444：想要真彩；flexible：码流装在外壳里、编码格式可以中途换
pub fn open(w: u32, h: u32, fps: u32, kbps: u32, codec: Codec, c444: bool, flexible: bool) -> Option<NvPipeline> {
    if let Err(why) = nvenc::guard::allowed() {
        log::info!("不走显卡直编：{why}");
        return None;
    }
    if NV_BAD.load(Ordering::Relaxed) {
        return None;
    }
    // 不是 NVIDIA 的机器直接跳过，不去碰采集
    caps()?;
    prepare_thread();
    match NvState::new(w, h, fps, kbps, codec, c444) {
        Ok(nv) => {
            log::info!("显卡直编流水线：{w}x{h} @{fps}fps {kbps}kbps，{}", nv.enc.name());
            Some(NvPipeline {
                nv: Some(nv),
                mf: None,
                fell_back: String::new(),
                retry_at: Instant::now(),
                w,
                h,
                fps,
                kbps,
                codec,
                want444: c444,
                flexible,
                pending: VecDeque::new(),
                force_key: true,
                have_frame: false,
                last_sent: Instant::now(),
                refine_left: REFINE_FRAMES,
                refine_small: 0,
                errs: 0,
                enc_us: 0,
                enc_frames: 0,
            })
        }
        Err(e) => {
            log::info!("显卡直编建不起来，用 Media Foundation：{e:#}");
            None
        }
    }
}

impl NvPipeline {
    /// 退回 MF 流水线。encoder_bad：是编码器本身坏了（本进程不再用显卡直编）
    fn fallback(&mut self, why: String, encoder_bad: bool) {
        log::warn!("显卡直编退回 Media Foundation：{why}");
        crate::flight::event("warn", "video.nvenc_fallback", serde_json::json!({ "why": why, "bad": encoder_bad }), None);
        if encoder_bad {
            NV_BAD.store(true, Ordering::Relaxed);
        }
        // 先放掉编码器和显卡订阅，再建 MF（同一个采集线程，换成读回内存）
        self.nv = None;
        self.fell_back = why;
        self.retry_at = Instant::now() + Duration::from_secs(3);
        let mut r = WinPipeline::new(self.w, self.h, self.fps, self.kbps, self.codec);
        if r.is_err() && self.flexible && self.codec == Codec::H265 {
            log::info!("MF 编不了 H.265，退路改用 H.264");
            self.codec = Codec::H264;
            r = WinPipeline::new(self.w, self.h, self.fps, self.kbps, self.codec);
        }
        match r {
            Ok(p) => self.mf = Some(p),
            Err(e) => log::error!("退回 Media Foundation 也失败：{e:#}"),
        }
        self.force_key = true;
    }

    /// 在退路上时：采集恢复了就切回显卡直编
    fn try_return(&mut self) {
        if NV_BAD.load(Ordering::Relaxed) || Instant::now() < self.retry_at {
            return;
        }
        self.retry_at = Instant::now() + Duration::from_secs(3);
        let ready = match self.mf.as_ref().map(|m| &m.cap) {
            Some(Source::Dda(c)) => GpuSub::hub_ready(&c.hub),
            Some(_) => false,
            None => true,
        };
        if !ready {
            return;
        }
        // 编码格式跟谈定的走（外壳会话里退路可能换成了 H.264，切回来时仍用它，免得来回换）
        match NvState::new(self.w, self.h, self.fps, self.kbps, self.codec, self.want444) {
            Ok(nv) => {
                log::info!("采集恢复，切回显卡直编（{}）", nv.enc.name());
                self.nv = Some(nv);
                self.mf = None;
                self.fell_back.clear();
                self.force_key = true;
                self.have_frame = false;
                self.refine_left = REFINE_FRAMES;
            }
            Err(e) => log::debug!("还不能切回显卡直编：{e:#}"),
        }
    }

    fn encode(&mut self, key: bool) -> Result<Option<Encoded>> {
        let nv = self.nv.as_mut().ok_or_else(|| anyhow!("没有显卡编码器"))?;
        let t = Instant::now();
        let r = nv.enc.encode(&nv.sub.own, key);
        self.enc_us += t.elapsed().as_micros() as u64;
        self.enc_frames += 1;
        r
    }
}

impl Pipeline for NvPipeline {
    fn next(&mut self, timeout: Duration) -> Option<Encoded> {
        if let Some(e) = self.pending.pop_front() {
            return Some(e);
        }
        if self.nv.is_none() {
            self.try_return();
        }
        if self.nv.is_none() {
            return match self.mf.as_mut() {
                Some(m) => m.next(timeout),
                None => {
                    std::thread::sleep(timeout.min(Duration::from_millis(200)));
                    None
                }
            };
        }
        let wait = if self.refine_left > 0 { timeout.min(Duration::from_millis(33)) } else { timeout };
        let got = self.nv.as_mut().unwrap().sub.next(wait);
        let idle = match got {
            Got::Frame => {
                self.have_frame = true;
                self.refine_left = REFINE_FRAMES;
                self.refine_small = 0;
                false
            }
            Got::Timeout => {
                // 画面静止：同一幅画面再编几次补清晰（原理见 WinPipeline），之后每 2 秒一帧保持数据流动
                if !self.have_frame {
                    return None;
                }
                if self.refine_left > 0 && self.last_sent.elapsed() >= Duration::from_millis(30) {
                    self.refine_left -= 1;
                } else if !self.force_key && self.last_sent.elapsed() <= Duration::from_secs(2) {
                    return None;
                }
                true
            }
            Got::Lost(why, new_dev) => {
                // 采集换了设备（切到安全桌面再回来等）：在新设备上重建编码器，不行再退回
                if new_dev {
                    match NvState::new(self.w, self.h, self.fps, self.kbps, self.codec, self.want444) {
                        Ok(nv) => {
                            log::info!("采集换了显卡设备，重建显卡编码器");
                            self.nv = Some(nv);
                            self.force_key = true;
                            self.have_frame = false;
                            return None;
                        }
                        Err(e) => {
                            self.fallback(format!("{why}，新设备上建不起来：{e:#}"), false);
                            return None;
                        }
                    }
                }
                self.fallback(why, false);
                return None;
            }
        };
        let key = std::mem::take(&mut self.force_key);
        match self.encode(key) {
            Ok(v) => {
                self.errs = 0;
                if let Some(e) = v {
                    if idle && self.refine_left > 0 {
                        self.refine_small = if e.data.len() < 1500 { self.refine_small + 1 } else { 0 };
                        if self.refine_small >= 2 {
                            self.refine_left = 0;
                        }
                    }
                    self.pending.push_back(e);
                }
            }
            Err(e) => {
                self.errs += 1;
                log::warn!("显卡编码失败（连续第 {} 次）：{e:#}", self.errs);
                self.force_key = true;
                if self.errs >= 3 {
                    self.fallback(format!("NVENC 连续报错：{e:#}"), true);
                }
            }
        }
        self.last_sent = Instant::now();
        self.pending.pop_front()
    }

    fn force_keyframe(&mut self) {
        self.force_key = true;
        self.refine_left = REFINE_FRAMES;
        self.refine_small = 0;
        if let Some(m) = self.mf.as_mut() {
            m.force_keyframe();
            return;
        }
        // 画面静止时立刻用上一帧出关键帧
        if self.have_frame && self.last_sent.elapsed() > Duration::from_millis(100) {
            self.force_key = false;
            match self.encode(true) {
                Ok(Some(e)) => self.pending.push_back(e),
                Ok(None) => self.force_key = true,
                Err(e) => {
                    log::warn!("显卡编码关键帧失败：{e:#}");
                    self.force_key = true;
                }
            }
            self.last_sent = Instant::now();
        }
    }

    fn size(&self) -> (u32, u32) {
        match &self.mf {
            Some(m) => m.size(),
            None => (self.w, self.h),
        }
    }

    fn hardware(&self) -> bool {
        self.mf.as_ref().is_none_or(|m| m.hardware())
    }

    fn set_bitrate(&mut self, kbps: u32) {
        self.kbps = kbps;
        if let Some(m) = self.mf.as_mut() {
            m.set_bitrate(kbps);
        } else if let Some(nv) = self.nv.as_mut() {
            if let Err(e) = nv.enc.set_bitrate(kbps) {
                log::warn!("显卡编码器改码率失败：{e:#}");
            }
        }
    }

    fn detail(&mut self) -> String {
        if let Some(m) = self.mf.as_mut() {
            return format!("{}｜显卡直编已退回：{}", m.detail(), self.fell_back);
        }
        let Some(nv) = self.nv.as_mut() else {
            return format!("没有可用的编码器（{}）", self.fell_back);
        };
        let enc = if self.enc_frames > 0 { self.enc_us as f64 / self.enc_frames as f64 / 1000.0 } else { 0.0 };
        (self.enc_us, self.enc_frames) = (0, 0);
        let s = &mut nv.sub;
        let n = s.timed_frames.max(1) as f64 * 1000.0;
        let t = s.timing.map(|v| v as f64 / n);
        (s.timing, s.timed_frames) = ([0; 3], 0);
        let (wait, read) = *s.hub.read_ms.lock().unwrap();
        format!(
            "{}｜采集：等桌面{wait:.1} 显卡拷贝{read:.1}｜本会话：限速{:.1} 等画面{:.1} {}{:.1} 编码{enc:.1} 毫秒",
            nv.enc.name(),
            t[0],
            t[1],
            if s.scaled { "显卡缩放" } else { "拷贝" },
            t[2]
        )
    }

    fn chroma444(&self) -> bool {
        self.nv.as_ref().is_some_and(|n| n.enc.chroma444)
    }

    fn out_codec(&self) -> Option<Codec> {
        Some(match &self.nv {
            Some(n) if n.enc.codec == NvCodec::H265 => Codec::H265,
            Some(_) => Codec::H264,
            None => self.codec,
        })
    }
}
