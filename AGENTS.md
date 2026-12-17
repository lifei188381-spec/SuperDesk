# SuperDesk

自建远程桌面 + SSH 网关 + 实时音视频会议。回复和注释用简体中文。

## 目录

- `server/index.js` 服务端（HTTP、信令 `/ws`、TURN、SSH 网关）；`server/proxy.js` 反向代理（`config.json` 的 `proxy`，把别的网页服务挂到同一个端口）；`server/meet.js` 会议（房间 + mediasoup 转发，信令 `/meet`，可选依赖；参会页在 `frontend/src/web/meet/`，同一份页面也构建进客户端当会议窗口（`frontend/native/meet.html`，发起会议和共享屏幕只在客户端，选屏幕 / 应用在 `native/src/sharepick.rs`），协议说明第 10 节；`server/meetsdp.js` 是给原生客户端推屏幕用的 SDP 换算，客户端那头在 `native/src/meet.rs`；`server/record.js` 会议录制，要装 FFmpeg，设计见 `docs/recording.md`；会议大屏（会议室模式、投屏码、手机遥控）的服务端在 `server/meet.js` 的“会议室”一节，大屏页面 `frontend/native/room.html` + `frontend/src/native/room/`，手机遥控页 `frontend/web/roomctl.html`，客户端开关和常亮在 `native/src/roommode.rs`，设计见 `docs/meeting-room.md`）；`server/telemetry.js` 诊断数据库；`server/sdlog.js` 查询命令行；`server/test/` 测试与假被控端。
- `web/` 静态托管，无构建：`index.html` 品牌主页（头部有内嵌窗口引导，别删）、`download.html`、`remote.html` + `app.js` + `mobile.js` 等远控舞台（也会由 `native/build.rs` 打包进客户端 `ui/r/`）、`telemetry.js` 网页端飞行记录仪（`window.SDT`）。`get.html` / `install.ps1` 要兼容 IE 和 PowerShell 2，不要动。
- `frontend/` Vue + naive-ui：`src/web` → `web/console/`（控制台），`src/native` → `native/ui/v/`（客户端界面）。`src/common` 两边共用，只增不改。
- `native/` Rust 被控端 + Tauri 界面；`native/src/flight.rs` 被控端飞行记录仪。
- Linux 只有服务器版被控端（终端、文件、隧道、组网；无界面无画面）：`--no-default-features` 编 `*-unknown-linux-musl`，本机不编，由 `.github/workflows/linux.yml` 在 GitHub 上编并跑设备一致性测试；Linux 专有代码在 `native/src/input_linux.rs`（空的键鼠）、`mesh_linux.rs`（TUN 网卡）、`service/linux.rs`（systemd）；`web/install.sh` 一键安装。
- macOS 组网：`native/src/mesh_mac.rs`（utun 网卡）。被控端是用户身份，建网卡要 root，所以另有一个 root 的组网组件（`--mesh-helper`，LaunchDaemon，界面里装一次），只管建网卡、加减路由，把网卡句柄交给被控端。
- 本机管理页：`native/src/webui.rs` + `webui.html`，被控端自己带的小网页（默认端口 8769），给不带界面的版本（Linux、Windows 7 兼容版）看状态、改设置。页面按 ES5 写、不用框架（要兼容 IE）；本机凭一次性令牌进，内网凭管理密码进（不经服务器，不得做成能让人绕过访问密码连进来的路）。
- `docs/spec.md` 弱中心化能力规范（设备、控制端、服务方各自必须做到什么），`docs/protocol.md` 实现说明与路线；`sdk/js/` 协议 SDK（身份、密码核对、会合，不含 WebRTC）；`conformance/` 一致性测试（`node conformance/run.js --site <地址>`）。改了协议行为要同时改规范和一致性测试。
- `host/`、`dist/` 是废弃的 Electron 版，忽略。

## 排查问题：先查数据，不要先加埋点

