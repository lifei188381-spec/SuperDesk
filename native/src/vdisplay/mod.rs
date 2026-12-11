//! 虚拟屏 + 分辨率跟随。
//!
//! - 虚拟屏：没接显示器（或用户手动开启、或控制端要求“只用虚拟屏”）时给被控端造一块屏。
//!   macOS 用系统私有接口 CGVirtualDisplay：是一块独立的扩展屏，原来的桌面不动，会话的采集和键鼠切到它上面
//!   （见 dedicated_display_for）；Windows 用开源的 MttVDD 驱动（Windows 7 不支持）：没接显示器时虚拟屏当主屏，
//!   接着真显示器时不动主屏，会话同样点名切到虚拟屏上；切分辨率点名改虚拟屏这一块。
//! - 无线副屏（控制端带 extend）：macOS 每个会话各建一块扩展屏；Windows 驱动只报一台显示器，
//!   同一时间只给一个副屏会话用（见 WIN_EXT），摆到主屏指定的一侧。
//! - 2 倍高清：macOS 系统自带 HiDPI；Windows 没有，高分屏的控制端（手机、平板、Retina）来时按 2 倍像素建虚拟屏，
//!   再把虚拟屏的缩放调到 200%（见 win::vdd_set_scale），效果一样；调不了的机器退回 1 倍的老办法（字够大、但不够清楚）。
//! - 分辨率跟随：控制端上报视口（CSS 尺寸 × 设备像素比），被控端算出目标分辨率；
//!   有虚拟屏时直接按目标设，只有物理屏时在已有模式里挑最接近的（请求带 virt 时不碰物理屏，直接报错）。
//! - 会话全部结束后恢复原分辨率、移除虚拟屏。
pub mod fit;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(all(windows, not(feature = "win7")))]
mod win;
#[cfg(all(windows, not(feature = "win7")))]
mod blank;

use fit::{FitReq, Target};

/// 这块显示器是不是我们建的虚拟屏（macOS 的独立扩展屏；Windows 的虚拟屏是当主屏用的，看 vd.on）
pub fn is_virtual(id: &str) -> bool {
    #[cfg(target_os = "macos")]
    return id.parse::<u32>().is_ok_and(mac::is_ours);
    #[allow(unreachable_code)]
    {
        let _ = id;
        false
    }
}

/// 按会话键查这个会话该看的虚拟屏编号：会话的采集和键鼠要切到它上面。
/// 先找它自己的那块（无线副屏每个会话各用各的）；没有就用公用的那块
/// （没接显示器时开会话自动建的、用户手动开的，键是 "_default"）。
/// Windows 的虚拟屏一般做成主屏，不需要切，返回 None；没当上主屏时返回它的设备名
pub fn dedicated_display_for(key: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    return mac::active_id_for(key).or_else(|| mac::active_id_for(DEFAULT_KEY)).map(|id| id.to_string());
    // Windows：虚拟屏开着却没当上主屏（系统不让挪主屏）、而这个会话正用着虚拟屏时，点名切到它那一块
    #[cfg(all(windows, not(feature = "win7")))]
    {
        if LASTS.lock().unwrap().iter().any(|p| p.0 == key) {
            // 物理屏被摘掉时虚拟屏成了唯一的屏（也就是主屏）：仍然点名它，接回物理屏后会话不用重新切
            return win::vdd_secondary().or_else(|| if blank::detached() { win::vdd_name() } else { None });
        }
        return None;
    }
    #[allow(unreachable_code)]
    {
        let _ = key;
        None
    }
}

/// 本机现在开着的虚拟屏是哪一块（显示器列表里标“虚拟屏”用，不管是哪个会话开的）。
/// Windows：被控端异常退出重启后，不记得之前建过虚拟屏，按会话找不到它，标签上就成了普通的“显示器 2”，
/// 旁边还多出一个“虚拟屏 ×”
pub fn active_virtual_display() -> Option<String> {
    #[cfg(all(windows, not(feature = "win7")))]
    return win::vdd_secondary();
    #[allow(unreachable_code)]
    None
}

/// 留着备用的那块虚拟屏（macOS：会话结束时不拆、等下一个会话接手的那块），没有就是 None
pub fn spare_display() -> Option<String> {
    #[cfg(target_os = "macos")]
    return mac::parked_id().map(|id| id.to_string());
    #[allow(unreachable_code)]
    None
}

/// 控制端手动拆掉备用的虚拟屏（备用逻辑照旧：不点就一直留着，等下一个会话接手或本机有人解锁时拆）
pub fn remove_spare() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if !mac::has_parked() {
            return Err("没有备用的虚拟屏".into());
        }
        mac::unpark("控制端手动拆除");
        return Ok(());
    }
    #[allow(unreachable_code)]
    Err("这台设备没有备用的虚拟屏".into())
}

/// 现在接着的虚拟屏是哪一块，不管它是不是主屏（给屏幕列表打“虚拟屏”标记用）。
/// `active_virtual_display` 只在它不是主屏时才有值（那是给“点名切过去”用的）；没接真显示器的服务器上虚拟屏就是主屏，
/// 用那个来打标记就漏了：它显示成“显示器 1”，旁边还多出一个认不出是谁的“虚拟屏 ×”
pub fn virtual_display_name() -> Option<String> {
    #[cfg(all(windows, not(feature = "win7")))]
    return win::vdd_name();
    #[allow(unreachable_code)]
    None
}

/// 驱动安装子进程（main.rs 的 --vdd-install）调用：在本进程里直接装
#[cfg(all(windows, not(feature = "win7")))]
pub fn win_install(dir: &std::path::Path) -> Result<(), String> {
    win::install(dir)
}
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// 控制端要的远端分辨率
#[derive(Clone, Debug, PartialEq)]
pub enum Want {
    /// 原始分辨率：撤销我们做过的改动
    Original,
    /// 指定分辨率（“自定义”）
    Fixed(u32, u32),
    /// 跟随控制端窗口/手机屏幕
    Fit(FitReq),
}

/// 公用虚拟屏的键：没接显示器时开会话自动建的、用户手动开的那块
const DEFAULT_KEY: &str = "_default";

#[derive(Default)]
struct State {
    /// 正在进行的、带画面的会话数
    sessions: u32,
    /// 用户手动打开了虚拟屏
    manual: bool,
    /// 虚拟屏是我们开的（结束时要关）
    ours: bool,
    /// 只有物理屏时改过分辨率：原来的分辨率（Windows 用；macOS 由 mac 模块自己记）
    #[allow(dead_code)]
    phys_orig: Option<(u32, u32)>,
    /// 没接显示器的 Windows：虚拟屏是它唯一的屏，一直开着不拆。第一次被会话改分辨率之前的分辨率，
    /// 最后一个会话走了改回去（以前不改回去：手机连过一次，这台机器的屏就一直是手机的竖屏尺寸）
    #[allow(dead_code)]
    virt_orig: Option<(u32, u32)>,
    /// 上一次设下去的目标，用来过滤 <2% 的变化
    last: Option<(u32, u32)>,
    /// 第一个会话开始前各物理屏的显示模式：最后一个会话结束后核对，被改了就恢复
    guard: Option<backend::Snap>,
}

static STATE: Mutex<State> = Mutex::new(State { sessions: 0, manual: false, ours: false, phys_orig: None, virt_orig: None, last: None, guard: None });

// ---------------- 各平台的底层操作 ----------------

/// 现成模式里比例相近（3% 内）、不超过目标且不小于目标 80% 的那个
#[allow(dead_code)]
fn snap(modes: &[(u32, u32)], t: Target) -> Option<(u32, u32)> {
    fit::pick_mode(modes, (t.w, t.h)).filter(|m| {
        let (a, b) = (m.0 as f64 / m.1 as f64, t.w as f64 / t.h as f64);
        (a / b).ln().abs() < 0.03 && m.0 * 10 >= t.w * 8 && m.0 <= t.w && m.1 <= t.h
    })
}

