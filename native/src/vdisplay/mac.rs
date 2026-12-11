//! macOS 虚拟屏：系统私有接口 CGVirtualDisplay（macOS 11 起有，网易 UU、BetterDisplay、Chromium 测试都在用）。
//!
//! - 虚拟屏只在持有 CGVirtualDisplay 对象期间存在；进程退出时系统自动把它拿掉，不会残留。
//! - 虚拟屏是一块独立的扩展屏：Mac 原来的桌面和窗口都不动，会话的采集和键鼠切到这块屏上
//!   （以前让物理屏“镜像”它；镜像的代码还留着，只有命令行自测用得到）。
//! - 只有物理屏时的分辨率切换也在这里（系统已有模式），“只对本程序有效”，程序退出系统自动恢复。
//! - macOS 27 实测：系统按模式表生成虚拟屏的身份，没见过的身份第一次接上要十秒左右，见过的 0.1 秒，
//!   所以模式表尽量不变，切分辨率靠选表里的模式。
//! - 横竖互换不拆屏（macOS 27 实测）：建屏时最大像素给方形（3840×3840）；模式表里横竖两种方向都登记，
//!   但系统只让切到“和表里第一项同方向”的模式（切反方向的报 1001）。所以换方向时对同一块屏重发一份
//!   “目标方向排前面”的模式表，再让辅助进程去切：显示器编号和位置都不变，约 1.5 秒，竖向照样有 2 倍高清。
use std::ffi::{c_char, c_void};
use std::sync::Mutex;

type Id = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Pt {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Sz {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    origin: Pt,
    size: Sz,
}

#[link(name = "Foundation", kind = "framework")]
extern "C" {}
#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}
extern "C" {
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> Id;
}
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayMirrorsDisplay(display: u32) -> u32;
    fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayIsBuiltin(d: u32) -> u32;
    fn CGDisplayIsActive(d: u32) -> u32;
    fn CGDisplayCopyDisplayMode(display: u32) -> Id;
    fn CGDisplayCopyAllDisplayModes(display: u32, options: Id) -> Id;
    fn CGDisplayModeGetPixelWidth(mode: Id) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: Id) -> usize;
    fn CGDisplayModeGetWidth(mode: Id) -> usize;
    fn CGDisplayModeIsUsableForDesktopGUI(mode: Id) -> bool;
    fn CGDisplayModeGetIOFlags(mode: Id) -> u32;
    fn CGDisplayScreenSize(display: u32) -> Sz;
    fn CGDisplayModeRelease(mode: Id);
    fn CGBeginDisplayConfiguration(cfg: *mut Id) -> i32;
    fn CGConfigureDisplayMirrorOfDisplay(cfg: Id, display: u32, master: u32) -> i32;
    fn CGConfigureDisplayOrigin(cfg: Id, display: u32, x: i32, y: i32) -> i32;
    fn CGConfigureDisplayWithDisplayMode(cfg: Id, display: u32, mode: Id, options: Id) -> i32;
    fn CGDisplayBounds(display: u32) -> Rect;
    fn CGCompleteDisplayConfiguration(cfg: Id, option: u32) -> i32;
    fn CGCancelDisplayConfiguration(cfg: Id) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(a: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(a: *const c_void, i: isize) -> *const c_void;
    fn CFRelease(p: *const c_void);
    fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, ret: u8) -> i32;
    static kCFRunLoopDefaultMode: *const c_void;
}
extern "C" {
    fn pthread_main_np() -> i32;
}

/// 只对本程序有效：程序退出系统自动恢复
const CONFIGURE_FOR_APP_ONLY: u32 = 0;
const CONFIGURE_FOR_SESSION: u32 = 1;
static IN_HELPER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 辅助进程报回来的虚拟屏实际像素：（显示器号, 宽, 高）
static KNOWN: Mutex<Vec<(u32, u32, u32)>> = Mutex::new(Vec::new());
/// 我们建的虚拟屏：（显示器号, 是否 HiDPI）——单独放，枚举显示器时读它不用碰 VIRTS 锁
static OURS: Mutex<Vec<(u32, bool)>> = Mutex::new(Vec::new());
/// 这台手机各档“显示大小”的尺寸（像素）：建屏时一起登记进模式表，换档只切模式，不重建（见 fit::tier_targets）
static EXTRA: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());

pub fn set_extra(v: Vec<(u32, u32)>) {
    *EXTRA.lock().unwrap() = v;
}

/// 一个模式放不放得进模式表：按它自己的方向，长边不超过 3840、短边不超过 2160
fn fits(m: (u32, u32)) -> bool {
    let (mw, mh) = if m.1 > m.0 { (MAX_SHORT, MAX_LONG) } else { (MAX_LONG, MAX_SHORT) };
    m.0 <= mw && m.1 <= mh
}

/// 模式表：基础分辨率 + 这台手机的各档 + 这次要的。横竖两种方向都登记，目标方向（portrait）的排在前面——
/// 系统只让切到和第一项同方向的模式，换方向时重发一份顺序倒过来的表就行，不用拆屏
fn table(portrait: bool, w: u32, h: u32) -> Vec<(u32, u32)> {
    let extra: Vec<(u32, u32)> = EXTRA.lock().unwrap().iter().copied().chain([(w, h)]).collect();
    let mut modes = Vec::new();
    for dir in [portrait, !portrait] {
        for m in base_modes(dir).into_iter().chain(extra.iter().copied().filter(|m| (m.1 > m.0) == dir)) {
            if fits(m) && !modes.contains(&m) {
                modes.push(m);
            }
        }
    }
    modes
}

/// 被控端进程查不到模式时（见 helper_main 的说明），虚拟屏的实际像素：
/// 先用辅助进程报回来的；没有就按 HiDPI 算（点数 × 2）。不是我们的虚拟屏返回 None
pub fn pixel_size(id: u32, pts: (f64, f64)) -> Option<(u32, u32)> {
    if let Some(k) = KNOWN.lock().unwrap().iter().find(|k| k.0 == id) {
        return Some((k.1, k.2));
    }
    let o = OURS.lock().unwrap().iter().find(|o| o.0 == id).copied();
    o.map(|o| {
        let (w, h) = (pts.0 as u32, pts.1 as u32);
        // 乘 2 之后超出模式表的上限（按这个模式自己的方向：长边 3840、短边 2160），说明系统给的其实是 1 倍模式：
        // 乘了会超出硬件编码上限，不乘
        if o.1 && fits((w * 2, h * 2)) {
            (w * 2, h * 2)
        } else {
            (w, h)
        }
    })
}

/// 辅助进程入口：`--vd-mode 显示器号 宽 高 hidpi(0/1) 可退而求其次(0/1) 次数`，结果按一行 JSON 打出来。
///
/// 为什么要另起进程：被控端主线程一直在跑网络事件循环，不处理系统的显示器变更通知，进程里那份显示器信息
/// 就停在启动时——后来建的虚拟屏，它连当前模式都查不到（日志里“模式表 0”），等多久都一样。
/// 新起的进程一开始就能看到这块屏和它的全部模式；在它的主线程上等，也收得到后续的变更
pub fn helper_main(args: &[String]) -> String {
    IN_HELPER.store(true, std::sync::atomic::Ordering::Relaxed);
    let n = |i: usize| args.get(i).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let (id, w, h, hidpi, approx, tries) = (n(0), n(1), n(2), n(3) == 1, n(4) == 1, n(5).clamp(1, 600));
    let px = || unsafe {
        let m = CGDisplayCopyDisplayMode(id);
        if m.is_null() {
            return (0, 0);
        }
        let r = (CGDisplayModeGetPixelWidth(m) as u32, CGDisplayModeGetPixelHeight(m) as u32);
        CGDisplayModeRelease(m);
        r
    };
    match select_mode(id, w, h, hidpi, tries, approx) {
        Ok(exact) => {
            let (pw, ph) = px();
            serde_json::json!({ "ok": true, "exact": exact, "pw": pw, "ph": ph, "now": cur_desc(id) }).to_string()
        }
        Err(e) => serde_json::json!({ "ok": false, "err": e, "now": cur_desc(id) }).to_string(),
    }
}

