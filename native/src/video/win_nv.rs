//! 显卡直编流水线（NVIDIA）：共享采集线程把桌面画面留在显卡上（见 win_mf.rs 的 Hub），
//! 这里在同一个 D3D 设备上拷贝 / 缩放到自己的纹理，直接交给 NVENC（见 nvenc.rs）。
//! 整条路上画面不进内存：省掉每帧几十毫秒的读回和 CPU 转格式，还能编 4:4:4（真彩）。
//!
//! 非黑即白：这台机器不支持（不是 NVIDIA 显卡、驱动太旧、显卡编不了这么大的画面）才不走这条路；
//! 支持就一直用它，不因为出错悄悄换回 Media Foundation——出错时重建编码器、记 error（整包上报），找原因修。
//! 采集暂时给不出显卡画面时（兼容截屏、HDR 浮点画面）把内存里的画面传上显卡，照样用 NVENC 编。
use super::*;
use crate::video::nvenc::{self, HdrMeta, NvCodec, NvEncoder};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_QUALITY, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE,
    D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_NEVER, D3D11_CULL_NONE,
    D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RENDER_TARGET_VIEW_DESC_0,
    D3D11_RTV_DIMENSION_TEXTURE2D, D3D11_SAMPLER_DESC, D3D11_TEX2D_RTV, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_P010, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16_UNORM, DXGI_RATIONAL, DXGI_SAMPLE_DESC};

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

/// 走显卡直编的机器能不能编 10 位（HDR 要）：(H.265, AV1)。None = 这台机器不走显卡直编（目前 HDR 只有这条路）
pub fn hdr10_direct() -> Option<(bool, bool)> {
    static C: OnceLock<Option<(bool, bool)>> = OnceLock::new();
    *C.get_or_init(|| {
        if disabled() || caps().is_err() {
            return None;
        }
        match new_device().and_then(|(d, _)| nvenc::hdr10_ok(&d)) {
            Ok(v) => {
                log::info!("显卡直编：10 位（HDR）H.265 {} / AV1 {}", if v.0 { "能编" } else { "不能编" }, if v.1 { "能编" } else { "不能编" });
                Some(v)
            }
            Err(e) => {
                log::warn!("显卡直编：查询 10 位编码能力出错（{e:#}），这台机器不发 HDR");
                Some((false, false))
            }
        }
    })
}

/// 本线程的采集目标（那块显示器）现在是不是开着 HDR
pub fn display_hdr_on() -> bool {
    display_hdr(&crate::displays::capture_target().id).0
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
    /// HDR 直编：编码纹理是 P010，画面由着色器转成 10 位 BT.2020 PQ 写上去
    conv: Option<HdrConv>,
    /// 普通内容在 HDR 里的亮度（系统设置的“SDR 内容亮度”，尼特），以及上次读它的时刻
    white: (f32, Instant),
    /// 上一帧是不是 HDR 浮点画面，以及到什么时候之前加紧重读 SDR 内容亮度。
    /// 会话中途打开 HDR 时手里的亮度还是关着时读的（系统报 80 尼特），照它换算桌面白会亮好几倍——打开 HDR 先白一下就是这个；
    /// 所以画面种类一变就立刻重读，之后 5 秒内每 0.25 秒再读（系统切换时过一会儿才报准）
    white_scrgb: bool,
    white_fast_until: Instant,
}

fn make_tex(device: &ID3D11Device, w: u32, h: u32) -> Result<ID3D11Texture2D> {
    make_tex_fmt(device, w, h, DXGI_FORMAT_B8G8R8A8_UNORM)
}

