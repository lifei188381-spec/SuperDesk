//! 远程终端（被控端一侧）：控制端在一条叫 “term” 的数据通道上开若干个 shell。
//!
//! 协议（和控制端 termc.rs、网页端约定一致）：
//!   文本 JSON 做控制：
//!     控制端 → {t:"hello"}                                   被控端 → {t:"hello", os, shells:[{id,name}], policy}
//!     控制端 → {t:"open", id, cols, rows, shell}             被控端 → {t:"pending", id}（在等这台电脑前的人点同意）
//!                                                             被控端 → {t:"opened", id, mode, title, pid, note} / {t:"error", id, message}
//!     控制端 → {t:"resize", id, cols, rows} / {t:"close", id} 被控端 → {t:"exit", id, code}
//!   二进制帧 = 4 字节终端编号（大端）+ 数据：控制端发来的是键盘输入，被控端发出的是终端输出。
//!
//! 权限：
//!   * 统一权限（见 perm.rs）：设置里开着时，同账号的人直接开，非同账号的人要这台电脑前的人点同意；关了谁都不能开
//!   * 同一条连接里同意过一次，后面再开标签页不重复问
//!   * 开、关、被拒都报给服务器记进操作记录
//! Windows 上终端以当前登录用户的身份启动（不是 SYSTEM），见 pty.rs。
use crate::pty;
use bytes::BytesMut;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use webrtc::data_channel::{DataChannel, DataChannelEvent};

/// 一条连接里最多同时开几个终端
const MAX_TERMS: usize = 8;

/// 这条连接的来历（由信令那边根据服务器的说法填，不信控制端自己报的）
pub struct Ctx {
    pub sid: String,
    pub out: mpsc::UnboundedSender<String>,
    /// 凭设备码 / 访问密码来的，不是同账号
    pub guest: bool,
    /// “用户名（IP）”，弹窗和日志里显示
    pub from: String,
}

impl Ctx {
    /// 记进服务器的操作记录（老版本服务器不认这条消息，会直接忽略）
    fn audit(&self, action: &str, detail: String) {
        log::info!("远程终端 {action}：{detail}（{}）", self.from);
        let _ = self.out.send(json!({ "type": "audit", "sid": self.sid, "action": action, "detail": detail }).to_string());
    }
}

/// 这台电脑的远程终端开没开（on / off）。每次开终端时现读配置文件，界面上改了马上生效
pub fn policy() -> &'static str {
    let p = std::fs::read(crate::config::path())
        .ok()
        .and_then(|b| serde_json::from_slice::<crate::config::Config>(&b).ok())
        .map(|c| c.term_policy)
        .unwrap_or_default();
    normalize(&p)
}

pub fn normalize(p: &str) -> &'static str {
    crate::perm::word(crate::perm::is_on(p))
}

enum Ev {
    Consent(bool),
    Exit { id: u32, code: i32 },
}

struct Term {
    proc: Arc<pty::Proc>,
    input: std::sync::mpsc::Sender<Vec<u8>>,
    /// 管道模式下由我们来做行编辑和回显
    disc: Option<LineDisc>,
    echo: mpsc::Sender<Vec<u8>>,
    opened: Instant,
    title: String,
}

fn frame(id: u32, data: &[u8]) -> BytesMut {
    let mut b = BytesMut::with_capacity(4 + data.len());
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(data);
    b
}

async fn say(dc: &Arc<dyn DataChannel>, v: Value) {
    let _ = dc.send_text(&v.to_string()).await;
}

