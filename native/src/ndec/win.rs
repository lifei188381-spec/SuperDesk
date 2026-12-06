//! 原生解码的 Windows 部分：Media Foundation 的 HEVC 解码器 + D3D11 视频处理器 + DirectComposition 显示（见 mod.rs）
use super::hevc;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;
use std::mem::ManuallyDrop;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::{IDCompositionDevice, IDCompositionTarget, IDCompositionVisual};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

pub enum Msg {
    Au { key: bool, data: Vec<u8> },
    Rect { x: f64, y: f64, w: f64, h: f64 },
    Vis(bool),
    Close,
}

// ---------------- 用到时才加载的系统函数 ----------------
//
// mfplat.dll 在 N 版、精简版、没装“桌面体验”的服务器系统上没有，dcomp.dll 也不是哪儿都有：
// 直接引用会让整个程序启动不了，所以和 video/win_mf.rs 一样，第一次用到时才去加载。
#[allow(non_snake_case)]
mod dynlib {
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use windows::core::{s, w, Interface, GUID, HRESULT, PCSTR, PCWSTR};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    fn sym(lib: &OnceLock<usize>, dll: PCWSTR, name: PCSTR) -> windows::core::Result<unsafe extern "system" fn() -> isize> {
        let h = *lib.get_or_init(|| unsafe { LoadLibraryW(dll).map(|m| m.0 as usize).unwrap_or(0) });
        // “找不到指定的模块”
        let missing = || windows::core::Error::from_hresult(HRESULT(0x8007007Eu32 as i32));
        if h == 0 {
            return Err(missing());
        }
        unsafe { GetProcAddress(windows::Win32::Foundation::HMODULE(h as *mut c_void), name) }.ok_or_else(missing)
    }
    static MF: OnceLock<usize> = OnceLock::new();
    static DCOMP: OnceLock<usize> = OnceLock::new();
    fn mf(name: PCSTR) -> windows::core::Result<unsafe extern "system" fn() -> isize> {
        sym(&MF, w!("mfplat.dll"), name)
    }

    pub unsafe fn MFStartup(version: u32, flags: u32) -> windows::core::Result<()> {
        let f: unsafe extern "system" fn(u32, u32) -> HRESULT = std::mem::transmute(mf(s!("MFStartup"))?);
        f(version, flags).ok()
    }
    pub unsafe fn MFShutdown() {
        if let Ok(f) = mf(s!("MFShutdown")) {
            let f: unsafe extern "system" fn() -> HRESULT = std::mem::transmute(f);
            let _ = f();
        }
    }
    pub unsafe fn MFCreateMediaType() -> windows::core::Result<IMFMediaType> {
        let f: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT = std::mem::transmute(mf(s!("MFCreateMediaType"))?);
        let mut p = std::ptr::null_mut();
        f(&mut p).ok()?;
        Ok(IMFMediaType::from_raw(p))
    }
    pub unsafe fn MFCreateSample() -> windows::core::Result<IMFSample> {
        let f: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT = std::mem::transmute(mf(s!("MFCreateSample"))?);
        let mut p = std::ptr::null_mut();
        f(&mut p).ok()?;
        Ok(IMFSample::from_raw(p))
    }
    pub unsafe fn MFCreateMemoryBuffer(len: u32) -> windows::core::Result<IMFMediaBuffer> {
        let f: unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT = std::mem::transmute(mf(s!("MFCreateMemoryBuffer"))?);
        let mut p = std::ptr::null_mut();
        f(len, &mut p).ok()?;
        Ok(IMFMediaBuffer::from_raw(p))
    }
    pub unsafe fn MFCreateDXGIDeviceManager() -> windows::core::Result<(u32, IMFDXGIDeviceManager)> {
        let f: unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HRESULT = std::mem::transmute(mf(s!("MFCreateDXGIDeviceManager"))?);
        let mut token = 0u32;
        let mut p = std::ptr::null_mut();
        f(&mut token, &mut p).ok()?;
        Ok((token, IMFDXGIDeviceManager::from_raw(p)))
    }
    pub unsafe fn MFTEnumEx(category: GUID, flags: MFT_ENUM_FLAG, input: *const MFT_REGISTER_TYPE_INFO) -> windows::core::Result<Vec<IMFActivate>> {
        type F = unsafe extern "system" fn(GUID, u32, *const MFT_REGISTER_TYPE_INFO, *const MFT_REGISTER_TYPE_INFO, *mut *mut Option<IMFActivate>, *mut u32) -> HRESULT;
        let f: F = std::mem::transmute(mf(s!("MFTEnumEx"))?);
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        f(category, flags.0 as u32, input, std::ptr::null(), &mut list, &mut count).ok()?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let v = std::slice::from_raw_parts_mut(list, count as usize).iter_mut().filter_map(|a| a.take()).collect();
        windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
        Ok(v)
    }
    pub unsafe fn DCompositionCreateDevice<T: Interface>(dxgi: &windows::Win32::Graphics::Dxgi::IDXGIDevice) -> windows::core::Result<T> {
        let f: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(sym(&DCOMP, w!("dcomp.dll"), s!("DCompositionCreateDevice"))?);
        let mut p = std::ptr::null_mut();
        f(dxgi.as_raw(), &T::IID, &mut p).ok()?;
        Ok(T::from_raw(p))
    }
}
use dynlib::{DCompositionCreateDevice, MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFShutdown, MFStartup, MFTEnumEx};

