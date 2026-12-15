<script setup>
// 跨账号组网的邀请（协议 9.1）：同一个账号下的设备默认互通；别的账号要一方邀请、另一方接受，两边开着组网的设备才互通。
// 控制台的账号页和客户端的组网页共用。call：给服务器发一条带回执的消息（两边各自的 call）
import { ref, onMounted, onUnmounted } from 'vue';
import { NInput, NButton, NTag } from 'naive-ui';

const props = defineProps({ call: { type: Function, required: true } });
const list = ref([]), name = ref(''), busy = ref(''), msg = ref('');
async function load() { try { list.value = (await props.call({ type: 'mesh-links' })) || []; } catch {} }
async function run(key, req, done) {
  if (busy.value) return;
  busy.value = key; msg.value = '';
  try { list.value = (await props.call(req)) || []; if (done) done(); } catch (e) { msg.value = String((e && e.message) || e); }
  busy.value = '';
}
const invite = () => name.value.trim() && run('invite', { type: 'mesh-invite', name: name.value.trim() }, () => { name.value = ''; });
const accept = (l) => run(l.id, { type: 'mesh-accept', id: l.id });
const remove = (l) => run(l.id, { type: 'mesh-remove', id: l.id });
const stateOf = (l) => (l.on ? ['已互通', 'success'] : l.dir === 'in' ? ['邀请你接入', 'warning'] : ['等对方接受', 'default']);

let timer = 0;
onMounted(() => { load(); timer = setInterval(load, 8000); });
onUnmounted(() => clearInterval(timer));
</script>

<template>
  <div class="ml">
    <div class="ml-tip">同一个账号下、开了组网的设备自动互通。要和别的账号的设备互通，在这里输对方的账号名发邀请；对方接受后，两个账号名下开着组网的设备就能用虚拟 IP 互相访问。只和这一个账号互通，不会连带对方邀请的其他账号；任何一方都可以随时断开。</div>
    <form class="ml-add" @submit.prevent="invite">
      <n-input v-model:value="name" placeholder="对方的账号名" maxlength="30" clearable />
      <n-button type="primary" attr-type="submit" :loading="busy === 'invite'" :disabled="!name.trim()">邀请</n-button>
    </form>
    <p v-if="msg" class="ml-err">{{ msg }}</p>
    <div v-for="l in list" :key="l.id" class="ml-row">
      <b class="ml-name">{{ l.name || '（账号已删除）' }}</b>
      <n-tag size="small" :type="stateOf(l)[1]" :bordered="false">{{ stateOf(l)[0] }}</n-tag>
      <n-button v-if="!l.on && l.dir === 'in'" size="small" type="primary" :loading="busy === l.id" @click="accept(l)">接受</n-button>
      <n-button size="small" quaternary :disabled="busy === l.id" @click="remove(l)">{{ l.on ? '断开' : l.dir === 'in' ? '拒绝' : '撤回' }}</n-button>
    </div>
  </div>
</template>

<style scoped>
.ml-tip{color:var(--muted);font-size:13px;line-height:1.6}
.ml-add{display:flex;gap:10px;margin-top:12px}
.ml-err{color:#E0777C;font-size:13px;margin:8px 0 0}
.ml-row{display:flex;align-items:center;gap:10px;padding:10px 0;border-top:1px solid var(--line)}
.ml-add + .ml-row,.ml-err + .ml-row{margin-top:12px}
.ml-name{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
</style>
