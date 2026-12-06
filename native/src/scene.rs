//! 隐私屏的动态场景：在被控端用软件画出一帧帧画面（BGRA），交给遮罩窗口显示。
//!
//! 场景只模仿“风格”，不用任何真实产品的标志。都是这台电脑的主人自己在设置里选的，紧急解除键始终有效。
//! - update  正在更新：Windows 风格是深蓝底 + 转圈 + 百分比；Mac 上换成黑底进度条
//! - bsod    蓝屏：Windows 风格的“:(”；Mac 上换成灰底“电脑因出现问题而重新启动”
//! - chkdsk  磁盘修复：黑底，“正在扫描和修复驱动器 (C:)：已完成 12%”
//! - term    终端滚屏：不停滚动的编译 / 部署日志
//! - matrix  代码雨
//! - clock   大时钟：渐变慢慢变色的全屏时钟
//! - nosignal 无信号：彩条 + “无信号”，偶尔闪一下雪花
//! - dnd     请勿打扰：大字卡片（文字可以自己改）
//!
//! 画布按屏幕大小取，但最宽 1920（4K 屏也只画 1920，交给窗口拉伸），一帧全屏软件绘制也就几毫秒。
//! 每个场景自己决定下一帧隔多久（时钟 1 秒、代码雨 50 毫秒）。
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Instant;

/// 场景的名字（隐私屏 mode 里 “scene:” 后面那部分）
#[allow(dead_code)]
pub const KINDS: &[&str] = &["update", "bsod", "chkdsk", "term", "matrix", "clock", "nosignal", "dnd"];

