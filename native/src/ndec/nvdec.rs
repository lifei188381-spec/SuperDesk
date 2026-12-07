//! NVIDIA 显卡的硬件解码（NVDEC）：只用来解 H.265 4:4:4（真彩）。
//!
//! 为什么单独走这条路：NVIDIA 的 4:4:4 硬解不经系统的解码接口（DXVA / Media Foundation）开放，WebView2 的 WebCodecs、
//! 系统的“HEVC 视频扩展”在 NVIDIA 显卡上都只能硬解 4:2:0，4:4:4 只能软解。显卡驱动自带的 nvcuvid.dll（NVDEC 的接口）能解，
//! 所以直接用它：码流交给它的解析器，解出来的画面是显存里的三个平面（Y、U、V 一样大），读回内存后交给显示那边
//! （win.rs：三张纹理 + 着色器转 RGB）。读回内存再传回显卡多一次往返，换来不依赖“解码和显示在同一块显卡上”（笔记本双显卡）。
//!
//! 两个库（nvcuda.dll、nvcuvid.dll）都是用到时才加载，没有 NVIDIA 显卡的机器上什么都不会发生。
//! 结构体和函数的定义照 NVIDIA Video Codec SDK 的头文件（cuviddec.h / nvcuvid.h / cuda.h）；Windows 上 unsigned long 是 32 位。
use anyhow::{anyhow, bail, Result};
use std::ffi::c_void;
use std::sync::OnceLock;

/// 头文件里的 unsigned long：Windows 上是 32 位（这个模块只在 Windows 上用；别的系统上只编出来跑结构体布局的测试）
#[allow(non_camel_case_types)]
type c_ulong = u32;
type CuResult = i32;
type Handle = *mut c_void;

const CODEC_HEVC: i32 = 8;
const CHROMA_444: i32 = 3;
const SURFACE_YUV444: i32 = 2;
const SURFACE_YUV444_16: i32 = 3;
const CREATE_PREFER_CUVID: c_ulong = 4;
const CTX_SCHED_BLOCKING_SYNC: u32 = 4;
const PKT_TIMESTAMP: c_ulong = 0x02;
const PKT_ENDOFPICTURE: c_ulong = 0x08;
const MEM_HOST: i32 = 1;
const MEM_DEVICE: i32 = 2;

