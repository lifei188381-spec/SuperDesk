// 会议的连接和媒体（server/meet.js 的另一头）：信令走 /meet 的 WebSocket，音视频经服务器转发（mediasoup）。
// 页面只管显示：这里维护一份响应式状态 st，界面照着画。不记录任何音视频内容、聊天内容。
//
// 人多的时候省流量靠两条：
//   画面按需订阅——只收界面上正显示着的那几格摄像头（setVisible），翻走的过几秒退订；共享的屏幕一直收。
//   声音由服务器把关——开着麦的人多了，服务器只转最近在出声的几路（页面这边照常订阅，不用管）。
import { reactive, markRaw } from 'vue';
import { Device } from 'mediasoup-client';

const T = () => window.SDT;
const log = (ev, d, lvl) => { try { T() && T().log('meet.' + ev, d || {}, lvl); } catch (e) {} };
const lsGet = (k) => { try { return localStorage.getItem(k) || ''; } catch (e) { return ''; } };
const lsPut = (k, v) => { try { localStorage.setItem(k, v); } catch (e) {} };

export const st = reactive({
  phase: 'home', // home 没带房间号 / lobby 进门前 / waiting 等主持人放行 / room 会议中 / ended 结束了
  room: '', title: '', needPass: false, count: 0, max: 0, start: 0,
  mine: null, // 我的会议：{ personal, list }（登录了才有）
  err: '', ended: '', busy: false,
  logged: !!lsGet('sd_token'),
  name: lsGet('sd_meet_name'),
  me: '', host: '', cohost: false, speaker: '', lastSpeaker: '',
  settings: { lock: false, waiting: false, allowUnmute: true, muteOnJoin: false },
  peers: [], // 别人：{ id, name, host, acct, hand, cam, hasCam, screen, mic, micPaused, spoke }（cam / screen 是 MediaStream）
  waiting: [], // 等着进来的人（只有主持人收得到）：{ id, name }
  chat: [], unread: 0, chatOpen: false, // 聊天：{ from, name, text, t, me }
  hand: false,
  mic: false, micBusy: false, cam: null, camBusy: false, screen: null, screenBusy: false,
  viaClient: false, // 正在由自己账号下的一台客户端替自己共享屏幕
  shareCtl: false, // 用客户端共享时：允许别人请求控制那台电脑
  shareDevices: [], // 能替自己共享的设备：{ id, name, platform }
  scene: [], // 自己共享屏幕时摆在画面上的图层：{ id, kind: 'cam' | 'img', x, y, w, round, img, ar }（x / y / w 是相对共享画面的比例）
  layerOk: false, // 这次共享能不能摆图层（浏览器共享：要支持在独立线程里合成画面；客户端共享：客户端在那台电脑的屏幕上显示图层）
  compScreen: '', // 用客户端共享时，客户端推的屏幕那一路的编号（摆图层时自己预览用）
  compCam: '', // 客户端那边摄像头小窗的状态：ok / unsupported / denied / none / busy
  ownScreen: null, // 用客户端共享时，自己预览的那台电脑的屏幕（MediaStream；只在摆图层时订阅）
  // 连着的手机（扫码替自己推摄像头 / 麦克风）：{ cam: {id, paused} | null, mic: 同上, bg: 切到了后台, facing, label }；
  // 手机断线、等它在 90 秒内连回来时是 { lost: true }
  phone: null,
  phoneCam: null, // 手机摄像头的画面（自己这边看的那一份，MediaStream）
  phoneQr: null, // 正在显示的二维码：{ url, until, warn }
  reconnecting: false,
  tip: '',
  // 录制：rec 是会议里的状态 { on, since, by }；recLobby 进门前看到“正在录制”；canRecord 服务器能录（装了 FFmpeg）
  rec: { on: false }, recLobby: false, canRecord: false, recBusy: false,
  recs: null, // 我的录像：{ available, why, maxKeepDays, list }（登录了才有）
});