fn make_tex_fmt(device: &ID3D11Device, w: u32, h: u32, format: DXGI_FORMAT) -> Result<ID3D11Texture2D> {
    let d = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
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
    fn subs(hub: &Hub, hdr: bool) -> &AtomicU32 {
        if hdr { &hub.hdr_subs } else { &hub.gpu_subs }
    }

    fn new(out_w: u32, out_h: u32, fps: u32, hdr: bool) -> Result<Self> {
        let hub = hub_open(fps, crate::displays::capture_target().id)?;
        // 登记成显卡直编（HDR 的另记），并让采集线程马上补一帧
        Self::subs(&hub, hdr).fetch_add(1, Ordering::Relaxed);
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
                        Self::subs(&hub, hdr).fetch_sub(1, Ordering::Relaxed);
                        return Err(e);
                    }
                };
                log::info!("采集暂时给不出显卡画面（{}），先传内存画面上显卡编码", hub.hdr.lock().unwrap());
                break (OWN_DEVICE, d, c);
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // HDR：编码纹理是 P010（10 位 4:2:0），再建好往上面写画面的着色器
        let made = if hdr {
            if out_w % 2 != 0 || out_h % 2 != 0 {
                Err(anyhow!("HDR 要偶数尺寸的画面（{out_w}x{out_h}）"))
            } else {
                make_tex_fmt(&device, out_w, out_h, DXGI_FORMAT_P010)
                    .context("建 P010 纹理")
                    .and_then(|t| HdrConv::new(&device, &t, out_w, out_h).map(|c| (t, Some(c))))
            }
        } else {
            make_tex(&device, out_w, out_h).map(|t| (t, None))
        };
        let (own, conv) = match made {
            Ok(v) => v,
            Err(e) => {
                Self::subs(&hub, hdr).fetch_sub(1, Ordering::Relaxed);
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
            conv,
            white: (sdr_white_nits().unwrap_or(SDR_WHITE_DEFAULT), Instant::now()),
            white_scrgb: false,
            white_fast_until: Instant::now() + Duration::from_secs(5),
        })
    }

    fn next(&mut self, timeout: Duration) -> Got {
        let t0 = Instant::now();
        let since = self.last_out.elapsed();
        if since < self.min_interval {
            std::thread::sleep(self.min_interval - since);
        }
        let t1 = Instant::now();
        let (tex, bgra, w, h, gen, tex16, cur) = {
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
            (f.tex.clone(), f.bgra.clone(), f.w as u32, f.h as u32, f.dev_gen, f.tex16.clone(), f.cur.clone())
        };
        let t2 = Instant::now();
        crate::video::note_wait(t2 - t0);
        if self.conv.is_some() {
            let scrgb = tex16.is_some();
            if scrgb != self.white_scrgb {
                self.white_scrgb = scrgb;
                self.white_fast_until = Instant::now() + Duration::from_secs(5);
                self.white.1 = Instant::now() - Duration::from_secs(10);
            }
            let every = if Instant::now() < self.white_fast_until { Duration::from_millis(250) } else { Duration::from_secs(2) };
            if self.white.1.elapsed() > every {
                let n = sdr_white_nits().unwrap_or(SDR_WHITE_DEFAULT);
                if (n - self.white.0).abs() >= 1.0 {
                    log::info!("HDR 直编：SDR 内容亮度 {} → {} 尼特", self.white.0.round(), n.round());
                }
                self.white = (n, Instant::now());
            }
        }
        let white = self.white.0;
        let r = match (tex, bgra) {
            // HDR 直编：有 HDR 浮点画面就原样转成 10 位；显示器这会儿没开 HDR（来的是普通画面）就按“SDR 内容亮度”放进 HDR 码流
            _ if self.conv.is_some() && tex16.is_some() => {
                if gen != self.dev_gen {
                    return Got::NewDevice;
                }
                self.how = "HDR 转 10 位";
                self.conv.as_mut().unwrap().run(&self.context, tex16.as_ref().unwrap(), (w, h), true, white, cur.as_deref())
            }
            (Some(tex), _) if self.conv.is_some() => {
                if gen != self.dev_gen {
                    return Got::NewDevice;
                }
                self.how = "普通画面转 10 位";
                self.conv.as_mut().unwrap().run(&self.context, &tex, (w, h), false, white, None)
            }
            (None, Some(bgra)) if self.conv.is_some() => {
                self.how = "内存上传转 10 位";
                (|| {
                    if bgra.len() < (w * h * 4) as usize {
                        bail!("内存画面尺寸不对");
                    }
                    if self.upload.as_ref().is_none_or(|u| (u.1, u.2) != (w, h)) {
                        self.upload = Some((make_tex(&self.device, w, h)?, w, h));
                    }
                    let src = self.upload.as_ref().unwrap().0.clone();
                    unsafe { self.context.UpdateSubresource(&src, 0, None, bgra.as_ptr() as *const _, w * 4, 0) };
                    self.conv.as_mut().unwrap().run(&self.context, &src, (w, h), false, white, None)
                })()
            }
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
        Self::subs(&self.hub, self.conv.is_some()).fetch_sub(1, Ordering::Relaxed);
    }
}

