<script setup>
// 首页：安装被控端卡片 / 本机设备码与验证码（三档被控开关）、远程控制另一台设备、概览三块、最近连接、缺授权提示
import { ref, computed } from 'vue';
import { NButton, NCard, NAlert, NInput, NRadioGroup, NRadioButton, NTooltip, NCheckbox } from 'naive-ui';
import { st, loggedIn, selfId, invoke, call, refresh, refreshTunnels, showPage, select, setupErr } from '../store';
import { devIndex, openDlg } from '../devices';
import { toast } from '@/common/theme';
import { fmtCode, digits, ago, OSN } from '@/common/fmt';
import TunnelsIn from '../components/TunnelsIn.vue';

const s = computed(() => st.s);
const guardBusy = ref(false);
async function guard(restore) {
  guardBusy.value = true;
  try { toast(await invoke('display_guard', { restore })); } catch (e) { toast(e); }
  guardBusy.value = false;
  refresh();
}
const mac = computed(() => s.value && s.value.platform === 'macos');
const TEXT = { online: '在线，可以被远程控制', connecting: '正在连接服务器…', offline: '未连接', stopped: '被控端没有运行', disabled: '被控已关闭，别人连不到这台电脑' };
const cm = computed(() => (s.value && s.value.controlMode) || 'all');
const view = computed(() => {
  const x = s.value; if (!x || !x.installed) return null;
  const a = x.access, stt = { ...(x.status || {}) };
  // 谁来连都要验证码 / 固定密码（同账号的也一样）；关闭被控时说明现在是什么状态
  const on = cm.value !== 'off';
  const temp = on && a.mode !== 'fixed';
  if (cm.value === 'off' && stt.state !== 'disabled') stt.state = 'disabled';
  return {
    label: temp ? '验证码' : on ? '访问方式' : '凭设备码访问',
    code: temp ? (a.code ? a.code.replace(/(\d{3})(\d{3})/, '$1 $2') : '…') : on ? '固定密码' : '被控已关闭',
    temp,
    dot: stt.state || 'stopped',
    text: stt.sessions > 0 ? `正在被远程控制（${stt.sessions} 个连接）` : (TEXT[stt.state] || stt.state),
    sub: ' · ' + (stt.state === 'offline' && stt.message ? stt.message + ' · ' : '') + x.name + (on && a.mode === 'both' ? ' · 固定密码也可用' : '') + (cm.value === 'account' ? ' · 只让同账号的人连' : ''),
  };
});
const perms = computed(() => (mac.value && s.value.installed && s.value.perms ? s.value.perms : null));

const installBusy = ref(false);
async function install() {
  installBusy.value = true; setupErr.text = '';
  try { await invoke('install_agent'); } catch (e) { setupErr.text = String(e); }
  installBusy.value = false; refresh();
}
async function setControl(m) {
  try {
    await invoke('set_control', { mode: m });
    toast({ all: '全部可控：谁凭设备码加验证码 / 固定密码都可以连（同账号的也要输）', account: '仅同账号可控：别的账号一律回绝，同账号的照样要输验证码 / 固定密码', off: '已关闭被控：这台电脑已从服务器下线' }[m]);
  } catch (e) { toast(e); }
  refresh();
}
// 没设固定密码：人不在这台电脑跟前时就连不回来了（验证码只显示在这台电脑的屏幕上），首页提醒一下
const noFixed = computed(() => !!(s.value && s.value.installed && s.value.access && !s.value.access.fixed && cm.value !== 'off'));
const copy = (text, ok) => navigator.clipboard.writeText(text).then(() => toast(ok), () => toast('复制失败'));
const vcBusy = ref(false);
function refreshCode() { vcBusy.value = true; invoke('refresh_code').then(() => setTimeout(() => { vcBusy.value = false; refresh(); }, 1500)).catch((e) => { vcBusy.value = false; toast(e); }); }

