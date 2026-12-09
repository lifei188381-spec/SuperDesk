//! Windows 虚拟屏：开源的 Virtual Display Driver（MttVDD，github.com/VirtualDrivers/Virtual-Display-Driver，MIT，SignPath 签名）。
//!
//! - 驱动是 IddCx 的用户态显示驱动，根枚举设备，硬件 ID `Root\MttVDD`，显示设备类。
//! - 分辨率列表、显示器个数写在 `C:\VirtualDisplayDriver\vdd_settings.xml`
//!   （注册表 HKLM\SOFTWARE\MikeTheTech\VirtualDisplayDriver 的 VDDPATH 可以改目录），改完要重启设备才生效。
//!   所以我们一次预置一大批常用分辨率，之后切分辨率就是普通的 ChangeDisplaySettingsEx。
//! - 安装：SetupAPI 建根设备节点 + UpdateDriverForPlugAndPlayDevices。驱动的发布者证书不在
//!   “受信任的发布者”里时系统会弹“是否信任”——服务里没人点，所以安装前先把 .cat 的签名证书加进本机的受信任发布者。
//! - 被控端工作进程是服务用 SYSTEM 令牌拉起来的，有权限做这些；普通用户身份运行时会失败并提示。
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_NORESET, CDS_SET_PRIMARY, CDS_TYPE,
    CDS_UPDATEREGISTRY, DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_PRIMARY_DEVICE,
    DM_POSITION, ENUM_CURRENT_SETTINGS,
};