/// 让辅助进程去切模式（见 helper_main）。返回 Ok(true) 正好切上、Ok(false) 切到了最接近的
fn select_ext(id: u32, w: u32, h: u32, hidpi: bool, tries: u32, approx: bool) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| format!("找不到程序自身：{e}"))?;
    let out = std::process::Command::new(exe)
        .args(["--vd-mode", &id.to_string(), &w.to_string(), &h.to_string(), if hidpi { "1" } else { "0" }, if approx { "1" } else { "0" }, &tries.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("辅助进程没起来：{e}"))?;
    let line = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = line.lines().rev().find_map(|l| serde_json::from_str(l).ok()).ok_or_else(|| format!("辅助进程没有结果（{}）", out.status))?;
    if v["ok"] == true {
        let exact = v["exact"] == true;
        let (pw, ph) = (v["pw"].as_u64().unwrap_or(0) as u32, v["ph"].as_u64().unwrap_or(0) as u32);
        if pw > 0 && ph > 0 {
            KNOWN.lock().unwrap().retain(|k| k.0 != id);
            KNOWN.lock().unwrap().push((id, pw, ph));
        }
        log::info!("虚拟屏 {id} 切到 {w}×{h}{}；{}", if exact { "" } else { "（最接近的）" }, v["now"].as_str().unwrap_or(""));
        Ok(exact)
    } else {
        Err(format!("{}；{}", v["err"].as_str().unwrap_or("切换失败"), v["now"].as_str().unwrap_or("")))
    }
}

unsafe fn sel(name: &str) -> Id {
    let s = std::ffi::CString::new(name).unwrap();
    sel_registerName(s.as_ptr())
}
unsafe fn cls(name: &str) -> Id {
    let s = std::ffi::CString::new(name).unwrap();
    objc_getClass(s.as_ptr())
}
unsafe fn msg<F: Copy>() -> F {
    debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<usize>());
    std::mem::transmute_copy(&(objc_msgSend as unsafe extern "C" fn()))
}
unsafe fn send(obj: Id, s: &str) -> Id {
    let f: unsafe extern "C" fn(Id, Id) -> Id = msg();
    f(obj, sel(s))
}
unsafe fn send_u32(obj: Id, s: &str, v: u32) {
    let f: unsafe extern "C" fn(Id, Id, u32) = msg();
    f(obj, sel(s), v)
}
unsafe fn send_id(obj: Id, s: &str, v: Id) {
    let f: unsafe extern "C" fn(Id, Id, Id) = msg();
    f(obj, sel(s), v)
}
unsafe fn send_pt(obj: Id, s: &str, v: Pt) {
    let f: unsafe extern "C" fn(Id, Id, Pt) = msg();
    f(obj, sel(s), v)
}
unsafe fn nsstring(s: &str) -> Id {
    let c = std::ffi::CString::new(s).unwrap();
    let f: unsafe extern "C" fn(Id, Id, *const c_char) -> Id = msg();
    f(cls("NSString"), sel("stringWithUTF8String:"), c.as_ptr())
}

struct Virt {
    /// 所属会话键（多副屏时每个会话一块；单屏或手动虚拟屏用 "_default"）
    key: String,
    serial: u32,
    /// CGVirtualDisplay 对象（已 retain）。放掉它虚拟屏就没了
    obj: usize,
    id: u32,
    size: (u32, u32),
    hidpi: bool,
    /// size 这个模式是不是正好切上了（没切上时是最接近的、或者还在后台等模式表）
    exact: bool,
    /// 后台线程（late_select）还在为 size 等模式表
    late: bool,
    /// 下发给它的模式表（像素）
    modes: Vec<(u32, u32)>,
    /// 镜像到虚拟屏上的物理屏
    mirrored: Vec<u32>,
}

static VIRTS: Mutex<Vec<Virt>> = Mutex::new(Vec::new());
/// 留着备用的那块虚拟屏：会话结束 / 锁屏时不拆（拆了下次要重建，各块屏跟着重新排布、黑一下），先放在这里，
/// 下一次要屏时直接接手（见 enable_for）。它不在 VIRTS 里，所以“有没有虚拟屏”“会话该看哪块屏”都当它不存在；
/// 仍记在 OURS 里，所以不会被当成物理屏。本机有人解锁使用时由 vdisplay::park_watch 拆掉
static PARKED: Mutex<Option<Virt>> = Mutex::new(None);

/// 把会话自己的虚拟屏留作备用（公用的 "_default" 不留）。已经有一块备用的就不再留。返回留下了没有
pub fn park_session_screens() -> bool {
    let mut g = VIRTS.lock().unwrap();
    let mut p = PARKED.lock().unwrap();
    if p.is_some() {
        return false;
    }
    let Some(i) = g.iter().position(|v| v.key != "_default" && v.mirrored.is_empty()) else { return false };
    let mut v = g.remove(i);
    KNOWN.lock().unwrap().retain(|k| k.0 != v.id);
    log::info!("虚拟屏 {}（{}）留作备用，不拆", v.id, v.key);
    v.late = false;
    *p = Some(v);
    true
}

pub fn has_parked() -> bool {
    PARKED.lock().unwrap().is_some()
}

/// 备用的那块虚拟屏的编号（控制端的屏幕标签上标“备用”、给它一个 × 手动拆）
pub fn parked_id() -> Option<u32> {
    PARKED.lock().unwrap().as_ref().map(|v| v.id)
}

/// 拆掉备用的虚拟屏
pub fn unpark(why: &str) {
    if let Some(v) = PARKED.lock().unwrap().take() {
        OURS.lock().unwrap().retain(|o| o.0 != v.id);
        unsafe { send(v.obj as Id, "release") };
        log::info!("备用的虚拟屏 {} 已移除（{why}）", v.id);
    }
}
/// 只有物理屏时改过分辨率：记下主屏原来的模式（已 retain），会话结束恢复
static PHYS_ORIG: Mutex<Option<(u32, usize)>> = Mutex::new(None);

/// 建屏时报给系统的最大像素（定死，之后换分辨率不能超过它）：给方形的，横竖互换就不用拆屏重建
const MAX_SIDE: u32 = 3840;
/// 模式表里每个模式的上限：按它自己的方向，长边 / 短边
const MAX_LONG: u32 = 3840;
const MAX_SHORT: u32 = 2160;

pub fn supported() -> Result<(), String> {
    if unsafe { cls("CGVirtualDisplay") }.is_null() {
        return Err("这个 macOS 版本没有虚拟屏接口（需要 macOS 11 以上）".into());
    }
    Ok(())
}

fn online_displays() -> Vec<u32> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    if unsafe { CGGetOnlineDisplayList(16, ids.as_mut_ptr(), &mut n) } != 0 {
        return Vec::new();
    }
    ids[..n as usize].to_vec()
}

