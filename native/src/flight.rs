//! 飞行记录仪：常开的日志环形缓冲 + 经信令连接的自动诊断上报。
//!
//! 目的：出了问题不用“加埋点 → 发版 → 复现”，也不用到那台电脑上翻日志——出事前后的日志已经在服务器上了。
//! - `Tee` 包在 `env_logger` 外面：现有的每一处 `log::xxx!` 都先进环形缓冲（本程序自己的含 debug 级），再照旧写日志文件。
//! - 平时只把警告和错误攒批发给服务器；出现错误 / panic / 会话异常结束时，把缓冲最后 400 行作为一次“事故”整包上传。
//! - 服务器可以远程调成“实时全量”，也可以随时拉最近的日志。
//!
//! 只有被控端进程（它有信令连接）会上传；界面、服务、安装等进程只有缓冲、日志文件和崩溃记录。
//! 上传前一律脱敏；按键内容所在的模块（input）的 debug 日志根本不进缓冲。
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// 环形缓冲容量（行）
pub const RING_CAP: usize = 2000;
/// 单行文本上限（字）
const LINE_MAX: usize = 2000;
/// 常开上报：每 5 秒一批，一批最多 100 行警告 / 错误
const STEADY_MS: u64 = 5_000;
const STEADY_BATCH: usize = 100;
/// 实时全量：每 2 秒一批
const LIVE_MS: u64 = 2_000;
const LIVE_BATCH: usize = 300;
/// 事故：缓冲最后 400 行，60 秒内最多一次
const INCIDENT_LINES: usize = 400;
const INCIDENT_GAP_MS: u64 = 60_000;
/// 事故整包的体积上限：信令连接单条消息服务器只收 256KB，留足余量
const INCIDENT_BYTES: usize = 180_000;
/// 普通批次单条消息的体积上限（同样的原因）
const MSG_BYTES: usize = 180_000;
/// 上行节流：每分钟超过 256KB 就丢 debug / info，超过 512KB 全丢
const SOFT_PER_MIN: usize = 256 * 1024;
const HARD_PER_MIN: usize = 512 * 1024;
/// 拉日志应答每块的行数据上限（加上外层字段不超过 64KB）
const CHUNK_BYTES: usize = 60_000;
/// 待发的结构化事件最多留这么多条（连不上新版服务器时不会无限涨）
const EVENTS_CAP: usize = 500;

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// 锁中毒（别的线程 panic 时正拿着锁）也照常用：记录仪恰恰要在出事时工作
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------- 环形缓冲 ----------------

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub seq: u64,
    /// 毫秒时间戳
    pub t: u64,
    pub lvl: log::Level,
    pub tgt: String,
    pub m: String,
}

pub struct Ring {
    seq: u64,
    cap: usize,
    buf: VecDeque<Line>,
}

impl Ring {
    pub const fn new(cap: usize) -> Self {
        Ring { seq: 0, cap, buf: VecDeque::new() }
    }

    /// 记一行，返回它的序号（从 1 起）。超长的文本截断
    pub fn push(&mut self, t: u64, lvl: log::Level, tgt: &str, m: &str) -> u64 {
        self.seq += 1;
        let m = match m.char_indices().nth(LINE_MAX) {
            Some((i, _)) => format!("{}…", &m[..i]),
            None => m.to_string(),
        };
        self.buf.push_back(Line { seq: self.seq, t, lvl, tgt: tgt.to_string(), m });
        while self.buf.len() > self.cap {
            self.buf.pop_front();
        }
        self.seq
    }

    /// 最新的序号（还没记过是 0）
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// 最近 n 行里级别不低于 `min` 的（按时间顺序）
    pub fn last(&self, n: usize, min: log::Level) -> Vec<Line> {
        let mut v: Vec<Line> = self.buf.iter().rev().filter(|l| l.lvl <= min).take(n).cloned().collect();
        v.reverse();
        v
    }

    /// 序号大于 `after`、级别不低于 `min` 的前 `limit` 行
    pub fn since(&self, after: u64, min: log::Level, limit: usize) -> Vec<Line> {
        self.buf.iter().filter(|l| l.seq > after && l.lvl <= min).take(limit).cloned().collect()
    }
}

static RING: Mutex<Ring> = Mutex::new(Ring::new(RING_CAP));

/// 不等锁：拿不到（别的线程正用着，或者就是本线程自己）就算了
fn ring_try() -> Option<MutexGuard<'static, Ring>> {
    match RING.try_lock() {
        Ok(g) => Some(g),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

pub fn level_name(l: log::Level) -> &'static str {
    match l {
        log::Level::Error => "error",
        log::Level::Warn => "warn",
        log::Level::Info => "info",
        _ => "debug",
    }
}

pub fn parse_level(s: &str) -> log::Level {
    match s {
        "error" => log::Level::Error,
        "warn" => log::Level::Warn,
        "info" => log::Level::Info,
        "trace" => log::Level::Trace,
        _ => log::Level::Debug,
    }
}

// ---------------- 全局 logger 的包装层 ----------------

/// 本程序自己的日志进缓冲到哪一级（log::Level 的数值；默认 Debug）。运行时可调
static RING_LEVEL: AtomicU8 = AtomicU8::new(log::Level::Debug as u8);

pub fn set_ring_level(l: log::Level) {
    RING_LEVEL.store(l as u8, Ordering::Relaxed);
    if l as usize > log::max_level() as usize {
        log::set_max_level(l.to_level_filter());
    }
}

fn ours(target: &str) -> bool {
    target == "superdesk" || target.starts_with("superdesk::")
}

/// 这些模块的 debug 日志里有按键、鼠标事件的原文：不进缓冲，更不上传
fn private(target: &str) -> bool {
    target.starts_with("superdesk::input")
}

fn wants(target: &str, level: log::Level) -> bool {
    ours(target) && (level as u8) <= RING_LEVEL.load(Ordering::Relaxed) && !(private(target) && level > log::Level::Info)
}

/// panic 钩子里那条 error 日志不单独触发“出现错误日志”的事故：崩溃记录自己会作为一次事故上传
static IN_PANIC_HOOK: AtomicBool = AtomicBool::new(false);

struct Tee {
    inner: env_logger::Logger,
}

impl log::Log for Tee {
    fn enabled(&self, m: &log::Metadata) -> bool {
        wants(m.target(), m.level()) || self.inner.enabled(m)
    }

    fn log(&self, r: &log::Record) {
        // 第三方库仍按原来的过滤（过得了写文件那一关的才进缓冲），否则 webrtc 的 debug 会把缓冲冲掉
        let to_file = self.inner.matches(r);
        let keep = wants(r.target(), r.level()) || (to_file && !(private(r.target()) && r.level() > log::Level::Info));
        if keep {
            // 先格式化再拿锁：格式化里万一 panic，不会带着锁
            let text = r.args().to_string();
            if IN_PANIC_HOOK.load(Ordering::Relaxed) {
                // panic 钩子里不能死等这把锁：出事的线程自己可能正拿着它
                if let Some(mut g) = ring_try() {
                    g.push(now_ms(), r.level(), r.target(), &text);
                }
            } else {
                lock(&RING).push(now_ms(), r.level(), r.target(), &text);
            }
            if r.level() == log::Level::Error && !IN_PANIC_HOOK.load(Ordering::Relaxed) {
                request_incident("log.error");
            }
        }
        if to_file {
            self.inner.log(r);
        }
    }

    fn flush(&self) {
        self.inner.flush();
    }
}

/// 装成全局 logger。`inner` 是配好过滤、格式、输出位置的 env_logger
pub fn install(inner: env_logger::Logger) {
    let max = inner.filter().max(log::LevelFilter::Debug);
    if log::set_boxed_logger(Box::new(Tee { inner })).is_ok() {
        log::set_max_level(max);
    }
}

/// 最近的警告和错误（给会话诊断的 `log` 事件用，取代原来 status 里那个 40 条的小缓冲）：返回（最新序号，内容）
pub fn problems_since(after: u64) -> (u64, Vec<String>) {
    let g = lock(&RING);
    let mut v = g.since(after, log::Level::Warn, usize::MAX);
    let skip = v.len().saturating_sub(40);
    let lines = v.drain(skip..).map(|l| redact(&format!("{} {} {}", l.lvl, l.tgt, l.m)).chars().take(400).collect()).collect();
    (g.seq(), lines)
}