#[cfg(target_os = "macos")]
mod backend {
    use super::*;
    pub fn supported() -> Result<(), String> {
        mac::supported()
    }
    pub fn installed() -> bool {
        true
    }
    /// 跟随窗口 / 手机时，接着显示器也用虚拟屏（物理屏镜像它）：物理屏自带的分辨率比例往往对不上手机
    pub fn prefer_virt_fit() -> bool {
        true
    }
    /// 虚拟屏能做 2 倍高清（系统自带 HiDPI）
    pub fn hidpi_ok() -> bool {
        true
    }
    pub fn scale_restore() {}
    /// 锁屏或空闲久了显示器会睡眠，这时系统把它算成“不活动”，看起来像没接显示器。
    /// 所以先当它睡着了：模拟一次用户活动把它唤醒（等同于碰了一下键盘），最多等 2 秒再下结论，
    /// 免得给接着显示器的 Mac 开了虚拟屏——那样推出去的是虚拟屏，锁屏界面看不到，点击也落空
    pub fn has_physical() -> bool {
        mac::has_physical()
    }
    pub fn has_physical_wake() -> bool {
        if mac::has_physical() {
            return true;
        }
        let _ = std::process::Command::new("/usr/bin/caffeinate").args(["-u", "-t", "5"]).spawn();
        for _ in 0..7 {
            std::thread::sleep(std::time::Duration::from_millis(300));
            if mac::has_physical() {
                log::info!("显示器原来在睡眠，已唤醒");
                return true;
            }
        }
        false
    }
    pub fn virt_active() -> bool {
        mac::active_id().is_some()
    }
    /// 这个会话键现在有没有自己能用的虚拟屏
    pub fn virt_has(key: &str) -> bool {
        mac::active_id_for(key).is_some()
    }
    /// 这个会话键的虚拟屏该记在哪个键下：没有自己的屏、但有公用的那块（没接显示器时自动建的 / 手动开的）就用公用的，
    /// 不再另建一块没人看的。无线副屏（own）每个会话各建各的
    pub fn virt_key(key: &str, own: bool) -> String {
        if !own && mac::active_id_for(key).is_none() && mac::active_id_for(DEFAULT_KEY).is_some() {
            return DEFAULT_KEY.to_string();
        }
        key.to_string()
    }
    pub fn virt_set(t: Target) -> Result<(), String> {
        // 虚拟屏是一块独立的扩展屏，Mac 本来的桌面和窗口都不动（以前是让物理屏镜像它，整个桌面跟着改分辨率）。
        // 会话的采集和键鼠切到这块屏上（见 dedicated_display_for）
        mac::enable(t.w, t.h, t.hidpi, false).map(|_| ())
    }
    pub fn virt_set_for(key: &str, t: Target) -> Result<(), String> {
        mac::enable_for(key, t.w, t.h, t.hidpi, false).map(|_| ())
    }
    /// 拆这个会话键的屏之前，把铺在它上面的窗口放回原位
    pub fn restore_windows_for(key: &str) {
        if let Some(id) = mac::active_id_for(key) {
            crate::winplace::restore_moved_on(&id.to_string());
        }
    }
    /// 无线副屏：把这个会话的屏摆到主屏的某一侧
    pub fn set_origin_for(key: &str, pos: fit::Pos, align: f64) {
        mac::set_origin_for(key, pos, align);
    }
    pub fn virt_off_for(key: &str) {
        mac::disable_for(key);
    }
    /// 返回虚拟屏拆了没有
    pub fn virt_off() -> bool {
        mac::disable();
        true
    }
    pub fn phys_modes() -> Vec<(u32, u32)> {
        mac::phys_modes()
    }
    pub fn phys_set(_st: &mut State, w: u32, h: u32) -> Result<(), String> {
        mac::phys_set(w, h)
    }
    pub fn phys_restore(_st: &mut State) {
        mac::phys_restore()
    }
    /// 守住本机显示设置：每块物理屏的模式快照 / 按快照恢复（返回改了哪些）
    pub type Snap = Vec<mac::ModeSnap>;
    pub fn guard_snapshot() -> Snap {
        mac::snapshot()
    }
    pub fn guard_restore(s: &Snap) -> Vec<String> {
        mac::restore_snapshot(s)
    }
    pub fn modes() -> Vec<(u32, u32)> {
        if virt_active() {
            // 虚拟屏什么分辨率都能设：给几个常用的让“自定义”下拉有东西可选
            return fit::preset_modes().into_iter().filter(|m| m.0 >= m.1).take(24).collect();
        }
        mac::phys_modes()
    }
}

