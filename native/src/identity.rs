//! 设备身份：一对 Ed25519 密钥。公钥就是这台设备在开放协议里的身份（见 docs/protocol.md），
//! 设备码只是服务器给的别名。私钥只留在本机配置里，从不上传。
//!
//! 用它签两样东西：
//! 1. 注册（`sd1-register`）：向服务器证明“我持有这把公钥”，服务器只负责登记和转告。
//! 2. 握手（`sd1-handshake`）：给本机 SDP 里的 DTLS 证书指纹签名。控制端钉住公钥后校验这个签名，
//!    服务器（或任何转交握手消息的一方）就没法偷换证书做中间人。
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// 生成一把新私钥（32 字节种子的 base64url）
pub fn new_key() -> String {
    let seed: [u8; 32] = rand::random();
    B64.encode(seed)
}

pub fn valid_key(sk: &str) -> bool {
    B64.decode(sk).map(|b| b.len() == 32).unwrap_or(false)
}

fn key(sk: &str) -> Option<SigningKey> {
    let b: [u8; 32] = B64.decode(sk).ok()?.try_into().ok()?;
    Some(SigningKey::from_bytes(&b))
}

/// 公钥（base64url，43 个字符）
pub fn public(sk: &str) -> Option<String> {
    Some(B64.encode(key(sk)?.verifying_key().as_bytes()))
}

/// 给人看的指纹：公钥 SHA-256 的前 10 字节，十六进制，4 个一组
pub fn fingerprint(sk: &str) -> Option<String> {
    let k = key(sk)?;
    let hex: String = Sha256::digest(k.verifying_key().as_bytes()).iter().take(10).map(|b| format!("{b:02x}")).collect();
    Some(hex.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap_or("")).collect::<Vec<_>>().join("-"))
}

fn sign(sk: &str, msg: &str) -> Option<String> {
    Some(B64.encode(key(sk)?.sign(msg.as_bytes()).to_bytes()))
}

/// 注册时带上的身份证明：{v, pub, ts, sig}，签的是 "sd1-register\n<设备码>\n<ts>"
pub fn register_proof(sk: &str, id: &str) -> Value {
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    match (public(sk), sign(sk, &format!("sd1-register\n{id}\n{ts}"))) {
        (Some(p), Some(s)) => json!({ "v": 1, "pub": p, "ts": ts, "sig": s }),
        _ => Value::Null,
    }
}

/// SDP 里所有 DTLS 证书指纹，统一成小写、去重、排好序（签名和验签两边必须得到同一串）
pub fn dtls_fingerprints(sdp: &str) -> Vec<String> {
    let mut v: Vec<String> = sdp
        .lines()
        .filter_map(|l| l.trim().strip_prefix("a=fingerprint:"))
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase())
        .collect();
    v.sort();
    v.dedup();
    v
}

/// 握手签名：{v, pub, sig}，签的是 "sd1-handshake\n<会话号>\n<指纹1>\n<指纹2>…"。
/// SDP 里没有指纹就不签（返回 Null），对端会当成没有身份证明处理
pub fn handshake_proof(sk: &str, sid: &str, sdp: &str) -> Value {
    let fps = dtls_fingerprints(sdp);
    if fps.is_empty() {
        return Value::Null;
    }
    let msg = format!("sd1-handshake\n{sid}\n{}", fps.join("\n"));
    match (public(sk), sign(sk, &msg)) {
        (Some(p), Some(s)) => json!({ "v": 1, "pub": p, "sig": s }),
        _ => Value::Null,
    }
}

// ---------- 本机作控制端：钉住对方设备的公钥，校验它的握手签名 ----------
// 规则和网页控制端 web/identity.js 一样（docs/protocol.md 2.3），只是没有弹窗：公钥变了 / 签名没了直接拒绝，
// 用户在设备详情里点“重新信任”（ident_forget）清掉钉住的公钥后再连。

