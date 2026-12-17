// screencapturekit 的 Swift 桥接需要 Swift 兼容库。它的构建脚本按完整 Xcode 的目录结构找，
// 只装了“命令行工具”的机器上找不到，这里按 xcode-select 的结果把两种位置都加进链接搜索路径。
fn main() {
    // 这几个值在编译时内置进程序：默认服务器、接入密钥、升级包签名公钥
    for k in ["SUPERDESK_SERVER", "SUPERDESK_KEY", "SUPERDESK_UPDATE_PUBKEY"] {
        println!("cargo:rerun-if-env-changed={k}");
    }
    #[cfg(feature = "ui")]
    bundle_remote_stage();
    #[cfg(feature = "ui")]
    tauri_build::build();
    // 不带界面的版本（Windows 7 兼容版）没有 tauri 帮忙嵌资源，自己把图标和程序清单编进去。
    // 清单必不可少：声明使用 6.0 版公共控件库（授权确认框要用）、声明支持的系统版本
    #[cfg(not(feature = "ui"))]
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
        let (windres, fmt) = if arch == "x86" { ("i686-w64-mingw32-windres", "pe-i386") } else { ("x86_64-w64-mingw32-windres", "pe-x86-64") };
        let obj = out.join("resource.o");
        let ok = std::process::Command::new(windres)
            .args(["-O", "coff", "-F", fmt, "win/noui.rc", "-o"])
            .arg(&obj)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(ok, "windres 编译资源失败");
        println!("cargo:rustc-link-arg-bins={}", obj.display());
        println!("cargo:rerun-if-changed=win/noui.rc");
        println!("cargo:rerun-if-changed=win/noui.manifest");
    }
    let dev = std::process::Command::new("xcode-select")
        .arg("-p")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "/Library/Developer/CommandLineTools".into());
    for p in [
        format!("{dev}/usr/lib/swift/macosx"),
        format!("{dev}/Toolchains/XcodeDefault.xctoolchain/usr/lib/swift/macosx"),
    ] {
        if std::path::Path::new(&p).exists() {
            println!("cargo:rustc-link-search=native={p}");
        }
    }
    // 组网的虚拟网卡组件（src/mesh_win.rs）：win/wintun-amd64.dll 在就打进 64 位 Windows 版（cfg sd_wintun），
    // 不在就不带，那样的构建不报组网能力。文件来自 https://www.wintun.net/ 的官方包（bin/amd64/wintun.dll，带微软签名）
    println!("cargo:rustc-check-cfg=cfg(sd_wintun)");
    println!("cargo:rerun-if-changed=win/wintun-amd64.dll");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64") && std::path::Path::new("win/wintun-amd64.dll").exists() {
        println!("cargo:rustc-cfg=sd_wintun");
    }
    println!("cargo:rerun-if-changed=build.rs");
}

/// 远控舞台（web/remote.html 和它用到的脚本、样式）复制到 ui/r/，随界面一起打进程序：
/// 客户端的远控窗口从本地加载这一页，不再从服务器加载（服务器只负责信令和中继）。
/// 本地页面算“安全上下文”，WebCodecs 等只在安全上下文里才有的接口也能用。
/// 网页端和客户端用的是同一份源文件，只在这里复制；ui/r/ 不进代码仓库
#[cfg(feature = "ui")]
fn bundle_remote_stage() {
    const FILES: [&str; 22] = [
        "remote.html", "theme-init.js", "telemetry.js", "style.css", "mobile.css", "icon.svg", "apple-touch-icon.png", "manifest.webmanifest",
        "h265wc.js", "h265wc-worker.js", "sddec-worker.js", "sddec.js", "sddec.wasm", "audio.js", "vdisplay.js", "identity.js", "pair.js", "app.js", "annotate.js", "security.js",
        "mobile.js", "gamepad.js",
    ];
    // xterm 的文件服务器是从 node_modules 里给的，这里用 ui/vendor/ 里那份
    const VENDOR: [&str; 3] = ["xterm.js", "xterm.css", "addon-fit.js"];
    let out = std::path::Path::new("ui/r");
    std::fs::create_dir_all(out.join("vendor")).expect("建不了 ui/r/");
    for f in FILES {
        let src = format!("../web/{f}");
        println!("cargo:rerun-if-changed={src}");
        copy_if_changed(&src, &out.join(f));
    }
    for f in VENDOR {
        let src = format!("ui/vendor/{f}");
        println!("cargo:rerun-if-changed={src}");
        copy_if_changed(&src, &out.join("vendor").join(f));
    }
}

/// 内容一样就不写，免得改了文件时间、让 tauri 以为资源变了又整个重编
#[cfg(feature = "ui")]
fn copy_if_changed(src: &str, dst: &std::path::Path) {
    let data = std::fs::read(src).unwrap_or_else(|e| panic!("读不了 {src}：{e}"));
    if std::fs::read(dst).ok().as_deref() != Some(&data[..]) {
        std::fs::write(dst, &data).unwrap_or_else(|e| panic!("写不了 {}：{e}", dst.display()));
    }
}