// ---------------- HDR：scRGB / sRGB 画面 → 10 位 BT.2020 PQ 的 P010 ----------------

/// 读不到系统的“SDR 内容亮度”时，普通内容在 HDR 里按这个亮度放（BT.2408 的参考白，尼特）
const SDR_WHITE_DEFAULT: f32 = 203.0;

/// 转换用的着色器。输入是桌面画面：HDR 浮点画面（scRGB：BT.709 原色、线性、1.0 = 80 尼特，可以超过 1 也可以是负的）
/// 或普通 8 位画面（sRGB，按 white 给的亮度放进去）。输出 BT.2020 原色、PQ 曲线、BT.2020 非恒定亮度矩阵、有限范围的 10 位 YUV，
/// 亮度面和色度面各画一遍（P010 的两个面各有一个渲染目标）。缩放也在这里做（双线性）；色度面是半尺寸，采样点落在 2×2 的正中。
/// 指针另画一个小方块叠上去（预乘过透明度的 sRGB 图）。
/// 这一步自己做而不交给驱动：结果只由这段代码决定，换哪家的编码器都一样
const HDR_HLSL: &str = r#"
cbuffer C : register(b0) { float4 rect; float mode; float plane; float white; float cursor; };
struct V { float4 p : SV_Position; float2 uv : TEXCOORD0; };
V vs(uint id : SV_VertexID) {
    float2 c = float2(id & 1, id >> 1);
    V o;
    o.p = float4(rect.xy + c * rect.zw, 0, 1);
    o.uv = c;
    return o;
}
Texture2D t : register(t0);
SamplerState s : register(s0);
float3 pq(float3 l) {
    float3 p = pow(max(l, 0), 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1 + 18.6875 * p), 78.84375);
}
float3 srgb2lin(float3 c) {
    float3 lo = c / 12.92;
    float3 hi = pow((c + 0.055) / 1.055, 2.4);
    return lerp(hi, lo, step(c, 0.04045));
}
float4 ps(V i) : SV_Target {
    float4 c = t.Sample(s, i.uv);
    float a = 1;
    if (cursor > 0.5) {
        a = c.a;
        c.rgb = a > 0.001 ? c.rgb / a : float3(0, 0, 0);
    }
    float3 lin = c.rgb * white;
    if (mode > 0.5) lin = srgb2lin(saturate(c.rgb)) * white;
    float3 w = float3(dot(lin, float3(0.627404, 0.329283, 0.043313)), dot(lin, float3(0.069097, 0.919540, 0.011362)), dot(lin, float3(0.016391, 0.088013, 0.895595)));
    float3 e = pq(max(w, 0) * 0.008);
    float y = dot(e, float3(0.2627, 0.6780, 0.0593));
    float k = 64.0 / 65535.0;
    if (plane < 0.5) return float4((64 + 876 * y) * k, 0, 0, a);
    return float4((512 + 896 * (e.b - y) / 1.8814) * k, (512 + 896 * (e.r - y) / 1.4746) * k, 0, a);
}
"#;

/// 用系统自带的着色器编译器（d3dcompiler_47.dll，Windows 8.1 起自带）编一个入口。运行时再加载：没有它的系统只是发不了 HDR
fn compile_hlsl(entry: &str, target: &str) -> Result<Vec<u8>> {
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    type Compile = unsafe extern "system" fn(
        *const c_void, usize, *const u8, *const c_void, *const c_void, *const u8, *const u8, u32, u32, *mut *mut c_void, *mut *mut c_void,
    ) -> i32;
    unsafe {
        let lib = LoadLibraryW(w!("d3dcompiler_47.dll")).context("加载 d3dcompiler_47.dll")?;
        let f = GetProcAddress(lib, s!("D3DCompile")).ok_or_else(|| anyhow!("d3dcompiler_47.dll 里没有 D3DCompile"))?;
        let f: Compile = std::mem::transmute(f);
        let (entry, target) = (format!("{entry}\0"), format!("{target}\0"));
        let (mut code, mut errs) = (std::ptr::null_mut(), std::ptr::null_mut());
        let hr = f(HDR_HLSL.as_ptr() as *const c_void, HDR_HLSL.len(), std::ptr::null(), std::ptr::null(), std::ptr::null(), entry.as_ptr(), target.as_ptr(), 0, 0, &mut code, &mut errs);
        let bytes = |p: *mut c_void| -> Vec<u8> {
            if p.is_null() {
                return Vec::new();
            }
            let b = ID3DBlob::from_raw(p);
            std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec()
        };
        let (code, errs) = (bytes(code), bytes(errs));
        if hr < 0 || code.is_empty() {
            bail!("编译着色器 {} 失败（0x{:08x}）：{}", entry.trim_end_matches('\0'), hr as u32, String::from_utf8_lossy(&errs).trim());
        }
        Ok(code)
    }
}

