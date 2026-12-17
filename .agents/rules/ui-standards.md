---
description: SuperDesk 全端 UI 统一规范（主题变量、Toast、Tooltip、弹窗、顶栏与透明浮层），防止各页面各写各的样式
---

# SuperDesk UI 统一规范

修改或新增任何前端页面（`frontend/`、`web/`）与 Tauri 窗口（`native/src/ui.rs`）时，必须遵守以下规则：

1. **单一语义变量体系（Single Source of Truth）**
   - `frontend/` 页面必须复用 `frontend/src/common/base.css` 中的语义变量：`--bg`、`--card`、`--card2`、`--fg`、`--muted`、`--line`、`--hover`、`--input`、`--brand`、`--sd-shadow`、`--sd-header-h`（`38px`）。
   - `web/` 远控页面必须复用 `web/style.css` 的 `:root` 与 `:root[data-theme="light"]` 变量，不得在局部规则里硬编码 `#0f1217`、`#14181f`、`#1e242d`、`#232a34` 等深色面板色（视频/画布纯黑 `#000` 除外）。
   - 所有端默认主题为 `system`（跟随系统明暗主题），主题初始化统一调用 `web/theme-init.js` 或 `frontend/src/common/autoTheme.js`，禁止复制粘贴新的内联主题脚本。

2. **提示气泡（Toast / Tip / Notice）**
   - 位置：**一律顶部居中**（顶栏下方 `12px`），禁止在页面底部弹出提示条。
   - 外观：自适应内容宽度的胶囊卡片（`border-radius: 10px`、`padding: 8px 14px`、`font-size: 13px`），使用语义表面色 + `1px` 边框 + 柔和阴影，通过左侧 `7px` 圆点区分 info/warn/error，禁止整块刺眼黄底或蓝底。

3. **悬停提示（Tooltip / Popover）**
   - 统一 `border-radius: 10px`、`padding: 8px 12px`、`font-size: 12px`、语义表面色 + `1px` 边框 + 统一阴影。

4. **弹窗与确认框（Modal / Confirm）**
   - 禁止在 `frontend/src/` 中调用浏览器原生 `window.confirm()` / `window.alert()` / `window.prompt()`（Tauri WebView 会静默拦截）。
   - 必须使用 Naive UI `dialog` / `NModal` 或统一的 `.sd-modal-mask` + `.sd-modal-card` 结构，禁止在同一文件内并存多套弹窗样式。

5. **桌面窗口顶栏与透明浮层**
   - 桌面标准窗口（主窗、会议窗、远控窗）顶栏统一 `38px`，macOS 统一挂载 `apply_mac_unified_header`（`NSWindowToolbarStyleUnifiedCompact = 4`）使红绿灯垂直居中。
   - 透明悬浮窗口（`meet-float` / `meet-chat` / `meet-annotate`）禁止使用 CSS `backdrop-filter` 和 `mask-image`，防止 macOS Retina 离屏 1× 模糊。

6. **提交前门禁**
   - 改完 UI 后必须运行 `npm run check:ui` 与 `cd frontend && npm run build`，确认零报错。
