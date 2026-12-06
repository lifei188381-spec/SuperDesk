//! macOS 权限：录屏（ScreenCaptureKit）和辅助功能（键鼠注入）。
//! 启动时检查，缺哪个就弹系统提示，同时把本程序加进“隐私与安全性”对应的列表里。
#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        static kAXTrustedCheckOptionPrompt: *const c_void;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: *const c_void;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }

    /// 直接打开“隐私与安全性”里对应的那一页，用户只需拨开关（macOS 不允许程序自己授权）
    fn open_pane(anchor: &str) {
        let _ = std::process::Command::new("open")
            .arg(format!("x-apple.systempreferences:com.apple.preference.security?{anchor}"))
            .spawn();
    }

    /// 只查询、不弹窗：(录屏, 辅助功能)
    pub fn status() -> (bool, bool) {
        unsafe { (CGPreflightScreenCaptureAccess(), AXIsProcessTrustedWithOptions(std::ptr::null())) }
    }

    /// 界面上点“去授权”：让系统把 SuperDesk 加进对应列表（已在列表里则不会重复弹），并打开那一页
    pub fn request(kind: &str) {
        unsafe {
            match kind {
                "screen" => {
                    if !CGPreflightScreenCaptureAccess() {
                        CGRequestScreenCaptureAccess();
                    }
                    open_pane("Privacy_ScreenCapture");
                }
                "access" => {
                    let keys = [kAXTrustedCheckOptionPrompt];
                    let values = [kCFBooleanTrue];
                    let opts = CFDictionaryCreate(
                        std::ptr::null(),
                        keys.as_ptr(),
                        values.as_ptr(),
                        1,
                        &kCFTypeDictionaryKeyCallBacks as *const c_void,
                        &kCFTypeDictionaryValueCallBacks as *const c_void,
                    );
                    let trusted = AXIsProcessTrustedWithOptions(opts);
                    CFRelease(opts);
                    if !trusted {
                        open_pane("Privacy_Accessibility");
                    }
                }
                "localnet" => open_pane("Privacy_LocalNetwork"),
                _ => {}
            }
        }
    }

    pub fn check_and_request() {
        unsafe {
            let mut need_screen = false;
            if CGPreflightScreenCaptureAccess() {
                log::info!("录屏权限：已授权");
            } else {
                // 这一调用会把本程序加进“录屏与系统录音”列表
                CGRequestScreenCaptureAccess();
                need_screen = true;
                log::warn!("录屏权限：未授权。已把 SuperDesk 加进“录屏与系统录音”列表，打开开关后重启它");
            }
            let keys = [kAXTrustedCheckOptionPrompt];
            let values = [kCFBooleanTrue];
            let opts = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const c_void,
            );
            let trusted = AXIsProcessTrustedWithOptions(opts);
            CFRelease(opts);
            if trusted {
                log::info!("辅助功能权限：已授权");
            } else {
                log::warn!("辅助功能权限：未授权。已把 SuperDesk 加进“辅助功能”列表，打开开关即可");
                open_pane("Privacy_Accessibility");
            }
            // 两个都缺时先开辅助功能页，录屏页随后打开，停留在最上层
            if need_screen {
                std::thread::sleep(std::time::Duration::from_millis(if trusted { 0 } else { 800 }));
                open_pane("Privacy_ScreenCapture");
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::{check_and_request, request, status};

#[cfg(not(target_os = "macos"))]
pub fn check_and_request() {}
