//! macOS 遮罩子进程（见 overlay.rs）：主线程跑 NSApplication，标准输入上的命令转到主线程执行。
//! - 隐私屏：每块屏幕一个无边框窗口，层级最高（CGShieldingWindowLevel），`sharingType = none`，鼠标穿透；
//!   先以全透明建出来并把窗口号报给父进程，父进程让采集排除它们之后再发 `show` 变黑。
//! - 画笔：主屏上一个透明、鼠标穿透的窗口（层级低于隐私屏，会进入采集画面），每笔一个 CAShapeLayer。
//! - 紧急解除：只监听的键盘事件监听（CGEventTap），⌃⌥⇧X 关掉隐私屏、清除笔迹。
use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{class, msg_send};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_void, CString};
use std::io::BufRead;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGSize {
    width: f64,
    height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}
unsafe impl Encode for CGPoint {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[Encoding::Double, Encoding::Double]);
}
unsafe impl Encode for CGSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[Encoding::Double, Encoding::Double]);
}
unsafe impl Encode for CGRect {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
}
#[repr(C)]
struct OpaquePath([u8; 0]);
#[repr(C)]
struct OpaqueColor([u8; 0]);
unsafe impl RefEncode for OpaquePath {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGPath", &[]));
}
unsafe impl RefEncode for OpaqueColor {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn _CGSDefaultConnection() -> i32;
    fn CGSSetConnectionProperty(cid: i32, target: i32, key: *const c_void, value: *const c_void) -> i32;
    fn CGShieldingWindowLevel() -> i32;
    fn CGPathCreateMutable() -> *mut OpaquePath;
    fn CGPathMoveToPoint(path: *mut OpaquePath, m: *const c_void, x: f64, y: f64);
    fn CGPathAddLineToPoint(path: *mut OpaquePath, m: *const c_void, x: f64, y: f64);
    fn CGPathCloseSubpath(path: *mut OpaquePath);
    fn CGPathRelease(path: *mut OpaquePath);
    fn CGColorCreateGenericRGB(r: f64, g: f64, b: f64, a: f64) -> *mut OpaqueColor;
    fn CGColorRelease(c: *mut OpaqueColor);
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, cb: TapCallback, info: *mut c_void) -> *mut c_void;
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    fn CGEventGetIntegerValueField(ev: *mut c_void, field: u32) -> i64;
    fn CGEventGetFlags(ev: *mut c_void) -> u64;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFMachPortCreateRunLoopSource(alloc: *const c_void, port: *mut c_void, order: isize) -> *mut c_void;
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, src: *mut c_void, mode: *const c_void);
    static kCFRunLoopCommonModes: *const c_void;
}
#[link(name = "AppKit", kind = "framework")]
extern "C" {}
#[link(name = "QuartzCore", kind = "framework")]
extern "C" {}
extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(q: *const c_void, ctx: *mut c_void, work: extern "C" fn(*mut c_void));
    fn dispatch_after_f(when: u64, q: *const c_void, ctx: *mut c_void, work: extern "C" fn(*mut c_void));
    fn dispatch_time(when: u64, delta: i64) -> u64;
}

type TapCallback = extern "C" fn(*mut c_void, u32, *mut c_void, *mut c_void) -> *mut c_void;

fn main_q() -> *const c_void {
    unsafe { &_dispatch_main_q as *const c_void }
}

/// 把一段活交给主线程做
fn on_main(f: impl FnOnce() + Send + 'static) {
    extern "C" fn tramp(ctx: *mut c_void) {
        let f: Box<Box<dyn FnOnce()>> = unsafe { Box::from_raw(ctx as *mut Box<dyn FnOnce()>) };
        f();
    }
    let b: Box<Box<dyn FnOnce()>> = Box::new(Box::new(f));
    unsafe { dispatch_async_f(main_q(), Box::into_raw(b) as *mut c_void, tramp) };
}

/// 过一会儿再在主线程上做
fn on_main_after(secs: f64, f: impl FnOnce() + Send + 'static) {
    extern "C" fn tramp(ctx: *mut c_void) {
        let f: Box<Box<dyn FnOnce()>> = unsafe { Box::from_raw(ctx as *mut Box<dyn FnOnce()>) };
        f();
    }
    let b: Box<Box<dyn FnOnce()>> = Box::new(Box::new(f));
    unsafe {
        let when = dispatch_time(0, (secs * 1e9) as i64);
        dispatch_after_f(when, main_q(), Box::into_raw(b) as *mut c_void, tramp);
    }
}

fn nsstring(s: &str) -> Retained<AnyObject> {
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
    unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
}

fn color(name: &str) -> Retained<AnyObject> {
    let cls: &AnyClass = class!(NSColor);
    unsafe {
        match name {
            "black" => msg_send![cls, blackColor],
            "white" => msg_send![cls, whiteColor],
            "gray" => msg_send![cls, lightGrayColor],
            "darkGray" => msg_send![cls, darkGrayColor],
            _ => msg_send![cls, clearColor],
        }
    }
}

struct Stroke {
    layer: Retained<AnyObject>,
    pts: Vec<(f64, f64)>,
    owner: String,
    fade: f64,
}

#[derive(Default)]
struct Ui {
    privacy: Vec<Retained<AnyObject>>,
    /// 屏幕块数变了时，新遮罩还没被采集排除之前，旧遮罩继续挡着；新的变黑后再关掉
    privacy_old: Vec<Retained<AnyObject>>,
    /// 开隐私屏时的参数和当时各屏幕的位置：屏幕布局一变（接上虚拟屏、改分辨率、插拔显示器）就按新布局重铺
    privacy_cfg: Option<Value>,
    frames: Vec<(f64, f64, f64, f64)>,
    watching: bool,
    draw_win: Option<Retained<AnyObject>>,
    /// 画笔窗口里放笔迹的图层（坐标原点在左上角）
    canvas: Option<Retained<AnyObject>>,
    /// 画笔窗口覆盖的屏幕大小（点）
    canvas_size: (f64, f64),
    strokes: HashMap<String, Stroke>,
    order: Vec<String>,
}

thread_local! {
    static UI: RefCell<Ui> = RefCell::new(Ui::default());
}

static PARENT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

pub fn run() -> anyhow::Result<()> {
    let parent: i64 = std::env::args().skip_while(|a| a != "--overlay").nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    PARENT.store(parent, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        // 不出现在程序坞，也不抢焦点
        let _: Bool = msg_send![&app, setActivationPolicy: 2isize];
    }
    install_hotkey();
    std::thread::Builder::new().name("overlay-in".into()).spawn(|| {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            on_main(move || handle(v));
        }
        // 父进程没了：窗口随进程一起消失
        std::process::exit(0);
    })?;
    unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![&app, run];
    }
    Ok(())
}

fn reply(v: &Value, mut r: Value) {
    if let Some(rid) = v.get("rid") {
        r["rid"] = rid.clone();
        crate::overlay::emit(r);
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
        "show" => {
            let old = UI.with(|u| {
                let mut u = u.borrow_mut();
                for w in &u.privacy {
                    unsafe {
                        let _: () = msg_send![&**w, setAlphaValue: 1.0f64];
                        let _: () = msg_send![&**w, orderFrontRegardless];
                    }
                }
                std::mem::take(&mut u.privacy_old)
            });
            // 新遮罩已经变黑，换下来的旧遮罩可以关了
            for w in old {
                unsafe {
                    let _: () = msg_send![&w, orderOut: std::ptr::null::<AnyObject>()];
                    let _: () = msg_send![&w, close];
                }
            }
            reply(&v, json!({ "ok": true }));
        }
        // 隐私屏期间藏 / 放本机指针（主进程按各会话的指针画法决定）；隐私屏没开时不藏
        "cursor" => hide_cursor(v["hide"] == true && privacy_showing()),
        "draw" => draw(&v),
        "indicator" => indicator(&v),
        "meet-layers" => {
            let r = meet_layers(&v);
            reply(&v, r);
        }
        "meet-img" => meet_img(&v),
        _ => reply(&v, json!({ "ok": false, "error": "未知命令" })),
    }
}

/// 所有屏幕的 frame（Cocoa 坐标：左下角为原点，第一个是主屏）
fn screens() -> Vec<CGRect> {
    unsafe {
        let list: Retained<AnyObject> = msg_send![class!(NSScreen), screens];
        let n: usize = msg_send![&list, count];
        (0..n)
            .map(|i| {
                let s: Retained<AnyObject> = msg_send![&list, objectAtIndex: i];
                msg_send![&s, frame]
            })
            .collect()
    }
}

fn new_window(frame: CGRect, level: isize) -> Retained<AnyObject> {
    unsafe {
        let w: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSWindow), alloc];
        // 无边框（styleMask 0），缓冲方式 NSBackingStoreBuffered（2）
        let w: Retained<AnyObject> = msg_send![w, initWithContentRect: frame, styleMask: 0usize, backing: 2usize, defer: false];
        let _: () = msg_send![&w, setReleasedWhenClosed: false];
        let _: () = msg_send![&w, setLevel: level];
        let _: () = msg_send![&w, setIgnoresMouseEvents: true];
        let _: () = msg_send![&w, setHasShadow: false];
        let _: () = msg_send![&w, setHidesOnDeactivate: false];
        let _: () = msg_send![&w, setCanHide: false];
        // 所有桌面空间都在、不随空间切换移动、全屏应用上面也盖得住、不进窗口切换
        // canJoinAllSpaces(1) | stationary(16) | ignoresCycle(64) | fullScreenAuxiliary(256)
        let _: () = msg_send![&w, setCollectionBehavior: 1usize | 16 | 64 | 256];
        let _: () = msg_send![&w, setFrame: frame, display: true];
        w
    }
}

