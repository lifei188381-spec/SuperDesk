<script setup>
// 信号图标：四格信号，悬停展开网络检测详情，点一下钉住（再点或点别处收起）
import { computed, onMounted, onBeforeUnmount } from 'vue';
import { NButton, NCollapse, NCollapseItem, NScrollbar } from 'naive-ui';
import { st, netCheck, SIG_LEVEL } from '../store';

const n = st.net;
const r = computed(() => n.result);
const level = computed(() => (n.failed || !r.value ? (n.failed ? 0 : '') : SIG_LEVEL[r.value.grade.level] ?? 0));
const MARK = { ok: '✓', warn: '!', fail: '×', skip: '–' };
const NAT = { public: '公网直连', cone: '锥形（适合直连）', symmetric: '对称型（难直连）', blocked: 'UDP 不通', unknown: '未测出' };
const num = (v, unit) => (v == null ? '—' : v + unit);
const lvl = (v, mid, bad, rev) => (v == null ? '' : (rev ? v < bad : v > bad) ? 'bad' : (rev ? v < mid : v > mid) ? 'mid' : '');
const cells = computed(() => {
  const m = (r.value && r.value.metrics) || {};
  return [
    ['延迟', num(m.rtt, ' ms'), lvl(m.rtt, 60, 150)],
    ['抖动 / 丢包', (m.jitter == null ? '—' : m.jitter + ' ms') + ' / ' + (m.loss == null ? '—' : m.loss + '%'), lvl(m.loss, 3, 8)],
    ['上行（被控时用）', m.upMbps == null ? '点下面测速' : m.upMbps + ' Mbps', lvl(m.upMbps, 10, 3, true), m.upMbps == null],
    ['下行（控制别人时用）', m.downMbps == null ? '点下面测速' : m.downMbps + ' Mbps', lvl(m.downMbps, 10, 3, true), m.downMbps == null],
    ['NAT 类型', NAT[m.nat] || '—', m.nat === 'blocked' ? 'bad' : m.nat === 'symmetric' ? 'mid' : '', true],
    ['大流量 UDP 丢包', m.udpLoss == null ? '点下面测速' : m.udpLoss + '%', lvl(m.udpLoss, 3, 8), true],
    ['公网出口', m.public || '—', '', true],
    ['本机地址 · IPv6 · 代理', (m.local || '—') + ' · ' + (m.ipv6 ? '有' : '无') + ' · ' + (m.proxy ? '经过代理' : '无'), m.proxy ? 'mid' : '', true],
  ];
});
const gradeCls = computed(() => (r.value ? ({ S: '', A: '', B: 'mid', C: 'mid' }[r.value.grade.level] ?? 'bad') : ''));
const p2p = computed(() => {
  const lv = r.value && r.value.p2p.level;
  return lv === 'direct' ? ['ok', '✓'] : lv === 'none' ? ['fail', '×'] : ['warn', '!'];
});
const advice = computed(() => (r.value ? r.value.advice.filter((a) => a !== '没有发现问题') : []));

const onDoc = (e) => { if (!e.target.closest('.sig')) n.pinned = false; };
onMounted(() => document.addEventListener('click', onDoc));
onBeforeUnmount(() => document.removeEventListener('click', onDoc));
const toggle = (e) => { if (!e.target.closest('.pop')) n.pinned = !n.pinned; };
</script>

