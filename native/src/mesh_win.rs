//! 组网的虚拟网卡，Windows 一侧：Wintun（https://www.wintun.net/，WireGuard 用的那个三层虚拟网卡）。
//!
//! - `wintun.dll` 编译时有就打进程序（native/win/wintun-amd64.dll，见 build.rs 的 `sd_wintun`），运行时释放到
//!   程序所在目录再加载；没打进去的构建，程序旁边放了一份 `wintun.dll` 也认。两种都没有 = 这台不支持组网。
//!   只从程序所在目录加载：工作进程是 SYSTEM 身份，不能去加载普通用户写得动的目录里的 DLL。
//! - 网卡由本进程创建（要管理员 / SYSTEM），进程退出或 `WinTun` 被丢弃时网卡连同它的地址、路由一起消失。
//! - 地址、MTU 用 netsh 配；配地址时系统自动加上网段的直连路由。不加默认路由、不动 DNS。
//! - 另加一条防火墙规则：放行来自组网网段的 ping（新网卡会被系统归到“公用网络”，默认不回 ping）。关网卡时删掉。
//! - 别人开放的网段（协议 9.6）：netsh 加 `store=active` 的路由指到这块网卡（不写进注册表，网卡没了路由跟着没）。
//! - 本机开放网段：不打开系统的 IP 路由、不配 NAT（那些都是全局设置），由程序里的用户态 NAT 转（mesh_nat.rs），
//!   所以这里不实现 `set_forward`。
use crate::mesh::{Net, Tun, TunHandle, MTU};
use anyhow::{anyhow, bail, Context, Result};
use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::RwLock;
use tokio::sync::mpsc;
use windows::core::{GUID, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, HMODULE, WAIT_OBJECT_0};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};

const NO_WINDOW: u32 = 0x0800_0000;
/// 网卡名（“网络连接”里看到的名字）
pub const ADAPTER: &str = "SuperDesk";
const FW_RULE: &str = "SuperDesk Mesh ICMP";
/// 固定的网卡 GUID：每次创建都是“同一块网卡”，系统记住的网络位置等设置不会越攒越多
const ADAPTER_GUID: GUID = GUID::from_u128(0x5d5e7a1c_3b0f_4c52_9a6e_53757065724e);
/// 收发环的大小（字节，必须是 2 的幂，128 KB ～ 64 MB）
const RING: u32 = 0x40_0000;
const ERROR_NO_MORE_ITEMS: u32 = 259;

#[cfg(sd_wintun)]
static WINTUN: &[u8] = include_bytes!("../win/wintun-amd64.dll");
#[cfg(not(sd_wintun))]
static WINTUN: &[u8] = &[];

fn dll_path() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name("wintun.dll"))
}

/// 这台电脑上有没有 wintun.dll 可用（打在程序里，或者放在程序旁边）
pub fn available() -> bool {
    !WINTUN.is_empty() || dll_path().is_some_and(|p| p.exists())
}

type Handle = *mut c_void;
/// wintun.dll 导出的函数（调用约定都是 WINAPI）
struct Api {
    create: unsafe extern "system" fn(PCWSTR, PCWSTR, *const GUID) -> Handle,
    close: unsafe extern "system" fn(Handle),
    start: unsafe extern "system" fn(Handle, u32) -> Handle,
    end: unsafe extern "system" fn(Handle),
    read_event: unsafe extern "system" fn(Handle) -> HANDLE,
    recv: unsafe extern "system" fn(Handle, *mut u32) -> *mut u8,
    release: unsafe extern "system" fn(Handle, *const u8),
    alloc: unsafe extern "system" fn(Handle, u32) -> *mut u8,
    send: unsafe extern "system" fn(Handle, *const u8),
    version: unsafe extern "system" fn() -> u32,
}

fn load() -> Result<&'static Api> {
    static API: std::sync::OnceLock<Result<Api, String>> = std::sync::OnceLock::new();
    API.get_or_init(|| load_once().map_err(|e| format!("{e:#}"))).as_ref().map_err(|e| anyhow!("{e}"))
}