/// 一块 BGRA 画布（自上而下）
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Self {
        Canvas { w, h, px: vec![0; w * h * 4] }
    }

    fn fill(&mut self, rgb: u32) {
        let (r, g, b) = split(rgb);
        for p in self.px.chunks_exact_mut(4) {
            p[0] = b;
            p[1] = g;
            p[2] = r;
            p[3] = 255;
        }
    }

    /// 自上而下的线性渐变
    fn vgradient(&mut self, top: u32, bottom: u32) {
        let (w, h) = (self.w, self.h);
        for y in 0..h {
            let c = mix(top, bottom, y as f32 / (h.max(2) - 1) as f32);
            let (r, g, b) = split(c);
            for p in self.px[y * w * 4..(y + 1) * w * 4].chunks_exact_mut(4) {
                p[0] = b;
                p[1] = g;
                p[2] = r;
                p[3] = 255;
            }
        }
    }

    #[inline]
    fn blend(&mut self, x: i64, y: i64, rgb: u32, a: f32) {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 || a <= 0.0 {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 4;
        let (r, g, b) = split(rgb);
        let a = a.min(1.0);
        let p = &mut self.px[i..i + 4];
        p[0] = (p[0] as f32 * (1.0 - a) + b as f32 * a) as u8;
        p[1] = (p[1] as f32 * (1.0 - a) + g as f32 * a) as u8;
        p[2] = (p[2] as f32 * (1.0 - a) + r as f32 * a) as u8;
    }

    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: u32, a: f32) {
        let (x0, y0) = (x.max(0.0) as i64, y.max(0.0) as i64);
        let (x1, y1) = (((x + w) as i64).min(self.w as i64), ((y + h) as i64).min(self.h as i64));
        for yy in y0..y1 {
            for xx in x0..x1 {
                self.blend(xx, yy, rgb, a);
            }
        }
    }

    /// 实心圆（边缘抗锯齿）
    fn circle(&mut self, cx: f32, cy: f32, r: f32, rgb: u32, a: f32) {
        let (x0, x1) = ((cx - r - 1.0) as i64, (cx + r + 1.0) as i64);
        let (y0, y1) = ((cy - r - 1.0) as i64, (cy + r + 1.0) as i64);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                let cov = (r + 0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, rgb, a * cov);
                }
            }
        }
    }

    /// 圆角矩形（进度条用）
    fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: u32, a: f32) {
        let r = h / 2.0;
        if w <= h {
            self.circle(x + w / 2.0, y + r, w.min(h) / 2.0, rgb, a);
            return;
        }
        self.rect(x + r, y, w - 2.0 * r, h, rgb, a);
        // 两头的半圆：只画外侧一半，免得和中间重叠处颜色加深
        for (cx, left) in [(x + r, true), (x + w - r, false)] {
            let (x0, x1) = if left { ((cx - r - 1.0) as i64, cx as i64) } else { (cx as i64, (cx + r + 1.0) as i64) };
            for yy in (y - 1.0) as i64..=(y + h + 1.0) as i64 {
                for xx in x0..x1 {
                    let d = ((xx as f32 + 0.5 - cx).powi(2) + (yy as f32 + 0.5 - (y + r)).powi(2)).sqrt();
                    let cov = (r + 0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend(xx, yy, rgb, a * cov);
                    }
                }
            }
        }
    }

    /// 画一行字：x 是左 / 中 / 右对齐的参照点，y 是这一行的顶边。返回宽度
    fn text(&mut self, font: Font, s: &str, size: f32, x: f32, y: f32, rgb: u32, a: f32, align: Align) -> f32 {
        let Some(f) = fonts().get(font) else { return 0.0 };
        let size = size.max(6.0).round();
        let width = measure(font, s, size);
        let mut pen = match align {
            Align::Left => x,
            Align::Center => x - width / 2.0,
            Align::Right => x - width,
        };
        let ascent = f.horizontal_line_metrics(size).map(|m| m.ascent).unwrap_or(size * 0.8);
        let base = y + ascent;
        GLYPHS.with(|g| {
            let mut g = g.borrow_mut();
            for ch in s.chars() {
                let (m, bmp) = g.entry((font as u8, ch, size as u32)).or_insert_with(|| f.rasterize(ch, size)).clone();
                let gx = (pen + m.xmin as f32).round() as i64;
                let gy = (base - m.height as f32 - m.ymin as f32).round() as i64;
                for row in 0..m.height {
                    for col in 0..m.width {
                        let cov = bmp[row * m.width + col];
                        if cov > 0 {
                            self.blend(gx + col as i64, gy + row as i64, rgb, a * cov as f32 / 255.0);
                        }
                    }
                }
                pen += m.advance_width;
            }
            // 缓存别无限长（代码雨字多、字号随屏幕变）
            if g.len() > 6000 {
                g.clear();
            }
        });
        width
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Font {
    Sans = 0,
    Mono = 1,
}

struct Fonts {
    sans: Option<fontdue::Font>,
    mono: Option<fontdue::Font>,
}

impl Fonts {
    fn get(&self, f: Font) -> Option<&fontdue::Font> {
        match f {
            Font::Sans => self.sans.as_ref(),
            Font::Mono => self.mono.as_ref().or(self.sans.as_ref()),
        }
    }
}

type GlyphCache = HashMap<(u8, char, u32), (fontdue::Metrics, Vec<u8>)>;
thread_local! {
    static GLYPHS: std::cell::RefCell<GlyphCache> = std::cell::RefCell::new(HashMap::new());
}

/// 系统自带字体：中文用苹方 / 冬青黑体（Mac）、微软雅黑（Windows），等宽用 Menlo / Consolas
fn fonts() -> &'static Fonts {
    static F: OnceLock<Fonts> = OnceLock::new();
    F.get_or_init(|| {
        let load = |paths: &[&str]| {
            paths.iter().find_map(|p| {
                let bytes = std::fs::read(p).ok()?;
                fontdue::Font::from_bytes(bytes, fontdue::FontSettings { collection_index: 0, scale: 40.0, ..Default::default() }).ok()
            })
        };
        #[cfg(target_os = "macos")]
        let (sans, mono) = (
            load(&["/System/Library/Fonts/Hiragino Sans GB.ttc", "/System/Library/Fonts/STHeiti Medium.ttc", "/System/Library/Fonts/STHeiti Light.ttc", "/System/Library/Fonts/Helvetica.ttc"]),
            load(&["/System/Library/Fonts/Menlo.ttc", "/System/Library/Fonts/SFNSMono.ttf"]),
        );
        #[cfg(windows)]
        let (sans, mono) = {
            let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
            let p = |f: &str| format!("{dir}\\Fonts\\{f}");
            (load(&[&p("msyh.ttc"), &p("msyh.ttf"), &p("simhei.ttf"), &p("segoeui.ttf"), &p("arial.ttf")]), load(&[&p("consola.ttf"), &p("cour.ttf")]))
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let (sans, mono) = (load(&["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"]), load(&["/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"]));
        Fonts { sans, mono }
    })
}

fn measure(font: Font, s: &str, size: f32) -> f32 {
    let Some(f) = fonts().get(font) else { return 0.0 };
    s.chars().map(|c| f.metrics(c, size).advance_width).sum()
}

fn split(rgb: u32) -> (u8, u8, u8) {
    ((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let (ar, ag, ab) = split(a);
    let (br, bg, bb) = split(b);
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)) as u32;
    (m(ar, br) << 16) | (m(ag, bg) << 8) | m(ab, bb)
}

/// HSV（h 0~360，s、v 0~1）转 0xRRGGBB
fn hsv(h: f32, s: f32, v: f32) -> u32 {
    let c = v * s;
    let hp = (h.rem_euclid(360.0)) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let q = |f: f32| ((f + m) * 255.0) as u32;
    (q(r) << 16) | (q(g) << 8) | q(b)
}

/// 简单的伪随机数（xorshift），场景里用不着密码学强度
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn f(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.f()
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[(self.next() % v.len() as u64) as usize]
    }
}

