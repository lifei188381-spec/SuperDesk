<script>
// 壁纸缓存在模块里，切换设备（组件重建）时还在
import { reactive } from 'vue';
import { st as gst, loggedIn as gLogged, invoke as ginv } from '../store';
export const wallCache = reactive(new Map());
let wallWarm = false;
// 启动后把各台设备的壁纸预先取好（有磁盘缓存的几乎不花时间），切换设备时就能立刻显示；之后每分钟再看一遍
export async function warmWalls() {
  if (wallWarm || !gLogged.value || !gst.t) return; wallWarm = true;
  for (const d of gst.t.devices) {
    if (!d.wp || (wallCache.get(d.id) || {}).wp === d.wp) continue;
    try { const r = await ginv('wall_get', { id: d.id, wp: d.wp }); if (r && r.data) wallCache.set(d.id, { wp: d.wp, data: r.data }); } catch (e) {}
  }
  setTimeout(() => { wallWarm = false; }, 60000);
}
</script>

<script setup>
// 设备卡片：对方的桌面壁纸做底，名称和状态浮在左上角，中间下方是“进入桌面”，鼠标移上去其余功能从它身上散开
import { ref, reactive, computed, watch, onMounted, onBeforeUnmount, nextTick } from 'vue';
import { NButton } from 'naive-ui';
import OsIcon from './OsIcon.vue';
import { st, loggedIn, selfId, invoke, call, refreshTunnels } from '../store';
import { openDlg, openRemote, openFiles, askPass } from '../devices';
import { toast } from '@/common/theme';
import { fmtCode, ago, OSFULL } from '@/common/fmt';
import TunnelList from './TunnelList.vue';
import WolSetup from '@/common/WolSetup.vue';

const props = defineProps({ d: { type: Object, required: true } });
const d = computed(() => props.d);
const isSelf = computed(() => d.value.id === selfId.value);
const can = computed(() => d.value.online && !isSelf.value);
const kind = computed(() => (d.value.mine ? '同账号' : d.value.tag ? d.value.tag : d.value.admin ? '管理员可见' : '凭设备码访问'));
const info = computed(() => {
  void st.t; // 跟着轮询刷新“几分钟前”
  const x = d.value, line = [fmtCode(x.id)];
  if (x.lan) line.push(x.lan);
  line.push(kind.value);
  if (x.last) line.push('上次连接 ' + ago(x.last)); else if (!x.online && x.seen) line.push('最后在线 ' + ago(x.seen));
  return line.join('  ·  ');
});
// 名字后面 ⓘ 里的补充信息：卡片上已经写着的（设备码、内网地址、归属）不再重复；改了备注名的，在这里给出设备自己的名字
const tipRows = computed(() => {
  const x = d.value;
  const rows = [];
  if (x.remark && x.remark !== x.name) rows.push(['设备名', x.name]);
  rows.push(['系统', OSFULL[x.platform] || '未知'], ['客户端版本', x.version || '—']);
  if (x.pub) rows.push(['公网出口', x.pub]);
  if (x.via) rows.push(['上线方式', '经 ' + x.via + ' 桥接']);
  if (x.fp) rows.push(['身份指纹', x.fp]);
  rows.push(['上次连接', x.last ? new Date(x.last).toLocaleString() : '—']);
  if (!x.online && x.seen) rows.push(['最后在线', new Date(x.seen).toLocaleString()]);
  return rows;
});

// ---------- 备注名：输入框宽度跟着文字走，在线状态紧跟在名字后面 ----------
const nameIn = ref(null), name = ref(d.value.remark || d.value.name), editing = ref(false);
watch(() => d.value.remark || d.value.name, (v) => { if (!editing.value) name.value = v; });
const nameW = computed(() => { const t = name.value || d.value.name || ''; let w = 0; for (const ch of t) w += ch.charCodeAt(0) > 255 ? 1 : 0.62; return `calc(${Math.max(w, 2).toFixed(2)}em + 16px)`; });
async function saveName() {
  editing.value = false;
  const x = d.value, v = name.value.trim();
  if (v === (x.remark || x.name)) return;
  await invoke('book_set', { id: x.id, patch: { name: x.name, platform: x.platform, remark: v && v !== x.name ? v : null } });
  toast(v && v !== x.name ? '备注名已保存' : '已恢复为设备自己的名字'); refreshTunnels();
}
async function reTrust() {
  await invoke('ident_forget', { id: d.value.id });
  toast('已清除记住的身份，下次连接时重新记住');
}
function nameKey(e) {
  if (e.key === 'Enter') e.target.blur();
  if (e.key === 'Escape') { name.value = d.value.remark || d.value.name; editing.value = false; nextTick(() => e.target.blur()); }
}

