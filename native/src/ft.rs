//! 文件传输（控制端一侧）：独立的文件传输窗口背后的引擎。
//!
//! 和被控端之间走一条只有数据通道、没有画面的连接，协议就是被控端 files.rs 那一套
//! （JSON 文本做控制，二进制帧 = 4 字节编号 + 数据）。
//! 文件内容不经过界面：读写磁盘、排队、限流都在这里做，界面只管显示列表和下指令。
use bytes::BytesMut;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, Notify};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::peer_connection::RTCPeerConnectionState;

const CHUNK: usize = 64 * 1024 - 4;

#[derive(Clone)]
struct Task {
    id: u32,
    up: bool,
    dir: bool,
    name: String,
    /// 源的完整路径、目的地所在的目录
    src: String,
    dst: String,
    size: u64,
    done: Arc<AtomicU64>,
    /// waiting / running / done / failed / cancelled
    state: &'static str,
    msg: String,
    /// 结束的时刻（秒）；`old` 表示是以前留下的记录，不是这次连接里做的
    at: u64,
    old: bool,
}

struct Inner {
    /// connecting / ready / closed
    state: &'static str,
    message: String,
    dc: Option<Arc<dyn DataChannel>>,
    tasks: Vec<Task>,
    cancelled: HashSet<u32>,
    paused: bool,
    /// 等对端回话的请求（列目录、建目录、上传收尾、下载结束），按编号对号
    waiters: HashMap<u32, oneshot::Sender<Result<Value, String>>>,
    /// 对端报了错、但当时没人在等的编号（上传途中对端写盘失败）
    failed: HashMap<u32, String>,
    /// 正在接收的下载：编号 → (文件, 这次任务的进度计数)
    gets: HashMap<u32, (Arc<tokio::sync::Mutex<tokio::fs::File>>, Arc<AtomicU64>)>,
}

pub struct Session {
    device: String,
    inner: Mutex<Inner>,
    seq: AtomicU32,
    wake: Notify,
    sid: Mutex<String>,
    /// 窗口已经关了：手上的任务传完就自己收摊
    detached: AtomicBool,
}

// ---------------- 传输记录（存盘，重开窗口、重启程序后还在） ----------------

const HISTORY_MAX: usize = 200;
static HISTORY_IO: Mutex<()> = Mutex::new(());
static HISTORY_AT: Mutex<Option<PathBuf>> = Mutex::new(None);

/// 自测用：这次运行把传输记录放到别处，不碰真正的那份
pub fn history_at(p: PathBuf) {
    *HISTORY_AT.lock().unwrap() = Some(p);
}

