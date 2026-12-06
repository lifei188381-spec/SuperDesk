//! 远程开机（Wake-on-LAN）。
//!
//! 1. 上线时把本机各网卡的 MAC、内网 IPv4 地址和前缀长度报给服务器（`nics()`），服务器存在设备记录里，离线后也留着；
//! 2. 别人要叫醒同一局域网里一台关着的电脑时，服务器挑一台在线的被控端，下发 `{type:"wake", macs, bcast}`，
//!    由它在局域网里广播魔术包（`send()`）：6 个 0xFF + 目标 MAC 重复 16 次，UDP 9 端口。
//!
//! 每块网卡各发一遍（绑在该网卡的地址上，发往 255.255.255.255 和该网卡的子网广播地址），再往服务器给的
//! 目标子网广播地址发一遍；每个目的地发 3 次。只发到局域网广播地址，不会发到外网。
//!
//! 3. 代发设备要先绑定：用户选一台候选设备点“测试并绑定”，服务器让目标（此时在线）`listen()` 几秒，
//!    同时让候选设备发包，目标真的收到了自己的魔术包才算通过，服务器才保存绑定。
use serde_json::{json, Value};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

/// 魔术包端口。调试时可以用环境变量 SUPERDESK_WOL_PORT 改（本地验证时不必占 9 端口）
fn port() -> u16 {
    std::env::var("SUPERDESK_WOL_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(9)
}

/// 发包/监听用的端口：默认 9 和 7 都用（有的路由器或软件只放行其中一个）；调试改了端口就只用那一个
fn ports() -> Vec<u16> {
    match port() {
        9 => vec![9, 7],
        p => vec![p],
    }
}

/// 包里有没有“6 个 0xFF + 这个 MAC 重复 16 次”
fn has_magic(buf: &[u8], mac: &[u8; 6]) -> bool {
    let want = magic_packet(mac);
    buf.windows(want.len()).any(|w| w == want.as_slice())
}

/// 测试绑定时目标这边：在 UDP 9/7 上听 `secs` 秒（端口开好后调 `ready`），收到发给本机任一网卡 MAC 的魔术包就返回 ok。
/// 返回 `{ok, from?, port?, error?}`（阻塞，在 spawn_blocking 里调）
pub fn listen(secs: u64, ready: impl FnOnce()) -> Value {
    use std::time::{Duration, Instant};
    let mine: Vec<[u8; 6]> = nics().iter().map(|n| n.mac).collect();
    if mine.is_empty() {
        return json!({ "ok": false, "error": "本机没有找到可用的有线/无线网卡" });
    }
    let mut socks = Vec::new();
    let mut errs = Vec::new();
    for p in ports() {
        match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, p)) {
            Ok(s) => {
                let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
                socks.push((p, s));
            }
            Err(e) => errs.push(format!("UDP {p} 端口：{e}")),
        }
    }
    if socks.is_empty() {
        return json!({ "ok": false, "error": format!("没法在本机监听开机信号（{}），可能被别的程序占用了", errs.join("；")) });
    }
    ready(); // 端口已经开好，服务器收到这一声才让代发设备发包
    let end = Instant::now() + Duration::from_secs(secs.clamp(1, 20));
    let mut buf = [0u8; 1500];
    while Instant::now() < end {
        for (p, s) in &socks {
            if let Ok((n, from)) = s.recv_from(&mut buf) {
                if mine.iter().any(|m| has_magic(&buf[..n], m)) {
                    log::info!("远程开机测试：在 UDP {p} 收到 {from} 发来的本机魔术包");
                    return json!({ "ok": true, "from": from.ip().to_string(), "port": p });
                }
            }
        }
    }
    log::info!("远程开机测试：{secs} 秒内没收到本机的魔术包");
    json!({ "ok": false, "error": if errs.is_empty() { String::new() } else { errs.join("；") } })
}

#[derive(Debug, Clone)]
pub struct Nic {
    pub mac: [u8; 6],
    pub ip: Ipv4Addr,
    pub prefix: u8,
}

fn mac_str(m: &[u8; 6]) -> String {
    m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let v: Vec<u8> = s.split([':', '-']).filter_map(|x| u8::from_str_radix(x, 16).ok()).collect();
    (v.len() == 6).then(|| [v[0], v[1], v[2], v[3], v[4], v[5]])
}

pub fn magic_packet(mac: &[u8; 6]) -> Vec<u8> {
    let mut p = vec![0xffu8; 6];
    for _ in 0..16 {
        p.extend_from_slice(mac);
    }
    p
}

fn bcast(ip: Ipv4Addr, prefix: u8) -> Ipv4Addr {
    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix as u32) };
    Ipv4Addr::from(u32::from(ip) | !mask)
}

