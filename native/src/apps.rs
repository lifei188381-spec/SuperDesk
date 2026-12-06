//! 常用软件快捷启动：控制端在远控画面的标题栏里打开“应用”面板，列出这台电脑上可以启动的软件，点一下就在这台电脑上打开。
//!
//! 协议走输入数据通道（session.rs 里转过来）：
//!   控制端 `{t:"apps", refresh?:bool}` → 本机分几条回 `{t:"apps", list:[{id,name,icon}], part, last}`
//!     （icon 是 48px PNG 的 base64；一条消息控制在 ~48KB 以内，免得超过数据通道的单条上限）
//!   控制端 `{t:"launch", id}` → 本机回 `{t:"launched", id, name, ok, err?}`
//!
//! - Windows：扫开始菜单（所有用户 + 当前登录用户的 `Start Menu\Programs`）下的 .lnk。被控端的工作进程是以 SYSTEM 身份
//!   跑在用户会话里的，所以“当前用户”的开始菜单要用登录用户的令牌去取；启动时也用登录用户的令牌起 explorer.exe 去打开
//!   快捷方式（相当于用户自己双击），不会以 SYSTEM 身份把软件开起来。没有登录用户（停在登录界面）时不启动。
//! - macOS：扫 /Applications、/Applications/Utilities、/System/Applications（含 Utilities）、~/Applications 下的 .app，
//!   名字用系统显示名（中文系统下是中文名），图标用 NSWorkspace 取。被控端本来就以登录用户身份运行，用 `open` 启动。
//!
//! 扫描结果缓存 10 分钟；控制端点“刷新”时重扫。只接受缓存列表里有的 id，不会按控制端给的任意路径去启动。
use base64::Engine;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct App {
    pub id: String,
    pub name: String,
    /// 48px PNG 的 base64（取不到图标为空）
    pub icon: String,
    pub path: PathBuf,
}

const ICON: u32 = 48;
static CACHE: Mutex<Option<(Instant, Arc<Vec<App>>)>> = Mutex::new(None);

