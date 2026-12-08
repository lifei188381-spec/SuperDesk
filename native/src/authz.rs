//! 授权名单：这台设备允许哪些控制端（按控制端公钥）连接。名单存在本机（配置文件旁边的 auth.json），
//! 由设备自己判定，不听服务器的（开放协议 docs/protocol.md 第 3 节）。
//!
//! 两种模式（配置里的 auth_mode）：
//! - 自动（默认）：服务器放行的同账号控制端第一次连上来，它的公钥自动记进名单。和以前一样省事，
//!   但“第一次”仍然信任服务器。
//! - 锁定（locked）：只认名单里的公钥。名单外的控制端被拒绝，并记进“待允许”，
//!   由坐在这台设备前的人在设置里核对指纹后点允许。服务器这时冒充不了任何人。
//! 凭设备码 + 验证码 / 访问密码来的访客不走这份名单（那条路由 access.rs 在本机核对密码）。
//!
//! 名单里每个控制端还有权限范围（协议第 3.5 节）：看画面 / 键鼠 / 终端 / 文件 / 隧道。没写范围的老条目算全部。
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
/// 权限范围（docs/protocol.md 第 3.5 节）。存盘和上线都写成名字数组，比如 ["view","control"]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Scope(u8);
impl Scope {
    /// 看画面、听声音
    pub const VIEW: u8 = 1;
    /// 键鼠、触控、手柄、剪贴板，以及改对方的显示和安全设置、生成配对码
    pub const CONTROL: u8 = 2;
    pub const TERM: u8 = 4;
    pub const FILE: u8 = 8;
    pub const TUNNEL: u8 = 16;
    /// 组网：对方（也是一台设备）可以和本机建虚拟局域网链路（mesh.rs，协议第 9 节）
    pub const NET: u8 = 32;
    pub const ALL: Scope = Scope(63);
    const NAMES: [(&'static str, u8); 6] = [("view", 1), ("control", 2), ("term", 4), ("file", 8), ("tunnel", 16), ("net", 32)];

    /// 能键鼠就一定能看画面
    fn norm(b: u8) -> Scope {
        let b = b & 63;
        Scope(if b & Self::CONTROL != 0 { b | Self::VIEW } else { b })
    }
    /// 名字数组 → 范围；不认识的名字忽略（以后新增的范围，老设备当没给）。不是数组（没写）算全部
    pub fn from_json(v: &Value) -> Scope {
        match v.as_array() {
            None => Self::ALL,
            Some(a) => Self::norm(a.iter().filter_map(|x| x.as_str()).filter_map(|n| Self::NAMES.iter().find(|e| e.0 == n).map(|e| e.1)).fold(0, |b, x| b | x)),
        }
    }
    /// "view,control" 这样的写法（命令行 --auth-scope 用）
    pub fn parse(s: &str) -> Scope {
        Self::from_json(&Value::Array(s.split(',').map(|x| json!(x.trim())).collect()))
    }
    pub fn to_json(self) -> Value {
        json!(Self::NAMES.iter().filter(|e| self.0 & e.1 != 0).map(|e| e.0).collect::<Vec<_>>())
    }
    pub fn has(self, bit: u8) -> bool {
        self.0 & bit == bit
    }
    /// 交集：签发给别人的范围不能超过自己的
    pub fn and(self, o: Scope) -> Scope {
        Self::norm(self.0 & o.0)
    }
    pub fn is_all(self) -> bool {
        self == Self::ALL
    }
    /// 给人看的名字
    pub fn label(bit: u8) -> &'static str {
        match bit {
            Self::VIEW => "看画面",
            Self::CONTROL => "键鼠控制",
            Self::TERM => "远程终端",
            Self::FILE => "文件传输",
            Self::NET => "组网",
            _ => "端口隧道",
        }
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
            .map(|(k, e)| json!({ "pub": k, "fp": crate::identity::fp_of(&k), "name": e["name"], "added": e["added"], "last": e["last"], "via": e["via"], "at": e["at"], "scope": Scope::from_json(&e["scope"]).to_json() }))
            .collect();
        out.sort_by_key(|e| std::cmp::Reverse(e["last"].as_u64().or(e["at"].as_u64()).unwrap_or(0)));
        out
    };
    json!({ "locked": crate::config::read().auth_mode == "locked", "controllers": list(&v["controllers"]), "pending": list(&v["pending"]) })
}

/// 把一把公钥放进名单（设置里点“允许”；也从待允许里拿掉）。path 是配置文件路径——命令行 --apply 时由调用方给。
/// arg 是 “公钥” 或 “公钥=view,control”（后者同时定权限范围，不写是全部）
pub fn allow_at(cfg_path: &Path, arg: &str) {
    let (key, scope) = split_arg(arg);
    let p = cfg_path.with_file_name("auth.json");
    let name = load_at(&p)["pending"][key]["name"].as_str().unwrap_or("").to_string();
    add_at(&p, key, &name, "manual", scope);
}
fn split_arg(arg: &str) -> (&str, Scope) {
    match arg.split_once('=') {
        Some((k, s)) => (k, Scope::parse(s)),
        None => (arg, Scope::ALL),
    }
}
/// 配对成功（pair.rs）或手动允许：把控制端记进名单，加入方式记为 via；也从待允许里拿掉
pub fn add_at(p: &Path, key: &str, name: &str, via: &str, scope: Scope) {
    if !valid_pub(key) {
        return;
    }
    let mut v = load_at(p);
    if let Some(m) = v["pending"].as_object_mut() {
        m.remove(key);
    }
    v["controllers"][key] = json!({ "name": name, "added": now(), "last": 0, "via": via });
    if !scope.is_all() {
        v["controllers"][key]["scope"] = scope.to_json();
    }
    save_at(p, &v);
}
/// 改名单里某个控制端的权限范围。arg 是 “公钥=view,control”；不在名单里的不管
pub fn set_scope_at(cfg_path: &Path, arg: &str) {
    let (key, scope) = split_arg(arg);
    let p = cfg_path.with_file_name("auth.json");
    let mut v = load_at(&p);
    if !v["controllers"][key].is_object() {
        return;
    }
    if scope.is_all() {
        if let Some(m) = v["controllers"][key].as_object_mut() {
            m.remove("scope");
        }
    } else {
        v["controllers"][key]["scope"] = scope.to_json();
    }
    log::info!("授权名单：控制端 {} 的权限范围改为 {}", crate::identity::fp_of(key), scope.to_json());
    save_at(&p, &v);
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

/// 一次连接放不放行，放行时给出权限范围。key = 验过握手签名的控制端公钥（没带签名的老控制端是 None）；
/// who = 给人看的来访者说明；need = 这次会话至少要的权限（Scope::VIEW 等），范围里没有就拒绝
/// linked：这个控制端同时出示、并且验过签名的旧钥匙（identity::check_answer 的“换钥匙”），没有就是 None
pub fn decide(locked: bool, key: Option<&str>, linked: Option<&str>, who: &str, guest: bool, need: u8) -> Result<Scope, String> {
    let r = decide_at(&file(), locked, key, linked, who, guest, need);
    // 名单外的同账号控制端被拒：设备前有人的话，直接把配对码亮给他（pair.rs），不用进设置里找
    if matches!(&r, Err(e) if e.starts_with(NOT_LISTED)) {
        crate::pair::popup(who);
    }
    r
}
/// 组网用（对方是一台设备，mesh.rs）。和 `decide` 的两处不同：
/// - 被拒时不亮配对码：组网在后台自己重试，不能每次都把码亮出来；
/// - 自动模式下名单里没有的设备直接放行、**不记入名单**：记进去就成了一个“全部权限”的控制端，
///   而它这次只是要组网。名单里已经有它的话，照它那一行的权限来（没勾“组网”就拒绝）
pub fn decide_net(locked: bool, key: &str, who: &str) -> Result<(), String> {
    decide_net_at(&file(), locked, key, who)
}
fn decide_net_at(p: &Path, locked: bool, key: &str, who: &str) -> Result<(), String> {
    if !valid_pub(key) {
        return Err("对方出示的公钥格式不对".into());
    }
    if !load_at(p)["controllers"][key].is_object() && !locked {
        return Ok(());
    }
    // 在名单里、或者锁定模式：和控制端走同一套判定（锁定模式下名单外的会记进“待允许”，本机的人可以在设置里点允许）
    decide_at(p, locked, Some(key), None, who, false, Scope::NET).map(|_| ())
}
fn decide_at(p: &Path, locked: bool, key: Option<&str>, linked: Option<&str>, who: &str, guest: bool, need: u8) -> Result<Scope, String> {
    // 访客、自动模式下的老控制端：和以前一样不限范围（访客自己的限制在会话里按 guest 另算）
    if guest {
        return Ok(Scope::ALL);
    }
    let Some(key) = key.filter(|k| valid_pub(k)) else {
        return if locked { Err("这台设备只接受已授权的控制端，而本控制端的版本太旧、出示不了身份。请升级后再试".into()) } else { Ok(Scope::ALL) };
    };
    let mut v = load_at(p);
    let name: String = who.chars().take(60).collect();
    // 换钥匙：新钥匙不在名单里、它出示的旧钥匙在——把那一行（权限、加入方式）原样过到新钥匙名下，旧的拿掉
    if !v["controllers"][key].is_object() {
        if let Some(old) = linked.filter(|o| *o != key && v["controllers"][*o].is_object()) {
            let entry = v["controllers"].as_object_mut().and_then(|m| m.remove(old)).unwrap_or(Value::Null);
            log::info!("授权名单：控制端换了钥匙 {} → {}（{name}），授权照旧", crate::identity::fp_of(old), crate::identity::fp_of(key));
            v["controllers"][key] = entry;
            if let Some(m) = v["pending"].as_object_mut() {
                m.remove(key);
            }
            save_at(p, &v);
        }
    }
    if v["controllers"][key].is_object() {
        let scope = Scope::from_json(&v["controllers"][key]["scope"]);
        if !scope.has(need) {
            let fp = crate::identity::fp_of(key);
            log::warn!("授权名单：控制端 {fp}（{name}）没有“{}”权限，已拒绝", Scope::label(need));
            return Err(format!("这台设备没有给本控制端（指纹 {fp}）“{}”的权限。请在那台电脑的客户端“设置 → 已授权的控制端”里勾上后重试", Scope::label(need)));
        }
        // 最近用过的时间一小时内不重复写盘
        if now().saturating_sub(v["controllers"][key]["last"].as_u64().unwrap_or(0)) > 3600 {
            v["controllers"][key]["last"] = json!(now());
            if !name.is_empty() {
                v["controllers"][key]["name"] = json!(name);
            }
            save_at(p, &v);
        }
        return Ok(scope);
    }
    let fp = crate::identity::fp_of(key);
    if !locked {
        log::info!("授权名单：自动记入控制端 {fp}（{name}）");
        v["controllers"][key] = json!({ "name": name, "added": now(), "last": now(), "via": "account" });
        save_at(p, &v);
        return Ok(Scope::ALL);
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
    Err(format!("{NOT_LISTED}输入那台电脑上显示的配对码就能加入；也可以在它的客户端“设置 → 已授权的控制端”里直接允许本控制端（指纹 {fp}）"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_scope() {
        let p = std::env::temp_dir().join(format!("sd-authz-net-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let (a, b) = ("A".repeat(43), "B".repeat(43));
        // 自动模式：名单外的设备放行，但不记进名单
        assert_eq!(decide_net_at(&p, false, &a, "甲"), Ok(()));
        assert!(!load_at(&p)["controllers"][&a].is_object());
        // 锁定模式：名单外的拒绝，记进待允许
        assert!(decide_net_at(&p, true, &a, "甲").unwrap_err().starts_with(NOT_LISTED));
        assert!(load_at(&p)["pending"][&a].is_object());
        // 在名单里：没写范围 = 全部，含组网；只给了看画面的没有组网，两种模式都拒绝
        add_at(&p, &a, "甲", "pair", Scope::ALL);
        add_at(&p, &b, "乙", "pair", Scope::parse("view"));
        assert_eq!(decide_net_at(&p, true, &a, "甲"), Ok(()));
        assert!(decide_net_at(&p, true, &b, "乙").unwrap_err().contains("组网"));
        assert!(decide_net_at(&p, false, &b, "乙").unwrap_err().contains("组网"));
        // 老名单里写全了五项的，不自动带上组网；六项都写的才是全部
        assert!(!Scope::parse("view,control,term,file,tunnel").has(Scope::NET));
        assert!(Scope::parse("view,control,term,file,tunnel,net").is_all());
        assert!(decide_net_at(&p, true, "短", "丙").is_err());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn auto_then_locked() {
        let p = std::env::temp_dir().join(format!("sd-authz-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let (a, b) = ("A".repeat(43), "B".repeat(43));
        let v = Scope::VIEW;
        assert_eq!(decide_at(&p, false, Some(&a), None, "甲", false, v), Ok(Scope::ALL)); // 自动记入
        assert!(decide_at(&p, true, Some(&a), None, "甲", false, v).is_ok()); // 锁定后名单里的照常
        assert!(decide_at(&p, true, Some(&b), None, "乙", false, v).is_err()); // 名单外的拒绝并记进待允许
        assert!(load_at(&p)["pending"][&b].is_object());
        assert!(decide_at(&p, true, None, None, "老版本", false, v).is_err());
        assert!(decide_at(&p, false, None, None, "老版本", false, v).is_ok());
        assert!(decide_at(&p, true, None, None, "访客", true, v).is_ok());
        // 换钥匙：名单里的甲出示新钥匙丙（带旧钥匙的担保）→ 那一行过到丙名下；旧钥匙不在名单里的担保不算数
        let c = "C".repeat(43);
        assert!(decide_at(&p, true, Some(&c), Some(&b), "丙", false, v).is_err());
        assert!(decide_at(&p, true, Some(&c), Some(&a), "丙", false, v).is_ok());
        assert!(load_at(&p)["controllers"][&c].is_object() && !load_at(&p)["controllers"][&a].is_object());
        assert!(load_at(&p)["pending"][&c].is_null());
        assert!(decide_at(&p, true, Some(&a), None, "甲", false, v).is_err());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn scopes() {
        assert_eq!(Scope::from_json(&Value::Null), Scope::ALL);
        assert_eq!(Scope::from_json(&json!(["control", "bogus"])).to_json(), json!(["view", "control"])); // 能控制就能看
        assert_eq!(Scope::parse("view, file"), Scope(Scope::VIEW | Scope::FILE));
        assert_eq!(Scope::ALL.and(Scope::parse("view")).to_json(), json!(["view"]));
        let dir = std::env::temp_dir().join(format!("sd-authz-scope-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cfg = dir.join("config.json");
        let p = cfg.with_file_name("auth.json");
        let a = "A".repeat(43);
        allow_at(&cfg, &format!("{a}=view"));
        assert_eq!(decide_at(&p, true, Some(&a), None, "甲", false, Scope::VIEW), Ok(Scope(Scope::VIEW)));
        assert!(decide_at(&p, true, Some(&a), None, "甲", false, Scope::TERM).is_err());
        set_scope_at(&cfg, &format!("{a}=view,term"));
        assert!(decide_at(&p, true, Some(&a), None, "甲", false, Scope::TERM).is_ok());
        // 加了“组网”之后，老的五项不再等于全部
        set_scope_at(&cfg, &format!("{a}=view,control,term,file,tunnel"));
        assert_eq!(load_at(&p)["controllers"][&a]["scope"].as_array().map(|x| x.len()), Some(5));
        set_scope_at(&cfg, &format!("{a}=view,control,term,file,tunnel,net"));
        assert!(load_at(&p)["controllers"][&a]["scope"].is_null()); // 全部 = 不写
        let _ = std::fs::remove_dir_all(&dir);
    }
}
