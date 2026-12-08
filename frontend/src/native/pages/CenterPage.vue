<script setup>
// 用户与服务中心：“我是谁、用的是哪家服务”都在这一页。从上到下按用得多少排：
//   1. 我的账号 + 它所在的主服务器（登录 / 退出 / 改密码；换服务器地址、接入密钥）
//   2. 别家站点：同样是“一家服务 + 我在那一家的账号”，各家各自登录（本机作为控制端）
//   3. 高级（默认收起）：本机同时在其他服务器上线（本机作为被控端）、自己的打洞 / 中继服务器
// 协议 docs/protocol.md 第 5.2、7、8.3 节
import { ref, reactive, computed, watch, onMounted } from 'vue';
import { NCard, NButton, NInput, NTag, NAvatar } from 'naive-ui';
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
const sites = ref([]), siAddr = ref(''), siMsg = ref(Msg());
const siForm = ref(null);   // { site, username, password, invite, reg } 正在填的登录 / 注册表单
const siDevs = ref({});     // 站点 → 名下设备（点“名下设备”才去取）
const siLoad = async () => { sites.value = await invoke('sites_list').catch(() => []); };
onMounted(siLoad);
const siState = (x) => (x.loggedIn ? ['已登录', 'success'] : x.guest ? ['免登录可用', 'info'] : ['要先登录', 'warning']);
const siLine = (x) => (x.loggedIn ? '账号 ' + x.user + '，能用这一家的中继' : x.guest ? '不登录也能凭设备码连接，只是用不了它的中继' : '这一家不开放免登录，登录后才能连它的设备');
const siAdd = () => act('si-add', siMsg, async () => {
  if (!siAddr.value.trim()) throw '填站点地址，例如 desk.example.com';
  await invoke('site_add', { addr: siAddr.value.trim() });
  siAddr.value = ''; await siLoad();
  siMsg.value = Msg('已添加', true);
});
const siRemove = async (x) => { await invoke('site_remove', { site: x.site }); delete siDevs.value[x.site]; if (siForm.value && siForm.value.site === x.site) siForm.value = null; await siLoad(); };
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

// ---------- 高级 ----------
const open = reactive({ sx: false, ice: false });

// 本机同时在其他服务器上线：作为被控端另外在这些服务器上注册。后端按“一行一家：地址 接入密钥”整份存，这里拆成一行行来增删
const sxRows = ref([]), sxStates = ref([]), sxMsg = ref(Msg());
const sxNew = reactive({ server: '', key: '' });
const SX = { online: ['在线', 'success'], connecting: ['正在连接', 'warning'], offline: ['没连上', 'error'], disabled: ['被控已关闭', 'default'] };
const sxOf = (row) => sxStates.value.find((x) => x.server === row.server) || {};
const sxSum = computed(() => {
  if (!sxRows.value.length) return '没有设置';
  const on = sxRows.value.filter((r) => sxOf(r).state === 'online').length;
  return `${sxRows.value.length} 家，${on} 家在线`;
});
async function sxLoad(first) {
  const r = await invoke('servers_extra_get').catch(() => null);
  if (!r) return;
  sxRows.value = String(r.text || '').split('\n').map((l) => l.trim().split(/\s+/)).filter((p) => p[0] && p.length <= 2).map(([server, key]) => ({ server, key: key || '' }));
  sxStates.value = Array.isArray(r.states) ? r.states : [];
  if (first && sxRows.value.length) open.sx = true;
}
onMounted(() => sxLoad(true));
const sxPut = (rows, done) => act('sx', sxMsg, async () => {
  await invoke('servers_extra_set', { text: rows.map((r) => (r.server + ' ' + r.key).trim()).join('\n') });
  await sxLoad(false);
  sxMsg.value = Msg(done, true);
  setTimeout(() => sxLoad(false), 8000);   // 被控端几秒后才连上，到时再看一次状态
});
const sxAdd = () => {
  const server = sxNew.server.trim(), key = sxNew.key.trim();
  if (!server) { sxMsg.value = Msg('要填服务器地址'); return; }
  sxPut([...sxRows.value, { server, key }], '已添加，几秒后开始连接').then(() => { if (sxMsg.value.ok) sxNew.server = sxNew.key = ''; });
};
const sxRemove = (row) => sxPut(sxRows.value.filter((r) => r !== row), '已移除');

