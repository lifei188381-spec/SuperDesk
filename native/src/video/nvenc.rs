//! NVIDIA 显卡编码器直连（NVENC）：不经过 Windows 的 Media Foundation，直接调显卡驱动里的 nvEncodeAPI64.dll。
//!
//! 为什么要直连：
//! - 画面不离开显卡：桌面纹理直接交给编码器（显卡内部自己把 BGRA 转成 YUV），省掉“读回内存 → CPU 转 NV12 → 再传回显卡”；
//! - 能编 4:4:4（“真彩”）：Media Foundation 的编码器只收 4:2:0，小字、红字边缘会发虚；
//! - 绕开 NVIDIA 的 Media Foundation 编码组件（nvEncMFThevcx.dll）在会话结束时偶发的崩溃。
//!
//! 绑定是照着 NVIDIA Video Codec SDK 11.1 的头文件（MIT 许可，见 FFmpeg 的 nv-codec-headers n11.1.5.3）手写的：
//! 结构体太大、字段太多，这里不逐个声明，而是按“总大小 + 用到的字段偏移”操作一块对齐的内存。
//! 偏移全部取自 clang 按 x86_64-pc-windows-gnu 目标导出的结构体布局（-fdump-record-layouts），下面的常量逐个对过。
//! 驱动只要支持 11.1（2021 年中以后的驱动，471.41 起）就能用；更老的驱动建不起来，自动退回 Media Foundation。
//!
//! 接口版本：驱动支持 12.0（2022 年底以后的驱动，522.25 起）就用 12.0，否则用 11.1；一个进程里只用一种
//!（编码组件是整个进程共用的，混着两种版本开会话，驱动可能拿另一种的版本来核对，报“版本不对”）。
//! 12.0 多了 AV1（RTX 40 系起的显卡能编）。两版头文件（nv-codec-headers n11.1.5.3 / n12.0.16.1）用同一个办法导出布局对过：
//! 我们用到的结构体大小和字段偏移只有一处不同（NV_ENC_PIC_PARAMS 从 3344 变成 3360 字节），其余只是各结构体的版本号变了。
#![allow(clippy::upper_case_acronyms)]

use super::Encoded;
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;
use std::ffi::c_void;
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

// ---------------- 版本号与常量（nvEncodeAPI.h 11.1 / 12.0） ----------------

/// 一种接口版本下各结构体的版本号。没列出来的几个结构体两版的版本号一样
#[derive(Clone, Copy, PartialEq, Eq)]
struct Ver {
    /// 主版本 | 次版本 << 24
    api: u32,
    config: u32,
    pic: u32,
    register: u32,
    lock: u32,
    label: &'static str,
}
const V11: Ver = Ver { api: 11 | (1 << 24), config: 7, pic: 4, register: 3, lock: 1, label: "11.1" };
const V12: Ver = Ver { api: 12, config: 8, pic: 6, register: 4, lock: 2, label: "12.0" };
impl Ver {
    const fn sv(&self, v: u32) -> u32 {
        self.api | (v << 16) | (0x7 << 28)
    }
    const fn function_list(&self) -> u32 { self.sv(2) }
    const fn open_session(&self) -> u32 { self.sv(1) }
    const fn caps_param(&self) -> u32 { self.sv(1) }
    const fn preset_config(&self) -> u32 { self.sv(4) | (1 << 31) }
    const fn config(&self) -> u32 { self.sv(self.config) | (1 << 31) }
    const fn init_params(&self) -> u32 { self.sv(5) | (1 << 31) }
    const fn reconfig(&self) -> u32 { self.sv(1) | (1 << 31) }
    const fn create_bitstream(&self) -> u32 { self.sv(1) }
    const fn register_resource(&self) -> u32 { self.sv(self.register) }
    const fn map_input(&self) -> u32 { self.sv(4) }
    const fn pic_params(&self) -> u32 { self.sv(self.pic) | (1 << 31) }
    const fn lock_bitstream(&self) -> u32 { self.sv(self.lock) }
}

// 编译期核对：和 nvEncodeAPI.h 里宏算出来的值一致（本机用 clang 编译两版头文件打印出来的）
const _: () = assert!(V11.api == 0x0100_000b);
const _: () = assert!(V11.config() == 0xf107_000b);
const _: () = assert!(V11.init_params() == 0xf105_000b);
const _: () = assert!(V11.preset_config() == 0xf104_000b);
const _: () = assert!(V11.pic_params() == 0xf104_000b);
const _: () = assert!(V11.map_input() == 0x7104_000b);
const _: () = assert!(V11.register_resource() == 0x7103_000b);
const _: () = assert!(V11.function_list() == 0x7102_000b);
const _: () = assert!(V11.lock_bitstream() == 0x7101_000b);
const _: () = assert!(V11.reconfig() == 0xf101_000b);
const _: () = assert!(V12.api == 0x0000_000c);
const _: () = assert!(V12.function_list() == 0x7002_000c);
const _: () = assert!(V12.open_session() == 0x7001_000c);
const _: () = assert!(V12.caps_param() == 0x7001_000c);
const _: () = assert!(V12.preset_config() == 0xf004_000c);
const _: () = assert!(V12.config() == 0xf008_000c);
const _: () = assert!(V12.init_params() == 0xf005_000c);
const _: () = assert!(V12.reconfig() == 0xf001_000c);
const _: () = assert!(V12.create_bitstream() == 0x7001_000c);
const _: () = assert!(V12.register_resource() == 0x7004_000c);
const _: () = assert!(V12.map_input() == 0x7004_000c);
const _: () = assert!(V12.pic_params() == 0xf006_000c);
const _: () = assert!(V12.lock_bitstream() == 0x7002_000c);

