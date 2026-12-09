//! 别家站点（协议 8.3 第 4、5 步）：除了配置里的主服务方，控制端还可以记下另外几家站点，各自注册 / 登录。
//!
//! 账号是各家自己的：这里只存每一家的地址和登录令牌（sites.json，只有本人能读），互不相通；
//! 主服务方的令牌、账号都不会发给别家。连别家的设备写成 `设备码@站点`：
//! 登录了那一家就带它的令牌（能用它的中继），没登录就走它的免登录入口（它开放的话）。
//! 设备簿是本机的，别家的设备按 `设备码@站点` 记在同一本里，跟主服务方同步。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Site {
    /// 用户写的那个名字：`host[:port]`，小写。`设备码@站点` 里的“站点”就是它
    pub site: String,
    /// 网页 / 接口地址（http(s)://…）和信令地址（ws(s)://…），读声明得来
    pub base: String,
    pub ws: String,
    /// 开不开放免登录入口
    #[serde(default)]
    pub guest: bool,
    #[serde(default)]
    pub token: String,
    /// 登录的账号名（只为显示）
    #[serde(default)]
    pub user: String,
}

fn file() -> std::path::PathBuf {
    crate::config::path().with_file_name("sites.json")
}

static LOCK: Mutex<()> = Mutex::new(());

fn load() -> Vec<Site> {
    std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(list: &[Site]) {
    let p = file();
    let _ = std::fs::write(&p, serde_json::to_vec_pretty(list).unwrap_or_default());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
}

/// 站点名的规范写法：去掉协议和末尾的斜杠，小写
pub fn norm(addr: &str) -> String {
    let a = addr.trim().trim_end_matches('/');
    a.split_once("://").map(|x| x.1).unwrap_or(a).to_lowercase()
}

/// `设备码@站点` 这样的键是不是合规（设备簿、记住的密码都按它存）
pub fn valid_key(key: &str) -> bool {
    let (id, site) = key.split_once('@').unwrap_or((key, ""));
    id.len() == 9
        && id.bytes().all(|b| b.is_ascii_digit())
        && (!key.contains('@') || (!site.is_empty() && site.len() <= 200 && site.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))))
}

/// 给界面的列表：不含令牌
pub fn list() -> Value {
    json!(load().iter().map(|s| json!({ "site": s.site, "base": s.base, "guest": s.guest, "user": s.user, "loggedIn": !s.token.is_empty() })).collect::<Vec<_>>())
}

pub fn get(site: &str) -> Option<Site> {
    let n = norm(site);
    load().into_iter().find(|s| s.site == n)
}

/// 读这一家的声明并记下来（已经记过的刷新地址和“开不开放免登录”，令牌留着）。阻塞调用。
/// 写的就是主服务方时报错：它不算“别家”
pub fn add(addr: &str) -> Result<Site, String> {
    let (base, ws, guest) = crate::signaling::site_info(addr)?;
    if base.trim_end_matches('/') == crate::update::http_base(&crate::config::read().server).trim_end_matches('/') {
        return Err("这就是本机现在用的服务器，不用另外添加".into());
    }
    let n = norm(addr);
    let _g = LOCK.lock().unwrap();
    let mut all = load();
    let s = match all.iter_mut().find(|s| s.site == n) {
        Some(s) => {
            // 换了地址（比如从 http 换成 https）：以前的令牌不能发到新地址去
            if s.base != base {
                s.token.clear();
                s.user.clear();
            }
            (s.base, s.ws, s.guest) = (base, ws, guest);
            s.clone()
        }
        None => {
            if all.len() >= 16 {
                return Err("最多记 16 家站点".into());
            }
            let s = Site { site: n, base, ws, guest, ..Default::default() };
            all.push(s.clone());
            s
        }
    };
    save(&all);
    Ok(s)
}

pub fn remove(site: &str) {
    let n = norm(site);
    let _g = LOCK.lock().unwrap();
    let mut all = load();
    all.retain(|s| s.site != n);
    save(&all);
}

