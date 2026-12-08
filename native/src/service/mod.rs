//! 常驻运行：macOS 用登录后自启的 LaunchAgent，Windows 用 SYSTEM 服务 + 会话内工作进程，Linux 用 systemd 服务
use anyhow::Result;

#[cfg(target_os = "macos")]
pub mod mac;
#[cfg(windows)]
pub mod win;
#[cfg(target_os = "linux")]
pub mod linux;

/// 安装为开机 / 登录自启并立即启动
#[cfg_attr(windows, allow(dead_code))]
pub fn install() -> Result<()> {
    #[cfg(target_os = "macos")]
    return mac::install();
    #[cfg(windows)]
    return win::install_service(&std::env::current_exe()?);
    #[cfg(target_os = "linux")]
    return linux::install();
    #[allow(unreachable_code)]
    Err(anyhow::anyhow!("当前平台暂不支持安装为服务"))
}

/// 停止并移除自启
#[cfg_attr(windows, allow(dead_code))]
pub fn uninstall() -> Result<()> {
    #[cfg(target_os = "macos")]
    return mac::uninstall();
    #[cfg(windows)]
    return win::uninstall();
    #[cfg(target_os = "linux")]
    return linux::uninstall();
    #[allow(unreachable_code)]
    Err(anyhow::anyhow!("当前平台暂不支持安装为服务"))
}

/// 单实例锁：同一台机器上两个被控端用同一个设备码会互相顶掉线。持有返回值期间锁有效
pub fn single_instance() -> Option<std::fs::File> {
    let path = crate::config::path().with_file_name("agent.lock");
    let _ = std::fs::create_dir_all(path.parent()?);
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path).ok()?;
    f.try_lock().ok()?;
    Some(f)
}
