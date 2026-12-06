//! macOS 硬件编码流水线：ScreenCaptureKit 输出的 CVPixelBuffer 直接送进 VideoToolbox，全程不拷贝像素。
//! 低延迟设置：实时模式、低延迟码率控制、禁用 B 帧，Constrained Baseline 与浏览器协商的 42e01f 一致。
use super::{Encoded, Pipeline};
use anyhow::{anyhow, bail, Result};
use screencapturekit::cm::CMTime as SckTime;
use screencapturekit::prelude::*;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

type CFTypeRef = *const c_void;
type OSStatus = i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}
const CM_TIME_VALID: u32 = 1;
const CM_TIME_INVALID: CMTime = CMTime { value: 0, timescale: 0, flags: 0, epoch: 0 };
const CODEC_H264: u32 = u32::from_be_bytes(*b"avc1");
const CODEC_HEVC: u32 = u32::from_be_bytes(*b"hvc1");

type OutputCallback = extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CFTypeRef);

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    fn VTCompressionSessionCreate(
        allocator: CFTypeRef,
        width: i32,
        height: i32,
        codec_type: u32,
        encoder_specification: CFTypeRef,
        source_image_buffer_attributes: CFTypeRef,
        compressed_data_allocator: CFTypeRef,
        output_callback: OutputCallback,
        output_callback_ref_con: *mut c_void,
        session_out: *mut *mut c_void,
    ) -> OSStatus;
    fn VTSessionSetProperty(session: *mut c_void, key: CFTypeRef, value: CFTypeRef) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(session: *mut c_void) -> OSStatus;
    fn VTCompressionSessionEncodeFrame(
        session: *mut c_void,
        image_buffer: *mut c_void,
        pts: CMTime,
        duration: CMTime,
        frame_properties: CFTypeRef,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(session: *mut c_void, complete_until: CMTime) -> OSStatus;
    fn VTCompressionSessionInvalidate(session: *mut c_void);

    static kVTCompressionPropertyKey_RealTime: CFTypeRef;
    static kVTCompressionPropertyKey_ProfileLevel: CFTypeRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFTypeRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFTypeRef;
    static kVTCompressionPropertyKey_DataRateLimits: CFTypeRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFTypeRef;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFTypeRef;
    static kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: CFTypeRef;
    static kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel: CFTypeRef;
    static kVTProfileLevel_HEVC_Main_AutoLevel: CFTypeRef;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: CFTypeRef;
    static kVTVideoEncoderSpecification_EnableLowLatencyRateControl: CFTypeRef;
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMSampleBufferGetDataBuffer(sbuf: CFTypeRef) -> CFTypeRef;
    fn CMSampleBufferGetFormatDescription(sbuf: CFTypeRef) -> CFTypeRef;
    fn CMSampleBufferGetSampleAttachmentsArray(sbuf: CFTypeRef, create: u8) -> CFTypeRef;
    fn CMBlockBufferGetDataLength(bb: CFTypeRef) -> usize;
    fn CMBlockBufferCopyDataBytes(bb: CFTypeRef, offset: usize, len: usize, dest: *mut c_void) -> OSStatus;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        desc: CFTypeRef,
        index: usize,
        ptr_out: *mut *const u8,
        size_out: *mut usize,
        count_out: *mut usize,
        nal_header_len_out: *mut i32,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        desc: CFTypeRef,
        index: usize,
        ptr_out: *mut *const u8,
        size_out: *mut usize,
        count_out: *mut usize,
        nal_header_len_out: *mut i32,
    ) -> OSStatus;
    static kCMSampleAttachmentKey_NotSync: CFTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
    static kCFTypeArrayCallBacks: c_void;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFNumberCreate(allocator: CFTypeRef, the_type: isize, value_ptr: *const c_void) -> CFTypeRef;
    fn CFArrayCreate(allocator: CFTypeRef, values: *const CFTypeRef, num: isize, callbacks: *const c_void) -> CFTypeRef;
    fn CFArrayGetCount(arr: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(arr: CFTypeRef, idx: isize) -> CFTypeRef;
    fn CFDictionaryCreate(
        allocator: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        num: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFTypeRef;
    fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
}

// ---------- CoreFoundation 小工具 ----------
struct Cf(CFTypeRef);
impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}
fn cf_i32(v: i32) -> Cf {
    Cf(unsafe { CFNumberCreate(std::ptr::null(), 3, &v as *const i32 as *const c_void) }) // kCFNumberSInt32Type
}
fn cf_f64(v: f64) -> Cf {
    Cf(unsafe { CFNumberCreate(std::ptr::null(), 6, &v as *const f64 as *const c_void) }) // kCFNumberFloat64Type
}
fn cf_dict(keys: &[CFTypeRef], values: &[CFTypeRef]) -> Cf {
    Cf(unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            keys.len() as isize,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        )
    })
}

