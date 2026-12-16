//! Windows 视频流水线：桌面采集 → NV12 → Media Foundation H.264 编码。
//! 采集优先用 DXGI 桌面复制（能采到 UAC、锁屏、登录界面，前提是以 SYSTEM 身份运行），
//! 不可用时（比如某些远程桌面会话）退回 Windows.Graphics.Capture。
//! 编码器优先用显卡硬件编码（异步 MFT，事件驱动），没有就用系统自带的软件编码器（同步 MFT）。
use super::{Codec, Encoded, Pipeline};
use crate::capture::bgra_to_nv12;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};
use windows::core::Interface;
#[cfg(not(feature = "win7"))]
use windows::core::factory;
#[cfg(not(feature = "win7"))]
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
#[cfg(not(feature = "win7"))]
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
#[cfg(not(feature = "win7"))]
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::HMODULE;
#[cfg(not(feature = "win7"))]
use windows::Win32::Foundation::POINT;
#[cfg(not(feature = "win7"))]
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput1, IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication,
    IDXGIResource,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, SRCCOPY,
};
#[cfg(not(feature = "win7"))]
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::UI::WindowsAndMessaging::{DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, ICONINFO};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::System::Variant::{VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};
#[cfg(not(feature = "win7"))]
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
#[cfg(not(feature = "win7"))]
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

// ---------------- Media Foundation 的入口函数：用到时才加载 ----------------
//
// 这几个函数在 mfplat.dll 里。直接引用的话，程序启动时系统就要求这个库必须存在；而没装“桌面体验”的
// Windows Server、N 版 Windows、精简版系统上没有它，结果是程序连启动都启动不了（弹“丢失 mfplat.dll”）。
// 所以改成第一次用到时才去加载：没有这个库时程序照常运行，只是视频编码不可用，并能给出看得懂的原因。
// 这里的同名函数会盖过上面整体引入的那几个。
mod mfdyn {
    use super::*;
    use std::ffi::c_void;
    use windows::core::{s, w, GUID, HRESULT};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    fn sym(name: windows::core::PCSTR) -> windows::core::Result<unsafe extern "system" fn() -> isize> {
        static LIB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let lib = *LIB.get_or_init(|| unsafe { LoadLibraryW(w!("mfplat.dll")).map(|m| m.0 as usize).unwrap_or(0) });
        // “找不到指定的模块”。注意不能用带文字说明的 Error::new：它会引用一个 Windows 8 才有的系统库，Windows 7 上程序就起不来了
        let missing = || windows::core::Error::from_hresult(HRESULT(0x8007007Eu32 as i32));
        if lib == 0 {
            return Err(missing());
        }
        unsafe { GetProcAddress(windows::Win32::Foundation::HMODULE(lib as *mut c_void), name) }.ok_or_else(missing)
    }

    #[allow(non_snake_case)]
    pub unsafe fn MFStartup(version: u32, flags: u32) -> windows::core::Result<()> {
        let f: unsafe extern "system" fn(u32, u32) -> HRESULT = std::mem::transmute(sym(s!("MFStartup"))?);
        f(version, flags).ok()
    }
    #[allow(non_snake_case)]
    pub unsafe fn MFShutdown() -> windows::core::Result<()> {
        let f: unsafe extern "system" fn() -> HRESULT = std::mem::transmute(sym(s!("MFShutdown"))?);
        f().ok()
    }
    #[allow(non_snake_case)]
    pub unsafe fn MFCreateMediaType() -> windows::core::Result<IMFMediaType> {
        let f: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT = std::mem::transmute(sym(s!("MFCreateMediaType"))?);
        let mut p = std::ptr::null_mut();
        f(&mut p).ok()?;
        Ok(IMFMediaType::from_raw(p))
    }
    #[allow(non_snake_case)]
    pub unsafe fn MFCreateSample() -> windows::core::Result<IMFSample> {
        let f: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT = std::mem::transmute(sym(s!("MFCreateSample"))?);
        let mut p = std::ptr::null_mut();
        f(&mut p).ok()?;
        Ok(IMFSample::from_raw(p))
    }
    #[allow(non_snake_case)]
    pub unsafe fn MFCreateMemoryBuffer(len: u32) -> windows::core::Result<IMFMediaBuffer> {
        let f: unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT = std::mem::transmute(sym(s!("MFCreateMemoryBuffer"))?);
        let mut p = std::ptr::null_mut();
        f(len, &mut p).ok()?;
        Ok(IMFMediaBuffer::from_raw(p))
    }
    #[allow(non_snake_case)]
    pub unsafe fn MFTEnumEx(
        category: GUID,
        flags: MFT_ENUM_FLAG,
        input: Option<*const MFT_REGISTER_TYPE_INFO>,
        output: Option<*const MFT_REGISTER_TYPE_INFO>,
        list: *mut *mut Option<IMFActivate>,
        count: *mut u32,
    ) -> windows::core::Result<()> {
        type F = unsafe extern "system" fn(GUID, u32, *const MFT_REGISTER_TYPE_INFO, *const MFT_REGISTER_TYPE_INFO, *mut *mut Option<IMFActivate>, *mut u32) -> HRESULT;
        let f: F = std::mem::transmute(sym(s!("MFTEnumEx"))?);
        f(category, flags.0 as u32, input.unwrap_or(std::ptr::null()), output.unwrap_or(std::ptr::null()), list, count).ok()
    }
    /// 显卡直送（见 win_mfgpu.rs）用：把 D3D 设备交给编码器的管理器（Windows 8 起才有）
    #[allow(non_snake_case)]
    pub unsafe fn MFCreateDXGIDeviceManager() -> windows::core::Result<(u32, IMFDXGIDeviceManager)> {
        let f: unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HRESULT = std::mem::transmute(sym(s!("MFCreateDXGIDeviceManager"))?);
        let (mut token, mut p) = (0u32, std::ptr::null_mut());
        f(&mut token, &mut p).ok()?;
        Ok((token, IMFDXGIDeviceManager::from_raw(p)))
    }
    /// 把一张显卡纹理包成媒体缓冲区（编码器直接读显卡上的画面）
    #[allow(non_snake_case)]
    pub unsafe fn MFCreateDXGISurfaceBuffer(tex: &ID3D11Texture2D) -> windows::core::Result<IMFMediaBuffer> {
        type F = unsafe extern "system" fn(*const GUID, *mut c_void, u32, i32, *mut *mut c_void) -> HRESULT;
        let f: F = std::mem::transmute(sym(s!("MFCreateDXGISurfaceBuffer"))?);
        let mut p = std::ptr::null_mut();
        f(&ID3D11Texture2D::IID, tex.as_raw(), 0, 0, &mut p).ok()?;
        Ok(IMFMediaBuffer::from_raw(p))
    }
}
/// 显卡直编流水线（NVIDIA NVENC），见 win_nv.rs
#[cfg(not(feature = "win7"))]
#[path = "win_nv.rs"]
pub mod win_nv;
/// Media Foundation 的显卡直送（Intel 核显 / AMD）：显卡上转 NV12 直接交给硬件编码器，见 win_mfgpu.rs
#[cfg(not(feature = "win7"))]
#[path = "win_mfgpu.rs"]
mod win_mfgpu;
/// `--capture-test`：桌面复制取帧方式自检，见 win_captest.rs
#[cfg(not(feature = "win7"))]
#[path = "win_captest.rs"]
mod win_captest;
/// 桌面复制只交一半帧时改用的 Windows.Graphics.Capture 取帧，见 win_wgcfast.rs
#[cfg(not(feature = "win7"))]
#[path = "win_wgcfast.rs"]
mod win_wgcfast;
/// SYSTEM 身份建不了 WGC 时，以登录用户身份运行的采集辅助进程，见 win_wgchelper.rs
#[cfg(not(feature = "win7"))]
#[path = "win_wgchelper.rs"]
mod win_wgchelper;
#[cfg(not(feature = "win7"))]
pub fn capture_test(secs: u64) {
    win_captest::run(secs)
}
/// `--wgc-helper` 内部参数：作为采集辅助进程运行（由 SYSTEM 身份的工作进程以登录用户身份拉起）
#[cfg(not(feature = "win7"))]
pub fn wgc_helper(args: &[String]) {
    win_wgchelper::helper_main(args)
}

/// 在用的 WGC 取帧来源
#[cfg(not(feature = "win7"))]
enum WgcSrc {
    /// 本进程建的；第二项：是靠模拟登录用户身份建起来的（要真出帧才算数）
    Local(win_wgcfast::WgcFast, bool),
    /// 登录用户身份的辅助进程
    Helper(win_wgchelper::Helper),
}

#[cfg(not(feature = "win7"))]
impl WgcSrc {
    fn note(&self) -> String {
        match self {
            WgcSrc::Local(w, false) => w.note.clone(),
            WgcSrc::Local(w, true) => format!("模拟登录用户身份建的，{}", w.note),
            WgcSrc::Helper(h) => h.note.clone(),
        }
    }
}

/// 模拟登录用户身份建起的 WGC 在本机不出帧：以后直接用辅助进程
#[cfg(not(feature = "win7"))]
static WGC_IMP_BAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

use mfdyn::{MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFShutdown, MFStartup, MFTEnumEx};

// ---------------- 采集 ----------------

#[cfg(not(feature = "win7"))]
struct WgcCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// 上次按哪一版“指针怎么画”（cursor::generation）设的“画面里带不带指针”
    cursor_gen: u32,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    out: (usize, usize),
    /// 会议合成器（见 compose/mod.rs）。这条备用采集路只在屏幕有变化时才出帧：屏幕不动时摄像头图层也跟着停（docs/compositor.md 第 5 节）
    comp: Option<Arc<crate::compose::Compositor>>,
    comp_buf: Vec<u8>,
}

#[cfg(not(feature = "win7"))]
fn create_d3d() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut last = None;
    // 有显卡用显卡；开发机这类只有基本显示适配器的机器退回 WARP 软件渲染
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        match try_d3d(driver) {
            Ok(v) => return Ok(v),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap())
}

#[cfg(not(feature = "win7"))]
fn try_d3d(driver: D3D_DRIVER_TYPE) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    Ok((device.ok_or_else(|| anyhow!("没有 D3D 设备"))?, context.ok_or_else(|| anyhow!("没有 D3D 上下文"))?))
}

#[cfg(not(feature = "win7"))]
impl WgcCapture {
    fn new(out_w: usize, out_h: usize) -> Result<Self> {
        let (device, context) = create_d3d().context("创建 D3D11 设备失败")?;
        let dxgi: IDXGIDevice = device.cast()?;
        let winrt_device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        // 采本线程设定的目标显示器（多显示器，见 displays.rs）；句柄无效时退回主屏
        let target = crate::displays::capture_target();
        let monitor = if target.handle != 0 {
            windows::Win32::Graphics::Gdi::HMONITOR(target.handle as _)
        } else {
            unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
        };
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor)? };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            item.Size()?,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        // 画面里带不带指针跟着 cursor::need_baked 走：控制端自己画指针时还带着，就会看到两个指针。
        // 这个开关 Windows 10 2004 起才有，旧系统设不了就忽略（画面里一直带指针）
        let cursor_gen = crate::cursor::generation();
        let _ = session.SetIsCursorCaptureEnabled(crate::cursor::need_baked());
        // Windows 11 起可以去掉采集时屏幕四周的黄框；旧系统不支持就忽略
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture()?;
        Ok(Self { device, context, pool, session, cursor_gen, staging: None, out: (out_w, out_h), comp: crate::compose::for_thread(), comp_buf: Vec::new() })
    }

    /// 取下一帧并转成目标尺寸的 NV12；只在画面有变化时才有新帧
    fn next(&mut self, timeout: Duration) -> Option<Vec<u8>> {
        // “指针怎么画”变了（控制端改成自己画，或反过来）：跟着开关画面里的指针
        let gen = crate::cursor::generation();
        if gen != self.cursor_gen {
            self.cursor_gen = gen;
            let _ = self.session.SetIsCursorCaptureEnabled(crate::cursor::need_baked());
        }
        let deadline = Instant::now() + timeout;
        let frame = loop {
            if let Ok(f) = self.pool.TryGetNextFrame() {
                break f;
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let result = (|| -> Result<Vec<u8>> {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let tex: ID3D11Texture2D = unsafe { access.GetInterface()? };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { tex.GetDesc(&mut desc) };
            // CPU 读回用的暂存纹理，尺寸变了才重建
            if self.staging.as_ref().map(|s| (s.1, s.2)) != Some((desc.Width, desc.Height)) {
                let mut sd = desc;
                sd.Usage = D3D11_USAGE_STAGING;
                sd.BindFlags = 0;
                sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                sd.MiscFlags = 0;
                sd.MipLevels = 1;
                sd.ArraySize = 1;
                let mut st = None;
                unsafe { self.device.CreateTexture2D(&sd, None, Some(&mut st))? };
                self.staging = Some((st.ok_or_else(|| anyhow!("创建暂存纹理失败"))?, desc.Width, desc.Height));
            }
            let staging = &self.staging.as_ref().unwrap().0;
            unsafe {
                self.context.CopyResource(staging, &tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let (sw, sh, stride) = (desc.Width as usize, desc.Height as usize, mapped.RowPitch as usize);
                let src = std::slice::from_raw_parts(mapped.pData as *const u8, stride * sh);
                let scene = self.comp.as_ref().map(|c| c.scene(sw as u32, sh as u32)).filter(|s| !s.is_empty());
                let nv12 = match scene {
                    // 会议图层：拷一份出来叠上去再转
                    Some(s) => {
                        self.comp_buf.clear();
                        self.comp_buf.extend_from_slice(src);
                        crate::compose::raster::blend(&mut self.comp_buf, stride, sw as u32, sh as u32, &s.tiles);
                        bgra_to_nv12(&self.comp_buf, sw, sh, stride, self.out.0, self.out.1)
                    }
                    None => bgra_to_nv12(src, sw, sh, stride, self.out.0, self.out.1),
                };
                self.context.Unmap(staging, 0);
                Ok(nv12)
            }
        })();
        let _ = frame.Close();
        match result {
            Ok(v) => Some(v),
            Err(e) => {
                log::warn!("读取采集帧失败：{e:#}");
                None
            }
        }
    }
}

// ---------------- 采集：DXGI 桌面复制 ----------------

/// 鼠标指针：桌面复制的画面里不带指针，要自己画上去
#[derive(Default)]
struct Cursor {
    visible: bool,
    x: i32,
    y: i32,
    info: DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    shape: Vec<u8>,
}

/// 桌面复制“中断→重建”连发时的日志限流状态。
/// 切分辨率、切桌面的那半秒里复制会反复中断重建，每秒能刷上百行，把环形日志缓冲冲掉；
/// 所以一轮连发里只记第一条，之后静默计数，连发结束时补一条汇总。只管日志，不影响重建本身
#[derive(Default)]
struct ReopenBurst {
    /// 这一轮连发的开始时间和最近一次中断的时间（None = 不在连发中）
    start: Option<Instant>,
    last: Option<Instant>,
    /// 这一轮里中断了几次（含第一次），以及最后一次的错误
    count: u32,
    last_err: String,
    /// 这一轮里是否已经记过“已跟随到输入桌面”
    follow_logged: bool,
    /// 上次记进日志的输入桌面名：名字真的变了才再记
    logged_desktop: Option<String>,
}

impl ReopenBurst {
    /// 记一次中断。返回 true 表示这是一轮连发的第一次，调用方照常记日志
    fn hit(&mut self, err: String) -> bool {
        let now = Instant::now();
        if self.last.is_some_and(|t| now - t > Duration::from_secs(1)) {
            self.finish();
        }
        let first = self.start.is_none();
        if first {
            self.start = Some(now);
            self.count = 0;
            self.follow_logged = false;
        }
        self.count += 1;
        self.last = Some(now);
        self.last_err = err;
        first
    }

    /// 连发结束（取到一帧，或距上一次中断超过约 1 秒）：中断不止一次就补一条汇总
    fn finish(&mut self) {
        let (Some(start), Some(last)) = (self.start.take(), self.last.take()) else { return };
        if self.count > 1 {
            log::info!(
                "桌面复制 {:.1} 秒内中断重建了 {} 次（最后一次：{}）",
                (last - start).as_secs_f32(),
                self.count,
                self.last_err
            );
        }
        self.count = 0;
        self.last_err.clear();
    }

    /// 超过约 1 秒没再中断，就当这一轮结束了
    fn expire(&mut self) {
        if self.last.is_some_and(|t| t.elapsed() > Duration::from_secs(1)) {
            self.finish();
        }
    }

    /// 重建成功后要不要记“已跟随到输入桌面”：桌面名真的变了，或者是这一轮连发里的第一次（不在连发中也算）
    fn should_log_follow(&mut self, desktop: &Option<String>) -> bool {
        let log = *desktop != self.logged_desktop || self.start.is_none() || !self.follow_logged;
        if log {
            self.logged_desktop = desktop.clone();
            if self.start.is_some() {
                self.follow_logged = true;
            }
        }
        log
    }
}

struct DdaCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    dupl: Option<IDXGIOutputDuplication>,
    staging: Option<(ID3D11Texture2D, u32, u32, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT)>,
    /// 最近一帧桌面画面（BGRA），指针移动但画面没变时复用
    bgra: Vec<u8>,
    size: (usize, usize),
    cursor: Cursor,
    /// 软件指针判定（见 check_soft_cursor）：上次看到的指针位置、连续“动了却报不可见”的次数、上次检查时间
    soft_ptr: ((i32, i32), u32, Instant),
    /// 上次出帧时“指针画法”的版本号
    cursor_gen: u32,
    min_interval: Duration,
    last_out: Instant,
    /// 当前跟随的输入桌面名，以及上次检查的时间
    desktop: Option<String>,
    desktop_checked: Instant,
    /// 各环节累计耗时（微秒）：限速等待、等桌面出新画面、从显卡读回、颜色转换；以及帧数
    timing: [u64; 4],
    timed_frames: u32,
    /// 细分“等桌面”（和 timing 一起清零）：卡在 AcquireNextFrame 调用里的微秒数（设备锁被别的线程占着时这里会大）、
    /// 拿到的帧里系统累计了几次桌面更新（大于 1 = 桌面出帧比我们取得快，瓶颈在我们；约等于 1 而等得久 = 桌面本身出帧慢）、轮询次数
    acq: [u64; 3],
    /// 刚建立采集时遇到全黑的首帧，已经重试了几次；以及下次重试的时间
    black_tries: u32,
    retry_at: Option<Instant>,
    /// 显示器处于 HDR 模式时的处理情况（空字符串表示没开 HDR），给监测卡片看
    hdr: String,
    /// HDR 时用来把浮点画面换算回普通画面的查找表
    hdr_lut: Option<Vec<u8>>,
    /// 换算表按多少尼特的“SDR 内容亮度”建的（0 = 还没核对过），以及到什么时候之前加紧复查。
    /// 刚打开 HDR 的那一刻系统报的常常还是关着时的 80 尼特：照它建表，桌面白被当成高光截成一片白，要等下次重建采集才恢复
    lut_nits: f32,
    hdr_fast_until: Instant,
    /// 建这次桌面复制时判定的 HDR 开关，以及上次复查的时刻（开关变了就重建，见 recheck_hdr）
    want_hdr: bool,
    hdr_checked: Instant,
    /// “中断→重建”连发时的日志限流
    burst: ReopenBurst,
    /// 显卡直编（见 win_nv.rs）：设备开了多线程保护、能让编码线程共用；设备代号（采集重建换了设备，旧纹理就不能再用）
    gpu_ok: bool,
    dev_gen: u64,
    /// 最新桌面画面在显卡上的拷贝（不带指针），以及画上指针的那一份
    gclean: Option<ID3D11Texture2D>,
    gbaked: Option<ID3D11Texture2D>,
    /// HDR 浮点画面在显卡上的拷贝（给 HDR 直编），以及里面是不是最新画面
    g16: Option<ID3D11Texture2D>,
    g16valid: bool,
    /// 下一帧即使“只是指针动了”也照样读（刚为 HDR 直编重建过桌面复制，等的就是那张完整画面）
    force_read: bool,
    /// gclean 里是不是最新画面；self.bgra 是不是比 gclean 旧（只有显卡直编在用时不读回内存）
    gvalid: bool,
    cpu_stale: bool,
    /// 最近一帧桌面是不是普通 8 位画面（HDR 的浮点画面不走显卡直编）
    fmt8: bool,
    /// 建采集时系统报的显示器色彩空间（排查 HDR 用）
    color_note: String,
    /// 在显卡上画指针时，读回指针那一小块用的暂存纹理
    cur_stage: Option<(ID3D11Texture2D, u32, u32)>,
    /// 桌面复制只交出一半的帧时（实测有的机器每两次桌面更新才给一帧）改用 WGC 取帧（见 win_wgcfast.rs）：
    /// 在用的 WGC、判定状态、上次 WGC 出帧的时刻、WGC 建不起来后下次再试的时刻
    #[cfg(not(feature = "win7"))]
    wgc: Option<WgcSrc>,
    /// 这次 WGC 出过帧没有；WGC 连续失败几次了（决定多久后再试）
    #[cfg(not(feature = "win7"))]
    wgc_got: bool,
    #[cfg(not(feature = "win7"))]
    wgc_fails: u32,
    #[cfg(not(feature = "win7"))]
    wgc_since: Instant,
    #[cfg(not(feature = "win7"))]
    half: win_wgcfast::HalfDetect,
    #[cfg(not(feature = "win7"))]
    wgc_last: Instant,
    #[cfg(not(feature = "win7"))]
    wgc_retry: Option<Instant>,
}

/// 采集线程这一轮要产出什么：内存里的画面（给读回流水线）、显卡上的画面（给显卡直编），以及“没有新画面也补一帧”
#[derive(Clone, Copy, Default)]
struct Want {
    cpu: bool,
    gpu: bool,
    /// 有 HDR 直编在用：HDR 浮点画面原样留一份在显卡上（不读回、不换算）
    hdr: bool,
    regen: bool,
}

/// 采集出的一帧：内存画面和显卡画面按需各有一份
struct CapOut {
    bgra: Option<Vec<u8>>,
    tex: Option<ID3D11Texture2D>,
    /// HDR 浮点画面（scRGB）在显卡上的那份，以及要画上去的指针
    tex16: Option<ID3D11Texture2D>,
    cur: Option<Arc<HubCursor>>,
}

/// 要画进 HDR 画面的指针：屏幕坐标、尺寸、预乘过透明度的 BGRA 像素（HDR 直编在着色器里叠上去）
pub(super) struct HubCursor {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
}

/// 显卡直编 / 直送时轮询取帧每次等多久（毫秒，0 = 不等、没有就睡 2 毫秒），见 next_frame
fn poll_slice() -> u32 {
    static V: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("SUPERDESK_DDA_WAIT_MS").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0).min(50))
}

