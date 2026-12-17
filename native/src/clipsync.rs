//! 被控端：剪贴板同步（数据通道 `clip`，控制端在连接参数里带 `clip2: true` 才会开这条通道）。
//!
//! 消息（两个方向基本对称，JSON 文本；图片数据用二进制帧 = 4 字节编号（大端）+ 数据）：
//! - 被控端 → 控制端
//!   - `{t:"hello", drop, sep}`：打招呼；drop 是这边放“粘贴过来的文件”的目录
//!   - `{t:"text", s, auto}` / `{t:"img", id, size, w, h, auto}` + 二进制 / `{t:"files", list:[{path,name,dir,size}], sep, auto}`
//!   - `{t:"empty"}`：控制端来取，但剪贴板里什么都没有；`{t:"ack", id, ok, msg}`：对 setfiles 的回话
//!   - `{t:"err", msg}`
//! - 控制端 → 被控端
//!   - `{t:"cfg", auto}`：这边剪贴板一变就自动发过去（文字、图片、文件清单）
//!   - `{t:"get"}`：把这边剪贴板现在的内容发过来（手动取）
//!   - `{t:"text", s}` / `{t:"img", id, size, w, h}` + 二进制：放进这边的剪贴板
//!   - `{t:"setfiles", id, dir, names}`：控制端已经把文件传到了 dir 下面，把这些文件放进这边的剪贴板
use crate::clipboard::{self, Content};
use bytes::BytesMut;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use webrtc::data_channel::{DataChannel, DataChannelEvent};

const CHUNK: usize = 64 * 1024 - 4;

#[derive(Default)]
struct State {
    /// 最近一次同步过（发出或收到）的内容指纹
    last: u64,
    /// 我们自己写剪贴板之后的变更计数：看到它就知道是自己写的，不再发回去
    own: Option<u64>,
}

async fn say(dc: &Arc<dyn DataChannel>, v: Value) {
    let _ = dc.send_text(&v.to_string()).await;
}

fn frame(id: u32, data: &[u8]) -> BytesMut {
    let mut b = BytesMut::with_capacity(4 + data.len());
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(data);
    b
}

fn sep() -> &'static str {
    if cfg!(windows) {
        "\\"
    } else {
        "/"
    }
}

/// 把一份剪贴板内容发给对端。图片分块发，发送缓冲满了就等
pub async fn send_content(dc: &Arc<dyn DataChannel>, c: &Content, auto: bool, id: u32) -> Result<(), String> {
    match c {
        Content::Empty => say(dc, json!({ "t": "empty", "auto": auto })).await,
        Content::Text(s) => say(dc, json!({ "t": "text", "s": s, "auto": auto })).await,
        Content::Files(f) => say(dc, json!({ "t": "files", "list": clipboard::manifest(f), "sep": sep(), "auto": auto })).await,
        Content::Image(png, w, h) => {
            say(dc, json!({ "t": "img", "id": id, "size": png.len(), "w": w, "h": h, "auto": auto })).await;
            for part in png.chunks(CHUNK) {
                dc.writable().await.map_err(|_| "连接已断开".to_string())?;
                dc.send(frame(id, part)).await.map_err(|_| "连接已断开".to_string())?;
            }
        }
    }
    Ok(())
}

/// 读剪贴板（阻塞操作，放到别的线程上做）
async fn read_now() -> Content {
    tokio::task::spawn_blocking(clipboard::read).await.unwrap_or(Content::Empty)
}

