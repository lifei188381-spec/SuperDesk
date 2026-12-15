<script setup>
// 组网：开关、本机的虚拟 IP、能互通的设备和每条链路的状态（直连 / 中继）。数据来自被控端写的快照（native/src/mesh.rs）
import { ref, computed, onUnmounted } from 'vue';
import { NCard, NSwitch, NButton, NTag, NInput } from 'naive-ui';
import { invoke, call, st, loggedIn } from '../store';
import MeshLinks from '@/common/MeshLinks.vue';
import { toast } from '@/common/theme';

const m = ref(null), busy = ref(false), msg = ref('');
async function load() { try { m.value = await invoke('mesh_state'); } catch {} }
load();
const timer = setInterval(load, 2000);
onUnmounted(() => clearInterval(timer));

const peers = computed(() => (m.value && m.value.peers) || []);
// 开关开了、网卡还没起来的那一小段
// 没登录账号的设备不组网（服务器在名单里带 need: 'login'）
const needLogin = computed(() => !!m.value && m.value.need === 'login');
const starting = computed(() => !!m.value && m.value.want && !m.value.on && !m.value.err && !needLogin.value);
async function toggle(on) {
  busy.value = true; msg.value = '';
  try {
    await invoke('set_host_option', { name: 'net', on });
    if (m.value) m.value.want = on;
  } catch (e) { msg.value = String(e); }
  busy.value = false;
  load();
}
// macOS：创建虚拟网卡要管理员权限，由一个只管网卡的小组件代办（native/src/mesh_mac.rs），装一次
const helperBusy = ref(false);
async function installHelper() {
  helperBusy.value = true; msg.value = '';
  try { await invoke('mesh_helper_install'); toast('组网组件已安装'); } catch (e) { if (String(e) !== '已取消') msg.value = String(e); }
  helperBusy.value = false;
  load();
}
// 开放网段（子网路由，协议 9.6）：本机把所在的内网开放给组网里的其他设备
const offerText = ref(null), offerBusy = ref(false), offerMsg = ref('');
const offerVal = computed({
  get: () => (offerText.value !== null ? offerText.value : (m.value && m.value.offerCfg) || ''),
  set: (v) => { offerText.value = v; },
});
const offerDirty = computed(() => offerText.value !== null && offerText.value !== ((m.value && m.value.offerCfg) || ''));
async function saveOffer() {
  offerBusy.value = true; offerMsg.value = '';
  try {
    const v = await invoke('set_net_subnets', { subnets: offerVal.value });
    if (m.value) m.value.offerCfg = v;
    offerText.value = null;
    toast(v ? '已保存，几秒后生效' : '已不再开放');
  } catch (e) { offerMsg.value = String(e); }
  offerBusy.value = false;
  load();
}
const offerState = computed(() => {
  const x = m.value || {};
  if (x.offerErr) return { t: '设置不对，没有开放：' + x.offerErr, bad: true };
  if (x.fwdErr) return { t: '开放失败：' + x.fwdErr, bad: true };
  if ((x.subnets || []).length) return { t: '已开放 ' + x.subnets.join('、') + (x.fwd === 'kernel' ? '（系统转发）' : '（程序内转发，不改系统设置）') };
  return null;
});
// 别的设备开放的网段：默认一条都不用，在本机逐条接受
const routes = computed(() => (m.value && m.value.routes) || []);
const ROUTE_STATE = { on: ['使用中', 'success'], standby: ['备用', 'default'], available: ['未接受', 'default'], conflict: ['和本机网络重叠，没用', 'warning'] };
const routeBusy = ref('');
async function setRoute(r, on) {
  routeBusy.value = r.net + r.via;
  try { await invoke('set_net_route', { net: r.net, via: r.via, on }); r.accepted = on; } catch (e) { toast(String(e)); }
  routeBusy.value = '';
  setTimeout(load, 2500);
}
async function copy(ip) {
  try { await navigator.clipboard.writeText(ip); toast('已复制 ' + ip); } catch { toast('复制失败'); }
}
// 每条链路一句话：状态 + 走的路
function stateOf(p) {
  if (!p.on) return { t: '对方没开组网或不在线', k: 'default' };
  if (p.state === 'up') return p.path === 'relay' ? { t: '已连通 · 中继', k: 'warning' } : { t: p.path === 'direct' ? '已连通 · 直连' : '已连通', k: 'success' };
  if (p.state === 'connecting') return { t: '正在连接…', k: 'info' };
  if (p.state === 'denied') return { t: '被拒绝', k: 'error' };
  if (p.state === 'failed') return { t: '没连上', k: 'error' };
  return { t: '空闲（有访问时自动连接）', k: 'default' };
}
</script>

