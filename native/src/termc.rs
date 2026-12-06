//! 远程终端（控制端一侧）：独立的终端窗口（ui/term.html）背后的连接。
//!
//! 和被控端之间走一条只有数据通道、没有画面的连接（opts: noVideo + term），协议见被控端 term.rs。
//! 这里不理解终端内容，只做搬运：被控端发来的控制消息和输出原样推给窗口（事件 "term"），窗口的指令和键盘输入原样发过去。
//! 一个窗口一条连接，窗口里的多个标签页共用这条连接（每个标签页一个终端编号）。
use base64::Engine;
use bytes::BytesMut;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::Emitter;
use tokio::sync::{mpsc, Notify};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::peer_connection::RTCPeerConnectionState;

struct Inner {
    /// connecting / ready / closed
    state: &'static str,
    message: String,
    dc: Option<Arc<dyn DataChannel>>,
}

pub struct Conn {
    device: String,
    label: String,
    app: tauri::AppHandle,
    inner: Mutex<Inner>,
    sid: Mutex<String>,
    wake: Notify,
}

static CONNS: Mutex<Option<HashMap<u32, Arc<Conn>>>> = Mutex::new(None);
static NEXT: AtomicU32 = AtomicU32::new(1);

fn get(id: u32) -> Result<Arc<Conn>, String> {
    CONNS.lock().unwrap().as_ref().and_then(|m| m.get(&id).cloned()).ok_or_else(|| "这个终端窗口的连接已经关闭".to_string())
}

/// 给新窗口分一个编号（窗口标签是 term-编号），连接在后台建立
pub fn open(app: tauri::AppHandle, device: String) -> u32 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let c = Arc::new(Conn {
        device,
        label: format!("term-{id}"),
        app,
        inner: Mutex::new(Inner { state: "connecting", message: String::new(), dc: None }),
        sid: Mutex::new(String::new()),
        wake: Notify::new(),
    });
    CONNS.lock().unwrap().get_or_insert_with(HashMap::new).insert(id, c.clone());
    crate::tunnel_client::runtime().spawn(async move {
        let why = match connect(&c).await {
            Ok(()) => "连接已断开".to_string(),
            Err(e) => e,
        };
        c.shut(&why);
    });
    id
}

/// 窗口关了：断开连接（被控端那边的 shell 随之结束）
pub fn close(id: u32) {
    let c = CONNS.lock().unwrap().as_mut().and_then(|m| m.remove(&id));
    if let Some(c) = c {
        c.shut("窗口已关闭");
    }
}

pub fn state(id: u32) -> Result<Value, String> {
    let c = get(id)?;
    let g = c.inner.lock().unwrap();
    Ok(json!({ "state": g.state, "message": g.message, "device": c.device }))
}

/// 发一条控制消息（open / resize / close / hello）
pub async fn send(id: u32, msg: Value) -> Result<(), String> {
    let dc = get(id)?.dc()?;
    dc.send_text(&msg.to_string()).await.map_err(|e| format!("发送失败：{e}"))
}

/// 键盘输入 / 粘贴的内容
pub async fn input(id: u32, term: u32, data: String) -> Result<(), String> {
    let dc = get(id)?.dc()?;
    for part in data.as_bytes().chunks(60 * 1024) {
        let mut b = BytesMut::with_capacity(4 + part.len());
        b.extend_from_slice(&term.to_be_bytes());
        b.extend_from_slice(part);
        dc.writable().await.map_err(|e| e.to_string())?;
        dc.send(b).await.map_err(|e| format!("发送失败：{e}"))?;
    }
    Ok(())
}

impl Conn {
    fn emit(&self, v: Value) {
        let _ = self.app.emit_to(self.label.as_str(), "term", v);
    }

    fn set_state(&self, state: &'static str, message: &str) {
        {
            let mut g = self.inner.lock().unwrap();
            if g.state == "closed" {
                return;
            }
            g.state = state;
            g.message = message.to_string();
        }
        self.emit(json!({ "k": "state", "state": state, "message": message }));
    }

