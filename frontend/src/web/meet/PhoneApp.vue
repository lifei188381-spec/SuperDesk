<script setup>
// 手机扫码打开的页面（/console/phone.html#手机码，二维码在电脑上的参会页里）：用手机的摄像头、麦克风，
// 以电脑上那位参会者的名义推进会议。服务器那头是 server/meet.js 的 phone-* 几条（docs/protocol.md 10.7）：
// 这条连接不算参会者，不进名单、不收别人的画面和声音，只推这两路。不记录任何音视频内容。
//
// 手机浏览器的几个坑，这里都要接住：
//   切到后台、锁屏：系统会停掉摄像头（iOS 连麦克风也停），连接也可能被挂起。切走时先把画面暂停（别人那边显示头像，
//   不是卡住的一帧）；回来时检查轨道，被停掉了就重新打开换上（replaceTrack），要点一下才打得开时提示点一下；
//   连接断了凭续连码在 90 秒内接回去（刷新页面也行，续连码在 sessionStorage 里）。
//   屏幕自动熄灭：推的时候申请屏幕常亮（Wake Lock），切回来重新申请。
//   来电、别的应用占用：轨道变成 muted，提示一下，恢复了自己接着推。
import { reactive, computed, onMounted, onBeforeUnmount, markRaw } from 'vue';
import { Device } from 'mediasoup-client';

const log = (ev, d, lvl) => { try { window.SDT && window.SDT.log('phone.' + ev, d || {}, lvl); } catch (e) {} };
const BACK = 'sd_phone_back'; // 续连码：{ key, until }
const BACK_TTL = 85e3; // 服务器留 90 秒，这边少算一点

const st = reactive({
  phase: 'connecting', // connecting 连接中 / ready 连上了、还没开始 / live 在推 / ended 结束了
  title: '', name: '', err: '', tip: '', ended: '',
  hold: false, // 电脑上的会议页断线了，等它回来
  reconnecting: false,
  wantCam: true, wantMic: false, facing: 'user',
  cam: null, mic: null, // 服务器那边的状态：{ id, paused } 或 null
  rec: false, // 会议正在录制（手机推的声音也会被录下来；摄像头不录）
  preview: null, // 摄像头的画面（自己看）
  needTap: false, // 摄像头 / 麦克风被系统停了，要点一下才能重新打开
  busy: false,
});

// ---------- 信令 ----------
let ws = null, rid = 0, key = '', device = null, sendT = null, quitting = false;
const waits = new Map();
function conn() {
  if (ws && ws.readyState === 1) return Promise.resolve(ws);
  return new Promise((ok, bad) => {
    const u = new URL('../meet', location.href);
    u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:'; u.hash = ''; u.search = '';
    const w = new WebSocket(u.href);
    let opened = false;
    w.onopen = () => { opened = true; ws = w; ok(w); };
    w.onerror = () => { if (!opened) bad(new Error('连不上服务器')); };
    w.onclose = () => {
      if (ws !== w) return;
      ws = null;
      for (const x of waits.values()) x.bad(new Error('和服务器的连接断了'));
      waits.clear();
      if (!quitting && (st.phase === 'live' || st.phase === 'ready')) reconnect();
    };
    w.onmessage = (e) => {
      let m; try { m = JSON.parse(e.data); } catch (x) { return; }
      if (m.rid !== undefined) { const x = waits.get(m.rid); if (x) { waits.delete(m.rid); m.ok ? x.ok(m.data) : x.bad(new Error(m.error || '请求失败')); } return; }
      if (m.ev) { try { onEvent(m); } catch (x) { log('ev-fail', { ev: m.ev, msg: String(x && x.message) }, 'warn'); } }
    };
  });
}
async function call(type, args) {
  const w = await conn();
  return new Promise((ok, bad) => {
    const id = ++rid;
    waits.set(id, { ok, bad });
    w.send(JSON.stringify({ type, rid: id, ...(args || {}) }));
    setTimeout(() => { if (waits.delete(id)) bad(new Error('服务器没有回应')); }, 15000);
  });
}
const label = () => { const u = navigator.userAgent; return /iPhone/.test(u) ? 'iPhone' : /iPad/.test(u) ? 'iPad' : /Android/.test(u) ? 'Android 手机' : '手机'; };
const saveKey = () => { try { sessionStorage.setItem(BACK, JSON.stringify({ key, until: Date.now() + BACK_TTL })); } catch (e) {} };
const dropKey = () => { try { sessionStorage.removeItem(BACK); } catch (e) {} };

