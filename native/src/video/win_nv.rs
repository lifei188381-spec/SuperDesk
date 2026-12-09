//! 显卡直编流水线（NVIDIA）：共享采集线程把桌面画面留在显卡上（见 win_mf.rs 的 Hub），
//! 这里在同一个 D3D 设备上拷贝 / 缩放到自己的纹理，直接交给 NVENC（见 nvenc.rs）。
//! 整条路上画面不进内存：省掉每帧几十毫秒的读回和 CPU 转格式，还能编 4:4:4（真彩）。
//!
//! 非黑即白：这台机器不支持（不是 NVIDIA 显卡、驱动太旧、显卡编不了这么大的画面）才不走这条路；
//! 支持就一直用它，不因为出错悄悄换回 Media Foundation——出错时重建编码器、记 error（整包上报），找原因修。
//! 采集暂时给不出显卡画面时（兼容截屏、HDR 浮点画面）把内存里的画面传上显卡，照样用 NVENC 编。
use super::*;
use crate::video::nvenc::{self, NvCodec, NvEncoder};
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

/// 手动关掉显卡直编（对比测试用）：SUPERDESK_GPU=0
fn disabled() -> bool {
    std::env::var("SUPERDESK_GPU").is_ok_and(|v| v == "0")
}

/// 本机支持显卡直编时，NVIDIA 显卡能编哪几种 4:4:4：(H.264, H.265)（都不能也照样直编 4:2:0）；
/// 不支持显卡直编时是原因（给控制端显示）。结果缓存
pub fn caps() -> std::result::Result<(bool, bool), String> {
    static C: OnceLock<std::result::Result<(bool, bool), String>> = OnceLock::new();
    if disabled() {
        return Err("被控端用环境变量 SUPERDESK_GPU=0 关掉了显卡直接编码".into());
    }
    C.get_or_init(|| {
        let r = new_device().and_then(|(d, _)| nvenc::caps444(&d));
        match r {
            Ok((a, b)) => {
                log::info!("显卡直编：NVENC 可用，4:4:4 真彩 H.264 {} / H.265 {}", if a { "能" } else { "不能" }, if b { "能" } else { "不能" });
                Ok((a, b))
            }
            Err(e) if nvenc::is_unsupported(&e) => {
                log::info!("显卡直编：本机不支持（{e:#}）");
                Err(format!("对方电脑没有可用的 NVIDIA 显卡编码器：{e:#}"))
            }
            Err(e) => {
                log::error!("显卡直编：查询编码能力出错：{e:#}");
                Err(format!("查询对方显卡编码能力出错：{e:#}"))
            }
        }
    })
    .clone()
}

/// 走显卡直编的机器能不能编 H.265：直接问 NVENC。None = 这台机器不走显卡直编（由调用方照老办法用 Media Foundation 试）。
/// 不去建 Media Foundation 的 NVIDIA 编码器来试：那个组件和我们共用进程里同一份编码接口，用的接口版本比我们新，
/// 它初始化过之后驱动可能拿它的版本来核对我们的会话（实测新驱动上探测时开得了、它加载之后每次都报版本不对）
pub fn hevc_direct() -> Option<bool> {
    static C: OnceLock<Option<bool>> = OnceLock::new();
    *C.get_or_init(|| {
        if disabled() || caps().is_err() {
            return None;
        }
        match new_device().and_then(|(d, _)| nvenc::hevc_ok(&d)) {
            Ok(ok) => {
                log::info!("显卡直编：H.265 {}", if ok { "能编" } else { "不能编" });
                Some(ok)
            }
            Err(e) => {
                log::warn!("显卡直编：查询 H.265 能力出错（{e:#}），改用 Media Foundation 探测");
                None
            }
        }
    })
}

/// 走显卡直编的机器能不能编 AV1：直接问 NVENC（驱动要支持接口 12.0、显卡要能编）。None = 这台机器不走显卡直编
pub fn av1_direct() -> Option<bool> {
    static C: OnceLock<Option<bool>> = OnceLock::new();
    *C.get_or_init(|| {
        if disabled() || caps().is_err() {
            return None;
        }
        match new_device().and_then(|(d, _)| nvenc::av1_ok(&d)) {
            Ok(ok) => {
                log::info!("显卡直编：AV1 {}", if ok { "能编" } else { "不能编" });
                Some(ok)
            }
            Err(e) => {
                // 问不出来也不去建 Media Foundation 的那个（原因同上），当作不能编
                log::warn!("显卡直编：查询 AV1 能力出错（{e:#}），这台机器不用 AV1");
                Some(false)
            }
        }
    })
}

