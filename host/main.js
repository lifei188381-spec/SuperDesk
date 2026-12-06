'use strict';
// SuperDesk 被控端主进程
const {
  app, BrowserWindow, ipcMain, desktopCapturer, screen, session, clipboard, systemPreferences,
  powerSaveBlocker, shell, Tray, Menu, nativeImage, Notification, WebContentsView,
} = require('electron');
const fs = require('fs');
const fsp = fs.promises;
const os = require('os');
const path = require('path');
const crypto = require('crypto');

if (!app.requestSingleInstanceLock()) app.quit();

// 控制台里的 WebRTC 不把局域网地址藏在 xxx.local 后面：
// 被控端拿到真实地址后能主动出站打洞，Windows 被控端不用开防火墙入站规则也能连上
app.commandLine.appendSwitch('disable-features', 'WebRtcHideLocalIpsWithMdns');

const cfgFile = () => path.join(app.getPath('userData'), 'config.json');
let cfg = null;
function loadCfg() {
  try {
    cfg = JSON.parse(fs.readFileSync(cfgFile(), 'utf8'));
  } catch {
    cfg = {};
  }
  if (!/^\d{9}$/.test(cfg.id || '')) cfg.id = String(crypto.randomInt(100000000, 1000000000));
  // 设备私钥：服务端把设备码绑定到它，防止拿到接入密钥的人冒充本机
  if (!/^[A-Za-z0-9_-]{20,100}$/.test(cfg.secret || '')) cfg.secret = crypto.randomBytes(24).toString('base64url');
  cfg.server = cfg.server || 'ws://127.0.0.1:8765';
  cfg.key = cfg.key || '';
  cfg.name = cfg.name || os.hostname().replace(/\.local$/, '');
  saveCfg();
}
function saveCfg() {
  fs.mkdirSync(path.dirname(cfgFile()), { recursive: true });
  fs.writeFileSync(cfgFile(), JSON.stringify(cfg, null, 2), { mode: 0o600 });
}

let win = null;
let tray = null;
let quitting = false;
let sessionCount = 0;
let input = null;
let inputError = null;
let capture = { displayId: null, audio: false };

function displays() {
  const primary = screen.getPrimaryDisplay().id;
  return screen.getAllDisplays().map((d) => ({
    id: String(d.id),
    w: Math.round(d.size.width * d.scaleFactor),
    h: Math.round(d.size.height * d.scaleFactor),
    primary: d.id === primary,
  }));
}

function perms() {
  if (process.platform !== 'darwin') return { screen: true, access: true };
  return {
    screen: systemPreferences.getMediaAccessStatus('screen') === 'granted',
    access: systemPreferences.isTrustedAccessibilityClient(false),
  };
}

// ---------- 托盘 ----------
function trayIcon() {
  const S = 32;
  const mac = process.platform === 'darwin';
  const buf = Buffer.alloc(S * S * 4); // BGRA
  const set = (x, y, [r, g, b, a]) => {
    const i = (y * S + x) * 4;
    buf[i] = b; buf[i + 1] = g; buf[i + 2] = r; buf[i + 3] = a;
  };
  const fg = mac ? [0, 0, 0, 255] : [255, 255, 255, 255];
  if (!mac) for (let y = 0; y < S; y++) for (let x = 0; x < S; x++) set(x, y, [18, 184, 134, 255]);
  for (let y = 6; y <= 21; y++) for (let x = 4; x <= 27; x++) if (y <= 7 || y >= 20 || x <= 5 || x >= 26) set(x, y, fg);
  for (let y = 22; y <= 25; y++) for (let x = 15; x <= 16; x++) set(x, y, fg);
  for (let y = 26; y <= 27; y++) for (let x = 10; x <= 21; x++) set(x, y, fg);
  const img = nativeImage.createFromBitmap(buf, { width: S, height: S, scaleFactor: 2 });
  if (mac) img.setTemplateImage(true);
  return img;
}
function showWindow() {
  if (!win) return;
  win.show();
  win.focus();
}
function updateTray() {
  if (!tray) return;
  tray.setToolTip(sessionCount ? `SuperDesk：正在被 ${sessionCount} 个控制端远程控制` : `SuperDesk：已运行（设备码 ${cfg.id}）`);
  tray.setContextMenu(Menu.buildFromTemplate([
    { label: `设备码 ${cfg.id.replace(/(\d{3})(?=\d)/g, '$1 ')}`, enabled: false },
    { label: sessionCount ? `正在被远程控制（${sessionCount}）` : '空闲', enabled: false },
    { type: 'separator' },
    { label: '显示窗口', click: showWindow },
    { label: '退出 SuperDesk', click: () => app.quit() },
  ]));
}

