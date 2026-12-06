//! 文件传输：协议与网页端 / Electron 被控端一致
//! 控制消息为 JSON 文本；二进制帧 = 4 字节传输编号（大端）+ 数据
use bytes::BytesMut;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use webrtc::data_channel::{DataChannel, DataChannelEvent};

const CHUNK: usize = 64 * 1024 - 4; // 数据通道单条消息别太大，64KB 最稳

struct Put {
    file: tokio::fs::File,
    path: PathBuf,
}

fn frame(id: u32, data: &[u8]) -> BytesMut {
    let mut b = BytesMut::with_capacity(4 + data.len());
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(data);
    b
}

/// 没指定目录时上传文件放哪：平时是用户的“下载”；以服务身份运行时放公用下载目录
pub fn default_upload_dir() -> PathBuf {
    #[cfg(windows)]
    if crate::winutil::is_system() {
        let p = PathBuf::from(std::env::var("PUBLIC").unwrap_or_else(|_| "C:\\Users\\Public".into())).join("Downloads");
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    dirs::download_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."))
}

async fn send_json(dc: &Arc<dyn DataChannel>, v: Value) {
    let _ = dc.send_text(&v.to_string()).await;
}

fn err_msg(e: &std::io::Error, p: &Path) -> String {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => {
            if cfg!(target_os = "macos") {
                format!("没有权限访问 {}。请在被控端 Mac 的“系统设置 → 隐私与安全性 → 完全磁盘访问权限”里勾选 SuperDesk", p.display())
            } else {
                format!("没有权限访问 {}", p.display())
            }
        }
        std::io::ErrorKind::NotFound => format!("不存在：{}", p.display()),
        _ => format!("{}：{e}", p.display()),
    }
}

/// 同名文件自动改成 “名字 (1).扩展名”
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let base: String = Path::new(name)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) || (c as u32) < 0x20 { '_' } else { c })
        .take(200)
        .collect();
    let base = if base.is_empty() { "file".to_string() } else { base };
    let p = Path::new(&base);
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = p.extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
    let mut out = dir.join(&base);
    let mut i = 1;
    while out.exists() {
        out = dir.join(format!("{stem} ({i}){ext}"));
        i += 1;
    }
    out
}

/// 常用位置：文件传输窗口地址栏的下拉列表用。每项是 { name, path, kind }，
/// kind 取 computer / drive / home / desktop / docs / downloads / pictures / videos / music，界面据此配图标
pub fn places() -> Value {
    let mut out: Vec<Value> = Vec::new();
    let mut add = |name: &str, path: PathBuf, kind: &str| {
        if path.as_os_str().is_empty() || path.exists() {
            out.push(json!({ "name": name, "path": path.to_string_lossy(), "kind": kind }));
        }
    };
    #[cfg(windows)]
    {
        add("此电脑", PathBuf::new(), "computer");
        for c in b'A'..=b'Z' {
            let root = format!("{}:\\", c as char);
            if Path::new(&root).exists() {
                let label = volume_label(&root);
                let name = if label.is_empty() { format!("本地磁盘 ({}:)", c as char) } else { format!("{label} ({}:)", c as char) };
                add(&name, PathBuf::from(&root), "drive");
            }
        }
    }
    // 被控端在 Windows 上是以系统服务的身份运行的，它自己的“文档”“桌面”是系统账户的，没有意义：
    // 找出当前登录的那个用户的个人目录
    let home = user_home();
    if let Some(h) = &home {
        #[cfg(not(windows))]
        add("个人目录", h.clone(), "home");
        for (name, sub, kind) in [
            ("桌面", "Desktop", "desktop"),
            (if cfg!(windows) { "文档" } else { "文稿" }, "Documents", "docs"),
            ("下载", "Downloads", "downloads"),
            ("图片", "Pictures", "pictures"),
            (if cfg!(windows) { "视频" } else { "影片" }, if cfg!(windows) { "Videos" } else { "Movies" }, "videos"),
            ("音乐", "Music", "music"),
        ] {
            add(name, h.join(sub), kind);
        }
    }
    #[cfg(not(windows))]
    {
        add("根目录", PathBuf::from("/"), "computer");
        // 外接的盘、网络盘
        if let Ok(rd) = std::fs::read_dir("/Volumes") {
            for e in rd.flatten().take(20) {
                let p = e.path();
                // 指向系统盘自己的那个入口不用列
                if std::fs::read_link(&p).is_ok_and(|t| t == Path::new("/")) {
                    continue;
                }
                // 系统自己用的卷（恢复分区、时间机器的挂载点等）不列
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with('.') || matches!(name.as_str(), "Recovery" | "Preboot" | "Update" | "VM") {
                    continue;
                }
                add(&name, p, "drive");
            }
        }
    }
    json!(out)
}