/// 解码器能找到哪些（同步的 MFT；异步的硬件解码器要另一套事件驱动的调用方式，暂不用）
const ENUM_FLAGS: MFT_ENUM_FLAG = MFT_ENUM_FLAG(MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_LOCALMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);

fn hevc_input() -> MFT_REGISTER_TYPE_INFO {
    MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_HEVC }
}

fn friendly_name(act: &IMFActivate) -> String {
    unsafe {
        let mut p = windows::core::PWSTR::null();
        let mut n = 0u32;
        if act.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut n).is_ok() {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        } else {
            "未知解码器".into()
        }
    }
}

/// 本机有没有能用的 HEVC 解码器（第一次调用时查一次，在单独的线程里做，免得碰调用方线程的 COM 状态）
pub fn available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        std::thread::spawn(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                log::info!("原生解码不可用：Media Foundation 加载不了（{e}）");
                return false;
            }
            let input = hevc_input();
            let names: Vec<String> = MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, ENUM_FLAGS, &input).unwrap_or_default().iter().map(friendly_name).collect();
            MFShutdown();
            if names.is_empty() {
                log::info!("原生解码不可用：系统里没有 HEVC 解码器（没装“HEVC 视频扩展”）");
                false
            } else {
                log::info!("原生解码：HEVC 解码器 {}", names.join("、"));
                true
            }
        })
        .join()
        .unwrap_or(false)
    })
}

// ---------------- 解码 ----------------

/// 解出来的一帧：D3D11 纹理（可能是纹理数组里的一片）和显示区域
struct Frame {
    tex: ID3D11Texture2D,
    sub: u32,
    w: u32,
    h: u32,
    crop: RECT,
    /// 解码器给的样本：拿着它，纹理就不会被解码器拿去复用（窗口大小变了要重画这一帧）
    _sample: Option<IMFSample>,
}

struct Decoder {
    mft: IMFTransform,
    act: IMFActivate,
    name: String,
    /// 输出是显卡里的纹理（D3D11 模式）；否则是内存里的 NV12，要自己传到显卡
    d3d: bool,
    provides: bool,
    out_size: u32,
    w: u32,
    h: u32,
    crop: RECT,
    ts: i64,
    upload: Option<ID3D11Texture2D>,
    /// 建解码器时关键帧 SPS 里的尺寸（分辨率变了要重建；不能拿输出格式的尺寸比，它是对齐过的，比如 1080 报成 1088）
    sps: Option<hevc::Size>,
}

