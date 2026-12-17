//! macOS 硬件编码流水线：ScreenCaptureKit 输出的 CVPixelBuffer 直接送进 VideoToolbox，全程不拷贝像素。
//! 低延迟设置：实时模式、低延迟码率控制、禁用 B 帧，Constrained Baseline 与浏览器协商的 42e01f 一致。
//!
//! 真彩（4:4:4）：Apple 芯片的硬件 HEVC 编码器有 Main444 档次（苹果没写进头文件，向编码器查询支持的档次才看得到，
//! 实测 M3 Pro / M4 都有）。坑：开着低延迟码控时，只有送进去的就是 8 位 4:4:4（444v）才真编 4:4:4，
//! 送 BGRA、420、10 位的 xf44 都会被悄悄编成 4:2:0。所以真彩时采集改要 BGRA（采 420v 色度已经丢了），
//! 用系统的像素转换在显卡上转成 444v 再编；每个关键帧再核对一次 SPS 里的色度格式，编码器没按 4:4:4 编就如实报。
//! H.264 的 High 4:4:4 档次编码器也接受，但出来的还是 4:2:0，不能用。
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
    fn VTSessionCopySupportedPropertyDictionary(session: *mut c_void, out: *mut CFTypeRef) -> OSStatus;
    fn VTPixelTransferSessionCreate(allocator: CFTypeRef, out: *mut *mut c_void) -> OSStatus;
    fn VTPixelTransferSessionTransferImage(session: *mut c_void, src: *mut c_void, dst: *mut c_void) -> OSStatus;
    fn VTPixelTransferSessionInvalidate(session: *mut c_void);
    static kVTPropertySupportedValueListKey: CFTypeRef;
    static kVTCompressionPropertyKey_YCbCrMatrix: CFTypeRef;
    static kVTCompressionPropertyKey_ColorPrimaries: CFTypeRef;
    static kVTCompressionPropertyKey_TransferFunction: CFTypeRef;
    static kVTPixelTransferPropertyKey_DestinationYCbCrMatrix: CFTypeRef;
    static kVTPixelTransferPropertyKey_DestinationColorPrimaries: CFTypeRef;
    static kVTPixelTransferPropertyKey_DestinationTransferFunction: CFTypeRef;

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
    fn CFStringCreateWithCString(allocator: CFTypeRef, s: *const std::ffi::c_char, encoding: u32) -> CFTypeRef;
    fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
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
fn cf_str(s: &std::ffi::CStr) -> Cf {
    Cf(unsafe { CFStringCreateWithCString(std::ptr::null(), s.as_ptr(), 0x0800_0100) }) // kCFStringEncodingUTF8
}
/// HEVC 4:4:4 8 位档次的名字（头文件里没有这个常量，值就是这个字符串）
const MAIN444: &std::ffi::CStr = c"HEVC_Main444_AutoLevel";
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

/// 各环节的计数和耗时（给 detail() 出排障信息用）：帧率上不去时要分得清是系统没给画面、被限帧率扣了、
/// 编码器压着帧，还是编码本身慢。每次 detail() 读完清零
#[derive(Default)]
struct Stats {
    /// 采集回调给了像素的次数 / 没带像素的次数（画面没变时系统也可能回调）
    cap: AtomicU32,
    cap_empty: AtomicU32,
    /// 新画面被扣下没立刻编：编码器里已经压满了 / 限帧率还没到点
    held_busy: AtomicU32,
    held_gap: AtomicU32,
    /// 送进编码器的帧数：新画面 / 拿旧画面重编（静止重发、补清晰）
    sub_fresh: AtomicU32,
    sub_again: AtomicU32,
    /// 耗时合计（微秒）：转 4:4:4、提交给编码器的那一下调用、从提交到编完
    conv_us: AtomicU64,
    conv_n: AtomicU32,
    submit_us: AtomicU64,
    enc_us: AtomicU64,
    enc_n: AtomicU32,
    enc_max_us: AtomicU64,
    /// 最近编完的那一帧的耗时（上报“编码耗时”用，不清零）
    last_enc_us: AtomicU64,
    /// 已提交、还没编完的帧各自的提交时刻（低延迟编码按提交顺序出帧）
    pending: Mutex<VecDeque<Instant>>,
    since: Mutex<Option<Instant>>,
}