/// 采集用的 D3D 设备编号：每建一个加一
static DEV_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 系统设置里的“SDR 内容亮度”（尼特）。HDR 桌面上普通内容的白色就在这个亮度
fn sdr_white_nits() -> Option<f32> {
    use windows::Win32::Devices::Display::{
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL, QDC_ONLY_ACTIVE_PATHS,
    };
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).0 != 0 {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).0 != 0 {
            return None;
        }
        // 取所有在用显示器里最高的那个（通常只有主显示器开着 HDR）
        let mut best: Option<f32> = None;
        for p in &paths[..np as usize] {
            let mut info = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
            info.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
            info.header.size = std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
            info.header.adapterId = p.targetInfo.adapterId;
            info.header.id = p.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut info.header) == 0 && info.SDRWhiteLevel >= 1000 {
                // 系统给的是“80 尼特的千分之几”
                let nits = info.SDRWhiteLevel as f32 / 1000.0 * 80.0;
                best = Some(best.map_or(nits, |b: f32| b.max(nits)));
            }
        }
        best
    }
}

/// 限帧率用的“上一帧时刻”：按固定节拍往前推，而不是记实际出帧的时刻。
/// 画面是跟着显示器刷新出来的，限速睡醒后还要等下一次刷新才有新画面；每帧都从实际出帧时刻起算，
/// 等的这一段就全被加进了帧间隔：144Hz 的屏限 60 帧，16.7 毫秒被凑整成 3 次刷新（20.8 毫秒），实际只有 48 帧。
/// 按节拍算，晚到的那几毫秒下一帧补回来，长期平均就是要的帧率。停了一阵再出帧时不追赶（最多提前半个间隔）
pub(super) fn paced(last: Instant, interval: Duration, now: Instant) -> Instant {
    (last + interval).max(now.checked_sub(interval / 2).unwrap_or(now)).min(now)
}

/// 这块显示器现在是不是开着 HDR。两处任一处说是就算：
/// - 显示输出的色彩空间是 HDR10（G2084 / P2020）；
/// - 系统显示配置里这块屏的“高级颜色”开着。
/// 只问前一处不够：实测嗨皮杨-PC 上 HDR 开着，被控端进程连着几个小时、每场会话新建采集都读到“没开”，画面发白，
/// 进程重启后才读对。两处问的是系统里不同的地方；而且每次重建采集、每隔几秒都重新问（见 recheck_hdr），不再只在开头问一次。
/// 问错了也不要紧：开着就向系统要“浮点或 8 位”的画面，系统给什么格式由它定，我们按实际拿到的格式处理
fn hdr_on(output: &IDXGIOutput1) -> bool {
    let by_space = output
        .cast::<IDXGIOutput6>()
        .ok()
        .and_then(|o| unsafe { o.GetDesc1() }.ok())
        .is_some_and(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
    if by_space {
        return true;
    }
    let name = unsafe { output.GetDesc() }
        .map(|d| String::from_utf16_lossy(&d.DeviceName[..d.DeviceName.iter().position(|&c| c == 0).unwrap_or(32)]))
        .unwrap_or_default();
    advanced_color_on(&name)
}

/// 系统显示配置里，这个设备名（\\.\DISPLAYn）的屏“高级颜色”是不是开着
fn advanced_color_on(gdi_name: &str) -> bool {
    use windows::Win32::Devices::Display::{
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
    };
    if gdi_name.is_empty() {
        return false;
    }
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).0 != 0 {
            return false;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).0 != 0 {
            return false;
        }
        for p in &paths[..np as usize] {
            let mut sn = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            sn.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            sn.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            sn.header.adapterId = p.sourceInfo.adapterId;
            sn.header.id = p.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut sn.header) != 0 {
                continue;
            }
            let n = String::from_utf16_lossy(&sn.viewGdiDeviceName[..sn.viewGdiDeviceName.iter().position(|&c| c == 0).unwrap_or(32)]);
            if !n.eq_ignore_ascii_case(gdi_name) {
                continue;
            }
            let mut info = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
            info.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO;
            info.header.size = std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32;
            info.header.adapterId = p.targetInfo.adapterId;
            info.header.id = p.targetInfo.id;
            // 位域：第 0 位支持，第 1 位开着，第 3 位被强制关掉
            if DisplayConfigGetDeviceInfo(&mut info.header) == 0 {
                let v = info.Anonymous.value;
                return v & 0b10 != 0 && v & 0b1000 == 0;
            }
        }
    }
    false
}

/// 这块显示器（空 = 主显示器）现在是不是开着 HDR，以及系统报的显示器参数：
/// 三原色和白点的色度坐标（红、绿、蓝、白）、最高 / 最低亮度、整屏最高亮度（尼特）。读不到参数时后一项是 None
#[cfg(not(feature = "win7"))]
#[allow(clippy::type_complexity)]
pub(super) fn display_hdr(device: &str) -> (bool, Option<([[f32; 2]; 4], f32, f32, f32)>) {
    let Ok((_, output)) = find_output(device) else { return (false, None) };
    let on = hdr_on(&output);
    let meta = output.cast::<IDXGIOutput6>().ok().and_then(|o| unsafe { o.GetDesc1() }.ok()).filter(|d| d.MaxLuminance > 1.0 && d.RedPrimary[0] > 0.0).map(|d| {
        ([d.RedPrimary, d.GreenPrimary, d.BluePrimary, d.WhitePoint], d.MaxLuminance, d.MinLuminance, d.MaxFullFrameLuminance)
    });
    (on, meta)
}

/// 找到要采的显示器（按设备名，如 `\\.\DISPLAY2`；空 = 主屏）所在的显卡和输出，
/// 在那块显卡上建 D3D 设备（桌面复制要求设备和输出在同一块显卡上）
#[cfg(not(feature = "win7"))]
fn find_output(device: &str) -> Result<(IDXGIAdapter1, IDXGIOutput1)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut first = None;
        let mut ai = 0;
        while let Ok(adapter) = factory.EnumAdapters1(ai) {
            ai += 1;
            let mut oi = 0;
            while let Ok(output) = adapter.EnumOutputs(oi) {
                oi += 1;
                let Ok(desc) = output.GetDesc() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let Ok(o1) = output.cast::<IDXGIOutput1>() else { continue };
                let name = String::from_utf16_lossy(&desc.DeviceName[..desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(32)]);
                if !device.is_empty() && name.eq_ignore_ascii_case(device) {
                    return Ok((adapter, o1));
                }
                // 主显示器的桌面坐标从 (0,0) 开始
                if device.is_empty() && desc.DesktopCoordinates.left == 0 && desc.DesktopCoordinates.top == 0 {
                    return Ok((adapter, o1));
                }
                first.get_or_insert((adapter.clone(), o1));
            }
        }
        if !device.is_empty() {
            bail!("找不到显示器 {device} 对应的显示输出");
        }
        first.ok_or_else(|| anyhow!("没有连接到桌面的显示输出"))
    }
}

impl DdaCapture {
    /// Windows 7 没有桌面复制接口：直接报不可用，由外面改用传统截屏。
    /// 这样兼容版完全不引用 d3d11.dll / dxgi.dll，精简系统上缺了它们也能运行
    #[cfg(feature = "win7")]
    fn new(_fps: u32, _device: &str) -> Result<Self> {
        bail!("这个系统没有桌面复制接口")
    }

