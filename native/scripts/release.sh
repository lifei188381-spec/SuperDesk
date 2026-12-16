#!/bin/sh
# 打正式包：Mac（dmg 安装盘 + 升级用 zip）和 Windows（单个 exe，既是安装包也是升级包），并生成签过名的升级清单。
# 默认打通用包：不内置服务器地址和接入密钥。服务器发安装包时把自己的地址写进文件名，客户端第一次运行从文件名里取。
# 想打内置地址的私有包，在 ~/.config/superdesk-dev/release.env（不进代码仓库）里写：
#   SUPERDESK_SERVER=ws://你的域名:8765
#   SUPERDESK_KEY=接入密钥（服务器要求时才写）
# 产物在 dist/release/，整个目录的内容传到服务器的 releases/ 下即可。
# 可以拆成两段跑（编译搬到 GitHub 上，签名留在本机；见 .github/workflows/desktop.yml 和 scripts/release-from-github.sh）：
#   BUILD_ONLY=1 ONLY="mac win win7 win7x86"  只编译，裸的可执行文件放到 dist/bin/，不碰任何签名密钥
#   BIN_DIR=<目录>                             不编译，用那个目录里已经编好的可执行文件来打包、签名
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/superdesk-target}"
CONF="$HOME/.config/superdesk-dev"
if [ -f "$CONF/release.env" ]; then set -a; . "$CONF/release.env"; set +a; fi
# 升级包验签公钥编进程序：环境变量给了就用（GitHub 上是仓库变量），否则用本机签名密钥对应的那把
if [ -z "$SUPERDESK_UPDATE_PUBKEY" ] && [ -z "$BUILD_ONLY" ]; then
  node scripts/sign-release.mjs --init >/dev/null
  SUPERDESK_UPDATE_PUBKEY="$(cat "$CONF/update-pub.b64")"
fi
export SUPERDESK_UPDATE_PUBKEY
[ -n "$SUPERDESK_UPDATE_PUBKEY" ] || echo "注意：没有升级包验签公钥（SUPERDESK_UPDATE_PUBKEY），编出来的程序不会自动升级"
VER=$(awk -F'"' '/^version/ {print $2; exit}' Cargo.toml)
OUT="dist/release"
BIN="dist/bin"
# 要哪几个：mac win win7 win7x86。没给 ONLY 时照老的开关（SKIP_WIN / WIN7 / WIN7_X86）
if [ -z "$ONLY" ]; then
  ONLY="mac"
  [ -n "$SKIP_WIN" ] || ONLY="$ONLY win"
  [ -z "$WIN7" ] || ONLY="$ONLY win7"
  [ -z "$WIN7$WIN7_X86" ] || [ -z "$WIN7_X86" ] || ONLY="$ONLY win7x86"
fi
want() { case " $ONLY " in *" $1 "*) return 0 ;; *) return 1 ;; esac; }

