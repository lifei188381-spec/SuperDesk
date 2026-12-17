//! 会议共享的合成器（docs/compositor.md）。
//!
//! 主讲人在会议页面上摆的图层（摄像头小窗、图片）不再是本机屏幕上真的透明窗口，而是在采集之后、编码之前
//! 叠进要发出去的画面里：主讲人自己的屏幕上什么都不多，挡不住操作；共享应用时也不用额外把图层窗口算进来；
//! 摄像头可以去掉人像背景。
//!
//! 分工：
//! - 这里（和平台无关）：场景清单（spec.rs）、图层画成预乘的“贴片”（raster.rs）、人像遮罩后处理（matte.rs）、
//!   图片解码（image.rs），以及把贴片盖到画面上（raster::blend）。都有单元测试，Linux 上能跑。
//! - 摄像头：Windows 用 cam_win.rs（Media Foundation），Mac 用 cam_mac.rs（AVFoundation + Vision 人像分割）。
//! - 叠到画面上：Windows 在读回流水线里转 NV12 之前（video/win_mf.rs），Mac 在送进编码器之前（video/mac_vt.rs）。
//!
//! 线程：meet.rs 建一个 Compositor，网络事件（清单、图片）和摄像头线程往里写，采集线程按画布尺寸取贴片。
//! 采集流水线是在会议的视频线程里建的，用线程局部变量把合成器交给它（和 displays.rs 的采集目标一样的做法）
// 合成器只给会议共享用（meet.rs，只在带界面的 Mac / Windows 版里编），其余版本里没人建它
#![cfg_attr(not(all(feature = "ui", any(windows, target_os = "macos"))), allow(dead_code))]

pub mod image;
pub mod matte;
pub mod raster;
pub mod spec;
#[cfg(target_os = "macos")]
pub mod cam_mac;

use raster::{Crop, Tile};
use spec::{Kind, Layer};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// 摄像头来的一帧：自上而下的 BGRA（不透明），可选一张人像遮罩（每像素 1 字节，255 = 人，尺寸可以比画面小）
pub struct CamFrame {
    pub bgra: Vec<u8>,
    pub w: u32,
    pub h: u32,
    pub mask: Option<Mask>,
}

pub struct Mask {
    pub a: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// 某个画布尺寸下的一份合成结果：按叠放顺序的贴片
pub struct Scene {
    /// 合成器状态的版本：变了就要重新合成（画面没动、只有摄像头在动时也要出新帧）
    pub ver: u64,
    pub size: (u32, u32),
    pub tiles: Vec<Tile>,
}

impl Scene {
    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }
}

#[derive(Default)]
struct State {
    layers: Vec<Layer>,
    imgs: HashMap<String, Arc<image::Image>>,
    cam: Option<Arc<CamFrame>>,
    /// 摄像头帧的编号（贴片缓存用）
    cam_seq: u64,
    smoother: matte::Smoother,
    /// 每个图层的贴片缓存：(签名, 贴片)。签名没变就不重画（图片层几乎从不重画）
    tile_cache: HashMap<String, (TileSig, Tile)>,
    scene: Option<Arc<Scene>>,
}

#[derive(Clone, PartialEq)]
struct TileSig {
    rect: spec::Rect,
    round: bool,
    matte: bool,
    /// 图片层：图片编号和对象地址；摄像头层：帧编号
    src: (String, usize, u64),
}

pub struct Compositor {
    st: Mutex<State>,
    ver: AtomicU64,
    /// 这台电脑能不能去背景（Mac 上有系统的人像分割；Windows 暂时没有，见 docs/compositor.md 第 4 节）
    matte_ok: bool,
    /// 摄像头要不要开着：有摄像头图层时为真（摄像头线程看它决定开关）
    want_cam: AtomicBool,
    want_matte: AtomicBool,
}

impl Compositor {
    pub fn new(matte_ok: bool) -> Arc<Self> {
        Arc::new(Self { st: Mutex::new(State::default()), ver: AtomicU64::new(1), matte_ok, want_cam: AtomicBool::new(false), want_matte: AtomicBool::new(false) })
    }

    pub fn matte_ok(&self) -> bool {
        self.matte_ok
    }

    pub fn version(&self) -> u64 {
        self.ver.load(Ordering::Acquire)
    }

    fn bump(&self) {
        self.ver.fetch_add(1, Ordering::AcqRel);
    }