    #[cfg(not(feature = "win7"))]
    fn new(fps: u32, device: &str) -> Result<Self> {
        crate::winutil::attach_input_desktop();
        let (adapter, output) = find_output(device)?;
        let mut device = None;
        let mut context = None;
        // 优先带视频功能建（显卡直编要用视频处理器缩放画面），个别驱动不支持就退回普通设备
        let mut created = false;
        for flags in [D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_CREATE_DEVICE_BGRA_SUPPORT] {
            let r = unsafe {
                D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))
            };
            match r {
                Ok(()) => {
                    created = true;
                    break;
                }
                Err(e) if flags != D3D11_CREATE_DEVICE_BGRA_SUPPORT => log::debug!("带视频功能的 D3D 设备建不起来（{e}），用普通设备"),
                Err(e) => return Err(e.into()),
            }
        }
        if !created {
            bail!("建不起 D3D 设备");
        }
        let device = device.ok_or_else(|| anyhow!("没有 D3D 设备"))?;
        let context = context.ok_or_else(|| anyhow!("没有 D3D 上下文"))?;
        // 显卡直编时编码线程也要用这个设备：打开多线程保护（D3D 运行时自己加锁）
        let gpu_ok = context.cast::<ID3D11Multithread>().map(|mt| unsafe { mt.SetMultithreadProtected(true) }).is_ok();
        // 色彩空间为 “G2084 / P2020” 即 HDR10
        let desc1 = output.cast::<IDXGIOutput6>().ok().and_then(|o| unsafe { o.GetDesc1() }.ok());
        let is_hdr = hdr_on(&output);
        // 系统报的色彩空间、位深、峰值亮度：画面发白 / 发灰时靠它判断是不是 HDR 没认出来（随首帧那条记录上报）
        let color_note = match &desc1 {
            Some(d) => format!("色彩空间 {}，{} 位，峰值 {:.0} 尼特，判定 HDR {}", d.ColorSpace.0, d.BitsPerColor, d.MaxLuminance, if is_hdr { "开" } else { "关" }),
            None => "色彩空间读不到".to_string(),
        };
        let (dupl, hdr, hdr_lut) = Self::duplicate(&output, &device, is_hdr)?;
        if !hdr.is_empty() {
            log::info!("显示器处于 HDR 模式：{hdr}");
        }
        // 软件指针的判定不在这里清掉：它是这台机器的性质（没接鼠标），重建采集不会改变它；
        // 以前这里一清，改用 WGC 取帧（重建后不再走桌面复制的判定）后指针就又画回画面里了。
        // 真接上了鼠标，桌面复制下一次报“指针可见”时会撤销（check_soft_cursor）
        Ok(Self {
            device,
            context,
            output,
            dupl: Some(dupl),
            staging: None,
            bgra: Vec::new(),
            size: (0, 0),
            cursor: Cursor::default(),
            soft_ptr: ((i32::MIN, i32::MIN), 0, Instant::now()),
            cursor_gen: crate::cursor::generation(),
            min_interval: Duration::from_secs_f64(1.0 / fps.max(1) as f64),
            last_out: Instant::now() - Duration::from_secs(1),
            desktop: crate::winutil::input_desktop_name(),
            desktop_checked: Instant::now(),
            timing: [0; 4],
            timed_frames: 0,
            acq: [0; 3],
            black_tries: 0,
            retry_at: None,
            hdr,
            hdr_lut,
            lut_nits: 0.0,
            hdr_fast_until: Instant::now() + Duration::from_secs(5),
            want_hdr: is_hdr,
            hdr_checked: Instant::now(),
            burst: ReopenBurst::default(),
            gpu_ok,
            dev_gen: DEV_GEN.fetch_add(1, Ordering::Relaxed),
            gclean: None,
            g16: None,
            g16valid: false,
            force_read: false,
            gbaked: None,
            gvalid: false,
            cpu_stale: false,
            fmt8: true,
            color_note,
            cur_stage: None,
            wgc: None,
            wgc_got: false,
            wgc_fails: 0,
            wgc_since: Instant::now(),
            half: Default::default(),
            wgc_last: Instant::now(),
            wgc_retry: None,
        })
    }

    /// 建立桌面复制。
    /// HDR 关：普通的 8 位画面。
    /// HDR 开：普通方式拿到的是系统压扁过的画面，颜色发白；改用新接口要原始的浮点画面（scRGB），由我们按
    /// “SDR 内容亮度”换算回普通画面。新接口不可用时退回普通方式，并把原因记下来给人看。
    /// 返回（复制句柄，HDR 状态说明，换算用的查找表）
    fn duplicate(output: &IDXGIOutput1, device: &ID3D11Device, is_hdr: bool) -> Result<(IDXGIOutputDuplication, String, Option<Vec<u8>>)> {
        if is_hdr {
            let r = output.cast::<IDXGIOutput5>().and_then(|o5| unsafe {
                o5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM])
            });
            match r {
                Ok(d) => {
                    let nits = sdr_white_nits();
                    let note = format!("HDR 开，已换算（SDR 亮度 {} 尼特{}）", nits.unwrap_or(200.0).round(), if nits.is_none() { "，系统值读不到，按默认" } else { "" });
                    return Ok((d, note, Some(crate::capture::hdr_lut(nits.unwrap_or(200.0)))));
                }
                Err(e) => {
                    let d = unsafe { output.DuplicateOutput(device) }.context("桌面复制不可用")?;
                    return Ok((d, format!("HDR 开，未能换算（{e}），画面会偏白"), None));
                }
            }
        }
        Ok((unsafe { output.DuplicateOutput(device) }.context("桌面复制不可用")?, String::new(), None))
    }

    /// 每 3 秒（刚建 / 重建采集后的 5 秒内每 0.25 秒）问一次显示器的 HDR 开关，和建这次桌面复制时不一样就重建
    /// （系统多数时候会自己让复制句柄失效，这里兜底）；同时核对“SDR 内容亮度”，变了就重建换算表
    fn recheck_hdr(&mut self) {
        let every = if Instant::now() < self.hdr_fast_until { Duration::from_millis(250) } else { Duration::from_secs(3) };
        if self.hdr_checked.elapsed() < every {
            return;
        }
        self.hdr_checked = Instant::now();
        if self.dupl.is_some() && hdr_on(&self.output) != self.want_hdr {
            self.reopen();
            return;
        }
        if self.hdr_lut.is_some() {
            if let Some(n) = sdr_white_nits() {
                if (n - self.lut_nits).abs() >= 1.0 {
                    if self.lut_nits > 0.0 {
                        log::info!("SDR 内容亮度变了：{} → {} 尼特，重建 HDR 换算表", self.lut_nits.round(), n.round());
                    }
                    self.hdr_lut = Some(crate::capture::hdr_lut(n));
                    self.lut_nits = n;
                    self.hdr = format!("HDR 开，已换算（SDR 亮度 {} 尼特）", n.round());
                }
            }
        }
    }

    /// 桌面切换（UAC、锁屏、登录界面）后复制句柄会失效：跟到新的输入桌面上重新建立
    fn reopen(&mut self) {
        // 用着 WGC 时：桌面切换、HDR 变化、WGC 久不出帧都回到桌面复制（安全桌面只有桌面复制采得到），之后重新判定
        #[cfg(not(feature = "win7"))]
        if self.wgc.take().is_some() {
            log::info!("停用 Windows.Graphics.Capture，回到桌面复制");
        }
        #[cfg(not(feature = "win7"))]
        self.half.reset();
        self.dupl = None;
        self.staging = None; // 画面格式可能变了，暂存纹理重建
        self.gvalid = false;
        let attached = crate::winutil::attach_input_desktop();
        // HDR 开关每次重建都重新问：以前沿用建采集时的结论，会话中途开 / 关 HDR 就一直按老的来
        let is_hdr = hdr_on(&self.output);
        if is_hdr != self.want_hdr {
            log::info!("显示器的 HDR 状态变了：现在{}", if is_hdr { "开着" } else { "关着" });
        }
        (self.want_hdr, self.hdr_checked) = (is_hdr, Instant::now());
        // 重建后的几秒加紧核对 HDR 开关和 SDR 内容亮度（系统切换 HDR 时这两样要过一会儿才报准）
        (self.lut_nits, self.hdr_fast_until) = (0.0, Instant::now() + Duration::from_secs(5));
        match Self::duplicate(&self.output, &self.device, is_hdr) {
            Ok((d, note, lut)) => {
                self.dupl = Some(d);
                (self.hdr, self.hdr_lut) = (note, lut);
                // 新桌面的第一帧要整张重新读
                self.bgra.clear();
                if self.burst.should_log_follow(&self.desktop) {
                    log::info!("已跟随到输入桌面 {:?}（挂接{}）", self.desktop, if attached { "成功" } else { "失败" });
                }
            }
            Err(e) => {
                log::debug!("重建桌面复制失败（挂接={attached}）：{e}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    /// 输入桌面换了（弹出 UAC、锁屏、解锁）就重建桌面复制。
    /// 有些环境下旧的复制句柄不会报错失效，只是不再出新画面，所以要主动查
    fn follow_desktop(&mut self) {
        if self.desktop_checked.elapsed() < Duration::from_millis(300) {
            return;
        }
        self.desktop_checked = Instant::now();
        let now = crate::winutil::input_desktop_name();
        if now.is_some() && now != self.desktop {
            log::info!("输入桌面切换：{:?} → {:?}", self.desktop, now);
            self.desktop = now;
            self.reopen();
        }
    }

    /// 取下一帧桌面画面：按 want 给内存里的 BGRA（已画上鼠标指针）和 / 或显卡上的纹理（见 win_nv.rs）
    fn next_frame(&mut self, timeout: Duration, want: Want) -> Option<CapOut> {
        // 按目标帧率限速：桌面复制会按显示器刷新率出帧
        let t0 = Instant::now();
        let since = self.last_out.elapsed();
        if since < self.min_interval {
            std::thread::sleep(self.min_interval - since);
        }
        let t1 = Instant::now();
        self.burst.expire();
        self.follow_desktop();
        self.recheck_hdr();
        // 上一次拿到的是全黑首帧：到点了就重建采集再要一次
        if self.bgra.is_empty() && self.retry_at.is_some_and(|t| Instant::now() >= t) {
            self.retry_at = None;
            self.reopen();
        }
        // 有 HDR 直编刚加入、显示器是 HDR、手里却没有 HDR 画面在显卡上（之前没人要，没留）：桌面静止时系统不会再给新画面，
        // 重建桌面复制——新建的复制第一帧总是完整的桌面
        if want.regen && want.hdr && self.gpu_ok && !self.fmt8 && !self.g16valid && !self.bgra.is_empty() && self.dupl.is_some() {
            self.reopen();
            self.force_read = true;
        }
        #[cfg(not(feature = "win7"))]
        if self.wgc.is_some() {
            return self.wgc_next(timeout, want, t0, t1);
        }
        let Some(dupl) = self.dupl.clone() else {
            self.reopen();
            return None;
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        // “指针画不画进画面”刚变过（控制端改成自己画指针，或者反过来），或者有新会话加入、要一份它那种格式的画面：
        // 哪怕桌面没有新画面，也要用缓存的桌面补发一帧，否则对方画面里会一直留着上一种画法的指针残影 / 新会话一直黑屏
        let regen = (crate::cursor::generation() != self.cursor_gen || want.regen) && !self.bgra.is_empty();
        let had = !self.bgra.is_empty();
        let t2;
        // 显卡直编在用时不能长时间等：AcquireNextFrame 等待期间一直占着 D3D 设备的锁（同一设备开了多线程保护），
        // 编码线程的拷贝 / 缩放 / NVENC 提交全被挡住，实测帧率掉到个位数（OBS 也是传 0 不等）。改成不等、没有就睡 2 毫秒再问
        // 环境变量 SUPERDESK_DDA_WAIT_MS=N（1~50）：轮询时每次改成等 N 毫秒（而不是 0 再睡 2 毫秒），对比测试用
        let wait = if regen { Duration::ZERO } else { timeout };
        let poll = (want.gpu || want.hdr) && self.gpu_ok && !wait.is_zero();
        let slice = poll_slice();
        let deadline = Instant::now() + wait;
        let got = loop {
            let ta = Instant::now();
            let r = unsafe {
                dupl.AcquireNextFrame(
                    if poll { slice.min(deadline.saturating_duration_since(ta).as_millis() as u32) } else { wait.as_millis() as u32 },
                    &mut info,
                    &mut res,
                )
            };
            // 不轮询时调用本身就在等桌面，不算“卡在调用里”
            if poll {
                self.acq[0] += ta.elapsed().as_micros() as u64;
            }
            self.acq[2] += 1;
            if r.is_ok() {
                self.acq[1] += info.AccumulatedFrames as u64;
            }
            match &r {
                Err(e) if poll && e.code() == DXGI_ERROR_WAIT_TIMEOUT && Instant::now() < deadline => {
                    if slice == 0 {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
                _ => break r,
            }
        };
        match got {
            Err(e) => {
                if e.code() != DXGI_ERROR_WAIT_TIMEOUT {
                    if self.burst.hit(e.to_string()) {
                        log::debug!("桌面复制中断（{e}），重新建立");
                    }
                    self.reopen();
                    return None;
                }
                if !regen {
                    return None;
                }
                t2 = Instant::now();
            }
            Ok(()) => {
                t2 = Instant::now();
                let ok = self.read_frame(&info, res, want).is_ok();
                if ok {
                    // 取到一帧了：这一轮连发结束，补汇总
                    self.burst.finish();
                }
                unsafe {
                    let _ = dupl.ReleaseFrame();
                }
                if !ok || self.bgra.is_empty() {
                    return None;
                }
                // 这次只是指针动了、桌面没变，而指针又不用画进画面：没有新东西可发。
                // （指针由控制端自己画之后，光移动鼠标不再产生任何画面数据）
                if had && info.LastPresentTime == 0 && !regen && !crate::cursor::need_baked() {
                    return None;
                }
                // 桌面复制是不是只交出一半的帧：是就改用 WGC（这一帧照常出）
                #[cfg(not(feature = "win7"))]
                if info.LastPresentTime != 0 {
                    if let Some(why) = self.half.feed(info.AccumulatedFrames, 1.0 / self.min_interval.as_secs_f64()) {
                        self.try_wgc(&why);
                    }
                }
            }
        }
        self.emit(want, t0, t1, t2)
    }

    /// 改用 WGC 取帧（显示器开着 HDR、在安全桌面上、刚失败过就不换）。成功就放掉桌面复制。
    /// 先在本进程建；本进程是 SYSTEM 身份建不了时，模拟登录用户身份再建，还不行就拉起登录用户身份的辅助进程
    #[cfg(not(feature = "win7"))]
    fn try_wgc(&mut self, why: &str) {
        if self.wgc.is_some() || !self.fmt8 || self.want_hdr || self.wgc_retry.is_some_and(|t| Instant::now() < t) {
            return;
        }
        if self.desktop.as_deref().is_some_and(|d| !d.eq_ignore_ascii_case("Default")) {
            return;
        }
        let od = match unsafe { self.output.GetDesc() } {
            Ok(d) => d,
            Err(_) => return,
        };
        let cursor = crate::cursor::need_baked();
        let src = match win_wgcfast::WgcFast::new(&self.device, od.Monitor, cursor) {
            Ok(w) => Ok(WgcSrc::Local(w, false)),
            Err(e) if win_wgchelper::running_as_system() => {
                log::info!("本进程是 SYSTEM 身份，建不了 Windows.Graphics.Capture（{e:#}），改用登录用户身份");
                self.wgc_user(&od, cursor)
            }
            Err(e) => Err(e),
        };
        match src {
            Ok(w) => {
                log::info!("桌面复制只交出一半的帧（{why}），改用 Windows.Graphics.Capture 取帧（{}）", w.note());
                win_wgcfast::WGC_PREFER.store(true, Ordering::Relaxed);
                self.wgc = Some(w);
                (self.wgc_last, self.wgc_since, self.wgc_got) = (Instant::now(), Instant::now(), false);
                self.dupl = None;
                // WGC 自己把指针画进画面（按 cursor::need_baked），桌面复制给的指针不再更新，不能再画
                self.cursor.visible = false;
            }
            Err(e) => {
                log::warn!("桌面复制只交出一半的帧（{why}），想改用 Windows.Graphics.Capture 但建不起来，10 分钟后再试：{e:#}");
                self.wgc_retry = Some(Instant::now() + Duration::from_secs(600));
            }
        }
    }

    /// SYSTEM 身份时以登录用户身份建 WGC：先试模拟身份（本机试过不出帧就跳过），再试辅助进程
    #[cfg(not(feature = "win7"))]
    fn wgc_user(&self, od: &windows::Win32::Graphics::Dxgi::DXGI_OUTPUT_DESC, cursor: bool) -> Result<WgcSrc> {
        if !WGC_IMP_BAD.load(Ordering::Relaxed) {
            match win_wgchelper::with_user(|| win_wgcfast::WgcFast::new(&self.device, od.Monitor, cursor))? {
                Ok(w) => return Ok(WgcSrc::Local(w, true)),
                Err(e) => {
                    log::info!("模拟登录用户身份也建不了 WGC（{e:#}），改用登录用户身份的辅助进程");
                    WGC_IMP_BAD.store(true, Ordering::Relaxed);
                }
            }
        }
        let luid = unsafe {
            let l = self.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?.AdapterLuid;
            ((l.HighPart as u32 as u64) << 32) | l.LowPart as u64
        };
        let name = String::from_utf16_lossy(&od.DeviceName[..od.DeviceName.iter().position(|&c| c == 0).unwrap_or(32)]);
        Ok(WgcSrc::Helper(win_wgchelper::Helper::spawn(luid, &name, cursor)?))
    }

    /// WGC 失败（辅助进程退出、拷贝出错、不出帧）：回桌面复制，过一阵再试（连着失败就隔得越久，最多 10 分钟）
    #[cfg(not(feature = "win7"))]
    fn wgc_failed(&mut self, what: &str) {
        // 这次稳定跑过 5 分钟以上的，不算连续失败
        if self.wgc_since.elapsed() > Duration::from_secs(300) {
            self.wgc_fails = 0;
        }
        self.wgc_fails += 1;
        let wait = (60 * self.wgc_fails as u64).min(600);
        log::warn!("{what}，回到桌面复制，{wait} 秒后再试");
        self.wgc_retry = Some(Instant::now() + Duration::from_secs(wait));
        self.reopen();
    }

    /// 用 WGC 取一帧：画面拷进显卡上的 gclean（和桌面复制那条路一样），内存那份要用时再读回
    #[cfg(not(feature = "win7"))]
    fn wgc_next(&mut self, timeout: Duration, want: Want, t0: Instant, t1: Instant) -> Option<CapOut> {
        // HDR 打开了：回桌面复制（它会按 HDR 处理）
        if self.hdr_checked.elapsed() > Duration::from_secs(3) {
            self.hdr_checked = Instant::now();
            if hdr_on(&self.output) {
                self.reopen();
                return None;
            }
        }
        // 刚建起来 3 秒还没出第一帧：模拟身份建的就当这条路在本机不行（以后直接用辅助进程，马上换），别的算一次失败
        if !self.wgc_got && self.wgc_last.elapsed() > Duration::from_secs(3) {
            if matches!(self.wgc, Some(WgcSrc::Local(_, true))) {
                log::info!("模拟登录用户身份建的 WGC 3 秒没出帧，改用登录用户身份的辅助进程");
                WGC_IMP_BAD.store(true, Ordering::Relaxed);
                self.reopen();
                self.try_wgc("模拟身份的 WGC 不出帧");
            } else {
                self.wgc_failed("Windows.Graphics.Capture 3 秒没出第一帧");
            }
            return None;
        }
        // 30 秒没出帧（屏幕一直静止，或者显示器变了 WGC 不再出帧）：回桌面复制核对一下，桌面再动起来会重新判定
        if self.wgc_last.elapsed() > Duration::from_secs(30) {
            self.wgc_last = Instant::now();
            self.reopen();
            return None;
        }
        let gen = crate::cursor::generation();
        if gen != self.cursor_gen {
            match &mut self.wgc {
                Some(WgcSrc::Local(w, _)) => w.set_cursor(crate::cursor::need_baked()),
                Some(WgcSrc::Helper(h)) => h.set_cursor(crate::cursor::need_baked()),
                None => {}
            }
        }
        let regen = (gen != self.cursor_gen || want.regen) && !self.bgra.is_empty();
        let deadline = Instant::now() + if regen { Duration::ZERO } else { timeout };
        // 新画面拷进 gclean，返回尺寸
        let got = loop {
            let ta = Instant::now();
            let r: Result<Option<(u32, u32)>> = match &mut self.wgc {
                Some(WgcSrc::Local(w, _)) => match w.try_frame() {
                    Some((frame, tex)) => {
                        let mut d = D3D11_TEXTURE2D_DESC::default();
                        unsafe { tex.GetDesc(&mut d) };
                        let r = win_wgchelper::ensure_tex(&self.device, &mut self.gclean, d.Width, d.Height).map(|g| {
                            unsafe { self.context.CopyResource(&g, &tex) };
                            Some((d.Width, d.Height))
                        });
                        let _ = frame.Close();
                        r
                    }
                    None => Ok(None),
                },
                Some(WgcSrc::Helper(h)) => h.copy_next(&self.device, &self.context, |w, ht| win_wgchelper::ensure_tex(&self.device, &mut self.gclean, w, ht)),
                None => Ok(None),
            };
            self.acq[0] += ta.elapsed().as_micros() as u64;
            self.acq[2] += 1;
            if !matches!(r, Ok(None)) || Instant::now() >= deadline {
                break r;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        let t2 = Instant::now();
        match got {
            Ok(Some((w, h))) => {
                self.acq[1] += 1;
                self.wgc_last = Instant::now();
                if !self.wgc_got {
                    self.wgc_got = true;
                    log::info!("Windows.Graphics.Capture 出第一帧了（{w}x{h}）");
                }
                (self.gvalid, self.g16valid, self.fmt8, self.cpu_stale) = (true, false, true, true);
                self.size = (w as usize, h as usize);
            }
            Err(e) => {
                let what = if matches!(self.wgc, Some(WgcSrc::Helper(_))) { "WGC 辅助进程不能用了" } else { "WGC 画面拷到显卡纹理失败" };
                self.wgc_failed(&format!("{what}：{e:#}"));
                return None;
            }
            Ok(None) if !regen => return None,
            Ok(None) => {}
        }
        self.emit(want, t0, t1, t2)
    }

    /// 出一帧：按 want 给显卡上的画面（画上指针）和 / 或内存里的画面，记耗时
    fn emit(&mut self, want: Want, t0: Instant, t1: Instant, t2: Instant) -> Option<CapOut> {
        self.cursor_gen = crate::cursor::generation();
        self.last_out = paced(self.last_out, self.min_interval, Instant::now());
        let t3 = Instant::now();
        // 显卡上的一份（显卡直编在用、画面是普通 8 位时）
        // （HDR 直编遇到普通画面——会话中途关了 HDR——也拿这一份，由它自己放进 HDR 码流）
        let tex = if (want.gpu || want.hdr) && self.gpu_ok && self.fmt8 { self.gpu_frame() } else { None };
        // HDR 浮点画面的一份（HDR 直编在用时），指针另给、由着色器叠上去
        let tex16 = if want.hdr && self.g16valid { self.g16.clone() } else { None };
        let cur = if tex16.is_some() && crate::cursor::need_baked() { self.hub_cursor() } else { None };
        // 内存里的一份：有读回流水线在用，或者显卡那份给不出来（普通直编遇到 HDR 画面也要它：换算成普通画面的那份）
        let bgra = if want.cpu || (want.gpu && tex.is_none()) || (tex.is_none() && tex16.is_none()) {
            if self.cpu_stale && self.readback_clean().is_err() {
                return None;
            }
            let (w, h) = self.size;
            // 把指针画进画面，复制一份交出去，再把这块像素还原，保证缓存的桌面画面里没有指针残影
            let saved = if crate::cursor::need_baked() { draw_cursor(&mut self.bgra, w, h, &self.cursor) } else { None };
            let frame = self.bgra.clone();
            if let Some((x0, y0, cw, ch, backup)) = saved {
                for row in 0..ch {
                    let d = ((y0 + row) * w + x0) * 4;
                    self.bgra[d..d + cw * 4].copy_from_slice(&backup[row * cw * 4..(row + 1) * cw * 4]);
                }
            }
            Some(frame)
        } else {
            None
        };
        for (slot, d) in self.timing.iter_mut().zip([t1 - t0, t2 - t1, t3 - t2, t3.elapsed()]) {
            *slot += d.as_micros() as u64;
        }
        self.timed_frames += 1;
        Some(CapOut { bgra, tex, tex16, cur })
    }

    /// 把当前指针画成一小块预乘透明度的图：在全黑和全白两种底上各画一遍，两边一样的地方不透明，差多少就透多少
    /// （反色指针没法这样表示，会显示成不透明的浅色，够看清位置）
    fn hub_cursor(&self) -> Option<Arc<HubCursor>> {
        let c = &self.cursor;
        if !c.visible || c.shape.is_empty() || c.info.Width == 0 {
            return None;
        }
        let mono = c.info.Type == 1;
        let (cw, ch) = (c.info.Width as usize, if mono { c.info.Height as usize / 2 } else { c.info.Height as usize });
        if cw == 0 || ch == 0 || cw > 512 || ch > 512 {
            return None;
        }
        let mut black = vec![0u8; cw * ch * 4];
        let mut white = vec![255u8; cw * ch * 4];
        draw_cursor_at(&mut black, cw, ch, c, c.x, c.y);
        draw_cursor_at(&mut white, cw, ch, c, c.x, c.y);
        let mut out = vec![0u8; cw * ch * 4];
        for i in 0..cw * ch {
            let (b, w) = (&black[i * 4..i * 4 + 3], &white[i * 4..i * 4 + 3]);
            let diff = (0..3).map(|k| w[k] as i32 - b[k] as i32).sum::<i32>() / 3;
            let a = (255 - diff).clamp(0, 255) as u8;
            // 黑底上画出来的就是“颜色 × 透明度”
            out[i * 4] = b[0].min(a);
            out[i * 4 + 1] = b[1].min(a);
            out[i * 4 + 2] = b[2].min(a);
            out[i * 4 + 3] = a;
        }
        Some(Arc::new(HubCursor { x: c.x, y: c.y, w: cw as u32, h: ch as u32, bgra: out }))
    }

    /// 新建（或尺寸 / 格式不对时重建）一块和 desc 一样大的显卡纹理：默认用途，可做渲染目标和着色器输入（视频处理器要）
    fn make_tex(&self, w: u32, h: u32, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> Result<ID3D11Texture2D> {
        let d = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut t = None;
        unsafe { self.device.CreateTexture2D(&d, None, Some(&mut t))? };
        t.ok_or_else(|| anyhow!("建纹理失败"))
    }

    fn tex_size(t: &Option<ID3D11Texture2D>) -> Option<(u32, u32)> {
        t.as_ref().map(|t| {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { t.GetDesc(&mut d) };
            (d.Width, d.Height)
        })
    }

    /// 显卡上的画面：不带指针的 gclean，或者画上了指针的 gbaked。出错就停用显卡直编（这一帧由内存那份兜底）
    fn gpu_frame(&mut self) -> Option<ID3D11Texture2D> {
        let r = (|| -> Result<ID3D11Texture2D> {
            let (w, h) = (self.size.0 as u32, self.size.1 as u32);
            if !self.gvalid {
                // 显卡上还没有这一帧（刚有显卡直编的会话加入）：把内存里的画面传上去
                if Self::tex_size(&self.gclean) != Some((w, h)) {
                    self.gclean = Some(self.make_tex(w, h, DXGI_FORMAT_B8G8R8A8_UNORM)?);
                }
                if self.bgra.len() != (w * h * 4) as usize {
                    bail!("内存画面尺寸不对");
                }
                unsafe { self.context.UpdateSubresource(self.gclean.as_ref().unwrap(), 0, None, self.bgra.as_ptr() as *const _, w * 4, 0) };
                self.gvalid = true;
            }
            let clean = self.gclean.clone().ok_or_else(|| anyhow!("没有显卡画面"))?;
            let c = &self.cursor;
            if !crate::cursor::need_baked() || !c.visible || c.shape.is_empty() || c.info.Width == 0 {
                return Ok(clean);
            }
            if Self::tex_size(&self.gbaked) != Some((w, h)) {
                self.gbaked = Some(self.make_tex(w, h, DXGI_FORMAT_B8G8R8A8_UNORM)?);
            }
            let baked = self.gbaked.clone().unwrap();
            unsafe { self.context.CopyResource(&baked, &clean) };
            self.patch_cursor(&baked)?;
            Ok(baked)
        })();
        match r {
            Ok(t) => Some(t),
            Err(e) => {
                log::warn!("显卡上准备画面失败，停用显卡直编：{e:#}");
                self.gpu_ok = false;
                self.gvalid = false;
                None
            }
        }
    }

    /// 在显卡画面上画指针：把指针那一小块读回内存，用和读回流水线同一套画法画好，再写回去
    fn patch_cursor(&mut self, dst: &ID3D11Texture2D) -> Result<()> {
        let c = &self.cursor;
        let (w, h) = (self.size.0 as i32, self.size.1 as i32);
        let mono = c.info.Type == 1;
        let (cw, ch) = (c.info.Width as i32, if mono { c.info.Height as i32 / 2 } else { c.info.Height as i32 });
        let (x0, y0) = (c.x.max(0), c.y.max(0));
        let (x1, y1) = ((c.x + cw).min(w), (c.y + ch).min(h));
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }
        let (bw, bh) = ((x1 - x0) as u32, (y1 - y0) as u32);
        if self.cur_stage.as_ref().is_none_or(|s| s.1 < bw || s.2 < bh) {
            let (sw, sh) = (bw.max(64), bh.max(64));
            let d = D3D11_TEXTURE2D_DESC {
                Width: sw,
                Height: sh,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut t = None;
            unsafe { self.device.CreateTexture2D(&d, None, Some(&mut t))? };
            self.cur_stage = Some((t.ok_or_else(|| anyhow!("建暂存纹理失败"))?, sw, sh));
        }
        let stage = self.cur_stage.as_ref().unwrap().0.clone();
        let bx = D3D11_BOX { left: x0 as u32, top: y0 as u32, front: 0, right: x1 as u32, bottom: y1 as u32, back: 1 };
        let mut patch = vec![0u8; (bw * bh * 4) as usize];
        unsafe {
            self.context.CopySubresourceRegion(&stage, 0, 0, 0, 0, dst, 0, Some(&bx));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&stage, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            for row in 0..bh as usize {
                let src = std::slice::from_raw_parts((m.pData as *const u8).add(row * m.RowPitch as usize), bw as usize * 4);
                patch[row * bw as usize * 4..(row + 1) * bw as usize * 4].copy_from_slice(src);
            }
            self.context.Unmap(&stage, 0);
        }
        // 小块里的指针位置：相对这块的左上角
        let _ = draw_cursor_at(&mut patch, bw as usize, bh as usize, &self.cursor, x0, y0);
        unsafe { self.context.UpdateSubresource(dst, 0, Some(&bx), patch.as_ptr() as *const _, bw * 4, 0) };
        Ok(())
    }

    /// 内存里的画面比显卡上的旧（这段时间只有显卡直编在用）：从显卡那份读回来
    fn readback_clean(&mut self) -> Result<()> {
        let clean = if self.g16valid { self.g16.clone() } else { self.gclean.clone() }.ok_or_else(|| anyhow!("没有显卡画面"))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { clean.GetDesc(&mut desc) };
        self.readback(&clean, &desc)?;
        self.cpu_stale = false;
        Ok(())
    }

    /// 把一张桌面纹理读回内存（self.bgra），HDR 浮点画面顺带换算成普通画面
    fn readback(&mut self, tex: &ID3D11Texture2D, desc: &D3D11_TEXTURE2D_DESC) -> Result<()> {
        unsafe {
            if self.staging.as_ref().map(|s| (s.1, s.2, s.3)) != Some((desc.Width, desc.Height, desc.Format)) {
                let mut sd = *desc;
                sd.Usage = D3D11_USAGE_STAGING;
                sd.BindFlags = 0;
                sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                sd.MiscFlags = 0;
                sd.MipLevels = 1;
                sd.ArraySize = 1;
                let mut st = None;
                self.device.CreateTexture2D(&sd, None, Some(&mut st))?;
                self.staging = Some((st.ok_or_else(|| anyhow!("创建暂存纹理失败"))?, desc.Width, desc.Height, desc.Format));
            }
            let staging = &self.staging.as_ref().unwrap().0;
            self.context.CopyResource(staging, tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let (w, h, stride) = (desc.Width as usize, desc.Height as usize, mapped.RowPitch as usize);
            self.bgra.resize(w * h * 4, 0);
            self.size = (w, h);
            let src = std::slice::from_raw_parts(mapped.pData as *const u8, stride * h);
            // 以实际拿到的格式为准：来的是浮点画面而手里没有换算表（判定和系统给的对不上）就现建一张，不能把浮点数据当 8 位画面发出去
            if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT && self.hdr_lut.is_none() {
                let nits = sdr_white_nits();
                self.hdr = format!("HDR 开，已换算（SDR 亮度 {} 尼特{}）", nits.unwrap_or(200.0).round(), if nits.is_none() { "，系统值读不到，按默认" } else { "" });
                self.hdr_lut = Some(crate::capture::hdr_lut(nits.unwrap_or(200.0)));
                (self.lut_nits, self.hdr_fast_until) = (nits.unwrap_or(0.0), Instant::now() + Duration::from_secs(5));
                log::info!("拿到的是 HDR 浮点画面：{}", self.hdr);
            }
            match (&self.hdr_lut, desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT) {
                // HDR 的浮点画面：查表换算回普通的 8 位画面
                (Some(lut), true) => crate::capture::scrgb_to_bgra(src, stride, w, h, lut, &mut self.bgra),
                _ => {
                    for y in 0..h {
                        self.bgra[y * w * 4..(y + 1) * w * 4].copy_from_slice(&src[y * stride..y * stride + w * 4]);
                    }
                }
            }
            self.context.Unmap(staging, 0);
        }
        Ok(())
    }

    /// 判定系统是不是把指针直接画进了桌面画面（软件指针，典型是没接物理鼠标的机器）。
    /// 硬件指针时，指针一动桌面复制就报一次指针位置、而且“可见”；软件指针时指针已经画在画面里，
    /// 桌面复制对指针一直报不可见。所以：系统说指针在显示、就在这块屏上、而且在动，桌面复制却从没报过可见，
    /// 连着 8 次（每次隔 100 毫秒以上）就判定是软件指针；桌面复制一报可见就撤销。判定结果交给 cursor.rs
    fn check_soft_cursor(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) {
        if info.LastMouseUpdateTime != 0 && info.PointerPosition.Visible.as_bool() {
            self.soft_ptr.1 = 0;
            crate::cursor::set_in_frame(false, "桌面复制报指针可见");
            return;
        }
        if self.cursor.visible || self.soft_ptr.2.elapsed() < Duration::from_millis(100) {
            return;
        }
        self.soft_ptr.2 = Instant::now();
        unsafe {
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut ci).is_err() || ci.flags != CURSOR_SHOWING {
                return;
            }
            let Ok(desc) = self.output.GetDesc() else { return };
            let r = desc.DesktopCoordinates;
            let p = (ci.ptScreenPos.x, ci.ptScreenPos.y);
            if p.0 < r.left || p.0 >= r.right || p.1 < r.top || p.1 >= r.bottom || p == self.soft_ptr.0 {
                return;
            }
            self.soft_ptr.0 = p;
            self.soft_ptr.1 += 1;
            if self.soft_ptr.1 == 8 {
                crate::cursor::set_in_frame(true, &format!("系统报指针显示、在本屏 ({},{}) 且在动，桌面复制连续 8 次报不可见", p.0, p.1));
            }
        }
    }

    fn read_frame(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, res: Option<IDXGIResource>, want: Want) -> Result<()> {
        let Some(dupl) = self.dupl.clone() else { bail!("没有桌面复制") };
        unsafe {
            if info.LastMouseUpdateTime != 0 {
                self.cursor.visible = info.PointerPosition.Visible.as_bool();
                self.cursor.x = info.PointerPosition.Position.x;
                self.cursor.y = info.PointerPosition.Position.y;
            }
            self.check_soft_cursor(info);
            if info.PointerShapeBufferSize > 0 {
                let mut buf = vec![0u8; info.PointerShapeBufferSize as usize];
                let mut need = 0u32;
                let mut si = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                if dupl.GetFramePointerShape(buf.len() as u32, buf.as_mut_ptr() as *mut _, &mut need, &mut si).is_ok() {
                    self.cursor.shape = buf;
                    self.cursor.info = si;
                }
            }
            // LastPresentTime 为 0 表示这次只是指针动了，没有新的桌面画面：已经有画面时直接复用。
            // 还没有画面时（刚建立采集）不能简单跳过：屏幕如果一直静止（比如没人登录的登录界面），
            // 系统只给这一帧，跳过就永远黑屏了。所以照样读出来，在下面判断它是不是有效画面
            let initial = self.bgra.is_empty();
            if info.LastPresentTime == 0 && !initial && !self.force_read {
                return Ok(());
            }
            let tex: ID3D11Texture2D = res.ok_or_else(|| anyhow!("没有桌面纹理"))?.cast()?;
            self.force_read = false;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            self.fmt8 = desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM;
            // 显卡直编在用：在显卡上留一份拷贝（显卡内部复制，几乎不花时间）
            let gpu = (want.gpu || want.hdr) && self.gpu_ok && self.fmt8;
            self.gvalid = false;
            // HDR 直编在用、来的是 HDR 浮点画面：原样在显卡上留一份
            self.g16valid = false;
            if want.hdr && self.gpu_ok && desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                let r = (|| -> Result<()> {
                    if Self::tex_size(&self.g16) != Some((desc.Width, desc.Height)) {
                        self.g16 = Some(self.make_tex(desc.Width, desc.Height, desc.Format)?);
                    }
                    self.context.CopyResource(self.g16.as_ref().unwrap(), &tex);
                    Ok(())
                })();
                match r {
                    Ok(()) => self.g16valid = true,
                    Err(e) => log::warn!("HDR 画面拷到显卡纹理失败，这一帧给换算后的普通画面：{e:#}"),
                }
            }
            if gpu {
                let r = (|| -> Result<()> {
                    if Self::tex_size(&self.gclean) != Some((desc.Width, desc.Height)) {
                        self.gclean = Some(self.make_tex(desc.Width, desc.Height, desc.Format)?);
                    }
                    self.context.CopyResource(self.gclean.as_ref().unwrap(), &tex);
                    Ok(())
                })();
                match r {
                    Ok(()) => self.gvalid = true,
                    Err(e) => {
                        log::warn!("桌面画面拷到显卡纹理失败，停用显卡直编：{e:#}");
                        self.gpu_ok = false;
                    }
                }
            }
            // 只有显卡直编在用时不读回内存（第一帧例外：要靠它判断是不是全黑的无效画面）
            // （HDR 那份在、又没有普通直编等着要换算后的画面时同理）
            if (self.gvalid || (self.g16valid && !want.gpu)) && !want.cpu && !initial {
                self.cpu_stale = true;
                if self.size != (desc.Width as usize, desc.Height as usize) {
                    // 尺寸变了：内存那份已经对不上，下次要用时从显卡读回
                    self.size = (desc.Width as usize, desc.Height as usize);
                }
                return Ok(());
            }
            let first = self.bgra.is_empty();
            self.readback(&tex, &desc)?;
            self.cpu_stale = false;
            let (w, h) = self.size;
            // 刚切换桌面后的首帧有时是全黑的空纹理。遇到全黑的首帧：先不采用，0.3 秒后重建采集再要一次；
            // 连着 3 次都是黑的，那屏幕就真是黑的，照常采用
            if initial && info.LastPresentTime == 0 {
                let lit = self.bgra.chunks_exact(4).step_by(499).any(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 24);
                if !lit && self.black_tries < 3 {
                    self.black_tries += 1;
                    self.bgra.clear();
                    self.gvalid = false;
                    self.retry_at = Some(Instant::now() + Duration::from_millis(300));
                    return Ok(());
                }
            }
            self.black_tries = 0;
            if first {
                // 诊断：首帧的格式和画面是否有内容（全黑通常意味着采到的不是用户看到的那个桌面）
                let lit = self.bgra.chunks_exact(4).step_by(997).filter(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 24).count();
                let total = self.bgra.len() / 4 / 997;
                log::debug!(
                    "桌面复制首帧：{w}x{h}，格式 {:?}，采样 {total} 个像素中 {lit} 个非黑，画面更新时间={} 累计帧={}，{}{}",
                    desc.Format, info.LastPresentTime, info.AccumulatedFrames, self.color_note,
                    if self.hdr.is_empty() { "" } else { "，按 HDR 处理" }
                );
            }
            Ok(())
        }
    }
}

/// 把指针画到 BGRA 画面上。返回被覆盖区域的备份 (x, y, 宽, 高, 原像素)，供画完后还原
fn draw_cursor(bgra: &mut [u8], w: usize, h: usize, c: &Cursor) -> Option<(usize, usize, usize, usize, Vec<u8>)> {
    draw_cursor_at(bgra, w, h, c, 0, 0)
}

/// 同上，但 bgra 只是屏幕上从 (ox, oy) 起的一小块（显卡直编时只读回指针附近那块来画）
fn draw_cursor_at(bgra: &mut [u8], w: usize, h: usize, c: &Cursor, ox: i32, oy: i32) -> Option<(usize, usize, usize, usize, Vec<u8>)> {
    if !c.visible || c.shape.is_empty() || c.info.Width == 0 {
        return None;
    }
    let (px, py) = (c.x - ox, c.y - oy);
    let mono = c.info.Type == 1; // 单色指针：上半是 AND 掩码，下半是 XOR 掩码，各 1 位
    let (cw, pitch) = (c.info.Width as i32, c.info.Pitch as usize);
    let ch = if mono { c.info.Height as i32 / 2 } else { c.info.Height as i32 };
    // 与屏幕的交集
    let (x0, y0) = (px.max(0), py.max(0));
    let (x1, y1) = ((px + cw).min(w as i32), (py + ch).min(h as i32));
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let mut backup = vec![0u8; bw * bh * 4];
    for row in 0..bh {
        let s = ((y0 as usize + row) * w + x0 as usize) * 4;
        backup[row * bw * 4..(row + 1) * bw * 4].copy_from_slice(&bgra[s..s + bw * 4]);
    }
    for sy in y0..y1 {
        let cy = (sy - py) as usize;
        for sx in x0..x1 {
            let cx = (sx - px) as usize;
            let d = (sy as usize * w + sx as usize) * 4;
            match c.info.Type {
                1 => {
                    let bit = 0x80u8 >> (cx % 8);
                    let and = c.shape.get(cy * pitch + cx / 8).is_some_and(|b| b & bit != 0);
                    let xor = c.shape.get((cy + ch as usize) * pitch + cx / 8).is_some_and(|b| b & bit != 0);
                    match (and, xor) {
                        (false, false) => bgra[d..d + 3].fill(0),
                        (false, true) => bgra[d..d + 3].fill(255),
                        (true, true) => bgra[d..d + 3].iter_mut().for_each(|v| *v = !*v), // 反色（如文本光标）
                        (true, false) => {}
                    }
                }
                t => {
                    let s = cy * pitch + cx * 4;
                    let Some(px) = c.shape.get(s..s + 4) else { continue };
                    if t == 4 {
                        // 带掩码的彩色指针：掩码为 0 直接覆盖，否则与屏幕异或
                        if px[3] == 0 {
                            bgra[d..d + 3].copy_from_slice(&px[..3]);
                        } else {
                            for i in 0..3 {
                                bgra[d + i] ^= px[i];
                            }
                        }
                    } else {
                        // 普通彩色指针：按透明度混合
                        let a = px[3] as u32;
                        for i in 0..3 {
                            bgra[d + i] = ((px[i] as u32 * a + bgra[d + i] as u32 * (255 - a)) / 255) as u8;
                        }
                    }
                }
            }
        }
    }
    Some((x0 as usize, y0 as usize, bw, bh, backup))
}

/// 采集源：优先桌面复制，不可用时退回 Windows.Graphics.Capture
// ---------------- 兜底采集：传统截屏（GDI）----------------
//
// “桌面复制”在有些状态下根本不出帧：没接显示器的服务器停在登录界面、部分虚拟机和老系统。
// 传统的截屏接口慢得多（这里限制在每秒 15 次），但几乎什么状态下都能用。画面没变化时不重复产出。

struct GdiCapture {
    /// 这块屏幕在虚拟桌面上的左上角（主屏是 0,0，别的屏可能是负数）
    origin: (i32, i32),
    screen: HDC,
    mem: HDC,
    bmp: HBITMAP,
    bits: *mut u8,
    size: (usize, usize),
    prev: Vec<u8>,
    last_emit: Instant,
    last_grab: Instant,
    desktop: Option<String>,
    desktop_checked: Instant,
    /// 输入桌面换过了（有人登录、锁屏等）：告诉外面可以重新试试桌面复制
    desktop_changed: bool,
}

impl GdiCapture {
    fn new(device: &str) -> Result<Self> {
        crate::winutil::attach_input_desktop();
        let d = crate::displays::find(device);
        let origin = (d.x as i32, d.y as i32);
        let (w, h) = (d.width as usize, d.height as usize);
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                bail!("取不到屏幕的绘图句柄");
            }
            let mem = CreateCompatibleDC(Some(screen));
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w as i32;
            bi.bmiHeader.biHeight = -(h as i32); // 负数：从上到下排列
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bmp = match CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) if !bits.is_null() => b,
                _ => {
                    let _ = DeleteDC(mem);
                    ReleaseDC(None, screen);
                    bail!("创建截屏位图失败");
                }
            };
            SelectObject(mem, bmp.into());
            crate::cursor::set_in_frame(false, "改用兼容截屏（截屏不带系统指针，按需自己画）");
            Ok(Self {
                origin,
                screen,
                mem,
                bmp,
                bits: bits as *mut u8,
                size: (w, h),
                prev: Vec::new(),
                last_emit: Instant::now() - Duration::from_secs(10),
                last_grab: Instant::now() - Duration::from_secs(1),
                desktop: crate::winutil::input_desktop_name(),
                desktop_checked: Instant::now(),
                desktop_changed: false,
            })
        }
    }

    fn next_bgra(&mut self, timeout: Duration) -> Option<Vec<u8>> {
        let since = self.last_grab.elapsed();
        let interval = Duration::from_millis(66);
        if since < interval {
            std::thread::sleep(interval - since);
        }
        self.last_grab = Instant::now();
        if self.desktop_checked.elapsed() > Duration::from_millis(300) {
            self.desktop_checked = Instant::now();
            let now = crate::winutil::input_desktop_name();
            if now.is_some() && now != self.desktop {
                log::info!("输入桌面切换：{:?} → {:?}", self.desktop, now);
                self.desktop = now;
                self.desktop_changed = true;
                return None;
            }
        }
        let (w, h) = self.size;
        unsafe {
            if BitBlt(self.mem, 0, 0, w as i32, h as i32, Some(self.screen), self.origin.0, self.origin.1, SRCCOPY | CAPTUREBLT).is_err() {
                return None;
            }
            // 截屏不带鼠标指针，自己画上去
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if crate::cursor::need_baked() && GetCursorInfo(&mut ci).is_ok() && ci.flags == CURSOR_SHOWING {
                let mut ii = ICONINFO::default();
                if GetIconInfo(ci.hCursor.into(), &mut ii).is_ok() {
                    let (cx, cy) = (ci.ptScreenPos.x - self.origin.0, ci.ptScreenPos.y - self.origin.1);
                    let _ = DrawIconEx(self.mem, cx - ii.xHotspot as i32, cy - ii.yHotspot as i32, ci.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
                    let _ = DeleteObject(ii.hbmMask.into());
                    let _ = DeleteObject(ii.hbmColor.into());
                }
            }
            let cur = std::slice::from_raw_parts(self.bits, w * h * 4);
            // 画面没变：不重复产出（每秒仍放行一帧，保持连接上有数据）
            if self.prev.as_slice() == cur && self.last_emit.elapsed() < Duration::from_secs(1) {
                let _ = timeout;
                return None;
            }
            self.prev.clear();
            self.prev.extend_from_slice(cur);
            self.last_emit = Instant::now();
            Some(self.prev.clone())
        }
    }
}

impl Drop for GdiCapture {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.mem);
            ReleaseDC(None, self.screen);
        }
    }
}

// ---------------- 共享的桌面采集 ----------------
//
// “桌面复制”在一个进程里只能开一份。同一台电脑被两个窗口同时远控（或换通路重连时旧会话还没退干净）时，
// 如果每个会话各开各的，后开的那个必然失败、黑屏。所以全进程只跑一个采集线程，把最新的桌面画面放在这里，
// 每个会话各取各的：按自己的分辨率缩放、转格式、编码。最后一个会话结束后采集线程自己退出。

struct HubFrame {
    seq: u64,
    w: usize,
    h: usize,
    /// 内存里的画面（有读回流水线在用时才有）
    bgra: Option<Arc<Vec<u8>>>,
    /// 显卡上的画面（有显卡直编在用时才有），以及它所在设备的编号
    tex: Option<ID3D11Texture2D>,
    dev_gen: u64,
    /// HDR 浮点画面在显卡上的那份（有 HDR 直编在用、显示器开着 HDR 时才有），和要叠上去的指针
    tex16: Option<ID3D11Texture2D>,
    cur: Option<Arc<HubCursor>>,
}

struct Hub {
    frame: Mutex<Option<HubFrame>>,
    cv: Condvar,
    /// 各会话要的帧率里最高的那个
    fps: AtomicU32,
    hdr: Mutex<String>,
    /// 采集线程每帧的平均耗时（毫秒）：等桌面出新画面、从显卡读回
    read_ms: Mutex<(f64, f64)>,
    /// 细分“等桌面”的说明（见 DdaCapture::acq），给监测卡片看
    cap_note: Mutex<String>,
    /// 在用的读回流水线、显卡直编各有几个（决定采集线程要不要读回内存、要不要在显卡上留拷贝）
    cpu_subs: AtomicU32,
    gpu_subs: AtomicU32,
    /// 在用的 HDR 直编有几个
    hdr_subs: AtomicU32,
    /// 有新会话加入：没有新画面也补发一帧给它
    regen: std::sync::atomic::AtomicBool,
    /// 采集用的 D3D 设备（开了多线程保护的才放进来），显卡直编在同一个设备上编码
    dev: Mutex<Option<(u64, ID3D11Device, ID3D11DeviceContext)>>,
    /// 采集现在能不能给出显卡画面（桌面复制在用、设备可共用、画面不是 HDR 浮点）
    gpu_ok: std::sync::atomic::AtomicBool,
}

/// 每块显示器一份共享采集（多显示器时不同会话可能各看各的屏），按显示器设备名索引
static HUB: Mutex<Vec<(String, Weak<Hub>)>> = Mutex::new(Vec::new());

fn hub_open(fps: u32, device: String) -> Result<Arc<Hub>> {
    let mut hubs = HUB.lock().unwrap();
    hubs.retain(|(_, w)| w.strong_count() > 0);
    if let Some(h) = hubs.iter().find(|(d, _)| *d == device).and_then(|(_, w)| w.upgrade()) {
        h.fps.fetch_max(fps, Ordering::Relaxed);
        return Ok(h);
    }
    let hub = Arc::new(Hub {
        frame: Mutex::new(None),
        cv: Condvar::new(),
        fps: AtomicU32::new(fps),
        hdr: Mutex::new(String::new()),
        read_ms: Mutex::new((0.0, 0.0)),
        cap_note: Mutex::new(String::new()),
        cpu_subs: AtomicU32::new(0),
        gpu_subs: AtomicU32::new(0),
        hdr_subs: AtomicU32::new(0),
        regen: std::sync::atomic::AtomicBool::new(false),
        dev: Mutex::new(None),
        gpu_ok: std::sync::atomic::AtomicBool::new(false),
    });
    let weak = Arc::downgrade(&hub);
    let key = device.clone();
    let (tx, rx) = std::sync::mpsc::channel::<Result<String>>();
    std::thread::Builder::new().name("capture".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        // 采集要在这个线程上建立（线程要挂到当前输入桌面上）
        let mut dda = DdaCapture::new(fps, &device);
        let mut gdi: Option<GdiCapture> = None;
        match &dda {
            Ok(c) => {
                let _ = tx.send(Ok(c.hdr.clone()));
            }
            Err(e) => {
                // 桌面复制建不起来：直接用兜底的截屏方式（告警级别：诊断上报里要能看到原因）
                log::warn!("桌面复制不可用（{e:#}），改用兼容截屏");
                match GdiCapture::new(&device) {
                    Ok(g) => {
                        gdi = Some(g);
                        let _ = tx.send(Ok("兼容截屏（桌面复制不可用）".into()));
                    }
                    Err(e2) => {
                        let _ = tx.send(Err(anyhow!("桌面复制不可用（{e:#}）；兼容截屏也不可用（{e2:#}）")));
                        return;
                    }
                }
            }
        }
        let mut seq = 0u64;
        let mut dda_since = Instant::now();
        let mut dda_got = false;
        // 用着兼容截屏时，隔一会儿重新试试桌面复制：当初失败可能只是一时的（恰好停在锁屏 / UAC 上、显卡忙），
        // 以前只有“桌面换了”才会再试，结果一整场都停在慢得多的兼容截屏上（实测只有 7~15 帧）
        let mut dda_retry = Instant::now();
        // 没有会话再持有它时 upgrade 失败，线程退出，采集随之释放
        while let Some(h) = weak.upgrade() {
            let (frame, size) = if let Some(g) = gdi.as_mut() {
                // 兼容截屏只有内存画面：显卡直编的会话看到这个会退回读回流水线
                h.gpu_ok.store(false, Ordering::Relaxed);
                let f = g.next_bgra(Duration::from_millis(300)).map(|b| (Some(b), None, 0, None, None));
                let size = g.size;
                if !g.desktop_changed && dda_retry.elapsed() > Duration::from_secs(15) {
                    dda_retry = Instant::now();
                    match DdaCapture::new(fps, &device) {
                        Ok(c) => {
                            log::info!("桌面复制恢复可用，改回桌面复制");
                            *h.hdr.lock().unwrap() = c.hdr.clone();
                            dda = Ok(c);
                            gdi = None;
                            (dda_since, dda_got) = (Instant::now(), false);
                            continue;
                        }
                        Err(e) => log::info!("桌面复制仍不可用：{e:#}"),
                    }
                }
                if g.desktop_changed {
                    // 桌面换了（比如有人登录了）：重新试试桌面复制
                    gdi = None;
                    dda = DdaCapture::new(fps, &device);
                    (dda_since, dda_got) = (Instant::now(), false);
                    if dda.is_err() {
                        gdi = GdiCapture::new(&device).ok();
                    }
                    *h.hdr.lock().unwrap() = dda.as_ref().map(|c| c.hdr.clone()).unwrap_or_else(|_| "兼容截屏".into());
                    continue;
                }
                (f, size)
            } else if let Ok(cap) = dda.as_mut() {
                cap.min_interval = Duration::from_secs_f64(1.0 / h.fps.load(Ordering::Relaxed).max(1) as f64);
                // 设备登记给显卡直编（换了采集就换设备）
                {
                    let mut dev = h.dev.lock().unwrap();
                    if cap.gpu_ok && dev.as_ref().map(|d| d.0) != Some(cap.dev_gen) {
                        *dev = Some((cap.dev_gen, cap.device.clone(), cap.context.clone()));
                    } else if !cap.gpu_ok && dev.is_some() {
                        *dev = None;
                    }
                }
                let want = Want {
                    cpu: h.cpu_subs.load(Ordering::Relaxed) > 0,
                    gpu: h.gpu_subs.load(Ordering::Relaxed) > 0,
                    hdr: h.hdr_subs.load(Ordering::Relaxed) > 0,
                    regen: h.regen.swap(false, Ordering::Relaxed),
                };
                let out = cap.next_frame(Duration::from_millis(300), want);
                h.gpu_ok.store(cap.gpu_ok && cap.fmt8, Ordering::Relaxed);
                // HDR 状态会话中途会变（开 / 关 HDR、重建采集）：变了就同步给监测卡片
                {
                    let mut hh = h.hdr.lock().unwrap();
                    if *hh != cap.hdr {
                        *hh = cap.hdr.clone();
                    }
                }
                let gen = cap.dev_gen;
                let f = out.map(|o| (o.bgra, o.tex, gen, o.tex16, o.cur));
                if f.is_some() {
                    dda_got = true;
                }
                if cap.timed_frames >= 60 {
                    let n = cap.timed_frames as f64 * 1000.0;
                    *h.read_ms.lock().unwrap() = (cap.timing[1] as f64 / n, (cap.timing[2] + cap.timing[3]) as f64 / n);
                    let f = cap.timed_frames as f64;
                    #[cfg(not(feature = "win7"))]
                    let via_wgc = match &cap.wgc {
                        Some(WgcSrc::Helper(_)) => Some("WGC 辅助进程取帧"),
                        Some(_) => Some("WGC 取帧"),
                        None => None,
                    };
                    #[cfg(feature = "win7")]
                    let via_wgc: Option<&str> = None;
                    *h.cap_note.lock().unwrap() = if let Some(how) = via_wgc {
                        format!("（{how}：取帧调用{:.1} 轮询{:.0} 次）", cap.acq[0] as f64 / n, cap.acq[2] as f64 / f)
                    } else {
                        format!("（卡在取帧调用{:.1} 每帧含桌面更新{:.2} 次 轮询{:.0} 次）", cap.acq[0] as f64 / n, cap.acq[1] as f64 / f, cap.acq[2] as f64 / f)
                    };
                    (cap.timing, cap.timed_frames, cap.acq) = ([0; 4], 0, [0; 3]);
                }
                let size = cap.size;
                // 建起来了却 2 秒都不出画面（没接显示器的机器停在登录界面等）：换兜底的截屏方式
                if !dda_got && dda_since.elapsed() > Duration::from_secs(2) {
                    match GdiCapture::new(&device) {
                        Ok(g) => {
                            log::info!("桌面复制 2 秒没有出画面，改用兼容截屏（之后每 15 秒再试一次桌面复制）");
                            gdi = Some(g);
                            *h.hdr.lock().unwrap() = "兼容截屏（桌面复制不出画面）".into();
                            // 旧的桌面复制必须放掉：同一块屏一个进程只能复制一份，留着它，后面每 15 秒的重试永远建不起来，
                            // 整场都卡在兼容截屏上（实测打游戏只有 20 多帧，换了分辨率重建采集才恢复 60 帧）
                            dda = Err(anyhow!("桌面复制不出画面，已换兼容截屏"));
                            dda_retry = Instant::now();
                        }
                        Err(e) => {
                            log::debug!("兼容截屏也建不起来：{e:#}");
                            dda_since = Instant::now();
                        }
                    }
                }
                (f, size)
            } else {
                std::thread::sleep(Duration::from_millis(300));
                (None, (0, 0))
            };
            if let Some((bgra, tex, dev_gen, tex16, cur)) = frame {
                seq += 1;
                *h.frame.lock().unwrap() = Some(HubFrame { seq, w: size.0, h: size.1, bgra: bgra.map(Arc::new), tex, dev_gen, tex16, cur });
                h.cv.notify_all();
            }
        }
        log::info!("没有会话在用了，桌面采集已停止");
    })?;
    let hdr = rx.recv().map_err(|_| anyhow!("采集线程意外退出"))??;
    *hub.hdr.lock().unwrap() = hdr;
    hubs.push((key, Arc::downgrade(&hub)));
    Ok(hub)
}

/// 一个会话对共享采集的订阅：按自己的帧率取最新画面，缩放并转成编码器要的格式
struct DdaSub {
    hub: Arc<Hub>,
    last_seq: u64,
    out: (usize, usize),
    min_interval: Duration,
    last_out: Instant,
    /// 累计耗时（微秒）：限速等待、等新画面、颜色转换；以及帧数
    timing: [u64; 3],
    timed_frames: u32,
    /// 会议里共享应用：别的地方涂黑（见 sharepick.rs）。共享采集是几个会话共用的，所以在各自这一份上涂
    mask: Option<crate::sharepick::WinMask>,
    masked: Vec<u8>,
    /// 会议合成器（见 compose/mod.rs）：图层在这里叠到画面上；以及最近一幅原始画面和叠的是哪个版本。
    /// 屏幕不动、只有图层在变（摄像头一直在动）时，拿最近那幅原始画面重新叠一次
    comp: Option<Arc<crate::compose::Compositor>>,
    last_clean: Option<(Arc<Vec<u8>>, usize, usize)>,
    comp_ver: u64,
}

impl DdaSub {
    fn new(out_w: usize, out_h: usize, fps: u32) -> Result<Self> {
        // 本线程设定的采集目标（多显示器，见 displays.rs）；主屏也用它的设备名，和明确选了主屏的会话共用一份
        let hub = hub_open(fps, crate::displays::capture_target().id)?;
        // 登记成读回流水线，并让采集线程马上补一帧内存画面（之前可能只有显卡直编在用、没在读回）
        hub.cpu_subs.fetch_add(1, Ordering::Relaxed);
        hub.regen.store(true, Ordering::Relaxed);
        Ok(Self {
            hub,
            last_seq: 0,
            out: (out_w, out_h),
            min_interval: Duration::from_secs_f64(1.0 / fps.max(1) as f64),
            last_out: Instant::now() - Duration::from_secs(1),
            timing: [0; 3],
            timed_frames: 0,
            mask: crate::sharepick::WinMask::for_thread(),
            masked: Vec::new(),
            comp: crate::compose::for_thread(),
            last_clean: None,
            comp_ver: 0,
        })
    }

    fn next(&mut self, timeout: Duration) -> Option<Vec<u8>> {
        let t0 = Instant::now();
        let since = self.last_out.elapsed();
        if since < self.min_interval {
            std::thread::sleep(self.min_interval - since);
        }
        let t1 = Instant::now();
        let deadline = t1 + timeout;
        let (bgra, w, h) = loop {
            // 有合成器时分小段等：屏幕没有新画面、但图层变了（摄像头来了新的一帧）也要按帧率出画面
            let slice = if self.comp.is_some() { deadline.saturating_duration_since(Instant::now()).min(self.min_interval) } else { timeout };
            let got = {
                let guard = self.hub.frame.lock().unwrap();
                let last = self.last_seq;
                let (guard, _) = self.hub.cv.wait_timeout_while(guard, slice, |f| f.as_ref().is_none_or(|f| f.seq <= last || f.bgra.is_none())).unwrap();
                match guard.as_ref().filter(|f| f.seq > last) {
                    Some(f) => {
                        let bgra = f.bgra.clone()?;
                        self.last_seq = f.seq;
                        Some((bgra, f.w, f.h))
                    }
                    None => None,
                }
            };
            if let Some(v) = got {
                if self.comp.is_some() {
                    self.last_clean = Some(v.clone());
                }
                break v;
            }
            if let (Some(c), Some(l)) = (&self.comp, &self.last_clean) {
                if c.version() != self.comp_ver {
                    break l.clone();
                }
            }
            if Instant::now() >= deadline {
                // 没等到新画面：等的这段不算编码耗时（见 win_nv 里同一处）
                crate::video::note_wait(t0.elapsed());
                return None;
            }
        };
        let t2 = Instant::now();
        crate::video::note_wait(t2 - t0);
        self.last_out = paced(self.last_out, self.min_interval, t2);
        let scene = self.comp.as_ref().map(|c| c.scene(w as u32, h as u32));
        if let Some(s) = &scene {
            self.comp_ver = s.ver;
        }
        let scene = scene.filter(|s| !s.is_empty());
        let nv12 = if self.mask.is_some() || scene.is_some() {
            self.masked.clear();
            self.masked.extend_from_slice(&bgra);
            if let Some(m) = &self.mask {
                m.apply(&mut self.masked, w, h, w * 4);
            }
            // 图层盖在涂黑之后：只共享应用时图层照样看得见
            if let Some(s) = &scene {
                crate::compose::raster::blend(&mut self.masked, w * 4, w as u32, h as u32, &s.tiles);
            }
            bgra_to_nv12(&self.masked, w, h, w * 4, self.out.0, self.out.1)
        } else {
            bgra_to_nv12(&bgra, w, h, w * 4, self.out.0, self.out.1)
        };
        for (slot, d) in self.timing.iter_mut().zip([t1 - t0, t2 - t1, t2.elapsed()]) {
            *slot += d.as_micros() as u64;
        }
        self.timed_frames += 1;
        Some(nv12)
    }
}

impl Drop for DdaSub {
    fn drop(&mut self) {
        self.hub.cpu_subs.fetch_sub(1, Ordering::Relaxed);
    }
}

enum Source {
    Dda(DdaSub),
    #[cfg(not(feature = "win7"))]
    Wgc(WgcCapture),
    /// 显卡直送：画面留在显卡上转好 NV12，直接喂硬件编码器（见 win_mfgpu.rs）。只有 WinPipeline 用
    #[cfg(not(feature = "win7"))]
    Gpu(win_mfgpu::D3dSub),
}

impl Source {
    fn open(w: usize, h: usize, fps: u32) -> Result<Self> {
        match DdaSub::new(w, h, fps) {
            Ok(c) => {
                log::info!("采集方式：DXGI 桌面复制");
                Ok(Self::Dda(c))
            }
            // Windows 7 上没有 Windows.Graphics.Capture 可退（传统截屏的兜底在共享采集线程里已经试过了）
            #[cfg(feature = "win7")]
            Err(e) => Err(e),
            // 共享应用要在读回的画面上涂黑别的地方：备用的采集方式涂不了，宁可不共享也不能把整块屏推出去
            #[cfg(not(feature = "win7"))]
            Err(e) if !crate::displays::capture_apps().is_empty() => Err(anyhow!("桌面复制不可用，没法只共享应用：{e:#}")),
            #[cfg(not(feature = "win7"))]
            Err(e) => {
                log::info!("桌面复制不可用（{e:#}），改用 Windows.Graphics.Capture");
                // 两种方式都不行时把两个原因都带上：只报后一个会让人看不出真正卡在哪
                Ok(Self::Wgc(WgcCapture::new(w, h).map_err(|e2| anyhow!("桌面复制不可用（{e:#}）；备用的 Windows.Graphics.Capture 也不可用（{e2:#}）"))?))
            }
        }
    }
    fn next(&mut self, timeout: Duration) -> Option<Vec<u8>> {
        match self {
            Self::Dda(c) => c.next(timeout),
            #[cfg(not(feature = "win7"))]
            Self::Wgc(c) => c.next(timeout),
            // 显卡直送的画面在显卡上，不走这里（WinPipeline 用 next_pic）
            #[cfg(not(feature = "win7"))]
            Self::Gpu(_) => None,
        }
    }
}

// ---------------- 编码 ----------------

struct MfEncoder {
    mft: IMFTransform,
    codec: Option<ICodecAPI>,
    events: Option<IMFMediaEventGenerator>,
    provides_samples: bool,
    out_size: u32,
    width: u32,
    height: u32,
    fps: u32,
    index: i64,
    hardware: bool,
    seq_header: Vec<u8>,
    /// AV1 的序列头（从带了它的关键帧里记下来，或者从格式描述里取），补给没带序列头的关键帧，见 av1obu
    av1_seq: Vec<u8>,
    /// 编码器的名字，以及它对“固定码率、目标码率”这两项设置的回读结果（排查“码率上不去、画面一直糊”用）
    name: String,
    readback: String,
    /// 编的是 H.264 还是 H.265
    format: Codec,
    /// 输出是 AV1（没有 H.264 / H.265 那样的参数集要补，档次也不用设）
    av1: bool,
    /// 创建这个编码器的激活对象：用完要 ShutdownObject，显卡驱动里的编码会话才会真正释放
    /// （以前不释放，重建几次之后 Intel 核显的编码器就不再响应，画面卡住）
    act: Option<IMFActivate>,
    closed: bool,
    /// 异步硬件编码器发来、还没用掉的“要输入”通知个数。每条通知允许喂一帧（微软对异步编码器的约定）。
    /// 以前喂完一帧顺手清事件队列时，只处理“有输出”、把“要输入”扔了：编码器吐完一帧立刻要下一帧的那种（例如部分 Intel H.265 编码器），
    /// 这条通知一丢，下一帧就在干等一条不会再来的通知，1 秒后被当成“卡住”重建，重建后又是同样的节奏，画面反复停住
    need_input: u32,
    /// 清事件队列时捡回来的“要输入”通知次数（只记第一次的日志，用来确认上面那种情况在哪些编码器上出现）
    saved_need: u32,
    /// 显卡直送：编码器拿到了采集的 D3D 设备，输入是显卡上的 NV12 纹理（见 win_mfgpu.rs）
    d3d: bool,
    /// 累计等“要输入”通知的微秒数（编码器还在忙上一帧）：大了说明编码器本身跟不上帧率
    wait_us: u64,
    /// 设给编码器的质量 / 速度档（CODECAPI_AVEncCommonQualityVsSpeed，0 最快 100 最好；None = 没设，用编码器默认）
    qvs: Option<u32>,
}

/// 已经发现“默认档跟不上帧率”的硬件编码器（按名字）：之后建它都用最快档
static FAST_ENC: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());

