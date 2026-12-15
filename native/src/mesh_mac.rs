//! 组网的虚拟网卡（macOS）：系统自带的 utun（WireGuard、Tailscale 用的那种三层虚拟网卡），不用装驱动。
//!
//! 难处在权限：创建 utun、配地址、加路由都要 root，而被控端必须跑在用户的图形会话里（录屏、键鼠权限按用户给，
//! 见 service/mac.rs），不能整个改成 root。所以拆成两半：
//! - **组网组件**（`--mesh-helper`，root 身份的 LaunchDaemon，装一次、输一次管理员密码）：只做三件事——
//!   创建 utun 并配上地址、把网卡的文件描述符经本机套接字交给被控端（SCM_RIGHTS）、替它加减路由。
//!   收发包不经过它。它不留网卡的描述符：被控端一退（或关掉组网），描述符关闭，网卡连同路由自己消失。
//! - **被控端**：拿到描述符后自己读写。读到的、写进去的每个包前面有 4 字节的地址族（网络字节序，IPv4 = 2）。
//! 本进程自己就是 root 时（命令行里 sudo 跑）不经组件，直接开。
//!
//! 组件是 root，把来连它的进程当外人防：
//! - 套接字只有安装时的那个用户（和 root）能连：文件权限 0600 + 连上后再核对对端的用户（getpeereid）。
//! - 网卡地址只能是私有地址；路由只能指私有网段、不能和组网自己的网段重叠（和 mesh.rs 的 `check_subnet` 同一套），
//!   所以借它劫持不了默认路由和公网流量。参数都解析成地址 / 网段再拼命令，不经 shell。
//! - 程序本体复制到 /Library/PrivilegedHelperTools（root 所有），不直接跑应用包里那份（用户改得动）。
//!
//! 本机开放网段（协议 9.6）：不打开系统的 IP 转发、不动 pf（都是全局设置），由程序里的用户态 NAT 转（mesh_nat.rs），
//! 所以不实现 `set_forward`，和 Windows 一样。
//! 别人开放的网段的路由用 `route add`：同一网段已经有路由就报错不加（不覆盖别人的）。
use crate::mesh::{Net, Tun, TunHandle, MTU};
use anyhow::{anyhow, bail, Context, Result};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

const LABEL: &str = "local.superdesk.meshd";
const SOCK: &str = "/var/run/local.superdesk.meshd.sock";
const HELPER_DIR: &str = "/Library/PrivilegedHelperTools";
const HELPER_BIN: &str = "/Library/PrivilegedHelperTools/local.superdesk.meshd";
const PLIST: &str = "/Library/LaunchDaemons/local.superdesk.meshd.plist";
const HELPER_LOG: &str = "/var/log/superdesk-meshd.log";
/// 组件同时最多服务这么多条连接（正常只有被控端的一条，界面探测时短暂多一条）
const MAX_CONNS: usize = 8;

// <sys/kern_control.h>、<net/if_utun.h>、<sys/sys_domain.h> 里的常量和结构
const PF_SYSTEM: libc::c_int = 32;
const AF_SYS_CONTROL: u16 = 2;
const SYSPROTO_CONTROL: libc::c_int = 2;
const UTUN_OPT_IFNAME: libc::c_int = 2;
/// _IOWR('N', 3, struct ctl_info)
const CTLIOCGINFO: libc::c_ulong = 0xc064_4e03;
const UTUN_CONTROL: &[u8] = b"com.apple.net.utun_control";
#[repr(C)]
struct CtlInfo {
    ctl_id: u32,
    ctl_name: [u8; 96],
}
#[repr(C)]
struct SockaddrCtl {
    sc_len: u8,
    sc_family: u8,
    ss_sysaddr: u16,
    sc_id: u32,
    sc_unit: u32,
    sc_reserved: [u32; 5],
}
/// 每个包前面的 4 字节：地址族 AF_INET，网络字节序
const HDR_V4: [u8; 4] = [0, 0, 0, 2];

