//! Windows 自安装 / 卸载：程序本身就是安装包，不依赖 NSIS、MSI 之类的外部安装器。
//!
//! 安装（--setup）：把自己复制到 Program Files\SuperDesk，注册开机自启的系统服务，
//! 写“应用和功能”里的卸载项，加开始菜单快捷方式。
//! 卸载（--uninstall）：反过来全部清掉，最后由一个延时命令删除安装目录（程序删不掉正在运行的自己）。
//! 这些操作都需要管理员权限，没有就通过系统的 UAC 提示重新以管理员身份启动自己。
use anyhow::{bail, Context, Result};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::ffi::c_void;
use windows::core::{s, Interface, HSTRING, PCSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{IShellLinkW, ShellExecuteExW, ShellLink, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, SW_HIDE,
};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use winreg::RegKey;

const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\SuperDesk";
const NO_WINDOW: u32 = 0x0800_0000;

pub fn install_dir() -> PathBuf {
    PathBuf::from(std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into())).join("SuperDesk")
}
pub fn installed_exe() -> PathBuf {
    install_dir().join("SuperDesk.exe")
}
fn data_dir() -> PathBuf {
    crate::config::system_path().parent().unwrap().to_path_buf()
}
fn shortcut_path() -> PathBuf {
    PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into()))
        .join("Microsoft\\Windows\\Start Menu\\Programs\\SuperDesk.lnk")
}

/// 界面用到的 WebView2 加载器。它内嵌在程序里：安装时放到程序旁边，没安装时放到当前用户的本地数据目录
#[cfg(feature = "ui")]
static WEBVIEW2_LOADER: &[u8] = include_bytes!("../win/WebView2Loader.dll");

#[cfg(feature = "ui")]
fn write_loader(dir: &std::path::Path) -> Result<PathBuf> {
    let p = dir.join("WebView2Loader.dll");
    if std::fs::read(&p).map(|b| b != WEBVIEW2_LOADER).unwrap_or(true) {
        std::fs::create_dir_all(dir)?;
        std::fs::write(&p, WEBVIEW2_LOADER)?;
    }
    Ok(p)
}

/// 打开界面前调用：把加载器装进本进程
#[cfg(feature = "ui")]
pub fn load_webview2_loader() -> Result<()> {
    let beside = std::env::current_exe()?.with_file_name("WebView2Loader.dll");
    let path = if std::fs::read(&beside).map(|b| b == WEBVIEW2_LOADER).unwrap_or(false) {
        beside
    } else {
        write_loader(&dirs::data_local_dir().context("找不到本地数据目录")?.join("SuperDesk"))?
    };
    let module = unsafe { LoadLibraryW(&HSTRING::from(path.as_os_str())) }.context("加载 WebView2Loader.dll 失败")?;
    let _ = LOADER.set(module.0 as usize);
    Ok(())
}

// 界面库（wry）在这个编译目标下本来会把 WebView2Loader.dll 列为“启动时必须存在”的依赖，
// 那样单个 exe 就跑不起来了。这里自己提供它要的两个函数，转发给上面按需加载的 DLL，
// 链接器看到已有定义就不会再去引用那个 DLL，exe 启动时也就不再要求它在旁边。
#[cfg(feature = "ui")]
static LOADER: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
#[cfg(feature = "ui")]
const E_FAIL: i32 = 0x8000_4005u32 as i32;

#[cfg(feature = "ui")]
unsafe fn loader_fn(name: PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
    let module = HMODULE(*LOADER.get()? as *mut _);
    GetProcAddress(module, name)
}

#[cfg(feature = "ui")]
#[no_mangle]
pub unsafe extern "system" fn CreateCoreWebView2EnvironmentWithOptions(
    browser_folder: PCWSTR,
    user_data_folder: PCWSTR,
    options: *mut c_void,
    handler: *mut c_void,
) -> i32 {
    type F = unsafe extern "system" fn(PCWSTR, PCWSTR, *mut c_void, *mut c_void) -> i32;
    match loader_fn(s!("CreateCoreWebView2EnvironmentWithOptions")) {
        Some(f) => std::mem::transmute::<_, F>(f)(browser_folder, user_data_folder, options, handler),
        None => E_FAIL,
    }
}

