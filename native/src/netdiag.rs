//! 网络检测：看这台机器到服务器的各条通路通不通、是哪种 NAT、能不能点对点直连，
//! 卡在哪一步、怎么解决，并估一个能达到的画质档位。
//!
//! 做法都是最基础的探测：TCP 连接计时、手写的 STUN 绑定请求（UDP）、对中继端口发一个未认证的分配请求、
//! 限时下载测速。NAT 类型靠“同一个本地端口发往两个不同的 STUN 服务器，看到的公网端口是否一致”来判断。
use crate::update;
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

/// 公共 STUN 服务器，只用来多一个参照点判断 NAT 类型（只发一个不含任何信息的绑定请求）
const PUBLIC_STUN: &[&str] = &["stun.chat.bilibili.com:3478", "stun.hitv.com:3478", "stun.miwifi.com:3478", "stun.cloudflare.com:3478"];

fn is_fake_ip(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if v4.octets()[0] == 198 && (v4.octets()[1] & 0xfe) == 18)
}
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local() || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64),
        IpAddr::V6(_) => false,
    }
}

fn resolve_v4(hostport: &str) -> Option<SocketAddr> {
    hostport.to_socket_addrs().ok()?.find(|a| a.is_ipv4())
}

/// 系统的域名解析被代理接管时，绕过它问一次公共 DNS，拿到真实地址
fn doh_a(host: &str) -> Option<Ipv4Addr> {
    let url = format!("https://dns.alidns.com/resolve?name={host}&type=A");
    let text = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build().get(&url).call().ok()?.into_string().ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v["Answer"].as_array()?.iter().filter(|a| a["type"] == 1).find_map(|a| a["data"].as_str()?.parse().ok())
}