// 凭手机码（或者断线后的续连码）连进来
async function hello(token, back) {
  const r = await call('phone', { token, back, label: label() });
  key = r.key;
  saveKey();
  st.title = r.title; st.name = r.name;
  if (!device) { device = new Device(); await device.load({ routerRtpCapabilities: r.caps }); }
  log('hello', { back: !!back });
}

// ---------- 本机的摄像头、麦克风 ----------
const tracks = {}; // 来源 -> MediaStreamTrack
const prods = {}; // 来源 -> 正在推的 Producer
let autoPaused = false; // 切到后台时替人暂停了画面，回来时恢复
const ENC = {
  mic: { codecOptions: { opusStereo: false, opusDtx: true } },
  // 和电脑上开摄像头一样分三层：小窗只收最低那层
  cam: { encodings: [{ scaleResolutionDownBy: 4, maxBitrate: 150_000 }, { scaleResolutionDownBy: 2, maxBitrate: 500_000 }, { scaleResolutionDownBy: 1, maxBitrate: 1_500_000 }], codecOptions: { videoGoogleStartBitrate: 600 } },
};
const camC = () => ({ facingMode: st.facing, width: { ideal: 1280 }, height: { ideal: 720 }, frameRate: { ideal: 30 } });
const micC = { echoCancellation: true, noiseSuppression: true, autoGainControl: true };
const mediaErr = (e, what) => {
  const n = e && e.name;
  if (!navigator.mediaDevices) return '这个浏览器用不了摄像头和麦克风（页面要用 https 打开；在微信、QQ 里扫的码，点右上角换成手机自带的浏览器打开）';
  if (n === 'NotAllowedError' || n === 'SecurityError') return `没有允许使用${what}：在浏览器的网站设置里允许后，刷新这个页面`;
  if (n === 'NotFoundError' || n === 'OverconstrainedError') return `没找到${what}`;
  if (n === 'NotReadableError') return `${what}被别的应用占着（通话、相机），关掉它再试`;
  return `${what}打不开：${(e && e.message) || e}`;
};
function setTrack(source, t) {
  const old = tracks[source];
  tracks[source] = t;
  if (old && old !== t) { try { old.stop(); } catch (e) {} }
  if (source === 'cam') st.preview = markRaw(new MediaStream([t]));
  // 被系统停掉（锁屏、切后台、别的应用抢走）
  t.addEventListener('ended', () => { if (tracks[source] === t) onLost(source); });
  // 被系统暂时占用（来电）：恢复了自己接着推
  t.addEventListener('mute', () => { if (tracks[source] === t && !document.hidden) st.tip = (source === 'cam' ? '摄像头' : '麦克风') + '被系统暂停了（来电，或者别的应用在用）'; });
  t.addEventListener('unmute', () => { if (/被系统暂停了/.test(st.tip)) st.tip = ''; });
}
function onLost(source) {
  log('track-ended', { source, hidden: document.hidden }, 'warn');
  // 在后台：回到前台时（onVis）再打开
  if (!document.hidden && st.phase === 'live') revive(source);
}
// 轨道被停掉了：重新打开，换到正在推的那一路上（不用重新协商，别人那边不断）
async function revive(source) {
  try {
    const s = await navigator.mediaDevices.getUserMedia(source === 'cam' ? { video: camC() } : { audio: micC });
    const t = source === 'cam' ? s.getVideoTracks()[0] : s.getAudioTracks()[0];
    setTrack(source, t);
    if (prods[source]) await prods[source].replaceTrack({ track: t });
    st.needTap = false;
    log('revived', { source });
    return true;
  } catch (e) {
    // iOS 上有时要用户点一下才能重新打开
    st.needTap = true;
    log('revive-fail', { source, name: e && e.name }, 'warn');
    return false;
  }
}
async function tapRevive() {
  for (const s of ['cam', 'mic']) if (tracks[s] && tracks[s].readyState === 'ended' && !(await revive(s))) { st.tip = mediaErr({ name: 'NotReadableError' }, s === 'cam' ? '摄像头' : '麦克风'); return; }
  st.needTap = false;
  wake();
}

