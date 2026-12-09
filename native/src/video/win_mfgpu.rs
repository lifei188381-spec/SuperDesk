//! Media Foundation 的显卡直送（Intel 核显 / AMD 等走系统编码器的显卡都按这一套，不用厂商专用接口）：
//! 共享采集线程把桌面画面留在显卡上（见 win_mf.rs 的 Hub，指针也在显卡上画好），这里用视频处理器
//! 在同一个 D3D 设备上把 BGRA 缩放并转成 NV12，包成 DXGI 样本直接喂给硬件编码器（编码器经
//! MFT_MESSAGE_SET_D3D_MANAGER 拿到同一个设备）。整条路上画面不进内存：省掉每帧的读回和 CPU 转 NV12。
//!
//! 和 N 卡直编（win_nv.rs）不同，这条路只是加速：任何一步不行（编码器不认 D3D11、不在采集那块显卡上、
//! 视频处理器建不起来、喂纹理报错……）都退回读回流水线（WinPipeline 里的 to_readback），原因写进日志和监测卡片。
//! 采集暂时给不出显卡画面时（HDR 换算后的画面、兼容截屏）把内存画面传上显卡，照样在显卡上转 NV12。
use super::*;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_VIDEO_ENCODER, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601, DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_RATIONAL,
    DXGI_SAMPLE_DESC,
};

/// 编码器的输入纹理先建几张、最多几张。异步编码器开头会连要好几帧，手里可能同时压着好几张没读的样本，
/// 所以挑纹理时看引用计数：样本还在编码器手里的那张不覆盖，都被占着就再建一张（见 pick_slot）
const RING: usize = 4;
const RING_MAX: usize = 12;

/// COM 对象当前的引用计数（AddRef 再 Release，Release 的返回值就是现在的计数）
fn refcount(t: &ID3D11Texture2D) -> u32 {
    unsafe {
        let raw = t.as_raw();
        let vt = *(raw as *const *const windows::core::IUnknown_Vtbl);
        ((*vt).AddRef)(raw);
        ((*vt).Release)(raw)
    }
}

/// 这条路“硬性”失败（编码器不认显卡纹理、喂纹理报错）之后多久内不再试：之后的会话直接走读回，过一阵自动再试
const OFF_RETRY: Duration = Duration::from_secs(600);
static OFF: Mutex<Option<(Instant, String)>> = Mutex::new(None);

/// 这台机器现在不走显卡直送的原因（None = 可以试）
pub(super) fn off_reason() -> Option<String> {
    if std::env::var("SUPERDESK_MF_GPU").is_ok_and(|v| v == "0") {
        return Some("已用环境变量 SUPERDESK_MF_GPU=0 关闭".into());
    }
    OFF.lock().unwrap().as_ref().filter(|(t, _)| t.elapsed() < OFF_RETRY).map(|(_, why)| format!("{why}（{} 分钟内不再试）", OFF_RETRY.as_secs() / 60))
}

/// 记下“这条路在这台机器上不行”：之后一段时间的会话直接走读回
pub(super) fn mark_off(why: &str) {
    *OFF.lock().unwrap() = Some((Instant::now(), why.to_string()));
}

pub(super) enum Got {
    /// 这一帧画好的 NV12 纹理（编码器的输入）
    Frame(ID3D11Texture2D),
    Timeout,
    /// 采集换了显卡设备：编码器拿的还是旧设备，要整套重建
    NewDevice,
    Failed(String),
}

