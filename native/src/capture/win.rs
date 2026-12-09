//! Windows 显示器信息；以及软件兜底流水线用的 I420 采集器（xcap 定时截屏）
use windows::core::PCWSTR;
use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};

/// 主显示器当前分辨率（物理像素，不受缩放比例影响）
pub fn native_size() -> (u32, u32) {
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    if unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() && dm.dmPelsWidth > 0 {
        (dm.dmPelsWidth, dm.dmPelsHeight)
    } else {
        (1920, 1080)
    }
}

/// 主显示器支持的分辨率（去重，从大到小），给界面的下拉用：只留最大的 30 个。
/// 只有一种时说明换不了（比如没接显示器、用的是基本显示驱动）
pub fn modes() -> Vec<(u32, u32)> {
    let mut out = all_modes();
    out.truncate(30);
    out
}

/// 主显示器支持的全部分辨率（去重，从大到小，不截断）：切分辨率时按这份核对——
/// 手机用的小分辨率（比如虚拟屏上的 800×1728）排在后面，截断了会被当成“不支持”
pub fn all_modes() -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for i in 0..4096u32 {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !unsafe { EnumDisplaySettingsW(PCWSTR::null(), windows::Win32::Graphics::Gdi::ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }.as_bool() {
            break;
        }
        let m = (dm.dmPelsWidth, dm.dmPelsHeight);
        if dm.dmBitsPerPel >= 32 && m.0 >= 800 && m.1 >= 600 && !out.contains(&m) {
            out.push(m);
        }
    }
    out.sort_by(|a, b| (b.0 * b.1, b.0).cmp(&(a.0 * a.1, a.0)));
    out
}

/// 把主显示器切到指定分辨率（只接受系统列出来的）。写进系统设置，重启后保持
pub fn set_mode(w: u32, h: u32) -> Result<(), String> {
    use windows::Win32::Graphics::Gdi::{ChangeDisplaySettingsExW, CDS_TEST, CDS_UPDATEREGISTRY, DISP_CHANGE_SUCCESSFUL, DM_PELSHEIGHT, DM_PELSWIDTH};
    if native_size() == (w, h) {
        return Ok(());
    }
    if !all_modes().contains(&(w, h)) {
        return Err(format!("这台设备不支持 {w}×{h}"));
    }
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    dm.dmPelsWidth = w;
    dm.dmPelsHeight = h;
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
    // 改显示设置的线程要在当前的输入桌面上（锁屏 / 登录界面时是另一个桌面，留在原桌面上改会被系统拒绝）
    crate::winutil::attach_input_desktop();
    unsafe {
        let t = ChangeDisplaySettingsExW(PCWSTR::null(), Some(&dm), None, CDS_TEST, None);
        if t != DISP_CHANGE_SUCCESSFUL {
            return Err(format!("系统不接受 {w}×{h}（代码 {}）", t.0));
        }
        // 远控时摘掉了物理屏（见 vdisplay::blank）：主屏就是虚拟屏，改分辨率不写进系统的显示配置库
        let flags = if crate::vdisplay::physical_detached() { windows::Win32::Graphics::Gdi::CDS_TYPE(0) } else { CDS_UPDATEREGISTRY };
        let r = ChangeDisplaySettingsExW(PCWSTR::null(), Some(&dm), None, flags, None);
        if r != DISP_CHANGE_SUCCESSFUL {
            return Err(format!("切换分辨率失败（代码 {}）", r.0));
        }
    }
    Ok(())
}

#[cfg(feature = "software-fallback")]
pub use capturer::WinCapturer;

#[cfg(feature = "software-fallback")]
mod capturer {
    use super::super::soft::{rgba_to_i420, Capturer, Frame};
    use std::time::{Duration, Instant};
    use xcap::Monitor;

    fn primary() -> Option<Monitor> {
        let all = Monitor::all().ok()?;
        let idx = all.iter().position(|m| m.is_primary().unwrap_or(false)).unwrap_or(0);
        all.into_iter().nth(idx)
    }

    pub struct WinCapturer {
        monitor: Monitor,
        width: usize,
        height: usize,
        interval: Duration,
        next_at: Instant,
    }

    impl WinCapturer {
        pub fn new(width: u32, height: u32, fps: u32) -> anyhow::Result<Self> {
            let monitor = primary().ok_or_else(|| anyhow::anyhow!("没有可采集的显示器"))?;
            Ok(Self {
                monitor,
                width: width as usize,
                height: height as usize,
                interval: Duration::from_secs_f64(1.0 / fps.max(1) as f64),
                next_at: Instant::now(),
            })
        }
    }

    impl Capturer for WinCapturer {
        fn next_frame(&mut self, _timeout: Duration) -> Option<Frame> {
            let now = Instant::now();
            if self.next_at > now {
                std::thread::sleep(self.next_at - now);
            }
            self.next_at = Instant::now() + self.interval;
            let img = match self.monitor.capture_image() {
                Ok(i) => i,
                Err(e) => {
                    log::warn!("截屏失败：{e}");
                    return None;
                }
            };
            let (sw, sh) = (img.width() as usize, img.height() as usize);
            Some(rgba_to_i420(img.as_raw(), sw, sh, sw * 4, false, self.width, self.height))
        }
    }
}
