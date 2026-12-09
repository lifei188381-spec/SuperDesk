<script setup>
// 账号页的“档位与流量”：当前档位和限额、本月中继用量、最近 30 天每天的中继流量、正在走的中继，
// 档位对比和兑换码（演示站不接支付：“升级”就是输兑换码或找管理员）
import { ref, computed, watch, onMounted, onBeforeUnmount } from 'vue';
import { NInput, NButton } from 'naive-ui';
import { fmtTime } from '@/common/fmt';
import { st, call } from './sig';
import { message, errText } from './ui';
import SvgIcon from './SvgIcon.vue';
import UsageBars from './UsageBars.vue';
import { fmtGB, fmtRate, fmtKbps, fmtLimit } from './planFmt';

const me = ref(null), code = ref(''), busy = ref(false), err = ref('');
async function load() {
  try { me.value = await call({ type: 'usage-mine', days: 30 }); err.value = ''; }
  catch (e) { err.value = errText(e); }
}
let timer = 0;
onMounted(() => { load(); timer = setInterval(() => { if (!document.hidden) load(); }, 10000); });
onBeforeUnmount(() => clearInterval(timer));

const plansList = ref([]), LIM = ref({});
async function loadPlans() { try { const r = await call({ type: 'plan-info' }); plansList.value = r.plans; LIM.value = r.limitsDef; } catch (e) {} }
onMounted(loadPlans);
// 页面先于服务器连接打开（刚登录、刷新）：连上时再取一次
watch(() => st.online, (on) => { if (on) { load(); loadPlans(); } });

const gb = computed(() => me.value && me.value.limits.relayGBMonth);
const pct = computed(() => (me.value && gb.value ? Math.min(100, (me.value.usage.relay / (gb.value * 1e9)) * 100) : 0));
const liveRate = computed(() => ((me.value && me.value.live) || []).reduce((a, x) => a + x.rate, 0));
// 档位卡片里列的几项
const SHOW = ['relayKbps', 'relayGBMonth', 'relaySessions', 'devices', 'meshDevices', 'meshSubnets', 'viewers', 'idlePauseMin'];
const short = { relayKbps: '中继带宽', relayGBMonth: '每月中继', relaySessions: '同时走中继', devices: '名下设备', meshDevices: '组网设备', meshSubnets: '开放网段', viewers: '同一设备同时连', idlePauseMin: '无操作暂停画面' };

async function redeem() {
  if (!code.value.trim() || busy.value) return;
  busy.value = true;
  try {
    const r = await call({ type: 'redeem', code: code.value.trim() });
    message.success(`已开通：${r.planName}${r.planUntil ? '，到 ' + fmtTime(r.planUntil) : ''}`);
    code.value = '';
    await load();
  } catch (e) { message.error(errText(e)); }
  busy.value = false;
}
const upgrade = () => message.info('这是演示站，不收费：输入管理员给的兑换码即可开通，或者联系管理员直接设置', { duration: 6000 });
</script>

