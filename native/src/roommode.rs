//! 会议室模式（会议大屏，docs/meeting-room.md）：这台电脑开机后直接进全屏的会议室页面（ui/v/room.html），
//! 不进普通主界面。开关记在当前登录用户名下（和主界面的深浅色一样：Windows 注册表 HKCU，其他系统放在配置旁边），
//! 不写进被控端的配置——Windows 上那份配置归服务进程管，改它要管理员权限。
//!
//! 会议室模式开着时屏幕常亮、系统不睡：Windows 在一条常驻线程上 SetThreadExecutionState；macOS 起一个 caffeinate 跟着本进程。
//! 只管“不自动熄屏、不自动睡眠”；系统设的锁屏、屏保策略（尤其公司电脑的组策略）这里改不了，见实测清单。
use std::sync::Mutex;

pub fn enabled() -> bool {
    #[cfg(windows)]
    {
        winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey("Software\\SuperDesk")
            .and_then(|k| k.get_value::<u32, _>("RoomMode"))
            .map(|v| v == 1)
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        std::fs::read_to_string(crate::config::path().with_file_name("room-mode")).map(|s| s.trim() == "1").unwrap_or(false)
    }
}

pub fn set_enabled(on: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        let (k, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).create_subkey("Software\\SuperDesk").map_err(|e| e.to_string())?;
        k.set_value("RoomMode", &(on as u32)).map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let p = crate::config::path().with_file_name("room-mode");
        if on {
            std::fs::write(p, "1").map_err(|e| e.to_string())
        } else {
            match std::fs::remove_file(p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            }
        }
    }
}

static AWAKE: Mutex<Option<Awake>> = Mutex::new(None);

struct Awake {
    #[cfg(windows)]
    stop: std::sync::mpsc::Sender<()>,
    #[cfg(target_os = "macos")]
    child: std::process::Child,
}

/// 屏幕常亮开关：重复开、重复关都没关系
pub fn keep_awake(on: bool) {
    let mut g = AWAKE.lock().unwrap();
    if !on {
        if let Some(a) = g.take() {
            drop_awake(a);
        }
        return;
    }
    if g.is_some() {
        return;
    }
    *g = start_awake();
}

#[cfg(windows)]
fn start_awake() -> Option<Awake> {
    use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    // 这个设置跟着调用它的线程：放在一条专门的线程上，线程活着就一直有效，关的时候让线程退出前清掉
    std::thread::Builder::new()
        .name("room-awake".into())
        .spawn(move || unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
            let _ = rx.recv();
            SetThreadExecutionState(ES_CONTINUOUS);
        })
        .ok()?;
    Some(Awake { stop: tx })
}
#[cfg(windows)]
fn drop_awake(a: Awake) {
    let _ = a.stop.send(());
}

#[cfg(target_os = "macos")]
fn start_awake() -> Option<Awake> {
    // -d 屏幕不熄，-i 系统不睡，-w 本进程退出时 caffeinate 跟着退出（程序崩了也不会一直顶着）
    let pid = std::process::id().to_string();
    match std::process::Command::new("/usr/bin/caffeinate").args(["-d", "-i", "-w", &pid]).spawn() {
        Ok(child) => Some(Awake { child }),
        Err(e) => {
            log::warn!("会议室模式：屏幕常亮没开成：{e}");
            None
        }
    }
}
#[cfg(target_os = "macos")]
fn drop_awake(mut a: Awake) {
    let _ = a.child.kill();
    let _ = a.child.wait();
}

#[cfg(not(any(windows, target_os = "macos")))]
fn start_awake() -> Option<Awake> {
    None
}
#[cfg(not(any(windows, target_os = "macos")))]
fn drop_awake(_: Awake) {}
