//! 多显示器：枚举本机所有显示器、记住每个会话选的是哪一块、把控制端的坐标换算到那块屏幕上。
//!
//! 坐标约定（`Display` 里的 x / y / width / height，叫“输入坐标”）：
//! - Windows：虚拟桌面上的物理像素（进程声明了按显示器感知 DPI，多块屏缩放比例不同也不会被系统换算）。
//!   主屏左上角是 (0,0)，别的屏可能在负坐标上
//! - macOS：全局坐标系里的“点”（高分屏上 1 点 = 2 像素），主屏左上角是 (0,0)，和鼠标事件用的是同一套
//!
//! 显示器的编号（`id`）：Windows 是设备名（如 `\\.\DISPLAY1`，和 DXGI 输出的设备名一致），
//! macOS 是 CGDirectDisplayID 的十进制字符串（和 ScreenCaptureKit 的 display_id 一致）。
//! 空字符串表示“主显示器”。
//!
//! 采集用的“当前目标”是按线程记的（`set_capture_target`）：视频线程在建流水线之前设好，
//! 流水线内部（`capture::native_size()`、各平台采集源）都按它来，这样不用改流水线的接口。
use serde_json::{json, Value};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    pub id: String,
    /// 给人看的名字（显示器型号；取不到时是“显示器 N”）
    pub name: String,
    pub primary: bool,
    /// 在输入坐标系里的位置和大小（见文件头）
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// 真实像素尺寸
    pub pw: u32,
    pub ph: u32,
    /// 缩放比例（Windows：DPI / 96；macOS：像素 / 点）
    pub scale: f64,
    /// 平台句柄：Windows 是 HMONITOR，macOS 是 CGDirectDisplayID
    #[allow(dead_code)]
    pub handle: isize,
}

impl Display {
    /// 控制端给的 0–1 相对坐标 → 输入坐标系里的绝对坐标
    pub fn map_point(&self, nx: f64, ny: f64) -> (i32, i32) {
        let x = self.x + nx.clamp(0.0, 1.0) * (self.width - 1.0).max(0.0);
        let y = self.y + ny.clamp(0.0, 1.0) * (self.height - 1.0).max(0.0);
        (x.round() as i32, y.round() as i32)
    }

    /// 输入坐标系里的一点是否落在这块屏幕上
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "name": self.name, "primary": self.primary,
            "w": self.pw, "h": self.ph,
            "x": self.x, "y": self.y, "lw": self.width, "lh": self.height,
            "scale": (self.scale * 100.0).round() / 100.0,
        })
    }
}

/// 所有在用的显示器（主屏排第一，其余按从左到右、从上到下）。读不到时给一块默认的
pub fn list() -> Vec<Display> {
    // 鼠标每动一下都要查当前屏幕的位置：缓存半秒，插拔显示器半秒内就能反映出来
    static CACHE: Mutex<Option<(Instant, Vec<Display>)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap();
    if let Some((at, v)) = c.as_ref() {
        if at.elapsed() < Duration::from_millis(500) {
            return v.clone();
        }
    }
    let mut v = imp::enumerate();
    sort(&mut v);
    if v.is_empty() {
        v.push(Display {
            id: String::new(),
            name: "显示器".into(),
            primary: true,
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            pw: 1920,
            ph: 1080,
            scale: 1.0,
            handle: 0,
        });
    }
    *c = Some((Instant::now(), v.clone()));
    v
}

fn sort(v: &mut [Display]) {
    v.sort_by(|a, b| b.primary.cmp(&a.primary).then(a.x.total_cmp(&b.x)).then(a.y.total_cmp(&b.y)));
}

/// 按编号找显示器；空编号或找不到（屏幕被拔掉了）时给主显示器
pub fn find(id: &str) -> Display {
    resolve(&list(), id)
}

fn resolve(all: &[Display], id: &str) -> Display {
    all.iter().find(|d| !id.is_empty() && d.id == id).or_else(|| all.iter().find(|d| d.primary)).or(all.first()).cloned().unwrap()
}

/// 显示器有没有这个编号
pub fn exists(id: &str) -> bool {
    list().iter().any(|d| d.id == id)
}

