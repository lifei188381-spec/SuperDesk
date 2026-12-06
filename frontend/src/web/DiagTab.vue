<script setup>
// 诊断（管理员）：飞行记录仪的查看界面。数据全在这台服务器上（各端自动上报的事件、事故、环境信息），
// 这里经 /ws 的管理员请求（tele-*、logs-pull）来查。整页单独分包，点进来才加载。
// 分区记在地址里：#diag/issues、#diag/issues/<问题 key>、#diag/sessions/<会话号>、#diag/env/<标识>……浏览器后退能关掉详情。
import { ref, computed } from 'vue';
import { st } from './sig';
import SvgIcon from './SvgIcon.vue';
import DiagOverview from './diag/DiagOverview.vue';
import DiagIssues from './diag/DiagIssues.vue';
import DiagSessions from './diag/DiagSessions.vue';
import DiagEnv from './diag/DiagEnv.vue';
import DiagEvents from './diag/DiagEvents.vue';
import { searchEvents } from './diag/util';

const props = defineProps({ sub: { type: String, default: '' } });
const emit = defineEmits(['nav']);

const SECS = [
  { k: 'overview', t: '概览', c: DiagOverview },
  { k: 'issues', t: '问题', c: DiagIssues },
  { k: 'sessions', t: '会话', c: DiagSessions },
  { k: 'env', t: '设备与浏览器', c: DiagEnv },
  { k: 'events', t: '事件检索', c: DiagEvents },
];
const safeDecode = (s) => { try { return decodeURIComponent(s); } catch (e) { return s; } };
const parts = computed(() => { const i = props.sub.indexOf('/'); return i < 0 ? [props.sub, ''] : [props.sub.slice(0, i), safeDecode(props.sub.slice(i + 1))]; });
const sec = computed(() => SECS.find((s) => s.k === parts.value[0]) || SECS[0]);
const item = computed(() => (SECS.some((s) => s.k === parts.value[0]) ? parts.value[1] : ''));
const nav = (k, id) => emit('nav', k + (id ? '/' + encodeURIComponent(id) : ''));

const lsDays = () => { try { return +localStorage.getItem('sd_console_diag_days') || 3; } catch (e) { return 3; } };
const DAYS = [1, 3, 7, 14];
const days = ref(DAYS.includes(lsDays()) ? lsDays() : 3), tick = ref(0);
const setDays = (d) => { days.value = d; try { localStorage.setItem('sd_console_diag_days', String(d)); } catch (e) {} };
// 时间线里点了会话号 / 标识：跳到对应的详情；“看它的全部事件”：带着条件去事件检索
function open(kind, id) {
  if (kind === 'events') { searchEvents(id || {}); nav('events'); } else nav(kind, id);
}
</script>

<template>
  <div class="page dg">
    <header class="ph">
      <div class="ph-t">
        <h1>诊断</h1>
        <p>各端自动上报到这台服务器的运行记录：出了问题先来这里看，不用再让人复现。</p>
      </div>
      <div class="ph-a">
        <div class="seg" role="group" aria-label="时间范围" title="概览、问题、会话看最近多少天">
          <button v-for="d in DAYS" :key="d" type="button" :class="{ on: days === d }" @click="setDays(d)">{{ d === 1 ? '今天' : '近 ' + d + ' 天' }}</button>
        </div>
        <button type="button" class="icon-btn" title="重新查询" :disabled="!st.online" @click="tick++"><svg-icon name="refresh" :size="15" />刷新</button>
      </div>
    </header>
    <nav class="seg dg-nav" aria-label="分区">
      <button v-for="s in SECS" :key="s.k" type="button" :class="{ on: sec.k === s.k }" @click="nav(s.k)">{{ s.t }}</button>
    </nav>
    <div v-if="!st.online" class="rpc-err" style="margin-bottom:14px"><svg-icon name="alert" :size="16" /><div class="grow">还没连上服务器，连上之后点“刷新”。</div></div>
    <!-- 不用 keep-alive：详情抽屉是挂到 body 上的，分区被缓存起来时它会留在画面上 -->
    <component :is="sec.c" :key="sec.k" :days="days" :tick="tick" :item="item" @open="open" @close="nav(sec.k)" />
  </div>
</template>

