<script setup>
// 会议室模式（会议大屏）：开机常驻的全屏页面，见 docs/meeting-room.md。
// 三种样子：空闲屏（时钟、日程、投屏码、手机遥控二维码）、会议中（画面墙 + 底栏）、投屏中（满屏显示投上来的画面）。
// 设备通道（./channel.js）管会议室自己的事；进会以后就是普通参会者（src/web/meet/room.js，和网页参会同一套）。
import { ref, computed, watch, onMounted, onBeforeUnmount } from 'vue';
import qrcode from 'qrcode-generator';
import { st, join, leave, endAll, kick, toggleMic, toggleCam, setVisible, mutePeer, muteAll } from '@/web/meet/room.js';
import { rs, connect, on, call, invoke, consoleUrl } from './channel.js';

// ---------- 时钟 ----------
const now = ref(Date.now());
let tick = null;
const pad = (n) => String(n).padStart(2, '0');
const clock = computed(() => { const d = new Date(now.value); return `${pad(d.getHours())}:${pad(d.getMinutes())}`; });
const WEEK = '日一二三四五六';
const dateText = computed(() => { const d = new Date(now.value); return `${d.getMonth() + 1} 月 ${d.getDate()} 日 星期${WEEK[d.getDay()]}`; });
const hm = (t) => { const d = new Date(t); return `${pad(d.getHours())}:${pad(d.getMinutes())}`; };

// ---------- 日程 ----------
// 只显示今天（按大屏本地时间）还没结束的会，最多 6 场
const today = computed(() => {
  const d = new Date(now.value), day = d.getDate();
  return rs.schedule.filter((x) => new Date(x.start).getDate() === day && x.start + x.minutes * 60e3 > now.value).slice(0, 6);
});
const isNow = (x) => x.live > 0 || (x.start - 10 * 60e3 <= now.value && now.value < x.start + x.minutes * 60e3);
const status = computed(() => {
  const x = today.value.find((y) => y.start <= now.value);
  if (x) return { busy: true, text: `${x.title} 进行中` };
  const n = today.value[0];
  return n ? { busy: false, text: `空闲 · 下一场 ${hm(n.start)} ${n.title}` } : { busy: false, text: '空闲 · 今天没有预约' };
});

// ---------- 手机遥控二维码 ----------
const ctlUrl = computed(() => (rs.ctl ? consoleUrl('roomctl.html#' + rs.ctl) : ''));
const qrSvg = computed(() => {
  if (!ctlUrl.value) return '';
  const q = qrcode(0, 'M');
  q.addData(ctlUrl.value);
  q.make();
  return q.createSvgTag({ cellSize: 4, margin: 2, scalable: true });
});

// ---------- 进会 ----------
const busy = ref(false);
const note = ref(''); // 大屏上短暂显示的一句话（谁邀请进来的、为什么回到了空闲屏）
let noteTimer = null;
function say(t, ms = 6000) { note.value = t; clearTimeout(noteTimer); noteTimer = setTimeout(() => { note.value = ''; }, ms); }
// 会议默认开摄像头、麦克风（会议室就是拿来开会的）；投屏房间都不开
async function enter(r, cast) {
  if (st.phase === 'room' || st.busy) return;
  st.room = r.room; st.title = r.title || '';
  layout.value = 'auto';
  await join('', '', { invite: r.invite, mic: !cast, cam: !cast });
  if (st.err) say('没进去：' + st.err);
}
async function enterBooked(id) {
  if (busy.value) return;
  busy.value = true;
  try { await enter(await call('room-join', { id }), false); } catch (e) { say(e.message); } finally { busy.value = false; }
}
async function adhoc() {
  if (busy.value) return;
  busy.value = true;
  try { await enter(await call('room-adhoc', {}), false); } catch (e) { say(e.message); } finally { busy.value = false; }
}
on('go', (m) => {
  if (st.phase === 'room') return;
  if (m.by && !m.cast) say(`${m.by} 邀请会议室进入“${m.title}”`);
  enter(m, !!m.cast).catch((e) => say(e.message));
});