impl Decoder {
    fn new(device: &ID3D11Device, mgr: &IMFDXGIDeviceManager, size: Option<hevc::Size>) -> Result<Self> {
        let input = hevc_input();
        let acts = unsafe { MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, ENUM_FLAGS, &input) }.context("查找 HEVC 解码器")?;
        let mut errors = Vec::new();
        for act in acts {
            let name = friendly_name(&act);
            match unsafe { act.ActivateObject::<IMFTransform>() }.map_err(anyhow::Error::from).and_then(|mft| Self::configure(mft, act.clone(), name.clone(), device, mgr, size)) {
                Ok(d) => {
                    log::info!("原生解码：用 {}（{}）", d.name, if d.d3d { "显卡输出" } else { "内存输出" });
                    return Ok(d);
                }
                Err(e) => {
                    let _ = unsafe { act.ShutdownObject() };
                    errors.push(format!("{name}: {e:#}"));
                }
            }
        }
        bail!("没有能用的 HEVC 解码器：{}", errors.join("；"))
    }

    fn configure(mft: IMFTransform, act: IMFActivate, name: String, device: &ID3D11Device, mgr: &IMFDXGIDeviceManager, size: Option<hevc::Size>) -> Result<Self> {
        unsafe {
            let attrs = mft.GetAttributes().ok();
            if let Some(a) = &attrs {
                if a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    bail!("异步解码器，暂不支持");
                }
                // 低延迟：解出一帧就交出来，不攒帧（我们的码流没有 B 帧）
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let aware = attrs.as_ref().map(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0).unwrap_or(false);
            let d3d = aware && mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize).is_ok();
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_HEVC)?;
            if let Some(s) = size {
                t.SetUINT64(&MF_MT_FRAME_SIZE, ((s.coded_w as u64) << 32) | s.coded_h as u64)?;
            }
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &t, 0).context("设置输入格式")?;
            let mut d = Decoder {
                mft,
                act,
                name,
                d3d,
                provides: false,
                out_size: 0,
                w: 0,
                h: 0,
                crop: RECT::default(),
                ts: 0,
                upload: None,
                sps: size,
            };
            if let Some(s) = size {
                d.w = s.coded_w;
                d.h = s.coded_h;
                d.crop = RECT { left: s.left as i32, top: s.top as i32, right: s.right as i32, bottom: s.bottom as i32 };
            }
            // 有的解码器在看到第一帧之前给不出输出格式，那就等它报“格式变了”时再设
            match d.set_output() {
                Ok(()) => {}
                Err(e) if size.is_some() => log::debug!("原生解码：先不设输出格式（{e:#}）"),
                Err(_) => {}
            }
            let _ = d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            let _ = device;
            Ok(d)
        }
    }

    /// 选 NV12 输出，记下尺寸和显示区域
    fn set_output(&mut self) -> Result<()> {
        unsafe {
            let mut i = 0;
            let t = loop {
                let t = self.mft.GetOutputAvailableType(0, i).context("读输出格式")?;
                if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                    break t;
                }
                i += 1;
                if i > 32 {
                    bail!("解码器不能输出 NV12");
                }
            };
            self.mft.SetOutputType(0, &t, 0).context("设置输出格式")?;
            if let Ok(v) = t.GetUINT64(&MF_MT_FRAME_SIZE) {
                let (w, h) = ((v >> 32) as u32, v as u32);
                if (w, h) != (self.w, self.h) || self.crop.right == 0 {
                    self.crop = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
                }
                self.w = w;
                self.h = h;
            }
            // 显示区域（比如编码高 1088、实际显示 1080）
            let mut area = MFVideoArea::default();
            let buf = std::slice::from_raw_parts_mut(&mut area as *mut MFVideoArea as *mut u8, std::mem::size_of::<MFVideoArea>());
            if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, buf, None).is_ok() && area.Area.cx > 0 && area.Area.cy > 0 {
                let (x, y) = (area.OffsetX.value as i32, area.OffsetY.value as i32);
                self.crop = RECT { left: x, top: y, right: x + area.Area.cx, bottom: y + area.Area.cy };
            }
            let info = self.mft.GetOutputStreamInfo(0)?;
            self.provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            self.out_size = info.cbSize.max(self.w * self.h * 3 / 2);
            self.upload = None;
            Ok(())
        }
    }

    fn input(&mut self, au: &[u8], key: bool) -> windows::core::Result<()> {
        unsafe {
            let buf = MFCreateMemoryBuffer(au.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(au.as_ptr(), p, au.len());
            buf.Unlock()?;
            buf.SetCurrentLength(au.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(self.ts)?;
            s.SetSampleDuration(166_667)?;
            if key {
                s.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            }
            self.ts += 166_667;
            self.mft.ProcessInput(0, &s, 0)
        }
    }

    /// 取一帧输出；没有返回 None
    fn output(&mut self, device: &ID3D11Device, ctx: &ID3D11DeviceContext) -> Result<Option<Frame>> {
        let mut changes = 0;
        loop {
            unsafe {
                let own = if self.provides {
                    None
                } else {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(self.out_size.max(1))?)?;
                    Some(s)
                };
                let mut bufs = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
                let mut status = 0u32;
                let r = self.mft.ProcessOutput(0, &mut bufs, &mut status);
                let sample = ManuallyDrop::into_inner(std::ptr::read(&bufs[0].pSample));
                drop(ManuallyDrop::into_inner(std::ptr::read(&bufs[0].pEvents)));
                match r {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE || e.code() == MF_E_TRANSFORM_TYPE_NOT_SET => {
                        changes += 1;
                        if changes > 3 {
                            bail!("解码器反复要求换输出格式");
                        }
                        self.set_output()?;
                        continue;
                    }
                    Err(e) => return Err(anyhow!(e).context("取解码输出")),
                }
                let Some(sample) = sample else { return Ok(None) };
                return self.frame(sample, device, ctx).map(Some);
            }
        }
    }

    fn frame(&mut self, sample: IMFSample, device: &ID3D11Device, ctx: &ID3D11DeviceContext) -> Result<Frame> {
        unsafe {
            let buf = sample.GetBufferByIndex(0)?;
            if let Ok(dx) = buf.cast::<IMFDXGIBuffer>() {
                let mut p = std::ptr::null_mut();
                dx.GetResource(&ID3D11Texture2D::IID, &mut p)?;
                let tex = ID3D11Texture2D::from_raw(p);
                let sub = dx.GetSubresourceIndex()?;
                return Ok(Frame { tex, sub, w: self.w, h: self.h, crop: self.crop, _sample: Some(sample) });
            }
            // 内存里的 NV12：传到自己的纹理里
            if self.upload.is_none() {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: self.w,
                    Height: self.h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t = None;
                device.CreateTexture2D(&desc, None, Some(&mut t))?;
                self.upload = t;
            }
            let tex = self.upload.clone().ok_or_else(|| anyhow!("建不了上传纹理"))?;
            if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
                let mut p = std::ptr::null_mut();
                let mut pitch = 0i32;
                b2.Lock2D(&mut p, &mut pitch)?;
                ctx.UpdateSubresource(&tex, 0, None, p as *const _, pitch as u32, 0);
                b2.Unlock2D()?;
            } else {
                let mut p = std::ptr::null_mut();
                buf.Lock(&mut p, None, None)?;
                ctx.UpdateSubresource(&tex, 0, None, p as *const _, self.w, 0);
                buf.Unlock()?;
            }
            Ok(Frame { tex, sub: 0, w: self.w, h: self.h, crop: self.crop, _sample: None })
        }
    }

    /// 喂一帧、取出能取的输出，返回最新的一帧
    fn decode(&mut self, au: &[u8], key: bool, device: &ID3D11Device, ctx: &ID3D11DeviceContext) -> Result<Option<Frame>> {
        let mut last = None;
        let mut tries = 0;
        loop {
            match self.input(au, key) {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING && tries < 3 => {
                    tries += 1;
                    while let Some(f) = self.output(device, ctx)? {
                        last = Some(f);
                    }
                }
                Err(e) => return Err(anyhow!(e).context("送入解码器")),
            }
        }
        while let Some(f) = self.output(device, ctx)? {
            last = Some(f);
        }
        Ok(last)
    }

    fn flush(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.act.ShutdownObject();
        }
    }
}