/// 硬件编码器的质量 / 速度档：环境变量 SUPERDESK_MF_QVS 优先；跑起来发现跟不上的编码器用 0（最快）；
/// 画面大、帧率高（每秒超过 1080p60 的像素量）时用 33（偏速度：核显上 2K 60 帧默认档会把显卡占满，
/// 编码器和系统合成桌面一起变慢）；其余不设，用编码器默认
fn pick_qvs(name: &str, width: u32, height: u32, fps: u32) -> Option<u32> {
    if let Some(v) = std::env::var("SUPERDESK_MF_QVS").ok().and_then(|v| v.trim().parse::<u32>().ok()) {
        return Some(v.min(100));
    }
    if FAST_ENC.lock().unwrap().contains(name) {
        return Some(0);
    }
    (width as u64 * height as u64 * fps as u64 > 1920 * 1080 * 60).then_some(33)
}

/// 硬件编码器所在显卡的 LUID（读不到 = None，不做比对）
fn mft_luid(act: &IMFActivate) -> Option<u64> {
    unsafe {
        if let Ok(v) = act.GetUINT64(&MFT_ENUM_ADAPTER_LUID) {
            return Some(v);
        }
        let mut b = [0u8; 8];
        let mut n = 0u32;
        act.GetBlob(&MFT_ENUM_ADAPTER_LUID, &mut b, Some(&mut n)).ok()?;
        (n == 8).then(|| u64::from_le_bytes(b))
    }
}

