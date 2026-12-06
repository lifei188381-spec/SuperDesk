//! 锁定这台电脑的屏幕（被控端“连接时锁屏 / 断开后锁屏”用）。
//! - Windows：LockWorkStation（和 Win+L 一样）。
//! - macOS：系统私有的 login.framework 里的 SACLockScreenImmediate（“控制中心 → 锁定屏幕”用的就是它）；
//!   找不到这个函数时退回让显示器立刻睡眠（设了“睡眠后立即要求密码”时等同锁屏）。

/// 锁屏，返回是否成功发出
pub fn lock() -> bool {
    #[cfg(windows)]
    {
        crate::winutil::lock_workstation()
    }
    #[cfg(target_os = "macos")]
    {
        mac_lock()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

#[cfg(target_os = "macos")]
fn mac_lock() -> bool {
    use std::ffi::{c_char, c_void, CString};
    extern "C" {
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    let path = CString::new("/System/Library/PrivateFrameworks/login.framework/Versions/Current/login").unwrap();
    let name = CString::new("SACLockScreenImmediate").unwrap();
    unsafe {
        let h = dlopen(path.as_ptr(), 1); // RTLD_LAZY
        if !h.is_null() {
            let f = dlsym(h, name.as_ptr());
            if !f.is_null() {
                let f: extern "C" fn() -> i32 = std::mem::transmute(f);
                let r = f();
                log::info!("已锁屏（SACLockScreenImmediate 返回 {r}）");
                return true;
            }
        }
    }
    log::warn!("没找到系统的锁屏接口，改为让显示器立即睡眠");
    std::process::Command::new("pmset").arg("displaysleepnow").status().map(|s| s.success()).unwrap_or(false)
}

/// 自测：只检查锁屏接口在不在，不真的锁（--screenlock-check）
pub fn available() -> bool {
    #[cfg(target_os = "macos")]
    unsafe {
        use std::ffi::{c_char, c_void, CString};
        extern "C" {
            fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
            fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
        }
        let path = CString::new("/System/Library/PrivateFrameworks/login.framework/Versions/Current/login").unwrap();
        let name = CString::new("SACLockScreenImmediate").unwrap();
        let h = dlopen(path.as_ptr(), 1);
        return !h.is_null() && !dlsym(h, name.as_ptr()).is_null();
    }
    #[cfg(not(target_os = "macos"))]
    cfg!(windows)
}
