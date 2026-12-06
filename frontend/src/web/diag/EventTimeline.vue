<script setup>
// 事件时间线（通用）：问题的最近一次事故、一场会话三端合并的记录、事件检索的结果，都用它显示。
// 一行一条：时间、来源、级别、事件名、d 压成的一行摘要；点开看完整的 JSON。
// 自带按级别 / 来源 / 关键字的本地筛选；事件多时先画一部分，免得几千行一次进 DOM。
import { ref, computed, watch } from 'vue';
import { NInput, NButton } from 'naive-ui';
import { copyText } from '../ui';
import SvgIcon from '../SvgIcon.vue';
import { arr, clock, dayOf, srcName, lvlRank, LVL_NAME, brief, pretty, isNum } from './util';

const props = defineProps({
  events: { type: Array, default: () => [] },
  order: { type: String, default: 'asc' },          // asc：按发生顺序（看经过）；desc：新的在前（检索）
  empty: { type: String, default: '没有事件' },
  showId: { type: Boolean, default: false },         // 多个来源混在一起时，显示是哪个设备 / 浏览器
});
const emit = defineEmits(['pick-sid', 'pick-id']);

const PAGE = 300;
const minLvl = ref(0), kw = ref(''), offSrc = ref(new Set()), shown = ref(PAGE), open = ref(new Set()), desc = ref(props.order === 'desc');
// 各端的钟不一定准：服务器合并时算过的 at 最可信，其次是服务器收到的时间
const at = (e) => (isNum(e.at) ? e.at : isNum(e.t) ? e.t : isNum(e.ct) ? e.ct : 0);
const sorted = computed(() => {
  const list = arr(props.events).filter((e) => e && typeof e === 'object').map((e, i) => ({ e, i, at: at(e) }));
  list.sort((a, b) => a.at - b.at || a.i - b.i);
  return list;
});
const srcs = computed(() => { const m = new Map(); for (const x of sorted.value) m.set(x.e.src || '', (m.get(x.e.src || '') || 0) + 1); return [...m.entries()]; });
const counts = computed(() => { const c = [0, 0, 0, 0]; for (const x of sorted.value) c[lvlRank(x.e.lvl)]++; return c; });
const filtered = computed(() => {
  const q = kw.value.trim().toLowerCase(), off = offSrc.value;
  const out = sorted.value.filter((x) => {
    const e = x.e;
    if (lvlRank(e.lvl) < minLvl.value || off.has(e.src || '')) return false;
    if (!q) return true;
    if (String(e.ev || '').toLowerCase().includes(q)) return true;
    try { return JSON.stringify(e.d === undefined ? '' : e.d).toLowerCase().includes(q); } catch (err) { return false; }
  });
  return desc.value ? out.reverse() : out;
});
const rows = computed(() => filtered.value.slice(0, shown.value));
const multiDay = computed(() => { const s = sorted.value; return s.length > 1 && dayOf(s[0].at) !== dayOf(s[s.length - 1].at); });
watch(() => props.events, () => { shown.value = PAGE; open.value = new Set(); offSrc.value = new Set(); });
watch(() => props.order, (o) => { desc.value = o === 'desc'; });

const toggle = (i) => { const s = new Set(open.value); s.has(i) ? s.delete(i) : s.add(i); open.value = s; };
const toggleSrc = (k) => { const s = new Set(offSrc.value); s.has(k) ? s.delete(k) : s.add(k); offSrc.value = s; };
const LV = [[0, '全部'], [1, '信息以上'], [2, '警告以上'], [3, '只看错误']];
const copyAll = () => copyText(filtered.value.map((x) => { try { return JSON.stringify(x.e); } catch (e) { return ''; } }).join('\n'), '已复制 ' + filtered.value.length + ' 条（每行一条 JSON）');
</script>