/// 有没有真的显示器（排除我们自己建的虚拟屏）
pub fn has_physical() -> bool {
    let ours = OURS.lock().unwrap().clone();
    online_displays()
        .into_iter()
        .any(|d| !ours.iter().any(|o| o.0 == d) && unsafe { CGDisplayIsActive(d) != 0 || CGDisplayIsBuiltin(d) != 0 })
}

pub fn active_id() -> Option<u32> {
    VIRTS.lock().unwrap().first().map(|v| v.id)
}

pub fn active_id_for(key: &str) -> Option<u32> {
    VIRTS.lock().unwrap().iter().find(|v| v.key == key).map(|v| v.id)
}

/// 这块显示器是不是我们建的虚拟屏
pub fn is_ours(id: u32) -> bool {
    OURS.lock().unwrap().iter().any(|o| o.0 == id)
}

/// 虚拟屏的基础模式表里某一个方向的那一半：这个方向、不超过上限的常用分辨率，顺序固定（整张表见 table）。
/// 系统按模式表生成这块屏的身份（EDID），表一变就当成一块没见过的新屏，第一次接上要十秒左右
/// （macOS 27 实测；见过的屏 0.1 秒）。所以表尽量不变，切分辨率靠选表里的模式
pub fn base_modes(portrait: bool) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for m in crate::vdisplay::fit::preset_modes() {
        if (m.1 > m.0) == portrait && fits(m) && !out.contains(&m) {
            out.push(m);
        }
    }
    out
}

/// 虚拟屏的刷新率（Hz）
const VIRT_HZ: f64 = 120.0;

unsafe fn make_settings(modes: &[(u32, u32)], hidpi: bool, both: bool) -> Id {
    let settings = send(send(cls("CGVirtualDisplaySettings"), "alloc"), "init");
    send_u32(settings, "setHiDPI:", hidpi as u32);
    let arr = send(send(cls("NSMutableArray"), "alloc"), "init");
    let f: unsafe extern "C" fn(Id, Id, u32, u32, f64) -> Id = msg();
    // HiDPI 时系统对模式表里的宽高怎么理解没有文档：有的系统版本按“点”（像素 = 2 倍），有的按像素、
    // 再自动派生一半点数的 2 倍模式。两种都放进去，保证总有一个“像素 w×h、点数一半”的模式可选
    let mut list: Vec<(u32, u32)> = Vec::new();
    for &(w, h) in modes {
        if hidpi {
            for m in [(w / 2, h / 2), (w, h)] {
                if (both || m == (w / 2, h / 2)) && !list.contains(&m) {
                    list.push(m);
                }
            }
        } else if !list.contains(&(w, h)) {
            list.push((w, h));
        }
    }
    // 一律按 120Hz 注册：控制端选 120 帧时虚拟屏要真按 120Hz 刷新，屏幕采集才拿得到 120 帧
    // （实测 M4 / macOS 27：2560×1440、3840×2160 的 120Hz 都接受，采集 110–118 帧/秒）。
    // 选 60 帧时采集按 60 帧限速（mac_vt 的 minimum_frame_interval），不会多采
    for (pw, ph) in list {
        let mode = f(send(cls("CGVirtualDisplayMode"), "alloc"), sel("initWithWidth:height:refreshRate:"), pw, ph, VIRT_HZ);
        send_id(arr, "addObject:", mode);
        send(mode, "release");
    }
    send_id(settings, "setModes:", arr);
    send(arr, "release");
    settings
}

unsafe fn apply(obj: Id, modes: &[(u32, u32)], hidpi: bool) -> bool {
    let f: unsafe extern "C" fn(Id, Id, Id) -> i8 = msg();
    // 两种尺寸都放的表被拒（全尺寸那几项超过最大像素）就退回只放点数的表
    for both in if hidpi { &[true, false][..] } else { &[false][..] } {
        let settings = make_settings(modes, hidpi, *both);
        let ok = f(obj, sel("applySettings:"), settings) != 0;
        send(settings, "release");
        if ok {
            return true;
        }
        log::warn!("虚拟屏不接受这组模式（{}），换一组", if *both { "点数 + 像素" } else { "点数" });
    }
    false
}

/// 把虚拟屏切到模式表里的某个分辨率（像素）。屏刚接上时模式表可能还没就绪，稍等重试。
/// 返回 true：切到了要的模式；false：等满了也没有，退而求其次切到了最接近的
/// `approx`：等满了还没有时，可不可以退而求其次
fn select_mode(id: u32, w: u32, h: u32, hidpi: bool, tries: u32, approx: bool) -> Result<bool, String> {
    // HiDPI：像素是 w×h、点数是它的一半（比如手机 1080×2400 像素按 540×1200 点排布，字大小和手机上差不多）。
    // 不是 HiDPI：点数等于像素
    let want_pts = if hidpi { (w / 2, h / 2) } else { (w, h) };
    let is_it = |m: Id| unsafe { (CGDisplayModeGetPixelWidth(m) as u32, CGDisplayModeGetPixelHeight(m) as u32) == (w, h) && (CGDisplayModeGetWidth(m) as u32, CGDisplayModeGetHeight(m) as u32) == want_pts };
    for i in 0..tries {
        let last = approx && i + 1 == tries;
        unsafe {
            let cur = CGDisplayCopyDisplayMode(id);
            if !cur.is_null() {
                let ok = is_it(cur);
                CGDisplayModeRelease(cur);
                if ok {
                    return Ok(true);
                }
            }
            // 必须用完整的模式表：不带选项时系统把 HiDPI 模式藏起来，以前就是找不到 2 倍模式，
            // 手机的虚拟屏只好停在 1 倍的大分辨率上，手机上字又小又糊
            let modes = all_modes_full(id);
            // 退而求其次（等满了才用：新模式表是慢慢生效的，早了会抢在新模式出现前切到旧表里的近似模式）：
            // HiDPI 时挑点数最接近的 2 倍模式（同方向）——宁可分辨率差一点，也别退到 1 倍让字小一半；再不行才挑像素对得上的
            let near = |m: Id| {
                let (pw, _ph, lw, lh) = (CGDisplayModeGetPixelWidth(m) as i64, CGDisplayModeGetPixelHeight(m) as i64, CGDisplayModeGetWidth(m) as i64, CGDisplayModeGetHeight(m) as i64);
                (hidpi && pw == lw * 2 && (lh > lw) == (h > w)).then(|| (lw - want_pts.0 as i64).abs() + (lh - want_pts.1 as i64).abs())
            };
            let exact = modes.iter().copied().find(|m| is_it(*m));
            let pick = exact.map(|m| (m, true)).or_else(|| {
                if !last {
                    return None;
                }
                modes
                    .iter()
                    .copied()
                    .filter_map(|m| near(m).map(|d| (d, m)))
                    .min_by_key(|x| x.0)
                    .map(|x| x.1)
                    .or_else(|| modes.iter().copied().find(|m| (CGDisplayModeGetPixelWidth(*m) as u32, CGDisplayModeGetPixelHeight(*m) as u32) == (w, h)))
                    .map(|m| (m, false))
            });
            if let Some((m, false)) = pick {
                log::warn!("虚拟屏没有正好 {w}×{h}（点数 {}×{}）的模式，先用最接近的 {}", want_pts.0, want_pts.1, mode_desc(m));
            }
            let r = pick.map(|(m, ok)| configure_mode(id, m).map(|_| ok));
            for m in modes {
                CGDisplayModeRelease(m);
            }
            if let Some(r) = r {
                return r;
            }
        }
        pump(100);
    }
    let have: Vec<String> = unsafe {
        let modes = all_modes_full(id);
        let v = modes.iter().map(|m| format!("{}×{}px={}", CGDisplayModeGetPixelWidth(*m), CGDisplayModeGetPixelHeight(*m), mode_desc(*m))).collect();
        for m in modes {
            CGDisplayModeRelease(m);
        }
        v
    };
    Err(format!("虚拟屏没有 {w}×{h} 这个模式（现有：{}）", have.join("，")))
}