/// 持有一个 CVPixelBuffer 引用（画面静止时用来补发关键帧）
struct RetainedBuffer(*mut c_void);
unsafe impl Send for RetainedBuffer {}
impl Drop for RetainedBuffer {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0 as CFTypeRef) }
    }
}

/// 编码输出队列：VideoToolbox 回调线程写入，流水线读取
#[derive(Default)]
struct Output {
    queue: Mutex<VecDeque<Encoded>>,
    cv: Condvar,
    /// 送进编码器、还没编完的帧数（见 `MAX_INFLIGHT`）
    inflight: Arc<AtomicU32>,
    /// 编出来的是 H.265（参数集要按 HEVC 的取法：VPS/SPS/PPS）
    hevc: bool,
}

/// 编码会话：采集回调和补发逻辑都会调 encode，用锁串行化
struct Encoder {
    session: *mut c_void,
    lock: Mutex<()>,
    force_key: AtomicBool,
    start: Instant,
    last_pts: AtomicI64,
    last_buffer: Mutex<Option<RetainedBuffer>>,
    /// 新采到的画面帧数（“画面停下后补清晰”据此判断有没有新画面）
    fresh: std::sync::atomic::AtomicU32,
    last_encode: Mutex<Instant>,
    /// 限帧率（码率低或丢包重时降帧率保清晰度）：两帧新画面之间至少隔这么多微秒，0 表示不限
    min_gap_us: AtomicU64,
    /// 上一帧新画面真正送去编码的时刻；以及有没有因为限帧率压着一帧新画面没编
    last_fresh: Mutex<Instant>,
    held: AtomicBool,
    /// 编码会话已失效（流水线在释放）。采集回调线程可能晚一步还送帧进来，拿着编码锁看到它就直接丢帧，
    /// 不再碰已经失效、释放掉的会话
    dead: AtomicBool,
    /// 和 Output 里的是同一个计数
    inflight: Arc<AtomicU32>,
}

/// 编码器里最多同时压着几帧。编码器跟不上（120 帧、4K、或者别的程序也在用硬件编码器）时，
/// 再送的帧会在编码器里排队，延迟一路涨上去（实测排到 80 多毫秒）。超过这个数，新画面先扣着（只留最新一幅），
/// 等前面的编完再送：帧率降下来，但延迟不涨
const MAX_INFLIGHT: u32 = 2;
unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}