#[cfg(all(windows, not(feature = "win7")))]
mod backend {
    use super::*;
    use crate::capture;
    pub fn supported() -> Result<(), String> {
        win::supported()?;
        // 远程桌面会话里虚拟屏接不上：直接告诉控制端“这台现在用不了”，别让它每次连上都去试、试完再报一次失败
        if win::in_rdp() {
            return Err("对方电脑现在是远程桌面（RDP）登录的会话，这种会话里用不了虚拟屏".into());
        }
        Ok(())
    }
    pub fn installed() -> bool {
        win::installed()
    }
    /// Windows：接着显示器时在显示器已有的分辨率里挑（虚拟屏只在没有显示器或手动开启时用）
    pub fn prefer_virt_fit() -> bool {
        false
    }
    /// 改虚拟屏缩放失败过（系统不认这个接口、进程身份不对）：之后不再按 2 倍像素建屏，退回 1 倍的老办法
    static SCALE_BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// 我们改虚拟屏缩放之前它原来的比例（%）：Some 表示改过，收屏 / 不再要 2 倍时改回去
    static SCALE_ORIG: Mutex<Option<u32>> = Mutex::new(None);
    /// 虚拟屏能不能做“2 倍高清”：Windows 没有 HiDPI，靠把虚拟屏的缩放调到 200%（见 win::vdd_set_scale）
    pub fn hidpi_ok() -> bool {
        !SCALE_BROKEN.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// 按 2 倍像素建的屏把缩放调到 200%（按原生像素建的调到 `pct`），字和界面才是正常大小；不是高清的、而之前调过的，改回原来的比例
    fn apply_scale(hidpi: bool, pct: u32) {
        if hidpi {
            if !hidpi_ok() {
                return;
            }
            let mut orig = SCALE_ORIG.lock().unwrap();
            if orig.is_none() {
                match win::vdd_scale() {
                    Ok(p) => *orig = Some(p),
                    Err(e) => {
                        log::warn!("{e}，按 1 倍建屏");
                        SCALE_BROKEN.store(true, std::sync::atomic::Ordering::Relaxed);
                        return;
                    }
                }
            }
            match win::vdd_set_scale(pct) {
                // 系统的档位是 100 / 125 / 150 / 175 / 200 / 225 / 250 / 300 …，取最接近的一档
                Ok(p) if p.abs_diff(pct) <= 25 => log::info!("虚拟屏缩放调到 {p}%（要 {pct}%，原来 {}%）", orig.unwrap_or(0)),
                Ok(p) => log::info!("虚拟屏缩放调到 {p}%：系统按这个分辨率最多只让调到这么大（要 {pct}%，原来 {}%）", orig.unwrap_or(0)),
                Err(e) => {
                    log::warn!("{e}，之后按 1 倍建屏");
                    SCALE_BROKEN.store(true, std::sync::atomic::Ordering::Relaxed);
                    *orig = None;
                }
            }
        } else {
            scale_restore();
        }
    }
    /// 虚拟屏的缩放改回我们动它之前的样子
    pub fn scale_restore() {
        let Some(p) = SCALE_ORIG.lock().unwrap().take() else { return };
        if !win::active() {
            return;
        }
        match win::vdd_set_scale(p) {
            Ok(_) => log::info!("虚拟屏缩放改回 {p}%"),
            Err(e) => log::warn!("虚拟屏缩放没能改回 {p}%：{e}"),
        }
    }
    /// 物理屏被我们摘掉（远控时只留虚拟屏，见 blank）也算接着：它只是暂时不在桌面上
    pub fn has_physical() -> bool {
        win::has_physical() || blank::detached()
    }
    /// 显示器睡眠时（尤其 DP 接口）系统会把它当成拔掉了，看起来像没接显示器，会话一来就给开了虚拟屏、当成唯一的屏
    /// （实测：嗨皮杨-PC 接着显示器，人不在时连上去只剩一块虚拟屏）。所以先当它睡着了：
    /// 模拟一下鼠标（挪 1 像素再挪回来，等同碰了一下鼠标）把显示器唤醒，最多等 3 秒再下结论
    pub fn has_physical_wake() -> bool {
        if has_physical() {
            return true;
        }
        win::wake_display();
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(300));
            if win::has_physical() {
                log::info!("显示器原来在睡眠，已唤醒");
                return true;
            }
        }
        false
    }
    pub fn virt_active() -> bool {
        win::active()
    }
    pub fn virt_has(_key: &str) -> bool {
        win::active()
    }
    pub fn virt_key(key: &str, _own: bool) -> String {
        key.to_string()
    }
    pub fn restore_windows_for(_key: &str) {}
    /// 无线副屏：只有占着虚拟屏的那个副屏会话能摆它
    pub fn set_origin_for(key: &str, pos: fit::Pos, align: f64) {
        if WIN_EXT.lock().unwrap().as_deref() != Some(key) {
            return;
        }
        if let Err(e) = win::place_vdd(pos, align) {
            log::warn!("{e}");
        }
    }
    fn virt_on() -> Result<(), String> {
        // 虚拟屏开着、配置却是老版本写的（没有高刷新率那几档）：先关掉，落到下面按新配置重写再开。
        // 以前只在“没开着”时才检查配置，一直开着虚拟屏的机器（没接显示器的服务器）升级后永远用不上新档
        if win::active() && win::installed() && !win::settings_ok() {
            log::info!("虚拟屏的配置是老版本写的，重写并重启一次虚拟屏");
            let _ = win::set_enabled(false);
            std::thread::sleep(Duration::from_millis(500));
        }
        if win::active() {
            // 已经开着（比如刚装完驱动）也要让它当主屏：以前这里直接返回，接着真显示器的电脑上虚拟屏一直是第二块屏，
            // 采集、键鼠都还在真显示器上
            // 接着真显示器的电脑不动主屏：本机的桌面、任务栏留在原地，会话点名切到虚拟屏那一块上看和操作
            // （见 dedicated_display_for，和 Mac 一样）。以前一律把虚拟屏设成主屏，本机桌面会被整个挪走，
            // 有的机器上系统还不让挪（返回错误码 -1）。只有主屏不是真显示器（没接屏的服务器）才让虚拟屏当主屏
            if !win::primary_is_physical() {
                if let Err(e) = win::make_primary() {
                    log::warn!("虚拟屏没能设为主屏，改为直接看虚拟屏这一块：{e}");
                }
            }
            return Ok(());
        }
        if !win::installed() {
            return Err("没有安装虚拟屏驱动".into());
        }
        // 配置没有或是老版本写的精简版：按官方模板重写，并重启一次设备让驱动重读
        let rewrite = win::configured_modes().is_empty() || !win::settings_ok();
        if rewrite {
            win::write_settings(&win::win_modes())?;
            let _ = win::set_enabled(false);
            std::thread::sleep(Duration::from_millis(800));
        }
        win::set_enabled(true)?;
        // 带高刷新率的模式表这台机器的系统收不下（驱动日志里是 Could not report the virtual monitor）：
        // 记下来以后只用 60Hz，按老的模式表重写配置再起一次
        if !win::wait_active(4000) && win::high_refresh() && win::driver_log_tail().contains("Could not report") {
            log::warn!("虚拟屏带上高刷新率的模式后接不上，这台机器以后只用 60Hz：{}", win::driver_log_tail());
            win::disable_high_refresh();
            let mut modes = win::configured_modes();
            if modes.is_empty() {
                modes = win::win_modes();
            }
            win::write_settings(&modes)?;
            let _ = win::set_enabled(false);
            std::thread::sleep(Duration::from_millis(800));
            win::set_enabled(true)?;
        }
        if !win::wait_active(4000) {
            // 设备起来了但 Windows 没把显示器接到桌面上：主动接上
            if let Err(e) = win::attach() {
                // 给人看的只说原因；设备状态、会话号、显示设备清单、驱动日志这些进日志（以前整段弹到控制端，手机上铺满一屏）
                log::warn!("虚拟屏没接上：{e}（{}）", win::diagnose());
                return Err(if win::in_rdp() {
                    "对方电脑现在是远程桌面（RDP）登录的会话，虚拟屏在这种会话里接不上：断开远程桌面、让它回到本机登录后再试".to_string()
                } else {
                    format!("虚拟屏驱动已启用，但系统没有接上虚拟显示器：{e}")
                });
            }
        }
        // 主屏不是真显示器（没接屏的服务器上是“基本显示驱动”那块 640×480）时让虚拟屏当主屏；接着真显示器的不动主屏
        if !win::primary_is_physical() {
            if let Err(e) = win::make_primary() {
                log::warn!("虚拟屏没能设为主屏，改为直接看虚拟屏这一块：{e}");
            }
        }
        Ok(())
    }
    pub fn virt_set(t: Target) -> Result<(), String> {
        let (w, _) = virt_set_mode(t)?;
        // 实际用的模式可能比要的小一点（就近用了现成的模式）：缩放按同样的比例跟着小，界面大小不变
        let pct = if t.scale > 0 { (t.scale as u64 * w as u64 / t.w.max(1) as u64) as u32 } else { 200 };
        apply_scale(t.hidpi, pct);
        Ok(())
    }
    /// 返回实际设上的分辨率
    fn virt_set_mode(t: Target) -> Result<(u32, u32), String> {
        virt_on()?;
        // 要全部模式：给界面看的那份只留最大的 30 个，手机用的小分辨率会被截掉
        let modes = win::vdd_modes();
        // 比例相近（3% 内）且不超过目标的现成模式就用；没有就把目标写进驱动配置、重启虚拟屏
        let (w, h) = match snap(&modes, t) {
            Some(m) => m,
            None => {
                if win::ensure_mode(t.w, t.h)? {
                    if !win::wait_active(4000) {
                        let _ = win::attach();
                        win::wait_active(6000);
                    }
                    if !win::primary_is_physical() {
                        if let Err(e) = win::make_primary() {
                            log::warn!("虚拟屏重启后没能设回主屏：{e}");
                        }
                    }
                }
                (t.w, t.h)
            }
        };
        let Err(e) = win::vdd_set_mode(w, h) else { return Ok((w, h)) };
        // 系统不收这个分辨率（两台机器上 800×1664 都被拒，原因还没查清）：把现场记进日志，
        // 然后退到虚拟屏上系统肯收的、比例最接近的一个，先让人能用
        log::warn!("虚拟屏设 {w}×{h} 失败：{e}；{}", win::mode_diag());
        let (ta, portrait) = ((w as f64 / h as f64).ln(), h > w);
        let mut cands: Vec<(u32, u32)> = win::vdd_modes().into_iter().filter(|m| *m != (w, h) && (m.1 > m.0) == portrait).collect();
        cands.sort_by(|a, b| {
            let d = |m: &(u32, u32)| ((m.0 as f64 / m.1 as f64).ln() - ta).abs();
            d(a).partial_cmp(&d(b)).unwrap_or(std::cmp::Ordering::Equal)
        });
        for m in cands.into_iter().take(4) {
            match win::vdd_set_mode(m.0, m.1) {
                Ok(()) => {
                    log::warn!("虚拟屏改用 {}×{}（要的是 {w}×{h}）", m.0, m.1);
                    return Ok(m);
                }
                Err(e2) => log::warn!("虚拟屏备选 {}×{} 也没设上：{e2}", m.0, m.1),
            }
        }
        Err(e)
    }
    pub fn virt_set_for(_key: &str, t: Target) -> Result<(), String> {
        virt_set(t)
    }
    pub fn virt_off_for(_key: &str) {}
    /// 返回虚拟屏拆了没有（物理屏被摘着又接不回来时不拆，接回后由 blank 的监视线程补拆）
    pub fn virt_off() -> bool {
        // 先接回物理屏再拆虚拟屏，不然桌面上一块屏都没有
        if !blank::release("收虚拟屏") {
            log::warn!("物理屏没接回来，虚拟屏先留着不拆（它是桌面上唯一的屏），接回后再拆");
            blank::set_pending_off();
            return false;
        }
        scale_restore();
        win::restore_primary();
        if let Err(e) = win::set_enabled(false) {
            log::warn!("{e}");
            return !win::active();
        }
        true
    }
    pub fn phys_modes() -> Vec<(u32, u32)> {
        capture::modes()
    }
    pub fn phys_set(st: &mut State, w: u32, h: u32) -> Result<(), String> {
        let now = capture::native_size();
        capture::set_mode(w, h)?;
        st.phys_orig.get_or_insert(now);
        Ok(())
    }
    pub fn phys_restore(st: &mut State) {
        if let Some((w, h)) = st.phys_orig.take() {
            if let Err(e) = capture::set_mode(w, h) {
                log::warn!("恢复原分辨率 {w}x{h} 失败：{e}");
            }
        }
    }
    /// 守住本机显示设置：这个平台由 phys_restore 负责还原自己改过的分辨率，这里不另外记
    pub type Snap = ();
    pub fn guard_snapshot() -> Snap {}
    pub fn guard_restore(_s: &Snap) -> Vec<String> {
        Vec::new()
    }
    pub fn modes() -> Vec<(u32, u32)> {
        capture::modes()
    }
    pub fn install(server: &str) -> Result<(), String> {
        let dir = match win::package_dir() {
            Some(d) => d,
            None => win::fetch(server)?,
        };
        win::install_isolated(&dir)
    }
}

