<script setup>
// 管理页的“档位与流量”（server/plans.js，演示站的档位模板，不接支付）：
// 平台流量统计和正在走中继的连接、给账号设档位、编辑档位表、兑换码
import { ref, h, computed, onMounted, onBeforeUnmount } from 'vue';
import { NCard, NButton, NInput, NInputNumber, NSelect, NDataTable, NCheckbox, NSwitch, NPopconfirm, NTag } from 'naive-ui';
import { fmtTime } from '@/common/fmt';
import { call } from './sig';
import { message, errText, copyText } from './ui';
import UsageBars from './UsageBars.vue';
import { fmtGB, fmtRate, fmtKbps, fmtLimit } from './planFmt';

const plans = ref([]), cfg = ref({ adminExempt: true }), LIM = ref({}), FEAT = ref({}), DEFAULTS = ref([]);
const plat = ref(null), usage = ref([]), redeems = ref([]);
const loading = ref(false), saving = ref(false);
const planOpts = computed(() => plans.value.map((p) => ({ label: p.name + (p.default ? '（默认）' : '') + (p.hidden ? '（隐藏）' : ''), value: p.id })));
const planName = (id) => (plans.value.find((p) => p.id === id) || {}).name || id || '默认档';

async function loadPlans() {
  const r = await call({ type: 'plans-get' });
  plans.value = JSON.parse(JSON.stringify(r.plans));
  cfg.value = r.cfg; LIM.value = r.limitsDef; FEAT.value = r.featuresDef; DEFAULTS.value = r.defaults;
}
async function loadStats() {
  const [p, u] = await Promise.all([call({ type: 'usage-platform', days: 30 }), call({ type: 'plan-usage' })]);
  plat.value = p; usage.value = u;
}
async function load() {
  loading.value = true;
  try {
    await loadPlans();
    await loadStats();
    redeems.value = await call({ type: 'redeem-list' });
  } catch (e) { message.error(errText(e)); }
  loading.value = false;
}
// 实时：页面可见时每 5 秒刷新一次流量
let timer = 0;
onMounted(() => { load(); timer = setInterval(() => { if (!document.hidden) loadStats().catch(() => {}); }, 5000); });
onBeforeUnmount(() => clearInterval(timer));

// ---------- 平台流量 ----------
const liveRate = computed(() => ((plat.value && plat.value.live) || []).reduce((a, x) => a + x.rate, 0));
const liveActive = computed(() => ((plat.value && plat.value.live) || []).filter((x) => x.active).length);
const rankCols = [
  { title: '账号', key: 'name', render: (r) => (r.uid === '-' ? h('span', { style: 'color:var(--muted)' }, r.name) : r.name) },
  { title: '档位', key: 'plan', render: (r) => { if (r.uid === '-') return '—'; const u = usage.value.find((x) => x.id === r.uid); return u ? (u.exempt ? '管理员不限' : planName(u.plan)) : planName(r.plan); } },
  { title: '本月中继', key: 'relay', render: (r) => fmtGB(r.relay) },
  { title: '占比', key: 'pct', render: (r) => (plat.value && plat.value.total ? ((r.relay / plat.value.total) * 100).toFixed(1) + '%' : '—') },
];
const liveCols = [
  { title: '算到谁', key: 'name', render: (r) => (r.skip ? h('span', { style: 'color:var(--muted)' }, '两端都走中继，另一份已计') : r.name || h('span', { style: 'color:var(--muted)' }, '未归属')) },
  { title: '凭证', key: 'tag' },
  { title: '当前速率', key: 'rate', render: (r) => (r.active ? fmtRate(r.rate) : h('span', { style: 'color:var(--muted)' }, '空闲')) },
  { title: '限速', key: 'kbps', render: (r) => fmtKbps(r.kbps) },
  { title: '累计', key: 'total', render: (r) => fmtGB(r.total) },
  { title: '限速丢弃', key: 'dropped', render: (r) => (r.dropped ? fmtGB(r.dropped) : '—') },
  { title: '开始', key: 'since', render: (r) => fmtTime(r.since) },
];