// ---------- 信令 ----------
let ws = null, opening = null, rid = 0, quitting = false;
const waits = new Map();
function conn() {
  if (ws && ws.readyState === 1) return Promise.resolve(ws);
  if (opening) return opening;
  opening = new Promise((ok, bad) => {
    const u = new URL('../meet', location.href);
    u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:'; u.hash = ''; u.search = '';
    const w = new WebSocket(u.href);
    w.onopen = () => { ws = w; opening = null; ok(w); };
    w.onerror = () => { if (opening) { opening = null; bad(new Error('连不上服务器')); } };
    w.onclose = () => {
      if (ws === w) ws = null;
      for (const x of waits.values()) x.bad(new Error('和服务器的连接断了'));
      waits.clear();
      if (st.phase === 'waiting') { st.phase = 'lobby'; st.err = '和服务器的连接断了，请重新进入'; }
      else if (st.phase === 'room' && !quitting) reconnect();
    };
    w.onmessage = (e) => {
      let m; try { m = JSON.parse(e.data); } catch (x) { return; }
      if (m.rid !== undefined) { const x = waits.get(m.rid); if (x) { waits.delete(m.rid); m.ok ? x.ok(m.data) : x.bad(new Error(m.error || '请求失败')); } return; }
      if (m.ev) { try { onEvent(m); } catch (x) { log('ev-fail', { ev: m.ev, msg: String(x && x.message) }, 'warn'); } }
    };
  });
  return opening;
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
// 会议里的操作：失败了把原因显示成提示
const act = (type, args) => call(type, args).catch((e) => { st.tip = e.message; });

// ---------- 进门前 ----------
export async function peek(room) {
  st.err = '';
  st.room = room;
  try {
    const r = await call('peek', { room });
    Object.assign(st, { title: r.title, needPass: r.pass, count: r.n, max: r.max, start: r.start || 0, recLobby: !!r.rec, phase: 'lobby' });
  } catch (e) { st.phase = 'home'; st.err = e.message; }
}
export async function create(title, pass) {
  st.err = ''; st.busy = true;
  try {
    const r = await call('create', { token: lsGet('sd_token'), title, pass });
    location.hash = r.room;
    await peek(r.room);
    return r.room;
  } catch (e) { st.err = e.message; return ''; } finally { st.busy = false; }
}

// ---------- 进会议 ----------
let device = null, sendT = null, recvT = null, key = '', want = null;
const local = {}; // 自己开着的轨道：source -> MediaStreamTrack（断线重连时拿它们重新发）
const producers = {}; // 自己在发的：source -> Producer
const consumers = new Map(); // 订阅的：consumer id -> { c, peer, source, el }
const audioBox = () => { let b = document.getElementById('meet-audio'); if (!b) { b = document.createElement('div'); b.id = 'meet-audio'; b.hidden = true; document.body.appendChild(b); } return b; };

function transportOf(info, dir) {
  const t = dir === 'send' ? device.createSendTransport(info) : device.createRecvTransport(info);
  t.on('connect', ({ dtlsParameters }, ok, bad) => { call('connect', { id: t.id, dtlsParameters }).then(() => ok(), bad); });
  if (dir === 'send') t.on('produce', ({ kind, rtpParameters, appData }, ok, bad) => { call('produce', { transport: t.id, kind, rtpParameters, source: appData.source }).then((r) => ok({ id: r.id }), bad); });
  t.on('connectionstatechange', (s) => {
    log('transport', { dir, state: s }, s === 'failed' ? 'warn' : 'info');
    // 连不上转发端口（服务器没放行、网络只让走网页端口）：说明白，不让人对着黑画面等
    if (s === 'failed') st.tip = '音视频连不上服务器（会议用的端口可能没放行），别人看不到、听不到你，你也收不到别人的';
    else if (s === 'connected' && /连不上服务器/.test(st.tip)) st.tip = '';
  });
  return t;
}
const peerOf = (id) => st.peers.find((x) => x.id === id);
function addPeer(p) {
  const x = reactive({ id: p.id, name: p.name, host: !!p.host, cohost: !!p.cohost, ctl: p.ctl || '', acct: !!p.acct, hand: !!p.hand, cam: null, hasCam: false, camPaused: false, screen: null, mic: false, micPaused: false, spoke: 0 });
  x.prods = markRaw({}); // 对方在发的：source -> producer id
  st.peers.push(x);
  for (const pr of p.producers || []) onProduce(x, pr);
  return x;
}

// 对方开始发一路：声音和屏幕马上订阅，摄像头等界面上显示到了再订阅
function onProduce(peer, pr) {
  peer.prods[pr.source] = pr.id;
  if (pr.source === 'mic') { peer.mic = true; peer.micPaused = !!pr.paused; }
  // 摄像头暂停着（手机切到了后台）：格子里显示头像，不是卡住的一帧
  if (pr.source === 'cam') { peer.hasCam = true; peer.camPaused = !!pr.paused; syncCams(); } else subscribe(peer, pr.source);
}
function offProduce(peer, id) {
  for (const k of Object.keys(peer.prods)) {
    if (peer.prods[k] !== id) continue;
    delete peer.prods[k];
    if (k === 'cam') { peer.hasCam = false; peer.cam = null; peer.camPaused = false; }
    else if (k === 'screen') peer.screen = null;
    else if (k === 'mic') { peer.mic = false; peer.micPaused = false; }
  }
}
const pending = new Set(); // 正在订阅的：peer id + source
async function subscribe(peer, source) {
  const producer = peer.prods[source], tag = peer.id + source;
  if (!producer || !recvT || pending.has(tag)) return;
  pending.add(tag);
  try {
    const r = await call('consume', { producer, caps: device.rtpCapabilities });
    const c = await recvT.consume({ id: r.id, producerId: r.producer, kind: r.kind, rtpParameters: r.rtpParameters });
    const item = { c, peer: peer.id, source, el: null };
    consumers.set(c.id, item);
    const stream = markRaw(new MediaStream([c.track]));
    if (c.kind === 'audio') {
      const a = document.createElement('audio');
      a.autoplay = true; a.srcObject = stream;
      audioBox().appendChild(a);
      a.play().catch(() => { st.tip = '浏览器拦住了声音，点一下页面任意位置就能听到'; });
      item.el = a;
    } else if (source === 'screen') peer.screen = stream;
    else peer.cam = stream;
    await call('resume', { id: c.id });
    if (source === 'cam') { const s = visible.get(peer.id); if (s !== undefined) setSpatial(c.id, item, s); }
  } catch (e) { log('consume-fail', { source, msg: e.message }, 'warn'); }
  finally { pending.delete(tag); if (source === 'cam') syncCams(); }
}
function dropConsumer(id, tell) {
  const x = consumers.get(id);
  if (!x) return;
  consumers.delete(id);
  try { x.c.close(); } catch (e) {}
  if (x.el) x.el.remove();
  if (tell) call('unconsume', { id }).catch(() => {});
  if (x.source === 'phonecam') { if (phoneCamId === id) { st.phoneCam = null; phoneCamId = ''; syncComposer(); } return; }
  const p = peerOf(x.peer);
  if (!p) return;
  if (x.source === 'cam') p.cam = null;
  else if (x.source === 'screen') p.screen = null;
}

// ---------- 摄像头按需订阅 ----------
let visible = new Map(); // 界面上正显示着的人：peer id -> 要哪一层（0 最小）
const leaving = new Map(); // 不显示了的：consumer id -> 退订的定时器（先留几秒，翻回来不用重新订阅）
function setSpatial(id, item, spatial) { if (item.spatial !== spatial) { item.spatial = spatial; call('layers', { id, spatial }).catch(() => {}); } }
function syncCams() {
  if (!recvT) return;
  const have = new Map();
  for (const [id, x] of consumers) if (x.source === 'cam') have.set(x.peer, id);
  for (const p of st.peers) {
    const id = have.get(p.id), spatial = visible.get(p.id);
    if (spatial !== undefined && p.hasCam) {
      if (id) { clearTimeout(leaving.get(id)); leaving.delete(id); setSpatial(id, consumers.get(id), spatial); }
      else subscribe(p, 'cam');
    } else if (id && !leaving.has(id)) {
      leaving.set(id, setTimeout(() => { leaving.delete(id); dropConsumer(id, true); }, 4000));
    }
  }
}
/** 界面告诉这里：现在显示着哪些人的格子、各要多大的画面 */
export function setVisible(map) { visible = map; syncCams(); }

function onEvent(m) {
  if (m.ev === 'joined') { if (!peerOf(m.peer.id)) addPeer(m.peer); }
  else if (m.ev === 'left') {
    for (const [id, x] of consumers) if (x.peer === m.peer) dropConsumer(id);
    const i = st.peers.findIndex((x) => x.id === m.peer);
    if (i >= 0) st.peers.splice(i, 1);
    if (st.lastSpeaker === m.peer) st.lastSpeaker = '';
  } else if (m.ev === 'produce') { const p = peerOf(m.peer); if (p) onProduce(p, m.producer); }
  else if (m.ev === 'unproduce') { const p = peerOf(m.peer); if (p) offProduce(p, m.id); }
  else if (m.ev === 'consumer-closed') { if (ownCons && ownCons.id === m.id) { try { ownCons.close(); } catch (e) {} ownCons = null; st.ownScreen = null; } else dropConsumer(m.id); }
  else if (m.ev === 'pause') { const p = peerOf(m.peer); if (p && p.prods.mic === m.id) p.micPaused = !!m.paused; else if (p && p.prods.cam === m.id) p.camPaused = !!m.paused; }
  else if (m.ev === 'speaker') {
    st.speaker = m.peer || '';
    const p = peerOf(m.peer);
    if (p) { p.spoke = Date.now(); st.lastSpeaker = p.id; }
  } else if (m.ev === 'host') {
    st.host = m.peer;
    for (const p of st.peers) { p.host = p.id === m.peer; if (p.host) p.cohost = false; }
    if (m.peer === st.me) st.cohost = false;
    else if (!st.cohost) st.waiting = [];
  } else if (m.ev === 'cohost') {
    if (m.peer === st.me) { st.cohost = !!m.on; if (!m.on) st.waiting = []; st.tip = m.on ? '主持人把你设成了联席主持人' : ''; }
    else { const p = peerOf(m.peer); if (p) p.cohost = !!m.on; }
  } else if (m.ev === 'screen-ctl') { const p = peerOf(m.peer); if (p) p.ctl = m.device || ''; }
  else if (m.ev === 'settings') st.settings = m.settings;
  else if (m.ev === 'waiting') st.waiting = m.list || [];
  else if (m.ev === 'hand') { if (m.peer === st.me) st.hand = !!m.on; else { const p = peerOf(m.peer); if (p) p.hand = !!m.on; } }
  else if (m.ev === 'chat') {
    st.chat.push({ from: m.from, name: m.name, text: m.text, t: m.t, me: m.from === st.me });
    if (st.chat.length > 300) st.chat.splice(0, st.chat.length - 300);
    if (!st.chatOpen && m.from !== st.me) st.unread++;
  } else if (m.ev === 'comp-cam') {
    st.compCam = m.cam || '';
  } else if (m.ev === 'force-mute') {
    if (producers.mic && st.mic) { producers.mic.pause(); st.mic = false; st.tip = '主持人把你静音了'; }
  } else if (m.ev === 'companion') {
    st.viaClient = !!m.on;
    st.shareCtl = false;
    st.scene = []; st.compCam = '';
    st.compScreen = m.on ? m.screen || '' : '';
    if (!composer) st.layerOk = !!m.on && !!m.layers;
    if (!m.on) previewOwn(false);
    if (m.on) st.tip = '';
    else if (m.refused) st.tip = m.reason || '那台电脑上没有允许共享';
    else if (m.reason && m.reason !== '已停止共享') st.tip = '客户端的共享停了：' + m.reason;
  } else if (m.ev === 'phone') onPhone(m);
  else if (m.ev === 'phone-took') {
    // 手机接上了摄像头 / 麦克风：电脑上自己开着的那一路服务器已经关了，这边把本地的轨道也收掉
    const p = producers[m.source], t = local[m.source];
    delete producers[m.source]; delete local[m.source];
    try { p && p.close(); } catch (e) {}
    try { t && t.stop(); } catch (e) {}
    if (m.source === 'cam') st.cam = null; else if (m.source === 'mic') st.mic = false;
  } else if (m.ev === 'record') {
    const was = st.rec.on;
    st.rec = { on: !!m.on, since: m.since || 0, by: m.by || '' };
    if (m.on && !was) st.tip = `${m.by || '主持人'}开始录制了：屏幕共享和所有人的声音会被录下来`;
    else if (!m.on && was) st.tip = '录制已停止' + (m.reason ? `（${m.reason}）` : '') + '，发起会议的账号会后可以在“我的录像”里看';
  } else if (m.ev === 'admitted') { if (st.phase === 'waiting') enter(m.data).catch((e) => { st.phase = 'lobby'; st.err = e.message; }); }
  else if (m.ev === 'closed') {
    if (st.phase === 'waiting') { st.phase = 'ended'; st.ended = m.reason || '会议结束了'; quitting = true; }
    else finish(m.reason || '会议结束了');
  }
}

// 拿到进房间的应答之后：建通道，把房间里已有的人和他们在发的东西接上
async function enter(r) {
  key = r.key || '';
  device = new Device();
  await device.load({ routerRtpCapabilities: r.caps });
  sendT = transportOf(await call('transport', { dir: 'send' }), 'send');
  recvT = transportOf(await call('transport', { dir: 'recv' }), 'recv');
  if (!st.name) st.name = r.name || '';
  Object.assign(st, { me: r.me, title: r.title, host: r.host, cohost: !!r.cohost, speaker: r.speaker || '', settings: r.settings || st.settings, rec: r.rec || { on: false }, canRecord: !!r.canRecord, phase: 'room', peers: [], waiting: [], reconnecting: false });
  for (const p of r.peers) addPeer(p);
  log('join', { n: r.peers.length + 1 });
  syncPhoneCam();
  // 人多、或者主持人设了入会静音：不自动开麦
  if (want && want.mic && !r.quiet) toggleMic();
  else if (want && want.mic) st.tip = '人比较多，进来时没有开麦克风，要说话时再打开';
  if (want && want.cam) toggleCam();
  want = null;
}

export async function join(name, pass, opts) {
  if (st.busy) return;
  st.err = ''; st.busy = true; quitting = false;
  try {
    name = String(name || '').trim();
    if (name) { st.name = name; lsPut('sd_meet_name', name); }
    want = opts || null;
    const r = await call('join', { room: st.room, name, pass, token: lsGet('sd_token') });
    if (r.waiting) { st.phase = 'waiting'; st.title = r.title; return; }
    await enter(r);
  } catch (e) {
    st.err = e.message;
    // 进到一半失败：断开重来，服务器那边跟着清干净
    if (ws) { quitting = true; try { ws.close(); } catch (x) {} }
  } finally { st.busy = false; }
}

// ---------- 断线重连 ----------
// 信令断了：通道和订阅都作废（服务器那边已经当这个人走了），自己开着的麦克风、摄像头、共享留着，
// 凭上次进来拿到的凭据重新进（不用再输密码、不用再等候），进来后把它们重新发出去
function dropRemote() {
  for (const id of [...consumers.keys()]) dropConsumer(id);
  for (const t of leaving.values()) clearTimeout(t);
  leaving.clear(); pending.clear();
  for (const k of Object.keys(producers)) { try { producers[k].close(); } catch (e) {} delete producers[k]; }
  try { sendT && sendT.close(); } catch (e) {}
  try { recvT && recvT.close(); } catch (e) {}
  sendT = recvT = device = null;
  ownCons = null; st.ownScreen = null;
}
async function reconnect() {
  if (st.reconnecting) return;
  st.reconnecting = true;
  const micOn = st.mic;
  dropRemote();
  st.peers = []; st.speaker = ''; st.waiting = []; st.viaClient = false;
  // 手机那头服务器先挂着，这边回来后它会重新推（届时收到 phone）
  if (st.phone) st.phone = { lost: true };
  st.phoneQr = null;
  log('reconnect', {}, 'warn');
  for (const wait of [500, 1000, 2000, 3000, 5000, 5000, 5000, 8000, 8000]) {
    await new Promise((r) => setTimeout(r, wait));
    if (quitting || st.phase !== 'room') return;
    try {
      const r = await call('join', { room: st.room, name: st.name, rejoin: key, token: lsGet('sd_token') });
      if (r.waiting) throw new Error('要重新等候');
      want = null;
      await enter(r);
      // 之前开着的重新发
      for (const source of Object.keys(local)) {
        if (local[source].readyState !== 'live') { delete local[source]; continue; }
        await publish(source, local[source]).catch(() => {});
      }
      if (producers.mic && !micOn) { producers.mic.pause(); await call('pause', { id: producers.mic.id }).catch(() => {}); }
      if (st.hand) act('hand', { on: true });
      log('reconnected', {});
      return;
    } catch (e) {
      // 会议没了、凭据过期后要密码：不用再试
      if (/没有这个会议|要密码|密码不对|锁定|人满了|要重新等候/.test(e.message)) { st.reconnecting = false; return finish(/没有这个会议/.test(e.message) ? '会议已经结束了' : '和服务器的连接断了'); }
    }
  }
  st.reconnecting = false;
  finish('和服务器的连接断了');
}

// ---------- 自己发的 ----------
const mediaErr = (e, what) => {
  const n = e && e.name;
  if (n === 'NotAllowedError' || n === 'SecurityError') return `浏览器没有允许使用${what}（在地址栏左边的权限里打开）`;
  if (n === 'NotFoundError' || n === 'OverconstrainedError') return `没找到${what}`;
  if (n === 'NotReadableError') return `${what}被别的程序占着`;
  if (!navigator.mediaDevices) return '这个浏览器（或者不是 https 打开的）用不了摄像头和麦克风';
  return `${what}打不开：${(e && e.message) || e}`;
};
const ENC = {
  mic: { codecOptions: { opusStereo: false, opusDtx: true } },
  // 三层：小窗只收最低那层，放大了再收高的（服务器按每个接收者要的层转发）
  cam: { encodings: [{ scaleResolutionDownBy: 4, maxBitrate: 150_000 }, { scaleResolutionDownBy: 2, maxBitrate: 500_000 }, { scaleResolutionDownBy: 1, maxBitrate: 1_500_000 }], codecOptions: { videoGoogleStartBitrate: 600 } },
  screen: { encodings: [{ maxBitrate: 3_000_000 }], codecOptions: { videoGoogleStartBitrate: 1500 } },
  'screen-audio': { codecOptions: { opusStereo: true } },
};
// 轨道自己管（stopTracks: false）：断线重连时还要拿它重新发
async function publish(source, track) {
  producers[source] = await sendT.produce({ track, stopTracks: false, ...ENC[source], appData: { source } });
  local[source] = track;
  return producers[source];
}
async function unpublish(source) {
  const p = producers[source], t = local[source];
  delete producers[source]; delete local[source];
  try { t && t.stop(); } catch (e) {}
  if (!p) return;
  try { p.close(); } catch (e) {}
  await call('unproduce', { id: p.id }).catch(() => {});
}

export async function toggleMic() {
  if (st.micBusy || st.reconnecting) return;
  st.micBusy = true;
  try {
    // 用的是手机的麦克风：静音 / 解除静音的是手机那一路
    if (st.phone && st.phone.mic) { const x = st.phone.mic; await call('pause', x.paused ? { id: x.id, on: false } : { id: x.id }); return; }
    const p = producers.mic;
    if (!p) {
      const s = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true } });
      const track = s.getAudioTracks()[0];
      try { await publish('mic', track); } catch (e) { track.stop(); throw e; }
      st.mic = true;
      if (/麦克风/.test(st.tip)) st.tip = '';
    } else if (st.mic) { p.pause(); await call('pause', { id: p.id }); st.mic = false; }
    else { await call('pause', { id: p.id, on: false }); p.resume(); st.mic = true; if (/静音/.test(st.tip)) st.tip = ''; }
  } catch (e) { st.tip = e && e.name && e.name !== 'Error' ? mediaErr(e, '麦克风') : e.message; log('mic-fail', { name: e && e.name }, 'warn'); }
  finally { st.micBusy = false; }
}

