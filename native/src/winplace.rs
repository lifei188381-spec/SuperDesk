//! 把应用窗口带到最前、铺满会话正在看的那块屏（像双击标题栏）；列出正在运行的应用给手机上的“应用”窗口用。
//! - `list_apps()` / `apps_messages()`：正在运行的应用（图标 + 名称 + 窗口数），协议见 `apps_messages`
//! - `place_app(屏, 进程)`：把这个应用的当前窗口带到最前并铺满；应用没有窗口就先让它开一个
//! - `place_front(屏)`：最前面那个应用的当前窗口铺满（老网页菜单里的“铺满窗口”）
//! - `after_launch(屏, 之前最前面的进程)`：从手机上打开应用后，等它的窗口出来再铺满
//! - 挪过的窗口都记着原来的位置和大小：会话结束 / 虚拟屏关掉前放回去（`restore_moved`）
//!
//! macOS 用辅助功能接口挪窗口、改大小（要“辅助功能”权限）；Windows 用窗口管理接口（最大化，系统自己避开任务栏）。
//! “屏”一律用 displays.rs 里的显示器编号（空串 = 主屏）。

/// 正在运行的应用（wins v2 列表里的一项）
pub struct RunApp {
    pub pid: i32,
    pub name: String,
    /// 48px PNG 的 base64（取不到为空）
    pub icon: String,
    /// 和 {t:"apps"} 列表里的 id 对得上的编号（见 apps::aid_of）
    pub aid: String,
    /// 标准窗口数（可以是 0：进程在，但没有窗口）
    pub n: usize,
}

#[cfg(target_os = "macos")]
mod mac {
    use super::RunApp;
    use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::string::CFString;
    use objc2::encode::{Encode, Encoding};
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Pt {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Sz {
        w: f64,
        h: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        o: Pt,
        s: Sz,
    }
    // NSScreen 的 frame / visibleFrame 返回的就是这个结构
    unsafe impl Encode for Pt {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }
    unsafe impl Encode for Sz {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }
    unsafe impl Encode for Rect {
        const ENCODING: Encoding = Encoding::Struct("CGRect", &[Pt::ENCODING, Sz::ENCODING]);
    }
    type AxRef = *const c_void;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateApplication(pid: i32) -> AxRef;
        fn AXUIElementCopyAttributeValue(el: AxRef, attr: *const c_void, out: *mut CFTypeRef) -> i32;
        fn AXUIElementSetAttributeValue(el: AxRef, attr: *const c_void, v: CFTypeRef) -> i32;
        fn AXUIElementPerformAction(el: AxRef, action: *const c_void) -> i32;
        fn AXUIElementSetMessagingTimeout(el: AxRef, secs: f32) -> i32;
        fn AXValueCreate(kind: u32, v: *const c_void) -> CFTypeRef;
        fn AXValueGetValue(v: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGDisplayBounds(id: u32) -> Rect;
        fn CGMainDisplayID() -> u32;
    }
    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}
    extern "C" {
        fn CFArrayGetCount(a: CFTypeRef) -> isize;
        fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
        fn CFRetain(p: CFTypeRef) -> CFTypeRef;
        fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
    }
    const PT: u32 = 1; // kAXValueCGPointType
    const SZ: u32 = 2; // kAXValueCGSizeType

    pub const NO_ACCESS: &str = "对方没有给 SuperDesk 辅助功能权限";

    pub fn trusted() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    /// 编号 → 显示器号；空串或不认识的就是主屏
    pub fn display_id(display: &str) -> u32 {
        display.parse().ok().filter(|d| *d != 0).unwrap_or_else(|| unsafe { CGMainDisplayID() })
    }

    pub fn frontmost_pid() -> i32 {
        objc2::rc::autoreleasepool(|_| {
            window_pids(true).first().copied().unwrap_or_else(|| unsafe {
                let ws: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
                let app: Option<Retained<AnyObject>> = msg_send![&ws, frontmostApplication];
                app.map(|a| msg_send![&a, processIdentifier]).unwrap_or(0)
            })
        })
    }

