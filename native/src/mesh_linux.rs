//! 组网的虚拟网卡（Linux）：内核自带的 TUN 设备（/dev/net/tun），不用装驱动。
//! 要 root（或 CAP_NET_ADMIN）：装成系统服务时就是 root。地址和 MTU 用 iproute2 的 `ip` 命令配。
//! 网卡不设成常驻的：本进程一退（或关掉组网），文件描述符关闭，网卡自己消失。
//!
//! 开放网段（协议 9.6）由系统转发：打开 IP 转发（net.ipv4.ip_forward，原来是关的，不再开放时改回去），
//! 用 iptables 对“组网网段 → 开放网段”的流量做源地址伪装（MASQUERADE），并在 FORWARD 链里放行这两个方向
//! （有的机器 FORWARD 默认丢弃，比如装了 Docker 的）。规则在不再开放、关网卡、进程退出时删掉。
//! 没有 iptables（或者加规则失败）时不由系统转，退回程序里的用户态 NAT（mesh_nat.rs）。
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

fn iptables(args: &[String]) -> Result<()> {
    let out = std::process::Command::new("iptables").args(["-w", "5"]).args(args).output().context("运行 iptables 失败（没装？）")?;
    if !out.status.success() {
        bail!("iptables {}：{}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

const IP_FORWARD: &str = "/proc/sys/net/ipv4/ip_forward";

#[derive(Default)]
struct Fwd {
    /// 加上的规则（-A / -I 之后的部分，删的时候换成 -D）
    rules: Vec<Vec<String>>,
    /// ip_forward 是本进程打开的：不再开放时改回 0
    set_forward: bool,
}
impl Fwd {
    fn clear(&mut self) {
        for r in self.rules.drain(..).rev() {
            let mut d = r.clone();
            if let Some(i) = d.iter().position(|x| x == "-A" || x == "-I") {
                d[i] = "-D".into();
                // -I 链名 位置：删的时候不要位置
                if r[i] == "-I" && d.get(i + 2).is_some_and(|x| x.parse::<u32>().is_ok()) {
                    d.remove(i + 2);
                }
            }
            if let Err(e) = iptables(&d) {
                log::warn!("组网：删 iptables 规则失败：{e:#}");
            }
        }
        if std::mem::take(&mut self.set_forward) {
            let _ = std::fs::write(IP_FORWARD, "0");
            log::info!("组网：IP 转发已改回关闭");
        }
    }
}

pub struct LinuxTun {
    file: std::fs::File,
    stop: Arc<AtomicBool>,
    reader: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    routes: std::sync::Mutex<Vec<Net>>,
    fwd: std::sync::Mutex<Fwd>,
}

impl Tun for LinuxTun {
    fn send(&self, pkt: &[u8]) {
        // 一次 write 就是一个包；写不进去（队列满）就丢，和真网卡一样
        let _ = (&self.file).write(pkt);
    }

    fn set_routes(&self, nets: &[Net]) -> Result<()> {
        let mut cur = self.routes.lock().unwrap();
        let mut err = None;
        for n in cur.iter().filter(|n| !nets.contains(n)) {
            let n = n.to_string();
            let _ = ip(&["route", "del", n.as_str(), "dev", ADAPTER]);
        }
        let mut now = Vec::new();
        for n in nets {
            let ns = n.to_string();
            match ip(&["route", "replace", ns.as_str(), "dev", ADAPTER]) {
                Ok(()) => now.push(*n),
                Err(e) => err = Some(e),
            }
        }
        *cur = now;
        err.map_or(Ok(()), Err)
    }

    fn set_forward(&self, nets: &[Net], mesh: Net) -> Result<bool> {
        let mut f = self.fwd.lock().unwrap();
        f.clear();
        if nets.is_empty() {
            return Ok(false);
        }
        let on = std::fs::read_to_string(IP_FORWARD).map(|s| s.trim() == "1").unwrap_or(false);
        if !on {
            if let Err(e) = std::fs::write(IP_FORWARD, "1") {
                log::warn!("组网：打开 IP 转发失败（{e}），改由程序内的 NAT 转发");
                return Ok(false);
            }
            f.set_forward = true;
        }
        fn sv(v: &[&str]) -> Vec<String> {
            v.iter().map(|x| x.to_string()).collect()
        }
        let m = mesh.to_string();
        let m = m.as_str();
        let mut rules = vec![sv(&["-I", "FORWARD", "1", "-o", ADAPTER, "-d", m, "-m", "conntrack", "--ctstate", "RELATED,ESTABLISHED", "-j", "ACCEPT"])];
        for n in nets {
            let n = n.to_string();
            let n = n.as_str();
            rules.push(sv(&["-t", "nat", "-A", "POSTROUTING", "-s", m, "-d", n, "-j", "MASQUERADE"]));
            rules.push(sv(&["-I", "FORWARD", "1", "-i", ADAPTER, "-s", m, "-d", n, "-j", "ACCEPT"]));
        }
        for r in rules {
            if let Err(e) = iptables(&r) {
                log::warn!("组网：加 iptables 规则失败（{e:#}），改由程序内的 NAT 转发");
                f.clear();
                return Ok(false);
            }
            f.rules.push(r);
        }
        Ok(true)
    }
}

impl Drop for LinuxTun {
    fn drop(&mut self) {
        self.fwd.lock().unwrap().clear();
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.reader.lock().unwrap().take() {
            let _ = t.join();
        }
        log::info!("组网：虚拟网卡 {ADAPTER} 已关闭");
    }
}

pub fn open(addr: Ipv4Addr, bits: u8) -> Result<TunHandle> {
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