// 自己的打洞 / 中继服务器：本机当被控端、当控制端都在服务器给的之外再用这些
const iceText = ref(''), iceMsg = ref(Msg());
const iceSum = computed(() => { const n = iceText.value.split('\n').filter((l) => l.trim()).length; return n ? n + ' 条' : '没有设置，只用服务器给的'; });
onMounted(async () => { iceText.value = await invoke('ice_extra_get').catch(() => ''); if (iceText.value) open.ice = true; });
const iceSave = () => act('ice', iceMsg, async () => {
  await invoke('ice_extra_set', { text: iceText.value });
  iceText.value = await invoke('ice_extra_get');
  iceMsg.value = Msg(iceText.value ? '已保存，下一次连接时生效' : '已清空', true);
});
</script>

<template>
  <section class="page">
    <!-- 我的账号 + 主服务器 -->
    <n-card>
      <div class="who">
        <n-avatar round :size="46" class="av" :class="{ off: !loggedIn }">{{ loggedIn ? (user.name || '…').slice(0, 1).toUpperCase() : '?' }}</n-avatar>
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
        <p class="err" :class="{ 'ok-msg': pwMsg.ok }">{{ pwMsg.text }}</p>
        <div class="row"><n-button type="primary" size="small" :loading="busy === 'pw'" @click="pwSave">修改密码</n-button><n-button size="small" text @click="pwOpen = false">收起</n-button></div>
      </div>

      <div class="line">
        <span class="lab">服务器</span>
        <code class="sel-text">{{ bare(s && s.server) || '—' }}</code>
        <n-tag size="small" round :bordered="false" :type="link[1]">{{ link[0] }}</n-tag>
        <small v-if="st.t && st.t.message && !online" class="grow why">{{ st.t.message }}</small><span v-else class="grow"></span>
        <n-button text size="small" type="primary" @click="svOpen = !svOpen">{{ svOpen ? '收起' : '更换服务器' }}</n-button>
      </div>
      <div v-if="svOpen" class="sub">
        <div class="muted">本机的设备码、上面的账号、设备簿、端口隧道和组网都跟这台服务器走。首页只输设备码时，找的就是这台服务器上的设备。</div>
        <div class="fl"><span>服务器地址</span><n-input v-model:value="fServer" placeholder="ws://example.com:8765" :input-props="{ spellcheck: false, autocapitalize: 'off' }" /></div>
        <div class="fl"><span>接入密钥（一般不用填）</span><n-input v-model:value="fKey" type="password" show-password-on="click" placeholder="服务器要求时才填；留空表示不修改" :input-props="{ autocomplete: 'off' }" /></div>
        <p class="err" :class="{ 'ok-msg': svMsg.ok }">{{ svMsg.text }}</p>
        <n-button type="primary" size="small" :loading="busy === 'sv'" @click="svSave">保存并重新连接</n-button>
      </div>
    </n-card>

    <!-- 别家站点 -->
    <n-card title="别家站点">
      <template #header-extra><span class="muted">连它们的设备：设备码后面加 @站点</span></template>
      <div class="muted">别家 SuperDesk 站点上的设备也能连。账号是各家自己的，在这里分别登录；本机在上面那台服务器的账号和令牌不会发给别家。</div>

      <div v-for="x in sites" :key="x.site" class="item">
        <div class="head">
          <span class="ic">{{ x.site.slice(0, 1).toUpperCase() }}</span>
          <span class="grow body"><b class="sel-text">{{ x.site }}</b><small>{{ siLine(x) }}</small></span>
          <n-tag size="small" round :bordered="false" :type="siState(x)[1]">{{ siState(x)[0] }}</n-tag>
          <template v-if="x.loggedIn">
            <n-button size="small" :loading="busy === 'si-dev:' + x.site" @click="siShow(x)">{{ siDevs[x.site] ? '收起设备' : '名下设备' }}</n-button>
            <n-button text size="small" @click="siLogout(x)">退出</n-button>
          </template>
          <n-button v-else size="small" type="primary" secondary @click="siAsk(x)">登录</n-button>
          <n-button text size="small" @click="siRemove(x)">移除</n-button>
        </div>
        <div v-if="siForm && siForm.site === x.site" class="sub form">
          <n-input v-model:value="siForm.username" size="small" placeholder="账号" :input-props="{ spellcheck: false, autocomplete: 'off', autocapitalize: 'off' }" />
          <n-input v-model:value="siForm.password" size="small" type="password" placeholder="密码" @keydown.enter="siLogin" />
          <n-input v-if="siForm.reg" v-model:value="siForm.invite" size="small" placeholder="那一家给的邀请码" :input-props="{ spellcheck: false }" @keydown.enter="siLogin" />
          <n-button size="small" type="primary" :loading="busy === 'si-login'" @click="siLogin">{{ siForm.reg ? '注册并登录' : '登录' }}</n-button>
          <n-button size="small" text @click="siForm.reg = !siForm.reg">{{ siForm.reg ? '已有账号，直接登录' : '没有账号，用邀请码注册' }}</n-button>
        </div>
        <div v-if="siDevs[x.site]" class="sub">
          <div v-if="!siDevs[x.site].length" class="muted">这个账号名下还没有设备</div>
          <div v-for="d in siDevs[x.site]" :key="d.id" class="dev">
            <span class="grow body"><b>{{ d.name || d.id }}</b><small class="sel-text">{{ fmtId(d.id) }}@{{ x.site }}</small></span>
            <n-tag size="small" round :bordered="false" :type="d.online ? 'success' : 'default'">{{ d.online ? '在线' : '离线' }}</n-tag>
            <n-button size="small" :disabled="!d.online" @click="siConnect(x, d)">远程控制</n-button>
          </div>
        </div>
      </div>
      <div v-if="!sites.length" class="none">还没有添加别家站点。在首页连过一次“设备码@站点”，那一家也会自动记在这里。</div>

      <div class="add">
        <n-input v-model:value="siAddr" size="small" placeholder="站点地址，例如 desk.example.com 或 192.168.1.10:8765" :input-props="{ spellcheck: false, autocapitalize: 'off' }" @keydown.enter="siAdd" />
        <n-button size="small" :loading="busy === 'si-add'" @click="siAdd">添加站点</n-button>
      </div>
      <p class="err" :class="{ 'ok-msg': siMsg.ok }">{{ siMsg.text }}</p>
    </n-card>

    <!-- 高级 -->
    <div class="sec">高级<small>自己架了服务器才用得着</small></div>

    <n-card>
      <div class="fold" @click="open.sx = !open.sx">
        <span class="grow body"><b>让这台电脑同时在其他服务器上线</b><small>那边的用户也能找到并连接它</small></span>
        <span class="muted">{{ sxSum }}</span><span class="chev" :class="{ on: open.sx }">›</span>
      </div>
      <div v-if="open.sx" class="sub">
        <div class="muted">除了上面的主服务器，这台电脑还可以在别的 SuperDesk 服务器上注册（比如自己架的一台）。不管从哪边来，都要输这台电脑的验证码或固定密码。</div>
        <div v-for="r in sxRows" :key="r.server" class="dev">
          <span class="grow body"><b class="sel-text">{{ bare(r.server) }}</b><small v-if="sxOf(r).message">{{ sxOf(r).message }}</small><small v-else-if="sxOf(r).id" class="sel-text">在这一家的设备码 {{ fmtId(sxOf(r).id) }}</small></span>
          <n-tag size="small" round :bordered="false" :type="(SX[sxOf(r).state] || SX.connecting)[1]">{{ (SX[sxOf(r).state] || SX.connecting)[0] }}</n-tag>
          <n-button text size="small" :disabled="busy === 'sx'" @click="sxRemove(r)">移除</n-button>
        </div>
        <div class="add">
          <n-input v-model:value="sxNew.server" size="small" placeholder="服务器地址，例如 ws://example.com:8765" :input-props="{ spellcheck: false, autocapitalize: 'off' }" />
          <n-input v-model:value="sxNew.key" size="small" type="password" show-password-on="click" placeholder="接入密钥（那台服务器要求时才填）" :input-props="{ autocomplete: 'off' }" @keydown.enter="sxAdd" />
          <n-button size="small" :loading="busy === 'sx'" @click="sxAdd">添加</n-button>
        </div>
        <div class="row" style="margin-top:6px"><p class="err grow" style="margin:0" :class="{ 'ok-msg': sxMsg.ok }">{{ sxMsg.text }}</p><n-button v-if="sxRows.length" text size="small" @click="sxLoad(false)">刷新状态</n-button></div>
      </div>
    </n-card>

    <n-card>
      <div class="fold" @click="open.ice = !open.ice">
        <span class="grow body"><b>自己的打洞 / 中继服务器</b><small>在服务器给的之外再用这些（STUN / TURN）</small></span>
        <span class="muted">{{ iceSum }}</span><span class="chev" :class="{ on: open.ice }">›</span>
      </div>
      <div v-if="open.ice" class="sub">
        <div class="muted">不填就只用服务器给的。填了的话，本机被别人连、本机去连别人时都会用上（标准的 STUN / TURN 服务器，比如自己架的 coturn）。</div>
        <n-input v-model:value="iceText" type="textarea" style="margin-top:8px" :autosize="{ minRows: 2, maxRows: 6 }" placeholder="一行一条，例如：&#10;stun:stun.example.com:3478&#10;turn:turn.example.com:3478 用户名 口令" :input-props="{ spellcheck: false }" />
        <p class="err" :class="{ 'ok-msg': iceMsg.ok }">{{ iceMsg.text }}</p>
        <n-button size="small" :loading="busy === 'ice'" @click="iceSave">保存</n-button>
      </div>
    </n-card>
  </section>
