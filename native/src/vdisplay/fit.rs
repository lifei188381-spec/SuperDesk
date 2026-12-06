//! 分辨率跟随的纯计算部分：控制端视口 → 被控端目标分辨率、在已有模式里挑最合适的一个。
//! 不碰任何系统接口，方便单元测试。

/// 远端分辨率的上下限（像素）。竖屏时按“长边/短边”套用同一组上限
pub const MAX_LONG: u32 = 3840;
pub const MAX_SHORT: u32 = 2160;
pub const MIN_LONG: u32 = 800;
pub const MIN_SHORT: u32 = 600;

/// 无线副屏相对于主屏的位置
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Pos {
    #[default]
    Right,
    Left,
    Top,
    Bottom,
}

impl Pos {
    pub fn from_str(s: &str) -> Self {
        match s {
            "left" => Self::Left,
            "top" => Self::Top,
            "bottom" => Self::Bottom,
            _ => Self::Right,
        }
    }
}

/// 控制端上报的视口：CSS 尺寸 + 设备像素比 + 是否要竖屏
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitReq {
    pub w: f64,
    pub h: f64,
    pub dpr: f64,
    /// 控制端是手机/平板
    pub mobile: bool,
    /// 手机上用户打开了“竖屏模式”：远端也变成竖屏。默认手机按长边适配成横屏
    pub portrait: bool,
    /// 新的手机 / 平板做法：给这台设备单独建一块同比例的扩展屏，横竖跟着设备走，2 倍高清（见 `device_target`）
    pub follow: bool,
    /// 手机的虚拟屏的“显示大小”：内容区放大倍数（1 = 按手机排，字和手机上一样大；越大放得下越宽的窗口，字越小）
    pub space: f64,
    /// 无线副屏模式：无论桌面还是平板/手机，都按独立扩展屏建屏（macOS 2x HiDPI，Windows 按 CSS 尺寸 1 倍），并支持相对主屏位置
    pub extend: bool,
    /// 无线副屏相对于主屏的位置
    pub pos: Pos,
    /// 沿主屏边缘的对齐比例（0.0 = 顶/左对齐，0.5 = 居中，1.0 = 底/右对齐）
    pub align: f64,
    /// 只许落到虚拟屏：绝不改物理显示器的分辨率（没有可用的虚拟屏就报错）
    pub virt: bool,
}

impl FitReq {
    pub fn from_json(m: &serde_json::Value) -> Option<Self> {
        let f = |k: &str| m[k].as_f64().filter(|v| v.is_finite() && *v > 0.0);
        Some(Self {
            w: f("w")?,
            h: f("h")?,
            dpr: f("dpr").unwrap_or(1.0).clamp(0.5, 4.0),
            mobile: m["mobile"] == true,
            portrait: m["portrait"] == true || m["orient"] == "portrait-lock",
            follow: m["follow"] == true,
            space: m["space"].as_f64().filter(|v| v.is_finite()).unwrap_or(1.0).clamp(SPACE_MIN, 2.0),
            extend: m["extend"] == true,
            pos: Pos::from_str(m["pos"].as_str().unwrap_or("right")),
            align: m["align"].as_f64().filter(|v| v.is_finite()).unwrap_or(0.5).clamp(0.0, 1.0),
            virt: m["virt"] == true,
        })
    }
}

/// 算出来的目标：像素宽高，以及虚拟屏要不要开 HiDPI（macOS 是 2 倍模式；Windows 是把虚拟屏缩放调高）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Target {
    pub w: u32,
    pub h: u32,
    pub hidpi: bool,
    /// Windows 虚拟屏的缩放（%）：0 表示 HiDPI 时按 200%。按设备原生像素建屏时用（见 `native_scaled`）
    pub scale: u32,
}

fn align8(v: f64) -> u32 {
    ((v.max(8.0) as u32) / 8) * 8
}