/// 按给定序列号建一块虚拟屏并设好分辨率，返回（对象，显示器号）
/// 探测用：虚拟屏报给系统的像素密度（正常 110）
static PROBE_PPI: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(110);

unsafe fn create_one(serial: u32, mw: u32, mh: u32, modes: &[(u32, u32)], hidpi: bool) -> Result<(Id, u32), String> {
    let d = send(send(cls("CGVirtualDisplayDescriptor"), "alloc"), "init");
    if d.is_null() {
        return Err("创建虚拟屏描述失败".into());
    }
    send_id(d, "setQueue:", dispatch_get_global_queue(0, 0));
    send_id(d, "setName:", nsstring("SuperDesk 虚拟屏"));
    send_u32(d, "setMaxPixelsWide:", mw);
    send_u32(d, "setMaxPixelsHigh:", mh);
    // 按约 110 PPI 报物理尺寸（跟着方形的最大像素算），系统据此决定默认缩放
    let ppi = PROBE_PPI.load(std::sync::atomic::Ordering::Relaxed) as f64;
    let mm = |p: u32| p as f64 * 25.4 / ppi;
    send_pt(d, "setSizeInMillimeters:", Pt { x: mm(mw), y: mm(mh) });
    send_u32(d, "setVendorID:", 0x5344); // "SD"
    send_u32(d, "setProductID:", 0x5d01);
    send_u32(d, "setSerialNum:", serial);
    // sRGB 色域
    send_pt(d, "setRedPrimary:", Pt { x: 0.64, y: 0.33 });
    send_pt(d, "setGreenPrimary:", Pt { x: 0.30, y: 0.60 });
    send_pt(d, "setBluePrimary:", Pt { x: 0.15, y: 0.06 });
    send_pt(d, "setWhitePoint:", Pt { x: 0.3127, y: 0.3290 });
    let fi: unsafe extern "C" fn(Id, Id, Id) -> Id = msg();
    let obj = fi(send(cls("CGVirtualDisplay"), "alloc"), sel("initWithDescriptor:"), d);
    send(d, "release");
    if obj.is_null() {
        return Err("系统拒绝创建虚拟屏".into());
    }
    if !apply(obj, modes, hidpi) {
        send(obj, "release");
        return Err("虚拟屏不接受这组分辨率".into());
    }
    let fid: unsafe extern "C" fn(Id, Id) -> u32 = msg();
    Ok((obj, fid(obj, sel("displayID"))))
}

/// 建虚拟屏（已有就改分辨率）。`mirror` 为真时让现有的物理屏镜像它，虚拟屏成为主屏
pub fn enable(w: u32, h: u32, hidpi: bool, mirror: bool) -> Result<u32, String> {
    enable_for("_default", w, h, hidpi, mirror)
}

/// 按会话键建一块独立虚拟屏（已有就改分辨率），支持同时开多块无线副屏
pub fn enable_for(key: &str, w: u32, h: u32, hidpi: bool, mirror: bool) -> Result<u32, String> {
    supported()?;
    let portrait = h > w;
    // 屏本身最大 3840×3840；单个模式还是按自己的方向封顶（长边 3840、短边 2160），超了的进不了模式表
    let (mw, mh) = if portrait { (MAX_SHORT, MAX_LONG) } else { (MAX_LONG, MAX_SHORT) };
    let (w, h) = (w.min(mw).min(MAX_SIDE), h.min(mh).min(MAX_SIDE));
    // 这次是不是把一块已有的屏横竖互换了：换成功后要把铺在它上面的窗口按新的屏幕边界重新铺一次
    let mut turned = false;
    let mut g = VIRTS.lock().unwrap();
    // 这个会话还没有屏、而有一块备用的：接手它（改个键，下面按“已有的屏”换分辨率），不用新建
    if !g.iter().any(|v| v.key == key) {
        if let Some(mut v) = PARKED.lock().unwrap().take() {
            if online_displays().contains(&v.id) {
                log::info!("接手备用的虚拟屏 {}（原属 {}）", v.id, v.key);
                v.key = key.to_string();
                v.exact = false;
                v.late = false;
                g.push(v);
            } else {
                // 留着的这段时间里系统把它摘掉了（比如睡眠）：放掉，下面照常新建
                log::info!("备用的虚拟屏 {} 已经不在线，重新建", v.id);
                OURS.lock().unwrap().retain(|o| o.0 != v.id);
                unsafe { send(v.obj as Id, "release") };
            }
        }
    }
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let r = (|| {
            if let Some(v) = g.iter_mut().find(|v| v.key == key) {
                // 已经是这个尺寸：正好切上了、或者后台还在为它等，都不用再来一遍
                if v.size == (w, h) && v.hidpi == hidpi && (v.exact || v.late) {
                    return Ok(v.id);
                }
                // 换了要求：后台在等的那个作废
                v.late = false;
                let modes = table(portrait, w, h);
                // 系统只让切到和模式表第一项同方向的模式：方向变了，表里的项都在也要重发（目标方向排前面）。屏不拆
                let turn = v.modes.first().map(|m| m.1 > m.0) != Some(portrait);
                // 模式表里没有、HiDPI 变了、或者要换方向：重新下发模式表（表里多一个没见过的模式时，第一次会慢）
                if v.hidpi != hidpi || turn || !modes.iter().all(|m| v.modes.contains(m)) {
                    if !apply(v.obj as Id, &modes, hidpi) {
                        return Err(format!("虚拟屏不接受 {w}×{h}"));
                    }
                    if turn {
                        log::info!("虚拟屏 {} 换成{}：重发模式表（屏不拆）", v.id, if portrait { "竖向" } else { "横向" });
                    }
                    v.modes = modes;
                    v.hidpi = hidpi;
                    let mut ours = OURS.lock().unwrap();
                    if let Some(o) = ours.iter_mut().find(|o| o.0 == v.id) {
                        o.1 = hidpi;
                    } else {
                        ours.push((v.id, hidpi));
                    }
                    KNOWN.lock().unwrap().retain(|k| k.0 != v.id);
                }
                // 上次只切到最接近的、这次又要同一个：不用再等那么久
                let tries = if v.size == (w, h) && v.hidpi == hidpi { 20 } else { 150 };
                let was_portrait = v.size.1 > v.size.0;
                v.size = (w, h);
                v.exact = false;
                // 没切到正好的模式：exact 记成假，下次同样的要求还会再试。
                // 本进程里读到的模式表是旧的，必须让辅助进程去切（见 helper_main）
                v.exact = select_ext(v.id, w, h, hidpi, tries, true)?;
                turned = was_portrait != portrait;
                return Ok(v.id);
            }
            let serial = (1..=32u32).find(|s| !g.iter().any(|v| v.serial == *s)).unwrap_or(1);
            let modes = table(portrait, w, h);
            let (obj, id) = create_one(serial, MAX_SIDE, MAX_SIDE, &modes, hidpi)?;
            if !wait_online(id) {
                send(obj, "release");
                return Err("虚拟屏建好了但系统一直没有接上它".into());
            }
            g.push(Virt { key: key.to_string(), serial, obj: obj as usize, id, size: (w, h), hidpi, exact: false, late: false, modes, mirrored: Vec::new() });
            OURS.lock().unwrap().push((id, hidpi));
            let idx = g.len() - 1;
            match select_ext(id, w, h, hidpi, 50, true) {
                Ok(ok) => g[idx].exact = ok,
                Err(e) => {
                    // 刚建的屏系统可能过好几秒才交出模式表：后台接着等，不耽误这次连接先出画面
                    log::warn!("{e}，后台继续等");
                    g[idx].late = true;
                    late_select(id, w, h, hidpi);
                }
            }
            Ok(id)
        })();
        objc_autoreleasePoolPop(pool);
        let id = r?;
        log::info!("虚拟屏 {id}（{key}）：{w}x{h}{}", if hidpi { " HiDPI" } else { "" });
        let need_mirror = g.iter().find(|v| v.id == id).is_some_and(|v| mirror && v.mirrored.is_empty());
        drop(g);
        if need_mirror {
            set_mirror(id, true);
        } else if !mirror {
            unmirror_all();
        }
        if turned {
            // 等本进程看到屏幕边界已经转过来（最多 3 秒），再把原先铺在这块屏上的窗口按新边界重铺；
            // 它们的原位置记录不动，最后断开时仍然放回原位
            for _ in 0..30 {
                let b = CGDisplayBounds(id);
                if (b.size.height > b.size.width) == portrait {
                    break;
                }
                pump(100);
            }
            crate::winplace::replace_moved(&id.to_string());
        }
        Ok(id)
    }
}