if [ -z "$BIN_DIR" ]; then
  rm -rf "$BIN"; mkdir -p "$BIN"
  # 界面（Vue）必须在编译前构建好：Tauri 在编译时把 native/ui/ 整个打进程序（新界面在 ui/v/ 下，没有就退回旧页面）
  echo "== 构建界面 frontend/ → native/ui/v/ 和 web/console/ =="
  ( cd ../frontend && { [ -d node_modules ] || npm ci; } && npm run build )
  [ -f ui/v/index.html ] && [ -f ui/v/files.html ] || { echo "界面构建失败：ui/v/ 下没有产物"; exit 1; }

  echo "== 编译 ${VER}（${ONLY}）=="
  if want mac; then
    cargo build --release
    cp "$CARGO_TARGET_DIR/release/superdesk" "$BIN/superdesk-mac-arm64"
  fi
  if want win; then
    cargo build --release --target x86_64-pc-windows-gnu
    cp "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/superdesk.exe" "$BIN/superdesk-win-x64.exe"
  fi
  # Windows 7 兼容版（不带界面，只能被控）。需要 nightly 工具链和标准库源码：
  #   rustup toolchain install nightly --profile minimal --component rust-src
  # 这两个目标的库搜索路径只在这里按仓库的实际位置给（.cargo/config.toml 里不写，原因见那里的注释）
  NIGHTLY="${NIGHTLY:-nightly}"
  MINGW="$(brew --prefix mingw-w64 2>/dev/null || echo /opt/homebrew/opt/mingw-w64)"
  W7FLAGS="-C link-arg=-static-libgcc -C link-arg=-static-libstdc++ -C link-arg=-static -C link-arg=-mcrtdll=msvcrt-os"
  if want win7; then
    CARGO_TARGET_X86_64_WIN7_WINDOWS_GNU_RUSTFLAGS="-L native=$PWD/win/mingw-msvcrt/x86_64 -L native=$MINGW/toolchain-x86_64/x86_64-w64-mingw32/lib $W7FLAGS" \
      cargo "+$NIGHTLY" build --release -Zbuild-std=std,panic_abort --target x86_64-win7-windows-gnu --no-default-features --features win7
    cp "$CARGO_TARGET_DIR/x86_64-win7-windows-gnu/release/superdesk.exe" "$BIN/superdesk-win7-x64.exe"
  fi
  # 32 位：本机 mingw 的 32 位工具链的异常处理方式（SJLJ）和 Rust 要的（DWARF）不一致，链接不上。
  # 所以 32 位包用“出错即终止”模式，不需要那套异常处理；进程万一崩了由系统服务重新拉起
  if want win7x86; then
    CARGO_TARGET_I686_WIN7_WINDOWS_GNU_RUSTFLAGS="-L native=$PWD/win/mingw-msvcrt/i686 -L native=$MINGW/toolchain-i686/i686-w64-mingw32/lib $W7FLAGS" CARGO_PROFILE_RELEASE_PANIC=abort \
      cargo "+$NIGHTLY" build --release -Zbuild-std=std,panic_abort --target i686-win7-windows-gnu --no-default-features --features win7
    cp "$CARGO_TARGET_DIR/i686-win7-windows-gnu/release/superdesk.exe" "$BIN/superdesk-win7-x86.exe"
  fi
  # Windows 7 兼容版只能依赖系统自带的老 C 运行库 msvcrt.dll；链上了 Windows 10 才有的通用 C 运行库（api-ms-win-crt-*.dll），
  # 在没打补丁的 Windows 7 上一启动就报“丢失 api-ms-win-crt-….dll”。0.12.108 起在 GitHub 上编出过这种包，这里拦住，并把线索打出来
  for f in "$BIN/superdesk-win7-x64.exe" "$BIN/superdesk-win7-x86.exe"; do
    [ -f "$f" ] || continue
    if x86_64-w64-mingw32-objdump -p "$f" | grep -q 'DLL Name: api-ms-win-crt'; then
      echo "错误：$f 依赖 Windows 10 才有的通用 C 运行库，Windows 7 上起不来"
      echo "-- 线索：仓库位置 ${PWD}，mingw $MINGW"
      ls -l win/mingw-msvcrt/*/libmsvcrt.a
      env | grep -E 'RUSTFLAGS|CFLAGS' || true
      x86_64-w64-mingw32-objdump -p "$f" | grep 'DLL Name' | sort -u
      echo "-- locale: $(locale 2>/dev/null | tr '\n' ' ')"
      if [ "$f" = "$BIN/superdesk-win7-x64.exe" ]; then
        echo "-- 重新链接一次，看链接器实际收到的参数和用了哪些库"
        CARGO_TARGET_X86_64_WIN7_WINDOWS_GNU_RUSTFLAGS="-L native=$PWD/win/mingw-msvcrt/x86_64 -L native=$MINGW/toolchain-x86_64/x86_64-w64-mingw32/lib $W7FLAGS" \
          cargo "+$NIGHTLY" rustc --release -Zbuild-std=std,panic_abort --target x86_64-win7-windows-gnu --no-default-features --features win7 --bin superdesk -- --print link-args -C link-arg=-Wl,--trace 2>&1 \
          | tr ' ' '\n' | grep -E 'msvcrt|ucrt|api-ms|mcrtdll|^-L|^"-L|\.a\)?$' | sort -u | head -80
      fi
      exit 1
    fi
  done
  BIN_DIR="$BIN"
fi
if [ -n "$BUILD_ONLY" ]; then
  ls -lh "$BIN"
  exit 0
fi
[ -f "$BIN_DIR/superdesk-mac-arm64" ] || { echo "$BIN_DIR 里没有 superdesk-mac-arm64"; exit 1; }
rm -rf "$OUT" dist/stage; mkdir -p "$OUT" dist/stage

echo "== Mac 应用包 =="
APP="dist/stage/SuperDesk.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>local.superdesk.agent</string>
  <key>CFBundleName</key><string>SuperDesk</string>
  <key>CFBundleDisplayName</key><string>SuperDesk</string>
  <key>CFBundleExecutable</key><string>SuperDesk</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VER</string>
  <key>CFBundleVersion</key><string>$VER</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSAppTransportSecurity</key><dict><key>NSAllowsArbitraryLoads</key><true/></dict>
  <key>NSMicrophoneUsageDescription</key><string>远程控制时把你的声音传给对方电脑</string>
  <key>NSCameraUsageDescription</key><string>把屏幕共享进会议时，在画面上显示你的摄像头小窗</string>
</dict></plist>
PLIST
install -m 0755 "$BIN_DIR/superdesk-mac-arm64" "$APP/Contents/MacOS/SuperDesk"
cp icons/icon.icns "$APP/Contents/Resources/icon.icns"
# 被控端放在包内独立的后台组件里（不进程序坞、自己的包标识），这样它在跑时双击图标仍能打开界面。
# 外层应用保持原来的包标识 local.superdesk.agent：macOS 把包内组件的录屏 / 辅助功能授权算在外层应用头上
HELPER="$APP/Contents/Helpers/SuperDesk Agent.app"
mkdir -p "$HELPER/Contents/MacOS" "$HELPER/Contents/Resources"
cat > "$HELPER/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>local.superdesk.helper</string>
  <key>CFBundleName</key><string>SuperDesk</string>
  <key>CFBundleDisplayName</key><string>SuperDesk</string>
  <key>CFBundleExecutable</key><string>superdesk-agent</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VER</string>
  <key>CFBundleVersion</key><string>$VER</string>
  <key>LSUIElement</key><true/>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSCameraUsageDescription</key><string>把屏幕共享进会议时，在画面上显示你的摄像头小窗</string>
</dict></plist>
PLIST
install -m 0755 "$BIN_DIR/superdesk-mac-arm64" "$HELPER/Contents/MacOS/superdesk-agent"
cp icons/icon.icns "$HELPER/Contents/Resources/icon.icns"
# 固定的包标识 + 固定的签名证书：升级后 macOS 的录屏 / 辅助功能授权依然有效
K="$HOME/Library/Keychains/superdesk-dev.keychain-db"
security unlock-keychain -p "$(cat "$CONF/keychain-pass")" "$K"
ID=$(security find-identity -p codesigning "$K" | awk '/SuperDesk Dev Signing/ {print $2; exit}')
codesign --force --keychain "$K" -s "$ID" "$HELPER"
codesign --force --keychain "$K" -s "$ID" "$APP"
codesign --verify --deep --strict "$APP"

ditto -c -k --keepParent "$APP" "$OUT/SuperDesk-$VER-mac-arm64.zip"
ln -s /Applications dist/stage/Applications
hdiutil create -quiet -volname SuperDesk -srcfolder dist/stage -ov -format UDZO "$OUT/SuperDesk-$VER-mac-arm64.dmg"

# 其余平台：目录里有哪个就带哪个（Linux 版由 GitHub 上的另一个工作流编）
for pair in "win-x64.exe:win-x64.exe" "win7-x64.exe:win7-x64.exe" "win7-x86.exe:win7-x86.exe" "linux-x64:linux-x64" "linux-arm64:linux-arm64"; do
  src="$BIN_DIR/superdesk-${pair%%:*}"
  [ -f "$src" ] && cp "$src" "$OUT/SuperDesk-$VER-${pair##*:}"
done
node scripts/sign-release.mjs "$OUT" "$VER"
ls -lh "$OUT"