/// 硬件编码器所属显卡的厂商号（属性是 “VEN_8086” 这样的字符串；读不到 = None）
fn mft_vendor(act: &IMFActivate) -> Option<u32> {
    unsafe {
        let mut p = windows::core::PWSTR::null();
        let mut n = 0u32;
        act.GetAllocatedString(&MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, &mut p, &mut n).ok()?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        u32::from_str_radix(s.trim().trim_start_matches("VEN_").trim_start_matches("ven_"), 16).ok()
    }
}

/// 一帧编码输入：内存里的 NV12（读回流水线），或显卡上的 NV12 纹理（显卡直送）
#[derive(Clone)]
#[cfg_attr(feature = "win7", allow(dead_code))]
enum Pic {
    Mem(Vec<u8>),
    Tex(ID3D11Texture2D),
}

/// 编码参数的名字（写日志用）
fn codec_name(api: &windows::core::GUID) -> &'static str {
    if *api == CODECAPI_AVEncCommonMeanBitRate {
        "目标码率"
    } else if *api == CODECAPI_AVEncCommonRateControlMode {
        "码率控制方式"
    } else if *api == CODECAPI_AVLowLatencyMode {
        "低延迟模式"
    } else if *api == CODECAPI_AVEncMPVGOPSize {
        "关键帧间隔"
    } else if *api == CODECAPI_AVEncMPVDefaultBPictureCount {
        "B 帧数"
    } else if *api == CODECAPI_AVEncVideoForceKeyFrame {
        "强制关键帧"
    } else {
        "其他参数"
    }
}

/// 读回一个数值类参数（读不到返回 None）
fn get_codec(codec: &ICodecAPI, api: &windows::core::GUID) -> Option<u32> {
    unsafe { codec.GetValue(api).ok().map(|v| v.Anonymous.Anonymous.Anonymous.ulVal) }
}

fn codec_value(codec: &ICodecAPI, api: &windows::core::GUID, vt: VARENUM, val: VARIANT_0_0_0) {
    let var = VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: val }),
        },
    };
    if let Err(e) = unsafe { codec.SetValue(api, &var) } {
        // 强制关键帧每次要关键帧都会设，个别编码器不认：不刷屏。其余的用“警告”级别，诊断上报里能看到
        if *api == CODECAPI_AVEncVideoForceKeyFrame {
            log::debug!("设置编码参数“{}”失败：{e}", codec_name(api));
        } else {
            log::warn!("编码器不接受参数“{}”：{e}", codec_name(api));
        }
    }
}

/// 按四字符码拼出视频格式的标识（Media Foundation 的视频子类型都是这个形状）
const fn fourcc_guid(cc: &[u8; 4]) -> windows::core::GUID {
    windows::core::GUID::from_values(u32::from_le_bytes(*cc), 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71])
}
/// AV1（windows 这个库的版本里没有带）
pub(super) const FORMAT_AV1: windows::core::GUID = fourcc_guid(b"AV01");

