//! 组网的虚拟网卡（Linux）：内核自带的 TUN 设备（/dev/net/tun），不用装驱动。
//! 要 root（或 CAP_NET_ADMIN）：装成系统服务时就是 root。地址和 MTU 用 iproute2 的 `ip` 命令配。
//! 网卡不设成常驻的：本进程一退（或关掉组网），文件描述符关闭，网卡自己消失。
//!
//! 开放网段（协议 9.6）由系统转发：
//! - iptables 规则全放在自建的两条链里（filter 表 SUPERDESK-FWD、nat 表 SUPERDESK-NAT），FORWARD / POSTROUTING
//!   里只有一条跳转。每次开网卡、每次改开放网段、卸载时先整条清掉再重建，所以进程被杀、升级、`exit` 没跑到清理
//!   也不会越攒越多；下次启动就清干净。
//! - SUPERDESK-FWD：组网 → 开放网段放行；开放网段回组网只放行已建立的连接，内网主动连进组网的新连接丢掉；
//!   经虚拟网卡的其余转发丢掉；IP 转发是本程序打开的话，其余所有转发也丢掉（原来不转发的机器还是不转发）。
//! - IP 转发（net.ipv4.ip_forward）原来是关的才打开，并写一个标记文件；撤掉开放、下次启动、卸载时看到标记就改回去，
//!   但机器上有容器 / 虚拟机网桥（Docker 等，它们也要转发）时不改回，只在日志里提示。
//! 没有 iptables（或者加规则失败）时不由系统转，退回程序里的用户态 NAT（mesh_nat.rs）。
//!
//! 别人开放的网段的路由用 `ip route add … metric 600` 加：已经有同样的路由就不加（不覆盖、撤掉时也不会删掉别人的）。
use crate::mesh::{Net, Tun, TunHandle, MTU};
use anyhow::{bail, Context, Result};
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;

pub const ADAPTER: &str = "superdesk0";
const DEV: &str = "/dev/net/tun";
/// _IOW('T', 202, int)。x86_64、aarch64 等通用架构上是这个值
const TUNSETIFF: u32 = 0x4004_54ca;
const IFF_TUN: u16 = 0x0001;
/// 读写的就是裸 IP 包，前面不带 4 字节的包信息头
const IFF_NO_PI: u16 = 0x1000;

/// 这台机器能不能组网：有 TUN 设备、本进程是 root
pub fn available() -> bool {
    std::path::Path::new(DEV).exists() && unsafe { libc::geteuid() } == 0
}