/// Windows 7 和其他系统：没有虚拟屏，只有物理屏换分辨率（Windows 7 仍可用 ChangeDisplaySettings）
#[cfg(not(any(target_os = "macos", all(windows, not(feature = "win7")))))]
mod backend {
    use super::*;
    use crate::capture;
    pub fn supported() -> Result<(), String> {
        if cfg!(windows) {
            Err("Windows 7 不支持虚拟屏".into())
        } else {
            Err("这个系统不支持虚拟屏".into())
        }
    }
    pub fn installed() -> bool {
        false
    }
    pub fn prefer_virt_fit() -> bool {
        false
    }
    pub fn hidpi_ok() -> bool {
        false
    }
    pub fn scale_restore() {}
    pub fn has_physical() -> bool {
        true
    }
    pub fn has_physical_wake() -> bool {
        true
    }
    pub fn virt_active() -> bool {
        false
    }
    pub fn virt_has(_key: &str) -> bool {
        false
    }
    pub fn virt_key(key: &str, _own: bool) -> String {
        key.to_string()
    }
    pub fn restore_windows_for(_key: &str) {}
    pub fn set_origin_for(_key: &str, _pos: fit::Pos, _align: f64) {}
    pub fn virt_set(_t: Target) -> Result<(), String> {
        supported()
    }
    pub fn virt_set_for(_key: &str, t: Target) -> Result<(), String> {
        virt_set(t)
    }
    pub fn virt_off_for(_key: &str) {}
    pub fn virt_off() -> bool {
        true
    }
    pub fn phys_modes() -> Vec<(u32, u32)> {
        capture::modes()
    }
    pub fn phys_set(st: &mut State, w: u32, h: u32) -> Result<(), String> {
        let now = capture::native_size();
        capture::set_mode(w, h)?;
        st.phys_orig.get_or_insert(now);
        Ok(())
    }
    pub fn phys_restore(st: &mut State) {
        if let Some((w, h)) = st.phys_orig.take() {
            let _ = capture::set_mode(w, h);
        }
    }
    /// 守住本机显示设置：这个平台由 phys_restore 负责还原自己改过的分辨率，这里不另外记
    pub type Snap = ();
    pub fn guard_snapshot() -> Snap {}
    pub fn guard_restore(_s: &Snap) -> Vec<String> {
        Vec::new()
    }
    pub fn modes() -> Vec<(u32, u32)> {
        capture::modes()
    }
}

// ---------------- 对外接口 ----------------

/// 发给控制端的虚拟屏状态（放在 info 消息的 vd 字段里）
/// 虚拟屏能建到的最高刷新率。控制端据此决定要不要提示“改用虚拟屏可以提高帧率”（对方物理屏刷新率比它低时才有用）
pub fn virt_max_hz() -> u32 {
    #[cfg(all(windows, not(feature = "win7")))]
    return win::max_hz();
    #[cfg(not(all(windows, not(feature = "win7"))))]
    60
}

/// 会话要的帧率定了 / 变了：虚拟屏的刷新率跟着走（只有 Windows 的虚拟屏能换刷新率）
pub fn set_fps(fps: u32) {
    #[cfg(all(windows, not(feature = "win7")))]
    win::set_fps(fps);
    #[cfg(not(all(windows, not(feature = "win7"))))]
    let _ = fps;
}

pub fn status() -> Value {
    let st = STATE.lock().unwrap();
    let sup = backend::supported();
    json!({
        "ok": sup.is_ok(),
        "why": sup.err().unwrap_or_default(),
        "on": backend::virt_active(),
        "inst": backend::installed(),
        "phys": backend::has_physical(),
        "manual": st.manual,
        // 能力标记：这个版本认 fit 的 virt 字段（只用虚拟屏）、wins v2（带图标的应用列表）、place 按应用
        "vfit": true,
        "hz": virt_max_hz(),
    })
}

/// 当前主屏能切的分辨率（给“自定义”下拉用）
pub fn modes() -> Vec<(u32, u32)> {
    backend::modes()
}

/// 视频循环用：主屏换了（虚拟屏接上/拿掉）或尺寸变了就要重建采集
pub fn screen_key() -> (u32, u32, u32) {
    #[cfg(target_os = "macos")]
    let id = crate::capture::main_display_id();
    #[cfg(not(target_os = "macos"))]
    let id = 0;
    let (w, h) = crate::capture::native_size();
    (id, w, h)
}

/// 一个带画面的会话开始：没接显示器、又支持虚拟屏时，先把虚拟屏开起来（1920×1080）
fn session_begin() {
    let mut st = STATE.lock().unwrap();
    st.sessions += 1;
    // 第一个会话开始、还没动任何东西之前，记下每块物理屏的模式
    if st.sessions == 1 && !backend::virt_active() {
        st.guard = Some(backend::guard_snapshot());
    }
    // 显示器可能在休眠（锁屏界面一分钟没人碰就关屏；虚拟屏留着没拆时下面那步不会去唤醒）：关着的屏采出来全黑，
    // 对方要等到自己碰一下鼠标才有画面（实测 winserver 连上后黑了 38 秒）。会话一来先唤醒，会话期间每 20 秒续一次不让它再睡
    #[cfg(all(windows, not(feature = "win7")))]
    {
        static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        use std::sync::atomic::Ordering::SeqCst;
        if st.sessions == 1 && !RUNNING.swap(true, SeqCst) {
            std::thread::spawn(|| {
                // 锁屏界面在另一个桌面上：先挂到当前接收输入的桌面，模拟的鼠标才送得到
                crate::winutil::attach_input_desktop();
                win::wake_display();
                loop {
                    win::display_busy();
                    std::thread::sleep(std::time::Duration::from_secs(20));
                    if STATE.lock().unwrap().sessions == 0 {
                        break;
                    }
                }
                RUNNING.store(false, SeqCst);
            });
        }
    }
    if st.sessions == 1 && !backend::virt_active() && !backend::has_physical_wake() && backend::supported().is_ok() && backend::installed() {
        match backend::virt_set(Target { w: 1920, h: 1080, hidpi: false, scale: 0 }) {
            Ok(()) => {
                st.ours = true;
                log::info!("这台机器没有接显示器，已开启虚拟屏");
            }
            Err(e) => log::warn!("开启虚拟屏失败：{e}"),
        }
    }
}

/// 会话结束：最后一个会话走了就把一切恢复原样
fn session_end() {
    let mut st = STATE.lock().unwrap();
    st.sessions = st.sessions.saturating_sub(1);
    if st.sessions == 0 {
        #[cfg(target_os = "macos")]
        mac::set_extra(Vec::new());
        restore(&mut st);
        // 铺到物理屏上的窗口（没有虚拟屏可拆时上面那步不会管）也放回原位；锁屏时暂存的名单一并清掉
        crate::winplace::restore_moved();
        // 会话期间物理屏被改了（我们开关虚拟屏引起的、远端在会话里改的、别的远控软件趁机改的）：改回会话前的样子。
        // 虚拟屏刚拿掉时系统还在重新排布，等一会儿再核对
        if let Some(g) = st.guard.take() {
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                let done = backend::guard_restore(&g);
                if !done.is_empty() {
                    crate::vdisplay::notify_restored(&done);
                }
            });
        }
    }
}

