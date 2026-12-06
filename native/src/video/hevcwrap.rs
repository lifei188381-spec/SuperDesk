//! H.265 装进“H.264 外壳”发送：给 WebRTC 里不认 H.265、却能用 WebCodecs 硬解 H.265 的控制端用
//! （Windows 上的 Edge / 客户端窗口 WebView2：微软关掉了 WebRTC 的 H.265，强开会让渲染进程崩溃）。
//!
//! 视频轨照常按 H.264 协商，NACK、前向纠错、拥塞控制、关键帧请求这些 RTP 机制全都照旧。
//! 每帧 H.265 编码结果包成一个“H.264 帧”：关键帧前面带一组假的 SPS / PPS（16×16 的 baseline，合法但没人真去解），
//! 后面跟一个 IDR（关键帧）或普通片（其他帧）的 NAL，NAL 里装的才是真的 H.265 数据。
//! 浏览器收到后在“编码帧变换”里认出外壳、取出 H.265，交给 WebCodecs 硬解，不让它进 H.264 解码器（见 web/h265wc.js）。
//!
//! 外壳 NAL 的内容（去掉防竞争字节之后）：
//!   0xE0                片头前缀：first_mb_in_slice=0、slice_type=0、pic_parameter_set_id=0。
//!                       浏览器收包时会解析片头里的 PPS 编号，对不上就丢帧并要关键帧，所以必须是合法的 0 号
//!   "SDH5"              魔数
//!   版本 1、标志（bit0 关键帧；bit1 里面装的是 H.264 而不是 H.265；bit2 4:4:4 真彩）、序号（u16 大端，每帧加一，对端据此发现丢帧）、长度（u32 大端）
//!   H.265 数据（Annex-B）
//!   0x80                收尾字节：NAL 不能以 0 结尾，否则末尾的 0 会被当成下一个起始码的一部分
//! 整段按 H.264 的规矩插防竞争字节（00 00 后面跟 00～03 时插一个 03）：发送端的打包器按起始码切 NAL，
//! 不转义的话 H.265 数据里自带的起始码会把它切碎

/// 假的 SPS：baseline、level 3.1、16×16、0 号（逐位校验过，见提交说明）
const SPS: [u8; 6] = [0x67, 0x42, 0xc0, 0x1f, 0xda, 0x79];
/// 假的 PPS：0 号，引用 0 号 SPS
const PPS: [u8; 4] = [0x68, 0xce, 0x3c, 0x80];
const MAGIC: [u8; 4] = *b"SDH5";

/// 这一帧 H.265 是不是关键帧（含 IRAP 图像：NAL 类型 16～21）。按码流判断，不依赖各家编码器报的标志
pub fn is_irap(au: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            let t = (au[i + 3] >> 1) & 0x3f;
            if (16..=21).contains(&t) {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

/// 这一帧 H.264 是不是关键帧（IDR：NAL 类型 5）
pub fn is_idr_h264(au: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            if au[i + 3] & 0x1f == 5 {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

/// 把一帧 H.265（Annex-B）包成一帧 H.264（Annex-B），交给 H.264 的打包器发出去。
/// 也可以装 H.264（真彩会话里显卡编不了 H.265 4:4:4 时用 H.264 4:4:4），并标明是不是 4:4:4。
/// 真彩会话的页面按每个关键帧的标志重新配置解码器，所以中途换格式（显卡直编退回普通编码器）也接得上
pub fn wrap_ex(au: &[u8], seq: u16, inner_h264: bool, c444: bool) -> Vec<u8> {
    let key = if inner_h264 { is_idr_h264(au) } else { is_irap(au) };
    let mut raw = Vec::with_capacity(au.len() + 16);
    raw.push(0xE0);
    raw.extend_from_slice(&MAGIC);
    raw.push(1);
    raw.push(key as u8 | (inner_h264 as u8) << 1 | (c444 as u8) << 2);
    raw.extend_from_slice(&seq.to_be_bytes());
    raw.extend_from_slice(&(au.len() as u32).to_be_bytes());
    raw.extend_from_slice(au);
    raw.push(0x80);
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 64 + 24);
    if key {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&SPS);
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&PPS);
    }
    out.extend_from_slice(&[0, 0, 0, 1]);
    // nal_ref_idc=3 的 IDR / nal_ref_idc=2 的普通片
    out.push(if key { 0x65 } else { 0x41 });
    let mut zeros = 0;
    for &b in &raw {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}