// ---------- 输入设备码连接 ----------
const anon = computed(() => !!(st.t && st.t.anon));
const ccId = ref(''), ccPass = ref(''), ccMsg = ref(''), ccBusy = ref(''), ccRemember = ref(true);
// 设备码后面可以跟 @站点（连别家站点上的设备，协议 8.3 第 4 步）：数字部分照旧三位一组，@ 后面原样留着
const siteOf = (v) => { const i = String(v).indexOf('@'); return i < 0 ? null : String(v).slice(i + 1).replace(/[^\w.\-:[\]]/g, '').slice(0, 80); };
const onId = (v) => { const s = siteOf(v), i = String(v).indexOf('@'); ccId.value = digits(i < 0 ? v : String(v).slice(0, i)).slice(0, 9).replace(/(\d{3})(?=\d)/g, '$1 ') + (s === null ? '' : '@' + s); };
async function connectByCode(which, mode, view, files) {
  ccBusy.value = which; ccMsg.value = '';
  try {
    const site = siteOf(ccId.value) || '';
    const id = digits(ccId.value.split('@')[0]), pass = ccPass.value.trim();
    if (id.length !== 9) throw '设备码是 9 位数字';
    if (site) {
      // 别家站点：不用登录主服务方、不查名字；密码交给远控窗口去和对方核对（不对会在窗口里重新问），记住的密码按“设备码@站点”存
      const key = id + '@' + site;
      if (files) throw '别家站点上的设备暂时只支持远程控制';
      if (!pass && !(st.t && (st.t.passes || []).includes(key))) throw '请输入对方的验证码或固定密码';
      await invoke('open_remote', { device: key, name: '', mode, view, files, pass: pass || null, remember: ccRemember.value });
      ccPass.value = ''; ccBusy.value = ''; refreshTunnels(); return;
    }
    if (id === selfId.value) throw '这是本机的设备码';
    // 没登录：服务器开放了免登录入口（st.t.anon）也能连，只是查不到对方的名字、用不了中继
    if (!loggedIn.value && !anon.value) { st.loginOpen = true; throw '请先登录（或用邀请码注册一个账号）'; }
    const d = loggedIn.value ? await call({ type: 'device-peek', device: id }) : { name: id, mine: false };
    const saved = st.t && (st.t.passes || []).includes(id);
    // 谁的设备都要验证码 / 固定密码：这次填了就先和对方核对（对了并且勾了“记住密码”才记在本机），没填就用记住的
    if (!pass && !saved) throw '请输入对方的验证码或固定密码';
    if (pass) await invoke('pass_check', { device: id, pass, remember: ccRemember.value });
    // 别人的设备记进“最近连接”（下次点卡片直接连）
    if (!d.mine) await invoke('book_set', { id, patch: { name: d.name, platform: d.platform, last: Date.now() } });
    await invoke('open_remote', { device: id, name: d.name, mode, view, files, pass: pass || null, remember: ccRemember.value });
    ccPass.value = '';
  } catch (e) { ccMsg.value = String(e); }
  ccBusy.value = ''; refreshTunnels();
}

// ---------- 概览三块 + 最近连接 ----------
const others = computed(() => [...devIndex.value.values()].filter((d) => d.id !== selfId.value));
const tiles = computed(() => {
  const t = st.t || { tunnels: [] }, all = others.value, n = st.net.result;
  const live = t.tunnels.filter((x) => x.link).length;
  const m = (n && n.metrics) || {};
  return {
    dev: `${all.filter((d) => d.online).length} / ${all.length}`,
    tn: t.tunnels.length + ' 条', tnSub: '端口隧道' + (t.tunnels.length ? ` · ${live} 条已连通` : ''),
    net: n ? (n.grade.level === '×' ? '连不上' : n.grade.title + '（' + n.grade.level + '）') : '检测中',
    netSub: '网络状态' + (m.rtt != null ? ' · 延迟 ' + m.rtt + ' ms' : ''),
  };
});
const recent = computed(() => others.value.filter((d) => d.last).sort((a, b) => b.last - a.last).slice(0, 8));
const goTunnels = () => { const x = st.t && st.t.tunnels[0]; showPage('devices'); if (x) select(x.device); };
const openNet = (e) => { e.stopPropagation(); st.net.pinned = true; };
</script>

