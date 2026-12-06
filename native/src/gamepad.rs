//! 手柄：控制端（浏览器 Gamepad API）读到的手柄状态，在被控端变成一个虚拟手柄。
//!
//! 控制端消息（XInput 布局，只在变化时发）：
//!   `{t:'pad', i:0..3, b:按键位, lt/rt:0..255, lx/ly/rx/ry:-32768..32767}`，拔掉时 `{t:'pad', i, off:1}`
//! 被控端第一次收到时回一句 `{t:'padst', ok, code, msg, url?}`，之后每次插入新手柄或出错再回。
//!
//! Windows：通过 ViGEmBus 驱动虚拟成 Xbox 360 有线手柄（vigem-client，纯 Rust 直接对驱动发 IOCTL，不需要额外 DLL）。
//! 用户需要自己装 ViGEmBus；没装时回 code=novigem，控制端提示去官方地址下载。
//! macOS / Linux：没有可用的虚拟手柄方案，回 code=unsupported。
use serde_json::{json, Value};
use std::sync::mpsc;

/// ViGEmBus 官方发布页
#[cfg(windows)]
const VIGEM_URL: &str = "https://github.com/nefarius/ViGEmBus/releases";

pub struct Pads {
    tx: Option<mpsc::Sender<Value>>,
    reply: Option<Box<dyn Fn(String) + Send>>,
}

impl Pads {
    /// `reply`：把一行 JSON 发回控制端
    pub fn new(reply: impl Fn(String) + Send + 'static) -> Self {
        Self { tx: None, reply: Some(Box::new(reply)) }
    }

    pub fn feed(&mut self, m: Value) {
        if self.tx.is_none() {
            let Some(reply) = self.reply.take() else { return };
            let (tx, rx) = mpsc::channel::<Value>();
            if std::thread::Builder::new().name("gamepad".into()).spawn(move || worker(rx, reply)).is_err() {
                return;
            }
            self.tx = Some(tx);
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(m);
        }
    }
}

#[cfg(not(windows))]
fn worker(rx: mpsc::Receiver<Value>, reply: Box<dyn Fn(String) + Send>) {
    let msg = if cfg!(target_os = "macos") { "被控端是 macOS，系统没有可用的虚拟手柄方案，暂不支持手柄" } else { "被控端系统暂不支持虚拟手柄" };
    reply(json!({ "t": "padst", "ok": false, "code": "unsupported", "msg": msg }).to_string());
    log::info!("控制端接了手柄，但{msg}");
    // 把后面的消息收掉，会话结束时通道关闭，线程随之退出
    for _ in rx {}
}

#[cfg(windows)]
fn worker(rx: mpsc::Receiver<Value>, reply: Box<dyn Fn(String) + Send>) {
    use vigem_client::{Client, Error, TargetId, XButtons, XGamepad, Xbox360Wired};
    let st = |ok: bool, code: &str, msg: String| {
        let mut v = json!({ "t": "padst", "ok": ok, "code": code, "msg": msg });
        if code == "novigem" {
            v["url"] = json!(VIGEM_URL);
        }
        reply(v.to_string());
    };
    let client = match Client::connect() {
        Ok(c) => c,
        Err(e) => {
            let (code, msg) = match e {
                Error::BusNotFound => ("novigem", "被控端需要安装 ViGEmBus 驱动才能使用手柄".to_string()),
                Error::BusVersionMismatch => ("novigem", "被控端的 ViGEmBus 驱动版本不兼容，请安装最新版".to_string()),
                e => ("err", format!("打开 ViGEmBus 失败：{e}")),
            };
            log::warn!("手柄：{msg}");
            st(false, code, msg);
            for _ in rx {}
            return;
        }
    };
    st(true, "ok", "被控端已就绪（ViGEmBus 虚拟 Xbox 360 手柄）".into());
    log::info!("手柄：已连上 ViGEmBus");
    let mut pads: [Option<Xbox360Wired<Client>>; 4] = Default::default();
    // 插入失败的槽位不再反复重试（每条消息都试一次会刷屏）
    let mut failed = [false; 4];
    let num = |m: &Value, k: &str| m[k].as_f64().filter(|v| v.is_finite()).unwrap_or(0.0);
    for m in rx {
        let i = m["i"].as_u64().unwrap_or(0) as usize;
        if i >= 4 {
            continue;
        }
        if m["off"].as_u64().unwrap_or(0) == 1 || m["off"] == true {
            // 控制端拔掉了这个手柄：Drop 时虚拟手柄随之拔出
            pads[i] = None;
            failed[i] = false;
            log::info!("手柄 {i}：已拔出");
            continue;
        }
        if pads[i].is_none() {
            if failed[i] {
                continue;
            }
            let r = client.try_clone().and_then(|c| {
                let mut t = Xbox360Wired::new(c, TargetId::XBOX360_WIRED);
                t.plugin()?;
                t.wait_ready()?;
                Ok(t)
            });
            match r {
                Ok(t) => {
                    log::info!("手柄 {i}：已插入虚拟 Xbox 360 手柄");
                    pads[i] = Some(t);
                }
                Err(e) => {
                    failed[i] = true;
                    log::warn!("手柄 {i}：插入虚拟手柄失败：{e}");
                    st(false, "err", format!("插入虚拟手柄失败：{e}"));
                    continue;
                }
            }
        }
        let clamp16 = |v: f64| v.round().clamp(-32768.0, 32767.0) as i16;
        let report = XGamepad {
            buttons: XButtons { raw: m["b"].as_u64().unwrap_or(0) as u16 },
            left_trigger: num(&m, "lt").round().clamp(0.0, 255.0) as u8,
            right_trigger: num(&m, "rt").round().clamp(0.0, 255.0) as u8,
            thumb_lx: clamp16(num(&m, "lx")),
            thumb_ly: clamp16(num(&m, "ly")),
            thumb_rx: clamp16(num(&m, "rx")),
            thumb_ry: clamp16(num(&m, "ry")),
        };
        if let Some(t) = pads[i].as_mut() {
            if let Err(e) = t.update(&report) {
                log::debug!("手柄 {i}：更新失败：{e}");
            }
        }
    }
    // 会话结束：pads 和 client 依次 Drop，虚拟手柄全部拔出
}
