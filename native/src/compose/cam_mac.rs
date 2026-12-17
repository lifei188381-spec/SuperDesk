//! Mac 摄像头（会议合成器的摄像头图层，docs/compositor.md 第 4 节）：
//! AVCaptureSession + AVCaptureVideoDataOutput 取 BGRA 帧，在自己的串行队列上回调；
//! 要去背景时每帧再跑一次 Vision 的人像分割（VNGeneratePersonSegmentationRequest，macOS 12 起有），
//! 得到一张低分辨率的灰度遮罩，交给合成器（遮罩的羽化、防抖在 matte.rs）。
//!
//! 和旧做法（overlay_mac.rs 的预览图层）不同，帧要经过我们的代码：所以在主进程里开，帧直接进合成器。
//! 程序包没声明用摄像头（NSCameraUsageDescription）就不能碰摄像头，否则系统会直接杀进程
use super::{CamFrame, Compositor, Mask};
use objc2::encode::{Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use std::ffi::{c_char, c_void, CString};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

#[repr(C)]
pub struct CVBuf([u8; 0]);
unsafe impl RefEncode for CVBuf {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CVBuffer", &[]));
}
#[repr(C)]
pub struct SampleBuf([u8; 0]);
unsafe impl RefEncode for SampleBuf {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("opaqueCMSampleBuffer", &[]));
}

#[link(name = "AVFoundation", kind = "framework")]
extern "C" {
    static AVMediaTypeVideo: *const AnyObject;
    static AVCaptureSessionPreset1280x720: *const AnyObject;
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMSampleBufferGetImageBuffer(sb: *mut SampleBuf) -> *mut CVBuf;
}

// 签名和 video/mac_vt.rs 里的同名声明保持一致（都用 c_void），免得编译器报重复声明不一致
#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVPixelBufferLockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(pb: *mut c_void) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(pb: *mut c_void) -> usize;
    fn CVPixelBufferGetWidth(pb: *mut c_void) -> usize;
    fn CVPixelBufferGetHeight(pb: *mut c_void) -> usize;
    fn CVPixelBufferGetPixelFormatType(pb: *mut c_void) -> u32;
    static kCVPixelBufferPixelFormatTypeKey: *const AnyObject;
}

// 人像分割；顺带用它的版本号把框架链接进来（下面只按类名动态取类）
#[link(name = "Vision", kind = "framework")]
extern "C" {
    static VNVisionVersionNumber: f64;
}

extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut AnyObject;
}

const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
/// kCVPixelFormatType_OneComponent8：每像素 1 字节的遮罩
const L008: u32 = u32::from_be_bytes(*b"L008");
const LOCK_READ_ONLY: u64 = 1;
/// 摄像头一般 30 帧，会议画面是 15 帧：多出来的帧不拷、不做分割，省一半的活
const MIN_GAP: Duration = Duration::from_millis(55);

/// 帧往哪送：只有一个会议共享，所以全局一份
static SINK: Mutex<Option<Weak<Compositor>>> = Mutex::new(None);
static LAST: Mutex<Option<Instant>> = Mutex::new(None);

/// Vision 的分割请求和序列处理器：在摄像头回调的串行队列上用，跨帧复用（序列处理器能利用前后帧）
struct Vision {
    req: Retained<AnyObject>,
    handler: Retained<AnyObject>,
}
unsafe impl Send for Vision {}
static VISION: Mutex<Option<Vision>> = Mutex::new(None);

/// 这台 Mac 能不能做人像分割（macOS 12 起）
pub fn matte_available() -> bool {
    let linked = unsafe { VNVisionVersionNumber > 0.0 };
    linked && AnyClass::get(c"VNGeneratePersonSegmentationRequest").is_some() && AnyClass::get(c"VNSequenceRequestHandler").is_some()
}

fn nsstring(s: &str) -> Retained<AnyObject> {
    let c = CString::new(s).unwrap_or_default();
    unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
}

/// 程序包里声明了要用摄像头才能碰摄像头（和 overlay_mac.rs 的同名检查一样）
fn cam_declared() -> bool {
    unsafe {
        let b: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
        if b.is_null() {
            return false;
        }
        let v: *mut AnyObject = msg_send![b, objectForInfoDictionaryKey: &*nsstring("NSCameraUsageDescription")];
        !v.is_null()
    }
}