#[cfg(feature = "ui")]
#[no_mangle]
pub unsafe extern "system" fn GetAvailableCoreWebView2BrowserVersionString(browser_folder: PCWSTR, version: *mut PWSTR) -> i32 {
    type F = unsafe extern "system" fn(PCWSTR, *mut PWSTR) -> i32;
    match loader_fn(s!("GetAvailableCoreWebView2BrowserVersionString")) {
        Some(f) => std::mem::transmute::<_, F>(f)(browser_folder, version),
        None => E_FAIL,
    }
}

// 有的编译方式通过 “__imp_函数名” 这个指针来调用，一并提供
#[cfg(feature = "ui")]
#[no_mangle]
pub static __imp_CreateCoreWebView2EnvironmentWithOptions: unsafe extern "system" fn(PCWSTR, PCWSTR, *mut c_void, *mut c_void) -> i32 =
    CreateCoreWebView2EnvironmentWithOptions;
#[cfg(feature = "ui")]
#[no_mangle]
pub static __imp_GetAvailableCoreWebView2BrowserVersionString: unsafe extern "system" fn(PCWSTR, *mut PWSTR) -> i32 =
    GetAvailableCoreWebView2BrowserVersionString;

/// 所有用户共用的桌面上的快捷方式
fn desktop_shortcut() -> PathBuf {
    PathBuf::from(std::env::var("PUBLIC").unwrap_or_else(|_| "C:\\Users\\Public".into())).join("Desktop\\SuperDesk.lnk")
}

const RUN_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";

/// 是否已经安装（卸载项和程序文件都在）
pub fn is_installed() -> bool {
    installed_exe().exists() && RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(UNINSTALL_KEY).is_ok()
}

/// 当前运行的是不是已安装的那一份
pub fn running_installed() -> bool {
    let norm = |p: PathBuf| p.to_string_lossy().to_lowercase().trim_start_matches(r"\\?\").to_string();
    std::env::current_exe().map(|e| norm(e) == norm(installed_exe())).unwrap_or(false)
}

/// 界面要用系统自带的 WebView2；Windows 11 自带，Windows 10 绝大多数已随系统更新装上
#[cfg(feature = "ui")]
pub fn has_webview2() -> bool {
    const ID: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
    let ok = |root, path: String| {
        RegKey::predef(root)
            .open_subkey(path)
            .and_then(|k| k.get_value::<String, _>("pv"))
            .map(|v| !v.is_empty() && v != "0.0.0.0")
            .unwrap_or(false)
    };
    ok(HKEY_LOCAL_MACHINE, format!(r"SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{ID}"))
        || ok(HKEY_LOCAL_MACHINE, format!(r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{ID}"))
        || ok(HKEY_CURRENT_USER, format!(r"Software\Microsoft\EdgeUpdate\Clients\{ID}"))
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut el = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenElevation, Some(&mut el as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok();
        let _ = CloseHandle(token);
        ok && el.TokenIsElevated != 0
    }
}

pub fn info(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("SuperDesk"), MB_OK | MB_ICONINFORMATION) };
}
pub fn error(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("SuperDesk"), MB_OK | MB_ICONERROR) };
}
pub fn confirm(text: &str) -> bool {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("SuperDesk"), MB_YESNO | MB_ICONQUESTION) == IDYES }
}

/// 把参数拼成命令行：含空格的加引号，去掉参数里的引号防止拼接出别的参数
pub fn quote(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            let a = a.replace('"', "");
            if a.is_empty() || a.contains(' ') { format!("\"{a}\"") } else { a }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 以管理员身份运行某个程序（弹系统的 UAC 确认），等它结束，返回退出码。用户点了“否”返回错误
pub fn run_elevated(exe: &std::path::Path, params: &str) -> Result<u32> {
    unsafe {
        let file = HSTRING::from(exe.as_os_str());
        let params = HSTRING::from(params);
        let verb = HSTRING::from("runas");
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut sei).context("没有获得管理员权限")?;
        // 先拷出来再用：32 位下这个结构体是按 1 字节对齐的，不能直接对它的字段取引用
        let process = sei.hProcess;
        if process.is_invalid() {
            bail!("没有获得管理员权限");
        }
        WaitForSingleObject(process, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        Ok(code)
    }
}

/// 没有管理员权限时，带着原来的参数重新以管理员身份启动自己。返回 Some(退出码) 表示已经交给提权后的进程做完了
fn elevate_self() -> Result<Option<u32>> {
    if is_elevated() {
        return Ok(None);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    Ok(Some(run_elevated(&std::env::current_exe()?, &quote(&args))?))
}

fn create_shortcut(target: &std::path::Path, lnk: &std::path::Path) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target.as_os_str()))?;
        link.SetDescription(&HSTRING::from("SuperDesk 远程桌面"))?;
        if let Some(dir) = target.parent() {
            link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        }
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(lnk.as_os_str()), true)?;
    }
    Ok(())
}

