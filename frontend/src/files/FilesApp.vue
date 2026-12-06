<script setup>
// 文件传输窗口：本机 / 远端两栏 + 传输列表与记录（关窗后台续传、带时间的记录、清空记录）
import { ref, computed, onMounted, nextTick } from 'vue';
import { NConfigProvider, NGlobalStyle, NButton, NScrollbar, NProgress } from 'naive-ui';
import { providerProps } from '@/common/theme';
import { FT, invoke, toast, ICON_DIR, ICON_FILE, fmtSize, fmtWhen } from './ft';
import FilePane from './FilePane.vue';

const lp = ref(null), rp = ref(null);
const L = computed(() => lp.value && lp.value.P), R = computed(() => rp.value && rp.value.P);
const tick = ref(0);   // 选中变化时让“发送”按钮重新算一次
const ok = computed(() => (void tick.value, !!(R.value && L.value && R.value.ready && L.value.path != null && R.value.path != null)));
const sendLDisabled = computed(() => (void tick.value, !ok.value || !L.value.sel.size || R.value.path === ''));
const sendRDisabled = computed(() => (void tick.value, !ok.value || !R.value.sel.size || L.value.path === ''));

async function send(from, to, up) {
  const items = from.selected().map((it) => ({ name: it.name, dir: !!it.dir, size: it.size || 0 }));
  if (!items.length) return;
  try {
    await invoke('ft_send', { id: FT.id, up, from: from.path, to: to.path, items, sep: from.sep });
    from.sel.clear(); tick.value++;
    poll();
  } catch (e) { toast(String(e), 4500); }
}

// ---------- 传输列表 ----------
const conn = ref({ state: 'connecting', message: '' });
const tasks = ref([]), paused = ref(false);
const speed = new Map();          // 任务编号 -> 上次的进度和时间（算速度用）
const finished = new Set();
let firstRender = true;
function onTasks(list) {
  // 一打开就已经结束的（以前的记录、关窗口期间传完的）不用再刷新目录
  if (firstRender) { firstRender = false; for (const t of list) if (t.state === 'done') finished.add(t.id); }
  const now = performance.now(), seen = new Set();
  for (const t of list) {
    seen.add(t.id);
    let r = speed.get(t.id);
    if (!r) { r = { done: t.done, at: now, speed: 0 }; speed.set(t.id, r); }
    if (t.state === 'running' && now - r.at >= 900) { r.speed = Math.max(0, (t.done - r.done) / ((now - r.at) / 1000)); r.done = t.done; r.at = now; }
    t._speed = r.speed;
    // 有任务刚做完：把接收的那一栏刷新一下，新文件马上看得到
    if (t.state === 'done' && !finished.has(t.id)) { finished.add(t.id); (t.up ? R.value : L.value).reload(); }
  }
  for (const id of [...speed.keys()]) if (!seen.has(id)) speed.delete(id);
  tasks.value = list;
}
const pct = (t) => (t.size ? Math.min(100, (t.done / t.size) * 100) : t.state === 'done' ? 100 : 0);
const stText = (t) => t.state === 'waiting' ? (paused.value ? '已暂停' : '排队中')
  : t.state === 'running' ? `${pct(t).toFixed(0)}%${t._speed ? ' · ' + fmtSize(Math.round(t._speed)) + '/秒' : ''}`
  : (t.state === 'done' ? '已完成' : t.state === 'cancelled' ? '已取消' : '失败：' + t.msg) + (t.at ? ' · ' + fmtWhen(t.at) : '');
const active = computed(() => tasks.value.filter((t) => t.state === 'running' || t.state === 'waiting').length);
const summary = computed(() => {
  const ts = tasks.value; if (!ts.length) return '';
  const done = ts.filter((t) => t.state === 'done').length, bad = ts.filter((t) => t.state === 'failed').length;
  const sp = ts.filter((t) => t.state === 'running').reduce((a, t) => a + (t._speed || 0), 0);
  return `共 ${ts.length} 项 · 已完成 ${done}${bad ? ' · 失败 ' + bad : ''}${active.value ? ' · 进行中 ' + active.value : ''}${sp ? ' · ' + fmtSize(Math.round(sp)) + '/秒' : ''}`;
});
const canClear = computed(() => tasks.value.some((t) => !['running', 'waiting'].includes(t.state)));