// ---------------- 脱敏 ----------------

/// 这些词后面跟着 `=` / `:` 的值一律打码
const KEYWORDS: [&str; 15] =
    ["authorization", "credential", "password", "passwd", "secret", "cookie", "token", "pass", "pwd", "key", "密码", "口令", "密钥", "令牌", "验证码"];

fn is_value_end(c: char) -> bool {
    c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | ';' | ')' | '}' | ']' | '，' | '。' | '；' | '）' | '”')
}

/// `token=xxx`、`"pass":"xxx"`、`密码：xxx`、`Authorization: Bearer xxx` → 值换成 ***
fn redact_pairs(s: &str) -> String {
    // 只做 ASCII 小写：字节位置和原文一一对应
    let low = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    'outer: while i < s.len() {
        for kw in KEYWORDS {
            if !low[i..].starts_with(kw) {
                continue;
            }
            let mut j = i + kw.len();
            // 关键词后面：可有引号 / 空格，然后必须是分隔符
            let rest = &s[j..];
            let pre: usize = rest.chars().take_while(|c| matches!(c, '"' | '\'' | ' ')).take(3).map(char::len_utf8).sum();
            j += pre;
            let Some(sep) = s[j..].chars().next().filter(|c| matches!(c, '=' | ':' | '：')) else { continue };
            j += sep.len_utf8();
            j += s[j..].chars().take_while(|c| matches!(c, '"' | '\'' | ' ')).take(3).map(char::len_utf8).sum::<usize>();
            if low[j..].starts_with("bearer ") {
                j += 7;
            } else if low[j..].starts_with("basic ") {
                j += 6;
            }
            let len: usize = s[j..].chars().take_while(|c| !is_value_end(*c)).map(char::len_utf8).sum();
            let val = &s[j..j + len];
            if val.is_empty() || matches!(val, "true" | "false" | "null" | "***") {
                continue;
            }
            out.push_str(&s[i..j]);
            out.push_str("***");
            i = j + len;
            continue 'outer;
        }
        let c = s[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// `scheme://用户:口令@主机` → 口令换成 ***
fn redact_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find("://") {
        let (head, tail) = rest.split_at(p + 3);
        out.push_str(head);
        let end = tail.find(|c: char| c == '/' || c.is_whitespace()).unwrap_or(tail.len());
        let auth = &tail[..end];
        match (auth.rfind('@'), auth.find(':')) {
            (Some(at), Some(colon)) if colon < at => {
                out.push_str(&auth[..=colon]);
                out.push_str("***");
                out.push_str(&auth[at..]);
            }
            _ => out.push_str(auth),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// 24 个字符以上、字母数字混排的一长串（设备私钥、登录令牌、中继口令都长这样）→ 留前 4 个字符。
/// 会话号（UUID）不算：它是对照三端日志用的标识。9 位设备码够不上长度，也不受影响
fn redact_opaque(s: &str) -> String {
    let is_tok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '=');
    let mut out = String::with_capacity(s.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        let secret = run.len() >= 24 && run.bytes().any(|b| b.is_ascii_digit()) && run.bytes().any(|b| b.is_ascii_alphabetic()) && !is_uuid(run);
        if secret {
            out.push_str(&run[..4]);
            out.push_str("…***");
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in s.chars() {
        if is_tok(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// 上传前的脱敏：令牌、密钥、访问密码样式的串打码。设备码不动（它是定位用的标识）
pub fn redact(s: &str) -> String {
    redact_opaque(&redact_userinfo(&redact_pairs(s)))
}

/// JSON 里的所有字符串值都过一遍脱敏；键名本身像密码字段的，值直接打码
pub fn redact_value(v: &mut Value) {
    match v {
        Value::String(s) => *s = redact(s),
        Value::Array(a) => a.iter_mut().for_each(redact_value),
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                let k = k.to_ascii_lowercase();
                if x.is_string() && ["token", "secret", "password", "pass", "credential", "key"].contains(&k.as_str()) {
                    *x = json!("***");
                } else {
                    redact_value(x);
                }
            }
        }
        _ => {}
    }
}

// ---------------- 分块 ----------------

/// 按序列化后的体积分块：每块不超过 `max_bytes`（单条就超了的自己占一块）。空输入给一个空块
pub fn chunk(items: Vec<Value>, max_bytes: usize) -> Vec<Vec<Value>> {
    let mut out: Vec<Vec<Value>> = vec![Vec::new()];
    let mut size = 0;
    for it in items {
        let n = it.to_string().len() + 1;
        if size + n > max_bytes && !out.last().unwrap().is_empty() {
            out.push(Vec::new());
            size = 0;
        }
        size += n;
        out.last_mut().unwrap().push(it);
    }
    out
}

fn line_event(l: &Line) -> Value {
    json!({ "t": l.t, "lvl": level_name(l.lvl), "ev": "log", "d": { "tgt": l.tgt, "m": redact(&l.m) } })
}

fn line_row(l: &Line) -> Value {
    json!({ "t": l.t, "lvl": level_name(l.lvl), "tgt": l.tgt, "m": redact(&l.m) })
}

fn incident_id() -> String {
    let abc = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let tail: String = (0..8).map(|_| abc[rand::random_range(0..abc.len())] as char).collect();
    format!("i-{:x}{tail}", now_ms())
}

// ---------------- 上传状态机 ----------------

struct Uploader {
    /// 这条信令连接的服务器认不认 tele（老服务器不认：什么都不发）
    enabled: bool,
    /// 配置里关掉了上传
    off: bool,
    /// 实时全量时传到哪一级
    level: log::Level,
    live: bool,
    until: u64,
    /// 常开 / 实时上报已经传到的缓冲序号
    cursor: u64,
    last_flush: u64,
    /// 待发的结构化事件（会话摘要等）
    events: VecDeque<Value>,
    /// 待发的环境指纹
    boot: Option<Value>,
    last_incident: u64,
    win_start: u64,
    win_bytes: usize,
    dropped: u64,
}

impl Uploader {
    const fn new() -> Self {
        Uploader {
            enabled: false,
            off: false,
            level: log::Level::Info,
            live: false,
            until: 0,
            cursor: 0,
            last_flush: 0,
            events: VecDeque::new(),
            boot: None,
            last_incident: 0,
            win_start: 0,
            win_bytes: 0,
            dropped: 0,
        }
    }

    /// 服务器的上报要求：`{level, live, until}`（`ok` 应答里的 tele，或中途的 `debug` 消息）
    fn apply(&mut self, cfg: &Value, now: u64) {
        let level = cfg["level"].as_str().unwrap_or("info");
        if level == "off" {
            self.enabled = false;
            return;
        }
        self.level = parse_level(level);
        self.live = cfg["live"] == true;
        if self.live {
            // until 是服务器的时钟。本机时钟不准时它可能已经“过去了”或远在将来：过去了给 30 分钟，最长不超过 24 小时
            let until = cfg["until"].as_u64().unwrap_or(0);
            self.until = if until <= now { now + 30 * 60_000 } else { until.min(now + 24 * 3_600_000) };
            // 马上发第一批，不等满一个周期
            self.last_flush = 0;
        }
    }

    /// 这分钟的额度还放不放得下这么多字节。`must` 的（警告、错误、事故）用硬上限，其余用软上限
    fn admit(&mut self, now: u64, bytes: usize, must: bool) -> bool {
        if now.saturating_sub(self.win_start) >= 60_000 {
            self.win_start = now;
            self.win_bytes = 0;
        }
        if self.win_bytes + bytes > if must { HARD_PER_MIN } else { SOFT_PER_MIN } {
            return false;
        }
        self.win_bytes += bytes;
        true
    }

    fn tele(events: Vec<Value>, boot: Option<Value>, incident: Option<(&str, &str)>) -> String {
        let mut m = json!({ "type": "tele", "events": events });
        if let Some(b) = boot {
            m["boot"] = b;
        }
        if let Some((id, trigger)) = incident {
            m["incident"] = json!({ "id": id, "trigger": trigger });
        }
        m.to_string()
    }

    /// 每秒调一次：返回这一秒要发给服务器的消息。`incident` 是待处理的事故请求（触发原因，触发时刻）
    fn tick(&mut self, now: u64, ring: &Ring, incident: &mut Option<(String, u64)>) -> Vec<String> {
        let mut out = Vec::new();
        if !self.enabled || self.off {
            return out;
        }
        if self.live && now >= self.until {
            self.live = false;
            self.level = log::Level::Info;
        }
        let period = if self.live { LIVE_MS } else { STEADY_MS };
        if self.boot.is_some() || now.saturating_sub(self.last_flush) >= period {
            self.last_flush = now;
            // 缓冲被冲过一圈（或进程内的序号比游标还小）时从头接上
            if self.cursor > ring.seq() {
                self.cursor = 0;
            }
            let (min, limit) = if self.live { (self.level, LIVE_BATCH) } else { (log::Level::Warn, STEADY_BATCH) };
            let lines = ring.since(self.cursor, min, limit);
            self.cursor = if lines.len() < limit { ring.seq() } else { lines.last().map(|l| l.seq).unwrap_or(self.cursor) };
            let mut events: Vec<Value> = lines.iter().map(line_event).collect();
            events.extend(self.events.drain(..));
            let mut boot = self.boot.take();
            if boot.is_some() || !events.is_empty() {
                let important = |e: &Value| matches!(e["lvl"].as_str(), Some("warn" | "error"));
                // 一条消息不能太大（服务器会直接断开连接）：按体积拆成几条，环境指纹跟第一条走
                for part in chunk(events, MSG_BYTES) {
                    let b = boot.take();
                    let mut msg = Self::tele(part.clone(), b.clone(), None);
                    if !self.admit(now, msg.len(), false) {
                        // 超了软上限：debug / info 丢掉，警告和错误（以及环境指纹）在硬上限内照发
                        let before = part.len();
                        let keep: Vec<Value> = part.into_iter().filter(important).collect();
                        self.dropped += (before - keep.len()) as u64;
                        if b.is_none() && keep.is_empty() {
                            continue;
                        }
                        let n = keep.len() as u64;
                        msg = Self::tele(keep, b, None);
                        if !self.admit(now, msg.len(), true) {
                            self.dropped += n;
                            continue;
                        }
                    }
                    out.push(msg);
                }
            }
        }
        // 事故：等 1 秒让紧跟着的几行日志也进缓冲，再整包上传
        if incident.as_ref().is_some_and(|(_, at)| now.saturating_sub(*at) >= 1_000) {
            let (trigger, _) = incident.take().unwrap();
            if self.last_incident == 0 || now.saturating_sub(self.last_incident) >= INCIDENT_GAP_MS {
                let mut events: Vec<Value> = ring.last(INCIDENT_LINES, log::Level::Trace).iter().map(line_event).collect();
                // 太大就从最老的丢起
                let mut size: usize = events.iter().map(|e| e.to_string().len() + 1).sum();
                let mut cut = 0;
                while size > INCIDENT_BYTES && cut < events.len() {
                    size -= events[cut].to_string().len() + 1;
                    cut += 1;
                }
                events.drain(..cut);
                let msg = Self::tele(events, None, Some((&incident_id(), &trigger)));
                if self.admit(now, msg.len(), true) {
                    self.last_incident = now;
                    out.push(msg);
                } else {
                    self.dropped += 1;
                }
            }
        }
        out
    }
}

static UP: Mutex<Uploader> = Mutex::new(Uploader::new());
/// 待处理的事故请求。单独一把锁：logger 里会碰它，不能和 UP 搅在一起
static INCIDENT: Mutex<Option<(String, u64)>> = Mutex::new(None);
/// 有新的崩溃记录文件要传（不等每分钟一次的例行检查）
static CRASH_PENDING: AtomicBool = AtomicBool::new(false);
/// 上次退出的情况（被控端启动时判定）：boot 里带一句，非正常退出还要补传日志尾部
static PREV_EXIT: Mutex<Option<Value>> = Mutex::new(None);
static PREV_KIND: Mutex<String> = Mutex::new(String::new());

/// 请求上传一次事故（60 秒内最多一次；已有待处理的就不覆盖）
pub fn request_incident(trigger: &str) {
    let mut g = lock(&INCIDENT);
    if g.is_none() {
        *g = Some((trigger.to_string(), now_ms()));
    }
}

/// 记一条结构化事件，随下一批上传。`sid` 是远控会话号
pub fn event(lvl: &str, ev: &str, mut d: Value, sid: Option<&str>) {
    redact_value(&mut d);
    let mut v = json!({ "t": now_ms(), "lvl": lvl, "ev": ev, "d": d });
    if let Some(s) = sid {
        v["sid"] = json!(s);
    }
    let mut up = lock(&UP);
    if up.off {
        return;
    }
    if up.events.len() >= EVENTS_CAP {
        up.events.pop_front();
    }
    up.events.push_back(v);
}

/// 注册成功（收到 `ok`）：`tele` 是应答里的上报要求。老服务器的应答里没有它——那就整条通道不启用，
/// 一个字节都不多发
pub fn on_online(tele: &Value, no_telemetry: bool) {
    let mut up = lock(&UP);
    up.off = no_telemetry;
    up.enabled = !no_telemetry && tele.is_object();
    up.live = false;
    up.level = log::Level::Info;
    if up.enabled {
        up.apply(tele, now_ms());
    }
    if up.off {
        up.events.clear();
    }
    // 别的进程（界面、服务）留下的崩溃记录也趁上线传掉
    CRASH_PENDING.store(true, Ordering::Relaxed);
}

pub fn on_offline() {
    let mut up = lock(&UP);
    up.enabled = false;
    up.boot = None;
}

/// 这条连接上传不上传（老服务器、配置里关了都是 false）
pub fn uploading() -> bool {
    let up = lock(&UP);
    up.enabled && !up.off
}

/// 环境指纹准备好了，随下一批发出去
pub fn set_boot(v: Value) {
    let mut up = lock(&UP);
    if up.enabled {
        up.boot = Some(v);
    }
}

/// 服务器中途远程调级：`{type:"debug", level, live, until}`
pub fn set_remote(cfg: &Value) {
    if cfg["level"] == "trace" {
        set_ring_level(log::Level::Trace);
    }
    let mut up = lock(&UP);
    if up.enabled {
        up.apply(cfg, now_ms());
    }
}

static TICKS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 信令循环每秒调一次（只在已上线时）：返回要发给服务器的消息
pub fn tick() -> Vec<String> {
    let now = now_ms();
    let n = TICKS.fetch_add(1, Ordering::Relaxed);
    let (mut out, dropped) = {
        let mut up = lock(&UP);
        if !up.enabled || up.off {
            return Vec::new();
        }
        // 换了一分钟：上一分钟丢过东西的话记一笔（只记一次，这行警告自己也会被传上去）
        let dropped = if now.saturating_sub(up.win_start) >= 60_000 { std::mem::take(&mut up.dropped) } else { 0 };
        let mut inc = lock(&INCIDENT);
        let ring = lock(&RING);
        (up.tick(now, &ring, &mut inc), dropped)
    };
    if dropped > 0 {
        log::warn!("诊断上报超出每分钟限额，丢弃了 {dropped} 条");
    }
    // 上次非正常退出：补传当时的日志尾部
    if let Some(prev) = lock(&PREV_EXIT).take() {
        if let Some(msg) = prev_exit_message(&prev) {
            out.push(msg);
        }
        let _ = std::fs::remove_file(dir().join("last-exit.json"));
    }
    // 崩溃记录：有新的马上传，另外每分钟看一眼别的进程有没有留下
    if CRASH_PENDING.swap(false, Ordering::Relaxed) || n % 60 == 59 {
        for (path, crash) in crash_files() {
            out.push(crash_message(&crash));
            let _ = std::fs::remove_file(path);
        }
    }
    out
}

/// 应答服务器的拉日志请求 `{type:"logs", rid, n, level, which}`：按 `logs-data` 分块回传
pub fn logs_reply(req: &Value, no_telemetry: bool) -> Vec<String> {
    let rid = req["rid"].clone();
    if no_telemetry {
        return vec![json!({ "type": "logs-data", "rid": rid, "seq": 0, "last": true, "lines": [], "error": "这台设备关闭了诊断上报" }).to_string()];
    }
    let n = (req["n"].as_u64().unwrap_or(500) as usize).clamp(1, RING_CAP);
    let min = parse_level(req["level"].as_str().unwrap_or("debug"));
    let rows: Vec<Value> = match req["which"].as_str().unwrap_or("agent") {
        "agent" | "" => lock(&RING).last(n, min).iter().map(line_row).collect(),
        // 别的进程（服务、界面、安装……）的日志只在文件里：取文件尾部，没有时间和级别
        which if ["service", "setup", "ui", "tunnels", "overlay"].contains(&which) => {
            let text = read_tail(&log_path_of(&format!("{which}.log")), 256 * 1024);
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(n)..].iter().map(|l| json!({ "t": 0, "lvl": "info", "tgt": which, "m": redact(l) })).collect()
        }
        _ => Vec::new(),
    };
    let chunks = chunk(rows, CHUNK_BYTES);
    let total = chunks.len();
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, lines)| json!({ "type": "logs-data", "rid": rid, "seq": i, "last": i + 1 == total, "lines": lines }).to_string())
        .collect()
}

// ---------------- 日志文件 ----------------

static ROLE: OnceLock<String> = OnceLock::new();

/// 这个进程是干什么的（日志文件名去掉 .log：agent / ui / service / setup……）
pub fn set_role(file_name: &str) {
    let _ = ROLE.set(file_name.trim_end_matches(".log").to_string());
}

fn role() -> &'static str {
    ROLE.get().map(String::as_str).unwrap_or("agent")
}

/// 崩溃记录、运行标记放的地方：配置文件所在目录
fn dir() -> PathBuf {
    crate::config::path().parent().map(Path::to_path_buf).unwrap_or_default()
}

/// 某个日志文件在哪：Windows 在配置目录，macOS 在 ~/Library/Logs/SuperDesk
pub fn log_path_of(file_name: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        return home.join("Library/Logs/SuperDesk").join(file_name);
    }
    dir().join(file_name)
}

/// 这个进程的日志要不要自己写文件、写到哪。None = 写标准错误（原来的行为）。
/// - Windows 正式版没有控制台：都写文件。
/// - macOS：被控端的标准错误由登录自启项接到 agent.log，不用管；界面是从访达 / 程序坞启动的，
///   标准错误没人接，自己写 ui.log（从终端里启动时仍打在终端上）。
pub fn log_file(file_name: &str) -> Option<PathBuf> {
    #[cfg(all(windows, not(debug_assertions)))]
    return Some(log_path_of(file_name));
    #[cfg(target_os = "macos")]
    {
        use std::io::IsTerminal;
        if file_name == "ui.log" && !std::io::stderr().is_terminal() {
            return Some(log_path_of(file_name));
        }
    }
    #[allow(unreachable_code)]
    {
        let _ = file_name;
        None
    }
}

/// 日志文件单个上限（超了把它改名成 .1，只留这一个旧的）
pub const LOG_MAX: u64 = 8 * 1024 * 1024;

/// 追加写、按大小轮转的日志文件
pub struct RotatingFile {
    path: PathBuf,
    file: Option<std::fs::File>,
    size: u64,
    max: u64,
    /// 轮转失败（别的进程占着文件）时，写到这么大再试
    retry_at: u64,
}

impl RotatingFile {
    pub fn open(path: PathBuf, max: u64) -> std::io::Result<Self> {
        if let Some(p) = path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(RotatingFile { path, file: Some(file), size, max, retry_at: 0 })
    }

    fn old_path(&self) -> PathBuf {
        let mut s = self.path.clone().into_os_string();
        s.push(".1");
        PathBuf::from(s)
    }

    fn rotate(&mut self) {
        // 先关掉自己手里的句柄，Windows 上才改得了名
        self.file = None;
        let old = self.old_path();
        let _ = std::fs::remove_file(&old);
        let renamed = std::fs::rename(&self.path, &old).is_ok();
        self.file = std::fs::OpenOptions::new().create(true).append(true).open(&self.path).ok();
        self.size = self.file.as_ref().and_then(|f| f.metadata().ok()).map(|m| m.len()).unwrap_or(0);
        self.retry_at = if renamed { 0 } else { self.size + self.max / 8 };
    }
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.size + buf.len() as u64 > self.max && self.size >= self.retry_at && self.size > 0 {
            self.rotate();
        }
        let Some(f) = self.file.as_mut() else { return Ok(buf.len()) };
        let n = f.write(buf)?;
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.flush(),
            None => Ok(()),
        }
    }
}