const NV_ENC_SUCCESS: i32 = 0;
const NV_ENC_ERR_NEED_MORE_INPUT: i32 = 17;
const CAPS_WIDTH_MAX: u32 = 16;
const CAPS_HEIGHT_MAX: u32 = 17;
const CAPS_SUPPORT_YUV444_ENCODE: u32 = 33;
const CAPS_SUPPORT_10BIT_ENCODE: u32 = 39;
const TUNING_ULTRA_LOW_LATENCY: u32 = 3;
const RC_CBR: u32 = 2;
const PIC_STRUCT_FRAME: u32 = 1;
const BUFFER_FORMAT_ARGB: u32 = 0x0100_0000; // 内存里是 B G R A，对应 DXGI_FORMAT_B8G8R8A8_UNORM
/// 10 位 4:2:0（P010：每个分量 16 位，有效的 10 位在高位），对应 DXGI_FORMAT_P010
const BUFFER_FORMAT_YUV420_10BIT: u32 = 0x0001_0000;
const PIC_FLAG_FORCEIDR: u32 = 0x2;
const PIC_FLAG_OUTPUT_SPSPPS: u32 = 0x4;
const PIC_TYPE_I: u32 = 2;
const PIC_TYPE_IDR: u32 = 3;
const INFINITE_GOP: u32 = 0xffff_ffff;

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID { data1: d1, data2: d2, data3: d3, data4: d4 }
}
const CODEC_H264: GUID = guid(0x6bc82762, 0x4e63, 0x4ca4, [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf]);
const CODEC_HEVC: GUID = guid(0x790cdc88, 0x4522, 0x4d7b, [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03]);
const H264_PROFILE_HIGH: GUID = guid(0xe7cbc309, 0x4f7a, 0x4b89, [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10]);
const H264_PROFILE_HIGH_444: GUID = guid(0x7ac663cb, 0xa598, 0x4960, [0xb8, 0x44, 0x33, 0x9b, 0x26, 0x1a, 0x7d, 0x52]);
const HEVC_PROFILE_MAIN: GUID = guid(0xb514c39a, 0xb55b, 0x40fa, [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec]);
const HEVC_PROFILE_MAIN10: GUID = guid(0xfa4d2b6c, 0x3a5b, 0x411a, [0x80, 0x18, 0x0a, 0x3f, 0x5e, 0x3c, 0x9b, 0xe5]);
const HEVC_PROFILE_FREXT: GUID = guid(0x51ec32b5, 0x1b4c, 0x453c, [0x9c, 0xbd, 0xb6, 0x16, 0xbd, 0x62, 0x13, 0x41]);
const CODEC_AV1: GUID = guid(0x0a352289, 0x0aa7, 0x4759, [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54]);
const AV1_PROFILE_MAIN: GUID = guid(0x5f2a39f5, 0xf14e, 0x4f95, [0x9a, 0x9e, 0xb7, 0x6d, 0x56, 0x8f, 0xcf, 0x97]);
/// P2：仅次于最快的一档。远控要的是每帧延迟低，P1 画质掉得多，P3 以上 4K 高帧率时会跟不上
const PRESET_P2: GUID = guid(0xf581cfb8, 0x88d6, 0x4381, [0x93, 0xf0, 0xdf, 0x13, 0xf9, 0xc2, 0x7d, 0xab]);

// ---------------- 结构体：大小与字段偏移（x86_64 Windows） ----------------

mod off {
    // NV_ENCODE_API_FUNCTION_LIST（2552 字节）：函数指针的位置
    pub const FL_SIZE: usize = 2552;
    pub const FL_GET_ENCODE_CAPS: usize = 64;
    pub const FL_INITIALIZE: usize = 96;
    pub const FL_CREATE_BITSTREAM: usize = 120;
    pub const FL_DESTROY_BITSTREAM: usize = 128;
    pub const FL_ENCODE_PICTURE: usize = 136;
    pub const FL_LOCK_BITSTREAM: usize = 144;
    pub const FL_UNLOCK_BITSTREAM: usize = 152;
    pub const FL_MAP_INPUT: usize = 208;
    pub const FL_UNMAP_INPUT: usize = 216;
    pub const FL_DESTROY_ENCODER: usize = 224;
    pub const FL_OPEN_SESSION_EX: usize = 240;
    pub const FL_REGISTER_RESOURCE: usize = 248;
    pub const FL_UNREGISTER_RESOURCE: usize = 256;
    pub const FL_RECONFIGURE: usize = 264;
    pub const FL_GET_LAST_ERROR: usize = 304;
    pub const FL_GET_PRESET_CONFIG_EX: usize = 320;

    // NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS（1552）
    pub const OS_SIZE: usize = 1552;
    pub const OS_DEVICE_TYPE: usize = 4;
    pub const OS_DEVICE: usize = 8;
    pub const OS_API_VERSION: usize = 24;

    // NV_ENC_CAPS_PARAM（256）
    pub const CP_SIZE: usize = 256;
    pub const CP_QUERY: usize = 4;

    // NV_ENC_PRESET_CONFIG（5128）：里面的 NV_ENC_CONFIG 从 8 开始
    pub const PC_SIZE: usize = 5128;
    pub const PC_CONFIG: usize = 8;

    // NV_ENC_CONFIG（3584）
    pub const CFG_SIZE: usize = 3584;
    pub const CFG_PROFILE_GUID: usize = 4;
    pub const CFG_GOP_LENGTH: usize = 20;
    pub const CFG_FRAME_INTERVAL_P: usize = 24;
    pub const CFG_RC: usize = 40; // NV_ENC_RC_PARAMS（128）
    pub const RC_MODE: usize = 4;
    pub const RC_AVG_BITRATE: usize = 20;
    pub const RC_MAX_BITRATE: usize = 24;
    pub const RC_VBV_SIZE: usize = 28;
    pub const RC_VBV_INIT: usize = 32;
    pub const CFG_CODEC: usize = 168; // 编码格式专属设置（联合体）

    // NV_ENC_CONFIG_H264（在 CFG_CODEC 处）
    pub const H264_FLAGS: usize = 0; // 位域：repeatSPSPPS 在第 12 位（字节 1 的第 4 位）
    pub const H264_REPEAT_SPSPPS_BIT: u32 = 12;
    pub const H264_IDR_PERIOD: usize = 8;
    pub const H264_VUI: usize = 72;
    pub const H264_CHROMA_FORMAT_IDC: usize = 192;

    // NV_ENC_CONFIG_HEVC（在 CFG_CODEC 处）
    pub const HEVC_FLAGS: usize = 16; // 位域：repeatSPSPPS 第 7 位；chromaFormatIDC 第 9～10 位；pixelBitDepthMinus8 第 11～13 位
    pub const HEVC_REPEAT_SPSPPS_BIT: u32 = 7;
    pub const HEVC_CHROMA_BIT: u32 = 9;
    pub const HEVC_DEPTH_BIT: u32 = 11; // pixelBitDepthMinus8，3 位（11.1 和 12.0 位置一样，用头文件核对过）
    pub const HEVC_IDR_PERIOD: usize = 20;
    pub const HEVC_VUI: usize = 64;

    // NV_ENC_CONFIG_AV1（在 CFG_CODEC 处；12.0 起才有）
    pub const AV1_FLAGS: usize = 16; // 位域：outputAnnexBFormat 第 0 位；repeatSeqHdr 第 5 位；chromaFormatIDC 第 7～8 位
    pub const AV1_ANNEXB_BIT: u32 = 0;
    pub const AV1_REPEAT_SEQ_HDR_BIT: u32 = 5;
    pub const AV1_CHROMA_BIT: u32 = 7;
    pub const AV1_IN_DEPTH_BIT: u32 = 12; // inputPixelBitDepthMinus8，3 位
    pub const AV1_DEPTH_BIT: u32 = 15; // pixelBitDepthMinus8，3 位
    pub const AV1_IDR_PERIOD: usize = 20;
    pub const AV1_PRIMARIES: usize = 68;
    pub const AV1_TRANSFER: usize = 72;
    pub const AV1_MATRIX: usize = 76;
    pub const AV1_COLOR_RANGE: usize = 80;