pub(super) struct D3dSub {
    pub hub: Arc<Hub>,
    dev_gen: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    /// 交给编码器的 D3D 管理器（里面就是采集的设备），以及这块显卡的 LUID（挑编码器时比对）
    pub mgr: IMFDXGIDeviceManager,
    pub luid: u64,
    pub vendor: u32,
    /// 显卡名称（监测卡片和日志里显示）
    pub adapter: String,
    /// 视频处理器（按来源尺寸建）和它对每张输入纹理的输出视图；来源纹理的输入视图缓存
    vp: Option<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor, (u32, u32), Vec<ID3D11VideoProcessorOutputView>)>,
    views: Vec<(usize, ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    ring: Vec<ID3D11Texture2D>,
    /// 每张纹理“没被编码器占着”时的引用计数（池子和输出视图各持一个，建好输出视图后量出来）
    ring_base: Vec<u32>,
    slot: usize,
    out: (u32, u32),
    /// 内存画面先传到这张来源尺寸的 BGRA 纹理上
    upload: Option<(ID3D11Texture2D, u32, u32)>,
    last_seq: u64,
    min_interval: Duration,
    last_out: Instant,
    /// 累计耗时（微秒）：限速等待、等新画面、转 NV12（提交到显卡的时间）；以及帧数
    pub timing: [u64; 3],
    pub timed_frames: u32,
    /// 最近一帧是怎么变成 NV12 的
    pub how: &'static str,
}

fn adapter_info(device: &ID3D11Device) -> Result<(u64, u32, String)> {
    unsafe {
        let desc = device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?;
        let luid = ((desc.AdapterLuid.HighPart as u32 as u64) << 32) | desc.AdapterLuid.LowPart as u64;
        let name = String::from_utf16_lossy(&desc.Description[..desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len())]);
        Ok((luid, desc.VendorId, format!("{name}，厂商 {:04x}，LUID {luid:x}", desc.VendorId)))
    }
}

fn make_tex(device: &ID3D11Device, w: u32, h: u32, format: DXGI_FORMAT, bind: u32) -> Result<ID3D11Texture2D> {
    let d = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { device.CreateTexture2D(&d, None, Some(&mut t))? };
    t.ok_or_else(|| anyhow!("建纹理失败"))
}

