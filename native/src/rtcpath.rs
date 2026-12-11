//! 一条 WebRTC 连接实际走的是直连还是中继：全程序只在这里判断一次（隧道、组网、远控诊断都用它）。
//!
//! 坑（以前每处各写一遍、各踩一遍）：统计里候选地址条目的编号是 `RTCLocalIceCandidate_<id>` /
//! `RTCRemoteIceCandidate_<id>`，候选对里引用的却是裸的 `<id>`，直接拿去查永远查不到——
//! 查不到就当成“不是中继”，于是全都显示“直连”。这里两种写法都认。
//! 另外：对端从信令里没报过的地址发来的（对端反射地址 prflx）不进统计，查不到类型时如实报“不知道”，不猜成直连；
//! 但如果它的 IP 和任何一个中继地址相同（经我们的中继转过来的），照样算中继。
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use rtc::statistics::report::RTCStatsReportEntry;
use rtc::statistics::StatsSelector;
use serde_json::{json, Value};
use webrtc::peer_connection::PeerConnection;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Path {
    Direct,
    Relay,
    /// 还没选定那对地址，或者查不到地址类型
    Unknown,
}

impl Path {
    /// 给界面、日志、上报用的统一写法
    pub fn word(self) -> &'static str {
        match self {
            Path::Direct => "direct",
            Path::Relay => "relay",
            Path::Unknown => "",
        }
    }
}

/// 一个候选地址：类型（host / srflx / prflx / relay）和地址
#[derive(Clone, Default, Debug)]
pub struct Cand {
    pub kind: String,
    pub addr: String,
    pub port: u64,
}

impl Cand {
    pub fn brief(&self) -> String {
        if self.kind.is_empty() {
            "?".into()
        } else {
            format!("{} {}:{}", self.kind, self.addr, self.port)
        }
    }
}

/// 一次判断的结果：走哪条路，选中的那对地址（日志用）
#[derive(Clone, Debug)]
pub struct Picked {
    pub path: Path,
    pub local: Cand,
    pub remote: Cand,
}

/// 统计里的全部候选地址，按裸编号和带前缀的编号都能查
pub struct Cands(HashMap<String, Cand>);

impl Cands {
    pub fn get(&self, id: &str) -> Option<&Cand> {
        self.0
            .get(id)
            .or_else(|| self.0.get(&format!("RTCLocalIceCandidate_{id}")))
            .or_else(|| self.0.get(&format!("RTCRemoteIceCandidate_{id}")))
    }
}

/// 从一份统计里取出候选地址表
pub fn cands(report: &rtc::statistics::report::RTCStatsReport) -> Cands {
    let mut m = HashMap::new();
    for e in report.iter() {
        if let RTCStatsReportEntry::LocalCandidate(c) | RTCStatsReportEntry::RemoteCandidate(c) = e {
            let v = serde_json::to_value(c).unwrap_or(Value::Null);
            let cand = Cand {
                kind: v["candidateType"].as_str().unwrap_or("").to_string(),
                addr: v["address"].as_str().or(v["ip"].as_str()).unwrap_or("").to_string(),
                port: v["port"].as_u64().unwrap_or(0),
            };
            let id = c.stats.id.clone();
            // 裸编号也登记一份
            for p in ["RTCLocalIceCandidate_", "RTCRemoteIceCandidate_"] {
                if let Some(raw) = id.strip_prefix(p) {
                    m.entry(raw.to_string()).or_insert_with(|| cand.clone());
                }
            }
            m.insert(id, cand);
        }
    }
    Cands(m)
}

/// 按选中的那对地址判断（纯函数，方便测）。relay_ips：所有中继类型地址的 IP
pub fn verdict(local: Option<&Cand>, remote: Option<&Cand>, relay_ips: &HashSet<String>) -> Path {
    let is_relay = |c: Option<&Cand>| c.is_some_and(|c| c.kind == "relay" || (!c.addr.is_empty() && relay_ips.contains(&c.addr)));
    if is_relay(local) || is_relay(remote) {
        return Path::Relay;
    }
    match (local, remote) {
        (Some(l), Some(r)) if !l.kind.is_empty() && !r.kind.is_empty() => Path::Direct,
        _ => Path::Unknown,
    }
}

/// 看这条连接现在走哪条路
pub async fn detect(pc: &Arc<dyn PeerConnection>) -> Picked {
    let report = pc.get_stats(Instant::now(), StatsSelector::None).await;
    let cs = cands(&report);
    let relay_ips: HashSet<String> = cs.0.values().filter(|c| c.kind == "relay" && !c.addr.is_empty()).map(|c| c.addr.clone()).collect();
    // 选中的那对（被提名的）；有好几对时取收发字节最多的
    let pair = report
        .candidate_pairs()
        .filter(|p| p.nominated)
        .max_by_key(|p| p.bytes_sent + p.bytes_received);
    let Some(p) = pair else {
        return Picked { path: Path::Unknown, local: Cand::default(), remote: Cand::default() };
    };
    let (l, r) = (cs.get(&p.local_candidate_id), cs.get(&p.remote_candidate_id));
    Picked { path: verdict(l, r, &relay_ips), local: l.cloned().unwrap_or_default(), remote: r.cloned().unwrap_or_default() }
}

/// 诊断用：全部候选对的简表（远控会话的诊断上报）
pub fn pairs_brief(report: &rtc::statistics::report::RTCStatsReport, max: usize) -> Vec<Value> {
    let cs = cands(report);
    report
        .candidate_pairs()
        .take(max)
        .map(|p| {
            let st = serde_json::to_value(&p.state).unwrap_or(Value::Null);
            json!({
                "l": cs.get(&p.local_candidate_id).map(|c| c.brief()), "r": cs.get(&p.remote_candidate_id).map(|c| c.brief()),
                "st": st, "nom": p.nominated,
                "tx": p.requests_sent, "rx": p.responses_received, "reqIn": p.requests_received,
                "rtt": (p.current_round_trip_time * 1000.0).round(),
                "out": p.bytes_sent, "in": p.bytes_received,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn c(kind: &str, addr: &str) -> Cand {
        Cand { kind: kind.into(), addr: addr.into(), port: 1 }
    }
    #[test]
    fn relay_and_direct() {
        let none = HashSet::new();
        assert_eq!(verdict(Some(&c("host", "192.168.3.105")), Some(&c("relay", "1.2.3.4")), &none), Path::Relay);
        assert_eq!(verdict(Some(&c("srflx", "5.6.7.8")), Some(&c("host", "9.9.9.9")), &none), Path::Direct);
        // 查不到对端地址：不猜成直连
        assert_eq!(verdict(Some(&c("host", "192.168.3.105")), None, &none), Path::Unknown);
        // 对端反射地址其实是我们中继的地址
        let ips: HashSet<String> = ["1.2.3.4".to_string()].into();
        assert_eq!(verdict(Some(&c("host", "192.168.3.105")), Some(&c("prflx", "1.2.3.4")), &ips), Path::Relay);
    }
    #[test]
    fn prefixed_ids() {
        let mut m = HashMap::new();
        m.insert("RTCRemoteIceCandidate_abc".to_string(), c("relay", "1.2.3.4"));
        let cs = Cands(m);
        assert_eq!(cs.get("abc").map(|c| c.kind.as_str()), Some("relay"));
    }
}
