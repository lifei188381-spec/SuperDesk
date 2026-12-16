<script setup>
// 手机遥控会议大屏（协议 10.10）：扫大屏上的二维码打开，地址 #后面是控制码。
// 这条连接不算参会者，看得到会议室的状态，按钮发的指令由大屏以自己的身份执行。不用登录。
import { reactive, computed, onMounted } from 'vue';

const s = reactive({ phase: 'connecting', err: '', name: '', meeting: null, cast: null, schedule: [], page: null, busy: '' });
let ws = null, rid = 0;
const waits = new Map();
const token = decodeURIComponent((location.hash || '').slice(1));

function call(type, args) {
  return new Promise((ok, bad) => {
    if (!ws || ws.readyState !== 1) return bad(new Error('和服务器的连接断了'));
    const id = ++rid;
    waits.set(id, { ok, bad });
    ws.send(JSON.stringify({ type, rid: id, ...(args || {}) }));
    setTimeout(() => { if (waits.delete(id)) bad(new Error('服务器没有回应')); }, 15000);
  });
}
const apply = (m) => Object.assign(s, { name: m.name, meeting: m.meeting || null, cast: m.cast || null, schedule: m.schedule || [], page: m.page || null });
function open() {
  if (!token) { s.phase = 'gone'; s.err = '二维码不完整，重新扫一下大屏上的码'; return; }
  const u = new URL('../meet', location.href);
  u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:'; u.hash = ''; u.search = '';
  const w = new WebSocket(u.href);
  ws = w;
  w.onopen = () => call('room-ctl', { token }).then((r) => { apply(r); s.phase = 'on'; }, (e) => { s.phase = 'gone'; s.err = e.message; });
  w.onmessage = (e) => {
    let m; try { m = JSON.parse(e.data); } catch (x) { return; }
    if (m.rid !== undefined) { const x = waits.get(m.rid); if (x) { waits.delete(m.rid); m.ok ? x.ok(m.data) : x.bad(new Error(m.error || '请求失败')); } return; }
    if (m.ev === 'state') apply(m);
    else if (m.ev === 'closed') { s.phase = 'gone'; s.err = m.reason || '连接断了'; }
  };
  w.onclose = () => { if (s.phase === 'on') { s.phase = 'gone'; s.err = '和服务器的连接断了，重新扫大屏上的码'; } };
}
async function cmd(c, extra) {
  s.busy = c;
  try { await call('room-cmd', { cmd: c, ...(extra || {}) }); } catch (e) { s.err = e.message; } finally { setTimeout(() => { s.busy = ''; }, 400); }
}
const p = computed(() => s.page || {});
const inMeeting = computed(() => !!(s.meeting && !s.meeting.cast));
const pad = (n) => String(n).padStart(2, '0');
const hm = (t) => { const d = new Date(t); return `${pad(d.getHours())}:${pad(d.getMinutes())}`; };
const upcoming = computed(() => s.schedule.filter((x) => x.start + x.minutes * 60e3 > Date.now()).slice(0, 5));
const LAYOUTS = [['auto', '自动'], ['people', '只看人'], ['share', '只看共享']];
onMounted(open);
</script>

<template>
  <main class="rc">
    <h1>{{ s.name || '会议室' }}</h1>
    <p v-if="s.phase === 'connecting'" class="muted">正在连接……</p>
    <p v-else-if="s.phase === 'gone'" class="err">{{ s.err }}</p>
    <template v-else>
      <p v-if="s.err" class="err" @click="s.err = ''">{{ s.err }}</p>

      <section v-if="s.cast" class="box">
        <p>{{ s.cast.name || '有人' }} 正在投屏</p>
        <button class="btn danger" :disabled="!!s.busy" @click="cmd('stop-cast')">停止投屏</button>
      </section>

      <section v-if="inMeeting" class="box">
        <p class="title">{{ s.meeting.title }} <span class="muted">· {{ s.meeting.n }} 人</span></p>
        <div class="row">
          <button class="btn" :class="{ off: !p.mic }" @click="cmd('mic', { on: !p.mic })">{{ p.mic ? '麦克风开' : '麦克风关' }}</button>
          <button class="btn" :class="{ off: !p.cam }" @click="cmd('cam', { on: !p.cam })">{{ p.cam ? '摄像头开' : '摄像头关' }}</button>
        </div>
        <div class="row">
          <button v-for="[k, t] in LAYOUTS" :key="k" class="btn" :class="{ sel: p.layout === k }" @click="cmd('layout', { layout: k })">{{ t }}</button>
        </div>
        <div v-if="p.people && p.people.length" class="people">
          <div class="muted">参会的人</div>
          <div v-for="x in p.people" :key="x.id" class="person">
            <span>{{ x.host ? '★ ' : '' }}{{ x.name }}</span>
            <span v-if="p.mod && x.mic" class="link" @click="cmd('mute', { peer: x.id })">静音</span>
            <span v-if="p.mod && !x.host" class="link danger" @click="cmd('kick', { peer: x.id })">移出</span>
          </div>
          <button v-if="p.mod" class="btn" @click="cmd('mute-all')">全体静音</button>
        </div>
        <div class="row">
          <button v-if="p.host" class="btn danger" @click="cmd('end')">结束会议</button>
          <button class="btn danger" @click="cmd('leave')">会议室离开会议</button>
        </div>
        <p v-if="p.tip" class="muted small">大屏提示：{{ p.tip }}</p>
      </section>

      <section v-else-if="!s.meeting" class="box">
        <p class="muted">会议室空闲</p>
        <div v-for="x in upcoming" :key="x.id" class="person">
          <span>{{ hm(x.start) }} {{ x.title }}</span>
          <span class="link" @click="cmd('join', { id: x.id })">进入</span>
        </div>
        <button class="btn" @click="cmd('adhoc')">临时开会</button>
      </section>
    </template>
  </main>
</template>

<style scoped>
.rc { max-width: 520px; margin: 0 auto; padding: 20px 16px calc(20px + env(safe-area-inset-bottom)); font-size: 16px; }
h1 { font-size: 24px; margin: 4px 0 16px; }
.muted { color: var(--text-muted, #8d96a3); }
.small { font-size: 13px; }
.err { color: #e5534b; }
.box { background: var(--surface-1, rgba(127,127,127,.08)); border-radius: 12px; padding: 14px; margin-bottom: 14px; display: flex; flex-direction: column; gap: 12px; }
.box p { margin: 0; }
.title { font-weight: 600; }
.row { display: flex; gap: 10px; flex-wrap: wrap; }
.btn { font: inherit; padding: 10px 16px; border-radius: 10px; border: 1px solid rgba(127,127,127,.35); background: transparent; color: inherit; flex: 1; min-width: 90px; }
.btn.sel { border-color: #2f6fed; color: #2f6fed; }
.btn.off { color: #e5534b; }
.btn.danger { color: #e5534b; border-color: rgba(229,83,75,.5); }
.people { display: flex; flex-direction: column; gap: 8px; }
.person { display: flex; gap: 12px; align-items: center; }
.person span:first-child { flex: 1; }
.link { color: #2f6fed; cursor: pointer; }
.link.danger { color: #e5534b; }
</style>