/// 这台机器的显卡和硬件编码器清单：每种格式（H.264 / H.265 / AV1）有哪些硬件编码器、各自吃哪些输入格式
///（NV12 = 普通 4:2:0，P010 = 10 位，AYUV / Y410 = 4:4:4）。决定“这台机器能不能出 AV1、能不能出真彩”要靠它。
/// 要把每个编码器真的建出来问，而建出来就把显卡厂商的组件加载进了进程（NVIDIA 的会让我们的显卡直编开不了会话，
/// 见 win_nv::hevc_direct），所以只在 `--probe-encoders` 子进程里调用，主进程用 `encoder_inventory` 读结果
pub fn probe_encoders() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        if let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() {
            let mut i = 0;
            while let Ok(a) = f.EnumAdapters1(i) {
                i += 1;
                if let Ok(d) = a.GetDesc1() {
                    // 软件渲染的那个不算显卡
                    if d.Flags & 2 == 0 {
                        let name = String::from_utf16_lossy(&d.Description);
                        out.push(format!("显卡：{}（厂商 {:04x}）", name.trim_end_matches('\0'), d.VendorId));
                    }
                }
            }
        }
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            out.push("Media Foundation 不可用".into());
            return out;
        }
        for (label, sub) in [("H.264", MFVideoFormat_H264), ("H.265", MFVideoFormat_HEVC), ("AV1", FORMAT_AV1)] {
            let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: sub };
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
            if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, None, Some(&output), &mut list, &mut count).is_err() || count == 0 {
                out.push(format!("{label}：没有硬件编码器"));
                continue;
            }
            let acts: Vec<IMFActivate> = std::slice::from_raw_parts_mut(list, count as usize).iter_mut().filter_map(|a| a.take()).collect();
            CoTaskMemFree(Some(list as *const _));
            let mut seen = Vec::new();
            for act in acts {
                let mut p = windows::core::PWSTR::null();
                let mut n = 0u32;
                let name = if act.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut n).is_ok() {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const _));
                    s
                } else {
                    String::from("未知编码器")
                };
                let inputs = (|| -> Result<String> {
                    let mft = act.ActivateObject::<IMFTransform>()?;
                    let _ = mft.GetAttributes().and_then(|a| a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1));
                    let ot = MFCreateMediaType()?;
                    ot.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                    ot.SetGUID(&MF_MT_SUBTYPE, &sub)?;
                    ot.SetUINT32(&MF_MT_AVG_BITRATE, 8_000_000)?;
                    ot.SetUINT64(&MF_MT_FRAME_SIZE, (1920u64 << 32) | 1080)?;
                    ot.SetUINT64(&MF_MT_FRAME_RATE, (60u64 << 32) | 1)?;
                    ot.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                    mft.SetOutputType(0, &ot, 0).context("不接受 1080p60 的输出格式")?;
                    let mut names: Vec<String> = Vec::new();
                    for k in 0..32 {
                        let Ok(t) = mft.GetInputAvailableType(0, k) else { break };
                        if let Ok(g) = t.GetGUID(&MF_MT_SUBTYPE) {
                            let b = g.data1.to_le_bytes();
                            let s = if b.iter().all(|c| c.is_ascii_alphanumeric()) { String::from_utf8_lossy(&b).into_owned() } else { format!("#{}", g.data1) };
                            if !names.contains(&s) {
                                names.push(s);
                            }
                        }
                    }
                    Ok(names.join(" "))
                })();
                let _ = act.ShutdownObject();
                let line = match inputs {
                    Ok(s) => format!("{label}：{name}，输入 {s}"),
                    Err(e) => format!("{label}：{name}，建不起来（{e:#}）"),
                };
                if !seen.contains(&line) {
                    seen.push(line.clone());
                    out.push(line);
                }
            }
        }
        // 有 AV1 硬件编码器的：真的编几十帧，把码流长什么样报上来（做 AV1 要照着它来打包，不能靠猜）
        if out.iter().any(|l| l.starts_with("AV1：") && l.contains("，输入 ")) {
            out.push(av1_trial());
        }
    }
    out
}

/// 一帧 AV1 码流里依次有哪些单元、各多长
fn obu_list(d: &[u8]) -> String {
    let mut v: Vec<String> = Vec::new();
    let mut i = 0;
    while i < d.len() && v.len() < 10 {
        let b = d[i];
        if b & 0x80 != 0 {
            v.push(format!("不是单元头 {b:02x}"));
            break;
        }
        let name = match (b >> 3) & 15 {
            1 => "序列头",
            2 => "时间分隔",
            3 => "帧头",
            4 => "瓦片组",
            5 => "元数据",
            6 => "帧",
            7 => "重复帧头",
            15 => "填充",
            _ => "未知",
        };
        i += 1 + usize::from(b & 4 != 0);
        if b & 2 == 0 {
            v.push(format!("{name}(不带长度)"));
            break;
        }
        let (mut len, mut shift) = (0usize, 0);
        while i < d.len() && shift < 35 {
            let x = d[i];
            i += 1;
            len |= ((x & 0x7f) as usize) << shift;
            shift += 7;
            if x & 0x80 == 0 {
                break;
            }
        }
        v.push(format!("{name}{len}"));
        i += len;
    }
    let head: String = d.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("{}（开头 {head}）", v.join("+"))
}

/// AV1 实编自测：1080p60、8M，30 帧会动的画面，第 21 帧要一次关键帧
fn av1_trial() -> String {
    let (w, h, n) = (1920usize, 1080usize, 30usize);
    let mut enc = match MfEncoder::new(w as u32, h as u32, 60, 8000, Codec::Av1) {
        Ok(e) => e,
        Err(e) => return format!("AV1 实编：建不起来（{e:#}）"),
    };
    let mut frame = vec![0x80u8; w * h * 3 / 2];
    let mut outs: Vec<Encoded> = Vec::new();
    let (mut err, mut asked_at) = (String::new(), 0);
    let t0 = Instant::now();
    for i in 0..n {
        // 一条竖带每帧往右挪
        let x = (i * 32) % (w - 64);
        for row in frame[..w * h].chunks_mut(w) {
            row.fill(0x60);
            row[x..x + 64].fill(0xd0);
        }
        if i == 20 {
            asked_at = outs.len();
        }
        match enc.encode(&frame, i == 20) {
            Ok(v) => outs.extend(v),
            Err(e) => {
                err = format!("，第 {} 帧出错：{e:#}", i + 1);
                break;
            }
        }
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
    let name = enc.name.clone();
    enc.close();
    let keys: Vec<String> = outs.iter().enumerate().filter(|(_, e)| e.key).map(|(i, _)| (i + 1).to_string()).collect();
    let forced = outs.iter().enumerate().any(|(i, e)| e.key && i >= asked_at.max(1));
    let first = outs.first().map(|e| obu_list(&e.data)).unwrap_or_default();
    let later = outs.iter().skip(1).find(|e| !e.key).map(|e| obu_list(&e.data)).unwrap_or_default();
    let total: usize = outs.iter().map(|e| e.data.len()).sum();
    format!(
        "AV1 实编：{name}，喂 {n} 帧出 {} 帧共 {} 字节，每帧 {ms:.1} 毫秒，关键帧在第 {} 帧，要关键帧{}{err}｜首帧 {first}｜后续帧 {later}",
        outs.len(),
        total,
        if keys.is_empty() { "无".to_string() } else { keys.join("、") },
        if forced { "生效" } else { "没生效" },
    )
}

/// 硬件编码器清单（起一个子进程去问，原因见 probe_encoders；只问一次）。还没问完时返回空
pub fn encoder_inventory() -> Vec<String> {
    static INV: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        std::thread::spawn(|| {
            use std::os::windows::process::CommandExt;
            let run = || -> Result<Vec<String>> {
                let mut child = std::process::Command::new(std::env::current_exe()?)
                    .arg("--probe-encoders")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .creation_flags(0x0800_0000) // 不弹黑框
                    .spawn()?;
                // 显卡驱动的组件卡住时不能把子进程一直留着
                let t0 = Instant::now();
                while child.try_wait()?.is_none() {
                    if t0.elapsed() > Duration::from_secs(30) {
                        let _ = child.kill();
                        let _ = child.wait();
                        bail!("30 秒没有问完");
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                let mut s = String::new();
                if let Some(mut o) = child.stdout.take() {
                    use std::io::Read;
                    let _ = o.read_to_string(&mut s);
                }
                Ok(s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
            };
            let v = match run() {
                Ok(v) => v,
                Err(e) => vec![format!("没能查到硬件编码器清单：{e:#}")],
            };
            log::info!("硬件编码器清单：{}", v.join("｜"));
            let _ = INV.set(v);
        });
    }
    INV.get().cloned().unwrap_or_default()
}

/// 数值类编码参数（VT_UI4）
fn set_codec(codec: &ICodecAPI, api: &windows::core::GUID, v: u32) {
    codec_value(codec, api, VT_UI4, VARIANT_0_0_0 { ulVal: v });
}

/// 开关类编码参数（VT_BOOL，真值是 -1）
fn set_codec_bool(codec: &ICodecAPI, api: &windows::core::GUID, v: bool) {
    codec_value(codec, api, VT_BOOL, VARIANT_0_0_0 { boolVal: VARIANT_BOOL(if v { -1 } else { 0 }) });
}

impl MfEncoder {
    fn new(width: u32, height: u32, fps: u32, kbps: u32, format: Codec) -> Result<Self> {
        Self::new_with(width, height, fps, kbps, format, format == Codec::Av1)
    }

    /// av1：输出是 AV1（format 也是 Codec::Av1）
    fn new_with(width: u32, height: u32, fps: u32, kbps: u32, format: Codec, av1: bool) -> Result<Self> {
        Self::new_dev(width, height, fps, kbps, format, av1, None)
    }

    /// dev：显卡直送（见 win_mfgpu.rs）时交给编码器的 D3D 管理器、那块显卡的 LUID 和厂商号。
    /// 这时只用认 D3D11 的硬件编码器，输入是显卡上的 NV12 纹理：先用 LUID 对得上的；一个都对不上时（虚拟显示器的
    /// 输出在 DXGI 里会挂在一块同名、另有 LUID 的适配器下）再试同厂商的，真用不了会在编码时报错、退回读回。
    /// 找不到就报错，由调用方退回读回流水线
    #[allow(clippy::too_many_arguments)]
    fn new_dev(width: u32, height: u32, fps: u32, kbps: u32, format: Codec, av1: bool, dev: Option<(&IMFDXGIDeviceManager, u64, u32)>) -> Result<Self> {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let subtype = if av1 { FORMAT_AV1 } else if format == Codec::H265 { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
        let candidates = [
            (MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, true),
            (MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, false),
        ];
        let mut errors = Vec::new();
        for (flags, hardware) in candidates {
            // H.265 只用显卡的硬件编码器：系统的软件 HEVC 编码器（要另装扩展）太慢，不适合实时远控
            // （显卡直送也只用硬件编码器）
            if (format == Codec::H265 || av1 || dev.is_some()) && !hardware {
                continue;
            }
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            if unsafe { MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut count) }.is_err() {
                continue;
            }
            let mut acts: Vec<IMFActivate> =
                unsafe { std::slice::from_raw_parts_mut(list, count as usize) }.iter_mut().filter_map(|a| a.take()).collect();
            unsafe { CoTaskMemFree(Some(list as *const _)) };
            // 显卡直送：只留采集那块显卡上的编码器；按 LUID 一个都对不上就留同厂商的（排在前面的先试）
            if let Some((_, luid, vendor)) = dev {
                let same: Vec<bool> = acts.iter().map(|a| mft_luid(a) == Some(luid)).collect();
                let any = same.iter().any(|&b| b);
                let keep: Vec<bool> = acts.iter().zip(&same).map(|(a, &s)| if any { s } else { mft_vendor(a) == Some(vendor) }).collect();
                if !any {
                    log::info!(
                        "显卡直送：没有编码器的 LUID 和采集显卡（{luid:x}）对得上（编码器：{}），改试同厂商的",
                        acts.iter().map(|a| mft_luid(a).map_or("?".into(), |l| format!("{l:x}"))).collect::<Vec<_>>().join("、")
                    );
                }
                let mut i = 0;
                acts.retain(|_| {
                    i += 1;
                    keep[i - 1]
                });
                if acts.is_empty() {
                    errors.push("采集那块显卡上没有硬件编码器".into());
                }
            }
            for act in acts {
                let name = unsafe {
                    let mut p = windows::core::PWSTR::null();
                    let mut n = 0u32;
                    if act.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut n).is_ok() {
                        let s = p.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(p.0 as *const _));
                        s
                    } else {
                        String::from("未知编码器")
                    }
                };
                match unsafe { act.ActivateObject::<IMFTransform>() }
                    .map_err(anyhow::Error::from)
                    .and_then(|mft| {
                        let qvs = if hardware { pick_qvs(&name, width, height, fps) } else { None };
                        Self::configure(mft, width, height, fps, kbps, hardware, format, av1, dev.map(|d| d.0), qvs)
                    })
                {
                    Ok(mut enc) => {
                        log::info!("Media Foundation 编码器：{name}（{}{}）{}", if hardware { "硬件" } else { "软件" }, if enc.d3d { "，显卡直送" } else { "" }, enc.readback);
                        enc.name = name;
                        enc.act = Some(act);
                        return Ok(enc);
                    }
                    Err(e) => {
                        let _ = unsafe { act.ShutdownObject() };
                        errors.push(format!("{name}: {e:#}"))
                    }
                }
            }
        }
        bail!("没有可用的 {} 编码器：{}", if av1 { "AV1" } else if format == Codec::H265 { "H.265" } else { "H.264" }, errors.join("；"))
    }

    #[allow(clippy::too_many_arguments)]
    fn configure(
        mft: IMFTransform,
        width: u32,
        height: u32,
        fps: u32,
        kbps: u32,
        hardware: bool,
        format: Codec,
        av1: bool,
        mgr: Option<&IMFDXGIDeviceManager>,
        qvs: Option<u32>,
    ) -> Result<Self> {
        unsafe {
            if hardware {
                // 异步硬件编码器默认是锁定的，必须先解锁才能用
                mft.GetAttributes()?.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            }
            // 显卡直送：先问它认不认 D3D11，再把采集的设备交给它（要在定输入输出格式之前）
            if let Some(mgr) = mgr {
                if mft.GetAttributes()?.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                    bail!("编码器不认 D3D11 画面（MF_SA_D3D11_AWARE 不为 1）");
                }
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize).context("把 D3D 设备交给编码器失败")?;
            }
            let codec = mft.cast::<ICodecAPI>().ok();
            if let Some(c) = &codec {
                set_codec_bool(c, &CODECAPI_AVLowLatencyMode, true);
                set_codec(c, &CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_CBR.0 as u32);
                set_codec(c, &CODECAPI_AVEncCommonMeanBitRate, kbps.saturating_mul(1000));
                set_codec(c, &CODECAPI_AVEncMPVGOPSize, fps * 10);
                set_codec(c, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
                if let Some(q) = qvs {
                    set_codec(c, &CODECAPI_AVEncCommonQualityVsSpeed, q);
                }
            }
            let size = ((width as u64) << 32) | height as u64;
            let rate = ((fps as u64) << 32) | 1;

            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, if av1 { &FORMAT_AV1 } else if format == Codec::H265 { &MFVideoFormat_HEVC } else { &MFVideoFormat_H264 })?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, kbps.saturating_mul(1000))?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            out.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            // Baseline：和浏览器协商的 42e01f 对得上（无 B 帧，浏览器都能硬解）
            // H.265 用 Main（8 位 4:2:0），浏览器协商的是 profile-id=1
            let profile = if format == Codec::H265 { eAVEncH265VProfile_Main_420_8.0 } else { eAVEncH264VProfile_Base.0 };
            if !av1 {
                out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
            }
            mft.SetOutputType(0, &out, 0).context("设置输出格式失败")?;

            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &inp, 0).context("设置输入格式失败")?;
            // 有的显卡编码器在定下输入输出格式时会把前面设的码率参数冲掉，结果一直按它自己很低的默认码率出画面
            // （表现为目标码率不断上调、实际码率纹丝不动、画面一直糊）。格式定下来之后再设一遍，并读回来留个记录
            let mut readback = String::new();
            if let Some(c) = &codec {
                set_codec(c, &CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_CBR.0 as u32);
                set_codec(c, &CODECAPI_AVEncCommonMeanBitRate, kbps.saturating_mul(1000));
                let (mode, rate) = (get_codec(c, &CODECAPI_AVEncCommonRateControlMode), get_codec(c, &CODECAPI_AVEncCommonMeanBitRate));
                readback = format!(
                    "，回读：码率控制 {}，目标码率 {}",
                    mode.map_or("读不到".to_string(), |m| if m == eAVEncCommonRateControlMode_CBR.0 as u32 { "固定码率".to_string() } else { format!("方式{m}") }),
                    rate.map_or("读不到".to_string(), |r| format!("{}k", r / 1000)),
                );
            }

            let info = mft.GetOutputStreamInfo(0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let events = if hardware { Some(mft.cast::<IMFMediaEventGenerator>()?) } else { None };
            let mut enc = Self {
                mft,
                codec,
                events,
                provides_samples: info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0,
                out_size: info.cbSize.max(width * height * 3 / 2),
                width,
                height,
                fps,
                index: 0,
                hardware,
                seq_header: Vec::new(),
                av1_seq: Vec::new(),
                name: String::new(),
                readback,
                format,
                av1,
                act: None,
                closed: false,
                need_input: 0,
                saved_need: 0,
                d3d: mgr.is_some(),
                wait_us: 0,
                qvs: None,
            };
            // 档位读回来记下（编码器不认这一项就当没设）
            if let (Some(q), Some(c)) = (qvs, &enc.codec) {
                enc.qvs = get_codec(c, &CODECAPI_AVEncCommonQualityVsSpeed).or(Some(q));
                enc.readback += &format!("，速度档 {}", enc.qvs.unwrap_or(q));
            }
            enc.refresh_seq_header();
            Ok(enc)
        }
    }

    /// 输出格式里的 SPS/PPS（部分编码器不在关键帧里重复带，需要手动补）
    fn refresh_seq_header(&mut self) {
        unsafe {
            if let Ok(t) = self.mft.GetOutputCurrentType(0) {
                let mut size = 0u32;
                if t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).map(|s| size = s).is_ok() && size > 0 {
                    let mut buf = vec![0u8; size as usize];
                    if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, None).is_ok() {
                        self.seq_header = buf;
                    }
                }
            }
        }
    }

    fn make_sample(&self, nv12: &[u8]) -> Result<IMFSample> {
        unsafe {
            let buf = MFCreateMemoryBuffer(nv12.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), p, nv12.len());
            buf.Unlock()?;
            buf.SetCurrentLength(nv12.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            let dur = 10_000_000i64 / self.fps.max(1) as i64; // 100ns 单位
            s.SetSampleTime(self.index * dur)?;
            s.SetSampleDuration(dur)?;
            Ok(s)
        }
    }

    /// 显卡上的 NV12 纹理包成一个输入样本（不拷贝）
    #[cfg_attr(feature = "win7", allow(dead_code))]
    fn make_sample_tex(&self, tex: &ID3D11Texture2D) -> Result<IMFSample> {
        unsafe {
            let buf = mfdyn::MFCreateDXGISurfaceBuffer(tex).context("包显卡纹理")?;
            let len = buf.cast::<IMF2DBuffer>().and_then(|b| b.GetContiguousLength()).unwrap_or(self.width * self.height * 3 / 2);
            buf.SetCurrentLength(len)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            let dur = 10_000_000i64 / self.fps.max(1) as i64;
            s.SetSampleTime(self.index * dur)?;
            s.SetSampleDuration(dur)?;
            Ok(s)
        }
    }

    #[cfg_attr(feature = "win7", allow(dead_code))]
    fn encode_pic(&mut self, pic: &Pic, force_key: bool) -> Result<Vec<Encoded>> {
        match pic {
            Pic::Mem(nv12) => self.encode(nv12, force_key),
            Pic::Tex(t) => {
                if self.closed {
                    bail!("编码器已关闭，等待重建");
                }
                if !self.d3d {
                    bail!("编码器没拿到显卡设备，不能喂显卡纹理");
                }
                let s = self.make_sample_tex(t)?;
                self.encode_sample(s, force_key)
            }
        }
    }

    /// 取一帧输出；没有输出返回 Ok(None)
    fn pull(&mut self) -> Result<Option<Encoded>> {
        unsafe {
            loop {
                let own = if self.provides_samples {
                    None
                } else {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                    Some(s)
                };
                let mut bufs = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(own),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let r = self.mft.ProcessOutput(0, &mut bufs, &mut status);
                let sample = ManuallyDrop::into_inner(std::ptr::read(&bufs[0].pSample));
                drop(ManuallyDrop::into_inner(std::ptr::read(&bufs[0].pEvents)));
                match r {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        // 硬件编码器第一次出帧前可能要求重新确认输出格式
                        let t = self.mft.GetOutputAvailableType(0, 0)?;
                        self.mft.SetOutputType(0, &t, 0)?;
                        self.refresh_seq_header();
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                }
                let Some(sample) = sample else { return Ok(None) };
                let buf = sample.ConvertToContiguousBuffer()?;
                let mut p = std::ptr::null_mut();
                let mut len = 0u32;
                buf.Lock(&mut p, None, Some(&mut len))?;
                let mut data = std::slice::from_raw_parts(p, len as usize).to_vec();
                buf.Unlock()?;
                let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) == 1;
                // AV1：Intel 的编码器按 IVF 文件格式包了一层，去掉；没带序列头的关键帧补上（见 av1obu）
                if self.av1 {
                    if key && self.av1_seq.is_empty() {
                        if self.seq_header.is_empty() {
                            self.refresh_seq_header();
                        }
                        if let Some(s) = super::av1obu::seq_from_config(&self.seq_header) {
                            self.av1_seq = s;
                        }
                    }
                    data = super::av1obu::normalize(&data, key, &mut self.av1_seq);
                }
                if key && !self.av1 && !has_param_sets(&data, self.format) {
                    if self.seq_header.is_empty() {
                        self.refresh_seq_header();
                    }
                    let mut v = self.seq_header.clone();
                    v.extend_from_slice(&data);
                    data = v;
                }
                return Ok(Some(Encoded { data, key }));
            }
        }
    }

    #[allow(non_upper_case_globals)] // 匹配 Media Foundation 的事件常量
    fn encode(&mut self, nv12: &[u8], force_key: bool) -> Result<Vec<Encoded>> {
        if self.closed {
            bail!("编码器已关闭，等待重建");
        }
        let sample = self.make_sample(nv12)?;
        self.encode_sample(sample, force_key)
    }

    #[allow(non_upper_case_globals)] // 匹配 Media Foundation 的事件常量
    fn encode_sample(&mut self, sample: IMFSample, force_key: bool) -> Result<Vec<Encoded>> {
        if force_key {
            if let Some(c) = &self.codec {
                set_codec(c, &CODECAPI_AVEncVideoForceKeyFrame, 1);
            }
        }
        self.index += 1;
        let mut out = Vec::new();
        unsafe {
            if let Some(ev) = self.events.clone() {
                // 异步硬件编码器：等它要输入再喂，期间把已经编好的帧取走。
                // 不能无限等：驱动偶尔会不再发“要输入”的事件，以前出帧线程就永远卡在这里，画面停住、连接还在。
                // 最多等 1 秒，等不到就报错，由流水线重建编码器
                let tw = Instant::now();
                let deadline = tw + Duration::from_secs(1);
                loop {
                    // 手上有之前攒下的“要输入”通知就直接喂，不再等新的
                    if self.need_input > 0 {
                        self.need_input -= 1;
                        self.wait_us += tw.elapsed().as_micros() as u64;
                        break;
                    }
                    let e = match ev.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                        Ok(e) => e,
                        Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                            if Instant::now() >= deadline {
                                bail!("{STALL}");
                            }
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    };
                    match MF_EVENT_TYPE(e.GetType()? as i32) {
                        METransformNeedInput => self.need_input += 1,
                        METransformHaveOutput => out.extend(self.pull()?),
                        _ => {}
                    }
                }
                self.mft.ProcessInput(0, &sample, 0)?;
                // 把已经编好的帧取走；这时来的“要输入”记下来留给下一帧，不能扔
                while let Ok(e) = ev.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    match MF_EVENT_TYPE(e.GetType()? as i32) {
                        METransformHaveOutput => out.extend(self.pull()?),
                        METransformNeedInput => {
                            self.need_input += 1;
                            self.saved_need += 1;
                            if self.saved_need == 1 {
                                log::info!("编码器喂完一帧马上又要输入（{}）：通知已留给下一帧（以前这里会被丢掉，导致误判卡住）", self.name);
                            }
                        }
                        _ => {}
                    }
                }
            } else {
                self.mft.ProcessInput(0, &sample, 0)?;
                while let Some(e) = self.pull()? {
                    out.push(e);
                }
            }
        }
        Ok(out)
    }
}

