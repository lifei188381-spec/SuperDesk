//! 内网桥接：同一个局域网里，没有外网的机器借一台有外网的被控端上线。
//!
//! 能直连服务器的被控端（桥）做三件事：
//!   1. 在 UDP 8767 上应答局域网广播的“谁能帮我出去”；
//!   2. 开一个 TCP 端口，把连进来的连接原样转给服务器（信令、隧道兜底、升级下载都走它）；
//!   3. 开一个 UDP 端口，把包原样转给服务器的 STUN / TURN，让借道的机器能拿到中继地址传画面。
//! 桥只往它自己配置的那台服务器转发，不是通用代理；借道的机器仍然要通过服务器的接入密钥和设备私钥校验。
//! 借道的机器没有公网出口，远控画面只能走服务器中继（需要服务器的 TURN 端口可用）。
//!
//! 选哪台桥：按对外网络质量打分，但常开的桥（不带画面的服务器版：网关、小主机，不会关机睡眠）优先——
//! 普通电脑当桥，它一关机借道的设备全要重新找桥。常开的桥有固定加分，发现了就换过去，不受“明显更好才换”的门槛限制。
use crate::netdiag::is_private;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
struct Decrement(Arc<AtomicU32>);
impl Drop for Decrement {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

const DISCOVERY_PORT: u16 = 8767;
const BRIDGE_PORT: u16 = 8766;

/// 同一套部署的机器才互相搭桥：有接入密钥的按密钥分（和旧版本一致），没有的按服务器地址分
pub fn group(cfg: &crate::config::Config) -> String {
    if cfg.key.is_empty() {
        format!("open|{}", cfg.server.trim_end_matches('/').to_ascii_lowercase())
    } else {
        cfg.key.clone()
    }
}

/// 广播里只带分组口令的摘要，不带口令本身
fn tag(key: &str) -> String {
    Sha256::digest(format!("superdesk-bridge|{key}").as_bytes()).iter().take(6).map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone, Debug)]
pub struct Found {
    pub ip: IpAddr,
    pub tcp: u16,
    pub udp: u16,
    /// 桥上精简中继的端口（0 = 这台桥没有，或它的路由器不适合打洞）。有的话借道的设备可以经桥直接和控制端打洞
    pub turn: u16,
    /// 桥自己测的：到服务器的延迟（毫秒，测不通为 9999）、最近的探测失败率（%）、正在替多少台设备转发
    pub rtt: u32,
    pub loss: u32,
    pub clients: u32,
    /// 桥自己报的：是常开的设备（见 `steady`）。旧版本的桥不报，当成不是
    pub steady: bool,
}

/// 常开的桥的加分（毫秒）：外网质量差不多时选它；它的线路明显差（慢 50 毫秒以上、丢包、连不上服务器）时照样不选
const STEADY_BONUS: u32 = 50;

/// 本机算不算常开的设备：不带画面的服务器版（网关、小主机）。带画面的是人在用的电脑，会关机、睡眠
pub fn steady() -> bool {
    cfg!(target_os = "linux")
}

/// 已经挂在 `mine` 上的设备该不该换到 `best`（候选里分数最好的那台）
pub fn should_switch(mine: &Found, best: &Found) -> bool {
    if best.ip == mine.ip || best.score() >= mine.score() {
        return false;
    }
    // 从普通电脑换到常开的桥：分数更好就换，不设门槛（来回跳不了：常开的不会反过来让给普通的，除非它明显差）
    if best.steady && !mine.steady {
        return true;
    }
    // 其余：至少好 30% 且差 20 分以上才换，避免在差不多的桥之间来回跳
    mine.score() - best.score() > 20.max(mine.score() * 3 / 10)
}

impl Found {
    /// 综合分，越小越好：延迟为主，丢包重罚（1% 折 20 毫秒），已经带的设备多的稍微靠后（每台折 5 毫秒），常开的桥减 `STEADY_BONUS`
    pub fn score(&self) -> u32 {
        (self.rtt + self.loss * 20 + self.clients * 5).saturating_sub(if self.steady { STEADY_BONUS } else { 0 })
    }
    pub fn describe(&self) -> String {
        format!("到服务器 {} 毫秒，丢包 {}%，已带 {} 台{}", self.rtt, self.loss, self.clients, if self.steady { "，常开" } else { "" })
    }
}