// ---------- 账号档位 ----------
const pick = ref({}); // 账号 id -> { plan, days }
const pk = (id) => (pick.value[id] = pick.value[id] || { plan: null, days: 0 });
async function assign(r) {
  const p = pk(r.id);
  try {
    await call({ type: 'plan-assign', id: r.id, plan: p.plan || '', days: p.days || 0 });
    message.success(`${r.name} → ${p.plan ? planName(p.plan) : '默认档'}`);
    delete pick.value[r.id];
    await loadStats();
  } catch (e) { message.error(errText(e)); }
}
const userCols = [
  { title: '账号', key: 'name' },
  {
    title: '当前档位', key: 'plan',
    render: (r) => h('span', null, [
      r.exempt ? h(NTag, { size: 'small', type: 'warning', bordered: false }, () => '管理员不限') : planName(r.plan),
      r.planUntil ? h('span', { style: 'color:var(--muted);margin-left:6px;font-size:12px' }, '到 ' + fmtTime(r.planUntil)) : null,
    ]),
  },
  {
    title: '本月中继', key: 'usage',
    render: (r) => {
      const gb = r.limits.relayGBMonth;
      return h('span', { style: r.relayOver ? 'color:var(--warn)' : '' }, fmtGB(r.usage.relay) + (gb != null ? ' / ' + gb + ' GB' : '') + (r.relayOver ? '（已超，' + fmtKbps(r.relayKbps) + '）' : ''));
    },
  },
  {
    title: '改成', key: 'set',
    render: (r) => h('div', { style: 'display:flex;gap:6px;align-items:center;min-width:330px' }, [
      h(NSelect, { size: 'small', style: 'width:150px', value: pk(r.id).plan, options: [{ label: '默认档', value: '' }, ...planOpts.value], placeholder: '选档位', 'onUpdate:value': (v) => (pk(r.id).plan = v) }),
      h(NInputNumber, { size: 'small', style: 'width:110px', value: pk(r.id).days, min: 0, max: 3650, placeholder: '天数', 'onUpdate:value': (v) => (pk(r.id).days = v || 0) }, { suffix: () => '天' }),
      h(NButton, { size: 'small', disabled: pk(r.id).plan == null, onClick: () => assign(r) }, () => '设置'),
    ]),
  },
];

// ---------- 档位表 ----------
const limKeys = computed(() => Object.keys(LIM.value));
function addPlan() {
  let n = plans.value.length + 1;
  while (plans.value.some((p) => p.id === 'plan' + n)) n++;
  plans.value.push({ id: 'plan' + n, name: '新档位', order: plans.value.length, default: false, hidden: false, price: '', note: '', limits: {}, features: [] });
}
function setDefault(p) { plans.value.forEach((x) => (x.default = x === p)); }
function delPlan(p) { plans.value = plans.value.filter((x) => x !== p); }
function move(p, d) {
  const a = plans.value, i = a.indexOf(p), j = i + d;
  if (j < 0 || j >= a.length) return;
  [a[i], a[j]] = [a[j], a[i]];
  a.forEach((x, k) => (x.order = k));
}
async function savePlans() {
  saving.value = true;
  try {
    plans.value.forEach((x, k) => (x.order = k));
    const r = await call({ type: 'plans-set', plans: plans.value });
    plans.value = JSON.parse(JSON.stringify(r));
    message.success('档位已保存，立刻生效');
    await loadStats();
  } catch (e) { message.error(errText(e)); }
  saving.value = false;
}
function resetPlans() { plans.value = JSON.parse(JSON.stringify(DEFAULTS.value)); message.info('已换成演示默认值，点“保存档位”后生效'); }
const setLim = (p, k, v) => { if (v == null) delete p.limits[k]; else p.limits[k] = v; };
const toggleFeat = (p, f, on) => { p.features = on ? [...new Set([...p.features, f])] : p.features.filter((x) => x !== f); };
async function setExempt(v) {
  try { cfg.value = await call({ type: 'plan-cfg', adminExempt: v }); await loadStats(); } catch (e) { message.error(errText(e)); }
}

