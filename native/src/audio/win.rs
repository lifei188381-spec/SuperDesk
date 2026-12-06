//! Windows：系统声音用 WASAPI 环回（loopback）采默认输出设备里放的声音；控制端麦克风的声音用 WASAPI 共享模式播放，
//! 装了虚拟声卡（VB-CABLE）时放进它，好让游戏当麦克风收到（见 mic_client），没装就写默认输出设备。
//! 都是 Vista / Windows 7 就有的接口（只用到 ole32 的 COM 和 mmdevapi 的设备接口），Windows 7 兼容版也能用
use super::{Resampler, Ring};
use anyhow::{anyhow, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

/// 设备的混音格式里我们关心的几项
#[derive(Clone, Copy, Debug)]
struct Fmt {
    channels: usize,
    rate: u32,
    /// true：32 位浮点；false：16 位整数
    float: bool,
}

unsafe fn mix_format(client: &IAudioClient) -> Result<(*mut WAVEFORMATEX, Fmt)> {
    let p = client.GetMixFormat()?;
    // 结构体是按 1 字节对齐的，字段要用不对齐读取
    let wf: WAVEFORMATEX = std::ptr::read_unaligned(p);
    let tag = wf.wFormatTag as u32;
    let bits = wf.wBitsPerSample;
    let float = if tag == 0xFFFE {
        let ext: WAVEFORMATEXTENSIBLE = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
        let sub = ext.SubFormat;
        sub.data1 == 3 // KSDATAFORMAT_SUBTYPE_IEEE_FLOAT；PCM 是 1
    } else {
        tag == 3 // WAVE_FORMAT_IEEE_FLOAT
    };
    let fmt = Fmt { channels: wf.nChannels as usize, rate: wf.nSamplesPerSec, float };
    if fmt.channels == 0 || (float && bits != 32) || (!float && bits != 16) {
        CoTaskMemFree(Some(p as *const _));
        return Err(anyhow!("不支持的混音格式：{} 声道 {} 位 {}", fmt.channels, bits, if float { "浮点" } else { "整数" }));
    }
    Ok((p, fmt))
}

unsafe fn default_client() -> Result<IAudioClient> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|e| anyhow!("没有默认的声音输出设备：{e}"))?;
    Ok(dev.Activate::<IAudioClient>(CLSCTX_ALL, None)?)
}

/// 控制端麦克风的声音往哪放：装了虚拟声卡（VB-CABLE）就放进它的“CABLE Input”，
/// 游戏 / 语音软件把麦克风选成“CABLE Output”就能收到；没装就照旧放到默认输出设备（扬声器）。
/// 放进虚拟声卡还有个好处：系统声音是从默认输出设备环回采的，麦克风不走那里，控制端就听不到自己的回声。
/// SUPERDESK_MIC_DEVICE=<名字里的一段> 可以指定别的输出设备（比如别家的虚拟声卡）
unsafe fn mic_client() -> Result<IAudioClient> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let want: Vec<String> = match std::env::var("SUPERDESK_MIC_DEVICE") {
        Ok(v) if !v.trim().is_empty() => vec![v.trim().to_lowercase()],
        _ => vec!["cable input".into(), "vb-audio virtual cable".into()],
    };
    if let Ok(list) = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
        for i in 0..list.GetCount().unwrap_or(0) {
            let Ok(dev) = list.Item(i) else { continue };
            let name = device_name(&dev).unwrap_or_default();
            if want.iter().any(|w| name.to_lowercase().contains(w.as_str())) {
                match dev.Activate::<IAudioClient>(CLSCTX_ALL, None) {
                    Ok(c) => {
                        log::info!("麦克风声音放进虚拟声卡“{name}”：游戏 / 语音软件里把麦克风选成对应的输出端（VB-CABLE 是“CABLE Output”）");
                        return Ok(c);
                    }
                    Err(e) => log::warn!("打开虚拟声卡“{name}”失败，改用默认输出设备：{e}"),
                }
            }
        }
    }
    default_client()
}

