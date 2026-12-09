//! Linux：装成 systemd 服务。root 装的是系统服务（开机就起，不用有人登录；组网要这个权限），
//! 普通用户装的是用户服务（只在这个用户的 systemd 实例里跑，要开机自启得另外 `loginctl enable-linger`）。
use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::process::Command;

const UNIT: &str = "superdesk.service";

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

fn unit_path() -> Result<PathBuf> {
    if is_root() {
        return Ok(PathBuf::from("/etc/systemd/system").join(UNIT));
    }
    Ok(dirs::config_dir().context("找不到用户配置目录")?.join("systemd/user").join(UNIT))
}

fn systemctl(args: &[&str]) -> Result<()> {
    let mut c = Command::new("systemctl");
    if !is_root() {
        c.arg("--user");
    }
    let out = c.args(args).output().context("运行 systemctl 失败（这个系统不是 systemd？那就自己用 --agent 参数常驻运行）")?;
    if !out.status.success() {
        bail!("systemctl {}：{}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// 单元文件的内容。路径里的空格、引号按 systemd 的规矩转义
pub fn unit_text(exe: &std::path::Path, root: bool) -> String {
    let exe = exe.display().to_string().replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "[Unit]\nDescription=SuperDesk 被控端（远程终端、文件、端口隧道、组网）\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Service]\nExecStart=\"{exe}\" --agent\nRestart=always\nRestartSec=5\n{}\n\
         [Install]\nWantedBy={}\n",
        // 系统服务以 root 跑：配置放在 /root/.config/SuperDesk Agent/，HOME 要明确给（有的系统服务环境里没有）
        if root { "Environment=HOME=/root\n" } else { "" },
        if root { "multi-user.target" } else { "default.target" },
    )
}

pub fn install() -> Result<()> {
    let exe = std::env::current_exe()?;
    let path = unit_path()?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, unit_text(&exe, is_root())).with_context(|| format!("写 {} 失败", path.display()))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT])?;
    // restart：已经在跑的（升级后重装）换成新程序
    systemctl(&["restart", UNIT])?;
    println!("已安装并启动：{}", path.display());
    if !is_root() {
        println!("这是当前用户的服务：退出登录后会停。要开机自启并一直运行：sudo loginctl enable-linger $USER（组网需要 root，用户服务里用不了）");
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let path = unit_path()?;
    let _ = systemctl(&["disable", "--now", UNIT]);
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    let _ = systemctl(&["daemon-reload"]);
    // 组网开放网段留下的转发规则、本程序打开的 IP 转发（进程停掉时不一定撤干净了）
    if is_root() {
        crate::mesh_linux::cleanup();
    }
    println!("已停止并移除：{}（设备码和设置还留在 {}）", path.display(), crate::config::path().parent().map(|p| p.display().to_string()).unwrap_or_default());
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn unit() {
        let t = super::unit_text(std::path::Path::new("/opt/super desk/superdesk"), true);
        assert!(t.contains("ExecStart=\"/opt/super desk/superdesk\" --agent\n"));
        assert!(t.contains("WantedBy=multi-user.target") && t.contains("Environment=HOME=/root"));
        assert!(super::unit_text(std::path::Path::new("/a"), false).contains("WantedBy=default.target"));
    }
}