/// 显示器布局的指纹：插拔屏幕、改分辨率、改排列后会变
pub fn signature() -> String {
    list().iter().map(|d| format!("{}@{},{},{}x{},{}", d.id, d.x, d.y, d.pw, d.ph, d.primary)).collect::<Vec<_>>().join(";")
}

// ---------------- 每个会话选的屏幕 ----------------

/// 一个会话当前选中的显示器。输入、指针、视频三处共用；`gen` 每切一次加一
#[derive(Clone, Default)]
pub struct Selection(Arc<(Mutex<String>, AtomicU32)>);

impl Selection {
    pub fn id(&self) -> String {
        self.0 .0.lock().unwrap().clone()
    }
    pub fn set(&self, id: &str) {
        let mut cur = self.0 .0.lock().unwrap();
        if *cur != id {
            *cur = id.to_string();
            self.0 .1.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub fn generation(&self) -> u32 {
        self.0 .1.load(Ordering::Relaxed)
    }
    /// 选中的那块屏幕（被拔掉了就是主屏）
    pub fn display(&self) -> Display {
        find(&self.id())
    }
}

/// 发给控制端的显示器列表
pub fn info_json(sel: &Selection) -> Value {
    let all = list();
    let cur = resolve(&all, &sel.id()).id;
    json!({ "displays": all.iter().map(|d| d.to_json()).collect::<Vec<_>>(), "cur": cur })
}

// ---------------- 采集目标（按线程） ----------------

thread_local! {
    static TARGET: RefCell<String> = const { RefCell::new(String::new()) };
    static APPS: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    static NO_SELF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 本线程之后建立的采集不要本程序自己的窗口（会议里共享整块屏时不把会议窗口自己拍进去，见 meet.rs）。
/// 只有 macOS 在这里排除；Windows 由会议窗口自己设“不进截屏”（ui.rs）
#[cfg_attr(not(feature = "ui"), allow(dead_code))]
pub fn set_capture_no_self(on: bool) {
    NO_SELF.with(|c| c.set(on));
}
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn capture_no_self() -> bool {
    NO_SELF.with(|c| c.get())
}

/// 设定本线程之后建立的采集流水线只采哪几个应用（进程号；空 = 整块屏）。会议里“共享应用”用，见 sharepick.rs
#[cfg_attr(not(feature = "ui"), allow(dead_code))]
pub fn set_capture_apps(pids: &[i32]) {
    APPS.with(|t| *t.borrow_mut() = pids.to_vec());
}

/// 本线程要只采的应用（空 = 整块屏）
pub fn capture_apps() -> Vec<i32> {
    APPS.with(|t| t.borrow().clone())
}

/// 设定本线程之后建立的采集流水线采哪块屏幕（空 = 主屏）
pub fn set_capture_target(id: &str) {
    TARGET.with(|t| *t.borrow_mut() = id.to_string());
}

/// 本线程的采集目标（没设过、或那块屏幕已经不在了，就是主屏）
pub fn capture_target() -> Display {
    find(&TARGET.with(|t| t.borrow().clone()))
}

// ---------------- 鼠标 ----------------

/// 鼠标落点核对（见 Windows 实现里的说明）；别的平台什么都不做
pub fn check_landing() {
    #[cfg(windows)]
    imp::check_landing();
}

/// 把鼠标移到输入坐标系里的绝对位置。Windows 自己发（enigo 的绝对移动只认主屏），
/// 返回 false 表示这个平台交给调用方用 enigo 移
#[cfg_attr(target_os = "macos", allow(dead_code))] // Mac 上移动鼠标走 input.rs 里自己的实现
pub fn move_mouse_abs(x: i32, y: i32) -> bool {
    #[cfg(windows)]
    {
        imp::move_mouse_abs(x, y);
        true
    }
    #[cfg(not(windows))]
    {
        let _ = (x, y);
        false
    }
}

/// 系统鼠标指针现在在输入坐标系里的哪里
pub fn cursor_pos() -> Option<(f64, f64)> {
    imp::cursor_pos()
}

/// 这块屏幕现在的刷新率（Hz，取整）。取不到返回 0。
/// 屏幕采集每秒最多出这么多帧：控制端选了 120 帧、屏幕只有 60Hz 时，告诉对方是屏幕限住了，而不是码率
pub fn refresh_hz(d: &Display) -> u32 {
    imp::refresh_hz(d.handle)
}

// ---------------- Windows ----------------

#[cfg(windows)]
mod imp {
    use super::Display;
    use windows::core::{BOOL, PCWSTR};
    use windows::Win32::Foundation::{LPARAM, POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, HDC,
        HMONITOR, MONITORINFO, MONITORINFOEXW,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };

    /// 声明本进程按显示器的真实像素工作（和视频流水线里做的是同一个声明，重复做无害）。
    /// 不声明的话，开了缩放的屏幕上拿到的位置和尺寸都是被系统换算过的，多屏缩放不同时坐标就对不上
    pub fn ensure_dpi_aware() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| unsafe {
            #[cfg(not(feature = "win7"))]
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            #[cfg(feature = "win7")]
            let _ = windows::Win32::UI::WindowsAndMessaging::SetProcessDPIAware();
        });
    }

    fn wstr(s: &[u16]) -> String {
        String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())])
    }

    unsafe extern "system" fn on_monitor(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<HMONITOR>);
        out.push(m);
        true.into()
    }

    fn dpi_scale(_m: HMONITOR) -> f64 {
        // 按显示器取 DPI 的接口 Windows 8.1 才有；Windows 7 版所有屏幕共用一个系统 DPI
        #[cfg(not(feature = "win7"))]
        unsafe {
            use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
            let (mut x, mut y) = (0u32, 0u32);
            if GetDpiForMonitor(_m, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_ok() && x > 0 {
                return x as f64 / 96.0;
            }
        }
        #[cfg(feature = "win7")]
        unsafe {
            use windows::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX};
            let dc = GetDC(None);
            let d = GetDeviceCaps(Some(dc), LOGPIXELSX);
            ReleaseDC(None, dc);
            if d > 0 {
                return d as f64 / 96.0;
            }
        }
        1.0
    }

    pub fn enumerate() -> Vec<Display> {
        ensure_dpi_aware();
        let mut mons: Vec<HMONITOR> = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(on_monitor), LPARAM(&mut mons as *mut _ as isize));
        }
        let mut out = Vec::new();
        for (i, m) in mons.into_iter().enumerate() {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !unsafe { GetMonitorInfoW(m, &mut mi as *mut _ as *mut MONITORINFO) }.as_bool() {
                continue;
            }
            let r = mi.monitorInfo.rcMonitor;
            let id = wstr(&mi.szDevice);
            let (mut pw, mut ph) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            // 真实像素以显示设置为准（万一 DPI 声明没生效，上面的矩形是被换算过的）
            let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            if unsafe { EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() && dm.dmPelsWidth > 0 {
                (pw, ph) = (dm.dmPelsWidth, dm.dmPelsHeight);
            }
            // 显示器型号：设备名下面挂着的第一个监视器的描述（多半是“通用即插即用监视器”或真实型号）
            let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            let name = if unsafe { EnumDisplayDevicesW(PCWSTR(mi.szDevice.as_ptr()), 0, &mut dd, 0) }.as_bool() {
                wstr(&dd.DeviceString)
            } else {
                String::new()
            };
            out.push(Display {
                name: if name.is_empty() || name.contains("Generic") || name.contains("通用") { format!("显示器 {}", i + 1) } else { name },
                id,
                primary: mi.monitorInfo.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
                x: r.left as f64,
                y: r.top as f64,
                width: (r.right - r.left) as f64,
                height: (r.bottom - r.top) as f64,
                pw,
                ph,
                scale: dpi_scale(m),
                handle: m.0 as isize,
            });
        }
        out
    }

    /// 用“整个虚拟桌面”的归一化坐标发绝对移动，任何一块屏幕都能到
    pub fn move_mouse_abs(x: i32, y: i32) {
        ensure_dpi_aware();
        unsafe {
            let (vx, vy) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
            let (vw, vh) = (GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2), GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2));
            let (nx, ny) = super::normalize_virtual(x, y, vx, vy, vw, vh);
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT { dx: nx, dy: ny, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, time: 0, dwExtraInfo: 0 },
                },
            };
            crate::vdisplay::note_remote_input();
            if SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 0 {
                log::debug!("移动鼠标失败");
            }
        }
        *LAST_ABS.lock().unwrap() = Some((x, y, std::time::Instant::now()));
    }

    /// 最近一次绝对移动的目标（虚拟桌面像素）和时间：盯指针的线程拿它核对指针实际落在哪
    static LAST_ABS: std::sync::Mutex<Option<(i32, i32, std::time::Instant)>> = std::sync::Mutex::new(None);

    /// 落点核对：鼠标停下 80 毫秒后看指针实际在哪，和发出去的目标差了 3 个像素以上就记一条告警（20 秒最多一条），
    /// 带上换算用到的全部数字。起因：虚拟屏 2560×1440、缩放 125% 时点不准，1920×1080、100% 时正常，
    /// 代码上两边的换算看着都自洽，靠这条数据定位到底差在哪一步。盯指针的线程每 30 毫秒调一次
    pub fn check_landing() {
        static WARNED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let (x, y) = {
            let mut last = LAST_ABS.lock().unwrap();
            match *last {
                Some((x, y, at)) if at.elapsed() >= std::time::Duration::from_millis(80) => {
                    *last = None;
                    if at.elapsed() > std::time::Duration::from_secs(1) {
                        return;
                    }
                    (x, y)
                }
                _ => return,
            }
        };
        let mut p = POINT::default();
        if unsafe { GetCursorPos(&mut p) }.is_err() || ((p.x - x).abs() <= 3 && (p.y - y).abs() <= 3) {
            return;
        }
        let mut w = WARNED.lock().unwrap();
        if w.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(20)) {
            return;
        }
        *w = Some(std::time::Instant::now());
        drop(w);
        unsafe {
            let virt = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
            #[cfg(not(feature = "win7"))]
            let aware = {
                use windows::Win32::UI::HiDpi::{GetAwarenessFromDpiAwarenessContext, GetThreadDpiAwarenessContext};
                GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()).0
            };
            #[cfg(feature = "win7")]
            let aware = -1;
            let mut clip = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClipCursor(&mut clip);
            let shown: Vec<String> = super::list()
                .iter()
                .map(|d| format!("{} {},{} {}x{} 实际像素 {}x{} 缩放 {}", d.id, d.x, d.y, d.width, d.height, d.pw, d.ph, d.scale))
                .collect();
            log::warn!(
                "鼠标落点不对：要到 ({x},{y})，实际在 ({},{})；虚拟桌面 {:?}，DPI 感知 {aware}，指针限制区 {},{}-{},{}；屏幕 {}",
                p.x, p.y, virt, clip.left, clip.top, clip.right, clip.bottom, shown.join("；")
            );
        }
    }

    pub fn cursor_pos() -> Option<(f64, f64)> {
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p) }.ok()?;
        Some((p.x as f64, p.y as f64))
    }

    pub fn refresh_hz(handle: isize) -> u32 {
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !unsafe { GetMonitorInfoW(HMONITOR(handle as _), &mut mi as *mut _ as *mut MONITORINFO) }.as_bool() {
            return 0;
        }
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !unsafe { EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
            return 0;
        }
        // 0 和 1 表示“硬件默认”，等于不知道
        if dm.dmDisplayFrequency > 1 { dm.dmDisplayFrequency } else { 0 }
    }
}

