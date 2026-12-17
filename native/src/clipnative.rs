//! 控制端（SuperDesk 自己的远控窗口）：替网页读写本机剪贴板里的文字、图片、文件。
//!
//! 远控页面是从服务器加载的网页，读不到系统剪贴板，也没有调用本机程序的权限。这里注册一个自定义协议
//! `sdclip://`（Windows 上是 `http://sdclip.localhost/`），网页用 fetch 访问它：
//! - `GET  /seq`    剪贴板变更计数（轮询用，很便宜）
//! - `GET  /read`   现在剪贴板里是什么：`{seq, own, kind: text|image|files|empty, text, img:{w,h,size}, files:[...]}`
//! - `GET  /image`  上次 /read 读到的图片（PNG）
//! - `POST /text`   正文是文字，写进剪贴板
//! - `POST /image`  正文是 PNG，写进剪贴板
//! - `POST /pull`   `{items:[{path,name,dir,size}], sep, stamp}`：用文件传输引擎把远端的这些文件取到本机，再放进本机剪贴板
//! - `POST /push`   `{drop, sep, stamp}`：把本机剪贴板里的文件传到远端 drop 目录下，返回 `{dir, names}`
//! - `GET  /id`、`POST /sign`  控制端身份：公钥、给 answer 签名（和剪贴板无关，借这条只有远控窗口够得着的路）
//! 只认远控窗口（窗口标签 remote-设备码-…）发来的请求，设备码也从窗口标签里取，不听网页的。
use crate::clipboard::{self, Content};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use tauri::http::{Request, Response};

/// 我们自己写剪贴板之后的变更计数（网页据此认出“这是从远端同步过来的”，不再发回去）
static OWN: Mutex<Option<u64>> = Mutex::new(None);
/// 上次 /read 读到的图片：(变更计数, PNG)
static IMAGE: Mutex<Option<(Option<u64>, Vec<u8>)>> = Mutex::new(None);

pub const SCHEME: &str = "sdclip";

/// 网页访问这个协议用的地址前缀
pub fn base() -> &'static str {
    if cfg!(windows) {
        "http://sdclip.localhost"
    } else {
        "sdclip://localhost"
    }
}