// 会议结束、被移出、离开：几秒后回到空闲屏
watch(() => st.phase, (p) => {
  if (p !== 'ended') return;
  if (st.ended && !/投屏结束|投屏没开始|你离开了/.test(st.ended)) say(st.ended);
  setTimeout(() => { if (st.phase === 'ended') st.phase = 'home'; }, 1500);
});

// ---------- 会议中 ----------
const layout = ref('auto'); // auto 有共享就以共享为主 / share 只看共享 / people 只看人
const casting = computed(() => !!(rs.meeting && rs.meeting.cast));
const screenPeer = computed(() => st.peers.find((p) => p.screen) || null);
// 共享的画面：笔记本投上来的挂在大屏自己名下（st.ownScreen），别人在会议里共享的在对方名下
const shareStream = computed(() => st.ownScreen || (screenPeer.value && screenPeer.value.screen) || null);
const shareName = computed(() => (st.ownScreen ? `${(rs.cast && rs.cast.name) || '笔记本'} 投屏` : screenPeer.value ? `${screenPeer.value.name} 的共享` : ''));
const showShare = computed(() => !!shareStream.value && layout.value !== 'people');
const tiles = computed(() => st.peers);
const grid = computed(() => { const n = Math.max(1, tiles.value.length); const c = n <= 1 ? 1 : n <= 4 ? 2 : n <= 9 ? 3 : 4; return { gridTemplateColumns: `repeat(${c}, 1fr)` }; });
watch([tiles, showShare, () => st.phase], () => {
  const m = new Map();
  if (st.phase === 'room' && !casting.value) {
    const big = !showShare.value && tiles.value.length <= 4;
    for (const p of tiles.value) m.set(p.id, showShare.value ? 0 : big ? 2 : 1);
  }
  setVisible(m);
}, { flush: 'post', immediate: true });
const isHost = computed(() => st.host === st.me);
const vStream = {
  mounted(el, b) { el.srcObject = b.value || null; },
  updated(el, b) { if (el.srcObject !== (b.value || null)) el.srcObject = b.value || null; },
  beforeUnmount(el) { el.srcObject = null; },
};
const initial = (s) => Array.from(String(s || '?').trim())[0] || '?';
const stopCast = () => call('room-cast-stop').catch((e) => say(e.message));
function nextLayout() { layout.value = layout.value === 'auto' ? 'people' : layout.value === 'people' ? 'share' : 'auto'; }
const LAYOUT_NAME = { auto: '自动', people: '只看人', share: '只看共享' };

// ---------- 手机遥控 ----------
on('ctl', (m) => {
  const inRoom = st.phase === 'room';
  switch (m.cmd) {
    case 'mic': if (inRoom && st.mic !== m.on) toggleMic(); break;
    case 'cam': if (inRoom && !!st.cam !== m.on) toggleCam(); break;
    case 'layout': if (LAYOUT_NAME[m.layout]) layout.value = m.layout; break;
    case 'leave': if (inRoom) leave(); break;
    case 'end': if (inRoom && isHost.value) endAll(); else if (inRoom) leave(); break;
    case 'mute': if (inRoom && m.peer) mutePeer(m.peer); break;
    case 'mute-all': if (inRoom) muteAll(); break;
    case 'kick': if (inRoom && m.peer) kick(m.peer); break;
    case 'join': if (!inRoom && m.id) enterBooked(m.id); break;
    case 'adhoc': if (!inRoom) adhoc(); break;
  }
});
// 页面的状态报给服务器，服务器转给连着的手机（手机上的按钮跟着变）
let repTimer = null;
watch(() => [st.phase, st.mic, !!st.cam, layout.value, st.host, st.cohost, st.tip, st.peers.map((p) => `${p.id}${p.name}${p.host}${p.mic && !p.micPaused}`).join('|')], () => {
  clearTimeout(repTimer);
  repTimer = setTimeout(() => {
    if (!rs.online) return;
    const inRoom = st.phase === 'room';
    call('room-report', { state: {
      mic: inRoom && st.mic, cam: inRoom && !!st.cam, layout: layout.value, host: inRoom && isHost.value, mod: inRoom && (isHost.value || st.cohost), tip: inRoom ? st.tip : '',
      people: inRoom ? st.peers.slice(0, 40).map((p) => ({ id: p.id, name: p.name, host: p.host, mic: p.mic && !p.micPaused })) : [],
    } }).catch(() => {});
  }, 300);
});

