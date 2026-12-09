//! `--capture-test [秒数]`：桌面复制取帧方式自检。对每块接在桌面上的显示器，轮流用几种取帧方式各跑几秒，
//! 打印实际拿到的帧率、其中带新画面的帧率、每帧含几次桌面更新、取帧调用的耗时，以及同一设备上另一个线程
//! （模拟编码线程）每次小操作要等多久——用来判断帧率减半是“桌面本身出帧慢”还是“取帧方式漏帧”，
//! 以及“等待式取帧会不会挡住编码线程”。
//! 可以在被控端会话进行中另开一个进程跑（同一块屏允许多个进程各自复制），这样测到的是带着编码负载的情况。
use super::*;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy)]
enum Mode {
    /// AcquireNextFrame(超时毫秒)
    Wait(u32),
    /// AcquireNextFrame(0)，没有就睡这么多毫秒再问（被控端显卡直编 / 直送时现在的做法）
    Poll(u64),
    /// 同上，但拿到的帧一直攥着，下次取帧前才释放（微软文档建议的做法）
    PollHold(u64),
}

impl Mode {
    fn label(self) -> String {
        match self {
            Mode::Wait(ms) => format!("等待式 超时{ms}ms"),
            Mode::Poll(ms) => format!("轮询 0+睡{ms}ms"),
            Mode::PollHold(ms) => format!("轮询 0+睡{ms}ms 下次才释放"),
        }
    }
}

const MODES: [Mode; 7] = [Mode::Wait(100), Mode::Wait(16), Mode::Wait(8), Mode::Wait(4), Mode::Poll(2), Mode::Poll(1), Mode::PollHold(2)];

/// 列出接在桌面上的显示输出：(设备名, 适配器, 输出)
fn outputs() -> Vec<(String, IDXGIAdapter1, IDXGIOutput1)> {
    let mut v = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return v };
        let mut ai = 0;
        while let Ok(adapter) = factory.EnumAdapters1(ai) {
            ai += 1;
            let mut oi = 0;
            while let Ok(output) = adapter.EnumOutputs(oi) {
                oi += 1;
                let Ok(desc) = output.GetDesc() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let Ok(o1) = output.cast::<IDXGIOutput1>() else { continue };
                let name = String::from_utf16_lossy(&desc.DeviceName[..desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(32)]);
                v.push((name, adapter.clone(), o1));
            }
        }
    }
    v
}

fn adapter_desc(a: &IDXGIAdapter1) -> String {
    unsafe {
        a.GetDesc1()
            .map(|d| {
                let n = String::from_utf16_lossy(&d.Description[..d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len())]);
                format!("{n}，LUID {:x}", ((d.AdapterLuid.HighPart as u32 as u64) << 32) | d.AdapterLuid.LowPart as u64)
            })
            .unwrap_or_else(|_| "?".into())
    }
}

