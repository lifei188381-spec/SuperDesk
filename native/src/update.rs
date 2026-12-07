//! 在线升级：定时到服务器取 /releases/latest.json，发现新版本就下载、校验、替换自己。
//!
//! 清单里每个平台的安装包都带 Ed25519 签名，公钥在编译时内置进程序。
//! 签的是 “superdesk-update|版本|平台|文件 SHA-256”，所以服务器被人动了手脚也推不了假包，
//! 也不能把旧版本的包冒充成新版本。没有内置公钥的开发版不会自动升级。
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const PUBKEY: Option<&str> = option_env!("SUPERDESK_UPDATE_PUBKEY");

pub const PLATFORM: &str = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "macos-aarch64"
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    "macos-x86_64"
} else if cfg!(all(windows, feature = "win7", target_arch = "x86_64")) {
    // Windows 7 兼容版有自己的升级包：绝不能被普通 Windows 版覆盖（那个在 Windows 7 上启动不了）
    "windows7-x86_64"
} else if cfg!(all(windows, feature = "win7", target_arch = "x86")) {
    "windows7-x86"
} else if cfg!(all(windows, target_arch = "x86_64")) {
    "windows-x86_64"
} else {
    "unknown"
};

/// ws://主机:端口 → http://主机:端口
pub fn http_base(server: &str) -> String {
    let s = server.trim_end_matches('/');
    if let Some(r) = s.strip_prefix("wss://") {
        format!("https://{r}")
    } else if let Some(r) = s.strip_prefix("ws://") {
        format!("http://{r}")
    } else {
        s.to_string()
    }
}

fn parse_ver(v: &str) -> Vec<u64> {
    v.split('.').map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)).collect()
}

pub fn newer(remote: &str, local: &str) -> bool {
    parse_ver(remote) > parse_ver(local)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(60)).build()
}

/// 取清单。界面也用它来显示“最新版本”
pub fn fetch_manifest(server: &str) -> Result<Value> {
    let url = format!("{}/releases/latest.json", http_base(server));
    let text = agent().get(&url).call().map_err(|e| anyhow!("取升级清单失败：{e}"))?.into_string()?;
    Ok(serde_json::from_str(&text)?)
}

fn verify(version: &str, sha256: &str, sig_b64: &str) -> Result<()> {
    verify_msg(&format!("superdesk-update|{version}|{PLATFORM}|{sha256}"), sig_b64)
}

/// 用内置公钥校验一段文字的签名（升级包和插件都用它：签的是“种类|版本|平台|文件哈希”）
pub fn verify_msg(msg: &str, sig_b64: &str) -> Result<()> {
    let pk = PUBKEY.filter(|s| !s.is_empty()).context("这个版本没有内置公钥，不能校验签名")?;
    let b64 = base64::engine::general_purpose::STANDARD;
    let pk: [u8; 32] = b64.decode(pk)?.try_into().map_err(|_| anyhow!("内置公钥长度不对"))?;
    let sig: [u8; 64] = b64.decode(sig_b64)?.try_into().map_err(|_| anyhow!("签名长度不对"))?;
    VerifyingKey::from_bytes(&pk)?
        .verify_strict(msg.as_bytes(), &Signature::from_bytes(&sig))
        .map_err(|_| anyhow!("签名校验失败，拒绝安装"))
}

pub fn download(url: &str, to: &Path, expect_sha: &str) -> Result<()> {
    let mut reader = agent().get(url).call().map_err(|e| anyhow!("下载升级包失败：{e}"))?.into_reader();
    let mut f = std::fs::File::create(to)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        f.write_all(&buf[..n])?;
    }
    f.flush()?;
    let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if !got.eq_ignore_ascii_case(expect_sha) {
        let _ = std::fs::remove_file(to);
        bail!("升级包内容和清单对不上（下载损坏或被篡改）");
    }
    Ok(())
}