pub const HWID: &str = "Root\\MttVDD";
const ADAPTER_NAME: &str = "Virtual Display Driver";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(s: &[u16]) -> String {
    let n = s.iter().position(|c| *c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

/// 系统版本够不够（IddCx 1.2 起，Windows 10 1803 / Server 2019 及以上）
pub fn supported() -> Result<(), String> {
    let build = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
        .open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion")
        .and_then(|k| k.get_value::<String, _>("CurrentBuildNumber"))
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    if build < 17134 {
        return Err(format!("虚拟屏需要 Windows 10 1803 / Server 2019 以上（这台是 {build}）"));
    }
    Ok(())
}

// ---------------- 设备节点 ----------------

/// 找到 MttVDD 的设备节点，对它执行 `f`
fn with_device<T>(f: impl FnOnce(HDEVINFO, &mut SP_DEVINFO_DATA) -> T) -> Option<T> {
    unsafe {
        let set = SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_DISPLAY), PCWSTR::null(), None, SETUP_DI_GET_CLASS_DEVS_FLAGS(0)).ok()?;
        let mut found = None;
        for i in 0..64 {
            let mut d = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInfo(set, i, &mut d).is_err() {
                break;
            }
            let mut buf = [0u8; 1024];
            if SetupDiGetDeviceRegistryPropertyW(set, &d, SPDRP_HARDWAREID, None, Some(&mut buf), None).is_err() {
                continue;
            }
            let ids: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let ids = String::from_utf16_lossy(&ids);
            if ids.split('\0').any(|s| s.eq_ignore_ascii_case(HWID)) {
                found = Some(f(set, &mut d));
                break;
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        found
    }
}

/// 驱动装没装（设备节点在不在）
pub fn installed() -> bool {
    with_device(|_, _| ()).is_some()
}

/// 启用/禁用虚拟屏设备（禁用后虚拟显示器就从系统里消失了）
pub fn set_enabled(on: bool) -> Result<(), String> {
    // 物理屏被摘掉时虚拟屏是桌面上唯一的屏：停用 / 重启它之前先把物理屏接回来，绝不让桌面一块屏都没有
    if !on && !super::blank::release("要停用虚拟屏") {
        return Err("物理屏还没接回来，先不停用虚拟屏（不然桌面上一块屏都没有）".into());
    }
    // 虚拟屏启停了：“虚拟屏稳定 5 秒”重新计时
    super::blank::bump_gen();
    let r = with_device(|set, d| unsafe {
        let params = SP_PROPCHANGE_PARAMS {
            ClassInstallHeader: SP_CLASSINSTALL_HEADER {
                cbSize: std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
                InstallFunction: DIF_PROPERTYCHANGE,
            },
            StateChange: if on { DICS_ENABLE } else { DICS_DISABLE },
            Scope: DICS_FLAG_GLOBAL,
            HwProfile: 0,
        };
        SetupDiSetClassInstallParamsW(set, Some(d), Some(&params.ClassInstallHeader), std::mem::size_of::<SP_PROPCHANGE_PARAMS>() as u32)
            .and_then(|_| SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, set, Some(d)))
            .map_err(|e| format!("{}虚拟屏失败：{e}（需要被控端以服务方式运行）", if on { "启用" } else { "停用" }))
    });
    r.unwrap_or_else(|| Err("没有安装虚拟屏驱动".into()))
}

/// 从一个放着 MttVDD.inf / MttVDD.dll / MttVDD.cat 的目录安装驱动
/// 安装的每一步都先报一声（写日志、也打到标准错误给父进程看）：万一某一步把进程弄崩了，父进程知道停在哪一步
fn step(s: &str) {
    log::info!("安装虚拟屏驱动：{s}");
    eprintln!("STEP {s}");
}

/// 在单独的子进程里装驱动（`superdesk --vdd-install 目录`）：驱动安装会牵动显示系统，
/// 万一出事只崩子进程，被控端的画面和连接不受影响；子进程的退出码和停在哪一步都会报回来
pub fn install_isolated(dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = std::process::Command::new(exe)
        .arg("--vdd-install")
        .arg(dir)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .map_err(|e| format!("启动安装程序失败：{e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let last = stderr.lines().rev().find_map(|l| l.strip_prefix("STEP ")).unwrap_or("开始前").to_string();
    if let Some(e) = stdout.lines().find_map(|l| l.strip_prefix("ERR ")) {
        return Err(e.to_string());
    }
    if out.status.success() && stdout.lines().any(|l| l == "OK") {
        return Ok(());
    }
    let code = out.status.code().map(|c| format!("{:#x}", c as u32)).unwrap_or_else(|| "?".into());
    Err(format!("安装程序异常退出（代码 {code}），停在“{last}”这一步"))
}

pub fn install(dir: &Path) -> Result<(), String> {
    supported()?;
    let inf = dir.join("MttVDD.inf");
    if !inf.exists() {
        return Err(format!("{} 里没有 MttVDD.inf", dir.display()));
    }
    // 先写好分辨率列表：驱动一起来就读它
    step("写分辨率列表");
    write_settings(&win_modes())?;
    let cat = dir.join("MttVDD.cat");
    if cat.exists() {
        step("把驱动发布者加入受信任列表");
        if let Err(e) = trust_publisher(&cat) {
            log::warn!("把驱动发布者加入受信任列表失败（安装时系统可能要求确认）：{e}");
        }
    }
    if !installed() {
        step("建虚拟显示设备");
        create_node(&inf)?;
    }
    step("安装驱动程序");
    let inf_w = wide(&inf.to_string_lossy());
    let mut reboot = windows::core::BOOL(0);
    unsafe {
        UpdateDriverForPlugAndPlayDevicesW(None, PCWSTR(wide(HWID).as_ptr()), PCWSTR(inf_w.as_ptr()), INSTALLFLAG_FORCE, Some(&mut reboot))
    }
    .map_err(|e| format!("安装虚拟屏驱动失败：{e}"))?;
    log::info!("虚拟屏驱动已安装{}", if reboot.as_bool() { "（系统提示需要重启）" } else { "" });
    Ok(())
}

/// 建一个硬件 ID 为 Root\MttVDD 的根枚举设备节点（相当于 devcon install 的前半段）
fn create_node(inf: &Path) -> Result<(), String> {
    unsafe {
        let inf_w = wide(&inf.to_string_lossy());
        let mut guid = windows::core::GUID::zeroed();
        let mut class = [0u16; 64];
        SetupDiGetINFClassW(PCWSTR(inf_w.as_ptr()), &mut guid, &mut class, None).map_err(|e| format!("读驱动描述文件失败：{e}"))?;
        let set = SetupDiCreateDeviceInfoList(Some(&guid), None).map_err(|e| e.to_string())?;
        let r = (|| {
            let mut d = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            SetupDiCreateDeviceInfoW(set, PCWSTR(class.as_ptr()), &guid, PCWSTR::null(), None, DICD_GENERATE_ID, Some(&mut d))
                .map_err(|e| format!("建设备节点失败：{e}"))?;
            // 硬件 ID 是多字符串：以两个 0 结尾
            let ids: Vec<u8> = HWID.encode_utf16().chain([0, 0]).flat_map(|c| c.to_le_bytes()).collect();
            SetupDiSetDeviceRegistryPropertyW(set, &mut d, SPDRP_HARDWAREID, Some(&ids)).map_err(|e| format!("写硬件 ID 失败：{e}"))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, Some(&d)).map_err(|e| format!("登记设备失败：{e}（需要管理员权限）"))
        })();
        let _ = SetupDiDestroyDeviceInfoList(set);
        r
    }
}

/// 把驱动目录 .cat 的签名证书加进本机“受信任的发布者”，免得安装时弹确认框（服务身份下也根本弹不出来）。
/// 用系统自带的 PowerShell 读签名、写证书库：以前直接调 Crypt* 接口，在 HPY-WINSERVER 上读签名时进程崩溃（0xc0000005）。
/// 路径经环境变量传进去，不拼进命令
fn trust_publisher(cat: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let script = "$c=(Get-AuthenticodeSignature -LiteralPath $env:SD_CAT).SignerCertificate; if(-not $c){Write-Output 'NOCERT'; exit 3}; \
                  $s=New-Object System.Security.Cryptography.X509Certificates.X509Store('TrustedPublisher','LocalMachine'); \
                  $s.Open('ReadWrite'); $s.Add($c); $s.Close(); Write-Output ('OK ' + $c.Subject)";
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .env("SD_CAT", cat)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .map_err(|e| format!("启动 PowerShell 失败：{e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    match text.lines().find(|l| l.starts_with("OK ") || *l == "NOCERT") {
        Some(l) if l.starts_with("OK ") => {
            log::info!("已把驱动发布者加入受信任列表：{}", &l[3..]);
            Ok(())
        }
        Some(_) => Err("签名里找不到发布者证书".into()),
        None => Err(format!("PowerShell 没有成功（退出码 {:?}）：{}", out.status.code(), String::from_utf8_lossy(&out.stderr).trim())),
    }
}

// ---------------- 配置文件 ----------------

fn settings_dir() -> PathBuf {
    winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
        .open_subkey("SOFTWARE\\MikeTheTech\\VirtualDisplayDriver")
        .and_then(|k| k.get_value::<String, _>("VDDPATH"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\VirtualDisplayDriver"))
}

/// 虚拟屏除 60Hz 之外再提供的刷新率。控制端屏幕是高刷的、对方物理屏却只有 60Hz 时，改用虚拟屏就能按控制端的刷新率出画面
///（采集拿的是系统按显示器节拍合成的画面，物理屏 60Hz 每秒就只有 60 幅）。
/// 模式总数 = 分辨率数 ×（1 + 这里的档数），驱动一次能报的有上限：HPY-WINSERVER 实测 96 个能接上、112 个接不上
///（Could not report the virtual monitor）。这里是 16 ×（1 + 4）= 80，留了余量；别的机器上限更低时见 `disable_high_refresh`
const EXTRA_HZ: [u32; 4] = [120, 144, 165, 240];

/// 记号文件：这台机器带上高刷新率的模式表后虚拟屏接不上，以后只用 60Hz
fn no_high_marker() -> PathBuf {
    settings_dir().join("no_high_refresh")
}
pub fn high_refresh() -> bool {
    !no_high_marker().exists()
}
pub fn disable_high_refresh() {
    let _ = std::fs::write(no_high_marker(), b"1");
    WANT_HZ.store(60, std::sync::atomic::Ordering::Relaxed);
}
/// 虚拟屏最高能到的刷新率
pub fn max_hz() -> u32 {
    if high_refresh() { EXTRA_HZ[EXTRA_HZ.len() - 1] } else { 60 }
}

/// 虚拟屏该用的刷新率（见 set_fps）
static WANT_HZ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(60);

/// 会话要的帧率变了：虚拟屏的刷新率取“够得着这个帧率的最低一档”（60 帧以内 60Hz，120 帧 120Hz，180 帧 240Hz）。
/// 虚拟屏正开着就当场切过去
pub fn set_fps(fps: u32) {
    let hz = if !high_refresh() || fps <= 60 { 60 } else { EXTRA_HZ.iter().copied().find(|r| *r >= fps).unwrap_or(EXTRA_HZ[EXTRA_HZ.len() - 1]) };
    if WANT_HZ.swap(hz, std::sync::atomic::Ordering::Relaxed) == hz || !active() {
        return;
    }
    let Some(name) = vdd_display() else { return };
    let n = wide(&name);
    let mut cur = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    if unsafe { EnumDisplaySettingsW(PCWSTR(n.as_ptr()), ENUM_CURRENT_SETTINGS, &mut cur) }.as_bool() {
        match vdd_set_mode(cur.dmPelsWidth, cur.dmPelsHeight) {
            Ok(()) => {
                // 照实记：配置里没有这一档时设上的还是 60Hz
                let mut now = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
                let got = if unsafe { EnumDisplaySettingsW(PCWSTR(n.as_ptr()), ENUM_CURRENT_SETTINGS, &mut now) }.as_bool() { now.dmDisplayFrequency } else { 0 };
                if got == hz {
                    log::info!("虚拟屏刷新率切到 {hz}Hz（要 {fps} 帧）");
                } else {
                    log::warn!("虚拟屏刷新率想切到 {hz}Hz（要 {fps} 帧），实际是 {got}Hz（{}）", mode_diag());
                }
            }
            Err(e) => log::warn!("虚拟屏刷新率没切到 {hz}Hz：{e}"),
        }
    }
}

/// 写 vdd_settings.xml：以驱动包里自带的官方配置为模板（几十项设置照原样），只换掉分辨率列表，
/// 并打开驱动自己的日志（接不上显示器时把驱动的说法报上来）。没有模板时退回最简配置
pub fn write_settings(modes: &[(u32, u32)]) -> Result<(), String> {
    // 分辨率 × 刷新率的组合不能太多：官方模板里全局刷新率有 6 档，配上几十个分辨率是好几百个模式，
    // 超出系统给的缓冲区，驱动就报不上显示器（HPY-WINSERVER：Input buffer is too small for target modes，
    // 接着 Could not report the virtual monitor，0xC00000BB）。所以最多 16 个分辨率，刷新率只留 60 和 EXTRA_HZ 那几档
    let global: String = if high_refresh() { EXTRA_HZ.iter().map(|r| format!("<g_refresh_rate>{r}</g_refresh_rate>")).collect() } else { "<g_refresh_rate>60</g_refresh_rate>".into() };
    let modes: Vec<(u32, u32)> = modes.iter().copied().take(16).collect();
    let modes = &modes[..];
    let dir = settings_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("建 {} 失败：{e}", dir.display()))?;
    let mut res = String::from("<resolutions>\n");
    for (w, h) in modes {
        res += &format!("        <resolution><width>{w}</width><height>{h}</height><refresh_rate>60</refresh_rate></resolution>\n");
    }
    res += "    </resolutions>";
    let template = package_dir().map(|d| d.join("vdd_settings.xml")).and_then(|p| std::fs::read_to_string(p).ok());
    let xml = match template {
        Some(t) if t.contains("<resolutions>") && t.contains("</resolutions>") => {
            let a = t.find("<resolutions>").unwrap();
            let b = t.find("</resolutions>").unwrap() + "</resolutions>".len();
            let mut x = format!("{}{}{}", &t[..a], res, &t[b..]);
            x = x.replacen("<logging>false</logging>", "<logging>true</logging>", 1);
            // 全局刷新率：每个分辨率自己带 60，这里是另外加的几档（不支持高刷的机器只写 60）
            if let (Some(ga), Some(gb)) = (x.find("<global>"), x.find("</global>")) {
                x = format!("{}<global>{global}</global>{}", &x[..ga], &x[gb + "</global>".len()..]);
            }
            x
        }
        _ => format!(
            "<?xml version='1.0' encoding='utf-8'?>\n<vdd_settings>\n    <monitors><count>1</count></monitors>\n    <gpu><friendlyname>default</friendlyname></gpu>\n    <global>{global}</global>\n    {res}\n    <logging><SendLogsThroughPipe>true</SendLogsThroughPipe><logging>true</logging><debuglogging>false</debuglogging></logging>\n    <cursor><HardwareCursor>true</HardwareCursor><CursorMaxX>128</CursorMaxX><CursorMaxY>128</CursorMaxY><AlphaCursorSupport>true</AlphaCursorSupport><XorCursorSupportLevel>2</XorCursorSupportLevel></cursor>\n</vdd_settings>\n"
        ),
    };
    std::fs::write(dir.join("vdd_settings.xml"), xml).map_err(|e| format!("写虚拟屏配置失败：{e}"))
}

/// 配置是不是按官方模板写的、而且模式数没超（老版本写过过于精简的、或分辨率太多的）
pub fn settings_ok() -> bool {
    std::fs::read_to_string(settings_dir().join("vdd_settings.xml"))
        .map(|s| {
            // 刷新率档数要和现在该有的对得上（老版本只写了 60，升级后要重写一次才有高刷的档）
            let rates = if high_refresh() { EXTRA_HZ.len() } else { 1 };
            s.contains("<cursor>") && s.matches("<resolution>").count() <= 16 && s.matches("<g_refresh_rate>").count() == rates
        })
        .unwrap_or(false)
}

/// Windows 虚拟屏用的分辨率：常用的 16 个（驱动一次报不了太多）
pub fn win_modes() -> Vec<(u32, u32)> {
    vec![
        (1920, 1080), (2560, 1440), (1600, 900), (1366, 768), (1280, 720), (3840, 2160),
        (1920, 1200), (2560, 1600), (1680, 1050), (1440, 900), (1280, 800), (2880, 1800),
        (1024, 768), (1600, 1200), (1080, 1920), (1440, 2560),
    ]
}

/// 驱动自己的日志最后几行（在配置目录下找最新的 .log / .txt）
pub fn driver_log_tail() -> String {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    let mut walk = |d: PathBuf| {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path();
                let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
                if ext == "log" || ext == "txt" {
                    if let Ok(t) = e.metadata().and_then(|m| m.modified()) {
                        if best.as_ref().map_or(true, |b| t > b.0) {
                            best = Some((t, p));
                        }
                    }
                }
            }
        }
    };
    let dir = settings_dir();
    walk(dir.clone());
    walk(dir.join("Logs"));
    walk(dir.join("logs"));
    let Some((_, p)) = best else { return "驱动没有写日志".into() };
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(4)..].join(" | ");
    format!("驱动日志 {}：{}", p.file_name().and_then(|n| n.to_str()).unwrap_or(""), tail.chars().take(600).collect::<String>())
}

/// 当前配置里有哪些分辨率
pub fn configured_modes() -> Vec<(u32, u32)> {
    let Ok(s) = std::fs::read_to_string(settings_dir().join("vdd_settings.xml")) else { return Vec::new() };
    let num = |blk: &str, tag: &str| -> Option<u32> {
        let a = blk.find(&format!("<{tag}>"))? + tag.len() + 2;
        let b = blk[a..].find('<')? + a;
        blk[a..b].trim().parse().ok()
    };
    s.split("<resolution>").skip(1).filter_map(|blk| Some((num(blk, "width")?, num(blk, "height")?))).collect()
}

/// 出厂列表里必须一直留着的分辨率：横屏的默认 1920×1080，和两个竖屏。
/// `mod.rs` 的 `virt_set` 在精确分辨率设不上时，要从现有模式里挑同方向、比例最接近的备选，竖屏都没了这个兜底就空了
const KEEP_MODES: [(u32, u32); 3] = [(1920, 1080), (1080, 1920), (1440, 2560)];
/// 临时加的自定义分辨率（不在出厂列表里的）最多留几个
const MAX_CUSTOM: usize = 5;
/// 驱动一次能报的分辨率上限，见 `write_settings` 的注释
const MAX_MODES: usize = 16;

/// 往现有分辨率表里加一个新分辨率，决定最后保留哪 16 个。纯函数，不碰系统。规则：
/// 1. 新加的排在第一个：驱动重启后第一个模式就是默认模式，`attach()` 也用第 0 个；
/// 2. 自定义分辨率（不在 `win_modes()` 里的，一般是给手机临时加的）按加入先后保留最近 5 个（含这次新加的），
///    最新的在前，更老的淘汰——它们是给某台设备临时用的，过时了没有保留价值；
/// 3. 剩下的名额给出厂列表，按出厂顺序排；名额不够时从出厂列表里优先级最低的横屏项开始淘汰
///    （出厂列表越靠后优先级越低），但 1920×1080 和两个竖屏（1080×1920、1440×2560）永远保留。
/// 以前是直接插到最前再截前 16 个，每加一个临时分辨率就从末尾挤掉一个出厂项，最先没的正是末尾那两个竖屏。
/// 已经被挤坏的旧表（比如只剩一个竖屏）走一遍这个函数也会被补全。
fn plan_modes(current: &[(u32, u32)], add: (u32, u32)) -> Vec<(u32, u32)> {
    let factory = win_modes();
    let mut out = vec![add];
    // 现有表里的自定义项，保持原顺序（原来就是最新在前），去重
    let custom_cap = if factory.contains(&add) { MAX_CUSTOM } else { MAX_CUSTOM - 1 };
    for m in current {
        if out.len() - 1 >= custom_cap {
            break;
        }
        if !factory.contains(m) && !out.contains(m) {
            out.push(*m);
        }
    }
    // 出厂项：先算剩几个名额，必留项占掉之后，其余按出厂顺序取前面的
    let rest: Vec<(u32, u32)> = factory.iter().copied().filter(|m| *m != add).collect();
    let slots = MAX_MODES.saturating_sub(out.len());
    let keep_n = rest.iter().filter(|m| KEEP_MODES.contains(m)).count();
    let mut optional = slots.saturating_sub(keep_n);
    for m in rest {
        if KEEP_MODES.contains(&m) {
            out.push(m);
        } else if optional > 0 {
            optional -= 1;
            out.push(m);
        }
    }
    out.truncate(MAX_MODES);
    out
}

/// 配置里没有这个分辨率（也没有比例相近的）时加进去并重启设备，让驱动读到新列表。慢（几秒、画面会闪一下），尽量少用
pub fn ensure_mode(w: u32, h: u32) -> Result<bool, String> {
    let mut modes = configured_modes();
    if modes.is_empty() {
        modes = win_modes();
    }
    if modes.contains(&(w, h)) {
        return Ok(false);
    }
    let modes = plan_modes(&modes, (w, h));
    write_settings(&modes)?;
    set_enabled(false)?;
    std::thread::sleep(std::time::Duration::from_millis(500));
    set_enabled(true)?;
    Ok(true)
}

// ---------------- 显示器 ----------------

struct Disp {
    name: String,
    desc: String,
    attached: bool,
    primary: bool,
}

fn displays() -> Vec<Disp> {
    let mut out = Vec::new();
    for i in 0..32 {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool() {
            break;
        }
        out.push(Disp {
            name: from_wide(&dd.DeviceName),
            desc: from_wide(&dd.DeviceString),
            attached: (dd.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP).0 != 0,
            primary: (dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE).0 != 0,
        });
    }
    out
}

fn is_virtual(desc: &str) -> bool {
    let d = desc.to_ascii_lowercase();
    // 系统基本显示驱动（没装显卡驱动/没接屏时那块 1024×768）、远程桌面、Hyper-V、各家虚拟屏都不算“真显示器”
    ["virtual display", "basic display", "basic render", "remote display", "hyper-v", "parsec", "indirect display", "iddsample"]
        .iter()
        .any(|k| d.contains(k))
}

/// 有没有真的显示器在用
pub fn has_physical() -> bool {
    displays().iter().any(|d| d.attached && !is_virtual(&d.desc))
}

/// 唤醒睡眠的显示器：挪一下鼠标（1 像素去、1 像素回，看不出来），等同有人碰了鼠标
pub fn wake_display() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT};
    let mv = |dx: i32| INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0 } } };
    // 是我们模拟的，不算本机有人
    super::blank::note_remote_input();
    unsafe {
        let _ = SendInput(&[mv(1), mv(-1)], std::mem::size_of::<INPUT>() as i32);
    }
}

