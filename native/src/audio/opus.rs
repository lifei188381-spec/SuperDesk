//! Opus 编解码。用的是 libopus 1.3.1 经 c2rust 转成的纯 Rust 版本（unsafe-libopus），
//! 不需要 cmake / C 编译器，Mac、Windows、Windows 7 交叉编译都一样直接编
use anyhow::{anyhow, Result};
use unsafe_libopus as op;
use unsafe_libopus::varargs::{VarArg, VarArgs};

pub const RATE: i32 = 48_000;
pub const CHANNELS: usize = 2;
/// 每帧 20 毫秒（每声道 960 个采样）
pub const FRAME: usize = 960;

pub struct Encoder(*mut op::OpusEncoder);
// 编码器只在一个线程里用
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(bitrate: i32) -> Result<Self> {
        let mut err = 0;
        let st = unsafe { op::opus_encoder_create(RATE, CHANNELS as i32, op::OPUS_APPLICATION_AUDIO, &mut err) };
        if st.is_null() || err != op::OPUS_OK {
            return Err(anyhow!("创建 Opus 编码器失败：{err}"));
        }
        let ctl = |req: i32, v: i32| unsafe { op::opus_encoder_ctl_impl(st, req, VarArgs::new(vec![VarArg::I32(v)])) };
        ctl(op::OPUS_SET_BITRATE_REQUEST, bitrate);
        ctl(op::OPUS_SET_VBR_REQUEST, 1);
        // 转译版没有 SIMD，复杂度取中间值，一路立体声只占很少的 CPU
        ctl(op::OPUS_SET_COMPLEXITY_REQUEST, 5);
        // 带内前向纠错：丢一个包时，对端能从下一个包里恢复出来
        ctl(op::OPUS_SET_INBAND_FEC_REQUEST, 1);
        ctl(op::OPUS_SET_PACKET_LOSS_PERC_REQUEST, 10);
        Ok(Self(st))
    }

    /// pcm：交错立体声，正好一帧（FRAME * 2 个采样）
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        let mut out = vec![0u8; 1500];
        let n = unsafe { op::opus_encode_float(self.0, pcm.as_ptr(), (pcm.len() / CHANNELS) as i32, out.as_mut_ptr(), out.len() as i32) };
        if n < 0 {
            return Err(anyhow!("Opus 编码失败：{n}"));
        }
        out.truncate(n as usize);
        Ok(out)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { op::opus_encoder_destroy(self.0) }
    }
}

pub struct Decoder(*mut op::OpusDecoder);
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self> {
        let mut err = 0;
        let st = unsafe { op::opus_decoder_create(RATE, CHANNELS as i32, &mut err) };
        if st.is_null() || err != op::OPUS_OK {
            return Err(anyhow!("创建 Opus 解码器失败：{err}"));
        }
        Ok(Self(st))
    }

    /// 解出交错立体声。data 为 None 时做丢包补偿；fec 为真时从这个包里取出“上一个包”的冗余数据。
    /// frames：期望的每声道采样数（丢包补偿 / 纠错时必须等于丢掉的那一帧的长度）。返回每声道采样数
    pub fn decode(&mut self, data: Option<&[u8]>, fec: bool, frames: usize, out: &mut Vec<f32>) -> Result<usize> {
        let start = out.len();
        out.resize(start + frames * CHANNELS, 0.0);
        let (p, len) = data.map(|d| (d.as_ptr(), d.len() as i32)).unwrap_or((std::ptr::null(), 0));
        let n = unsafe { op::opus_decode_float(self.0, p, len, out[start..].as_mut_ptr(), frames as i32, fec as i32) };
        if n < 0 {
            out.truncate(start);
            return Err(anyhow!("Opus 解码失败：{n}"));
        }
        out.truncate(start + n as usize * CHANNELS);
        Ok(n as usize)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { op::opus_decoder_destroy(self.0) }
    }
}

/// 一个包里有多少（每声道）采样，不认识就当 20 毫秒
pub fn packet_frames(data: &[u8]) -> usize {
    let n = unsafe { op::opus_packet_get_nb_samples(data.as_ptr(), data.len() as i32, RATE) };
    if n > 0 { n as usize } else { FRAME }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let mut e = Encoder::new(96_000).unwrap();
        let mut d = Decoder::new().unwrap();
        let mut out = Vec::new();
        for i in 0..20 {
            let pcm: Vec<f32> = (0..FRAME * 2).map(|k| ((i * FRAME + k / 2) as f32 * 0.05).sin() * 0.3).collect();
            let pkt = e.encode(&pcm).unwrap();
            assert!(!pkt.is_empty());
            assert_eq!(d.decode(Some(&pkt), false, FRAME, &mut out).unwrap(), FRAME);
        }
        assert!(out.iter().skip(FRAME * 20).any(|v| v.abs() > 0.1));
    }
}
