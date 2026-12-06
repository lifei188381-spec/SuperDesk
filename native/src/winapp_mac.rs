//! macOS：从 SuperDesk 直接打开 Windows App 里“已保存的那台电脑”，用的是 Windows App 自己保存的账号密码。
//!
//! 为什么不直接丢一个 .rdp 文件或 rdp:// 网址给它：那样 Windows App 当成一次临时连接，不会套用已保存的凭据，
//! 每次都要重新输入。Windows App 也没有“按编号打开某台已保存电脑”的公开入口。所以分两步：
//!   1. 用它自带的命令行脚本接口（`Windows App --script bookmark list / export / write`）按地址找到对应的那一条；
//!      没有就建一条（名字、地址都对应到我们的隧道）。
//!   2. 通过系统的辅助功能接口，在 Windows App 的设备列表里找到同名的那一项，对它执行“按下”——
//!      效果等同于在 Windows App 里双击它。这一步需要 SuperDesk 有“辅助功能”权限（远控本来就要）。
use anyhow::{anyhow, bail, Context, Result};
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::string::{CFString, CFStringRef};
use std::process::Command;
use std::time::{Duration, Instant};

const BIN: &str = "/Applications/Windows App.app/Contents/MacOS/Windows App";

pub fn installed() -> bool {
    std::path::Path::new(BIN).exists()
}

fn script(args: &[&str]) -> Result<String> {
    let out = Command::new(BIN).arg("--script").args(args).output().context("调用 Windows App 失败")?;
    if !out.status.success() {
        bail!("Windows App 脚本接口出错：{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// 已保存的电脑：(名字, 编号)
fn bookmarks() -> Result<Vec<(String, String)>> {
    Ok(script(&["bookmark", "list"])?
        .lines()
        .filter_map(|l| {
            // 每行形如："名字", 编号
            let (name, id) = l.rsplit_once(", ")?;
            let name = name.trim().strip_prefix('"')?.strip_suffix('"')?;
            let id = id.trim();
            (id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')).then(|| (name.to_string(), id.to_string()))
        })
        .collect())
}

fn address_of(id: &str) -> Option<String> {
    script(&["bookmark", "export", id]).ok()?.lines().find_map(|l| l.strip_prefix("full address:s:").map(|a| a.trim().to_string()))
}

/// 找地址是 addr 的那台已保存电脑；没有就新建一条，名字用 title。返回它在 Windows App 里显示的名字
pub fn ensure_bookmark(addr: &str, title: &str) -> Result<(String, bool)> {
    let list = bookmarks()?;
    for (name, id) in &list {
        if address_of(id).is_some_and(|a| a.eq_ignore_ascii_case(addr)) {
            return Ok((name.clone(), false));
        }
    }
    // 新建：名字不能和已有的重（按名字去界面里找，重名会找错），重了就加上端口
    let mut name: String = title.chars().filter(|c| !c.is_control() && *c != '"').take(40).collect();
    if name.trim().is_empty() || list.iter().any(|(n, _)| *n == name) {
        name = format!("{} {}", name.trim(), addr.rsplit(':').next().unwrap_or("")).trim().to_string();
    }
    let id = {
        let b: [u8; 16] = rand::random();
        let h: String = b.iter().map(|x| format!("{x:02X}")).collect();
        format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
    };
    script(&["bookmark", "write", &id, "--hostname", addr, "--friendlyname", &name, "--group", "SuperDesk", "--fullscreen", "false"])?;
    Ok((name, true))
}

// ---------- 辅助功能接口 ----------
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCopyAttributeValue(element: CFTypeRef, attribute: CFStringRef, value: *mut CFTypeRef) -> i32;
    fn AXUIElementPerformAction(element: CFTypeRef, action: CFStringRef) -> i32;
}

pub fn trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

fn attr(el: &CFType, name: &str) -> Option<CFType> {
    let mut v: CFTypeRef = std::ptr::null();
    let rc = unsafe { AXUIElementCopyAttributeValue(el.as_CFTypeRef(), CFString::new(name).as_concrete_TypeRef(), &mut v) };
    (rc == 0 && !v.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(v) })
}

fn text(el: &CFType, name: &str) -> String {
    attr(el, name).and_then(|v| v.downcast::<CFString>()).map(|s| s.to_string()).unwrap_or_default()
}

fn children(el: &CFType) -> Vec<CFType> {
    let Some(v) = attr(el, "AXChildren") else { return Vec::new() };
    let arr: CFArray<CFType> = unsafe { CFArray::wrap_under_get_rule(v.as_CFTypeRef() as CFArrayRef) };
    arr.iter().map(|x| x.clone()).collect()
}

fn press(el: &CFType) -> bool {
    unsafe { AXUIElementPerformAction(el.as_CFTypeRef(), CFString::new("AXPress").as_concrete_TypeRef()) == 0 }
}

/// 在界面元素树里找：角色是 role、描述是 desc 的那一个
fn find(el: &CFType, role: &str, desc: &str, depth: u32) -> Option<CFType> {
    if depth > 14 {
        return None;
    }
    if text(el, "AXRole") == role && text(el, "AXDescription") == desc {
        return Some(el.clone());
    }
    children(el).iter().find_map(|c| find(c, role, desc, depth + 1))
}

fn pid() -> Option<i32> {
    let out = Command::new("pgrep").args(["-x", "Windows App"]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().next()?.trim().parse().ok()
}

/// 自检用：只找不按。返回 (有没有辅助功能权限, Windows App 在不在运行, 列表里找没找到这一项)
pub fn locate(name: &str) -> (bool, bool, bool) {
    let p = pid();
    let found = p.is_some_and(|p| {
        let app = unsafe { CFType::wrap_under_create_rule(AXUIElementCreateApplication(p)) };
        find(&app, "AXGroup", name, 0).is_some()
    });
    (trusted(), p.is_some(), found)
}

/// 找地址对应的已保存电脑，不新建。自检用
pub fn lookup(addr: &str) -> Result<Option<String>> {
    for (name, id) in bookmarks()? {
        if address_of(&id).is_some_and(|a| a.eq_ignore_ascii_case(addr)) {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// 在 Windows App 里打开名叫 name 的那台已保存电脑
pub fn launch(name: &str) -> Result<()> {
    if !trusted() {
        bail!("SuperDesk 还没有“辅助功能”权限");
    }
    // 把 Windows App 叫到前台（没开就启动）
    Command::new("open").args(["-a", "Windows App"]).status().context("启动 Windows App 失败")?;
    let start = Instant::now();
    let mut switched = false;
    loop {
        if let Some(p) = pid() {
            let app = unsafe { CFType::wrap_under_create_rule(AXUIElementCreateApplication(p)) };
            // 设备列表只在“设备”这一栏里：先切过去（切一次就够）
            if !switched {
                if let Some(tab) = find(&app, "AXButton", "设备", 0).or_else(|| find(&app, "AXButton", "Devices", 0)) {
                    switched = press(&tab);
                }
            }
            if let Some(item) = find(&app, "AXGroup", name, 0) {
                if press(&item) {
                    return Ok(());
                }
            }
        }
        // 刚启动、或者刚新建的那一条还没出现在列表里：等一等再找，最多 10 秒
        if start.elapsed() > Duration::from_secs(10) {
            return Err(anyhow!("在 Windows App 的设备列表里没找到“{name}”。请确认 Windows App 停在主窗口的“设备”页，并且没有在搜索框里筛选"));
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}