/// 会话期间不让显示器休眠：重置系统的“关闭显示器”计时（不带“持续”标志，只是当作刚有人用过）。
/// 锁屏界面一分钟没人碰系统就关显示器，关着的屏采出来是全黑的
pub fn display_busy() {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadExecutionState(flags: u32) -> u32;
    }
    // ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
    unsafe { SetThreadExecutionState(0x1 | 0x2) };
}

/// 虚拟屏是不是已经接在桌面上
pub fn active() -> bool {
    vdd_display().is_some()
}

fn vdd_display() -> Option<String> {
    displays().into_iter().find(|d| d.attached && d.desc.contains(ADAPTER_NAME)).map(|d| d.name)
}

/// 现在是不是远程桌面（RDP）登录的会话：本进程不在控制台会话里，或者接着的屏是远程桌面的显示适配器。
/// 虚拟屏驱动的显示器只会接到本机控制台的桌面上，远程桌面会话里接不上
pub fn in_rdp() -> bool {
    let (mut me, console) = (0u32, unsafe { windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId() });
    let _ = unsafe { windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(std::process::id(), &mut me) };
    me != console || displays().iter().any(|d| d.attached && d.desc.contains("Remote Display Adapter"))
}

/// 虚拟屏没接上时的诊断（进日志，不直接给人看）：设备状态（问题代码）、当前会话、系统看得到的显示器
pub fn diagnose() -> String {
    use windows::Win32::Devices::DeviceAndDriverInstallation::{CM_Get_DevNode_Status, CM_DEVNODE_STATUS_FLAGS, CM_PROB, CR_SUCCESS};
    let dev = with_device(|_, d| unsafe {
        let (mut st, mut prob) = (CM_DEVNODE_STATUS_FLAGS(0), CM_PROB(0));
        let r = CM_Get_DevNode_Status(&mut st, &mut prob, d.DevInst, 0);
        if r == CR_SUCCESS {
            // DN_STARTED = 0x8，DN_HAS_PROBLEM = 0x400
            if st.0 & 0x400 != 0 { format!("设备有问题（代码 {}）", prob.0) } else if st.0 & 0x8 != 0 { "设备已启动".into() } else { format!("设备未启动（状态 {:#x}）", st.0) }
        } else {
            format!("读不到设备状态（{:?}）", r)
        }
    })
    .unwrap_or_else(|| "系统里找不到虚拟屏设备".into());
    let session = unsafe {
        let mut id = 0u32;
        let _ = windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(std::process::id(), &mut id);
        (id, windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId())
    };
    // 同名的合并成“名字 ×N”：远程桌面会话里系统会列出十几块一样的“Microsoft Remote Display Adapter（未接入）”
    let mut list: Vec<(String, usize)> = Vec::new();
    for d in displays() {
        let name = format!("{}{}", d.desc, if d.attached { "" } else { "（未接入）" });
        match list.iter_mut().find(|x| x.0 == name) {
            Some(x) => x.1 += 1,
            None => list.push((name, 1)),
        }
    }
    let list: Vec<String> = list.into_iter().map(|(n, c)| if c > 1 { format!("{n} ×{c}") } else { n }).collect();
    format!("{dev}；本进程在会话 {}，控制台会话 {}；系统里的显示设备：{}；{}", session.0, session.1, if list.is_empty() { "无".into() } else { list.join("、") }, driver_log_tail())
}

