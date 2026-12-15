//! 本机管理页：被控端自己带的一个小网页，看状态、改设置。给不带界面的版本用
//! （Linux 服务器版、Windows 7 兼容版）；页面不依赖任何框架，老浏览器也能开。
//!
//! 谁能进：
//!   - 本机：`superdesk`（不带参数）或双击图标，会用一次性的本机令牌打开浏览器，不用输密码；
//!   - 内网别的机器（webui = lan 时）：输管理密码。密码不在网上传：用和访问密码同一套核对办法
//!     （CPace，pake.rs，用途标签 admin），服务端只存加盐哈希。10 分钟内错 5 次锁 10 分钟。
//! 页面和接口走的是明文 HTTP：同一个内网里能抓包的人看得到内容（看不到密码）。只适合可信的内网。
//! 这里只管“这台设备怎么管自己”，和别人能不能连进来无关——那一关仍然只有 access.rs。
use crate::config::Config;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const PORT: u16 = 8769;
const PAGE: &str = include_str!("webui.html");
/// 登录用的密码核对脚本：就是网页端那两份（纯 JS，不依赖 https）
const PAIR_JS: &str = concat!(include_str!("../../web/identity.js"), "\n", include_str!("../../web/pair.js"));
const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
/// CPace 里“设备码”那一项：管理页不想对没登录的人暴露设备码，用个固定的名字
const PAKE_DEVICE: &str = "webui";

#[derive(Default)]
struct State {
    /// 会话令牌 -> 到期时间
    sessions: HashMap<String, Instant>,
    /// 登录到一半的：sid -> (期望的确认码, 开始时间)
    pending: HashMap<String, ([u8; 32], Instant)>,
    fails: Vec<Instant>,
    locked: Option<Instant>,
}
static STATE: Mutex<Option<State>> = Mutex::new(None);
/// 本机令牌：写在配置目录的 webui.json 里，本机的 `superdesk` 命令读它来打开页面
static LOCAL_TOKEN: Mutex<String> = Mutex::new(String::new());

fn token() -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>())
}

/// 开不开、对谁开。没设过时：Linux 对内网开，其它不带界面的版本只对本机开，带界面的版本不开
pub fn mode(cfg: &Config) -> &'static str {
    match cfg.webui.as_str() {
        "lan" => "lan",
        "local" => "local",
        "off" => "off",
        _ if cfg!(feature = "ui") => "off",
        _ if cfg!(target_os = "linux") => "lan",
        _ => "local",
    }
}

fn info_path() -> std::path::PathBuf {
    crate::config::path().with_file_name("webui.json")
}

/// 本机打开管理页的地址（带一次性的本机令牌）。被控端没在跑、或者没开管理页时是 None
pub fn local_url() -> Option<String> {
    let p = crate::config::effective_path().with_file_name("webui.json");
    let v: Value = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
    let (port, t) = (v["port"].as_u64()?, v["token"].as_str()?);
    // 文件是上一次运行留下的话，端口上没人在听
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port as u16)), Duration::from_millis(500)).ok()?;
    Some(format!("http://127.0.0.1:{port}/?t={t}"))
}