export async function toggleCam() {
  if (st.camBusy || st.reconnecting) return;
  st.camBusy = true;
  try {
    // 用的是手机的摄像头：关掉的是手机那一路（手机上能再打开）
    if (st.phone && st.phone.cam) { await call('phone-off', { source: 'cam' }); return; }
    if (producers.cam) { await unpublish('cam'); st.cam = null; syncComposer(); return; }
    const s = await navigator.mediaDevices.getUserMedia({ video: { width: { ideal: 1280 }, height: { ideal: 720 }, frameRate: { ideal: 30 } } });
    const track = s.getVideoTracks()[0];
    try { await publish('cam', track); } catch (e) { track.stop(); throw e; }
    track.addEventListener('ended', () => { if (local.cam === track) toggleCam(); });
    st.cam = markRaw(s);
    syncComposer();
    if (/摄像头/.test(st.tip)) st.tip = '';
  } catch (e) { st.tip = e && e.name && e.name !== 'Error' ? mediaErr(e, '摄像头') : e.message; log('cam-fail', { name: e && e.name }, 'warn'); }
  finally { st.camBusy = false; }
}

export const canShare = () => !!(navigator.mediaDevices && navigator.mediaDevices.getDisplayMedia);
export async function toggleScreen() {
  if (st.screenBusy || st.reconnecting) return;
  if (st.viaClient) { act('companion-stop'); return; }
  st.screenBusy = true;
  try {
    if (producers.screen) { await unpublish('screen'); await unpublish('screen-audio'); stopComposer(); st.screen = null; return; }
    if (st.peers.some((p) => p.screen)) { st.tip = '已经有人在共享屏幕，等对方停了再共享'; return; }
    const s = await navigator.mediaDevices.getDisplayMedia({ video: { frameRate: { ideal: 15, max: 30 } }, audio: true });
    const raw = s.getVideoTracks()[0];
    // 能在本地合成图层的浏览器：发出去的是合成线程的输出（没有图层时就是原样的屏幕）
    let track = raw;
    if (canCompose()) { try { track = startComposer(raw); } catch (e) { stopComposer(true); track = raw; log('compose-fail', { msg: String(e && e.message) }, 'warn'); } }
    // 屏幕多是文字：宁可掉帧也要清楚
    try { track.contentHint = 'detail'; } catch (e) {}
    try { await publish('screen', track); } catch (e) { stopComposer(); s.getTracks().forEach((t) => t.stop()); throw e; }
    const at = s.getAudioTracks()[0];
    if (at) await publish('screen-audio', at).catch(() => { at.stop(); });
    // 在浏览器自己的“停止共享”条上点了停
    raw.addEventListener('ended', () => { if (local.screen === track) toggleScreen(); });
    // 自己这边预览的也是合成后的画面：看到的就是别人看到的
    st.screen = markRaw(composer ? new MediaStream([track]) : s);
    st.layerOk = !!composer;
  } catch (e) {
    // 选屏幕的弹窗里点了取消：不算错
    if (!(e && e.name === 'NotAllowedError')) st.tip = e && e.name && e.name !== 'Error' ? mediaErr(e, '屏幕') : e.message;
    log('screen-fail', { name: e && e.name }, 'warn');
  } finally { st.screenBusy = false; }
}

