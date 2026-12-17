<script setup>
// 会议界面。同一份页面跑在两处（见 room.js 开头）：
//   网页 /console/meet.html#会议号（会议链接 /m/<会议号> 跳到这里）：只参会，不能共享屏幕、不能发起会议；
//   客户端的会议窗口：能发起会议，能共享这台电脑的一块屏幕或几个应用的窗口。
// 两种视图：画廊（格子，人多了翻页）和演讲者（正在说话的人放大，其余排一条）；有人共享屏幕时屏幕占主区域。
// 聊天消息同时以弹幕从画面上飘过（可以关）；能发内置的动态表情。连接和媒体在 room.js，这里只管画。
import { ref, computed, watch, nextTick, onMounted, onBeforeUnmount } from 'vue';
import {
  st, EMB, inClient, canShare, peek, create, join, leave, endAll, kick, toggleMic, toggleCam, setVisible,
  toggleHand, lowerHand, sendChat, sendSticker, setDanmaku, openChat, mutePeer, muteAll, setSetting, admit, deny,
  setCohost, giveHost, setShareControl, requestControl, loadMine, saveMeeting, delMeeting, loadMyRooms, inviteRoom,
  loadTargets, startShare, switchShare, stopShare,
  toggleRecord, loadRecordings, setRecordingKeep, delRecording, retryRecording, shareRecording, recordingUrl, shareLink, meetLink,
  addCamLayer, addImgLayer, replaceImgLayer, addTextLayer, updateTextLayer, addVideoLayer, toggleVideoLayer, setVideoLoop, addScreenLayer, addExtCamLayer, setLayerCamSource,
  setLayer, delLayer, topLayer, moveLayer, toggleLayerVis, previewOwn,
  showPhoneQr, hidePhoneQr, phoneOff,
  refreshDevices, selectMic, selectCam, selectSpk, selectExtCam, selectExtMic, requestScreenKeyframe,
  setWbMode, wbAdd, wbUndo, wbClear, wbLaser, syncAnnotateBake,
} from './room';
import { STICKERS, sticker, EMOJI } from './stickers';
import qrcode from 'qrcode-generator';

const IC = {
  mic: '<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/>',
  micOff: '<path d="M9 9v2a3 3 0 0 0 4.6 2.5M15 10.5V6a3 3 0 0 0-5.7-1.3M5 11a7 7 0 0 0 11 5.7M19 11a7 7 0 0 1-.5 2.6M12 18v3M4 4l16 16"/>',
  cam: '<rect x="3" y="6" width="12" height="12" rx="2"/><path d="M15 10.5l6-3.5v10l-6-3.5"/>',
  camOff: '<path d="M10 6h3a2 2 0 0 1 2 2v3l6-4v10l-3.5-2.3M15 15v1a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2M4 4l16 16"/>',
  room: '<rect x="2" y="3" width="20" height="13" rx="2"/><path d="M7 21h10M12 16v5"/>',
  screen: '<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4M12 13V8M9.5 10.5L12 8l2.5 2.5"/>',
  monitor: '<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/>',
  apps: '<rect x="3.5" y="3.5" width="7" height="7" rx="2"/><rect x="13.5" y="3.5" width="7" height="7" rx="2"/><rect x="3.5" y="13.5" width="7" height="7" rx="2"/><rect x="13.5" y="13.5" width="7" height="7" rx="2"/>',
  people: '<circle cx="9" cy="8" r="3.5"/><path d="M2.5 19c0-3 2.9-5 6.5-5s6.5 2 6.5 5M16 4.8a3.5 3.5 0 0 1 0 6.4M18 14.4c2 .6 3.5 2.2 3.5 4.6"/>',
  chat: '<path d="M4 5h16a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1h-8l-5 4v-4H4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z"/>',
  hand: '<path d="M8 12V5.5a1.5 1.5 0 0 1 3 0V11M11 10.5v-6a1.5 1.5 0 0 1 3 0V11M14 11V6.5a1.5 1.5 0 0 1 3 0V14M8 12.5l-1.6-1.9a1.5 1.5 0 0 0-2.4 1.8l3.2 5.2A6 6 0 0 0 12.3 20.5H13a4 4 0 0 0 4-4V14"/>',
  smile: '<circle cx="12" cy="12" r="9"/><path d="M8.5 14.5a4.5 4.5 0 0 0 7 0"/><circle cx="9" cy="10" r=".8" fill="currentColor"/><circle cx="15" cy="10" r=".8" fill="currentColor"/>',
  dm: '<rect x="3" y="4" width="18" height="16" rx="2.5"/><path d="M7 9h7M10 13h7M7 17h4"/>',
  rec: '<circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="4" fill="currentColor"/>',
  grid: '<rect x="3.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="13.5" width="7" height="7" rx="1.5"/>',
  speaker: '<rect x="3" y="4" width="18" height="11" rx="2"/><rect x="3" y="17.5" width="4.5" height="3" rx="1"/><rect x="9.75" y="17.5" width="4.5" height="3" rx="1"/><rect x="16.5" y="17.5" width="4.5" height="3" rx="1"/>',
  copy: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>',
  lock: '<rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>',
  close: '<path d="M6 6l12 12M18 6L6 18"/>',
  check: '<path d="M5 12.5l4.5 4.5L19 7.5"/>',
  phone: '<rect x="7" y="2.5" width="10" height="19" rx="2.5"/><path d="M11 18.5h2"/>',
  left: '<path d="M15 6l-6 6 6 6"/>',
  right: '<path d="M9 6l6 6-6 6"/>',
  send: '<path d="M4 12l16-8-6 16-2.5-6.5z"/>',
  layers: '<path d="M12 3l9 5-9 5-9-5z"/><path d="M3 13l9 5 9-5"/>',
  img: '<rect x="3" y="4" width="18" height="16" rx="2"/><circle cx="9" cy="10" r="2"/><path d="M21 16l-5-5-9 9"/>',
  stop: '<rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor"/>',
  sound: '<path d="M4 9h4l5-4v14l-5-4H4z"/><path d="M16.5 8.5a5 5 0 0 1 0 7M19 6a8.5 8.5 0 0 1 0 12"/>',
  chev: '<path d="M6 15l6-6 6 6"/>',
  full: '<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/>',
  unfull: '<path d="M9 4v5H4M15 4v5h5M9 20v-5H4M15 20v-5h5"/>',
  panel: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M15 4v16"/>',
  pen: '<path d="M12 20h9M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z"/>',
  board: '<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20l2-4M16 20l-2-4M7.5 11.5l2.5-2.5 2.5 2 3.5-3.5"/>',
  pin: '<path d="M12 17v5M9 4h6l-1 6 3 3H7l3-3z"/>',
};
const isMac = !!(EMB && EMB.tb === 'mac');
const closeWin = () => { try { window.__TAURI__.window.getCurrentWindow().close(); } catch (e) { window.close(); } };

