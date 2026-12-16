<script setup>
// 会议：发起会议、加入会议。会议本身开在单独的会议窗口里（native/src/ui.rs 的 open_meet，页面是 src/web/meet），
// 只有客户端能发起会议、共享这台电脑的屏幕；网页只能参会。
import { ref } from 'vue';
import { NCard, NButton, NInput } from 'naive-ui';
import { invoke, loggedIn, st } from '../store';
import { toast } from '@/common/theme';

const title = ref(''), pass = ref(''), code = ref(''), joinPass = ref(''), busy = ref('');
async function open(args, what) {
  busy.value = what;
  try { await invoke('open_meet', args); } catch (e) { toast(e); }
  busy.value = '';
}
const start = () => open({ room: null, pass: null, create: { title: title.value.trim(), pass: pass.value } }, 'start');
function doJoin() {
  // 粘贴整条会议链接、带空格的会议号也认
  const m = /([a-z0-9]{6,20})\s*$/.exec(code.value.trim().toLowerCase().replace(/[\s-]/g, ''));
  if (!m) { toast('会议号不对'); return; }
  open({ room: m[1], pass: joinPass.value || null, create: null }, 'join');
}
const mine = () => open({ room: null, pass: null, create: null }, 'mine');
</script>

<template>
  <div class="meet-page">
    <div class="cards">
      <n-card title="发起会议" size="small">
        <div class="col">
          <n-input v-model:value="title" placeholder="会议名称（可不填）" :maxlength="60" :disabled="!loggedIn" />
          <n-input v-model:value="pass" placeholder="会议密码（可不设）" :maxlength="40" :disabled="!loggedIn" />
          <n-button type="primary" block :disabled="!loggedIn" :loading="busy === 'start'" @click="start">发起会议</n-button>
          <p class="hint">{{ loggedIn ? '会议开在单独的窗口里，进去后能共享这台电脑的屏幕，或者只共享几个应用的窗口。' : '发起会议要先登录账号。' }}</p>
        </div>
      </n-card>
      <n-card title="加入会议" size="small">
        <div class="col">
          <n-input v-model:value="code" placeholder="会议号或会议链接" @keyup.enter="doJoin" />
          <n-input v-model:value="joinPass" type="password" show-password-on="click" placeholder="会议密码（没有就不填）" :maxlength="40" @keyup.enter="doJoin" />
          <n-button block :disabled="!code.trim()" :loading="busy === 'join'" @click="doJoin">加入</n-button>
          <p class="hint">参加别人的会议不用登录。别人用浏览器打开会议链接也能参会，但只有客户端能共享屏幕。</p>
        </div>
      </n-card>
    </div>
    <n-card v-if="loggedIn" size="small">
      <div class="row">
        <div class="grow"><b>我的会议和录像</b><p class="hint">个人会议室、预约的会议、云录制的录像{{ st.t && st.t.user ? '（' + st.t.user.name + '）' : '' }}</p></div>
        <n-button :loading="busy === 'mine'" @click="mine">打开</n-button>
      </div>
    </n-card>
  </div>
</template>

<style scoped>
.meet-page{display:flex;flex-direction:column;gap:16px}
.cards{display:grid;grid-template-columns:1fr 1fr;gap:16px}
@media (max-width:820px){.cards{grid-template-columns:1fr}}
.col{display:flex;flex-direction:column;gap:10px}
.row{display:flex;align-items:center;gap:12px}
.grow{flex:1;min-width:0}
.hint{margin:0;color:var(--muted);font-size:12.5px;line-height:1.7}
</style>
