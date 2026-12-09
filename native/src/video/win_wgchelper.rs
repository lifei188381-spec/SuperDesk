//! 以登录用户身份运行的 WGC 采集辅助进程。
//!
//! 被控端的采集 / 工作进程是 SYSTEM 身份（服务拉起），而 Windows.Graphics.Capture 在 SYSTEM 进程里直接报“不支持”
//! （winserver 实测：同一台机器以登录用户身份跑 57.5 帧，SYSTEM 进程里 IsSupported 为 false）。
//! 需要 WGC 时（桌面复制只交出一半的帧，见 DdaCapture::try_wgc）的做法按代价从低到高试：
//! 1. 本进程直接建（被控端以普通用户身份运行时就行）；
//! 2. 采集线程临时模拟登录用户身份再建（with_user）——要真能出帧才算数，3 秒不出帧就当不行；
//! 3. 用登录用户的令牌在本会话里拉起同一个程序的辅助进程（`--wgc-helper`）：它在同一块显卡上用 WGC 取帧，
//!    拷进三张跨进程共享的纹理（NT 句柄 + 键控互斥），经标准输出告诉工作进程“第几代纹理、哪一张”；
//!    工作进程把句柄复制过来（它是父进程，有对方进程的完整权限，不用另设安全描述符），在自己的设备上打开，
//!    再拷进现有流水线用的纹理。辅助进程读到标准输入关闭（工作进程退出 / 不要了）就退出。
//! 都不行（没人登录、锁屏、安全桌面……）就留在桌面复制。
//!
//! 辅助进程标准输出的行：`R 说明`（建好了）、`T 代 宽 高 句柄0 句柄1 句柄2`（新一组共享纹理）、`F 代 序号`（这张有新画面）、`E 原因`（出错退出）。
//! 标准输入的行：`C 0|1`（画面里带不带指针）。
use super::*;
use std::io::{BufRead, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::mpsc;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, DuplicateHandle, SetHandleInformation, DUPLICATE_SAME_ACCESS, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device1, D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX, D3D11_RESOURCE_MISC_SHARED_NTHANDLE};
use windows::Win32::Graphics::Dxgi::{IDXGIKeyedMutex, IDXGIResource1, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE};
use windows::Win32::Security::{ImpersonateLoggedOnUser, IsWellKnownSid, RevertToSelf, GetTokenInformation, TokenUser, WinLocalSystemSid, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSQueryUserToken};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetCurrentProcessId, OpenProcessToken, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

/// 共享纹理几张轮着用
const SLOTS: usize = 3;

/// 本进程是不是 SYSTEM 身份
pub(super) fn running_as_system() -> bool {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut buf = vec![0u8; 256];
        let mut n = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), buf.len() as u32, &mut n).is_ok();
        let _ = CloseHandle(tok);
        ok && IsWellKnownSid((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid, WinLocalSystemSid).as_bool()
    }
}

/// 本会话登录用户的令牌（只有 SYSTEM 身份拿得到；没人登录时报错）
fn user_token() -> Result<HANDLE> {
    unsafe {
        let mut sid = 0u32;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut sid)?;
        let mut t = HANDLE::default();
        WTSQueryUserToken(sid, &mut t).map_err(|e| anyhow!("拿不到会话 {sid} 登录用户的令牌（没人登录？）：{e}"))?;
        Ok(t)
    }
}

/// 本进程身份的一句话说明（自检用）
pub(super) fn identity() -> String {
    let mut sid = 0u32;
    let _ = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut sid) };
    let who = if running_as_system() { "SYSTEM 身份".to_string() } else { format!("用户 {}", std::env::var("USERNAME").unwrap_or_default()) };
    format!("{who}，会话 {sid}")
}

/// 本线程临时模拟登录用户身份做一件事。外层 Err：模拟不了（没人登录等）；内层是 f 自己的结果
pub(super) fn with_user<T>(f: impl FnOnce() -> Result<T>) -> Result<Result<T>> {
    let tok = user_token()?;
    unsafe {
        let r = ImpersonateLoggedOnUser(tok);
        let _ = CloseHandle(tok);
        r.context("模拟登录用户身份")?;
        let out = f();
        let _ = RevertToSelf();
        Ok(out)
    }
}

/// 键控互斥：拿到返回 true（超时 / 失败返回 false。不用封装好的 AcquireSync：它把“超时”这个成功码当成功）
unsafe fn acquire(km: &IDXGIKeyedMutex, key: u64, ms: u32) -> bool {
    unsafe { (Interface::vtable(km).AcquireSync)(Interface::as_raw(km), key, ms).0 == 0 }
}

