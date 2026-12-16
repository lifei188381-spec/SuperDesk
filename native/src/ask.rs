//! 当面同意（规范 docs/spec.md 第 3.5 节）：不知道验证码 / 固定密码的控制端发来“请求连接”，
//! 由坐在这台电脑前的人在本机浮窗上点“接受”或“拒绝”。接受 = 给那把控制端公钥记一张通行票，和核对密码通过一样
//! （access.rs），之后的会话照旧凭 answer 上的身份签名兑票。
//!
//! 消息走密码核对的同一条 `pair` 通道（data.k = "guest"）：
//!   控制端 → `{step:"ask", sid, ctl, c}`          c = 控制端对自己随机数的承诺
//!   本机   → `{step:"ask", sid, dev, n}`          n = 本机的随机数
//!   控制端 → `{step:"ask-open", sid, n}`          亮出随机数；本机核对承诺，弹出询问
//!   本机   → `{step:"ask-wait", sid, wait}`       已经弹出，最多等 wait 秒
//!   本机   → `{step:"ask-done", sid, ok:true, ttl}`，或 `{err, code}`（denied 拒绝 / timeout 没人理 / noask 不受理 / busy 太频繁）
//!   控制端 → `{step:"ask-cancel", sid}`           不等了，本机收起询问
//!
//! 服务器是不可信的邮差，所以：
//! - 同意只在本机发生：票记在本机内存里，服务器发什么消息都造不出一张票；
//! - 两边各显示一个 4 位核对码（双方公钥 + 双方随机数的哈希）。控制端先交承诺、看到本机的随机数后才亮出自己的，
//!   服务器要是把控制端换成自己的钥匙，凑不出相同的核对码——两个人一核对就露馅；
//! - 弹窗会打扰人：一次只弹一个，10 分钟内最多弹 6 次，被拒绝 / 没人理满 3 次后 10 分钟内一律不弹（服务器那边另有限流）；
//! - 没有界面的版本（Linux 服务器版）、设置里关了、隐私屏开着（本机的人看不见屏幕）时马上回 noask，不让对方干等。
//!
//! 弹出来的是本机浮窗（“谁在连接这台电脑”那张卡片，overlay.rs 的 indicator）里的一行，不另开窗口。
//! 已经连着的控制端也能点到它：它本来就核对过密码、有全部权限，替本机的人点一下并不比它自己把验证码念给对方多出什么。
use crate::config::Config;
use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;
/// 第一步（承诺）到第二步（亮随机数）之间最多隔多久
const COMMIT_SECS: u64 = 30;
/// 10 分钟内最多弹几次；被拒绝 / 没人理满几次后不再弹
const MAX_PROMPTS: usize = 6;
const MAX_REFUSED: usize = 3;
const WINDOW: Duration = Duration::from_secs(600);
/// 同意过的控制端断线重连：会话结束后这么久以内再来请求，不用再点一次
const GRACE_SECS: u64 = 120;
/// 一次同意最多管多久的免问重连
const GRACE_MAX: Duration = Duration::from_secs(12 * 3600);

struct Commit {
    sid: String,
    ctl: String,
    c: String,
    nd: String,
    who: String,
    at: Instant,
}

/// 正弹着的那一个
struct Shown {
    sid: String,
    ctl: String,
    who: String,
    from: Value,
    out: UnboundedSender<String>,
}

/// 同意过的控制端：`until` 之前、或者它还有会话连着时，再来请求直接给票
struct Grace {
    ctl: String,
    born: Instant,
    until: Instant,
    sids: Vec<String>,
}

struct State {
    commits: Vec<Commit>,
    shown: Option<Shown>,
    prompts: Vec<Instant>,
    refused: Vec<Instant>,
    grace: Vec<Grace>,
}

static ST: Mutex<State> = Mutex::new(State { commits: Vec::new(), shown: None, prompts: Vec::new(), refused: Vec::new(), grace: Vec::new() });

