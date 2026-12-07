//! 原生解码的 macOS 部分：VideoToolbox 解码（H.265 / H.264，含 4:4:4）→ BGRA 的 IOSurface → CALayer 显示。
//!
//! 为什么要自己解：WKWebView（Safari 内核）的 WebCodecs 会把 4:4:4 悄悄转成 4:2:0，页面上也没有把解出来的帧交给
//! <video> 的接口（没有 MediaStreamTrackGenerator），真彩在 Mac 客户端里就一直“缺少接口”。VideoToolbox 自己解 4:4:4 是完整的
//! （实测 1 像素宽的红蓝竖条解完仍是纯红 / 纯蓝），要它直接输出 BGRA，颜色转换也是系统按完整色度做的。
//!
//! 显示：在远控窗口的 WKWebView 里垫一个最底层的子视图（图层宿主），解出来的 IOSurface 直接设成它里面那个图层的内容；
//! WKWebView 不画底色，页面把画面区域设成透明（见 web/h265wc.js 的 NDEC_CSS），于是工具栏、菜单照旧盖在画面上面。
//! 图层的位置跟着页面报来的画面元素位置走（rect，物理像素 + 页面的缩放比例）。
//!
//! 线程：VideoToolbox 同步解码，回调就在解码线程上；图层的改动在解码线程上用显式的 CATransaction 提交（Core Animation 允许），
//! 只有建 / 拆视图回到主线程做。
use super::Msg;
use anyhow::{anyhow, bail, Result};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use serde_json::json;
use std::collections::VecDeque;
use std::ffi::{c_void, CString};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

type CFTypeRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    w: f64,
    h: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}
/// CGColorRef（发消息时要带对类型编码）
#[repr(transparent)]
#[derive(Clone, Copy)]
struct CGColorRef(*mut c_void);
unsafe impl objc2::Encode for CGColorRef {
    const ENCODING: objc2::Encoding = objc2::Encoding::Pointer(&objc2::Encoding::Struct("CGColor", &[]));
}

unsafe impl objc2::Encode for CGRect {
    const ENCODING: objc2::Encoding =
        objc2::Encoding::Struct("CGRect", &[objc2::Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]), objc2::Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING])]);
}

type OutputCallback = extern "C" fn(*mut c_void, *mut c_void, i32, u32, *mut c_void, CMTime, CMTime);

#[repr(C)]
struct CallbackRecord {
    cb: OutputCallback,
    refcon: *mut c_void,
}

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    fn VTDecompressionSessionCreate(alloc: CFTypeRef, fmt: CFTypeRef, spec: CFTypeRef, attrs: CFTypeRef, cb: *const CallbackRecord, out: *mut CFTypeRef) -> i32;
    fn VTDecompressionSessionDecodeFrame(s: CFTypeRef, sb: CFTypeRef, flags: u32, refcon: *mut c_void, info: *mut u32) -> i32;
    fn VTDecompressionSessionInvalidate(s: CFTypeRef);
    fn VTSessionCopyProperty(s: CFTypeRef, key: CFTypeRef, alloc: CFTypeRef, out: *mut CFTypeRef) -> i32;
    fn VTSessionSetProperty(s: *mut c_void, key: CFTypeRef, v: CFTypeRef) -> i32;
    fn VTIsHardwareDecodeSupported(codec: u32) -> u8;
    static kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder: CFTypeRef;
    static kVTDecompressionPropertyKey_RealTime: CFTypeRef;
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        alloc: CFTypeRef,
        n: usize,
        ptrs: *const *const u8,
        sizes: *const usize,
        nal_len: i32,
        ext: CFTypeRef,
        out: *mut CFTypeRef,
    ) -> i32;
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(alloc: CFTypeRef, n: usize, ptrs: *const *const u8, sizes: *const usize, nal_len: i32, out: *mut CFTypeRef) -> i32;
    fn CMVideoFormatDescriptionGetPresentationDimensions(fmt: CFTypeRef, use_par: u8, use_clean_aperture: u8) -> CGSize;
    fn CMBlockBufferCreateWithMemoryBlock(
        alloc: CFTypeRef,
        mem: *mut c_void,
        len: usize,
        block_alloc: CFTypeRef,
        custom: *const c_void,
        off: usize,
        data_len: usize,
        flags: u32,
        out: *mut CFTypeRef,
    ) -> i32;
    fn CMBlockBufferReplaceDataBytes(src: *const c_void, bb: CFTypeRef, off: usize, len: usize) -> i32;
    fn CMSampleBufferCreateReady(
        alloc: CFTypeRef,
        bb: CFTypeRef,
        fmt: CFTypeRef,
        n: isize,
        ntiming: isize,
        timing: *const c_void,
        nsizes: isize,
        sizes: *const usize,
        out: *mut CFTypeRef,
    ) -> i32;
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVPixelBufferGetIOSurface(pb: *mut c_void) -> *mut c_void;
    fn CVPixelBufferGetWidth(pb: *mut c_void) -> usize;
    fn CVPixelBufferGetHeight(pb: *mut c_void) -> usize;
    fn CVPixelBufferLockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(pb: *mut c_void) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(pb: *mut c_void) -> usize;
    static kCVPixelBufferPixelFormatTypeKey: CFTypeRef;
    static kCVPixelBufferIOSurfacePropertiesKey: CFTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFBooleanGetValue(b: CFTypeRef) -> u8;
    fn CFNumberCreate(alloc: CFTypeRef, ty: isize, v: *const c_void) -> CFTypeRef;
    fn CFDictionaryCreate(alloc: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, n: isize, kcb: *const c_void, vcb: *const c_void) -> CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFBooleanTrue: CFTypeRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGColorCreateGenericGray(gray: f64, alpha: f64) -> *mut c_void;
}