// ---------------- 没有远程会话时，显示设置被别的程序改了 ----------------
// 记住本机的人自己的显示设置（display-baseline.json）；没有我们的会话时发现变了：
// 是本机的人在“系统设置”里改的，就当成新设置；否则记下来（display-changed.json），界面首页提示“恢复 / 保留”。
// 不自动改回去：程序分不清别的远控软件注入的键鼠和本机的人，自动恢复可能和用户较劲

#[cfg(target_os = "macos")]
fn guard_files() -> (std::path::PathBuf, std::path::PathBuf) {
    let p = crate::config::path();
    (p.with_file_name("display-baseline.json"), p.with_file_name("display-changed.json"))
}

#[cfg(target_os = "macos")]
fn same_modes(a: &[mac::ModeSnap], b: &[mac::ModeSnap]) -> bool {
    a.len() == b.len() && a.iter().all(|x| b.iter().any(|y| y.display == x.display && y.id == x.id))
}

/// 远控注入了一次键鼠：本机“有没有人在动键鼠”的判断要把它排除掉（见 blank）
pub fn note_remote_input() {
    #[cfg(all(windows, not(feature = "win7")))]
    blank::note_remote_input();
}

/// 视频循环报：这块屏（显示器编号）上又出了一帧（`frame`），或流水线还活着、只是画面没变（Windows 的桌面复制画面不动时不出帧）
#[allow(unused_variables)]
pub fn note_frame(id: &str, frame: bool) {
    #[cfg(all(windows, not(feature = "win7")))]
    {
        let now = std::time::Instant::now();
        let mut v = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
        match v.iter_mut().find(|e| e.0 == id) {
            // 断了 2 秒以上的从头算
            Some(e) if now.duration_since(e.2) < Duration::from_secs(2) => e.2 = now,
            Some(e) if frame => *e = (id.to_string(), now, now),
            None if frame => v.push((id.to_string(), now, now)),
            _ => {}
        }
    }
}

/// 每块屏：（编号，这一段连续出画面从什么时候开始，最近一次）
#[cfg(all(windows, not(feature = "win7")))]
static FRAMES: Mutex<Vec<(String, std::time::Instant, std::time::Instant)>> = Mutex::new(Vec::new());

/// 远控时摘掉了物理屏（只留虚拟屏，见 blank）
#[cfg_attr(not(windows), allow(dead_code))]
pub fn physical_detached() -> bool {
    #[cfg(all(windows, not(feature = "win7")))]
    return blank::detached();
    #[allow(unreachable_code)]
    false
}

/// 远控用虚拟屏时摘掉物理屏（Windows）：监视线程要的会话情况
#[cfg(all(windows, not(feature = "win7")))]
fn blank_view_of(st: &State) -> blank::View {
    // 所有带画面的会话都在用虚拟屏才算（有一个在看物理屏就不能摘）
    let n = LASTS.lock().unwrap_or_else(|e| e.into_inner()).len() as u32;
    let on_virt = st.sessions > 0 && n >= st.sessions && WIN_EXT.lock().unwrap_or_else(|e| e.into_inner()).is_none();
    let frames_ok = win::vdd_name().is_some_and(|name| {
        FRAMES.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|e| e.0 == name && e.2.elapsed() < Duration::from_secs(2) && e.2.duration_since(e.1) >= Duration::from_secs(3))
    });
    blank::View { sessions: st.sessions, on_virt, frames_ok }
}

/// 物理屏接回来之后补拆之前没拆成的虚拟屏（没有会话、确实接着物理屏时才拆）
#[cfg(all(windows, not(feature = "win7")))]
fn blank_finish_off() {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.sessions == 0 && !st.manual && backend::virt_active() && win::has_physical() {
        log::info!("物理屏接回来了，补拆之前没拆成的虚拟屏");
        if backend::virt_off() {
            st.ours = false;
        }
    }
}

/// 被控端启动时调一次：每 10 秒核对一次
pub fn spawn_guard_watch() {
    // 远控用虚拟屏时摘掉物理屏；启动时先接回上次异常退出没接回的物理屏（要在下面收孤儿虚拟屏之前）
    #[cfg(all(windows, not(feature = "win7")))]
    blank::spawn_watch(
        || blank_view_of(&STATE.lock().unwrap_or_else(|e| e.into_inner())),
        |f| {
            let st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            f(&blank_view_of(&st));
        },
        blank_finish_off,
    );
    // Windows：上次被控端异常退出（实测 NVIDIA 编码器在会话结束时崩溃），它开的虚拟屏留在系统里没人收：
    // 本机一直多一块看不见的屏，鼠标、窗口会跑进去，远控标签里也多出一块屏。启动 20 秒后还没有会话、
    // 又接着物理屏（拆了不会没屏可看）时收掉。手动开的虚拟屏本来就不跨进程记，重启后同样收掉
    #[cfg(all(windows, not(feature = "win7")))]
    std::thread::Builder::new()
        .name("vd-orphan".into())
        .spawn(|| {
            std::thread::sleep(Duration::from_secs(20));
            let st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            if st.sessions == 0 && !st.ours && !st.manual && backend::virt_active() && backend::has_physical() {
                log::info!("发现上次留下的虚拟屏（本机接着物理屏、没有远程会话），收掉");
                let _ = backend::virt_off();
            }
        })
        .ok();
    #[cfg(target_os = "macos")]
    std::thread::Builder::new()
        .name("display-guard".into())
        .spawn(|| {
            let (base_p, changed_p) = guard_files();
            loop {
                std::thread::sleep(Duration::from_secs(10));
                // 有我们的会话时由会话结束那一步负责
                if STATE.lock().unwrap().sessions > 0 || backend::virt_active() {
                    continue;
                }
                let now = mac::snapshot();
                if now.is_empty() {
                    continue;
                }
                let base: Option<Vec<mac::ModeSnap>> = std::fs::read(&base_p).ok().and_then(|b| serde_json::from_slice(&b).ok());
                let write_base = |v: &Vec<mac::ModeSnap>| {
                    let _ = std::fs::write(&base_p, serde_json::to_vec(v).unwrap_or_default());
                    let _ = std::fs::remove_file(&changed_p);
                };
                match base {
                    None => write_base(&now),
                    Some(b) if same_modes(&b, &now) => {
                        let _ = std::fs::remove_file(&changed_p);
                    }
                    Some(b) => {
                        let ids = |v: &[mac::ModeSnap]| {
                            let mut x: Vec<u32> = v.iter().map(|s| s.display).collect();
                            x.sort();
                            x
                        };
                        if ids(&b) != ids(&now) {
                            // 插拔了显示器：重新记
                            write_base(&now);
                        } else if mac::changed_by_user() {
                            log::info!("本机在系统设置里改了显示设置：{} → {}", desc(&b), desc(&now));
                            write_base(&now);
                        } else if !changed_p.exists() {
                            log::info!("显示设置被改动（不是在系统设置里改的）：{} → {}，等本机的人决定恢复还是保留", desc(&b), desc(&now));
                            let _ = std::fs::write(&changed_p, serde_json::to_vec(&json!({ "base": b, "now": now })).unwrap_or_default());
                        }
                    }
                }
            }
        })
        .ok();
}

#[cfg(target_os = "macos")]
fn desc(v: &[mac::ModeSnap]) -> String {
    v.iter().map(|s| s.desc.clone()).collect::<Vec<_>>().join("、")
}

/// 界面用：显示设置被改了（不是本机的人改的）就给出“原来 / 现在”
pub fn guard_changed() -> Option<(String, String)> {
    #[cfg(target_os = "macos")]
    {
        let (_, changed_p) = guard_files();
        let v: Value = serde_json::from_slice(&std::fs::read(changed_p).ok()?).ok()?;
        let base: Vec<mac::ModeSnap> = serde_json::from_value(v["base"].clone()).ok()?;
        let now: Vec<mac::ModeSnap> = serde_json::from_value(v["now"].clone()).ok()?;
        // 已经不一样了（比如又被改回去了）就不提示
        if same_modes(&now, &mac::snapshot()) {
            return Some((desc(&base), desc(&now)));
        }
        None
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// 界面用：恢复原来的（restore=true）或把现在的当成自己的设置
pub fn guard_act(restore: bool) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let (base_p, changed_p) = guard_files();
        let v: Value = serde_json::from_slice(&std::fs::read(&changed_p).map_err(|_| "没有待处理的改动".to_string())?).map_err(|e| e.to_string())?;
        let base: Vec<mac::ModeSnap> = serde_json::from_value(v["base"].clone()).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&changed_p);
        if restore {
            let done = mac::restore_snapshot(&base);
            return Ok(if done.is_empty() { "已经是原来的设置了".into() } else { format!("已恢复：{}", done.join("；")) });
        }
        let now = mac::snapshot();
        let _ = std::fs::write(&base_p, serde_json::to_vec(&now).unwrap_or_default());
        Ok("已保留现在的显示设置".into())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = restore;
        Err("这个系统暂不支持".into())
    }
}

