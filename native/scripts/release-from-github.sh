#!/bin/sh
# 用 GitHub 上编好的可执行文件出正式包：拉产物 → Mac 应用签名、打 dmg → 生成签过名的升级清单。
# 本机不编译（只构建一次界面，给服务器的 web/console/ 用）。签名密钥都在本机，不经 GitHub。
#
#   sh native/scripts/release-from-github.sh [public|site] [提交]
#     public  公开版（不内置服务器地址），默认
#     site    自家版（编译时内置了仓库变量 SUPERDESK_SERVER）
#     提交    默认是当前检出的提交；GitHub 上“桌面版”“Linux 服务器版”两个工作流要在这个提交上跑成功过
# 产物在 native/dist/release/。
set -e
cd "$(dirname "$0")/.."
FLAVOR="${1:-public}"
SHA="$(git rev-parse "${2:-HEAD}")"
case "$FLAVOR" in public|site) ;; *) echo "第一个参数是 public 或 site"; exit 1 ;; esac
DL="dist/gh"; BIN="dist/gh-bin"
rm -rf "$DL" "$BIN"; mkdir -p "$DL" "$BIN"

run_of() { gh run list --workflow "$1" --commit "$SHA" --status success --limit 1 --json databaseId -q '.[0].databaseId'; }
D=$(run_of desktop.yml)
[ -n "$D" ] || { echo "提交 $SHA 上没有跑成功的“桌面版”构建：到 GitHub 的 Actions 页手动运行，或打 v* 标签"; exit 1; }
echo "== 桌面版构建 ${D}（${FLAVOR}）=="
gh run download "$D" -D "$DL" -p "desktop-$FLAVOR-*"
L=$(run_of linux.yml)
if [ -n "$L" ]; then
  echo "== Linux 服务器版构建 $L =="
  gh run download "$L" -D "$DL" -p "SuperDesk-*-linux-*"
else
  echo "提示：这个提交上没有跑成功的“Linux 服务器版”构建，这次不带 Linux 版"
fi
# 每个产物一个子目录，摊平到一个目录里；Linux 的文件名里带版本号，改成和其他平台一样的写法
find "$DL" -type f | while read -r f; do
  n=$(basename "$f")
  case "$n" in SuperDesk-*-linux-*) n="superdesk-linux-${n##*-linux-}" ;; esac
  cp "$f" "$BIN/$n"
done
ls -lh "$BIN"
[ -f "$BIN/superdesk-mac-arm64" ] || { echo "产物里没有 Mac 版"; exit 1; }

# 界面只为服务器上的网页控制台构建（客户端的界面已经编进可执行文件里了）
( cd ../frontend && { [ -d node_modules ] || npm ci; } && npm run build:web )
BIN_DIR="$PWD/$BIN" sh scripts/release.sh