#[cfg(windows)]
fn volume_label(root: &str) -> String {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
    let mut name = [0u16; 128];
    // 没放盘的光驱、读卡器会失败，当作没有卷标
    if unsafe { GetVolumeInformationW(&HSTRING::from(root), Some(&mut name), None, None, None, None) }.is_err() {
        return String::new();
    }
    let n = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..n])
}

/// 当前登录用户的个人目录
fn user_home() -> Option<PathBuf> {
    #[cfg(windows)]
    if crate::winutil::is_system() {
        use windows::core::PWSTR;
        use windows::Win32::System::RemoteDesktop::{WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName, WTS_CURRENT_SESSION};
        let mut buf = PWSTR::null();
        let mut len = 0u32;
        let user = unsafe {
            if WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSUserName, &mut buf, &mut len).is_ok() && !buf.is_null() {
                let s = buf.to_string().unwrap_or_default();
                WTSFreeMemory(buf.0 as *mut _);
                s
            } else {
                String::new()
            }
        };
        if user.is_empty() {
            return None; // 停在登录界面，还没人登录
        }
        let users = PathBuf::from(std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()) + "\\Users");
        return Some(users.join(user)).filter(|p| p.exists());
    }
    dirs::home_dir()
}

pub async fn list(path: Option<&str>) -> Result<Value, String> {
    // 以服务身份运行时“主目录”是系统账户的目录，没意义，默认从盘符列表开始
    #[cfg(windows)]
    let path = if path.is_none_or(str::is_empty) && crate::winutil::is_system() { Some("") } else { path };
    #[cfg(windows)]
    if path == Some("") {
        let drives: Vec<Value> = (b'A'..=b'Z')
            .map(|c| format!("{}:\\", c as char))
            .filter(|d| Path::new(d).exists())
            .map(|d| json!({ "name": d, "dir": true }))
            .collect();
        return Ok(json!({ "op": "ls", "path": "", "parent": null, "sep": "\\", "entries": drives }));
    }
    let dir = match path {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")),
    };
    let mut rd = tokio::fs::read_dir(&dir).await.map_err(|e| err_msg(&e, &dir))?;
    let mut entries = Vec::new();
    while let Ok(Some(e)) = rd.next_entry().await {
        if entries.len() >= 5000 {
            break;
        }
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(md) = tokio::fs::metadata(e.path()).await else { continue };
        let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64);
        entries.push(json!({ "name": name, "dir": md.is_dir(), "size": md.len(), "mtime": mtime, "hidden": name.starts_with('.') }));
    }
    entries.sort_by(|a, b| {
        let key = |v: &Value| (!v["dir"].as_bool().unwrap_or(false), v["hidden"].as_bool().unwrap_or(false), v["name"].as_str().unwrap_or("").to_lowercase());
        key(a).cmp(&key(b))
    });
    let parent = match dir.parent() {
        Some(p) => json!(p.to_string_lossy()),
        None if cfg!(windows) => json!(""),
        None => Value::Null,
    };
    Ok(json!({ "op": "ls", "path": dir.to_string_lossy(), "parent": parent, "sep": std::path::MAIN_SEPARATOR.to_string(), "entries": entries }))
}

async fn send_file(dc: Arc<dyn DataChannel>, id: u32, path: PathBuf, cancelled: Arc<Mutex<HashSet<u32>>>) {
    let mut f = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(e) => return send_json(&dc, json!({ "op": "err", "id": id, "message": err_msg(&e, &path) })).await,
    };
    let size = f.metadata().await.map(|m| m.len()).unwrap_or(0);
    if f.metadata().await.map(|m| m.is_dir()).unwrap_or(false) {
        return send_json(&dc, json!({ "op": "err", "id": id, "message": "只能下载文件，不能下载文件夹" })).await;
    }
    let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    send_json(&dc, json!({ "op": "getStart", "id": id, "name": name, "size": size })).await;
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancelled.lock().unwrap().remove(&id) {
            return;
        }
        let n = match f.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return send_json(&dc, json!({ "op": "err", "id": id, "message": err_msg(&e, &path) })).await,
        };
        // 发送缓冲满了就等，避免把整个文件塞进内存
        if dc.writable().await.is_err() || dc.send(frame(id, &buf[..n])).await.is_err() {
            return;
        }
    }
    send_json(&dc, json!({ "op": "getEnd", "id": id })).await;
}