// ---------- 底图：优先用对方的桌面壁纸；没有壁纸的退回显示最后一帧画面 ----------
const img = ref(''), when = ref('');
let thumbAt = 0, wallBusy = '', timer = null;
function loadBg() {
  if (watching.value || !loggedIn.value) return;
  const x = d.value, id = x.id;
  if (x.wp) {
    const c = wallCache.get(id);
    if (c && c.wp === x.wp) { img.value = c.data; when.value = ''; }
    else if (wallBusy !== id + x.wp) {
      wallBusy = id + x.wp;
      invoke('wall_get', { id, wp: x.wp }).then((r) => { if (r && r.data) { wallCache.set(id, { wp: x.wp, data: r.data }); if (d.value.id === id) img.value = r.data; } }).catch(() => {}).finally(() => setTimeout(() => (wallBusy = ''), 5000));
    }
  } else if (!isSelf.value && Date.now() - thumbAt > 30000) {
    thumbAt = Date.now();
    call({ type: 'thumb-get', device: id }).then((r) => {
      if (d.value.id !== id || watching.value) return;
      img.value = r ? r.data : ''; when.value = r ? '最后画面 · ' + ago(r.at) : '';
    }).catch(() => {});
  } else if (isSelf.value) { img.value = ''; when.value = ''; }
}

// ---------- 进入桌面 + 散开的四个功能 ----------
const fan = ref(false);
const run = async (fn) => { try { await fn(); } catch (e) { toast(e); } refreshTunnels(); };
const popout = () => openRemote(d.value, 'office', false, false).then((ok) => ok && stopWatch());
const SVG = (p) => `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${p}</svg>`;
const FAN = [
  ['页内预览', SVG('<path d="M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/>'), () => startWatch()],
  ['观看模式', SVG('<rect x="3" y="5" width="18" height="12" rx="2"/><path d="M10 9l5 2.5-5 2.5z" fill="currentColor"/><path d="M8 21h8"/>'), () => openRemote(d.value, 'office', true, false).then((ok) => ok && stopWatch())],
  ['游戏模式', SVG('<rect x="2" y="7" width="20" height="11" rx="5"/><path d="M7 11v3M5.5 12.5h3M15.5 11.5h.01M18 13.5h.01"/>'), () => openRemote(d.value, 'game', false, false).then((ok) => ok && stopWatch())],
  ['文件传输', SVG('<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><path d="M9 13h6M13 11l2 2-2 2"/>'), () => openFiles(d.value)],
];

// 远程开机：由手动绑定（测试通过）的代发设备发开机信号。接口 call({ type: 'wake', device }) → { relays: [名字], macs }
const waking = ref(false), wolShow = ref(false);
const wolOk = computed(() => d.value.mine || d.value.admin);
async function wake() {
  waking.value = true;
  try { const r = await call({ type: 'wake', device: d.value.id }); toast('已经让“' + r.relays.join('、') + '”发出开机信号，稍等一两分钟看设备是否上线'); }
  catch (e) { toast('开机失败：' + String(e).replace(/^Error:\s*/, '')); }
  setTimeout(() => { waking.value = false; }, 5000);
}
// 远程终端（独立窗口 term.html）：对方在线、不是本机才能开；权限由对方电脑自己把关（设置、同意弹窗）
async function openTerm() {
  const x = d.value;
  const go = () => invoke('open_term', { device: x.id, name: x.remark || x.name }).catch((e) => toast(e));
  if (!x.pass) return askPass(x, go);
  await go();
}

