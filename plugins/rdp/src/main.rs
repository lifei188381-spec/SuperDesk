//! SuperDesk 的 RDP 插件。
//!
//! 用法（由 SuperDesk 主程序启动）：superdesk-rdp --target 127.0.0.1:端口 [--title 名称]
//! 启动后在本机 127.0.0.1 的一个随机端口上起一个小服务，往标准输出打印一行 `READY 端口 口令`；
//! 主程序开一个窗口显示 http://127.0.0.1:端口/?t=口令 。页面里输入 Windows 账号密码后，
//! 画面和键鼠都走页面和本进程之间的 WebSocket。一个进程只服务一次会话，页面关了就退出。
//!
//! 自检：superdesk-rdp --probe 主机:端口 用户名 密码   （只连接登录，不开服务，打印结果）
// Windows 上不弹黑色命令行窗口（输出照样能被主程序读到）
#![cfg_attr(windows, windows_subsystem = "windows")]
mod rdp;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const PAGE: &str = include_str!("page.html");
static SERVED: AtomicBool = AtomicBool::new(false);

fn arg(name: &str) -> Option<String> {
    let a: Vec<String> = std::env::args().collect();
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1)).cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--probe") {
        let (t, u, p) = (args.get(i + 1).cloned().unwrap_or_default(), args.get(i + 2).cloned().unwrap_or_default(), args.get(i + 3).cloned().unwrap_or_default());
        match rdp::connect(&t, &rdp::Login { user: u, pass: p, domain: None, width: 1280, height: 720 }) {
            Ok(s) => println!("OK 已登录，画面 {}x{}", s.image.width(), s.image.height()),
            Err(e) => println!("FAIL {e:#}"),
        }
        return;
    }
    if args.iter().any(|a| a == "--version") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let Some(target) = arg("--target") else {
        eprintln!("缺少 --target 主机:端口");
        std::process::exit(2);
    };
    let title = arg("--title").unwrap_or_else(|| target.clone());
    rdp::note(&format!("启动 版本 {} 目标 {target}", env!("CARGO_PKG_VERSION")));
    let token: String = (0..24).map(|_| char::from(b'a' + rand::random_range(0u8..26))).collect();
    let listener = TcpListener::bind("127.0.0.1:0").expect("本机端口绑定失败");
    let port = listener.local_addr().unwrap().port();
    println!("READY {port} {token}");
    let _ = std::io::stdout().flush();

    // 一分钟内没人来开页面，就自己退出，不留后台进程
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(60));
        if !SERVED.load(Ordering::Relaxed) {
            std::process::exit(0);
        }
    });
    for stream in listener.incoming().flatten() {
        let (target, title, token) = (target.clone(), title.clone(), token.clone());
        std::thread::spawn(move || serve(stream, &target, &title, &token));
    }
}

fn serve(mut stream: TcpStream, target: &str, title: &str, token: &str) {
    // 先偷看一眼请求行，分清是取页面还是升级成 WebSocket；口令不对一律拒绝
    let mut buf = [0u8; 2048];
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let n = stream.peek(&mut buf).unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]);
    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
    let authed = path.split(['?', '&']).any(|kv| kv == format!("t={token}"));
    if !authed {
        let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    if path.starts_with("/ws") {
        SERVED.store(true, Ordering::Relaxed);
        if let Ok(ws) = tungstenite::accept(stream) {
            session(ws, target);
        }
        // 这次会话结束，进程也就完成任务了
        std::process::exit(0);
    }
    let mut sink = [0u8; 4096];
    let _ = stream.read(&mut sink);
    let body = PAGE.replace("__TITLE__", &title.replace(['<', '>', '&', '"'], "")).replace("__TOKEN__", token);
    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let _ = stream.write_all(body.as_bytes());
}

type Ws = tungstenite::WebSocket<TcpStream>;

fn say(ws: &mut Ws, v: serde_json::Value) {
    let _ = ws.send(tungstenite::Message::Text(v.to_string().into()));
}

/// 读页面发来的一条消息；暂时没有返回 Ok(None)，页面关了返回 Err
fn recv(ws: &mut Ws) -> Result<Option<serde_json::Value>, ()> {
    match ws.read() {
        Ok(tungstenite::Message::Text(t)) => Ok(serde_json::from_str(t.as_str()).ok()),
        Ok(tungstenite::Message::Close(_)) => Err(()),
        Ok(_) => Ok(None),
        Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(None),
        Err(_) => Err(()),
    }
}