// ---------- 推 ----------
async function makeTransport() {
  const info = await call('phone-transport');
  const t = device.createSendTransport(info);
  t.on('connect', ({ dtlsParameters }, ok, bad) => { call('connect', { id: t.id, dtlsParameters }).then(() => ok(), bad); });
  t.on('produce', ({ kind, rtpParameters, appData }, ok, bad) => { call('phone-produce', { transport: t.id, kind, rtpParameters, source: appData.source }).then((r) => ok({ id: r.id }), bad); });
  t.on('connectionstatechange', (s) => {
    log('transport', { state: s }, s === 'failed' ? 'warn' : 'info');
    if (s === 'failed') st.tip = '音视频连不上服务器（会议用的端口可能没放行，或者这个网络拦了），换个网络试试';
    else if (s === 'connected' && /连不上服务器/.test(st.tip)) st.tip = '';
  });
  sendT = t;
}
async function publish(source) {
  const p = await sendT.produce({ track: tracks[source], stopTracks: false, ...ENC[source], appData: { source } });
  prods[source] = p;
}
function closeProds() { for (const k of Object.keys(prods)) { try { prods[k].close(); } catch (e) {} delete prods[k]; } }
// 开始推、断线接回来、电脑上的页面回来了：把手上开着的轨道都推上去
async function goLive() {
  if (!sendT) await makeTransport();
  for (const s of ['cam', 'mic']) {
    if (!tracks[s] || prods[s]) continue;
    if (tracks[s].readyState === 'ended' && !(await revive(s))) continue;
    await publish(s);
  }
  // 刚好在后台：画面先停着
  if (document.hidden && prods.cam) pauseCam(true, true);
}

async function start() {
  if (st.busy) return;
  st.err = '';
  if (!st.wantCam && !st.wantMic) { st.err = '摄像头和麦克风至少选一个'; return; }
  st.busy = true;
  try {
    if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) throw new Error(mediaErr(null));
    let s;
    try { s = await navigator.mediaDevices.getUserMedia({ video: st.wantCam ? camC() : false, audio: st.wantMic ? micC : false }); }
    catch (e) { throw new Error(mediaErr(e, st.wantCam && st.wantMic ? '摄像头和麦克风' : st.wantCam ? '摄像头' : '麦克风')); }
    for (const t of s.getTracks()) setTrack(t.kind === 'video' ? 'cam' : 'mic', t);
    st.phase = 'live';
    await goLive();
    info();
    wake();
    log('start', { cam: !!tracks.cam, mic: !!tracks.mic, facing: st.facing });
  } catch (e) {
    st.err = e.message;
    if (st.phase !== 'live') { for (const k of Object.keys(tracks)) { try { tracks[k].stop(); } catch (x) {} delete tracks[k]; } st.preview = null; }
  } finally { st.busy = false; }
}