fn history_path() -> PathBuf {
    HISTORY_AT.lock().unwrap().clone().unwrap_or_else(|| crate::config::path().with_file_name("ft-history.json"))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn history_read() -> serde_json::Map<String, Value> {
    std::fs::read(history_path()).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn history_load(device: &str, seq: &AtomicU32) -> Vec<Task> {
    let _io = HISTORY_IO.lock().unwrap();
    let all = history_read();
    let Some(list) = all.get(device).and_then(|v| v.as_array()) else { return Vec::new() };
    list.iter()
        .filter_map(|v| {
            let state = match v["state"].as_str()? {
                "done" => "done",
                "cancelled" => "cancelled",
                _ => "failed",
            };
            let size = v["size"].as_u64().unwrap_or(0);
            Some(Task {
                id: seq.fetch_add(1, Ordering::Relaxed),
                up: v["up"] == true,
                dir: v["dir"] == true,
                name: v["name"].as_str()?.to_string(),
                src: v["src"].as_str().unwrap_or("").to_string(),
                dst: v["dst"].as_str().unwrap_or("").to_string(),
                size,
                done: Arc::new(AtomicU64::new(v["done"].as_u64().unwrap_or(0))),
                state,
                msg: v["msg"].as_str().unwrap_or("").to_string(),
                at: v["at"].as_u64().unwrap_or(0),
                old: true,
            })
        })
        .collect()
}

/// 把这台设备已经结束的任务整份写回记录文件
fn history_save(device: &str, tasks: &[Task]) {
    let fin: Vec<&Task> = tasks.iter().filter(|t| !matches!(t.state, "waiting" | "running")).collect();
    let skip = fin.len().saturating_sub(HISTORY_MAX);
    let list: Vec<Value> = fin[skip..]
        .iter()
        .map(|t| {
            json!({ "up": t.up, "dir": t.dir, "name": t.name, "src": t.src, "dst": t.dst, "size": t.size,
                    "done": t.done.load(Ordering::Relaxed), "state": t.state, "msg": t.msg, "at": t.at })
        })
        .collect();
    let _io = HISTORY_IO.lock().unwrap();
    let mut all = history_read();
    if list.is_empty() {
        all.remove(device);
    } else {
        all.insert(device.to_string(), Value::Array(list));
    }
    let p = history_path();
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, Value::Object(all).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

static SESSIONS: Mutex<Option<HashMap<u32, Arc<Session>>>> = Mutex::new(None);
static NEXT: AtomicU32 = AtomicU32::new(1);

fn get(id: u32) -> Result<Arc<Session>, String> {
    SESSIONS.lock().unwrap().as_ref().and_then(|m| m.get(&id).cloned()).ok_or_else(|| "这个文件传输窗口的连接已经关闭".to_string())
}

fn frame(id: u32, data: &[u8]) -> BytesMut {
    let mut b = BytesMut::with_capacity(4 + data.len());
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(data);
    b
}

/// 开一个到 `device` 的文件传输连接，立刻返回编号；连接在后台建立，进度看 `state`。
/// 这台设备已经有一条还活着的连接（窗口关了、任务还在后台传）就直接接回去
pub fn open(device: String) -> u32 {
    {
        let g = SESSIONS.lock().unwrap();
        if let Some((id, s)) = g.as_ref().and_then(|m| m.iter().find(|(_, s)| s.device == device && s.inner.lock().unwrap().state != "closed")) {
            s.detached.store(false, Ordering::Relaxed);
            return *id;
        }
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let seq = AtomicU32::new(1);
    let old = history_load(&device, &seq);
    let s = Arc::new(Session {
        device,
        inner: Mutex::new(Inner {
            state: "connecting",
            message: String::new(),
            dc: None,
            tasks: old,
            cancelled: HashSet::new(),
            paused: false,
            waiters: HashMap::new(),
            failed: HashMap::new(),
            gets: HashMap::new(),
        }),
        seq,
        wake: Notify::new(),
        sid: Mutex::new(String::new()),
        detached: AtomicBool::new(false),
    });
    SESSIONS.lock().unwrap().get_or_insert_with(HashMap::new).insert(id, s.clone());
    let rt = crate::tunnel_client::runtime();
    let s2 = s.clone();
    rt.spawn(async move {
        let why = match connect(&s2).await {
            Ok(()) => "连接已断开".to_string(),
            Err(e) => e,
        };
        s2.shut(&why);
    });
    rt.spawn(worker(id, s));
    id
}

/// 这台设备有没有一条正被文件传输窗口用着的连接（剪贴板粘贴文件时借用连接，用完要不要收掉看它）
pub fn attached(device: &str) -> bool {
    let g = SESSIONS.lock().unwrap();
    g.as_ref().is_some_and(|m| m.values().any(|s| s.device == device && !s.detached.load(Ordering::Relaxed) && s.inner.lock().unwrap().state != "closed"))
}

/// 窗口关了：手上还有任务就留在后台接着传（传完自己断开），没有就立刻断开
pub fn detach(id: u32) {
    let Ok(s) = get(id) else { return };
    s.detached.store(true, Ordering::Relaxed);
    let busy = {
        let mut g = s.inner.lock().unwrap();
        // 暂停着关窗口的话没人能再点“继续”，放开接着传
        g.paused = false;
        g.state != "closed" && g.tasks.iter().any(|t| matches!(t.state, "waiting" | "running"))
    };
    if busy {
        s.wake.notify_waiters();
    } else {
        close(id);
    }
}

pub fn close(id: u32) {
    let s = SESSIONS.lock().unwrap().as_mut().and_then(|m| m.remove(&id));
    if let Some(s) = s {
        s.shut("窗口已关闭");
    }
}

/// 有没有还在传的任务（有的话先别自动更新，免得传到一半被重启打断）
pub fn busy() -> bool {
    let g = SESSIONS.lock().unwrap();
    g.as_ref().is_some_and(|m| m.values().any(|s| s.inner.lock().unwrap().tasks.iter().any(|t| matches!(t.state, "waiting" | "running"))))
}

impl Session {
    fn shut(&self, why: &str) {
        let sid = std::mem::take(&mut *self.sid.lock().unwrap());
        if !sid.is_empty() {
            crate::tunnel_client::close_session(&sid);
        }
        let mut g = self.inner.lock().unwrap();
        if g.state != "closed" {
            g.state = "closed";
            g.message = why.to_string();
        }
        g.dc = None;
        for (_, w) in g.waiters.drain() {
            let _ = w.send(Err(why.to_string()));
        }
        g.gets.clear();
        let mut hit = false;
        for t in g.tasks.iter_mut().filter(|t| matches!(t.state, "waiting" | "running")) {
            t.state = "failed";
            t.msg = why.to_string();
            t.at = now_secs();
            hit = true;
        }
        if hit {
            history_save(&self.device, &g.tasks);
        }
        drop(g);
        self.wake.notify_waiters();
    }

    fn dc(&self) -> Result<Arc<dyn DataChannel>, String> {
        let g = self.inner.lock().unwrap();
        g.dc.clone().ok_or_else(|| if g.state == "closed" { g.message.clone() } else { "还在连接，稍等".to_string() })
    }

    fn next_id(&self) -> u32 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    async fn say(&self, v: Value) -> Result<(), String> {
        self.dc()?.send_text(&v.to_string()).await.map_err(|e| format!("发送失败：{e}"))
    }

    /// 发一个要等回话的请求
    async fn ask(&self, id: u32, v: Value, wait: Duration) -> Result<Value, String> {
        let (tx, rx) = oneshot::channel();
        self.inner.lock().unwrap().waiters.insert(id, tx);
        if let Err(e) = self.say(v).await {
            self.inner.lock().unwrap().waiters.remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err("连接已断开".into()),
            Err(_) => {
                self.inner.lock().unwrap().waiters.remove(&id);
                Err("对方没有回应".into())
            }
        }
    }

    fn is_cancelled(&self, task: u32) -> bool {
        let g = self.inner.lock().unwrap();
        g.cancelled.contains(&task) || g.state == "closed"
    }
}

// ---------------- 建立连接 ----------------

async fn connect(s: &Arc<Session>) -> Result<(), String> {
    use crate::tunnel::{apply_signal, new_pc_keep_turn, Handler, Hold};
    let (sid, out, ice, mut sig_rx) = crate::tunnel_client::open_session(&s.device, json!({ "noVideo": true, "files": true })).await?;
    *s.sid.lock().unwrap() = sid.clone();
    let (state_tx, mut state_rx) = mpsc::unbounded_channel();
    let (dc_tx, mut dc_rx) = mpsc::unbounded_channel();
    let pc = new_pc_keep_turn(ice, Handler { sid: sid.clone(), out: out.clone(), state: state_tx, dc: Some(dc_tx) }).await.map_err(|e| e.to_string())?;
    let mut hold = Hold::default();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    let mut ready = false;
    let r = loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline), if !ready => break Err("40 秒内没有连通。对方可能不在线，或者两边的网络打不通".to_string()),
            d = sig_rx.recv() => {
                let Some(d) = d else { break Err("对方结束了连接".to_string()) };
                if let Some(why) = d["denied"].as_str() {
                    break Err(why.to_string());
                }
                if let Err(e) = crate::identity::check_offer(&s.device, &sid, &d) {
                    break Err(e);
                }
                match apply_signal(&pc, &d, &mut hold).await {
                    Ok(true) => {
                        let answer = match pc.create_answer(None).await {
                            Ok(a) => a,
                            Err(e) => break Err(format!("对方的版本可能太旧，不支持独立的文件传输（{e}）")),
                        };
                        if let Err(e) = pc.set_local_description(answer).await {
                            break Err(e.to_string());
                        }
                        if let Some(local) = pc.local_description().await {
                            let _ = out.send(json!({ "type": "signal", "sid": sid, "data": crate::identity::answer_data(&sid, &local) }).to_string());
                        }
                    }
                    Ok(false) => {}
                    Err(e) => break Err(format!("对方的版本可能太旧，不支持独立的文件传输（{e}）")),
                }
            }
            Some(dc) = dc_rx.recv() => {
                // 被控端会开两条数据通道（键鼠、文件），只要文件那条
                if dc.label().await.map(|l| l == "file").unwrap_or(false) {
                    tokio::spawn(reader(s.clone(), dc));
                }
            }
            st = state_rx.recv() => match st {
                Some(RTCPeerConnectionState::Connecting) => hold.release(&pc),
                Some(RTCPeerConnectionState::Connected) => ready = true,
                Some(RTCPeerConnectionState::Failed) => break Err(if ready { "连接已断开".to_string() } else { "两边的网络打不通".to_string() }),
                Some(RTCPeerConnectionState::Closed) | None => break Ok(()),
                _ => {}
            },
            // 这一头已经被关掉了（窗口关闭）
            _ = s.wake.notified() => {
                if s.inner.lock().unwrap().state == "closed" {
                    break Ok(());
                }
            }
        }
    };
    let _ = pc.close().await;
    r
}

/// 收对端发来的东西：文本是控制消息，二进制是下载的文件内容
async fn reader(s: Arc<Session>, dc: Arc<dyn DataChannel>) {
    while let Some(ev) = dc.poll().await {
        let msg = match ev {
            DataChannelEvent::OnOpen => {
                let mut g = s.inner.lock().unwrap();
                if g.state == "connecting" {
                    g.state = "ready";
                    g.dc = Some(dc.clone());
                }
                drop(g);
                s.wake.notify_waiters();
                continue;
            }
            DataChannelEvent::OnMessage(m) => m,
            DataChannelEvent::OnClose => break,
            _ => continue,
        };
        // 有的实现不单独报“已打开”，第一条消息到了也算
        if s.inner.lock().unwrap().dc.is_none() {
            let mut g = s.inner.lock().unwrap();
            if g.state == "connecting" {
                g.state = "ready";
                g.dc = Some(dc.clone());
            }
        }
        if !msg.is_string {
            if msg.data.len() < 4 {
                continue;
            }
            let id = u32::from_be_bytes([msg.data[0], msg.data[1], msg.data[2], msg.data[3]]);
            let target = s.inner.lock().unwrap().gets.get(&id).cloned();
            if let Some((file, done)) = target {
                let body = &msg.data[4..];
                if let Err(e) = file.lock().await.write_all(body).await {
                    // 本机写盘失败：这次下载作废
                    let mut g = s.inner.lock().unwrap();
                    g.gets.remove(&id);
                    if let Some(w) = g.waiters.remove(&id) {
                        let _ = w.send(Err(format!("写入本机磁盘失败：{e}")));
                    }
                } else {
                    done.fetch_add(body.len() as u64, Ordering::Relaxed);
                }
            }
            continue;
        }
        let Ok(m) = serde_json::from_slice::<Value>(&msg.data) else { continue };
        let op = m["op"].as_str().unwrap_or_default().to_string();
        let key = |v: &Value| v.as_u64().map(|x| x as u32);
        let mut g = s.inner.lock().unwrap();
        match op.as_str() {
            "ls" | "places" => {
                if let Some(w) = key(&m["rid"]).and_then(|k| g.waiters.remove(&k)) {
                    let _ = w.send(Ok(m));
                }
            }
            "mkdirDone" | "putDone" | "getEnd" => {
                if let Some(w) = key(&m["id"]).and_then(|k| g.waiters.remove(&k)) {
                    let _ = w.send(Ok(m));
                }
            }
            "err" => {
                let text = m["message"].as_str().unwrap_or("对方报告了错误").to_string();
                match key(&m["id"]).or_else(|| key(&m["rid"])) {
                    Some(k) => match g.waiters.remove(&k) {
                        Some(w) => {
                            let _ = w.send(Err(text));
                        }
                        None => {
                            g.failed.insert(k, text);
                        }
                    },
                    None => {}
                }
            }
            _ => {}
        }
    }
    s.shut("连接已断开");
}

// ---------------- 列目录、建目录 ----------------

pub async fn ls(id: u32, remote: bool, path: Option<String>) -> Result<Value, String> {
    if !remote {
        return crate::files::list(path.as_deref()).await;
    }
    let s = get(id)?;
    let rid = s.next_id();
    s.ask(rid, json!({ "op": "ls", "path": path, "rid": rid }), Duration::from_secs(20)).await
}

/// 常用位置（地址栏下拉列表用）
pub async fn places(id: u32, remote: bool) -> Result<Value, String> {
    if !remote {
        return Ok(crate::files::places());
    }
    let s = get(id)?;
    let rid = s.next_id();
    if let Ok(r) = s.ask(rid, json!({ "op": "places", "rid": rid }), Duration::from_secs(4)).await {
        return Ok(r["list"].clone());
    }
    // 对方的版本还不认这个请求：自己拼一个简化版（个人目录；Windows 再加“此电脑”和各个盘符，没有卷标）
    let mut out = Vec::new();
    let home = ls(id, true, None).await?;
    if home["sep"] == "\\" {
        out.push(json!({ "name": "此电脑", "path": "", "kind": "computer" }));
        if let Ok(root) = ls(id, true, Some(String::new())).await {
            for e in root["entries"].as_array().cloned().unwrap_or_default() {
                if let Some(d) = e["name"].as_str() {
                    out.push(json!({ "name": format!("本地磁盘 ({})", d.trim_end_matches('\\')), "path": d, "kind": "drive" }));
                }
            }
        }
    }
    if let Some(p) = home["path"].as_str().filter(|p| !p.is_empty()) {
        out.push(json!({ "name": "个人目录", "path": p, "kind": "home" }));
    }
    Ok(json!(out))
}

pub async fn mkdir(id: u32, remote: bool, dir: String, name: String) -> Result<String, String> {
    let name = name.trim().to_string();
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err("文件夹名不能为空，也不能带斜杠".into());
    }
    if !remote {
        let p = Path::new(&dir).join(&name);
        if p.exists() {
            return Err("已经有同名的文件或文件夹了".into());
        }
        tokio::fs::create_dir(&p).await.map_err(|e| format!("新建失败：{e}"))?;
        return Ok(p.to_string_lossy().to_string());
    }
    let s = get(id)?;
    let rid = s.next_id();
    let r = s.ask(rid, json!({ "op": "mkdir", "id": rid, "dir": dir, "name": name }), Duration::from_secs(20)).await?;
    Ok(r["path"].as_str().unwrap_or_default().to_string())
}