// ---------- 没进会议时 ----------
const roomOfHash = () => (/^#([a-z0-9]{6,20})$/.exec(location.hash) || [])[1] || '';
const code = ref(''), title = ref(''), newPass = ref('');
const name = ref(st.name), pass = ref(EMB ? EMB.pass || '' : ''), wantMic = ref(true), wantCam = ref(false);
const confirmDlg = ref(null); // { title, message, okText, danger, onOk }
function askConfirm(title, message, onOk, okText = '确定', danger = false) {
  confirmDlg.value = { title, message, okText, danger, onOk };
}
async function runConfirm() {
  const fn = confirmDlg.value?.onOk;
  confirmDlg.value = null;
  if (fn) await fn();
}

let autoJoinOnce = !!(inClient && EMB && EMB.room);
async function onHash() {
  const r = roomOfHash();
  if (st.phase === 'room' || st.phase === 'waiting') return;
  if (!r) { st.phase = 'home'; loadMine(); loadRecordings(); return; }
  await peek(r);
  // 人已经不少了：默认不开麦进去
  wantMic.value = st.count < 6;
  // 从客户端主窗口直接点“加入/进入”打开的会议：无需额外确认页，直接进会（缺密码时才停在输入页）
  if (autoJoinOnce) {
    autoJoinOnce = false;
    if (st.phase === 'lobby' && (!st.needPass || pass.value)) {
      doJoin();
    }
  }
}
function goCode() {
  // 粘贴整条会议链接、带空格的会议号也认
  const m = /([a-z0-9]{6,20})\s*$/.exec(code.value.trim().toLowerCase().replace(/[\s-]/g, ''));
  if (!m) { st.err = '会议号不对'; return; }
  if (location.hash === '#' + m[1]) onHash(); else location.hash = m[1];
}
const doCreate = () => create(title.value, newPass.value, { mic: wantMic.value, cam: wantCam.value });
// 我的会议：个人会议号、预约
const fmtNo = (id) => (/^\d{9}$/.test(id) ? id.replace(/(\d{3})(?=\d)/g, '$1 ') : id);
const fmtWhen = (t) => { const d = new Date(t), p = (n) => String(n).padStart(2, '0'); return `${d.getMonth() + 1} 月 ${d.getDate()} 日 ${p(d.getHours())}:${p(d.getMinutes())}`; };
const copiedId = ref('');
async function copyOf(id) { try { await navigator.clipboard.writeText(meetLink(id)); copiedId.value = id; setTimeout(() => { copiedId.value = ''; }, 1800); } catch (e) { st.err = '复制不了，会议链接是：' + meetLink(id); } }
const enterRoom = (id) => { location.hash = id; };
const schedOpen = ref(false);
const localInput = (t) => { const d = new Date(t - new Date(t).getTimezoneOffset() * 60000); return d.toISOString().slice(0, 16); };
const sched = ref({ title: '', when: localInput(Math.ceil((Date.now() + 30 * 60000) / 1800000) * 1800000), minutes: 60, pass: '', waiting: false, room: '' });
// 能预约的会议室（会议大屏）：打开预约表单时取一次，没有就不显示这一栏
const myRooms = ref([]);
watch(schedOpen, async (on) => { if (on) myRooms.value = await loadMyRooms(); });
async function doSched() {
  const start = new Date(sched.value.when).getTime();
  if (!Number.isFinite(start)) { st.err = '先选开始时间'; return; }
  if (await saveMeeting({ title: sched.value.title, pass: sched.value.pass, start, minutes: sched.value.minutes, waiting: sched.value.waiting, ...(sched.value.room ? { room: sched.value.room } : {}) })) { schedOpen.value = false; sched.value.title = ''; sched.value.pass = ''; sched.value.room = ''; }
}
// 会议里：输会议室大屏上的投屏码，把大屏拉进来
const roomInviteOpen = ref(false);
const roomCode = ref('');
async function doInviteRoom() { if (await inviteRoom(roomCode.value)) { roomInviteOpen.value = false; roomCode.value = ''; } }
function onDelMeeting(m) { askConfirm('删除预约', `删除预约的会议“${m.title}”？`, () => delMeeting(m.id), '删除', true); }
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
function onUnshare(r) { askConfirm('收回分享链接', '收回分享链接？已经发出去的链接会打不开。', () => shareRecording(r.id, false), '收回', true); }
function onDelRec(r) { askConfirm('删除录像', `删除录像“${r.title}”？删了就找不回来了。`, () => delRecording(r.id), '删除', true); }
// 有在合成的：隔几秒刷新一下进度
let recPoll = null;
watch(() => st.phase === 'home' && !!st.recs && st.recs.list.some((r) => r.status !== 'ready' && r.status !== 'failed'), (on) => {
  clearInterval(recPoll); recPoll = on ? setInterval(loadRecordings, 4000) : null;
});
const doJoin = () => join(name.value, pass.value, { mic: wantMic.value, cam: wantCam.value });
const again = () => { st.ended = ''; st.err = ''; onHash(); };
const loginUrl = './';

// ---------- 会议中 ----------
// 右侧统一侧栏（参会者 + 聊天 + 表情 + 举手），右上角小图标折叠/展开
const sideOpen = ref(false), sideTab = ref('chat'); // chat | people
const sideBadge = computed(() => st.unread + (iAmMod.value ? st.waiting.length : 0) + hands.value);
const copied = ref(false), pinned = ref(''), page = ref(0);
const view = ref((() => { try { return localStorage.getItem('sd_meet_view') === 'speaker' ? 'speaker' : 'gallery'; } catch (e) { return 'gallery'; } })());
function setView(v) { view.value = v; pinned.value = ''; try { localStorage.setItem('sd_meet_view', v); } catch (e) {} }
function toggleSide(tab) {
  const prev = sideOpen.value;
  if (tab) {
    if (sideOpen.value && sideTab.value === tab) sideOpen.value = false;
    else { sideTab.value = tab; sideOpen.value = true; }
  } else {
    sideOpen.value = !sideOpen.value;
  }
  openChat(sideOpen.value && sideTab.value === 'chat');
  if (inClient && st.phase === 'room' && sideOpen.value !== prev) {
    tauriInvoke('meet_side_resize', { delta: sideOpen.value ? 340 : -340 })?.catch?.(() => {});
  }
}
function setSideTab(tab) { sideTab.value = tab; openChat(sideOpen.value && tab === 'chat'); }
const panel = computed(() => (sideOpen.value ? sideTab.value : ''));
const togglePanel = (p) => toggleSide(p);
async function copyLink() {
  const u = meetLink(st.room);
  const text = `${st.title}\n会议号：${fmtNo(st.room)}\n${u}`;
  try { await navigator.clipboard.writeText(text); copied.value = true; setTimeout(() => { copied.value = false; }, 1800); }
  catch (e) { st.tip = '复制不了，会议链接是：' + u; }
}
const iAmHost = computed(() => st.host === st.me);
const iAmMod = computed(() => iAmHost.value || st.cohost);
const openRow = ref(''); // 成员列表里展开了哪个人的操作
const sharer = computed(() => st.peers.find((p) => p.screen) || null);
const screenStream = computed(() => (sharer.value ? sharer.value.screen : null));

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
const narrow = computed(() => vw.value < 760);
const panelW = computed(() => (sideOpen.value && !narrow.value ? 340 : 0));

// 主区域放什么：纯白板 > 别人共享的屏幕 > 自己共享的实时预览 > 固定的人 / 演讲者视图里正在（或刚才）说话的人
const wbBoard = computed(() => st.wb.mode === 'board');
const wbAnnotate = computed(() => st.wb.mode === 'annotate' && (!!screenStream.value || sharingSelf.value));
const wbActive = computed(() => wbBoard.value || wbAnnotate.value);
const sharingSelf = computed(() => st.viaClient && !sharer.value);
const staged = computed(() => wbBoard.value || !!screenStream.value || sharingSelf.value || view.value === 'speaker');
const mainTile = computed(() => {
  if (wbBoard.value || screenStream.value || sharingSelf.value || view.value !== 'speaker') return null;
  const others = all.value.filter((t) => !t.me);
  return others.find((t) => t.id === pinned.value) || others.find((t) => t.id === st.lastSpeaker) || others[0] || meTile.value;
});
// 旁边那一条：自己排第一，其余按最近说过话的排前面；放得下几个显示几个
const stripN = computed(() => (narrow.value ? Math.max(2, Math.floor((vw.value - 16) / 124)) : Math.max(1, Math.floor((vh.value - 170) / 128))));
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

// ---------- 共享屏幕 / 应用 / 白板切换 ----------
const picker = ref(false), pickTab = ref('screen'), pickScreen = ref(''), pickApps = ref([]), pickAudio = ref(true), pickLoading = ref(false);
async function openPicker(tab) {
  closeMenus();
  if (tab) pickTab.value = tab;
  picker.value = true; pickLoading.value = true;
  const t = await loadTargets();
  pickLoading.value = false;
  if (!t) return;
  const ids = t.screens.map((s) => s.id);
  if (!ids.includes(pickScreen.value)) pickScreen.value = (t.screens.find((s) => s.primary) || t.screens[0] || {}).id || '';
  pickApps.value = pickApps.value.filter((p) => t.apps.some((a) => a.pid === p));
}
function togglePickApp(pid) {
  const i = pickApps.value.indexOf(pid);
  if (i >= 0) pickApps.value.splice(i, 1); else if (pickApps.value.length < 16) pickApps.value.push(pid);
}
const pickReady = computed(() => (pickTab.value === 'screen' ? !!pickScreen.value : pickApps.value.length > 0));
function doShare() {
  if (!pickReady.value || !st.targets) return;
  picker.value = false;
  const fn = st.viaClient || st.wb.mode === 'board' ? switchShare : startShare;
  if (pickTab.value === 'screen') {
    const s = st.targets.screens.find((x) => x.id === pickScreen.value);
    fn({ screen: pickScreen.value, apps: [], audio: pickAudio.value }, s ? s.name : '屏幕');
  } else {
    const names = st.targets.apps.filter((a) => pickApps.value.includes(a.pid)).map((a) => a.name);
    fn({ screen: '', apps: [...pickApps.value], audio: pickAudio.value }, names.join('、'));
  }
}
function openWhiteboard() {
  closeMenus();
  if (st.wb.mode === 'board') {
    setWbMode('off');
    return;
  }
  if (screenStream.value && !sharingSelf.value && !iAmMod.value) {
    st.tip = '正在共享屏幕，仅主持人或当前共享者可切换到白板';
    return;
  }
  if (st.viaClient) stopShare();
  setWbMode('board');
}
function toggleAnnotate() {
  closeMenus();
  setWbMode(st.wb.mode === 'annotate' ? 'off' : 'annotate');
}
function onMainShareClick() {
  closeMenus();
  if (st.viaClient) { stopShare(); return; }
  if (canShare) openPicker();
}

// ---------- 白板与画面批注绘制 ----------
const wbEl = ref(null);
const wbTool = ref('pen'); // pen | hl | line | arrow | rect | laser
const wbColor = ref('#f0525a');
const wbColors = ['#f0525a', '#f5c46a', '#3b82f6', '#35c46a', '#14171c', '#ffffff'];
const wbCanDraw = computed(() => wbActive.value && (st.wb.allowAll || iAmMod.value || st.wb.by === st.me));
const wbCanManage = computed(() => iAmMod.value || st.wb.by === st.me);
const canUseBoard = computed(() => wbBoard.value ? wbCanManage.value : (!screenStream.value || sharingSelf.value || iAmMod.value));
const canToggleAnnotate = computed(() => (!!screenStream.value || sharingSelf.value) && (sharingSelf.value || iAmMod.value));
let wbCur = null;
function wbNorm(e) {
  const el = wbEl.value;
  if (!el) return null;
  const r = el.getBoundingClientRect();
  if (!r.width || !r.height) return null;
  return [clamp((e.clientX - r.left) / r.width, 0, 1), clamp((e.clientY - r.top) / r.height, 0, 1)];
}
function drawStroke(ctx, W, H, s) {
  if (!s || !s.pts || s.pts.length < 2) return;
  ctx.save();
  ctx.lineCap = 'round'; ctx.lineJoin = 'round';
  ctx.strokeStyle = s.color || '#f0525a';
  ctx.lineWidth = (s.tool === 'hl' ? (s.w || 3) * 4 : (s.w || 3)) * (W / 960);
  if (s.tool === 'hl') ctx.globalAlpha = 0.35;
  const [x0, y0] = [s.pts[0][0] * W, s.pts[0][1] * H];
  const last = s.pts[s.pts.length - 1];
  const [x1, y1] = [last[0] * W, last[1] * H];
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
function redrawWb() {
  const cv = wbEl.value;
  if (!cv) return;
  const dpr = Math.min(2, window.devicePixelRatio || 1);
  const W = Math.max(1, Math.round(cv.clientWidth * dpr)), H = Math.max(1, Math.round(cv.clientHeight * dpr));
  if (cv.width !== W || cv.height !== H) { cv.width = W; cv.height = H; }
  const ctx = cv.getContext('2d');
  ctx.clearRect(0, 0, W, H);
  // 若共享者已把批注合成进视频流（baked=true），观众端不再重复画已提交的笔迹，避免重影，仅画自己落笔时的实时预览
  if (!(wbAnnotate.value && st.wb.baked && !sharingSelf.value)) {
    for (const it of st.wb.items) drawStroke(ctx, W, H, it);
  }
  if (wbCur) drawStroke(ctx, W, H, wbCur);
}
watch(() => [st.wb.mode, st.wb.baked, st.wb.items.length, box.value.w, box.value.h], () => nextTick(redrawWb));
function onWbDown(e) {
  if (!wbCanDraw.value) return;
  const pt = wbNorm(e);
  if (!pt) return;
  if (wbTool.value === 'laser') { wbLaser(pt[0], pt[1]); wbCur = { laser: true }; return; }
  e.target.setPointerCapture && e.target.setPointerCapture(e.pointerId);
  wbCur = { tool: wbTool.value, color: wbColor.value, w: wbTool.value === 'hl' ? 5 : 3, pts: [pt, pt] };
  redrawWb();
}
function onWbMove(e) {
  if (!wbCur) return;
  const pt = wbNorm(e);
  if (!pt) return;
  if (wbCur.laser) { wbLaser(pt[0], pt[1]); return; }
  if (wbCur.tool === 'pen' || wbCur.tool === 'hl') wbCur.pts.push(pt);
  else wbCur.pts = [wbCur.pts[0], pt];
  redrawWb();
}
function onWbUp() {
  if (!wbCur) return;
  const s = wbCur; wbCur = null;
  if (!s.laser && s.pts && s.pts.length >= 2) wbAdd(s);
  redrawWb();
}
function saveWbPng() {
  const cv = wbEl.value;
  if (!cv) return;
  const out = document.createElement('canvas');
  out.width = cv.width; out.height = cv.height;
  const ctx = out.getContext('2d');
  if (wbBoard.value) { ctx.fillStyle = '#ffffff'; ctx.fillRect(0, 0, out.width, out.height); }
  else if (screenVid.value && screenVid.value.videoWidth) { ctx.drawImage(screenVid.value, 0, 0, out.width, out.height); }
  ctx.drawImage(cv, 0, 0);
  const a = document.createElement('a');
  a.download = `superdesk-board-${Date.now()}.png`;
  a.href = out.toDataURL('image/png');
  a.click();
}
const shareLabel = computed(() => {
  const s = st.shareSel;
  if (!s) return '屏幕';
  return s.apps && s.apps.length ? (s.apps.length === 1 ? s.label : `${s.apps.length} 个应用（${s.label}）`) : s.label || '屏幕';
});

// ---------- 图层：共享屏幕默认即显示实时预览，点「场景图层」展开 OBS 编排面板 ----------
const board = ref(false);
watch(() => st.viaClient, (v) => { if (!v) board.value = false; });
const showBoard = computed(() => sharingSelf.value && st.layerOk && board.value);
const phText = (l) => (st.ownScreen ? '' : l.kind === 'cam' ? '摄像头' : '图片');
const CAM_WHY = {
  unsupported: '客户端用不了摄像头（程序没有申请摄像头权限，请用正式安装包）',
  denied: '这台电脑没有允许 SuperDesk 使用摄像头：在系统设置 → 隐私里打开',
  none: '这台电脑上没有摄像头',
  busy: '摄像头打不开（可能正被别的程序占用）',
};
watch(() => st.compCam, (v) => { if (CAM_WHY[v]) st.tip = CAM_WHY[v]; });
const canEdit = computed(() => sharingSelf.value && st.layerOk);
const layers = computed(() => (canEdit.value ? st.scene.filter((l) => l.visible !== false) : []));
const sceneTopDown = computed(() => [...st.scene].reverse());
const hasCamLayer = computed(() => st.scene.some((l) => l.kind === 'cam'));
const mainEl = ref(null), imgPick = ref(null), imgRepPick = ref(null), vidPick = ref(null), selLayer = ref('');
const addMenu = ref(false);
const curLayer = computed(() => st.scene.find((l) => l.id === selLayer.value) || null);
const SRC_BADGE = { text: '文', img: '图', video: '视', cam: '摄', multicam: '机', screen: '屏' };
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
watch(() => st.ownScreen, (s) => { if (!s) { ar.value = 16 / 9; fitBox(); } });
const boxStyle = computed(() => ({ left: box.value.l + 'px', top: box.value.t + 'px', width: box.value.w + 'px', height: box.value.h + 'px' }));
const layerStyle = (l) => ({ left: l.x * 100 + '%', top: l.y * 100 + '%', width: l.w * 100 + '%', aspectRatio: String(l.round ? 1 : l.kind === 'cam' ? 16 / 9 : l.ar || 16 / 9) });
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
async function onAddSource(kind) {
  addMenu.value = false;
  board.value = true;
  if (kind === 'text') { const id = await addTextLayer(); if (id) selLayer.value = id; }
  else if (kind === 'img') { imgPick.value && imgPick.value.click(); }
  else if (kind === 'video') { vidPick.value && vidPick.value.click(); }
  else if (kind === 'cam') { const id = addCamLayer(); if (id) selLayer.value = id; }
  else if (kind === 'screen') { const id = await addScreenLayer(); if (id) selLayer.value = id; }
  else if (kind.startsWith('ext:')) { const id = addExtCamLayer(kind.slice(4)); if (id) selLayer.value = id; }
}
async function onImgPick(e) {
  const f = e.target.files && e.target.files[0];
  e.target.value = '';
  if (!f) return;
  board.value = true;
  const id = await addImgLayer(f);
  if (id) selLayer.value = id;
}
function onImgReplace(e) {
  const f = e.target.files && e.target.files[0];
  e.target.value = '';
  if (f && selLayer.value) replaceImgLayer(selLayer.value, f);
}
function onVidPick(e) {
  const f = e.target.files && e.target.files[0];
  e.target.value = '';
  if (!f) return;
  board.value = true;
  const id = addVideoLayer(f);
  if (id) selLayer.value = id;
}

// 告诉连接层现在显示着谁、各要多大的画面（0 最小）
watch([gallery, strip, mainTile], () => {
  const m = new Map();
  const g = gallery.value.length;
  for (const t of gallery.value) if (!t.me) m.set(t.id, g <= 4 ? 2 : g <= 9 ? 1 : 0);
  for (const t of strip.value) if (!t.me) m.set(t.id, 0);
  if (mainTile.value && !mainTile.value.me) m.set(mainTile.value.id, 2);
  setVisible(m);
}, { flush: 'post', immediate: true });

// 共享画面手势缩放 / 拖动与全屏模式（桌面一键全屏 + Esc 退出 + 工具条自动隐藏；手机支持横屏全屏）
const scrScale = ref(1), scrX = ref(0), scrY = ref(0);
const scrFull = ref(false), scrRot = ref(false), scrIdle = ref(false);
let scrIdleTimer = 0;
function bumpScrUi() {
  scrIdle.value = false;
  clearTimeout(scrIdleTimer);
  clearTimeout(stageFullTimer);
  clearTimeout(fsBarTimer);
  clearTimeout(fsSideTimer);
  if (scrFull.value) scrIdleTimer = setTimeout(() => { scrIdle.value = true; }, 2600);
}
// 页内全屏（沉浸舞台模式）：只看舞台区，底部功能区与右侧聊天栏鼠标移至边缘悬浮唤出、移出自动隐藏；右侧栏可固定显示
const stageFull = ref(false);
const stageFullIdle = ref(false);
const fsBarOpen = ref(false);
const fsSideOpen = ref(false);
const fsSidePinned = ref(false);
let stageFullTimer = 0;
let fsBarTimer = 0;
let fsSideTimer = 0;
function bumpStageFullUi() {
  stageFullIdle.value = false;
  clearTimeout(stageFullTimer);
  if (stageFull.value) stageFullTimer = setTimeout(() => { stageFullIdle.value = true; }, 2400);
}
function onFsBarEnter() {
  clearTimeout(fsBarTimer);
  fsBarOpen.value = true;
}
function onFsBarLeave() {
  clearTimeout(fsBarTimer);
  if (menu.value) return;
  fsBarTimer = setTimeout(() => { if (!menu.value) fsBarOpen.value = false; }, 340);
}
function onFsSideEnter() {
  clearTimeout(fsSideTimer);
  fsSideOpen.value = true;
  openChat(sideTab.value === 'chat');
}
function onFsSideLeave() {
  clearTimeout(fsSideTimer);
  if (fsSidePinned.value || emo.value) return;
  if (draftEl.value && document.activeElement === draftEl.value) return;
  fsSideTimer = setTimeout(() => {
    if (!fsSidePinned.value && !emo.value && document.activeElement !== draftEl.value) {
      fsSideOpen.value = false;
      openChat(false);
    }
  }, 380);
}
function toggleFsSidePin() {
  fsSidePinned.value = !fsSidePinned.value;
  if (fsSidePinned.value) {
    clearTimeout(fsSideTimer);
    fsSideOpen.value = true;
  }
}
function toggleStageFull() {
  stageFull.value = !stageFull.value;
  if (stageFull.value) {
    closeMenus();
    fsBarOpen.value = false;
    fsSideOpen.value = false;
    bumpStageFullUi();
  } else {
    stageFullIdle.value = false;
    fsBarOpen.value = false;
    fsSideOpen.value = false;
    clearTimeout(stageFullTimer);
    clearTimeout(fsBarTimer);
    clearTimeout(fsSideTimer);
  }
  nextTick(fitBox);
}
function onScrKey(e) {
  if (e.key === 'Escape') {
    if (scrFull.value) {
      e.preventDefault();
      exitScreenFull();
    } else if (stageFull.value) {
      e.preventDefault();
      toggleStageFull();
    }
  }
}
const scrStyle = computed(() => (scrScale.value > 1 || scrX.value || scrY.value ? { transform: `translate3d(${scrX.value}px, ${scrY.value}px, 0) scale(${scrScale.value})` } : {}));
function clampPan(s, x, y) {
  const el = mainEl.value;
  if (!el || s <= 1) return { x: 0, y: 0 };
  const w = scrRot.value ? el.clientHeight : el.clientWidth;
  const h = scrRot.value ? el.clientWidth : el.clientHeight;
  const mx = (w * (s - 1)) / 2, my = (h * (s - 1)) / 2;
  return { x: clamp(x, -mx, mx), y: clamp(y, -my, my) };
}
function setScrZoom(s, x = scrX.value, y = scrY.value) {
  s = clamp(s, 1, 4);
  const p = clampPan(s, x, y);
  scrScale.value = s; scrX.value = p.x; scrY.value = p.y;
}
function resetScrZoom() { scrScale.value = 1; scrX.value = 0; scrY.value = 0; }
watch(screenStream, (s) => { if (!s) { exitScreenFull(); resetScrZoom(); } });
let touchG = null, lastTap = 0;
const tDist = (a, b) => Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY);
function onScrTouchStart(e) {
  if (!screenStream.value) return;
  if (e.touches.length === 2) {
    touchG = { mode: 'pinch', d0: tDist(e.touches[0], e.touches[1]), s0: scrScale.value, x0: scrX.value, y0: scrY.value };
  } else if (e.touches.length === 1) {
    const now = Date.now();
    if (now - lastTap < 280) {
      lastTap = 0;
      if (scrScale.value > 1.05) resetScrZoom(); else setScrZoom(2.2, 0, 0);
      return;
    }
    lastTap = now;
    if (scrScale.value > 1) touchG = { mode: 'pan', cx: e.touches[0].clientX, cy: e.touches[0].clientY, x0: scrX.value, y0: scrY.value };
  }
}
function onScrTouchMove(e) {
  if (!screenStream.value || !touchG) return;
  if (touchG.mode === 'pinch' && e.touches.length === 2) {
    e.preventDefault();
    const s = touchG.s0 * (tDist(e.touches[0], e.touches[1]) / Math.max(10, touchG.d0));
    setScrZoom(s, touchG.x0, touchG.y0);
  } else if (touchG.mode === 'pan' && e.touches.length === 1 && scrScale.value > 1) {
    e.preventDefault();
    const rdx = e.touches[0].clientX - touchG.cx, rdy = e.touches[0].clientY - touchG.cy;
    // iOS 旋转 90° 全屏时把手指位移映射到视频坐标系
    const dx = scrRot.value ? rdy : rdx, dy = scrRot.value ? -rdx : rdy;
    setScrZoom(scrScale.value, touchG.x0 + dx, touchG.y0 + dy);
  }
}
function onScrTouchEnd(e) { if (e.touches.length === 0) touchG = null; }
function onScrWheel(e) {
  if (!screenStream.value || (!e.ctrlKey && !e.metaKey)) return;
  e.preventDefault();
  setScrZoom(scrScale.value * (e.deltaY < 0 ? 1.15 : 0.87));
}
async function toggleScreenFull() {
  if (scrFull.value) { exitScreenFull(); return; }
  scrFull.value = true;
  const el = mainEl.value;
  let locked = false;
  if (el && el.requestFullscreen) {
    try {
      await el.requestFullscreen();
      if (screen.orientation && screen.orientation.lock) {
        await screen.orientation.lock('landscape').then(() => { locked = true; }).catch(() => {});
      }
    } catch (e) {}
  }
  // 竖屏且无法调用系统横屏锁（例如 iOS Safari）：启用 90° CSS 旋转全屏
  scrRot.value = !locked && window.innerWidth < window.innerHeight;
  bumpScrUi();
  nextTick(fitBox);
}
function exitScreenFull() {
  scrFull.value = false; scrRot.value = false; scrIdle.value = false;
  clearTimeout(scrIdleTimer);
  clearTimeout(stageFullTimer);
  clearTimeout(fsBarTimer);
  clearTimeout(fsSideTimer);
  try { if (document.fullscreenElement) document.exitFullscreen().catch(() => {}); } catch (e) {}
  try { if (screen.orientation && screen.orientation.unlock) screen.orientation.unlock(); } catch (e) {}
  nextTick(fitBox);
}
const onFsChange = () => { if (!document.fullscreenElement && !scrRot.value) scrFull.value = false; };
watch([vw, vh], () => {
  if (scrFull.value && scrRot.value && vw.value > vh.value) scrRot.value = false;
  if (scrScale.value > 1) setScrZoom(scrScale.value);
});

// 共享画面卡顿自愈：画面可见时定期检查解码帧数，停住就向服务器要一个关键帧
const screenVid = ref(null);
let stallTimer = null, lastFrames = -1, stallHits = 0;
function stopStallWatch() { clearInterval(stallTimer); stallTimer = null; lastFrames = -1; stallHits = 0; }
watch(() => !!(screenStream.value || (sharingSelf.value && st.ownScreen)), (on) => {
  stopStallWatch();
  if (!on) return;
  stallTimer = setInterval(() => {
    if (document.hidden) return;
    const v = screenVid.value;
    if (!v || !v.srcObject) return;
    if (v.videoWidth === 0) { requestScreenKeyframe(); return; }
    const q = v.getVideoPlaybackQuality && v.getVideoPlaybackQuality();
    if (!q) return;
    if (q.totalVideoFrames === lastFrames) {
      if (++stallHits >= 2) { stallHits = 0; requestScreenKeyframe(); }
    } else {
      lastFrames = q.totalVideoFrames;
      stallHits = 0;
    }
  }, 4000);
}, { immediate: true });

// 提示条自动收起（6 秒后）
let tipTimer = null;
watch(() => st.tip, (v) => {
  clearTimeout(tipTimer);
  if (v) tipTimer = setTimeout(() => { if (st.tip === v) st.tip = ''; }, 6000);
});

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
// 弹出的小菜单：同一时间只开一个
const menu = ref(''); // '' / mic / cam / phone / react / leave
function closeMenus() { menu.value = ''; }
function toggleMenu(m) {
  menu.value = menu.value === m ? '' : m;
  if (menu.value === 'mic' || menu.value === 'cam') refreshDevices();
}
watch(() => st.phase, (p) => { if (p === 'lobby' || p === 'room') refreshDevices(); });
// 手机当摄像头 / 麦克风：没连时显示二维码，连着时弹出菜单（看状态、断开、再扫一部）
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
  if (st.phones.length) { toggleMenu('phone'); return; }
  closeMenus();
  showPhoneQr();
}
const extMics = computed(() => st.phones.filter((d) => !d.lost && d.mic));
const extCams = computed(() => st.phones.filter((d) => !d.lost && d.cam));
const activeExtMicId = computed(() => (extMics.value.find((d) => !d.mic.paused) || {}).id || '');
const activeExtCamId = computed(() => (extCams.value.find((d) => !d.cam.aux) || {}).id || '');
const phoneLine = computed(() => {
  const p = st.phone;
  if (!p) return '';
  if (p.lost) return '手机断开了，正在等它连回来';
  const used = [p.cam && '摄像头', p.mic && '麦克风'].filter(Boolean).join('、');
  return (p.label || '手机') + (p.bg ? '：切到了后台，画面暂停了' : used ? '：正在用它的' + used : '：已连上，还没有开始推');
});
// 录制：只有主持人能开停；开之前说清楚录什么、谁能看
function onRecord() {
  if (st.rec.on) {
    askConfirm('停止录制', '停止录制？会后会合成一个视频，只有发起会议的账号能在“我的录像”里看。', () => toggleRecord(), '停止录制', true);
    return;
  }
  askConfirm('开始录制', '会录下屏幕共享和所有人的声音（不录摄像头），所有人都会看到“录制中”。会后合成一个视频，只有发起会议的账号能在“我的录像”里看，默认保留 30 天。', () => toggleRecord(), '开始录制');
}
const recNow = ref(Date.now());
let recTick = null;
watch(() => st.rec.on, (on) => { clearInterval(recTick); recTick = on ? setInterval(() => { recNow.value = Date.now(); }, 1000) : null; recNow.value = Date.now(); }, { immediate: true });
const recFor = computed(() => (st.rec.on && st.rec.since ? fmtDur((recNow.value - st.rec.since) / 1000) : ''));
function onLeave() { if (iAmHost.value) { toggleMenu('leave'); return; } doLeave(); }
async function doLeave() {
  closeMenus();
  try { if (st.viaClient) await stopShare(); } catch {}
  leave();
  if (inClient) setTimeout(() => tauriInvoke('meet_force_close'), 120);
}
function onEnd() {
  closeMenus();
  askConfirm('结束会议', '结束会议？所有人都会被请出去。', async () => {
    try { if (st.viaClient) await stopShare(); } catch {}
    endAll();
    if (inClient) setTimeout(() => tauriInvoke('meet_force_close'), 160);
  }, '结束会议', true);
}
function onGive(t) { askConfirm('转让主持人', `把主持人转让给 ${t.name}？你会变回普通成员。`, () => { giveHost(t.id); openRow.value = ''; }, '确认转让'); }
function onKick(t) { askConfirm('请出会议', `请 ${t.name} 离开会议？`, () => kick(t.id), '请出', true); }
function onMuteAll() { askConfirm('全员静音', '把所有人静音？', () => muteAll(), '全员静音'); }
// 网页：关标签页前问一下；客户端的窗口由客户端处理（关窗口就离开、停止共享）
const warnLeave = (e) => { if (!inClient && st.phase === 'room') { e.preventDefault(); e.returnValue = ''; } };

