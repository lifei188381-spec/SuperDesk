#!/usr/bin/env python3
"""生成 SuperDesk 的全部图标（纸风车标志）。改了标志重新跑一遍：python3 native/scripts/make-icons.py

标志：四片三角形叶片绕中心旋转（96×96 网格）。品牌色 中国红 #A32931，深红 #6E1A1F，金 #C9A46A。
- 应用图标：红底圆角方块，叶片白 / 淡粉 / 白 / 金
- 标志（logo.svg）：透明底，叶片主红 / 深红 / 主红 / 金
输出：native/icons/icon.png（1024，满版）、tray-mac.png（Mac 菜单栏模板图）、icon.ico（Windows，16~256）、icon.icns（Mac，按 Apple 图标网格留边）、
      native/icons/logo.svg、web/icon.svg
用 PIL 按 4 倍尺寸画再缩小（抗锯齿），不依赖 SVG 渲染器；icns 用系统自带的 iconutil。
"""
import os
import shutil
import subprocess
import tempfile

from PIL import Image, ImageDraw

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
ICONS = os.path.join(ROOT, "native", "icons")

RED, DEEP, GOLD = "#A32931", "#6E1A1F", "#C9A46A"
# 红底上的叶片：白、淡粉、白、浅金（金色在红底上要再亮一点才分得清）
ON_RED = ["#FFFFFF", "#F2CFD2", "#FFFFFF", "#E8C98E"]
FLAT = [RED, DEEP, RED, GOLD]

# 四片叶子（96 网格）：每片是一个三角形，一个角在中心
BLADES = [
    [(48, 48), (48, 14), (22, 40)],
    [(48, 48), (82, 48), (56, 22)],
    [(48, 48), (48, 82), (74, 56)],
    [(48, 48), (14, 48), (40, 74)],
]


def draw_icon(size, inset, radius_ratio, mark_ratio):
    """inset：圆角方块离边的距离（占边长的比例）；mark_ratio：标志占方块的比例"""
    k = 4
    S = size * k
    im = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    x0 = S * inset
    body = S - 2 * x0
    d.rounded_rectangle([x0, x0, x0 + body, x0 + body], radius=body * radius_ratio, fill=RED)
    # 标志的外框是 14~82（68 格），放在方块中央
    scale = body * mark_ratio / 68.0
    cx = cy = S / 2
    for pts, col in zip(BLADES, ON_RED):
        d.polygon([(cx + (x - 48) * scale, cy + (y - 48) * scale) for x, y in pts], fill=col)
    return im.resize((size, size), Image.LANCZOS)


def svg(tile):
    blades = "".join(
        f'<path d="M{p[0][0]} {p[0][1]}L{p[1][0]} {p[1][1]}L{p[2][0]} {p[2][1]}Z" fill="{c}"/>'
        for p, c in zip(BLADES, ON_RED if tile else FLAT)
    )
    if tile:
        # 方块 96、圆角 22；标志占方块的 68%
        return (
            '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 96 96"><rect width="96" height="96" rx="22" fill="#A32931"/>'
            f'<g transform="translate(48 48) scale(0.96) translate(-48 -48)">{blades}</g></svg>\n'
        )
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="10 10 76 76">{blades}</svg>\n'


def draw_tray(size):
    """Mac 菜单栏的模板图：纯黑 + 透明，系统按菜单栏深浅自动染成白或黑（和系统图标一个样式）"""
    k = 4
    S = size * k
    im = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    # 只占约七成高度：和系统菜单栏图标（约 16 点 / 22 点）一样大
    scale = S * 0.70 / 68.0
    for pts in BLADES:
        d.polygon([(S / 2 + (x - 48) * scale, S / 2 + (y - 48) * scale) for x, y in pts], fill=(0, 0, 0, 255))
    return im.resize((size, size), Image.LANCZOS)


def main():
    os.makedirs(ICONS, exist_ok=True)
    # 满版（Windows、窗口、托盘）：方块几乎铺满，圆角 22%
    full = lambda s: draw_icon(s, 0.02, 0.22, 0.68)
    # Mac：Apple 图标网格，1024 里方块 824、四周留 100；圆角约 22.4%
    mac = lambda s: draw_icon(s, 100 / 1024, 0.2237, 0.66)

    full(1024).save(os.path.join(ICONS, "icon.png"))
    ico_sizes = [16, 24, 32, 48, 64, 128, 256]
    full(256).save(os.path.join(ICONS, "icon.ico"), sizes=[(s, s) for s in ico_sizes])

    tmp = tempfile.mkdtemp()
    iconset = os.path.join(tmp, "icon.iconset")
    os.makedirs(iconset)
    for s in [16, 32, 128, 256, 512]:
        mac(s).save(os.path.join(iconset, f"icon_{s}x{s}.png"))
        mac(s * 2).save(os.path.join(iconset, f"icon_{s}x{s}@2x.png"))
    subprocess.run(["iconutil", "-c", "icns", iconset, "-o", os.path.join(ICONS, "icon.icns")], check=True)
    shutil.rmtree(tmp)

    # 网页“安装到手机”用的 PNG 图标（iPhone 不认 SVG，安卓装应用也要 192 / 512 的 PNG）：满版红底，系统自己裁圆角
    for name, px in (("icon-192.png", 192), ("icon-512.png", 512), ("apple-touch-icon.png", 180)):
        draw_icon(px, 0.0, 0.0, 0.62).save(os.path.join(ROOT, "web", name))

    # 菜单栏 22 点高，按 2 倍画 44 像素
    draw_tray(44).save(os.path.join(ICONS, "tray-mac.png"))

    with open(os.path.join(ICONS, "logo.svg"), "w") as f:
        f.write(svg(False))
    with open(os.path.join(ROOT, "web", "icon.svg"), "w") as f:
        f.write(svg(True))
    print("图标已生成：", ", ".join(["icon.png", "icon.ico", "icon.icns", "tray-mac.png", "logo.svg", "web/icon.svg", "web/icon-192.png", "web/icon-512.png", "web/apple-touch-icon.png"]))


if __name__ == "__main__":
    main()