/// 被控端启动时调：开监听。失败只记日志，不影响被控端本身
pub fn spawn(cfg: &Config) {
    let m = mode(cfg);
    let _ = std::fs::remove_file(info_path());
    if m == "off" {
        return;
    }
    let host: IpAddr = if m == "lan" { [0, 0, 0, 0].into() } else { [127, 0, 0, 1].into() };
    let listener = match TcpListener::bind((host, PORT)).or_else(|_| TcpListener::bind((host, 0))) {
        Ok(l) => l,
        Err(e) => {
            log::warn!("管理页：开不了监听（{e}）");
            return;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(PORT);
    let t = token();
    *LOCAL_TOKEN.lock().unwrap() = t.clone();
    *STATE.lock().unwrap() = Some(State::default());
    let p = info_path();
    if std::fs::write(&p, json!({ "port": port, "token": t }).to_string()).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
    }
    log::info!("管理页：http://{}:{port}/（{}）", if m == "lan" { "本机地址" } else { "127.0.0.1" }, if m == "lan" { "对内网开放，别的机器要输管理密码" } else { "只有本机能开" });
    let _ = std::thread::Builder::new().name("webui".into()).spawn(move || {
        for conn in listener.incoming().flatten() {
            let _ = std::thread::Builder::new().name("webui-conn".into()).spawn(move || {
                let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
                let _ = conn.set_write_timeout(Some(Duration::from_secs(10)));
                serve(conn);
            });
        }
    });
}

// ---------- HTTP ----------

pub struct Req {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub local: bool,
}
pub struct Resp {
    pub code: u16,
    pub ctype: &'static str,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
}
impl Resp {
    fn json(code: u16, v: Value) -> Self {
        Resp { code, ctype: "application/json; charset=utf-8", body: v.to_string().into_bytes(), headers: vec![] }
    }
    fn err(code: u16, why: &str) -> Self {
        Self::json(code, json!({ "error": why }))
    }
    fn with(mut self, k: &str, v: String) -> Self {
        self.headers.push((k.into(), v));
        self
    }
}

/// 读一个请求。头最多 16KB，正文最多 64KB；不合规返回 None
fn read_req(conn: &mut TcpStream, local: bool) -> Option<Req> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > 16 * 1024 {
            return None;
        }
        let n = conn.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = std::str::from_utf8(&buf[..head_end]).ok()?.to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_string(), first.next()?.to_string());
    let headers: HashMap<String, String> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if len > 64 * 1024 {
        return None;
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = conn.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(len);
    let (path, query) = target.split_once('?').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or((target.clone(), String::new()));
    Some(Req { method, path, query, headers, body, local })
}

fn serve(mut conn: TcpStream) {
    let local = conn.peer_addr().map(|a| a.ip().is_loopback()).unwrap_or(false);
    let Some(req) = read_req(&mut conn, local) else { return };
    let r = handle(&req);
    let reason = match r.code { 200 => "OK", 302 => "Found", 400 => "Bad Request", 401 => "Unauthorized", 403 => "Forbidden", 404 => "Not Found", 429 => "Too Many Requests", _ => "Error" };
    let mut out = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n",
        r.code, r.ctype, r.body.len()
    );
    for (k, v) in &r.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let _ = conn.write_all(out.as_bytes());
    let _ = conn.write_all(&r.body);
    let _ = conn.flush();
}

/// Host 只认 IP 或 localhost：别的网站把自己的域名解析到这台机器的内网地址（DNS 重绑定）时，Host 会是它的域名
fn host_ok(h: &str) -> bool {
    let name = h.rsplit_once(':').filter(|(a, p)| !a.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).map(|(a, _)| a).unwrap_or(h);
    let name = name.trim_start_matches('[').trim_end_matches(']');
    name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok()
}

fn cookie(req: &Req) -> Option<String> {
    req.headers.get("cookie")?.split(';').filter_map(|c| c.trim().strip_prefix("sdw=")).next().map(String::from)
}

fn authed(req: &Req) -> bool {
    let Some(c) = cookie(req) else { return false };
    let mut g = STATE.lock().unwrap();
    let Some(st) = g.as_mut() else { return false };
    let now = Instant::now();
    st.sessions.retain(|_, exp| *exp > now);
    st.sessions.contains_key(&c)
}

fn new_session() -> String {
    let t = token();
    let mut g = STATE.lock().unwrap();
    let st = g.get_or_insert_with(State::default);
    if st.sessions.len() >= 16 {
        // 满了：丢最早到期的
        if let Some(k) = st.sessions.iter().min_by_key(|(_, e)| **e).map(|(k, _)| k.clone()) {
            st.sessions.remove(&k);
        }
    }
    st.sessions.insert(t.clone(), Instant::now() + SESSION_TTL);
    t
}
fn session_cookie(t: &str) -> String {
    format!("sdw={t}; HttpOnly; SameSite=Strict; Path=/")
}