/// 文件最后 `bytes` 字节（从整行开始），按有损 UTF-8 读成文本。读不到给空串
pub fn read_tail(path: &Path, bytes: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(bytes);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.take(bytes).read_to_end(&mut buf);
    // 从中间切进去的那半行不要
    let skip = if start > 0 { buf.iter().position(|b| *b == b'\n').map(|p| p + 1).unwrap_or(0) } else { 0 };
    String::from_utf8_lossy(&buf[skip..]).into_owned()
}

/// 文件超过 `max` 就只留最后 `keep` 字节。原地截断再写回（不换文件）：
/// macOS 上 agent.log 是登录自启项替我们打开的，以追加方式写，截短后新日志接在后面
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn trim_log(path: &Path, max: u64, keep: u64) -> bool {
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len <= max {
        return false;
    }
    let tail = read_tail(path, keep);
    let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(path) else { return false };
    f.set_len(0).is_ok() && f.write_all(tail.as_bytes()).is_ok()
}

// ---------------- 崩溃记录与运行标记 ----------------

fn crash_path() -> PathBuf {
    let name = if role() == "agent" { "last-crash.json".to_string() } else { format!("last-crash-{}.json", role()) };
    dir().join(name)
}

/// panic 钩子里调：同步写一份崩溃记录（版本、时间、消息、缓冲最后 200 行）。
/// 进程没死的话下一秒就传走；死了的话下次启动传
pub fn write_crash(msg: &str, thread: &str, backtrace: &str) {
    let lines: Vec<Value> = ring_try().map(|g| g.last(200, log::Level::Trace)).unwrap_or_default().iter().map(line_row).collect();
    let bt: String = backtrace.chars().take(6000).collect();
    let v = json!({
        "ver": crate::update::VERSION, "t": now_ms(), "role": role(), "pid": std::process::id(),
        "msg": redact(msg), "thread": thread, "bt": bt, "lines": lines,
    });
    let p = crash_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, v.to_string());
    CRASH_PENDING.store(true, Ordering::Relaxed);
}

