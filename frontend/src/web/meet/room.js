// 会议的连接和媒体（server/meet.js 的另一头）：信令走 /meet 的 WebSocket，音视频经服务器转发（mediasoup）。
// 页面只管显示：这里维护一份响应式状态 st，界面照着画。不记录任何音视频内容、聊天内容。
//
// 同一份页面跑在两个地方：
//   网页（/console/meet.html）：只参会——麦克风、摄像头、聊天，不能共享屏幕，也不能发起会议；
//   客户端的会议窗口（客户端自带的本地页面，window.__SD_EMBED.meet）：能发起会议、共享这台电脑的屏幕或几个应用，
//   共享由客户端本机采集推流（native/src/meet.rs），页面经本机命令（__TAURI__）选屏幕 / 应用、开始、停止。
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

// 在客户端的会议窗口里：服务器地址、登录令牌由客户端在页面加载前给（不放地址里）
// 会议的媒体设备。mediasoup-client 靠浏览器标识认浏览器；客户端内置的网页视图（macOS 的 WKWebView、
// Windows 的 WebView2）标识不全会被当成“不支持”，这时按引擎直接指定：WebKit 用 Safari12，其余（Chromium）用 Chrome111
function newDevice() {
  try { return new Device(); } catch (e) {
    if (!e || e.name !== 'UnsupportedError') throw e;
    const webkit = /AppleWebKit/.test(navigator.userAgent) && !/Chrome|Chromium|Edg\//.test(navigator.userAgent);
    return new Device({ handlerName: webkit ? 'Safari12' : 'Chrome111' });
  }
}

export const EMB = window.__SD_EMBED && window.__SD_EMBED.meet ? window.__SD_EMBED : null;
const TAURI = () => window.__TAURI__;
export const inClient = !!EMB;
/** 能不能共享屏幕：只有客户端里能（网页端完全没有这个功能） */
export const canShare = !!(EMB && EMB.share && TAURI());
const token = () => (EMB ? EMB.token || '' : lsGet('sd_token'));
// 服务器上的页面地址（会议链接、录像、手机页）：网页里按自己的地址算，客户端里按服务器地址算
const BASE = EMB ? String(EMB.server || '').replace(/\/+$/, '') + '/console/' : location.href;
export const abs = (rel) => new URL(rel, BASE).href;

export const st = reactive({
  phase: 'home', // home 没带房间号 / lobby 进门前 / waiting 等主持人放行 / room 会议中 / ended 结束了
  room: '', title: '', needPass: false, count: 0, max: 0, start: 0,
  mine: null, // 我的会议：{ personal, list }（登录了才有）
  err: '', ended: '', busy: false,
  logged: !!token(),
  name: lsGet('sd_meet_name'),
  me: '', host: '', cohost: false, speaker: '', lastSpeaker: '',
  settings: { lock: false, waiting: false, allowUnmute: true, muteOnJoin: false },
  peers: [], // 别人：{ id, name, host, acct, hand, cam, hasCam, screen, mic, micPaused, spoke }（cam / screen 是 MediaStream）
  waiting: [], // 等着进来的人（只有主持人收得到）：{ id, name }
  chat: [], unread: 0, chatOpen: false, // 聊天：{ from, name, text | sticker, t, me }
  // 弹幕：聊天消息同时从画面上飘过（可以关）。{ id, name, text | sticker, lane, me }
  danmaku: [], danmakuOn: lsGet('sd_meet_dm') !== '0',
  hand: false,
  mic: false, micBusy: false, cam: null, camBusy: false, screenBusy: false,
  mics: [], cams: [], spks: [],
  micId: lsGet('sd_meet_mic'), camId: lsGet('sd_meet_cam'), spkId: lsGet('sd_meet_spk'),
  canSink: typeof HTMLMediaElement !== 'undefined' && typeof HTMLMediaElement.prototype.setSinkId === 'function',
  viaClient: false, // 正在用本机客户端共享屏幕（服务器确认推上来了）
  shareCtl: false, // 共享时：允许别人请求控制这台电脑
  targets: null, // 共享选择面板的内容：{ screens: [{id, name, primary, w, h}], apps: [{pid, name, icon, n}] }
  shareSel: null, // 这次共享的是什么：{ screen } 或 { apps: [pid], names: [...] }
  scene: [], // 共享时摆在画面上的图层：{ id, kind: 'cam' | 'img', x, y, w, round, matte, img, ar }（x / y / w 是相对共享画面的比例）
  layerOk: false, // 这次共享能不能摆图层
  layerMatte: false, // 客户端能不能给摄像头小窗去背景（人像分割，见 docs/compositor.md）
  compScreen: '', // 客户端推的屏幕那一路的编号（摆图层时自己预览用）
  compCam: '', // 客户端那边摄像头小窗的状态：ok / unsupported / denied / none / busy
  ownScreen: null, // 自己推出去的屏幕（MediaStream；只在摆图层时订阅，看到的就是别人看到的）
  // 已连接的多机位设备列表：[{ id, cam, mic, bg, facing, label, lost, stream }]；st.phone / st.phoneCam 始终指向当前主用机位
  phones: [],
  phone: null,
  phoneCam: null, // 当前主用机位摄像头的画面（MediaStream）
  phoneQr: null, // 正在显示的二维码：{ url, until, warn }
  reconnecting: false,
  tip: '',
  // 录制：rec 是会议里的状态 { on, since, by }；recLobby 进门前看到“正在录制”；canRecord 服务器能录（装了 FFmpeg）
  rec: { on: false }, recLobby: false, canRecord: false, recBusy: false,
  recs: null, // 我的录像：{ available, why, maxKeepDays, list }（登录了才有）
  wb: { mode: 'off', by: '', allowAll: true, items: [] }, // 白板与画面批注
  lasers: [], // 激光笔：{ by, name, x, y, at }
});