/// 慢慢往上走、偶尔卡住的百分比（像真的更新那样）：每隔一段随机时间涨 1~3，偶尔长时间不动
fn progress(seed: u64, t: f64, start: u32, max: u32) -> u32 {
    let mut r = Rng(seed | 1);
    let (mut p, mut at) = (start, 0.0f64);
    while p < max {
        let wait = if r.f() < 0.12 { r.range(60.0, 150.0) } else { r.range(6.0, 28.0) } as f64;
        if at + wait > t {
            break;
        }
        at += wait;
        p = (p + 1 + (r.next() % 3) as u32).min(max);
    }
    p
}

/// 本地时间：(月, 日, 星期 0=周日, 时, 分, 秒)
fn local_now() -> (u32, u32, u32, u32, u32, u32) {
    #[cfg(windows)]
    {
        // 现在的 Unix 时间换成本地时间（和遮罩浮窗里的写法一样，Win7 版也能编）
        let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        let ft = (ms + 11_644_473_600_000) * 10_000;
        let ft = windows::Win32::Foundation::FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
        let mut local = windows::Win32::Foundation::FILETIME::default();
        let mut st = windows::Win32::Foundation::SYSTEMTIME::default();
        unsafe {
            let _ = windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime(&ft, &mut local);
            let _ = windows::Win32::System::Time::FileTimeToSystemTime(&local, &mut st);
        }
        (st.wMonth as u32, st.wDay as u32, st.wDayOfWeek as u32, st.wHour as u32, st.wMinute as u32, st.wSecond as u32)
    }
    #[cfg(not(windows))]
    {
        #[repr(C)]
        #[derive(Default)]
        struct Tm {
            sec: i32,
            min: i32,
            hour: i32,
            mday: i32,
            mon: i32,
            year: i32,
            wday: i32,
            yday: i32,
            isdst: i32,
            _gmtoff: i64,
            _zone: usize,
        }
        #[allow(clashing_extern_declarations)]
        extern "C" {
            fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
        }
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let mut tm = Tm::default();
        unsafe { localtime_r(&t, &mut tm) };
        (tm.mon as u32 + 1, tm.mday as u32, tm.wday as u32, tm.hour as u32, tm.min as u32, tm.sec as u32)
    }
}

const TERM_LINES: &[&str] = &[
    "   Compiling serde v1.0.219",
    "   Compiling tokio v1.47.1",
    "   Compiling hyper v1.6.0",
    "   Compiling tracing-subscriber v0.3.19",
    "    Building [=======================>   ] 412/468: rustls, ring",
    "npm WARN deprecated inflight@1.0.6: This module is not supported",
    "added 1284 packages, and audited 1285 packages in 41s",
    "INFO  migrate  applying 0034_add_order_index ... done (231ms)",
    "INFO  migrate  applying 0035_backfill_user_region ... done (1.84s)",
    "Step 7/14 : RUN pip install --no-cache-dir -r requirements.txt",
    "Downloading layer sha256:7f3a9c02e1  [=========>         ]  45.2MB/120.4MB",
    "Pulling fs layer 9d1e4b7a0c55",
    "test api::orders::tests::create_order_idempotent ... ok",
    "test api::orders::tests::refund_partial ... ok",
    "test sync::tests::conflict_resolution_last_writer ... ok",
    "test result: ok. 128 passed; 0 failed; 2 ignored; finished in 14.32s",
    "[2/4] Resolving packages...",
    "[3/4] Linking dependencies...",
    "webpack 5.98.0 compiled successfully in 8241 ms",
    "rsync: sending incremental file list  (34,912 files to consider)",
    "backup/2026-12/db-shard-03.tar.zst   1.24G  57%   86.31MB/s    0:00:11",
    "kubectl rollout status deployment/api -n prod",
    "Waiting for deployment \"api\" rollout to finish: 2 of 6 updated replicas are available...",
    "deployment \"api\" successfully rolled out",
    "Indexing 1,204,882 documents ... 38% (eta 6m12s)",
    "ffmpeg: frame=18240 fps=243 q=23.0 size=  412160kB time=00:10:08.00 speed=8.11x",
    "warning: unused variable: `retry_after`",
    "    Finished `release` profile [optimized] target(s) in 3m 41s",
];

