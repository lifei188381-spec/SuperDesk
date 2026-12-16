//! Windows 遮罩子进程（见 overlay.rs）：一个界面线程跑消息循环，标准输入上的命令投递到它这里执行。
//! - 隐私屏：每块显示器一个全屏、置顶、鼠标穿透的窗口，设置 `WDA_EXCLUDEFROMCAPTURE`，
//!   DXGI 桌面复制 / WGC / GDI 截屏都拍不到它，控制端看到的仍是真实桌面。
//!   设置失败（Windows 10 2004 之前的系统，包括 Windows 7）就不显示窗口，回报“不支持”。
//! - 画笔：主显示器上一个分层（颜色键透明）、鼠标穿透、置顶的窗口，会进入采集画面。
//! - 本机键鼠禁用（可选）：低级键盘 / 鼠标钩子吞掉非注入的事件，远程注入的照常通过。
//!   Ctrl+Alt+Del 不受钩子影响，始终可用。
//! - 紧急解除：低级键盘钩子认出本机按的 Ctrl+Alt+Shift+X，关掉隐私屏、清除笔迹、恢复键鼠。
//!
//! 只用到 user32 / gdi32 / ntdll 里 Windows 7 就有的函数（SetWindowDisplayAffinity 在 Windows 7 上存在，只是不认 0x11）。
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::BufRead;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_CMD: u32 = WM_APP + 1;
const WM_HOTKEY_HIT: u32 = WM_APP + 2;
/// 摄像头来了新的一帧（会议图层）
const WM_CAMFRAME: u32 = WM_APP + 3;
const TIMER_TICK: usize = 1;
/// 动态场景的刷新（每 33 毫秒看一眼，到点的场景才真的画）
const TIMER_SCENE: usize = 2;
/// WDA_EXCLUDEFROMCAPTURE（Windows 10 2004 起）
const WDA_EXCLUDE: u32 = 0x11;
/// 画笔窗口里当作“透明”的颜色键（笔迹颜色碰巧是它时差一点点也没关系）
const KEY: COLORREF = COLORREF(0x00030201);

struct Stroke {
    pts: Vec<(f64, f64)>,
    color: COLORREF,
    width: f64,
    owner: String,
    fade: f64,
    expire: Option<Instant>,
}

#[derive(Default)]
struct Ui {
    ctl: HWND,
    privacy: Vec<HWND>,
    monitors: Vec<RECT>,
    text: Vec<u16>,
    hint: Vec<u16>,
    /// 开隐私屏时的参数（显示器变了按它重铺）、主题渐变色、自定义图片（BGRA、宽、高）
    privacy_cfg: Option<Value>,
    theme: Option<(u32, u32)>,
    image: Option<std::rc::Rc<(Vec<u8>, i32, i32)>>,
    draw: Option<HWND>,
    draw_rect: RECT,
    strokes: HashMap<String, Stroke>,
    order: Vec<String>,
    mouse_hook: Option<HHOOK>,
    /// 本机浮窗：窗口、每一行、折起来没有、右下角钉在哪（拖过才有）、鼠标悬停 / 按下在哪、图标、缩放比例
    ind: Option<HWND>,
    ind_rows: Vec<IndRow>,
    /// 副标题、折起来时的文字：空 = 按连接数写（被控端可以另给）
    ind_head: String,
    ind_mini: String,
    ind_collapsed: bool,
    ind_anchor: Option<(i32, i32)>,
    ind_hover: IndHit,
    ind_press: Option<(i32, i32, IndHit)>,
    ind_icon: Option<(i32, HICON)>,
    ind_scale: f64,
    /// 动态场景：每个遮罩窗口（按窗口句柄）一份场景、画布、下一帧的时刻
    scenes: HashMap<isize, (crate::scene::Scene, crate::scene::Canvas, Instant)>,
    /// 会议图层：当前的摆法、每层一个窗口、图片（预乘透明度的 BGRA）、摄像头
    meet_spec: Vec<Value>,
    meet_wins: HashMap<String, MeetWin>,
    meet_imgs: HashMap<String, std::rc::Rc<(Vec<u8>, i32, i32)>>,
    meet_cam: Option<std::sync::Arc<AtomicBool>>,
    meet_cam_frame: Option<std::rc::Rc<crate::cam_win::Frame>>,
    /// ok / unsupported / denied / none / busy；没有摄像头图层时是空的
    meet_cam_state: &'static str,
}

/// 一个会议图层的窗口，以及它现在画的是什么（大小、形状、内容没变就只挪位置）
struct MeetWin {
    hwnd: HWND,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    round: bool,
    src: String,
}

/// 摄像头线程交过来的最新一帧
static CAM_FRAME: std::sync::Mutex<Option<crate::cam_win::Frame>> = std::sync::Mutex::new(None);

thread_local! {
    static UI: RefCell<Ui> = RefCell::new(Ui::default());
}

/// 本机键鼠禁用中
static BLOCK: AtomicBool = AtomicBool::new(false);
/// 本机按住的修饰键：1 Ctrl，2 Alt，4 Shift
static MODS: AtomicU32 = AtomicU32::new(0);
static CTL: AtomicIsize = AtomicIsize::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn hinst() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default() }
}

pub fn run() -> anyhow::Result<()> {
    unsafe {
        // 按物理像素工作：遮罩和笔迹的位置都按屏幕真实像素算
        let _ = SetProcessDPIAware();
    }
    // 跟上当前的输入桌面（SYSTEM 身份的工作进程拉起时可能停在别的桌面上）
    crate::winutil::attach_input_desktop();
    let inst = hinst();
    unsafe {
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let procs: [(PCWSTR, WNDPROC); 5] = [
            (w!("SDOverlayCtl"), Some(ctl_proc)),
            (w!("SDPrivacy"), Some(privacy_proc)),
            (w!("SDDraw"), Some(draw_proc)),
            (w!("SDIndicator"), Some(ind_proc)),
            (w!("SDMeetLayer"), Some(meet_proc)),
        ];
        for (name, proc_) in procs {
            let wc = WNDCLASSW { lpfnWndProc: proc_, hInstance: inst, lpszClassName: name, hCursor: cursor, ..Default::default() };
            RegisterClassW(&wc);
        }
        let ctl = CreateWindowExW(WINDOW_EX_STYLE(0), w!("SDOverlayCtl"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(inst), None)?;
        CTL.store(ctl.0 as isize, Ordering::SeqCst);
        UI.with(|u| u.borrow_mut().ctl = ctl);
        SetTimer(Some(ctl), TIMER_TICK, 250, None);
        // 低级键盘钩子：一直装着，用来认紧急解除键（禁用本机键盘时也靠它吞掉按键）
        let _kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), Some(inst), 0)?;
    }
    std::thread::Builder::new().name("overlay-in".into()).spawn(|| {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let ctl = HWND(CTL.load(Ordering::SeqCst) as *mut _);
            let p = Box::into_raw(Box::new(v));
            unsafe {
                if PostMessageW(Some(ctl), WM_CMD, WPARAM(0), LPARAM(p as isize)).is_err() {
                    drop(Box::from_raw(p));
                }
            }
        }
        // 父进程没了：进程退出，窗口和钩子都随之消失
        std::process::exit(0);
    })?;
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

fn reply(v: &Value, mut r: Value) {
    if let Some(rid) = v.get("rid") {
        r["rid"] = rid.clone();
        crate::overlay::emit(r);
    }
}

unsafe extern "system" fn ctl_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CMD => {
            let v = *Box::from_raw(lp.0 as *mut Value);
            handle(v);
            LRESULT(0)
        }
        WM_HOTKEY_HIT => {
            privacy_off();
            clear_strokes("");
            crate::overlay::emit(json!({ "ev": "hotkey" }));
            LRESULT(0)
        }
        WM_CAMFRAME => {
            meet_cam_frame();
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == TIMER_SCENE {
                scene_tick();
            } else {
                tick();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn handle(v: Value) {
    match v["cmd"].as_str().unwrap_or_default() {
        "privacy" if v["on"] == true => {
            let r = privacy_on(&v);
            reply(&v, r);
        }
        "privacy" => {
            privacy_off();
            reply(&v, json!({ "ok": true }));
        }
        "show" => reply(&v, json!({ "ok": true })),
        "draw" => draw(&v),
        "indicator" => indicator(&v),
        "meet-layers" => {
            UI.with(|u| u.borrow_mut().meet_spec = v["layers"].as_array().cloned().unwrap_or_default());
            meet_apply();
            reply(&v, json!({ "ok": true, "cam": UI.with(|u| u.borrow().meet_cam_state) }));
        }
        "meet-img" => meet_img(&v),
        _ => reply(&v, json!({ "ok": false, "error": "未知命令" })),
    }
}

/// 系统版本号（RtlGetVersion 不受兼容性清单影响）
fn os_build() -> (u32, u32, u32) {
    #[repr(C)]
    struct OsVersionInfoW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfoW) -> i32;
    }
    let mut v = OsVersionInfoW { size: std::mem::size_of::<OsVersionInfoW>() as u32, major: 0, minor: 0, build: 0, platform: 0, csd: [0; 128] };
    unsafe { RtlGetVersion(&mut v) };
    (v.major, v.minor, v.build)
}