/// 开着的摄像头会话（丢掉就停）
pub struct Handle {
    session: usize,
}

impl Drop for Handle {
    fn drop(&mut self) {
        *SINK.lock().unwrap() = None;
        let p = self.session;
        // 停下要卡一会儿，不占调用方的线程
        std::thread::spawn(move || unsafe {
            if let Some(s) = Retained::from_raw(p as *mut AnyObject) {
                let _: () = msg_send![&s, stopRunning];
            }
        });
    }
}

pub fn start(comp: &Arc<Compositor>) -> Result<Handle, &'static str> {
    if !cam_declared() {
        return Err("unsupported");
    }
    unsafe {
        // 0 还没问过（第一次打开时系统自己会弹窗问，允许之后才有帧）、1 受限、2 拒绝、3 允许
        let status: isize = msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: AVMediaTypeVideo];
        if status == 1 || status == 2 {
            return Err("denied");
        }
        let dev: *mut AnyObject = msg_send![class!(AVCaptureDevice), defaultDeviceWithMediaType: AVMediaTypeVideo];
        if dev.is_null() {
            return Err("none");
        }
        let mut err: *mut AnyObject = std::ptr::null_mut();
        let input: *mut AnyObject = msg_send![class!(AVCaptureDeviceInput), deviceInputWithDevice: dev, error: &mut err as *mut *mut AnyObject];
        if input.is_null() {
            log::warn!("会议合成：打不开本机摄像头（busy）");
            return Err("busy");
        }
        let session: Retained<AnyObject> = msg_send![class!(AVCaptureSession), new];
        let _: () = msg_send![&session, beginConfiguration];
        // 720p 足够：小窗最大也就画面宽的一半，分割也更快
        let can: Bool = msg_send![&session, canSetSessionPreset: AVCaptureSessionPreset1280x720];
        if can.as_bool() {
            let _: () = msg_send![&session, setSessionPreset: AVCaptureSessionPreset1280x720];
        }
        let can: Bool = msg_send![&session, canAddInput: input];
        if !can.as_bool() {
            return Err("busy");
        }
        let _: () = msg_send![&session, addInput: input];
        let output: Retained<AnyObject> = msg_send![class!(AVCaptureVideoDataOutput), new];
        let fmt: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithUnsignedInt: BGRA];
        let settings: Retained<AnyObject> = msg_send![class!(NSDictionary), dictionaryWithObject: &*fmt, forKey: kCVPixelBufferPixelFormatTypeKey];
        let _: () = msg_send![&output, setVideoSettings: &*settings];
        let _: () = msg_send![&output, setAlwaysDiscardsLateVideoFrames: true];
        let _: () = msg_send![&output, setSampleBufferDelegate: sink_object(), queue: cam_queue()];
        let can: Bool = msg_send![&session, canAddOutput: &*output];
        if !can.as_bool() {
            return Err("busy");
        }
        let _: () = msg_send![&session, addOutput: &*output];
        let _: () = msg_send![&session, commitConfiguration];
        *SINK.lock().unwrap() = Some(Arc::downgrade(comp));
        *LAST.lock().unwrap() = None;
        // 启动要卡一会儿（第一次还会弹授权框）
        let p = Retained::into_raw(session.clone()) as usize;
        std::thread::spawn(move || {
            if let Some(s) = Retained::from_raw(p as *mut AnyObject) {
                let _: () = msg_send![&s, startRunning];
            }
        });
        Ok(Handle { session: Retained::into_raw(session) as usize })
    }
}

/// 回调用的串行队列（整个进程一条，一直留着）
fn cam_queue() -> *mut AnyObject {
    static Q: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *Q.get_or_init(|| unsafe { dispatch_queue_create(c"local.superdesk.meet-cam".as_ptr(), std::ptr::null()) as usize }) as *mut AnyObject
}

/// 收帧的对象：运行时建一个只有 captureOutput:didOutputSampleBuffer:fromConnection: 的类（整个进程一个实例）
fn sink_object() -> *mut AnyObject {
    static OBJ: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *OBJ.get_or_init(|| {
        let mut b = ClassBuilder::new(c"SDMeetCamSink", class!(NSObject)).expect("建类失败");
        unsafe {
            b.add_method(sel!(captureOutput:didOutputSampleBuffer:fromConnection:), did_output as extern "C-unwind" fn(_, _, _, _, _));
        }
        let cls: &AnyClass = b.register();
        let obj: Retained<AnyObject> = unsafe { msg_send![cls, new] };
        Retained::into_raw(obj) as usize
    }) as *mut AnyObject
}