<template>
  <div class="tl">
    <div v-if="sorted.length" class="tl-bar">
      <div class="seg">
        <button v-for="l in LV" :key="l[0]" type="button" :class="{ on: minLvl === l[0] }" @click="minLvl = l[0]">{{ l[1] }}</button>
      </div>
      <div v-if="srcs.length > 1" class="tl-srcs">
        <button v-for="s in srcs" :key="s[0]" type="button" class="tl-src" :class="['s-' + (s[0] || 'x'), { off: offSrc.has(s[0]) }]" :aria-pressed="!offSrc.has(s[0])" :title="offSrc.has(s[0]) ? '点一下显示这个来源' : '点一下隐藏这个来源'" @click="toggleSrc(s[0])">{{ srcName(s[0]) }}<i>{{ s[1] }}</i></button>
      </div>
      <n-input v-model:value="kw" size="small" clearable placeholder="在结果里找：事件名或内容" class="tl-kw" :input-props="{ spellcheck: false, autocapitalize: 'off' }" />
      <span class="tl-n num">{{ filtered.length }} / {{ sorted.length }} 条<template v-if="counts[3]"> · <b class="bad">{{ counts[3] }} 错误</b></template><template v-if="counts[2]"> · <b class="warn">{{ counts[2] }} 警告</b></template></span>
      <span class="grow"></span>
      <button type="button" class="icon-btn" :title="desc ? '现在新的在前，点一下改成按发生顺序' : '现在按发生顺序，点一下改成新的在前'" @click="desc = !desc"><svg-icon name="clock" :size="14" />{{ desc ? '新的在前' : '按发生顺序' }}</button>
      <button type="button" class="icon-btn" title="把筛选后的事件复制成 JSONL" @click="copyAll"><svg-icon name="copy" :size="14" />复制</button>
    </div>
    <div v-if="!sorted.length" class="tl-empty">{{ empty }}</div>
    <div v-else-if="!rows.length" class="tl-empty">筛选之后没有剩下的事件</div>
    <ol v-else class="tl-list">
      <li v-for="x in rows" :key="x.i" :class="['lv-' + (x.e.lvl || 'info'), { open: open.has(x.i) }]">
        <div class="tl-row" role="button" tabindex="0" :aria-expanded="open.has(x.i)" @click="toggle(x.i)" @keydown.enter="toggle(x.i)">
          <span class="tl-t mono num" :title="new Date(x.at).toLocaleString()">{{ multiDay ? dayOf(x.at) + ' ' : '' }}{{ clock(x.at) }}</span>
          <span class="tl-src" :class="'s-' + (x.e.src || 'x')">{{ srcName(x.e.src) }}</span>
          <span class="tl-lv">{{ LVL_NAME[x.e.lvl] || x.e.lvl || '' }}</span>
          <span class="tl-ev mono">{{ x.e.ev || '（没有事件名）' }}</span>
          <span class="tl-d">{{ showId && x.e.id ? '[' + x.e.id + '] ' : '' }}{{ brief(x.e.d) }}</span>
        </div>
        <div v-if="open.has(x.i)" class="tl-more">
          <div class="tl-kv">
            <span v-if="x.e.id">标识 <button type="button" class="tlink mono" @click="emit('pick-id', x.e.id)">{{ x.e.id }}</button></span>
            <span v-if="x.e.user">账号 <b>{{ x.e.user }}</b></span>
            <span v-if="x.e.build">构建 <b class="mono">{{ x.e.build }}</b></span>
            <span v-if="x.e.sid">会话 <button type="button" class="tlink mono" @click="emit('pick-sid', x.e.sid)">{{ x.e.sid }}</button></span>
            <span v-if="x.e.inc">事故 <b class="mono">{{ x.e.inc }}</b></span>
            <span v-if="x.e.ip">地址 <b class="mono">{{ x.e.ip }}</b></span>
            <span class="grow"></span>
            <button type="button" class="tlink" @click="copyText(pretty(x.e), '已复制这条事件')">复制这条</button>
          </div>
          <pre class="tl-json sel-text">{{ pretty(x.e.d === undefined ? null : x.e.d) }}</pre>
        </div>
      </li>
    </ol>
    <div v-if="filtered.length > rows.length" class="tl-foot">
      <n-button size="small" @click="shown += PAGE * 2">再显示 {{ Math.min(PAGE * 2, filtered.length - rows.length) }} 条（还有 {{ filtered.length - rows.length }} 条）</n-button>
      <n-button size="small" quaternary @click="shown = filtered.length">全部显示</n-button>
    </div>
  </div>
