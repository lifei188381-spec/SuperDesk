<script setup>
// 参会页（/console/meet.html#房间号，会议链接 /m/<房间号> 跳到这里）。
// 没带房间号：登录了的可以发起会议，谁都可以输房间号进；带了：进门前填名字（和密码），进去后是画面 + 底下一排按钮。
// 两种视图：画廊（格子，人多了翻页）和演讲者（正在说话的人放大，其余排一条）；有人共享屏幕时屏幕占主区域。
// 只有显示着的格子才收画面（room.js 的 setVisible）。连接和媒体在 room.js，这里只管画。
import { ref, computed, watch, nextTick, onMounted, onBeforeUnmount } from 'vue';
import {
  st, peek, create, join, leave, endAll, kick, toggleMic, toggleCam, toggleScreen, canShare, setVisible,
  toggleHand, lowerHand, sendChat, openChat, mutePeer, muteAll, setSetting, admit, deny, loadShareDevices, shareVia,
  setCohost, giveHost, setShareControl, requestControl, loadMine, saveMeeting, delMeeting,
  toggleRecord, loadRecordings, setRecordingKeep, delRecording, retryRecording, shareRecording, recordingUrl, shareLink,
  addCamLayer, addImgLayer, setLayer, delLayer, topLayer, previewOwn,
  showPhoneQr, hidePhoneQr, phoneOff,
} from './room';
import qrcode from 'qrcode-generator';

const IC = {
  mic: '<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/>',
  micOff: '<path d="M9 9v2a3 3 0 0 0 4.6 2.5M15 10.5V6a3 3 0 0 0-5.7-1.3M5 11a7 7 0 0 0 11 5.7M19 11a7 7 0 0 1-.5 2.6M12 18v3M4 4l16 16"/>',
  cam: '<rect x="3" y="6" width="12" height="12" rx="2"/><path d="M15 10.5l6-3.5v10l-6-3.5"/>',
  camOff: '<path d="M10 6h3a2 2 0 0 1 2 2v3l6-4v10l-3.5-2.3M15 15v1a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2M4 4l16 16"/>',
  screen: '<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4M12 13V8M9.5 10.5L12 8l2.5 2.5"/>',
  people: '<circle cx="9" cy="8" r="3.5"/><path d="M2.5 19c0-3 2.9-5 6.5-5s6.5 2 6.5 5M16 4.8a3.5 3.5 0 0 1 0 6.4M18 14.4c2 .6 3.5 2.2 3.5 4.6"/>',
  chat: '<path d="M4 5h16a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1h-8l-5 4v-4H4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z"/>',
  hand: '<path d="M8 12V5.5a1.5 1.5 0 0 1 3 0V11M11 10.5v-6a1.5 1.5 0 0 1 3 0V11M14 11V6.5a1.5 1.5 0 0 1 3 0V14M8 12.5l-1.6-1.9a1.5 1.5 0 0 0-2.4 1.8l3.2 5.2A6 6 0 0 0 12.3 20.5H13a4 4 0 0 0 4-4V14"/>',
  grid: '<rect x="3.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="13.5" width="7" height="7" rx="1.5"/>',
  speaker: '<rect x="3" y="4" width="18" height="11" rx="2"/><rect x="3" y="17.5" width="4.5" height="3" rx="1"/><rect x="9.75" y="17.5" width="4.5" height="3" rx="1"/><rect x="16.5" y="17.5" width="4.5" height="3" rx="1"/>',
  link: '<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1"/><path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>',
  lock: '<rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>',
  leave: '<path d="M3 13.5c5-5 13-5 18 0l-2.2 2.6-3.6-1.5v-2.4a9 9 0 0 0-6.4 0v2.4l-3.6 1.5z" fill="currentColor"/>',
  close: '<path d="M6 6l12 12M18 6L6 18"/>',
  phone: '<rect x="7" y="2.5" width="10" height="19" rx="2.5"/><path d="M11 18.5h2"/>',
  left: '<path d="M15 6l-6 6 6 6"/>',
  right: '<path d="M9 6l6 6-6 6"/>',
  send: '<path d="M4 12l16-8-6 16-2.5-6.5z"/>',
};