fn sha(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

/// 控制端对自己随机数的承诺
pub fn commit_of(sid: &str, ctl: &str, n: &str) -> String {
    B64.encode(sha(&format!("sd1-ask-c\n{sid}\n{ctl}\n{n}")))
}

/// 核对码：两边屏幕上各显示一份的 4 位数字
pub fn code_of(sid: &str, ctl: &str, dev: &str, nc: &str, nd: &str) -> String {
    let h = sha(&format!("sd1-ask-s\n{sid}\n{ctl}\n{dev}\n{nc}\n{nd}"));
    format!("{:04}", u32::from_be_bytes([h[0], h[1], h[2], h[3]]) % 10000)
}

/// 这个版本弹不弹得出询问（上线时据此报不报能力位 ask1；没报的，服务器直接替本机回绝）
pub fn supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

fn err(sid: &str, why: &str, code: &str) -> Value {
    json!({ "v": 1, "k": "guest", "sid": sid, "err": why, "code": code })
}

fn b64ish(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn wait_secs() -> u64 {
    crate::localask::timeout_secs().clamp(5, 300)
}

/// 浮窗上的那一行（没有在问就是 None）
pub fn row() -> Option<Value> {
    ROW.lock().unwrap().clone()
}
static ROW: Mutex<Option<Value>> = Mutex::new(None);

fn show(row: Option<Value>) {
    *ROW.lock().unwrap() = row;
    crate::viewers::refresh();
}

/// 处理一条当面同意的消息（`pair` 里 data.k = "guest"、step 以 ask 开头）。返回要马上回给对方的数据；
/// 询问的结果过后经 `out` 另发。who / acct 是服务器给的来访者说明和“是不是本机自己账号的人”
pub fn handle(cfg: &Config, who: &str, acct: bool, d: &Value, from: &Value, out: &UnboundedSender<String>) -> Option<Value> {
    let sid = d["sid"].as_str().unwrap_or_default();
    if sid.is_empty() || sid.len() > 64 {
        return Some(json!({ "v": 1, "k": "guest", "sid": "", "err": "消息格式不对" }));
    }
    let step = d["step"].as_str().unwrap_or_default();
    if step == "ask-cancel" {
        let mut st = ST.lock().unwrap();
        st.commits.retain(|c| c.sid != sid);
        if st.shown.as_ref().is_some_and(|s| s.sid == sid && &s.from == from) {
            let s = st.shown.take().unwrap();
            drop(st);
            log::info!("连接请求（{}）：对方取消了", s.who);
            show(None);
        }
        return None;
    }
    if let Err(why) = crate::access::gate(cfg, acct) {
        return Some(json!({ "v": 1, "k": "guest", "sid": sid, "err": why }));
    }
    // 随用随读：界面上刚关掉“允许请求连接”马上生效
    if !supported() {
        return Some(err(sid, "这台设备没有界面，没法当面同意，请输入验证码或固定密码", "noask"));
    }
    if crate::config::read().no_ask {
        return Some(err(sid, "这台设备关闭了“请求连接”，请输入验证码或固定密码", "noask"));
    }
    if crate::overlay::privacy_active() {
        return Some(err(sid, "对方的电脑开着隐私屏，屏幕前的人看不到询问，请输入验证码或固定密码", "noask"));
    }
    let now = Instant::now();
    match step {
        "ask" => {
            let (ctl, c) = (d["ctl"].as_str().unwrap_or_default(), d["c"].as_str().unwrap_or_default());
            if !crate::authz::valid_pub(ctl) || !b64ish(c, 43, 43) {
                return Some(json!({ "v": 1, "k": "guest", "sid": sid, "err": "消息格式不对" }));
            }
            let Some(dev) = crate::identity::public(&cfg.sk) else { return Some(err(sid, "这台设备还没有身份密钥", "noask")) };
            let mut st = ST.lock().unwrap();
            st.prompts.retain(|t| now.duration_since(*t) < WINDOW);
            st.refused.retain(|t| now.duration_since(*t) < WINDOW);
            let known = has_grace(&mut st, ctl);
            if !known {
                if st.prompts.len() >= MAX_PROMPTS || st.refused.len() >= MAX_REFUSED {
                    return Some(err(sid, "这台设备收到的连接请求太多，暂时不再询问。请过几分钟再试，或者输入验证码 / 固定密码", "busy"));
                }
                if st.shown.is_some() {
                    return Some(err(sid, "对方正在处理另一个连接请求，请稍后再试", "busy"));
                }
            }
            let nd = B64.encode(rand::random::<[u8; 16]>());
            st.commits.retain(|e| now.duration_since(e.at).as_secs() < COMMIT_SECS && e.sid != sid);
            if st.commits.len() >= 8 {
                st.commits.remove(0);
            }
            st.commits.push(Commit { sid: sid.into(), ctl: ctl.into(), c: c.into(), nd: nd.clone(), who: who.chars().take(60).collect(), at: now });
            Some(json!({ "v": 1, "k": "guest", "step": "ask", "sid": sid, "dev": dev, "n": nd }))
        }
        "ask-open" => {
            let Some(dev) = crate::identity::public(&cfg.sk) else { return Some(err(sid, "这台设备还没有身份密钥", "noask")) };
            let mut st = ST.lock().unwrap();
            let found = st.commits.iter().position(|e| e.sid == sid).map(|i| st.commits.remove(i));
            let Some(e) = found.filter(|e| now.duration_since(e.at).as_secs() < COMMIT_SECS) else {
                return Some(json!({ "v": 1, "k": "guest", "sid": sid, "err": "请求超时，请重试" }));
            };
            let nc = d["n"].as_str().unwrap_or_default();
            if !b64ish(nc, 16, 64) || commit_of(sid, &e.ctl, nc) != e.c {
                return Some(json!({ "v": 1, "k": "guest", "sid": sid, "err": "消息格式不对" }));
            }
            // 刚同意过、断线重连回来的：不再打扰本机的人
            if has_grace(&mut st, &e.ctl) {
                drop(st);
                crate::access::grant_ticket(&e.ctl);
                log::info!("连接请求（{}）：刚同意过的控制端重连，直接放行", e.who);
                return Some(json!({ "v": 1, "k": "guest", "step": "ask-done", "sid": sid, "ok": true, "ttl": crate::access::TICKET_SECS }));
            }
            if st.shown.is_some() {
                return Some(err(sid, "对方正在处理另一个连接请求，请稍后再试", "busy"));
            }
            if !crate::overlay::ready() {
                return Some(err(sid, "这台设备现在弹不出询问，请输入验证码或固定密码", "noask"));
            }
            let (code, wait) = (code_of(sid, &e.ctl, &dev, nc, &e.nd), wait_secs());
            st.prompts.push(now);
            st.shown = Some(Shown { sid: sid.into(), ctl: e.ctl.clone(), who: e.who.clone(), from: from.clone(), out: out.clone() });
            drop(st);
            log::info!("连接请求：{} 想连接这台电脑，等本机的人回答（最多 {wait} 秒）", e.who);
            let until = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) + wait * 1000;
            show(Some(json!({ "sid": format!("ask:{sid}"), "who": e.who, "kind": "请求连接", "ask": true, "code": code, "until": until })));
            let sid2 = sid.to_string();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                finish(&sid2, Outcome::Timeout);
            });
            // 自动化测试用：不等人点，直接给结果（和别的本机确认用同一个环境变量）
            match std::env::var("SUPERDESK_CONSENT").as_deref() {
                Ok("allow") | Ok("allow1") => decide_later(sid, true),
                Ok("deny") => decide_later(sid, false),
                _ => {}
            }
            Some(json!({ "v": 1, "k": "guest", "step": "ask-wait", "sid": sid, "wait": wait }))
        }
        _ => Some(json!({ "v": 1, "k": "guest", "sid": sid, "err": "消息格式不对" })),
    }
}

