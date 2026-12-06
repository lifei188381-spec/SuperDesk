//! 短码配对（docs/protocol.md 第 3.4 节）：设备这一侧。
//!
//! 设备上（设置 → 已授权的控制端）或已授权的控制端在远控里点“生成配对码”，得到一个 6 位码，10 分钟内有效、只能用一次。
//! 新控制端输入这个码，经服务器和设备跑一轮 CPace（pake.rs）：码本身不经过服务器，服务器离线也猜不出来；
//! 每一轮只能猜一个码，每个码最多给 5 轮。成功后把控制端的公钥记进授权名单（authz.rs，加入方式记为 pair）。
//!
//! 码存在配置文件旁边的 pair-code 文件里：界面（普通权限）和被控端（Windows 上是系统服务）都够得着，
//! 和 control-mode 一样的做法。文件里是明文的码，本机的人能读到——本来就是给设备前的人看的。
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const TTL: u64 = 600;
const MAX_TRIES: u64 = 5;
/// 第 1 步到第 3 步之间最多等多久
const PENDING_SECS: u64 = 60;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
fn file(cfg_path: &Path) -> PathBuf {
    cfg_path.with_file_name("pair-code")
}

/// 生成新码（旧码作废），返回 {code, exp}。界面传 effective_path，被控端传 config::path
pub fn new_code_at(cfg_path: &Path) -> Result<Value, String> {
    let code = format!("{:06}", rand::random_range(0u32..1_000_000));
    let exp = now() + TTL;
    std::fs::write(file(cfg_path), json!({ "code": code, "exp": exp, "tries": 0 }).to_string()).map_err(|e| format!("配对码存不下来：{e}"))?;
    log::info!("生成了配对码（{} 分钟内有效）", TTL / 60);
    Ok(json!({ "code": code, "exp": exp }))
}

/// 现在有效的码：(码, 到期时间, 已试次数)
fn current(cfg_path: &Path) -> Option<(String, u64, u64)> {
    let v: Value = serde_json::from_slice(&std::fs::read(file(cfg_path)).ok()?).ok()?;
    let (code, exp, tries) = (v["code"].as_str()?.to_string(), v["exp"].as_u64()?, v["tries"].as_u64().unwrap_or(0));
    (code.len() == 6 && exp > now() && tries < MAX_TRIES).then_some((code, exp, tries))
}

/// 给界面看：{code, exp}，没有有效的码时是 null
pub fn status_at(cfg_path: &Path) -> Value {
    match current(cfg_path) {
        Some((code, exp, _)) => json!({ "code": code, "exp": exp }),
        None => Value::Null,
    }
}

pub fn clear_at(cfg_path: &Path) {
    let _ = std::fs::remove_file(file(cfg_path));
}

struct Pending {
    sid: String,
    ctl: String,
    who: String,
    code: String,
    expect: [u8; 32],
    at: u64,
}
static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());

fn err(sid: &str, why: &str) -> Value {
    json!({ "v": 1, "sid": sid, "err": why })
}

/// 处理服务器转来的一条配对消息，返回要回给那个控制端的数据。who 是服务器给的来访者说明（账号和地址）
pub fn handle(cfg: &crate::config::Config, who: &str, d: &Value) -> Value {
    handle_at(&crate::config::path(), cfg, who, d)
}