/// 手机 / 平板的虚拟屏：比例和设备屏幕一样（横竖跟着设备），按 2 倍高清给像素，字和按钮接近设备上原生 App 的大小。
/// - 手机：逻辑短边至少 540 点（再小 macOS 不给 2 倍模式，字也太挤）
/// - 平板：逻辑尺寸 = 设备尺寸 ÷ 1.24（远端的字比平板原生略大，看着舒服），短边同样不小于 540、长边不小于 800
/// 逻辑尺寸取 4 的倍数，像素（×2）就是 8 的倍数
pub fn device_target(req: &FitReq) -> Target {
    let (w, h) = (req.w.max(1.0), req.h.max(1.0));
    let portrait = h > w;
    let (short, long) = if portrait { (w, h) } else { (h, w) };
    let phone = short < 600.0;
    let mut k = if phone { (540.0 / short).max(1.0) } else { 1.0 / 1.24 };
    k = k.max(540.0 / short).max(800.0 / long);
    // 显示大小：点数整体放大（像素仍是点数的 2 倍，下面按最大像素截住）
    // 小于 1 是“字更大”的两档（0.75 时手机上逻辑宽约 405 点，和手机自己的排版差不多大）
    k *= req.space.clamp(SPACE_MIN, 2.0);
    // 像素不超过上限（竖屏按 2160×3840）
    let k = k.min(MAX_SHORT as f64 / 2.0 / short).min(MAX_LONG as f64 / 2.0 / long);
    let r4 = |v: f64| ((v / 4.0).round().max(1.0) as u32) * 4;
    let (ls, ll) = (r4(short * k), r4(long * k));
    let (lw, lh) = if portrait { (ls, ll) } else { (ll, ls) };
    Target { w: lw * 2, h: lh * 2, hidpi: true, scale: 0 }
}

/// Windows 上给手机 / 平板 / 高分屏副屏按设备的原生像素建屏：`device_target` 定的是“逻辑尺寸”（字和界面多大，2 倍像素），
/// 这里把像素换成设备屏幕真实的像素（视口 × 设备像素比），缩放比例 = 原生像素 ÷ 逻辑尺寸，界面大小不变、清楚得多。
/// 例：3200×2136 的平板（视口 1293×863、像素比 2.475）以前建 2088×1392 / 200%，现在建 3200×2136 / 约 300%。
/// macOS 的 HiDPI 只有 2 倍，用不上这个。原生像素不比 2 倍目标多、或者算出来的缩放不到 150% 时照旧
#[cfg_attr(not(windows), allow(dead_code))]
pub fn native_scaled(req: &FitReq, t: Target) -> Target {
    if !t.hidpi || req.dpr < 1.5 {
        return t;
    }
    let (mut w, mut h) = (req.w.max(1.0) * req.dpr, req.h.max(1.0) * req.dpr);
    // 方向跟着 device_target 定下的走
    if (t.h > t.w) != (h > w) {
        std::mem::swap(&mut w, &mut h);
    }
    let portrait = h > w;
    let (long, short) = if portrait { (h, w) } else { (w, h) };
    let down = (MAX_LONG as f64 / long).min(MAX_SHORT as f64 / short).min(1.0);
    let even = |v: f64| (v.round() as u32) & !1;
    let (l, s) = (even(long * down), even(short * down));
    let (nw, nh) = if portrait { (s, l) } else { (l, s) };
    if nw <= t.w {
        return t;
    }
    // 逻辑宽 = t.w / 2
    let scale = (nw as f64 / (t.w as f64 / 2.0) * 100.0).round() as u32;
    if scale < 150 {
        return t;
    }
    Target { w: nw, h: nh, hidpi: true, scale }
}