// ---------- 退出会议室模式：右下角长按 3 秒 ----------
const exitAsk = ref(false);
let press = null;
const pressStart = () => { clearTimeout(press); press = setTimeout(() => { exitAsk.value = true; }, 3000); };
const pressEnd = () => clearTimeout(press);
async function doExit() {
  exitAsk.value = false;
  if (st.phase === 'room') leave();
  try { await invoke('room_exit'); } catch (e) { say(e.message || String(e)); }
}

onMounted(() => {
  connect();
  tick = setInterval(() => { now.value = Date.now(); }, 1000);
  // 浏览器拦了自动播放时，点一下屏幕把声音放出来
  document.addEventListener('pointerdown', () => { for (const a of document.querySelectorAll('#meet-audio audio')) a.play().catch(() => {}); });
});
onBeforeUnmount(() => { clearInterval(tick); });
</script>

<template>
  <div class="rm">
    <!-- 还没登记到账号下 -->
    <section v-if="!rs.claimed" class="claim">
      <div class="clock">{{ clock }}</div>
      <h1>这台电脑还没登记成会议室</h1>
      <p>在网页控制台“设备”里点“添加设备”，输入下面的认领码，再在设备卡片上把它设成会议室。</p>
      <div class="claim-code">{{ rs.claimCode || '……' }}</div>
      <p class="muted">认领码 10 分钟内有效，过期会自动换新的。</p>
    </section>

    <!-- 投屏中（空闲时投上来的） -->
    <section v-else-if="st.phase === 'room' && casting" class="cast">
      <video v-if="shareStream" v-stream="shareStream" autoplay playsinline muted></video>
      <div v-else class="cast-wait">正在等投屏画面……</div>
      <div class="cast-bar">
        <span>{{ rs.cast && rs.cast.name ? rs.cast.name + ' 正在投屏' : '投屏中' }}</span>
        <button class="btn" @click="stopCast">停止投屏</button>
      </div>
    </section>

    <!-- 会议中 -->
    <section v-else-if="st.phase === 'room'" class="meet">
      <header class="top">
        <div class="t-title">{{ st.title }}<span class="muted"> · {{ st.peers.length + 1 }} 人</span></div>
        <div class="t-clock">{{ clock }}</div>
        <div class="t-cast"><span class="muted">投屏码</span> <b>{{ rs.code }}</b></div>
      </header>
      <div class="stage" :class="{ split: showShare && layout !== 'share' }">
        <div v-if="showShare" class="share"><video v-stream="shareStream" autoplay playsinline muted></video><span class="tag">{{ shareName }}</span></div>
        <div v-if="!(showShare && layout === 'share')" class="tiles" :class="{ strip: showShare }" :style="showShare ? null : grid">
          <div v-for="p in tiles" :key="p.id" class="tile" :class="{ speaking: st.speaker === p.id }">
            <video v-if="p.cam && !p.camPaused" v-stream="p.cam" autoplay playsinline muted></video>
            <div v-else class="avatar">{{ initial(p.name) }}</div>
            <span class="tag">{{ p.host ? '★ ' : '' }}{{ p.name }}<i v-if="!p.mic || p.micPaused" class="mute">（静音）</i></span>
          </div>
          <div v-if="!tiles.length" class="alone">等其他人进来……</div>
        </div>
        <div v-if="st.cam" class="self"><video v-stream="st.cam" autoplay playsinline muted class="mirror"></video></div>
      </div>
      <footer class="bar">
        <button class="btn" :class="{ off: !st.mic }" :disabled="st.micBusy" @click="toggleMic">{{ st.mic ? '麦克风开' : '麦克风关' }}</button>
        <button class="btn" :class="{ off: !st.cam }" :disabled="st.camBusy" @click="toggleCam">{{ st.cam ? '摄像头开' : '摄像头关' }}</button>
        <button class="btn" @click="nextLayout">布局：{{ LAYOUT_NAME[layout] }}</button>
        <button v-if="rs.cast" class="btn" @click="stopCast">停止投屏（{{ rs.cast.name || '笔记本' }}）</button>
        <button v-if="isHost" class="btn danger" @click="endAll">结束会议</button>
        <button class="btn danger" @click="leave">离开会议</button>
        <span v-if="st.tip" class="tip">{{ st.tip }}</span>
        <span v-if="st.reconnecting" class="tip">网络断了，正在重新连接……</span>
      </footer>
    </section>

    <!-- 空闲屏 -->
    <section v-else class="idle">
      <div class="left">
        <div class="name">{{ rs.name || '会议室' }}</div>
        <div class="clock">{{ clock }}</div>
        <div class="date">{{ dateText }}</div>
        <div class="status" :class="{ busy: status.busy }">{{ status.text }}</div>
        <ul class="sched">
          <li v-for="x in today" :key="x.id" :class="{ now: isNow(x) }">
            <span class="when">{{ hm(x.start) }}–{{ hm(x.start + x.minutes * 60e3) }}</span>
            <span class="what">{{ x.title }}<i v-if="x.by" class="muted"> · {{ x.by }}</i></span>
            <button v-if="isNow(x)" class="btn primary" :disabled="busy || st.busy" @click="enterBooked(x.id)">进入</button>
          </li>
        </ul>
        <button class="btn" :disabled="busy || st.busy || !rs.online" @click="adhoc">临时开会</button>
      </div>
      <div class="right">
        <div class="card">
          <div class="muted">笔记本投屏</div>
          <div class="code">{{ rs.code ? rs.code.slice(0, 3) + ' ' + rs.code.slice(3) : '------' }}</div>
          <p class="muted small">在 SuperDesk 客户端“会议”页点“投屏到会议室”，输入这 6 位数字</p>
        </div>
        <div v-if="qrSvg" class="card qrcard">
          <div class="qr" v-html="qrSvg"></div>
          <p class="muted small">手机扫码遥控这间会议室</p>
        </div>
      </div>
    </section>

    <div v-if="!rs.online" class="offline">和服务器的连接断了，正在重连……<span v-if="rs.err">（{{ rs.err }}）</span></div>
    <div v-if="note" class="note">{{ note }}</div>
    <div class="exit-hot" @pointerdown="pressStart" @pointerup="pressEnd" @pointerleave="pressEnd"></div>
    <div v-if="exitAsk" class="mask" @click.self="exitAsk = false">
      <div class="dlg">
        <p>退出会议室模式？这台电脑会回到普通的 SuperDesk 主界面。</p>
        <div class="row"><button class="btn" @click="exitAsk = false">取消</button><button class="btn danger" @click="doExit">退出</button></div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.rm { position: fixed; inset: 0; color: var(--fg); background: var(--bg); font-family: system-ui, -apple-system, 'PingFang SC', 'Microsoft YaHei', sans-serif; user-select: none; }
