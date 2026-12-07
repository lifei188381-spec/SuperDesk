//! macOS：登录后自动启动的 LaunchAgent。
//! 必须跑在用户的图形会话里（录屏和键鼠权限都是按用户会话授予的），所以用 LaunchAgent 而不是 root 守护进程。
use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::process::Command;

const LABEL: &str = "local.superdesk.agent";

fn home() -> Result<PathBuf> {
    dirs::home_dir().context("找不到用户主目录")
}
fn plist_path() -> Result<PathBuf> {
    Ok(home()?.join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
}
fn uid() -> Result<String> {
    let out = Command::new("id").arg("-u").output()?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// 包内后台组件的相对位置：SuperDesk.app/Contents/Helpers/SuperDesk Agent.app/Contents/MacOS/superdesk-agent
const HELPER: &str = "Contents/Helpers/SuperDesk Agent.app/Contents/MacOS/superdesk-agent";

/// 被控端实际要运行的程序。
/// 被控端不能直接用应用包的主程序跑：它一旦开始采集屏幕，macOS 就把整个 SuperDesk.app 登记成“已在运行”，
/// 之后双击图标只会去激活这个没有窗口的后台进程，界面就打不开了。所以被控端放在包内一个独立的后台组件里
/// （自己的包标识、不进程序坞），系统把它和界面当成两个程序。
pub fn agent_program() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    // 从主程序启动：…/SuperDesk.app/Contents/MacOS/SuperDesk
    if let Some(app) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
        let helper = app.join(HELPER);
        if helper.exists() {
            return Ok(helper);
        }
    }
    Ok(exe)
}

/// 当前进程是不是应用包的主程序、且包里带着后台组件（旧版自启项拉起的就是这种情况）
pub fn should_hand_over() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let helper = agent_program().ok()?;
    (helper != exe).then_some(helper)
}

/// 只改写自启项文件、不重新加载：给“旧自启项拉起了主程序”的情况用，下次登录起就直接启动后台组件
pub fn rewrite_plist() -> Result<()> {
    std::fs::write(plist_path()?, plist_body()?)?;
    Ok(())
}

fn plist_body() -> Result<String> {
    let exe = agent_program()?;
    let log_dir = home()?.join("Library/Logs/SuperDesk");
    std::fs::create_dir_all(&log_dir)?;
    let log = log_dir.join("agent.log");
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>--agent</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict></plist>
"#,
        exe = xml(&exe.to_string_lossy()),
        log = xml(&log.to_string_lossy()),
    );
    Ok(body)
}

pub fn install() -> Result<()> {
    let log = home()?.join("Library/Logs/SuperDesk/agent.log");
    let body = plist_body()?;
    let plist = plist_path()?;
    std::fs::create_dir_all(plist.parent().unwrap())?;
    std::fs::write(&plist, body).with_context(|| format!("写入 {} 失败", plist.display()))?;

    let domain = format!("gui/{}", uid()?);
    // 已经装过就先卸掉再装，保证用的是最新的程序路径
    let _ = Command::new("launchctl").args(["bootout", &format!("{domain}/{LABEL}")]).output();
    // 卸载是异步的，旧的还没走干净时加载会报 “Input/output error”，所以等一下并重试几次
    let mut last = String::new();
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let out = Command::new("launchctl").args(["bootstrap", &domain]).arg(&plist).output()?;
        if out.status.success() {
            last.clear();
            break;
        }
        last = String::from_utf8_lossy(&out.stderr).trim().to_string();
    }
    if !last.is_empty() {
        bail!("launchctl 加载失败：{last}");
    }
    // 加载了不等于启动了：用户的 gui 域处在“只按需启动”（on-demand-only）状态时，launchd 不理 RunAtLoad / KeepAlive，
    // 只记一句 “pending spawn”。实测锁屏远控后会进这种状态、一直不出来。显式 kickstart 不受它影响
    let out = Command::new("launchctl").args(["kickstart", &format!("{domain}/{LABEL}")]).output()?;
    if !out.status.success() {
        bail!("启动被控端失败：{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    println!("已安装为登录自启：{}", plist.display());
    println!("日志：{}", log.display());
    Ok(())
}

/// 登录自启项当前指向的程序路径（没装返回 None）
pub fn installed_program() -> Option<String> {
    let text = std::fs::read_to_string(plist_path().ok()?).ok()?;
    let rest = text.split("<key>ProgramArguments</key><array><string>").nth(1)?;
    Some(rest.split("</string>").next()?.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">"))
}

/// 被控端自己重启自己（升级换好程序之后）：请 launchd 杀掉当前这一份、马上用新程序起一份。
/// 不能靠“非零码退出、等 KeepAlive 拉起”：gui 域处在 on-demand-only 状态时 launchd 不会拉（0.12.87 升级时实测停在那里一个小时）。
/// 返回就说明请求没成功，调用方再退回老办法
pub fn kickstart_self() -> Result<()> {
    let out = Command::new("launchctl").args(["kickstart", "-k", &format!("gui/{}/{LABEL}", uid()?)]).output()?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    // launchd 正在发 SIGTERM 过来，等着被结束
    std::thread::sleep(std::time::Duration::from_secs(10));
    bail!("launchd 没有结束本进程")
}

/// 重启被控端（改了设置之后）
pub fn restart() -> Result<()> {
    // 主动重启（被控端会被直接杀掉）：先拿掉它的运行标记，免得下次启动当成“非正常退出”上报
    crate::flight::clear_run_marker();
    let out = Command::new("launchctl").args(["kickstart", "-k", &format!("gui/{}/{LABEL}", uid()?)]).output()?;
    if !out.status.success() {
        bail!("重启被控端失败：{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let _ = Command::new("launchctl").args(["bootout", &format!("gui/{}/{LABEL}", uid()?)]).output();
    let plist = plist_path()?;
    if plist.exists() {
        std::fs::remove_file(&plist)?;
    }
    println!("已移除登录自启");
    Ok(())
}
