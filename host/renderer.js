'use strict';
// 被控端渲染进程：连接信令服务器，采集屏幕并通过 WebRTC 推给控制端
const $ = (s) => document.querySelector(s);
const api = window.sd;

let cfg = null;
let ws = null;
let ice = [];
let retry = 0;
let reconnectTimer = null;
const sessions = new Map(); // sid -> { pc, dc, stream, displayId, opts }

function setState(text, cls) {
  $('#state').textContent = text;
  $('#dot').className = 'dot ' + (cls || '');
  $('#head-state').textContent = cls === 'on' ? '本机在线' : text;
  $('#head-dot').className = 'dot ' + (cls || '');
}

// 顶栏标签：“远程控制”由主进程在窗口里叠一层控制台页面
function setTab(tab) {
  document.querySelectorAll('.tabs button').forEach((b) => b.classList.toggle('on', b.dataset.tab === tab));
  api.setTab(tab);
}
document.querySelectorAll('.tabs button').forEach((b) => (b.onclick = () => setTab(b.dataset.tab)));
$('#go-remote').onclick = () => setTab('remote');
const updateSess = () => {
  $('#sess').textContent = sessions.size ? `正在被 ${sessions.size} 个控制端远程控制` : '';
  api.sessionCount(sessions.size);
};

// ---------- 信令连接 ----------
function connect() {
  clearTimeout(reconnectTimer);
  if (ws) {
    ws.onclose = null;
    ws.close();
  }
  if (!cfg.server || !cfg.key) return setState('请填写服务器地址和接入密钥', 'bad');
  let url;
  try {
    url = new URL('/ws', cfg.server).href;
  } catch {
    return setState('服务器地址格式不正确', 'bad');
  }
  setState('正在连接服务器…');
  ws = new WebSocket(url);
  ws.onopen = () => ws.send(JSON.stringify({ type: 'host', key: cfg.key, id: cfg.id, secret: cfg.secret, name: cfg.name, platform: cfg.platform }));
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data);
    if (m.type === 'ok') {
      ice = m.ice || [];
      retry = 0;
      setState('已上线，等待连接', 'on');
    } else if (m.type === 'denied') {
      if (m.reason === 'id-taken') {
        // 设备码已绑定到别的设备：换一个新设备码后重连
        setState('设备码冲突，正在更换…', 'bad');
        ws.onclose = null;
        api.resetIdentity().then(async () => {
          cfg = await api.getConfig();
          $('#dev-id').textContent = cfg.id.replace(/(\d{3})(?=\d)/g, '$1 ');
          connect();
        });
        return;
      }
      setState(m.message || '接入密钥错误', 'bad');
      ws.onclose = null;
    } else if (m.type === 'session') {
      startSession(m.sid, m.opts || {}).catch((err) => {
        console.error(err);
        endSession(m.sid, true);
      });
    } else if (m.type === 'signal') {
      onSignal(m);
    } else if (m.type === 'end') {
      endSession(m.sid, false);
    }
  };
  ws.onclose = () => {
    setState('连接断开，正在重连…', 'bad');
    [...sessions.keys()].forEach((sid) => endSession(sid, false));
    reconnectTimer = setTimeout(connect, Math.min(1000 * 2 ** retry++, 15000));
  };
}
const sigSend = (o) => ws && ws.readyState === 1 && ws.send(JSON.stringify(o));

// ---------- 采集 ----------
async function captureDisplay(displayId, fps) {
  const video = { frameRate: { ideal: fps, max: fps } };
  await api.setCapture({ displayId, audio: true });
  try {
    return await navigator.mediaDevices.getDisplayMedia({ video, audio: true });
  } catch {
    await api.setCapture({ displayId, audio: false });
    return navigator.mediaDevices.getDisplayMedia({ video, audio: false });
  }
}