/// 检查一次。有新版本且安装成功时不会返回（进程重启）；返回 Ok(false) 表示已是最新
pub fn check_once(server: &str) -> Result<bool> {
    // 借同内网的桥上线的设备，自己是连不到服务器的：升级清单和安装包也要经桥去取。
    // （以前没走桥，这类设备永远停在装机时的版本，后来修的问题一个都享受不到）
    let eff = crate::signaling::effective_server();
    let server = if eff.is_empty() { server } else { eff.as_str() };
    let m = fetch_manifest(server)?;
    let version = m["version"].as_str().context("清单缺少 version")?;
    if !newer(version, VERSION) {
        return Ok(false);
    }
    let entry = &m["files"][PLATFORM];
    let (Some(file), Some(sha), Some(sig)) = (entry["update"].as_str(), entry["sha256"].as_str(), entry["sig"].as_str()) else {
        bail!("新版本 {version} 没有适用于 {PLATFORM} 的升级包");
    };
    // 先验签名再下载：签名不对的包连下都不下
    verify(version, sha, sig)?;
    // 文件名只取最后一段，不让清单把请求指到别的地方去
    let file = file.rsplit('/').next().unwrap_or(file);
    let url = format!("{}/releases/{}", http_base(server), file);
    log::info!("发现新版本 {version}（当前 {VERSION}），开始下载 {file}");
    let exe = std::env::current_exe()?;
    let tmp = staging_dir(&exe)?;
    let pkg = tmp.join(file);
    download(&url, &pkg, sha)?;
    log::info!("升级包校验通过，开始替换");
    apply(&exe, &pkg, version)?;
    Ok(true)
}

/// 升级包临时放哪：和安装位置在同一个盘上，替换时才能原子改名
fn staging_dir(exe: &Path) -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = bundle_of(exe)?.parent().context("找不到应用所在目录")?.to_path_buf();
    #[cfg(not(target_os = "macos"))]
    let base = exe.parent().context("找不到程序所在目录")?.to_path_buf();
    let d = base.join(".superdesk-update");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).with_context(|| format!("安装位置不可写：{}", base.display()))?;
    Ok(d)
}

#[cfg(target_os = "macos")]
fn bundle_of(exe: &Path) -> Result<PathBuf> {
    // 被控端跑在包内的后台组件里，要换的是最外层那个 .app
    exe.ancestors()
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("app"))
        .last()
        .map(Path::to_path_buf)
        .context("不是从 .app 应用包里运行的，跳过自动升级")
}

/// macOS：升级包是整个 SuperDesk.app 的 zip。解开、确认签名完好、和旧的互换，然后请 launchd 重启被控端
#[cfg(target_os = "macos")]
fn apply(exe: &Path, pkg: &Path, _version: &str) -> Result<()> {
    use std::process::Command;
    let app = bundle_of(exe)?;
    let tmp = pkg.parent().unwrap();
    let ok = Command::new("ditto").args(["-x", "-k"]).arg(pkg).arg(tmp).status()?.success();
    let new_app = tmp.join("SuperDesk.app");
    if !ok || !new_app.exists() {
        bail!("解开升级包失败");
    }
    if !Command::new("codesign").args(["--verify", "--deep", "--strict"]).arg(&new_app).status()?.success() {
        bail!("新版本的代码签名不完整，放弃升级");
    }
    let old = tmp.join("old.app");
    std::fs::rename(&app, &old).context("挪开旧版本失败")?;
    if let Err(e) = std::fs::rename(&new_app, &app) {
        let _ = std::fs::rename(&old, &app);
        return Err(e).context("放入新版本失败，已恢复旧版本");
    }
    let _ = std::fs::remove_dir_all(tmp);
    log::info!("新版本已就位，重启被控端");
    // 这是主动退出：拿掉运行标记，下次启动不算“非正常退出”
    crate::flight::clear_run_marker();
    // 请 launchd 直接换一份新的；它不肯时才以非零码退出、指望登录自启项的 KeepAlive 拉起来
    if let Err(e) = crate::service::mac::kickstart_self() {
        log::warn!("让 launchd 重启被控端没成功（{e}），退出等登录自启项拉起");
    }
    std::process::exit(75);
}