// 手机上的几个按钮
const camOn = computed(() => !!(st.cam && !st.cam.paused));
const micOn = computed(() => !!(st.mic && !st.mic.paused));
async function pauseCam(paused, auto) {
  const p = prods.cam;
  if (!p) return;
  if (paused) p.pause(); else p.resume();
  if (!auto) autoPaused = false;
  await call('phone-pause', { source: 'cam', on: paused }).catch((e) => { if (!auto) st.tip = e.message; });
  if (auto && paused) autoPaused = true;
}
async function toggleCam() {
  if (st.busy) return;
  st.busy = true;
  try {
    if (prods.cam) return await pauseCam(camOn.value);
    // 没开、或者电脑上关掉了：重新打开
    const s = await navigator.mediaDevices.getUserMedia({ video: camC() }).catch((e) => { throw new Error(mediaErr(e, '摄像头')); });
    setTrack('cam', s.getVideoTracks()[0]);
    await publish('cam');
  } catch (e) { st.tip = e.message; } finally { st.busy = false; }
}
async function toggleMic() {
  if (st.busy) return;
  st.busy = true;
  try {
    if (prods.mic) {
      const paused = micOn.value;
      await call('phone-pause', { source: 'mic', on: paused });
      if (paused) prods.mic.pause(); else prods.mic.resume();
      return;
    }
    const s = await navigator.mediaDevices.getUserMedia({ audio: micC }).catch((e) => { throw new Error(mediaErr(e, '麦克风')); });
    setTrack('mic', s.getAudioTracks()[0]);
    await publish('mic');
  } catch (e) { st.tip = e.message; } finally { st.busy = false; }
}
// 前后摄像头：先关旧的再开新的（不少手机不能同时开两个摄像头）
async function flip() {
  if (st.busy || !tracks.cam) return;
  st.busy = true;
  const was = st.facing;
  st.facing = was === 'user' ? 'environment' : 'user';
  try {
    try { tracks.cam.stop(); } catch (e) {}
    const s = await navigator.mediaDevices.getUserMedia({ video: camC() });
    const t = s.getVideoTracks()[0];
    setTrack('cam', t);
    if (prods.cam) await prods.cam.replaceTrack({ track: t });
    info();
  } catch (e) {
    st.facing = was;
    st.tip = mediaErr(e, '摄像头');
    revive('cam');
  } finally { st.busy = false; }
}
const info = () => call('phone-info', { bg: document.hidden, facing: st.facing }).catch(() => {});

// ---------- 服务器发来的 ----------
function onEvent(m) {
  if (m.ev === 'state') {
    st.cam = m.cam; st.mic = m.mic; st.rec = !!m.rec;
    // 电脑上（或者主持人）静音了：本地也停发，省上行
    for (const s of ['cam', 'mic']) { const p = prods[s], x = m[s]; if (p && x && p.id === x.id && p.paused !== x.paused) { if (x.paused) p.pause(); else p.resume(); } }
  } else if (m.ev === 'off') {
    // 电脑上关掉了这一路：轨道收掉，要用时在手机上再打开
    const p = prods[m.source];
    delete prods[m.source];
    try { p && p.close(); } catch (e) {}
    try { tracks[m.source] && tracks[m.source].stop(); } catch (e) {}
    delete tracks[m.source];
    if (m.source === 'cam') st.preview = null;
    st.tip = m.source === 'cam' ? '电脑上关掉了手机的摄像头，要用时点“摄像头”再打开' : '电脑上不用手机的麦克风了，要用时点“麦克风”再打开';
  } else if (m.ev === 'hold') {
    // 电脑上的会议页断线了：服务器已经停了这边推的几路，轨道留着，等它回来
    st.hold = true;
    closeProds();
    log('hold', {});
  } else if (m.ev === 'resume') {
    st.hold = false;
    if (m.name) st.name = m.name;
    if (st.phase === 'live') goLive().catch((e) => { st.tip = e.message; });
    log('resume', {});
  } else if (m.ev === 'closed') finish(m.reason || '结束了');
}

// ---------- 断线重连 ----------
async function reconnect() {
  if (st.reconnecting) return;
  st.reconnecting = true;
  closeProds();
  try { sendT && sendT.close(); } catch (e) {}
  sendT = null;
  st.cam = st.mic = null;
  log('reconnect', {}, 'warn');
  // 服务器留 90 秒
  for (const wait of [300, 1000, 2000, 3000, 4000, 5000, 5000, 8000, 8000, 10000, 10000, 10000, 10000]) {
    await new Promise((r) => setTimeout(r, wait));
    if (quitting) return;
    try {
      await hello(key, true);
      st.reconnecting = false;
      if (st.phase === 'live') { await goLive(); info(); }
      log('reconnected', {});
      return;
    } catch (e) {
      if (/断开太久|二维码不对|不在会议里|过期/.test(e.message)) break;
    }
  }
  st.reconnecting = false;
  finish('和服务器的连接断开太久了。要接着用，在电脑上重新打开二维码扫一次');
}

