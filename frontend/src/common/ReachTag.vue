<script setup>
// 设备列表上的“直连 / 中继”小标签（规范 5.4）。中继的旁边一个提示图标：悬停 / 点按说明会走服务器中继、受带宽限制
import { computed, onMounted } from 'vue';
import { NPopover } from 'naive-ui';
import { reachHint, selfNat, probeSelf } from './reach';

const props = defineProps({ d: { type: Object, required: true } });
const hint = computed(() => reachHint(props.d, selfNat.value));
// 触屏没有悬停：点一下出说明
const touch = typeof matchMedia === 'function' && matchMedia('(hover: none)').matches;
onMounted(() => { if (props.d.online && props.d.reach && props.d.reach.nat === 'easy') probeSelf(); });
</script>

<template>
  <n-popover v-if="hint" :trigger="touch ? 'click' : 'hover'" placement="top" :style="{ maxWidth: '260px' }">
    <template #trigger>
      <span class="rt" :class="hint.direct ? 'direct' : 'relay'" @click.stop @dblclick.stop>
        {{ hint.direct ? '直连' : '中继' }}
        <svg v-if="!hint.direct" class="i" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" aria-label="说明"><circle cx="12" cy="12" r="9.5"/><path d="M12 11v6M12 7.5v.5"/></svg>
      </span>
    </template>
    {{ hint.tip }}
  </n-popover>
</template>

<style scoped>
.rt{flex:none;display:inline-flex;align-items:center;gap:3px;padding:0 6px;border-radius:999px;font-size:11px;line-height:17px;letter-spacing:0;white-space:nowrap;cursor:default;border:1px solid transparent}
.rt.direct{color:#2fb344;border-color:rgba(47,179,68,.38);background:rgba(47,179,68,.08)}
.rt.relay{color:#e8a33d;border-color:rgba(232,163,61,.42);background:rgba(232,163,61,.09);cursor:help}
.rt .i{opacity:.9}
</style>