#[repr(C)]
#[derive(Default)]
struct Caps {
    codec: i32,
    chroma: i32,
    bit_depth_minus8: u32,
    reserved1: [u32; 3],
    supported: u8,
    num_nvdecs: u8,
    output_mask: u16,
    max_w: u32,
    max_h: u32,
    max_mb: u32,
    min_w: u16,
    min_h: u16,
    histogram: u8,
    counter_bits: u8,
    max_bins: u16,
    stats: u8,
    reserved4: [u8; 3],
    reserved3: [u32; 9],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct ShortRect {
    left: i16,
    top: i16,
    right: i16,
    bottom: i16,
}

#[repr(C)]
struct CreateInfo {
    width: c_ulong,
    height: c_ulong,
    num_decode_surfaces: c_ulong,
    codec: i32,
    chroma: i32,
    creation_flags: c_ulong,
    bit_depth_minus8: c_ulong,
    intra_only: c_ulong,
    max_width: c_ulong,
    max_height: c_ulong,
    reserved1: c_ulong,
    display_area: ShortRect,
    output_format: i32,
    deinterlace: i32,
    target_width: c_ulong,
    target_height: c_ulong,
    num_output_surfaces: c_ulong,
    vid_lock: *mut c_void,
    target_rect: ShortRect,
    enable_histogram: c_ulong,
    enable_features: c_ulong,
    reserved2: [c_ulong; 3],
}

#[repr(C)]
struct ProcParams {
    progressive_frame: i32,
    second_field: i32,
    top_field_first: i32,
    unpaired_field: i32,
    reserved_flags: u32,
    reserved_zero: u32,
    raw_input_dptr: u64,
    raw_input_pitch: u32,
    raw_input_format: u32,
    raw_output_dptr: u64,
    raw_output_pitch: u32,
    reserved1: u32,
    output_stream: *mut c_void,
    reserved: [u32; 46],
    histogram_dptr: *mut u64,
    ext: *mut c_void,
}

#[repr(C)]
struct VideoFormat {
    codec: i32,
    frame_rate: [u32; 2],
    progressive_sequence: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    min_num_decode_surfaces: u8,
    coded_width: u32,
    coded_height: u32,
    /// left, top, right, bottom
    display_area: [i32; 4],
    chroma: i32,
    bitrate: u32,
    aspect: [i32; 2],
    /// 低 3 位 video_format，第 3 位 video_full_range_flag
    signal_flags: u8,
    color_primaries: u8,
    transfer: u8,
    matrix: u8,
    seqhdr_len: u32,
}

#[repr(C)]
struct DispInfo {
    picture_index: i32,
    progressive_frame: i32,
    top_field_first: i32,
    repeat_first_field: i32,
    timestamp: i64,
}

#[repr(C)]
struct Packet {
    flags: c_ulong,
    size: c_ulong,
    payload: *const u8,
    timestamp: i64,
}

type Callback = Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32>;

#[repr(C)]
struct ParserParams {
    codec: i32,
    max_num_decode_surfaces: u32,
    clock_rate: u32,
    error_threshold: u32,
    max_display_delay: u32,
    /// bAnnexb : 1、bMemoryOptimize : 1，其余保留
    flags: u32,
    reserved1: [u32; 4],
    user: *mut c_void,
    on_sequence: Callback,
    on_decode: Callback,
    on_display: Callback,
    on_op_point: Callback,
    on_sei: Callback,
    reserved2: [*mut c_void; 5],
    ext_video_info: *mut c_void,
}

#[repr(C)]
struct Memcpy2D {
    src_x: usize,
    src_y: usize,
    src_type: i32,
    src_host: *const c_void,
    src_device: u64,
    src_array: *mut c_void,
    src_pitch: usize,
    dst_x: usize,
    dst_y: usize,
    dst_type: i32,
    dst_host: *mut c_void,
    dst_device: u64,
    dst_array: *mut c_void,
    dst_pitch: usize,
    width_bytes: usize,
    height: usize,
}

struct Api {
    init: unsafe extern "system" fn(u32) -> CuResult,
    device_get: unsafe extern "system" fn(*mut i32, i32) -> CuResult,
    device_name: unsafe extern "system" fn(*mut u8, i32, i32) -> CuResult,
    ctx_create: unsafe extern "system" fn(*mut Handle, u32, i32) -> CuResult,
    ctx_push: unsafe extern "system" fn(Handle) -> CuResult,
    ctx_pop: unsafe extern "system" fn(*mut Handle) -> CuResult,
    ctx_destroy: unsafe extern "system" fn(Handle) -> CuResult,
    memcpy2d: unsafe extern "system" fn(*const Memcpy2D) -> CuResult,
    caps: unsafe extern "system" fn(*mut Caps) -> CuResult,
    create_decoder: unsafe extern "system" fn(*mut Handle, *mut CreateInfo) -> CuResult,
    destroy_decoder: unsafe extern "system" fn(Handle) -> CuResult,
    decode_picture: unsafe extern "system" fn(Handle, *mut c_void) -> CuResult,
    map_frame: unsafe extern "system" fn(Handle, i32, *mut u64, *mut u32, *mut ProcParams) -> CuResult,
    unmap_frame: unsafe extern "system" fn(Handle, u64) -> CuResult,
    create_parser: unsafe extern "system" fn(*mut Handle, *mut ParserParams) -> CuResult,
    parse: unsafe extern "system" fn(Handle, *mut Packet) -> CuResult,
    destroy_parser: unsafe extern "system" fn(Handle) -> CuResult,
}

#[cfg(not(windows))]
fn load() -> Result<Api> {
    bail!("只在 Windows 上可用")
}

#[cfg(windows)]
fn load() -> Result<Api> {
    use windows::core::{w, PCSTR, PCWSTR};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let lib = |name: PCWSTR, what: &str| LoadLibraryW(name).map_err(|_| anyhow!("没有 {what}（没装 NVIDIA 显卡驱动，或者驱动太旧）"));
        let cuda = lib(w!("nvcuda.dll"), "nvcuda.dll")?;
        let cuvid = lib(w!("nvcuvid.dll"), "nvcuvid.dll")?;
        macro_rules! sym {
            ($lib:expr, $name:literal) => {
                std::mem::transmute(GetProcAddress($lib, PCSTR(concat!($name, "\0").as_ptr())).ok_or_else(|| anyhow!("显卡驱动里没有 {}（驱动太旧）", $name))?)
            };
        }
        Ok(Api {
            init: sym!(cuda, "cuInit"),
            device_get: sym!(cuda, "cuDeviceGet"),
            device_name: sym!(cuda, "cuDeviceGetName"),
            ctx_create: sym!(cuda, "cuCtxCreate_v2"),
            ctx_push: sym!(cuda, "cuCtxPushCurrent_v2"),
            ctx_pop: sym!(cuda, "cuCtxPopCurrent_v2"),
            ctx_destroy: sym!(cuda, "cuCtxDestroy_v2"),
            memcpy2d: sym!(cuda, "cuMemcpy2D_v2"),
            caps: sym!(cuvid, "cuvidGetDecoderCaps"),
            create_decoder: sym!(cuvid, "cuvidCreateDecoder"),
            destroy_decoder: sym!(cuvid, "cuvidDestroyDecoder"),
            decode_picture: sym!(cuvid, "cuvidDecodePicture"),
            map_frame: sym!(cuvid, "cuvidMapVideoFrame64"),
            unmap_frame: sym!(cuvid, "cuvidUnmapVideoFrame64"),
            create_parser: sym!(cuvid, "cuvidCreateVideoParser"),
            parse: sym!(cuvid, "cuvidParseVideoData"),
            destroy_parser: sym!(cuvid, "cuvidDestroyVideoParser"),
        })
    }
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load().map_err(|e| format!("{e:#}"))).as_ref().map_err(|e| anyhow!("{e}"))
}