impl Stats {
    fn take(&self) -> String {
        let g = |a: &AtomicU32| a.swap(0, Ordering::Relaxed);
        let u = |a: &AtomicU64| a.swap(0, Ordering::Relaxed);
        let secs = self.since.lock().unwrap().replace(Instant::now()).map_or(0.0, |t| t.elapsed().as_secs_f64());
        let (cap, empty, busy, gap, fresh, again) = (g(&self.cap), g(&self.cap_empty), g(&self.held_busy), g(&self.held_gap), g(&self.sub_fresh), g(&self.sub_again));
        let (conv, conv_n, submit, enc, enc_n, enc_max) = (u(&self.conv_us), g(&self.conv_n), u(&self.submit_us), u(&self.enc_us), g(&self.enc_n), u(&self.enc_max_us));
        if secs < 0.2 {
            return String::new();
        }
        let ps = |n: u32| n as f64 / secs;
        let avg = |us: u64, n: u32| if n > 0 { us as f64 / n as f64 / 1000.0 } else { 0.0 };
        format!(
            "采集给画面 {:.0} 次/秒（空回调 {:.0}）｜送编：新画面 {:.0}、重编 {:.0} 帧/秒｜扣下：编码器忙 {:.0}、限帧率 {:.0} 次/秒｜转色{:.1} 提交{:.1} 编码{:.1}（最长{:.1}）毫秒",
            ps(cap), ps(empty), ps(fresh), ps(again), ps(busy), ps(gap), avg(conv, conv_n), avg(submit, fresh + again), avg(enc, enc_n), enc_max as f64 / 1000.0
        )
    }
}

/// 编码输出队列：VideoToolbox 回调线程写入，流水线读取
#[derive(Default)]
struct Output {
    stats: Arc<Stats>,
    queue: Mutex<VecDeque<Encoded>>,
    cv: Condvar,
    /// 送进编码器、还没编完的帧数（见 `MAX_INFLIGHT`）
    inflight: Arc<AtomicU32>,
    /// 编出来的是 H.265（参数集要按 HEVC 的取法：VPS/SPS/PPS）
    hevc: bool,
    /// 要的是 4:4:4：每个关键帧从 SPS 里读实际的色度格式，存 chroma_format_idc + 1（0 = 还没读到）
    want444: bool,
    chroma: std::sync::atomic::AtomicU8,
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
    /// 真彩：采到的 BGRA 先转成 8 位 4:4:4 再编（见文件头）；转换出过错（只报一次）
    to444: Option<To444>,
    to444_err: AtomicBool,
    /// 会议合成器：图层在送进编码器（和转 4:4:4）之前叠上去（见 compose/mod.rs、docs/compositor.md 第 5 节）
    compose: Option<MacCompose>,
    /// 和 Output 里的是同一份
    stats: Arc<Stats>,
}

/// 编码器里最多同时压着几帧。编码器跟不上（120 帧、4K、或者别的程序也在用硬件编码器）时，
/// 再送的帧会在编码器里排队，延迟一路涨上去（实测排到 80 多毫秒）。超过这个数，新画面先扣着（只留最新一幅），
/// 等前面的编完再送：帧率降下来，但延迟不涨
const MAX_INFLIGHT: u32 = 2;
unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}

impl Encoder {
    /// 一幅新采到的画面：会议里先叠图层（记下原始画面，屏幕不动、图层在变时拿它重叠），再按需转 4:4:4
    fn encode_new(&self, buffer: *mut c_void) {
        if let Some(mc) = &self.compose {
            unsafe { CFRetain(buffer as CFTypeRef) };
            *mc.last_src.lock().unwrap() = Some(RetainedBuffer(buffer));
            if let Some(d) = mc.apply(buffer) {
                self.encode_fresh(d);
                unsafe { CFRelease(d as CFTypeRef) };
                return;
            }
        }
        self.encode_fresh(buffer)
    }

    /// 屏幕没有新画面、但图层变了（摄像头一直在动、主讲人挪了小窗）：拿最近一幅原始画面重新叠一次
    fn recompose(&self) {
        let Some(mc) = &self.compose else { return };
        if mc.comp.version() == mc.ver.load(Ordering::Relaxed) {
            return;
        }
        let pb = {
            let g = mc.last_src.lock().unwrap();
            match g.as_ref() {
                Some(b) => unsafe { CFRetain(b.0 as CFTypeRef) as *mut c_void },
                None => return,
            }
        };
        match mc.apply(pb) {
            Some(d) => {
                self.encode_fresh(d);
                unsafe { CFRelease(d as CFTypeRef) };
            }
            // 图层都去掉了：把干净的画面编一帧，免得最后一幅带着图层的画面一直留在对端
            None => self.encode_fresh(pb),
        }
        unsafe { CFRelease(pb as CFTypeRef) };
    }