impl Encoder {
    fn encode(&self, buffer: *mut c_void, keep: bool) {
        let _g = self.lock.lock().unwrap();
        if self.dead.load(Ordering::Relaxed) {
            return;
        }
        let busy = self.inflight.load(Ordering::Relaxed) >= MAX_INFLIGHT;
        // 拿旧画面重编（补清晰、静止时重发）可有可无：编码器忙就不编
        if busy && !keep {
            return;
        }
        if keep {
            // 限帧率：离上一帧新画面太近就先不编，只记下这幅画面，到点由 next() 补编（画面停下来时也不会丢掉最后一幅）。
            // 编码器里已经压着好几帧（跟不上）时也一样先扣着，编完一帧由 next() 补上
            let gap = self.min_gap_us.load(Ordering::Relaxed);
            let mut lf = self.last_fresh.lock().unwrap();
            if busy || (gap > 0 && (lf.elapsed().as_micros() as u64) < gap) {
                unsafe { CFRetain(buffer as CFTypeRef) };
                *self.last_buffer.lock().unwrap() = Some(RetainedBuffer(buffer));
                self.held.store(true, Ordering::Relaxed);
                return;
            }
            *lf = Instant::now();
            self.held.store(false, Ordering::Relaxed);
        }
        // 时间戳必须严格递增
        let now = self.start.elapsed().as_micros() as i64;
        let pts = now.max(self.last_pts.load(Ordering::Relaxed) + 1);
        self.last_pts.store(pts, Ordering::Relaxed);
        let props = if self.force_key.swap(false, Ordering::Relaxed) {
            Some(cf_dict(&[unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame }], &[unsafe { kCFBooleanTrue }]))
        } else {
            None
        };
        self.inflight.fetch_add(1, Ordering::Relaxed);
        let status = unsafe {
            VTCompressionSessionEncodeFrame(
                self.session,
                buffer,
                CMTime { value: pts, timescale: 1_000_000, flags: CM_TIME_VALID, epoch: 0 },
                CM_TIME_INVALID,
                props.as_ref().map_or(std::ptr::null(), |p| p.0),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            log::warn!("VideoToolbox 编码失败：{status}");
            dec_inflight(&self.inflight);
        }
        *self.last_encode.lock().unwrap() = Instant::now();
        if keep {
            unsafe { CFRetain(buffer as CFTypeRef) };
            *self.last_buffer.lock().unwrap() = Some(RetainedBuffer(buffer));
            // 这是一帧新采到的画面（不是拿旧画面重编的）
            self.fresh.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Encoder {
    /// 用最后一帧再编一次（画面静止时补关键帧）
    fn reencode_last(&self) {
        let pb = {
            let g = self.last_buffer.lock().unwrap();
            match g.as_ref() {
                Some(b) => unsafe { CFRetain(b.0 as CFTypeRef) as *mut c_void },
                None => return,
            }
        };
        self.encode(pb, false);
        unsafe { CFRelease(pb as CFTypeRef) };
    }

    /// 把因限帧率压着的那幅新画面编出去
    fn encode_held(&self) {
        let pb = {
            let g = self.last_buffer.lock().unwrap();
            match g.as_ref() {
                Some(b) => unsafe { CFRetain(b.0 as CFTypeRef) as *mut c_void },
                None => return,
            }
        };
        self.encode(pb, true);
        unsafe { CFRelease(pb as CFTypeRef) };
    }
}

/// VideoToolbox 编码完成回调：AVCC（4 字节长度前缀）转 Annex-B，关键帧前补 SPS/PPS
fn dec_inflight(n: &AtomicU32) {
    let _ = n.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
}

extern "C" fn on_encoded(refcon: *mut c_void, _src: *mut c_void, status: OSStatus, _flags: u32, sbuf: CFTypeRef) {
    let out = unsafe { &*(refcon as *const Output) };
    // 编完一帧（成功、出错、被编码器丢掉都算）：腾出一个位置，叫醒 next() 把扣着的新画面送进来
    dec_inflight(&out.inflight);
    if status != 0 || sbuf.is_null() {
        out.cv.notify_all();
        return;
    }
    unsafe {
        let mut key = true;
        let atts = CMSampleBufferGetSampleAttachmentsArray(sbuf, 0);
        if !atts.is_null() && CFArrayGetCount(atts) > 0 {
            let d = CFArrayGetValueAtIndex(atts, 0);
            let not_sync = CFDictionaryGetValue(d, kCMSampleAttachmentKey_NotSync);
            key = not_sync.is_null() || not_sync == kCFBooleanFalse;
        }
        let mut data = Vec::with_capacity(64 * 1024);
        let mut nal_len_size: i32 = 4;
        if key {
            let desc = CMSampleBufferGetFormatDescription(sbuf);
            let mut count = 0usize;
            let get_ps = if out.hevc { CMVideoFormatDescriptionGetHEVCParameterSetAtIndex } else { CMVideoFormatDescriptionGetH264ParameterSetAtIndex };
            let _ = get_ps(
                desc,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut count,
                &mut nal_len_size,
            );
            for i in 0..count {
                let (mut p, mut n) = (std::ptr::null(), 0usize);
                if get_ps(desc, i, &mut p, &mut n, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
                    data.extend_from_slice(&[0, 0, 0, 1]);
                    data.extend_from_slice(std::slice::from_raw_parts(p, n));
                }
            }
        }
        let bb = CMSampleBufferGetDataBuffer(sbuf);
        let len = CMBlockBufferGetDataLength(bb);
        let mut avcc = vec![0u8; len];
        if CMBlockBufferCopyDataBytes(bb, 0, len, avcc.as_mut_ptr() as *mut c_void) != 0 {
            return;
        }
        let ls = nal_len_size.clamp(1, 4) as usize;
        let mut i = 0;
        while i + ls <= avcc.len() {
            let n = avcc[i..i + ls].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
            i += ls;
            if i + n > avcc.len() {
                break;
            }
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(&avcc[i..i + n]);
            i += n;
        }
        let mut q = out.queue.lock().unwrap();
        // 下游取得慢就丢最旧的，始终保持低延迟
        while q.len() > 8 {
            q.pop_front();
        }
        q.push_back(Encoded { data, key });
        out.cv.notify_one();
    }
}

struct Handler {
    enc: Arc<Encoder>,
}

impl SCStreamOutputTrait for Handler {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
        if !matches!(kind, SCStreamOutputType::Screen) {
            return;
        }
        // 画面没变化时 ScreenCaptureKit 也可能回调，但不带像素缓冲区
        if let Some(pb) = sample.pixel_buffer() {
            self.enc.encode(pb.as_ptr(), true);
        }
    }
}

pub struct VtPipeline {
    stream: Option<SCStream>,
    /// 调试用的合成画面线程（SUPERDESK_TEST_MOTION）：停止标志
    synth_stop: Arc<AtomicBool>,
    enc: Arc<Encoder>,
    out: *const Output,
    size: (u32, u32),
    /// 远控期间不让显示器睡眠：显示器一睡，系统就不再给画面
    awake: Option<std::process::Child>,
    /// 画面停下后还要“补清晰”几帧，以及上次看到的新画面计数
    refine_left: u32,
    seen_fresh: u32,
    /// 登记“有一个屏幕采集在跑”：开隐私屏时据此决定要不要等采集重建
    _guard: crate::overlay::StreamGuard,
}

/// 读屏幕列表。锁屏、合盖或显示器睡眠时系统会说“一块屏幕都没有”：
/// 这时模拟一次用户活动把显示器唤醒（等同于有人碰了一下键盘），稍等再读
fn shareable_content() -> Result<SCShareableContent> {
    let get = || SCShareableContent::get().map_err(|e| anyhow!("读取屏幕列表失败（检查录屏权限）：{e:?}"));
    let content = get()?;
    if !content.displays().is_empty() {
        return Ok(content);
    }
    log::info!("系统没有给出可采集的显示器（多半是锁屏后显示器睡眠了），尝试唤醒显示器");
    let _ = std::process::Command::new("/usr/bin/caffeinate").args(["-u", "-t", "5"]).spawn();
    for _ in 0..6 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let content = get()?;
        if !content.displays().is_empty() {
            log::info!("显示器已唤醒");
            return Ok(content);
        }
    }
    get()
}

impl VtPipeline {
    pub fn new(width: u32, height: u32, fps: u32, kbps: u32, hevc: bool) -> Result<Self> {
        let out = Arc::into_raw(Arc::new(Output { hevc, ..Default::default() }));
        let session = match unsafe { create_session(width, height, fps, kbps, hevc, out as *mut c_void) } {
            Ok(s) => s,
            Err(e) => {
                unsafe { drop(Arc::from_raw(out)) };
                return Err(e);
            }
        };
        let enc = Arc::new(Encoder {
            session,
            lock: Mutex::new(()),
            force_key: AtomicBool::new(true),
            start: Instant::now(),
            last_pts: AtomicI64::new(0),
            last_buffer: Mutex::new(None),
            fresh: std::sync::atomic::AtomicU32::new(0),
            last_encode: Mutex::new(Instant::now()),
            min_gap_us: AtomicU64::new(0),
            last_fresh: Mutex::new(Instant::now() - Duration::from_secs(1)),
            held: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            inflight: unsafe { (*out).inflight.clone() },
        });

        let synth_stop = Arc::new(AtomicBool::new(false));
        let stream = (|| -> Result<Option<SCStream>> {
            // 调试：不采屏幕，用合成的动态画面（弱网对比测试用，画面内容固定、不依赖桌面上有什么）
            if std::env::var_os("SUPERDESK_TEST_MOTION").is_some() {
                let (e, st) = (enc.clone(), synth_stop.clone());
                std::thread::spawn(move || synth_motion(e, width, height, fps, st));
                return Ok(None);
            }
            let content = shareable_content()?;
            // 采本线程设定的目标显示器（多显示器，见 displays.rs），没设就是主屏
            let main_id = crate::displays::capture_target().handle as u32;
            let displays = content.displays();
            let display = displays
                .iter()
                .find(|d| d.display_id() == main_id)
                .or_else(|| displays.iter().find(|d| d.display_id() == crate::capture::main_display_id()))
                .or_else(|| displays.first())
                .ok_or_else(|| anyhow!("没有可采集的显示器（显示器处于睡眠且唤不醒）"))?;
            // 隐私屏的遮罩窗口不进画面（见 overlay.rs）：按窗口号在屏幕内容里找到它们，加进排除名单
            let (exclude_gen, exclude_ids) = crate::overlay::excluded_windows();
            let all_windows = if exclude_ids.is_empty() { Vec::new() } else { content.windows() };
            let excluded: Vec<&screencapturekit::shareable_content::SCWindow> =
                all_windows.iter().filter(|w| exclude_ids.contains(&w.window_id())).collect();
            if excluded.len() < exclude_ids.len() {
                log::warn!("隐私屏：要排除的遮罩窗口 {exclude_ids:?} 只找到 {} 个", excluded.len());
            }
            let filter = SCContentFilter::create().with_display(display).with_excluding_windows(&excluded).build()?;
            let config = SCStreamConfiguration::new()
                .with_width(width)
                .with_height(height)
                .with_pixel_format(PixelFormat::YCbCr_420v)
                .with_minimum_frame_interval(&SckTime::new(1, fps.max(1) as i32))
                // 控制端自己画指针时，画面里就不带指针了（见 cursor.rs）
                .with_shows_cursor(crate::cursor::need_baked())
                .with_queue_depth(6);
            let mut stream = SCStream::new(&filter, &config)?;
            stream.add_output_handler(Handler { enc: enc.clone() }, SCStreamOutputType::Screen)?;
            stream.start_capture()?;
            // 全部找到了才算“已排除”，否则隐私屏那边会放弃开启，免得把黑屏推给控制端
            if excluded.len() == exclude_ids.len() {
                crate::overlay::mark_applied(exclude_gen);
            }
            Ok(Some(stream))
        })();
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                unsafe {
                    VTCompressionSessionInvalidate(session);
                    CFRelease(session as CFTypeRef);
                    drop(Arc::from_raw(out));
                }
                return Err(e);
            }
        };
        log::info!("VideoToolbox 硬件编码：{} {width}x{height} @{fps}fps {kbps}kbps", if hevc { "H.265" } else { "H.264" });
        // -d 不让显示器睡，-w 跟着本进程走：本进程意外退出时它也自己结束
        let awake = std::process::Command::new("/usr/bin/caffeinate").args(["-d", "-w", &std::process::id().to_string()]).spawn().ok();
        Ok(Self { stream, synth_stop, enc, out, size: (width, height), awake, refine_left: 20, seen_fresh: 0, _guard: crate::overlay::StreamGuard::new() })
    }
}