/// Windows：升级包就是新的 exe。正在运行的 exe 不能覆盖但可以改名，所以先把自己改名再放入新的，然后重启服务
#[cfg(windows)]
fn apply(exe: &Path, pkg: &Path, version: &str) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let old = exe.with_extension("old.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).context("挪开旧版本失败")?;
    if let Err(e) = std::fs::copy(pkg, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(e).context("放入新版本失败，已恢复旧版本");
    }
    let _ = std::fs::remove_dir_all(pkg.parent().unwrap());
    crate::setup_win::set_display_version(version);
    log::info!("新版本已就位，重启服务");
    std::process::Command::new("cmd")
        .args(["/c", "net stop SuperDeskAgent & net start SuperDeskAgent"])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .context("重启服务失败")?;
    // 等服务管理器来停我们
    std::thread::sleep(Duration::from_secs(30));
    Ok(())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn apply(_exe: &Path, _pkg: &Path, _version: &str) -> Result<()> {
    bail!("当前平台不支持自动升级")
}

/// 后台线程：启动 1 分钟后查一次，之后每小时查一次。`server` 每次重新读取，改了服务器地址也能跟上
fn trigger_file() -> std::path::PathBuf {
    crate::config::path().with_file_name("update-now")
}

/// 服务器说有新版本了：留个记号，让负责升级的线程（Windows 上在系统服务里，是另一个进程）马上去查
pub fn request_check(version: &str) {
    if newer(version, VERSION) {
        log::info!("服务器通知有新版本 {version}（当前 {VERSION}）");
        let _ = std::fs::write(trigger_file(), version);
    }
}

/// 后台线程：启动 30 秒后查一次；之后收到服务器通知立刻查，没有通知也每 10 分钟查一次。
/// 正在被远程控制时先不升级（升级要重启被控端，会把对方踢下线），等会话结束再说。
/// `server` 每次重新读取，改了服务器地址也能跟上
pub fn spawn_checker(server: impl Fn() -> String + Send + 'static) {
    std::thread::spawn(move || {
        // 上一次升级留下的旧文件
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::fs::remove_file(exe.with_extension("old.exe"));
        }
        let _ = std::fs::remove_file(trigger_file());
        let mut last = std::time::Instant::now() - Duration::from_secs(600 - 30);
        let mut wanted = false;
        // 因为“正有人在用”而推迟升级是从什么时候开始的；最多推迟 12 小时
        let mut busy_since: Option<std::time::Instant> = None;
        // 连续失败了几次
        let mut failures = 0u32;
        loop {
            std::thread::sleep(Duration::from_secs(5));
            if trigger_file().exists() {
                let _ = std::fs::remove_file(trigger_file());
                wanted = true;
            }
            if !wanted && last.elapsed() < Duration::from_secs(600) {
                continue;
            }
            // 有人正在远控：等会话结束。状态文件超过 30 秒没更新说明被控端已经不在了，那就不用等
            let st = crate::status::read();
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            // 隧道上有连接开着（比如有人正经隧道连着远程桌面）也一样等：升级重启会把这些连接全部掐断。
            // 一直有人用的话最多等 12 小时，免得永远升不了级
            let busy = st["sessions"].as_u64().unwrap_or(0) > 0 || st["tunnelConns"].as_u64().unwrap_or(0) > 0;
            if busy && now.saturating_sub(st["ts"].as_u64().unwrap_or(0)) < 30 {
                let since = *busy_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() < Duration::from_secs(12 * 3600) {
                    continue;
                }
                log::info!("已经因为有人在用而推迟升级 12 小时，不再等了");
            }
            busy_since = None;
            (wanted, last) = (false, std::time::Instant::now());
            let s = server();
            if !s.is_empty() {
                match check_once(&s) {
                    Ok(_) => failures = 0,
                    Err(e) => {
                        log::warn!("检查升级：{e:#}");
                        // 网络不稳的机器上，取清单或下载升级包经常中途断掉。以前失败一次要等 10 分钟才再试，
                        // 表现出来就是“别的机器十几秒就升完了，这台老是升不动”。改成 1 分钟后重试，连续失败 5 次再回到 10 分钟一查
                        failures += 1;
                        if failures <= 5 {
                            last = std::time::Instant::now() - Duration::from_secs(600 - 60);
                        }
                    }
                }
            }
        }
    });
}
