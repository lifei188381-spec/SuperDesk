<script setup>
// 会议：发起会议、加入会议、投屏到会议室、我的会议（个人会议室与预约）、我的录像全部直接在主程序窗口内完成；
// 点击发起或进入后直接拉起独立会议窗口（native/src/ui.rs 的 open_meet），不再经过重复的中间页。
import { ref, computed, watch, onMounted, onBeforeUnmount } from 'vue';
import { NCard, NButton, NInput, NSelect, NCheckbox, NModal, NTag } from 'naive-ui';
import { invoke, loggedIn, st } from '../store';
import { toast } from '@/common/theme';

const title = ref(''), pass = ref(''), code = ref(''), joinPass = ref(''), busy = ref('');
async function open(args, what) {
  busy.value = what;
  try { await invoke('open_meet', args); } catch (e) { toast(e); }
  busy.value = '';
}
const start = () => open({ room: null, pass: null, create: { title: title.value.trim(), pass: pass.value } }, 'start');
function doJoin() {
  // 粘贴整条会议链接、带空格的会议号也认
  const m = /([a-z0-9]{6,20})\s*$/.exec(code.value.trim().toLowerCase().replace(/[\s-]/g, ''));
  if (!m) { toast('会议号不对'); return; }
  open({ room: m[1], pass: joinPass.value || null, create: null }, 'join');
}
const enterRoom = (id, roomPass = '') => open({ room: id, pass: roomPass || null, create: null }, 'enter:' + id);

// ---------- 直连服务器的 /meet（查我的会议、预约、录像、投屏） ----------
const serverBase = ref('');
async function meetCall(type, args = {}, needToken = true) {
  const auth = await invoke('meet_auth');
  serverBase.value = (auth.server || '').replace(/\/+$/, '');
  if (needToken && !auth.token) throw new Error('请先登录账号');
  const payload = needToken ? { token: auth.token, ...args } : args;
  return new Promise((ok, bad) => {
    const u = new URL(serverBase.value + '/meet');
    u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
    const w = new WebSocket(u.href);
    const t = setTimeout(() => { bad(new Error('服务器没有回应')); try { w.close(); } catch (e) {} }, 20000);
    w.onopen = () => w.send(JSON.stringify({ type, rid: 1, ...payload }));
    w.onerror = () => { clearTimeout(t); bad(new Error('连不上服务器')); };
    w.onmessage = (e) => {
      let m; try { m = JSON.parse(e.data); } catch (x) { return; }
      if (m.rid !== 1) return;
      clearTimeout(t); try { w.close(); } catch (x) {}
      m.ok ? ok(m.data) : bad(new Error(m.error || '请求失败'));
    };
  });
}

// ---------- 投屏到会议室 ----------
const canCast = /Mac|Win/.test(navigator.platform || navigator.userAgent);
const castCode = ref('');
const cast = ref({ on: false, busy: false, room: '' });
let castOff = null;
async function startCast() {
  const c = castCode.value.replace(/\D/g, '');
  if (c.length !== 6) { toast('投屏码是会议室大屏上的 6 位数字'); return; }
  cast.value = { on: false, busy: true, room: '' };
  try {
    const t = await invoke('meet_targets');
    const scr = (t.screens || []).find((x) => x.primary) || (t.screens || [])[0];
    if (!scr) throw new Error('没找到可以共享的屏幕');
    const who = (st.t && st.t.user && st.t.user.name) || (st.s && st.s.name) || '';
    const r = await meetCall('cast', { code: c, name: who }, false);
    if (!castOff) castOff = await window.__TAURI__.event.listen('meet-share', (e) => {
      const v = e.payload || {};
      if (v.on) { cast.value = { on: true, busy: false, room: cast.value.room }; return; }
      if (cast.value.busy || cast.value.on) { if (v.why && !/已停止共享/.test(v.why)) toast((cast.value.on ? '投屏停了：' : '投屏没有开始：') + v.why); cast.value = { on: false, busy: false, room: '' }; }
    });
    await invoke('meet_share', { token: r.token, title: r.title, sel: { screen: scr.id, apps: [], audio: true } });
    cast.value = { on: false, busy: true, room: r.title };
    setTimeout(() => { if (cast.value.busy && !cast.value.on) { cast.value = { on: false, busy: false, room: '' }; toast('投屏没有开始（连不上会议的转发端口）'); } }, 25000);
  } catch (e) { cast.value = { on: false, busy: false, room: '' }; toast(e); }
}
function stopCast() { invoke('meet_stop').catch(() => {}); cast.value = { on: false, busy: false, room: '' }; }