fn reply(status: u16, ctype: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header("Content-Type", ctype)
        .header("Access-Control-Allow-Origin", "*")
        .header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        .header("Access-Control-Allow-Headers", "*")
        .header("Access-Control-Allow-Private-Network", "true")
        .header("Cache-Control", "no-store")
        .body(body)
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn json_reply(v: Value) -> Response<Vec<u8>> {
    reply(200, "application/json", v.to_string().into_bytes())
}

fn err_reply(msg: &str) -> Response<Vec<u8>> {
    reply(200, "application/json", json!({ "ok": false, "msg": msg }).to_string().into_bytes())
}

fn mark_own() {
    *OWN.lock().unwrap() = clipboard::change_count();
}

/// 最近在前台的远控窗口（标签）：开着好几个远控窗口时，本机剪贴板变了只由它来提示发给谁
static FRONT: Mutex<String> = Mutex::new(String::new());
/// 最近来轮询过的远控窗口：（标签，时间）
static SEEN: Mutex<Vec<(String, std::time::Instant)>> = Mutex::new(Vec::new());

/// 协议入口（Tauri 在别的线程上调用；慢活放到后台去做，做完再回话）。`wins`：现在开着的远控窗口（标签）
pub fn handle(label: &str, wins: Vec<String>, req: Request<Vec<u8>>, respond: impl FnOnce(Response<Vec<u8>>) + Send + 'static) {
    // 设备码在窗口标签中间：remote-设备码-时间
    // 别家站点上的设备（设备码@站点）：标签里是 设备码_站点（符号都换成了下划线），真正的写法记在 sites::window_key
    let Some(device) = label
        .strip_prefix("remote-")
        .and_then(|s| s.split('-').next())
        .filter(|d| { let n = d.split('_').next().unwrap_or(""); !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) })
        .map(|d| crate::sites::window_key(label).unwrap_or_else(|| d.split('_').next().unwrap_or("").to_string()))
    else {
        return respond(reply(403, "text/plain", b"forbidden".to_vec()));
    };
    if req.method() == "OPTIONS" {
        return respond(reply(204, "text/plain", Vec::new()));
    }
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let req_get = req.method() == "GET";
    let body = req.into_body();
    match path.as_str() {
        // 轮询：顺带报告开着几个远控窗口、自己是不是最近在前台的那个（网页带 ?f=1 表示自己这会儿在前台）
        "/seq" => {
            // 只数最近 3 秒还在轮询的窗口：观看窗口、断开的、对面是老版本的窗口都不轮询，也收不到剪贴板，不算
            let now = std::time::Instant::now();
            let alive: Vec<String> = {
                let mut seen = SEEN.lock().unwrap();
                seen.retain(|(l, t)| l != label && wins.contains(l) && now.duration_since(*t) < Duration::from_secs(3));
                seen.push((label.to_string(), now));
                seen.iter().map(|(l, _)| l.clone()).collect()
            };
            let me = {
                let mut front = FRONT.lock().unwrap();
                // 前台窗口关掉了、不再轮询了：谁先来问就算谁
                if query.split('&').any(|kv| kv == "f=1") || !alive.contains(&*front) {
                    *front = label.to_string();
                }
                *front == label
            };
            respond(json_reply(json!({ "seq": clipboard::change_count(), "wins": alive.len(), "front": me })))
        }
        "/read" => {
            std::thread::spawn(move || respond(json_reply(read())));
        }
        // 控制端身份：远控页面用本程序的钥匙出示身份（和隧道、文件、终端同一把），不再另用网页自己的那把。
        // /id 给公钥；/sign 给 answer 签名——页面只交会话号和证书指纹，私钥不出本进程（identity::sign_answer_for_page）
        "/id" => match crate::identity::public(&crate::config::read().sk) {
            Some(p) => respond(json_reply(json!({ "ok": true, "pub": p }))),
            None => respond(err_reply("本机还没有身份密钥")),
        },
        "/sign" => {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let fps: Vec<String> = v["fps"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            match crate::identity::sign_answer_for_page(v["sid"].as_str().unwrap_or(""), &fps) {
                Some((p, s)) => respond(json_reply(json!({ "ok": true, "pub": p, "sig": s }))),
                None => respond(err_reply("签不了")),
            }
        }
        // 页面核对密码成功后报上来：勾了“记住密码”就记在本机，没勾就忘掉以前记的（这次输的只留在内存里）。设备码取自窗口标签，页面改不了
        "/pass" => {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            crate::tunnel_client::pass_keep(&device, v["pass"].as_str().unwrap_or_default(), v["remember"] == true);
            respond(json_reply(json!({ "ok": true })))
        }
        // 页面收齐了对方在会话里发来的桌面壁纸（已缩成小图）：缓存到本机，“我的设备”里那张大图用它。设备码取自窗口标签
        "/wall" if req_get => {
            let at = crate::wallpaper::cache_file(&device).and_then(|f| std::fs::metadata(f).ok()).and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
            respond(json_reply(json!({ "ok": true, "at": at })))
        }
        "/wall" => {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            match crate::wallpaper::cache_put(&device, v["data"].as_str().unwrap_or_default()) {
                Ok(()) => respond(json_reply(json!({ "ok": true }))),
                Err(e) => respond(err_reply(&e)),
            }
        }
        // GET：上次 /read 读到的图片；POST：正文是 PNG，写进剪贴板
        "/image" if req_get => {
            let png = IMAGE.lock().unwrap().as_ref().map(|(_, p)| p.clone());
            match png {
                Some(p) => respond(reply(200, "image/png", p)),
                None => respond(reply(404, "text/plain", Vec::new())),
            }
        }
        "/image" => {
            std::thread::spawn(move || {
                if body.len() > clipboard::MAX_IMAGE {
                    return respond(err_reply("图片太大"));
                }
                respond(match clipboard::set_png(&body) {
                    Ok(()) => {
                        mark_own();
                        json_reply(json!({ "ok": true }))
                    }
                    Err(e) => err_reply(&e),
                })
            });
        }
        "/text" => {
            std::thread::spawn(move || {
                let s = String::from_utf8_lossy(&body).into_owned();
                respond(match clipboard::set_text(&s) {
                    Ok(()) => {
                        mark_own();
                        json_reply(json!({ "ok": true }))
                    }
                    Err(e) => err_reply(&e),
                })
            });
        }
        "/pull" | "/push" => {
            let Ok(args) = serde_json::from_slice::<Value>(&body) else { return respond(err_reply("参数不对")) };
            let up = path == "/push";
            crate::tunnel_client::runtime().spawn(async move {
                let r = if up { push(device, args).await } else { pull(device, args).await };
                respond(match r {
                    Ok(v) => json_reply(v),
                    Err(e) => err_reply(&e),
                });
            });
        }
        _ => respond(reply(404, "text/plain", Vec::new())),
    }
}

fn read() -> Value {
    let seq = clipboard::change_count();
    let own = seq.is_some() && *OWN.lock().unwrap() == seq;
    match clipboard::read() {
        Content::Empty => {
            // 有图片但太大、读不出来：把原因带回去
            let why = match clipboard::read_image() {
                Some(Err(e)) => e,
                _ => String::new(),
            };
            json!({ "seq": seq, "own": own, "kind": "empty", "msg": why })
        }
        Content::Text(s) => json!({ "seq": seq, "own": own, "kind": "text", "text": s }),
        Content::Files(f) => json!({ "seq": seq, "own": own, "kind": "files", "files": clipboard::manifest(&f) }),
        Content::Image(png, w, h) => {
            let size = png.len();
            *IMAGE.lock().unwrap() = Some((seq, png));
            json!({ "seq": seq, "own": own, "kind": "image", "img": { "w": w, "h": h, "size": size } })
        }
    }
}

/// 文件夹名里的时间戳由网页按本地时间给（只留数字和横线）
fn stamp(args: &Value) -> String {
    let s: String = args["stamp"].as_str().unwrap_or_default().chars().filter(|c| c.is_ascii_digit() || *c == '-').take(20).collect();
    if s.is_empty() {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs().to_string()).unwrap_or_default()
    } else {
        s
    }
}