pub fn handle(req: &Req) -> Resp {
    if !req.headers.get("host").is_some_and(|h| host_ok(h)) {
        return Resp::err(400, "请用 IP 地址打开这个页面");
    }
    // 改东西的请求必须是本页面自己发的：带自定义头（别的网站的表单带不了），来源也要对得上
    if req.method == "POST" {
        let host = req.headers.get("host").cloned().unwrap_or_default();
        let origin_ok = req.headers.get("origin").map_or(true, |o| o.strip_prefix("http://") == Some(host.as_str()));
        if req.headers.get("x-sd").map(String::as_str) != Some("1") || !origin_ok {
            return Resp::err(403, "请求来源不对");
        }
    }
    let body = || serde_json::from_slice::<Value>(&req.body).unwrap_or(Value::Null);
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => {
            // 本机令牌：只认从本机来的；换成会话后跳回不带令牌的地址
            if let Some(t) = req.query.split('&').find_map(|kv| kv.strip_prefix("t=")) {
                let ok = req.local && !t.is_empty() && *LOCAL_TOKEN.lock().unwrap() == t;
                let r = Resp { code: 302, ctype: "text/plain", body: vec![], headers: vec![("Location".into(), "/".into())] };
                return if ok { r.with("Set-Cookie", session_cookie(&new_session())) } else { r };
            }
            Resp { code: 200, ctype: "text/html; charset=utf-8", body: PAGE.as_bytes().to_vec(), headers: vec![] }
        }
        ("GET", "/pair.js") => Resp { code: 200, ctype: "application/javascript; charset=utf-8", body: PAIR_JS.as_bytes().to_vec(), headers: vec![] },
        ("GET", "/api/hello") => {
            let cfg = crate::config::read();
            // 没登录的人只看得到：名字、版本、登录要用的盐
            Resp::json(200, json!({ "authed": authed(req), "name": cfg.name, "version": crate::update::VERSION, "salt": cfg.admin_salt, "hasPass": !cfg.admin_hash.is_empty(), "local": req.local }))
        }
        ("POST", "/api/login") => login(&crate::config::read(), &body()),
        ("POST", "/api/logout") => {
            if let (Some(c), Some(st)) = (cookie(req), STATE.lock().unwrap().as_mut()) {
                st.sessions.remove(&c);
            }
            Resp::json(200, json!({ "ok": true })).with("Set-Cookie", "sdw=; Max-Age=0; Path=/".into())
        }
        ("GET", "/api/state") if authed(req) => Resp::json(200, state()),
        // 生成认领码：把这台设备登记到账号名下用（claim.rs）。码只在这一页显示，要在控制台登录账号后输入
        ("POST", "/api/claim") if authed(req) => match crate::claim::code() {
            Ok((code, owners)) => Resp::json(200, json!({ "code": code, "owners": owners })),
            Err(why) => Resp::err(400, &why),
        },
        ("POST", "/api/set") if authed(req) => match apply(&body()) {
            Ok(restart) => {
                if restart {
                    // 名字、服务器、访问密码这些要重新上线才生效：应答发出去之后退出，由系统服务把被控端重新拉起来
                    std::thread::spawn(|| {
                        std::thread::sleep(Duration::from_millis(600));
                        log::info!("管理页：设置已改，重启被控端使其生效");
                        std::process::exit(0);
                    });
                }
                Resp::json(200, json!({ "ok": true, "restart": restart }))
            }
            Err(why) => Resp::err(400, &why),
        },
        (_, p) if p.starts_with("/api/") => Resp::err(401, "请先登录"),
        _ => Resp::err(404, "没有这个页面"),
    }
}

// ---------- 登录 ----------