// ---------- 我的会议（个人会议室 + 预约会议） ----------
const mine = ref(null);
const loadingMine = ref(false);
const schedOpen = ref(false);
const myRooms = ref([]);
const copiedId = ref('');
const localInput = (t) => { const d = new Date(t - new Date(t).getTimezoneOffset() * 60000); return d.toISOString().slice(0, 16); };
const sched = ref({ title: '', when: localInput(Math.ceil((Date.now() + 30 * 60000) / 1800000) * 1800000), minutes: 60, pass: '', waiting: false, room: '' });
const durOpts = [{ label: '30 分钟', value: 30 }, { label: '1 小时', value: 60 }, { label: '1.5 小时', value: 90 }, { label: '2 小时', value: 120 }, { label: '3 小时', value: 180 }];
const roomOpts = computed(() => [{ label: '不用会议室', value: '' }, ...myRooms.value.map((r) => ({ label: `会议室：${r.name}${r.online ? '' : '（大屏离线）'}`, value: r.id }))]);

const fmtNo = (id) => (/^\d{9}$/.test(id) ? id.replace(/(\d{3})(?=\d)/g, '$1 ') : id);
const fmtWhen = (t) => { const d = new Date(t), p = (n) => String(n).padStart(2, '0'); return `${d.getMonth() + 1} 月 ${d.getDate()} 日 ${p(d.getHours())}:${p(d.getMinutes())}`; };
const meetLink = (room) => (serverBase.value ? `${serverBase.value}/m/${room}` : room);
const shareLink = (tok) => (serverBase.value ? `${serverBase.value}/r/${tok}` : tok);

async function loadMine() {
  if (!loggedIn.value) { mine.value = null; return; }
  loadingMine.value = true;
  try { mine.value = await meetCall('my-meetings'); } catch (e) { mine.value = null; }
  loadingMine.value = false;
}

watch(schedOpen, async (on) => {
  if (!on || !loggedIn.value) return;
  try { myRooms.value = (await meetCall('my-rooms')).list || []; } catch { myRooms.value = []; }
});

async function saveSched() {
  const startAt = new Date(sched.value.when).getTime();
  if (!Number.isFinite(startAt)) { toast('先选开始时间'); return; }
  try {
    await meetCall('meeting-save', {
      title: sched.value.title,
      pass: sched.value.pass,
      start: startAt,
      minutes: sched.value.minutes,
      waiting: sched.value.waiting,
      ...(sched.value.room ? { room: sched.value.room } : {}),
    });
    schedOpen.value = false;
    sched.value.title = '';
    sched.value.pass = '';
    sched.value.room = '';
    toast('已预约会议');
    await loadMine();
  } catch (e) { toast(e); }
}

async function delSched(m) {
  try {
    await meetCall('meeting-del', { id: m.id });
    toast('已删除预约');
    await loadMine();
  } catch (e) { toast(e); }
}

async function copyMeetingLink(id) {
  const link = meetLink(id);
  try {
    await navigator.clipboard.writeText(link);
    copiedId.value = id;
    setTimeout(() => { if (copiedId.value === id) copiedId.value = ''; }, 1800);
  } catch { toast('会议链接：' + link); }
}

