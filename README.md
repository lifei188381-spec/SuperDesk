<div align="center">

<img src="web/icon.svg" width="88" height="88" alt="SuperDesk Logo" />

# SuperDesk

**自建开源远程桌面 · 弱中心化架构 · 标准开放协议**  
**Self-hosted Open-Source Remote Desktop · Weak-Centralized · Open Protocol**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Demo](https://img.shields.io/badge/Demo-yw.hk.cn%3A8765-brightgreen.svg)](https://yw.hk.cn:8765)
[![Spec](https://img.shields.io/badge/Spec-Open%20Draft%200.2-gold.svg)](docs/spec.md)
[![Rust](https://img.shields.io/badge/Host-Rust%20%2B%20Tauri-orange.svg)](native/)
[![Node.js](https://img.shields.io/badge/Server-Node.js-green.svg)](server/)
[![WebRTC](https://img.shields.io/badge/Transport-WebRTC%20%2F%20AV1%20%2F%20H.265-purple.svg)](docs/protocol.md)

[简体中文](README.md) · [English](README_EN.md) · [演示站点](https://yw.hk.cn:8765) · [能力规范](docs/spec.md) · [实现说明](docs/protocol.md)

</div>

---

**SuperDesk** 是一套**弱中心化、基于标准开放协议**的自建远程控制与生产力套件：远程桌面、终端、文件、端口隧道、异地组网。**身份与访问授权完全留在设备两端，服务器只是可随时替换的“不可信邮差”**——没有第三方账号绑定、没有设备数量限制、没有订阅费。

本仓库同时是这套协议的**规范 + 开源样板实现**：规范在 [docs/spec.md](docs/spec.md)，协议 SDK 在 [sdk/js/](sdk/js/)，一致性测试在 [conformance/](conformance/)。

## 🌍 演示站点

**<https://yw.hk.cn:8765>** —— 跑着本仓库代码的公开站点，可以直接体验：

- **看一看**：浏览器打开即是品牌主页；[下载页](https://yw.hk.cn:8765/download.html) 提供 macOS / Windows（含 Windows 7 兼容版）客户端。
- **把设备挂上来**：被控端里服务器地址填 `https://yw.hk.cn:8765` 即可，不需要接入密钥。
- **连过去**：网页控制台和客户端登录后使用；注册需要邀请码。无论谁来连，都要那台设备自己的验证码或固定密码，由设备本机核对，站点看不到也替不了。
- **验一验**：站点的能力声明在 [`/.well-known/superdesk`](https://yw.hk.cn:8765/.well-known/superdesk)，也可以拿一致性测试直接对它跑：

  ```bash
  node conformance/run.js --site https://yw.hk.cn:8765
  ```

> 演示站点仅供体验，不承诺可用性与数据保留；正式使用请自建（见下方“快速开始”）。因为服务器只是邮差，换到自己的站点时设备身份和访问密码都不用变。

## 🏛️ 弱中心化与开放协议设计

不同于把账号体系、设备身份和路由强绑定在厂商云端的传统远控工具，SuperDesk 将核心信任收敛到两端设备（详见 [能力规范](docs/spec.md)）：

- **🔐 身份主权在两端（Ed25519 + 公钥钉扎）**：每台设备本机生成并保存 Ed25519 私钥，**私钥永不上传**；公钥即设备身份，每次握手签名绑定会话号与 DTLS 证书指纹，防止中间人替换证书或冒充设备。
- **🗝️ 访问由设备自己核对（CPace 口令认证密钥交换）**：所有连接——包括同账号的设备和管理员——都要那台设备的验证码或固定密码；密码不经过服务器，服务器不参与也无法代替授权判定。
- **📮 服务器只是“不可信邮差”**：会合（信令）与中继（标准 **TURN, RFC 8656**）只负责牵线与转发密文，可随时替换、自建。
- **🧩 多家并用**：一台设备可以同时挂靠几家服务器；控制端用 `设备码@站点` 连别家站点上的设备；打洞 / 中继服务器可以自己配。各家站点通过 `/.well-known/superdesk` 声明自己提供哪些能力。
- **📜 标准开放协议，跨实现互通**：身份、授权、会合、传输全部公开成文，附 SDK 与一致性测试，任何按规范实现的设备、控制端、服务方都可以互通。

## ✨ 核心特性

- **🦀 Rust 原生客户端（macOS / Windows，控制端与被控端一体）**
  - 硬件编码 **AV1 / H.265 / H.264** 自动协商：NVIDIA 显卡直编、Intel / AMD 显卡直送、macOS VideoToolbox。
  - **真彩 4:4:4** 与 **HDR10 原样编码**（两端都支持时自动启用，否则回落到普通画质）。
  - 办公 / 游戏两种模式，帧率可到 240；码率按网络状况自适应。
- **🐧 Linux 服务器版被控端**
  - 单文件、无界面：远程终端、文件传输、端口隧道、组网；systemd 服务，[一行脚本](web/install.sh) 安装与升级（x86_64 / arm64）。
  - 自带本机管理页（默认端口 8769）查看状态、修改设置；Windows 7 兼容版同样适用。
- **🌐 浏览器 / PWA 免安装控制端**
  - 电脑、iPad、手机打开浏览器即可控，可安装为 PWA。
  - WebCodecs 硬解、锁鼠游戏模式、实时屏幕批注、剪贴板双向同步、拖拽文件传输、手柄透传、音频回传。
  - 移动端触控手势（单指点击 / 拖拽、长按右键、双指滚轮、虚拟键盘）。
- **🖥️ 无线虚拟副屏**
  - 远程创建虚拟显示器，自动匹配控制端的分辨率、缩放与刷新率（最高 240Hz），把 iPad 或闲置电脑变成扩展屏。
- **🕸️ 异地组网（Windows / Linux）**
  - 开了组网的设备各得一个虚拟地址，经打洞通道互通，打不通走中继；支持**开放网段（子网路由）**，经一台设备访问它所在的整个内网。
- **🚀 P2P 优先 + 内置 TURN + IPv6 打洞**
  - 服务端内置信令与 TURN/STUN，IPv4 / IPv6 双栈打洞；能直连绝不绕路，受限网络下自动回落到中继。
- **🔒 P2P 端口隧道与 SSH 网关**
  - 把远端内网端口（RDP / 数据库 / Web 服务）或 SOCKS5 代理经加密隧道映射到本地，无需公网暴露端口。
  - 内置网页 SSH 终端（`xterm.js`），口令与私钥仅单次使用不落盘。
- **✈️ 三端飞行记录仪（自动诊断）**
  - 网页端、被控端、服务端常开诊断事件流，异常时自动打包上报到你自己的服务器，用 `node server/sdlog.js` 或控制台“诊断”页排查（不记录按键、剪贴板、密码与画面）。

---

## 🏗️ 架构概览

| 模块 | 目录 | 技术栈 | 说明 |
| --- | --- | --- | --- |
| **服务端** | `server/` | Node.js, `ws`, `node-turn`, `ssh2` | 账号、设备会合（信令）、内置 TURN、SSH 网关、反向代理、诊断汇总、静态托管 |
| **网页控制端** | `web/` | 原生 JS, WebRTC, WebCodecs, PWA | 品牌主页、下载页、远控舞台（桌面与移动端） |
| **控制台前端** | `frontend/` | Vue 3 + Naive UI | 网页控制台（构建至 `web/console/`）与客户端界面（构建至 `native/ui/v/`） |
| **原生客户端** | `native/` | Rust + Tauri | 抓屏编码、输入、虚拟副屏、隧道、组网、自动升级；Linux 为无界面服务器版 |
| **规范与文档** | `docs/` | Markdown | [spec.md](docs/spec.md) 能力规范，[protocol.md](docs/protocol.md) 实现说明与路线 |
| **协议 SDK** | `sdk/js/` | JavaScript | 身份、密码核对、会合（不含 WebRTC） |
| **一致性测试** | `conformance/` | Node.js | 对任意站点或设备检查是否符合规范 |

> 注：`host/`、`dist/` 为早期废弃的 Electron 原型，已全面切换至 `native/`。

---

## 🚀 快速开始（自建）

### 1. 启动服务端

找一台常开的 Linux / macOS / Windows 机器或 NAS（需要 Node.js >= 18）：

```bash
npm install
```

```bash
npm run server
```

首次启动会在终端打印**网页登录初始密码**和**被控端接入密钥**，同时自动生成 `server/config.json`。接入密钥默认用不上：被控端只填服务器地址就能挂上来；想只让带密钥的设备挂靠，在 `config.json` 里写 `"open": { "host": false }`。建议立即修改登录密码：

```bash
npm run set-password -- 你的新密码
```

忘记接入密钥时可随时查看：

```bash
node server/index.js --show-host-key
```

### 2. 配置与端口转发

编辑 `server/config.json`：

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `port` | `8765` | 网页、信令与 SSH 网关端口（TCP） |
| `publicHost` | `your-domain.example.com` | 对外域名或公网 IP，用于下发 TURN 中继地址 |
| `tls.cert` / `tls.key` | `""` | 填写证书路径即可启用 HTTPS / WSS（**公网部署强烈建议开启**，浏览器剪贴板与 PWA 安装依赖 HTTPS） |
| `turn.port` | `3478` | 内置 TURN / STUN 端口（UDP） |
| `turn.minPort`–`maxPort` | `49160–49200` | TURN 中继数据端口段（UDP） |
| `turn.externalIp` | `""` | 手动指定公网 IP；留空时自动解析 `publicHost` |
| `open.host` | `true` | 被控端是否不带接入密钥就能挂靠 |
| `open.guest` | `false` | 是否开放免登录入口（凭设备码加对方的验证码 / 固定密码直接连） |
| `proxy` | 不启用 | 反向代理：把别的网页服务挂到同一个端口 |
| `ssh.allowHosts` | `[]` | SSH 网关主机白名单；为空表示不限制 |
| `telemetry.enabled` | `true` | 是否开启三端飞行记录仪诊断上报 |

路由器端口转发（指向服务端内网 IP）：

- **TCP** `8765`：网页 + 信令 + SSH 网关
- **UDP** `3478`：TURN / STUN
- **UDP** `49160–49200`：TURN 中继数据

### 3. 接入设备

- **macOS / Windows**：从你站点的 `/download.html` 下载客户端，服务器地址填你的站点。
- **Linux 服务器**：

  ```bash
  curl -fsSL https://你的站点:8765/install.sh | sudo sh -s -- --server wss://你的站点:8765
  ```

  可选参数：`--name 名称`、`--access-pass 固定密码 --access-mode fixed`、`--net on [--net-subnets 192.168.3.0/24]`。

### 4. 从源码构建

```bash
cd frontend && npm install && npm run build:web && npm run build:native
```

构建 Rust 原生客户端（需要 Rust 工具链）：

```bash
cd native && cargo tauri dev
```

发布打包、签名与虚拟显示驱动细节见 [native/README.md](native/README.md)；桌面版与 Linux 版的发布构建在 GitHub Actions 上完成（[.github/workflows/](.github/workflows/)）。

---

## 🛠️ 常用命令

```bash
# 服务端测试
npm test

# 一致性测试（对任意站点）
node conformance/run.js --site https://yw.hk.cn:8765

# 飞行记录仪诊断数据
node server/sdlog.js issues
node server/sdlog.js sessions --bad
```

---

## 🤝 参与贡献

欢迎提交 Issue 和 Pull Request！贡献前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)。改动协议行为时请同时更新 [docs/spec.md](docs/spec.md) 与 [conformance/](conformance/)。

## 📄 开源协议

本项目基于 [MIT License](LICENSE) 开源。