三端常开记录并自动上报到服务器。遇到“某设备 / 某浏览器出问题”，第一步：

```bash
node server/sdlog.js issues
```

再用 `issue <key>`、`sessions --bad`、`session <sid>`（三端合并时间线）、`events --id <设备码或 c-…> --lvl warn`、`env <id>`（环境指纹）定位。数据不够时，在控制台“诊断”页对那台设备调高日志级别或拉取日志，而不是发版。

新功能照约定记事件即可，服务器不用改：网页端 `SDT.log('模块.事件', {...})`，靠猜测 / 估计的判定处 `SDT.snap('原因')`，异常分支 `SDT.incident('触发名')`；Rust 端正常用 `log::info!/warn!/error!`（自动进环形缓冲，error 自动触发整包上传）。不得记录按键、剪贴板、密码、令牌、画面。

## UI 统一契约（强制遵守，详见 `.agents/rules/ui-standards.md`）

1. **主题默认跟随系统**：所有端默认 `sd_theme = 'system'`，必须同时支持深色与浅色。禁止在组件中另起私有主题变量名（如 `--m-bg` 单独写死深色值），必须复用 `frontend/src/common/base.css` 的语义变量（`--bg`、`--card`、`--card2`、`--fg`、`--muted`、`--line`、`--hover`、`--input`、`--sd-shadow` 等）。
2. **提示气泡（Toast / Tip）一律顶部居中**：全端统一为顶部居中自适应胶囊（圆角 `10px`，`13px` 字号，左侧状态圆点区分语义），禁止再在底部弹出 Toast 或在同页混用多套位置/配色。
3. **悬停提示（Tooltip / Popover）统一样式**：一律 `10px` 圆角、语义底色 + `1px` 边框 + 柔和阴影，禁止单造橙色/黑底独立卡片。
4. **弹窗禁止使用原生 `window.confirm` / `window.alert`**：Tauri WebView 会静默拦截原生弹窗，确认框必须使用页内统一 Modal 或 Naive UI `dialog`。
5. **macOS 桌面窗口顶栏统一 38px**：普通桌面窗口统一使用 `TitleBarStyle::Overlay` + `apply_mac_unified_header`（`NSWindowToolbarStyleUnifiedCompact = 4`），红绿灯自然居中在 38px 顶栏中线；透明悬浮窗口（`meet-float` / `meet-chat` / `meet-annotate`）禁止使用 CSS `backdrop-filter` 和 `mask-image`，避免 macOS Retina 离屏 1× 模糊。

## 命令

- `npm test`：服务端测试。
- `npm run check:ui`：UI 规范静态检查（拦截原生 `confirm/alert`、底部 Toast、私有深色变量回归等）。
- 本地联调：`SUPERDESK_DATA_DIR=<临时目录> SUPERDESK_PORT=18765 node server/index.js`（先在目录里放 `{"turn":{"enabled":false}}` 的 `config.json`），`node server/test/fake-host.js --server http://127.0.0.1:18765 --key <接入密钥>` 模拟被控端。
- `cd frontend && npm run build`（改了界面后必须跑，同时更新 `native/ui/v/` 与 `web/console/`）。
- Rust 只 `cargo check`，一次一个：`CARGO_TARGET_DIR=~/.cache/superdesk-target CARGO_BUILD_JOBS=4`。16G 内存，绝不并行编译。
- 本机发桌面正式包：`CARGO_BUILD_JOBS=4 sh native/scripts/release.sh`；部署到 `nas-3-13`（`/volume1/docker/superdesk`），先核对 SHA-256，最后再覆盖 `releases/latest.json`。

## 不能破坏的契约

`/`、`/?frame=1`、`/?self=`、`/#embed…`、`/get.html`、`/install.ps1`、`/releases/*`、`/manifest.webmanifest`（`start_url`/`scope` 不改）、localStorage `sd_token`；已安装的客户端写死了这些。远控舞台的 DOM id 被 `mobile.js` 等和客户端自测脚本引用。