// ---------- 切后台、锁屏、屏幕常亮 ----------
let lock = null;
async function wake() {
  if (st.phase !== 'live' || document.hidden || !('wakeLock' in navigator)) return;
  try { if (!lock || lock.released) lock = await navigator.wakeLock.request('screen'); } catch (e) {}
}
async function onVis() {
  if (st.phase !== 'live') return;
  if (document.hidden) {
    // 系统马上要停摄像头：先把画面暂停，别人那边显示头像，不是卡住的一帧
    if (prods.cam && camOn.value) pauseCam(true, true);
    info();
    return;
  }
  wake();
  if (!ws && !st.reconnecting) { reconnect(); return; }
  for (const s of ['cam', 'mic']) if (tracks[s] && tracks[s].readyState === 'ended') await revive(s);
  if (autoPaused) { autoPaused = false; pauseCam(false, true); }
  info();
}

function finish(reason) {
  if (st.phase === 'ended') return;
  quitting = true;
  closeProds();
  try { sendT && sendT.close(); } catch (e) {}
  for (const k of Object.keys(tracks)) { try { tracks[k].stop(); } catch (e) {} delete tracks[k]; }
  try { lock && lock.release(); } catch (e) {}
  dropKey();
  Object.assign(st, { phase: 'ended', ended: reason, preview: null, hold: false, reconnecting: false, needTap: false, tip: '' });
  if (ws) { try { ws.close(); } catch (e) {} }
  log('end', { reason });
}
let byeArmedAt = 0;
function bye() {
  const now = Date.now();
  if (now - byeArmedAt > 4000) {
    byeArmedAt = now;
    st.tip = '再点一次「结束」确认断开，电脑上会改回不用手机';
    return;
  }
  byeArmedAt = 0;
  try { ws && ws.readyState === 1 && ws.send(JSON.stringify({ type: 'phone-bye' })); } catch (e) {}
  finish('已结束，可以关掉这个页面了');
}

// 这个页面开着时又扫了一个码（同一个标签页里只有 # 后面变了，页面不会重新加载）：按新码重来
const onHash = () => { if (location.hash.length > 1) location.reload(); };
onMounted(async () => {
  document.addEventListener('visibilitychange', onVis);
  window.addEventListener('hashchange', onHash);
  // 手机码只用一次：拿到就从地址里抹掉（刷新时凭 sessionStorage 里的续连码）
  const token = location.hash.slice(1);
  if (token) history.replaceState(null, '', location.pathname);
  let back = null;
  try { back = JSON.parse(sessionStorage.getItem(BACK) || 'null'); } catch (e) {}
  try {
    if (token) await hello(token, false);
    else if (back && back.until > Date.now()) { key = back.key; await hello(back.key, true); }
    else throw new Error('请用电脑上会议页里的“用手机当摄像头”二维码打开这个页面');
    st.phase = 'ready';
  } catch (e) { quitting = true; st.phase = 'ended'; st.ended = e.message; dropKey(); if (ws) { try { ws.close(); } catch (x) {} } }
});
onBeforeUnmount(() => { document.removeEventListener('visibilitychange', onVis); window.removeEventListener('hashchange', onHash); });

const vStream = {
  mounted(el, b) { el.srcObject = b.value || null; },
  updated(el, b) { if (el.srcObject !== (b.value || null)) el.srcObject = b.value || null; },
  beforeUnmount(el) { el.srcObject = null; },
};
const IC = {
  mic: '<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/>',
  micOff: '<path d="M9 9v2a3 3 0 0 0 4.6 2.5M15 10.5V6a3 3 0 0 0-5.7-1.3M5 11a7 7 0 0 0 11 5.7M19 11a7 7 0 0 1-.5 2.6M12 18v3M4 4l16 16"/>',
  cam: '<rect x="3" y="6" width="12" height="12" rx="2"/><path d="M15 10.5l6-3.5v10l-6-3.5"/>',
  camOff: '<path d="M10 6h3a2 2 0 0 1 2 2v3l6-4v10l-3.5-2.3M15 15v1a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2M4 4l16 16"/>',
  flip: '<path d="M4 9a8 8 0 0 1 14-3l2 2M20 4v4h-4M20 15a8 8 0 0 1-14 3l-2-2M4 20v-4h4"/>',
  end: '<path d="M6 6l12 12M18 6L6 18"/>',
};
</script>