// ---------- 信令 ----------
let ws = null, opening = null, rid = 0, quitting = false;
const waits = new Map();
function conn() {
  if (ws && ws.readyState === 1) return Promise.resolve(ws);
  if (opening) return opening;
  opening = new Promise((ok, bad) => {
    const u = new URL('../meet', BASE);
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
/** 发起会议（只在客户端里有入口）：开好房间直接进 */
export async function create(title, pass, opts) {
  st.err = ''; st.busy = true;
  try {
    const r = await call('create', { token: token(), title, pass });
    st.room = r.room; st.title = r.title;
    st.busy = false;
    await join('', pass, opts);
    return r.room;
  } catch (e) { st.err = e.message; st.phase = 'home'; return ''; } finally { st.busy = false; }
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
      if (st.canSink && st.spkId) a.setSinkId(st.spkId).catch(() => {});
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
  if (x.source === 'phonecam') {
    for (const d of st.phones) if (d.consId === id) { d.consId = ''; d.stream = null; }
    if (phoneCamId === id) { st.phoneCam = null; phoneCamId = ''; }
    syncPhonePrimary();
    syncComposer();
    return;
  }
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
  else if (m.ev === 'consumer-closed') { if (ownCons && ownCons.id === m.id) { try { ownCons.close(); } catch (e) {} ownCons = null; st.ownScreen = null; } else if (ownAudio && ownAudio.c.id === m.id) roomCastOff(); else dropConsumer(m.id); }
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
    const msg = { from: m.from, name: m.name, text: m.text || '', sticker: m.sticker || '', t: m.t, me: m.from === st.me };
    st.chat.push(msg);
    if (st.chat.length > 300) st.chat.splice(0, st.chat.length - 300);
    if (!st.chatOpen && m.from !== st.me) st.unread++;
    shoot(msg);
  } else if (m.ev === 'comp-cam') {
    st.compCam = m.cam || '';
    // 本机原生摄像头不可用（例如 Mac mini 无内置摄像头或被占用），但会议里已有画面时自动无缝回退到当前会议摄像头流
    if (m.cam && m.cam !== 'ok') {
      const fallback = st.phoneCam || st.cam;
      const nativeLayer = st.scene.find((l) => l.kind === 'cam');
      if (fallback && nativeLayer) {
        const ext = st.phones.find((d) => !d.lost && d.stream === fallback);
        const img = nativeLayer.img || lid();
        Object.assign(nativeLayer, { kind: 'img', img, matte: false, srcType: ext ? 'multicam' : 'cam', camSrc: ext ? 'ext:' + ext.id : 'meet', extId: ext ? ext.id : '', name: ext ? (ext.label || '多机位') : '会议摄像头' });
        attachVideoStream(nativeLayer.id, fallback, false);
        syncComposer();
      }
    }
  } else if (m.ev === 'force-mute') {
    if (producers.mic && st.mic) { producers.mic.pause(); st.mic = false; st.tip = '主持人把你静音了'; }
  } else if (m.ev === 'companion') {
    st.viaClient = !!m.on;
    st.shareCtl = false;
    clearAllLayerSources();
    st.scene = []; st.compCam = '';
    st.compScreen = m.on ? m.screen || '' : '';
    st.layerOk = !!m.on && !!m.layers;
    st.layerMatte = st.layerOk && !!m.matte;
    st.screenBusy = false;
    if (!m.on) { previewOwn(false); roomCastOff(); st.shareSel = null; }
    else if (EMB && EMB.room) roomCastOn(m.audio);
    else previewOwn(true);
    if (m.on) st.tip = '';
    else if (m.reason && m.reason !== '已停止共享') st.tip = '共享停了：' + m.reason;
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
  } else if (m.ev === 'wb-state') {
    st.wb = m.wb || { mode: 'off', by: '', allowAll: true, items: [] };
  } else if (m.ev === 'wb-add') {
    if (m.item && !st.wb.items.some((x) => x.id === m.item.id)) {
      st.wb.items.push(m.item);
      if (st.wb.items.length > 400) st.wb.items.splice(0, st.wb.items.length - 400);
    }
  } else if (m.ev === 'wb-del') {
    st.wb.items = st.wb.items.filter((x) => x.id !== m.id);
  } else if (m.ev === 'wb-laser') {
    const now = Date.now();
    const list = st.lasers.filter((x) => x.by !== m.by && now - x.at < 1500);
    list.push({ by: m.by, name: m.name, x: m.x, y: m.y, at: now });
    st.lasers = list;
  } else if (m.ev === 'admitted') { if (st.phase === 'waiting') enter(m.data).catch((e) => { st.phase = 'lobby'; st.err = e.message; }); }
  else if (m.ev === 'closed') {
    if (st.phase === 'waiting') { st.phase = 'ended'; st.ended = m.reason || '会议结束了'; quitting = true; }
    else finish(m.reason || '会议结束了');
  }
}

// 拿到进房间的应答之后：建通道，把房间里已有的人和他们在发的东西接上
async function enter(r) {
  key = r.key || '';
  device = newDevice();
  await device.load({ routerRtpCapabilities: r.caps });
  sendT = transportOf(await call('transport', { dir: 'send' }), 'send');
  recvT = transportOf(await call('transport', { dir: 'recv' }), 'recv');
  if (!st.name) st.name = r.name || '';
  Object.assign(st, { me: r.me, title: r.title, host: r.host, cohost: !!r.cohost, speaker: r.speaker || '', settings: r.settings || st.settings, rec: r.rec || { on: false }, canRecord: !!r.canRecord, wb: r.wb || { mode: 'off', by: '', allowAll: true, items: [] }, lasers: [], phase: 'room', peers: [], waiting: [], reconnecting: false });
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
    // 会议大屏凭一次性邀请进（opts.invite，协议 10.10），名字由服务器按会议室名填
    const r = await call('join', { room: st.room, name, pass, token: token(), ...(opts && opts.invite ? { invite: opts.invite } : {}) });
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
  roomCastOff();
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
      const r = await call('join', { room: st.room, name: st.name, rejoin: key, token: token() });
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
  // 三层：小窗收低层、中格收中层、大画面收原画（服务器按每个接收者要的层转发）
  cam: { encodings: [{ scaleResolutionDownBy: 3, maxBitrate: 300_000 }, { scaleResolutionDownBy: 1.5, maxBitrate: 1_000_000 }, { scaleResolutionDownBy: 1, maxBitrate: 2_500_000 }], codecOptions: { videoGoogleStartBitrate: 1500 } },
  screen: { encodings: [{ maxBitrate: 6_000_000 }], codecOptions: { videoGoogleStartBitrate: 2500 } },
  'screen-audio': { codecOptions: { opusStereo: true } },
};
// 音视频设备枚举与热切换
let devBound = false;
export async function refreshDevices() {
  if (!navigator.mediaDevices || !navigator.mediaDevices.enumerateDevices) return;
  if (!devBound) {
    devBound = true;
    try { navigator.mediaDevices.addEventListener('devicechange', refreshDevices); } catch (e) {}
  }
  try {
    const list = await navigator.mediaDevices.enumerateDevices();
    const pack = (kind, fallback) => {
      const out = [];
      let n = 0;
      for (const d of list) {
        if (d.kind !== kind || !d.deviceId) continue;
        n++;
        out.push({ id: d.deviceId, label: d.label || `${fallback} ${n}` });
      }
      return out;
    };
    st.mics = pack('audioinput', '麦克风');
    st.cams = pack('videoinput', '摄像头');
    st.spks = pack('audiooutput', '扬声器');
    if (st.micId && st.mics.length && !st.mics.some((d) => d.id === st.micId)) { st.micId = ''; lsPut('sd_meet_mic', ''); }
    if (st.camId && st.cams.length && !st.cams.some((d) => d.id === st.camId)) { st.camId = ''; lsPut('sd_meet_cam', ''); }
    if (st.spkId && st.spks.length && !st.spks.some((d) => d.id === st.spkId)) { st.spkId = ''; lsPut('sd_meet_spk', ''); }
  } catch (e) {}
}
const micConstraints = (id) => ({ audio: { ...(id ? { deviceId: { exact: id } } : st.micId ? { deviceId: { ideal: st.micId } } : {}), echoCancellation: true, noiseSuppression: true, autoGainControl: true } });
const camConstraints = (id) => ({ video: { ...(id ? { deviceId: { exact: id } } : st.camId ? { deviceId: { ideal: st.camId } } : {}), width: { ideal: 1920 }, height: { ideal: 1080 }, frameRate: { ideal: 30 } } });

export async function selectMic(id) {
  id = id || '';
  st.micId = id; lsPut('sd_meet_mic', id);
  // 若当前正在用多机位麦克风，先切回本机麦克风
  const activeExtMic = st.phones.find((d) => !d.lost && d.mic && !d.mic.paused);
  if (activeExtMic) {
    await call('phone-active', { id: '', source: 'mic' }).catch(() => {});
    if (!producers.mic) { await toggleMic(); return; }
  }
  if (!producers.mic || st.micBusy || st.reconnecting) return;
  st.micBusy = true;
  try {
    const s = await navigator.mediaDevices.getUserMedia(micConstraints(id));
    const track = s.getAudioTracks()[0];
    try { await producers.mic.replaceTrack({ track }); } catch (e) { track.stop(); throw e; }
    try { local.mic && local.mic.stop(); } catch (e) {}
    local.mic = track;
    if (track.getSettings && track.getSettings().deviceId) { st.micId = track.getSettings().deviceId; lsPut('sd_meet_mic', st.micId); }
    refreshDevices();
  } catch (e) { st.tip = e && e.name && e.name !== 'Error' ? mediaErr(e, '麦克风') : e.message; }
  finally { st.micBusy = false; }
}
export async function selectCam(id) {
  id = id || '';
  st.camId = id; lsPut('sd_meet_cam', id);
  // 若当前正在用多机位摄像头，先切回本机摄像头
  const activeExtCam = st.phones.find((d) => !d.lost && d.cam && !d.cam.aux);
  if (activeExtCam) {
    await call('phone-active', { id: '', source: 'cam' }).catch(() => {});
    if (!producers.cam) { await toggleCam(); return; }
  }
  if (!producers.cam || st.camBusy || st.reconnecting) return;
  st.camBusy = true;
  try {
    const s = await navigator.mediaDevices.getUserMedia(camConstraints(id));
    const track = s.getVideoTracks()[0];
    try { await producers.cam.replaceTrack({ track }); } catch (e) { track.stop(); throw e; }
    try { local.cam && local.cam.stop(); } catch (e) {}
    local.cam = track;
    track.addEventListener('ended', () => { if (local.cam === track) toggleCam(); });
    st.cam = markRaw(s);
    if (track.getSettings && track.getSettings().deviceId) { st.camId = track.getSettings().deviceId; lsPut('sd_meet_cam', st.camId); }
    syncComposer();
    refreshDevices();
  } catch (e) { st.tip = e && e.name && e.name !== 'Error' ? mediaErr(e, '摄像头') : e.message; }
  finally { st.camBusy = false; }
}
export async function selectExtCam(devId) {
  if (!devId || st.camBusy || st.reconnecting) return;
  st.camBusy = true;
  try { await call('phone-active', { id: devId, source: 'cam' }); } catch (e) { st.tip = e.message; }
  finally { st.camBusy = false; }
}
export async function selectExtMic(devId) {
  if (!devId || st.micBusy || st.reconnecting) return;
  st.micBusy = true;
  try {
    if (producers.mic && st.mic) { producers.mic.pause(); st.mic = false; }
    await call('phone-active', { id: devId, source: 'mic' });
  } catch (e) { st.tip = e.message; }
  finally { st.micBusy = false; }
}
export async function selectSpk(id) {
  id = id || '';
  st.spkId = id; lsPut('sd_meet_spk', id);
  if (!st.canSink) return;
  document.querySelectorAll('#meet-audio audio').forEach((a) => { a.setSinkId(id).catch(() => {}); });
}
let lastKfAt = 0;
export function requestScreenKeyframe() {
  const now = Date.now();
  if (now - lastKfAt < 2000) return;
  let id = ownCons ? ownCons.id : '';
  if (!id) for (const [cid, x] of consumers) if (x.source === 'screen') { id = cid; break; }
  if (!id) return;
  lastKfAt = now;
  call('keyframe', { id }).catch(() => {});
}
if (typeof document !== 'undefined') {
  document.addEventListener('visibilitychange', () => { if (!document.hidden && st.phase === 'room') requestScreenKeyframe(); });
}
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
      const s = await navigator.mediaDevices.getUserMedia(micConstraints());
      const track = s.getAudioTracks()[0];
      try { await publish('mic', track); } catch (e) { track.stop(); throw e; }
      st.mic = true;
      if (track.getSettings && track.getSettings().deviceId) { st.micId = track.getSettings().deviceId; lsPut('sd_meet_mic', st.micId); }
      refreshDevices();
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
    const s = await navigator.mediaDevices.getUserMedia(camConstraints());
    const track = s.getVideoTracks()[0];
    try { await publish('cam', track); } catch (e) { track.stop(); throw e; }
    track.addEventListener('ended', () => { if (local.cam === track) toggleCam(); });
    st.cam = markRaw(s);
    if (track.getSettings && track.getSettings().deviceId) { st.camId = track.getSettings().deviceId; lsPut('sd_meet_cam', st.camId); }
    refreshDevices();
    syncComposer();
    if (/摄像头/.test(st.tip)) st.tip = '';
  } catch (e) { st.tip = e && e.name && e.name !== 'Error' ? mediaErr(e, '摄像头') : e.message; log('cam-fail', { name: e && e.name }, 'warn'); }
  finally { st.camBusy = false; }
}