/// 默认显卡上建一个 D3D 设备（查询能力用；采集给不出显卡设备时编码也用它）
fn new_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut dev, mut ctx) = (None, None);
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )
        .map_err(|e| anyhow::Error::new(nvenc::Unsupported(format!("建不了显卡设备：{e}"))))?;
    }
    Ok((dev.ok_or_else(|| anyhow!("没有显卡设备"))?, ctx.ok_or_else(|| anyhow!("没有显卡设备"))?))
}

// ---------------- 从共享采集取画面 ----------------

enum Got {
    Frame,
    Timeout,
    /// 采集换了显卡设备（切到安全桌面再回来、显卡驱动重置等）：要在新设备上重建
    NewDevice,
    Failed(String),
}

/// 自己建的设备（采集给不出显卡设备时）的代号：和采集的任何设备都对不上，采集一有显卡画面就换过去
const OWN_DEVICE: u64 = u64::MAX;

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
    /// 内存画面要缩放时先传到这张来源尺寸的纹理上
    upload: Option<(ID3D11Texture2D, u32, u32)>,
    last_seq: u64,
    min_interval: Duration,
    last_out: Instant,
    /// 累计耗时（微秒）：限速等待、等新画面、拷贝 / 缩放 / 上传；以及帧数
    timing: [u64; 3],
    timed_frames: u32,
    /// 最近一帧是怎么到编码纹理上的：拷贝 / 显卡缩放 / 内存上传
    how: &'static str,
}

fn make_tex(device: &ID3D11Device, w: u32, h: u32) -> Result<ID3D11Texture2D> {
    let d = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { device.CreateTexture2D(&d, None, Some(&mut t))? };
    t.ok_or_else(|| anyhow!("建纹理失败"))
}

impl GpuSub {
    fn new(out_w: u32, out_h: u32, fps: u32) -> Result<Self> {
        let hub = hub_open(fps, crate::displays::capture_target().id)?;
        // 登记成显卡直编，并让采集线程马上补一帧
        hub.gpu_subs.fetch_add(1, Ordering::Relaxed);
        hub.regen.store(true, Ordering::Relaxed);
        // 采集线程每轮开头登记设备：刚建好的采集要等它转一圈。一直没有（兼容截屏、HDR）就自己建一个，传内存画面上来编
        let t0 = Instant::now();
        let (dev_gen, device, context) = loop {
            if let Some(d) = hub.dev.lock().unwrap().clone() {
                break d;
            }
            if t0.elapsed() > Duration::from_millis(600) {
                let (d, c) = match new_device() {
                    Ok(v) => v,
                    Err(e) => {
                        hub.gpu_subs.fetch_sub(1, Ordering::Relaxed);
                        return Err(e);
                    }
                };
                log::info!("采集暂时给不出显卡画面（{}），先传内存画面上显卡编码", hub.hdr.lock().unwrap());
                break (OWN_DEVICE, d, c);
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let own = match make_tex(&device, out_w, out_h) {
            Ok(t) => t,
            Err(e) => {
                hub.gpu_subs.fetch_sub(1, Ordering::Relaxed);
                return Err(e);
            }
        };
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
            upload: None,
            last_seq: 0,
            min_interval: Duration::from_secs_f64(1.0 / fps.max(1) as f64),
            last_out: Instant::now() - Duration::from_secs(1),
            timing: [0; 3],
            timed_frames: 0,
            how: "拷贝",
        })
    }

