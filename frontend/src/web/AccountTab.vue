<script setup>
// 账号页：账号信息、改登录密码、外观、诊断数据（说明 + 开关 + 主动报告问题）、关于（各处的构建号、下载和主页入口）。
// 手机上没有侧栏，主题切换和退出登录只在这一页。
import { ref, computed, onMounted } from 'vue';
import { NInput, NButton, NSwitch } from 'naive-ui';
import { themeState, setTheme } from '@/common/theme';
import { fmtTime } from '@/common/fmt';
import { st, isAdmin, call, setToken, logout, api, tele } from './sig';
import { message, dialog, errText, copyText } from './ui';
import SvgIcon from './SvgIcon.vue';
import PlanUsage from './PlanUsage.vue';
import MeshLinks from '@/common/MeshLinks.vue';

const HOME = api('?home'), DOWNLOAD = api('download');
const REPO = 'https://github.com/lifei188381-spec/SuperDesk';
const host = location.host;

// ---------- 改密码（改完服务器发新令牌，其它地方的登录全部失效）----------
const pwOld = ref(''), pwNew = ref(''), pwNew2 = ref(''), msg = ref(''), ok = ref(false), busy = ref(false);
async function save() {
  if (busy.value) return;
  msg.value = ''; ok.value = false;
  if (!pwOld.value) { msg.value = '请输入原密码'; return; }
  if (pwNew.value.length < 8) { msg.value = '新密码至少 8 位'; return; }
  if (pwNew.value !== pwNew2.value) { msg.value = '两次输入的新密码不一样'; return; }
  busy.value = true;
  try {
    const r = await call({ type: 'password-change', old: pwOld.value, new: pwNew.value });
    if (r && r.token) setToken(r.token);
    pwOld.value = pwNew.value = pwNew2.value = ''; msg.value = '密码已修改。其它浏览器和客户端上的登录已失效，需要用新密码重新登录。'; ok.value = true;
  } catch (e) { msg.value = errText(e); }
  busy.value = false;
}
function askLogout() {
  dialog.warning({ title: '退出登录？', content: '只退出这个浏览器；设备和其它地方的登录不受影响。', positiveText: '退出', negativeText: '取消', onPositiveClick: () => logout() });
}

// ---------- 外观 ----------
const THEMES = [['dark', 'moon', '深色', '默认。和远控画面的深色界面一致'], ['light', 'sun', '浅色', '明亮环境下更清楚'], ['system', 'auto', '跟随系统', '跟着系统的深浅色自动切换']];

// ---------- 自己的打洞 / 中继服务器：只存在这个浏览器里，远控时接在服务器给的后面用 ----------
const iceGet = () => { try { return (localStorage.getItem('sd_ice') || '').replace(/;/g, '\n'); } catch (e) { return ''; } };
const iceText = ref(iceGet()), iceMsg = ref(''), iceOk = ref(false);
function iceSave() {
  const out = [];
  iceOk.value = false;
  for (const line of iceText.value.split(/[;\n]/).map((l) => l.trim()).filter(Boolean)) {
    const p = line.split(/\s+/), turn = /^turns?:/i.test(p[0]);
    if (!/^(stun|turn)s?:[A-Za-z0-9.\-:\[\]]+(\?transport=(udp|tcp))?$/i.test(p[0])) { iceMsg.value = `“${line}”：地址写法不对，例如 stun:example.com:3478`; return; }
    if (turn ? p.length !== 3 : p.length !== 1) { iceMsg.value = `“${line}”：${turn ? 'turn 地址后面要跟用户名和口令，用空格隔开' : 'stun 地址后面不用写别的'}`; return; }
    if (!out.includes(p.join(' '))) out.push(p.join(' '));
  }
  if (out.length > 8) { iceMsg.value = '最多加 8 条'; return; }
  try { if (out.length) localStorage.setItem('sd_ice', out.join(';')); else localStorage.removeItem('sd_ice'); } catch (e) { iceMsg.value = '浏览器不让保存这个设置'; return; }
  iceText.value = out.join('\n'); iceOk.value = true; iceMsg.value = out.length ? '已保存，下一次连接时生效' : '已清空';
}