/// 着色器的参数块（和 HLSL 里的 cbuffer C 一一对应，32 字节）
#[repr(C)]
#[derive(Clone, Copy)]
struct HdrParams {
    /// 画在哪：左上角和宽高（裁剪空间，-1～1，y 向上）
    rect: [f32; 4],
    /// 1 = 输入是 sRGB（普通画面、指针），0 = scRGB
    mode: f32,
    /// 0 = 亮度面，1 = 色度面
    plane: f32,
    /// 输入是 sRGB 时：普通内容的白放在多亮（scRGB 单位：尼特 / 80）；输入是 scRGB 时：整体亮度的倍数（见 run）
    white: f32,
    /// 1 = 在画指针（输入预乘过透明度，要混合）
    cursor: f32,
}

struct HdrConv {
    device: ID3D11Device,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    rtv_y: ID3D11RenderTargetView,
    rtv_uv: ID3D11RenderTargetView,
    sampler: ID3D11SamplerState,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    params: ID3D11Buffer,
    out: (u32, u32),
    /// 来源纹理的着色器视图（来源就那么两三张，按纹理缓存）
    srvs: Vec<(usize, ID3D11Texture2D, ID3D11ShaderResourceView)>,
    /// 指针图传到显卡上的那张小纹理
    cur_tex: Option<(ID3D11Texture2D, ID3D11ShaderResourceView, u32, u32)>,
}