/// 建一块屏幕的遮罩窗口（先全透明，等采集排除它之后再由 `show` 变黑），返回窗口和窗口号
fn privacy_window(f: CGRect, v: &Value) -> (Retained<AnyObject>, isize) {
    let level = unsafe { CGShieldingWindowLevel() } as isize;
    let w = new_window(f, level);
    unsafe {
        let _: () = msg_send![&w, setOpaque: true];
        let _: () = msg_send![&w, setBackgroundColor: &*color("black")];
        // 不让任何截屏 / 录屏拿到这个窗口（采集过滤器里也会按窗口号再排除一次）
        let _: () = msg_send![&w, setSharingType: 0usize];
        let _: () = msg_send![&w, setAlphaValue: 0.0f64];
        let _: () = msg_send![&w, orderFrontRegardless];
    }
    paint_background(&w, f, v);
    layout_labels(&w, f, v);
    scene_attach(&w, f, v);
    let n: isize = unsafe { msg_send![&w, windowNumber] };
    (w, n)
}

// ---------------- 动态场景（scene.rs 画帧，这里贴到遮罩窗口上） ----------------

struct SceneSlot {
    win: Retained<AnyObject>,
    layer: Retained<AnyObject>,
    scene: crate::scene::Scene,
    canvas: crate::scene::Canvas,
    due: std::time::Instant,
}

thread_local! {
    static SCENES: RefCell<Vec<SceneSlot>> = const { RefCell::new(Vec::new()) };
    static SCENE_RUN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(cs: *mut c_void);
    fn CGDataProviderCreateWithCFData(data: *const c_void) -> *mut c_void;
    fn CGDataProviderRelease(p: *mut c_void);
    fn CGImageCreate(w: usize, h: usize, bpc: usize, bpp: usize, bpr: usize, cs: *mut c_void, info: u32, provider: *mut c_void, decode: *const f64, interpolate: bool, intent: i32) -> *mut c_void;
    fn CGImageRelease(img: *mut c_void);
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDataCreate(alloc: *const c_void, bytes: *const u8, len: isize) -> *const c_void;
    fn CFRelease(p: *const c_void);
}

/// 遮罩窗口要显示动态场景：加一层图层，登记进刷新循环
fn scene_attach(w: &Retained<AnyObject>, f: CGRect, v: &Value) {
    let Some(kind) = v["mode"].as_str().and_then(|m| m.strip_prefix("scene:")) else { return };
    let layer = unsafe {
        let content: Retained<AnyObject> = msg_send![&**w, contentView];
        let _: () = msg_send![&content, setWantsLayer: true];
        let root: Retained<AnyObject> = msg_send![&content, layer];
        let l: Retained<AnyObject> = msg_send![class!(CALayer), layer];
        let _: () = msg_send![&l, setContentsGravity: &*nsstring("resize")];
        let _: () = msg_send![&l, setFrame: CGRect { origin: CGPoint::default(), size: f.size }];
        let _: () = msg_send![&root, addSublayer: &*l];
        l
    };
    let (cw, ch) = crate::scene::canvas_size(f.size.width, f.size.height);
    let slot = SceneSlot {
        win: w.clone(),
        layer,
        scene: crate::scene::Scene::new(kind, v["text"].as_str().unwrap_or_default()),
        canvas: crate::scene::Canvas::new(cw, ch),
        due: std::time::Instant::now(),
    };
    SCENES.with(|s| s.borrow_mut().push(slot));
    if !SCENE_RUN.with(|r| r.replace(true)) {
        on_main(scene_tick);
    }
}

/// 屏幕大小变了（窗口原地改大小）：图层和画布跟着变
fn scene_resize(w: &AnyObject, f: CGRect) {
    SCENES.with(|s| {
        for slot in s.borrow_mut().iter_mut().filter(|x| std::ptr::eq(&*x.win, w)) {
            no_anim(|| unsafe {
                let _: () = msg_send![&slot.layer, setFrame: CGRect { origin: CGPoint::default(), size: f.size }];
            });
            let (cw, ch) = crate::scene::canvas_size(f.size.width, f.size.height);
            slot.canvas = crate::scene::Canvas::new(cw, ch);
            slot.due = std::time::Instant::now();
        }
    });
}

/// 刷新循环：到点的场景画一帧贴上去，按最近的下一帧时间再约
fn scene_tick() {
    let now = std::time::Instant::now();
    let next = SCENES.with(|s| {
        let mut s = s.borrow_mut();
        // 已经关掉的窗口（隐私屏关了、屏幕布局变了被换下来的）不再画
        s.retain(|x| unsafe { msg_send![&x.win, isVisible] });
        let mut next: Option<f64> = None;
        for slot in s.iter_mut() {
            if slot.due <= now {
                let d = slot.scene.render(&mut slot.canvas);
                slot.due = now + std::time::Duration::from_secs_f64(d);
                set_image(&slot.layer, &slot.canvas);
            }
            let wait = slot.due.saturating_duration_since(now).as_secs_f64();
            next = Some(next.map_or(wait, |n: f64| n.min(wait)));
        }
        next
    });
    match next {
        Some(n) => on_main_after(n.max(0.01), scene_tick),
        None => SCENE_RUN.with(|r| r.set(false)),
    }
}

/// 把 BGRA 画布变成 CGImage 设给图层（关掉 0.25 秒的默认淡入淡出）
fn set_image(layer: &AnyObject, c: &crate::scene::Canvas) {
    unsafe {
        let data = CFDataCreate(std::ptr::null(), c.px.as_ptr(), c.px.len() as isize);
        if data.is_null() {
            return;
        }
        let provider = CGDataProviderCreateWithCFData(data);
        CFRelease(data);
        let cs = CGColorSpaceCreateDeviceRGB();
        // 小端 32 位、第一个字节不用：内存里是 B G R X
        const INFO: u32 = (2 << 12) | 6;
        let img = CGImageCreate(c.w, c.h, 8, 32, c.w * 4, cs, INFO, provider, std::ptr::null(), false, 0);
        CGColorSpaceRelease(cs);
        CGDataProviderRelease(provider);
        if img.is_null() {
            return;
        }
        no_anim(|| {
            let _: () = msg_send![layer, setContents: img as *mut AnyObject];
        });
        CGImageRelease(img);
    }
}

fn cgcolor(rgb: u32) -> *mut c_void {
    unsafe {
        let c: Retained<AnyObject> = msg_send![class!(NSColor), colorWithCalibratedRed: ((rgb >> 16) & 255) as f64 / 255.0, green: ((rgb >> 8) & 255) as f64 / 255.0, blue: (rgb & 255) as f64 / 255.0, alpha: 1.0f64];
        let cg: *mut c_void = msg_send![&c, CGColor];
        cg
    }
}

/// 主题：铺一层渐变；自定义图片：铺满（等比裁切）
fn paint_background(w: &AnyObject, f: CGRect, v: &Value) {
    let mode = v["mode"].as_str().unwrap_or_default();
    unsafe {
        let content: Retained<AnyObject> = msg_send![w, contentView];
        let _: () = msg_send![&content, setWantsLayer: true];
        let root: Retained<AnyObject> = msg_send![&content, layer];
        let bounds = CGRect { origin: CGPoint::default(), size: f.size };
        if let Some((top, bottom)) = crate::overlay::theme_colors(mode) {
            let g: Retained<AnyObject> = msg_send![class!(CAGradientLayer), layer];
            let arr: Retained<AnyObject> = msg_send![class!(NSMutableArray), array];
            // CAGradientLayer 从下往上：先底色后顶色（层坐标原点在左下）
            let _: () = msg_send![&arr, addObject: cgcolor(bottom) as *mut AnyObject];
            let _: () = msg_send![&arr, addObject: cgcolor(top) as *mut AnyObject];
            let _: () = msg_send![&g, setColors: &*arr];
            let _: () = msg_send![&g, setFrame: bounds];
            let _: () = msg_send![&root, addSublayer: &*g];
        } else if mode == "image" {
            let Some(path) = v["image"].as_str() else { return };
            let img: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSImage), alloc];
            let img: Option<Retained<AnyObject>> = msg_send![img, initWithContentsOfFile: &*nsstring(path)];
            let Some(img) = img else { return };
            let l: Retained<AnyObject> = msg_send![class!(CALayer), layer];
            let _: () = msg_send![&l, setContents: &*img];
            let _: () = msg_send![&l, setContentsGravity: &*nsstring("resizeAspectFill")];
            let _: () = msg_send![&l, setMasksToBounds: true];
            let _: () = msg_send![&l, setFrame: bounds];
            let _: () = msg_send![&root, addSublayer: &*l];
        }
    }
}