// 散开的位置：沿一段椭圆弧均匀排开，按钮多了弧也跟着变宽（以后加按钮只要往 FAN 里加一项）
// 预览卡片小（窗口窄）时，弧的半径和按钮一起按比例缩小，免得按钮顶到标题上、伸出卡片外。按 640×360 算 1 倍，最小缩到一半
const pk = ref(1);
let pvObs = null;
const fanPos = (i) => {
  const k = pk.value, n = FAN.length, rx = (n > 4 ? 175 + (n - 4) * 30 : 175) * k, a = (n === 1 ? 90 : 160 - (140 * i) / (n - 1)) * Math.PI / 180;
  return { '--tx': Math.round(rx * Math.cos(a)) + 'px', '--ty': -Math.round((20 + 88 * Math.sin(a)) * k) + 'px', '--dl': i * 0.04 + 's' };
};

// ---------- 页内预览：只看不操作、低码率；双击弹出正式的远控窗口 ----------
const pv = ref(null), watching = ref(false);
let frame = null, helloTimer = null;
async function startWatch() {
  const x = d.value;
  if (watching.value || !x.online || isSelf.value) return;
  if (!x.pass) return askPass(x, () => startWatch());
  let p; try { p = await invoke('embed_params', { device: x.id }); } catch (e) { return toast(e); }
  const f = document.createElement('iframe');
  f.name = JSON.stringify(p.embed);   // 连接参数放在 name 里交给里面的页面，不经过网络
  f.allow = 'autoplay'; f.src = p.url;
  frame = f; watching.value = true; st.watching = true; pv.value.append(f);
  // 有的系统不让在页面里嵌入服务器的画面：5 秒没等到里面的页面报到，就改用独立窗口观看
  helloTimer = setTimeout(() => {
    if (frame !== f) return;
    stopWatch(); toast('这台电脑上不能在页面里预览，已改用窗口观看');
    invoke('open_remote', { device: x.id, name: x.remark || x.name, mode: 'office', view: true, files: false, pass: null }).catch((e) => toast(e));
  }, 5000);
}
function stopWatch() {
  clearTimeout(helloTimer);
  if (!frame) return;
  frame.remove(); frame = null; watching.value = false; st.watching = false;
  thumbAt = Date.now() - 27000;   // 3 秒后取刚才留下的最后一帧
}
function onMsg(e) {
  if (!frame || e.source !== frame.contentWindow || !e.data) return;
  if (e.data.sd === 'hello') clearTimeout(helloTimer);
  if (e.data.sd === 'popout') popout().catch((x) => toast(x));
}

