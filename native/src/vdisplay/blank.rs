//! 远控用虚拟屏时摘掉物理屏（Windows，设置项 `blank_physical`，默认关）。
//!
//! 会话在看虚拟屏时，本机的物理屏还接在桌面上、照常显示远端在做的事。开了这个设置，就把物理屏从桌面里摘掉
//! （显示器收不到信号自己待机），桌面只剩虚拟屏：远端只看到、只操作虚拟屏，本机屏幕上什么都不露。
//!
//! 摘：全部满足才摘（见 `want_detach`）
//! - 设置开着；有带画面的会话，且至少一个会话正用着虚拟屏（跟随 / 只用虚拟屏 / 自定义分辨率落到了虚拟屏上）；
//!   虚拟屏没被无线副屏占着（副屏本来就是要扩展本机桌面）；
//! - 虚拟屏接在桌面上、读得到当前分辨率，并且已经连续 5 秒这样（刚建好、刚重启的屏先等它稳定）；
//! - 物理屏确实接着（睡着被系统当成拔掉的不算）；不是远程桌面（RDP）会话；
//! - 15 秒内本机没人动过键鼠；这一轮远控里本机没人“抢回来”过；上次没摘成的话 30 秒后再试。
//!
//! 接回：
//! - 会话全部结束；设置被关掉；会话都不用虚拟屏了；虚拟屏被无线副屏占了；
//! - 本机有人动了键鼠（这一轮远控剩下的时间都不再摘，全部会话结束后才重新算）；
//! - 虚拟屏没了（掉了、被停用）；
//! - 任何要停用 / 重启虚拟屏的地方（`backend::virt_off`、`win::set_enabled(false)`）先接回再动虚拟屏，
//!   绝不让桌面上一块屏都没有。
//!
//! 崩溃后恢复：摘之前先把标记文件（配置目录下的 `display-detached.json`）写到磁盘，接回成功才删。
//! 被控端启动时（`recover_on_start`）见到标记就先接回；接不回来留着标记，监视线程每 5 秒再试。
//! 摘的时候不写系统的显示配置库，重启电脑 / 重新登录时系统本来就按配置库把物理屏接回来，标记只是再核对一遍。
//!
//! “本机有人动键鼠”的判断：系统的最近输入时刻（GetLastInputInfo）把远程注入的也算进去，
//! 所以远控注入键鼠时记一下时刻（`note_remote_input`），最近输入比最近一次注入晚 400 毫秒以上才算本机的人。
use super::win;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 物理屏现在是不是被我们摘掉了
static DETACHED: AtomicBool = AtomicBool::new(false);
/// 这一轮远控里本机有人动过键鼠：不再摘，直到会话全部结束
static HOLD: AtomicBool = AtomicBool::new(false);
/// 最近一次远程注入键鼠的时刻（GetTickCount 毫秒）
static REMOTE_TICK: AtomicU32 = AtomicU32::new(0);
/// 摘 / 接回互斥（最里层的锁：拿着它时不再去拿 STATE）
static OP: Mutex<()> = Mutex::new(());

pub fn note_remote_input() {
    REMOTE_TICK.store(win::tick_now(), SeqCst);
}

pub fn detached() -> bool {
    DETACHED.load(SeqCst)
}

fn marker() -> std::path::PathBuf {
    crate::config::path().with_file_name("display-detached.json")
}

/// 把摘掉的物理屏接回来（没摘就什么都不做）。返回物理屏现在是不是接着（false = 接不回来，
/// 这时虚拟屏是唯一的屏，调用方不许拆它）。接不回来时标记留着，监视线程会再试
pub fn release(why: &str) -> bool {
    let _g = OP.lock().unwrap_or_else(|e| e.into_inner());
    if !DETACHED.load(SeqCst) {
        return true;
    }
    match win::reattach_physical() {
        Ok(()) => {
            DETACHED.store(false, SeqCst);
            let _ = std::fs::remove_file(marker());
            log::info!("已接回物理屏（{why}）");
            true
        }
        Err(e) => {
            log::warn!("接回物理屏失败（{why}）：{e}");
            false
        }
    }
}

/// 摘掉物理屏。调用方已经确认过条件（并拿着 STATE，会话不会在这期间结束）
fn engage() -> Result<usize, String> {
    let _g = OP.lock().unwrap_or_else(|e| e.into_inner());
    if DETACHED.load(SeqCst) {
        return Ok(0);
    }
    // 先落盘再摘：摘到一半进程没了，下次启动也知道要接回
    let m = marker();
    std::fs::write(&m, serde_json::json!({ "at": crate::flight::now_ms(), "pid": std::process::id() }).to_string())
        .map_err(|e| format!("写不了标记文件 {}：{e}，不摘物理屏", m.display()))?;
    match win::detach_physical() {
        Ok(n) => {
            DETACHED.store(true, SeqCst);
            Ok(n)
        }
        Err(e) => {
            // detach_physical 失败时自己已经按配置库恢复过；确认物理屏在了再删标记
            if win::has_physical() {
                let _ = std::fs::remove_file(&m);
            } else {
                DETACHED.store(true, SeqCst);
            }
            Err(e)
        }
    }
}