fn cf_dict(keys: &[CFTypeRef], values: &[CFTypeRef]) -> CFTypeRef {
    unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            keys.len() as isize,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        )
    }
}

const HEVC: u32 = u32::from_be_bytes(*b"hvc1");

/// 系统有没有 VideoToolbox 的 H.265 解码（Apple 芯片和近几年的 Intel Mac 都有硬解）
pub fn available() -> bool {
    unsafe { VTIsHardwareDecodeSupported(HEVC) != 0 }
}

// ---------------- 码流拆分 ----------------

/// Annex-B 拆成一个个 NAL（不含起始码，去掉尾部补的 0）
fn nals(au: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= au.len() {
        if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut e = if k + 1 < starts.len() { starts[k + 1] - 3 } else { au.len() };
        while e > s && au[e - 1] == 0 {
            e -= 1;
        }
        if e > s {
            out.push(&au[s..e]);
        }
    }
    out
}

/// 参数集（H.265：VPS / SPS / PPS；H.264：SPS / PPS）和要送去解码的 NAL
fn split(au: &[u8], h264: bool) -> (Vec<Vec<u8>>, Vec<&[u8]>) {
    let (mut ps, mut body) = (Vec::new(), Vec::new());
    for n in nals(au) {
        if h264 {
            match n[0] & 0x1f {
                7 | 8 => ps.push(n.to_vec()),
                9 => {} // 访问单元分隔符
                _ => body.push(n),
            }
        } else {
            match (n[0] >> 1) & 0x3f {
                32..=34 => ps.push(n.to_vec()),
                35 => {}
                _ => body.push(n),
            }
        }
    }
    // H.265 要按 VPS、SPS、PPS 的顺序；H.264 按 SPS、PPS
    ps.sort_by_key(|n| if h264 { n[0] & 0x1f } else { (n[0] >> 1) & 0x3f });
    ps.dedup();
    (ps, body)
}

// ---------------- 解码器 ----------------

/// 解码回调里要用到的东西（地址交给 VideoToolbox 当 refcon，解码器活着它就活着）
struct Out {
    /// 显示用的图层（0 = 自测，不显示）
    layer: usize,
    /// 显示中 / 刚显示过的几帧：它们的 IOSurface 正被图层用着，不能让解码器的缓冲池拿回去重写
    keep: Mutex<VecDeque<usize>>,
    decoded: AtomicU64,
    bad: AtomicBool,
    /// 显示区域占缓冲区的比例（编码尺寸比显示尺寸大时裁掉多出来的边）
    crop: Mutex<(f64, f64)>,
}