/// 虚拟桌面上的像素坐标 → SendInput 要的 0–65535 归一化坐标（带 VIRTUALDESK 标志时以整个虚拟桌面为准）
#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_virtual(x: i32, y: i32, vx: i32, vy: i32, vw: i32, vh: i32) -> (i32, i32) {
    let f = |p: i32, o: i32, s: i32| -> i32 {
        let rel = (p - o).clamp(0, s - 1) as i64;
        // 和系统的换算规则对齐：像素 i 对应 i*65535/(s-1)，四舍五入
        ((rel * 65535 + (s as i64 - 1) / 2) / (s as i64 - 1)) as i32
    };
    (f(x, vx, vw), f(y, vy, vh))
}

// ---------------- macOS ----------------

#[cfg(target_os = "macos")]
mod imp {
    use super::Display;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGSize {
        w: f64,
        h: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGRect {
        o: CGPoint,
        s: CGSize,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGDisplayMirrorsDisplay(display: u32) -> u32;
        fn CGDisplayIsBuiltin(display: u32) -> u32;
        fn CGDisplayCopyDisplayMode(display: u32) -> *mut std::ffi::c_void;
        fn CGDisplayModeGetPixelWidth(mode: *mut std::ffi::c_void) -> usize;
        fn CGDisplayModeGetPixelHeight(mode: *mut std::ffi::c_void) -> usize;
        fn CGDisplayModeRelease(mode: *mut std::ffi::c_void);
        fn CGDisplayModeGetRefreshRate(mode: *mut std::ffi::c_void) -> f64;
        fn CGEventCreate(source: *const std::ffi::c_void) -> *mut std::ffi::c_void;
        fn CGEventGetLocation(event: *mut std::ffi::c_void) -> CGPoint;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const std::ffi::c_void);
    }

