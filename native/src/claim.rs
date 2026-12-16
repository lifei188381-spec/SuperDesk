//! 把本机登记到账号名下（不带界面的版本用；带界面的客户端登录时自动登记，见 tunnel_client.rs）。
//!
//! 没有归属账号的设备不组网（协议 9.1）。这里不在服务器上输账号密码：凭设备的注册口令向服务器换一个
//! 一次性的认领码（10 分钟有效），登录了账号的人在网页控制台“设备”页输这个码，设备就归到他名下。
use serde_json::{json, Value};
use std::time::Duration;

fn post(body: Value) -> Result<Value, String> {
    post_to("claim-code", body)
}

fn post_to(api: &str, body: Value) -> Result<Value, String> {
    let cfg = crate::config::read();
    if cfg.server.is_empty() || cfg.id.len() != 9 || cfg.secret.is_empty() {
        return Err("还没有配置服务器，或者设备还没连上过服务器".into());
    }
    let url = format!("{}/api/{api}", crate::update::http_base(&cfg.server));
    let mut b = body;
    b["device"] = json!(cfg.id);
    b["secret"] = json!(cfg.secret);
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(15)).build();
    let text = match agent.post(&url).set("Content-Type", "application/json").send_string(&b.to_string()) {
        Ok(r) => r.into_string().map_err(|e| format!("读服务器的应答失败：{e}"))?,
        // 服务器给了原因（设备验证失败、次数太多）就原样给人看
        Err(ureq::Error::Status(code, r)) => {
            let why = r.into_string().ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["error"].as_str().map(String::from));
            return Err(why.unwrap_or_else(|| if code == 404 { "这台服务器的版本太旧，还不支持这个功能".into() } else { format!("服务器返回 {code}") }));
        }
        Err(e) => return Err(format!("连不上服务器：{e}")),
    };
    serde_json::from_str(&text).map_err(|_| "服务器的应答看不懂".to_string())
}

/// 要一个认领码。返回（认领码，现在归属的账号名）
pub fn code() -> Result<(String, Vec<String>), String> {
    let v = post(json!({}))?;
    let code = v["code"].as_str().filter(|c| !c.is_empty()).ok_or("服务器没有给认领码")?;
    // 中间加个横线好念、好抄；控制台那边输不输横线都行
    let shown = if code.len() == 8 { format!("{}-{}", &code[..4], &code[4..]) } else { code.to_string() };
    Ok((shown, v["owners"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()))
}

/// 本机退出所有账号
pub fn release() -> Result<(), String> {
    post(json!({ "release": true })).map(|_| ())
}

/// 会议室模式（会议大屏）：凭设备私钥换一张会议室票据（12 小时），交给会议室页面向 /meet 报到。
/// 页面拿不到设备私钥，票据只能用来报到成这台设备的会议室（协议 10.10）
#[cfg(feature = "ui")]
pub fn room_ticket() -> Result<Value, String> {
    let v = post_to("room-ticket", json!({}))?;
    if v["ticket"].as_str().unwrap_or("").is_empty() {
        return Err("服务器没有给会议室票据".into());
    }
    Ok(json!({ "ticket": v["ticket"], "ttl": v["ttl"], "claimed": v["claimed"] }))
}
