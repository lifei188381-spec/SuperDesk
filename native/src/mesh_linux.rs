//! 组网的虚拟网卡（Linux）：内核自带的 TUN 设备（/dev/net/tun），不用装驱动。
//! 要 root（或 CAP_NET_ADMIN）：装成系统服务时就是 root。地址和 MTU 用 iproute2 的 `ip` 命令配。
//! 网卡不设成常驻的：本进程一退（或关掉组网），文件描述符关闭，网卡自己消失。
use crate::mesh::{Tun, TunHandle, MTU};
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

pub struct LinuxTun {
    file: std::fs::File,
    stop: Arc<AtomicBool>,
    reader: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Tun for LinuxTun {
    fn send(&self, pkt: &[u8]) {
        // 一次 write 就是一个包；写不进去（队列满）就丢，和真网卡一样
        let _ = (&self.file).write(pkt);
    }
}

impl Drop for LinuxTun {
    fn drop(&mut self) {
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
    Ok(TunHandle { dev: Arc::new(LinuxTun { file, stop, reader: std::sync::Mutex::new(Some(reader)) }), rx })
}
