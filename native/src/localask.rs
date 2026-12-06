//! “问这台电脑前的人”的公共部分：远程终端、端口隧道、隐私屏的同意弹窗都走这里。
//!
//! 弹窗的问题在于：远控方本来就能操作这台电脑的鼠标键盘，自己点“同意”就绕过去了。所以弹窗期间：
//! 1. 暂停所有远控会话的键鼠（`pending()` 为真时输入线程丢掉远程事件，控制端收到提示）；
//! 2. Windows：弹窗不进采集画面（WDA_EXCLUDEFROMCAPTURE，Win10 2004 起），并用低级钩子吞掉一切“模拟输入”，
//!    弹窗只认真正的本机键鼠；
//! 3. 超时没人理就按拒绝处理（无人值守的电脑请用“同账号可直接…”那一档）。
use std::sync::atomic::{AtomicU32, Ordering};

static PENDING: AtomicU32 = AtomicU32::new(0);

/// 有没有正在等本机回答的弹窗
pub fn pending() -> bool {
    PENDING.load(Ordering::SeqCst) > 0
}

/// 持有期间算“正在等本机回答”
pub struct Guard;
impl Guard {
    pub fn new() -> Self {
        if PENDING.fetch_add(1, Ordering::SeqCst) == 0 {
            log::info!("弹出本机确认：期间暂停所有远程键鼠");
        }
        Guard
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if PENDING.fetch_sub(1, Ordering::SeqCst) == 1 {
            log::info!("本机确认结束：恢复远程键鼠");
        }
    }
}

/// 发给控制端的提示
pub fn notice() -> String {
    serde_json::json!({ "t": "notice", "text": "正在等待对方在本机确认，确认前远程键鼠暂停" }).to_string()
}

pub fn timeout_secs() -> u64 {
    std::env::var("SUPERDESK_CONSENT_TIMEOUT").ok().and_then(|v| v.parse().ok()).unwrap_or(60)
}

/// 问一个“允许 / 拒绝”的问题。同意返回 true；拒绝、超时、弹不出来都是 false
pub fn ask_yes_no(main: &str, text: &str) -> bool {
    match std::env::var("SUPERDESK_CONSENT").as_deref() {
        Ok("allow") | Ok("allow1") => return true,
        Ok("deny") => return false,
        _ => {}
    }
    let _g = Guard::new();
    #[cfg(target_os = "macos")]
    {
        let _ = main;
        let script = format!(
            r#"on run argv
set r to display dialog (item 1 of argv) with title "SuperDesk 安全确认" buttons {{"拒绝", "允许"}} default button "拒绝" cancel button "拒绝" with icon caution giving up after {}
if gave up of r then return "deny"
if button returned of r is "允许" then return "allow"
return "deny"
end run"#,
            timeout_secs()
        );
        let out = std::process::Command::new("osascript").arg("-e").arg(&script).arg(text).output();
        return matches!(out, Ok(o) if o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "allow");
    }
    #[cfg(windows)]
    {
        return win::ask_yes_no(main, text);
    }
    #[allow(unreachable_code)]
    {
        let _ = (main, text);
        false
    }
}

#[cfg(windows)]
pub mod win {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::core::{s, w, HRESULT, HSTRING, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::Win32::UI::Controls::{
        TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TASKDIALOG_NOTIFICATIONS, TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDM_CLICK_BUTTON, TDN_CREATED,
        TDN_TIMER, TD_WARNING_ICON,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, SendMessageW, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowPos, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, HWND_TOPMOST,
        IDCANCEL, KBDLLHOOKSTRUCT, MSLLHOOKSTRUCT, SWP_NOMOVE, SWP_NOSIZE, WH_KEYBOARD_LL, WH_MOUSE_LL, WINDOW_DISPLAY_AFFINITY,
    };

