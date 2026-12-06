<script setup>
// 设备与浏览器：每个上报来源（被控端按设备码、网页按浏览器标识 c-…）的环境信息。
// 点开看完整的环境指纹；可以远程调高它的上报级别（2 小时后自动恢复）；被控端在线时还能直接把最近的日志拉回来看。
import { ref, computed, watch } from 'vue';
import { NSpin, NButton, NInput, NSelect, NDrawer, NDrawerContent } from 'naive-ui';
import { message, errText, copyText } from '../ui';
import { call, st } from '../sig';
import SvgIcon from '../SvgIcon.vue';
import { useRpc, arr, obj, ts, since, until, srcName, pretty, lvlRank, LVL_NAME, clock, dayOf, isNum } from './util';

const props = defineProps({ days: { type: Number, default: 3 }, tick: { type: Number, default: 0 }, item: { type: String, default: '' } });
const emit = defineEmits(['open', 'close']);

const kw = ref(''), kind = ref('all');
const KINDS = [['all', '全部'], ['agent', '被控端'], ['web', '浏览器']];
const list = useRpc([]), dbg = useRpc([]);
const load = () => { list.run({ type: 'tele-env' }); dbg.run({ type: 'tele-debug-list' }); };
watch(() => props.tick, load, { immediate: true });
const isDev = (id) => /^\d{9}$/.test(String(id || ''));
const rows = computed(() => {
  const q = kw.value.trim().toLowerCase();
  return arr(list.data.value).filter((x) => x && x.id).filter((x) => (kind.value === 'all' || (kind.value === 'agent') === isDev(x.id))
    && (!q || [x.id, x.user, x.summary, x.build, x.src].some((v) => String(v || '').toLowerCase().includes(q))));
});
const debugs = computed(() => arr(dbg.data.value).filter((x) => x && x.target));
const debugOf = (id) => debugs.value.find((x) => x.target === id) || null;
const onlineDev = (id) => st.devices.some((d) => d && d.id === id && d.online !== false);
const devName = (id) => { const d = st.devices.find((x) => x && x.id === id); return (d && d.name) || ''; };

// ---------- 远程调级 ----------
const setting = ref(''), target = ref('');
async function setDebug(tg, on) {
  const t = String(tg || '').trim();
  if (!t || setting.value) return;
  setting.value = t;
  try {
    const r = await call({ type: 'tele-debug-set', target: t, level: on ? 'debug' : 'info', live: !!on, minutes: 120 });
    if (Array.isArray(r)) dbg.data.value = r; else dbg.run({ type: 'tele-debug-list' });
    message.success(on ? '已调高：接下来 2 小时它会把全部级别的记录实时传上来' : '已恢复默认');
    if (on && t === target.value.trim()) target.value = '';
  } catch (e) { message.error('没有设置成功：' + errText(e)); }
  setting.value = '';
}

// ---------- 详情 ----------
const det = useRpc(null);
const info = computed(() => obj(det.data.value));
// 带 id 查到的可能是 {env, first, last, user, build, src}，也可能直接就是指纹本身
const finger = computed(() => (info.value.env && typeof info.value.env === 'object' ? info.value.env : info.value));
const logs = useRpc(null), logN = ref(500), logLvl = ref('debug'), logMin = ref(0), logKw = ref('');
const N_OPTS = [200, 500, 2000, 5000].map((n) => ({ label: '最近 ' + n + ' 行', value: n }));
const LVL_OPTS = [{ label: '全部级别', value: 'debug' }, { label: '信息以上', value: 'info' }, { label: '警告以上', value: 'warn' }, { label: '只要错误', value: 'error' }];
const LV = [[0, '全部'], [1, '信息以上'], [2, '警告以上'], [3, '只看错误']];
function openOne(id) {
  det.data.value = null; logs.data.value = null; logs.err.value = ''; logs.done.value = false; logMin.value = 0; logKw.value = '';
  det.run({ type: 'tele-env', id });
}
watch(() => props.item, (id) => { if (id) openOne(id); }, { immediate: true });
// 被控端要在 15 秒内把日志回完，这边多等一会儿再算超时
const pull = () => logs.run({ type: 'logs-pull', device: props.item, n: logN.value, level: logLvl.value }, { timeout: 25000 });
const lines = computed(() => arr(obj(logs.data.value).lines).filter((l) => l && typeof l === 'object'));
const shownLines = computed(() => {
  const q = logKw.value.trim().toLowerCase();
  return lines.value.filter((l) => lvlRank(l.lvl) >= logMin.value && (!q || String(l.m || '').toLowerCase().includes(q) || String(l.tgt || '').toLowerCase().includes(q)));
});
const lineText = (l) => `${isNum(l.t) ? dayOf(l.t) + ' ' + clock(l.t) : ''} ${String(l.lvl || '').toUpperCase().padEnd(5)} ${l.tgt || ''}  ${l.m == null ? '' : l.m}`;
const copyLogs = () => copyText(shownLines.value.map(lineText).join('\n'), '已复制 ' + shownLines.value.length + ' 行');
const show = computed(() => !!props.item);
</script>