// ---------------- 显示 ----------------

struct Presenter {
    hwnd: HWND,
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    swap: IDXGISwapChain1,
    dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    sw: u32,
    sh: u32,
    /// 视频处理器和建它时的（输入宽高，输出宽高）
    vp: Option<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor, (u32, u32, u32, u32))>,
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32)
}

impl Presenter {
    fn new(hwnd: HWND, device: &ID3D11Device, ctx: &ID3D11DeviceContext) -> Result<Self> {
        unsafe {
            let (w, h) = client_size(hwnd);
            let (sw, sh) = (w.max(1), h.max(1));
            let dxgi: IDXGIDevice = device.cast()?;
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: sw,
                Height: sh,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };
            let swap = factory.CreateSwapChainForComposition(device, &desc, None).context("建交换链")?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi).context("建 DirectComposition")?;
            // topmost = false：画面排在窗口的子窗口（WebView2）下面。同一个窗口同时只能有一个，
            // 上一次连接的还没放掉时（重连）稍等一下再试
            let mut target = None;
            let mut err = None;
            for _ in 0..20 {
                match dcomp.CreateTargetForHwnd(hwnd, false) {
                    Ok(t) => {
                        target = Some(t);
                        break;
                    }
                    Err(e) => {
                        err = Some(e);
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
            let target = target.ok_or_else(|| anyhow!("挂不到窗口上：{}", err.map(|e| e.to_string()).unwrap_or_default()))?;
            let visual = dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            dcomp.Commit()?;
            Ok(Presenter {
                hwnd,
                device: device.clone(),
                ctx: ctx.clone(),
                vdev: device.cast()?,
                vctx: ctx.cast()?,
                swap,
                dcomp,
                _target: target,
                _visual: visual,
                sw,
                sh,
                vp: None,
            })
        }
    }

    fn processor(&mut self, iw: u32, ih: u32) -> Result<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor)> {
        let key = (iw, ih, self.sw, self.sh);
        if let Some((e, p, k)) = &self.vp {
            if *k == key {
                return Ok((e.clone(), p.clone()));
            }
        }
        unsafe {
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
                InputWidth: iw,
                InputHeight: ih,
                OutputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
                OutputWidth: self.sw,
                OutputHeight: self.sh,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let e = self.vdev.CreateVideoProcessorEnumerator(&desc).context("建视频处理器")?;
            let p = self.vdev.CreateVideoProcessor(&e, 0).context("建视频处理器")?;
            // 输入：BT.709、16-235（编码器出来的就是这样）；输出：全范围 RGB
            let input_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            let output_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            self.vctx.VideoProcessorSetStreamColorSpace(&p, 0, &input_cs);
            self.vctx.VideoProcessorSetOutputColorSpace(&p, &output_cs);
            self.vctx.VideoProcessorSetStreamFrameFormat(&p, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            self.vctx.VideoProcessorSetStreamAutoProcessingMode(&p, 0, false);
            let black = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
            self.vctx.VideoProcessorSetOutputBackgroundColor(&p, false, &black);
            self.vp = Some((e.clone(), p.clone(), key));
            Ok((e, p))
        }
    }

    /// 画一帧（None：只画黑底）。rect：页面里画面元素的位置（窗口客户区的物理像素），没有就占满窗口
    fn draw(&mut self, frame: Option<&Frame>, rect: Option<(f64, f64, f64, f64)>) -> Result<()> {
        unsafe {
            let (w, h) = client_size(self.hwnd);
            if w == 0 || h == 0 {
                return Ok(()); // 最小化了
            }
            if (w, h) != (self.sw, self.sh) {
                self.vp = None;
                self.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0)).context("改交换链大小")?;
                self.sw = w;
                self.sh = h;
            }
            let bb: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let Some(f) = frame else {
                let mut rtv = None;
                self.device.CreateRenderTargetView(&bb, None, Some(&mut rtv))?;
                if let Some(rtv) = rtv {
                    self.ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
                }
                return self.present();
            };
            let (e, p) = self.processor(f.w, f.h)?;
            let mut ov = None;
            let od = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            self.vdev.CreateVideoProcessorOutputView(&bb, &e, &od, Some(&mut ov)).context("建输出视图")?;
            let mut iv = None;
            let id = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: f.sub } },
            };
            self.vdev.CreateVideoProcessorInputView(&f.tex, &e, &id, Some(&mut iv)).context("建输入视图")?;
            let target = RECT { left: 0, top: 0, right: self.sw as i32, bottom: self.sh as i32 };
            self.vctx.VideoProcessorSetOutputTargetRect(&p, true, Some(&target));
            let place = place(f.crop, rect.unwrap_or((0.0, 0.0, self.sw as f64, self.sh as f64)), self.sw, self.sh);
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: place.is_some().into(), pInputSurface: ManuallyDrop::new(iv), ..Default::default() };
            if let Some((src, dst)) = place {
                self.vctx.VideoProcessorSetStreamSourceRect(&p, 0, true, Some(&src));
                self.vctx.VideoProcessorSetStreamDestRect(&p, 0, true, Some(&dst));
            }
            let r = self.vctx.VideoProcessorBlt(&p, ov.as_ref(), 0, std::slice::from_ref(&stream));
            drop(ManuallyDrop::take(&mut stream.pInputSurface));
            r.context("视频处理器画面转换")?;
            self.present()
        }
    }

    fn present(&self) -> Result<()> {
        // 0：不等垂直同步，来一帧交一帧（合成器只显示最新的那帧，不积压延迟）
        unsafe { self.swap.Present(0, DXGI_PRESENT(0)).ok().context("显示")? };
        let _ = &self.dcomp;
        Ok(())
    }
}