// ---------------- 任务队列 ----------------

/// 把一批文件 / 文件夹加入传输队列。`up` 为真是 本机 → 远端。`from` 是它们所在的目录，`to` 是目的地目录
pub fn enqueue(id: u32, up: bool, from: String, to: String, items: Vec<Value>, sep: String) -> Result<usize, String> {
    let s = get(id)?;
    let mut g = s.inner.lock().unwrap();
    if g.state == "closed" {
        return Err(g.message.clone());
    }
    let mut n = 0;
    for it in items {
        let Some(name) = it["name"].as_str().filter(|n| !n.is_empty()) else { continue };
        let src = if from.is_empty() || from.ends_with(&sep) { format!("{from}{name}") } else { format!("{from}{sep}{name}") };
        g.tasks.push(Task {
            id: s.next_id(),
            up,
            dir: it["dir"] == true,
            name: name.to_string(),
            src,
            dst: to.clone(),
            size: it["size"].as_u64().unwrap_or(0),
            done: Arc::default(),
            state: "waiting",
            msg: String::new(),
            at: 0,
            old: false,
        });
        n += 1;
    }
    drop(g);
    s.wake.notify_waiters();
    Ok(n)
}

/// `task` 为 0 表示全部取消
pub fn cancel(id: u32, task: u32) -> Result<(), String> {
    let s = get(id)?;
    let mut g = s.inner.lock().unwrap();
    let ids: Vec<u32> = g.tasks.iter().filter(|t| (task == 0 || t.id == task) && matches!(t.state, "waiting" | "running")).map(|t| t.id).collect();
    let mut hit = false;
    for t in g.tasks.iter_mut().filter(|t| ids.contains(&t.id) && t.state == "waiting") {
        t.state = "cancelled";
        t.at = now_secs();
        hit = true;
    }
    if hit {
        history_save(&s.device, &g.tasks);
    }
    g.cancelled.extend(ids);
    drop(g);
    s.wake.notify_waiters();
    Ok(())
}