    /// 真彩时先在显卡上转成 4:4:4，再编
    fn encode_fresh(&self, buffer: *mut c_void) {
        let Some(c) = &self.to444 else {
            return self.encode(buffer, true);
        };
        let t0 = Instant::now();
        let r = c.convert(buffer);
        self.stats.conv_us.fetch_add(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
        self.stats.conv_n.fetch_add(1, Ordering::Relaxed);
        match r {
            Ok(d) => {
                self.encode(d, true);
                unsafe { CFRelease(d as CFTypeRef) };
            }
            Err(e) => {
                if !self.to444_err.swap(true, Ordering::Relaxed) {
                    log::error!("画面转 4:4:4 失败：{e:#}");
                }
            }
        }
    }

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
                if busy { &self.stats.held_busy } else { &self.stats.held_gap }.fetch_add(1, Ordering::Relaxed);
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
        if keep { &self.stats.sub_fresh } else { &self.stats.sub_again }.fetch_add(1, Ordering::Relaxed);
        let t_submit = Instant::now();
        self.stats.pending.lock().unwrap().push_back(t_submit);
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
        self.stats.submit_us.fetch_add(t_submit.elapsed().as_micros() as u64, Ordering::Relaxed);
        if status != 0 {
            log::warn!("VideoToolbox 编码失败：{status}");
            dec_inflight(&self.inflight);
            // 没进编码器，不会有回调：把刚记的提交时刻拿掉
            self.stats.pending.lock().unwrap().pop_back();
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
    if let Some(t) = out.stats.pending.lock().unwrap().pop_front() {
        let us = t.elapsed().as_micros() as u64;
        out.stats.enc_us.fetch_add(us, Ordering::Relaxed);
        out.stats.enc_n.fetch_add(1, Ordering::Relaxed);
        out.stats.enc_max_us.fetch_max(us, Ordering::Relaxed);
        out.stats.last_enc_us.store(us, Ordering::Relaxed);
    }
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
                    let ps = std::slice::from_raw_parts(p, n);
                    // 真彩：核对编码器实际用的色度格式（HEVC 的 SPS 是 33 号 NAL）
                    if out.hevc && out.want444 && n > 2 && (ps[0] >> 1) & 0x3f == 33 {
                        if let Some(idc) = hevc_sps_chroma(ps) {
                            let was = out.chroma.swap(idc as u8 + 1, Ordering::Relaxed);
                            if idc != 3 && was != idc as u8 + 1 {
                                log::error!("要了 4:4:4，硬件编码器实际编的色度格式是 {idc}（3 才是 4:4:4）");
                            }
                        }
                    }
                    data.extend_from_slice(&[0, 0, 0, 1]);
                    data.extend_from_slice(ps);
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
            self.enc.stats.cap.fetch_add(1, Ordering::Relaxed);
            self.enc.encode_new(pb.as_ptr());
        } else {
            self.enc.stats.cap_empty.fetch_add(1, Ordering::Relaxed);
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
    /// 真彩流水线
    c444: bool,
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
    /// c444：真彩（HEVC 4:4:4，要先用 c444_caps 确认这台 Mac 支持）
    pub fn new(width: u32, height: u32, fps: u32, kbps: u32, hevc: bool, c444: bool) -> Result<Self> {
        if c444 && !hevc {
            bail!("Mac 上的真彩只能用 H.265 编");
        }
        let to444 = if c444 { Some(To444::new(width, height)?) } else { None };
        // 会议合成器（本线程上有的话，见 compose/mod.rs）：采集改要 BGRA，图层在 RGB 上叠
        let compose = match crate::compose::for_thread() {
            Some(c) => Some(MacCompose::new(c, width, height)?),
            None => None,
        };
        let rgb = c444 || compose.is_some();
        let out = Arc::into_raw(Arc::new(Output { hevc, want444: c444, ..Default::default() }));
        let session = match unsafe { create_session(width, height, fps, kbps, hevc, c444, rgb, out as *mut c_void) } {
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
            to444,
            to444_err: AtomicBool::new(false),
            compose,
            stats: unsafe { (*out).stats.clone() },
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
            // 会议里共享整块屏：本程序自己的窗口（会议窗口、主窗口）不拍进去
            let me = std::process::id() as i32;
            let no_self = crate::displays::capture_no_self();
            let all_windows = if no_self && all_windows.is_empty() { content.windows() } else { all_windows };
            let excluded: Vec<&screencapturekit::shareable_content::SCWindow> = all_windows
                .iter()
                .filter(|w| exclude_ids.contains(&w.window_id()) || (no_self && w.owning_application().is_some_and(|a| a.process_id() == me)))
                .collect();
            if excluded.len() < exclude_ids.len() {
                log::warn!("隐私屏：要排除的遮罩窗口 {exclude_ids:?} 只找到 {} 个", excluded.len());
            }
            // 会议里“共享应用”：这块屏上只要选中的几个应用（加上图层子进程的窗口），别的地方是黑的（见 sharepick.rs）
            let apps = crate::displays::capture_apps();
            let filter = if apps.is_empty() {
                SCContentFilter::create().with_display(display).with_excluding_windows(&excluded).build()?
            } else {
                let pids = crate::sharepick::capture_pids(&apps);
                let all_apps = content.applications();
                let sel: Vec<&screencapturekit::shareable_content::SCRunningApplication> = all_apps.iter().filter(|a| pids.contains(&a.process_id())).collect();
                // 注意：ScreenCaptureKit 的 with_including_applications(&sel, &excepting) 里，
                // exceptingWindows 是对“包含规则”的反选列表：不在 sel 里的窗口放进去反而会被强制拍进来！
                // 所以这里只保留确实属于 sel 应用内的被排除窗口（如 SuperDesk 不在 sel 里，绝不能传进来）。
                let app_excluded: Vec<&screencapturekit::shareable_content::SCWindow> = excluded
                    .iter()
                    .copied()
                    .filter(|w| w.owning_application().is_some_and(|a| pids.contains(&a.process_id())))
                    .collect();
                log::info!("只采 {} 个应用的窗口（选了 {} 个，另排除 {} 个窗口）", sel.len(), apps.len(), app_excluded.len());
                SCContentFilter::create().with_display(display).with_including_applications(&sel, &app_excluded).build()?
            };
            // 真彩：要 BGRA（420v 色度在采集时就丢了），sRGB 色彩空间，再自己转 4:4:4。
            // 会议合成也要 BGRA（图层在 RGB 上叠），编码器自己转 4:2:0
            let config = SCStreamConfiguration::new()
                .with_width(width)
                .with_height(height)
                .with_pixel_format(if rgb { PixelFormat::BGRA } else { PixelFormat::YCbCr_420v });
            let config = if rgb { config.with_color_space_name("kCGColorSpaceSRGB").map_err(|e| anyhow!("设色彩空间失败：{e:?}"))? } else { config };
            let config = config
                .with_minimum_frame_interval(&SckTime::new(1, fps.max(1) as i32))
                // 控制端自己画指针时，画面里就不带指针了（见 cursor.rs）
                .with_shows_cursor(crate::cursor::need_baked())
                .with_queue_depth(6);
            let mut stream = SCStream::new(&filter, &config)?;
            // 采集回调放到最高优先级的队列上：编码是在这个回调里提交的，编码器干活的优先级跟着提交它的线程走。
            // 默认队列优先级低，系统把编码排到能效核上，4K 一帧要 19 毫秒（实测帧率封顶 53）；高优先级下是 5～8 毫秒
            static QUEUE: std::sync::OnceLock<screencapturekit::dispatch_queue::DispatchQueue> = std::sync::OnceLock::new();
            let queue = QUEUE.get_or_init(|| screencapturekit::dispatch_queue::DispatchQueue::new("local.superdesk.capture", screencapturekit::dispatch_queue::DispatchQoS::UserInteractive));
            stream.add_output_handler_with_queue(Handler { enc: enc.clone() }, SCStreamOutputType::Screen, Some(queue))?;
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
        log::info!("VideoToolbox 硬件编码：{}{} {width}x{height} @{fps}fps {kbps}kbps", if hevc { "H.265" } else { "H.264" }, if c444 { " 4:4:4 真彩" } else { "" });
        // -d 不让显示器睡，-w 跟着本进程走：本进程意外退出时它也自己结束
        let awake = std::process::Command::new("/usr/bin/caffeinate").args(["-d", "-w", &std::process::id().to_string()]).spawn().ok();
        Ok(Self { stream, synth_stop, enc, out, size: (width, height), awake, refine_left: 20, seen_fresh: 0, _guard: crate::overlay::StreamGuard::new(), c444 })
    }
}

/// 这台 Mac 能不能硬件编 H.265（建一个小的编码会话试试，结果缓存）
pub fn hevc_available() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| unsafe {
        match create_session(1280, 720, 30, 2000, true, false, false, std::ptr::null_mut()) {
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

/// 这台 Mac 能不能编真彩：(H.264 4:4:4, H.265 4:4:4)，不能时是原因。看硬件 HEVC 编码器报的档次列表里有没有 Main444
/// （H.264 一律不能：High 4:4:4 档次编码器接受，出来的却是 4:2:0）。结果缓存
pub fn c444_caps() -> std::result::Result<(bool, bool), String> {
    static C: std::sync::OnceLock<std::result::Result<(bool, bool), String>> = std::sync::OnceLock::new();
    C.get_or_init(|| unsafe {
        let s = match create_session(1280, 720, 30, 2000, true, false, false, std::ptr::null_mut()) {
            Ok(s) => s,
            Err(e) => return Err(format!("对方的 Mac 不能硬件编 H.265，用不了真彩（{e:#}）")),
        };
        let mut d: CFTypeRef = std::ptr::null();
        let mut ok = false;
        if VTSessionCopySupportedPropertyDictionary(s, &mut d) == 0 && !d.is_null() {
            let p = CFDictionaryGetValue(d, kVTCompressionPropertyKey_ProfileLevel);
            let list = if p.is_null() { std::ptr::null() } else { CFDictionaryGetValue(p, kVTPropertySupportedValueListKey) };
            if !list.is_null() {
                let want = cf_str(MAIN444);
                ok = (0..CFArrayGetCount(list)).any(|i| CFEqual(CFArrayGetValueAtIndex(list, i), want.0) != 0);
            }
            CFRelease(d);
        }
        VTCompressionSessionInvalidate(s);
        CFRelease(s as CFTypeRef);
        if ok {
            log::info!("真彩：硬件 HEVC 编码器支持 Main444（4:4:4）");
            Ok((false, true))
        } else {
            log::info!("真彩：硬件 HEVC 编码器没有 Main444 档次");
            Err("对方 Mac 的硬件编码器编不了 4:4:4（需要 Apple 芯片的 Mac）".into())
        }
    })
    .clone()
}

/// 真彩用的像素转换：BGRA（sRGB）→ 8 位 4:4:4 YCbCr（BT.709 有限范围），在显卡上做，4K 一帧约 3.5 毫秒
struct To444 {
    session: *mut c_void,
    pool: *mut c_void,
}
unsafe impl Send for To444 {}
unsafe impl Sync for To444 {}

impl To444 {
    fn new(w: u32, h: u32) -> Result<Self> {
        unsafe {
            let mut session = std::ptr::null_mut();
            let st = VTPixelTransferSessionCreate(std::ptr::null(), &mut session);
            if st != 0 || session.is_null() {
                bail!("建像素转换会话失败：{st}");
            }
            VTSessionSetProperty(session, kVTPixelTransferPropertyKey_DestinationYCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2);
            VTSessionSetProperty(session, kVTPixelTransferPropertyKey_DestinationColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2);
            VTSessionSetProperty(session, kVTPixelTransferPropertyKey_DestinationTransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2);
            let (fmt, wv, hv) = (cf_i32(i32::from_be_bytes(*b"444v")), cf_i32(w as i32), cf_i32(h as i32));
            let empty = cf_dict(&[], &[]);
            let attrs = cf_dict(
                &[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey],
                &[fmt.0, wv.0, hv.0, empty.0],
            );
            let mut pool = std::ptr::null_mut();
            let st = CVPixelBufferPoolCreate(std::ptr::null(), std::ptr::null(), attrs.0, &mut pool);
            if st != 0 || pool.is_null() {
                VTPixelTransferSessionInvalidate(session);
                CFRelease(session as CFTypeRef);
                bail!("建 4:4:4 像素缓冲池失败：{st}");
            }
            Ok(Self { session, pool })
        }
    }

    /// 返回一个新的 4:4:4 缓冲区（调用方负责 CFRelease）
    fn convert(&self, src: *mut c_void) -> Result<*mut c_void> {
        unsafe {
            let mut dst = std::ptr::null_mut();
            let st = CVPixelBufferPoolCreatePixelBuffer(std::ptr::null(), self.pool, &mut dst);
            if st != 0 || dst.is_null() {
                bail!("从缓冲池取缓冲区失败：{st}");
            }
            let st = VTPixelTransferSessionTransferImage(self.session, src, dst);
            if st != 0 {
                CFRelease(dst as CFTypeRef);
                bail!("像素转换失败：{st}");
            }
            // 色彩标注随缓冲区进编码器、写进码流（解码端据此换回 RGB）
            CVBufferSetAttachment(dst, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, 1);
            CVBufferSetAttachment(dst, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, 1);
            CVBufferSetAttachment(dst, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2, 1);
            Ok(dst)
        }
    }
}

impl Drop for To444 {
    fn drop(&mut self) {
        unsafe {
            VTPixelTransferSessionInvalidate(self.session);
            CFRelease(self.session as CFTypeRef);
            CFRelease(self.pool as CFTypeRef);
        }
    }
}

/// 会议合成（docs/compositor.md 第 5 节）：采到的 BGRA 画面拷进自己缓冲池里的一块，把图层贴片盖上去，再送编码。
/// 采集给的缓冲区是 ScreenCaptureKit 自己池子里的，不能往上画。贴片只有小窗那么大，CPU 叠就够了：
/// 1080p 一帧拷贝 + 叠加约 1～2 毫秒，会议只有 15 帧
struct MacCompose {
    comp: Arc<crate::compose::Compositor>,
    pool: *mut c_void,
    size: (usize, usize),
    /// 最近一幅原始画面（屏幕不动时拿它重叠），以及上次叠的是合成器的哪个版本
    last_src: Mutex<Option<RetainedBuffer>>,
    ver: AtomicU64,
    warned: AtomicBool,
}
unsafe impl Send for MacCompose {}
unsafe impl Sync for MacCompose {}

const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

impl MacCompose {
    fn new(comp: Arc<crate::compose::Compositor>, w: u32, h: u32) -> Result<Self> {
        unsafe {
            let (fmt, wv, hv) = (cf_i32(BGRA as i32), cf_i32(w as i32), cf_i32(h as i32));
            let empty = cf_dict(&[], &[]);
            let attrs = cf_dict(
                &[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey],
                &[fmt.0, wv.0, hv.0, empty.0],
            );
            let mut pool = std::ptr::null_mut();
            let st = CVPixelBufferPoolCreate(std::ptr::null(), std::ptr::null(), attrs.0, &mut pool);
            if st != 0 || pool.is_null() {
                bail!("建合成用的像素缓冲池失败：{st}");
            }
            Ok(Self { comp, pool, size: (w as usize, h as usize), last_src: Mutex::new(None), ver: AtomicU64::new(0), warned: AtomicBool::new(false) })
        }
    }

    /// 叠好图层的新缓冲区（调用方负责 CFRelease）。没有图层、或者画面不是 BGRA 时返回 None：照原样编
    fn apply(&self, src: *mut c_void) -> Option<*mut c_void> {
        unsafe {
            let (w, h) = (CVPixelBufferGetWidth(src), CVPixelBufferGetHeight(src));
            let scene = self.comp.scene(w as u32, h as u32);
            self.ver.store(scene.ver, Ordering::Relaxed);
            if scene.is_empty() {
                return None;
            }
            if CVPixelBufferGetPixelFormatType(src) != BGRA {
                if !self.warned.swap(true, Ordering::Relaxed) {
                    log::warn!("会议合成：采到的画面不是 BGRA，图层叠不上");
                }
                return None;
            }
            let mut dst = std::ptr::null_mut();
            let st = if (w, h) == self.size {
                CVPixelBufferPoolCreatePixelBuffer(std::ptr::null(), self.pool, &mut dst)
            } else {
                // 切显示器的一瞬间画面尺寸可能和池子不一样：单独建一块
                let empty = cf_dict(&[], &[]);
                let attrs = cf_dict(&[kCVPixelBufferIOSurfacePropertiesKey], &[empty.0]);
                CVPixelBufferCreate(std::ptr::null(), w, h, BGRA, attrs.0, &mut dst)
            };
            if st != 0 || dst.is_null() {
                return None;
            }
            if CVPixelBufferLockBaseAddress(src, 1) != 0 {
                CFRelease(dst as CFTypeRef);
                return None;
            }
            if CVPixelBufferLockBaseAddress(dst, 0) != 0 {
                CVPixelBufferUnlockBaseAddress(src, 1);
                CFRelease(dst as CFTypeRef);
                return None;
            }
            let (sb, sbpr) = (CVPixelBufferGetBaseAddress(src), CVPixelBufferGetBytesPerRow(src));
            let (db, dbpr) = (CVPixelBufferGetBaseAddress(dst), CVPixelBufferGetBytesPerRow(dst));
            let ok = !sb.is_null() && !db.is_null() && sbpr >= w * 4 && dbpr >= w * 4;
            if ok {
                for y in 0..h {
                    std::ptr::copy_nonoverlapping(sb.add(y * sbpr), db.add(y * dbpr), w * 4);
                }
                let canvas = std::slice::from_raw_parts_mut(db, dbpr * h);
                crate::compose::raster::blend(canvas, dbpr, w as u32, h as u32, &scene.tiles);
            }
            CVPixelBufferUnlockBaseAddress(dst, 0);
            CVPixelBufferUnlockBaseAddress(src, 1);
            if !ok {
                CFRelease(dst as CFTypeRef);
                return None;
            }
            // 色彩空间等标注跟着原始画面走
            CVBufferPropagateAttachments(src, dst);
            Some(dst)
        }
    }
}

impl Drop for MacCompose {
    fn drop(&mut self) {
        *self.last_src.lock().unwrap() = None;
        unsafe { CFRelease(self.pool as CFTypeRef) };
    }
}

/// 从 HEVC 的 SPS（带两字节 NAL 头）读 chroma_format_idc：0 黑白、1 是 4:2:0、2 是 4:2:2、3 是 4:4:4
fn hevc_sps_chroma(sps: &[u8]) -> Option<u32> {
    // 去掉防竞争字节（00 00 03 里的 03）
    let mut rb = Vec::with_capacity(sps.len());
    let mut zeros = 0;
    for &b in sps.iter().skip(2) {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rb.push(b);
    }
    let mut pos = 0usize;
    let mut read = |n: usize| -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *rb.get(pos / 8)?;
            v = (v << 1) | ((byte >> (7 - pos % 8)) & 1) as u32;
            pos += 1;
        }
        Some(v)
    };
    read(4)?; // sps_video_parameter_set_id
    let max_sub = read(3)? as usize;
    read(1)?; // temporal_id_nesting
    // profile_tier_level：通用部分 88 位 + level 8 位
    for _ in 0..12 {
        read(8)?;
    }
    let mut sub = Vec::new();
    for _ in 0..max_sub {
        sub.push((read(1)?, read(1)?));
    }
    if max_sub > 0 {
        for _ in max_sub..8 {
            read(2)?;
        }
    }
    for (p, l) in sub {
        if p == 1 {
            for _ in 0..11 {
                read(8)?;
            }
        }
        if l == 1 {
            read(8)?;
        }
    }
    let mut ue = || -> Option<u32> {
        let mut lz = 0;
        while read(1)? == 0 {
            lz += 1;
            if lz > 31 {
                return None;
            }
        }
        Some((1u32 << lz) - 1 + read(lz)?)
    };
    ue()?; // sps_seq_parameter_set_id
    ue()
}

/// rgb：送进来的是 BGRA（真彩、会议合成），要把色彩标注写进码流
unsafe fn create_session(width: u32, height: u32, fps: u32, kbps: u32, hevc: bool, c444: bool, rgb: bool, refcon: *mut c_void) -> Result<*mut c_void> {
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
    if c444 {
        // 真彩：这个档次设不上就是不支持，不能悄悄编成 4:2:0
        let p = cf_str(MAIN444);
        let st = VTSessionSetProperty(session, kVTCompressionPropertyKey_ProfileLevel, p.0);
        if st != 0 {
            VTCompressionSessionInvalidate(session);
            CFRelease(session as CFTypeRef);
            bail!("硬件编码器不接受 4:4:4 档次：{st}");
        }
    } else {
        let profile = if hevc { kVTProfileLevel_HEVC_Main_AutoLevel } else { kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel };
        set(kVTCompressionPropertyKey_ProfileLevel, profile, "ProfileLevel");
    }
    if rgb {
        // 色彩标注写进码流（VUI）：不写的话解码端只能猜矩阵，颜色会偏。送 BGRA 时编码器按这个矩阵转 YCbCr
        set(kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2, "YCbCrMatrix");
        set(kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2, "ColorPrimaries");
        set(kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2, "TransferFunction");
    }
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
        } else if self.enc.compose.is_some() && self.enc.last_fresh.lock().unwrap().elapsed() >= gap {
            // 会议图层变了、屏幕却没出新画面：按帧率重叠一次（下面最多等 IDLE_GAP，所以图层的变化 33 毫秒内就会看到）
            self.enc.recompose();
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
            let tw = Instant::now();
            q = out.cv.wait_timeout(q, wait).unwrap().0;
            crate::video::note_wait(tw.elapsed());
        }
        if let Some(e) = q.pop_front() {
            // 编码不在这个线程上做：把最近一帧从提交到编完的耗时记成这一帧的编码耗时
            crate::video::note_work(out.stats.last_enc_us.load(Ordering::Relaxed));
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
    fn detail(&mut self) -> String {
        self.enc.stats.take()
    }
    fn throttles_itself(&self) -> bool {
        true
    }
    fn set_max_fps(&mut self, fps: u32) {
        self.enc.min_gap_us.store(if fps == 0 { 0 } else { 1_000_000 / fps as u64 }, Ordering::Relaxed);
    }
    fn chroma444(&self) -> bool {
        // 还没读到 SPS 时按要的算；读到了以实际为准
        self.c444 && matches!(unsafe { &*self.out }.chroma.load(Ordering::Relaxed), 0 | 4)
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
        if let Some(mc) = &self.enc.compose {
            *mc.last_src.lock().unwrap() = None;
        }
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
    fn CVPixelBufferGetBaseAddress(pb: *mut c_void) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(pb: *mut c_void) -> usize;
    fn CVPixelBufferPoolCreate(a: CFTypeRef, pool_attrs: CFTypeRef, pb_attrs: CFTypeRef, out: *mut *mut c_void) -> i32;
    fn CVPixelBufferPoolCreatePixelBuffer(a: CFTypeRef, pool: *mut c_void, out: *mut *mut c_void) -> i32;
    fn CVBufferSetAttachment(buf: *mut c_void, key: CFTypeRef, value: CFTypeRef, mode: u32);
    fn CVBufferPropagateAttachments(src: *mut c_void, dst: *mut c_void);
    fn CVPixelBufferGetWidth(pb: *mut c_void) -> usize;
    fn CVPixelBufferGetHeight(pb: *mut c_void) -> usize;
    fn CVPixelBufferGetPixelFormatType(pb: *mut c_void) -> u32;
    static kCVPixelBufferIOSurfacePropertiesKey: CFTypeRef;
    static kCVPixelBufferPixelFormatTypeKey: CFTypeRef;
    static kCVPixelBufferWidthKey: CFTypeRef;
    static kCVPixelBufferHeightKey: CFTypeRef;
    static kCVImageBufferYCbCrMatrixKey: CFTypeRef;
    static kCVImageBufferColorPrimariesKey: CFTypeRef;
    static kCVImageBufferTransferFunctionKey: CFTypeRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CFTypeRef;
    static kCVImageBufferColorPrimaries_ITU_R_709_2: CFTypeRef;
    static kCVImageBufferTransferFunction_ITU_R_709_2: CFTypeRef;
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
        // 真彩：合成 BGRA 画面（上半是 1 像素宽的红蓝竖条，4:2:0 会把它们混成紫色），走和真实采集一样的转换
        if enc.to444.is_some() {
            unsafe {
                let mut pb: *mut c_void = std::ptr::null_mut();
                if CVPixelBufferCreate(std::ptr::null(), w, h, u32::from_be_bytes(*b"BGRA"), attrs.0, &mut pb) != 0 || pb.is_null() {
                    return;
                }
                CVPixelBufferLockBaseAddress(pb, 0);
                let (base, bpr) = (CVPixelBufferGetBaseAddress(pb), CVPixelBufferGetBytesPerRow(pb));
                for r in 0..h {
                    let row = std::slice::from_raw_parts_mut(base.add(r * bpr), w * 4);
                    for (x, p) in row.chunks_exact_mut(4).enumerate() {
                        let c: [u8; 4] = if r < h / 2 {
                            if x % 2 == 0 { [0, 0, 255, 255] } else { [255, 0, 0, 255] }
                        } else if ((x + t * 8) / 64 + r / 64) % 2 == 0 { [230, 230, 230, 255] } else { [30, 30, 30, 255] };
                        p.copy_from_slice(&c);
                    }
                }
                CVPixelBufferUnlockBaseAddress(pb, 0);
                enc.encode_new(pb);
                CFRelease(pb as CFTypeRef);
            }
            t += 1;
            let gap = Duration::from_micros(1_000_000 / fps.max(1) as u64);
            if let Some(rest) = gap.checked_sub(started.elapsed()) {
                std::thread::sleep(rest);
            }
            continue;
        }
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
            enc.encode_new(pb);
            CFRelease(pb as CFTypeRef);
        }
        t += 1;
        let gap = Duration::from_micros(1_000_000 / fps.max(1) as u64);
        if let Some(rest) = gap.checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}