impl HdrConv {
    fn new(device: &ID3D11Device, p010: &ID3D11Texture2D, w: u32, h: u32) -> Result<Self> {
        static CODE: OnceLock<std::result::Result<(Vec<u8>, Vec<u8>), String>> = OnceLock::new();
        let (vsb, psb) = CODE
            .get_or_init(|| Ok((compile_hlsl("vs", "vs_4_0").map_err(|e| format!("{e:#}"))?, compile_hlsl("ps", "ps_4_0").map_err(|e| format!("{e:#}"))?)))
            .as_ref()
            .map_err(|e| anyhow!("{e}"))?;
        unsafe {
            let (mut vs, mut ps) = (None, None);
            device.CreateVertexShader(vsb, None, Some(&mut vs)).context("建顶点着色器")?;
            device.CreatePixelShader(psb, None, Some(&mut ps)).context("建像素着色器")?;
            // P010 的两个面各一个渲染目标：亮度面按 16 位单通道，色度面按 16 位双通道（半尺寸）
            let rtv = |format: DXGI_FORMAT| -> Result<ID3D11RenderTargetView> {
                let d = D3D11_RENDER_TARGET_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 } },
                };
                let mut v = None;
                device.CreateRenderTargetView(p010, Some(&d), Some(&mut v)).context("这块显卡不能直接往 P010 纹理上画")?;
                v.ok_or_else(|| anyhow!("建渲染目标失败"))
            };
            let (rtv_y, rtv_uv) = (rtv(DXGI_FORMAT_R16_UNORM)?, rtv(DXGI_FORMAT_R16G16_UNORM)?);
            let sd = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            device.CreateSamplerState(&sd, Some(&mut sampler))?;
            // 指针用的混合：按透明度盖上去；画面本身不混合（每次画之前按需切换）
            let mut bd = D3D11_BLEND_DESC::default();
            bd.RenderTarget[0].BlendEnable = true.into();
            bd.RenderTarget[0].SrcBlend = D3D11_BLEND_SRC_ALPHA;
            bd.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
            bd.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
            bd.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
            bd.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
            bd.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
            bd.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
            let mut blend = None;
            device.CreateBlendState(&bd, Some(&mut blend))?;
            let rd = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() };
            let mut raster = None;
            device.CreateRasterizerState(&rd, Some(&mut raster))?;
            let cd = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<HdrParams>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut params = None;
            device.CreateBuffer(&cd, None, Some(&mut params))?;
            let missing = || anyhow!("建着色器资源失败");
            Ok(Self {
                device: device.clone(),
                vs: vs.ok_or_else(missing)?,
                ps: ps.ok_or_else(missing)?,
                rtv_y,
                rtv_uv,
                sampler: sampler.ok_or_else(missing)?,
                blend: blend.ok_or_else(missing)?,
                raster: raster.ok_or_else(missing)?,
                params: params.ok_or_else(missing)?,
                out: (w, h),
                srvs: Vec::new(),
                cur_tex: None,
            })
        }
    }

    fn srv(&mut self, tex: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView> {
        let k = tex.as_raw() as usize;
        if let Some(v) = self.srvs.iter().find(|v| v.0 == k) {
            return Ok(v.2.clone());
        }
        let mut v = None;
        unsafe { self.device.CreateShaderResourceView(tex, None, Some(&mut v)).context("建着色器输入视图")? };
        let v = v.ok_or_else(|| anyhow!("建着色器输入视图失败"))?;
        if self.srvs.len() >= 4 {
            self.srvs.clear();
        }
        self.srvs.push((k, tex.clone(), v.clone()));
        Ok(v)
    }

    /// 把 src（size 大小；scrgb = 是不是 HDR 浮点画面）转成 10 位写到 P010 纹理上，cur 是要叠上去的指针
    fn run(&mut self, ctx: &ID3D11DeviceContext, src: &ID3D11Texture2D, size: (u32, u32), scrgb: bool, white_nits: f32, cur: Option<&HubCursor>) -> Result<()> {
        let srv = self.srv(src)?;
        // 指针图先传上显卡
        let mut cur_srv = None;
        if let Some(c) = cur.filter(|c| c.w > 0 && c.h > 0 && c.bgra.len() >= (c.w * c.h * 4) as usize && size.0 > 0 && size.1 > 0) {
            if self.cur_tex.as_ref().is_none_or(|t| (t.2, t.3) != (c.w, c.h)) {
                let t = make_tex(&self.device, c.w, c.h)?;
                let mut v = None;
                unsafe { self.device.CreateShaderResourceView(&t, None, Some(&mut v))? };
                self.cur_tex = Some((t, v.ok_or_else(|| anyhow!("建指针视图失败"))?, c.w, c.h));
            }
            let t = self.cur_tex.as_ref().unwrap();
            unsafe { ctx.UpdateSubresource(&t.0, 0, None, c.bgra.as_ptr() as *const _, c.w * 4, 0) };
            let (sw, sh) = (size.0 as f32, size.1 as f32);
            cur_srv = Some((t.1.clone(), [c.x as f32 / sw * 2.0 - 1.0, 1.0 - c.y as f32 / sh * 2.0, c.w as f32 / sw * 2.0, -(c.h as f32 / sh * 2.0)]));
        }
        // 亮度按“桌面白 = 参考白（203 尼特）”发，不按被控端屏幕上的绝对亮度发：
        // 被控端把“SDR 内容亮度”调得高（实测 480 尼特）时，照绝对亮度发过去，对端整个桌面比它自己的白亮两倍多、一片发白。
        // 所以 HDR 画面整体乘上 203 / 被控端的 SDR 亮度（高光比桌面白亮多少倍原样保留）；普通画面的白直接放在 203
        let white = SDR_WHITE_DEFAULT / 80.0;
        let gain = if scrgb { SDR_WHITE_DEFAULT / white_nits.max(40.0) } else { white };
        // 这个设备的上下文和采集线程、别的会话共用：设状态到画完这一串不能被别的线程插进来
        let mt = ctx.cast::<ID3D11Multithread>().ok();
        unsafe {
            if let Some(mt) = &mt {
                mt.Enter();
            }
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&self.ps, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.RSSetState(&self.raster);
            for plane in 0..2u32 {
                let (rtv, vw, vh) = if plane == 0 { (&self.rtv_y, self.out.0, self.out.1) } else { (&self.rtv_uv, self.out.0 / 2, self.out.1 / 2) };
                ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: vw as f32, Height: vh as f32, MinDepth: 0.0, MaxDepth: 1.0 }]));
                // 画面：铺满，不混合
                let p = HdrParams { rect: [-1.0, 1.0, 2.0, -2.0], mode: if scrgb { 0.0 } else { 1.0 }, plane: plane as f32, white: gain, cursor: 0.0 };
                ctx.UpdateSubresource(&self.params, 0, None, &p as *const _ as *const c_void, 0, 0);
                ctx.OMSetBlendState(None, None, 0xffff_ffff);
                ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
                ctx.Draw(4, 0);
                // 指针：小方块，按透明度盖上去
                if let Some((cs, rect)) = &cur_srv {
                    let p = HdrParams { rect: *rect, mode: 1.0, plane: plane as f32, white, cursor: 1.0 };
                    ctx.UpdateSubresource(&self.params, 0, None, &p as *const _ as *const c_void, 0, 0);
                    ctx.OMSetBlendState(&self.blend, None, 0xffff_ffff);
                    ctx.PSSetShaderResources(0, Some(&[Some(cs.clone())]));
                    ctx.Draw(4, 0);
                }
            }
            // 画完把目标和输入都解绑：P010 纹理接着要交给编码器读，来源纹理采集线程接着要往里拷
            ctx.OMSetRenderTargets(None, None);
            ctx.PSSetShaderResources(0, Some(&[None]));
            ctx.OMSetBlendState(None, None, 0xffff_ffff);
            if let Some(mt) = &mt {
                mt.Leave();
            }
        }
        Ok(())
    }
}