/// 被控端启动时：上次摘了物理屏没接回来（崩溃、被强杀、升级重启），先接回
pub fn recover_on_start() {
    let m = marker();
    if !m.exists() {
        return;
    }
    if win::has_physical() {
        // 重启过电脑 / 重新登录过：系统已经按配置库接回来了
        let _ = std::fs::remove_file(&m);
        log::info!("上次摘掉的物理屏已经接着（系统已恢复），清掉标记");
        return;
    }
    log::warn!("发现上次摘掉物理屏后没接回来（被控端异常退出），先接回");
    DETACHED.store(true, SeqCst);
    let _ = release("被控端启动时恢复");
}

/// 监视线程看到的会话情况
pub struct View {
    pub sessions: u32,
    /// 至少一个会话正用着虚拟屏，且虚拟屏没被无线副屏占着
    pub on_virt: bool,
}

/// 被控端启动时调一次：每秒看一次该不该摘 / 接回。`view` 取会话情况；`locked` 在拿着 STATE 时执行摘
pub fn spawn_watch(view: fn() -> View, locked: fn(&mut dyn FnMut(&View))) {
    std::thread::Builder::new()
        .name("vd-blank".into())
        .spawn(move || {
            recover_on_start();
            let mut prev_li = win::last_input_tick();
            let mut last_local: Option<Instant> = None;
            let mut vdd_since: Option<Instant> = None;
            let mut retry_at: Option<Instant> = None;
            let mut said_skip = String::new();
            let mut tick = 0u32;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                tick += 1;
                // 本机键鼠：最近输入比最近一次远程注入晚 400 毫秒以上才算本机的人
                let li = win::last_input_tick();
                let mut local_now = false;
                if li != prev_li {
                    prev_li = li;
                    if li.wrapping_sub(REMOTE_TICK.load(SeqCst)) as i32 > 400 {
                        local_now = true;
                        last_local = Some(Instant::now());
                    }
                }
                let v = view();
                if v.sessions == 0 {
                    HOLD.store(false, SeqCst);
                    vdd_since = None;
                    retry_at = None;
                    said_skip.clear();
                    if DETACHED.load(SeqCst) {
                        let _ = release("远控全部结束");
                    } else if tick % 5 == 0 && marker().exists() {
                        // 启动时没接回来的，隔一会儿再试
                        recover_on_start();
                    }
                    continue;
                }
                let enabled = crate::config::read().blank_physical;
                if DETACHED.load(SeqCst) {
                    if local_now {
                        HOLD.store(true, SeqCst);
                        let _ = release("本机有人动了键鼠，这一轮远控不再摘");
                    } else if !win::active() {
                        let _ = release("虚拟屏没了");
                    } else if !enabled {
                        let _ = release("设置关了");
                    } else if !v.on_virt {
                        let _ = release("会话不再用虚拟屏");
                    }
                    continue;
                }
                if !enabled || HOLD.load(SeqCst) || !v.on_virt || !win::active() || win::vdd_size().is_none() {
                    vdd_since = None;
                    continue;
                }
                let since = *vdd_since.get_or_insert_with(Instant::now);
                if since.elapsed() < Duration::from_secs(5) || retry_at.is_some_and(|t| Instant::now() < t) {
                    continue;
                }
                let skip = if last_local.is_some_and(|t| t.elapsed() < Duration::from_secs(15)) {
                    "本机 15 秒内有人动过键鼠"
                } else if !win::has_physical() {
                    "没有接着的物理屏（可能在睡眠）"
                } else if win::in_rdp() {
                    "现在是远程桌面（RDP）会话"
                } else {
                    ""
                };
                if !skip.is_empty() {
                    if said_skip != skip {
                        log::info!("远控在用虚拟屏，先不摘物理屏：{skip}");
                        said_skip = skip.to_string();
                    }
                    continue;
                }
                // 拿着 STATE 再核对一次再摘：摘的这几秒里会话不会结束、虚拟屏不会被拆
                let mut res: Option<Result<usize, String>> = None;
                locked(&mut |v2: &View| {
                    if v2.sessions > 0 && v2.on_virt && win::active() && !HOLD.load(SeqCst) {
                        res = Some(engage());
                    }
                });
                match res {
                    Some(Ok(n)) => {
                        said_skip.clear();
                        log::info!("远控在用虚拟屏，已摘掉 {n} 块物理屏（本机屏幕熄掉，只留虚拟屏 {:?}）", win::vdd_size());
                    }
                    Some(Err(e)) => {
                        log::warn!("摘物理屏没成功，30 秒后再试：{e}");
                        retry_at = Some(Instant::now() + Duration::from_secs(30));
                    }
                    None => {}
                }
            }
        })
        .ok();
}