/// Annex-B 码流里是否已经带了 SPS（NAL 类型 7）
fn has_sps(d: &[u8]) -> bool {
    d.windows(4).any(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && (w[3] & 0x1f) == 7)
}

/// 关键帧前是否已经带了参数集：H.264 看 SPS，H.265 看 VPS（NAL 类型 32）或 SPS（33）
fn has_param_sets(d: &[u8], format: Codec) -> bool {
    match format {
        Codec::H264 => has_sps(d),
        Codec::H265 => d.windows(4).any(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && matches!((w[3] >> 1) & 0x3f, 32 | 33)),
        // AV1 不在这里补：输出时由 av1obu::normalize 去 IVF 包装、给没带序列头的关键帧补上
        Codec::Av1 => true,
    }
}

/// 这台机器能不能硬件编 AV1。走显卡直编的机器直接问显卡；其余的看编码器清单里的实编自测
///（子进程里真编过 30 帧、出了帧、没出错才算；清单还没问完时先当不能，下一个会话再看）
#[cfg(not(feature = "win7"))]
pub fn av1_available() -> bool {
    if let Some(ok) = win_nv::av1_direct() {
        return ok;
    }
    encoder_inventory().iter().any(|l| l.starts_with("AV1 实编：") && !l.contains("建不起来") && !l.contains("出错") && !l.contains("出 0 帧"))
}

/// 这台机器的显卡能不能硬件编 H.265：真的建一个小编码器试试（结果缓存）
#[cfg(not(feature = "win7"))]
pub fn hevc_available() -> bool {
    if HEVC_BAD.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    // 走显卡直编的机器直接问显卡，不建 Media Foundation 的编码器（原因见 win_nv::hevc_direct）
    if let Some(ok) = win_nv::hevc_direct() {
        return ok;
    }
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        // 放在独立线程里试：要初始化 COM 多线程套间，不能影响调用方线程
        std::thread::spawn(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
                return false;
            }
            let r = MfEncoder::new(1280, 720, 30, 2000, Codec::H265);
            match &r {
                Ok(e) => log::info!("显卡支持 H.265 硬件编码：{}", e.name),
                Err(e) => log::info!("显卡不支持 H.265 硬件编码：{e:#}"),
            }
            r.is_ok()
        })
        .join()
        .unwrap_or(false)
    })
}

/// 流水线线程开工前的准备（MF 流水线和显卡直编共用）：COM 多线程套间、1 毫秒计时精度、按真实像素工作
fn prepare_thread() {
    unsafe {
        // 采集（WinRT）和编码（COM）都要求本线程初始化为多线程套间；重复初始化的返回值可以忽略
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        // 把系统计时精度调到 1 毫秒。默认是 15.6 毫秒：限速时想睡 8 毫秒会被拖成 15.6 毫秒，
        // 结果设 120 帧只能出四十多帧、设 60 帧只能出四十帧左右
        let _ = windows::Win32::Media::timeBeginPeriod(1);
        // 声明本进程按显示器的真实像素工作。要 HDR 的原始浮点画面，系统要求先做这个声明
        #[cfg(not(feature = "win7"))]
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // Windows 7 没有上面那个接口，用老接口做同样的声明：否则开了缩放的屏幕截到的是缩小后的画面
        #[cfg(feature = "win7")]
        let _ = windows::Win32::UI::WindowsAndMessaging::SetProcessDPIAware();
    }
}

/// 硬件编码器不响应时 encode() 报的错（流水线据此重建编码器）
const STALL: &str = "硬件编码器 1 秒没有响应";

impl MfEncoder {
    /// 关掉编码器并释放驱动里的编码会话。可以重复调用
    fn close(&mut self) {
        if std::mem::replace(&mut self.closed, true) {
            return;
        }
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
            if let Some(a) = self.act.take() {
                let _ = a.ShutdownObject();
            }
        }
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        self.close();
    }
}

// ---------------- 流水线 ----------------

pub struct WinPipeline {
    stats: (u32, u32, Instant), // 调试统计：采集帧数、编码输出帧数、统计起点
    enc_us: u64,
    enc_frames: u32,
    cap: Source,
    enc: MfEncoder,
    pending: VecDeque<Encoded>,
    last: Option<Pic>,
    last_sent: Instant,
    force_key: bool,
    /// 下面几项只在编码器不支持运行时调参（Windows 7 自带的编码器）时起作用：
    /// 想要的码率和编码器当前的码率、上次重建编码器的时间、画面变化后还要补喂几帧、重建后喂了几帧还没出第一帧
    fps: u32,
    want_kbps: u32,
    enc_kbps: u32,
    rebuilt: Instant,
    flush_left: u32,
    fed: Option<u32>,
    /// 画面停下后还要“补清晰”几帧；以及补出来的帧连续几次已经很小
    refine_left: u32,
    refine_small: u32,
    /// 这个编码器不接受运行中改码率，改码率要靠重建；以及“该重建了”的记号
    fixed_rate: bool,
    need_rebuild: bool,
    /// 本会话里硬件编码器不响应了几次：到 2 次就不再为了改码率重建（重建本身可能就是诱因），只在不响应时重建
    stalls: u32,
    /// 连续编码报错的次数（Intel 核显的编码器坏掉时会一直报“灾难性故障 0x8000FFFF”，不重建就一直没画面）
    errs: u32,
    /// 没走 / 退出显卡直送的原因（监测卡片上显示；空 = 没试过或正在走显卡直送）
    gpu_note: String,
    /// 上次退回读回流水线的时间：退回本身失败（采集建不起来）时 1 秒内不反复重试
    readback_at: Option<Instant>,
    /// 输出格式（重建采集和编码器时用）
    format: Codec,
    /// 判断“编码器跟不上”的统计窗口：起点、当时编码器的已喂帧数和累计等输入时间；监测卡片上次取数时的同样两项
    bound: (Instant, i64, u64),
    det_seen: (i64, u64),
}

/// H.265 硬件编码器在一个会话里卡住 3 次以上：这台机器上后面的会话都改用 H.264（兜底；一个会话中途换不了编码格式）
#[cfg(not(feature = "win7"))]
static HEVC_BAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 已经发现“不接受运行中改码率”的编码器的名字：同一台机器上后面的会话直接按这个办法来，不用每次重新发现
static FIXED_RATE: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());

/// 画面停下后最多再编这么多帧来补清晰（约 1 秒）
const REFINE_FRAMES: u32 = 30;

/// 老编码器会把最后几帧压在手里不吐：画面变化后补喂这么多帧相同的画面（每帧很小）把它们挤出来
const FLUSH_FRAMES: u32 = 12;

impl WinPipeline {
    /// 记一次卡住之后调用：H.265 编码器卡到第 3 次，后面的会话改用 H.264
    fn check_hevc(&self) {
        #[cfg(not(feature = "win7"))]
        if self.stalls == 3 && self.enc.format == Codec::H265 && !HEVC_BAD.swap(true, std::sync::atomic::Ordering::Relaxed) {
            log::warn!("H.265 编码器本会话卡住 {} 次（{}），之后的会话改用 H.264", self.stalls, self.enc.name);
        }
    }

    /// 编码器是否不支持运行时调参（要关键帧、改码率都只能重建编码器）
    fn legacy(&self) -> bool {
        self.enc.codec.is_none()
    }

    /// 重建编码器：新编码器的第一帧就是关键帧，码率也按最新要求来。太频繁（1 秒内）就先不做，返回 false
    fn rebuild(&mut self) -> bool {
        if self.rebuilt.elapsed() < Duration::from_secs(1) {
            return false;
        }
        self.rebuilt = Instant::now();
        // 先释放旧编码器，再建新的：显卡驱动能同时开的编码会话有限
        self.enc.close();
        let (w, h, format) = (self.enc.width, self.enc.height, self.enc.format);
        let tr = Instant::now();
        let r = match &self.cap {
            // 显卡直送：新编码器也要拿到采集的设备
            #[cfg(not(feature = "win7"))]
            Source::Gpu(s) => MfEncoder::new_dev(w, h, self.fps, self.want_kbps, format, format == Codec::Av1, Some((&s.mgr, s.luid, s.vendor))),
            _ => MfEncoder::new(w, h, self.fps, self.want_kbps, format),
        };
        // 重建这段时间出帧线程停着（算进控制端看到的编码耗时），记下花了多久
        log::info!("重建编码器用了 {} 毫秒（{}k）", tr.elapsed().as_millis(), self.want_kbps);
        match r {
            Ok(e) => {
                self.enc = e;
                self.enc_kbps = self.want_kbps;
                if self.fixed_rate {
                    self.enc.readback = format!("，不接受运行中改码率，已按 {}k 重建", self.want_kbps);
                }
                if self.stalls > 0 {
                    self.enc.readback += &format!("；编码器卡住后重建过 {} 次", self.stalls);
                }
                self.pending.clear();
                self.flush_left = FLUSH_FRAMES;
                self.refine_left = REFINE_FRAMES;
                self.fed = Some(0);
            }
            Err(e) if self.enc.d3d => self.to_readback(&format!("重建显卡直送的编码器失败：{e:#}"), true),
            Err(e) => {
                log::warn!("重建编码器失败：{e:#}");
                // 旧的已经关了，过 1 秒再试
                self.need_rebuild = true;
            }
        }
        true
    }

    /// 试着建显卡直送（采集的 D3D 设备交给硬件编码器）。不行返回原因，由调用方走读回
    #[cfg(not(feature = "win7"))]
    fn open_gpu(width: u32, height: u32, fps: u32, kbps: u32, format: Codec) -> Result<(Source, MfEncoder)> {
        if let Some(why) = win_mfgpu::off_reason() {
            bail!("{why}");
        }
        // 会议里共享应用：要在内存里的画面上涂黑别的地方，画面不能只留在显卡上
        if !crate::displays::capture_apps().is_empty() {
            bail!("只共享应用，走读回");
        }
        // 会议合成器：图层叠在读回的内存画面上（docs/compositor.md 第 5 节）
        if crate::compose::for_thread().is_some() {
            bail!("会议合成图层，走读回");
        }
        let sub = win_mfgpu::D3dSub::new(width, height, fps)?;
        match MfEncoder::new_dev(width, height, fps, kbps, format, format == Codec::Av1, Some((&sub.mgr, sub.luid, sub.vendor))) {
            Ok(enc) => {
                log::info!("Media Foundation 显卡直送：{}，{}", sub.adapter, enc.name);
                Ok((Source::Gpu(sub), enc))
            }
            Err(e) => {
                // 编码器不认显卡画面 / 不在这块显卡上：这台机器一段时间内都不用再试
                let why = format!("没有能直接收显卡画面的编码器（{}）：{e:#}", sub.adapter);
                win_mfgpu::mark_off(&why);
                bail!("{why}")
            }
        }
    }

    /// 从显卡直送退回读回流水线（会话不能没画面）。hard：这台机器上这条路不行，之后的会话一段时间内也不再试
    fn to_readback(&mut self, why: &str, hard: bool) {
        if self.readback_at.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.readback_at = Some(Instant::now());
        log::warn!("Media Foundation 显卡直送停用，退回读回流水线：{why}");
        #[cfg(not(feature = "win7"))]
        if hard {
            win_mfgpu::mark_off(why);
        }
        #[cfg(feature = "win7")]
        let _ = hard;
        self.gpu_note = why.to_string();
        self.enc.close();
        let (w, h) = (self.enc.width, self.enc.height);
        // 先放掉显卡直送的订阅（采集线程不再为它在显卡上留画面）
        self.cap = match Source::open(w as usize, h as usize, self.fps) {
            Ok(c) => c,
            Err(e) => {
                // 编码器已经关了、采集还是显卡直送那份：保持“显卡直送”的标记，下一次编码报错时（1 秒后）再试一次退回
                log::error!("退回读回流水线时采集建不起来：{e:#}");
                return;
            }
        };
        // 从这里起已经是读回流水线：哪怕下面编码器建不起来，之后的重建、报错也不能再当成显卡直送去“退回”
        self.enc.d3d = false;
        self.last = None;
        self.pending.clear();
        self.force_key = true;
        self.need_rebuild = false;
        self.rebuilt = Instant::now();
        self.flush_left = FLUSH_FRAMES;
        self.refine_left = REFINE_FRAMES;
        self.fed = Some(0);
        self.errs = 0;
        match MfEncoder::new(w, h, self.fps, self.want_kbps, self.format) {
            Ok(e) => {
                self.enc = e;
                self.enc_kbps = self.want_kbps;
            }
            Err(e) => {
                log::warn!("退回读回流水线时编码器建不起来，稍后重试：{e:#}");
                self.need_rebuild = true;
            }
        }
    }

    /// 采集换了显卡设备（重建了桌面复制）：显卡直送整套在新设备上重建，不行就退回读回
    #[cfg(not(feature = "win7"))]
    fn reopen_gpu(&mut self) {
        self.enc.close();
        let (w, h) = (self.enc.width, self.enc.height);
        // 旧订阅先放掉，旧设备上的纹理不能再用
        self.last = None;
        match Self::open_gpu(w, h, self.fps, self.want_kbps, self.format) {
            Ok((cap, enc)) => {
                log::info!("采集换了显卡设备，显卡直送已在新设备上重建");
                self.cap = cap;
                self.enc = enc;
                self.enc_kbps = self.want_kbps;
                self.pending.clear();
                self.force_key = true;
                self.rebuilt = Instant::now();
                self.refine_left = REFINE_FRAMES;
                self.fed = Some(0);
            }
            Err(e) => self.to_readback(&format!("采集换了显卡设备，新设备上建不起显卡直送：{e:#}"), false),
        }
    }

    /// 取下一帧编码输入：显卡直送给 NV12 纹理，其余给内存里的 NV12
    fn next_pic(&mut self, wait: Duration) -> Option<Pic> {
        #[cfg(not(feature = "win7"))]
        if let Source::Gpu(s) = &mut self.cap {
            match s.next(wait) {
                win_mfgpu::Got::Frame(t) => return Some(Pic::Tex(t)),
                win_mfgpu::Got::Timeout => return None,
                win_mfgpu::Got::NewDevice => self.reopen_gpu(),
                win_mfgpu::Got::Failed(why) => self.to_readback(&why, true),
            }
            return None;
        }
        self.cap.next(wait).map(Pic::Mem)
    }

    /// 每 3 秒看一次编码器是不是瓶颈：喂一帧前平均要等它半个帧间隔以上才“要输入”、实际帧率又明显低于目标，
    /// 就把这个编码器记成“要用最快档”，重建一次（同一台机器之后的会话直接用最快档）
    fn check_bound(&mut self) {
        let (t, i0, w0) = self.bound;
        if self.enc.index < i0 || self.enc.wait_us < w0 {
            // 编码器重建过，计数从头来
            self.bound = (Instant::now(), self.enc.index, self.enc.wait_us);
            return;
        }
        let el = t.elapsed();
        if el < Duration::from_secs(3) {
            return;
        }
        self.bound = (Instant::now(), self.enc.index, self.enc.wait_us);
        let frames = (self.enc.index - i0) as f64;
        if !self.enc.hardware || frames < 10.0 || self.enc.qvs == Some(0) || std::env::var_os("SUPERDESK_MF_QVS").is_some() {
            return;
        }
        let wait_ms = (self.enc.wait_us - w0) as f64 / frames / 1000.0;
        let interval_ms = 1000.0 / self.fps.max(1) as f64;
        let real_fps = frames / el.as_secs_f64();
        if wait_ms > interval_ms * 0.5 && real_fps < self.fps as f64 * 0.85 {
            log::info!(
                "编码器跟不上帧率（{}，{}x{}，速度档 {}）：每帧要等它 {wait_ms:.1} 毫秒才收下一帧，实际 {real_fps:.1} 帧 / 目标 {} 帧。改用最快档重建",
                self.enc.name,
                self.enc.width,
                self.enc.height,
                self.enc.qvs.map_or("默认".to_string(), |q| q.to_string()),
                self.fps
            );
            FAST_ENC.lock().unwrap().insert(self.enc.name.clone());
            self.need_rebuild = true;
        }
    }

    /// 监测卡片：上次取数以来每帧平均等编码器要输入多久（毫秒）
    fn enc_wait_ms(&mut self) -> f64 {
        let (i0, w0) = self.det_seen;
        let (i, w) = (self.enc.index, self.enc.wait_us);
        self.det_seen = (i, w);
        if i <= i0 || w < w0 {
            return 0.0;
        }
        (w - w0) as f64 / (i - i0) as f64 / 1000.0
    }

    /// 当前编码器是不是已经喂过帧了（全新的编码器第一帧本来就是关键帧，不用为了要关键帧再重建）
    fn index_nonzero(&self) -> bool {
        self.enc.index > 0
    }