/// 装 panic 钩子：带线程名和调用栈记日志，并落一份崩溃记录
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("未命名").to_string();
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        let msg = info.to_string();
        IN_PANIC_HOOK.store(true, Ordering::Relaxed);
        log::error!("程序内部错误（线程 {thread}）：{msg}\n{bt}");
        write_crash(&msg, &thread, &bt);
        IN_PANIC_HOOK.store(false, Ordering::Relaxed);
        prev(info);
    }));
}

/// 配置目录下所有的崩溃记录（自己的和别的进程留下的）
fn crash_files() -> Vec<(PathBuf, Value)> {
    let Ok(rd) = std::fs::read_dir(dir()) else { return Vec::new() };
    rd.flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.starts_with("last-crash") && n.ends_with(".json")
        })
        .filter_map(|e| {
            let v: Value = serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()?;
            Some((e.path(), v))
        })
        .collect()
}

/// 把若干行日志事件凑成一次事故消息（超过体积上限从最老的丢起）
fn incident_message(head: Value, mut lines: Vec<Value>, trigger: &str) -> String {
    let mut size: usize = lines.iter().map(|e| e.to_string().len() + 1).sum();
    let mut cut = 0;
    while size > INCIDENT_BYTES && cut < lines.len() {
        size -= lines[cut].to_string().len() + 1;
        cut += 1;
    }
    lines.drain(..cut);
    let mut events = vec![head];
    events.extend(lines);
    Uploader::tele(events, None, Some((&incident_id(), trigger)))
}