/// 把画面（显示区域 crop）等比放进页面给的矩形里，再裁到交换链范围内。返回（源矩形，目标矩形）；完全看不见返回 None
fn place(crop: RECT, r: (f64, f64, f64, f64), sw: u32, sh: u32) -> Option<(RECT, RECT)> {
    let (cw, ch) = ((crop.right - crop.left) as f64, (crop.bottom - crop.top) as f64);
    let (rx, ry, rw, rh) = r;
    if cw <= 0.0 || ch <= 0.0 || rw < 1.0 || rh < 1.0 {
        return None;
    }
    let s = (rw / cw).min(rh / ch);
    let (dw, dh) = (cw * s, ch * s);
    let (dx, dy) = (rx + (rw - dw) / 2.0, ry + (rh - dh) / 2.0);
    let (x0, y0) = (dx.max(0.0), dy.max(0.0));
    let (x1, y1) = ((dx + dw).min(sw as f64), (dy + dh).min(sh as f64));
    if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
        return None;
    }
    let src = RECT {
        left: crop.left + ((x0 - dx) / s).round() as i32,
        top: crop.top + ((y0 - dy) / s).round() as i32,
        right: crop.left + ((x1 - dx) / s).round() as i32,
        bottom: crop.top + ((y1 - dy) / s).round() as i32,
    };
    let dst = RECT { left: x0.round() as i32, top: y0.round() as i32, right: x1.round() as i32, bottom: y1.round() as i32 };
    (src.right > src.left && src.bottom > src.top).then_some((src, dst))
}