// ---------- 没进会议时 ----------
const roomOfHash = () => (/^#([a-z0-9]{6,20})$/.exec(location.hash) || [])[1] || '';
const code = ref(''), title = ref(''), newPass = ref('');
const name = ref(st.name), pass = ref(''), wantMic = ref(true), wantCam = ref(false);
async function onHash() {
  const r = roomOfHash();
  if (st.phase === 'room' || st.phase === 'waiting') return;
  if (!r) { st.phase = 'home'; loadMine(); loadRecordings(); return; }
  await peek(r);
  // 人已经不少了：默认不开麦进去
  wantMic.value = st.count < 6;
}
function goCode() {
  // 粘贴整条会议链接也认
  const m = /([a-z0-9]{6,20})\s*$/.exec(code.value.trim().toLowerCase().replace(/[\s-]/g, ''));
  if (!m) { st.err = '房间号不对'; return; }
  if (location.hash === '#' + m[1]) onHash(); else location.hash = m[1];
}
const doCreate = () => create(title.value, newPass.value);
// 我的会议：个人会议号、预约
const fmtNo = (id) => (/^\d{9}$/.test(id) ? id.replace(/(\d{3})(?=\d)/g, '$1 ') : id);
const linkOf = (id) => new URL('../m/' + id, location.href).href;
const fmtWhen = (t) => { const d = new Date(t), p = (n) => String(n).padStart(2, '0'); return `${d.getMonth() + 1} 月 ${d.getDate()} 日 ${p(d.getHours())}:${p(d.getMinutes())}`; };
const copiedId = ref('');
async function copyOf(id) { try { await navigator.clipboard.writeText(linkOf(id)); copiedId.value = id; setTimeout(() => { copiedId.value = ''; }, 1800); } catch (e) { st.err = '复制不了，会议链接是：' + linkOf(id); } }
const enterRoom = (id) => { location.hash = id; };
const schedOpen = ref(false);
const localInput = (t) => { const d = new Date(t - new Date(t).getTimezoneOffset() * 60000); return d.toISOString().slice(0, 16); };
const sched = ref({ title: '', when: localInput(Math.ceil((Date.now() + 30 * 60000) / 1800000) * 1800000), minutes: 60, pass: '', waiting: false });
async function doSched() {
  const start = new Date(sched.value.when).getTime();
  if (!Number.isFinite(start)) { st.err = '先选开始时间'; return; }
  if (await saveMeeting({ title: sched.value.title, pass: sched.value.pass, start, minutes: sched.value.minutes, waiting: sched.value.waiting })) { schedOpen.value = false; sched.value.title = ''; sched.value.pass = ''; }
}
function onDelMeeting(m) { if (confirm(`删除预约的会议“${m.title}”？`)) delMeeting(m.id); }
// 我的录像：只有发起会议的账号看得到；合成好了能播放、生成分享链接、改保留天数、删除
const REC_STATUS = { recording: '录制中', queued: '排队合成', composing: '合成中', failed: '没成功' };
const fmtDur = (sec) => { sec = Math.max(0, Math.round(sec || 0)); const h = Math.floor(sec / 3600), m = Math.floor((sec % 3600) / 60), x = sec % 60, p = (n) => String(n).padStart(2, '0'); return h ? `${h}:${p(m)}:${p(x)}` : `${m}:${p(x)}`; };
const fmtSize = (b) => (b >= 1e9 ? (b / 1e9).toFixed(1) + ' GB' : Math.max(0.1, b / 1e6).toFixed(1) + ' MB');
const fmtDay = (t) => { const d = new Date(t); return `${d.getMonth() + 1} 月 ${d.getDate()} 日`; };
const keepOpts = computed(() => [7, 30, 90, 180, 365].filter((d) => !st.recs || d <= st.recs.maxKeepDays));
const playing = ref(null); // { title, url }
async function onPlay(r) { const url = await recordingUrl(r.id); if (url) playing.value = { title: r.title, url }; }
const copiedRec = ref('');
async function onShareRec(r) {
  const x = r.share ? r : await shareRecording(r.id, true, 0);
  if (!x || !x.share) return;
  const link = shareLink(x.share.token);
  try { await navigator.clipboard.writeText(link); copiedRec.value = r.id; setTimeout(() => { copiedRec.value = ''; }, 1800); } catch (e) { st.err = '复制不了，分享链接是：' + link; }
}
function onUnshare(r) { if (confirm('收回分享链接？已经发出去的链接会打不开。')) shareRecording(r.id, false); }
function onDelRec(r) { if (confirm(`删除录像“${r.title}”？删了就找不回来了。`)) delRecording(r.id); }
// 有在合成的：隔几秒刷新一下进度
let recPoll = null;
watch(() => st.phase === 'home' && !!st.recs && st.recs.list.some((r) => r.status !== 'ready' && r.status !== 'failed'), (on) => {
  clearInterval(recPoll); recPoll = on ? setInterval(loadRecordings, 4000) : null;
});
const doJoin = () => join(name.value, pass.value, { mic: wantMic.value, cam: wantCam.value });
const again = () => { st.ended = ''; st.err = ''; onHash(); };
const loginUrl = './';

// ---------- 会议中 ----------
const panel = ref(''); // '' / people / chat
const copied = ref(false), pinned = ref(''), page = ref(0);
const view = ref((() => { try { return localStorage.getItem('sd_meet_view') === 'speaker' ? 'speaker' : 'gallery'; } catch (e) { return 'gallery'; } })());
function setView(v) { view.value = v; pinned.value = ''; try { localStorage.setItem('sd_meet_view', v); } catch (e) {} }
function togglePanel(p) { panel.value = panel.value === p ? '' : p; openChat(panel.value === 'chat'); }
const shareUrl = computed(() => new URL('../m/' + st.room, location.href).href);
async function copyLink() {
  try { await navigator.clipboard.writeText(shareUrl.value); copied.value = true; setTimeout(() => { copied.value = false; }, 1800); }
  catch (e) { st.tip = '复制不了，会议链接是：' + shareUrl.value; }
}
const iAmHost = computed(() => st.host === st.me);
const iAmMod = computed(() => iAmHost.value || st.cohost);
const openRow = ref(''); // 成员列表里展开了哪个人的操作
const sharer = computed(() => st.peers.find((p) => p.screen) || null);
const screenStream = computed(() => (sharer.value ? sharer.value.screen : st.screen));
const screenName = computed(() => (sharer.value ? sharer.value.name : st.screen ? '你' : ''));

// 麦克风、摄像头可能是手机在推（扫码连上的手机，见 room.js）：按钮和自己的格子照实际在用的那个显示
const ph = computed(() => (st.phone && !st.phone.lost ? st.phone : null));
const micOn = computed(() => (ph.value && ph.value.mic ? !ph.value.mic.paused : st.mic));
const camOn = computed(() => !!(st.cam || (ph.value && ph.value.cam)));
const myCam = computed(() => st.cam || (ph.value && ph.value.cam && !ph.value.cam.paused ? st.phoneCam : null));
const meTile = computed(() => ({ id: st.me, name: st.name || '我', me: true, mirror: st.cam ? true : !!(ph.value && ph.value.facing === 'user'), host: iAmHost.value, cohost: st.cohost, hand: st.hand, cam: myCam.value, hasCam: !!myCam.value, muted: !micOn.value, spoke: 0 }));
const tileOf = (p) => ({ id: p.id, name: p.name, me: false, mirror: false, host: p.host, cohost: p.cohost, hand: p.hand, cam: p.camPaused ? null : p.cam, hasCam: p.hasCam, muted: !p.mic || p.micPaused, spoke: p.spoke });
const all = computed(() => [meTile.value, ...st.peers.map(tileOf)]);
const hands = computed(() => all.value.filter((t) => t.hand).length);

const vw = ref(window.innerWidth), vh = ref(window.innerHeight);
const onResize = () => { vw.value = window.innerWidth; vh.value = window.innerHeight; };
const narrow = computed(() => vw.value < 700);
const panelW = computed(() => (panel.value && !narrow.value ? 320 : 0));

// 主区域放什么：共享的屏幕 > 固定的人 / 演讲者视图里正在（或刚才）说话的人
const staged = computed(() => !!screenStream.value || view.value === 'speaker');
const mainTile = computed(() => {
  if (screenStream.value || view.value !== 'speaker') return null;
  const others = all.value.filter((t) => !t.me);
  return others.find((t) => t.id === pinned.value) || others.find((t) => t.id === st.lastSpeaker) || others[0] || meTile.value;
});
// 旁边那一条：自己排第一，其余按最近说过话的排前面；放得下几个显示几个
const stripN = computed(() => (narrow.value ? Math.max(2, Math.floor((vw.value - 16) / 124)) : Math.max(1, Math.floor((vh.value - 150) / 122))));
const strip = computed(() => {
  if (!staged.value) return [];
  const main = mainTile.value;
  const rest = all.value.filter((t) => !t.me && !(main && t.id === main.id)).sort((a, b) => b.spoke - a.spoke);
  const list = main && main.me ? rest : [meTile.value, ...rest];
  return list.slice(0, stripN.value);
});
// 画廊：一页几格看窗口大小
const pageSize = computed(() => (narrow.value ? 6 : vw.value - panelW.value < 1100 ? 9 : 16));
const pages = computed(() => Math.max(1, Math.ceil(all.value.length / pageSize.value)));
watch(pages, (n) => { if (page.value >= n) page.value = n - 1; });
const gallery = computed(() => (staged.value ? [] : all.value.slice(page.value * pageSize.value, (page.value + 1) * pageSize.value)));
const cols = computed(() => {
  const n = gallery.value.length;
  const wide = vw.value - panelW.value > vh.value;
  if (n <= 1) return 1;
  if (n === 2) return wide ? 2 : 1;
  const c = Math.ceil(Math.sqrt(n));
  return wide ? c : Math.max(2, c - 1);
});
const gridStyle = computed(() => ({ gridTemplateColumns: `repeat(${cols.value}, minmax(0, 1fr))`, gridTemplateRows: `repeat(${Math.ceil(gallery.value.length / cols.value)}, minmax(0, 1fr))` }));
const hidden = computed(() => (staged.value ? all.value.length - strip.value.length - (mainTile.value ? 1 : 0) : 0));

// ---------- 图层：共享屏幕的人摆在共享画面上的摄像头小窗、图片 ----------
// 画面在共享的人这一头合成好再发出去，别人收到的就是合好的那一路：
//   浏览器共享：在独立线程里把屏幕、摄像头、图片画成一张（room.js / compose.worker.js）；
//   客户端共享：客户端把图层真的显示在那台电脑的屏幕上，采集到的屏幕自然带着（native overlay）。
// 这里只管主讲人自己摆：预览里看到的已经是合成后的画面，上面再盖一层透明的框用来拖动、改大小
const board = ref(false); // 用客户端共享时：摆图层期间订阅自己客户端推出去的屏幕当预览
watch(() => st.viaClient, (v) => { if (!v) board.value = false; });
const showBoard = computed(() => st.viaClient && st.layerOk && board.value && !sharer.value);
watch(showBoard, (v) => { previewOwn(v); });
const mainStream = computed(() => screenStream.value || (showBoard.value ? st.ownScreen : null));
// 操作框里的占位字：客户端共享还没收到预览画面时标出是什么；浏览器共享时摄像头没开
const phText = (l) => (st.viaClient ? (st.ownScreen ? '' : l.kind === 'cam' ? '摄像头' : '图片') : l.kind === 'cam' && !st.cam && !st.phoneCam ? '打开摄像头后显示' : '');
const CAM_WHY = {
  unsupported: '那台电脑上的客户端用不了摄像头（程序没有申请摄像头权限，请用正式安装包）',
  denied: '那台电脑没有允许 SuperDesk 使用摄像头：在那台电脑的系统设置 → 隐私里打开',
  none: '那台电脑上没有摄像头',
  busy: '那台电脑的摄像头打不开（可能正被别的程序占用）',
};
watch(() => st.compCam, (v) => { if (CAM_WHY[v]) st.tip = CAM_WHY[v]; });
const canEdit = computed(() => !sharer.value && st.layerOk);
const layers = computed(() => (canEdit.value ? st.scene : []));
const hasCamLayer = computed(() => st.scene.some((l) => l.kind === 'cam'));
const mainEl = ref(null), imgPick = ref(null), selLayer = ref('');
const ar = ref(16 / 9), box = ref({ l: 0, t: 0, w: 0, h: 0 });
function fitBox() {
  const el = mainEl.value;
  if (!el) return;
  const W = el.clientWidth, H = el.clientHeight;
  let w = W, h = W / ar.value;
  if (h > H) { h = H; w = H * ar.value; }
  box.value = { l: (W - w) / 2, t: (H - h) / 2, w, h };
}
function onVidSize(e) { const v = e.target; if (v.videoWidth && v.videoHeight) { ar.value = v.videoWidth / v.videoHeight; fitBox(); } }
let boxWatch = null;
watch(mainEl, (el) => {
  if (boxWatch) { boxWatch.disconnect(); boxWatch = null; }
  if (el) { boxWatch = new ResizeObserver(fitBox); boxWatch.observe(el); fitBox(); }
});
watch(screenStream, (s) => { if (!s) { ar.value = 16 / 9; fitBox(); } });
const boxStyle = computed(() => ({ left: box.value.l + 'px', top: box.value.t + 'px', width: box.value.w + 'px', height: box.value.h + 'px' }));
const layerStyle = (l) => ({ left: l.x * 100 + '%', top: l.y * 100 + '%', width: l.w * 100 + '%', aspectRatio: String(l.kind === 'cam' ? (l.round ? 1 : 16 / 9) : l.ar || 1) });
const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
let drag = null;
function startDrag(e, l, mode) {
  if (!canEdit.value) return;
  e.preventDefault();
  selLayer.value = l.id;
  topLayer(l.id);
  drag = { id: l.id, mode, px: e.clientX, py: e.clientY, x: l.x, y: l.y, w: l.w };
  window.addEventListener('pointermove', onDrag);
  window.addEventListener('pointerup', endDrag, { once: true });
  window.addEventListener('pointercancel', endDrag, { once: true });
}
function onDrag(e) {
  if (!drag || !box.value.w) return;
  const dx = (e.clientX - drag.px) / box.value.w, dy = (e.clientY - drag.py) / box.value.h;
  if (drag.mode === 'move') setLayer(drag.id, { x: clamp(drag.x + dx, 0, Math.max(0, 1 - drag.w)), y: clamp(drag.y + dy, 0, 0.92) });
  else setLayer(drag.id, { w: clamp(drag.w + dx, 0.05, Math.max(0.05, 1 - drag.x)) });
}
function endDrag() { drag = null; window.removeEventListener('pointermove', onDrag); }
// 键盘也能摆：选中后方向键移动，加减号改大小，Delete 去掉
function onLayerKey(e, l) {
  const step = e.shiftKey ? 0.05 : 0.01;
  const d = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, -step], ArrowDown: [0, step] }[e.key];
  if (d) setLayer(l.id, { x: clamp(l.x + d[0], 0, Math.max(0, 1 - l.w)), y: clamp(l.y + d[1], 0, 0.92) });
  else if (e.key === '+' || e.key === '=') setLayer(l.id, { w: clamp(l.w + step, 0.05, Math.max(0.05, 1 - l.x)) });
  else if (e.key === '-') setLayer(l.id, { w: clamp(l.w - step, 0.05, 1) });
  else if (e.key === 'Delete' || e.key === 'Backspace') delLayer(l.id);
  else return;
  e.preventDefault();
}
function toggleCamLayer() {
  const l = st.scene.find((x) => x.kind === 'cam');
  if (l) delLayer(l.id);
  else { addCamLayer(); if (st.viaClient) board.value = true; if (!st.cam && !st.phoneCam && !st.viaClient) st.tip = '摄像头小窗的位置摆好了：打开摄像头后它才出现在画面上'; }
}
function onImgPick(e) {
  const f = e.target.files && e.target.files[0];
  e.target.value = '';
  if (!f) return;
  if (st.viaClient) board.value = true;
  addImgLayer(f);
}