</template>

<style scoped>
.body{min-width:0}
.body b{display:block;font-weight:600;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.body small,.why{display:block;color:var(--muted);font-size:12px;line-height:1.4;margin-top:1px}
/* 账号 */
.who{display:flex;align-items:center;gap:14px;flex-wrap:wrap}
.who .body{flex:1 1 220px}
.av{background:rgba(163,41,49,.18);color:#E0777C;font-weight:700;font-size:19px;flex:none}
.av.off{background:var(--card2);color:var(--muted)}
.nm{display:flex;align-items:center;gap:8px}
.nm b{font-size:16px}
.acts{display:flex;gap:8px;flex-wrap:wrap}
.line{display:flex;align-items:center;gap:10px;flex-wrap:wrap;margin-top:14px;padding-top:12px;border-top:1px solid var(--line)}
.lab{color:var(--muted);font-size:12.5px}
.line code{font:13px var(--mono)}
.why{margin:0}
/* 展开的那一块（改密码、换服务器、登录表单、名下设备） */
.sub{margin-top:10px;padding:12px;border-radius:9px;background:var(--card2)}
.sub .fl:first-child{margin-top:0}
.fl{display:flex;flex-direction:column;gap:4px;margin-top:10px;font-size:12.5px;color:var(--muted);max-width:420px}
.form{display:flex;gap:8px;flex-wrap:wrap;align-items:center}
.form .n-input{width:150px}
/* 一家站点 */
.item{padding:12px 0;border-bottom:1px solid var(--line)}
.head,.dev{display:flex;align-items:center;gap:10px;flex-wrap:wrap}
.head .body,.dev .body{flex:1 1 180px}
.dev{padding:7px 0}
.ic{flex:none;width:32px;height:32px;border-radius:9px;background:var(--card2);color:var(--muted);font-weight:700;display:flex;align-items:center;justify-content:center}
.none{color:var(--muted);font-size:12.5px;padding:14px 0 4px}
.add{display:flex;gap:8px;margin-top:12px;flex-wrap:wrap}
.add .n-input{flex:1 1 200px}
/* 高级：点标题展开 */
.fold{display:flex;align-items:center;gap:10px;cursor:pointer}
.chev{color:var(--muted);font-size:18px;line-height:1;transition:transform .15s}
.chev.on{transform:rotate(90deg)}
</style>