pub async fn serve(dc: Arc<dyn DataChannel>) {
    let mut puts: HashMap<u32, Put> = HashMap::new();
    let cancelled: Arc<Mutex<HashSet<u32>>> = Arc::default();

    while let Some(ev) = dc.poll().await {
        let msg = match ev {
            DataChannelEvent::OnMessage(m) => m,
            DataChannelEvent::OnClose => break,
            _ => continue,
        };
        if !msg.is_string {
            if msg.data.len() < 4 {
                continue;
            }
            let id = u32::from_be_bytes([msg.data[0], msg.data[1], msg.data[2], msg.data[3]]);
            let mut failed = None;
            if let Some(p) = puts.get_mut(&id) {
                if let Err(e) = p.file.write_all(&msg.data[4..]).await {
                    failed = Some(err_msg(&e, &p.path));
                }
            }
            if let Some(message) = failed {
                if let Some(p) = puts.remove(&id) {
                    let _ = tokio::fs::remove_file(&p.path).await;
                }
                send_json(&dc, json!({ "op": "err", "id": id, "message": message })).await;
            }
            continue;
        }
        let Ok(m) = serde_json::from_slice::<Value>(&msg.data) else { continue };
        let id = m["id"].as_u64().unwrap_or(0) as u32;
        match m["op"].as_str().unwrap_or_default() {
            "ls" => match list(m["path"].as_str()).await {
                Ok(mut v) => {
                    // 请求里带了编号就原样带回去，对端好对号（老的控制端不带，不受影响）
                    if !m["rid"].is_null() {
                        v["rid"] = m["rid"].clone();
                    }
                    send_json(&dc, v).await
                }
                Err(message) => send_json(&dc, json!({ "op": "err", "id": null, "rid": m["rid"], "message": message })).await,
            },
            "put" => {
                let dir = match m["dir"].as_str() {
                    Some(d) if !d.is_empty() => PathBuf::from(d),
                    _ => default_upload_dir(),
                };
                let path = unique_path(&dir, m["name"].as_str().unwrap_or("file"));
                match tokio::fs::OpenOptions::new().write(true).create_new(true).open(&path).await {
                    Ok(file) => {
                        puts.insert(id, Put { file, path });
                    }
                    Err(e) => send_json(&dc, json!({ "op": "err", "id": id, "message": err_msg(&e, &path) })).await,
                }
            }
            "putEnd" => {
                if let Some(mut p) = puts.remove(&id) {
                    match p.file.flush().await {
                        Ok(()) => send_json(&dc, json!({ "op": "putDone", "id": id, "path": p.path.to_string_lossy() })).await,
                        Err(e) => send_json(&dc, json!({ "op": "err", "id": id, "message": err_msg(&e, &p.path) })).await,
                    }
                }
            }
            // 新建文件夹（独立的文件传输窗口用；传整个文件夹时也靠它在这边先把目录建出来）。
            // 已经存在不算错；`unique` 为真时遇到同名就改成 “名字 (1)”
            "mkdir" => {
                let parent = PathBuf::from(m["dir"].as_str().unwrap_or_default());
                let name = m["name"].as_str().unwrap_or_default();
                let path = if m["unique"] == true { unique_path(&parent, name) } else { parent.join(Path::new(name).file_name().unwrap_or_default()) };
                if name.is_empty() || m["dir"].as_str().is_none_or(str::is_empty) {
                    send_json(&dc, json!({ "op": "err", "id": id, "message": "文件夹名不能为空" })).await;
                } else {
                    match tokio::fs::create_dir_all(&path).await {
                        Ok(()) => send_json(&dc, json!({ "op": "mkdirDone", "id": id, "path": path.to_string_lossy() })).await,
                        Err(e) => send_json(&dc, json!({ "op": "err", "id": id, "message": err_msg(&e, &path) })).await,
                    }
                }
            }
            // 常用位置（此电脑、各个盘、文档、桌面……）：文件传输窗口地址栏的下拉列表
            "places" => send_json(&dc, json!({ "op": "places", "rid": m["rid"], "list": places() })).await,
            "putAbort" => {
                if let Some(p) = puts.remove(&id) {
                    drop(p.file);
                    let _ = tokio::fs::remove_file(&p.path).await;
                }
            }
            "get" => {
                let path = PathBuf::from(m["path"].as_str().unwrap_or_default());
                tokio::spawn(send_file(dc.clone(), id, path, cancelled.clone()));
            }
            "getCancel" => {
                cancelled.lock().unwrap().insert(id);
            }
            _ => {}
        }
    }
    // 连接断了：删掉没传完的文件
    for (_, p) in puts.drain() {
        drop(p.file);
        let _ = tokio::fs::remove_file(&p.path).await;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn 常用位置列得出来() {
        let v = super::places();
        let list = v.as_array().unwrap();
        println!("{}", serde_json::to_string(&v).unwrap());
        assert!(list.len() >= 3, "至少应有个人目录、桌面、根目录或盘符");
        assert!(list.iter().all(|p| p["name"].as_str().is_some_and(|n| !n.is_empty()) && p["kind"].is_string() && p["path"].is_string()));
    }
}