/// 现在开着的那块网卡的名字（utunN，系统分配）：算“本机已经能到的网段”时要把它排除
static IFNAME: Mutex<Option<String>> = Mutex::new(None);
pub fn ifname() -> Option<String> {
    IFNAME.lock().unwrap().clone()
}

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

/// 组件装没装好（连得上就算）。本进程是 root 时不需要组件
pub fn helper_ready() -> bool {
    is_root() || UnixStream::connect(SOCK).is_ok()
}

fn run(bin: &str, args: &[&str]) -> Result<()> {
    let out = std::process::Command::new(bin).args(args).output().with_context(|| format!("运行 {bin} 失败"))?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        let o = String::from_utf8_lossy(&out.stdout);
        bail!("{bin} {}：{}", args.join(" "), if e.trim().is_empty() { o.trim() } else { e.trim() });
    }
    Ok(())
}

// ---------- 要 root 的那一半：建网卡、配地址、加减路由 ----------

fn create_utun() -> Result<(OwnedFd, String)> {
    unsafe {
        let raw = libc::socket(PF_SYSTEM, libc::SOCK_DGRAM, SYSPROTO_CONTROL);
        if raw < 0 {
            bail!("创建 utun 套接字失败（{}）", std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(raw);
        // 被控端会拉起子进程（遮罩、终端）：描述符漏给它们的话，被控端退了网卡还在
        libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC);
        let mut info = CtlInfo { ctl_id: 0, ctl_name: [0; 96] };
        info.ctl_name[..UTUN_CONTROL.len()].copy_from_slice(UTUN_CONTROL);
        if libc::ioctl(raw, CTLIOCGINFO, &mut info as *mut CtlInfo) < 0 {
            bail!("查不到 utun 控制接口（{}）", std::io::Error::last_os_error());
        }
        // sc_unit = 0：让系统挑一个空着的编号（utun0 ～）
        let addr = SockaddrCtl {
            sc_len: std::mem::size_of::<SockaddrCtl>() as u8,
            sc_family: PF_SYSTEM as u8,
            ss_sysaddr: AF_SYS_CONTROL,
            sc_id: info.ctl_id,
            sc_unit: 0,
            sc_reserved: [0; 5],
        };
        if libc::connect(raw, &addr as *const SockaddrCtl as *const libc::sockaddr, std::mem::size_of::<SockaddrCtl>() as libc::socklen_t) < 0 {
            bail!("创建虚拟网卡失败（{}）。要 root 权限", std::io::Error::last_os_error());
        }
        let mut name = [0u8; 32];
        let mut len = name.len() as libc::socklen_t;
        if libc::getsockopt(raw, SYSPROTO_CONTROL, UTUN_OPT_IFNAME, name.as_mut_ptr() as *mut libc::c_void, &mut len) < 0 {
            bail!("读不到虚拟网卡的名字（{}）", std::io::Error::last_os_error());
        }
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let name = String::from_utf8_lossy(&name[..end]).to_string();
        if !name.starts_with("utun") || !name[4..].bytes().all(|b| b.is_ascii_digit()) {
            bail!("系统给的网卡名不对：{name}");
        }
        Ok((fd, name))
    }
}

fn mask_of(bits: u8) -> Ipv4Addr {
    Ipv4Addr::from(if bits == 0 { 0 } else { u32::MAX << (32 - bits.min(32) as u32) })
}

/// 配地址、MTU，加组网网段的路由。utun 是点对点网卡：对端地址填成自己，网段路由另外加
fn configure(name: &str, addr: Ipv4Addr, bits: u8) -> Result<()> {
    let (a, m) = (addr.to_string(), mask_of(bits).to_string());
    run("/sbin/ifconfig", &[name, "inet", &a, &a, "netmask", &m, "mtu", &MTU.to_string(), "up"]).context("给虚拟网卡配地址失败")?;
    let net = Net::of(addr, bits).to_string();
    run("/sbin/route", &["-n", "add", "-net", &net, "-interface", name]).context("加组网网段的路由失败")?;
    Ok(())
}

/// 把指到这块网卡的路由整份换成 `want`：多的加、少的删。`cur` 是现在加着的
fn apply_routes(name: &str, cur: &mut Vec<Net>, want: &[Net]) -> Result<()> {
    for n in cur.iter().filter(|n| !want.contains(n)) {
        let _ = run("/sbin/route", &["-n", "delete", "-net", &n.to_string(), "-interface", name]);
    }
    let mut now: Vec<Net> = cur.iter().filter(|n| want.contains(n)).copied().collect();
    let mut err = None;
    for n in want.iter().filter(|n| !cur.contains(n)) {
        // add 不是 change：同一网段已经有路由就报错不加，不覆盖别人的
        match run("/sbin/route", &["-n", "add", "-net", &n.to_string(), "-interface", name]) {
            Ok(()) => now.push(*n),
            Err(e) => err = Some(e),
        }
    }
    *cur = now;
    err.map_or(Ok(()), Err)
}

// ---------- 经本机套接字传描述符 ----------

fn send_with_fd(sock: RawFd, data: &[u8], fd: RawFd) -> std::io::Result<()> {
    unsafe {
        let mut iov = libc::iovec { iov_base: data.as_ptr() as *mut libc::c_void, iov_len: data.len() };
        let space = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as usize;
        // 用 u64 的数组当缓冲：控制消息头要对齐
        let mut cbuf = vec![0u64; space.div_ceil(8)];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = space as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(c) as *mut RawFd, fd);
        if libc::sendmsg(sock, &msg, 0) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// 收一段数据，连同可能带着的一个描述符
fn recv_with_fd(sock: RawFd, buf: &mut [u8]) -> std::io::Result<(usize, Option<OwnedFd>)> {
    unsafe {
        let mut iov = libc::iovec { iov_base: buf.as_mut_ptr() as *mut libc::c_void, iov_len: buf.len() };
        let space = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as usize;
        let mut cbuf = vec![0u64; space.div_ceil(8)];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = space as _;
        let n = libc::recvmsg(sock, &mut msg, 0);
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut fd = None;
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let raw = std::ptr::read_unaligned(libc::CMSG_DATA(c) as *const RawFd);
                libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC);
                fd = Some(OwnedFd::from_raw_fd(raw));
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
        Ok((n as usize, fd))
    }
}

// ---------- 组网组件（root 的 LaunchDaemon） ----------

static CONNS: AtomicUsize = AtomicUsize::new(0);

fn peer_uid(s: &UnixStream) -> Option<u32> {
    let (mut uid, mut gid) = (0 as libc::uid_t, 0 as libc::gid_t);
    (unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } == 0).then_some(uid)
}