/// 按需（尺寸不对时）新建一张普通的 BGRA 纹理，可做渲染目标和着色器输入
pub(super) fn ensure_tex(device: &ID3D11Device, dst: &mut Option<ID3D11Texture2D>, w: u32, h: u32) -> Result<ID3D11Texture2D> {
    if let Some(t) = dst {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { t.GetDesc(&mut d) };
        if (d.Width, d.Height) == (w, h) {
            return Ok(t.clone());
        }
    }
    let d = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { device.CreateTexture2D(&d, None, Some(&mut t))? };
    let t = t.ok_or_else(|| anyhow!("建纹理失败"))?;
    *dst = Some(t.clone());
    Ok(t)
}

// ---------------- 工作进程这边 ----------------

enum Msg {
    Ready(String),
    Tex(u32, u32, u32, Vec<usize>),
    Frame(u32, usize),
    Err(String),
    Dead,
}

pub(super) struct Helper {
    proc: HANDLE,
    stdin: std::fs::File,
    rx: mpsc::Receiver<Msg>,
    tex: Vec<(ID3D11Texture2D, IDXGIKeyedMutex)>,
    gen: u32,
    size: (u32, u32),
    pub note: String,
}

fn pipe() -> Result<(HANDLE, HANDLE)> {
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: true.into() };
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    unsafe { CreatePipe(&mut r, &mut w, Some(&sa), 0) }.context("建管道")?;
    Ok((r, w))
}

impl Helper {
    /// 以登录用户身份拉起辅助进程，等它建好 WGC（最多 5 秒）。luid：工作进程设备所在显卡；device：显示器设备名
    pub fn spawn(luid: u64, device: &str, cursor: bool) -> Result<Self> {
        let tok = user_token()?;
        let exe = std::env::current_exe().context("找不到本程序路径")?;
        let mut cmd: Vec<u16> = format!("\"{}\" --wgc-helper {luid:x} \"{device}\" {}", exe.display(), cursor as u8).encode_utf16().chain(std::iter::once(0)).collect();
        let mut desktop: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();
        let (in_r, in_w) = pipe()?;
        let (out_r, out_w) = pipe()?;
        let mut pi = PROCESS_INFORMATION::default();
        let created = unsafe {
            let _ = SetHandleInformation(in_w, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            let _ = SetHandleInformation(out_r, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            let si = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(desktop.as_mut_ptr()),
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: in_r,
                hStdOutput: out_w,
                hStdError: out_w,
                ..Default::default()
            };
            let r = CreateProcessAsUserW(Some(tok), PCWSTR::null(), Some(PWSTR(cmd.as_mut_ptr())), None, None, true, CREATE_NO_WINDOW, None, None, &si, &mut pi);
            let _ = CloseHandle(in_r);
            let _ = CloseHandle(out_w);
            let _ = CloseHandle(tok);
            r
        };
        let (stdin, stdout) = unsafe { (std::fs::File::from_raw_handle(in_w.0 as _), std::fs::File::from_raw_handle(out_r.0 as _)) };
        created.context("以登录用户身份启动采集辅助进程")?;
        unsafe {
            let _ = CloseHandle(pi.hThread);
        }
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new().name("wgc-helper-rx".into()).spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let mut it = line.split_whitespace();
                let num = |s: Option<&str>| s.and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
                let m = match it.next() {
                    Some("R") => Msg::Ready(line[1..].trim().to_string()),
                    Some("E") => Msg::Err(line[1..].trim().to_string()),
                    Some("T") => {
                        let (g, w, h) = (num(it.next()) as u32, num(it.next()) as u32, num(it.next()) as u32);
                        Msg::Tex(g, w, h, it.map(|v| v.parse::<usize>().unwrap_or(0)).collect())
                    }
                    Some("F") => Msg::Frame(num(it.next()) as u32, num(it.next())),
                    _ => continue,
                };
                if tx.send(m).is_err() {
                    return;
                }
            }
            let _ = tx.send(Msg::Dead);
        })?;
        let mut h = Self { proc: pi.hProcess, stdin, rx, tex: Vec::new(), gen: 0, size: (0, 0), note: String::new() };
        match h.rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Msg::Ready(n)) => {
                h.note = format!("登录用户身份的辅助进程 {}：{n}", pi.dwProcessId);
                Ok(h)
            }
            Ok(Msg::Err(e)) => bail!("辅助进程报错：{e}"),
            Ok(_) | Err(_) => bail!("辅助进程 5 秒内没有建好 WGC"),
        }
    }

    pub fn set_cursor(&mut self, on: bool) {
        let _ = writeln!(self.stdin, "C {}", on as u8);
    }

    /// 有新画面就拷进 dst(宽, 高) 给的纹理，返回画面尺寸；辅助进程退出 / 出错返回 Err
    pub fn copy_next(&mut self, device: &ID3D11Device, ctx: &ID3D11DeviceContext, dst: impl FnOnce(u32, u32) -> Result<ID3D11Texture2D>) -> Result<Option<(u32, u32)>> {
        if unsafe { WaitForSingleObject(self.proc, 0) } == WAIT_OBJECT_0 {
            bail!("辅助进程退出了");
        }
        let mut slots = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(Msg::Tex(g, w, h, handles)) => {
                    let d1: ID3D11Device1 = device.cast()?;
                    let mut tex = Vec::new();
                    for v in handles {
                        unsafe {
                            let mut hd = HANDLE::default();
                            DuplicateHandle(self.proc, HANDLE(v as _), GetCurrentProcess(), &mut hd, 0, false, DUPLICATE_SAME_ACCESS).context("复制共享纹理句柄")?;
                            let t: Result<ID3D11Texture2D> = d1.OpenSharedResource1(hd).context("打开共享纹理");
                            let _ = CloseHandle(hd);
                            let t = t?;
                            let km: IDXGIKeyedMutex = t.cast()?;
                            tex.push((t, km));
                        }
                    }
                    (self.tex, self.gen, self.size) = (tex, g, (w, h));
                    slots.clear();
                }
                Ok(Msg::Frame(g, s)) if g == self.gen && s < self.tex.len() => slots.push(s),
                Ok(Msg::Frame(..)) | Ok(Msg::Ready(_)) => {}
                Ok(Msg::Err(e)) => bail!("辅助进程报错：{e}"),
                Ok(Msg::Dead) | Err(mpsc::TryRecvError::Disconnected) => bail!("辅助进程退出了"),
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        let Some(&last) = slots.last() else { return Ok(None) };
        // 来不及拷的旧帧：把那张还给辅助进程，它才能接着用
        for &s in &slots[..slots.len() - 1] {
            if s != last {
                let km = &self.tex[s].1;
                unsafe {
                    if acquire(km, 1, 0) {
                        let _ = km.ReleaseSync(0);
                    }
                }
            }
        }
        let (t, km) = self.tex[last].clone();
        unsafe {
            if !acquire(&km, 1, 50) {
                return Ok(None);
            }
            let r = dst(self.size.0, self.size.1).map(|d| ctx.CopyResource(&d, &t));
            let _ = km.ReleaseSync(0);
            r?;
        }
        Ok(Some(self.size))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        unsafe {
            let _ = TerminateProcess(self.proc, 0);
            let _ = CloseHandle(self.proc);
        }
    }
}