// ---------- 共享屏幕（只在客户端里）----------
// 选屏幕 / 应用的面板内容由客户端给；开始时向服务器要一次性的共享码交给客户端，客户端另开一条连接推上来，
// 服务器确认后发 companion 事件（见上面），这边才算“在共享”
export async function loadTargets() {
  if (!canShare) return null;
  try { st.targets = await TAURI().core.invoke('meet_targets'); } catch (e) { st.tip = String(e); st.targets = null; }
  return st.targets;
}
let shareListen = null;
async function listenShare() {
  if (shareListen || !canShare) return;
  shareListen = TAURI().event.listen('meet-share', (e) => {
    const v = e.payload || {};
    if (v.on) return;
    // 客户端那边结束了（或者没开始）：服务器那头可能还没察觉，这边先收好
    st.screenBusy = false;
    if (!st.viaClient && v.why && !/已停止共享/.test(v.why)) st.tip = '共享没有开始：' + v.why;
  });
}
/** sel：{ screen: 显示器编号 } 或 { apps: [进程号] }，audio：带不带电脑声音 */
export async function startShare(sel, label) {
  if (!canShare || st.screenBusy || st.viaClient || st.reconnecting) return;
  if (st.peers.some((p) => p.screen)) { st.tip = '已经有人在共享屏幕，等对方停了再共享'; return; }
  st.screenBusy = true;
  try {
    await listenShare();
    const { token: t } = await call('share-token');
    await TAURI().core.invoke('meet_share', { token: t, title: st.title, sel });
    st.shareSel = { ...sel, label: label || '' };
    log('share', { apps: (sel.apps || []).length, audio: !!sel.audio });
    // 推上来要几秒；太久没动静就当没成
    setTimeout(() => { if (st.screenBusy && !st.viaClient) { st.screenBusy = false; st.tip = '共享没有开始（连不上会议的转发端口）'; } }, 25000);
  } catch (e) { st.screenBusy = false; st.tip = (e && e.message) || String(e); }
}
export function stopShare() {
  act('companion-stop');
  if (canShare) TAURI().core.invoke('meet_stop').catch(() => {});
}
/** 共享期间无缝切换到另一块屏幕或应用 */
export async function switchShare(sel, label) {
  if (!canShare || st.reconnecting) return;
  if (st.wb.mode === 'board') await setWbMode('off').catch(() => {});
  if (st.viaClient) {
    stopShare();
    for (let i = 0; i < 30 && st.viaClient; i++) await new Promise((r) => setTimeout(r, 100));
  }
  await startShare(sel, label);
}
// ---------- 白板与画面批注 ----------
export const setWbMode = (mode, allowAll, baked) => call('wb-mode', { ...(mode !== undefined ? { mode } : {}), ...(typeof allowAll === 'boolean' ? { allowAll } : {}), ...(typeof baked === 'boolean' ? { baked } : {}) }).then((wb) => { if (wb) st.wb = wb; return wb; }).catch((e) => { st.tip = e.message; });
export const wbAdd = (stroke) => call('wb-add', stroke).catch((e) => { st.tip = e.message; });
export const wbUndo = () => act('wb-undo');
export const wbClear = () => act('wb-clear');
let lastLaserAt = 0;
export function wbLaser(x, y) {
  const now = Date.now();
  if (now - lastLaserAt < 60 || !ws || ws.readyState !== 1) return;
  lastLaserAt = now;
  try { ws.send(JSON.stringify({ type: 'wb-laser', x, y })); } catch (e) {}
}