pub fn set_display_version(version: &str) {
    if let Ok(k) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(UNINSTALL_KEY, winreg::enums::KEY_SET_VALUE) {
        let _ = k.set_value("DisplayVersion", &version);
    }
}

/// 结束除自己以外的 SuperDesk.exe（打开着的界面、旧的工作进程），不然文件占用着换不掉
fn kill_others() {
    let _ = Command::new("taskkill")
        .args(["/F", "/IM", "SuperDesk.exe", "/FI", &format!("PID ne {}", std::process::id())])
        .creation_flags(NO_WINDOW)
        .output();
}

fn do_setup() -> Result<()> {
    let dir = install_dir();
    let dest = installed_exe();
    let src = std::env::current_exe()?;
    std::fs::create_dir_all(&dir)?;

    // 旧版本（包括早期装在别处的服务）先停掉
    crate::service::win::uninstall().ok();
    if !running_installed() {
        kill_others();
        if dest.exists() && std::fs::remove_file(&dest).is_err() {
            // 还被占用着：改名让路
            let old = dest.with_extension("old.exe");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&dest, &old).context("旧版本正在运行，无法替换")?;
        }
        std::fs::copy(&src, &dest).with_context(|| format!("复制程序到 {} 失败", dest.display()))?;
    }

    #[cfg(feature = "ui")]
    write_loader(&dir)?;

    // 配置：全机共享的那份没有时，沿用当前用户以前的设置（设备码不变）；命令行的 --server --key --name 优先
    let sys_cfg = crate::config::system_path();
    std::fs::create_dir_all(sys_cfg.parent().unwrap())?;
    if !sys_cfg.exists() {
        if let Some(user_cfg) = dirs::config_dir().map(|d| d.join("SuperDesk Agent").join("config.json")).filter(|p| p.exists()) {
            let _ = std::fs::copy(user_cfg, &sys_cfg);
        }
    }
    crate::config::load_at(&sys_cfg)?;

    crate::service::win::install_service(&dest)?;

    let size_kb = std::fs::metadata(&dest).map(|m| m.len() / 1024).unwrap_or(0) as u32;
    let (k, _) = RegKey::predef(HKEY_LOCAL_MACHINE).create_subkey(UNINSTALL_KEY)?;
    k.set_value("DisplayName", &"SuperDesk")?;
    k.set_value("DisplayVersion", &env!("CARGO_PKG_VERSION"))?;
    k.set_value("Publisher", &"SuperDesk")?;
    k.set_value("InstallLocation", &dir.to_string_lossy().to_string())?;
    k.set_value("DisplayIcon", &dest.to_string_lossy().to_string())?;
    k.set_value("UninstallString", &format!("\"{}\" --uninstall", dest.display()))?;
    k.set_value("QuietUninstallString", &format!("\"{}\" --uninstall --silent", dest.display()))?;
    k.set_value("NoModify", &1u32)?;
    k.set_value("NoRepair", &1u32)?;
    k.set_value("EstimatedSize", &size_kb)?;

    // 给同内网里没有外网的设备当桥时要接受它们连进来，所以放行本程序的入站连接（只限本程序，不开放别的）
    let _ = Command::new("netsh").args(["advfirewall", "firewall", "delete", "rule", "name=SuperDesk"]).creation_flags(NO_WINDOW).output();
    let _ = Command::new("netsh")
        .args(["advfirewall", "firewall", "add", "rule", "name=SuperDesk", "dir=in", "action=allow", "enable=yes", "profile=any"])
        .arg(format!("program={}", dest.display()))
        .creation_flags(NO_WINDOW)
        .output();

    if let Err(e) = create_shortcut(&dest, &shortcut_path()) {
        log::warn!("创建开始菜单快捷方式失败：{e:#}");
    }
    if let Err(e) = create_shortcut(&dest, &desktop_shortcut()) {
        log::warn!("创建桌面快捷方式失败：{e:#}");
    }
    // 登录后自动在托盘里待命（不弹窗口）。被控端本身是系统服务，不依赖这一项；这只是让界面随手可得
    #[cfg(feature = "ui")]
    if let Ok((k, _)) = RegKey::predef(HKEY_LOCAL_MACHINE).create_subkey(RUN_KEY) {
        let _ = k.set_value("SuperDesk", &format!("\"{}\" --hidden", dest.display()));
    }
    Ok(())
}

