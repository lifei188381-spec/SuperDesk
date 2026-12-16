<script setup>
// 设备页：设备码直连 + 搜索 / 筛选 + 设备卡片。
// 列的是这个账号能看到的全部设备（同账号的、设备簿里记着的别人的设备、管理员能看到的其余设备），在线离线都列。
// 备注名、分组来自跟着账号走的设备簿（在客户端里维护，这里只读）；收藏在这里和客户端里都能改。
import { ref, computed, h, onMounted, onBeforeUnmount } from 'vue';
import { NInput, NButton, NSpin, NRadioGroup, NRadio } from 'naive-ui';
import { st, devices, isAdmin, SELF_ID, openRemote, call, toggleFav, api } from './sig';
import { message, dialog, errText, copyText } from './ui';
import { fmtCode, digits, lsGet, lsSet } from '@/common/fmt';
import DeviceCard from './DeviceCard.vue';
import SvgIcon from './SvgIcon.vue';

const DOWNLOAD = api('download');

// ---------- 设备码直连 ----------
const codeId = ref(''), codePass = ref(''), codeBusy = ref(false);
const onId = (v) => { codeId.value = digits(v).slice(0, 9).replace(/(\d{3})(?=\d)/g, '$1 '); };
async function goCode(view) {
  const id = digits(codeId.value);
  if (id.length !== 9) return message.warning('设备码是 9 位数字');
  if (id === SELF_ID) return message.warning('这是本机的设备码，不能连接自己');
  if (codeBusy.value) return;
  const pass = codePass.value.trim();
  // 列表里已经有这台：和点卡片一样处理（用备注名）
  const known = devices.value.find((d) => d.id === id);
  if (known && !pass) return connect(known, 'office', !!view);
  let d = known || { id, name: '', title: fmtCode(id), mine: false, admin: false };
  // 先问服务器一声：在不在线、叫什么、要不要密码。问不到（信令没连上）就直接去连，由远控舞台报错
  if (!known && st.online) {
    codeBusy.value = true;
    try {
      const p = await call({ type: 'device-peek', device: id }, { timeout: 8000 });
      if (p && typeof p === 'object') {
        d = { ...d, name: p.name || '', title: p.name || fmtCode(id), platform: p.platform || '', mine: !!p.mine };
        if (p.guestOk === false || p.gp === false) { codeBusy.value = false; return message.warning('对方的客户端版本太旧，请让对方先升级'); }
      }
    } catch (e) { codeBusy.value = false; return message.warning(errText(e)); }
    codeBusy.value = false;
  }
  if (!pass) return askPass(d, 'office', !!view);
  codePass.value = '';
  openRemote(d, 'office', pass, !!view);
}

// ---------- 搜索 / 筛选 / 排序 ----------
// 添加设备：不带界面的设备（Linux 服务器版等）用 superdesk --claim 或本机管理页生成认领码，在这里输入就登记到自己名下
const claimOpen = ref(false), claimCode = ref(''), claimBusy = ref(false);
async function claim() {
  if (claimBusy.value || !claimCode.value.trim()) return;
  claimBusy.value = true;
  try {
    const r = await call({ type: 'device-claim', code: claimCode.value.trim() });
    message.success(`已添加：${(r && (r.name || r.device)) || '设备'}`);
    claimCode.value = ''; claimOpen.value = false;
  } catch (e) { message.error(errText(e)); }
  claimBusy.value = false;
}
const kw = ref('');
const saved = lsGet('sd_console_filter', {}) || {};
const fState = ref(['all', 'on', 'off'].includes(saved.s) ? saved.s : 'all');
const fOwner = ref(['all', 'mine', 'other'].includes(saved.o) ? saved.o : 'all');
const setState = (v) => { fState.value = v; lsSet('sd_console_filter', { s: fState.value, o: fOwner.value }); };
const setOwner = (v) => { fOwner.value = v; lsSet('sd_console_filter', { s: fState.value, o: fOwner.value }); };
const all = computed(() => devices.value);
const hasOther = computed(() => all.value.some((d) => !d.mine));
const owner = computed(() => (hasOther.value ? fOwner.value : 'all'));
const byOwner = computed(() => all.value.filter((d) => owner.value === 'all' || (owner.value === 'mine') === d.mine));
const nOn = computed(() => byOwner.value.filter((d) => d.online).length);
const list = computed(() => {
  const q = kw.value.trim().toLowerCase(), qd = digits(q);
  return byOwner.value
    .filter((d) => fState.value === 'all' || (fState.value === 'on') === d.online)
    .filter((d) => !q || [d.title, d.name, d.remark, d.tag].some((v) => String(v || '').toLowerCase().includes(q)) || (qd.length >= 2 && d.id.includes(qd)))
    // 收藏的在前，然后在线的，然后最近连过的；本机不能连，排在同一档的最后
    .sort((a, b) => (b.fav - a.fav) || (b.online - a.online) || (a.self - b.self) || ((b.last || 0) - (a.last || 0)) || a.title.localeCompare(b.title, 'zh-CN'));
});
const STATES = computed(() => [['all', '全部', byOwner.value.length], ['on', '在线', nOn.value], ['off', '离线', byOwner.value.length - nOn.value]]);
const OWNERS = computed(() => [['all', '全部'], ['mine', '我的'], ['other', isAdmin.value ? '别人的 / 其余' : '别人的']]);
const summary = computed(() => (st.loaded ? `${all.value.filter((d) => d.online).length} 台在线，共 ${all.value.length} 台` : '正在读取设备列表…'));