fn pins_path() -> std::path::PathBuf {
    crate::config::path().with_file_name("pins.json")
}
fn pins() -> serde_json::Map<String, Value> {
    std::fs::read(pins_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}
fn pins_save(p: &serde_json::Map<String, Value>) {
    let _ = std::fs::write(pins_path(), serde_json::to_vec_pretty(p).unwrap_or_default());
}
/// 忘掉钉住的公钥（下次连接重新钉）
pub fn forget(device: &str) {
    let mut p = pins();
    if p.remove(device).is_some() {
        pins_save(&p);
    }
}
pub fn fp_of(pubkey: &str) -> String {
    let hex: String = Sha256::digest(B64.decode(pubkey).unwrap_or_default()).iter().take(10).map(|b| format!("{b:02x}")).collect();
    hex.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap_or("")).collect::<Vec<_>>().join("-")
}
fn verify(pubkey: &str, sig: &str, msg: &str) -> bool {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let (Ok(p), Ok(s)) = (B64.decode(pubkey), B64.decode(sig)) else { return false };
    let (Ok(p), Ok(s)): (Result<[u8; 32], _>, Result<[u8; 64], _>) = (p.try_into(), s.try_into()) else { return false };
    VerifyingKey::from_bytes(&p).map(|k| k.verify(msg.as_bytes(), &Signature::from_bytes(&s)).is_ok()).unwrap_or(false)
}
/// 收到对方的信令数据时调：是 offer 就校验身份。不放行时返回给用户看的原因
pub fn check_offer(device: &str, sid: &str, d: &Value) -> Result<(), String> {
    if d["sdp"]["type"] != "offer" {
        return Ok(());
    }
    let mut p = pins();
    let pinned = p.get(device).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let (pk, sig) = (d["auth"]["pub"].as_str().unwrap_or(""), d["auth"]["sig"].as_str().unwrap_or(""));
    if pk.is_empty() || sig.is_empty() {
        if pinned.is_empty() {
            return Ok(()); // 老版本设备，没钉过：放行，算未验证
        }
        log::warn!("设备 {device} 以前带身份签名，这次没有，已拒绝");
        return Err("这台设备以前连接时带有身份签名，这次没有，已取消连接。确认是对方降级了客户端的话，在设备详情里点“重新信任”后再试".into());
    }
    let fps = dtls_fingerprints(d["sdp"]["sdp"].as_str().unwrap_or(""));
    if fps.is_empty() || !verify(pk, sig, &format!("sd1-handshake\n{sid}\n{}", fps.join("\n"))) {
        log::warn!("设备 {device} 的身份签名校验失败（{}）", fp_of(pk));
        return Err("设备身份签名校验失败，已取消连接".into());
    }
    if pinned.is_empty() {
        log::info!("设备 {device} 的身份已钉住：{}", fp_of(pk));
        p.insert(device.to_string(), json!(pk));
        pins_save(&p);
        return Ok(());
    }
    if pinned == pk {
        return Ok(());
    }
    log::warn!("设备 {device} 的身份密钥变了：{} → {}，已拒绝", fp_of(&pinned), fp_of(pk));
    Err(format!("这台设备的身份密钥和上次不一样（上次 {}，这次 {}），已取消连接。对方重装或重置过客户端会这样；核对指纹无误后，在设备详情里点“重新信任”再试", fp_of(&pinned), fp_of(pk)))
}

/// 只验签：一份信令数据（{sdp, auth}）里的身份签名对不对。offer 和 answer 的前缀不同
pub fn verify_data(sid: &str, d: &Value) -> bool {
    let prefix = if d["sdp"]["type"] == "answer" { "sd1-handshake-answer" } else { "sd1-handshake" };
    let fps = dtls_fingerprints(d["sdp"]["sdp"].as_str().unwrap_or(""));
    !fps.is_empty() && verify(d["auth"]["pub"].as_str().unwrap_or(""), d["auth"]["sig"].as_str().unwrap_or(""), &format!("{prefix}\n{sid}\n{}", fps.join("\n")))
}

/// 本机作控制端发 answer 用的信令数据：{sdp, auth}。用本机的设备密钥当控制端身份，
/// 签的是 "sd1-handshake-answer\n<会话号>\n<指纹…>"。对方（被控端）拿它查自己的授权名单
pub fn answer_data<T: serde::Serialize>(sid: &str, local: &T) -> Value {
    let sdp = serde_json::to_value(local).unwrap_or(Value::Null);
    let sk = crate::config::read().sk;
    let fps = dtls_fingerprints(sdp["sdp"].as_str().unwrap_or(""));
    match (fps.is_empty(), public(&sk), sign(&sk, &format!("sd1-handshake-answer\n{sid}\n{}", fps.join("\n")))) {
        (false, Some(p), Some(s)) => json!({ "sdp": sdp, "auth": { "v": 1, "pub": p, "sig": s } }),
        _ => json!({ "sdp": sdp }),
    }
}