// ---------- 控制台（远程控制标签） ----------
// 控制台就是服务端托管的网页端，在窗口顶栏下面叠一层 WebContentsView 显示
const HEADER = 46; // 与 renderer.html 里 header 的高度一致
let ctrlView = null;
let showingCtrl = false;
let htmlFullscreen = false;

function controlUrl() {
  try {
    const u = new URL(cfg.server);
    u.protocol = u.protocol === 'wss:' ? 'https:' : 'http:';
    u.pathname = '/';
    u.search = '?self=' + cfg.id; // 让控制台认出本机，避免自己连自己
    return u.href;
  } catch {
    return null;
  }
}

function errorPage(text) {
  const html = `<!doctype html><meta charset="utf-8"><body style="margin:0;height:100vh;display:grid;place-items:center;background:#0e1116;color:#e6e9ee;font:14px -apple-system,'PingFang SC','Microsoft YaHei',sans-serif"><div style="text-align:center;max-width:420px;line-height:1.7"><div style="font-size:16px;margin-bottom:8px">无法打开控制台</div><div style="color:#8b94a3">${text}</div></div></body>`;
  return 'data:text/html;charset=utf-8,' + encodeURIComponent(html);
}

function loadControl() {
  const url = controlUrl();
  ctrlView.webContents.loadURL(url || errorPage('服务器地址格式不正确，请在“本机”标签里检查。'));
}

function ensureCtrlView() {
  if (ctrlView) return ctrlView;
  ctrlView = new WebContentsView({
    webPreferences: { partition: 'persist:control', contextIsolation: true, nodeIntegration: false, backgroundThrottling: false },
  });
  ctrlView.setBackgroundColor('#0e1116');
  const wc = ctrlView.webContents;
  // 网页端请求全屏时，让整个窗口全屏，控制台铺满
  wc.on('enter-html-full-screen', () => {
    htmlFullscreen = true;
    win.setFullScreen(true);
    layoutCtrl();
  });
  wc.on('leave-html-full-screen', () => {
    htmlFullscreen = false;
    win.setFullScreen(false);
    layoutCtrl();
  });
  wc.setWindowOpenHandler(({ url }) => {
    if (/^https?:/.test(url)) shell.openExternal(url);
    return { action: 'deny' };
  });
  wc.on('did-fail-load', (_e, code, desc, url, isMain) => {
    if (!isMain || code === -3) return; // -3 = 被新导航打断，不算失败
    wc.loadURL(errorPage(`连不上服务器 ${controlUrl()}（${desc}）。<br>请确认服务器在运行、地址填写正确，然后重新点“远程控制”。`));
  });
  loadControl();
  return ctrlView;
}

function layoutCtrl() {
  if (!ctrlView || !showingCtrl || !win) return;
  const [w, h] = win.getContentSize();
  ctrlView.setBounds(htmlFullscreen ? { x: 0, y: 0, width: w, height: h } : { x: 0, y: HEADER, width: w, height: h - HEADER });
}

function setTab(tab) {
  showingCtrl = tab === 'remote';
  if (showingCtrl) {
    const v = ensureCtrlView();
    // 之前因连不上而显示的错误页，再次进入时重试
    if (v.webContents.getURL().startsWith('data:')) loadControl();
    win.contentView.addChildView(v);
    layoutCtrl();
    v.webContents.focus();
  } else if (ctrlView) {
    win.contentView.removeChildView(ctrlView);
  }
}

// ---------- 文件传输 ----------
const defaultDir = () => app.getPath('downloads');
const puts = new Map(); // 上传 id -> { stream, file, error }
const opens = new Map(); // 下载句柄 -> FileHandle
let handleSeq = 1;