// “几分钟前”要跟着时间走：每分钟拨一下
const tick = ref(0);
let timer = 0;
onMounted(() => { timer = setInterval(() => { tick.value++; }, 60000); });
onBeforeUnmount(() => clearInterval(timer));

// ---------- 连接 ----------
// 谁的设备都要报上验证码或固定密码（自己账号的、管理员也一样）。网页端不记密码：多半是在别人的电脑上临时用，每次都问
function connect(d, mode, view) {
  if (d.self) return;
  askPass(d, mode, view);
}
function askPass(d, mode, view) {
  const v = ref('');
  let dd = null;
  const go = () => {
    const p = v.value.trim();
    if (!p) { message.warning('请输入验证码或固定密码'); return false; }
    if (dd) dd.destroy();
    openRemote(d, mode, p, view);
    return true;
  };
  const askPeer = () => {
    if (dd) dd.destroy();
    openRemote(d, mode, '', view, true);
  };
  dd = dialog.create({
    title: `连接“${d.title || d.name || fmtCode(d.id)}”`, showIcon: false, positiveText: view ? '观看' : '连接', negativeText: '取消',
    content: () => h('div', { class: 'ask' }, [
      h('p', '请输入那台设备 SuperDesk 首页上显示的验证码，或它设置的固定密码（同账号的设备也要输）。网页端不记密码，密码只在浏览器和那台设备之间核对，不经过服务器。'),
      h(NInput, {
        value: v.value, 'onUpdate:value': (x) => { v.value = x; }, autofocus: true, type: 'password', showPasswordOn: 'click', placeholder: '验证码或固定密码',
        inputProps: { autocomplete: 'off', autocapitalize: 'off', spellcheck: false }, onKeydown: (e) => { if (e.key === 'Enter') go(); },
      }),
      // 不知道密码：进远控页向对方发请求，由坐在那台设备前的人点“接受”
      h('p', { class: 'ask-peer' }, [h(NButton, { text: true, type: 'primary', onClick: askPeer }, { default: () => '不知道密码？请对方同意' })]),
    ]),
    onPositiveClick: go,
  });
}

// ---------- 会议室（会议大屏，docs/meeting-room.md） ----------
// 开着会议室模式的设备报到后自动成为会议室；这里改名字、谁能预约，或者不再当会议室用
function roomEdit(d) {
  const name = ref(d.room.name || ''), bookable = ref(d.room.bookable === 'all' ? 'all' : 'owners');
  const dd = dialog.create({
    title: '会议室设置', showIcon: false, positiveText: '保存', negativeText: '不再当会议室用',
    content: () => h('div', { class: 'ask' }, [
      h('p', '会议室名显示在大屏上，预约会议时也按这个名字选。'),
      h(NInput, { value: name.value, 'onUpdate:value': (x) => { name.value = x; }, maxlength: 40, placeholder: '会议室名' }),
      h('p', { style: 'margin-top:12px' }, '谁能把会议预约到这间会议室：'),
      h(NRadioGroup, { value: bookable.value, 'onUpdate:value': (x) => { bookable.value = x; } }, () => [
        h(NRadio, { value: 'owners' }, () => '只有设备的主人和管理员'),
        h(NRadio, { value: 'all' }, () => '所有账号'),
      ]),
    ]),
    onPositiveClick: async () => {
      try { await call({ type: 'room-set', device: d.id, name: name.value.trim(), bookable: bookable.value }); message.success('已保存'); } catch (e) { message.error(errText(e)); return false; }
      return true;
    },
    onNegativeClick: () => {
      dd.destroy();
      dialog.warning({
        title: '不再当会议室用？', content: '这台设备从会议室列表里去掉，已经预约到这里的会议不再显示会议室。大屏上的会议室模式要在那台电脑上关掉，不然它下次报到又会出现。',
        positiveText: '去掉', negativeText: '取消',
        onPositiveClick: async () => { try { await call({ type: 'room-off', device: d.id }); message.success('已去掉'); } catch (e) { message.error(errText(e)); } },
      });
      return false;
    },
  });
}

