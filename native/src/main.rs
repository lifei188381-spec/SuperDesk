//! SuperDesk：被控端和界面是同一个程序
//! 与现有服务端（server/index.js）和网页控制端（web/）协议完全兼容。
// Windows 正式版不弹黑色控制台窗口，日志写到配置目录下的 agent.log
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod access;
mod ask;
mod audio;
mod authz;
mod bridge;
mod bridge_turn;
mod capture;
mod identity;
mod clipboard;
#[cfg(feature = "ui")]
mod clipnative;
mod clipsync;
mod config;
mod consent;
mod cursor;
mod displays;
#[cfg(feature = "software-fallback")]
mod encoder;
mod files;
mod flight;
mod gamepad;
#[cfg(feature = "ui")]
mod ft;
#[cfg(not(target_os = "linux"))]
mod input;
// Linux 版只做服务器被控，没有画面也不注入键鼠：同样的接口，什么都不做
#[cfg(target_os = "linux")]
#[path = "input_linux.rs"]
mod input;
mod keymap;
mod claim;
// 会议共享（把屏幕推进会议）：要有画面采集，Linux 服务器版没有
#[cfg(any(target_os = "macos", windows))]
// 会议共享只由客户端界面的会议窗口发起（ui.rs），不带界面的版本（Linux 服务器版、Windows 7 兼容版）不编
#[cfg(feature = "ui")]
mod meet;
/// 会议共享：共享哪块屏幕 / 哪几个应用
#[cfg(any(target_os = "macos", windows))]
mod sharepick;
mod mesh;
mod mesh_nat;
#[cfg(windows)]
mod mesh_win;
#[cfg(target_os = "linux")]
mod mesh_linux;
#[cfg(target_os = "macos")]
mod mesh_mac;
mod mux;
#[cfg(all(any(windows, target_os = "macos"), feature = "ui"))]
mod ndec;
mod netdiag;
mod overlay;
mod pake;
mod perm;
mod scene;
// 会议共享的合成器：图层（摄像头、图片）在编码前叠进画面（docs/compositor.md）
mod compose;
#[cfg(target_os = "macos")]
mod overlay_mac;
#[cfg(windows)]
mod overlay_win;
#[cfg(windows)]
mod cam_win;
mod netq;
mod screenlock;
mod localask;
mod viewers;
mod localmute;
mod winplace;
mod perms;
mod plugins;
mod pty;
mod reach;
mod service;
mod session;
mod signaling;
mod sites;
#[cfg(windows)]
mod setup_win;
mod status;
mod term;
mod textfocus;
#[cfg(feature = "ui")]
mod termc;
mod tunnel;
mod rtcpath;
mod tunnel_client;
#[cfg(feature = "ui")]
mod roommode;
#[cfg(feature = "ui")]
mod ui;
#[cfg(all(windows, feature = "ui"))]
mod gamekeys;
mod update;
mod vdisplay;
mod video;
#[cfg(target_os = "macos")]
mod winapp_mac;
mod wallpaper;
mod webui;
// 远程开机（代发魔术包、上报网卡）和常用软件快捷启动
mod wol;
mod apps;
#[cfg(windows)]
mod winutil;

/// 每个入口各调一次：`file_name` 既是日志文件名，也标明这个进程是干什么的（agent / ui / service……）。
/// 日志经飞行记录仪（flight.rs）先进内存里的环形缓冲，再照旧写文件 / 标准错误
fn init_logger(file_name: &str) {
    flight::set_role(file_name);
    let mut logger = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,webrtc=warn,rtc=warn,rtc_ice=error,rtc_dtls=error"),
    );
    // Windows 无窗口运行时没有控制台，日志写到配置目录（单个文件 8MB，满了轮转，留一个旧的）；
    // macOS 上从访达启动的界面同理，写到 ~/Library/Logs/SuperDesk
    if let Some(path) = flight::log_file(file_name) {
        if let Ok(f) = flight::RotatingFile::open(path, flight::LOG_MAX) {
            logger.target(env_logger::Target::Pipe(Box::new(f)));
        }
    }
    logger.format(|buf, record| {
        use std::io::Write;
        writeln!(buf, "[{} {:<5} {}] {}", buf.timestamp(), record.level(), record.target(), record.args())
    });
    flight::install(logger.build());
    // 任何线程 panic 都记一笔（带线程名和调用栈），并落一份崩溃记录：排查“对方程序突然没了”时有据可查
    flight::install_panic_hook();
}