/// 老的“提示文字”模式：遮罩中间的文字（屏幕大小变了要重排）。现在界面上已经选不到它，只给老版本控制端兜底
fn layout_labels(w: &AnyObject, f: CGRect, v: &Value) {
    let mode = v["mode"].as_str().unwrap_or_default();
    if mode != "text" {
        return;
    }
    unsafe {
        let content: Retained<AnyObject> = msg_send![w, contentView];
        let subs: Retained<AnyObject> = msg_send![&content, subviews];
        let n: usize = msg_send![&subs, count];
        let old: Vec<Retained<AnyObject>> = (0..n).map(|i| msg_send![&subs, objectAtIndex: i]).collect();
        for o in old {
            let _: () = msg_send![&o, removeFromSuperview];
        }
        let lines = [
            (v["text"].as_str().unwrap_or_default(), 34.0f64, "white", f.size.height / 2.0 - 10.0, 90.0),
            (v["hint"].as_str().unwrap_or_default(), 13.0f64, "gray", f.size.height / 2.0 - 60.0, 30.0),
        ];
        for (s, size, col, y, h) in lines {
            let label: Retained<AnyObject> = msg_send![class!(NSTextField), labelWithString: &*nsstring(s)];
            let font: Retained<AnyObject> = msg_send![class!(NSFont), systemFontOfSize: size];
            let _: () = msg_send![&label, setFont: &*font];
            let _: () = msg_send![&label, setTextColor: &*color(col)];
            let _: () = msg_send![&label, setAlignment: 2isize]; // 居中
            let r = CGRect { origin: CGPoint { x: 40.0, y }, size: CGSize { width: f.size.width - 80.0, height: h } };
            let _: () = msg_send![&label, setFrame: r];
            let _: () = msg_send![&content, addSubview: &*label];
        }
    }
}

fn frame_key(f: &CGRect) -> (f64, f64, f64, f64) {
    (f.origin.x, f.origin.y, f.size.width, f.size.height)
}

fn privacy_on(v: &Value) -> Value {
    privacy_off();
    let mut wins = Vec::new();
    let mut nums = Vec::new();
    let fs = screens();
    for f in &fs {
        let (w, n) = privacy_window(*f, v);
        nums.push(n);
        wins.push(w);
    }
    if wins.is_empty() {
        return json!({ "ok": false, "error": "没有找到屏幕" });
    }
    UI.with(|u| {
        let mut u = u.borrow_mut();
        u.privacy = wins;
        u.privacy_cfg = Some(v.clone());
        u.frames = fs.iter().map(frame_key).collect();
    });
    watch_screens();
    // 隐私屏把“谁在远控”的浮窗也遮住（本机指针由主进程随后发 cursor 命令决定藏不藏）
    indicator_show(false);
    // 本机键鼠禁用：拦下本机硬件来的键盘鼠标，远程注入的照常放行
    let mut block_err = String::new();
    if v["block"] == true {
        if let Err(e) = block_start() {
            block_err = e;
        }
    }
    json!({ "ok": true, "supported": true, "wins": nums, "block": BLOCK_TAP.with(|t| !t.get().is_null()), "blockError": block_err })
}

static CURSOR_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 隐私屏期间把本机屏幕上的鼠标指针藏起来：不然本机的人看不到画面，却能看到指针被远端拖来拖去。
/// 后台进程默认藏不住指针（一动就出来），要先打开连接属性 SetsCursorInBackground。
/// 藏的计数跟着本进程：遮罩进程退出（包括崩溃）系统会自动把指针放出来
fn hide_cursor(hide: bool) {
    use std::sync::atomic::Ordering;
    if CURSOR_HIDDEN.swap(hide, Ordering::Relaxed) == hide {
        return;
    }
    unsafe {
        if hide {
            use core_foundation::base::TCFType;
            let key = core_foundation::string::CFString::from_static_string("SetsCursorInBackground");
            let cid = _CGSDefaultConnection();
            CGSSetConnectionProperty(cid, cid, key.as_concrete_TypeRef() as _, core_foundation::boolean::CFBoolean::true_value().as_concrete_TypeRef() as _);
            // 用 NSCursor 藏：本进程是“不进程序坞”的类型（activation policy 2），CGDisplayHideCursor 在这种进程里不生效
            // （实测：另一个进程查 CGCursorIsVisible 仍是 1），NSCursor hide 生效
            let _: () = msg_send![class!(NSCursor), hide];
        } else {
            let _: () = msg_send![class!(NSCursor), unhide];
        }
    }
}

/// 隐私屏开着没有
fn privacy_showing() -> bool {
    UI.with(|u| !u.borrow().privacy.is_empty())
}

/// 本机浮窗跟着隐私屏收起 / 放出
fn indicator_show(show: bool) {
    IND.with(|i| {
        if let Some(p) = i.borrow().panel.as_ref() {
            unsafe {
                if show {
                    let _: () = msg_send![&**p, orderFrontRegardless];
                } else {
                    let _: () = msg_send![&**p, orderOut: std::ptr::null::<AnyObject>()];
                }
            }
        }
    });
}

// ---------------- 禁用本机键鼠 ----------------
// 一个能拦截的事件监听：事件来自被控端进程（远程注入）就放行，其余（本机硬件）一律丢掉。
// 紧急解除键也在这里认：禁用期间另一个只监听的监听收不到按键了。

thread_local! {
    static BLOCK_TAP: std::cell::Cell<*mut c_void> = const { std::cell::Cell::new(std::ptr::null_mut()) };
    static BLOCK_SRC: std::cell::Cell<*mut c_void> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}
static BLOCK_PORT: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRunLoopRemoveSource(rl: *mut c_void, src: *mut c_void, mode: *const c_void);
    fn CFMachPortInvalidate(port: *mut c_void);
}

/// 紧急解除键：⌃⌥⇧X
fn is_hotkey(ev: *mut c_void) -> bool {
    unsafe {
        let key = CGEventGetIntegerValueField(ev, 9); // kCGKeyboardEventKeycode
        let flags = CGEventGetFlags(ev);
        key == 7 && flags & 0x40000 != 0 && flags & 0x80000 != 0 && flags & 0x20000 != 0
    }
}

/// 紧急解除：关隐私屏（连带停止禁用）、清笔迹、告诉父进程
fn emergency_off() {
    on_main(|| {
        privacy_off();
        UI.with(|cell| {
            let mut u = cell.borrow_mut();
            let ids: Vec<String> = u.strokes.keys().cloned().collect();
            for k in ids {
                remove_stroke(&mut u, &k);
            }
            close_canvas(&mut u);
        });
        crate::overlay::emit(json!({ "ev": "hotkey" }));
    });
}

extern "C" fn block_cb(_proxy: *mut c_void, typ: u32, ev: *mut c_void, _info: *mut c_void) -> *mut c_void {
    if typ == 0xFFFF_FFFE || typ == 0xFFFF_FFFF {
        // 系统因超时停掉了监听：马上重新打开，否则本机又能操作了
        let p = BLOCK_PORT.load(std::sync::atomic::Ordering::Relaxed);
        if !p.is_null() {
            unsafe { CGEventTapEnable(p, true) };
        }
        return ev;
    }
    unsafe {
        let pid = CGEventGetIntegerValueField(ev, 41); // kCGEventSourceUnixProcessID
        let parent = PARENT.load(std::sync::atomic::Ordering::Relaxed);
        if parent != 0 && pid == parent {
            return ev; // 远程注入的
        }
        if typ == 10 && is_hotkey(ev) {
            emergency_off();
            return ev;
        }
    }
    std::ptr::null_mut()
}