// ---------- 图层 ----------
// 共享屏幕的人把自己的摄像头、图片摆在共享画面上。合成在自己这一头做：屏幕、摄像头、图片在独立线程里画成一张图
// （compose.worker.js），当作“屏幕”那一路发出去，别人收到的就是合好的画面。图片不出本机，服务器不知道有图层这回事。
// 位置和宽度是相对共享画面的比例
let composer = null; // { worker, raw, camSrc, camClone }
const canCompose = () => typeof window.MediaStreamTrackProcessor === 'function' && typeof window.MediaStreamTrackGenerator === 'function' && typeof Worker === 'function';
function startComposer(raw) {
  const proc = new window.MediaStreamTrackProcessor({ track: raw });
  const gen = new window.MediaStreamTrackGenerator({ kind: 'video' });
  const worker = new Worker(new URL('./compose.worker.js', import.meta.url), { type: 'module' });
  worker.onerror = (e) => log('compose-error', { msg: String(e && e.message) }, 'warn');
  worker.postMessage({ type: 'init', screen: proc.readable, out: gen.writable }, [proc.readable, gen.writable]);
  composer = { worker, raw, camSrc: null, camClone: null };
  return gen;
}
function stopComposer(keepRaw) {
  st.layerOk = false; st.scene = [];
  const c = composer;
  if (!c) return;
  composer = null;
  try { c.worker.terminate(); } catch (e) {}
  try { c.camClone && c.camClone.stop(); } catch (e) {}
  if (!keepRaw) { try { c.raw.stop(); } catch (e) {} }
}
// 把当前的摆法（和要不要摄像头）告诉合成线程；用客户端共享时告诉客户端
let compTimer = null, compAt = 0;
function sendCompLayers() {
  compTimer = null; compAt = Date.now();
  if (!st.viaClient) return;
  call('comp-layers', { layers: st.scene.map(({ id, kind, x, y, w, round, img }) => ({ id, kind, x, y, w, round: !!round, img })) }).catch((e) => { st.tip = e.message; });
}
function syncComposer() {
  // 拖动时摆法连着变：最多每 50 毫秒发一次，最后一次一定发出去
  if (st.viaClient) { if (!compTimer) compTimer = setTimeout(sendCompLayers, Math.max(0, 50 - (Date.now() - compAt))); return; }
  const c = composer;
  if (!c) return;
  // 摄像头小窗用自己正在发的摄像头：电脑上的，或者扫码连着的手机推的那一路（电脑这边订着它的画面）
  const phoneTrack = st.phoneCam && st.phoneCam.getVideoTracks()[0];
  const camSrc = local.cam && local.cam.readyState === 'live' ? local.cam : phoneTrack && phoneTrack.readyState === 'live' ? phoneTrack : null;
  const want = st.scene.some((l) => l.kind === 'cam') ? camSrc : null;
  if (want !== c.camSrc) {
    try { c.camClone && c.camClone.stop(); } catch (e) {}
    c.camSrc = want; c.camClone = null;
    if (want) {
      // 用一份复制的轨道喂合成线程：发给别人的摄像头那一路不受影响
      c.camClone = want.clone();
      const p = new window.MediaStreamTrackProcessor({ track: c.camClone });
      c.worker.postMessage({ type: 'cam', readable: p.readable }, [p.readable]);
    } else c.worker.postMessage({ type: 'cam', readable: null });
  }
  c.worker.postMessage({ type: 'scene', layers: st.scene.map(({ id, kind, x, y, w, round, img }) => ({ id, kind, x, y, w, round: !!round, img })) });
}
const lid = () => Math.random().toString(36).slice(2, 10);
/** 把自己的摄像头挂在共享画面上（只能一层；摄像头没开时画面上先不出现） */
export function addCamLayer() {
  if (!(composer || st.viaClient) || st.scene.some((l) => l.kind === 'cam') || st.scene.length >= 8) return;
  st.scene.push({ id: lid(), kind: 'cam', x: 0.78, y: 0.7, w: 0.2, round: false });
  syncComposer();
}
/** 放一张图片到共享画面上（图片只在本机，画进发出去的画面里） */
export async function addImgLayer(file) {
  if (!file || !(composer || st.viaClient)) return;
  if (st.scene.length >= 8) { st.tip = '图层最多 8 个，先去掉几个'; return; }
  if (st.viaClient) return addClientImg(file);
  try {
    let bmp = await createImageBitmap(file);
    // 太大的先缩一下：画面最多也就几千像素宽
    const side = Math.max(bmp.width, bmp.height);
    if (side > 2560) { const k = 2560 / side; const b = await createImageBitmap(bmp, { resizeWidth: Math.round(bmp.width * k), resizeHeight: Math.round(bmp.height * k), resizeQuality: 'high' }); bmp.close(); bmp = b; }
    if (!composer) { bmp.close(); return; }
    const img = lid(), ar = bmp.width / bmp.height;
    composer.worker.postMessage({ type: 'img', id: img, bitmap: bmp }, [bmp]);
    st.scene.push({ id: lid(), kind: 'img', img, ar, x: 0.04, y: 0.06, w: 0.22 });
    syncComposer();
  } catch (e) { st.tip = '这个文件不是能显示的图片'; }
}
// 用客户端共享时图片要交给那台电脑：压成 PNG（有透明的）或 JPEG，经服务器转过去（一条消息最多两百来 KB）
const IMG_MAX = 170 * 1024;
async function encodeForClient(bmp) {
  let side = Math.min(1600, Math.max(bmp.width, bmp.height));
  const cv = document.createElement('canvas');
  const x = cv.getContext('2d', { willReadFrequently: true });
  let alpha = null;
  for (let i = 0; i < 8; i++) {
    const k = side / Math.max(bmp.width, bmp.height);
    cv.width = Math.max(1, Math.round(bmp.width * k)); cv.height = Math.max(1, Math.round(bmp.height * k));
    x.clearRect(0, 0, cv.width, cv.height);
    x.drawImage(bmp, 0, 0, cv.width, cv.height);
    if (alpha === null) { const d = x.getImageData(0, 0, cv.width, cv.height).data; alpha = false; for (let j = 3; j < d.length; j += 4) if (d[j] < 255) { alpha = true; break; } }
    const blob = await new Promise((r) => cv.toBlob(r, alpha ? 'image/png' : 'image/jpeg', 0.9));
    if (blob && blob.size <= IMG_MAX) {
      const b = new Uint8Array(await blob.arrayBuffer());
      let bin = '';
      for (let j = 0; j < b.length; j += 0x8000) bin += String.fromCharCode.apply(null, b.subarray(j, j + 0x8000));
      return { data: btoa(bin), ar: cv.width / cv.height };
    }
    side = Math.round(side * 0.75);
  }
  throw new Error('图片压不到能传的大小');
}
async function addClientImg(file) {
  let bmp = null;
  try { bmp = await createImageBitmap(file); } catch (e) { st.tip = '这个文件不是能显示的图片'; return; }
  try {
    const { data, ar } = await encodeForClient(bmp);
    if (!st.viaClient) return;
    const img = lid();
    await call('comp-img', { id: img, data });
    st.scene.push({ id: lid(), kind: 'img', img, ar, x: 0.04, y: 0.06, w: 0.22 });
    syncComposer();
  } catch (e) { st.tip = e.message || '图片传不过去'; } finally { bmp.close(); }
}
// 用客户端共享时，摆图层期间自己也看那台电脑推出来的屏幕：看到的就是别人看到的（图层是那台电脑上真的显示着的）
let ownCons = null;
export async function previewOwn(on) {
  if (!on || !st.viaClient || !st.compScreen || !recvT) {
    const c = ownCons; ownCons = null; st.ownScreen = null;
    if (c) { try { c.close(); } catch (e) {} call('unconsume', { id: c.id }).catch(() => {}); }
    return;
  }
  if (ownCons) return;
  try {
    const r = await call('consume', { producer: st.compScreen, caps: device.rtpCapabilities });
    const c = await recvT.consume({ id: r.id, producerId: r.producer, kind: r.kind, rtpParameters: r.rtpParameters });
    if (!st.viaClient) { try { c.close(); } catch (e) {} call('unconsume', { id: c.id }).catch(() => {}); return; }
    ownCons = c;
    st.ownScreen = markRaw(new MediaStream([c.track]));
    await call('resume', { id: c.id });
  } catch (e) { log('own-preview-fail', { msg: e.message }, 'warn'); }
}
/** 拖动、缩放、换形状 */
export function setLayer(id, patch) {
  const l = st.scene.find((x) => x.id === id);
  if (!l) return;
  Object.assign(l, patch);
  syncComposer();
}
export function delLayer(id) { st.scene = st.scene.filter((x) => x.id !== id); syncComposer(); }
/** 点到的那一层放到最上面 */
export function topLayer(id) {
  const i = st.scene.findIndex((x) => x.id === id);
  if (i < 0 || i === st.scene.length - 1) return;
  st.scene.push(st.scene.splice(i, 1)[0]);
  syncComposer();
}