<template>
  <div>
    <section class="panel">
      <div class="panel-h"><svg-icon name="tune" :size="18" /><h2>远程调高上报级别</h2></div>
      <p class="lead">平时各端只传警告以上的记录和事故现场。排查一个正在发生的问题时，可以让某台设备、某个浏览器或某个账号在 2 小时内把全部级别的记录实时传上来，到点自动恢复。</p>
      <form class="dg-tools" style="margin-bottom:0" @submit.prevent="setDebug(target, true)">
        <n-input v-model:value="target" size="small" clearable placeholder="9 位设备码、c-… 浏览器标识，或 u:账号名" style="max-width:340px" :input-props="{ spellcheck: false, autocapitalize: 'off' }" />
        <n-button size="small" type="primary" attr-type="submit" :disabled="!target.trim()" :loading="!!setting && setting === target.trim()">调高 2 小时</n-button>
      </form>
      <div v-if="dbg.err.value" class="rpc-err" style="margin-top:12px"><svg-icon name="alert" :size="16" /><div class="grow">当前设置没查出来：{{ dbg.err.value }}</div></div>
      <div v-else-if="debugs.length" class="ev-dbg">
        <div v-for="x in debugs" :key="x.target">
          <span class="dot wait"></span>
          <b class="mono">{{ x.target }}</b>
          <span v-if="devName(x.target)">{{ devName(x.target) }}</span>
          <span class="chip gold">{{ x.level === 'debug' ? '全部级别' : x.level }}{{ x.live ? ' · 实时' : '' }}</span>
          <span class="muted">{{ until(x.until) }}</span>
          <span class="grow"></span>
          <button type="button" class="tlink" :disabled="setting === x.target" @click="setDebug(x.target, false)">恢复默认</button>
        </div>
      </div>
      <p v-else-if="dbg.done.value" class="muted" style="margin:12px 0 0">现在没有调高的目标。</p>
    </section>

    <div class="dg-tools dg-sec">
      <div class="seg"><button v-for="k in KINDS" :key="k[0]" type="button" :class="{ on: kind === k[0] }" @click="kind = k[0]">{{ k[1] }}</button></div>
      <n-input v-model:value="kw" size="small" clearable placeholder="找：标识、账号、系统、浏览器" :input-props="{ spellcheck: false }" />
      <span class="grow"></span>
      <span v-if="list.done.value" class="muted num">{{ rows.length }} 个来源</span>
    </div>
    <div v-if="list.err.value" class="rpc-err"><svg-icon name="alert" :size="16" /><div class="grow">环境列表没查出来：{{ list.err.value }}</div></div>
    <div v-else-if="!list.done.value" class="dg-busy"><n-spin size="small" />正在查询…</div>
    <div v-else-if="!rows.length" class="dg-none"><b>没有记录到环境信息</b>设备上线、网页打开后会各自报一次自己的环境（系统、浏览器、屏幕、能力）。</div>
    <div v-else class="dg-list">
      <button v-for="x in rows" :key="x.id" type="button" class="dg-item" :class="{ on: x.id === item }" @click="emit('open', 'env', x.id)">
        <span class="dg-mark" :class="isDev(x.id) ? (onlineDev(x.id) ? 'ok' : 'idle') : 'idle'" :title="isDev(x.id) ? (onlineDev(x.id) ? '设备在线' : '设备不在线（或不在你能看到的设备里）') : '浏览器'"></span>
        <span class="dg-item-b">
          <span class="dg-item-t" style="font-size:13.5px"><span class="mono">{{ x.id }}</span><template v-if="devName(x.id)"> · {{ devName(x.id) }}</template></span>
          <span class="dg-item-m">
            <span class="chip">{{ srcName(x.src) }}</span>
            <span v-if="debugOf(x.id)" class="chip gold">已调高</span>
            <span v-if="x.user">{{ x.user }}</span>
            <span v-if="x.build" class="mono">{{ x.build }}</span>
          </span>
          <span v-if="x.summary" class="muted" style="word-break:break-word">{{ typeof x.summary === 'string' ? x.summary : pretty(x.summary) }}</span>
        </span>
        <span class="dg-item-r"><span :title="ts(x.last)">{{ since(x.last) }}</span></span>
      </button>
    </div>

    <n-drawer :show="show" placement="right" width="min(940px, 100vw)" :auto-focus="false" @update:show="(v) => { if (!v) emit('close'); }">
      <n-drawer-content closable :native-scrollbar="true">
        <template #header>{{ isDev(item) ? '被控端' : '浏览器' }} · 环境与日志</template>
        <div class="dg-dw">
          <div>
            <h3><span class="mono sel-text">{{ item }}</span><template v-if="devName(item)"> · {{ devName(item) }}</template></h3>
            <div class="dg-item-m" style="margin-top:8px">
              <span v-if="isDev(item)" class="chip" :class="onlineDev(item) ? 'ok' : ''">{{ onlineDev(item) ? '在线' : '不在线' }}</span>
              <span v-if="info.src" class="chip">{{ srcName(info.src) }}</span>
              <span v-if="debugOf(item)" class="chip gold">上报级别已调高 · {{ until(debugOf(item).until) }}</span>
            </div>
          </div>
          <div class="dg-acts">
            <n-button v-if="!debugOf(item)" size="small" :loading="setting === item" @click="setDebug(item, true)"><template #icon><svg-icon name="bolt" :size="15" /></template>调高日志级别 2 小时</n-button>
            <n-button v-else size="small" :loading="setting === item" @click="setDebug(item, false)">恢复默认级别</n-button>
            <n-button size="small" @click="emit('open', 'events', { id: item })"><template #icon><svg-icon name="search" :size="15" /></template>看它的全部事件</n-button>
          </div>

          <div v-if="isDev(item)">
            <h4>拉取日志<span class="hint">直接向这台在线的被控端要它内存里最近的日志（结果也会存一份进事件库）</span></h4>
            <div class="dg-acts">
              <n-select v-model:value="logN" size="small" :options="N_OPTS" style="width:140px" />
              <n-select v-model:value="logLvl" size="small" :options="LVL_OPTS" style="width:130px" />
              <n-button size="small" type="primary" :loading="logs.busy.value" @click="pull"><template #icon><svg-icon name="download" :size="15" /></template>拉取日志</n-button>
              <span v-if="!onlineDev(item)" class="muted">设备看起来不在线，多半拉不到</span>
            </div>
            <div v-if="logs.err.value" class="rpc-err" style="margin-top:12px"><svg-icon name="alert" :size="16" /><div class="grow">没拉到：{{ logs.err.value }}</div></div>
            <template v-else-if="logs.done.value">
              <div class="dg-acts" style="margin-top:12px">
                <div class="seg"><button v-for="l in LV" :key="l[0]" type="button" :class="{ on: logMin === l[0] }" @click="logMin = l[0]">{{ l[1] }}</button></div>
                <n-input v-model:value="logKw" size="small" clearable placeholder="在日志里找" style="flex:1 1 140px;max-width:220px" :input-props="{ spellcheck: false }" />
                <span class="muted num">{{ shownLines.length }} / {{ lines.length }} 行<template v-if="obj(logs.data.value).truncated"> · 没传完，已截断</template></span>
                <span class="grow"></span>
                <button type="button" class="icon-btn" :disabled="!shownLines.length" @click="copyLogs"><svg-icon name="copy" :size="14" />复制全部</button>
              </div>
              <div v-if="!lines.length" class="dg-none" style="margin-top:10px">设备回了，但没有符合级别的日志行。</div>
              <div v-else class="ev-logs sel-text">
                <div v-for="(l, i) in shownLines" :key="i" :class="'lv-' + (l.lvl || 'info')"><span class="t">{{ isNum(l.t) ? clock(l.t) : '' }}</span><span class="l">{{ LVL_NAME[l.lvl] || l.lvl || '' }}</span><span class="g">{{ l.tgt || '' }}</span><span class="m">{{ l.m == null ? '' : l.m }}</span></div>
                <div v-if="!shownLines.length" class="muted" style="padding:10px">筛选之后没有剩下的行</div>
              </div>
            </template>
          </div>

          <div>
            <h4>环境指纹<span class="hint">它自己上报的系统、浏览器、屏幕和能力</span></h4>
            <div v-if="det.err.value" class="rpc-err"><svg-icon name="alert" :size="16" /><div class="grow">环境信息没查出来：{{ det.err.value }}</div></div>
            <div v-else-if="!det.done.value" class="dg-busy"><n-spin size="small" />正在读取…</div>
            <template v-else>
              <dl class="dg-kv" style="margin-bottom:12px">
                <div v-if="info.user"><dt>账号</dt><dd>{{ info.user }}</dd></div>
                <div v-if="info.build"><dt>版本 / 构建号</dt><dd class="mono">{{ info.build }}</dd></div>
                <div v-if="info.first"><dt>第一次见到</dt><dd>{{ ts(info.first) }}</dd></div>
                <div v-if="info.last"><dt>最近一次</dt><dd>{{ ts(info.last) }}</dd></div>
              </dl>
              <p v-if="typeof info.summary === 'string' && info.summary" class="muted sel-text" style="margin:0 0 10px">{{ info.summary }}</p>
              <div class="dg-acts" style="margin-bottom:8px"><button type="button" class="icon-btn" @click="copyText(pretty(finger), '已复制环境指纹')"><svg-icon name="copy" :size="14" />复制</button></div>
              <pre class="dg-pre sel-text" style="max-height:none">{{ pretty(finger) }}</pre>
            </template>
          </div>
        </div>
      </n-drawer-content>
    </n-drawer>
  </div>