    /// 新的场景清单（服务器转来的 layers 事件）。返回解析后的清单
    pub fn set_layers(&self, v: &serde_json::Value) -> Vec<Layer> {
        let layers = spec::parse(v);
        let cam = layers.iter().find(|l| l.kind == Kind::Cam);
        self.want_cam.store(cam.is_some(), Ordering::Release);
        self.want_matte.store(self.matte_ok && cam.is_some_and(|l| l.matte), Ordering::Release);
        let mut st = self.st.lock().unwrap();
        if st.layers != layers {
            if cam.is_none() {
                st.cam = None;
                st.smoother.reset();
            }
            let keep: Vec<&str> = layers.iter().map(|l| l.id.as_str()).collect();
            st.tile_cache.retain(|k, _| keep.contains(&k.as_str()));
            st.layers = layers.clone();
            drop(st);
            self.bump();
        }
        layers
    }

    /// 图片到了（img 事件）。解不开就记日志、不显示
    pub fn set_image(&self, id: &str, bytes: &[u8]) {
        if !spec::valid_id(id) {
            return;
        }
        match image::decode(bytes) {
            Ok(im) => {
                let mut st = self.st.lock().unwrap();
                // 一次共享最多 32 个独立图层槽位，超了先丢掉没被引用的
                if st.imgs.len() >= 32 && !st.imgs.contains_key(id) {
                    let used: Vec<String> = st.layers.iter().map(|l| l.img.clone()).collect();
                    st.imgs.retain(|k, _| used.contains(k));
                }
                st.imgs.insert(id.to_string(), Arc::new(im));
                drop(st);
                self.bump();
            }
            Err(e) => log::warn!("会议合成：图片 {id} 用不了：{e}"),
        }
    }

    /// 要不要开摄像头、要不要做人像分割（摄像头线程每帧看一眼）
    pub fn wants_cam(&self) -> bool {
        self.want_cam.load(Ordering::Acquire)
    }
    pub fn wants_matte(&self) -> bool {
        self.want_matte.load(Ordering::Acquire)
    }

    /// 摄像头来了一帧。遮罩在这里做后处理（时间上的平滑要一帧一帧按顺序来）
    pub fn cam_frame(&self, mut f: CamFrame) {
        if !self.wants_cam() || f.w == 0 || f.h == 0 || f.bgra.len() < (f.w * f.h * 4) as usize {
            return;
        }
        let mut st = self.st.lock().unwrap();
        match f.mask.take() {
            Some(m) if self.wants_matte() => {
                let a = st.smoother.push(&m.a, m.w, m.h);
                f.mask = Some(Mask { a, w: m.w, h: m.h });
            }
            _ => st.smoother.reset(),
        }
        st.cam = Some(Arc::new(f));
        st.cam_seq += 1;
        drop(st);
        self.bump();
    }

    /// 共享结束、或者摄像头关了：去掉摄像头画面（小窗显示成深灰底）
    pub fn cam_gone(&self) {
        let mut st = self.st.lock().unwrap();
        if st.cam.take().is_some() {
            st.cam_seq += 1;
            st.smoother.reset();
            drop(st);
            self.bump();
        }
    }

    /// 取 cw×ch 画布上的贴片。同一版本、同一尺寸直接返回上次的结果
    pub fn scene(&self, cw: u32, ch: u32) -> Arc<Scene> {
        let ver = self.version();
        let mut st = self.st.lock().unwrap();
        if let Some(s) = st.scene.as_ref().filter(|s| s.ver == ver && s.size == (cw, ch)) {
            return s.clone();
        }
        let st = &mut *st;
        let mut tiles = Vec::new();
        for l in &st.layers {
            let (rect, src, im) = match l.kind {
                Kind::Img => {
                    let Some(im) = st.imgs.get(&l.img) else { continue };
                    (spec::place(l, cw, ch, Some(im.aspect())), (l.img.clone(), Arc::as_ptr(im) as usize, 0), Some(im.clone()))
                }
                Kind::Cam => (spec::place(l, cw, ch, None), (String::new(), 0, st.cam_seq), None),
            };
            if rect.clip(cw, ch).is_none() {
                continue;
            }
            let sig = TileSig { rect, round: l.round, matte: l.matte && self.matte_ok, src };
            if let Some((s, t)) = st.tile_cache.get(&l.id) {
                if *s == sig {
                    tiles.push(t.clone());
                    continue;
                }
            }
            let px = match &im {
                Some(im) => {
                    let crop = if l.round { Crop::cover(im.w, im.h, rect.w, rect.h) } else { Crop::full(im.w, im.h) };
                    let mut px = raster::resample::<4>(&im.px, im.w, im.h, im.w as usize * 4, crop, rect.w, rect.h);
                    if l.round {
                        raster::apply_alpha(&mut px, rect.w, rect.h, spec::radius(l, &rect), None);
                    }
                    px
                }
                None => cam_tile(st.cam.as_deref(), rect.w, rect.h, spec::radius(l, &rect), sig.matte),
            };
            let t = Tile { x: rect.x, y: rect.y, w: rect.w, h: rect.h, px: Arc::new(px) };
            st.tile_cache.insert(l.id.clone(), (sig, t.clone()));
            tiles.push(t);
        }
        let s = Arc::new(Scene { ver, size: (cw, ch), tiles });
        st.scene = Some(s.clone());
        s
    }
}

