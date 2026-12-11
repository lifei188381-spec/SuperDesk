//! AV1 码流整理：把编码器吐出来的东西整理成 WebRTC 能发的“裸 AV1 单元（OBU）序列”。
//!
//! 坑：各家硬件编码器的输出格式不一样。NVIDIA 给的就是裸单元；Intel 的 Media Foundation AV1 编码器
//! 却按 IVF 文件格式包了一层——第一帧前面是 32 字节的文件头（"DKIF"…"AV01"），之后每帧前面是 12 字节的帧头
//! （4 字节帧长 + 8 字节时间戳）。原样发出去，接收端看到的开头不是单元头，一帧也解不出来（黑屏）。
//! 另外不保证每个关键帧都带序列头：带了就记下来，没带的关键帧补上，接收端从任何一个关键帧都能开始解。
//! 纯函数，不依赖平台，方便测。

/// 一个单元：类型（1 序列头 / 2 时间分隔 / 6 帧……）和它在码流里的起止位置
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obu {
    pub kind: u8,
    pub start: usize,
    pub end: usize,
}

/// 按“带长度的单元”逐个切开；开头不是合法的单元头、或者有单元不带长度、长度越界，都返回 None
pub fn obus(d: &[u8]) -> Option<Vec<Obu>> {
    let mut v = Vec::new();
    let mut i = 0;
    while i < d.len() {
        let start = i;
        let b = d[i];
        // 最高位（forbidden bit）必须是 0；类型 0 是保留的
        if b & 0x80 != 0 || (b >> 3) & 15 == 0 {
            return None;
        }
        i += 1 + usize::from(b & 4 != 0);
        if b & 2 == 0 {
            return None;
        }
        let (mut len, mut shift) = (0usize, 0);
        loop {
            let x = *d.get(i)?;
            i += 1;
            len |= ((x & 0x7f) as usize) << shift;
            shift += 7;
            if x & 0x80 == 0 {
                break;
            }
            if shift >= 56 {
                return None;
            }
        }
        i = i.checked_add(len)?;
        if i > d.len() {
            return None;
        }
        v.push(Obu { kind: (b >> 3) & 15, start, end: i });
    }
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

/// 去掉 IVF 的文件头和帧头（不是 IVF 的原样返回）。帧头只在去掉以后能切成合法单元、而原样切不开时才去，免得误伤
pub fn strip_ivf(d: &[u8]) -> &[u8] {
    let mut d = d;
    if d.len() >= 32 && &d[..4] == b"DKIF" {
        let hl = u16::from_le_bytes([d[6], d[7]]) as usize;
        if (32..=d.len()).contains(&hl) {
            d = &d[hl..];
        }
    }
    if obus(d).is_none() && d.len() > 12 {
        let sz = u32::from_le_bytes([d[0], d[1], d[2], d[3]]) as usize;
        if sz == d.len() - 12 && obus(&d[12..]).is_some() {
            d = &d[12..];
        }
    }
    d
}

/// 编码器格式描述里的序列头（Media Foundation 的 MF_MT_MPEG_SEQUENCE_HEADER）：
/// 可能是 av1C 配置记录（第一字节 0x81，后面 3 字节参数，再后面是单元），也可能直接就是单元
pub fn seq_from_config(blob: &[u8]) -> Option<Vec<u8>> {
    let body = if blob.len() > 4 && blob[0] == 0x81 { &blob[4..] } else { blob };
    let list = obus(body)?;
    list.iter().find(|o| o.kind == 1).map(|o| body[o.start..o.end].to_vec())
}

/// 整理一帧：去 IVF 包装；带序列头的记进 `seq`；没带序列头的关键帧补上（放在时间分隔之后）
pub fn normalize(data: &[u8], key: bool, seq: &mut Vec<u8>) -> Vec<u8> {
    let d = strip_ivf(data);
    let Some(list) = obus(d) else { return d.to_vec() };
    if let Some(o) = list.iter().find(|o| o.kind == 1) {
        *seq = d[o.start..o.end].to_vec();
        return d.to_vec();
    }
    if !key || seq.is_empty() {
        return d.to_vec();
    }
    let at = if list[0].kind == 2 { list[0].end } else { 0 };
    let mut v = Vec::with_capacity(d.len() + seq.len());
    v.extend_from_slice(&d[..at]);
    v.extend_from_slice(seq);
    v.extend_from_slice(&d[at..]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    // 时间分隔（空）、序列头（3 字节）、帧（2 字节）
    const TD: [u8; 2] = [0x12, 0x00];
    const SEQ: [u8; 5] = [0x0a, 0x03, 1, 2, 3];
    const FRAME: [u8; 4] = [0x32, 0x02, 9, 9];

    fn ivf_frame(payload: &[u8]) -> Vec<u8> {
        let mut v = (payload.len() as u32).to_le_bytes().to_vec();
        v.extend_from_slice(&[0u8; 8]);
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn strips_ivf_file_and_frame_headers() {
        let tu: Vec<u8> = [&TD[..], &SEQ, &FRAME].concat();
        let mut first = b"DKIF\x00\x00\x20\x00AV01".to_vec();
        first.resize(32, 0);
        first.extend(ivf_frame(&tu));
        assert_eq!(strip_ivf(&first), &tu[..]);
        let later: Vec<u8> = [&TD[..], &FRAME].concat();
        assert_eq!(strip_ivf(&ivf_frame(&later)), &later[..]);
        // 本来就是裸单元的不动
        assert_eq!(strip_ivf(&tu), &tu[..]);
    }

    #[test]
    fn adds_seq_header_to_bare_keyframes() {
        let mut seq = Vec::new();
        let first: Vec<u8> = [&TD[..], &SEQ, &FRAME].concat();
        assert_eq!(normalize(&first, true, &mut seq), first);
        assert_eq!(seq, SEQ);
        let key: Vec<u8> = [&TD[..], &FRAME].concat();
        assert_eq!(normalize(&ivf_frame(&key), true, &mut seq), [&TD[..], &SEQ, &FRAME].concat());
        // 非关键帧不补
        assert_eq!(normalize(&key, false, &mut seq), key);
    }

    #[test]
    fn config_record() {
        let mut blob = vec![0x81, 0, 0, 0];
        blob.extend_from_slice(&SEQ);
        assert_eq!(seq_from_config(&blob).as_deref(), Some(&SEQ[..]));
        assert_eq!(seq_from_config(&SEQ).as_deref(), Some(&SEQ[..]));
    }
}
