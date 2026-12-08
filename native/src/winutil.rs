//! Windows 小工具：判断是否以 SYSTEM 身份运行、让线程跟随“当前输入桌面”
use std::cell::Cell;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS,
    DESKTOP_CONTROL_FLAGS, HDESK, UOI_NAME,
};

/// 是否以 SYSTEM 账户运行（服务及其拉起的工作进程）
pub fn is_system() -> bool {
    std::env::var("USERPROFILE").map(|p| p.to_lowercase().contains("systemprofile")).unwrap_or(false)
        || std::env::var("USERNAME").map(|u| u.ends_with('$')).unwrap_or(false)
}

thread_local! {
    static CURRENT: Cell<Option<isize>> = const { Cell::new(None) };
}

/// 把当前线程挂到“当前输入桌面”上。
/// Windows 在 UAC 弹窗、锁屏、登录界面时会切到另一个安全桌面，采集和键鼠注入的线程必须跟过去才能继续工作；
/// 只有 SYSTEM 身份才进得了安全桌面，普通用户身份调用会失败（此时留在原桌面即可）。
pub fn attach_input_desktop() -> bool {
    const GENERIC_ALL: u32 = 0x1000_0000;
    unsafe {
        let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL)) else {
            return false;
        };
        if SetThreadDesktop(desk).is_err() {
            let _ = CloseDesktop(desk);
            return false;
        }
        // 关掉上一次打开的桌面句柄，避免泄漏
        if let Some(old) = CURRENT.with(|c| c.replace(Some(desk.0 as isize))) {
            let _ = CloseDesktop(HDESK(old as *mut _));
        }
        true
    }
}

/// 当前输入桌面的名字：平时是 "Default"，UAC 弹窗 / 锁屏 / 登录界面是 "Winlogon"。
/// 普通用户身份在安全桌面出现时打不开它，返回 None。
pub fn input_desktop_name() -> Option<String> {
    const READ: u32 = 0x0001; // DESKTOP_READOBJECTS
    unsafe {
        let desk = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(READ)).ok()?;
        let mut buf = [0u16; 128];
        let mut need = 0u32;
        let ok = GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr() as *mut _),
            (buf.len() * 2) as u32,
            Some(&mut need),
        )
        .is_ok();
        let _ = CloseDesktop(desk);
        if !ok {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// 发出“安全注意序列”，也就是真正的 Ctrl+Alt+Del（锁屏 / 登录界面上“按 Ctrl+Alt+Delete 登录”要的就是它）。
///
/// 这个组合键系统不接受模拟按键：用普通的按键注入发出去，系统直接无视。唯一的办法是调系统的 SendSAS，
/// 并且要求：调用者是 SYSTEM 身份（被控端由系统服务拉起时就是），而且系统策略
/// “SoftwareSASGeneration”允许服务发起。这个策略默认是不允许的，所以这里在发送前临时打开，
/// 发完半秒后恢复成原来的值（原来没有这一项就删掉），不留下改动。
pub fn send_sas() -> bool {
    // 交给系统服务去发：系统明确只认“服务”发起的这个组合键。0.12.12 是在工作进程里直接调的
    // （它虽然也是 SYSTEM 身份，但跑在用户会话里，不算服务），实测发不出去。
    // 这里留个记号文件，服务每 0.2 秒看一眼，看到就发
    if is_system() {
        return match std::fs::write(sas_trigger(), b"1") {
            Ok(()) => {
                log::warn!("已请系统服务发出 Ctrl+Alt+Del");
                true
            }
            Err(e) => {
                log::warn!("发不了 Ctrl+Alt+Del：留不了记号（{e}）");
                false
            }
        };
    }
    log::warn!("发不了 Ctrl+Alt+Del：被控端不是由系统服务拉起的");
    false
}

fn sas_trigger() -> std::path::PathBuf {
    crate::config::system_path().with_file_name("sas-now")
}

/// 系统服务的主循环里调：有人请求发 Ctrl+Alt+Del 就发
pub fn serve_sas_requests() {
    if sas_trigger().exists() {
        let _ = std::fs::remove_file(sas_trigger());
        let ok = send_sas_now();
        log::info!("收到发 Ctrl+Alt+Del 的请求，结果：{}", if ok { "已发出" } else { "失败" });
    }
}

/// 锁定这台电脑（相当于 Win+L；这个组合键系统同样不接受模拟按键）
pub fn lock_workstation() -> bool {
    let ok = unsafe { windows::Win32::System::Shutdown::LockWorkStation() }.is_ok();
    if !ok {
        log::warn!("锁屏失败");
    }
    ok
}

/// 真正去发（要在系统服务进程里调）
fn send_sas_now() -> bool {
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use winreg::enums::HKEY_LOCAL_MACHINE;
    const PATH: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
    const NAME: &str = "SoftwareSASGeneration";
    let key = match winreg::RegKey::predef(HKEY_LOCAL_MACHINE).create_subkey(PATH) {
        Ok((k, _)) => k,
        Err(e) => {
            log::warn!("发不了 Ctrl+Alt+Del：打不开系统策略（{e}）");
            return false;
        }
    };
    let old: Option<u32> = key.get_value(NAME).ok();
    // 1 = 允许服务发起，3 = 服务和辅助功能程序都允许
    let changed = !matches!(old, Some(1) | Some(3));
    if changed {
        if let Err(e) = key.set_value(NAME, &1u32) {
            log::warn!("发不了 Ctrl+Alt+Del：改不了系统策略（{e}）");
            return false;
        }
    }
    let sent = unsafe {
        match LoadLibraryW(w!("sas.dll")).ok().and_then(|m| GetProcAddress(m, s!("SendSAS"))) {
            Some(f) => {
                let f: unsafe extern "system" fn(i32) = std::mem::transmute(f);
                f(0); // 0 = 以服务的身份发起
                true
            }
            None => {
                log::warn!("发不了 Ctrl+Alt+Del：这个系统没有 sas.dll");
                false
            }
        }
    };
    if changed {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let _ = match old {
                Some(v) => key.set_value(NAME, &v),
                None => key.delete_value(NAME),
            };
        });
    }
    if sent {
        log::info!("已发出 Ctrl+Alt+Del");
    }
    sent
}

/// 用系统默认的浏览器打开一个网址。打不开返回 false
pub fn open_url(url: &str) -> bool {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (op, target) = (HSTRING::from("open"), HSTRING::from(url));
    // 返回值大于 32 表示成功
    let r = unsafe { ShellExecuteW(None, PCWSTR(op.as_ptr()), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    r.0 as usize > 32
}