// ---------- 诊断数据 ----------
const lsHas = () => { try { return localStorage.getItem('sd_tele_off') === '1'; } catch (e) { return false; } };
const teleOn = ref(!lsHas());
function setTele(on) {
  teleOn.value = on;
  try { if (on) localStorage.removeItem('sd_tele_off'); else localStorage.setItem('sd_tele_off', '1'); } catch (e) { message.error('浏览器不让保存这个设置'); return; }
  message.success(on ? '已开启：这个浏览器会自动上报诊断数据' : '已关闭：这个浏览器不再上报（已经打开的其它页面刷新后生效）');
}
const sdt = () => { try { return window.SDT || null; } catch (e) { return null; } };
const cid = computed(() => { const s = sdt(); return (s && s.cid) || ''; });
const hasSdt = !!sdt();
const reportNote = ref(''), reporting = ref(false);
async function report() {
  const s = sdt();
  if (!s || typeof s.report !== 'function' || reporting.value) return;
  reporting.value = true;
  try {
    // 约定里 report 可能直接给事故号，也可能给一个 Promise / 对象：都认
    let r = s.report(reportNote.value.trim());
    if (r && typeof r.then === 'function') r = await r;
    const id = typeof r === 'string' ? r : r && typeof r === 'object' ? r.id || r.inc || '' : '';
    if (r === false) message.warning('刚刚报过一次，过几秒再试');
    else { message.success('已上报' + (id ? '，编号 ' + String(id).slice(-6) : '') + '。管理员可以在“诊断”页看到'); reportNote.value = ''; }
  } catch (e) { message.error('没有报上去：' + errText(e)); }
  reporting.value = false;
}

// ---------- 关于 ----------
const ver = ref(null), verErr = ref('');
// eslint-disable-next-line no-undef
const FRONT = typeof __SD_FRONT_BUILD__ === 'string' ? __SD_FRONT_BUILD__ : '';
onMounted(async () => {
  try {
    const r = await fetch(api('api/version'), { cache: 'no-store' });
    if (!r.ok) throw new Error('服务器回了 ' + r.status + '（服务器可能还是旧版本）');
    const j = await r.json();
    ver.value = j && typeof j === 'object' ? j : {};
  } catch (e) { verErr.value = errText(e); tele.log('ui.version.fail', { msg: verErr.value }); }
});
const v = (k) => (ver.value && ver.value[k]) || '';
</script>