// ---------- OBS 风格多来源场景图层 ----------
// 支持任意添加最多 16 个图层，每个图层可绑定来源：文字、图片、视频文件、本机/多机位摄像头、屏幕/虚拟屏。
// 本机主摄像头走客户端原生采集（支持人像去背景），其余动态/静态来源由本页合成帧推送到客户端合成器。
const MAX_LAYERS = 16;
let compTimer = null, compAt = 0;
const layerMedia = new Map(); // layer id -> { video, stream, url, ownStream }
let livePump = null, pumpCanvas = null, pumpCtx = null;

function freeLayerMedia(id) {
  const m = layerMedia.get(id);
  if (!m) return;
  layerMedia.delete(id);
  if (m.video) { try { m.video.pause(); m.video.srcObject = null; m.video.src = ''; } catch (e) {} }
  if (m.ownStream && m.stream) { try { m.stream.getTracks().forEach((t) => t.stop()); } catch (e) {} }
  if (m.url) { try { URL.revokeObjectURL(m.url); } catch (e) {} }
  checkLivePump();
}
function clearAllLayerSources() {
  for (const id of [...layerMedia.keys()]) freeLayerMedia(id);
  if (livePump) { clearInterval(livePump); livePump = null; }
}
function ensureLivePump() {
  if (livePump) return;
  if (!pumpCanvas) { pumpCanvas = document.createElement('canvas'); pumpCtx = pumpCanvas.getContext('2d'); }
  livePump = setInterval(() => {
    if (!st.viaClient || !ws || ws.readyState !== 1) return;
    if (ws.bufferedAmount > 256 * 1024) return;
    let active = 0;
    for (const l of st.scene) {
      if (l.visible === false || l.kind !== 'img' || !l.img) continue;
      let v = null;
      const m = layerMedia.get(l.id);
      if (m && m.video) v = m.video;
      if (!v || v.readyState < 2 || !v.videoWidth || !v.videoHeight) continue;
      active++;
      const vw = v.videoWidth, vh = v.videoHeight;
      const ar = vw / vh;
      if (Math.abs((l.ar || 0) - ar) > 0.02) l.ar = ar;
      const cw = Math.min(640, vw);
      const ch = Math.max(2, Math.round(cw / ar));
      if (pumpCanvas.width !== cw || pumpCanvas.height !== ch) { pumpCanvas.width = cw; pumpCanvas.height = ch; }
      pumpCtx.drawImage(v, 0, 0, cw, ch);
      const dataUrl = pumpCanvas.toDataURL('image/jpeg', 0.72);
      const comma = dataUrl.indexOf(',');
      if (comma > 0) {
        try { ws.send(JSON.stringify({ type: 'comp-frame', id: l.img, data: dataUrl.slice(comma + 1) })); } catch (e) {}
      }
    }
    if (!active && !layerMedia.size) { clearInterval(livePump); livePump = null; }
  }, 80);
}
function checkLivePump() {
  if (layerMedia.size && st.viaClient) ensureLivePump();
  else if (!layerMedia.size && livePump) { clearInterval(livePump); livePump = null; }
}
function attachVideoStream(id, stream, ownStream) {
  freeLayerMedia(id);
  const v = document.createElement('video');
  v.muted = true; v.playsInline = true; v.autoplay = true; v.srcObject = stream;
  v.play().catch(() => {});
  layerMedia.set(id, { video: v, stream, ownStream: !!ownStream });
  ensureLivePump();
}
let wbBakedActive = false;
let wbBakeCanvas = null;
function sendCompLayers() {
  compTimer = null; compAt = Date.now();
  if (!st.viaClient) return;
  const visibleLayers = st.scene.filter((l) => l.visible !== false).map(({ id, kind, x, y, w, round, matte, img }) => ({ id, kind, x, y, w, round: !!round, matte: !!matte, img }));
  if (wbBakedActive) {
    visibleLayers.push({ id: '__wb_annotate__', kind: 'img', x: 0, y: 0, w: 1, round: false, matte: false, img: '__wb_annotate__' });
  }
  call('comp-layers', { layers: visibleLayers }).catch((e) => { st.tip = e.message; });
}
/** 将全员屏幕批注笔迹渲染为透明 PNG 图层，送入客户端 Rust 合成器（随 screen 轨一起推流并自动进服务端录像） */
export async function syncAnnotateBake(items, enabled) {
  if (!st.viaClient) {
    wbBakedActive = false;
    return;
  }
  if (!enabled || !Array.isArray(items) || !items.length) {
    if (wbBakedActive) {
      wbBakedActive = false;
      syncComposer();
    }
    return;
  }
  const W = 1280, H = 720;
  if (!wbBakeCanvas) {
    wbBakeCanvas = document.createElement('canvas');
    wbBakeCanvas.width = W;
    wbBakeCanvas.height = H;
  }
  const ctx = wbBakeCanvas.getContext('2d');
  ctx.clearRect(0, 0, W, H);
  for (const s of items) {
    if (!s || !s.pts || s.pts.length < 2) continue;
    ctx.save();
    ctx.lineCap = 'round';
    ctx.lineJoin = 'round';
    ctx.strokeStyle = s.color || '#f0525a';
    ctx.lineWidth = (s.tool === 'hl' ? (s.w || 3) * 4 : (s.w || 3)) * (W / 960);
    if (s.tool === 'hl') ctx.globalAlpha = 0.35;
    const x0 = s.pts[0][0] * W, y0 = s.pts[0][1] * H;
    const last = s.pts[s.pts.length - 1];
    const x1 = last[0] * W, y1 = last[1] * H;
    ctx.beginPath();
    if (s.tool === 'line' || s.tool === 'arrow') {
      ctx.moveTo(x0, y0); ctx.lineTo(x1, y1); ctx.stroke();
      if (s.tool === 'arrow') {
        const ang = Math.atan2(y1 - y0, x1 - x0), len = Math.max(10, ctx.lineWidth * 4);
        ctx.beginPath();
        ctx.moveTo(x1, y1); ctx.lineTo(x1 - len * Math.cos(ang - 0.5), y1 - len * Math.sin(ang - 0.5));
        ctx.moveTo(x1, y1); ctx.lineTo(x1 - len * Math.cos(ang + 0.5), y1 - len * Math.sin(ang + 0.5));
        ctx.stroke();
      }
    } else if (s.tool === 'rect') {
      ctx.strokeRect(x0, y0, x1 - x0, y1 - y0);
    } else {
      ctx.moveTo(x0, y0);
      for (let i = 1; i < s.pts.length; i++) ctx.lineTo(s.pts[i][0] * W, s.pts[i][1] * H);
      ctx.stroke();
    }
    ctx.restore();
  }
  try {
    const data = wbBakeCanvas.toDataURL('image/png');
    await call('comp-img', { id: '__wb_annotate__', data });
    wbBakedActive = true;
    syncComposer();
  } catch (e) {}
}
function syncComposer() {
  // 拖动时摆法连着变：最多每 50 毫秒发一次，最后一次一定发出去
  if (st.viaClient && !compTimer) compTimer = setTimeout(sendCompLayers, Math.max(0, 50 - (Date.now() - compAt)));
}
const lid = () => Math.random().toString(36).slice(2, 10);
const nextOffset = () => { const n = st.scene.length % 5; return { x: 0.06 + n * 0.03, y: 0.08 + n * 0.04 }; };