<template>
  <div class="ph">
    <div v-if="st.phase === 'connecting'" class="center"><p class="muted">正在连接…</p></div>

    <div v-else-if="st.phase === 'ended'" class="center">
      <h2>多机位设备</h2>
      <p class="muted">{{ st.ended }}</p>
    </div>

    <div v-else-if="st.phase === 'ready'" class="center">
      <h2>多机位接入</h2>
      <p class="muted">接入会议「{{ st.title }}」（{{ st.name }}），不另占参会名额。</p>
      <label class="row"><input v-model="st.wantCam" type="checkbox"> 摄像头</label>
      <div v-if="st.wantCam" class="seg">
        <button :class="{ on: st.facing === 'user' }" @click="st.facing = 'user'">前置</button>
        <button :class="{ on: st.facing === 'environment' }" @click="st.facing = 'environment'">后置</button>
      </div>
      <label class="row"><input v-model="st.wantMic" type="checkbox"> 麦克风</label>
      <p v-if="st.wantMic" class="muted small">电脑开着外放时，手机的麦克风会把会议的声音再收进去（别人听到回声）：电脑戴耳机，或者只用手机的摄像头。</p>
      <p class="muted small">推的时候屏幕保持常亮。切到别的应用、锁屏时手机系统会停掉摄像头，回到这个页面会自动接上。</p>
      <p v-if="st.err" class="err">{{ st.err }}</p>
      <button class="go" :disabled="st.busy" @click="start">{{ st.busy ? '正在打开…' : '开始' }}</button>
    </div>

    <template v-else>
      <video v-if="st.preview" v-stream="st.preview" class="pv" :class="{ mirror: st.facing === 'user', dim: !camOn }" autoplay playsinline muted></video>
      <div v-else class="pv none"><p class="muted">没有开摄像头</p></div>
      <header class="top">
        <b>{{ st.title }}<span v-if="st.rec" class="recbadge">● 录制中</span></b>
        <span>以 {{ st.name }} 的名义 · {{ st.hold ? '电脑上的会议页断线了，等它回来…' : st.reconnecting ? '连接断了，正在重新连接…' : [camOn && '画面', micOn && '声音'].filter(Boolean).join('、') ? '正在推' + [camOn && '画面', micOn && '声音'].filter(Boolean).join('、') : '画面和声音都关着' }}</span>
      </header>
      <p v-if="st.tip" class="tip" @click="st.tip = ''">{{ st.tip }}</p>
      <p v-if="st.mic && st.mic.paused" class="tip info">麦克风静音中</p>
      <div v-if="st.needTap" class="tap" @click="tapRevive">
        <p>摄像头 / 麦克风被系统停掉了</p>
        <button class="go">点这里继续</button>
      </div>
      <footer class="bar">
        <button :class="{ off: !micOn }" :disabled="st.busy || st.hold || st.reconnecting" @click="toggleMic"><svg viewBox="0 0 24 24" v-html="micOn ? IC.mic : IC.micOff"></svg><span>麦克风</span></button>
        <button :class="{ off: !camOn }" :disabled="st.busy || st.hold || st.reconnecting" @click="toggleCam"><svg viewBox="0 0 24 24" v-html="camOn ? IC.cam : IC.camOff"></svg><span>摄像头</span></button>
        <button :disabled="st.busy || !st.preview" @click="flip"><svg viewBox="0 0 24 24" v-html="IC.flip"></svg><span>翻转</span></button>
        <button class="bad" @click="bye"><svg viewBox="0 0 24 24" v-html="IC.end"></svg><span>结束</span></button>
      </footer>
    </template>
  </div>
</template>