fn decide_later(sid: &str, ok: bool) {
    let sid = sid.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        decide(&sid, ok);
    });
}

enum Outcome {
    Accept,
    Deny,
    Timeout,
}

/// 本机的人在浮窗上点了“接受”/“拒绝”（overlay.rs 读到子进程的 ask 事件时调）
pub fn decide(sid: &str, ok: bool) {
    finish(sid, if ok { Outcome::Accept } else { Outcome::Deny });
}

fn finish(sid: &str, how: Outcome) {
    let s = {
        let mut st = ST.lock().unwrap();
        if !st.shown.as_ref().is_some_and(|s| s.sid == sid) {
            return;
        }
        let s = st.shown.take().unwrap();
        let now = Instant::now();
        match how {
            Outcome::Accept => {
                st.grace.retain(|g| g.ctl != s.ctl);
                if st.grace.len() >= 16 {
                    st.grace.remove(0);
                }
                st.grace.push(Grace { ctl: s.ctl.clone(), born: now, until: now + Duration::from_secs(GRACE_SECS), sids: Vec::new() });
            }
            _ => st.refused.push(now),
        }
        s
    };
    let reply = match how {
        Outcome::Accept => {
            crate::access::grant_ticket(&s.ctl);
            log::info!("连接请求（{}）：本机同意了", s.who);
            json!({ "v": 1, "k": "guest", "step": "ask-done", "sid": sid, "ok": true, "ttl": crate::access::TICKET_SECS })
        }
        Outcome::Deny => {
            log::info!("连接请求（{}）：本机拒绝了", s.who);
            err(sid, "对方拒绝了这次连接", "denied")
        }
        Outcome::Timeout => {
            log::info!("连接请求（{}）：没有人回答，按拒绝处理", s.who);
            err(sid, "对方一直没有应答（可能没有人在电脑前）", "timeout")
        }
    };
    let _ = s.out.send(json!({ "type": "pair", "to": s.from, "data": reply }).to_string());
    show(None);
}