</template>

<style scoped>
.ev-dbg{display:flex;flex-direction:column;gap:6px;margin-top:14px}
.ev-dbg > div{display:flex;flex-wrap:wrap;align-items:center;gap:6px 10px;padding:8px 12px;border-radius:var(--r-s);background:var(--card2);font-size:12.5px;min-width:0}
.ev-logs{margin-top:10px;border:1px solid var(--line);border-radius:var(--r-s);background:var(--input);max-height:520px;overflow:auto;font:12px/1.6 var(--mono)}
.ev-logs > div{display:flex;gap:10px;padding:1px 12px;border-left:3px solid transparent;min-width:0}
.ev-logs > div:hover{background:var(--hover)}
.ev-logs .t{flex:none;color:var(--faint)}
.ev-logs .l{flex:none;width:2.6em;color:var(--muted)}
.ev-logs .g{flex:none;max-width:150px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--gold)}
.ev-logs .m{flex:1;min-width:0;white-space:pre-wrap;word-break:break-word}
.ev-logs .lv-warn{border-left-color:var(--warn)}
.ev-logs .lv-warn .l{color:var(--warn)}
.ev-logs .lv-error{border-left-color:var(--bad);background:rgba(240,82,90,.06)}
.ev-logs .lv-error .l{color:var(--bad)}
.ev-logs .lv-debug .m{opacity:.72}
@media (max-width:899px){.ev-logs .g{display:none}}
</style>