/// 被控端主体：连服务器、等待被控制
fn run_agent() -> anyhow::Result<()> {
    init_logger("agent.log");
    // 旧版的自启项启动的是应用包主程序：原地换成包内的后台组件，并把自启项改过来
    #[cfg(target_os = "macos")]
    if let Some(helper) = service::mac::should_hand_over() {
        use std::os::unix::process::CommandExt;
        log::info!("改由后台组件运行：{}", helper.display());
        let _ = service::mac::rewrite_plist();
        let err = std::process::Command::new(&helper).arg("--agent").exec();
        anyhow::bail!("启动后台组件失败：{err}");
    }
    let cfg = config::load()?;
    let Some(_lock) = service::single_instance() else {
        log::info!("已经有一个 SuperDesk 被控端在运行，本进程退出");
        return Ok(());
    };
    // 上次是不是非正常退出的（崩溃、被杀）；写下这次的运行标记
    flight::agent_started();
    log::info!("SuperDesk {} 被控端启动：设备码 {}，名称 {}，配置 {}", update::VERSION, cfg.id, cfg.name, config::path().display());
    // 上次把系统指针换成透明后异常退出、没换回：先恢复（见 cursor.rs 的 hide）
    #[cfg(windows)]
    cursor::recover_hidden();
    // 自动化测试时跳过授权检查，免得弹系统设置
    if std::env::var_os("SUPERDESK_NO_PERMS").is_none() {
        perms::check_and_request();
    }
    access::init(&cfg);
    status::spawn_refresher();
    // 本机管理页（不带界面的版本用它看状态、改设置）
    webui::spawn(&cfg);
    // 守住本机显示设置：没有远程会话时被别的程序改了，记下来让本机的人决定恢复还是保留
    vdisplay::spawn_guard_watch();
    if cfg.server.is_empty() {
        status::set("offline", "还没有设置服务器地址", 0);
        anyhow::bail!("还没配置服务器：用 --server ws://地址:8765 启动一次即可保存（服务器要接入密钥的话再加 --key 接入密钥）");
    }
    // Windows 上升级由系统服务负责（它才有权限改写安装目录），这里只管 macOS
    #[cfg(target_os = "macos")]
    update::spawn_checker(|| {
        // 借桥上线时，升级包也经桥下载
        let via = signaling::effective_server();
        if via.is_empty() { config::read().server } else { via }
    });
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(signaling::run(cfg));
    Ok(())
}