/// 这台 Mac 能不能硬件编 H.265（建一个小的编码会话试试，结果缓存）
pub fn hevc_available() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| unsafe {
        match create_session(1280, 720, 30, 2000, true, std::ptr::null_mut()) {
            Ok(s) => {
                VTCompressionSessionInvalidate(s);
                CFRelease(s as CFTypeRef);
                true
            }
            Err(e) => {
                log::info!("这台 Mac 不能硬件编 H.265：{e:#}");
                false
            }
        }
    })
}

unsafe fn create_session(width: u32, height: u32, fps: u32, kbps: u32, hevc: bool, refcon: *mut c_void) -> Result<*mut c_void> {
    // 低延迟码率控制（macOS 11.3+）：硬件编码器按实时通话的方式出帧
    let spec = cf_dict(&[kVTVideoEncoderSpecification_EnableLowLatencyRateControl], &[kCFBooleanTrue]);
    let mut session: *mut c_void = std::ptr::null_mut();
    let st = VTCompressionSessionCreate(
        std::ptr::null(),
        width as i32,
        height as i32,
        if hevc { CODEC_HEVC } else { CODEC_H264 },
        spec.0,
        std::ptr::null(),
        std::ptr::null(),
        on_encoded,
        refcon,
        &mut session,
    );
    if st != 0 || session.is_null() {
        bail!("创建 VideoToolbox 编码会话失败：{st}");
    }
    let set = |k: CFTypeRef, v: CFTypeRef, name: &str| {
        let s = VTSessionSetProperty(session, k, v);
        if s != 0 {
            log::debug!("设置编码参数 {name} 失败：{s}");
        }
    };
    set(kVTCompressionPropertyKey_RealTime, kCFBooleanTrue, "RealTime");
    let profile = if hevc { kVTProfileLevel_HEVC_Main_AutoLevel } else { kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel };
    set(kVTCompressionPropertyKey_ProfileLevel, profile, "ProfileLevel");
    set(kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse, "AllowFrameReordering");
    let bps = cf_i32((kbps as i32).saturating_mul(1000));
    set(kVTCompressionPropertyKey_AverageBitRate, bps.0, "AverageBitRate");
    // 峰值限制：1 秒内不超过目标码率的 1.5 倍，避免画面突变时网络被瞬间打满
    let bytes = cf_i32(((kbps as f64) * 1000.0 / 8.0 * 1.5) as i32);
    let secs = cf_f64(1.0);
    let limits = Cf(CFArrayCreate(std::ptr::null(), [bytes.0, secs.0].as_ptr(), 2, &kCFTypeArrayCallBacks as *const c_void));
    set(kVTCompressionPropertyKey_DataRateLimits, limits.0, "DataRateLimits");
    let fr = cf_f64(fps as f64);
    set(kVTCompressionPropertyKey_ExpectedFrameRate, fr.0, "ExpectedFrameRate");
    // 关键帧主要靠浏览器丢包时的请求；这里只留 10 秒一次的兜底
    let gop = cf_i32((fps * 10) as i32);
    set(kVTCompressionPropertyKey_MaxKeyFrameInterval, gop.0, "MaxKeyFrameInterval");
    let gop_secs = cf_f64(10.0);
    set(kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, gop_secs.0, "MaxKeyFrameIntervalDuration");
    VTCompressionSessionPrepareToEncodeFrames(session);
    Ok(session)
}