struct Drop {
    y: f32,
    speed: f32,
    len: usize,
    chars: Vec<char>,
}

pub struct Scene {
    kind: String,
    /// Mac 风格（更新、蓝屏两个场景按系统换样子；默认跟着本机系统）
    mac: bool,
    t0: Instant,
    seed: u64,
    text: String,
    rng: Rng,
    // 终端：已经滚出来的行、下一行什么时候出
    lines: Vec<String>,
    next_line: f64,
    // 代码雨：每一列
    drops: Vec<Drop>,
    last: f64,
    // 无信号：下一次雪花什么时候
    snow_at: f64,
}

impl Scene {
    /// kind：KINDS 里的一个；text：请勿打扰卡片上的字（空就用默认）
    pub fn new(kind: &str, text: &str) -> Self {
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7) | 1;
        let mut rng = Rng(seed);
        let snow_at = rng.range(6.0, 12.0) as f64;
        Scene { kind: kind.to_string(), mac: cfg!(target_os = "macos"), t0: Instant::now(), seed, text: text.to_string(), rng, lines: Vec::new(), next_line: 0.0, drops: Vec::new(), last: 0.0, snow_at }
    }

    /// 指定按哪个系统的风格画（预览用）
    #[allow(dead_code)]
    pub fn style(mut self, mac: bool) -> Self {
        self.mac = mac;
        self
    }

    /// 画一帧，返回多少秒后再画下一帧
    pub fn render(&mut self, c: &mut Canvas) -> f64 {
        let t = self.t0.elapsed().as_secs_f64();
        let mac = self.mac;
        let r = match self.kind.as_str() {
            "update" if mac => self.update_mac(c, t),
            "update" => self.update_win(c, t),
            "bsod" if mac => self.bsod_mac(c, t),
            "bsod" => self.bsod_win(c, t),
            "chkdsk" => self.chkdsk(c, t),
            "term" => self.term(c, t),
            "matrix" => self.matrix(c, t),
            "clock" => self.clock(c, t),
            "nosignal" => self.nosignal(c, t),
            _ => self.dnd(c, t),
        };
        self.last = t;
        r
    }

    /// 转圈的点（Windows 更新 / 磁盘修复那种）：6 个点沿圆周追着转
    fn spinner(c: &mut Canvas, cx: f32, cy: f32, r: f32, t: f64) {
        let dot = (r * 0.13).max(2.0);
        for i in 0..6 {
            // 每个点有自己的相位，转到底部时慢、顶部时快，看起来像“追”
            let ph = (t * 0.55 - i as f64 * 0.075).rem_euclid(1.0);
            let ease = ph - (ph * std::f64::consts::TAU).sin() / std::f64::consts::TAU * 0.6;
            let a = (ease * std::f64::consts::TAU) as f32 - std::f32::consts::FRAC_PI_2;
            let alpha = if ph > 0.93 { ((1.0 - ph) / 0.07) as f32 } else { 1.0 };
            c.circle(cx + a.cos() * r, cy + a.sin() * r, dot, 0xffffff, alpha);
        }
    }

    fn update_win(&mut self, c: &mut Canvas, t: f64) -> f64 {
        let (w, h) = (c.w as f32, c.h as f32);
        c.vgradient(0x0c4a96, 0x07306b);
        Self::spinner(c, w / 2.0, h * 0.38, h * 0.035, t);
        let p = progress(self.seed, t, 8 + (self.seed % 23) as u32, 99);
        let s = h * 0.03;
        c.text(Font::Sans, &format!("正在处理更新 {p}%"), s, w / 2.0, h * 0.47, 0xffffff, 1.0, Align::Center);
        c.text(Font::Sans, "请保持计算机打开状态。", s, w / 2.0, h * 0.47 + s * 1.6, 0xffffff, 1.0, Align::Center);
        c.text(Font::Sans, "这可能需要一段时间。", s, w / 2.0, h * 0.47 + s * 3.2, 0xffffff, 1.0, Align::Center);
        c.text(Font::Sans, "计算机可能会重启几次", s * 0.62, w / 2.0, h * 0.9, 0xffffff, 0.75, Align::Center);
        1.0 / 30.0
    }

    fn update_mac(&mut self, c: &mut Canvas, t: f64) -> f64 {
        let (w, h) = (c.w as f32, c.h as f32);
        c.fill(0x000000);
        let p = progress(self.seed, t, 12 + (self.seed % 20) as u32, 99) as f32 / 100.0;
        let (bw, bh) = (w * 0.2, (h * 0.006).max(4.0));
        let (bx, by) = (w / 2.0 - bw / 2.0, h * 0.52);
        c.round_rect(bx, by, bw, bh, 0x4a4a4a, 1.0);
        c.round_rect(bx, by, bw * p, bh, 0xffffff, 1.0);
        let s = h * 0.022;
        c.text(Font::Sans, "正在安装更新", s * 1.15, w / 2.0, by - s * 3.2, 0xffffff, 1.0, Align::Center);
        let left = ((1.0 - p) * 48.0).ceil().max(1.0);
        c.text(Font::Sans, &format!("大约还剩 {left:.0} 分钟"), s * 0.8, w / 2.0, by + bh + s * 1.2, 0xbdbdbd, 1.0, Align::Center);
        1.0
    }

    fn bsod_win(&mut self, c: &mut Canvas, t: f64) -> f64 {
        let (w, h) = (c.w as f32, c.h as f32);
        c.fill(0x1667b7);
        let x = w * 0.12;
        let s = h * 0.033;
        c.text(Font::Sans, ":(", h * 0.16, x, h * 0.15, 0xffffff, 1.0, Align::Left);
        c.text(Font::Sans, "你的设备遇到问题，需要重启。", s * 1.05, x, h * 0.4, 0xffffff, 1.0, Align::Left);
        c.text(Font::Sans, "我们只收集某些错误信息，然后为你重新启动。", s * 1.05, x, h * 0.4 + s * 1.6, 0xffffff, 1.0, Align::Left);
        let p = progress(self.seed, t, 0, 100);
        c.text(Font::Sans, &format!("{p}% 完成"), s * 1.05, x, h * 0.4 + s * 4.0, 0xffffff, 1.0, Align::Left);
        // 像二维码的一块方格（随机图样，不对应任何网址）
        let q = h * 0.115;
        let (qx, qy) = (x, h * 0.66);
        c.rect(qx, qy, q, q, 0xffffff, 1.0);
        let n = 21;
        let cell = q / n as f32;
        let mut r = Rng(self.seed ^ 0x9e37);
        for gy in 0..n {
            for gx in 0..n {
                let finder = |a: usize, b: usize| a < 7 && b < 7;
                let on = if finder(gx, gy) || finder(n - 1 - gx, gy) || finder(gx, n - 1 - gy) {
                    let (lx, ly) = (if gx < 7 { gx } else { n - 1 - gx }, if gy < 7 { gy } else { n - 1 - gy });
                    let ring = lx.min(ly).min(6 - lx).min(6 - ly);
                    ring != 1
                } else {
                    r.f() < 0.5
                };
                if on {
                    c.rect(qx + gx as f32 * cell, qy + gy as f32 * cell, cell + 0.6, cell + 0.6, 0x1667b7, 1.0);
                }
            }
        }
        let s2 = s * 0.52;
        let tx = qx + q + h * 0.025;
        c.text(Font::Sans, "有关此问题的详细信息和可能的解决方法，请联系你的管理员。", s2, tx, qy, 0xffffff, 1.0, Align::Left);
        c.text(Font::Sans, "如果致电支持人员，请向他们提供以下信息：", s2, tx, qy + s2 * 2.6, 0xffffff, 1.0, Align::Left);
        c.text(Font::Sans, "终止代码: CRITICAL_PROCESS_DIED", s2, tx, qy + s2 * 4.0, 0xffffff, 1.0, Align::Left);
        2.0
    }

    fn bsod_mac(&mut self, c: &mut Canvas, _t: f64) -> f64 {
        let (w, h) = (c.w as f32, c.h as f32);
        c.vgradient(0x3a3a3a, 0x262626);
        // 电源键图标：一个缺口的圆环 + 一竖
        let (cx, cy, r) = (w / 2.0, h * 0.3, h * 0.05);
        for i in 0..360 {
            let a = (i as f32).to_radians();
            if (a - std::f32::consts::FRAC_PI_2 * 3.0).abs() < 0.55 {
                continue;
            }
            c.circle(cx + a.cos() * r, cy + a.sin() * r, h * 0.004, 0xdedede, 0.6);
        }
        c.rect(cx - h * 0.004, cy - r * 1.15, h * 0.008, r * 0.95, 0xdedede, 1.0);
        let s = h * 0.026;
        let lines = [
            "你的电脑因出现问题而重新启动。",
            "按一下任意键或等待几秒钟以继续启动。",
            "",
            "Your computer restarted because of a problem.",
            "Press a key or wait a few seconds to continue starting up.",
        ];
        for (i, l) in lines.iter().enumerate() {
            c.text(Font::Sans, l, s, w / 2.0, h * 0.45 + i as f32 * s * 1.7, 0xe8e8e8, 1.0, Align::Center);
        }
        10.0
    }

    fn chkdsk(&mut self, c: &mut Canvas, t: f64) -> f64 {
        let (w, h) = (c.w as f32, c.h as f32);
        c.fill(0x000000);
        Self::spinner(c, w / 2.0, h * 0.62, h * 0.03, t);
        let p = progress(self.seed ^ 0x55, t, 2 + (self.seed % 9) as u32, 99);
        let s = h * 0.024;
        c.text(Font::Sans, &format!("正在扫描和修复驱动器 (C:)：已完成 {p}%"), s, w / 2.0, h * 0.7, 0xffffff, 1.0, Align::Center);
        c.text(Font::Sans, "这可能需要一个小时以上才能完成。", s * 0.8, w / 2.0, h * 0.7 + s * 1.7, 0xbfbfbf, 1.0, Align::Center);
        1.0 / 30.0
    }

    fn term(&mut self, c: &mut Canvas, t: f64) -> f64 {
        let (w, h) = (c.w as f32, c.h as f32);
        c.fill(0x0c0c0c);
        let s = (h / 44.0).max(10.0);
        let rows = ((h - s * 3.0) / (s * 1.35)) as usize;
        while self.next_line <= t {
            let l = self.rng.pick(TERM_LINES).to_string();
            self.lines.push(l);
            if self.lines.len() > rows {
                let n = self.lines.len() - rows;
                self.lines.drain(..n);
            }
            // 有时一阵刷屏，有时停一会儿（像在等编译）
            self.next_line += if self.rng.f() < 0.08 { self.rng.range(1.2, 3.5) } else { self.rng.range(0.04, 0.35) } as f64;
        }
        let x = s;
        for (i, l) in self.lines.iter().enumerate() {
            let col = if l.contains("warning") || l.contains("WARN") {
                0xe5c07b
            } else if l.contains(" ok") || l.contains("successfully") || l.contains("Finished") || l.contains("done") {
                0x98c379
            } else if l.trim_start().starts_with("Compiling") || l.starts_with("Step") || l.starts_with("[") {
                0x61afef
            } else {
                0xc8c8c8
            };
            c.text(Font::Mono, l, s, x, s + i as f32 * s * 1.35, col, 1.0, Align::Left);
        }
        // 底下的提示符和闪烁的光标
        let py = s + self.lines.len() as f32 * s * 1.35;
        let pw = c.text(Font::Mono, "deploy@build-01:~/srv$ ", s, x, py, 0x98c379, 1.0, Align::Left);
        if (t * 2.0) as u64 % 2 == 0 {
            c.rect(x + pw, py + s * 0.1, s * 0.55, s * 1.05, 0xc8c8c8, 1.0);
        }
        let _ = w;
        0.05
    }

    fn matrix(&mut self, c: &mut Canvas, t: f64) -> f64 {
        // 全角片假名 + 数字（半角片假名很多中文字体里没有，会画成方框）；只用字体里确实有的字
        const CH: &str = "アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン0123456789Z:=+<>";
        let chars: Vec<char> = match fonts().get(Font::Sans) {
            Some(f) => CH.chars().filter(|c| f.lookup_glyph_index(*c) != 0).collect(),
            None => CH.chars().collect(),
        };
        let chars = if chars.is_empty() { "0123456789".chars().collect() } else { chars };
        let cell = (c.h as f32 / 38.0).max(12.0);
        let cols = (c.w as f32 / cell) as usize + 1;
        let rows = (c.h as f32 / cell) as usize + 2;
        if self.drops.len() != cols {
            self.drops = (0..cols)
                .map(|_| Drop { y: self.rng.range(-(rows as f32), rows as f32), speed: self.rng.range(8.0, 22.0), len: self.rng.range(8.0, 28.0) as usize, chars: (0..rows).map(|_| *self.rng.pick(&chars)).collect() })
                .collect();
        }
        let dt = (t - self.last).clamp(0.0, 0.2) as f32;
        c.fill(0x000000);
        for (i, d) in self.drops.iter_mut().enumerate() {
            d.y += d.speed * dt;
            if d.y - d.len as f32 > rows as f32 {
                d.y = -self.rng.range(0.0, rows as f32 * 0.6);
                d.speed = self.rng.range(8.0, 22.0);
                d.len = self.rng.range(8.0, 28.0) as usize;
            }
            // 字时不时换一个
            if self.rng.f() < 0.35 {
                let k = (self.rng.next() % d.chars.len() as u64) as usize;
                d.chars[k] = *self.rng.pick(&chars);
            }
            let head = d.y.floor() as i64;
            for k in 0..d.len as i64 {
                let row = head - k;
                if row < 0 || row as usize >= rows {
                    continue;
                }
                let (col, a) = if k == 0 { (0xd9ffe3, 1.0) } else { (0x22dd55, 1.0 - k as f32 / d.len as f32) };
                let ch = d.chars[row as usize].to_string();
                c.text(Font::Sans, &ch, cell * 0.9, i as f32 * cell + cell / 2.0, row as f32 * cell, col, a, Align::Center);
            }
        }
        0.05
    }

    fn clock(&mut self, c: &mut Canvas, t: f64) -> f64 {
        let (w, h) = (c.w as f32, c.h as f32);
        let hue = (t as f32 * 1.5) % 360.0;
        c.vgradient(hsv(hue, 0.55, 0.32), hsv(hue + 50.0, 0.6, 0.14));
        let (mo, d, wd, hh, mm, ss) = local_now();
        let big = h * 0.24;
        let tw = c.text(Font::Sans, &format!("{hh:02}:{mm:02}"), big, w / 2.0, h * 0.27, 0xffffff, 0.95, Align::Center);
        c.text(Font::Sans, &format!("{ss:02}"), big * 0.22, w / 2.0 + tw / 2.0 + big * 0.06, h * 0.27 + big * 0.62, 0xffffff, 0.6, Align::Left);
        const WD: [&str; 7] = ["日", "一", "二", "三", "四", "五", "六"];
        c.text(Font::Sans, &format!("{mo}月{d}日  星期{}", WD[wd as usize % 7]), h * 0.04, w / 2.0, h * 0.27 + big * 1.18, 0xffffff, 0.75, Align::Center);
        0.5
    }

    fn nosignal(&mut self, c: &mut Canvas, t: f64) -> f64 {
        let (w, h) = (c.w as f32, c.h as f32);
        // 一闪雪花：偶尔 0.4 秒
        if t >= self.snow_at && t < self.snow_at + 0.4 {
            let b = (h / 180.0).max(3.0) as usize;
            for y in (0..c.h).step_by(b) {
                for x in (0..c.w).step_by(b) {
                    let g = (self.rng.next() & 255) as u32;
                    c.rect(x as f32, y as f32, b as f32, b as f32, g * 0x010101, 1.0);
                }
            }
            return 1.0 / 15.0;
        }
        if t >= self.snow_at + 0.4 {
            self.snow_at = t + self.rng.range(7.0, 14.0) as f64;
        }
        // 彩条：上 2/3 七条，中间一窄条，下面黑白块
        const TOP: [u32; 7] = [0xc0c0c0, 0xc0c000, 0x00c0c0, 0x00c000, 0xc000c0, 0xc00000, 0x0000c0];
        const MID: [u32; 7] = [0x0000c0, 0x131313, 0xc000c0, 0x131313, 0x00c0c0, 0x131313, 0xc0c0c0];
        let bw = w / 7.0;
        for (i, col) in TOP.iter().enumerate() {
            c.rect(i as f32 * bw, 0.0, bw + 1.0, h * 0.67, *col, 1.0);
        }
        for (i, col) in MID.iter().enumerate() {
            c.rect(i as f32 * bw, h * 0.67, bw + 1.0, h * 0.08, *col, 1.0);
        }
        const LOW: [(f32, u32); 6] = [(1.25, 0x00214c), (1.25, 0xffffff), (1.25, 0x32006a), (1.25, 0x131313), (0.5, 0x090909), (1.5, 0x131313)];
        let mut x = 0.0;
        for (k, col) in LOW {
            c.rect(x, h * 0.75, bw * k + 1.0, h * 0.25, col, 1.0);
            x += bw * k;
        }
        c.rect(x, h * 0.75, w - x, h * 0.25, 0x131313, 1.0);
        // 中间的提示框
        let (bxw, bxh) = (w * 0.3, h * 0.16);
        c.rect(w / 2.0 - bxw / 2.0, h * 0.42 - bxh / 2.0, bxw, bxh, 0x000000, 0.78);
        c.text(Font::Sans, "无信号", h * 0.06, w / 2.0, h * 0.42 - h * 0.055, 0xffffff, 1.0, Align::Center);
        c.text(Font::Sans, "请检查视频线缆连接", h * 0.022, w / 2.0, h * 0.42 + h * 0.025, 0xcfcfcf, 1.0, Align::Center);
        (self.snow_at - t).clamp(0.05, 1.0)
    }

    fn dnd(&mut self, c: &mut Canvas, t: f64) -> f64 {
        let (w, h) = (c.w as f32, c.h as f32);
        c.vgradient(0x1b2a38, 0x0d141c);
        let text = if self.text.trim().is_empty() || self.text.starts_with("此电脑正在被远程协助") { "会议中，请勿打扰" } else { self.text.as_str() };
        // 呼吸的红点
        let a = 0.55 + 0.45 * ((t * 1.6).sin() as f32).abs();
        let s = h * 0.026;
        let label = "会议进行中";
        let lw = measure(Font::Sans, label, s);
        let lx = w / 2.0 - (lw + s * 1.2) / 2.0;
        c.circle(lx + s * 0.4, h * 0.36 + s * 0.55, s * 0.32, 0xff4d4f, a);
        c.text(Font::Sans, label, s, lx + s * 1.2, h * 0.36, 0xff8a8c, 1.0, Align::Left);
        let big = (h * 0.075).min(w * 0.85 / (text.chars().count().max(1) as f32));
        c.text(Font::Sans, text, big, w / 2.0, h * 0.43, 0xffffff, 1.0, Align::Center);
        let mins = (t / 60.0) as u64;
        let since = if mins == 0 { "刚刚开始".to_string() } else { format!("已进行 {mins} 分钟") };
        c.text(Font::Sans, &since, s * 0.85, w / 2.0, h * 0.43 + big * 1.6, 0x9fb0c0, 1.0, Align::Center);
        0.25
    }
}