// ---------- 我的录像 ----------
const recs = ref(null);
const playing = ref(null); // { title, url }
const copiedRec = ref('');
const REC_STATUS = { recording: '录制中', queued: '排队合成', composing: '合成中', failed: '没成功' };
const fmtDur = (sec) => { sec = Math.max(0, Math.round(sec || 0)); const h = Math.floor(sec / 3600), m = Math.floor((sec % 3600) / 60), x = sec % 60, p = (n) => String(n).padStart(2, '0'); return h ? `${h}:${p(m)}:${p(x)}` : `${m}:${p(x)}`; };
const fmtSize = (b) => (b >= 1e9 ? (b / 1e9).toFixed(1) + ' GB' : Math.max(0.1, b / 1e6).toFixed(1) + ' MB');
const fmtDay = (t) => { const d = new Date(t); return `${d.getMonth() + 1} 月 ${d.getDate()} 日`; };
const keepOpts = computed(() => [7, 30, 90, 180, 365].filter((d) => !recs.value || d <= recs.value.maxKeepDays).map((d) => ({ label: `保留 ${d} 天`, value: d })));

async function loadRecordings() {
  if (!loggedIn.value) { recs.value = null; return; }
  try { recs.value = await meetCall('my-recordings'); } catch { recs.value = null; }
}

async function playRec(r) {
  try {
    const res = await meetCall('recording-url', { id: r.id });
    if (res && res.path) playing.value = { title: r.title, url: `${serverBase.value}/${res.path.replace(/^\/+/, '')}` };
  } catch (e) { toast(e); }
}
async function shareRec(r) {
  try {
    const x = r.share ? r : await meetCall('recording-share', { id: r.id, on: true, days: 0 });
    await loadRecordings();
    const tok = x?.share?.token || r.share?.token;
    if (!tok) return;
    const link = shareLink(tok);
    try {
      await navigator.clipboard.writeText(link);
      copiedRec.value = r.id;
      setTimeout(() => { if (copiedRec.value === r.id) copiedRec.value = ''; }, 1800);
    } catch { toast('分享链接：' + link); }
  } catch (e) { toast(e); }
}
async function unshareRec(r) {
  try { await meetCall('recording-share', { id: r.id, on: false }); await loadRecordings(); toast('已收回分享链接'); } catch (e) { toast(e); }
}
async function setKeepRec(r, keepDays) {
  try { await meetCall('recording-set', { id: r.id, keepDays }); await loadRecordings(); } catch (e) { toast(e); }
}
async function retryRec(r) {
  try { await meetCall('recording-retry', { id: r.id }); await loadRecordings(); } catch (e) { toast(e); }
}
async function delRec(r) {
  try { await meetCall('recording-del', { id: r.id }); await loadRecordings(); toast('已删除录像'); } catch (e) { toast(e); }
}

let pollTimer = null;
watch(() => !!recs.value && recs.value.list.some((r) => r.status !== 'ready' && r.status !== 'failed'), (on) => {
  clearInterval(pollTimer);
  pollTimer = on ? setInterval(loadRecordings, 4000) : null;
});
watch(loggedIn, (on) => { if (on) { loadMine(); loadRecordings(); } else { mine.value = null; recs.value = null; } });

onMounted(() => {
  if (loggedIn.value) {
    loadMine();
    loadRecordings();
  }
});
onBeforeUnmount(() => {
  clearInterval(pollTimer);
  if (typeof castOff === 'function') castOff();
});
</script>

