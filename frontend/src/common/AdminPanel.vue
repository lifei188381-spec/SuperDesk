<script setup>
// 管理员面板：账号、邀请码、设备归属、操作记录。原生端和网页控制台共用，差别只在 call（怎么把请求发给服务器）
import { ref, h, onMounted } from 'vue';
import { NCard, NButton, NInput, NInputNumber, NSelect, NDataTable, NCheckbox, NTag, NSpace, NPopconfirm } from 'naive-ui';
import { fmtCode, fmtTime } from './fmt';

const props = defineProps({ call: { type: Function, required: true } });
const ACTION = { login: '登录', register: '注册', connect: '远程控制', tunnel: '端口隧道', ssh: 'SSH 网关', 'user-add': '添加账号', 'user-update': '修改账号', 'user-del': '删除账号', 'device-assign': '设备归属', 'device-forget': '移除设备', 'device-bind': '设备登录账号', 'device-unbind': '设备退出账号', 'invite-add': '生成邀请码', 'invite-del': '删除邀请码', 'password-change': '修改密码', wake: '远程开机', 'wol-bind': '绑定开机代发设备', 'wol-unbind': '解绑开机代发设备', 'wol-test-fail': '开机代发测试失败', 'term-open': '打开远程终端', 'term-close': '关闭远程终端', 'term-denied': '远程终端被拒', 'privacy-on': '开启隐私屏', 'privacy-off': '关闭隐私屏', 'privacy-denied': '隐私屏被拒', ask: '对方同意连接' };

const users = ref([]), devices = ref([]), log = ref([]), invites = ref([]);
const msg = ref(''), ok = ref(false), loading = ref(false);
const adName = ref(''), adPw = ref(''), adRole = ref('user');
const ivNote = ref(''), ivMax = ref(1), ivDays = ref(7);

async function load() {
  loading.value = true;
  try {
    const [u, d, l, i] = await Promise.all([props.call({ type: 'users-list' }), props.call({ type: 'devices-all' }), props.call({ type: 'audit-get' }), props.call({ type: 'invite-list' }).catch(() => [])]);
    users.value = u; devices.value = d.sort((a, b) => b.online - a.online || a.name.localeCompare(b.name)); log.value = l.slice(0, 60); invites.value = i;
  } catch (e) { msg.value = String(e); ok.value = false; }
  loading.value = false;
}
async function run(fn) {
  msg.value = ''; ok.value = false;
  try { await fn(); } catch (e) { msg.value = String(e && e.message ? e.message : e); ok.value = false; }
  load();
}
const say = (t) => { msg.value = t; ok.value = true; };

const btn = (label, fn, extra = {}) => h(NButton, { size: 'tiny', onClick: () => run(fn), ...extra }, () => label);
const confirmBtn = (label, tip, fn) => h(NPopconfirm, { onPositiveClick: () => run(fn) }, { trigger: () => h(NButton, { size: 'tiny', type: 'error', ghost: true }, () => label), default: () => tip });
const userCols = [
  { title: '账号', key: 'name' },
  { title: '角色', key: 'role', render: (u) => (u.role === 'admin' ? '管理员' : '普通用户') },
  { title: '状态', key: 'disabled', render: (u) => h(NTag, { size: 'small', bordered: false, type: u.disabled ? 'warning' : 'success' }, () => (u.disabled ? '已停用' : '正常')) },
  { title: '操作', key: 'ops', render: (u) => h(NSpace, { size: 6 }, () => [
    btn('重置密码', async () => { const pw = adPw.value; if (pw.length < 8) throw '先在下面“初始密码”一栏填好新密码（至少 8 位），再点重置'; await props.call({ type: 'user-update', id: u.id, password: pw }); adPw.value = ''; say(`${u.name} 的密码已重置`); }),
    btn(u.role === 'admin' ? '降为普通用户' : '升为管理员', () => props.call({ type: 'user-update', id: u.id, role: u.role === 'admin' ? 'user' : 'admin' })),
    btn(u.disabled ? '启用' : '停用', () => props.call({ type: 'user-update', id: u.id, disabled: !u.disabled })),
    confirmBtn('删除', `删除账号 ${u.name}？`, () => props.call({ type: 'user-del', id: u.id })),
  ]) },
];
const inviteCols = [
  { title: '邀请码', key: 'code', render: (v) => { const dead = (v.max && v.used >= v.max) || (v.expires && v.expires < Date.now()); return h('span', [h('code', { class: 'sel-text' }, v.code), dead ? h(NTag, { size: 'tiny', bordered: false, style: 'margin-left:6px' }, () => '已失效') : null]); } },
  { title: '备注', key: 'note', render: (v) => v.note || '—' },
  { title: '已用 / 次数', key: 'used', render: (v) => `${v.used || 0} / ${v.max}` },
  { title: '到期', key: 'expires', render: (v) => (v.expires ? fmtTime(v.expires) : '不限') },
  { title: '用它注册的账号', key: 'users', render: (v) => (v.users || []).join('、') || '—' },
  { title: '', key: 'ops', render: (v) => btn('删除', () => props.call({ type: 'invite-del', code: v.code })) },
];
const deviceCols = [
  { title: '设备', key: 'name', render: (d) => d.name || '未命名' },
  { title: '设备码', key: 'id', render: (d) => h('span', { class: 'mono sel-text' }, fmtCode(d.id)) },
  { title: '版本', key: 'version', render: (d) => d.version || '—' },
  { title: '状态', key: 'online', render: (d) => (d.online ? '在线' : '离线 · ' + fmtTime(d.last)) },
  { title: '归到谁的名下', key: 'owners', render: (d) => h(NSpace, { size: [10, 2] }, () => users.value.map((u) => h(NCheckbox, {
    checked: d.owners.includes(u.id),
    'onUpdate:checked': (c) => run(() => props.call({ type: 'device-assign', device: d.id, owners: c ? [...d.owners, u.id] : d.owners.filter((x) => x !== u.id) })),
  }, () => u.name))) },
  { title: '', key: 'ops', render: (d) => (d.online ? null : btn('移除', () => props.call({ type: 'device-forget', device: d.id }), { title: '从服务器上删掉这台设备的登记' })) },
];
const auditCols = [
  { title: '时间', key: 'ts', width: 120, render: (e) => fmtTime(e.ts) },
  { title: '账号', key: 'user', width: 110 },
  { title: '操作', key: 'action', width: 110, render: (e) => ACTION[e.action] || e.action },
  { title: '对象', key: 'detail' },
  { title: '来源', key: 'ip', width: 140 },
];
const add = () => run(async () => { await props.call({ type: 'user-add', name: adName.value, password: adPw.value, role: adRole.value }); adName.value = adPw.value = ''; });
const addInvite = () => run(async () => { const v = await props.call({ type: 'invite-add', note: ivNote.value, max: Number(ivMax.value), days: Number(ivDays.value) }); ivNote.value = ''; say('邀请码已生成：' + v.code); });
onMounted(load);
defineExpose({ load });
</script>