pub(crate) fn id_of(path: &std::path::Path) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(path.to_string_lossy().as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// 按路径取 48px 图标（PNG 的 base64，取不到是空串），进程内按路径缓存。
/// “正在运行的应用”列表（winplace.rs）用：macOS 给 .app 的路径，Windows 给 exe 的路径
pub(crate) fn icon_cached(path: &std::path::Path) -> String {
    static ICONS: Mutex<Option<std::collections::HashMap<PathBuf, String>>> = Mutex::new(None);
    if let Some(i) = ICONS.lock().unwrap().as_ref().and_then(|m| m.get(path)) {
        return i.clone();
    }
    // 扫描过的应用列表里有同一个路径：直接用
    let known = CACHE.lock().unwrap().as_ref().and_then(|(_, l)| l.iter().find(|a| a.path == path && !a.icon.is_empty()).map(|a| a.icon.clone()));
    let icon = known.unwrap_or_else(|| imp::icon_of(path));
    let mut g = ICONS.lock().unwrap();
    let m = g.get_or_insert_with(Default::default);
    // 防止越攒越多（正常一台电脑也就几十上百个应用）
    if m.len() > 500 {
        m.clear();
    }
    m.insert(path.to_path_buf(), icon.clone());
    icon
}

/// 正在运行的应用在 {t:"apps"} 列表里的 id（控制端用它把“正在运行的”和“可以启动的”对上）。
/// macOS：两边都是 .app 的路径，直接算。Windows：可启动列表里是开始菜单快捷方式，这里按快捷方式指向的 exe 去对，
/// 对不上就用 exe 路径算的 id
pub(crate) fn aid_of(path: &std::path::Path) -> String {
    #[cfg(windows)]
    {
        static MAP: Mutex<Option<(usize, std::collections::HashMap<String, String>)>> = Mutex::new(None);
        let l = list(false);
        let tag = Arc::as_ptr(&l) as usize;
        let mut g = MAP.lock().unwrap();
        if g.as_ref().map(|m| m.0) != Some(tag) {
            *g = Some((tag, imp::lnk_targets(&l)));
        }
        if let Some(id) = g.as_ref().and_then(|m| m.1.get(&path.to_string_lossy().to_lowercase())) {
            return id.clone();
        }
    }
    id_of(path)
}

/// 应用列表（阻塞：首次或刷新时要扫盘、取图标，可能要一两秒）
pub fn list(refresh: bool) -> Arc<Vec<App>> {
    {
        let g = CACHE.lock().unwrap();
        if let Some((at, l)) = g.as_ref() {
            if !refresh && at.elapsed() < Duration::from_secs(600) {
                return l.clone();
            }
        }
    }
    let started = Instant::now();
    let mut v = imp::scan();
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    let mut seen = std::collections::HashSet::new();
    v.retain(|a| seen.insert(a.name.to_lowercase()));
    log::info!("扫描到可启动的应用 {} 个，用时 {} 毫秒", v.len(), started.elapsed().as_millis());
    let l = Arc::new(v);
    *CACHE.lock().unwrap() = Some((Instant::now(), l.clone()));
    l
}

/// 回给控制端的几条消息
pub fn messages(list: &[App]) -> Vec<String> {
    const BUDGET: usize = 48 * 1024;
    let mut out = Vec::new();
    let mut cur: Vec<Value> = Vec::new();
    let mut size = 0;
    for a in list {
        let item = json!({ "id": a.id, "name": a.name, "icon": a.icon });
        let n = a.icon.len() + a.name.len() + 40;
        if !cur.is_empty() && size + n > BUDGET {
            out.push(std::mem::take(&mut cur));
            size = 0;
        }
        size += n;
        cur.push(item);
    }
    out.push(cur);
    let total = out.len();
    out.into_iter().enumerate().map(|(i, l)| json!({ "t": "apps", "list": l, "part": i, "last": i + 1 == total }).to_string()).collect()
}

/// 按 id 启动（阻塞）。返回应用名
pub fn launch(id: &str) -> Result<String, String> {
    let app = list(false).iter().find(|a| a.id == id).cloned().ok_or("应用列表已经变了，请刷新后再试")?;
    imp::launch(&app.path)?;
    log::info!("控制端启动了应用“{}”（{}）", app.name, app.path.display());
    Ok(app.name)
}

/// 处理输入通道里的 apps / launch 请求，返回要回给控制端的消息
pub async fn handle(m: &Value) -> Vec<String> {
    match m["t"].as_str() {
        Some("apps") => {
            let refresh = m["refresh"] == true;
            tokio::task::spawn_blocking(move || messages(&list(refresh)))
                .await
                .unwrap_or_else(|e| vec![json!({ "t": "apps", "list": [], "part": 0, "last": true, "err": e.to_string() }).to_string()])
        }
        Some("launch") => {
            let id = m["id"].as_str().unwrap_or_default().to_string();
            let id2 = id.clone();
            let r = tokio::task::spawn_blocking(move || launch(&id2)).await.unwrap_or_else(|e| Err(e.to_string()));
            vec![match r {
                Ok(name) => json!({ "t": "launched", "id": id, "name": name, "ok": true }),
                Err(e) => json!({ "t": "launched", "id": id, "ok": false, "err": e }),
            }
            .to_string()]
        }
        _ => Vec::new(),
    }
}

/// RGBA（非预乘）→ PNG → base64
fn png_b64(rgba: &[u8], w: u32, h: u32) -> String {
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::High);
        let Ok(mut wr) = enc.write_header() else { return String::new() };
        if wr.write_image_data(rgba).is_err() {
            return String::new();
        }
    }
    base64::engine::general_purpose::STANDARD.encode(buf)
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{id_of, png_b64, App, ICON};
    use core_foundation::base::TCFType;
    use core_foundation::string::{CFString, CFStringRef};
    use objc2::encode::{Encode, Encoding, RefEncode};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(cs: *mut c_void);
        fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bpc: usize, bpr: usize, cs: *mut c_void, info: u32) -> *mut c_void;
        // cursor.rs 里也声明过（矩形类型不同名，布局一样）
        #[allow(clashing_extern_declarations)]
        fn CGContextDrawImage(ctx: *mut c_void, rect: CGRect, img: *mut CGImage);
        fn CGContextRelease(ctx: *mut c_void);
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        w: f64,
        h: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }
    unsafe impl Encode for CGPoint {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }
    unsafe impl Encode for CGSize {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }
    unsafe impl Encode for CGRect {
        const ENCODING: Encoding = Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
    }
    unsafe impl RefEncode for CGRect {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
    }
    #[repr(C)]
    struct CGImage {
        _p: [u8; 0],
    }
    unsafe impl RefEncode for CGImage {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
    }

    fn ns(s: &str) -> CFString {
        CFString::new(s)
    }

    /// 系统显示名（去掉 .app，中文系统下是中文名）
    fn display_name(path: &Path) -> String {
        let fallback = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        unsafe {
            let p = ns(&path.to_string_lossy());
            let fm: *mut AnyObject = msg_send![class!(NSFileManager), defaultManager];
            let name: *mut AnyObject = msg_send![fm, displayNameAtPath: p.as_concrete_TypeRef() as *const AnyObject];
            if name.is_null() {
                return fallback;
            }
            let s = CFString::wrap_under_get_rule(name as CFStringRef).to_string();
            let s = s.strip_suffix(".app").map(String::from).unwrap_or(s);
            if s.is_empty() {
                fallback
            } else {
                s
            }
        }
    }

    fn icon(path: &Path) -> String {
        unsafe {
            let p = ns(&path.to_string_lossy());
            let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            let img: *mut AnyObject = msg_send![ws, iconForFile: p.as_concrete_TypeRef() as *const AnyObject];
            if img.is_null() {
                return String::new();
            }
            let mut rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { w: ICON as f64, h: ICON as f64 } };
            let nil: *const AnyObject = std::ptr::null();
            let cg: *mut CGImage = msg_send![img, CGImageForProposedRect: &mut rect as *mut CGRect, context: nil, hints: nil];
            if cg.is_null() {
                return String::new();
            }
            let n = ICON as usize;
            let mut px = vec![0u8; n * n * 4];
            let cs = CGColorSpaceCreateDeviceRGB();
            // kCGImageAlphaPremultipliedLast = 1：内存里是 RGBA，颜色已预乘
            let ctx = CGBitmapContextCreate(px.as_mut_ptr() as *mut c_void, n, n, 8, n * 4, cs, 1);
            CGColorSpaceRelease(cs);
            if ctx.is_null() {
                return String::new();
            }
            let full = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { w: n as f64, h: n as f64 } };
            CGContextDrawImage(ctx, full, cg);
            CGContextRelease(ctx);
            for c in px.chunks_exact_mut(4) {
                let a = c[3] as u32;
                if a > 0 && a < 255 {
                    for v in &mut c[..3] {
                        *v = ((*v as u32 * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
            png_b64(&px, ICON, ICON)
        }
    }

    /// 单取一个应用的图标（给 icon_cached 用）
    pub fn icon_of(path: &Path) -> String {
        objc2::rc::autoreleasepool(|_| icon(path))
    }

    fn collect(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if name.ends_with(".app") {
                out.push(p);
            } else if depth > 0 && p.is_dir() && name != "Utilities" {
                // /Applications 下按厂商分的文件夹（比如 Microsoft Office）再看一层
                collect(&p, depth - 1, out);
            }
        }
    }

    pub fn scan() -> Vec<App> {
        let mut dirs: Vec<PathBuf> = ["/Applications", "/Applications/Utilities", "/System/Applications", "/System/Applications/Utilities"].iter().map(PathBuf::from).collect();
        if let Some(h) = dirs::home_dir() {
            dirs.push(h.join("Applications"));
        }
        let mut paths = Vec::new();
        for d in &dirs {
            collect(d, 1, &mut paths);
        }
        objc2::rc::autoreleasepool(|_| {
            paths
                .into_iter()
                .map(|p| {
                    let a = App { id: id_of(&p), name: display_name(&p), icon: String::new(), path: p };
                    // 每个应用一个小的自动释放池：图标对象用完就放掉，扫一百多个应用内存不会涨上去
                    let icon = objc2::rc::autoreleasepool(|_| icon(&a.path));
                    App { icon, ..a }
                })
                .collect()
        })
    }

    pub fn launch(path: &Path) -> Result<(), String> {
        let st = std::process::Command::new("/usr/bin/open").arg(path).status().map_err(|e| format!("启动失败：{e}"))?;
        if st.success() {
            Ok(())
        } else {
            Err("启动失败（open 返回错误）".into())
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{id_of, png_b64, App, ICON};
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_PRIVILEGE_NOT_HELD, HANDLE};
    use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ};
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSQueryUserToken};
    use windows::Win32::System::Threading::{CreateProcessAsUserW, GetCurrentProcessId, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW};
    use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
    use windows::Win32::UI::Shell::{
        FOLDERID_CommonPrograms, FOLDERID_Programs, SHGetFileInfoW, SHGetImageList, SHGetKnownFolderPath, ShellExecuteW, KF_FLAG_DEFAULT, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
        SHGFI_SYSICONINDEX, SHIL_EXTRALARGE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO, SW_SHOWNORMAL};

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// 本进程所在会话的登录用户令牌。只有以 SYSTEM 身份运行（服务拉起的工作进程）时才拿得到；
    /// 普通用户身份直接运行的被控端拿不到，那时本进程自己就是那个用户
    fn user_token_ex() -> windows::core::Result<HANDLE> {
        unsafe {
            let mut sid = 0u32;
            ProcessIdToSessionId(GetCurrentProcessId(), &mut sid)?;
            let mut t = HANDLE::default();
            WTSQueryUserToken(sid, &mut t)?;
            Ok(t)
        }
    }
    fn user_token() -> Option<HANDLE> {
        user_token_ex().ok()
    }

    struct Com;
    impl Com {
        fn init() -> Self {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            Com
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }

    fn known(id: &windows::core::GUID, token: Option<HANDLE>) -> Option<PathBuf> {
        unsafe {
            let p: PWSTR = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, token).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const c_void));
            s.map(PathBuf::from)
        }
    }

    fn collect(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if depth > 0 {
                    collect(&p, depth - 1, out);
                }
                continue;
            }
            if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                continue;
            }
            let name = p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
            // 卸载、说明、网址之类的快捷方式不算“应用”
            if ["uninstall", "卸载", "readme", "help", "帮助", "website", "官网", "license", "release notes"].iter().any(|k| name.contains(k)) {
                continue;
            }
            out.push(p);
        }
    }

    /// HICON → 非预乘 RGBA
    unsafe fn icon_rgba(hicon: HICON) -> Option<(Vec<u8>, u32, u32)> {
        let mut ii = ICONINFO::default();
        GetIconInfo(hicon, &mut ii).ok()?;
        let free = |ii: &ICONINFO| {
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
            }
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
            }
        };
        if ii.hbmColor.is_invalid() {
            free(&ii);
            return None;
        }
        let mut bm = BITMAP::default();
        GetObjectW(HGDIOBJ(ii.hbmColor.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void));
        let (w, h) = (bm.bmWidth.max(0) as u32, bm.bmHeight.max(0) as u32);
        if w == 0 || h == 0 || w > 256 || h > 256 {
            free(&ii);
            return None;
        }
        let dc = CreateCompatibleDC(None);
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let ok = GetDIBits(dc, ii.hbmColor, 0, h, Some(px.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS) == h as i32;
        // 老式图标没有透明通道：用掩码图补上（掩码里为 0 的像素是不透明的）
        if ok && px.chunks_exact(4).all(|c| c[3] == 0) {
            let mut mask = vec![0u8; (w * h * 4) as usize];
            let mut bi2 = bi;
            if !ii.hbmMask.is_invalid() && GetDIBits(dc, ii.hbmMask, 0, h, Some(mask.as_mut_ptr() as *mut c_void), &mut bi2, DIB_RGB_COLORS) == h as i32 {
                for (c, m) in px.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                    c[3] = if m[0] == 0 { 255 } else { 0 };
                }
            } else {
                px.chunks_exact_mut(4).for_each(|c| c[3] = 255);
            }
        }
        let _ = DeleteDC(dc);
        free(&ii);
        if !ok {
            return None;
        }
        // BGRA → RGBA
        px.chunks_exact_mut(4).for_each(|c| c.swap(0, 2));
        Some((px, w, h))
    }

    /// 把图标缩放到 ICON×ICON（最近邻，大多数情况下系统给的就是 48px，不用缩）
    fn fit(px: Vec<u8>, w: u32, h: u32) -> Vec<u8> {
        if w == ICON && h == ICON {
            return px;
        }
        let mut out = vec![0u8; (ICON * ICON * 4) as usize];
        for y in 0..ICON {
            for x in 0..ICON {
                let (sx, sy) = (x * w / ICON, y * h / ICON);
                let s = ((sy * w + sx) * 4) as usize;
                let d = ((y * ICON + x) * 4) as usize;
                out[d..d + 4].copy_from_slice(&px[s..s + 4]);
            }
        }
        out
    }

    fn icon(path: &Path, list: Option<&IImageList>) -> String {
        unsafe {
            let w = wide(path.as_os_str());
            let mut info = SHFILEINFOW::default();
            let size = std::mem::size_of::<SHFILEINFOW>() as u32;
            let mut hicon = HICON::default();
            // 48px：系统图标列表里的“特大图标”
            if let Some(il) = list {
                if SHGetFileInfoW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size, SHGFI_SYSICONINDEX) != 0 {
                    if let Ok(h) = il.GetIcon(info.iIcon, ILD_TRANSPARENT.0) {
                        hicon = h;
                    }
                }
            }
            // 退而求其次：32px 大图标
            if hicon.is_invalid() && SHGetFileInfoW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size, SHGFI_ICON | SHGFI_LARGEICON) != 0 {
                hicon = info.hIcon;
            }
            if hicon.is_invalid() {
                return String::new();
            }
            let r = icon_rgba(hicon);
            let _ = DestroyIcon(hicon);
            match r {
                Some((px, w, h)) => png_b64(&fit(px, w, h), ICON, ICON),
                None => String::new(),
            }
        }
    }

    /// 单取一个文件（exe）的图标（给 icon_cached 用）
    pub fn icon_of(path: &Path) -> String {
        let _com = Com::init();
        let il: Option<IImageList> = unsafe { SHGetImageList::<IImageList>(SHIL_EXTRALARGE as i32).ok() };
        icon(path, il.as_ref())
    }

    /// 开始菜单里每个快捷方式指向的 exe（小写路径）→ 这个快捷方式在应用列表里的 id
    pub fn lnk_targets(list: &[App]) -> std::collections::HashMap<String, String> {
        use windows::core::Interface;
        use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        let _com = Com::init();
        let mut out = std::collections::HashMap::new();
        for a in list {
            let target = unsafe {
                (|| -> windows::core::Result<String> {
                    let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                    let pf: IPersistFile = sl.cast()?;
                    let w = wide(a.path.as_os_str());
                    pf.Load(PCWSTR(w.as_ptr()), STGM_READ)?;
                    let mut buf = [0u16; 1024];
                    sl.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
                    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    Ok(String::from_utf16_lossy(&buf[..n]))
                })()
            };
            if let Ok(t) = target {
                if t.to_lowercase().ends_with(".exe") {
                    // 同一个 exe 有几个快捷方式时留第一个（列表已按名字排好）
                    out.entry(t.to_lowercase()).or_insert_with(|| a.id.clone());
                }
            }
        }
        out
    }

    pub fn scan() -> Vec<App> {
        let _com = Com::init();
        let token = user_token();
        let mut dirs = Vec::new();
        dirs.extend(known(&FOLDERID_CommonPrograms, None));
        dirs.extend(known(&FOLDERID_Programs, token));
        if let Some(t) = token {
            unsafe {
                let _ = CloseHandle(t);
            }
        }
        let mut paths = Vec::new();
        for d in &dirs {
            collect(d, 4, &mut paths);
        }
        let il: Option<IImageList> = unsafe { SHGetImageList::<IImageList>(SHIL_EXTRALARGE as i32).ok() };
        paths
            .into_iter()
            .map(|p| App {
                id: id_of(&p),
                name: p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                icon: icon(&p, il.as_ref()),
                path: p,
            })
            .collect()
    }

    pub fn launch(path: &Path) -> Result<(), String> {
        unsafe {
            match user_token_ex() {
                // 以 SYSTEM 身份运行（服务拉起的工作进程）：用登录用户的令牌起 explorer.exe 去打开快捷方式，
                // 软件以用户身份、在用户桌面上运行
                Ok(token) => {
                    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
                    let mut cmd: Vec<u16> = format!("\"{windir}\\explorer.exe\" \"{}\"", path.display()).encode_utf16().chain(std::iter::once(0)).collect();
                    let mut desktop: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();
                    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
                    let mut pi = PROCESS_INFORMATION::default();
                    let r = CreateProcessAsUserW(Some(token), None, Some(PWSTR(cmd.as_mut_ptr())), None, None, false, CREATE_UNICODE_ENVIRONMENT, None, None, &si, &mut pi);
                    let _ = CloseHandle(token);
                    r.map_err(|e| format!("启动失败：{e}"))?;
                    let _ = CloseHandle(pi.hThread);
                    let _ = CloseHandle(pi.hProcess);
                    Ok(())
                }
                // 是 SYSTEM 但这个会话没有登录用户（停在登录界面 / 锁屏前没人登录过）：不能以 SYSTEM 身份把软件开起来
                Err(e) if e.code() != ERROR_PRIVILEGE_NOT_HELD.to_hresult() => Err(format!("这台电脑当前没有登录的用户，先登录再启动应用（{}）", e.message())),
                // 没有 SYSTEM 权限：本进程就是登录用户，直接打开
                Err(_) => {
                    let w = wide(path.as_os_str());
                    let op: Vec<u16> = "open\0".encode_utf16().collect();
                    let r = ShellExecuteW(None, PCWSTR(op.as_ptr()), PCWSTR(w.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
                    if r.0 as usize > 32 {
                        Ok(())
                    } else {
                        Err(format!("启动失败（错误码 {}）", r.0 as usize))
                    }
                }
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    pub fn scan() -> Vec<super::App> {
        Vec::new()
    }
    pub fn launch(_: &std::path::Path) -> Result<(), String> {
        Err("这个系统不支持".into())
    }
    pub fn icon_of(_: &std::path::Path) -> String {
        String::new()
    }
}
