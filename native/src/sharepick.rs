//! 会议里共享屏幕：共享哪块屏幕，或者哪几个应用（docs/protocol.md 第 10.5 节）。
//!
//! - `targets()`：给会议窗口里的选择面板用：屏幕列表 + 正在运行、有窗口的应用（图标、名称、窗口数）。
//!   本程序自己（会议窗口就在里面）和图层子进程不列。
//! - 选了应用时，采集只要这几个应用的窗口，别的地方是黑的：
//!   - macOS：ScreenCaptureKit 本来就能“这块屏上只要这几个应用”（video/mac_vt.rs 建过滤器时用 `capture_pids`）；
//!   - Windows：照常采整块屏，每帧按当时的窗口叠放把其余部分涂黑（`WinMask`，video/win_mf.rs 的读回流水线里用）。
//! - 图层（摄像头小窗、图片）默认在编码前合成进画面（compose/mod.rs），不是窗口；用旧做法（`SUPERDESK_MEET_LAYERS=window`）时
//!   它们是图层子进程的窗口：共享应用时它也算进去，不然叠不上。
// 选择面板只由会议窗口用（ui.rs）；不带界面的版本里只有采集那头会用到 capture_pids / WinMask
#![cfg_attr(not(feature = "ui"), allow(dead_code))]
use serde_json::{json, Value};

/// 共享选择面板的内容
pub fn targets() -> Value {
    let screens: Vec<Value> = crate::displays::list()
        .iter()
        .map(|d| json!({ "id": d.id, "name": d.name, "primary": d.primary, "w": d.pw, "h": d.ph }))
        .collect();
    let me = std::process::id() as i32;
    let ov = crate::overlay::child_pid().map(|p| p as i32);
    let apps: Vec<Value> = imp::apps()
        .into_iter()
        .filter(|a| a.pid != me && Some(a.pid) != ov)
        .map(|a| json!({ "pid": a.pid, "name": a.name, "icon": a.icon, "n": a.n }))
        .collect();
    json!({ "screens": screens, "apps": apps })
}

/// 共享应用时实际要采的进程：选中的 + 图层子进程（有的话）。
/// 图层子进程只在旧做法（图层是屏幕上真的窗口）时才要算进来；默认图层由合成器叠进画面（compose/mod.rs），不采它的窗口
pub fn capture_pids(apps: &[i32]) -> Vec<i32> {
    let mut v = apps.to_vec();
    if crate::compose::legacy_windows() {
        if let Some(p) = crate::overlay::child_pid() {
            v.push(p as i32);
        }
    }
    v
}

/// 选中的应用窗口大多在哪块屏上（显示器编号，见 displays.rs）；一个窗口都找不到时是空串（主屏）
pub fn best_display(apps: &[i32]) -> String {
    let all = crate::displays::list();
    let mut best = (0.0f64, String::new());
    for d in &all {
        let area: f64 = imp::window_rects(apps)
            .iter()
            .map(|&(x, y, w, h)| {
                let ix = (x + w).min(d.x + d.width) - x.max(d.x);
                let iy = (y + h).min(d.y + d.height) - y.max(d.y);
                if ix > 0.0 && iy > 0.0 { ix * iy } else { 0.0 }
            })
            .sum();
        if area > best.0 {
            best = (area, d.id.clone());
        }
    }
    best.1
}

/// 选中的应用现在有哪些进程还在（macOS 上进程集合变了要重建采集，见 meet.rs）
pub fn alive_key(apps: &[i32]) -> String {
    let mut v: Vec<i32> = capture_pids(apps).into_iter().filter(|&p| imp::alive(p)).collect();
    v.sort_unstable();
    format!("{v:?}")
}

#[cfg(target_os = "macos")]
mod imp {
    use crate::winplace::RunApp;
    use screencapturekit::shareable_content::SCShareableContent;
    use std::path::PathBuf;

    fn content() -> Option<SCShareableContent> {
        SCShareableContent::create().with_on_screen_windows_only(true).with_exclude_desktop_windows(true).get().ok()
    }

    /// 普通层级、像样大小的窗口才算（菜单栏、状态栏图标、浮动的小东西不算）
    fn real(w: &screencapturekit::shareable_content::SCWindow) -> bool {
        let f = w.frame();
        w.window_layer() == 0 && f.size.width >= 60.0 && f.size.height >= 60.0
    }

    /// 进程的 .app 路径（取图标用）
    fn app_path(pid: i32) -> Option<PathBuf> {
        let mut buf = [0u8; 4096];
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut libc::c_void, buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        let s = String::from_utf8_lossy(&buf[..n as usize]).to_string();
        let i = s.find(".app/")?;
        Some(PathBuf::from(&s[..i + 4]))
    }