    // NV_ENC_CONFIG_H264_VUI_PARAMETERS（H.264 / H.265 共用）
    pub const VUI_SIGNAL_TYPE_PRESENT: usize = 8;
    pub const VUI_VIDEO_FORMAT: usize = 12;
    pub const VUI_FULL_RANGE: usize = 16;
    pub const VUI_COLOUR_DESC_PRESENT: usize = 20;
    pub const VUI_PRIMARIES: usize = 24;
    pub const VUI_TRANSFER: usize = 28;
    pub const VUI_MATRIX: usize = 32;

    // NV_ENC_INITIALIZE_PARAMS（1808）
    pub const IP_SIZE: usize = 1808;
    pub const IP_ENCODE_GUID: usize = 4;
    pub const IP_PRESET_GUID: usize = 20;
    pub const IP_WIDTH: usize = 36;
    pub const IP_HEIGHT: usize = 40;
    pub const IP_DAR_W: usize = 44;
    pub const IP_DAR_H: usize = 48;
    pub const IP_FPS_NUM: usize = 52;
    pub const IP_FPS_DEN: usize = 56;
    pub const IP_ASYNC: usize = 60;
    pub const IP_PTD: usize = 64;
    pub const IP_CONFIG: usize = 88;
    pub const IP_MAX_W: usize = 96;
    pub const IP_MAX_H: usize = 100;
    pub const IP_TUNING: usize = 136;

    // NV_ENC_RECONFIGURE_PARAMS（1824）：初始化参数从 8 开始，标志位在 1816
    pub const RP_SIZE: usize = 1824;
    pub const RP_INIT: usize = 8;

    // NV_ENC_CREATE_BITSTREAM_BUFFER（776）
    pub const CB_SIZE: usize = 776;
    pub const CB_BUFFER: usize = 16;

    // NV_ENC_REGISTER_RESOURCE（1536）
    pub const RR_SIZE: usize = 1536;
    pub const RR_TYPE: usize = 4;
    pub const RR_WIDTH: usize = 8;
    pub const RR_HEIGHT: usize = 12;
    pub const RR_PITCH: usize = 16;
    pub const RR_RESOURCE: usize = 24;
    pub const RR_REGISTERED: usize = 32;
    pub const RR_FORMAT: usize = 40;
    pub const RR_USAGE: usize = 44;

    // NV_ENC_MAP_INPUT_RESOURCE（1544）
    pub const MI_SIZE: usize = 1544;
    pub const MI_REGISTERED: usize = 16;
    pub const MI_MAPPED: usize = 24;
    pub const MI_FORMAT: usize = 32;

    // NV_ENC_PIC_PARAMS（11.1 是 3344，12.0 是 3360；按大的开，多出来的 16 字节是零，11.1 的驱动不读）
    pub const PP_SIZE: usize = 3360;
    pub const PP_WIDTH: usize = 4;
    pub const PP_HEIGHT: usize = 8;
    pub const PP_PITCH: usize = 12;
    pub const PP_FLAGS: usize = 16;
    pub const PP_FRAME_IDX: usize = 20;
    pub const PP_TIMESTAMP: usize = 24;
    pub const PP_INPUT: usize = 40;
    pub const PP_OUTPUT: usize = 48;
    pub const PP_FORMAT: usize = 64;
    pub const PP_STRUCT: usize = 68;
    // 编码格式专属的每帧参数（联合体，从 80 开始）里“随这一帧插入的附加信息”：个数、数组指针
    pub const PP_HEVC_SEI_CNT: usize = 80 + 56;
    pub const PP_HEVC_SEI_ARR: usize = 80 + 64;
    pub const PP_AV1_OBU_CNT: usize = 80 + 48;
    pub const PP_AV1_OBU_ARR: usize = 80 + 56;

    // NV_ENC_LOCK_BITSTREAM（1544）
    pub const LB_SIZE: usize = 1544;
    pub const LB_OUTPUT: usize = 8;
    pub const LB_BYTES: usize = 36;
    pub const LB_PTR: usize = 56;
    pub const LB_PIC_TYPE: usize = 64;
}

/// 一块按 8 字节对齐、清零的内存，按偏移读写字段（NVENC 的结构体都要求先清零、再填版本号）
#[repr(C, align(8))]
struct Blob<const N: usize>([u8; N]);

impl<const N: usize> Blob<N> {
    fn new(version: u32) -> Box<Self> {
        let mut b = Box::new(Blob([0u8; N]));
        b.set_u32(0, version);
        b
    }
    fn set_u32(&mut self, at: usize, v: u32) {
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn u32(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.0[at..at + 4].try_into().unwrap())
    }
    fn set_u64(&mut self, at: usize, v: u64) {
        self.0[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn set_ptr(&mut self, at: usize, p: *mut c_void) {
        self.set_u64(at, p as usize as u64);
    }
    fn ptr(&self, at: usize) -> *mut c_void {
        u64::from_le_bytes(self.0[at..at + 8].try_into().unwrap()) as usize as *mut c_void
    }
    fn set_guid(&mut self, at: usize, g: &GUID) {
        self.set_u32(at, g.data1);
        self.0[at + 4..at + 6].copy_from_slice(&g.data2.to_le_bytes());
        self.0[at + 6..at + 8].copy_from_slice(&g.data3.to_le_bytes());
        self.0[at + 8..at + 16].copy_from_slice(&g.data4);
    }
    /// 改一个 u32 里的若干位（C 的位域，小端，从低位排起）
    fn set_bits(&mut self, at: usize, bit: u32, width: u32, v: u32) {
        let mask = ((1u32 << width) - 1) << bit;
        let cur = self.u32(at);
        self.set_u32(at, (cur & !mask) | ((v << bit) & mask));
    }
    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.0.as_mut_ptr() as *mut c_void
    }
}

// ---------------- 动态加载 nvEncodeAPI64.dll ----------------

type Status = i32;
type FnCreateInstance = unsafe extern "system" fn(*mut c_void) -> Status;
type FnMaxVersion = unsafe extern "system" fn(*mut u32) -> Status;
type FnOpenSessionEx = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Status;
type FnGetCaps = unsafe extern "system" fn(*mut c_void, GUID, *mut c_void, *mut i32) -> Status;
type FnPresetConfigEx = unsafe extern "system" fn(*mut c_void, GUID, GUID, u32, *mut c_void) -> Status;
type FnWithParams = unsafe extern "system" fn(*mut c_void, *mut c_void) -> Status;
type FnDestroy = unsafe extern "system" fn(*mut c_void) -> Status;
type FnLastError = unsafe extern "system" fn(*mut c_void) -> *const std::ffi::c_char;

/// 函数表：加载一次，进程内共用
struct Api {
    /// 这个进程用哪一版接口
    ver: Ver,
    /// 驱动支持的最高编码接口版本：(主版本 << 4) | 次版本（出错时写进日志）
    max_ver: u32,
    /// 重新初始化接口用（见 open_session）
    create: FnCreateInstance,
    open_session_ex: FnOpenSessionEx,
    get_caps: FnGetCaps,
    preset_config_ex: FnPresetConfigEx,
    initialize: FnWithParams,
    create_bitstream: FnWithParams,
    destroy_bitstream: FnWithParams,
    encode_picture: FnWithParams,
    lock_bitstream: FnWithParams,
    unlock_bitstream: FnWithParams,
    map_input: FnWithParams,
    unmap_input: FnWithParams,
    destroy_encoder: FnDestroy,
    register_resource: FnWithParams,
    unregister_resource: FnWithParams,
    reconfigure: FnWithParams,
    last_error: Option<FnLastError>,
}

/// “这台机器不支持”（不是 NVIDIA 显卡、驱动太旧、显卡编不了这种格式 / 这么大的画面）：和程序出错分开。
/// 不支持就不走显卡直编；支持却出错是要查、要修的问题，不悄悄换路
#[derive(Debug)]
pub struct Unsupported(pub String);
impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unsupported {}

/// 这个错误是不是“不支持”
pub fn is_unsupported(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<Unsupported>().is_some())
}