// ---------------- 辅助进程这边（`--wgc-helper 显卡LUID 显示器设备名 指针0/1`） ----------------

pub(super) fn helper_main(args: &[String]) {
    let mut out = std::io::stdout();
    let fail = |out: &mut std::io::Stdout, e: anyhow::Error| {
        let _ = writeln!(out, "E {}", format!("{e:#}").replace('\n', " "));
        let _ = out.flush();
        std::process::exit(1);
    };
    let luid = args.first().and_then(|s| u64::from_str_radix(s, 16).ok()).unwrap_or(0);
    let name = args.get(1).cloned().unwrap_or_default();
    let cursor = args.get(2).is_some_and(|s| s == "1");
    prepare_thread();
    let (device, context, monitor) = match open_output(luid, &name) {
        Ok(v) => v,
        Err(e) => return fail(&mut out, e),
    };
    let mut w = match win_wgcfast::WgcFast::new(&device, monitor, cursor) {
        Ok(w) => w,
        Err(e) => return fail(&mut out, e),
    };
    let _ = writeln!(out, "R {}", w.note);
    let _ = out.flush();
    // 标准输入：指针开关；读到结尾（工作进程退出或不要了）就退出
    let (ctx_tx, ctx_rx) = mpsc::channel::<bool>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Some(v) = line.strip_prefix("C ") {
                let _ = ctx_tx.send(v.trim() == "1");
            }
        }
        std::process::exit(0);
    });
    let mut ring: Vec<(ID3D11Texture2D, IDXGIKeyedMutex)> = Vec::new();
    let (mut gen, mut size, mut next) = (0u32, (0u32, 0u32), 0usize);
    loop {
        while let Ok(on) = ctx_rx.try_recv() {
            w.set_cursor(on);
        }
        let Some((frame, tex)) = w.try_frame() else {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        };
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut d) };
        if (d.Width, d.Height) != size || ring.is_empty() {
            match make_ring(&device, d.Width, d.Height) {
                Ok((r, handles)) => {
                    gen += 1;
                    (ring, size, next) = (r, (d.Width, d.Height), 0);
                    let hs: Vec<String> = handles.iter().map(|h| (h.0 as usize).to_string()).collect();
                    if writeln!(out, "T {gen} {} {} {}", d.Width, d.Height, hs.join(" ")).and_then(|_| out.flush()).is_err() {
                        std::process::exit(0);
                    }
                }
                Err(e) => return fail(&mut out, e),
            }
        }
        // 找一张工作进程已经还回来的（键 0），拷进去交给它（键 1）；都被占着就丢掉这一帧
        let mut sent = None;
        for k in 0..SLOTS {
            let s = (next + k) % SLOTS;
            let (t, km) = &ring[s];
            unsafe {
                if acquire(km, 0, 0) {
                    context.CopyResource(t, &tex);
                    let _ = km.ReleaseSync(1);
                    sent = Some(s);
                    break;
                }
            }
        }
        let _ = frame.Close();
        if let Some(s) = sent {
            next = (s + 1) % SLOTS;
            if writeln!(out, "F {gen} {s}").and_then(|_| out.flush()).is_err() {
                std::process::exit(0);
            }
        }
    }
}