    pub fn apps() -> Vec<RunApp> {
        let Some(c) = content() else { return Vec::new() };
        let mut out: Vec<RunApp> = Vec::new();
        // 系统给的窗口顺序就是从前到后：最近用过的应用在前
        for w in c.windows().iter().filter(|w| real(w)) {
            let Some(a) = w.owning_application() else { continue };
            let pid = a.process_id();
            if let Some(x) = out.iter_mut().find(|x| x.pid == pid) {
                x.n += 1;
                continue;
            }
            let name = a.application_name();
            if name.is_empty() {
                continue;
            }
            let icon = app_path(pid).map(|p| crate::apps::icon_cached(&p)).unwrap_or_default();
            out.push(RunApp { pid, name, icon, aid: String::new(), n: 1 });
        }
        out
    }

    pub fn window_rects(apps: &[i32]) -> Vec<(f64, f64, f64, f64)> {
        let Some(c) = content() else { return Vec::new() };
        c.windows()
            .iter()
            .filter(|w| real(w) && w.owning_application().is_some_and(|a| apps.contains(&a.process_id())))
            .map(|w| {
                let f = w.frame();
                (f.origin.x, f.origin.y, f.size.width, f.size.height)
            })
            .collect()
    }

    pub fn alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }
}

#[cfg(windows)]
mod imp {
    use crate::winplace::RunApp;
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, STILL_ACTIVE};
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible};

    pub fn apps() -> Vec<RunApp> {
        crate::winplace::list_apps().0.into_iter().filter(|a| a.n > 0).collect()
    }

    unsafe extern "system" fn on_window(h: HWND, data: LPARAM) -> windows::core::BOOL {
        let out = &mut *(data.0 as *mut Vec<isize>);
        out.push(h.0 as isize);
        true.into()
    }

    /// 全部顶层窗口，从前到后
    pub fn windows() -> Vec<HWND> {
        let mut all: Vec<isize> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(on_window), LPARAM(&mut all as *mut _ as isize));
        }
        all.into_iter().map(|h| HWND(h as *mut _)).collect()
    }

    pub fn pid_of(h: HWND) -> u32 {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        pid
    }

    /// 窗口是不是被系统“隐身”了（别的虚拟桌面上的窗口：看着可见，其实没显示）。dwmapi 运行时再找
    pub fn cloaked(h: HWND) -> bool {
        use windows::core::{PCSTR, PCWSTR};
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        type F = unsafe extern "system" fn(HWND, u32, *mut std::ffi::c_void, u32) -> i32;
        static FUNC: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        let f = FUNC.get_or_init(|| unsafe {
            let w: Vec<u16> = "dwmapi.dll".encode_utf16().chain([0]).collect();
            let lib = LoadLibraryW(PCWSTR(w.as_ptr())).ok()?;
            GetProcAddress(lib, PCSTR(b"DwmGetWindowAttribute\0".as_ptr())).map(|p| p as usize)
        });
        let Some(f) = *f else { return false };
        let f: F = unsafe { std::mem::transmute(f) };
        let mut v = 0u32;
        // DWMWA_CLOAKED = 14
        unsafe { f(h, 14, &mut v as *mut u32 as *mut std::ffi::c_void, 4) == 0 && v != 0 }
    }

    /// 屏幕上真看得见的窗口（可见、没最小化、没隐身、有大小）的矩形
    pub fn shown_rect(h: HWND) -> Option<RECT> {
        unsafe {
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || cloaked(h) {
                return None;
            }
            let mut r = RECT::default();
            GetWindowRect(h, &mut r).ok()?;
            (r.right > r.left && r.bottom > r.top).then_some(r)
        }
    }

    pub fn window_rects(apps: &[i32]) -> Vec<(f64, f64, f64, f64)> {
        windows()
            .into_iter()
            .filter(|&h| apps.contains(&(pid_of(h) as i32)))
            .filter_map(shown_rect)
            .map(|r| (r.left as f64, r.top as f64, (r.right - r.left) as f64, (r.bottom - r.top) as f64))
            .collect()
    }

    pub fn alive(pid: i32) -> bool {
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32) else { return false };
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
            let _ = CloseHandle(h);
            ok
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use crate::winplace::RunApp;
    pub fn apps() -> Vec<RunApp> {
        Vec::new()
    }
    pub fn window_rects(_: &[i32]) -> Vec<(f64, f64, f64, f64)> {
        Vec::new()
    }
    pub fn alive(_: i32) -> bool {
        false
    }
}