// 告诉连接层现在显示着谁、各要多大的画面（0 最小）
watch([gallery, strip, mainTile], () => {
  const m = new Map();
  const g = gallery.value.length;
  for (const t of gallery.value) if (!t.me) m.set(t.id, g <= 2 ? 2 : g <= 9 ? 1 : 0);
  for (const t of strip.value) if (!t.me) m.set(t.id, 0);
  if (mainTile.value && !mainTile.value.me) m.set(mainTile.value.id, 2);
  setVisible(m);
}, { flush: 'post', immediate: true });

function onTile(t) {
  if (t.me) return;
  if (view.value === 'speaker' && pinned.value === t.id) pinned.value = '';
  else { pinned.value = t.id; if (view.value !== 'speaker' && !screenStream.value) view.value = 'speaker'; }
}

const vStream = {
  mounted(el, b) { el.srcObject = b.value || null; },
  updated(el, b) { if (el.srcObject !== (b.value || null)) el.srcObject = b.value || null; },
  beforeUnmount(el) { el.srcObject = null; },
};
const initial = (s) => Array.from(String(s || '?').trim())[0] || '?';
// 浏览器拦了自动播放时，点一下页面把声音放出来
function unlock() {
  document.querySelectorAll('#meet-audio audio').forEach((a) => { if (a.paused) a.play().catch(() => {}); });
  if (/拦住了声音/.test(st.tip)) st.tip = '';
}
// 共享屏幕：自己账号下有在线的客户端时，先让人选用浏览器还是用客户端
const shareMenu = ref(false);
async function onShare() {
  phoneMenu.value = false;
  if (st.screen || st.viaClient || shareMenu.value) { shareMenu.value = false; if (st.screen || st.viaClient) toggleScreen(); return; }
  const list = await loadShareDevices();
  if (!list.length) return toggleScreen();
  shareMenu.value = true;
}
// 手机当摄像头 / 麦克风：没连时显示二维码，连着时弹出菜单（看状态、断开、再扫一部）
const phoneMenu = ref(false);
const now = ref(Date.now());
let nowTimer = null;
watch(() => st.phoneQr, (q) => { clearInterval(nowTimer); if (q) { now.value = Date.now(); nowTimer = setInterval(() => { now.value = Date.now(); }, 1000); } });
const qrLeft = computed(() => (st.phoneQr ? Math.max(0, Math.round((st.phoneQr.until - now.value) / 1000)) : 0));
const qrSvg = computed(() => {
  if (!st.phoneQr) return '';
  const q = qrcode(0, 'M');
  q.addData(st.phoneQr.url);
  q.make();
  return q.createSvgTag({ cellSize: 4, margin: 3, scalable: true });
});
function onPhone() {
  shareMenu.value = false;
  if (st.phone && !phoneMenu.value) { phoneMenu.value = true; return; }
  phoneMenu.value = false;
  if (!st.phone) showPhoneQr();
}
const phoneLine = computed(() => {
  const p = st.phone;
  if (!p) return '';
  if (p.lost) return '手机断开了，正在等它连回来';
  const used = [p.cam && '摄像头', p.mic && '麦克风'].filter(Boolean).join('、');
  return (p.label || '手机') + (p.bg ? '：切到了后台，画面暂停了' : used ? '：正在用它的' + used : '：已连上，还没有开始推');
});
function pickShare(d) { shareMenu.value = false; if (d) shareVia(d); else toggleScreen(); }
// 录制：只有主持人能开停；开之前说清楚录什么、谁能看
function onRecord() {
  if (st.rec.on) { if (confirm('停止录制？会后会合成一个视频，只有发起会议的账号能在“我的录像”里看。')) toggleRecord(); return; }
  if (confirm('开始录制？\n\n会录下屏幕共享和所有人的声音（不录摄像头），所有人都会看到“录制中”。\n会后合成一个视频，只有发起会议的账号能在“我的录像”里看，默认保留 30 天。')) toggleRecord();
}
const recNow = ref(Date.now());
let recTick = null;
watch(() => st.rec.on, (on) => { clearInterval(recTick); recTick = on ? setInterval(() => { recNow.value = Date.now(); }, 1000) : null; recNow.value = Date.now(); }, { immediate: true });
const recFor = computed(() => (st.rec.on && st.rec.since ? fmtDur((recNow.value - st.rec.since) / 1000) : ''));
function onEnd() { if (confirm('结束会议？所有人都会被请出去。')) endAll(); }
function onGive(t) { if (confirm(`把主持人转让给 ${t.name}？你会变回普通成员。`)) { giveHost(t.id); openRow.value = ''; } }
function onKick(t) { if (confirm(`请 ${t.name} 离开会议？`)) kick(t.id); }
function onMuteAll() { if (confirm('把所有人静音？')) muteAll(); }
const warnLeave = (e) => { if (st.phase === 'room') { e.preventDefault(); e.returnValue = ''; } };