<template>
  <div class="meet-page">
    <div class="cards">
      <n-card title="发起会议" size="small">
        <div class="col">
          <n-input v-model:value="title" placeholder="会议名称（可不填）" :maxlength="60" :disabled="!loggedIn" />
          <n-input v-model:value="pass" placeholder="会议密码（可不设）" :maxlength="40" :disabled="!loggedIn" />
          <n-button type="primary" block :disabled="!loggedIn" :loading="busy === 'start'" @click="start">发起会议</n-button>
          <p v-if="!loggedIn" class="hint">发起会议需先登录账号</p>
        </div>
      </n-card>
      <n-card title="加入会议" size="small">
        <div class="col">
          <n-input v-model:value="code" placeholder="会议号或会议链接" @keyup.enter="doJoin" />
          <n-input v-model:value="joinPass" type="password" show-password-on="click" placeholder="会议密码（没有就不填）" :maxlength="40" @keyup.enter="doJoin" />
          <n-button block :disabled="!code.trim()" :loading="busy === 'join'" @click="doJoin">加入</n-button>
        </div>
      </n-card>
    </div>

    <n-card v-if="canCast" title="投屏到会议室" size="small">
      <div class="row">
        <template v-if="cast.on || cast.busy">
          <div class="grow"><b>{{ cast.on ? '正在投屏' : '正在连接…' }}</b><p class="hint">{{ cast.room ? '投到“' + cast.room + '”，' : '' }}投的是这台电脑的主屏幕和声音</p></div>
          <n-button type="error" @click="stopCast">停止投屏</n-button>
        </template>
        <template v-else>
          <n-input v-model:value="castCode" class="grow" placeholder="会议室大屏上的 6 位投屏码" :maxlength="7" @keyup.enter="startCast" />
          <n-button type="primary" @click="startCast">投屏</n-button>
        </template>
      </div>
    </n-card>

    <!-- 我的会议：个人会议室与预约会议直接显示在主窗口，不再打开重复的中间窗口 -->
    <n-card v-if="loggedIn && mine" title="我的会议" size="small">
      <template #header-extra>
        <div class="row sm">
          <n-button size="small" quaternary :loading="loadingMine" @click="loadMine(); loadRecordings()">刷新</n-button>
          <n-button v-if="!schedOpen" size="small" @click="schedOpen = true">预约会议</n-button>
        </div>
      </template>

      <div v-if="schedOpen" class="sched-box">
        <n-input v-model:value="sched.title" placeholder="会议名称（可不填）" :maxlength="60" />
        <div class="row">
          <input v-model="sched.when" type="datetime-local" class="dt-inp grow" aria-label="开始时间" />
          <n-select v-model:value="sched.minutes" :options="durOpts" style="width:120px" />
        </div>
        <n-input v-model:value="sched.pass" placeholder="会议密码（可不设）" :maxlength="40" />
        <n-select v-if="myRooms.length" v-model:value="sched.room" :options="roomOpts" />
        <n-checkbox v-model:checked="sched.waiting">开等候室（放行后才能进）</n-checkbox>
        <div class="row">
          <n-button type="primary" size="small" @click="saveSched">保存预约</n-button>
          <n-button size="small" @click="schedOpen = false">取消</n-button>
        </div>
      </div>

      <div class="list">
        <div class="item">
          <div class="grow">
            <div class="row sm">
              <b>个人会议室</b>
              <span class="mono">{{ fmtNo(mine.personal.id) }}</span>
              <n-tag v-if="mine.personal.live" size="small" type="success">{{ mine.personal.live }} 人在开</n-tag>
            </div>
          </div>
          <div class="row sm">
            <n-button size="small" @click="copyMeetingLink(mine.personal.id)">{{ copiedId === mine.personal.id ? '已复制' : '复制链接' }}</n-button>
            <n-button size="small" type="primary" :loading="busy === 'enter:' + mine.personal.id" @click="enterRoom(mine.personal.id)">进入</n-button>
          </div>
        </div>

        <div v-for="m in mine.list" :key="m.id" class="item">
          <div class="grow">
            <div class="row sm">
              <b>{{ m.title }}</b>
              <n-tag v-if="m.live" size="small" type="success">{{ m.live }} 人在开</n-tag>
            </div>
            <p class="hint">{{ fmtWhen(m.start) }} · {{ m.minutes }} 分钟 · <span class="mono">{{ fmtNo(m.id) }}</span>{{ m.pass ? ' · 有密码' : '' }}{{ m.roomName ? ' · 会议室：' + m.roomName : '' }}</p>
          </div>
          <div class="row sm">
            <n-button size="small" @click="copyMeetingLink(m.id)">{{ copiedId === m.id ? '已复制' : '复制链接' }}</n-button>
            <n-button size="small" @click="delSched(m)">删除</n-button>
            <n-button size="small" type="primary" :loading="busy === 'enter:' + m.id" @click="enterRoom(m.id)">进入</n-button>
          </div>
        </div>
      </div>
    </n-card>

    <!-- 我的录像 -->
    <n-card v-if="loggedIn && recs && recs.list.length" title="我的录像" size="small">
      <div class="list">
        <div v-for="r in recs.list" :key="r.id" class="item wrap">
          <div class="grow">
            <div class="row sm">
              <b>{{ r.title }}</b>
              <n-tag v-if="r.status !== 'ready'" size="small" :type="r.status === 'failed' ? 'error' : 'warning'">{{ REC_STATUS[r.status] || r.status }}</n-tag>
            </div>
            <p class="hint">
              {{ fmtWhen(r.startedAt) }}
              <template v-if="r.duration"> · {{ fmtDur(r.duration) }}</template>
              <template v-if="r.size"> · {{ fmtSize(r.size) }}</template>
              <template v-if="r.expiresAt"> · 保留到 {{ fmtDay(r.expiresAt) }}</template>
              <template v-if="r.error"> · {{ r.error }}</template>
            </p>
          </div>
          <div class="row sm">
            <template v-if="r.status === 'ready'">
              <n-button size="small" type="primary" @click="playRec(r)">播放</n-button>
              <n-button size="small" @click="shareRec(r)">{{ copiedRec === r.id ? '已复制' : r.share ? '复制分享' : '分享' }}</n-button>
              <n-button v-if="r.share" size="small" @click="unshareRec(r)">收回</n-button>
              <n-select size="small" :value="r.keepDays" :options="keepOpts" style="width:110px" @update:value="(v) => setKeepRec(r, v)" />
            </template>
            <n-button v-else-if="r.status === 'failed'" size="small" @click="retryRec(r)">重试合成</n-button>
            <n-button size="small" @click="delRec(r)">删除</n-button>
          </div>
        </div>
      </div>
    </n-card>

    <n-modal :show="!!playing" preset="card" :title="playing?.title || '录像播放'" style="width:min(860px,92vw)" @update:show="(v) => { if (!v) playing = null; }">
      <video v-if="playing" :src="playing.url" controls autoplay style="width:100%;max-height:70vh;background:#000;border-radius:8px"></video>
    </n-modal>
  </div>
</template>

<style scoped>
.meet-page{display:flex;flex-direction:column;gap:16px}
.cards{display:grid;grid-template-columns:1fr 1fr;gap:16px}
@media (max-width:820px){.cards{grid-template-columns:1fr}}
.col{display:flex;flex-direction:column;gap:10px}
.row{display:flex;align-items:center;gap:10px}
.row.sm{gap:6px;flex-wrap:wrap}
.grow{flex:1;min-width:0}
.hint{margin:0;color:var(--muted);font-size:12.5px;line-height:1.6}
.mono{font-family:var(--mono);color:var(--muted);font-size:12.5px}
.sched-box{display:flex;flex-direction:column;gap:10px;padding:12px;margin-bottom:12px;border:1px solid var(--line);border-radius:10px;background:var(--card2)}
.dt-inp{height:34px;padding:0 10px;border-radius:6px;border:1px solid var(--line);background:var(--input);color:var(--fg);font:inherit}
.list{display:flex;flex-direction:column;gap:10px}
.item{display:flex;align-items:center;gap:12px;padding:10px 12px;border:1px solid var(--line);border-radius:10px;background:var(--card2)}
.item.wrap{flex-wrap:wrap}
</style>