const showTn = computed(() => (d.value.mine || d.value.tag || d.value.admin) && !isSelf.value);
// 无线副屏的主电脑：Mac（每块副屏一块扩展屏）、Windows（虚拟屏驱动，同一时间一块）
const isMacHost = computed(() => d.value.platform === 'darwin' || d.value.platform === 'win32');
const isWinHost = computed(() => d.value.platform === 'win32');
const extList = ref([]), extBusy = ref(false);
async function loadExtList() {
  if (!isSelf.value || !isMacHost.value || !loggedIn.value) { extList.value = []; return; }
  try { const r = await call({ type: 'ext-list' }); if (Array.isArray(r)) extList.value = r; } catch (e) {}
}
// 连副屏要先输它屏幕上显示的验证码（服务器核对）：证明发起的人看得见那块屏
const extAsk = ref(null), extCode = ref(''), extErr = ref(''), extCodeEl = ref(null);
function pairExt(x, opts) {
  extAsk.value = { x, opts };
  extCode.value = '';
  extErr.value = '';
  nextTick(() => { try { extCodeEl.value && extCodeEl.value.focus(); } catch (e) {} });
}
const onExtCode = (e) => { extCode.value = String(e.target.value || '').replace(/\D/g, '').slice(0, 6); e.target.value = extCode.value; };
async function confirmExt() {
  const a = extAsk.value;
  if (!a || extBusy.value) return;
  if (extCode.value.length !== 6) { extErr.value = '验证码是 6 位数字'; return; }
  const { x, opts } = a;
  extBusy.value = true;
  try {
    await call({ type: 'ext-pair', targetExtId: x.id, hostDeviceId: d.value.id, code: extCode.value, pos: opts?.pos || 'right', align: typeof opts?.align === 'number' ? opts.align : 0.5, rot: opts?.rot || 'land' });
    extAsk.value = null;
    toast(`已向「${x.name}」发起副屏连接`);
    setTimeout(loadExtList, 800);
  } catch (e) { extErr.value = String((e && e.message) || e); extCode.value = ''; }
  finally { extBusy.value = false; }
}
async function ctrlExt(x, opts) {
  try {
    await call({ type: 'ext-ctrl', targetExtId: x.id, action: opts.action, pos: opts.pos || '', align: opts.align, rot: opts.rot || '' });
    if (opts.action === 'disconnect') toast(`已断开「${x.name}」`);
    setTimeout(loadExtList, 500);
  } catch (e) { toast(e); }
}
// 副屏列表里每块屏的摆放：放在主屏哪一侧、横屏还是竖屏。没连上时只记在本地，连接时带过去；连着时改了立刻下发
const EXT_POS = [['right', '右侧'], ['left', '左侧'], ['top', '上方'], ['bottom', '下方']];
const extPos = reactive({}), extRot = reactive({});
const posOf = (x) => extPos[x.id] || x.pos || 'right';
const rotOf = (x) => extRot[x.id] || (x.rot === 'land' || x.rot === 'port' ? x.rot : (Number(x.w) || 0) >= (Number(x.h) || 0) ? 'land' : 'port');
const extOpts = (x) => ({ pos: posOf(x), align: typeof x.align === 'number' ? x.align : 0.5, rot: rotOf(x) });
const extRes = (x) => {
  const a = Number(x.w) || 0, b = Number(x.h) || 0;
  if (!a || !b) return '';
  return rotOf(x) === 'land' ? `${Math.max(a, b)}×${Math.min(a, b)}` : `${Math.min(a, b)}×${Math.max(a, b)}`;
};
function setExtPos(x, v) { extPos[x.id] = v; if (x.busy) ctrlExt(x, { action: 'update', ...extOpts(x) }); }
function flipExt(x) { extRot[x.id] = rotOf(x) === 'land' ? 'port' : 'land'; if (x.busy) ctrlExt(x, { action: 'update', ...extOpts(x) }); }
onMounted(() => {
  pvObs = new ResizeObserver(([e]) => {
    const { width, height } = e.contentRect;
    if (width > 0) pk.value = Math.round(Math.max(0.5, Math.min(1, width / 640, height / 360)) * 100) / 100;
  });
  if (pv.value) pvObs.observe(pv.value);
  window.addEventListener('message', onMsg); loadBg(); warmWalls(); loadExtList(); timer = setInterval(() => { loadBg(); warmWalls(); loadExtList(); }, 2000); });
onBeforeUnmount(() => { pvObs?.disconnect(); window.removeEventListener('message', onMsg); clearInterval(timer); stopWatch(); });
watch(() => [d.value.wp, wallCache.get(d.value.id)], () => loadBg());
</script>