// ---------- 聊天 ----------
const draft = ref(''), chatBox = ref(null);
async function doSend() { const t = draft.value; if (!t.trim()) return; draft.value = ''; if (!(await sendChat(t))) draft.value = t; }
const hhmm = (t) => { const d = new Date(t); return String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0'); };
watch(() => [st.chat.length, panel.value], () => { if (panel.value === 'chat') nextTick(() => { const b = chatBox.value; if (b) b.scrollTop = b.scrollHeight; }); });

onMounted(() => {
  window.addEventListener('hashchange', onHash);
  window.addEventListener('resize', onResize);
  window.addEventListener('beforeunload', warnLeave);
  onHash();
});
onBeforeUnmount(() => {
  window.removeEventListener('hashchange', onHash);
  window.removeEventListener('resize', onResize);
  window.removeEventListener('beforeunload', warnLeave);
  endDrag();
  clearInterval(recTick); clearInterval(recPoll);
  if (boxWatch) boxWatch.disconnect();
});
</script>

<template>
  <!-- 没带房间号 -->
  <main v-if="st.phase === 'home'" class="door">
    <div class="box">
      <h1>SuperDesk 会议</h1>
      <p v-if="st.err" class="err" role="alert">{{ st.err }}</p>
      <form class="sec" @submit.prevent="goCode">
        <label for="m-code">加入会议</label>
        <div class="line">
          <input id="m-code" v-model="code" placeholder="房间号或会议链接" autocomplete="off" autocapitalize="off" spellcheck="false">
          <button class="btn pri" :disabled="!code.trim()">加入</button>
        </div>
      </form>
      <form v-if="st.logged" class="sec" @submit.prevent="doCreate">
        <label for="m-title">发起会议</label>
        <input id="m-title" v-model="title" placeholder="会议名称（可不填）" maxlength="60" autocomplete="off">
        <div class="line">
          <input v-model="newPass" placeholder="会议密码（可不设）" maxlength="40" autocomplete="off" aria-label="会议密码">
          <button class="btn pri" :disabled="st.busy">发起</button>
        </div>
      </form>
      <p v-else class="hint">发起会议要先<a :href="loginUrl">登录账号</a>；参加别人的会议不用登录。</p>

      <section v-if="st.logged && st.mine" class="sec mine">
        <label>我的会议</label>
        <div class="mrow">
          <div class="mt"><b>个人会议室</b><span class="mono">{{ fmtNo(st.mine.personal.id) }}</span><span v-if="st.mine.personal.live" class="live">{{ st.mine.personal.live }} 人在开</span></div>
          <button class="btn sm" @click="copyOf(st.mine.personal.id)">{{ copiedId === st.mine.personal.id ? '已复制' : '复制链接' }}</button>
          <button class="btn sm pri" @click="enterRoom(st.mine.personal.id)">进入</button>
        </div>
        <div v-for="m in st.mine.list" :key="m.id" class="mrow">
          <div class="mt"><b>{{ m.title }}</b><span>{{ fmtWhen(m.start) }} · {{ m.minutes }} 分钟 · <span class="mono">{{ fmtNo(m.id) }}</span>{{ m.pass ? ' · 有密码' : '' }}</span><span v-if="m.live" class="live">{{ m.live }} 人在开</span></div>
          <button class="btn sm" @click="copyOf(m.id)">{{ copiedId === m.id ? '已复制' : '复制链接' }}</button>
          <button class="btn sm" @click="onDelMeeting(m)">删除</button>
          <button class="btn sm pri" @click="enterRoom(m.id)">进入</button>
        </div>
        <button v-if="!schedOpen" class="btn sm add" @click="schedOpen = true">预约会议</button>
        <form v-else class="sched" @submit.prevent="doSched">
          <input v-model="sched.title" placeholder="会议名称（可不填）" maxlength="60" autocomplete="off" aria-label="会议名称">
          <div class="line">
            <input v-model="sched.when" type="datetime-local" required aria-label="开始时间">
            <select v-model.number="sched.minutes" aria-label="时长">
              <option :value="30">30 分钟</option><option :value="60">1 小时</option><option :value="90">1.5 小时</option><option :value="120">2 小时</option><option :value="180">3 小时</option>
            </select>
          </div>
          <input v-model="sched.pass" placeholder="会议密码（可不设）" maxlength="40" autocomplete="off" aria-label="会议密码">
          <label class="chk"><input v-model="sched.waiting" type="checkbox"> 开等候室（放行后才能进）</label>
          <div class="line"><button class="btn pri">保存</button><button type="button" class="btn" @click="schedOpen = false">取消</button></div>
        </form>
      </section>

      <section v-if="st.logged && st.recs && st.recs.list.length" class="sec mine">
        <label>我的录像</label>
        <div v-for="r in st.recs.list" :key="r.id" class="mrow rec">
          <div class="mt">
            <b>{{ r.title }}</b>
            <span>{{ fmtWhen(r.startedAt) }} · {{ fmtDur(r.duration) }}{{ r.status === 'ready' ? ' · ' + fmtSize(r.size) : '' }}{{ r.video ? '' : ' · 只有声音' }}{{ r.speakers.length ? ' · ' + r.speakers.join('、') : '' }}</span>
            <span v-if="r.status !== 'ready'" :class="r.status === 'failed' ? 'bad' : 'live'">{{ REC_STATUS[r.status] || r.status }}{{ r.status === 'composing' ? ` ${r.progress}%` : '' }}{{ r.error ? '：' + r.error : '' }}</span>
            <span v-else-if="r.note" class="muted2">{{ r.note }}</span>
            <span class="muted2">
              保留到 {{ fmtDay(r.expiresAt) }}（
              <select :value="r.keepDays" aria-label="保留天数" @change="setRecordingKeep(r.id, +$event.target.value)">
                <option v-for="d in [...new Set([...keepOpts, r.keepDays])].sort((a, b) => a - b)" :key="d" :value="d">{{ d }} 天</option>
              </select>）
              <template v-if="r.share"> · 已分享<button class="lnk" @click="onUnshare(r)">收回</button></template>
            </span>
          </div>
          <button v-if="r.status === 'failed'" class="btn sm" @click="retryRecording(r.id)">重试</button>
          <button class="btn sm" :disabled="r.status === 'recording'" @click="onDelRec(r)">删除</button>
          <button v-if="r.status === 'ready'" class="btn sm" @click="onShareRec(r)">{{ copiedRec === r.id ? '已复制' : r.share ? '复制分享链接' : '生成分享链接' }}</button>
          <button v-if="r.status === 'ready'" class="btn sm pri" @click="onPlay(r)">播放</button>
        </div>
      </section>
    </div>
    <div v-if="playing" class="qr-wrap" @click.self="playing = null">
      <div class="player" role="dialog" :aria-label="playing.title">
        <div class="ph"><strong>{{ playing.title }}</strong><button class="x" aria-label="关闭" @click="playing = null"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button></div>
        <video :src="playing.url" controls autoplay playsinline preload="metadata"></video>
      </div>
    </div>
  </main>

  <!-- 进门前 -->
  <main v-else-if="st.phase === 'lobby'" class="door">
    <form class="box" @submit.prevent="doJoin">
      <h1>{{ st.title }}</h1>
      <p class="hint">{{ st.start ? `预约在 ${fmtWhen(st.start)} 开始 · ` : '' }}{{ st.count ? `已有 ${st.count} 人在会议里` : '还没有人进来' }}</p>
      <p v-if="st.err" class="err" role="alert">{{ st.err }}</p>
      <p v-if="st.recLobby" class="rec-note" role="note"><span class="dot"></span>这场会议正在录制：进去后你的声音和你共享的屏幕会被录下来（不录摄像头）。</p>
      <div class="sec">
        <label for="m-name">你的名字</label>
        <input id="m-name" v-model="name" :placeholder="st.logged ? '别人看到的名字（不填就用账号名）' : '别人看到的名字'" maxlength="30" autocomplete="name">
      </div>
      <div v-if="st.needPass" class="sec">
        <label for="m-pass">会议密码</label>
        <input id="m-pass" v-model="pass" type="password" maxlength="40" autocomplete="off">
      </div>
      <div class="checks">
        <label><input v-model="wantMic" type="checkbox"> 进入时打开麦克风</label>
        <label><input v-model="wantCam" type="checkbox"> 进入时打开摄像头</label>
      </div>
      <button class="btn pri big" :disabled="st.busy || (!name.trim() && !st.logged)">{{ st.busy ? '正在进入…' : '进入会议' }}</button>
    </form>
  </main>

  <!-- 等主持人放行 -->
  <main v-else-if="st.phase === 'waiting'" class="door">
    <div class="box center">
      <h1>{{ st.title }}</h1>
      <p class="hint" role="status">已经告诉主持人了，等对方让你进入…</p>
      <div class="line center"><button class="btn" @click="leave">不等了</button></div>
    </div>
  </main>

  <!-- 结束了 -->
  <main v-else-if="st.phase === 'ended'" class="door">
    <div class="box center">
      <h1>{{ st.ended }}</h1>
      <div class="line center">
        <button class="btn pri" @click="again">重新进入</button>
        <a class="btn" :href="loginUrl">回控制台</a>
      </div>
    </div>
  </main>

  <!-- 会议中 -->
  <div v-else class="meet" @click="unlock(); shareMenu = false; phoneMenu = false">
    <header class="top">
      <svg v-if="st.settings.lock" class="ic" viewBox="0 0 24 24" aria-label="会议已锁定" v-html="IC.lock"></svg>
      <strong class="ttl">{{ st.title }}</strong>
      <span class="muted">{{ all.length }} 人</span>
      <button v-if="st.rec.on" class="recbadge" :disabled="!iAmHost" :title="iAmHost ? '停止录制' : `${st.rec.by || '主持人'}在录制这场会议：屏幕共享和所有人的声音`" :aria-label="'录制中 ' + recFor" @click="onRecord"><span class="dot"></span>录制中 {{ recFor }}</button>
      <span class="grow"></span>
      <div v-if="!screenStream" class="seg" role="group" aria-label="视图">
        <button :class="{ on: view === 'gallery' }" :aria-pressed="view === 'gallery'" @click="setView('gallery')"><svg class="ic" viewBox="0 0 24 24" v-html="IC.grid"></svg><span>画廊</span></button>
        <button :class="{ on: view === 'speaker' }" :aria-pressed="view === 'speaker'" @click="setView('speaker')"><svg class="ic" viewBox="0 0 24 24" v-html="IC.speaker"></svg><span>演讲者</span></button>
      </div>
      <button class="btn sm" @click="copyLink"><svg class="ic" viewBox="0 0 24 24" v-html="IC.link"></svg><span>{{ copied ? '已复制' : '复制会议链接' }}</span></button>
    </header>
    <p v-if="st.reconnecting" class="tip" role="status">连接断了，正在重新连接…</p>
    <p v-else-if="st.tip" class="tip" role="status">{{ st.tip }}<button class="x" aria-label="关闭提示" @click.stop="st.tip = ''"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button></p>
    <p v-if="iAmMod && st.waiting.length && panel !== 'people'" class="tip info" role="status">
      {{ st.waiting.length === 1 ? `${st.waiting[0].name} 在等着进入会议` : `${st.waiting.length} 个人在等着进入会议` }}
      <span class="grow"></span>
      <button class="btn sm" @click="admit()">{{ st.waiting.length === 1 ? '让他进来' : '都放进来' }}</button>
      <button class="btn sm" @click="togglePanel('people')">查看</button>
    </p>

    <!-- 手机扫码：二维码里是一次性的手机码，5 分钟内有效 -->
    <div v-if="st.phoneQr" class="qr-wrap" @click.self="hidePhoneQr">
      <div class="qr-box" role="dialog" aria-label="用手机当摄像头、麦克风">
        <button class="x qr-x" aria-label="关闭" @click="hidePhoneQr"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button>
        <h3>用手机当摄像头、麦克风</h3>
        <p class="muted">用手机的相机或浏览器扫这个码，在手机上点“开始”。别人看到、听到的仍然是你（{{ st.name || '我' }}），手机不另占一个参会名额。</p>
        <div v-if="qrLeft" class="qr" v-html="qrSvg"></div>
        <div v-else class="qr qr-old"><button class="btn" @click="showPhoneQr">二维码过期了，点这里换一个</button></div>
        <p v-if="st.phoneQr.warn" class="qr-warn">{{ st.phoneQr.warn }}</p>
        <p class="muted small">{{ qrLeft ? `${Math.floor(qrLeft / 60)}:${String(qrLeft % 60).padStart(2, '0')} 内有效，只能扫一次` : '' }}<br>扫不了可以在手机浏览器里打开：<span class="sel-text qr-url">{{ st.phoneQr.url }}</span></p>
        <p class="muted small">电脑开着外放时用手机的麦克风会有回声，可以只用手机的摄像头，或者戴耳机。</p>
      </div>
    </div>

    <p v-if="st.viaClient" class="tip info" role="status">你的客户端正在把屏幕共享到会议里<span class="grow"></span><label class="chk"><input type="checkbox" :checked="st.shareCtl" @change="setShareControl($event.target.checked)"> 允许别人请求控制这台电脑</label><button v-if="canEdit" class="btn sm" :aria-pressed="board" @click="board = !board">{{ board ? '收起图层' : '摆图层' }}</button><button class="btn sm" @click="toggleScreen">停止共享</button></p>

    <div class="body">
      <section class="stage" :class="{ staged }">
        <!-- 主区域：共享的屏幕，或者演讲者视图里放大的那个人 -->
        <div v-if="screenStream || showBoard" ref="mainEl" class="main" @pointerdown="selLayer = ''">
          <video v-if="mainStream" v-stream="mainStream" class="fit" autoplay playsinline muted @loadedmetadata="onVidSize" @resize="onVidSize"></video>
          <div v-else class="board" :style="boxStyle"><span>正在取那台电脑的画面…图层按这里的位置显示在那台电脑的屏幕上</span></div>
          <!-- 图层的操作框：画面本身已经合成在上面那一路里，这里只是透明的框，用来拖动、改大小、去掉 -->
          <div v-if="layers.length" class="layers" :style="boxStyle">
            <div
              v-for="l in layers" :key="l.id" class="layer" :class="[l.kind, { round: l.round, edit: canEdit, sel: selLayer === l.id }]" :style="layerStyle(l)"
              :tabindex="canEdit ? 0 : undefined" :role="canEdit ? 'group' : undefined" :aria-label="canEdit ? (l.kind === 'cam' ? '摄像头小窗' : '图片') + '图层：拖动或用方向键移动，加减号改大小，Delete 去掉' : undefined"
              @pointerdown.stop="startDrag($event, l, 'move')" @focus="canEdit && (selLayer = l.id)" @keydown="canEdit && onLayerKey($event, l)"
            >
              <div v-if="phText(l)" class="ph">{{ phText(l) }}</div>
              <template v-if="canEdit">
                <button class="lbtn lx" title="去掉这个图层" aria-label="去掉这个图层" @pointerdown.stop @click.stop="delLayer(l.id)"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button>
                <button v-if="l.kind === 'cam'" class="lbtn lr" :title="l.round ? '改成方形' : '改成圆形'" :aria-label="l.round ? '改成方形' : '改成圆形'" @pointerdown.stop @click.stop="setLayer(l.id, { round: !l.round })"><svg class="ic" viewBox="0 0 24 24"><rect v-if="l.round" x="5" y="5" width="14" height="14" rx="2" /><circle v-else cx="12" cy="12" r="7" /></svg></button>
                <span class="lh" title="拖动改大小" @pointerdown.stop="startDrag($event, l, 'size')"></span>
              </template>
            </div>
          </div>
          <div v-if="canEdit" class="ltools" @pointerdown.stop>
            <button class="btn sm" :aria-pressed="hasCamLayer" @click="toggleCamLayer"><svg class="ic" viewBox="0 0 24 24" v-html="IC.cam"></svg><span>{{ hasCamLayer ? '去掉摄像头小窗' : '摄像头小窗' }}</span></button>
            <button class="btn sm" @click="imgPick && imgPick.click()"><span>加图片</span></button>
            <input ref="imgPick" type="file" accept="image/png,image/jpeg,image/webp,image/gif" hidden @change="onImgPick">
          </div>
          <span class="tag">{{ screenStream ? screenName + ' 的屏幕' : '你的客户端推出去的画面' }}</span>
          <button v-if="sharer && sharer.ctl" class="btn sm unpin" title="对方在电脑上点了接受后，你就能操作那台电脑" @click="requestControl(sharer)">请求控制</button>
        </div>
        <div v-else-if="mainTile" class="main tile" :class="{ speaking: st.speaker === mainTile.id && !mainTile.muted }">
          <video v-if="mainTile.cam" v-stream="mainTile.cam" class="fit" :class="{ mirror: mainTile.mirror }" autoplay playsinline muted></video>
          <div v-else class="avatar" aria-hidden="true">{{ initial(mainTile.name) }}</div>
          <span class="tag">
            <svg v-if="mainTile.muted" class="ic off" viewBox="0 0 24 24" v-html="IC.micOff"></svg>
            {{ mainTile.name }}{{ mainTile.me ? '（我）' : '' }}{{ mainTile.host ? ' · 主持人' : '' }}
          </span>
          <button v-if="pinned === mainTile.id" class="btn sm unpin" @click="pinned = ''">取消固定</button>
        </div>

        <div v-if="staged" class="strip">
          <button v-for="t in strip" :key="t.id" class="tile" :class="{ speaking: st.speaker === t.id && !t.muted }" :disabled="t.me || !!screenStream" :title="t.me || screenStream ? '' : '放大看这个人'" @click="onTile(t)">
            <video v-if="t.cam" v-stream="t.cam" :class="{ mirror: t.mirror }" autoplay playsinline muted></video>
            <span v-else class="avatar" aria-hidden="true">{{ initial(t.name) }}</span>
            <span class="tag">
              <svg v-if="t.hand" class="ic hand" viewBox="0 0 24 24" v-html="IC.hand"></svg>
              <svg v-if="t.muted" class="ic off" viewBox="0 0 24 24" v-html="IC.micOff"></svg>
              {{ t.name }}{{ t.me ? '（我）' : '' }}
            </span>
          </button>
          <button v-if="hidden > 0" class="more" @click="togglePanel('people')">还有 {{ hidden }} 人</button>
        </div>

        <!-- 画廊 -->
        <div v-else class="grid" :style="gridStyle">
          <button v-for="t in gallery" :key="t.id" class="tile" :class="{ speaking: st.speaker === t.id && !t.muted }" :disabled="t.me" :title="t.me ? '' : '放大看这个人'" @click="onTile(t)">
            <video v-if="t.cam" v-stream="t.cam" :class="{ mirror: t.mirror }" autoplay playsinline muted></video>
            <span v-else class="avatar" aria-hidden="true">{{ initial(t.name) }}</span>
            <span class="tag">
              <svg v-if="t.hand" class="ic hand" viewBox="0 0 24 24" v-html="IC.hand"></svg>
              <svg v-if="t.muted" class="ic off" viewBox="0 0 24 24" v-html="IC.micOff"></svg>
              {{ t.name }}{{ t.me ? '（我）' : '' }}{{ t.host ? ' · 主持人' : '' }}
            </span>
          </button>
        </div>
        <div v-if="!staged && pages > 1" class="pager">
          <button class="x" aria-label="上一页" :disabled="page === 0" @click="page--"><svg class="ic" viewBox="0 0 24 24" v-html="IC.left"></svg></button>
          <span>{{ page + 1 }} / {{ pages }}</span>
          <button class="x" aria-label="下一页" :disabled="page >= pages - 1" @click="page++"><svg class="ic" viewBox="0 0 24 24" v-html="IC.right"></svg></button>
        </div>
      </section>

      <!-- 成员 -->
      <aside v-if="panel === 'people'" class="side" aria-label="参会者">
        <div class="ph"><strong>参会者（{{ all.length }}）</strong><button class="x" aria-label="关闭" @click="togglePanel('people')"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button></div>
        <div class="scroll">
          <template v-if="iAmMod && st.waiting.length">
            <div class="sub">等着进入（{{ st.waiting.length }}）<button v-if="st.waiting.length > 1" class="btn sm" @click="admit()">都放进来</button></div>
            <ul>
              <li v-for="w in st.waiting" :key="w.id">
                <span class="nm">{{ w.name }}</span>
                <button class="btn sm pri" @click="admit(w.id)">准入</button>
                <button class="btn sm" @click="deny(w.id)">拒绝</button>
              </li>
            </ul>
            <div class="sub">会议中</div>
          </template>
          <ul>
            <li v-for="t in all" :key="t.id" :class="{ wrap: openRow === t.id }">
              <span class="nm">{{ t.name }}{{ t.me ? '（我）' : '' }}</span>
              <span v-if="t.host" class="muted">主持人</span>
              <span v-else-if="t.cohost" class="muted">联席主持人</span>
              <button v-if="t.hand && iAmMod && !t.me" class="x" title="放下他的手" aria-label="放下他的手" @click="lowerHand(t.id)"><svg class="ic hand" viewBox="0 0 24 24" v-html="IC.hand"></svg></button>
              <svg v-else-if="t.hand" class="ic hand" viewBox="0 0 24 24" aria-label="举着手" v-html="IC.hand"></svg>
              <svg class="ic" :class="{ off: t.muted }" viewBox="0 0 24 24" :aria-label="t.muted ? '静音中' : '开着麦'" v-html="t.muted ? IC.micOff : IC.mic"></svg>
              <button v-if="iAmMod && !t.me && (iAmHost || !t.muted || (!t.host && !t.cohost))" class="btn sm" :aria-expanded="openRow === t.id" @click="openRow = openRow === t.id ? '' : t.id">管理</button>
              <div v-if="openRow === t.id && iAmMod && !t.me" class="acts">
                <button v-if="!t.muted" class="btn sm" @click="mutePeer(t.id)">静音</button>
                <button v-if="iAmHost || (!t.host && !t.cohost)" class="btn sm" @click="onKick(t)">请出</button>
                <button v-if="iAmHost" class="btn sm" @click="setCohost(t.id, !t.cohost)">{{ t.cohost ? '取消联席主持人' : '设为联席主持人' }}</button>
                <button v-if="iAmHost" class="btn sm" @click="onGive(t)">转让主持人</button>
              </div>
            </li>
          </ul>
        </div>
        <div v-if="iAmMod" class="host">
          <button class="btn sm" @click="onMuteAll">全员静音</button>
          <button v-if="iAmHost && (st.canRecord || st.rec.on)" class="btn sm" :class="{ danger: st.rec.on }" :disabled="st.recBusy" @click="onRecord">{{ st.rec.on ? '停止录制' : '开始录制' }}</button>
          <span v-else-if="iAmHost" class="muted">这台服务器不能录制（没装 FFmpeg 或没开录制）</span>
          <label><input type="checkbox" :checked="st.settings.allowUnmute" @change="setSetting('allowUnmute', $event.target.checked)"> 允许成员自己解除静音</label>
          <label><input type="checkbox" :checked="st.settings.muteOnJoin" @change="setSetting('muteOnJoin', $event.target.checked)"> 进入会议时静音</label>
          <label><input type="checkbox" :checked="st.settings.waiting" @change="setSetting('waiting', $event.target.checked)"> 等候室（放行后才能进）</label>
          <label><input type="checkbox" :checked="st.settings.lock" @change="setSetting('lock', $event.target.checked)"> 锁定会议（不再进人）</label>
        </div>
      </aside>

      <!-- 聊天 -->
      <aside v-else-if="panel === 'chat'" class="side" aria-label="聊天">
        <div class="ph"><strong>聊天</strong><button class="x" aria-label="关闭" @click="togglePanel('chat')"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button></div>
        <div ref="chatBox" class="scroll msgs" aria-live="polite">
          <p v-if="!st.chat.length" class="empty">还没有消息。消息只发给现在在场的人，服务器不保存。</p>
          <div v-for="(m, i) in st.chat" :key="i" class="msg" :class="{ mine: m.me }">
            <div class="mh">{{ m.me ? '我' : m.name }} <time>{{ hhmm(m.t) }}</time></div>
            <div class="mt sel-text">{{ m.text }}</div>
          </div>
        </div>
        <form class="send" @submit.prevent="doSend">
          <input v-model="draft" placeholder="发给所有人" maxlength="500" autocomplete="off" aria-label="消息">
          <button class="x pri" aria-label="发送" :disabled="!draft.trim()"><svg class="ic" viewBox="0 0 24 24" v-html="IC.send"></svg></button>
        </form>
      </aside>
    </div>

    <footer class="bar">
      <button class="ctl" :class="{ off: !micOn }" :disabled="st.micBusy" :title="ph && ph.mic ? '用的是手机的麦克风' : ''" @click="toggleMic">
        <svg class="ic" viewBox="0 0 24 24" v-html="micOn ? IC.mic : IC.micOff"></svg><span>{{ micOn ? '静音' : narrow ? '开麦' : '开麦克风' }}</span>
      </button>
      <button class="ctl" :class="{ off: !camOn }" :disabled="st.camBusy" :title="ph && ph.cam ? '用的是手机的摄像头，关掉后在手机上能再打开' : ''" @click="toggleCam">
        <svg class="ic" viewBox="0 0 24 24" v-html="camOn ? IC.cam : IC.camOff"></svg><span>{{ narrow ? (camOn ? '关视频' : '开视频') : camOn ? '关摄像头' : '开摄像头' }}</span>
      </button>
      <div class="ctl-wrap">
        <button class="ctl" :class="{ on: !!ph, warn: st.phone && (st.phone.lost || st.phone.bg) }" :aria-expanded="phoneMenu" title="用手机当摄像头、麦克风" @click.stop="onPhone">
          <svg class="ic" viewBox="0 0 24 24" v-html="IC.phone"></svg><span>{{ st.phone ? '手机' : narrow ? '用手机' : '用手机当摄像头' }}</span>
        </button>
        <div v-if="phoneMenu && st.phone" class="menu" role="menu" @click.stop>
          <p class="menu-line">{{ phoneLine }}</p>
          <button v-if="ph && ph.cam" role="menuitem" @click="phoneOff('cam'); phoneMenu = false"><b>关掉手机的摄像头</b><span>在手机上能再打开</span></button>
          <button v-if="ph && ph.mic" role="menuitem" @click="phoneOff('mic'); phoneMenu = false"><b>不用手机的麦克风</b><span>回到电脑上自己开麦克风</span></button>
          <button role="menuitem" @click="phoneOff(); phoneMenu = false"><b>断开手机</b><span>手机上的页面跟着结束</span></button>
          <button role="menuitem" @click="phoneMenu = false; showPhoneQr()"><b>换一部手机</b><span>显示新的二维码，新扫的顶替现在这部</span></button>
        </div>
      </div>
      <div v-if="canShare() || st.logged" class="ctl-wrap">
        <button class="ctl" :class="{ on: !!st.screen || st.viaClient }" :disabled="st.screenBusy" :aria-expanded="shareMenu" @click.stop="onShare">
          <svg class="ic" viewBox="0 0 24 24" v-html="IC.screen"></svg><span>{{ narrow ? (st.screen || st.viaClient ? '停共享' : '共享') : st.screen || st.viaClient ? '停止共享' : '共享屏幕' }}</span>
        </button>
        <div v-if="shareMenu" class="menu" role="menu" @click.stop>
          <button v-if="canShare()" role="menuitem" @click="pickShare(null)"><b>用浏览器共享</b><span>选一个屏幕、窗口或标签页</span></button>
          <button v-for="d in st.shareDevices" :key="d.id" role="menuitem" @click="pickShare(d)"><b>用客户端共享：{{ d.name }}</b><span>整块屏幕，文字更清楚，带系统声音；要在那台电脑上点允许</span></button>
        </div>
      </div>
      <button class="ctl" :class="{ on: st.hand }" :aria-pressed="st.hand" @click="toggleHand">
        <svg class="ic" viewBox="0 0 24 24" v-html="IC.hand"></svg><span>{{ st.hand ? (narrow ? '放下' : '放下手') : '举手' }}</span>
      </button>
      <button class="ctl" :class="{ on: panel === 'people' }" @click="togglePanel('people')">
        <svg class="ic" viewBox="0 0 24 24" v-html="IC.people"></svg><span>{{ narrow ? '成员' : '参会者' }}</span>
        <b v-if="(iAmMod && st.waiting.length) || hands" class="badge">{{ (iAmMod ? st.waiting.length : 0) + hands }}</b>
      </button>
      <button class="ctl" :class="{ on: panel === 'chat' }" @click="togglePanel('chat')">
        <svg class="ic" viewBox="0 0 24 24" v-html="IC.chat"></svg><span>聊天</span>
        <b v-if="st.unread" class="badge">{{ st.unread > 99 ? '99+' : st.unread }}</b>
      </button>
      <button class="ctl bad" @click="leave">
        <svg class="ic" viewBox="0 0 24 24" v-html="IC.leave"></svg><span>离开</span>
      </button>
      <button v-if="iAmHost" class="ctl" @click="onEnd"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg><span>{{ narrow ? '结束' : '结束会议' }}</span></button>
    </footer>
  </div>
</template>

<style>
#app{height:100%}
.ic{width:18px;height:18px;fill:none;stroke:currentColor;stroke-width:1.8;stroke-linecap:round;stroke-linejoin:round;flex:none}
.btn{display:inline-flex;align-items:center;justify-content:center;gap:6px;height:38px;padding:0 16px;border-radius:9px;border:1px solid var(--line);background:var(--card2);color:var(--fg);font:inherit;font-weight:500;cursor:pointer;text-decoration:none;white-space:nowrap}
.btn:hover{background:var(--hover)}
.btn:disabled{opacity:.5;cursor:default}
.btn.pri{background:var(--brand);border-color:var(--brand);color:#fff}
.btn.pri:hover:not(:disabled){background:#B8333B}
.btn.sm{height:30px;padding:0 10px;font-size:12.5px;border-radius:8px}
.btn.big{height:44px;width:100%;font-size:15px}
:focus-visible{outline:2px solid var(--gold);outline-offset:2px}

.door{min-height:100%;display:flex;align-items:center;justify-content:center;padding:24px 16px}
.box{width:100%;max-width:440px;background:var(--card);border:1px solid var(--line);border-radius:14px;padding:26px 24px;display:flex;flex-direction:column;gap:16px}
.box.center{text-align:center}
.box h1{margin:0;font-size:19px;font-weight:600;overflow-wrap:anywhere}
.sec{display:flex;flex-direction:column;gap:8px}
.sec label{font-size:12.5px;color:var(--muted)}
.line{display:flex;gap:8px}
.line.center{justify-content:center}
.line input{flex:1;min-width:0}
.door input:not([type=checkbox]){height:38px;padding:0 12px;border-radius:9px;border:1px solid var(--line);background:var(--input);color:var(--fg);font:inherit;width:100%}
.door input::placeholder{color:var(--ph)}
.checks{display:flex;flex-direction:column;gap:8px;font-size:13.5px}
.checks label{display:flex;align-items:center;gap:8px;cursor:pointer}
.checks input,.host input{width:16px;height:16px;accent-color:var(--brand);flex:none}
.mine{border-top:1px solid var(--line);padding-top:16px}
.mrow{display:flex;align-items:center;gap:6px;padding:8px 10px;border:1px solid var(--line);border-radius:10px;background:var(--card2)}
.mrow .mt{flex:1;min-width:0;display:flex;flex-direction:column;gap:1px;font-size:12.5px;color:var(--muted)}
.mrow .mt b{color:var(--fg);font-size:13.5px;font-weight:600;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mrow .live{color:var(--ok)}
.mrow .bad{color:var(--err,#f07070)}
.mrow .muted2{color:var(--muted);font-size:12px}
.mrow.rec{flex-wrap:wrap}
.mrow.rec select{font-size:12px;padding:0 2px;background:transparent;color:inherit;border:none}
.lnk{background:none;border:none;color:var(--accent,#5b9dff);cursor:pointer;font-size:12px;padding:0 4px}
.player{background:#111;border-radius:12px;padding:10px;width:min(960px,96vw);display:flex;flex-direction:column;gap:8px}
.player .ph{display:flex;align-items:center;gap:8px;color:#eee}
.player .ph strong{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.player video{width:100%;max-height:80vh;background:#000;border-radius:8px}
.rec-note{display:flex;align-items:center;gap:8px;margin:0 0 12px;padding:8px 12px;border-radius:9px;background:rgba(229,57,53,.12);color:#e53935;font-size:13px;line-height:1.5}
.dot{display:inline-block;width:8px;height:8px;border-radius:50%;background:#e53935;flex:none}
.recbadge{display:inline-flex;align-items:center;gap:6px;padding:3px 10px;border-radius:999px;border:none;background:#e53935;color:#fff;font-size:12.5px;font-weight:600;white-space:nowrap;font-variant-numeric:tabular-nums;cursor:pointer}
.recbadge:disabled{cursor:default;opacity:1}
.recbadge .dot{background:#fff;animation:recblink 1.6s infinite}
@keyframes recblink{50%{opacity:.25}}
.btn.danger{color:#e53935}
.btn.add{align-self:flex-start}
.sched{display:flex;flex-direction:column;gap:8px}
.door select{height:38px;padding:0 8px;border-radius:9px;border:1px solid var(--line);background:var(--input);color:var(--fg);font:inherit}
.chk{display:flex;align-items:center;gap:8px;font-size:13px;cursor:pointer;white-space:nowrap}
.chk input{width:16px;height:16px;accent-color:var(--brand);flex:none}
.hint{margin:0;color:var(--muted);font-size:13px;line-height:1.7}
.hint a{color:var(--gold)}
.err{margin:0;padding:9px 12px;border-radius:9px;background:color-mix(in srgb,var(--bad) 14%,transparent);color:var(--bad);font-size:13px}

/* 会议中一律深色：画面在深底上才看得清 */
.meet{height:100%;display:flex;flex-direction:column;background:#0b0d11;color:#e8ebef}
.top{display:flex;align-items:center;gap:10px;padding:10px 14px;min-height:50px}
.top .ttl{font-size:15px;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
.top .muted,.side .muted{color:#8d96a3;white-space:nowrap}
.meet .btn{background:#1d222a;border-color:#2a313b;color:#e8ebef}
.meet .btn:hover{background:#262c36}
.meet .btn.pri{background:#A32931;border-color:#A32931;color:#fff}
.seg{display:flex;border:1px solid #2a313b;border-radius:8px;overflow:hidden;flex:none}
.seg button{display:flex;align-items:center;gap:5px;height:28px;padding:0 9px;border:0;background:#14181e;color:#8d96a3;font:inherit;font-size:12.5px;cursor:pointer}
.seg button.on{background:#2a313b;color:#fff}
.seg .ic{width:15px;height:15px}
.tip{margin:0 14px 8px;padding:8px 8px 8px 12px;min-height:44px;border-radius:9px;background:#3a2d10;color:#f5c46a;font-size:13px;display:flex;align-items:center;gap:8px}
.tip.info{background:#16283f;color:#9cc4ff}
.tip .x{margin-left:auto}
.x{display:inline-flex;align-items:center;justify-content:center;width:28px;height:28px;border:0;border-radius:7px;background:transparent;color:inherit;cursor:pointer;flex:none}
.x:hover:not(:disabled){background:rgba(255,255,255,.1)}
.x:disabled{opacity:.35;cursor:default}
.x.pri{background:#A32931;color:#fff;width:34px;height:34px;border-radius:9px}

.body{flex:1;min-height:0;display:flex;gap:8px;padding:0 8px}
.stage{flex:1;min-width:0;min-height:0;display:flex;flex-direction:column;gap:8px;position:relative}
.stage.staged{flex-direction:row}
.grid{flex:1;min-height:0;display:grid;gap:8px}
.main{flex:1;min-width:0;min-height:0;position:relative;background:#000;border-radius:12px;overflow:hidden}
.main.tile{background:#171b22}
.main video.fit{object-fit:contain}
.strip{flex:none;width:200px;display:flex;flex-direction:column;gap:8px;overflow:hidden}
.strip .tile{flex:none;aspect-ratio:16/9;width:100%}
.more{flex:none;height:32px;border:1px dashed #2a313b;border-radius:9px;background:transparent;color:#8d96a3;font:inherit;font-size:12.5px;cursor:pointer}
.more:hover{color:#e8ebef;border-color:#8d96a3}
.tile{position:relative;background:#171b22;border:0;padding:0;border-radius:12px;overflow:hidden;min-height:0;min-width:0;display:flex;align-items:center;justify-content:center;outline:2px solid transparent;outline-offset:-2px;transition:outline-color .15s;color:inherit;font:inherit;cursor:pointer}
.tile:disabled{cursor:default}
.tile.speaking{outline-color:#2fb344}
.tile:focus-visible{outline-color:#C9A46A}
.tile video,.main video{width:100%;height:100%;object-fit:cover;display:block}
video.mirror{transform:scaleX(-1)}
.avatar{width:clamp(44px,22%,96px);aspect-ratio:1;border-radius:50%;background:#2a313b;color:#e8ebef;display:flex;align-items:center;justify-content:center;font-size:clamp(18px,3.4vw,38px);font-weight:600}
.strip .avatar{width:44px;font-size:18px}
.tag{position:absolute;left:8px;bottom:8px;max-width:calc(100% - 16px);display:flex;align-items:center;gap:5px;padding:3px 8px;border-radius:7px;background:rgba(0,0,0,.6);color:#fff;font-size:12.5px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.tag .ic{width:14px;height:14px}
.ic.off{color:#f0525a}
.ic.hand{color:#f5c46a}
.unpin{position:absolute;right:8px;top:8px}
/* 图层：叠在共享画面上的摄像头小窗、图片 */
.layers{position:absolute;pointer-events:none}
.board{position:absolute;display:flex;align-items:center;justify-content:center;padding:16px;border:1px dashed #3a4558;border-radius:10px;color:#8b97a8;font-size:13px;text-align:center;box-sizing:border-box}
.layer{position:absolute;border-radius:8px;line-height:0;pointer-events:none}
.layer.round{border-radius:50%}
.layer>.ph{width:100%;height:100%;border-radius:inherit;display:flex;align-items:center;justify-content:center;background:rgba(29,35,44,.85);color:#aab4c2;font-size:12px;line-height:1.3;text-align:center}
.layer.edit{pointer-events:auto;cursor:move;touch-action:none;user-select:none}
.layer.edit{outline:1px dashed rgba(255,255,255,.35);outline-offset:1px}
.layer.edit:hover,.layer.sel,.layer.edit:focus-visible{outline:2px solid var(--brand);outline-offset:2px}
.lbtn{position:absolute;top:-12px;width:26px;height:26px;border:0;border-radius:50%;background:#10151c;color:#fff;display:none;align-items:center;justify-content:center;cursor:pointer;box-shadow:0 1px 4px rgba(0,0,0,.5)}
.lbtn .ic{width:14px;height:14px}
.lbtn.lx{right:-12px}
.lbtn.lr{left:-12px}
.lh{position:absolute;right:-8px;bottom:-8px;width:16px;height:16px;border-radius:4px;background:var(--brand);cursor:nwse-resize;display:none;touch-action:none}
.layer.edit:hover .lbtn,.layer.sel .lbtn,.layer.edit:focus-within .lbtn{display:flex}
.layer.edit:hover .lh,.layer.sel .lh,.layer.edit:focus-within .lh{display:block}
.ltools{position:absolute;left:8px;top:8px;display:flex;gap:6px;z-index:2}
.ltools .btn{background:rgba(16,21,28,.82)}
.pager{display:flex;align-items:center;justify-content:center;gap:8px;font-size:12.5px;color:#8d96a3}

.side{flex:none;width:312px;background:#171b22;border:1px solid #2a313b;border-radius:12px;display:flex;flex-direction:column;min-height:0}
.ph{display:flex;align-items:center;justify-content:space-between;padding:10px 8px 10px 14px;border-bottom:1px solid #2a313b}
.scroll{flex:1;min-height:0;overflow-y:auto}
.side ul{list-style:none;margin:0;padding:6px}
.side li{display:flex;align-items:center;gap:8px;padding:6px 8px;min-height:42px;border-radius:8px}
.side li.wrap{flex-wrap:wrap;background:#1d222a}
.acts{flex-basis:100%;display:flex;flex-wrap:wrap;gap:6px;padding:2px 0 4px}
.side .nm{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.sub{display:flex;align-items:center;justify-content:space-between;padding:10px 14px 2px;font-size:12px;color:#8d96a3}
.host{display:flex;flex-direction:column;gap:9px;padding:12px 14px;border-top:1px solid #2a313b;font-size:13px}
.host label{display:flex;align-items:center;gap:8px;cursor:pointer}
.host .btn{align-self:flex-start}
.msgs{padding:10px 12px;display:flex;flex-direction:column;gap:10px}
.empty{margin:auto 0;text-align:center;color:#8d96a3;font-size:12.5px;line-height:1.7}
.msg .mh{font-size:12px;color:#8d96a3}
.msg .mh time{margin-left:4px;font-variant-numeric:tabular-nums}
.msg .mt{margin-top:2px;padding:7px 10px;border-radius:9px;background:#1d222a;font-size:13.5px;line-height:1.55;overflow-wrap:anywhere;white-space:pre-wrap;display:inline-block;max-width:100%}
.msg.mine{text-align:right}
.msg.mine .mt{background:#3b1b1f;text-align:left}
.send{display:flex;gap:8px;padding:10px;border-top:1px solid #2a313b}
.send input{flex:1;min-width:0;height:34px;padding:0 10px;border-radius:9px;border:1px solid #2a313b;background:#0f1318;color:#e8ebef;font:inherit}
.send input::placeholder{color:#5a6370}

.bar{display:flex;justify-content:center;gap:8px;padding:10px 8px calc(10px + env(safe-area-inset-bottom));flex-wrap:wrap}
.ctl{position:relative;display:flex;flex-direction:column;align-items:center;gap:3px;min-width:72px;padding:8px 10px;border-radius:11px;border:1px solid #2a313b;background:#1d222a;color:#e8ebef;font:inherit;font-size:12px;cursor:pointer}
.ctl .ic{width:20px;height:20px}
.ctl:hover{background:#262c36}
.ctl:disabled{opacity:.5;cursor:default}
.ctl.off{color:#f0525a}
.ctl.on{background:#2a313b;border-color:#C9A46A}
.ctl.bad{background:#A32931;border-color:#A32931;color:#fff}
.ctl.bad:hover{background:#B8333B}
.ctl-wrap{position:relative;display:flex}
.ctl.warn{color:#f5c46a}
.menu-line{margin:4px 10px 6px;font-size:12.5px;color:#9cc4ff;line-height:1.5}
.qr-wrap{position:fixed;inset:0;z-index:20;background:rgba(0,0,0,.55);display:flex;align-items:center;justify-content:center;padding:16px}
.qr-box{position:relative;width:100%;max-width:380px;max-height:100%;overflow:auto;background:#1d222a;border:1px solid #2a313b;border-radius:14px;padding:22px 22px 16px;color:#e8ebef;display:flex;flex-direction:column;gap:10px}
.qr-box h3{margin:0;font-size:17px}
.qr-box .muted{margin:0;color:#8d96a3;font-size:13px;line-height:1.6}
.qr-box .small{font-size:12px}
.qr-x{position:absolute;top:10px;right:10px}
.qr{align-self:center;width:240px;height:240px;background:#fff;border-radius:10px;padding:4px;display:flex;align-items:center;justify-content:center}
.qr svg{width:100%;height:100%;display:block}
.qr-old{background:#2a313b}
.qr-warn{margin:0;padding:8px 10px;border-radius:8px;background:#3a2d10;color:#f5c46a;font-size:12.5px;line-height:1.5}
.qr-url{word-break:break-all;color:#b8c0cc}
.menu{position:absolute;bottom:calc(100% + 8px);left:50%;transform:translateX(-50%);width:300px;max-width:calc(100vw - 16px);padding:6px;border-radius:12px;background:#1d222a;border:1px solid #2a313b;box-shadow:0 8px 24px rgba(0,0,0,.5);z-index:3;display:flex;flex-direction:column;gap:2px}
.menu button{display:flex;flex-direction:column;align-items:flex-start;gap:2px;padding:9px 10px;border:0;border-radius:8px;background:transparent;color:#e8ebef;font:inherit;text-align:left;cursor:pointer}
.menu button:hover{background:#2a313b}
.menu b{font-weight:600;font-size:13.5px}
.menu span{font-size:12px;color:#8d96a3;line-height:1.5}
.badge{position:absolute;top:-5px;right:-5px;min-width:18px;height:18px;padding:0 5px;border-radius:9px;background:#f0525a;color:#fff;font-size:11px;font-weight:600;line-height:18px;text-align:center}
@media (max-width:699px){
  .top .btn span,.seg span{display:none}
  .stage.staged{flex-direction:column}
  .strip{width:auto;flex-direction:row;height:84px}
  .strip .tile{width:auto;height:100%;aspect-ratio:4/3}
  .more{height:auto;padding:0 10px}
  .side{position:absolute;inset:50px 8px 76px;width:auto;z-index:2}
  .meet{position:relative}
  .bar{gap:5px}
  .ctl{min-width:0;flex:1;padding:8px 2px;font-size:11px}
  .ctl-wrap{flex:1;min-width:0}
  .ctl-wrap .ctl{width:100%}
  .ctl span{white-space:nowrap;overflow:hidden;text-overflow:ellipsis;max-width:100%}
}
@media (prefers-reduced-motion:reduce){.tile{transition:none}}
</style>