macro_rules! unsupported {
    ($($t:tt)*) => { return Err(anyhow::Error::new(Unsupported(format!($($t)*)))) };
}

fn api() -> Result<&'static Api> {
    // 编码组件加载不起来（没有 NVIDIA 驱动、驱动太旧或残缺）都算这台机器不支持
    static API: std::sync::OnceLock<std::result::Result<Api, String>> = std::sync::OnceLock::new();
    API.get_or_init(|| unsafe { load().map_err(|e| format!("{e:#}")) }).as_ref().map_err(|e| anyhow::Error::new(Unsupported(e.clone())))
}

unsafe fn load() -> Result<Api> {
    use windows::core::s;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    // 只在系统目录里找（显卡驱动装在 System32 下），不从当前目录加载同名库
    let lib = LoadLibraryW(windows::core::w!("nvEncodeAPI64.dll")).map_err(|_| anyhow!("没有 NVIDIA 显卡驱动的编码组件（nvEncodeAPI64.dll）"))?;
    let max: FnMaxVersion = std::mem::transmute(GetProcAddress(lib, s!("NvEncodeAPIGetMaxSupportedVersion")).ok_or_else(|| anyhow!("编码组件缺少入口"))?);
    let mut v = 0u32;
    if max(&mut v) != NV_ENC_SUCCESS {
        bail!("读不到驱动支持的编码接口版本");
    }
    // 驱动报的是 (主版本 << 4) | 次版本
    if v < ((11 << 4) | 1) {
        bail!("显卡驱动太旧（编码接口 {}.{}，要 11.1 以上，请升级 NVIDIA 驱动）", v >> 4, v & 0xf);
    }
    let create: FnCreateInstance = std::mem::transmute(GetProcAddress(lib, s!("NvEncodeAPICreateInstance")).ok_or_else(|| anyhow!("编码组件缺少入口"))?);
    // 驱动支持 12.0 就用 12.0（多了 AV1），按 12.0 初始化不成再退回 11.1
    let mut ver = if v >= (12 << 4) { V12 } else { V11 };
    let mut fl = Blob::<{ off::FL_SIZE }>::new(ver.function_list());
    let mut st = create(fl.as_mut_ptr());
    if st != NV_ENC_SUCCESS && ver == V12 {
        log::warn!("NVIDIA 编码接口按 12.0 初始化失败（{st}），退回 11.1（编不了 AV1）");
        ver = V11;
        fl = Blob::<{ off::FL_SIZE }>::new(ver.function_list());
        st = create(fl.as_mut_ptr());
    }
    if st != NV_ENC_SUCCESS {
        bail!("初始化编码接口失败（{st}）");
    }
    log::info!("NVIDIA 编码接口：用 {}，驱动最高 {}.{}", ver.label, v >> 4, v & 0xf);
    let f = |at: usize| -> Result<*mut c_void> {
        let p = fl.ptr(at);
        if p.is_null() {
            bail!("编码接口缺少函数（偏移 {at}）");
        }
        Ok(p)
    };
    Ok(Api {
        ver,
        max_ver: v,
        create,
        open_session_ex: std::mem::transmute(f(off::FL_OPEN_SESSION_EX)?),
        get_caps: std::mem::transmute(f(off::FL_GET_ENCODE_CAPS)?),
        preset_config_ex: std::mem::transmute(f(off::FL_GET_PRESET_CONFIG_EX)?),
        initialize: std::mem::transmute(f(off::FL_INITIALIZE)?),
        create_bitstream: std::mem::transmute(f(off::FL_CREATE_BITSTREAM)?),
        destroy_bitstream: std::mem::transmute(f(off::FL_DESTROY_BITSTREAM)?),
        encode_picture: std::mem::transmute(f(off::FL_ENCODE_PICTURE)?),
        lock_bitstream: std::mem::transmute(f(off::FL_LOCK_BITSTREAM)?),
        unlock_bitstream: std::mem::transmute(f(off::FL_UNLOCK_BITSTREAM)?),
        map_input: std::mem::transmute(f(off::FL_MAP_INPUT)?),
        unmap_input: std::mem::transmute(f(off::FL_UNMAP_INPUT)?),
        destroy_encoder: std::mem::transmute(f(off::FL_DESTROY_ENCODER)?),
        register_resource: std::mem::transmute(f(off::FL_REGISTER_RESOURCE)?),
        unregister_resource: std::mem::transmute(f(off::FL_UNREGISTER_RESOURCE)?),
        reconfigure: std::mem::transmute(f(off::FL_RECONFIGURE)?),
        last_error: f(off::FL_GET_LAST_ERROR).ok().map(|p| std::mem::transmute::<*mut c_void, FnLastError>(p)),
    })
}

// ---------------- 编码器 ----------------

/// 编码格式
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NvCodec {
    H264,
    H265,
    Av1,
}
impl NvCodec {
    fn guid(self) -> GUID {
        match self {
            NvCodec::H264 => CODEC_H264,
            NvCodec::H265 => CODEC_HEVC,
            NvCodec::Av1 => CODEC_AV1,
        }
    }
    fn label(self) -> &'static str {
        match self {
            NvCodec::H264 => "H.264",
            NvCodec::H265 => "H.265",
            NvCodec::Av1 => "AV1",
        }
    }
}

/// 这块显卡能编什么：(H.264 4:4:4, H.265 4:4:4)。打不开编码会话（不是 NVIDIA 显卡、驱动太旧）返回错误
pub fn caps444(device: &ID3D11Device) -> Result<(bool, bool)> {
    let api = api()?;
    let enc = open_session(api, device)?;
    let r = unsafe { (query_cap(api, enc, CODEC_H264, CAPS_SUPPORT_YUV444_ENCODE) > 0, query_cap(api, enc, CODEC_HEVC, CAPS_SUPPORT_YUV444_ENCODE) > 0) };
    unsafe { (api.destroy_encoder)(enc) };
    Ok(r)
}