<template>
  <section class="page wide">
    <!-- 显示设置被别的程序改了（不是在系统设置里改的）：问本机的人恢复还是保留 -->
    <n-alert v-if="s && s.displayChanged" type="warning" title="显示设置被改动了" style="margin-bottom:14px">
      原来：{{ s.displayChanged.from }}<br>现在：{{ s.displayChanged.to }}<br>
      <span class="muted">可能是远程控制时被改的。</span>
      <div style="margin-top:8px;display:flex;gap:8px">
        <n-button size="small" type="primary" :loading="guardBusy" @click="guard(true)">恢复原来的</n-button>
        <n-button size="small" :disabled="guardBusy" @click="guard(false)">保留现在的</n-button>
      </div>
    </n-alert>
    <!-- 还没装被控端 -->
    <n-card v-if="s && !s.installed" title="还没有安装被控端">
      <p style="margin-top:0">{{ mac ? '安装后，这台 Mac 会在登录时自动上线，可以随时被远程控制。' : '安装后，这台电脑会在开机时自动上线，可以随时被远程控制（包括锁屏和登录界面）。' }}</p>
      <n-alert v-if="s.needsMove" type="warning" :show-icon="false" style="margin-bottom:10px">请先把 SuperDesk 拖进“应用程序”文件夹，再从“应用程序”里打开它。</n-alert>
      <n-button v-else type="primary" :loading="installBusy" @click="install">安装到这台电脑</n-button>
      <p class="err">{{ setupErr.text }}</p>
    </n-card>

    <!-- 本机：设备码 + 验证码 + 状态 + 三档被控开关 -->
    <div v-if="view" class="self" :class="{ off: cm === 'off' }">
      <div class="two">
        <div>
          <h1>本机设备码</h1>
          <div><span class="code sel-text">{{ fmtCode(s.id) }}</span><button class="cp" @click="selfId && copy(selfId, '设备码已复制')">复制</button></div>
          <div v-if="s.fp" class="muted sel-text" title="这台电脑的身份指纹。别人连接时如果提示“身份密钥变了”，让对方核对这一串">身份指纹 {{ s.fp }}</div>
        </div>
        <div class="vbox">
          <h1>{{ view.label }}</h1>
          <div class="row" style="align-items:baseline">
            <span class="vcode sel-text" :class="{ small: !view.temp }">{{ vcBusy ? '…' : view.code }}</span>
            <a v-if="view.temp" class="lnk" @click="refreshCode">换一个</a>
          </div>
        </div>
      </div>
      <div class="st">
        <span class="dot" :class="view.dot"></span><span>{{ view.text }}</span><span class="sub">{{ view.sub }}</span>
        <div class="seg">
          <n-tooltip v-for="b in [['all', '全部可控', '谁凭设备码加验证码 / 固定密码都可以连（同账号的设备也要输）'], ['account', '仅同账号', '只有登录了同一个账号的人能连这台电脑（照样要输验证码 / 固定密码），别的账号一律回绝'], ['off', '关闭', '这台电脑从服务器下线，任何人都连不进来；本机仍然可以去控制别的设备']]" :key="b[0]" placement="bottom">
            <template #trigger><button :class="{ on: cm === b[0] }" @click="setControl(b[0])">{{ b[1] }}</button></template>
            {{ b[2] }}
          </n-tooltip>
        </div>
      </div>
    </div>

    <!-- 没设固定密码：出门在外连不回来 -->
    <n-alert v-if="noFixed" type="info" :show-icon="false" style="margin-bottom:14px">
      <div class="row" style="align-items:center;gap:14px">
        <div style="flex:1;min-width:0">
          <b>建议给这台电脑设一个固定密码</b>
          <div class="muted" style="margin-top:2px">谁来连都要输验证码或固定密码，同账号的设备也一样。验证码只显示在这台电脑的屏幕上，人不在跟前时只能靠固定密码连回来</div>
        </div>
        <n-button type="primary" @click="showPage('settings')">去设置</n-button>
      </div>
    </n-alert>

    <!-- 远程控制另一台设备 -->
    <n-card class="conn">
      <h1 class="ct">远程控制另一台设备</h1>
      <div class="ccbox">
        <label class="fld big"><span>设备码</span><input :value="ccId" placeholder="000 000 000" maxlength="96" :style="ccId.includes('@') ? 'font-size:15px;letter-spacing:0' : ''" spellcheck="false" autocomplete="off" @input="onId($event.target.value)" @keydown.enter="connectByCode('go', 'office', false, false)"></label>
        <label class="fld"><span>验证码 / 固定密码</span><input v-model="ccPass" type="password" placeholder="记住过的可以不填" autocomplete="off" spellcheck="false" @keydown.enter="connectByCode('go', 'office', false, false)"></label>
        <n-button type="primary" class="go" :loading="ccBusy === 'go'" :disabled="!!ccBusy" @click="connectByCode('go', 'office', false, false)">远程控制</n-button>
      </div>
      <div class="ccsub"><n-checkbox v-model:checked="ccRemember" size="small">记住密码</n-checkbox><span>·</span>也可以
        <n-button text :disabled="!!ccBusy" @click="connectByCode('view', 'office', true, false)">仅观看</n-button>
        <n-button text :disabled="!!ccBusy" @click="connectByCode('files', 'office', false, true)">传输文件</n-button>
        <span class="err grow" style="text-align:right;margin:0">{{ ccMsg }}</span>
      </div>
      <div class="ccsub" style="opacity:.7">连别家站点上的设备：设备码后面加 @站点，例如 123 456 789@desk.example.com（那一家不开放免登录的话，先到“用户与服务中心”页登录那一家）
      </div>
    </n-card>

    <!-- 概览 -->
    <div v-if="loggedIn" class="tiles">
      <div class="tile" @click="showPage('devices')"><span class="ic"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/></svg></span><div><b>{{ tiles.dev }}</b><span>我的设备 · 在线 / 全部</span></div></div>
      <div class="tile" @click="goTunnels"><span class="ic b"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 12h16M14 6l6 6-6 6"/><path d="M4 6v12"/></svg></span><div><b>{{ tiles.tn }}</b><span>{{ tiles.tnSub }}</span></div></div>
      <div class="tile" @click="openNet"><span class="ic o"><svg width="22" height="22" viewBox="0 0 24 24" fill="currentColor"><rect x="3" y="15" width="3.5" height="6" rx="1"/><rect x="8.5" y="11" width="3.5" height="10" rx="1"/><rect x="14" y="7" width="3.5" height="14" rx="1"/><rect x="19.5" y="3" width="3.5" height="18" rx="1" opacity=".35"/></svg></span><div><b>{{ tiles.net }}</b><span>{{ tiles.netSub }}</span></div></div>
    </div>
    <div v-if="loggedIn && recent.length">
      <div class="sec" style="margin:4px 0 8px">最近连接</div>
      <div class="recent">
        <div v-for="d in recent" :key="d.id" class="rc" title="点击查看这台设备" @click="showPage('devices'); select(d.id)">
          <div class="os">{{ OSN[d.platform] || 'PC' }}<i :class="{ on: d.online }"></i></div>
          <div class="rb"><b>{{ d.remark || d.name }}</b><small>{{ fmtCode(d.id) }} · {{ ago(d.last) }}</small></div>
        </div>
      </div>
    </div>

    <!-- 只在缺授权时出现；都授权了就不显示 -->
    <tunnels-in v-if="s && s.installed" style="margin-top:14px" />

    <n-card v-if="perms && !(perms.screen && perms.access)" title="还差系统授权">
      <div v-if="!perms.screen" class="perm"><span class="badge no">!</span><span class="grow">录屏与系统录音<small>没有它，别人连上来只能看到黑屏</small></span><n-button size="small" @click="invoke('open_perm', { kind: 'screen' })">去授权</n-button></div>
      <div v-if="!perms.access" class="perm"><span class="badge no">!</span><span class="grow">辅助功能<small>没有它，别人连上来不能操作键盘和鼠标</small></span><n-button size="small" @click="invoke('open_perm', { kind: 'access' })">去授权</n-button></div>
      <div class="muted">点“去授权”会打开系统设置的对应页面，把 SuperDesk 的开关打开即可；录屏权限打开后需要重启一次被控端。</div>
    </n-card>

    <div v-if="st.t && !loggedIn" class="muted"><template v-if="anon">不登录也可以凭设备码和对方的验证码 / 固定密码直接连接（两边网络打不通时需要中继，中继要登录）。</template>登录后可以看到自己账号下的设备、给设备加备注和分组、使用端口隧道。<n-button text type="primary" size="small" @click="st.loginOpen = true">现在登录</n-button></div>
  </section>