    pub fn new(width: u32, height: u32, fps: u32, kbps: u32, format: Codec) -> Result<Self> {
        prepare_thread();
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_LITE)
                .context("系统的视频编码组件 Media Foundation 不可用。Windows Server 要在“服务器管理器 → 功能”里安装“桌面体验”，N 版 Windows 要安装“媒体功能包”")?;
        }
        // 先试显卡直送（画面不进内存），不行再走读回（显卡画面读回内存、CPU 转 NV12）
        #[allow(unused_mut)]
        let mut gpu_note = String::new();
        #[cfg(not(feature = "win7"))]
        let gpu = match Self::open_gpu(width, height, fps, kbps, format) {
            Ok(v) => Some(v),
            Err(e) => {
                gpu_note = format!("{e:#}");
                log::info!("Media Foundation 显卡直送不可用，走读回：{gpu_note}");
                None
            }
        };
        #[cfg(feature = "win7")]
        let gpu: Option<(Source, MfEncoder)> = None;
        let (cap, enc) = match gpu {
            Some(v) => v,
            None => {
                let cap = Source::open(width as usize, height as usize, fps).context("屏幕采集启动失败")?;
                let enc = MfEncoder::new(width, height, fps, kbps, format).with_context(|| format!("视频编码器启动失败（{width}x{height}）"))?;
                (cap, enc)
            }
        };
        log::info!(
            "Windows 流水线：{width}x{height} @{fps}fps {kbps}kbps，{}编码 {}，{}",
            if enc.hardware { "硬件" } else { "软件" },
            format.label(),
            if enc.d3d { "显卡直送" } else { "读回" }
        );
        let fixed_rate = FIXED_RATE.lock().unwrap().contains(&enc.name);
        Ok(Self {
            stats: (0, 0, Instant::now()),
            enc_us: 0,
            enc_frames: 0,
            cap,
            enc,
            pending: VecDeque::new(),
            last: None,
            last_sent: Instant::now(),
            force_key: true,
            fps,
            want_kbps: kbps,
            enc_kbps: kbps,
            rebuilt: Instant::now(),
            flush_left: 0,
            fed: Some(0),
            refine_left: REFINE_FRAMES,
            refine_small: 0,
            fixed_rate,
            need_rebuild: false,
            stalls: 0,
            errs: 0,
            gpu_note,
            readback_at: None,
            format,
            bound: (Instant::now(), 0, 0),
            det_seen: (0, 0),
        })
    }
}

impl Pipeline for WinPipeline {
    fn next(&mut self, timeout: Duration) -> Option<Encoded> {
        if let Some(e) = self.pending.pop_front() {
            return Some(e);
        }
        if self.stats.2.elapsed() > Duration::from_secs(5) {
            log::debug!("5 秒内：采集 {} 帧，编码输出 {} 帧", self.stats.0, self.stats.1);
            self.stats = (0, 0, Instant::now());
        }
        // 不接受运行中改码率的编码器：码率该变了，重建一个（1 秒内刚重建过就下一帧再试）
        if self.need_rebuild {
            self.need_rebuild = false;
            if !self.rebuild() {
                self.need_rebuild = true;
            }
        }
        let legacy = self.legacy();
        // 画面刚停下来、还在“补清晰”（见下），或者老编码器手里还压着帧时，别在采集上等太久
        let wait = if self.refine_left > 0 || (legacy && (self.flush_left > 0 || self.force_key)) { timeout.min(Duration::from_millis(33)) } else { timeout };
        let (frame, idle) = match self.next_pic(wait) {
            Some(f) => {
                self.flush_left = FLUSH_FRAMES;
                self.refine_left = REFINE_FRAMES;
                self.refine_small = 0;
                (f, false)
            }
            // 画面静止时没有新帧：每 2 秒把上一帧再编一次（普通帧，很小），保持连接上有数据流动。
            // 不再强制成关键帧：固定码率下关键帧很大，线路差时每 2 秒一次大包突发得不偿失；画面真坏了对端会主动要关键帧
            None => match &self.last {
                Some(f) if legacy && self.force_key => (f.clone(), true),
                Some(f) if legacy && self.flush_left > 0 => {
                    self.flush_left -= 1;
                    (f.clone(), true)
                }
                // 补清晰：编码器是按“每帧分到多少码率”来压的，画面变化后的那一帧往往分不到多少，看起来是糊的；
                // 要靠后面的帧一点点把细节补上。可桌面一旦静止就没有后面的帧了——以前要等 2 秒才补一帧，
                // 结果停下来的画面会糊上好一阵。现在画面停下后接着把同一幅画面再编若干次（约每 33 毫秒一次），
                // 让它在一秒内变清楚；编出来的帧已经很小（说明没什么可补的了）就提前停
                Some(f) if self.refine_left > 0 && self.last_sent.elapsed() >= Duration::from_millis(30) => {
                    self.refine_left -= 1;
                    (f.clone(), true)
                }
                Some(f) if self.last_sent.elapsed() > Duration::from_secs(2) => (f.clone(), true),
                _ => return None,
            },
        };
        let key = std::mem::take(&mut self.force_key);
        // 老编码器要关键帧只能重建；刚重建过就留到下一帧再试
        if key && legacy && self.index_nonzero() && !self.rebuild() {
            self.force_key = true;
        }
        self.stats.0 += 1;
        if let Some(n) = self.fed.as_mut() {
            *n += 1;
        }
        let te = Instant::now();
        let encoded = self.enc.encode_pic(&frame, key);
        self.enc_us += te.elapsed().as_micros() as u64;
        self.enc_frames += 1;
        self.check_bound();
        if encoded.is_ok() {
            self.errs = 0;
        }
        match encoded {
            Ok(v) => {
                self.stats.1 += v.len() as u32;
                // 补清晰的帧已经小到 1.5KB 以内、连着两次：画面已经补满了，不用再编
                if idle && self.refine_left > 0 && !v.is_empty() {
                    let bytes: usize = v.iter().map(|e| e.data.len()).sum();
                    self.refine_small = if bytes < 1500 { self.refine_small + 1 } else { 0 };
                    if self.refine_small >= 2 {
                        self.refine_left = 0;
                    }
                }
                if !v.is_empty() {
                    if let Some(n) = self.fed.take() {
                        // 排障用：编码器喂进去几帧才吐第一帧，就是它带来的画面延迟
                        log::info!("编码器喂入 {n} 帧后出第一帧{}", if legacy { "（不支持低延迟模式的老编码器）" } else { "" });
                    }
                }
                self.pending.extend(v)
            }
            Err(e) if e.to_string() == STALL => {
                // 硬件编码器卡住了：马上重建（不受 1 秒间隔限制），新编码器的第一帧就是关键帧
                self.stalls += 1;
                self.check_hevc();
                log::warn!("{STALL}（{}，本会话第 {} 次），重建编码器", self.enc.name, self.stalls);
                self.rebuilt = Instant::now().checked_sub(Duration::from_secs(2)).unwrap_or(self.rebuilt);
                self.need_rebuild = true;
                if self.stalls >= 2 && self.fixed_rate {
                    self.enc.readback = format!("，不接受运行中改码率；编码器卡住过 {} 次，不再为改码率重建", self.stalls);
                }
                // 喂显卡纹理时卡住两次：换回读回流水线（这台机器以后的会话照样先试显卡直送）
                if self.enc.d3d && self.stalls >= 2 {
                    self.to_readback(&format!("喂显卡纹理时硬件编码器卡住 {} 次（{}）", self.stalls, self.enc.name), false);
                    // 这一帧是显卡纹理，读回编码器用不了：不能存成 last（之后补帧、保活会拿它去喂）
                    return self.pending.pop_front();
                }
            }
            Err(e) => {
                self.errs += 1;
                if self.errs <= 3 || self.errs % 100 == 0 {
                    log::warn!("编码失败（连续第 {} 次）：{e:#}", self.errs);
                }
                // 喂显卡纹理连着报错：这条路在这台机器上不行，退回读回流水线
                if self.errs >= 3 && self.enc.d3d {
                    self.to_readback(&format!("喂显卡纹理编码连续报错（{}）：{e:#}", self.enc.name), true);
                    return self.pending.pop_front();
                }
                // 连着坏 3 帧：编码器多半已经坏了，重建一个（1 秒内最多一次）
                if self.errs >= 3 && !self.enc.closed {
                    self.stalls += 1;
                    self.check_hevc();
                    log::warn!("编码器连续报错，重建（本会话第 {} 次）", self.stalls);
                    self.need_rebuild = true;
                    self.errs = 0;
                }
            }
        }
        self.last_sent = Instant::now();
        if !idle {
            self.last = Some(frame);
        }
        self.pending.pop_front()
    }
    fn force_keyframe(&mut self) {
        self.force_key = true;
        // 关键帧出来往往是糊的（刚连上时尤其明显）：后面接着补清晰
        self.refine_left = REFINE_FRAMES;
        self.refine_small = 0;
        // 画面静止时立刻用上一帧出关键帧，不等下一次画面变化
        // 老编码器：留给 next() 去重建编码器
        if !self.legacy() && self.last_sent.elapsed() > Duration::from_millis(100) {
            if let Some(f) = self.last.clone() {
                self.force_key = false;
                match self.enc.encode_pic(&f, true) {
                    Ok(v) => self.pending.extend(v),
                    Err(e) if e.to_string() == STALL => {
                        self.stalls += 1;
                        self.check_hevc();
                        log::warn!("{STALL}（{}，本会话第 {} 次），重建编码器", self.enc.name, self.stalls);
                        self.rebuilt = Instant::now().checked_sub(Duration::from_secs(2)).unwrap_or(self.rebuilt);
                        self.need_rebuild = true;
                    }
                    Err(_) => {}
                }
                self.last_sent = Instant::now();
            }
        }
    }
    fn size(&self) -> (u32, u32) {
        (self.enc.width, self.enc.height)
    }
    fn hardware(&self) -> bool {
        self.enc.hardware
    }
    fn detail(&mut self) -> String {
        let enc = if self.enc_frames > 0 { self.enc_us as f64 / self.enc_frames as f64 / 1000.0 } else { 0.0 };
        (self.enc_us, self.enc_frames) = (0, 0);
        let ew = self.enc_wait_ms();
        let enc_wait = if self.enc.events.is_some() { format!("（其中等编码器要输入{ew:.1}）") } else { String::new() };
        match &mut self.cap {
            Source::Dda(c) => {
                let n = c.timed_frames.max(1) as f64 * 1000.0;
                let t = c.timing.map(|v| v as f64 / n);
                (c.timing, c.timed_frames) = ([0; 3], 0);
                let (wait, read) = *c.hub.read_ms.lock().unwrap();
                format!(
                    "{}{}｜读回流水线｜采集：等桌面{wait:.1}{} 读回{read:.1}｜本会话：限速{:.1} 等画面{:.1} 转换{:.1} 编码{enc:.1}{enc_wait} 毫秒{}{}",
                    self.enc.name, self.enc.readback, c.hub.cap_note.lock().unwrap(),
                    t[0], t[1], t[2],
                    {
                        let h = c.hub.hdr.lock().unwrap();
                        if h.is_empty() { String::new() } else { format!(" · {h}") }
                    },
                    if self.gpu_note.is_empty() { String::new() } else { format!(" · 没走显卡直送：{}", self.gpu_note) }
                )
            }
            #[cfg(not(feature = "win7"))]
            Source::Gpu(s) => {
                let n = s.timed_frames.max(1) as f64 * 1000.0;
                let t = s.timing.map(|v| v as f64 / n);
                (s.timing, s.timed_frames) = ([0; 3], 0);
                let (wait, read) = *s.hub.read_ms.lock().unwrap();
                let hdr = s.hub.hdr.lock().unwrap().clone();
                format!(
                    "{}{}｜显卡直送（{}）｜采集：等桌面{wait:.1}{} 显卡拷贝{read:.1}｜本会话：限速{:.1} 等画面{:.1} {}{:.1} 编码{enc:.1}{enc_wait} 毫秒{}",
                    self.enc.name, self.enc.readback, s.adapter, s.hub.cap_note.lock().unwrap(),
                    t[0], t[1], s.how, t[2],
                    if hdr.is_empty() { String::new() } else { format!(" · {hdr}") }
                )
            }
            #[cfg(not(feature = "win7"))]
            Source::Wgc(_) => format!("WGC 采集 · 编码{enc:.1} 毫秒"),
        }
    }
    fn set_bitrate(&mut self, kbps: u32) {
        self.want_kbps = kbps;
        if self.fixed_rate {
            // 这个编码器不接受运行中改码率（实测 Intel 核显的编码器就是这样：设了新码率，读回来还是创建时的值，
            // 画面一直按最低档出，很糊）。只能按新码率重建编码器。重建会出一个关键帧，所以攒够了再做：
            // 往上要涨一半以上、往下降三成以上，并且离上次重建至少 4 秒
            let up = kbps > self.enc_kbps && (kbps - self.enc_kbps) * 2 >= self.enc_kbps;
            let down = kbps < self.enc_kbps && (self.enc_kbps - kbps) * 10 >= self.enc_kbps * 3;
            if (up || down) && self.stalls < 2 && self.rebuilt.elapsed() > Duration::from_secs(4) {
                self.need_rebuild = true;
            }
        } else if let Some(c) = &self.enc.codec {
            set_codec(c, &CODECAPI_AVEncCommonMeanBitRate, kbps.saturating_mul(1000));
            if let Some(got) = get_codec(c, &CODECAPI_AVEncCommonMeanBitRate) {
                let got_k = got / 1000;
                self.enc.readback = format!("，目标码率读回 {got_k}k");
                if got_k.abs_diff(kbps) * 10 > kbps {
                    log::warn!("编码器不接受运行中改码率：要 {kbps}k，读回来是 {got_k}k（{}）。以后改码率改成重建编码器", self.enc.name);
                    self.fixed_rate = true;
                    FIXED_RATE.lock().unwrap().insert(self.enc.name.clone());
                    self.enc.readback = "，不接受运行中改码率，按需重建".into();
                    if self.rebuilt.elapsed() > Duration::from_secs(2) {
                        self.need_rebuild = true;
                    }
                }
            }
        } else if kbps.abs_diff(self.enc_kbps) * 10 > self.enc_kbps * 3 && self.rebuilt.elapsed() > Duration::from_secs(10) {
            // 老编码器改码率只能重建：变化超过三成、且离上次重建超过 10 秒才做，免得频繁出关键帧
            self.force_key = true;
        }
    }
}

// ---------------- 兜底：内置的 OpenH264 软件编码 ----------------
//
// 系统里根本没有 Media Foundation（没装“桌面体验”的 Windows Server、N 版和精简版系统）时用。
// 采集和上面共用同一套，只是编码换成程序自带的软件编码器。纯 CPU 编码，分辨率限制在 1080p 以内。

#[cfg(feature = "soft-h264")]
pub struct SoftWinPipeline {
    cap: Source,
    enc: openh264::encoder::Encoder,
    size: (u32, u32),
    fps: u32,
    want_kbps: u32,
    enc_kbps: u32,
    rebuilt: Instant,
    i420: Vec<u8>,
    last: Option<Vec<u8>>,
    last_sent: Instant,
    force_key: bool,
    enc_us: u64,
    enc_frames: u32,
    /// 画面停下后还要“补清晰”几帧（道理同上面的 WinPipeline）
    refine_left: u32,
}

#[cfg(feature = "soft-h264")]
impl SoftWinPipeline {
    fn encoder(width: u32, height: u32, fps: u32, kbps: u32) -> Result<openh264::encoder::Encoder> {
        use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, UsageType};
        let _ = (width, height); // 尺寸由第一帧决定
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4) as u16;
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(kbps.saturating_mul(1000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .skip_frames(true)
            // 每 10 秒一个关键帧兜底；画面坏了对端会主动要
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps.max(1) * 10))
            .num_threads(threads);
        Ok(Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)?)
    }

    pub fn new(width: u32, height: u32, fps: u32, kbps: u32) -> Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = windows::Win32::Media::timeBeginPeriod(1);
            #[cfg(not(feature = "win7"))]
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            #[cfg(feature = "win7")]
            let _ = windows::Win32::UI::WindowsAndMessaging::SetProcessDPIAware();
        }
        let cap = Source::open(width as usize, height as usize, fps).context("屏幕采集启动失败")?;
        let enc = Self::encoder(width, height, fps, kbps).context("内置的软件编码器启动失败")?;
        log::info!("Windows 流水线：{width}x{height} @{fps}fps {kbps}kbps，内置 OpenH264 软件编码（系统没有可用的编码器）");
        Ok(Self {
            cap,
            enc,
            size: (width, height),
            fps,
            want_kbps: kbps,
            enc_kbps: kbps,
            rebuilt: Instant::now(),
            i420: Vec::new(),
            last: None,
            last_sent: Instant::now(),
            force_key: true,
            enc_us: 0,
            enc_frames: 0,
            refine_left: 8,
        })
    }

    fn encode(&mut self, nv12: &[u8], key: bool) -> Option<Encoded> {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let (ys, cs) = (w * h, (w / 2) * (h / 2));
        if nv12.len() < ys + 2 * cs {
            return None;
        }
        // 采集给的是 NV12（色度两个分量交错存放），这个编码器要 I420（分开存放）
        self.i420.resize(ys + 2 * cs, 0);
        self.i420[..ys].copy_from_slice(&nv12[..ys]);
        let (u, v) = self.i420[ys..].split_at_mut(cs);
        for (i, uv) in nv12[ys..ys + 2 * cs].chunks_exact(2).enumerate() {
            u[i] = uv[0];
            v[i] = uv[1];
        }
        if key {
            self.enc.force_intra_frame();
        }
        let src = openh264::formats::YUVSlices::new((&self.i420[..ys], &self.i420[ys..ys + cs], &self.i420[ys + cs..]), (w, h), (w, w / 2, w / 2));
        let t = Instant::now();
        let out = self.enc.encode(&src).map(|b| b.to_vec());
        self.enc_us += t.elapsed().as_micros() as u64;
        self.enc_frames += 1;
        match out {
            // 码率控制决定跳过这一帧时是空的
            Ok(data) if !data.is_empty() => Some(Encoded { key: has_sps(&data), data }),
            Ok(_) => None,
            Err(e) => {
                log::warn!("编码失败：{e:#}");
                None
            }
        }
    }
}

#[cfg(feature = "soft-h264")]
impl Pipeline for SoftWinPipeline {
    fn next(&mut self, timeout: Duration) -> Option<Encoded> {
        // 码率变了三成以上：这个编码器改码率要重建（10 秒内最多一次，重建后第一帧是关键帧）
        if self.want_kbps.abs_diff(self.enc_kbps) * 10 > self.enc_kbps * 3 && self.rebuilt.elapsed() > Duration::from_secs(10) {
            self.rebuilt = Instant::now();
            if let Ok(e) = Self::encoder(self.size.0, self.size.1, self.fps, self.want_kbps) {
                self.enc = e;
                self.enc_kbps = self.want_kbps;
            }
        }
        let wait = if self.refine_left > 0 { timeout.min(Duration::from_millis(60)) } else { timeout };
        let (frame, idle) = match self.cap.next(wait) {
            Some(f) => {
                self.refine_left = 8;
                (f, false)
            }
            None => match &self.last {
                Some(f) if self.force_key || self.last_sent.elapsed() > Duration::from_secs(2) => (f.clone(), true),
                // 画面停下后接着把同一幅画面再编几次，让它尽快变清楚（纯 CPU 编码，只补 8 帧）
                Some(f) if self.refine_left > 0 && self.last_sent.elapsed() >= Duration::from_millis(55) => {
                    self.refine_left -= 1;
                    (f.clone(), true)
                }
                _ => return None,
            },
        };
        let key = std::mem::take(&mut self.force_key);
        let out = self.encode(&frame, key);
        self.last_sent = Instant::now();
        if !idle {
            self.last = Some(frame);
        }
        out
    }
    fn force_keyframe(&mut self) {
        self.force_key = true;
        self.refine_left = 8;
    }
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn hardware(&self) -> bool {
        false
    }
    fn set_bitrate(&mut self, kbps: u32) {
        self.want_kbps = kbps;
    }
    fn detail(&mut self) -> String {
        let enc = if self.enc_frames > 0 { self.enc_us as f64 / self.enc_frames as f64 / 1000.0 } else { 0.0 };
        (self.enc_us, self.enc_frames) = (0, 0);
        let hdr = match &self.cap {
            Source::Dda(c) => c.hub.hdr.lock().unwrap().clone(),
            #[cfg(not(feature = "win7"))]
            Source::Wgc(_) | Source::Gpu(_) => String::new(),
        };
        format!("内置软件编码 OpenH264 · 编码{enc:.1} 毫秒{}", if hdr.is_empty() { String::new() } else { format!(" · {hdr}") })
    }
}

impl Drop for WinPipeline {
    fn drop(&mut self) {
        #[cfg(not(feature = "win7"))]
        if let Source::Wgc(c) = &self.cap {
            let _ = c.pool.Close();
        }
        // 先关编码器再关 Media Foundation：以前字段在 MFShutdown 之后才析构，关一个已经卸掉的编码器偶发崩溃
        self.enc.close();
        unsafe {
            let _ = MFShutdown();
        }
    }
}