fn block_start() -> Result<(), String> {
    if BLOCK_TAP.with(|t| !t.get().is_null()) {
        return Ok(());
    }
    // 键盘（按下 / 抬起 / 修饰键）、鼠标（按键、移动、拖动、滚轮）
    let mask: u64 = [1u32, 2, 3, 4, 5, 6, 7, 10, 11, 12, 22, 25, 26, 27].iter().fold(0, |m, t| m | (1u64 << t));
    unsafe {
        // 先试硬件层（连指针移动也拦得住），不行再用会话层
        let mut tap = CGEventTapCreate(0, 0, 0, mask, block_cb, std::ptr::null_mut());
        if tap.is_null() {
            tap = CGEventTapCreate(1, 0, 0, mask, block_cb, std::ptr::null_mut());
        }
        if tap.is_null() {
            return Err("没能禁用本机键鼠：缺少“辅助功能”或“输入监控”授权".into());
        }
        let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
        CFRunLoopAddSource(CFRunLoopGetMain(), src, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
        BLOCK_PORT.store(tap, std::sync::atomic::Ordering::Relaxed);
        BLOCK_TAP.with(|t| t.set(tap));
        BLOCK_SRC.with(|s| s.set(src));
    }
    crate::overlay::emit(json!({ "ev": "log", "s": "已禁用本机键鼠" }));
    Ok(())
}

fn block_stop() {
    let (tap, src) = (BLOCK_TAP.with(|t| t.replace(std::ptr::null_mut())), BLOCK_SRC.with(|s| s.replace(std::ptr::null_mut())));
    BLOCK_PORT.store(std::ptr::null_mut(), std::sync::atomic::Ordering::Relaxed);
    if tap.is_null() {
        return;
    }
    unsafe {
        CGEventTapEnable(tap, false);
        if !src.is_null() {
            CFRunLoopRemoveSource(CFRunLoopGetMain(), src, kCFRunLoopCommonModes);
            CFRelease(src);
        }
        CFMachPortInvalidate(tap);
        CFRelease(tap);
    }
    crate::overlay::emit(json!({ "ev": "log", "s": "本机键鼠已恢复" }));
}

/// 隐私屏开着时每半秒看一眼屏幕布局。
/// - 块数没变（最常见：虚拟屏镜像、改分辨率）：原窗口直接挪到新位置、改新大小，窗口号不变，采集的排除名单仍然有效；
/// - 块数变了：按新布局另建一套（先透明），把新窗口号报给父进程，父进程让采集排除后再发 `show`，旧的一直挡到那时。
fn watch_screens() {
    let start = UI.with(|u| {
        let mut u = u.borrow_mut();
        let s = !u.watching;
        u.watching = true;
        s
    });
    if start {
        on_main_after(0.5, watch_tick);
    }
}

fn watch_tick() {
    let (on, cfg, old) = UI.with(|u| {
        let u = u.borrow();
        (!u.privacy.is_empty(), u.privacy_cfg.clone(), u.frames.clone())
    });
    let Some(cfg) = cfg.filter(|_| on) else {
        UI.with(|u| u.borrow_mut().watching = false);
        return;
    };
    let fs = screens();
    let now: Vec<_> = fs.iter().map(frame_key).collect();
    if now != old && !fs.is_empty() {
        if now.len() == old.len() {
            UI.with(|u| {
                let u = u.borrow();
                for (w, f) in u.privacy.iter().zip(&fs) {
                    unsafe {
                        let _: () = msg_send![&**w, setFrame: *f, display: true];
                        let _: () = msg_send![&**w, orderFrontRegardless];
                    }
                    layout_labels(w, *f, &cfg);
                    scene_resize(w, *f);
                }
            });
            crate::overlay::emit(json!({ "ev": "log", "s": format!("屏幕布局变了，遮罩已跟着调整：{now:?}") }));
        } else {
            let mut wins = Vec::new();
            let mut nums = Vec::new();
            for f in &fs {
                let (w, n) = privacy_window(*f, &cfg);
                nums.push(n);
                wins.push(w);
            }
            UI.with(|u| {
                let mut u = u.borrow_mut();
                let prev = std::mem::replace(&mut u.privacy, wins);
                u.privacy_old.extend(prev);
            });
            crate::overlay::emit(json!({ "ev": "privacy-rewin", "wins": nums }));
        }
        UI.with(|u| u.borrow_mut().frames = now);
    }
    on_main_after(0.5, watch_tick);
}

fn privacy_off() {
    block_stop();
    SCENES.with(|s| s.borrow_mut().clear());
    let wins = UI.with(|u| {
        let mut u = u.borrow_mut();
        u.privacy_cfg = None;
        let mut w = std::mem::take(&mut u.privacy);
        w.extend(std::mem::take(&mut u.privacy_old));
        w
    });
    let had = !wins.is_empty();
    hide_cursor(false);
    for w in wins {
        unsafe {
            let _: () = msg_send![&w, orderOut: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![&w, close];
        }
    }
    // 隐私屏关了：浮窗放出来
    if had {
        indicator_show(true);
    }
}

// ---------------- 画笔 ----------------

// ---------- 会议图层（meet.rs）----------
// 把屏幕共享进会议时，主讲人摆的摄像头小窗、图片真的显示在这台电脑的屏幕上：一个透明、鼠标穿透、置顶的窗口，
// 每个图层是它里面的一个 CALayer。采集到的屏幕自然带着它们，坐在电脑前的人看到的就是会议里看到的。
// 摄像头用系统的预览图层直接显示，帧不经过我们的代码。
#[link(name = "AVFoundation", kind = "framework")]
extern "C" {
    static AVMediaTypeVideo: *const AnyObject;
    static AVLayerVideoGravityResizeAspectFill: *const AnyObject;
}

#[derive(Default)]
struct MeetUi {
    win: Option<Retained<AnyObject>>,
    /// 窗口盖住的屏幕大小（点）
    size: (f64, f64),
    /// 当前的摆法：{id, kind, x, y, w, round, img}，位置和宽度是相对屏幕的比例
    spec: Vec<Value>,
    layers: HashMap<String, Retained<AnyObject>>,
    /// 图片编号 -> (NSImage, 宽高比)
    imgs: HashMap<String, (Retained<AnyObject>, f64)>,
    /// (采集会话, 预览图层)
    cam: Option<(Retained<AnyObject>, Retained<AnyObject>)>,
    /// 摄像头的状态：ok / unsupported（程序包没声明用摄像头）/ denied（系统里没授权）/ none（没有摄像头）/ busy（打不开）
    cam_state: &'static str,
}

thread_local! {
    static MEET: RefCell<MeetUi> = RefCell::new(MeetUi::default());
}

/// 程序包里声明了要用摄像头才能碰摄像头：没声明就去访问，系统会直接把进程杀掉
fn cam_declared() -> bool {
    unsafe {
        let b: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
        if b.is_null() {
            return false;
        }
        let v: *mut AnyObject = msg_send![b, objectForInfoDictionaryKey: &*nsstring("NSCameraUsageDescription")];
        !v.is_null()
    }
}

fn cam_open(m: &mut MeetUi) {
    // 已经开着，或者已经试过打不开（拖动小窗时摆法会连着发很多次，不要每次都重试）
    if m.cam.is_some() || !m.cam_state.is_empty() {
        return;
    }
    if !cam_declared() {
        m.cam_state = "unsupported";
        return;
    }
    unsafe {
        // 0 还没问过（第一次打开时系统自己会弹窗问）、1 受限、2 拒绝、3 允许
        let status: isize = msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: AVMediaTypeVideo];
        if status == 1 || status == 2 {
            m.cam_state = "denied";
            return;
        }
        let dev: *mut AnyObject = msg_send![class!(AVCaptureDevice), defaultDeviceWithMediaType: AVMediaTypeVideo];
        if dev.is_null() {
            m.cam_state = "none";
            return;
        }
        let mut err: *mut AnyObject = std::ptr::null_mut();
        let input: *mut AnyObject = msg_send![class!(AVCaptureDeviceInput), deviceInputWithDevice: dev, error: &mut err as *mut *mut AnyObject];
        if input.is_null() {
            m.cam_state = "busy";
            return;
        }
        let session: Retained<AnyObject> = msg_send![class!(AVCaptureSession), new];
        let can: Bool = msg_send![&session, canAddInput: input];
        if !can.as_bool() {
            m.cam_state = "busy";
            return;
        }
        let _: () = msg_send![&session, addInput: input];
        let preview: Retained<AnyObject> = msg_send![class!(AVCaptureVideoPreviewLayer), layerWithSession: &*session];
        let _: () = msg_send![&preview, setVideoGravity: AVLayerVideoGravityResizeAspectFill];
        let _: () = msg_send![&preview, setMasksToBounds: true];
        // 启动要卡一会儿，不占主线程
        let p = Retained::into_raw(session.clone()) as usize;
        std::thread::spawn(move || {
            if let Some(s) = Retained::from_raw(p as *mut AnyObject) {
                let _: () = msg_send![&s, startRunning];
            }
        });
        m.cam = Some((session, preview));
        m.cam_state = "ok";
    }
}

fn cam_close(m: &mut MeetUi) {
    if let Some((session, preview)) = m.cam.take() {
        unsafe {
            let _: () = msg_send![&preview, removeFromSuperlayer];
            let p = Retained::into_raw(session) as usize;
            std::thread::spawn(move || {
                if let Some(s) = Retained::from_raw(p as *mut AnyObject) {
                    let _: () = msg_send![&s, stopRunning];
                }
            });
        }
    }
}

fn meet_close(m: &mut MeetUi) {
    for (_, l) in m.layers.drain() {
        unsafe {
            let _: () = msg_send![&l, removeFromSuperlayer];
        }
    }
    cam_close(m);
    m.cam_state = "";
    m.imgs.clear();
    m.spec.clear();
    if let Some(w) = m.win.take() {
        unsafe {
            let _: () = msg_send![&w, orderOut: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![&w, close];
        }
    }
}

/// 按 m.spec 把图层摆好（新建、挪位置、改大小、去掉不要的）
fn meet_apply(m: &mut MeetUi) {
    if m.spec.is_empty() {
        meet_close(m);
        return;
    }
    if m.win.is_none() {
        let Some(f) = screens().first().copied() else { return };
        // 比普通窗口、菜单栏、程序坞都高，比画笔（1000）和隐私屏低
        let w = new_window(f, 999);
        unsafe {
            let _: () = msg_send![&w, setOpaque: false];
            let _: () = msg_send![&w, setBackgroundColor: &*color("clear")];
            let content: Retained<AnyObject> = msg_send![&w, contentView];
            let _: () = msg_send![&content, setWantsLayer: true];
            let _: () = msg_send![&w, orderFrontRegardless];
        }
        m.size = (f.size.width, f.size.height);
        m.win = Some(w);
    }
    let root: Retained<AnyObject> = unsafe {
        let content: Retained<AnyObject> = msg_send![m.win.as_ref().unwrap(), contentView];
        msg_send![&content, layer]
    };
    if m.spec.iter().any(|l| l["kind"] == "cam") {
        cam_open(m);
    } else {
        cam_close(m);
        m.cam_state = "";
    }
    let keep: Vec<String> = m.spec.iter().filter_map(|l| l["id"].as_str().map(String::from)).collect();
    let gone: Vec<String> = m.layers.keys().filter(|k| !keep.contains(k)).cloned().collect();
    for k in gone {
        if let Some(l) = m.layers.remove(&k) {
            unsafe {
                let _: () = msg_send![&l, removeFromSuperlayer];
            }
        }
    }
    let (sw, sh) = m.size;
    let spec = m.spec.clone();
    no_anim(|| {
        for (i, l) in spec.iter().enumerate() {
            let Some(id) = l["id"].as_str() else { continue };
            let frac = |k: &str, lo: f64, hi: f64| l[k].as_f64().unwrap_or(0.0).clamp(lo, hi);
            let (x, y, lw) = (frac("x", 0.0, 1.0) * sw, frac("y", 0.0, 1.0) * sh, frac("w", 0.02, 1.0) * sw);
            let round = l["round"] == true;
            let (layer, lh, radius) = if l["kind"] == "cam" {
                let Some((_, preview)) = m.cam.as_ref() else {
                    continue;
                };
                (preview.clone(), if round { lw } else { lw * 9.0 / 16.0 }, if round { lw / 2.0 } else { (lw * 0.035).max(4.0) })
            } else {
                let Some((img, ar)) = m.imgs.get(l["img"].as_str().unwrap_or_default()) else {
                    // 图片还没传到：先不显示，到了再摆
                    if let Some(old) = m.layers.remove(id) {
                        unsafe {
                            let _: () = msg_send![&old, removeFromSuperlayer];
                        }
                    }
                    continue;
                };
                let layer = m.layers.get(id).cloned().unwrap_or_else(|| unsafe { msg_send![class!(CALayer), layer] });
                unsafe {
                    let _: () = msg_send![&layer, setContents: &**img];
                }
                (layer, lw / ar.max(0.01), 0.0)
            };
            unsafe {
                // Cocoa 的图层坐标原点在左下角
                let _: () = msg_send![&layer, setFrame: rect(x, sh - y - lh, lw, lh)];
                let _: () = msg_send![&layer, setCornerRadius: radius];
                let _: () = msg_send![&layer, setZPosition: i as f64];
                let sup: *mut AnyObject = msg_send![&layer, superlayer];
                if sup.is_null() {
                    let _: () = msg_send![&root, addSublayer: &*layer];
                }
            }
            m.layers.insert(id.to_string(), layer);
        }
    });
}

fn meet_layers(v: &Value) -> Value {
    MEET.with(|c| {
        let m = &mut *c.borrow_mut();
        m.spec = v["layers"].as_array().cloned().unwrap_or_default();
        meet_apply(m);
        json!({ "ok": true, "cam": m.cam_state })
    })
}

/// 收一张图片（PNG / JPEG 的原始字节，base64）
fn meet_img(v: &Value) {
    use base64::Engine;
    let id = v["id"].as_str().unwrap_or_default().to_string();
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(v["data"].as_str().unwrap_or_default()) else { return };
    if id.is_empty() || bytes.is_empty() {
        return;
    }
    MEET.with(|c| {
        let m = &mut *c.borrow_mut();
        unsafe {
            let data: Retained<AnyObject> = msg_send![class!(NSData), dataWithBytes: bytes.as_ptr() as *const c_void, length: bytes.len()];
            let img: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSImage), alloc];
            let img: Option<Retained<AnyObject>> = msg_send![img, initWithData: &*data];
            let Some(img) = img else { return };
            let size: CGSize = msg_send![&img, size];
            if size.width < 1.0 || size.height < 1.0 {
                return;
            }
            // 用不上的旧图片丢掉
            let used: Vec<String> = m.spec.iter().filter_map(|l| l["img"].as_str().map(String::from)).collect();
            if m.imgs.len() >= 8 {
                m.imgs.retain(|k, _| used.contains(k));
            }
            m.imgs.insert(id, (img, size.width / size.height));
        }
        if !m.spec.is_empty() {
            meet_apply(m);
        }
    });
}