fn crash_message(c: &Value) -> String {
    let head = json!({ "t": c["t"], "lvl": "error", "ev": "crash", "d": {
        "ver": c["ver"], "role": c["role"], "pid": c["pid"], "msg": c["msg"], "thread": c["thread"], "bt": c["bt"],
    } });
    let lines = c["lines"]
        .as_array()
        .map(|a| a.iter().map(|l| json!({ "t": l["t"], "lvl": l["lvl"], "ev": "log", "d": { "tgt": l["tgt"], "m": l["m"] } })).collect())
        .unwrap_or_default();
    incident_message(head, lines, "crash")
}

/// 上次非正常退出（没有崩溃记录、运行标记却还在：原生崩溃或被杀）：带上当时日志的最后 16KB
fn prev_exit_message(prev: &Value) -> Option<String> {
    if prev["kind"] != "unclean" {
        return None;
    }
    let now = now_ms();
    let head = json!({ "t": now, "lvl": "warn", "ev": "unclean-exit", "d": {
        "ver": prev["ver"], "pid": prev["pid"], "started": prev["started"], "code": prev["code"], "at": prev["at"],
    } });
    let lines = prev["tail"].as_str().unwrap_or_default().lines().map(|l| json!({ "t": now, "lvl": "info", "ev": "log", "d": { "tgt": "prev", "m": l } })).collect();
    Some(incident_message(head, lines, "unclean-exit"))
}

/// 原生崩溃现场文件名（只有 Windows 写）
const NATIVE_CRASH: &str = "native-crash.txt";

/// Windows 原生崩溃（访问冲突等，不是 panic）的现场记录：装一个“未处理异常”过滤器，进程要被系统结束前
/// 记下异常码、出错的模块+偏移、访问的地址，再顺着栈往回走二十来层，每层也记成“模块+偏移”。
/// 下次启动随 unclean-exit 一起上报（字段 at），就能分清是我们自己的代码、显卡驱动还是系统组件崩的。
/// 进程这时已经坏了：不分配内存、不拿锁（堆或锁可能正被崩溃的线程占着），只用栈上的缓冲区和预先算好的路径直接写文件
#[cfg(windows)]
mod native_crash {
    use std::fmt::Write as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HMODULE};
    use windows::Win32::Storage::FileSystem::{CreateFileW, WriteFile, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ};
    use windows::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS};
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };

    static PATH: OnceLock<Vec<u16>> = OnceLock::new();
    static ENTERED: AtomicBool = AtomicBool::new(false);

    /// 栈上的定长文本缓冲区，写满了就截断
    struct Buf {
        b: [u8; 4096],
        n: usize,
    }
    impl std::fmt::Write for Buf {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let mut k = s.len().min(self.b.len() - self.n);
            while !s.is_char_boundary(k) {
                k -= 1;
            }
            self.b[self.n..self.n + k].copy_from_slice(&s.as_bytes()[..k]);
            self.n += k;
            Ok(())
        }
    }

    pub fn install(path: &std::path::Path) {
        use std::os::windows::ffi::OsStrExt;
        let _ = PATH.set(path.as_os_str().encode_wide().chain([0]).collect());
        unsafe { SetUnhandledExceptionFilter(Some(filter)) };
    }

    /// 把缓冲区内容整个写进现场文件（覆盖）。每补一段就写一次：往回走栈时万一再出错，前面记下的也留住了
    unsafe fn save(b: &Buf) {
        let Some(p) = PATH.get() else { return };
        // 0x4000_0000 = GENERIC_WRITE
        if let Ok(h) = CreateFileW(PCWSTR(p.as_ptr()), 0x4000_0000, FILE_SHARE_READ, None, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, None) {
            let _ = WriteFile(h, Some(&b.b[..b.n]), None, None);
            let _ = CloseHandle(h);
        }
    }

    /// 地址写成“模块名+偏移”，找不到所属模块就写原地址
    unsafe fn put_addr(b: &mut Buf, addr: usize) {
        let mut h = HMODULE::default();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if addr != 0 && GetModuleHandleExW(flags, PCWSTR(addr as *const u16), &mut h).is_ok() {
            let mut name = [0u16; 260];
            let n = (GetModuleFileNameW(Some(h), &mut name) as usize).min(name.len());
            let s = &name[..n];
            let start = s.iter().rposition(|&c| c == b'\\' as u16).map_or(0, |i| i + 1);
            for c in char::decode_utf16(s[start..].iter().copied()) {
                let _ = b.write_char(c.unwrap_or('?'));
            }
            let _ = write!(b, "+{:#x}", addr.wrapping_sub(h.0 as usize));
        } else {
            let _ = write!(b, "{addr:#x}");
        }
    }

    unsafe extern "system" fn filter(p: *const EXCEPTION_POINTERS) -> i32 {
        // 只记第一次：过滤器自己再出错时不要套娃
        if ENTERED.swap(true, Ordering::SeqCst) || p.is_null() || (*p).ExceptionRecord.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let mut b = Buf { b: [0; 4096], n: 0 };
        let rec = &*(*p).ExceptionRecord;
        let code = rec.ExceptionCode.0 as u32;
        let _ = write!(b, "{code:#x} 在 ");
        put_addr(&mut b, rec.ExceptionAddress as usize);
        if code == 0xC000_0005 && rec.NumberParameters >= 2 {
            let op = match rec.ExceptionInformation[0] {
                0 => "读",
                1 => "写",
                8 => "执行",
                _ => "访问",
            };
            let _ = write!(b, "（{op} {:#x}）", rec.ExceptionInformation[1]);
        }
        let _ = write!(b, " 线程 {}", windows::Win32::System::Threading::GetCurrentThreadId());
        save(&b);
        #[cfg(target_arch = "x86_64")]
        if !(*p).ContextRecord.is_null() {
            use windows::Win32::System::Diagnostics::Debug::{RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER};
            let mut ctx = *(*p).ContextRecord;
            let _ = b.write_str("\n调用栈：");
            for _ in 0..24 {
                let pc = ctx.Rip;
                let mut base = 0u64;
                let f = RtlLookupFunctionEntry(pc, &mut base, None);
                if f.is_null() {
                    // 叶函数或没有展开信息（比如跳到了空指针）：栈顶就是返回地址
                    if ctx.Rsp == 0 || ctx.Rsp % 8 != 0 {
                        break;
                    }
                    ctx.Rip = *(ctx.Rsp as *const u64);
                    ctx.Rsp += 8;
                } else {
                    let mut hd = std::ptr::null_mut();
                    let mut est = 0u64;
                    RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, pc, f, &mut ctx, &mut hd, &mut est, None);
                }
                if ctx.Rip == 0 {
                    break;
                }
                let _ = b.write_str(" ← ");
                put_addr(&mut b, ctx.Rip as usize);
                save(&b);
            }
        }
        EXCEPTION_CONTINUE_SEARCH
    }
}

/// 上次是怎么退出的：panic / unclean（原生崩溃或被杀）/ reboot（系统重启）/ clean
pub fn last_exit() -> String {
    lock(&PREV_KIND).clone()
}

fn marker_path() -> PathBuf {
    dir().join("agent.running")
}

/// 被控端主动、正常地要退出了（升级后重启等）：拿掉运行标记，下次启动不算非正常退出。
/// 界面 / 服务在主动停掉被控端之前也调它
pub fn clear_run_marker() {
    let _ = std::fs::remove_file(marker_path());
}

/// Windows 服务发现工作进程自己退出了：记下退出码，新的工作进程启动时读走
#[cfg(windows)]
pub fn note_worker_exit(code: u32) {
    let _ = std::fs::write(dir().join("worker-exit.json"), json!({ "code": format!("{code:#x}"), "t": now_ms() }).to_string());
}

