# 网页端软件解码器（WebAssembly）

`web/sddec.js`、`web/sddec.wasm` 由这里编译出来，产物进仓库（web/ 没有构建步骤）。页面在浏览器自己解不了某种画面时用它，主要是真彩 4:4:4：手机、Mac 的 WKWebView 这类浏览器的解码器只出 4:2:0。选择逻辑见 `web/h265wc.js`，worker 见 `web/sddec-worker.js`。

- `sddec.c`：在 FFmpeg 外面包一层最薄的接口。输入一帧完整的 Annex-B 码流，输出 8 位 YUV 平面。
- `build.sh`：下载 FFmpeg 源码，只开 H.264 / H.265 两个解码器，不带线程，带 WebAssembly SIMD。

## 编译

```bash
source ~/.cache/emsdk/emsdk_env.sh
wasm/build.sh
```

FFmpeg 的源码和中间产物放在 `~/.cache/sdwasm/`。改了 `sddec.c` 时重新跑一遍即可；要换 FFmpeg 版本时，删掉对应目录再跑。

## 性能

在 Apple M4 上用 node 实测，2560×1440 4:4:4 的动态画面：

| 格式 | 每帧耗时 |
| --- | --- |
| H.265 | 约 6.6 毫秒 |
| H.264 | 约 2.9 毫秒 |

手机大约慢 3～5 倍。页面的处理方式：

- 软解时把画面限制在电脑 2K / 60 帧、手机 1080p / 30 帧。
- 按实测的每帧耗时请被控端调整帧率，见 `web/app.js` 的 `softFps`。

## 许可

用到的是 FFmpeg 9.1 的 LGPL 部分：编译时没开 `--enable-gpl` 和 `--enable-nonfree`，用到的代码都按 LGPL 2.1 或更新版本授权。

- 源码：<https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz>
- 编译参数：见 `build.sh`
- 许可全文：FFmpeg 源码里的 `COPYING.LGPLv2.1`