fn has_grace(st: &mut State, ctl: &str) -> bool {
    let now = Instant::now();
    st.grace.retain(|g| now.duration_since(g.born) < GRACE_MAX && (g.until > now || !g.sids.is_empty()));
    st.grace.iter().any(|g| g.ctl == ctl)
}

/// 一个会话连通了（viewers::join）：它的控制端要是凭同意进来的，记下这个会话，连着的时候免问
pub fn session_up(sid: &str) {
    let Some(ctl) = crate::access::redeemed_ctl(sid) else { return };
    let mut st = ST.lock().unwrap();
    if let Some(g) = st.grace.iter_mut().find(|g| g.ctl == ctl) {
        if !g.sids.iter().any(|s| s == sid) {
            g.sids.push(sid.to_string());
        }
    }
}

/// 会话结束了：从这时起再留一小段免问重连的时间
pub fn session_gone(sid: &str) {
    let mut st = ST.lock().unwrap();
    let now = Instant::now();
    for g in st.grace.iter_mut().filter(|g| g.sids.iter().any(|s| s == sid)) {
        g.sids.retain(|s| s != sid);
        g.until = g.until.max(now + Duration::from_secs(GRACE_SECS));
    }
}

/// 本机的人把会话断开了（`sid` 为空 = 全部断开）：这些控制端的同意作废，再来要重新问
pub fn revoke(sid: &str) {
    let mut st = ST.lock().unwrap();
    if sid.is_empty() {
        st.grace.clear();
    } else {
        st.grace.retain(|g| !g.sids.iter().any(|s| s == sid));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 对照样例：和 sdk/js/lib/access.js、web/pair.js 逐字节一致（server/test/ask.test.js 里有同一组）
    #[test]
    fn matches_js() {
        let (ctl, dev) = ("C".repeat(43), "D".repeat(43));
        assert_eq!(commit_of("AAECAwQFBgcICQoLDA0ODw", &ctl, "bm9uY2UtY29udHJvbGxlcg"), "AS_Q-GwQl3ydVFUV1qKb6LztI48YhmDA-1xOUhJ2aB8");
        assert_eq!(code_of("AAECAwQFBgcICQoLDA0ODw", &ctl, &dev, "bm9uY2UtY29udHJvbGxlcg", "bm9uY2UtZGV2aWNlLTAwMQ"), "1222");
    }

    #[test]
    fn grace_window() {
        let mut st = State { commits: Vec::new(), shown: None, prompts: Vec::new(), refused: Vec::new(), grace: Vec::new() };
        let now = Instant::now();
        assert!(!has_grace(&mut st, "k"));
        st.grace.push(Grace { ctl: "k".into(), born: now, until: now + Duration::from_secs(60), sids: Vec::new() });
        assert!(has_grace(&mut st, "k") && !has_grace(&mut st, "other"));
        // 过了时间、也没有会话连着：作废
        st.grace[0].until = now;
        assert!(!has_grace(&mut st, "k"));
        // 还有会话连着：一直有效
        st.grace.push(Grace { ctl: "k".into(), born: now, until: now, sids: vec!["s1".into()] });
        assert!(has_grace(&mut st, "k"));
    }
}
