//! 鼠标指针单独传：被控端只把“指针现在长什么样”发给控制端，由控制端在它本机画指针。
//!
//! 以前指针是画进画面里一起编码的：对方移动鼠标后，要等这一帧走完 采集 → 编码 → 网络 → 解码 → 显示
//! 才看到指针动，手感是“拖着走”。指针不走视频之后，对方一动鼠标它本机的指针立刻跟着动，和画面延迟无关。
//!
//! 约定：控制端在输入通道上发 `{t:"cur", on:true}` 表示它会自己画指针。被控端从此
//! 不再把指针画进画面，并在指针形状变化时发 `{t:"cursor", id, w, h, hx, hy, sw, rgba}`（rgba 是 base64 的像素；
//! 同一个形状第二次出现只发 id），指针隐藏时发 `{t:"cursor", hide:true}`。
//! 老的控制端不发这条消息，一切照旧。
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

/// 还有几个会话需要把指针画进画面（老控制端、观看模式、游戏模式）。大于 0 就画
/// 打字时系统会把指针藏起来，等“鼠标真的动了”才显示；可远程发过去的移动系统不一定认，
/// 结果指针一直藏着，控制端也跟着看不到指针（敲个回车指针就没了，要移出窗口再回来）。
/// 所以记下控制端最后一次动鼠标和最后一次按键的时间：打过字之后又动了鼠标，就照常显示指针
static LAST_MOVE: AtomicU64 = AtomicU64::new(0);
static LAST_KEY: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}
pub fn note_move() {
    LAST_MOVE.store(now_ms(), Ordering::Relaxed);
}
pub fn note_key() {
    LAST_KEY.store(now_ms(), Ordering::Relaxed);
}
/// 打过字（10 分钟内）、之后控制端又动过鼠标：系统的“打字时隐藏指针”不算数
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn moved_after_typing() -> bool {
    let (m, k) = (LAST_MOVE.load(Ordering::Relaxed), LAST_KEY.load(Ordering::Relaxed));
    k > 0 && m > k && now_ms() - k < 600_000
}

static BAKED: AtomicI32 = AtomicI32::new(0);
/// 画法每变一次加一：采集那边据此补发一帧，免得画面里留着上一种画法的指针残影
static GEN: AtomicU32 = AtomicU32::new(0);

/// 画面里要不要画指针。没有任何会话登记时（比如只有缩略图在采集）也画
pub fn need_baked() -> bool {
    BAKED.load(Ordering::Relaxed) > 0 || SESSIONS.load(Ordering::Relaxed) == 0
}
static SESSIONS: AtomicI32 = AtomicI32::new(0);

/// 系统自己把指针画进了桌面画面（软件指针）。典型是没接物理鼠标的 Windows（服务器、小主机）：
/// 没有鼠标设备时系统不用硬件指针层，注入的鼠标移动让指针直接画进桌面，桌面复制拿到的画面里就带着它，
/// 对指针却报“不可见”。这时控制端再自己画一个就是两个指针（一个跟手、一个在画面里慢半拍追着），
/// 所以让控制端别画，只看画面里那个。由采集那边判定（见 win_mf.rs 的 check_soft_cursor）
static IN_FRAME: AtomicBool = AtomicBool::new(false);

