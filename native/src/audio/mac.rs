//! macOS：系统声音用 ScreenCaptureKit 采（macOS 13+，和采画面同一份录屏权限，不需要虚拟声卡）；
//! 播放用 AudioQueue 送到默认输出设备
use super::Ring;
use anyhow::{anyhow, Result};
use screencapturekit::cm::CMTime as SckTime;
use screencapturekit::prelude::*;
use std::ffi::c_void;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

// ---------- 采集 ----------

struct AudioOut {
    tx: Mutex<Sender<Vec<f32>>>,
}

impl SCStreamOutputTrait for AudioOut {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
        if !matches!(kind, SCStreamOutputType::Audio) {
            return;
        }
        let Ok(list) = sample.audio_buffer_list() else { return };
        let f32s = |b: &[u8]| -> Vec<f32> { b.chunks_exact(4).map(|c| f32::from_ne_bytes([c[0], c[1], c[2], c[3]])).collect() };
        // ScreenCaptureKit 给的是 32 位浮点；通常每个声道一块（非交错），也兼容一块里交错的情况
        let out = match list.num_buffers() {
            0 => return,
            1 => {
                let b = list.get(0).unwrap();
                let d = f32s(b.data());
                let mut o = Vec::with_capacity(d.len() * 2);
                super::to_stereo(&d, b.number_channels.max(1) as usize, &mut o);
                o
            }
            _ => {
                let l = f32s(list.get(0).unwrap().data());
                let r = f32s(list.get(1).unwrap().data());
                let mut o = Vec::with_capacity(l.len() * 2);
                for (a, b) in l.iter().zip(r.iter()) {
                    o.push(*a);
                    o.push(*b);
                }
                o
            }
        };
        let _ = self.tx.lock().unwrap().send(out);
    }
}

/// 画面输出不用，但不接一个的话系统会不停在日志里抱怨“找不到输出”
struct Discard;
impl SCStreamOutputTrait for Discard {
    fn did_output_sample_buffer(&self, _: CMSampleBuffer, _: SCStreamOutputType) {}
}

pub struct Capture {
    stream: SCStream,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.stream.stop_capture();
    }
}

pub fn open_capture(tx: Sender<Vec<f32>>) -> Result<Capture> {
    let content = SCShareableContent::get().map_err(|e| anyhow!("读取屏幕列表失败（检查录屏权限）：{e:?}"))?;
    let display = content.displays().into_iter().next().ok_or_else(|| anyhow!("没有找到显示器"))?;
    let filter = SCContentFilter::create().with_display(&display).with_excluding_windows(&[]).build()?;
    // 单独一条只要声音的流：画面给到最小、每秒一帧，基本不占资源；
    // 不采本进程自己放出来的声音（也就是控制端麦克风的声音），否则对方会听到自己的回声
    let config = SCStreamConfiguration::new()
        .with_width(16)
        .with_height(16)
        .with_minimum_frame_interval(&SckTime::new(1, 1))
        .with_captures_audio(true)
        .with_sample_rate(48_000)
        .with_channel_count(2)
        .with_excludes_current_process_audio(true);
    let mut stream = SCStream::new(&filter, &config)?;
    stream.add_output_handler(Discard, SCStreamOutputType::Screen)?;
    stream.add_output_handler(AudioOut { tx: Mutex::new(tx) }, SCStreamOutputType::Audio)?;
    stream.start_capture().map_err(|e| anyhow!("启动声音采集失败：{e:?}"))?;
    Ok(Capture { stream })
}

// ---------- 播放（AudioQueue） ----------

#[repr(C)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioQueueBuffer {
    capacity: u32,
    data: *mut c_void,
    size: u32,
    user: *mut c_void,
    pd_capacity: u32,
    pd: *mut c_void,
    pd_count: u32,
}

type AudioQueueRef = *mut c_void;
type OutputCallback = extern "C" fn(*mut c_void, AudioQueueRef, *mut AudioQueueBuffer);

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewOutput(
        fmt: *const AudioStreamBasicDescription,
        cb: OutputCallback,
        user: *mut c_void,
        run_loop: *const c_void,
        run_loop_mode: *const c_void,
        flags: u32,
        out: *mut AudioQueueRef,
    ) -> i32;
    fn AudioQueueAllocateBuffer(q: AudioQueueRef, size: u32, out: *mut *mut AudioQueueBuffer) -> i32;
    fn AudioQueueEnqueueBuffer(q: AudioQueueRef, buf: *mut AudioQueueBuffer, n: u32, pd: *const c_void) -> i32;
    fn AudioQueueStart(q: AudioQueueRef, at: *const c_void) -> i32;
    fn AudioQueueDispose(q: AudioQueueRef, immediate: u8) -> i32;
}

const RATE: u32 = 48_000;
const CH: u32 = 2;
/// 每块 10 毫秒，轮转 3 块
const BUF_FRAMES: u32 = 480;

extern "C" fn fill(user: *mut c_void, q: AudioQueueRef, buf: *mut AudioQueueBuffer) {
    unsafe {
        let ring = &*(user as *const Ring);
        let b = &mut *buf;
        let n = (b.capacity / 4) as usize;
        let out = std::slice::from_raw_parts_mut(b.data as *mut f32, n);
        ring.pull(out);
        b.size = (n * 4) as u32;
        AudioQueueEnqueueBuffer(q, buf, 0, std::ptr::null());
    }
}

pub struct Handle {
    q: AudioQueueRef,
    ring: *const Ring,
}
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            // 立即停止并销毁：之后不会再有回调，才能释放回调里用的缓冲
            AudioQueueDispose(self.q, 1);
            drop(Arc::from_raw(self.ring));
        }
    }
}

pub fn open_player() -> Result<(Handle, Arc<Ring>)> {
    let ring = Arc::new(Ring::new(CH as usize, RATE));
    let fmt = AudioStreamBasicDescription {
        sample_rate: RATE as f64,
        format_id: u32::from_be_bytes(*b"lpcm"),
        format_flags: 1 | 8, // 浮点 | 紧凑排列
        bytes_per_packet: 4 * CH,
        frames_per_packet: 1,
        bytes_per_frame: 4 * CH,
        channels_per_frame: CH,
        bits_per_channel: 32,
        reserved: 0,
    };
    let user = Arc::into_raw(ring.clone());
    let mut q: AudioQueueRef = std::ptr::null_mut();
    unsafe {
        // 不给 run loop：回调在 AudioQueue 自己的线程上跑
        let st = AudioQueueNewOutput(&fmt, fill, user as *mut c_void, std::ptr::null(), std::ptr::null(), 0, &mut q);
        if st != 0 || q.is_null() {
            drop(Arc::from_raw(user));
            return Err(anyhow!("AudioQueueNewOutput 失败：{st}"));
        }
        let h = Handle { q, ring: user };
        for _ in 0..3 {
            let mut b: *mut AudioQueueBuffer = std::ptr::null_mut();
            let st = AudioQueueAllocateBuffer(q, BUF_FRAMES * CH * 4, &mut b);
            if st != 0 {
                return Err(anyhow!("AudioQueueAllocateBuffer 失败：{st}"));
            }
            fill(user as *mut c_void, q, b);
        }
        let st = AudioQueueStart(q, std::ptr::null());
        if st != 0 {
            return Err(anyhow!("AudioQueueStart 失败：{st}"));
        }
        Ok((h, ring))
    }
}