/// 管理密码的核对。第 1 步：{step:1, sid, ctl, y} → {dev, y, mac}；第 3 步：{step:3, sid, mac} → 会话
fn login(cfg: &Config, d: &Value) -> Resp {
    if cfg.admin_hash.is_empty() {
        return Resp::err(403, "这台设备还没有设管理密码，只能在本机打开管理页");
    }
    let sid = d["sid"].as_str().unwrap_or_default();
    if sid.is_empty() || sid.len() > 64 {
        return Resp::err(400, "消息格式不对");
    }
    let now = Instant::now();
    let mut g = STATE.lock().unwrap();
    let st = g.get_or_insert_with(State::default);
    match d["step"].as_u64() {
        Some(1) => {
            if st.locked.is_some_and(|t| t > now) {
                return Resp::err(429, "密码输错次数太多，请 10 分钟后再试");
            }
            let ctl = d["ctl"].as_str().unwrap_or_default();
            let Some(dev) = crate::identity::public(&cfg.sk) else { return Resp::err(400, "这台设备还没有身份密钥") };
            if !crate::authz::valid_pub(ctl) {
                return Resp::err(400, "消息格式不对");
            }
            let mut wide = [0u8; 64];
            wide[..32].copy_from_slice(&rand::random::<[u8; 32]>());
            wide[32..].copy_from_slice(&rand::random::<[u8; 32]>());
            let y = crate::pake::scalar_from_wide(&wide);
            let secret = format!("f:{}", cfg.admin_hash);
            let Some(r) = crate::pake::respond_as("admin", &secret, PAKE_DEVICE, &dev, sid, ctl, d["y"].as_str().unwrap_or_default(), &y) else {
                return Resp::err(400, "消息格式不对");
            };
            // 确认码一发出去对方就知道猜没猜对：这里就算一次尝试，登录成功再清掉
            st.fails.retain(|t| now.duration_since(*t) < Duration::from_secs(600));
            st.fails.push(now);
            if st.fails.len() >= 5 {
                st.fails.clear();
                st.locked = Some(now + Duration::from_secs(600));
                log::warn!("管理页：管理密码连续输错 5 次，10 分钟内不再接受登录");
            }
            st.pending.retain(|_, (_, at)| now.duration_since(*at) < Duration::from_secs(60));
            if st.pending.len() >= 8 {
                st.pending.clear();
            }
            st.pending.insert(sid.to_string(), (r.expect, now));
            Resp::json(200, json!({ "v": 1, "step": 2, "sid": sid, "dev": dev, "y": r.y, "mac": r.mac }))
        }
        Some(3) => {
            let Some((expect, at)) = st.pending.remove(sid) else { return Resp::err(400, "登录超时，请重试") };
            if now.duration_since(at) >= Duration::from_secs(60) || !crate::pake::check_mac(&expect, d["mac"].as_str().unwrap_or_default()) {
                return Resp::err(403, "管理密码不对");
            }
            st.fails.clear();
            drop(g);
            Resp::json(200, json!({ "ok": true })).with("Set-Cookie", session_cookie(&new_session()))
        }
        _ => Resp::err(400, "消息格式不对"),
    }
}

// ---------- 状态与设置 ----------

fn state() -> Value {
    let cfg = crate::config::read();
    let st = crate::status::read();
    json!({
        "version": crate::update::VERSION,
        "platform": if cfg!(target_os = "macos") { "darwin" } else if cfg!(windows) { "win32" } else { "linux" },
        "os": crate::status::os_version(),
        "screen": !cfg!(target_os = "linux"),
        "id": cfg.id, "name": cfg.name, "server": cfg.server, "hasKey": !cfg.key.is_empty(),
        "fp": crate::identity::fingerprint(&cfg.sk).unwrap_or_default(),
        "state": st["state"], "message": st["message"], "sessions": st["sessions"],
        "access": { "mode": crate::access::mode(&cfg), "code": st["access"]["code"], "fixed": !cfg.access_hash.is_empty() },
        "term": crate::perm::term_on(&cfg), "tunnel": crate::perm::tunnel_on(&cfg), "bridge": !cfg.no_bridge, "wallShare": crate::wallpaper::share_mode(&cfg),
        "net": crate::mesh::state(),
        "iceExtra": cfg.ice_extra, "serversExtra": cfg.servers_extra,
        "webui": mode(&cfg), "hasAdminPass": !cfg.admin_hash.is_empty(),
        "blankOk": cfg!(all(windows, not(feature = "win7"))), "blankPhysical": cfg.blank_physical,
    })
}