impl Drop for Out {
    fn drop(&mut self) {
        for pb in self.keep.lock().unwrap().drain(..) {
            unsafe { CFRelease(pb as CFTypeRef) };
        }
    }
}

extern "C" fn on_frame(refcon: *mut c_void, _src: *mut c_void, status: i32, _flags: u32, image: *mut c_void, _pts: CMTime, _dur: CMTime) {
    let out = unsafe { &*(refcon as *const Out) };
    if status != 0 || image.is_null() {
        out.bad.store(true, Ordering::Relaxed);
        return;
    }
    out.decoded.fetch_add(1, Ordering::Relaxed);
    unsafe { CFRetain(image) };
    {
        let mut keep = out.keep.lock().unwrap();
        keep.push_back(image as usize);
        while keep.len() > 3 {
            let old = keep.pop_front().unwrap();
            unsafe { CFRelease(old as CFTypeRef) };
        }
    }
    if out.layer == 0 {
        return;
    }
    unsafe {
        let surf = CVPixelBufferGetIOSurface(image);
        if surf.is_null() {
            return;
        }
        let (cw, ch) = *out.crop.lock().unwrap();
        let layer = out.layer as *mut AnyObject;
        let _: () = msg_send![class!(CATransaction), begin];
        let _: () = msg_send![class!(CATransaction), setDisableActions: Bool::YES];
        let _: () = msg_send![layer, setContents: surf as *mut AnyObject];
        let _: () = msg_send![layer, setContentsRect: CGRect { x: 0.0, y: 0.0, w: cw, h: ch }];
        let _: () = msg_send![class!(CATransaction), commit];
    }
}

struct Decoder {
    session: CFTypeRef,
    fmt: CFTypeRef,
    h264: bool,
    ps: Vec<Vec<u8>>,
    out: Box<Out>,
    hw: bool,
    /// 显示尺寸
    size: (u32, u32),
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            VTDecompressionSessionInvalidate(self.session);
            CFRelease(self.session);
            CFRelease(self.fmt);
        }
    }
}