/// 画面静止时每隔这么久把上一幅画面再编一次（见 `next`）
const IDLE_GAP: Duration = Duration::from_millis(33);

impl Pipeline for VtPipeline {
    fn next(&mut self, timeout: Duration) -> Option<Encoded> {
        // 有新画面：之后画面一停就要补清晰
        let fresh = self.enc.fresh.load(Ordering::Relaxed);
        if fresh != self.seen_fresh {
            self.seen_fresh = fresh;
            self.refine_left = 20;
        }
        // 限帧率压着一帧新画面：到点就编出去
        let gap = Duration::from_micros(self.enc.min_gap_us.load(Ordering::Relaxed));
        if self.enc.held.load(Ordering::Relaxed) {
            let since = self.enc.last_fresh.lock().unwrap().elapsed();
            if since >= gap {
                self.enc.encode_held();
            }
        }
        // 画面静止时也要按 IDLE_GAP 的节奏醒来重发（见下面），所以最多等到下一次该发的时刻
        let idle_wait = IDLE_GAP.saturating_sub(self.enc.last_encode.lock().unwrap().elapsed()).max(Duration::from_millis(1));
        let out = unsafe { &*self.out };
        let mut q = out.queue.lock().unwrap();
        if q.is_empty() {
            let mut wait = timeout.min(idle_wait);
            if self.enc.held.load(Ordering::Relaxed) {
                // 因编码器忙扣着的：编完一帧回调会叫醒这里，不用 1 毫秒一轮地空转
                let floor = if self.enc.inflight.load(Ordering::Relaxed) >= MAX_INFLIGHT { Duration::from_millis(8) } else { Duration::from_millis(1) };
                wait = wait.min(gap.saturating_sub(self.enc.last_fresh.lock().unwrap().elapsed()).max(floor));
            }
            q = out.cv.wait_timeout(q, wait).unwrap().0;
        }
        if let Some(e) = q.pop_front() {
            return Some(e);
        }
        drop(q);
        // 补清晰：画面变化后的那一帧分到的码率有限，往往是糊的，要靠后面的帧把细节补上；
        // 桌面一静止就没有后面的帧了。所以画面停下后接着把同一幅画面再编若干次（约每 33 毫秒一次），让它很快变清楚
        if self.refine_left > 0 && !self.enc.held.load(Ordering::Relaxed) && self.enc.fresh.load(Ordering::Relaxed) == self.seen_fresh && self.enc.last_encode.lock().unwrap().elapsed() >= Duration::from_millis(30) {
            self.refine_left -= 1;
            self.enc.reencode_last();
            return None;
        }
        // 画面静止：按 IDLE_GAP 持续把同一幅画面再编出去（内容没变，编出来的帧很小）。
        // 不能让码流变稀：有的解码器（实测安卓硬解）总是压着一帧，等下一帧到了才吐上一帧。
        // 以前静止时 2 秒才发一帧，对端量到的“解码耗时”就是 2 秒，画面一动它按这个数排播放，
        // 头十几秒大半的帧被丢掉；停下来时最后那幅画面也要晚 2 秒才显示。
        // 关键帧不用另外补：帧一直在出，编码器自己的间隔（10 秒）和对端的请求就够了
        if !self.enc.held.load(Ordering::Relaxed) && self.enc.last_encode.lock().unwrap().elapsed() >= IDLE_GAP {
            self.enc.reencode_last();
        }
        None
    }
    fn force_keyframe(&mut self) {
        self.enc.force_key.store(true, Ordering::Relaxed);
        // 关键帧往往是糊的：后面接着补清晰
        self.refine_left = 20;
        // 画面静止时没有新帧触发编码，直接用上一帧出关键帧
        if self.enc.last_encode.lock().unwrap().elapsed() > Duration::from_millis(100) {
            self.enc.reencode_last();
        }
    }
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn set_bitrate(&mut self, kbps: u32) {
        unsafe {
            let bps = cf_i32((kbps as i32).saturating_mul(1000));
            VTSessionSetProperty(self.enc.session, kVTCompressionPropertyKey_AverageBitRate, bps.0);
            let bytes = cf_i32(((kbps as f64) * 1000.0 / 8.0 * 1.5) as i32);
            let secs = cf_f64(1.0);
            let limits = Cf(CFArrayCreate(std::ptr::null(), [bytes.0, secs.0].as_ptr(), 2, &kCFTypeArrayCallBacks as *const c_void));
            VTSessionSetProperty(self.enc.session, kVTCompressionPropertyKey_DataRateLimits, limits.0);
        }
    }
    fn hardware(&self) -> bool {
        true
    }
    fn throttles_itself(&self) -> bool {
        true
    }
    fn set_max_fps(&mut self, fps: u32) {
        self.enc.min_gap_us.store(if fps == 0 { 0 } else { 1_000_000 / fps as u64 }, Ordering::Relaxed);
    }
}