<template>
  <div class="page narrow">
    <header class="ph">
      <div class="ph-t">
        <h1>账号</h1>
        <p>这个账号在这台 SuperDesk 服务器上的设置。</p>
      </div>
    </header>

    <section class="panel me">
      <span class="avatar big">{{ ((st.user && st.user.name) || '?').slice(0, 1).toUpperCase() }}</span>
      <div class="me-b">
        <b class="ell">{{ st.user ? st.user.name : '正在登录…' }}</b>
        <div class="me-m">
          <span class="chip" :class="isAdmin ? 'gold' : ''">{{ st.user ? (isAdmin ? '管理员' : '普通用户') : '—' }}</span>
          <span class="chip"><span class="dot" :class="st.online ? 'on' : 'wait'" style="width:7px;height:7px;box-shadow:none"></span>{{ st.online ? '已连接' : '正在连接' }} {{ host }}</span>
          <span v-if="st.user && st.user.created" class="muted">{{ fmtTime(st.user.created) }} 创建</span>
        </div>
      </div>
      <n-button class="me-out" @click="askLogout"><template #icon><svg-icon name="logout" :size="16" /></template>退出登录</n-button>
    </section>
    <p class="muted tip">设备的备注名、分组、访问密码和端口隧道在 SuperDesk 客户端里管理，会跟着账号同步到这里。</p>

    <plan-usage />

    <section class="panel">
      <div class="panel-h"><svg-icon name="link" :size="18" /><h2>组网：和别的账号互通</h2></div>
      <mesh-links :call="call" />
    </section>

    <section class="panel">
      <div class="panel-h"><svg-icon name="lock" :size="18" /><h2>修改登录密码</h2></div>
      <form class="form" @submit.prevent="save">
        <label class="field">原密码<n-input v-model:value="pwOld" type="password" show-password-on="click" :input-props="{ autocomplete: 'current-password' }" /></label>
        <div class="form-row">
          <label class="field">新密码（至少 8 位）<n-input v-model:value="pwNew" type="password" show-password-on="click" :input-props="{ autocomplete: 'new-password' }" /></label>
          <label class="field">再输一次新密码<n-input v-model:value="pwNew2" type="password" show-password-on="click" :input-props="{ autocomplete: 'new-password' }" /></label>
        </div>
        <div class="sub-row">
          <n-button type="primary" attr-type="submit" :loading="busy" :disabled="!st.online">修改密码</n-button>
          <span class="err" :class="{ 'ok-msg': ok }" role="status" style="margin:0;min-height:0;flex:1 1 200px">{{ msg }}</span>
        </div>
      </form>
    </section>

    <section class="panel">
      <div class="panel-h"><svg-icon name="sun" :size="18" /><h2>外观</h2></div>
      <div class="themes" role="radiogroup" aria-label="主题">
        <button v-for="t in THEMES" :key="t[0]" type="button" role="radio" :aria-checked="themeState.mode === t[0]" :class="{ on: themeState.mode === t[0] }" @click="setTheme(t[0])">
          <span class="th-pre" :class="'p-' + t[0]"><i></i><i></i></span>
          <span class="th-t"><b><svg-icon :name="t[1]" :size="15" />{{ t[2] }}</b><span>{{ t[3] }}</span></span>
        </button>
      </div>
    </section>

    <section class="panel">
      <div class="panel-h"><svg-icon name="link" :size="18" /><h2>自己的打洞 / 中继服务器</h2></div>
      <p class="lead">不填就只用这台服务器给的。填了的话，这个浏览器远控时会在服务器给的之外再用这些（标准的 STUN / TURN 服务器，比如自己架的 coturn）。只存在这个浏览器里，不上传。</p>
      <n-input v-model:value="iceText" type="textarea" :autosize="{ minRows: 2, maxRows: 6 }" placeholder="一行一条，例如：&#10;stun:stun.example.com:3478&#10;turn:turn.example.com:3478 用户名 口令" :input-props="{ spellcheck: false }" />
      <div class="sub-row" style="margin-top:12px">
        <n-button @click="iceSave">保存</n-button>
        <span class="err" :class="{ 'ok-msg': iceOk }" role="status" style="margin:0;min-height:0;flex:1 1 200px">{{ iceMsg }}</span>
      </div>
    </section>

    <section class="panel">
      <div class="panel-h"><svg-icon name="diag" :size="18" /><h2>诊断数据</h2><n-switch :value="teleOn" :aria-label="'自动上报诊断数据'" @update:value="setTele" /></div>
      <p class="lead">为了出问题时能直接定位，网页会自动记录页面报错、连接过程（信令、WebRTC 的状态和统计）和设备环境信息（浏览器、系统、屏幕、支持的能力），并上报到<b>这台 SuperDesk 服务器本身</b>，只有服务器的管理员能看。</p>
      <ul class="facts">
        <li><svg-icon name="check" :size="15" />不包含按键内容、剪贴板内容、画面内容，也不包含密码和登录令牌。</li>
        <li><svg-icon name="check" :size="15" />不发给任何第三方：数据只存在你们自己的服务器上，默认保留 14 天。</li>
        <li><svg-icon name="check" :size="15" />关掉之后这个浏览器不再上传；出问题时排查会慢一些。这个开关只管这个浏览器。</li>
      </ul>
      <div v-if="cid" class="kv"><span>这个浏览器的标识</span><b class="mono sel-text">{{ cid }}</b><button type="button" class="tlink" @click="copyText(cid, '标识已复制')">复制</button></div>
      <template v-if="hasSdt">
        <div class="rep">
          <n-input v-model:value="reportNote" :maxlength="300" placeholder="遇到问题了？写一句发生了什么（可以留空）" :disabled="!teleOn" @keydown.enter="report" />
          <n-button :loading="reporting" :disabled="!teleOn" @click="report"><template #icon><svg-icon name="alert" :size="16" /></template>报告问题</n-button>
        </div>
        <p class="muted" style="margin:8px 0 0">会把这个页面最近的运行记录连同你写的这句话一起传给服务器。远控画面里的问题，请在远控工具栏的“报告问题”里报，那边的记录才完整。</p>
      </template>
      <p v-else class="muted" style="margin:12px 0 0">这台服务器还没有提供诊断采集脚本，现在没有任何数据上报。</p>
    </section>

    <section class="panel">
      <div class="panel-h"><svg-icon name="info" :size="18" /><h2>关于</h2></div>
      <dl class="about">
        <div><dt>网页构建号</dt><dd class="mono sel-text">{{ v('web') || (ver ? '—' : verErr ? '—' : '…') }}</dd></div>
        <div><dt>服务器构建号</dt><dd class="mono sel-text">{{ v('server') || (ver ? '—' : verErr ? '—' : '…') }}</dd></div>
        <div><dt>最新客户端版本</dt><dd class="mono sel-text">{{ v('latest') || (ver ? '—' : verErr ? '—' : '…') }}</dd></div>
        <div v-if="FRONT"><dt>控制台打包时间</dt><dd class="mono sel-text">{{ FRONT }}</dd></div>
      </dl>
      <p v-if="verErr" class="muted" style="margin:10px 0 0">构建号没查到：{{ verErr }}</p>
      <div class="links">
        <a :href="DOWNLOAD"><svg-icon name="download" :size="16" /><span><b>下载客户端</b><i>安装包和安装方法</i></span><svg-icon name="right" :size="15" /></a>
        <a :href="HOME"><svg-icon name="home" :size="16" /><span><b>SuperDesk 主页</b><i>这套东西能做什么</i></span><svg-icon name="right" :size="15" /></a>
        <a :href="REPO" target="_blank" rel="noopener"><svg-icon name="github" :size="16" /><span><b>GitHub 仓库</b><i>源码、规范和问题反馈</i></span><svg-icon name="external" :size="15" /></a>
      </div>
      <p class="muted" style="margin:14px 0 0">SuperDesk：自建远程桌面 + SSH 网关。所有流量只经过你自己的服务器，没有第三方账号，也没有订阅费。</p>
    </section>
  </div>