</template>

<style scoped>
.tl{min-width:0}
.tl-bar{display:flex;align-items:center;flex-wrap:wrap;gap:8px 10px;margin-bottom:10px}
.tl-kw{width:220px;max-width:100%;flex:1 1 180px}
.tl-n{font-size:12px;color:var(--muted);white-space:nowrap}
.tl-n .bad{color:var(--bad);font-weight:600}
.tl-n .warn{color:var(--warn);font-weight:600}
.tl-srcs{display:flex;gap:6px;flex-wrap:wrap}
.tl-src{display:inline-flex;align-items:center;gap:5px;padding:0 8px;border-radius:6px;border:1px solid transparent;font:inherit;font-size:11.5px;line-height:1.7;white-space:nowrap;background:var(--card2);color:var(--muted)}
button.tl-src{cursor:pointer}
.tl-src i{font-style:normal;opacity:.7;font-variant-numeric:tabular-nums}
.tl-src.off{opacity:.38;text-decoration:line-through}
.tl-src.s-remote{background:rgba(110,168,254,.14);color:var(--info)}
.tl-src.s-console{background:var(--gold-soft);color:var(--gold)}
.tl-src.s-agent{background:rgba(47,179,68,.14);color:var(--ok)}
.tl-src.s-srv{background:var(--brand-soft);color:var(--brand-fg)}
.tl-empty{padding:26px 12px;text-align:center;color:var(--muted);font-size:13px;border:1px dashed var(--line);border-radius:var(--r-s)}
.tl-list{list-style:none;margin:0;padding:0;border:1px solid var(--line);border-radius:var(--r-s);overflow:hidden;background:var(--card)}
.tl-list li{border-bottom:1px solid var(--line2);border-left:3px solid transparent}
.tl-list li:last-child{border-bottom:0}
.tl-list li.lv-warn{border-left-color:var(--warn)}
.tl-list li.lv-error{border-left-color:var(--bad);background:rgba(240,82,90,.05)}
.tl-list li.lv-debug .tl-ev,.tl-list li.lv-debug .tl-d{opacity:.72}
.tl-row{display:grid;grid-template-columns:auto auto 34px minmax(90px,220px) minmax(0,1fr);align-items:baseline;gap:4px 10px;padding:6px 12px 6px 9px;font-size:12.5px;line-height:1.55;cursor:pointer;min-width:0}
.tl-row:hover{background:var(--hover)}
.tl-t{color:var(--muted);font-size:11.5px;white-space:nowrap}
.tl-lv{font-size:11.5px;color:var(--faint);white-space:nowrap}
.lv-warn .tl-lv{color:var(--warn)}
.lv-error .tl-lv{color:var(--bad);font-weight:600}
.tl-ev{font-size:12px;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
.tl-d{color:var(--muted);white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
li.open .tl-d{white-space:normal;word-break:break-word}
.tl-more{padding:2px 12px 12px 9px}
.tl-kv{display:flex;flex-wrap:wrap;align-items:center;gap:4px 16px;font-size:12px;color:var(--muted);margin-bottom:8px}
.tl-kv b{color:var(--fg);font-weight:500}
.tl-json{margin:0;padding:10px 12px;border-radius:8px;background:var(--input);border:1px solid var(--line);font:12px/1.6 var(--mono);white-space:pre-wrap;word-break:break-word;max-height:360px;overflow:auto}
.tl-foot{display:flex;justify-content:center;gap:8px;flex-wrap:wrap;margin-top:12px}
@media (max-width:899px){
  .tl-row{grid-template-columns:auto auto auto minmax(0,1fr)}
  .tl-ev{grid-column:1 / -1}
  .tl-d{grid-column:1 / -1}
}
</style>