/// 设备的友好名称（声音设置里显示的那个）
unsafe fn device_name(dev: &IMMDevice) -> Option<String> {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
    // PKEY_Device_FriendlyName
    const NAME: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
    let store = dev.OpenPropertyStore(STGM_READ).ok()?;
    let mut v = store.GetValue(&NAME).ok()?;
    let s = PropVariantToStringAlloc(&v).ok().map(|p| {
        let r = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        r
    });
    let _ = PropVariantClear(&mut v);
    s
}

/// 在独立线程里跑一个 WASAPI 流；线程起来、设备打开成功后才返回
fn spawn<F>(name: &str, stop: Arc<AtomicBool>, body: F) -> Result<std::thread::JoinHandle<()>>
where
    F: FnOnce(&dyn Fn(Result<()>), Arc<AtomicBool>) + Send + 'static,
{
    let (rtx, rrx) = std::sync::mpsc::channel::<Result<()>>();
    let h = std::thread::Builder::new().name(name.into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let ready = move |r: Result<()>| {
            let _ = rtx.send(r);
        };
        body(&ready, stop);
        unsafe { CoUninitialize() };
    })?;
    match rrx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(h),
        Ok(Err(e)) => {
            let _ = h.join();
            Err(e)
        }
        Err(_) => Err(anyhow!("打开声音设备超时")),
    }
}

// ---------- 采集（环回） ----------

pub struct Capture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn open_capture(tx: Sender<Vec<f32>>) -> Result<Capture> {
    let stop = Arc::new(AtomicBool::new(false));
    let thread = spawn("audio-wasapi-cap", stop.clone(), move |ready, stop| {
        let r = unsafe { capture_loop(tx, ready, &stop) };
        if let Err(e) = r {
            // 没有声音输出设备的电脑（比如没接音箱的服务器）会一直失败：只记前几次，免得刷屏
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if N.fetch_add(1, Ordering::Relaxed) < 3 {
                log::warn!("系统声音采集出错：{e:#}");
            }
        }
    })?;
    Ok(Capture { stop, thread: Some(thread) })
}

unsafe fn capture_loop(tx: Sender<Vec<f32>>, ready: &dyn Fn(Result<()>), stop: &AtomicBool) -> Result<()> {
    let opened = (|| -> Result<(IAudioClient, IAudioCaptureClient, Fmt)> {
        let client = default_client()?;
        let (p, fmt) = mix_format(&client)?;
        let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, p, None);
        CoTaskMemFree(Some(p as *const _));
        r.map_err(|e| anyhow!("初始化环回采集失败：{e}"))?;
        let cap: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        Ok((client, cap, fmt))
    })();
    let (client, cap, fmt) = match opened {
        Ok(x) => x,
        Err(e) => {
            let msg = format!("{e:#}");
            ready(Err(e));
            return Err(anyhow!(msg));
        }
    };
    ready(Ok(()));
    log::info!("系统声音：环回采集 {} 声道 {}Hz {}", fmt.channels, fmt.rate, if fmt.float { "浮点" } else { "16 位" });
    let mut rs = Resampler::new(fmt.rate, 48_000);
    let mut st = Vec::new();
    let mut res = Ok(());
    'outer: while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(10));
        loop {
            let n = match cap.GetNextPacketSize() {
                Ok(n) => n,
                Err(e) => {
                    // 默认设备被拔掉 / 换掉了：退出，上层会重开
                    res = Err(anyhow!("{e}"));
                    break 'outer;
                }
            };
            if n == 0 {
                break;
            }
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
            if let Err(e) = cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None) {
                res = Err(anyhow!("{e}"));
                break 'outer;
            }
            let samples = frames as usize * fmt.channels;
            let pcm: Vec<f32> = if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                vec![0.0; samples]
            } else if fmt.float {
                std::slice::from_raw_parts(data as *const f32, samples).to_vec()
            } else {
                std::slice::from_raw_parts(data as *const i16, samples).iter().map(|v| *v as f32 / 32768.0).collect()
            };
            let _ = cap.ReleaseBuffer(frames);
            st.clear();
            super::to_stereo(&pcm, fmt.channels, &mut st);
            let mut out = Vec::with_capacity(st.len() + 16);
            rs.process(&st, &mut out);
            if !out.is_empty() && tx.send(out).is_err() {
                break 'outer;
            }
        }
    }
    let _ = client.Stop();
    res
}