fn handle_at(p: &Path, cfg: &crate::config::Config, who: &str, d: &Value) -> Value {
    let sid = d["sid"].as_str().unwrap_or_default();
    if sid.is_empty() || sid.len() > 64 {
        return err("", "配对消息格式不对");
    }
    match d["step"].as_u64() {
        Some(1) => {
            let ctl = d["ctl"].as_str().unwrap_or_default();
            if !crate::authz::valid_pub(ctl) {
                return err(sid, "配对消息格式不对");
            }
            let Some((code, exp, tries)) = current(p) else {
                return err(sid, "这台设备现在没有可用的配对码：请在设备的“设置 → 已授权的控制端”里，或者由已授权的控制端在远控的安全面板里生成一个");
            };
            // 每一轮都让对方猜了一次码：先记上再算。用满次数后这个码就作废
            let tries = tries + 1;
            if tries >= MAX_TRIES {
                clear_at(p);
            } else {
                let _ = std::fs::write(file(p), json!({ "code": code, "exp": exp, "tries": tries }).to_string());
            }
            let Some(dev) = crate::identity::public(&cfg.sk) else { return err(sid, "这台设备还没有身份密钥") };
            let mut wide = [0u8; 64];
            wide[..32].copy_from_slice(&rand::random::<[u8; 32]>());
            wide[32..].copy_from_slice(&rand::random::<[u8; 32]>());
            let y = crate::pake::scalar_from_wide(&wide);
            let Some(r) = crate::pake::respond(&cfg.id, &code, &dev, sid, ctl, d["y"].as_str().unwrap_or_default(), &y) else {
                return err(sid, "配对消息格式不对");
            };
            let mut pend = PENDING.lock().unwrap();
            pend.retain(|e| now().saturating_sub(e.at) < PENDING_SECS && e.sid != sid);
            if pend.len() >= 8 {
                pend.remove(0);
            }
            let name: String = who.chars().take(60).collect();
            pend.push(Pending { sid: sid.into(), ctl: ctl.into(), who: name, code, expect: r.expect, at: now() });
            json!({ "v": 1, "step": 2, "sid": sid, "dev": dev, "y": r.y, "mac": r.mac })
        }
        Some(3) => {
            let found = {
                let mut pend = PENDING.lock().unwrap();
                pend.iter().position(|e| e.sid == sid).map(|i| pend.remove(i))
            };
            let Some(e) = found.filter(|e| now().saturating_sub(e.at) < PENDING_SECS) else { return err(sid, "配对超时，请重试") };
            let fp = crate::identity::fp_of(&e.ctl);
            if !crate::pake::check_mac(&e.expect, d["mac"].as_str().unwrap_or_default()) {
                log::warn!("配对失败：控制端 {fp}（{}）的确认码不对", e.who);
                return err(sid, "配对码不对（或已过期、已用过）");
            }
            crate::authz::add_at(p, &e.ctl, &e.who, "pair");
            // 码只能用一次（期间被换成了新码就不动它）
            if current(p).map(|c| c.0 == e.code).unwrap_or(false) {
                clear_at(p);
            }
            log::info!("配对成功：控制端 {fp}（{}）已加进授权名单", e.who);
            json!({ "v": 1, "step": 4, "sid": sid, "ok": true, "fp": fp })
        }
        _ => err(sid, "配对消息格式不对"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 设备一侧走完一轮：用 pake.rs 的对照样例里的控制端那一半（第 1 步）去打 handle，
    // 检查次数用满后码作废、确认码不对不加名单
    #[test]
    fn code_file_lifecycle() {
        let dir = std::env::temp_dir().join(format!("sd-pair-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("config.json");
        let cfg = crate::config::Config { id: "123456789".into(), sk: crate::identity::new_key(), ..Default::default() };
        assert!(status_at(&p).is_null());
        let c = new_code_at(&p).unwrap();
        assert_eq!(status_at(&p)["code"], c["code"]);
        let ctl = "C".repeat(43);
        let step1 = json!({ "v": 1, "step": 1, "sid": "s1", "ctl": ctl, "y": crate::pake::tests::VECTOR.yc });
        let r = handle_at(&p, &cfg, "甲", &step1);
        assert_eq!(r["step"], 2, "{r}");
        // 确认码乱填：拒绝，不进名单
        let bad = handle_at(&p, &cfg, "甲", &json!({ "step": 3, "sid": "s1", "mac": "AAAA" }));
        assert!(bad["err"].is_string());
        assert!(!crate::authz::load_for_test(&p)["controllers"][&ctl].is_object());
        // 再试 4 轮，码就作废
        for i in 0..4 {
            handle_at(&p, &cfg, "甲", &json!({ "v": 1, "step": 1, "sid": format!("t{i}"), "ctl": ctl, "y": crate::pake::tests::VECTOR.yc }));
        }
        assert!(status_at(&p).is_null());
        assert!(handle_at(&p, &cfg, "甲", &step1)["err"].is_string());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