function preferH264(pc) {
  // H.264 在多数电脑和手机上有硬件编解码，延迟和功耗更低
  const caps = RTCRtpSender.getCapabilities('video');
  if (!caps) return;
  const rank = (c) => (/h264/i.test(c.mimeType) ? 0 : 1);
  const codecs = [...caps.codecs].sort((a, b) => rank(a) - rank(b));
  pc.getTransceivers().forEach((t) => {
    if (t.sender.track && t.sender.track.kind === 'video') {
      try {
        t.setCodecPreferences(codecs);
      } catch {}
    }
  });
}

async function applyCfg(S, o) {
  const fps = Math.min(120, Math.max(5, Number(o.fps) || 60));
  const kbps = Math.min(80000, Math.max(500, Number(o.kbps) || 10000));
  const res = [0, 720, 1080, 1440, 2160].includes(Number(o.res)) ? Number(o.res) : 1440;
  const game = o.mode === 'game';
  S.opts = { fps, kbps, res, mode: game ? 'game' : 'office' };
  const sender = S.pc.getSenders().find((s) => s.track && s.track.kind === 'video');
  if (!sender) return;
  sender.track.contentHint = game ? 'motion' : 'detail';

  // 分辨率档位：让采集器直接按目标高度缩放，省掉 4K 原生采集和编码的开销
  const disp = (await api.displays()).find((d) => d.id === S.displayId);
  const nativeH = disp ? disp.h : 0;
  const nativeW = disp ? disp.w : 0;
  const targetH = res && nativeH > res ? res : nativeH;
  const c = { frameRate: { ideal: fps, max: fps } };
  // 只在需要缩小时才加宽高约束；原生分辨率不加，否则采集器会走一遍多余的缩放，帧率大跌
  if (targetH && nativeW && targetH < nativeH) {
    c.height = { max: targetH };
    c.width = { max: Math.round((nativeW * targetH) / nativeH) };
  }
  try {
    await sender.track.applyConstraints(c);
  } catch {}
  const actualH = sender.track.getSettings().height || nativeH;

  const p = sender.getParameters();
  if (!p.encodings || !p.encodings.length) p.encodings = [{}];
  p.encodings[0].maxBitrate = kbps * 1000;
  p.encodings[0].maxFramerate = fps;
  // 采集器不支持缩放时，退回在编码阶段缩小
  p.encodings[0].scaleResolutionDownBy = targetH && actualH > targetH ? actualH / targetH : 1;
  p.degradationPreference = game ? 'maintain-framerate' : 'maintain-resolution';
  try {
    await sender.setParameters(p);
  } catch (e) {
    console.warn('setParameters', e.message);
  }
}

async function sendInfo(S, error) {
  if (S.dc.readyState !== 'open') return;
  S.dc.send(JSON.stringify({ t: 'info', displays: await api.displays(), cur: S.displayId, error }));
}

// ---------- 会话 ----------
async function startSession(sid, opts) {
  const list = await api.displays();
  const S = { displayId: (list.find((d) => d.primary) || list[0]).id, opts };
  sessions.set(sid, S);
  updateSess();

  const pc = (S.pc = new RTCPeerConnection({ iceServers: ice }));
  const dc = (S.dc = pc.createDataChannel('input', { ordered: true }));
  setupFiles(S, pc.createDataChannel('file', { ordered: true }));
  pc.onicecandidate = (e) => e.candidate && sigSend({ type: 'signal', sid, data: { candidate: e.candidate } });
  pc.onconnectionstatechange = () => {
    if (pc.connectionState === 'failed' || pc.connectionState === 'closed') endSession(sid, true);
  };

  let captureError;
  try {
    S.stream = await captureDisplay(S.displayId, Number(opts.fps) || 60);
    S.stream.getTracks().forEach((t) => pc.addTrack(t, S.stream));
    preferH264(pc);
  } catch (e) {
    captureError = '被控端无法采集屏幕，请检查屏幕录制权限：' + e.message;
  }
  if (!sessions.has(sid)) return pc.close(); // 采集期间对方已挂断

  dc.onopen = async () => {
    await applyCfg(S, S.opts);
    sendInfo(S, captureError);
  };
  dc.onmessage = async (e) => {
    let m;
    try {
      m = JSON.parse(e.data);
    } catch {
      return;
    }
    if (m.t === 'cfg') applyCfg(S, m);
    else if (m.t === 'disp') switchDisplay(S, String(m.id));
    else if (m.t === 'getclip') dc.send(JSON.stringify({ t: 'clip', s: (await api.clipGet()).slice(0, 60000) }));
    else api.input(S.displayId, m);
  };

  await pc.setLocalDescription(await pc.createOffer());
  sigSend({ type: 'signal', sid, data: { sdp: pc.localDescription } });
}

