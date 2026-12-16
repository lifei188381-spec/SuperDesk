//! Windows 摄像头（会议图层的摄像头小窗用，在遮罩子进程里跑，见 overlay_win.rs）。
//! Media Foundation 的 Source Reader 取默认摄像头，让它自己转成 RGB32，一帧帧交出去。
//! 几个入口函数用到时才加载：没装 Media Foundation 的系统（Windows Server、N 版）照常运行，只是没有摄像头（见 video/win_mf.rs 的说明）
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{s, w, Interface, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

/// 一帧画面：自上而下的 BGRA（不透明）
pub struct Frame {
    pub px: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

fn sym(lib: PCWSTR, name: PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe {
        let m = LoadLibraryW(lib).ok()?;
        GetProcAddress(HMODULE(m.0), name)
    }
}

const FIRST_VIDEO: u32 = 0xFFFF_FFFC; // MF_SOURCE_READER_FIRST_VIDEO_STREAM
const E_ACCESSDENIED: i32 = 0x8007_0005u32 as i32;

/// 打开默认摄像头。成功后在独立线程里取帧，每帧交给 on_frame，stop 置位就关掉摄像头退出。
/// 失败时返回原因：unsupported（系统没有 Media Foundation）/ none（没有摄像头）/ denied（系统设置里不让用摄像头）/ busy（打不开）
pub fn start(stop: Arc<AtomicBool>, on_frame: impl Fn(Frame) + Send + 'static) -> Result<(), &'static str> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("meet-cam".into())
        .spawn(move || unsafe {
            let reader = match open() {
                Ok(r) => {
                    let _ = tx.send(Ok(()));
                    r
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let (mut w, mut h, mut stride) = size_of(&reader);
            while !stop.load(Ordering::Relaxed) {
                let (mut flags, mut sample) = (0u32, None::<IMFSample>);
                if reader.ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample)).is_err() {
                    log::warn!("会议图层：摄像头读不出画面了");
                    break;
                }
                // MF_SOURCE_READERF_ENDOFSTREAM / ERROR
                if flags & 0x2 != 0 || flags & 0x1 != 0 {
                    break;
                }
                // MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED：分辨率变了
                if flags & 0x20 != 0 {
                    (w, h, stride) = size_of(&reader);
                }
                let Some(sample) = sample else { continue };
                if let Some(f) = copy_frame(&sample, w, h, stride) {
                    on_frame(f);
                }
            }
            drop(reader);
        })
        .map_err(|_| "busy")?;
    rx.recv().unwrap_or(Err("busy"))
}

unsafe fn open() -> Result<IMFSourceReader, &'static str> {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let startup = sym(w!("mfplat.dll"), s!("MFStartup")).ok_or("unsupported")?;
    let create_attrs = sym(w!("mfplat.dll"), s!("MFCreateAttributes")).ok_or("unsupported")?;
    let create_type = sym(w!("mfplat.dll"), s!("MFCreateMediaType")).ok_or("unsupported")?;
    let enum_sources = sym(w!("mf.dll"), s!("MFEnumDeviceSources")).ok_or("unsupported")?;
    let create_reader = sym(w!("mfreadwrite.dll"), s!("MFCreateSourceReaderFromMediaSource")).ok_or("unsupported")?;
    let startup: unsafe extern "system" fn(u32, u32) -> HRESULT = std::mem::transmute(startup);
    let create_attrs: unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT = std::mem::transmute(create_attrs);
    let create_type: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT = std::mem::transmute(create_type);
    let enum_sources: unsafe extern "system" fn(*mut c_void, *mut *mut *mut c_void, *mut u32) -> HRESULT = std::mem::transmute(enum_sources);
    let create_reader: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT = std::mem::transmute(create_reader);
    // MF_VERSION（0x0002_0070），MFSTARTUP_LITE（1）
    startup(0x0002_0070, 1).ok().map_err(|_| "unsupported")?;

    let attrs = {
        let mut p = std::ptr::null_mut();
        create_attrs(&mut p, 1).ok().map_err(|_| "busy")?;
        IMFAttributes::from_raw(p)
    };
    attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID).map_err(|_| "busy")?;
    let (mut list, mut n) = (std::ptr::null_mut::<*mut c_void>(), 0u32);
    enum_sources(attrs.as_raw(), &mut list, &mut n).ok().map_err(|_| "busy")?;
    if list.is_null() || n == 0 {
        if !list.is_null() {
            CoTaskMemFree(Some(list as *const c_void));
        }
        return Err("none");
    }
    let devs: Vec<IMFActivate> = (0..n as usize).map(|i| IMFActivate::from_raw(*list.add(i))).collect();
    CoTaskMemFree(Some(list as *const c_void));
    let source: IMFMediaSource = devs[0].ActivateObject().map_err(|e| if e.code().0 == E_ACCESSDENIED { "denied" } else { "busy" })?;

    // 让 Source Reader 自己把摄像头的格式（多是 NV12 / MJPG / YUY2）转成 RGB32
    let rattrs = {
        let mut p = std::ptr::null_mut();
        create_attrs(&mut p, 1).ok().map_err(|_| "busy")?;
        IMFAttributes::from_raw(p)
    };
    rattrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1).map_err(|_| "busy")?;
    let reader = {
        let mut p = std::ptr::null_mut();
        create_reader(source.as_raw(), rattrs.as_raw(), &mut p).ok().map_err(|e| if e.code().0 == E_ACCESSDENIED { "denied" } else { "busy" })?;
        IMFSourceReader::from_raw(p)
    };
    let mt = {
        let mut p = std::ptr::null_mut();
        create_type(&mut p).ok().map_err(|_| "busy")?;
        IMFMediaType::from_raw(p)
    };
    mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|_| "busy")?;
    mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(|_| "busy")?;
    reader.SetCurrentMediaType(FIRST_VIDEO, None, &mt).map_err(|_| "busy")?;
    // 先读一帧确认真的能出画面（摄像头被别的程序独占、隐私设置拦着时多在这里失败）
    let mut flags = 0u32;
    let mut sample = None::<IMFSample>;
    reader.ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample)).map_err(|e| if e.code().0 == E_ACCESSDENIED { "denied" } else { "busy" })?;
    if flags & 0x2 != 0 {
        return Err("busy");
    }
    Ok(reader)
}