/// 本机出口网卡的地址：对着目标“连接”一个 UDP 套接字（不发包），看系统选了哪个本地地址
fn local_ip(dest: &str) -> Option<IpAddr> {
    let s = UdpSocket::bind(if dest.starts_with('[') { "[::]:0" } else { "0.0.0.0:0" }).ok()?;
    s.connect(dest).ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

struct StunReply {
    kind: u16,
    mapped: Option<SocketAddr>,
    rtt: Duration,
}

/// 这个地址（主机:端口）上有没有 STUN / TURN 服务在应答：发一个绑定请求，1.5 秒内有回应就算（服务中心页检测地址用）。
/// 返回往返毫秒数
pub fn stun_alive(host_port: &str) -> Option<u32> {
    use std::net::ToSocketAddrs;
    let dest = host_port.to_socket_addrs().ok()?.next()?;
    let sock = UdpSocket::bind(if dest.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" }).ok()?;
    stun(&sock, dest, 0x0001, Duration::from_millis(1500)).map(|r| r.rtt.as_millis() as u32)
}

/// 发一个 STUN 请求并等回应。kind：0x0001 绑定请求，0x0003 中继分配请求
fn stun(sock: &UdpSocket, dest: SocketAddr, kind: u16, timeout: Duration) -> Option<StunReply> {
    let txid: [u8; 12] = rand::random();
    let attrs: &[u8] = if kind == 0x0003 { &[0x00, 0x19, 0x00, 0x04, 17, 0, 0, 0] } else { &[] }; // REQUESTED-TRANSPORT = UDP
    let mut pkt = Vec::with_capacity(20 + attrs.len());
    pkt.extend_from_slice(&kind.to_be_bytes());
    pkt.extend_from_slice(&(attrs.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&0x2112_A442u32.to_be_bytes());
    pkt.extend_from_slice(&txid);
    pkt.extend_from_slice(attrs);
    let start = Instant::now();
    sock.send_to(&pkt, dest).ok()?;
    let mut buf = [0u8; 1500];
    loop {
        let left = timeout.checked_sub(start.elapsed())?;
        sock.set_read_timeout(Some(left.max(Duration::from_millis(1)))).ok()?;
        let (n, _) = sock.recv_from(&mut buf).ok()?;
        if n < 20 || buf[8..20] != txid {
            continue; // 别的请求迟到的回应
        }
        let rtt = start.elapsed();
        let kind = u16::from_be_bytes([buf[0], buf[1]]);
        let mut mapped = None;
        let mut i = 20;
        while i + 4 <= n {
            let (t, l) = (u16::from_be_bytes([buf[i], buf[i + 1]]), u16::from_be_bytes([buf[i + 2], buf[i + 3]]) as usize);
            let v = &buf[i + 4..(i + 4 + l).min(n)];
            if (t == 0x0020 || t == 0x0001) && v.len() >= 8 && v[1] == 1 {
                let x: [u8; 6] = if t == 0x0020 { [0x21, 0x12, 0x21, 0x12, 0xA4, 0x42] } else { [0; 6] };
                let port = u16::from_be_bytes([v[2] ^ x[0], v[3] ^ x[1]]);
                let ip = Ipv4Addr::new(v[4] ^ x[2], v[5] ^ x[3], v[6] ^ x[4], v[7] ^ x[5]);
                if t == 0x0020 || mapped.is_none() {
                    mapped = Some(SocketAddr::new(ip.into(), port));
                }
            }
            i += 4 + l.div_ceil(4) * 4;
        }
        return Some(StunReply { kind, mapped, rtt });
    }
}

/// 用视频那样的包（约 1150 字节）按给定速率向服务器的 STUN 端口连发几秒，看有多少包得到了回应。
/// 小包零星地发不丢，不代表视频那种大流量也不丢：有的运营商、路由器、代理软件专门限制大流量 UDP。
/// 返回（丢失百分比，往返时间中位数毫秒）
fn udp_flood(dest: SocketAddr, pps: u32, secs: f64) -> Option<(f64, f64)> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_nonblocking(true).ok()?;
    const PAD: usize = 1124;
    let mut pending: std::collections::HashMap<[u8; 12], Instant> = Default::default();
    let mut rtts: Vec<f64> = Vec::new();
    let mut buf = [0u8; 1500];
    let mut drain = |pending: &mut std::collections::HashMap<[u8; 12], Instant>, rtts: &mut Vec<f64>| {
        while let Ok((n, _)) = sock.recv_from(&mut buf) {
            if n >= 20 {
                let id: [u8; 12] = buf[8..20].try_into().unwrap();
                if let Some(t) = pending.remove(&id) {
                    rtts.push(t.elapsed().as_secs_f64() * 1000.0);
                }
            }
        }
    };
    let (start, mut sent) = (Instant::now(), 0u32);
    while start.elapsed().as_secs_f64() < secs {
        let id: [u8; 12] = rand::random();
        // STUN 绑定请求 + 一个“软件名”属性当填充（服务器会忽略它的内容，照常回应）
        let mut pkt = Vec::with_capacity(24 + PAD);
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&((4 + PAD) as u16).to_be_bytes());
        pkt.extend_from_slice(&0x2112_A442u32.to_be_bytes());
        pkt.extend_from_slice(&id);
        pkt.extend_from_slice(&0x8022u16.to_be_bytes());
        pkt.extend_from_slice(&(PAD as u16).to_be_bytes());
        pkt.resize(24 + PAD, 0);
        if sock.send_to(&pkt, dest).is_ok() {
            pending.insert(id, Instant::now());
            sent += 1;
        }
        let next = start + Duration::from_secs_f64(sent as f64 / pps as f64);
        // 不用 sleep 等：Windows 上最短也要睡十几毫秒，发包速率会被拖到远低于设定值
        while Instant::now() < next {
            drain(&mut pending, &mut rtts);
            std::thread::yield_now();
        }
    }
    let end = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < end && !pending.is_empty() {
        drain(&mut pending, &mut rtts);
        std::thread::sleep(Duration::from_millis(5));
    }
    if sent == 0 {
        return None;
    }
    rtts.sort_by(|a, b| a.total_cmp(b));
    let loss = (sent as f64 - rtts.len() as f64) / sent as f64 * 100.0;
    Some(((loss * 10.0).round() / 10.0, rtts.get(rtts.len() / 2).copied().unwrap_or(0.0).round()))
}

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 10_000.0).round() / 10.0
}