<template>
  <section class="page">
    <n-card title="组网">
      <div class="muted">打开后，这台电脑多一块 SuperDesk 的虚拟网卡和一个固定的虚拟 IP。要先登录账号：同一个账号下也打开了组网的电脑，可以直接用虚拟 IP 互相访问（ping、远程桌面、共享文件夹、自己起的服务），不用再一个个建端口隧道；别的账号的设备要互相邀请、接受后才互通。流量点对点加密传输，打不通时走中继。</div>
      <template v-if="m && m.supported">
        <div class="sw" style="margin-top:12px">
          <span class="grow"><b>加入组网</b><small v-if="m.ip">本机虚拟 IP：<code class="ip" @click="copy(m.ip)">{{ m.ip }}</code></small></span>
          <n-switch :value="!!m.want" :loading="busy" @update:value="toggle" />
        </div>
        <div v-if="m.helper === 'none'" class="sw" style="margin-top:12px">
          <span class="grow"><b>还差一步：安装组网组件</b><small>Mac 上创建虚拟网卡要管理员权限。装一个只负责创建网卡、加减路由的小组件（只用装一次，要输一次本机的管理员密码），数据不经过它。</small></span>
          <n-button type="primary" :loading="helperBusy" @click="installHelper">安装组网组件</n-button>
        </div>
        <div v-if="needLogin && m.want" class="sw" style="margin-top:12px">
          <span class="grow"><b>登录账号后才能组网</b><small>{{ loggedIn ? '这台电脑还没登记到账号名下，稍等几秒；一直不行就退出账号重新登录一次。' : '没有登录的设备不会和任何设备互通。登录后，这台电脑自动接进这个账号的组网。' }}</small></span>
          <n-button v-if="!loggedIn" type="primary" @click="st.loginOpen = true">登录</n-button>
        </div>
        <p v-if="m.helper !== 'none' && m.err" class="err">{{ m.err }}</p>
        <p v-else-if="starting" class="muted">{{ m.stale ? '被控端没有运行，或者刚启动、还没准备好…' : m.online === false ? '正在等服务器连上…' : '正在创建虚拟网卡…' }}</p>
        <p class="err">{{ msg }}</p>
      </template>
      <p v-else-if="m" class="muted" style="margin-top:10px">这台电脑暂时用不了：组网支持 64 位 Windows、macOS 和 Linux 服务器版（32 位 Windows 7 版不支持）。</p>
    </n-card>

    <n-card v-if="m && m.supported && m.want" title="可以互通的设备">
      <div v-if="!peers.length" class="muted">还没有别的设备。在另一台电脑上登录同一个账号、打开组网后会出现在这里。</div>
      <div v-for="p in peers" :key="p.id" class="peer">
        <div class="grow" style="min-width:0">
          <b>{{ p.name || p.id }}</b>
          <small>设备码 {{ p.id }}<template v-if="p.acct"> · 账号 {{ p.acct }}</template><template v-if="p.state === 'up'"> · 收 {{ p.rx }} 发 {{ p.tx }} 个包</template></small>
          <small v-if="p.why" class="why">{{ p.why }}</small>
        </div>
        <code class="ip" title="点击复制" @click="copy(p.ip)">{{ p.ip }}</code>
        <n-tag size="small" :type="stateOf(p).k" :bordered="false">{{ stateOf(p).t }}</n-tag>
      </div>
      <div class="muted" style="margin-top:10px">同一个账号下、都开了组网的电脑自动互通，别的账号的设备受邀后才互通。别的电脑能 ping 通本机；其余端口照本机的防火墙规则（Windows 上新网卡算“公用网络”）。</div>
    </n-card>

    <n-card v-if="m && m.supported && loggedIn" title="和别的账号互通">
      <mesh-links :call="call" />
    </n-card>

    <n-card v-if="m && m.supported && m.want" title="开放本机所在的网段">
      <div class="muted">填上本机所在内网的网段（例如 192.168.3.0/24），组网里的其他设备就能直接访问这个网段里的电脑、打印机、NAS，流量经本机转进去，对方看到的来源是本机的内网地址。只能填私有网段；默认不开放，随时可以清空关掉。</div>
      <div class="sw" style="margin-top:10px">
        <n-input v-model:value="offerVal" placeholder="例如 192.168.3.0/24，多个用逗号隔开" clearable />
        <n-button type="primary" :loading="offerBusy" :disabled="!offerDirty" @click="saveOffer">保存</n-button>
      </div>
      <p v-if="offerState" :class="offerState.bad ? 'err' : 'muted'">{{ offerState.t }}</p>
      <p v-if="offerMsg" class="err">{{ offerMsg }}</p>
    </n-card>

    <n-card v-if="m && m.supported && m.want && routes.length" title="别的设备开放的网段">
      <div v-for="r in routes" :key="r.net + r.via" class="peer">
        <div class="grow" style="min-width:0">
          <b><code class="ip">{{ r.net }}</code></b>
          <small>经 {{ r.viaName || r.via }}（{{ r.viaIp }}）</small>
          <small v-if="r.why" class="why">{{ r.why }}</small>
        </div>
        <n-tag size="small" :type="(ROUTE_STATE[r.state] || [])[1] || 'default'" :bordered="false">{{ (ROUTE_STATE[r.state] || [r.state])[0] }}</n-tag>
        <n-switch :value="!!r.accepted" :loading="routeBusy === r.net + r.via" @update:value="(v) => setRoute(r, v)" />
      </div>
      <div class="muted" style="margin-top:10px">默认都不用。打开的网段，本机访问时经那台设备转进去——只打开你信得过的设备开放的网段。同一网段接受了几台设备时只用一台，它连不上或下线了自动换另一台。和本机已经能到的网络（网卡所在网段、VPN、系统路由表里的路由）重叠的网段不会用，免得本机原来的网络被接管。</div>
    </n-card>
  </section>
</template>

<style scoped>
.peer{display:flex;align-items:center;gap:12px;padding:10px 0;border-top:1px solid var(--line)}
.peer:first-of-type{border-top:0}
.peer small{display:block;color:var(--muted);font-size:12px;margin-top:2px}
.peer small.why{color:#E0777C;white-space:normal}
.ip{font-family:ui-monospace,Menlo,Consolas,monospace;font-size:13px;cursor:pointer;padding:2px 6px;border-radius:6px;background:var(--hover)}
.sw small .ip{font-size:12.5px}
</style>
