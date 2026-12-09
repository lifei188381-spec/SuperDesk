//! 远控用虚拟屏时摘掉物理屏（Windows，设置项 `blank_physical`，默认关）。
//!
//! 会话在看虚拟屏时，本机的物理屏还接在桌面上、照常显示远端在做的事。开了这个设置，就把物理屏从桌面里摘掉
//! （显示器收不到信号自己待机），桌面只剩虚拟屏：远端只看到、只操作虚拟屏，本机屏幕上什么都不露。
//!
//! 摘：全部满足才摘
//! - 设置开着；所有带画面的会话都在用虚拟屏（有一个在看物理屏就不摘），且虚拟屏没被无线副屏占着；
//! - 虚拟屏接在桌面上、读得到当前分辨率、视频循环在它上面已经持续出帧 3 秒以上，并且从上次启停虚拟屏 / 摘接算起稳定了 5 秒；
//! - 物理屏确实接着（睡着被系统当成拔掉的不算）；不是远程桌面（RDP）会话；
//! - 15 秒内本机没人动过键鼠；这一轮远控里本机没人“抢回来”过；上次没摘成的话 30 秒后再试。
//!
//! 接回：
//! - 会话全部结束；设置被关掉；有会话不在用虚拟屏了；虚拟屏被无线副屏占了；
//! - 本机有人动了键鼠（这一轮远控剩下的时间都不再摘，全部会话结束后才重新算；接回失败每秒重试）；
//! - 虚拟屏没了（掉了、被停用）；
//! - 任何要停用 / 重启虚拟屏的地方（`backend::virt_off`、`win::set_enabled(false)`）先接回再动虚拟屏，
//!   接不回就不拆虚拟屏，绝不让桌面上一块屏都没有。
//! - 其余原因接回失败按 1、2、4…最多 30 秒退避重试。
//!
//! 摘着的时候所有改显示设置的调用都不写系统的显示配置库（见 win::reg_flag），“只有虚拟屏”不会被存下来。
//!
//! 崩溃后恢复：摘之前把完整的显示配置（QDC_ALL_PATHS）拍下来写进标记文件
//! （`%ProgramData%\SuperDesk\display-detached.json`），接回成功才删。接回时先照快照恢复，再退到配置库，
//! 成功后把当前配置存一次进配置库。被控端启动时（`recover_on_start`）见到标记就先接回；接不回留着标记，每 5 秒再试。
//! 进程在远程桌面（RDP）会话里时看不到本机的显示器，只留着标记不动作。
//! 物理屏不见了、但显示配置里也没有“接着却没上桌面”的物理屏（睡眠、被拔掉）：不是我们能接回的，连续 10 次后放弃并清掉标记。
//!
//! “本机有人动键鼠”：会话期间装低级键鼠钩子，按 LLMHF_INJECTED / LLKHF_INJECTED 区分本机的人和程序注入的；
//! 钩子跟着当前的输入桌面走（锁屏、UAC 时重装）。钩子装不上时退回比较系统的最近输入时刻和远程注入时刻（见 note_remote_input）。
//! 摘 / 接回后 3 秒内不判本机输入（显示配置变化时系统自己会挪指针）。
use super::win;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 物理屏现在是不是被我们摘掉了
static DETACHED: AtomicBool = AtomicBool::new(false);
/// 这一轮远控里本机有人动过键鼠：不再摘，直到会话全部结束
static HOLD: AtomicBool = AtomicBool::new(false);
/// 最近一次远程注入键鼠的时刻（GetTickCount 毫秒）：钩子用不了时的退路
static REMOTE_TICK: AtomicU32 = AtomicU32::new(0);
/// 钩子看到的最近一次本机（非注入）键鼠的时刻
static LOCAL_TICK: AtomicU32 = AtomicU32::new(0);
/// 钩子现在装在当前的输入桌面上
static HOOK_LIVE: AtomicBool = AtomicBool::new(false);
/// 要不要装钩子（有会话、设置开着时才装：低级钩子会给全系统的键鼠加一道处理）
static HOOK_WANT: AtomicBool = AtomicBool::new(false);
/// 虚拟屏启停 / 摘 / 接回的代次：变了“虚拟屏稳定 5 秒”重新计时
static GEN: AtomicU32 = AtomicU32::new(0);
/// virt_off 因为物理屏接不回来没拆虚拟屏：接回后补拆
static PENDING_OFF: AtomicBool = AtomicBool::new(false);
/// 物理屏不见了、显示配置里也没有能接回的物理屏的连续次数
static GONE: AtomicU32 = AtomicU32::new(0);
/// 摘 / 接回互斥（最里层的锁：拿着它时不再去拿 STATE）
static OP: Mutex<()> = Mutex::new(());
/// 摘 / 接回之后这段时间里不判本机输入
static QUIET_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