impl Drop for VtPipeline {
    fn drop(&mut self) {
        if let Some(mut c) = self.awake.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.synth_stop.store(true, Ordering::Relaxed);
        if let Some(s) = &self.stream {
            let _ = s.stop_capture();
        }
        // 拿着编码锁再让会话失效：stop_capture 返回时屏幕采集的回调线程可能还在 encode 里（或正要进去），
        // 以前不拿锁，一边送帧一边失效、释放会话，VideoToolbox 自己的缩放线程（切显示器时画面尺寸和会话不一致要缩放）
        // 会读到已释放的会话，空指针崩溃（0.12.71 Mac 切到虚拟屏时崩过一次）
        {
            let _g = self.enc.lock.lock().unwrap_or_else(|e| e.into_inner());
            self.enc.dead.store(true, Ordering::Relaxed);
            unsafe {
                VTCompressionSessionCompleteFrames(self.enc.session, CM_TIME_INVALID);
                VTCompressionSessionInvalidate(self.enc.session);
                CFRelease(self.enc.session as CFTypeRef);
            }
        }
        *self.enc.last_buffer.lock().unwrap() = None;
        // 会话已失效，不会再有回调，可以安全释放输出队列
        unsafe { drop(Arc::from_raw(self.out)) };
    }
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVPixelBufferCreate(a: CFTypeRef, w: usize, h: usize, fmt: u32, attrs: CFTypeRef, out: *mut *mut c_void) -> i32;
    fn CVPixelBufferLockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddressOfPlane(pb: *mut c_void, plane: usize) -> *mut u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(pb: *mut c_void, plane: usize) -> usize;
    static kCVPixelBufferIOSurfacePropertiesKey: CFTypeRef;
}

