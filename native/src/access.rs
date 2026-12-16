//! 验证码 / 固定密码：**谁要连这台电脑都得报上来**（同账号的设备、管理员也一样），由这台电脑自己校验。
//!
//! 方式（配置里的 access_mode）：
//!   temp  临时验证码（默认）：6 位数字，被控端每次启动换一个，也可以在界面上手动换
//!   fixed 固定密码：自己设的密码，适合无人值守的机器（出门在外连回来靠它）
//!   both  两种都认
//!   off   只让同账号的人连（照样要验证码）：和首页的“仅同账号”一样
//! 连续输错 5 次：10 分钟内谁来都拒绝，并且把验证码换掉。
//!
//! 密码怎么核对（协议 docs/protocol.md 第 3.6 节）：控制端和本机经服务器跑一轮 CPace（pake.rs，用途 guest），
//! 密码本身不经过服务器。核对通过后给这个控制端的公钥记一张 60 秒内有效、只能用一次的“通行票”，
//! 随后它发起会话、回 answer 时凭身份签名兑掉这张票（identity::check_answer）。没有票的会话一律拒绝。
//! 不知道密码的人还有一条路：发“请求连接”，本机的人在浮窗上点了接受，同样记一张票（ask.rs，规范第 3.5 节）。
use crate::config::Config;
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static CODE: Mutex<String> = Mutex::new(String::new());
static FAILS: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
static LOCKED: Mutex<Option<Instant>> = Mutex::new(None);
/// 给状态文件用：当前方式、有没有设固定密码
static MODE: Mutex<(String, bool)> = Mutex::new((String::new(), false));

/// 认哪几种密码。“off”（只让同账号的人连）也要验证码，所以按 temp 算；挡不挡外人看 `gate`
pub fn mode(cfg: &Config) -> &'static str {
    match cfg.access_mode.as_str() {
        "fixed" => "fixed",
        "both" => "both",
        _ => "temp",
    }
}

pub fn hash(salt: &str, pass: &str) -> String {
    Sha256::digest(format!("superdesk-access|{salt}|{pass}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn new_code() -> String {
    format!("{:06}", rand::random_range(0u32..1_000_000))
}

fn trigger() -> std::path::PathBuf {
    crate::config::path().with_file_name("refresh-code")
}

/// 界面点了“换一个验证码”：留一个标记文件，被控端看到就换
pub fn request_refresh() -> std::io::Result<()> {
    std::fs::write(crate::config::effective_path().with_file_name("refresh-code"), b"1")
}

/// 被控端启动时调用：生成验证码，并留一个线程等界面的“换一个”
pub fn init(cfg: &Config) {
    *CODE.lock().unwrap() = new_code();
    *MODE.lock().unwrap() = (mode(cfg).to_string(), !cfg.access_hash.is_empty());
    let _ = std::fs::remove_file(trigger());
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(1));
        if trigger().exists() {
            let _ = std::fs::remove_file(trigger());
            *CODE.lock().unwrap() = new_code();
            crate::status::touch();
        }
    });
}

/// 写进状态文件给界面显示（验证码只在用得上时给出）
pub fn status() -> serde_json::Value {
    let (m, fixed) = MODE.lock().unwrap().clone();
    let code = if m == "temp" || m == "both" { CODE.lock().unwrap().clone() } else { String::new() };
    serde_json::json!({ "mode": m, "code": code, "fixed": fixed })
}

/// 来的人能不能连（密码另算）。acct = 服务器说他是这台设备自己账号的人（或管理员）。
/// 首页的三档开关设成了“仅同账号可控”、或者设置里选了只让同账号连时，别的账号一律回绝
pub fn gate(cfg: &Config, acct: bool) -> Result<(), String> {
    if !acct && (cfg.access_mode == "off" || crate::status::control_mode() == "account") {
        return Err("这台设备只允许同账号的人连接".into());
    }
    Ok(())
}

fn locked_out() -> Result<(), String> {
    match *LOCKED.lock().unwrap() {
        Some(t) if t > Instant::now() => Err("密码输错次数太多，这台设备暂时拒绝访问，请 10 分钟后再试".into()),
        _ => Ok(()),
    }
}

/// 记一次失败的尝试；10 分钟内满 5 次就锁 10 分钟并把验证码换掉
fn note_fail() {
    let mut f = FAILS.lock().unwrap();
    let now = Instant::now();
    f.retain(|t| now.duration_since(*t) < Duration::from_secs(600));
    f.push(now);
    if f.len() >= 5 {
        f.clear();
        *LOCKED.lock().unwrap() = Some(now + Duration::from_secs(600));
        *CODE.lock().unwrap() = new_code();
        crate::status::touch();
        log::warn!("访问密码连续输错 5 次，10 分钟内拒绝凭设备码访问，验证码已更换");
    }
}

// ---------------- 不让服务器看到密码的核对（CPace，协议第 3.6 节） ----------------

/// 通行票多久内要用掉
pub const TICKET_SECS: u64 = 60;
/// 第 1 步到第 3 步之间最多等多久
const PENDING_SECS: u64 = 60;