/** 添加摄像头图层：若当前正在用多机位摄像头则直接绑定该机位；否则优先本机原生摄像头（支持去背景） */
export function addCamLayer() {
  if (!st.viaClient || st.scene.length >= MAX_LAYERS) { if (st.scene.length >= MAX_LAYERS) st.tip = `图层最多 ${MAX_LAYERS} 个`; return null; }
  const activeExt = st.phones.find((d) => !d.lost && d.cam && !d.cam.aux && d.stream);
  if (activeExt && !st.scene.some((l) => l.extId === activeExt.id)) {
    return addExtCamLayer(activeExt.id);
  }
  const hasNative = st.scene.some((l) => l.kind === 'cam');
  if (!hasNative) {
    const l = reactive({ id: lid(), name: '本机摄像头', srcType: 'cam', visible: true, kind: 'cam', camSrc: 'native', x: 0.76, y: 0.68, w: 0.22, ar: 16 / 9, round: false, matte: false, img: '' });
    st.scene.push(l);
    syncComposer();
    return l.id;
  }
  const ext = st.phones.find((d) => !d.lost && d.stream);
  if (ext) return addExtCamLayer(ext.id);
  if (st.cam) {
    const img = lid(), pos = nextOffset();
    const l = reactive({ id: lid(), name: '会议摄像头', srcType: 'cam', visible: true, kind: 'img', camSrc: 'meet', img, x: pos.x, y: pos.y, w: 0.22, ar: 16 / 9, round: false, matte: false });
    st.scene.push(l);
    attachVideoStream(l.id, st.cam, false);
    syncComposer();
    return l.id;
  }
  st.tip = '原生摄像头图层已存在，可添加多机位或选择其他摄像头';
  return null;
}
/** 添加指定多机位设备图层 */
export function addExtCamLayer(extId) {
  if (!st.viaClient || st.scene.length >= MAX_LAYERS) return null;
  const dev = st.phones.find((d) => d.id === extId);
  if (!dev || !dev.stream) { st.tip = '该机位尚未开启摄像头'; return null; }
  const img = lid();
  const pos = nextOffset();
  const l = reactive({ id: lid(), name: dev.label || '多机位', srcType: 'multicam', visible: true, kind: 'img', camSrc: 'ext:' + dev.id, extId: dev.id, img, x: pos.x, y: pos.y, w: 0.24, ar: 16 / 9, round: false, matte: false });
  st.scene.push(l);
  attachVideoStream(l.id, dev.stream, false);
  syncComposer();
  return l.id;
}
/** 切换摄像头类图层的来源：'native' | 'ext:<id>' | 'dev:<deviceId>' */
export async function setLayerCamSource(id, src) {
  const l = st.scene.find((x) => x.id === id);
  if (!l || !st.viaClient) return;
  if (src === 'native') {
    if (st.scene.some((x) => x.id !== id && x.kind === 'cam')) { st.tip = '已有一个本机原生摄像头图层'; return; }
    freeLayerMedia(id);
    Object.assign(l, { kind: 'cam', srcType: 'cam', camSrc: 'native', name: '本机摄像头', img: '', extId: '', deviceId: '' });
    syncComposer();
    return;
  }
  if (src.startsWith('ext:')) {
    const extId = src.slice(4);
    const dev = st.phones.find((d) => d.id === extId);
    if (!dev || !dev.stream) { st.tip = '该机位未开启摄像头'; return; }
    const img = l.img || lid();
    Object.assign(l, { kind: 'img', srcType: 'multicam', camSrc: src, extId, deviceId: '', name: dev.label || '多机位', img, matte: false });
    attachVideoStream(id, dev.stream, false);
    syncComposer();
    return;
  }
  if (src.startsWith('dev:')) {
    const deviceId = src.slice(4);
    try {
      const s = await navigator.mediaDevices.getUserMedia({ video: { deviceId: { exact: deviceId }, width: { ideal: 960 }, height: { ideal: 540 }, frameRate: { ideal: 15 } } });
      const d = st.cams.find((c) => c.id === deviceId);
      const img = l.img || lid();
      Object.assign(l, { kind: 'img', srcType: 'cam', camSrc: src, extId: '', deviceId, name: (d && d.label) || '摄像头', img, matte: false });
      attachVideoStream(id, s, true);
      syncComposer();
    } catch (e) { st.tip = mediaErr(e, '摄像头'); }
  }
}
/** 渲染文字图层到 PNG 并推送 */
const TEXT_BG = {
  pill: { fill: 'rgba(15,18,24,0.82)', stroke: 'rgba(255,255,255,0.16)', fg: '#ffffff' },
  brand: { fill: 'rgba(163,41,49,0.92)', stroke: 'rgba(255,255,255,0.2)', fg: '#ffffff' },
  light: { fill: 'rgba(255,255,255,0.94)', stroke: 'rgba(0,0,0,0.08)', fg: '#14171c' },
  none: { fill: '', stroke: '', fg: '#ffffff' },
};
async function renderTextPng(l) {
  const txt = String(l.text || '文字信息');
  const lines = txt.split('\n').slice(0, 6);
  const fs = Math.max(20, Math.min(96, Number(l.fontSize) || 40));
  const padX = Math.round(fs * 0.75), padY = Math.round(fs * 0.45), lh = Math.round(fs * 1.35);
  const cv = document.createElement('canvas');
  const ctx = cv.getContext('2d');
  const font = `600 ${fs}px -apple-system,BlinkMacSystemFont,"PingFang SC","Microsoft YaHei",sans-serif`;
  ctx.font = font;
  const maxW = Math.max(120, ...lines.map((s) => ctx.measureText(s || ' ').width));
  cv.width = Math.min(1400, Math.ceil(maxW + padX * 2));
  cv.height = Math.min(800, Math.ceil(lines.length * lh + padY * 2));
  const theme = TEXT_BG[l.bg] || TEXT_BG.pill;
  if (theme.fill) {
    const r = Math.min(20, cv.height / 2);
    ctx.beginPath();
    ctx.roundRect(2, 2, cv.width - 4, cv.height - 4, r);
    ctx.fillStyle = theme.fill; ctx.fill();
    if (theme.stroke) { ctx.strokeStyle = theme.stroke; ctx.lineWidth = 2; ctx.stroke(); }
  }
  ctx.font = font;
  ctx.textBaseline = 'middle';
  ctx.fillStyle = l.color || theme.fg;
  if (!theme.fill) { ctx.shadowColor = 'rgba(0,0,0,0.8)'; ctx.shadowBlur = 8; ctx.shadowOffsetY = 2; }
  lines.forEach((line, i) => { ctx.fillText(line, padX, padY + lh * i + lh / 2, cv.width - padX * 2); });
  const blob = await new Promise((r) => cv.toBlob(r, 'image/png'));
  const b = new Uint8Array(await blob.arrayBuffer());
  let bin = '';
  for (let j = 0; j < b.length; j += 0x8000) bin += String.fromCharCode.apply(null, b.subarray(j, j + 0x8000));
  return { data: btoa(bin), ar: cv.width / cv.height };
}
export async function addTextLayer(text) {
  if (!st.viaClient || st.scene.length >= MAX_LAYERS) { if (st.scene.length >= MAX_LAYERS) st.tip = `图层最多 ${MAX_LAYERS} 个`; return null; }
  const img = lid();
  const pos = nextOffset();
  const l = reactive({ id: lid(), name: '文字信息', srcType: 'text', visible: true, kind: 'img', img, text: text || '主讲人 · SuperDesk', fontSize: 42, color: '#ffffff', bg: 'pill', x: pos.x, y: 0.82, w: 0.32, ar: 4, round: false, matte: false });
  try {
    const { data, ar } = await renderTextPng(l);
    l.ar = ar;
    await call('comp-img', { id: img, data });
    st.scene.push(l);
    syncComposer();
    return l.id;
  } catch (e) { st.tip = e.message || '文字图层创建失败'; return null; }
}
export async function updateTextLayer(id, patch) {
  const l = st.scene.find((x) => x.id === id);
  if (!l || l.srcType !== 'text') return;
  Object.assign(l, patch);
  if (patch.bg && TEXT_BG[patch.bg] && !patch.color) l.color = TEXT_BG[patch.bg].fg;
  l.name = (l.text || '文字信息').split('\n')[0].slice(0, 14) || '文字信息';
  try {
    const { data, ar } = await renderTextPng(l);
    l.ar = ar;
    await call('comp-img', { id: l.img, data });
    syncComposer();
  } catch (e) {}
}
/** 放一张图片到共享画面上 */
export async function addImgLayer(file) {
  if (!file || !st.viaClient) return null;
  if (st.scene.length >= MAX_LAYERS) { st.tip = `图层最多 ${MAX_LAYERS} 个`; return null; }
  return addClientImg(file);
}
export async function replaceImgLayer(id, file) {
  const l = st.scene.find((x) => x.id === id);
  if (!l || !file || !st.viaClient) return;
  let bmp = null;
  try { bmp = await createImageBitmap(file); } catch (e) { st.tip = '这个文件不是能显示的图片'; return; }
  try {
    const { data, ar } = await encodeForClient(bmp);
    await call('comp-img', { id: l.img, data });
    l.ar = ar; l.name = file.name.slice(0, 16) || '图片';
    syncComposer();
  } catch (e) { st.tip = e.message || '图片更新失败'; } finally { bmp.close(); }
}
/** 添加本地视频文件图层 */
export function addVideoLayer(file) {
  if (!file || !st.viaClient || st.scene.length >= MAX_LAYERS) return null;
  const img = lid(), id = lid(), url = URL.createObjectURL(file);
  const v = document.createElement('video');
  v.muted = true; v.loop = true; v.playsInline = true; v.autoplay = true; v.src = url;
  v.play().catch(() => {});
  const pos = nextOffset();
  const l = reactive({ id, name: file.name.slice(0, 16) || '视频', srcType: 'video', visible: true, kind: 'img', img, playing: true, loop: true, x: pos.x, y: pos.y, w: 0.3, ar: 16 / 9, round: false, matte: false });
  st.scene.push(l);
  layerMedia.set(id, { video: v, url });
  ensureLivePump();
  syncComposer();
  return id;
}
export function toggleVideoLayer(id) {
  const l = st.scene.find((x) => x.id === id), m = layerMedia.get(id);
  if (!l || !m || !m.video) return;
  if (m.video.paused) { m.video.play().catch(() => {}); l.playing = true; }
  else { m.video.pause(); l.playing = false; }
}
export function setVideoLoop(id, loop) {
  const l = st.scene.find((x) => x.id === id), m = layerMedia.get(id);
  if (!l || !m || !m.video) return;
  l.loop = !!loop; m.video.loop = !!loop;
}
/** 添加屏幕 / 窗口 / 虚拟屏图层（画中画） */
export async function addScreenLayer(replaceId) {
  if (!st.viaClient) return null;
  if (!replaceId && st.scene.length >= MAX_LAYERS) { st.tip = `图层最多 ${MAX_LAYERS} 个`; return null; }
  if (!navigator.mediaDevices || !navigator.mediaDevices.getDisplayMedia) { st.tip = '当前环境不支持选取画中画屏幕/虚拟屏'; return null; }
  try {
    const s = await navigator.mediaDevices.getDisplayMedia({ video: { frameRate: { ideal: 15 } }, audio: false });
    const track = s.getVideoTracks()[0];
    const label = (track && track.label ? track.label.slice(0, 16) : '') || '屏幕 / 虚拟屏';
    let id = replaceId;
    if (replaceId) {
      const l = st.scene.find((x) => x.id === replaceId);
      if (!l) { s.getTracks().forEach((t) => t.stop()); return null; }
      l.name = label;
      attachVideoStream(replaceId, s, true);
    } else {
      const img = lid();
      id = lid();
      const pos = nextOffset();
      const l = reactive({ id, name: label, srcType: 'screen', visible: true, kind: 'img', img, x: pos.x, y: pos.y, w: 0.34, ar: 16 / 9, round: false, matte: false });
      st.scene.push(l);
      attachVideoStream(id, s, true);
    }
    if (track) track.addEventListener('ended', () => { if (layerMedia.get(id)?.stream === s) delLayer(id); });
    syncComposer();
    return id;
  } catch (e) { if (e && e.name !== 'NotAllowedError') st.tip = '未能获取屏幕/虚拟屏：' + (e.message || e); return null; }
}
// 图片要交给客户端：压成 PNG（有透明的）或 JPEG，经服务器转过去（一条消息最多两百来 KB）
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
  try { bmp = await createImageBitmap(file); } catch (e) { st.tip = '这个文件不是能显示的图片'; return null; }
  try {
    const { data, ar } = await encodeForClient(bmp);
    if (!st.viaClient) return null;
    const img = lid(), id = lid(), pos = nextOffset();
    await call('comp-img', { id: img, data });
    st.scene.push(reactive({ id, name: file.name.slice(0, 16) || '图片', srcType: 'img', visible: true, kind: 'img', img, ar, x: pos.x, y: pos.y, w: 0.22, round: false, matte: false }));
    syncComposer();
    return id;
  } catch (e) { st.tip = e.message || '图片传不过去'; return null; } finally { bmp.close(); }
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
// 会议大屏（会议室模式，协议 10.10）：笔记本投上来的屏幕挂在大屏自己名下，大屏要自己显示画面（st.ownScreen）、放出电脑声音
let ownAudio = null;
async function roomCastOn(audioId) {
  await previewOwn(true);
  if (!audioId || ownAudio || !recvT) return;
  try {
    const r = await call('consume', { producer: audioId, caps: device.rtpCapabilities });
    const c = await recvT.consume({ id: r.id, producerId: r.producer, kind: r.kind, rtpParameters: r.rtpParameters });
    if (!st.viaClient) { try { c.close(); } catch (e) {} call('unconsume', { id: c.id }).catch(() => {}); return; }
    const a = document.createElement('audio');
    a.autoplay = true; a.srcObject = markRaw(new MediaStream([c.track]));
    if (st.canSink && st.spkId) a.setSinkId(st.spkId).catch(() => {});
    audioBox().appendChild(a);
    a.play().catch(() => {});
    ownAudio = { c, a };
    await call('resume', { id: c.id });
  } catch (e) { log('room-cast-audio-fail', { msg: e.message }, 'warn'); }
}
function roomCastOff() {
  if (!ownAudio) return;
  const x = ownAudio; ownAudio = null;
  try { x.c.close(); } catch (e) {}
  x.a.remove();
}
/** 拖动、缩放、换形状 */
export function setLayer(id, patch) {
  const l = st.scene.find((x) => x.id === id);
  if (!l) return;
  Object.assign(l, patch);
  syncComposer();
}
export function delLayer(id) { freeLayerMedia(id); st.scene = st.scene.filter((x) => x.id !== id); syncComposer(); }
export function toggleLayerVis(id) { const l = st.scene.find((x) => x.id === id); if (!l) return; l.visible = l.visible === false; syncComposer(); }
/** 调整图层叠放顺序：dir = +1 上移一层，-1 下移一层 */
export function moveLayer(id, dir) {
  const i = st.scene.findIndex((x) => x.id === id);
  const j = i + dir;
  if (i < 0 || j < 0 || j >= st.scene.length) return;
  const [it] = st.scene.splice(i, 1);
  st.scene.splice(j, 0, it);
  syncComposer();
}
/** 点到的那一层放到最上面 */
export function topLayer(id) {
  const i = st.scene.findIndex((x) => x.id === id);
  if (i < 0 || i === st.scene.length - 1) return;
  st.scene.push(st.scene.splice(i, 1)[0]);
  syncComposer();
}