pub async fn serve(dc: Arc<dyn DataChannel>, ctx: Ctx) {
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Ev>();
    let mut terms: HashMap<u32, Term> = HashMap::new();
    let mut granted = false;
    let mut asking = false;
    let mut queued: Vec<(u32, u16, u16, String)> = Vec::new();
    loop {
        let msg = tokio::select! {
            ev = dc.poll() => match ev {
                Some(DataChannelEvent::OnMessage(m)) => m,
                Some(DataChannelEvent::OnClose) | None => break,
                Some(_) => continue,
            },
            Some(ev) = ev_rx.recv() => {
                match ev {
                    Ev::Consent(ok) => {
                        asking = false;
                        granted = ok;
                        for (id, cols, rows, shell) in std::mem::take(&mut queued) {
                            if ok {
                                open(&dc, &ctx, &ev_tx, &mut terms, id, cols, rows, &shell).await;
                            } else {
                                say(&dc, json!({ "t": "error", "id": id, "message": "对方拒绝了远程终端，或者一分钟内没有人应答" })).await;
                            }
                        }
                        if !ok {
                            ctx.audit("term-denied", "被控端拒绝或无人应答".into());
                        }
                    }
                    Ev::Exit { id, code } => {
                        if let Some(t) = terms.remove(&id) {
                            t.proc.kill();
                            say(&dc, json!({ "t": "exit", "id": id, "code": code })).await;
                            ctx.audit("term-close", format!("{}（退出码 {code}，用时 {}）", t.title, dur(t.opened)));
                        }
                    }
                }
                continue;
            }
        };
        if !msg.is_string {
            if msg.data.len() < 4 {
                continue;
            }
            let id = u32::from_be_bytes([msg.data[0], msg.data[1], msg.data[2], msg.data[3]]);
            if let Some(t) = terms.get_mut(&id) {
                let body = &msg.data[4..];
                match &mut t.disc {
                    Some(d) => {
                        let (echo, line) = d.feed(body);
                        if !echo.is_empty() {
                            let _ = t.echo.try_send(echo);
                        }
                        if !line.is_empty() {
                            let _ = t.input.send(line);
                        }
                    }
                    None => {
                        let _ = t.input.send(body.to_vec());
                    }
                }
            }
            continue;
        }
        let Ok(m) = serde_json::from_slice::<Value>(&msg.data) else { continue };
        let id = m["id"].as_u64().unwrap_or(0) as u32;
        match m["t"].as_str().unwrap_or_default() {
            "hello" => {
                let shells: Vec<Value> = pty::shells().into_iter().map(|(id, name)| json!({ "id": id, "name": name })).collect();
                say(&dc, json!({ "t": "hello", "os": std::env::consts::OS, "shells": shells, "policy": policy(), "guest": ctx.guest })).await;
            }
            "open" => {
                let cols = m["cols"].as_u64().unwrap_or(80).min(1000) as u16;
                let rows = m["rows"].as_u64().unwrap_or(24).min(500) as u16;
                let shell = m["shell"].as_str().unwrap_or("").chars().take(20).collect::<String>();
                if terms.contains_key(&id) {
                    say(&dc, json!({ "t": "error", "id": id, "message": "终端编号重复" })).await;
                    continue;
                }
                if terms.len() + queued.len() >= MAX_TERMS {
                    say(&dc, json!({ "t": "error", "id": id, "message": format!("一条连接最多同时开 {MAX_TERMS} 个终端") })).await;
                    continue;
                }
                let pol = policy();
                if pol == "off" {
                    ctx.audit("term-denied", "被控端设置了禁止远程终端".into());
                    say(&dc, json!({ "t": "error", "id": id, "message": "对方的电脑关闭了远程终端（可在它的 SuperDesk 设置里打开）" })).await;
                    continue;
                }
                let need_ask = crate::perm::gate(true, ctx.guest) == crate::perm::Gate::Ask && !granted;
                if !need_ask {
                    open(&dc, &ctx, &ev_tx, &mut terms, id, cols, rows, &shell).await;
                    continue;
                }
                queued.push((id, cols, rows, shell));
                say(&dc, json!({ "t": "pending", "id": id })).await;
                if !asking {
                    asking = true;
                    let (from, tx) = (ctx.from.clone(), ev_tx.clone());
                    tokio::spawn(async move {
                        let job = tokio::task::spawn_blocking(move || ask(&from));
                        let ok = matches!(tokio::time::timeout(Duration::from_secs(crate::localask::timeout_secs() + 5), job).await, Ok(Ok(true)));
                        let _ = tx.send(Ev::Consent(ok));
                    });
                }
            }
            "resize" => {
                if let Some(t) = terms.get(&id) {
                    t.proc.resize(m["cols"].as_u64().unwrap_or(80) as u16, m["rows"].as_u64().unwrap_or(24) as u16);
                }
            }
            "close" => {
                queued.retain(|q| q.0 != id);
                if let Some(t) = terms.remove(&id) {
                    t.proc.kill();
                    ctx.audit("term-close", format!("{}（控制端关闭，用时 {}）", t.title, dur(t.opened)));
                }
            }
            _ => {}
        }
    }
    // 连接断了：所有终端连同子进程一起清理
    for (_, t) in terms.drain() {
        t.proc.kill();
        ctx.audit("term-close", format!("{}（连接断开，用时 {}）", t.title, dur(t.opened)));
    }
}

