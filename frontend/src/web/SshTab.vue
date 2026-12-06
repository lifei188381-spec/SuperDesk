<script setup>
// SSH 网关：新建连接 + 常用主机。连接由服务器代连，所以目标主机只要服务器够得着就行（内网机器也可以）。
// 常用主机只记主机、端口和用户名，不存密码和私钥；与远控舞台旧页面同一个 localStorage 键 sd_ssh。
import { ref, nextTick } from 'vue';
import { NInput, NInputNumber, NButton, NCheckbox } from 'naive-ui';
import { lsGet, lsSet } from '@/common/fmt';
import { message } from './ui';
import SvgIcon from './SvgIcon.vue';
import TermView from './TermView.vue';

const clean = (l) => (Array.isArray(l) ? l : []).filter((h) => h && typeof h.host === 'string' && h.host).map((h) => ({ host: h.host, port: +h.port || 22, user: String(h.user || '') }));
const host = ref(''), port = ref(22), user = ref(''), pass = ref(''), key = ref(''), phrase = ref(''), save = ref(true), useKey = ref(false);
const saved = ref(clean(lsGet('sd_ssh', [])));
const passIn = ref(null), phraseIn = ref(null);
const term = ref(null);
const same = (h, o) => h.host === o.host && h.user === o.user && h.port === o.port;
function submit() {
  const o = { host: host.value.trim(), port: +port.value || 22, username: user.value.trim(), password: pass.value, privateKey: useKey.value ? key.value.trim() : '', passphrase: useKey.value ? phrase.value : '' };
  if (!o.host || !o.username) return message.warning('请填写主机和用户名');
  if (save.value) {
    const me = { host: o.host, port: o.port, user: o.username };
    const list = [me, ...clean(lsGet('sd_ssh', [])).filter((h) => !same(h, me))].slice(0, 20);
    lsSet('sd_ssh', list); saved.value = list;
  }
  // 密码和口令只在这一次连接里用，表单里不留
  pass.value = ''; phrase.value = '';
  term.value = o;
}
function use(h) {
  host.value = h.host; port.value = h.port; user.value = h.user;
  nextTick(() => { const el = useKey.value && key.value.trim() ? phraseIn.value : passIn.value; if (el) el.focus(); });
}
function del(h) {
  const l = saved.value.filter((x) => !same(x, h));
  lsSet('sd_ssh', l); saved.value = l;
}
const label = (h) => h.user + '@' + h.host + (h.port !== 22 ? ':' + h.port : '');
</script>