/// 手机落到不做 HiDPI 的系统（Windows）的虚拟屏：不用 2 倍像素，按 1 倍给一块小屏，字在手机上才看得清。
/// 竖向宽 800、高按手机比例；横向高 600、宽按比例；“显示大小”照样乘上去；对齐到 8 的倍数。
/// 宽不小于 800、高不小于 600（Windows 列分辨率时比这小的不要），长边不超过 3840、短边不超过 2160
pub fn phone_1x_target(req: &FitReq) -> Target {
    let (w, h) = (req.w.max(1.0), req.h.max(1.0));
    let k = req.space.clamp(1.0, 2.0);
    let (tw, th) = if h > w {
        let tw = (800.0 * k).min(MAX_SHORT as f64);
        (tw, (tw * h / w).min(MAX_LONG as f64))
    } else {
        let th = (600.0 * k).min(MAX_SHORT as f64);
        ((th * w / h).min(MAX_LONG as f64), th)
    };
    Target { w: align8(tw).max(MIN_LONG), h: align8(th).max(MIN_SHORT), hidpi: false, scale: 0 }
}

/// 无线副屏落到不做 2 倍高清的系统（Windows）：按副屏页面的 CSS 尺寸 1:1 给像素，
/// 远端的字和那台设备自己网页上的字一样大（给 2 倍像素的话 Windows 按 100% 缩放排，字只剩一半大）。
/// 手机这种小屏（短边不到 600）照手机虚拟屏的办法给一块 1 倍小屏；“显示大小”照样乘上去；
/// 限制在 800×600 ~ 3840×2160。只取偶数、不对齐到 8：1440×900 对齐到 8 是 1440×896，驱动的模式表里没有，
/// 要多写一个模式、重启一次虚拟屏（Windows 的模式本来就不要求 8 的倍数，表里有 1366×768）
pub fn extend_1x_target(req: &FitReq) -> Target {
    let (w, h) = (req.w.max(1.0), req.h.max(1.0));
    if w.min(h) < 600.0 {
        return phone_1x_target(&FitReq { space: req.space.max(1.0), ..*req });
    }
    let k = req.space.clamp(SPACE_MIN, 2.0);
    let portrait = h > w;
    let (long, short) = if portrait { (h * k, w * k) } else { (w * k, h * k) };
    let down = (MAX_LONG as f64 / long).min(MAX_SHORT as f64 / short).min(1.0);
    let (long, short) = (long * down, short * down);
    let up = (MIN_LONG as f64 / long).max(MIN_SHORT as f64 / short).max(1.0);
    let (long, short) = ((long * up).min(MAX_LONG as f64), (short * up).min(MAX_SHORT as f64));
    let even = |v: f64| (v.round() as u32) & !1;
    let (l, s) = (even(long).max(MIN_LONG), even(short).max(MIN_SHORT));
    let (w, h) = if portrait { (s, l) } else { (l, s) };
    Target { w, h, hidpi: false, scale: 0 }
}

/// 手机 / 平板只能落到物理显示器（没有虚拟屏可用、用户同意改对方分辨率）时怎么挑：
/// 先看比例——和手机当前画面比例最接近的那一批（物理屏一般只有横向模式，竖着拿手机时就是最接近方形的那批）；
/// 同一批里挑宽度离 1280~1600 最近的（字看得清），再不分上下就挑大的。1024×768 以下的不要（除非只有这些）
pub fn pick_phone_mode(modes: &[(u32, u32)], view: (f64, f64)) -> Option<(u32, u32)> {
    let ok: Vec<(u32, u32)> = modes.iter().copied().filter(|m| m.0 >= 1024 && m.1 >= 768).collect();
    let pool: &[(u32, u32)] = if ok.is_empty() { modes } else { &ok };
    let ar = view.0.max(1.0) / view.1.max(1.0);
    let score = |m: &(u32, u32)| (m.0 as f64 / m.1.max(1) as f64 / ar).ln().abs();
    let best = pool.iter().map(score).fold(f64::INFINITY, f64::min);
    let off = |m: &(u32, u32)| if m.0 < 1280 { 1280 - m.0 } else { m.0.saturating_sub(1600) };
    pool.iter().filter(|m| score(m) <= best + 0.03).min_by_key(|m| (off(m), std::cmp::Reverse(m.0 as u64 * m.1 as u64))).copied()
}