/// 当前模式的描述（日志用）
fn cur_desc(id: u32) -> String {
    unsafe {
        let cur = CGDisplayCopyDisplayMode(id);
        let d = if cur.is_null() { "当前模式取不到".to_string() } else { format!("当前 {}×{}px={}", CGDisplayModeGetPixelWidth(cur), CGDisplayModeGetPixelHeight(cur), mode_desc(cur)) };
        if !cur.is_null() {
            CGDisplayModeRelease(cur);
        }
        let n1 = all_modes(id);
        let n2 = all_modes_full(id);
        let s = format!("{d}，模式表 {} / 含 HiDPI {}", n1.len(), n2.len());
        for m in n1.into_iter().chain(n2) {
            CGDisplayModeRelease(m);
        }
        s
    }
}

/// 建屏时没等到模式表：后台再等最多 30 秒；还没有就把要的分辨率排到模式表第一位重发
/// （系统一般默认用表里第一个），再等 30 秒，最后才退而求其次。
/// 每一轮都拿着 VIRT 锁做（最多 1 秒）：不和 enable / disable 同时动这块屏；要求变了（late 被清掉）就退出
fn late_select(id: u32, w: u32, h: u32, hidpi: bool) {
    let _ = std::thread::Builder::new().name("vd-mode".into()).spawn(move || {
        let t0 = std::time::Instant::now();
        let mine = |v: &Virt| v.id == id && v.late && v.size == (w, h) && v.hidpi == hidpi;
        // 返回 true：结束（切上了，或者这块屏 / 这个要求已经不在了）
        let step = |rounds: u32, approx_at_end: bool| -> bool {
            for r in 0..rounds {
                let mut g = VIRTS.lock().unwrap();
                let Some(v) = g.iter_mut().find(|v| mine(v)) else { return true };
                if let Ok(ok) = select_ext(id, w, h, hidpi, 20, approx_at_end && r + 1 == rounds) {
                    v.exact = ok;
                    v.late = false;
                    drop(g);
                    log::info!("虚拟屏模式过了 {:.1} 秒才就绪", t0.elapsed().as_secs_f64());
                    return true;
                }
            }
            false
        };
        if step(15, false) {
            return;
        }
        {
            let mut g = VIRTS.lock().unwrap();
            let Some(v) = g.iter_mut().find(|v| mine(v)) else { return };
            log::warn!("等了 {:.0} 秒虚拟屏还是没有模式表，把 {w}×{h} 排到第一位重发", t0.elapsed().as_secs_f64());
            let mut modes = vec![(w, h)];
            modes.extend(v.modes.iter().copied().filter(|m| *m != (w, h)));
            unsafe {
                let pool = objc_autoreleasePoolPush();
                let ok = apply(v.obj as Id, &modes, hidpi);
                objc_autoreleasePoolPop(pool);
                if !ok {
                    v.late = false;
                    log::warn!("重发模式表被拒");
                    return;
                }
            }
            v.modes = modes;
        }
        if !step(15, true) {
            if let Some(v) = VIRTS.lock().unwrap().iter_mut().find(|v| mine(v)) {
                v.late = false;
            }
            log::warn!("重发后还是没有模式表");
        }
    });
}

/// 等新建的屏上线：见过的屏 0.1 秒，第一次见的屏要十秒左右，最多等 20 秒
fn wait_online(id: u32) -> bool {
    for _ in 0..400 {
        if online_displays().contains(&id) {
            return true;
        }
        pump(50);
    }
    false
}