<template>
  <span class="sig" :class="{ busy: n.busy }" :data-l="level" @click="toggle">
    <svg width="20" height="16" viewBox="0 0 20 16"><rect x="0" y="11" width="3.5" height="5" rx="1"/><rect x="5.5" y="7.5" width="3.5" height="8.5" rx="1"/><rect x="11" y="4" width="3.5" height="12" rx="1"/><rect x="16.5" y="0" width="3.5" height="16" rx="1"/></svg>
    <div class="pop" :class="{ pin: n.pinned }">
      <n-scrollbar style="max-height:78vh">
        <div class="in">
          <div class="row"><h1 class="grow">网络状态</h1><span class="muted">{{ n.when }}</span></div>
          <div v-if="!r" class="muted" style="margin-top:6px">{{ n.error || '正在检测…' }}</div>
          <template v-else>
            <div class="grade"><span class="g-level" :class="gradeCls">{{ r.grade.level }}</span><div><b>连接质量：{{ r.grade.title }}</b><div class="muted">{{ r.grade.text }}</div></div></div>
            <div class="kv">
              <div v-for="c in cells" :key="c[0]" :class="c[2]"><b :class="{ sm: c[3] }">{{ c[1] }}</b><span>{{ c[0] }}</span></div>
            </div>
            <div class="perm"><span class="badge" :class="p2p[0]">{{ p2p[1] }}</span><span class="grow"><b>点对点直连</b><small>{{ r.p2p.text }}</small></span></div>
            <n-collapse style="margin-top:4px">
              <n-collapse-item title="检测明细" name="s">
                <div v-for="(x, i) in r.steps" :key="i" class="perm"><span class="badge" :class="x.state">{{ MARK[x.state] || '?' }}</span><span class="grow"><b>{{ x.title }}</b><small>{{ x.detail }}</small></span></div>
              </n-collapse-item>
            </n-collapse>
            <template v-if="advice.length"><h1 style="margin-top:10px">排障建议</h1><ol class="adv"><li v-for="(a, i) in advice" :key="i">{{ a }}</li></ol></template>
            <div v-if="!r.quick && r.note" class="muted" style="margin-top:6px">{{ r.note }}</div>
          </template>
          <div class="row" style="margin-top:12px">
            <n-button size="small" :loading="n.fullBusy" :disabled="n.fullBusy" @click="netCheck(true)">{{ n.fullBusy ? '检测中，约 15 秒…' : '完整检测（含测速，约 15 秒）' }}</n-button>
            <span class="muted">每 5 分钟自动检测一次</span>
          </div>
        </div>
      </n-scrollbar>
    </div>
  </span>
</template>

<style scoped>
.sig{position:relative;margin-left:auto;padding:4px 6px;border-radius:7px;cursor:default;-webkit-app-region:no-drag}
.sig:hover{background:var(--hover)}
.sig svg{display:block}
.sig rect{fill:var(--line)}
.sig[data-l="4"] rect{fill:var(--ok)}
.sig[data-l="3"] rect:nth-child(-n+3){fill:#82c91e}
.sig[data-l="2"] rect:nth-child(-n+2){fill:var(--warn)}
.sig[data-l="1"] rect:nth-child(-n+1){fill:var(--bad)}
.sig[data-l="0"] rect{fill:#5a3337}
.sig.busy svg{animation:blink 1s ease-in-out infinite}
@keyframes blink{50%{opacity:.35}}
.pop{display:none;position:absolute;left:calc(100% + 6px);top:-6px;width:460px;background:var(--card);border:1px solid var(--line);border-radius:12px;box-shadow:0 12px 36px rgba(0,0,0,.45);z-index:50;font-weight:400;font-size:13px}
.in{padding:14px 16px}
@media(max-width:900px){.pop{width:min(460px,calc(100vw - 220px))}}
.sig:hover .pop,.pop.pin{display:block}
.pop::before{content:"";position:absolute;left:-12px;top:0;width:12px;height:100%}
h1{font-size:13px;font-weight:600;color:var(--muted);margin:0}
.grade{display:flex;gap:12px;align-items:center;margin:10px 0 6px;padding:10px 12px;border-radius:10px;background:var(--card2)}
.g-level{font:700 30px/1 var(--mono);color:var(--brand);min-width:34px;text-align:center}
.g-level.bad{color:var(--bad)}.g-level.mid{color:var(--warn)}
.adv{margin:4px 0 0;padding-left:20px;font-size:12.5px;user-select:text;-webkit-user-select:text}
.adv li{margin-bottom:5px}
</style>