/// 手机的虚拟屏的“显示大小”档位（内容区放大倍数）：建屏时几档一起登记进模式表，换档只切模式、不重建屏（像 snug）
pub const SPACE_TIERS: [f64; 6] = [0.75, 0.87, 1.0, 1.33, 1.6, 2.0];
/// “显示大小”的下限（字最大的一档）
pub const SPACE_MIN: f64 = 0.75;

/// 这台设备各档的目标像素尺寸（只对手机 / 平板虚拟屏有意义）
pub fn tier_targets(req: &FitReq) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for k in SPACE_TIERS {
        let t = device_target(&FitReq { space: k, ..*req });
        if !out.contains(&(t.w, t.h)) {
            out.push((t.w, t.h));
        }
    }
    out
}

#[cfg(test)]
/// 窗口要的大小是屏幕的 need 倍时，至少要换到哪一档；已经是最宽一档或者当前档就够了返回 None
pub fn tier_for(cur: f64, need: f64) -> Option<f64> {
    let want = cur * need;
    let t = SPACE_TIERS.iter().copied().find(|t| *t >= want - 0.01).unwrap_or(SPACE_TIERS[SPACE_TIERS.len() - 1]);
    (t > cur + 0.01).then_some(t)
}

/// 视口 → 目标像素分辨率：宽高对齐到 8 的倍数，限制在 800×600 ~ 3840×2160（超限等比缩放）
pub fn target(req: &FitReq) -> Target {
    target_on(req, cfg!(target_os = "macos"))
}

/// `hidpi_ok`：被控端能不能做 2 倍高清（macOS 系统自带；Windows 靠把虚拟屏缩放调到 200%，调不了时按 1 倍给小屏）
pub fn target_on(req: &FitReq, hidpi_ok: bool) -> Target {
    if req.mobile && req.follow && !req.extend && !hidpi_ok {
        return phone_1x_target(req);
    }
    if req.extend && !hidpi_ok {
        return extend_1x_target(req);
    }
    if (req.mobile && req.follow) || req.extend {
        return device_target(req);
    }
    let (mut w, mut h) = (req.w * req.dpr, req.h * req.dpr);
    // 手机默认远端保持横屏：长边当宽
    if req.mobile && !req.portrait && h > w {
        std::mem::swap(&mut w, &mut h);
    }
    // 竖屏模式下要的就是竖的
    if req.mobile && req.portrait && w > h {
        std::mem::swap(&mut w, &mut h);
    }
    let portrait = h > w;
    let (long, short) = if portrait { (h, w) } else { (w, h) };
    // 超过上限：等比缩小
    let down = (MAX_LONG as f64 / long).min(MAX_SHORT as f64 / short).min(1.0);
    let (mut long, mut short) = (long * down, short * down);
    // 不到下限：等比放大（放大后可能某一边超上限，再截一下）
    let up = (MIN_LONG as f64 / long).max(MIN_SHORT as f64 / short).max(1.0);
    long = (long * up).min(MAX_LONG as f64);
    short = (short * up).min(MAX_SHORT as f64);
    let (l, s) = (align8(long).max(MIN_LONG), align8(short).max(MIN_SHORT));
    let (w, h) = if portrait { (s, l) } else { (l, s) };
    // HiDPI：控制端是高分屏、而且按一半算出来的“点”尺寸还够用时才开，这样远端的字和控制端看起来一样大
    let hidpi = req.dpr >= 1.5 && s / 2 >= 540 && l / 2 >= 800;
    Target { w, h, hidpi, scale: 0 }
}

/// 两个分辨率差别小于 2%（宽、高都是）就当成一样，不折腾
pub fn nearly_same(a: (u32, u32), b: (u32, u32)) -> bool {
    let d = |x: u32, y: u32| (x as f64 - y as f64).abs() / (y.max(1) as f64);
    d(a.0, b.0) < 0.02 && d(a.1, b.1) < 0.02
}