impl Decoder {
    fn new(ps: Vec<Vec<u8>>, h264: bool, layer: usize) -> Result<Decoder> {
        let ptrs: Vec<*const u8> = ps.iter().map(|p| p.as_ptr()).collect();
        let sizes: Vec<usize> = ps.iter().map(|p| p.len()).collect();
        let mut fmt: CFTypeRef = std::ptr::null();
        let st = unsafe {
            if h264 {
                CMVideoFormatDescriptionCreateFromH264ParameterSets(std::ptr::null(), ps.len(), ptrs.as_ptr(), sizes.as_ptr(), 4, &mut fmt)
            } else {
                CMVideoFormatDescriptionCreateFromHEVCParameterSets(std::ptr::null(), ps.len(), ptrs.as_ptr(), sizes.as_ptr(), 4, std::ptr::null(), &mut fmt)
            }
        };
        if st != 0 || fmt.is_null() {
            bail!("参数集不认（{st}）");
        }
        let full = unsafe { CMVideoFormatDescriptionGetPresentationDimensions(fmt, 0, 0) };
        let disp = unsafe { CMVideoFormatDescriptionGetPresentationDimensions(fmt, 0, 1) };
        let crop = if full.w > 0.0 && full.h > 0.0 { ((disp.w / full.w).min(1.0), (disp.h / full.h).min(1.0)) } else { (1.0, 1.0) };
        let out = Box::new(Out { layer, keep: Mutex::new(VecDeque::new()), decoded: AtomicU64::new(0), bad: AtomicBool::new(false), crop: Mutex::new(crop) });
        // 要 BGRA 输出、放在 IOSurface 里：图层能直接用，4:4:4 → RGB 的转换由系统按完整色度做
        let bgra = u32::from_be_bytes(*b"BGRA") as i32;
        let attrs = unsafe {
            let num = CFNumberCreate(std::ptr::null(), 3, &bgra as *const i32 as *const c_void);
            let empty = cf_dict(&[], &[]);
            let d = cf_dict(&[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferIOSurfacePropertiesKey], &[num, empty]);
            CFRelease(num);
            CFRelease(empty);
            d
        };
        let rec = CallbackRecord { cb: on_frame, refcon: &*out as *const Out as *mut c_void };
        let mut session: CFTypeRef = std::ptr::null();
        let st = unsafe { VTDecompressionSessionCreate(std::ptr::null(), fmt, std::ptr::null(), attrs, &rec, &mut session) };
        unsafe { CFRelease(attrs) };
        if st != 0 || session.is_null() {
            unsafe { CFRelease(fmt) };
            bail!("建解码器失败（{st}）");
        }
        let hw = unsafe {
            let _ = VTSessionSetProperty(session as *mut c_void, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
            let mut v: CFTypeRef = std::ptr::null();
            let ok = VTSessionCopyProperty(session, kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder, std::ptr::null(), &mut v) == 0 && !v.is_null();
            let hw = ok && CFBooleanGetValue(v) != 0;
            if !v.is_null() {
                CFRelease(v);
            }
            hw
        };
        Ok(Decoder { session, fmt, h264, ps, out, hw, size: (disp.w.round() as u32, disp.h.round() as u32) })
    }

    fn name(&self) -> String {
        format!("VideoToolbox {}", if self.h264 { "H.264" } else { "H.265" })
    }

    /// 解一帧（同步：返回时回调已经跑完）
    fn decode(&self, body: &[&[u8]]) -> Result<()> {
        let len: usize = body.iter().map(|n| n.len() + 4).sum();
        if len == 0 {
            return Ok(());
        }
        let mut buf = Vec::with_capacity(len);
        for n in body {
            buf.extend_from_slice(&(n.len() as u32).to_be_bytes());
            buf.extend_from_slice(n);
        }
        unsafe {
            let mut bb: CFTypeRef = std::ptr::null();
            if CMBlockBufferCreateWithMemoryBlock(std::ptr::null(), std::ptr::null_mut(), len, std::ptr::null(), std::ptr::null(), 0, len, 0, &mut bb) != 0 || bb.is_null() {
                bail!("申请数据块失败");
            }
            CMBlockBufferReplaceDataBytes(buf.as_ptr() as *const c_void, bb, 0, len);
            let mut sb: CFTypeRef = std::ptr::null();
            let st = CMSampleBufferCreateReady(std::ptr::null(), bb, self.fmt, 1, 0, std::ptr::null(), 1, &len, &mut sb);
            CFRelease(bb);
            if st != 0 || sb.is_null() {
                bail!("包装帧失败（{st}）");
            }
            self.out.bad.store(false, Ordering::Relaxed);
            let mut info = 0u32;
            let st = VTDecompressionSessionDecodeFrame(self.session, sb, 0, std::ptr::null_mut(), &mut info);
            CFRelease(sb);
            if st != 0 {
                bail!("解码出错（{st}）");
            }
        }
        if self.out.bad.load(Ordering::Relaxed) {
            bail!("解码器没出画面");
        }
        Ok(())
    }
}

// ---------------- 显示：WKWebView 最底下垫一个图层宿主视图 ----------------

#[derive(Clone, Copy)]
struct Ptr(usize);
unsafe impl Send for Ptr {}

fn ns_string(s: &str) -> *mut AnyObject {
    let c = CString::new(s).unwrap_or_default();
    unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
}

/// 主线程上：建宿主视图（返回 宿主视图, 画面图层）
unsafe fn attach_view(wk: *mut AnyObject) -> (Ptr, Ptr) {
    let bounds: CGRect = msg_send![wk, bounds];
    let host: *mut AnyObject = msg_send![class!(NSView), alloc];
    let host: *mut AnyObject = msg_send![host, initWithFrame: bounds];
    let root: *mut AnyObject = msg_send![class!(CALayer), layer];
    // 坐标原点放到左上角，和页面报来的位置一致
    let _: () = msg_send![root, setGeometryFlipped: Bool::YES];
    let black = CGColorCreateGenericGray(0.0, 1.0);
    let _: () = msg_send![root, setBackgroundColor: CGColorRef(black)];
    let _: () = msg_send![host, setLayer: root];
    let _: () = msg_send![host, setWantsLayer: Bool::YES];
    // 跟着 WKWebView 一起变大变小（宽、高都可伸缩）
    let _: () = msg_send![host, setAutoresizingMask: 18usize];
    let video: *mut AnyObject = msg_send![class!(CALayer), layer];
    let _: *mut AnyObject = msg_send![video, retain];
    let gravity = ns_string("resizeAspect");
    let _: () = msg_send![video, setContentsGravity: gravity];
    let _: () = msg_send![video, setHidden: Bool::YES];
    let _: () = msg_send![root, addSublayer: video];
    // 放在 WKWebView 所有子视图的最下面：网页内容画在它上面
    let _: () = msg_send![wk, addSubview: host, positioned: -1isize, relativeTo: std::ptr::null::<AnyObject>()];
    // 网页不画白底，透出下面的画面
    let no: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: Bool::NO];
    let _: () = msg_send![wk, setValue: no, forKey: ns_string("drawsBackground")];
    (Ptr(host as usize), Ptr(video as usize))
}

