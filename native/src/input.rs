//! 键鼠与剪贴板：在独立线程里持有 Enigo（它在 macOS 上不能跨线程），消息格式与网页端一致
use crate::keymap;
#[cfg(not(target_os = "macos"))]
use enigo::Coordinate;
use enigo::{Axis, Button, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::mpsc;

pub enum Job {
    Event(Value),
    GetClipboard(tokio::sync::oneshot::Sender<String>),
    /// 会话结束：松开所有按住的键和鼠标键，避免远端“卡键”
    ReleaseAll,
}

#[derive(Clone)]
pub struct Input {
    tx: mpsc::Sender<Job>,
}

impl Input {
    /// `sel`：这个会话选中的显示器，绝对坐标按它换算（多显示器，见 displays.rs）
    pub fn start(sel: crate::displays::Selection) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("input".into())
            .spawn(move || worker(rx, sel))
            .expect("启动输入线程失败");
        Self { tx }
    }
    pub fn send(&self, job: Job) {
        let _ = self.tx.send(job);
    }
}

fn button(b: u64) -> Option<Button> {
    match b {
        0 => Some(Button::Left),
        1 => Some(Button::Middle),
        2 => Some(Button::Right),
        _ => None,
    }
}

/// Mac 上的鼠标：自己发系统事件，不经过 enigo。
/// enigo 0.6 在 Mac 上算“鼠标现在在哪”时，拿屏幕的像素高度去翻转按“点”计的坐标：显示器开着缩放（HiDPI，
/// 比如 3840×2160 像素按 2560×1440 显示）时，每次点击都会往下偏“像素高 − 点高”那么多（实测偏 720 点，
/// 点“新建”落到下面十几行），横向不偏。这里位置一律取系统给的真实坐标
#[cfg(target_os = "macos")]
mod macmouse {
    use std::collections::HashSet;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Pt {
        x: f64,
        y: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventCreate(src: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(e: *mut c_void) -> Pt;
        fn CGEventCreateMouseEvent(src: *const c_void, t: u32, p: Pt, b: u32) -> *mut c_void;
        fn CGEventSetIntegerValueField(e: *mut c_void, f: u32, v: i64);
        fn CGEventPost(tap: u32, e: *mut c_void);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(p: *const c_void);
    }
    const CLICK_STATE: u32 = 1; // kCGMouseEventClickState

    /// 鼠标现在的位置（全局坐标，左上角为原点，单位是点）
    pub fn location() -> (f64, f64) {
        unsafe {
            let e = CGEventCreate(std::ptr::null());
            if e.is_null() {
                return (0.0, 0.0);
            }
            let p = CGEventGetLocation(e);
            CFRelease(e);
            (p.x, p.y)
        }
    }

    fn post(t: u32, x: f64, y: f64, button: u32, clicks: Option<i64>) {
        unsafe {
            let e = CGEventCreateMouseEvent(std::ptr::null(), t, Pt { x, y }, button);
            if e.is_null() {
                return;
            }
            if let Some(n) = clicks {
                CGEventSetIntegerValueField(e, CLICK_STATE, n);
            }
            CGEventPost(0, e); // kCGHIDEventTap
            CFRelease(e);
        }
    }

    /// 移到 (x, y)：按着键时发“拖动”，否则发“移动”。held 里是控制端的键号（0 左、1 中、2 右）
    pub fn move_to(x: f64, y: f64, held: &HashSet<u64>) {
        let (t, b) = if held.contains(&0) {
            (6, 0) // LeftMouseDragged
        } else if held.contains(&2) {
            (7, 1) // RightMouseDragged
        } else if held.contains(&1) {
            (27, 2) // OtherMouseDragged
        } else {
            (5, 0) // MouseMoved
        };
        // 带上这一下移动了多少（kCGMouseEventDeltaX / Y）：系统拖窗口标题栏、拖滑块是按这个量挪的，
        // 不带的话指针过去了，窗口却不跟着走（手机上按住标题栏拖不动窗口）。
        // 按我们上一次发出去的坐标算，不现查系统位置：系统可能还没处理完上一个事件，现查会多算，窗口越拖越偏
        let (ox, oy) = last_pos();
        unsafe {
            let e = CGEventCreateMouseEvent(std::ptr::null(), t, Pt { x, y }, b);
            if e.is_null() {
                return;
            }
            CGEventSetIntegerValueField(e, 4, (x - ox).round() as i64);
            CGEventSetIntegerValueField(e, 5, (y - oy).round() as i64);
            CGEventPost(0, e); // kCGHIDEventTap
            CFRelease(e);
        }
        *LAST.lock().unwrap() = Some((x, y, Instant::now()));
    }

    /// 相对移动（锁鼠 / 游戏转视角）：从系统当前位置挪 (dx, dy)，位移量直接填这次的 dx、dy。
    /// 不能像 move_to 那样用“目标坐标减上次发出的坐标”：指针被游戏定住或顶在屏幕边上时系统位置不动，
    /// 那样算出来是“这次的 dx 减上次的 dx”，一直往一个方向转会越转越慢、转不动（游戏读的就是这个位移量）
    pub fn move_by(dx: f64, dy: f64, held: &HashSet<u64>) {
        let (t, b) = if held.contains(&0) {
            (6, 0) // LeftMouseDragged
        } else if held.contains(&2) {
            (7, 1) // RightMouseDragged
        } else if held.contains(&1) {
            (27, 2) // OtherMouseDragged
        } else {
            (5, 0) // MouseMoved
        };
        let (x, y) = location();
        let (x, y) = (x + dx, y + dy);
        unsafe {
            let e = CGEventCreateMouseEvent(std::ptr::null(), t, Pt { x, y }, b);
            if e.is_null() {
                return;
            }
            CGEventSetIntegerValueField(e, 4, dx.round() as i64); // kCGMouseEventDeltaX
            CGEventSetIntegerValueField(e, 5, dy.round() as i64); // kCGMouseEventDeltaY
            CGEventPost(0, e); // kCGHIDEventTap
            CFRelease(e);
        }
        *LAST.lock().unwrap() = Some((x, y, Instant::now()));
    }

    /// 本进程上一次发出去的指针坐标（0.3 秒内有效，过了就以系统当前位置为准：本机的人可能动过鼠标）
    static LAST: std::sync::Mutex<Option<(f64, f64, Instant)>> = std::sync::Mutex::new(None);
    fn last_pos() -> (f64, f64) {
        match *LAST.lock().unwrap() {
            Some((x, y, t)) if t.elapsed() < Duration::from_millis(300) => (x, y),
            _ => location(),
        }
    }
    pub fn forget_pos() {
        *LAST.lock().unwrap() = None;
    }

    /// 连击计数：同一个键、0.5 秒内、位置差不多，算双击 / 三击
    #[derive(Default)]
    pub struct Clicks {
        last: Option<(u64, Instant, f64, f64)>,
        count: i64,
    }

    pub fn button(b: u64, press: bool, c: &mut Clicks) {
        let (down, up, cg) = match b {
            0 => (1, 2, 0),
            2 => (3, 4, 1),
            1 => (25, 26, 2),
            _ => return,
        };
        let (x, y) = last_pos();
        if press {
            let again = matches!(c.last, Some((lb, t, lx, ly)) if lb == b && t.elapsed() < Duration::from_millis(500) && (lx - x).abs() <= 5.0 && (ly - y).abs() <= 5.0);
            c.count = if again { (c.count + 1).min(3) } else { 1 };
            c.last = Some((b, Instant::now(), x, y));
        }
        post(if press { down } else { up }, x, y, cg, Some(c.count.max(1)));
    }
}

fn worker(rx: mpsc::Receiver<Job>, sel: crate::displays::Selection) {
    let mut enigo = match Enigo::new(&Settings::default()) {
        Ok(e) => e,
        Err(e) => {
            log::error!("键鼠模块初始化失败（macOS 需要“辅助功能”权限）：{e}");
            return;
        }
    };
    let mut keys: HashSet<u32> = HashSet::new();
    // 当前按住的键的名字（小写）：用来认出一个个按下来的 Ctrl+Alt+Del
    #[cfg(windows)]
    let mut held: HashSet<String> = HashSet::new();
    let mut buttons: HashSet<u64> = HashSet::new();
    // 相对移动（锁鼠）没凑满一个像素的零头：攒着下次一起发。以前每次四舍五入，
    // 控制端灵敏度调低、或慢慢挪时每次只有零点几像素，全被舍掉，视角转不动或一顿一顿
    let mut rel_rest = (0.0f64, 0.0f64);
    #[cfg(target_os = "macos")]
    let mut clicks = macmouse::Clicks::default();
    let (mut sx, mut sy) = (0.0f64, 0.0f64);

    #[cfg(windows)]
    let mut last_attach = std::time::Instant::now() - std::time::Duration::from_secs(1);

    // 正在等本机确认（同意弹窗）时远程键鼠一律不执行；刚进入这个状态时先把按住的键都松开
    let mut paused = false;
    for job in rx {
        let job = match job {
            Job::Event(_) if crate::localask::pending() => {
                if paused {
                    continue;
                }
                paused = true;
                Job::ReleaseAll
            }
            j => {
                paused = false;
                j
            }
        };
        // 远程注入的键鼠不算“本机有人”（远控时摘掉物理屏的功能靠这个判断本机的人回来了没有）
        if matches!(job, Job::Event(_) | Job::ReleaseAll) {
            crate::vdisplay::note_remote_input();
        }
        // Windows：UAC、锁屏、登录界面在另一个“安全桌面”上，注入线程要跟过去，按键和点击才落得到
        #[cfg(windows)]
        if last_attach.elapsed() > std::time::Duration::from_millis(500) {
            crate::winutil::attach_input_desktop();
            last_attach = std::time::Instant::now();
        }
        match job {
            Job::GetClipboard(reply) => {
                let s = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
                let _ = reply.send(s);
            }
            Job::ReleaseAll => {
                #[cfg(windows)]
                held.clear();
                #[cfg(target_os = "macos")]
                macmouse::forget_pos();
                for k in keys.drain() {
                    let _ = enigo.key(Key::Other(k), Direction::Release);
                }
                for b in buttons.drain() {
                    #[cfg(target_os = "macos")]
                    macmouse::button(b, false, &mut clicks);
                    #[cfg(not(target_os = "macos"))]
                    if let Some(btn) = button(b) {
                        let _ = enigo.button(btn, Direction::Release);
                    }
                }
            }
            Job::Event(m) => {
                log::debug!("输入事件 {m}");
                let num = |k: &str| m[k].as_f64().filter(|v| v.is_finite());
                match m["t"].as_str().unwrap_or_default() {
                    "m" => {
                        crate::cursor::note_move();
                        // 相对坐标（0–1）换算到选中的那块显示器在整个桌面上的位置
                        if let (Some(x), Some(y)) = (num("x"), num("y")) {
                            let (x, y) = sel.display().map_point(x, y);
                            #[cfg(target_os = "macos")]
                            macmouse::move_to(x as f64, y as f64, &buttons);
                            #[cfg(not(target_os = "macos"))]
                            if !crate::displays::move_mouse_abs(x, y) {
                                if let Err(e) = enigo.move_mouse(x, y, Coordinate::Abs) {
                                    log::warn!("移动鼠标失败：{e}");
                                }
                            }
                        }
                    }
                    "r" => {
                        crate::cursor::note_move();
                        if let (Some(dx), Some(dy)) = (num("dx"), num("dy")) {
                            let (fx, fy) = (rel_rest.0 + dx.clamp(-10000.0, 10000.0), rel_rest.1 + dy.clamp(-10000.0, 10000.0));
                            let (dx, dy) = (fx.trunc(), fy.trunc());
                            rel_rest = (fx - dx, fy - dy);
                            if dx != 0.0 || dy != 0.0 {
                                #[cfg(target_os = "macos")]
                                macmouse::move_by(dx, dy, &buttons);
                                #[cfg(not(target_os = "macos"))]
                                let _ = enigo.move_mouse(dx as i32, dy as i32, Coordinate::Rel);
                            }
                        }
                    }
                    t @ ("d" | "u") => {
                        let b = m["b"].as_u64().unwrap_or(99);
                        if let Some(btn) = button(b) {
                            let press = t == "d";
                            #[cfg(target_os = "macos")]
                            {
                                let _ = btn;
                                macmouse::button(b, press, &mut clicks);
                            }
                            #[cfg(not(target_os = "macos"))]
                            let _ = enigo.button(btn, if press { Direction::Press } else { Direction::Release });
                            if press {
                                buttons.insert(b);
                            } else {
                                buttons.remove(&b);
                            }
                        }
                    }
                    "w" => {
                        // 浏览器的滚动量是像素，按约 40 像素一格换算，零头累积到下次
                        sx += num("dx").unwrap_or(0.0) / 40.0;
                        sy += num("dy").unwrap_or(0.0) / 40.0;
                        let (ix, iy) = (sx.trunc() as i32, sy.trunc() as i32);
                        if iy != 0 {
                            let _ = enigo.scroll(iy, Axis::Vertical);
                            sy -= iy as f64;
                        }
                        if ix != 0 {
                            let _ = enigo.scroll(ix, Axis::Horizontal);
                            sx -= ix as f64;
                        }
                    }
                    "k" => {
                        crate::cursor::note_key();
                        // Windows 不接受模拟出来的 Ctrl+Alt+Del：认出这个组合后改走系统的专用接口
                        #[cfg(windows)]
                        if let Some(name) = m["k"].as_str().map(|s| s.to_lowercase()) {
                            let down = m["d"].as_u64() == Some(1);
                            if down {
                                let is = |part: &str| held.iter().any(|h| h.contains(part));
                                if name == "delete" && (is("control") || is("ctrl")) && is("alt") && crate::winutil::send_sas() {
                                    continue;
                                }
                                held.insert(name);
                            } else {
                                held.remove(&name);
                            }
                        }
                        if let Some(code) = m["k"].as_str().and_then(keymap::code) {
                            let down = m["d"].as_u64() == Some(1);
                            let _ = enigo.key(Key::Other(code), if down { Direction::Press } else { Direction::Release });
                            if down {
                                keys.insert(code);
                            } else {
                                keys.remove(&code);
                            }
                        }
                    }
                    "c" => {
                        // 菜单里选的 Ctrl+Alt+Del：Windows 上走系统的专用接口（模拟按键系统不认）
                        #[cfg(windows)]
                        {
                            let names: Vec<String> = m["keys"].as_array().map(|a| a.iter().filter_map(|k| k.as_str().map(|s| s.to_lowercase())).collect()).unwrap_or_default();
                            let has = |part: &str| names.iter().any(|n| n.contains(part));
                            if names.len() == 3 && (has("control") || has("ctrl")) && has("alt") && has("delete") && crate::winutil::send_sas() {
                                continue;
                            }
                            // Win+L 锁屏：同样不认模拟按键，直接调系统的锁屏
                            if names.len() == 2 && has("meta") && names.iter().any(|n| n == "l") && crate::winutil::lock_workstation() {
                                continue;
                            }
                        }
                        // 组合键：依次按下，再反序松开
                        let codes: Vec<u32> = m["keys"]
                            .as_array()
                            .map(|a| a.iter().take(5).filter_map(|k| k.as_str().and_then(keymap::code)).collect())
                            .unwrap_or_default();
                        for &c in &codes {
                            let _ = enigo.key(Key::Other(c), Direction::Press);
                        }
                        for &c in codes.iter().rev() {
                            let _ = enigo.key(Key::Other(c), Direction::Release);
                        }
                    }
                    "t" => {
                        crate::cursor::note_key();
                        if let Some(s) = m["s"].as_str().filter(|s| s.chars().count() <= 500) {
                            let _ = enigo.text(s);
                        }
                    }
                    "clip" => {
                        if let Some(s) = m["s"].as_str().filter(|s| s.len() <= 1_000_000) {
                            if let Err(e) = arboard::Clipboard::new().and_then(|mut c| c.set_text(s.to_string())) {
                                log::warn!("写剪贴板失败：{e}");
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