// ---------- 用客户端共享屏幕 ----------
// 自己账号名下在线的客户端可以替自己把那台电脑的屏幕（带系统声音）推进会议：文字比浏览器共享清楚。
// 这边只是叫一声，推不推要那台电脑前的人在弹窗上点允许
export async function loadShareDevices() {
  if (!st.logged) { st.shareDevices = []; return []; }
  try { st.shareDevices = (await call('share-devices')).list || []; } catch (e) { st.shareDevices = []; }
  return st.shareDevices;
}
export async function shareVia(d) {
  if (st.peers.some((p) => p.screen) || st.screen) { st.tip = '已经有人在共享屏幕，等对方停了再共享'; return; }
  try {
    await call('share-via', { device: d.id });
    st.tip = `已经通知“${d.name}”，在那台电脑上点“允许”后开始共享`;
    // 那边没人点：过了时限把提示收掉
    setTimeout(() => { if (/点“允许”后开始共享/.test(st.tip)) st.tip = '那台电脑上没有人点允许，共享没有开始'; }, 75000);
  } catch (e) { st.tip = e.message; }
}

export async function setShareControl(on) {
  try { await call('share-control', { on }); st.shareCtl = on; } catch (e) { st.tip = e.message; }
}
// 请求控制别人用客户端共享的那台电脑：开远控页，进去直接发“请求连接”，由坐在那台电脑前的人点接受（规范 3.5）。
// 参数的带法和控制台开远控页一样（sig.js 的 openRemote）：放进 localStorage，地址 # 后面带它的钥匙
export function requestControl(p) {
  if (!p.ctl) return;
  if (!st.logged) { st.tip = '要先登录账号，才能请求控制别人的电脑'; return; }
  const key = 'sd_launch_' + Math.random().toString(36).slice(2, 12);
  const obj = { sd: 'launch', device: p.ctl, name: p.name + ' 共享的电脑', mode: 'office', pass: '', view: false, ask: true, tab: 'new' };
  try { localStorage.setItem(key, JSON.stringify({ at: Date.now(), p: obj })); } catch (e) {}
  let w = null;
  try { w = window.open(new URL('../remote.html?go=1', location.href).href + '#l=' + key + '&t=new', '_blank'); } catch (e) {}
  if (w) { try { w.name = JSON.stringify(obj); } catch (e) {} log('ask-control', {}); }
  else st.tip = '浏览器拦住了新窗口，允许弹出窗口后再试';
}