// ---------- 播放 ----------

pub struct Handle {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn open_player() -> Result<(Handle, Arc<Ring>)> {
    let stop = Arc::new(AtomicBool::new(false));
    let (rtx, rrx) = std::sync::mpsc::channel::<Arc<Ring>>();
    let thread = spawn("audio-wasapi-play", stop.clone(), move |ready, stop| {
        let r = unsafe { render_loop(ready, &stop, rtx) };
        if let Err(e) = r {
            log::warn!("声音播放出错：{e:#}");
        }
    })?;
    let ring = rrx.recv_timeout(Duration::from_secs(1)).map_err(|_| anyhow!("声音播放线程没有就绪"))?;
    Ok((Handle { stop, thread: Some(thread) }, ring))
}

unsafe fn render_loop(ready: &dyn Fn(Result<()>), stop: &AtomicBool, ring_tx: Sender<Arc<Ring>>) -> Result<()> {
    let opened = (|| -> Result<(IAudioClient, IAudioRenderClient, Fmt, u32)> {
        let client = mic_client()?;
        let (p, fmt) = mix_format(&client)?;
        // 共享模式、100 毫秒的设备缓冲，我们每 5 毫秒补一次
        let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, p, None);
        CoTaskMemFree(Some(p as *const _));
        r.map_err(|e| anyhow!("初始化声音播放失败：{e}"))?;
        let size = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService()?;
        Ok((client, render, fmt, size))
    })();
    let (client, render, fmt, size) = match opened {
        Ok(x) => x,
        Err(e) => {
            let msg = format!("{e:#}");
            ready(Err(e));
            return Err(anyhow!(msg));
        }
    };
    let ring = Arc::new(Ring::new(fmt.channels, fmt.rate));
    let _ = ring_tx.send(ring.clone());
    ready(Ok(()));
    log::info!("声音播放：{} 声道 {}Hz {}，设备缓冲 {} 帧", fmt.channels, fmt.rate, if fmt.float { "浮点" } else { "16 位" }, size);
    let mut tmp: Vec<f32> = Vec::new();
    let mut started = false;
    let mut res = Ok(());
    while !stop.load(Ordering::Relaxed) {
        let padding = match client.GetCurrentPadding() {
            Ok(p) => p,
            Err(e) => {
                res = Err(anyhow!("{e}"));
                break;
            }
        };
        // 设备里最多垫 40 毫秒，多了就是白白增加延迟
        let target = (fmt.rate / 25).min(size);
        if padding < target {
            let frames = target - padding;
            match render.GetBuffer(frames) {
                Ok(buf) => {
                    let n = frames as usize * fmt.channels;
                    tmp.resize(n, 0.0);
                    ring.pull(&mut tmp);
                    if fmt.float {
                        std::slice::from_raw_parts_mut(buf as *mut f32, n).copy_from_slice(&tmp);
                    } else {
                        let out = std::slice::from_raw_parts_mut(buf as *mut i16, n);
                        for (o, v) in out.iter_mut().zip(tmp.iter()) {
                            *o = (v.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    }
                    let _ = render.ReleaseBuffer(frames, 0);
                }
                Err(e) => {
                    res = Err(anyhow!("{e}"));
                    break;
                }
            }
            if !started {
                started = true;
                let _ = client.Start();
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = client.Stop();
    res
}