/// Windows 服务主动停掉工作进程（活动会话换了、服务停止）：记下原因，新的工作进程启动时报上来。
/// 远控会话中途断开、被控端“正常退出”时，靠它分清是谁停的
#[cfg(windows)]
pub fn note_worker_stop(why: &str) {
    let _ = std::fs::write(dir().join("worker-stop.json"), json!({ "why": why, "t": now_ms() }).to_string());
}

/// 系统是什么时候开机的（毫秒时间戳）。取不到给 None
fn boot_time_ms() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let mut tv = libc::timeval { tv_sec: 0, tv_usec: 0 };
        let mut len = std::mem::size_of::<libc::timeval>();
        let r = unsafe { libc::sysctlbyname(c"kern.boottime".as_ptr(), &mut tv as *mut _ as *mut libc::c_void, &mut len, std::ptr::null_mut(), 0) };
        if r == 0 && tv.tv_sec > 0 {
            return Some(tv.tv_sec as u64 * 1000 + tv.tv_usec as u64 / 1000);
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetTickCount64() -> u64;
        }
        return Some(now_ms().saturating_sub(unsafe { GetTickCount64() }));
    }
    #[allow(unreachable_code)]
    None
}

/// 被控端启动（拿到单实例锁之后）调一次：判定上次是怎么退出的，写下这次的运行标记。
/// 标记文件在正常退出时删掉；启动时它还在，说明上次是原生崩溃、被杀或者断电
pub fn agent_started() {
    let d = dir();
    let _ = std::fs::create_dir_all(&d);
    let read = |p: PathBuf| std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let mut prev: Option<Value> = None;
    if d.join("last-crash.json").exists() {
        // 崩溃记录本身由 tick() 里的例行检查上传，这里只记一句“上次是 panic”
        prev = Some(json!({ "kind": "panic" }));
    } else if let Some(m) = read(marker_path()) {
        // 标记是系统这次开机之前写的：机器重启过（关机、断电），不算程序的问题
        let rebooted = match (boot_time_ms(), m["t"].as_u64()) {
            (Some(boot), Some(t)) => t + 5_000 < boot,
            _ => false,
        };
        // Windows 上由服务记下工作进程的退出码
        let code = read(d.join("worker-exit.json")).map(|v| v["code"].clone()).unwrap_or(Value::Null);
        // 原生崩溃时异常过滤器记下的现场（出错的模块+偏移、调用栈），见 native_crash
        let at = std::fs::read(d.join(NATIVE_CRASH)).ok().map(|b| Value::from(String::from_utf8_lossy(&b).to_string())).unwrap_or(Value::Null);
        prev = Some(if rebooted {
            json!({ "kind": "reboot" })
        } else {
            json!({ "kind": "unclean", "ver": m["ver"], "pid": m["pid"], "started": m["t"], "code": code, "at": at,
                    "tail": redact(&read_tail(&log_path_of("agent.log"), 16 * 1024)) })
        });
    }
    if let Some(v) = read(d.join("worker-stop.json")) {
        let ago = now_ms().saturating_sub(v["t"].as_u64().unwrap_or(0)) / 1000;
        log::warn!("上一个工作进程是服务主动停掉的（{} 秒前）：{}", ago, v["why"].as_str().unwrap_or("?"));
    }
    let _ = std::fs::remove_file(d.join("worker-stop.json"));
    let _ = std::fs::remove_file(d.join("worker-exit.json"));
    let _ = std::fs::remove_file(d.join(NATIVE_CRASH));
    #[cfg(windows)]
    native_crash::install(&d.join(NATIVE_CRASH));
    // 还没来得及传就又重启了：留在 last-exit.json 里，这次接着传
    let keep = d.join("last-exit.json");
    match &prev {
        Some(p) => {
            let _ = std::fs::write(&keep, p.to_string());
        }
        None => prev = read(keep),
    }
    let kind = prev.as_ref().and_then(|p| p["kind"].as_str()).unwrap_or("clean").to_string();
    if kind != "clean" {
        log::warn!("上次退出不正常：{kind}");
    }
    *lock(&PREV_KIND) = kind;
    *lock(&PREV_EXIT) = prev;
    let _ = std::fs::write(marker_path(), json!({ "pid": std::process::id(), "t": now_ms(), "ver": crate::update::VERSION }).to_string());
    #[cfg(target_os = "macos")]
    {
        // agent.log 没有轮转（文件是登录自启项打开的）：太大了就只留尾部
        if trim_log(&log_path_of("agent.log"), 16 * 1024 * 1024, 4 * 1024 * 1024) {
            log::info!("日志文件超过 16MB，已截短");
        }
        mac_signals::install(&marker_path());
    }
}

/// macOS 上被控端是被登录自启项用信号停掉的（注销、关机、卸载）：收到就删运行标记，再按原样退出。
/// 信号处理函数里只用了允许在那里调用的系统调用（unlink / signal / raise）
#[cfg(target_os = "macos")]
mod mac_signals {
    use std::ffi::CString;
    use std::sync::OnceLock;

    static MARKER: OnceLock<CString> = OnceLock::new();