/// 检测一个地址是哪种服务中心、有哪些能力（服务中心页用；只读，不记任何东西）。阻塞调用。
/// - `stun:` / `turn:` / `turns:` 开头：只提供打洞 / 中继的中心，发一个 STUN 绑定请求看它在不在
/// - 其余当站点地址：读它的声明（规范第 8 节的 /.well-known/superdesk），能力照声明里写的报
/// - 读不到声明、但同一个主机的 3478 端口有 STUN 应答：也算一家只管打洞的中心
pub fn probe(addr: &str) -> Result<Value, String> {
    let a = addr.trim().trim_end_matches('/');
    if a.is_empty() {
        return Err("先填地址".into());
    }
    let low = a.to_lowercase();
    if let Some((scheme, rest)) = low.split_once(':').filter(|(s, _)| matches!(*s, "stun" | "turn" | "turns")) {
        let hp = rest.split('?').next().unwrap_or_default().trim_start_matches('/');
        if hp.is_empty() || !hp.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)) {
            return Err("地址不对，写成 stun:主机:端口 或 turn:主机:端口".into());
        }
        // 没写端口的补上默认的（[v6] 字面地址以 ] 结尾也是没写端口）
        let hp = if hp.ends_with(']') || !hp.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) { format!("{hp}:{}", if scheme == "turns" { 5349 } else { 3478 }) } else { hp.to_string() };
        let tcp = scheme == "turns" || low.contains("transport=tcp");
        // 走 TCP / TLS 的中继没法用一个 UDP 包探，照实说没测
        let rtt = if tcp { None } else { crate::netdiag::stun_alive(&hp) };
        let host = hp.rsplit_once(':').map(|x| x.0).unwrap_or(&hp).to_string();
        return Ok(json!({
            "kind": "ice", "name": host, "url": format!("{scheme}:{hp}{}", if low.contains("transport=tcp") { "?transport=tcp" } else { "" }),
            "stun": scheme == "stun", "turn": scheme != "stun", "alive": rtt.is_some(), "rtt": rtt, "tested": !tcp,
        }));
    }
    let host = a.split_once("://").map(|x| x.1).unwrap_or(a).to_lowercase();
    if host.len() > 200 || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)) {
        return Err("地址不对，写成 域名、域名:端口，或者 stun: / turn: 开头的打洞中继地址".into());
    }
    let bases: Vec<String> =
        if a.starts_with("http://") || a.starts_with("https://") { vec![a.to_string()] } else if a.starts_with("ws://") || a.starts_with("wss://") { vec![crate::update::http_base(a)] } else { vec![format!("https://{host}"), format!("http://{host}")] };
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
    for base in bases {
        let Some(body) = agent.get(&format!("{base}/.well-known/superdesk")).call().ok().and_then(|r| r.into_string().ok()) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&body) else { continue };
        if !v.is_object() || v["v"].is_null() {
            continue;
        }
        let rz = &v["rendezvous"];
        let strs = |x: &Value| -> Vec<String> { x.as_array().into_iter().flatten().filter_map(|u| u.as_str().map(String::from)).take(8).collect() };
        let main = base.trim_end_matches('/') == crate::update::http_base(&crate::config::read().server).trim_end_matches('/');
        return Ok(json!({
            "kind": "site", "name": host, "site": norm(&host), "base": base, "secure": base.starts_with("https://"), "main": main,
            "software": v["software"]["name"].as_str().unwrap_or_default().chars().take(40).collect::<String>(),
            "build": v["software"]["build"].as_str().unwrap_or_default().chars().take(40).collect::<String>(),
            "proto": v["identity"]["proto"].as_str().unwrap_or_default().chars().take(20).collect::<String>(),
            "rendezvous": rz.is_object(), "guest": rz["guest"] == true, "openHost": rz["openHost"] == true,
            // 这一家公布在声明里的接入密钥（本来就是公开的）：让本机去那里上线时界面原样带上，不显示
            "hostKey": rz["hostKey"].as_str().is_some_and(|k| !k.is_empty()),
            "hostKeyPub": rz["hostKey"].as_str().filter(|k| k.len() <= 200).unwrap_or_default(),
            "stun": strs(&v["stun"]), "turn": strs(&v["turn"]["urls"]),
            "terms": v["terms"].as_str().filter(|t| t.starts_with("http")).unwrap_or_default(),
        }));
    }
    // 没有声明：看它是不是一台单独的打洞服务器
    let hp = if host.ends_with(']') || !host.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) { format!("{host}:3478") } else { host.clone() };
    if let Some(rtt) = crate::netdiag::stun_alive(&hp) {
        let name = hp.rsplit_once(':').map(|x| x.0).unwrap_or(&hp).to_string();
        return Ok(json!({ "kind": "ice", "name": name, "url": format!("stun:{hp}"), "stun": true, "turn": false, "alive": true, "rtt": rtt, "tested": true }));
    }
    Err(format!("{host} 上读不到服务声明，{hp} 上也没有打洞服务应答：地址不对，或者那不是 SuperDesk 协议的服务中心"))
}

fn set_token(site: &str, token: &str, user: &str) {
    let _g = LOCK.lock().unwrap();
    let mut all = load();
    if let Some(s) = all.iter_mut().find(|s| s.site == site) {
        s.token = token.to_string();
        s.user = user.to_string();
    }
    save(&all);
}