fn ip(args: &[&str]) -> Result<()> {
    let out = std::process::Command::new("ip").args(args).output().context("运行 ip 命令失败（没装 iproute2？）")?;
    if !out.status.success() {
        bail!("ip {}：{}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

fn iptables(args: &[&str]) -> Result<()> {
    let out = std::process::Command::new("iptables").args(["-w", "5"]).args(args).output().context("运行 iptables 失败（没装？）")?;
    if !out.status.success() {
        bail!("iptables {}：{}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

const IP_FORWARD: &str = "/proc/sys/net/ipv4/ip_forward";
const CHAIN_FWD: &str = "SUPERDESK-FWD";
const CHAIN_NAT: &str = "SUPERDESK-NAT";
/// 路由的优先级：比系统和别的软件常用的都低，同一网段已经有路由时让着它
const METRIC: &str = "600";

/// “IP 转发是本程序打开的”标记文件（在配置目录里，进程被杀也留着）
fn forward_mark() -> std::path::PathBuf {
    crate::config::path().with_file_name("mesh-ipforward")
}

/// 机器上有没有别的要用转发的东西（容器、虚拟机的网桥）：有就不把 IP 转发改回去
fn others_forwarding() -> Option<String> {
    let rd = std::fs::read_dir("/sys/class/net").ok()?;
    rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).find(|n| {
        ["docker", "br-", "virbr", "cni", "podman", "lxcbr", "lxdbr", "flannel", "cali", "veth"].iter().any(|p| n.starts_with(p))
    })
}

/// 把本程序加的转发规则全撤掉；IP 转发是本程序打开的就改回去。启动、改设置、关网卡、卸载时都调，重复调没事
pub fn cleanup() {
    clear_rules();
    restore_forward();
}

fn clear_rules() {
    let _ = iptables(&["-D", "FORWARD", "-j", CHAIN_FWD]);
    let _ = iptables(&["-F", CHAIN_FWD]);
    let _ = iptables(&["-X", CHAIN_FWD]);
    let _ = iptables(&["-t", "nat", "-D", "POSTROUTING", "-j", CHAIN_NAT]);
    let _ = iptables(&["-t", "nat", "-F", CHAIN_NAT]);
    let _ = iptables(&["-t", "nat", "-X", CHAIN_NAT]);
}

fn restore_forward() {
    let mark = forward_mark();
    if !mark.exists() {
        return;
    }
    let _ = std::fs::remove_file(&mark);
    if let Some(n) = others_forwarding() {
        log::warn!("组网：IP 转发是本程序打开的，但机器上有 {n} 等网桥（容器 / 虚拟机也要转发），不改回；确实不需要时手动 sysctl -w net.ipv4.ip_forward=0");
        return;
    }
    match std::fs::write(IP_FORWARD, "0") {
        Ok(()) => log::info!("组网：IP 转发已改回关闭"),
        Err(e) => log::warn!("组网：把 IP 转发改回关闭失败：{e}"),
    }
}

/// 加转发规则。`opened`：IP 转发是这次打开的
fn install_forward(nets: &[Net], mesh: Net, opened: bool) -> Result<()> {
    let m = mesh.to_string();
    let m = m.as_str();
    let _ = iptables(&["-N", CHAIN_FWD]);
    let _ = iptables(&["-t", "nat", "-N", CHAIN_NAT]);
    iptables(&["-F", CHAIN_FWD])?;
    iptables(&["-t", "nat", "-F", CHAIN_NAT])?;
    for n in nets {
        let n = n.to_string();
        let n = n.as_str();
        iptables(&["-A", CHAIN_FWD, "-i", ADAPTER, "-s", m, "-d", n, "-j", "ACCEPT"])?;
        iptables(&["-t", "nat", "-A", CHAIN_NAT, "-s", m, "-d", n, "-j", "MASQUERADE"])?;
    }
    // 回组网的只放行已建立的连接：开放网段里的机器不能主动连进组网成员
    iptables(&["-A", CHAIN_FWD, "-o", ADAPTER, "-d", m, "-m", "conntrack", "--ctstate", "RELATED,ESTABLISHED", "-j", "ACCEPT"])?;
    iptables(&["-A", CHAIN_FWD, "-o", ADAPTER, "-j", "DROP"])?;
    iptables(&["-A", CHAIN_FWD, "-i", ADAPTER, "-j", "DROP"])?;
    if opened {
        // 转发是本程序为组网打开的：别的网卡之间照旧不转
        iptables(&["-A", CHAIN_FWD, "-j", "DROP"])?;
    }
    if iptables(&["-C", "FORWARD", "-j", CHAIN_FWD]).is_err() {
        iptables(&["-I", "FORWARD", "1", "-j", CHAIN_FWD])?;
    }
    if iptables(&["-t", "nat", "-C", "POSTROUTING", "-j", CHAIN_NAT]).is_err() {
        iptables(&["-t", "nat", "-A", "POSTROUTING", "-j", CHAIN_NAT])?;
    }
    Ok(())
}

/// 系统路由表里的网段（所有路由表，含 VPN 用的策略路由表）。不含默认路由、经本程序网卡的、广播 / 组播类型的
pub fn route_nets() -> Vec<Net> {
    let Ok(out) = std::process::Command::new("ip").args(["-4", "route", "show", "table", "all"]).output() else { return Vec::new() };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut v = Vec::new();
    for line in text.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.is_empty() || t.windows(2).any(|w| w[0] == "dev" && w[1] == ADAPTER) {
            continue;
        }
        let dst = match t[0] {
            "broadcast" | "multicast" | "throw" | "nat" => continue,
            "local" | "unicast" | "unreachable" | "blackhole" | "prohibit" | "anycast" => t.get(1).copied().unwrap_or(""),
            x => x,
        };
        if dst == "default" {
            continue;
        }
        let (a, b) = dst.split_once('/').unwrap_or((dst, "32"));
        if let (Ok(ip), Ok(bits)) = (a.parse::<Ipv4Addr>(), b.parse::<u8>()) {
            if bits > 0 && bits <= 32 && !ip.is_loopback() {
                v.push(Net::of(ip, bits));
            }
        }
    }
    v
}

pub struct LinuxTun {
    file: std::fs::File,
    stop: Arc<AtomicBool>,
    reader: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    routes: std::sync::Mutex<Vec<Net>>,
    /// 现在是不是由系统转发着
    fwd: std::sync::Mutex<bool>,
}

impl Tun for LinuxTun {
    fn send(&self, pkt: &[u8]) {
        // 一次 write 就是一个包；写不进去（队列满）就丢，和真网卡一样
        let _ = (&self.file).write(pkt);
    }

    fn set_routes(&self, nets: &[Net]) -> Result<()> {
        let mut cur = self.routes.lock().unwrap();
        for n in cur.iter().filter(|n| !nets.contains(n)) {
            let n = n.to_string();
            let _ = ip(&["route", "del", n.as_str(), "dev", ADAPTER, "metric", METRIC]);
        }
        let mut now: Vec<Net> = cur.iter().filter(|n| nets.contains(n)).copied().collect();
        let mut err = None;
        let todo: Vec<Net> = nets.iter().filter(|n| !now.contains(n)).copied().collect();
        for n in todo {
            // add 不是 replace：同一网段已经有路由（同样的优先级）就报错不加，不覆盖别人的
            let ns = n.to_string();
            match ip(&["route", "add", ns.as_str(), "dev", ADAPTER, "metric", METRIC]) {
                Ok(()) => now.push(n),
                Err(e) => err = Some(e),
            }
        }
        *cur = now;
        err.map_or(Ok(()), Err)
    }

    fn set_forward(&self, nets: &[Net], mesh: Net) -> Result<bool> {
        let mut f = self.fwd.lock().unwrap();
        // 先清掉上一次的规则（包括进程上次被杀留下的）
        clear_rules();
        *f = false;
        if nets.is_empty() {
            restore_forward();
            return Ok(false);
        }
        let on = std::fs::read_to_string(IP_FORWARD).map(|s| s.trim() == "1").unwrap_or(false);
        // 标记还在 = 上次是本程序打开的，这次照样算本程序打开的
        let opened = !on || forward_mark().exists();
        if !on {
            // 先写标记再打开：中间被杀，下次启动也知道要改回去
            let _ = std::fs::write(forward_mark(), "1");
            if let Err(e) = std::fs::write(IP_FORWARD, "1") {
                let _ = std::fs::remove_file(forward_mark());
                log::warn!("组网：打开 IP 转发失败（{e}），改由程序内的 NAT 转发");
                return Ok(false);
            }
        }
        if let Err(e) = install_forward(nets, mesh, opened) {
            log::warn!("组网：加 iptables 规则失败（{e:#}），改由程序内的 NAT 转发");
            cleanup();
            return Ok(false);
        }
        *f = true;
        Ok(true)
    }
}

impl Drop for LinuxTun {
    fn drop(&mut self) {
        if std::mem::take(&mut *self.fwd.lock().unwrap()) {
            cleanup();
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.reader.lock().unwrap().take() {
            let _ = t.join();
        }
        log::info!("组网：虚拟网卡 {ADAPTER} 已关闭");
    }
}

pub fn open(addr: Ipv4Addr, bits: u8) -> Result<TunHandle> {
    // 上次进程被杀、升级时没撤掉的转发规则先清掉
    cleanup();
    let file = std::fs::OpenOptions::new().read(true).write(true).open(DEV).with_context(|| format!("打不开 {DEV}（内核没有 TUN 支持，或者容器里没给这个设备）"))?;
    // struct ifreq：16 字节的网卡名，后面是个联合体，这里用到的是开头的 short 标志位
    let mut req = [0u8; 40];
    req[..ADAPTER.len()].copy_from_slice(ADAPTER.as_bytes());
    req[16..18].copy_from_slice(&(IFF_TUN | IFF_NO_PI).to_ne_bytes());
    // ioctl 的请求号在 glibc 里是 unsigned long、在 musl 里是 int：按各自的类型转
    if unsafe { libc::ioctl(file.as_raw_fd(), TUNSETIFF as _, req.as_mut_ptr()) } < 0 {
        let e = std::io::Error::last_os_error();
        bail!("创建虚拟网卡失败（{e}）。要 root 权限；{ADAPTER} 被别的进程占着的话先停掉它");
    }
    // replace：上次的地址还在也不报错
    ip(&["addr", "replace", &format!("{addr}/{bits}"), "dev", ADAPTER]).context("给虚拟网卡配地址失败")?;
    ip(&["link", "set", "dev", ADAPTER, "mtu", &MTU.to_string(), "up"]).context("启用虚拟网卡失败")?;
    log::info!("组网：虚拟网卡 {ADAPTER} 已创建，地址 {addr}/{bits}，MTU {MTU}");

    let (tx, rx) = mpsc::channel::<Vec<u8>>(1024);
    let stop = Arc::new(AtomicBool::new(false));
    let (mut rfile, stop2) = (file.try_clone().context("复制网卡句柄失败")?, stop.clone());
    let reader = std::thread::Builder::new()
        .name("mesh-tun".into())
        .spawn(move || {
            let mut buf = vec![0u8; 65536];
            loop {
                // 最多等半秒就看一眼要不要停：read 本身会一直堵着，关网卡时没法叫醒它
                let mut pfd = libc::pollfd { fd: rfile.as_raw_fd(), events: libc::POLLIN, revents: 0 };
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
                match rfile.read(&mut buf) {
                    Ok(0) => break,
                    Ok(len) => match tx.try_send(buf[..len].to_vec()) {
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                        _ => continue, // 队列满了就丢这个包
                    },
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        log::warn!("组网：虚拟网卡读包出错（{e}），停止读取");
                        break;
                    }
                }
            }
        })
        .context("启动读包线程失败")?;
    Ok(TunHandle {
        dev: Arc::new(LinuxTun { file, stop, reader: std::sync::Mutex::new(Some(reader)), routes: Default::default(), fwd: Default::default() }),
        rx,
    })
}
