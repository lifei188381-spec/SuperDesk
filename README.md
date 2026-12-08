<div align="center">

<img src="web/icon.svg" width="88" height="88" alt="SuperDesk Logo" />

# SuperDesk

**自建开源远程桌面 · 弱中心化架构 · 标准开放协议**  
**Self-hosted Open-Source Remote Desktop · Weak-Centralized · Open Protocol**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Protocol](https://img.shields.io/badge/Protocol-Open%20Spec-gold.svg)](docs/protocol.md)
[![Rust](https://img.shields.io/badge/Host-Rust%20%2B%20Tauri-orange.svg)](native/)
[![Node.js](https://img.shields.io/badge/Server-Node.js-green.svg)](server/)
[![WebRTC](https://img.shields.io/badge/Transport-WebRTC%20%2F%20H.265-purple.svg)](docs/protocol.md)

[简体中文](README.md) · [English](README_EN.md) · [开放协议规范 (Protocol Spec)](docs/protocol.md)

</div>

---

**SuperDesk** 是一套**弱中心化、基于标准开放协议**的自建远程控制与生产力套件。**身份与加密完全留在设备两端，服务器只是可随时替换的“不可信邮差”**——没有第三方账号绑定、没有设备数量限制、没有订阅费。

## 🏛️ 弱中心化与开放协议设计

不同于把账号体系、设备身份和路由强绑定在厂商云端的传统远控工具，SuperDesk 将核心信任收敛到两端设备（详见 [开放远控协议规范](docs/protocol.md)）：

- **🔐 身份主权在两端（Ed25519 + TOFU 公钥钉扎）**：每台设备本机生成并保存 Ed25519 私钥，**私钥永不上传**；公钥即设备身份，每次 WebRTC 握手签名绑定会话号与 DTLS 证书指纹，彻底防止中间人替换证书或冒充设备。
- **📮 服务器只是“不可信邮差”**：会合（信令）服务与中继服务（标准 **TURN, RFC 8656**）只负责牵线与转发密文——**不能冒充身份，也无法偷看画面与数据**；可随时替换、自建，或同时接入多个提供商。
- **📜 标准开放协议，跨实现互通**：信令格式（`sd1-register` / `sd1-handshake`）、媒体传输（WebRTC / H.265 / H.264）与授权模型完全公开，任何按 [docs/protocol.md](docs/protocol.md) 实现的客户端均可互相连接。
- **🛡️ 本机决定“谁能控我”**：支持锁定模式（Locked Mode），授权名单仅存于被控端本地，服务器完全不参与授权判定。

## ✨ 核心特性

- **🦀 Rust 原生高性能被控端（macOS / Windows）**
  - 硬件加速编码：**H.265 (HEVC)** 与 **H.264** 自适应切换，支持 macOS VideoToolbox 与 Windows Media Foundation 硬编。
  - Windows 原生解码增强：支持 Media Foundation + DirectComposition 硬件直出解码，绕过 WebView2 兼容性限制。
  - **Ed25519 设备私钥身份认证**：每台设备绑定独立非对称密钥对，防设备码冒充，支持同账号自动授权与锁定模式。
- **🌐 浏览器 / PWA 免安装控制端**
  - 打开浏览器即可控（电脑、iPad、手机均支持），支持安装为桌面 / 移动 PWA。
  - 支持 **WebCodecs H.265 硬解**、低延迟办公模式 / 高帧率游戏锁鼠模式、实时屏幕批注、剪贴板双向同步、拖拽文件传输、手柄透传、音频回传。
  - 移动端专属触控手势（单指点击/拖拽、长按右键、双指滚轮、虚拟软键盘）。
- **🖥️ 无线虚拟副屏（Virtual Display）**
  - 远程创建高分屏虚拟显示器，自动匹配手机 / 平板 / 高分屏原生分辨率与 DPI 缩放，把 iPad 或闲置电脑变成你的无线扩展屏。
- **🚀 P2P 优先 + 内置 TURN + IPv6 打洞**
  - 服务端内置 Node.js 信令与 TURN/STUN 中继，支持 IPv4 / IPv6 双栈 P2P 打洞；能直连绝不绕路，仅在受限网络下自动回落到自建 TURN 中继。
- **🔒 P2P 端口隧道与 SSH 网关**
  - 无需公网暴露端口：通过 P2P 加密隧道将远端内网端口（RDP / 数据库 / Web 服务）或 SOCKS5 代理直接映射到本地。
  - 内置网页端 SSH 终端网关（基于 `xterm.js`），直接连接服务器所在内网主机，口令与私钥仅单次使用不落盘。
- **✈️ 三端飞行记录仪（自动诊断）**
  - 网页端、被控端、服务端内置轻量级诊断事件流，异常时自动打包上下文上报至你自己的服务器，支持 `node server/sdlog.js` 命令行与控制台可视化排查（不记录按键、剪贴板与画面内容）。

---

## 🏗️ 架构概览

| 模块 | 目录 | 技术栈 | 说明 |
| --- | --- | --- | --- |
| **服务端** | `server/` | Node.js, `ws`, `node-turn`, `ssh2` | 登录鉴权、设备信令、内置 TURN 中继、SSH 网关、诊断汇总、静态资源托管 |
| **网页控制端** | `web/` | 原生 JS, WebRTC, WebCodecs, PWA | 品牌首页、下载页、远控舞台（桌面 & 移动端适配） |
| **控制台前端** | `frontend/` | Vue 3 + Naive UI | 控制台界面（构建至 `web/console/`）与原生客户端界面（构建至 `native/ui/v/`） |
| **原生客户端** | `native/` | Rust + Tauri | 控制端与被控端一体程序：硬件抓屏编码、输入模拟、虚拟副屏、P2P 隧道、自动升级 |
| **协议文档** | `docs/protocol.md` | Markdown | 开放设备身份、Ed25519 验签与信令协议说明 |

> 注：`host/` 为早期废弃的 Electron 原型目录，现已全面切换至 `native/` Rust 原生客户端。

---

## 🚀 快速开始

### 1. 启动服务端

找一台常开的 Linux / macOS / Windows 机器或 NAS（需要 Node.js >= 18）：

```bash
# 安装依赖
npm install

# 启动服务端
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
| `ssh.allowHosts` | `[]` | SSH 网关主机白名单；为空表示不限制 |
| `telemetry.enabled` | `true` | 是否开启三端飞行记录仪诊断上报 |

路由器端口转发（指向服务端内网 IP）：

- **TCP** `8765`：网页 + 信令 + SSH 网关
- **UDP** `3478`：TURN / STUN
- **UDP** `49160–49200`：TURN 中继数据

### 3. 构建前端与原生客户端

```bash
# 构建控制台与客户端前端资源
cd frontend && npm install && npm run build:web && npm run build:native
```

构建 Rust 原生被控端（需要 Rust 工具链）：

```bash
cd native
# 本地开发运行
cargo tauri dev

# 或使用发布打包脚本（可注入内置服务端地址）
SUPERDESK_SERVER=wss://your-domain.example.com:8765 ./scripts/release.sh
```

更多原生客户端编译、签名与虚拟驱动细节请见 [native/README.md](native/README.md)。

---

## 🛠️ 常用命令

```bash
# 运行服务端单元测试
npm test

# 命令行查看飞行记录仪诊断数据
node server/sdlog.js --help
node server/sdlog.js issues
node server/sdlog.js sessions --bad
```

---

## 🤝 参与贡献

欢迎提交 Issue 和 Pull Request！贡献前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)。

## 📄 开源协议

本项目基于 [MIT License](LICENSE) 开源。