// ---------- 兑换码 ----------
const rdPlan = ref(null), rdDays = ref(30), rdMax = ref(1), rdExp = ref(0), rdNote = ref('');
async function addRedeem() {
  try {
    const r = await call({ type: 'redeem-add', plan: rdPlan.value, days: rdDays.value, max: rdMax.value, expires: rdExp.value, note: rdNote.value });
    copyText(r.code, '兑换码已生成并复制');
    rdNote.value = '';
    redeems.value = await call({ type: 'redeem-list' });
  } catch (e) { message.error(errText(e)); }
}
async function delRedeem(code) {
  try { await call({ type: 'redeem-del', code }); redeems.value = await call({ type: 'redeem-list' }); } catch (e) { message.error(errText(e)); }
}
const redeemCols = [
  { title: '兑换码', key: 'code', render: (r) => h('button', { type: 'button', class: 'tlink mono', onClick: () => copyText(r.code, '已复制') }, r.code) },
  { title: '档位', key: 'plan', render: (r) => planName(r.plan) },
  { title: '时长', key: 'days', render: (r) => (r.days ? r.days + ' 天' : '不过期') },
  { title: '已用', key: 'used', render: (r) => `${r.used || 0} / ${r.max}` + (r.users.length ? '（' + r.users.join('、') + '）' : '') },
  { title: '有效期', key: 'expires', render: (r) => (r.expires ? fmtTime(r.expires) : '不限') },
  { title: '备注', key: 'note' },
  { title: '', key: 'op', render: (r) => h(NPopconfirm, { onPositiveClick: () => delRedeem(r.code) }, { trigger: () => h(NButton, { size: 'tiny', quaternary: true, type: 'error' }, () => '作废'), default: () => '作废这个兑换码？已经兑换的账号不受影响' }) },
];
</script>

<template>
  <div class="pa">
    <n-card title="平台流量" size="small">
      <template #header-extra><n-button size="small" :loading="loading" @click="load">刷新</n-button></template>
      <p class="pa-lead">只统计经过这台服务器内置中继的流量（直连不经过服务器，不计）。中继额度只算发起远控的一方：设备那一侧的流量按对端地址归到正在连它的控制端账号上。每 5 秒自动刷新。</p>
      <template v-if="plat">
        <div class="tiles">
          <div><span>本月中继合计</span><b>{{ fmtGB(plat.total) }}</b></div>
          <div><span>今天</span><b>{{ fmtGB(plat.today) }}</b></div>
          <div><span>正在走中继</span><b>{{ liveActive }} 条</b></div>
          <div><span>当前总速率</span><b>{{ fmtRate(liveRate) }}</b></div>
        </div>
        <p v-if="!plat.turn" class="pa-note">这台服务器没开内置中继（config.json 的 turn.enabled），没有可统计的中继流量。</p>
        <h4>最近 30 天每天的中继流量</h4>
        <usage-bars :daily="plat.daily" />
        <h4>本月按账号</h4>
        <n-data-table :columns="rankCols" :data="plat.users" :row-key="(r) => r.uid" size="small" :bordered="false" :max-height="320" />
        <h4>正在用的中继分配</h4>
        <n-data-table :columns="liveCols" :data="plat.live" size="small" :bordered="false" :max-height="320" />
      </template>
    </n-card>

    <n-card title="账号档位" size="small">
      <template #header-extra>
        <label class="sw">管理员不受档位限制<n-switch size="small" :value="cfg.adminExempt" @update:value="setExempt" /></label>
      </template>
      <p class="pa-lead">演示站不接支付：在这里直接给账号设档位，或者生成兑换码、带档位的邀请码给别人自己开通。天数填 0 表示不过期；到期后回到默认档。</p>
      <n-data-table :columns="userCols" :data="usage" :row-key="(r) => r.id" size="small" :bordered="false" />
    </n-card>

    <n-card title="档位设置" size="small">
      <template #header-extra>
        <div style="display:flex;gap:6px">
          <n-button size="small" @click="addPlan">添加档位</n-button>
          <n-popconfirm @positive-click="resetPlans"><template #trigger><n-button size="small" quaternary>恢复演示默认值</n-button></template>换成自带的免费 / 个人 / 发烧 / 团队四档？保存后才生效</n-popconfirm>
          <n-button size="small" type="primary" :loading="saving" @click="savePlans">保存档位</n-button>
        </div>
      </template>
      <p class="pa-lead">限额留空表示不限。价格和说明只是展示文案。直连永远不受档位限制；“中继”几项只管经过这台服务器中继的流量。删掉的档位，正在用它的账号回到默认档。</p>
      <div class="plans">
        <div v-for="(p, i) in plans" :key="i" class="plan" :class="{ def: p.default }">
          <div class="plan-h">
            <n-input v-model:value="p.name" size="small" :maxlength="20" placeholder="名字" style="width:120px" />
            <n-input v-model:value="p.id" size="small" :maxlength="20" placeholder="标识" style="width:100px" :input-props="{ spellcheck: false }" />
            <label class="sw"><input type="radio" :checked="p.default" @change="setDefault(p)" />默认</label>
            <n-checkbox v-model:checked="p.hidden" size="small">隐藏</n-checkbox>
            <span class="grow"></span>
            <n-button size="tiny" quaternary :disabled="i === 0" @click="move(p, -1)">↑</n-button>
            <n-button size="tiny" quaternary :disabled="i === plans.length - 1" @click="move(p, 1)">↓</n-button>
            <n-button size="tiny" quaternary type="error" :disabled="p.default" @click="delPlan(p)">删除</n-button>
          </div>
          <div class="plan-t">
            <n-input v-model:value="p.price" size="small" :maxlength="40" placeholder="价格文案，例如 ¥18/月" />
            <n-input v-model:value="p.note" size="small" :maxlength="60" placeholder="一句话说明" />
          </div>
          <div class="lims">
            <label v-for="k in limKeys" :key="k">
              <span>{{ LIM[k][0] }}</span>
              <n-input-number size="small" :value="p.limits[k] ?? null" :min="0" clearable placeholder="不限" @update:value="(v) => setLim(p, k, v)">
                <template #suffix>{{ LIM[k][1] }}</template>
              </n-input-number>
            </label>
          </div>
          <div class="feats">
            <n-checkbox v-for="(t, f) in FEAT" :key="f" size="small" :checked="p.features.includes(f)" @update:checked="(v) => toggleFeat(p, f, v)">{{ t }}</n-checkbox>
          </div>
          <div class="sum">{{ limKeys.filter((k) => k.startsWith('relay')).map((k) => fmtLimit(k, p.limits[k])).join(' · ') }}</div>
        </div>
      </div>
    </n-card>

    <n-card title="兑换码" size="small">
      <p class="pa-lead">用户在控制台“账号”页输入兑换码，就能开通对应档位。</p>
      <n-data-table :columns="redeemCols" :data="redeems" :row-key="(r) => r.code" size="small" :bordered="false" />
      <div class="frm">
        <label style="width:150px">档位<n-select v-model:value="rdPlan" :options="planOpts" placeholder="选档位" /></label>
        <label style="width:130px">开通天数（0 不过期）<n-input-number v-model:value="rdDays" :min="0" :max="3650" /></label>
        <label style="width:110px">可用次数<n-input-number v-model:value="rdMax" :min="1" :max="1000" /></label>
        <label style="width:140px">码的有效天数（0 不限）<n-input-number v-model:value="rdExp" :min="0" :max="3650" /></label>
        <label class="grow">备注<n-input v-model:value="rdNote" :maxlength="40" /></label>
        <n-button type="primary" :disabled="!rdPlan" @click="addRedeem">生成</n-button>
      </div>
    </n-card>
  </div>
