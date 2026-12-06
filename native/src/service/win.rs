//! Windows 服务：以 SYSTEM 身份开机自启，把工作进程拉起到当前活动会话里。
//!
//! 为什么要这样：服务本身运行在没有桌面的 0 号会话，采不到屏幕；而普通用户身份的进程进不了
//! UAC 弹窗、锁屏、登录界面所在的“安全桌面”。所以由服务用自己的 SYSTEM 令牌、把会话号改成
//! 当前活动会话，在那里启动工作进程——它既在用户的会话里，又有进入安全桌面的权限。
use anyhow::{bail, Context, Result};
use std::ffi::{c_void, OsString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId, TOKEN_ALL_ACCESS,
};
use windows::Win32::System::RemoteDesktop::{
    WTSActive, WTSEnumerateSessionsW, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTS_SESSION_INFOW,
};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
    PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode, ServiceInfo,
    ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

const NAME: &str = "SuperDeskAgent";
const DISPLAY: &str = "SuperDesk Agent";

// ---------------- 安装 / 卸载 ----------------

fn remove_existing(manager: &ServiceManager) {
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    if let Ok(svc) = manager.open_service(NAME, access) {
        let _ = svc.stop();
        // 等它停下来再删，否则会停留在“标记为删除”状态
        for _ in 0..50 {
            if svc.query_status().map(|s| s.current_state == ServiceState::Stopped).unwrap_or(true) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = svc.delete();
        drop(svc);
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// 注册并启动服务，`exe` 是服务要运行的程序
pub fn install_service(exe: &std::path::Path) -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)
        .context("打开服务管理器失败（需要以管理员身份运行）")?;
    remove_existing(&manager);
    let info = ServiceInfo {
        name: OsString::from(NAME),
        display_name: OsString::from(DISPLAY),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.to_path_buf(),
        launch_arguments: vec![OsString::from("--service")],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let svc = manager
        .create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)
        .context("创建服务失败")?;
    let _ = svc.set_description("SuperDesk 远程桌面被控端：开机自启，支持锁屏、登录界面和 UAC 弹窗下的远程控制");
    svc.start::<&str>(&[]).context("启动服务失败")?;
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .context("打开服务管理器失败（需要以管理员身份运行）")?;
    remove_existing(&manager);
    Ok(())
}

/// 重启服务（改了配置、换了程序之后）
pub fn restart() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).context("打开服务管理器失败")?;
    let svc = manager.open_service(NAME, ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::START).context("服务还没安装")?;
    let _ = svc.stop();
    for _ in 0..100 {
        if svc.query_status().map(|s| s.current_state == ServiceState::Stopped).unwrap_or(true) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    svc.start::<&str>(&[]).context("启动服务失败")?;
    Ok(())
}

// ---------------- 服务主体 ----------------

define_windows_service!(ffi_service_main, service_main);

pub fn run_service() -> Result<()> {
    service_dispatcher::start(NAME, ffi_service_main).context("不是由服务管理器启动的")?;
    Ok(())
}

fn service_main(_args: Vec<OsString>) {
    if let Err(e) = run() {
        log::error!("服务异常退出：{e:#}");
    }
}

