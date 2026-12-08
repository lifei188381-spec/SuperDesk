<script setup>
// 设置：本机、来访验证、远程功能（隐私屏 / 终端 / 隧道的开关）、隐私屏样式、安全、外观、内网安装、插件、登录密码
import { ref, computed, watch, onMounted, onUnmounted } from 'vue';
import { NCard, NButton, NInput, NRadioGroup, NRadio, NTag, NSwitch, NSelect, NCheckboxGroup, NCheckbox } from 'naive-ui';
import { st, loggedIn, invoke, call, refresh, syncPlugins } from '../store';
import { toast, themeState, setTheme } from '@/common/theme';

const s = computed(() => st.s);
const mac = computed(() => s.value && s.value.platform === 'macos');
const Msg = (text = '', ok = false) => ({ text, ok });

// ---------- 基本设置 ----------
const fName = ref(''), fServer = ref(''), fKey = ref(''), saveMsg = ref(Msg()), busy = ref('');
let filled = false;
const fill = () => { if (!filled && s.value) { fName.value = s.value.name; fServer.value = s.value.server; filled = true; } };
watch(s, fill, { immediate: true });
async function act(which, msgRef, fn) {
  busy.value = which; msgRef.value = Msg();
  try { await fn(); } catch (e) { msgRef.value = Msg(String(e)); }
  busy.value = ''; refresh();
}
const save = () => act('save', saveMsg, async () => {
  await invoke('save_settings', { server: fServer.value, key: fKey.value, name: fName.value });
  fKey.value = ''; saveMsg.value = Msg('已保存', true);
});
const uninstall = () => act('un', saveMsg, () => invoke('uninstall_agent'));
const openBrowser = () => act('br', saveMsg, () => invoke('open_browser'));

// ---------- 凭设备码访问的方式 ----------
const am = ref('temp'), amPass = ref(''), amMsg = ref(Msg());
watch(() => s.value && s.value.access.mode, (v) => { if (!st.amDirty && v) am.value = v; }, { immediate: true });
const amSave = () => act('am', amMsg, async () => {
  await invoke('set_access', { mode: am.value, pass: amPass.value });
  amPass.value = ''; st.amDirty = false; amMsg.value = Msg('已保存', true);
});

// ---------- 远程功能：隐私屏 / 终端 / 端口隧道，都只有开关（开：同账号直接用，其他人需本机同意） ----------
const fnMsg = ref(Msg());
const FEATS = [
  ['privacyPolicy', 'set_privacy_policy', '隐私屏', '遮住本机屏幕'],
  ['termPolicy', 'set_term_policy', '远程终端', '打开本机命令行'],
  ['tunnelPolicy', 'set_tunnel_policy', '端口隧道', '经本机访问内网'],
];
const isOn = (key) => !!(s.value && s.value[key] === 'on');
async function setFeat(cmd, on) {
  fnMsg.value = Msg();
  try { await invoke(cmd, { policy: on ? 'on' : 'off' }); fnMsg.value = Msg('已保存', true); } catch (e) { fnMsg.value = Msg(String(e)); }
  refresh();
}

// ---------- 隐私屏样式：由本机决定，同账号的控制端也能远程改 ----------
const pvMsg = ref(Msg());
const SCENES = [
  ['update', '正在更新'], ['bsod', '蓝屏'], ['chkdsk', '磁盘修复'], ['term', '终端滚屏'],
  ['matrix', '代码雨'], ['clock', '大时钟'], ['nosignal', '无信号'], ['dnd', '请勿打扰'],
];
const looks = computed(() => [
  { type: 'group', label: '动态场景', key: 'g1', children: SCENES.map(([v, l]) => ({ label: l, value: 'scene:' + v })) },
  { type: 'group', label: '静态', key: 'g2', children: [
    { label: '纯黑', value: 'black' },
    { label: '极光', value: 'theme:aurora' }, { label: '深海', value: 'theme:ocean' }, { label: '暮色', value: 'theme:dusk' }, { label: '晨雾', value: 'theme:mist' },
    ...(s.value && s.value.privacyImage ? [{ label: '自定义图片', value: 'image' }] : []),
  ] },
]);
// 请勿打扰可以改字
const hasText = computed(() => s.value && s.value.privacyMode === 'scene:dnd');
const pvText = ref('');
watch(() => s.value && s.value.privacyText, (v) => { pvText.value = v || ''; }, { immediate: true });
// 动态场景的预览图（被控端同一个渲染器画的一帧）
const preview = ref('');
async function loadPreview() {
  const m = s.value && s.value.privacyMode;
  preview.value = m && m.startsWith('scene:') ? (await invoke('privacy_preview', { mode: m, text: s.value.privacyText || '' }).catch(() => '')) || '' : '';
}
watch(() => s.value && [s.value.privacyMode, s.value.privacyText].join('|'), loadPreview, { immediate: true });
async function setLook(patch) {
  const cur = { mode: s.value.privacyMode, block: !!s.value.privacyBlock, auto: !!s.value.privacyAuto, text: s.value.privacyText || '', ...patch };
  pvMsg.value = Msg();
  try { await invoke('set_privacy_look', cur); pvMsg.value = Msg('已保存', true); } catch (e) { pvMsg.value = Msg(String(e)); }
  refresh();
}

