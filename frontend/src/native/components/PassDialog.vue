<script setup>
// 输验证码 / 固定密码：谁的设备都要（同账号的也一样）。先和对方核对，对了才往下走；
// 勾了“记住密码”就记在本机（不同步到服务器），下次不用再输；没勾的只在这次运行期间有效
import { ref, computed, watch, nextTick } from 'vue';
import { NModal, NCard, NInput, NButton, NCheckbox } from 'naive-ui';
import { st, invoke, refreshTunnels } from '../store';
import { fmtCode } from '@/common/fmt';

const show = computed({ get: () => !!st.passAsk, set: (v) => { if (!v) st.passAsk = null; } });
const d = computed(() => (st.passAsk && st.passAsk.dev) || {});
const pass = ref(''), remember = ref(true), err = ref(''), busy = ref(false), inp = ref(null);
watch(() => st.passAsk, (v) => {
  if (!v) return;
  pass.value = ''; err.value = v.tip || ''; busy.value = false; remember.value = true;
  nextTick(() => setTimeout(() => inp.value && inp.value.focus(), 60));
});
async function ok() {
  const a = st.passAsk;
  if (!a || busy.value) return;
  const p = pass.value.trim();
  if (!p) { err.value = '请输入验证码或固定密码'; return; }
  busy.value = true; err.value = '';
  try {
    // 别家站点上的设备（设备码@站点）：本机到那一家没有常驻连接，密码交给远控窗口去和对方核对（不对会在窗口里重新问）
    if (!String(a.dev.id).includes('@')) await invoke('pass_check', { device: a.dev.id, pass: p, remember: remember.value });
  } catch (e) {
    busy.value = false; err.value = String(e); pass.value = '';
    nextTick(() => inp.value && inp.value.focus());
    return;
  }
  st.passAsk = null; busy.value = false;
  refreshTunnels();
  try { await a.then(p, remember.value); } catch (e) { /* 后续动作自己提示 */ }
}
// 不知道密码：开远控窗口，由它向对方发“请求连接”，等坐在那台设备前的人点接受（等待、取消、被拒的提示都在那个窗口里）
async function askPeer() {
  const a = st.passAsk;
  if (!a || !a.askPeer || busy.value) return;
  st.passAsk = null;
  try { await a.askPeer(); } catch (e) { /* 后续动作自己提示 */ }
}
</script>

<template>
  <n-modal v-model:show="show">
    <n-card style="width:380px;max-width:92vw" :bordered="false" closable :title="'连接 ' + (d.remark || d.name || '')" @close="show = false">
      <div class="muted mono" style="margin-top:-8px">{{ fmtCode(d.id) }}</div>
      <form style="margin-top:12px" @submit.prevent="ok">
        <n-input ref="inp" v-model:value="pass" type="password" show-password-on="click" placeholder="那台设备的验证码或固定密码" :input-props="{ autocomplete: 'off', spellcheck: false }" @keydown.enter.prevent="ok" />
        <n-checkbox v-model:checked="remember" style="margin-top:10px">记住密码</n-checkbox>
        <p class="err">{{ err }}</p>
        <p v-if="st.passAsk && st.passAsk.askPeer" style="margin:0 0 8px"><n-button text type="primary" @click="askPeer">不知道密码？请对方同意</n-button></p>
        <div class="muted" style="font-size:12px;line-height:1.6">验证码在那台设备的 SuperDesk 首页上；人不在跟前时用它的固定密码（在那台设备的“设置 → 来访验证”里设）。密码只在本机和那台设备之间核对，不经过服务器。</div>
      </form>
      <template #footer>
        <div class="row">
          <n-button type="primary" :loading="busy" @click="ok">连接</n-button>
          <n-button @click="show = false">取消</n-button>
        </div>
      </template>
    </n-card>
  </n-modal>
</template>