.muted { color: var(--muted); }
.small { font-size: 15px; }
.btn { font: inherit; font-size: 18px; padding: 10px 20px; border-radius: 10px; border: 1px solid var(--line); background: var(--card2); color: var(--fg); cursor: pointer; }
.btn:disabled { opacity: .5; }
.btn.primary { background: #2f6fed; border-color: #2f6fed; color: #fff; }
.btn.danger { background: #5a1f24; border-color: #7a2a31; color: #fff; }
.btn.off { color: #f08a8a; }

.claim { display: flex; flex-direction: column; align-items: center; justify-content: center; height: 100%; text-align: center; gap: 12px; }
.claim h1 { font-size: 34px; font-weight: 600; margin: 8px 0; }
.claim p { font-size: 18px; max-width: 760px; margin: 0; }
.claim-code { font-size: 72px; letter-spacing: 8px; font-weight: 700; margin: 16px 0; font-variant-numeric: tabular-nums; }

.idle { display: flex; height: 100%; padding: 6vh 6vw; box-sizing: border-box; gap: 5vw; }
.idle .left { flex: 1; display: flex; flex-direction: column; gap: 10px; min-width: 0; }
.idle .right { width: 340px; display: flex; flex-direction: column; gap: 24px; justify-content: center; }
.name { font-size: 40px; font-weight: 600; }
.clock { font-size: 120px; font-weight: 200; line-height: 1; font-variant-numeric: tabular-nums; }
.date { font-size: 24px; color: #aab2bd; }
.status { font-size: 24px; margin: 18px 0 10px; color: #6fd39a; }
.status.busy { color: #f0b35a; }
.sched { list-style: none; padding: 0; margin: 0 0 20px; display: flex; flex-direction: column; gap: 8px; }
.sched li { display: flex; align-items: center; gap: 18px; font-size: 22px; padding: 10px 14px; border-radius: 10px; background: #141820; }
.sched li.now { background: #1c2636; }
.sched .when { font-variant-numeric: tabular-nums; color: #aab2bd; width: 150px; flex: none; }
.sched .what { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.sched i { font-style: normal; }
.idle .left > .btn { align-self: flex-start; }
.card { background: #141820; border-radius: 16px; padding: 22px; text-align: center; }
.card .code { font-size: 64px; letter-spacing: 6px; font-weight: 700; margin: 10px 0; font-variant-numeric: tabular-nums; }
.card p { margin: 0; }
.qr { width: 200px; height: 200px; margin: 0 auto 10px; background: #fff; border-radius: 8px; padding: 6px; box-sizing: border-box; }
.qr :deep(svg) { width: 100%; height: 100%; display: block; }

.meet { display: flex; flex-direction: column; height: 100%; }
.top { display: flex; align-items: center; gap: 20px; padding: 12px 20px; font-size: 20px; }
.t-title { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.t-clock { font-variant-numeric: tabular-nums; }
.t-cast b { font-size: 24px; letter-spacing: 2px; }
.stage { flex: 1; position: relative; display: flex; gap: 8px; padding: 0 12px; min-height: 0; }
.share { flex: 1; position: relative; background: #000; border-radius: 10px; overflow: hidden; }
.share video, .cast video { width: 100%; height: 100%; object-fit: contain; background: #000; }
.tiles { flex: 1; display: grid; gap: 8px; grid-auto-rows: 1fr; }
.tiles.strip { flex: none; width: 260px; grid-template-columns: 1fr; grid-auto-rows: 150px; overflow: hidden; align-content: start; }
.tile { position: relative; background: #151a22; border-radius: 10px; overflow: hidden; display: flex; align-items: center; justify-content: center; border: 2px solid transparent; }
.tile.speaking { border-color: #2f6fed; }
.tile video { width: 100%; height: 100%; object-fit: cover; }
.avatar { width: 96px; height: 96px; border-radius: 50%; background: #2a3242; display: flex; align-items: center; justify-content: center; font-size: 44px; }
.tag { position: absolute; left: 8px; bottom: 8px; background: rgba(0,0,0,.55); padding: 3px 10px; border-radius: 6px; font-size: 16px; }
.tag .mute { font-style: normal; color: #f08a8a; }
.alone { display: flex; align-items: center; justify-content: center; font-size: 24px; color: #8d96a3; }
.self { position: absolute; right: 24px; bottom: 12px; width: 220px; aspect-ratio: 16 / 9; border-radius: 8px; overflow: hidden; border: 1px solid #2c3340; background: #000; }
.self video { width: 100%; height: 100%; object-fit: cover; }
.mirror { transform: scaleX(-1); }
.bar { display: flex; align-items: center; gap: 12px; padding: 12px 20px; }
.tip { font-size: 16px; color: #f0b35a; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

.cast { position: absolute; inset: 0; background: #000; }
.cast-wait { display: flex; height: 100%; align-items: center; justify-content: center; font-size: 28px; color: #8d96a3; }
.cast-bar { position: absolute; left: 50%; bottom: 20px; transform: translateX(-50%); display: flex; gap: 16px; align-items: center; background: rgba(20,24,32,.8); padding: 8px 10px 8px 20px; border-radius: 12px; font-size: 18px; opacity: .35; transition: opacity .3s; }
.cast-bar:hover { opacity: 1; }

.offline { position: absolute; top: 0; left: 50%; transform: translateX(-50%); background: #5a1f24; padding: 6px 16px; border-radius: 0 0 10px 10px; font-size: 16px; }
.note { position: absolute; top: 20px; left: 50%; transform: translateX(-50%); background: #1e232c; color: #eef1f7; border: 1px solid #2e3542; box-shadow: 0 8px 24px rgba(0,0,0,.38); padding: 10px 20px; border-radius: 10px; font-size: 16px; max-width: 80vw; }
.exit-hot { position: absolute; right: 0; bottom: 0; width: 60px; height: 60px; }
.mask { position: absolute; inset: 0; background: rgba(0,0,0,.6); display: flex; align-items: center; justify-content: center; }
.dlg { background: #161b24; border-radius: 14px; padding: 24px 28px; max-width: 520px; font-size: 18px; }
.dlg .row { display: flex; justify-content: flex-end; gap: 12px; margin-top: 18px; }

/* 浅色主题适配（默认跟随系统） */
:global(:root[data-theme="light"]) .rm { color: #181c24; background: #f3f5f9; }
:global(:root[data-theme="light"]) .muted,
:global(:root[data-theme="light"]) .date,
:global(:root[data-theme="light"]) .sched .when,
:global(:root[data-theme="light"]) .alone { color: #5b6472; }
:global(:root[data-theme="light"]) .btn { border-color: #d5dce6; background: #ffffff; color: #181c24; }
:global(:root[data-theme="light"]) .btn.primary { background: #2f6fed; border-color: #2f6fed; color: #ffffff; }
:global(:root[data-theme="light"]) .btn.danger { background: #fee2e2; border-color: #fca5a5; color: #b91c1c; }
:global(:root[data-theme="light"]) .btn.off { color: #dc2626; }
:global(:root[data-theme="light"]) .sched li,
:global(:root[data-theme="light"]) .card,
:global(:root[data-theme="light"]) .tile,
:global(:root[data-theme="light"]) .dlg { background: #ffffff; border: 1px solid #e2e8f0; box-shadow: 0 2px 10px rgba(15,23,42,.05); }
:global(:root[data-theme="light"]) .sched li.now { background: #e8f0fe; border-color: #bfdbfe; }
:global(:root[data-theme="light"]) .avatar { background: #e2e8f0; color: #334155; }
:global(:root[data-theme="light"]) .tag { background: rgba(255,255,255,.88); color: #181c24; border: 1px solid rgba(15,23,42,.1); }
:global(:root[data-theme="light"]) .status { color: #15803d; }
:global(:root[data-theme="light"]) .status.busy { color: #b45309; }
:global(:root[data-theme="light"]) .note { background: #ffffff; color: #181c24; border: 1px solid #cbd5e1; box-shadow: 0 6px 24px rgba(15,23,42,.12); }
:global(:root[data-theme="light"]) .offline { background: #dc2626; color: #fff; }
:global(:root[data-theme="light"]) .self { border-color: #cbd5e1; }
</style>