export async function setShareControl(on) {
  try { await call('share-control', { on }); st.shareCtl = on; } catch (e) { st.tip = e.message; }
}
// 请求控制别人共享的那台电脑：开远控页，进去直接发“请求连接”，由坐在那台电脑前的人点接受（规范 3.5）。
// 客户端里用客户端的远控窗口；网页里参数的带法和控制台开远控页一样（sig.js 的 openRemote）：放进 localStorage，地址 # 后面带它的钥匙
export function requestControl(p) {
  if (!p.ctl) return;
  if (!st.logged) { st.tip = '要先登录账号，才能请求控制别人的电脑'; return; }
  if (inClient && TAURI()) {
    TAURI().core.invoke('open_remote', { device: p.ctl, name: p.name + ' 共享的电脑', mode: 'office', view: false, files: false, pass: null, remember: false, ask: true }).catch((e) => { st.tip = String(e); });
    return;
  }
  const key = 'sd_launch_' + Math.random().toString(36).slice(2, 12);
  const obj = { sd: 'launch', device: p.ctl, name: p.name + ' 共享的电脑', mode: 'office', pass: '', view: false, ask: true, tab: 'new' };
  try { localStorage.setItem(key, JSON.stringify({ at: Date.now(), p: obj })); } catch (e) {}
  let w = null;
  try { w = window.open(new URL('../remote.html?go=1', location.href).href + '#l=' + key + '&t=new', '_blank'); } catch (e) {}
  if (w) { try { w.name = JSON.stringify(obj); } catch (e) {} log('ask-control', {}); }
  else st.tip = '浏览器拦住了新窗口，允许弹出窗口后再试';
}

