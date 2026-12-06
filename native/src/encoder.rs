//! H.264 编码。第一版用 OpenH264 软件编码打通全链路；
//! 第 2 阶段按平台换成 VideoToolbox（Mac）/ Media Foundation（Windows）硬件编码。
use crate::capture::Frame;
use anyhow::Result;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, UsageType};
use openh264::formats::YUVSlices;
use openh264::OpenH264API;

pub struct H264 {
    enc: Encoder,
    pub width: usize,
    pub height: usize,
}

impl H264 {
    pub fn new(width: usize, height: usize, fps: u32, kbps: u32) -> Result<Self> {
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(kbps.saturating_mul(1000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .skip_frames(true)
            // 每 4 秒一个关键帧兜底：丢包后浏览器最多卡 4 秒就能恢复
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps.max(1) * 4))
            .num_threads(4);
        let enc = Encoder::with_api_config(OpenH264API::from_source(), cfg)?;
        Ok(Self { enc, width, height })
    }

    /// 编码一帧，返回 Annex-B 格式的 H.264 码流；码率控制决定跳帧时返回空
    pub fn encode(&mut self, f: &Frame, keyframe: bool) -> Result<Vec<u8>> {
        if keyframe {
            self.enc.force_intra_frame();
        }
        let w = f.width;
        let src = YUVSlices::new(f.planes(), (w, f.height), (w, w / 2, w / 2));
        Ok(self.enc.encode(&src)?.to_vec())
    }
}