/// 摄像头小窗：画面铺满裁掉多余的、切圆角，去背景时乘上人像遮罩。还没有画面时是深灰底
fn cam_tile(cam: Option<&CamFrame>, tw: u32, th: u32, radius: f32, matte: bool) -> Vec<u8> {
    let mut px = match cam {
        Some(f) => {
            let crop = Crop::cover(f.w, f.h, tw, th);
            let mut px = raster::resample::<4>(&f.bgra, f.w, f.h, f.w as usize * 4, crop, tw, th);
            for p in px.chunks_exact_mut(4) {
                p[3] = 255;
            }
            if let Some(m) = f.mask.as_ref().filter(|_| matte) {
                let mc = crop.rescale((f.w, f.h), (m.w, m.h));
                let mask = raster::resample::<1>(&m.a, m.w, m.h, m.w as usize, mc, tw, th);
                raster::apply_alpha(&mut px, tw, th, radius, Some(&mask));
                return px;
            }
            px
        }
        None => [0x30u8, 0x30, 0x30, 0xff].repeat((tw * th) as usize),
    };
    raster::apply_alpha(&mut px, tw, th, radius, None);
    px
}

/// 开着的摄像头：丢掉就关
pub struct CamHandle {
    #[cfg(windows)]
    stop: Arc<AtomicBool>,
    #[cfg(target_os = "macos")]
    _mac: cam_mac::Handle,
}

#[cfg(windows)]
impl Drop for CamHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// 打开默认摄像头，帧送进合成器（Mac 上要去背景时顺带做人像分割）。
/// 失败时给原因：unsupported（程序包没声明用摄像头）/ denied（系统里没授权）/ none（没有摄像头）/ busy（打不开），
/// 和旧做法报给页面的一样（layers-state）
pub fn open_camera(c: &Arc<Compositor>) -> Result<CamHandle, &'static str> {
    #[cfg(windows)]
    {
        let stop = Arc::new(AtomicBool::new(false));
        let w = Arc::downgrade(c);
        crate::cam_win::start(stop.clone(), move |f| {
            if let Some(c) = w.upgrade() {
                c.cam_frame(CamFrame { bgra: f.px, w: f.w, h: f.h, mask: None });
            }
        })?;
        Ok(CamHandle { stop })
    }
    #[cfg(target_os = "macos")]
    {
        Ok(CamHandle { _mac: cam_mac::start(c)? })
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = c;
        Err("unsupported")
    }
}

/// 这台电脑能不能去背景
pub fn matte_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        cam_mac::matte_available()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Compositor>>> = const { RefCell::new(None) };
}

/// 本线程接下来建的采集流水线要用的合成器（会议的视频线程设，见 meet.rs）
pub fn set_for_thread(c: Option<Arc<Compositor>>) {
    CURRENT.with(|x| *x.borrow_mut() = c);
}

pub fn for_thread() -> Option<Arc<Compositor>> {
    CURRENT.with(|x| x.borrow().clone())
}