/// 这块显卡能不能编 H.265（开一个会话问一下就关）
pub fn hevc_ok(device: &ID3D11Device) -> Result<bool> {
    let api = api()?;
    let enc = open_session(api, device)?;
    let r = unsafe { query_cap(api, enc, CODEC_HEVC, CAPS_WIDTH_MAX) > 0 };
    unsafe { (api.destroy_encoder)(enc) };
    Ok(r)
}

/// HDR10 画面的显示器参数（写进码流的 HDR 元数据）：三原色和白点的色度坐标（红、绿、蓝、白，各 x、y）、最高 / 最低亮度、整屏最高平均亮度（尼特）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrMeta {
    pub prim: [[f32; 2]; 4],
    pub max_nits: f32,
    pub min_nits: f32,
    pub max_fall: f32,
}

impl HdrMeta {
    /// 读不到显示器参数时用的：BT.2020 三原色、D65 白点、1000 尼特
    pub fn fallback() -> Self {
        Self { prim: [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046], [0.3127, 0.3290]], max_nits: 1000.0, min_nits: 0.01, max_fall: 400.0 }
    }

    /// H.265 的两条附加信息：137 = 母版显示器色域亮度（24 字节，原色顺序绿、蓝、红），144 = 内容亮度（4 字节）
    fn hevc_sei(&self) -> [(u32, Vec<u8>); 2] {
        let mut m = Vec::with_capacity(24);
        for i in [1usize, 2, 0, 3] {
            for v in self.prim[i] {
                m.extend_from_slice(&((v.clamp(0.0, 1.0) * 50000.0).round() as u16).to_be_bytes());
            }
        }
        m.extend_from_slice(&((self.max_nits.max(1.0) * 10000.0).round() as u32).to_be_bytes());
        m.extend_from_slice(&((self.min_nits.max(0.0) * 10000.0).round() as u32).to_be_bytes());
        let mut c = Vec::with_capacity(4);
        c.extend_from_slice(&(self.max_nits.clamp(1.0, 65535.0).round() as u16).to_be_bytes());
        c.extend_from_slice(&(self.max_fall.clamp(1.0, 65535.0).round() as u16).to_be_bytes());
        [(137, m), (144, c)]
    }

    /// AV1 的两条元数据：2 = 母版显示器色域亮度（原色顺序红、绿、蓝，0.16 定点；亮度 24.8 / 18.14 定点），1 = 内容亮度
    fn av1_obu(&self) -> [(u32, Vec<u8>); 2] {
        let mut m = Vec::with_capacity(24);
        for i in [0usize, 1, 2, 3] {
            for v in self.prim[i] {
                m.extend_from_slice(&((v.clamp(0.0, 0.99998) * 65536.0).round() as u16).to_be_bytes());
            }
        }
        m.extend_from_slice(&((self.max_nits.max(1.0) * 256.0).round() as u32).to_be_bytes());
        m.extend_from_slice(&((self.min_nits.max(0.0) * 16384.0).round() as u32).to_be_bytes());
        let mut c = Vec::with_capacity(4);
        c.extend_from_slice(&(self.max_nits.clamp(1.0, 65535.0).round() as u16).to_be_bytes());
        c.extend_from_slice(&(self.max_fall.clamp(1.0, 65535.0).round() as u16).to_be_bytes());
        [(2, m), (1, c)]
    }
}

/// 这块显卡能不能编 10 位（HDR 要）：(H.265, AV1)。开一个会话问一下就关
pub fn hdr10_ok(device: &ID3D11Device) -> Result<(bool, bool)> {
    let api = api()?;
    let enc = open_session(api, device)?;
    let r = unsafe {
        (
            query_cap(api, enc, CODEC_HEVC, CAPS_SUPPORT_10BIT_ENCODE) > 0,
            api.ver == V12 && query_cap(api, enc, CODEC_AV1, CAPS_WIDTH_MAX) > 0 && query_cap(api, enc, CODEC_AV1, CAPS_SUPPORT_10BIT_ENCODE) > 0,
        )
    };
    unsafe { (api.destroy_encoder)(enc) };
    Ok(r)
}

/// 这块显卡能不能编 AV1（驱动要支持接口 12.0、显卡要 RTX 40 系以上；开一个会话问一下就关）
pub fn av1_ok(device: &ID3D11Device) -> Result<bool> {
    let api = api()?;
    if api.ver != V12 {
        return Ok(false);
    }
    let enc = open_session(api, device)?;
    let r = unsafe { query_cap(api, enc, CODEC_AV1, CAPS_WIDTH_MAX) > 0 };
    unsafe { (api.destroy_encoder)(enc) };
    Ok(r)
}

fn open_session(api: &Api, device: &ID3D11Device) -> Result<*mut c_void> {
    let mut p = Blob::<{ off::OS_SIZE }>::new(api.ver.open_session());
    p.set_u32(off::OS_DEVICE_TYPE, 0); // DirectX
    p.set_ptr(off::OS_DEVICE, device.as_raw());
    p.set_u32(off::OS_API_VERSION, api.ver.api);
    let mut enc = std::ptr::null_mut();
    let mut st = unsafe { (api.open_session_ex)(p.as_mut_ptr(), &mut enc) };
    if st == 15 {
        // 驱动说接口版本不对，可同一个进程里刚才还开得了：编码组件是整个进程共用的，别的组件
        //（比如系统编码器里 NVIDIA 自己的那个，用的是更新的接口版本）初始化过之后，它可能按那一个的版本来核对。
        // 用我们的版本重新初始化一次再开；成不成都记下来，好知道这个判断对不对
        if !enc.is_null() {
            unsafe { (api.destroy_encoder)(enc) };
            enc = std::ptr::null_mut();
        }
        let mut fl = Blob::<{ off::FL_SIZE }>::new(api.ver.function_list());
        let st_init = unsafe { (api.create)(fl.as_mut_ptr()) };
        let open = fl.ptr(off::FL_OPEN_SESSION_EX);
        if st_init == NV_ENC_SUCCESS && !open.is_null() {
            let open: FnOpenSessionEx = unsafe { std::mem::transmute(open) };
            st = unsafe { open(p.as_mut_ptr(), &mut enc) };
        }
        log::warn!("NVIDIA 编码会话报接口版本不对（15），重新初始化接口（{st_init}）后再开：{}", if st == NV_ENC_SUCCESS { "成了".to_string() } else { format!("还是不行（{st}）") });
    }
    if st != NV_ENC_SUCCESS || enc.is_null() {
        // 开失败时驱动也可能已经给了句柄：照 NVIDIA 的要求关掉，否则每次重试漏一个编码会话
        if !enc.is_null() {
            unsafe { (api.destroy_encoder)(enc) };
        }
        // 1 = 没有编码设备、2 = 不支持的设备：这块显卡不是 NVIDIA 的（或者是核显在输出）
        if st == 1 || st == 2 {
            unsupported!("这块显卡不是 NVIDIA 的（{st}）");
        }
        let what = match st {
            10 => "，显卡内存不足或同时开的编码会话太多",
            15 => "，驱动不认这个接口版本",
            _ => "",
        };
        bail!("打不开 NVIDIA 编码会话（{st}{what}；我们用接口 {}，驱动最高 {}.{}）", api.ver.label, api.max_ver >> 4, api.max_ver & 0xf);
    }
    Ok(enc)
}