/// 等一会儿。在主线程上时顺便转一下运行循环：系统要靠它才能把新建的虚拟屏接上
fn pump(ms: u64) {
    if unsafe { pthread_main_np() } != 0 {
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, ms as f64 / 1000.0, 0) };
    } else {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// 让所有物理屏镜像虚拟屏（或取消）
fn set_mirror(vid: u32, on: bool) {
    let mut g = VIRTS.lock().unwrap();
    let Some(v) = g.iter_mut().find(|v| v.id == vid) else { return };
    let ours = OURS.lock().unwrap().clone();
    let targets: Vec<u32> = if on {
        online_displays().into_iter().filter(|d| *d != vid && !ours.iter().any(|o| o.0 == *d)).collect()
    } else {
        std::mem::take(&mut v.mirrored)
    };
    if targets.is_empty() {
        return;
    }
    unsafe {
        let mut cfg: Id = std::ptr::null_mut();
        if CGBeginDisplayConfiguration(&mut cfg) != 0 {
            return;
        }
        for d in &targets {
            CGConfigureDisplayMirrorOfDisplay(cfg, *d, if on { vid } else { 0 });
        }
        let r = CGCompleteDisplayConfiguration(cfg, CONFIGURE_FOR_APP_ONLY);
        if r != 0 {
            log::warn!("配置屏幕镜像失败（{r}）");
            return;
        }
    }
    if on {
        v.mirrored = targets;
    }
    log::info!("物理屏{}镜像虚拟屏，当前主屏 {}", if on { "改为" } else { "不再" }, unsafe { CGMainDisplayID() });
}

/// 扩展屏模式下确保物理屏没有被系统记忆成镜像我们的虚拟屏。
/// 只管“镜像的是我们虚拟屏”的那些：用户自己设的镜像（比如笔记本镜像到投影仪）不能动
fn unmirror_all() {
    let ours = OURS.lock().unwrap().clone();
    let is_ours = |d: u32| ours.iter().any(|o| o.0 == d);
    let targets: Vec<u32> = online_displays()
        .into_iter()
        .filter(|d| !is_ours(*d) && {
            let master = unsafe { CGDisplayMirrorsDisplay(*d) };
            master != 0 && is_ours(master)
        })
        .collect();
    if targets.is_empty() {
        return;
    }
    unsafe {
        let mut cfg: Id = std::ptr::null_mut();
        if CGBeginDisplayConfiguration(&mut cfg) != 0 {
            return;
        }
        for d in &targets {
            CGConfigureDisplayMirrorOfDisplay(cfg, *d, 0);
        }
        let r = CGCompleteDisplayConfiguration(cfg, CONFIGURE_FOR_APP_ONLY);
        if r != 0 {
            let _ = CGCancelDisplayConfiguration(cfg);
            log::warn!("取消物理屏镜像失败（{r}）");
        } else {
            log::info!("已取消物理屏镜像，保持独立扩展屏，当前主屏 {}", CGMainDisplayID());
        }
    }
}

/// 把指定会话的虚拟扩展屏摆到主屏的左 / 右 / 上 / 下，并按 `align`（0.0~1.0）沿边缘对齐
pub fn set_origin_for(key: &str, pos: super::fit::Pos, align: f64) {
    let Some(vid) = active_id_for(key) else { return };
    let main = unsafe { CGMainDisplayID() };
    if main == 0 || main == vid {
        return;
    }
    let align = align.clamp(0.0, 1.0);
    unsafe {
        let mb = CGDisplayBounds(main);
        let vb = CGDisplayBounds(vid);
        if mb.size.width <= 0.0 || mb.size.height <= 0.0 || vb.size.width <= 0.0 || vb.size.height <= 0.0 {
            return;
        }
        let others: Vec<Rect> = online_displays()
            .into_iter()
            .filter(|d| *d != main && *d != vid && CGDisplayIsActive(*d) != 0)
            .map(|d| CGDisplayBounds(d))
            .collect();
        let ay = (mb.origin.y + (mb.size.height - vb.size.height) * align).round() as i32;
        let ax = (mb.origin.x + (mb.size.width - vb.size.width) * align).round() as i32;
        let (mut nx, mut ny) = match pos {
            super::fit::Pos::Right => ((mb.origin.x + mb.size.width).round() as i32, ay),
            super::fit::Pos::Left => ((mb.origin.x - vb.size.width).round() as i32, ay),
            super::fit::Pos::Top => (ax, (mb.origin.y - vb.size.height).round() as i32),
            super::fit::Pos::Bottom => (ax, (mb.origin.y + mb.size.height).round() as i32),
        };
        let overlaps = |x: i32, y: i32| {
            let (x0, y0, x1, y1) = (x as f64, y as f64, x as f64 + vb.size.width, y as f64 + vb.size.height);
            others.iter().any(|o| x0 < o.origin.x + o.size.width - 1.0 && x1 > o.origin.x + 1.0 && y0 < o.origin.y + o.size.height - 1.0 && y1 > o.origin.y + 1.0)
        };
        for _ in 0..8 {
            if !overlaps(nx, ny) {
                break;
            }
            match pos {
                super::fit::Pos::Right => nx += vb.size.width.round() as i32,
                super::fit::Pos::Left => nx -= vb.size.width.round() as i32,
                super::fit::Pos::Top => ny -= vb.size.height.round() as i32,
                super::fit::Pos::Bottom => ny += vb.size.height.round() as i32,
            }
        }
        if (vb.origin.x.round() as i32, vb.origin.y.round() as i32) == (nx, ny) {
            return;
        }
        let mut cfg: Id = std::ptr::null_mut();
        if CGBeginDisplayConfiguration(&mut cfg) != 0 {
            return;
        }
        CGConfigureDisplayOrigin(cfg, vid, nx, ny);
        let r = CGCompleteDisplayConfiguration(cfg, CONFIGURE_FOR_APP_ONLY);
        if r != 0 {
            let _ = CGCancelDisplayConfiguration(cfg);
            log::warn!("调整副屏位置失败（{r}）");
        } else {
            log::info!("无线副屏 {vid}（{key}）已摆放到主屏{pos:?} ({nx}, {ny})");
        }
    }
}

/// 拿掉指定会话的虚拟屏
pub fn disable_for(key: &str) {
    let id = match VIRTS.lock().unwrap().iter().find(|v| v.key == key) {
        Some(v) => v.id,
        None => return,
    };
    set_mirror(id, false);
    OURS.lock().unwrap().retain(|o| o.0 != id);
    KNOWN.lock().unwrap().retain(|k| k.0 != id);
    let removed = {
        let mut g = VIRTS.lock().unwrap();
        g.iter().position(|v| v.key == key).map(|i| g.remove(i))
    };
    if let Some(v) = removed {
        unsafe { send(v.obj as Id, "release") };
        log::info!("虚拟屏 {}（{}）已移除", v.id, v.key);
    }
}

/// 拿掉全部虚拟屏（先取消镜像）
pub fn disable() {
    let keys: Vec<String> = VIRTS.lock().unwrap().iter().map(|v| v.key.clone()).collect();
    for k in keys {
        disable_for(&k);
    }
}

// ---------------- 只有物理屏：在系统已有模式里切 ----------------

unsafe fn all_modes(d: u32) -> Vec<Id> {
    let arr = CGDisplayCopyAllDisplayModes(d, std::ptr::null_mut());
    if arr.is_null() {
        return Vec::new();
    }
    // 数组放掉之后里面的模式也会被放掉：每个都单独 retain 一下
    let v = (0..CFArrayGetCount(arr)).map(|i| CFRetainMode(CFArrayGetValueAtIndex(arr, i) as Id)).collect();
    CFRelease(arr);
    v
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    #[link_name = "CGDisplayModeRetain"]
    fn CFRetainMode(m: Id) -> Id;
}

/// 主屏的可选分辨率（像素，去重，从大到小）
pub fn phys_modes() -> Vec<(u32, u32)> {
    let d = unsafe { CGMainDisplayID() };
    let mut out: Vec<(u32, u32)> = Vec::new();
    unsafe {
        for m in all_modes(d) {
            let s = (CGDisplayModeGetPixelWidth(m) as u32, CGDisplayModeGetPixelHeight(m) as u32);
            if CGDisplayModeIsUsableForDesktopGUI(m) && s.0 >= 800 && s.1 >= 600 && !out.contains(&s) {
                out.push(s);
            }
            CGDisplayModeRelease(m);
        }
    }
    out.sort_by(|a, b| (b.0 * b.1, b.0).cmp(&(a.0 * a.1, a.0)));
    out
}

/// 把主屏切到指定像素尺寸（同像素尺寸有多个模式时选“点”最大的，即非 HiDPI 优先，字最小但最清楚）
pub fn phys_set(w: u32, h: u32) -> Result<(), String> {
    let d = unsafe { CGMainDisplayID() };
    unsafe {
        let modes = all_modes(d);
        let pick = modes
            .iter()
            .filter(|m| CGDisplayModeIsUsableForDesktopGUI(**m) && (CGDisplayModeGetPixelWidth(**m), CGDisplayModeGetPixelHeight(**m)) == (w as usize, h as usize))
            .max_by_key(|m| CGDisplayModeGetWidth(**m))
            .copied();
        let r = (|| {
            let m = pick.ok_or_else(|| format!("这台显示器不支持 {w}×{h}"))?;
            let mut orig = PHYS_ORIG.lock().unwrap();
            if orig.is_none() {
                let cur = CGDisplayCopyDisplayMode(d);
                if !cur.is_null() {
                    *orig = Some((d, cur as usize));
                }
            }
            configure_mode(d, m)
        })();
        for m in modes {
            CGDisplayModeRelease(m);
        }
        r
    }
}

unsafe fn configure_mode(d: u32, m: Id) -> Result<(), String> {
    let mut cfg: Id = std::ptr::null_mut();
    if CGBeginDisplayConfiguration(&mut cfg) != 0 {
        return Err("无法开始配置显示器".into());
    }
    if CGConfigureDisplayWithDisplayMode(cfg, d, m, std::ptr::null_mut()) != 0 {
        CGCancelDisplayConfiguration(cfg);
        return Err("系统不接受这个分辨率".into());
    }
    // 辅助进程（--vd-mode）切完就退出：按会话生效，不然进程一退模式就被系统撤回
    let opt = if IN_HELPER.load(std::sync::atomic::Ordering::Relaxed) { CONFIGURE_FOR_SESSION } else { CONFIGURE_FOR_APP_ONLY };
    match CGCompleteDisplayConfiguration(cfg, opt) {
        0 => Ok(()),
        r => Err(format!("切换分辨率失败（{r}）")),
    }
}

/// 恢复主屏原来的分辨率
pub fn phys_restore() {
    if let Some((d, m)) = PHYS_ORIG.lock().unwrap().take() {
        unsafe {
            if let Err(e) = configure_mode(d, m as Id) {
                log::warn!("恢复原分辨率失败：{e}");
            }
            CGDisplayModeRelease(m as Id);
        }
    }
}

/// 命令行自测（`superdesk --vdisplay-test 宽 高 [hidpi] [mirror]`）：建虚拟屏 → 用 ScreenCaptureKit 采一帧 → 移除。
/// 返回采到的帧尺寸
/// 探测：`--vd-probe 宽x高 宽x高 …`（像素，按 2 倍高清）——单独建一块测试用的虚拟屏，把这些模式登记进去，
/// 逐个去切，报告系统肯不肯（切到了什么 / 错误码 / 模式表里有没有 / 系统认不认它能当桌面用）。用完即拆。
/// 用来量 macOS 肯给多小的 2 倍高清模式（手机上“字更大”的档位能不能做）。
/// macOS 27 实测结论：2 倍高清模式宽度低于 540 点的一律不带“可当桌面”标记，切过去报 1001（530 / 520 / 512 / 480 / 468 / 440 / 404 都试过）；
/// 和原生模式是哪个、模式表顺序、报给系统的像素密度（`ppi=`）无关，窗口服务器按模式号切的私有接口也一样拒。
/// 要建得出测试屏：得由 launchd 启动（`launchctl submit`），而且屏幕没锁。
pub fn probe(args: &[String]) -> String {
    let want: Vec<(u32, u32)> = args.iter().filter_map(|a| a.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))).collect();
    if let Some(p) = args.iter().find_map(|a| a.strip_prefix("ppi=").and_then(|v| v.parse::<u32>().ok())) {
        PROBE_PPI.store(p.clamp(40, 2000), std::sync::atomic::Ordering::Relaxed);
    }
    if want.is_empty() {
        return "用法：--vd-probe 1080x2248 936x1952 808x1680 …".into();
    }
    let mut out = Vec::new();
    unsafe {
        let (obj, id) = match create_one(0x7e57, MAX_SIDE, MAX_SIDE, &want, true) {
            Ok(v) => v,
            Err(e) => return format!("建不出测试屏：{e}"),
        };
        pump(4000);
        {
            let cur = CGDisplayCopyDisplayMode(id);
            if !cur.is_null() {
                out.push(format!("建好后的当前模式：{}×{}px={}", CGDisplayModeGetPixelWidth(cur), CGDisplayModeGetPixelHeight(cur), mode_desc(cur)));
                CGDisplayModeRelease(cur);
            }
            let b = CGDisplayBounds(id);
            out.push(format!("屏幕点数范围 {}x{}，物理尺寸 {:?}mm", b.size.width, b.size.height, { let s = CGDisplayScreenSize(id); (s.width as i64, s.height as i64) }));
        }
        for &(w, h) in &want {
            let pts = (w / 2, h / 2);
            let mut line = format!("{w}x{h}px（{}x{} 点）：", pts.0, pts.1);
            let mut found = false;
            // 新模式表是慢慢生效的：最多等 6 秒
            for _ in 0..30 {
                let modes = all_modes_full(id);
                let m = modes.iter().copied().find(|m| (CGDisplayModeGetPixelWidth(*m) as u32, CGDisplayModeGetPixelHeight(*m) as u32) == (w, h) && (CGDisplayModeGetWidth(*m) as u32, CGDisplayModeGetHeight(*m) as u32) == pts);
                if let Some(m) = m {
                    found = true;
                    line += &format!("表里有，可当桌面={}，", CGDisplayModeIsUsableForDesktopGUI(m));
                    line += &match configure_mode(id, m) {
                        Ok(()) => {
                            pump(700);
                            let cur = CGDisplayCopyDisplayMode(id);
                            let d = if cur.is_null() { "读不到当前模式".to_string() } else { let d = format!("{}×{}px={}", CGDisplayModeGetPixelWidth(cur), CGDisplayModeGetPixelHeight(cur), mode_desc(cur)); CGDisplayModeRelease(cur); d };
                            format!("切换成功，当前 {d}")
                        }
                        Err(e) => e,
                    };
                }
                for m in modes {
                    CGDisplayModeRelease(m);
                }
                if found {
                    break;
                }
                pump(200);
            }
            if !found {
                line += "模式表里没有";
            }
            out.push(line);
        }
        let modes = all_modes_full(id);
        let mut hi: Vec<(usize, usize)> = modes.iter().filter(|m| CGDisplayModeGetPixelWidth(**m) > CGDisplayModeGetWidth(**m)).map(|m| (CGDisplayModeGetWidth(*m), CGDisplayModeGetHeight(*m))).collect();
        hi.sort();
        hi.dedup();
        out.push(format!("模式表共 {} 项；其中 2 倍高清（点数）：{:?}", modes.len(), hi));
        let mut all: Vec<String> = modes.iter().map(|m| format!("{}x{}点/{}x{}px 可用={} io={:#x}", CGDisplayModeGetWidth(*m), CGDisplayModeGetHeight(*m), CGDisplayModeGetPixelWidth(*m), CGDisplayModeGetPixelHeight(*m), CGDisplayModeIsUsableForDesktopGUI(*m), CGDisplayModeGetIOFlags(*m))).collect();
        all.sort();
        out.push(all.join("\n"));
        for m in modes {
            CGDisplayModeRelease(m);
        }
        send(obj, "release");
    }
    out.join("\n")
}