async function poll() {
  let s;
  try { s = await invoke('ft_state', { id: FT.id }); } catch (e) { s = { state: 'closed', message: String(e), tasks: [], paused: false }; }
  paused.value = !!s.paused;
  conn.value = { state: s.state, message: s.message || '' };
  if (s.state === 'ready') { if (R.value && !R.value.ready) { R.value.ready = true; R.value.load(null, false); } }
  else if (R.value) R.value.ready = false;
  tick.value++;
  onTasks(s.tasks || []);
}
const pauseAll = () => invoke('ft_pause', { id: FT.id, paused: !paused.value }).then(poll);
const cancelAll = () => invoke('ft_cancel', { id: FT.id, task: 0 }).then(poll);
const cancelOne = (t) => invoke('ft_cancel', { id: FT.id, task: t.id }).then(poll);
const clearAll = () => invoke('ft_clear', { id: FT.id }).then(poll);

onMounted(async () => {
  await nextTick();
  L.value.load(null, false);
  poll();
  setInterval(poll, 500);
  if (FT.test) selfTest();
});

// 自测（只在命令行带 --files-test 启动时）：在真实窗口里把主要操作走一遍，结果交回本机程序打印
async function selfTest() {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const until = async (what, fn, secs) => { for (let i = 0; i < secs * 10; i++) { if (await fn()) return; await sleep(100); } throw new Error(what + '：' + secs + ' 秒没等到'); };
  try {
    const Lp = L.value, Rp = R.value;
    await until('连接', () => Rp.ready && Rp.path != null, 40);
    await Lp.load(FT.test);
    const remoteHome = Rp.path;
    await invoke('ft_mkdir', { id: FT.id, remote: true, dir: remoteHome, name: 'sd-win-test-' + Date.now() }).then((p) => Rp.load(p));
    for (const it of Lp.entries) Lp.sel.add(it.name);
    tick.value++; await nextTick();
    const picked = Lp.sel.size, enabled = !sendLDisabled.value;
    document.querySelector('.panes .pane:first-child .send').click();
    await until('上传', async () => { const s = await invoke('ft_state', { id: FT.id }); if (s.tasks.some((t) => t.state === 'failed')) throw new Error('有任务失败：' + s.tasks.find((t) => t.state === 'failed').msg); return s.tasks.length && s.tasks.every((t) => t.state === 'done'); }, 120);
    await sleep(1200);
    const rows = document.querySelectorAll('.qlist .qrow').length, doneRows = document.querySelectorAll('.qlist .qrow.done').length;
    await Rp.reload();
    invoke('ft_test_report', { text: `通过：本机目录 ${Lp.path} 里选中 ${picked} 项，发送按钮可用=${enabled}；传输列表 ${rows} 行，其中已完成 ${doneRows} 行；远端 ${Rp.path} 现在有 [${Rp.entries.map((e) => e.name).join(', ')}]；摘要“${summary.value}”（新界面）` });
  } catch (e) { invoke('ft_test_report', { text: '失败：' + e }); }
}
</script>