#[cfg_attr(not(windows), allow(dead_code))]
pub fn set_in_frame(on: bool, why: &str) {
    if IN_FRAME.swap(on, Ordering::Relaxed) != on {
        if on {
            log::info!("系统把指针画进了画面（软件指针，常见于没接物理鼠标的机器）：控制端不再另画指针。{why}");
        } else {
            log::info!("指针又由显卡单独显示了（硬件指针）：控制端恢复自己画指针。{why}");
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn in_frame() -> bool {
    IN_FRAME.load(Ordering::Relaxed)
}

/// 被控端启动时调：上次把系统指针换成透明后没来得及换回，先恢复
#[cfg(windows)]
pub fn recover_hidden() {
    imp::hide::recover();
}
/// macOS 取到的指针图的倍率 ×100（0 = 还没取过 / 其他系统）
static IMG_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn generation() -> u32 {
    GEN.load(Ordering::Relaxed)
}

/// 一个远控会话在“指针怎么画”这件事上的登记。默认要画进画面；会话结束时自动撤销登记
pub struct Share {
    local: bool,
    stop: Arc<AtomicBool>,
    /// 这个会话看的是哪块显示器：指针不在这块屏上时对控制端说“藏起来”
    sel: crate::displays::Selection,
}

impl Share {
    pub fn new(sel: crate::displays::Selection) -> Self {
        SESSIONS.fetch_add(1, Ordering::Relaxed);
        BAKED.fetch_add(1, Ordering::Relaxed);
        crate::overlay::sync_cursor();
        Self { local: false, stop: Arc::new(AtomicBool::new(false)), sel }
    }

    /// 控制端说它自己画指针（或者又不画了）。`send` 用来把指针形状发给它
    pub fn set_local(&mut self, on: bool, send: impl Fn(String) + Send + 'static) {
        if on == self.local {
            return;
        }
        // 这个平台取不到指针形状：保持画进画面
        if on && !SUPPORTED {
            return;
        }
        self.local = on;
        BAKED.fetch_add(if on { -1 } else { 1 }, Ordering::Relaxed);
        GEN.fetch_add(1, Ordering::Relaxed);
        crate::overlay::sync_cursor();
        self.stop.store(true, Ordering::Relaxed);
        if on {
            self.stop = Arc::new(AtomicBool::new(false));
            imp::watch(self.stop.clone(), Box::new(send), self.sel.clone());
        }
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if !self.local {
            BAKED.fetch_sub(1, Ordering::Relaxed);
        }
        SESSIONS.fetch_sub(1, Ordering::Relaxed);
        GEN.fetch_add(1, Ordering::Relaxed);
        crate::overlay::sync_cursor();
    }
}

pub const SUPPORTED: bool = cfg!(any(windows, target_os = "macos"));

/// 多显示器：盯指针的线程每轮看一下指针在不在会话选中的屏幕上，以及选中的屏幕换了没有
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
struct OnScreen {
    sel: crate::displays::Selection,
    gen: u32,
    display: crate::displays::Display,
    checked: std::time::Instant,
    /// 上一次报给控制端的指针位置（相对这块屏，0~1）
    reported: Option<(f64, f64)>,
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
impl OnScreen {
    fn new(sel: crate::displays::Selection) -> Self {
        let display = sel.display();
        Self { gen: sel.generation(), sel, display, checked: std::time::Instant::now(), reported: None }
    }
    /// 返回（指针在不在选中的屏上，选中的屏幕是不是刚换过）。换屏后对端要按新屏幕的宽度重新缩放指针
    fn poll(&mut self) -> (bool, bool) {
        let switched = self.sel.generation() != self.gen;
        if switched || self.checked.elapsed() > std::time::Duration::from_secs(1) {
            self.gen = self.sel.generation();
            self.display = self.sel.display();
            self.checked = std::time::Instant::now();
        }
        let on = crate::displays::cursor_pos().is_none_or(|(x, y)| self.display.contains(x, y));
        (on, switched)
    }
    /// 指针被本机（或别的什么）挪动了、而且在这块屏上：返回新位置（相对这块屏，0~1），让控制端把指针画到这里。
    /// 控制端自己 0.4 秒内动过鼠标的不报（那是它自己挪的，它知道在哪；报回去会和它打架）。
    /// 用处：被控端的人把鼠标挪到手机的虚拟屏上（当无线副屏用）时，手机上也能看到指针
    fn moved_by_others(&mut self) -> Option<(f64, f64)> {
        let (x, y) = crate::displays::cursor_pos()?;
        let d = &self.display;
        if !d.contains(x, y) || d.width <= 0.0 || d.height <= 0.0 {
            return None;
        }
        let p = ((x - d.x) / d.width, (y - d.y) / d.height);
        let moved = self.reported.is_none_or(|r| (r.0 - p.0).abs() * d.width > 0.5 || (r.1 - p.1).abs() * d.height > 0.5);
        if !moved {
            return None;
        }
        // 控制端自己刚挪过：这次不报，也不记成“已报”，过了 0.4 秒实际位置和报过的不一样就会补报
        if now_ms().saturating_sub(LAST_MOVE.load(Ordering::Relaxed)) < 400 {
            return None;
        }
        self.reported = Some(p);
        Some(p)
    }
    /// 控制端按“画面宽度 / 这个数”缩放指针图：要和指针图用同一个倍率——
    /// 指针图按主屏倍率取（1 倍屏上取到 1 倍图），虚拟屏却可能是 2 倍，直接给像素宽度指针会只剩一半大
    fn width(&self) -> u32 {
        let k = IMG_SCALE.load(Ordering::Relaxed);
        if k > 0 && self.display.width > 0.0 {
            (self.display.width * k as f64 / 100.0).round() as u32
        } else {
            self.display.pw
        }
    }
}

/// 自检：把当前的指针取出来看看（命令行 --cursor-test 用）。返回（宽, 高, 热点 x, 热点 y, RGBA 像素）
#[cfg(target_os = "macos")]
pub fn snapshot() -> Option<(u32, u32, u32, u32, Vec<u8>)> {
    imp::render()
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use base64::Engine;
    use serde_json::json;
    use std::collections::HashSet;
    use std::ffi::{c_char, c_void};
    use std::time::Duration;

    type Id = *mut c_void;
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Pt {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    struct Rect {
        o: Pt,
        s: Pt,
    }

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}
    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Id;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGCursorIsVisible() -> u32;
        fn CGImageGetWidth(img: Id) -> usize;
        fn CGImageGetHeight(img: Id) -> usize;
        fn CGColorSpaceCreateDeviceRGB() -> Id;
        fn CGColorSpaceRelease(cs: Id);
        fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bits: usize, row: usize, cs: Id, info: u32) -> Id;
        fn CGContextDrawImage(ctx: Id, rect: Rect, img: Id);
        fn CGContextRelease(ctx: Id);
    }

    unsafe fn sel(name: &[u8]) -> Id {
        sel_registerName(name.as_ptr() as *const c_char)
    }

    /// 取系统当前的指针（不管它是哪个程序设的），画成 RGBA
    pub fn render() -> Option<(u32, u32, u32, u32, Vec<u8>)> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let out = (|| {
                let send_id: unsafe extern "C" fn(Id, Id) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let send_pt: unsafe extern "C" fn(Id, Id) -> Pt = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let send_img: unsafe extern "C" fn(Id, Id, *mut Rect, Id, Id) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let cls = objc_getClass(c"NSCursor".as_ptr());
                if cls.is_null() {
                    return None;
                }
                let cur = send_id(cls, sel(b"currentSystemCursor\0"));
                if cur.is_null() {
                    return None;
                }
                let image = send_id(cur, sel(b"image\0"));
                if image.is_null() {
                    return None;
                }
                let hot = send_pt(cur, sel(b"hotSpot\0"));
                let size = send_pt(image, sel(b"size\0"));
                let cg = send_img(image, sel(b"CGImageForProposedRect:context:hints:\0"), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
                if cg.is_null() || size.x <= 0.0 || size.y <= 0.0 {
                    return None;
                }
                let (w, h) = (CGImageGetWidth(cg), CGImageGetHeight(cg));
                if w == 0 || h == 0 || w > 512 || h > 512 {
                    return None;
                }
                // 指针图的倍率（像素 / 点），×100 存着
                IMG_SCALE.store((w as f64 / size.x * 100.0).round() as u32, Ordering::Relaxed);
                let mut px = vec![0u8; w * h * 4];
                let cs = CGColorSpaceCreateDeviceRGB();
                // 1 = 透明度在最后一个字节、颜色已经乘过透明度
                let ctx = CGBitmapContextCreate(px.as_mut_ptr() as *mut c_void, w, h, 8, w * 4, cs, 1);
                CGColorSpaceRelease(cs);
                if ctx.is_null() {
                    return None;
                }
                CGContextDrawImage(ctx, Rect { o: Pt { x: 0.0, y: 0.0 }, s: Pt { x: w as f64, y: h as f64 } }, cg);
                CGContextRelease(ctx);
                // 把乘进去的透明度除掉，对端按普通的 RGBA 用
                for p in px.chunks_exact_mut(4) {
                    let a = p[3] as u32;
                    if a > 0 && a < 255 {
                        for c in &mut p[..3] {
                            *c = ((*c as u32 * 255) / a).min(255) as u8;
                        }
                    }
                }
                // 热点是按“点”给的，图是按像素的（高分屏上 1 点 = 2 像素）
                let hx = ((hot.x * w as f64 / size.x).round().max(0.0) as u32).min(w as u32 - 1);
                let hy = ((hot.y * h as f64 / size.y).round().max(0.0) as u32).min(h as u32 - 1);
                Some((w as u32, h as u32, hx, hy, px))
            })();
            objc_autoreleasePoolPop(pool);
            out
        }
    }

    pub fn watch(stop: Arc<AtomicBool>, send: Box<dyn Fn(String) + Send>, sel: crate::displays::Selection) {
        let _ = std::thread::Builder::new().name("cursor".into()).spawn(move || {
            let mut sent: HashSet<u32> = HashSet::new();
            let mut last: Option<(u32, bool, bool)> = None;
            let mut screen = OnScreen::new(sel);
            while !stop.load(Ordering::Relaxed) {
                let (on, switched) = screen.poll();
                if switched {
                    // 换了屏幕：形状要按新屏幕的宽度重新发
                    sent.clear();
                    last = None;
                }
                // 指针在别的屏上：对控制端来说就是看不见
                // 隐私屏开着时本机指针是我们藏起来的（不让本机的人看到远端在动鼠标），远端照常要看到
                let showing = on && (unsafe { CGCursorIsVisible() } != 0 || super::moved_after_typing() || crate::overlay::privacy_active());
                // macOS 不给“指针换了”的通知，也没有可比较的句柄：每次把当前指针画出来，用内容算个编号来比
                let shape = if showing { render() } else { None };
                let id = shape.as_ref().map(|(w, h, hx, hy, px)| px.iter().fold(2166136261u32 ^ (w << 16 | h), |acc, b| (acc ^ *b as u32).wrapping_mul(16777619)) ^ (hx << 8 | hy)).unwrap_or(0);
                let now = (id, showing, shape.is_some());
                if last != Some(now) {
                    let was_shown = last.is_some_and(|l| l.1 && l.2);
                    last = Some(now);
                    match shape {
                        Some((w, h, hx, hy, px)) if showing => {
                            if sent.insert(id) {
                                let sw = screen.width();
                                let data = base64::engine::general_purpose::STANDARD.encode(&px);
                                send(json!({ "t": "cursor", "id": id, "w": w, "h": h, "hx": hx, "hy": hy, "sw": sw, "rgba": data }).to_string());
                            } else {
                                send(json!({ "t": "cursor", "id": id }).to_string());
                            }
                        }
                        // 指针被隐藏了（看视频、打字时系统会藏起来）
                        _ if !showing => send(json!({ "t": "cursor", "hide": true }).to_string()),
                        // 该显示却取不到形状：刚显示过就保持上一个；之前是藏着的（或一开始就取不到，比如停在锁屏界面）
                        // 就让控制端先用它自己的默认箭头，不然对方一直看不到鼠标
                        _ if !was_shown => {
                            log::info!("取不到当前指针形状，控制端先用默认箭头");
                            send(json!({ "t": "cursor", "def": true }).to_string())
                        }
                        _ => {}
                    }
                }
                if let Some((x, y)) = screen.moved_by_others() {
                    send(json!({ "t": "cpos", "x": x, "y": y }).to_string());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::*;
    pub fn watch(_stop: Arc<AtomicBool>, _send: Box<dyn Fn(String) + Send>, _sel: crate::displays::Selection) {}
}

#[cfg(windows)]
mod imp {
    use super::*;
    use base64::Engine;
    use serde_json::json;
    use std::collections::HashSet;
    use std::time::{Duration, Instant};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetObjectW, ReleaseDC, SelectObject, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{DrawIconEx, GetCursorInfo, GetIconInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HCURSOR, ICONINFO, IDC_ARROW};

    /// 软件指针（系统把指针画进了画面，见 IN_FRAME）时，把系统的标准指针换成透明的：画面里就没有指针了，
    /// 控制端照常用指针形状自己画，一动就跟。换之前把每种标准指针的样子画好存着（换掉以后句柄不变、内容变成透明，
    /// 再画只能画出空白），盯指针的线程按句柄查这里。程序自己画的特殊指针不在这里，照样在画面里，那时让控制端别画。
    /// 换掉的原样副本留着，恢复时一张张换回去；被控端中途崩溃来不及换回时，下次启动看到标记文件就按系统设置重新加载指针
    pub mod hide {
        use super::*;
        use std::collections::HashMap;
        use std::sync::Mutex;
        use windows::core::PCWSTR;
        use windows::Win32::UI::WindowsAndMessaging::{
            CopyIcon, CreateCursor, LoadCursorW, SetSystemCursor, SystemParametersInfoW, HICON, IDC_APPSTARTING, IDC_ARROW, IDC_CROSS,
            IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_UPARROW, IDC_WAIT,
            OCR_APPSTARTING, OCR_CROSS, OCR_HAND, OCR_IBEAM, OCR_NO, OCR_NORMAL, OCR_SIZEALL, OCR_SIZENESW, OCR_SIZENS, OCR_SIZENWSE, OCR_SIZEWE,
            OCR_UP, OCR_WAIT, SPI_SETCURSORS, SYSTEM_CURSOR_ID, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        };

        type Shape = (u32, u32, u32, u32, Vec<u8>);
        struct Hidden {
            /// 标准指针的句柄 → 换掉之前画好的样子
            shapes: HashMap<isize, Shape>,
            /// 换掉之前的原样副本，恢复时用
            saved: Vec<(HCURSOR, SYSTEM_CURSOR_ID)>,
        }
        unsafe impl Send for Hidden {}
        static STATE: Mutex<Option<Hidden>> = Mutex::new(None);
        /// 失败过就不再试（比如权限不够），免得每 30 毫秒试一次、刷日志
        static FAILED: AtomicBool = AtomicBool::new(false);

        fn ids() -> [(PCWSTR, SYSTEM_CURSOR_ID); 14] {
            [
                (IDC_ARROW, OCR_NORMAL),
                (IDC_IBEAM, OCR_IBEAM),
                (IDC_WAIT, OCR_WAIT),
                (IDC_CROSS, OCR_CROSS),
                (IDC_UPARROW, OCR_UP),
                (IDC_SIZENWSE, OCR_SIZENWSE),
                (IDC_SIZENESW, OCR_SIZENESW),
                (IDC_SIZEWE, OCR_SIZEWE),
                (IDC_SIZENS, OCR_SIZENS),
                (IDC_SIZEALL, OCR_SIZEALL),
                (IDC_NO, OCR_NO),
                (IDC_HAND, OCR_HAND),
                (IDC_APPSTARTING, OCR_APPSTARTING),
                // 帮助指针没有公开的 OCR_ 常量，值是 32651
                (IDC_HELP, SYSTEM_CURSOR_ID(32651)),
            ]
        }

        fn marker() -> std::path::PathBuf {
            crate::config::path().with_file_name("cursor-hidden")
        }

        pub fn active() -> bool {
            STATE.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        }

        /// 查标准指针换掉之前的样子；不是标准指针（程序自己的）返回 None
        pub fn cached(h: HCURSOR) -> Option<Shape> {
            STATE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.shapes.get(&(h.0 as isize)).cloned()
        }

        /// 换成透明指针。成功返回 true
        pub fn on() -> bool {
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            if st.is_some() {
                return true;
            }
            if FAILED.load(Ordering::Relaxed) {
                return false;
            }
            let _ = std::fs::write(marker(), b"1");
            let mut h = Hidden { shapes: HashMap::new(), saved: Vec::new() };
            let mut err = None;
            // 32×32 的单色指针：与掩码全 1（保留屏幕）、异或掩码全 0（不改屏幕），就是完全透明
            let and = [0xFFu8; 128];
            let xor = [0u8; 128];
            for (idc, ocr) in ids() {
                unsafe {
                    let Ok(cur) = LoadCursorW(None, idc) else { continue };
                    if let Some(shape) = render(cur) {
                        h.shapes.insert(cur.0 as isize, shape);
                    }
                    let Ok(copy) = CopyIcon(HICON(cur.0)) else { continue };
                    let blank = match CreateCursor(None, 0, 0, 32, 32, and.as_ptr() as _, xor.as_ptr() as _) {
                        Ok(b) => b,
                        Err(e) => {
                            err = Some(format!("建透明指针失败：{e}"));
                            break;
                        }
                    };
                    // SetSystemCursor 成功后系统接管 blank（会销毁它），不能再用
                    match SetSystemCursor(blank, ocr) {
                        Ok(()) => h.saved.push((HCURSOR(copy.0), ocr)),
                        Err(e) => {
                            err = Some(format!("换系统指针失败（{}）：{e}", ocr.0));
                            break;
                        }
                    }
                }
            }
            if let Some(e) = err {
                log::warn!("软件指针：没能把系统指针换成透明的，控制端只能看画面里的指针（不跟手）：{e}");
                FAILED.store(true, Ordering::Relaxed);
                restore(&mut h);
                return false;
            }
            log::info!("软件指针：系统的标准指针已换成透明的（{} 种），画面里不再有指针，由控制端画跟手的指针", h.saved.len());
            *st = Some(h);
            true
        }

        fn restore(h: &mut Hidden) {
            let mut ok = true;
            for (copy, ocr) in h.saved.drain(..) {
                if unsafe { SetSystemCursor(copy, ocr) }.is_err() {
                    ok = false;
                }
            }
            if !ok {
                // 逐个换回失败：按系统设置重新加载全部指针
                let _ = unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
            }
            let _ = std::fs::remove_file(marker());
        }

        /// 换回原来的指针
        pub fn off() {
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut h) = st.take() {
                restore(&mut h);
                log::info!("软件指针：系统指针已换回原样");
            }
        }

        /// 被控端启动时：上次换成透明后没来得及换回（崩溃、被杀），按系统设置重新加载指针
        pub fn recover() {
            if marker().exists() {
                let r = unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
                log::warn!("上次把系统指针换成透明后没换回（异常退出），已按系统设置重新加载指针：{}", if r.is_ok() { "成功" } else { "失败" });
                let _ = std::fs::remove_file(marker());
            }
        }
    }

    /// 有几个盯指针的线程在跑（每个会话一个）：最后一个退出时把透明指针换回去
    static WATCHERS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

    /// 把一个指针画成带透明度的图。返回（宽, 高, 热点 x, 热点 y, RGBA 像素）
    unsafe fn render(cur: HCURSOR) -> Option<(u32, u32, u32, u32, Vec<u8>)> {
        let mut ii = ICONINFO::default();
        GetIconInfo(cur.into(), &mut ii).ok()?;
        let mut bm = BITMAP::default();
        let got = GetObjectW(ii.hbmMask.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        // 单色指针没有彩色位图，掩码位图是上下两半叠在一起的
        let mono = ii.hbmColor.is_invalid();
        let _ = DeleteObject(ii.hbmMask.into());
        if !mono {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        if got == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth as usize, if mono { bm.bmHeight as usize / 2 } else { bm.bmHeight as usize });
        if w == 0 || h == 0 || w > 256 || h > 256 {
            return None;
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w as i32;
        bi.bmiHeader.biHeight = -(h as i32);
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0);
        let out = match dib {
            Ok(dib) if !bits.is_null() => {
                let old = SelectObject(mem, dib.into());
                let px = std::slice::from_raw_parts_mut(bits as *mut u8, w * h * 4);
                // 指针有三种像素：带透明度的彩色、不透明、“和屏幕反色”（比如输入光标）。
                // 分别画在全黑和全白的底上，对比两次的结果就能把三种都还原出来
                px.fill(0);
                let _ = DrawIconEx(mem, 0, 0, cur.into(), w as i32, h as i32, 0, None, DI_NORMAL);
                let on_black = px.to_vec();
                px.fill(255);
                let _ = DrawIconEx(mem, 0, 0, cur.into(), w as i32, h as i32, 0, None, DI_NORMAL);
                let on_white = px.to_vec();
                SelectObject(mem, old);
                let _ = DeleteObject(dib.into());
                let mut rgba = vec![0u8; w * h * 4];
                let mut invert = vec![false; w * h];
                for i in 0..w * h {
                    let (b, wt) = (&on_black[i * 4..i * 4 + 3], &on_white[i * 4..i * 4 + 3]);
                    // 在黑底上比在白底上还亮：这是“反色”像素
                    if (0..3).any(|c| b[c] > wt[c].saturating_add(8)) {
                        invert[i] = true;
                        rgba[i * 4..i * 4 + 4].copy_from_slice(&[0, 0, 0, 255]);
                        continue;
                    }
                    // 黑底上是 色×透明度，白底上是 色×透明度 + (1−透明度)×255，两者之差就是 (1−透明度)×255
                    let diff = (0..3).map(|c| wt[c] as i32 - b[c] as i32).max().unwrap_or(0).clamp(0, 255);
                    let a = 255 - diff;
                    if a <= 0 {
                        continue;
                    }
                    for c in 0..3 {
                        // 位图里是 蓝绿红 的顺序，这里换成 红绿蓝，并把预乘的透明度除掉
                        rgba[i * 4 + c] = ((b[2 - c] as i32 * 255) / a).clamp(0, 255) as u8;
                    }
                    rgba[i * 4 + 3] = a as u8;
                }
                // 反色像素本机画不出“随背景反色”的效果，画成黑色再描一圈白边，深色浅色背景上都看得见
                for y in 0..h {
                    for x in 0..w {
                        if !invert[y * w + x] {
                            continue;
                        }
                        for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                            let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                            if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                                continue;
                            }
                            let j = (ny as usize * w + nx as usize) * 4;
                            if rgba[j + 3] == 0 {
                                rgba[j..j + 4].copy_from_slice(&[255, 255, 255, 255]);
                            }
                        }
                    }
                }
                Some((w as u32, h as u32, ii.xHotspot.min(w as u32 - 1), ii.yHotspot.min(h as u32 - 1), rgba))
            }
            _ => None,
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        out
    }

    /// 这台机器上一个鼠标（含触控板）都没有。取不到设备列表时当作有（保持原来的行为）
    fn no_mouse() -> bool {
        use windows::Win32::UI::Input::{GetRawInputDeviceList, RAWINPUTDEVICELIST, RIM_TYPEMOUSE};
        let sz = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
        let mut n = 0u32;
        unsafe {
            if GetRawInputDeviceList(None, &mut n, sz) == u32::MAX || n == 0 {
                return false;
            }
            let mut v = vec![RAWINPUTDEVICELIST::default(); n as usize + 4];
            let mut cap = v.len() as u32;
            let got = GetRawInputDeviceList(Some(v.as_mut_ptr()), &mut cap, sz);
            if got == u32::MAX || got == 0 {
                return false;
            }
            !v[..got as usize].iter().any(|d| d.dwType == RIM_TYPEMOUSE)
        }
    }

    /// 起一个线程盯着指针：形状变了、显隐变了就告诉控制端
    pub fn watch(stop: Arc<AtomicBool>, send: Box<dyn Fn(String) + Send>, sel: crate::displays::Selection) {
        let _ = std::thread::Builder::new().name("cursor".into()).spawn(move || {
            WATCHERS.fetch_add(1, Ordering::SeqCst);
            let mut sent: HashSet<u32> = HashSet::new();
            let mut last: Option<(isize, bool, bool)> = None;
            let mut last_id: Option<u32> = None;
            let mut attached = Instant::now() - Duration::from_secs(1);
            let (mut nomouse, mut mouse_at) = (false, Instant::now() - Duration::from_secs(60));
            let mut last_flags = 1u32;
            let mut screen = OnScreen::new(sel);
            while !stop.load(Ordering::Relaxed) {
                let (on, switched) = screen.poll();
                if switched {
                    // 换了屏幕：形状要按新屏幕的宽度重新发
                    sent.clear();
                    last = None;
                }
                // 锁屏、UAC 在另一个桌面上，要跟过去才读得到那边的指针
                if attached.elapsed() > Duration::from_millis(500) {
                    crate::winutil::attach_input_desktop();
                    attached = Instant::now();
                }
                let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
                if unsafe { GetCursorInfo(&mut ci) }.is_ok() {
                    // 指针在别的屏上：对控制端来说就是看不见（ptScreenPos 和显示器位置都是虚拟桌面上的物理像素）
                    let on = on && screen.display.contains(ci.ptScreenPos.x as f64, ci.ptScreenPos.y as f64);
                    let typed = super::moved_after_typing();
                    // 打字时系统藏起指针，有时连句柄都给空的：那就沿用上一次的形状
                    let reuse = on && typed && ci.hCursor.is_invalid() && last_id.is_some();
                    // 没接鼠标的机器：系统一直报指针“不显示”，画面里也没有，可远端照样在移动它（不是程序藏了指针）。
                    // 当作显示，形状照发、控制端自己画；系统没给形状就用标准箭头。接着鼠标的机器不受影响
                    if mouse_at.elapsed() > Duration::from_secs(3) {
                        mouse_at = Instant::now();
                        let n = no_mouse();
                        if n != nomouse {
                            nomouse = n;
                            log::info!("{}", if n { "这台机器没有接鼠标：系统会藏起指针，改由控制端照常画指针" } else { "检测到鼠标" });
                        }
                    }
                    // 触屏 / 手写笔用过之后，系统把指针标成“压住”（CURSOR_SUPPRESSED = 2）直到真鼠标动一下，远端注入的移动不算。
                    // 这个状态只有系统会设（程序藏指针是另一种），当显示处理不影响游戏里的自动锁鼠
                    let suppressed = ci.flags.0 & 2 != 0;
                    let bare = on && ((nomouse && ci.flags.0 == 0) || suppressed) && !typed;
                    if on && ci.flags != CURSOR_SHOWING && ci.flags.0 != last_flags {
                        log::info!("系统报指针不显示（标志 {}，{}）{}", ci.flags.0, if suppressed { "触屏后被压住" } else if nomouse { "没接鼠标" } else { "程序藏了或打字时藏" }, if bare { "：照常由控制端画" } else { "" });
                    }
                    last_flags = ci.flags.0;
                    if bare && ci.hCursor.is_invalid() {
                        ci.hCursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
                    }
                    let showing = reuse || (on && (ci.flags == CURSOR_SHOWING || typed || bare) && !ci.hCursor.is_invalid());
                    // 软件指针：先把系统指针换成透明的（画面里就没有指针了），控制端照常自己画。
                    // 换不了，或者当前是程序自己画的特殊指针（不在换掉的那批里，照样在画面里）：
                    // 对控制端说藏起来，并注明原因（它据此不当成“远端藏了指针”去自动锁鼠）
                    let soft = super::in_frame();
                    if soft != hide::active() {
                        if soft {
                            hide::on();
                        } else {
                            hide::off();
                        }
                    }
                    let known = if hide::active() && !ci.hCursor.is_invalid() { hide::cached(ci.hCursor) } else { None };
                    let inframe = soft && known.is_none() && !(reuse && hide::active());
                    let showing = showing && !inframe;
                    let now = (ci.hCursor.0 as isize, showing, inframe);
                    if last != Some(now) {
                        last = Some(now);
                        if inframe {
                            send(json!({ "t": "cursor", "hide": true, "inframe": true }).to_string());
                        } else if !showing {
                            send(json!({ "t": "cursor", "hide": true }).to_string());
                        } else if reuse {
                            send(json!({ "t": "cursor", "id": last_id }).to_string());
                        } else if let Some((w, h, hx, hy, rgba)) = known.or_else(|| unsafe { render(ci.hCursor) }) {
                            // 用内容算编号：同一个形状（哪怕句柄不同）只发一次像素
                            let id = rgba.iter().fold(2166136261u32 ^ (w << 16 | h), |acc, b| (acc ^ *b as u32).wrapping_mul(16777619)) ^ (hx << 8 | hy);
                            last_id = Some(id);
                            if sent.insert(id) {
                                let sw = screen.width();
                                let data = base64::engine::general_purpose::STANDARD.encode(&rgba);
                                send(json!({ "t": "cursor", "id": id, "w": w, "h": h, "hx": hx, "hy": hy, "sw": sw, "rgba": data }).to_string());
                            } else {
                                send(json!({ "t": "cursor", "id": id }).to_string());
                            }
                        }
                    }
                }
                if let Some((x, y)) = screen.moved_by_others() {
                    send(json!({ "t": "cpos", "x": x, "y": y }).to_string());
                }
                crate::displays::check_landing();
                std::thread::sleep(Duration::from_millis(30));
            }
            // 最后一个会话的线程退出：透明指针换回去（本机的人要看得见指针）
            if WATCHERS.fetch_sub(1, Ordering::SeqCst) == 1 {
                hide::off();
            }
        });
    }
}
