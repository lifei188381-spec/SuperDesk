<div align="center">

<img src="web/icon.svg" width="88" height="88" alt="SuperDesk Logo" />

# SuperDesk

**Self-hosted Open-Source Remote Desktop, Virtual Display, P2P Tunnel & SSH Gateway**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Host-Rust%20%2B%20Tauri-orange.svg)](native/)
[![Node.js](https://img.shields.io/badge/Server-Node.js-green.svg)](server/)
[![WebRTC](https://img.shields.io/badge/Transport-WebRTC%20%2F%20H.265-purple.svg)](docs/protocol.md)

[简体中文](README.md) · [English](README_EN.md)

</div>

---

**SuperDesk** is a self-hosted remote desktop and productivity suite that runs entirely on your own infrastructure. All signaling, media negotiation, and relay traffic stay on your own server — **no third-party accounts, no device limits, and no subscription fees**.

## ✨ Key Features

- **🦀 Native Rust Host & Client (macOS / Windows)**
  - Hardware-accelerated **H.265 (HEVC)** & **H.264** encoding (macOS VideoToolbox & Windows Media Foundation).
  - Native Windows Media Foundation + DirectComposition HEVC rendering path for smooth, low-latency playback.
  - **Ed25519 Device Identity**: Cryptographic device keypair authentication prevents device ID spoofing.
- **🌐 Zero-Install Browser / PWA Controller**
  - Control any machine from desktop, tablet, or phone browsers; installable as a PWA.
  - Supports **WebCodecs H.265 hardware decoding**, Office (sharp text) & Game (high-FPS pointer-lock) modes, live screen annotation, clipboard sync, drag-and-drop file transfer, gamepad passthrough, and system audio streaming.
  - Touch-first mobile UI with intuitive gestures and virtual keyboard.
- **🖥️ Wireless Virtual Display**
  - Dynamically create virtual monitors and match your phone, tablet, or HiDPI screen's native resolution and scaling — turn an iPad or spare laptop into a wireless secondary monitor.
- **🚀 P2P First + Built-in TURN + IPv6 Hole Punching**
  - Includes a built-in Node.js signaling server and TURN/STUN relay with IPv4/IPv6 dual-stack hole punching. Direct P2P whenever possible, automatic TURN fallback when behind strict NATs.
- **🔒 P2P Port Tunneling & Web SSH Gateway**
  - Forward remote LAN ports (RDP, databases, internal web apps) or spin up a SOCKS5 proxy over an encrypted P2P tunnel without exposing ports to the public internet.
  - Built-in `xterm.js` SSH gateway hosted by your server.
- **✈️ 3-Tier Flight Recorder (Built-in Diagnostics)**
  - Privacy-first telemetry across web, native client, and server (never logs keystrokes, clipboard, or screen content). Inspect issues via `node server/sdlog.js` or the web Diagnostics tab.

---

## 🏗️ Architecture

| Component | Path | Stack | Description |
| --- | --- | --- | --- |
| **Server** | `server/` | Node.js, `ws`, `node-turn`, `ssh2` | Auth, signaling, built-in TURN relay, SSH gateway, telemetry, static hosting |
| **Web Controller** | `web/` | Vanilla JS, WebRTC, WebCodecs, PWA | Landing page, download portal, remote desktop stage (desktop & mobile) |
| **Console UI** | `frontend/` | Vue 3 + Naive UI | Web console (`web/console/`) & native app UI (`native/ui/v/`) |
| **Native App** | `native/` | Rust + Tauri | All-in-one host & controller: capture, HW encode, input, virtual display, P2P tunnel |
| **Protocol Spec** | `docs/protocol.md` | Markdown | Open device identity, Ed25519 verification & signaling protocol |

---

## 🚀 Quick Start

### 1. Start the Server

Requires Node.js >= 18 on an always-on machine (Linux / macOS / Windows / NAS):

```bash
npm install
npm run server
```

On first launch, the terminal prints your **initial web login password** and **host access key**, and creates `server/config.json`. Update your password right away:

```bash
npm run set-password -- your-new-password
```

### 2. Configuration & Port Forwarding

Edit `server/config.json`:

| Field | Default | Description |
| --- | --- | --- |
| `port` | `8765` | HTTP/HTTPS, WebSocket signaling & SSH gateway port (TCP) |
| `publicHost` | `your-domain.example.com` | Public domain or IP for TURN candidates |
| `tls.cert` / `tls.key` | `""` | Paths to TLS certificate & key to enable HTTPS/WSS (strongly recommended) |
| `turn.port` | `3478` | Built-in TURN/STUN port (UDP) |
| `turn.minPort`–`maxPort` | `49160–49200` | TURN relay UDP port range |
| `turn.externalIp` | `""` | Optional static public IP override |
| `ssh.allowHosts` | `[]` | Allowed SSH target hosts (empty = unrestricted) |

Forward these ports on your router to the server:
- **TCP** `8765`
- **UDP** `3478`
- **UDP** `49160–49200`

### 3. Build Frontend & Native Client

```bash
cd frontend && npm install && npm run build:web && npm run build:native
```

Build the Rust native client (requires Rust toolchain):

```bash
cd native
cargo tauri dev
```

See [native/README.md](native/README.md) for release packaging and code-signing details.

---

## 🧪 Testing & Diagnostics

```bash
npm test
node server/sdlog.js --help
```

## 🤝 Contributing

Contributions are welcome! Please check [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR.

## 📄 License

[MIT License](LICENSE)