fn ck(r: CuResult, what: &str) -> Result<()> {
    if r == 0 {
        Ok(())
    } else {
        bail!("{what}失败（NVIDIA 错误码 {r}）")
    }
}

/// 建一个 CUDA 上下文（建完不留在当前线程上，用的时候再压栈）。返回（上下文，显卡名）
fn context(a: &Api) -> Result<(Handle, String)> {
    unsafe {
        ck((a.init)(0), "初始化 CUDA")?;
        let mut dev = 0i32;
        ck((a.device_get)(&mut dev, 0), "找 NVIDIA 显卡")?;
        let mut name = [0u8; 128];
        let _ = (a.device_name)(name.as_mut_ptr(), name.len() as i32 - 1, dev);
        let name = String::from_utf8_lossy(&name[..name.iter().position(|&b| b == 0).unwrap_or(0)]).trim().to_string();
        let mut ctx: Handle = std::ptr::null_mut();
        ck((a.ctx_create)(&mut ctx, CTX_SCHED_BLOCKING_SYNC, dev), "建 CUDA 上下文")?;
        let mut cur: Handle = std::ptr::null_mut();
        let _ = (a.ctx_pop)(&mut cur);
        Ok((ctx, name))
    }
}

/// 问驱动：H.265 4:4:4（位深 8 + depth_minus8）能不能硬解、能不能输出 4:4:4 平面。要在上下文压栈之后调用
unsafe fn caps444(a: &Api, depth_minus8: u32) -> Result<Caps> {
    let mut c = Caps { codec: CODEC_HEVC, chroma: CHROMA_444, bit_depth_minus8: depth_minus8, ..Default::default() };
    ck((a.caps)(&mut c), "查询解码能力")?;
    if c.supported == 0 {
        bail!("这块显卡不能硬解 H.265 4:4:4（要 GTX 1650 / RTX 20 系及更新的显卡）");
    }
    let want = if depth_minus8 == 0 { SURFACE_YUV444 } else { SURFACE_YUV444_16 };
    if c.output_mask & (1 << want) == 0 {
        bail!("这块显卡的解码器不能输出 4:4:4 画面（输出格式掩码 {:#x}）", c.output_mask);
    }
    Ok(c)
}

/// 本机能不能用 NVDEC 解真彩。能：返回说明（显卡名、最大分辨率）。会加载显卡驱动的库、建 CUDA 上下文（占内存），
/// 所以平时放在单独的进程里问（见 mod.rs 的 warm）
pub fn probe() -> Result<String> {
    let a = api()?;
    let (ctx, name) = context(a)?;
    unsafe {
        ck((a.ctx_push)(ctx), "切换 CUDA 上下文")?;
        let r = caps444(a, 0);
        let mut cur: Handle = std::ptr::null_mut();
        let _ = (a.ctx_pop)(&mut cur);
        let _ = (a.ctx_destroy)(ctx);
        let c = r?;
        Ok(format!("{name}，H.265 4:4:4 最大 {}x{}", c.max_w, c.max_h))
    }
}