/// 告诉本机的人：显示设置刚被恢复了
pub fn notify_restored(done: &[String]) {
    let text = format!("远程期间显示设置被改动，已恢复：{}", done.join("；"));
    log::info!("{text}");
    #[cfg(target_os = "macos")]
    {
        let script = format!("display notification \"{}\" with title \"SuperDesk\"", text.replace('\\', "").replace('"', "'"));
        let _ = std::process::Command::new("/usr/bin/osascript").args(["-e", &script]).spawn();
    }
}

fn restore(st: &mut State) {
    // 虚拟屏没拆成（物理屏被摘着又接不回来）：还算我们的，接回后补拆
    #[allow(unused_mut)]
    let mut kept = false;
    if st.ours || st.manual || st.last.is_some() {
        log::info!("恢复原分辨率{}", if st.ours || st.manual { "，移除虚拟屏" } else { "" });
    }
    if st.ours || st.manual {
        // 拆屏之前先把挪过去的窗口放回原位：屏一拆系统会把它们随便堆到主屏上，原来的位置就丢了
        crate::winplace::restore_moved_keep_stash();
        // macOS：最后一个会话走了、或者屏幕锁着（解锁框只在主屏，先回主屏）时，会话的那块虚拟屏不拆，留作备用——
        // 这时本机没人在用，多一块屏没人看得见；下次要屏时直接接手，省掉重建时各块屏重新排布的那一下黑屏。
        // 本机有人解锁使用了再拆（park_watch）。会话中、没锁屏时让回原始分辨率的，照旧真拆
        #[cfg(target_os = "macos")]
        if !st.manual && backend::has_physical() && (st.sessions == 0 || screen_locked()) && mac::park_session_screens() {
            park_watch();
        }
        kept = !backend::virt_off();
    }
    // 一直开着的虚拟屏（没接显示器的 Windows 上它就是主屏，不拆）：分辨率改回会话前的
    #[cfg(windows)]
    if let Some((w, h)) = st.virt_orig.take() {
        if !(st.ours || st.manual) && backend::virt_active() && !backend::has_physical() && crate::capture::native_size() != (w, h) {
            match backend::virt_set(Target { w, h, hidpi: false, scale: 0 }) {
                Ok(()) => log::info!("虚拟屏分辨率改回会话前的 {w}×{h}"),
                Err(e) => log::warn!("虚拟屏分辨率没能改回 {w}×{h}：{e}"),
            }
        }
    }
    // 缩放也要改回去
    backend::scale_restore();
    st.ours = kept;
    st.manual = false;
    *WIN_EXT.lock().unwrap() = None;
    backend::phys_restore(st);
    st.last = None;
}

static LASTS: Mutex<Vec<(String, (u32, u32))>> = Mutex::new(Vec::new());

/// Windows：占着虚拟屏当无线副屏的会话键。驱动只报一台显示器，同一时间只给一个副屏会话用；
/// 它占着时别的会话不碰虚拟屏（跟随分辨率改物理屏的、只许用虚拟屏的报“被占用”）
#[allow(dead_code)]
static WIN_EXT: Mutex<Option<String>> = Mutex::new(None);

/// 副屏会话走了（别的会话还在）：Windows 上让出虚拟屏；没有别的会话在用它、又是我们开的，就收掉，
/// 不然本机一直多一块看不见的屏，鼠标、窗口会跑进去
#[allow(unused_variables)]
fn win_ext_release(st: &mut State, key: &str) {
    #[cfg(all(windows, not(feature = "win7")))]
    {
        let mut ext = WIN_EXT.lock().unwrap();
        if ext.as_deref() != Some(key) {
            return;
        }
        *ext = None;
        drop(ext);
        if st.ours && !st.manual && backend::has_physical() && LASTS.lock().unwrap().is_empty() {
            log::info!("无线副屏断开，收掉虚拟屏");
            if backend::virt_off() {
                st.ours = false;
            }
            st.last = None;
        }
    }
}

/// `req`：跟随时控制端报来的视口（“自定义”分辨率没有）
fn set_size_for(st: &mut State, key: &str, t: Target, exact: bool, req: Option<&FitReq>) -> Result<(u32, u32), String> {
    let extend = req.is_some_and(|r| r.extend);
    // 只许落到虚拟屏（控制端没让改物理显示器的分辨率）。无线副屏也是：绝不能把主电脑自己的显示器改成副屏的尺寸
    // （Windows 7、没装驱动的机器以前会落到物理屏上）
    let only_virt = req.is_some_and(|r| r.virt) || extend;
    // 无线副屏每个会话各建各的；别的情况有公用的虚拟屏就用它
    let vkey = backend::virt_key(key, extend);
    // 联调用：只算、只记日志，不真的动屏幕（在自己的 Mac 上测“跟随窗口”时用）
    if std::env::var("SUPERDESK_VD_DRYRUN").is_ok() {
        let phys = backend::phys_modes();
        let pick = if backend::virt_active() || !backend::has_physical() { Some((t.w, t.h)) } else { fit::pick_mode(&phys, (t.w, t.h)) };
        log::info!("[演练] 目标 {}x{}{}，会切到 {:?}", t.w, t.h, if t.hidpi { " HiDPI" } else { "" }, pick);
        st.last = Some((t.w, t.h));
        return pick.ok_or_else(|| "没有合适的分辨率".to_string());
    }
    let can_virt = backend::supported().is_ok() && backend::installed();
    #[allow(unused_mut)]
    let mut virt = backend::virt_active() || st.manual || (can_virt && (only_virt || !backend::has_physical() || (!exact && backend::prefer_virt_fit())));
    // Windows 只有一块虚拟屏：副屏会话占着时，别的会话不碰它；别的会话正用着它时，副屏接不上
    #[cfg(all(windows, not(feature = "win7")))]
    {
        let ls = LASTS.lock().unwrap();
        let owner = WIN_EXT.lock().unwrap().clone().filter(|o| o != key && ls.iter().any(|p| &p.0 == o));
        if owner.is_some() {
            if extend {
                return Err("这台 Windows 电脑同时只能接一块无线副屏：先断开正在用的那块".into());
            }
            if only_virt {
                return Err("对方的虚拟屏正被无线副屏占用".into());
            }
            // 跟随窗口 / 自定义分辨率：改物理屏，不动副屏
            virt = false;
        } else if extend && (st.manual || ls.iter().any(|p| p.0 != key)) {
            return Err("对方的虚拟屏正被别的远控会话占用，先断开那边再接副屏".into());
        }
    }
    if only_virt && !virt {
        return Err(match backend::supported() {
            Err(e) => format!("对方没有可用的虚拟屏（{e}）"),
            Ok(()) => "对方没有可用的虚拟屏（还没有安装虚拟屏驱动）".to_string(),
        });
    }
    if virt {
        let was = backend::virt_active();
        // 没接显示器的 Windows：先记下这块常开的虚拟屏原来的分辨率（会话都走了改回去）。
        // 控制端在标签页上手动选的分辨率（exact）算用户自己定的新分辨率，以后就按它，不再改回去
        #[cfg(windows)]
        let keep_orig = was && !extend && !st.ours && !st.manual && !backend::has_physical();
        #[cfg(windows)]
        if keep_orig && !exact && st.virt_orig.is_none() {
            st.virt_orig = Some(crate::capture::native_size());
        }
        backend::virt_set_for(&vkey, t)?;
        #[cfg(windows)]
        if keep_orig && exact {
            st.virt_orig = None;
        }
        // 接着真显示器的 Windows 上，原先就开着的虚拟屏（驱动装完自己就是开着的）也算这次会话的：
        // 会话结束一起收掉，不然本机一直多一块看不见的屏，鼠标、窗口会跑进去
        if !was || (cfg!(windows) && backend::has_physical() && !st.manual) {
            st.ours = true;
        }
        if extend && cfg!(windows) {
            *WIN_EXT.lock().unwrap() = Some(key.to_string());
        }
        st.last = Some((t.w, t.h));
        let mut ls = LASTS.lock().unwrap();
        if let Some(p) = ls.iter_mut().find(|p| p.0 == key) {
            p.1 = (t.w, t.h);
        } else {
            ls.push((key.to_string(), (t.w, t.h)));
        }
        return Ok((t.w, t.h));
    }
    let modes = backend::phys_modes();
    if modes.is_empty() {
        return Err("这台设备不支持切换分辨率".into());
    }
    let m = if exact {
        modes.contains(&(t.w, t.h)).then_some((t.w, t.h)).ok_or_else(|| format!("这台设备不支持 {}×{}", t.w, t.h))?
    } else if let Some(r) = req.filter(|r| r.mobile && r.follow) {
        // 手机 / 平板落到物理显示器：按手机画面的比例挑，字要看得清（见 fit::pick_phone_mode）
        fit::pick_phone_mode(&modes, (r.w, r.h)).ok_or("没有合适的分辨率")?
    } else {
        fit::pick_mode(&modes, (t.w, t.h)).ok_or("没有合适的分辨率")?
    };
    if crate::capture::native_size() != m {
        backend::phys_set(st, m.0, m.1)?;
    }
    st.last = Some((t.w, t.h));
    Ok(m)
}

