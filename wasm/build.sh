#!/bin/bash
# 编译网页端软件解码器：FFmpeg（只要 H.264 / H.265 解码器，LGPL，不开 GPL 部分）+ sddec.c → web/sddec.js、web/sddec.wasm
# 需要 emscripten（emsdk）：source ~/.cache/emsdk/emsdk_env.sh
# 用法：wasm/build.sh   （FFmpeg 源码下载、编译在 ~/.cache/sdwasm/，产物进仓库）
set -euo pipefail
FFVER=${FFVER:-9.1}
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=${SDWASM_DIR:-$HOME/.cache/sdwasm}
OUT="$HERE/../web"
mkdir -p "$WORK"
cd "$WORK"
[ -d "ffmpeg-$FFVER" ] || { curl -fsSLO "https://ffmpeg.org/releases/ffmpeg-$FFVER.tar.xz"; tar xf "ffmpeg-$FFVER.tar.xz"; }
cd "ffmpeg-$FFVER"
if [ ! -f libavcodec/libavcodec.a ]; then
  emconfigure ./configure --target-os=none --arch=x86_32 --enable-cross-compile \
    --disable-x86asm --disable-inline-asm --disable-stripping --disable-runtime-cpudetect --disable-autodetect \
    --disable-programs --disable-doc --disable-debug --disable-network --disable-pthreads --disable-w32threads --disable-os2threads \
    --disable-everything --disable-avdevice --disable-avformat --disable-swresample --disable-swscale --disable-avfilter \
    --enable-decoder=h264,hevc \
    --cc=emcc --cxx=em++ --objcc=emcc --dep-cc=emcc --ar=emar --ranlib=emranlib --nm=emnm \
    --extra-cflags="-O3 -msimd128"
  make -j"${JOBS:-4}"
fi
emcc -O3 -msimd128 -I. "$HERE/sddec.c" libavcodec/libavcodec.a libavutil/libavutil.a \
  -s MODULARIZE=1 -s EXPORT_NAME=SDDec -s ENVIRONMENT=worker -s ALLOW_MEMORY_GROWTH=1 -s INITIAL_MEMORY=64MB \
  -s FILESYSTEM=0 -s EXPORTED_FUNCTIONS=_dec_open,_dec_close,_dec_buf,_dec_info,_dec_decode \
  -s EXPORTED_RUNTIME_METHODS=HEAPU8,HEAP32 \
  -o "$OUT/sddec.js"
ls -la "$OUT/sddec.js" "$OUT/sddec.wasm"
