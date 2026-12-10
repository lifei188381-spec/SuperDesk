//! 网络可达性自报（规范 5.4，试行）：本机的网络适不适合点对点直连，报给服务方，
//! 控制端在设备列表里据此标“直连 / 中继”，连接前就知道会不会走服务器中继（中继会被限速）。
//!
//! 判定（只是提示，不影响实际连接：ICE 照常先试直连）：
//! - `open`：本机网卡上就有公网 IPv4（问到的映射地址就是本机地址），不经过 NAT；
//! - `easy`：经过 NAT，但对不同目的地用同一个映射（端点无关映射），控制端一般打得通；
//! - `hard`：对不同目的地映射不同（对称型 NAT），或 UDP 整个出不去，多半要走中继；
//! - `unknown`：没测出来（STUN 服务器不够两台、刚启动还没测完）。
//!
//! 另外报 `v6`：本机有没有全球单播 IPv6 地址。两端都有 IPv6 时一般能直连，与 NAT 类型无关。
//!
//! 什么时候测：拿到服务器的 STUN 地址后马上测一次，之后每 30 分钟一次；
//! 每 30 秒看一眼本机网卡地址，变了（换了网络）就马上重测。借桥上线的设备不测：
//! 桥带精简中继（桥的路由器适合打洞）算 `easy`，否则只能经服务器，算 `hard`。

use serde_json::{json, Value};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// 当前结论（nat, v6）；None = 还没测出来
static STATE: Mutex<Option<(&'static str, bool)>> = Mutex::new(None);
/// 结论变一次加一，信令循环据此决定要不要再报
static GEN: AtomicU64 = AtomicU64::new(0);
/// 测量用的 STUN 服务器（服务器下发的在前，公共的垫后）
static STUN: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// 借桥上线时定死的结论，不测
static PINNED: Mutex<Option<&'static str>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);
/// 被要求马上重测（服务器换了 STUN 地址等）
static KICK: AtomicBool = AtomicBool::new(false);

/// 服务器下发的 STUN 不够两台 IP 时用来凑数的公共服务器（被控端自检里也用这两台）
const PUBLIC_STUN: [&str; 3] = ["stun.chat.bilibili.com:3478", "stun.hitv.com:3478", "stun.l.google.com:19302"];

/// 报给服务方的样子：`{"nat": "...", "v6": bool}`；还没测出来时 None
pub fn current() -> Option<Value> {
    STATE.lock().ok()?.map(|(nat, v6)| json!({ "nat": nat, "v6": v6 }))
}

pub fn gen() -> u64 {
    GEN.load(Ordering::Relaxed)
}

fn set(nat: &'static str, v6: bool) {
    let Ok(mut st) = STATE.lock() else { return };
    if *st != Some((nat, v6)) {
        log::info!("网络可达性：{}{}", describe(nat), if v6 { "，有公网 IPv6" } else { "" });
        *st = Some((nat, v6));
        GEN.fetch_add(1, Ordering::Relaxed);
    }
}

fn describe(nat: &str) -> &'static str {
    match nat {
        "open" => "本机有公网地址，适合直连",
        "easy" => "路由器适合打洞，一般能直连",
        "hard" => "路由器不适合打洞（或 UDP 出不去），多半走中继",
        _ => "没测出来",
    }
}

/// 本机有没有全球单播 IPv6（2000::/3）
fn has_v6() -> bool {
    if_addrs::get_if_addrs()
        .map(|l| l.iter().any(|i| matches!(i.ip(), IpAddr::V6(v) if v.segments()[0] & 0xe000 == 0x2000)))
        .unwrap_or(false)
}

/// 本机网卡地址的“指纹”：变了说明换了网络
fn addr_print() -> String {
    let mut v: Vec<String> = if_addrs::get_if_addrs()
        .map(|l| l.into_iter().filter(|i| !i.is_loopback()).map(|i| i.ip().to_string()).collect())
        .unwrap_or_default();
    v.sort();
    v.join(",")
}

/// 按探测结果分类（拆出来方便测）
fn classify(resolved: usize, mapped: &[std::net::SocketAddr], local: &[IpAddr]) -> &'static str {
    match mapped {
        [] if resolved > 0 => "hard", // 有服务器地址却一个应答都没有：UDP 出不去
        [] => "unknown",
        [a, rest @ ..] if local.contains(&a.ip()) && rest.iter().all(|b| b == a) => "open",
        [a, b, ..] => {
            if a == b {
                "easy"
            } else {
                "hard"
            }
        }
        [_] => "unknown",
    }
}

async fn measure() {
    if let Some(nat) = PINNED.lock().ok().and_then(|p| *p) {
        set(nat, has_v6());
        return;
    }
    let mut stun = STUN.lock().map(|s| s.clone()).unwrap_or_default();
    for p in PUBLIC_STUN {
        if !stun.iter().any(|s| s == p) {
            stun.push(p.to_string());
        }
    }
    let (resolved, mapped) = crate::bridge_turn::nat_probe(&stun).await;
    let local: Vec<IpAddr> = if_addrs::get_if_addrs().map(|l| l.into_iter().map(|i| i.ip()).collect()).unwrap_or_default();
    let nat = classify(resolved, &mapped, &local);
    log::debug!("网络可达性探测：问了 {resolved} 台，映射 {mapped:?} → {nat}");
    set(nat, has_v6());
}

/// 拿到服务器的 STUN 地址后调用（每次上线、服务器换地址都可以调，重复调用只更新地址并重测）。
/// `via_turn`：借桥上线时 Some(桥有没有精简中继)，这时不测，直接定结论
pub fn start(stun: Vec<String>, via_turn: Option<bool>) {
    if let Ok(mut p) = PINNED.lock() {
        *p = via_turn.map(|t| if t { "easy" } else { "hard" });
    }
    if let Ok(mut s) = STUN.lock() {
        if *s != stun {
            *s = stun;
            KICK.store(true, Ordering::Relaxed);
        }
    }
    if STARTED.swap(true, Ordering::Relaxed) {
        KICK.store(true, Ordering::Relaxed);
        return;
    }
    tokio::spawn(async {
        loop {
            KICK.store(false, Ordering::Relaxed);
            let print = addr_print();
            measure().await;
            // 30 分钟一次；期间网卡地址变了或被要求重测就提前
            for _ in 0..60 {
                tokio::time::sleep(Duration::from_secs(30)).await;
                if KICK.load(Ordering::Relaxed) || addr_print() != print {
                    break;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::classify;
    use std::net::{IpAddr, SocketAddr};

    #[test]
    fn classify_cases() {
        let a: SocketAddr = "1.2.3.4:5000".parse().unwrap();
        let b: SocketAddr = "1.2.3.4:5001".parse().unwrap();
        let me: IpAddr = "1.2.3.4".parse().unwrap();
        assert_eq!(classify(2, &[a, a], &[]), "easy");
        assert_eq!(classify(2, &[a, b], &[]), "hard");
        assert_eq!(classify(2, &[a, a], &[me]), "open");
        assert_eq!(classify(1, &[a], &[me]), "open");
        assert_eq!(classify(1, &[a], &[]), "unknown");
        assert_eq!(classify(3, &[], &[]), "hard");
        assert_eq!(classify(0, &[], &[]), "unknown");
    }
}
