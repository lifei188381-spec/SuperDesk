<script setup>
// 登录 / 用邀请码注册。桌面是左右分栏（左：品牌和这套东西能干什么；右：表单），手机上收成一栏。
// 安装包不在这里列了：下载页（../download）专门做这件事。
import { ref } from 'vue';
import { NInput, NButton } from 'naive-ui';
import { login, api } from './sig';
import SvgIcon from './SvgIcon.vue';

const ICON = api('icon.svg'), HOME = api('?home'), DOWNLOAD = api('download');
const REPO = 'https://github.com/lifei188381-spec/SuperDesk';
const user = ref(''), pw = ref(''), invite = ref(''), reg = ref(false), err = ref(''), busy = ref(false);
async function submit() {
  if (busy.value) return;
  if (!pw.value) { err.value = '请输入密码'; return; }
  if (reg.value && !invite.value.trim()) { err.value = '请输入邀请码'; return; }
  err.value = ''; busy.value = true;
  try { await login(user.value, pw.value, reg.value ? invite.value.trim() : ''); pw.value = ''; invite.value = ''; }
  catch (e) { err.value = e.message; }
  busy.value = false;
}
const POINTS = [
  ['devices', '打开网页就能远控', '手机、平板、电脑的浏览器都行，不用装控制端；也可以添加到主屏幕当应用用。'],
  ['shield', '流量只走你自己的服务器', '信令和中继都在这台服务器上，没有第三方账号，也没有订阅费。'],
  ['ssh', '内置 SSH 网关', '在浏览器里开终端，连到服务器够得着的任何一台主机。'],
  ['power', '远程开机', '关着的电脑，由同一局域网里另一台在线设备代发开机信号。'],
];
</script>

<template>
  <div class="lg">
    <section class="lg-brand">
      <svg class="lg-mark" viewBox="0 0 96 96" aria-hidden="true"><path d="M48 48L48 14L22 40Z"/><path d="M48 48L82 48L56 22Z"/><path d="M48 48L48 82L74 56Z"/><path d="M48 48L14 48L40 74Z"/></svg>
      <a class="lg-logo" :href="HOME"><img :src="ICON" alt=""><span>SuperDesk</span></a>
      <div class="lg-copy">
        <h1>自建远程桌面<br><em>+ SSH 网关</em></h1>
        <p>所有流量只经过你自己的服务器，没有第三方账号，也没有订阅费。</p>
        <ul>
          <li v-for="p in POINTS" :key="p[0]"><span class="pi"><svg-icon :name="p[0]" :size="18" /></span><div><b>{{ p[1] }}</b><span>{{ p[2] }}</span></div></li>
        </ul>
      </div>
      <div class="lg-foot">这是你自己部署的 SuperDesk 服务器的控制台。</div>
    </section>

    <section class="lg-form">
      <form class="lg-card" @submit.prevent="submit">
        <a class="lg-logo m" :href="HOME"><img :src="ICON" alt=""><span>SuperDesk</span></a>
        <h2>{{ reg ? '用邀请码注册' : '登录控制台' }}</h2>
        <p class="sub">{{ reg ? '向管理员要一个邀请码，注册后就是一个普通账号。' : '用这台服务器上的账号登录。' }}</p>
        <label class="field">账号<n-input v-model:value="user" size="large" :placeholder="reg ? '给自己起个账号名' : '管理员是 admin'" :maxlength="30" :input-props="{ autocomplete: 'username', autocapitalize: 'off', autocorrect: 'off', spellcheck: false, name: 'username' }" /></label>
        <label class="field">密码<n-input v-model:value="pw" size="large" type="password" show-password-on="click" :placeholder="reg ? '至少 8 位' : ''" :input-props="{ autocomplete: reg ? 'new-password' : 'current-password', name: 'password' }" /></label>
        <label v-if="reg" class="field">邀请码<n-input v-model:value="invite" size="large" placeholder="向管理员索取" :input-props="{ autocapitalize: 'characters', autocomplete: 'off', spellcheck: false }" /></label>
        <p v-if="err" class="err" role="alert">{{ err }}</p>
        <n-button type="primary" size="large" block attr-type="submit" :loading="busy">{{ reg ? '注册并登录' : '登录' }}</n-button>
        <button type="button" class="tlink sw" @click="reg = !reg; err = ''">{{ reg ? '已有账号，去登录' : '没有账号？用邀请码注册' }}</button>
      </form>
      <nav class="lg-links">
        <a :href="DOWNLOAD"><svg-icon name="download" :size="16" />下载客户端</a>
        <a :href="HOME"><svg-icon name="info" :size="16" />了解 SuperDesk</a>
        <a :href="REPO" target="_blank" rel="noopener"><svg-icon name="github" :size="16" />GitHub</a>
      </nav>
    </section>
  </div>