/// 自检（命令行 --hdr-selftest）：在显卡上把几块已知颜色的画面转成 P010，读回来和按公式算的 10 位数值对比。
/// 验证着色器能编译、这块显卡能往 P010 上画、换算公式没写错；顺带报本机的 HDR 状态和 10 位编码能力
pub fn hdr_selftest() -> Vec<String> {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
    let mut out = Vec::new();
    let (on, meta) = display_hdr("");
    out.push(format!("主显示器 HDR：{}，系统报的参数：{meta:?}，SDR 内容亮度：{:?} 尼特", if on { "开" } else { "关" }, sdr_white_nits()));
    out.push(format!("显卡直编 10 位编码（H.265, AV1）：{:?}", if caps().is_ok() { hdr10_direct() } else { None }));
    let r = (|| -> Result<Vec<String>> {
        let (device, ctx) = new_device()?;
        out_push_device(&device, &mut out);
        let (w, h) = (64u32, 64u32);
        let p010 = make_tex_fmt(&device, w, h, DXGI_FORMAT_P010).context("建 P010 纹理")?;
        let mut conv = HdrConv::new(&device, &p010, w, h)?;
        let f16 = make_tex_fmt(&device, w, h, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
        let bgra = make_tex(&device, w, h)?;
        // 读回用的暂存纹理
        let mut sd = D3D11_TEXTURE2D_DESC::default();
        unsafe { p010.GetDesc(&mut sd) };
        sd.Usage = D3D11_USAGE_STAGING;
        sd.BindFlags = 0;
        sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        unsafe { device.CreateTexture2D(&sd, None, Some(&mut staging))? };
        let staging = staging.ok_or_else(|| anyhow!("建暂存纹理失败"))?;
        let pq = |nits: f64| -> f64 {
            let p = (nits.max(0.0) / 10000.0).powf(0.1593017578125);
            ((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p)).powf(78.84375)
        };
        // 按公式算：线性的 BT.709 三色（尼特）→ 10 位的 Y、Cb、Cr
        let expect = |rgb: [f64; 3]| -> [f64; 3] {
            let m = [[0.627404, 0.329283, 0.043313], [0.069097, 0.919540, 0.011362], [0.016391, 0.088013, 0.895595]];
            let e: Vec<f64> = m.iter().map(|r| pq(r[0] * rgb[0] + r[1] * rgb[1] + r[2] * rgb[2])).collect();
            let y = 0.2627 * e[0] + 0.6780 * e[1] + 0.0593 * e[2];
            [64.0 + 876.0 * y, 512.0 + 896.0 * (e[2] - y) / 1.8814, 512.0 + 896.0 * (e[0] - y) / 1.4746]
        };
        // 半精度浮点：0、1.0（80 尼特）、12.5（1000 尼特）
        let (h0, h1, h125) = (0u16, 0x3c00u16, 0x4a40u16);
        let srgb = |v: f64| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        let (h6, w203, w480) = (0x4600u16, 203.0f32, 480.0f32); // 6.0 = 480 尼特
        let cases: Vec<(&str, Option<[u16; 3]>, [u8; 3], [f64; 3], f32)> = vec![
            ("HDR 桌面白 480 尼特（SDR 亮度设的 480）→ 应落在 203", Some([h6, h6, h6]), [0; 3], expect([203.0; 3]), w480),
            ("HDR 白 80 尼特", Some([h1, h1, h1]), [0; 3], expect([80.0; 3]), w203),
            ("HDR 白 1000 尼特", Some([h125, h125, h125]), [0; 3], expect([1000.0; 3]), w203),
            ("HDR 纯红 80 尼特", Some([h1, h0, h0]), [0; 3], expect([80.0, 0.0, 0.0]), w203),
            ("HDR 黑", Some([h0, h0, h0]), [0; 3], expect([0.0; 3]), w203),
            ("普通白（按 203 尼特放）", None, [255, 255, 255], expect([203.0; 3]), w203),
            ("普通中灰 128", None, [128, 128, 128], expect([203.0 * srgb(128.0 / 255.0); 3]), w203),
            ("普通纯蓝", None, [0, 0, 255], expect([0.0, 0.0, 203.0]), w203),
        ];
        let mut lines = Vec::new();
        let mut bad = 0;
        for (name, f, b, want, white_set) in cases {
            let src = if let Some(f) = f {
                let px: Vec<u16> = (0..w * h).flat_map(|_| [f[0], f[1], f[2], 0x3c00]).collect();
                unsafe { ctx.UpdateSubresource(&f16, 0, None, px.as_ptr() as *const _, w * 8, 0) };
                &f16
            } else {
                // 内存里是 B G R A
                let px: Vec<u8> = (0..w * h).flat_map(|_| [b[2], b[1], b[0], 255]).collect();
                unsafe { ctx.UpdateSubresource(&bgra, 0, None, px.as_ptr() as *const _, w * 4, 0) };
                &bgra
            };
            conv.run(&ctx, src, (w, h), f.is_some(), white_set, None)?;
            let got = unsafe {
                ctx.CopyResource(&staging, &p010);
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
                let pitch = m.RowPitch as usize;
                let base = m.pData as *const u8;
                let rd = |off: usize| (u16::from_le_bytes([*base.add(off), *base.add(off + 1)]) >> 6) as f64;
                // 亮度面正中一个点；色度面紧跟在亮度面后面（半高，每个点两个 16 位）
                let y = rd(pitch * (h as usize / 2) + (w as usize / 2) * 2);
                let uv = pitch * h as usize + pitch * (h as usize / 4) + (w as usize / 4) * 4;
                let v = [y, rd(uv), rd(uv + 2)];
                ctx.Unmap(&staging, 0);
                v
            };
            let ok = (0..3).all(|i| (got[i] - want[i]).abs() <= 2.0);
            if !ok {
                bad += 1;
            }
            lines.push(format!(
                "{} {name}：得到 Y {:.0} Cb {:.0} Cr {:.0}，应为 Y {:.1} Cb {:.1} Cr {:.1}",
                if ok { "通过" } else { "不对" },
                got[0], got[1], got[2], want[0], want[1], want[2]
            ));
        }
        lines.push(if bad == 0 { "HDR 转换自检全部通过".into() } else { format!("HDR 转换自检有 {bad} 项不对") });
        Ok(lines)
    })();
    match r {
        Ok(l) => out.extend(l),
        Err(e) => out.push(format!("HDR 转换自检失败：{e:#}")),
    }
    out
}

fn out_push_device(device: &ID3D11Device, out: &mut Vec<String>) {
    out.push(format!("显卡：{}", describe(device)));
}

// ---------------- 流水线 ----------------

struct NvState {
    sub: GpuSub,
    enc: NvEncoder,
}

impl NvState {
    /// hdr：这一场谈定了发 HDR。HDR 这条路建不起来（显卡不能往 P010 上画、编不了 10 位等）就照普通画面建，由调用方看 enc.hdr 得知
    fn new(w: u32, h: u32, fps: u32, kbps: u32, codec: Codec, c444: bool, hdr: bool) -> Result<Self> {
        if hdr && !c444 && codec != Codec::H264 {
            match Self::build(w, h, fps, kbps, codec, false, true) {
                Ok(s) => return Ok(s),
                Err(e) if nvenc::is_unsupported(&e) => log::warn!("这一路发不了 HDR，换算成普通画面发：{e:#}"),
                // 不是“不支持”的失败是要修的问题：记 error 上报，这一路先按普通画面发
                Err(e) => log::error!("HDR 直编建不起来，这一路换算成普通画面发：{e:#}"),
            }
        }
        Self::build(w, h, fps, kbps, codec, c444, false)
    }

    fn build(w: u32, h: u32, fps: u32, kbps: u32, codec: Codec, c444: bool, hdr: bool) -> Result<Self> {
        let sub = GpuSub::new(w, h, fps, hdr)?;
        // 显示器参数随码流发给对端（读不到就用通用值）
        // 亮度按“桌面白 = 203 尼特”发（见 HdrConv::run），最高亮度跟着同一个倍数折算
        let meta = hdr.then(|| match display_hdr(&crate::displays::capture_target().id).1 {
            Some((prim, max_nits, min_nits, max_fall)) => {
                let k = SDR_WHITE_DEFAULT / sdr_white_nits().unwrap_or(SDR_WHITE_DEFAULT).max(40.0);
                HdrMeta { prim, max_nits: (max_nits * k).max(SDR_WHITE_DEFAULT), min_nits, max_fall: (max_fall * k).max(SDR_WHITE_DEFAULT) }
            }
            None => HdrMeta::fallback(),
        });
        let nc = match codec {
            Codec::H264 => NvCodec::H264,
            Codec::H265 => NvCodec::H265,
            Codec::Av1 => NvCodec::Av1,
        };
        let enc = match NvEncoder::new(&sub.device, w, h, fps, kbps, nc, c444, meta) {
            Ok(e) => e,
            // 不是“不支持”的失败：带上这个设备是哪块显卡、什么驱动，事后才查得出原因
            Err(e) if !nvenc::is_unsupported(&e) => return Err(e.context(format!("显卡 {}", describe(&sub.device)))),
            // 这么大的画面显卡编不了 4:4:4（4:4:4 的尺寸上限比 4:2:0 小）：这一路用 4:2:0，外壳标志里照实标明
            Err(e) if c444 && nvenc::is_unsupported(&e) => {
                log::warn!("NVENC 编不了这路 4:4:4（{e:#}），这一路用 4:2:0");
                *WHY_NO444.lock().unwrap() = format!("对方显卡编不了这一路的 4:4:4（{e:#}），用普通画质");
                NvEncoder::new(&sub.device, w, h, fps, kbps, nc, false, meta)?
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
    want_hdr: bool,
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
pub fn open(w: u32, h: u32, fps: u32, kbps: u32, codec: Codec, c444: bool, hdr: bool) -> Option<Result<NvPipeline>> {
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
    match NvState::new(w, h, fps, kbps, codec, c444, hdr) {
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
                want_hdr: hdr,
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
        match NvState::new(self.w, self.h, self.fps, self.kbps, self.codec, self.want444, self.want_hdr) {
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

    /// HDR 这条路出了错：这一场剩下的时间换算成普通画面发（会话不能没画面），原因已经记了 error 上报。
    /// 控制端从状态里看到这一路不再是 HDR，标识随之去掉
    fn drop_hdr(&mut self, why: &str) {
        if self.want_hdr && self.nv.as_ref().is_some_and(|n| n.enc.hdr.is_some()) {
            log::error!("HDR 直编出错（{why}），这一场改成换算后的普通画面");
            self.want_hdr = false;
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
                self.drop_hdr("画面转 10 位失败");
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
                    self.drop_hdr("10 位编码连续报错");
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

    fn hdr(&self) -> bool {
        self.nv.as_ref().is_some_and(|n| n.enc.hdr.is_some())
    }
}