pub fn selftest(w: u32, h: u32, hidpi: bool, mirror: bool) -> Result<String, String> {
    use screencapturekit::cm::CMTime;
    use screencapturekit::prelude::*;
    use std::sync::mpsc;
    struct H(Mutex<Option<mpsc::Sender<(usize, usize)>>>);
    impl SCStreamOutputTrait for H {
        fn did_output_sample_buffer(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
            if !matches!(kind, SCStreamOutputType::Screen) {
                return;
            }
            let Some(pb) = sample.pixel_buffer() else { return };
            let Ok(g) = pb.lock_read_only() else { return };
            if let Some(tx) = self.0.lock().unwrap().take() {
                let _ = tx.send((g.width_of_plane(0), g.height_of_plane(0)));
            }
        }
    }
    let main_before = unsafe { CGMainDisplayID() };
    let id = enable(w, h, hidpi, mirror)?;
    let after_enable = unsafe { CGMainDisplayID() };
    let r = (|| {
        pump(800);
        let mut info = format!("虚拟屏 {id}，主屏 {main_before} → {}（建好时 {after_enable}）；在线屏 {:?}", unsafe { CGMainDisplayID() }, online_displays());
        unsafe {
            let m = CGDisplayCopyDisplayMode(id);
            if !m.is_null() {
                info += &format!("；模式 {}x{} 像素 / {} 点宽", CGDisplayModeGetPixelWidth(m), CGDisplayModeGetPixelHeight(m), CGDisplayModeGetWidth(m));
                CGDisplayModeRelease(m);
            }
        }
        let content = SCShareableContent::get().map_err(|e| format!("读屏幕列表失败（屏幕录制权限？）：{e:?}"))?;
        let displays = content.displays();
        let d = displays.iter().find(|d| d.display_id() == id).ok_or_else(|| {
            format!("{info}；ScreenCaptureKit 里看不到虚拟屏（它看到的：{:?}）", displays.iter().map(|d| d.display_id()).collect::<Vec<_>>())
        })?;
        let filter = SCContentFilter::create().with_display(d).with_excluding_windows(&[]).build().map_err(|e| format!("{e:?}"))?;
        let config = SCStreamConfiguration::new()
            .with_width(w)
            .with_height(h)
            .with_pixel_format(PixelFormat::YCbCr_420v)
            .with_minimum_frame_interval(&CMTime::new(1, 30));
        let (tx, rx) = mpsc::channel();
        let mut stream = SCStream::new(&filter, &config).map_err(|e| format!("{e:?}"))?;
        stream.add_output_handler(H(Mutex::new(Some(tx))), SCStreamOutputType::Screen).map_err(|e| format!("{e:?}"))?;
        stream.start_capture().map_err(|e| format!("{e:?}"))?;
        let got = rx.recv_timeout(std::time::Duration::from_secs(5));
        let _ = stream.stop_capture();
        let (fw, fh) = got.map_err(|_| format!("{info}；5 秒内没有采到画面"))?;
        Ok(format!("{info}；采到一帧 {fw}x{fh}"))
    })();
    disable();
    let mut left = true;
    for _ in 0..30 {
        pump(100);
        left = online_displays().contains(&id);
        if !left {
            break;
        }
    }
    r.map(|s| format!("{s}；移除后{}", if left { "仍在（异常）" } else { "已消失" }))
}