</template>

<style scoped>
.me{display:flex;align-items:center;gap:16px;flex-wrap:wrap}
.avatar.big{width:54px;height:54px;font-size:22px}
.me-b{flex:1 1 200px;min-width:0}
.me-b > b{display:block;font-size:18px;font-weight:650;line-height:1.3}
.me-m{display:flex;align-items:center;flex-wrap:wrap;gap:6px 8px;margin-top:6px}
.me-out{flex:none}
.tip{margin:10px 4px 16px}
.sub-row{display:flex;align-items:center;gap:12px 14px;flex-wrap:wrap}
.themes{display:grid;grid-template-columns:repeat(auto-fit,minmax(170px,1fr));gap:10px}
.themes button{display:flex;flex-direction:column;gap:10px;padding:10px;border-radius:var(--r-s);border:1px solid var(--line);background:var(--card2);color:inherit;font:inherit;text-align:left;cursor:pointer;min-width:0;transition:border-color .15s,transform .18s}
.themes button:hover{transform:translateY(-1px)}
.themes button.on{border-color:var(--brand);box-shadow:0 0 0 1px var(--brand) inset}
.th-pre{display:flex;gap:6px;height:54px;padding:8px;border-radius:8px;border:1px solid rgba(128,128,128,.25)}
.th-pre i{display:block;border-radius:4px}
.th-pre i:first-child{width:26%}
.th-pre i:last-child{flex:1}
.p-dark{background:#0e1116}.p-dark i{background:#1d222a}
.p-light{background:#f3f5f8}.p-light i{background:#fff;box-shadow:0 0 0 1px #dfe3e9 inset}
.p-system{background:linear-gradient(105deg,#0e1116 50%,#f3f5f8 50%)}.p-system i:first-child{background:#1d222a}.p-system i:last-child{background:linear-gradient(105deg,#1d222a 36%,#fff 36%)}
.th-t{display:flex;flex-direction:column;gap:2px;min-width:0}
.th-t b{display:flex;align-items:center;gap:7px;font-size:13.5px;font-weight:600}
.th-t span{font-size:12px;color:var(--muted);line-height:1.5}
.lead b{color:var(--fg);font-weight:600}
.facts{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:7px;font-size:13px;line-height:1.65;color:var(--muted)}
.facts li{display:flex;gap:9px;align-items:flex-start}
.facts .ic{color:var(--ok);margin-top:3px}
.kv{display:flex;align-items:center;flex-wrap:wrap;gap:6px 12px;margin-top:14px;padding-top:14px;border-top:1px solid var(--line2);font-size:12.5px;color:var(--muted)}
.kv b{color:var(--fg);font-weight:500}
.rep{display:flex;gap:8px;flex-wrap:wrap;margin-top:14px}
.rep .n-input{flex:1 1 220px;min-width:0}
.about{display:grid;grid-template-columns:repeat(auto-fill,minmax(180px,1fr));gap:12px 18px;margin:0}
.about dt{font-size:11.5px;color:var(--muted);margin-bottom:2px}
.about dd{margin:0;font-size:13.5px;color:var(--gold);word-break:break-all}
.links{display:grid;grid-template-columns:repeat(auto-fit,minmax(220px,1fr));gap:10px;margin-top:16px}
.links a{display:flex;align-items:center;gap:12px;padding:12px 14px;border-radius:var(--r-s);border:1px solid var(--line);background:var(--card2);text-decoration:none;color:var(--fg);min-width:0;transition:border-color .15s,transform .18s}
.links a:hover{border-color:var(--brand-line);transform:translateY(-1px)}
.links a > .ic:first-child{color:var(--gold)}
.links a > .ic:last-child{color:var(--faint)}
.links span{flex:1;min-width:0;display:flex;flex-direction:column}
.links b{font-size:13.5px;font-weight:600}
.links i{font-style:normal;font-size:12px;color:var(--muted)}
</style>