async function switchDisplay(S, id) {
  const list = await api.displays();
  if (!list.some((d) => d.id === id) || id === S.displayId) return;
  try {
    const stream = await captureDisplay(id, S.opts.fps);
    const sender = S.pc.getSenders().find((s) => s.track && s.track.kind === 'video');
    await sender.replaceTrack(stream.getVideoTracks()[0]);
    stream.getAudioTracks().forEach((t) => t.stop()); // 音频沿用原来的
    if (S.stream) S.stream.getVideoTracks().forEach((t) => t.stop());
    if (S.videoStream) S.videoStream.getTracks().forEach((t) => t.stop());
    S.videoStream = stream;
    S.displayId = id;
    await applyCfg(S, S.opts);
    sendInfo(S);
  } catch (e) {
    sendInfo(S, '切换屏幕失败：' + e.message);
  }
}

async function onSignal(m) {
  const S = sessions.get(m.sid);
  if (!S) return;
  try {
    if (m.data.sdp) await S.pc.setRemoteDescription(m.data.sdp);
    else if (m.data.candidate) await S.pc.addIceCandidate(m.data.candidate);
  } catch (e) {
    console.warn('signal', e.message);
  }
}

function endSession(sid, notify) {
  const S = sessions.get(sid);
  if (!S) return;
  sessions.delete(sid);
  if (notify) sigSend({ type: 'end', sid });
  [S.stream, S.videoStream].forEach((st) => st && st.getTracks().forEach((t) => t.stop()));
  try {
    S.pc.close();
  } catch {}
  // 中断的上传删掉半截文件，未完成的下载释放句柄
  if (S.puts) S.puts.forEach((_v, id) => api.putAbort(id));
  if (S.gets) S.gets.clear();
  api.releaseInput();
  updateSess();
}

// ---------- 文件传输 ----------
// 二进制帧：4 字节传输编号（大端）+ 数据；控制消息为 JSON 文本
const CHUNK = 64 * 1024 - 4; // WebRTC 数据通道单条消息上限 256KB，取 64KB 更稳
const HIGH = 4 * 1024 * 1024;
const frame = (id, bytes) => {
  const out = new Uint8Array(4 + bytes.byteLength);
  new DataView(out.buffer).setUint32(0, id);
  out.set(bytes, 4);
  return out.buffer;
};
const waitLow = (ch) =>
  new Promise((r) => {
    if (ch.bufferedAmount <= ch.bufferedAmountLowThreshold || ch.readyState !== 'open') return r();
    ch.addEventListener('bufferedamountlow', r, { once: true });
    ch.addEventListener('close', r, { once: true });
  });