struct Pending {
    sid: String,
    ctl: String,
    who: String,
    expect: [u8; 32],
    at: Instant,
}
static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
/// 核对通过的控制端公钥和票的到期时间
static TICKETS: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

fn gerr(sid: &str, why: &str) -> serde_json::Value {
    serde_json::json!({ "v": 1, "k": "guest", "sid": sid, "err": why })
}

/// 处理服务器转来的一条密码核对消息（`pair` 消息里 data.k = "guest"），返回要回给那个控制端的数据。
/// who 是服务器给的来访者说明（账号和地址），acct 是服务器说的“是不是这台设备自己账号的人”。
/// 第 0 步：告诉对方本机认哪几种密码、固定密码的盐；第 1、3 步同短码配对，口令是
/// `t:<验证码>` 或 `f:<固定密码的带盐哈希>`（本机不存固定密码的明文，所以拿哈希当口令，控制端凭盐算出同一个）
pub fn pake(cfg: &Config, who: &str, acct: bool, d: &serde_json::Value) -> serde_json::Value {
    use serde_json::json;
    let sid = d["sid"].as_str().unwrap_or_default();
    if sid.is_empty() || sid.len() > 64 {
        return gerr("", "消息格式不对");
    }
    if let Err(why) = gate(cfg, acct) {
        return gerr(sid, &why);
    }
    let m = mode(cfg);
    let temp = matches!(m, "temp" | "both");
    let fixed = matches!(m, "fixed" | "both") && !cfg.access_hash.is_empty();
    match d["step"].as_u64() {
        Some(0) => {
            let mut kinds = Vec::new();
            if temp {
                kinds.push("temp");
            }
            if fixed {
                kinds.push("fixed");
            }
            json!({ "v": 1, "k": "guest", "step": 0, "sid": sid, "kinds": kinds, "salt": if fixed { cfg.access_salt.as_str() } else { "" } })
        }
        Some(1) => {
            if let Err(why) = locked_out() {
                return gerr(sid, &why);
            }
            let ctl = d["ctl"].as_str().unwrap_or_default();
            if !crate::authz::valid_pub(ctl) {
                return gerr(sid, "消息格式不对");
            }
            let secret = match d["kind"].as_str() {
                Some("temp") if temp => format!("t:{}", CODE.lock().unwrap()),
                Some("fixed") if fixed => format!("f:{}", cfg.access_hash),
                _ => return gerr(sid, if m == "fixed" { "这台设备只认访问密码" } else { "这台设备只认验证码" }),
            };
            let Some(dev) = crate::identity::public(&cfg.sk) else { return gerr(sid, "这台设备还没有身份密钥") };
            let mut wide = [0u8; 64];
            wide[..32].copy_from_slice(&rand::random::<[u8; 32]>());
            wide[32..].copy_from_slice(&rand::random::<[u8; 32]>());
            let y = crate::pake::scalar_from_wide(&wide);
            let Some(r) = crate::pake::respond_as("guest", &secret, &cfg.id, &dev, sid, ctl, d["y"].as_str().unwrap_or_default(), &y) else {
                return gerr(sid, "消息格式不对");
            };
            // 对方看到本机的确认码就知道自己猜没猜对，不用等第 3 步：所以每一轮在这里就算一次尝试，核对通过再清掉
            note_fail();
            let mut pend = PENDING.lock().unwrap();
            pend.retain(|e| e.at.elapsed().as_secs() < PENDING_SECS && e.sid != sid);
            if pend.len() >= 8 {
                pend.remove(0);
            }
            pend.push(Pending { sid: sid.into(), ctl: ctl.into(), who: who.chars().take(60).collect(), expect: r.expect, at: Instant::now() });
            json!({ "v": 1, "k": "guest", "step": 2, "sid": sid, "dev": dev, "y": r.y, "mac": r.mac })
        }
        Some(3) => {
            let found = {
                let mut pend = PENDING.lock().unwrap();
                pend.iter().position(|e| e.sid == sid).map(|i| pend.remove(i))
            };
            let Some(e) = found.filter(|e| e.at.elapsed().as_secs() < PENDING_SECS) else { return gerr(sid, "核对超时，请重试") };
            if !crate::pake::check_mac(&e.expect, d["mac"].as_str().unwrap_or_default()) {
                log::warn!("来访（{}）：密码不对", e.who);
                return gerr(sid, if m == "fixed" { "访问密码不对" } else { "验证码或访问密码不对" });
            }
            FAILS.lock().unwrap().clear();
            grant_ticket(&e.ctl);
            json!({ "v": 1, "k": "guest", "step": 4, "sid": sid, "ok": true, "ttl": TICKET_SECS })
        }
        _ => gerr(sid, "消息格式不对"),
    }
}

/// 给这把控制端公钥记一张通行票：密码核对通过（上面的第 3 步），或者本机的人当面同意了它的连接请求（ask.rs）
pub fn grant_ticket(ctl: &str) {
    let mut t = TICKETS.lock().unwrap();
    let now = Instant::now();
    t.retain(|(_, exp)| *exp > now);
    if t.len() >= 16 {
        t.remove(0);
    }
    t.push((ctl.to_string(), now + Duration::from_secs(TICKET_SECS)));
}

