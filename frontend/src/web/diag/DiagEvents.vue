<script>
// 检索条件和上一次的结果放在模块里：点进某场会话再回来，不用重新查
import { reactive, shallowRef, ref } from 'vue';
const blank = () => ({ src: '', id: '', user: '', sid: '', ev: '', lvl: '', q: '', inc: '', from: '', to: '', limit: 200 });
const form = reactive(blank());
const result = shallowRef(null), lastErr = ref(''), asked = ref(0);
let seenPreset = 0;
</script>

<script setup>
// 事件检索：按来源 / 标识 / 账号 / 会话号 / 事件名前缀 / 最低级别 / 关键字 / 时间范围查事件库。
import { watch } from 'vue';
import { NInput, NSelect, NButton, NSpin } from 'naive-ui';
import { call } from '../sig';
import { errText } from '../ui';
import SvgIcon from '../SvgIcon.vue';
import EventTimeline from './EventTimeline.vue';
import { arr, SRC, preset, ts } from './util';

const props = defineProps({ days: { type: Number, default: 3 }, tick: { type: Number, default: 0 }, item: { type: String, default: '' } });
const emit = defineEmits(['open', 'close']);

const SRC_OPTS = [{ label: '全部来源', value: '' }, ...Object.entries(SRC).map(([value, label]) => ({ label, value }))];
const LVL_OPTS = [{ label: '全部级别', value: '' }, { label: '信息以上', value: 'info' }, { label: '警告以上', value: 'warn' }, { label: '只要错误', value: 'error' }];
const LIMIT_OPTS = [200, 500, 1000, 2000].map((n) => ({ label: '最多 ' + n + ' 条', value: n }));
const busy = ref(false);
let seq = 0;
// datetime-local 给的是本地时间的 “2026-12-04T09:30”，换成毫秒时间戳再发
const toMs = (s) => { if (!s) return undefined; const t = new Date(s).getTime(); return Number.isFinite(t) ? t : undefined; };
async function search() {
  const m = { type: 'tele-events', limit: form.limit };
  for (const k of ['src', 'id', 'user', 'sid', 'ev', 'lvl', 'q', 'inc']) { const v = String(form[k] || '').trim(); if (v) m[k] = k === 'id' ? v.replace(/\s/g, '') : v; }
  const from = toMs(form.from), to = toMs(form.to);
  if (from !== undefined) m.from = from;
  if (to !== undefined) m.to = to;
  // 没填开始时间时只查最近这几天（页面右上角选的范围），免得把十几天的记录全扫一遍
  if (from === undefined) m.from = Date.now() - props.days * 86400e3;
  const my = ++seq;
  busy.value = true; lastErr.value = '';
  try { const r = await call(m, { timeout: 45000 }); if (my === seq) { result.value = arr(r); asked.value = Date.now(); } }
  catch (e) { if (my === seq) lastErr.value = errText(e); }
  if (my === seq) busy.value = false;
}
function reset() { Object.assign(form, blank()); }
// 从别的分区带着条件跳过来：填好条件直接查
watch(() => preset.n, (n) => {
  if (n === seenPreset) return;
  seenPreset = n;
  Object.assign(form, blank(), preset.q);
  search();
}, { immediate: true });
watch(() => props.tick, () => { if (result.value) search(); });
</script>

<template>
  <div>
    <form class="panel es-form" @submit.prevent="search">
      <label class="field">来源<n-select v-model:value="form.src" size="small" :options="SRC_OPTS" /></label>
      <label class="field">最低级别<n-select v-model:value="form.lvl" size="small" :options="LVL_OPTS" /></label>
      <label class="field">标识<n-input v-model:value="form.id" size="small" clearable placeholder="设备码或 c-…" :input-props="{ spellcheck: false, autocapitalize: 'off' }" /></label>
      <label class="field">账号<n-input v-model:value="form.user" size="small" clearable placeholder="账号名" :input-props="{ spellcheck: false, autocapitalize: 'off' }" /></label>
      <label class="field">事件名前缀<n-input v-model:value="form.ev" size="small" clearable placeholder="如 rtc. 或 sess.end" :input-props="{ spellcheck: false, autocapitalize: 'off' }" /></label>
      <label class="field">关键字<n-input v-model:value="form.q" size="small" clearable placeholder="事件内容里的一段文字" :input-props="{ spellcheck: false }" /></label>
      <label class="field">会话号<n-input v-model:value="form.sid" size="small" clearable placeholder="完整的会话号" :input-props="{ spellcheck: false, autocapitalize: 'off' }" /></label>
      <label class="field">事故号<n-input v-model:value="form.inc" size="small" clearable placeholder="i-…" :input-props="{ spellcheck: false, autocapitalize: 'off' }" /></label>
      <label class="field">从<input v-model="form.from" type="datetime-local" class="es-dt"></label>
      <label class="field">到<input v-model="form.to" type="datetime-local" class="es-dt"></label>
      <label class="field">条数<n-select v-model:value="form.limit" size="small" :options="LIMIT_OPTS" /></label>
      <div class="es-acts">
        <n-button type="primary" size="small" attr-type="submit" :loading="busy"><template #icon><svg-icon name="search" :size="15" /></template>查询</n-button>
        <n-button size="small" quaternary @click="reset">清空条件</n-button>
      </div>
    </form>
    <p class="muted" style="margin:10px 2px 14px">不填“从”时只查最近 {{ days }} 天（右上角的时间范围）。结果新的在前，最多 2000 条；更大的范围用服务器上的命令行 <span class="mono">node server/sdlog.js events</span>。</p>
    <div v-if="lastErr" class="rpc-err"><svg-icon name="alert" :size="16" /><div class="grow">没查出来：{{ lastErr }}</div></div>
    <div v-else-if="busy && !result" class="dg-busy"><n-spin size="small" />正在检索…</div>
    <div v-else-if="!result" class="dg-none"><b>填好条件后点“查询”</b>什么都不填就是最近 {{ days }} 天里最新的 {{ form.limit }} 条。</div>
    <template v-else>
      <div class="muted" style="margin:0 2px 8px">{{ ts(asked) }} 查到 {{ result.length }} 条<template v-if="result.length >= form.limit">（到了条数上限，更早的没列出来）</template></div>
      <event-timeline :events="result" order="desc" show-id empty="没有符合条件的事件" :style="busy ? 'opacity:.6' : ''" @pick-sid="emit('open', 'sessions', $event)" @pick-id="emit('open', 'env', $event)" />
    </template>
  </div>
</template>

<style scoped>
.es-form{display:grid;grid-template-columns:repeat(auto-fill,minmax(170px,1fr));gap:12px 14px;align-items:end}
.es-acts{display:flex;gap:8px;align-items:center;flex-wrap:wrap}
.es-dt{height:28px;width:100%;min-width:0;padding:0 8px;border-radius:7px;border:1px solid var(--line);background:var(--input);color:var(--fg);font:inherit;font-size:13px;color-scheme:inherit}
.es-dt:focus{outline:none;border-color:var(--brand)}
</style>