function setupFiles(S, ch) {
  S.fdc = ch;
  S.puts = new Map(); // id -> 处理链 Promise
  S.gets = new Set();
  ch.binaryType = 'arraybuffer';
  ch.bufferedAmountLowThreshold = 1024 * 1024;
  const send = (o) => ch.readyState === 'open' && ch.send(JSON.stringify(o));
  // 去掉 Electron 给主进程错误加的英文前缀，只留给人看的那句
  const fail = (id, e) =>
    send({ op: 'err', id, message: String((e && e.message) || e).replace(/^Error invoking remote method '[^']+': (Error: )?/, '') });

  ch.onmessage = (e) => {
    if (typeof e.data !== 'string') {
      const id = new DataView(e.data).getUint32(0);
      const chain = S.puts.get(id);
      if (chain) S.puts.set(id, chain.then(() => api.putChunk(id, new Uint8Array(e.data, 4))));
      return;
    }
    let m;
    try {
      m = JSON.parse(e.data);
    } catch {
      return;
    }
    if (m.op === 'ls') {
      api.fsList(m.path).then((r) => send({ op: 'ls', ...r }), (err) => fail(null, err));
    } else if (m.op === 'put') {
      S.puts.set(m.id, api.putBegin(m.id, m.dir, m.name));
    } else if (m.op === 'putEnd') {
      const chain = S.puts.get(m.id);
      if (!chain) return;
      S.puts.delete(m.id);
      chain.then(() => api.putEnd(m.id)).then((p) => send({ op: 'putDone', id: m.id, path: p }), (err) => {
        api.putAbort(m.id);
        fail(m.id, err);
      });
    } else if (m.op === 'putAbort') {
      const chain = S.puts.get(m.id);
      S.puts.delete(m.id);
      if (chain) chain.catch(() => {}).then(() => api.putAbort(m.id));
    } else if (m.op === 'get') {
      sendFile(S, m.id, String(m.path), send).catch((err) => fail(m.id, err));
    } else if (m.op === 'getCancel') {
      S.gets.delete(m.id);
    }
  };
}

async function sendFile(S, id, file, send) {
  const ch = S.fdc;
  const { handle, size, name } = await api.fsOpen(file);
  S.gets.add(id);
  try {
    send({ op: 'getStart', id, name, size });
    for (;;) {
      if (!S.gets.has(id) || ch.readyState !== 'open') return;
      const buf = await api.fsRead(handle, CHUNK * 16);
      if (!buf.byteLength) break;
      for (let off = 0; off < buf.byteLength; off += CHUNK) {
        if (ch.bufferedAmount > HIGH) await waitLow(ch);
        if (!S.gets.has(id) || ch.readyState !== 'open') return;
        ch.send(frame(id, buf.subarray(off, off + CHUNK)));
      }
    }
    send({ op: 'getEnd', id });
  } finally {
    S.gets.delete(id);
    api.fsClose(handle);
  }
}

// ---------- 界面 ----------
async function refreshPerms() {
  const p = await api.perms();
  const mark = (el, ok) => {
    el.textContent = ok ? '已授权' : '未授权';
    el.className = ok ? 'ok' : 'no';
  };
  mark($('#p-screen'), p.screen);
  mark($('#p-access'), p.access && !p.inputError);
  $('#p-ask').hidden = p.screen && p.access;
  $('#p-hint').textContent = p.inputError
    ? '键鼠模块加载失败：' + p.inputError
    : p.screen && p.access
      ? ''
      : '在“系统设置 → 隐私与安全性”里勾选本程序后，需重新打开本程序才生效。';
}

(async () => {
  cfg = await api.getConfig();
  if (cfg.platform === 'darwin') document.body.classList.add('mac');
  $('#dev-id').textContent = cfg.id.replace(/(\d{3})(?=\d)/g, '$1 ');
  $('#server').value = cfg.server;
  $('#key').value = cfg.key;
  $('#name').value = cfg.name;
  $('#auto').checked = cfg.autoStart;
  $('#save').onclick = async () => {
    const next = { server: $('#server').value, key: $('#key').value, name: $('#name').value, autoStart: $('#auto').checked };
    await api.saveConfig(next);
    cfg = await api.getConfig();
    retry = 0;
    connect();
  };
  $('#p-ask').onclick = () => api.askPerms();
  refreshPerms();
  setInterval(refreshPerms, 5000);
  connect();
})();