/// 一帧画面的格式（数据在 Nvdec::data() 里：Y、U、V 三个平面依次排，每个 w×h 个采样，每个采样 bps 字节）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pic {
    pub w: u32,
    pub h: u32,
    /// 每个采样的字节数：8 位是 1，10 位以上是 2（值靠高位对齐）
    pub bps: u32,
    pub depth: u32,
    /// 全范围（0–255）还是视频范围（16–235）
    pub full: bool,
    /// 码流里写的色彩矩阵（1 = BT.709，5 / 6 = BT.601，2 = 没写）
    pub matrix: u8,
}

/// 回调里用的状态（解析器在 parse 调用期间、同一个线程上回调）
struct State {
    api: &'static Api,
    dec: Handle,
    pic: Option<Pic>,
    shown: Vec<i32>,
    err: Option<String>,
}

impl State {
    unsafe fn sequence(&mut self, f: &VideoFormat) -> Result<i32> {
        if f.codec != CODEC_HEVC || f.chroma != CHROMA_444 {
            bail!("码流不是 H.265 4:4:4（编码 {}，色度格式 {}）", f.codec, f.chroma);
        }
        let depth = f.bit_depth_luma_minus8 as u32;
        if depth > 8 || f.bit_depth_chroma_minus8 != f.bit_depth_luma_minus8 {
            bail!("不支持的位深（亮度 {}，色度 {}）", depth + 8, f.bit_depth_chroma_minus8 as u32 + 8);
        }
        let c = caps444(self.api, depth)?;
        let (cw, ch) = (f.coded_width, f.coded_height);
        if cw > c.max_w || ch > c.max_h || cw < c.min_w as u32 || ch < c.min_h as u32 {
            bail!("分辨率 {cw}x{ch} 超出这块显卡的解码范围（{}x{} – {}x{}）", c.min_w, c.min_h, c.max_w, c.max_h);
        }
        let [l, t, r, b] = f.display_area;
        let (w, h) = ((r - l).max(0) as u32, (b - t).max(0) as u32);
        if w < 16 || h < 16 || w > cw || h > ch {
            bail!("码流里的显示区域不对（{l},{t},{r},{b}，编码尺寸 {cw}x{ch}）");
        }
        // 输出尺寸取偶数（三个平面的排布按偶数高度算）
        let (w, h) = ((w + 1) & !1, (h + 1) & !1);
        if !self.dec.is_null() {
            let _ = (self.api.destroy_decoder)(self.dec);
            self.dec = std::ptr::null_mut();
            self.pic = None;
        }
        let surfaces = (f.min_num_decode_surfaces as u32).clamp(1, 28) + 3;
        let mut info = CreateInfo {
            width: cw as c_ulong,
            height: ch as c_ulong,
            num_decode_surfaces: surfaces as c_ulong,
            codec: CODEC_HEVC,
            chroma: CHROMA_444,
            creation_flags: CREATE_PREFER_CUVID,
            bit_depth_minus8: depth as c_ulong,
            intra_only: 0,
            max_width: cw as c_ulong,
            max_height: ch as c_ulong,
            reserved1: 0,
            display_area: ShortRect { left: l as i16, top: t as i16, right: r as i16, bottom: b as i16 },
            output_format: if depth == 0 { SURFACE_YUV444 } else { SURFACE_YUV444_16 },
            deinterlace: 0,
            target_width: w as c_ulong,
            target_height: h as c_ulong,
            num_output_surfaces: 2,
            vid_lock: std::ptr::null_mut(),
            target_rect: ShortRect::default(),
            enable_histogram: 0,
            enable_features: 0,
            reserved2: [0; 3],
        };
        let mut dec: Handle = std::ptr::null_mut();
        ck((self.api.create_decoder)(&mut dec, &mut info), "建 NVDEC 解码器")?;
        self.dec = dec;
        self.pic = Some(Pic { w, h, bps: if depth == 0 { 1 } else { 2 }, depth: depth + 8, full: f.signal_flags & 8 != 0, matrix: f.matrix });
        log::info!("NVDEC：H.265 4:4:4 {}位 {w}x{h}（编码 {cw}x{ch}，{surfaces} 个解码面）", depth + 8);
        Ok(surfaces as i32)
    }
}