    fn next(&mut self, timeout: Duration) -> Got {
        let t0 = Instant::now();
        let since = self.last_out.elapsed();
        if since < self.min_interval {
            std::thread::sleep(self.min_interval - since);
        }
        let t1 = Instant::now();
        let (tex, bgra, w, h, gen) = {
            let guard = self.hub.frame.lock().unwrap();
            let last = self.last_seq;
            let (guard, _) = self.hub.cv.wait_timeout_while(guard, timeout, |f| f.as_ref().is_none_or(|f| f.seq <= last)).unwrap();
            let Some(f) = guard.as_ref().filter(|f| f.seq > last) else {
                // 没等到新画面也是“等”：不记的话，画面静止时每 33 毫秒空等一次全算进了编码耗时，
                // 控制端显示“编码耗时 32 毫秒”并据此报“编码跟不上”（实际编码 3.8 毫秒）
                crate::video::note_wait(t0.elapsed());
                return Got::Timeout;
            };
            self.last_seq = f.seq;
            (f.tex.clone(), f.bgra.clone(), f.w as u32, f.h as u32, f.dev_gen)
        };
        let t2 = Instant::now();
        crate::video::note_wait(t2 - t0);
        let r = match (tex, bgra) {
            (Some(tex), _) => {
                if gen != self.dev_gen {
                    return Got::NewDevice;
                }
                if (w, h) == self.out {
                    self.how = "拷贝";
                    unsafe { self.context.CopyResource(&self.own, &tex) };
                    Ok(())
                } else {
                    self.how = "显卡缩放";
                    self.scale(&tex, w, h)
                }
            }
            (None, Some(bgra)) => {
                self.how = "内存上传";
                self.upload(&bgra, w, h)
            }
            (None, None) => return Got::Timeout,
        };
        if let Err(e) = r {
            return Got::Failed(format!("画面送上编码纹理失败（{w}x{h} → {}x{}，{}）：{e:#}", self.out.0, self.out.1, self.how));
        }
        self.last_out = paced(self.last_out, self.min_interval, t2);
        for (slot, d) in self.timing.iter_mut().zip([t1 - t0, t2 - t1, t2.elapsed()]) {
            *slot += d.as_micros() as u64;
        }
        self.timed_frames += 1;
        Got::Frame
    }

    /// 内存里的画面（兼容截屏、HDR 换算后的画面）传上显卡：尺寸一样直接写编码纹理，不一样先传再缩放
    fn upload(&mut self, bgra: &[u8], w: u32, h: u32) -> Result<()> {
        if bgra.len() < (w * h * 4) as usize {
            bail!("内存画面尺寸不对");
        }
        if (w, h) == self.out {
            unsafe { self.context.UpdateSubresource(&self.own, 0, None, bgra.as_ptr() as *const _, w * 4, 0) };
            return Ok(());
        }
        if self.upload.as_ref().is_none_or(|u| (u.1, u.2) != (w, h)) {
            self.upload = Some((make_tex(&self.device, w, h)?, w, h));
        }
        let src = self.upload.as_ref().unwrap().0.clone();
        unsafe { self.context.UpdateSubresource(&src, 0, None, bgra.as_ptr() as *const _, w * 4, 0) };
        self.scale(&src, w, h)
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
}

impl NvState {
    fn new(w: u32, h: u32, fps: u32, kbps: u32, codec: Codec, c444: bool) -> Result<Self> {
        let sub = GpuSub::new(w, h, fps)?;
        let nc = match codec {
            Codec::H264 => NvCodec::H264,
            Codec::H265 => NvCodec::H265,
            Codec::Av1 => NvCodec::Av1,
        };
        let enc = match NvEncoder::new(&sub.device, w, h, fps, kbps, nc, c444) {
            Ok(e) => e,
            // 不是“不支持”的失败：带上这个设备是哪块显卡、什么驱动，事后才查得出原因
            Err(e) if !nvenc::is_unsupported(&e) => return Err(e.context(format!("显卡 {}", describe(&sub.device)))),
            // 这么大的画面显卡编不了 4:4:4（4:4:4 的尺寸上限比 4:2:0 小）：这一路用 4:2:0，外壳标志里照实标明
            Err(e) if c444 && nvenc::is_unsupported(&e) => {
                log::warn!("NVENC 编不了这路 4:4:4（{e:#}），这一路用 4:2:0");
                *WHY_NO444.lock().unwrap() = format!("对方显卡编不了这一路的 4:4:4（{e:#}），用普通画质");
                NvEncoder::new(&sub.device, w, h, fps, kbps, nc, false)?
            }
            Err(e) => return Err(e),
        };
        Ok(Self { sub, enc })
    }
}

pub struct NvPipeline {
    nv: Option<NvState>,
    /// 编码器坏了、正在重建时的原因（监测卡片上显示），以及下次重建的时间
    broken: String,
    retry_at: Instant,
    w: u32,
    h: u32,
    fps: u32,
    kbps: u32,
    codec: Codec,
    want444: bool,
    pending: VecDeque<Encoded>,
    force_key: bool,
    have_frame: bool,
    last_sent: Instant,
    refine_left: u32,
    refine_small: u32,
    errs: u32,
    rebuilds: u32,
    enc_us: u64,
    enc_frames: u32,
}

/// 设备所在的显卡：名称、厂商、驱动版本、是不是采集给的设备（写进出错日志）
fn describe(device: &ID3D11Device) -> String {
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    unsafe {
        let Ok(adapter) = device.cast::<IDXGIDevice>().and_then(|d| d.GetAdapter()) else {
            return "（读不到显卡信息）".into();
        };
        let Ok(desc) = adapter.GetDesc() else {
            return "（读不到显卡信息）".into();
        };
        let name = String::from_utf16_lossy(&desc.Description[..desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len())]);
        // 驱动版本四段各占 16 位
        let drv = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).map(|v| format!("{}.{}.{}.{}", (v >> 48) & 0xffff, (v >> 32) & 0xffff, (v >> 16) & 0xffff, v & 0xffff)).unwrap_or_else(|_| "?".into());
        format!("{name}（厂商 {:04x}，驱动 {drv}）", desc.VendorId)
    }
}