unsafe fn query_cap(api: &Api, enc: *mut c_void, codec: GUID, cap: u32) -> i32 {
    let mut p = Blob::<{ off::CP_SIZE }>::new(api.ver.caps_param());
    p.set_u32(off::CP_QUERY, cap);
    let mut v = 0i32;
    if (api.get_caps)(enc, codec, p.as_mut_ptr(), &mut v) != NV_ENC_SUCCESS {
        return 0;
    }
    v
}

pub struct NvEncoder {
    api: &'static Api,
    enc: *mut c_void,
    bitstream: *mut c_void,
    /// 初始化参数和编码设置：改码率时整份交回驱动，要一直留着（地址不能变，所以放在堆上）
    init: Box<Blob<{ off::IP_SIZE }>>,
    config: Box<Blob<{ off::CFG_SIZE }>>,
    /// 已经登记给编码器的输入纹理（按纹理指针），以及纹理本身（保证登记期间不被释放）
    registered: HashMap<usize, (*mut c_void, ID3D11Texture2D)>,
    pub width: u32,
    pub height: u32,
    fps: u32,
    frame: u64,
    pub codec: NvCodec,
    pub chroma444: bool,
    /// HDR10：10 位、BT.2020、PQ，输入是 P010 纹理；带着显示器参数（关键帧上随码流发）
    pub hdr: Option<HdrMeta>,
}

// 编码会话只在流水线线程里用；指针是驱动给的句柄
unsafe impl Send for NvEncoder {}

impl NvEncoder {
    pub fn new(device: &ID3D11Device, width: u32, height: u32, fps: u32, kbps: u32, codec: NvCodec, chroma444: bool, hdr: Option<HdrMeta>) -> Result<Self> {
        let api = api()?;
        let enc = open_session(api, device)?;
        // 建到一半出错也要关掉会话：先装进结构体，让 Drop 收尾
        let mut me = Self {
            api,
            enc,
            bitstream: std::ptr::null_mut(),
            init: Blob::new(api.ver.init_params()),
            config: Blob::new(api.ver.config()),
            registered: HashMap::new(),
            width,
            height,
            fps: fps.max(1),
            frame: 0,
            codec,
            chroma444,
            hdr,
        };
        me.setup(kbps)?;
        Ok(me)
    }

    fn err(&self, what: &str, st: Status) -> anyhow::Error {
        let detail = self
            .api
            .last_error
            .map(|f| unsafe {
                let p = f(self.enc);
                if p.is_null() { String::new() } else { std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned() }
            })
            .unwrap_or_default();
        anyhow!("NVENC {what}失败（{st}{}{}）", if detail.is_empty() { "" } else { "：" }, detail)
    }