// ---------- 远程开机 ----------
// 由手动绑定（测试通过）的代发设备发开机信号。绑定在客户端里做，网页端只管点“开机”
const waking = ref({});
async function wake(d) {
  if (waking.value[d.id]) return;
  waking.value = { ...waking.value, [d.id]: true };
  try {
    const r = await call({ type: 'wake', device: d.id });
    const relays = r && Array.isArray(r.relays) ? r.relays.join('、') : d.wolRelay || '代发设备';
    message.success(`已经让“${relays}”发出开机信号，稍等一两分钟看设备是否上线`, { duration: 6000 });
  } catch (e) { message.error('开机失败：' + errText(e)); }
  setTimeout(() => { waking.value = { ...waking.value, [d.id]: false }; }, 5000);
}
</script>

<template>
  <div class="page">
    <header class="ph">
      <div class="ph-t">
        <h1>设备</h1>
        <p>{{ summary }}</p>
      </div>
      <div class="ph-a">
        <button class="icon-btn" type="button" @click="claimOpen = !claimOpen"><svg-icon name="plus" :size="15" />添加设备</button>
        <a v-if="st.meet" class="icon-btn" href="meet.html" target="_blank" rel="noopener" style="text-decoration:none"><svg-icon name="meet" :size="15" />会议</a>
        <a class="icon-btn" :href="DOWNLOAD" style="text-decoration:none"><svg-icon name="download" :size="15" />下载客户端</a>
      </div>
    </header>

    <!-- 凭认领码添加设备 -->
    <form v-if="claimOpen" class="quick" @submit.prevent="claim">
      <div class="quick-t">
        <span class="quick-ic"><svg-icon name="plus" :size="19" /></span>
        <div><b>添加设备</b><span>带界面的客户端登录账号就自动添加；Linux 服务器版运行 superdesk --claim（或在本机管理页）生成认领码</span></div>
      </div>
      <n-input v-model:value="claimCode" placeholder="认领码，例如 ABCD-EFGH" :maxlength="12" class="q-id" :input-props="{ autocomplete: 'off', autocapitalize: 'characters', spellcheck: false, 'aria-label': '认领码' }" />
      <div class="q-btns">
        <n-button type="primary" attr-type="submit" :loading="claimBusy" :disabled="!claimCode.trim()">添加</n-button>
      </div>
    </form>

    <!-- 设备码直连 -->
    <form class="quick" @submit.prevent="goCode(false)">
      <div class="quick-t">
        <span class="quick-ic"><svg-icon name="link" :size="19" /></span>
        <div><b>设备码直连</b><span>对方客户端首页上的 9 位数字</span></div>
      </div>
      <n-input :value="codeId" placeholder="000 000 000" :maxlength="11" class="q-id" :input-props="{ inputmode: 'numeric', autocomplete: 'off', 'aria-label': '设备码' }" @update:value="onId" />
      <n-input v-model:value="codePass" type="password" show-password-on="click" placeholder="验证码或访问密码（自己的设备不用填）" class="q-pass" :input-props="{ autocomplete: 'off', autocapitalize: 'off', spellcheck: false, 'aria-label': '验证码或访问密码' }" />
      <div class="q-btns">
        <n-button type="primary" attr-type="submit" :loading="codeBusy">连接</n-button>
        <n-button :disabled="codeBusy" title="只看画面，不发送键盘鼠标" @click="goCode(true)"><template #icon><svg-icon name="eye" :size="16" /></template>观看</n-button>
      </div>
    </form>

    <!-- 搜索与筛选 -->
    <div v-if="all.length" class="tools">
      <n-input v-model:value="kw" clearable placeholder="搜索名字、备注或设备码" class="t-kw" :input-props="{ spellcheck: false, autocapitalize: 'off', 'aria-label': '搜索设备' }">
        <template #prefix><svg-icon name="search" :size="16" /></template>
      </n-input>
      <div class="seg" role="group" aria-label="按状态筛选">
        <button v-for="s in STATES" :key="s[0]" type="button" :class="{ on: fState === s[0] }" :aria-pressed="fState === s[0]" @click="setState(s[0])">{{ s[1] }}<i class="num">{{ s[2] }}</i></button>
      </div>
      <div v-if="hasOther" class="seg" role="group" aria-label="按归属筛选">
        <button v-for="o in OWNERS" :key="o[0]" type="button" :class="{ on: owner === o[0] }" :aria-pressed="owner === o[0]" @click="setOwner(o[0])">{{ o[1] }}</button>
      </div>
    </div>

    <div v-if="!st.loaded" class="empty"><n-spin size="medium" /><p>{{ st.online ? '正在读取设备列表…' : '正在连接服务器…' }}</p></div>

    <!-- 一台设备都没有：引导去装客户端 -->
    <div v-else-if="!all.length" class="empty">
      <div class="empty-ic"><svg-icon name="devices" :size="30" /></div>
      <h3>还没有设备</h3>
      <p>在要被控制的电脑上装好 SuperDesk 客户端，登录现在这个账号，它就会出现在这里。<br>也可以直接在上面输入别人给你的设备码和验证码。</p>
      <div class="empty-a">
        <n-button type="primary" tag="a" :href="DOWNLOAD"><template #icon><svg-icon name="download" :size="16" /></template>去下载客户端</n-button>
      </div>
    </div>

    <div v-else-if="!list.length" class="empty">
      <div class="empty-ic"><svg-icon name="search" :size="28" /></div>
      <h3>没有符合条件的设备</h3>
      <p>{{ kw ? '换个关键字，或者' : '' }}把筛选条件放宽一些。</p>
      <div class="empty-a"><n-button @click="kw = ''; setState('all'); setOwner('all')">清除搜索和筛选</n-button></div>
    </div>

    <div v-else class="grid">
      <device-card v-for="d in list" :key="d.id" :d="d" :waking="!!waking[d.id]" :tick="tick"
        @connect="(mode, view) => connect(d, mode, view)" @wake="wake(d)" @fav="toggleFav(d)"
        @copy="copyText(d.id, '设备码已复制')" @pass="askPass(d, 'office', false)" @room="roomEdit(d)" />
    </div>

  </div>