fn dur(t: Instant) -> String {
    let s = t.elapsed().as_secs();
    if s < 60 {
        format!("{s} 秒")
    } else if s < 3600 {
        format!("{} 分钟", s / 60)
    } else {
        format!("{} 小时 {} 分钟", s / 3600, s % 3600 / 60)
    }
}

#[allow(clippy::too_many_arguments)]
async fn open(
    dc: &Arc<dyn DataChannel>,
    ctx: &Ctx,
    ev_tx: &mpsc::UnboundedSender<Ev>,
    terms: &mut HashMap<u32, Term>,
    id: u32,
    cols: u16,
    rows: u16,
    shell: &str,
) {
    let sp = match pty::spawn(shell, cols, rows) {
        Ok(sp) => sp,
        Err(e) => {
            log::warn!("打开远程终端失败：{e}");
            say(dc, json!({ "t": "error", "id": id, "message": e })).await;
            return;
        }
    };
    let pipe = sp.mode == "pipe";
    let proc = Arc::new(sp.proc);
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);

    // 读输出（阻塞读，放单独的线程）。通道满了就等：控制端收不过来时自然反压到 shell
    let mut reader = sp.reader;
    let tx = out_tx.clone();
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        let mut last_cr = false;
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let chunk = if pipe { fix_eol(&buf[..n], &mut last_cr) } else { buf[..n].to_vec() };
            if tx.blocking_send(chunk).is_err() {
                break;
            }
        }
    });
    // 发给控制端
    let dc2 = dc.clone();
    tokio::spawn(async move {
        while let Some(v) = out_rx.recv().await {
            for part in v.chunks(60 * 1024) {
                if dc2.writable().await.is_err() || dc2.send(frame(id, part)).await.is_err() {
                    return;
                }
            }
        }
    });
    // 写输入（也可能阻塞：shell 一时不读，管道满了）
    let (in_tx, in_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let p = proc.clone();
    std::thread::spawn(move || {
        while let Ok(v) = in_rx.recv() {
            if p.write(&v).is_err() {
                break;
            }
        }
    });
    // 等进程退出
    let (p, tx) = (proc.clone(), ev_tx.clone());
    std::thread::spawn(move || {
        let code = p.wait();
        // 留一点时间让最后的输出先发出去
        std::thread::sleep(Duration::from_millis(300));
        let _ = tx.send(Ev::Exit { id, code });
    });

    let note = if pipe {
        "这台电脑的 Windows 版本没有伪终端（ConPTY，Windows 10 1809 起才有），已降级为管道模式：输入按行发送，不支持 Tab 补全、方向键和全屏程序"
    } else {
        ""
    };
    let pid = proc.pid();
    say(dc, json!({ "t": "opened", "id": id, "mode": sp.mode, "title": sp.title, "pid": pid, "note": note })).await;
    ctx.audit("term-open", format!("{}（{}，pid {pid}）", sp.title, sp.mode));
    terms.insert(id, Term { proc, input: in_tx, disc: pipe.then(LineDisc::default), echo: out_tx, opened: Instant::now(), title: sp.title });
}

/// 管道模式下程序输出的换行常常只有 \n，终端要 \r\n 才回到行首
fn fix_eol(b: &[u8], last_cr: &mut bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len() + 16);
    for &c in b {
        if c == b'\n' && !*last_cr {
            out.push(b'\r');
        }
        out.push(c);
        *last_cr = c == b'\r';
    }
    out
}

/// 管道模式的行编辑：没有伪终端时，shell 不会回显也不认退格，由我们攒一行、回显、处理退格，回车时整行交给 shell
#[derive(Default)]
struct LineDisc {
    line: String,
    pending: Vec<u8>,
    /// 正在跳过一段转义序列（方向键等）：0 不在，1 刚收到 ESC，2 在 CSI 里
    esc: u8,
}

