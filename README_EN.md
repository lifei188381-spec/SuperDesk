<div align="center">

<img src="web/icon.svg" width="88" height="88" alt="SuperDesk Logo" />

# SuperDesk

**Self-hosted Open-Source Remote Desktop · Weak-Centralized · Open Protocol**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Demo](https://img.shields.io/badge/Demo-yw.hk.cn%3A8765-brightgreen.svg)](https://yw.hk.cn:8765)
[![Spec](https://img.shields.io/badge/Spec-Open%20Draft%200.2-gold.svg)](docs/spec.md)
[![Rust](https://img.shields.io/badge/Host-Rust%20%2B%20Tauri-orange.svg)](native/)
[![Node.js](https://img.shields.io/badge/Server-Node.js-green.svg)](server/)
[![WebRTC](https://img.shields.io/badge/Transport-WebRTC%20%2F%20AV1%20%2F%20H.265-purple.svg)](docs/protocol.md)

[简体中文](README.md) · [English](README_EN.md) · [Demo Site](https://yw.hk.cn:8765) · [Spec](docs/spec.md) · [Implementation Notes](docs/protocol.md)

</div>

---

**SuperDesk** is a **weak-centralized, open-protocol** self-hosted remote control and productivity suite: remote desktop, terminal, files, port tunnels, and mesh networking. **Identity and access authorization stay strictly on the endpoints; servers are replaceable, untrusted couriers** — no vendor lock-in, no device limits, and no subscription fees.

This repository is both the **specification and its open-source reference implementation**: the spec lives in [docs/spec.md](docs/spec.md), the protocol SDK in [sdk/js/](sdk/js/), and the conformance tests in [conformance/](conformance/). (Spec and UI are currently written in Chinese.)

## 🌍 Demo Site

**<https://yw.hk.cn:8765>** — a public site running the code in this repository:

- **Look around**: the landing page opens in any browser; the [download page](https://yw.hk.cn:8765/download.html) offers macOS and Windows clients (including a Windows 7 compatible build).
- **Attach a device**: set the server address in the host to `https://yw.hk.cn:8765`. No access key is needed.
- **Connect**: the web console and the client work after signing in; registration requires an invite code. Whoever connects still needs the target device's own verification code or fixed password, which is checked on the device itself — the site never sees it and cannot stand in for it.
- **Verify**: the site declares its capabilities at [`/.well-known/superdesk`](https://yw.hk.cn:8765/.well-known/superdesk), and you can run the conformance tests against it:

  ```bash
  node conformance/run.js --site https://yw.hk.cn:8765
  ```

> The demo site is for evaluation only, with no guarantee of availability or data retention. Self-host for real use (see Quick Start below). Because the server is only a courier, moving to your own site changes neither device identity nor access passwords.

## 🏛️ Weak Centralization & Open Protocol

Unlike traditional remote desktop tools that lock accounts, device identity, and routing into a vendor cloud, SuperDesk keeps trust at the edges (see the [spec](docs/spec.md)):

- **🔐 Endpoint-Owned Identity (Ed25519 + Key Pinning)**: each device generates and keeps its Ed25519 private key locally (**never uploaded**). The public key is the device identity; every handshake signature binds the session ID and the DTLS certificate fingerprint, so no middleman can swap certificates or impersonate a device.
- **🗝️ Access Checked by the Device Itself (CPace PAKE)**: every connection — same-account devices and administrators included — needs the device's verification code or fixed password. The password never passes through the server, which takes no part in the authorization decision and cannot substitute for it.
- **📮 Servers as "Untrusted Couriers"**: rendezvous (signaling) and relay (standard **TURN, RFC 8656**) only introduce peers and forward ciphertext. Replace or self-host them at any time.
- **🧩 Multiple Providers Side by Side**: a device can attach to several servers at once; a controller reaches a device on another site with `device-code@site`; hole-punching and relay servers are user-configurable. Each site declares what it offers at `/.well-known/superdesk`.
- **📜 Open, Interoperable Protocol**: identity, authorization, rendezvous, and transport are all documented, with an SDK and conformance tests, so any compliant device, controller, or provider can interoperate.

## ✨ Key Features

- **🦀 Native Rust Client (macOS / Windows, host and controller in one)**
  - Hardware **AV1 / H.265 / H.264** encoding, negotiated automatically: NVIDIA direct encode, zero-copy on Intel / AMD GPUs, macOS VideoToolbox.
  - **True-color 4:4:4** and **HDR10 passthrough** when both ends support them, with automatic fallback otherwise.
  - Office and Game modes, up to 240 fps, with network-adaptive bitrate.
- **🐧 Headless Linux Server Host**
  - A single binary with no GUI: remote terminal, file transfer, port tunnels, mesh networking. Runs as a systemd service; installs and upgrades with a [one-line script](web/install.sh) (x86_64 / arm64).
  - Ships a local management page (default port 8769) for status and settings; also used by the Windows 7 compatible build.
- **🌐 Zero-Install Browser / PWA Controller**
  - Control from any desktop, tablet, or phone browser; installable as a PWA.
  - WebCodecs hardware decoding, pointer-lock game mode, live screen annotation, two-way clipboard sync, drag-and-drop file transfer, gamepad passthrough, and audio streaming.
  - Touch gestures on mobile (tap / drag, long-press right click, two-finger scroll, virtual keyboard).
- **🖥️ Wireless Virtual Display**
  - Create a virtual monitor remotely that matches the controller's resolution, scaling, and refresh rate (up to 240Hz) — turn an iPad or a spare laptop into a second screen.
- **🕸️ Mesh Networking (Windows / Linux)**
  - Devices with mesh enabled each get a virtual address and reach each other over the hole-punched channel, falling back to relay. **Subnet routing** lets one device expose the LAN it sits on to the other members.
- **🚀 P2P First + Built-in TURN + IPv6 Hole Punching**
  - Built-in signaling and TURN/STUN with IPv4/IPv6 dual-stack hole punching. Direct whenever possible, relay only when the network requires it.
- **🔒 P2P Port Tunnels & SSH Gateway**
  - Map remote LAN ports (RDP, databases, web apps) or a SOCKS5 proxy to your machine over an encrypted tunnel, without exposing ports to the internet.
  - Built-in web SSH terminal (`xterm.js`); passwords and keys are used once and never stored.
- **✈️ Three-Sided Flight Recorder (Automatic Diagnostics)**
  - Web, host, and server keep an always-on diagnostic event stream and upload context to your own server when something goes wrong. Inspect it with `node server/sdlog.js` or the console's Diagnostics page (never records keystrokes, clipboard, passwords, or screen content).

---

## 🏗️ Architecture

| Component | Path | Stack | Description |
| --- | --- | --- | --- |
| **Server** | `server/` | Node.js, `ws`, `node-turn`, `ssh2` | Accounts, rendezvous (signaling), built-in TURN, SSH gateway, reverse proxy, diagnostics, static hosting |
| **Web Controller** | `web/` | Vanilla JS, WebRTC, WebCodecs, PWA | Landing page, download page, remote stage (desktop and mobile) |
| **Console UI** | `frontend/` | Vue 3 + Naive UI | Web console (built to `web/console/`) and client UI (built to `native/ui/v/`) |
| **Native Client** | `native/` | Rust + Tauri | Capture and encode, input, virtual display, tunnels, mesh, auto-update; headless server build on Linux |
| **Spec & Docs** | `docs/` | Markdown | [spec.md](docs/spec.md) capability spec, [protocol.md](docs/protocol.md) implementation notes and roadmap |
| **Protocol SDK** | `sdk/js/` | JavaScript | Identity, password verification, rendezvous (no WebRTC) |
| **Conformance** | `conformance/` | Node.js | Checks any site or device against the spec |

> Note: `host/` and `dist/` are a deprecated early Electron prototype, fully replaced by `native/`.

---

## 🚀 Quick Start (Self-Hosting)

### 1. Start the Server

On an always-on Linux / macOS / Windows machine or NAS (Node.js >= 18):

```bash
npm install
```

```bash
npm run server
```

The first launch prints the **initial web login password** and the **host access key**, and creates `server/config.json`. The access key is not needed by default: a host attaches with just the server address. To accept only hosts that carry the key, set `"open": { "host": false }` in `config.json`. Change the login password right away:

```bash
npm run set-password -- your-new-password
```

Show the access key again at any time:

```bash
node server/index.js --show-host-key
```

### 2. Configuration & Port Forwarding

Edit `server/config.json`:

| Field | Default | Description |
| --- | --- | --- |
| `port` | `8765` | Web, signaling, and SSH gateway port (TCP) |
| `publicHost` | `your-domain.example.com` | Public domain or IP, used for TURN relay addresses |
| `tls.cert` / `tls.key` | `""` | Certificate paths to enable HTTPS / WSS (**strongly recommended on the internet**; browser clipboard and PWA install require HTTPS) |
| `turn.port` | `3478` | Built-in TURN / STUN port (UDP) |
| `turn.minPort`–`maxPort` | `49160–49200` | TURN relay port range (UDP) |
| `turn.externalIp` | `""` | Public IP override; resolved from `publicHost` when empty |
| `open.host` | `true` | Whether hosts may attach without the access key |
| `open.guest` | `false` | Whether to allow connecting without signing in (device code plus the device's verification code / fixed password) |
| `proxy` | disabled | Reverse proxy: serve other web apps on the same port |
| `ssh.allowHosts` | `[]` | SSH gateway host allowlist; empty means unrestricted |
| `telemetry.enabled` | `true` | Whether the flight recorder uploads diagnostics |

Forward these ports on your router to the server:

- **TCP** `8765`: web + signaling + SSH gateway
- **UDP** `3478`: TURN / STUN
- **UDP** `49160–49200`: TURN relay data

### 3. Attach Devices

- **macOS / Windows**: download the client from `/download.html` on your site and set the server address to your site.
- **Linux server**:

  ```bash
  curl -fsSL https://your-site:8765/install.sh | sudo sh -s -- --server wss://your-site:8765
  ```

  Optional flags: `--name NAME`, `--access-pass PASSWORD --access-mode fixed`, `--net on [--net-subnets 192.168.3.0/24]`.

### 4. Build from Source

```bash
cd frontend && npm install && npm run build:web && npm run build:native
```

Build the Rust native client (requires the Rust toolchain):

```bash
cd native && cargo tauri dev
```

See [native/README.md](native/README.md) for release packaging, code signing, and the virtual display driver. Release builds for desktop and Linux run on GitHub Actions ([.github/workflows/](.github/workflows/)).

---

## 🛠️ Common Commands

```bash
# Server tests
npm test

# Conformance tests (against any site)
node conformance/run.js --site https://yw.hk.cn:8765

# Flight recorder data
node server/sdlog.js issues
node server/sdlog.js sessions --bad
```

---

## 🤝 Contributing

Issues and pull requests are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) first. When you change protocol behavior, update [docs/spec.md](docs/spec.md) and [conformance/](conformance/) together.

## 📄 License

[MIT License](LICENSE)