/// 当前输出的宽、高、行跨度（负数 = 自下而上）
unsafe fn size_of(reader: &IMFSourceReader) -> (u32, u32, i32) {
    let Ok(mt) = reader.GetCurrentMediaType(FIRST_VIDEO) else { return (0, 0, 0) };
    let fs = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
    let (w, h) = ((fs >> 32) as u32, fs as u32);
    // RGB 格式没写行跨度时按惯例是自下而上
    let stride = mt.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|v| v as i32).unwrap_or(-(w as i32 * 4));
    (w, h, stride)
}

unsafe fn copy_frame(sample: &IMFSample, w: u32, h: u32, stride: i32) -> Option<Frame> {
    if w == 0 || h == 0 {
        return None;
    }
    let buf = sample.ConvertToContiguousBuffer().ok()?;
    let row = w as usize * 4;
    let mut px = vec![0u8; row * h as usize];
    // 二维缓冲区自己知道第一行在哪、行跨度多少（正负都可能）
    if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
        let (mut p, mut pitch) = (std::ptr::null_mut::<u8>(), 0i32);
        if b2.Lock2D(&mut p, &mut pitch).is_ok() {
            for y in 0..h as usize {
                let src = p.offset(y as isize * pitch as isize);
                std::ptr::copy_nonoverlapping(src, px.as_mut_ptr().add(y * row), row);
            }
            let _ = b2.Unlock2D();
            opaque(&mut px);
            return Some(Frame { px, w, h });
        }
    }
    let (mut p, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
    buf.Lock(&mut p, None, Some(&mut len)).ok()?;
    let pitch = stride.unsigned_abs() as usize;
    if (len as usize) < pitch * (h as usize - 1) + row {
        let _ = buf.Unlock();
        return None;
    }
    for y in 0..h as usize {
        let sy = if stride < 0 { h as usize - 1 - y } else { y };
        std::ptr::copy_nonoverlapping(p.add(sy * pitch), px.as_mut_ptr().add(y * row), row);
    }
    let _ = buf.Unlock();
    opaque(&mut px);
    Some(Frame { px, w, h })
}

/// RGB32 的第四个字节没有意义，填成不透明
fn opaque(px: &mut [u8]) {
    for a in px.iter_mut().skip(3).step_by(4) {
        *a = 255;
    }
}