pub(super) fn run(secs: u64) {
    prepare_thread();
    crate::winutil::attach_input_desktop();
    // SYSTEM 身份的进程里 WGC 会报“不支持”（被控端工作进程就是 SYSTEM），所以先说清楚是以谁的身份在测
    println!(
        "本进程：{}；Windows.Graphics.Capture IsSupported = {}",
        win_wgchelper::identity(),
        GraphicsCaptureSession::IsSupported().map(|b| b.to_string()).unwrap_or_else(|e| format!("查询失败 {e}"))
    );
    let system = win_wgchelper::running_as_system();
    let outs = outputs();
    if outs.is_empty() {
        println!("没有接在桌面上的显示输出");
        return;
    }
    for (name, adapter, output) in outs {
        let mode_desc = unsafe { output.GetDesc() }
            .map(|d| format!("{}x{}", d.DesktopCoordinates.right - d.DesktopCoordinates.left, d.DesktopCoordinates.bottom - d.DesktopCoordinates.top))
            .unwrap_or_default();
        println!("== {name} {mode_desc}（{}）", adapter_desc(&adapter));
        let (mut device, mut context) = (None, None);
        let r = unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        let (Ok(()), Some(device), Some(context)) = (&r, device, context) else {
            println!("  建不起 D3D 设备：{r:?}");
            continue;
        };
        // 和被控端一样开多线程保护，旁路线程才测得出“取帧时占着设备锁”
        let _ = context.cast::<ID3D11Multithread>().map(|mt| unsafe { mt.SetMultithreadProtected(true) });
        for mode in MODES {
            let dupl = match unsafe { output.DuplicateOutput(&device) } {
                Ok(d) => d,
                Err(e) => {
                    println!("  建不起桌面复制：{e}");
                    break;
                }
            };
            let line = one(&device, &context, &dupl, mode, Duration::from_secs(secs));
            println!("  {:<24} {line}", mode.label());
            drop(dupl);
            std::thread::sleep(Duration::from_millis(300));
        }
        let Ok(od) = (unsafe { output.GetDesc() }) else { continue };
        let monitor = od.Monitor;
        let dur = Duration::from_secs(secs);
        for (label, how) in [("WGC 只拿帧（留在显卡上）", 0), ("WGC 拷到自己的纹理", 1), ("WGC 读回内存", 2)] {
            // 建不起来时分得清是“系统不支持”（IsSupported 为 false）、“按显示器建采集项”还是“开始采集”失败
            let line = match win_wgcfast::WgcFast::new(&device, monitor, false) {
                Ok(w) => wgc_one(&device, &context, w, how, dur),
                Err(e) => format!("建不起来：{e:#}"),
            };
            println!("  {label:<24} {line}");
            std::thread::sleep(Duration::from_millis(300));
        }
        // SYSTEM 身份时再测被控端会用的两条退路：模拟登录用户身份建、登录用户身份的辅助进程
        if system {
            let line = match win_wgchelper::with_user(|| win_wgcfast::WgcFast::new(&device, monitor, false)) {
                Ok(Ok(w)) => wgc_one(&device, &context, w, 1, dur),
                Ok(Err(e)) => format!("模拟身份后仍建不起来：{e:#}"),
                Err(e) => format!("模拟不了登录用户身份：{e:#}"),
            };
            println!("  {:<24} {line}", "WGC 模拟登录用户身份建");
            std::thread::sleep(Duration::from_millis(300));
            let luid = unsafe { adapter.GetDesc1() }.map(|d| ((d.AdapterLuid.HighPart as u32 as u64) << 32) | d.AdapterLuid.LowPart as u64).unwrap_or(0);
            let line = helper_one(&device, &context, luid, &name, dur);
            println!("  {:<24} {line}", "WGC 登录用户身份辅助进程");
        }
    }
    println!("说明（WGC）：帧间隔 = 相邻两帧 SystemRelativeTime 之差；开关 = 黄框 / 指针 / 最小出帧间隔是否设上");
    println!("说明：带新画面 = LastPresentTime 不为 0；每帧含更新 = 带新画面的帧平均 AccumulatedFrames；旁路 = 另一线程在同一设备上反复做小拷贝 + Flush，每次要等多久（被挡住时会变大）");
}