fn ensure_canvas(u: &mut Ui) {
    if u.draw_win.is_some() {
        return;
    }
    let Some(f) = screens().first().copied() else { return };
    // 层级比隐私屏低（两者都开时本机仍是黑屏），比普通窗口、菜单栏、程序坞都高
    let w = new_window(f, 1000);
    unsafe {
        let _: () = msg_send![&w, setOpaque: false];
        let _: () = msg_send![&w, setBackgroundColor: &*color("clear")];
        let content: Retained<AnyObject> = msg_send![&w, contentView];
        let _: () = msg_send![&content, setWantsLayer: true];
        let root: Retained<AnyObject> = msg_send![&content, layer];
        let canvas: Retained<AnyObject> = msg_send![class!(CALayer), layer];
        let bounds = CGRect { origin: CGPoint::default(), size: f.size };
        let _: () = msg_send![&canvas, setFrame: bounds];
        let _: () = msg_send![&canvas, setGeometryFlipped: true];
        let _: () = msg_send![&root, addSublayer: &*canvas];
        let _: () = msg_send![&w, orderFrontRegardless];
        u.canvas = Some(canvas);
    }
    u.canvas_size = (f.size.width, f.size.height);
    u.draw_win = Some(w);
}

fn close_canvas(u: &mut Ui) {
    u.canvas = None;
    if let Some(w) = u.draw_win.take() {
        unsafe {
            let _: () = msg_send![&w, orderOut: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![&w, close];
        }
    }
}

/// 不要隐式动画（改路径时默认会有 0.25 秒的过渡）
fn no_anim<R>(f: impl FnOnce() -> R) -> R {
    unsafe {
        let _: () = msg_send![class!(CATransaction), begin];
        let _: () = msg_send![class!(CATransaction), setDisableActions: true];
        let r = f();
        let _: () = msg_send![class!(CATransaction), commit];
        r
    }
}

fn set_path(s: &Stroke, size: (f64, f64)) {
    unsafe {
        let path = CGPathCreateMutable();
        for (i, (x, y)) in s.pts.iter().enumerate() {
            let (px, py) = (x * size.0, y * size.1);
            if i == 0 {
                CGPathMoveToPoint(path, std::ptr::null(), px, py);
            }
            // 只有一个点时也画出一个圆点
            CGPathAddLineToPoint(path, std::ptr::null(), px + if s.pts.len() == 1 { 0.01 } else { 0.0 }, py);
        }
        let _: () = msg_send![&s.layer, setPath: path as *const OpaquePath];
        CGPathRelease(path);
    }
}

fn remove_stroke(u: &mut Ui, id: &str) {
    if let Some(s) = u.strokes.remove(id) {
        unsafe {
            let _: () = msg_send![&s.layer, removeFromSuperlayer];
        }
    }
    u.order.retain(|x| x != id);
}

fn draw(v: &Value) {
    let op = v["op"].as_str().unwrap_or_default().to_string();
    let id = v["id"].as_str().unwrap_or_default().to_string();
    UI.with(|cell| {
        let mut u = cell.borrow_mut();
        let u = &mut *u;
        match op.as_str() {
            "begin" => {
                ensure_canvas(u);
                let Some(canvas) = u.canvas.clone() else { return };
                remove_stroke(u, &id);
                let (r, g, b) = crate::overlay::parse_color(v["c"].as_str().unwrap_or_default());
                let width = (v["w"].as_f64().unwrap_or(0.004).clamp(0.0005, 0.05) * u.canvas_size.1).max(1.0);
                let layer: Retained<AnyObject> = no_anim(|| unsafe {
                    let l: Retained<AnyObject> = msg_send![class!(CAShapeLayer), layer];
                    let bounds = CGRect { origin: CGPoint::default(), size: CGSize { width: u.canvas_size.0, height: u.canvas_size.1 } };
                    let _: () = msg_send![&l, setFrame: bounds];
                    let col = CGColorCreateGenericRGB(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, 1.0);
                    let _: () = msg_send![&l, setStrokeColor: col as *const OpaqueColor];
                    CGColorRelease(col);
                    let _: () = msg_send![&l, setFillColor: std::ptr::null::<OpaqueColor>()];
                    let _: () = msg_send![&l, setLineWidth: width];
                    let _: () = msg_send![&l, setLineCap: &*nsstring("round")];
                    let _: () = msg_send![&l, setLineJoin: &*nsstring("round")];
                    let _: () = msg_send![&canvas, addSublayer: &*l];
                    l
                });
                let s = Stroke { layer, pts: crate::overlay::points(v), owner: v["owner"].as_str().unwrap_or_default().into(), fade: v["fade"].as_f64().unwrap_or(0.0) };
                no_anim(|| set_path(&s, u.canvas_size));
                u.strokes.insert(id.clone(), s);
                u.order.push(id);
            }
            "move" => {
                let size = u.canvas_size;
                if let Some(s) = u.strokes.get_mut(&id) {
                    s.pts.extend(crate::overlay::points(v));
                    if s.pts.len() > 20_000 {
                        return;
                    }
                    no_anim(|| set_path(s, size));
                }
            }
            "end" => {
                let fade = u.strokes.get(&id).map(|s| s.fade).unwrap_or(0.0);
                if fade > 0.0 {
                    let id2 = id.clone();
                    on_main_after(fade.min(600.0), move || fade_out(id2));
                }
            }
            "del" => remove_stroke(u, &id),
            "clear" => {
                let owner = v["owner"].as_str().unwrap_or_default();
                let ids: Vec<String> = u.strokes.iter().filter(|(_, s)| owner.is_empty() || s.owner == owner).map(|(k, _)| k.clone()).collect();
                for k in ids {
                    remove_stroke(u, &k);
                }
            }
            _ => {}
        }
        if u.strokes.is_empty() && op != "begin" {
            close_canvas(u);
        }
    });
}

/// 笔迹几秒后淡出（0.6 秒的透明度动画），然后删掉
fn fade_out(id: String) {
    UI.with(|cell| {
        let u = cell.borrow();
        if let Some(s) = u.strokes.get(&id) {
            unsafe {
                let _: () = msg_send![class!(CATransaction), begin];
                let _: () = msg_send![class!(CATransaction), setAnimationDuration: 0.6f64];
                let _: () = msg_send![&s.layer, setOpacity: 0.0f32];
                let _: () = msg_send![class!(CATransaction), commit];
            }
        }
    });
    on_main_after(0.7, move || {
        UI.with(|cell| {
            let mut u = cell.borrow_mut();
            remove_stroke(&mut u, &id);
            if u.strokes.is_empty() {
                close_canvas(&mut u);
            }
        })
    });
}

// ---------------- 紧急解除键 ----------------

static mut TAP: *mut c_void = std::ptr::null_mut();

extern "C" fn tap_cb(_proxy: *mut c_void, typ: u32, ev: *mut c_void, _info: *mut c_void) -> *mut c_void {
    // 监听被系统停掉了（超时 / 用户输入）：重新打开
    if typ == 0xFFFF_FFFE || typ == 0xFFFF_FFFF {
        unsafe {
            if !TAP.is_null() {
                CGEventTapEnable(TAP, true);
            }
        }
        return ev;
    }
    unsafe {
        // 被控端自己注入的按键（控制端远程按的）不算
        let pid = CGEventGetIntegerValueField(ev, 41); // kCGEventSourceUnixProcessID
        let parent = PARENT.load(std::sync::atomic::Ordering::Relaxed);
        if parent != 0 && pid == parent {
            return ev;
        }
        let key = CGEventGetIntegerValueField(ev, 9); // kCGKeyboardEventKeycode
        let flags = CGEventGetFlags(ev);
        const CTRL: u64 = 0x40000;
        const ALT: u64 = 0x80000;
        const SHIFT: u64 = 0x20000;
        if key == 7 && flags & CTRL != 0 && flags & ALT != 0 && flags & SHIFT != 0 {
            emergency_off();
        }
    }
    ev
}

fn install_hotkey() {
    unsafe {
        // 会话级、只监听（不拦截）的按键事件
        let tap = CGEventTapCreate(1, 0, 1, 1 << 10, tap_cb, std::ptr::null_mut());
        if tap.is_null() {
            crate::overlay::emit(json!({ "ev": "log", "s": "没能监听键盘（缺少“输入监控”或“辅助功能”授权），本机紧急解除键不可用" }));
            return;
        }
        TAP = tap;
        let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
        CFRunLoopAddSource(CFRunLoopGetMain(), src, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
    }
}

// ---------------- 本机浮窗：谁在观看 / 控制这台电脑 ----------------
// 屏幕右下角一张带程序图标的卡片：标题、每个连接一行（谁 / 在做什么 / 几点开始 / 断开），多个连接时还有“全部断开”。
// 右上角的按钮把它折成一颗小胶囊（图标 + “远程连接中”），点一下再展开；有新的连接进来会自动展开。
// 卡片可以拖着挪位置，展开 / 折叠时以右下角为准对齐。
// 有人“请求连接”（不知道密码，等本机的人同意，见 ask.rs）时也是这张卡片里的一行：谁、核对码，右边“拒绝”“接受”两个按钮。

/// 浮窗的状态：面板、每一行的会话号（按钮 tag 是下标；-1 全部断开，-2 折叠 / 展开）、原始条目、折起来没有
#[derive(Default)]
struct Ind {
    panel: Option<Retained<AnyObject>>,
    sids: Vec<String>,
    items: Vec<Value>,
    collapsed: bool,
    /// 副标题、折起来时的文字：空 = 按连接数写（被控端可以另给）
    head: String,
    mini: String,
}

thread_local! {
    static IND: RefCell<Ind> = RefCell::new(Ind::default());
}

const TAG_ALL: isize = -1;
const TAG_TOGGLE: isize = -2;
/// “请求连接”那一行的两个按钮：接受是 TAG_ACCEPT + 行下标，拒绝是 TAG_DENY + 行下标
const TAG_ACCEPT: isize = 1000;
const TAG_DENY: isize = 2000;

/// 按钮点击的接收者：运行时建一个只有 `click:` 方法的类
fn click_target() -> Retained<AnyObject> {
    use objc2::runtime::{ClassBuilder, Sel};
    use objc2::sel;
    static CLS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    extern "C-unwind" fn click(_this: &AnyObject, _cmd: Sel, sender: *mut AnyObject) {
        if sender.is_null() {
            return;
        }
        let tag: isize = unsafe { msg_send![sender, tag] };
        if tag == TAG_TOGGLE {
            // 在按钮自己的点击里重排面板不稳妥：放到这次事件处理完以后
            on_main(|| {
                IND.with(|i| {
                    let mut i = i.borrow_mut();
                    i.collapsed = !i.collapsed;
                });
                layout_indicator();
            });
            return;
        }
        if tag >= TAG_ACCEPT {
            // “请求连接”的回答：行的编号是 ask:<请求号>
            let ok = tag < TAG_DENY;
            let row = IND.with(|i| i.borrow().sids.get((tag - if ok { TAG_ACCEPT } else { TAG_DENY }) as usize).cloned().unwrap_or_default());
            if let Some(sid) = row.strip_prefix("ask:") {
                crate::overlay::emit(json!({ "ev": "ask", "sid": sid, "ok": ok }));
            }
            return;
        }
        let sid = if tag < 0 { String::new() } else { IND.with(|i| i.borrow().sids.get(tag as usize).cloned().unwrap_or_default()) };
        if tag >= 0 && (sid.is_empty() || sid.starts_with("ask:")) {
            return;
        }
        crate::overlay::emit(json!({ "ev": "kick", "sid": sid }));
    }
    let cls = *CLS.get_or_init(|| {
        let mut b = ClassBuilder::new(c"SDIndicatorTarget", class!(NSObject)).expect("建类失败");
        unsafe { b.add_method(sel!(click:), click as extern "C-unwind" fn(_, _, _)) };
        b.register() as *const AnyClass as usize
    });
    let cls: &AnyClass = unsafe { &*(cls as *const AnyClass) };
    unsafe { msg_send![cls, new] }
}

/// 0xRRGGBB → NSColor
fn ns_rgb(c: u32, a: f64) -> Retained<AnyObject> {
    let f = |sh: u32| ((c >> sh) & 255) as f64 / 255.0;
    unsafe { msg_send![class!(NSColor), colorWithSRGBRed: f(16), green: f(8), blue: f(0), alpha: a] }
}

/// 0xRRGGBB → CGColor（调用方负责 CGColorRelease）
fn cg_rgb(c: u32, a: f64) -> *mut OpaqueColor {
    let f = |sh: u32| ((c >> sh) & 255) as f64 / 255.0;
    unsafe { CGColorCreateGenericRGB(f(16), f(8), f(0), a) }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect { origin: CGPoint { x, y }, size: CGSize { width: w, height: h } }
}

/// 一行文字；weight 是 NSFont 的字重（0 常规，0.3 半粗，0.4 粗）
fn label(text: &str, size: f64, weight: f64, col: &AnyObject, frame: CGRect) -> Retained<AnyObject> {
    unsafe {
        let l: Retained<AnyObject> = msg_send![class!(NSTextField), labelWithString: &*nsstring(text)];
        let font: Retained<AnyObject> = msg_send![class!(NSFont), systemFontOfSize: size, weight: weight];
        let _: () = msg_send![&l, setFont: &*font];
        let _: () = msg_send![&l, setTextColor: col];
        let _: () = msg_send![&l, setLineBreakMode: 4isize]; // 末尾省略号
        let _: () = msg_send![&l, setFrame: frame];
        l
    }
}

fn button(title: &str, tag: isize, target: &AnyObject, frame: CGRect) -> Retained<AnyObject> {
    use objc2::sel;
    unsafe {
        let b: Retained<AnyObject> = msg_send![class!(NSButton), buttonWithTitle: &*nsstring(title), target: target, action: sel!(click:)];
        let _: () = msg_send![&b, setTag: tag];
        let _: () = msg_send![&b, setBezelStyle: 1isize]; // 圆角按钮
        let _: () = msg_send![&b, setControlSize: 1isize]; // 小号
        let _: () = msg_send![&b, setFrame: frame];
        b
    }
}

/// 只有一个系统图标的无边框按钮（系统太老没有这个图标时用文字代替）
fn icon_button(symbol: &str, fallback: &str, tag: isize, target: &AnyObject, frame: CGRect, tint: &AnyObject) -> Retained<AnyObject> {
    unsafe {
        let b = button(fallback, tag, target, frame);
        let _: () = msg_send![&b, setBordered: false];
        let img: Option<Retained<AnyObject>> = msg_send![class!(NSImage), imageWithSystemSymbolName: &*nsstring(symbol), accessibilityDescription: &*nsstring(fallback)];
        if let Some(img) = img {
            let _: () = msg_send![&b, setImage: &*img];
            let _: () = msg_send![&b, setImagePosition: 1isize]; // 只显示图片
            let _: () = msg_send![&b, setContentTintColor: tint];
        }
        b
    }
}

/// 程序图标：红色圆角方块上一个四叶风车（照 web/icon.svg 画），右下角一颗绿点表示“连接中”
fn logo_layer(x: f64, y: f64, size: f64, ring: u32) -> Retained<AnyObject> {
    unsafe {
        let l: Retained<AnyObject> = msg_send![class!(CALayer), layer];
        let _: () = msg_send![&l, setName: &*nsstring("sd")];
        let _: () = msg_send![&l, setFrame: rect(x, y, size, size)];
        let red = cg_rgb(0xA32931, 1.0);
        let _: () = msg_send![&l, setBackgroundColor: red];
        CGColorRelease(red);
        let _: () = msg_send![&l, setCornerRadius: size * 22.0 / 96.0];
        // 图标原稿是 96×96、y 朝下，这里 y 朝上：纵向翻过来
        let k = size / 96.0;
        let map = |px: f64, py: f64| ((48.0 + (px - 48.0) * 0.96) * k, (48.0 - (py - 48.0) * 0.96) * k);
        let blades: [([(f64, f64); 3], u32); 4] = [
            ([(48.0, 48.0), (48.0, 14.0), (22.0, 40.0)], 0xFFFFFF),
            ([(48.0, 48.0), (82.0, 48.0), (56.0, 22.0)], 0xF2CFD2),
            ([(48.0, 48.0), (48.0, 82.0), (74.0, 56.0)], 0xFFFFFF),
            ([(48.0, 48.0), (14.0, 48.0), (40.0, 74.0)], 0xE8C98E),
        ];
        for (pts, col) in blades {
            let s: Retained<AnyObject> = msg_send![class!(CAShapeLayer), layer];
            let _: () = msg_send![&s, setFrame: rect(0.0, 0.0, size, size)];
            let path = CGPathCreateMutable();
            for (i, (px, py)) in pts.iter().enumerate() {
                let (x, y) = map(*px, *py);
                if i == 0 {
                    CGPathMoveToPoint(path, std::ptr::null(), x, y);
                } else {
                    CGPathAddLineToPoint(path, std::ptr::null(), x, y);
                }
            }
            CGPathCloseSubpath(path);
            let _: () = msg_send![&s, setPath: path as *const OpaquePath];
            CGPathRelease(path);
            let c = cg_rgb(col, 1.0);
            let _: () = msg_send![&s, setFillColor: c as *const OpaqueColor];
            CGColorRelease(c);
            let _: () = msg_send![&l, addSublayer: &*s];
        }
        // 绿点：带一圈和卡片底色一样的描边，像是嵌在图标角上
        let d = 9.0;
        let dot: Retained<AnyObject> = msg_send![class!(CALayer), layer];
        let _: () = msg_send![&dot, setFrame: rect(size - d + 2.5, -2.5, d + 1.0, d + 1.0)];
        let g = cg_rgb(0x2FB344, 1.0);
        let _: () = msg_send![&dot, setBackgroundColor: g];
        CGColorRelease(g);
        let _: () = msg_send![&dot, setCornerRadius: (d + 1.0) / 2.0];
        let rc = cg_rgb(ring, 1.0);
        let _: () = msg_send![&dot, setBorderColor: rc];
        CGColorRelease(rc);
        let _: () = msg_send![&dot, setBorderWidth: 2.0f64];
        let _: () = msg_send![&l, addSublayer: &*dot];
        l
    }
}

/// 一条细分隔线
fn hline(x: f64, y: f64, w: f64, col: u32) -> Retained<AnyObject> {
    unsafe {
        let l: Retained<AnyObject> = msg_send![class!(CALayer), layer];
        let _: () = msg_send![&l, setName: &*nsstring("sd")];
        let _: () = msg_send![&l, setFrame: rect(x, y, w, 1.0)];
        let c = cg_rgb(col, 1.0);
        let _: () = msg_send![&l, setBackgroundColor: c];
        CGColorRelease(c);
        l
    }
}

fn hhmm(ms: u64) -> String {
    // 只显示开始的时刻（本地时间），不必每秒刷新
    #[repr(C)]
    #[derive(Default)]
    struct Tm {
        sec: i32,
        min: i32,
        hour: i32,
        _rest: [i32; 8],
        _gmtoff: i64,
        _zone: *const i8,
    }
    #[allow(clashing_extern_declarations)]
    extern "C" {
        fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
    }
    let t = (ms / 1000) as i64;
    let mut tm = Tm { _zone: std::ptr::null(), ..Default::default() };
    unsafe { localtime_r(&t, &mut tm) };
    format!("{:02}:{:02}", tm.hour, tm.min)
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

const IND_W: f64 = 336.0;
const IND_HEAD: f64 = 58.0;
const IND_ROW: f64 = 54.0;
const IND_MINI_W: f64 = 188.0;
const IND_MINI_H: f64 = 44.0;

fn indicator(v: &Value) {
    let items = v["items"].as_array().cloned().unwrap_or_default();
    let old = IND.with(|i| {
        let mut i = i.borrow_mut();
        // 有新的连接进来：自动展开，让坐在电脑前的人看清是谁
        if items.iter().any(|it| !i.sids.iter().any(|s| it["sid"].as_str() == Some(s.as_str()))) {
            i.collapsed = false;
        }
        i.sids = items.iter().map(|it| it["sid"].as_str().unwrap_or_default().to_string()).collect();
        i.items = items.clone();
        i.head = v["head"].as_str().unwrap_or("").to_string();
        i.mini = v["mini"].as_str().unwrap_or("").to_string();
        if items.is_empty() { i.panel.take() } else { None }
    });
    if let Some(w) = old {
        unsafe {
            let _: () = msg_send![&w, orderOut: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![&w, close];
        }
    }
    if items.is_empty() {
        return;
    }
    layout_indicator();
}

/// 按现在的条目和折叠状态（重新）排一遍浮窗；面板已经在就原地换内容、以右下角为准平滑改大小
fn layout_indicator() {
    let (items, collapsed, panel) = IND.with(|i| {
        let i = i.borrow();
        (i.items.clone(), i.collapsed, i.panel.clone())
    });
    if items.is_empty() {
        return;
    }
    let (head_text, mini_text) = IND.with(|i| {
        let i = i.borrow();
        (i.head.clone(), i.mini.clone())
    });
    let n = items.len();
    // 真正的连接有几个（“请求连接”那一行不算）：两个以上才有“全部断开”
    let conns = items.iter().filter(|it| it["ask"] != true).count();
    let dark = crate::overlay::ui_dark();
    let (w, h) = if collapsed { (IND_MINI_W, IND_MINI_H) } else { (IND_W, IND_HEAD + IND_ROW * n as f64 + if conns > 1 { 48.0 } else { 8.0 }) };
    let (c_bg, c_border, c_title, c_text, c_muted, c_line) =
        if dark { (0x1A1D23u32, 0x343A45u32, 0xFFFFFFu32, 0xE6E9EEu32, 0x8B94A3u32, 0x2A2F38u32) } else { (0xFFFFFF, 0xDCD8D4, 0x1A1C20, 0x24262B, 0x6B7280, 0xECE9E6) };
    unsafe {
        // 右下角钉在哪：面板已经在（可能被拖过）就用它现在的右下角，否则贴主屏可用区域的右下角
        let vis: CGRect = {
            let main: Option<Retained<AnyObject>> = msg_send![class!(NSScreen), mainScreen];
            match main {
                Some(s) => msg_send![&s, visibleFrame],
                None => match screens().first().copied() {
                    Some(r) => r,
                    None => return,
                },
            }
        };
        let (mut right, mut bottom) = (vis.origin.x + vis.size.width - 16.0, vis.origin.y + 16.0);
        if let Some(p) = panel.as_ref() {
            let f: CGRect = msg_send![&**p, frame];
            right = f.origin.x + f.size.width;
            bottom = f.origin.y;
            // 不让它跑出那块屏幕的可用区域
            let scr: Option<Retained<AnyObject>> = msg_send![&**p, screen];
            if let Some(s) = scr {
                let v: CGRect = msg_send![&s, visibleFrame];
                right = right.clamp(v.origin.x + w, v.origin.x + v.size.width);
                bottom = bottom.clamp(v.origin.y, v.origin.y + v.size.height - h);
            }
        }
        let frame = rect(right - w, bottom, w, h);
        let p = match panel {
            Some(p) => {
                let content: Retained<AnyObject> = msg_send![&p, contentView];
                let subs: Retained<AnyObject> = msg_send![&content, subviews];
                let cnt: usize = msg_send![&subs, count];
                for k in 0..cnt {
                    let v: Retained<AnyObject> = msg_send![&subs, objectAtIndex: k];
                    let _: () = msg_send![&v, removeFromSuperview];
                }
                let layer: Retained<AnyObject> = msg_send![&content, layer];
                // 只摘掉自己加的图层（图标、分隔线，名字是 sd），别动 AppKit 自己的
                let subl: Option<Retained<AnyObject>> = msg_send![&layer, sublayers];
                if let Some(subl) = subl {
                    let cnt: usize = msg_send![&subl, count];
                    let tag = nsstring("sd");
                    // 先把图层都取出来再摘：sublayers 给的是“活”的数组，边摘边按下标取会越界，
                    // 系统直接 abort 整个浮窗进程（点折叠、连接数变化时卡片整张消失）
                    let all: Vec<Retained<AnyObject>> = (0..cnt).map(|k| msg_send![&subl, objectAtIndex: k]).collect();
                    for l in all {
                        let name: Option<Retained<AnyObject>> = msg_send![&l, name];
                        let mine: bool = name.is_some_and(|nm| msg_send![&nm, isEqualToString: &*tag]);
                        if mine {
                            let _: () = msg_send![&l, removeFromSuperlayer];
                        }
                    }
                }
                let _: () = msg_send![&p, setFrame: frame, display: true, animate: true];
                p
            }
            None => {
                // 不抢焦点也能点的面板（nonactivatingPanel = 1<<7）
                let p: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSPanel), alloc];
                let p: Retained<AnyObject> = msg_send![p, initWithContentRect: frame, styleMask: 128usize, backing: 2usize, defer: false];
                let _: () = msg_send![&p, setReleasedWhenClosed: false];
                // 浮在普通窗口之上；隐私屏开着时被遮住（隐私屏一开就把它收起来，关了再放出来）
                let _: () = msg_send![&p, setLevel: (CGShieldingWindowLevel() as isize) + 1];
                let _: () = msg_send![&p, setCollectionBehavior: 1usize | 16 | 64 | 256];
                let _: () = msg_send![&p, setHidesOnDeactivate: false];
                let _: () = msg_send![&p, setOpaque: false];
                let _: () = msg_send![&p, setBackgroundColor: &*color("clear")];
                let _: () = msg_send![&p, setHasShadow: true];
                let _: () = msg_send![&p, setMovableByWindowBackground: true];
                // 浮窗照常进远控画面（不设 sharingType = none）：藏起来的话控制端看不见它，可它还盖在那儿，
                // 点那一片点到的是这张看不见的卡片；有的系统版本上那块还会采成黑的
                let content: Retained<AnyObject> = msg_send![&p, contentView];
                let _: () = msg_send![&content, setWantsLayer: true];
                IND.with(|i| i.borrow_mut().panel = Some(p.clone()));
                p
            }
        };
        // 跟主界面的深浅色走；外观也跟着定（按钮、文字的样式才和底色配得上）
        let ap: Option<Retained<AnyObject>> = msg_send![class!(NSAppearance), appearanceNamed: &*nsstring(if dark { "NSAppearanceNameDarkAqua" } else { "NSAppearanceNameAqua" })];
        if let Some(ap) = ap {
            let _: () = msg_send![&p, setAppearance: &*ap];
        }
        let content: Retained<AnyObject> = msg_send![&p, contentView];
        let layer: Retained<AnyObject> = msg_send![&content, layer];
        let bg = cg_rgb(c_bg, if dark { 0.96 } else { 0.98 });
        let _: () = msg_send![&layer, setBackgroundColor: bg];
        CGColorRelease(bg);
        let bd = cg_rgb(c_border, 1.0);
        let _: () = msg_send![&layer, setBorderColor: bd];
        CGColorRelease(bd);
        let _: () = msg_send![&layer, setBorderWidth: 1.0f64];
        let _: () = msg_send![&layer, setCornerRadius: if collapsed { h / 2.0 } else { 14.0 }];
        let target = click_target();
        let add = |v: &AnyObject| {
            let _: () = msg_send![&content, addSubview: v];
        };
        let add_layer = |l: &AnyObject| {
            let _: () = msg_send![&layer, addSublayer: l];
        };
        if collapsed {
            add_layer(&logo_layer(10.0, 10.0, 24.0, c_bg));
            let text = if !mini_text.is_empty() { mini_text.clone() } else if n > 1 { format!("远程连接中 · {n}") } else { "远程连接中".to_string() };
            add(&label(&text, 13.0, 0.3, &ns_rgb(c_text, 1.0), rect(44.0, 13.0, w - 74.0, 18.0)));
            add(&icon_button("chevron.up", "展开", TAG_TOGGLE, &target, rect(w - 30.0, 10.0, 22.0, 24.0), &ns_rgb(c_muted, 1.0)));
            // 图标右边的整块都能点着展开（图标那一小块留给拖动）
            let hit = button("", TAG_TOGGLE, &target, rect(40.0, 0.0, w - 40.0, h));
            let _: () = msg_send![&hit, setBordered: false];
            let _: () = msg_send![&hit, setTransparent: true];
            add(&hit);
        } else {
            add_layer(&logo_layer(14.0, h - 15.0 - 28.0, 28.0, c_bg));
            add(&label("SuperDesk", 14.0, 0.4, &ns_rgb(c_title, 1.0), rect(52.0, h - 31.0, w - 100.0, 19.0)));
            let sub = if !head_text.is_empty() { head_text.clone() } else if n == 1 { "这台电脑正在被远程连接".to_string() } else { format!("这台电脑有 {n} 个远程连接") };
            add(&label(&sub, 12.0, 0.0, &ns_rgb(c_muted, 1.0), rect(52.0, h - 48.0, w - 100.0, 16.0)));
            add(&icon_button("minus", "折叠", TAG_TOGGLE, &target, rect(w - 40.0, h - 42.0, 28.0, 28.0), &ns_rgb(c_muted, 1.0)));
            add_layer(&hline(14.0, h - IND_HEAD, w - 28.0, c_line));
            for (i, it) in items.iter().enumerate() {
                let top = h - IND_HEAD - IND_ROW * i as f64;
                if i > 0 {
                    add_layer(&hline(14.0, top, w - 28.0, c_line));
                }
                let who = it["who"].as_str().filter(|s| !s.is_empty()).unwrap_or("未知");
                // “请求连接”那一行右边是两个按钮，文字让出更多地方
                let asking = it["ask"] == true;
                let tw = if asking { w - 14.0 - 112.0 - 22.0 } else { w - 14.0 - 64.0 - 26.0 };
                // 配对码那一行：第一行的字放大
                let big = it["pair"] == true;
                add(&label(who, if big { 17.0 } else { 13.0 }, if big { 0.5 } else { 0.3 }, &ns_rgb(c_text, 1.0), rect(14.0, top - if big { 30.0 } else { 28.0 }, tw, if big { 23.0 } else { 19.0 })));
                let kind = it["kind"].as_str().unwrap_or("");
                let kl = label(kind, 12.0, 0.0, &ns_rgb(kind_color(kind, dark), 1.0), rect(14.0, top - 45.0, tw, 16.0));
                let _: () = msg_send![&kl, sizeToFit];
                let kf: CGRect = msg_send![&kl, frame];
                add(&kl);
                let rest = match it["until"].as_u64() {
                    // 核对码：对方的屏幕上也有一份，两个人可以核对是不是同一次请求
                    _ if asking => format!(" · 核对码 {}", it["code"].as_str().unwrap_or("")),
                    Some(t) => format!(" · {} 前有效", hhmm(t)),
                    None => format!(" · {} 开始", hhmm(it["since"].as_u64().unwrap_or(0))),
                };
                add(&label(&rest, 12.0, 0.0, &ns_rgb(c_muted, 1.0), rect(14.0 + kf.size.width, top - 45.0, (tw - kf.size.width).max(10.0), 16.0)));
                if asking {
                    // 默认按钮不设：回车、空格都不会误点成“接受”
                    add(&button("拒绝", TAG_DENY + i as isize, &target, rect(w - 14.0 - 112.0, top - 13.0 - 28.0, 54.0, 28.0)));
                    add(&button("接受", TAG_ACCEPT + i as isize, &target, rect(w - 14.0 - 54.0, top - 13.0 - 28.0, 54.0, 28.0)));
                    continue;
                }
                let b = button(it["btn"].as_str().filter(|s| !s.is_empty()).unwrap_or("断开"), i as isize, &target, rect(w - 14.0 - 64.0, top - 13.0 - 28.0, 64.0, 28.0));
                let responds: bool = msg_send![&b, respondsToSelector: objc2::sel!(setHasDestructiveAction:)];
                if responds && !big {
                    let _: () = msg_send![&b, setHasDestructiveAction: true];
                }
                add(&b);
            }
            if conns > 1 {
                add_layer(&hline(14.0, 48.0, w - 28.0, c_line));
                add(&button("全部断开", TAG_ALL, &target, rect(w - 14.0 - 100.0, 9.0, 100.0, 30.0)));
            }
        }
        if !privacy_showing() {
            let _: () = msg_send![&p, orderFrontRegardless];
        }
        // 接收者要活着：挂在窗口上（关联对象太麻烦，直接泄漏一个小对象，浮窗重建时也只多几十字节）
        std::mem::forget(target);
    }
}