<!-- 不加 scoped：各分区（diag/ 下的组件）共用这一套样式，类名都带 dg- 前缀 -->
<style>
.dg-nav{margin-bottom:18px}
.dg-grid{display:grid;gap:14px;min-width:0}
.dg-tiles{grid-template-columns:repeat(auto-fit,minmax(150px,1fr))}
.dg-two{grid-template-columns:repeat(auto-fit,minmax(300px,1fr))}
.dg-tile{display:flex;flex-direction:column;gap:4px;padding:16px 18px;border-radius:var(--r);background:var(--card);border:1px solid var(--line);min-width:0;text-align:left;font:inherit;color:inherit}
button.dg-tile{cursor:pointer;transition:transform .18s,border-color .18s}
button.dg-tile:hover{transform:translateY(-2px);border-color:var(--brand-line)}
.dg-tile span{font-size:12.5px;color:var(--muted)}
.dg-tile b{font-size:26px;font-weight:650;line-height:1.2;font-variant-numeric:tabular-nums;color:var(--gold)}
.dg-tile b.bad{color:var(--bad)}
.dg-tile b.ok{color:var(--ok)}
.dg-tile small{font-size:11.5px;color:var(--faint)}
.dg-sec{margin-top:16px}
.dg-h{display:flex;align-items:center;gap:10px;flex-wrap:wrap;margin:0 0 12px}
.dg-h h2{margin:0;font-size:15.5px;font-weight:600}
.dg-h .hint{font-size:12px;color:var(--muted)}
.dg-tools{display:flex;align-items:center;flex-wrap:wrap;gap:10px;margin-bottom:14px}
.dg-tools .n-input{flex:1 1 160px;max-width:260px}
.dg-busy{display:flex;align-items:center;justify-content:center;gap:10px;padding:34px 12px;color:var(--muted);font-size:13px}
.dg-none{padding:34px 16px;text-align:center;color:var(--muted);font-size:13px;line-height:1.8;border:1px dashed var(--line);border-radius:var(--r)}
.dg-none b{display:block;color:var(--fg);font-size:14.5px;font-weight:600;margin-bottom:2px}
/* 列表（问题、环境）：一行一项，可点 */
.dg-list{display:flex;flex-direction:column;border:1px solid var(--line);border-radius:var(--r);background:var(--card);overflow:hidden}
.dg-item{display:flex;align-items:flex-start;gap:12px;padding:13px 16px;border:0;border-bottom:1px solid var(--line2);background:none;color:inherit;font:inherit;text-align:left;cursor:pointer;min-width:0;transition:background .15s}
.dg-item:last-child{border-bottom:0}
.dg-item:hover{background:var(--hover)}
.dg-item.on{background:var(--brand-soft)}
.dg-item-b{flex:1;min-width:0;display:flex;flex-direction:column;gap:5px}
.dg-item-t{font-size:14px;font-weight:600;line-height:1.5;overflow:hidden;display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;word-break:break-word}
.dg-item-m{display:flex;flex-wrap:wrap;align-items:center;gap:5px 8px;font-size:12px;color:var(--muted);min-width:0}
.dg-item-r{flex:none;display:flex;flex-direction:column;align-items:flex-end;gap:4px;font-size:12px;color:var(--muted);white-space:nowrap}
.dg-item-r b{font-size:17px;font-weight:650;color:var(--gold);font-variant-numeric:tabular-nums}
.dg-mark{width:9px;height:9px;border-radius:50%;flex:none;margin-top:6px;background:var(--bad)}
.dg-mark.ok{background:var(--ok)}
.dg-mark.idle{background:var(--faint)}
/* 表格（会话）：窄屏横向滚动 */
.dg-scroll{overflow-x:auto;border:1px solid var(--line);border-radius:var(--r);background:var(--card)}
.dg-table{width:100%;min-width:900px;border-collapse:collapse;font-size:12.5px}
.dg-table th{position:sticky;top:0;text-align:left;font-weight:600;font-size:12px;color:var(--muted);padding:9px 12px;background:var(--card2);border-bottom:1px solid var(--line);white-space:nowrap}
.dg-table td{padding:9px 12px;border-bottom:1px solid var(--line2);vertical-align:top;white-space:nowrap}
.dg-table tr:last-child td{border-bottom:0}
.dg-table tbody tr{cursor:pointer;transition:background .15s}
.dg-table tbody tr:hover{background:var(--hover)}
.dg-table td.wrap{white-space:normal;word-break:break-word;min-width:150px;max-width:280px}
.dg-table .r{text-align:right;font-variant-numeric:tabular-nums}
.dg-table tr.bad td:first-child{box-shadow:inset 3px 0 0 var(--bad)}
/* 详情抽屉 */
.dg-dw{display:flex;flex-direction:column;gap:18px;padding:20px 22px 40px;min-width:0}
.dg-dw h3{margin:0;font-size:17px;font-weight:650;line-height:1.5;word-break:break-word}
.dg-dw h4{margin:0 0 10px;font-size:13.5px;font-weight:600;display:flex;align-items:center;gap:8px;flex-wrap:wrap}
.dg-dw h4 .hint{font-weight:400;font-size:12px;color:var(--muted)}
.dg-kv{display:grid;grid-template-columns:repeat(auto-fill,minmax(170px,1fr));gap:10px 16px;margin:0}
.dg-kv div{min-width:0}
.dg-kv dt{font-size:11.5px;color:var(--muted);margin-bottom:1px}
.dg-kv dd{margin:0;font-size:13px;word-break:break-word}
.dg-acts{display:flex;flex-wrap:wrap;align-items:center;gap:8px}
.dg-pre{margin:0;padding:12px 14px;border-radius:var(--r-s);background:var(--input);border:1px solid var(--line);font:12px/1.6 var(--mono);white-space:pre-wrap;word-break:break-word;max-height:420px;overflow:auto}
.dg-incs{display:flex;flex-direction:column;gap:6px;max-height:260px;overflow:auto}
.dg-inc{display:flex;flex-wrap:wrap;align-items:center;gap:4px 12px;padding:8px 12px;border-radius:var(--r-s);border:1px solid var(--line);background:none;color:var(--muted);font:inherit;font-size:12.5px;text-align:left;cursor:pointer;min-width:0}
.dg-inc:hover{background:var(--hover)}
.dg-inc.on{border-color:var(--brand-line);background:var(--brand-soft);color:var(--fg)}
.dg-inc b{color:var(--fg);font-weight:600}
@media (max-width:899px){
  .dg-dw{padding:16px 14px calc(30px + var(--safe-b))}
  .dg-item{padding:12px 13px}
}
</style>