// ---------- 多机位设备（手机 / 平板 / 浏览器扫码接入） ----------
let phoneCamId = '';
const phoneLostTimers = new Map();
const isIp = (h) => /^\d+\.\d+\.\d+\.\d+$/.test(h) || h.indexOf(':') >= 0;
export async function showPhoneQr() {
  try {
    const r = await call('phone-token', { multi: true });
    const u = new URL(abs('phone.html'));
    u.search = ''; u.hash = r.token;
    let warn = '';
    if (/^(localhost|127\.|\[?::1)/.test(u.hostname) || /\.localhost$/.test(u.hostname)) warn = '当前为本机地址，外部设备无法访问，请改用局域网地址或域名打开后再扫码';
    else if (u.protocol === 'http:' && !isIp(u.hostname)) u.protocol = 'https:';
    else if (u.protocol === 'http:') warn = '当前为 HTTP IP 地址，移动浏览器通常仅在 HTTPS 下允许摄像头和麦克风';
    st.phoneQr = { url: u.href, until: Date.now() + r.ttl * 1000, warn };
    log('phone-qr', { warn: !!warn });
  } catch (e) { st.tip = e.message; }
}
export const hidePhoneQr = () => { st.phoneQr = null; };
export const phoneOff = (source, id) => act('phone-off', { ...(source ? { source } : {}), ...(id ? { id } : {}) });
function syncPhonePrimary() {
  const activeCam = st.phones.find((d) => !d.lost && d.cam && !d.cam.aux) || null;
  const activeMic = st.phones.find((d) => !d.lost && d.mic && !d.mic.paused) || st.phones.find((d) => !d.lost && d.mic) || null;
  const first = activeCam || activeMic || st.phones[0] || null;
  if (!first) { st.phone = null; st.phoneCam = null; return; }
  st.phone = {
    id: first.id,
    cam: activeCam ? activeCam.cam : null,
    mic: activeMic ? activeMic.mic : null,
    bg: activeCam ? !!activeCam.bg : !!first.bg,
    facing: activeCam ? activeCam.facing : first.facing,
    label: first.label,
    lost: !!first.lost,
  };
  st.phoneCam = activeCam && !activeCam.bg ? activeCam.stream || null : null;
}
function onPhone(m) {
  const id = m.id || 'default';
  clearTimeout(phoneLostTimers.get(id)); phoneLostTimers.delete(id);
  const idx = st.phones.findIndex((d) => d.id === id);
  if (m.on) {
    const isNew = idx < 0 || st.phones[idx].lost;
    const item = idx >= 0 ? st.phones[idx] : reactive({ id, cam: null, mic: null, bg: false, facing: '', label: '', lost: false, stream: null, consId: '' });
    Object.assign(item, { cam: m.cam, mic: m.mic, bg: !!m.bg, facing: m.facing || '', label: m.label || `机位 ${idx >= 0 ? idx + 1 : st.phones.length + 1}`, lost: false });
    if (idx < 0) st.phones.push(item);
    if (isNew) { st.phoneQr = null; log('phone-on', { id }); }
    syncPhonePrimary();
    syncPhoneCam();
    return;
  }
  if (m.back && idx >= 0) {
    st.phones[idx].lost = true; st.phones[idx].cam = null; st.phones[idx].mic = null;
    st.tip = `${st.phones[idx].label || '机位'}暂时断开，返回页面后会自动重连`;
    phoneLostTimers.set(id, setTimeout(() => {
      phoneLostTimers.delete(id);
      const k = st.phones.findIndex((d) => d.id === id && d.lost);
      if (k >= 0) { st.phones.splice(k, 1); syncPhonePrimary(); syncPhoneCam(); }
    }, 95000));
  } else if (idx >= 0) {
    const dev = st.phones[idx];
    if (dev.consId) dropConsumer(dev.consId, true);
    st.phones.splice(idx, 1);
  }
  syncPhonePrimary();
  syncPhoneCam();
  if (m.reason && !/电脑上断开|离开了会议/.test(m.reason) && !m.back) st.tip = '多机位：' + m.reason;
  log('phone-off', { back: !!m.back, id });
}
// 订阅所有已连机位推上来的摄像头画面（供本机预览、切换主画面、OBS 图层合成使用）
async function syncPhoneCam() {
  if (!recvT) return;
  for (const d of st.phones) {
    const want = !d.lost && d.cam ? d.cam.id : '';
    const cur = d.consId && consumers.get(d.consId);
    if (cur && cur.c.producerId === want) continue;
    if (cur) { dropConsumer(d.consId, true); d.consId = ''; d.stream = null; }
    const tag = 'phonecam:' + d.id;
    if (!want || pending.has(tag)) continue;
    pending.add(tag);
    try {
      const r = await call('consume', { producer: want, caps: device.rtpCapabilities });
      const c = await recvT.consume({ id: r.id, producerId: r.producer, kind: r.kind, rtpParameters: r.rtpParameters });
      consumers.set(c.id, { c, peer: st.me, source: 'phonecam', el: null });
      d.consId = c.id;
      d.stream = markRaw(new MediaStream([c.track]));
      phoneCamId = c.id;
      // 若有 OBS 图层绑定了这个机位，自动重新挂载流
      for (const l of st.scene) if (l.extId === d.id) attachVideoStream(l.id, d.stream, false);
      syncPhonePrimary();
      syncComposer();
      await call('resume', { id: c.id });
      setSpatial(c.id, consumers.get(c.id), 1);
    } catch (e) { log('phonecam-fail', { msg: e.message }, 'warn'); }
    finally { pending.delete(tag); }
  }
  syncPhonePrimary();
}

// ---------- 我的会议：个人会议号、预约 ----------
export async function loadMine() {
  if (!st.logged) return;
  try { st.mine = await call('my-meetings', { token: token() }); } catch (e) { st.mine = null; if (/登录/.test(e.message)) st.logged = false; }
}
export async function saveMeeting(m) {
  st.err = '';
  try { await call('meeting-save', { token: token(), ...m }); await loadMine(); return true; } catch (e) { st.err = e.message; return false; }
}
// 预约时能选的会议室（我名下的、管理员放开给所有人约的；协议 10.10）
export async function loadMyRooms() {
  if (!st.logged) return [];
  try { return (await call('my-rooms', { token: token() })).list || []; } catch (e) { return []; }
}
// 会议里输大屏上的 6 位投屏码，把会议室大屏拉进这场会
export async function inviteRoom(code) {
  try { const r = await call('room-invite', { code: String(code || '').replace(/\D/g, '') }); st.tip = `已经邀请“${r.name}”，大屏马上进来`; return true; } catch (e) { st.tip = e.message; return false; }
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
  try { const r = await call('recording-url', { token: token(), id }); return abs('../' + r.path); } catch (e) { st.err = e.message; return ''; }
}
export const shareLink = (tok) => abs('../r/' + tok);
export const meetLink = (room) => abs('../m/' + room);

// ---------- 举手、聊天、主持人的操作 ----------
export const toggleHand = () => act('hand', { on: !st.hand });
export const lowerHand = (id) => act('hand', { peer: id, on: false });
export function sendSticker(id) { return call('chat', { sticker: id }).then(() => true, (e) => { st.tip = e.message; return false; }); }
export function setDanmaku(on) { st.danmakuOn = on; lsPut('sd_meet_dm', on ? '1' : '0'); if (!on) st.danmaku = []; }
// 弹幕：每条在画面上飘一次。分几条“跑道”，挑最久没用的那条，免得叠在一起
let dmSeq = 0;
const lanes = [0, 0, 0, 0, 0, 0];
function shoot(msg) {
  if (!st.danmakuOn || st.phase !== 'room') return;
  const now = Date.now();
  let lane = 0;
  for (let i = 1; i < lanes.length; i++) if (lanes[i] < lanes[lane]) lane = i;
  lanes[lane] = now;
  const id = ++dmSeq;
  st.danmaku.push({ id, name: msg.name, text: msg.text, sticker: msg.sticker, lane, me: msg.me });
  if (st.danmaku.length > 40) st.danmaku.splice(0, st.danmaku.length - 40);
  setTimeout(() => { const i = st.danmaku.findIndex((x) => x.id === id); if (i >= 0) st.danmaku.splice(i, 1); }, 9000);
}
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
  clearAllLayerSources();
  for (const t of phoneLostTimers.values()) clearTimeout(t);
  phoneLostTimers.clear();
  if (st.viaClient && canShare) TAURI().core.invoke('meet_stop').catch(() => {});
  Object.assign(st, { peers: [], waiting: [], chat: [], danmaku: [], unread: 0, chatOpen: false, hand: false, mic: false, cam: null, viaClient: false, shareCtl: false, shareSel: null, screenBusy: false, compScreen: '', compCam: '', ownScreen: null, scene: [], layerOk: false, layerMatte: false, phones: [], phone: null, phoneCam: null, phoneQr: null, rec: { on: false }, wb: { mode: 'off', by: '', allowAll: true, items: [] }, lasers: [], cohost: false, speaker: '', lastSpeaker: '', tip: '', reconnecting: false });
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