<template>
  <section class="panel">
    <div class="panel-h"><svg-icon name="link" :size="18" /><h2>档位与流量</h2></div>
    <p v-if="err" class="muted">{{ err }}</p>
    <template v-if="me">
      <div class="cur">
        <div class="cur-b">
          <b>{{ me.exempt ? '管理员（不受档位限制）' : me.planName }}</b>
          <span v-if="me.planUntil">到 {{ fmtTime(me.planUntil) }}，之后回到默认档</span>
          <span v-else-if="!me.exempt">长期有效</span>
        </div>
        <n-button size="small" @click="upgrade">升级</n-button>
      </div>
      <p class="lead">直连（点对点）不经过服务器，不限速、不限量、不计流量。下面的额度只管打不通时走这台服务器中继的流量，而且只算主动发起远控的一方：被控的设备不用额度。</p>
      <div class="meter">
        <div class="meter-t"><span>本月中继</span><b>{{ fmtGB(me.usage.relay) }}{{ gb != null ? ' / ' + gb + ' GB' : '（不限量）' }}</b></div>
        <div v-if="gb != null" class="bar" role="progressbar" :aria-valuenow="Math.round(pct)" aria-valuemin="0" aria-valuemax="100"><i :style="{ width: pct + '%' }" :class="{ over: me.relayOver }"></i></div>
        <p class="muted" style="margin:6px 0 0">
          现在的中继带宽：{{ fmtKbps(me.relayKbps) }}<template v-if="me.relayOver">（本月额度已用完，已降速；直连不受影响）</template>
          <template v-if="me.live.length"> · 正在走中继 {{ me.live.filter((x) => x.active).length }} 条，{{ fmtRate(liveRate) }}</template>
        </p>
      </div>
      <h4>最近 30 天每天的中继流量</h4>
      <usage-bars :daily="me.daily" :height="96" />

      <h4>档位</h4>
      <div class="cards">
        <div v-for="p in plansList" :key="p.id" class="card" :class="{ on: !me.exempt && p.id === me.plan }">
          <div class="card-h"><b>{{ p.name }}</b><span v-if="!me.exempt && p.id === me.plan" class="tag">当前</span></div>
          <div class="price">{{ p.price || '—' }}</div>
          <div v-if="p.note" class="note">{{ p.note }}</div>
          <ul>
            <li v-for="k in SHOW" :key="k"><span>{{ short[k] }}</span><b>{{ fmtLimit(k, p.limits[k]) }}</b></li>
          </ul>
        </div>
      </div>
      <div class="rd">
        <n-input v-model:value="code" :maxlength="40" placeholder="输入兑换码开通档位" :input-props="{ spellcheck: false }" @keydown.enter="redeem" />
        <n-button :loading="busy" :disabled="!st.online || !code.trim()" @click="redeem">兑换</n-button>
      </div>
    </template>
  </section>
</template>

<style scoped>
.cur{display:flex;align-items:center;gap:12px;flex-wrap:wrap;margin-bottom:10px}
.cur-b{flex:1 1 200px;display:flex;flex-direction:column;gap:2px}
.cur-b b{font-size:17px;font-weight:650}
.cur-b span{font-size:12.5px;color:var(--muted)}
.meter-t{display:flex;justify-content:space-between;gap:10px;font-size:13px}
.meter-t span{color:var(--muted)}
.meter-t b{font-variant-numeric:tabular-nums;font-weight:600}
.bar{height:8px;border-radius:4px;background:var(--card2);border:1px solid var(--line);margin-top:6px;overflow:hidden}
.bar i{display:block;height:100%;background:var(--gold);border-radius:4px}
.bar i.over{background:var(--warn)}
h4{margin:18px 0 8px;font-size:13px;font-weight:600}
.cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(180px,1fr));gap:10px}
.card{border:1px solid var(--line);border-radius:10px;padding:12px;background:var(--card2);min-width:0}
.card.on{border-color:var(--gold);box-shadow:0 0 0 1px var(--gold) inset}
.card-h{display:flex;align-items:center;gap:8px}
.card-h b{font-size:14.5px}
.tag{font-size:11px;padding:1px 6px;border-radius:4px;background:var(--gold);color:#1a1408}
.price{margin-top:4px;font-size:13px;color:var(--gold)}
.note{margin-top:2px;font-size:12px;color:var(--muted)}
.card ul{list-style:none;margin:10px 0 0;padding:0;display:flex;flex-direction:column;gap:4px;font-size:12px}
.card li{display:flex;justify-content:space-between;gap:8px}
.card li span{color:var(--muted)}
.card li b{font-weight:500;text-align:right}
.rd{display:flex;gap:8px;flex-wrap:wrap;margin-top:14px}
.rd .n-input{flex:1 1 220px;min-width:0}
</style>