// 三个回调：返回 0 表示失败（解析器会让 parse 报错），原因记在状态里。回调里不能让 Rust 的恐慌穿出去，所以里面只做不会恐慌的事
unsafe extern "system" fn on_sequence(user: *mut c_void, fmt: *mut c_void) -> i32 {
    let st = &mut *(user as *mut State);
    match st.sequence(&*(fmt as *const VideoFormat)) {
        Ok(n) => n,
        Err(e) => {
            st.err = Some(format!("{e:#}"));
            0
        }
    }
}

unsafe extern "system" fn on_decode(user: *mut c_void, pic: *mut c_void) -> i32 {
    let st = &mut *(user as *mut State);
    if st.dec.is_null() {
        st.err.get_or_insert_with(|| "还没有解码器（没收到序列头）".into());
        return 0;
    }
    let r = (st.api.decode_picture)(st.dec, pic);
    if r != 0 {
        st.err.get_or_insert_with(|| format!("解码一帧失败（NVIDIA 错误码 {r}）"));
        return 0;
    }
    1
}

unsafe extern "system" fn on_display(user: *mut c_void, info: *mut c_void) -> i32 {
    let st = &mut *(user as *mut State);
    // 码流结束时会用空指针回调一次
    if !info.is_null() && st.shown.len() < 64 {
        st.shown.push((*(info as *const DispInfo)).picture_index);
    }
    1
}

pub struct Nvdec {
    api: &'static Api,
    ctx: Handle,
    parser: Handle,
    st: Box<State>,
    buf: Vec<u8>,
    ts: i64,
    pub name: String,
}

impl Nvdec {
    pub fn new() -> Result<Self> {
        let api = api()?;
        let (ctx, gpu) = context(api)?;
        let mut st = Box::new(State { api, dec: std::ptr::null_mut(), pic: None, shown: Vec::new(), err: None });
        let mut params = ParserParams {
            codec: CODEC_HEVC,
            // 真正的数量由序列回调的返回值定
            max_num_decode_surfaces: 1,
            clock_rate: 0,
            error_threshold: 0,
            // 不攒帧：解出一帧就交出来（我们的码流没有 B 帧）
            max_display_delay: 0,
            flags: 0,
            reserved1: [0; 4],
            user: &mut *st as *mut State as *mut c_void,
            on_sequence: Some(on_sequence),
            on_decode: Some(on_decode),
            on_display: Some(on_display),
            on_op_point: None,
            on_sei: None,
            reserved2: [std::ptr::null_mut(); 5],
            ext_video_info: std::ptr::null_mut(),
        };
        let mut parser: Handle = std::ptr::null_mut();
        unsafe {
            if let Err(e) = ck((api.create_parser)(&mut parser, &mut params), "建 NVDEC 解析器") {
                let _ = (api.ctx_destroy)(ctx);
                return Err(e);
            }
        }
        Ok(Nvdec { api, ctx, parser, st, buf: Vec::new(), ts: 0, name: format!("NVDEC（{gpu}）") })
    }

    /// 最近一次 decode 返回的画面数据
    pub fn data(&self) -> &[u8] {
        &self.buf
    }

    /// 喂一帧（Annex-B 的一个访问单元），返回这次解出来的最新一帧的格式（数据用 data() 取）；这次没有画面出来返回 None
    pub fn decode(&mut self, au: &[u8]) -> Result<Option<Pic>> {
        let a = self.api;
        unsafe {
            ck((a.ctx_push)(self.ctx), "切换 CUDA 上下文")?;
            let r = self.decode_current(au);
            let mut cur: Handle = std::ptr::null_mut();
            let _ = (a.ctx_pop)(&mut cur);
            r
        }
    }