/// 在 LUID 对得上的显卡上找到这块显示器，建设备
fn open_output(luid: u64, name: &str) -> Result<(ID3D11Device, ID3D11DeviceContext, windows::Win32::Graphics::Gdi::HMONITOR)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut ai = 0;
        while let Ok(adapter) = factory.EnumAdapters1(ai) {
            ai += 1;
            let d = adapter.GetDesc1()?;
            let l = ((d.AdapterLuid.HighPart as u32 as u64) << 32) | d.AdapterLuid.LowPart as u64;
            if luid != 0 && l != luid {
                continue;
            }
            let mut oi = 0;
            while let Ok(output) = adapter.EnumOutputs(oi) {
                oi += 1;
                let Ok(od) = output.GetDesc() else { continue };
                let n = String::from_utf16_lossy(&od.DeviceName[..od.DeviceName.iter().position(|&c| c == 0).unwrap_or(32)]);
                if !n.eq_ignore_ascii_case(name) {
                    continue;
                }
                let (mut dev, mut ctx) = (None, None);
                D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))?;
                return Ok((dev.ok_or_else(|| anyhow!("没有设备"))?, ctx.ok_or_else(|| anyhow!("没有上下文"))?, od.Monitor));
            }
            // 指定了 LUID 却在这块显卡上找不到（虚拟显示器挂在别的适配器下）：在所有显卡里按名字再找，设备仍建在指定的显卡上
            if luid != 0 {
                for (_, a2, o2) in all_outputs(&factory) {
                    let Ok(od) = o2.GetDesc() else { continue };
                    let n = String::from_utf16_lossy(&od.DeviceName[..od.DeviceName.iter().position(|&c| c == 0).unwrap_or(32)]);
                    if n.eq_ignore_ascii_case(name) {
                        let _ = a2;
                        let (mut dev, mut ctx) = (None, None);
                        D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))?;
                        return Ok((dev.ok_or_else(|| anyhow!("没有设备"))?, ctx.ok_or_else(|| anyhow!("没有上下文"))?, od.Monitor));
                    }
                }
            }
        }
        bail!("找不到显示器 {name}（显卡 LUID {luid:x}）")
    }
}

fn all_outputs(factory: &IDXGIFactory1) -> Vec<(u32, IDXGIAdapter1, IDXGIOutput1)> {
    let mut v = Vec::new();
    unsafe {
        let mut ai = 0;
        while let Ok(a) = factory.EnumAdapters1(ai) {
            let mut oi = 0;
            while let Ok(o) = a.EnumOutputs(oi) {
                oi += 1;
                if let Ok(o1) = o.cast::<IDXGIOutput1>() {
                    v.push((ai, a.clone(), o1));
                }
            }
            ai += 1;
        }
    }
    v
}

/// 三张跨进程共享的 BGRA 纹理（NT 句柄 + 键控互斥），返回纹理和句柄（句柄留在本进程里，工作进程复制过去）
fn make_ring(device: &ID3D11Device, w: u32, h: u32) -> Result<(Vec<(ID3D11Texture2D, IDXGIKeyedMutex)>, Vec<HANDLE>)> {
    let d = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0) as u32,
    };
    let (mut ring, mut handles) = (Vec::new(), Vec::new());
    for _ in 0..SLOTS {
        let mut t = None;
        unsafe { device.CreateTexture2D(&d, None, Some(&mut t)).context("建共享纹理")? };
        let t = t.ok_or_else(|| anyhow!("建共享纹理失败"))?;
        let h = unsafe { t.cast::<IDXGIResource1>()?.CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0, PCWSTR::null()) }.context("建共享句柄")?;
        ring.push((t.clone(), t.cast()?));
        handles.push(h);
    }
    Ok((ring, handles))
}