/// 改设置。返回要不要重启被控端才生效
fn apply(d: &Value) -> Result<bool, String> {
    let mut cfg = crate::config::load().map_err(|e| e.to_string())?;
    let old = cfg.clone();
    let s = |k: &str| d[k].as_str().map(|v| v.trim().to_string());
    if let Some(v) = s("name") {
        if v.is_empty() || v.chars().count() > 40 {
            return Err("名称要 1～40 个字".into());
        }
        cfg.name = v;
    }
    if let Some(v) = s("server") {
        let v = v.trim_end_matches('/').to_string();
        if !(v.starts_with("ws://") || v.starts_with("wss://")) {
            return Err("服务器地址要以 ws:// 或 wss:// 开头，例如 ws://example.com:8765".into());
        }
        cfg.server = v;
    }
    if let Some(v) = s("key").filter(|v| !v.is_empty()) {
        cfg.key = v;
    }
    if let Some(v) = s("accessMode") {
        if !matches!(v.as_str(), "temp" | "fixed" | "both" | "off") {
            return Err("访问方式不对".into());
        }
        cfg.access_mode = v;
    }
    if let Some(v) = d["accessPass"].as_str() {
        if !v.is_empty() && v.chars().count() < 6 {
            return Err("固定密码至少 6 位".into());
        }
        cfg.set_access_pass(v);
    }
    if matches!(crate::access::mode(&cfg), "fixed") && cfg.access_hash.is_empty() {
        return Err("选了“只用固定密码”，要先设一个固定密码".into());
    }
    let onoff = |k: &str| d[k].as_bool().map(|b| if b { "on".to_string() } else { "off".to_string() });
    if let Some(v) = onoff("term") {
        cfg.term_policy = v;
    }
    if let Some(v) = onoff("tunnel") {
        cfg.tunnel_policy = v;
        cfg.no_tunnel = false;
    }
    if let Some(v) = s("wallShare") {
        if !matches!(v.as_str(), "account" | "all" | "off") {
            return Err("桌面壁纸的设置不对".into());
        }
        cfg.wall_share = v;
    }
    if let Some(v) = d["bridge"].as_bool() {
        cfg.no_bridge = !v;
    }
    if let Some(v) = d["net"].as_bool() {
        cfg.net = v;
    }
    if let Some(v) = d["blankPhysical"].as_bool() {
        cfg.blank_physical = v;
    }
    // 开放网段（协议 9.6）：只有能进本机管理页的人能改（本机令牌或管理密码），服务器那边改不了
    if let Some(v) = d["netSubnets"].as_str() {
        cfg.net_subnets = crate::mesh::join_subnets(&crate::mesh::parse_subnets(v, None)?);
    }
    if let Some(v) = d["netRoutes"].as_str() {
        cfg.net_routes = crate::mesh::join_accept(&crate::mesh::parse_accept(v));
    }
    if let Some(v) = d["iceExtra"].as_str() {
        cfg.ice_extra = crate::signaling::normalize_ice_extra(v)?;
    }
    if let Some(v) = d["serversExtra"].as_str() {
        cfg.servers_extra = crate::signaling::normalize_servers_extra(v)?;
    }
    if let Some(v) = s("webui") {
        if !matches!(v.as_str(), "lan" | "local") {
            return Err("管理页的开放范围不对".into());
        }
        cfg.webui = v;
    }
    if let Some(v) = d["adminPass"].as_str() {
        if !v.is_empty() && v.chars().count() < 8 {
            return Err("管理密码至少 8 位".into());
        }
        cfg.set_admin_pass(v);
    }
    cfg.save().map_err(|e| e.to_string())?;
    // 组网的设置、摘物理屏、管理密码是随用随读的，不用重启；其余的要重新上线才生效
    let mut a = serde_json::to_value(&old).unwrap_or_default();
    let mut b = serde_json::to_value(&cfg).unwrap_or_default();
    for k in ["net", "net_subnets", "net_routes", "blank_physical", "admin_hash", "admin_salt"] {
        a[k] = Value::Null;
        b[k] = Value::Null;
    }
    Ok(a != b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, target: &str, body: &str, extra: &[(&str, &str)], local: bool) -> Req {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let mut headers: HashMap<String, String> = [("host".to_string(), "192.168.1.5:8769".to_string())].into();
        for (k, v) in extra {
            headers.insert(k.to_string(), v.to_string());
        }
        Req { method: method.into(), path: path.into(), query: query.into(), headers, body: body.as_bytes().to_vec(), local }
    }

    #[test]
    fn hosts() {
        assert!(host_ok("192.168.1.5:8769") && host_ok("127.0.0.1") && host_ok("localhost:8769") && host_ok("[::1]:8769"));
        assert!(!host_ok("evil.example.com") && !host_ok("evil.example.com:8769") && !host_ok(""));
    }

    /// 两个测试都要动全局的登录状态：一个一个来
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn gate() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        *STATE.lock().unwrap() = Some(State::default());
        *LOCAL_TOKEN.lock().unwrap() = "tok".into();
        // 域名打开的（DNS 重绑定）一律不理
        assert_eq!(handle(&req("GET", "/", "", &[("host", "evil.example.com")], false)).code, 400);
        // 没登录：页面能开，接口不给
        assert_eq!(handle(&req("GET", "/", "", &[], false)).code, 200);
        assert_eq!(handle(&req("GET", "/api/state", "", &[], false)).code, 401);
        assert_eq!(handle(&req("POST", "/api/set", "{}", &[("x-sd", "1")], false)).code, 401);
        // 改东西的请求：没带自定义头、或者来源是别的网站，都不行
        assert_eq!(handle(&req("POST", "/api/logout", "", &[], false)).code, 403);
        assert_eq!(handle(&req("POST", "/api/logout", "", &[("x-sd", "1"), ("origin", "http://evil.example.com")], false)).code, 403);
        assert_eq!(handle(&req("POST", "/api/logout", "", &[("x-sd", "1"), ("origin", "http://192.168.1.5:8769")], false)).code, 200);
        // 本机令牌：只认本机来的、令牌对的
        let set = |r: &Resp| r.headers.iter().find(|(k, _)| k == "Set-Cookie").map(|(_, v)| v.clone());
        assert!(set(&handle(&req("GET", "/?t=tok", "", &[], false))).is_none(), "别的机器拿着令牌也不行");
        assert!(set(&handle(&req("GET", "/?t=bad", "", &[], true))).is_none());
        let c = set(&handle(&req("GET", "/?t=tok", "", &[], true))).expect("本机令牌换会话");
        let c = c.split(';').next().unwrap().to_string();
        assert!(authed(&req("GET", "/api/state", "", &[("cookie", &c)], false)));
        assert!(!authed(&req("GET", "/api/state", "", &[("cookie", "sdw=nope")], false)));
    }

    #[test]
    fn password_login() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        *STATE.lock().unwrap() = Some(State::default());
        let mut cfg = Config { sk: crate::identity::new_key(), ..Default::default() };
        assert_eq!(login(&cfg, &json!({ "step": 1, "sid": "a" })).code, 403, "没设管理密码不能登录");
        cfg.set_admin_pass("correct horse");
        let dev = crate::identity::public(&cfg.sk).unwrap();
        let ctl = crate::identity::public(&crate::identity::new_key()).unwrap();
        let run = |sid: &str, pass: &str| -> Resp {
            let secret = format!("f:{}", crate::access::hash(&cfg.admin_salt, pass));
            let b = crate::pake::begin_as("admin", &secret, PAKE_DEVICE, sid, &ctl, &crate::pake::random_scalar());
            let r = login(&cfg, &json!({ "step": 1, "sid": sid, "ctl": ctl, "y": b.y }));
            if r.code != 200 {
                return r;
            }
            let m: Value = serde_json::from_slice(&r.body).unwrap();
            assert_eq!(m["dev"], dev);
            match crate::pake::finish_as("admin", &b, sid, &ctl, &dev, m["y"].as_str().unwrap(), m["mac"].as_str().unwrap()) {
                Some(mac) => login(&cfg, &json!({ "step": 3, "sid": sid, "mac": mac })),
                None => Resp::err(403, "确认码对不上"),
            }
        };
        assert_eq!(run("s1", "wrong pass").code, 403);
        let ok = run("s2", "correct horse");
        assert_eq!(ok.code, 200);
        assert!(ok.headers.iter().any(|(k, v)| k == "Set-Cookie" && v.starts_with("sdw=")));
        // 连错 5 次锁住，对的密码也进不去
        for i in 0..5 {
            let _ = run(&format!("w{i}"), "nope");
        }
        assert_eq!(run("s3", "correct horse").code, 429);
    }
}