/// --setup [--silent] [--server ..] [--key ..] [--name ..]
pub fn setup_entry(silent: bool) -> Result<()> {
    log::info!("安装：管理员权限 = {}", is_elevated());
    if let Some(code) = elevate_self()? {
        log::info!("提权后的安装进程退出码 {code}");
        std::process::exit(code as i32);
    }
    match do_setup() {
        Ok(()) => {
            log::info!("安装完成：{}", installed_exe().display());
            Ok(())
        }
        Err(e) => {
            log::error!("安装失败：{e:#}");
            if !silent {
                error(&format!("安装失败：{e:#}"));
            }
            Err(e)
        }
    }
}

/// 卸载时默认留下的文件：设备身份（config.json 里的设备码、注册口令、设备密钥）和授权名单（auth.json）。
/// 重装后设备码、指纹不变，控制端钉住的设备公钥、设备簿里的记录、锁定模式的名单都接得上
/// （身份就在设备本机，删了服务器也找不回来）。要彻底清掉用 --uninstall --purge，或先在设置里“重置设备身份”
const KEEP_ON_UNINSTALL: &[&str] = &["config.json", "auth.json"];

fn do_uninstall(purge: bool) -> Result<()> {
    crate::service::win::uninstall()?;
    kill_others();
    let _ = Command::new("netsh").args(["advfirewall", "firewall", "delete", "rule", "name=SuperDesk"]).creation_flags(NO_WINDOW).output();
    let _ = RegKey::predef(HKEY_LOCAL_MACHINE).delete_subkey_all(UNINSTALL_KEY);
    let _ = std::fs::remove_file(shortcut_path());
    let _ = std::fs::remove_file(desktop_shortcut());
    if let Ok(k) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_SET_VALUE) {
        let _ = k.delete_value("SuperDesk");
    }
    if purge {
        let _ = std::fs::remove_dir_all(data_dir());
    } else if let Ok(rd) = std::fs::read_dir(data_dir()) {
        // 日志、飞行记录、插件之类都删，只留身份和授权名单
        for e in rd.flatten() {
            if KEEP_ON_UNINSTALL.iter().any(|k| e.file_name() == *k) {
                continue;
            }
            let p = e.path();
            let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        }
        log::info!("卸载：保留了设备身份和授权名单（{}），重装后设备码不变", data_dir().display());
    }
    // 程序删不掉正在运行的自己：留一条延时命令，等本进程退出后把安装目录删掉
    let dir = install_dir();
    if dir.exists() {
        Command::new("cmd")
            .raw_arg(format!("/c ping -n 4 127.0.0.1 >nul & rd /s /q \"{}\"", dir.display()))
            .current_dir(std::env::temp_dir())
            .creation_flags(NO_WINDOW)
            .spawn()?;
    }
    Ok(())
}

/// --uninstall [--silent] [--purge]：--purge 连设备身份和授权名单一起删（重装后是一台新设备）
pub fn uninstall_entry(silent: bool, purge: bool) -> Result<()> {
    let ask = if purge {
        "确定要卸载 SuperDesk 吗？\n卸载后这台电脑将不能再被远程控制，设备码和授权名单也会一起删除，重装后是一台新设备。"
    } else {
        "确定要卸载 SuperDesk 吗？\n卸载后这台电脑将不能再被远程控制。\n设备码和授权名单会保留，以后重装还是原来的设备码。"
    };
    if !silent && !is_elevated() && !confirm(ask) {
        return Ok(());
    }
    if let Some(code) = elevate_self()? {
        if code == 0 && !silent {
            info("SuperDesk 已卸载。");
        }
        std::process::exit(code as i32);
    }
    let r = do_uninstall(purge);
    if let Err(e) = &r {
        if !silent {
            error(&format!("卸载失败：{e:#}"));
        }
    }
    r
}

/// --apply --server .. --key .. --name ..：界面改了设置后，以管理员身份写入全机配置并重启服务
pub fn apply_entry() -> Result<()> {
    if let Some(code) = elevate_self()? {
        std::process::exit(code as i32);
    }
    crate::config::load_at(&crate::config::system_path())?;
    crate::service::win::restart()
}