<template>
  <div class="adm">
    <p v-if="msg" class="amsg" :class="{ ok }">{{ msg }}</p>
    <n-card title="账号" size="small">
      <n-data-table :columns="userCols" :data="users" :row-key="(r) => r.id" size="small" :bordered="false" />
      <div class="frm">
        <label class="grow">账号名<n-input v-model:value="adName" :maxlength="30" :input-props="{ spellcheck: false }" /></label>
        <label class="grow">初始密码（至少 8 位）<n-input v-model:value="adPw" type="password" show-password-on="click" :input-props="{ autocomplete: 'new-password' }" /></label>
        <label style="width:120px">角色<n-select v-model:value="adRole" :options="[{ label: '普通用户', value: 'user' }, { label: '管理员', value: 'admin' }]" /></label>
        <n-button type="primary" @click="add">添加</n-button>
      </div>
    </n-card>
    <n-card title="邀请码" size="small">
      <div class="muted">把邀请码发给别人，对方在登录页选“用邀请码注册”就能自己建一个普通账号。</div>
      <n-data-table :columns="inviteCols" :data="invites" :row-key="(r) => r.code" size="small" :bordered="false" style="margin-top:6px" />
      <div class="frm">
        <label class="grow">备注（给谁用的）<n-input v-model:value="ivNote" :maxlength="40" /></label>
        <label style="width:120px">可用次数<n-input-number v-model:value="ivMax" :min="1" :max="1000" /></label>
        <label style="width:140px">有效天数（0 不限）<n-input-number v-model:value="ivDays" :min="0" :max="3650" /></label>
        <n-button type="primary" @click="addInvite">生成</n-button>
      </div>
    </n-card>
    <n-card title="设备归属" size="small">
      <div class="muted">在哪个账号下登录了客户端，设备就自动归到那个账号名下。也可以在这里手动调整：勾选谁，这台设备就出现在谁的“我的设备”里，不用密码就能连。</div>
      <n-data-table :columns="deviceCols" :data="devices" :row-key="(r) => r.id" size="small" :bordered="false" style="margin-top:6px" />
    </n-card>
    <n-card title="操作记录" size="small">
      <template #header-extra><n-button size="small" :loading="loading" @click="load">刷新</n-button></template>
      <n-data-table :columns="auditCols" :data="log" size="small" :bordered="false" :max-height="420" />
    </n-card>
  </div>
</template>

<style scoped>
.adm{display:flex;flex-direction:column;gap:12px}
.frm{display:flex;align-items:flex-end;gap:8px;flex-wrap:wrap;margin-top:12px}
.frm label{display:flex;flex-direction:column;gap:4px;font-size:12.5px;color:var(--muted)}
.amsg{margin:0;padding:8px 12px;border-radius:8px;background:rgba(240,82,90,.12);color:var(--bad);font-size:13px}
.amsg.ok{background:rgba(47,179,68,.12);color:var(--ok)}
.adm :deep(td){user-select:text;-webkit-user-select:text}
</style>