    extern "C" fn on_signal(sig: libc::c_int) {
        unsafe {
            if let Some(p) = MARKER.get() {
                libc::unlink(p.as_ptr());
            }
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }

    pub fn install(marker: &std::path::Path) {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = CString::new(marker.as_os_str().as_bytes()) else { return };
        if MARKER.set(c).is_err() {
            return;
        }
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        unsafe {
            for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                libc::signal(sig, handler);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Level::*;

    fn ring_with(n: u64) -> Ring {
        let mut r = Ring::new(RING_CAP);
        for i in 1..=n {
            r.push(i, if i % 10 == 0 { Warn } else { Debug }, "superdesk::t", &format!("第 {i} 行"));
        }
        r
    }

    #[test]
    fn ring_wraps_and_keeps_order() {
        let r = ring_with(2500);
        assert_eq!(r.seq(), 2500);
        assert_eq!(r.buf.len(), RING_CAP);
        assert_eq!(r.buf.front().unwrap().seq, 501);
        let last = r.last(3, Trace);
        assert_eq!(last.iter().map(|l| l.seq).collect::<Vec<_>>(), vec![2498, 2499, 2500]);
        // 只要警告：最近 2 条是 2490、2500
        assert_eq!(r.last(2, Warn).iter().map(|l| l.seq).collect::<Vec<_>>(), vec![2490, 2500]);
    }

    #[test]
    fn ring_since_filters_and_limits() {
        let r = ring_with(100);
        let v = r.since(95, Trace, 100);
        assert_eq!(v.len(), 5);
        assert_eq!(v[0].seq, 96);
        let w = r.since(0, Warn, 3);
        assert_eq!(w.iter().map(|l| l.seq).collect::<Vec<_>>(), vec![10, 20, 30]);
        assert!(r.since(100, Trace, 10).is_empty());
    }

    #[test]
    fn ring_truncates_long_lines() {
        let mut r = Ring::new(4);
        r.push(1, Info, "superdesk", &"长".repeat(5000));
        let m = &r.buf[0].m;
        assert_eq!(m.chars().count(), LINE_MAX + 1);
        assert!(m.ends_with('…'));
        r.push(2, Info, "superdesk", "短的不动");
        assert_eq!(r.buf[1].m, "短的不动");
    }

    #[test]
    fn filter_keeps_own_debug_drops_keystrokes() {
        assert!(wants("superdesk::session", Debug));
        assert!(wants("superdesk", Info));
        assert!(!wants("webrtc::ice", Debug));
        assert!(!wants("superdesk::session", Trace));
        // 输入模块的 debug 里是按键原文：不进缓冲；它的警告照常进
        assert!(!wants("superdesk::input", Debug));
        assert!(wants("superdesk::input", Warn));
    }

    #[test]
    fn redact_key_value_pairs() {
        assert_eq!(redact("GET /ws?token=abc123&x=1"), "GET /ws?token=***&x=1");
        assert_eq!(redact("sd_token=zzz pass=hunter2"), "sd_token=*** pass=***");
        assert_eq!(redact(r#"{"secret":"s3cr3t","id":"123456789"}"#), r#"{"secret":"***","id":"123456789"}"#);
        assert_eq!(redact("访问密码：1234，设备码 123456789"), "访问密码：***，设备码 123456789");
        assert_eq!(redact("验证码: 8842"), "验证码: ***");
        assert_eq!(redact("Authorization: Bearer abc.def"), "Authorization: Bearer ***");
        assert_eq!(redact("Key = abc"), "Key = ***");
    }

    #[test]
    fn redact_leaves_ordinary_text() {
        for s in [
            "已上线，设备码 123456789，ICE 服务器 2 个",
            "接入密钥错误",
            "关键帧 keyframe 已发送",
            "连接信令服务器 ws://192.168.1.10:8765/ws",
            "新会话 3f2b8c1e-9a4d-4c1b-8f6e-0123456789ab",
            "pass=true",
            "写一帧（1234 字节）用了 60 毫秒",
        ] {
            assert_eq!(redact(s), s, "{s}");
        }
    }

    #[test]
    fn redact_opaque_and_userinfo() {
        // 设备私钥那样的 32 位串
        assert_eq!(redact("私钥 Zm9vYmFyMTIzNDU2Nzg5MGFiY2RlZmdo 已保存"), "私钥 Zm9v…*** 已保存");
        // 纯字母、纯数字的长串不算
        assert_eq!(redact("abcdefghijklmnopqrstuvwxyzabcd"), "abcdefghijklmnopqrstuvwxyzabcd");
        assert_eq!(redact("123456789012345678901234567890"), "123456789012345678901234567890");
        assert_eq!(redact("代理 http://user:p4ss@10.0.0.1:8080/x"), "代理 http://user:***@10.0.0.1:8080/x");
        assert_eq!(redact("turn:1.2.3.4:3478?transport=udp"), "turn:1.2.3.4:3478?transport=udp");
    }

    #[test]
    fn redact_json_values() {
        let mut v = json!({ "server": "ws://h:1/ws?token=abc", "pass": "x", "n": 3, "list": ["secret=1"], "key": 5 });
        redact_value(&mut v);
        assert_eq!(v, json!({ "server": "ws://h:1/ws?token=***", "pass": "***", "n": 3, "list": ["secret=***"], "key": 5 }));
    }

    #[test]
    fn chunk_respects_size() {
        let items: Vec<Value> = (0..100).map(|i| json!({ "m": "x".repeat(1000), "i": i })).collect();
        let chunks = chunk(items, 10_000);
        assert!(chunks.len() > 5);
        assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), 100);
        for c in &chunks {
            assert!(serde_json::to_string(c).unwrap().len() <= 10_000 + 2);
        }
        // 顺序不变
        let flat: Vec<i64> = chunks.iter().flatten().map(|v| v["i"].as_i64().unwrap()).collect();
        assert_eq!(flat, (0..100).collect::<Vec<_>>());
        // 空输入也有一块（应答里要有一条 last:true）；单条超限自己占一块
        assert_eq!(chunk(Vec::new(), 100), vec![Vec::<Value>::new()]);
        assert_eq!(chunk(vec![json!("x".repeat(500)), json!(1)], 100).len(), 2);
    }

    fn parse(msgs: &[String]) -> Vec<Value> {
        msgs.iter().map(|m| serde_json::from_str(m).unwrap()).collect()
    }

    #[test]
    fn uploader_silent_until_enabled() {
        let mut up = Uploader::new();
        let r = ring_with(50);
        let mut inc = Some(("log.error".to_string(), 0));
        assert!(up.tick(10_000, &r, &mut inc).is_empty());
        assert!(inc.is_some());
    }

    #[test]
    fn uploader_steady_sends_only_warnings() {
        let mut up = Uploader::new();
        up.enabled = true;
        let r = ring_with(50);
        let out = parse(&up.tick(10_000, &r, &mut None));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["type"], "tele");
        let ev = out[0]["events"].as_array().unwrap();
        assert_eq!(ev.len(), 5);
        assert!(ev.iter().all(|e| e["lvl"] == "warn" && e["ev"] == "log" && e["d"]["tgt"] == "superdesk::t"));
        // 没到 5 秒、也没有新东西：不发
        assert!(up.tick(11_000, &r, &mut None).is_empty());
        assert!(up.tick(16_000, &r, &mut None).is_empty());
    }

    #[test]
    fn uploader_live_sends_everything_then_expires() {
        let mut up = Uploader::new();
        up.enabled = true;
        let mut r = ring_with(20);
        up.apply(&json!({ "level": "debug", "live": true, "until": 20_000 }), 10_000);
        let out = parse(&up.tick(10_000, &r, &mut None));
        assert_eq!(out[0]["events"].as_array().unwrap().len(), 20);
        // 到期后回到只传警告
        r.push(30_000, Debug, "superdesk::t", "细节");
        r.push(30_001, Warn, "superdesk::t", "警告");
        let out = parse(&up.tick(30_002, &r, &mut None));
        let ev = out[0]["events"].as_array().unwrap();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0]["d"]["m"], "警告");
        assert!(!up.live);
    }

    #[test]
    fn uploader_live_until_in_past_gets_grace() {
        let mut up = Uploader::new();
        up.enabled = true;
        up.apply(&json!({ "level": "debug", "live": true, "until": 5 }), 1_000_000);
        assert_eq!(up.until, 1_000_000 + 30 * 60_000);
        up.apply(&json!({ "level": "off" }), 1_000_000);
        assert!(!up.enabled);
    }