/// 等虚拟屏出现在桌面上（启用设备后系统要一两秒才把它接上）
pub fn wait_active(ms: u64) -> bool {
    let t = std::time::Instant::now();
    while t.elapsed().as_millis() < ms as u128 {
        if active() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    false
}

/// 虚拟屏设备起来了、系统也看到了这块显示器，但 Windows 没把它接到桌面上（HPY-WINSERVER 上就是这样）：
/// 主动给它一个分辨率、放到现有桌面右边，让它接上
pub fn attach() -> Result<(), String> {
    if active() {
        return Ok(());
    }
    // 改显示设置的线程要在当前的输入桌面上（锁屏、登录界面时是另一个桌面），否则调用“成功”了也不生效
    crate::winutil::attach_input_desktop();
    // 先用系统的“扩展这些显示器”：和按 Win+P 选“扩展”一样
    let r1 = unsafe {
        windows::Win32::Devices::Display::SetDisplayConfig(
            None,
            None,
            windows::Win32::Devices::Display::SDC_TOPOLOGY_EXTEND | windows::Win32::Devices::Display::SDC_APPLY,
        )
    };
    if wait_active(3000) {
        log::info!("已用“扩展显示器”把虚拟显示器接到桌面");
        return Ok(());
    }
    let Some(d) = displays().into_iter().find(|d| d.desc.contains(ADAPTER_NAME)) else { return Err("系统里没有虚拟显示器".into()) };
    let w = wide(&d.name);
    // 它支持的第一个模式（配置文件里第一行，一般是 1920×1080）
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    if !unsafe { EnumDisplaySettingsW(PCWSTR(w.as_ptr()), windows::Win32::Graphics::Gdi::ENUM_DISPLAY_SETTINGS_MODE(0), &mut dm) }.as_bool() {
        return Err("读不到虚拟显示器支持的分辨率".into());
    }
    // 放在现有桌面的最右边
    let right = displays()
        .iter()
        .filter(|x| x.attached)
        .filter_map(|x| {
            let ww = wide(&x.name);
            let mut m = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            unsafe { EnumDisplaySettingsW(PCWSTR(ww.as_ptr()), ENUM_CURRENT_SETTINGS, &mut m) }.as_bool().then(|| unsafe { m.Anonymous1.Anonymous2.dmPosition.x } + m.dmPelsWidth as i32)
        })
        .max()
        .unwrap_or(0);
    dm.Anonymous1.Anonymous2.dmPosition.x = right;
    dm.Anonymous1.Anonymous2.dmPosition.y = 0;
    dm.dmFields = DM_POSITION | windows::Win32::Graphics::Gdi::DM_PELSWIDTH | windows::Win32::Graphics::Gdi::DM_PELSHEIGHT;
    let r = unsafe { ChangeDisplaySettingsExW(PCWSTR(w.as_ptr()), Some(&dm), Some(HWND::default()), reg_flag() | CDS_NORESET, None) };
    let r2 = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, Some(HWND::default()), CDS_TYPE(0), None) };
    if wait_active(3000) {
        log::info!("已把虚拟显示器接到桌面：{}×{}，位置 x={right}", dm.dmPelsWidth, dm.dmPelsHeight);
        return Ok(());
    }
    // 两种办法都没接上：把每一步的返回值都报上来（0 = 系统说成功）
    Err(format!(
        "接入桌面没成功（扩展显示器返回 {r1}；设置分辨率 {}×{} 返回 {}，生效返回 {}；当前输入桌面 {}）",
        dm.dmPelsWidth,
        dm.dmPelsHeight,
        r.0,
        r2.0,
        crate::winutil::input_desktop_name().unwrap_or_else(|| "?".into())
    ))
}

// ---------------- 停用物理屏（只留虚拟屏） ----------------
// 把物理屏从桌面里摘掉、只留虚拟屏：显示器收不到信号自己待机，窗口都在虚拟屏上。
// 不是让显示器休眠——休眠的屏远控注入的键鼠也会点亮它。
// 摘的时候不写进系统的显示配置库（不带 SDC_SAVE_TO_DATABASE），摘着期间改分辨率、主屏、位置也都不写（见 reg_flag）：
// 重启电脑、重新登录时系统按配置库来，自己就恢复了。接回时先照摘之前拍的快照（见 blank 的标记文件）恢复。

/// 摘掉所有物理屏，只留虚拟屏（虚拟屏要已经接在桌面上）。返回摘掉了几块
pub fn detach_physical() -> Result<usize, String> {
    use windows::Win32::Devices::Display::{
        GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
        DISPLAYCONFIG_PATH_INFO, QDC_ONLY_ACTIVE_PATHS, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
    };
    const PATH_ACTIVE: u32 = 1;
    crate::winutil::attach_input_desktop();
    let (luid, src) = vdd_source()?;
    let n = unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        let r = GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm);
        if r.0 != 0 {
            return Err(format!("读显示配置大小失败（{}）", r.0));
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        let r = QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
        if r.0 != 0 {
            return Err(format!("读显示配置失败（{}）", r.0));
        }
        paths.truncate(np as usize);
        modes.truncate(nm as usize);
        let is_vdd = |p: &DISPLAYCONFIG_PATH_INFO| p.sourceInfo.adapterId.LowPart == luid.LowPart && p.sourceInfo.adapterId.HighPart == luid.HighPart && p.sourceInfo.id == src;
        let mut off = 0;
        for p in paths.iter_mut() {
            if is_vdd(p) {
                // 只剩它一块：放到原点（主屏必须在原点）
                let si = p.sourceInfo.Anonymous.modeInfoIdx as usize;
                if let Some(m) = modes.get_mut(si).filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE) {
                    m.Anonymous.sourceMode.position.x = 0;
                    m.Anonymous.sourceMode.position.y = 0;
                }
            } else if p.flags & PATH_ACTIVE != 0 {
                p.flags &= !PATH_ACTIVE;
                off += 1;
            }
        }
        if off == 0 {
            return Err("没有接着的物理屏可停用".into());
        }
        if off == paths.len() {
            return Err("显示配置里没找到虚拟屏，不停用物理屏".into());
        }
        let r = SetDisplayConfig(Some(&paths), Some(&modes), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES);
        if r != 0 {
            return Err(format!("系统没接受“只留虚拟屏”的显示配置（{r}；{}）", desk_note(true)));
        }
        off
    };
    // 交上去“成功”不等于真摘了：读回来确认
    for _ in 0..20 {
        if !has_physical() && active() {
            return Ok(n);
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    // 没摘干净：别留个半吊子，按配置库恢复
    let _ = reattach_physical(None);
    Err("显示配置交上去了，但物理屏还接着".into())
}

/// 读一份显示配置：`all` 为真时是全部可能的路径（QDC_ALL_PATHS，含没激活的），否则只读激活的
fn ccd_query(all: bool) -> Result<(Vec<windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO>, Vec<windows::Win32::Devices::Display::DISPLAYCONFIG_MODE_INFO>), String> {
    use windows::Win32::Devices::Display::{
        GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS,
    };
    let flags = if all { QDC_ALL_PATHS } else { QDC_ONLY_ACTIVE_PATHS };
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        let r = GetDisplayConfigBufferSizes(flags, &mut np, &mut nm);
        if r.0 != 0 {
            return Err(format!("读显示配置大小失败（{}）", r.0));
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        let r = QueryDisplayConfig(flags, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
        if r.0 != 0 {
            return Err(format!("读显示配置失败（{}）", r.0));
        }
        paths.truncate(np as usize);
        modes.truncate(nm as usize);
        Ok((paths, modes))
    }
}

fn to_hex<T: Copy>(v: &[T]) -> String {
    let b = unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) };
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn from_hex<T: Copy + Default>(s: &str) -> Option<Vec<T>> {
    let sz = std::mem::size_of::<T>();
    if s.len() % 2 != 0 || sz == 0 || (s.len() / 2) % sz != 0 {
        return None;
    }
    let bytes: Vec<u8> = (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)).collect::<Result<_, _>>().ok()?;
    let mut out = vec![T::default(); bytes.len() / sz];
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.as_mut_ptr() as *mut u8, bytes.len()) };
    Some(out)
}

