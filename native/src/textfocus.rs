//! 被控端：盯着“现在键盘焦点是不是在一个输入框里、输入框在哪”，变了就告诉控制端
//! （手机据此自动弹出软键盘，并把画面推到键盘上方，让输入框露出来）。
//!
//! 控制端发 `{t:"tfocus"}` 才开始盯（只有手机要）；结果发 `{t:"tfocus", on, rect}`，只在变化时发。
//! rect 是输入框在这个会话所看的屏幕上的相对位置 [x, y, w, h]（0~1），不知道或者不在这块屏上时为 null。
//! - macOS：辅助功能接口。先找最前面的应用、再问它的焦点元素（问“全系统的焦点元素”在新系统上常常拿不到结果）；
//!   Electron 做的应用（Claude、VS Code、微信等）默认不对外提供辅助功能信息，读不到时给它打开一次 AXManualAccessibility，
//!   下一轮就能读到。锁屏时焦点就在密码框上，直接算是
//! - Windows：前台线程有没有闪烁的文字光标，有就用光标的位置（经典程序的输入框都有；浏览器、新式程序里不一定准）
use serde_json::json;
use std::time::Duration;

/// 开始盯；会话结束（通道关了）就停——每轮都看，不只在要发的时候看，焦点一直不变也能退出
pub fn watch(tx: tokio::sync::mpsc::UnboundedSender<String>, sel: crate::displays::Selection) {
    let _ = std::thread::Builder::new().name("tfocus".into()).spawn(move || {
        let mut last: Option<(bool, Option<[i32; 4]>)> = None;
        let mut st = imp::State::default();
        while !tx.is_closed() {
            let (on, rect) = imp::focused(&mut st);
            // 换算成这块屏上的相对位置；不在这块屏上就不给位置
            let d = sel.display();
            let rel = rect.and_then(|(x, y, w, h)| {
                if d.width <= 0.0 || d.height <= 0.0 {
                    return None;
                }
                let r = [(x - d.x) / d.width, (y - d.y) / d.height, w / d.width, h / d.height];
                let inside = r[0] + r[2] > 0.0 && r[0] < 1.0 && r[1] + r[3] > 0.0 && r[1] < 1.0;
                inside.then_some(r)
            });
            // 比较时按千分之一取整，免得浮点抖动反复发
            let key = (on, rel.map(|r| r.map(|v| (v * 1000.0).round() as i32)));
            if last != Some(key) {
                last = Some(key);
                if tx.send(json!({ "t": "tfocus", "on": on, "rect": rel }).to_string()).is_err() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    });
}

#[cfg(target_os = "macos")]
mod imp {
    use core_foundation::base::{CFType, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::string::{CFString, CFStringRef};
    use std::ffi::c_void;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
        fn AXUIElementCopyAttributeValue(element: CFTypeRef, attribute: CFStringRef, value: *mut CFTypeRef) -> i32;
        fn AXUIElementSetAttributeValue(element: CFTypeRef, attribute: CFStringRef, value: CFTypeRef) -> i32;
        fn AXUIElementSetMessagingTimeout(element: CFTypeRef, secs: f32) -> i32;
        fn AXValueGetValue(v: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
        fn AXValueCreate(kind: u32, ptr: *const c_void) -> CFTypeRef;
        fn AXUIElementCopyParameterizedAttributeValue(el: CFTypeRef, attr: CFStringRef, param: CFTypeRef, out: *mut CFTypeRef) -> i32;
    }
    const NO_VALUE: i32 = -25212;
    const CANNOT_COMPLETE: i32 = -25204;

    #[derive(Default)]
    pub struct State {
        /// 已经打开过 AXManualAccessibility 的进程（每个只开一次）
        enabled: Vec<i32>,
    }

    fn attr(el: &CFType, name: &str) -> Result<CFType, i32> {
        let mut v: CFTypeRef = std::ptr::null();
        let rc = unsafe { AXUIElementCopyAttributeValue(el.as_CFTypeRef(), CFString::new(name).as_concrete_TypeRef(), &mut v) };
        if rc == 0 && !v.is_null() {
            Ok(unsafe { CFType::wrap_under_create_rule(v) })
        } else {
            Err(rc)
        }
    }

    fn point(el: &CFType, name: &str, kind: u32) -> Option<(f64, f64)> {
        let v = attr(el, name).ok()?;
        let mut p = [0f64; 2];
        unsafe { AXValueGetValue(v.as_CFTypeRef(), kind, p.as_mut_ptr() as *mut c_void) }.then_some((p[0], p[1]))
    }

    /// 插入点在全局坐标里的矩形：AXSelectedTextRange 的起点 → AXBoundsForRange（长度 0 的范围）
    fn caret(el: &CFType) -> Option<(f64, f64, f64, f64)> {
        let range = attr(el, "AXSelectedTextRange").ok()?;
        let mut r = [0isize; 2];
        // kAXValueCFRangeType = 4
        if !unsafe { AXValueGetValue(range.as_CFTypeRef(), 4, r.as_mut_ptr() as *mut c_void) } {
            return None;
        }
        let at = [r[0], 0isize];
        let param = unsafe { AXValueCreate(4, at.as_ptr() as *const c_void) };
        if param.is_null() {
            return None;
        }
        let param = unsafe { CFType::wrap_under_create_rule(param) };
        let mut out: CFTypeRef = std::ptr::null();
        let rc = unsafe { AXUIElementCopyParameterizedAttributeValue(el.as_CFTypeRef(), CFString::from_static_string("AXBoundsForRange").as_concrete_TypeRef(), param.as_CFTypeRef(), &mut out) };
        if rc != 0 || out.is_null() {
            return None;
        }
        let out = unsafe { CFType::wrap_under_create_rule(out) };
        let mut b = [0f64; 4];
        // kAXValueCGRectType = 3
        if !unsafe { AXValueGetValue(out.as_CFTypeRef(), 3, b.as_mut_ptr() as *mut c_void) } {
            return None;
        }
        // 有的应用对长度 0 的范围给 0 宽：只要有高度就行
        (b[3] > 0.0 && (b[0] != 0.0 || b[1] != 0.0)).then_some((b[0], b[1], b[2].max(2.0), b[3]))
    }

    /// （是不是输入框，插入点或输入框在全局坐标里的位置 (x, y, w, h)）
    pub fn focused(st: &mut State) -> (bool, Option<(f64, f64, f64, f64)>) {
        if crate::vdisplay::screen_locked() {
            return (true, None);
        }
        let pid = crate::winplace::frontmost_pid();
        if pid <= 0 {
            return (false, None);
        }
        let app = unsafe { AXUIElementCreateApplication(pid) };
        if app.is_null() {
            return (false, None);
        }
        let app = unsafe { CFType::wrap_under_create_rule(app) };
        // 卡住的程序不回辅助功能的话，最多等 0.2 秒
        unsafe { AXUIElementSetMessagingTimeout(app.as_CFTypeRef(), 0.2) };
        let el = match attr(&app, "AXFocusedUIElement") {
            Ok(el) => el,
            Err(rc) => {
                // Electron 应用默认不提供辅助功能信息：打开一次，它要一两秒建好，之后的轮询就能读到
                if (rc == NO_VALUE || rc == CANNOT_COMPLETE) && !st.enabled.contains(&pid) {
                    st.enabled.push(pid);
                    if st.enabled.len() > 64 {
                        st.enabled.remove(0);
                    }
                    unsafe {
                        AXUIElementSetAttributeValue(app.as_CFTypeRef(), CFString::from_static_string("AXManualAccessibility").as_concrete_TypeRef(), CFBoolean::true_value().as_CFTypeRef());
                    }
                }
                return (false, None);
            }
        };
        let role = attr(&el, "AXRole").ok().and_then(|v| v.downcast::<CFString>()).map(|s| s.to_string()).unwrap_or_default();
        let text = matches!(role.as_str(), "AXTextField" | "AXTextArea" | "AXSecureTextField" | "AXComboBox" | "AXSearchField");
        if !text {
            return (false, None);
        }
        // 优先报插入点（光标）的位置：多行大文本框的外框下沿就是窗口底部，按外框推会把光标推出屏幕
        if let Some(c) = caret(&el) {
            return (true, Some(c));
        }
        // kAXValueCGPointType = 1, kAXValueCGSizeType = 2
        let rect = match (point(&el, "AXPosition", 1), point(&el, "AXSize", 2)) {
            (Some((x, y)), Some((w, h))) if w > 0.0 && h > 0.0 => Some((x, y, w, h)),
            _ => None,
        };
        (true, rect)
    }
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GUITHREADINFO};

    #[derive(Default)]
    pub struct State;

    pub fn focused(_st: &mut State) -> (bool, Option<(f64, f64, f64, f64)>) {
        let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        // 线程号 0：前台窗口所在的线程
        unsafe {
            if GetGUIThreadInfo(0, &mut gi).is_err() || gi.hwndCaret.is_invalid() {
                return (false, None);
            }
            let r = gi.rcCaret;
            let mut p = POINT { x: r.left, y: r.top };
            if !ClientToScreen(gi.hwndCaret, &mut p).as_bool() {
                return (true, None);
            }
            // 光标只有一条竖线：高度用它自己的，宽度给一点
            let h = (r.bottom - r.top).max(1) as f64;
            (true, Some((p.x as f64, p.y as f64, 4.0, h)))
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    #[derive(Default)]
    pub struct State;
    pub fn focused(_st: &mut State) -> (bool, Option<(f64, f64, f64, f64)>) {
        (false, None)
    }
}