/// 同一个程序按参数分工：
/// 不带参数 = 打开界面（--connect 设备码 直接打开那台设备的远控窗口；--hidden 只进托盘不弹窗口）。
/// Windows 上如果不是从安装目录运行的，不带参数 = 直接安装；--agent / --worker = 被控端；--service = Windows 服务；
/// --setup / --uninstall / --apply = Windows 安装、卸载、改设置（需要管理员权限，会自动弹 UAC）
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);

    #[cfg(windows)]
    {
        let silent = has("--silent");
        if has("--setup") || has("--uninstall") || has("--apply") {
            init_logger("setup.log");
        }
        if has("--setup") {
            return setup_win::setup_entry(silent);
        }
        if has("--uninstall") {
            return setup_win::uninstall_entry(silent, has("--purge"));
        }
        if has("--apply") {
            return setup_win::apply_entry();
        }
        // 由服务管理器启动：负责把工作进程拉起到当前登录的会话里，并负责升级
        if has("--service") {
            init_logger("service.log");
            return service::win::run_service();
        }
    }
    // 内部参数：以登录用户身份运行的 WGC 采集辅助进程（SYSTEM 身份的工作进程建不了 WGC 时拉起，见 video/win_wgchelper.rs）。
    // 标准输出是和工作进程之间的通道，这里不能先打印别的
    #[cfg(all(windows, not(feature = "win7")))]
    if let Some(i) = args.iter().position(|a| a == "--wgc-helper") {
        video::wgc_helper(&args[i + 1..]);
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        // 装成登录自启 / 移除。可以和 --server --key 一起用，先把配置存好
        if has("--install") {
            #[allow(unused_mut)]
            let mut cfg = config::load()?;
            // 管理页对内网开放（Linux 默认）而还没有管理密码：生成一个，只在这里显示一次
            #[cfg(target_os = "linux")]
            if webui::mode(&cfg) == "lan" && cfg.admin_hash.is_empty() {
                use base64::Engine;
                let pass = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 9]>());
                cfg.set_admin_pass(&pass);
                cfg.save()?;
                println!("管理页的管理密码：{pass}\n（只显示这一次，请记下来；从内网别的机器打开管理页时要用。可以在管理页里改，或者重新安装时加 --admin-pass 新密码）");
            }
            return service::install();
        }
        if has("--uninstall") {
            return service::uninstall();
        }
    }
    // 自检：--ident-proof 设备码 会话号 SDP文件 —— 用一把临时密钥按开放协议签一次注册和握手，结果以 JSON 输出
    // （给别的实现当对照样例，也用来核对各端验签一致；不读也不写本机配置）
    if has("--ident-proof") {
        let after = |n: usize| args.iter().position(|a| a == "--ident-proof").and_then(|i| args.get(i + n)).cloned().unwrap_or_default();
        let (sk, sdp) = (identity::new_key(), std::fs::read_to_string(after(3)).unwrap_or_default());
        println!("{}", serde_json::json!({ "fp": identity::fingerprint(&sk), "register": identity::register_proof(&sk, &after(1)),
            "handshake": identity::handshake_proof(&sk, &after(2), &sdp), "fingerprints": identity::dtls_fingerprints(&sdp) }));
        return Ok(());
    }
    // 自检：--ident-verify 会话号 信令数据文件 —— 按开放协议验一份 offer / answer 的身份签名（只验签，不查授权名单、不碰配置）
    if has("--ident-verify") {
        let after = |n: usize| args.iter().position(|a| a == "--ident-verify").and_then(|i| args.get(i + n)).cloned().unwrap_or_default();
        let d: serde_json::Value = serde_json::from_slice(&std::fs::read(after(2)).unwrap_or_default()).unwrap_or_default();
        println!("{}", identity::verify_data(&after(1), &d));
        return Ok(());
    }
    // 命令行跑一次网络检测，结果以 JSON 输出（远程排障时方便）
    // 列出这台机器的显卡和硬件编码器（被控端启动后在后台起这个进程问，见 video::encoder_inventory）
    #[cfg(windows)]
    if has("--probe-encoders") {
        for l in video::probe_encoders() {
            println!("{l}");
        }
        return Ok(());
    }
    // 桌面复制取帧方式自检：--capture-test [每种方式跑几秒，默认 4]
    #[cfg(all(windows, not(feature = "win7")))]
    if has("--capture-test") {
        let secs = args.iter().position(|a| a == "--capture-test").and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok()).unwrap_or(4);
        video::capture_test(secs);
        return Ok(());
    }
    // HDR 转换自检：着色器能不能编译、显卡能不能往 P010 上画、换算数值对不对
    #[cfg(all(windows, not(feature = "win7")))]
    if has("--hdr-selftest") {
        for l in video::hdr_selftest() {
            println!("{l}");
        }
        return Ok(());
    }
    if has("--netdiag") {
        let ice: Vec<String> =
            status::read()["ice"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
        println!("{}", serde_json::to_string_pretty(&netdiag::run(&config::read().server, &ice))?);
        return Ok(());
    }
    // 自检：--winapp-find 地址 —— 看 Windows App 里有没有这个地址对应的已保存电脑、界面里找不找得到（不会去连）
    #[cfg(target_os = "macos")]
    if has("--winapp-find") {
        let args: Vec<String> = std::env::args().collect();
        let addr = args.iter().position(|a| a == "--winapp-find").and_then(|i| args.get(i + 1)).cloned().unwrap_or_default();
        match winapp_mac::lookup(&addr) {
            Ok(Some(name)) => {
                let (trusted, running, found) = winapp_mac::locate(&name);
                println!("地址 {addr} 对应 Windows App 里的“{name}”；辅助功能权限 {trusted}，Windows App 在运行 {running}，界面列表里找到 {found}");
            }
            Ok(None) => println!("Windows App 里没有地址是 {addr} 的已保存电脑"),
            Err(e) => println!("失败：{e:#}"),
        }
        return Ok(());
    }
    // 插件的命令行入口（排查和自检用）：--plugins 列出；--plugin-install 名字；--plugin-remove 名字；
    // --plugin-open 名字 主机:端口 —— 启动插件并打印它的页面地址
    if has("--plugins") || has("--plugin-install") || has("--plugin-remove") || has("--plugin-open") {
        let args: Vec<String> = std::env::args().collect();
        let after = |name: &str, n: usize| args.iter().position(|a| a == name).and_then(|i| args.get(i + n)).cloned().unwrap_or_default();
        let r = if has("--plugin-install") {
            plugins::install(&after("--plugin-install", 1)).map(|_| "已安装".to_string())
        } else if has("--plugin-remove") {
            plugins::remove(&after("--plugin-remove", 1)).map(|_| "已卸载".to_string())
        } else if has("--plugin-open") {
            plugins::launch(&after("--plugin-open", 1), &after("--plugin-open", 2), "命令行测试")
        } else {
            plugins::list().map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
        };
        match r {
            Ok(m) => println!("{m}"),
            Err(e) => {
                println!("失败：{e:#}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    // 自检：--bridge-turn-test 端口 STUN服务器 测试密钥 —— 只起桥接点上的精简中继（联调用，不连服务器）
    if has("--bridge-turn-test") {
        init_logger("bridge-turn.log");
        let after = |n: usize| args.iter().position(|a| a == "--bridge-turn-test").and_then(|i| args.get(i + n)).cloned().unwrap_or_default();
        let (port, stun, key) = (after(1).parse::<u16>().unwrap_or(0), after(2), after(3));
        return tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async move {
            let sock = tokio::net::UdpSocket::bind(("0.0.0.0", port)).await?;
            println!("中继端口 {}，口令 {}，路由器适合打洞 {}", sock.local_addr()?.port(), bridge_turn::credential(&key), bridge_turn::nat_friendly(&[stun.clone(), "stun.chat.bilibili.com:3478".into(), "stun.hitv.com:3478".into()]).await);
            bridge_turn::serve(sock, key, stun).await;
            Ok(())
        });
    }
    // 自检：--turn-selftest turn地址 测试密钥 —— 用被控端自己的连接库经这个中继收发一批数据
    if has("--turn-selftest") {
        init_logger("bridge-turn.log");
        let after = |n: usize| args.iter().position(|a| a == "--turn-selftest").and_then(|i| args.get(i + n)).cloned().unwrap_or_default();
        let r = tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(tunnel::turn_selftest(after(1), bridge_turn::credential(&after(2)), 300));
        match r {
            Ok(m) => println!("{m}"),
            Err(e) => {
                println!("失败：{e:#}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    // 被控端拉起的驱动安装子进程：--vdd-install 驱动目录（结果打到标准输出：OK / ERR 原因）
    #[cfg(all(windows, not(feature = "win7")))]
    if has("--vdd-install") {
        init_logger("vdd-install.log");
        let dir = args.iter().position(|a| a == "--vdd-install").and_then(|i| args.get(i + 1)).cloned().unwrap_or_default();
        match vdisplay::win_install(std::path::Path::new(&dir)) {
            Ok(()) => println!("OK"),
            Err(e) => {
                println!("ERR {e}");
                std::process::exit(2);
            }
        }
        return Ok(());
    }
    // 自检：--screenlock-check —— 只看锁屏接口在不在，不真的锁
    if has("--screenlock-check") {
        println!("锁屏接口：{}", if screenlock::available() { "可用" } else { "不可用" });
        return Ok(());
    }
    // 自检：--ft-selftest 设备码 本机工作目录 —— 不开界面，用文件传输引擎和那台设备互传一批文件并核对内容
    #[cfg(feature = "ui")]
    if has("--ft-selftest") {
        init_logger("ft.log");
        config::load()?;
        let after = |n: usize| args.iter().position(|a| a == "--ft-selftest").and_then(|i| args.get(i + n)).cloned().unwrap_or_default();
        tunnel_client::start();
        let r = tunnel_client::runtime().block_on(ft_selftest(after(1), std::path::PathBuf::from(after(2))));
        match r {
            Ok(m) => println!("{m}"),
            Err(e) => {
                println!("失败：{e}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    // 被控端内部用：让新进程去切虚拟屏的模式（见 vdisplay/mac.rs 的 helper_main）
    #[cfg(target_os = "macos")]
    if has("--vd-mode") {
        let rest: Vec<String> = args.iter().skip_while(|a| *a != "--vd-mode").skip(1).cloned().collect();
        println!("{}", vdisplay::mac_helper(&rest));
        return Ok(());
    }
    // 探测：--vd-probe 宽x高 … —— 单独建一块测试虚拟屏，看系统肯切到哪些 2 倍高清模式
    #[cfg(target_os = "macos")]
    if has("--vd-probe") {
        let rest: Vec<String> = args.iter().skip_while(|a| *a != "--vd-probe").skip(1).cloned().collect();
        println!("{}", vdisplay::mac_probe(&rest));
        return Ok(());
    }
    // 自检：--vdisplay-test 宽 高 [hidpi] [mirror] —— 建虚拟屏、采一帧、移除（Windows 上只打印驱动状态）
    if has("--vdisplay-test") {
        init_logger("vdisplay-test.log");
        let rest: Vec<String> = args.iter().skip_while(|a| *a != "--vdisplay-test").skip(1).cloned().collect();
        match vdisplay::selftest(&rest) {
            Ok(s) => println!("{s}"),
            Err(e) => println!("失败：{e}"),
        }
        return Ok(());
    }
    // 自检：--c444-test [秒数] [输出文件] [画面高度上限] —— 不开会话，按真彩方式（H.265 4:4:4）建视频流水线编几秒，
    // 码流（Annex-B）写进文件，报告本机支不支持、实际是不是 4:4:4、帧数和码率。设 SUPERDESK_TEST_MOTION=1 用合成画面（不要录屏权限）
    #[cfg(not(all(windows, feature = "win7")))]
    // 检测：NVIDIA 显卡能不能硬解 H.265 4:4:4（客户端启动时在后台起这个进程问，见 ndec/mod.rs 的 warm）
    #[cfg(all(windows, target_pointer_width = "64", feature = "ui"))]
    if has("--nvdec-probe") {
        ndec::nv_probe_print();
        return Ok(());
    }
    // 自测：Windows 客户端用 NVDEC 解一个 H.265 4:4:4 码流文件（可以在 Mac 被控端上用 --c444-test 录），报告帧数、每帧耗时和画面中心的颜色
    #[cfg(all(windows, target_pointer_width = "64", feature = "ui"))]
    if has("--ndec-test") {
        let path = args.iter().skip_while(|a| *a != "--ndec-test").nth(1).cloned().unwrap_or_default();
        match ndec::selftest(&path) {
            Ok(s) => println!("{s}"),
            Err(e) => println!("失败：{e:#}"),
        }
        return Ok(());
    }
    // 自测：Mac 客户端的原生解码（VideoToolbox → BGRA）能不能保住 4:4:4。--ndec-test 码流文件（.h265 / .h264）
    #[cfg(all(target_os = "macos", feature = "ui"))]
    if has("--ndec-test") {
        let path = args.iter().skip_while(|a| *a != "--ndec-test").nth(1).cloned().unwrap_or_default();
        return ndec::selftest(&path);
    }
    if has("--c444-test") {
        let after = |n: usize| args.iter().position(|a| a == "--c444-test").and_then(|i| args.get(i + n)).cloned().unwrap_or_default();
        let secs: u64 = after(1).parse().unwrap_or(5);
        let path = if after(2).is_empty() { "c444-test.h265".to_string() } else { after(2) };
        let max_h: u32 = after(3).parse().unwrap_or(0);
        match video::c444_caps() {
            Ok((h264, h265)) => println!("本机能编真彩：H.264 4:4:4 {h264} / H.265 4:4:4 {h265}"),
            Err(why) => {
                println!("本机不能编真彩：{why}");
                return Ok(());
            }
        }
        let mut pipe = match video::open(max_h, 60, 20000, video::Codec::H265, true, false) {
            Ok(p) => p,
            Err(e) => {
                println!("建真彩流水线失败：{e:#}");
                return Ok(());
            }
        };
        let (w, h) = pipe.size();
        let (t0, mut frames, mut keys, mut bytes, mut out) = (std::time::Instant::now(), 0u32, 0u32, 0usize, Vec::new());
        while t0.elapsed() < std::time::Duration::from_secs(secs) {
            if let Some(e) = pipe.next(std::time::Duration::from_millis(50)) {
                frames += 1;
                keys += e.key as u32;
                bytes += e.data.len();
                out.extend_from_slice(&e.data);
            }
        }
        std::fs::write(&path, &out)?;
        println!(
            "{w}x{h}：{secs} 秒出了 {frames} 帧（关键帧 {keys}），平均 {} kbps；流水线报告是不是 4:4:4：{}；码流已写到 {path}",
            bytes as u64 * 8 / 1000 / secs.max(1),
            pipe.chroma444()
        );
        return Ok(());
    }
    // 自检：--cursor-test —— 取一次系统当前的鼠标指针，打印尺寸、热点，并用字符画出它的轮廓
    #[cfg(target_os = "macos")]
    if has("--cursor-test") {
        match cursor::snapshot() {
            Some((w, h, hx, hy, px)) => {
                println!("指针 {w}x{h} 像素，热点 ({hx},{hy})，不透明像素 {} 个", px.chunks_exact(4).filter(|p| p[3] > 128).count());
                let step = (w as usize / 32).max(1);
                for y in (0..h as usize).step_by(step) {
                    let row: String = (0..w as usize).step_by(step).map(|x| {
                        let p = &px[(y * w as usize + x) * 4..][..4];
                        if p[3] < 64 { ' ' } else if p[0] as u32 + p[1] as u32 + p[2] as u32 > 380 { 'o' } else { '#' }
                    }).collect();
                    println!("{}", row.trim_end());
                }
            }
            None => println!("取不到指针"),
        }
        return Ok(());
    }
    // 不开界面、只跑已经配置好的端口隧道（服务器上长期挂着用）。需要先在界面里登录过一次
    if has("--tunnels") {
        init_logger("tunnels.log");
        tunnel_client::start();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            if has("--verbose") {
                println!("{}", tunnel_client::state());
            }
        }
    }
    // 把本机登记到账号名下 / 退出账号（不带界面的版本没有登录入口；没有归属账号的设备不组网）
    if has("--claim") {
        return match claim::code() {
            Ok((code, owners)) => {
                if !owners.is_empty() {
                    println!("这台设备现在归属账号：{}", owners.join("、"));
                }
                println!("认领码：{code}\n（10 分钟内有效，只能用一次）\n\n用浏览器打开服务器的网页控制台、登录你的账号，在“设备”页点“添加设备”，输入这个认领码，这台设备就登记到你的账号名下。");
                Ok(())
            }
            Err(e) => anyhow::bail!("{e}"),
        };
    }
    if has("--unclaim") {
        return match claim::release() {
            Ok(()) => {
                println!("这台设备已退出所有账号（退出后不再组网，直到重新登记）");
                Ok(())
            }
            Err(e) => anyhow::bail!("{e}"),
        };
    }
    // 组网组件（macOS，root 身份的小后台，只管创建虚拟网卡和加减路由，见 mesh_mac.rs）及它的安装 / 卸载
    #[cfg(target_os = "macos")]
    if let Some(r) = mesh_mac::cli(&args) {
        return r;
    }
    // 隐私屏 / 画笔的遮罩子进程（由被控端拉起，见 overlay.rs）
    if has("--overlay") {
        // 遮罩子进程的标准输出是和父进程说话用的；日志走标准错误（macOS 上并进 agent.log），Windows 正式版写 overlay.log
        init_logger("overlay.log");
        return overlay::child_main();
    }
    if has("--agent") || has("--worker") {
        return run_agent();
    }

    // Windows：不是从安装目录运行的，那就是刚下载的安装包。不显示界面、不让人找按钮，直接安装
    // （弹一次系统的管理员确认），装完打开安装好的那一份。已经装过的会被覆盖升级，设备码和设置保留
    #[cfg(windows)]
    if !setup_win::running_installed() {
        match setup_win::run_elevated(&std::env::current_exe()?, "--setup") {
            Ok(0) => {
                let _ = std::process::Command::new(setup_win::installed_exe()).spawn();
            }
            Ok(_) => {} // 安装过程自己已经报过错了
            Err(_) => setup_win::error("安装 SuperDesk 需要管理员权限。\n请重新运行安装程序，并在系统提示时选择“是”。"),
        }
        return Ok(());
    }
    #[cfg(feature = "ui")]
    {
        // 界面要用系统的 WebView2；极少数没有它的 Windows 上界面打不开，但被控端服务照常工作
        #[cfg(windows)]
        if !setup_win::has_webview2() {
            if !has("--hidden") {
                setup_win::info("这台电脑缺少 Microsoft Edge WebView2 运行时，界面打不开。\n被控端服务不受影响，仍在后台运行，这台电脑可以正常被远程控制。");
            }
            return Ok(());
        }
        #[cfg(windows)]
        if let Err(e) = setup_win::load_webview2_loader() {
            setup_win::error(&format!("界面启动失败：{e:#}"));
            return Err(e);
        }
        // 界面进程以前没有装日志：界面里的报错、隧道客户端的日志全都丢了
        init_logger("ui.log");
        ui::run()
    }
    // 不带界面的版本（Windows 7 兼容版）：双击图标只显示这台电脑的设备码和验证码
    #[cfg(not(feature = "ui"))]
    {
        // 双击图标：用浏览器打开本机管理页；被控端还没起来、或者浏览器打不开时，退回原来的提示框
        #[cfg(windows)]
        if !has("--hidden") {
            let opened = (0..10).find_map(|i| {
                if i > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                webui::local_url()
            })
            .is_some_and(|url| winutil::open_url(&url));
            if !opened {
                noui_card();
            }
        }
        #[cfg(target_os = "linux")]
        linux_card();
        Ok(())
    }
}

/// 无界面版的“界面”：一个消息框，告诉人怎么连这台电脑。被控端刚装好时状态文件可能还没写出来，等它几秒
#[cfg(all(windows, not(feature = "ui")))]
fn noui_card() {
    let cfg = config::read();
    let mut st = status::read();
    for _ in 0..10 {
        if st["state"].as_str().is_some_and(|s| !s.is_empty() && s != "stopped") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        st = status::read();
    }
    let state = match st["state"].as_str().unwrap_or_default() {
        "online" | "busy" => "已连上服务器，可以被远程控制",
        "" | "stopped" => "被控端服务还没有启动",
        _ => "还没连上服务器",
    };
    let msg = st["message"].as_str().unwrap_or_default();
    let code = st["access"]["code"].as_str().unwrap_or_default();
    let access = match access::mode(&cfg) {
        "off" => "凭设备码访问：已关闭（只有同账号的设备能连）".to_string(),
        "fixed" => "访问密码：使用已设置的固定密码".to_string(),
        _ if code.is_empty() => "验证码：暂时读不到，稍后再打开看".to_string(),
        _ => format!("验证码：{code}（每次重启会换）"),
    };
    setup_win::info(&format!(
        "SuperDesk {}（Windows 7 兼容版，只能被控）\n\n设备码：{}\n{access}\n\n状态：{state}{}\n\n在另一台电脑的 SuperDesk 里输入设备码和验证码，就能连到这台电脑。",
        update::VERSION,
        cfg.id,
        if msg.is_empty() { String::new() } else { format!("（{msg}）") },
    ));
}

/// Linux 服务器版不带参数运行：打印这台机器的设备码、验证码和状态，以及常用命令
#[cfg(all(target_os = "linux", not(feature = "ui")))]
fn linux_card() {
    let cfg = config::read();
    let st = status::read();
    println!("SuperDesk {}（Linux 服务器版：远程终端、文件传输、端口隧道、组网；没有画面）", update::VERSION);
    if cfg.server.is_empty() {
        println!("\n还没有配置。安装成服务并启动：\n  sudo superdesk --install --server ws://服务器地址:8765 [--key 接入密钥] [--name 名称] [--access-pass 固定密码]");
    } else {
        let state = match st["state"].as_str().unwrap_or_default() {
            "online" | "busy" => "已连上服务器",
            "" | "stopped" => "被控端没有在运行",
            _ => "还没连上服务器",
        };
        let msg = st["message"].as_str().unwrap_or_default();
        let code = st["access"]["code"].as_str().unwrap_or_default();
        println!("\n设备码：{}\n服务器：{}\n状态：{state}{}", cfg.id, cfg.server, if msg.is_empty() { String::new() } else { format!("（{msg}）") });
        match access::mode(&cfg) {
            "off" => println!("凭设备码访问：已关闭（只有同账号的设备能连）"),
            "fixed" => println!("访问密码：使用已设置的固定密码"),
            m => {
                println!("验证码：{}", if code.is_empty() { "暂时读不到（被控端没在运行？）" } else { code });
                if m == "both" {
                    println!("也可以用已设置的固定密码");
                } else {
                    println!("验证码每次重启会换；服务器上建议设一个固定密码：superdesk --install --access-pass 密码 --access-mode fixed");
                }
            }
        }
        let me = if cfg!(target_os = "linux") && unsafe { libc::geteuid() } != 0 { "sudo superdesk" } else { "superdesk" };
        match (webui::mode(&cfg), webui::local_url()) {
            ("off", _) => {}
            (_, None) => println!("管理页：被控端没在运行，或者当前用户读不到它的状态（试试 {me}）"),
            ("lan", Some(url)) => {
                let port = url.split(':').nth(2).and_then(|s| s.split('/').next()).unwrap_or("8769");
                println!("管理页：内网的浏览器打开 http://这台机器的地址:{port}/ ，输管理密码{}", if cfg.admin_hash.is_empty() { "（还没设：superdesk --install --admin-pass 密码）" } else { "" });
            }
            (_, Some(url)) => println!("管理页（只有本机能开）：{url}"),
        }
        println!("组网：{}", if !mesh::supported() { "不可用（要 root，且系统有 /dev/net/tun）" } else if cfg.net { "已开启" } else { "未开启（--install --net on 开启）" });
        println!("组网要先把设备登记到账号名下：superdesk --claim 生成认领码，在网页控制台“设备”页输入");
        if cfg.net && mesh::supported() {
            println!("开放网段：{}", if cfg.net_subnets.is_empty() { "无（--install --net-subnets 192.168.3.0/24 开放本机所在的网段）".to_string() } else { cfg.net_subnets.clone() });
        }
    }
    println!("\n命令：\n  superdesk --install [--server … --key …]   保存设置，装成 systemd 服务并（重新）启动\n  superdesk --uninstall                      停止并移除服务\n  superdesk --agent                          在前台运行被控端（不用 systemd 时）\n  superdesk --netdiag                        检测到服务器和中继的网络");
}

/// 文件传输引擎的自检：上传一个大文件和一个带子目录的文件夹，再把它们整个下载回来，逐个文件比对内容
#[cfg(feature = "ui")]
async fn ft_selftest(device: String, work: std::path::PathBuf) -> Result<String, String> {
    use serde_json::json;
    use std::time::Duration;
    let es = |e: std::io::Error| e.to_string();
    // 造测试数据：一个 5MB 的文件，一个文件夹（里面有小文件、空文件、子目录、中文名）
    let src = work.join("src");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(src.join("包/子目录/更深")).map_err(es)?;
    let blob = |n: usize, seed: u8| (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect::<Vec<u8>>();
    std::fs::write(src.join("大文件.bin"), blob(5 * 1024 * 1024 + 123, 7)).map_err(es)?;
    std::fs::write(src.join("包/a.txt"), b"hello").map_err(es)?;
    std::fs::write(src.join("包/空.dat"), b"").map_err(es)?;
    std::fs::write(src.join("包/子目录/b.bin"), blob(300_000, 3)).map_err(es)?;
    std::fs::write(src.join("包/子目录/更深/中文 名字.txt"), "内容".as_bytes()).map_err(es)?;

    ft::history_at(work.join("history.json"));
    let id = ft::open(device.clone());
    let wait = |what: &'static str, secs: u64, ok: fn(&serde_json::Value) -> Result<bool, String>| async move {
        for _ in 0..secs * 10 {
            let st = ft::state(id)?;
            if st["state"] == "closed" {
                return Err(format!("{what}：连接断了（{}）", st["message"].as_str().unwrap_or_default()));
            }
            if ok(&st)? {
                return Ok(st);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(format!("{what}：{secs} 秒没等到"))
    };
    wait("连接", 40, |st| Ok(st["state"] == "ready")).await?;
    let all_done = |st: &serde_json::Value| -> Result<bool, String> {
        let ts = st["tasks"].as_array().cloned().unwrap_or_default();
        if let Some(bad) = ts.iter().find(|t| t["state"] == "failed") {
            return Err(format!("任务失败：{} —— {}", bad["name"], bad["msg"]));
        }
        Ok(!ts.is_empty() && ts.iter().all(|t| t["state"] == "done"))
    };
    // 远端：在它的主目录下建一个测试目录
    let home = ft::ls(id, true, None).await?;
    let (rhome, sep) = (home["path"].as_str().unwrap_or_default().to_string(), home["sep"].as_str().unwrap_or("/").to_string());
    let rdir = ft::mkdir(id, true, rhome.clone(), format!("sd-ft-test-{}", std::process::id())).await?;
    // 上传
    let t0 = std::time::Instant::now();
    ft::enqueue(id, true, src.to_string_lossy().to_string(), rdir.clone(), vec![json!({ "name": "大文件.bin", "dir": false, "size": 5 * 1024 * 1024 + 123 }), json!({ "name": "包", "dir": true })], "/".into())?;
    wait("上传", 120, all_done).await?;
    let up_secs = t0.elapsed().as_secs_f64();
    let listed = ft::ls(id, true, Some(rdir.clone())).await?;
    let names: Vec<String> = listed["entries"].as_array().map(|a| a.iter().filter_map(|e| e["name"].as_str().map(String::from)).collect()).unwrap_or_default();
    ft::clear(id)?;
    // 再整个下载回来
    let back = work.join("back");
    std::fs::create_dir_all(&back).map_err(es)?;
    let t1 = std::time::Instant::now();
    ft::enqueue(id, false, rdir.clone(), back.to_string_lossy().to_string(), vec![json!({ "name": "大文件.bin", "dir": false }), json!({ "name": "包", "dir": true })], sep)?;
    wait("下载", 120, all_done).await?;
    let down_secs = t1.elapsed().as_secs_f64();
    // 逐个比对
    let mut checked = 0;
    for rel in ["大文件.bin", "包/a.txt", "包/空.dat", "包/子目录/b.bin", "包/子目录/更深/中文 名字.txt"] {
        let (a, b) = (std::fs::read(src.join(rel)).map_err(es)?, std::fs::read(back.join(rel)).map_err(|e| format!("下载回来的 {rel} 读不到：{e}"))?);
        if a != b {
            return Err(format!("{rel} 内容对不上（原 {} 字节，回来 {} 字节）", a.len(), b.len()));
        }
        checked += 1;
    }
    // 取消：传一个大文件，中途取消，远端不应留下半截文件
    std::fs::write(src.join("要取消的.bin"), blob(40 * 1024 * 1024, 9)).map_err(es)?;
    ft::clear(id)?;
    ft::enqueue(id, true, src.to_string_lossy().to_string(), rdir.clone(), vec![json!({ "name": "要取消的.bin", "dir": false, "size": 40 * 1024 * 1024 })], "/".into())?;
    wait("取消前等它传起来", 30, |st| Ok(st["tasks"][0]["done"].as_u64().unwrap_or(0) > 1_000_000)).await?;
    ft::cancel(id, 0)?;
    wait("取消", 20, |st| Ok(st["tasks"][0]["state"] == "cancelled")).await?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let after = ft::ls(id, true, Some(rdir.clone())).await?;
    let leftover = after["entries"].as_array().is_some_and(|a| a.iter().any(|e| e["name"] == "要取消的.bin"));
    if leftover {
        return Err("取消后远端还留着半截文件".into());
    }
    // 关窗口不中断：传到一半“关窗口”，再“开窗口”应该接回同一条连接，任务照常传完
    ft::enqueue(id, true, src.to_string_lossy().to_string(), rdir.clone(), vec![json!({ "name": "要取消的.bin", "dir": false, "size": 40 * 1024 * 1024 })], "/".into())?;
    wait("关窗口前等它传起来", 30, |st| Ok(st["tasks"].as_array().and_then(|a| a.last()).and_then(|t| t["done"].as_u64()).unwrap_or(0) > 1_000_000)).await?;
    ft::detach(id);
    let mid = ft::state(id)?["tasks"].as_array().and_then(|a| a.last()).map(|t| t["state"].as_str().unwrap_or("").to_string()).unwrap_or_default();
    if mid != "running" {
        return Err(format!("关窗口后任务状态变成了 {mid}"));
    }
    let again = ft::open(device.clone());
    if again != id {
        return Err(format!("关窗口后任务没有留在后台（原连接 {id}，重开得到 {again}）"));
    }
    wait("后台续传", 120, |st| Ok(st["tasks"].as_array().and_then(|a| a.last()).is_some_and(|t| t["state"] == "done"))).await?;
    // 没活了再关窗口：连接应该收掉；重开是一条新连接，但以前的记录还在
    ft::detach(id);
    tokio::time::sleep(Duration::from_millis(300)).await;
    if ft::state(id).is_ok() {
        return Err("没有任务时关窗口，连接没有收掉".into());
    }
    let id3 = ft::open(device);
    let st = ft::state(id3)?;
    let old: Vec<String> = st["tasks"].as_array().map(|a| a.iter().filter(|t| t["old"] == true).map(|t| format!("{}:{}", t["name"].as_str().unwrap_or(""), t["state"].as_str().unwrap_or(""))).collect()).unwrap_or_default();
    ft::close(id3);
    if old.len() != 2 || !old[0].ends_with("cancelled") || !old[1].ends_with("done") {
        return Err(format!("重开后的传输记录不对：{old:?}"));
    }
    Ok(format!("通过：上传 {up_secs:.1} 秒，下载 {down_secs:.1} 秒，比对 {checked} 个文件全部一致；远端目录里有 {names:?}；取消后没有残留；关窗口后台续传、重开接回、传输记录都正常。远端测试目录 {rdir}"))
}