/// 摘之前拍一份完整的显示配置（QDC_ALL_PATHS），写进标记文件，接回时优先照它恢复。
/// 结构体按原样存（同一次开机内显卡号不变；重启过电脑系统自己就恢复了，用不上它）
pub fn ccd_snapshot() -> Result<serde_json::Value, String> {
    use windows::Win32::Devices::Display::{DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO};
    let (paths, modes) = ccd_query(true)?;
    Ok(serde_json::json!({
        "psz": std::mem::size_of::<DISPLAYCONFIG_PATH_INFO>(),
        "msz": std::mem::size_of::<DISPLAYCONFIG_MODE_INFO>(),
        "paths": to_hex(&paths),
        "modes": to_hex(&modes),
    }))
}

/// 照快照恢复：只交快照里当时激活的那些路径（模式表整份带上，索引才对得上）
fn ccd_apply_snapshot(s: &serde_json::Value) -> Result<(), String> {
    use windows::Win32::Devices::Display::{
        SetDisplayConfig, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
    };
    const PATH_ACTIVE: u32 = 1;
    if s["psz"].as_u64() != Some(std::mem::size_of::<DISPLAYCONFIG_PATH_INFO>() as u64) || s["msz"].as_u64() != Some(std::mem::size_of::<DISPLAYCONFIG_MODE_INFO>() as u64) {
        return Err("快照的结构大小对不上".into());
    }
    let paths: Vec<DISPLAYCONFIG_PATH_INFO> = from_hex(s["paths"].as_str().unwrap_or_default()).ok_or("快照里的路径读不出来")?;
    let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = from_hex(s["modes"].as_str().unwrap_or_default()).ok_or("快照里的模式读不出来")?;
    let mut active: Vec<DISPLAYCONFIG_PATH_INFO> = paths.into_iter().filter(|p| p.flags & PATH_ACTIVE != 0).collect();
    if active.is_empty() {
        return Err("快照里没有激活的路径".into());
    }
    // 摘着的时候虚拟屏的分辨率可能被会话改过：虚拟屏那一路用现在的分辨率，不退回摘之前的
    if let (Ok((luid, src)), Some((w, h))) = (vdd_source(), vdd_size()) {
        for p in active.iter_mut().filter(|p| p.sourceInfo.adapterId.LowPart == luid.LowPart && p.sourceInfo.adapterId.HighPart == luid.HighPart && p.sourceInfo.id == src) {
            let si = unsafe { p.sourceInfo.Anonymous.modeInfoIdx } as usize;
            // 目标端（时序）让系统按新尺寸重新配
            p.targetInfo.Anonymous.modeInfoIdx = 0xffff_ffff;
            if let Some(m) = modes.get_mut(si).filter(|m| m.infoType == windows::Win32::Devices::Display::DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE) {
                m.Anonymous.sourceMode.width = w;
                m.Anonymous.sourceMode.height = h;
            }
        }
    }
    let r = unsafe { SetDisplayConfig(Some(&active), Some(&modes), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES) };
    if r != 0 {
        return Err(format!("系统没接受快照里的显示配置（{r}）"));
    }
    Ok(())
}

/// 接回后把现在生效的配置存进系统的显示配置库：万一摘着的时候有别的程序把“只有虚拟屏”写进了库，这里改回来
fn ccd_save_current() {
    use windows::Win32::Devices::Display::{SetDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE, SDC_USE_SUPPLIED_DISPLAY_CONFIG};
    match ccd_query(false) {
        Ok((paths, modes)) => {
            let r = unsafe { SetDisplayConfig(Some(&paths), Some(&modes), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE) };
            if r != 0 {
                log::warn!("接回物理屏后把显示配置存进配置库没成功（{r}）");
            }
        }
        Err(e) => log::warn!("接回物理屏后读显示配置失败：{e}"),
    }
}

/// 有几块“接着、可用、但没接到桌面上”的物理屏（QDC_ALL_PATHS 里目标可用、却没有任何激活路径的，不算虚拟屏）。
/// 物理屏不见了时用它分清是我们摘的（> 0），还是显示器睡眠 / 被拔掉（= 0，不是我们能接回来的）
pub fn detached_physical_targets() -> usize {
    use windows::Win32::Devices::Display::DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL;
    const PATH_ACTIVE: u32 = 1;
    let Ok((paths, _)) = ccd_query(true) else { return 0 };
    let vdd = vdd_source().ok().map(|(l, _)| (l.LowPart, l.HighPart));
    let key = |p: &windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO| (p.targetInfo.adapterId.LowPart, p.targetInfo.adapterId.HighPart, p.targetInfo.id);
    let active: Vec<_> = paths.iter().filter(|p| p.flags & PATH_ACTIVE != 0).map(key).collect();
    let mut idle: Vec<(u32, i32, u32)> = Vec::new();
    for p in &paths {
        let k = key(p);
        if !p.targetInfo.targetAvailable.as_bool()
            || p.targetInfo.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL
            || vdd == Some((k.0, k.1))
            || active.contains(&k)
            || idle.contains(&k)
        {
            continue;
        }
        idle.push(k);
    }
    idle.len()
}

/// 把摘掉的物理屏接回来：先照摘之前拍的快照恢复（排布、分辨率、主屏都和原来一样），
/// 不行按系统配置库里这组显示器的设置来；都不行、而确实有接着却没上桌面的物理屏时才退到“扩展显示器”。
/// 接回后把当前配置存一次进配置库
pub fn reattach_physical(snap: Option<&serde_json::Value>) -> Result<(), String> {
    use windows::Win32::Devices::Display::{SetDisplayConfig, SDC_APPLY, SDC_TOPOLOGY_EXTEND, SDC_USE_DATABASE_CURRENT};
    crate::winutil::attach_input_desktop();
    let wait = || {
        for _ in 0..20 {
            if has_physical() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        false
    };
    let mut notes: Vec<String> = Vec::new();
    let mut done = None;
    if let Some(s) = snap {
        match ccd_apply_snapshot(s) {
            Ok(()) if wait() => done = Some("照摘之前的快照"),
            Ok(()) => notes.push("快照交上去了但物理屏没回来".into()),
            Err(e) => notes.push(e),
        }
    }
    if done.is_none() {
        let r = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_USE_DATABASE_CURRENT) };
        if wait() {
            done = Some("按配置库");
        } else {
            notes.push(format!("按配置库返回 {r}"));
        }
    }
    if done.is_none() {
        if detached_physical_targets() == 0 {
            return Err(format!("物理屏没接回来，也没有接着却没上桌面的物理屏（可能睡眠或被拔掉）：{}", notes.join("；")));
        }
        let r = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
        if wait() {
            done = Some("用“扩展显示器”");
        } else {
            notes.push(format!("扩展显示器返回 {r}"));
        }
    }
    let Some(how) = done else { return Err(format!("物理屏没接回来（{}；{}）", notes.join("；"), desk_note(true))) };
    if !notes.is_empty() {
        log::info!("{how}接回了物理屏（之前：{}）", notes.join("；"));
    }
    ccd_save_current();
    Ok(())
}

/// 物理屏被我们摘着时，改显示设置一律不写进系统的显示配置库（不然“只有虚拟屏”会被存下来，
/// 接回后下次启用虚拟屏系统又把物理屏关掉）
fn reg_flag() -> CDS_TYPE {
    if super::blank::detached() {
        CDS_TYPE(0)
    } else {
        CDS_UPDATEREGISTRY
    }
}

/// 这个登录会话里最近一次键鼠输入的时刻（系统开机以来的毫秒数）。本机真实的和程序注入的都算，
/// 所以只在没有远程会话时拿它判断“本机有人”
pub fn last_input_tick() -> u32 {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        let _ = GetLastInputInfo(&mut li);
    }
    li.dwTime
}

/// 系统开机以来的毫秒数（和 last_input_tick 同一个时钟）
pub fn tick_now() -> u32 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTickCount() -> u32;
    }
    unsafe { GetTickCount() }
}

