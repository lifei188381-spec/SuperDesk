# SuperDesk

自建远程桌面 + SSH 网关。回复和注释用简体中文。

## 目录

- `server/index.js` 服务端（HTTP、信令 `/ws`、TURN、SSH 网关）；`server/proxy.js` 反向代理（`config.json` 的 `proxy`，把别的网页服务挂到同一个端口）；`server/telemetry.js` 诊断数据库；`server/sdlog.js` 查询命令行；`server/test/` 测试与假被控端。
- `web/` 静态托管，无构建：`index.html` 品牌主页（头部有内嵌窗口引导，别删）、`download.html`、`remote.html` + `app.js` + `mobile.js` 等远控舞台、`telemetry.js` 网页端飞行记录仪（`window.SDT`）。`get.html` / `install.ps1` 要兼容 IE 和 PowerShell 2，不要动。
- `frontend/` Vue + naive-ui：`src/web` → `web/console/`（控制台），`src/native` → `native/ui/v/`（客户端界面）。`src/common` 两边共用，只增不改。
- `native/` Rust 被控端 + Tauri 界面；`native/src/flight.rs` 被控端飞行记录仪。
- `host/`、`dist/` 是废弃的 Electron 版，忽略。

## 排查问题：先查数据，不要先加埋点

三端常开记录并自动上报到服务器。遇到“某设备 / 某浏览器出问题”，第一步：

```bash
node server/sdlog.js issues
```

再用 `issue <key>`、`sessions --bad`、`session <sid>`（三端合并时间线）、`events --id <设备码或 c-…> --lvl warn`、`env <id>`（环境指纹）定位。数据不够时，在控制台“诊断”页对那台设备调高日志级别或拉取日志，而不是发版。

新功能照约定记事件即可，服务器不用改：网页端 `SDT.log('模块.事件', {...})`，靠猜测 / 估计的判定处 `SDT.snap('原因')`，异常分支 `SDT.incident('触发名')`；Rust 端正常用 `log::info!/warn!/error!`（自动进环形缓冲，error 自动触发整包上传）。不得记录按键、剪贴板、密码、令牌、画面。

## 命令

- `npm test`：服务端测试。
- 本地联调：`SUPERDESK_DATA_DIR=<临时目录> SUPERDESK_PORT=18765 node server/index.js`（先在目录里放 `{"turn":{"enabled":false}}` 的 `config.json`），`node server/test/fake-host.js --server http://127.0.0.1:18765 --key <接入密钥>` 模拟被控端。
- `cd frontend && npm run build:web`（改了控制台后必须跑，产物被 git 忽略）。
- Rust 只 `cargo check`，一次一个：`CARGO_TARGET_DIR=~/.cache/superdesk-target CARGO_BUILD_JOBS=4`。16G 内存，绝不并行编译。

## 不能破坏的契约

`/`、`/?frame=1`、`/?self=`、`/#embed…`、`/get.html`、`/install.ps1`、`/releases/*`、`/manifest.webmanifest`（`start_url`/`scope` 不改）、localStorage `sd_token`；已安装的客户端写死了这些。远控舞台的 DOM id 被 `mobile.js` 等和客户端自测脚本引用。
