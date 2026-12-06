//! macOS 显示器信息；以及软件兜底流水线用的 I420 采集器（ScreenCaptureKit 输出 NV12，拆出 U、V）

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayCopyDisplayMode(display: u32) -> *mut std::ffi::c_void;
    fn CGDisplayModeGetPixelWidth(mode: *mut std::ffi::c_void) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: *mut std::ffi::c_void) -> usize;
    fn CGDisplayModeRelease(mode: *mut std::ffi::c_void);
}

pub fn main_display_id() -> u32 {
    unsafe { CGMainDisplayID() }
}

pub fn native_size() -> (u32, u32) {
    unsafe {
        let mode = CGDisplayCopyDisplayMode(CGMainDisplayID());
        if mode.is_null() {
            return (1920, 1080);
        }
        let s = (CGDisplayModeGetPixelWidth(mode) as u32, CGDisplayModeGetPixelHeight(mode) as u32);
        CGDisplayModeRelease(mode);
        s
    }
}

#[cfg(feature = "software-fallback")]
pub use capturer::MacCapturer;

#[cfg(feature = "software-fallback")]
mod capturer {
    use super::super::soft::{Capturer, Frame};
    use super::CGMainDisplayID;
    use screencapturekit::cm::CMTime;
    use screencapturekit::prelude::*;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    type Slot = Arc<(Mutex<Option<Frame>>, Condvar)>;

    struct Handler {
        slot: Slot,
    }

    impl SCStreamOutputTrait for Handler {
        fn did_output_sample_buffer(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
            if !matches!(kind, SCStreamOutputType::Screen) {
                return;
            }
            let Some(pb) = sample.pixel_buffer() else { return };
            let Ok(g) = pb.lock_read_only() else { return };
            if g.plane_count() < 2 {
                return;
            }
            let (w, h) = (g.width_of_plane(0) & !1, g.height_of_plane(0) & !1);
            let (ys, cs) = (g.bytes_per_row_of_plane(0), g.bytes_per_row_of_plane(1));
            let (Some(yb), Some(cb)) = (g.base_address_of_plane(0), g.base_address_of_plane(1)) else { return };
            let mut data = vec![0u8; w * h * 3 / 2];
            let (yp, uv) = data.split_at_mut(w * h);
            let (up, vp) = uv.split_at_mut((w / 2) * (h / 2));
            unsafe {
                for y in 0..h {
                    std::ptr::copy_nonoverlapping(yb.add(y * ys), yp.as_mut_ptr().add(y * w), w);
                }
                for y in 0..h / 2 {
                    let row = std::slice::from_raw_parts(cb.add(y * cs), w);
                    for x in 0..w / 2 {
                        up[y * (w / 2) + x] = row[2 * x];
                        vp[y * (w / 2) + x] = row[2 * x + 1];
                    }
                }
            }
            let (lock, cv) = &*self.slot;
            *lock.lock().unwrap() = Some(Frame { width: w, height: h, data });
            cv.notify_one();
        }
    }

    pub struct MacCapturer {
        stream: SCStream,
        slot: Slot,
        last: Option<Frame>,
    }

    impl MacCapturer {
        pub fn new(width: u32, height: u32, fps: u32) -> anyhow::Result<Self> {
            let content = SCShareableContent::get().map_err(|e| anyhow::anyhow!("读取屏幕列表失败（检查屏幕录制权限）：{e:?}"))?;
            let main_id = unsafe { CGMainDisplayID() };
            let displays = content.displays();
            let display = displays
                .iter()
                .find(|d| d.display_id() == main_id)
                .or_else(|| displays.first())
                .ok_or_else(|| anyhow::anyhow!("没有可采集的显示器"))?;
            let filter = SCContentFilter::create().with_display(display).with_excluding_windows(&[]).build()?;
            let config = SCStreamConfiguration::new()
                .with_width(width)
                .with_height(height)
                .with_pixel_format(PixelFormat::YCbCr_420v)
                .with_minimum_frame_interval(&CMTime::new(1, fps.max(1) as i32))
                .with_shows_cursor(true)
                .with_queue_depth(5);
            let slot: Slot = Arc::new((Mutex::new(None), Condvar::new()));
            let mut stream = SCStream::new(&filter, &config)?;
            stream.add_output_handler(Handler { slot: slot.clone() }, SCStreamOutputType::Screen)?;
            stream.start_capture()?;
            Ok(Self { stream, slot, last: None })
        }
    }

    impl Capturer for MacCapturer {
        fn next_frame(&mut self, timeout: Duration) -> Option<Frame> {
            let (lock, cv) = &*self.slot;
            let mut guard = lock.lock().unwrap();
            if guard.is_none() {
                guard = cv.wait_timeout(guard, timeout).unwrap().0;
            }
            let f = guard.take()?;
            self.last = Some(f.clone());
            Some(f)
        }
    }

    impl MacCapturer {
        /// 画面静止时 ScreenCaptureKit 不出新帧，用上一帧补发，保证对端能拿到关键帧
        #[allow(dead_code)]
        pub fn last_frame(&self) -> Option<Frame> {
            self.last.clone()
        }
    }

    impl Drop for MacCapturer {
        fn drop(&mut self) {
            let _ = self.stream.stop_capture();
        }
    }
}
