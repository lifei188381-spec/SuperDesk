//! 被控静音：远控期间把这台电脑的扬声器静音（远程声音照样采集、传给控制端），最后一个远控结束时恢复原状。
//! - Windows：默认播放设备的 IAudioEndpointVolume::SetMute
//! - macOS：默认输出设备的 kAudioDevicePropertyMute
//! 注意：静音期间控制端的麦克风在这台电脑上也不会外放。
use std::sync::Mutex;

/// 静音前的状态（None 表示不是我们静的音，不用恢复）
static SAVED: Mutex<Option<bool>> = Mutex::new(None);

/// 静音 / 取消静音。第一次静音时记下原来的状态，`restore` 时还原
pub fn set(on: bool) -> Result<(), String> {
    let mut saved = SAVED.lock().unwrap();
    if on {
        let was = platform::get()?;
        if saved.is_none() {
            *saved = Some(was);
        }
        platform::set(true)?;
        log::info!("被控静音：已静音（原来{}）", if was { "就是静音" } else { "有声音" });
    } else {
        platform::set(false)?;
        *saved = None;
        log::info!("被控静音：已恢复声音");
    }
    Ok(())
}

/// 远控都结束了：还原成静音前的样子
pub fn restore() {
    let was = SAVED.lock().unwrap().take();
    if let Some(was) = was {
        if let Err(e) = platform::set(was) {
            log::warn!("恢复声音失败：{e}");
        } else {
            log::info!("被控静音：远控结束，声音已还原");
        }
    }
}

pub fn active() -> bool {
    SAVED.lock().unwrap().is_some()
}

#[cfg(windows)]
mod platform {
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

    fn endpoint() -> Result<IAudioEndpointVolume, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|e| format!("没有默认的声音输出设备：{e}"))?;
            dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).map_err(|e| e.to_string())
        }
    }
    pub fn get() -> Result<bool, String> {
        unsafe { endpoint()?.GetMute().map(|b| b.as_bool()).map_err(|e| e.to_string()) }
    }
    pub fn set(on: bool) -> Result<(), String> {
        unsafe { endpoint()?.SetMute(on, std::ptr::null()).map_err(|e| e.to_string()) }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::c_void;
    #[repr(C)]
    struct Addr {
        selector: u32,
        scope: u32,
        element: u32,
    }
    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectGetPropertyData(obj: u32, addr: *const Addr, qsize: u32, qdata: *const c_void, size: *mut u32, data: *mut c_void) -> i32;
        fn AudioObjectSetPropertyData(obj: u32, addr: *const Addr, qsize: u32, qdata: *const c_void, size: u32, data: *const c_void) -> i32;
    }
    const fn fourcc(s: &[u8; 4]) -> u32 {
        ((s[0] as u32) << 24) | ((s[1] as u32) << 16) | ((s[2] as u32) << 8) | s[3] as u32
    }
    fn device() -> Result<u32, String> {
        let a = Addr { selector: fourcc(b"dOut"), scope: fourcc(b"glob"), element: 0 };
        let (mut id, mut size) = (0u32, 4u32);
        let r = unsafe { AudioObjectGetPropertyData(1, &a, 0, std::ptr::null(), &mut size, &mut id as *mut u32 as *mut c_void) };
        if r != 0 || id == 0 {
            return Err(format!("没有默认的声音输出设备（{r}）"));
        }
        Ok(id)
    }
    const MUTE: Addr = Addr { selector: fourcc(b"mute"), scope: fourcc(b"outp"), element: 0 };
    pub fn get() -> Result<bool, String> {
        let (mut v, mut size) = (0u32, 4u32);
        let r = unsafe { AudioObjectGetPropertyData(device()?, &MUTE, 0, std::ptr::null(), &mut size, &mut v as *mut u32 as *mut c_void) };
        if r != 0 {
            return Err(format!("这个输出设备不支持静音（{r}）"));
        }
        Ok(v != 0)
    }
    pub fn set(on: bool) -> Result<(), String> {
        let v: u32 = on as u32;
        let r = unsafe { AudioObjectSetPropertyData(device()?, &MUTE, 0, std::ptr::null(), 4, &v as *const u32 as *const c_void) };
        if r != 0 {
            return Err(format!("这个输出设备不支持静音（{r}）"));
        }
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    pub fn get() -> Result<bool, String> {
        Err("不支持".into())
    }
    pub fn set(_on: bool) -> Result<(), String> {
        Err("不支持".into())
    }
}