<style>
html,body,#app{height:100%;margin:0;background:var(--bg,#0e1116);color:var(--fg,#e8ebef)}
.ph{position:relative;height:100%;overflow:hidden;font:15px/1.6 -apple-system,BlinkMacSystemFont,"PingFang SC","Microsoft YaHei",sans-serif}
.center{max-width:420px;margin:0 auto;padding:max(28px,env(safe-area-inset-top)) 22px 28px;display:flex;flex-direction:column;gap:12px}
.center h2{margin:8px 0 0;font-size:20px}
.muted{color:var(--muted,#8d96a3);margin:0}
.small{font-size:12.5px}
.err{margin:0;padding:9px 12px;border-radius:9px;background:#3a1c1c;color:#ff9b9b;font-size:13.5px}
:root[data-theme="light"] .err{background:#fee2e2;color:#b91c1c}
.row{display:flex;align-items:center;gap:10px;font-size:16px;padding:6px 0}
.row input{width:20px;height:20px;accent-color:#3b82f6}
.seg{display:flex;gap:6px}
.seg button{flex:1;height:40px;border-radius:9px;border:1px solid var(--line,#2a313b);background:var(--card2,#1d222a);color:var(--fg,#e8ebef);font:inherit}
.seg button.on{background:#1f3a63;border-color:#3b82f6;color:#fff}
:root[data-theme="light"] .seg button.on{background:#2563eb;border-color:#2563eb;color:#fff}
.go{height:50px;border:0;border-radius:12px;background:#3b82f6;color:#fff;font:inherit;font-size:17px;font-weight:600;margin-top:6px}
.go:disabled{opacity:.6}
.pv{position:absolute;inset:0;width:100%;height:100%;object-fit:cover;background:#000}
.pv.mirror{transform:scaleX(-1)}
.pv.dim{opacity:.25}
.pv.none{display:flex;align-items:center;justify-content:center}
.top{position:absolute;left:0;right:0;top:0;padding:max(12px,env(safe-area-inset-top)) 16px 26px;background:linear-gradient(rgba(0,0,0,.65),transparent);display:flex;flex-direction:column;gap:2px;font-size:13px}
.top b{font-size:15px}
.recbadge{margin-left:8px;padding:1px 8px;border-radius:999px;background:#e53935;color:#fff;font-size:12px;font-weight:600;vertical-align:2px}
/* 统一顶部居中胶囊提示，不再一个在顶一个在底 */
.tip{position:absolute;left:50%;transform:translateX(-50%);top:calc(max(12px,env(safe-area-inset-top)) + 52px);max-width:calc(100% - 24px);margin:0;padding:8px 14px;border-radius:10px;background:#1e232c;border:1px solid #2e3542;box-shadow:0 8px 24px rgba(0,0,0,.38);color:#eef1f7;font-size:13px;line-height:1.45;display:inline-flex;align-items:center;gap:8px;white-space:nowrap}
.tip::before{content:'';width:7px;height:7px;border-radius:50%;background:#f59f00;flex:none}
.tip.info{top:calc(max(12px,env(safe-area-inset-top)) + 96px);bottom:auto;background:#1e232c;color:#eef1f7}
.tip.info::before{background:#3b82f6}
:root[data-theme="light"] .tip,
:root[data-theme="light"] .tip.info{background:#ffffff;border-color:#dde2e8;color:#181c24;box-shadow:0 8px 24px rgba(15,23,42,.14)}
.tap{position:absolute;inset:0;z-index:5;background:rgba(0,0,0,.75);display:flex;flex-direction:column;align-items:center;justify-content:center;gap:14px;padding:24px}
.tap .go{padding:0 28px}
.bar{position:absolute;left:0;right:0;bottom:0;padding:18px 10px max(14px,env(safe-area-inset-bottom));background:linear-gradient(transparent,rgba(0,0,0,.7));display:flex;justify-content:space-around}
.bar button{display:flex;flex-direction:column;align-items:center;gap:4px;width:68px;padding:8px 0;border:0;border-radius:14px;background:rgba(40,46,56,.85);color:#e8ebef;font:inherit;font-size:12px}
.bar button.off{background:rgba(120,40,40,.85)}
.bar button.bad{background:#c0392b}
.bar button:disabled{opacity:.5}
.bar svg{width:24px;height:24px;fill:none;stroke:currentColor;stroke-width:1.8;stroke-linecap:round;stroke-linejoin:round}
</style>
