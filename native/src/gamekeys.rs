//! 游戏模式：远控窗口在前台时，接管本机系统会抢走的按键，全部转给远端。
//!
//! 网页拿不到这些键：Win（弹开始菜单）、Alt 单按（窗口进入菜单模式，下一个键被吞掉，游戏里的 Alt 组合键就失灵）、
//! F10（同上）、Alt+Tab / Alt+Esc（切走本机窗口）、Alt+F4（把远控窗口关了，连接直接断）、Alt+空格（窗口菜单）、
//! Ctrl+Esc（开始菜单）、菜单键。用低级键盘钩子在系统处理之前拦下来，交给页面当普通按键发给远端
//! （页面的 `__sdKey`，见 web/app.js）。Ctrl+Alt+Del 是系统安全键，谁也拦不了，用标题栏的“组合键”发。
//!
//! 只在页面说“游戏模式”（`sdapp://keys-1`）且这个窗口在前台时生效；办公模式、切到别的窗口时一律放行。
//! 钩子装在界面主线程上（靠它的消息循环运转），回调里只做查表和转发，不会拖慢本机键盘。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
};

type Send = Box<dyn Fn(&'static str, bool) + std::marker::Send>;

/// 开着接管的远控窗口：窗口句柄 → 把按键交给它页面的回调
static WINS: Mutex<Vec<(isize, Send)>> = Mutex::new(Vec::new());
/// 钩子句柄（存成整数）；没有窗口要接管时卸掉
static HOOK: Mutex<Option<isize>> = Mutex::new(None);
/// 按下时被我们拦下的键：松开时也要拦（不然本机只看到松开，比如 Alt 松开会让窗口进菜单模式）
static TAKEN: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];

/// 打开 / 关闭某个窗口的接管。必须在界面主线程上调
pub fn set(hwnd: isize, on: bool, send: impl Fn(&'static str, bool) + std::marker::Send + 'static) {
    let mut wins = WINS.lock().unwrap();
    wins.retain(|w| w.0 != hwnd);
    if on {
        wins.push((hwnd, Box::new(send)));
    }
    let want = !wins.is_empty();
    drop(wins);
    let mut hook = HOOK.lock().unwrap();
    unsafe {
        if want && hook.is_none() {
            let inst = GetModuleHandleW(None).ok().map(|m| windows::Win32::Foundation::HINSTANCE(m.0));
            match SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc), inst, 0) {
                Ok(h) => {
                    *hook = Some(h.0 as isize);
                    log::info!("游戏模式：接管 Win、Alt、Alt+Tab 等系统按键");
                }
                Err(e) => log::warn!("游戏模式：装键盘钩子失败：{e}"),
            }
        } else if !want {
            if let Some(h) = hook.take() {
                let _ = UnhookWindowsHookEx(HHOOK(h as *mut _));
                log::info!("游戏模式结束：系统按键交还本机");
            }
        }
    }
}

/// 页面键盘事件里的 code 名（web/app.js 的 keyName 认这些）
fn code_of(vk: u32, alt: bool, ctrl: bool) -> Option<&'static str> {
    Some(match vk {
        0x5B => "MetaLeft",
        0x5C => "MetaRight",
        0x5D => "ContextMenu",
        0xA4 => "AltLeft",
        0xA5 => "AltRight",
        0x79 => "F10",
        0x09 if alt => "Tab",
        0x1B if alt || ctrl => "Escape",
        0x73 if alt => "F4",
        0x20 if alt => "Space",
        _ => return None,
    })
}

unsafe extern "system" fn proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(None, code, wp, lp);
    }
    let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
    let vk = k.vkCode as usize & 0xff;
    let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    // 模拟出来的按键（别的程序注入的）不管
    if k.flags.0 & 0x10 != 0 {
        return CallNextHookEx(None, code, wp, lp);
    }
    let fg = GetForegroundWindow().0 as isize;
    let Ok(wins) = WINS.try_lock() else { return CallNextHookEx(None, code, wp, lp) };
    let Some((_, send)) = wins.iter().find(|w| w.0 == fg) else {
        drop(wins);
        // 切到别的窗口了：之前拦下的键在本机看来还没按过，直接忘掉
        if !down {
            TAKEN[vk].store(false, Ordering::Relaxed);
        }
        return CallNextHookEx(None, code, wp, lp);
    };
    let alt = k.flags.0 & 0x20 != 0; // LLKHF_ALTDOWN
    let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
    let name = if down {
        code_of(vk as u32, alt, ctrl)
    } else if TAKEN[vk].load(Ordering::Relaxed) {
        // 松开：按下时拦过的才拦（Alt+Tab 先松 Alt 再松 Tab 时，Tab 的松开也要交给远端）
        code_of(vk as u32, true, true)
    } else {
        None
    };
    let Some(name) = name else {
        drop(wins);
        return CallNextHookEx(None, code, wp, lp);
    };
    TAKEN[vk].store(down, Ordering::Relaxed);
    send(name, down);
    LRESULT(1)
}