</template>

<style scoped>
.pa{display:flex;flex-direction:column;gap:12px;margin-top:12px}
.pa-lead{margin:0 0 10px;color:var(--muted);font-size:12.5px;line-height:1.7}
.pa-note{margin:8px 0 0;font-size:12.5px;color:var(--warn)}
h4{margin:16px 0 8px;font-size:13px;font-weight:600}
.tiles{display:grid;grid-template-columns:repeat(auto-fit,minmax(150px,1fr));gap:10px}
.tiles div{padding:10px 12px;border-radius:8px;background:var(--card2);border:1px solid var(--line);display:flex;flex-direction:column;gap:2px}
.tiles span{font-size:12px;color:var(--muted)}
.tiles b{font-size:20px;font-weight:650;font-variant-numeric:tabular-nums}
.sw{display:inline-flex;align-items:center;gap:6px;font-size:12.5px;color:var(--muted);cursor:pointer}
.plans{display:grid;grid-template-columns:repeat(auto-fill,minmax(420px,1fr));gap:10px}
.plan{border:1px solid var(--line);border-radius:10px;padding:12px;background:var(--card2);display:flex;flex-direction:column;gap:10px;min-width:0}
.plan.def{border-color:var(--gold)}
.plan-h,.plan-t{display:flex;align-items:center;gap:6px;flex-wrap:wrap}
.plan-t .n-input{flex:1 1 160px}
.grow{flex:1}
.lims{display:grid;grid-template-columns:repeat(auto-fill,minmax(180px,1fr));gap:8px}
.lims label{display:flex;flex-direction:column;gap:3px;font-size:11.5px;color:var(--muted);min-width:0}
.feats{display:flex;flex-wrap:wrap;gap:4px 14px}
.sum{font-size:12px;color:var(--muted)}
.frm{display:flex;align-items:flex-end;gap:8px;flex-wrap:wrap;margin-top:12px}
.frm label{display:flex;flex-direction:column;gap:4px;font-size:12.5px;color:var(--muted)}
.frm .grow{flex:1 1 160px}
@media (max-width:520px){.plans{grid-template-columns:1fr}}
</style>