<template>
  <div class="page">
    <header class="ph">
      <div class="ph-t">
        <h1>SSH</h1>
        <p>在浏览器里开终端。由这台服务器代连，目标主机只要服务器够得着就行。</p>
      </div>
    </header>
    <div class="cols">
      <section class="panel">
        <div class="panel-h"><svg-icon name="ssh" :size="18" /><h2>新建连接</h2></div>
        <form class="form" @submit.prevent="submit">
          <div class="form-row">
            <label class="field" style="flex:3 1 200px">主机<n-input v-model:value="host" placeholder="192.168.1.10 或域名" :input-props="{ autocapitalize: 'off', autocorrect: 'off', spellcheck: false, autocomplete: 'off' }" /></label>
            <label class="field" style="flex:1 1 84px;max-width:120px">端口<n-input-number v-model:value="port" :min="1" :max="65535" :show-button="false" /></label>
          </div>
          <label class="field">用户名<n-input v-model:value="user" placeholder="root" :input-props="{ autocapitalize: 'off', autocorrect: 'off', spellcheck: false, autocomplete: 'off' }" /></label>
          <div class="seg auth" role="group" aria-label="验证方式">
            <button type="button" :class="{ on: !useKey }" @click="useKey = false"><svg-icon name="lock" :size="14" />密码</button>
            <button type="button" :class="{ on: useKey }" @click="useKey = true"><svg-icon name="key" :size="14" />私钥</button>
          </div>
          <label v-if="!useKey" class="field">密码<n-input ref="passIn" v-model:value="pass" type="password" show-password-on="click" :input-props="{ autocomplete: 'off' }" /></label>
          <template v-else>
            <label class="field">私钥内容<n-input v-model:value="key" type="textarea" :rows="5" placeholder="-----BEGIN OPENSSH PRIVATE KEY-----" :input-props="{ spellcheck: false, autocapitalize: 'off', autocomplete: 'off' }" class="mono" /></label>
            <label class="field">私钥口令（没有就留空）<n-input ref="phraseIn" v-model:value="phrase" type="password" show-password-on="click" :input-props="{ autocomplete: 'off' }" /></label>
          </template>
          <div class="sub-row">
            <n-checkbox v-model:checked="save">记住主机和用户名</n-checkbox>
            <span class="grow"></span>
            <n-button type="primary" attr-type="submit"><template #icon><svg-icon name="arrow" :size="16" /></template>连接</n-button>
          </div>
          <p class="hint"><svg-icon name="shield" :size="14" />密码和私钥只用于这一次连接：发给这台服务器，由它去登录目标主机；不保存在浏览器里。</p>
        </form>
      </section>

      <section class="panel">
        <div class="panel-h"><svg-icon name="server" :size="18" /><h2>常用主机</h2><span v-if="saved.length" class="muted num">{{ saved.length }}</span></div>
        <div v-if="saved.length" class="hosts">
          <div v-for="h in saved" :key="label(h)" class="host" :class="{ on: host === h.host && user === h.user && +port === h.port }">
            <button type="button" class="host-b" :title="'填入 ' + label(h) + '，再输入密码'" @click="use(h)">
              <span class="host-ic"><svg-icon name="ssh" :size="17" /></span>
              <span class="host-t"><b class="mono ell">{{ h.host }}{{ h.port !== 22 ? ':' + h.port : '' }}</b><span class="ell">{{ h.user }}</span></span>
            </button>
            <button type="button" class="host-x" title="从常用主机里删掉" :aria-label="'删除 ' + label(h)" @click="del(h)"><svg-icon name="close" :size="14" /></button>
          </div>
        </div>
        <div v-else class="empty" style="padding:30px 10px">
          <div class="empty-ic"><svg-icon name="server" :size="26" /></div>
          <p>还没有常用主机。连接时勾上“记住主机和用户名”，下次点一下就能填好。</p>
        </div>
      </section>
    </div>
    <term-view v-if="term" :o="term" @close="term = null" />
  </div>
</template>

<style scoped>
.cols{display:grid;grid-template-columns:minmax(0,1.15fr) minmax(0,1fr);gap:16px;align-items:start}
.cols .panel + .panel{margin-top:0}
@media (max-width:899px){.cols{grid-template-columns:minmax(0,1fr)}}
.auth{align-self:flex-start}
.sub-row{display:flex;align-items:center;gap:12px;flex-wrap:wrap}
.hint{display:flex;gap:8px;align-items:flex-start;margin:0;font-size:12px;line-height:1.65;color:var(--faint)}
.hint .ic{margin-top:3px}
.hosts{display:grid;grid-template-columns:repeat(auto-fill,minmax(200px,1fr));gap:10px}
.host{position:relative;display:flex;min-width:0;border:1px solid var(--line);border-radius:var(--r-s);background:var(--card2);transition:transform .18s,border-color .18s}
.host:hover{transform:translateY(-1px);border-color:var(--brand-line)}
.host.on{border-color:var(--brand-line);background:var(--brand-soft)}
.host-b{flex:1;min-width:0;display:flex;align-items:center;gap:11px;padding:11px 34px 11px 12px;border:0;background:none;color:inherit;font:inherit;text-align:left;cursor:pointer;border-radius:inherit}
.host-ic{width:34px;height:34px;border-radius:9px;flex:none;display:flex;align-items:center;justify-content:center;background:var(--card);border:1px solid var(--line);color:var(--gold)}
.host-t{min-width:0;display:flex;flex-direction:column}
.host-t b{font-size:13px;font-weight:600}
.host-t span{font-size:12px;color:var(--muted)}
.host-x{position:absolute;right:6px;top:6px;width:24px;height:24px;border-radius:7px;border:0;background:none;color:var(--faint);display:flex;align-items:center;justify-content:center;cursor:pointer;opacity:0;transition:opacity .15s,background .15s,color .15s}
.host:hover .host-x,.host-x:focus-visible{opacity:1}
.host-x:hover{background:var(--press);color:var(--bad)}
@media (hover:none){.host-x{opacity:1}}
</style>