/// 在局域网里找桥，挑对外网络质量最好的那台
pub async fn discover(key: &str) -> Option<Found> {
    let all = discover_all(key).await;
    if all.len() > 1 {
        for b in &all {
            log::info!("桥接候选 {}：{}", b.ip, b.describe());
        }
    }
    all.into_iter().next()
}

/// 收齐局域网里所有桥的应答（约 1.5 秒；一台都没有时再问一轮），按综合分从好到差排序
pub async fn discover_all(key: &str) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await else { return found };
    if sock.set_broadcast(true).is_err() {
        return found;
    }
    let t = tag(key);
    let ask = format!("SDESK?1 {t}");
    // 每块网卡的广播地址都问一遍：多网卡的机器上只发 255.255.255.255 可能走错网卡
    let mut targets = vec![Ipv4Addr::BROADCAST];
    if let Ok(list) = if_addrs::get_if_addrs() {
        for i in list {
            if let if_addrs::IfAddr::V4(v4) = i.addr {
                if !v4.ip.is_loopback() {
                    let b = v4.broadcast.unwrap_or_else(|| Ipv4Addr::from(u32::from(v4.ip) | !u32::from(v4.netmask)));
                    targets.push(b);
                }
            }
        }
    }
    let mut buf = [0u8; 256];
    for _ in 0..2 {
        for b in &targets {
            let _ = sock.send_to(ask.as_bytes(), (*b, DISCOVERY_PORT)).await;
        }
        // 等满整个窗口再挑，而不是谁先答用谁
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        while let Ok(Ok((n, from))) = tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
            let text = String::from_utf8_lossy(&buf[..n]);
            let mut p = text.split_whitespace();
            if p.next() != Some("SDESK!1") || p.next() != Some(t.as_str()) || found.iter().any(|f| f.ip == from.ip()) {
                continue;
            }
            let mut num = || p.next().and_then(|x| x.parse::<u32>().ok());
            if let (Some(tcp), Some(udp)) = (num(), num()) {
                // 旧版本的桥不报质量：按“未知”排在后面
                let (rtt, loss, clients) = (num().unwrap_or(9999), num().unwrap_or(0), num().unwrap_or(0));
                let turn = num().unwrap_or(0) as u16;
                let steady = num() == Some(1);
                found.push(Found { ip: from.ip(), tcp: tcp as u16, udp: udp as u16, turn, rtt, loss, clients, steady });
            }
        }
        if !found.is_empty() {
            break;
        }
    }
    found.sort_by_key(|f| f.score());
    found
}

const TURN_PORT: u16 = 8768;