fn run() -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let handle = service_control_handler::register(NAME, move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            stop2.store(true, Ordering::Relaxed);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;
    let status = |state: ServiceState, accept: ServiceControlAccept| ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    };
    handle.set_service_status(status(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN))?;
    log::info!("服务已启动，版本 {}", crate::update::VERSION);
    // 升级由服务来做：它有权限改写 Program Files 下的程序
    crate::update::spawn_checker(|| {
        // 工作进程借同内网的桥上线时，升级包也经桥下载
        let via = crate::status::read()["effective"].as_str().unwrap_or_default().to_string();
        if !via.is_empty() {
            return via;
        }
        crate::config::load_at(&crate::config::system_path()).map(|c| c.server).unwrap_or_default()
    });

    let mut worker: Option<(HANDLE, u32)> = None;
    let mut last_spawn = Instant::now() - Duration::from_secs(60);
    // 活动会话看起来换了的时刻：要持续 3 秒以上才换工作进程。切换期间（锁屏、显卡驱动重置、远程桌面连上断开的一瞬间）
    // 查到的活动会话会短暂变成别的或者“没有”（0xFFFFFFFF），立刻换会把正在远控的工作进程杀掉、会话断开重连
    let mut changed_at: Option<(u32, Instant)> = None;
    while !stop.load(Ordering::Relaxed) {
        let session = active_session();
        // 工作进程退出了，或者活动会话换了（注销、切换用户、远程桌面登录）：换一个
        let stale = match worker {
            Some((h, sid)) => {
                let exited = unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0;
                let moved = if sid == session {
                    if let Some((to, at)) = changed_at.take() {
                        log::info!("活动会话短暂变成 {to:#x} 又回到 {sid}（{} 毫秒），工作进程不动", at.elapsed().as_millis());
                    }
                    false
                } else {
                    match changed_at {
                        Some((to, at)) if to == session => session != u32::MAX && at.elapsed() >= Duration::from_secs(3),
                        _ => {
                            changed_at = Some((session, Instant::now()));
                            false
                        }
                    }
                };
                exited || moved
            }
            None => true,
        };
        if stale {
            if let Some((h, sid)) = worker.take() {
                if unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0 {
                    // 它自己退出的（崩溃、被杀、用户注销）：记下退出码，新的工作进程启动后连同上次的日志尾部一起报给服务器
                    let mut code = 0u32;
                    let _ = unsafe { GetExitCodeProcess(h, &mut code) };
                    log::warn!("会话 {sid} 的工作进程自己退出了，退出码 {code:#x}");
                    crate::flight::note_worker_exit(code);
                } else {
                    // 活动会话换了，是我们主动停它：不算非正常退出。原因记下来，新的工作进程启动后报给服务器
                    crate::flight::clear_run_marker();
                    let why = format!("活动会话从 {sid} 换成了 {session}（控制台会话 {:#x}）", unsafe { WTSGetActiveConsoleSessionId() });
                    crate::flight::note_worker_stop(&why);
                    log::info!("会话 {sid} 的工作进程已结束：{why}");
                }
                kill(h);
                changed_at = None;
            }
            // 工作进程反复秒退时别空转：两次拉起至少间隔 3 秒
            if session != u32::MAX && last_spawn.elapsed() > Duration::from_secs(3) {
                last_spawn = Instant::now();
                match unsafe { spawn_worker(session) } {
                    Ok(h) => {
                        log::info!("已在会话 {session} 拉起工作进程");
                        worker = Some((h, session));
                    }
                    Err(e) => log::warn!("在会话 {session} 拉起工作进程失败：{e:#}"),
                }
            }
        }
        // 每 0.2 秒看一眼有没有人请求发 Ctrl+Alt+Del（这个只能由服务来发），凑满 1 秒再回去查工作进程
        for _ in 0..5 {
            crate::winutil::serve_sas_requests();
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    if let Some((h, _)) = worker.take() {
        // 服务停止（升级、重启、关机）：主动停工作进程，不算它非正常退出
        crate::flight::clear_run_marker();
        crate::flight::note_worker_stop("服务停止（升级、重启、关机或被手动停止）");
        kill(h);
    }
    handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty()))?;
    log::info!("服务已停止");
    Ok(())
}

fn kill(h: HANDLE) {
    unsafe {
        let _ = TerminateProcess(h, 0);
        let _ = CloseHandle(h);
    }
}

/// 当前有人在用的会话：优先物理控制台，其次是活动的远程桌面会话；没人登录时是登录界面所在的控制台会话
fn active_session() -> u32 {
    unsafe {
        let console = WTSGetActiveConsoleSessionId();
        let mut list: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count = 0u32;
        let mut found = None;
        if WTSEnumerateSessionsW(None, 0, 1, &mut list, &mut count).is_ok() && !list.is_null() {
            for s in std::slice::from_raw_parts(list, count as usize) {
                if s.State == WTSActive && (found.is_none() || s.SessionId == console) {
                    found = Some(s.SessionId);
                }
            }
            WTSFreeMemory(list as *mut c_void);
        }
        found.unwrap_or(console)
    }
}

/// 用服务自己的 SYSTEM 令牌、把会话号改成目标会话，在那里启动 `本程序 --worker`
unsafe fn spawn_worker(session: u32) -> Result<HANDLE> {
    let exe = std::env::current_exe()?;
    let mut token = HANDLE::default();
    OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut token)?;
    let mut dup = HANDLE::default();
    let r = DuplicateTokenEx(token, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut dup);
    let _ = CloseHandle(token);
    r?;
    if let Err(e) = SetTokenInformation(dup, TokenSessionId, &session as *const u32 as *const c_void, 4) {
        let _ = CloseHandle(dup);
        bail!("设置令牌会话号失败：{e}");
    }
    let mut cmd: Vec<u16> = format!("\"{}\" --worker", exe.display()).encode_utf16().chain(std::iter::once(0)).collect();
    let mut desktop: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let r = CreateProcessAsUserW(
        Some(dup),
        None,
        Some(PWSTR(cmd.as_mut_ptr())),
        None,
        None,
        false,
        CREATE_NO_WINDOW,
        None,
        None,
        &si,
        &mut pi,
    );
    let _ = CloseHandle(dup);
    r.context("CreateProcessAsUser 失败")?;
    let _ = CloseHandle(pi.hThread);
    Ok(pi.hProcess)
}
