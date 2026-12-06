<script setup>
// 会话：每一场远控（服务器记的开始 / 结束 + 两端各自上报的摘要拼成一行）。点开看控制端、被控端、服务器三边合并的时间线。
import { ref, computed, watch } from 'vue';
import { NSpin, NInput, NSwitch, NDrawer, NDrawerContent } from 'naive-ui';
import { fmtCode } from '@/common/fmt';
import SvgIcon from '../SvgIcon.vue';
import EventTimeline from './EventTimeline.vue';
import { useRpc, arr, obj, num, ts, dur, fix, isNum } from './util';

const props = defineProps({ days: { type: Number, default: 3 }, tick: { type: Number, default: 0 }, item: { type: String, default: '' } });
const emit = defineEmits(['open', 'close']);

const bad = ref(false), device = ref(''), user = ref('');
const list = useRpc([]);
function load() {
  const m = { type: 'tele-sessions', days: props.days };
  if (bad.value) m.bad = true;
  const dv = device.value.replace(/\s/g, ''), u = user.value.trim();
  if (dv) m.device = dv;
  if (u) m.user = u;
  list.run(m);
}
watch(() => [props.days, props.tick, bad.value], load, { immediate: true });
const rows = computed(() => arr(list.data.value).filter((s) => s && s.sid));
const PATH = { direct: '直连', relay: '中继' };
const isBad = (s) => s.bad === true || s.incidents > 0;
const BY = { ctl: '控制端', host: '被控端', srv: '服务器' };
const endText = (s) => [s.endBy ? '由' + (BY[s.endBy] || ' ' + s.endBy + ' ') + '结束' : '', s.closeReason || ''].filter(Boolean).join(' · ') || (s.live ? '进行中' : '—');

const det = useRpc(null);
const sess = computed(() => obj(obj(det.data.value).session));
const events = computed(() => arr(obj(det.data.value).events));
const openOne = (sid) => { det.data.value = null; det.run({ type: 'tele-session', sid }, { timeout: 45000 }); };
watch(() => props.item, (sid) => { if (sid) openOne(sid); }, { immediate: true });
watch(() => props.tick, () => { if (props.item) openOne(props.item); });
const show = computed(() => !!props.item);
</script>

