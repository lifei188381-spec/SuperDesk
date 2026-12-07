//! 从 H.265 关键帧里读出画面尺寸（SPS 里的编码尺寸和裁剪窗口），建解码器时告诉它

/// SPS 里的尺寸：(编码宽, 编码高, 显示区域 左, 上, 右, 下)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub coded_w: u32,
    pub coded_h: u32,
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    /// 色度格式：1 = 4:2:0，2 = 4:2:2，3 = 4:4:4
    pub chroma: u32,
}

/// 在一帧 Annex-B 里找 SPS（NAL 类型 33）并解析
pub fn sps_size(au: &[u8]) -> Option<Size> {
    let mut i = 0;
    while i + 4 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            let start = i + 3;
            if (au[start] >> 1) & 0x3f == 33 {
                let mut end = start;
                while end + 2 < au.len() && !(au[end] == 0 && au[end + 1] == 0 && au[end + 2] <= 1) {
                    end += 1;
                }
                let end = if end + 2 >= au.len() { au.len() } else { end };
                return parse_sps(&unescape(&au[start + 2..end]));
            }
            i = start;
        } else {
            i += 1;
        }
    }
    None
}

/// 把一段 Annex-B 码流按“新一帧的第一个条带”切成一帧一帧（自测时读文件用）
pub fn split_aus(data: &[u8]) -> Vec<Vec<u8>> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut aus: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut cur_has_slice = false;
    for (k, &s) in starts.iter().enumerate() {
        let mut e = if k + 1 < starts.len() { starts[k + 1] - 3 } else { data.len() };
        while e > s && data[e - 1] == 0 {
            e -= 1;
        }
        if e < s + 3 {
            continue;
        }
        let n = &data[s..e];
        let is_slice = (n[0] >> 1) & 0x3f < 32;
        let first = n[2] & 0x80 != 0;
        if ((is_slice && first) || (!is_slice && cur_has_slice)) && cur_has_slice {
            aus.push(std::mem::take(&mut cur));
            cur_has_slice = false;
        }
        cur.extend_from_slice(&[0, 0, 0, 1]);
        cur.extend_from_slice(n);
        cur_has_slice |= is_slice;
    }
    if cur_has_slice {
        aus.push(cur);
    }
    aus
}

fn unescape(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut zeros = 0;
    for &v in b {
        if zeros >= 2 && v == 3 {
            zeros = 0;
            continue;
        }
        out.push(v);
        zeros = if v == 0 { zeros + 1 } else { 0 };
    }
    out
}

struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.b.get(self.pos / 8)?;
        let v = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(v as u32)
    }
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        self.pos += n;
        (self.pos <= self.b.len() * 8).then_some(())
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1 + self.bits(zeros)? as u64) as u32)
    }
}

