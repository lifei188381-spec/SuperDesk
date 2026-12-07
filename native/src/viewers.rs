//! 被控端：现在有哪些控制端连着（在控制、在观看、在传文件），给本机的浮窗看，也让本机的人能把某一个踢掉。
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::sync::mpsc;

struct Viewer {
    sid: String,
    who: String,
    kind: &'static str,
    since: u64,
}

static LIST: Mutex<Vec<Viewer>> = Mutex::new(Vec::new());
static KICK: std::sync::LazyLock<Mutex<HashMap<String, mpsc::UnboundedSender<()>>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// 会话连通时登记；返回的守卫丢弃时注销，接收端收到消息表示本机的人要断开这个会话
pub fn join(sid: &str, who: &str, kind: &'static str) -> (Guard, mpsc::UnboundedReceiver<()>) {
    let (tx, rx) = mpsc::unbounded_channel();
    LIST.lock().unwrap().push(Viewer { sid: sid.to_string(), who: who.to_string(), kind, since: now_ms() });
    KICK.lock().unwrap().insert(sid.to_string(), tx);
    log::info!("{who} 开始{kind}");
    refresh();
    (Guard(sid.to_string()), rx)
}

pub struct Guard(String);
impl Drop for Guard {
    fn drop(&mut self) {
        LIST.lock().unwrap().retain(|v| v.sid != self.0);
        KICK.lock().unwrap().remove(&self.0);
        refresh();
    }
}

/// 本机的人在浮窗上点了“断开”（`sid` 为空表示全部断开）
pub fn kick(sid: &str) {
    let g = KICK.lock().unwrap();
    for (s, tx) in g.iter() {
        if sid.is_empty() || s == sid {
            log::info!("本机断开了会话 {s}");
            let _ = tx.send(());
        }
    }
}

pub fn list_json() -> Value {
    let g = LIST.lock().unwrap();
    Value::Array(g.iter().map(|v| json!({ "sid": v.sid, "who": v.who, "kind": v.kind, "since": v.since })).collect())
}

pub fn count() -> usize {
    LIST.lock().unwrap().len()
}

/// 列表变了：按设置更新本机浮窗（设置里关掉了就不显示连接；正亮着的配对码照样显示，见 pair::popup）
pub fn refresh() {
    let items = list_json();
    let show = !crate::config::read().hide_indicator;
    let pair = crate::pair::popup_row();
    std::thread::spawn(move || crate::overlay::indicator(if show { items } else { json!([]) }, pair));
}