<template>
  <div>
    <form class="dg-tools" @submit.prevent="load">
      <label class="row" style="gap:8px;font-size:13px;cursor:pointer"><n-switch v-model:value="bad" size="small" />只看有问题的</label>
      <n-input v-model:value="device" size="small" clearable placeholder="设备码" :input-props="{ inputmode: 'numeric', spellcheck: false }" @clear="load" />
      <n-input v-model:value="user" size="small" clearable placeholder="账号" :input-props="{ spellcheck: false, autocapitalize: 'off' }" @clear="load" />
      <button type="submit" class="icon-btn"><svg-icon name="search" :size="14" />查询</button>
      <span class="grow"></span>
      <span v-if="list.done.value" class="muted num">{{ rows.length }} 场</span>
    </form>
    <div v-if="list.err.value" class="rpc-err"><svg-icon name="alert" :size="16" /><div class="grow">会话列表没查出来：{{ list.err.value }}</div></div>
    <div v-else-if="!list.done.value" class="dg-busy"><n-spin size="small" />正在查询…</div>
    <div v-else-if="!rows.length" class="dg-none"><b>{{ bad ? '没有出过问题的会话' : '这段时间没有远控会话' }}</b>{{ bad ? '关掉“只看有问题的”可以看全部。' : '换个时间范围或筛选条件试试。' }}</div>
    <div v-else class="dg-scroll" :style="list.busy.value ? 'opacity:.6' : ''">
      <table class="dg-table">
        <thead><tr><th>开始时间</th><th>账号</th><th>设备</th><th class="r">时长</th><th>通路</th><th class="r">帧率</th><th class="r">丢包</th><th class="r">延迟</th><th class="r">重试</th><th>结束</th><th class="r">事故</th></tr></thead>
        <tbody>
          <tr v-for="s in rows" :key="s.sid" :class="{ bad: isBad(s) }" tabindex="0" @click="emit('open', 'sessions', s.sid)" @keydown.enter="emit('open', 'sessions', s.sid)">
            <td>{{ ts(s.t) }}</td>
            <td>{{ s.user || '—' }}</td>
            <td><b style="font-weight:600">{{ s.deviceName || '—' }}</b><div class="mono muted">{{ s.device ? fmtCode(s.device) : '' }}<template v-if="s.devVer"> · v{{ s.devVer }}</template></div></td>
            <td class="r">{{ s.live ? '进行中' : dur(s.dur) }}</td>
            <td><span v-if="s.path" class="chip" :class="s.path === 'relay' ? 'gold' : 'ok'">{{ PATH[s.path] || s.path }}</span><span v-else class="muted">—</span></td>
            <td class="r">{{ fix(s.fps, 0) }}</td>
            <td class="r">{{ fix(s.loss, 1, '%') }}</td>
            <td class="r">{{ fix(s.rtt, 0, ' ms') }}</td>
            <td class="r">{{ s.retries ? s.retries : '' }}</td>
            <td class="wrap">{{ endText(s) }}</td>
            <td class="r"><span v-if="s.incidents > 0" class="chip bad">{{ s.incidents }}</span></td>
          </tr>
        </tbody>
      </table>
    </div>

    <n-drawer :show="show" placement="right" width="min(1000px, 100vw)" :auto-focus="false" @update:show="(v) => { if (!v) emit('close'); }">
      <n-drawer-content closable :native-scrollbar="true">
        <template #header>会话详情</template>
        <div class="dg-dw">
          <div v-if="det.err.value" class="rpc-err"><svg-icon name="alert" :size="16" /><div class="grow">这场会话没查出来：{{ det.err.value }}</div></div>
          <div v-else-if="!det.done.value" class="dg-busy"><n-spin size="small" />正在合并三端的记录…</div>
          <template v-else>
            <div>
              <h3>{{ sess.deviceName || (sess.device ? fmtCode(sess.device) : '会话') }}<template v-if="sess.user"> ← {{ sess.user }}</template></h3>
              <div class="dg-item-m" style="margin-top:8px">
                <span v-if="isBad(sess)" class="chip bad">有问题</span>
                <span v-if="sess.live" class="chip ok">进行中</span>
                <span v-if="sess.path" class="chip" :class="sess.path === 'relay' ? 'gold' : 'ok'">{{ PATH[sess.path] || sess.path }}</span>
                <span v-if="sess.view" class="chip">观看</span>
                <span v-if="sess.mode" class="chip">{{ sess.mode }}</span>
                <span class="mono sel-text" title="会话号">{{ item }}</span>
              </div>
            </div>
            <dl class="dg-kv">
              <div><dt>开始</dt><dd>{{ ts(sess.t) }}</dd></div>
              <div><dt>时长</dt><dd>{{ sess.live ? '进行中' : dur(sess.dur) }}</dd></div>
              <div><dt>设备</dt><dd><button v-if="sess.device" type="button" class="tlink mono" title="看这台设备的环境和日志" @click="emit('open', 'env', sess.device)">{{ fmtCode(sess.device) }}</button><template v-else>—</template><template v-if="sess.devVer"> · v{{ sess.devVer }}</template></dd></div>
              <div><dt>控制端</dt><dd><button v-if="sess.ctlId" type="button" class="tlink mono" title="看这个浏览器的环境" @click="emit('open', 'env', sess.ctlId)">{{ sess.ctlId }}</button><template v-else>—</template><template v-if="sess.ctlBuild"> · <span class="mono">{{ sess.ctlBuild }}</span></template></dd></div>
              <div><dt>帧率 / 丢包 / 延迟</dt><dd class="num">{{ fix(sess.fps, 0) }} / {{ fix(sess.loss, 1, '%') }} / {{ fix(sess.rtt, 0, ' ms') }}</dd></div>
              <div><dt>重试</dt><dd class="num">{{ isNum(sess.retries) ? sess.retries : '—' }}</dd></div>
              <div><dt>结束</dt><dd>{{ endText(sess) }}</dd></div>
              <div><dt>事故</dt><dd class="num">{{ num(sess.incidents) }}</dd></div>
              <div v-if="sess.userIp || sess.devIp"><dt>两端地址</dt><dd class="mono">{{ sess.userIp || '—' }} → {{ sess.devIp || '—' }}<template v-if="sess.sameNat">（同一出口）</template></dd></div>
            </dl>
            <div>
              <h4>时间线<span class="hint">控制端、被控端、服务器三边的记录按时间合在一起<template v-if="obj(det.data.value).truncated">；太长，只留了开头和结尾（共 {{ num(obj(det.data.value).total) }} 条）</template></span></h4>
              <event-timeline :events="events" show-id empty="这场会话没有留下事件" @pick-sid="() => {}" @pick-id="emit('open', 'env', $event)" />
            </div>
          </template>
        </div>
      </n-drawer-content>
    </n-drawer>
  </div>
</template>