fn load_once() -> Result<Api> {
    let path = dll_path().context("找不到程序所在目录")?;
    if !WINTUN.is_empty() && std::fs::read(&path).map(|b| b != WINTUN).unwrap_or(true) {
        std::fs::write(&path, WINTUN).with_context(|| format!("释放 wintun.dll 到 {} 失败", path.display()))?;
    }
    if !path.exists() {
        bail!("这个版本没有带虚拟网卡组件（wintun.dll）");
    }
    let m: HMODULE = unsafe { LoadLibraryW(&HSTRING::from(path.as_os_str())) }.context("加载 wintun.dll 失败")?;
    macro_rules! sym {
        ($name:literal) => {{
            let p = unsafe { GetProcAddress(m, PCSTR(concat!($name, "\0").as_ptr())) }.ok_or_else(|| anyhow!(concat!("wintun.dll 里没有 ", $name)))?;
            // 函数指针之间按各自的签名转换；签名照 wintun.h 写的
            unsafe { std::mem::transmute(p) }
        }};
    }
    Ok(Api {
        create: sym!("WintunCreateAdapter"),
        close: sym!("WintunCloseAdapter"),
        start: sym!("WintunStartSession"),
        end: sym!("WintunEndSession"),
        read_event: sym!("WintunGetReadWaitEvent"),
        recv: sym!("WintunReceivePacket"),
        release: sym!("WintunReleaseReceivePacket"),
        alloc: sym!("WintunAllocateSendPacket"),
        send: sym!("WintunSendPacket"),
        version: sym!("WintunGetRunningDriverVersion"),
    })
}

fn netsh(args: &[&str]) -> Result<()> {
    let o = std::process::Command::new("netsh").args(args).creation_flags(NO_WINDOW).output().context("运行 netsh 失败")?;
    if o.status.success() {
        return Ok(());
    }
    // netsh 的报错是系统语言的本地编码，不一定是 UTF-8：只留能看的部分
    let msg = String::from_utf8_lossy(&o.stdout).trim().chars().filter(|c| !c.is_control()).take(120).collect::<String>();
    bail!("netsh {} 失败（{}）：{msg}", args.join(" "), o.status.code().unwrap_or(-1))
}

fn mask(bits: u8) -> Ipv4Addr {
    Ipv4Addr::from(if bits == 0 { 0 } else { u32::MAX << (32 - bits.min(32) as u32) })
}

struct Inner {
    adapter: Handle,
    session: Handle,
}
// 这几个句柄 Wintun 文档明说可以跨线程用：收、发各自线程安全
unsafe impl Send for Inner {}
unsafe impl Sync for Inner {}

pub struct WinTun {
    api: &'static Api,
    /// 关闭时置空：之后的 send 直接丢包，不会碰已经结束的会话
    inner: RwLock<Option<Inner>>,
    stop: isize,
    reader: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    routes: std::sync::Mutex<Vec<Net>>,
}

impl Tun for WinTun {
    fn set_routes(&self, nets: &[Net]) -> Result<()> {
        let mut cur = self.routes.lock().unwrap();
        let iface = format!("interface={ADAPTER}");
        for n in cur.iter().filter(|n| !nets.contains(n)) {
            let _ = netsh(&["interface", "ipv4", "delete", "route", &format!("prefix={n}"), &iface, "store=active"]);
        }
        let mut now = Vec::new();
        let mut err = None;
        for n in nets {
            if cur.contains(n) {
                now.push(*n);
                continue;
            }
            match netsh(&["interface", "ipv4", "add", "route", &format!("prefix={n}"), &iface, "nexthop=0.0.0.0", "store=active"]) {
                Ok(()) => now.push(*n),
                Err(e) => err = Some(e),
            }
        }
        *cur = now;
        err.map_or(Ok(()), Err)
    }

    fn send(&self, pkt: &[u8]) {
        let g = self.inner.read().unwrap();
        let Some(i) = g.as_ref() else { return };
        unsafe {
            let p = (self.api.alloc)(i.session, pkt.len() as u32);
            // 环满了（系统来不及收）：丢掉
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(pkt.as_ptr(), p, pkt.len());
                (self.api.send)(i.session, p);
            }
        }
    }
}

impl Drop for WinTun {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(HANDLE(self.stop as *mut c_void));
        }
        if let Some(t) = self.reader.lock().unwrap().take() {
            let _ = t.join();
        }
        if let Some(i) = self.inner.write().unwrap().take() {
            unsafe {
                (self.api.end)(i.session);
                (self.api.close)(i.adapter);
            }
        }
        unsafe {
            let _ = CloseHandle(HANDLE(self.stop as *mut c_void));
        }
        let _ = netsh(&["advfirewall", "firewall", "delete", "rule", &format!("name={FW_RULE}")]);
        log::info!("组网：虚拟网卡 {ADAPTER} 已删除");
    }
}

/// 系统路由表里的 IPv4 网段（不含默认路由、回环、组播、广播）。本程序自己加的路由由调用方滤掉
pub fn route_nets() -> Vec<Net> {
    use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIpForwardTable2, MIB_IPFORWARD_TABLE2};
    use windows::Win32::Networking::WinSock::AF_INET;
    let mut v = Vec::new();
    let mut t: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
    if unsafe { GetIpForwardTable2(AF_INET, &mut t) }.is_err() || t.is_null() {
        return v;
    }
    unsafe {
        let n = (*t).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*t).Table.as_ptr(), n);
        for r in rows {
            let bits = r.DestinationPrefix.PrefixLength;
            let a = r.DestinationPrefix.Prefix.Ipv4.sin_addr.S_un.S_addr;
            let ip = Ipv4Addr::from(u32::from_be(a));
            if bits == 0 || bits > 32 || ip.is_loopback() || ip.is_multicast() || ip.is_broadcast() {
                continue;
            }
            v.push(Net::of(ip, bits));
        }
        FreeMibTable(t as *const c_void);
    }
    v
}