    /// 有普通窗口（第 0 层）的进程，按窗口从前到后的顺序、不重复。`on_screen`：只看当前屏幕上看得到的。
    /// 被控端主线程不跑运行循环，NSWorkspace 的 frontmostApplication / runningApplications 可能一直停在旧状态；
    /// 窗口列表每次都是现查的。读窗口的所属进程不需要录屏权限。
    /// 跳过我们自己（遮罩、浮窗在更高的层，本来也不在第 0 层）
    fn window_pids(on_screen: bool) -> Vec<i32> {
        use core_foundation::array::{CFArray, CFArrayRef};
        use core_foundation::dictionary::CFDictionary;
        use core_foundation::number::CFNumber;
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGWindowListCopyWindowInfo(option: u32, relative: u32) -> CFArrayRef;
        }
        // kCGWindowListOptionOnScreenOnly = 1，kCGWindowListExcludeDesktopElements = 16
        let arr = unsafe { CGWindowListCopyWindowInfo(if on_screen { 1 | 16 } else { 16 }, 0) };
        if arr.is_null() {
            return Vec::new();
        }
        let arr: CFArray<CFDictionary<CFString, CFType>> = unsafe { CFArray::wrap_under_create_rule(arr) };
        let me = std::process::id() as i32;
        let num = |d: &CFDictionary<CFString, CFType>, k: &'static str| d.find(CFString::from_static_string(k)).and_then(|v| v.downcast::<CFNumber>()).and_then(|n| n.to_i64());
        let mut out = Vec::new();
        for d in arr.iter() {
            if num(&d, "kCGWindowLayer") != Some(0) {
                continue;
            }
            match num(&d, "kCGWindowOwnerPID") {
                Some(p) if p > 0 && p as i32 != me && !out.contains(&(p as i32)) => out.push(p as i32),
                _ => {}
            }
        }
        out
    }

    fn attr(el: AxRef, name: &str) -> Option<CFTypeRef> {
        let k = CFString::new(name);
        let mut out: CFTypeRef = std::ptr::null();
        let r = unsafe { AXUIElementCopyAttributeValue(el, k.as_concrete_TypeRef() as *const c_void, &mut out) };
        (r == 0 && !out.is_null()).then_some(out)
    }

    fn set(el: AxRef, name: &str, v: CFTypeRef) -> i32 {
        let k = CFString::new(name);
        unsafe { AXUIElementSetAttributeValue(el, k.as_concrete_TypeRef() as *const c_void, v) }
    }

    fn bool_attr(el: AxRef, name: &str) -> Option<bool> {
        let v = attr(el, name)?;
        unsafe { CFType::wrap_under_create_rule(v) }.downcast::<CFBoolean>().map(|b| b.into())
    }

    fn cf_string(v: CFTypeRef) -> String {
        // 拿到的是 Copy 来的对象：按“创建”规则接管，用完自动放掉。不是字符串（个别应用乱给）就当空
        unsafe { CFType::wrap_under_create_rule(v) }.downcast::<CFString>().map(|s| s.to_string()).unwrap_or_default()
    }

    /// 这个应用的辅助功能对象（用完要 CFRelease）。卡住的应用每次调用最多等 `secs` 秒，不能被一个应用拖住
    fn app_el(pid: i32, secs: f32) -> Option<AxRef> {
        let app = unsafe { AXUIElementCreateApplication(pid) };
        if app.is_null() {
            return None;
        }
        unsafe { AXUIElementSetMessagingTimeout(app, secs) };
        Some(app)
    }

    /// 一个应用的全部窗口（辅助功能对象，已 retain，用完要 CFRelease）
    fn windows_of(pid: i32) -> Vec<CFTypeRef> {
        let Some(app) = app_el(pid, 0.5) else { return Vec::new() };
        let out = match attr(app, "AXWindows") {
            Some(arr) => unsafe {
                let v: Vec<CFTypeRef> = (0..CFArrayGetCount(arr)).map(|i| CFRetain(CFArrayGetValueAtIndex(arr, i))).collect();
                CFRelease(arr);
                for w in &v {
                    AXUIElementSetMessagingTimeout(*w, 0.5);
                }
                v
            },
            None => Vec::new(),
        };
        unsafe { CFRelease(app) };
        out
    }

    fn title_of(win: CFTypeRef) -> String {
        attr(win, "AXTitle").map(cf_string).unwrap_or_default()
    }

    /// 是不是普通窗口（不要浮动面板、对话框里的小东西）
    fn is_standard(win: CFTypeRef) -> bool {
        let sub = attr(win, "AXSubrole").map(cf_string).unwrap_or_default();
        sub.is_empty() || sub == "AXStandardWindow"
    }

    /// 这个进程当前的窗口：焦点窗口，没有就主窗口，再没有就第一个普通窗口（比如全都最小化了）
    fn window_of(pid: i32) -> Option<CFTypeRef> {
        let app = app_el(pid, 0.5)?;
        let w = attr(app, "AXFocusedWindow").or_else(|| attr(app, "AXMainWindow"));
        unsafe { CFRelease(app) };
        if w.is_some() {
            return w;
        }
        let mut pick = None;
        for w in windows_of(pid) {
            if pick.is_none() && is_standard(w) {
                pick = Some(w);
            } else {
                unsafe { CFRelease(w) };
            }
        }
        pick
    }

    fn frame(win: CFTypeRef) -> Option<(Pt, Sz)> {
        let p = attr(win, "AXPosition")?;
        let s = attr(win, "AXSize");
        let (mut pt, mut sz) = (Pt::default(), Sz::default());
        unsafe {
            AXValueGetValue(p, PT, &mut pt as *mut _ as *mut c_void);
            CFRelease(p);
            let s = s?;
            AXValueGetValue(s, SZ, &mut sz as *mut _ as *mut c_void);
            CFRelease(s);
        }
        Some((pt, sz))
    }

    /// 把窗口放到指定的位置和大小：先挪过去、再改大小、再挪一次（有的应用改大小时会以当前屏为界截住）。
    /// 返回三步各自的结果码
    fn set_frame(win: CFTypeRef, p: Pt, s: Sz) -> (i32, i32, i32) {
        unsafe {
            let (pv, sv) = (AXValueCreate(PT, &p as *const _ as *const c_void), AXValueCreate(SZ, &s as *const _ as *const c_void));
            let r1 = set(win, "AXPosition", pv);
            let r2 = set(win, "AXSize", sv);
            let r3 = set(win, "AXPosition", pv);
            CFRelease(pv);
            CFRelease(sv);
            (r1, r2, r3)
        }
    }

    // ---------------- 这块屏上窗口能用的区域 ----------------

    /// 屏幕上窗口能用的区域（扣掉菜单栏和程序坞），辅助功能的坐标系（全局、左上角为原点、单位是点）。
    /// 先问 NSScreen 要 visibleFrame；本进程不跑运行循环，NSScreen 的屏幕列表可能是旧的
    /// （后来建的虚拟屏不在里面、或者尺寸对不上），那时只按菜单栏的高度扣
    fn usable(display: u32) -> Rect {
        let b = unsafe { CGDisplayBounds(display) };
        if let Some(v) = objc2::rc::autoreleasepool(|_| ns_visible(display, b)) {
            return v;
        }
        const MENU: f64 = 25.0;
        Rect { o: Pt { x: b.o.x, y: b.o.y + MENU }, s: Sz { w: b.s.w, h: (b.s.h - MENU).max(100.0) } }
    }

    fn ns_visible(display: u32, b: Rect) -> Option<Rect> {
        unsafe {
            let screens: Option<Retained<AnyObject>> = msg_send![class!(NSScreen), screens];
            let screens = screens?;
            let n: usize = msg_send![&screens, count];
            // NSScreen 的坐标原点在主屏左下角、往上为正；换成左上角为原点要用主屏的高度
            let main_h = CGDisplayBounds(CGMainDisplayID()).s.h;
            let key = CFString::new("NSScreenNumber");
            for i in 0..n {
                let s: Retained<AnyObject> = msg_send![&screens, objectAtIndex: i];
                let desc: Option<Retained<AnyObject>> = msg_send![&s, deviceDescription];
                let Some(desc) = desc else { continue };
                let num: Option<Retained<AnyObject>> = msg_send![&desc, objectForKey: key.as_concrete_TypeRef() as *const AnyObject];
                let Some(num) = num else { continue };
                let id: u32 = msg_send![&num, unsignedIntValue];
                if id != display {
                    continue;
                }
                let f: Rect = msg_send![&s, frame];
                let v: Rect = msg_send![&s, visibleFrame];
                let top = |r: Rect| main_h - (r.o.y + r.s.h);
                let near = |a: f64, b: f64| (a - b).abs() < 1.5;
                // 和系统现在报的屏幕边界对不上：NSScreen 这份是旧的，不能用
                if !(near(f.s.w, b.s.w) && near(f.s.h, b.s.h) && near(f.o.x, b.o.x) && near(top(f), b.o.y)) {
                    return None;
                }
                if v.s.w < 100.0 || v.s.h < 100.0 {
                    return None;
                }
                return Some(Rect { o: Pt { x: v.o.x, y: top(v) }, s: v.s });
            }
            None
        }
    }

    // ---------------- 挪过的窗口：记着原位置 ----------------

    /// 挪过的窗口和它原来的位置、大小（窗口已 retain，地址存成 usize），以及现在铺在哪块屏上
    #[derive(Clone, Copy)]
    struct Moved {
        win: usize,
        p: Pt,
        s: Sz,
        display: u32,
    }
    /// 现在铺着的窗口：会话结束、拆屏前放回去
    static MOVED: std::sync::Mutex<Vec<Moved>> = std::sync::Mutex::new(Vec::new());
    /// 锁屏压屏时暂存的：窗口已经放回原位了，解锁重建虚拟屏后再铺回去
    static STASH: std::sync::Mutex<Vec<Moved>> = std::sync::Mutex::new(Vec::new());

    fn same(a: usize, b: CFTypeRef) -> bool {
        unsafe { CFEqual(a as CFTypeRef, b) != 0 }
    }

    fn remember(win: CFTypeRef, display: u32) {
        let mut moved = MOVED.lock().unwrap();
        // 同一个窗口挪第二次：还是记第一次挪之前的位置，只更新它现在在哪块屏
        if let Some(m) = moved.iter_mut().find(|m| same(m.win, win)) {
            m.display = display;
            return;
        }
        // 暂存名单里有它（锁屏期间又被点了一次）：原位置沿用暂存的那份
        let stashed = {
            let mut st = STASH.lock().unwrap();
            st.iter().position(|m| same(m.win, win)).map(|i| st.remove(i))
        };
        if let Some(m) = stashed {
            moved.push(Moved { display, ..m });
        } else if let Some((p, s)) = frame(win) {
            unsafe { CFRetain(win) };
            moved.push(Moved { win: win as usize, p, s, display });
        }
    }

    /// 窗口现在是不是就在记下的原位、原大小
    fn at_home(m: &Moved) -> bool {
        match frame(m.win as CFTypeRef) {
            Some((p, s)) => (p.x - m.p.x).abs() < 3.0 && (p.y - m.p.y).abs() < 3.0 && (s.w - m.s.w).abs() < 3.0 && (s.h - m.s.h).abs() < 3.0,
            None => false,
        }
    }

    /// 放回原位（窗口已经关掉的就跳过），返回放回了几个。不放掉窗口对象。
    /// 设一次不一定到位：窗口还算在窄的虚拟屏上时，应用会把宽度按那块屏夹住；刚退出全屏、动画没完时干脆不认。
    /// 所以设完要量，没到位的隔一会儿再设，最多几轮（调用方可能拿着虚拟屏的状态锁，总时长有上限）
    fn put_back(list: &[Moved]) -> usize {
        // 调度模式里进了全屏的：全屏着挪不动，先都退出来，等它们真的退完（最多 4 秒），再留出收尾动画的时间
        let mut fs: Vec<CFTypeRef> = Vec::new();
        for m in list {
            let win = m.win as CFTypeRef;
            // 卡住的应用最多等半秒
            unsafe { AXUIElementSetMessagingTimeout(win, 0.5) };
            if bool_attr(win, "AXFullScreen") == Some(true) {
                set(win, "AXFullScreen", CFBoolean::false_value().as_CFTypeRef());
                fs.push(win);
            }
        }
        if !fs.is_empty() {
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(4) && fs.iter().any(|w| bool_attr(*w, "AXFullScreen") == Some(true)) {
                std::thread::sleep(Duration::from_millis(150));
            }
            std::thread::sleep(Duration::from_millis(700));
        }
        // 还开着的窗口
        let mut todo: Vec<&Moved> = list.iter().filter(|m| frame(m.win as CFTypeRef).is_some()).collect();
        let alive = todo.len();
        for round in 0..6 {
            for m in &todo {
                set_frame(m.win as CFTypeRef, m.p, m.s);
            }
            todo.retain(|m| !at_home(m));
            if todo.is_empty() {
                if round > 0 {
                    log::info!("窗口放回原位：第 {} 轮才全部到位", round + 1);
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(if round == 0 { 120 } else { 250 }));
        }
        for m in &todo {
            let got = frame(m.win as CFTypeRef).map(|(p, s)| format!("{:.0},{:.0} {:.0}×{:.0}", p.x, p.y, s.w, s.h)).unwrap_or_default();
            log::warn!("窗口没能放回原位：要 {:.0},{:.0} {:.0}×{:.0}，实际 {got}", m.p.x, m.p.y, m.s.w, m.s.h);
        }
        alive - todo.len()
    }

    fn release(list: Vec<Moved>) {
        for m in list {
            unsafe { CFRelease(m.win as CFTypeRef) };
        }
    }

    /// 把挪过的窗口放回原位。`display`：只管铺在这块屏上的（None = 全部）。暂存名单不动
    pub fn restore_moved(display: Option<u32>) -> usize {
        let list: Vec<Moved> = {
            let mut moved = MOVED.lock().unwrap();
            let (take, keep) = std::mem::take(&mut *moved).into_iter().partition(|m| display.is_none_or(|d| m.display == d));
            *moved = keep;
            take
        };
        let n = put_back(&list);
        release(list);
        n
    }

    /// 锁屏压屏：铺在这块屏上的窗口放回原位，但名单留着（解锁后 unstash 铺回去）
    pub fn stash_moved(display: u32) -> usize {
        let list: Vec<Moved> = {
            let mut moved = MOVED.lock().unwrap();
            let (take, keep) = std::mem::take(&mut *moved).into_iter().partition(|m| m.display == display);
            *moved = keep;
            take
        };
        let n = put_back(&list);
        STASH.lock().unwrap().extend(list);
        n
    }

    /// 解锁后虚拟屏重建好了：把暂存的窗口铺到这块屏上（原位置记录还是最早那份）
    pub fn unstash_moved(display: u32) -> usize {
        let list = std::mem::take(&mut *STASH.lock().unwrap());
        if list.is_empty() {
            return 0;
        }
        {
            let mut moved = MOVED.lock().unwrap();
            for m in &list {
                if moved.iter().any(|x| same(x.win, m.win as CFTypeRef)) {
                    unsafe { CFRelease(m.win as CFTypeRef) };
                } else {
                    moved.push(Moved { display, ..*m });
                }
            }
        }
        replace_moved(display)
    }

    pub fn drop_stash() {
        release(std::mem::take(&mut *STASH.lock().unwrap()));
    }

    /// 屏幕边界变了（横竖互换、解锁后重建）：把铺在这块屏上的窗口按新的边界重新铺一次。原位置记录不动
    pub fn replace_moved(display: u32) -> usize {
        // 先各 retain 一份再放锁：铺的过程中别的线程可能正好在放回 / 放掉它们
        let wins: Vec<usize> = MOVED.lock().unwrap().iter().filter(|m| m.display == display).map(|m| unsafe { CFRetain(m.win as CFTypeRef) } as usize).collect();
        if wins.is_empty() {
            return 0;
        }
        let b = usable(display);
        let mut n = 0;
        for w in wins {
            let win = w as CFTypeRef;
            unsafe { AXUIElementSetMessagingTimeout(win, 0.5) };
            let (r1, _, r3) = set_frame(win, b.o, b.s);
            if r1 == 0 || r3 == 0 {
                n += 1;
                trim_to(win, b);
            }
            unsafe { CFRelease(win) };
        }
        n
    }

    // ---------------- 铺满 ----------------

    /// 上一次铺满的窗口比屏幕大多少倍（≤1 = 放得下），×1000 存着
    static NEED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    pub fn take_need() -> f64 {
        NEED.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0
    }
    /// 铺满之后量一下：应用窗口有最小尺寸，比屏幕大时放不满
    fn measure(win: CFTypeRef, b: Rect) {
        if let Some((_, s)) = frame(win) {
            if b.s.w > 0.0 && b.s.h > 0.0 {
                let need = (s.w / b.s.w).max(s.h / b.s.h);
                NEED.store((need * 1000.0) as u32, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// 系统把窗口往下推了（菜单栏比我们估的高，比如刘海屏）：按实际位置把高度收回来，别让底边伸到屏幕外面
    fn trim_to(win: CFTypeRef, b: Rect) {
        let Some((p, s)) = frame(win) else { return };
        let bottom = b.o.y + b.s.h;
        if p.y > b.o.y + 0.5 && p.y + s.h > bottom + 0.5 && bottom - p.y > 100.0 {
            unsafe {
                let ns = Sz { w: s.w, h: bottom - p.y };
                let sv = AXValueCreate(SZ, &ns as *const _ as *const c_void);
                set(win, "AXSize", sv);
                CFRelease(sv);
            }
        }
    }

    /// 原生全屏的窗口挪不动：先让它退出全屏（有动画，等它做完）
    fn leave_fullscreen(win: CFTypeRef) -> Result<(), String> {
        if bool_attr(win, "AXFullScreen") != Some(true) {
            return Ok(());
        }
        set(win, "AXFullScreen", CFBoolean::false_value().as_CFTypeRef());
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(4) {
            std::thread::sleep(Duration::from_millis(150));
            if bool_attr(win, "AXFullScreen") != Some(true) {
                // 退出全屏的动画还没完的时候挪不动
                std::thread::sleep(Duration::from_millis(700));
                return Ok(());
            }
        }
        Err("这个窗口在全屏模式，没能让它退出全屏（先在对方电脑上退出全屏再试）".into())
    }

    /// 把窗口铺满这块屏能用的区域（像双击标题栏），并记下它原来的位置
    fn place(win: CFTypeRef, display: u32) -> Result<(), String> {
        // 挪窗口、改大小给应用多一点时间，但也不能被卡住的应用拖住
        unsafe { AXUIElementSetMessagingTimeout(win, 1.5) };
        if stage() {
            return place_stage(win, display);
        }
        leave_fullscreen(win)?;
        let b = usable(display);
        remember(win, display);
        // 最小化的先还原
        let _ = set(win, "AXMinimized", CFBoolean::false_value().as_CFTypeRef());
        let (r1, r2, r3) = set_frame(win, b.o, b.s);
        if r1 != 0 && r3 != 0 {
            return Err(format!("挪不动这个窗口（辅助功能返回 {r1}/{r2}/{r3}）"));
        }
        trim_to(win, b);
        settle(win, b);
        measure(win, b);
        Ok(())
    }

    // ---------------- 调度模式：每个应用进全屏，各占一个桌面 ----------------

    /// 这次铺窗口按不按调度模式来（控制端每次请求时带着，见 session.rs 的 place / launch）
    static STAGE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    pub fn set_stage(on: bool) {
        STAGE.store(on, std::sync::atomic::Ordering::Relaxed);
    }
    fn stage() -> bool {
        STAGE.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 窗口的左上角在不在这块屏里
    fn on_display(win: CFTypeRef, display: u32) -> bool {
        let b = unsafe { CGDisplayBounds(display) };
        frame(win).is_some_and(|(p, _)| p.x >= b.o.x - 1.0 && p.x < b.o.x + b.s.w && p.y >= b.o.y - 1.0 && p.y < b.o.y + b.s.h)
    }

    /// 调度模式：把窗口挪到这块屏上再让它进系统的全屏——系统会给它单开一个桌面，
    /// 之后把哪个应用带到最前，系统就自己滑到它的那个桌面。
    /// 已经在这块屏上全屏的不动（调用方接着 raise 就切过去了）；应用不支持全屏就退回普通的铺满
    fn place_stage(win: CFTypeRef, display: u32) -> Result<(), String> {
        NEED.store(0, std::sync::atomic::Ordering::Relaxed);
        if bool_attr(win, "AXFullScreen") == Some(true) {
            if on_display(win, display) {
                return Ok(());
            }
            // 在别的屏上全屏着：先退出来才挪得动
            leave_fullscreen(win)?;
        }
        let b = usable(display);
        remember(win, display);
        let _ = set(win, "AXMinimized", CFBoolean::false_value().as_CFTypeRef());
        let (r1, r2, r3) = set_frame(win, b.o, b.s);
        if r1 != 0 && r3 != 0 {
            return Err(format!("挪不动这个窗口（辅助功能返回 {r1}/{r2}/{r3}）"));
        }
        trim_to(win, b);
        let r = set(win, "AXFullScreen", CFBoolean::true_value().as_CFTypeRef());
        let t = Instant::now();
        while r == 0 && t.elapsed() < Duration::from_millis(2500) {
            std::thread::sleep(Duration::from_millis(120));
            if bool_attr(win, "AXFullScreen") == Some(true) {
                log::info!("调度模式：窗口已进全屏，独占一个桌面");
                return Ok(());
            }
        }
        log::info!("调度模式：这个窗口进不了全屏（返回 {r}），按普通方式铺满");
        settle(win, b);
        measure(win, b);
        Ok(())
    }

    /// 窗口比目标小（不是“应用有最小尺寸、放不下”那种）= 没铺上
    fn short_of(win: CFTypeRef, b: Rect) -> bool {
        match frame(win) {
            Some((p, s)) => s.w < b.s.w - 4.0 || s.h < b.s.h - (p.y - b.o.y).max(0.0) - 4.0,
            None => false,
        }
    }

    /// 有的应用改大小是异步的、或者第一次只认一半（刚换屏、刚还原、带动画）：没铺上就再来；
    /// 还不行就按一下它自己的“缩放”按钮（等于双击标题栏，让应用自己放大），再按我们的区域收一遍
    fn settle(win: CFTypeRef, b: Rect) {
        if !short_of(win, b) {
            return;
        }
        std::thread::sleep(Duration::from_millis(160));
        set_frame(win, b.o, b.s);
        trim_to(win, b);
        if !short_of(win, b) {
            log::info!("窗口第一次没铺满，重铺后好了");
            return;
        }
        if let Some(z) = attr(win, "AXZoomButton") {
            let press = CFString::new("AXPress");
            unsafe {
                AXUIElementPerformAction(z, press.as_concrete_TypeRef() as *const c_void);
                CFRelease(z);
            }
            // 缩放有动画
            std::thread::sleep(Duration::from_millis(450));
            set_frame(win, b.o, b.s);
            trim_to(win, b);
        }
        let got = frame(win).map(|(_, s)| format!("{:.0}×{:.0}", s.w, s.h)).unwrap_or_default();
        if short_of(win, b) {
            log::warn!("窗口铺不满：要 {:.0}×{:.0}，实际 {got}（应用不让改大小）", b.s.w, b.s.h);
        } else {
            log::info!("窗口按了缩放按钮后铺满（{got}）");
        }
    }

    /// 铺完之后的说明：应用窗口有最小尺寸、放不满时提一句
    fn fill_note(win: CFTypeRef, display: u32) -> String {
        let b = usable(display);
        match frame(win) {
            Some((_, s)) if s.w - b.s.w > 4.0 || s.h - b.s.h > 4.0 => format!("（这个应用的窗口最小 {:.0}×{:.0}，放不满）", s.w, s.h),
            _ => String::new(),
        }
    }

    /// 把窗口带到最前面，并让它的应用成为当前应用（键盘输入才会进到它）
    fn raise(win: CFTypeRef, pid: i32) {
        let act = CFString::new("AXRaise");
        unsafe { AXUIElementPerformAction(win, act.as_concrete_TypeRef() as *const c_void) };
        if let Some(app) = app_el(pid, 0.5) {
            set(app, "AXFrontmost", CFBoolean::true_value().as_CFTypeRef());
            unsafe { CFRelease(app) };
        }
        objc2::rc::autoreleasepool(|_| unsafe {
            if let Some(app) = running_app(pid) {
                // NSApplicationActivateIgnoringOtherApps = 2
                let _: bool = msg_send![&app, activateWithOptions: 2usize];
            }
        });
    }

    pub fn place_front(display: u32) -> Result<String, String> {
        if !trusted() {
            return Err(format!("{NO_ACCESS}，挪不了窗口"));
        }
        let pid = frontmost_pid();
        if pid == 0 {
            return Err("没有找到最前面的应用".into());
        }
        let win = window_of(pid).ok_or("最前面的应用没有可挪动的窗口")?;
        let r = place(win, display);
        let note = fill_note(win, display);
        unsafe { CFRelease(win) };
        r?;
        Ok(format!("窗口已铺满这块屏{note}"))
    }

    /// 正在运行的普通应用（Dock 里有图标的那种）的窗口：(进程号, 序号, 应用名, 窗口标题)。老网页用
    pub fn list_windows() -> Vec<(i32, usize, String, String)> {
        let mut out = Vec::new();
        objc2::rc::autoreleasepool(|_| {
            for pid in regular_pids() {
                let Some(app) = (unsafe { running_app(pid) }) else { continue };
                let name = unsafe { app_name(&app) };
                for (idx, w) in windows_of(pid).into_iter().enumerate() {
                    let t = title_of(w);
                    let std_win = is_standard(w);
                    unsafe { CFRelease(w) };
                    if std_win {
                        out.push((pid, idx, name.clone(), t));
                    }
                }
            }
        });
        out
    }

    /// 把指定的窗口挪到这块屏上铺满，并把它带到最前面。按标题找；标题对不上（改过了）就按序号。老网页用
    pub fn place_window(display: u32, pid: i32, idx: usize, title: &str) -> Result<String, String> {
        if !trusted() {
            return Err(format!("{NO_ACCESS}，挪不了窗口"));
        }
        let wins = windows_of(pid);
        let pick = wins.iter().position(|w| !title.is_empty() && title_of(*w) == title).or_else(|| (idx < wins.len()).then_some(idx));
        let r = match pick {
            Some(i) => {
                let win = wins[i];
                let r = place(win, display);
                raise(win, pid);
                r.map(|_| "窗口已放到这块屏上".to_string())
            }
            None => Err("这个窗口已经不在了".into()),
        };
        for w in wins {
            unsafe { CFRelease(w) };
        }
        r
    }

    // ---------------- 正在运行的应用 ----------------

    unsafe fn running_app(pid: i32) -> Option<Retained<AnyObject>> {
        msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid]
    }

    unsafe fn ns_str(s: Option<Retained<AnyObject>>) -> String {
        s.map(|s| {
            let p: *const std::ffi::c_char = msg_send![&s, UTF8String];
            if p.is_null() { String::new() } else { std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned() }
        })
        .unwrap_or_default()
    }

    unsafe fn app_name(app: &AnyObject) -> String {
        ns_str(msg_send![app, localizedName])
    }

    /// 应用包的路径（/Applications/xxx.app）
    unsafe fn app_path(app: &AnyObject) -> String {
        let url: Option<Retained<AnyObject>> = msg_send![app, bundleURL];
        match url {
            Some(u) => ns_str(msg_send![&u, path]),
            None => String::new(),
        }
    }

    /// 正在运行的普通应用（Dock 里有图标的那种）的进程号：有窗口的排前面（按窗口从前到后，也就是最近用过的在前），
    /// 再是窗口不在当前桌面上的（最小化、别的桌面），最后是没有窗口的
    fn regular_pids() -> Vec<i32> {
        let me = std::process::id() as i32;
        let mut pids = window_pids(true);
        for p in window_pids(false) {
            if !pids.contains(&p) {
                pids.push(p);
            }
        }
        unsafe {
            let ws: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
            let apps: Retained<AnyObject> = msg_send![&ws, runningApplications];
            let n: usize = msg_send![&apps, count];
            for i in 0..n {
                let app: Retained<AnyObject> = msg_send![&apps, objectAtIndex: i];
                let pid: i32 = msg_send![&app, processIdentifier];
                if pid > 0 && !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
        }
        pids.retain(|p| {
            *p != me
                && unsafe {
                    running_app(*p).is_some_and(|app| {
                        // NSApplicationActivationPolicyRegular = 0
                        let policy: isize = msg_send![&app, activationPolicy];
                        let gone: bool = msg_send![&app, isTerminated];
                        policy == 0 && !gone
                    })
                }
        });
        pids
    }

    /// 正在运行的应用：每个应用一项。没有辅助功能权限时数不了窗口（n 都是 0），第二个返回值说明原因
    pub fn list_apps() -> (Vec<RunApp>, Option<String>) {
        let ok = trusted();
        let mut out = Vec::new();
        for pid in objc2::rc::autoreleasepool(|_| regular_pids()) {
            // 每个应用一个小的自动释放池：图标对象用完就放掉
            objc2::rc::autoreleasepool(|_| {
                let Some(app) = (unsafe { running_app(pid) }) else { return };
                let (name, path) = unsafe { (app_name(&app), app_path(&app)) };
                let n = if ok {
                    windows_of(pid)
                        .into_iter()
                        .filter(|w| {
                            let s = is_standard(*w);
                            unsafe { CFRelease(*w) };
                            s
                        })
                        .count()
                } else {
                    0
                };
                let (icon, aid) = if path.is_empty() {
                    (String::new(), String::new())
                } else {
                    let p = std::path::Path::new(&path);
                    (crate::apps::icon_cached(p), crate::apps::aid_of(p))
                };
                out.push(RunApp { pid, name, icon, aid, n });
            });
        }
        (out, (!ok).then(|| format!("{NO_ACCESS}，列不出窗口")))
    }

    /// 应用没有窗口：让它开一个（相当于在程序坞里点它的图标），不行就只把它叫到前面
    fn reopen(pid: i32) {
        let path = objc2::rc::autoreleasepool(|_| unsafe { running_app(pid).map(|a| app_path(&a)).unwrap_or_default() });
        let opened = !path.is_empty() && std::process::Command::new("/usr/bin/open").arg(&path).status().is_ok_and(|s| s.success());
        if !opened {
            objc2::rc::autoreleasepool(|_| unsafe {
                if let Some(app) = running_app(pid) {
                    let _: bool = msg_send![&app, activateWithOptions: 2usize];
                }
            });
        }
    }

    /// 把这个应用的当前窗口带到最前并铺满这块屏；没有窗口就先让它开一个（最多等 8 秒）
    pub fn place_app(display: u32, pid: i32) -> Result<String, String> {
        if !trusted() {
            return Err(format!("{NO_ACCESS}，挪不了窗口"));
        }
        let win = match window_of(pid) {
            Some(w) => w,
            None => {
                if objc2::rc::autoreleasepool(|_| unsafe { running_app(pid).is_none() }) {
                    return Err("这个应用已经退出了".into());
                }
                reopen(pid);
                let t = Instant::now();
                loop {
                    std::thread::sleep(Duration::from_millis(300));
                    if let Some(w) = window_of(pid) {
                        // 窗口刚出来还在做动画，稍等再挪
                        std::thread::sleep(Duration::from_millis(300));
                        break w;
                    }
                    if t.elapsed() > Duration::from_secs(8) {
                        return Err("这个应用没有打开窗口".into());
                    }
                }
            }
        };
        let r = place(win, display);
        raise(win, pid);
        let note = fill_note(win, display);
        unsafe { CFRelease(win) };
        r?;
        Ok(format!("窗口已铺满这块屏{note}"))
    }

    /// 只读的自查（不挪任何窗口）：列出正在运行的应用、算主屏能用的区域，顺便验证和系统接口对得上
    #[cfg(test)]
    pub fn probe() -> String {
        let (apps, err) = list_apps();
        let b = usable(unsafe { CGMainDisplayID() });
        let full = unsafe { CGDisplayBounds(CGMainDisplayID()) };
        format!(
            "应用 {} 个：{}；问题：{err:?}；主屏 {:.0}×{:.0}，能用的区域 ({:.0},{:.0}) {:.0}×{:.0}（NSScreen {}）",
            apps.len(),
            apps.iter().map(|a| format!("{}[{} 窗口, 图标 {} 字节, {}]", a.name, a.n, a.icon.len(), a.aid)).collect::<Vec<_>>().join("、"),
            full.s.w,
            full.s.h,
            b.o.x,
            b.o.y,
            b.s.w,
            b.s.h,
            if objc2::rc::autoreleasepool(|_| ns_visible(unsafe { CGMainDisplayID() }, full)).is_some() { "对得上" } else { "用不了，按菜单栏高度扣" },
        )
    }

    /// 打开应用之后：等最前面换成新应用、而且它有了窗口（最多 12 秒），再铺满
    pub fn after_launch(display: u32, before: i32) -> Result<String, String> {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(12) {
            std::thread::sleep(Duration::from_millis(300));
            let pid = frontmost_pid();
            if pid == 0 || (pid == before && t.elapsed() < Duration::from_secs(3)) {
                continue;
            }
            if let Some(w) = window_of(pid) {
                unsafe { CFRelease(w) };
                std::thread::sleep(Duration::from_millis(300));
                return place_front(display);
            }
        }
        Err("应用打开了，但一直没等到它的窗口".into())
    }
}

#[cfg(windows)]
mod win {
    use super::RunApp;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows::core::{BOOL, PCSTR, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Threading::{
        AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_MENU};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, FindWindowExW, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowPlacement, GetWindowRect,
        GetWindowThreadProcessId, InternalGetWindowText, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, IsZoomed, SetForegroundWindow, SetWindowPlacement,
        ShowWindow, GWL_EXSTYLE, GWL_STYLE, GW_OWNER, SW_MAXIMIZE, SW_SHOWNORMAL, WINDOWPLACEMENT, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_MAXIMIZEBOX,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    fn from_wide(s: &[u16]) -> String {
        String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())])
    }
    fn hwnd(h: isize) -> HWND {
        HWND(h as *mut c_void)
    }

    /// 在一个新线程上做窗口操作。工作线程池里的线程可能被别处挂到了锁屏 / UAC 的安全桌面上（挂上就不换回来），
    /// 在那上面枚举到的不是用户的窗口；新线程一定在本进程启动时所在的桌面（用户桌面）上
    fn on_desktop<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
        std::thread::Builder::new()
            .name("winplace".into())
            .spawn(f)
            .map_err(|e| format!("起不了线程：{e}"))?
            .join()
            .map_err(|_| "窗口操作出错了".to_string())
    }

    /// 现在是不是停在锁屏 / 登录 / UAC 界面上（这时用户桌面上的窗口挪了也看不到，切到前面也切不了）
    fn on_secure_desktop() -> bool {
        crate::winutil::input_desktop_name().is_some_and(|n| !n.eq_ignore_ascii_case("Default"))
    }

    fn class_of(h: HWND) -> String {
        let mut buf = [0u16; 128];
        let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
    }

    /// 窗口标题。用不发消息的接口取：对方应用卡住了也不会把我们拖住
    fn title_of(h: HWND) -> String {
        let mut buf = [0u16; 256];
        let n = unsafe { InternalGetWindowText(h, &mut buf) }.max(0) as usize;
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
    }

    /// 窗口是不是被系统“隐身”了（别的虚拟桌面上的窗口、挂起的商店应用：看着是可见的，其实没显示）。
    /// 这个接口在 dwmapi.dll 里，运行时再找：找不到（或系统太老不认这个属性）就当没隐身
    fn cloaked(h: HWND) -> bool {
        type F = unsafe extern "system" fn(HWND, u32, *mut c_void, u32) -> i32;
        static FUNC: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        let f = FUNC.get_or_init(|| unsafe {
            let lib = LoadLibraryW(PCWSTR(wide("dwmapi.dll").as_ptr())).ok()?;
            GetProcAddress(lib, PCSTR(b"DwmGetWindowAttribute\0".as_ptr())).map(|p| p as usize)
        });
        let Some(f) = *f else { return false };
        let f: F = unsafe { std::mem::transmute(f) };
        let mut v = 0u32;
        // DWMWA_CLOAKED = 14
        unsafe { f(h, 14, &mut v as *mut u32 as *mut c_void, 4) == 0 && v != 0 }
    }

    /// 算不算一个“应用窗口”（任务栏上会有的那种）：可见、有标题、不是工具窗口、没被隐身、不是桌面本身
    fn eligible(h: HWND) -> bool {
        unsafe {
            if !IsWindowVisible(h).as_bool() {
                return false;
            }
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            if ex & WS_EX_TOOLWINDOW.0 != 0 {
                return false;
            }
            // 有主人的窗口（对话框之类）、不接受激活的窗口不算，除非它自己要求上任务栏
            let owned = GetWindow(h, GW_OWNER).is_ok_and(|o| !o.0.is_null());
            if (owned || ex & WS_EX_NOACTIVATE.0 != 0) && ex & WS_EX_APPWINDOW.0 == 0 {
                return false;
            }
        }
        if title_of(h).is_empty() || cloaked(h) {
            return false;
        }
        !matches!(class_of(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
    }

    unsafe extern "system" fn on_window(h: HWND, data: LPARAM) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<isize>);
        out.push(h.0 as isize);
        true.into()
    }

    /// 全部应用窗口，从前到后（系统就是按这个顺序给的，最近用过的在前）
    fn top_windows() -> Vec<isize> {
        let mut all: Vec<isize> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(on_window), LPARAM(&mut all as *mut _ as isize));
        }
        all.retain(|h| eligible(hwnd(*h)));
        all
    }

    fn pid_of(h: HWND) -> u32 {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        pid
    }

    /// 窗口属于哪个应用进程。商店应用的窗口外面套着一层系统的壳（ApplicationFrameHost），真正的应用是里面那个子窗口的进程
    fn app_pid(h: HWND) -> u32 {
        let pid = pid_of(h);
        if class_of(h) == "ApplicationFrameWindow" {
            let cls = wide("Windows.UI.Core.CoreWindow");
            if let Ok(c) = unsafe { FindWindowExW(Some(h), None, PCWSTR(cls.as_ptr()), PCWSTR::null()) } {
                let p = pid_of(c);
                if !c.0.is_null() && p != 0 {
                    return p;
                }
            }
        }
        pid
    }

    fn exe_of(pid: u32) -> Option<PathBuf> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut n = buf.len() as u32;
            let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
            let _ = CloseHandle(h);
            r.ok()?;
            Some(PathBuf::from(String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())])))
        }
    }

    /// exe 的“文件描述”（任务管理器里显示的那个名字）
    fn file_desc(exe: &Path) -> Option<String> {
        let w: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        unsafe {
            let n = GetFileVersionInfoSizeW(PCWSTR(w.as_ptr()), None);
            if n == 0 {
                return None;
            }
            let mut buf = vec![0u8; n as usize];
            GetFileVersionInfoW(PCWSTR(w.as_ptr()), None, n, buf.as_mut_ptr() as *mut c_void).ok()?;
            let query = |sub: &str| -> Option<(*const u16, usize)> {
                let q = wide(sub);
                let mut p: *mut c_void = std::ptr::null_mut();
                let mut len = 0u32;
                (VerQueryValueW(buf.as_ptr() as *const c_void, PCWSTR(q.as_ptr()), &mut p, &mut len).as_bool() && !p.is_null() && len > 0).then_some((p as *const u16, len as usize))
            };
            // 文件里写了哪些语言就按哪些找；再试几个常见的
            let mut langs: Vec<(u16, u16)> = Vec::new();
            if let Some((p, bytes)) = query("\\VarFileInfo\\Translation") {
                let s = std::slice::from_raw_parts(p, bytes / 2);
                langs.extend(s.chunks_exact(2).map(|c| (c[0], c[1])));
            }
            langs.extend([(0x0804, 0x04b0), (0x0409, 0x04b0), (0x0409, 0x04e4), (0x0000, 0x04b0)]);
            for (l, c) in langs {
                if let Some((p, chars)) = query(&format!("\\StringFileInfo\\{l:04x}{c:04x}\\FileDescription")) {
                    let s = from_wide(std::slice::from_raw_parts(p, chars)).trim().to_string();
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
            }
            None
        }
    }

    /// 应用名：exe 的文件描述，取不到用文件名（去掉 .exe）。按路径缓存
    fn name_of(exe: &Path) -> String {
        static NAMES: Mutex<Option<std::collections::HashMap<PathBuf, String>>> = Mutex::new(None);
        if let Some(n) = NAMES.lock().unwrap().as_ref().and_then(|m| m.get(exe)) {
            return n.clone();
        }
        let name = file_desc(exe).unwrap_or_else(|| exe.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
        NAMES.lock().unwrap().get_or_insert_with(Default::default).insert(exe.to_path_buf(), name.clone());
        name
    }

    fn is_self(pid: u32, exe: Option<&Path>) -> bool {
        // 我们自己的窗口（遮罩、浮窗是同一个 exe 起的另一个进程）不算
        pid == std::process::id() || exe.is_some_and(|e| std::env::current_exe().is_ok_and(|me| me == e))
    }

    /// 正在运行的应用：有窗口的顶层窗口按进程归到一起，每个应用一项，最近用过的在前
    pub fn list_apps() -> (Vec<RunApp>, Option<String>) {
        let r = on_desktop(|| {
            let mut out: Vec<RunApp> = Vec::new();
            for h in top_windows() {
                let h = hwnd(h);
                let pid = app_pid(h);
                if pid == 0 {
                    continue;
                }
                if let Some(a) = out.iter_mut().find(|a| a.pid == pid as i32) {
                    a.n += 1;
                    continue;
                }
                let exe = exe_of(pid);
                if is_self(pid, exe.as_deref()) {
                    continue;
                }
                let (mut name, icon, aid) = match &exe {
                    Some(p) => (name_of(p), crate::apps::icon_cached(p), crate::apps::aid_of(p)),
                    None => (String::new(), String::new(), String::new()),
                };
                // 商店应用的 exe 往往没有文件描述，名字就是个内部代号：用窗口标题更像样
                if name.is_empty() || (class_of(h) == "ApplicationFrameWindow" && exe.as_deref().and_then(file_desc).is_none()) {
                    name = title_of(h);
                }
                out.push(RunApp { pid: pid as i32, name, icon, aid, n: 1 });
            }
            out
        });
        match r {
            Ok(l) => (l, None),
            Err(e) => (Vec::new(), Some(e)),
        }
    }

    /// 挪过的窗口和它原来的摆放（位置、大小、是不是最大化 / 最小化）：会话结束时放回去
    static MOVED: Mutex<Vec<(isize, WINDOWPLACEMENT)>> = Mutex::new(Vec::new());

    fn remember(h: HWND, wp: WINDOWPLACEMENT) {
        let mut moved = MOVED.lock().unwrap();
        // 同一个窗口挪第二次：还是记第一次挪之前的
        if !moved.iter().any(|m| m.0 == h.0 as isize) {
            moved.push((h.0 as isize, wp));
        }
    }

    pub fn restore_moved() -> usize {
        let list = std::mem::take(&mut *MOVED.lock().unwrap());
        if list.is_empty() {
            return 0;
        }
        on_desktop(move || {
            let mut n = 0;
            for (h, mut wp) in list {
                let h = hwnd(h);
                unsafe {
                    // 窗口已经关了、或者应用卡住了：跳过
                    if !IsWindow(Some(h)).as_bool() || IsHungAppWindow(h).as_bool() {
                        continue;
                    }
                    wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
                    if SetWindowPlacement(h, &wp).is_ok() {
                        n += 1;
                    }
                }
            }
            n
        })
        .unwrap_or(0)
    }

    /// 把窗口带到最前面并让它接收键盘。系统不让后台进程随便抢前台：先借当前前台线程的输入状态试；
    /// 不行再用老办法——按一下 Alt 键，系统就认为“用户刚操作过”，放行
    unsafe fn foreground(h: HWND) {
        let fg = GetForegroundWindow();
        if fg == h {
            return;
        }
        let (me, other) = (GetCurrentThreadId(), GetWindowThreadProcessId(fg, None));
        let attached = other != 0 && other != me && AttachThreadInput(me, other, true).as_bool();
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if attached {
            let _ = AttachThreadInput(me, other, false);
        }
        if GetForegroundWindow() != h {
            // 按下 → 切过去 → 松开：松开落在新窗口上，两边都不会因为“单按了一下 Alt”把菜单栏点亮
            crate::vdisplay::note_remote_input();
            keybd_event(VK_MENU.0 as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
            let _ = SetForegroundWindow(h);
            keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_KEYUP, 0);
        }
    }

    /// 把窗口挪到目标显示器上最大化（系统自己避开任务栏），并带到最前面
    unsafe fn place_hwnd(h: HWND, display: &str) -> Result<(), String> {
        if !IsWindow(Some(h)).as_bool() {
            return Err("这个窗口已经不在了".into());
        }
        if IsHungAppWindow(h).as_bool() {
            return Err("这个应用没有响应".into());
        }
        // 目标显示器在虚拟桌面上的位置（像素）
        let d = crate::displays::find(display);
        let (dx, dy, dw, dh) = (d.x as i32, d.y as i32, (d.width as i32).max(200), (d.height as i32).max(200));
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(h, &mut wp).map_err(|e| format!("读不到窗口的位置：{}", e.message()))?;
        remember(h, wp);
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        let minimized = IsIconic(h).as_bool();
        let on_target = !minimized && cx >= dx && cx < dx + dw && cy >= dy && cy < dy + dh;
        let can_max = GetWindowLongW(h, GWL_STYLE) as u32 & WS_MAXIMIZEBOX.0 != 0;
        if on_target {
            // 已经在这块屏上：没最大化的最大化一下就行（不能最大化的窗口，比如计算器，保持原样）
            if can_max && !IsZoomed(h).as_bool() {
                let _ = ShowWindow(h, SW_MAXIMIZE);
            }
        } else {
            // 在别的屏上、或者最小化着：先按“普通大小”摆到目标屏里（最大化 / 最小化的窗口直接挪不动），
            // 再最大化——系统是按窗口所在的屏来最大化的
            let n = wp.rcNormalPosition;
            let (w, hgt) = ((n.right - n.left).clamp(200, (dw - 80).max(200)), (n.bottom - n.top).clamp(150, (dh - 80).max(150)));
            let (x, y) = (dx + (dw - w) / 2, dy + (dh - hgt) / 2);
            let mut np = wp;
            np.flags = Default::default();
            np.showCmd = SW_SHOWNORMAL.0 as u32;
            np.rcNormalPosition = RECT { left: x, top: y, right: x + w, bottom: y + hgt };
            SetWindowPlacement(h, &np).map_err(|e| format!("挪不动这个窗口：{}", e.message()))?;
            if can_max {
                let _ = ShowWindow(h, SW_MAXIMIZE);
            }
        }
        foreground(h);
        Ok(())
    }

    fn secure_err() -> String {
        "对方电脑停在锁屏或权限确认界面上，先解锁再试".into()
    }

    /// 把这个应用最靠前的窗口带到最前并最大化到目标显示器
    pub fn place_app(display: &str, pid: i32) -> Result<String, String> {
        if on_secure_desktop() {
            return Err(secure_err());
        }
        let display = display.to_string();
        on_desktop(move || {
            let h = top_windows().into_iter().map(hwnd).find(|h| app_pid(*h) == pid as u32).map(|h| h.0 as isize);
            match h {
                Some(h) => unsafe { place_hwnd(hwnd(h), &display) }.map(|_| "窗口已铺满这块屏".to_string()),
                None => Err("这个应用没有可以显示的窗口（可能只在托盘里，或者已经退出了）".into()),
            }
        })?
    }

    fn front_app_window() -> Option<isize> {
        let h = unsafe { GetForegroundWindow() };
        (!h.0.is_null() && eligible(h) && !is_self(pid_of(h), None)).then_some(h.0 as isize)
    }

    pub fn frontmost_pid() -> i32 {
        let h = unsafe { GetForegroundWindow() };
        if h.0.is_null() {
            return 0;
        }
        app_pid(h) as i32
    }

    pub fn place_front(display: &str) -> Result<String, String> {
        if on_secure_desktop() {
            return Err(secure_err());
        }
        let display = display.to_string();
        on_desktop(move || match front_app_window() {
            Some(h) => unsafe { place_hwnd(hwnd(h), &display) }.map(|_| "窗口已铺满这块屏".to_string()),
            None => Err("没有找到最前面的应用窗口".into()),
        })?
    }

    /// 打开应用之后：等最前面换成新应用的窗口（最多 12 秒），再最大化到目标显示器
    pub fn after_launch(display: &str, before: i32) -> Result<String, String> {
        let display = display.to_string();
        on_desktop(move || {
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(12) {
                std::thread::sleep(Duration::from_millis(300));
                let Some(h) = front_app_window() else { continue };
                let pid = app_pid(hwnd(h)) as i32;
                // 最前面的还是打开之前那个应用：再等等（要打开的本来就是它的话，3 秒后也照样铺）
                if pid == before && t.elapsed() < Duration::from_secs(3) {
                    continue;
                }
                // 窗口刚出来还在初始化，稍等再挪
                std::thread::sleep(Duration::from_millis(400));
                return unsafe { place_hwnd(hwnd(h), &display) }.map(|_| "窗口已铺满这块屏".to_string());
            }
            Err("应用打开了，但一直没等到它的窗口".into())
        })?
    }
}

/// 上一次铺满到虚拟屏的窗口要屏幕的多少倍才放得下（> 1 = 放不下；取过就清零）。Windows 是系统最大化，没有这回事
pub fn take_need() -> f64 {
    #[cfg(target_os = "macos")]
    return mac::take_need();
    #[allow(unreachable_code)]
    0.0
}

/// 会话全部结束 / 手动关掉虚拟屏：把挪过的窗口都放回原来的位置和大小，锁屏时暂存的名单也清掉
pub fn restore_moved() {
    restore_moved_keep_stash();
    drop_stash();
}

/// 拆虚拟屏之前：把挪过的窗口放回原来的位置和大小（屏一拆系统会把它们随便堆到主屏上，原来的位置就丢了）。
/// 锁屏时暂存的名单不动
pub fn restore_moved_keep_stash() {
    #[cfg(target_os = "macos")]
    let n = mac::restore_moved(None);
    #[cfg(windows)]
    let n = win::restore_moved();
    #[cfg(not(any(target_os = "macos", windows)))]
    let n = 0;
    if n > 0 {
        log::info!("已把 {n} 个挪过的窗口放回原位");
    }
}

/// 只拆某一块虚拟屏之前（别的会话还在）：把铺在这块屏上的窗口放回原位
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn restore_moved_on(display: &str) {
    #[cfg(target_os = "macos")]
    if let Ok(d) = display.parse() {
        let n = mac::restore_moved(Some(d));
        if n > 0 {
            log::info!("已把 {n} 个铺在虚拟屏 {display} 上的窗口放回原位");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = display;
}

/// 这块屏的边界变了（虚拟屏横竖互换）：把铺在它上面的窗口按新的边界重新铺一次。原位置记录不变，断开时仍放回原位
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn replace_moved(display: &str) {
    #[cfg(target_os = "macos")]
    if let Ok(d) = display.parse() {
        let n = mac::replace_moved(d);
        if n > 0 {
            log::info!("屏幕 {display} 的方向变了，已把 {n} 个窗口重新铺满");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = display;
}

/// 锁屏时要先拆掉虚拟屏：铺在这块屏上的窗口放回原位，但名单留着，解锁重建后用 `unstash_moved` 铺回去
pub fn stash_moved(display: &str) {
    #[cfg(target_os = "macos")]
    if let Ok(d) = display.parse() {
        let n = mac::stash_moved(d);
        if n > 0 {
            log::info!("锁屏：先把 {n} 个铺在虚拟屏上的窗口放回原位，解锁后再铺回去");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = display;
}

/// 解锁后虚拟屏重建好了：把锁屏时暂存的窗口铺到这块屏上
pub fn unstash_moved(display: &str) {
    #[cfg(target_os = "macos")]
    match display.parse() {
        Ok(d) => {
            let n = mac::unstash_moved(d);
            if n > 0 {
                log::info!("已解锁：把 {n} 个窗口重新铺到虚拟屏上");
            }
        }
        Err(_) => mac::drop_stash(),
    }
    #[cfg(not(target_os = "macos"))]
    let _ = display;
}

/// 暂存的名单不要了（解锁后没有再开虚拟屏）
pub fn drop_stash() {
    #[cfg(target_os = "macos")]
    mac::drop_stash();
}

/// 最前面的应用的进程号（打开应用前记一下，好认出新出来的窗口）
pub fn frontmost_pid() -> i32 {
    #[cfg(target_os = "macos")]
    return mac::frontmost_pid();
    #[cfg(windows)]
    return win::frontmost_pid();
    #[allow(unreachable_code)]
    0
}

/// 最前面那个应用的当前窗口铺满这块屏
pub fn place_front(display: &str) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    return mac::place_front(mac::display_id(display));
    #[cfg(windows)]
    return win::place_front(display);
    #[allow(unreachable_code)]
    {
        let _ = display;
        Err("这个系统暂不支持铺满窗口".into())
    }
}

/// 老格式的窗口列表（老网页还在用）：[{pid, idx, app, title}]。Windows 不给（新网页用 `apps_messages`）
pub fn list_windows() -> Vec<serde_json::Value> {
    #[cfg(target_os = "macos")]
    return mac::list_windows().into_iter().map(|(pid, idx, app, title)| serde_json::json!({ "pid": pid, "idx": idx, "app": app, "title": title })).collect();
    #[allow(unreachable_code)]
    Vec::new()
}

/// 正在运行的应用（每个应用一项，最近用过的在前）；第二个返回值是要告诉控制端的问题（比如没有辅助功能权限）
pub fn list_apps() -> (Vec<RunApp>, Option<String>) {
    #[cfg(target_os = "macos")]
    return mac::list_apps();
    #[cfg(windows)]
    return win::list_apps();
    #[allow(unreachable_code)]
    (Vec::new(), Some("这个系统暂不支持列出应用".into()))
}

/// 回给控制端的“正在运行的应用”（阻塞：要取图标、数窗口）。
/// 协议：控制端 `{t:"wins", v:2}` → 分几条回 `{t:"wins", v:2, apps:[{pid, name, icon, aid, n}], part, last}`，
/// 一条控制在 ~48KB 以内（和 apps.rs 一样）；有问题时最后一条带 `err`（列表可能是空的，也可能只是数不了窗口）
pub fn apps_messages() -> Vec<String> {
    use serde_json::{json, Value};
    const BUDGET: usize = 48 * 1024;
    let (list, err) = list_apps();
    let mut out = Vec::new();
    let mut cur: Vec<Value> = Vec::new();
    let mut size = 0;
    for a in &list {
        let n = a.icon.len() + a.name.len() + a.aid.len() + 60;
        if !cur.is_empty() && size + n > BUDGET {
            out.push(std::mem::take(&mut cur));
            size = 0;
        }
        size += n;
        cur.push(json!({ "pid": a.pid, "name": a.name, "icon": a.icon, "aid": a.aid, "n": a.n }));
    }
    out.push(cur);
    let total = out.len();
    out.into_iter()
        .enumerate()
        .map(|(i, l)| {
            let last = i + 1 == total;
            let mut m = json!({ "t": "wins", "v": 2, "apps": l, "part": i, "last": last });
            if let (true, Some(e)) = (last, &err) {
                m["err"] = json!(e);
            }
            m.to_string()
        })
        .collect()
}

/// 把指定的窗口（按标题 / 序号找，老网页用）挪到这块屏上铺满并带到最前。Windows 上没有窗口序号，按应用处理
pub fn place_window(display: &str, pid: i32, idx: usize, title: &str) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    return mac::place_window(mac::display_id(display), pid, idx, title);
    #[cfg(windows)]
    {
        let _ = (idx, title);
        return win::place_app(display, pid);
    }
    #[allow(unreachable_code)]
    {
        let _ = (display, pid, idx, title);
        Err("这个系统暂不支持挪窗口".into())
    }
}

/// 把这个应用的当前窗口带到最前并铺满这块屏（像双击标题栏）；应用没有窗口时先让它开一个
pub fn place_app(display: &str, pid: i32) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    return mac::place_app(mac::display_id(display), pid);
    #[cfg(windows)]
    return win::place_app(display, pid);
    #[allow(unreachable_code)]
    {
        let _ = (display, pid);
        Err("这个系统暂不支持挪窗口".into())
    }
}

/// 接下来铺窗口按不按“调度模式”来：开着时窗口进系统全屏、各占一个桌面（只有 macOS 有；别的系统照常铺满）
pub fn set_stage(on: bool) {
    #[cfg(target_os = "macos")]
    mac::set_stage(on);
    let _ = on;
}

/// 从控制端打开应用之后：等它的窗口出来，铺满这块屏
pub fn after_launch(display: &str, before: i32) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    return mac::after_launch(mac::display_id(display), before);
    #[cfg(windows)]
    return win::after_launch(display, before);
    #[allow(unreachable_code)]
    {
        let _ = (display, before);
        Err("不支持".into())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    /// 真机上只读地跑一遍（`cargo test winplace -- --ignored --nocapture`）：不挪窗口、不建屏
    #[test]
    #[ignore]
    fn real_apps_list() {
        let s = super::mac::probe();
        println!("{s}");
        let msgs = super::apps_messages();
        assert!(!msgs.is_empty() && msgs.iter().all(|m| m.len() < 80 * 1024));
        assert!(msgs.last().unwrap().contains("\"last\":true"));
    }
}
