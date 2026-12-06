//! 凭设备码访问：不是同一个账号名下的人要连这台电脑时，得报上验证码或固定密码，由这台电脑自己校验。
//!
//! 方式（配置里的 access_mode）：
//!   temp  临时验证码（默认）：6 位数字，被控端每次启动换一个，也可以在界面上手动换
//!   fixed 固定密码：自己设的密码，适合无人值守的机器
//!   both  两种都认
//!   off   不接受凭设备码访问（只有同账号的设备能连）
//! 连续输错 5 次：10 分钟内谁来都拒绝，并且把验证码换掉。
use crate::config::Config;
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static CODE: Mutex<String> = Mutex::new(String::new());
static FAILS: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
static LOCKED: Mutex<Option<Instant>> = Mutex::new(None);
/// 给状态文件用：当前方式、有没有设固定密码
static MODE: Mutex<(String, bool)> = Mutex::new((String::new(), false));

pub fn mode(cfg: &Config) -> &'static str {
    match cfg.access_mode.as_str() {
        "fixed" => "fixed",
        "both" => "both",
        "off" => "off",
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

/// 校验来访者报上的密码。通过返回 Ok，否则返回给对方看的原因
pub fn check(cfg: &Config, pass: &str) -> Result<(), String> {
    let m = mode(cfg);
    // 首页的三档开关设成了“仅同账号可控”，或者设置里选了不接受：凭设备码来的一律回绝
    if m == "off" || crate::status::control_mode() == "account" {
        return Err("这台设备只允许同账号的设备连接".into());
    }
    if let Some(t) = *LOCKED.lock().unwrap() {
        if t > Instant::now() {
            return Err("密码输错次数太多，这台设备暂时拒绝访问，请 10 分钟后再试".into());
        }
    }
    let pass = pass.trim();
    let temp_ok = matches!(m, "temp" | "both") && !pass.is_empty() && *CODE.lock().unwrap() == pass.replace(' ', "");
    let fixed_ok = matches!(m, "fixed" | "both") && !cfg.access_hash.is_empty() && hash(&cfg.access_salt, pass) == cfg.access_hash;
    if temp_ok || fixed_ok {
        FAILS.lock().unwrap().clear();
        return Ok(());
    }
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
    Err(if m == "fixed" { "访问密码不对" } else { "验证码或访问密码不对" }.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 这些全局状态是进程级的，所以放在一个测试里按顺序走
    #[test]
    fn verify_flow() {
        let mut cfg = Config::default();
        *CODE.lock().unwrap() = "123456".into();
        // 默认是临时验证码
        assert_eq!(mode(&cfg), "temp");
        assert!(check(&cfg, "123456").is_ok());
        assert!(check(&cfg, "123 456").is_ok(), "带空格也认");
        assert!(check(&cfg, "000000").is_err());
        assert!(check(&cfg, "").is_err());
        // 固定密码：不存明文，哈希带盐
        cfg.set_access_pass("my-fixed-pass");
        assert!(!cfg.access_hash.contains("my-fixed-pass") && !cfg.access_salt.is_empty());
        assert!(check(&cfg, "my-fixed-pass").is_err(), "临时验证码方式下不认固定密码");
        cfg.access_mode = "fixed".into();
        assert!(check(&cfg, "my-fixed-pass").is_ok());
        assert!(check(&cfg, "123456").is_err(), "固定密码方式下不认验证码");
        cfg.access_mode = "both".into();
        assert!(check(&cfg, "my-fixed-pass").is_ok() && check(&cfg, "123456").is_ok());
        // 关闭
        cfg.access_mode = "off".into();
        assert!(check(&cfg, "123456").is_err() && check(&cfg, "my-fixed-pass").is_err());
        // 清掉固定密码后，空密码不能蒙混过关
        cfg.access_mode = "fixed".into();
        cfg.set_access_pass("");
        assert!(check(&cfg, "").is_err());
        // 连错 5 次：锁定，验证码更换，之后连正确的也拒绝
        cfg.access_mode = "temp".into();
        FAILS.lock().unwrap().clear();
        *CODE.lock().unwrap() = "654321".into();
        for _ in 0..5 {
            assert!(check(&cfg, "111111").is_err());
        }
        assert_ne!(*CODE.lock().unwrap(), "654321", "锁定时验证码要换掉");
        let now_code = CODE.lock().unwrap().clone();
        assert!(check(&cfg, &now_code).unwrap_err().contains("10 分钟"));
        *LOCKED.lock().unwrap() = None;
        assert!(check(&cfg, &now_code).is_ok());
    }
}