pub async fn serve(dc: Arc<dyn DataChannel>) {
    let st: Arc<Mutex<State>> = Arc::default();
    let auto = Arc::new(AtomicBool::new(false));
    // 同一时间只发一份（图片要分好多块，不能和别的内容交错）
    let sending = Arc::new(tokio::sync::Mutex::new(0u32));
    let stop = Arc::new(AtomicBool::new(false));

    // 盯着剪贴板：变更计数一变（不是自己写的），就把新内容发过去
    let watcher = {
        let (dc, st, auto, sending, stop) = (dc.clone(), st.clone(), auto.clone(), sending.clone(), stop.clone());
        tokio::spawn(async move {
            let mut seen = tokio::task::spawn_blocking(clipboard::change_count).await.ok().flatten();
            loop {
                tokio::time::sleep(Duration::from_millis(700)).await;
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let now = tokio::task::spawn_blocking(clipboard::change_count).await.ok().flatten();
                // 不支持变更计数的系统：只比较文字
                let changed = match now {
                    Some(n) => seen != Some(n),
                    None => true,
                };
                if !changed {
                    continue;
                }
                seen = now;
                if !auto.load(Ordering::Relaxed) || (now.is_some() && st.lock().unwrap().own == now) {
                    continue;
                }
                let c = if now.is_some() {
                    read_now().await
                } else {
                    tokio::task::spawn_blocking(|| arboard::Clipboard::new().and_then(|mut c| c.get_text()).map(Content::Text).unwrap_or(Content::Empty)).await.unwrap_or(Content::Empty)
                };
                if matches!(c, Content::Empty) {
                    continue;
                }
                let h = c.hash();
                {
                    let mut g = st.lock().unwrap();
                    if g.last == h {
                        continue;
                    }
                    g.last = h;
                }
                let mut id = sending.lock().await;
                *id += 1;
                if send_content(&dc, &c, true, *id).await.is_err() {
                    break;
                }
            }
        })
    };

    // 正在收的图片：编号、总大小、已收到的数据
    let mut incoming: Option<(u32, usize, Vec<u8>)> = None;
    while let Some(ev) = dc.poll().await {
        let msg = match ev {
            DataChannelEvent::OnOpen => {
                let drop_dir = crate::files::default_upload_dir();
                say(&dc, json!({ "t": "hello", "drop": drop_dir.to_string_lossy(), "sep": sep() })).await;
                continue;
            }
            DataChannelEvent::OnMessage(m) => m,
            DataChannelEvent::OnClose => break,
            _ => continue,
        };
        if !msg.is_string {
            if msg.data.len() < 4 {
                continue;
            }
            let id = u32::from_be_bytes([msg.data[0], msg.data[1], msg.data[2], msg.data[3]]);
            let done = match incoming.as_mut() {
                Some((cur, size, buf)) if *cur == id => {
                    buf.extend_from_slice(&msg.data[4..]);
                    buf.len() >= *size
                }
                _ => false,
            };
            if done {
                let (_, _, png) = incoming.take().unwrap();
                let h = Content::Image(png.clone(), 0, 0).hash();
                let r = tokio::task::spawn_blocking(move || clipboard::set_png(&png).map(|_| clipboard::change_count())).await.unwrap_or_else(|e| Err(e.to_string()));
                match r {
                    Ok(seq) => {
                        let mut g = st.lock().unwrap();
                        g.last = h;
                        g.own = seq;
                    }
                    Err(e) => {
                        log::warn!("把图片放进剪贴板失败：{e}");
                        say(&dc, json!({ "t": "err", "msg": format!("远端没能把图片放进剪贴板：{e}") })).await;
                    }
                }
            }
            continue;
        }
        let Ok(m) = serde_json::from_slice::<Value>(&msg.data) else { continue };
        match m["t"].as_str().unwrap_or_default() {
            "cfg" => {
                let on = m["auto"] == true;
                if on && !auto.load(Ordering::Relaxed) {
                    // 刚打开自动同步：现在剪贴板里的内容算“已经同步过”，不主动推一份过去
                    let c = read_now().await;
                    st.lock().unwrap().last = c.hash();
                }
                auto.store(on, Ordering::Relaxed);
            }
            "get" => {
                let c = read_now().await;
                if let Content::Empty = c {
                    // 有图片但没读出来（太大），告诉对方原因
                    if let Some(Err(e)) = tokio::task::spawn_blocking(clipboard::read_image).await.ok().flatten() {
                        say(&dc, json!({ "t": "err", "msg": e })).await;
                        continue;
                    }
                }
                st.lock().unwrap().last = c.hash();
                let mut id = sending.lock().await;
                *id += 1;
                let _ = send_content(&dc, &c, false, *id).await;
            }
            "text" => {
                let Some(s) = m["s"].as_str().filter(|s| s.len() <= clipboard::MAX_TEXT).map(str::to_string) else { continue };
                let h = clipboard::text_hash(&s);
                let r = tokio::task::spawn_blocking(move || clipboard::set_text(&s).map(|_| clipboard::change_count())).await.unwrap_or_else(|e| Err(e.to_string()));
                match r {
                    Ok(seq) => {
                        let mut g = st.lock().unwrap();
                        g.last = h;
                        g.own = seq;
                    }
                    Err(e) => log::warn!("{e}"),
                }
            }
            "img" => {
                let size = m["size"].as_u64().unwrap_or(0) as usize;
                if size == 0 || size > clipboard::MAX_IMAGE {
                    incoming = None;
                    continue;
                }
                incoming = Some((m["id"].as_u64().unwrap_or(0) as u32, size, Vec::with_capacity(size)));
            }
            "setfiles" => {
                let dir = PathBuf::from(m["dir"].as_str().unwrap_or_default());
                let paths: Vec<PathBuf> = m["names"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|n| n.as_str()).filter(|n| !n.is_empty() && !n.contains(['/', '\\'])).map(|n| dir.join(n)).collect())
                    .unwrap_or_default();
                let ok_paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.exists()).collect();
                let r = if ok_paths.is_empty() {
                    Err("对方那边没找到传过去的文件".to_string())
                } else {
                    let h = Content::Files(ok_paths.clone()).hash();
                    let r = tokio::task::spawn_blocking(move || clipboard::set_files(&ok_paths).map(|_| clipboard::change_count())).await.unwrap_or_else(|e| Err(e.to_string()));
                    r.map(|seq| {
                        let mut g = st.lock().unwrap();
                        g.last = h;
                        g.own = seq;
                    })
                };
                if let Err(e) = &r {
                    log::warn!("写入远端剪贴板文件失败：{e}");
                }
                say(&dc, json!({ "t": "ack", "id": m["id"], "ok": r.is_ok(), "msg": r.err() })).await;
            }
            _ => {}
        }
    }
    stop.store(true, Ordering::Relaxed);
    watcher.abort();
}