// ---------- 聊天、表情、弹幕 ----------
const draft = ref(''), chatBox = ref(null), draftEl = ref(null);
const emo = ref(false), emoTab = ref('sticker');
async function doSend() { const t = draft.value; if (!t.trim()) return; draft.value = ''; emo.value = false; if (!(await sendChat(t))) draft.value = t; }
function putEmoji(e) {
  const el = draftEl.value;
  const a = el ? el.selectionStart : draft.value.length, b = el ? el.selectionEnd : a;
  draft.value = (draft.value.slice(0, a) + e + draft.value.slice(b)).slice(0, 500);
  nextTick(() => { if (el) { el.focus(); el.selectionStart = el.selectionEnd = a + e.length; } });
}
function sendStk(id) { emo.value = false; closeMenus(); sendSticker(id); }
const hhmm = (t) => { const d = new Date(t); return String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0'); };
watch(() => [st.chat.length, panel.value], () => { if (panel.value === 'chat') nextTick(() => { const b = chatBox.value; if (b) b.scrollTop = b.scrollHeight; }); });

// ---------- 会议悬浮窗（方案 A：独立小窗）与关闭确认 ----------
const tauriInvoke = (cmd, args) => window.__TAURI__?.core?.invoke(cmd, args);
const tauriListen = (ev, fn) => window.__TAURI__?.event?.listen(ev, fn);
const roomStartAt = ref(0);
const elapsedSec = ref(0);
const chatFloatVisible = ref(true);
const annotateDraw = ref(false);
const closeAskOpen = ref(false);
let elapsedTimer = 0;
let unFloatAct = null;
let unCloseAsk = null;

const elapsedStr = computed(() => {
  const s = elapsedSec.value;
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
  const p = (n) => String(n).padStart(2, '0');
  return h > 0 ? `${p(h)}:${p(m)}:${p(sec)}` : `${p(m)}:${p(sec)}`;
});

const currentSpeakerName = computed(() => {
  const id = st.speaker || st.lastSpeaker;
  if (!id) return '';
  if (id === st.me) return st.name || '我';
  const peer = st.peers.find((x) => x.id === id);
  return peer ? peer.name : '';
});

function enterFloatMode() {
  if (!inClient) return;
  closeAskOpen.value = false;
  syncFloatState();
  tauriInvoke('meet_float_enter');
}

async function forceCloseMeeting() {
  closeAskOpen.value = false;
  try { if (st.viaClient) await stopShare(); } catch {}
  try { await leave(); } catch {}
  tauriInvoke('meet_force_close');
}

function syncFloatState() {
  if (!inClient || !sharingSelf.value) return;
  const hands = st.peers.filter((p) => p.hand).map((p) => ({ id: p.id, name: p.name }));
  const waiting = (st.waiting || []).map((w) => ({ id: w.id, name: w.name }));
  const chat = (st.chat || []).slice(-24).map((m, idx) => ({
    id: m.id || `${m.t || 0}-${idx}`,
    name: m.name || '',
    text: m.text || '',
    sticker: !!m.sticker,
    me: !!m.me,
    t: m.t || 0,
  }));
  tauriInvoke('meet_float_sync', {
    state: {
      elapsed: elapsedStr.value,
      speaker: currentSpeakerName.value,
      mic: !!st.mic,
      cam: !!st.cam,
      unread: st.unread || 0,
      chatVisible: chatFloatVisible.value,
      isMod: !!iAmMod.value,
      wbMode: st.wb.mode || 'off',
      wbAllowAll: !!st.wb.allowAll,
      wbBaked: !!st.wb.baked,
      wbItems: st.wb.items || [],
      lasers: st.lasers || [],
      annotateDraw: annotateDraw.value,
      shareCtl: !!st.shareCtl,
      allowUnmute: !!st.settings.allowUnmute,
      locked: !!st.settings.lock,
      waiting,
      hands,
      chat,
      theme: localStorage.getItem('sd_theme') || 'auto',
    },
  });
}

watch(() => st.phase, (ph) => {
  clearInterval(elapsedTimer);
  if (ph === 'room') {
    roomStartAt.value = Date.now();
    elapsedSec.value = 0;
    elapsedTimer = setInterval(() => {
      elapsedSec.value = Math.max(0, Math.floor((Date.now() - roomStartAt.value) / 1000));
    }, 1000);
  } else {
    roomStartAt.value = 0;
    elapsedSec.value = 0;
    closeAskOpen.value = false;
  }
}, { immediate: true });

// 开始桌面共享自动进入右上角悬浮气泡；停止共享自动恢复完整会议窗口
watch(sharingSelf, (on, prev) => {
  if (!inClient) return;
  if (on && !prev) {
    syncFloatState();
    tauriInvoke('meet_float_enter');
  } else if (!on && prev) {
    annotateDraw.value = false;
    closeAskOpen.value = false;
    tauriInvoke('meet_float_exit', { showMeet: true });
    tauriInvoke('meet_annotate_mode', { visible: false, draw: false })?.catch?.(() => {});
  }
});

watch(
  () => [
    elapsedSec.value, currentSpeakerName.value, st.mic, !!st.cam, st.unread, chatFloatVisible.value,
    iAmMod.value, st.wb.mode, st.wb.allowAll, st.wb.baked, st.wb.items.length, st.lasers.length,
    annotateDraw.value, st.shareCtl, st.settings.allowUnmute, st.settings.lock,
    st.waiting.length, st.peers.filter((p) => p.hand).length, st.chat.length,
  ],
  () => { syncFloatState(); },
);

async function handleFloatAction(a) {
  if (!a || !a.type) return;
  switch (a.type) {
    case 'toggleMic': toggleMic(); break;
    case 'toggleCam': toggleCam(); break;
    case 'stopShare': stopShare(); break;
    case 'expandAll': tauriInvoke('meet_float_exit', { showMeet: true }); break;
    case 'toggleChatFloat':
      chatFloatVisible.value = !chatFloatVisible.value;
      tauriInvoke('meet_chat_mode', { visible: chatFloatVisible.value, interactive: false });
      break;
    case 'replyChat':
      chatFloatVisible.value = true;
      tauriInvoke('meet_chat_mode', { visible: true, interactive: true });
      break;
    case 'sendChat':
      if (a.text) sendChat(a.text);
      break;
    case 'toggleAnnotate':
      if (st.wb.mode === 'annotate') {
        annotateDraw.value = false;
        setWbMode('off');
      } else {
        setWbMode('annotate', undefined, true);
      }
      break;
    case 'toggleAnnotateDraw':
      annotateDraw.value = !annotateDraw.value;
      tauriInvoke('meet_annotate_mode', { visible: st.wb.mode === 'annotate', draw: annotateDraw.value })?.catch?.(() => {});
      break;
    case 'setWbBaked':
      setWbMode(undefined, undefined, !!a.baked);
      break;
    case 'setWbAllowAll':
      setWbMode(undefined, !!a.allowAll);
      break;
    case 'wbAdd':
      if (a.stroke) wbAdd(a.stroke);
      break;
    case 'wbLaser':
      wbLaser(a.x, a.y);
      break;
    case 'wbUndo': wbUndo(); break;
    case 'wbClear': wbClear(); break;
    case 'muteAll': muteAll(); break;
    case 'setSetting':
      if (a.key === 'locked') setSetting('lock', !!a.val);
      else setSetting(a.key, a.val);
      break;
    case 'setShareControl': setShareControl(!!a.on); break;
    case 'admit': admit(a.id); break;
    case 'deny': deny(a.id); break;
    case 'lowerHand': lowerHand(a.id); break;
  }
}

// 批注同步到客户端合成器（录制包含批注）与本机透明批注覆盖层
watch(
  () => [sharingSelf.value, st.wb.mode, st.wb.baked, st.wb.items.length],
  () => {
    const annOn = sharingSelf.value && st.wb.mode === 'annotate';
    syncAnnotateBake(st.wb.items, annOn && !!st.wb.baked);
    if (inClient) {
      if (!annOn) annotateDraw.value = false;
      tauriInvoke('meet_annotate_mode', { visible: annOn, draw: annOn && annotateDraw.value })?.catch?.(() => {});
    }
  },
);

onMounted(async () => {
  window.addEventListener('hashchange', onHash);
  window.addEventListener('resize', onResize);
  window.addEventListener('beforeunload', warnLeave);
  window.addEventListener('keydown', onScrKey);
  document.addEventListener('fullscreenchange', onFsChange);
  if (inClient) {
    unFloatAct = await tauriListen('meet-float-action', (ev) => handleFloatAction(ev.payload));
    unCloseAsk = await tauriListen('meet-close-ask', () => { closeAskOpen.value = true; });
  }
  // 客户端打开窗口时带了要做的事：发起一场新的，或者进某个会议号
  if (EMB && EMB.create && !roomOfHash()) {
    st.phase = 'starting';
    create(EMB.create.title || '', EMB.create.pass || '', { mic: true, cam: false });
  } else if (EMB && EMB.room && !roomOfHash()) location.hash = EMB.room;
  else onHash();
});
onBeforeUnmount(() => {
  window.removeEventListener('hashchange', onHash);
  window.removeEventListener('resize', onResize);
  window.removeEventListener('beforeunload', warnLeave);
  window.removeEventListener('keydown', onScrKey);
  document.removeEventListener('fullscreenchange', onFsChange);
  clearTimeout(scrIdleTimer);
  clearTimeout(stageFullTimer);
  clearTimeout(fsBarTimer);
  clearTimeout(fsSideTimer);
  if (typeof unFloatAct === 'function') unFloatAct();
  if (typeof unCloseAsk === 'function') unCloseAsk();
  clearInterval(elapsedTimer);
  exitScreenFull();
  endDrag();
  stopStallWatch();
  clearTimeout(tipTimer);
  clearInterval(recTick); clearInterval(recPoll); clearInterval(nowTimer);
  if (boxWatch) boxWatch.disconnect();
});
</script>

<template>
  <div class="root" :class="{ mac: isMac }">
    <!-- macOS 客户端：标题栏是透明的，顶上留一条能拖动窗口的地方 -->
    <div v-if="isMac && st.phase !== 'room'" class="dragbar" data-tauri-drag-region></div>

    <!-- 首页：加入会议；客户端里能发起；登录了的看得到自己的会议和录像 -->
    <main v-if="st.phase === 'home'" class="door">
      <div class="door-in">
        <header class="hero">
          <span class="logo" aria-hidden="true"><svg viewBox="0 0 24 24" class="ic" v-html="IC.cam"></svg></span>
          <div><h1>SuperDesk 会议</h1><p>{{ inClient ? '发起会议、共享这台电脑的屏幕' : '用浏览器参加会议；发起会议、共享屏幕请用客户端' }}</p></div>
        </header>
        <p v-if="st.err" class="err" role="alert">{{ st.err }}</p>
        <div class="cards" :class="{ two: inClient && st.logged }">
          <form class="card" @submit.prevent="goCode">
            <h2>加入会议</h2>
            <input id="m-code" v-model="code" placeholder="会议号或会议链接" autocomplete="off" autocapitalize="off" spellcheck="false" aria-label="会议号或会议链接">
            <button class="btn pri" :disabled="!code.trim()">加入</button>
          </form>
          <form v-if="inClient && st.logged" class="card" @submit.prevent="doCreate">
            <h2>发起会议</h2>
            <input v-model="title" placeholder="会议名称（可不填）" maxlength="60" autocomplete="off" aria-label="会议名称">
            <input v-model="newPass" placeholder="会议密码（可不设）" maxlength="40" autocomplete="off" aria-label="会议密码">
            <button class="btn pri" :disabled="st.busy">{{ st.busy ? '正在发起…' : '发起' }}</button>
          </form>
        </div>
        <p v-if="inClient && !st.logged" class="hint">发起会议需先登录账号。</p>
        <p v-else-if="!inClient && !st.logged" class="hint">无需登录即可参会，<a :href="loginUrl">登录</a>后可查看个人会议室与录像。</p>

        <section v-if="st.logged && st.mine" class="list">
          <div class="list-h"><h2>我的会议</h2><button v-if="!schedOpen" class="btn sm" @click="schedOpen = true">预约会议</button></div>
          <form v-if="schedOpen" class="card sched" @submit.prevent="doSched">
            <input v-model="sched.title" placeholder="会议名称（可不填）" maxlength="60" autocomplete="off" aria-label="会议名称">
            <div class="line">
              <input v-model="sched.when" type="datetime-local" required aria-label="开始时间">
              <select v-model.number="sched.minutes" aria-label="时长">
                <option :value="30">30 分钟</option><option :value="60">1 小时</option><option :value="90">1.5 小时</option><option :value="120">2 小时</option><option :value="180">3 小时</option>
              </select>
            </div>
            <input v-model="sched.pass" placeholder="会议密码（可不设）" maxlength="40" autocomplete="off" aria-label="会议密码">
            <select v-if="myRooms.length" v-model="sched.room" aria-label="会议室">
              <option value="">不用会议室</option>
              <option v-for="r in myRooms" :key="r.id" :value="r.id">会议室：{{ r.name }}{{ r.online ? '' : '（大屏离线）' }}</option>
            </select>
            <label class="chk"><input v-model="sched.waiting" type="checkbox"> 开等候室（放行后才能进）</label>
            <div class="line"><button class="btn pri">保存</button><button type="button" class="btn" @click="schedOpen = false">取消</button></div>
          </form>
          <div class="row-item">
            <div class="ri-main"><b>个人会议室</b><span class="mono">{{ fmtNo(st.mine.personal.id) }}</span><span v-if="st.mine.personal.live" class="live">{{ st.mine.personal.live }} 人在开</span></div>
            <button class="btn sm" @click="copyOf(st.mine.personal.id)">{{ copiedId === st.mine.personal.id ? '已复制' : '复制链接' }}</button>
            <button class="btn sm pri" @click="enterRoom(st.mine.personal.id)">进入</button>
          </div>
          <div v-for="m in st.mine.list" :key="m.id" class="row-item">
            <div class="ri-main"><b>{{ m.title }}</b><span>{{ fmtWhen(m.start) }} · {{ m.minutes }} 分钟 · <span class="mono">{{ fmtNo(m.id) }}</span>{{ m.pass ? ' · 有密码' : '' }}{{ m.roomName ? ' · 会议室：' + m.roomName : '' }}</span><span v-if="m.live" class="live">{{ m.live }} 人在开</span></div>
            <button class="btn sm" @click="copyOf(m.id)">{{ copiedId === m.id ? '已复制' : '复制链接' }}</button>
            <button class="btn sm" @click="onDelMeeting(m)">删除</button>
            <button class="btn sm pri" @click="enterRoom(m.id)">进入</button>
          </div>
        </section>

        <section v-if="st.logged && st.recs && st.recs.list.length" class="list">
          <div class="list-h"><h2>我的录像</h2></div>
          <div v-for="r in st.recs.list" :key="r.id" class="row-item wrap">
            <div class="ri-main">
              <b>{{ r.title }}</b>
              <span>{{ fmtWhen(r.startedAt) }} · {{ fmtDur(r.duration) }}{{ r.status === 'ready' ? ' · ' + fmtSize(r.size) : '' }}{{ r.video ? '' : ' · 只有声音' }}{{ r.speakers.length ? ' · ' + r.speakers.join('、') : '' }}</span>
              <span v-if="r.status !== 'ready'" :class="r.status === 'failed' ? 'bad' : 'live'">{{ REC_STATUS[r.status] || r.status }}{{ r.status === 'composing' ? ` ${r.progress}%` : '' }}{{ r.error ? '：' + r.error : '' }}</span>
              <span v-else-if="r.note">{{ r.note }}</span>
              <span>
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
      <div v-if="playing" class="modal-wrap" @click.self="playing = null">
        <div class="player" role="dialog" :aria-label="playing.title">
          <div class="mh"><strong>{{ playing.title }}</strong><button class="x" aria-label="关闭" @click="playing = null"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button></div>
          <video :src="playing.url" controls autoplay playsinline preload="metadata"></video>
        </div>
      </div>
    </main>

    <!-- 客户端发起会议的这一小会儿 -->
    <main v-else-if="st.phase === 'starting'" class="door">
      <div class="door-in narrow center"><div class="spin" aria-hidden="true"></div><p class="hint" role="status">正在发起会议…</p></div>
    </main>

    <!-- 进门前 -->
    <main v-else-if="st.phase === 'lobby'" class="door">
      <form class="door-in narrow card lobby" @submit.prevent="doJoin">
        <div class="lobby-h">
          <h1>{{ st.title }}</h1>
          <p class="hint"><span class="mono">{{ fmtNo(st.room) }}</span> · {{ st.start ? `预约在 ${fmtWhen(st.start)} 开始 · ` : '' }}{{ st.count ? `已有 ${st.count} 人在会议里` : '还没有人进来' }}</p>
        </div>
        <p v-if="st.err" class="err" role="alert">{{ st.err }}</p>
        <p v-if="st.recLobby" class="rec-note" role="note"><span class="dot"></span>这场会议正在录制：进去后你的声音和你共享的屏幕会被录下来（不录摄像头）。</p>
        <label class="fld"><span>你的名字</span><input v-model="name" :placeholder="st.logged ? '别人看到的名字（不填就用账号名）' : '别人看到的名字'" maxlength="30" autocomplete="name"></label>
        <label v-if="st.needPass" class="fld"><span>会议密码</span><input v-model="pass" type="password" maxlength="40" autocomplete="off"></label>
        <div class="toggles">
          <button type="button" class="tgl" :class="{ on: wantMic }" :aria-pressed="wantMic" @click="wantMic = !wantMic"><svg class="ic" viewBox="0 0 24 24" v-html="wantMic ? IC.mic : IC.micOff"></svg>{{ wantMic ? '麦克风开' : '麦克风关' }}</button>
          <button type="button" class="tgl" :class="{ on: wantCam }" :aria-pressed="wantCam" @click="wantCam = !wantCam"><svg class="ic" viewBox="0 0 24 24" v-html="wantCam ? IC.cam : IC.camOff"></svg>{{ wantCam ? '摄像头开' : '摄像头关' }}</button>
        </div>
        <div v-if="st.mics.length || st.cams.length" class="dev-picks">
          <select v-if="st.mics.length" :value="st.micId" aria-label="麦克风来源" @change="selectMic($event.target.value)">
            <option value="">默认麦克风</option>
            <option v-for="d in st.mics" :key="d.id" :value="d.id">{{ d.label }}</option>
          </select>
          <select v-if="st.cams.length" :value="st.camId" aria-label="摄像头来源" @change="selectCam($event.target.value)">
            <option value="">默认摄像头</option>
            <option v-for="d in st.cams" :key="d.id" :value="d.id">{{ d.label }}</option>
          </select>
        </div>
        <button class="btn pri big" :disabled="st.busy || (!name.trim() && !st.logged)">{{ st.busy ? '正在进入…' : '进入会议' }}</button>
      </form>
    </main>

    <!-- 等主持人放行 -->
    <main v-else-if="st.phase === 'waiting'" class="door">
      <div class="door-in narrow card center">
        <div class="spin" aria-hidden="true"></div>
        <h1>{{ st.title }}</h1>
        <p class="hint" role="status">已经告诉主持人了，等对方让你进入…</p>
        <button class="btn" @click="leave">不等了</button>
      </div>
    </main>

    <!-- 结束了 -->
    <main v-else-if="st.phase === 'ended'" class="door">
      <div class="door-in narrow card center">
        <h1>{{ st.ended }}</h1>
        <div class="line center">
          <button class="btn pri" @click="again">重新进入</button>
          <button v-if="inClient" class="btn" @click="closeWin">关闭窗口</button>
          <a v-else class="btn" :href="loginUrl">回控制台</a>
        </div>
      </div>
    </main>

    <!-- 会议中：左右整高分栏，左侧为会议主区（独立顶栏/画面/底栏），右侧栏整体外扩（独立 header/body/footer） -->
    <div v-else class="meet" :class="{ 'stage-full': stageFull }" @click="unlock(); closeMenus()" @pointermove="stageFull && bumpStageFullUi()">
      <div class="meet-main">
      <div v-if="stageFull && isMac" class="dragbar" data-tauri-drag-region></div>
      <button v-if="stageFull" class="btn sm stage-exit" :class="{ hidden: stageFullIdle, shifted: fsSideOpen || fsSidePinned }" title="退出页内全屏 (Esc)" @click.stop="toggleStageFull">
        <svg class="ic" viewBox="0 0 24 24" v-html="IC.unfull"></svg><span>退出全屏</span>
      </button>
      <header v-show="!stageFull" class="top" :data-tauri-drag-region="inClient ? '' : undefined">
        <div class="t-l" :data-tauri-drag-region="inClient ? '' : undefined">
          <svg v-if="st.settings.lock" class="ic dim" viewBox="0 0 24 24" aria-label="会议已锁定" v-html="IC.lock"></svg>
          <strong class="ttl">{{ st.title }}</strong>
          <button class="pill" title="复制会议号和链接" @click.stop="copyLink"><span class="mono">{{ fmtNo(st.room) }}</span><svg class="ic" viewBox="0 0 24 24" v-html="copied ? IC.check : IC.copy"></svg></button>
          <button v-if="st.rec.on" class="recbadge" :disabled="!iAmHost" :title="iAmHost ? '停止录制' : `${st.rec.by || '主持人'}在录制这场会议：屏幕共享和所有人的声音`" :aria-label="'录制中 ' + recFor" @click.stop="onRecord"><span class="dot"></span>{{ recFor }}</button>
        </div>
        <div class="t-r">
          <button v-if="inClient && sharingSelf" class="btn sm pri" title="收起为右上角小气泡悬浮窗继续共享" @click.stop="enterFloatMode">收起悬浮</button>
          <button class="icon-btn" :class="{ on: st.danmakuOn }" :aria-pressed="st.danmakuOn" :title="st.danmakuOn ? '关闭弹幕' : '打开弹幕'" @click.stop="setDanmaku(!st.danmakuOn)"><svg class="ic" viewBox="0 0 24 24" v-html="IC.dm"></svg></button>
          <div v-if="!wbBoard && !screenStream && !sharingSelf" class="seg" role="group" aria-label="视图">
            <button :class="{ on: view === 'gallery' }" :aria-pressed="view === 'gallery'" title="画廊视图" @click.stop="setView('gallery')"><svg class="ic" viewBox="0 0 24 24" v-html="IC.grid"></svg></button>
            <button :class="{ on: view === 'speaker' }" :aria-pressed="view === 'speaker'" title="演讲者视图" @click.stop="setView('speaker')"><svg class="ic" viewBox="0 0 24 24" v-html="IC.speaker"></svg></button>
          </div>
          <button class="icon-btn" :class="{ on: stageFull }" :aria-pressed="stageFull" title="页内全屏（只看舞台区，隐藏顶栏、底栏和侧栏）" @click.stop="toggleStageFull"><svg class="ic" viewBox="0 0 24 24" v-html="IC.full"></svg></button>
          <button class="icon-btn side-tgl" :class="{ on: sideOpen }" :aria-expanded="sideOpen" :title="sideOpen ? '收起侧边栏' : '展开参会者与聊天'" @click.stop="toggleSide()">
            <svg class="ic" viewBox="0 0 24 24" v-html="IC.panel"></svg>
            <b v-if="!sideOpen && sideBadge" class="s-dot">{{ sideBadge > 99 ? '99+' : sideBadge }}</b>
          </button>
        </div>
      </header>

      <div class="notes">
        <p v-if="st.reconnecting" class="tip" role="status">连接断了，正在重新连接…</p>
        <p v-else-if="st.tip" class="tip" role="status"><span>{{ st.tip }}</span><button class="x" aria-label="关闭提示" @click.stop="st.tip = ''"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button></p>
        <p v-if="iAmMod && st.waiting.length && panel !== 'people'" class="tip info" role="status">
          <span>{{ st.waiting.length === 1 ? `${st.waiting[0].name} 在等着进入会议` : `${st.waiting.length} 个人在等着进入会议` }}</span>
          <button class="btn sm pri" @click.stop="admit()">{{ st.waiting.length === 1 ? '准入' : '全部准入' }}</button>
          <button class="btn sm" @click.stop="togglePanel('people')">查看</button>
        </p>
      </div>

      <div class="body">
        <section class="stage" :class="{ staged }">
          <!-- 主区域：白板 / 别人共享的屏幕 / 自己共享的实时预览 / 演讲者视图 -->
          <div v-if="wbBoard || screenStream || sharingSelf" ref="mainEl" class="main" :class="{ 'scr-full': scrFull, 'scr-rot': scrRot, zoomed: scrScale > 1, 'wb-bg': wbBoard }" @pointerdown="selLayer = ''" @pointermove="scrFull && bumpScrUi()" @dblclick="!wbActive && (screenStream || sharingSelf) && toggleScreenFull()" @touchstart="onScrTouchStart" @touchmove="onScrTouchMove" @touchend="onScrTouchEnd" @wheel="onScrWheel">
            <div v-if="wbBoard" class="wb-sheet"></div>
            <video v-else-if="screenStream" ref="screenVid" v-stream="screenStream" class="fit" :style="scrStyle" autoplay playsinline muted @loadedmetadata="onVidSize" @resize="onVidSize"></video>
            <video v-else-if="st.ownScreen" ref="screenVid" v-stream="st.ownScreen" class="fit" autoplay playsinline muted @loadedmetadata="onVidSize" @resize="onVidSize"></video>
            <div v-else class="board" :style="boxStyle"><span>正在加载共享画面实时预览…</span></div>
            <!-- 协作白板 / 画面批注画布 -->
            <canvas v-if="wbActive" ref="wbEl" class="wb-cv" :class="{ draw: wbCanDraw }" :style="wbBoard ? {} : boxStyle" @pointerdown.stop="onWbDown" @pointermove="onWbMove" @pointerup="onWbUp" @pointercancel="onWbUp"></canvas>
            <div v-if="wbActive && st.lasers.length" class="wb-lasers" :style="wbBoard ? {} : boxStyle">
              <span v-for="ls in st.lasers" :key="ls.by" class="laser" :style="{ left: ls.x * 100 + '%', top: ls.y * 100 + '%' }"><i>{{ ls.name }}</i></span>
            </div>
            <!-- 白板工具条 -->
            <div v-if="wbActive" class="wb-bar" @pointerdown.stop @click.stop>
              <template v-if="wbCanDraw">
                <button v-for="[k, lb] in [['pen','画笔'],['hl','荧光'],['line','直线'],['arrow','箭头'],['rect','矩形'],['laser','激光']]" :key="k" class="btn sm" :class="{ pri: wbTool === k }" @click="wbTool = k">{{ lb }}</button>
                <span class="wb-sep"></span>
                <button v-for="c in wbColors" :key="c" class="wb-dot" :class="{ on: wbColor === c }" :style="{ background: c }" @click="wbColor = c"></button>
                <span class="wb-sep"></span>
                <button class="btn sm" @click="wbUndo">撤销</button>
                <button class="btn sm" @click="wbClear">清屏</button>
              </template>
              <button class="btn sm" @click="saveWbPng">存图</button>
              <label v-if="wbCanManage" class="chk mini"><input type="checkbox" :checked="st.wb.allowAll" @change="setWbMode(undefined, $event.target.checked)">全员可画</label>
              <button v-if="wbCanManage" class="btn sm danger-fill" @click="setWbMode('off')">关闭</button>
            </div>
            <!-- 图层的操作框：画面本身已经合成在推出去的那一路里，这里只是透明的框，用来拖动、改大小、去掉 -->
            <div v-if="showBoard && layers.length" class="layers" :style="boxStyle">
              <div
                v-for="l in layers" :key="l.id" class="layer" :class="[l.kind, { round: l.round, sel: selLayer === l.id }]" :style="layerStyle(l)"
                tabindex="0" role="group" :aria-label="(l.kind === 'cam' ? '摄像头小窗' : '图片') + '图层：拖动或用方向键移动，加减号改大小，Delete 去掉'"
                @pointerdown.stop="startDrag($event, l, 'move')" @focus="selLayer = l.id" @keydown="onLayerKey($event, l)"
              >
                <div v-if="phText(l)" class="ph">{{ phText(l) }}</div>
                <button class="lbtn lx" title="去掉这个图层" aria-label="去掉这个图层" @pointerdown.stop @click.stop="delLayer(l.id)"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button>
                <button v-if="l.srcType !== 'text'" class="lbtn lr" :title="l.round ? '改成方形' : '改成圆形'" :aria-label="l.round ? '改成方形' : '改成圆形'" @pointerdown.stop @click.stop="setLayer(l.id, { round: !l.round })"><svg class="ic" viewBox="0 0 24 24"><rect v-if="l.round" x="5" y="5" width="14" height="14" rx="2" /><circle v-else cx="12" cy="12" r="7" /></svg></button>
                <button v-if="l.kind === 'cam' && st.layerMatte" class="lbtn lm" :class="{ on: l.matte }" :title="l.matte ? '保留背景' : '去掉背景（只留人）'" :aria-label="l.matte ? '保留背景' : '去掉背景（只留人）'" @pointerdown.stop @click.stop="setLayer(l.id, { matte: !l.matte })"><svg class="ic" viewBox="0 0 24 24"><circle cx="12" cy="8" r="3.5" /><path d="M5 20c0-3.9 3.1-7 7-7s7 3.1 7 7" /><path v-if="!l.matte" d="M3 3l18 18" /></svg></button>
                <span class="lh" title="拖动改大小" @pointerdown.stop="startDrag($event, l, 'size')"></span>
              </div>
            </div>
            <!-- OBS 风格场景图层面板 -->
            <div v-if="showBoard" class="obs-panel" @pointerdown.stop @click.stop>
              <div class="obs-h">
                <strong>图层 ({{ st.scene.length }})</strong>
                <div class="obs-add-wrap">
                  <button class="btn sm pri" @click="addMenu = !addMenu">+ 添加来源</button>
                  <div v-if="addMenu" class="obs-add-menu">
                    <button @click="onAddSource('text')"><b>文字信息</b><span>标题、字幕、公告条</span></button>
                    <button @click="onAddSource('img')"><b>图片</b><span>Logo、水印、PPT 贴图</span></button>
                    <button @click="onAddSource('video')"><b>视频文件</b><span>本地 MP4 / WebM 循环播放</span></button>
                    <button @click="onAddSource('cam')"><b>摄像头</b><span>本机摄像头或当前机位</span></button>
                    <button v-for="d in extCams" :key="d.id" @click="onAddSource('ext:' + d.id)"><b>多机位：{{ d.label }}</b><span>实时画中画</span></button>
                    <button @click="onAddSource('screen')"><b>屏幕 / 虚拟屏</b><span>叠加另一块屏幕或窗口</span></button>
                  </div>
                </div>
                <button class="btn sm" @click="board = false; addMenu = false">完成</button>
              </div>
              <input ref="imgPick" type="file" accept="image/png,image/jpeg,image/webp,image/gif" hidden @change="onImgPick">
              <input ref="imgRepPick" type="file" accept="image/png,image/jpeg,image/webp,image/gif" hidden @change="onImgReplace">
              <input ref="vidPick" type="file" accept="video/mp4,video/webm,video/quicktime" hidden @change="onVidPick">
              <div class="obs-list">
                <p v-if="!st.scene.length" class="obs-empty">点「+ 添加来源」自由叠加文字、图片、视频、摄像头、多机位或虚拟屏</p>
                <div v-for="l in sceneTopDown" :key="l.id" class="obs-row" :class="{ sel: selLayer === l.id, hid: l.visible === false }" @click="selLayer = l.id">
                  <i class="obs-tag">{{ SRC_BADGE[l.srcType] || '层' }}</i>
                  <span class="obs-nm">{{ l.name || '图层' }}</span>
                  <button class="obs-ic" :title="l.visible === false ? '显示' : '隐藏'" @click.stop="toggleLayerVis(l.id)">{{ l.visible === false ? '○' : '●' }}</button>
                  <button class="obs-ic" title="上移一层" @click.stop="moveLayer(l.id, 1)">↑</button>
                  <button class="obs-ic" title="下移一层" @click.stop="moveLayer(l.id, -1)">↓</button>
                  <button class="obs-ic" title="删除" @click.stop="delLayer(l.id)">×</button>
                </div>
              </div>
              <div v-if="curLayer" class="obs-prop">
                <template v-if="curLayer.srcType === 'text'">
                  <textarea :value="curLayer.text" rows="2" placeholder="输入文字内容" @input="updateTextLayer(curLayer.id, { text: $event.target.value })"></textarea>
                  <div class="obs-row-ctl">
                    <button v-for="[k, lb] in [['pill','深色'],['brand','品牌红'],['light','白底'],['none','透明']]" :key="k" class="btn sm" :class="{ pri: curLayer.bg === k }" @click="updateTextLayer(curLayer.id, { bg: k })">{{ lb }}</button>
                  </div>
                  <label class="obs-rng"><span>字号 {{ curLayer.fontSize }}</span><input type="range" min="24" max="80" :value="curLayer.fontSize" @input="updateTextLayer(curLayer.id, { fontSize: +$event.target.value })"></label>
                </template>
                <template v-else-if="curLayer.srcType === 'cam' || curLayer.srcType === 'multicam'">
                  <select class="obs-sel" :value="curLayer.camSrc || 'native'" @change="setLayerCamSource(curLayer.id, $event.target.value)">
                    <option value="native">本机原生摄像头{{ st.layerMatte ? '（支持去背景）' : '' }}</option>
                    <option v-for="d in extCams" :key="d.id" :value="'ext:' + d.id">多机位：{{ d.label }}</option>
                    <option v-for="c in st.cams" :key="c.id" :value="'dev:' + c.id">摄像头：{{ c.label }}</option>
                  </select>
                  <div class="obs-row-ctl">
                    <button class="btn sm" @click="setLayer(curLayer.id, { round: !curLayer.round })">{{ curLayer.round ? '切方形' : '切圆形' }}</button>
                    <button v-if="curLayer.kind === 'cam' && st.layerMatte" class="btn sm" :class="{ pri: curLayer.matte }" @click="setLayer(curLayer.id, { matte: !curLayer.matte })">{{ curLayer.matte ? '人像去背景：开' : '人像去背景：关' }}</button>
                  </div>
                </template>
                <template v-else-if="curLayer.srcType === 'video'">
                  <div class="obs-row-ctl">
                    <button class="btn sm" @click="toggleVideoLayer(curLayer.id)">{{ curLayer.playing ? '暂停' : '播放' }}</button>
                    <label class="chk"><input type="checkbox" :checked="curLayer.loop" @change="setVideoLoop(curLayer.id, $event.target.checked)"> 循环</label>
                    <button class="btn sm" @click="setLayer(curLayer.id, { round: !curLayer.round })">{{ curLayer.round ? '方形' : '圆形' }}</button>
                  </div>
                </template>
                <template v-else-if="curLayer.srcType === 'img'">
                  <div class="obs-row-ctl">
                    <button class="btn sm" @click="imgRepPick && imgRepPick.click()">更换图片</button>
                    <button class="btn sm" @click="setLayer(curLayer.id, { round: !curLayer.round })">{{ curLayer.round ? '方形' : '圆形' }}</button>
                  </div>
                </template>
                <template v-else-if="curLayer.srcType === 'screen'">
                  <div class="obs-row-ctl">
                    <button class="btn sm" @click="addScreenLayer(curLayer.id)">更换屏幕 / 虚拟屏</button>
                    <button class="btn sm" @click="setLayer(curLayer.id, { round: !curLayer.round })">{{ curLayer.round ? '方形' : '圆形' }}</button>
                  </div>
                </template>
              </div>
            </div>
            <span v-if="wbBoard" class="tag">协作白板</span>
            <span v-else-if="screenStream" class="tag">{{ sharer.name }} 的共享</span>
            <span v-else-if="sharingSelf" class="tag">正在共享：{{ shareLabel }}</span>
            <div v-if="!wbBoard && (screenStream || sharingSelf)" class="scr-ctls" :class="{ hidden: scrFull && scrIdle }" @click.stop @touchstart.stop>
              <button v-if="sharingSelf && st.layerOk" class="btn sm" :class="{ pri: board }" @click="board = !board"><svg class="ic" viewBox="0 0 24 24" v-html="IC.layers"></svg><span>场景图层</span></button>
              <button v-if="canToggleAnnotate || wbAnnotate" class="btn sm" :class="{ pri: wbAnnotate }" @click="toggleAnnotate"><svg class="ic" viewBox="0 0 24 24" v-html="IC.pen"></svg><span>{{ wbAnnotate ? '退出批注' : '批注' }}</span></button>
              <button v-if="screenStream && scrScale > 1.05" class="btn sm" title="还原缩放" @click="resetScrZoom">{{ scrScale.toFixed(1) }}×</button>
              <button v-if="sharer && sharer.ctl" class="btn sm" title="对方在电脑上点了接受后，你就能操作那台电脑" @click="requestControl(sharer)">请求控制</button>
              <button class="btn sm" :title="scrFull ? '退出全屏 (Esc)' : '全屏观看共享画面'" @click="toggleScreenFull"><svg class="ic" viewBox="0 0 24 24" v-html="scrFull ? IC.unfull : IC.full"></svg><span>{{ scrFull ? '退出全屏' : '全屏' }}</span></button>
            </div>
          </div>
          <div v-else-if="mainTile" class="main tile" :class="{ speaking: st.speaker === mainTile.id && !mainTile.muted }">
            <video v-if="mainTile.cam" v-stream="mainTile.cam" class="fit" :class="{ mirror: mainTile.mirror }" autoplay playsinline muted></video>
            <div v-else class="avatar" aria-hidden="true">{{ initial(mainTile.name) }}</div>
            <span class="tag">
              <svg v-if="mainTile.muted" class="ic off" viewBox="0 0 24 24" v-html="IC.micOff"></svg>
              {{ mainTile.name }}{{ mainTile.me ? '（我）' : '' }}{{ mainTile.host ? ' · 主持人' : '' }}
            </span>
            <button v-if="pinned === mainTile.id" class="btn sm corner" @click.stop="pinned = ''">取消固定</button>
          </div>

          <div v-if="staged && (strip.length || hidden > 0)" class="strip">
            <button v-for="t in strip" :key="t.id" class="tile" :class="{ speaking: st.speaker === t.id && !t.muted }" :disabled="t.me || !!screenStream || sharingSelf" :title="t.me || screenStream ? '' : '放大看这个人'" @click="onTile(t)">
              <video v-if="t.cam" v-stream="t.cam" :class="{ mirror: t.mirror }" autoplay playsinline muted></video>
              <span v-else class="avatar" aria-hidden="true">{{ initial(t.name) }}</span>
              <span class="tag">
                <svg v-if="t.hand" class="ic hand" viewBox="0 0 24 24" v-html="IC.hand"></svg>
                <svg v-if="t.muted" class="ic off" viewBox="0 0 24 24" v-html="IC.micOff"></svg>
                {{ t.name }}{{ t.me ? '（我）' : '' }}
              </span>
            </button>
            <button v-if="hidden > 0" class="more" @click.stop="togglePanel('people')">还有 {{ hidden }} 人</button>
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
            <button class="x" aria-label="上一页" :disabled="page === 0" @click.stop="page--"><svg class="ic" viewBox="0 0 24 24" v-html="IC.left"></svg></button>
            <span>{{ page + 1 }} / {{ pages }}</span>
            <button class="x" aria-label="下一页" :disabled="page >= pages - 1" @click.stop="page++"><svg class="ic" viewBox="0 0 24 24" v-html="IC.right"></svg></button>
          </div>

          <!-- 弹幕：聊天消息从画面右边飘到左边 -->
          <div v-if="st.danmakuOn" class="dm-layer" aria-hidden="true">
            <div v-for="d in st.danmaku" :key="d.id" class="dm" :class="{ mine: d.me, stk: !!d.sticker }" :style="{ top: 12 + d.lane * 44 + 'px' }">
              <span class="dm-n">{{ d.name }}</span>
              <img v-if="d.sticker && sticker(d.sticker)" :src="sticker(d.sticker).src" alt="">
              <span v-else>{{ d.text || (d.sticker ? '[表情]' : '') }}</span>
            </div>
          </div>
        </section>
      </div>

      <!-- 手机扫码：二维码里是一次性的手机码，5 分钟内有效 -->
      <div v-if="st.phoneQr" class="modal-wrap" @click.self="hidePhoneQr">
        <div class="modal qr-box" role="dialog" aria-label="用手机当摄像头、麦克风" @click.stop>
          <button class="x m-x" aria-label="关闭" @click="hidePhoneQr"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button>
          <h3>添加多机位设备</h3>
          <p class="muted">用手机、平板或另一台设备扫码接入，可同时连接多个机位并随时切换或用于图层。</p>
          <div v-if="qrLeft" class="qr" v-html="qrSvg"></div>
          <div v-else class="qr qr-old"><button class="btn" @click="showPhoneQr">二维码已过期，点击刷新</button></div>
          <p v-if="st.phoneQr.warn" class="qr-warn">{{ st.phoneQr.warn }}</p>
          <p class="muted small">{{ qrLeft ? `${Math.floor(qrLeft / 60)}:${String(qrLeft % 60).padStart(2, '0')} 内有效` : '' }} · <span class="sel-text qr-url">{{ st.phoneQr.url }}</span></p>
        </div>
      </div>

      <!-- 邀请会议室：输大屏上的 6 位投屏码（协议 10.10） -->
      <div v-if="roomInviteOpen" class="modal-wrap" @click.self="roomInviteOpen = false">
        <form class="modal qr-box" role="dialog" aria-label="邀请会议室" @click.stop @submit.prevent="doInviteRoom">
          <button type="button" class="x m-x" aria-label="关闭" @click="roomInviteOpen = false"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button>
          <h3>邀请会议室</h3>
          <p class="muted">输入会议室大屏上的 6 位投屏码</p>
          <input v-model="roomCode" inputmode="numeric" maxlength="7" placeholder="投屏码" autocomplete="off" aria-label="投屏码">
          <button class="btn pri" :disabled="roomCode.replace(/\D/g, '').length !== 6">邀请</button>
        </form>
      </div>

      <!-- 选择要共享的内容（只在客户端里） -->
      <div v-if="picker" class="modal-wrap" @click.self="picker = false">
        <div class="modal pick" role="dialog" aria-label="选择要共享的内容" @click.stop>
          <div class="pk-h">
            <h3>共享屏幕</h3>
            <div class="seg big" role="tablist">
              <button role="tab" :aria-selected="pickTab === 'screen'" :class="{ on: pickTab === 'screen' }" @click="pickTab = 'screen'"><svg class="ic" viewBox="0 0 24 24" v-html="IC.monitor"></svg>屏幕</button>
              <button role="tab" :aria-selected="pickTab === 'apps'" :class="{ on: pickTab === 'apps' }" @click="pickTab = 'apps'"><svg class="ic" viewBox="0 0 24 24" v-html="IC.apps"></svg>应用窗口<b v-if="pickApps.length" class="cnt">{{ pickApps.length }}</b></button>
            </div>
            <button class="x" aria-label="关闭" @click="picker = false"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button>
          </div>
          <div class="pk-body">
            <p v-if="pickLoading" class="hint center">正在读取这台电脑的屏幕和应用…</p>
            <p v-else-if="!st.targets" class="hint center">读不到这台电脑的屏幕和应用。</p>
            <div v-else-if="pickTab === 'screen'" class="pk-screens">
              <button v-for="s in st.targets.screens" :key="s.id" class="pk-scr" :class="{ on: pickScreen === s.id }" :aria-pressed="pickScreen === s.id" @click="pickScreen = s.id" @dblclick="doShare">
                <span class="scr-art" :style="{ aspectRatio: s.w && s.h ? s.w + '/' + s.h : '16/9' }"><svg class="ic" viewBox="0 0 24 24" v-html="IC.monitor"></svg></span>
                <b>{{ s.name }}</b>
                <span>{{ s.w && s.h ? `${s.w} × ${s.h}` : '' }}{{ s.primary ? ' · 主屏幕' : '' }}</span>
                <i v-if="pickScreen === s.id" class="ok"><svg class="ic" viewBox="0 0 24 24" v-html="IC.check"></svg></i>
              </button>
            </div>
            <template v-else>
              <p class="hint">勾选要共享的应用，其余窗口与桌面不会显示。</p>
              <p v-if="!st.targets.apps.length" class="hint center">没有打开着窗口的应用。</p>
              <div class="pk-apps">
                <button v-for="a in st.targets.apps" :key="a.pid" class="pk-app" :class="{ on: pickApps.includes(a.pid) }" :aria-pressed="pickApps.includes(a.pid)" @click="togglePickApp(a.pid)">
                  <img v-if="a.icon" :src="'data:image/png;base64,' + a.icon" alt="">
                  <span v-else class="noico">{{ initial(a.name) }}</span>
                  <b>{{ a.name }}</b>
                  <span>{{ a.n > 1 ? a.n + ' 个窗口' : '' }}</span>
                  <i class="box"><svg v-if="pickApps.includes(a.pid)" class="ic" viewBox="0 0 24 24" v-html="IC.check"></svg></i>
                </button>
              </div>
            </template>
          </div>
          <div class="pk-f">
            <label class="chk"><input v-model="pickAudio" type="checkbox"> <svg class="ic" viewBox="0 0 24 24" v-html="IC.sound"></svg>同时共享电脑的声音</label>
            <span class="grow"></span>
            <button class="btn" @click="picker = false">取消</button>
            <button class="btn pri" :disabled="!pickReady" @click="doShare">{{ pickTab === 'apps' && pickApps.length > 1 ? `共享 ${pickApps.length} 个应用` : '开始共享' }}</button>
          </div>
        </div>
      </div>

      <!-- 页内全屏底部与右侧边缘感应热区：鼠标移入自动悬浮唤出功能区和侧边聊天区 -->
      <div v-if="stageFull && !fsBarOpen" class="fs-hot-b" @pointerenter="onFsBarEnter"></div>
      <div v-if="stageFull && !fsSideOpen && !fsSidePinned" class="fs-hot-r" @pointerenter="onFsSideEnter"></div>

      <footer v-show="!stageFull || fsBarOpen" class="bar" :class="{ 'fs-float': stageFull }" @pointerenter="stageFull && onFsBarEnter()" @pointerleave="stageFull && onFsBarLeave()">
        <div class="bar-l">
          <div class="ctl-wrap split">
            <button class="ctl" :class="{ off: !micOn }" :disabled="st.micBusy" :title="ph && ph.mic ? '用的是手机的麦克风' : ''" @click.stop="toggleMic">
              <svg class="ic" viewBox="0 0 24 24" v-html="micOn ? IC.mic : IC.micOff"></svg><span>{{ micOn ? '静音' : '解除静音' }}</span>
            </button>
            <button class="ctl-up" :class="{ on: menu === 'mic' }" :aria-expanded="menu === 'mic'" aria-label="选择音频设备" title="选择麦克风和扬声器" @click.stop="toggleMenu('mic')">
              <svg class="ic" viewBox="0 0 24 24" v-html="IC.chev"></svg>
            </button>
            <div v-if="menu === 'mic'" class="menu left dev-menu" role="menu" @click.stop>
              <div class="menu-hd">本机麦克风</div>
              <button v-if="!st.mics.length" role="menuitem" disabled><span>未检测到本机麦克风</span></button>
              <button v-for="d in st.mics" :key="d.id" role="menuitem" class="dev-opt" :class="{ cur: !activeExtMicId && st.micId === d.id }" @click="selectMic(d.id); closeMenus()">
                <svg class="ic" viewBox="0 0 24 24" v-html="!activeExtMicId && st.micId === d.id ? IC.check : ''"></svg>
                <b>{{ d.label }}</b>
              </button>
              <template v-if="extMics.length">
                <div class="menu-hd">多机位麦克风</div>
                <button v-for="d in extMics" :key="d.id" role="menuitem" class="dev-opt" :class="{ cur: activeExtMicId === d.id }" @click="selectExtMic(d.id); closeMenus()">
                  <svg class="ic" viewBox="0 0 24 24" v-html="activeExtMicId === d.id ? IC.check : ''"></svg>
                  <b>{{ d.label }}</b>
                </button>
              </template>
              <template v-if="st.canSink && st.spks.length">
                <div class="menu-hd">扬声器</div>
                <button v-for="d in st.spks" :key="d.id" role="menuitem" class="dev-opt" :class="{ cur: st.spkId === d.id }" @click="selectSpk(d.id); closeMenus()">
                  <svg class="ic" viewBox="0 0 24 24" v-html="st.spkId === d.id ? IC.check : ''"></svg>
                  <b>{{ d.label }}</b>
                </button>
              </template>
            </div>
          </div>
          <div class="ctl-wrap split">
            <button class="ctl" :class="{ off: !camOn }" :disabled="st.camBusy" :title="ph && ph.cam ? '当前使用多机位摄像头' : ''" @click.stop="toggleCam">
              <svg class="ic" viewBox="0 0 24 24" v-html="camOn ? IC.cam : IC.camOff"></svg><span>{{ camOn ? '关闭视频' : '开启视频' }}</span>
            </button>
            <button class="ctl-up" :class="{ on: menu === 'cam' }" :aria-expanded="menu === 'cam'" aria-label="选择摄像头" title="选择摄像头" @click.stop="toggleMenu('cam')">
              <svg class="ic" viewBox="0 0 24 24" v-html="IC.chev"></svg>
            </button>
            <div v-if="menu === 'cam'" class="menu left dev-menu" role="menu" @click.stop>
              <div class="menu-hd">本机摄像头</div>
              <button v-if="!st.cams.length" role="menuitem" disabled><span>未检测到本机摄像头</span></button>
              <button v-for="d in st.cams" :key="d.id" role="menuitem" class="dev-opt" :class="{ cur: !activeExtCamId && st.camId === d.id }" @click="selectCam(d.id); closeMenus()">
                <svg class="ic" viewBox="0 0 24 24" v-html="!activeExtCamId && st.camId === d.id ? IC.check : ''"></svg>
                <b>{{ d.label }}</b>
              </button>
              <template v-if="extCams.length">
                <div class="menu-hd">多机位摄像头</div>
                <button v-for="d in extCams" :key="d.id" role="menuitem" class="dev-opt" :class="{ cur: activeExtCamId === d.id }" @click="selectExtCam(d.id); closeMenus()">
                  <svg class="ic" viewBox="0 0 24 24" v-html="activeExtCamId === d.id ? IC.check : ''"></svg>
                  <b>{{ d.label }}</b>
                </button>
              </template>
            </div>
          </div>
        </div>
        <div class="bar-c">
          <div v-if="canShare" class="ctl-wrap split">
            <button class="ctl share" :class="{ on: st.viaClient }" :disabled="st.screenBusy" @click.stop="onMainShareClick">
              <svg class="ic" viewBox="0 0 24 24" v-html="st.viaClient ? IC.stop : IC.screen"></svg>
              <span>{{ st.screenBusy ? '正在共享…' : st.viaClient ? '停止共享' : '共享屏幕' }}</span>
            </button>
            <button class="ctl-up" :class="{ on: menu === 'share' }" :aria-expanded="menu === 'share'" aria-label="切换共享方式" title="切换共享屏幕 / 应用" @click.stop="toggleMenu('share')">
              <svg class="ic" viewBox="0 0 24 24" v-html="IC.chev"></svg>
            </button>
            <div v-if="menu === 'share'" class="menu" role="menu" @click.stop>
              <button role="menuitem" @click="openPicker('screen')"><b>{{ st.viaClient ? '切换共享屏幕' : '共享屏幕' }}</b><span>选择整块显示器</span></button>
              <button role="menuitem" @click="openPicker('apps')"><b>{{ st.viaClient ? '切换为共享应用' : '共享应用窗口' }}</b><span>只共享选中的单个或多个应用</span></button>
              <button v-if="canToggleAnnotate" role="menuitem" @click="toggleAnnotate"><b>{{ wbAnnotate ? '关闭画面批注' : '开启画面批注' }}</b><span>在共享画面上直接画图标记</span></button>
              <button v-if="sharingSelf && st.layerOk" role="menuitem" @click="board = !board; closeMenus()"><b>{{ board ? '隐藏场景图层面板' : '场景图层（OBS）' }}</b><span>叠加文字、图片、视频、多机位、虚拟屏</span></button>
              <button v-if="sharingSelf" role="menuitem" @click="setShareControl(!st.shareCtl); closeMenus()"><b>{{ st.shareCtl ? '已允许请求控制 ✓' : '允许别人请求控制' }}</b><span>需在本机点接受后才可控制</span></button>
              <button v-if="st.viaClient" role="menuitem" class="danger" @click="stopShare(); closeMenus()"><b>停止共享</b></button>
            </div>
          </div>
          <button class="ctl" :class="{ on: wbBoard }" :disabled="!canUseBoard" :title="canUseBoard ? (wbBoard ? '关闭协作白板' : '在会议窗口内打开全员协作白板') : '正在共享屏幕，仅主持人或共享者可切换白板'" @click.stop="openWhiteboard">
            <svg class="ic" viewBox="0 0 24 24" v-html="IC.board"></svg><span>{{ wbBoard ? '关闭白板' : '白板' }}</span>
          </button>
          <button v-if="!canShare && canToggleAnnotate" class="ctl" :class="{ on: wbAnnotate }" title="在共享画面上开启/关闭全员批注" @click.stop="toggleAnnotate">
            <svg class="ic" viewBox="0 0 24 24" v-html="IC.pen"></svg><span>{{ wbAnnotate ? '关闭批注' : '批注' }}</span>
          </button>
          <div class="ctl-wrap">
            <button class="ctl" :class="{ on: st.phones.length > 0, warn: st.phones.some((d) => d.lost || d.bg) }" :aria-expanded="menu === 'phone'" title="连接多个机位设备（手机/平板/摄像头）" @click.stop="onPhone">
              <svg class="ic" viewBox="0 0 24 24" v-html="IC.phone"></svg><span>多机位</span>
              <i v-if="st.phones.length" class="num">{{ st.phones.length }}</i>
            </button>
            <div v-if="menu === 'phone' && st.phones.length" class="menu mc-menu" role="menu" @click.stop>
              <div class="menu-hd">已连接机位（{{ st.phones.length }} / 6）</div>
              <div v-for="d in st.phones" :key="d.id" class="mc-row">
                <div class="mc-info">
                  <b>{{ d.label }}</b>
                  <span>{{ d.lost ? '重连中…' : d.bg ? '后台暂停' : [d.cam && (d.cam.aux ? '辅机位' : '主画面'), d.mic && (!d.mic.paused ? '主麦' : '麦待命')].filter(Boolean).join(' · ') || '已连接' }}</span>
                </div>
                <button v-if="!d.lost && d.cam && d.cam.aux" class="btn sm" @click="selectExtCam(d.id)">切主画面</button>
                <button class="btn sm" @click="phoneOff('', d.id)">断开</button>
              </div>
              <button role="menuitem" @click="closeMenus(); showPhoneQr()"><b>+ 添加新机位</b><span>扫码接入更多手机或平板</span></button>
              <button v-if="st.phones.length > 1" role="menuitem" class="danger" @click="phoneOff(); closeMenus()"><b>断开全部机位</b></button>
            </div>
          </div>
          <button class="ctl" title="输会议室大屏上的投屏码，把会议室拉进这场会" @click.stop="roomInviteOpen = true">
            <svg class="ic" viewBox="0 0 24 24" v-html="IC.room"></svg><span>会议室</span>
          </button>
          <button v-if="iAmHost && (st.canRecord || st.rec.on)" class="ctl" :class="{ rec: st.rec.on }" :disabled="st.recBusy" @click.stop="onRecord">
            <svg class="ic" viewBox="0 0 24 24" v-html="IC.rec"></svg><span>{{ st.rec.on ? '停止录制' : '录制' }}</span>
          </button>
        </div>
        <div class="bar-r ctl-wrap">
          <button class="leave" :aria-expanded="menu === 'leave'" @click.stop="onLeave">{{ iAmHost ? '结束' : '离开' }}</button>
          <div v-if="menu === 'leave'" class="menu right" role="menu" @click.stop>
            <button role="menuitem" class="danger" @click="onEnd"><b>结束会议</b><span>所有人都会被请出去</span></button>
            <button role="menuitem" @click="doLeave"><b>离开会议</b><span>主持人交给{{ st.peers.some((p) => p.cohost) ? '联席主持人' : '最早进来的人' }}，会议继续</span></button>
          </div>
        </div>
      </footer>
      </div>

      <!-- 整体外扩的独立右侧栏（普通模式外扩整高；页内全屏下悬浮唤出，支持固定显示） -->
      <aside
        v-if="(!stageFull && sideOpen) || (stageFull && (fsSideOpen || fsSidePinned))"
        class="side"
        :class="{ 'fs-float': stageFull, pinned: stageFull && fsSidePinned }"
        aria-label="互动与参会者"
        @click.stop
        @pointerenter="stageFull && onFsSideEnter()"
        @pointerleave="stageFull && onFsSideLeave()"
      >
        <header class="sh" :data-tauri-drag-region="inClient && !stageFull ? '' : undefined">
          <div class="side-tabs" role="tablist">
            <button role="tab" :aria-selected="sideTab === 'chat'" :class="{ on: sideTab === 'chat' }" @click="setSideTab('chat')">聊天<b v-if="st.unread" class="t-bdg">{{ st.unread > 99 ? '99+' : st.unread }}</b></button>
            <button role="tab" :aria-selected="sideTab === 'people'" :class="{ on: sideTab === 'people' }" @click="setSideTab('people')">参会者 {{ all.length }}<b v-if="(iAmMod && st.waiting.length) || hands" class="t-bdg">{{ (iAmMod ? st.waiting.length : 0) + hands }}</b></button>
          </div>
          <button v-if="stageFull" class="x" :class="{ on: fsSidePinned }" :title="fsSidePinned ? '取消固定（鼠标移出自动隐藏）' : '固定显示侧边栏'" :aria-pressed="fsSidePinned" @click="toggleFsSidePin"><svg class="ic" viewBox="0 0 24 24" v-html="IC.pin"></svg></button>
          <button class="x" aria-label="收起侧边栏" @click="stageFull ? (fsSidePinned = false, fsSideOpen = false, openChat(false)) : toggleSide()"><svg class="ic" viewBox="0 0 24 24" v-html="IC.close"></svg></button>
        </header>
        <!-- 快捷互动条：举手 + 一键发表情 -->
        <div class="side-quick">
          <button class="btn sm" :class="{ pri: st.hand }" @click="toggleHand"><svg class="ic" viewBox="0 0 24 24" v-html="IC.hand"></svg><span>{{ st.hand ? '放下手' : '举手' }}</span></button>
          <div class="sq-stks">
            <button v-for="s in STICKERS.slice(0, 6)" :key="s.id" class="sq-stk" :title="s.name" @click="sendStk(s.id)"><img :src="s.src" alt=""></button>
          </div>
        </div>

        <template v-if="sideTab === 'people'">
          <div class="scroll">
            <template v-if="iAmMod && st.waiting.length">
              <div class="sub">等候中 · {{ st.waiting.length }}<button v-if="st.waiting.length > 1" class="btn sm" @click="admit()">全部准入</button></div>
              <ul>
                <li v-for="w in st.waiting" :key="w.id">
                  <span class="av">{{ initial(w.name) }}</span>
                  <span class="nm">{{ w.name }}</span>
                  <button class="btn sm pri" @click="admit(w.id)">准入</button>
                  <button class="btn sm" @click="deny(w.id)">拒绝</button>
                </li>
              </ul>
              <div class="sub">会议中</div>
            </template>
            <ul>
              <li v-for="t in all" :key="t.id" :class="{ wrap: openRow === t.id }">
                <span class="av">{{ initial(t.name) }}</span>
                <span class="nm">{{ t.name }}{{ t.me ? '（我）' : '' }}<small v-if="t.host">主持人</small><small v-else-if="t.cohost">联席主持人</small></span>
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
          <footer v-if="iAmMod" class="side-ft host">
            <button class="btn sm" @click="onMuteAll">全员静音</button>
            <label><input type="checkbox" :checked="st.settings.allowUnmute" @change="setSetting('allowUnmute', $event.target.checked)"> 允许成员自己解除静音</label>
            <label><input type="checkbox" :checked="st.settings.muteOnJoin" @change="setSetting('muteOnJoin', $event.target.checked)"> 进入会议时静音</label>
            <label><input type="checkbox" :checked="st.settings.waiting" @change="setSetting('waiting', $event.target.checked)"> 等候室（放行后才能进）</label>
            <label><input type="checkbox" :checked="st.settings.lock" @change="setSetting('lock', $event.target.checked)"> 锁定会议（不再进人）</label>
          </footer>
        </template>

        <template v-else>
          <div ref="chatBox" class="scroll msgs" aria-live="polite">
            <p v-if="!st.chat.length" class="empty">暂无消息</p>
            <div v-for="(m, i) in st.chat" :key="i" class="msg" :class="{ mine: m.me }">
              <div class="mh">{{ m.me ? '我' : m.name }} <time>{{ hhmm(m.t) }}</time></div>
              <img v-if="m.sticker && sticker(m.sticker)" class="stk" :src="sticker(m.sticker).src" :alt="sticker(m.sticker).name">
              <div v-else class="mt sel-text">{{ m.text || '[表情]' }}</div>
            </div>
          </div>
          <footer class="side-ft composer">
            <div v-if="emo" class="emo" role="dialog" aria-label="表情">
              <div class="emo-tabs" role="tablist">
                <button role="tab" :aria-selected="emoTab === 'sticker'" :class="{ on: emoTab === 'sticker' }" @click="emoTab = 'sticker'">动态表情</button>
                <button role="tab" :aria-selected="emoTab === 'emoji'" :class="{ on: emoTab === 'emoji' }" @click="emoTab = 'emoji'">表情符号</button>
              </div>
              <div v-if="emoTab === 'sticker'" class="stk-grid">
                <button v-for="s in STICKERS" :key="s.id" :title="s.name" :aria-label="'发送表情：' + s.name" @click="sendStk(s.id)"><img :src="s.src" alt=""></button>
              </div>
              <div v-else class="emoji-grid">
                <button v-for="e in EMOJI" :key="e" :aria-label="e" @click="putEmoji(e)">{{ e }}</button>
              </div>
            </div>
            <form class="send" @submit.prevent="doSend">
              <button type="button" class="x" :class="{ on: emo }" aria-label="表情" :aria-expanded="emo" @click="emo = !emo"><svg class="ic" viewBox="0 0 24 24" v-html="IC.smile"></svg></button>
              <input ref="draftEl" v-model="draft" placeholder="发给所有人" maxlength="500" autocomplete="off" aria-label="消息">
              <button class="x pri" aria-label="发送" :disabled="!draft.trim()"><svg class="ic" viewBox="0 0 24 24" v-html="IC.send"></svg></button>
            </form>
          </footer>
        </template>
      </aside>

      <!-- 共享期间点击窗口关闭按钮的二次确认弹窗 -->
      <div v-if="closeAskOpen" class="modal-mask" @click.self="closeAskOpen = false">
        <div class="modal-card" role="dialog" aria-modal="true" aria-label="正在共享屏幕">
          <h3>正在共享屏幕</h3>
          <p class="hint">可将会议窗口收起为右上角悬浮气泡继续共享，或直接停止共享并离开会议。</p>
          <div class="modal-acts">
            <button class="btn" @click="closeAskOpen = false">取消</button>
            <button class="btn danger-fill" @click="forceCloseMeeting">停止共享并离开</button>
            <button class="btn pri" @click="enterFloatMode">收起为悬浮窗</button>
          </div>
        </div>
      </div>
    </div>

    <!-- 通用页内确认弹窗（替代在 Tauri WebView 中可能被拦截的 window.confirm） -->
    <div v-if="confirmDlg" class="modal-mask" @click.self="confirmDlg = null">
      <div class="modal-card" role="dialog" aria-modal="true" :aria-label="confirmDlg.title">
        <h3>{{ confirmDlg.title }}</h3>
        <p class="hint">{{ confirmDlg.message }}</p>
        <div class="modal-acts">
          <button class="btn" @click="confirmDlg = null">取消</button>
          <button class="btn" :class="confirmDlg.danger ? 'danger-fill' : 'pri'" @click="runConfirm">{{ confirmDlg.okText }}</button>
        </div>
      </div>
    </div>
  </div>
</template>

<style>
#app{height:100%}
.root{height:100%;display:flex;flex-direction:column}
.dragbar{position:fixed;top:0;left:0;right:0;height:30px;z-index:50}
.ic{width:18px;height:18px;fill:none;stroke:currentColor;stroke-width:1.8;stroke-linecap:round;stroke-linejoin:round;flex:none}
.btn{display:inline-flex;align-items:center;justify-content:center;gap:6px;height:38px;padding:0 16px;border-radius:10px;border:1px solid var(--line);background:var(--card2);color:var(--fg);font:inherit;font-weight:500;cursor:pointer;text-decoration:none;white-space:nowrap;transition:background .15s,border-color .15s}
.btn:hover{background:var(--hover)}
.btn:disabled{opacity:.5;cursor:default}
.btn.pri{background:var(--brand);border-color:var(--brand);color:#fff}
.btn.pri:hover:not(:disabled){background:#B8333B}
.btn.sm{height:30px;padding:0 11px;font-size:12.5px;border-radius:8px}
.btn.big{height:46px;width:100%;font-size:15px}
.btn.danger-fill{background:#d93a3a;border-color:#d93a3a;color:#fff}
.btn.danger-fill:hover{background:#e54848}
.modal-mask{position:fixed;inset:0;z-index:200;background:rgba(0,0,0,.55);backdrop-filter:blur(4px);display:flex;align-items:center;justify-content:center;padding:16px}
.modal-card{width:100%;max-width:420px;background:var(--card);border:1px solid var(--line);border-radius:16px;padding:20px;display:flex;flex-direction:column;gap:12px;box-shadow:var(--sd-shadow-lg)}
.modal-card h3{margin:0;font-size:16px;font-weight:650}
.modal-acts{display:flex;justify-content:flex-end;gap:8px;margin-top:4px;flex-wrap:wrap}
.scr-ctls{transition:opacity .24s ease}
.scr-ctls.hidden{opacity:0;pointer-events:none}
:focus-visible{outline:2px solid var(--gold);outline-offset:2px}
.mono{font-family:var(--mono);letter-spacing:.02em}
.grow{flex:1}
.center{text-align:center;justify-content:center;align-items:center}
.line{display:flex;gap:8px}
.line.center{justify-content:center}
.line>input,.line>select{flex:1;min-width:0}
.hint{margin:0;color:var(--muted);font-size:13px;line-height:1.7}
.hint a{color:var(--gold)}
.err{margin:0;padding:10px 12px;border-radius:10px;background:color-mix(in srgb,var(--bad) 14%,transparent);color:var(--bad);font-size:13px}
.chk{display:flex;align-items:center;gap:8px;font-size:13px;cursor:pointer}
.chk input{width:16px;height:16px;accent-color:var(--brand);flex:none;margin:0}
.lnk{background:none;border:none;color:var(--gold);cursor:pointer;font-size:12px;padding:0 4px}
.spin{width:34px;height:34px;border-radius:50%;border:3px solid var(--line);border-top-color:var(--brand);animation:spin 1s linear infinite;margin:0 auto}
@keyframes spin{to{transform:rotate(360deg)}}

/* ---------- 会议外：首页、进门、等候、结束 ---------- */
.door{flex:1;overflow:auto;display:flex;justify-content:center;padding:56px 20px 40px;background:radial-gradient(1200px 500px at 50% -200px,color-mix(in srgb,var(--brand) 16%,transparent),transparent 70%),var(--bg)}
.door-in{width:100%;max-width:720px;display:flex;flex-direction:column;gap:18px}
.door-in.narrow{max-width:420px;margin:auto 0}
.door-in.narrow.center{gap:14px}
.door h1{margin:0;font-size:22px;font-weight:650;overflow-wrap:anywhere}
.door h2{margin:0;font-size:14px;font-weight:600}
.hero{display:flex;align-items:center;gap:14px}
.hero p{margin:3px 0 0;color:var(--muted);font-size:13px}
.logo{width:48px;height:48px;border-radius:14px;background:linear-gradient(135deg,#c2343d,#7d1c22);color:#fff;display:flex;align-items:center;justify-content:center;box-shadow:0 6px 18px color-mix(in srgb,var(--brand) 35%,transparent)}
.logo .ic{width:26px;height:26px}
.cards{display:grid;grid-template-columns:1fr;gap:14px}
.cards.two{grid-template-columns:1fr 1fr}
.card{background:var(--card);border:1px solid var(--line);border-radius:16px;padding:20px;display:flex;flex-direction:column;gap:12px;box-shadow:0 1px 2px rgba(0,0,0,.08)}
.door input:not([type=checkbox]),.door select{height:40px;padding:0 12px;border-radius:10px;border:1px solid var(--line);background:var(--input);color:var(--fg);font:inherit;width:100%;transition:border-color .15s}
.door input:focus{outline:none;border-color:var(--brand)}
.door input::placeholder{color:var(--ph)}
.list{display:flex;flex-direction:column;gap:8px}
.list-h{display:flex;align-items:center;justify-content:space-between;padding:4px 2px}
.row-item{display:flex;align-items:center;gap:6px;padding:12px 14px;border:1px solid var(--line);border-radius:12px;background:var(--card)}
.row-item.wrap{flex-wrap:wrap}
.ri-main{flex:1;min-width:0;display:flex;flex-direction:column;gap:2px;font-size:12.5px;color:var(--muted)}
.ri-main b{color:var(--fg);font-size:14px;font-weight:600;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.ri-main .live{color:var(--ok)}
.ri-main .bad{color:var(--bad)}
.door .ri-main select{height:auto;width:auto;font-size:12px;padding:0 2px;background:transparent;color:inherit;border:none}
.sched{padding:16px}
.lobby{gap:16px}
.lobby-h{display:flex;flex-direction:column;gap:4px}
.fld{display:flex;flex-direction:column;gap:6px;font-size:12.5px;color:var(--muted)}
.toggles{display:flex;gap:10px}
.dev-picks{display:grid;grid-template-columns:1fr 1fr;gap:8px}
.dev-picks select{height:36px;font-size:12.5px}
.tgl{flex:1;display:flex;align-items:center;justify-content:center;gap:8px;height:44px;border-radius:12px;border:1px solid var(--line);background:var(--card2);color:var(--muted);font:inherit;font-size:13px;cursor:pointer;transition:all .15s}
.tgl.on{color:var(--fg);border-color:color-mix(in srgb,var(--ok) 55%,var(--line));background:color-mix(in srgb,var(--ok) 10%,var(--card2))}
.rec-note{display:flex;align-items:center;gap:8px;margin:0;padding:9px 12px;border-radius:10px;background:rgba(229,57,53,.12);color:#e5534b;font-size:13px;line-height:1.5}
.dot{display:inline-block;width:8px;height:8px;border-radius:50%;background:#e53935;flex:none}
.modal-wrap{position:fixed;inset:0;z-index:40;background:rgba(5,7,10,.62);backdrop-filter:blur(3px);display:flex;align-items:center;justify-content:center;padding:16px}
.player{background:#111;border-radius:14px;padding:10px;width:min(960px,96vw);display:flex;flex-direction:column;gap:8px}
.player .mh{display:flex;align-items:center;gap:8px;color:#eee;padding:0 4px}
.player .mh strong{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.player video{width:100%;max-height:80vh;background:#000;border-radius:8px}

/* ---------- 会议中：直接映射 base.css 全端统一语义变量 ---------- */
.meet{--m-bg:var(--bg);--m-panel:var(--card);--m-raise:var(--card2);--m-line:var(--line);--m-fg:var(--fg);--m-muted:var(--muted);height:100%;display:flex;flex-direction:row;background:var(--m-bg);color:var(--m-fg);position:relative;overflow:hidden}
.meet-main{flex:1;min-width:0;height:100%;display:flex;flex-direction:column;position:relative}
:root[data-theme="light"] .meet .btn:hover{background:#eef1f6}
:root[data-theme="light"] .top{background:#ffffff;border-bottom-color:#e5e9f0}
:root[data-theme="light"] .bar{background:#ffffff;border-top-color:#e5e9f0}
:root[data-theme="light"] .ctl:hover:not(:disabled),
:root[data-theme="light"] .ctl.on,
:root[data-theme="light"] .ctl-up:hover,
:root[data-theme="light"] .ctl-up.on,
:root[data-theme="light"] .x:hover:not(:disabled),
:root[data-theme="light"] .x.on,
:root[data-theme="light"] .sq-stk:hover,
:root[data-theme="light"] .stk-grid button:hover,
:root[data-theme="light"] .menu.react>button:hover,
:root[data-theme="light"] .emoji-grid button:hover,
:root[data-theme="light"] .obs-row:hover,
:root[data-theme="light"] .side li:hover,
:root[data-theme="light"] .dev-menu .dev-opt.cur{background:rgba(15,23,42,.07)}
:root[data-theme="light"] .menu,
:root[data-theme="light"] .modal{box-shadow:0 12px 32px rgba(15,23,42,.14)}
:root[data-theme="light"] .menu>button:hover,
:root[data-theme="light"] .obs-add-menu button:hover{background:#eef1f6}
:root[data-theme="light"] .seg{background:#eef1f6}
:root[data-theme="light"] .seg button.on{background:#ffffff;color:#181c24;box-shadow:0 1px 2px rgba(15,23,42,.1)}
:root[data-theme="light"] .emo-tabs button.on{background:#e7ecf3;color:#181c24}
:root[data-theme="light"] .wb-bar{background:rgba(255,255,255,.95);color:#181c24;box-shadow:0 6px 20px rgba(15,23,42,.12)}
:root[data-theme="light"] .wb-dot{border-color:rgba(15,23,42,.2)}
:root[data-theme="light"] .wb-dot.on{border-color:#181c24}
:root[data-theme="light"] .pill:hover{border-color:#b8c2d0}
:root[data-theme="light"] .tile{background:#e8edf4}
:root[data-theme="light"] .avatar,
:root[data-theme="light"] .av{background:linear-gradient(135deg,#cbd5e1,#94a3b8);color:#1e293b}
:root[data-theme="light"] .sharing{background:radial-gradient(600px 300px at 50% 35%,rgba(53,196,106,.12),transparent 70%),#f3f5f9}
:root[data-theme="light"] .msg.mine .mt{background:#fde8ea;color:#181c24}
:root[data-theme="light"] .mc-row{background:rgba(15,23,42,.04)}
:root[data-theme="light"] .pk-scr,
:root[data-theme="light"] .pk-app{background:#f8fafc}
:root[data-theme="light"] .pk-scr:hover,
:root[data-theme="light"] .pk-app:hover{border-color:#94a3b8}
:root[data-theme="light"] .pk-scr.on,
:root[data-theme="light"] .pk-app.on{background:color-mix(in srgb,var(--brand) 8%,#ffffff)}
:root[data-theme="light"] .scr-art{background:linear-gradient(135deg,#e2e8f0,#cbd5e1);color:#64748b}
:root[data-theme="light"] .qr-warn{background:#fef3c7;color:#92400e}
:root[data-theme="light"] .qr-url{color:#475569}
:root[data-theme="light"] .tip{background:#ffffff;border-color:#dde2e8;color:#181c24;box-shadow:0 8px 24px rgba(15,23,42,.14)}
:root[data-theme="light"] .tip.info{background:#ffffff;border-color:#dde2e8;color:#181c24}
:root[data-theme="light"] .scr-ctls .btn,
:root[data-theme="light"] .ltools .btn{background:rgba(255,255,255,.92);color:#181c24;border-color:rgba(15,23,42,.14)}
:root[data-theme="light"] .menu-line{color:#1d4ed8}
:root[data-theme="light"] .send input,
:root[data-theme="light"] .obs-prop textarea,
:root[data-theme="light"] .obs-sel{background:#f8fafc;color:#181c24;border-color:#d5dce6}
:root[data-theme="light"] .send input:focus{border-color:#94a3b8;background:#ffffff}
:root[data-theme="light"] .obs-tag{background:rgba(15,23,42,.08);color:#9a6b24}
:root[data-theme="light"] .obs-ic:hover{background:rgba(15,23,42,.08);color:#181c24}
:root[data-theme="light"] .obs-add-menu,
:root[data-theme="light"] .emo{box-shadow:0 12px 28px rgba(15,23,42,.15)}
:root[data-theme="light"] .side-quick{background:#f8fafc}
:root[data-theme="light"] .side .nm small{background:rgba(180,120,20,.14);color:#9a6b24}
:root[data-theme="light"] .ctl.on .ic,
:root[data-theme="light"] .dev-menu .dev-opt .ic{color:#b45309}
:root[data-theme="light"] .tile{box-shadow:inset 0 0 0 1px rgba(15,23,42,.08)}
:root[data-theme="light"] .noico,
:root[data-theme="light"] .qr-old{background:#e2e8f0;color:#334155}
:root[data-theme="light"] .pk-app .box{border-color:#94a3b8}
:root[data-theme="light"] .player{background:#ffffff;color:#181c24;border:1px solid #dde2e8}
:root[data-theme="light"] .modal-card{box-shadow:0 18px 48px rgba(15,23,42,.18)}
.meet .btn{background:var(--m-raise);border-color:var(--m-line);color:var(--m-fg)}
.meet .btn:hover{background:#272c35}
.meet .btn.pri{background:var(--brand);border-color:var(--brand);color:#fff}
.meet .btn.danger-fill{background:#d93a3a;border-color:#d93a3a;color:#fff}
.x{display:inline-flex;align-items:center;justify-content:center;width:30px;height:30px;border:0;border-radius:8px;background:transparent;color:inherit;cursor:pointer;flex:none}
.x:hover:not(:disabled),.x.on{background:rgba(255,255,255,.09)}
.x:disabled{opacity:.35;cursor:default}
.x.pri{background:var(--brand);color:#fff;width:36px;height:36px;border-radius:10px}
.x.pri:disabled{opacity:.4}

.top{display:flex;align-items:center;gap:8px;height:38px;padding:0 10px 0 14px;flex:none;border-bottom:1px solid var(--m-line)}
.mac .top{height:38px;padding-left:78px}
.meet.stage-full .body{padding:0}
.meet.stage-full .main,
.meet.stage-full .tile{border-radius:0}
.fs-hot-b{position:fixed;left:0;right:0;bottom:0;height:22px;z-index:40}
.fs-hot-r{position:fixed;top:48px;right:0;bottom:24px;width:20px;z-index:40}
.bar.fs-float{position:fixed;left:50%;bottom:14px;transform:translateX(-50%);z-index:55;width:max-content;max-width:calc(100vw - 28px);margin-top:0;padding:6px 12px;border-radius:16px;border:1px solid var(--m-line);box-shadow:0 12px 32px rgba(0,0,0,.42);animation:fsUp .18s ease-out}
:root[data-theme="light"] .bar.fs-float{box-shadow:0 10px 28px rgba(15,23,42,.18)}
.bar.fs-float .bar-l,.bar.fs-float .bar-r{flex:none}
.side.fs-float{position:fixed;top:12px;right:12px;bottom:12px;height:auto;z-index:58;border-radius:14px;border:1px solid var(--m-line);box-shadow:0 14px 38px rgba(0,0,0,.45);animation:fsRight .18s ease-out}
:root[data-theme="light"] .side.fs-float{box-shadow:0 12px 32px rgba(15,23,42,.18)}
.side.fs-float .sh{height:44px}
@keyframes fsUp{from{opacity:0;transform:translate(-50%,10px)}to{opacity:1;transform:translate(-50%,0)}}
@keyframes fsRight{from{opacity:0;transform:translateX(14px)}to{opacity:1;transform:translateX(0)}}
.stage-exit{position:fixed;top:12px;right:14px;z-index:60;background:rgba(20,23,30,.88)!important;color:#fff!important;border-color:rgba(255,255,255,.18)!important;box-shadow:0 6px 18px rgba(0,0,0,.35);transition:opacity .24s ease,right .2s ease}
.stage-exit.shifted{right:364px}
.stage-exit.hidden{opacity:0;pointer-events:none}
:root[data-theme="light"] .stage-exit{background:rgba(255,255,255,.94)!important;color:#181c24!important;border-color:rgba(15,23,42,.15)!important;box-shadow:0 6px 18px rgba(15,23,42,.16)}
.t-l{flex:1;min-width:0;display:flex;align-items:center;gap:10px}
.t-r{display:flex;align-items:center;gap:8px}
.ttl{font-size:14.5px;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
.ic.dim{color:var(--m-muted);width:16px;height:16px}
.pill{display:inline-flex;align-items:center;gap:6px;height:26px;padding:0 9px;border-radius:999px;border:1px solid var(--m-line);background:transparent;color:var(--m-muted);font:inherit;font-size:12px;cursor:pointer;white-space:nowrap}
.pill:hover{color:var(--m-fg);border-color:#3a414c}
.pill .ic{width:14px;height:14px}
.recbadge{display:inline-flex;align-items:center;gap:6px;height:24px;padding:0 9px;border-radius:999px;border:none;background:rgba(229,57,53,.16);color:#ff6b62;font-size:12px;font-weight:600;font-variant-numeric:tabular-nums;cursor:pointer}
.recbadge:disabled{cursor:default}
.recbadge .dot{animation:recblink 1.6s infinite}
@keyframes recblink{50%{opacity:.25}}
.icon-btn{display:inline-flex;align-items:center;justify-content:center;width:28px;height:28px;border-radius:6px;border:0;background:transparent;color:var(--m-muted);cursor:pointer;transition:background .15s,color .15s}
.icon-btn:hover{color:var(--m-fg);background:rgba(255,255,255,.08)}
.icon-btn.on{color:var(--m-fg);background:var(--m-raise)}
:root[data-theme="light"] .icon-btn:hover{background:rgba(15,23,42,.07)}
:root[data-theme="light"] .icon-btn.on{background:rgba(15,23,42,.09)}
.side-tgl{position:relative}
.s-dot{position:absolute;top:-5px;right:-6px;min-width:16px;height:16px;padding:0 4px;border-radius:999px;background:#f0525a;color:#fff;font-size:10px;line-height:16px;text-align:center}
.side-tabs{flex:1;display:flex;gap:4px}
.side-tabs button{display:inline-flex;align-items:center;gap:5px;height:28px;padding:0 10px;border:0;border-radius:8px;background:transparent;color:var(--m-muted);font:inherit;font-size:13px;font-weight:500;cursor:pointer}
.side-tabs button.on{background:var(--m-raise);color:var(--m-fg);font-weight:600}
.t-bdg{min-width:16px;height:16px;padding:0 5px;border-radius:999px;background:#f0525a;color:#fff;font-size:10.5px;line-height:16px;text-align:center}
.side-quick{display:flex;align-items:center;gap:8px;padding:8px 10px;border-bottom:1px solid var(--m-line);background:rgba(255,255,255,.02)}
.sq-stks{flex:1;display:flex;align-items:center;justify-content:flex-end;gap:2px;overflow:hidden}
.sq-stk{border:0;background:transparent;padding:3px;border-radius:7px;cursor:pointer;display:flex;align-items:center;justify-content:center}
.sq-stk:hover{background:rgba(255,255,255,.09)}
.sq-stk img{width:26px;height:26px;display:block}
/* 白板与画面批注 */
.main.wb-bg{background:#f8fafc}
.wb-sheet{position:absolute;inset:0;background:#fff}
.wb-cv{position:absolute;inset:0;width:100%;height:100%;z-index:3;pointer-events:none}
.wb-cv.draw{pointer-events:auto;cursor:crosshair;touch-action:none}
.wb-lasers{position:absolute;inset:0;pointer-events:none;z-index:4}
.laser{position:absolute;width:12px;height:12px;margin:-6px 0 0 -6px;border-radius:50%;background:#ff3b30;box-shadow:0 0 10px 4px rgba(255,59,48,.65)}
.laser i{position:absolute;left:14px;top:-4px;padding:1px 6px;border-radius:4px;background:rgba(0,0,0,.7);color:#fff;font-style:normal;font-size:11px;white-space:nowrap}
.wb-bar{position:absolute;left:50%;bottom:12px;transform:translateX(-50%);z-index:6;display:flex;align-items:center;gap:5px;flex-wrap:wrap;justify-content:center;max-width:calc(100% - 24px);padding:6px 10px;border-radius:12px;background:rgba(20,23,29,.9);border:1px solid var(--m-line);backdrop-filter:blur(8px);box-shadow:0 8px 24px rgba(0,0,0,.45)}
.wb-sep{width:1px;height:18px;background:var(--m-line);margin:0 2px}
.wb-dot{width:18px;height:18px;border-radius:50%;border:2px solid rgba(255,255,255,.25);cursor:pointer;padding:0;flex:none}
.wb-dot.on{border-color:#fff;transform:scale(1.18)}
.seg{display:flex;border:0;border-radius:7px;overflow:hidden;flex:none;padding:2px;gap:2px;background:#12151a}
.seg button{display:flex;align-items:center;gap:6px;height:24px;padding:0 7px;border:0;border-radius:5px;background:transparent;color:var(--m-muted);font:inherit;font-size:12px;cursor:pointer}
.seg button.on{background:#2a2f38;color:#fff}
.seg .ic{width:16px;height:16px}

/* 统一全站提示气泡：顶部居中自适应胶囊，不再宽通栏/刺眼黄蓝底 */
.notes{position:absolute;top:50px;left:50%;transform:translateX(-50%);z-index:12;max-width:min(460px,calc(100% - 24px));display:flex;flex-direction:column;align-items:center;gap:6px;pointer-events:none}
.notes:empty{display:none}
.tip{pointer-events:auto;margin:0;padding:8px 12px 8px 14px;min-height:36px;border-radius:10px;background:#1e232c;border:1px solid #2e3542;box-shadow:0 8px 24px rgba(0,0,0,.38);color:#eef1f7;font-size:13px;line-height:1.45;display:inline-flex;align-items:center;gap:8px;max-width:100%}
.tip::before{content:'';width:7px;height:7px;border-radius:50%;background:#f59f00;flex:none}
.tip>span:first-child{flex:1;min-width:0}
.tip.info{background:#1e232c;border-color:#2e3542;color:#eef1f7}
.tip.info::before{background:#3b82f6}

.body{flex:1;min-height:0;display:flex;gap:10px;padding:10px 12px 0}
.stage{flex:1;min-width:0;min-height:0;display:flex;flex-direction:column;gap:10px;position:relative}
.stage.staged{flex-direction:row}
.grid{flex:1;min-height:0;display:grid;gap:10px}
.main{flex:1;min-width:0;min-height:0;position:relative;background:#000;border-radius:14px;overflow:hidden;touch-action:none}
.main.tile{background:var(--m-panel)}
.main video.fit{object-fit:contain;transform-origin:center center;will-change:transform}
.main.scr-full{position:fixed;inset:0;z-index:45;border-radius:0;width:100vw;height:100dvh}
.main.scr-full.scr-rot{width:100dvh;height:100vw;left:50%;top:50%;inset:auto;transform:translate(-50%,-50%) rotate(90deg);transform-origin:center center}
.scr-ctls{position:absolute;right:10px;top:10px;display:flex;align-items:center;gap:6px;z-index:4}
.scr-ctls .btn{background:rgba(16,21,28,.78);backdrop-filter:blur(6px)}
.strip{flex:none;width:212px;display:flex;flex-direction:column;gap:10px;overflow:hidden}
.strip .tile{flex:none;aspect-ratio:16/9;width:100%}
.more{flex:none;height:34px;border:1px dashed var(--m-line);border-radius:10px;background:transparent;color:var(--m-muted);font:inherit;font-size:12.5px;cursor:pointer}
.more:hover{color:var(--m-fg);border-color:var(--m-muted)}
.tile{position:relative;background:var(--m-panel);border:0;padding:0;border-radius:14px;overflow:hidden;min-height:0;min-width:0;display:flex;align-items:center;justify-content:center;box-shadow:inset 0 0 0 1px rgba(255,255,255,.04);outline:2px solid transparent;outline-offset:-2px;transition:outline-color .15s;color:inherit;font:inherit;cursor:pointer}
.tile:disabled{cursor:default}
.tile.speaking{outline-color:#35c46a}
.tile:focus-visible{outline-color:var(--gold)}
.tile video,.main video{width:100%;height:100%;object-fit:cover;display:block}
video.mirror{transform:scaleX(-1)}
.avatar{width:clamp(48px,22%,104px);aspect-ratio:1;border-radius:50%;background:linear-gradient(135deg,#3a4250,#262b34);color:#e9ecf1;display:flex;align-items:center;justify-content:center;font-size:clamp(18px,3.4vw,40px);font-weight:600}
.strip .avatar{width:46px;font-size:18px}
.tag{position:absolute;left:8px;bottom:8px;max-width:calc(100% - 16px);display:flex;align-items:center;gap:5px;padding:3px 9px;border-radius:8px;background:rgba(0,0,0,.55);backdrop-filter:blur(4px);color:#fff;font-size:12.5px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.tag .ic{width:14px;height:14px}
.ic.off{color:#f0525a}
.ic.hand{color:#f5c46a}
.corner{position:absolute;right:10px;top:10px}
.pager{display:flex;align-items:center;justify-content:center;gap:8px;font-size:12.5px;color:var(--m-muted)}

/* 自己在共享时主区域的状态卡 */
.sharing{position:absolute;inset:0;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:12px;padding:24px;text-align:center;background:radial-gradient(600px 300px at 50% 35%,rgba(53,196,106,.10),transparent 70%),#0f1216}
.sh-ic{width:64px;height:64px;border-radius:18px;background:rgba(53,196,106,.14);color:#35c46a;display:flex;align-items:center;justify-content:center}
.sh-ic .ic{width:32px;height:32px}
.sharing h3{margin:0;font-size:17px;font-weight:600;max-width:520px;overflow-wrap:anywhere}
.sharing p{margin:0;color:var(--m-muted);font-size:13px;max-width:460px;line-height:1.7}
.sh-acts{display:flex;gap:10px;margin-top:4px}
.sharing .chk{color:var(--m-muted);font-size:12.5px;margin-top:4px}
/* 图层：叠在共享画面预览上的操作框 */
.layers{position:absolute;pointer-events:none}
.board{position:absolute;display:flex;align-items:center;justify-content:center;padding:16px;border:1px dashed #3a4558;border-radius:10px;color:#8b97a8;font-size:13px;text-align:center}
.layer{position:absolute;border-radius:8px;line-height:0;pointer-events:auto;cursor:move;touch-action:none;user-select:none;outline:1px dashed rgba(255,255,255,.4);outline-offset:1px}
.layer.round{border-radius:50%}
.layer:hover,.layer.sel,.layer:focus-visible{outline:2px solid var(--brand);outline-offset:2px}
.layer>.ph{width:100%;height:100%;border-radius:inherit;display:flex;align-items:center;justify-content:center;background:rgba(29,35,44,.85);color:#aab4c2;font-size:12px;line-height:1.3;text-align:center}
.lbtn{position:absolute;top:-12px;width:26px;height:26px;border:0;border-radius:50%;background:#10151c;color:#fff;display:none;align-items:center;justify-content:center;cursor:pointer;box-shadow:0 1px 4px rgba(0,0,0,.5)}
.lbtn .ic{width:14px;height:14px}
.lbtn.lx{right:-12px}
.lbtn.lr{left:-12px}
.lbtn.lm{left:-12px;top:auto;bottom:-12px}
.lbtn.lm.on{background:var(--brand)}
.lh{position:absolute;right:-8px;bottom:-8px;width:16px;height:16px;border-radius:4px;background:var(--brand);cursor:nwse-resize;display:none;touch-action:none}
.layer:hover .lbtn,.layer.sel .lbtn,.layer:focus-within .lbtn{display:flex}
.layer:hover .lh,.layer.sel .lh,.layer:focus-within .lh{display:block}
.ltools{position:absolute;left:10px;top:10px;display:flex;gap:6px;z-index:2}
.ltools .btn{background:rgba(16,21,28,.85);backdrop-filter:blur(4px)}
/* OBS 风格场景图层面板 */
.obs-panel{position:absolute;right:12px;top:12px;width:276px;max-height:calc(100% - 24px);display:flex;flex-direction:column;background:rgba(20,23,29,.92);border:1px solid var(--m-line);border-radius:14px;backdrop-filter:blur(10px);box-shadow:0 12px 32px rgba(0,0,0,.55);z-index:5;overflow:visible}
.obs-h{display:flex;align-items:center;gap:6px;padding:10px 10px 10px 12px;border-bottom:1px solid var(--m-line)}
.obs-h strong{flex:1;font-size:13px}
.obs-add-wrap{position:relative}
.obs-add-menu{position:absolute;right:0;top:calc(100% + 6px);width:210px;padding:5px;border-radius:12px;background:var(--m-raise);border:1px solid var(--m-line);box-shadow:0 12px 28px rgba(0,0,0,.55);display:flex;flex-direction:column;gap:2px;z-index:8}
.obs-add-menu button{display:flex;flex-direction:column;align-items:flex-start;padding:7px 9px;border:0;border-radius:8px;background:transparent;color:var(--m-fg);font:inherit;text-align:left;cursor:pointer}
.obs-add-menu button:hover{background:#2a2f38}
.obs-add-menu b{font-size:12.5px;font-weight:600}
.obs-add-menu span{font-size:11px;color:var(--m-muted)}
.obs-list{max-height:200px;overflow-y:auto;padding:6px;display:flex;flex-direction:column;gap:3px}
.obs-empty{margin:10px 6px;font-size:12px;color:var(--m-muted);line-height:1.5;text-align:center}
.obs-row{display:flex;align-items:center;gap:6px;padding:5px 6px;border-radius:8px;cursor:pointer;font-size:12.5px}
.obs-row:hover{background:rgba(255,255,255,.05)}
.obs-row.sel{background:rgba(163,41,49,.22);box-shadow:inset 0 0 0 1px rgba(163,41,49,.55)}
.obs-row.hid{opacity:.45}
.obs-tag{flex:none;width:20px;height:20px;border-radius:5px;background:rgba(255,255,255,.1);color:var(--gold);font-style:normal;font-size:11px;font-weight:700;display:flex;align-items:center;justify-content:center}
.obs-nm{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.obs-ic{border:0;background:transparent;color:var(--m-muted);width:22px;height:22px;border-radius:5px;cursor:pointer;font-size:12px;padding:0;flex:none}
.obs-ic:hover{background:rgba(255,255,255,.1);color:var(--m-fg)}
.obs-prop{padding:10px;border-top:1px solid var(--m-line);display:flex;flex-direction:column;gap:8px}
.obs-prop textarea,.obs-sel{width:100%;padding:7px 9px;border-radius:8px;border:1px solid var(--m-line);background:#0f1217;color:var(--m-fg);font:inherit;font-size:12.5px;resize:none}
.obs-row-ctl{display:flex;flex-wrap:wrap;align-items:center;gap:6px}
.obs-rng{display:flex;align-items:center;gap:8px;font-size:12px;color:var(--m-muted)}
.obs-rng input{flex:1;accent-color:var(--brand)}
.mc-menu{width:310px}
.mc-row{display:flex;align-items:center;gap:6px;padding:7px 10px;border-radius:9px;background:rgba(255,255,255,.03);margin:2px 0}
.mc-info{flex:1;min-width:0;display:flex;flex-direction:column;gap:1px}
.mc-info b{font-size:13px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mc-info span{font-size:11.5px;color:var(--m-muted)}

/* 弹幕 */
.dm-layer{position:absolute;inset:0;overflow:hidden;pointer-events:none;z-index:3}
.dm{position:absolute;left:100%;display:flex;align-items:center;gap:6px;height:36px;padding:0 12px 0 4px;border-radius:999px;background:rgba(10,12,16,.55);backdrop-filter:blur(3px);color:#fff;font-size:15px;font-weight:500;white-space:nowrap;text-shadow:0 1px 2px rgba(0,0,0,.6);animation:dmfly 8.5s linear forwards;will-change:transform}
.dm.mine{box-shadow:inset 0 0 0 1.5px rgba(201,164,106,.8)}
.dm-n{height:28px;line-height:28px;padding:0 9px;border-radius:999px;background:rgba(255,255,255,.14);font-size:12px;color:#dfe4ea}
.dm img{width:40px;height:40px;margin:-4px 0}
@keyframes dmfly{from{transform:translateX(0)}to{transform:translateX(calc(-100vw - 100%))}}

/* 独立外扩右侧栏（整高，拥有独立 header 和 footer） */
.side{flex:none;width:340px;height:100%;background:var(--m-panel);border-left:1px solid var(--m-line);border-radius:0;display:flex;flex-direction:column;min-height:0;overflow:hidden}
.sh{display:flex;align-items:center;gap:8px;height:38px;padding:0 10px 0 14px;flex:none;border-bottom:1px solid var(--m-line);background:var(--m-panel)}
.mac .sh{height:38px}
.side-ft{flex:none;border-top:1px solid var(--m-line);background:var(--m-panel)}
.side-ft.composer{min-height:72px;padding:12px 10px calc(12px + env(safe-area-inset-bottom));display:flex;align-items:center;position:relative}
.side-ft.composer .send{width:100%;padding:0;border-top:0}
.sh strong{flex:1;font-size:14px}
.chk.mini{font-size:12.5px;color:var(--m-muted)}
.scroll{flex:1;min-height:0;overflow-y:auto}
.side ul{list-style:none;margin:0;padding:6px}
.side li{display:flex;align-items:center;gap:9px;padding:6px 8px;min-height:44px;border-radius:9px}
.side li:hover{background:rgba(255,255,255,.03)}
.side li.wrap{flex-wrap:wrap;background:var(--m-raise)}
.av{width:30px;height:30px;border-radius:50%;background:linear-gradient(135deg,#3a4250,#262b34);display:flex;align-items:center;justify-content:center;font-size:13px;font-weight:600;flex:none}
.acts{flex-basis:100%;display:flex;flex-wrap:wrap;gap:6px;padding:2px 0 4px 39px}
.side .nm{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-size:13.5px}
.side .nm small{margin-left:6px;padding:1px 6px;border-radius:5px;background:rgba(201,164,106,.15);color:var(--gold);font-size:11px}
.sub{display:flex;align-items:center;justify-content:space-between;padding:10px 16px 2px;font-size:12px;color:var(--m-muted)}
.host{display:flex;flex-direction:column;gap:9px;padding:12px 16px;border-top:1px solid var(--m-line);font-size:13px}
.host label{display:flex;align-items:center;gap:8px;cursor:pointer}
.host input{width:16px;height:16px;accent-color:var(--brand);flex:none;margin:0}
.host .btn{align-self:flex-start}
.msgs{padding:12px 14px;display:flex;flex-direction:column;gap:12px}
.empty{margin:auto 0;text-align:center;color:var(--m-muted);font-size:12.5px;line-height:1.8}
.msg{display:flex;flex-direction:column;align-items:flex-start;gap:3px}
.msg .mh{font-size:12px;color:var(--m-muted)}
.msg .mh time{margin-left:4px;font-variant-numeric:tabular-nums}
.msg .mt{padding:8px 11px;border-radius:4px 12px 12px 12px;background:var(--m-raise);font-size:13.5px;line-height:1.55;overflow-wrap:anywhere;white-space:pre-wrap;max-width:100%}
.msg .stk{width:84px;height:84px}
.msg.mine{align-items:flex-end}
.msg.mine .mt{background:#4a1d22;border-radius:12px 4px 12px 12px}
.composer{position:relative;border-top:1px solid var(--m-line)}
.send{display:flex;align-items:center;gap:6px;padding:10px}
.send input{flex:1;min-width:0;height:36px;padding:0 12px;border-radius:10px;border:1px solid var(--m-line);background:#0f1217;color:var(--m-fg);font:inherit}
.send input:focus{outline:none;border-color:#4a515d}
.send input::placeholder{color:#5a6370}
.emo{position:absolute;left:8px;right:8px;bottom:calc(100% + 6px);background:var(--m-raise);border:1px solid var(--m-line);border-radius:14px;box-shadow:0 12px 30px rgba(0,0,0,.5);padding:8px;z-index:5}
.emo-tabs{display:flex;gap:4px;margin-bottom:6px}
.emo-tabs button{flex:1;height:28px;border:0;border-radius:7px;background:transparent;color:var(--m-muted);font:inherit;font-size:12.5px;cursor:pointer}
.emo-tabs button.on{background:#2a2f38;color:#fff}
.stk-grid{display:grid;grid-template-columns:repeat(4,1fr);gap:4px}
.stk-grid button,.menu.react>button{border:0;background:transparent;border-radius:10px;padding:6px;cursor:pointer;display:flex;align-items:center;justify-content:center}
.stk-grid button:hover,.menu.react>button:hover{background:rgba(255,255,255,.08)}
.stk-grid img{width:52px;height:52px}
.emoji-grid{display:grid;grid-template-columns:repeat(8,1fr);gap:2px;max-height:180px;overflow:auto}
.emoji-grid button{border:0;background:transparent;border-radius:7px;font-size:21px;line-height:1;padding:6px 0;cursor:pointer}
.emoji-grid button:hover{background:rgba(255,255,255,.08)}

/* 底栏：左 麦克风 / 摄像头，中 其他，右 离开 */
.bar{flex:none;display:flex;align-items:center;gap:8px;padding:8px 14px calc(8px + env(safe-area-inset-bottom));margin-top:10px;background:#111419;border-top:1px solid rgba(255,255,255,.05)}
.bar-l,.bar-c{display:flex;align-items:center;gap:2px}
.bar-l{flex:1}
.bar-c{justify-content:center}
.bar-r{flex:1;display:flex;justify-content:flex-end}
.ctl{position:relative;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:4px;min-width:66px;height:56px;padding:0 8px;border-radius:12px;border:0;background:transparent;color:var(--m-fg);font:inherit;font-size:12px;cursor:pointer;transition:background .15s}
.ctl .ic{width:22px;height:22px}
.ctl:hover:not(:disabled){background:rgba(255,255,255,.07)}
.ctl:disabled{opacity:.5;cursor:default}
.ctl.off .ic{color:#f0525a}
.ctl.on{background:rgba(255,255,255,.09)}
.ctl.on .ic{color:var(--gold)}
.ctl.share .ic{color:#35c46a}
.ctl.share.on{background:rgba(217,58,58,.14)}
.ctl.share.on .ic{color:#f0525a}
.ctl.rec .ic{color:#f0525a}
.ctl.warn .ic{color:#f5c46a}
.ctl .num{position:absolute;top:5px;right:10px;font-style:normal;font-size:10.5px;color:var(--m-muted)}
.ctl-wrap{position:relative;display:flex}
.split{align-items:stretch}
.split>.ctl{border-radius:12px 0 0 12px;padding-right:4px}
.ctl-up{display:flex;align-items:center;justify-content:center;width:22px;height:56px;padding:0;border:0;border-radius:0 12px 12px 0;background:transparent;color:var(--m-muted);cursor:pointer;transition:background .15s,color .15s}
.ctl-up .ic{width:14px;height:14px}
.ctl-up:hover,.ctl-up.on{background:rgba(255,255,255,.09);color:var(--m-fg)}
.menu.left{left:0;transform:none;width:280px}
.dev-menu .menu-hd{padding:6px 10px 4px;font-size:11.5px;color:var(--m-muted);font-weight:600}
.dev-menu .menu-hd:not(:first-child){margin-top:4px;border-top:1px solid var(--m-line);padding-top:8px}
.dev-menu .dev-opt{flex-direction:row;align-items:center;gap:8px;padding:8px 10px}
.dev-menu .dev-opt .ic{width:15px;height:15px;color:var(--gold);flex:none}
.dev-menu .dev-opt b{font-weight:500;font-size:13px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.dev-menu .dev-opt.cur{background:rgba(255,255,255,.06)}
.leave{height:38px;min-width:84px;padding:0 18px;border-radius:10px;border:0;background:#d93a3a;color:#fff;font:inherit;font-weight:600;cursor:pointer}
.leave:hover{background:#e54848}
.badge{position:absolute;top:2px;right:12px;min-width:18px;height:18px;padding:0 5px;border-radius:9px;background:#f0525a;color:#fff;font-size:11px;font-weight:600;line-height:18px;text-align:center}
.menu{position:absolute;bottom:calc(100% + 10px);left:50%;transform:translateX(-50%);width:300px;max-width:calc(100vw - 16px);padding:6px;border-radius:14px;background:var(--m-raise);border:1px solid var(--m-line);box-shadow:0 12px 30px rgba(0,0,0,.5);z-index:6;display:flex;flex-direction:column;gap:2px}
.menu.right{left:auto;right:0;transform:none;width:260px}
.menu>button{display:flex;flex-direction:column;align-items:flex-start;gap:2px;padding:9px 11px;border:0;border-radius:9px;background:transparent;color:var(--m-fg);font:inherit;text-align:left;cursor:pointer}
.menu>button:hover{background:#2a2f38}
.menu b{font-weight:600;font-size:13.5px}
.menu span{font-size:12px;color:var(--m-muted);line-height:1.5}
.menu .danger b{color:#ff6b62}
.menu.react{width:auto;display:grid;grid-template-columns:repeat(6,52px);gap:2px}
.menu.react>button{padding:4px}
.menu.react img{width:42px;height:42px}
.menu-line{margin:4px 10px 6px;font-size:12.5px;color:#9cc4ff;line-height:1.5}

/* 弹窗（二维码、共享选择）：与 .modal-card 统一语义底色与阴影 */
.modal{position:relative;background:var(--card);border:1px solid var(--line);border-radius:16px;color:var(--fg);box-shadow:var(--sd-shadow-lg)}
.m-x{position:absolute;top:12px;right:12px}
.qr-box{width:100%;max-width:380px;max-height:100%;overflow:auto;padding:24px 24px 18px;display:flex;flex-direction:column;gap:10px}
.qr-box h3{margin:0;font-size:17px}
.qr-box .muted{margin:0;color:var(--m-muted);font-size:13px;line-height:1.6}
.qr-box .small{font-size:12px}
.qr{align-self:center;width:240px;height:240px;background:#fff;border-radius:12px;padding:4px;display:flex;align-items:center;justify-content:center}
.qr svg{width:100%;height:100%;display:block}
.qr-old{background:#2a2f38}
.qr-warn{margin:0;padding:8px 10px;border-radius:9px;background:#33280f;color:#f5c46a;font-size:12.5px;line-height:1.5}
.qr-url{word-break:break-all;color:#b8c0cc}
.pick{width:min(820px,100%);max-height:min(640px,100%);display:flex;flex-direction:column;overflow:hidden}
.pk-h{display:flex;align-items:center;gap:14px;padding:14px 12px 14px 22px;border-bottom:1px solid var(--m-line)}
.pk-h h3{margin:0;font-size:16px;flex:1}
.seg.big button{height:30px;padding:0 14px;font-size:13px}
.cnt{min-width:18px;height:18px;padding:0 5px;border-radius:9px;background:var(--brand);color:#fff;font-size:11px;line-height:18px;text-align:center}
.pk-body{flex:1;min-height:240px;overflow:auto;padding:18px 22px;display:flex;flex-direction:column;gap:12px}
.pk-body .hint{color:var(--m-muted)}
.pk-screens{display:grid;grid-template-columns:repeat(auto-fill,minmax(220px,1fr));gap:14px}
.pk-scr,.pk-app{position:relative;display:flex;flex-direction:column;align-items:center;gap:6px;padding:14px;border-radius:14px;border:1.5px solid var(--m-line);background:#14171c;color:var(--m-fg);font:inherit;cursor:pointer;text-align:center;transition:border-color .15s,background .15s}
.pk-scr:hover,.pk-app:hover{border-color:#3d444f}
.pk-scr.on,.pk-app.on{border-color:var(--brand);background:color-mix(in srgb,var(--brand) 10%,#14171c)}
.pk-scr b,.pk-app b{font-size:13.5px;font-weight:600;max-width:100%;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.pk-scr>span:not(.scr-art),.pk-app>span:not(.noico){font-size:12px;color:var(--m-muted);min-height:16px}
.scr-art{width:100%;max-height:120px;border-radius:9px;background:linear-gradient(135deg,#2a3340,#171c23);display:flex;align-items:center;justify-content:center;color:#5d6878}
.scr-art .ic{width:36px;height:36px}
.ok{position:absolute;top:10px;right:10px;width:24px;height:24px;border-radius:50%;background:var(--brand);color:#fff;display:flex;align-items:center;justify-content:center}
.ok .ic{width:15px;height:15px;stroke-width:2.6}
.pk-apps{display:grid;grid-template-columns:repeat(auto-fill,minmax(132px,1fr));gap:10px}
.pk-app{padding:16px 10px 12px}
.pk-app img{width:48px;height:48px}
.noico{width:48px;height:48px;border-radius:12px;background:#2a2f38;display:flex;align-items:center;justify-content:center;font-size:20px;font-weight:600}
.pk-app .box{position:absolute;top:8px;right:8px;width:20px;height:20px;border-radius:6px;border:1.5px solid #4a515d;display:flex;align-items:center;justify-content:center}
.pk-app.on .box{background:var(--brand);border-color:var(--brand);color:#fff}
.pk-app .box .ic{width:13px;height:13px;stroke-width:2.8}
.pk-f{display:flex;align-items:center;gap:10px;padding:14px 22px;border-top:1px solid var(--m-line)}
.pk-f .chk .ic{width:16px;height:16px;color:var(--m-muted)}

@media (max-width:759px){
  .cards.two{grid-template-columns:1fr}
  .pill{display:none}
  .stage.staged{flex-direction:column}
  .strip{width:auto;flex-direction:row;height:86px}
  .strip .tile{width:auto;height:100%;aspect-ratio:4/3}
  .more{height:auto;padding:0 10px}
  .side{position:absolute;inset:0;width:auto;border-left:0;z-index:8}
  .bar{padding-left:6px;padding-right:6px;gap:2px}
  .bar-l,.bar-r{flex:none}
  .bar-c{flex:1;overflow-x:auto;justify-content:flex-start}
  .ctl{min-width:56px;font-size:11px;padding:0 4px}
  .leave{min-width:60px;padding:0 12px}
}
/* 手机物理横屏：压低顶栏与底栏、侧栏放右侧，把面积留给共享桌面 */
@media (max-height:520px) and (orientation:landscape){
  .top{height:34px;padding:0 10px}
  .body{padding:4px 8px 0;gap:6px}
  .stage.staged{flex-direction:row}
  .strip{width:136px;height:auto;flex-direction:column}
  .strip .tile{width:100%;height:auto;aspect-ratio:16/9}
  .bar{margin-top:4px;padding:4px 8px calc(4px + env(safe-area-inset-bottom))}
  .ctl{height:38px;min-width:44px}
  .ctl>span{display:none}
  .ctl-up{height:38px}
  .leave{height:34px}
}
@media (prefers-reduced-motion:reduce){.tile,.ctl{transition:none}.dm{animation-duration:14s}}
</style>
