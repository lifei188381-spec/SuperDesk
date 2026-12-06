//! 授权名单：这台设备允许哪些控制端（按控制端公钥）连接。名单存在本机（配置文件旁边的 auth.json），
//! 由设备自己判定，不听服务器的（开放协议 docs/protocol.md 第 3 节）。
//!
//! 两种模式（配置里的 auth_mode）：
//! - 自动（默认）：服务器放行的同账号控制端第一次连上来，它的公钥自动记进名单。和以前一样省事，
//!   但“第一次”仍然信任服务器。
//! - 锁定（locked）：只认名单里的公钥。名单外的控制端被拒绝，并记进“待允许”，
//!   由坐在这台设备前的人在设置里核对指纹后点允许。服务器这时冒充不了任何人。
//! 凭设备码 + 验证码 / 访问密码来的访客不走这份名单（那条路由 access.rs 在本机核对密码）。
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

const MAX_PENDING: usize = 20;
/// “名单外、被锁定模式拒绝”的提示开头：会话据此告诉控制端可以用配对码（pair.rs）
pub const NOT_LISTED: &str = "这台设备只接受已授权的控制端。";

fn file() -> PathBuf {
    crate::config::effective_path().with_file_name("auth.json")
}
fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
fn load_at(p: &Path) -> Value {
    let mut v: Value = std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
    for k in ["controllers", "pending"] {
        if !v[k].is_object() {
            v[k] = json!({});
        }
    }
    v
}
fn save_at(p: &Path, v: &Value) {
    if let Err(e) = std::fs::write(p, serde_json::to_vec_pretty(v).unwrap_or_default()) {
        log::warn!("授权名单写不进去（{}）：{e}", p.display());
    }
}
pub(crate) fn valid_pub(k: &str) -> bool {
    k.len() == 43 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// 给界面看的：模式 + 名单 + 待允许（每项带指纹）
pub fn state() -> Value {
    let v = load_at(&file());
    let list = |m: &Value| -> Vec<Value> {
        let mut out: Vec<Value> = m.as_object().cloned().unwrap_or_default().into_iter()
            .map(|(k, e)| json!({ "pub": k, "fp": crate::identity::fp_of(&k), "name": e["name"], "added": e["added"], "last": e["last"], "via": e["via"], "at": e["at"] }))
            .collect();
        out.sort_by_key(|e| std::cmp::Reverse(e["last"].as_u64().or(e["at"].as_u64()).unwrap_or(0)));
        out
    };
    json!({ "locked": crate::config::read().auth_mode == "locked", "controllers": list(&v["controllers"]), "pending": list(&v["pending"]) })
}

/// 把一把公钥放进名单（设置里点“允许”；也从待允许里拿掉）。path 是配置文件路径——命令行 --apply 时由调用方给
pub fn allow_at(cfg_path: &Path, key: &str) {
    if !valid_pub(key) {
        return;
    }
    let p = cfg_path.with_file_name("auth.json");
    let mut v = load_at(&p);
    let name = v["pending"][key]["name"].as_str().unwrap_or("").to_string();
    if let Some(m) = v["pending"].as_object_mut() {
        m.remove(key);
    }
    v["controllers"][key] = json!({ "name": name, "added": now(), "last": 0, "via": "manual" });
    save_at(&p, &v);
}
/// 配对成功（pair.rs）：把控制端记进名单，加入方式记为 via；也从待允许里拿掉
pub fn add_at(p: &Path, key: &str, name: &str, via: &str) {
    if !valid_pub(key) {
        return;
    }
    let mut v = load_at(p);
    if let Some(m) = v["pending"].as_object_mut() {
        m.remove(key);
    }
    v["controllers"][key] = json!({ "name": name, "added": now(), "last": 0, "via": via });
    save_at(p, &v);
}
#[cfg(test)]
pub fn load_for_test(cfg_path: &Path) -> Value {
    load_at(&cfg_path.with_file_name("auth.json"))
}

/// 从名单和待允许里都拿掉
pub fn remove_at(cfg_path: &Path, key: &str) {
    let p = cfg_path.with_file_name("auth.json");
    let mut v = load_at(&p);
    for k in ["controllers", "pending"] {
        if let Some(m) = v[k].as_object_mut() {
            m.remove(key);
        }
    }
    save_at(&p, &v);
}

/// 一次连接放不放行。key = 验过握手签名的控制端公钥（没带签名的老控制端是 None）；who = 给人看的来访者说明
pub fn decide(locked: bool, key: Option<&str>, who: &str, guest: bool) -> Result<(), String> {
    decide_at(&file(), locked, key, who, guest)
}
fn decide_at(p: &Path, locked: bool, key: Option<&str>, who: &str, guest: bool) -> Result<(), String> {
    if guest {
        return Ok(());
    }
    let Some(key) = key.filter(|k| valid_pub(k)) else {
        return if locked { Err("这台设备只接受已授权的控制端，而本控制端的版本太旧、出示不了身份。请升级后再试".into()) } else { Ok(()) };
    };
    let mut v = load_at(p);
    let name: String = who.chars().take(60).collect();
    if v["controllers"][key].is_object() {
        // 最近用过的时间一小时内不重复写盘
        if now().saturating_sub(v["controllers"][key]["last"].as_u64().unwrap_or(0)) > 3600 {
            v["controllers"][key]["last"] = json!(now());
            if !name.is_empty() {
                v["controllers"][key]["name"] = json!(name);
            }
            save_at(p, &v);
        }
        return Ok(());
    }
    let fp = crate::identity::fp_of(key);
    if !locked {
        log::info!("授权名单：自动记入控制端 {fp}（{name}）");
        v["controllers"][key] = json!({ "name": name, "added": now(), "last": now(), "via": "account" });
        save_at(p, &v);
        return Ok(());
    }
    log::warn!("授权名单：拒绝了名单外的控制端 {fp}（{name}）");
    let pend: &mut Map<String, Value> = v["pending"].as_object_mut().unwrap();
    pend.insert(key.to_string(), json!({ "name": name, "at": now() }));
    while pend.len() > MAX_PENDING {
        let oldest = pend.iter().min_by_key(|(_, e)| e["at"].as_u64().unwrap_or(0)).map(|(k, _)| k.clone());
        match oldest {
            Some(k) => pend.remove(&k),
            None => break,
        };
    }
    save_at(p, &v);
    Err(format!("{NOT_LISTED}请在那台电脑的客户端“设置 → 已授权的控制端”里允许本控制端（指纹 {fp}），或者用配对码配对，然后重试"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_then_locked() {
        let p = std::env::temp_dir().join(format!("sd-authz-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let (a, b) = ("A".repeat(43), "B".repeat(43));
        assert!(decide_at(&p, false, Some(&a), "甲", false).is_ok()); // 自动记入
        assert!(decide_at(&p, true, Some(&a), "甲", false).is_ok()); // 锁定后名单里的照常
        assert!(decide_at(&p, true, Some(&b), "乙", false).is_err()); // 名单外的拒绝并记进待允许
        assert!(load_at(&p)["pending"][&b].is_object());
        assert!(decide_at(&p, true, None, "老版本", false).is_err());
        assert!(decide_at(&p, false, None, "老版本", false).is_ok());
        assert!(decide_at(&p, true, None, "访客", true).is_ok());
        let _ = std::fs::remove_file(&p);
    }
}
