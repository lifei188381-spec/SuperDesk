//! 用 Windows.Graphics.Capture 取整块显示器的画面，画面留在显卡上（不读回）。
//! 给共享采集线程在“桌面复制只交出一半的帧”时替换桌面复制用（见 DdaCapture::wgc_next），也给 --capture-test 测速。
//! 和兼容用的 WgcCapture 不同：用调用方给的 D3D 设备（就是桌面复制那个，显卡直编 / 直送的会话照样共用），
//! 不画黄框，24H2 起把最小出帧间隔设成 1 毫秒（默认会被系统按刷新率之外的节奏限住）。
use super::*;
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::Direct3D11CaptureFrame;
use windows::Graphics::SizeInt32;

pub(super) struct WgcFast {
    winrt: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    /// 设置各项开关的结果（给日志 / 自检看）
    pub note: String,
}

impl WgcFast {
    /// cursor：画面里带不带系统指针
    pub fn new(device: &ID3D11Device, monitor: windows::Win32::Graphics::Gdi::HMONITOR, cursor: bool) -> Result<Self> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            bail!("系统不支持 Windows.Graphics.Capture");
        }
        let dxgi: IDXGIDevice = device.cast()?;
        let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor) }.context("按显示器建采集项")?;
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        let mut note = Vec::new();
        if session.SetIsBorderRequired(false).is_err() {
            note.push("黄框关不掉");
        }
        if session.SetIsCursorCaptureEnabled(cursor).is_err() {
            note.push("指针开关不支持");
        }
        // 1 毫秒（单位 100 纳秒）：24H2 起才有这个开关
        if session.SetMinUpdateInterval(TimeSpan { Duration: 10_000 }).is_err() {
            note.push("最小出帧间隔设不了（24H2 之前的系统）");
        }
        session.StartCapture().context("开始采集")?;
        Ok(Self { winrt, pool, session, size, note: if note.is_empty() { "各项开关都已设好".into() } else { note.join("，") } })
    }

    pub fn set_cursor(&self, on: bool) {
        let _ = self.session.SetIsCursorCaptureEnabled(on);
    }

    /// 取一帧（没有新帧返回 None）。画面尺寸变了顺手重建帧池
    pub fn try_frame(&mut self) -> Option<(Direct3D11CaptureFrame, ID3D11Texture2D)> {
        let f = self.pool.TryGetNextFrame().ok()?;
        if let Ok(cs) = f.ContentSize() {
            if cs.Width != self.size.Width || cs.Height != self.size.Height {
                self.size = cs;
                let _ = self.pool.Recreate(&self.winrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, cs);
            }
        }
        let tex = f.Surface().ok()?.cast::<IDirect3DDxgiInterfaceAccess>().ok().and_then(|a| unsafe { a.GetInterface::<ID3D11Texture2D>() }.ok());
        match tex {
            Some(t) => Some((f, t)),
            None => {
                let _ = f.Close();
                None
            }
        }
    }
}

impl Drop for WgcFast {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// “桌面复制只交出一半的帧”的判定：每 3 秒一个窗口，统计带新画面的帧数和系统累计的桌面更新次数
#[derive(Default)]
pub(super) struct HalfDetect {
    start: Option<Instant>,
    fresh: u32,
    updates: u64,
    /// 连着几个窗口都判定为“只拿到一半”
    strikes: u32,
}

/// 本进程里已经判定过“这台机器桌面复制只交一半帧”：之后重建采集直接改用 WGC，不用再等几秒判定
pub(super) static WGC_PREFER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 环境变量 SUPERDESK_WGC：0 = 从不自动改用 WGC，1 = 一开始就用（对比测试用）；不设 = 按实测判定
pub(super) fn wgc_env() -> Option<bool> {
    match std::env::var("SUPERDESK_WGC").ok()?.trim() {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

impl HalfDetect {
    /// 记一帧带新画面的帧（accumulated = 这一帧里系统累计的桌面更新次数）。
    /// target_fps：会话要的帧率。返回 Some(说明) = 该改用 WGC 了
    pub fn feed(&mut self, accumulated: u32, target_fps: f64) -> Option<String> {
        match wgc_env() {
            Some(false) => return None,
            Some(true) => return Some("环境变量 SUPERDESK_WGC=1".into()),
            None => {}
        }
        if WGC_PREFER.load(Ordering::Relaxed) {
            return Some("本进程之前已判定桌面复制只交一半帧".into());
        }
        let now = Instant::now();
        let start = *self.start.get_or_insert(now);
        self.fresh += 1;
        self.updates += accumulated.max(1) as u64;
        let el = (now - start).as_secs_f64();
        if el < 3.0 {
            return None;
        }
        let (fresh, upd) = (self.fresh as f64 / el, self.updates as f64 / el);
        (self.start, self.fresh, self.updates) = (Some(now), 0, 0);
        // 桌面在快速变化（每秒 40 次以上），我们只拿到其中六成以下，而且明显低于会话要的帧率（不是被限速限住的）
        let half = upd >= 40.0 && fresh < upd * 0.65 && fresh < target_fps * 0.8;
        self.strikes = if half { self.strikes + 1 } else { 0 };
        (self.strikes >= 2).then(|| format!("桌面每秒更新 {upd:.1} 次，桌面复制只交出 {fresh:.1} 帧（目标 {target_fps:.0} 帧），连续 2 个 3 秒窗口"))
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