/// 本机作被控端：收到控制端的 answer 时调。验它的身份签名，再凭这把公钥兑掉密码核对时拿到的通行票
/// （access::pake）：所有连接——同账号、管理员也一样——都要先核对过验证码 / 固定密码，没有票的一律拒绝。
/// need：这次会话至少要的权限（看画面、终端……），现在谁核对过密码都是全部权限，留着这个参数给以后
pub fn check_answer(sid: &str, d: &Value, who: &str, need: u8) -> Result<crate::authz::Scope, String> {
    let _ = need;
    if d["sdp"]["type"] != "answer" {
        return Err("连接描述不是应答，已拒绝".into());
    }
    let (pk, sig) = (d["auth"]["pub"].as_str().unwrap_or(""), d["auth"]["sig"].as_str().unwrap_or(""));
    if pk.is_empty() || sig.is_empty() {
        return Err("这台设备要求控制端出示身份，而本控制端出示不了。请升级后再试".into());
    }
    let fps = dtls_fingerprints(d["sdp"]["sdp"].as_str().unwrap_or(""));
    if fps.is_empty() || !verify(pk, sig, &format!("sd1-handshake-answer\n{sid}\n{}", fps.join("\n"))) {
        log::warn!("控制端（{who}）的身份签名校验失败");
        return Err("控制端身份签名校验失败，已拒绝连接".into());
    }
    if !crate::access::take_ticket(sid, pk) {
        log::warn!("来访（{who}，指纹 {}）没有有效的通行票", fp_of(pk));
        return Err("验证码 / 固定密码的核对已经过期，请重新连接".into());
    }
    Ok(crate::authz::Scope::ALL)
}

/// 本机作控制端、替自己的远控页面签 answer（clipnative.rs 的 /sign）：页面只给会话号和证书指纹，私钥不出本进程。
/// 只签这一种固定格式的话；会话号、指纹里有换行之类的怪东西一律不签。返回（公钥，签名）
pub fn sign_answer_for_page(sid: &str, fps: &[String]) -> Option<(String, String)> {
    let ok_sid = !sid.is_empty() && sid.len() <= 64 && sid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let ok_fp = |f: &String| f.len() <= 200 && f.split(' ').count() == 2 && f.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b':' | b' '));
    if !ok_sid || fps.is_empty() || fps.len() > 4 || !fps.iter().all(ok_fp) {
        return None;
    }
    let sk = crate::config::read().sk;
    Some((public(&sk)?, sign(&sk, &format!("sd1-handshake-answer\n{sid}\n{}", fps.join("\n")))?))
}

/// 发 offer 用的信令数据：{sdp, auth}。auth 是本机身份对这份 SDP 的握手签名；老控制端不认识会直接忽略
pub fn offer_data<T: serde::Serialize>(sid: &str, local: &T) -> Value {
    let sdp = serde_json::to_value(local).unwrap_or(Value::Null);
    let auth = handshake_proof(&crate::config::read().sk, sid, sdp["sdp"].as_str().unwrap_or(""));
    if auth.is_null() { json!({ "sdp": sdp }) } else { json!({ "sdp": sdp, "auth": auth }) }
}

// ---------- 组网（mesh.rs，协议第 9 节）：对端是一台设备，握手签名用组网自己的前缀 ----------

/// 组网握手的信令数据 {sdp, auth}。签的是 "sd1-net-offer\n<sid>\n<指纹…>"（answer 是 sd1-net-answer），
/// sid 里带着双方的设备码，所以这份签名搬不到别的链路上，也当不了远控会话的握手签名
pub fn net_data<T: serde::Serialize>(sk: &str, sid: &str, local: &T) -> Value {
    let sdp = serde_json::to_value(local).unwrap_or(Value::Null);
    let kind = if sdp["type"] == "answer" { "answer" } else { "offer" };
    let fps = dtls_fingerprints(sdp["sdp"].as_str().unwrap_or(""));
    match (fps.is_empty(), public(sk), sign(sk, &format!("sd1-net-{kind}\n{sid}\n{}", fps.join("\n")))) {
        (false, Some(p), Some(s)) => json!({ "sdp": sdp, "auth": { "v": 1, "pub": p, "sig": s } }),
        _ => json!({ "sdp": sdp }),
    }
}

/// 验对方的组网握手（kind：offer / answer）。对了返回它的公钥
pub fn net_verify(sid: &str, d: &Value, kind: &str) -> Result<String, String> {
    if d["sdp"]["type"] != kind {
        return Err("连接描述的类型不对".into());
    }
    let (pk, sig) = (d["auth"]["pub"].as_str().unwrap_or(""), d["auth"]["sig"].as_str().unwrap_or(""));
    let fps = dtls_fingerprints(d["sdp"]["sdp"].as_str().unwrap_or(""));
    if pk.is_empty() || fps.is_empty() || !verify(pk, sig, &format!("sd1-net-{kind}\n{sid}\n{}", fps.join("\n"))) {
        return Err("设备身份签名校验失败".into());
    }
    Ok(pk.to_string())
}