    fn shut(&self, why: &str) {
        let sid = std::mem::take(&mut *self.sid.lock().unwrap());
        if !sid.is_empty() {
            crate::tunnel_client::close_session(&sid);
        }
        self.set_state("closed", why);
        self.inner.lock().unwrap().dc = None;
        self.wake.notify_waiters();
    }

    fn dc(&self) -> Result<Arc<dyn DataChannel>, String> {
        let g = self.inner.lock().unwrap();
        g.dc.clone().ok_or_else(|| if g.state == "closed" { g.message.clone() } else { "还在连接，稍等".to_string() })
    }
}

async fn connect(c: &Arc<Conn>) -> Result<(), String> {
    use crate::tunnel::{apply_signal, new_pc_keep_turn, Handler, Hold};
    let (sid, out, ice, mut sig_rx) = crate::tunnel_client::open_session(&c.device, json!({ "noVideo": true, "term": true })).await?;
    *c.sid.lock().unwrap() = sid.clone();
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
                if let Err(e) = crate::identity::check_offer(&c.device, &sid, &d) {
                    break Err(e);
                }
                match apply_signal(&pc, &d, &mut hold).await {
                    Ok(true) => {
                        let answer = match pc.create_answer(None).await {
                            Ok(a) => a,
                            Err(e) => break Err(format!("建立连接失败：{e}")),
                        };
                        if let Err(e) = pc.set_local_description(answer).await {
                            break Err(e.to_string());
                        }
                        if let Some(local) = pc.local_description().await {
                            let _ = out.send(json!({ "type": "signal", "sid": sid, "data": crate::identity::answer_data(&sid, &local) }).to_string());
                        }
                    }
                    Ok(false) => {}
                    Err(e) => break Err(format!("建立连接失败：{e}")),
                }
            }
            Some(dc) = dc_rx.recv() => {
                if dc.label().await.map(|l| l == "term").unwrap_or(false) {
                    tokio::spawn(reader(c.clone(), dc));
                }
            }
            st = state_rx.recv() => match st {
                Some(RTCPeerConnectionState::Connecting) => hold.release(&pc),
                Some(RTCPeerConnectionState::Connected) => {
                    ready = true;
                    // 连上了却迟迟没有终端通道：对方的版本还不支持远程终端
                    let c2 = c.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        if c2.inner.lock().unwrap().state == "connecting" {
                            c2.shut("对方的 SuperDesk 版本太旧，不支持远程终端，请先让对方升级");
                        }
                    });
                }
                Some(RTCPeerConnectionState::Failed) => break Err(if ready { "连接已断开".to_string() } else { "两边的网络打不通".to_string() }),
                Some(RTCPeerConnectionState::Closed) | None => break Ok(()),
                _ => {}
            },
            _ = c.wake.notified() => {
                if c.inner.lock().unwrap().state == "closed" {
                    break Ok(());
                }
            }
        }
    };
    let _ = pc.close().await;
    r
}

async fn reader(c: Arc<Conn>, dc: Arc<dyn DataChannel>) {
    let ready = |c: &Arc<Conn>| {
        let first = {
            let mut g = c.inner.lock().unwrap();
            let first = g.dc.is_none() && g.state == "connecting";
            if first {
                g.dc = Some(dc.clone());
            }
            first
        };
        if first {
            c.set_state("ready", "");
        }
    };
    while let Some(ev) = dc.poll().await {
        let msg = match ev {
            DataChannelEvent::OnOpen => {
                ready(&c);
                continue;
            }
            DataChannelEvent::OnMessage(m) => m,
            DataChannelEvent::OnClose => break,
            _ => continue,
        };
        ready(&c);
        if msg.is_string {
            if let Ok(m) = serde_json::from_slice::<Value>(&msg.data) {
                c.emit(json!({ "k": "msg", "m": m }));
            }
        } else if msg.data.len() >= 4 {
            let id = u32::from_be_bytes([msg.data[0], msg.data[1], msg.data[2], msg.data[3]]);
            let d = base64::engine::general_purpose::STANDARD.encode(&msg.data[4..]);
            c.emit(json!({ "k": "data", "id": id, "d": d }));
        }
    }
    c.shut("连接已断开");
}