/// 设置页的预览图：画一帧，编成 PNG（data: 地址）。动态的场景先空跑几帧，画面更像正在进行中
pub fn preview_png(kind: &str, text: &str) -> Option<String> {
    use base64::Engine as _;
    if !KINDS.contains(&kind) {
        return None;
    }
    let mut s = Scene::new(kind, text);
    let mut c = Canvas::new(480, 270);
    for _ in 0..12 {
        s.render(&mut c);
    }
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, c.w as u32, c.h as u32);
        e.set_color(png::ColorType::Rgb);
        let mut w = e.write_header().ok()?;
        let rgb: Vec<u8> = c.px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        w.write_image_data(&rgb).ok()?;
    }
    Some(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(out)))
}

/// 画布尺寸：按屏幕比例，最宽 1920
pub fn canvas_size(w: f64, h: f64) -> (usize, usize) {
    let k = (1920.0 / w.max(1.0)).min(1.0);
    (((w * k) as usize).max(320), ((h * k) as usize).max(200))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_monotonic_and_capped() {
        let mut last = 0;
        for i in 0..2000 {
            let p = progress(42, i as f64 * 5.0, 10, 99);
            assert!(p >= last && p <= 99);
            last = p;
        }
        assert!(last > 50, "长时间后应该涨上去了：{last}");
    }

    #[test]
    fn preview_is_png() {
        let p = preview_png("clock", "").expect("预览图");
        assert!(p.starts_with("data:image/png;base64,") && p.len() > 2000);
        assert!(preview_png("nope", "").is_none());
    }

    #[test]
    fn every_scene_renders() {
        for k in KINDS {
            let mut s = Scene::new(k, "");
            let mut c = Canvas::new(640, 360);
            let d = s.render(&mut c);
            assert!(d > 0.0 && d <= 10.0, "{k}: {d}");
            assert!(c.px.chunks_exact(4).any(|p| p[0] != 0 || p[1] != 0 || p[2] != 0), "{k} 画出来全黑");
        }
    }
}

