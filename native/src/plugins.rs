//! 插件：按需安装的附加功能（远程桌面 RDP、以后的数据库管理等）。
//!
//! 一个插件是一个独立的小程序，放在服务器的 releases/ 下，清单是 releases/plugins.json。
//! 清单里每个文件都带 SHA-256 和签名（和升级包同一把密钥），装之前先验签名、下完再验哈希，对不上不装。
//! 装好的插件放在本机用户目录里。用的时候由主程序启动它：它在 127.0.0.1 上起一个小服务，
//! 打印一行 `READY 端口 口令`，主程序开一个窗口显示它的页面；页面关了它自己退出。
use crate::update;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("SuperDesk").join("plugins")
}

fn ok_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 24 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn bin(id: &str) -> PathBuf {
    dir().join(id).join(if cfg!(windows) { "plugin.exe" } else { "plugin" })
}

/// 已安装的版本号；没装返回 None
pub fn installed(id: &str) -> Option<String> {
    if !ok_id(id) || !bin(id).exists() {
        return None;
    }
    std::fs::read_to_string(dir().join(id).join("version")).ok().map(|s| s.trim().to_string())
}

fn base() -> String {
    // 借桥上线的设备经桥去取
    let eff = crate::signaling::effective_server();
    update::http_base(&if eff.is_empty() { crate::config::read().server } else { eff })
}

fn manifest() -> Result<Value> {
    let text = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .get(&format!("{}/releases/plugins.json", base()))
        .call()
        .map_err(|e| anyhow!("取插件清单失败：{e}"))?
        .into_string()?;
    Ok(serde_json::from_str(&text)?)
}

/// 服务器上有哪些插件、本机各装了哪个版本
pub fn list() -> Result<Value> {
    let m = manifest().unwrap_or_else(|_| json!({ "plugins": [] }));
    let mut out = Vec::new();
    for p in m["plugins"].as_array().cloned().unwrap_or_default() {
        let id = p["id"].as_str().unwrap_or_default();
        if !ok_id(id) {
            continue;
        }
        let inst = installed(id);
        let ver = p["version"].as_str().unwrap_or_default();
        out.push(json!({
            "id": id, "name": p["name"], "desc": p["desc"], "version": ver, "apps": p["apps"],
            "available": p["files"][update::PLATFORM].is_object(),
            "size": p["files"][update::PLATFORM]["size"],
            "installed": inst, "outdated": inst.as_deref().is_some_and(|v| update::newer(ver, v)),
        }));
    }
    Ok(json!(out))
}

pub fn install(id: &str) -> Result<()> {
    if !ok_id(id) {
        bail!("插件名不对");
    }
    let m = manifest()?;
    let p = m["plugins"].as_array().and_then(|a| a.iter().find(|p| p["id"] == id)).context("服务器上没有这个插件")?;
    let ver = p["version"].as_str().context("清单缺版本号")?;
    let f = &p["files"][update::PLATFORM];
    let (Some(file), Some(sha), Some(sig)) = (f["file"].as_str(), f["sha256"].as_str(), f["sig"].as_str()) else {
        bail!("这个插件没有适用于本机系统的版本");
    };
    // 先验签名再下载
    update::verify_msg(&format!("superdesk-plugin|{id}|{ver}|{}|{sha}", update::PLATFORM), sig)?;
    let file = file.rsplit('/').next().unwrap_or(file);
    let d = dir().join(id);
    std::fs::create_dir_all(&d)?;
    let tmp = d.join("download.tmp");
    update::download(&format!("{}/releases/{}", base(), file), &tmp, sha)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    let _ = std::fs::remove_file(bin(id));
    std::fs::rename(&tmp, bin(id)).context("替换插件文件失败（它是不是正开着？）")?;
    std::fs::write(d.join("version"), ver)?;
    log::info!("插件 {id} {ver} 已安装");
    Ok(())
}

pub fn remove(id: &str) -> Result<()> {
    if !ok_id(id) {
        bail!("插件名不对");
    }
    std::fs::remove_dir_all(dir().join(id)).context("卸载失败（它是不是正开着？）")
}

/// 启动一个插件去连 target（本机隧道端口）。返回它的页面地址
pub fn launch(id: &str, target: &str, title: &str) -> Result<String> {
    if installed(id).is_none() {
        bail!("插件没有安装");
    }
    let mut cmd = Command::new(bin(id));
    cmd.args(["--target", target, "--title", title]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // 不弹黑框
    }
    let mut child = cmd.spawn().context("插件启动失败")?;
    let out = child.stdout.take().context("读不到插件的输出")?;
    // 等它报到；5 秒没动静就算失败
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(out).read_line(&mut line);
        let _ = tx.send(line);
    });
    let line = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_default();
    let mut it = line.split_whitespace();
    match (it.next(), it.next().and_then(|p| p.parse::<u16>().ok()), it.next()) {
        (Some("READY"), Some(port), Some(token)) if token.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            // 进程不用我们管：页面关了它自己退出，没人来开页面它一分钟后也会退出
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(format!("http://127.0.0.1:{port}/?t={token}"))
        }
        _ => {
            let _ = child.kill();
            bail!("插件没有正常启动")
        }
    }
}