/// 创建网卡、配地址，开始收发
pub fn open(ip: Ipv4Addr, bits: u8) -> Result<TunHandle> {
    let api = load()?;
    let name = HSTRING::from(ADAPTER);
    let adapter = unsafe { (api.create)(PCWSTR(name.as_ptr()), PCWSTR(name.as_ptr()), &ADAPTER_GUID) };
    if adapter.is_null() {
        let e = unsafe { GetLastError() };
        bail!("创建虚拟网卡失败（{}）。要管理员权限；上一次没退干净的话重启 SuperDesk 服务再试", e.0);
    }
    let ver = unsafe { (api.version)() };
    // 出错时把已经建的东西收掉
    let fail = |e: anyhow::Error| -> anyhow::Error {
        unsafe { (api.close)(adapter) };
        e
    };
    let (ip_s, mask_s) = (ip.to_string(), mask(bits).to_string());
    netsh(&["interface", "ipv4", "set", "address", &format!("name={ADAPTER}"), "source=static", &format!("address={ip_s}"), &format!("mask={mask_s}"), "gateway=none"])
        .map_err(|e| fail(e.context("给虚拟网卡配地址失败")))?;
    // MTU 配不上不致命：大包会在链路上被丢，小包（ping、握手）照常
    if let Err(e) = netsh(&["interface", "ipv4", "set", "subinterface", ADAPTER, &format!("mtu={MTU}"), "store=active"]) {
        log::warn!("组网：设置虚拟网卡 MTU 失败：{e:#}");
    }
    let net = Ipv4Addr::from(u32::from(ip) & u32::from(mask(bits)));
    let _ = netsh(&["advfirewall", "firewall", "delete", "rule", &format!("name={FW_RULE}")]);
    if let Err(e) = netsh(&[
        "advfirewall", "firewall", "add", "rule", &format!("name={FW_RULE}"), "dir=in", "action=allow", "protocol=icmpv4:8,any",
        &format!("remoteip={net}/{bits}"), &format!("localip={ip_s}"),
    ]) {
        log::warn!("组网：添加放行 ping 的防火墙规则失败（别的设备可能 ping 不通本机）：{e:#}");
    }
    let session = unsafe { (api.start)(adapter, RING) };
    if session.is_null() {
        let e = unsafe { GetLastError() };
        return Err(fail(anyhow!("启动虚拟网卡会话失败（{}）", e.0)));
    }
    let stop = unsafe { CreateEventW(None, true, false, None) }.map_err(|e| {
        unsafe { (api.end)(session) };
        fail(anyhow!("创建事件失败：{e}"))
    })?;
    log::info!("组网：虚拟网卡 {ADAPTER} 已创建（Wintun 驱动 {}.{}），地址 {ip_s}/{bits}，MTU {MTU}", ver >> 16, ver & 0xffff);

    let (tx, rx) = mpsc::channel::<Vec<u8>>(1024);
    let (session_n, stop_n) = (session as usize, stop.0 as isize);
    let reader = std::thread::Builder::new()
        .name("mesh-tun".into())
        .spawn(move || {
            let session = session_n as Handle;
            let events = [unsafe { (api.read_event)(session) }, HANDLE(stop_n as *mut c_void)];
            loop {
                let mut size = 0u32;
                let p = unsafe { (api.recv)(session, &mut size) };
                if !p.is_null() {
                    let pkt = unsafe { std::slice::from_raw_parts(p, size as usize) }.to_vec();
                    unsafe { (api.release)(session, p) };
                    // 主循环忙不过来就丢（IP 层允许丢包），不能让环被憋满
                    match tx.try_send(pkt) {
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                        _ => continue,
                    }
                }
                if unsafe { GetLastError() }.0 != ERROR_NO_MORE_ITEMS {
                    log::warn!("组网：虚拟网卡读包出错，停止读取");
                    break;
                }
                // 没包了：等“有包”或“该停了”
                if unsafe { WaitForMultipleObjects(&events, false, INFINITE) } != WAIT_OBJECT_0 {
                    break;
                }
            }
        })
        .map_err(|e| {
            unsafe {
                (api.end)(session);
                let _ = CloseHandle(stop);
            }
            fail(anyhow!("起读包线程失败：{e}"))
        })?;
    let dev = WinTun { api, inner: RwLock::new(Some(Inner { adapter, session })), stop: stop.0 as isize, reader: std::sync::Mutex::new(Some(reader)), routes: Default::default() };
    Ok(TunHandle { dev: std::sync::Arc::new(dev), rx })
}