function uniquePath(dir, name) {
  const base = path.basename(String(name)).replace(/[\\/:*?"<>|\x00-\x1f]/g, '_').slice(0, 200) || 'file';
  const ext = path.extname(base);
  const stem = base.slice(0, base.length - ext.length);
  let p = path.join(dir, base);
  for (let i = 1; fs.existsSync(p); i++) p = path.join(dir, `${stem} (${i})${ext}`);
  return p;
}

async function listDir(dir) {
  if (process.platform === 'win32' && dir === '') {
    const entries = [];
    for (let c = 65; c <= 90; c++) {
      const d = String.fromCharCode(c) + ':\\';
      try {
        await fsp.access(d);
        entries.push({ name: d, dir: true });
      } catch {}
    }
    return { path: '', parent: null, sep: '\\', entries };
  }
  // 默认从主目录开始：macOS 上“下载 / 桌面 / 文稿”受隐私保护，未授权时连列目录都不行
  const full = path.resolve(dir || os.homedir());
  let items;
  try {
    items = await fsp.readdir(full, { withFileTypes: true });
  } catch (e) {
    if (e.code === 'EPERM' || e.code === 'EACCES') {
      throw new Error(
        process.platform === 'darwin'
          ? `没有权限访问 ${full}。请在被控端 Mac 的“系统设置 → 隐私与安全性 → 完全磁盘访问权限”里勾选 SuperDesk 后重启它`
          : `没有权限访问 ${full}`,
      );
    }
    if (e.code === 'ENOENT') throw new Error(`文件夹不存在：${full}`);
    throw e;
  }
  const entries = (
    await Promise.all(
      items.slice(0, 5000).map(async (it) => {
        try {
          const st = await fsp.stat(path.join(full, it.name));
          return { name: it.name, dir: st.isDirectory(), size: st.size, mtime: st.mtimeMs, hidden: it.name.startsWith('.') };
        } catch {
          return null;
        }
      }),
    )
  ).filter(Boolean);
  // 文件夹在前，隐藏项（. 开头）排到最后
  entries.sort((a, b) => b.dir - a.dir || a.hidden - b.hidden || a.name.localeCompare(b.name, 'zh'));
  let parent = path.dirname(full);
  if (parent === full) parent = process.platform === 'win32' ? '' : null;
  return { path: full, parent, sep: path.sep, entries };
}

function registerFileIpc() {
  ipcMain.handle('fs:list', (_e, dir) => listDir(dir));
  ipcMain.handle('fs:put-begin', async (_e, id, dir, name) => {
    const target = uniquePath(dir ? path.resolve(dir) : defaultDir(), name);
    const stream = fs.createWriteStream(target, { flags: 'wx' });
    await new Promise((res, rej) => {
      stream.once('open', res);
      stream.once('error', rej);
    });
    const p = { stream, file: target, error: null };
    stream.on('error', (e) => (p.error = e.message));
    puts.set(id, p);
    return target;
  });
  ipcMain.on('fs:put-chunk', (_e, id, chunk) => {
    const p = puts.get(id);
    if (p && !p.error) p.stream.write(Buffer.from(chunk));
  });
  ipcMain.handle('fs:put-end', async (_e, id) => {
    const p = puts.get(id);
    if (!p) throw new Error('传输不存在');
    puts.delete(id);
    await new Promise((res, rej) => {
      p.stream.once('error', rej);
      p.stream.end(res);
    });
    if (p.error) throw new Error(p.error);
    return p.file;
  });
  ipcMain.handle('fs:put-abort', async (_e, id) => {
    const p = puts.get(id);
    if (!p) return;
    puts.delete(id);
    p.stream.destroy();
    await fsp.unlink(p.file).catch(() => {});
  });
  ipcMain.handle('fs:open', async (_e, file) => {
    const full = path.resolve(file);
    const st = await fsp.stat(full);
    if (!st.isFile()) throw new Error('只能下载文件，不能下载文件夹');
    const fh = await fsp.open(full, 'r');
    const handle = handleSeq++;
    opens.set(handle, fh);
    return { handle, size: st.size, name: path.basename(full) };
  });
  ipcMain.handle('fs:read', async (_e, handle, len) => {
    const fh = opens.get(handle);
    if (!fh) throw new Error('文件句柄无效');
    const buf = Buffer.allocUnsafe(Math.min(Math.max(len, 1), 1 << 20));
    const { bytesRead } = await fh.read(buf, 0, buf.length, null);
    return buf.subarray(0, bytesRead);
  });
  ipcMain.handle('fs:close', async (_e, handle) => {
    const fh = opens.get(handle);
    opens.delete(handle);
    if (fh) await fh.close().catch(() => {});
  });
}

// ---------- 启动 ----------
const startHidden = process.argv.includes('--hidden') || app.getLoginItemSettings().wasOpenedAtLogin;

app.whenReady().then(() => {
  loadCfg();
  try {
    input = require('./input');
  } catch (e) {
    inputError = e.message;
  }
  powerSaveBlocker.start('prevent-app-suspension');

  // 渲染进程调用 getDisplayMedia 时，由这里指定要采集的屏幕（不弹选择框）
  session.defaultSession.setDisplayMediaRequestHandler(async (req, cb) => {
    try {
      const sources = await desktopCapturer.getSources({ types: ['screen'], thumbnailSize: { width: 0, height: 0 } });
      const src = sources.find((s) => s.display_id === String(capture.displayId)) || sources[0];
      if (!src) return cb({});
      const audioOk = process.platform === 'win32' || process.platform === 'darwin';
      cb(capture.audio && req.audioRequested && audioOk ? { video: src, audio: 'loopback' } : { video: src });
    } catch {
      cb({});
    }
  });

  // 设备码被别的设备占用时，换一套新的设备码和私钥
  ipcMain.handle('cfg:reset-identity', () => {
    cfg.id = String(crypto.randomInt(100000000, 1000000000));
    cfg.secret = crypto.randomBytes(24).toString('base64url');
    saveCfg();
    updateTray();
    if (ctrlView) loadControl();
    return true;
  });
  ipcMain.handle('cfg:get', () => ({ ...cfg, platform: process.platform, autoStart: app.getLoginItemSettings().openAtLogin }));
  ipcMain.handle('cfg:set', (_e, c) => {
    cfg.server = String(c.server || '').trim();
    cfg.key = String(c.key || '').trim();
    cfg.name = String(c.name || '').trim().slice(0, 40) || cfg.name;
    saveCfg();
    if (typeof c.autoStart === 'boolean') app.setLoginItemSettings({ openAtLogin: c.autoStart, args: ['--hidden'] });
    updateTray();
    if (ctrlView) loadControl(); // 服务器换了，控制台跟着换
    return true;
  });
  ipcMain.handle('displays', () => displays());
  ipcMain.handle('perms', () => ({ ...perms(), inputError }));
  ipcMain.handle('perms:ask', () => {
    if (process.platform !== 'darwin') return;
    systemPreferences.isTrustedAccessibilityClient(true);
    if (!perms().screen) shell.openExternal('x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture');
  });
  ipcMain.handle('capture:set', (_e, c) => {
    capture = { displayId: c.displayId, audio: !!c.audio };
  });
  ipcMain.handle('clip:get', () => clipboard.readText().slice(0, 1e6));
  ipcMain.on('input', (_e, displayId, m) => {
    if (!input) return;
    try {
      input.handle(displayId, m);
    } catch (e) {
      console.error('input', e.message);
    }
  });
  ipcMain.on('input:release', () => input && input.releaseAll());
  ipcMain.on('tab', (_e, tab) => setTab(tab));
  ipcMain.on('session:count', (_e, n) => {
    if (n > sessionCount && Notification.isSupported()) {
      new Notification({ title: 'SuperDesk', body: '有控制端开始远程控制本机' }).show();
    }
    sessionCount = n;
    updateTray();
  });
  registerFileIpc();

  tray = new Tray(trayIcon());
  tray.on('click', showWindow);
  updateTray();

  // 菜单：Mac 只保留应用菜单和编辑菜单（输入框里 ⌘C/⌘V 要靠它）；不放 ⌘W，免得远程时误关窗口
  Menu.setApplicationMenu(
    process.platform === 'darwin' ? Menu.buildFromTemplate([{ role: 'appMenu' }, { role: 'editMenu' }]) : null,
  );

  win = new BrowserWindow({
    width: 1180,
    height: 760,
    minWidth: 480,
    minHeight: 560,
    show: !startHidden,
    title: 'SuperDesk',
    backgroundColor: '#0e1116',
    titleBarStyle: process.platform === 'darwin' ? 'hiddenInset' : 'default',
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      backgroundThrottling: false, // 窗口隐藏时仍要持续推流
    },
  });
  win.setMenuBarVisibility(false);
  win.loadFile(path.join(__dirname, 'renderer.html'));
  win.on('resize', layoutCtrl);
  win.on('enter-full-screen', layoutCtrl);
  win.on('leave-full-screen', layoutCtrl);
  // 关窗口只是隐藏到托盘，被控端继续在后台待命
  win.on('close', (e) => {
    if (!quitting) {
      e.preventDefault();
      win.hide();
    }
  });
});

app.on('second-instance', showWindow);
app.on('activate', showWindow);
app.on('window-all-closed', () => {});
app.on('before-quit', () => {
  quitting = true;
  if (input) input.releaseAll();
});