/// 按控制端的要求设分辨率（支持多会话各自建独立副屏）
#[allow(dead_code)]
pub fn apply(want: &Want) -> Result<Option<(u32, u32)>, String> {
    apply_for(DEFAULT_KEY, want)
}

pub fn apply_for(key: &str, want: &Want) -> Result<Option<(u32, u32)>, String> {
    let mut st = STATE.lock().unwrap();
    match want {
        Want::Original => {
            #[cfg(target_os = "macos")]
            mac::set_extra(Vec::new());
            LASTS.lock().unwrap().retain(|p| p.0 != key);
            if st.sessions <= 1 {
                restore(&mut st);
            } else {
                backend::restore_windows_for(key);
                backend::virt_off_for(key);
                win_ext_release(&mut st, key);
            }
            Ok(Some(crate::capture::native_size()))
        }
        Want::Fixed(w, h) => {
            #[cfg(target_os = "macos")]
            mac::set_extra(Vec::new());
            // 控制端在虚拟屏标签上选的分辨率：限在能建的范围里，取偶数
            let (w, h) = ((*w).clamp(640, fit::MAX_LONG) & !1, (*h).clamp(480, fit::MAX_LONG) & !1);
            // Windows 把缩放固定在 100%：不管的话系统按虚拟屏尺寸自动推荐（2560×1440 是 125%），
            // 实测 125% 时远端点不准、1920×1080（100%）正常，根因还在查（见 displays::check_landing）。
            // 手动选分辨率本来就是想要更多像素，100% 也最合这个意思；会话结束时缩放随虚拟屏一起还原
            let t = Target { w, h, hidpi: cfg!(windows) && backend::hidpi_ok(), scale: if cfg!(windows) { 100 } else { 0 } };
            set_size_for(&mut st, key, t, true, None).map(Some)
        }
        Want::Fit(req) => {
            // 手机的虚拟屏 / 无线副屏：各档尺寸一起登记进模式表，之后换档不重建屏；别的情况清掉，免得混进上一台设备的档位
            #[cfg(target_os = "macos")]
            mac::set_extra(if (req.mobile && req.follow) || req.extend { fit::tier_targets(req) } else { Vec::new() });
            // 2 倍高清：macOS 系统自带；Windows 靠调虚拟屏的缩放，只给高分屏的控制端（手机、平板、Retina 屏）
            let hi = backend::hidpi_ok() && (cfg!(target_os = "macos") || req.dpr >= 1.5);
            let t = fit::target_on(req, hi);
            // Windows：手机 / 平板 / 高分屏副屏按设备原生像素建屏，缩放跟着调高（见 fit::native_scaled）
            #[cfg(windows)]
            let t = if hi && ((req.mobile && req.follow) || req.extend) { fit::native_scaled(req, t) } else { t };
            let prev = LASTS.lock().unwrap().iter().find(|p| p.0 == key).map(|p| p.1);
            // 和上次几乎一样、屏也还在：不用再设。但仍然回一声，让会话切到自己的虚拟屏并把屏幕信息发给控制端——
            // 不然重连、或者手动切到别的屏之后，再发同样的要求就回不来了
            if prev.is_some_and(|l| fit::nearly_same(l, (t.w, t.h))) && backend::virt_has(&backend::virt_key(key, req.extend)) {
                if req.extend {
                    backend::set_origin_for(key, req.pos, req.align);
                }
                return Ok(prev);
            }
            let mut r = set_size_for(&mut st, key, t, false, Some(req));
            // Windows：屏按 2 倍像素建好了、缩放却没调上（系统不让）——字只有一半大，退回 1 倍的算法再设一次
            if r.is_ok() && hi && !backend::hidpi_ok() {
                log::warn!("虚拟屏缩放调不了，改按 1 倍重新建屏");
                r = set_size_for(&mut st, key, fit::target_on(req, false), false, Some(req));
            }
            // 换了分辨率屏的大小变了：每次都重新摆一遍（Windows 换分辨率时左上角不动，放在左侧 / 上方的会和主屏叠上）
            if r.is_ok() && req.extend {
                backend::set_origin_for(key, req.pos, req.align);
            }
            r.map(Some)
        }
    }
}

pub fn release_key(key: &str) {
    LASTS.lock().unwrap().retain(|p| p.0 != key);
    let mut st = STATE.lock().unwrap();
    if st.sessions > 1 {
        // 别的会话还在：只拆这个会话自己的屏（先把铺在上面的窗口放回原位）；公用的那块留着
        backend::restore_windows_for(key);
        backend::virt_off_for(key);
        win_ext_release(&mut st, key);
    }
}

/// 用户手动开关虚拟屏（有物理屏时也开：macOS 是一块独立的扩展屏，Windows 把它设成主屏）
pub fn set_manual(on: bool) -> Result<(), String> {
    let mut st = STATE.lock().unwrap();
    if on {
        backend::supported()?;
        let (w, h) = st.last.unwrap_or_else(crate::capture::native_size);
        let t = Target { w: w.clamp(640, fit::MAX_LONG) & !7, h: h.clamp(480, fit::MAX_LONG) & !7, hidpi: false, scale: 0 };
        let was = backend::virt_active();
        backend::virt_set(t)?;
        st.manual = true;
        st.ours |= !was;
    } else {
        st.manual = false;
        // 拆屏之前把挪过去的窗口放回原位（不管是不是我们开的屏，记录都清掉）
        crate::winplace::restore_moved();
        // 不是本进程开的也拆：被控端异常退出重启后不记得之前开过，用户点了 × 就是不要它（还接着物理屏时才拆，不然会没屏可看）
        if (st.ours || (backend::virt_active() && backend::has_physical())) && backend::virt_off() {
            st.ours = false;
        }
        st.last = None;
    }
    Ok(())
}

/// 安装虚拟屏驱动（Windows；先找本地随包带的驱动，没有再从我们的服务器下载）
pub fn install() -> Result<(), String> {
    #[cfg(all(windows, not(feature = "win7")))]
    {
        // 经桥上线的设备要经桥去取；直连服务器的（多数情况）实际地址是空的，用配置里的服务器
        let eff = crate::signaling::effective_server();
        let server = if eff.is_empty() { crate::config::read().server } else { eff };
        return backend::install(&server);
    }
    #[allow(unreachable_code)]
    backend::supported()
}