/// 组网开放网段的声明（协议 9.6），放在 offer / answer 的信令数据里：{list, sig}，签的是
/// "sd1-net-subnets\n<sid>\n<网段，逗号分隔>"。和握手签名用同一把设备密钥，sid 把它钉在这条链路上
pub fn net_subnets(sk: &str, sid: &str, list: &[String]) -> Value {
    match sign(sk, &format!("sd1-net-subnets\n{sid}\n{}", list.join(","))) {
        Some(s) => json!({ "list": list, "sig": s }),
        None => json!({ "list": [], "sig": "" }),
    }
}

/// 核对对方的开放网段声明（`pk`：已经验过握手签名、钉住的公钥）。没带或者签名不对返回空表
pub fn net_subnets_verify(pk: &str, sid: &str, v: &Value) -> Vec<String> {
    let list: Vec<String> = v["list"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).take(16).collect();
    if verify(pk, v["sig"].as_str().unwrap_or(""), &format!("sd1-net-subnets\n{sid}\n{}", list.join(","))) {
        list
    } else {
        Vec::new()
    }
}

/// 钉住 / 核对一台设备的公钥（和本机当控制端时钉的是同一份 pins.json）：第一次见就钉住，以后必须一致
pub fn pin_device(device: &str, pk: &str) -> Result<(), String> {
    let mut p = pins();
    match p.get(device).and_then(|v| v.as_str()) {
        Some(old) if old == pk => Ok(()),
        Some(old) if !old.is_empty() => {
            log::warn!("设备 {device} 的身份密钥变了：{} → {}，已拒绝", fp_of(old), fp_of(pk));
            Err(format!("设备 {device} 的身份密钥和上次不一样（上次 {}，这次 {}）。对方重装或重置过客户端会这样；核对无误后，在设备详情里点“重新信任”再试", fp_of(old), fp_of(pk)))
        }
        _ => {
            log::info!("设备 {device} 的身份已钉住：{}", fp_of(pk));
            p.insert(device.to_string(), json!(pk));
            pins_save(&p);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    #[test]
    fn handshake_proof_verifies() {
        let sk = new_key();
        assert!(valid_key(&sk));
        let sdp = "v=0\r\na=fingerprint:sha-256 AB:CD:EF\r\nm=video 9\r\na=fingerprint:SHA-256  ab:cd:ef\r\n";
        assert_eq!(dtls_fingerprints(sdp), vec!["sha-256 ab:cd:ef".to_string()]);
        let p = handshake_proof(&sk, "sid-1", sdp);
        let pk: [u8; 32] = B64.decode(p["pub"].as_str().unwrap()).unwrap().try_into().unwrap();
        let sig: [u8; 64] = B64.decode(p["sig"].as_str().unwrap()).unwrap().try_into().unwrap();
        let vk = VerifyingKey::from_bytes(&pk).unwrap();
        assert!(vk.verify(b"sd1-handshake\nsid-1\nsha-256 ab:cd:ef", &Signature::from_bytes(&sig)).is_ok());
        assert!(vk.verify(b"sd1-handshake\nsid-2\nsha-256 ab:cd:ef", &Signature::from_bytes(&sig)).is_err());
        assert_eq!(fingerprint(&sk).unwrap().len(), 24);
        assert!(verify(p["pub"].as_str().unwrap(), p["sig"].as_str().unwrap(), "sd1-handshake\nsid-1\nsha-256 ab:cd:ef"));
        assert_eq!(fp_of(p["pub"].as_str().unwrap()), fingerprint(&sk).unwrap());
    }

    #[test]
    fn page_sign_rejects_odd_input() {
        let fp = vec!["sha-256 ab:cd:ef".to_string()];
        // 没有配置（测试环境里私钥是空的）时签不了，但格式检查在前：怪输入一定是 None
        assert!(sign_answer_for_page("sid\nx", &fp).is_none());
        assert!(sign_answer_for_page("", &fp).is_none());
        assert!(sign_answer_for_page("abc-123", &[]).is_none());
        assert!(sign_answer_for_page("abc-123", &["sha-256 ab\nsd1-register".to_string()]).is_none());
        assert!(sign_answer_for_page("abc-123", &["SHA-256 AB".to_string()]).is_none());
    }
}