extern "C" {
    fn objc_initWeak(location: *mut *mut AnyObject, val: *mut AnyObject) -> *mut AnyObject;
    fn objc_loadWeakRetained(location: *mut *mut AnyObject) -> *mut AnyObject;
    fn objc_destroyWeak(location: *mut *mut AnyObject);
}

/// 对 WKWebView 的弱引用（返回的是堆上那个格子的地址，detach_view 里收回）。
/// 收尾可能排在窗口关掉之后，那时 WKWebView 已经被系统释放，直接给它发消息会崩；
/// 也不能强引用留住它：页面跟着活下去，本机这条连接不断，收尾永远等不到，
/// 关掉的窗口里远控会话一直连着（0.12.90 就是这样，被控端浮窗里攒出好几个连接）
unsafe fn weak_ref(wk: *mut AnyObject) -> Ptr {
    let slot = Box::into_raw(Box::new(std::ptr::null_mut::<AnyObject>()));
    objc_initWeak(slot, wk);
    Ptr(slot as usize)
}

unsafe fn detach_view(weak: *mut *mut AnyObject, host: *mut AnyObject, video: *mut AnyObject) {
    let _: () = msg_send![host, removeFromSuperview];
    let _: () = msg_send![host, release];
    let _: () = msg_send![video, release];
    // 窗口还在才把网页的底色改回去；已经关掉的拿到的是空
    let wk = objc_loadWeakRetained(weak);
    if !wk.is_null() {
        let yes: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: Bool::YES];
        let _: () = msg_send![wk, setValue: yes, forKey: ns_string("drawsBackground")];
        let _: () = msg_send![wk, release];
    }
    objc_destroyWeak(weak);
    drop(Box::from_raw(weak));
}

/// 一个远控窗口接上来：主线程上建好显示用的视图，再在这个线程里收帧、解码
pub fn run(app: tauri::AppHandle, label: String, rx: Receiver<Msg>, tx: tokio::sync::mpsc::UnboundedSender<String>) {
    use tauri::Manager;
    let send = |v: serde_json::Value| {
        let _ = tx.send(v.to_string());
    };
    let Some(win) = app.get_webview_window(&label) else { return };
    let (vtx, vrx) = std::sync::mpsc::channel::<(Ptr, Ptr, Ptr)>();
    let ok = win
        .with_webview(move |wv| unsafe {
            let wk = wv.inner() as *mut AnyObject;
            let (host, video) = attach_view(wk);
            let _ = vtx.send((weak_ref(wk), host, video));
        })
        .is_ok();
    let Some((wk, host, video)) = ok.then(|| vrx.recv_timeout(Duration::from_secs(5)).ok()).flatten() else {
        send(json!({ "t": "fail", "why": "建不了显示用的图层" }));
        return;
    };
    if let Err(e) = session(video.0, &rx, &send) {
        log::warn!("原生解码出错：{e:#}");
        send(json!({ "t": "fail", "why": format!("{e:#}") }));
    }
    let _ = app.run_on_main_thread(move || unsafe { detach_view(wk.0 as *mut *mut AnyObject, host.0 as *mut AnyObject, video.0 as *mut AnyObject) });
}