/// 一种取帧方式跑一段时间，返回一行统计
fn one(device: &ID3D11Device, context: &ID3D11DeviceContext, dupl: &IDXGIOutputDuplication, mode: Mode, dur: Duration) -> String {
    let stop = Arc::new(AtomicBool::new(false));
    let side = side_thread(device, context, &stop);
    let mut copy: Option<ID3D11Texture2D> = None;
    let (mut got, mut fresh, mut accum, mut calls, mut call_us) = (0u32, 0u32, 0u64, 0u32, 0u64);
    let mut held = false;
    let t0 = Instant::now();
    while t0.elapsed() < dur {
        if let Mode::PollHold(_) = mode {
            if held {
                unsafe {
                    let _ = dupl.ReleaseFrame();
                }
                held = false;
            }
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        let timeout = if let Mode::Wait(ms) = mode { ms } else { 0 };
        let tc = Instant::now();
        let r = unsafe { dupl.AcquireNextFrame(timeout, &mut info, &mut res) };
        call_us += tc.elapsed().as_micros() as u64;
        calls += 1;
        match r {
            Ok(()) => {
                got += 1;
                if info.LastPresentTime != 0 {
                    fresh += 1;
                    accum += info.AccumulatedFrames as u64;
                    // 和被控端一样拷一份到自己的纹理上
                    if let Some(tex) = res.and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
                        let mut d = D3D11_TEXTURE2D_DESC::default();
                        unsafe { tex.GetDesc(&mut d) };
                        if copy.is_none() {
                            d.BindFlags = 0;
                            d.MiscFlags = 0;
                            d.Usage = D3D11_USAGE_DEFAULT;
                            let mut t = None;
                            unsafe {
                                let _ = device.CreateTexture2D(&d, None, Some(&mut t));
                            }
                            copy = t;
                        }
                        if let Some(c) = &copy {
                            unsafe { context.CopyResource(c, &tex) };
                        }
                    }
                }
                match mode {
                    Mode::PollHold(_) => held = true,
                    _ => unsafe {
                        let _ = dupl.ReleaseFrame();
                    },
                }
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => match mode {
                Mode::Poll(ms) | Mode::PollHold(ms) => std::thread::sleep(Duration::from_millis(ms)),
                Mode::Wait(_) => {}
            },
            Err(e) => {
                stop.store(true, Ordering::Relaxed);
                let _ = side.join();
                return format!("取帧出错：{e}");
            }
        }
    }
    if held {
        unsafe {
            let _ = dupl.ReleaseFrame();
        }
    }
    stop.store(true, Ordering::Relaxed);
    let (sn, savg, smax) = side.join().unwrap_or((0, 0.0, 0.0));
    let s = t0.elapsed().as_secs_f64();
    format!(
        "取到 {:.1} 帧/秒，带新画面 {:.1} 帧/秒，每帧含更新 {:.2} 次（合计桌面更新 {:.1} 次/秒），取帧调用 {:.0} 次/秒 平均 {:.2}ms｜旁路 {} 次 平均 {:.2}ms 最长 {:.1}ms",
        got as f64 / s,
        fresh as f64 / s,
        if fresh > 0 { accum as f64 / fresh as f64 } else { 0.0 },
        accum as f64 / s,
        calls as f64 / s,
        if calls > 0 { call_us as f64 / calls as f64 / 1000.0 } else { 0.0 },
        sn,
        savg,
        smax
    )
}

/// 旁路线程：模拟编码线程在同一设备上干小活（小拷贝 + Flush），返回（次数，平均毫秒，最长毫秒）
fn side_thread(device: &ID3D11Device, context: &ID3D11DeviceContext, stop: &Arc<AtomicBool>) -> std::thread::JoinHandle<(u32, f64, f64)> {
        let (dev, ctx, stop) = (device.clone(), context.clone(), stop.clone());
        std::thread::spawn(move || -> (u32, f64, f64) {
            let mk = || -> Option<ID3D11Texture2D> {
                let d = D3D11_TEXTURE2D_DESC {
                    Width: 64,
                    Height: 64,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t = None;
                unsafe { dev.CreateTexture2D(&d, None, Some(&mut t)).ok()? };
                t
            };
            let (Some(a), Some(b)) = (mk(), mk()) else { return (0, 0.0, 0.0) };
            let (mut n, mut sum, mut max) = (0u32, 0f64, 0f64);
            while !stop.load(Ordering::Relaxed) {
                let t = Instant::now();
                unsafe {
                    ctx.CopyResource(&b, &a);
                    ctx.Flush();
                }
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                (n, sum, max) = (n + 1, sum + ms, max.max(ms));
                std::thread::sleep(Duration::from_millis(2));
            }
            (n, if n > 0 { sum / n as f64 } else { 0.0 }, max)
        })
}

/// 辅助进程（登录用户身份的 WGC）跑一段时间：共享纹理拷到本进程的纹理里，和被控端的做法一样
fn helper_one(device: &ID3D11Device, context: &ID3D11DeviceContext, luid: u64, name: &str, dur: Duration) -> String {
    let mut h = match win_wgchelper::Helper::spawn(luid, name, false) {
        Ok(h) => h,
        Err(e) => return format!("建不起来：{e:#}"),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let side = side_thread(device, context, &stop);
    let (mut dst, mut got, mut err) = (None, 0u32, None);
    let t0 = Instant::now();
    while t0.elapsed() < dur {
        match h.copy_next(device, context, |w, ht| win_wgchelper::ensure_tex(device, &mut dst, w, ht)) {
            Ok(Some(_)) => got += 1,
            Ok(None) => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => {
                err = Some(format!("{e:#}"));
                break;
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
    let (sn, savg, smax) = side.join().unwrap_or((0, 0.0, 0.0));
    let s = t0.elapsed().as_secs_f64();
    format!(
        "取到 {:.1} 帧/秒｜旁路 {sn} 次 平均 {savg:.2}ms 最长 {smax:.1}ms｜{}{}",
        got as f64 / s,
        h.note,
        err.map(|e| format!("｜中途出错：{e}")).unwrap_or_default()
    )
}

/// WGC 跑一段时间：how 0 = 只拿帧马上还，1 = 拷到自己的纹理，2 = 拷到暂存纹理并读回内存
fn wgc_one(device: &ID3D11Device, context: &ID3D11DeviceContext, mut w: win_wgcfast::WgcFast, how: u32, dur: Duration) -> String {
    let stop = Arc::new(AtomicBool::new(false));
    let side = side_thread(device, context, &stop);
    let (mut got, mut gaps, mut gap_sum, mut gap_max, mut last) = (0u32, 0u32, 0f64, 0f64, None::<i64>);
    let mut copy: Option<ID3D11Texture2D> = None;
    let t0 = Instant::now();
    while t0.elapsed() < dur {
        let Some((frame, tex)) = w.try_frame() else {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        };
        got += 1;
        if let Ok(t) = frame.SystemRelativeTime() {
            if let Some(l) = last {
                let ms = (t.Duration - l) as f64 / 10_000.0;
                (gaps, gap_sum, gap_max) = (gaps + 1, gap_sum + ms, gap_max.max(ms));
            }
            last = Some(t.Duration);
        }
        if how > 0 {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { tex.GetDesc(&mut d) };
            if copy.is_none() {
                d.BindFlags = 0;
                d.MiscFlags = 0;
                if how == 2 {
                    d.Usage = D3D11_USAGE_STAGING;
                    d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                } else {
                    d.Usage = D3D11_USAGE_DEFAULT;
                }
                let mut t = None;
                unsafe {
                    let _ = device.CreateTexture2D(&d, None, Some(&mut t));
                }
                copy = t;
            }
            if let Some(c) = &copy {
                unsafe {
                    context.CopyResource(c, &tex);
                    if how == 2 {
                        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                        if context.Map(c, 0, D3D11_MAP_READ, 0, Some(&mut m)).is_ok() {
                            context.Unmap(c, 0);
                        }
                    }
                }
            }
        }
        let _ = frame.Close();
    }
    stop.store(true, Ordering::Relaxed);
    let (sn, savg, smax) = side.join().unwrap_or((0, 0.0, 0.0));
    let s = t0.elapsed().as_secs_f64();
    format!(
        "取到 {:.1} 帧/秒，帧间隔平均 {:.1}ms 最长 {:.1}ms｜旁路 {sn} 次 平均 {savg:.2}ms 最长 {smax:.1}ms｜开关：{}",
        got as f64 / s,
        if gaps > 0 { gap_sum / gaps as f64 } else { 0.0 },
        gap_max,
        w.note
    )
}