// ---------- 安全：连上先锁屏 / 断开后锁屏 / 连接浮窗 / 远控时静音 ----------
const lkMsg = ref(Msg());

// ---------- 已授权的控制端（被控端本机的授权名单，见 native/src/authz.rs）----------
const az = ref({ locked: false, controllers: [], pending: [] }), azMsg = ref(Msg());
async function azLoad() { try { az.value = await invoke('auth_state'); } catch {} }
async function azSet(op, value, okText) {
  azMsg.value = Msg();
  try { await invoke('auth_set', { op, value }); azMsg.value = Msg(okText || '已保存', true); } catch (e) { azMsg.value = Msg(String(e)); }
  azLoad();
}
const azWhen = (t) => (t ? new Date(t * 1000).toLocaleString() : '—');
azLoad();
// 权限范围（协议第 3.5 节）：每个已授权的控制端能做什么。能键鼠就一定能看画面，这一条由被控端补上
const scopeNames = [['view', '看画面'], ['control', '键鼠'], ['term', '终端'], ['file', '文件'], ['tunnel', '隧道'], ['net', '组网']];
function azScope(c, list) {
  const v = list.includes('control') && !list.includes('view') ? ['view', ...list] : list;
  c.scope = v;
  azSet('scope', c.pub + '=' + v.join(','), v.length ? '权限已改' : '已改成什么都不能做（相当于暂停授权）');
}
// 配对码带的权限范围：配对进来的控制端就是这个范围
const pcPresets = [
  { label: '完全控制', value: 'all' },
  { label: '只看画面', value: 'view' },
  { label: '键鼠控制', value: 'view,control' },
  { label: '只传文件', value: 'file' },
];
const pcScope = ref('all');
// 配对码（native/src/pair.rs）：新控制端凭它加进名单，不用在这里核对指纹。有码时每 3 秒刷一次，配对成功后名单里马上能看到
const pc = ref(null);
async function pcLoad() { try { pc.value = await invoke('pair_code_status'); } catch {} }
async function pcNew() {
  azMsg.value = Msg();
  const scope = pcScope.value === 'all' ? null : pcScope.value.split(',');
  try { pc.value = await invoke('pair_code_new', { scope }); } catch (e) { azMsg.value = Msg(String(e)); }
}
const pcTime = (t) => new Date(t * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
pcLoad();
const pcTimer = setInterval(() => { if (pc.value) { pcLoad(); azLoad(); } }, 3000);
onUnmounted(() => clearInterval(pcTimer));
async function setOpt(name, on) {
  lkMsg.value = Msg();
  try { await invoke('set_host_option', { name, on }); lkMsg.value = Msg('已保存', true); } catch (e) { lkMsg.value = Msg(String(e)); }
  refresh();
}
async function setLock(which, v) {
  const connect = which === 'c' ? v : !!(s.value && s.value.lockConnect);
  const disconnect = which === 'd' ? v : !!(s.value && s.value.lockDisconnect);
  lkMsg.value = Msg();
  try { await invoke('set_lock_policy', { connect, disconnect }); lkMsg.value = Msg('已保存', true); } catch (e) { lkMsg.value = Msg(String(e)); }
  refresh();
}

const plMsg = ref(''), plBusy = ref({});
async function loadPlugins() { plMsg.value = ''; try { await syncPlugins(); } catch (e) { plMsg.value = String(e); } }
async function plAct(p, cmd, doing) {
  plBusy.value = { ...plBusy.value, [p.id]: doing }; plMsg.value = '';
  try { await invoke(cmd, { id: p.id }); } catch (e) { plMsg.value = String(e); }
  plBusy.value = { ...plBusy.value, [p.id]: '' };
  loadPlugins();
}
onMounted(loadPlugins);

// ---------- 修改登录密码 ----------
const pwOld = ref(''), pwNew = ref(''), pwMsg = ref(Msg());
const pwSave = () => act('pw', pwMsg, async () => { await call({ type: 'password-change', old: pwOld.value, new: pwNew.value }); pwOld.value = pwNew.value = ''; pwMsg.value = Msg('密码已修改', true); });

const copyLan = () => s.value.lanGet && navigator.clipboard.writeText(s.value.lanGet).then(() => toast('地址已复制'), () => toast('复制失败'));
</script>

<template>
  <section class="page">
    <n-card title="本机">
      <div class="fl"><span>设备名称</span><n-input v-model:value="fName" :maxlength="40" /></div>
      <div class="fl"><span>服务器地址</span><n-input v-model:value="fServer" placeholder="ws://example.com:8765" :input-props="{ spellcheck: false, autocapitalize: 'off' }" /></div>
      <div class="fl"><span>接入密钥</span><n-input v-model:value="fKey" type="password" show-password-on="click" placeholder="留空表示不修改" :input-props="{ autocomplete: 'off' }" /></div>
      <p class="err" :class="{ 'ok-msg': saveMsg.ok }">{{ saveMsg.text }}</p>
      <div class="row"><n-button type="primary" :loading="busy === 'save'" @click="save">保存并重新连接</n-button><span class="grow"></span><n-button text :loading="busy === 'un'" @click="uninstall">{{ mac ? '停用被控端' : '卸载 SuperDesk' }}</n-button></div>
    </n-card>

    <n-card title="来访验证">
      <div class="muted">同账号免验证；其他人凭设备码来访时按此核对，连错 5 次锁 10 分钟。</div>
      <n-radio-group :value="am" class="radios" @update:value="(v) => { am = v; st.amDirty = true; }">
        <n-radio value="temp"><b>临时验证码</b>（推荐）<small>首页显示，每次启动更换</small></n-radio>
        <n-radio value="fixed"><b>固定密码</b><small>适合无人值守</small></n-radio>
        <n-radio value="both"><b>两者皆可</b></n-radio>
      </n-radio-group>
      <div v-if="am === 'fixed' || am === 'both'" class="fl"><span>固定密码（至少 6 位）</span><n-input v-model:value="amPass" type="password" show-password-on="click" :placeholder="s && s.access.fixed ? '已经设过；留空表示不改' : ''" :input-props="{ autocomplete: 'new-password' }" @input="st.amDirty = true" /></div>
      <p class="err" :class="{ 'ok-msg': amMsg.ok }">{{ amMsg.text }}</p>
      <n-button type="primary" :loading="busy === 'am'" @click="amSave">保存</n-button>
    </n-card>

    <n-card v-if="s && s.lanGet" title="内网安装">
      <div class="muted">在那台电脑的浏览器里打开下面的地址，就能下载安装包，页面上还有一条可以直接粘贴到命令行的一键安装命令。那台电脑不需要能上外网：安装包经这台电脑转发，装好后也会自动借这台电脑上线。</div>
      <div class="row" style="margin-top:10px"><code class="grow lan">{{ s.lanGet }}</code><n-button @click="copyLan">复制</n-button></div>
    </n-card>

    <n-card title="远程功能">
      <div class="muted">开启后，同账号直接用，其他人需你在本机同意。</div>
      <div v-for="f in FEATS" :key="f[0]" class="sw">
        <span class="grow"><b>{{ f[2] }}</b><small>{{ f[3] }}</small></span>
        <n-switch :value="isOn(f[0])" @update:value="(v) => setFeat(f[1], v)" />
      </div>
      <p class="err" :class="{ 'ok-msg': fnMsg.ok }">{{ fnMsg.text }}</p>
    </n-card>

    <n-card v-if="s && s.privacyPolicy === 'on'" title="隐私屏">
      <div class="sw">
        <span class="grow"><b>显示</b></span>
        <n-select size="small" style="width:140px" :value="s.privacyMode" :options="looks" @update:value="(v) => setLook({ mode: v })" />
      </div>
      <img v-if="preview" :src="preview" class="pv-img" alt="预览">
      <div v-if="hasText" class="sw">
        <span class="grow"><b>文字</b></span>
        <n-input size="small" style="width:200px" :value="pvText" :maxlength="40" :placeholder="'会议中，请勿打扰'" @update:value="(v) => (pvText = v)" @blur="pvText !== (s.privacyText || '') && setLook({ text: pvText })" />
      </div>
      <div class="sw">
        <span class="grow"><b>禁用本机键鼠</b><small>仅同账号开启时生效</small></span>
        <n-switch :value="!!s.privacyBlock" @update:value="(v) => setLook({ block: v })" />
      </div>
      <div class="sw">
        <span class="grow"><b>连上即开启</b><small>有人远控时自动遮屏</small></span>
        <n-switch :value="!!s.privacyAuto" @update:value="(v) => setLook({ auto: v })" />
      </div>
      <p class="muted" style="margin:6px 0 0;font-size:12px">本机按 {{ mac ? '⌃⌥⇧X' : 'Ctrl+Alt+Shift+X' }} 可紧急解除。同账号的控制端也能远程改这些设置。</p>
      <p class="err" :class="{ 'ok-msg': pvMsg.ok }">{{ pvMsg.text }}</p>
    </n-card>

    <n-card title="安全">
      <div class="sw"><span class="grow"><b>连上先锁屏</b><small>对方需输入本机登录密码</small></span><n-switch :value="!!(s && s.lockConnect)" @update:value="(v) => setLock('c', v)" /></div>
      <div class="sw"><span class="grow"><b>断开后锁屏</b></span><n-switch :value="!!(s && s.lockDisconnect)" @update:value="(v) => setLock('d', v)" /></div>
      <div class="sw"><span class="grow"><b>连接浮窗</b><small>本机显示谁在看、可一键断开</small></span><n-switch :value="!!(s && s.indicator)" @update:value="(v) => setOpt('indicator', v)" /></div>
      <div class="sw"><span class="grow"><b>远控时静音</b><small>本机不出声，声音照传对方</small></span><n-switch :value="!!(s && s.muteLocal)" @update:value="(v) => setOpt('mute', v)" /></div>
      <p class="err" :class="{ 'ok-msg': lkMsg.ok }">{{ lkMsg.text }}</p>
    </n-card>

    <n-card title="已授权的控制端">
      <div class="sw"><span class="grow"><b>只允许已授权的控制端</b><small>关着时，同账号的控制端第一次连上来会自动记进下面的名单；打开后只认名单里的，新的控制端要在这里点“允许”。凭验证码 / 访问密码来访的不受影响</small></span><n-switch :value="!!az.locked" @update:value="(v) => azSet('mode', v ? 'locked' : 'auto')" /></div>
      <div class="sw"><span class="grow"><b>配对码<span v-if="pc" class="sel-text" style="margin-left:10px;font-size:20px;letter-spacing:3px">{{ pc.code.slice(0, 3) }} {{ pc.code.slice(3) }}</span></b>
        <small v-if="pc">在新的浏览器或手机上连这台设备时输入；{{ pcTime(pc.exp) }} 前有效，只能用一次<template v-if="pc.scope && pc.scope.length < scopeNames.length">；配对进来的只能：{{ pc.scope.map((k) => (scopeNames.find((n) => n[0] === k) || [k, k])[1]).join('、') || '无' }}</template></small>
        <small v-else>人不在这台电脑前也能加新的控制端：在这里或已授权的控制端（远控的安全面板）生成，对方连接时输入。配对码不经过服务器</small></span>
        <n-select v-model:value="pcScope" size="small" style="width:110px;margin-right:6px" :options="pcPresets" />
        <n-button size="small" @click="pcNew">{{ pc ? '换一个' : '生成' }}</n-button></div>
      <div v-if="az.pending.length" class="muted" style="margin-top:10px">待允许（先在对方那边核对指纹一致再点）</div>
      <div v-for="c in az.pending" :key="c.pub" class="sw"><span class="grow"><b class="sel-text">{{ c.fp }}</b><small>{{ c.name || '未知' }} · {{ azWhen(c.at) }} 来过</small></span>
        <n-button size="small" type="primary" @click="azSet('allow', c.pub, '已允许')">允许</n-button><n-button size="small" quaternary @click="azSet('remove', c.pub, '已忽略')">忽略</n-button></div>
      <div class="muted" style="margin-top:10px">{{ az.controllers.length ? '已授权' : '名单还是空的：有控制端连上来后会出现在这里' }}</div>
      <div v-for="c in az.controllers" :key="c.pub" class="sw"><span class="grow"><b class="sel-text">{{ c.fp }}</b><small>{{ c.name || '未知' }} · {{ c.via === 'manual' ? '手动允许' : c.via === 'pair' ? '配对码加入' : '自动记入' }} · 上次 {{ azWhen(c.last) }}</small>
          <n-checkbox-group :value="c.scope || []" size="small" style="margin-top:4px" @update:value="(v) => azScope(c, v)"><n-checkbox v-for="n in scopeNames" :key="n[0]" :value="n[0]" :label="n[1]" style="margin-right:10px" /></n-checkbox-group></span>
        <n-button size="small" quaternary @click="azSet('remove', c.pub, '已移除')">移除</n-button></div>
      <p class="err" :class="{ 'ok-msg': azMsg.ok }">{{ azMsg.text }}</p>
    </n-card>

    <n-card title="外观">
      <n-radio-group :value="themeState.mode" class="radios" @update:value="setTheme">
        <n-radio value="dark"><b>深色</b></n-radio>
        <n-radio value="light"><b>浅色</b></n-radio>
        <n-radio value="system"><b>跟随系统</b></n-radio>
      </n-radio-group>
    </n-card>

    <n-card>
      <template #header>插件</template>
      <template #header-extra><n-button text size="small" @click="loadPlugins">刷新</n-button></template>
      <div class="muted">按需安装的附加功能。装了对应的插件，隧道卡片上的“打开”就会在 SuperDesk 自己的窗口里打开，而不是调用系统里的其他程序。</div>
      <div style="margin-top:6px">
        <div v-if="!st.plugins.length" class="muted">服务器上还没有可用的插件。</div>
        <div v-for="p in st.plugins" :key="p.id" class="perm" style="align-items:center">
          <span class="badge" :class="p.installed ? 'ok' : 'skip'">{{ p.installed ? '✓' : '+' }}</span>
          <span class="grow"><b>{{ p.name }}  {{ p.version }}</b><small>{{ (p.desc || '') + (p.size ? `（约 ${(p.size / 1048576).toFixed(1)} MB）` : '') }}</small></span>
          <n-tag size="small" round :bordered="false" :type="p.installed && !p.outdated ? 'success' : p.installed ? 'warning' : 'default'">{{ p.installed ? (p.outdated ? '已安装 ' + p.installed + '，有新版' : '已安装') : p.available ? '未安装' : '不支持本机系统' }}</n-tag>
          <n-button v-if="p.available && (!p.installed || p.outdated)" size="small" type="primary" :loading="plBusy[p.id] === '正在下载…'" :disabled="!!plBusy[p.id]" @click="plAct(p, 'plugin_install', '正在下载…')">{{ plBusy[p.id] === '正在下载…' ? '正在下载…' : p.installed ? '更新' : '安装' }}</n-button>
          <n-button v-if="p.installed" size="small" :loading="plBusy[p.id] === '正在卸载…'" :disabled="!!plBusy[p.id]" @click="plAct(p, 'plugin_remove', '正在卸载…')">{{ plBusy[p.id] === '正在卸载…' ? '正在卸载…' : '卸载' }}</n-button>
        </div>
      </div>
      <p class="err">{{ plMsg }}</p>
    </n-card>

    <n-card v-if="loggedIn" title="修改我的登录密码">
      <div class="fl"><span>原密码</span><n-input v-model:value="pwOld" type="password" show-password-on="click" :input-props="{ autocomplete: 'current-password' }" /></div>
      <div class="fl"><span>新密码（至少 8 位）</span><n-input v-model:value="pwNew" type="password" show-password-on="click" :input-props="{ autocomplete: 'new-password' }" /></div>
      <p class="err" :class="{ 'ok-msg': pwMsg.ok }">{{ pwMsg.text }}</p>
      <n-button type="primary" :loading="busy === 'pw'" @click="pwSave">修改密码</n-button>
    </n-card>
    <div class="muted">远控窗口有问题时，可以<n-button text type="primary" size="small" :loading="busy === 'br'" @click="openBrowser">在系统浏览器里打开控制台</n-button>。</div>
  </section>
</template>

<style scoped>
.sw{display:flex;align-items:center;gap:12px;padding:9px 0;border-bottom:1px solid var(--line)}
.sw:last-of-type{border-bottom:0}
.sw b{font-weight:600}
.pv-img{display:block;width:100%;max-width:420px;aspect-ratio:16/9;margin:4px 0 6px;border-radius:8px;border:1px solid var(--line)}
.sw small{display:block;color:var(--muted,#8b929c);font-size:12px;margin-top:1px}
.fl{display:flex;flex-direction:column;gap:4px;margin-top:10px;font-size:12.5px;color:var(--muted)}
.fl:first-child{margin-top:0}
.radios{display:flex;flex-direction:column;gap:10px;margin-top:12px}
.radios small{display:block;color:var(--muted);font-size:12px;line-height:1.4}
.risk{margin:6px 0 8px;padding-left:18px}
.risk li{margin-bottom:5px}
.lan{user-select:all;-webkit-user-select:all;word-break:break-all;font:12.5px var(--mono);background:var(--card2);padding:7px 10px;border-radius:7px}
</style>