</template>

<style scoped>
.lg{min-height:100vh;min-height:100dvh;display:grid;grid-template-columns:minmax(0,1.08fr) minmax(0,.92fr);background:var(--bg)}
.lg-brand{position:relative;overflow:hidden;display:flex;flex-direction:column;gap:40px;padding:48px clamp(32px,5vw,72px);border-right:1px solid var(--line);
  background:radial-gradient(760px 520px at 12% 0%,rgba(163,41,49,.22),transparent 68%),radial-gradient(620px 420px at 100% 100%,rgba(201,164,106,.08),transparent 70%),var(--side)}
.lg-mark{position:absolute;right:-90px;bottom:-110px;width:460px;height:460px;fill:var(--brand);opacity:.09;transform:rotate(14deg);pointer-events:none}
.lg-logo{display:inline-flex;align-items:center;gap:11px;font-size:19px;font-weight:700;letter-spacing:.2px;color:var(--fg);text-decoration:none;align-self:flex-start}
.lg-logo img{width:34px;height:34px;border-radius:9px}
.lg-logo.m{display:none}
.lg-copy{position:relative;margin:auto 0;max-width:520px}
.lg-copy h1{margin:0;font-size:clamp(30px,3.4vw,44px);line-height:1.18;font-weight:700;letter-spacing:.5px}
.lg-copy h1 em{font-style:normal;color:var(--gold)}
.lg-copy > p{margin:18px 0 0;font-size:15.5px;line-height:1.75;color:var(--muted)}
.lg-copy ul{list-style:none;margin:34px 0 0;padding:0;display:flex;flex-direction:column;gap:18px}
.lg-copy li{display:flex;gap:14px;align-items:flex-start}
.pi{width:38px;height:38px;border-radius:11px;flex:none;display:flex;align-items:center;justify-content:center;background:var(--brand-soft);color:var(--brand-fg);border:1px solid rgba(163,41,49,.28)}
.lg-copy li b{display:block;font-size:14.5px;font-weight:600}
.lg-copy li span{display:block;margin-top:2px;font-size:13px;line-height:1.65;color:var(--muted)}
.lg-foot{position:relative;font-size:12px;color:var(--faint)}

.lg-form{display:flex;flex-direction:column;align-items:center;justify-content:center;gap:22px;padding:40px 24px calc(32px + var(--safe-b))}
.lg-card{width:min(400px,100%);display:flex;flex-direction:column;gap:14px;padding:34px 32px 26px;background:var(--card);border:1px solid var(--line);border-radius:18px;box-shadow:var(--shadow)}
.lg-card h2{margin:0;font-size:21px;font-weight:650}
.sub{margin:-8px 0 6px;color:var(--muted);font-size:13px;line-height:1.6}
.lg-card .err{margin:-4px 0 -2px}
.sw{align-self:center;font-size:13px;margin-top:2px}
.lg-links{display:flex;gap:22px;flex-wrap:wrap;justify-content:center}
.lg-links a{display:inline-flex;align-items:center;gap:7px;color:var(--muted);font-size:13px;text-decoration:none;transition:color .15s}
.lg-links a:hover{color:var(--fg)}

@media (max-width:899px){
  .lg{grid-template-columns:minmax(0,1fr);background:radial-gradient(700px 380px at 50% -80px,rgba(163,41,49,.2),transparent 70%),var(--bg)}
  .lg-brand{display:none}
  .lg-logo.m{display:inline-flex;align-self:center;margin-bottom:8px;font-size:20px}
  .lg-form{justify-content:flex-start;padding-top:calc(9vh + var(--safe-t))}
  .lg-card{padding:28px 22px 22px}
  .lg-card h2,.sub{text-align:center}
}
</style>