const FOLDER: &str = "SuperDesk 剪贴板";

/// 借用（或新开）到这台设备的文件传输连接，等它连通
async fn ft_open(device: &str) -> Result<(u32, bool), String> {
    let shared = crate::ft::attached(device);
    let id = crate::ft::open(device.to_string());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    loop {
        let st = crate::ft::state(id)?;
        match st["state"].as_str().unwrap_or_default() {
            "ready" => return Ok((id, shared)),
            "closed" => return Err(st["message"].as_str().unwrap_or("连接已断开").to_string()),
            _ => {}
        }
        if tokio::time::Instant::now() > deadline {
            if !shared {
                crate::ft::detach(id);
            }
            return Err("文件传输连接没有连通".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// 把一批 (所在目录, 条目) 加进传输队列，等到目的地是 `to` 的任务都结束；返回传成功的名字和失败原因
async fn ft_run(id: u32, up: bool, groups: Vec<(String, Vec<Value>)>, to: &str, sep: &str) -> Result<(Vec<String>, Vec<String>), String> {
    for (from, items) in groups {
        crate::ft::enqueue(id, up, from, to.to_string(), items, sep.to_string())?;
    }
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let st = crate::ft::state(id)?;
        let tasks: Vec<Value> = st["tasks"].as_array().cloned().unwrap_or_default().into_iter().filter(|t| t["dst"] == to && t["up"] == up && t["old"] != true).collect();
        if tasks.iter().any(|t| matches!(t["state"].as_str(), Some("waiting" | "running"))) {
            if st["state"] == "closed" {
                return Err(st["message"].as_str().unwrap_or("连接已断开").to_string());
            }
            continue;
        }
        let done = tasks.iter().filter(|t| t["state"] == "done").filter_map(|t| t["name"].as_str().map(str::to_string)).collect();
        let failed = tasks.iter().filter(|t| t["state"] != "done").map(|t| format!("{}：{}", t["name"].as_str().unwrap_or_default(), t["msg"].as_str().unwrap_or("没传成"))).collect();
        return Ok((done, failed));
    }
}

/// 按所在目录分组：同一个目录下的条目一起加进队列
fn group(items: &[(String, String, bool, u64)]) -> Vec<(String, Vec<Value>)> {
    let mut out: Vec<(String, Vec<Value>)> = Vec::new();
    for (parent, name, dir, size) in items {
        let v = json!({ "name": name, "dir": dir, "size": size });
        match out.iter_mut().find(|(p, _)| p == parent) {
            Some((_, l)) => l.push(v),
            None => out.push((parent.clone(), vec![v])),
        }
    }
    out
}

/// 远端 → 本机：取到 下载/SuperDesk 剪贴板/时间 下面，再放进本机剪贴板
async fn pull(device: String, args: Value) -> Result<Value, String> {
    let sep = args["sep"].as_str().filter(|s| *s == "\\" || *s == "/").unwrap_or("/").to_string();
    let mut items = Vec::new();
    for it in args["items"].as_array().cloned().unwrap_or_default().iter().take(500) {
        let (Some(path), Some(name)) = (it["path"].as_str(), it["name"].as_str()) else { continue };
        if name.is_empty() || name.contains(['/', '\\']) || !path.ends_with(name) {
            continue;
        }
        let parent = path[..path.len() - name.len()].trim_end_matches(['/', '\\']).to_string();
        let parent = if parent.is_empty() || parent.ends_with(':') { format!("{parent}{sep}") } else { parent };
        items.push((parent, name.to_string(), it["dir"] == true, it["size"].as_u64().unwrap_or(0)));
    }
    if items.is_empty() {
        return Err("没有要取的文件".into());
    }
    let base = dirs::download_dir().or_else(dirs::home_dir).ok_or("找不到本机的下载目录")?.join(FOLDER);
    let local = crate::files::unique_path(&base, &stamp(&args));
    tokio::fs::create_dir_all(&local).await.map_err(|e| format!("建不了 {}：{e}", local.display()))?;
    let (id, shared) = ft_open(&device).await?;
    let r = ft_run(id, false, group(&items), &local.to_string_lossy(), &sep).await;
    if !shared {
        crate::ft::detach(id);
    }
    let (done, failed) = r?;
    if done.is_empty() {
        let _ = tokio::fs::remove_dir(&local).await;
        return Err(failed.first().cloned().unwrap_or_else(|| "没传成".into()));
    }
    let paths: Vec<PathBuf> = done.iter().map(|n| local.join(n)).collect();
    let p2 = paths.clone();
    tokio::task::spawn_blocking(move || clipboard::set_files(&p2).map(|_| mark_own())).await.map_err(|e| e.to_string())??;
    Ok(json!({ "ok": true, "dir": local.to_string_lossy(), "n": paths.len(), "failed": failed }))
}

/// 本机 → 远端：把本机剪贴板里的文件传到远端 drop/SuperDesk 剪贴板/时间 下面，返回那个目录和文件名（网页再让远端放进剪贴板）
async fn push(device: String, args: Value) -> Result<Value, String> {
    let drop_dir = args["drop"].as_str().filter(|s| !s.is_empty()).ok_or("不知道远端把文件放在哪")?.to_string();
    let files = match tokio::task::spawn_blocking(clipboard::read).await.map_err(|e| e.to_string())? {
        Content::Files(f) => f,
        _ => return Err("本机剪贴板里没有文件".into()),
    };
    let mut items = Vec::new();
    for p in files.iter().take(500) {
        let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else { continue };
        let md = tokio::fs::metadata(p).await.map_err(|e| format!("读不了 {}：{e}", p.display()))?;
        if md.is_dir() {
            let _ = tokio::fs::read_dir(p).await.map_err(|e| format!("打不开 {}：{e}", p.display()))?;
        } else {
            let _ = tokio::fs::File::open(p).await.map_err(|e| format!("打不开 {}：{e}", p.display()))?;
        }
        items.push((parent.to_string_lossy().to_string(), name.to_string_lossy().to_string(), md.is_dir(), if md.is_dir() { 0 } else { md.len() }));
    }
    if items.is_empty() {
        return Err("本机剪贴板里没有文件".into());
    }
    let local_sep = std::path::MAIN_SEPARATOR.to_string();
    let (id, shared) = ft_open(&device).await?;
    let r = async {
        let folder = crate::ft::mkdir(id, true, drop_dir.clone(), FOLDER.into()).await?;
        let dir = crate::ft::mkdir(id, true, folder, stamp(&args)).await?;
        let (done, failed) = ft_run(id, true, group(&items), &dir, &local_sep).await?;
        Ok::<_, String>((dir, done, failed))
    }
    .await;
    if !shared {
        crate::ft::detach(id);
    }
    let (dir, done, failed) = r?;
    if done.is_empty() {
        return Err(failed.first().cloned().unwrap_or_else(|| "没传成".into()));
    }
    Ok(json!({ "ok": true, "dir": dir, "names": done, "failed": failed }))
}
