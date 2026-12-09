<script setup>
// 按天的中继流量柱状图（单一系列，不要图例；标题由外面给）。悬停 / 点按某一天显示当天的量。
// 柱子顶端 4px 圆角、相邻 2px 间隔；纵轴只标最大值，横轴只标首尾日期，网格线淡化
import { ref, computed } from 'vue';
import { fmtGB } from './planFmt';

const props = defineProps({ daily: { type: Array, default: () => [] }, height: { type: Number, default: 120 } });
const hover = ref(-1);
const max = computed(() => Math.max(1, ...props.daily.map((d) => d.relay || 0)));
const sum = computed(() => props.daily.reduce((a, d) => a + (d.relay || 0), 0));
const md = (k) => String(k || '').slice(5);
const tip = computed(() => {
  const d = props.daily[hover.value];
  return d ? `${md(d.day)}　${fmtGB(d.relay)}` : `最近 ${props.daily.length} 天合计 ${fmtGB(sum.value)}`;
});
</script>

<template>
  <div class="ub">
    <div class="ub-top"><span class="ub-tip" role="status">{{ tip }}</span><span class="ub-max">{{ fmtGB(max) }}</span></div>
    <div class="ub-plot" :style="{ height: height + 'px' }" @mouseleave="hover = -1">
      <div class="ub-grid" aria-hidden="true"><i></i><i></i><i></i></div>
      <button
        v-for="(d, i) in daily" :key="d.day" type="button" class="ub-col" :class="{ on: hover === i }"
        :aria-label="`${d.day} 中继 ${fmtGB(d.relay)}`" @mouseenter="hover = i" @focus="hover = i" @click="hover = i"
      >
        <span class="ub-bar" :style="{ height: d.relay ? Math.max(2, (d.relay / max) * 100) + '%' : '0' }"></span>
      </button>
    </div>
    <div class="ub-x"><span>{{ md(daily[0] && daily[0].day) }}</span><span>今天</span></div>
  </div>
</template>

<style scoped>
.ub{min-width:0}
.ub-top{display:flex;justify-content:space-between;align-items:baseline;gap:10px;font-size:12px;color:var(--muted);margin-bottom:6px}
.ub-tip{color:var(--fg);font-variant-numeric:tabular-nums}
.ub-max{font-variant-numeric:tabular-nums}
.ub-plot{position:relative;display:flex;align-items:flex-end;gap:2px;border-bottom:1px solid var(--line)}
.ub-grid{position:absolute;inset:0;display:flex;flex-direction:column;justify-content:space-between;pointer-events:none}
.ub-grid i{display:block;border-top:1px dashed var(--line);opacity:.5}
.ub-col{position:relative;flex:1 1 0;min-width:0;height:100%;display:flex;align-items:flex-end;padding:0;border:0;background:none;cursor:default}
.ub-col:focus-visible{outline:2px solid var(--gold);outline-offset:1px}
.ub-bar{display:block;width:100%;border-radius:4px 4px 0 0;background:var(--gold);opacity:.75;transition:opacity .12s}
.ub-col.on .ub-bar{opacity:1}
.ub-x{display:flex;justify-content:space-between;font-size:11.5px;color:var(--muted);margin-top:4px}
</style>