/// 只有物理屏时：在已有模式里选宽高比最接近、且不超过目标的；都超过就选面积最小的那个里比例最接近的
pub fn pick_mode(modes: &[(u32, u32)], want: (u32, u32)) -> Option<(u32, u32)> {
    if modes.is_empty() {
        return None;
    }
    let ar = want.0 as f64 / want.1.max(1) as f64;
    let score = |m: &(u32, u32)| {
        let a = m.0 as f64 / m.1.max(1) as f64;
        (a / ar).ln().abs()
    };
    let fits: Vec<&(u32, u32)> = modes.iter().filter(|m| m.0 <= want.0 && m.1 <= want.1).collect();
    let pool: Vec<&(u32, u32)> = if fits.is_empty() {
        // 没有不超过的：只看最小的几个
        let min_area = modes.iter().map(|m| m.0 as u64 * m.1 as u64).min().unwrap_or(0);
        modes.iter().filter(|m| (m.0 as u64 * m.1 as u64) <= min_area * 3 / 2).collect()
    } else {
        fits
    };
    // 比例差在 3% 以内的都算“一样接近”，其中挑最大的
    let best = pool.iter().map(|m| score(m)).fold(f64::INFINITY, f64::min);
    pool.into_iter()
        .filter(|m| score(m) <= best + 0.03)
        .max_by_key(|m| m.0 as u64 * m.1 as u64)
        .copied()
}