    pub fn enumerate() -> Vec<Display> {
        let mut ids = [0u32; 32];
        let mut n = 0u32;
        if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) } != 0 {
            return Vec::new();
        }
        let main = unsafe { CGMainDisplayID() };
        let mut out = Vec::new();
        let mut ext = 0;
        for &id in &ids[..n as usize] {
            // 镜像的屏幕和它镜像的那块是同一幅画面，只列一次
            if unsafe { CGDisplayMirrorsDisplay(id) } != 0 {
                continue;
            }
            let b = unsafe { CGDisplayBounds(id) };
            let (mut pw, mut ph) = (b.s.w as u32, b.s.h as u32);
            unsafe {
                let mode = CGDisplayCopyDisplayMode(id);
                if !mode.is_null() {
                    (pw, ph) = (CGDisplayModeGetPixelWidth(mode) as u32, CGDisplayModeGetPixelHeight(mode) as u32);
                    CGDisplayModeRelease(mode);
                } else if let Some(p) = crate::vdisplay::virt_pixels(id, (b.s.w, b.s.h)) {
                    // 程序启动后才建的虚拟屏，本进程查不到它的模式：不能拿点数当像素（2 倍屏会按一半分辨率采集，画面糊）
                    (pw, ph) = p;
                }
            }
            let builtin = unsafe { CGDisplayIsBuiltin(id) } != 0;
            let name = if builtin {
                "内建显示器".to_string()
            } else {
                ext += 1;
                format!("外接显示器 {ext}")
            };
            out.push(Display {
                id: id.to_string(),
                name,
                primary: id == main,
                x: b.o.x,
                y: b.o.y,
                width: b.s.w,
                height: b.s.h,
                pw,
                ph,
                scale: if b.s.w > 0.0 { pw as f64 / b.s.w } else { 1.0 },
                handle: id as isize,
            });
        }
        out
    }

    pub fn cursor_pos() -> Option<(f64, f64)> {
        unsafe {
            let ev = CGEventCreate(std::ptr::null());
            if ev.is_null() {
                return None;
            }
            let p = CGEventGetLocation(ev);
            CFRelease(ev);
            Some((p.x, p.y))
        }
    }

    pub fn refresh_hz(handle: isize) -> u32 {
        unsafe {
            let mode = CGDisplayCopyDisplayMode(handle as u32);
            if mode.is_null() {
                return 0;
            }
            // 有的内建屏报 0（可变刷新率）：当作不知道
            let hz = CGDisplayModeGetRefreshRate(mode);
            CGDisplayModeRelease(mode);
            if hz > 1.0 { hz.round() as u32 } else { 0 }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    pub fn enumerate() -> Vec<super::Display> {
        Vec::new()
    }
    pub fn cursor_pos() -> Option<(f64, f64)> {
        None
    }
    pub fn refresh_hz(_handle: isize) -> u32 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(id: &str, primary: bool, x: f64, y: f64, w: f64, h: f64, scale: f64) -> Display {
        Display {
            id: id.into(),
            name: id.into(),
            primary,
            x,
            y,
            width: w,
            height: h,
            pw: (w * if cfg!(target_os = "macos") { scale } else { 1.0 }) as u32,
            ph: (h * if cfg!(target_os = "macos") { scale } else { 1.0 }) as u32,
            scale,
            handle: 0,
        }
    }

    /// 典型的混合 DPI 布局：主屏 4K 150% 在 (0,0)，左边一块 1080p 100%，上方一块竖屏
    fn layout() -> Vec<Display> {
        let mut v = vec![
            d("B", false, -1920.0, 0.0, 1920.0, 1080.0, 1.0),
            d("A", true, 0.0, 0.0, 3840.0, 2160.0, 1.5),
            d("C", false, 3840.0, -600.0, 1080.0, 1920.0, 1.25),
        ];
        sort(&mut v);
        v
    }

    #[test]
    fn primary_first_then_left_to_right() {
        let v = layout();
        assert_eq!(v.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["A", "B", "C"]);
    }

    #[test]
    fn resolve_falls_back_to_primary() {
        let v = layout();
        assert_eq!(resolve(&v, "").id, "A");
        assert_eq!(resolve(&v, "C").id, "C");
        assert_eq!(resolve(&v, "拔掉的屏").id, "A");
    }

    #[test]
    fn map_point_into_secondary_monitors() {
        let v = layout();
        let b = resolve(&v, "B");
        assert_eq!(b.map_point(0.0, 0.0), (-1920, 0));
        assert_eq!(b.map_point(1.0, 1.0), (-1, 1079));
        assert_eq!(b.map_point(0.5, 0.5), (-961, 540)); // -1920 + 0.5*1919 = -960.5，四舍五入（远离零）
        let c = resolve(&v, "C");
        assert_eq!(c.map_point(0.0, 0.0), (3840, -600));
        assert_eq!(c.map_point(1.0, 1.0), (3840 + 1079, -600 + 1919));
        // 超出范围的相对坐标夹到屏幕边上，不会跑到相邻屏幕
        assert_eq!(c.map_point(-0.2, 1.7), (3840, 1319));
        let a = resolve(&v, "A");
        assert_eq!(a.map_point(1.0, 0.0), (3839, 0));
    }

    #[test]
    fn contains_edges() {
        let v = layout();
        let b = resolve(&v, "B");
        assert!(b.contains(-1920.0, 0.0));
        assert!(b.contains(-0.5, 1079.0));
        assert!(!b.contains(0.0, 0.0));
        assert!(!resolve(&v, "A").contains(-1.0, 5.0));
        assert!(resolve(&v, "C").contains(4000.0, -100.0));
    }

    #[test]
    fn virtual_desktop_normalization() {
        // 虚拟桌面：x 从 -1920 到 4920（宽 6840），y 从 -600 到 2160（高 2760）
        let (vx, vy, vw, vh) = (-1920, -600, 6840, 2760);
        assert_eq!(normalize_virtual(-1920, -600, vx, vy, vw, vh), (0, 0));
        assert_eq!(normalize_virtual(4919, 2159, vx, vy, vw, vh), (65535, 65535));
        // 主屏左上角 (0,0) 在虚拟桌面里的位置
        let (nx, ny) = normalize_virtual(0, 0, vx, vy, vw, vh);
        assert_eq!(nx, ((1920i64 * 65535 + 6839 / 2) / 6839) as i32);
        assert_eq!(ny, ((600i64 * 65535 + 2759 / 2) / 2759) as i32);
        // 反算回像素误差不超过半个像素
        let back = |n: i32, s: i32, o: i32| (n as f64 * (s - 1) as f64 / 65535.0).round() as i32 + o;
        for x in [-1920, -1, 0, 1, 1234, 3839, 3840, 4919] {
            let (nx, _) = normalize_virtual(x, 0, vx, vy, vw, vh);
            assert_eq!(back(nx, vw, vx), x, "x={x}");
        }
        // 超出虚拟桌面的坐标夹到边上
        assert_eq!(normalize_virtual(-5000, 99999, vx, vy, vw, vh), (0, 65535));
    }

    #[test]
    fn selection_generation() {
        let s = Selection::default();
        let g = s.generation();
        s.set("");
        assert_eq!(s.generation(), g);
        s.set("X");
        s.set("X");
        assert_eq!(s.generation(), g + 1);
        assert_eq!(s.id(), "X");
    }

    #[test]
    fn real_list_is_sane() {
        let v = list();
        assert!(!v.is_empty());
        assert_eq!(v.iter().filter(|d| d.primary).count().max(1), 1);
        assert!(v[0].primary || v.len() == 1);
        for d in &v {
            assert!(d.pw > 0 && d.ph > 0 && d.width > 0.0 && d.scale > 0.0, "{d:?}");
        }
        assert_eq!(find("").id, v[0].id);
    }
}