</template>

<style scoped>
.quick{display:flex;align-items:center;flex-wrap:wrap;gap:12px 14px;padding:14px 18px;margin-bottom:18px;border-radius:var(--r);border:1px solid var(--line);
  background:radial-gradient(520px 160px at 0% 0%,var(--brand-soft),transparent 70%),var(--card)}
.quick-t{display:flex;align-items:center;gap:12px;flex:0 0 auto;min-width:0;margin-right:4px}
.quick-ic{width:38px;height:38px;border-radius:11px;flex:none;display:flex;align-items:center;justify-content:center;background:var(--brand-soft);color:var(--brand-fg);border:1px solid var(--brand-line)}
.quick-t b{display:block;font-size:14.5px;font-weight:600;line-height:1.35}
.quick-t span{display:block;font-size:12px;color:var(--muted)}
/* 上面那条会把图标的方框也变成 block，图标就掉到左上角了：单独给回居中 */
.quick-t .quick-ic{display:flex;font-size:0;color:var(--brand-fg)}
.q-id{flex:1 1 150px;max-width:190px}
.q-id :deep(input){font-family:var(--mono);font-size:15px;letter-spacing:1.5px}
.q-pass{flex:2 1 200px;min-width:0}
.q-btns{display:flex;gap:8px;flex:none}
.tools{display:flex;align-items:center;flex-wrap:wrap;gap:10px 12px;margin-bottom:18px}
.t-kw{flex:1 1 220px;max-width:340px}
.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(270px,1fr));gap:16px}
@media (max-width:899px){
  .quick{padding:14px}
  .quick-t{flex:1 1 100%}
  .q-id{max-width:none;flex:1 1 100%}
  .q-pass{flex:1 1 100%}
  .q-btns{flex:1 1 100%}
  .q-btns > *{flex:1}
  .t-kw{max-width:none;flex:1 1 100%}
  .grid{grid-template-columns:repeat(auto-fill,minmax(240px,1fr));gap:12px}
}
</style>

<style>
/* 访问密码对话框的内容是用 h() 画进对话框里的，不在这个组件的作用域里 */
.ask{display:flex;flex-direction:column;gap:12px}
.ask p{margin:0;color:var(--muted);font-size:13px;line-height:1.7}
</style>