/// 调试用合成画面：静态的“文字”底纹 + 一块每帧都变的细节区 + 横着移动的色块。按设定帧率送进编码器，模拟一直在动的桌面
fn synth_motion(enc: Arc<Encoder>, w: u32, h: u32, fps: u32, stop: Arc<AtomicBool>) {
    let (w, h) = (w as usize, h as usize);
    let mut t = 0usize;
    let mut seed = 12345u32;
    // 硬件编码器要 IOSurface 做底的像素缓冲区
    let empty = cf_dict(&[], &[]);
    let attrs = cf_dict(&[unsafe { kCVPixelBufferIOSurfacePropertiesKey }], &[empty.0]);
    while !stop.load(Ordering::Relaxed) {
        let started = Instant::now();
        unsafe {
            let mut pb: *mut c_void = std::ptr::null_mut();
            if CVPixelBufferCreate(std::ptr::null(), w, h, u32::from_be_bytes(*b"420v"), attrs.0, &mut pb) != 0 || pb.is_null() {
                return;
            }
            CVPixelBufferLockBaseAddress(pb, 0);
            let (y, ys) = (CVPixelBufferGetBaseAddressOfPlane(pb, 0), CVPixelBufferGetBytesPerRowOfPlane(pb, 0));
            let (c, cs) = (CVPixelBufferGetBaseAddressOfPlane(pb, 1), CVPixelBufferGetBytesPerRowOfPlane(pb, 1));
            let (bx0, bx1, by0, by1) = (w / 10, w / 10 + w / 4, h / 5, h / 5 + h / 4);
            let mx = (t * 12) % w.max(1);
            for r in 0..h {
                let row = std::slice::from_raw_parts_mut(y.add(r * ys), w);
                for (x, p) in row.iter_mut().enumerate() {
                    *p = if r >= by0 && r < by1 && x >= bx0 && x < bx1 {
                        // 滚动的“文字”：每行字形不同，整块每帧上移 3 像素
                        let rr = r + t * 3;
                        let glyph = ((x / 9).wrapping_mul(2654435761) ^ (rr / 18).wrapping_mul(40503)) >> 7;
                        if (rr % 18) < 12 && (x % 9) < 6 && (glyph >> ((rr % 18) / 3 + (x % 9) / 2)) & 1 == 1 { 30 } else { 235 }
                    } else if r >= h * 3 / 5 && r < h * 3 / 5 + h / 8 && x >= w / 2 && x < w / 2 + w / 8 {
                        // 一小块每帧都变的噪点（类似窗口里在放视频），让画面需要几 Mbps
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        (seed >> 24) as u8
                    } else if x >= mx && x < mx + 120 && r > h / 2 && r < h / 2 + 120 {
                        200
                    } else if (r / 14) % 3 != 0 && ((x / 7) ^ (r / 3)) % 5 == 0 {
                        40
                    } else {
                        235
                    };
                }
            }
            for r in 0..h / 2 {
                std::ptr::write_bytes(c.add(r * cs), 128, w);
            }
            CVPixelBufferUnlockBaseAddress(pb, 0);
            enc.encode(pb, true);
            CFRelease(pb as CFTypeRef);
        }
        t += 1;
        let gap = Duration::from_micros(1_000_000 / fps.max(1) as u64);
        if let Some(rest) = gap.checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}