/// 这次会话是哪把控制端公钥兑的票（没兑过就是 None）
pub fn redeemed_ctl(sid: &str) -> Option<String> {
    REDEEMED.lock().unwrap().iter().find(|(s, _)| s == sid).map(|(_, k)| k.clone())
}

/// 已经兑过票的（会话号, 控制端公钥）：同一次会话里重新协商会再来一份 answer，不用再兑一张
static REDEEMED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// 给这次会话兑掉这个控制端公钥的一张通行票（一张票只管一次会话）
pub fn take_ticket(sid: &str, ctl: &str) -> bool {
    let mut done = REDEEMED.lock().unwrap();
    if done.iter().any(|(s, k)| s == sid && k == ctl) {
        return true;
    }
    let mut t = TICKETS.lock().unwrap();
    let now = Instant::now();
    t.retain(|(_, exp)| *exp > now);
    let Some(i) = t.iter().position(|(k, _)| k == ctl) else { return false };
    t.remove(i);
    if done.len() >= 64 {
        done.remove(0);
    }
    done.push((sid.to_string(), ctl.to_string()));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    // 这些全局状态是进程级的：两个测试不能同时跑
    static ONE: Mutex<()> = Mutex::new(());

    #[test]
    fn modes() {
        let mut cfg = Config::default();
        assert_eq!(mode(&cfg), "temp");
        cfg.access_mode = "off".into();
        assert_eq!(mode(&cfg), "temp", "只让同账号连也要验证码");
        assert!(gate(&cfg, false).is_err() && gate(&cfg, true).is_ok());
        cfg.access_mode = "both".into();
        assert!(gate(&cfg, false).is_ok());
    }

    // 访客核对走完一轮：对了给票、票只能用一次；错了不给票，错够次数就锁
    #[test]
    fn pake_flow() {
        use curve25519_dalek::scalar::Scalar;
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = Config { id: "123456789".into(), sk: crate::identity::new_key(), ..Default::default() };
        cfg.set_access_pass("my-fixed-pass");
        cfg.access_mode = "fixed".into();
        let ctl = crate::identity::public(&crate::identity::new_key()).unwrap();
        let dev = crate::identity::public(&cfg.sk).unwrap();
        let s0 = pake(&cfg, "某人", false, &serde_json::json!({ "v": 1, "k": "guest", "step": 0, "sid": "s0" }));
        assert_eq!(s0["kinds"], serde_json::json!(["fixed"]));
        assert_eq!(s0["salt"], cfg.access_salt.as_str());
        let run = |sid: &str, pass: &str| -> serde_json::Value {
            let secret = format!("f:{}", hash(s0["salt"].as_str().unwrap(), pass));
            let b = crate::pake::begin_as("guest", &secret, &cfg.id, sid, &ctl, &Scalar::from(5u64));
            let r = pake(&cfg, "某人", false, &serde_json::json!({ "v": 1, "k": "guest", "step": 1, "sid": sid, "ctl": ctl, "kind": "fixed", "y": b.y }));
            assert_eq!(r["dev"], dev.as_str());
            match crate::pake::finish_as("guest", &b, sid, &ctl, &dev, r["y"].as_str().unwrap(), r["mac"].as_str().unwrap()) {
                Some(mac) => pake(&cfg, "某人", false, &serde_json::json!({ "v": 1, "k": "guest", "step": 3, "sid": sid, "mac": mac })),
                None => serde_json::json!({ "wrong": true }),
            }
        };
        FAILS.lock().unwrap().clear();
        *LOCKED.lock().unwrap() = None;
        assert_eq!(run("a", "nope")["wrong"], true);
        assert!(!take_ticket("s1", &ctl), "密码不对不给票");
        assert_eq!(run("b", "my-fixed-pass")["ok"], true);
        assert!(FAILS.lock().unwrap().is_empty(), "核对通过后清掉失败记录");
        assert!(take_ticket("s1", &ctl));
        assert!(take_ticket("s1", &ctl), "同一次会话重新协商不用再兑");
        assert!(!take_ticket("s2", &ctl), "一张票只管一次会话");
        // 这种方式下不认验证码
        let r = pake(&cfg, "某人", false, &serde_json::json!({ "v": 1, "k": "guest", "step": 1, "sid": "c", "ctl": ctl, "kind": "temp", "y": "x" }));
        assert!(r["err"].is_string());
        // 只让同账号连：别的账号一步都不走；同账号的照常核对（认验证码）
        cfg.access_mode = "off".into();
        assert!(pake(&cfg, "某人", false, &serde_json::json!({ "step": 0, "sid": "d" }))["err"].is_string());
        assert_eq!(pake(&cfg, "某人", true, &serde_json::json!({ "step": 0, "sid": "d" }))["kinds"], serde_json::json!(["temp"]));
    }
}