/// 虚拟屏接着时它现在的分辨率（读不到当前模式算没出画面）
pub fn vdd_size() -> Option<(u32, u32)> {
    let name = vdd_display()?;
    let w = wide(&name);
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe { EnumDisplaySettingsW(PCWSTR(w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }
        .as_bool()
        .then_some((dm.dmPelsWidth, dm.dmPelsHeight))
        .filter(|m| m.0 > 0 && m.1 > 0)
}

/// 主屏是不是一块真显示器（基本显示驱动、远程桌面那种不算）
pub fn primary_is_physical() -> bool {
    displays().iter().any(|d| d.attached && d.primary && !is_virtual(&d.desc))
}

/// 记下原来的主屏，会话结束时换回去
static ORIG_PRIMARY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// 让虚拟屏当主屏：采集（取主屏）、键鼠（按主屏坐标）、切分辨率（改主屏）都随之落到虚拟屏上
pub fn make_primary() -> Result<(), String> {
    let Some(vdd) = vdd_display() else { return Err("虚拟屏还没接上".into()) };
    let all = displays();
    if all.iter().any(|d| d.primary && d.name == vdd) {
        return Ok(());
    }
    if let Some(p) = all.iter().find(|d| d.primary) {
        ORIG_PRIMARY.lock().unwrap().get_or_insert(p.name.clone());
    }
    set_primary(&vdd)
}

/// 虚拟屏接着时它的设备名（是不是主屏都算）
pub fn vdd_name() -> Option<String> {
    vdd_display()
}

/// 虚拟屏接着、但不是主屏时它的设备名（会话要点名切过去）；是主屏或没接上返回 None
pub fn vdd_secondary() -> Option<String> {
    displays().into_iter().find(|d| d.attached && !d.primary && d.desc.contains(ADAPTER_NAME)).map(|d| d.name)
}

/// 虚拟屏自己支持的全部分辨率（不管它是不是主屏）
pub fn vdd_modes() -> Vec<(u32, u32)> {
    let Some(name) = vdd_display() else { return Vec::new() };
    let w = wide(&name);
    let mut out: Vec<(u32, u32)> = Vec::new();
    for i in 0..4096u32 {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !unsafe { EnumDisplaySettingsW(PCWSTR(w.as_ptr()), windows::Win32::Graphics::Gdi::ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }.as_bool() {
            break;
        }
        let m = (dm.dmPelsWidth, dm.dmPelsHeight);
        if dm.dmBitsPerPel >= 32 && m.0 >= 600 && m.1 >= 600 && !out.contains(&m) {
            out.push(m);
        }
    }
    out.sort_by(|a, b| (b.0 * b.1, b.0).cmp(&(a.0 * a.1, a.0)));
    out
}

/// 设分辨率失败时进日志的现场：虚拟屏现在的模式、系统列出的全部模式（带刷新率）、驱动配置里写的、驱动日志末尾
pub fn mode_diag() -> String {
    let Some(name) = vdd_display() else { return "虚拟屏没接上".into() };
    let n = wide(&name);
    let mut cur = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    let now = if unsafe { EnumDisplaySettingsW(PCWSTR(n.as_ptr()), ENUM_CURRENT_SETTINGS, &mut cur) }.as_bool() {
        format!("{}x{}@{} {}位 位置({},{}) 方向{}", cur.dmPelsWidth, cur.dmPelsHeight, cur.dmDisplayFrequency, cur.dmBitsPerPel,
            unsafe { cur.Anonymous1.Anonymous2.dmPosition.x }, unsafe { cur.Anonymous1.Anonymous2.dmPosition.y }, unsafe { cur.Anonymous1.Anonymous2.dmDisplayOrientation.0 })
    } else {
        "读不到".into()
    };
    let mut all: Vec<String> = Vec::new();
    for i in 0..4096u32 {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !unsafe { EnumDisplaySettingsW(PCWSTR(n.as_ptr()), windows::Win32::Graphics::Gdi::ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }.as_bool() {
            break;
        }
        let t = format!("{}x{}@{}/{}", dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency, dm.dmBitsPerPel);
        if !all.contains(&t) {
            all.push(t);
        }
    }
    let conf: Vec<String> = configured_modes().iter().map(|m| format!("{}x{}", m.0, m.1)).collect();
    format!("{name} 现在 {now}；系统列出 {} 个：{}；配置里 {} 个：{}；{}", all.len(), all.join(" "), conf.len(), conf.join(" "), driver_log_tail())
}

/// 把虚拟屏切到指定分辨率：点名改虚拟屏这一块。以前改的是“主屏”，接着真显示器的电脑上虚拟屏没当上主屏时，
/// 就拿手机的分辨率去问真显示器，得到“这台设备不支持 800×1664”
pub fn vdd_set_mode(w: u32, h: u32) -> Result<(), String> {
    // 单开一条干净的线程去改：改显示设置的线程必须挂在当前的输入桌面上。电脑停在锁屏 / 登录界面时输入桌面是 Winlogon，
    // 留在 Default 桌面上的线程去改，系统一律回“失败（-1）”（HPY-WINSERVER：锁屏时 800×1664 设不上，登录进去马上就能设）。
    // 调用方的线程可能已经有窗口、换不了桌面，所以不在它上面改
    std::thread::spawn(move || vdd_set_mode_here(w, h)).join().unwrap_or_else(|_| Err("改虚拟屏分辨率的线程出错了".into()))
}

// ---------- 虚拟屏的缩放比例 ----------
// Windows 没有 macOS 那种 2 倍高清，但每块显示器有自己的缩放比例（设置 → 显示 → 缩放）。手机 / 高分屏副屏给原生像素、
// 再把虚拟屏的缩放调到 200%，效果就和 Mac 的 HiDPI 一样：字和界面大小合适，又清楚一倍。
// 改缩放走的是系统没写进文档的 DisplayConfigGet/SetDeviceInfo 类型 -3 / -4（Win10 1607 起一直能用，各家显示器工具都靠它）：
// 读出来的是相对“推荐比例”的档位偏移（最小、当前、最大），设的时候也给偏移。只动虚拟屏这一块，不碰真显示器。

/// 系统的缩放档位（%），偏移按这张表数
const DPI_STEPS: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

#[repr(C)]
struct DpiScaleGet {
    header: windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min_rel: i32,
    cur_rel: i32,
    max_rel: i32,
}

#[repr(C)]
struct DpiScaleSet {
    header: windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_HEADER,
    rel: i32,
}

/// 虚拟屏这一路显示配置的源（显卡号 + 源号）
fn vdd_source() -> Result<(windows::Win32::Foundation::LUID, u32), String> {
    use windows::Win32::Devices::Display::{
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
    };
    let Some(name) = vdd_display() else { return Err("虚拟屏还没接上".into()) };
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        let r = GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm);
        if r.0 != 0 {
            return Err(format!("读显示配置大小失败（{}）", r.0));
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        let r = QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
        if r.0 != 0 {
            return Err(format!("读显示配置失败（{}）", r.0));
        }
        for p in paths.iter().take(np as usize) {
            let mut sn = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            sn.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            sn.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            sn.header.adapterId = p.sourceInfo.adapterId;
            sn.header.id = p.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut sn.header) == 0 && from_wide(&sn.viewGdiDeviceName).eq_ignore_ascii_case(&name) {
                return Ok((p.sourceInfo.adapterId, p.sourceInfo.id));
            }
        }
    }
    Err(format!("显示配置里没找到 {name}"))
}

/// 虚拟屏的缩放：（现在的 %，推荐的 %，允许的最大 %）
fn vdd_scale_info() -> Result<(u32, u32, u32), String> {
    use windows::Win32::Devices::Display::{DisplayConfigGetDeviceInfo, DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE};
    let (adapter, id) = vdd_source()?;
    let mut g = DpiScaleGet { header: DISPLAYCONFIG_DEVICE_INFO_HEADER::default(), min_rel: 0, cur_rel: 0, max_rel: 0 };
    g.header.r#type = DISPLAYCONFIG_DEVICE_INFO_TYPE(-3);
    g.header.size = std::mem::size_of::<DpiScaleGet>() as u32;
    g.header.adapterId = adapter;
    g.header.id = id;
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut g.header) };
    if r != 0 {
        return Err(format!("读虚拟屏缩放失败（{r}）"));
    }
    let rec = g.min_rel.unsigned_abs() as usize;
    let at = |rel: i32| DPI_STEPS[(rec as i32 + rel).clamp(0, DPI_STEPS.len() as i32 - 1) as usize];
    Ok((at(g.cur_rel), at(0), at(g.max_rel)))
}