    unsafe fn decode_current(&mut self, au: &[u8]) -> Result<Option<Pic>> {
        let a = self.api;
        self.st.shown.clear();
        self.st.err = None;
        self.ts += 1;
        // ENDOFPICTURE：这一包就是完整的一帧，不用等下一帧的开头来了才开始解（否则画面永远晚一帧）
        let mut pkt = Packet { flags: PKT_ENDOFPICTURE | PKT_TIMESTAMP, size: au.len() as c_ulong, payload: au.as_ptr(), timestamp: self.ts };
        let r = (a.parse)(self.parser, &mut pkt);
        if let Some(e) = self.st.err.take() {
            bail!("{e}");
        }
        ck(r, "解析码流")?;
        let (Some(&idx), Some(pic)) = (self.st.shown.last(), self.st.pic) else { return Ok(None) };
        let mut vpp: ProcParams = std::mem::zeroed();
        vpp.progressive_frame = 1;
        let (mut dptr, mut pitch) = (0u64, 0u32);
        // 解码是异步的：这里会等到这一帧解完
        ck((a.map_frame)(self.st.dec, idx, &mut dptr, &mut pitch, &mut vpp), "取解码画面")?;
        let row = (pic.w * pic.bps) as usize;
        let plane = row * pic.h as usize;
        if self.buf.len() != plane * 3 {
            self.buf = vec![0; plane * 3];
        }
        let mut res = Ok(());
        for i in 0..3usize {
            let mut m: Memcpy2D = std::mem::zeroed();
            m.src_type = MEM_DEVICE;
            // 三个平面在显存里依次排，间隔是“行距 × 输出高度”
            m.src_device = dptr + pitch as u64 * pic.h as u64 * i as u64;
            m.src_pitch = pitch as usize;
            m.dst_type = MEM_HOST;
            m.dst_host = self.buf.as_mut_ptr().add(plane * i) as *mut c_void;
            m.dst_pitch = row;
            m.width_bytes = row;
            m.height = pic.h as usize;
            res = ck((a.memcpy2d)(&m), "读回解码画面");
            if res.is_err() {
                break;
            }
        }
        let _ = (a.unmap_frame)(self.st.dec, dptr);
        res.map(|_| Some(pic))
    }
}

impl Drop for Nvdec {
    fn drop(&mut self) {
        let a = self.api;
        unsafe {
            let pushed = (a.ctx_push)(self.ctx) == 0;
            let _ = (a.destroy_parser)(self.parser);
            if !self.st.dec.is_null() {
                let _ = (a.destroy_decoder)(self.st.dec);
            }
            if pushed {
                let mut cur: Handle = std::ptr::null_mut();
                let _ = (a.ctx_pop)(&mut cur);
            }
            let _ = (a.ctx_destroy)(self.ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    // 结构体大小和关键字段的位置，和 NVIDIA 头文件按 64 位 Windows 的规则算出来的一致（错一个字段，驱动读到的就全是乱的）
    #[test]
    fn layout() {
        assert_eq!(size_of::<c_ulong>(), 4);
        assert_eq!(size_of::<Caps>(), 88);
        assert_eq!(offset_of!(Caps, supported), 24);
        assert_eq!(offset_of!(Caps, max_w), 28);
        assert_eq!(size_of::<CreateInfo>(), 112);
        assert_eq!(offset_of!(CreateInfo, display_area), 44);
        assert_eq!(offset_of!(CreateInfo, output_format), 52);
        assert_eq!(offset_of!(CreateInfo, vid_lock), 72);
        assert_eq!(offset_of!(CreateInfo, target_rect), 80);
        assert_eq!(size_of::<ProcParams>(), 264);
        assert_eq!(offset_of!(ProcParams, output_stream), 56);
        assert_eq!(offset_of!(ProcParams, histogram_dptr), 248);
        assert_eq!(size_of::<VideoFormat>(), 64);
        assert_eq!(offset_of!(VideoFormat, display_area), 24);
        assert_eq!(offset_of!(VideoFormat, chroma), 40);
        assert_eq!(offset_of!(VideoFormat, signal_flags), 56);
        assert_eq!(size_of::<DispInfo>(), 24);
        assert_eq!(size_of::<Packet>(), 24);
        assert_eq!(size_of::<ParserParams>(), 136);
        assert_eq!(offset_of!(ParserParams, user), 40);
        assert_eq!(offset_of!(ParserParams, ext_video_info), 128);
        assert_eq!(size_of::<Memcpy2D>(), 128);
        assert_eq!(offset_of!(Memcpy2D, src_device), 32);
        assert_eq!(offset_of!(Memcpy2D, dst_x), 56);
        assert_eq!(offset_of!(Memcpy2D, width_bytes), 112);
    }
}