fn session(mut ws: Ws, target: &str) {
    ws.get_ref().set_nodelay(true).ok();
    // 第一步：等页面交来账号密码。登录不成可以改了再试，所以是个循环
    ws.get_ref().set_read_timeout(Some(Duration::from_secs(600))).ok();
    let mut sess = loop {
        let m = match recv(&mut ws) {
            Ok(Some(m)) => m,
            Ok(None) => continue,
            Err(()) => return,
        };
        if m["t"] != "connect" {
            continue;
        }
        let login = rdp::Login {
            user: m["user"].as_str().unwrap_or_default().to_string(),
            pass: m["pass"].as_str().unwrap_or_default().to_string(),
            domain: m["domain"].as_str().map(String::from),
            width: (m["w"].as_u64().unwrap_or(1280).clamp(640, 3840) as u16) & !1,
            height: (m["h"].as_u64().unwrap_or(720).clamp(480, 2160) as u16) & !1,
        };
        say(&mut ws, serde_json::json!({ "t": "state", "s": "connecting" }));
        match rdp::connect(target, &login) {
            Ok(s) => break s,
            Err(e) => say(&mut ws, serde_json::json!({ "t": "state", "s": "error", "msg": format!("{e:#}") })),
        }
    };
    say(&mut ws, serde_json::json!({ "t": "state", "s": "connected", "w": sess.image.width(), "h": sess.image.height() }));

    // 第二步：画面和键鼠。两头都设成很短的读超时，在一个线程里轮流处理
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(2))).ok();
    let mut events = Vec::new();
    let mut last_ping = Instant::now();
    let end = loop {
        // 页面 → 远程桌面
        let mut inputs = Vec::new();
        let mut gone = false;
        for _ in 0..200 {
            match recv(&mut ws) {
                Ok(Some(m)) => match m["t"].as_str().unwrap_or_default() {
                    "mouse" => inputs.push(rdp::Input::Move(m["x"].as_u64().unwrap_or(0) as u16, m["y"].as_u64().unwrap_or(0) as u16)),
                    "btn" => inputs.push(rdp::Input::Button(m["b"].as_u64().unwrap_or(0) as u8, m["down"] == true)),
                    "wheel" => inputs.push(rdp::Input::Wheel(m["d"].as_i64().unwrap_or(0).clamp(-3000, 3000) as i16, m["v"] != false)),
                    "key" => inputs.push(rdp::Input::Key(m["code"].as_u64().unwrap_or(0) as u8, m["ext"] == true, m["down"] == true)),
                    "release" => inputs.push(rdp::Input::ReleaseAll),
                    "bye" => gone = true,
                    _ => {}
                },
                Ok(None) => break,
                Err(()) => {
                    gone = true;
                    break;
                }
            }
        }
        if gone {
            sess.shutdown();
            break String::new();
        }
        if let Err(e) = sess.send(inputs, &mut events) {
            break format!("{e:#}");
        }
        // 远程桌面 → 页面
        if let Err(e) = sess.pump(&mut events) {
            break format!("{e:#}");
        }
        let mut closed = None;
        for ev in events.drain(..) {
            match ev {
                rdp::Event::Dirty(r) => {
                    let (x, y, w, h, px) = sess.pixels(&r);
                    let mut msg = Vec::with_capacity(8 + px.len());
                    for v in [x, y, w, h] {
                        msg.extend_from_slice(&v.to_le_bytes());
                    }
                    msg.extend_from_slice(&px);
                    // 发画面时把超时放宽：一大块像素写到一半被 2 毫秒的超时打断会把连接弄坏
                    if ws.send(tungstenite::Message::Binary(msg.into())).is_err() {
                        closed = Some(String::new());
                        break;
                    }
                }
                rdp::Event::Closed(why) => closed = Some(format!("远程桌面结束了会话：{why}")),
                rdp::Event::Resized(w, h) => say(&mut ws, serde_json::json!({ "t": "state", "s": "connected", "w": w, "h": h })),
            }
        }
        if let Some(c) = closed {
            break c;
        }
        if last_ping.elapsed() > Duration::from_secs(20) {
            last_ping = Instant::now();
            let _ = ws.send(tungstenite::Message::Ping(Vec::new().into()));
        }
    };
    rdp::note(&format!("会话结束：{}（画过 {} 块）", if end.is_empty() { "正常断开" } else { end.as_str() }, sess.painted));
    say(&mut ws, serde_json::json!({ "t": "state", "s": "closed", "msg": end }));
    let _ = ws.close(None);
    let _ = ws.flush();
    std::thread::sleep(Duration::from_millis(300));
}
