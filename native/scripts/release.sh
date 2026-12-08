#!/bin/sh
# 打正式包：Mac（dmg 安装盘 + 升级用 zip）和 Windows（单个 exe，既是安装包也是升级包），并生成签过名的升级清单。
# 默认打通用包：不内置服务器地址和接入密钥。服务器发安装包时把自己的地址写进文件名，客户端第一次运行从文件名里取。
# 想打内置地址的私有包，在 ~/.config/superdesk-dev/release.env（不进代码仓库）里写：
#   SUPERDESK_SERVER=ws://你的域名:8765
#   SUPERDESK_KEY=接入密钥（服务器要求时才写）
# 产物在 dist/release/，整个目录的内容传到服务器的 releases/ 下即可。
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/superdesk-target}"
CONF="$HOME/.config/superdesk-dev"
if [ -f "$CONF/release.env" ]; then set -a; . "$CONF/release.env"; set +a; fi
node scripts/sign-release.mjs --init >/dev/null
export SUPERDESK_UPDATE_PUBKEY="$(cat "$CONF/update-pub.b64")"
VER=$(awk -F'"' '/^version/ {print $2; exit}' Cargo.toml)
OUT="dist/release"
rm -rf "$OUT" dist/stage; mkdir -p "$OUT" dist/stage

# 界面（Vue）必须在编译前构建好：Tauri 在编译时把 native/ui/ 整个打进程序（新界面在 ui/v/ 下，没有就退回旧页面）
echo "== 构建界面 frontend/ → native/ui/v/ 和 web/console/ =="
( cd ../frontend && { [ -d node_modules ] || npm ci; } && npm run build )
[ -f ui/v/index.html ] && [ -f ui/v/files.html ] || { echo "界面构建失败：ui/v/ 下没有产物"; exit 1; }

echo "== 编译 $VER =="
cargo build --release
[ -n "$SKIP_WIN" ] || cargo build --release --target x86_64-pc-windows-gnu
# Windows 7 兼容版（不带界面，只能被控）：WIN7=1 时才编。需要 nightly 工具链和标准库源码
#   rustup toolchain install nightly --profile minimal --component rust-src
if [ -n "$WIN7" ]; then
  cargo +nightly build --release -Zbuild-std=std,panic_abort --target x86_64-win7-windows-gnu --no-default-features --features win7
  # 32 位：本机 mingw 的 32 位工具链的异常处理方式（SJLJ）和 Rust 要的（DWARF）不一致，链接不上。
  # 所以 32 位包用“出错即终止”模式，不需要那套异常处理；进程万一崩了由系统服务重新拉起
  [ -z "$WIN7_X86" ] || CARGO_PROFILE_RELEASE_PANIC=abort cargo +nightly build --release -Zbuild-std=std,panic_abort --target i686-win7-windows-gnu --no-default-features --features win7
fi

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
</dict></plist>
PLIST
cp "$CARGO_TARGET_DIR/release/superdesk" "$APP/Contents/MacOS/SuperDesk"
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
</dict></plist>
PLIST
cp "$CARGO_TARGET_DIR/release/superdesk" "$HELPER/Contents/MacOS/superdesk-agent"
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

if [ -z "$SKIP_WIN" ]; then
  cp "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/superdesk.exe" "$OUT/SuperDesk-$VER-win-x64.exe"
fi
if [ -n "$WIN7" ]; then
  cp "$CARGO_TARGET_DIR/x86_64-win7-windows-gnu/release/superdesk.exe" "$OUT/SuperDesk-$VER-win7-x64.exe"
  [ -z "$WIN7_X86" ] || cp "$CARGO_TARGET_DIR/i686-win7-windows-gnu/release/superdesk.exe" "$OUT/SuperDesk-$VER-win7-x86.exe"
fi
node scripts/sign-release.mjs "$OUT" "$VER"
ls -lh "$OUT"