// ---------- 手机当摄像头 / 麦克风 ----------
// 电脑上显示一个二维码，手机扫了打开 phone.html，用手机的摄像头、麦克风以自己的名义推进会议（服务器 phone-* 那几条）。
// 二维码里的手机码一次性、5 分钟内有效；地址在 # 后面，不经服务器日志
let phoneCamId = '', phoneLostTimer = null;
const isIp = (h) => /^\d+\.\d+\.\d+\.\d+$/.test(h) || h.indexOf(':') >= 0;
export async function showPhoneQr() {
  try {
    const r = await call('phone-token');
    const u = new URL('phone.html', location.href);
    u.search = ''; u.hash = r.token;
    let warn = '';
    // 手机浏览器只在 https 下让网页用摄像头；本机地址手机连不到
    if (/^(localhost|127\.|\[?::1)/.test(u.hostname) || /\.localhost$/.test(u.hostname)) warn = '这个页面是用本机地址打开的，手机连不到。用电脑的局域网地址或域名打开会议，再扫码';
    else if (u.protocol === 'http:' && !isIp(u.hostname)) u.protocol = 'https:';
    else if (u.protocol === 'http:') warn = '这是 http 的 IP 地址：手机浏览器只在 https 下给网页用摄像头和麦克风，扫了多半用不了';
    st.phoneQr = { url: u.href, until: Date.now() + r.ttl * 1000, warn };
    log('phone-qr', { warn: !!warn });
  } catch (e) { st.tip = e.message; }
}
export const hidePhoneQr = () => { st.phoneQr = null; };
export const phoneOff = (source) => act('phone-off', source ? { source } : {});
function onPhone(m) {
  clearTimeout(phoneLostTimer);
  if (m.on) {
    const first = !st.phone || st.phone.lost;
    st.phone = { cam: m.cam, mic: m.mic, bg: !!m.bg, facing: m.facing || '', label: m.label || '' };
    if (first) { st.phoneQr = null; log('phone-on', {}); }
    if (/手机/.test(st.tip)) st.tip = '';
    syncPhoneCam();
    return;
  }
  st.phone = m.back ? { lost: true } : null;
  syncPhoneCam();
  if (m.back) {
    st.tip = '手机断开了（锁屏、切到别的应用或者网络变了），回到那个页面会自动接上';
    phoneLostTimer = setTimeout(() => { if (st.phone && st.phone.lost) { st.phone = null; st.tip = '手机没有连回来，要用的话重新扫码'; } }, 95000);
  } else if (/在手机上结束/.test(m.reason || '')) st.tip = '手机那边结束了';
  else if (m.reason && !/电脑上断开了手机|离开了会议/.test(m.reason)) st.tip = '手机：' + m.reason;
  log('phone-off', { back: !!m.back });
}
// 自己这边看手机的画面：订阅自己名下手机推的那一路摄像头（服务器只放行这一种“订自己”）
async function syncPhoneCam() {
  const want = st.phone && st.phone.cam ? st.phone.cam.id : '';
  const cur = phoneCamId && consumers.get(phoneCamId);
  if (cur && cur.c.producerId === want) return;
  if (cur) dropConsumer(phoneCamId, true);
  if (!want || !recvT || pending.has('phonecam')) return;
  pending.add('phonecam');
  try {
    const r = await call('consume', { producer: want, caps: device.rtpCapabilities });
    const c = await recvT.consume({ id: r.id, producerId: r.producer, kind: r.kind, rtpParameters: r.rtpParameters });
    consumers.set(c.id, { c, peer: st.me, source: 'phonecam', el: null });
    phoneCamId = c.id;
    st.phoneCam = markRaw(new MediaStream([c.track]));
    syncComposer();
    await call('resume', { id: c.id });
    setLayer(c.id, consumers.get(c.id), 1);
  } catch (e) { log('phonecam-fail', { msg: e.message }, 'warn'); }
  finally { pending.delete('phonecam'); if (st.phone && st.phone.cam && st.phone.cam.id !== (consumers.get(phoneCamId) || { c: {} }).c.producerId) syncPhoneCam(); }
}

// ---------- 我的会议：个人会议号、预约 ----------
const token = () => lsGet('sd_token');
export async function loadMine() {
  if (!st.logged) return;
  try { st.mine = await call('my-meetings', { token: token() }); } catch (e) { st.mine = null; if (/登录/.test(e.message)) st.logged = false; }
}
export async function saveMeeting(m) {
  st.err = '';
  try { await call('meeting-save', { token: token(), ...m }); await loadMine(); return true; } catch (e) { st.err = e.message; return false; }
}
export async function delMeeting(id) {
  try { await call('meeting-del', { token: token(), id }); } catch (e) { st.err = e.message; }
  await loadMine();
}

// ---------- 录制（只有主持人能开停）和我的录像 ----------
export async function toggleRecord() {
  if (st.recBusy) return;
  st.recBusy = true;
  try { st.rec = await call('record', { on: !st.rec.on }); } catch (e) { st.tip = e.message; } finally { st.recBusy = false; }
}
export async function loadRecordings() {
  if (!st.logged) return;
  try { st.recs = await call('my-recordings', { token: token() }); } catch (e) { st.recs = null; if (/登录/.test(e.message)) st.logged = false; }
}
// 这几个出错时把原因放在 st.err，返回 null
const recAct = async (type, args) => { st.err = ''; try { const r = await call(type, { token: token(), ...args }); await loadRecordings(); return r || true; } catch (e) { st.err = e.message; return null; } };
export const setRecordingKeep = (id, keepDays) => recAct('recording-set', { id, keepDays });
export const delRecording = (id) => recAct('recording-del', { id });
export const retryRecording = (id) => recAct('recording-retry', { id });
export const shareRecording = (id, on, days) => recAct('recording-share', { id, on, days });
/** 自己播放：一个几小时内有效的地址（绝对地址） */
export async function recordingUrl(id) {
  st.err = '';
  try { const r = await call('recording-url', { token: token(), id }); return new URL('../' + r.path, location.href).href; } catch (e) { st.err = e.message; return ''; }
}
export const shareLink = (tok) => new URL('../r/' + tok, location.href).href;

// ---------- 举手、聊天、主持人的操作 ----------
export const toggleHand = () => act('hand', { on: !st.hand });
export const lowerHand = (id) => act('hand', { peer: id, on: false });
export function sendChat(text) { text = String(text || '').trim(); return text ? call('chat', { text }).then(() => true, (e) => { st.tip = e.message; return false; }) : Promise.resolve(false); }
export function openChat(on) { st.chatOpen = on; if (on) st.unread = 0; }
export const kick = (id) => act('kick', { peer: id });
export const mutePeer = (id) => act('mute', { peer: id });
export const setCohost = (id, on) => act('cohost', { peer: id, on });
export const giveHost = (id) => act('host-give', { peer: id });
export const muteAll = () => act('mute', { all: true });
export const setSetting = (k, v) => act('set', { [k]: v });
export const admit = (id) => act('admit', id ? { peer: id } : { all: true });
export const deny = (id) => act('deny', { peer: id });
export function endAll() { quitting = true; if (ws && ws.readyState === 1) ws.send(JSON.stringify({ type: 'end' })); }

function finish(reason) {
  if (st.phase !== 'room') return;
  quitting = true;
  dropRemote();
  for (const k of Object.keys(local)) { try { local[k].stop(); } catch (e) {} delete local[k]; }
  stopComposer();
  Object.assign(st, { peers: [], waiting: [], chat: [], unread: 0, chatOpen: false, hand: false, mic: false, cam: null, screen: null, viaClient: false, shareCtl: false, shareDevices: [], compScreen: '', compCam: '', ownScreen: null, scene: [], layerOk: false, phone: null, phoneCam: null, phoneQr: null, rec: { on: false }, cohost: false, speaker: '', lastSpeaker: '', tip: '', reconnecting: false });
  st.phase = 'ended'; st.ended = reason;
  log('end', { reason });
  if (ws) { try { ws.close(); } catch (e) {} }
}
export function leave() {
  quitting = true;
  if (ws && ws.readyState === 1) { try { ws.send(JSON.stringify({ type: 'leave' })); } catch (e) {} }
  if (st.phase === 'waiting') { st.phase = 'lobby'; if (ws) { try { ws.close(); } catch (e) {} } return; }
  finish('你离开了会议');
}