fn post(url: &str, body: Value, what: &str) -> Result<Value, String> {
    let resp = ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build().post(url).set("Content-Type", "application/json").send_string(&body.to_string());
    let text = match resp {
        Ok(r) => r.into_string().map_err(|e| e.to_string())?,
        Err(ureq::Error::Status(_, r)) => {
            let v: Value = serde_json::from_str(&r.into_string().unwrap_or_default()).unwrap_or_default();
            return Err(v["error"].as_str().map(String::from).unwrap_or_else(|| format!("{what}失败")));
        }
        Err(e) => return Err(format!("连不上这家站点：{e}")),
    };
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// 在这一家登录（invite 不为空 = 凭邀请码注册新账号）。阻塞调用。密码只发给这一家
pub fn login(site: &str, username: &str, password: &str, invite: &str) -> Result<(), String> {
    let s = get(site).ok_or("还没有添加这家站点")?;
    let v = if invite.trim().is_empty() {
        post(&format!("{}/api/login", s.base), json!({ "username": username.trim(), "password": password }), "登录")?
    } else {
        post(&format!("{}/api/register", s.base), json!({ "username": username.trim(), "password": password, "invite": invite.trim() }), "注册")?
    };
    let token = v["token"].as_str().ok_or("这家站点没有返回令牌")?;
    set_token(&s.site, token, username.trim());
    log::info!("已在站点 {} 登录", s.site);
    Ok(())
}

pub fn logout(site: &str) {
    set_token(&norm(site), "", "");
}

/// 这一家账号名下（和它的设备簿里）的设备：临时连一下它的信令，拿到列表就断开
pub async fn devices(site: &str) -> Result<Value, String> {
    let s = get(site).ok_or("还没有添加这家站点")?;
    if s.token.is_empty() {
        return Err("还没有登录这家站点".into());
    }
    let (ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(&s.ws)).await.map_err(|_| "连接这家站点超时".to_string())?.map_err(|e| format!("连不上这家站点：{e}"))?;
    let (mut sink, mut stream) = ws.split();
    sink.send(Message::Text(json!({ "type": "auth", "token": s.token }).to_string().into())).await.map_err(|e| e.to_string())?;
    let r = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(Ok(msg)) = stream.next().await {
            let Message::Text(text) = msg else { continue };
            let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
            match m["type"].as_str() {
                Some("denied") => {
                    set_token(&s.site, "", "");
                    return Err("在这家站点的登录已失效，请重新登录".to_string());
                }
                Some("devices") => {
                    // 只留界面用得着的几项
                    let list: Vec<Value> = m["list"].as_array().into_iter().flatten().filter(|d| d["id"].as_str().is_some_and(|i| i.len() == 9))
                        .map(|d| json!({ "id": d["id"], "name": d["name"], "platform": d["platform"], "online": d["online"], "mine": d["mine"], "version": d["version"] }))
                        .collect();
                    return Ok(json!(list));
                }
                _ => {}
            }
        }
        Err("这家站点断开了连接".to_string())
    })
    .await
    .map_err(|_| "这家站点没有回应".to_string())?;
    let _ = sink.close().await;
    r
}

/// 远控窗口（标签）连的是哪台设备（`设备码` 或 `设备码@站点`）。窗口标签里放不下站点名，记在这里；
/// 页面回传“记住密码”时按它存（见 clipnative.rs）
static WINDOWS: std::sync::LazyLock<Mutex<HashMap<String, String>>> = std::sync::LazyLock::new(Default::default);
pub fn window_set(label: &str, key: &str) {
    let mut g = WINDOWS.lock().unwrap();
    if g.len() > 200 {
        g.clear();
    }
    g.insert(label.to_string(), key.to_string());
}
pub fn window_key(label: &str) -> Option<String> {
    WINDOWS.lock().unwrap().get(label).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert!(valid_key("123456789"));
        assert!(valid_key("123456789@desk.example.com"));
        assert!(valid_key("123456789@192.168.1.10:8765"));
        assert!(valid_key("123456789@[::1]:8765"));
        assert!(!valid_key("12345678"));
        assert!(!valid_key("123456789@"));
        assert!(!valid_key("123456789@a b"));
        assert!(!valid_key("123456789@a/b"));
        assert!(!valid_key("abc@desk.example.com"));
        assert_eq!(norm(" HTTPS://Desk.Example.com/ "), "desk.example.com");
        assert_eq!(norm("192.168.1.10:8765"), "192.168.1.10:8765");
    }

    /// 对着一台真服务器走一遍：添加、登录、取名下设备、退出。平时不跑：
    /// HOME=<临时目录> SD_SITE=127.0.0.1:18766 SD_USER=admin SD_PASS=… cargo test sites::tests::live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live() {
        let (site, user, pass) = (std::env::var("SD_SITE").unwrap(), std::env::var("SD_USER").unwrap(), std::env::var("SD_PASS").unwrap());
        std::fs::create_dir_all(file().parent().unwrap()).unwrap();
        let s = add(&site).unwrap();
        println!("声明：{} {} 免登录={}", s.base, s.ws, s.guest);
        let rt = tokio::runtime::Runtime::new().unwrap();
        assert!(rt.block_on(devices(&site)).unwrap_err().contains("还没有登录"));
        assert!(login(&site, &user, "wrong-password-x", "").is_err());
        login(&site, &user, &pass, "").unwrap();
        assert_eq!(list()[0]["loggedIn"], true);
        assert!(!std::fs::read_to_string(file()).unwrap().is_empty() && list()[0].get("token").is_none());
        let d = rt.block_on(devices(&site)).unwrap();
        println!("名下设备：{d}");
        logout(&site);
        assert_eq!(list()[0]["loggedIn"], false);
        remove(&site);
        assert_eq!(list().as_array().unwrap().len(), 0);
    }
}
