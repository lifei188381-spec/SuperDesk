//! 端口隧道的授权，按统一权限（见 perm.rs）：
//!   设置里开着：同账号的人直接用；非同账号的人要坐在这台电脑前的人点同意（弹窗列出风险，
//!               同意后在选定的时长内有效，默认 2 小时，到期自动断开所有隧道）
//!   关了：一律拒绝
use crate::config::Config;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_MINUTES: u64 = 120;
const CHOICES: &[(u64, &str)] = &[(30, "30 分钟"), (120, "2 小时"), (480, "8 小时"), (1440, "24 小时")];

/// 当前授权的到期时刻（Unix 秒）。同时存一份在配置目录下的 tunnel-grant 文件里：
/// 被控端重启（比如自动升级）后授权继续有效，不用对方再点一次同意。
/// 以前只放在内存里，每升级一次授权就丢一次，正在用的隧道全部断掉、还要等人去点
static GRANT: Mutex<Option<u64>> = Mutex::new(None);
/// 启动后有没有从文件里读过；给哪个到期时刻上过定时器
static LOADED: Mutex<bool> = Mutex::new(false);
static ARMED: Mutex<u64> = Mutex::new(0);

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn grant_file() -> std::path::PathBuf {
    crate::config::path().with_file_name("tunnel-grant")
}

/// 给这次授权上一个到期定时器：到点撤销授权、掐断所有还在跑的隧道。之后再有人要用，重新弹窗
fn arm_expiry(unix: u64) {
    {
        let mut a = ARMED.lock().unwrap();
        if *a == unix {
            return;
        }
        *a = unix;
    }
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(unix.saturating_sub(now_unix()))).await;
        let mut g = GRANT.lock().unwrap();
        if *g == Some(unix) {
            *g = None;
            drop(g);
            let _ = std::fs::remove_file(grant_file());
            let n = ACTIVE.lock().unwrap().drain(..).map(|h| h.abort()).count();
            log::info!("隧道授权到期，已断开 {n} 条隧道通道");
        }
    });
}
/// 正在运行的隧道会话：授权到期时全部掐断
static ACTIVE: Mutex<Vec<tokio::task::AbortHandle>> = Mutex::new(Vec::new());
/// 同一时间只弹一个询问框
static ASKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub enum Decision {
    /// 允许。Some(到期的 Unix 时间) 表示限时授权，None 表示这台机器设置了免同意
    Allow(Option<u64>),
    Deny(&'static str),
}

/// 开没开：on / off
pub fn policy(cfg: &Config) -> &'static str {
    crate::perm::word(crate::perm::tunnel_on(cfg))
}

fn valid_grant() -> Option<u64> {
    let mut g = GRANT.lock().unwrap();
    let mut loaded = LOADED.lock().unwrap();
    if !*loaded {
        *loaded = true;
        // 重启后第一次问：看看上次的授权还在不在有效期内（最长也就 24 小时，超出这个范围的当作无效）
        if let Some(unix) = std::fs::read_to_string(grant_file()).ok().and_then(|t| t.trim().parse::<u64>().ok()) {
            if unix > now_unix() && unix <= now_unix() + 24 * 3600 + 60 {
                log::info!("沿用重启前的隧道授权，还剩 {} 分钟", (unix - now_unix()) / 60);
                *g = Some(unix);
            } else {
                let _ = std::fs::remove_file(grant_file());
            }
        }
    }
    g.filter(|unix| *unix > now_unix())
}

/// 是否需要弹窗（调用方据此先告诉控制端“正在等对方同意”）
pub fn needs_prompt(cfg: &Config, guest: bool) -> bool {
    crate::perm::gate(crate::perm::tunnel_on(cfg), guest) == crate::perm::Gate::Ask && valid_grant().is_none()
}