/// Windows 共享应用：每帧算出这块屏上“不属于选中应用的地方”，在采到的画面上涂黑。
/// 按窗口叠放从前往后算：选中应用的窗口里没被前面的窗口挡住的部分留着，其余全黑。
/// 点不着的透明窗口（别的软件铺满全屏的浮层）不算挡。
#[cfg(windows)]
pub struct WinMask {
    pids: Vec<i32>,
    /// 采的那块屏在桌面坐标里的位置和大小
    mon: windows::Win32::Foundation::RECT,
}

#[cfg(windows)]
impl WinMask {
    /// 本线程设了要共享的应用才有（见 displays::set_capture_apps）
    pub fn for_thread() -> Option<Self> {
        let apps = crate::displays::capture_apps();
        if apps.is_empty() {
            return None;
        }
        let d = crate::displays::capture_target();
        let mon = windows::Win32::Foundation::RECT { left: d.x as i32, top: d.y as i32, right: (d.x + d.width) as i32, bottom: (d.y + d.height) as i32 };
        Some(Self { pids: apps, mon })
    }

    /// 要涂黑的矩形（画面像素坐标：画面 w×h 对应整块屏）
    pub fn rects(&self, w: usize, h: usize) -> Vec<(usize, usize, usize, usize)> {
        use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, CreateRectRgnIndirect, DeleteObject, GetRegionData, HRGN, RGNDATA, RGN_DIFF, RGN_OR};
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_EXSTYLE, WS_EX_TRANSPARENT};
        let pids = crate::sharepick::capture_pids(&self.pids);
        let mut out = Vec::new();
        unsafe {
            let shown = CreateRectRgn(0, 0, 0, 0);
            let covered = CreateRectRgn(0, 0, 0, 0);
            let tmp = CreateRectRgn(0, 0, 0, 0);
            for hw in imp::windows() {
                let Some(r) = imp::shown_rect(hw) else { continue };
                let wr = CreateRectRgnIndirect(&r);
                if pids.contains(&(imp::pid_of(hw) as i32)) {
                    CombineRgn(Some(tmp), Some(wr), Some(covered), RGN_DIFF);
                    CombineRgn(Some(shown), Some(shown), Some(tmp), RGN_OR);
                }
                if GetWindowLongW(hw, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 == 0 {
                    CombineRgn(Some(covered), Some(covered), Some(wr), RGN_OR);
                }
                let _ = DeleteObject(wr.into());
            }
            let mask: HRGN = CreateRectRgnIndirect(&self.mon);
            CombineRgn(Some(mask), Some(mask), Some(shown), RGN_DIFF);
            let n = GetRegionData(mask, 0, None);
            if n > 0 {
                let mut buf = vec![0u8; n as usize];
                if GetRegionData(mask, n, Some(buf.as_mut_ptr() as *mut RGNDATA)) == n {
                    let data = &*(buf.as_ptr() as *const RGNDATA);
                    let count = data.rdh.nCount as usize;
                    let first = buf.as_ptr().add(std::mem::size_of_val(&data.rdh)) as *const windows::Win32::Foundation::RECT;
                    let (mw, mh) = ((self.mon.right - self.mon.left).max(1) as f64, (self.mon.bottom - self.mon.top).max(1) as f64);
                    let (sx, sy) = (w as f64 / mw, h as f64 / mh);
                    for i in 0..count {
                        let r = *first.add(i);
                        let x0 = (((r.left - self.mon.left) as f64 * sx).floor().max(0.0) as usize).min(w);
                        let y0 = (((r.top - self.mon.top) as f64 * sy).floor().max(0.0) as usize).min(h);
                        let x1 = (((r.right - self.mon.left) as f64 * sx).ceil().max(0.0) as usize).min(w);
                        let y1 = (((r.bottom - self.mon.top) as f64 * sy).ceil().max(0.0) as usize).min(h);
                        if x1 > x0 && y1 > y0 {
                            out.push((x0, y0, x1 - x0, y1 - y0));
                        }
                    }
                }
            } else {
                out.push((0, 0, w, h));
            }
            for r in [shown, covered, tmp, mask] {
                let _ = DeleteObject(r.into());
            }
        }
        out
    }

    /// 在 BGRA 画面上涂黑
    pub fn apply(&self, bgra: &mut [u8], w: usize, h: usize, stride: usize) {
        for (x, y, rw, rh) in self.rects(w, h) {
            for row in y..y + rh {
                let s = row * stride + x * 4;
                if let Some(px) = bgra.get_mut(s..s + rw * 4) {
                    px.fill(0);
                }
            }
        }
    }
}