<template>
  <div>
    <div ref="pv" class="pv" :class="{ dis: !can && !isSelf, fanopen: fan }" :style="{ '--k': pk }">
      <img v-if="img && !watching" :src="img">
      <div class="shade"></div>
      <div v-show="!watching" class="ptop">
        <div class="grow" style="min-width:0">
          <div class="pname">
            <OsIcon :platform="d.platform" style="margin-right:7px" />
            <input ref="nameIn" v-model="name" class="tin" maxlength="40" title="点这里改备注名" :placeholder="d.name" :style="{ width: nameW }" @focus="editing = true" @change="saveName" @blur="editing = false" @keydown="nameKey">
            <span class="tipi" tabindex="0" aria-label="设备信息">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 7.5v.01"/></svg>
              <div class="pop tpop">
                <div v-for="r in tipRows" :key="r[0]" class="pr"><span>{{ r[0] }}</span><span>{{ r[1] }}</span></div>
              </div>
            </span>
            <span class="pill" :class="{ ok: d.online && !d.unk }">{{ isSelf ? '本机' : d.unk ? '状态未知' : d.online ? '在线' : '离线' }}</span>
          </div>
          <div class="info">{{ info }}</div>
        </div>
        <span class="more" tabindex="0" title="更多操作" aria-label="更多操作">⋮
          <div class="pop acts">
            <n-button size="small" block @click="openDlg(d)">{{ d.mine ? '备注 / 访问密码' : '分组 / 访问密码' }}</n-button>
            <n-button size="small" block :disabled="!can" @click="openTerm">远程终端</n-button>
            <n-button v-if="wolOk" size="small" block @click="wolShow = true">远程开机设置{{ d.wolRelay ? '（经 ' + d.wolRelay + '）' : '' }}</n-button>
            <n-button v-if="d.fp" size="small" block title="对方重装或重置过客户端后，文件、终端、端口转发会提示“身份密钥变了”。先核对名字后面 ⓘ 里的身份指纹，再点这里，下次连接重新记住" @click="reTrust">重新信任这台设备的身份</n-button>
          </div>
        </span>
      </div>
      <span v-if="!can && !watching" class="hint">{{ isSelf ? '这是本机' : '设备离线' }}</span>
      <button v-if="d.wol && !d.online && !isSelf && !watching" class="wake" :disabled="waking" title="让绑定的代发设备发开机信号（这台电脑要开启网络唤醒）" @click.stop="wake">远程开机（经 {{ d.wolRelay }}）</button>
      <span v-if="when && img && !watching" class="when">{{ when }}</span>
      <div v-if="can && !watching" class="enter" :class="{ open: fan }" @mouseleave="fan = false">
        <div class="fan">
          <button v-for="(b, i) in FAN" :key="b[0]" :style="fanPos(i)" @click="fan = false; run(b[2])"><i v-html="b[1]"></i><span>{{ b[0] }}</span></button>
        </div>
        <button class="go" @mouseenter="fan = true" @click="fan = false; run(popout)">进入桌面<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 12h15M13 6l6 6-6 6"/></svg></button>
      </div>
      <button v-if="watching" class="stop" @click.stop="stopWatch">停止观看</button>
    </div>
    <wol-setup v-model:show="wolShow" :device="d" :call="call" />
    <div v-if="extAsk" class="ext-ask" @click.self="extAsk = null" @keydown.esc="extAsk = null">
      <form class="ext-ask-card" @submit.prevent="confirmExt">
        <b>连接副屏「{{ extAsk.x.name }}」</b>
        <p class="muted">输入那块屏幕上显示的 6 位验证码。副屏只能在同一个局域网里用。</p>
        <input ref="extCodeEl" class="ext-code" :value="extCode" inputmode="numeric" autocomplete="off" maxlength="6" placeholder="000000" @input="onExtCode">
        <p v-if="extErr" class="ext-err">{{ extErr }}</p>
        <div class="ext-ask-bt">
          <n-button size="small" @click="extAsk = null">取消</n-button>
          <n-button size="small" type="primary" attr-type="submit" :loading="extBusy" :disabled="extCode.length !== 6">连接</n-button>
        </div>
      </form>
    </div>
    <div v-if="isSelf" class="ext-box">
      <div class="ext-hd">
        <b>无线副屏</b>
        <span v-if="!isMacHost || !loggedIn" class="pill" :class="{ ok: isMacHost }">{{ isMacHost ? '未登录' : '暂不支持这个系统' }}</span>
        <span class="grow"></span>
        <n-button v-if="isMacHost && loggedIn" size="tiny" quaternary @click="loadExtList">刷新</n-button>
      </div>
      <div v-if="!isMacHost" class="muted" style="line-height:1.6">无线副屏的主电脑目前支持 macOS 和 Windows 10 / 11。</div>
      <div v-else-if="!loggedIn" class="muted" style="line-height:1.6">请先在左侧登录你的账号，之后在副屏设备的浏览器里登录同一账号并点「作为副屏使用」，它就会出现在这里。</div>
      <div v-else-if="!extList.length" class="muted" style="line-height:1.6">还没有可用的副屏。在平板 / 手机 / 另一台电脑的浏览器里登录同一账号，点「作为副屏使用」。</div>
      <div v-if="isWinHost && loggedIn" class="muted" style="line-height:1.6;margin-bottom:6px">Windows 用虚拟屏驱动做副屏（首次连接会自动安装），同一时间只能接一块。</div>
      <!-- 列表自己写全条件，不用 v-else：上面那行 Windows 说明是独立的 v-if，v-else 会挂到它身上，Windows 上列表就永远不显示 -->
      <div v-if="isMacHost && loggedIn && extList.length" class="ext-list">
        <div v-for="x in extList" :key="x.id" class="ext-item">
          <div class="ext-info">
            <b><span class="ext-dot" :class="{ on: x.busy }"></span>{{ x.name }}</b>
            <span class="muted">{{ x.busy ? '已连接' : '等待连接' }}{{ extRes(x) ? ' · ' + extRes(x) : '' }}</span>
          </div>
          <div class="ext-acts">
            <select class="ext-sel" :value="posOf(x)" title="这块副屏放在主屏的哪一侧" @change="setExtPos(x, $event.target.value)">
              <option v-for="o in EXT_POS" :key="o[0]" :value="o[0]">{{ o[1] }}</option>
            </select>
            <n-button size="small" title="切换横屏 / 竖屏" @click="flipExt(x)">{{ rotOf(x) === 'land' ? '横屏' : '竖屏' }}</n-button>
            <n-button v-if="!x.busy" size="small" type="primary" :disabled="extBusy" @click="pairExt(x, extOpts(x))">连接</n-button>
            <n-button v-else size="small" @click="ctrlExt(x, { action: 'disconnect' })">断开</n-button>
          </div>
        </div>
      </div>
    </div>
    <tunnel-list v-if="showTn" :d="d" />
    <div v-else-if="!isSelf" class="muted" style="margin-top:16px">只有同账号的设备、或加了分组的设备才能开端口隧道。点右上角“⋮”里的“分组 / 访问密码”给它加一个分组即可。</div>
  </div>