/// 这一路为什么没编成 4:4:4（给控制端显示）：空 = 没有已知原因
static WHY_NO444: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
pub fn why_no444() -> String {
    WHY_NO444.lock().unwrap().clone()
}

/// 显卡直编最近一次“支持却建不起来”的时间：之后一段时间不再试，直接走 Media Foundation
static BROKEN_AT: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
/// 建不起来之后隔多久再试一次（显卡驱动重置、升级完成后能自己恢复）
const BROKEN_RETRY: Duration = Duration::from_secs(300);

/// 这台机器支持显卡直编就建显卡直编流水线：None = 这一路不走显卡直编（调用方建 Media Foundation 流水线）。
/// 支持却建不起来是要修的问题：记 error（会带整包日志上报），但不让会话没有画面——这一路退回 Media Foundation，
/// 过一阵再建流水线时重试
pub fn open(w: u32, h: u32, fps: u32, kbps: u32, codec: Codec, c444: bool) -> Option<Result<NvPipeline>> {
    if disabled() {
        log::info!("不走显卡直编：已用环境变量 SUPERDESK_GPU=0 关闭");
        return None;
    }
    // 不是 NVIDIA 的机器直接跳过，不去碰采集
    if let Err(why) = caps() {
        log::debug!("不走显卡直编：{why}");
        return None;
    }
    if BROKEN_AT.lock().unwrap().is_some_and(|t| t.elapsed() < BROKEN_RETRY) {
        log::debug!("不走显卡直编：刚才建不起来，过一阵再试");
        return None;
    }
    prepare_thread();
    match NvState::new(w, h, fps, kbps, codec, c444) {
        Ok(nv) => {
            *BROKEN_AT.lock().unwrap() = None;
            if nv.enc.chroma444 || !c444 {
                WHY_NO444.lock().unwrap().clear();
            }
            log::info!("显卡直编流水线：{w}x{h} @{fps}fps {kbps}kbps，{}", nv.enc.name());
            Some(Ok(NvPipeline {
                nv: Some(nv),
                broken: String::new(),
                retry_at: Instant::now(),
                w,
                h,
                fps,
                kbps,
                codec,
                want444: c444,
                pending: VecDeque::new(),
                force_key: true,
                have_frame: false,
                last_sent: Instant::now(),
                refine_left: REFINE_FRAMES,
                refine_small: 0,
                errs: 0,
                rebuilds: 0,
                enc_us: 0,
                enc_frames: 0,
            }))
        }
        // 采集用的是别家显卡（双显卡笔记本里核显在输出）等：这台机器的这块屏幕不支持
        Err(e) if nvenc::is_unsupported(&e) => {
            log::info!("这块屏幕不支持显卡直编，用 Media Foundation：{e:#}");
            None
        }
        Err(e) => {
            *BROKEN_AT.lock().unwrap() = Some(Instant::now());
            *WHY_NO444.lock().unwrap() = format!("对方电脑的显卡直接编码启动失败，已改用系统编码器（不支持真彩），{} 分钟后自动重试。原因：{e:#}", BROKEN_RETRY.as_secs() / 60);
            log::error!("显卡直编建不起来，这一路退回 Media Foundation（没有真彩），{} 分钟后再试：{e:#}", BROKEN_RETRY.as_secs() / 60);
            None
        }
    }
}