</template>

<style scoped>
.self{position:relative;overflow:hidden;border-radius:16px;padding:26px 28px;color:#fff;background:linear-gradient(125deg,#6E1A1F 0%,#8A2229 52%,#B8333B 100%);box-shadow:0 10px 30px rgba(163,41,49,.22)}
.self::before,.self::after{content:"";position:absolute;border-radius:50%;background:rgba(255,255,255,.08);pointer-events:none}
.self::before{width:340px;height:340px;right:-90px;top:-150px}
.self::after{width:220px;height:220px;right:120px;bottom:-140px}
.self.off{background:linear-gradient(125deg,#343a40 0%,#495057 60%,#5c636a 100%);box-shadow:none}
.self h1{color:rgba(255,255,255,.78);font-size:12.5px;font-weight:600;margin:0 0 6px;letter-spacing:.5px}
.two{position:relative;z-index:1;display:flex;gap:26px;align-items:stretch;flex-wrap:wrap}
.code{font:600 46px/1.2 var(--mono);letter-spacing:2px}
.cp{border:1px solid rgba(255,255,255,.35);background:rgba(255,255,255,.14);color:#fff;border-radius:7px;padding:3px 10px;font-size:12px;margin-left:12px;vertical-align:middle;cursor:pointer}
.cp:hover{background:rgba(255,255,255,.26);border-color:#fff}
.vbox{background:rgba(255,255,255,.14);border:1px solid rgba(255,255,255,.22);border-radius:12px;padding:12px 18px;backdrop-filter:blur(4px);margin-left:auto;min-width:210px}
.vcode{font:600 30px/1.2 var(--mono);letter-spacing:2px}
.vcode.small{font-size:18px;letter-spacing:0}
.lnk{color:rgba(255,255,255,.85);text-decoration:underline;font-size:12.5px;cursor:pointer}
.st{position:relative;z-index:1;display:flex;align-items:center;gap:8px;margin-top:16px;font-size:13.5px}
.st .sub{color:rgba(255,255,255,.72);font-size:12.5px}
.dot{width:9px;height:9px;border-radius:50%;background:#adb5bd;flex:none;box-shadow:0 0 0 3px rgba(255,255,255,.25)}
.dot.online{background:#d3f9d8}.dot.connecting{background:#ffd43b}.dot.offline,.dot.stopped{background:#ff8787}
.seg{margin-left:auto;display:flex;padding:3px;border-radius:18px;background:rgba(0,0,0,.2);border:1px solid rgba(255,255,255,.25)}
.seg button{border:0;background:none;color:rgba(255,255,255,.85);padding:5px 14px;border-radius:15px;font:inherit;font-size:12.5px;cursor:pointer;transition:background .15s,color .15s}
.seg button:hover{color:#fff}
.seg button.on{background:#fff;color:#6E1A1F;font-weight:600;box-shadow:0 1px 4px rgba(0,0,0,.15)}
.self.off .seg button.on{color:#495057}
.ct{font-size:14px;font-weight:600;margin:0 0 12px}
.ccbox{display:flex;gap:10px;align-items:stretch;flex-wrap:wrap}
.fld{flex:1;min-width:190px;display:flex;flex-direction:column;justify-content:center;border:1.5px solid var(--line);border-radius:12px;background:var(--input);padding:7px 14px 6px;cursor:text;transition:border-color .15s,box-shadow .15s}
.fld.big{flex:1.25}
.fld:hover{border-color:rgba(163,41,49,.5)}
.fld:focus-within{border-color:var(--brand);box-shadow:0 0 0 3px rgba(163,41,49,.18)}
.fld span{font-size:11.5px;color:var(--muted);line-height:1.3}
.fld input{border:0;background:none;padding:0;margin:1px 0 0;width:100%;font:inherit;font-size:16px;color:var(--fg);outline:none}
.fld input::placeholder{color:var(--ph)}
.fld.big input{font:600 21px/1.3 var(--mono);letter-spacing:1.5px}
.go{min-height:56px;padding:0 26px;font-size:15px;border-radius:12px}
.ccsub{display:flex;align-items:center;gap:14px;margin-top:10px;min-height:20px;font-size:12.5px;color:var(--muted)}
.tiles{display:grid;grid-template-columns:repeat(3,1fr);gap:14px}
@media(max-width:860px){.tiles{grid-template-columns:1fr}}
@media(max-width:720px){
  .self{padding:18px 16px}
  .two{gap:14px}
  .code{font-size:clamp(28px,9.5vw,46px);letter-spacing:1px}
  .vbox{margin-left:0;flex:1;min-width:0}
  .st{flex-wrap:wrap}
  .seg{margin-left:0}
  .fld{min-width:0;flex-basis:100%}
  .go{flex:1}
  .ccsub{flex-wrap:wrap;gap:6px 14px}
}
.tile{background:var(--card);border:1px solid var(--line);border-radius:14px;padding:16px 18px;cursor:pointer;display:flex;gap:14px;align-items:center;transition:border-color .15s,transform .15s}
.tile:hover{border-color:var(--brand);transform:translateY(-1px)}
.ic{width:44px;height:44px;border-radius:12px;display:flex;align-items:center;justify-content:center;flex:none;background:rgba(163,41,49,.14);color:#E0777C}
.ic.b{background:rgba(76,110,245,.16);color:#748ffc}
.ic.o{background:rgba(245,159,0,.16);color:#fcc419}
.tile b{display:block;font-size:20px;font-weight:650;line-height:1.25}
.tile span{font-size:12.5px;color:var(--muted)}
</style>