</template>

<style scoped>
.pv{position:relative;background:linear-gradient(135deg,#1c2430,#2b3a4d);border-radius:14px;overflow:hidden;aspect-ratio:16/9;max-height:62vh;width:100%;border:1px solid var(--line)}
.pv img,.pv :deep(iframe){position:absolute;inset:0;width:100%;height:100%;border:0}
.pv img{object-fit:cover;transition:filter .3s,transform .3s}
.pv :deep(iframe){z-index:4;background:#000}
.shade{position:absolute;inset:0;background:linear-gradient(180deg,rgba(0,0,0,.42) 0%,rgba(0,0,0,0) 26%,rgba(0,0,0,0) 55%,rgba(0,0,0,.38) 100%);pointer-events:none}
/* 鼠标移到“进入桌面”上：底图虚化压暗，把散开的按钮衬出来；离线的设备一直是虚化的（本机不虚化） */
.pv.fanopen img{filter:blur(9px) brightness(.82);transform:scale(1.06)}
.pv.dis img{filter:blur(9px) grayscale(.5) brightness(.75);transform:scale(1.06)}
.ptop{position:absolute;left:16px;right:14px;top:12px;z-index:5;display:flex;gap:10px;align-items:flex-start}
.pname{display:flex;align-items:center;gap:6px;min-width:0}
.tin{flex:0 1 auto;min-width:3em;max-width:100%;border:1px solid transparent;background:none;font:inherit;font-weight:650;font-size:18px;padding:1px 6px;margin:0 0 0 -7px;border-radius:6px;color:#fff;text-shadow:0 1px 6px rgba(0,0,0,.45);outline:none}
.ext-box{margin-top:16px;padding:14px 16px;border-radius:12px;border:1px solid var(--line);background:var(--card, rgba(255,255,255,.03));display:flex;flex-direction:column;gap:8px}
.ext-hd{display:flex;align-items:center;gap:8px;font-size:14px}
.ext-ask{position:fixed;inset:0;z-index:50;display:grid;place-items:center;background:rgba(0,0,0,.5);padding:16px}
.ext-ask-card{width:min(340px,100%);display:flex;flex-direction:column;gap:10px;padding:18px;border-radius:14px;border:1px solid var(--line);background:var(--bg2, #1b1f27);box-shadow:0 14px 40px rgba(0,0,0,.6)}
.ext-ask-card b{font-size:15px}
.ext-ask-card p{margin:0;font-size:12.5px;line-height:1.6}
.ext-code{width:100%;box-sizing:border-box;padding:10px 12px;border-radius:10px;border:1px solid var(--line);background:rgba(0,0,0,.25);color:inherit;font:600 24px var(--mono);letter-spacing:8px;text-align:center;outline:none}
.ext-code:focus{border-color:var(--brand, #A32931)}
.ext-err{color:#ff8a8a}
.ext-ask-bt{display:flex;justify-content:flex-end;gap:8px;margin-top:2px}
.ext-sel{padding:3px 8px;border-radius:6px;border:1px solid var(--line);background:rgba(0,0,0,.22);color:inherit;font-size:12px}
.ext-list{display:flex;flex-direction:column;gap:8px}
.ext-item{display:flex;align-items:center;justify-content:space-between;gap:10px;padding:9px 12px;border-radius:9px;border:1px solid var(--line);background:rgba(255,255,255,.03)}
.ext-info{display:flex;flex-direction:column;gap:2px;min-width:0}
.ext-info b{font-size:13px;display:flex;align-items:center;gap:7px;min-width:0}
.ext-dot{flex:none;width:8px;height:8px;border-radius:50%;background:#adb5bd}
.ext-dot.on{background:#40c057}
.ext-acts{flex:none;display:flex;align-items:center;gap:6px;flex-wrap:wrap;justify-content:flex-end}
.ext-info span{font-size:12px}
.tin:hover{border-color:rgba(255,255,255,.35)}
.tin:focus{background:rgba(0,0,0,.35);border-color:rgba(255,255,255,.6)}
.tin::placeholder{color:rgba(255,255,255,.6)}
.pill{flex:none;display:inline-flex;align-items:center;gap:6px;background:rgba(0,0,0,.55);color:#fff;border-radius:12px;padding:2px 10px 2px 8px;font-size:12px;backdrop-filter:blur(4px)}
.pill::before{content:"";width:8px;height:8px;border-radius:50%;background:#adb5bd}
.pill.ok::before{background:#40c057}
.info{color:rgba(255,255,255,.85);font:12px var(--mono);white-space:nowrap;overflow:hidden;text-overflow:ellipsis;text-shadow:0 1px 4px rgba(0,0,0,.5);user-select:text;-webkit-user-select:text}
.more{position:relative;flex:none;outline:none;width:28px;height:28px;border-radius:50%;display:flex;align-items:center;justify-content:center;font-size:18px;color:#fff;background:rgba(0,0,0,.35);cursor:default}
.more:hover{background:rgba(0,0,0,.6)}
.pop{display:none;position:absolute;right:0;top:calc(100% + 6px);z-index:7;background:var(--card);border:1px solid var(--line);border-radius:10px;box-shadow:0 8px 24px rgba(0,0,0,.4);padding:10px 14px;min-width:270px;font-size:12.5px;color:var(--fg);cursor:auto}
.more:hover .pop,.more:focus-within .pop{display:block}
.pop.acts{min-width:200px;padding:8px;display:none;flex-direction:column;gap:6px}
.more:hover .pop.acts,.more:focus-within .pop.acts{display:flex}
.pop.acts :deep(.n-button){margin:0}
/* 名字后面的 ⓘ：悬停或点按（取得焦点）时弹出补充信息，点别处收起 */
.tipi{flex:none;width:20px;height:20px;display:flex;align-items:center;justify-content:center;color:rgba(255,255,255,.8);border-radius:50%;cursor:default;outline:none}
.tipi svg{width:17px;height:17px}
.tipi:hover,.tipi:focus{color:#fff}
/* 弹层挂在整个标题区（.ptop）左下，不跟着名字长短跑到卡片外面；上沿多垫一截，鼠标从 ⓘ 移下来经过副标题时不收起 */
.tpop{left:-4px;right:auto;min-width:240px;max-width:min(340px,100%)}
.tpop::before{top:-34px;height:34px}
.tipi:hover .tpop,.tipi:focus .tpop,.tipi:focus-within .tpop{display:block}
.tpop .pr span:last-child{overflow:hidden;text-overflow:ellipsis}
.pop::before{content:"";position:absolute;left:0;right:0;top:-8px;height:8px}
.pr{display:flex;justify-content:space-between;gap:18px;padding:2px 0;white-space:nowrap;user-select:text;-webkit-user-select:text}
.pr span:first-child{color:var(--muted)}
.hint{position:absolute;left:50%;top:50%;transform:translate(-50%,-50%);z-index:2;color:#fff;font-size:15px;background:rgba(0,0,0,.5);padding:8px 18px;border-radius:18px;pointer-events:none}
.wake{position:absolute;bottom:16px;left:50%;transform:translateX(-50%);z-index:6;background:var(--accent,#A32931);color:#fff;border:0;padding:7px 18px;font:inherit;font-size:13.5px;border-radius:16px;cursor:pointer}
.wake:disabled{opacity:.55;cursor:default}
.stop{position:absolute;top:10px;right:12px;z-index:6;background:rgba(0,0,0,.6);color:#fff;border:0;padding:5px 12px;font:inherit;font-size:12.5px;border-radius:14px;cursor:pointer}
.when{position:absolute;left:14px;bottom:10px;z-index:1;color:#e9ecef;font-size:11.5px;background:rgba(0,0,0,.45);padding:2px 8px;border-radius:8px;pointer-events:none}
/* “进入桌面”和从它身上散开的功能按钮。.enter 这一块是悬停的范围：按钮散开后鼠标往上移过去不会收回 */
.enter{position:absolute;left:50%;bottom:9%;transform:translateX(-50%);width:calc(460px * var(--k,1));max-width:96%;height:calc(190px * var(--k,1));z-index:3;display:flex;align-items:flex-end;justify-content:center;pointer-events:none}
.enter.open{pointer-events:auto}
.go{pointer-events:auto;display:flex;align-items:center;gap:calc(10px * var(--k,1));border:0;background:none;color:#fff;font:inherit;font-size:max(15px, calc(22px * var(--k,1)));font-weight:600;letter-spacing:1px;padding:calc(10px * var(--k,1)) calc(22px * var(--k,1));border-radius:26px;text-shadow:0 2px 10px rgba(0,0,0,.5);cursor:pointer;transition:background .2s}
.go svg{width:.9em;height:.9em;transition:transform .2s}
.enter.open .go,.go:hover{background:rgba(255,255,255,.2);backdrop-filter:blur(6px)}
.enter.open .go svg{transform:translateX(5px)}
.fan{position:absolute;left:50%;bottom:8px;width:0;height:0}
.fan button{position:absolute;left:0;bottom:0;width:calc(88px * var(--k,1));margin-left:calc(-44px * var(--k,1));display:flex;flex-direction:column;align-items:center;gap:calc(6px * var(--k,1));border:0;background:none;color:#fff;font:inherit;font-size:max(11px, calc(12.5px * var(--k,1)));white-space:nowrap;padding:0;opacity:0;cursor:pointer;transform:translate(0,0) scale(.3);transition:transform .32s cubic-bezier(.2,.9,.3,1.35),opacity .18s;text-shadow:0 1px 5px rgba(0,0,0,.6)}
.fan button i{width:calc(48px * var(--k,1));height:calc(48px * var(--k,1));border-radius:50%;background:rgba(255,255,255,.22);border:1px solid rgba(255,255,255,.35);display:flex;align-items:center;justify-content:center;backdrop-filter:blur(8px);transition:background .15s,transform .15s}
.fan button i :deep(svg){width:calc(22px * var(--k,1));height:calc(22px * var(--k,1))}
.fan button:hover i{background:rgba(255,255,255,.42);transform:scale(1.08)}
.enter.open .fan button{opacity:1}
.enter.open .fan button{transform:translate(var(--tx),var(--ty)) scale(1);transition-delay:var(--dl)}
</style>