// ---------------- 守住本机显示设置 ----------------
// 开关虚拟屏、远程会话期间，系统或别的程序可能把物理屏的模式改掉（实测：锁屏时误开虚拟屏又移除后，
// 物理屏从“看起来像 1920×1080 的 HiDPI”变成了别的分辨率；也遇到过被改成 30Hz 没人还原）。
// 会话开始前给每块物理屏拍个快照（系统给模式的编号，连同 HiDPI、刷新率），结束后逐块核对，变了就按编号改回去。

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGDisplayModeGetIODisplayModeID(mode: Id) -> i32;
    fn CGDisplayModeGetRefreshRate(mode: Id) -> f64;
    fn CGDisplayModeGetHeight(mode: Id) -> usize;
    static kCGDisplayShowDuplicateLowResolutionModes: *const c_void;
}

/// 一块物理屏某一刻的显示模式
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ModeSnap {
    pub display: u32,
    pub id: i32,
    pub desc: String,
}

unsafe fn mode_desc(m: Id) -> String {
    let (w, h) = (CGDisplayModeGetWidth(m), CGDisplayModeGetHeight(m));
    let pw = CGDisplayModeGetPixelWidth(m);
    let hz = CGDisplayModeGetRefreshRate(m);
    format!("{w}×{h}{}{}", if pw > w { "（HiDPI）" } else { "" }, if hz > 0.0 { format!(" {hz:.0}Hz") } else { String::new() })
}

/// 包括 HiDPI 在内的全部模式（不带选项时系统会把“看起来像 1920×1080、实际 3840×2160”这类模式藏起来）
unsafe fn all_modes_full(d: u32) -> Vec<Id> {
    use core_foundation::base::TCFType;
    let key = core_foundation::string::CFString::wrap_under_get_rule(kCGDisplayShowDuplicateLowResolutionModes as _);
    let opts = core_foundation::dictionary::CFDictionary::from_CFType_pairs(&[(key, core_foundation::boolean::CFBoolean::true_value())]);
    let arr = CGDisplayCopyAllDisplayModes(d, opts.as_concrete_TypeRef() as Id);
    if arr.is_null() {
        return Vec::new();
    }
    let v = (0..CFArrayGetCount(arr)).map(|i| CFRetainMode(CFArrayGetValueAtIndex(arr, i) as Id)).collect();
    CFRelease(arr);
    v
}

/// 每块物理屏（不含我们的虚拟屏）当前的模式
pub fn snapshot() -> Vec<ModeSnap> {
    online_displays()
        .into_iter()
        .filter(|d| !is_ours(*d))
        .filter_map(|d| unsafe {
            let m = CGDisplayCopyDisplayMode(d);
            if m.is_null() {
                return None;
            }
            let s = ModeSnap { display: d, id: CGDisplayModeGetIODisplayModeID(m), desc: mode_desc(m) };
            CGDisplayModeRelease(m);
            Some(s)
        })
        .collect()
}

/// 按快照把变了的物理屏改回去（永久生效，和用户在系统设置里选的一样）。返回改了哪些：“现在 → 原来”
pub fn restore_snapshot(snap: &[ModeSnap]) -> Vec<String> {
    const CONFIGURE_PERMANENTLY: u32 = 2;
    let now = snapshot();
    let mut done = Vec::new();
    for s in snap {
        let Some(cur) = now.iter().find(|c| c.display == s.display) else { continue };
        if cur.id == s.id {
            continue;
        }
        unsafe {
            let modes = all_modes_full(s.display);
            let r = match modes.iter().find(|m| CGDisplayModeGetIODisplayModeID(**m) == s.id) {
                Some(m) => {
                    let mut cfg: Id = std::ptr::null_mut();
                    if CGBeginDisplayConfiguration(&mut cfg) != 0 {
                        Err("无法开始配置显示器".to_string())
                    } else if CGConfigureDisplayWithDisplayMode(cfg, s.display, *m, std::ptr::null_mut()) != 0 {
                        CGCancelDisplayConfiguration(cfg);
                        Err("系统不接受原来的模式".into())
                    } else {
                        match CGCompleteDisplayConfiguration(cfg, CONFIGURE_PERMANENTLY) {
                            0 => Ok(()),
                            r => Err(format!("恢复失败（{r}）")),
                        }
                    }
                }
                None => Err("原来的模式现在不可用".into()),
            };
            for m in modes {
                CGDisplayModeRelease(m);
            }
            match r {
                Ok(()) => {
                    log::info!("显示器 {} 的设置被改成了 {}，已恢复为 {}", s.display, cur.desc, s.desc);
                    done.push(format!("{} → {}", cur.desc, s.desc));
                }
                Err(e) => log::warn!("显示器 {} 从 {} 恢复到 {} 失败：{e}", s.display, cur.desc, s.desc),
            }
        }
    }
    done
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: u32, kind: u32) -> f64;
}

/// 显示设置变了，是不是本机的人自己在“系统设置”里改的：最前面是系统设置、而且本机刚有过键鼠操作
pub fn changed_by_user() -> bool {
    let idle = unsafe { CGEventSourceSecondsSinceLastEventType(1, u32::MAX) };
    let front = unsafe {
        use objc2::rc::Retained;
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        let ws: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
        let app: Option<Retained<AnyObject>> = msg_send![&ws, frontmostApplication];
        app.and_then(|a| {
            let id: Option<Retained<AnyObject>> = msg_send![&a, bundleIdentifier];
            id.map(|s| {
                let p: *const std::ffi::c_char = msg_send![&s, UTF8String];
                if p.is_null() { String::new() } else { std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned() }
            })
        })
        .unwrap_or_default()
    };
    idle < 60.0 && (front == "com.apple.systempreferences" || front == "com.apple.Settings")
}