impl LineDisc {
    /// 返回 (回显给控制端的, 交给 shell 的)
    fn feed(&mut self, data: &[u8]) -> (Vec<u8>, Vec<u8>) {
        self.pending.extend_from_slice(data);
        let valid = match std::str::from_utf8(&self.pending) {
            Ok(s) => s.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(), // 末尾半个字，等下一包
            Err(_) => {
                self.pending.clear();
                return (Vec::new(), Vec::new());
            }
        };
        let text: String = String::from_utf8_lossy(&self.pending[..valid]).into_owned();
        self.pending.drain(..valid);
        let (mut echo, mut out) = (String::new(), Vec::new());
        for c in text.chars() {
            match self.esc {
                1 => {
                    self.esc = if c == '[' || c == 'O' { 2 } else { 0 };
                    continue;
                }
                2 => {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        self.esc = 0;
                    }
                    continue;
                }
                _ => {}
            }
            match c {
                '\u{1b}' => self.esc = 1,
                '\r' | '\n' => {
                    echo.push_str("\r\n");
                    out.extend_from_slice(self.line.as_bytes());
                    out.extend_from_slice(b"\r\n");
                    self.line.clear();
                }
                '\u{7f}' | '\u{8}' => {
                    if let Some(ch) = self.line.pop() {
                        echo.push_str(if (ch as u32) >= 0x1100 { "\u{8}\u{8}  \u{8}\u{8}" } else { "\u{8} \u{8}" });
                    }
                }
                '\u{3}' => {
                    echo.push_str("^C\r\n");
                    self.line.clear();
                    out.extend_from_slice(b"\r\n");
                }
                '\t' => {
                    self.line.push(' ');
                    echo.push(' ');
                }
                c if (c as u32) < 0x20 => {}
                c => {
                    self.line.push(c);
                    echo.push(c);
                }
            }
        }
        (echo.into_bytes(), out)
    }
}

// ---------------- 弹窗询问 ----------------

fn ask_text(from: &str) -> String {
    format!(
        "有人请求在这台电脑上打开远程终端（命令行）。\n请求来源：{from}\n\n\
         同意后，对方可以用你当前登录的账户身份执行任意命令：查看和修改文件、安装或删除程序、改动系统设置。\n\n\
         只有在你认识并信任对方时才同意。这次连接断开后需要重新询问。"
    )
}

/// 问这台电脑前的人。同意返回 true；拒绝、超时、弹不出来都是 false（弹窗期间远程键鼠暂停，见 localask.rs）
fn ask(from: &str) -> bool {
    crate::localask::ask_yes_no("是否允许对方在这台电脑上打开命令行？", &ask_text(from))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 管道模式行编辑() {
        let mut d = LineDisc::default();
        let (e, o) = d.feed(b"dir");
        assert_eq!(e, b"dir");
        assert!(o.is_empty());
        let (e, _) = d.feed(b"\x7f");
        assert_eq!(e, b"\x08 \x08");
        let (_, o) = d.feed("r 中".as_bytes());
        assert!(o.is_empty());
        // 方向键整段丢掉
        let (e, _) = d.feed(b"\x1b[A");
        assert!(e.is_empty());
        let (e, o) = d.feed(b"\r");
        assert_eq!(e, b"\r\n");
        assert_eq!(o, "dir 中\r\n".as_bytes());
        // 半个汉字分两包到
        let b = "文".as_bytes();
        let (e, _) = d.feed(&b[..1]);
        assert!(e.is_empty());
        let (e, _) = d.feed(&b[1..]);
        assert_eq!(e, b);
    }

    #[test]
    fn 换行补回车() {
        let mut cr = false;
        assert_eq!(fix_eol(b"a\nb\r\nc", &mut cr), b"a\r\nb\r\nc");
        let mut cr = false;
        assert_eq!(fix_eol(b"x\r", &mut cr), b"x\r");
        assert_eq!(fix_eol(b"\ny", &mut cr), b"\ny");
    }

    #[test]
    fn 设置取值() {
        assert_eq!(normalize(""), "on");
        assert_eq!(normalize("ask"), "on");
        assert_eq!(normalize("deny"), "off");
        assert_eq!(normalize("off"), "off");
    }
}