fn set_layer(video: usize, f: impl FnOnce(*mut AnyObject)) {
    unsafe {
        let _: () = msg_send![class!(CATransaction), begin];
        let _: () = msg_send![class!(CATransaction), setDisableActions: Bool::YES];
        f(video as *mut AnyObject);
        let _: () = msg_send![class!(CATransaction), commit];
    }
}

fn session(video: usize, rx: &Receiver<Msg>, send: &dyn Fn(serde_json::Value)) -> Result<()> {
    let mut dec: Option<Decoder> = None;
    let mut need_key = true;
    let mut shown = (0u32, 0u32);
    let (mut errors, mut dropped) = (0u64, 0u64);
    let mut err_at: Vec<Instant> = Vec::new();
    let mut stat_at = Instant::now();
    let mut dec_ms = 0f64;
    let (mut rect_on, mut vis) = (false, true);
    send(json!({ "t": "hello" }));
    loop {
        let m = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        match m {
            Some(Msg::Au { key, h264, data }) => {
                if need_key && !key {
                    dropped += 1;
                } else {
                    let (ps, body) = split(&data, h264);
                    if key {
                        // 第一次、换了编码格式、参数集变了（分辨率、真彩开关）：重建解码器
                        let rebuild = dec.as_ref().is_none_or(|d| d.h264 != h264 || (!ps.is_empty() && d.ps != ps));
                        if rebuild {
                            if ps.is_empty() {
                                bail!("关键帧里没有参数集");
                            }
                            drop(dec.take());
                            let d = Decoder::new(ps, h264, video)?;
                            log::info!("原生解码：{} {}x{}，{}", d.name(), d.size.0, d.size.1, if d.hw { "硬件" } else { "软件" });
                            send(json!({ "t": "ready", "dec": d.name(), "hw": d.hw }));
                            dec = Some(d);
                        }
                        need_key = false;
                    }
                    if let Some(d) = dec.as_ref() {
                        let t0 = Instant::now();
                        if let Err(e) = d.decode(&body) {
                            errors += 1;
                            log::warn!("原生解码：这一帧解不了：{e:#}");
                            need_key = true;
                            send(json!({ "t": "kf" }));
                            let now = Instant::now();
                            err_at.push(now);
                            err_at.retain(|t| now.duration_since(*t) < Duration::from_secs(10));
                            if err_at.len() >= 3 {
                                bail!("10 秒内解码出错 3 次：{e:#}");
                            }
                        }
                        dec_ms = dec_ms * 0.9 + t0.elapsed().as_secs_f64() * 1000.0 * 0.1;
                        if d.size != shown && d.out.decoded.load(Ordering::Relaxed) > 0 {
                            shown = d.size;
                            send(json!({ "t": "size", "w": shown.0, "h": shown.1 }));
                            set_layer(video, |l| unsafe {
                                let _: () = msg_send![l, setHidden: Bool::new(!(rect_on && vis))];
                            });
                        }
                    }
                }
            }
            Some(Msg::Rect { x, y, w, h, d }) => {
                rect_on = w >= 1.0 && h >= 1.0;
                let s = if d > 0.0 { d } else { 1.0 };
                set_layer(video, |l| unsafe {
                    // 页面报来的位置以左上角为原点。上一层图层的坐标原点在上还是在下，取决于它和各级上层视图翻转了几次
                    // （WKWebView 自己是翻转的，系统还会替它的子图层再翻一次），不能假定：问图层本身，原点在下就换算过去。
                    // 以前假定在上：16:9 的画面在窗口里上下居中时，被画到了离底边同样远的位置，整体上移了一截，
                    // 看到的位置和实际点到的位置对不上（0.12.89）
                    let (mut top, hh) = (y / s, h / s);
                    let sup: *mut AnyObject = msg_send![l, superlayer];
                    if !sup.is_null() {
                        let flipped: Bool = msg_send![sup, contentsAreFlipped];
                        if !flipped.as_bool() {
                            let b: CGRect = msg_send![sup, bounds];
                            top = b.h - top - hh;
                        }
                    }
                    let _: () = msg_send![l, setFrame: CGRect { x: x / s, y: top, w: w / s, h: hh }];
                    let _: () = msg_send![l, setHidden: Bool::new(!(rect_on && vis) || shown.0 == 0)];
                });
            }
            Some(Msg::Vis(v)) => {
                vis = v;
                set_layer(video, |l| unsafe {
                    let _: () = msg_send![l, setHidden: Bool::new(!(rect_on && vis) || shown.0 == 0)];
                });
            }
            Some(Msg::Close) => return Ok(()),
            None => {}
        }
        if stat_at.elapsed() >= Duration::from_secs(1) {
            stat_at = Instant::now();
            let decoded = dec.as_ref().map(|d| d.out.decoded.load(Ordering::Relaxed)).unwrap_or(0);
            send(json!({ "t": "stats", "decoded": decoded, "errors": errors, "dropped": dropped, "w": shown.0, "h": shown.1, "decMs": (dec_ms * 10.0).round() / 10.0 }));
        }
    }
}