pub fn pause(id: u32, paused: bool) -> Result<(), String> {
    let s = get(id)?;
    s.inner.lock().unwrap().paused = paused;
    s.wake.notify_waiters();
    Ok(())
}

/// 把已经结束的任务（完成、失败、取消）从列表里清掉
pub fn clear(id: u32) -> Result<(), String> {
    let s = get(id)?;
    let mut g = s.inner.lock().unwrap();
    g.tasks.retain(|t| matches!(t.state, "waiting" | "running"));
    history_save(&s.device, &g.tasks);
    Ok(())
}

pub fn state(id: u32) -> Result<Value, String> {
    let s = get(id)?;
    let g = s.inner.lock().unwrap();
    let tasks: Vec<Value> = g
        .tasks
        .iter()
        .map(|t| {
            json!({ "id": t.id, "up": t.up, "dir": t.dir, "name": t.name, "src": t.src, "dst": t.dst, "size": t.size,
                    "done": t.done.load(Ordering::Relaxed), "state": t.state, "msg": t.msg, "at": t.at, "old": t.old })
        })
        .collect();
    Ok(json!({ "state": g.state, "message": g.message, "paused": g.paused, "tasks": tasks }))
}

/// 一个连接上的任务一个一个地做
async fn worker(id: u32, s: Arc<Session>) {
    loop {
        let next = {
            let g = s.inner.lock().unwrap();
            let gone = s.detached.load(Ordering::Relaxed);
            // 窗口已经关了：连接断了、或者活都干完了，就把这条连接收掉
            if gone && (g.state == "closed" || !g.tasks.iter().any(|t| matches!(t.state, "waiting" | "running"))) {
                drop(g);
                // 收之前再确认一次没被重新接回去
                if s.detached.load(Ordering::Relaxed) {
                    close(id);
                    return;
                }
                continue;
            }
            if g.state == "closed" {
                return;
            }
            if g.state == "ready" && !g.paused { g.tasks.iter().find(|t| t.state == "waiting").cloned() } else { None }
        };
        let Some(t) = next else {
            // 没活干：等有人加任务、连接就绪或状态变化（最长 1 秒醒一次，免得漏掉通知）
            let _ = tokio::time::timeout(Duration::from_secs(1), s.wake.notified()).await;
            continue;
        };
        s.set(t.id, "running", "", None);
        let r = if t.up { upload(&s, &t).await } else { download(&s, &t).await };
        let cancelled = s.inner.lock().unwrap().cancelled.remove(&t.id);
        match r {
            _ if cancelled => s.set(t.id, "cancelled", "", None),
            Ok(()) => s.set(t.id, "done", "", None),
            Err(e) => s.set(t.id, "failed", &e, None),
        }
    }
}