fn parse_sps(rbsp: &[u8]) -> Option<Size> {
    let mut r = Bits { b: rbsp, pos: 0 };
    r.skip(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = r.bits(3)?;
    r.skip(1)?; // sps_temporal_id_nesting_flag
    // profile_tier_level：通用部分 88 位 + general_level_idc 8 位
    r.skip(96)?;
    let mut sub_profile = [false; 8];
    let mut sub_level = [false; 8];
    for i in 0..max_sub_layers_minus1 as usize {
        sub_profile[i] = r.bit()? == 1;
        sub_level[i] = r.bit()? == 1;
    }
    if max_sub_layers_minus1 > 0 {
        r.skip(2 * (8 - max_sub_layers_minus1 as usize))?;
    }
    for i in 0..max_sub_layers_minus1 as usize {
        if sub_profile[i] {
            r.skip(88)?;
        }
        if sub_level[i] {
            r.skip(8)?;
        }
    }
    r.ue()?; // sps_seq_parameter_set_id
    let chroma = r.ue()?;
    if chroma == 3 {
        r.skip(1)?; // separate_colour_plane_flag
    }
    let w = r.ue()?;
    let h = r.ue()?;
    let (mut left, mut right, mut top, mut bottom) = (0, 0, 0, 0);
    if r.bit()? == 1 {
        // 裁剪量以色度采样为单位：4:2:0 横竖都是 2，4:2:2 只有横向 2，4:4:4 都是 1
        let (sx, sy) = match chroma {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        left = r.ue()? * sx;
        right = r.ue()? * sx;
        top = r.ue()? * sy;
        bottom = r.ue()? * sy;
    }
    if w == 0 || h == 0 || w > 16384 || h > 16384 || left + right >= w || top + bottom >= h {
        return None;
    }
    Some(Size { coded_w: w, coded_h: h, left, top, right: w - right, bottom: h - bottom, chroma })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn au(sps: &[u8]) -> Vec<u8> {
        let mut v = vec![0, 0, 0, 1];
        v.extend_from_slice(sps);
        v.extend_from_slice(&[0, 0, 0, 1, 0x44, 0x01, 0xc1]); // 后面跟一个 PPS 的开头，确认 SPS 的结尾找得对
        v
    }

    // 下面几个 SPS 是 Mac 的 VideoToolbox 实际编出来的（被控端 mac_vt.rs 用的就是它）
    #[test]
    fn vt_1080p() {
        let sps = [
            0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0xb0, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x78, 0xa0, 0x03, 0xc0, 0x80, 0x11, 0x07, 0xcb,
            0x88, 0x15, 0xee, 0x45, 0x95, 0x10,
        ];
        let s = sps_size(&au(&sps)).expect("解析 SPS");
        assert_eq!((s.right - s.left, s.bottom - s.top), (1920, 1080), "{s:?}");
    }

    #[test]
    fn vt_1366x768() {
        let sps = [
            0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0xb0, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x78, 0xa0, 0x02, 0xb0, 0x80, 0x30, 0x1c, 0xde,
            0x20, 0x57, 0xb9, 0x16, 0x54, 0x40,
        ];
        let s = sps_size(&au(&sps)).expect("解析 SPS");
        assert_eq!((s.right - s.left, s.bottom - s.top), (1366, 768), "{s:?}");
    }

    // 页面探测真彩用的那段 64×64 的 H.265 4:4:4（web/h265wc.js 的 P444）开头的 VPS + SPS
    #[test]
    fn rext_444() {
        let head = [
            0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9e, 0x28, 0x00, 0x00, 0x03, 0x00, 0x00, 0x1e, 0xba,
            0x02, 0x40, 0x00, 0x00, 0x00, 0x01, 0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9e, 0x28, 0x00, 0x00, 0x03, 0x00, 0x00, 0x1e, 0x90, 0x04,
            0x10, 0x20, 0xb2, 0xdd, 0x49, 0x26, 0x57, 0x80, 0xb4, 0x04, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0x64, 0x20, 0x00, 0x00, 0x00, 0x01,
            0x44, 0x01, 0xc1,
        ];
        let s = sps_size(&head).expect("解析 SPS");
        assert_eq!((s.right - s.left, s.bottom - s.top, s.chroma), (64, 64, 3), "{s:?}");
    }

    #[test]
    fn split() {
        // 参数集 + 关键帧条带，后面跟一帧普通条带
        let mut d = vec![0, 0, 0, 1, 0x42, 0x01, 0x01, 0, 0, 1, 0x26, 0x01, 0x80, 0x55];
        d.extend_from_slice(&[0, 0, 0, 1, 0x02, 0x01, 0x80, 0x66]);
        let aus = split_aus(&d);
        assert_eq!(aus.len(), 2);
        assert_eq!(aus[1], vec![0, 0, 0, 1, 0x02, 0x01, 0x80, 0x66]);
    }

    #[test]
    fn vt_1440p() {
        let sps = [
            0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0xb0, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x96, 0xa0, 0x01, 0x40, 0x20, 0x05, 0xa1, 0x62,
            0x05, 0x7b, 0x91, 0x65, 0x44,
        ];
        let s = sps_size(&au(&sps)).expect("解析 SPS");
        assert_eq!((s.right - s.left, s.bottom - s.top), (2560, 1440), "{s:?}");
    }
}