/// 上报给服务器的网卡列表：[{mac, ip, prefix}]
pub fn nics_json() -> Value {
    Value::Array(nics().iter().map(|n| json!({ "mac": mac_str(&n.mac), "ip": n.ip.to_string(), "prefix": n.prefix })).collect())
}

/// 本机有内网 IPv4 地址、有真实 MAC 的网卡（有线排在无线前面；虚拟网卡尽量排除）
pub fn nics() -> Vec<Nic> {
    let mut v = imp::nics();
    // 本地联调用：没签名的调试版在新 macOS 上拿到的 MAC 是打了码的，用环境变量顶一个
    #[cfg(debug_assertions)]
    if let Some(m) = std::env::var("SUPERDESK_WOL_MAC").ok().and_then(|s| parse_mac(&s)) {
        v.iter_mut().for_each(|n| n.mac = m);
    }
    v.retain(|n| n.ip.is_private() && n.mac != [0; 6] && n.mac != [2, 0, 0, 0, 0, 0] && n.mac[0] & 1 == 0 && (8..=30).contains(&n.prefix));
    v.dedup_by(|a, b| a.mac == b.mac && a.ip == b.ip);
    v.truncate(8);
    v
}

/// 处理服务器下发的开机命令（阻塞，在 spawn_blocking 里调）。返回发出去的包数
pub fn send(cmd: &Value) -> usize {
    let macs: Vec<[u8; 6]> = cmd["macs"].as_array().map(|a| a.iter().filter_map(|m| m.as_str().and_then(parse_mac)).collect()).unwrap_or_default();
    let extra: Vec<Ipv4Addr> = cmd["bcast"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m.as_str()?.parse::<Ipv4Addr>().ok()).filter(|ip| ip.is_private() || ip.is_broadcast()).collect())
        .unwrap_or_default();
    let ports = ports();
    // (绑定的本地地址, 目的地址)
    let mut routes: Vec<(Ipv4Addr, Ipv4Addr)> = Vec::new();
    if let Ok(list) = if_addrs::get_if_addrs() {
        for i in list {
            if let if_addrs::IfAddr::V4(a) = &i.addr {
                if i.is_loopback() || !a.ip.is_private() {
                    continue;
                }
                let prefix = u32::from(a.netmask).count_ones() as u8;
                routes.push((a.ip, Ipv4Addr::BROADCAST));
                routes.push((a.ip, bcast(a.ip, prefix)));
            }
        }
    }
    for b in &extra {
        routes.push((Ipv4Addr::UNSPECIFIED, *b));
    }
    routes.push((Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST));
    routes.sort();
    routes.dedup();
    let mut sent = 0;
    for round in 0..3 {
        if round > 0 {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        for (local, dst) in &routes {
            let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(*local, 0)) else { continue };
            if sock.set_broadcast(true).is_err() {
                continue;
            }
            for mac in &macs {
                for port in &ports {
                    if sock.send_to(&magic_packet(mac), SocketAddrV4::new(*dst, *port)).is_ok() {
                        sent += 1;
                    }
                }
            }
        }
    }
    log::info!(
        "远程开机：替“{}”发出魔术包 {sent} 个（MAC {}，目的 {} 个）",
        cmd["name"].as_str().unwrap_or("?"),
        macs.iter().map(mac_str).collect::<Vec<_>>().join(" / "),
        routes.len()
    );
    sent
}

/// 把 if-addrs 给的（网卡名或序号 → IPv4 + 前缀）和各平台取到的 MAC 配起来
#[cfg(target_os = "macos")]
mod imp {
    use super::Nic;
    use std::collections::HashMap;
    const MASKED: [u8; 6] = [2, 0, 0, 0, 0, 0];

    fn macs() -> HashMap<String, [u8; 6]> {
        let mut out = HashMap::new();
        unsafe {
            let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
            if libc::getifaddrs(&mut head) != 0 {
                return out;
            }
            let mut p = head;
            while !p.is_null() {
                let a = (*p).ifa_addr;
                if !a.is_null() && (*a).sa_family as i32 == libc::AF_LINK {
                    let dl = a as *const libc::sockaddr_dl;
                    let (nlen, alen) = ((*dl).sdl_nlen as usize, (*dl).sdl_alen as usize);
                    if alen == 6 {
                        let data = (*dl).sdl_data.as_ptr() as *const u8;
                        let mut m = [0u8; 6];
                        std::ptr::copy_nonoverlapping(data.add(nlen), m.as_mut_ptr(), 6);
                        let name = std::ffi::CStr::from_ptr((*p).ifa_name).to_string_lossy().to_string();
                        out.insert(name, m);
                    }
                }
                p = (*p).ifa_next;
            }
            libc::freeifaddrs(head);
        }
        out
    }