    fn setup(&mut self, kbps: u32) -> Result<()> {
        let api = self.api;
        let codec_guid = self.codec.guid();
        if self.codec == NvCodec::Av1 && api.ver != V12 {
            unsupported!("显卡驱动太旧，编 AV1 要编码接口 12.0 以上（驱动最高 {}.{}）", api.max_ver >> 4, api.max_ver & 0xf);
        }
        if self.codec == NvCodec::Av1 && self.chroma444 {
            unsupported!("AV1 不编 4:4:4");
        }
        unsafe {
            let (mw, mh) = (query_cap(api, self.enc, codec_guid, CAPS_WIDTH_MAX), query_cap(api, self.enc, codec_guid, CAPS_HEIGHT_MAX));
            if mw <= 0 {
                unsupported!("这块 NVIDIA 显卡不能编 {}", self.codec.label());
            }
            if self.width as i32 > mw || self.height as i32 > mh {
                unsupported!("画面 {}x{} 超过显卡编码上限 {mw}x{mh}", self.width, self.height);
            }
            if self.chroma444 && query_cap(api, self.enc, codec_guid, CAPS_SUPPORT_YUV444_ENCODE) <= 0 {
                unsupported!("这块 NVIDIA 显卡不能编 4:4:4");
            }
            if self.hdr.is_some() && (self.codec == NvCodec::H264 || self.chroma444) {
                unsupported!("HDR 只编 H.265 / AV1 的 10 位 4:2:0");
            }
            if self.hdr.is_some() && query_cap(api, self.enc, codec_guid, CAPS_SUPPORT_10BIT_ENCODE) <= 0 {
                unsupported!("这块 NVIDIA 显卡不能编 10 位的 {}", self.codec.label());
            }
            // 从“低延迟”预设拿一份默认设置，再改我们关心的几项
            let mut preset = Blob::<{ off::PC_SIZE }>::new(api.ver.preset_config());
            preset.set_u32(off::PC_CONFIG, api.ver.config());
            let st = (api.preset_config_ex)(self.enc, codec_guid, PRESET_P2, TUNING_ULTRA_LOW_LATENCY, preset.as_mut_ptr());
            if st != NV_ENC_SUCCESS {
                return Err(self.err("读预设", st));
            }
            self.config.0.copy_from_slice(&preset.0[off::PC_CONFIG..off::PC_CONFIG + off::CFG_SIZE]);
        }
        let c = &mut self.config;
        c.set_u32(0, api.ver.config());
        let hdr = self.hdr.is_some();
        let profile = match (self.codec, self.chroma444) {
            (NvCodec::H265, false) if hdr => HEVC_PROFILE_MAIN10,
            (NvCodec::H264, false) => H264_PROFILE_HIGH,
            (NvCodec::H264, true) => H264_PROFILE_HIGH_444,
            (NvCodec::H265, false) => HEVC_PROFILE_MAIN,
            (NvCodec::H265, true) => HEVC_PROFILE_FREXT,
            (NvCodec::Av1, _) => AV1_PROFILE_MAIN,
        };
        c.set_guid(off::CFG_PROFILE_GUID, &profile);
        // 不自动插关键帧（对端要时才给），没有 B 帧（B 帧要等后面的帧，增加延迟）
        c.set_u32(off::CFG_GOP_LENGTH, INFINITE_GOP);
        c.set_u32(off::CFG_FRAME_INTERVAL_P, 1);
        c.set_u32(off::CFG_RC + off::RC_MODE, RC_CBR);
        Self::apply_rate(c, kbps, self.fps);
        let base = off::CFG_CODEC;
        let vui = match self.codec {
            NvCodec::H264 => {
                c.set_bits(base + off::H264_FLAGS, off::H264_REPEAT_SPSPPS_BIT, 1, 1);
                c.set_u32(base + off::H264_IDR_PERIOD, INFINITE_GOP);
                c.set_u32(base + off::H264_CHROMA_FORMAT_IDC, if self.chroma444 { 3 } else { 1 });
                Some(base + off::H264_VUI)
            }
            NvCodec::H265 => {
                c.set_bits(base + off::HEVC_FLAGS, off::HEVC_REPEAT_SPSPPS_BIT, 1, 1);
                c.set_bits(base + off::HEVC_FLAGS, off::HEVC_CHROMA_BIT, 2, if self.chroma444 { 3 } else { 1 });
                c.set_u32(base + off::HEVC_IDR_PERIOD, INFINITE_GOP);
                if hdr {
                    c.set_bits(base + off::HEVC_FLAGS, off::HEVC_DEPTH_BIT, 3, 2);
                }
                Some(base + off::HEVC_VUI)
            }
            NvCodec::Av1 => {
                // 标准的带长度字段的码流（不是 Annex B），每个关键帧前带序列头：对端随时要关键帧都能从它解起
                c.set_bits(base + off::AV1_FLAGS, off::AV1_ANNEXB_BIT, 1, 0);
                c.set_bits(base + off::AV1_FLAGS, off::AV1_REPEAT_SEQ_HDR_BIT, 1, 1);
                c.set_bits(base + off::AV1_FLAGS, off::AV1_CHROMA_BIT, 2, 1);
                c.set_u32(base + off::AV1_IDR_PERIOD, INFINITE_GOP);
                // 颜色参数和下面 H.264 / H.265 的一个意思，AV1 写在序列头里
                // HDR：输入输出都是 10 位；BT.2020 原色（9）、PQ 曲线（16）、BT.2020 非恒定亮度矩阵（9），有限范围
                if hdr {
                    c.set_bits(base + off::AV1_FLAGS, off::AV1_IN_DEPTH_BIT, 3, 2);
                    c.set_bits(base + off::AV1_FLAGS, off::AV1_DEPTH_BIT, 3, 2);
                }
                c.set_u32(base + off::AV1_PRIMARIES, if hdr { 9 } else { 1 });
                c.set_u32(base + off::AV1_TRANSFER, if hdr { 16 } else { 1 });
                c.set_u32(base + off::AV1_MATRIX, if hdr { 9 } else { 6 });
                c.set_u32(base + off::AV1_COLOR_RANGE, 0);
                None
            }
        };
        // 颜色参数：NVENC 把 BGRA 转 YUV 用的是 BT.601 有限范围（不受这里的设置影响，见 FFmpeg 的 nvenc.c），
        // 照实写进码流，解码端才不会把颜色解偏
        if let Some(vui) = vui {
            c.set_u32(vui + off::VUI_SIGNAL_TYPE_PRESENT, 1);
            c.set_u32(vui + off::VUI_VIDEO_FORMAT, 5); // 未指定
            c.set_u32(vui + off::VUI_FULL_RANGE, 0);
            c.set_u32(vui + off::VUI_COLOUR_DESC_PRESENT, 1);
            // HDR 的画面是我们自己在显卡上转好的 P010（见 win_nv.rs 的着色器），不经 NVENC 转颜色：BT.2020 / PQ / BT.2020 矩阵
            c.set_u32(vui + off::VUI_PRIMARIES, if hdr { 9 } else { 1 }); // BT.709
            c.set_u32(vui + off::VUI_TRANSFER, if hdr { 16 } else { 1 }); // BT.709
            c.set_u32(vui + off::VUI_MATRIX, if hdr { 9 } else { 6 }); // BT.601（SMPTE 170M）
        }

        let codec_guid = self.codec.guid();
        let cfg_ptr = self.config.as_mut_ptr();
        let ip = &mut self.init;
        ip.set_guid(off::IP_ENCODE_GUID, &codec_guid);
        ip.set_guid(off::IP_PRESET_GUID, &PRESET_P2);
        ip.set_u32(off::IP_WIDTH, self.width);
        ip.set_u32(off::IP_HEIGHT, self.height);
        ip.set_u32(off::IP_DAR_W, self.width);
        ip.set_u32(off::IP_DAR_H, self.height);
        ip.set_u32(off::IP_FPS_NUM, self.fps);
        ip.set_u32(off::IP_FPS_DEN, 1);
        ip.set_u32(off::IP_ASYNC, 0); // 同步：交一帧、等它编完就拿结果
        ip.set_u32(off::IP_PTD, 1); // 帧类型由编码器自己定
        ip.set_ptr(off::IP_CONFIG, cfg_ptr);
        ip.set_u32(off::IP_MAX_W, self.width);
        ip.set_u32(off::IP_MAX_H, self.height);
        ip.set_u32(off::IP_TUNING, TUNING_ULTRA_LOW_LATENCY);
        let st = unsafe { (self.api.initialize)(self.enc, self.init.as_mut_ptr()) };
        if st != NV_ENC_SUCCESS {
            return Err(self.err("初始化", st));
        }
        let mut cb = Blob::<{ off::CB_SIZE }>::new(self.api.ver.create_bitstream());
        let st = unsafe { (self.api.create_bitstream)(self.enc, cb.as_mut_ptr()) };
        if st != NV_ENC_SUCCESS {
            return Err(self.err("建输出缓冲", st));
        }
        self.bitstream = cb.ptr(off::CB_BUFFER);
        Ok(())
    }

    /// 固定码率；码率缓冲按 1.5 帧算：够关键帧用，又不至于攒出延迟
    fn apply_rate(c: &mut Blob<{ off::CFG_SIZE }>, kbps: u32, fps: u32) {
        let bps = kbps.max(100).saturating_mul(1000);
        let vbv = (bps as u64 * 3 / 2 / fps.max(1) as u64).min(u32::MAX as u64) as u32;
        c.set_u32(off::CFG_RC + off::RC_AVG_BITRATE, bps);
        c.set_u32(off::CFG_RC + off::RC_MAX_BITRATE, bps);
        c.set_u32(off::CFG_RC + off::RC_VBV_SIZE, vbv);
        c.set_u32(off::CFG_RC + off::RC_VBV_INIT, vbv);
    }

    pub fn name(&self) -> String {
        format!(
            "NVIDIA NVENC 直连（{}{}{}）",
            self.codec.label(),
            if self.chroma444 { " 4:4:4 真彩" } else { "" },
            if self.hdr.is_some() { " 10 位 HDR" } else { "" }
        )
    }