/// 组件主循环：`--mesh-helper --uid <安装它的用户>`
fn helper_main(uid: u32) -> Result<()> {
    if !is_root() {
        bail!("组网组件要以 root 运行（由 launchd 启动）");
    }
    let _ = std::fs::remove_file(SOCK);
    // 先收紧掩码再建：套接字文件一出现就是 0600，中间没有谁都能连的空档
    unsafe { libc::umask(0o177) };
    let l = UnixListener::bind(SOCK).with_context(|| format!("监听 {SOCK} 失败"))?;
    let path = std::ffi::CString::new(SOCK)?;
    if unsafe { libc::chown(path.as_ptr(), uid, 0) } != 0 {
        bail!("改 {SOCK} 的属主失败（{}）", std::io::Error::last_os_error());
    }
    eprintln!("组网组件 {} 已启动，只接受用户 {uid} 的连接", crate::update::VERSION);
    for s in l.incoming() {
        let Ok(s) = s else { continue };
        if !peer_uid(&s).is_some_and(|u| u == uid || u == 0) {
            continue;
        }
        if CONNS.load(Ordering::SeqCst) >= MAX_CONNS {
            continue;
        }
        CONNS.fetch_add(1, Ordering::SeqCst);
        let _ = std::thread::Builder::new().name("mesh-conn".into()).spawn(move || {
            serve(s);
            CONNS.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

/// 一条连接 = 一块网卡。连接断了（被控端退了、关了组网）就把加过的路由撤掉；网卡随被控端手里的描述符关闭而消失
fn serve(s: UnixStream) {
    let Ok(rs) = s.try_clone() else { return };
    let mut rd = BufReader::new(rs);
    let mut w = &s;
    // 网卡名、组网网段
    let mut tun: Option<(String, Net)> = None;
    let mut routes: Vec<Net> = Vec::new();
    loop {
        let mut line = String::new();
        // 一行最多 4K：对端乱发也不会把内存撑大
        match (&mut rd).take(4096).read_line(&mut line) {
            Ok(n) if n > 0 && line.ends_with('\n') => {}
            _ => break,
        }
        let mut it = line.split_whitespace();
        let res: Result<Option<(OwnedFd, String)>> = (|| match it.next() {
            Some("open") => {
                if tun.is_some() {
                    bail!("这条连接已经开过网卡");
                }
                let addr: Ipv4Addr = it.next().and_then(|x| x.parse().ok()).ok_or_else(|| anyhow!("地址不对"))?;
                let bits: u8 = it.next().and_then(|x| x.parse().ok()).filter(|b| (8..=30).contains(b)).ok_or_else(|| anyhow!("前缀长度不对"))?;
                // 只给私有地址：组网的网段由服务器定，但一定在私有地址里
                crate::mesh::check_subnet(&format!("{addr}/32"), None, false).map_err(|e| anyhow!(e))?;
                let (fd, name) = create_utun()?;
                configure(&name, addr, bits)?;
                eprintln!("已创建 {name}，地址 {addr}/{bits}");
                tun = Some((name.clone(), Net::of(addr, bits)));
                Ok(Some((fd, name)))
            }
            Some("routes") => {
                let (name, mesh) = tun.as_ref().ok_or_else(|| anyhow!("还没开网卡"))?;
                let mut want = Vec::new();
                for x in it.next().unwrap_or("").split(',').filter(|x| !x.is_empty()) {
                    want.push(crate::mesh::check_subnet(x, Some(*mesh), false).map_err(|e| anyhow!(e))?);
                }
                if want.len() > crate::mesh::MAX_SUBNETS * 8 {
                    bail!("路由太多");
                }
                apply_routes(name, &mut routes, &want)?;
                Ok(None)
            }
            _ => bail!("不认识的命令"),
        })();
        let sent = match res {
            // 描述符随这一行回复交过去；交完本进程这份就关（fd 离开作用域）
            Ok(Some((fd, name))) => send_with_fd(s.as_raw_fd(), format!("ok {name}\n").as_bytes(), fd.as_raw_fd()),
            Ok(None) => w.write_all(b"ok\n"),
            Err(e) => w.write_all(format!("err {}\n", format!("{e:#}").replace('\n', " ")).as_bytes()),
        };
        if sent.is_err() {
            break;
        }
    }
    if let Some((name, _)) = tun {
        let _ = apply_routes(&name, &mut routes, &[]);
        eprintln!("{name} 的连接已断开");
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// 装组件（要 root）：`--mesh-helper-install <用户>`。重复装就是升级
fn install_helper(uid: u32) -> Result<()> {
    if !is_root() {
        bail!("安装组网组件要管理员权限");
    }
    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(HELPER_DIR)?;
    // 先写到旁边再改名：正在跑的旧组件不受影响，也不会留下写了一半的程序
    let tmp = format!("{HELPER_BIN}.new");
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(&exe, &tmp).with_context(|| format!("复制 {} 失败", exe.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    let path = std::ffi::CString::new(tmp.as_str())?;
    unsafe { libc::chown(path.as_ptr(), 0, 0) };
    // 下载来的应用带着隔离标记，复制时会跟过来
    let _ = run("/usr/bin/xattr", &["-c", &tmp]);
    std::fs::rename(&tmp, HELPER_BIN)?;
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{bin}</string><string>--mesh-helper</string><string>--uid</string><string>{uid}</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>StandardErrorPath</key><string>{HELPER_LOG}</string>
</dict></plist>
"#,
        bin = xml(HELPER_BIN),
    );
    std::fs::write(PLIST, body).with_context(|| format!("写入 {PLIST} 失败"))?;
    std::fs::set_permissions(PLIST, std::fs::Permissions::from_mode(0o644))?;
    let _ = run("/bin/launchctl", &["bootout", &format!("system/{LABEL}")]);
    // 卸载是异步的，旧的还没走干净时加载会报错：等一下、重试几次（和 service/mac.rs 一样）
    let mut last = None;
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        match run("/bin/launchctl", &["bootstrap", "system", PLIST]) {
            Ok(()) => {
                last = None;
                break;
            }
            Err(e) => last = Some(e),
        }
    }
    if let Some(e) = last {
        return Err(e.context("launchctl 加载组网组件失败"));
    }
    // 等它把套接字建好再返回：界面紧接着就要连
    for _ in 0..20 {
        if std::path::Path::new(SOCK).exists() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    bail!("组网组件装上了但没有起来，看 {HELPER_LOG}")
}

/// 卸组件（要 root）：`--mesh-helper-uninstall`
fn uninstall_helper() -> Result<()> {
    if !is_root() {
        bail!("卸载组网组件要管理员权限");
    }
    let _ = run("/bin/launchctl", &["bootout", &format!("system/{LABEL}")]);
    for p in [PLIST, HELPER_BIN, SOCK] {
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

/// 命令行入口：是组件相关的参数就处理掉并返回结果，不是返回 None
pub fn cli(args: &[String]) -> Option<Result<()>> {
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).and_then(|x| x.parse::<u32>().ok());
    if args.iter().any(|a| a == "--mesh-helper") {
        return Some(after("--uid").ok_or_else(|| anyhow!("缺 --uid")).and_then(helper_main));
    }
    if args.iter().any(|a| a == "--mesh-helper-install") {
        return Some(after("--mesh-helper-install").ok_or_else(|| anyhow!("用法：--mesh-helper-install <用户编号>")).and_then(install_helper));
    }
    if args.iter().any(|a| a == "--mesh-helper-uninstall") {
        return Some(uninstall_helper());
    }
    None
}

/// 界面里点“安装组网组件”：弹系统的管理员密码框，以 root 跑一次 `--mesh-helper-install`
pub fn install_helper_elevated() -> Result<()> {
    let exe = crate::service::mac::agent_program()?;
    let uid = unsafe { libc::getuid() };
    // 程序路径和用户编号当参数传进脚本（quoted form 负责转义），不拼进脚本文本
    let out = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "do shell script (quoted form of item 1 of argv) & \" --mesh-helper-install \" & (item 2 of argv) with prompt \"SuperDesk 要安装组网组件（用来创建虚拟网卡）。\" with administrator privileges",
            "-e",
            "end run",
        ])
        .arg(&exe)
        .arg(uid.to_string())
        .output()
        .context("运行 osascript 失败")?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        if e.contains("-128") {
            bail!("已取消");
        }
        bail!("安装组网组件失败：{}", e.trim());
    }
    log::info!("组网：组网组件已安装");
    Ok(())
}

// ---------- 被控端这一半 ----------

/// macOS 都有 utun，所以总是“支持”；缺的只可能是组网组件，那个在开网卡时报出来、界面上给安装按钮
pub fn available() -> bool {
    true
}

/// 给组件发一行、读一行回复
fn ask(s: &UnixStream, line: &str) -> Result<()> {
    let mut w = s;
    w.write_all(line.as_bytes()).context("组网组件的连接断了")?;
    let (mut out, mut b) = (Vec::new(), [0u8; 1]);
    let mut r = s;
    while r.read(&mut b).context("组网组件没有回复")? == 1 && b[0] != b'\n' && out.len() < 4096 {
        out.push(b[0]);
    }
    reply(&String::from_utf8_lossy(&out)).map(|_| ())
}
/// `ok [内容]` → 内容；`err 原因` → 错误
fn reply(line: &str) -> Result<String> {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix("ok") {
        return Ok(rest.trim().to_string());
    }
    bail!("组网组件：{}", line.strip_prefix("err").unwrap_or(line).trim())
}

fn open_via_helper(addr: Ipv4Addr, bits: u8) -> Result<(OwnedFd, String, UnixStream)> {
    let s = UnixStream::connect(SOCK).map_err(|_| anyhow!("还没装组网组件：Mac 上创建虚拟网卡要管理员权限，在“组网”页点“安装组网组件”（只用装一次）"))?;
    let t = Some(std::time::Duration::from_secs(15));
    let _ = s.set_read_timeout(t);
    let _ = s.set_write_timeout(t);
    (&s).write_all(format!("open {addr} {bits}\n").as_bytes()).context("组网组件的连接断了")?;
    let mut buf = [0u8; 512];
    let (n, fd) = recv_with_fd(s.as_raw_fd(), &mut buf).context("组网组件没有回复")?;
    let name = reply(&String::from_utf8_lossy(&buf[..n]))?;
    let fd = fd.ok_or_else(|| anyhow!("组网组件没有把网卡交过来"))?;
    Ok((fd, name, s))
}

pub struct MacTun {
    fd: OwnedFd,
    name: String,
    /// 和组网组件的那条连接（加减路由用；它断了组件会撤路由）。本进程是 root、自己开的网卡时没有
    ctl: Option<Mutex<UnixStream>>,
    routes: Mutex<Vec<Net>>,
    stop: Arc<AtomicBool>,
    reader: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Tun for MacTun {
    fn send(&self, pkt: &[u8]) {
        if pkt.first().map(|b| b >> 4) != Some(4) {
            return;
        }
        // 4 字节地址族 + 包，一次 writev 就是一个包；写不进去就丢，和真网卡一样
        let iov = [
            libc::iovec { iov_base: HDR_V4.as_ptr() as *mut libc::c_void, iov_len: HDR_V4.len() },
            libc::iovec { iov_base: pkt.as_ptr() as *mut libc::c_void, iov_len: pkt.len() },
        ];
        unsafe { libc::writev(self.fd.as_raw_fd(), iov.as_ptr(), 2) };
    }

    fn set_routes(&self, nets: &[Net]) -> Result<()> {
        let mut cur = self.routes.lock().unwrap();
        match &self.ctl {
            None => apply_routes(&self.name, &mut cur, nets),
            Some(c) => {
                let list = nets.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",");
                // 组件那边出错时可能只加上了一部分：记成空的，下次整份重发，它那边按自己记的补齐
                *cur = Vec::new();
                ask(&c.lock().unwrap(), &format!("routes {list}\n"))?;
                *cur = nets.to_vec();
                Ok(())
            }
        }
    }
}

impl Drop for MacTun {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.reader.lock().unwrap().take() {
            let _ = t.join();
        }
        *IFNAME.lock().unwrap() = None;
        log::info!("组网：虚拟网卡 {} 已关闭", self.name);
    }
}

pub fn open(addr: Ipv4Addr, bits: u8) -> Result<TunHandle> {
    let (fd, name, ctl) = if is_root() {
        let (fd, name) = create_utun()?;
        configure(&name, addr, bits)?;
        (fd, name, None)
    } else {
        let (fd, name, s) = open_via_helper(addr, bits)?;
        (fd, name, Some(Mutex::new(s)))
    };
    log::info!("组网：虚拟网卡 {name} 已创建，地址 {addr}/{bits}，MTU {MTU}");
    *IFNAME.lock().unwrap() = Some(name.clone());

    let (tx, rx) = mpsc::channel::<Vec<u8>>(1024);
    let stop = Arc::new(AtomicBool::new(false));
    let (rfd, stop2) = (fd.try_clone().context("复制网卡句柄失败")?, stop.clone());
    let reader = std::thread::Builder::new()
        .name("mesh-tun".into())
        .spawn(move || {
            let mut buf = vec![0u8; 65536];
            loop {
                // 最多等半秒就看一眼要不要停：read 本身会一直堵着，关网卡时没法叫醒它
                let mut pfd = libc::pollfd { fd: rfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                let n = unsafe { libc::poll(&mut pfd, 1, 500) };
                if stop2.load(Ordering::SeqCst) {
                    break;
                }
                if n < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    log::warn!("组网：等虚拟网卡的包出错，停止读取");
                    break;
                }
                if n == 0 || pfd.revents & libc::POLLIN == 0 {
                    if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                        log::warn!("组网：虚拟网卡不可用了，停止读取");
                        break;
                    }
                    continue;
                }
                let len = unsafe { libc::read(rfd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if len < 0 {
                    let e = std::io::Error::last_os_error();
                    if e.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    log::warn!("组网：虚拟网卡读包出错（{e}），停止读取");
                    break;
                }
                let len = len as usize;
                // 只要 IPv4：前 4 字节是地址族，系统自己发的 IPv6 包（邻居发现之类）丢掉
                if len <= 4 || buf[..4] != HDR_V4 {
                    continue;
                }
                if let Err(mpsc::error::TrySendError::Closed(_)) = tx.try_send(buf[4..len].to_vec()) {
                    break; // 队列满了只丢这个包
                }
            }
        })
        .context("启动读包线程失败")?;
    Ok(TunHandle { dev: Arc::new(MacTun { fd, name, ctl, routes: Default::default(), stop, reader: Mutex::new(Some(reader)) }), rx })
}

/// `netstat -rn -f inet` 里的一个目的地址 → 网段。系统把末尾的 0 省掉：`10.8/16`、`192.168.1`（= /24）、`127`（= /8）
fn parse_dest(dst: &str) -> Option<Net> {
    let (a, b) = match dst.split_once('/') {
        Some((a, b)) => (a, Some(b.parse::<u8>().ok()?)),
        None => (dst, None),
    };
    let parts: Vec<u8> = a.split('.').map(|x| x.parse::<u8>()).collect::<Result<_, _>>().ok()?;
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut o = [0u8; 4];
    o[..parts.len()].copy_from_slice(&parts);
    let bits = b.unwrap_or(parts.len() as u8 * 8);
    let ip = Ipv4Addr::from(o);
    (bits > 0 && bits <= 32 && !ip.is_loopback() && !ip.is_multicast() && !ip.is_broadcast() && !ip.is_link_local()).then(|| Net::of(ip, bits))
}

/// 路由表文本 → 网段。不含默认路由、经 `skip` 这块网卡的、邻居表项（标志里带 L：局域网里一台台机器的条目）
fn parse_routes(text: &str, skip: Option<&str>) -> Vec<Net> {
    text.lines()
        .filter_map(|line| {
            let t: Vec<&str> = line.split_whitespace().collect();
            if t.len() < 4 || t[0] == "default" || t[2].contains('L') || Some(t[3]) == skip {
                return None;
            }
            parse_dest(t[0])
        })
        .collect()
}

/// 系统路由表里的网段（VPN、静态路由）。经本程序网卡的不算
pub fn route_nets() -> Vec<Net> {
    let Ok(out) = std::process::Command::new("/usr/sbin/netstat").args(["-rn", "-f", "inet"]).output() else { return Vec::new() };
    parse_routes(&String::from_utf8_lossy(&out.stdout), ifname().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netstat_routes() {
        let text = "Routing tables\n\nInternet:\nDestination        Gateway            Flags               Netif Expire\n\
default            192.168.3.1        UGScg                 en0\n\
10.8/16            10.8.0.1           UGSc                utun4\n\
10.126/16          utun7              USc                 utun7\n\
127                127.0.0.1          UCS                   lo0\n\
169.254            link#11            UCS                   en0      !\n\
192.168.3          link#11            UCS                   en0      !\n\
192.168.3.1        a0:b1:c2:d3:e4:f5  UHLWIir               en0   1183\n\
172.20.1.5/32      10.8.0.1           UGSc                utun4\n\
224.0.0/4          link#11            UmCS                  en0      !\n";
        let v = parse_routes(text, Some("utun7"));
        let s: Vec<String> = v.iter().map(|n| n.to_string()).collect();
        assert_eq!(s, ["10.8.0.0/16", "192.168.3.0/24", "172.20.1.5/32"]);
    }

    #[test]
    fn replies() {
        assert_eq!(reply("ok utun5\n").unwrap(), "utun5");
        assert_eq!(reply("ok").unwrap(), "");
        assert!(reply("err 地址不对").unwrap_err().to_string().contains("地址不对"));
        assert!(reply("").is_err());
    }
}