pub fn note_remote_input() {
    REMOTE_TICK.store(win::tick_now(), SeqCst);
}

pub fn detached() -> bool {
    DETACHED.load(SeqCst)
}

/// 虚拟屏启停了（win::set_enabled 调）
pub fn bump_gen() {
    GEN.fetch_add(1, SeqCst);
}

/// virt_off 没拆成虚拟屏（物理屏接不回来）：记下，接回后补拆
pub fn set_pending_off() {
    PENDING_OFF.store(true, SeqCst);
}

fn quiet() {
    *QUIET_UNTIL.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + Duration::from_secs(3));
    bump_gen();
}

fn marker() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into())).join("SuperDesk").join("display-detached.json")
}

fn read_snapshot() -> Option<serde_json::Value> {
    std::fs::read(marker()).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).map(|v| v["snap"].clone()).filter(|s| !s.is_null())
}

fn clear() {
    DETACHED.store(false, SeqCst);
    GONE.store(0, SeqCst);
    let _ = std::fs::remove_file(marker());
}

/// 把摘掉的物理屏接回来（没摘就什么都不做）。返回物理屏现在是不是接着（false = 接不回来，
/// 这时虚拟屏是唯一的屏，调用方不许拆它）。接不回来时标记留着，监视线程会再试
pub fn release(why: &str) -> bool {
    let _g = OP.lock().unwrap_or_else(|e| e.into_inner());
    if !DETACHED.load(SeqCst) {
        return true;
    }
    if win::in_rdp() {
        log::warn!("要接回物理屏（{why}），但被控端现在在远程桌面（RDP）会话里，看不到本机的显示器：先留着标记");
        return false;
    }
    let snap = read_snapshot();
    match win::reattach_physical(snap.as_ref()) {
        Ok(()) => {
            clear();
            quiet();
            log::info!("已接回物理屏（{why}）");
            true
        }
        Err(e) => {
            // 显示配置里也没有接着却没上桌面的物理屏：多半是显示器睡眠或被拔掉，不是我们摘着的。连续 10 次就放弃
            if win::detached_physical_targets() == 0 {
                let n = GONE.fetch_add(1, SeqCst) + 1;
                if n >= 10 {
                    clear();
                    log::warn!("物理屏连续 {n} 次接不回来，显示配置里也没有能接回的物理屏（睡眠或被拔掉），不再当成是我们摘的：{e}");
                    // 物理屏不在桌面上了，返回“接着”会让调用方拆掉唯一的虚拟屏：照实说没接着
                    return win::has_physical();
                }
            } else {
                GONE.store(0, SeqCst);
            }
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
    // 先拍下完整的显示配置并落盘再摘：摘到一半进程没了，下次启动也知道要接回、照什么接回
    let snap = win::ccd_snapshot()?;
    let m = marker();
    if let Some(d) = m.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    std::fs::write(&m, serde_json::json!({ "at": crate::flight::now_ms(), "pid": std::process::id(), "snap": snap }).to_string())
        .map_err(|e| format!("写不了标记文件 {}：{e}，不摘物理屏", m.display()))?;
    let r = win::detach_physical();
    quiet();
    match r {
        Ok(n) => {
            DETACHED.store(true, SeqCst);
            Ok(n)
        }
        Err(e) => {
            // detach_physical 失败时自己已经按配置库恢复过；物理屏在了就删标记，
            // 还有接着却没上桌面的物理屏就当成摘着（之后按快照接回），否则（睡眠 / 拔掉）也删标记
            if win::has_physical() || win::detached_physical_targets() == 0 {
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
    if !m.exists() || DETACHED.load(SeqCst) {
        return;
    }
    if win::in_rdp() {
        // 远程桌面会话里看不到本机显示器，判断不了，也接不回来：留着标记，回到本机会话后再说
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

// ---------------- 本机键鼠：低级钩子 ----------------

unsafe extern "system" fn ll_kb(code: i32, wp: windows::Win32::Foundation::WPARAM, lp: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, KBDLLHOOKSTRUCT, LLKHF_INJECTED};
    if code >= 0 && (*(lp.0 as *const KBDLLHOOKSTRUCT)).flags.0 & LLKHF_INJECTED.0 == 0 {
        LOCAL_TICK.store(win::tick_now(), SeqCst);
    }
    CallNextHookEx(None, code, wp, lp)
}

unsafe extern "system" fn ll_mouse(code: i32, wp: windows::Win32::Foundation::WPARAM, lp: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, LLMHF_INJECTED, MSLLHOOKSTRUCT};
    if code >= 0 && (*(lp.0 as *const MSLLHOOKSTRUCT)).flags & LLMHF_INJECTED == 0 {
        LOCAL_TICK.store(win::tick_now(), SeqCst);
    }
    CallNextHookEx(None, code, wp, lp)
}

/// 钩子线程：HOOK_WANT 时在当前的输入桌面上装键鼠钩子，输入桌面换了（锁屏 / UAC）就卸了跟过去重装。
/// 低级钩子靠本线程的消息循环运转，所以一直泵消息，不能长时间阻塞
fn spawn_hook() {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, MSG, PM_REMOVE,
        QS_ALLINPUT, WH_KEYBOARD_LL, WH_MOUSE_LL,
    };
    std::thread::Builder::new()
        .name("vd-blank-hook".into())
        .spawn(|| {
            let mut hooks: Vec<HHOOK> = Vec::new();
            let mut desk: Option<String> = None;
            let mut said = false;
            let mut check_at = Instant::now();
            loop {
                if check_at.elapsed() >= Duration::from_millis(500) {
                    check_at = Instant::now();
                    let want = HOOK_WANT.load(SeqCst);
                    let now = crate::winutil::input_desktop_name();
                    if !hooks.is_empty() && (!want || now != desk) {
                        for h in hooks.drain(..) {
                            unsafe {
                                let _ = UnhookWindowsHookEx(h);
                            }
                        }
                    }
                    if want && hooks.is_empty() && now.is_some() && crate::winutil::attach_input_desktop() {
                        unsafe {
                            let inst = GetModuleHandleW(None).ok().map(|m| windows::Win32::Foundation::HINSTANCE(m.0));
                            match (SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_kb), inst, 0), SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse), inst, 0)) {
                                (Ok(k), Ok(m)) => {
                                    hooks = vec![k, m];
                                    desk = now.clone();
                                    said = false;
                                }
                                (k, m) => {
                                    for h in [k.ok(), m.ok()].into_iter().flatten() {
                                        let _ = UnhookWindowsHookEx(h);
                                    }
                                    if !said {
                                        log::warn!("装本机键鼠钩子失败（输入桌面 {:?}），改按系统的最近输入时刻判断本机有没有人", now);
                                        said = true;
                                    }
                                }
                            }
                        }
                    }
                    HOOK_LIVE.store(!hooks.is_empty() && now == desk, SeqCst);
                }
                unsafe {
                    let _ = MsgWaitForMultipleObjects(None, false, 200, QS_ALLINPUT);
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        })
        .ok();
}

// ---------------- 监视线程 ----------------

/// 监视线程看到的会话情况
pub struct View {
    pub sessions: u32,
    /// 所有带画面的会话都在用虚拟屏，且虚拟屏没被无线副屏占着
    pub on_virt: bool,
    /// 虚拟屏上视频循环已经持续出帧 3 秒以上、最近 2 秒内还在出
    pub frames_ok: bool,
}

/// 被控端启动时调一次：每秒看一次该不该摘 / 接回。`view` 取会话情况；`locked` 在拿着 STATE 时执行摘；
/// `finish_off` 在接回之后补拆之前没拆成的虚拟屏（拿 STATE）
pub fn spawn_watch(view: fn() -> View, locked: fn(&mut dyn FnMut(&View)), finish_off: fn()) {
    spawn_hook();
    std::thread::Builder::new()
        .name("vd-blank".into())
        .spawn(move || {
            recover_on_start();
            let mut prev_li = win::last_input_tick();
            let mut prev_local = LOCAL_TICK.load(SeqCst);
            let mut last_local: Option<Instant> = None;
            let mut vdd_since: Option<Instant> = None;
            let mut last_gen = GEN.load(SeqCst);
            let mut retry_at: Option<Instant> = None;
            // 接回失败的退避
            let (mut rel_fail, mut rel_at) = (0u32, None::<Instant>);
            let mut said_skip = String::new();
            let mut tick = 0u32;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                tick += 1;
                // 本机键鼠：钩子在当前输入桌面上就按钩子；不在就比最近输入和最近一次远程注入（晚 400 毫秒以上才算本机的人）
                let li = win::last_input_tick();
                let lt = LOCAL_TICK.load(SeqCst);
                let mut local_now = if HOOK_LIVE.load(SeqCst) {
                    lt != prev_local
                } else {
                    li != prev_li && li.wrapping_sub(REMOTE_TICK.load(SeqCst)) as i32 > 400
                };
                prev_li = li;
                prev_local = lt;
                if QUIET_UNTIL.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| Instant::now() < t) {
                    local_now = false;
                }
                if local_now {
                    last_local = Some(Instant::now());
                }
                let g = GEN.load(SeqCst);
                if g != last_gen {
                    last_gen = g;
                    vdd_since = None;
                }
                let v = view();
                let enabled = v.sessions > 0 && crate::config::read().blank_physical;
                HOOK_WANT.store(enabled || DETACHED.load(SeqCst), SeqCst);
                if DETACHED.load(SeqCst) {
                    if local_now && v.sessions > 0 && !HOLD.swap(true, SeqCst) {
                        log::info!("本机有人动了键鼠，接回物理屏，这一轮远控不再摘");
                    }
                    let why = if v.sessions == 0 {
                        Some("远控全部结束")
                    } else if HOLD.load(SeqCst) {
                        Some("本机有人动了键鼠")
                    } else if !win::active() {
                        Some("虚拟屏没了")
                    } else if !enabled {
                        Some("设置关了")
                    } else if !v.on_virt {
                        Some("有会话不在用虚拟屏")
                    } else {
                        None
                    };
                    // 本机有人时每秒都试；其余原因失败了按 1、2、4…最多 30 秒退避
                    let due = HOLD.load(SeqCst) || rel_at.is_none_or(|t| Instant::now() >= t);
                    if let (Some(why), true) = (why, due) {
                        if release(why) {
                            rel_fail = 0;
                            rel_at = None;
                        } else {
                            rel_fail += 1;
                            rel_at = Some(Instant::now() + Duration::from_secs((1u64 << rel_fail.min(5)).min(30)));
                        }
                    }
                    if !DETACHED.load(SeqCst) && v.sessions == 0 {
                        HOLD.store(false, SeqCst);
                    }
                    if !DETACHED.load(SeqCst) && PENDING_OFF.swap(false, SeqCst) {
                        finish_off();
                    }
                    continue;
                }
                rel_fail = 0;
                rel_at = None;
                if v.sessions == 0 {
                    HOLD.store(false, SeqCst);
                    vdd_since = None;
                    retry_at = None;
                    said_skip.clear();
                    if tick % 5 == 0 && marker().exists() {
                        // 启动时没接回来的（比如当时在远程桌面会话里），隔一会儿再试
                        recover_on_start();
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
                } else if !v.frames_ok {
                    "虚拟屏上还没有持续出画面"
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
                    if v2.sessions > 0 && v2.on_virt && v2.frames_ok && win::active() && !HOLD.load(SeqCst) && GEN.load(SeqCst) == last_gen {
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