    /// 运行中改码率（不重建、不出关键帧）
    pub fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        Self::apply_rate(&mut self.config, kbps, self.fps);
        let mut rp = Blob::<{ off::RP_SIZE }>::new(self.api.ver.reconfig());
        rp.0[off::RP_INIT..off::RP_INIT + off::IP_SIZE].copy_from_slice(&self.init.0);
        // 初始化参数里的设置指针还指着 self.config（地址没变，已经改好了）
        let st = unsafe { (self.api.reconfigure)(self.enc, rp.as_mut_ptr()) };
        if st != NV_ENC_SUCCESS {
            return Err(self.err("改码率", st));
        }
        Ok(())
    }

    /// 编一帧。tex：本编码器尺寸的 BGRA 纹理（HDR 时是 P010 纹理；和建编码会话的是同一个 D3D 设备）
    pub fn encode(&mut self, tex: &ID3D11Texture2D, force_key: bool) -> Result<Option<Encoded>> {
        let reg = self.register(tex)?;
        let api = self.api;
        let mut mi = Blob::<{ off::MI_SIZE }>::new(api.ver.map_input());
        mi.set_ptr(off::MI_REGISTERED, reg);
        let st = unsafe { (api.map_input)(self.enc, mi.as_mut_ptr()) };
        if st != NV_ENC_SUCCESS {
            return Err(self.err("映射输入", st));
        }
        let mapped = mi.ptr(off::MI_MAPPED);
        let fmt = mi.u32(off::MI_FORMAT);
        let r = self.encode_mapped(mapped, fmt, force_key);
        unsafe { (api.unmap_input)(self.enc, mapped) };
        r
    }

    fn encode_mapped(&mut self, mapped: *mut c_void, fmt: u32, force_key: bool) -> Result<Option<Encoded>> {
        let api = self.api;
        let mut pp = Blob::<{ off::PP_SIZE }>::new(api.ver.pic_params());
        pp.set_u32(off::PP_WIDTH, self.width);
        pp.set_u32(off::PP_HEIGHT, self.height);
        pp.set_u32(off::PP_PITCH, self.width);
        pp.set_u32(off::PP_FLAGS, if force_key { PIC_FLAG_FORCEIDR | PIC_FLAG_OUTPUT_SPSPPS } else { 0 });
        pp.set_u32(off::PP_FRAME_IDX, self.frame as u32);
        pp.set_u64(off::PP_TIMESTAMP, self.frame);
        pp.set_ptr(off::PP_INPUT, mapped);
        pp.set_ptr(off::PP_OUTPUT, self.bitstream);
        pp.set_u32(off::PP_FORMAT, if fmt != 0 { fmt } else { self.in_format() });
        // HDR：关键帧上带显示器参数（母版显示器色域亮度、内容亮度）。数组要活到 encode_picture 返回
        let meta: Vec<(u32, Vec<u8>)> = match (&self.hdr, force_key, self.codec) {
            (Some(m), true, NvCodec::H265) => m.hevc_sei().into(),
            (Some(m), true, NvCodec::Av1) => m.av1_obu().into(),
            _ => Vec::new(),
        };
        // NV_ENC_SEI_PAYLOAD：长度（4）、类型（4）、数据指针（8）
        let mut arr = vec![0u8; meta.len() * 16];
        for (i, (ty, data)) in meta.iter().enumerate() {
            arr[i * 16..i * 16 + 4].copy_from_slice(&(data.len() as u32).to_ne_bytes());
            arr[i * 16 + 4..i * 16 + 8].copy_from_slice(&ty.to_ne_bytes());
            arr[i * 16 + 8..i * 16 + 16].copy_from_slice(&(data.as_ptr() as usize as u64).to_ne_bytes());
        }
        if !meta.is_empty() {
            let (cnt, at) = if self.codec == NvCodec::Av1 { (off::PP_AV1_OBU_CNT, off::PP_AV1_OBU_ARR) } else { (off::PP_HEVC_SEI_CNT, off::PP_HEVC_SEI_ARR) };
            pp.set_u32(cnt, meta.len() as u32);
            pp.set_ptr(at, arr.as_mut_ptr() as *mut c_void);
        }
        pp.set_u32(off::PP_STRUCT, PIC_STRUCT_FRAME);
        self.frame += 1;
        let st = unsafe { (api.encode_picture)(self.enc, pp.as_mut_ptr()) };
        if st == NV_ENC_ERR_NEED_MORE_INPUT {
            return Ok(None); // 没有 B 帧时不会出现；出现了就等下一帧
        }
        if st != NV_ENC_SUCCESS {
            return Err(self.err("编码", st));
        }
        let mut lb = Blob::<{ off::LB_SIZE }>::new(api.ver.lock_bitstream());
        lb.set_ptr(off::LB_OUTPUT, self.bitstream);
        let st = unsafe { (api.lock_bitstream)(self.enc, lb.as_mut_ptr()) };
        if st != NV_ENC_SUCCESS {
            return Err(self.err("取码流", st));
        }
        let len = lb.u32(off::LB_BYTES) as usize;
        let p = lb.ptr(off::LB_PTR) as *const u8;
        let data = if p.is_null() || len == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(p, len) }.to_vec() };
        let pic = lb.u32(off::LB_PIC_TYPE);
        unsafe { (api.unlock_bitstream)(self.enc, self.bitstream) };
        if data.is_empty() {
            return Ok(None);
        }
        Ok(Some(Encoded { data, key: pic == PIC_TYPE_IDR || pic == PIC_TYPE_I }))
    }

    fn in_format(&self) -> u32 {
        if self.hdr.is_some() { BUFFER_FORMAT_YUV420_10BIT } else { BUFFER_FORMAT_ARGB }
    }

    fn register(&mut self, tex: &ID3D11Texture2D) -> Result<*mut c_void> {
        let k = tex.as_raw() as usize;
        if let Some((r, _)) = self.registered.get(&k) {
            return Ok(*r);
        }
        // 换过纹理（尺寸变了等）：旧的登记不再用，先撤掉，免得越攒越多
        if self.registered.len() >= 8 {
            self.unregister_all();
        }
        let mut rr = Blob::<{ off::RR_SIZE }>::new(self.api.ver.register_resource());
        rr.set_u32(off::RR_TYPE, 0); // DirectX
        rr.set_u32(off::RR_WIDTH, self.width);
        rr.set_u32(off::RR_HEIGHT, self.height);
        rr.set_u32(off::RR_PITCH, 0);
        rr.set_ptr(off::RR_RESOURCE, tex.as_raw());
        rr.set_u32(off::RR_FORMAT, self.in_format());
        rr.set_u32(off::RR_USAGE, 0); // 输入画面
        let st = unsafe { (self.api.register_resource)(self.enc, rr.as_mut_ptr()) };
        if st != NV_ENC_SUCCESS {
            return Err(self.err("登记输入纹理", st));
        }
        let r = rr.ptr(off::RR_REGISTERED);
        self.registered.insert(k, (r, tex.clone()));
        Ok(r)
    }

    fn unregister_all(&mut self) {
        for (_, (r, _)) in self.registered.drain() {
            unsafe { (self.api.unregister_resource)(self.enc, r) };
        }
    }
}

impl Drop for NvEncoder {
    fn drop(&mut self) {
        self.unregister_all();
        unsafe {
            if !self.bitstream.is_null() {
                (self.api.destroy_bitstream)(self.enc, self.bitstream);
            }
            (self.api.destroy_encoder)(self.enc);
        }
    }
}