/// 把虚拟屏的缩放设成最接近 pct 的一档（超过系统按分辨率允许的上限就取上限）。返回真正设上的 %
fn vdd_set_scale_here(pct: u32) -> Result<u32, String> {
    use windows::Win32::Devices::Display::{DisplayConfigSetDeviceInfo, DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE};
    crate::winutil::attach_input_desktop();
    let (cur, rec, max) = vdd_scale_info()?;
    let want = DPI_STEPS.iter().copied().filter(|s| *s <= max.max(100)).min_by_key(|s| s.abs_diff(pct)).unwrap_or(100);
    if want == cur {
        return Ok(cur);
    }
    let idx = |p: u32| DPI_STEPS.iter().position(|s| *s == p).unwrap_or(0) as i32;
    let (adapter, id) = vdd_source()?;
    let mut s = DpiScaleSet { header: DISPLAYCONFIG_DEVICE_INFO_HEADER::default(), rel: idx(want) - idx(rec) };
    s.header.r#type = DISPLAYCONFIG_DEVICE_INFO_TYPE(-4);
    s.header.size = std::mem::size_of::<DpiScaleSet>() as u32;
    s.header.adapterId = adapter;
    s.header.id = id;
    let r = unsafe { DisplayConfigSetDeviceInfo(&s.header) };
    if r != 0 {
        return Err(format!("系统没接受虚拟屏缩放 {want}%（{r}）"));
    }
    // 交上去成功不等于生效了（比如进程身份不对）：读回来确认
    for _ in 0..10 {
        if vdd_scale_info().map(|i| i.0) == Ok(want) {
            return Ok(want);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(format!("虚拟屏缩放设 {want}% 后读回来还是 {}%", vdd_scale_info().map(|i| i.0).unwrap_or(0)))
}

/// 虚拟屏现在的缩放（%）
pub fn vdd_scale() -> Result<u32, String> {
    std::thread::spawn(|| vdd_scale_info().map(|i| i.0)).join().unwrap_or_else(|_| Err("读虚拟屏缩放的线程出错了".into()))
}

/// 设虚拟屏的缩放（单开线程：要跟到当前的输入桌面上，见 vdd_set_mode）
pub fn vdd_set_scale(pct: u32) -> Result<u32, String> {
    std::thread::spawn(move || vdd_set_scale_here(pct)).join().unwrap_or_else(|_| Err("改虚拟屏缩放的线程出错了".into()))
}

/// 用新的显示配置接口（QueryDisplayConfig / SetDisplayConfig，驱动官方脚本走的也是这条路）改虚拟屏的分辨率：
/// 读出现在生效的整套配置，只改虚拟屏那一路的桌面尺寸，目标端的时序交给系统去配，再整套交回去。
/// 部分机器（接着一块 HDR 真显示器，虚拟屏是副屏）上老接口“试设”通过、真正应用却回 -1，所以多留这一条路
fn ccd_set_mode(name: &str, w: u32, h: u32) -> Result<(), String> {
    use windows::Win32::Devices::Display::{
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
        SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
    };
    const IDX_INVALID: u32 = 0xffff_ffff;
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        let r = GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm);
        if r.0 != 0 {
            return Err(format!("读显示配置大小失败（{}）", r.0));
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        let r = QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
        if r.0 != 0 {
            return Err(format!("读显示配置失败（{}）", r.0));
        }
        paths.truncate(np as usize);
        modes.truncate(nm as usize);
        let mut hit = false;
        let mut seen: Vec<String> = Vec::new();
        for p in paths.iter_mut() {
            let mut sn = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            sn.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            sn.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            sn.header.adapterId = p.sourceInfo.adapterId;
            sn.header.id = p.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut sn.header) != 0 {
                continue;
            }
            let gdi = from_wide(&sn.viewGdiDeviceName);
            let si = p.sourceInfo.Anonymous.modeInfoIdx as usize;
            let Some(m) = modes.get_mut(si).filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE) else {
                seen.push(format!("{gdi} 没有源模式"));
                continue;
            };
            let sm = &mut m.Anonymous.sourceMode;
            seen.push(format!("{gdi} {}x{}@({},{})", sm.width, sm.height, sm.position.x, sm.position.y));
            if !gdi.eq_ignore_ascii_case(name) {
                continue;
            }
            sm.width = w;
            sm.height = h;
            // 目标端（时序、刷新率）让系统按新尺寸重新配
            p.targetInfo.Anonymous.modeInfoIdx = IDX_INVALID;
            hit = true;
        }
        if !hit {
            return Err(format!("显示配置里没找到 {name}（现有：{}）", seen.join("、")));
        }
        // 物理屏被摘着时不存进配置库（见 reg_flag）
        let save = if super::blank::detached() { windows::Win32::Devices::Display::SET_DISPLAY_CONFIG_FLAGS(0) } else { SDC_SAVE_TO_DATABASE };
        let r = SetDisplayConfig(Some(&paths), Some(&modes), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | save);
        if r != 0 {
            return Err(format!("系统没接受新的显示配置（{r}；现有：{}）", seen.join("、")));
        }
    }
    // 交回去“成功”不等于真改了（系统可以自己调整）：读回来确认
    let n = wide(name);
    for _ in 0..10 {
        let mut cur = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if unsafe { EnumDisplaySettingsW(PCWSTR(n.as_ptr()), ENUM_CURRENT_SETTINGS, &mut cur) }.as_bool() && (cur.dmPelsWidth, cur.dmPelsHeight) == (w, h) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    Err("新的显示配置交上去了，但虚拟屏的分辨率没变".into())
}

/// 失败信息里带上当时的输入桌面，方便看是不是锁屏 / 登录界面闹的
fn desk_note(attached: bool) -> String {
    format!("，输入桌面 {}{}", crate::winutil::input_desktop_name().unwrap_or_else(|| "?".into()), if attached { "" } else { "，线程没跟过去" })
}