/// 隧道会话开始前调用。guest：不是同账号。可能会弹窗并等待最多一分钟
pub async fn check(cfg: &Config, from: &str, guest: bool) -> Decision {
    match crate::perm::gate(crate::perm::tunnel_on(cfg), guest) {
        crate::perm::Gate::Allow => return Decision::Allow(None),
        crate::perm::Gate::Deny => return Decision::Deny("对方的电脑关闭了端口隧道"),
        crate::perm::Gate::Ask => {}
    }
    let _one = ASKING.lock().await;
    if let Some(until) = valid_grant() {
        arm_expiry(until);
        return Decision::Allow(Some(until));
    }
    let (from, name) = (from.to_string(), cfg.name.clone());
    let minutes = tokio::task::spawn_blocking(move || ask(&from, &name)).await.ok().flatten();
    let Some(minutes) = minutes else {
        log::info!("隧道授权：被拒绝或无人应答");
        return Decision::Deny("对方拒绝了，或者一分钟内没有人应答");
    };
    let unix = now_unix() + minutes * 60;
    *GRANT.lock().unwrap() = Some(unix);
    let _ = std::fs::write(grant_file(), unix.to_string());
    log::info!("隧道授权：已同意，{minutes} 分钟后自动断开");
    arm_expiry(unix);
    Decision::Allow(Some(unix))
}

/// 登记一条隧道会话，授权到期时一并结束
pub fn register(handle: tokio::task::AbortHandle) {
    let mut a = ACTIVE.lock().unwrap();
    a.retain(|h| !h.is_finished());
    a.push(handle);
}

fn timeout_secs() -> u64 {
    std::env::var("SUPERDESK_CONSENT_TIMEOUT").ok().and_then(|v| v.parse().ok()).unwrap_or(60)
}

fn risk_text(from: &str) -> String {
    format!(
        "有人请求通过这台电脑，访问它所在的内部网络（端口隧道）。\n请求来源：{from}\n\n\
         同意后，对方可以：\n\
         • 连接这台电脑能访问到的任何内网设备和端口，例如远程桌面、数据库、文件服务器、路由器和摄像头的管理页面\n\
         • 所有访问在内网里看起来都是这台电脑发出的，其他设备和防火墙分辨不出来\n\
         • 绕过这个网络对外的防火墙\n\n\
         只有在你认识并信任对方、也清楚对方要做什么时才同意。\n授权到期后会自动断开，需要重新询问。"
    )
}

/// 弹窗询问。返回同意的分钟数；拒绝、超时、弹不出来都返回 None
fn ask(from: &str, _name: &str) -> Option<u64> {
    // 自动化测试用：不弹窗，直接给结果
    match std::env::var("SUPERDESK_CONSENT").as_deref() {
        Ok("allow") => return Some(DEFAULT_MINUTES),
        Ok("allow1") => return Some(1), // 一分钟，用来测到期断开
        Ok("deny") => return None,
        _ => {}
    }
    let text = risk_text(from);
    // 弹窗期间暂停所有远程键鼠，免得远控方自己点“允许”（见 localask.rs）
    let _g = crate::localask::Guard::new();
    #[cfg(target_os = "macos")]
    return ask_mac(&text);
    #[cfg(windows)]
    return ask_win(&text);
    #[allow(unreachable_code)]
    {
        let _ = text;
        None
    }
}

#[cfg(target_os = "macos")]
fn ask_mac(text: &str) -> Option<u64> {
    use std::process::Command;
    // 文字通过参数传给脚本，不拼进脚本里
    let script = format!(
        r#"on run argv
set r to display dialog (item 1 of argv) with title "SuperDesk 安全确认" buttons {{"拒绝", "更改时长…", "允许 2 小时"}} default button "拒绝" cancel button "拒绝" with icon caution giving up after {}
if gave up of r then return "deny"
if button returned of r is "允许 2 小时" then return "120"
set c to choose from list {{"30 分钟", "2 小时", "8 小时", "24 小时"}} with title "SuperDesk 安全确认" with prompt "允许对方访问内部网络多长时间？到期自动断开。" default items {{"2 小时"}} OK button name "允许" cancel button name "拒绝"
if c is false then return "deny"
return item 1 of c
end run"#,
        timeout_secs()
    );
    let out = Command::new("osascript").arg("-e").arg(&script).arg(text).output().ok()?;
    if !out.status.success() {
        return None; // 点了“拒绝”
    }
    let ans = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if ans == "120" {
        return Some(120);
    }
    CHOICES.iter().find(|(_, label)| *label == ans).map(|(m, _)| *m)
}