/// 旧做法（图层是本机屏幕上真的透明窗口，overlay.rs 的 meet_layers）。留一个版本兜底：
/// 设 SUPERDESK_MEET_LAYERS=window 就还用旧做法（见 docs/compositor.md 第 6 节）
pub fn legacy_windows() -> bool {
    std::env::var("SUPERDESK_MEET_LAYERS").is_ok_and(|v| v == "window")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn png_1x1(rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut e = png::Encoder::new(&mut out, 1, 1);
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Eight);
            e.write_header().unwrap().write_image_data(&rgba).unwrap();
        }
        out
    }

    #[test]
    fn image_layer_composes() {
        let c = Compositor::new(false);
        let v0 = c.version();
        c.set_layers(&json!([{ "id": "a", "kind": "img", "img": "p", "x": 0.5, "y": 0.5, "w": 0.25 }]));
        assert!(c.version() > v0);
        // 图片还没到：没有贴片
        assert!(c.scene(8, 8).is_empty());
        c.set_image("p", &png_1x1([255, 0, 0, 255]));
        let s = c.scene(8, 8);
        assert_eq!(s.tiles.len(), 1);
        let t = &s.tiles[0];
        assert_eq!((t.x, t.y, t.w, t.h), (4, 4, 2, 2));
        let mut canvas = vec![0u8; 8 * 8 * 4];
        raster::blend(&mut canvas, 32, 8, 8, &s.tiles);
        assert_eq!(&canvas[(4 * 8 + 4) * 4..][..4], &[0, 0, 255, 255]);
        assert_eq!(&canvas[..4], &[0, 0, 0, 0]);
        // 同一版本、同一尺寸：直接复用
        assert!(Arc::ptr_eq(&s, &c.scene(8, 8)));
        // 换尺寸：重新算
        assert_eq!(c.scene(16, 16).tiles[0].w, 4);
    }

    #[test]
    fn same_layers_do_not_bump() {
        let c = Compositor::new(false);
        let l = json!([{ "id": "a", "kind": "img", "img": "p", "w": 0.5 }]);
        c.set_layers(&l);
        let v = c.version();
        c.set_layers(&l);
        assert_eq!(c.version(), v);
        c.set_layers(&json!([]));
        assert!(c.version() > v);
        assert!(c.scene(8, 8).is_empty());
    }

    #[test]
    fn cam_layer_without_frame_is_gray_with_round_corners() {
        let c = Compositor::new(false);
        c.set_layers(&json!([{ "id": "c", "kind": "cam", "x": 0, "y": 0, "w": 0.5, "round": true }]));
        assert!(c.wants_cam() && !c.wants_matte());
        let s = c.scene(20, 20);
        let t = &s.tiles[0];
        assert_eq!((t.w, t.h), (10, 10));
        // 角上透明，中间深灰不透明
        assert_eq!(&t.px[..4], &[0, 0, 0, 0]);
        assert_eq!(&t.px[(5 * 10 + 5) * 4..][..4], &[0x30, 0x30, 0x30, 0xff]);
    }

    #[test]
    fn cam_frames_and_matte() {
        let c = Compositor::new(true);
        c.set_layers(&json!([{ "id": "c", "kind": "cam", "x": 0, "y": 0, "w": 1, "matte": true }]));
        assert!(c.wants_matte());
        // 16×9 的白画面，遮罩左半是人
        let mask: Vec<u8> = (0..16 * 9).map(|i| if i % 16 < 8 { 255 } else { 0 }).collect();
        let v = c.version();
        c.cam_frame(CamFrame { bgra: vec![255; 16 * 9 * 4], w: 16, h: 9, mask: Some(Mask { a: mask, w: 16, h: 9 }) });
        assert!(c.version() > v);
        let s = c.scene(16, 9);
        let t = &s.tiles[0];
        // 方的小窗有 4 像素圆角：看中间一行
        let row = 4 * 16 * 4;
        assert_eq!(t.px[row + 1 * 4 + 3], 255);
        assert_eq!(t.px[row + 15 * 4 + 3], 0);
        // 不去背景的电脑：遮罩不用
        let c2 = Compositor::new(false);
        c2.set_layers(&json!([{ "id": "c", "kind": "cam", "w": 1, "matte": true }]));
        assert!(!c2.wants_matte());
        c2.cam_frame(CamFrame { bgra: vec![255; 16 * 9 * 4], w: 16, h: 9, mask: Some(Mask { a: vec![0; 16 * 9], w: 16, h: 9 }) });
        assert_eq!(c2.scene(16, 9).tiles[0].px[row + 15 * 4 + 3], 255);
        // 去掉摄像头图层：之后来的帧不收
        c.set_layers(&json!([]));
        let v = c.version();
        c.cam_frame(CamFrame { bgra: vec![255; 4], w: 1, h: 1, mask: None });
        assert_eq!(c.version(), v);
    }

    #[test]
    fn image_tiles_are_cached_across_cam_frames() {
        let c = Compositor::new(false);
        c.set_layers(&json!([
            { "id": "i", "kind": "img", "img": "p", "w": 0.5 },
            { "id": "c", "kind": "cam", "x": 0.5, "w": 0.5 },
        ]));
        c.set_image("p", &png_1x1([0, 255, 0, 255]));
        let a = c.scene(32, 18);
        c.cam_frame(CamFrame { bgra: vec![9; 4 * 4 * 4], w: 4, h: 4, mask: None });
        let b = c.scene(32, 18);
        assert!(Arc::ptr_eq(&a.tiles[0].px, &b.tiles[0].px));
        assert!(!Arc::ptr_eq(&a.tiles[1].px, &b.tiles[1].px));
        // 叠放顺序就是清单顺序
        assert_eq!(b.tiles[1].x, 16);
    }

    #[test]
    fn thread_local_is_per_thread() {
        set_for_thread(Some(Compositor::new(false)));
        assert!(for_thread().is_some());
        std::thread::spawn(|| assert!(for_thread().is_none())).join().unwrap();
        set_for_thread(None);
        assert!(for_thread().is_none());
    }
}