// ---------------- 自测：superdesk --ndec-test 码流文件 ----------------

/// 把一个 Annex-B 码流文件按访问单元喂给同一套解码器（不显示），读回第 30 帧（或最后一帧）左上角的像素。
/// --c444-test 合成画面的上半是 1 像素宽的红蓝竖条：解完仍是纯红 / 纯蓝，就说明 4:4:4 一路保住了
pub fn selftest(path: &str) -> Result<()> {
    let data = std::fs::read(path)?;
    let h264 = path.ends_with(".h264") || path.ends_with(".264");
    // 按“新一帧的第一个条带”切访问单元
    let mut aus: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut cur_has_slice = false;
    for n in nals(&data) {
        let (is_slice, first) = if h264 {
            let t = n[0] & 0x1f;
            (t == 1 || t == 5, n.len() > 1 && n[1] & 0x80 != 0)
        } else {
            let t = (n[0] >> 1) & 0x3f;
            (t < 32, n.len() > 2 && n[2] & 0x80 != 0)
        };
        let starts_new = (is_slice && first) || (!is_slice && cur_has_slice);
        if starts_new && cur_has_slice {
            aus.push(std::mem::take(&mut cur));
            cur_has_slice = false;
        }
        cur.extend_from_slice(&[0, 0, 0, 1]);
        cur.extend_from_slice(n);
        cur_has_slice |= is_slice;
    }
    if !cur.is_empty() {
        aus.push(cur);
    }
    let mut dec: Option<Decoder> = None;
    let t0 = Instant::now();
    for (i, au) in aus.iter().enumerate() {
        let (ps, body) = split(au, h264);
        if dec.is_none() {
            dec = Some(Decoder::new(ps, h264, 0)?);
        }
        let d = dec.as_ref().unwrap();
        d.decode(&body).map_err(|e| anyhow!("第 {i} 帧：{e:#}"))?;
        if i == 30 {
            break;
        }
    }
    let d = dec.ok_or_else(|| anyhow!("文件里没有画面"))?;
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let pb = *d.out.keep.lock().unwrap().back().ok_or_else(|| anyhow!("没有解出画面"))? as *mut c_void;
    unsafe {
        CVPixelBufferLockBaseAddress(pb, 1);
        let (w, h, base, bpr) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb), CVPixelBufferGetBaseAddress(pb), CVPixelBufferGetBytesPerRow(pb));
        let px = |x: usize, y: usize| {
            let p = base.add(y * bpr + x * 4);
            (*p.add(2), *p.add(1), *p) // BGRA → RGB
        };
        println!(
            "{}（{}）缓冲区 {w}x{h}，显示 {}x{}，{} 帧用了 {ms:.0} 毫秒；第 200 行 x=100..103：{:?} {:?} {:?} {:?}",
            d.name(),
            if d.hw { "硬件" } else { "软件" },
            d.size.0,
            d.size.1,
            d.out.decoded.load(Ordering::Relaxed),
            px(100, 200.min(h - 1)),
            px(101, 200.min(h - 1)),
            px(102, 200.min(h - 1)),
            px(103, 200.min(h - 1))
        );
        CVPixelBufferUnlockBaseAddress(pb, 1);
    }
    Ok(())
}