impl D3dSub {
    pub fn new(out_w: u32, out_h: u32, fps: u32) -> Result<Self> {
        if out_w % 2 != 0 || out_h % 2 != 0 {
            bail!("NV12 要偶数尺寸（{out_w}x{out_h}）");
        }
        let hub = hub_open(fps, crate::displays::capture_target().id)?;
        // 登记成要显卡画面的订阅，并让采集线程马上补一帧
        hub.gpu_subs.fetch_add(1, Ordering::Relaxed);
        hub.regen.store(true, Ordering::Relaxed);
        let r = Self::build(&hub, out_w, out_h);
        match r {
            Ok((dev_gen, device, context, vdev, vctx, mgr, luid, vendor, adapter, ring)) => Ok(Self {
                hub,
                dev_gen,
                device,
                context,
                vdev,
                vctx,
                mgr,
                luid,
                vendor,
                adapter,
                vp: None,
                views: Vec::new(),
                ring,
                ring_base: Vec::new(),
                slot: 0,
                out: (out_w, out_h),
                upload: None,
                last_seq: 0,
                min_interval: Duration::from_secs_f64(1.0 / fps.max(1) as f64),
                last_out: Instant::now() - Duration::from_secs(1),
                timing: [0; 3],
                timed_frames: 0,
                how: "显卡转 NV12",
            }),
            Err(e) => {
                hub.gpu_subs.fetch_sub(1, Ordering::Relaxed);
                Err(e)
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn build(
        hub: &Hub,
        out_w: u32,
        out_h: u32,
    ) -> Result<(u64, ID3D11Device, ID3D11DeviceContext, ID3D11VideoDevice, ID3D11VideoContext, IMFDXGIDeviceManager, u64, u32, String, Vec<ID3D11Texture2D>)> {
        // 采集线程每轮开头登记设备：刚建好的采集要等它转一圈。一直没有就是采集给不出显卡画面（兼容截屏），这条路不走
        let t0 = Instant::now();
        let (dev_gen, device, context) = loop {
            if let Some(d) = hub.dev.lock().unwrap().clone() {
                break d;
            }
            if t0.elapsed() > Duration::from_millis(600) {
                bail!("采集给不出显卡设备（{}）", hub.hdr.lock().unwrap());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let vdev: ID3D11VideoDevice = device.cast().map_err(|e| anyhow!("采集的 D3D 设备没有视频功能（{e}）"))?;
        let vctx: ID3D11VideoContext = context.cast().map_err(|e| anyhow!("采集的 D3D 设备没有视频上下文（{e}）"))?;
        let (luid, vendor, adapter) = adapter_info(&device)?;
        let mgr = unsafe {
            let (token, mgr) = mfdyn::MFCreateDXGIDeviceManager().context("建 DXGI 设备管理器（要 Windows 8 以上）")?;
            mgr.ResetDevice(&device, token).context("把采集的 D3D 设备放进设备管理器")?;
            mgr
        };
        // 编码器输入：NV12，视频处理器要往上写（渲染目标）；能标成“给编码器用”更好，个别驱动不认就不标
        let rt = D3D11_BIND_RENDER_TARGET.0 as u32;
        let bind = if make_tex(&device, out_w, out_h, DXGI_FORMAT_NV12, rt | D3D11_BIND_VIDEO_ENCODER.0 as u32).is_ok() {
            rt | D3D11_BIND_VIDEO_ENCODER.0 as u32
        } else {
            rt
        };
        let ring = (0..RING).map(|_| make_tex(&device, out_w, out_h, DXGI_FORMAT_NV12, bind)).collect::<Result<Vec<_>>>().context("建 NV12 纹理")?;
        Ok((dev_gen, device, context, vdev, vctx, mgr, luid, vendor, adapter, ring))
    }

    pub fn next(&mut self, timeout: Duration) -> Got {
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
                // 比自己的设备还旧的帧（新设备上还没出过帧，Hub 里留的是旧设备的）：当作没新画面，别反复重建
                if gen < self.dev_gen {
                    return Got::Timeout;
                }
                if gen != self.dev_gen {
                    return Got::NewDevice;
                }
                self.how = if (w, h) == self.out { "显卡转 NV12" } else { "显卡缩放转 NV12" };
                self.convert(&tex, w, h)
            }
            // HDR 换算后的画面、兼容截屏：只有内存画面，传上显卡再转
            (None, Some(bgra)) => {
                self.how = "内存上传转 NV12";
                self.upload(&bgra, w, h)
            }
            (None, None) => return Got::Timeout,
        };
        let out = match r {
            Ok(t) => t,
            Err(e) => return Got::Failed(format!("显卡上转 NV12 失败（{w}x{h} → {}x{}，{}）：{e:#}", self.out.0, self.out.1, self.how)),
        };
        self.last_out = paced(self.last_out, self.min_interval, t2);
        for (slot, d) in self.timing.iter_mut().zip([t1 - t0, t2 - t1, t2.elapsed()]) {
            *slot += d.as_micros() as u64;
        }
        self.timed_frames += 1;
        Got::Frame(out)
    }

    fn upload(&mut self, bgra: &[u8], w: u32, h: u32) -> Result<ID3D11Texture2D> {
        if bgra.len() < (w * h * 4) as usize {
            bail!("内存画面尺寸不对");
        }
        if self.upload.as_ref().is_none_or(|u| (u.1, u.2) != (w, h)) {
            let bind = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
            self.upload = Some((make_tex(&self.device, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, bind)?, w, h));
        }
        let src = self.upload.as_ref().unwrap().0.clone();
        unsafe { self.context.UpdateSubresource(&src, 0, None, bgra.as_ptr() as *const _, w * 4, 0) };
        self.convert(&src, w, h)
    }

    /// 视频处理器：BGRA（全范围 RGB）→ NV12（BT.601 有限范围，和读回流水线的 CPU 转换一致），需要时顺带缩放。
    /// 挑一张编码器手里没有的 NV12 纹理（引用计数回到基准值）。都被占着就再建一张（最多 RING_MAX 张），
    /// 到上限了只能覆盖轮到的那张并记一次（画面可能跳一帧，不会出错）
    fn pick_slot(&mut self) -> Result<usize> {
        let n = self.ring.len();
        let free = (0..n).map(|i| (self.slot + i) % n).find(|&k| self.ring_base.get(k).is_some_and(|&b| refcount(&self.ring[k]) <= b));
        let slot = match free {
            Some(k) => k,
            None if n < RING_MAX => unsafe {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                self.ring[0].GetDesc(&mut d);
                let t = make_tex(&self.device, self.out.0, self.out.1, DXGI_FORMAT_NV12, d.BindFlags as u32).context("加建 NV12 纹理")?;
                let (e, _, _, ovs) = self.vp.as_mut().ok_or_else(|| anyhow!("视频处理器还没建"))?;
                let od = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
                };
                let mut ov = None;
                self.vdev.CreateVideoProcessorOutputView(&t, &*e, &od, Some(&mut ov)).context("建 NV12 输出视图")?;
                ovs.push(ov.ok_or_else(|| anyhow!("建 NV12 输出视图失败"))?);
                self.ring_base.push(refcount(&t));
                self.ring.push(t);
                log::debug!("显卡直送：编码器手里压着 {n} 张纹理，加建到 {} 张", n + 1);
                n
            },
            None => {
                static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !WARNED.swap(true, Ordering::Relaxed) {
                    log::warn!("显卡直送：编码器手里压着全部 {n} 张纹理，只能覆盖其中一张（画面可能跳一帧）");
                }
                self.slot % n
            }
        };
        self.slot = (slot + 1) % self.ring.len();
        Ok(slot)
    }

    /// 写到轮换的下一张 NV12 纹理上并返回它
    fn convert(&mut self, src: &ID3D11Texture2D, sw: u32, sh: u32) -> Result<ID3D11Texture2D> {
        let (vdev, vctx) = (self.vdev.clone(), self.vctx.clone());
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
                match vctx.cast::<ID3D11VideoContext1>() {
                    Ok(v1) => {
                        v1.VideoProcessorSetStreamColorSpace1(&p, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                        v1.VideoProcessorSetOutputColorSpace1(&p, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601);
                    }
                    Err(_) => {
                        // 老接口的位域：RGB_Range 0 = 全范围；YCbCr_Matrix 0 = BT.601；Nominal_Range（第 4、5 位）1 = 16~235
                        vctx.VideoProcessorSetStreamColorSpace(&p, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
                        vctx.VideoProcessorSetOutputColorSpace(&p, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 4 });
                    }
                }
                vctx.VideoProcessorSetStreamFrameFormat(&p, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
                vctx.VideoProcessorSetStreamAutoProcessingMode(&p, 0, false);
                let target = RECT { left: 0, top: 0, right: self.out.0 as i32, bottom: self.out.1 as i32 };
                vctx.VideoProcessorSetOutputTargetRect(&p, true, Some(&target));
                let od = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
                };
                let mut ovs = Vec::with_capacity(self.ring.len());
                for t in &self.ring {
                    let mut ov = None;
                    vdev.CreateVideoProcessorOutputView(t, &e, &od, Some(&mut ov)).context("建 NV12 输出视图")?;
                    ovs.push(ov.ok_or_else(|| anyhow!("建 NV12 输出视图失败"))?);
                }
                self.ring_base = self.ring.iter().map(refcount).collect();
                self.vp = Some((e, p, (sw, sh), ovs));
            }
            let (e, p, _, _) = self.vp.clone().unwrap();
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
            let slot = self.pick_slot()?;
            let ovs = &self.vp.as_ref().unwrap().3;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: ManuallyDrop::new(Some(iv)), ..Default::default() };
            let r = vctx.VideoProcessorBlt(&p, &ovs[slot].clone(), 0, std::slice::from_ref(&stream));
            drop(ManuallyDrop::take(&mut stream.pInputSurface));
            r.context("视频处理器转 NV12")?;
            Ok(self.ring[slot].clone())
        }
    }
}

impl Drop for D3dSub {
    fn drop(&mut self) {
        self.hub.gpu_subs.fetch_sub(1, Ordering::Relaxed);
    }
}
