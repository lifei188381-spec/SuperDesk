<script setup>
// 设备的在线状态和“直连 / 中继”合在一个标记里（规范 5.4）：在线时圆点绿 = 能直连、橙 = 会走服务器中继，
// 文字是“在线 · 直连”；离线灰点。悬停 / 点按看说明。网页控制台的设备卡片、客户端的设备列表和详情共用。
// 状态类名都带 s- 前缀、并限定在 .stt 上：外层（比如列表的选中行 .tr.on）同名的类不能把离线的点点亮
// variant：pill = 深色胶囊（叠在封面上），dot = 只有一个圆点（列表行，文字放在悬停说明里）
import { computed, onMounted } from 'vue';
import { NPopover } from 'naive-ui';
import { reachHint, selfNat, probeSelf } from './reach';

const props = defineProps({
  d: { type: Object, required: true },
  self: Boolean,       // 本机
  unk: Boolean,        // 没登录，不知道在不在线
  variant: { type: String, default: 'pill' },
});
const hint = computed(() => (props.self || props.unk ? null : reachHint(props.d, selfNat.value)));
const kind = computed(() => (props.self ? 'on' : props.unk || !props.d.online ? 'off' : hint.value ? (hint.value.direct ? 'direct' : 'relay') : 'on'));
const text = computed(() => {
  if (props.self) return '本机';
  if (props.unk) return '状态未知';
  if (!props.d.online) return '离线';
  return hint.value ? '在线 · ' + (hint.value.direct ? '直连' : '中继') : '在线';
});
const tip = computed(() => (props.unk ? '没登录，不知道在不在线' : hint.value ? hint.value.tip : ''));
// 触屏没有悬停：点一下出说明
const touch = typeof matchMedia === 'function' && matchMedia('(hover: none)').matches;
onMounted(() => { if (props.d.online && props.d.reach && props.d.reach.nat === 'easy') probeSelf(); });
</script>

<template>
  <span class="stt" :class="['v-' + variant, 's-' + kind]">
    <n-popover v-if="tip" :trigger="touch ? 'click' : 'hover'" placement="top" :style="{ maxWidth: '260px' }">
      <template #trigger>
        <span class="in" :class="{ help: kind === 'relay' }" :aria-label="text" @click.stop @dblclick.stop>
          <span class="dot"></span><span v-if="variant !== 'dot'">{{ text }}</span>
        </span>
      </template>
      <b v-if="variant === 'dot'">{{ text }}<br></b>{{ tip }}
    </n-popover>
    <span v-else class="in" :title="variant === 'dot' ? text : ''" :aria-label="text">
      <span class="dot"></span><span v-if="variant !== 'dot'">{{ text }}</span>
    </span>
  </span>
</template>

<style scoped>
.stt{flex:none;display:inline-flex;align-items:center}
.in{display:inline-flex;align-items:center;gap:6px;cursor:default}
.in.help{cursor:help}
.dot{flex:none;width:8px;height:8px;border-radius:50%;background:#9aa1ab}
.stt.s-on .dot,.stt.s-direct .dot{background:#40c057;box-shadow:0 0 6px rgba(64,192,87,.8)}
.stt.s-relay .dot{background:#f0a23b;box-shadow:0 0 6px rgba(240,162,59,.8)}
.v-pill .in{padding:2px 10px 2px 8px;border-radius:999px;background:rgba(10,12,16,.62);color:#fff;font-size:12px;line-height:1.6;white-space:nowrap;backdrop-filter:blur(6px);-webkit-backdrop-filter:blur(6px)}
.v-dot .dot{width:9px;height:9px}
.v-dot .in{padding:2px}
</style>