#[cfg(windows)]
fn ask_win(text: &str) -> Option<u64> {
    use windows::core::{s, w, HRESULT, HSTRING, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::UI::Controls::{
        TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDM_CLICK_BUTTON, TDN_CREATED, TDN_TIMER,
        TD_WARNING_ICON,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, SendMessageW, IDCANCEL, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_SYSTEMMODAL, MB_YESNO,
    };
    const ALLOW: i32 = 100;

    // 弹在用户平时用的桌面上，不跟到锁屏 / 登录界面去：锁着屏时没人能看见，就按超时拒绝处理
    unsafe extern "system" fn callback(hwnd: HWND, msg: windows::Win32::UI::Controls::TASKDIALOG_NOTIFICATIONS, wparam: WPARAM, _l: LPARAM, data: isize) -> HRESULT {
        if msg == TDN_CREATED {
            // 置顶、抢前台、不进采集画面
            crate::localask::win::protect(hwnd);
        } else if msg == TDN_TIMER && wparam.0 as isize > data {
            // 超时没人理：当作拒绝
            SendMessageW(hwnd, TDM_CLICK_BUTTON.0 as u32, Some(WPARAM(IDCANCEL.0 as usize)), Some(LPARAM(0)));
        }
        HRESULT(0)
    }

    let title = HSTRING::from("SuperDesk 安全确认");
    let main = HSTRING::from("是否允许对方访问这台电脑所在的内部网络？");
    let content = HSTRING::from(format!("{text}\n\n授权时长："));
    unsafe {
        // TaskDialog 需要 6.0 版的公共控件库；万一取不到，退回到普通消息框（只能选 2 小时）
        type TaskDialogFn = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut i32) -> HRESULT;
        let func = LoadLibraryW(w!("comctl32.dll")).ok().and_then(|m| GetProcAddress(m, s!("TaskDialogIndirect")));
        let Some(func) = func else {
            let _hooks = crate::localask::win::NoInjected::install();
            let r = MessageBoxW(
                None,
                &HSTRING::from(format!("{text}\n\n点“是”允许 2 小时，点“否”拒绝。")),
                &title,
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SYSTEMMODAL | MB_SETFOREGROUND,
            );
            return (r == IDYES).then_some(DEFAULT_MINUTES);
        };
        let func: TaskDialogFn = std::mem::transmute(func);
        let labels: Vec<HSTRING> = CHOICES.iter().map(|(_, l)| HSTRING::from(*l)).collect();
        let radios: Vec<TASKDIALOG_BUTTON> =
            labels.iter().enumerate().map(|(i, l)| TASKDIALOG_BUTTON { nButtonID: 200 + i as i32, pszButtonText: PCWSTR(l.as_ptr()) }).collect();
        let (allow, deny) = (HSTRING::from("允许"), HSTRING::from("拒绝"));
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
        cfg.cRadioButtons = radios.len() as u32;
        cfg.pRadioButtons = radios.as_ptr();
        cfg.nDefaultRadioButton = 201; // 2 小时
        cfg.pfCallback = Some(callback);
        cfg.lpCallbackData = (timeout_secs() * 1000) as isize;
        // 弹窗只认真正的本机键鼠
        let _hooks = crate::localask::win::NoInjected::install();
        let (mut button, mut radio) = (0i32, 0i32);
        if func(&cfg, &mut button, &mut radio, std::ptr::null_mut()).is_err() || button != ALLOW {
            return None;
        }
        CHOICES.get((radio - 200).max(0) as usize).map(|(m, _)| *m).or(Some(DEFAULT_MINUTES))
    }
}