/// 命令行自测：`--vdisplay-test 宽 高 [hidpi] [mirror]`
pub fn selftest(args: &[String]) -> Result<String, String> {
    let n = |i: usize, d: u32| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    let (w, h) = (n(0, 1920), n(1, 1080));
    let (hidpi, mirror) = (args.iter().any(|a| a == "hidpi"), args.iter().any(|a| a == "mirror"));
    let t = fit::target(&FitReq { w: w as f64, h: h as f64, dpr: 1.0, mobile: false, portrait: false, follow: false, space: 1.0, extend: false, pos: fit::Pos::Right, align: 0.5, virt: false });
    #[cfg(target_os = "macos")]
    return mac::selftest(t.w, t.h, hidpi, mirror);
    #[allow(unreachable_code)]
    {
        let _ = (t, hidpi, mirror);
        backend::supported().map(|_| format!("支持：{}，已装：{}，有物理屏：{}，虚拟屏在用：{}", true, backend::installed(), backend::has_physical(), backend::virt_active()))
    }
}

/// 锁屏时能不能先关掉虚拟屏、回主屏：要有物理屏，且虚拟屏不是用户手动开的
/// 盯着备用的虚拟屏：没有会话、屏幕又解锁了（本机有人在用）就拆掉它。
/// 连续两次（隔 3 秒）都是这样才拆：断开后锁屏是异步的，刚留下的那一瞬间屏幕可能还没锁上
#[cfg(target_os = "macos")]
fn park_watch() {
    static ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ON.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let mut idle = 0;
        while mac::has_parked() {
            std::thread::sleep(std::time::Duration::from_secs(3));
            let free = STATE.lock().map(|st| st.sessions == 0).unwrap_or(false) && !screen_locked();
            idle = if free { idle + 1 } else { 0 };
            if idle >= 2 {
                mac::unpark("本机已解锁、没有远控");
            }
        }
        ON.store(false, std::sync::atomic::Ordering::SeqCst);
    });
}

fn lock_hold_ok() -> bool {
    !STATE.lock().unwrap().manual && backend::has_physical()
}

/// 探测系统肯给多小的 2 倍高清模式（`--vd-probe`），见 mac.rs 的 probe
#[cfg(target_os = "macos")]
pub fn mac_probe(args: &[String]) -> String {
    mac::probe(args)
}

/// 辅助进程入口（`--vd-mode`），见 mac.rs 的 helper_main
#[cfg(target_os = "macos")]
pub fn mac_helper(args: &[String]) -> String {
    mac::helper_main(args)
}

/// 被控端查不到模式时，我们的虚拟屏的实际像素（见 mac.rs 的 pixel_size）
pub fn virt_pixels(id: u32, pts: (f64, f64)) -> Option<(u32, u32)> {
    #[cfg(target_os = "macos")]
    return mac::pixel_size(id, pts);
    #[allow(unreachable_code)]
    {
        let _ = (id, pts);
        None
    }
}

/// 屏幕是不是锁着（macOS：登录窗口 / 锁屏界面在前台）。别的系统返回 false
pub fn screen_locked() -> bool {
    #[cfg(target_os = "macos")]
    {
        use core_foundation::base::{CFType, TCFType};
        use core_foundation::dictionary::CFDictionary;
        use core_foundation::string::CFString;
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGSessionCopyCurrentDictionary() -> core_foundation::dictionary::CFDictionaryRef;
        }
        unsafe {
            let d = CGSessionCopyCurrentDictionary();
            if d.is_null() {
                return false;
            }
            let d: CFDictionary<CFString, CFType> = CFDictionary::wrap_under_create_rule(d);
            return d
                .find(CFString::from_static_string("CGSSessionScreenIsLocked"))
                .and_then(|v| v.downcast::<core_foundation::boolean::CFBoolean>())
                .is_some_and(|b| b.into());
        }
    }
    #[allow(unreachable_code)]
    false
}

/// 每个带画面的会话一个：收控制端的分辨率要求，防抖后去设（两次切换至少隔 1 秒），会话结束恢复
pub struct Follower {
    tx: std::sync::Arc<watch::Sender<Option<Want>>>,
}

impl Follower {
    /// `notify(错误)`：设完之后调用，好把新的屏幕信息发给控制端
    pub fn start(key: String, notify: impl Fn(Option<String>) + Send + Sync + 'static) -> Self {
        let (tx, mut rx) = watch::channel::<Option<Want>>(None);
        tokio::spawn(async move {
            let _ = tokio::task::spawn_blocking(session_begin).await;
            let mut last = Instant::now() - Duration::from_secs(10);
            // 控制端最近一次的要求；held：锁屏中先压着虚拟屏，停在主屏让人看得到解锁框
            let mut cur: Option<Want> = None;
            let mut held = false;
            // 锁屏压屏时把铺在虚拟屏上的窗口暂存了：解锁重建后要铺回去
            let mut stashed = false;
            loop {
                let changed = if held {
                    tokio::select! {
                        r = rx.changed() => Some(r.is_ok()),
                        _ = tokio::time::sleep(Duration::from_secs(1)) => None,
                    }
                } else {
                    Some(rx.changed().await.is_ok())
                };
                match changed {
                    Some(false) => break,
                    Some(true) => {
                        // 被控端两次切换至少间隔 1 秒；这期间来的新要求只留最后一个
                        let wait = Duration::from_secs(1).saturating_sub(last.elapsed());
                        if !wait.is_zero() {
                            tokio::time::sleep(wait).await;
                        }
                        cur = rx.borrow_and_update().clone();
                    }
                    None => {}
                }
                let Some(mut want) = cur.clone() else { continue };
                // 锁屏时解锁框只在主屏上：虚拟屏先不开（开着的先关掉），解锁后再按要求开
                // 只在有物理主屏、又不是手动开的虚拟屏时才压：没接显示器的机器锁屏框就在虚拟屏上，拆了反而什么都看不到
                if matches!(want, Want::Fit(_)) && tokio::task::spawn_blocking(|| screen_locked() && lock_hold_ok()).await.unwrap_or(false) {
                    // 已经回到主屏了：锁屏期间新来的要求只记下，解锁后按最新的开
                    if held {
                        continue;
                    }
                    log::info!("屏幕锁着，先看主屏，解锁后再开虚拟屏");
                    held = true;
                    stashed = true;
                    want = Want::Original;
                } else if held {
                    held = false;
                    if matches!(want, Want::Fit(_)) {
                        log::info!("已解锁，开虚拟屏");
                    }
                }
                let k = key.clone();
                // 压屏：铺在虚拟屏上的窗口先放回原位、名单留着（拆屏那一步就没东西可放了）；
                // 解锁后屏重建好了，按名单铺回去。不是压屏引起的“原始分辨率”/ 重建失败：名单作废
                let (stash, unstash, forget) = (held, stashed && !held && matches!(want, Want::Fit(_)), stashed && !held);
                if !held {
                    stashed = false;
                }
                let r = tokio::task::spawn_blocking(move || {
                    if stash {
                        if let Some(d) = dedicated_display_for(&k) {
                            crate::winplace::stash_moved(&d);
                        }
                    }
                    let r = apply_for(&k, &want);
                    if forget {
                        match (&r, dedicated_display_for(&k)) {
                            (Ok(_), Some(d)) if unstash => crate::winplace::unstash_moved(&d),
                            _ => crate::winplace::drop_stash(),
                        }
                    }
                    r
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
                match r {
                    Ok(None) => {}
                    Ok(Some((w, h))) => {
                        last = Instant::now();
                        log::info!("远端分辨率：{w}x{h}");
                        notify(None);
                    }
                    Err(e) => {
                        last = Instant::now();
                        log::warn!("切换远端分辨率失败：{e}");
                        notify(Some(e));
                    }
                }
            }
            let k = key.clone();
            let _ = tokio::task::spawn_blocking(move || {
                release_key(&k);
                session_end();
            })
            .await;
        });
        Self { tx: std::sync::Arc::new(tx) }
    }

    pub fn want(&self, w: Want) {
        self.tx.send_replace(Some(w));
    }

    /// 给后台任务用的弱引用：会话结束（Follower 放掉）后就失效，不会推迟 session_end，也不会在断开后再换档
    pub fn downgrade(&self) -> FollowerWeak {
        FollowerWeak(std::sync::Arc::downgrade(&self.tx))
    }
}

#[derive(Clone)]
#[allow(dead_code)] // 以前用来自动换“显示大小”，现在只传给 grow_for_window 占位
pub struct FollowerWeak(std::sync::Weak<watch::Sender<Option<Want>>>);