fn vdd_set_mode_here(w: u32, h: u32) -> Result<(), String> {
    use windows::Win32::Graphics::Gdi::{CDS_TEST, DISP_CHANGE_SUCCESSFUL, DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH};
    let Some(name) = vdd_display() else { return Err("虚拟屏还没接上".into()) };
    let n = wide(&name);
    let mut cur = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    let hz = WANT_HZ.load(std::sync::atomic::Ordering::Relaxed);
    if unsafe { EnumDisplaySettingsW(PCWSTR(n.as_ptr()), ENUM_CURRENT_SETTINGS, &mut cur) }.as_bool()
        && (cur.dmPelsWidth, cur.dmPelsHeight) == (w, h)
        && cur.dmDisplayFrequency == hz
    {
        return Ok(());
    }
    // 用系统列出来的那条完整模式（带色深、刷新率）去设，只填宽高有的驱动不认；
    // 虚拟屏刚重启（新加了分辨率）的头一两秒系统还没准备好，会回“失败（-1）”：隔一会儿再试，最多等 3 秒
    let find = || -> Option<DEVMODEW> {
        let mut best: Option<DEVMODEW> = None;
        for i in 0..4096u32 {
            let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            if !unsafe { EnumDisplaySettingsW(PCWSTR(n.as_ptr()), windows::Win32::Graphics::Gdi::ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }.as_bool() {
                break;
            }
            if (dm.dmPelsWidth, dm.dmPelsHeight) == (w, h) && dm.dmBitsPerPel >= 32 {
                // 同一分辨率有几档刷新率：取要的那一档（见 set_fps），没有就取 60 的，再没有取第一条
                let rank = |f: u32| if f == hz { 2 } else if f == 60 { 1 } else { 0 };
                if best.as_ref().is_none_or(|b| rank(dm.dmDisplayFrequency) > rank(b.dmDisplayFrequency)) {
                    best = Some(dm);
                }
            }
        }
        best
    };
    let mut last = format!("虚拟屏没有 {w}×{h} 这个分辨率");
    for round in 0..8 {
        if round > 0 {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        // 每一轮都重新跟到当前的输入桌面（中途可能刚好锁屏 / 解锁）
        let on_input = crate::winutil::attach_input_desktop();
        let Some(mut dm) = find() else { continue };
        dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY;
        unsafe {
            let t = ChangeDisplaySettingsExW(PCWSTR(n.as_ptr()), Some(&dm), None, CDS_TEST, None);
            if t != DISP_CHANGE_SUCCESSFUL {
                last = format!("系统不接受虚拟屏用 {w}×{h}（代码 {}{}）", t.0, desk_note(on_input));
                continue;
            }
            let r = ChangeDisplaySettingsExW(PCWSTR(n.as_ptr()), Some(&dm), None, reg_flag(), None);
            if r != DISP_CHANGE_SUCCESSFUL {
                last = format!("切换虚拟屏分辨率失败（代码 {}{}）", r.0, desk_note(on_input));
                // 老接口应用不上：马上换新的显示配置接口试（头一轮和最后一轮各试一次，中间几轮留给“系统还没准备好”的情况）
                if round == 0 || round == 7 {
                    match ccd_set_mode(&name, w, h) {
                        Ok(()) => {
                            log::info!("虚拟屏分辨率 {w}×{h} 用显示配置接口设上了（老接口：{last}）");
                            return Ok(());
                        }
                        Err(e) => last = format!("{last}；显示配置接口：{e}"),
                    }
                }
                continue;
            }
        }
        if round > 0 {
            log::info!("虚拟屏分辨率 {w}×{h} 第 {} 次才设上", round + 1);
        }
        return Ok(());
    }
    // 连“试设”都没过的，最后也用显示配置接口试一次
    if !last.contains("显示配置接口") {
        match ccd_set_mode(&name, w, h) {
            Ok(()) => {
                log::info!("虚拟屏分辨率 {w}×{h} 用显示配置接口设上了（老接口：{last}）");
                return Ok(());
            }
            Err(e) => last = format!("{last}；显示配置接口：{e}"),
        }
    }
    Err(last)
}

/// 无线副屏：把虚拟屏摆到主屏的某一侧（align 是沿那条边的位置，0 = 顶 / 左对齐，0.5 = 居中），
/// 和别的显示器叠上了就再往外挪一格。主屏不动（Windows 的主屏必须在原点）。
/// 返回是否真的挪了；虚拟屏自己就是主屏（没接显示器的机器）时没有可摆的
pub fn place_vdd(pos: super::fit::Pos, align: f64) -> Result<bool, String> {
    use super::fit::Pos;
    let Some(vdd) = vdd_display() else { return Err("虚拟屏还没接上".into()) };
    let all = displays();
    let Some(primary) = all.iter().find(|d| d.attached && d.primary).map(|d| d.name.clone()) else { return Err("找不到主屏".into()) };
    if primary == vdd {
        return Ok(false);
    }
    let rect = |n: &str| -> Option<(i32, i32, i32, i32, DEVMODEW)> {
        let w = wide(n);
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        unsafe { EnumDisplaySettingsW(PCWSTR(w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool().then(|| {
            let p = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
            (p.x, p.y, dm.dmPelsWidth as i32, dm.dmPelsHeight as i32, dm)
        })
    };
    let (px, py, pw, ph, _) = rect(&primary).ok_or("读不到主屏的位置")?;
    let (vx, vy, vw, vh, mut dm) = rect(&vdd).ok_or("读不到虚拟屏的位置")?;
    if pw <= 0 || ph <= 0 || vw <= 0 || vh <= 0 {
        return Err("显示器尺寸不对".into());
    }
    let others: Vec<(i32, i32, i32, i32)> =
        all.iter().filter(|d| d.attached && d.name != primary && d.name != vdd).filter_map(|d| rect(&d.name).map(|r| (r.0, r.1, r.2, r.3))).collect();
    let align = align.clamp(0.0, 1.0);
    let ay = py + ((ph - vh) as f64 * align).round() as i32;
    let ax = px + ((pw - vw) as f64 * align).round() as i32;
    let (mut nx, mut ny) = match pos {
        Pos::Right => (px + pw, ay),
        Pos::Left => (px - vw, ay),
        Pos::Top => (ax, py - vh),
        Pos::Bottom => (ax, py + ph),
    };
    let overlaps = |x: i32, y: i32| others.iter().any(|o| x < o.0 + o.2 && x + vw > o.0 && y < o.1 + o.3 && y + vh > o.1);
    for _ in 0..8 {
        if !overlaps(nx, ny) {
            break;
        }
        match pos {
            Pos::Right => nx += vw,
            Pos::Left => nx -= vw,
            Pos::Top => ny -= vh,
            Pos::Bottom => ny += vh,
        }
    }
    if (vx, vy) == (nx, ny) {
        return Ok(false);
    }
    // 改显示设置的线程要在当前的输入桌面上
    crate::winutil::attach_input_desktop();
    dm.Anonymous1.Anonymous2.dmPosition.x = nx;
    dm.Anonymous1.Anonymous2.dmPosition.y = ny;
    dm.dmFields = DM_POSITION;
    let w = wide(&vdd);
    let r = unsafe { ChangeDisplaySettingsExW(PCWSTR(w.as_ptr()), Some(&dm), Some(HWND::default()), reg_flag() | CDS_NORESET, None) };
    if r.0 != 0 {
        return Err(format!("摆放虚拟屏失败（代码 {}）", r.0));
    }
    let r2 = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, Some(HWND::default()), CDS_TYPE(0), None) };
    if r2.0 != 0 {
        return Err(format!("摆放虚拟屏没生效（代码 {}）", r2.0));
    }
    log::info!("无线副屏已摆到主屏{pos:?}：({nx}, {ny}) {vw}×{vh}");
    Ok(true)
}

/// 换回原来的主屏
pub fn restore_primary() {
    if let Some(name) = ORIG_PRIMARY.lock().unwrap().take() {
        if displays().iter().any(|d| d.attached && d.name == name) {
            if let Err(e) = set_primary(&name) {
                log::warn!("换回原主屏失败：{e}");
            }
        }
    }
}

/// 主屏必须在 (0,0)：把目标挪到原点，其余显示器整体平移，然后一次性生效
fn set_primary(name: &str) -> Result<(), String> {
    // 物理屏被摘着：桌面上只有虚拟屏，它就是主屏；这时候换主屏会把“只有虚拟屏”的排布写进配置库，不做
    if super::blank::detached() {
        return Ok(());
    }
    let pos = |n: &str| -> Option<(i32, i32, DEVMODEW)> {
        let w = wide(n);
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        unsafe { EnumDisplaySettingsW(PCWSTR(w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool().then(|| {
            let p = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
            (p.x, p.y, dm)
        })
    };
    let (ox, oy, _) = pos(name).ok_or("读不到虚拟屏的位置")?;
    // 改显示设置的线程要在当前的输入桌面上
    crate::winutil::attach_input_desktop();
    // 先登记新主屏，再挪其余的
    let mut list: Vec<_> = displays().into_iter().filter(|d| d.attached).collect();
    list.sort_by_key(|d| d.name != name);
    for d in list {
        let Some((x, y, mut dm)) = pos(&d.name) else { continue };
        dm.Anonymous1.Anonymous2.dmPosition.x = x - ox;
        dm.Anonymous1.Anonymous2.dmPosition.y = y - oy;
        dm.dmFields = DM_POSITION;
        let mut flags: CDS_TYPE = reg_flag() | CDS_NORESET;
        if d.name == name {
            flags |= CDS_SET_PRIMARY;
        }
        let w = wide(&d.name);
        let r = unsafe { ChangeDisplaySettingsExW(PCWSTR(w.as_ptr()), Some(&dm), Some(HWND::default()), flags, None) };
        if r.0 != 0 {
            return Err(format!("设置主屏失败（{}，代码 {}）", d.name, r.0));
        }
    }
    unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, Some(HWND::default()), CDS_TYPE(0), None) };
    Ok(())
}

// ---------------- 驱动包分发 ----------------

/// 驱动文件放在本机哪个目录：优先程序目录下的 vdd\（随安装包带），否则 ProgramData\SuperDesk\vdd（按需下载到这里）
pub fn package_dir() -> Option<PathBuf> {
    let local = std::env::current_exe().ok()?.parent()?.join("vdd");
    if local.join("MttVDD.inf").exists() {
        return Some(local);
    }
    let pd = download_dir();
    pd.join("MttVDD.inf").exists().then_some(pd)
}

fn download_dir() -> PathBuf {
    PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into())).join("SuperDesk").join("vdd")
}

/// 从我们自己的服务器按需下载驱动包：`/releases/vdd/manifest.json` 列出文件和哈希，
/// 整份清单用发版私钥签过（签的是 `superdesk-vdd|版本|文件名:哈希;文件名:哈希...`），校验不过就不装
pub fn fetch(server: &str) -> Result<PathBuf, String> {
    let base = format!("{}/releases/vdd", crate::update::http_base(server));
    let text = ureq::get(&format!("{base}/manifest.json"))
        .timeout(std::time::Duration::from_secs(30))
        .call()
        .map_err(|e| format!("服务器上没有虚拟屏驱动包：{e}"))?
        .into_string()
        .map_err(|e| e.to_string())?;
    let m: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let version = m["version"].as_str().unwrap_or_default();
    let files: Vec<(String, String)> = m["files"]
        .as_array()
        .map(|a| a.iter().filter_map(|f| Some((f["name"].as_str()?.to_string(), f["sha256"].as_str()?.to_string()))).collect())
        .unwrap_or_default();
    if files.is_empty() || files.iter().any(|(n, _)| n.contains(['/', '\\']) || n.contains("..")) {
        return Err("驱动包清单不对".into());
    }
    let signed = format!("superdesk-vdd|{version}|{}", files.iter().map(|(n, h)| format!("{n}:{h}")).collect::<Vec<_>>().join(";"));
    crate::update::verify_msg(&signed, m["sig"].as_str().unwrap_or_default()).map_err(|e| format!("{e:#}"))?;
    let dir = download_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (name, sha) in &files {
        crate::update::download(&format!("{base}/{name}"), &dir.join(name), sha).map_err(|e| format!("下载 {name} 失败：{e:#}"))?;
    }
    log::info!("虚拟屏驱动包 {version} 已下载到 {}", dir.display());
    Ok(dir)
}
