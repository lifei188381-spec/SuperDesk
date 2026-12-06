<script setup>
// 远程开机设置：给一台设备手动绑定“代发开机信号”的设备。
// 绑定前必须测试：这台（要被叫醒的）开着时，服务器让它先监听，再让选中的设备发魔术包，这台真收到了才保存绑定。
// 接口：call({type:'wol-candidates', device}) → { online, nics, relay, relayName, relayAt, list:[{id,name,platform,samePub,subnet,bound}] }
//       call({type:'wol-test', device, relay}) → { ok, relayName?, error? }
//       call({type:'wol-unbind', device})
import { ref, watch } from 'vue';
import { NModal, NCard, NButton, NTag, NSpin } from 'naive-ui';

const props = defineProps({ show: Boolean, device: { type: Object, default: null }, call: { type: Function, required: true } });
const emit = defineEmits(['update:show']);
const info = ref(null), err = ref(''), busy = ref(''), result = ref(null);

const msg = (e) => String((e && e.message) || e).replace(/^Error:\s*/, '');
async function load() {
  if (!props.device) return;
  err.value = '';
  try { info.value = await props.call({ type: 'wol-candidates', device: props.device.id }); } catch (e) { err.value = msg(e); }
}
watch(() => props.show, (v) => { if (v) { info.value = null; result.value = null; busy.value = ''; load(); } });

async function test(c) {
  busy.value = c.id; result.value = null;
  try {
    const r = await props.call({ type: 'wol-test', device: props.device.id, relay: c.id });
    result.value = r.ok ? { ok: true, text: `测试通过：这台收到了“${r.relayName}”发来的开机信号，已绑定。以后它关机后，点“远程开机”就由“${r.relayName}”代发。` } : { ok: false, text: '测试没通过，没有绑定：' + r.error };
  } catch (e) { result.value = { ok: false, text: '测试没完成：' + msg(e) }; }
  busy.value = '';
  load();
}
async function unbind() {
  try { await props.call({ type: 'wol-unbind', device: props.device.id }); result.value = { ok: true, text: '已解绑' }; } catch (e) { result.value = { ok: false, text: msg(e) }; }
  load();
}
const when = (t) => (t ? new Date(t).toLocaleString() : '');
</script>

<template>
  <n-modal :show="show" @update:show="emit('update:show', $event)">
    <n-card style="width:min(520px,94vw)" :title="'远程开机设置 · ' + (device ? device.remark || device.name : '')" closable size="small" @close="emit('update:show', false)">
      <div class="ws">
        <p class="muted">这台关机后，要由<b>同一个局域网里另一台开着的 SuperDesk 设备</b>替它发开机信号。下面选一台测试：测试时这台必须开着，它亲自确认收到了信号才会绑定。</p>
        <p class="muted">测试只能证明两台之间网络能通。真正关机后能不能叫醒，还要这台电脑在 BIOS 和网卡设置里打开“网络唤醒（Wake-on-LAN）”，最好接网线。</p>
        <div v-if="err" class="bad">{{ err }}</div>
        <n-spin v-else-if="!info" size="small" style="margin:12px 0" />
        <template v-else>
          <div class="cur">
            <template v-if="info.relay">当前绑定：<b>{{ info.relayName }}</b><span class="muted">（{{ when(info.relayAt) }} 测试通过）</span>
              <n-button size="tiny" quaternary type="error" style="margin-left:6px" @click="unbind">解绑</n-button></template>
            <template v-else>还没有绑定代发设备，所以现在不能远程开机。</template>
          </div>
          <div v-if="!info.online" class="bad">这台现在不在线，没法测试。等它开机上线后再来这里测试并绑定。</div>
          <div v-else-if="!info.nics" class="bad">这台没有报上可用的网卡信息（可能版本太旧），没法远程开机。</div>
          <div v-else-if="!info.list.length" class="bad">没有其它在线的、你能控制的 SuperDesk 设备可以代发。要和这台在同一个局域网里另开一台装了 SuperDesk 的电脑。</div>
          <div v-else class="list">
            <div v-for="c in info.list" :key="c.id" class="row">
              <div class="nm">
                <b>{{ c.name }}</b>
                <n-tag v-if="c.bound" size="tiny" type="success" round :bordered="false">已绑定</n-tag>
                <n-tag v-if="c.samePub" size="tiny" round :bordered="false">同一公网出口</n-tag>
                <n-tag v-if="c.subnet" size="tiny" round :bordered="false">同网段</n-tag>
                <n-tag v-if="!c.samePub" size="tiny" type="warning" round :bordered="false">公网出口不同</n-tag>
              </div>
              <n-button size="small" :type="c.samePub ? 'primary' : 'default'" :loading="busy === c.id" :disabled="!!busy || !info.online" @click="test(c)">{{ c.bound ? '重新测试' : '测试并绑定' }}</n-button>
            </div>
          </div>
          <div v-if="busy" class="muted" style="margin-top:8px">正在测试，大约要 6 秒…</div>
          <div v-if="result" :class="result.ok ? 'good' : 'bad'">{{ result.text }}</div>
        </template>
      </div>
    </n-card>
  </n-modal>
</template>

<style scoped>
.ws p{margin:0 0 8px;font-size:12.5px;line-height:1.6}
.cur{margin:10px 0;font-size:13px}
.list{display:flex;flex-direction:column;gap:6px;margin-top:6px}
.row{display:flex;align-items:center;justify-content:space-between;gap:10px;padding:8px 10px;border:1px solid var(--line, rgba(128,128,128,.25));border-radius:8px}
.nm{display:flex;align-items:center;gap:6px;flex-wrap:wrap;min-width:0}
.good{margin-top:10px;color:#2f9e44;font-size:13px;line-height:1.6}
.bad{margin-top:10px;color:#e03131;font-size:13px;line-height:1.6}
</style>