<template>
  <n-config-provider v-bind="providerProps" class="ftapp">
    <n-global-style />
    <div class="panes">
      <file-pane ref="lp" :remote="false" send-label="发送 →" :send-disabled="sendLDisabled" @send="send(L, R, true)" @sel="tick++" />
      <file-pane ref="rp" :remote="true" send-label="← 发送" :send-disabled="sendRDisabled" @send="send(R, L, false)" @sel="tick++">
        <template #mask>
          <div v-if="conn.state !== 'ready'" class="mask" :class="{ err: conn.state === 'closed' }">
            {{ conn.state === 'closed' ? (conn.message || '连接已断开') + '。关掉这个窗口重新打开可以重连。' : '正在连接 ' + FT.remoteName + ' …' }}
          </div>
        </template>
      </file-pane>
    </div>
    <div class="queue">
      <div class="qhead">
        <h2>传输列表与记录</h2><span class="sum">{{ summary }}</span><span class="grow"></span>
        <n-button size="small" @click="pauseAll">{{ paused ? '全部开始' : '全部暂停' }}</n-button>
        <n-button size="small" :disabled="!active" @click="cancelAll">全部取消</n-button>
        <n-button size="small" :disabled="!canClear" @click="clearAll">清空记录</n-button>
      </div>
      <div class="qcols"><span>名称</span><span>状态</span><span>大小</span><span>发送路径</span><span>接收路径</span><span>操作</span></div>
      <n-scrollbar class="qlist">
        <div v-if="!tasks.length" class="empty">选中文件或文件夹，点上面的“发送”</div>
        <div v-for="t in tasks" :key="t.id" class="qrow" :class="t.state">
          <span class="nm" :title="t.name"><span class="dirn">{{ t.up ? '↑' : '↓' }}</span><span class="icw" v-html="t.dir ? ICON_DIR : ICON_FILE"></span><b>{{ t.name }}</b></span>
          <span class="st">
            <n-progress v-if="t.state === 'running' || t.state === 'waiting'" type="line" :percentage="pct(t)" :show-indicator="false" :height="5" style="flex:1;min-width:30px" />
            <em :title="t.msg || ''">{{ stText(t) }}</em>
          </span>
          <span class="num">{{ t.dir && !t.size && t.state !== 'done' ? '--' : fmtSize(t.size) }}</span>
          <span class="path" :title="t.src">&lrm;{{ t.src }}</span>
          <span class="path" :title="t.dst">&lrm;{{ t.dst }}</span>
          <span><n-button v-if="t.state === 'running' || t.state === 'waiting'" size="tiny" @click="cancelOne(t)">取消</n-button></span>
        </div>
      </n-scrollbar>
    </div>
  </n-config-provider>
</template>

<style>
body{user-select:none;-webkit-user-select:none;cursor:default}
.ftapp{height:100vh;display:flex;flex-direction:column;padding:12px;gap:10px;font-size:13px}
.panes{flex:1 1 55%;min-height:180px;display:grid;grid-template-columns:1fr 1fr;gap:10px}
.mask{position:absolute;inset:0;background:rgba(23,27,33,.9);display:grid;place-items:center;text-align:center;padding:20px;color:var(--muted);z-index:3}
.mask.err{color:var(--bad)}
.queue{flex:1 1 45%;min-height:120px;background:var(--card);border:1px solid var(--line);border-radius:10px;display:flex;flex-direction:column;overflow:hidden}
.qhead{display:flex;align-items:center;gap:8px;padding:8px 10px;border-bottom:1px solid var(--line)}
.qhead h2{margin:0;font-size:14px;font-weight:650}
.qhead .sum{color:var(--muted);font-size:12px}
.qcols,.qrow{display:grid;grid-template-columns:minmax(0,1.3fr) minmax(0,1.5fr) 74px minmax(0,1fr) minmax(0,1fr) 58px;align-items:center}
.qcols{color:var(--muted);font-size:12px;height:26px;border-bottom:1px solid var(--line);flex:none}
.qcols span,.qrow>span{padding:0 8px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.qlist{flex:1;min-height:0}
.qrow{height:34px;border-bottom:1px solid var(--line)}
.qrow .nm{display:flex;align-items:center;gap:6px}
.qrow .nm b{font-weight:400;overflow:hidden;text-overflow:ellipsis}
.qrow .icw{display:flex;flex:none}.qrow .icw .ico{width:16px;height:16px}
.qrow .dirn{flex:none;color:var(--muted)}
.qrow .st{display:flex;align-items:center;gap:8px}
.qrow .st em{font-style:normal;color:var(--muted);font-size:12px;flex:none;font-variant-numeric:tabular-nums}
.qrow.done .st em{color:var(--brand)}.qrow.failed .st em{color:var(--bad);white-space:normal;line-height:1.2}
.qrow .num{text-align:right;color:var(--muted);font-variant-numeric:tabular-nums}
.qrow .path{color:var(--muted);font-size:12px;direction:rtl;text-align:left}
.qlist .empty{padding:26px 12px;text-align:center;color:var(--muted)}
</style>
