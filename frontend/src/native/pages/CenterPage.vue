<script setup>
// 服务中心：这一页只有“服务中心”卡片，一家一张。卡头是这一家的信息和它的能力标签（会合、免登录、设备挂靠、打洞、中继…，
// 现读它的声明 /.well-known/superdesk 得来，见规范第 8 节）；卡片里是我在这一家的事：
//   - 主中心：本机的设备码、账号、设备簿、组网都跟它走（登录 / 退出 / 改密码；换地址、接入密钥）
//   - 别家中心：各家各自登录（本机作为控制端连它的设备）；也可以让本机在那一家上线（本机作为被控端）
//   - 只提供打洞 / 中继的也算一家中心（自己架的 STUN / TURN）
// “添加中心”出一张新卡片：先选或填地址，检测出它是哪种中心、有哪些能力，再决定怎么用它。
// 协议 docs/protocol.md 第 5.2、7、8.3 节
import { ref, reactive, computed, watch, onMounted } from 'vue';
import { NCard, NButton, NInput, NTag, NAvatar, NAutoComplete, NCheckbox } from 'naive-ui';
import { st, loggedIn, isAdmin, invoke, call, refresh, refreshTunnels } from '../store';
import { toast } from '@/common/theme';

const s = computed(() => st.s);
const Msg = (text = '', ok = false) => ({ text, ok });
const busy = ref('');
async function act(which, msgRef, fn) {
  busy.value = which; msgRef.value = Msg();
  try { await fn(); } catch (e) { msgRef.value = Msg(String(e)); }
  busy.value = ''; refresh();
}
const fmtId = (id) => String(id || '').replace(/(\d{3})(?=\d)/g, '$1 ');
const bare = (url) => String(url || '').replace(/^\w+:\/\//, '').replace(/\/+$/, '');
const hostOf = (url) => bare(url).toLowerCase();

// ---------- 我的账号：在主服务器上的那一个 ----------
const user = computed(() => (st.t && st.t.user) || {});
const anon = computed(() => !!(st.t && st.t.anon));
const online = computed(() => !!st.t && st.t.state === 'online');
const acctName = computed(() => (loggedIn.value ? user.value.name || '正在连接…' : '还没有登录'));
const acctLine = computed(() => {
  if (loggedIn.value) return '登录后的设备列表、备注和分组、端口隧道、组网都记在这个账号名下';
  return anon.value
    ? '这台服务器开放免登录：凭设备码和对方的验证码 / 固定密码就能连接，只是用不了中继。登录后才有设备列表、备注分组、端口隧道和组网'
    : '登录后可以看到自己账号下的设备、给设备加备注和分组、使用端口隧道和组网';
});
// 和服务器的连接：[文字, 标签颜色]
const link = computed(() => {
  if (!st.t) return ['正在读取…', 'default'];
  if (online.value) return ['已连接', 'success'];
  if (!loggedIn.value) return anon.value ? ['免登录可用', 'info'] : ['未登录', 'default'];
  return ['正在连接…', 'warning'];
});
async function logout() {
  try { await invoke('tunnel_logout'); } catch (e) { toast(String(e)); }
  pwOpen.value = false; refreshTunnels();
}

// 修改登录密码
const pwOpen = ref(false), pwOld = ref(''), pwNew = ref(''), pwMsg = ref(Msg());
const pwSave = () => act('pw', pwMsg, async () => {
  await call({ type: 'password-change', old: pwOld.value, new: pwNew.value });
  pwOld.value = pwNew.value = ''; pwMsg.value = Msg('密码已修改', true);
});

// ---------- 主服务器：本机的设备码、账号、设备簿、组网都跟它走 ----------
const svOpen = ref(false), fServer = ref(''), fKey = ref(''), svMsg = ref(Msg());
watch(svOpen, (v) => { if (v) { fServer.value = (s.value && s.value.server) || ''; fKey.value = ''; svMsg.value = Msg(); } });
const svSave = () => act('sv', svMsg, async () => {
  // 设备名称在“设置”页改，这里原样带上
  await invoke('save_settings', { server: fServer.value, key: fKey.value, name: (s.value && s.value.name) || '' });
  fKey.value = ''; svMsg.value = Msg('已保存，正在重新连接', true);
  refreshTunnels();
});

// ---------- 别家站点：本机作为控制端还能连别家的设备（设备码@站点），各家各自登录 ----------
const sites = ref([]), siMsg = ref(Msg());
const siForm = ref(null);   // { site, username, password, invite, reg } 正在填的登录 / 注册表单
const siDevs = ref({});     // 站点 → 名下设备（点“名下设备”才去取）
const siLoad = async () => { sites.value = await invoke('sites_list').catch(() => []); };
onMounted(siLoad);
const siState = (x) => (x.loggedIn ? ['已登录', 'success'] : x.guest ? ['免登录可用', 'info'] : ['要先登录', 'warning']);
const siLine = (x) => (x.loggedIn ? '账号 ' + x.user + '，能用这一家的中继' : x.guest ? '不登录也能凭设备码连接，只是用不了它的中继' : '这一家不开放免登录，登录后才能连它的设备');
const siRemove = async (x) => { remember(x.site); await invoke('site_remove', { site: x.site }); delete siDevs.value[x.site]; if (siForm.value && siForm.value.site === x.site) siForm.value = null; await siLoad(); };
const siAsk = (x) => { siMsg.value = Msg(); siForm.value = siForm.value && siForm.value.site === x.site ? null : { site: x.site, username: '', password: '', invite: '', reg: false }; };
const siLogin = () => act('si-login', siMsg, async () => {
  const f = siForm.value;
  if (!f.username.trim() || !f.password) throw '填账号和密码';
  if (f.reg && !f.invite.trim()) throw '注册要那一家给的邀请码';
  await invoke('site_login', { site: f.site, username: f.username, password: f.password, invite: f.reg ? f.invite : '' });
  siForm.value = null; await siLoad();
  siMsg.value = Msg('已登录 ' + f.site, true);
});
const siLogout = async (x) => { await invoke('site_logout', { site: x.site }); delete siDevs.value[x.site]; await siLoad(); };
const siShow = (x) => act('si-dev:' + x.site, siMsg, async () => {
  if (siDevs.value[x.site]) { delete siDevs.value[x.site]; return; }
  try { siDevs.value[x.site] = await invoke('site_devices', { site: x.site }); } finally { await siLoad(); }
});
// 连别家的一台设备：本机没记密码就先问（核对在远控窗口里做）
const siConnect = (x, d) => {
  const key = d.id + '@' + x.site, has = st.t && (st.t.passes || []).includes(key);
  const go = (pass, remember) => invoke('open_remote', { device: key, name: d.name || '', mode: 'office', view: false, files: false, pass: pass || null, remember: !!remember }).catch((e) => toast(String(e)));
  if (has) go(); else st.passAsk = { dev: { id: key, name: d.name || key }, then: go, tip: '' };
};

// ---------- 本机在别家中心上线 ----------

// 本机同时在其他服务器上线：作为被控端另外在这些服务器上注册。后端按“一行一家：地址 接入密钥”整份存，这里拆成一行行来增删
const sxRows = ref([]), sxStates = ref([]), sxMsg = ref(Msg());
const SX = { online: ['在线', 'success'], connecting: ['正在连接', 'warning'], offline: ['没连上', 'error'], disabled: ['被控已关闭', 'default'] };
const sxOf = (row) => sxStates.value.find((x) => x.server === row.server) || {};
async function sxLoad() {
  const r = await invoke('servers_extra_get').catch(() => null);
  if (!r) return;
  sxRows.value = String(r.text || '').split('\n').map((l) => l.trim().split(/\s+/)).filter((p) => p[0] && p.length <= 2).map(([server, key]) => ({ server, key: key || '' }));
  sxStates.value = Array.isArray(r.states) ? r.states : [];
}
onMounted(sxLoad);
const sxPut = (rows, done) => act('sx', sxMsg, async () => {
  await invoke('servers_extra_set', { text: rows.map((r) => (r.server + ' ' + r.key).trim()).join('\n') });
  await sxLoad();
  sxMsg.value = Msg(done, true);
  setTimeout(sxLoad, 8000);   // 被控端几秒后才连上，到时再看一次状态
});
// 在某一家上线 / 取消：卡片里点“让本机也在这里上线”先展开一行填接入密钥（那一家要求时才填）
const sxAsk = ref(null);   // { k: 卡片, server, key }
const sxJoin = () => {
  const f = sxAsk.value;
  sxPut([...sxRows.value, { server: f.server, key: f.key.trim() || f.pub || '' }], '已添加，几秒后开始连接').then(() => { if (sxMsg.value.ok) sxAsk.value = null; });
};
const sxRemove = (row) => { remember(bare(row.server)); return sxPut(sxRows.value.filter((r) => r !== row), '已移除'); };

// ---------- 只提供打洞 / 中继的中心：本机当被控端、当控制端都在主中心给的之外再用这些 ----------
// 后端整份存（一行一条：地址 [用户名 口令]），这里按主机归成一家一张卡
const iceLines = ref([]), iceMsg = ref(Msg());
const iceLoad = async () => { iceLines.value = String(await invoke('ice_extra_get').catch(() => '')).split('\n').map((l) => l.trim()).filter(Boolean); };
onMounted(iceLoad);
const iceUrl = (line) => line.split(/\s+/)[0];
const iceHost = (url) => String(url).replace(/^\w+:/, '').replace(/\?.*$/, '').replace(/:\d+$/, '').toLowerCase();
const icePut = (lines, done) => act('ice', iceMsg, async () => {
  await invoke('ice_extra_set', { text: lines.join('\n') });
  await iceLoad();
  iceMsg.value = Msg(done, true);
});
const iceRemove = (line) => { remember(iceUrl(line)); return icePut(iceLines.value.filter((l) => l !== line), '已移除，下一次连接时生效'); };

// ---------- 能力检测：现读各家的声明 ----------
const probes = reactive({});   // 地址 → { busy, r, err }
async function probe(addr, again) {
  if (!addr || (probes[addr] && !again)) return;
  probes[addr] = { busy: true };
  try { probes[addr] = { r: await invoke('center_probe', { addr }) }; } catch (e) { probes[addr] = { err: String(e) }; }
}
// 一份检测结果的能力 / 特性标签：[文字, 颜色, 说明]
function capTags(r) {
  if (!r) return [];
  const t = [];
  if (r.kind === 'ice') {
    if (r.stun) t.push(['打洞', 'info', 'STUN：帮两端探出各自的公网地址，好直接连上']);
    if (r.turn) t.push(['中继', 'info', 'TURN：直连不通时替两端转发数据']);
    t.push(!r.tested ? ['走 TCP，没法探测', 'default', '这种地址没法用一个探测包确认在不在'] : r.alive ? [`有应答 ${r.rtt} ms`, 'success', '刚发了一个探测包，它回了'] : ['没有应答', 'error', '刚发了一个探测包，1.5 秒内没有回应']);
    return t;
  }
  if (r.rendezvous) {
    t.push(['会合', 'info', '设备在这里上线，控制端在这里找到设备并商量怎么连']);
    t.push(r.guest ? ['免登录可连', 'success', '不登录，凭设备码和对方的验证码 / 固定密码就能连它上面的设备'] : ['连接要登录', 'default', '要先在这一家登录，才能连它上面的设备']);
    t.push(r.openHost ? ['设备可挂靠', 'success', '任何人的设备不用接入密钥就能在这里上线'] : r.hostKey ? ['挂靠密钥已公布', 'success', '接入密钥写在声明里，客户端填了地址就能把设备挂上来'] : ['挂靠要密钥', 'default', '设备要在这里上线，得有这一家给的接入密钥']);
  }
  if (r.stun && r.stun.length) t.push(['打洞', 'info', 'STUN：' + r.stun.join('、')]);
  if (r.turn && r.turn.length) t.push(['中继', 'info', 'TURN：' + r.turn.join('、') + '（要这一家的账号才发凭证）']);
  if (!r.rendezvous) t.push(['不提供会合', 'default', '这一家不管设备上线和找设备，只提供上面列的服务']);
  t.push(r.secure ? ['HTTPS', 'success', '和这一家之间的通信是加密的'] : ['HTTP 未加密', 'warning', '和这一家之间的通信没有加密；画面和键鼠另有端到端加密，不受影响']);
  if (r.proto) t.push(['身份 ' + r.proto, 'default', '这一家认的设备身份与签名版本']);
  if (r.build || r.software) t.push([[r.software, r.build].filter(Boolean).join(' '), 'default', '它运行的软件和版本，只供排查']);
  return t;
}

// ---------- 全部中心：一家一张卡 ----------
const centers = computed(() => {
  const out = [], sv = (s.value && s.value.server) || '';
  out.push({ k: 'main', kind: 'main', name: hostOf(sv) || '还没有设置', addr: sv });
  const used = new Set();
  for (const x of sites.value) {
    const row = sxRows.value.find((r) => hostOf(r.server) === x.site);
    if (row) used.add(row);
    out.push({ k: 'site:' + x.site, kind: 'site', name: x.site, addr: x.base || x.site, site: x, sx: row });
  }
  for (const r of sxRows.value) if (!used.has(r)) out.push({ k: 'sx:' + r.server, kind: 'sx', name: hostOf(r.server), addr: r.server, sx: r });
  const by = new Map();
  for (const l of iceLines.value) { const h = iceHost(iceUrl(l)); if (!by.has(h)) by.set(h, []); by.get(h).push(l); }
  for (const [h, lines] of by) out.push({ k: 'ice:' + h, kind: 'ice', name: h, addr: iceUrl(lines[0]), lines });
  return out;
});
watch(centers, (list) => list.forEach((c) => probe(c.addr)), { immediate: true });
const pr = (c) => probes[c.addr] || {};
// 卡头的标签：角色 + 能力。打洞中继那种卡，有哪几样按记下的每一条地址算，在不在按第一条探
function tagsOf(c) {
  const t = c.kind === 'main' ? [['主中心', 'primary', '本机的设备码、账号、设备簿、端口隧道和组网都跟这一家走']] : [];
  const p = pr(c);
  if (c.kind === 'ice') {
    const r = p.r && p.r.kind === 'ice' ? p.r : { kind: 'ice', tested: true, alive: false, rtt: 0 };
    const caps = capTags({ ...r, stun: c.lines.some((l) => /^stun:/i.test(l)), turn: c.lines.some((l) => /^turns?:/i.test(l)) });
    return p.busy || !p.r ? [...caps.slice(0, -1), [p.busy ? '检测中…' : '没检测到', 'default', p.err || '']] : caps;
  }
  if (p.busy) return [...t, ['检测中…', 'default', '正在读这一家的声明']];
  if (p.err) return [...t, ['读不到声明', 'error', p.err]];
  return [...t, ...capTags(p.r)];
}
const subOf = (c) => (c.kind === 'ice' ? '只提供打洞 / 中继：本机被别人连、去连别人时，在主中心给的之外再用它'
  : c.kind === 'main' ? '首页只输设备码时，找的就是这一家上的设备'
    : c.kind === 'site' ? '连它上面的设备：设备码@' + c.name : '这台电脑另外在这一家上线，那边的用户也能找到并连接它');
// 这一家能不能让本机去上线（有会合才行；声明读不到时不拦着，已经挂着的照样显示）
const canHost = (c) => c.kind !== 'ice' && c.kind !== 'main' && (c.sx || (pr(c).r && pr(c).r.rendezvous));
const needKey = (c) => { const r = pr(c).r; return !(r && (r.openHost || r.hostKey)); };

// ---------- 添加中心：新出一张卡，先选或填地址 → 检测 → 决定怎么用 ----------
const HIST = 'sd_center_hist';
const hist = ref((() => { try { const v = JSON.parse(localStorage.getItem(HIST) || '[]'); return Array.isArray(v) ? v.filter((x) => typeof x === 'string').slice(0, 8) : []; } catch { return []; } })());
function remember(addr) {
  const a = String(addr || '').trim();
  if (!a) return;
  hist.value = [a, ...hist.value.filter((x) => x !== a)].slice(0, 8);
  try { localStorage.setItem(HIST, JSON.stringify(hist.value)); } catch {}
}
const draft = ref(null);   // { addr, busy, r, err, asSite, asHost, key, user, pass }
const draftOpen = () => { draft.value = { addr: '', busy: false, r: null, err: '', asSite: true, asHost: false, key: '', user: '', pass: '' }; };
// 可选的地址：以前加过又移除的，和已有中心的声明里写的打洞 / 中继地址（还没单独加进来的）
const choices = computed(() => {
  const have = new Set([...centers.value.map((c) => c.name), ...iceLines.value.map(iceUrl)]);
  const seen = new Set(), out = [];
  const put = (value, label) => { if (!value || seen.has(value) || have.has(value) || have.has(iceHost(value))) return; seen.add(value); out.push({ value, label }); };
  hist.value.forEach((a) => put(a, a + '　以前用过'));
  for (const c of centers.value) { const r = pr(c).r; if (r && r.kind === 'site') (r.stun || []).forEach((u) => put(u, u + '　' + c.name + ' 的打洞')); }
  const q = (draft.value && draft.value.addr || '').trim().toLowerCase();
  return out.filter((o) => !q || o.value.toLowerCase().includes(q));
});
async function draftProbe() {
  const d = draft.value;
  if (!d.addr.trim()) { d.err = '先选或填一个地址'; return; }
  d.busy = true; d.err = ''; d.r = null;
  try { d.r = await invoke('center_probe', { addr: d.addr.trim() }); } catch (e) { d.err = String(e); }
  d.busy = false;
}
// 检测结果里这一家已经在页面上了没有
const draftDup = computed(() => {
  const r = draft.value && draft.value.r;
  if (!r) return '';
  if (r.main) return '这就是现在的主中心，不用另外添加';
  if (r.kind === 'ice' && iceLines.value.some((l) => iceUrl(l) === r.url)) return '这个地址已经加过了';
  return '';
});
const draftAdd = async () => {
  const d = draft.value, r = d.r;
  d.busy = true; d.err = '';
  try {
    if (r.kind === 'ice') {
      if (r.turn && (!d.user.trim() || !d.pass)) throw '中继服务器要填它的用户名和口令';
      const line = r.turn ? `${r.url} ${d.user.trim()} ${d.pass}` : r.url;
      await invoke('ice_extra_set', { text: [...iceLines.value, line].join('\n') });
    } else if (r.rendezvous) {
      if (!d.asSite && !d.asHost) throw '至少选一样';
      if (d.asSite) await invoke('site_add', { addr: r.base });
      if (d.asHost) await invoke('servers_extra_set', { text: [...sxRows.value, { server: r.base.replace(/^http/, 'ws'), key: d.key.trim() || r.hostKeyPub || '' }].map((x) => (x.server + ' ' + x.key).trim()).join('\n') });
    } else {
      if (!r.stun.length) throw '这一家只有中继、没有打洞地址，而中继要它的账号才发凭证，没法单独加进来';
      await invoke('ice_extra_set', { text: [...iceLines.value, ...r.stun.filter((u) => !iceLines.value.includes(u))].join('\n') });
    }
    remember(d.addr.trim());
    draft.value = null;
    await Promise.all([siLoad(), sxLoad(), iceLoad()]);
    refresh();
    setTimeout(sxLoad, 8000);
  } catch (e) { d.err = String(e); d.busy = false; }
};
</script>

<template>
  <section class="page">
    <n-card v-for="c in centers" :key="c.k">
      <!-- 卡头：这一家是谁、状态、能力标签 -->
      <div class="chead">
        <span class="ic" :class="c.kind">{{ c.kind === 'ice' ? '⇄' : (c.name || '?').slice(0, 1).toUpperCase() }}</span>
        <span class="grow body"><b class="sel-text">{{ c.name }}</b><small>{{ subOf(c) }}</small></span>
        <n-tag v-if="c.kind === 'main'" size="small" round :bordered="false" :type="link[1]">{{ link[0] }}</n-tag>
        <n-tag v-if="c.kind === 'site'" size="small" round :bordered="false" :type="siState(c.site)[1]">{{ siState(c.site)[0] }}</n-tag>
        <n-button text size="small" title="重新检测这一家的能力" @click="probe(c.addr, true)">重新检测</n-button>
        <n-button v-if="c.kind === 'main'" text size="small" type="primary" @click="svOpen = !svOpen">{{ svOpen ? '收起' : '更换' }}</n-button>
        <n-button v-if="c.kind === 'site'" text size="small" @click="siRemove(c.site)">移除</n-button>
        <n-button v-if="c.kind === 'sx'" text size="small" :disabled="busy === 'sx'" @click="sxRemove(c.sx)">移除</n-button>
      </div>
      <div class="caps">
        <n-tag v-for="t in tagsOf(c)" :key="t[0]" size="small" :bordered="false" :type="t[1]" :title="t[2]">{{ t[0] }}</n-tag>
      </div>

      <!-- 主中心：换地址、我的账号 -->
      <template v-if="c.kind === 'main'">
        <small v-if="st.t && st.t.message && !online" class="why">{{ st.t.message }}</small>
        <div v-if="svOpen" class="sub">
          <div class="muted">本机的设备码、下面的账号、设备簿、端口隧道和组网都跟主中心走。</div>
          <div class="fl"><span>服务器地址</span><n-input v-model:value="fServer" placeholder="ws://example.com:8765" :input-props="{ spellcheck: false, autocapitalize: 'off' }" /></div>
          <div class="fl"><span>接入密钥（一般不用填）</span><n-input v-model:value="fKey" type="password" show-password-on="click" placeholder="服务器要求时才填；留空表示不修改" :input-props="{ autocomplete: 'off' }" /></div>
          <p v-if="svMsg.text" class="err" :class="{ 'ok-msg': svMsg.ok }">{{ svMsg.text }}</p>
          <n-button type="primary" size="small" :loading="busy === 'sv'" @click="svSave">保存并重新连接</n-button>
        </div>
        <div class="who line">
          <n-avatar round :size="40" class="av" :class="{ off: !loggedIn }">{{ loggedIn ? (user.name || '…').slice(0, 1).toUpperCase() : '?' }}</n-avatar>
          <div class="grow body">
            <div class="nm"><b>{{ acctName }}</b><n-tag v-if="loggedIn && isAdmin" size="small" round :bordered="false" type="warning">管理员</n-tag></div>
            <small>{{ acctLine }}</small>
          </div>
          <div v-if="loggedIn" class="acts">
            <n-button v-if="isAdmin" size="small" title="用户、邀请码、设备归属这些服务器上的管理，都在网页控制台里做" @click="invoke('open_browser').catch((e) => toast(String(e)))">去网页控制台管理</n-button>
            <n-button size="small" @click="pwOpen = !pwOpen">修改密码</n-button>
            <n-button size="small" @click="logout">退出登录</n-button>
          </div>
          <n-button v-else type="primary" @click="st.loginOpen = true">登录 / 注册</n-button>
        </div>
        <div v-if="pwOpen && loggedIn" class="sub">
          <div class="fl"><span>原密码</span><n-input v-model:value="pwOld" type="password" show-password-on="click" :input-props="{ autocomplete: 'current-password' }" /></div>
          <div class="fl"><span>新密码（至少 8 位）</span><n-input v-model:value="pwNew" type="password" show-password-on="click" :input-props="{ autocomplete: 'new-password' }" @keydown.enter="pwSave" /></div>
          <p v-if="pwMsg.text" class="err" :class="{ 'ok-msg': pwMsg.ok }">{{ pwMsg.text }}</p>
          <div class="row"><n-button type="primary" size="small" :loading="busy === 'pw'" @click="pwSave">修改密码</n-button><n-button size="small" text @click="pwOpen = false">收起</n-button></div>
        </div>
      </template>

      <!-- 别家中心：我在这一家的账号、它名下的设备 -->
      <template v-if="c.kind === 'site'">
        <div class="line">
          <span class="grow body"><b>我在这一家</b><small>{{ siLine(c.site) }}</small></span>
          <template v-if="c.site.loggedIn">
            <n-button size="small" :loading="busy === 'si-dev:' + c.name" @click="siShow(c.site)">{{ siDevs[c.name] ? '收起设备' : '名下设备' }}</n-button>
            <n-button text size="small" @click="siLogout(c.site)">退出</n-button>
          </template>
          <n-button v-else size="small" type="primary" secondary @click="siAsk(c.site)">登录</n-button>
        </div>
        <div v-if="siForm && siForm.site === c.name" class="sub form">
          <n-input v-model:value="siForm.username" size="small" placeholder="账号" :input-props="{ spellcheck: false, autocomplete: 'off', autocapitalize: 'off' }" />
          <n-input v-model:value="siForm.password" size="small" type="password" placeholder="密码" @keydown.enter="siLogin" />
          <n-input v-if="siForm.reg" v-model:value="siForm.invite" size="small" placeholder="那一家给的邀请码" :input-props="{ spellcheck: false }" @keydown.enter="siLogin" />
          <n-button size="small" type="primary" :loading="busy === 'si-login'" @click="siLogin">{{ siForm.reg ? '注册并登录' : '登录' }}</n-button>
          <n-button size="small" text @click="siForm.reg = !siForm.reg">{{ siForm.reg ? '已有账号，直接登录' : '没有账号，用邀请码注册' }}</n-button>
        </div>
        <div v-if="siDevs[c.name]" class="sub">
          <div v-if="!siDevs[c.name].length" class="muted">这个账号名下还没有设备</div>
          <div v-for="d in siDevs[c.name]" :key="d.id" class="dev">
            <span class="grow body"><b>{{ d.name || d.id }}</b><small class="sel-text">{{ fmtId(d.id) }}@{{ c.name }}</small></span>
            <n-tag size="small" round :bordered="false" :type="d.online ? 'success' : 'default'">{{ d.online ? '在线' : '离线' }}</n-tag>
            <n-button size="small" :disabled="!d.online" @click="siConnect(c.site, d)">远程控制</n-button>
          </div>
        </div>
      </template>

      <!-- 本机在这一家上线（作为被控端） -->
      <template v-if="canHost(c)">
        <div class="line">
          <span class="grow body"><b>这台电脑在这一家</b>
            <small v-if="!c.sx">没有上线：这一家的用户找不到这台电脑</small>
            <small v-else-if="sxOf(c.sx).message">{{ sxOf(c.sx).message }}</small>
            <small v-else-if="sxOf(c.sx).id" class="sel-text">设备码 {{ fmtId(sxOf(c.sx).id) }}；从哪边来都要输这台电脑的验证码或固定密码</small>
            <small v-else>已设置上线</small>
          </span>
          <template v-if="c.sx">
            <n-tag size="small" round :bordered="false" :type="(SX[sxOf(c.sx).state] || SX.connecting)[1]">{{ (SX[sxOf(c.sx).state] || SX.connecting)[0] }}</n-tag>
            <n-button v-if="c.kind === 'site'" text size="small" :disabled="busy === 'sx'" @click="sxRemove(c.sx)">取消上线</n-button>
          </template>
          <n-button v-else size="small" @click="sxAsk = sxAsk && sxAsk.k === c.k ? null : { k: c.k, server: (c.site.base || c.name).replace(/^http/, 'ws'), key: '', pub: (pr(c).r && pr(c).r.hostKeyPub) || '' }">让这台电脑也在这里上线</n-button>
        </div>
        <div v-if="sxAsk && sxAsk.k === c.k" class="sub form">
          <n-input v-if="needKey(c)" v-model:value="sxAsk.key" size="small" type="password" show-password-on="click" style="width:260px" placeholder="这一家给的接入密钥" :input-props="{ autocomplete: 'off' }" @keydown.enter="sxJoin" />
          <span v-else class="muted">这一家不用接入密钥</span>
          <n-button size="small" type="primary" :loading="busy === 'sx'" @click="sxJoin">上线</n-button>
        </div>
      </template>

      <!-- 只提供打洞 / 中继：记下的每一条地址 -->
      <template v-if="c.kind === 'ice'">
        <div v-for="l in c.lines" :key="l" class="dev line">
          <span class="grow body"><b class="sel-text mono">{{ iceUrl(l) }}</b><small>{{ /^stun:/i.test(l) ? '打洞' : '中继' + (l.trim().split(/\s+/).length > 1 ? '，已填用户名和口令' : '，没有填用户名和口令') }}</small></span>
          <n-button text size="small" :disabled="busy === 'ice'" @click="iceRemove(l)">移除</n-button>
        </div>
      </template>
    </n-card>
    <p v-if="siMsg.text || sxMsg.text || iceMsg.text" class="err" :class="{ 'ok-msg': (siMsg.text ? siMsg : sxMsg.text ? sxMsg : iceMsg).ok }">{{ siMsg.text || sxMsg.text || iceMsg.text }}</p>

    <!-- 添加中心：新卡片 -->
    <n-card v-if="draft">
      <div class="chead">
        <span class="ic">＋</span>
        <span class="grow body"><b>{{ draft.r ? draft.r.name : '添加中心' }}</b><small>{{ draft.r ? (draft.r.kind === 'ice' ? '只提供打洞 / 中继的中心' : draft.r.rendezvous ? 'SuperDesk 协议的服务中心' : '不提供会合的服务中心') : '先选或填它的地址，检测出它是哪种中心、有哪些能力' }}</small></span>
        <n-button text size="small" @click="draft = null">取消</n-button>
      </div>
      <div class="add">
        <n-auto-complete v-model:value="draft.addr" size="small" :options="choices" :get-show="() => true" clearable placeholder="desk.example.com、192.168.1.10:8765，或 stun:主机:3478 / turn:主机:3478" :input-props="{ spellcheck: false, autocapitalize: 'off' }" @keydown.enter="draftProbe" @update:value="draft.r = null" />
        <n-button size="small" :type="draft.r ? 'default' : 'primary'" :loading="draft.busy && !draft.r" @click="draftProbe">检测</n-button>
      </div>
      <template v-if="draft.r">
        <div class="caps"><n-tag v-for="t in capTags(draft.r)" :key="t[0]" size="small" :bordered="false" :type="t[1]" :title="t[2]">{{ t[0] }}</n-tag></div>
        <div v-if="draftDup" class="muted" style="margin-top:10px">{{ draftDup }}</div>
        <div v-else class="sub">
          <template v-if="draft.r.kind === 'ice'">
            <div class="muted">加进来以后，这台电脑被别人连、去连别人时，都会在主中心给的之外再用它。{{ draft.r.tested && !draft.r.alive ? '刚才它没有应答，地址可能不对，也可能只是现在连不上。' : '' }}</div>
            <div v-if="draft.r.turn" class="form" style="margin-top:8px">
              <n-input v-model:value="draft.user" size="small" placeholder="中继的用户名" :input-props="{ spellcheck: false, autocomplete: 'off', autocapitalize: 'off' }" />
              <n-input v-model:value="draft.pass" size="small" type="password" show-password-on="click" placeholder="中继的口令" :input-props="{ autocomplete: 'off' }" />
            </div>
          </template>
          <template v-else-if="draft.r.rendezvous">
            <div class="opt"><n-checkbox v-model:checked="draft.asSite">连它上面的设备</n-checkbox><small>记下这一家，之后可以在这里登录；连接时写 设备码@{{ draft.r.site }}</small></div>
            <div class="opt"><n-checkbox v-model:checked="draft.asHost">让这台电脑也在这一家上线</n-checkbox><small>那边的用户也能找到并连接这台电脑{{ draft.r.openHost || draft.r.hostKey ? '' : '；要这一家给的接入密钥' }}</small></div>
            <n-input v-if="draft.asHost && !(draft.r.openHost || draft.r.hostKey)" v-model:value="draft.key" size="small" type="password" show-password-on="click" style="max-width:300px;margin-top:6px" placeholder="这一家给的接入密钥" :input-props="{ autocomplete: 'off' }" />
          </template>
          <div v-else class="muted">这一家不提供会合，只能用它的打洞地址：{{ draft.r.stun.join('、') || '没有' }}。它的中继要它自己的账号才发凭证，不会加进来。</div>
          <div class="row" style="margin-top:10px"><n-button size="small" type="primary" :loading="draft.busy" @click="draftAdd">添加</n-button></div>
        </div>
      </template>
      <p class="err">{{ draft.err }}</p>
    </n-card>
    <n-button v-else dashed block @click="draftOpen">＋ 添加中心</n-button>
  </section>
</template>

<style scoped>
.body{min-width:0}
.body b{display:block;font-weight:600;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.body small,.why{display:block;color:var(--muted);font-size:12px;line-height:1.4;margin-top:1px}
.mono{font:13px var(--mono)}
/* 卡头：图标、名字、状态；下面一排能力标签 */
.chead{display:flex;align-items:center;gap:10px;flex-wrap:wrap}
.chead .body{flex:1 1 200px}
.chead .body b{font-size:15.5px}
.ic{flex:none;width:38px;height:38px;border-radius:10px;background:var(--card2);color:var(--muted);font-weight:700;font-size:16px;display:flex;align-items:center;justify-content:center}
.ic.main{background:rgba(163,41,49,.18);color:#E0777C}
.caps{display:flex;gap:6px;flex-wrap:wrap;margin-top:10px}
.caps .n-tag{cursor:default}
.why{margin:8px 0 0}
/* 卡片里的一行（账号、在这一家上线、一条地址） */
.line{display:flex;align-items:center;gap:10px;flex-wrap:wrap;margin-top:12px;padding-top:12px;border-top:1px solid var(--line)}
.line .body{flex:1 1 200px}
.who{gap:14px}
.av{background:rgba(163,41,49,.18);color:#E0777C;font-weight:700;font-size:17px;flex:none}
.av.off{background:var(--card2);color:var(--muted)}
.nm{display:flex;align-items:center;gap:8px}
.acts{display:flex;gap:8px;flex-wrap:wrap}
/* 展开的那一块（改密码、换服务器、登录表单、名下设备、添加时的选项） */
.sub{margin-top:10px;padding:12px;border-radius:9px;background:var(--card2)}
.sub .fl:first-child{margin-top:0}
.fl{display:flex;flex-direction:column;gap:4px;margin-top:10px;font-size:12.5px;color:var(--muted);max-width:420px}
.form{display:flex;gap:8px;flex-wrap:wrap;align-items:center}
.form .n-input{width:150px}
.dev{display:flex;align-items:center;gap:10px;flex-wrap:wrap}
.sub .dev{padding:7px 0}
.dev .body{flex:1 1 180px}
.opt{margin-top:8px}
.opt:first-child{margin-top:0}
.opt small{display:block;color:var(--muted);font-size:12px;margin:1px 0 0 24px}
.add{display:flex;gap:8px;margin-top:12px;flex-wrap:wrap}
.add .n-auto-complete{flex:1 1 240px}
</style>
