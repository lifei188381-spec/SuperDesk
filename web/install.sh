#!/bin/sh
# SuperDesk Linux 服务器版一键安装（远程终端、文件传输、端口隧道、组网；没有画面）。
#
#   curl -fsSL http://服务器:8765/install.sh | sudo sh -s -- --server ws://服务器:8765 \
#        [--name 名称] [--access-pass 固定密码 --access-mode fixed] [--net on [--net-subnets 192.168.3.0/24]]
#
# 做的事：从 --server 那台服务器的 /releases/ 下载对应架构的程序，放到 /usr/local/bin/superdesk，
# 然后 superdesk --install（保存设置、装成 systemd 服务并启动）。重复运行就是升级。
# 卸载：sudo superdesk --uninstall && sudo rm /usr/local/bin/superdesk
set -eu

say() { printf '%s\n' "$*"; }
die() { say "安装失败：$*" >&2; exit 1; }

SERVER=""
prev=""
for a in "$@"; do
  [ "$prev" = "--server" ] && SERVER="$a"
  prev="$a"
done
[ -n "$SERVER" ] || die "要给服务器地址：--server ws://服务器:8765（服务器要接入密钥的话再加 --key 接入密钥）"
case "$SERVER" in
  ws://*) BASE="http://${SERVER#ws://}" ;;
  wss://*) BASE="https://${SERVER#wss://}" ;;
  http://*|https://*) BASE="$SERVER" ;;
  *) die "服务器地址要以 ws:// 或 wss:// 开头" ;;
esac
BASE="${BASE%/}"; BASE="${BASE%/ws}"

[ "$(uname -s)" = "Linux" ] || die "这个脚本只给 Linux 用"
case "$(uname -m)" in
  x86_64|amd64) ARCH=x64; KEY=linux-x86_64 ;;
  aarch64|arm64) ARCH=arm64; KEY=linux-aarch64 ;;
  *) die "暂时只有 x86_64 和 arm64 的包（这台是 $(uname -m)）" ;;
esac
[ "$(id -u)" = "0" ] || die "要用 root 运行（sudo）：装系统服务和组网都需要"

# 连不上时 15 秒就放弃，不一直等
if command -v curl >/dev/null 2>&1; then get() { curl -fsSL --connect-timeout 15 "$1"; }; save() { curl -fsSL --connect-timeout 15 -o "$2" "$1"; }
elif command -v wget >/dev/null 2>&1; then get() { wget -T 15 -qO- "$1"; }; save() { wget -T 15 -qO "$2" "$1"; }
else die "要有 curl 或 wget"; fi

META=$(get "$BASE/releases/latest.json" | tr -d '\n') || die "读不到 $BASE/releases/latest.json"
VER=$(printf '%s' "$META" | sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([0-9][0-9.]*\)".*/\1/p')
[ -n "$VER" ] || die "latest.json 里没有版本号"
FILE="SuperDesk-$VER-linux-$ARCH"
# latest.json 里有这个架构的条目时核对 SHA-256
SUM=$(printf '%s' "$META" | sed -n "s/.*\"$KEY\"[[:space:]]*:[[:space:]]*{[^}]*\"sha256\"[[:space:]]*:[[:space:]]*\"\([0-9a-f]\{64\}\)\".*/\1/p")

TMP=$(mktemp)
trap 'rm -f "$TMP"' EXIT
say "下载 $BASE/releases/$FILE"
save "$BASE/releases/$FILE" "$TMP" || die "下载失败（服务器上还没有放 Linux 版？）"
if [ -n "$SUM" ]; then
  GOT=$(sha256sum "$TMP" | cut -d' ' -f1)
  [ "$GOT" = "$SUM" ] || die "文件校验不对（应为 $SUM，实际 $GOT）"
else
  say "提示：latest.json 里没有 $KEY 的校验值，跳过了校验"
fi
install -m 0755 "$TMP" /usr/local/bin/superdesk
say "已安装 /usr/local/bin/superdesk（$VER）"
/usr/local/bin/superdesk --install "$@"
sleep 3
/usr/local/bin/superdesk