#[allow(dead_code)]
/// Windows 虚拟屏预置的分辨率：常见 16:9、16:10、4:3、21:9，手机常见比例（横、竖），以及竖屏
pub fn preset_modes() -> Vec<(u32, u32)> {
    let land: &[(u32, u32)] = &[
        // 16:9
        (3840, 2160), (3200, 1800), (2560, 1440), (2048, 1152), (1920, 1080), (1600, 900), (1366, 768), (1280, 720),
        // 16:10
        (3840, 2400), (2880, 1800), (2560, 1600), (1920, 1200), (1680, 1050), (1440, 900), (1280, 800),
        // 4:3 / 3:2 / 5:4
        (2048, 1536), (1600, 1200), (1400, 1050), (1024, 768), (800, 600), (3000, 2000), (2160, 1440), (1280, 1024),
        // 21:9
        (3440, 1440), (2560, 1080),
        // 手机横过来：19.5:9 / 20:9 / 19:9 / 18:9
        (2532, 1170), (2556, 1179), (2796, 1290), (2340, 1080), (2400, 1080), (2280, 1080), (2160, 1080), (1792, 828),
        (1600, 720), (1560, 720),
        // 平板：iPad 4:3、Android 平板 16:10 已在上面
        (2732, 2048), (2388, 1668), (2360, 1640), (2224, 1668),
    ];
    let mut out: Vec<(u32, u32)> = land.to_vec();
    // 竖屏：手机、平板、普通显示器竖放
    for &(w, h) in &[(1170, 2532), (1179, 2556), (1290, 2796), (1080, 2340), (1080, 2400), (1080, 1920), (720, 1280),
        (828, 1792), (720, 1600), (1200, 1920), (1440, 2560), (1668, 2388), (2048, 2732), (768, 1024), (1536, 2048)]
    {
        out.push((w, h));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(w: f64, h: f64, dpr: f64) -> FitReq {
        FitReq { w, h, dpr, mobile: false, portrait: false, follow: false, space: 1.0, extend: false, pos: Pos::Right, align: 0.5, virt: false }
    }

    #[test]
    fn desktop_window() {
        let t = target_on(&req(1500.0, 900.0, 1.0), true);
        assert_eq!((t.w, t.h, t.hidpi), (1496, 896, false));
        // 视网膜屏：像素翻倍、开 HiDPI
        let t = target_on(&req(1440.0, 800.0, 2.0), true);
        assert_eq!((t.w, t.h, t.hidpi), (2880, 1600, true));
    }

    #[test]
    fn clamp_big_and_small() {
        let t = target_on(&req(2560.0, 1440.0, 2.0), true); // 5120x2880 → 等比缩到 3840x2160
        assert_eq!((t.w, t.h), (3840, 2160));
        let t = target_on(&req(400.0, 300.0, 1.0), true); // 太小 → 放大到 800x600
        assert_eq!((t.w, t.h), (800, 600));
        let t = target_on(&req(5000.0, 1000.0, 1.0), true); // 超宽：宽截到 3840，高跟着等比
        assert_eq!((t.w, t.h), (3840, 768));
    }

    #[test]
    fn phone() {
        // iPhone 竖着拿：390x844 @3 → 默认横屏按长边
        let mut r = FitReq { w: 390.0, h: 844.0, dpr: 3.0, mobile: true, portrait: false, follow: false, space: 1.0, extend: false, pos: Pos::Right, align: 0.5, virt: false };
        let t = target_on(&r, true);
        assert_eq!((t.w, t.h), (2528, 1168));
        assert!(t.hidpi);
        r.portrait = true;
        let t = target_on(&r, true);
        assert_eq!((t.w, t.h), (1168, 2528));
    }

    #[test]
    fn device_screens() {
        // iPhone 竖着：390×844 → 逻辑 540×1168 点，2 倍像素
        let t = target_on(&FitReq { w: 390.0, h: 844.0, dpr: 3.0, mobile: true, portrait: true, follow: true, space: 1.0, extend: false, pos: Pos::Right, align: 0.5, virt: false }, true);
        assert_eq!((t.w, t.h, t.hidpi), (1080, 2336, true));
        // 横过来
        let t = target_on(&FitReq { w: 844.0, h: 390.0, dpr: 3.0, mobile: true, portrait: false, follow: true, space: 1.0, extend: false, pos: Pos::Right, align: 0.5, virt: false }, true);
        assert_eq!((t.w, t.h), (2336, 1080));
        // iPad Air 横屏 1180×820 → ÷1.24 → 952×660 点
        let t = target_on(&FitReq { w: 1180.0, h: 820.0, dpr: 2.0, mobile: true, portrait: false, follow: true, space: 1.0, extend: false, pos: Pos::Right, align: 0.5, virt: false }, true);
        assert_eq!((t.w, t.h), (1904, 1320));
        // 无线副屏：即使 mobile=false（如桌面浏览器或桌面模式 iPad），也走 device_target 2x HiDPI
        let t = target_on(&FitReq { w: 1440.0, h: 900.0, dpr: 2.0, mobile: false, portrait: false, follow: false, space: 1.0, extend: true, pos: Pos::Left, align: 0.5, virt: false }, true);
        assert!(t.hidpi && t.w > 1900 && t.h > 1200);
    }

    #[test]
    fn extend_on_windows_is_1x() {
        let r = |w: f64, h: f64, space: f64| FitReq { w, h, dpr: 2.0, mobile: false, portrait: h > w, follow: false, space, extend: true, pos: Pos::Right, align: 0.5, virt: false };
        // 笔记本浏览器全屏 1440×900（2 倍屏）：Windows 上就给 1440×900，不给 2880×1800
        assert_eq!(target_on(&r(1440.0, 900.0, 1.0), false), Target { w: 1440, h: 900, hidpi: false, scale: 0 });
        // iPad 横屏 1180×820：原样（偶数）
        assert_eq!(target_on(&r(1180.0, 820.0, 1.0), false), Target { w: 1180, h: 820, hidpi: false, scale: 0 });
        // 竖着的平板；奇数取偶
        let t = target_on(&r(821.0, 1181.0, 1.0), false);
        assert_eq!((t.w, t.h), (820, 1180));
        // 手机当副屏：短边不到 600，按 1 倍小屏（竖向宽 800）
        let t = target_on(&r(390.0, 844.0, 1.0), false);
        assert!(t.w == 800 && t.h > 1600 && !t.hidpi, "{t:?}");
        // “显示大小”放大：像素跟着乘，不超过上限
        let t = target_on(&r(1440.0, 900.0, 1.6), false);
        assert_eq!((t.w, t.h), (2304, 1440));
        let t = target_on(&r(2560.0, 1440.0, 2.0), false);
        assert!(t.w <= 3840 && t.h <= 2160, "{t:?}");
        // macOS 不受影响：还是 2 倍高清
        assert!(target_on(&r(1440.0, 900.0, 1.0), true).hidpi);
    }

    #[test]
    fn tiers() {
        // 窗口要 1.2 倍：从 1 换到 1.33；要 1.5 倍：换到 1.6；已经够了不换；超过最宽一档就到最宽一档
        assert_eq!(tier_for(1.0, 1.2), Some(1.33));
        assert_eq!(tier_for(1.0, 1.5), Some(1.6));
        assert_eq!(tier_for(1.33, 1.0), None);
        assert_eq!(tier_for(1.0, 5.0), Some(2.0));
        assert_eq!(tier_for(2.0, 1.3), None);
        // 各档尺寸都不同、都是 2 倍像素、都不超过 2160×3840
        let r = FitReq { w: 412.0, h: 760.0, dpr: 2.6, mobile: true, portrait: true, follow: true, space: 1.0, extend: false, pos: Pos::Right, align: 0.5, virt: false };
        let v = tier_targets(&r);
        assert!(v.len() >= 3 && v.iter().all(|(w, h)| *w <= 2160 && *h <= 3840 && w % 4 == 0), "{v:?}");
    }

    #[test]
    fn phone_space_below_one_gives_bigger_text() {
        // 407 点宽的手机：1 档逻辑宽 540 点，0.75 档约 405 点（像素是 2 倍），比例不变
        let r = |space: f64| target_on(&FitReq { w: 407.0, h: 847.0, dpr: 3.0, mobile: true, portrait: true, follow: true, space, extend: false, pos: Pos::Right, align: 0.5, virt: true }, true);
        let (a, b, c) = (r(1.0), r(0.87), r(0.75));
        assert_eq!(a.w, 1080);
        assert!(c.w < b.w && b.w < a.w, "{a:?} {b:?} {c:?}");
        assert!((c.w as i64 - 808).abs() <= 8 && c.hidpi);
        assert!(((c.w as f64 / c.h as f64) - (a.w as f64 / a.h as f64)).abs() < 0.01);
        // 低于下限的按下限算
        assert_eq!(r(0.3), c);
    }

    #[test]
    fn phone_space_widens_points() {
        // 显示大小“更多内容”：点数放大 1.6 倍，像素仍是 2 倍，且不超过 2160×3840
        let base = target_on(&FitReq { w: 412.0, h: 760.0, dpr: 2.6, mobile: true, portrait: true, follow: true, space: 1.0, extend: false, pos: Pos::Right, align: 0.5, virt: false }, true);
        let more = target_on(&FitReq { w: 412.0, h: 760.0, dpr: 2.6, mobile: true, portrait: true, follow: true, space: 1.6, extend: false, pos: Pos::Right, align: 0.5, virt: false }, true);
        assert!(more.hidpi && more.w > base.w && more.w <= 2160 && more.h <= 3840, "{base:?} {more:?}");
        assert!((more.w as f64 / base.w as f64 - 1.6).abs() < 0.05);
    }

    #[test]
    fn phone_on_windows_virtual() {
        let r = |w: f64, h: f64| FitReq { w, h, dpr: 3.0, mobile: true, portrait: h > w, follow: true, space: 1.0, extend: false, pos: Pos::Right, align: 0.5, virt: true };
        // iPhone 竖着：宽 800，高按比例，1 倍
        let t = target_on(&r(390.0, 844.0), false);
        assert_eq!((t.w, t.h, t.hidpi), (800, 1728, false));
        // 横过来：高 600，宽按比例
        let t = target_on(&r(844.0, 390.0), false);
        assert_eq!((t.w, t.h, t.hidpi), (1296, 600, false));
        // 平板横着（接近 4:3）：宽也不小于 800
        let t = target_on(&r(1024.0, 768.0), false);
        assert_eq!((t.w, t.h), (800, 600));
        // 各种比例都对齐到 8、不小于 800×600、不超上限
        for (w, h) in [(360.0, 800.0), (412.0, 915.0), (820.0, 1180.0), (915.0, 412.0), (320.0, 2000.0), (2000.0, 320.0)] {
            let t = target_on(&r(w, h), false);
            assert!(t.w % 8 == 0 && t.h % 8 == 0 && t.w >= 800 && t.h >= 600 && t.w.max(t.h) <= MAX_LONG && !t.hidpi, "{w}x{h} → {t:?}");
        }
        // 显示大小照样生效
        let t = target_on(&FitReq { space: 1.6, ..r(390.0, 844.0) }, false);
        assert_eq!(t.w, 1280);
        // 会做 2 倍的系统不受影响；无线副屏在 Windows 上也是 1 倍（见 extend_on_windows_is_1x）
        assert!(target_on(&r(390.0, 844.0), true).hidpi);
        assert!(!target_on(&FitReq { extend: true, ..r(390.0, 844.0) }, false).hidpi);
    }

    #[test]
    fn phone_on_physical() {
        let modes = vec![(3840, 2160), (2560, 1440), (1920, 1200), (1920, 1080), (1680, 1050), (1600, 1200), (1600, 900), (1440, 900), (1366, 768), (1280, 1024), (1280, 800), (1280, 720), (1024, 768), (800, 600)];
        // 横着拿（19.5:9）：最接近的是 16:9 那批，里面挑宽 1280~1600 的、取大的
        assert_eq!(pick_phone_mode(&modes, (844.0, 390.0)), Some((1600, 900)));
        // 竖着拿：物理屏只有横向模式，挑最接近方形的
        assert_eq!(pick_phone_mode(&modes, (390.0, 844.0)), Some((1280, 1024)));
        // 平板横着（4:3）：1600×1200，不落到 1024×768
        assert_eq!(pick_phone_mode(&modes, (1024.0, 768.0)), Some((1600, 1200)));
        // 只有很大的 16:9：挑离 1600 最近的
        assert_eq!(pick_phone_mode(&[(3840, 2160), (2560, 1440), (1920, 1080)], (844.0, 390.0)), Some((1920, 1080)));
        // 1024×768 以下的不要，除非只有这些
        assert_eq!(pick_phone_mode(&[(1920, 1080), (800, 600)], (800.0, 600.0)), Some((1920, 1080)));
        assert_eq!(pick_phone_mode(&[(800, 600), (640, 480)], (844.0, 390.0)), Some((800, 600)));
        assert_eq!(pick_phone_mode(&[], (844.0, 390.0)), None);
    }

    #[test]
    fn same_check() {
        assert!(nearly_same((1920, 1080), (1928, 1080)));
        assert!(!nearly_same((1920, 1080), (1960, 1080)));
    }

    #[test]
    fn pick() {
        let modes = vec![(1920, 1080), (1600, 900), (1280, 1024), (1280, 720), (1024, 768), (800, 600)];
        assert_eq!(pick_mode(&modes, (1496, 896)), Some((1280, 720)));
        assert_eq!(pick_mode(&modes, (2560, 1440)), Some((1920, 1080)));
        assert_eq!(pick_mode(&modes, (1300, 1040)), Some((1280, 1024)));
        // 都比目标大：从最小的里挑
        assert_eq!(pick_mode(&[(1920, 1080), (1024, 768)], (800, 600)), Some((1024, 768)));
        assert_eq!(pick_mode(&[], (800, 600)), None);
    }
}
