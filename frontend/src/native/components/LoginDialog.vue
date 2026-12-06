<script setup>
// 登录 / 用邀请码注册：弹窗，从左下角账号区或其他提示登录的地方打开
import { ref, watch, nextTick } from 'vue';
import { NModal, NCard, NTabs, NTab, NInput, NButton, NForm, NFormItem } from 'naive-ui';
import { st, invoke, refreshTunnels } from '../store';

const reg = ref(false), user = ref(''), pw = ref(''), invite = ref(''), msg = ref(''), busy = ref(false);
const userIn = ref(null);
watch(() => st.loginOpen, (v) => { if (v) { reg.value = false; msg.value = ''; nextTick(() => setTimeout(() => userIn.value && userIn.value.focus(), 50)); } });
watch(reg, () => (msg.value = ''));
async function submit() {
  busy.value = true; msg.value = '';
  try {
    if (reg.value) await invoke('tunnel_register', { username: user.value, password: pw.value, invite: invite.value });
    else await invoke('tunnel_login', { username: user.value, password: pw.value });
    pw.value = invite.value = '';
    refreshTunnels();
  } catch (e) { msg.value = String(e); }
  busy.value = false;
}
</script>

<template>
  <n-modal v-model:show="st.loginOpen" :mask-closable="true">
    <n-card style="width:400px;max-width:92vw" :bordered="false" closable role="dialog" @close="st.loginOpen = false">
      <n-tabs :value="reg ? 'reg' : 'login'" type="segment" animated @update:value="(v) => (reg = v === 'reg')">
        <n-tab name="login">登录</n-tab>
        <n-tab name="reg">用邀请码注册</n-tab>
      </n-tabs>
      <p class="muted" style="margin:12px 0 4px">{{ reg ? '向管理员要一个邀请码，就可以自己建一个账号。' : '登录后可以看到自己账号下的设备、给设备加备注和分组、使用端口隧道。' }}</p>
      <n-form @submit.prevent="submit">
        <n-form-item label="账号" :show-feedback="false" style="margin-top:8px">
          <n-input ref="userIn" v-model:value="user" :placeholder="reg ? '2–30 位，字母、数字或汉字' : 'admin'" :input-props="{ autocapitalize: 'off', spellcheck: false }" />
        </n-form-item>
        <n-form-item label="密码" :show-feedback="false" style="margin-top:8px">
          <n-input v-model:value="pw" type="password" show-password-on="click" placeholder="至少 8 位" @keydown.enter="submit" />
        </n-form-item>
        <n-form-item v-if="reg" label="邀请码" :show-feedback="false" style="margin-top:8px">
          <n-input v-model:value="invite" placeholder="向管理员索取" :input-props="{ autocapitalize: 'characters', spellcheck: false }" @keydown.enter="submit" />
        </n-form-item>
      </n-form>
      <p class="err">{{ msg }}</p>
      <n-button type="primary" block :loading="busy" @click="submit">{{ reg ? '注册并登录' : '登录' }}</n-button>
    </n-card>
  </n-modal>
</template>