    /// 新版 macOS 对 getifaddrs 返回的网卡 MAC 打了码（统一成 02:00:00:00:00:00），这时退回去问 ifconfig
    fn mac_ifconfig(name: &str) -> Option<[u8; 6]> {
        let out = std::process::Command::new("/sbin/ifconfig").arg(name).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let line = text.lines().find_map(|l| l.trim().strip_prefix("ether "))?;
        super::parse_mac(line.split_whitespace().next()?)
    }

    pub fn nics() -> Vec<Nic> {
        let mut macs = macs();
        for (name, m) in macs.iter_mut() {
            if *m == MASKED {
                if let Some(real) = mac_ifconfig(name) {
                    *m = real;
                }
            }
        }
        let mut v: Vec<Nic> = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            // 只要 en*（有线、无线、雷雳网桥成员）；utun / bridge / awdl 之类的虚拟接口没法被唤醒
            .filter(|i| i.name.starts_with("en"))
            .filter_map(|i| match &i.addr {
                if_addrs::IfAddr::V4(a) => Some(Nic { mac: *macs.get(&i.name)?, ip: a.ip, prefix: u32::from(a.netmask).count_ones() as u8 }),
                _ => None,
            })
            .collect();
        v.sort_by_key(|n| n.ip);
        v
    }
}

#[cfg(windows)]
mod imp {
    use super::Nic;
    use std::net::Ipv4Addr;
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    const IF_TYPE_ETHERNET: u32 = 6;
    const IF_TYPE_WIFI: u32 = 71;

    pub fn nics() -> Vec<Nic> {
        let mut out: Vec<(bool, Nic)> = Vec::new();
        unsafe {
            let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
            let mut size: u32 = 16 * 1024;
            let mut buf: Vec<u64> = Vec::new();
            let mut r = 0;
            for _ in 0..3 {
                buf = vec![0u64; size as usize / 8 + 1];
                r = GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size);
                if r != 111 {
                    // 111 = ERROR_BUFFER_OVERFLOW：size 已更新成需要的大小，再来一次
                    break;
                }
            }
            if r != 0 {
                return Vec::new();
            }
            let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            while !p.is_null() {
                let a = &*p;
                p = a.Next;
                if a.OperStatus != IfOperStatusUp || a.PhysicalAddressLength != 6 || !(a.IfType == IF_TYPE_ETHERNET || a.IfType == IF_TYPE_WIFI) {
                    continue;
                }
                // 虚拟机 / VPN 的虚拟网卡也报自己是以太网：按名字排除常见的几种
                let desc = a.Description.to_string().unwrap_or_default().to_lowercase();
                if ["virtual", "vmware", "hyper-v", "virtualbox", "tap-", "wintun", "wireguard", "zerotier", "tailscale", "loopback"].iter().any(|k| desc.contains(k)) {
                    continue;
                }
                let mut mac = [0u8; 6];
                mac.copy_from_slice(&a.PhysicalAddress[..6]);
                let mut u = a.FirstUnicastAddress;
                while !u.is_null() {
                    let ua = &*u;
                    u = ua.Next;
                    let sa = ua.Address.lpSockaddr;
                    if sa.is_null() || (*sa).sa_family != AF_INET {
                        continue;
                    }
                    let sin = &*(sa as *const SOCKADDR_IN);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                    out.push((a.IfType != IF_TYPE_ETHERNET, Nic { mac, ip, prefix: ua.OnLinkPrefixLength }));
                }
            }
        }
        // 有线在前
        out.sort_by_key(|(wifi, n)| (*wifi, n.ip));
        out.into_iter().map(|(_, n)| n).collect()
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    pub fn nics() -> Vec<super::Nic> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packet() {
        let p = magic_packet(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(p.len(), 102);
        assert!(p[..6].iter().all(|b| *b == 0xff));
        assert_eq!(&p[6..12], &[1, 2, 3, 4, 5, 6]);
        assert_eq!(&p[96..102], &[1, 2, 3, 4, 5, 6]);
        assert_eq!(bcast("192.168.1.23".parse().unwrap(), 24), "192.168.1.255".parse::<Ipv4Addr>().unwrap());
        assert_eq!(parse_mac("AA-bb-cc-00-11-22"), Some([0xaa, 0xbb, 0xcc, 0, 0x11, 0x22]));
        let mut b = vec![0u8; 3];
        b.extend(magic_packet(&[1, 2, 3, 4, 5, 6]));
        assert!(has_magic(&b, &[1, 2, 3, 4, 5, 6]));
        assert!(!has_magic(&b, &[1, 2, 3, 4, 5, 7]));
    }
}