impl Session {
    fn set(&self, task: u32, state: &'static str, msg: &str, size: Option<u64>) {
        let mut g = self.inner.lock().unwrap();
        if let Some(t) = g.tasks.iter_mut().find(|t| t.id == task) {
            t.state = state;
            t.msg = msg.to_string();
            if let Some(sz) = size {
                t.size = sz;
            }
            if state == "done" {
                t.done.store(t.size, Ordering::Relaxed);
            }
            if state != "running" {
                t.at = now_secs();
                history_save(&self.device, &g.tasks);
            }
        }
    }
}

// ---------------- 上传：本机 → 远端 ----------------

fn local_tree_size(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => local_tree_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

async fn upload(s: &Arc<Session>, t: &Task) -> Result<(), String> {
    let src = PathBuf::from(&t.src);
    if !t.dir {
        return upload_file(s, t, &src, &t.dst, &t.name).await;
    }
    // 文件夹：先算总大小（进度条用），再在对面建出同名目录，逐层往里传
    let src2 = src.clone();
    let total = tokio::task::spawn_blocking(move || local_tree_size(&src2)).await.unwrap_or(0);
    s.set(t.id, "running", "", Some(total));
    let rid = s.next_id();
    let r = s.ask(rid, json!({ "op": "mkdir", "id": rid, "dir": t.dst, "name": t.name, "unique": true }), Duration::from_secs(20)).await?;
    let root = r["path"].as_str().ok_or("对方的版本太旧，不支持传文件夹")?.to_string();
    let mut stack = vec![(src, root)];
    while let Some((local, remote)) = stack.pop() {
        let mut rd = tokio::fs::read_dir(&local).await.map_err(|e| format!("读不了 {}：{e}", local.display()))?;
        while let Ok(Some(e)) = rd.next_entry().await {
            if s.is_cancelled(t.id) {
                return Err("已取消".into());
            }
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(md) = tokio::fs::metadata(e.path()).await else { continue };
            if md.is_dir() {
                let rid = s.next_id();
                let r = s.ask(rid, json!({ "op": "mkdir", "id": rid, "dir": remote, "name": name }), Duration::from_secs(20)).await?;
                stack.push((e.path(), r["path"].as_str().unwrap_or_default().to_string()));
            } else {
                upload_file(s, t, &e.path(), &remote, &name).await?;
            }
        }
    }
    Ok(())
}

async fn upload_file(s: &Arc<Session>, t: &Task, src: &Path, remote_dir: &str, name: &str) -> Result<(), String> {
    let mut f = tokio::fs::File::open(src).await.map_err(|e| format!("打不开 {}：{e}", src.display()))?;
    let dc = s.dc()?;
    let id = s.next_id();
    s.say(json!({ "op": "put", "id": id, "dir": remote_dir, "name": name })).await?;
    let mut buf = vec![0u8; CHUNK];
    let r: Result<(), String> = async {
        loop {
            if s.is_cancelled(t.id) {
                return Err("已取消".into());
            }
            // 对面中途报错了（磁盘满、没权限等）：别再白传
            if let Some(e) = s.inner.lock().unwrap().failed.remove(&id) {
                return Err(e);
            }
            let n = f.read(&mut buf).await.map_err(|e| format!("读取 {} 失败：{e}", src.display()))?;
            if n == 0 {
                return Ok(());
            }
            // 发送缓冲满了就等，背压一路传回到读文件这里，不会把整个文件塞进内存
            dc.writable().await.map_err(|_| "连接已断开".to_string())?;
            dc.send(frame(id, &buf[..n])).await.map_err(|_| "连接已断开".to_string())?;
            t.done.fetch_add(n as u64, Ordering::Relaxed);
        }
    }
    .await;
    if let Err(e) = r {
        let _ = s.say(json!({ "op": "putAbort", "id": id })).await;
        return Err(e);
    }
    // 大文件收尾时对面可能还在落盘，多等一会儿
    s.ask(id, json!({ "op": "putEnd", "id": id }), Duration::from_secs(120)).await.map(|_| ())
}

// ---------------- 下载：远端 → 本机 ----------------

async fn download(s: &Arc<Session>, t: &Task) -> Result<(), String> {
    let dst = PathBuf::from(&t.dst);
    if !t.dir {
        return download_file(s, t, &t.src, &dst, &t.name).await;
    }
    // 文件夹：先把对面整棵目录树列一遍（知道总大小），再逐个取
    let root = crate::files::unique_path(&dst, &t.name);
    let mut dirs = vec![(t.src.clone(), root.clone())];
    let mut files: Vec<(String, PathBuf, String)> = Vec::new();
    let mut total = 0u64;
    while let Some((remote, local)) = dirs.pop() {
        if s.is_cancelled(t.id) {
            return Err("已取消".into());
        }
        let rid = s.next_id();
        let r = s.ask(rid, json!({ "op": "ls", "path": remote, "rid": rid }), Duration::from_secs(30)).await?;
        let sep = r["sep"].as_str().unwrap_or("/").to_string();
        tokio::fs::create_dir_all(&local).await.map_err(|e| format!("建不了 {}：{e}", local.display()))?;
        for e in r["entries"].as_array().cloned().unwrap_or_default() {
            let Some(name) = e["name"].as_str() else { continue };
            let full = if remote.ends_with(&sep) { format!("{remote}{name}") } else { format!("{remote}{sep}{name}") };
            if e["dir"] == true {
                dirs.push((full, local.join(name)));
            } else {
                total += e["size"].as_u64().unwrap_or(0);
                files.push((full, local.clone(), name.to_string()));
            }
        }
        if files.len() > 200_000 {
            return Err("文件太多（超过 20 万个），请分批传".into());
        }
    }
    s.set(t.id, "running", "", Some(total));
    for (remote, local_dir, name) in files {
        download_file(s, t, &remote, &local_dir, &name).await?;
    }
    Ok(())
}

async fn download_file(s: &Arc<Session>, t: &Task, remote: &str, local_dir: &Path, name: &str) -> Result<(), String> {
    let path = crate::files::unique_path(local_dir, name);
    let file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&path).await.map_err(|e| format!("建不了 {}：{e}", path.display()))?;
    let file = Arc::new(tokio::sync::Mutex::new(file));
    let id = s.next_id();
    let (tx, mut rx) = oneshot::channel();
    {
        let mut g = s.inner.lock().unwrap();
        g.gets.insert(id, (file.clone(), t.done.clone()));
        g.waiters.insert(id, tx);
    }
    let r: Result<(), String> = async {
        s.say(json!({ "op": "get", "id": id, "path": remote })).await?;
        loop {
            tokio::select! {
                r = &mut rx => return match r {
                    Ok(Ok(_)) => Ok(()),
                    Ok(Err(e)) => Err(e),
                    Err(_) => Err("连接已断开".into()),
                },
                _ = tokio::time::sleep(Duration::from_millis(300)) => {
                    if s.is_cancelled(t.id) {
                        return Err("已取消".into());
                    }
                }
            }
        }
    }
    .await;
    {
        let mut g = s.inner.lock().unwrap();
        g.gets.remove(&id);
        g.waiters.remove(&id);
    }
    match r {
        Ok(()) => {
            file.lock().await.flush().await.map_err(|e| format!("写入本机磁盘失败：{e}"))?;
            Ok(())
        }
        Err(e) => {
            // 没传完的半截文件不留
            let _ = s.say(json!({ "op": "getCancel", "id": id })).await;
            drop(file);
            let _ = tokio::fs::remove_file(&path).await;
            Err(e)
        }
    }
}