// ---------------- 解码线程 ----------------

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut ctx = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
        .context("建 D3D11 设备")?;
    }
    let (device, ctx) = (device.ok_or_else(|| anyhow!("没有 D3D11 设备"))?, ctx.ok_or_else(|| anyhow!("没有 D3D11 设备"))?);
    // 解码器在它自己的线程里也会用这个设备
    if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
    }
    Ok((device, ctx))
}

pub fn run(hwnd: isize, rx: Receiver<Msg>, tx: tokio::sync::mpsc::UnboundedSender<String>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) } {
        let _ = tx.send(json!({ "t": "fail", "why": format!("Media Foundation 加载不了：{e}") }).to_string());
        return;
    }
    if let Err(e) = session(HWND(hwnd as *mut _), &rx, &tx) {
        log::warn!("原生解码出错：{e:#}");
        let _ = tx.send(json!({ "t": "fail", "why": format!("{e:#}") }).to_string());
    }
    unsafe { MFShutdown() };
}

fn session(hwnd: HWND, rx: &Receiver<Msg>, tx: &tokio::sync::mpsc::UnboundedSender<String>) -> Result<()> {
    let send = |v: serde_json::Value| {
        let _ = tx.send(v.to_string());
    };
    let (device, ctx) = create_device()?;
    let (token, mgr) = unsafe { MFCreateDXGIDeviceManager() }.context("建设备管理器")?;
    unsafe { mgr.ResetDevice(&device, token) }.context("设备管理器")?;
    let mut dec: Option<Decoder> = None;
    let mut pres: Option<Presenter> = None;
    let mut last: Option<Frame> = None;
    let mut rect = None;
    let mut vis = true;
    let mut need_key = true;
    let mut shown_size = (0u32, 0u32);
    let (mut decoded, mut errors, mut dropped) = (0u64, 0u64, 0u64);
    let mut err_at: Vec<Instant> = Vec::new();
    let mut stat_at = Instant::now();
    let mut dec_ms = 0f64;
    send(json!({ "t": "hello" }));
    loop {
        let first = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        // 一次把排着的都取出来：帧要逐个解（增量帧不能跳），但只显示最后一帧
        let mut batch: Vec<Msg> = first.into_iter().collect();
        while let Ok(m) = rx.try_recv() {
            batch.push(m);
        }
        let mut fresh = false;
        let mut redraw = false;
        for m in batch {
            match m {
                Msg::Au { key, data } => {
                    if need_key && !key {
                        dropped += 1;
                        continue;
                    }
                    if key {
                        let size = hevc::sps_size(&data);
                        // 第一次、或者分辨率变了：重建解码器
                        let rebuild = match (&dec, size) {
                            (None, _) => true,
                            (Some(d), Some(s)) => d.sps.is_some_and(|o| o != s),
                            _ => false,
                        };
                        if rebuild {
                            last = None;
                            drop(dec.take()); // 先放掉旧的解码器
                            let d = Decoder::new(&device, &mgr, size)?;
                            send(json!({ "t": "ready", "dec": d.name, "hw": d.d3d }));
                            dec = Some(d);
                        }
                        need_key = false;
                    }
                    let Some(d) = dec.as_mut() else { continue };
                    let t0 = Instant::now();
                    match d.decode(&data, key, &device, &ctx) {
                        Ok(Some(f)) => {
                            decoded += 1;
                            last = Some(f);
                            fresh = true;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            errors += 1;
                            log::warn!("原生解码：这一帧解不了：{e:#}");
                            d.flush();
                            need_key = true;
                            send(json!({ "t": "kf" }));
                            let now = Instant::now();
                            err_at.push(now);
                            err_at.retain(|t| now.duration_since(*t) < Duration::from_secs(10));
                            if err_at.len() >= 3 {
                                bail!("10 秒内解码出错 3 次：{e:#}");
                            }
                        }
                    }
                    dec_ms = dec_ms * 0.9 + t0.elapsed().as_secs_f64() * 1000.0 * 0.1;
                }
                Msg::Rect { x, y, w, h } => {
                    rect = (w >= 1.0 && h >= 1.0).then_some((x, y, w, h));
                    redraw = true;
                }
                Msg::Vis(v) => {
                    vis = v;
                    redraw = true;
                }
                Msg::Close => return Ok(()),
            }
        }
        if let Some(f) = &last {
            let size = ((f.crop.right - f.crop.left) as u32, (f.crop.bottom - f.crop.top) as u32);
            if size != shown_size {
                shown_size = size;
                send(json!({ "t": "size", "w": size.0, "h": size.1 }));
            }
        }
        if (fresh || redraw) && last.is_some() {
            if pres.is_none() {
                pres = Some(Presenter::new(hwnd, &device, &ctx)?);
            }
            if let Some(p) = pres.as_mut() {
                p.draw(last.as_ref().filter(|_| vis && rect.is_some()), rect)?;
            }
        }
        if stat_at.elapsed() >= Duration::from_secs(1) {
            stat_at = Instant::now();
            send(json!({ "t": "stats", "decoded": decoded, "errors": errors, "dropped": dropped, "w": shown_size.0, "h": shown_size.1, "decMs": (dec_ms * 10.0).round() / 10.0 }));
        }
    }
}