extern "C-unwind" fn did_output(_this: &AnyObject, _cmd: Sel, _output: *mut AnyObject, sb: *mut SampleBuf, _conn: *mut AnyObject) {
    let Some(comp) = SINK.lock().unwrap().as_ref().and_then(|w| w.upgrade()) else { return };
    if !comp.wants_cam() || sb.is_null() {
        return;
    }
    {
        let mut last = LAST.lock().unwrap();
        if last.is_some_and(|t| t.elapsed() < MIN_GAP) {
            return;
        }
        *last = Some(Instant::now());
    }
    objc2::rc::autoreleasepool(|_| unsafe {
        let pb = CMSampleBufferGetImageBuffer(sb);
        if pb.is_null() || CVPixelBufferGetPixelFormatType(pb.cast()) != BGRA {
            return;
        }
        let Some((bgra, w, h)) = copy_plane(pb, 4) else { return };
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| log::info!("会议合成：本机摄像头首帧 {w}x{h}"));
        let mask = if comp.wants_matte() { segment(pb) } else { None };
        comp.cam_frame(CamFrame { bgra, w, h, mask });
    });
}

/// 把单平面像素缓冲区（每像素 bpp 字节）拷成紧凑的一块
unsafe fn copy_plane(pb: *mut CVBuf, bpp: usize) -> Option<(Vec<u8>, u32, u32)> {
    let pb: *mut c_void = pb.cast();
    if CVPixelBufferLockBaseAddress(pb, LOCK_READ_ONLY) != 0 {
        return None;
    }
    let (w, h, bpr, base) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb), CVPixelBufferGetBytesPerRow(pb), CVPixelBufferGetBaseAddress(pb));
    let out = if base.is_null() || w == 0 || h == 0 || bpr < w * bpp {
        None
    } else {
        let mut v = Vec::with_capacity(w * h * bpp);
        for y in 0..h {
            v.extend_from_slice(std::slice::from_raw_parts(base.add(y * bpr), w * bpp));
        }
        Some((v, w as u32, h as u32))
    };
    CVPixelBufferUnlockBaseAddress(pb, LOCK_READ_ONLY);
    out
}

/// 人像分割：返回遮罩（255 = 人）。出错时返回 None，这一帧就不去背景
unsafe fn segment(pb: *mut CVBuf) -> Option<Mask> {
    let mut g = VISION.lock().unwrap();
    if g.is_none() {
        let req_cls = AnyClass::get(c"VNGeneratePersonSegmentationRequest")?;
        let handler_cls = AnyClass::get(c"VNSequenceRequestHandler")?;
        let req: Retained<AnyObject> = msg_send![req_cls, new];
        // 0 精确（慢）、1 均衡、2 快速：均衡档在 M 系列上一帧几毫秒，边缘也够细
        let _: () = msg_send![&req, setQualityLevel: 1usize];
        let _: () = msg_send![&req, setOutputPixelFormat: L008];
        let handler: Retained<AnyObject> = msg_send![handler_cls, new];
        *g = Some(Vision { req, handler });
    }
    let v = g.as_ref()?;
    let arr: Retained<AnyObject> = msg_send![class!(NSArray), arrayWithObject: &*v.req];
    let mut err: *mut AnyObject = std::ptr::null_mut();
    let ok: Bool = msg_send![&v.handler, performRequests: &*arr, onCVPixelBuffer: pb, error: &mut err as *mut *mut AnyObject];
    if !ok.as_bool() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| log::warn!("会议合成：人像分割失败，这一路先不去背景"));
        return None;
    }
    let results: Option<Retained<AnyObject>> = msg_send![&v.req, results];
    let first: Option<Retained<AnyObject>> = msg_send![&results?, firstObject];
    let mpb: *mut CVBuf = msg_send![&first?, pixelBuffer];
    if mpb.is_null() || CVPixelBufferGetPixelFormatType(mpb.cast()) != L008 {
        return None;
    }
    let (a, w, h) = copy_plane(mpb, 1)?;
    Some(Mask { a, w, h })
}