fn step(key: &str, title: &str, state: &str, detail: String) -> Value {
    json!({ "key": key, "title": title, "state": state, "detail": detail })
}

/// `ice` 是被控端从服务器拿到的 STUN / TURN 地址列表（stun:主机:端口、turn:主机:端口?transport=udp）
pub fn run(server: &str, ice: &[String]) -> Value {
    run_with(server, ice, false)
}

/// quick：跳过测速和大流量 UDP（那两项要十来秒，还占带宽），两三秒出结果，给界面上的信号图标定时用
pub fn run_with(server: &str, ice: &[String], quick: bool) -> Value {
    let mut steps: Vec<Value> = Vec::new();
    let mut advice: Vec<String> = Vec::new();
    let base = update::http_base(server);
    let hostport = base.split("://").nth(1).unwrap_or("").trim_end_matches('/').to_string();
    let hostport = if hostport.contains(':') { hostport } else { format!("{hostport}:{}", if base.starts_with("https") { 443 } else { 80 }) };
    let host = hostport.rsplit_once(':').map(|x| x.0).unwrap_or(&hostport).to_string();

    if server.is_empty() {
        return json!({ "steps": [step("server", "服务器", "fail", "还没有设置服务器地址".into())], "advice": ["在“设置”里填好服务器地址"],
            "p2p": { "level": "none", "text": "无法检测" }, "grade": { "level": "-", "title": "无法评估", "text": "" }, "metrics": {} });
    }

    // ---------- 1. 本机网络 ----------
    let lan = local_ip("223.5.5.5:53");
    let v6 = local_ip("[2400:3200::1]:53").filter(|ip| matches!(ip, IpAddr::V6(v) if (v.segments()[0] & 0xe000) == 0x2000));
    let tun = lan.is_some_and(is_fake_ip);
    match lan {
        Some(ip) => steps.push(step("local", "本机网络", if tun { "warn" } else { "ok" }, format!(
            "出口地址 {ip}{}{}",
            if tun { "（代理软件的虚拟网卡，全部流量先经过代理）" } else { "" },
            if v6.is_some() { "，有公网 IPv6" } else { "，没有公网 IPv6" }
        ))),
        None => steps.push(step("local", "本机网络", "fail", "没有可用的网络连接".into())),
    }

    // ---------- 2. 域名解析 ----------
    let resolved = resolve_v4(&hostport);
    let mut real_ip: Option<Ipv4Addr> = None;
    let fake = resolved.is_some_and(|a| is_fake_ip(a.ip()));
    match resolved {
        None => {
            steps.push(step("dns", "域名解析", "fail", format!("解析不了 {host}")));
            advice.push(format!("域名 {host} 解析失败：检查本机 DNS，或确认域名（动态域名）是否还有效"));
        }
        Some(a) if fake => {
            real_ip = doh_a(&host);
            steps.push(step("dns", "域名解析", "warn", format!(
                "{host} 被代理软件解析成了假地址 {}{}",
                a.ip(),
                real_ip.map(|ip| format!("，真实地址是 {ip}")).unwrap_or_default()
            )));
            advice.push(format!("代理软件接管了 {host} 的解析（fake-ip）。这会让点对点打洞和 UDP 中继失效：请在代理软件里把 {host} 设为直连，并加入 fake-ip 排除名单（fake-ip-filter）"));
        }
        Some(a) => steps.push(step("dns", "域名解析", "ok", format!("{host} → {}", a.ip()))),
    }
    let mut server_private = resolved.is_some_and(|a| is_private(a.ip()) && !fake);

    // ---------- 3. 服务器连接（TCP，信令走这条路）----------
    let mut tcp_rtt: Option<f64> = None;
    if let Some(addr) = resolved {
        let mut best: Option<Duration> = None;
        let mut err = String::new();
        for _ in 0..3 {
            let t = Instant::now();
            match TcpStream::connect_timeout(&addr, Duration::from_secs(4)) {
                Ok(_) => best = Some(best.map_or(t.elapsed(), |b| b.min(t.elapsed()))),
                Err(e) => err = e.to_string(),
            }
        }
        match best {
            Some(d) => {
                tcp_rtt = Some(ms(d));
                steps.push(step("tcp", "服务器连接", "ok", format!("{hostport} 可达，延迟 {} 毫秒", ms(d))));
            }
            None => {
                steps.push(step("tcp", "服务器连接", "fail", format!("连不上 {hostport}：{err}")));
                if server_private && cfg!(target_os = "macos") {
                    advice.push("服务器在局域网里却连不上：到“系统设置 → 隐私与安全性 → 本地网络”里打开 SuperDesk 的开关".into());
                }
                advice.push(format!("连不上服务器 {hostport}：确认服务器在运行；公网访问需要路由器把 TCP {} 端口转发到服务器", hostport.rsplit(':').next().unwrap_or("8765")));
            }
        }
    }

    // ---------- 4. 服务器的 STUN / TURN（UDP）----------
    let ice_addr = |scheme: &str| {
        ice.iter().find_map(|u| u.strip_prefix(scheme)).map(|u| u.split('?').next().unwrap_or(u).to_string())
    };
    let stun_hp = ice_addr("stun:");
    let turn_hp = ice_addr("turn:");
    let sock = UdpSocket::bind("0.0.0.0:0").ok();
    let mut rtts: Vec<f64> = Vec::new();
    let mut sent = 0u32;
    let mut mapped_a: Option<SocketAddr> = None;
    let mut udp_server_ok = false;
    let mut flood: [Option<(f64, f64)>; 2] = [None, None];
    let mut via_real_ip = false;
    let mut stun_fake = false;
    if let (Some(sock), Some(hp)) = (&sock, &stun_hp) {
        let mut dest = resolve_v4(hp);
        // 先试一发；假地址不通时改用真实地址再试
        let mut first = dest.and_then(|d| stun(sock, d, 0x0001, Duration::from_millis(1200)));
        // 第一发没回应不一定是不通（偶尔丢一个包很正常）：先原样再试一次。
        // 以前这里直接判成“被代理挡住”，服务器地址明明是通的却报“无法连接”
        if first.is_none() {
            first = dest.and_then(|d| stun(sock, d, 0x0001, Duration::from_millis(1200)));
        }
        // 只有这个地址本身是代理给的假地址、并且确实不通时，才改用真实地址去试
        stun_fake = dest.is_some_and(|d| is_fake_ip(d.ip()));
        if first.is_none() && stun_fake {
            if let (Some(ip), Some(port)) = (real_ip, hp.rsplit(':').next().and_then(|p| p.parse().ok())) {
                dest = Some(SocketAddr::new(ip.into(), port));
                first = dest.and_then(|d| stun(sock, d, 0x0001, Duration::from_millis(1200)));
                via_real_ip = first.is_some();
            }
        }
        sent += 1;
        if let (Some(r), Some(d)) = (first, dest) {
            udp_server_ok = true;
            mapped_a = r.mapped;
            rtts.push(ms(r.rtt));
            for _ in 0..9 {
                std::thread::sleep(Duration::from_millis(60));
                sent += 1;
                if let Some(r) = stun(sock, d, 0x0001, Duration::from_millis(800)) {
                    rtts.push(ms(r.rtt));
                }
            }
        }
        // 大流量 UDP：先 1.4M，再 3.2M，各 3 秒
        if let (true, false, Some(d)) = (udp_server_ok, quick, dest) {
            flood = [udp_flood(d, 150, 3.0), udp_flood(d, 350, 3.0)];
        }
        let port = hp.rsplit(':').next().unwrap_or("3478");
        if udp_server_ok {
            steps.push(step("stun", "服务器 UDP（打洞辅助）", if via_real_ip { "warn" } else { "ok" }, format!(
                "{hp} 有回应{}",
                if via_real_ip { "，但只有绕过代理、直接用真实地址才通；被控端实际用的是域名，会走不通" } else { "" }
            )));
        } else {
            steps.push(step("stun", "服务器 UDP（打洞辅助）", "fail", format!("{hp} 没有回应")));
            if !fake {
                advice.push(format!("服务器的 UDP {port} 端口不通：公网访问需要路由器把 UDP {port} 转发到服务器，并检查服务器防火墙"));
            }
        }
    } else if stun_hp.is_none() {
        steps.push(step("stun", "服务器 UDP（打洞辅助）", "skip", "被控端还没连上服务器，拿不到 STUN / TURN 地址".into()));
    }

    // ---------- 5. NAT 类型：再问一个公共 STUN，对比两次看到的公网端口 ----------
    // 服务器的 STUN 报回来的是内网地址：不能当公网参照点。分两种情况——
    // 和本机同网段：本机和服务器就在同一个局域网；
    // 不同网段：服务器前面的路由器把端口转发进来的流量改写了来源地址（SNAT），这个 STUN 对谁都给不出公网地址
    let private_reflex = mapped_a.filter(|a| is_private(a.ip()) && lan != Some(a.ip()));
    let same_subnet = |a: IpAddr, b: IpAddr| matches!((a, b), (IpAddr::V4(x), IpAddr::V4(y)) if x.octets()[..3] == y.octets()[..3]);
    let hairpin = private_reflex.filter(|a| server_private || lan.is_some_and(|l| same_subnet(a.ip(), l)));
    let snat = private_reflex.filter(|_| hairpin.is_none());
    if private_reflex.is_some() {
        mapped_a = None;
    }
    if let Some(a) = snat {
        if let Some(last) = steps.iter_mut().rev().find(|s| s["key"] == "stun") {
            last["state"] = json!("warn");
            last["detail"] = json!(format!(
                "有回应，但服务器看到本机的来源是内网地址 {}：服务器前面的路由器改写了来源地址，这个 STUN 给不出公网地址，打洞只能靠公共 STUN",
                a.ip()
            ));
        }
        advice.push(format!(
            "服务器所在网络的 {} 对转发进来的流量做了源地址转换（SNAT / IP 动态伪装）。影响：服务器自带的打洞辅助失效，日志里也看不到真实来源。可在那台路由器（或旁路由）上对端口转发关闭源地址伪装；不改也行，新版服务器会同时下发公共 STUN 来补上",
            a.ip()
        ));
    }
    let mut mapped_b: Option<SocketAddr> = None;
    let mut public_fake = false;
    if let Some(sock) = &sock {
        for s in PUBLIC_STUN {
            let Some(d) = resolve_v4(s) else { continue };
            public_fake |= is_fake_ip(d.ip());
            if let Some(r) = stun(sock, d, 0x0001, Duration::from_millis(1200)) {
                if mapped_a.is_none() {
                    mapped_a = r.mapped; // 服务器那边没拿到，就用两个公共服务器互相对比
                    continue;
                }
                mapped_b = r.mapped;
                break;
            }
        }
    }
    server_private |= hairpin.is_some();
    let proxied = tun || public_fake;
    let nat = match (mapped_a, mapped_b, lan) {
        (None, _, _) if hairpin.is_some() => "unknown",
        (None, _, _) => "blocked",
        (Some(a), _, Some(l)) if a.ip() == l => "public",
        (Some(a), Some(b), _) if a == b => "cone",
        (Some(_), Some(_), _) => "symmetric",
        _ => "unknown",
    };
    let nat_text = match nat {
        "blocked" => "UDP 出不去（被防火墙或代理拦截）",
        "public" => "公网直连，没有 NAT",
        "cone" => "锥形 NAT（对外端口固定，适合点对点）",
        "symmetric" => "对称型 NAT（每个目标换一个端口，点对点困难）",
        _ => "无法判断（公网参照点不够）",
    };
    steps.push(step("nat", "NAT 类型", match nat { "public" | "cone" => if proxied { "warn" } else { "ok" }, "symmetric" | "unknown" => "warn", _ => "fail" }, format!(
        "{nat_text}{}{}{}",
        mapped_a.map(|a| format!("，公网出口 {a}")).unwrap_or_default(),
        hairpin.map(|a| format!("。服务器看到本机是内网地址 {}，说明两者在同一个局域网", a.ip())).unwrap_or_default(),
        if proxied && nat != "blocked" { "。注意：流量经过代理软件，这里看到的可能是代理的出口而不是你的宽带" } else { "" }
    )));
    match nat {
        "blocked" => advice.push("UDP 完全出不去：检查本机 / 公司防火墙是否禁了 UDP；开着代理软件时，把 SuperDesk 设为直连或关闭 UDP 拦截".into()),
        "symmetric" => advice.push("对称型 NAT：对端也是对称型时只能走中继。可以在路由器里把 NAT 类型改成“全锥形 / Full Cone”、开启 UPnP，或避免“光猫拨号 + 路由器”两层 NAT（改成光猫桥接）".into()),
        _ => {}
    }

    // ---------- 6. 中继（TURN）：发一个不带认证的分配请求，有回应（要求认证）就说明中继服务在 ----------
    let mut relay_ok = false;
    if let (Some(sock), Some(hp)) = (&sock, &turn_hp) {
        let mut dest = resolve_v4(hp);
        if via_real_ip {
            if let (Some(ip), Some(port)) = (real_ip, hp.rsplit(':').next().and_then(|p| p.parse().ok())) {
                dest = Some(SocketAddr::new(ip.into(), port));
            }
        }
        let r = dest.and_then(|d| stun(sock, d, 0x0003, Duration::from_millis(1500)));
        relay_ok = r.is_some() && !via_real_ip;
        steps.push(match r {
            Some(_) if via_real_ip => step("turn", "中继服务", "warn", format!("{hp} 在运行，但同样只有绕过代理才通")),
            Some(r) => step("turn", "中继服务", "ok", format!("{hp} 在运行（回应 0x{:04x}）。直连失败时可以走它转发", r.kind)),
            None => step("turn", "中继服务", "fail", format!("{hp} 没有回应，直连失败时没有退路")),
        });
        if relay_ok {
            advice.push("中继转发还需要服务器放行 UDP 49160–49200（路由器端口转发），这一段从这里测不出来".into());
        }
    } else if turn_hp.is_none() && stun_hp.is_some() {
        steps.push(step("turn", "中继服务", "warn", "服务器没有提供中继".into()));
    }

    // ---------- 7. 上下行速率：各测 3 秒 ----------
    // 被别人控制时画面是从这台电脑发出去的，看的是上行；控制别人时看的是下行
    let (mut down_mbps, mut up_mbps): (Option<f64>, Option<f64>) = (None, None);
    if tcp_rtt.is_some() && !quick {
        use std::io::Read;
        let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(5)).timeout_read(Duration::from_secs(6)).timeout_write(Duration::from_secs(6)).build();
        let rate = |bytes: usize, secs: f64| (bytes as f64 * 8.0 / secs.max(0.001) / 1e6 * 10.0).round() / 10.0;
        // 下行：服务器连发 3 秒随机数据后自己结束，这边读到结束为止。
        // （不能要一大段数据然后读 3 秒就丢开：底层库丢开时会把剩下的读完，慢线路上要等很久）
        if let Ok(resp) = agent.get(&format!("{base}/api/speed?ms=3000&bytes={}", 48 * 1024 * 1024)).call() {
            // 旧版服务器不认 ms 参数，会按固定大小发：那种情况宁可不测，也不能卡住
            if resp.header("Content-Type") == Some("application/octet-stream") && resp.header("Content-Length").is_none() {
                let mut r = resp.into_reader();
                let (mut buf, mut total, start) = (vec![0u8; 128 * 1024], 0usize, Instant::now());
                while start.elapsed() < Duration::from_secs(6) {
                    match r.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => total += n,
                    }
                }
                if total > 100_000 {
                    down_mbps = Some(rate(total, start.elapsed().as_secs_f64()));
                }
            }
        }
        // 上行：往服务器发随机数据，发满 3 秒就停
        struct Timed {
            start: Instant,
            sent: std::sync::Arc<std::sync::atomic::AtomicUsize>,
            chunk: Vec<u8>,
        }
        impl Read for Timed {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let total = self.sent.load(std::sync::atomic::Ordering::Relaxed);
                if self.start.elapsed() >= Duration::from_secs(3) || total >= 40 * 1024 * 1024 {
                    return Ok(0);
                }
                let n = buf.len().min(self.chunk.len());
                buf[..n].copy_from_slice(&self.chunk[..n]);
                self.sent.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                Ok(n)
            }
        }
        let sent = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let chunk: Vec<u8> = (0..64 * 1024).map(|_| rand::random::<u8>()).collect();
        let start = Instant::now();
        if let Ok(resp) = agent.post(&format!("{base}/api/speed")).set("Content-Type", "application/octet-stream").send(Timed { start, sent: sent.clone(), chunk }) {
            let secs = start.elapsed().as_secs_f64();
            // 以服务器实际收到的字节数为准
            let got = resp.into_string().ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["bytes"].as_u64()).unwrap_or(0) as usize;
            if got > 50_000 {
                up_mbps = Some(rate(got, secs));
            }
        }
        match (down_mbps, up_mbps) {
            (None, None) => steps.push(step("speed", "上下行速率", "skip", "服务器版本较旧，不支持测速".into())),
            (d, u) => steps.push(step("speed", "上下行速率（本机 ↔ 服务器）", "ok", format!(
                "下行 {}，上行 {}",
                d.map(|v| format!("{v} Mbps")).unwrap_or_else(|| "没测出来".into()),
                u.map(|v| format!("{v} Mbps")).unwrap_or_else(|| "没测出来".into())
            ))),
        }
    }

    // ---------- 大流量 UDP 的结论 ----------
    let flood_worst = flood.iter().flatten().map(|f| f.0).fold(None, |m: Option<f64>, v| Some(m.map_or(v, |x| x.max(v))));
    if let [Some((l1, r1)), Some((l2, r2))] = flood {
        let bad = l1 > 3.0 || l2 > 3.0;
        steps.push(step("flood", "大流量 UDP（视频走的就是这种）", if bad { "fail" } else { "ok" }, format!(
            "按 1.4M 发：丢 {l1}%，往返 {r1} 毫秒；按 3.2M 发：丢 {l2}%，往返 {r2} 毫秒"
        )));
        if bad {
            advice.push("零星的小包不丢，但像视频这样的大流量 UDP 在丢：通常是运营商、路由器或代理软件在限制 UDP。这会让远程画面卡顿，而走 TCP 的应用（网页、RDP）不受影响。可以试试关掉代理软件、换一个网络，或在路由器里检查 UDP 限速 / QoS".into());
        }
    }

    // ---------- 汇总 ----------
    let (rtt, jitter, loss) = if rtts.is_empty() {
        (tcp_rtt, None, None)
    } else {
        let avg = rtts.iter().sum::<f64>() / rtts.len() as f64;
        let jit = if rtts.len() > 1 { rtts.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (rtts.len() - 1) as f64 } else { 0.0 };
        (Some((avg * 10.0).round() / 10.0), Some((jit * 10.0).round() / 10.0), Some(((sent - rtts.len() as u32) as f64 / sent as f64 * 100.0).round()))
    };
    if let Some(r) = rtt {
        steps.push(step("quality", "到服务器的线路质量", if loss.unwrap_or(0.0) > 3.0 || r > 150.0 { "warn" } else { "ok" }, format!(
            "延迟 {r} 毫秒{}{}",
            jitter.map(|j| format!("，抖动 {j} 毫秒")).unwrap_or_default(),
            loss.map(|l| format!("，丢包 {l}%")).unwrap_or_else(|| "（UDP 不通，按 TCP 估算）".into())
        )));
    }

    let direct_broken = stun_fake && !udp_server_ok || via_real_ip;
    let (p2p_level, p2p_text) = if tcp_rtt.is_none() {
        ("none", "连不上服务器，无法建立任何连接".to_string())
    } else if server_private {
        ("direct", "服务器在同一个局域网：局域网内的设备互相直连，不受 NAT 影响".to_string())
    } else if nat == "blocked" {
        ("none", "UDP 不通：点对点和 UDP 中继都建立不了，远程画面会连不上".to_string())
    } else if direct_broken {
        (if relay_ok { "relay" } else { "none" }, "被代理软件的假地址挡住：打洞辅助不可用，跨网络时点对点基本会失败".to_string())
    } else if nat == "public" || nat == "cone" {
        ("direct", "可以点对点直连：和绝大多数网络都能打洞成功".to_string())
    } else if nat == "symmetric" {
        (if relay_ok { "maybe" } else { "maybe-norelay" }, format!("对端是公网或锥形 NAT 时能直连；对端也是对称型时{}", if relay_ok { "自动改走中继" } else { "会连不上（中继不可用）" }))
    } else {
        ("maybe", "NAT 类型没测出来，能否直连要看实际连接".to_string())
    };

    // 画质档位：先按延迟 / 丢包 / 抖动定档，再按带宽和是否只能中继封顶
    let levels = ["S", "A", "B", "C", "D"];
    let mut g = match (rtt, loss.unwrap_or(0.0), jitter.unwrap_or(0.0)) {
        (None, _, _) => 4,
        (Some(r), l, j) if r < 15.0 && l < 1.0 && j < 5.0 => 0,
        (Some(r), l, _) if r < 40.0 && l < 2.0 => 1,
        (Some(r), l, _) if r < 80.0 && l < 4.0 => 2,
        (Some(r), l, _) if r < 150.0 && l < 10.0 => 3,
        _ => 4,
    };
    // 这台电脑被控时画面要靠上行发出去：按上行封顶（没测出上行就退而看下行）
    if let Some(m) = up_mbps.or(down_mbps) {
        g = g.max(if m < 2.0 { 4 } else if m < 5.0 { 3 } else if m < 10.0 { 2 } else if m < 20.0 { 1 } else { 0 });
    }
    if matches!(p2p_level, "relay") {
        g = (g + 1).min(4);
    }
    if let Some(l) = flood_worst {
        g = g.max(if l > 20.0 { 4 } else if l > 8.0 { 3 } else if l > 3.0 { 2 } else { 0 });
    }
    let titles = ["极佳", "良好", "一般", "较差", "很差"];
    let texts = [
        "预计可达原生 4K / 60 帧，适合游戏和视频",
        "预计 2K / 60 帧流畅，办公无压力，可以轻度游戏",
        "预计 1080p / 30–60 帧，办公可用，快速画面会有延迟感",
        "预计 720p–1080p / 30 帧，有明显延迟，只适合轻度操作",
        "只适合应急：建议降到 720p、低码率",
    ];
    let grade = if p2p_level == "none" {
        json!({ "level": "×", "title": "无法连接", "text": "先按下面的建议把连接问题解决" })
    } else {
        json!({ "level": levels[g], "title": titles[g], "text": format!("{}{}", texts[g], if p2p_level == "relay" { "（走中继，画质受服务器上行带宽限制）" } else { "" }) })
    };
    if advice.is_empty() && p2p_level == "direct" {
        advice.push("没有发现问题".into());
    }
    json!({
        "quick": quick,
        "steps": steps, "advice": advice,
        "p2p": { "level": p2p_level, "text": p2p_text },
        "grade": grade,
        "note": "速率和延迟是本机到服务器这一段量出来的。档位按“这台电脑被别人控制”估算（看上行）；实际画质还取决于对端的网络，以及双方是否直连。",
        "metrics": { "rtt": rtt, "jitter": jitter, "loss": loss, "downMbps": down_mbps, "upMbps": up_mbps, "nat": nat, "natText": nat_text,
            "public": mapped_a.map(|a| a.ip().to_string()), "local": lan.map(|a| a.to_string()), "ipv6": v6.is_some(), "proxy": proxied,
            "udpLoss": flood_worst, "udpLoss1": flood[0].map(|f| f.0), "udpLoss2": flood[1].map(|f| f.0) },
    })
}