/// 当桥：一直运行到被取消。`server` 是 ws://主机:端口，`relay` 是服务器 STUN / TURN 的 “主机:端口”，
/// `stun` 是所有可用的 STUN 服务器（判断本机的路由器适不适合打洞用）
pub async fn serve(server: String, key: String, relay: Option<String>, stun: Vec<String>) {
    let upstream = server.split("://").nth(1).unwrap_or(&server).trim_end_matches('/').to_string();
    // 应答端口被占：说明这台机器上已经有另一个实例在当桥
    let Ok(disc) = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)).await else {
        log::debug!("桥接：发现端口 {DISCOVERY_PORT} 已被占用，不当桥");
        return;
    };
    let tcp = match TcpListener::bind(("0.0.0.0", BRIDGE_PORT)).await {
        Ok(l) => l,
        Err(_) => match TcpListener::bind("0.0.0.0:0").await {
            Ok(l) => l,
            Err(_) => return,
        },
    };
    let udp = match UdpSocket::bind(("0.0.0.0", BRIDGE_PORT)).await {
        Ok(s) => s,
        Err(_) => match UdpSocket::bind("0.0.0.0:0").await {
            Ok(s) => s,
            Err(_) => return,
        },
    };
    let (tcp_port, udp_port) = (tcp.local_addr().map(|a| a.port()).unwrap_or(0), udp.local_addr().map(|a| a.port()).unwrap_or(0));
    let udp = Arc::new(udp);
    let t = tag(&key);
    // 对外质量：每 30 秒探测一次服务器，记最近 10 次的中位延迟和失败率，应答发现请求时带上
    let rtt = Arc::new(AtomicU32::new(9999));
    let loss = Arc::new(AtomicU32::new(0));
    let clients = Arc::new(AtomicU32::new(0));
    let (rtt2, loss2, server2) = (rtt.clone(), loss.clone(), server.clone());
    let meter = tokio::spawn(async move {
        let mut hist: std::collections::VecDeque<Option<u32>> = Default::default();
        loop {
            hist.push_back(crate::signaling::probe(&server2).await.map(|d| d.as_millis() as u32));
            if hist.len() > 10 {
                hist.pop_front();
            }
            let mut ok: Vec<u32> = hist.iter().flatten().copied().collect();
            ok.sort();
            rtt2.store(ok.get(ok.len() / 2).copied().unwrap_or(9999), Ordering::Relaxed);
            loss2.store(((hist.len() - ok.len()) * 100 / hist.len()) as u32, Ordering::Relaxed);
            // 刚启动时快点攒够样本
            tokio::time::sleep(Duration::from_secs(if hist.len() < 5 { 2 } else { 30 })).await;
        }
    });
    let _stop_meter = AbortOnDrop(meter);
    // 精简中继：让借道的设备经本机直接和控制端打洞，画面不用再绕道服务器。
    // 只有本机的路由器适合打洞（对不同目的地用同一个映射）时才开，并且每 10 分钟复查一次；不适合就不宣布，设备照旧走服务器中继
    let turn_port = Arc::new(AtomicU32::new(0));
    let turn_task = match (&relay, UdpSocket::bind(("0.0.0.0", TURN_PORT)).await.or(UdpSocket::bind("0.0.0.0:0").await)) {
        (Some(relay_hp), Ok(sock)) => {
            let port = sock.local_addr().map(|a| a.port()).unwrap_or(0) as u32;
            let (announce, stun2) = (turn_port.clone(), stun.clone());
            let checker = tokio::spawn(async move {
                let mut last = None;
                loop {
                    let ok = crate::bridge_turn::nat_friendly(&stun2).await;
                    if last != Some(ok) {
                        log::info!("桥接中继：本机的路由器{}，{}", if ok { "适合打洞" } else { "不适合打洞（或没测出来）" }, if ok { "借道的设备可以经本机直连控制端" } else { "借道的设备照旧走服务器中继" });
                        last = Some(ok);
                    }
                    announce.store(if ok { port } else { 0 }, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_secs(if ok { 600 } else { 120 })).await;
                }
            });
            let server_task = tokio::spawn(crate::bridge_turn::serve(sock, key.clone(), relay_hp.clone()));
            Some((AbortOnDrop(checker), AbortOnDrop(server_task)))
        }
        _ => None,
    };
    let _turn_task = turn_task;
    log::info!("桥接：可为同内网的设备转发（TCP {tcp_port} / UDP {udp_port}）");
    // 记到状态里给界面显示“内网安装地址”；不当桥了（任务被取消）就清掉
    struct Unset;
    impl Drop for Unset {
        fn drop(&mut self) {
            crate::status::set_bridge(0);
        }
    }
    crate::status::set_bridge(tcp_port);
    let _unset = Unset;

    // UDP 转发表：每个借道方一个独立的出口套接字，回包才分得清是谁的
    let mut table: HashMap<SocketAddr, Arc<UdpSocket>> = HashMap::new();
    let (gone_tx, mut gone_rx) = mpsc::unbounded_channel::<SocketAddr>();
    let (mut dbuf, mut ubuf) = ([0u8; 256], vec![0u8; 2048]);
    loop {
        tokio::select! {
            r = disc.recv_from(&mut dbuf) => {
                let Ok((n, from)) = r else { continue };
                let text = String::from_utf8_lossy(&dbuf[..n]);
                let mut p = text.split_whitespace();
                if p.next() == Some("SDESK?1") && p.next() == Some(t.as_str()) && is_private(from.ip()) {
                    let reply = format!(
                        "SDESK!1 {t} {tcp_port} {udp_port} {} {} {} {} {}",
                        rtt.load(Ordering::Relaxed), loss.load(Ordering::Relaxed), clients.load(Ordering::Relaxed), turn_port.load(Ordering::Relaxed),
                        // 最后一项：常开的设备报 1。旧版本的借道设备不认，多出来的字段会忽略
                        steady() as u8
                    );
                    let _ = disc.send_to(reply.as_bytes(), from).await;
                }
            }
            r = tcp.accept() => {
                let Ok((mut sock, from)) = r else { continue };
                if !is_private(from.ip()) {
                    continue; // 只给内网地址转发
                }
                let upstream = upstream.clone();
                let clients = clients.clone();
                tokio::spawn(async move {
                    clients.fetch_add(1, Ordering::Relaxed);
                    let _dec = Decrement(clients);
                    if let Ok(Ok(mut up)) = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(&upstream)).await {
                        let _ = sock.set_nodelay(true);
                        let _ = up.set_nodelay(true);
                        let _ = tokio::io::copy_bidirectional(&mut sock, &mut up).await;
                    }
                });
            }
            r = udp.recv_from(&mut ubuf) => {
                let Ok((n, from)) = r else { continue };
                let Some(relay) = &relay else { continue };
                if !is_private(from.ip()) {
                    continue;
                }
                if !table.contains_key(&from) {
                    let Ok(up) = UdpSocket::bind("0.0.0.0:0").await else { continue };
                    if up.connect(relay.as_str()).await.is_err() {
                        continue;
                    }
                    let up = Arc::new(up);
                    table.insert(from, up.clone());
                    let (back, gone) = (udp.clone(), gone_tx.clone());
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 2048];
                        // 两分钟没有回包就回收
                        while let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(120), up.recv(&mut buf)).await {
                            let _ = back.send_to(&buf[..n], from).await;
                        }
                        let _ = gone.send(from);
                    });
                }
                if let Some(up) = table.get(&from) {
                    let _ = up.send(&ubuf[..n]).await;
                }
            }
            Some(addr) = gone_rx.recv() => {
                table.remove(&addr);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(last: u8, rtt: u32, loss: u32, clients: u32, steady: bool) -> Found {
        Found { ip: IpAddr::V4(Ipv4Addr::new(192, 168, 0, last)), tcp: 8766, udp: 8766, turn: 0, rtt, loss, clients, steady }
    }

    #[test]
    fn steady_bridge_preferred() {
        // 同一条外线上的普通电脑（已带 3 台）和网关：延迟一样，以前差 15 分过不了门槛，现在换过去
        let (pc, gw) = (f(125, 40, 0, 3, false), f(253, 40, 0, 0, true));
        assert!(gw.score() < pc.score());
        assert!(should_switch(&pc, &gw));
        // 换过去以后不会再让回普通电脑，哪怕网关带的设备多了
        let (pc2, gw2) = (f(125, 40, 0, 0, false), f(253, 40, 0, 3, true));
        assert!(!should_switch(&gw2, &pc2));
        // 网关的线路明显差（慢、丢包、连不上服务器）时不选它
        assert!(!should_switch(&pc, &f(253, 200, 0, 0, true)));
        assert!(!should_switch(&pc, &f(253, 40, 10, 0, true)));
        assert!(!should_switch(&pc, &f(253, 9999, 0, 0, true)));
        // 网关坏了、普通电脑明显更好：照老门槛换回去
        assert!(should_switch(&f(253, 9999, 0, 0, true), &pc));
        // 两台普通电脑之间照旧要明显更好才换；自己不换自己
        assert!(!should_switch(&f(125, 40, 0, 3, false), &f(126, 40, 0, 0, false)));
        assert!(should_switch(&f(125, 120, 0, 0, false), &f(126, 40, 0, 0, false)));
        assert!(!should_switch(&pc, &pc));
    }
}