impl NvPipeline {
    /// 重建编码器（和取画面的订阅）。失败了 1 秒后再试，期间不出画面
    fn rebuild(&mut self, why: &str) {
        self.rebuilds += 1;
        self.nv = None;
        match NvState::new(self.w, self.h, self.fps, self.kbps, self.codec, self.want444) {
            Ok(nv) => {
                log::info!("重建显卡编码器（{why}，本会话第 {} 次）：{}", self.rebuilds, nv.enc.name());
                self.nv = Some(nv);
                self.broken.clear();
                self.errs = 0;
                self.force_key = true;
                self.have_frame = false;
                self.refine_left = REFINE_FRAMES;
            }
            Err(e) => {
                if self.broken.is_empty() {
                    log::error!("重建显卡编码器失败（{why}）：{e:#}");
                }
                self.broken = format!("{why}；重建失败：{e:#}");
                self.retry_at = Instant::now() + Duration::from_secs(1);
            }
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
            if Instant::now() >= self.retry_at {
                let why = self.broken.clone();
                self.rebuild(&why);
            }
            if self.nv.is_none() {
                std::thread::sleep(timeout.min(Duration::from_millis(200)));
                return None;
            }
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
            // 采集换了显卡设备：在新设备上重建（正常情况，不算错）
            Got::NewDevice => {
                self.rebuild("采集换了显卡设备");
                return None;
            }
            Got::Failed(why) => {
                log::error!("{why}");
                self.rebuild(&why);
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
                self.force_key = true;
                // 第一次就记 error：显卡编码出错是要修的问题，整包日志上报
                if self.errs == 1 {
                    log::error!("显卡编码失败：{e:#}");
                }
                if self.errs >= 3 {
                    self.rebuild(&format!("NVENC 连续 3 次报错：{e:#}"));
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
        // 画面静止时立刻用上一帧出关键帧
        if self.have_frame && self.nv.is_some() && self.last_sent.elapsed() > Duration::from_millis(100) {
            self.force_key = false;
            match self.encode(true) {
                Ok(Some(e)) => self.pending.push_back(e),
                Ok(None) => self.force_key = true,
                Err(e) => {
                    log::error!("显卡编码关键帧失败：{e:#}");
                    self.force_key = true;
                }
            }
            self.last_sent = Instant::now();
        }
    }

    fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    fn hardware(&self) -> bool {
        true
    }

    fn set_bitrate(&mut self, kbps: u32) {
        self.kbps = kbps;
        if let Some(nv) = self.nv.as_mut() {
            if let Err(e) = nv.enc.set_bitrate(kbps) {
                log::error!("显卡编码器改码率失败：{e:#}");
            }
        }
    }

    fn detail(&mut self) -> String {
        let Some(nv) = self.nv.as_mut() else {
            return format!("显卡编码器坏了，正在重建：{}", self.broken);
        };
        let enc = if self.enc_frames > 0 { self.enc_us as f64 / self.enc_frames as f64 / 1000.0 } else { 0.0 };
        (self.enc_us, self.enc_frames) = (0, 0);
        let s = &mut nv.sub;
        let n = s.timed_frames.max(1) as f64 * 1000.0;
        let t = s.timing.map(|v| v as f64 / n);
        (s.timing, s.timed_frames) = ([0; 3], 0);
        let (wait, read) = *s.hub.read_ms.lock().unwrap();
        let hdr = s.hub.hdr.lock().unwrap().clone();
        format!(
            "{}｜采集：等桌面{wait:.1} 显卡拷贝{read:.1}｜本会话：限速{:.1} 等画面{:.1} {}{:.1} 编码{enc:.1} 毫秒{}{}",
            nv.enc.name(),
            t[0],
            t[1],
            s.how,
            t[2],
            if hdr.is_empty() { String::new() } else { format!(" · {hdr}") },
            if self.rebuilds > 0 { format!(" · 重建过 {} 次", self.rebuilds) } else { String::new() }
        )
    }

    fn chroma444(&self) -> bool {
        self.nv.as_ref().is_some_and(|n| n.enc.chroma444)
    }
}