    #[test]
    fn uploader_boot_and_events_ride_along() {
        let mut up = Uploader::new();
        up.enabled = true;
        up.last_flush = 9_500;
        up.boot = Some(json!({ "os": "macOS 15.2" }));
        up.events.push_back(json!({ "t": 1, "lvl": "info", "ev": "sess.begin", "d": {}, "sid": "s1" }));
        let out = parse(&up.tick(10_000, &Ring::new(8), &mut None));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["boot"]["os"], "macOS 15.2");
        assert_eq!(out[0]["events"][0]["sid"], "s1");
        assert!(up.boot.is_none() && up.events.is_empty());
    }

    #[test]
    fn uploader_incident_packs_ring_and_rate_limits() {
        let mut up = Uploader::new();
        up.enabled = true;
        up.last_flush = 100_000;
        let r = ring_with(1000);
        // 刚触发不到 1 秒：先等等
        let mut inc = Some(("log.error".to_string(), 100_000));
        assert!(up.tick(100_500, &r, &mut inc).is_empty());
        let out = parse(&up.tick(101_000, &r, &mut inc));
        assert!(inc.is_none());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["incident"]["trigger"], "log.error");
        assert!(out[0]["incident"]["id"].as_str().unwrap().starts_with("i-"));
        let ev = out[0]["events"].as_array().unwrap();
        assert_eq!(ev.len(), INCIDENT_LINES);
        assert_eq!(ev.last().unwrap()["d"]["m"], "第 1000 行");
        // 60 秒内再来一次：不传
        let mut inc = Some(("panic".to_string(), 110_000));
        up.last_flush = 111_000;
        assert!(up.tick(111_500, &r, &mut inc).is_empty());
        assert!(inc.is_none());
        // 过了 60 秒可以再传
        let mut inc = Some(("sess.error".to_string(), 170_000));
        up.last_flush = 171_000;
        assert_eq!(up.tick(171_500, &r, &mut inc).len(), 1);
    }

    #[test]
    fn uploader_incident_capped_in_bytes() {
        let mut up = Uploader::new();
        up.enabled = true;
        up.last_flush = 100_000;
        let mut r = Ring::new(RING_CAP);
        for i in 0..400 {
            r.push(i, Info, "superdesk::t", &"字".repeat(1500));
        }
        let mut inc = Some(("log.error".to_string(), 100_000));
        let out = up.tick(101_500, &r, &mut inc);
        assert_eq!(out.len(), 1);
        assert!(out[0].len() < 256 * 1024, "{}", out[0].len());
    }

    #[test]
    fn uploader_throttles_per_minute() {
        let mut up = Uploader::new();
        up.enabled = true;
        up.apply(&json!({ "level": "debug", "live": true, "until": 10_000_000 }), 1_000);
        let mut r = Ring::new(RING_CAP);
        let mut now = 1_000;
        let (mut sent, mut last) = (0, Vec::new());
        // 不到一分钟里灌 28 批、每批约 100KB（远超限额）
        for _ in 0..28 {
            for _ in 0..100 {
                r.push(now, Debug, "superdesk::t", &"x".repeat(900));
            }
            r.push(now, Warn, "superdesk::t", "要紧的");
            now += 2_000;
            last = up.tick(now, &r, &mut None);
            sent += last.iter().map(String::len).sum::<usize>();
        }
        // 前两批完整发出去了，之后只剩警告
        assert!(sent > 150_000 && sent <= HARD_PER_MIN, "{sent}");
        assert!(up.dropped > 2000, "{}", up.dropped);
        let ev = parse(&last)[0]["events"].as_array().unwrap().clone();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0]["d"]["m"], "要紧的");
        // 下一分钟额度恢复
        now += 61_000;
        r.push(now, Debug, "superdesk::t", "新的一分钟");
        let out = parse(&up.tick(now, &r, &mut None));
        assert_eq!(out[0]["events"][0]["d"]["m"], "新的一分钟");
    }

    #[test]
    fn uploader_splits_big_batches() {
        let mut up = Uploader::new();
        up.enabled = true;
        let mut r = Ring::new(RING_CAP);
        for i in 0..100 {
            r.push(i, Warn, "superdesk::t", &"警".repeat(1000));
        }
        let out = up.tick(10_000, &r, &mut None);
        assert!(out.len() >= 2);
        assert!(out.iter().all(|m| m.len() < 200_000));
        assert_eq!(parse(&out).iter().map(|m| m["events"].as_array().unwrap().len()).sum::<usize>(), 100);
    }

    #[test]
    fn logs_rows_chunk_under_64k() {
        let rows: Vec<Value> = (0..2000u64).map(|i| line_row(&Line { seq: i, t: i, lvl: Info, tgt: "superdesk::t".into(), m: "日志".repeat(100) })).collect();
        let chunks = chunk(rows, CHUNK_BYTES);
        assert!(chunks.len() > 1);
        for (i, lines) in chunks.iter().enumerate() {
            let msg = json!({ "type": "logs-data", "rid": "r-123456", "seq": i, "last": false, "lines": lines }).to_string();
            assert!(msg.len() <= 64 * 1024, "{}", msg.len());
        }
    }

    #[test]
    fn rotating_file_rotates_and_keeps_one_old() {
        let d = std::env::temp_dir().join(format!("sd-flight-test-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("t.log");
        let mut f = RotatingFile::open(p.clone(), 1000).unwrap();
        for i in 0..50 {
            f.write_all(format!("{i:03} {}\n", "x".repeat(95)).as_bytes()).unwrap();
        }
        let cur = std::fs::read_to_string(&p).unwrap();
        let old = std::fs::read_to_string(d.join("t.log.1")).unwrap();
        assert!(cur.len() <= 1000 && old.len() <= 1000);
        assert!(cur.ends_with(&format!("049 {}\n", "x".repeat(95))));
        // 旧文件紧接在当前文件前面
        let first_cur: u32 = cur[..3].parse().unwrap();
        let last_old: u32 = old.lines().last().unwrap()[..3].parse().unwrap();
        assert_eq!(last_old + 1, first_cur);
        // 尾部读取从整行开始
        let tail = read_tail(&p, 250);
        assert!(tail.lines().all(|l| l.len() == 99));
        assert_eq!(tail.lines().count(), 2);
        // 截短：只留尾部
        assert!(!trim_log(&p, 10_000, 300));
        assert!(trim_log(&p, 500, 300));
        let kept = std::fs::read_to_string(&p).unwrap();
        assert_eq!(kept.lines().count(), 2);
        assert!(kept.ends_with(&format!("049 {}\n", "x".repeat(95))));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 真的装成全局 logger 走一遍：本程序的 debug 进缓冲、第三方的 debug 和按键日志不进、错误触发事故、拉日志能取到
    #[test]
    fn tee_feeds_ring_end_to_end() {
        let mut b = env_logger::Builder::new();
        b.parse_filters("info,webrtc=warn").target(env_logger::Target::Pipe(Box::new(std::io::sink())));
        install(b.build());
        log::debug!(target: "superdesk::teetest", "细节 token=abcdef");
        log::debug!(target: "webrtc::teetest", "第三方的细节");
        log::warn!(target: "webrtc::teetest", "第三方的警告");
        log::debug!(target: "superdesk::input", "输入事件 teetest-key");
        log::error!(target: "superdesk::teetest", "出错了");
        let all: Vec<Line> = lock(&RING).last(RING_CAP, Trace).into_iter().filter(|l| l.tgt.ends_with("teetest") || l.m.contains("teetest")).collect();
        let texts: Vec<&str> = all.iter().map(|l| l.m.as_str()).collect();
        assert_eq!(texts, vec!["细节 token=abcdef", "第三方的警告", "出错了"]);
        assert!(all[0].t > 1_600_000_000_000 && all[0].seq < all[2].seq);
        assert_eq!(lock(&INCIDENT).take().map(|i| i.0).as_deref(), Some("log.error"));
        // 会话诊断用的“最近的警告和错误”
        let (seq, probs) = problems_since(0);
        assert!(seq >= all[2].seq);
        assert!(probs.iter().any(|p| p == "ERROR superdesk::teetest 出错了"));
        // 拉日志：上传的是脱敏后的
        let out = parse(&logs_reply(&json!({ "rid": "r1", "n": 2000, "level": "debug", "which": "agent" }), false));
        assert_eq!(out.last().unwrap()["last"], true);
        assert_eq!(out[0]["seq"], 0);
        let rows: Vec<&Value> = out.iter().flat_map(|m| m["lines"].as_array().unwrap()).collect();
        assert!(rows.iter().any(|r| r["m"] == "细节 token=***" && r["lvl"] == "debug" && r["tgt"] == "superdesk::teetest"));
        assert!(!rows.iter().any(|r| r["m"].as_str().unwrap().contains("abcdef")));
        // 只要警告以上
        let out = parse(&logs_reply(&json!({ "rid": "r2", "n": 5, "level": "warn" }), false));
        assert!(out[0]["lines"].as_array().unwrap().iter().all(|r| r["lvl"] == "warn" || r["lvl"] == "error"));
        // 配置里关了上传：空应答，免得服务器干等
        let out = parse(&logs_reply(&json!({ "rid": "r3" }), true));
        assert_eq!((out.len(), out[0]["last"] == true, out[0]["lines"].as_array().unwrap().len()), (1, true, 0));
    }

    #[test]
    fn crash_and_exit_messages() {
        let c = json!({ "ver": "0.1.0", "t": 5, "role": "ui", "pid": 1, "msg": "boom", "thread": "main", "bt": "0: x",
                        "lines": [{ "t": 1, "lvl": "info", "tgt": "superdesk", "m": "a" }, { "t": 2, "lvl": "error", "tgt": "superdesk", "m": "b" }] });
        let m: Value = serde_json::from_str(&crash_message(&c)).unwrap();
        assert_eq!(m["incident"]["trigger"], "crash");
        assert_eq!(m["events"][0]["ev"], "crash");
        assert_eq!(m["events"][0]["d"]["msg"], "boom");
        assert_eq!(m["events"][2]["d"]["m"], "b");
        assert!(prev_exit_message(&json!({ "kind": "reboot" })).is_none());
        let m: Value = serde_json::from_str(&prev_exit_message(&json!({ "kind": "unclean", "ver": "0.1.0", "pid": 7, "started": 3, "tail": "x\ny" })).unwrap()).unwrap();
        assert_eq!(m["incident"]["trigger"], "unclean-exit");
        assert_eq!(m["events"][0]["ev"], "unclean-exit");
        assert_eq!(m["events"].as_array().unwrap().len(), 3);
    }
}