fn monitors() -> Vec<(RECT, bool)> {
    unsafe extern "system" fn cb(m: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> windows::core::BOOL {
        let out = &mut *(data.0 as *mut Vec<(RECT, bool)>);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(m, &mut mi).as_bool() {
            out.push((mi.rcMonitor, mi.dwFlags & MONITORINFOF_PRIMARY != 0));
        }
        true.into()
    }
    let mut out: Vec<(RECT, bool)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

fn overlay_window(class: PCWSTR, r: RECT) -> windows::core::Result<HWND> {
    unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("SuperDesk"),
            WS_POPUP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(hinst()),
            None,
        )
    }
}

fn privacy_on(v: &Value) -> Value {
    privacy_off();
    let (major, _, build) = os_build();
    if major < 10 || build < 19041 {
        return json!({ "ok": false, "supported": false, "error": format!("这台电脑的系统（版本 {major}.x 内部版本 {build}）不支持隐私屏，需要 Windows 10 2004 或更新的系统") });
    }
    let mons = monitors();
    if mons.is_empty() {
        return json!({ "ok": false, "error": "没有找到显示器" });
    }
    let mode = v["mode"].as_str().unwrap_or_default();
    // 只有老的“提示文字”模式才画字（界面上已经选不到它）；主题只铺渐变
    let with_text = mode == "text";
    let text = if with_text { wide(v["text"].as_str().unwrap_or_default()) } else { Vec::new() };
    let hint = if with_text { wide(v["hint"].as_str().unwrap_or_default()) } else { Vec::new() };
    let theme = crate::overlay::theme_colors(mode);
    let image = if mode == "image" { v["image"].as_str().and_then(load_image).map(std::rc::Rc::new) } else { None };
    let mut wins = Vec::new();
    let mut fail: Option<String> = None;
    for (r, _) in &mons {
        match overlay_window(w!("SDPrivacy"), *r) {
            Ok(h) => {
                wins.push(h);
                unsafe {
                    let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
                    // 关键一步：不让采集拍到它。失败就绝不显示
                    if let Err(e) = SetWindowDisplayAffinity(h, WINDOW_DISPLAY_AFFINITY(WDA_EXCLUDE)) {
                        fail = Some(format!("系统拒绝把遮罩窗口排除出采集（{e}）"));
                        break;
                    }
                    let mut got = 0u32;
                    if GetWindowDisplayAffinity(h, &mut got).is_err() || got != WDA_EXCLUDE {
                        fail = Some(format!("遮罩窗口的采集排除没有生效（{got:#x}）"));
                        break;
                    }
                }
            }
            Err(e) => {
                fail = Some(format!("建遮罩窗口失败：{e}"));
                break;
            }
        }
    }
    if let Some(e) = fail {
        for h in wins {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
        return json!({ "ok": false, "supported": false, "error": e });
    }
    UI.with(|u| {
        let mut u = u.borrow_mut();
        u.text = text;
        u.hint = hint;
        u.theme = theme;
        u.image = image;
        u.privacy_cfg = Some(v.clone());
        u.monitors = mons.iter().map(|m| m.0).collect();
        u.privacy = wins.clone();
        // 动态场景：每块屏一份，画布按屏幕大小（最宽 1920）
        if let Some(kind) = mode.strip_prefix("scene:") {
            for (h, (r, _)) in wins.iter().zip(&mons) {
                let (cw, ch) = crate::scene::canvas_size((r.right - r.left) as f64, (r.bottom - r.top) as f64);
                u.scenes.insert(h.0 as isize, (crate::scene::Scene::new(kind, v["text"].as_str().unwrap_or_default()), crate::scene::Canvas::new(cw, ch), Instant::now()));
            }
            unsafe {
                SetTimer(Some(u.ctl), TIMER_SCENE, 33, None);
            }
        }
    });
    scene_tick();
    for h in &wins {
        unsafe {
            let _ = ShowWindow(*h, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(*h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
    // 可选：禁用本机键鼠
    let mut block_err = String::new();
    if v["block"] == true {
        match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), Some(hinst()), 0) } {
            Ok(h) => {
                UI.with(|u| u.borrow_mut().mouse_hook = Some(h));
                BLOCK.store(true, Ordering::SeqCst);
            }
            Err(e) => block_err = format!("禁用本机键鼠失败：{e}"),
        }
    }
    json!({ "ok": true, "supported": true, "wins": [], "block": BLOCK.load(Ordering::SeqCst), "blockError": block_err })
}

fn privacy_off() {
    BLOCK.store(false, Ordering::SeqCst);
    let (wins, hook) = UI.with(|u| {
        let mut u = u.borrow_mut();
        if !u.scenes.is_empty() {
            u.scenes.clear();
            unsafe {
                let _ = KillTimer(Some(u.ctl), TIMER_SCENE);
            }
        }
        (std::mem::take(&mut u.privacy), u.mouse_hook.take())
    });
    unsafe {
        if let Some(h) = hook {
            let _ = UnhookWindowsHookEx(h);
        }
        for h in wins {
            let _ = DestroyWindow(h);
        }
    }
}

/// 每 250 毫秒：保持置顶、显示器变了就重新铺、到时间的笔迹淡出
fn tick() {
    // 会议图层先排好（按摆法从下到上），隐私屏、浮窗、画笔再压在它们上面
    let layers: Vec<HWND> = UI.with(|u| {
        let u = u.borrow();
        u.meet_spec.iter().filter_map(|l| l["id"].as_str().and_then(|id| u.meet_wins.get(id)).map(|m| m.hwnd)).collect()
    });
    for h in layers {
        unsafe {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
    let (wins, mons_old, draw) = UI.with(|u| {
        let u = u.borrow();
        (u.privacy.clone(), u.monitors.clone(), u.draw)
    });
    if !wins.is_empty() {
        let mons = monitors();
        let now: Vec<RECT> = mons.iter().map(|m| m.0).collect();
        if now != mons_old {
            // 显示器插拔 / 分辨率变了：按新布局重铺（失败时 privacy_on 会把窗口全部撤掉）
            let mut cfg = UI.with(|u| u.borrow().privacy_cfg.clone()).unwrap_or_else(|| json!({ "mode": "black" }));
            cfg["block"] = json!(BLOCK.load(Ordering::SeqCst));
            let r = privacy_on(&cfg);
            if r["ok"] != true {
                crate::overlay::emit(json!({ "ev": "log", "s": format!("显示器变化后重铺遮罩失败：{}", r["error"]) }));
            }
        } else {
            for h in &wins {
                unsafe {
                    let _ = SetWindowPos(*h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
        }
    }
    // 浮窗：隐私屏开着时被遮住（收起来），关着时保持置顶
    if let Some(i) = UI.with(|u| u.borrow().ind) {
        unsafe {
            if wins.is_empty() {
                let _ = ShowWindow(i, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(i, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            } else {
                let _ = ShowWindow(i, SW_HIDE);
            }
        }
    }
    if let Some(d) = draw {
        let now = Instant::now();
        let expired: Vec<String> = UI.with(|u| u.borrow().strokes.iter().filter(|(_, s)| s.expire.is_some_and(|t| t <= now)).map(|(k, _)| k.clone()).collect());
        if !expired.is_empty() {
            UI.with(|u| {
                let mut u = u.borrow_mut();
                for k in &expired {
                    u.strokes.remove(k);
                }
                u.order.retain(|x| !expired.contains(x));
            });
            after_change();
        } else {
            unsafe {
                let _ = SetWindowPos(d, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }
}

/// 到点的场景画一帧，让它的窗口重画
fn scene_tick() {
    let now = Instant::now();
    let dirty: Vec<isize> = UI.with(|u| {
        let mut u = u.borrow_mut();
        let mut out = Vec::new();
        for (k, (scene, canvas, due)) in u.scenes.iter_mut() {
            if *due <= now {
                let d = scene.render(canvas);
                *due = now + Duration::from_secs_f64(d);
                out.push(*k);
            }
        }
        out
    });
    for k in dirty {
        unsafe {
            let _ = InvalidateRect(Some(HWND(k as *mut _)), None, false);
        }
    }
}

/// 把场景的画布铺满窗口。没有场景就返回 false，照旧画底色和文字
unsafe fn paint_scene(hwnd: HWND, dc: HDC, rc: &RECT) -> bool {
    UI.try_with(|u| {
        let Ok(u) = u.try_borrow() else { return false };
        let Some((_, c, _)) = u.scenes.get(&(hwnd.0 as isize)) else { return false };
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: c.w as i32, biHeight: -(c.h as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        SetStretchBltMode(dc, HALFTONE);
        StretchDIBits(dc, rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top, 0, 0, c.w as i32, c.h as i32, Some(c.px.as_ptr() as *const _), &bmi, DIB_RGB_COLORS, SRCCOPY);
        true
    })
    .unwrap_or(false)
}

unsafe extern "system" fn privacy_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            if paint_scene(hwnd, dc, &rc) {
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            paint_privacy_bg(dc, &rc);
            let texts = UI.try_with(|u| u.try_borrow().map(|u| (u.text.clone(), u.hint.clone())).ok()).ok().flatten();
            if let Some((mut text, mut hint)) = texts {
                if !text.is_empty() {
                    SetBkMode(dc, TRANSPARENT);
                    let h = rc.bottom - rc.top;
                    for (s, size, col, top) in [(&mut text, 44, 0x00FF_FFFFu32, h / 2 - 60), (&mut hint, 18, 0x00A0_A0A0, h / 2 + 10)] {
                        if s.is_empty() {
                            continue;
                        }
                        let font = CreateFontW(-size, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Microsoft YaHei UI"));
                        let old = SelectObject(dc, font.into());
                        SetTextColor(dc, COLORREF(col));
                        let mut r = RECT { left: rc.left + 40, top, right: rc.right - 40, bottom: top + size * 3 };
                        DrawTextW(dc, s, &mut r, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX);
                        SelectObject(dc, old);
                        let _ = DeleteObject(font.into());
                    }
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ---------------- 会议图层 ----------------
// 把屏幕共享进会议时，主讲人摆的摄像头小窗、图片真的显示在这台电脑的主显示器上（见 overlay.rs 的 meet_layers）：
// 每层一个分层窗口（逐像素透明度，图片的透明部分、圆形小窗的边缘都是真透明），鼠标穿透、置顶、不进 Alt+Tab。
// 它们会进入采集画面，推进会议的屏幕自然带着它们。

unsafe extern "system" fn meet_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn meet_close() {
    let (wins, cam) = UI.with(|u| {
        let mut u = u.borrow_mut();
        u.meet_spec.clear();
        u.meet_imgs.clear();
        u.meet_cam_frame = None;
        u.meet_cam_state = "";
        (u.meet_wins.drain().map(|(_, m)| m.hwnd).collect::<Vec<_>>(), u.meet_cam.take())
    });
    if let Some(stop) = cam {
        stop.store(true, Ordering::Relaxed);
    }
    *CAM_FRAME.lock().unwrap() = None;
    for h in wins {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

fn cam_open() {
    if UI.with(|u| {
        let u = u.borrow();
        u.meet_cam.is_some() || !u.meet_cam_state.is_empty()
    }) {
        return;
    }
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let ctl = CTL.load(Ordering::SeqCst);
    let r = crate::cam_win::start(stop.clone(), move |f| {
        *CAM_FRAME.lock().unwrap() = Some(f);
        unsafe {
            let _ = PostMessageW(Some(HWND(ctl as *mut _)), WM_CAMFRAME, WPARAM(0), LPARAM(0));
        }
    });
    UI.with(|u| {
        let mut u = u.borrow_mut();
        match r {
            Ok(()) => {
                u.meet_cam = Some(stop);
                u.meet_cam_state = "ok";
            }
            Err(e) => {
                crate::overlay::emit(json!({ "ev": "log", "s": format!("会议图层：摄像头打不开（{e}）") }));
                u.meet_cam_state = e;
            }
        }
    });
}

fn cam_close() {
    let cam = UI.with(|u| {
        let mut u = u.borrow_mut();
        u.meet_cam_state = "";
        u.meet_cam_frame = None;
        u.meet_cam.take()
    });
    if let Some(stop) = cam {
        stop.store(true, Ordering::Relaxed);
    }
    *CAM_FRAME.lock().unwrap() = None;
}

/// 摄像头来了新的一帧：只重画摄像头那一层
fn meet_cam_frame() {
    let Some(f) = CAM_FRAME.lock().unwrap().take() else { return };
    let target = UI.with(|u| {
        let mut u = u.borrow_mut();
        if u.meet_cam.is_none() {
            return None;
        }
        u.meet_cam_frame = Some(std::rc::Rc::new(f));
        let id = u.meet_spec.iter().find(|l| l["kind"] == "cam").and_then(|l| l["id"].as_str().map(String::from))?;
        u.meet_wins.get(&id).map(|m| (m.hwnd, m.x, m.y, m.w, m.h, m.round))
    });
    if let Some((h, x, y, w, hh, round)) = target {
        let px = cam_pixels(w, hh, round);
        unsafe { push_layered(h, x, y, w, hh, &px) };
    }
}

/// 摄像头那一层的像素：画面裁成小窗的比例铺满；还没有画面时是一块深灰
fn cam_pixels(w: i32, h: i32, round: bool) -> Vec<u8> {
    let radius = if round { w as f64 / 2.0 } else { (w as f64 * 0.035).max(4.0) };
    let frame = UI.with(|u| u.borrow().meet_cam_frame.clone());
    match frame {
        Some(f) => render_layer(&f.px, f.w as usize, f.h as usize, w as usize, h as usize, true, radius),
        None => render_layer(&[0x30, 0x30, 0x30, 0xFF], 1, 1, w as usize, h as usize, true, radius),
    }
}

/// 按 meet_spec 摆好（新建、挪位置、改大小、去掉不要的）
fn meet_apply() {
    let spec = UI.with(|u| u.borrow().meet_spec.clone());
    if spec.is_empty() {
        meet_close();
        return;
    }
    let mons = monitors();
    let Some(r) = mons.iter().find(|m| m.1).or(mons.first()).map(|m| m.0) else { return };
    let (mw, mh) = ((r.right - r.left) as f64, (r.bottom - r.top) as f64);
    if spec.iter().any(|l| l["kind"] == "cam") {
        cam_open();
    } else {
        cam_close();
    }
    let keep: Vec<&str> = spec.iter().filter_map(|l| l["id"].as_str()).collect();
    let gone: Vec<HWND> = UI.with(|u| {
        let mut u = u.borrow_mut();
        let ks: Vec<String> = u.meet_wins.keys().filter(|k| !keep.contains(&k.as_str())).cloned().collect();
        ks.iter().filter_map(|k| u.meet_wins.remove(k).map(|m| m.hwnd)).collect()
    });
    for h in gone {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
    let mut order = Vec::new();
    for l in &spec {
        let Some(id) = l["id"].as_str() else { continue };
        let frac = |k: &str, lo: f64, hi: f64| l[k].as_f64().unwrap_or(0.0).clamp(lo, hi);
        let lw = frac("w", 0.02, 1.0) * mw;
        let round = l["round"] == true;
        let cam = l["kind"] == "cam";
        let (lh, src, img) = if cam {
            (if round { lw } else { lw * 9.0 / 16.0 }, "cam".to_string(), None)
        } else {
            let key = l["img"].as_str().unwrap_or_default().to_string();
            match UI.with(|u| u.borrow().meet_imgs.get(&key).cloned()) {
                Some(im) => (lw * im.2 as f64 / im.1.max(1) as f64, key, Some(im)),
                None => {
                    // 图片还没传到：先不显示，到了再摆
                    if let Some(m) = UI.with(|u| u.borrow_mut().meet_wins.remove(id)) {
                        unsafe {
                            let _ = DestroyWindow(m.hwnd);
                        }
                    }
                    continue;
                }
            }
        };
        let (w, h) = ((lw.round() as i32).max(2), (lh.round() as i32).max(2));
        let x = r.left + (frac("x", 0.0, 1.0) * mw).round() as i32;
        let y = r.top + (frac("y", 0.0, 1.0) * mh).round() as i32;
        let old = UI.with(|u| u.borrow().meet_wins.get(id).map(|m| (m.hwnd, m.w == w && m.h == h && m.round == round && m.src == src)));
        let hwnd = match old {
            Some((hwnd, true)) => {
                unsafe {
                    let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
                hwnd
            }
            other => {
                let hwnd = match other {
                    Some((h, _)) => h,
                    None => match unsafe {
                        CreateWindowExW(
                            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                            w!("SDMeetLayer"),
                            w!("SuperDesk"),
                            WS_POPUP,
                            x,
                            y,
                            w,
                            h,
                            None,
                            None,
                            Some(hinst()),
                            None,
                        )
                    } {
                        Ok(h) => h,
                        Err(_) => continue,
                    },
                };
                let px = match &img {
                    Some(im) => render_layer(&im.0, im.1 as usize, im.2 as usize, w as usize, h as usize, false, 0.0),
                    None => cam_pixels(w, h, round),
                };
                unsafe {
                    push_layered(hwnd, x, y, w, h, &px);
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                hwnd
            }
        };
        UI.with(|u| u.borrow_mut().meet_wins.insert(id.to_string(), MeetWin { hwnd, x, y, w, h, round, src }));
        order.push(hwnd);
    }
    // 叠放次序按摆法从下到上；画笔、隐私屏、浮窗再压上来
    for h in order {
        unsafe {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
    let above: Vec<HWND> = UI.with(|u| {
        let u = u.borrow();
        u.draw.into_iter().chain(u.privacy.iter().copied()).chain(u.ind).collect()
    });
    for h in above {
        unsafe {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// 收一张图片（PNG / JPEG 原始字节，base64）
fn meet_img(v: &Value) {
    use base64::Engine;
    let id = v["id"].as_str().unwrap_or_default().to_string();
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(v["data"].as_str().unwrap_or_default()) else { return };
    let Some(img) = decode_rgba(&bytes) else {
        crate::overlay::emit(json!({ "ev": "log", "s": "会议图层：图片解不开" }));
        return;
    };
    let again = UI.with(|u| {
        let mut u = u.borrow_mut();
        if u.meet_imgs.len() >= 16 {
            let used: Vec<String> = u.meet_spec.iter().filter_map(|l| l["img"].as_str().map(String::from)).collect();
            u.meet_imgs.retain(|k, _| used.contains(k));
        }
        u.meet_imgs.insert(id, std::rc::Rc::new(img));
        !u.meet_spec.is_empty()
    });
    if again {
        meet_apply();
    }
}

/// 解 PNG / JPEG 成自上而下、预乘透明度的 BGRA（分层窗口要的格式）
fn decode_rgba(bytes: &[u8]) -> Option<(Vec<u8>, i32, i32)> {
    if bytes.starts_with(&[0x89, 0x50]) {
        let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
        dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut r = dec.read_info().ok()?;
        let mut buf = vec![0; r.output_buffer_size()?];
        let info = r.next_frame(&mut buf).ok()?;
        let (w, h) = (info.width as usize, info.height as usize);
        if w == 0 || h == 0 || w * h > 4096 * 4096 {
            return None;
        }
        let ch = match info.color_type {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            png::ColorType::GrayscaleAlpha => 2,
            _ => 1,
        };
        let mut out = Vec::with_capacity(w * h * 4);
        for px in buf[..w * h * ch].chunks(ch) {
            let (r, g, b) = if ch >= 3 { (px[0], px[1], px[2]) } else { (px[0], px[0], px[0]) };
            let a = match ch {
                4 => px[3],
                2 => px[1],
                _ => 255,
            };
            let pm = |c: u8| ((c as u32 * a as u32 + 127) / 255) as u8;
            out.extend_from_slice(&[pm(b), pm(g), pm(r), a]);
        }
        return Some((out, w as i32, h as i32));
    }
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(bytes), opts);
    let mut px = dec.decode().ok()?;
    let (w, h) = dec.dimensions()?;
    for a in px.iter_mut().skip(3).step_by(4) {
        *a = 255;
    }
    Some((px, w as i32, h as i32))
}

/// 把预乘透明度的 BGRA 缩放到 tw × th：cover = 按比例裁掉多出来的部分铺满（摄像头），否则整张拉到目标大小（图片的比例已经按目标算好）。
/// 缩小时按覆盖的源像素求平均，放大时双线性；radius > 0 时切圆角（等于宽度一半就是圆）
fn render_layer(src: &[u8], sw: usize, sh: usize, tw: usize, th: usize, cover: bool, radius: f64) -> Vec<u8> {
    let mut out = vec![0u8; tw * th * 4];
    if sw == 0 || sh == 0 || src.len() < sw * sh * 4 {
        return out;
    }
    let (mut cx, mut cy, mut cw, mut ch) = (0.0, 0.0, sw as f64, sh as f64);
    if cover {
        let (ta, sa) = (tw as f64 / th as f64, sw as f64 / sh as f64);
        if sa > ta {
            cw = sh as f64 * ta;
            cx = (sw as f64 - cw) / 2.0;
        } else {
            ch = sw as f64 / ta;
            cy = (sh as f64 - ch) / 2.0;
        }
    }
    let (fx, fy) = (cw / tw as f64, ch / th as f64);
    let at = |x: usize, y: usize| -> [f64; 4] {
        let i = (y.min(sh - 1) * sw + x.min(sw - 1)) * 4;
        [src[i] as f64, src[i + 1] as f64, src[i + 2] as f64, src[i + 3] as f64]
    };
    for ty in 0..th {
        let sy0 = cy + ty as f64 * fy;
        for tx in 0..tw {
            let sx0 = cx + tx as f64 * fx;
            let mut acc = [0.0f64; 4];
            if fx > 1.0 || fy > 1.0 {
                let (x0, x1) = (sx0.floor() as usize, ((sx0 + fx).ceil() as usize).max(sx0.floor() as usize + 1).min(sw));
                let (y0, y1) = (sy0.floor() as usize, ((sy0 + fy).ceil() as usize).max(sy0.floor() as usize + 1).min(sh));
                let mut n = 0.0;
                for y in y0..y1 {
                    for x in x0..x1 {
                        let p = at(x, y);
                        for k in 0..4 {
                            acc[k] += p[k];
                        }
                        n += 1.0;
                    }
                }
                if n > 0.0 {
                    for a in acc.iter_mut() {
                        *a /= n;
                    }
                }
            } else {
                let (sx, sy) = ((sx0 + fx / 2.0 - 0.5).max(0.0), (sy0 + fy / 2.0 - 0.5).max(0.0));
                let (x0, y0) = (sx.floor() as usize, sy.floor() as usize);
                let (ax, ay) = (sx - x0 as f64, sy - y0 as f64);
                let (p00, p10, p01, p11) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
                for k in 0..4 {
                    acc[k] = (p00[k] * (1.0 - ax) + p10[k] * ax) * (1.0 - ay) + (p01[k] * (1.0 - ax) + p11[k] * ax) * ay;
                }
            }
            // 圆角：角上按到圆心的距离算覆盖率，边缘抗锯齿
            let mut cov = 1.0;
            if radius > 0.0 {
                let (px, py) = (tx as f64 + 0.5, ty as f64 + 0.5);
                let dx = (radius - px).max(px - (tw as f64 - radius)).max(0.0);
                let dy = (radius - py).max(py - (th as f64 - radius)).max(0.0);
                if dx > 0.0 && dy > 0.0 {
                    cov = (radius - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
                }
            }
            let o = (ty * tw + tx) * 4;
            for k in 0..4 {
                out[o + k] = (acc[k] * cov).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// 把一张预乘透明度的 BGRA 放进分层窗口，同时定好位置和大小
unsafe fn push_layered(hwnd: HWND, x: i32, y: i32, w: i32, h: i32, px: &[u8]) {
    if px.len() < (w * h * 4) as usize {
        return;
    }
    let screen = GetDC(None);
    let mem = CreateCompatibleDC(Some(screen));
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    if let Ok(bmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, (w * h * 4) as usize);
            let old = SelectObject(mem, bmp.into());
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let (pt, size, origin) = (POINT { x, y }, windows::Win32::Foundation::SIZE { cx: w, cy: h }, POINT::default());
            let _ = UpdateLayeredWindow(hwnd, Some(screen), Some(&pt), Some(&size), Some(mem), Some(&origin), COLORREF(0), Some(&blend), ULW_ALPHA);
            SelectObject(mem, old);
        }
        let _ = DeleteObject(bmp.into());
    }
    let _ = DeleteDC(mem);
    ReleaseDC(None, screen);
}

// ---------------- 画笔 ----------------

fn ensure_draw_window() -> Option<HWND> {
    if let Some(h) = UI.with(|u| u.borrow().draw) {
        return Some(h);
    }
    let mons = monitors();
    let r = mons.iter().find(|m| m.1).or(mons.first()).map(|m| m.0)?;
    let h = overlay_window(w!("SDDraw"), r).ok()?;
    unsafe {
        let _ = SetLayeredWindowAttributes(h, KEY, 255, LWA_COLORKEY);
    }
    UI.with(|u| {
        let mut u = u.borrow_mut();
        u.draw = Some(h);
        u.draw_rect = r;
    });
    Some(h)
}

/// 笔迹变了：重画；一笔都没有了就把窗口收起来
fn after_change() {
    let (draw, empty) = UI.with(|u| {
        let u = u.borrow();
        (u.draw, u.strokes.is_empty())
    });
    let Some(h) = draw else { return };
    unsafe {
        if empty {
            UI.with(|u| u.borrow_mut().draw = None);
            let _ = DestroyWindow(h);
        } else {
            if !IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

fn clear_strokes(owner: &str) {
    UI.with(|u| {
        let mut u = u.borrow_mut();
        u.strokes.retain(|_, s| !(owner.is_empty() || s.owner == owner));
        let keep: Vec<String> = u.order.iter().filter(|k| u.strokes.contains_key(*k)).cloned().collect();
        u.order = keep;
    });
    after_change();
}

fn draw(v: &Value) {
    let op = v["op"].as_str().unwrap_or_default();
    let id = v["id"].as_str().unwrap_or_default().to_string();
    match op {
        "begin" => {
            if ensure_draw_window().is_none() {
                return;
            }
            let (r, g, b) = crate::overlay::parse_color(v["c"].as_str().unwrap_or_default());
            let mut color = COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16);
            if color == KEY {
                color = COLORREF(0);
            }
            let s = Stroke {
                pts: crate::overlay::points(v),
                color,
                width: v["w"].as_f64().unwrap_or(0.004).clamp(0.0005, 0.05),
                owner: v["owner"].as_str().unwrap_or_default().into(),
                fade: v["fade"].as_f64().unwrap_or(0.0),
                expire: None,
            };
            UI.with(|u| {
                let mut u = u.borrow_mut();
                u.order.retain(|x| *x != id);
                u.order.push(id.clone());
                u.strokes.insert(id, s);
            });
        }
        "move" => UI.with(|u| {
            if let Some(s) = u.borrow_mut().strokes.get_mut(&id) {
                if s.pts.len() < 20_000 {
                    s.pts.extend(crate::overlay::points(v));
                }
            }
        }),
        "end" => UI.with(|u| {
            if let Some(s) = u.borrow_mut().strokes.get_mut(&id) {
                if s.fade > 0.0 {
                    s.expire = Some(Instant::now() + Duration::from_secs_f64(s.fade.min(600.0)));
                }
            }
        }),
        "del" => UI.with(|u| {
            let mut u = u.borrow_mut();
            u.strokes.remove(&id);
            u.order.retain(|x| *x != id);
        }),
        "clear" => return clear_strokes(v["owner"].as_str().unwrap_or_default()),
        _ => return,
    }
    after_change();
}

unsafe extern "system" fn draw_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
            // 先画到内存里再一次贴上去，免得闪
            let mem = CreateCompatibleDC(Some(dc));
            let bmp = CreateCompatibleBitmap(dc, w, h);
            let old_bmp = SelectObject(mem, bmp.into());
            let key = CreateSolidBrush(KEY);
            FillRect(mem, &rc, key);
            let _ = DeleteObject(key.into());
            let _ = UI.try_with(|u| {
                let Ok(u) = u.try_borrow() else { return };
                for id in &u.order {
                    let Some(s) = u.strokes.get(id) else { continue };
                    if s.pts.is_empty() {
                        continue;
                    }
                    let pw = ((s.width * h as f64).round() as u32).max(1);
                    let lb = LOGBRUSH { lbStyle: BS_SOLID, lbColor: s.color, lbHatch: 0 };
                    let pen = ExtCreatePen(PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_ROUND | PS_JOIN_ROUND, pw, &lb, None);
                    let old = SelectObject(mem, pen.into());
                    let mut pts: Vec<POINT> = s.pts.iter().map(|(x, y)| POINT { x: (x * w as f64).round() as i32, y: (y * h as f64).round() as i32 }).collect();
                    if pts.len() == 1 {
                        pts.push(POINT { x: pts[0].x + 1, y: pts[0].y });
                    }
                    let _ = Polyline(mem, &pts);
                    SelectObject(mem, old);
                    let _ = DeleteObject(pen.into());
                }
            });
            let _ = BitBlt(dc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ---------------- 钩子 ----------------

unsafe extern "system" fn kb_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        // 远程注入的按键（控制端发来的）照常放行，也不参与紧急解除键的判断
        if k.flags.0 & LLKHF_INJECTED.0 == 0 {
            let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let bit = match k.vkCode {
                0x11 | 0xA2 | 0xA3 => 1, // Ctrl
                0x12 | 0xA4 | 0xA5 => 2, // Alt
                0x10 | 0xA0 | 0xA1 => 4, // Shift
                _ => 0,
            };
            if bit != 0 {
                if down {
                    MODS.fetch_or(bit, Ordering::SeqCst);
                } else {
                    MODS.fetch_and(!bit, Ordering::SeqCst);
                }
            }
            if down && k.vkCode == 0x58 && MODS.load(Ordering::SeqCst) & 7 == 7 {
                let ctl = HWND(CTL.load(Ordering::SeqCst) as *mut _);
                let _ = PostMessageW(Some(ctl), WM_HOTKEY_HIT, WPARAM(0), LPARAM(0));
                return LRESULT(1);
            }
            if BLOCK.load(Ordering::SeqCst) {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && BLOCK.load(Ordering::SeqCst) {
        let m = &*(lp.0 as *const MSLLHOOKSTRUCT);
        if m.flags & LLMHF_INJECTED == 0 {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

// ---------------- 本机浮窗：谁在观看 / 控制这台电脑 ----------------
// 右下角一张带程序图标的卡片：标题、每个连接一行（谁 / 在做什么 / 几点开始 / 断开），多个连接时还有“全部断开”。
// 右上角的按钮把它折成一颗小胶囊（图标 + “远程连接中”），点一下再展开；有新的连接进来会自动展开。
// 整张卡可以拖着挪位置，挪过以后之后的展开 / 折叠都以右下角为准对齐。
// 有人“请求连接”（不知道密码，等本机的人同意，见 ask.rs）时也是这张卡片里的一行：谁、核对码，右边“拒绝”“接受”两个按钮。
// 本进程按物理像素工作（SetProcessDPIAware），尺寸按系统缩放比例放大，高分屏上字才不会小得看不清。

/// 浮窗里的一行：会话号、谁、在做什么、几点开始
#[derive(Clone)]
struct IndRow {
    sid: String,
    who: Vec<u16>,
    kind: String,
    since: Vec<u16>,
    /// 右边按钮上的字（连接是“断开”，配对码那一行是“关闭”）
    btn: Vec<u16>,
    /// 配对码那一行：第一行的字放大
    big: bool,
    /// “请求连接”那一行：右边是“拒绝”“接受”两个按钮，没有“断开”
    ask: bool,
}

/// 开始时刻（本地时间的 时:分）
fn hhmm(ms: u64) -> String {
    let mut st = windows::Win32::Foundation::SYSTEMTIME::default();
    // 只显示开始时刻：把 Unix 毫秒换成本地时间
    let ft = (ms as i64 + 11_644_473_600_000) * 10_000;
    let ft = windows::Win32::Foundation::FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
    let mut local = windows::Win32::Foundation::FILETIME::default();
    unsafe {
        let _ = windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime(&ft, &mut local);
        let _ = windows::Win32::System::Time::FileTimeToSystemTime(&local, &mut st);
    }
    format!("{:02}:{:02}", st.wHour, st.wMinute)
}

/// 浮窗上鼠标点到的东西
#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum IndHit {
    #[default]
    None,
    Kick(usize),
    KickAll,
    Toggle,
    /// “请求连接”那一行的按钮：第几行、是不是“接受”
    Ask(usize, bool),
}

// 尺寸（按 96 DPI 的逻辑像素，用时乘缩放比例）
const IND_W: i32 = 336;
const IND_HEAD: i32 = 58;
const IND_ROW: i32 = 54;
const IND_FOOT: i32 = 48;
const IND_PAD: i32 = 8;
const IND_MINI_W: i32 = 188;
const IND_MINI_H: i32 = 44;
const IND_MARGIN: i32 = 16;
/// 鼠标移出窗口（TrackMouseEvent 的回报；这版 windows 包没导出这个常量）
const WM_MOUSELEAVE: u32 = 0x02A3;

/// 系统缩放比例（本进程是“系统 DPI 感知”，拿到的就是主显示器的缩放）
fn ind_scale() -> f64 {
    unsafe {
        let dc = GetDC(None);
        let dpi = GetDeviceCaps(Some(dc), LOGPIXELSX);
        ReleaseDC(None, dc);
        if dpi > 0 { dpi as f64 / 96.0 } else { 1.0 }
    }
}

fn px(v: i32) -> i32 {
    let s = UI.with(|u| u.borrow().ind_scale);
    (v as f64 * if s > 0.0 { s } else { 1.0 }).round() as i32
}

/// 浮窗现在的大小（物理像素）
fn ind_size() -> (i32, i32) {
    let (n, conns, mini) = UI.with(|u| {
        let u = u.borrow();
        (u.ind_rows.len(), ind_conns(&u.ind_rows), u.ind_collapsed)
    });
    if mini {
        return (px(IND_MINI_W), px(IND_MINI_H));
    }
    (px(IND_W), px(IND_HEAD + IND_ROW * n as i32 + if conns > 1 { IND_FOOT } else { IND_PAD }))
}

/// 真正的连接有几个（“请求连接”那一行不算）：两个以上才有“全部断开”
fn ind_conns(rows: &[IndRow]) -> usize {
    rows.iter().filter(|r| !r.ask).count()
}

/// “请求连接”那一行的两个按钮：（拒绝, 接受）
fn ind_ask_buttons(i: usize) -> (RECT, RECT) {
    let w = px(IND_W);
    let top = px(IND_HEAD + IND_ROW * i as i32 + 13);
    (
        RECT { left: w - px(14 + 112), top, right: w - px(14 + 58), bottom: top + px(28) },
        RECT { left: w - px(14 + 54), top, right: w - px(14), bottom: top + px(28) },
    )
}

fn rect_has(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// 右上角的折叠按钮
fn ind_toggle_rect() -> RECT {
    let w = px(IND_W);
    RECT { left: w - px(40), top: px(14), right: w - px(12), bottom: px(42) }
}

/// 第 i 行的“断开”按钮；i == n 是底部的“全部断开”
fn ind_button(i: usize, n: usize) -> RECT {
    let w = px(IND_W);
    if i == n {
        let top = px(IND_HEAD + IND_ROW * n as i32 + 9);
        return RECT { left: w - px(14 + 100), top, right: w - px(14), bottom: top + px(30) };
    }
    let top = px(IND_HEAD + IND_ROW * i as i32 + 13);
    RECT { left: w - px(14 + 64), top, right: w - px(14), bottom: top + px(28) }
}

fn ind_hit(x: i32, y: i32) -> IndHit {
    let (n, mini, asks, conns) = UI.with(|u| {
        let u = u.borrow();
        (u.ind_rows.len(), u.ind_collapsed, u.ind_rows.iter().map(|r| r.ask).collect::<Vec<bool>>(), ind_conns(&u.ind_rows))
    });
    if mini {
        // 折起来时整颗胶囊就是“展开”按钮（拖动照样能挪位置，见 WM_MOUSEMOVE）
        return IndHit::Toggle;
    }
    if rect_has(&ind_toggle_rect(), x, y) {
        return IndHit::Toggle;
    }
    for i in 0..n {
        if asks[i] {
            let (deny, accept) = ind_ask_buttons(i);
            if rect_has(&deny, x, y) {
                return IndHit::Ask(i, false);
            }
            if rect_has(&accept, x, y) {
                return IndHit::Ask(i, true);
            }
        } else if rect_has(&ind_button(i, n), x, y) {
            return IndHit::Kick(i);
        }
    }
    if conns > 1 && rect_has(&ind_button(n, n), x, y) {
        return IndHit::KickAll;
    }
    IndHit::None
}

/// 按右下角对齐摆好（大小变了、刚建出来时调用），不超出那块屏幕的工作区
unsafe fn ind_place(hwnd: HWND) {
    let (w, h) = ind_size();
    let anchor = UI.with(|u| u.borrow().ind_anchor);
    let (mut right, mut bottom) = match anchor {
        Some(a) => a,
        None => {
            let mut wa = RECT::default();
            let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
            (wa.right - px(IND_MARGIN), wa.bottom - px(IND_MARGIN))
        }
    };
    let mon = MonitorFromPoint(POINT { x: right - 1, y: bottom - 1 }, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if GetMonitorInfoW(mon, &mut mi).as_bool() {
        let wa = mi.rcWork;
        right = right.clamp(wa.left + w, wa.right);
        bottom = bottom.clamp(wa.top + h, wa.bottom);
    }
    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), right - w, bottom - h, w, h, SWP_NOACTIVATE);
    let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, px(if UI.with(|u| u.borrow().ind_collapsed) { IND_MINI_H } else { 18 }), px(if UI.with(|u| u.borrow().ind_collapsed) { IND_MINI_H } else { 18 }));
    let _ = SetWindowRgn(hwnd, Some(rgn), true);
    let _ = InvalidateRect(Some(hwnd), None, false);
}

/// 程序图标（按要的边长从程序自己的资源里取，取到的是那个尺寸最合适的一张）
unsafe fn ind_icon(size: i32) -> Option<HICON> {
    if let Some((s, h)) = UI.with(|u| u.borrow().ind_icon) {
        if s == size {
            return Some(h);
        }
    }
    // 带界面的版本图标资源号是 32512（tauri 的约定），不带界面的版本是 1（win/noui.rc）
    for id in [32512u16, 1] {
        if let Ok(h) = LoadImageW(Some(hinst()), PCWSTR(id as usize as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
            let icon = HICON(h.0);
            UI.with(|u| u.borrow_mut().ind_icon = Some((size, icon)));
            return Some(icon);
        }
    }
    None
}

fn indicator(v: &Value) {
    let items = v["items"].as_array().cloned().unwrap_or_default();
    let rows: Vec<IndRow> = items
        .iter()
        .map(|it| IndRow {
            sid: it["sid"].as_str().unwrap_or_default().to_string(),
            who: wide(it["who"].as_str().filter(|s| !s.is_empty()).unwrap_or("未知")),
            kind: it["kind"].as_str().unwrap_or("").to_string(),
            since: wide(&match it["until"].as_u64() {
                // 核对码：对方的屏幕上也有一份，两个人可以核对是不是同一次请求
                _ if it["ask"] == true => format!(" · 核对码 {}", it["code"].as_str().unwrap_or("")),
                Some(t) => format!(" · {} 前有效", hhmm(t)),
                None => format!(" · {} 开始", hhmm(it["since"].as_u64().unwrap_or(0))),
            }),
            btn: wide(it["btn"].as_str().filter(|s| !s.is_empty()).unwrap_or("断开")),
            big: it["pair"] == true,
            ask: it["ask"] == true,
        })
        .collect();
    let (head, mini) = (v["head"].as_str().unwrap_or("").to_string(), v["mini"].as_str().unwrap_or("").to_string());
    let old = UI.with(|u| {
        let mut u = u.borrow_mut();
        // 有新的连接进来：自动展开，让坐在电脑前的人看清是谁
        if rows.iter().any(|r| !u.ind_rows.iter().any(|o| o.sid == r.sid)) {
            u.ind_collapsed = false;
        }
        u.ind_rows = rows.clone();
        u.ind_head = head;
        u.ind_mini = mini;
        u.ind_hover = IndHit::None;
        if u.ind_scale <= 0.0 {
            u.ind_scale = ind_scale();
        }
        if rows.is_empty() { u.ind.take() } else { None }
    });
    unsafe {
        if let Some(h) = old {
            let _ = DestroyWindow(h);
        }
        if rows.is_empty() {
            return;
        }
        let existing = UI.with(|u| u.borrow().ind);
        let hwnd = match existing {
            Some(w) => w,
            None => {
                let (w, h) = ind_size();
                let Ok(win) = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("SDIndicator"),
                    w!("SuperDesk 远程连接"),
                    WS_POPUP,
                    0,
                    0,
                    w,
                    h,
                    None,
                    None,
                    Some(hinst()),
                    None,
                ) else {
                    return;
                };
                // 浮窗照常进远控画面：以前设了 WDA_EXCLUDEFROMCAPTURE 不让控制端看到，结果有的采集方式下那块是黑的，
                // 有的看不见但它还盖在那儿——控制端点那一片点到的是这张看不见的卡片，像是“点不动”
                UI.with(|u| u.borrow_mut().ind = Some(win));
                win
            }
        };
        ind_place(hwnd);
        // 隐私屏开着时浮窗被遮住：先不显示，隐私屏关了由 tick 放出来
        let covered = UI.with(|u| !u.borrow().privacy.is_empty());
        let _ = ShowWindow(hwnd, if covered { SW_HIDE } else { SW_SHOWNOACTIVATE });
    }
}

/// 拖动结束后记下右下角的位置，之后展开 / 折叠都以它为准
unsafe fn ind_remember(hwnd: HWND) {
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_ok() {
        UI.with(|u| u.borrow_mut().ind_anchor = Some((rc.right, rc.bottom)));
    }
}

unsafe extern "system" fn ind_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let pt = || ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            let (x, y) = pt();
            UI.with(|u| u.borrow_mut().ind_press = Some((x, y, ind_hit(x, y))));
            SetCapture(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = pt();
            let press = UI.with(|u| u.borrow().ind_press);
            if let Some((px0, py0, hit)) = press {
                // 在按钮以外按下（或折起来的胶囊上）再拖开几个像素：交给系统挪窗口
                let far = (x - px0).abs() > px(4) || (y - py0).abs() > px(4);
                let draggable = matches!(hit, IndHit::None) || UI.with(|u| u.borrow().ind_collapsed);
                if far && draggable {
                    UI.with(|u| u.borrow_mut().ind_press = None);
                    let _ = ReleaseCapture();
                    SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
                    ind_remember(hwnd);
                    return LRESULT(0);
                }
            }
            let hit = ind_hit(x, y);
            let changed = UI.with(|u| {
                let mut u = u.borrow_mut();
                let c = u.ind_hover != hit;
                u.ind_hover = hit;
                c
            });
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut tme);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            UI.with(|u| u.borrow_mut().ind_hover = IndHit::None);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hover = UI.with(|u| u.borrow().ind_hover);
            let cur = if hover == IndHit::None { IDC_ARROW } else { IDC_HAND };
            if let Ok(c) = LoadCursorW(None, cur) {
                SetCursor(Some(c));
            }
            LRESULT(1)
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let (x, y) = pt();
            let Some((_, _, hit)) = UI.with(|u| u.borrow_mut().ind_press.take()) else { return LRESULT(0) };
            if hit != ind_hit(x, y) {
                return LRESULT(0);
            }
            match hit {
                IndHit::Toggle => {
                    UI.with(|u| {
                        let mut u = u.borrow_mut();
                        u.ind_collapsed = !u.ind_collapsed;
                        u.ind_hover = IndHit::None;
                    });
                    ind_place(hwnd);
                }
                IndHit::Kick(i) => {
                    if let Some(sid) = UI.with(|u| u.borrow().ind_rows.get(i).map(|r| r.sid.clone())) {
                        crate::overlay::emit(json!({ "ev": "kick", "sid": sid }));
                    }
                }
                IndHit::KickAll => crate::overlay::emit(json!({ "ev": "kick", "sid": "" })),
                IndHit::Ask(i, ok) => {
                    // “请求连接”的回答：行的编号是 ask:<请求号>
                    if let Some(row) = UI.with(|u| u.borrow().ind_rows.get(i).map(|r| r.sid.clone())) {
                        if let Some(sid) = row.strip_prefix("ask:") {
                            crate::overlay::emit(json!({ "ev": "ask", "sid": sid, "ok": ok }));
                        }
                    }
                }
                IndHit::None => {}
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            UI.with(|u| u.borrow_mut().ind_press = None);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            // 先画在内存里再一次贴上去，悬停变色时不闪
            let mem = CreateCompatibleDC(Some(dc));
            let bmp = CreateCompatibleBitmap(dc, rc.right, rc.bottom);
            let old_bmp = SelectObject(mem, bmp.into());
            paint_indicator(mem, &rc);
            let _ = BitBlt(dc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// 浮窗的配色（0xRRGGBB），跟主界面的深浅色走
struct IndColors {
    bg: u32,
    border: u32,
    title: u32,
    text: u32,
    muted: u32,
    line: u32,
    btn: u32,
    btn_hover: u32,
    danger: u32,
}

fn ind_colors() -> IndColors {
    if crate::overlay::ui_dark() {
        IndColors { bg: 0x1A1D23, border: 0x343A45, title: 0xFFFFFF, text: 0xE6E9EE, muted: 0x8B94A3, line: 0x2A2F38, btn: 0x2A3039, btn_hover: 0x3A2328, danger: 0xFF6B6F }
    } else {
        IndColors { bg: 0xFFFFFF, border: 0xDCD8D4, title: 0x1A1C20, text: 0x24262B, muted: 0x6B7280, line: 0xECE9E6, btn: 0xF1EFED, btn_hover: 0xFCE8E8, danger: 0xD93036 }
    }
}

/// 每种连接一个颜色：控制偏红、观看偏蓝、传文件 / 终端偏绿
fn kind_color(kind: &str, dark: bool) -> u32 {
    match kind {
        "控制" => if dark { 0xFF8A80 } else { 0xC62828 },
        "观看" => if dark { 0x7CB8FF } else { 0x1E6FD9 },
        "请求连接" => if dark { 0xFFB454 } else { 0xB45309 },
        _ => if dark { 0x5FD39A } else { 0x1B8A50 },
    }
}

unsafe fn paint_indicator(dc: HDC, rc: &RECT) {
    let c = ind_colors();
    let dark = crate::overlay::ui_dark();
    let (rows, mini, hover, head_text, mini_text) = UI.with(|u| {
        let u = u.borrow();
        (u.ind_rows.clone(), u.ind_collapsed, u.ind_hover, u.ind_head.clone(), u.ind_mini.clone())
    });
    let n = rows.len();
    let conns = ind_conns(&rows);
    let fill = |r: &RECT, col: u32| {
        let b = CreateSolidBrush(rgb(col));
        FillRect(dc, r, b);
        let _ = DeleteObject(b.into());
    };
    let round = |r: &RECT, rad: i32, fill_col: Option<u32>, pen_col: Option<u32>| {
        let pen = match pen_col {
            Some(p) => CreatePen(PS_SOLID, px(1).max(1), rgb(p)),
            None => CreatePen(PS_NULL, 0, COLORREF(0)),
        };
        let brush = match fill_col {
            Some(f) => CreateSolidBrush(rgb(f)),
            None => HBRUSH(GetStockObject(NULL_BRUSH).0),
        };
        let op = SelectObject(dc, pen.into());
        let ob = SelectObject(dc, brush.into());
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, rad, rad);
        SelectObject(dc, op);
        SelectObject(dc, ob);
        let _ = DeleteObject(pen.into());
        if fill_col.is_some() {
            let _ = DeleteObject(brush.into());
        }
    };
    let font = |size: i32, weight: i32| CreateFontW(-px(size), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Microsoft YaHei UI"));
    let text = |s: &[u16], r: RECT, col: u32, flags: DRAW_TEXT_FORMAT| {
        SetTextColor(dc, rgb(col));
        let mut t = s.to_vec();
        let mut r = r;
        DrawTextW(dc, &mut t, &mut r, flags | DT_SINGLELINE | DT_NOPREFIX);
    };
    // 程序图标，右下角一颗绿点表示“连接中”
    let logo = |x: i32, y: i32, size: i32| {
        match ind_icon(size) {
            Some(icon) => {
                let _ = DrawIconEx(dc, x, y, icon, size, size, 0, None, DI_NORMAL);
            }
            None => round(&RECT { left: x, top: y, right: x + size, bottom: y + size }, size / 3, Some(0xA32931), None),
        }
        let d = px(9);
        let (dx, dy) = (x + size - d + px(2), y + size - d + px(2));
        let ring = px(2);
        round(&RECT { left: dx - ring, top: dy - ring, right: dx + d + ring, bottom: dy + d + ring }, d + ring * 2, Some(c.bg), None);
        round(&RECT { left: dx, top: dy, right: dx + d, bottom: dy + d }, d, Some(0x2FB344), None);
    };
    fill(rc, c.bg);
    SetBkMode(dc, TRANSPARENT);
    let f_title = font(14, 700);
    let f_sub = font(12, 400);
    let f_who = font(13, 600);
    let f_btn = font(12, 400);
    let f_big = font(17, 700);
    let old_font = SelectObject(dc, f_title.into());
    let flags_l = DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS;
    if mini {
        let rad = rc.bottom;
        round(&RECT { left: 0, top: 0, right: rc.right, bottom: rc.bottom }, rad, Some(if hover == IndHit::Toggle { c.btn } else { c.bg }), Some(c.border));
        logo(px(10), px(10), px(24));
        SelectObject(dc, f_who.into());
        let label = if !mini_text.is_empty() { mini_text } else if n > 1 { format!("远程连接中 · {n}") } else { "远程连接中".to_string() };
        text(&wide(&label), RECT { left: px(44), top: 0, right: rc.right - px(30), bottom: rc.bottom }, c.text, flags_l);
        // 右边一个朝上的小箭头：点一下展开
        let pen = CreatePen(PS_SOLID, px(2).max(1), rgb(c.muted));
        let op = SelectObject(dc, pen.into());
        let (cx, cy) = (rc.right - px(18), rc.bottom / 2);
        let pts = [POINT { x: cx - px(5), y: cy + px(3) }, POINT { x: cx, y: cy - px(2) }, POINT { x: cx + px(5), y: cy + px(3) }];
        let _ = Polyline(dc, &pts);
        SelectObject(dc, op);
        let _ = DeleteObject(pen.into());
    } else {
        round(&RECT { left: 0, top: 0, right: rc.right, bottom: rc.bottom }, px(18), None, Some(c.border));
        // 头部：图标、程序名、状态
        logo(px(14), px(15), px(28));
        text(&wide("SuperDesk"), RECT { left: px(52), top: px(11), right: rc.right - px(48), bottom: px(31) }, c.title, flags_l);
        SelectObject(dc, f_sub.into());
        let sub = if !head_text.is_empty() { head_text } else if n == 1 { "这台电脑正在被远程连接".to_string() } else { format!("这台电脑有 {n} 个远程连接") };
        text(&wide(&sub), RECT { left: px(52), top: px(30), right: rc.right - px(48), bottom: px(48) }, c.muted, flags_l);
        // 折叠按钮：一条短横线，悬停时垫个底
        let tr = ind_toggle_rect();
        if hover == IndHit::Toggle {
            round(&tr, px(8), Some(c.btn), None);
        }
        let pen = CreatePen(PS_SOLID, px(2).max(1), rgb(c.muted));
        let op = SelectObject(dc, pen.into());
        let (cx, cy) = ((tr.left + tr.right) / 2, (tr.top + tr.bottom) / 2);
        let _ = MoveToEx(dc, cx - px(6), cy, None);
        let _ = LineTo(dc, cx + px(6), cy);
        SelectObject(dc, op);
        let _ = DeleteObject(pen.into());
        fill(&RECT { left: px(14), top: px(IND_HEAD) - px(1), right: rc.right - px(14), bottom: px(IND_HEAD) }, c.line);
        // 每个连接一行：上面是谁，下面是在做什么、几点开始；右边“断开”
        for (i, r) in rows.iter().enumerate() {
            let top = px(IND_HEAD + IND_ROW * i as i32);
            let right = rc.right - px(14 + if r.ask { 112 } else { 64 } + 12);
            if i > 0 {
                fill(&RECT { left: px(14), top, right: rc.right - px(14), bottom: top + px(1).max(1) }, c.line);
            }
            SelectObject(dc, if r.big { f_big } else { f_who }.into());
            text(&r.who, RECT { left: px(14), top: top + px(if r.big { 6 } else { 9 }), right, bottom: top + px(29) }, c.text, flags_l);
            SelectObject(dc, f_sub.into());
            let kind = wide(&r.kind);
            let mut sz = windows::Win32::Foundation::SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &kind, &mut sz);
            let line = RECT { left: px(14), top: top + px(29), right, bottom: top + px(46) };
            text(&kind, line, kind_color(&r.kind, dark), flags_l);
            text(&r.since, RECT { left: line.left + sz.cx, ..line }, c.muted, flags_l);
            if r.ask {
                // 两个按钮：拒绝（悬停变红）、接受（实心的绿色）
                let (deny, accept) = ind_ask_buttons(i);
                let on_deny = hover == IndHit::Ask(i, false);
                round(&deny, px(8), Some(if on_deny { c.btn_hover } else { c.btn }), None);
                round(&accept, px(8), Some(if hover == IndHit::Ask(i, true) { 0x24963A } else { 0x2FB344 }), None);
                SelectObject(dc, f_btn.into());
                text(&wide("拒绝"), deny, if on_deny { c.danger } else { c.text }, DT_CENTER | DT_VCENTER);
                text(&wide("接受"), accept, 0xFFFFFF, DT_CENTER | DT_VCENTER);
                continue;
            }
            let b = ind_button(i, n);
            let on = hover == IndHit::Kick(i);
            round(&b, px(8), Some(if on { c.btn_hover } else { c.btn }), None);
            SelectObject(dc, f_btn.into());
            text(&r.btn, b, if on && !r.big { c.danger } else { c.text }, DT_CENTER | DT_VCENTER);
        }
        if conns > 1 {
            let top = px(IND_HEAD + IND_ROW * n as i32);
            fill(&RECT { left: px(14), top, right: rc.right - px(14), bottom: top + px(1).max(1) }, c.line);
            let b = ind_button(n, n);
            let on = hover == IndHit::KickAll;
            round(&b, px(8), Some(if on { c.btn_hover } else { c.btn }), None);
            SelectObject(dc, f_btn.into());
            text(&wide("全部断开"), b, if on { c.danger } else { c.text }, DT_CENTER | DT_VCENTER);
        }
    }
    SelectObject(dc, old_font);
    for f in [f_title, f_sub, f_who, f_btn, f_big] {
        let _ = DeleteObject(f.into());
    }
}

/// 0xRRGGBB → GDI 的 COLORREF（0x00BBGGRR）
fn rgb(c: u32) -> COLORREF {
    COLORREF(((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff))
}

/// 隐私屏底色：纯黑 / 主题渐变（自上而下分 64 段）/ 自定义图片（等比铺满、居中裁切）
unsafe fn paint_privacy_bg(dc: HDC, rc: &RECT) {
    let (theme, image) = UI.try_with(|u| u.try_borrow().map(|u| (u.theme, u.image.clone())).unwrap_or((None, None))).unwrap_or((None, None));
    let black = CreateSolidBrush(COLORREF(0));
    FillRect(dc, rc, black);
    let _ = DeleteObject(black.into());
    let h = rc.bottom - rc.top;
    if let Some(img) = image {
        let (data, iw, ih) = (&img.0, img.1, img.2);
        let (sw, sh) = ((rc.right - rc.left) as f64, h as f64);
        // 等比放大到盖满屏幕，多出来的部分从源图两边裁掉
        let scale = (sw / iw as f64).max(sh / ih as f64);
        let (cw, ch) = ((sw / scale).round() as i32, (sh / scale).round() as i32);
        let (cx, cy) = ((iw - cw) / 2, (ih - ch) / 2);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: iw, biHeight: -ih, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        SetStretchBltMode(dc, HALFTONE);
        // 自上而下的位图：源矩形的 y 从底部量（StretchDIBits 对负高度位图的约定）
        StretchDIBits(dc, rc.left, rc.top, rc.right - rc.left, h, cx, ih - cy - ch, cw, ch, Some(data.as_ptr() as *const _), &bmi, DIB_RGB_COLORS, SRCCOPY);
        return;
    }
    if let Some((top, bottom)) = theme {
        let steps = 64;
        for i in 0..steps {
            let t = i as f64 / (steps - 1) as f64;
            let mix = |sh: u32| (((top >> sh) & 255) as f64 * (1.0 - t) + ((bottom >> sh) & 255) as f64 * t) as u32;
            let c = (mix(16) << 16) | (mix(8) << 8) | mix(0);
            let b = CreateSolidBrush(rgb(c));
            let r = RECT { left: rc.left, top: rc.top + h * i / steps, right: rc.right, bottom: rc.top + h * (i + 1) / steps };
            FillRect(dc, &r, b);
            let _ = DeleteObject(b.into());
        }
    }
}

/// 读隐私屏保图片，解成自上而下的 BGRA
fn load_image(path: &str) -> Option<(Vec<u8>, i32, i32)> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.starts_with(&[0x89, 0x50]) {
        let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
        dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut r = dec.read_info().ok()?;
        let mut buf = vec![0; r.output_buffer_size()?];
        let info = r.next_frame(&mut buf).ok()?;
        let (w, h) = (info.width as usize, info.height as usize);
        let ch = match info.color_type {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            png::ColorType::GrayscaleAlpha => 2,
            _ => 1,
        };
        let mut out = Vec::with_capacity(w * h * 4);
        for px in buf[..w * h * ch].chunks(ch) {
            let (r, g, b) = if ch >= 3 { (px[0], px[1], px[2]) } else { (px[0], px[0], px[0]) };
            out.extend_from_slice(&[b, g, r, 255]);
        }
        return Some((out, w as i32, h as i32));
    }
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(bytes), opts);
    let px = dec.decode().ok()?;
    let (w, h) = dec.dimensions()?;
    Some((px, w as i32, h as i32))
}