    /// 弹窗建好后调：置顶、抢前台、不进采集画面（Win10 2004 以下系统不认，失败也照常弹）
    pub fn protect(hwnd: HWND) {
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(0x11));
        }
    }

    unsafe extern "system" fn kb(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if code >= 0 && ((*(lp.0 as *const KBDLLHOOKSTRUCT)).flags.0 & 0x10) != 0 {
            return LRESULT(1); // LLKHF_INJECTED：模拟出来的按键，不认
        }
        CallNextHookEx(None, code, wp, lp)
    }
    unsafe extern "system" fn mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if code >= 0 && ((*(lp.0 as *const MSLLHOOKSTRUCT)).flags & 0x1) != 0 {
            return LRESULT(1); // LLMHF_INJECTED：模拟出来的鼠标，不认
        }
        CallNextHookEx(None, code, wp, lp)
    }

    /// 持有期间（在弹窗所在线程上）吞掉所有模拟键鼠；钩子靠这个线程的消息循环（弹窗自己的）运转
    pub struct NoInjected(Option<HHOOK>, Option<HHOOK>);
    impl NoInjected {
        pub fn install() -> Self {
            unsafe {
                let h = GetModuleHandleW(None).ok().map(|m| windows::Win32::Foundation::HINSTANCE(m.0));
                let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb), h, 0).ok();
                let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), h, 0).ok();
                NoInjected(k, m)
            }
        }
    }
    impl Drop for NoInjected {
        fn drop(&mut self) {
            unsafe {
                if let Some(h) = self.0.take() {
                    let _ = UnhookWindowsHookEx(h);
                }
                if let Some(h) = self.1.take() {
                    let _ = UnhookWindowsHookEx(h);
                }
            }
        }
    }

    static TIMEOUT_MS: AtomicIsize = AtomicIsize::new(60_000);

    unsafe extern "system" fn callback(hwnd: HWND, msg: TASKDIALOG_NOTIFICATIONS, wparam: WPARAM, _l: LPARAM, _data: isize) -> HRESULT {
        if msg == TDN_CREATED {
            protect(hwnd);
        } else if msg == TDN_TIMER && wparam.0 as isize > TIMEOUT_MS.load(Ordering::Relaxed) {
            SendMessageW(hwnd, TDM_CLICK_BUTTON.0 as u32, Some(WPARAM(IDCANCEL.0 as usize)), Some(LPARAM(0)));
        }
        HRESULT(0)
    }

    pub fn ask_yes_no(main: &str, text: &str) -> bool {
        const ALLOW: i32 = 100;
        TIMEOUT_MS.store((super::timeout_secs() * 1000) as isize, Ordering::Relaxed);
        let title = HSTRING::from("SuperDesk 安全确认");
        let main = HSTRING::from(main);
        let content = HSTRING::from(text);
        let (allow, deny) = (HSTRING::from("允许"), HSTRING::from("拒绝"));
        unsafe {
            type TaskDialogFn = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut i32) -> HRESULT;
            let Some(func) = LoadLibraryW(w!("comctl32.dll")).ok().and_then(|m| GetProcAddress(m, s!("TaskDialogIndirect"))) else {
                log::warn!("弹不出确认框（取不到 TaskDialogIndirect），按拒绝处理");
                return false;
            };
            let func: TaskDialogFn = std::mem::transmute(func);
            let buttons = [
                TASKDIALOG_BUTTON { nButtonID: ALLOW, pszButtonText: PCWSTR(allow.as_ptr()) },
                TASKDIALOG_BUTTON { nButtonID: IDCANCEL.0, pszButtonText: PCWSTR(deny.as_ptr()) },
            ];
            let mut cfg = TASKDIALOGCONFIG { cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32, ..Default::default() };
            cfg.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER;
            cfg.pszWindowTitle = PCWSTR(title.as_ptr());
            cfg.Anonymous1.pszMainIcon = TD_WARNING_ICON;
            cfg.pszMainInstruction = PCWSTR(main.as_ptr());
            cfg.pszContent = PCWSTR(content.as_ptr());
            cfg.cButtons = buttons.len() as u32;
            cfg.pButtons = buttons.as_ptr();
            cfg.nDefaultButton = IDCANCEL.0;
            cfg.pfCallback = Some(callback);
            let _hooks = NoInjected::install();
            let mut button = 0i32;
            func(&cfg, &mut button, std::ptr::null_mut(), std::ptr::null_mut()).is_ok() && button == ALLOW
        }
    }
}
