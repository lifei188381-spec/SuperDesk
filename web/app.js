'use strict';
// 远控舞台（remote.html）的主脚本。进入方式：
// - EMBED：原生客户端窗口（__SD_EMBED）、页内预览（?frame=1 + window.name）、旧客户端（#embed）、无线副屏（?ext=…）
// - LAUNCH：网页控制台（console/）把参数放进 window.name 再打开 remote.html?go=1，结束后回控制台
// 两者都不是（有人直接打开本页）：送去控制台。
// 本文件里的登录、设备列表、SSH 三段（以及 remote.html 里对应的 DOM）已经停用，控制台接手了；
// 留着是因为顶层还绑着这些元素（无线副屏待命页没登录时也还会用到登录表单），以后可以整段删掉。
const $ = (s) => document.querySelector(s);
// 飞行记录仪（telemetry.js 的 window.SDT）：没加载到、出错都不能影响远控
const tele = (fn, ...a) => { try { const s = window.SDT; if (s && typeof s[fn] === 'function') return s[fn](...a); } catch {} };
const views = ['login', 'home', 'remote', 'term'];
const show = (name) => views.forEach((v) => ($('#v-' + v).hidden = v !== name));
let toastTimer;
// act：{ label, fn } 时提示条后面带一个按钮（剪贴板“发送 / 取回”用）
// stickyToast：正在进行的长任务（传文件）的提示；被别的提示盖掉后，那条到时间消失时再把它放回来
let stickyToast = null;
function toast(msg, ms = 2600, act) {
  // 提示文案往往就是出错原因：记一条。剪贴板提示里引用的内容（「…」里的、冒号后面的文件名）不记
  try { let s = String(msg).replace(/「[\s\S]*」/, '「…」'); if (/复制了|已同步到远端剪贴板/.test(s)) s = s.split('：')[0]; tele('log', 'ui.toast', { msg: s.slice(0, 200) }); } catch {}
  const t = $('#toast');
  t.textContent = msg;
  if (act) {
    const b = document.createElement('button');
    b.className = 'toast-act';
    b.textContent = act.label;
    b.onclick = (e) => { e.stopPropagation(); t.hidden = true; act.fn(); };
    t.append(b);
  }
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { t.hidden = true; if (stickyToast && msg !== stickyToast) toast(stickyToast, 600000); }, ms);
}
// 信令等 WebSocket 的地址。打包在客户端里的远控页面不是从服务器加载的，客户端注入了服务器地址（EMBED.server），连那里
const wsUrl = (p) => {
  const sv = EMBED && /^https?:\/\/[^\s?#]+$/.test(EMBED.server || '') ? EMBED.server.replace(/\/+$/, '') : '';
  // 别家站点（EMBED.site）：信令地址按它声明里写的（EMBED.ws），不一定是 <地址>/ws
  if (p === '/ws' && EMBED && EMBED.site && /^wss?:\/\/[^\s?#]+$/.test(EMBED.ws || '')) return EMBED.ws;
  if (sv) return sv.replace(/^http/, 'ws') + p;
  return (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + p;
};

// ================= 内嵌模式 =================
// SuperDesk 客户端在自己的窗口里打开本页时会带上连接参数（令牌、设备码、模式等）：
// 不显示登录页和设备列表，直接连接指定设备
// 自己加的打洞 / 中继服务器（协议第 5 节）：客户端窗口里由本机设置传进来（EMBED.ice）；浏览器里是控制台“账号”页存在
// 这个浏览器里的 sd_ice（多条用分号隔开，每条 `stun:主机:端口` 或 `turn:主机:端口 用户名 口令`）。接在服务器下发的后面用
function iceOwn() {
  if (EMBED && Array.isArray(EMBED.ice)) return EMBED.ice.filter((s) => s && s.urls);
  let t = '';
  try { t = localStorage.getItem('sd_ice') || ''; } catch {}
  return t.split(/[;\n]/).map((l) => l.trim().split(/\s+/)).filter((p) => /^(stun|turn)s?:[^\s]+$/i.test(p[0] || '')).slice(0, 8)
    .map((p) => (/^turn/i.test(p[0]) ? { urls: [p[0]], username: p[1] || '', credential: p[2] || '' } : { urls: [p[0]] }));
}
function iceAll() {
  const own = iceOwn(), seen = new Set(ice.map((s) => String(s.urls)));
  const add = own.filter((s) => !seen.has(String(s.urls)));
  if (add.length && window.SDT) SDT.log('ice.own', { n: add.length, turn: add.filter((s) => /^turn/i.test(String(s.urls))).length });
  return ice.concat(add);
}

const EMBED = (() => {
  // 新版客户端在页面加载前把参数注入成 window.__SD_EMBED；旧版放在地址的 # 后面
  let o = window.__SD_EMBED || null;
  // 兜底：主页的引导脚本跳到本页之前，把注入的参数存了一份（读完就删，里面有令牌）
  try {
    const s = sessionStorage.getItem('sd_embed');
    if (s) {
      sessionStorage.removeItem('sd_embed');
      if (!o) { const j = JSON.parse(s); if (j && typeof j === 'object' && (j.device || j.token)) o = j; }
    }
  } catch {}
  // 嵌在客户端“我的设备”页里的小预览（iframe）：参数放在 iframe 的 name 里传进来，不经过网络
  if (!o && /[?&]frame=1/.test(location.search)) {
    try { o = JSON.parse(window.name); } catch {}
    window.name = '';
    if (!o || !o.token || !o.device) { document.documentElement.classList.add('embed'); return { token: '', device: '', mode: 'office', view: true, preview: true, dead: true }; }
  }
  // 无线副屏等待模式：remote.html?ext=wait（在副屏浏览器登录同账号后打开，等主电脑发起连接）
  if (!o && /[?&]ext=wait\b/.test(location.search)) {
    o = { device: '', mode: 'extend', extend: true, wait: true, view: false };
  }
  // 无线副屏直达链接：remote.html?ext=1&d=设备码
  if (!o && /[?&]ext=1/.test(location.search)) {
    const q = new URLSearchParams(location.search);
    if (q.get('d')) o = { device: q.get('d'), mode: 'extend', extend: true, view: false };
  }
  if (o) {
    delete window.__SD_EMBED;
    if (o.preview) document.documentElement.classList.add('preview');
  } else {
    const h = new URLSearchParams(location.hash.slice(1));
    if (!h.has('embed')) return null;
    o = { token: h.get('t') || '', device: h.get('d') || '', mode: h.get('m') || 'office', view: h.get('view') === '1', files: h.get('files') === '1', extend: h.get('ext') === '1' || h.get('m') === 'extend' };
    history.replaceState(null, '', location.pathname + location.search);
  }
  document.documentElement.classList.add('embed');
  return o;
})();
// ================= 控制台启动（LAUNCH） =================
// 网页控制台打开 remote.html?go=1：参数放在 window.name 里（同源、不经过网络、不进地址栏），取完清空；
// 另存一份到 sessionStorage，刷新后还能接着用。令牌不在里面：两个页面同源，下面自己读 sd_token。
// 这不是内嵌：不加 embed 类，“断开”按钮照常显示，和以前在旧页里点设备进远控一样，只是结束后回的是控制台
const LAUNCH = (() => {
  if (EMBED || !/[?&]go=1/.test(location.search)) return null;
  const ok = (j) => (j && typeof j === 'object' && j.sd === 'launch' && j.device ? j : null);
  let o = null;
  try { o = ok(JSON.parse(window.name)); } catch {}
  // 第二路：控制台另放了一份在 localStorage 里，钥匙在地址的 # 后面（window.name 在有的浏览器的新标签页里带不过来）。
  // 读到就删；超过 90 秒的不认
  let how = o ? 'name' : '';
  try {
    const h = new URLSearchParams(location.hash.slice(1)), k = h.get('l') || '';
    if (/^sd_launch_[a-z0-9]{4,16}$/.test(k)) {
      const raw = localStorage.getItem(k);
      localStorage.removeItem(k);
      if (!o && raw) {
        const j = JSON.parse(raw);
        if (j && Date.now() - (j.at || 0) < 90000 && ok(j.p)) { o = j.p; o.tab = h.get('t') === 'new' ? 'new' : 'same'; how = 'store'; }
      }
      history.replaceState(null, '', location.pathname + location.search);
    }
  } catch {}
  if (o) {
    o.how = how;
    try { window.name = ''; } catch {}
    try { sessionStorage.setItem('sd_launch', JSON.stringify(o)); } catch {}
  } else {
    try { o = ok(JSON.parse(sessionStorage.getItem('sd_launch') || 'null')); } catch {}
  }
  return o;
})();
// 既不是内嵌也不是控制台启动：这一页自己已经没有入口了，送去控制台
const STRAY = !EMBED && !LAUNCH;
if (STRAY) {
  // 带着 go=1 来却没拿到启动参数：控制台点了连接、这边却读不到（记一笔，这种情况用户看到的是“点了没反应”）
  try { if (/[?&]go=1/.test(location.search) && window.SDT) { window.SDT.log('launch.stray', { name: !!window.name, hash: location.hash.length, ref: !!document.referrer }, 'warn'); window.SDT.flush(); } } catch {}
  try { location.replace('console/'); } catch {}
}
// 观看模式（只看不动）：客户端窗口和控制台都可能带
const VIEW = !!((EMBED && EMBED.view) || (LAUNCH && LAUNCH.view));
// 回控制台。msg：要对人说的话（控制台读到 sessionStorage.sd_flash 后弹出来并删掉）。
// 新标签页打开的先试着关掉自己，关不掉（浏览器不让）再跳转；当前页打开的直接跳转
let leaving = false;
function leave(msg) {
  if (leaving) return;
  leaving = true;
  try { if (msg) sessionStorage.setItem('sd_flash', String(msg)); } catch {}
  try { sessionStorage.removeItem('sd_launch'); } catch {}
  // （待发的记录不用在这里催：页面离开时飞行记录仪自己会用 sendBeacon 发掉）
  tele('log', 'sess.leave', { msg: msg ? String(msg).slice(0, 200) : '', tab: (LAUNCH && LAUNCH.tab) || '' });
  const back = () => { try { location.replace('console/'); } catch {} };
  if (LAUNCH && LAUNCH.tab === 'new') { try { window.close(); } catch {} setTimeout(back, 300); }
  else back();
}
const EXTEND = !!(EMBED && (EMBED.extend || EMBED.mode === 'extend')) || /[?&]ext=1/.test(location.search);
const EXT_WAIT = !!(EMBED && EMBED.wait);
// 无线副屏只走内网：副屏是当显示器用的，画面要低延迟、内容也不该绕到外面去。
// 做法：不用打洞 / 中继服务器；自己只报内网地址、对方的也只收内网地址；连上后再核对实际走的路
const LAN_ONLY = EXTEND;
const lanAddr = (a) => /^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|169\.254\.)/.test(a) || /^(fe80|f[cd][0-9a-f]{2}):/i.test(a) || /\.local$/i.test(a);
// 候选地址一行：candidate:… 1 udp 优先级 地址 端口 typ host …
const lanCand = (c) => { const p = String(c || '').trim().split(/\s+/); return p[7] === 'host' && lanAddr(p[4] || ''); };
const lanSdp = (sdp) => String(sdp || '').split('\r\n').filter((l) => !/^a=candidate:/.test(l) || lanCand(l.slice(2))).join('\r\n');
if (EXTEND) document.documentElement.classList.add('extend');

// ================= 登录 =================
let token = (EMBED && EMBED.token) || (() => { try { return localStorage.getItem('sd_token'); } catch { return ''; } })() || '';
// 客户端没登录、走服务器的免登录入口（协议第 4.1 节）
const ANON = !!(EMBED && EMBED.anon && !token);
let anonTried = false, anonDead = false;
// 标题栏上显示的名字：客户端窗口 / 控制台带进来的（你给设备起的备注名）优先，没有就用设备自己的名字
const NAMED = EMBED || LAUNCH;
const shownName = (d) => (NAMED && NAMED.name && (!NAMED.device || NAMED.device === d.id) ? NAMED.name : d.name);
// 首页下载链接：读服务器 releases/latest.json（打包脚本生成），没有发布过就不显示
if (!EMBED) fetch('releases/latest.json', { cache: 'no-store' }).then((r) => (r.ok ? r.json() : null)).then((m) => {
  if (!m || !m.files) return;
  const list = $('#download-list');
  for (const f of Object.values(m.files)) {
    const a = document.createElement('a');
    a.href = 'releases/' + encodeURIComponent(f.install);
    a.download = f.install;
    const name = document.createElement('span');
    name.textContent = f.label;
    const size = document.createElement('span');
    size.textContent = (f.size / 1048576).toFixed(1) + ' MB';
    a.append(name, size);
    list.append(a);
  }
  if (!list.children.length) return;
  $('#download-ver').textContent = `版本 ${m.version} · ${m.date || ''} · 装好后会自动升级`;
  $('#downloads').hidden = false;
}).catch(() => {});

$('#login-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  $('#login-err').textContent = '';
  try {
    // 填了邀请码就是注册新账号，否则是登录
    const invite = $('#login-invite').hidden ? '' : $('#login-invite').value.trim();
    const r = await fetch(invite ? 'api/register' : 'api/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username: $('#login-user').value.trim() || (invite ? '' : 'admin'), password: $('#login-pw').value, invite }),
    });
    const j = await r.json();
    if (!r.ok) throw new Error(j.error || (invite ? '注册失败' : '登录失败'));
    $('#login-invite').value = '';
    token = j.token;
    localStorage.setItem('sd_token', token);
    $('#login-pw').value = '';
    start();
  } catch (err) {
    $('#login-err').textContent = err.message;
  }
});
$('#login-reg').onclick = () => {
  const on = $('#login-invite').hidden;
  $('#login-invite').hidden = !on;
  $('#login-submit').textContent = on ? '注册并登录' : '登录';
  $('#login-reg').textContent = on ? '已有账号，去登录' : '用邀请码注册';
};
function logout() {
  if (EMBED) return embedMsg('登录已失效，请回到 SuperDesk 主窗口重新登录');
  remote.cancelResume();
  token = '';
  try { localStorage.removeItem('sd_token'); } catch {}
  if (sig) sig.close();
  if (LAUNCH) return leave('登录已失效，请重新登录');
  show('login');
}
$('#logout').onclick = logout;

// ================= 信令 =================
let sig = null;
let sigTimer = 0;
// 服务器连接已认证（收到 ok）：这时才能发起远控
let sigReady = false;
// 手机切回前台：后台时被掐掉的服务器连接马上重连（不等退避计时），远控会话按需恢复
let hiddenAt = 0, visibleAt = 0;
// 切到后台会被系统冻住的设备：手机、平板（iPad 的 UA 装成 Mac，靠触摸点数认）
const FREEZES = /Android|iPhone|iPad|iPod|Mobile|HarmonyOS/i.test(navigator.userAgent) || (/Macintosh/i.test(navigator.userAgent) && navigator.maxTouchPoints > 1);
document.addEventListener('visibilitychange', () => {
  if (document.hidden) { hiddenAt = Date.now(); return; }
  visibleAt = Date.now();
  // iPhone 解冻后旧连接常常还显示“连着”，断开事件过一会儿才到：在后台待了 1 分钟以上（远控通路早就因为收不到心跳断了）就直接重建。
  // 只对手机 / 平板这么做：它们切到后台页面会被冻住。电脑上（浏览器、客户端的远控窗口）窗口被挡住、最小化时页面照常在跑，
  // 连接是好的——以前不分设备一律重建，电脑上切走一分钟再回来远控就被自己断开重连一次
  if (FREEZES && token && sig && sig.readyState === 1 && hiddenAt && visibleAt - hiddenAt > 60000) {
    try { window.SDT && window.SDT.log('sig.thaw', { hidden: Math.round((visibleAt - hiddenAt) / 1000) }); } catch {}
    retry = 0;
    try { sig.close(); } catch {}   // 走 onclose：留在远控画面记下要恢复的设备，并安排重连
    return;
  }
  if (token && (!sig || sig.readyState > 1)) { retry = 0; connectSignal(); }
  remote.onVisible();   // remote 在下面定义，事件只会在脚本跑完之后来
});
// 这次断开是不是切到后台造成的：还在后台，或者刚回前台 5 秒内（iPhone 的断开事件常常回来后才到）
const bgCaused = () => document.hidden || Date.now() - visibleAt < 5000;
let ice = [], relayInfo = null;
// 档位里的“控制端多久没操作自动暂停画面”（分钟，null = 不暂停）：服务器在 ok / plan 消息里给，只对走中继的会话生效
let idlePauseMin = null;
// 走中继时连接信息面板里显示的档位限速和流量（服务器 usage-mine 接口，走中继期间每 10 秒问一次）
let relayPlan = null, relayPlanAt = 0;
function pollRelayPlan(on) {
  if (!on || ANON || !sigReady || Date.now() - relayPlanAt < 10000) return;
  relayPlanAt = Date.now();
  sigCall({ type: 'usage-mine', days: 1 }).then((v) => { relayPlan = v; }, () => {});
}
const fmtBytes = (b) => (b >= 1e9 ? (b / 1e9).toFixed(2) + ' GB' : (b / 1e6).toFixed(b >= 1e8 ? 0 : 1) + ' MB');
const setIdlePause = (v) => { idlePauseMin = v == null ? null : Number(v) || null; };
// 对方那一侧走的是我们服务器的中继：对端反射地址（prflx）的 IP 就是中继的 IP，端口也在中继端口段里。
// 必须确认 IP：浏览器藏起地址时只看端口不行——中继端口段和系统随机分的端口重叠，会把直连误判成中继
// （和客户端 native/src/rtcpath.rs 同一套规则：查不出来就不当中继）。只看对端：本端走中继时本端自己就是 relay 类型
function viaOurRelay(rc) {
  if (!rc || !relayInfo || rc.candidateType !== 'prflx') return false;
  const ip = rc.address || rc.ip || '', port = rc.port || 0;
  return !!ip && relayInfo.ips.includes(ip) && port >= relayInfo.min && port <= relayInfo.max;
}
let retry = 0;
function embedMsg(t, retry) {
  show('remote');
  extPanel(false);
  const m = $('#remote-msg');
  m.textContent = t + (retry ? '（点击重试）' : '');
  m.hidden = false;
  m.style.cursor = retry ? 'pointer' : '';
  m.onclick = retry ? () => { m.onclick = null; m.style.cursor = ''; embedConnect(); } : null;
}
let embedList = [];
const extId = (() => {
  try {
    let v = localStorage.getItem('sd_ext_id');
    if (!v) { v = (crypto.randomUUID ? crypto.randomUUID() : Math.random().toString(36).slice(2, 12)); localStorage.setItem('sd_ext_id', v); }
    // 同一个浏览器开两个副屏页面是两块屏：每个标签页再带一段自己的后缀（刷新不变），
    // 不然两个页面同一个编号，主电脑点第二个连到的是第一个
    let t = sessionStorage.getItem('sd_ext_tab');
    if (!t) { t = Math.random().toString(36).slice(2, 5); sessionStorage.setItem('sd_ext_tab', t); }
    return v + '.' + t;
  } catch { return 'ext-' + Math.random().toString(36).slice(2, 10); }
})();
function extTermName() {
  const ua = navigator.userAgent || '';
  const dev = /iPad|Macintosh/.test(ua) && navigator.maxTouchPoints > 1 ? 'iPad'
    : /iPhone/.test(ua) ? 'iPhone'
    : /Android/.test(ua) ? 'Android'
    : /Macintosh/.test(ua) ? 'Mac'
    : /Windows/.test(ua) ? 'Windows' : '浏览器';
  const br = /Edg\//.test(ua) ? 'Edge' : /Chrome\//.test(ua) ? 'Chrome' : /Safari\//.test(ua) ? 'Safari' : /Firefox\//.test(ua) ? 'Firefox' : '';
  return br ? `${dev} · ${br}` : dev;
}
function tryFullscreen() {
  if (!EXTEND || document.fullscreenElement) return;
  const el = document.documentElement;
  if (el.requestFullscreen) el.requestFullscreen().catch(() => {});
  else if (el.webkitRequestFullscreen) try { el.webkitRequestFullscreen(); } catch {}
}
// 待命验证码：6 位数字，只显示在这块屏上。主电脑那边要照着输对才连得过来（服务器核对）——
// 证明发起连接的人看得见这块屏。用过一次、或者被输错 5 次就换新的。不进诊断记录
let extCode = '';
function newExtCode() {
  const a = new Uint32Array(1);
  try { crypto.getRandomValues(a); } catch { a[0] = Math.floor(Math.random() * 4294967296); }
  extCode = String(a[0] % 1000000).padStart(6, '0');
}
function sendExtReady(busy) {
  if (!EXT_WAIT || !sigReady) return;
  sigSend({
    type: 'ext-ready',
    id: extId,
    ...(busy ? {} : { code: extCode }),
    name: extTermName(),
    w: Math.round(innerWidth),
    h: Math.round(innerHeight),
    dpr: window.devicePixelRatio || 1,
    pos: window.vdFit ? vdFit.pos : 'right',
    rot: window.vdFit ? vdFit.rot : 'auto',
    align: window.vdFit ? vdFit.align : 0.5,
    busy: !!busy,
  });
}
// 副屏等待页：一块独立的面板（验证码、三步说明、这块屏的信息），不再挤在一行提示里
function extPanel(on) {
  let p = $('#ext-wait');
  if (!on) { if (p) p.hidden = true; return; }
  if (!p) {
    p = document.createElement('div');
    p.id = 'ext-wait';
    p.innerHTML = `
      <div class="xw-card">
        <div class="xw-hd"><img src="icon.svg" alt=""><b>无线副屏</b><span class="xw-st"><i></i>等待主电脑连接</span></div>
        <div class="xw-lb">验证码</div>
        <div class="xw-code" id="xw-code"></div>
        <ol class="xw-steps">
          <li>在主电脑上打开 SuperDesk，进入「本机 → 无线副屏」</li>
          <li>找到 <b id="xw-name"></b>，点“连接”</li>
          <li>输入上面的验证码，这块屏就成了主电脑的副屏</li>
        </ol>
        <div class="xw-ft">
          <span id="xw-res"></span>
          <span class="xw-grow"></span>
          <button type="button" id="xw-fs">全屏</button>
          <a href="./">退出</a>
        </div>
        <p class="xw-note">两台设备要在同一个局域网里。验证码用过一次就会更换。</p>
      </div>`;
    $('#stage').appendChild(p);
    p.querySelector('#xw-fs').onclick = () => tryFullscreen();
    document.addEventListener('fullscreenchange', () => { const b = $('#xw-fs'); if (b) b.hidden = !!document.fullscreenElement; });
  }
  p.querySelector('#xw-code').innerHTML = extCode.split('').map((c, i) => `<span${i === 3 ? ' class="gap"' : ''}>${c}</span>`).join('');
  p.querySelector('#xw-name').textContent = extTermName();
  p.querySelector('#xw-res').textContent = `${Math.round(innerWidth)} × ${Math.round(innerHeight)}`;
  const fs = p.querySelector('#xw-fs');
  fs.hidden = !!document.fullscreenElement || !(document.documentElement.requestFullscreen || document.documentElement.webkitRequestFullscreen);
  p.hidden = false;
}
function showExtStandby() {
  if (!EXT_WAIT) return;
  EMBED.device = '';
  tryFullscreen();
  if (!extCode) newExtCode();
  show('remote');
  $('#remote-msg').hidden = true;
  document.title = '无线副屏 · SuperDesk';
  extPanel(true);
  sendExtReady(false);
}
if (EXT_WAIT) {
  // 页面要走了（关掉、跳走、被放进前进 / 后退缓存）：告诉服务器这块屏不在了，别在主电脑的列表里留一条死的
  window.addEventListener('pagehide', () => { sigSend({ type: 'ext-off' }); });
  // 从前进 / 后退缓存里回来：重新登记
  window.addEventListener('pageshow', (e) => { if (e.persisted && sigReady && !EMBED.device && !remote.pc) showExtStandby(); });
  let rt = 0;
  const resync = () => { clearTimeout(rt); rt = setTimeout(() => { if (!EMBED.device && !remote.pc) showExtStandby(); }, 300); };
  window.addEventListener('resize', resync);
  window.addEventListener('orientationchange', resync);
}
function embedConnect() {
  if (!EMBED.device) return;
  // 凭设备码连别人的设备时，它不一定在自己的列表里：照样发起，由服务器答复
  const d = embedList.find((x) => x.id === EMBED.device) || { id: EMBED.device, name: EMBED.name || EMBED.device };
  if (d.online === false) return embedMsg('设备不在线', true);
  extPanel(false);
  $('#remote-msg').textContent = '正在连接 ' + shownName(d) + '…';
  $('#remote-msg').hidden = false;
  document.title = shownName(d) + (EMBED.view ? '（观看）' : '');
  remote.request(d, EMBED.mode);
}
// 控制台启动：第一次拿到设备列表后自动发起连接（做法同 embedConnect）；失败不留在这里，回控制台说明原因
let launchTried = false;
function launchConnect() {
  launchTried = true;
  // 凭设备码连别人的设备时，它不一定在自己的列表里：照样发起，由服务器答复
  const d = embedList.find((x) => x.id === LAUNCH.device) || { id: LAUNCH.device, name: LAUNCH.name || LAUNCH.device };
  if (d.online === false) return leave('设备不在线');
  $('#remote-msg').textContent = '正在连接 ' + shownName(d) + '…';
  document.title = shownName(d) + (VIEW ? '（观看）' : '');
  remote.request(d, LAUNCH.mode === 'game' ? 'game' : 'office');
}
function start() {
  if (EMBED && EMBED.dead) return embedMsg('预览参数缺失');
  if (EXT_WAIT) embedMsg('正在准备副屏…');
  else if (EMBED || LAUNCH) embedMsg('正在连接…');
  else show('home');
  connectSignal();
}
function connectSignal() {
  if (!token && !ANON) return;
  clearTimeout(sigTimer);
  if (sig && sig.readyState <= 1) return;   // 已经在连 / 连着
  sigReady = false;
  sig = new WebSocket(wsUrl('/ws'));
  // 客户端没登录时走服务器的免登录入口（协议第 4.1 节）：只能凭 设备码 + 密码 连，拿不到中继
  sig.onopen = () => sig.send(JSON.stringify(ANON ? { type: 'anon' } : { type: 'auth', token }));
  sig.onmessage = (e) => {
    const m = JSON.parse(e.data);
    if (m.type === 'ok') {
      ice = m.ice || [];
      relayInfo = m.relayInfo || null;
      setIdlePause(m.idlePause);
      sigReady = true;
      if (EXT_WAIT && !EMBED.device) showExtStandby();
      // 免登录入口不发设备列表：连上就直接发起（登录的等第一份设备列表，见下面的 devices）
      anonAsk = !!m.ask;
      if (ANON && m.anon && EMBED.device && !anonTried && !remote.pc) { anonTried = true; embedConnect(); }
      remote.tryResume();
    } else if (m.type === 'plan') {
      // 档位变了（管理员改档位、兑换了兑换码）
      setIdlePause(m.idlePause);
    } else if (m.type === 'ext-code-reset' && EXT_WAIT) {
      // 验证码被连续输错：换一个
      extCode = '';
      if (!EMBED.device && !remote.pc) showExtStandby();
    } else if (m.type === 'ext-invite' && EXT_WAIT) {
      // 这个验证码用掉了：下次待命换新的
      extCode = '';
      if (remote.pc) remote.close();
      tryFullscreen();
      EMBED.device = m.device;
      EMBED.name = m.name || m.device;
      if (window.vdFit) {
        if (m.pos) vdFit.setPos(m.pos, m.align);
        if (m.rot) vdFit.setRot(m.rot);
      }
      sendExtReady(true);
      embedConnect();
    } else if (m.type === 'ext-ctrl' && EXT_WAIT) {
      if (m.action === 'disconnect') {
        remote.close();
        showExtStandby();
      } else if (m.action === 'update' && window.vdFit) {
        if (m.pos || typeof m.align === 'number') vdFit.setPos(m.pos || vdFit.pos, m.align);
        if (m.rot) vdFit.setRot(m.rot);
        sendExtReady(!!remote.pc);
      }
    } else if (m.type === 'ice') {
      // 服务器换了打洞 / 中继地址：下一次连接用新的
      ice = m.ice || ice;
      retry = 0;
      $('#conn-dot').classList.add('on');
    } else if (m.type === 'denied' && ANON) {
      anonDead = true;
      embedMsg(m.message || '这台服务器不开放免登录，请先登录', true);
    } else if (m.type === 'denied') {
      tele('incident', 'sess.refused', { type: 'denied', msg: '令牌失效' });
      logout();
    } else if (m.type === 'devices') {
      if (LAUNCH) {
        embedList = m.list;
        if (!launchTried && !remote.pc && !remote.sid) launchConnect();
        return;
      }
      if (EMBED) {
        // 第一次拿到设备列表时自动发起连接（待命模式等主电脑 ext-invite）
        const first = !embedList.length && !remote.pc;
        embedList = m.list;
        if (first && EMBED.device) embedConnect();
        return;
      }
      renderDevices(m.list);
    } else if (m.type === 'pair') {
      // 短码配对的应答（经服务器转自设备，见 pairAsk）
      if (pairWait && m.data && m.data.sid === pairWait.sid) pairWait.ok(m.data);
    } else if (m.type === 'reply') {
      const p = sigPending.get(m.rid);
      if (p) { sigPending.delete(m.rid); m.ok ? p.ok(m.data) : p.fail(new Error(m.error || '失败')); }
    } else if (m.type === 'session') {
      remote.begin(m.sid, m.device);
    } else if (m.type === 'signal') {
      remote.onSignal(m);
    } else if (m.type === 'end') {
      remote.peerEnded(m.sid);
    } else if (m.type === 'error') {
      sigRefused(m.message);
    }
  };
  sig.onclose = () => {
    sigReady = false;
    $('#conn-dot').classList.remove('on');
    remote.close('与服务器的连接已断开', undefined, 'sig-lost');
    clearTimeout(sigTimer);
    if (token || (ANON && !anonDead)) sigTimer = setTimeout(connectSignal, Math.min(1000 * 2 ** retry++, 15000));
  };
}
const sigSend = (o) => sig && sig.readyState === 1 && sig.send(JSON.stringify(o));
// 连接请求被回绝（服务器说的，或者访客密码和对方没核对上）
function sigRefused(message) {
  tele('incident', 'sess.refused', { type: 'error', msg: String(message || '').slice(0, 300), device: (remote.dev && remote.dev.id) || '' });
  if (EMBED) return embedMsg(message, true);
  // 控制台启动的：先记下要说的话再收尾（收尾里的 leave 不会盖掉它）
  if (LAUNCH) { leave(message); remote.close(); return; }
  toast(message);
  remote.close();
}
// 带回执的请求（服务器按 rid 回 reply）
const sigPending = new Map();
// 验证码 / 固定密码的核对（web/pair.js，协议第 3.6 节）：一问一答经服务器转给设备，按这一轮的编号认应答
let pairWait = null;
const pairAsk = (device, data) => new Promise((ok, fail) => {
  if (!sig || sig.readyState !== 1) return fail(new Error('没连上服务器'));
  const t = setTimeout(() => { if (pairWait && pairWait.sid === data.sid) { pairWait = null; fail(new Error('设备没有回应')); } }, 15000);
  pairWait = { sid: data.sid, ok: (d) => { clearTimeout(t); pairWait = null; ok(d); } };
  sigSend({ type: 'pair', device, data });
});
// 连任何设备（自己账号的、管理员也一样）都要先和对方直接核对验证码 / 固定密码（协议第 3.6 节），服务器只转交、看不到密码。
// 核对通过后 connect 里只带 gp 标记。密码不对时抛的错带 wrong
// 不知道密码：请坐在那台设备前的人点“接受”（规范 3.5，web/pair.js 的 request）。同意后对方给本控制端记一张通行票，
// 和核对密码通过一样往下走。等的时候显示核对码（对方屏幕上也有一份，两个人可以核对），可以取消。
// 免登录入口默认不让用（服务器的 open.ask），那时不显示这个入口
let anonAsk = false;
const canAskPeer = () => !!(window.SDPAIR && SDPAIR.request) && (!ANON || anonAsk);
const pairMore = (sid, ms) => new Promise((ok, fail) => {
  const t = setTimeout(() => { if (pairWait && pairWait.sid === sid) { pairWait = null; fail(new Error('对方没有应答')); } }, ms);
  pairWait = { sid, ok: (d) => { clearTimeout(t); pairWait = null; ok(d); } };
});
async function guestAsk(device, name) {
  const ctl = window.SDPAIR && window.SDID && (await SDID.myPub());
  if (!ctl || !SDPAIR.request) throw new Error('这个浏览器太旧，发不了连接请求');
  let sid = '', gone = false;
  const box = askWaitBox(name, () => {
    // 取消：让对方把询问收起来，这边不再等
    gone = true;
    if (sid) sigSend({ type: 'pair', device: device.id, data: { v: 1, k: 'guest', step: 'ask-cancel', sid } });
    if (pairWait) pairWait.ok({ err: '已取消', code: 'cancel' });
  });
  tele('log', 'guest.ask', { device: device.id });
  try {
    const r = await SDPAIR.request(ctl, (data) => { sid = data.sid; return gone ? Promise.resolve({ err: '已取消', code: 'cancel' }) : pairAsk(device.id, data); }, pairMore, (w) => box.wait(w.code, w.wait));
    tele('log', 'guest.ask.ok', { device: device.id });
    return r;
  } catch (e) {
    const err = e || new Error('请求失败');
    if (gone) err.code = 'cancel';
    tele('log', 'guest.ask.fail', { device: device.id, code: String(err.code || '') });
    throw err;
  } finally { box.close(); }
}
async function guestProve(device, pass) {
  const ctl = window.SDPAIR && window.SDID && (await SDID.myPub());
  if (!ctl) throw new Error('这个浏览器太旧，核对不了密码');
  const how = await SDPAIR.guest(device, pass, ctl, (data) => pairAsk(device, data));
  if (how === 'nogp') throw new Error('对方的客户端版本太旧，请让对方先升级');
}
// 对方的桌面壁纸（设备列表里那张封面）：不经服务器。连上后向对方要一次（控制通道 {t:'wall'}），对方按自己的设置决定给不给
// （默认只给同账号的）；分块收齐后缩成小图，存在这台电脑上——客户端的窗口报给程序（clipnative 的 /wall），
// 浏览器里存进 IndexedDB（控制台的设备卡片读的同一个库，见 frontend/src/web/walls.js）。一天内存过的不再要
const wallKeep = (() => {
  const DAY = 86400e3;
  let dev = '', parts = null, total = 0, mime = '';
  const viaApp = () => !!(EMBED && EMBED.clipBase);
  const idb = (mode, fn) => new Promise((ok) => {
    try {
      const rq = indexedDB.open('sd-console', 1);
      rq.onupgradeneeded = () => { try { rq.result.createObjectStore('walls'); } catch (e) {} };
      rq.onerror = rq.onblocked = () => ok(null);
      rq.onsuccess = () => {
        try {
          const tx = rq.result.transaction('walls', mode), r = fn(tx.objectStore('walls'));
          r.onsuccess = () => ok(r.result == null ? null : r.result);
          r.onerror = tx.onabort = () => ok(null);
        } catch (e) { ok(null); }
      };
    } catch (e) { ok(null); }
  });
  const lastAt = async (id) => {
    if (viaApp()) { try { return (await (await fetch(EMBED.clipBase + '/wall')).json()).at || 0; } catch (e) { return 0; } }
    const hit = await idb('readonly', (s) => s.get(id));
    return (hit && hit.at) || 0;
  };
  // 缩成 640×360（居中裁满），几十 KB
  const shrink = async (url) => {
    const img = new Image();
    img.src = url;
    await (img.decode ? img.decode() : new Promise((ok, err) => { img.onload = ok; img.onerror = err; }));
    const W = 640, H = 360, iw = img.naturalWidth, ih = img.naturalHeight;
    if (!iw || !ih) throw new Error('图片是空的');
    const k = Math.max(W / iw, H / ih), sw = W / k, sh = H / k;
    const c = document.createElement('canvas');
    c.width = W; c.height = H;
    const g = c.getContext('2d');
    g.imageSmoothingQuality = 'high';
    g.drawImage(img, (iw - sw) / 2, (ih - sh) / 2, sw, sh, 0, 0, W, H);
    return c.toDataURL('image/jpeg', 0.82);
  };
  return {
    async ask(id, send) {
      dev = id; parts = null;
      if (Date.now() - (await lastAt(id)) < DAY) return;
      if (dev === id) send({ t: 'wall' });
    },
    async got(m) {
      if (!dev) return;
      if (!m.ok) { tele('log', 'wall.none', { why: String(m.why || '').slice(0, 60) }); return; }
      const n = m.n | 0, i = m.i | 0;
      if (i === 0) { parts = []; total = n; mime = m.mime === 'image/png' ? 'image/png' : 'image/jpeg'; }
      if (!parts || n !== total || i !== parts.length || n < 1 || n > 400 || typeof m.d !== 'string') { parts = null; return; }
      parts.push(m.d);
      if (parts.length < total) return;
      const id = dev, chunks = parts;
      parts = null;
      try {
        const bin = chunks.map((d) => atob(d));
        const blob = new Blob(bin.map((b) => Uint8Array.from(b, (ch) => ch.charCodeAt(0))), { type: mime });
        const src = URL.createObjectURL(blob);
        let url;
        try { url = await shrink(src); } finally { URL.revokeObjectURL(src); }
        if (!/^data:image\/jpeg;base64,/.test(url) || url.length > 600 * 1024) throw new Error('缩图失败');
        if (viaApp()) await fetch(EMBED.clipBase + '/wall', { method: 'POST', body: JSON.stringify({ data: url }) });
        else await idb('readwrite', (s) => s.put({ url, at: Date.now() }, id));
        tele('log', 'wall.kept', { kb: Math.round(url.length / 1024), src: Math.round(blob.size / 1024) });
      } catch (e) { tele('log', 'wall.fail', { err: String(e).slice(0, 80) }); }
    },
  };
})();
// 客户端的远控窗口：密码可以报回程序记在本机（clipnative 的 /pass，只在本机、不经服务器）
const canKeep = () => !!(EMBED && EMBED.idn && EMBED.clipBase && !EMBED.preview);
function keepPass(pass, remember) {
  if (!canKeep()) return;
  fetch(EMBED.clipBase + '/pass', { method: 'POST', body: JSON.stringify({ pass, remember: !!remember }) }).catch(() => {});
}
// 问验证码 / 固定密码的小窗（不用 prompt：有的内核不支持，调用直接抛错）。取消返回 null，否则 { pass, remember }。
// 网页端不记密码，没有“记住”框；客户端的远控窗口有，默认勾不勾由程序给（记住过的、连接时勾了的默认勾上）
function askPass(name, why, noAsk) {
  askPass.css();
  const old = document.getElementById('pass-ask');
  if (old) old.remove();
  return askPass.open(name, why, noAsk);
}
askPass.css = () => {
  if (!document.getElementById('pass-ask-css')) {
    const css = document.createElement('style');
    css.id = 'pass-ask-css';
    css.textContent = `
#pass-ask { position: fixed; inset: 0; z-index: 9000; display: flex; align-items: center; justify-content: center; background: rgba(0,0,0,.5); padding: 16px; }
#pass-ask form { width: min(380px, 100%); background: var(--panel, #171b22); color: var(--text, #e6e9ee); border: 1px solid var(--line, #262c36); border-radius: 12px; padding: 20px 20px 16px; box-shadow: 0 12px 40px rgba(0,0,0,.45); font-size: 13.5px; }
#pass-ask h3 { margin: 0 0 10px; font-size: 16px; color: var(--text, #e6e9ee); }
#pass-ask .why { margin: 0 0 10px; color: var(--danger, #e5484d); font-size: 13px; line-height: 1.5; }
#pass-ask .why:empty { display: none; }
#pass-ask input[type=password] { width: 100%; box-sizing: border-box; height: 38px; font-size: 15px; padding: 0 12px; background: #0f1319; color: var(--text, #e6e9ee); border: 1px solid var(--line, #262c36); border-radius: 8px; outline: none; }
#pass-ask input[type=password]:focus { border-color: var(--accent, #A32931); }
#pass-ask label { display: inline-flex; flex-direction: row; align-items: center; gap: 7px; margin: 12px 0 0; color: var(--muted, #8b94a3); font-size: 13px; cursor: pointer; user-select: none; }
#pass-ask input[type=checkbox] { width: 15px; height: 15px; margin: 0; padding: 0; flex: 0 0 auto; accent-color: var(--accent, #A32931); cursor: pointer; }
#pass-ask .hint { margin: 10px 0 0; color: var(--muted, #8b94a3); font-size: 12px; line-height: 1.5; }
#pass-ask .hint:empty { display: none; }
#pass-ask .row { display: flex; align-items: center; gap: 8px; justify-content: flex-end; margin-top: 16px; }
#pass-ask button { height: 32px; padding: 0 14px; border-radius: 8px; border: 1px solid var(--line, #262c36); background: transparent; color: var(--text, #e6e9ee); cursor: pointer; width: auto; margin: 0; font-size: 13px; }
#pass-ask button:hover { background: rgba(255,255,255,.06); }
#pass-ask button[type=submit] { background: var(--accent, #A32931); border-color: var(--accent, #A32931); color: #fff; font-weight: 500; }
#pass-ask button[type=submit]:hover { background: var(--accent-2, #8A2229); border-color: var(--accent-2, #8A2229); }
#pass-ask .row .grow { flex: 1; }
#pass-ask button.link { border: 0; padding: 0; height: auto; color: #7cb8ff; background: none; font-size: 13px; text-align: left; }
#pass-ask button.link:hover { background: none; text-decoration: underline; }
#pass-ask .code { margin: 14px 0 6px; font-size: 34px; letter-spacing: 10px; font-weight: 700; text-align: center; font-variant-numeric: tabular-nums; color: var(--text, #e6e9ee); }
#pass-ask .code:empty { display: none; }
#pass-ask .wait { margin: 0 0 6px; color: var(--muted, #8b94a3); line-height: 1.6; }
:root[data-theme="light"] #pass-ask { background: rgba(15, 23, 42, .35); }
:root[data-theme="light"] #pass-ask form { box-shadow: 0 12px 32px rgba(15, 23, 42, .16); }
:root[data-theme="light"] #pass-ask input[type=password] { background: #ffffff; }
:root[data-theme="light"] #pass-ask button:hover { background: rgba(15, 23, 42, .05); }
:root[data-theme="light"] #pass-ask button.link { color: #1d4ed8; }
:root[data-theme="light"] #pass-ask button.link:hover { background: none; }`;
    document.head.append(css);
  }
};
askPass.open = (name, why, noAsk) => {
  return new Promise((done) => {
    const box = document.createElement('div');
    box.id = 'pass-ask';
    box.innerHTML = '<form><h3></h3><p class="why"></p><input type="password" autocomplete="off" placeholder="验证码或固定密码" aria-label="验证码或固定密码">'
      + (canKeep() ? '<label><input type="checkbox"><span>记住密码</span></label>' : '')
      + '<div class="row">' + (canAskPeer() && !noAsk ? '<button type="button" class="link" id="pass-ask-peer">不知道密码？请对方同意</button>' : '') + '<span class="grow"></span><button type="button" id="pass-ask-cancel">取消</button><button type="submit">连接</button></div></form>';
    box.querySelector('h3').textContent = '连接“' + (name || '这台设备') + '”';
    box.querySelector('.why').textContent = why || '';
    const form = box.querySelector('form'), input = box.querySelector('input[type=password]'), keep = box.querySelector('input[type=checkbox]');
    if (keep) keep.checked = EMBED.remember !== false;
    const end = (v) => { box.remove(); done(v); };
    form.onsubmit = (e) => {
      e.preventDefault();
      const p = input.value.trim();
      if (!p) { input.focus(); return; }
      end({ pass: p, remember: !!(keep && keep.checked) });
    };
    box.querySelector('#pass-ask-cancel').onclick = () => end(null);
    const peer = box.querySelector('#pass-ask-peer');
    if (peer) peer.onclick = () => end({ ask: true });
    // 远控舞台在窗口上监听键盘：这里的按键不往外传
    box.addEventListener('keydown', (e) => { e.stopPropagation(); if (e.key === 'Escape') end(null); });
    box.addEventListener('keyup', (e) => e.stopPropagation());
    document.body.append(box);
    setTimeout(() => input.focus(), 0);
  });
};
// “等对方同意”的小窗（和问密码的小窗同一个样子）：先是“正在发送请求”，对方弹出询问后显示核对码和倒计时。onCancel：点了取消
function askWaitBox(name, onCancel) {
  askPass.css && askPass.css();
  const old = document.getElementById('pass-ask');
  if (old) old.remove();
  const box = document.createElement('div');
  box.id = 'pass-ask';
  box.innerHTML = '<form><h3></h3><p class="wait"></p><div class="code" aria-label="核对码"></div><p class="hint"></p><div class="row"><span class="grow"></span><button type="button">取消</button></div></form>';
  box.querySelector('h3').textContent = '请“' + (name || '这台设备') + '”同意';
  const wait = box.querySelector('.wait'), code = box.querySelector('.code'), hint = box.querySelector('.hint');
  wait.textContent = '正在把请求发给对方…';
  let timer = 0;
  box.querySelector('form').onsubmit = (e) => e.preventDefault();
  box.querySelector('button').onclick = () => onCancel();
  box.addEventListener('keydown', (e) => { e.stopPropagation(); if (e.key === 'Escape') onCancel(); });
  box.addEventListener('keyup', (e) => e.stopPropagation());
  document.body.append(box);
  return {
    wait(c, secs) {
      const end = Date.now() + secs * 1000;
      code.textContent = c;
      hint.textContent = '对方的屏幕上弹出了询问，上面也有一个核对码。可以让对方念一下：和这里的一样，才说明对方同意的是你这次请求。';
      const tick = () => { wait.textContent = '等对方同意…（' + Math.max(0, Math.ceil((end - Date.now()) / 1000)) + ' 秒内没人理会自动取消）'; };
      tick();
      timer = setInterval(tick, 1000);
    },
    close() { clearInterval(timer); box.remove(); },
  };
}
const sigCall = (o) => new Promise((ok, fail) => {
  if (!sig || sig.readyState !== 1) return fail(new Error('没有连上服务器'));
  const rid = Math.random().toString(36).slice(2);
  sigPending.set(rid, { ok, fail });
  sig.send(JSON.stringify({ ...o, rid }));
  setTimeout(() => { if (sigPending.delete(rid)) fail(new Error('服务器没有回应')); }, 15000);
});
// 远程开机：服务器在同一局域网里找一台在线的被控端代发魔术包
async function wakeDevice(d, btn) {
  if (btn) btn.disabled = true;
  try {
    const r = await sigCall({ type: 'wake', device: d.id });
    toast('已经让“' + r.relays.join('、') + '”发出开机信号，稍等一两分钟看设备是否上线', 6000);
  } catch (e) { toast('开机失败：' + e.message, 6000); }
  if (btn) setTimeout(() => (btn.disabled = false), 5000);
}

// ================= 设备列表 =================
const OS = { darwin: 'Mac', win32: 'Win', linux: 'Linux' };
// 一体客户端打开控制台时会带上 ?self=本机设备码
const SELF_ID = new URLSearchParams(location.search).get('self') || '';
// ---- 设备列表上的“直连 / 中继”（规范 5.4；和 frontend/src/common/reach.js 是同一套判断，改一边要改另一边）----
// 依据：设备自报的 reach、本机这一端的 NAT（reachSelf）、本机最近一次连这台实际走的通路（sd_path，下面 notePath 记）。只是提示
const RELAY_TIP = '远控将会走服务器中继，会受中继服务器带宽限制速率';
const lsJson = (k, d) => { try { return JSON.parse(localStorage.getItem(k) || 'null') || d; } catch { return d; } };
const lsPut = (k, v) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch {} };
// 远控时记下这台设备实际走的路：{ <设备码>: { p: 'direct' | 'relay', at } }，7 天内有效。手动固定走中继的不记
function notePath(id, relay) {
  if (!id) return;
  const m = lsJson('sd_path', {}), p = relay ? 'relay' : 'direct', old = m[id];
  if (old && old.p === p && Date.now() - old.at < 3600e3) return;
  m[id] = { p, at: Date.now() };
  const ids = Object.keys(m).sort((a, b) => m[b].at - m[a].at);
  for (const k of ids.slice(200)) delete m[k];
  lsPut('sd_path', m);
}
// 本机这一端：'hard'（对称型 NAT）/ 'ok' / null（没测出来）。建一个空连接向几台 STUN 问映射，同一个本地端口出来的映射端口不同就是对称型
let reachSelf = null, reachProbing = null;
function probeSelfNat() {
  if (reachProbing || typeof RTCPeerConnection !== 'function') return;
  const c = lsJson('sd_selfnat', null);
  if (c && Date.now() - c.at < 30 * 60e3) { reachSelf = c.v; reachProbing = true; return; }
  const stun = [...new Set([...ice.flatMap((x) => [].concat(x.urls || [])).filter((u) => /^stun:/.test(u)), 'stun:stun.chat.bilibili.com:3478', 'stun:stun.hitv.com:3478', 'stun:stun.l.google.com:19302'])];
  reachProbing = (async () => {
    let pc;
    try {
      pc = new RTCPeerConnection({ iceServers: stun.map((u) => ({ urls: u })) });
      const lines = [];
      pc.onicecandidate = (e) => { if (e.candidate && e.candidate.candidate) lines.push(e.candidate.candidate); };
      pc.createDataChannel('probe');
      await pc.setLocalDescription(await pc.createOffer());
      await new Promise((r) => { const t = setTimeout(r, 5000); pc.onicegatheringstatechange = () => { if (pc.iceGatheringState === 'complete') { clearTimeout(t); r(); } }; });
      const cs = lines.map((l) => { const p = l.replace(/^a=/, '').split(/\s+/), i = p.indexOf('rport'); return { proto: (p[2] || '').toLowerCase(), addr: p[4] || '', port: p[5], type: p[7], rport: i > 0 ? p[i + 1] : '' }; }).filter((x) => x.proto === 'udp');
      const hosts = cs.filter((x) => x.type === 'host').length, g = new Map();
      for (const x of cs) {
        if (x.type !== 'srflx' || !/^\d+\.\d+\.\d+\.\d+$/.test(x.addr)) continue;
        const k = x.rport && x.rport !== '0' ? x.rport : hosts <= 1 ? 'one' : '';
        if (k) (g.get(k) || g.set(k, new Set()).get(k)).add(x.addr + ':' + x.port);
      }
      reachSelf = !g.size ? null : [...g.values()].some((v) => v.size > 1) ? 'hard' : 'ok';
      if (reachSelf) lsPut('sd_selfnat', { v: reachSelf, at: Date.now() });
      if (reachSelf === 'hard' && lastList) renderDevices(lastList);
    } catch {} finally { try { pc && pc.close(); } catch {} }
  })();
}
// 这台设备标什么：null = 不标；否则 { direct, tip }
function reachTag(d) {
  if (!d || d.online === false || d.id === SELF_ID) return null;
  const last = lsJson('sd_path', {})[d.id];
  if (last && Date.now() - last.at < 7 * 86400e3) return last.p === 'direct' ? { direct: true, tip: '上次连接走的是点对点直连' } : { direct: false, tip: RELAY_TIP + '（上次连接就是走的中继）' };
  const r = d.reach;
  if (!r || !r.nat || r.nat === 'unknown') return null;
  if (r.nat === 'open') return { direct: true, tip: '对方有公网地址，可以点对点直连' };
  if (r.nat === 'easy') { probeSelfNat(); if (reachSelf !== 'hard') return { direct: true, tip: '对方的网络适合打洞，一般能点对点直连' }; return { direct: false, tip: RELAY_TIP + '（本机所在的网络不适合打洞）' }; }
  return { direct: false, tip: RELAY_TIP + '（对方的网络不适合打洞' + (r.v6 ? '；两边都有 IPv6 时仍可能直连' : '') + '）' };
}
let lastList = null;
function renderDevices(list) {
  lastList = list;
  const box = $('#device-list');
  box.textContent = '';
  // 列表里现在也带着不在线的和别人的设备（备注、分组在客户端里管理）；网页版只列在线的
  // 离线但可以远程开机的设备也列出来（只给“开机”按钮）
  list = list.filter((d) => d.online !== false || d.wol);
  $('#device-empty').hidden = list.length > 0;
  for (const d of list) {
    if (d.online === false) {
      const el = document.createElement('div');
      el.className = 'card device off';
      el.innerHTML = '<div class="head"><div class="os"></div><div style="min-width:0"><div class="name"></div><div class="id"></div></div></div>' +
        '<div class="actions"><button class="primary">开机</button></div>';
      el.querySelector('.os').textContent = OS[d.platform] || 'PC';
      el.querySelector('.name').textContent = d.name + '（离线）';
      el.querySelector('.id').textContent = d.id.replace(/(\d{3})(?=\d)/g, '$1 ');
      const b = el.querySelector('button');
      b.title = "让“" + (d.wolRelay || "绑定的设备") + "”代发开机信号（需要这台电脑开启了网络唤醒）";
      b.onclick = () => wakeDevice(d, b);
      box.appendChild(el);
      continue;
    }
    const el = document.createElement('div');
    el.className = 'card device';
    el.innerHTML =
      '<div class="head"><div class="os"></div><div style="min-width:0"><div class="name"></div><div class="id"></div></div></div>' +
      '<div class="actions"><button class="primary" data-m="office">办公</button><button data-m="game">游戏</button></div>';
    el.querySelector('.os').textContent = OS[d.platform] || 'PC';
    el.querySelector('.name').textContent = d.name + (d.id === SELF_ID ? '（本机）' : '') + (d.via ? '（经 ' + d.via + ' 桥接）' : '');
    el.querySelector('.id').textContent = d.id.replace(/(\d{3})(?=\d)/g, '$1 ');
    // 在线状态和直连 / 中继合在一个标记里：圆点绿 = 能直连，橙 = 会走中继；中继的带个提示图标，悬停看说明，触屏点一下弹出来
    const rt = reachTag(d);
    if (d.id !== SELF_ID) {
      const t = document.createElement('span');
      t.className = 'reach ' + (!rt ? 'on' : rt.direct ? 'direct' : 'relay');
      t.textContent = '在线' + (rt ? ' · ' + (rt.direct ? '直连' : '中继') : '');
      if (rt) t.title = rt.tip;
      if (rt && !rt.direct) {
        const i = document.createElement('i');
        i.textContent = 'i';
        t.appendChild(i);
        t.onclick = (e) => { e.stopPropagation(); toast(rt.tip, 4000); };
      }
      el.querySelector('.id').appendChild(t);
    }
    el.querySelectorAll('button').forEach((b) => {
      if (d.id === SELF_ID) {
        b.disabled = true;
        b.title = '不能连接自己';
      } else b.onclick = () => {
        // 验证码 / 固定密码由远控舞台在连接前问（谁的设备都要）
        remote.request({ ...d }, b.dataset.m);
      };
    });
    // 本机排在最后
    if (d.id === SELF_ID) box.appendChild(el);
    else box.insertBefore(el, box.querySelector('.self') || null);
    if (d.id === SELF_ID) el.classList.add('self');
  }
}
// 输入设备码直接连接
$('#code-go').onclick = () => {
  const id = $('#code-id').value.replace(/\D/g, '');
  if (id.length !== 9) return toast('设备码是 9 位数字');
  if (id === SELF_ID) return toast('这是本机的设备码');
  remote.request({ id, name: id.replace(/(\d{3})(?=\d)/g, '$1 '), pass: $('#code-pass').value.trim() }, 'office');
};
for (const id of ['#code-id', '#code-pass']) $(id).onkeydown = (e) => { if (e.key === 'Enter') $('#code-go').click(); };
document.querySelectorAll('.tabs button').forEach((b) => {
  b.onclick = () => {
    document.querySelectorAll('.tabs button').forEach((x) => x.classList.toggle('on', x === b));
    $('#tab-devices').hidden = b.dataset.tab !== 'devices';
    $('#tab-ssh').hidden = b.dataset.tab !== 'ssh';
  };
});

// ================= 远程桌面 =================
const KEYMAP = {
  Space: 'space', Escape: 'escape', Tab: 'tab', Enter: 'return', NumpadEnter: 'enter', Backspace: 'backspace',
  Delete: 'delete', Insert: 'insert', Home: 'home', End: 'end', PageUp: 'pageup', PageDown: 'pagedown',
  ArrowLeft: 'left', ArrowRight: 'right', ArrowUp: 'up', ArrowDown: 'down',
  ShiftLeft: 'shift', ShiftRight: 'right_shift', ControlLeft: 'control', ControlRight: 'right_control',
  AltLeft: 'alt', AltRight: 'right_alt', MetaLeft: 'meta', MetaRight: 'right_meta', ContextMenu: 'menu',
  Backquote: '`', Minus: '-', Equal: '=', BracketLeft: '[', BracketRight: ']', Backslash: '\\',
  Semicolon: ';', Quote: "'", Comma: ',', Period: '.', Slash: '/',
  CapsLock: 'caps_lock', NumLock: 'num_lock', ScrollLock: 'scroll_lock', PrintScreen: 'printscreen',
  NumpadAdd: 'add', NumpadSubtract: 'subtract', NumpadMultiply: 'multiply', NumpadDivide: 'divide', NumpadDecimal: 'numpad_decimal',
};
function keyName(code) {
  if (KEYMAP[code]) return KEYMAP[code];
  let m;
  if ((m = /^Key([A-Z])$/.exec(code))) return m[1].toLowerCase();
  if ((m = /^Digit(\d)$/.exec(code))) return m[1];
  if ((m = /^Numpad(\d)$/.exec(code))) return 'numpad_' + m[1];
  if ((m = /^F(\d{1,2})$/.exec(code))) return 'f' + m[1];
  return null;
}

const isMacLocal = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);
const MODS = new Set(['shift', 'right_shift', 'control', 'right_control', 'alt', 'right_alt', 'meta', 'right_meta', 'caps_lock']);
const SWAP = { meta: 'control', control: 'meta', right_meta: 'right_control', right_control: 'right_meta' };

// 偏好设置（码率 / 帧率 / 分辨率）记在本机
// （读坏了的内容不能让整页白屏：按没存过处理）
const prefs = (() => { try { const v = JSON.parse(localStorage.getItem('sd_prefs') || '{}'); return v && typeof v === 'object' ? v : {}; } catch { return {}; } })();
['r-quality', 'r-fps', 'r-res'].forEach((id) => {
  const el = $('#' + id);
  if (prefs[id] && [...el.options].some((o) => o.value === prefs[id])) el.value = prefs[id];
  el.addEventListener('change', () => {
    prefs[id] = el.value;
    try { localStorage.setItem('sd_prefs', JSON.stringify(prefs)); } catch {}
  });
});
// 远控画面页对 mobile.js / gamepad.js 开放的接口和事件（begin / close / host）
const SD = {
  hooks: {},
  on(ev, f) { (this.hooks[ev] = this.hooks[ev] || []).push(f); },
  emit(ev, ...a) { for (const f of this.hooks[ev] || []) { try { f(...a); } catch (e) { console.warn(ev, e); tele('error', 'err.hook', { hook: ev, msg: String((e && e.message) || e), stack: String((e && e.stack) || '').slice(0, 2000) }); } } },
};
window.SD = SD;
const remote = (() => {
  const video = $('#screen');
  const stage = $('#stage');
  const bar = $('#bar');
  const msg = $('#remote-msg');
  let idDev = ''; // 当前会话的设备码（校验设备身份签名用）
  let pc = null, dc = null, sid = null, mode = 'office', statTimer = null, last = null, hstat = null;
  // 被控端连上时说清的属性（"host"）和之后真变了才发的状态（"state"），见数据通道消息处理；hstat 只有会变的线路数据
  let hostInfo = null;
  // 通路选择：点对点直连丢包严重时，改成只走服务器中继（那条路往往是好的）。按设备记住，下次直接走中继
  let lastDecoded = null, statTick = 0, hudNote = '', lastExit = '', lastRemote = '', decSeen = '';
  let lastDev = null, forceRelay = false, curRelay = false, lossStreak = 0, lossSum = 0, noFrameStreak = 0, pendingReconnect = null;
  // 本机当前经由组网虚拟网卡路由出去的网段（虚拟网段 + 已生效的远端路由，不含真实物理局域网）：
  // 跳过落在这些网段里的非中继 ICE 候选，避免远控 WebRTC 套娃走组网隧道（MTU 1200 会触发 WSAEMSGSIZE 黑屏）
  const MESH_NETS = ((EMBED && Array.isArray(EMBED.meshNets)) ? EMBED.meshNets : []).map((s) => {
    const m = /^(\d+)\.(\d+)\.(\d+)\.(\d+)\/(\d+)$/.exec(String(s).trim());
    if (!m) return null;
    const bits = Number(m[5]);
    if (bits < 1 || bits > 32) return null;
    const ip = (((+m[1] << 24) | (+m[2] << 16) | (+m[3] << 8) | +m[4]) >>> 0);
    const mask = bits === 32 ? 0xffffffff : ((0xffffffff << (32 - bits)) >>> 0);
    return { net: (ip & mask) >>> 0, mask };
  }).filter(Boolean);
  const inMeshNet = (cand) => {
    if (!MESH_NETS.length || !cand || / typ relay/.test(cand)) return false;
    const ipStr = String(cand).split(/\s+/)[4] || '';
    const m = /^(\d+)\.(\d+)\.(\d+)\.(\d+)$/.exec(ipStr);
    if (!m) return false;
    const ip = (((+m[1] << 24) | (+m[2] << 16) | (+m[3] << 8) | +m[4]) >>> 0);
    return MESH_NETS.some((n) => ((ip & n.mask) >>> 0) === n.net);
  };
  // 自动改走中继之后回头比一比：{ n, sum, why }。中继并不比直连好（比如丢包出在对方本地网络，或中继那一段更差），
  // 就改回直连，并在 24 小时内不再自动改走中继——以前切过去就一直走中继，哪怕中继更糟
  let relayEval = null;
  const relayBadKey = (id) => 'sd_relaybad_' + id;
  const relayUseless = (id) => Date.now() - Number(localStorage.getItem(relayBadKey(id)) || 0) < 24 * 3600 * 1000;
  // 记忆最多保留一天：线路问题可能已经解决（比如换了网络、服务器配置改了），不能一次丢包就永远走中继。
  // 键名带版本号：改掉境外 STUN 之前记下的那些全部作废
  const RELAY_DELAY = 2000;
  // 诊断模式：打开后把这次连接的全过程（两端的地址、每条通路的打洞结果、状态变化、每 2 秒的线路数据）
  // 实时报给服务器存成日志，排查“连不上 / 跳中继 / 过一会断开”用。被控端看到会话带这个标记也会同样上报
  let diagOn = localStorage.getItem('sd_diag') === '1';
  // 连上之后中途断了、要自动重连时，后面的重连自动带上诊断（不用再请对方手动打开），出问题的线路在服务器上就有记录可查
  let diagAuto = false;
  const diagging = () => diagOn || diagAuto;
  let connectedAt = 0, failRetry = 0;
  // ---- 长时间无操作自动暂停画面（省中继流量）----
  // 走中继的会话里，控制端 idlePauseMin 分钟没有键鼠触控：断开这次会话，停在最后一帧，盖一句“画面已暂停”，
  // 点一下或按任意键原地重连。断开会话而不是让被控端停推流，是因为这样对所有已经装好的被控端都成立，中继流量也彻底停掉。
  // 直连不受影响（档位只管占服务器资源的中继）。观看模式、副屏、预览不暂停
  let lastAct = Date.now(), idleStop = null;
  const idleResume = () => {
    if (!idleStop || sid || pc || $('#v-remote').hidden) return false;
    const x = idleStop;
    idleStop = null;
    setMsg('正在继续…');
    tele('log', 'sess.idle-resume', { device: x.d.id, paused: Math.round((Date.now() - x.at) / 1000) });
    request(x.d, x.m);
    return true;
  };
  for (const ev of ['pointerdown', 'pointermove', 'keydown', 'wheel', 'touchstart']) {
    addEventListener(ev, (e) => {
      lastAct = Date.now();
      if (ev !== 'pointermove' && idleResume() && e.cancelable) e.preventDefault();
    }, { capture: true, passive: ev === 'pointermove' || ev === 'wheel' || ev === 'touchstart' });
  }
  setInterval(() => {
    if (!idlePauseMin || !pc || !sid || !connectedAt || !curRelay || VIEW || PREVIEW || EXTEND || idleStop) return;
    if (Date.now() - lastAct < idlePauseMin * 60e3) return;
    // 停在最后一帧：截一张放进 poster（只在本机，不上传）
    try {
      const c = document.createElement('canvas');
      c.width = video.videoWidth; c.height = video.videoHeight;
      if (c.width && c.height) { c.getContext('2d').drawImage(video, 0, 0); video.poster = c.toDataURL('image/jpeg', 0.7); }
    } catch {}
    idleStop = { d: lastDev, m: mode, at: Date.now() };
    tele('log', 'sess.idle-pause', { device: lastDev && lastDev.id, min: idlePauseMin });
    close('长时间没有操作，画面已暂停', undefined, 'idle');
  }, 10000);
  // 每条都进本机的环形缓冲（出事时随事故整包上传）；开了诊断才像以前一样经信令实时发给服务器
  const diag = (ev, d) => { tele('log', 'diag.' + ev, d, 'debug'); return diagging() && sid && sigSend({ type: 'diag', sid, ev, d }); };
  // 这次会话什么时候开始的（记时长用）
  let beganAt = 0;
  const candBrief = (c) => String((c && c.candidate) || '').replace(/^candidate:\S+ \d+ /, '').replace(/ generation.*$/, '');
  const relayKey = (id) => 'sd_relay2_' + id;
  const relayPinned = (id) => Date.now() - Number(localStorage.getItem(relayKey(id)) || 0) < 24 * 3600 * 1000;
  // 本端能不能解 H.265：能的话告诉被控端，它的显卡也能编就用 H.265（同画质省三成码率）。
  // localStorage sd_h265=0 可手动关掉；这台设备用 H.265 解不出画面时本次打开期间自动退回 H.264
  const canH265 = (id) => {
    try {
      if (localStorage.getItem('sd_h265') === '0' || sessionStorage.getItem('sd_noh265_' + id)) return false;
      // Windows 上的 Edge 内核（客户端窗口 WebView2、Edge 浏览器）：0.12.71 给 WebView2 打开 H.265 接收后，
      // 它报“能解”，可一收到 H.265 画面渲染进程就崩（页面变成浏览器错误页，部分 Windows 机型 3～5 秒就崩）。一律用 H.264
      if (/Windows/.test(navigator.userAgent) && /Edg\//.test(navigator.userAgent)) return false;
      return RTCRtpReceiver.getCapabilities('video').codecs.some((c) => /^video\/(h265|hevc)$/i.test(c.mimeType));
    } catch { return false; }
  };
  let h265Stuck = 0;
  // Windows 上的 Edge 内核：WebRTC 不认 H.265，但能用 WebCodecs 硬解时，请被控端把 H.265 装进 H.264 外壳发来（见 h265wc.js）。
  // sd_wc=0 可关掉；某台设备解出问题时本次打开期间对它不再用（sd_nowc_<设备>）
  let wcOk = false, wcWant = false, wcRx = null;
  // 原生解码（客户端：Mac 默认开，Windows 是试验功能，见 native/src/ndec/）：客户端注入了本机服务的地址，就由客户端程序解码、显示，
  // 这条路只要编码帧变换、不要 WebCodecs
  const ndec = EMBED && EMBED.ndec && window.SDWC && SDWC.canTransform && SDWC.canTransform() ? EMBED.ndec : null;
  // only444（Windows 客户端 + NVIDIA 显卡）：客户端只接真彩会话的画面（NVDEC 硬解 H.265 4:4:4），普通画质照旧由网页内核解。
  // ndecAll：所有画面都交给客户端解的情况
  const ndecAll = ndec && !ndec.only444 ? ndec : null;
  if (window.SDWC && SDWC.probe) SDWC.probe().then((v) => { wcOk = v; });
  // 真彩（4:4:4）：本端实测能解哪几种 4:4:4（见 h265wc.js 的 probe444），用户在“画质”里打开（sd_c444=1，本机记住）时请被控端编 4:4:4。
  // 被控端要能硬件编 4:4:4（Windows 的 NVIDIA 显卡；Apple 芯片的 Mac，只编 H.265 4:4:4）才会真的启用；码流装在 H.264 外壳里，
  // 由 WebCodecs（能保住色度时）、客户端自带的解码器或网页内置的软件解码器（WebAssembly）解，画面都由页面 / 客户端自己画。
  // 页内预览、无线副屏不用；某台设备解出问题时本次打开期间对它不再用（sd_noc444_<设备>）
  // c444Ok：undefined = 还在检测；null = 测过了，哪种 4:4:4 都解不了；{h265, h264, prefer} = 能解的格式（prefer：请被控端优先编哪种）
  let c444Ok, c444Want = false, c444Told = false;
  const c444On = () => { try { return localStorage.getItem('sd_c444') === '1'; } catch { return false; } };
  const canC444 = (id) => {
    try {
      if (!(!!c444Ok && c444On() && (!ndec || ndec.c444) && !PREVIEW && !EXTEND && !sessionStorage.getItem('sd_noc444_' + id))) return false;
      // 连接前就知道对方编不了（或者它能编的本机都解不了）：不请求
      const h = hostC444Known[id];
      return !(h && (!h.can || !((h.h265 && c444Ok.h265) || (h.h264 && c444Ok.h264))));
    } catch { return false; }
  };
  // 连接前就知道的“对方能不能编真彩”：设备列表里带的（被控端 0.12.90 起上线时就报），没有就用上次连上时它说的（按设备、版本记在本机）。
  // 知道编不了的，这次连接直接不请求真彩、开关置灰，不用每次连上试一下再关
  const hostC444Known = {};
  function c444Before(device) {
    let h = null;
    const d = device.c444;
    if (d && typeof d === 'object') h = { can: !!(d.h264 || d.h265), h264: !!d.h264, h265: !!d.h265, why: d.why || '' };
    else {
      try {
        const j = JSON.parse(localStorage.getItem('sd_c444host_' + device.id) || 'null');
        // 对方版本变了（升级后可能就能编了）：不信旧的
        if (j && j.ver === (device.version || '')) h = { can: !!j.can, h264: !!j.h264, h265: !!j.h265, why: j.why || '' };
      } catch {}
    }
    if (h) hostC444Known[device.id] = h; else delete hostC444Known[device.id];
    return h;
  }
  // 被控端报来的真彩情况（连上时的 "host" 消息、之后变了才发的 "state" 里的 c444 = {can 能不能编, on 画面是不是 4:4:4, why 用不了的原因}）；
  // null = 还没收到，'old' = 被控端版本太旧不报
  let hostC444 = null;
  // 用不了真彩的原因（空 = 能用）：先看本机，再看对方
  const c444Why = () => {
    if (PREVIEW) return '页内预览不用真彩';
    if (EXTEND) return '无线副屏不用真彩';
    // 客户端自己解码：mac 客户端（VideoToolbox）能解 4:4:4，Windows 客户端（Media Foundation）还不能
    if (ndec && !ndec.c444) return '客户端现在用自带的解码器显示画面，暂不支持真彩';
    // http:// 打开时浏览器根本不提供 WebCodecs（只在 https 下有）：说清楚换地址就行，不是浏览器不行
    if (!window.isSecureContext && location.protocol === 'http:') return `当前用 http:// 打开，浏览器只在 https:// 下提供解码接口；改用 https://${location.host} 打开就能用（从控制台进来会自动切换）`;
    if (!window.SDWC || !SDWC.probe444) return '本机浏览器不支持 WebCodecs，解不了真彩画面';
    if (c444Ok === undefined) return '正在检测本机能不能解真彩画面…';
    // 缺接口（c444detail 没有）和实测解不出 4:4:4 分开说：手机浏览器大多是后者，硬件解码器只解 4:2:0
    if (!c444Ok) return SDWC.c444detail
      ? '本机浏览器解不了 4:4:4 画面，也跑不了网页内置的软件解码器（要支持 WebAssembly SIMD 的浏览器：Chrome 91、Safari 16.4、Firefox 89 及以上）'
      : '本机浏览器缺少解真彩要用的接口（WebCodecs 或编码帧变换），解不了 4:4:4 画面';
    try { if (lastDev && sessionStorage.getItem('sd_noc444_' + lastDev.id)) return '真彩画面在这台设备上解码出过问题，这次已停用；关掉远控窗口重新打开可以再试'; } catch {}
    if (hostC444 === 'old') return '对方的被控端版本太旧，升级后才能用真彩';
    if (hostC444 && !hostC444.can) return hostC444.why || '对方电脑不支持真彩';
    // 对方能编的 4:4:4 格式本机都解不了（例如 Mac 只编 H.265 4:4:4、手机只能软解 H.264 4:4:4）：置灰，不用等打开后再提示
    if (hostC444 && typeof hostC444.h265 === 'boolean' && !((hostC444.h265 && c444Ok.h265) || (hostC444.h264 && c444Ok.h264))) {
      const enc = hostC444.h264 && hostC444.h265 ? 'H.264 / H.265' : hostC444.h264 ? 'H.264' : 'H.265';
      return `对方电脑只能编 ${enc} 的 4:4:4，本机浏览器只能解 ${c444Ok.h264 ? 'H.264' : 'H.265'} 的 4:4:4（普通 H.265 能解，4:4:4 是另一档）`;
    }
    return '';
  };
  // 各台设备能编哪几种 4:4:4（上次连上时被控端说的），用来提前判断这次真彩由谁解
  const hostEnc444 = {};
  // 这次真彩会由页面里的软件解码器（WebAssembly）解吗：按被控端会挑的格式（优先 H.265，控制端说了偏向 H.264 且对方能编时用 H.264）看检测结果
  const c444Soft = (id) => {
    if (!c444Ok || ndec || !window.SDWC || !SDWC.c444via) return false;
    const enc = hostEnc444[id] || { h264: true, h265: true };
    const ok265 = c444Ok.h265 && enc.h265, ok264 = c444Ok.h264 && enc.h264;
    const fmt = ok265 && !(ok264 && c444Ok.prefer === 'h264') ? 'h265' : ok264 ? 'h264' : '';
    return !!fmt && SDWC.c444via[fmt] === 'wasm';
  };
  // 本机屏幕的刷新率：数 40 次重绘的间隔估出来（浏览器没有直接给的接口），凑到常见的档位上；估不出来（页面在后台、
  // 省电模式把重绘压到 30 次）就是 0 = 不知道。帧率上限默认跟着它走：超过本机刷新率的帧显示不出来，白占码率和解码；
  // 游戏模式不限（多出来的帧能让显示的那一帧更新一点，延迟低几毫秒）
  let localHz = 0;
  // 对方虚拟屏的情况（随显示器列表来）：ok 能建、on 开着、hz 最高刷新率（老版本不报 = 0）、cur 现在看的就是虚拟屏、id 虚拟屏的编号
  let vdInfo = {};
  function measureHz() {
    if (document.hidden || !window.requestAnimationFrame) return;
    const ts = [];
    const step = (t) => {
      ts.push(t);
      if (ts.length < 41) { requestAnimationFrame(step); return; }
      const d = ts.slice(1).map((v, i) => v - ts[i]).sort((a, b) => a - b);
      const raw = 1000 / d[d.length >> 1];
      const hz = [60, 75, 90, 100, 120, 144, 165, 180, 240].reduce((a, b) => (Math.abs(b - raw) < Math.abs(a - raw) ? b : a));
      if (!(raw > 45) || Math.abs(hz - raw) > hz * 0.08 || hz === localHz) return;
      localHz = hz;
      tele('log', 'ui.local-hz', { hz, raw: Math.round(raw * 10) / 10 });
      window.dispatchEvent(new Event('sd-local-hz'));
    };
    requestAnimationFrame(step);
  }
  measureHz();
  // 窗口拖到另一块屏幕、从后台回来：重新量
  document.addEventListener('visibilitychange', () => setTimeout(measureHz, 500));
  window.addEventListener('focus', () => setTimeout(measureHz, 500));
  // 软件解码吃 CPU：限制分辨率和帧率（手机 1080p / 30 帧，电脑 2K / 60 帧）。实测 Apple 芯片上 2K 4:4:4 动态画面 H.265 每帧约 7 毫秒，手机慢 3～5 倍
  const softCap = () => (document.documentElement.classList.contains('mobile') ? { res: 1080, fps: 30 } : { res: 1440, fps: 60 });
  // 真彩正在用（或者正在请求、对方还没回话）：“画质”按钮描七彩边
  const c444Active = () => c444On() && !c444Why() && !(hostC444 && hostC444.on === false && sid);
  // ---------- AV1 ----------
  // 同画质下码率比 H.265 再省两三成，对方要新显卡才能硬件编（NVIDIA RTX 40 系、Intel Arc、AMD RX 7000 起）。
  // 不设开关，和 H.265 / H.264 一样自己挑：本机的 WebRTC 能硬件解 AV1 就告诉被控端，它能硬件编、这一场又没用真彩（AV1 不编 4:4:4）时就用，
  // 走标准的 AV1 视频轨，由网页内核直接解（不走 H.265 外壳，客户端自带的解码器这一场也不接管画面，见 ontrack）。
  // 只有软件解码的机器不要（高分辨率、高帧率吃 CPU）；localStorage sd_av1=0 可手动关掉；
  // 某台设备的 AV1 解不出画面时本次打开期间对它不再用（sd_noav1_<设备>）
  const av1Dec = (() => { try { return RTCRtpReceiver.getCapabilities('video').codecs.some((c) => /^video\/av1$/i.test(c.mimeType)); } catch { return false; } })();
  // 本机解 AV1 是不是硬件解（只有软件解码的机器不要 AV1）。页面一打开就要连接，等不了异步的探测，所以：
  // - Safari 内核（含 Mac 客户端的窗口）：它只在有硬件解码器的机器上才把 AV1 列进 WebRTC 能力里，列了就算；
  //   这个内核里按 WebRTC 问解码能力的接口问不出结果（上一版这样问，Mac 客户端里结果一次都没报上来）
  // - 其他内核：用上次探测记下的结果（sd_av1hw），每次打开再问一遍更新它，头一次打开的那一场还不知道、先不用
  const av1Webkit = /AppleWebKit/.test(navigator.userAgent) && !/Chrome|Chromium|Edg\//.test(navigator.userAgent);
  let av1Hw = av1Webkit ? av1Dec : (() => { try { return localStorage.getItem('sd_av1hw') === '1'; } catch { return false; } })();
  tele('log', 'av1.cap', { dec: av1Dec, hw: av1Hw, webkit: av1Webkit });
  if (av1Dec && !av1Webkit) {
    try {
      navigator.mediaCapabilities.decodingInfo({ type: 'webrtc', video: { contentType: 'video/AV1', width: 1920, height: 1080, bitrate: 8e6, framerate: 60 } })
        .then((r) => {
          const hw = !!(r && r.supported && r.powerEfficient);
          if (hw !== av1Hw) tele('log', 'av1.probe', { hw });
          av1Hw = hw;
          try { localStorage.setItem('sd_av1hw', hw ? '1' : '0'); } catch {}
        }).catch((e) => tele('log', 'av1.probe', { err: String((e && e.name) || e).slice(0, 40) }));
    } catch {}
  }
  const canAv1 = (id) => {
    try { return av1Dec && av1Hw === true && !PREVIEW && !EXTEND && localStorage.getItem('sd_av1') !== '0' && !sessionStorage.getItem('sd_noav1_' + id); } catch { return false; }
  };
  // 这一场是不是 AV1（被控端发来的提议里写着）
  let av1Live = false;
  // HDR：本机这块屏幕现在是 HDR（窗口挪到别的屏会变，所以每次连接时问）、又能解 10 位时告诉被控端（opts.hdr），
  // 它的显示器开着 HDR、显卡能编 10 位就原样按 HDR10（10 位、BT.2020、PQ）发；否则和以前一样由它换算成普通画面。
  // 目前能解的只有标准的 AV1 视频轨（网页内核直接解并按 HDR 显示）。
  // 默认不开：要在画质面板“色彩”里选 HDR（localStorage sd_hdr=1）。以前满足条件就自动开，亮度余量小的 HDR 屏上画面整体发灰、
  // 又用不了真彩，看桌面反而更差（同类软件也都是默认关、需要时再开）
  const hdrScreen = () => { try { return matchMedia('(dynamic-range: high)').matches; } catch { return false; } };
  const hdrOn = () => { try { return localStorage.getItem('sd_hdr') === '1'; } catch { return false; } };
  // 为什么选不了 HDR（空 = 能选）
  const hdrWhy = () => {
    if (PREVIEW) return '页内预览不用 HDR';
    if (EXTEND) return '无线副屏不用 HDR';
    if (!hdrScreen()) return '本机这块屏幕不是 HDR 屏，或系统里没打开 HDR';
    if (!av1Dec || av1Hw !== true) return 'HDR 画面用 AV1 发，本机没有 AV1 硬件解码';
    try { if (localStorage.getItem('sd_av1') === '0' || (lastDev && sessionStorage.getItem('sd_noav1_' + lastDev.id))) return 'AV1 在这台设备上停用了，HDR 要用 AV1'; } catch {}
    if (hostInfo && hostInfo.hdr && typeof hostInfo.hdr === 'object' && !hostInfo.hdr.can) return '对方显示器没开 HDR，或对方显卡编不了 10 位画面';
    return '';
  };
  const hdrWant = (id) => (hdrOn() && !c444On() && canAv1(id) && hdrScreen() ? { av1: true } : undefined);
  // 选 HDR（要换编码方式，连着的话重连一次）。和真彩互斥：选了 HDR 就把真彩关掉
  function setHdr(on) {
    if (on === hdrOn() && !(on && c444On())) return false;
    try { localStorage.setItem('sd_hdr', on ? '1' : '0'); } catch {}
    let c4 = false;
    if (on && c444On()) { try { localStorage.setItem('sd_c444', '0'); } catch {} c4 = true; }
    tele('log', 'hdr.toggle', { on });
    c444UI();
    if (c4) profEdited();
    if (pc && sid && lastDev) reconnect(on ? '正在切换到 HDR 画面…' : '正在关闭 HDR…', undefined, 'manual');
    return true;
  }
  // 被控端说这一路正在按 HDR 发（host / state 里的 hdr.on）；本机解出来的画面是不是真的 HDR（PQ 曲线）：null = 还没看 / 这个内核看不了
  let hostHdr = false, hdrSeen = null;
  // 两头都通了才算：被控端在按 HDR 发、本机屏幕是 HDR、解出来的画面没有被认成普通画面
  const hdrLive = () => hostHdr && !!sid && hdrScreen() && hdrSeen !== false;
  // 从正在播的画面取一帧看它的色彩参数（能取的内核才有结论）
  const hdrProbe = () => {
    if (!hostHdr || !video || !video.videoWidth || typeof VideoFrame !== 'function') return;
    try {
      const f = new VideoFrame(video);
      const cs = f.colorSpace || {};
      f.close();
      if (!cs.transfer) return;
      const ok = cs.transfer === 'pq' || cs.transfer === 'hlg';
      if (ok !== hdrSeen) { hdrSeen = ok; tele('log', 'hdr.frame', { ok, transfer: cs.transfer, primaries: cs.primaries, matrix: cs.matrix, full: cs.fullRange }); setSummary(); }
    } catch {}
  };

  // 开 / 关真彩（要换编码方式，连着的话重连一次）。user：是人点的（会把模式带到“自定义”），预设切换时不算
  function setC444(on, user) {
    if (on === c444On()) return false;
    try { localStorage.setItem('sd_c444', on ? '1' : '0'); } catch {}
    // 和 HDR 互斥：开真彩（人点的或切到办公模式）就把 HDR 关掉
    if (on && hdrOn()) { try { localStorage.setItem('sd_hdr', '0'); } catch {} tele('log', 'hdr.toggle', { on: false, by: 'c444' }); }
    tele('log', 'c444.toggle', { on });
    c444UI();
    if (user) profEdited();
    if (pc && sid && lastDev) reconnect(on ? '正在切换到真彩画质…' : '正在切换到普通画质…', undefined, 'manual');
    return true;
  }
  // 按当前情况刷新“色彩”开关：用不了时“真彩”置灰、ⓘ 显示原因；能用但这一路没开成（画面太大等）时也给 ⓘ 说明
  function c444UI() {
    const c4 = $('#r-c444'), std = $('#r-c444-std'), lab = $('#r-c444-lab'), tip = $('#r-c444-tip'), why = $('#r-c444-why');
    if (!c4) return;
    const no = c444Why();
    let note = no || (c444On() && hostC444 && hostC444.on === false && sid && hostC444.why) || '';
    if (!note && lastDev && c444Soft(lastDev.id)) {
      const cap = softCap();
      note = `本机浏览器的解码器保不住 4:4:4 的色度，真彩改由网页内置的软件解码器解（WebAssembly，占 CPU 较多，画面最高 ${cap.res}p、${cap.fps} 帧）`;
    }
    // HDR 那一段：选不了时置灰，原因写在悬停提示里（多数屏幕都不是 HDR 屏，不占 ⓘ）
    const hd = $('#r-hdr'), hdLab = $('#r-hdr-lab');
    const noH = hd ? hdrWhy() : 'x';
    if (hd) {
      if (!hdLab.dataset.t) hdLab.dataset.t = hdLab.title;
      hd.disabled = !!noH;
      hd.checked = !noH && hdrOn() && !c444On();
      hdLab.classList.toggle('off', !!noH);
      hdLab.title = hdLab.dataset.t + (noH ? '\n\n现在用不了：' + noH : '');
      // 选了 HDR、也连上了，对方却没按 HDR 发
      if (!note && hd.checked && sid && hostInfo && hostInfo.hdr && typeof hostInfo.hdr === 'object' && !hostHdr) note = 'HDR 这次没开成：对方显示器没开 HDR，或对方显卡编不了 10 位画面，现在是普通画面';
    }
    c4.disabled = !!no;
    c4.checked = !no && c444On() && !(hd && hd.checked);
    std.checked = !c4.checked && !(hd && hd.checked);
    lab.classList.toggle('off', !!no);
    tip.hidden = !note;
    why.textContent = note;
    if (!note) tip.classList.remove('show');
    const btn = $('#r-set');
    if (btn) btn.classList.toggle('c444', c444Active());
  }
  // 客户端自带的解码器能解 4:4:4：不用让网页内核再测（Mac 客户端的 WKWebView 测出来一定是不行；画面由客户端用 VideoToolbox 硬解）
  if (ndec && ndec.c444) c444Ok = { h265: true, h264: ndec.c444h264 !== false };
  else if (window.SDWC && SDWC.probe444) SDWC.probe444().then((v) => {
    c444Ok = v;
    tele('log', 'c444.probe', SDWC.c444detail || {});
    c444UI();
  });
  const canWc = (id) => {
    try {
      // 客户端自己解码时一律走外壳（帧要经页面转交给客户端）：Mac 的 WKWebView 自己也能解 H.265，但那样就不经过客户端了
      if (!ndecAll && (!wcOk || canH265(id))) return false;
      if (localStorage.getItem('sd_wc') === '0' || localStorage.getItem('sd_h265') === '0' || sessionStorage.getItem('sd_nowc_' + id)) return false;
      return true;
    } catch { return false; }
  };
  // 切到后台时断开、等回到前台再连的那台设备
  let resume = null;
  function tryResume() {
    if (!resume || document.hidden || sid || pc) return;
    if (Date.now() - resume.at > 30 * 60 * 1000) { resume = null; setMsg(''); if (LAUNCH) return leave(); show('home'); return; }
    // 信令还没连上：等它连上（收到 ok）再来
    if (!sig || sig.readyState !== 1 || !sigReady) return;
    const r = resume;
    resume = null;
    setMsg('正在重新连接…');
    request(r.d, r.m);
  }
  // 回到前台：连接还在但画面通路已经卡住（后台时探测包发不出去），原地重连一次
  function onVisible() {
    if (resume) return tryResume();
    if (pc && sid && (pc.connectionState === 'disconnected' || pc.connectionState === 'failed')) reconnect('正在恢复连接…', undefined, 'visible');
  }
  // kind：为什么重连（只用于记录；retry / relay / peer / h265 / c444 / relay-revert 这几种算异常，会整包上报）
  function reconnect(text, delay, kind) {
    if (!lastDev || !sid) return;
    pendingReconnect = { d: lastDev, m: mode, text, delay, kind: kind || 'manual' };
    close();
  }
  // 对方那边结束了会话：连上过的就自动重连（最多连续 3 次）。Windows 上解锁、登录会换到另一个用户会话，
  // 被控端的工作进程随之重启，一两秒后就又在线了——不该让人对着“对方已断开”手动点重试
  let peerRetry = 0, peerRetryAt = 0, kicked = false;
  function peerEnded(endSid) {
    if (endSid !== sid) return;
    if (Date.now() - peerRetryAt > 120000) peerRetry = 0;
    // 对方本机的人在浮窗上点了“断开”：尊重对方，不自动连回去
    if (connectedAt && lastDev && peerRetry < 3 && !kicked) {
      peerRetry++;
      peerRetryAt = Date.now();
      diagAuto = true;
      diag('peer-retry', { n: peerRetry });
      return reconnect('对方的程序重新启动了（比如刚解锁或登录），正在自动重连…', 3000, 'peer');
    }
    close('对方已断开', endSid);
  }
  const down = new Set();

  // 观看模式：只看不动，键鼠和剪贴板都不发，只保留画质设置。
  // noCtl：设备的授权名单没给本控制端“键鼠控制”（协议第 3.5 节，设备回 {t:'scope'}），发了对方也不执行，同样不发
  let noCtl = false;
  const send = (o) => dc && dc.readyState === 'open' && !((VIEW || noCtl) && o.t !== 'cfg' && o.t !== 'disp' && o.t !== 'cstat' && o.t !== 'audio' && o.t !== 'kf' && o.t !== 'sec' && o.t !== 'wall') && dc.send(JSON.stringify(o));
  const setMsg = (t) => {
    msg.textContent = t || '';
    msg.hidden = !t;
  };

  let probeWait = null;
  // 正在和对方核对访客密码（还没发 connect）
  let proving = false, proveTok = 0;
  function request(device, m) {
    if (sid || pc || proving) return;
    idleStop = null;
    video.poster = '';
    // 开着真彩、本机还在检测能不能解 4:4:4（最多 3 秒）：等检测完再连，免得头一次连接用不上真彩
    if (c444On() && c444Ok === undefined && window.SDWC && SDWC.probe444 && !PREVIEW && !EXTEND) {
      if (!probeWait) probeWait = SDWC.probe444().catch(() => {}).then(() => { probeWait = null; request(device, m); });
      return;
    }
    // 模式由“画质”面板最上面的 办公 / 游戏 / 自定义 决定（本机记住）；发起方明确要游戏模式的，头一次连接按游戏来
    mode = m === 'extend' ? 'office' : profMode(m);
    lastDev = device;
    forceRelay = !LAN_ONLY && relayPinned(device.id);
    lossStreak = 0;
    lossSum = 0;
    noFrameStreak = 0;
    {
      // 只评估自动改走中继、还没评估过的（这条记录只有自动切换会写，手动开关会把它删掉；以前写下的也算）
      let why = null;
      try { why = JSON.parse(localStorage.getItem('sd_relaywhy_' + device.id) || 'null'); } catch {}
      relayEval = forceRelay && why && !why.judged ? { n: 0, sum: 0, why } : null;
    }
    $('#r-relay').classList.toggle('on', forceRelay);
    $('#r-mode').value = mode;
    syncModeSeg();
    if (window.__sdGkSync) window.__sdGkSync();
    // 客户端自己解码时不说“能直接收 H.265”：否则被控端直接发普通 H.265、不装外壳，帧就被网页内核自己解掉，不经过客户端
    const c444Pre = c444Before(device);
    c444Want = canC444(device.id);
    av1Live = false;
    hostHdr = false; hdrSeen = null;
    wcWant = canWc(device.id);
    c444Told = false;
    // 连接前已经知道的先填上（开关马上置灰并说明原因）；连上后被控端报来的会盖掉它
    hostC444 = c444Pre ? { ...c444Pre, pre: true } : null;
    if (c444Pre && c444On() && !c444Want) tele('log', 'c444.skip', { can: c444Pre.can, h264: c444Pre.h264, h265: c444Pre.h265 });
    hostInfo = null;
    decSeen = '';
    c444UI();
    // 真彩由软件解码器解：分辨率、帧率压到它解得过来的范围（见 cfg）
    softFps = c444Want && c444Soft(device.id) ? softCap().fps : 0;
    softSlow = softFast = 0;
    if (softFps) tele('log', 'c444.soft', { fps: softFps, res: softCap().res });
    const connectOpts = { ...cfg(), clip2: true, h265: !ndecAll && canH265(device.id), h265wc: wcWant, c444: c444Want ? c444Ok : undefined, av1: canAv1(device.id) || undefined, hdr: hdrWant(device.id), view: !!(PREVIEW || VIEW), extend: EXTEND };
    if (canAv1(device.id) || hdrScreen()) tele('log', 'hdr.cap', { screen: hdrScreen(), av1: canAv1(device.id), want: !!connectOpts.hdr });
    const pass = device.pass || (EMBED && EMBED.device === device.id && EMBED.pass) || (LAUNCH && LAUNCH.device === device.id && LAUNCH.pass) || '';
    // 谁的设备都要先和对方直接核对验证码 / 固定密码（guestProve），密码不经过服务器；核对通过后 connect 里只带个标记。
    // 没有密码、或者密码不对：在这一页里问（客户端的远控窗口可以顺手勾“记住密码”报回程序）
    if (proving) return;
    proving = true;
    const tok = ++proveTok;
    (async () => {
      let p = pass, why = '', asked = null, noAsk = false;
      const title = device.remark || device.name || (EMBED && EMBED.name) || device.id;
      // 没有密码、而且是凭对方同意进来的（上次连接、或者入口上就点了“请对方同意”）：直接再去请对方同意，不先弹密码框
      let viaAsk = !p && canAskPeer() && !!(device.viaAsk || (EMBED && EMBED.device === device.id && EMBED.ask) || (LAUNCH && LAUNCH.device === device.id && LAUNCH.ask));
      for (;;) {
        if (!p && !viaAsk) {
          setMsg('');
          asked = await askPass(title, why, noAsk);
          if (!asked) { const e = new Error('没有输入验证码或固定密码，已取消'); e.cancel = true; throw e; }
          if (asked.ask) { viaAsk = true; asked = null; continue; }
          p = asked.pass;
          setMsg('正在核对密码…');
        }
        if (viaAsk) {
          setMsg('');
          try { await guestAsk(device, title); device.viaAsk = true; setMsg('对方已同意，正在连接…'); break; } catch (e) {
            // 对方拒绝、没人理、对方不支持、点了取消：回到输密码的小窗并说明原因（走不通的不再给这个入口）
            viaAsk = false; device.viaAsk = false;
            if (EMBED) EMBED.ask = false;
            if (LAUNCH) LAUNCH.ask = false;
            noAsk = !!(e && e.code === 'noask');
            why = e && e.code === 'cancel' ? '' : String((e && e.message) || e);
            continue;
          }
        }
        try { await guestProve(device.id, p); break; } catch (e) {
          if (!e || !e.wrong || PREVIEW) throw e;
          tele('log', 'guest.wrong', { device: device.id, asked: !!asked });
          why = String(e.message || e); p = '';
        }
      }
      // 记在这次会话里，自动重连时不用再问；在这里新输的，报回客户端程序（勾了“记住密码”才记在本机）
      if (p) {
        device.pass = p;
        if (EMBED && EMBED.device === device.id) EMBED.pass = p;
        if (asked) keepPass(p, asked.remember);
      }
    })().then(() => {
      if (tok !== proveTok) return;
      proving = false;
      if (sid || pc || lastDev !== device) return;
      sigSend({ type: 'connect', device: device.id, opts: connectOpts, gp: true });
    }, (e) => {
      if (tok !== proveTok) return;
      proving = false;
      setMsg('');
      if (lastDev === device) sigRefused(String((e && e.message) || e));
    });
  }
  // 页内预览：只看不操作
  const PREVIEW = !!(EMBED && EMBED.preview);
  // 声音：远端系统声音 + 本机麦克风（web/audio.js）；无线副屏默认静音
  const audio = sdAudio({ video, send, toast, view: VIEW, preview: PREVIEW, extend: EXTEND });
  // 预览框实际有一千多像素宽，720p 放大后发糊：用 1080p、4M、20 帧（码率仍会按线路自动往下调）
  // 真彩由软件解码器（WebAssembly）解时的帧率上限（0 = 不在软件解码）：连上时按设备类型给，解不过来时按实测的每帧耗时往下调
  let softFps = 0, softSlow = 0, softFast = 0;
  const cfg = () => {
    const c = cfg0();
    if (softFps && !PREVIEW) {
      const cap = softCap();
      c.res = Math.min(c.res || cap.res, cap.res);
      c.fps = Math.min(c.fps || softFps, softFps);
    }
    return c;
  };
  const cfg0 = () => (PREVIEW ? { mode: 'office', fps: 20, kbps: 4000, res: 1080, diag: false } : {
    mode,
    fps: EXTEND ? Math.min(+$('#r-fps').value || 60, 60) : effFps(),
    kbps: EXTEND ? Math.min(+$('#r-quality').value || 10000, 12000) : +$('#r-quality').value || autoKbps(),
    res: +$('#r-res').value,
    diag: diagging(),
    // 远程终端：在普通浏览器里请被控端多开一条 term 通道（SuperDesk 自己的窗口另开独立终端窗口，不需要）
    term: !((EMBED && EMBED.tb) || VIEW) });
  if (PREVIEW) {
    // 告诉外层页面“我加载出来了”：外层等不到这句话就知道嵌入被系统拦了，会改用独立窗口
    parent.postMessage({ sd: 'hello' }, '*');
    // 双击：交给外层页面弹出正式的远控窗口（外层会把这个小预览关掉）
    document.addEventListener('dblclick', () => parent.postMessage({ sd: 'popout' }, '*'));
  }

  // ⌘ 和 Ctrl 互换：默认不换，按键原样发过去（以前 Mac 控 Windows 默认互换，Ctrl+字母到远端成了 Win+字母，
  // 游戏组合键全不灵，还会弹 Windows 搜索）。觉得 ⌘C / ⌘V 不顺手的人在工具栏手动打开，本机记住，之后跨系统连接都照此
  let swapMeta = false;
  const swapWanted = () => { try { return localStorage.getItem('sd_swap') === '1'; } catch { return false; } };
  const setSwap = (on) => {
    swapMeta = on;
    $('#r-swap').classList.toggle('on', on);
  };
  // 游戏模式不互换：游戏要的是真的 Ctrl（LOL 的 Ctrl+Q/W/E/R 升级技能），换成 Win 键会弹出 Windows 搜索 / 开始菜单
  const mapKey = (k) => (swapMeta && $('#r-mode').value !== 'game' && SWAP[k]) || k;

  function begin(newSid, device) {
    kicked = false;
    sid = newSid;
    idDev = String((device && device.id) || '');
    $('#r-name').textContent = shownName(device);
    $('#r-name').title = shownName(device) === device.name ? device.name : shownName(device) + '（设备名：' + device.name + '）';
    $('#r-display').hidden = true;
    $('#r-tabs').hidden = true;
    delete $('#r-display').dataset.cur;
    delete $('#r-display').dataset.n;
    setSwap(isMacLocal !== (device.platform === 'darwin') && swapWanted());
    setMsg('正在连接…');
    bar.classList.remove('hide');
    show('remote');
    // 无线副屏只走内网：不给打洞 / 中继服务器，本机就只会收集内网地址
    // H.265 外壳模式要用编码帧变换：浏览器只有老接口时得在建连接时声明（见 h265wc.js）
    const wcLegacy = (wcWant || c444Want) && SDWC.legacy();
    pc = new RTCPeerConnection({ iceServers: LAN_ONLY ? [] : iceAll(), iceTransportPolicy: forceRelay ? 'relay' : 'all', ...(wcLegacy ? { encodedInsertableStreams: true } : {}) });
    audio.begin(pc);
    connectedAt = 0;
    beganAt = Date.now();
    tele('session', sid);
    tele('log', 'sess.begin', { device: device.id, mode, relay: forceRelay, via: PREVIEW ? 'preview' : EXTEND ? 'extend' : EMBED ? 'embed' : LAUNCH ? 'launch' : 'page', how: (LAUNCH && LAUNCH.how) || '', view: VIEW || PREVIEW, platform: device.platform, devVer: device.version });
    diag('begin', { forceRelay, pinnedAt: Number(localStorage.getItem(relayKey(device.id)) || 0), ice: ice.map((x) => x.urls), ua: navigator.userAgent, embed: !!EMBED, dev: device.name, devVer: device.version, mode });
    {
      const p = pc;
      p.oniceconnectionstatechange = () => diag('ice-state', p.iceConnectionState);
      p.onicegatheringstatechange = () => diag('gather-state', p.iceGatheringState);
      p.onsignalingstatechange = () => diag('sig-state', p.signalingState);
      p.onicecandidateerror = (e) => diag('cand-error', { url: e.url, code: e.errorCode, text: e.errorText, addr: e.address, port: e.port });
    }
    if (forceRelay) {
      // 保险：固定走中继却 12 秒都连不上（比如服务器的中继端口没放行），就取消固定、改回自动选择，不能把人卡死在连不上
      const mine = pc;
      setTimeout(() => {
        if (pc === mine && pc.connectionState !== 'connected' && lastDev) {
          diag('relay-revert', { state: pc.connectionState, ice: pc.iceConnectionState });
          localStorage.removeItem(relayKey(lastDev.id));
          toast('服务器中继连不上，已改回自动选择通路', 5000);
          reconnect('中继连不上，正在改回自动选择通路…', undefined, 'relay-revert');
        }
      }, 12000);
    }
    // 代理软件虚拟网卡上的假地址（198.18.x / 198.19.x）及组网虚拟网卡地址不发给对方
    pc.onicecandidate = (e) => {
      const candStr = e.candidate ? e.candidate.candidate : '';
      const isFake = / 198\.1[89]\./.test(candStr);
      const isMesh = !isFake && inMeshNet(candStr);
      if (e.candidate) diag('lcand', candBrief(e.candidate) + (isFake ? '  [代理假地址，不发给对方]' : isMesh ? '  [组网网段，防套娃]' : ''));
      if (!e.candidate || isFake || isMesh) return;
      if (LAN_ONLY && !lanCand(e.candidate.candidate)) return;
      const mine = pc, mySid = sid;
      const go = () => pc === mine && sigSend({ type: 'signal', sid: mySid, data: { candidate: e.candidate } });
      // 直连和中继是“谁先通用谁”，定下来就不换。让中继晚 2 秒参加，给直连留出打洞的时间：
      // 能直连就走直连（不占服务器带宽和中继端口），打不通再由中继兜底，只是多等这 2 秒
      if (!forceRelay && / typ relay/.test(e.candidate.candidate)) setTimeout(go, RELAY_DELAY);
      else go();
    };
    pc.ontrack = (e) => {
      // 尽量压低接收端缓冲，降低延迟
      try { e.receiver.jitterBufferTarget = 0; } catch {}
      try { e.receiver.playoutDelayHint = 0; } catch {}
      audio.track(e);
      // 被控端这一场给的是 AV1（它的提议里写着）：标准视频轨，网页内核直接解，不挂外壳拆包、也不交给客户端
      if (e.track.kind === 'video') {
        // 自动码率的上限按 AV1 算（见 autoKbps）：数据通道通了再告诉被控端
        if (av1Live) { tele('log', 'av1.on', {}); setTimeout(() => { if (av1Live && sid) pushCfg(); }, 3000); }
      }
      if ((wcWant || c444Want) && !av1Live && e.track.kind === 'video' && !wcRx) {
        const dev = lastDev, c444 = c444Want;
        try {
          wcRx = SDWC.attach(e.receiver, {
            video,
            ndec: ndecAll || (c444 ? ndec : null),
            send,
            log: (ev, d) => { tele('log', ev, d); diag(ev, d); },
            // 外壳模式解不好：本次打开期间对这台设备改回普通 H.264
            fail: (why) => {
              if (c444) {
                tele('snap', '真彩解码退回普通画质：' + why);
                try { if (dev) sessionStorage.setItem('sd_noc444_' + dev.id, '1'); } catch {}
                if (lastDev) reconnect('真彩画面解码出了问题，改用普通画质重新连接…', undefined, 'c444');
                return;
              }
              tele('snap', 'H.265 硬解退回 H.264：' + why);
              try { if (dev) sessionStorage.setItem('sd_nowc_' + dev.id, '1'); } catch {}
              if (lastDev) reconnect('H.265 硬解出了问题，改用 H.264 重新连接…', undefined, 'h265');
            },
          });
        } catch (err) {
          diag('wc-attach-error', String(err));
        }
      } else if (wcLegacy && (e.track.kind !== 'video' || av1Live)) SDWC.passthrough(e.receiver);   // 老接口：声明了要变换就每一路都得接上，否则不出帧
      if (wcRx && wcRx.active) wcRx.adopt(e.streams[0]);
      else if (video.srcObject !== e.streams[0]) video.srcObject = e.streams[0];
      video.play().then(() => audio.playing(), () => {});
    };
    pc.ondatachannel = (e) => {
      if (e.channel.label === 'file') return;   // 文件传输已经搬到独立的窗口，这条通道这里不用
      if (e.channel.label === 'clip') return clip.attach(e.channel);   // 剪贴板同步（文字、图片、文件清单）
      if (e.channel.label === 'term') return termPanel.attach(e.channel);
      dc = e.channel;
      dc.onopen = () => {
        setMsg('');
        send({ t: 'cfg', ...cfg() });
        audio.open();
        remoteCursor.ask();
      };
      dc.onmessage = (ev) => onHostMsg(JSON.parse(ev.data));
    };
    pc.onconnectionstatechange = () => {
      if (!pc) return;
      diag('conn-state', pc.connectionState);
      if (pc.connectionState === 'failed') {
        // 连上之后中途断的（线路丢包把保活探测丢光了）：自动原地重连，最多连续 3 次，不把人踢回设备列表
        if (connectedAt && Date.now() - connectedAt > 60000) failRetry = 0;
        if (connectedAt && failRetry < 3 && lastDev) {
          failRetry++;
          diagAuto = true;
          diag('auto-retry', { n: failRetry, lasted: Math.round((Date.now() - connectedAt) / 1000) });
          return reconnect(`线路中断，正在自动重连（第 ${failRetry} 次）…`, undefined, 'retry');
        }
        close(connectedAt ? '连接中断：线路丢包太严重，多次重连都没能恢复' : LAN_ONLY ? '连不上主电脑：无线副屏只走内网，请确认这台设备和主电脑连的是同一个局域网' : '连接失败：网络无法打通，请检查端口转发 / TURN 设置', undefined, 'failed');
      }
      else if (pc.connectionState === 'disconnected') setMsg('网络不稳定，正在恢复…');
      else if (pc.connectionState === 'connected') {
        connectedAt = connectedAt || Date.now(); setMsg('');
        // 无线副屏只走内网：连上后再核对一遍实际走的那条路，对方地址不是内网的就断开（防漏网的地址）
        if (LAN_ONLY) {
          const mine = pc;
          mine.getStats().then((st) => {
            if (pc !== mine) return;
            let pair = null;
            st.forEach((r) => { if (r.type === 'transport' && r.selectedCandidatePairId) pair = st.get(r.selectedCandidatePairId) || pair; });
            if (!pair) st.forEach((r) => { if (r.type === 'candidate-pair' && r.nominated && r.state === 'succeeded') pair = pair || r; });
            const rc = pair && st.get(pair.remoteCandidateId), lc = pair && st.get(pair.localCandidateId);
            const bad = (c) => c && (c.candidateType === 'relay' || c.candidateType === 'srflx' || (c.address && !lanAddr(c.address)));
            tele('log', 'ext.path', { ok: !(bad(rc) || bad(lc)), l: lc && lc.candidateType, r: rc && rc.candidateType });
            if (bad(rc) || bad(lc)) close('无线副屏只走内网：这条连接经过了外网，已断开。请让这台设备和主电脑连同一个局域网', undefined, 'not-lan');
          }).catch(() => {});
        }
      }
    };
    statTimer = setInterval(stats, 1000);
    noCtl = false;
    SD.emit('begin', device);
  }

  // 加一个对方的候选。落在组网路由里的非中继候选跳过（防套娃）；对方的中继地址晚 2 秒再用
  function addCand(c) {
    const mine = pc;
    if (inMeshNet(c.candidate || '')) {
      diag('rcand-skip', (c.candidate || '') + '  [组网网段，防套娃]');
      return Promise.resolve();
    }
    if (!forceRelay && / typ relay/.test(c.candidate || '')) { setTimeout(() => pc === mine && pc.addIceCandidate(c).catch(() => {}), RELAY_DELAY); return Promise.resolve(); }
    return pc.addIceCandidate(c).catch((e) => { diag('rcand-error', String(e)); });
  }

  async function onSignal(m) {
    if (!pc || m.sid !== sid) return;
    const d = m.data;
    try {
      // 对方核对验证码 / 访问密码没通过
      if (d.denied) {
        diag('denied', d.denied);
        // 锁定模式拒在名单外：问配对码，当场配对再连（预览、无线副屏不问）
        return close(String(d.denied), undefined, 'denied');
      }
      if (d.sdp) {
        diag('rsdp', d.sdp.type);
        // 设备身份：验对方给这份 offer 里证书指纹的签名，公钥和上次钉住的不一样就拦下（identity.js）
        if (d.sdp.type === 'offer' && window.SDID) {
          const mySid = sid, idr = await SDID.check(idDev, sid, d.sdp.sdp, d.auth);
          if (!pc || sid !== mySid) return;
          diag('ident', idr.state + (idr.fp ? ' ' + idr.fp : ''));
          // 验签结果常开上报（只有状态和公开的指纹），否则服务器上分不清“已验证”和“未验证”
          tele('log', 'id.check', { state: idr.state, ok: !!idr.ok, fp: idr.fp || '', device: idDev }, idr.ok ? 'info' : 'warn');
          if (!idr.ok) return close(idr.msg || '设备身份校验没通过', undefined, 'ident');
        }
        // 无线副屏只走内网：对方描述里自带的非内网地址先剔掉（签名只管证书指纹，上面已经按原文验过）
        if (d.sdp.type === 'offer') av1Live = /a=rtpmap:\d+ AV1\/90000/i.test(d.sdp.sdp || '');
        await pc.setRemoteDescription(LAN_ONLY ? { type: d.sdp.type, sdp: lanSdp(d.sdp.sdp) } : d.sdp);
        // 验签期间先到的候选现在补上（见下面 candidate 分支）
        if (pc && pc._early) { const q = pc._early; pc._early = null; diag('rcand-flush', q.length); q.forEach((c) => addCand(c)); }
        if (d.sdp.type === 'offer') {
          audio.beforeAnswer();
          const ans = await pc.createAnswer();
          await pc.setLocalDescription({ type: ans.type, sdp: audio.munge(ans.sdp) });
          // 本控制端的身份签名：被控端凭它查自己的授权名单（identity.js）
          const mySid2 = sid, myAuth = window.SDID ? await SDID.signAnswer(sid, pc.localDescription.sdp) : null;
          if (!pc || sid !== mySid2) return;
          sigSend({ type: 'signal', sid, data: myAuth ? { sdp: pc.localDescription, auth: myAuth } : { sdp: pc.localDescription } });
        }
      } else if (d.candidate) {
        diag('rcand', candBrief(d.candidate));
        // 无线副屏只走内网：对方的公网地址、中继地址一概不用
        if (LAN_ONLY && !lanCand(d.candidate.candidate || '')) { diag('rcand-drop', 'not-lan'); return; }
        // 对方的描述还没设好（验设备签名是异步的，候选常常先到）：先存着，设好描述再加。
        // 以前这里直接加会报错、候选就丢了，对方的地址一个都不知道，只能靠对方来探测或者走中继
        if (!pc.remoteDescription) { (pc._early = pc._early || []).push(d.candidate); return; }
        await addCand(d.candidate);
      }
    } catch (err) {
      console.warn('signal', err);
      diag('signal-error', String(err));
    }
  }

  // 虚拟屏分辨率菜单：点虚拟屏标签上的分辨率弹出来，选一个发 res（被控端落到虚拟屏上，物理屏不动）。
  // 没接显示器的机器上选过的就是它以后的分辨率；有物理屏时虚拟屏随会话收掉
  const RES_LIST = [
    ['16:9', [[1280, 720], [1366, 768], [1600, 900], [1920, 1080], [2560, 1440], [3840, 2160]]],
    ['16:10', [[1280, 800], [1440, 900], [1680, 1050], [1920, 1200], [2560, 1600]]],
    ['竖屏', [[1080, 1920], [1200, 1920], [1440, 2560]]],
  ];
  function resMenu(btn, d) {
    let pop = $('#r-res-pop');
    if (!pop) {
      pop = document.createElement('div');
      pop.id = 'r-res-pop';
      pop.className = 'tb-pop res-pop';
      pop.hidden = true;
      pop.onclick = (e) => e.stopPropagation();
      $('#r-scr').append(pop);
      document.addEventListener('click', () => { pop.hidden = true; });
    }
    if (!pop.hidden && pop.dataset.id === String(d.id)) { pop.hidden = true; return; }
    $('#r-pop').hidden = true; $('#r-set-pop').hidden = true; $('#r-clip-pop').hidden = true;
    pop.dataset.id = d.id;
    pop.textContent = '';
    const cap = (t) => { const c = document.createElement('div'); c.className = 'cap'; c.textContent = t; pop.append(c); };
    const item = (w, h, note) => {
      const b = document.createElement('button');
      b.type = 'button';
      if (d.w === w && d.h === h) b.className = 'on';
      b.innerHTML = `<span>${w} × ${h}</span>`;
      if (note) { const k = document.createElement('span'); k.className = 'k'; k.textContent = note; b.append(k); }
      b.onclick = () => {
        pop.hidden = true;
        if (d.w === w && d.h === h) return;
        tele('log', 'vd.res', { w, h, from: [d.w, d.h] });
        send({ t: 'res', w, h });
        toast(`虚拟屏改成 ${w}×${h}…`);
      };
      pop.append(b);
    };
    // 和本窗口一样大（1 倍：远端的字和本机差不多大），取 8 的倍数
    const st = $('#stage').getBoundingClientRect();
    const fw = Math.min(3840, Math.round(st.width / 8) * 8), fh = Math.min(2160, Math.round(st.height / 8) * 8);
    cap('虚拟屏分辨率');
    if (fw >= 640 && fh >= 480) item(fw, fh, '和本窗口一样');
    for (const [g, list] of RES_LIST) { cap(g); for (const [w, h] of list) item(w, h); }
    // 摆在标签下面，靠左对齐；放不下就往左挪
    const box = $('#r-scr').getBoundingClientRect(), r = btn.getBoundingClientRect();
    pop.hidden = false;
    const left = Math.max(0, Math.min(r.left - box.left, innerWidth - box.left - pop.offsetWidth - 8));
    pop.style.left = left + 'px';
  }

  function onHostMsg(m) {
    if (m.t === 'info') {
      const sel = $('#r-display');
      const prev = sel.dataset.cur, prevN = +sel.dataset.n || 0;
      sel.textContent = '';
      const label = (d, i) => `${d.dedi ? '虚拟屏' : '屏幕 ' + (i + 1) + (d.primary ? '（主）' : '')} ${d.w}×${d.h}`;
      m.displays.forEach((d, i) => {
        const o = new Option(label(d, i), d.id, false, d.id === m.cur);
        if (d.name) o.title = d.name;
        sel.add(o);
      });
      // 屏幕切换做成标签：主屏 | 屏幕 2 | 虚拟屏 ×  ＋ ，点一下就切（下拉框留着不显示，老代码还在读它的状态）。
      // 像浏览器的标签页：虚拟屏的标签上有 ×（关掉它），末尾的 ＋ 新建一块虚拟屏（没装驱动时先装，见 vdisplay.js）。
      // 观看、无线副屏、手机（手机的虚拟屏是自动建的）不给 ＋ / ×
      sel.hidden = true;
      const tabs = $('#r-tabs');
      tabs.textContent = '';
      const vd = m.vd || {};
      const vdUi = !VIEW && !EXTEND && !!window.vdFit && !vdFit.phone && !!vd.ok;
      {
        const v = m.displays.find((d) => d.dedi || d.virt), c = m.displays.find((d) => d.id === m.cur);
        vdInfo = { ok: vdUi, on: !!vd.on, hz: +vd.hz || 0, cur: !!(c && (c.dedi || c.virt)) || (!!vd.on && !vd.phys), id: v ? v.id : '' };
        setTimeout(profHost, 0);
      }
      let closable = false;
      const closeX = (spare) => {
        const x = document.createElement('span');
        x.className = 'x';
        x.textContent = '×';
        x.title = spare ? '拆掉这块备用的虚拟屏' : '关闭虚拟屏';
        x.onclick = (e) => { e.stopPropagation(); spare ? vdFit.vdUnpark() : vdFit.vdClose(); };
        return x;
      };
      // 虚拟屏（这个会话的那块；没接显示器的机器上虚拟屏就是唯一的屏，也算）：标签上的分辨率能点，直接选一个改（见 resMenu）
      const soleVd = vd.on && !vd.phys && m.displays.length === 1;
      const resOk = !VIEW && !EXTEND && !!window.vdFit && !vdFit.phone && !!vd.ok;
      // 标签页标题：屏幕名称 + 分辨率（名称是被控端给的显示器型号 / “内建显示器”之类，没有就按序号叫）
      // 内容包一层 .in：地方不够时标签可以压窄（先缩分辨率、再缩名称），× 照旧露在外面
      const tabTitle = (b, name, res, d) => {
        const box = document.createElement('span');
        box.className = 'in';
        box.innerHTML = '<svg class="ic" viewBox="0 0 16 16"><rect x="1.75" y="2.5" width="12.5" height="8.5" rx="1.3"/><path d="M5.5 13.75h5M8 11v2.75"/></svg>';
        const t = document.createElement('span');
        t.className = 't';
        t.textContent = name;
        box.append(t);
        if (res) {
          const r = document.createElement('span');
          r.className = 'res';
          r.textContent = res;
          if (d) {
            r.classList.add('pick');
            r.title = '改虚拟屏的分辨率';
            r.onclick = (e) => { e.stopPropagation(); resMenu(b, d); };
          }
          box.append(r);
        }
        b.append(box);
      };
      m.displays.forEach((d, i) => {
        const b = document.createElement('button');
        b.type = 'button';
        // virt：别的会话开的虚拟屏（这个会话不能关它，所以没有 ×）
        // spare：上一个会话留着备用的虚拟屏（不拆是为了下次不用重建），这里能手动拆
        const isVd = d.dedi || d.virt || d.spare || soleVd;
        tabTitle(b, d.spare ? '备用虚拟屏' : isVd ? '虚拟屏' : d.name || (d.primary ? '主屏' : `屏幕 ${i + 1}`), d.w && d.h ? `${d.w}×${d.h}` : '', isVd && !d.spare && resOk ? d : null);
        b.title = d.spare ? `上一个会话留着备用的虚拟屏 ${d.w}×${d.h}（下次开虚拟屏直接接手，不用重建）。点 × 拆掉` : label(d, i) + (d.name ? '（' + d.name + '）' : '');
        if (d.id === m.cur) b.className = 'on';
        b.onclick = () => { if (d.id !== m.cur) send({ t: 'disp', id: d.id }); };
        // 对方还接着别的显示器时才能关（没接显示器时虚拟屏就是唯一的屏）
        if (d.dedi && vdUi && vd.on && vd.phys) { b.append(closeX()); closable = true; }
        else if (d.spare && !VIEW) b.append(closeX(true));
        tabs.append(b);
      });
      // 虚拟屏开着、却认不出是哪一块（比如它当上了主屏）：单独给一个“虚拟屏 ×”
      if (vdUi && vd.on && vd.phys && !closable && !m.displays.some((d) => d.virt)) {
        const b = document.createElement('button');
        b.type = 'button';
        b.className = 'vd-only';
        tabTitle(b, '虚拟屏', '');
        b.title = '虚拟屏开着';
        b.append(closeX());
        tabs.append(b);
      }
      if (vdUi && !vd.on) {
        const b = document.createElement('button');
        b.type = 'button';
        b.className = 'add';
        vdFit.addLook(b);
        b.onclick = () => vdFit.vdAdd(b);
        tabs.append(b);
      }
      // 只有一块屏也显示标签：标题栏上能看到现在是哪块屏、多大分辨率
      tabs.hidden = !m.displays.length && !tabs.querySelector('.add, .x');
      sel.dataset.cur = m.cur;
      sel.dataset.n = m.displays.length;
      // 切了屏幕、或对方插拔了显示器：提示一下现在看的是哪块屏
      const i = m.displays.findIndex((d) => d.id === m.cur);
      if (prev && i >= 0 && (prev !== m.cur || prevN !== m.displays.length) && m.displays.length > 1) {
        const d = m.displays[i];
        toast(`${prevN !== m.displays.length ? `对方现在有 ${m.displays.length} 块屏幕，` : ''}正在显示${label(d, i)}${d.name ? '（' + d.name + '）' : ''}`);
      }
      const rr = $('#r-rres');
      rr.textContent = '';
      for (const [w, h] of m.modes || []) rr.add(new Option(w + ' × ' + h, w + 'x' + h, false, m.now && m.now[0] === w && m.now[1] === h));
      // 控制端不再手动改对方的分辨率：这一行不显示（列表照旧填，留给老代码读）
      $('#r-rres-row').hidden = true;
      // 远端分辨率（原始/跟随窗口/自定义）和虚拟屏：见 vdisplay.js
      if (!VIEW && window.vdFit) vdFit.onInfo(m, send);
      if (EXTEND && Array.isArray(m.displays)) {
        const dedi = m.displays.find((d) => d.dedi);
        if (dedi && m.cur !== dedi.id) send({ t: 'disp', id: dedi.id });
      }
      // 虚拟屏那边已经用询问框说过的不再弹；太长的（老版本客户端带整段诊断）只留开头
      if (m.error && window.vdErrShown !== m.error) toast(m.error.length > 140 ? m.error.slice(0, 140) + '…' : m.error, 6000);
    } else if (m.t === 'wall') {
      wallKeep.got(m);
    } else if (m.t === 'notice') {
      if (m.kick || /在本机断开/.test(m.text || '')) kicked = true;
      toast(m.text, 4000);   // 被控端的提示（比如正在等对方在本机确认，远程键鼠暂停）
    } else if (m.t === 'cursor') {
      remoteCursor.on(m);
    } else if (m.t === 'cpos' && EXTEND && typeof m.x === 'number') {
      drawExtPtr(m.x, m.y);
    } else if (m.t === 'host' || m.t === 'state') {
      // 被控端的属性和状态：连上时 "host" 一次说清（版本、编码格式、硬件编码、刷新率、真彩），之后真变了才发 "state"
      hostInfo = { ...(m.t === 'host' ? {} : hostInfo), ...m };
      delete hostInfo.t;
      if (m.t === 'host' && lastDev && !EXTEND) wallKeep.ask(lastDev.id, send);
      profHost();
      if (m.hdr && typeof m.hdr === 'object') {
        const on = !!m.hdr.on;
        if (on !== hostHdr) { hostHdr = on; hdrSeen = null; tele('log', 'hdr.host', { on, can: !!m.hdr.can }); }
        setSummary();
        c444UI();
        if (on) [500, 2000, 5000].forEach((ms) => setTimeout(hdrProbe, ms));
      }
      if (m.c444 && typeof m.c444 === 'object') {
        hostC444 = m.c444;
        if (lastDev && typeof m.c444.h265 === 'boolean') hostEnc444[lastDev.id] = { h264: !!m.c444.h264, h265: !!m.c444.h265 };
        // 记在本机：下次连这台（版本没变）时，连接前就知道它能不能编
        if (lastDev && typeof m.c444.can === 'boolean') {
          try { localStorage.setItem('sd_c444host_' + lastDev.id, JSON.stringify({ ver: lastDev.version || '', can: m.c444.can, h264: !!m.c444.h264, h265: !!m.c444.h265, why: m.c444.can ? '' : String(m.c444.why || '').slice(0, 200) })); } catch {}
        }
        c444UI();
      }
    } else if (m.t === 'hstat') {
      // 被控端自己报的发送情况：比浏览器这边的统计可靠（有的内核取不到），也能看出问题出在哪一头
      hstat = { ...m, at: Date.now() };
      // 收到线路统计了还没收到 "host"：被控端版本太旧（0.12.86 以前），不报真彩情况；版本、编码格式等也还在线路统计里
      if (!hostInfo && (hostC444 === null || hostC444.pre)) { hostC444 = 'old'; c444UI(); }
      // 刚改走中继：跳过头 3 份（刚连上数字不稳），再攒 15 份（约 30 秒）和直连时比
      if (relayEval && lastDev && ++relayEval.n > 3) {
        relayEval.sum += Number(m.loss) || 0;
        if (relayEval.n >= 18) {
          const relayLoss = relayEval.sum / 15, why = relayEval.why, direct = Number(why.avg || why.loss) || 0;
          relayEval = null;
          diag('relay-eval', { relayLoss, direct });
          if (relayLoss >= Math.max(3, direct * 0.7)) {
            localStorage.removeItem(relayKey(lastDev.id));
            localStorage.setItem(relayBadKey(lastDev.id), String(Date.now()));
            toast(`走中继丢包 ${relayLoss.toFixed(0)}%，并不比直连（${direct.toFixed(0)}%）好，已改回直连`, 6000);
            reconnect('中继并不比直连好，正在改回直连…', undefined, 'relay-back');
          } else {
            localStorage.setItem('sd_relaywhy_' + lastDev.id, JSON.stringify({ ...why, judged: true, relayLoss }));
          }
        }
      }
      // 直连时连续 3 次（约 6 秒）上报丢包 ≥5%：这条点对点通路不行，自动改走中继重连一次
      // （刚验证过“这台走中继也不见好”的，24 小时内不再自动切）
      lossStreak = !curRelay && !forceRelay && m.loss >= 5 ? lossStreak + 1 : 0;
      lossSum = lossStreak ? lossSum + Number(m.loss) : 0;
      if (lossStreak >= 3 && lastDev && relayUseless(lastDev.id)) lossStreak = lossSum = 0;
      if (lossStreak >= 3 && lastDev) {
        localStorage.setItem(relayKey(lastDev.id), String(Date.now()));
        // 记下切换那一刻直连的状况：切到中继后仍显示在监测卡片上，否则事后无从判断直连到底哪里不行；
        // avg 是触发切换那 3 份的平均丢包，用来和中继比
        localStorage.setItem('sd_relaywhy_' + lastDev.id, JSON.stringify({ at: Date.now(), auto: true, avg: lossSum / lossStreak, loss: m.loss, rtt: m.rtt, kbps: m.kbps, fps: m.fps, exit: lastExit, remote: lastRemote }));
        diag('auto-relay', { loss: m.loss, rtt: m.rtt, kbps: m.kbps, fps: m.fps, exit: lastExit, remote: lastRemote });
        toast('点对点线路丢包严重，已自动改走服务器中继', 5000);
        reconnect('点对点线路丢包严重，正在改走服务器中继…', undefined, 'relay');
      }
      // 对方采集或编码起不来时，把原因直接显示出来，而不是只有黑屏
      if (m.err) setMsg('对方的电脑没能产生画面：' + m.err + (m.ver ? '（客户端 ' + m.ver + '）' : ''));
      else if (msg.textContent.startsWith('对方的电脑没能产生画面')) setMsg('');
    } else if (m.t === 'scope' && Array.isArray(m.scope)) {
      // 本控制端在这台设备上的权限范围（协议第 3.5 节）；全部权限时不打扰
      const names = { view: '看画面', control: '键鼠控制', term: '远程终端', file: '文件传输', tunnel: '端口隧道' };
      const got = m.scope.filter((x) => names[x]);
      noCtl = !got.includes('control');
      if (got.length < 5) toast('这台设备只给了你：' + (got.map((x) => names[x]).join('、') || '无') + '。要更多权限，请在那台电脑的“设置 → 已授权的控制端”里勾选', 6000);
      tele('log', 'authz.scope', { scope: got.join(',') });
    } else if (m.t === 'clip') {
      clip.fromRemote(m.s);
    } else if (['privacy', 'draw', 'pimg', 'sec'].includes(m.t) && window.sdExtras) {
      window.sdExtras.onHostMsg(m);   // 隐私屏、画笔（annotate.js）
    } else if (m.t === 'apps' || m.t === 'launched') {
      apps.on(m);
    }
    SD.emit('host', m);   // mobile.js / gamepad.js 关心的消息（如手柄状态 padst）
  }

  // kind：这次结束属于哪一类（只用于记录）：sig-lost 信令断了、failed 线路打不通、denied 对方拒绝
  function close(reason, onlySid, kind) {
    if (onlySid && onlySid !== sid) return;
    // 还在和对方核对访客密码时人走了：核对完也不再发起连接
    proveTok++;
    proving = false;
    if (!sid && !pc) {
      // 正等着自动恢复时人点了“断开”：不等了，直接走（以前这一下什么都不做，要等它自己连回来再点一次）
      if (!reason && resume) { resume = null; tele('log', 'sess.resume-cancel', {}); }
      // 在远控画面上但已经没有会话（自动恢复 / 换通路重连被服务器拒绝了）：回设备列表，别把人困在这里。
      // 还在等回前台自动恢复的不算（resume 还在）
      if (!EMBED && !resume && !$('#v-remote').hidden) {
        if (LAUNCH) {
          // 控制台启动的：发起过连接、或者是人点的“断开”，就回控制台；还没连上服务器（没发起过）就留在这里等它重连
          if (launchTried || !reason) leave(reason); else setMsg('连不上服务器，正在重试…');
          return;
        }
        setMsg(''); show('home'); if (reason) toast(reason, 4000);
      }
      return;
    }
    diag('close', { reason: reason || '', reconnect: pendingReconnect ? pendingReconnect.text : '', state: pc && pc.connectionState, ice: pc && pc.iceConnectionState, byPeer: !!onlySid });
    {
      // 会话结束的摘要；非正常结束（不是人点的断开、不是切后台、不是对方本机点的断开）整包上报
      const bg = !pendingReconnect && bgCaused() && !!connectedAt && !!lastDev && !kicked;
      const why = pendingReconnect ? pendingReconnect.kind : !reason ? 'user' : kicked ? 'kicked' : bg ? 'bg' : kind || (onlySid ? 'peer-end' : 'closed');
      tele('log', 'sess.end', { why, reason: reason || '', byPeer: !!onlySid, reconnect: !!pendingReconnect, connected: !!connectedAt, dur: beganAt ? Math.round((Date.now() - beganAt) / 1000) : 0, relay: curRelay, state: pc && pc.connectionState, device: lastDev && lastDev.id });
      if (['retry', 'relay', 'peer', 'h265', 'c444', 'relay-revert', 'peer-end', 'sig-lost', 'failed', 'closed'].includes(why)) tele('incident', 'sess.' + why, { msg: reason || (pendingReconnect && pendingReconnect.text) || why, device: lastDev && lastDev.id });
      tele('session', null);
    }
    if (sid) sigSend({ type: 'end', sid });
    clearInterval(statTimer);
    if (extPtr) extPtr.hidden = true;
    audio.close();
    if (dc) dc.close();
    termPanel.detach();
    if (pc) pc.close();
    if (wcRx) wcRx.close();
    pc = dc = sid = last = hstat = lastDecoded = wcRx = null;
    if (window.vdFit) vdFit.detach();
    $('#hudw').hidden = true;
    { const l = $('#r-live'); if (l) l.hidden = true; }
    down.clear();
    video.srcObject = null;
    remoteCursor.reset();
    if (window.sdExtras) window.sdExtras.reset();
    SD.emit('close');
    if (document.pointerLockElement) document.exitPointerLock();
    if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    if (window.__sdFsExit) window.__sdFsExit();
    if (window.__sdGkSync) window.__sdGkSync(false);
    if (!pendingReconnect) failRetry = 0;
    // 长时间没操作自动暂停的：留在远控画面（最后一帧在 poster 里），点一下继续
    if (idleStop && !pendingReconnect) {
      resume = null;
      show('remote');
      setMsg(`${idlePauseMin || ''} 分钟没有操作，画面已暂停（走中继时节省流量）。点任意处或按任意键继续`);
      return;
    }
    // 手机切到后台时浏览器会掐掉连接：连上过的就留在远控画面，回到前台自动重连（见 tryResume），不退回设备列表
    if (!pendingReconnect && bgCaused() && connectedAt && lastDev && !kicked) {
      resume = { d: lastDev, m: mode, at: Date.now() };
      show('remote');
      // 人就在这个页面上（刚回前台几秒内断的，或网络自己闪断）就别说“回来后”
      setMsg(document.hidden ? '切到后台时连接断开了，回来后自动重连…' : '连接断开了，正在自动重连…');
      return;
    }
    if (pendingReconnect) {
      // 换通路重连：不回到设备列表，原地重新发起
      const p = pendingReconnect;
      pendingReconnect = null;
      show('remote');
      setMsg(p.text || '正在重新连接…');
      if (p.run) p.run(); else setTimeout(() => request(p.d, p.m), p.delay || 700);
      return;
    }
    if (EMBED) return embedMsg(reason || '已断开', true);
    if (LAUNCH) return leave(reason);
    if (!$('#v-remote').hidden) show('home');
    if (reason) toast(reason, 4000);
  }

  async function stats() {
    if (!pc) return;
    const rep = await pc.getStats();
    let fps = 0, bytes = 0, rtt = null, relay = false, lan = false, w = 0, h = 0, decoded = null, extra = {}, exit = '', chan = null, hwDec;
    // 当前实际在用的那条通路：以传输层选中的为准。不能要求它的状态是“通”——线路抖动时状态会暂时变成“探测中”，
    // 以前那样写会在中继线路丢包时把“中继”误显示成“直连”
    let selId = null;
    rep.forEach((r) => { if (r.type === 'transport' && r.selectedCandidatePairId) selId = r.selectedCandidatePairId; });
    rep.forEach((r) => {
      if (r.type === 'inbound-rtp' && r.kind === 'video') {
        fps = r.framesPerSecond || 0;
        decoded = r.framesDecoded;
        extra = { lost: r.packetsLost, nack: r.nackCount, pli: r.pliCount, keys: r.keyFramesDecoded, fec: r.fecPacketsReceived, fecFix: r.fecPacketsReceived == null ? undefined : r.fecPacketsReceived - (r.fecPacketsDiscarded || 0), jb: r.jitterBufferEmittedCount ? Math.round((r.jitterBufferDelay / r.jitterBufferEmittedCount) * 1000) : undefined, freeze: r.freezeCount, codec: ((rep.get(r.codecId) || {}).mimeType || '').replace('video/', '') };
        bytes = r.bytesReceived;
        w = r.frameWidth; h = r.frameHeight;
        // 浏览器是不是用显卡解码（Chromium 内核才有这一项）
        if (typeof r.powerEfficientDecoder === 'boolean') hwDec = r.powerEfficientDecoder;
      } else if (r.type === 'candidate-pair' && (selId ? r.id === selId : r.nominated)) {
        rtt = r.currentRoundTripTime;
        const lc = rep.get(r.localCandidateId), rc = rep.get(r.remoteCandidateId);
        // 固定走中继时浏览器只许用中继地址（iceTransportPolicy: 'relay'），一定是中继。
        // 有的内核（Safari / 客户端内嵌的 WebKit）把本端的中继地址报成 prflx（端口是中继端口），只看类型会误判成直连
        relay = forceRelay || (lc && lc.candidateType === 'relay') || (rc && rc.candidateType === 'relay') || viaOurRelay(rc);
        // 本端被对方看到的出口地址：正常应该是自己宽带的公网地址；如果是个陌生地址，说明流量被代理绕走了
        exit = (lc && (lc.address || lc.ip)) || '';
        // 连接信息面板用：走的是 UDP 还是 TCP，两端的地址
        // 局域网：没走中继，且两端地址都是内网地址（对端地址被浏览器隐藏时，看它是不是本机网卡地址 host）
        const ra = (rc && (rc.address || rc.ip)) || '';
        lan = !relay && !!exit && lanAddr(exit) && (ra ? lanAddr(ra) : !!rc && rc.candidateType === 'host');
        chan = { proto: (lc && (lc.relayProtocol || lc.protocol)) || 'udp', local: exit, remote: (rc && (rc.address || rc.ip)) || '' };
        if (!relay) { lastExit = `${exit || '?'}（${(lc && lc.candidateType) || '?'}）`; lastRemote = `${(rc && (rc.address || rc.ip)) || '?'}（${(rc && rc.candidateType) || '?'}）`; }
      }
    });
    // H.265 外壳模式：画面是自己解的，浏览器的 H.264 解码器一帧都没解，解码数、分辨率、编码格式以自己的为准
    if (wcRx && wcRx.active) {
      const s = wcRx.stats();
      decoded = s.decoded;
      w = s.w; h = s.h;
      // 客户端自己解码：以它报的为准；浏览器里 H.264 4:4:4（真彩）显卡解不了，是软解的
      hwDec = s.native && typeof s.hw === 'boolean' ? s.hw : s.dec !== 'wasm' && s.codec !== 'H264';
      // 软件解码跟不上（每帧耗时 × 1.3 超过帧间隔）：请被控端降帧率，不压的话解码排队越积越长。
      // 连着两次（4 秒）跟不上才降，免得别的程序一时占满 CPU 就压下去；之后连着 10 秒有富余，每次升 10 帧，最高到上限
      if (s.dec === 'wasm' && s.decMs > 0 && s.decoded > 60) {
        const cap = softCap().fps;
        if (!softFps) softFps = cap;
        const can = Math.max(15, Math.min(cap, Math.floor(1000 / (s.decMs * 1.3))));
        softSlow = can < softFps - 2 ? softSlow + 1 : 0;
        softFast = softFps < cap && can >= softFps + 10 ? softFast + 1 : 0;
        let to = 0;
        if (softSlow >= 2) to = can;
        else if (softFast >= 5) to = Math.min(cap, softFps + 10);
        if (to) {
          softFps = to;
          softSlow = softFast = 0;
          tele('log', 'c444.softfps', { fps: softFps, ms: Math.round(s.decMs * 10) / 10 });
          send({ t: 'cfg', ...cfg() });
        }
      }
      extra = { ...extra, codec: s.codec || 'H265', c444: s.c444 ? 1 : 0, wc: s.native ? 2 : s.dec === 'wasm' ? 3 : 1, ndMs: s.decMs, keys: s.keys, wcGaps: s.gaps, wcErr: s.errors, wcDrop: s.dropped };
    }
    // 要了真彩、连上 8 秒还没收到 4:4:4 画面：对方电脑编不了（没有 NVIDIA 显卡 / 不是 Apple 芯片的 Mac、版本太老），提示一次
    if (c444Want && !c444Told && connectedAt && Date.now() - connectedAt > 8000 && decoded) {
      c444Told = true;
      if (!extra.c444) {
        const why = c444Why() || (hostC444 && hostC444.why) || '';
        tele('log', 'c444.unavail', { wc: extra.wc || 0, codec: extra.codec || '', why, probe: (window.SDWC && SDWC.c444detail) || null });
        toast(`这次用不了真彩${why ? '：' + why : ''}，已用普通画质`, 6000);
      }
    }
    // 用 H.265 收了不少数据却一帧都解不出来（个别显卡驱动 / 浏览器声明能解其实不行）：本次打开期间对这台设备改用 H.264 重连
    if (extra.codec === 'H265' && !extra.wc && !decoded && bytes > 1000000 && ++h265Stuck >= 10 && lastDev) {
      h265Stuck = 0;
      try { sessionStorage.setItem('sd_noh265_' + lastDev.id, '1'); } catch {}
      diag('h265-fallback', { bytes });
      return reconnect('H.265 画面解不出来，改用 H.264 重新连接…', undefined, 'h265');
    }
    // AV1 同理：声明能解、实际一帧都解不出来的，本次打开期间对这台设备不再用 AV1
    if (extra.codec === 'AV1' && !decoded && bytes > 1000000 && ++h265Stuck >= 10 && lastDev) {
      h265Stuck = 0;
      try { sessionStorage.setItem('sd_noav1_' + lastDev.id, '1'); } catch {}
      diag('av1-fallback', { bytes });
      return reconnect('AV1 画面解不出来，改用其他编码重新连接…', undefined, 'av1');
    }
    // 直连已连通但持续收不到任何解码帧（典型原因：经第三方 VPN / 小 MTU 隧道触发大包被丢弃或 WSAEMSGSIZE）：
    // 避开被控端采集报错与 H.265/AV1 硬解卡死场景，连通后持续 8 秒 0 帧则自动切中继重试
    const codecDecodeStuck = (extra.codec === 'H265' || extra.codec === 'AV1') && bytes > 1000000;
    if (decoded > 0 || curRelay || forceRelay || LAN_ONLY || PREVIEW) {
      noFrameStreak = 0;
    } else if (pc.connectionState === 'connected' && connectedAt && Date.now() - connectedAt >= 3000 && !(hstat && hstat.err) && !codecDecodeStuck && lastDev && !relayUseless(lastDev.id)) {
      if (++noFrameStreak >= 6) {
        noFrameStreak = 0;
        localStorage.setItem(relayKey(lastDev.id), String(Date.now()));
        localStorage.setItem('sd_relaywhy_' + lastDev.id, JSON.stringify({ at: Date.now(), auto: true, avg: 100, loss: 100, rtt: rtt == null ? 0 : Math.round(rtt * 1000), kbps: 0, fps: 0, exit: lastExit, remote: lastRemote }));
        diag('auto-relay-noframe', { bytes, lost: extra.lost, pli: extra.pli, rtt: rtt == null ? null : Math.round(rtt * 1000), exit: lastExit, remote: lastRemote });
        toast('直连无法收到画面，已自动改走服务器中继', 5000);
        return reconnect('直连无法收到画面，正在改走服务器中继…', undefined, 'relay');
      }
    }
    // 实际解出来的帧率按“解码帧数的增量”算：有的内核不提供现成的每秒帧数
    if (decoded != null) {
      if (lastDecoded != null) fps = decoded - lastDecoded;
      lastDecoded = decoded;
    }
    // 本端怎么解的（编码格式、是不是 4:4:4、谁在解）：只在变了的时候记一笔、告诉被控端一次，不放进每 2 秒的统计里
    const decNow = { codec: extra.codec || '', c444: extra.c444 || 0, wc: extra.wc || 0 };
    const decKey = JSON.stringify(decNow);
    if (decoded && decKey !== decSeen) {
      decSeen = decKey;
      tele('log', 'dec.state', decNow);
      if (hostInfo) send({ t: 'cstate', ...decNow });
    }
    const { codec: _c, c444: _x, wc: _w, ...extraLive } = extra;
    // 把这边实际解出的情况回报给被控端（写进它的日志，排查“有数据但画面不动”用）
    statTick = (statTick + 1) % 2;
    if (statTick === 0) send({ t: 'cstat', fps, w, h, ...(hostInfo ? extraLive : extra) });
    // 每 2 秒一条线路数据：没开诊断时只进本机的环形缓冲（不带逐条通路的明细），开了诊断照旧带明细实时上报
    if (statTick === 0) {
      const pairs = [];
      if (diagging()) rep.forEach((r) => {
        if (r.type !== 'candidate-pair') return;
        const lc = rep.get(r.localCandidateId) || {}, rc = rep.get(r.remoteCandidateId) || {};
        pairs.push({
          l: `${lc.candidateType}${lc.relayProtocol ? '/' + lc.relayProtocol : ''} ${lc.address || lc.ip || '?'}:${lc.port}`, r: `${rc.candidateType} ${rc.address || rc.ip || '?'}:${rc.port}`,
          st: r.state, nom: !!r.nominated, tx: r.requestsSent, rx: r.responsesReceived, reqIn: r.requestsReceived, resOut: r.responsesSent, rtt: r.currentRoundTripTime == null ? null : Math.round(r.currentRoundTripTime * 1000), out: r.bytesSent, in: r.bytesReceived,
        });
      });
      const h2 = hstat && Date.now() - hstat.at < 6000 ? { ...hostInfo, ...hstat } : null;
      diag('stat', {
        conn: pc.connectionState, ice: pc.iceConnectionState, relay, forceRelay, fps, w, h, bytes, rtt: rtt == null ? null : Math.round(rtt * 1000), ...extraLive,
        host: h2 && { fps: h2.fps, kbps: h2.kbps, target: h2.target, loss: h2.loss, rtt: h2.rtt, encMs: h2.encMs, err: h2.err || undefined },
        pairs: diagging() ? pairs.slice(0, 24) : undefined,
      });
    }
    const mbps = last ? ((bytes - last) * 8) / 1e6 : 0;
    last = bytes;
    // 三种通路：局域网 / 公网直连（打洞） / 公网中继（经服务器）
    const path = relay ? '公网中继' : lan ? '局域网' : '公网直连';
    const hs = hstat && Date.now() - hstat.at < 6000 ? { ...hostInfo, ...hstat } : null;
    // 连接信息面板：顶上一行网络延时，下面分三段（画面 / 连接 / 编码），只列看得懂、用得上的。
    // 被控端上报的数据优先（发送码率、丢包、往返、编码耗时），浏览器这边补收到的帧率、解码方式、通道
    const r = hs && hs.rtt ? hs.rtt : rtt == null ? null : Math.round(rtt * 1000);
    const lvl = (v, warn, bad) => (v == null ? '' : v > bad ? 'bad' : v > warn ? 'warn' : 'ok');
    const bw = (kbps) => (kbps >= 1000 ? (kbps / 1000).toFixed(1) + ' Mbps' : Math.round(kbps) + ' Kbps');
    const loss = hs ? hs.loss : null;
    const pic = [
      ['帧率', `${Math.round(fps || (hs ? hs.fps : 0))} fps`],
      ['带宽占用', bw(hs ? hs.kbps : mbps * 1000)],
      ['丢包率', loss == null ? '-' : Number(loss).toFixed(1) + '%', lvl(Number(loss), 2, 8)],
      ['分辨率', `${w || '-'}×${h || '-'}`],
    ];
    if (hs) pic.push(['编码耗时', `${hs.encMs} ms`, hs.fps > 5 ? lvl(hs.encMs, 40, 80) : '']);
    const plat = { win32: 'Windows', darwin: 'macOS', linux: 'Linux' };
    const link = [
      // 走的是 IPv6（对端地址带冒号）：标出来，方便看 IPv6 打洞有没有起作用
      ['通道', `${(chan ? chan.proto : 'udp').toUpperCase()} ${path}${chan && !relay && /:.*:/.test(chan.remote || '') ? '（IPv6）' : ''}${forceRelay ? '（已固定）' : ''}`, relay ? 'warn' : ''],
    ];
    // 走中继：档位的限速和流量画成能量管（见下面 meter），否则看不出码率被限住了，也看不出用了多少流量
    pollRelayPlan(relay);
    let meter = null;
    if (relay && relayPlan) {
      const rp = relayPlan, cap = rp.exempt ? null : rp.relayKbps;
      const live = (rp.live || []).filter((x) => x.active);
      const rateK = live.length ? live.reduce((a, x) => a + x.rate, 0) * 8 / 1000 : (hs ? hs.kbps : mbps * 1000);
      const quota = !rp.exempt && rp.limits && rp.limits.relayGBMonth != null ? rp.limits.relayGBMonth * 1e9 : null;
      const month = (rp.usage && rp.usage.relay) || 0;
      const sess = live.reduce((a, x) => a + x.total, 0);
      // 一根用量条：本月之前用掉的一种颜色、这次用掉的另一种颜色叠在一起，剩下的是空槽；速率写在标题行
      meter = {
        title: `中继 · ${rp.exempt ? '不限（管理员）' : rp.planName || '档位'}${rp.relayOver ? ' · 本月已超，降速' : ''}`,
        rate: cap ? `${bw(rateK)} / ${bw(cap)}` : `${bw(rateK)}`,
        rateHigh: cap ? rateK >= cap * 0.8 : false,
        quota, before: Math.max(0, month - sess), sess, month, gb: quota ? rp.limits.relayGBMonth : null,
      };
    }
    if (chan && chan.local) link.push(['本端地址', chan.local]);
    if (chan && chan.remote) link.push(['对端地址', chan.remote]);
    if (hs && hs.ver) link.push(['对方版本', hs.ver]);
    const os = lastDev && (lastDev.os || plat[lastDev.platform]);
    if (os) link.push(['对方系统', os]);
    const codec = [];
    let fpsWhy = '';
    if (hs) {
      codec.push(['编解码器', `${hs.hw ? '硬编' : '软编'}${hwDec == null ? '' : hwDec ? '/硬解' : '/软解'}`]);
      if (hs.codec) {
        // 帧率到不了所选的：说清楚是谁限住的（编码跟不上 / 屏幕刷新率 / 老版本 / 码率低时被控端主动降的），见 fpsLimit。
        // 说明挂在“帧率”那一行的感叹号上，悬停 / 点按才看；“画质”面板底部一行也用它
        fpsWhy = fpsLimit(hs, Math.round(fps || hs.fps || 0)).text;
        const c444Tag = wcRx && wcRx.active && wcRx.stats().c444 ? ' · 4:4:4 真彩' : '';
        codec.push(['编码格式', (c444Tag && wcRx.stats().codec === 'H264' ? 'H.264' : hs.codec) + c444Tag]);
      }
      if (hs.fec) codec.push(['纠错', `${hs.fec}%${extra.fecFix ? `，补回 ${extra.fecFix} 包` : ''}`]);
    } else if (extra.codec) codec.push(['编码格式', extra.codec.replace(/^H26/, 'H.26')]);
    curRelay = relay;
    // 设备列表上的“直连 / 中继”以实测为准：画面在走了才记，固定走中继、内网副屏、页内预览不记
    if (fps > 0 && !forceRelay && !EXTEND && !PREVIEW && lastDev) notePath(lastDev.id, relay);
    qualLive(hs, Math.round(fps || (hs ? hs.fps : 0)), hs ? hs.kbps : mbps * 1000);
    // 各环节耗时这类排障细节不再占面板：放到“编码格式”那一行的悬停提示里
    const pipeTip = hs && hs.pipe ? hs.pipe : '';
    hudNote = '';
    // 走了中继（且不是被固定的）：把直连都试了哪些地址、各是什么结果列出来，方便判断为什么没打通
    if (relay && !forceRelay) {
      const T = { host: '本地', srflx: '公网', prflx: '探测到', relay: '中继' };
      const ST = { succeeded: '通', failed: '不通', 'in-progress': '探测中', waiting: '等待', frozen: '未试' };
      const count = (kind) => { const c = {}; rep.forEach((x) => { if (x.type === kind) c[x.candidateType] = (c[x.candidateType] || 0) + 1; }); return Object.entries(c).map(([k, n]) => `${T[k] || k}×${n}`).join(' ') || '无'; };
      const tries = [];
      rep.forEach((x) => {
        if (x.type !== 'candidate-pair') return;
        const lc = rep.get(x.localCandidateId), rc = rep.get(x.remoteCandidateId);
        if (!lc || !rc || lc.candidateType === 'relay' || rc.candidateType === 'relay') return;
        tries.push(`${T[lc.candidateType] || lc.candidateType}→${T[rc.candidateType] || rc.candidateType} ${rc.address || rc.ip || ''}：${ST[x.state] || x.state}`);
      });
      hudNote = `直连没打通。本端地址：${count('local-candidate')}；对端地址：${count('remote-candidate')}\n` + (tries.length ? tries.slice(0, 8).join('\n') : '没有可尝试的直连组合');
    }
    // 这台设备是因为直连丢包才改走中继的：把当时直连的数据列出来
    if (lastDev && forceRelay) {
      try {
        const y = JSON.parse(localStorage.getItem('sd_relaywhy_' + lastDev.id) || 'null');
        if (y) hudNote = `改走中继的原因（${new Date(y.at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })} 直连时）：丢包 ${y.loss}%，往返 ${y.rtt} ms，码率 ${(y.kbps / 1000).toFixed(1)} M，本端 ${y.exit || '?'}，对端 ${y.remote || '?'}`;
      } catch {}
    }
    const hud = $('#hud');
    const head = document.createElement('div');
    head.className = 'head';
    head.innerHTML = '<svg width="16" height="13" viewBox="0 0 20 16"><rect x="0" y="11" width="3.5" height="5" rx="1"/><rect x="5.5" y="7.5" width="3.5" height="8.5" rx="1"/><rect x="11" y="4" width="3.5" height="12" rx="1"/><rect x="16.5" y="0" width="3.5" height="16" rx="1"/></svg>';
    const ht = document.createElement('b');
    ht.textContent = `网络延时：${r == null ? '-' : r + ' ms'}`;
    head.append(ht);
    const sec = (list) => {
      const g = document.createElement('div');
      g.className = 'sec';
      for (const [k, v, c] of list) {
        const d = document.createElement('div'), a = document.createElement('span'), b2 = document.createElement('span');
        a.textContent = k; b2.textContent = v; if (c) b2.className = c;
        // 面板宽度固定，值放不下会截断：完整内容放在悬停提示里
        d.title = k === '编码格式' && pipeTip ? pipeTip : String(v).length > 14 ? String(v) : '';
        d.append(a, b2); g.append(d);
        if (k === '帧率' && fpsWhy) {
          // 帧率被限住：值后面一个感叹号，说明在悬停 / 点按时才出来（开合状态记在 hudTip 里，面板每秒重画不会闪）
          const i = document.createElement('i'), w = document.createElement('span');
          i.className = 'hud-i'; i.setAttribute('role', 'button'); i.setAttribute('aria-label', '帧率为什么上不去');
          i.innerHTML = '<svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="6.5"/><path d="M8 4.6v4.2M8 11.3v.1"/></svg>';
          w.className = 'hud-why'; w.setAttribute('role', 'tooltip'); w.textContent = fpsWhy;
          b2.append(i); d.append(w);
          d.title = '';
          d.classList.add('has-tip'); d.classList.toggle('show', hudTip.on);
        }
      }
      return g;
    };
    // 中继能量管：每根管子按“用了上限的几成”填色，八成以上变橙、满了变红；没有上限的只写数
    const meterSec = () => {
      const g = document.createElement('div');
      g.className = 'sec relay-meter';
      const t = document.createElement('p'), tn = document.createElement('span'), tr = document.createElement('span');
      t.className = 'rm-title'; tn.textContent = meter.title; tr.textContent = meter.rate; if (meter.rateHigh) tr.className = 'warn';
      t.append(tn, tr);
      const tube = document.createElement('i');
      const seg = (cls, v) => { const b = document.createElement('b'); b.className = cls; b.style.width = ((meter.quota ? Math.min(1, v / meter.quota) : 0) * 100).toFixed(2) + '%'; return b; };
      if (meter.quota) tube.append(seg('before', meter.before), seg('sess', meter.sess)); else tube.className = 'free';
      const lg = document.createElement('p');
      lg.className = 'rm-legend';
      const left = meter.quota ? Math.max(0, meter.quota - meter.month) : null;
      lg.innerHTML = `<span><em class="before"></em>本月 ${fmtBytes(meter.before)}</span><span><em class="sess"></em>本次 ${fmtBytes(meter.sess)}</span>` +
        (meter.quota ? `<span><em></em>剩 ${fmtBytes(left)} / ${meter.gb} GB</span>` : '<span>不限量</span>');
      g.append(t, tube, lg);
      return g;
    };
    hud.replaceChildren(head, ...[pic, link, codec].filter((x) => x.length).map(sec), ...(meter ? [meterSec()] : []));
    if (hudNote) { const n = document.createElement('div'); n.className = 'note'; n.textContent = hudNote; hud.append(n); }
    {
      // 诊断模式开关：卡片每秒重画，所以用“按下”而不是“点击”来响应
      const t = document.createElement('div'), a = document.createElement('span'), b3 = document.createElement('span');
      t.className = 'diag';
      t.title = '打开后，这次连接的地址、打洞结果、状态变化和线路数据会实时上报到你自己的服务器，用来排查连接问题';
      a.textContent = '诊断上报'; b3.textContent = diagOn ? '已开启 ●' : '关（点此开启）'; if (diagOn) b3.className = 'ok';
      t.append(a, b3);
      t.onpointerdown = (e) => {
        e.preventDefault(); e.stopPropagation();
        diagOn = !diagOn;
        localStorage.setItem('sd_diag', diagOn ? '1' : '0');
        send({ t: 'cfg', ...cfg() });
        diag('diag-on', { conn: pc && pc.connectionState });
        toast(diagOn ? '诊断模式已开启：连接信息会实时上报到服务器' : '诊断模式已关闭', 3000);
      };
      hud.append(t);
    }
    // 右上角的信号图标：按丢包和往返时间分四档；旁边标通路：局域网 / 公网直连 / 公网中继
    {
      const loss = hs ? hs.loss : null, r = hs && hs.rtt ? hs.rtt : rtt == null ? null : Math.round(rtt * 1000);
      const lv = loss == null && r == null ? 0 : (loss || 0) < 1 && (r || 0) < 80 ? 4 : (loss || 0) < 3 && (r || 0) < 150 ? 3 : (loss || 0) < 8 && (r || 0) < 300 ? 2 : 1;
      $('#hud-ico').dataset.l = lv;
      const tag = path + ' ' + (r == null ? '' : r + 'ms');
      $('#hud-tag').textContent = tag; $('#hud-tag').className = relay ? 'relay' : lan ? 'lan' : '';
      // 窗口标题也带上连接状态（Windows 上显示在系统标题栏里；macOS 的标题栏由本页自己画，不显示这行字）
      if (EMBED && lastDev) { const t = shownName(lastDev) + ' · ' + tag.trim(); if (document.title !== t) document.title = t; }
      $('#hudw').hidden = false;
    }
  }

  // ---------- 坐标换算 ----------
  function norm(cx, cy) {
    // 手机上画面可能被转了 90°（方向按钮）：先换到画面自己的坐标里（没转时原样）
    const R = window.sdRot;
    if (R && R.on) ({ x: cx, y: cy } = R.pt(cx, cy));
    const r = R ? R.rect(video) : video.getBoundingClientRect();
    const vw = video.videoWidth, vh = video.videoHeight;
    if (!vw || !vh) return null;
    const s = Math.min(r.width / vw, r.height / vh);
    const w = vw * s, h = vh * s;
    // 分母减 1：画面最右 / 最下那一列像素要换算成正好 1（被控端按 宽-1 换算），
    // 以前最多只到 0.999，远端指针差一两个像素到不了屏幕边，游戏里推屏幕边缘滚动镜头就不灵
    const x = (cx - r.left - (r.width - w) / 2) / Math.max(1, w - 1);
    const y = (cy - r.top - (r.height - h) / 2) / Math.max(1, h - 1);
    return { x: Math.min(1, Math.max(0, x)), y: Math.min(1, Math.max(0, y)) };
  }

  // ---------- 鼠标 ----------
  let pendAbs = null, pendDx = 0, pendDy = 0, raf = 0;
  function flush() {
    raf = 0;
    if (pendDx || pendDy) send({ t: 'r', dx: pendDx, dy: pendDy });
    else if (pendAbs) send({ t: 'm', ...pendAbs });
    pendAbs = null; pendDx = pendDy = 0;
  }
  const queue = () => raf || (raf = requestAnimationFrame(flush));
  const locked = () => document.pointerLockElement === video;

  // ---------- 智能鼠标（学的 UU 远程）----------
  // 游戏模式下远端把指针藏起来了（射击游戏、3D 视角游戏转镜头时）：游戏读的是鼠标的相对位移，
  // 我们发绝对坐标它要么不认、要么镜头乱转。这时点一下画面就自动锁鼠、改发相对移动（浏览器只允许在点击时锁鼠）；
  // 指针重新出现（打开菜单、回到桌面）就自动解锁，变回本机画指针。英雄联盟这类一直显示指针的游戏不受影响。
  // 工具栏“画质”里可以关掉，本机记住
  const smartMouse = (() => {
    let armed = false, auto = false, showT = 0, told = false;
    const on = () => { try { return localStorage.getItem('sd_smart') !== '0'; } catch { return true; } };
    const enabled = () => on() && !PREVIEW && $('#r-mode').value === 'game' && !matchMedia('(pointer: coarse)').matches;
    document.addEventListener('pointerlockchange', () => {
      if (!locked() && auto) { auto = false; clearTimeout(showT); }
      // 真锁上了才提示（锁不上的环境，比如不允许锁鼠的内嵌页面，不能说“已锁”）
      if (locked() && auto && !told) { told = true; toast('远端藏起了鼠标指针，已自动锁鼠（指针重新出现会自动解锁，Esc 也能退出）', 4000); }
    });
    return {
      get auto() { return auto; },
      // 被控端报指针：hidden=true 藏起来了
      cursor(hidden) {
        clearTimeout(showT);
        if (hidden) { armed = true; return; }
        armed = false;
        // 指针出现要稳住 200 毫秒再解锁：有的游戏切换准星时会闪一下
        if (auto && locked()) showT = setTimeout(() => { if (auto && locked()) document.exitPointerLock(); }, 200);
      },
      // 点画面（用户手势里才能锁鼠）
      down() {
        if (!armed || auto || locked() || !enabled() || !video.requestPointerLock) return;
        auto = true;
        try {
          const r = video.requestPointerLock();
          if (r && r.catch) r.catch(() => { auto = false; });
        } catch { auto = false; return; }
        try { window.SDT && window.SDT.log('mouse.smart', { lock: 1 }); } catch {}
      },
      // 换成办公模式或在设置里关掉：自动锁上的立刻放开
      off() { armed = false; if (auto && locked()) document.exitPointerLock(); },
    };
  })();

  // ---------- 鼠标指针：由本机来画 ----------
  // 以前远端的指针是画在视频里传过来的：你一动鼠标，要等这一帧走完 采集 → 编码 → 网络 → 解码 才看到它动，
  // 所以总觉得指针“拖着走”。现在让被控端只把“指针长什么样”发过来，把本机的鼠标指针换成那个形状：
  // 指针由本机系统直接画，一动就跟，和画面延迟无关。视频里不再带指针。
  // 被控端不支持（老版本、Mac）时它不会回应，一切照旧。锁定鼠标（游戏视角）时本机指针是隐藏的，改回让视频带指针。
  const remoteCursor = (() => {
    const shapes = new Map();   // 编号 -> { w, h, hx, hy, sw, img }
    const built = new Map();    // 编号@显示尺寸@屏幕倍率 -> 写好的 cursor 样式
    let cur = null, hidden = false, active = false;
    // 智能鼠标自动锁上的（远端指针本来就藏着）：照样让被控端只报指针形状、不画进画面，指针一出现我们才知道该解锁
    const want = () => !PREVIEW && (!locked() || smartMouse.auto);
    function ask() { send({ t: 'cur', on: want() }); if (!want()) { active = false; video.style.cursor = ''; } }
    function reset() { shapes.clear(); built.clear(); cur = null; hidden = false; active = false; fallback = false; video.style.cursor = ''; }
    let fallback = false;   // 被控端取不到指针形状（比如停在锁屏界面）：用本机默认箭头
    function apply() {
      if (!active || locked() || fallback) { video.style.cursor = ''; return; }
      if (hidden) { video.style.cursor = 'none'; return; }
      const sh = shapes.get(cur);
      if (!sh || !video.videoWidth) return;
      // 远端指针是按它屏幕的真实像素画的；我们看到的是缩放后的画面，指针也按同样的比例缩放
      const r = video.getBoundingClientRect();
      const shown = Math.min(r.width / video.videoWidth, r.height / video.videoHeight) * video.videoWidth;
      const k = shown / (sh.sw || video.videoWidth);
      // 浏览器不接受太大的指针图（超过 128 会被直接忽略）
      const cw = Math.max(8, Math.min(128, Math.round(sh.w * k))), ch = Math.max(8, Math.min(128, Math.round(sh.h * k)));
      const dpr = Math.min(3, Math.max(1, Math.round(window.devicePixelRatio || 1)));
      const key = cur + '@' + cw + 'x' + ch + '@' + dpr;
      let css = built.get(key);
      if (!css) {
        const draw = (mul) => {
          const c = document.createElement('canvas');
          c.width = cw * mul; c.height = ch * mul;
          const g = c.getContext('2d');
          g.imageSmoothingQuality = 'high';
          g.drawImage(sh.img, 0, 0, c.width, c.height);
          return c.toDataURL('image/png');
        };
        const hx = Math.min(cw - 1, Math.round(sh.hx * cw / sh.w)), hy = Math.min(ch - 1, Math.round(sh.hy * ch / sh.h));
        // 两种写法：先是所有浏览器都认的普通写法，再是高分屏上更清晰的写法（不认的浏览器会忽略后一条，保留前一条）
        css = [`url(${draw(1)}) ${hx} ${hy}, default`];
        if (dpr > 1) css.push(`-webkit-image-set(url(${draw(dpr)}) ${dpr}x) ${hx} ${hy}, default`);
        if (built.size > 200) built.clear();
        built.set(key, css);
      }
      for (const c of css) video.style.cursor = c;
    }
    let inframe = false;
    function on(m) {
      active = true;
      // inframe：被控端的系统已经把指针画进了画面（软件指针，比如没接物理鼠标的机器），本机就不再画，
      // 免得一个跟手、一个在画面里追着跑。这不是“远端藏起了指针”，不能触发智能鼠标自动锁定
      if (!!m.inframe !== inframe) { inframe = !!m.inframe; tele('log', 'cursor.inframe', { on: inframe }); }
      smartMouse.cursor(!!m.hide && !m.def && !m.inframe);
      fallback = !!m.def;
      if (m.def) { hidden = false; tele('log', 'cursor.fallback', {}); return apply(); }
      if (m.hide) { hidden = true; return apply(); }
      hidden = false;
      if (m.rgba) {
        try {
          const bin = atob(m.rgba), px = new Uint8ClampedArray(bin.length);
          for (let i = 0; i < bin.length; i++) px[i] = bin.charCodeAt(i);
          const img = document.createElement('canvas');
          img.width = m.w; img.height = m.h;
          img.getContext('2d').putImageData(new ImageData(px, m.w, m.h), 0, 0);
          if (shapes.size > 100) shapes.clear();
          shapes.set(m.id, { w: m.w, h: m.h, hx: m.hx, hy: m.hy, sw: m.sw, img });
        } catch (e) { return; }
      }
      // 只给了编号而本机没存过这个形状（不该发生）：保持现在的样子
      if (!shapes.has(m.id)) return;
      cur = m.id;
      apply();
    }
    // 窗口大小、全屏、画面分辨率变了，指针要跟着重新缩放；锁定 / 解锁鼠标时通知被控端换画法
    window.addEventListener('resize', apply);
    video.addEventListener('resize', apply);
    document.addEventListener('fullscreenchange', apply);
    document.addEventListener('pointerlockchange', ask);
    // 手机上没有本机鼠标指针：mobile.js 用当前形状自己画
    const current = () => (active && !fallback ? { sh: shapes.get(cur) || null, hidden } : null);
    return { ask, on, reset, current, apply };
  })();

  // 无线副屏：主电脑的鼠标滑到副屏上时，在桌面浏览器里也把宿主指针画出来
  const extPtr = $('#ext-ptr');
  const FALLBACK_PTR = 'data:image/svg+xml;utf8,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path d="M4 2l14 10-6.2 1.2L15 20l-2.4 1-3.2-6.8L4 18z" fill="#fff" stroke="#111" stroke-width="1.5" stroke-linejoin="round"/></svg>');
  function drawExtPtr(nx, ny) {
    if (!EXTEND || !extPtr || !video.videoWidth || document.documentElement.classList.contains('mobile')) return;
    const r = video.getBoundingClientRect();
    const s = Math.min(r.width / video.videoWidth, r.height / video.videoHeight);
    const vw = video.videoWidth * s, vh = video.videoHeight * s;
    const vx = r.left + (r.width - vw) / 2, vy = r.top + (r.height - vh) / 2;
    const c = remoteCursor.current();
    if (c && c.hidden) { extPtr.hidden = true; return; }
    let w = 22, h = 22, hx = 4, hy = 2, src = FALLBACK_PTR;
    if (c && c.sh) {
      const k = vw / (c.sh.sw || video.videoWidth);
      w = Math.max(8, Math.min(64, Math.round(c.sh.w * k)));
      h = Math.max(8, Math.min(64, Math.round(c.sh.h * k)));
      hx = Math.round(c.sh.hx * w / c.sh.w);
      hy = Math.round(c.sh.hy * h / c.sh.h);
      src = c.sh.img.toDataURL('image/png');
    }
    if (extPtr.dataset.src !== src) { extPtr.src = src; extPtr.dataset.src = src; }
    extPtr.style.width = w + 'px';
    extPtr.style.height = h + 'px';
    extPtr.style.transform = `translate3d(${(vx + nx * vw - hx).toFixed(1)}px, ${(vy + ny * vh - hy).toFixed(1)}px, 0)`;
    extPtr.hidden = false;
  }
  if (EXTEND) {
    document.addEventListener('pointerdown', tryFullscreen, { once: true, capture: true });
  }

  // 鼠标位置用指针事件取：mousemove 的 clientX/Y 是取整后的 CSS 像素，远端 4K、本机屏幕只有 1920 宽时
  // 远端指针一步跳 2 像素，瞄不细；pointermove 带小数（Mac 客户端的 WebKit 实测给，Chrome 的指针事件也是小数），能落到远端每个像素。
  // 同一次移动 pointermove 先到，mousemove 随后到：刚处理过 pointermove 的就不再按取整的位置覆盖一遍。
  // 锁定指针（相对移动）和触屏不走这里，照旧
  let ptrAt = 0, ptrX = 0, ptrY = 0, subpx = 0, subpxN = 0;
  // 锁鼠（游戏视角）时移动的倍数：Mac 的鼠标加速和 Windows 游戏里的灵敏度对不上时自己调，本机记住（学的 UU“游戏鼠标速度”）。
  // 乘出来的零头被控端会攒着（0.12.83 起），调低也不会丢移动
  let lockSens = (() => { try { const v = parseFloat(localStorage.getItem('sd_rsens')); return v >= 0.1 && v <= 5 ? v : 1; } catch { return 1; } })();
  video.addEventListener('pointermove', (e) => {
    if (e.pointerType !== 'mouse' || locked()) return;
    ptrAt = performance.now(); ptrX = e.clientX; ptrY = e.clientY;
    if (extPtr && !extPtr.hidden) extPtr.hidden = true;
    pendAbs = norm(ptrX, ptrY);
    queue();
    // 记一次这台设备给不给小数坐标（看前 60 个移动），排查“鼠标不细”时直接查数据
    if (subpxN < 60) {
      subpxN++;
      if (ptrX % 1 || ptrY % 1) subpx++;
      if (subpxN === 60) try { window.SDT && window.SDT.log('input.subpx', { frac: subpx, of: 60, dpr: devicePixelRatio, vw: video.videoWidth, cw: Math.round(video.getBoundingClientRect().width) }); } catch {}
    }
  });
  // 按下 / 离开事件只有取整的坐标：和刚才指针事件的位置相差不到 1 像素时用指针事件那个，免得点下去比悬停的位置偏一两个远端像素
  const fine = (e) => (performance.now() - ptrAt < 500 && Math.abs(e.clientX - ptrX) < 1 && Math.abs(e.clientY - ptrY) < 1) ? [ptrX, ptrY] : [e.clientX, e.clientY];
  video.addEventListener('mousemove', (e) => {
    if (extPtr && !extPtr.hidden) extPtr.hidden = true;
    if (locked()) { pendDx += e.movementX * lockSens; pendDy += e.movementY * lockSens; }
    else if (performance.now() - ptrAt < 100) return;
    else pendAbs = norm(e.clientX, e.clientY);
    queue();
  });
  // 鼠标甩出画面：最后一个移动事件可能还停在离边几十像素的地方，按离开的位置（换算时会夹到边上）补发一次，
  // 让远端指针贴到屏幕边（游戏边缘滚动镜头、自动隐藏的任务栏都靠这个）
  video.addEventListener('mouseleave', (e) => {
    if (locked() || !sid) return;
    const p = norm(...fine(e));
    if (!p) return;
    if (raf) { cancelAnimationFrame(raf); raf = 0; }
    pendAbs = null; pendDx = pendDy = 0;
    send({ t: 'm', ...p });
  });
  video.addEventListener('mousedown', (e) => {
    e.preventDefault();
    smartMouse.down();
    // 上面这句会让焦点留在原处：焦点要是停在屏幕键盘的输入框（#soft-kb）或工具栏按钮上，点画面也拿不回来，
    // 按键一直进那个框（还会被本机输入法接管、弹出候选框），远端收不到，看着像“键盘锁死了”。点画面就放掉它
    const fa = document.activeElement;
    if (fa && fa !== document.body && fa.blur && !(fa.closest && fa.closest('#term-panel'))) fa.blur();
    if (!locked()) { const p = norm(...fine(e)); if (p) send({ t: 'm', ...p }); }
    send({ t: 'd', b: e.button });
  });
  window.addEventListener('mouseup', (e) => sid && send({ t: 'u', b: e.button }));
  video.addEventListener('contextmenu', (e) => e.preventDefault());
  // 滚轮：被控端按约 40 像素一格换算、零头攒着。Mac 会把慢慢拨的一格滚轮换算成很小的像素量（常常只有 4 像素左右），
  // 以前要拨十来格远端才动一格，看着像“滚不动”（游戏里缩放镜头尤其明显）。
  // 隔了一阵（80 毫秒以上）才来的一下当作新的一格，至少给足一整格；触控板连续滑动的后续事件间隔很短，照原样累积
  let wheelAt = 0;
  video.addEventListener('wheel', (e) => {
    e.preventDefault();
    const k = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 400 : 1;
    let dx = e.deltaX * k, dy = e.deltaY * k;
    const now = performance.now();
    if (now - wheelAt > 80) {
      // 只补主方向：触控板竖着滑时常带一点横向抖动，别把它也放大成一整格
      const full = (v) => (v && Math.abs(v) < 40 ? Math.sign(v) * 40 : v);
      if (Math.abs(dy) >= Math.abs(dx)) dy = full(dy); else dx = full(dx);
    }
    wheelAt = now;
    send({ t: 'w', dx, dy });
  }, { passive: false });

  // ---------- 触摸：手机 / 平板上的触控手势、缩放、指针都在 mobile.js 里 ----------

  // ---------- 键盘 ----------
  const active = () => sid && !$('#v-remote').hidden;
  const inTerm = (e) => e.target && e.target.closest && e.target.closest('#term-panel');
  // 手机 / 平板上屏幕键盘是唯一的打字办法，不拦（判断和 mobile.js 的 MOBILE 一致）
  const touchOnly = matchMedia('(pointer: coarse)').matches && navigator.maxTouchPoints > 0;
  const gameKeys = () => !touchOnly && $('#r-mode').value === 'game';
  // 屏幕键盘的输入框抢到了焦点，但现在是游戏模式：放掉它，这一下照常发给远端
  const kbGrab = (e) => {
    if (e.target.id !== 'soft-kb') return false;
    if (!gameKeys()) return true;
    e.target.blur();
    return false;
  };
  window.addEventListener('keydown', (e) => {
    if (barKey(e, true) || !active() || kbGrab(e) || inTerm(e)) return;
    const raw = keyName(e.code);
    if (!raw) return;
    e.preventDefault();
    const k = mapKey(raw);
    // 粘贴快捷键：先让剪贴板模块把本机剪贴板追平到远端（要传文件时等传完），再把按键发过去
    if (raw === 'v' && (e.ctrlKey || e.metaKey) && !e.altKey && !e.repeat) {
      const p = clip.beforePaste();
      if (p) {
        const mod = mapKey(e.metaKey ? 'meta' : 'control');
        p.finally(() => { if (down.has(mod)) { send({ t: 'k', k, d: 1 }); send({ t: 'k', k, d: 0 }); } else send({ t: 'c', keys: [mod, k] }); });
        return;
      }
    }
    // Mac 浏览器在按住 ⌘ 时不发普通键的 keyup，远端会卡键，所以这种情况直接发一次“按下+松开”
    if (isMacLocal && e.metaKey && !MODS.has(raw)) {
      send({ t: 'k', k, d: 1 });
      send({ t: 'k', k, d: 0 });
      return;
    }
    if (e.repeat) return; // 按住不放时由远端系统自己连发
    down.add(k);
    send({ t: 'k', k, d: 1 });
  });
  window.addEventListener('keyup', (e) => {
    if (barKey(e, false) || !active() || kbGrab(e) || inTerm(e)) return;
    const raw = keyName(e.code);
    if (!raw) return;
    const k = mapKey(raw);
    e.preventDefault();
    down.delete(k);
    send({ t: 'k', k, d: 0 });
  });
  const releaseAll = () => { down.forEach((k) => send({ t: 'k', k, d: 0 })); down.clear(); };
  window.addEventListener('blur', releaseAll);

  // 手机软键盘：见 mobile.js（输入法组字、功能键条）
  $('#r-kb').onclick = () => $('#soft-kb').focus();

  // ---------- 工具栏 ----------
  $('#bar-handle').onclick = () => bar.classList.toggle('hide');   // 只在全屏时看得见
  // 工具栏的按钮、下拉框点完放掉焦点：留着的话，之后在画面上按空格 / 回车会再“点”它一次
  // （比如“键盘”按钮被再点一次，焦点进了屏幕键盘的输入框，远端就收不到按键了）。按钮自己把焦点挪走的不管
  // 只管鼠标 / 触摸点的：用键盘（Tab、回车）操作工具栏的人要的就是焦点留在原处。
  // 勾选框、单选（模式开关）、滑块也算：焦点留在它们身上，游戏里按方向键会改它们而不是发给远端
  let barPtr = true;   // 最近一次操作工具栏用的是不是鼠标 / 触摸
  bar.addEventListener('pointerdown', () => { barPtr = true; }, true);
  bar.addEventListener('keydown', () => { barPtr = false; }, true);
  // 下拉框（select）只在选完（change）时放：点击时就放的话，浏览器刚弹出的选项列表会立刻被收掉，下拉打不开
  const dropFocus = (e) => {
    if (!barPtr) return;
    const sel = e.type === 'change' ? 'button, select, input[type=checkbox], input[type=radio], input[type=range]'
      : 'button, input[type=checkbox], input[type=radio], input[type=range]';
    const t = e.target.closest && e.target.closest(sel);
    if (t && document.activeElement === t) t.blur();
  };
  bar.addEventListener('click', dropFocus, true);   // 捕获阶段：有的下拉自己拦了冒泡
  bar.addEventListener('change', dropFocus);

  // ---------- 工具栏分组下拉（画质 / 输入 / 剪贴板 / 更多，以及从“更多”里点开的应用、安全状态面板） ----------
  // 按钮带 data-pop="下拉的 id"。同一时间只开一个；下拉里带 data-shut 的按钮点完就收起；
  // 用键盘打开时焦点进第一项，↑↓ 换项，Esc 收起并回到按钮。开下拉、点里面的项都记一笔（只记 id，不记内容）
  const barPops = () => [...bar.querySelectorAll('.tb-pop')];
  const openPop = () => barPops().find((p) => !p.hidden) || null;
  const closePops = (keep) => {
    for (const p of barPops()) {
      if (p === keep || p.hidden) continue;
      if (p.contains(document.activeElement)) document.activeElement.blur();
      p.hidden = true;
    }
  };
  const uiLog = (ev, d) => { try { window.SDT && window.SDT.log(ev, d); } catch {} };
  // 连接质量的详情面板：和下拉一样只在点击时开，同一时间和下拉只开一个
  function hudOpen(on) {
    const w = $('#hudw');
    if (w.classList.contains('open') === !!on) return;
    w.classList.toggle('open', !!on);
    if (!on) hudTip.on = false;
    uiLog('ui.hud', { open: on ? 1 : 0 });
  }
  window.sdBar = { closePops, hud: hudOpen };
  // 所有弹出统一“点别处就收起”。在 pointerdown（捕获阶段）上判断，而不是 click：
  // 手机上 mobile.js 在画面的 touchstart 里 preventDefault 了，点画面根本不产生 click，以前靠 document 的 click 收起的下拉就关不掉；
  // 悬浮球、功能键条等也各自拦了事件。pointerdown 在这些之前、且一定会到
  document.addEventListener('pointerdown', (e) => {
    const t = e.target;
    if (!t || !t.closest) return;
    if (!t.closest('#bar')) {
      const p = openPop();
      if (p) { uiLog('ui.pop-away', { p: p.id === 'r-pop' ? 'more' : p.id.replace(/^r-|-pop$/g, '') }); closePops(); }
    }
    if (!t.closest('#hudw')) hudOpen(false);
  }, true);
  bar.addEventListener('click', (e) => {
    const t = e.target.closest && e.target.closest('[data-pop]');
    if (t) closePops(document.getElementById(t.dataset.pop));   // 别的下拉先收起，自己的由按钮的处理函数去开关
    // 点标题栏上别的按钮 / 空白处：也收起（有的按钮自己拦了冒泡，document 上的 click 等不到）。
    // 屏幕标签页上的分辨率菜单（#r-tabs）自己管开关
    else if (e.target.closest && !e.target.closest('.tb-pop, #r-tabs')) closePops();
    const it = e.target.closest && e.target.closest('.tb-pop button[id]');
    if (it && !t) uiLog('ui.tb', { id: it.id });
    if (e.target.closest && e.target.closest('.tb-pop [data-shut]')) {
      setTimeout(() => {
        closePops();
        // 手机上工具栏是盖在画面上的：点了“屏幕键盘”“终端”这类就把工具栏也收起来
        if (document.documentElement.classList.contains('mobile')) document.documentElement.classList.remove('bar-open');
      }, 0);
    }
  }, true);
  bar.addEventListener('change', (e) => { const el = e.target; if (el.id && el.closest('.tb-pop')) uiLog('ui.tb', { id: el.id }); });
  $('#r-in').onclick = (e) => { e.stopPropagation(); $('#r-in-pop').hidden = !$('#r-in-pop').hidden; };
  $('#r-in-pop').onclick = (e) => e.stopPropagation();
  document.addEventListener('click', () => { $('#r-in-pop').hidden = true; });
  // 下拉开 / 关时：同步按钮的 aria-expanded，记一笔；键盘打开的把焦点放进第一项
  // 单选组（模式开关）只算选中的那一个：组里左右键切换，上下键换到下一项
  const focusables = (p) => [...p.querySelectorAll('button, select, input, [tabindex]')].filter((el) => !el.disabled && el.type !== 'hidden'
    && (el.offsetParent !== null || el.type === 'radio') && !el.closest('[hidden]') && (el.type !== 'radio' || el.checked));
  new MutationObserver((list) => {
    for (const m of list) {
      const p = m.target;
      if (!p.classList || !p.classList.contains('tb-pop')) continue;
      const open = !p.hidden;
      for (const b of bar.querySelectorAll(`[data-pop="${p.id}"]`)) b.setAttribute('aria-expanded', String(open));
      if (!open) continue;
      uiLog('ui.pop', { p: p.id === 'r-pop' ? 'more' : p.id.replace(/^r-|-pop$/g, ''), kb: barPtr ? 0 : 1 });
      if (!barPtr && !p.contains(document.activeElement)) { const f = focusables(p)[0]; if (f) f.focus(); }
    }
  }).observe(bar, { subtree: true, attributes: true, attributeFilter: ['hidden'] });
  // 焦点在工具栏里时的按键（window 上的远控键盘监听最先问这里）：返回 true 表示这一下归工具栏，别发给远端。
  // 没开下拉时一律照旧发给远端：鼠标点过、焦点意外留在工具栏上，也不能吞掉游戏里的按键
  function barKey(e, down) {
    const el = e.target;
    if (!el || !el.closest || !el.closest('#bar')) return false;
    const typing = el.matches('textarea, input:not([type=checkbox]):not([type=radio]):not([type=range])');
    const pop = openPop();
    if (!pop && !typing) return false;
    if (!down || !pop) return true;
    if (e.key === 'Escape') {
      e.preventDefault();
      const t = bar.querySelector(`[data-pop="${pop.id}"]`);
      closePops();
      if (t && t.offsetParent !== null) t.focus();
      return true;
    }
    if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && pop.contains(el) && !el.matches('select, textarea')) {
      e.preventDefault();
      const all = focusables(pop), i = all.indexOf(el);
      const n = all[(i + (e.key === 'ArrowDown' ? 1 : all.length - 1)) % all.length];
      if (n) n.focus();
    }
    return true;
  }
  // 标题栏上“画面设置”按钮显示当前的选择（办公 · 高清 10M · 60 帧 · 最高 2K）
  // 画质整体拉满（码率、帧率、分辨率三项都在最高档：原画 + 最高帧率 + 原生分辨率）时，
  // 按钮上画质那一段换成暗金色并带流光（样式见 style.css 的 q-max）；刚拉满的那一下再划过一道光
  const Q_KEYS = ['#r-quality', '#r-fps', '#r-res'];
  // 每项的“最高档”：数值最大的那个；分辨率的 0 是原生分辨率，算最高
  const atTop = (id) => {
    const e = $(id), rank = (o) => (id === '#r-res' && +o.value === 0 ? Infinity : +o.value);
    const opts = [...e.options];
    return opts.length > 0 && e.selectedIndex >= 0 && rank(e.options[e.selectedIndex]) === Math.max(...opts.map(rank));
  };
  let qMax = null;
  function syncModeSeg() {
    const v = $('#r-mode').value;
    document.querySelectorAll('#r-mode-seg input').forEach((r) => { r.checked = r.value === v; });
    // “输入”按钮上不再显示模式（合到“画质”那个按钮上了）；#r-in-sum 留着不显示，文字照旧跟着
    const sum = $('#r-in-sum');
    if (sum) sum.textContent = v === 'game' ? '游戏' : '办公';
  }

  // ---------- 画质 + 模式一体化面板 ----------
  // 最上面 办公 / 游戏：模式定的是按键鼠标怎么发（#r-mode 跟着它走）和帧率受不受本机刷新率限制，外加一组默认档位。
  // 档位在哪个模式下都能改，改了不换模式，各模式各记各的（以前改一档就跳到第三个模式“自定义”：想要“游戏的操作 + 4K”
  // 就被踢出游戏预设，帧率上限、虚拟屏这些按“是不是游戏模式”判断的规则在自定义下说不清）。
  // 码率 / 帧率 / 分辨率在界面上是档位条，背后还是原来的三个下拉框（藏着）：档位条改下拉框的值并派发 change，
  // 下拉框变了档位条跟着变。
  // 记在本机 sd_profile：{ p: 'office' | 'game', set: { office: {…}, game: {…} } }，set 里只有那个模式下改过的档（q / fps / res / c444）；
  // 没改过的跟默认走（游戏的默认帧率会随对方屏幕变）。老格式 { p: 'custom', custom: {…} } 在下面迁过来
  const TIERS = ['r-quality', 'r-fps', 'r-res'];
  const PROF_OFF = PREVIEW || EXTEND;   // 页内预览、无线副屏不走这一套
  const prof = (() => { try { const v = JSON.parse(localStorage.getItem('sd_profile') || '{}'); return v && typeof v === 'object' ? v : {}; } catch { return {}; } })();
  const profCur = () => ({ q: $('#r-quality').value, fps: $('#r-fps').value, res: $('#r-res').value, c444: c444On(), keys: $('#r-mode').value === 'game' ? 'game' : 'office' });
  if (!prof.set || typeof prof.set !== 'object') prof.set = {};
  const profSave = () => { try { localStorage.setItem('sd_profile', JSON.stringify({ p: prof.p, set: prof.set })); } catch {} };
  let profBusy = false, profAsked = false;
  // 对方屏幕的刷新率：这次连接报的优先，没报过用上次记下的（游戏预设一连上就能用对帧率，不用先 60 再跳）
  const hostHz = () => {
    // 现在看的是虚拟屏、而且它能换刷新率：它报上来的只是当前这一档（要 60 帧时就是 60Hz），能到多少由我们定，
    // 所以能选到它的最高档（游戏预设默认选多少另算，见 gameFps）
    if (vdInfo.cur && vdInfo.hz > 60) return vdInfo.hz;
    const hz = +(hostInfo && hostInfo.hz) || +(hstat && hstat.hz) || 0;
    if (hz || !lastDev) return hz;
    try { return +localStorage.getItem('sd_hz_' + lastDev.id) || 0; } catch { return 0; }
  };
  const fpsOpts = () => [...$('#r-fps').options].map((o) => +o.value).sort((a, b) => a - b);
  // 本机屏幕给帧率定的上限：游戏模式不限，其它模式是本机刷新率（不知道时不限）
  // “游戏模式”指游戏预设，或者自定义里按键选了“全部发给远端”（在游戏预设上手动改帧率会跳到自定义，不能因此又被限住）
  const localCap = () => (PROF_OFF || prof.p === 'game' || $('#r-mode').value === 'game' ? 0 : localHz);
  // 实际向对方要的帧率：选的那一档，超过本机刷新率时退到够得着的最高一档
  const effFps = () => {
    const v = +$('#r-fps').value, cap = localCap();
    if (!cap || v <= cap) return v;
    const ok = fpsOpts().filter((o) => o <= cap);
    return ok.length ? ok[ok.length - 1] : v;
  };
  // 游戏预设的帧率：对方屏幕刷新率能到的最高一档（不知道刷新率时按 60）
  // 虚拟屏的刷新率由我们定，默认不直接顶到最高档（240 帧的码率和解码负担是 60 帧的四倍）：按本机屏幕的刷新率，至少 120；
  // 想更高的自己点
  const gameFps = () => {
    let hz = hostHz() || 60;
    if (vdInfo.cur && vdInfo.hz > 60) hz = Math.min(hz, Math.max(localHz, 120));
    const ok = fpsOpts().filter((v) => v <= hz);
    return ok.length ? ok[ok.length - 1] : fpsOpts()[0];
  };
  const PROF_KEYS = ['q', 'fps', 'res', 'c444'];
  const profDef = (p) => (p === 'game' ? { q: '0', fps: String(gameFps()), res: '1440', c444: false } : { q: '0', fps: '60', res: '0', c444: true });
  // cur 里和这个模式的默认不一样的那几档
  const profDiff = (p, cur) => {
    const d = profDef(p), o = {};
    for (const k of PROF_KEYS) if (cur[k] != null && String(cur[k]) !== String(d[k])) o[k] = cur[k];
    return o;
  };
  // 老格式：自定义的按它当时的按键方式归到办公或游戏，档位原样留着；更早只存过档位的老用户归到办公、档位也留着；新用户默认办公
  if (prof.p !== 'office' && prof.p !== 'game') {
    const old = prof.p === 'custom' && prof.custom && typeof prof.custom === 'object' ? prof.custom : TIERS.some((id) => prefs[id]) ? profCur() : null;
    prof.p = old && old.keys === 'game' ? 'game' : 'office';
    if (old) prof.set[prof.p] = profDiff(prof.p, old);
    profSave();
  }
  const profSet = () => { const o = prof.set[prof.p]; return o && typeof o === 'object' ? o : {}; };
  const profWant = () => ({ ...profDef(prof.p), ...profSet(), keys: prof.p });
  // 连接时用哪个模式。m：发起方（控制台 / 客户端）给的；它明确要游戏模式的，头一次连接切到游戏预设（不改记住的选择）
  function profMode(m) {
    if (PROF_OFF) return m;
    if (!profAsked) { profAsked = true; if (m === 'game' && prof.p !== 'game') { prof.p = 'game'; profApply(true); } }
    return profWant().keys === 'game' ? 'game' : 'office';
  }
  // 自动码率：协议里码率是个上限，被控端在上限内按线路自己调。“自动”就是按分辨率和帧率给一个够用的上限
  function autoKbps() {
    const cap = +$('#r-res').value, src = (video && video.videoHeight) || 0;
    const h = cap && src ? Math.min(cap, src) : cap || src || 1440;
    let k = h <= 720 ? 6000 : h <= 1080 ? 10000 : h <= 1440 ? 16000 : 25000;
    if (effFps() > 120) k *= 2; else if (effFps() > 60) k *= 1.5;
    if (c444On() && !c444Why()) k *= 1.3;
    // AV1 同样的画质要的码率少两三成：上限跟着降，省下的就是带宽
    if (av1Live) k *= 0.7;
    return Math.min(50000, Math.round(k / 500) * 500);
  }
  // 把当前模式的一组值写进下拉框（quiet：页面刚打开、还没连接，只改值不派发 change）
  function profApply(quiet) {
    if (PROF_OFF) return;
    const w = profWant();
    profBusy = true;
    try {
      for (const [id, v] of [['r-quality', w.q], ['r-fps', w.fps], ['r-res', w.res]]) {
        const el = $('#' + id);
        if (el.value === String(v) || ![...el.options].some((o) => o.value === String(v))) continue;
        el.value = String(v);
        if (!quiet) el.dispatchEvent(new Event('change', { bubbles: true }));
      }
      const km = w.keys === 'game' ? 'game' : 'office';
      if ($('#r-mode').value !== km) {
        $('#r-mode').value = km;
        if (!quiet) $('#r-mode').dispatchEvent(new Event('change', { bubbles: true }));
      }
      if (quiet) { try { localStorage.setItem('sd_c444', w.c444 ? '1' : '0'); } catch {} c444UI(); }
      else setC444(!!w.c444, false);
    } finally { profBusy = false; }
    profUI();
    setSummary();
  }
  // 人手动改了某一档：记在当前模式名下（和默认一样的不记，那一档继续跟默认走），模式不变
  function profEdited() {
    if (PROF_OFF || profBusy) return;
    // 按键方式被别处改了：它就是模式本身，当作切模式
    const km = $('#r-mode').value === 'game' ? 'game' : 'office';
    if (km !== prof.p) {
      prof.p = km;
      profSave();
      tele('log', 'ui.mode', { p: prof.p, via: 'keys' });
      profApply(false);
      return;
    }
    prof.set[prof.p] = profDiff(prof.p, profCur());
    profSave();
    profUI();
    setSummary();
  }
  const MODE_ICON = {
    office: '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="12.5" rx="2" stroke="#6ab0ff"/><path d="M9 20.5h6M12 16.5v4" stroke="#6ab0ff"/><path d="M7 8.5h7M7 12h4.5" stroke="#bfe0ff"/></svg>',
    game: '<svg viewBox="0 0 24 24"><path d="M7.5 7h9a5 5 0 0 1 4.9 4.1l.9 4.6a2.4 2.4 0 0 1-4.2 2L16.4 16H7.6l-1.7 1.7a2.4 2.4 0 0 1-4.2-2l.9-4.6A5 5 0 0 1 7.5 7z" stroke="#f0b95a"/><path d="M8 10v3M6.5 11.5h3" stroke="#ffe1a3"/><circle cx="15" cy="12.6" r="1.1" fill="#6ee7a8" stroke="none"/><circle cx="17.6" cy="10.4" r="1.1" fill="#ff7a7a" stroke="none"/></svg>',
  };
  // 某个模式的说明：有哪些限制、默认档位是什么、这个模式下改过哪些（说明卡和工具栏按钮的悬停提示都用它）
  function modeTip(p) {
    const d = profDef(p), o = prof.set[p] && typeof prof.set[p] === 'object' ? prof.set[p] : {};
    const opt = (id, v) => { const x = [...$(id).options].find((e) => e.value === String(v)); return x ? x.textContent : String(v); };
    const rows = p === 'game' ? [
      ['按键', '全部发给远端（含系统快捷键），鼠标可锁定'],
      ['帧率', `默认 ${d.fps} 帧：对方屏幕能到的最高档，看虚拟屏时按本机刷新率、至少 120。不受本机刷新率限制，可以选得更高`],
      ['分辨率', `默认${opt('#r-res', d.res)}`],
      ['色彩', '默认标准色彩'],
      ['码率', '默认自动；超过 60 帧时上限跟着提高'],
    ] : [
      ['按键', '系统快捷键留给本机，鼠标不锁定'],
      ['帧率', `默认 60 帧；最高到本机屏幕的刷新率${localHz ? `（${localHz}Hz）` : ''}，再高的档选不了`],
      ['分辨率', `默认${opt('#r-res', d.res)}`],
      ['色彩', '默认真彩 4:4:4；对方出不了时用标准色彩'],
      ['码率', '默认自动'],
    ];
    const chg = [];
    if ('q' in o) chg.push('码率 ' + opt('#r-quality', o.q));
    if ('fps' in o) chg.push('帧率 ' + opt('#r-fps', o.fps));
    if ('res' in o) chg.push('分辨率 ' + opt('#r-res', o.res));
    if ('c444' in o) chg.push(o.c444 ? '真彩开' : '真彩关');
    return { title: p === 'game' ? '游戏模式 · 流畅优先' : '办公模式 · 清晰优先', rows, chg };
  }
  function tipShow(p, at) {
    const el = $('#r-prof-tip');
    if (!el) return;
    const t = modeTip(p), mk = (tag, txt) => { const e = document.createElement(tag); e.textContent = txt; return e; };
    const dl = document.createElement('dl');
    for (const [k, v] of t.rows) dl.append(mk('dt', k), mk('dd', v));
    el.replaceChildren(mk('b', t.title), dl);
    if (t.chg.length) { const c = mk('div', '你改过：' + t.chg.join('、')); c.className = 'chg'; el.append(c); }
    el.dataset.p = p;
    el.style.top = (at.offsetTop + at.offsetHeight + 6) + 'px';
    el.hidden = false;
  }
  function profUI() {
    document.querySelectorAll('#r-prof input').forEach((r) => { r.checked = r.value === prof.p; });
    const note = $('#r-prof-note');
    if (note) note.textContent = prof.p === 'game' ? '流畅优先：按键全部发给远端，鼠标可锁定；帧率不受本机刷新率限制'
      : '清晰优先：文字、细线不发虚；系统快捷键留给本机';
    const km = $('#r-km-sec');
    if (km) km.hidden = true;
    const rs = $('#r-prof-reset');
    if (rs) rs.hidden = !Object.keys(profSet()).length;
    $('#r-set-pop').dataset.p = prof.p;
    tierLimit();
  }
  // 档位条：按下拉框的选项生成一排单选（从低到高；码率的“自动”排最前，分辨率的“原生”排最后）
  const tierRank = (id, v) => (id === 'r-res' && v === 0 ? Infinity : v);
  const tierSync = () => TIERS.forEach((id) => {
    const v = $('#' + id).value;
    document.querySelectorAll(`.tiers[data-for="${id}"] input`).forEach((r) => { r.checked = r.value === v; });
  });
  TIERS.forEach((id) => {
    const sel = $('#' + id);
    if (PROF_OFF) { sel.hidden = false; return; }
    const seg = document.createElement('span'), why = document.createElement('small');
    seg.className = 'tb-seg tiers'; seg.dataset.for = id; seg.setAttribute('role', 'radiogroup'); seg.setAttribute('aria-label', sel.title);
    why.className = 'tier-why'; why.hidden = true;
    [...sel.options].sort((a, b) => tierRank(id, +a.value) - tierRank(id, +b.value)).forEach((o) => {
      const l = document.createElement('label'), r = document.createElement('input'), t = document.createElement('span');
      r.type = 'radio'; r.name = id + '-seg'; r.value = o.value;
      t.textContent = o.dataset.s || o.textContent;
      l.title = o.textContent;
      l.append(r, t); seg.append(l);
    });
    sel.after(seg, why);
    seg.addEventListener('change', (e) => {
      const r = e.target;
      if (!r.checked || sel.value === r.value) return;
      sel.value = r.value;
      sel.dispatchEvent(new Event('change', { bubbles: true }));
    });
    sel.addEventListener('change', () => { tierSync(); profEdited(); });
  });
  // 到不了的档位置灰，并在那一行下面写明原因（对方屏幕刷新率 / 老版本 / 真彩软解）
  function tierLimit() {
    if (PROF_OFF) return;
    const hs = hstat && Date.now() - hstat.at < 6000 ? { ...hostInfo, ...hstat } : hostInfo;
    const hz = hostHz(), old = !!(sid && hs && hs.hz === undefined && +hs.fpsCap === 60 && hstat);
    const soft = softFps ? softCap() : null;
    const lc = localCap();
    const why = { 'r-fps': (v) => (hz && v > hz ? `对方屏幕 ${hz}Hz` : lc && v > lc ? `本机屏幕 ${lc}Hz，再高也显示不出来（游戏模式不限）` : old && v > 60 ? '对方版本最高 60 帧，升级后可到 120' : softFps && v > softFps ? `真彩由软件解码，最高 ${softFps} 帧` : ''),
      'r-res': (v) => (soft && v && v > soft.res ? `真彩由软件解码，最高 ${soft.res}p` : '') };
    for (const id of ['r-fps', 'r-res']) {
      const seg = document.querySelector(`.tiers[data-for="${id}"]`);
      if (!seg) continue;
      const notes = [];
      seg.querySelectorAll('input').forEach((r) => {
        const t = why[id](+r.value);
        // 120 以上的帧率档：对方屏幕够得着才显示，免得一排灰的
        if (id === 'r-fps' && +r.value > 120) { r.parentNode.hidden = !(hz >= +r.value); if (r.parentNode.hidden) return; }
        r.disabled = !!t;
        r.parentNode.classList.toggle('off', !!t);
        if (t && !notes.includes(t)) notes.push(t);
      });
      const note = seg.nextElementSibling;
      note.textContent = notes.join('；');
      note.hidden = !notes.length;
      if (id === 'r-fps') vdHint(note, hz);
    }
  }
  // 游戏模式下，本机屏幕刷新率比对方物理屏高、而对方的虚拟屏能建得更高：提示改用虚拟屏（刷新率由我们定，不受对方物理屏限制）。
  // 对方虚拟屏最高也不比物理屏高时不提示（提示了也没用）
  let vdHinted = '';
  function vdHint(after, hz) {
    let el = $('#r-vd-hint');
    const top = Math.min(localHz, vdInfo.hz || 0);
    const show = !localCap() && !PROF_OFF && !!sid && localHz && hz && vdInfo.ok && !vdInfo.cur && top > hz;
    if (!show) { if (el) el.hidden = true; return; }
    if (!el) {
      el = document.createElement('small');
      el.id = 'r-vd-hint'; el.className = 'tier-why';
      const t = document.createElement('span'), b = document.createElement('button');
      b.type = 'button'; b.textContent = '用虚拟屏';
      b.onclick = () => {
        tele('log', 'ui.vd-hint', { act: 'use', on: vdInfo.on });
        const add = document.querySelector('#r-tabs .add');
        if (vdInfo.on && vdInfo.id) send({ t: 'disp', id: vdInfo.id });
        else if (add) add.click();
      };
      el.append(t, ' ', b);
      after.after(el);
    }
    el.firstChild.textContent = `本机屏幕 ${localHz}Hz，对方屏幕只有 ${hz}Hz：改用虚拟屏可以到 ${top} 帧`;
    el.hidden = false;
    const k = `${localHz}/${hz}/${top}`;
    if (k !== vdHinted) { vdHinted = k; tele('log', 'ui.vd-hint', { act: 'show', local: localHz, host: hz, top }); }
  }
  // 被控端报了属性（刷新率等）：记下刷新率，档位重新置灰；游戏预设的帧率跟着走
  function profHost() {
    const hz = +(hostInfo && hostInfo.hz) || 0;
    if (hz && lastDev && !vdInfo.cur) { try { localStorage.setItem('sd_hz_' + lastDev.id, String(hz)); } catch {} }
    tierLimit();
    if (!PROF_OFF && prof.p === 'game' && $('#r-fps').value !== String(profWant().fps)) profApply(false);
  }
  // 帧率被什么限住了。靠估计：实际帧数明显低于上限、而“编码每帧耗时 × 实际帧数”已经占满一秒，就是编码跟不上，
  // 优先于屏幕刷新率 / 码率的解释。k：enc 编码 / hz 屏幕 / old 老版本 / cap 码率低时被控端主动降的 / '' 没被限
  let limitSeen = '';
  function fpsLimit(hs, fpsNow) {
    if (!hs) return { k: '', text: '' };
    const want = effFps(), hz = +hs.hz || 0, cap = +hs.fpsCap || 0, enc = +hs.encMs || 0;
    const top = Math.min(want, hz || Infinity, cap || Infinity);
    let k = '', text = '';
    if (enc > 0 && fpsNow > 5 && fpsNow < top * 0.92 && enc * fpsNow >= 900) {
      k = 'enc';
      text = `编码跟不上：每帧 ${enc} ms，最多约 ${Math.floor(1000 / enc)} 帧。可以降低分辨率${c444Active() ? '或关掉真彩' : ''}`;
    } else if (hz && hz < want && (!cap || hz <= cap)) { k = 'hz'; text = `对方屏幕 ${hz}Hz，最多 ${hz} 帧`; }
    else if (hs.hz === undefined && cap === 60 && want > 60) { k = 'old'; text = '被控端版本最高 60 帧，升级后可到 120'; }
    else if (cap && cap < want) { k = 'cap'; text = `线路码率还低，暂时限 ${cap} 帧`; }
    if (k !== limitSeen) {
      limitSeen = k;
      tele('log', 'quality.limit', { k, fps: fpsNow, want, hz, cap, encMs: enc });
      if (k === 'enc') tele('snap', 'fps.enc-bound');
    }
    return { k, text };
  }
  // 面板最底下一行：实际跑到多少；被编码 / 码率限住时再说一句卡在哪（屏幕刷新率的原因写在置灰的档位旁边，这里不重复）
  function qualLive(hs, fpsNow, kbps) {
    const el = $('#r-live');
    if (!el || PROF_OFF) return;
    tierLimit();
    if (!hs && !fpsNow) { el.hidden = true; return; }   // 还没出画面
    const bw = kbps >= 1000 ? (kbps / 1000).toFixed(1) + ' Mbps' : Math.round(kbps || 0) + ' Kbps';
    const parts = [`实际 ${fpsNow} 帧`, bw];
    if (hs && hs.encMs != null) parts.push(`编码每帧 ${hs.encMs} ms`);
    const lim = fpsLimit(hs, fpsNow);
    const a = document.createElement('span');
    a.textContent = parts.join(' · ');
    el.replaceChildren(a);
    if (lim.k === 'enc' || lim.k === 'cap') { const b = document.createElement('span'); b.className = 'warn'; b.textContent = lim.text; el.append(b); }
    el.hidden = false;
    // 游戏模式的按钮上带着帧数：刷新率变了要跟着改
    if (prof.p === 'game') setSummary();
  }
  // 标题栏上“画质”按钮：模式用彩色图标表示（办公是蓝色显示器、描蓝边；游戏是金色手柄、描金边，一眼看出按键会全部发给远端），
  // 图标后面只跟这个模式下改过的档，游戏模式另外总带着帧数；悬停提示是这个模式的完整说明。
  // 三项都拉到最高档时那一段换成暗金色并带流光（q-max）。页内预览、无线副屏没有模式，照旧显示三个具体值
  const setSummary = () => {
    const txt = (id) => { const e = $(id); return e.options[e.selectedIndex] ? e.options[e.selectedIndex].textContent : ''; };
    const btn = $('#r-set');
    const p = PROF_OFF ? '' : prof.p;
    const max = Q_KEYS.every(atTop);
    const sum = $('#r-set-sum');
    const o = p ? profSet() : {};
    // 有模式时按钮上始终写“实际分辨率 · 帧率”（比如 4K · 60 帧），码率改过才加上；
    // 分辨率按画面实际的高度说（上限选“原生”或对方屏幕比上限小时，说的是真的在看的那个），还没出画面时先写选的那一档
    const resNow = () => {
      const h = (video && video.videoHeight) || 0;
      if (!h) { const e = $('#r-res'), op = e.options[e.selectedIndex]; return (op && op.dataset.s) || ''; }
      return h >= 2100 ? '4K' : h >= 1400 ? '2K' : h + 'p';
    };
    // 两头的 HDR 都通了（被控端按 HDR 发、本机按 HDR 解出来显示）就标上 HDR
    const hdr = hdrLive() && 'HDR';
    const q = !p ? [Q_KEYS.map(txt).filter(Boolean).join(' · ') || '画质', hdr].filter(Boolean).join(' · ')
      : [resNow(), `${effFps()} 帧`, hdr, ('q' in o) && txt('#r-quality')].filter(Boolean).join(' · ');
    const ico = $('#r-set-ico');
    if (ico && ico.dataset.p !== p) { ico.dataset.p = p; ico.innerHTML = MODE_ICON[p] || ''; }
    if (p) {
      const t = modeTip(p);
      btn.title = [t.title, ...t.rows.map(([k, v]) => `${k}：${v}`), ...(t.chg.length ? ['你改过：' + t.chg.join('、')] : [])].join('\n');
      btn.setAttribute('aria-label', (p === 'game' ? '游戏模式' : '办公模式') + (q ? '，' + q : ''));
    }
    if (sum.textContent !== q || !!sum.querySelector('.q-gem') !== max) {
      sum.textContent = '';
      if (max) { const s = document.createElement('span'); s.className = 'q-gem'; s.textContent = q; sum.append(s); }
      else sum.textContent = q;
    }
    syncModeSeg();
    tierSync();
    btn.classList.toggle('game', p === 'game');
    btn.classList.toggle('office', p === 'office');
    btn.classList.toggle('q-max', max);
    Q_KEYS.forEach((id) => $(id).classList.toggle('q-max', max));
    if (max && qMax === false) {
      btn.classList.remove('q-flash');
      void btn.offsetWidth;   // 重新触发动画
      btn.classList.add('q-flash');
      setTimeout(() => btn.classList.remove('q-flash'), 1200);
    }
    qMax = max;
  };
  if (!PROF_OFF) {
    document.querySelectorAll('#r-prof input').forEach((r) => {
      r.onchange = () => {
        if (!r.checked || prof.p === r.value) return;
        prof.p = r.value;
        profAsked = true;
        profSave();
        tele('log', 'ui.mode', { p: prof.p, via: 'pick' });
        profApply(false);
        pushCfg();   // 帧率那一档没变，但“超过本机刷新率”的上限随模式变
      };
    });
    // 鼠标停在模式上：弹出这个模式的说明卡（触屏没有悬停，工具栏按钮的提示和下面那行说明照样在）
    document.querySelectorAll('#r-prof label').forEach((l) => {
      l.addEventListener('pointerenter', (e) => { if (e.pointerType === 'mouse') tipShow(l.querySelector('input').value, $('#r-prof')); });
      l.addEventListener('pointerleave', () => { $('#r-prof-tip').hidden = true; });
    });
    $('#r-prof-reset').onclick = () => {
      prof.set[prof.p] = {};
      profSave();
      tele('log', 'ui.mode', { p: prof.p, via: 'reset' });
      profApply(false);
      pushCfg();
    };
    $('#r-mode').addEventListener('change', profEdited);
    profApply(true);
    window.addEventListener('sd-local-hz', () => { tierLimit(); pushCfg(); });
  } else { const p = $('#r-prof'); if (p) { p.hidden = true; $('#r-prof-note').hidden = true; } }
  const pushCfg = () => { setSummary(); send({ t: 'cfg', ...cfg() }); };
  $('#r-set').onclick = (e) => { e.stopPropagation(); $('#r-pop').hidden = true; $('#r-clip-pop').hidden = true; $('#r-set-pop').hidden = !$('#r-set-pop').hidden; };
  $('#r-set-pop').onclick = (e) => e.stopPropagation();
  document.addEventListener('click', () => { $('#r-set-pop').hidden = true; });
  setTimeout(setSummary, 0);
  $('#r-mode').onchange = (e) => { mode = e.target.value; pushCfg(); };
  // 模式的两段开关：点了就改下拉框并当作它变了
  document.querySelectorAll('#r-mode-seg input').forEach((r) => {
    r.onchange = () => {
      if (!r.checked || $('#r-mode').value === r.value) return;
      $('#r-mode').value = r.value;
      $('#r-mode').dispatchEvent(new Event('change'));
    };
  });
  // 画面在本机怎么摆：适应窗口（默认）/ 原始大小，记在本机。只改本机显示，坐标换算按画面实际的外框算，照样准
  {
    let one = false;
    try { one = localStorage.getItem('sd_scale') === '1'; } catch {}
    const html = document.documentElement.classList;
    const apply = () => {
      const on = one && !html.contains('mobile') && !EXTEND;
      $('#stage').classList.toggle('scale-1', on);
      const b = $('#r-scale');
      b.classList.toggle('on', on);
      b.title = on ? '原始大小：画面一个像素对一个像素，放不下才缩小（点一下改成适应窗口）' : '适应窗口：画面等比缩放铺满窗口，对方分辨率低时放大显示（点一下改成原始大小）';
      // 原始大小按物理像素算：高分屏上 1 个 CSS 像素是好几个物理像素
      const dpr = window.devicePixelRatio || 1;
      video.style.width = on && video.videoWidth ? video.videoWidth / dpr + 'px' : '';
      video.style.height = on && video.videoHeight ? video.videoHeight / dpr + 'px' : '';
    };
    $('#r-scale').onclick = () => {
      one = !one;
      try { localStorage.setItem('sd_scale', one ? '1' : '0'); } catch {}
      apply();
      toast(one ? '原始大小' : '适应窗口', 1500);
    };
    video.addEventListener('resize', apply);
    addEventListener('resize', apply);
    video.addEventListener('resize', () => { setSummary(); hdrProbe(); });   // 按钮上写的是实际分辨率
    // 窗口挪到另一块屏（HDR ↔ 普通）时更新 HDR 标识
    try { matchMedia('(dynamic-range: high)').addEventListener('change', () => { setSummary(); c444UI(); }); } catch {}
    apply();
  }
  // 把远端电脑的屏幕切到另一个分辨率（被控端支持时才显示这一项）
  $('#r-quality').onchange = pushCfg;
  $('#r-fps').onchange = pushCfg;
  $('#r-res').onchange = pushCfg;
  $('#r-swap').onclick = () => {
    releaseAll();
    setSwap(!swapMeta);
    try { localStorage.setItem('sd_swap', swapMeta ? '1' : '0'); } catch {}
    toast(swapMeta ? '已开启：本机 ⌘ 当作远端 Ctrl（游戏模式下不换）' : '已关闭键位互换');
  };
  $('#r-display').onchange = (e) => send({ t: 'disp', id: e.target.value });
  $('#r-keys').onchange = (e) => {
    if (e.target.value) send({ t: 'c', keys: e.target.value.split(',') });
    e.target.value = '';
    e.target.blur();
  };
  $('#r-lock').onclick = () => video.requestPointerLock && video.requestPointerLock();
  {
    const sm = $('#r-smart'), sv = $('#r-sens'), sl = $('#r-sens-v');
    if (sm) {
      sm.checked = (() => { try { return localStorage.getItem('sd_smart') !== '0'; } catch { return true; } })();
      sm.onchange = () => {
        try { localStorage.setItem('sd_smart', sm.checked ? '1' : '0'); } catch {}
        if (!sm.checked) smartMouse.off();
      };
    }
    // 真彩开关：要换编码方式，得重连一次
    // 色彩：标准 / 真彩两段单选（#r-c444 是“真彩”那一段）
    const c4 = $('#r-c444'), c4std = $('#r-c444-std'), c4tip = $('#r-c444-tip');
    if (c4) {
      c444UI();
      const hd = $('#r-hdr');
      const pick = () => {
        if (hd && hd.checked) return setHdr(true);
        // 从 HDR 换回标准 / 真彩：真彩没变的话由这里重连（变了的话 setC444 会重连）
        const hadHdr = hdrOn();
        if (hadHdr) { try { localStorage.setItem('sd_hdr', '0'); } catch {} tele('log', 'hdr.toggle', { on: false }); }
        const changed = setC444(c4.checked, true);
        if (hadHdr && !changed) { c444UI(); if (pc && sid && lastDev) reconnect('正在关闭 HDR…', undefined, 'manual'); }
      };
      c4.onchange = pick;
      c4std.onchange = pick;
      if (hd) hd.onchange = pick;
      // ⓘ：鼠标悬停就显示原因；手机上没有悬停，点一下开 / 关
      c4tip.onclick = (e) => { e.preventDefault(); c4tip.classList.toggle('show'); };
      c4tip.onkeydown = (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); c4tip.classList.toggle('show'); } };
      new MutationObserver(() => { if ($('#r-set-pop').hidden) c4tip.classList.remove('show'); }).observe($('#r-set-pop'), { attributes: true, attributeFilter: ['hidden'] });
    }
    if (sv) {
      const show = () => { if (sl) sl.textContent = lockSens.toFixed(2) + '×'; };
      sv.value = String(lockSens); show();
      sv.oninput = () => { lockSens = Math.min(5, Math.max(0.1, parseFloat(sv.value) || 1)); show(); };
      sv.onchange = () => { try { localStorage.setItem('sd_rsens', String(lockSens)); } catch {} };
    }
  }
  document.addEventListener('pointerlockchange', () => {
    $('#r-lock').classList.toggle('on', locked());
    video.classList.toggle('nocursor', locked());
  });
  $('#r-full').onclick = async () => {
    // Mac 客户端：全屏交给本机程序（见下面的 fsNative）
    if (NFS) return fsNative(!nativeFs);
    if (document.fullscreenElement) return document.exitFullscreen();
    try {
      await $('#v-remote').requestFullscreen();
      if (navigator.keyboard && navigator.keyboard.lock) navigator.keyboard.lock().catch(() => {}); // 全屏时接管 Esc / Win 等系统键
    } catch { toast('当前浏览器不支持全屏'); }
  };
  // ---------- 剪贴板 ----------
  // 网页自己读写不了系统剪贴板（只有 https 的页面才被允许，而且每次都要用户点头）。
  // 在 SuperDesk 自己的窗口里，读写交给本机程序：新版客户端提供 clipBase（fetch 访问，文字、图片、文件都能读写，见 clipnative.rs）；
  // 老版客户端只有 sdapp://clip-get / clip-set#内容 两个跳转（只有文字）。普通浏览器里退回老办法（能用系统接口就用，不能就弹输入框）。
  // 新版被控端开一条 clip 数据通道（文字、图片、文件清单，见 clipsync.rs）；老被控端只认键鼠通道上的 clip / getclip（只有文字）
  const clip = (() => {
    const NATIVE = !!(EMBED && EMBED.clip);
    const BASE = (EMBED && EMBED.clipBase) || '';
    const MAXIMG = 20 * 1024 * 1024, CHUNK = 64 * 1024 - 4;
    const hist = [];                      // 最近传过的：{ kind: text|image|files, s, url, w, h, size, files, sep, dir: 'up' | 'down', key }
    const list = $('#r-clip-list');
    let ch = null;                        // clip 数据通道（新版被控端才有）
    let hello = null;                     // 被控端打的招呼：{ drop, sep }
    let auto = localStorage.getItem('sd_clipauto') !== '0';
    let rFiles = null;                    // 远端剪贴板里的文件清单 { list, sep }
    let lFiles = null;                    // 本机剪贴板里的文件（只有客户端窗口里拿得到）
    let lastSeq, lastKey = '', pushedKey = '', checking = null, pushing = null, pollTimer = 0, incoming = null, sendId = 0;
    // 连上之前本机剪贴板里就有的内容不自动发过去（容易把不想给对方的东西带过去），只同步连上之后新复制的。
    // 第一次连上时先记下当时的内容当底，之后剪贴板变了才发；断线重连不重新记底（断开期间复制的，连回来照样补发）。
    // 想发连上之前复制的，点剪贴板面板里的“本机剪贴板 → 远端”
    let base = true;
    const acks = new Map();
    const canWrite = () => !VIEW;
    const open = () => ch && ch.readyState === 'open';
    const nat = (p, o) => fetch(BASE + p, o);
    const natJson = async (p, o) => (await nat(p, o)).json();
    const chSend = (o) => open() && canWrite() && ch.send(JSON.stringify(o));
    const stamp = () => { const d = new Date(), z = (n, w = 2) => String(n).padStart(w, '0'); return `${d.getFullYear()}${z(d.getMonth() + 1)}${z(d.getDate())}-${z(d.getHours())}${z(d.getMinutes())}${z(d.getSeconds())}-${z(d.getMilliseconds(), 3)}`; };
    const filesKey = (f) => 'f:' + f.map((x) => x.path + ':' + x.size).join('|');
    const imgKey = (size, w, h) => `i:${size}:${w}x${h}`;
    const names = (f) => f.slice(0, 4).map((x) => x.name).join('、') + (f.length > 4 ? ' 等' : '');
    // 提示里给内容开个头，认得出是哪一段
    const brief = (s) => { const t = String(s).replace(/\s+/g, ' ').trim(); return '「' + (t.length > 20 ? t.slice(0, 20) + '…' : t) + '」'; };
    const devName = () => ($('#r-name') && $('#r-name').textContent.trim()) || '远端';
    // 本机复制了文件：总大小在这以内、又只开着一个远控窗口，就直接传过去；再大就先问一声
    const AUTO_FILES = 200 * 1024 * 1024;
    const totalSize = (f) => f.reduce((a, x) => a + (x.size || 0), 0);
    let wins = 1, front = true;           // 客户端里开着几个远控窗口、自己是不是最近在前台的那个

    // ----- 写本机剪贴板 -----
    function copyLocal(s, okMsg, quiet) {
      if (BASE) return nat('/text', { method: 'POST', body: s }).then((r) => r.json()).then((r) => { if (!r.ok) throw new Error(r.msg); if (!quiet) toast(okMsg); }).catch((e) => toast('写本机剪贴板失败：' + e.message));
      if (NATIVE && s.length < 200000) { location.href = 'sdapp://clip-set#' + encodeURIComponent(s); if (!quiet) toast(okMsg); }
      else if (navigator.clipboard && window.isSecureContext) navigator.clipboard.writeText(s).then(() => !quiet && toast(okMsg), () => !quiet && prompt('内容（请手动复制）：', s));
      else if (!quiet) prompt('内容（请手动复制）：', s);
    }
    async function imageLocal(blob, okMsg, quiet) {
      try {
        if (BASE) { const r = await natJson('/image', { method: 'POST', headers: { 'Content-Type': 'application/octet-stream' }, body: await blob.arrayBuffer() });  // macOS 的 WebView 经自定义协议发 Blob 会丢数据，改发 ArrayBuffer
 if (!r.ok) throw new Error(r.msg); }
        else if (navigator.clipboard && navigator.clipboard.write && window.ClipboardItem && window.isSecureContext) await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })]);
        else throw new Error('浏览器不允许网页写入图片，可以在剪贴板列表里右键图片另存');
        if (!quiet) toast(okMsg);
      } catch (e) { if (!quiet || BASE) toast('图片没能放进本机剪贴板：' + e.message, 4000); }
    }

    // ----- 最近列表 -----
    function remember(h) {
      const i = hist.findIndex((x) => x.key === h.key);
      if (i >= 0) { const [old] = hist.splice(i, 1); if (old.url && old.url !== h.url) URL.revokeObjectURL(old.url); }
      hist.unshift(h);
      while (hist.length > 15) { const old = hist.pop(); if (old.url) URL.revokeObjectURL(old.url); }
      render();
    }
    function render() {
      list.textContent = '';
      if (!hist.length) { const e = document.createElement('div'); e.className = 'clip-empty'; e.textContent = '还没有传过内容'; list.append(e); }
      for (const h of hist) {
        const it = document.createElement('div');
        it.className = 'clip-it';
        const d = document.createElement('span'); d.className = 'dir'; d.textContent = h.dir === 'up' ? '发出' : '取回';
        const t = document.createElement('span'); t.className = 'txt';
        it.append(d);
        if (h.kind === 'image') {
          const im = document.createElement('img'); im.className = 'th'; im.src = h.url; im.alt = '';
          it.append(im);
          t.textContent = `图片 ${h.w}×${h.h}`;
          it.title = `图片 ${h.w}×${h.h}，${(h.size / 1024).toFixed(0)} KB\n\n点一下：再发到远端，同时放进本机剪贴板`;
          it.onclick = () => { sendImage(h.blob, h.w, h.h); imageLocal(h.blob, '已放进两边的剪贴板'); $('#r-clip-pop').hidden = true; };
        } else if (h.kind === 'files') {
          t.textContent = `${h.files.length} 个文件：${names(h.files)}`;
          it.title = h.files.map((x) => x.name).join('\n') + (h.dir === 'down' ? '\n\n点一下：取回到本机并放进本机剪贴板' : '\n\n点一下：再传一次到远端剪贴板');
          it.onclick = () => { if (h.dir === 'down') pullFiles(h.files, h.sep); else pushFiles(true); };
        } else {
          t.textContent = h.s.replace(/\s+/g, ' ').slice(0, 80);
          it.title = h.s.slice(0, 600) + '\n\n点一下：再发到远端，同时放进本机剪贴板';
          it.onclick = () => { sendText(h.s); copyLocal(h.s, '已放进两边的剪贴板'); $('#r-clip-pop').hidden = true; };
        }
        it.append(t);
        list.append(it);
      }
    }
    // 两边剪贴板里的文件：只显示清单，点了才传
    function renderFiles() {
      const box = $('#r-clip-files');
      box.textContent = '';
      const add = (title, f, btn, fn) => {
        const e = document.createElement('div'); e.className = 'clip-fl';
        const a = document.createElement('div'); a.textContent = title;
        const n = document.createElement('div'); n.className = 'nm'; n.textContent = names(f); n.title = f.map((x) => x.name).join('\n');
        e.append(a, n);
        if (btn) { const b = document.createElement('button'); b.textContent = btn; b.onclick = fn; e.append(b); }
        else { const m = document.createElement('div'); m.className = 'nm'; m.textContent = '在 SuperDesk 客户端里可以直接粘贴文件'; e.append(m); }
        box.append(e);
      };
      if (rFiles && rFiles.list.length) add(`远端剪贴板里有 ${rFiles.list.length} 个文件`, rFiles.list, BASE && canWrite() ? '粘贴到本机（下载目录）' : '', () => pullFiles(rFiles.list, rFiles.sep));
      if (lFiles && lFiles.length && open() && hello && canWrite()) add(`本机剪贴板里有 ${lFiles.length} 个文件`, lFiles, pushedKey === filesKey(lFiles) ? '再传一次到远端剪贴板' : '传到远端剪贴板', () => pushFiles(true));
      box.hidden = !box.childElementCount;
    }

    // ----- 发给远端 -----
    function sendText(s) {
      if (open()) chSend({ t: 'text', s }); else send({ t: 'clip', s });
    }
    async function sendImage(blob, w, h) {
      if (!open()) return toast('远端的版本还不支持同步图片');
      if (blob.size > MAXIMG) return toast('图片超过 20 MB，没有发送');
      const buf = new Uint8Array(await blob.arrayBuffer());
      const id = ++sendId;
      chSend({ t: 'img', id, size: buf.length, w, h });
      ch.bufferedAmountLowThreshold = 1 << 20;
      for (let o = 0; o < buf.length; o += CHUNK) {
        if (!open()) return;
        while (ch.bufferedAmount > 4 << 20) await new Promise((r) => ch.addEventListener('bufferedamountlow', r, { once: true }));
        const part = buf.subarray(o, o + CHUNK), f = new Uint8Array(4 + part.length);
        new DataView(f.buffer).setUint32(0, id);
        f.set(part, 4);
        ch.send(f);
      }
    }
    const imgSize = async (blob) => { try { const b = await createImageBitmap(blob); const r = [b.width, b.height]; b.close(); return r; } catch { return [0, 0]; } };
    async function upImage(blob, w, h, manual) {
      if (!w) [w, h] = await imgSize(blob);
      lastKey = imgKey(blob.size, w, h);
      await sendImage(blob, w, h);
      remember({ kind: 'image', blob, url: URL.createObjectURL(blob), w, h, size: blob.size, dir: 'up', key: 'u' + lastKey });
      if (manual) toast('图片已发送，在远端粘贴即可');
    }
    function upText(s, manual) {
      if (!s) return manual && toast('本机剪贴板里没有文字');
      lastKey = 't:' + s;
      sendText(s);
      remember({ kind: 'text', s, dir: 'up', key: 'ut:' + s });
      if (manual) toast('已发送，在远端粘贴即可');
    }

    // ----- 客户端窗口：盯着本机剪贴板（变更计数一变就读一次）-----
    function checkLocal(force) {
      if (!BASE || !open() || !canWrite()) return Promise.resolve();
      if (checking) return checking;
      checking = (async () => {
        const q = await natJson('/seq' + (document.hasFocus() ? '?f=1' : ''));
        // 老客户端不报窗口数：不知道开着几个窗口，文件不自动传（文字图片照旧）
        const known = q.wins != null;
        if (known) { wins = q.wins; front = !!q.front; }
        const seq = q.seq;
        if (!force && seq != null && seq === lastSeq) return;
        const r = await natJson('/read');
        lastSeq = r.seq;
        lFiles = r.kind === 'files' ? r.files : null;
        renderFiles();
        // 第一次连上：只记底，不发
        if (base && !force) {
          base = false;
          lastKey = r.kind === 'text' ? 't:' + r.text : r.kind === 'image' ? imgKey(r.img.size, r.img.w, r.img.h) : lastKey;
          if (r.kind === 'files') pushedKey = filesKey(r.files);
          tele('log', 'clip.base', { kind: r.kind });
          return;
        }
        base = false;
        // 自动发：开着“自动同步”、且只开着一个远控窗口（开着好几个时不知道该发给谁，只在最近用过的那个窗口里提示，点一下发过去）
        const direct = auto && wins <= 1;
        const ask = !force && !direct && (wins <= 1 || front);
        const to = wins > 1 ? '发到 ' + devName() : '发到远端';
        if (r.kind === 'files') {
          // 文件传输不等它传完（传大文件要好几分钟，等着会把这期间复制的文字图片都挡住）
          if (force) { pushFiles(true); return; }
          if (r.own || filesKey(r.files) === pushedKey) return;
          const big = totalSize(r.files) > AUTO_FILES;
          if (direct && !big && known) { pushFiles(false); return; }
          if (ask || direct) toast(`本机复制了 ${r.files.length} 个文件：${names(r.files)}`, 10000, { label: to, fn: () => pushFiles(true) });
          return;
        }
        // 自己从远端写进来的不往回发
        if (!force && r.own) return;
        if (r.kind === 'text') {
          if (!force && 't:' + r.text === lastKey) return;
          if (force || direct) { upText(r.text, force); if (!force) toast('已同步到远端剪贴板：' + brief(r.text)); }
          else if (ask) { const s = r.text; toast('本机复制了 ' + brief(s), 10000, { label: to, fn: () => upText(s, true) }); }
        } else if (r.kind === 'image') {
          if (!force && imgKey(r.img.size, r.img.w, r.img.h) === lastKey) return;
          if (!force && !direct) {
            if (ask) { const { w, h } = r.img; toast(`本机复制了一张图片（${w}×${h}）`, 10000, { label: to, fn: async () => upImage(new Blob([await (await nat('/image')).blob()], { type: 'image/png' }), w, h, true) }); }
            return;
          }
          const blob = await (await nat('/image')).blob();
          await upImage(new Blob([blob], { type: 'image/png' }), r.img.w, r.img.h, force);
          if (!force) toast(`已同步到远端剪贴板：图片 ${r.img.w}×${r.img.h}`);
        } else if (force) toast(r.msg || '本机剪贴板是空的');
      })().catch((e) => { if (force) toast('读本机剪贴板失败：' + e.message); }).finally(() => { checking = null; });
      return checking;
    }

    // ----- 文件：按需传 -----
    async function pullFiles(files, sep) {
      if (!BASE) return toast('在 SuperDesk 客户端里可以直接粘贴远端的文件');
      $('#r-clip-pop').hidden = true;
      stickyToast = `正在取回 ${files.length} 个文件…`;
      toast(stickyToast, 600000);
      try {
        const r = await natJson('/pull', { method: 'POST', body: JSON.stringify({ items: files, sep, stamp: stamp() }) });
        stickyToast = null;
        if (!r.ok) throw new Error(r.msg);
        toast(`已取回 ${r.n} 个文件（在 下载/SuperDesk 剪贴板 里），已放进本机剪贴板，可以直接粘贴` + (r.failed && r.failed.length ? `；${r.failed.length} 个没取成` : ''), 6000);
      } catch (e) { stickyToast = null; toast('文件没取回来：' + e.message, 6000); }
    }
    // 把本机剪贴板里的文件传到远端，再放进远端剪贴板。force 为假时同一批文件只传一次
    function pushFiles(force) {
      if (pushing) return pushing;
      if (!BASE || !open() || !hello || !lFiles || !lFiles.length) return Promise.resolve();
      const key = filesKey(lFiles);
      if (!force && key === pushedKey) return Promise.resolve();
      const files = lFiles;
      $('#r-clip-pop').hidden = true;
      pushing = (async () => {
        stickyToast = `正在把 ${files.length} 个文件传到远端…`;
        toast(stickyToast, 600000);
        const r = await natJson('/push', { method: 'POST', body: JSON.stringify({ drop: hello.drop, sep: hello.sep, stamp: stamp() }) });
        if (!r.ok) throw new Error(r.msg);
        const id = ++sendId;
        const ack = await new Promise((res) => { acks.set(id, res); chSend({ t: 'setfiles', id, dir: r.dir, names: r.names }); setTimeout(() => acks.delete(id) && res({ ok: false, msg: '远端没有回应' }), 15000); });
        stickyToast = null;
        if (!ack.ok) throw new Error(ack.msg);
        pushedKey = key;
        remember({ kind: 'files', files, dir: 'up', key: 'u' + key });
        renderFiles();
        toast(`${r.names.length} 个文件已放进远端剪贴板` + (r.failed && r.failed.length ? `（${r.failed.length} 个没传成）` : ''), 4000);
      })().catch((e) => { stickyToast = null; toast('文件没传过去：' + e.message, 6000); }).finally(() => { stickyToast = null; pushing = null; });
      return pushing;
    }

    // ----- 远端发来的 -----
    function fromRemoteText(s, isAuto) {
      if (!s) return toast('远端剪贴板里没有文字');
      lastKey = 't:' + s;
      remember({ kind: 'text', s, dir: 'down', key: 'dt:' + s });
      copyLocal(s, '已取回远端剪贴板', isAuto);
      if (isAuto) toast('远端复制了 ' + brief(s) + '，已放进本机剪贴板');
    }
    function fromRemoteImage(blob, w, h, isAuto) {
      lastKey = imgKey(blob.size, w, h);
      remember({ kind: 'image', blob, url: URL.createObjectURL(blob), w, h, size: blob.size, dir: 'down', key: 'd' + lastKey });
      imageLocal(blob, '已取回远端剪贴板里的图片', isAuto);
      if (isAuto) toast(`远端复制了一张图片（${w}×${h}），已放进本机剪贴板`);
    }
    function onChMsg(ev) {
      if (typeof ev.data !== 'string') {
        const b = new Uint8Array(ev.data);
        if (!incoming || b.length < 4 || new DataView(b.buffer, b.byteOffset).getUint32(0) !== incoming.id) return;
        incoming.parts.push(b.subarray(4));
        incoming.got += b.length - 4;
        if (incoming.got >= incoming.size) {
          const m = incoming; incoming = null;
          fromRemoteImage(new Blob(m.parts, { type: 'image/png' }), m.w, m.h, m.auto);
        }
        return;
      }
      let m; try { m = JSON.parse(ev.data); } catch { return; }
      if (m.t === 'hello') { hello = m; chSend({ t: 'cfg', auto }); renderFiles(); }
      else if (m.t === 'text') fromRemoteText(m.s, m.auto);
      else if (m.t === 'img') incoming = m.size > 0 && m.size <= MAXIMG ? { id: m.id, size: m.size, w: m.w, h: m.h, auto: m.auto, parts: [], got: 0 } : null;
      else if (m.t === 'files') {
        rFiles = { list: m.list || [], sep: m.sep };
        renderFiles();
        remember({ kind: 'files', files: rFiles.list, sep: m.sep, dir: 'down', key: 'd' + filesKey(rFiles.list) });
        if (!m.auto) { if (BASE && canWrite()) pullFiles(rFiles.list, m.sep); else toast(`远端剪贴板里有 ${rFiles.list.length} 个文件`); }
        // 远端复制了文件：文件可能很大，不自动下载，提示一下、点了再取
        else if (rFiles.list.length) { const { list, sep } = rFiles; toast(`远端复制了 ${list.length} 个文件：${names(list)}`, 10000, BASE && canWrite() ? { label: '取回到本机', fn: () => pullFiles(list, sep) } : undefined); }
      }
      else if (m.t === 'empty') { if (!m.auto) toast('远端剪贴板里是空的'); }
      else if (m.t === 'err') toast(m.msg, 5000);
      else if (m.t === 'ack') { const f = acks.get(m.id); if (f) { acks.delete(m.id); f(m); } }
      // 远端剪贴板换成了别的内容：之前那份文件清单作废
      if ((m.t === 'text' || m.t === 'img') && rFiles) { rFiles = null; renderFiles(); }
    }
    function attach(c) {
      ch = c; hello = null; rFiles = null; incoming = null;
      c.binaryType = 'arraybuffer';
      c.onmessage = onChMsg;
      c.onopen = () => {
        $('#r-clip-auto-row').hidden = false; clearInterval(pollTimer);
        if (BASE) { checkLocal(); pollTimer = setInterval(() => checkLocal(), 1000); }
        else if (base) browserBase();
      };
      c.onclose = () => { if (ch === c) { ch = null; clearInterval(pollTimer); renderFiles(); } };
    }

    // 老被控端（键鼠通道上的 clip）发来的文字
    function fromRemote(s) { fromRemoteText(s, false); }
    // 本机程序（老版客户端的 sdapp://clip-get）读完剪贴板后回调到这里
    window.__sdNative = (what, data) => { if (what === 'clip') upText(typeof data === 'string' ? data : '', true); };
    $('#r-paste').onclick = async () => {
      if (BASE && open()) return checkLocal(true);
      if (NATIVE && !BASE) { location.href = 'sdapp://clip-get'; return; }
      if (BASE) { try { const r = await natJson('/read'); if (r.kind === 'text') return upText(r.text, true); return toast(r.kind === 'empty' ? '本机剪贴板是空的' : '远端的版本还不支持同步图片和文件'); } catch (e) { return toast('读本机剪贴板失败：' + e.message); } }
      // 普通浏览器：能读图片就读图片
      if (open() && navigator.clipboard && navigator.clipboard.read) {
        try {
          for (const item of await navigator.clipboard.read()) {
            const type = item.types.find((t) => t.startsWith('image/'));
            if (type) { let blob = await item.getType(type); if (type !== 'image/png') blob = await toPng(blob); return upImage(blob, 0, 0, true); }
          }
        } catch {}
      }
      let s = null;
      try { s = await navigator.clipboard.readText(); } catch { s = prompt('输入要发送到远端剪贴板的文字：'); }
      upText(s, true);
    };
    // 浏览器读到的图片不一定是 PNG：画到画布上再导出
    async function toPng(blob) {
      const b = await createImageBitmap(blob), c = document.createElement('canvas');
      c.width = b.width; c.height = b.height; c.getContext('2d').drawImage(b, 0, 0); b.close();
      return new Promise((r) => c.toBlob(r, 'image/png'));
    }
    $('#r-copy').onclick = () => { if (open()) chSend({ t: 'get' }); else send({ t: 'getclip' }); };
    $('#r-clip-auto').checked = auto;
    $('#r-clip-auto').onchange = (e) => { auto = e.target.checked; localStorage.setItem('sd_clipauto', auto ? '1' : '0'); chSend({ t: 'cfg', auto }); if (auto) { lastSeq = undefined; checkLocal(); } };
    // 普通浏览器读本机剪贴板现在的内容：{ key, blob, w, h } 或 { key, s }；没允许读、读不到时返回 null
    async function browserRead() {
      if (!navigator.clipboard || !navigator.permissions) return null;
      try {
        if ((await navigator.permissions.query({ name: 'clipboard-read' })).state !== 'granted') return null;
        for (const item of await navigator.clipboard.read()) {
          const type = item.types.find((t) => t.startsWith('image/'));
          if (type) { let blob = await item.getType(type); if (type !== 'image/png') blob = await toPng(blob); const [w, h] = await imgSize(blob); return { key: imgKey(blob.size, w, h), blob, w, h }; }
        }
        const s = await navigator.clipboard.readText();
        return { key: s ? 't:' + s : '', s };
      } catch { return null; }
    }
    // 普通浏览器第一次连上：读得到就把当时的内容记成底（读不到——没允许读——的话，切回页面时的同步本来也不会发生）
    async function browserBase() {
      const r = await browserRead();
      if (!r || !base) return;
      base = false;
      if (r.key) lastKey = r.key;
      tele('log', 'clip.base', { kind: r.blob ? 'image' : 'text' });
    }
    // 普通浏览器：切回这个页面时，如果已经允许读剪贴板，就把本机新复制的文字 / 图片同步过去
    window.addEventListener('focus', async () => {
      if (BASE) return checkLocal();
      if (!auto || !open() || !canWrite() || !navigator.clipboard || !navigator.permissions) return;
      // 连上时没记成底（页面当时不在前台，读不了）：这一次只记底
      if (base) return browserBase();
      try {
        if ((await navigator.permissions.query({ name: 'clipboard-read' })).state !== 'granted') return;
        for (const item of await navigator.clipboard.read()) {
          const type = item.types.find((t) => t.startsWith('image/'));
          if (type) { let blob = await item.getType(type); if (type !== 'image/png') blob = await toPng(blob); const [w, h] = await imgSize(blob); if (imgKey(blob.size, w, h) !== lastKey) { await upImage(blob, w, h, false); toast(`已同步到远端剪贴板：图片 ${w}×${h}`); } return; }
        }
        const s = await navigator.clipboard.readText();
        if (s && 't:' + s !== lastKey) { upText(s, false); toast('已同步到远端剪贴板：' + brief(s)); }
      } catch {}
    });
    // 在远控画面里按粘贴快捷键：本机剪贴板里有还没传过去的文件就先传、再粘贴；文字图片先追平一次，免得刚复制的还没同步过去
    function beforePaste() {
      if (!BASE || !open() || !canWrite()) return null;
      if (lFiles && lFiles.length && filesKey(lFiles) !== pushedKey) return pushFiles(false);
      if (auto) return Promise.race([checkLocal(), new Promise((r) => setTimeout(r, 1500))]);
      return null;
    }
    $('#r-clip').onclick = (e) => { e.stopPropagation(); $('#r-pop').hidden = true; $('#r-set-pop').hidden = true; $('#r-clip-pop').hidden = !$('#r-clip-pop').hidden; };
    $('#r-clip-pop').onclick = (e) => e.stopPropagation();
    document.addEventListener('click', () => { $('#r-clip-pop').hidden = true; });
    return { fromRemote, attach, beforePaste };
  })();
  // ---------- 常用软件：远端可启动的应用（被控端扫开始菜单 / 应用程序文件夹），最近用过的排前面 ----------
  const apps = (() => {
    let list = null, buf = [], forSid = null;
    const grid = $('#r-apps-grid'), q = $('#r-apps-q');
    const recentKey = () => 'sd_apps_recent_' + ((lastDev && lastDev.id) || '');
    const recent = () => { try { return JSON.parse(localStorage.getItem(recentKey()) || '{}'); } catch { return {}; } };
    const empty = (t) => { const d = document.createElement('div'); d.className = 'clip-empty'; d.textContent = t; grid.replaceChildren(d); };
    function render() {
      if (!list) return;
      const k = q.value.trim().toLowerCase(), r = recent();
      const hit = list.filter((a) => !k || a.name.toLowerCase().includes(k));
      if (!hit.length) return empty(list.length ? '没有匹配的应用' : '远端没有找到可启动的应用');
      const used = hit.filter((a) => r[a.id]).sort((a, b) => r[b.id] - r[a.id]).slice(0, 8);
      const rest = k ? hit.filter((a) => !used.includes(a)) : hit.filter((a) => !used.includes(a));
      const item = (a) => {
        const it = document.createElement('div'); it.className = 'app'; it.title = a.name;
        let ic; if (a.icon) { ic = document.createElement('img'); ic.src = 'data:image/png;base64,' + a.icon; ic.alt = ''; } else { ic = document.createElement('i'); ic.className = 'noico'; }
        const t = document.createElement('span'); t.textContent = a.name;
        it.append(ic, t);
        it.onclick = () => { send({ t: 'launch', id: a.id }); toast('正在远端打开“' + a.name + '”…'); $('#r-apps-pop').hidden = true; };
        return it;
      };
      const cap = (t) => { const c = document.createElement('div'); c.className = 'cap'; c.textContent = t; return c; };
      const out = [];
      if (used.length) out.push(cap('最近用过'), ...used.map(item), cap('全部'));
      out.push(...rest.map(item));
      grid.replaceChildren(...out);
    }
    function load(refresh) {
      list = null; buf = []; forSid = sid;
      empty(refresh ? '正在重新扫描远端的应用…' : '正在读取远端的应用…');
      send({ t: 'apps', refresh: !!refresh });
    }
    function on(m) {
      if (m.t === 'launched') {
        if (m.ok) { const r = recent(); r[m.id] = Date.now(); localStorage.setItem(recentKey(), JSON.stringify(r)); toast('已在远端打开“' + m.name + '”'); render(); }
        else toast('打开失败：' + (m.err || '未知原因'), 5000);
        return;
      }
      buf.push(...(m.list || []));
      if (m.err) return empty('读取失败：' + m.err);
      if (m.last) { list = buf; buf = []; render(); }
    }
    $('#r-apps').onclick = (e) => {
      e.stopPropagation(); $('#r-pop').hidden = true; $('#r-set-pop').hidden = true; $('#r-clip-pop').hidden = true;
      const pop = $('#r-apps-pop'); pop.hidden = !pop.hidden;
      if (pop.hidden) return;
      if (!list || forSid !== sid) load(false); else render();
      q.focus();
    };
    $('#r-apps-pop').onclick = (e) => e.stopPropagation();
    // 搜索框里的按键别当成远控键盘发出去
    q.onkeydown = (e) => { e.stopPropagation(); if (e.key === 'Escape') $('#r-apps-pop').hidden = true; if (e.key === 'Enter') { const f = grid.querySelector('.app'); if (f) f.click(); } };
    q.onkeyup = (e) => e.stopPropagation();
    q.oninput = render;
    $('#r-apps-refresh').onclick = () => load(true);
    $('#r-apps').hidden = VIEW;   // 观看模式不能操作远端
    document.addEventListener('click', () => { $('#r-apps-pop').hidden = true; });
    return { on };
  })();
  let hudOn = localStorage.getItem('sd_hud') !== '0';
  const hudTip = { on: false };   // 帧率说明（感叹号）是不是开着
  $('#r-hud').classList.toggle('on', hudOn);
  // 点图标展开 / 收起详情；点别处收起（见上面“点别处就收起”）。不再悬停弹出，也不再记“钉住”
  $('#hud-ico').onclick = () => { const on = !$('#hudw').classList.contains('open'); if (on) closePops(); hudOpen(on); };
  // 帧率后面的感叹号：鼠标悬停显示说明，触屏点一下开 / 关。面板每秒重画，所以事件挂在面板上、状态记在 hudTip 里
  {
    const hud = $('#hud');
    let touchAt = 0;
    const set = (on) => {
      if (hudTip.on === on) return;
      hudTip.on = on;
      const row = hud.querySelector('.has-tip');
      if (row) row.classList.toggle('show', on);
      if (on) uiLog('ui.hud-tip', { k: 'fps' });
    };
    hud.addEventListener('mouseover', (e) => { if (Date.now() - touchAt > 1000) set(!!e.target.closest('.hud-i')); });
    hud.addEventListener('mouseleave', () => { if (Date.now() - touchAt > 1000) set(false); });
    hud.addEventListener('pointerdown', (e) => {
      if (e.pointerType === 'mouse') return;
      touchAt = Date.now();
      set(e.target.closest('.hud-i') ? !hudTip.on : false);
    });
  }
  $('#r-hud').onclick = () => { hudOn = !hudOn; localStorage.setItem('sd_hud', hudOn ? '1' : '0'); $('#r-hud').classList.toggle('on', hudOn); $('#hud').hidden = !hudOn; };
  // 手动开关：固定走中继 / 恢复自动
  $('#r-relay').onclick = () => {
    if (!lastDev) return;
    const on = !forceRelay;
    if (on) localStorage.setItem(relayKey(lastDev.id), String(Date.now())); else localStorage.removeItem(relayKey(lastDev.id));
    // 手动选的以手动为准：不再拿自动切换的那套去评估、也不挡着以后的自动切换
    localStorage.removeItem('sd_relaywhy_' + lastDev.id);
    localStorage.removeItem(relayBadKey(lastDev.id));
    reconnect(on ? '正在改走服务器中继…' : '正在改回自动选择通路…');
  };
  $('#r-close').onclick = () => {
    // 在等后台断开后的自动恢复：点断开 = 放弃恢复，回设备列表
    if (resume && !sid && !pc) {
      resume = null;
      setMsg('');
      if (EMBED) return embedMsg('已断开', true);
      if (LAUNCH) return leave();
      show('home');
      return;
    }
    close();
  };
  // 报告问题：把最近的运行记录（环形缓冲 + 当前状态）作为一次事故上报到自己的服务器。
  // 自己画一个小输入框：客户端的远控窗口里弹不出浏览器的 prompt
  $('#r-report').onclick = () => {
    if ($('#rp-box')) return;
    const box = document.createElement('div');
    box.id = 'rp-box';
    box.innerHTML = '<div class="rp-card"><b>报告问题</b><p>会把这次连接最近的运行记录上报到你自己的服务器（不含画面、按键和剪贴板内容）。可以简单说一下遇到了什么，也可以留空。</p>' +
      '<textarea maxlength="500" placeholder="比如：键盘弹不出来 / 画面卡住不动"></textarea><div class="rp-act"><button type="button" data-a="no">取消</button><button type="button" class="primary" data-a="ok">上报</button></div></div>';
    const ta = box.querySelector('textarea');
    const done = () => box.remove();
    // 输入框里的按键、点击别当成远控操作发出去
    for (const ev of ['keydown', 'keyup', 'mousedown', 'wheel', 'contextmenu', 'pointerdown', 'touchstart', 'click']) box.addEventListener(ev, (e) => e.stopPropagation());
    ta.addEventListener('keydown', (e) => { if (e.key === 'Escape') done(); });
    box.querySelector('[data-a="no"]').onclick = done;
    box.querySelector('[data-a="ok"]').onclick = () => {
      const id = tele('report', ta.value.trim());
      done();
      toast(id ? '已上报，编号 ' + String(id).slice(-6) : window.SDT ? '没有上报：刚刚报过一次（10 秒内只报一次），或者这里关闭了诊断上报' : '没有上报：诊断模块没有加载', 5000);
    };
    $('#v-remote').append(box);
    try { ta.focus(); } catch {}
  };

  // ---------- 顶部标题栏 ----------
  // 工具栏、连接状态、文件传输入口都排在窗口最上面一条里。在 SuperDesk 自己的窗口里（macOS）这一条就是窗口的标题栏：
  // 空白处可以拖动窗口、双击放大；这些动作和“打开文件传输窗口”网页自己做不了，
  // 通过跳转到 sdapp:// 开头的地址交给本机程序（它会拦下这次跳转，页面不会真的离开）
  // “更多”：点开 / 点别处收起；里面的按钮点完也收起
  $('#r-more').onclick = (e) => { e.stopPropagation(); $('#r-clip-pop').hidden = true; $('#r-set-pop').hidden = true; $('#r-pop').hidden = !$('#r-pop').hidden; };
  document.addEventListener('click', () => { $('#r-pop').hidden = true; });
  const TB = (EMBED && EMBED.tb) || '';
  // 交给本机程序做的事：跳转到 sdapp://动作（ui.rs 拦下）。连着跳两次前一次会被顶掉，所以排队、隔 60 毫秒一个
  const nq = [];
  let nqT = 0;
  const nPump = () => { const a = nq.shift(); if (!a) { nqT = 0; return; } location.href = 'sdapp://' + a; nqT = setTimeout(nPump, 60); };
  const native = (act) => { if (!TB) return; nq.push(act); if (!nqT) nPump(); };
  document.documentElement.classList.toggle('tb-mac', TB === 'mac');
  $('#r-ft').hidden = !TB;
  $('#r-ft').onclick = () => native('files');
  // 远程终端：SuperDesk 自己的窗口里开独立的终端窗口，普通浏览器里在页面下方开终端面板
  $('#r-term').hidden = VIEW && !TB;
  $('#r-term').onclick = () => { $('#r-pop').hidden = true; if (TB) native('term'); else termPanel.toggle(); };
  if (TB) $('#r-close').hidden = true;   // 关窗口就是断开，不用另一个按钮
  bar.addEventListener('mousedown', (e) => { if (TB === 'mac' && e.button === 0 && (e.target === bar || e.target.classList.contains('tb-drag') || e.target.id === 'r-name')) native('drag'); });
  bar.addEventListener('dblclick', (e) => { if (TB === 'mac' && (e.target === bar || e.target.classList.contains('tb-drag') || e.target.id === 'r-name')) native('zoom'); });
  // 全屏时标题栏收起，鼠标移到屏幕最上沿再滑出来；离开后收回。
  // 游戏模式全屏时锁定顶部：鼠标碰到最上沿不弹标题栏，中间的小把手也藏起来
  // （LoL 这类游戏要把鼠标推到屏幕边上移视角，一推就弹标题栏、点到小把手很烦）。锁着时按 Ctrl+Alt+Shift 呼出 / 收起标题栏；
  // 切回办公模式就解锁。
  // Mac 客户端（EMBED.nfs）：全屏由本机程序做“简易全屏”（不另开桌面空间），锁着时连系统菜单栏和程序坞也不让它从边上滑出来（ui.rs 的 fs-*）
  const NFS = !!TB && !!(EMBED && EMBED.nfs);
  let nativeFs = false, fsWas = false;
  const isFs = () => !!document.fullscreenElement || nativeFs;
  const fsLocked = () => isFs() && $('#r-mode').value === 'game';
  const fsTip = () => toast('游戏模式：鼠标到屏幕最上沿不会弹出标题栏，按 Ctrl+Alt+Shift 呼出', 4500);
  function fsApply() {
    const on = isFs(), lock = fsLocked(), entered = on && !fsWas;
    fsWas = on;
    document.documentElement.classList.toggle('fs', on);
    document.documentElement.classList.toggle('fs-lock', lock);
    if (entered || !on) bar.classList.toggle('hide', on);
    if (entered && lock) fsTip();
  }
  function fsNative(on) {
    nativeFs = on;
    // 一次跳转把“开 / 关”和“锁不锁”一起带过去（连着跳两次，前一次会被后一次顶掉）
    native(on ? (fsLocked() ? 'fs-on-lock' : 'fs-on') : 'fs-off');
    tele('log', 'ui.fs', { native: true, on, lock: fsLocked() });
    fsApply();
  }
  window.__sdFsExit = () => { if (nativeFs) fsNative(false); };
  // 全屏中切换办公 / 游戏：跟着锁 / 解锁，同步给本机程序（菜单栏藏不藏）
  $('#r-mode').addEventListener('change', () => {
    fsApply();
    if (!isFs()) return;
    if (nativeFs) native(fsLocked() ? 'fs-lock' : 'fs-unlock');
    if (fsLocked()) { bar.classList.add('hide'); fsTip(); }
  });
  document.addEventListener('fullscreenchange', fsApply);
  document.addEventListener('mousemove', (e) => {
    if (!isFs() || locked()) return;
    if (e.clientY <= 2) { if (!fsLocked()) bar.classList.remove('hide'); }
    else if (e.clientY > 90 && !bar.matches(':hover')) bar.classList.add('hide');
  });
  // Windows 客户端的游戏模式（EMBED.gk）：远控窗口在前台时，本机程序接管 Win、Alt、F10、Alt+Tab、Alt+F4、Ctrl+Esc 这些
  // 会被本机系统抢走的键（gamekeys.rs），拦下来交给这里的 __sdKey，当普通按键发给远端。办公模式交还本机
  const GK = !!(EMBED && EMBED.gk);
  let gkOn = false, synAlt = false, realCtrl = false, realShift = false;
  window.__sdGkSync = (want) => {
    const on = GK && want !== false && $('#r-mode').value === 'game';
    if (on === gkOn) return;
    gkOn = on;
    native(on ? 'keys-1' : 'keys-0');
  };
  window.__sdKey = (code, down) => {
    if (code === 'AltLeft' || code === 'AltRight') synAlt = down;
    const key = { AltLeft: 'Alt', AltRight: 'Alt', MetaLeft: 'Meta', MetaRight: 'Meta', Space: ' ' }[code] || code;
    window.dispatchEvent(new KeyboardEvent(down ? 'keydown' : 'keyup', { code, key, altKey: synAlt, ctrlKey: realCtrl, shiftKey: realShift, cancelable: true }));
  };
  // 换模式时 ⌘ / Ctrl 的互换可能跟着变：先把按着的键都松开，免得远端卡住一个修饰键
  $('#r-mode').addEventListener('change', () => { releaseAll(); window.__sdGkSync(); if ($('#r-mode').value !== 'game') smartMouse.off(); });
  // Ctrl+Alt+Shift 三个一起按下：呼出 / 收起标题栏（锁着时唯一的呼出办法；按键照常发给远端，单按这三个修饰键没有作用）。
  // 游戏模式下 Alt 被本机程序接管、页面收到的是转过来的（synAlt），所以 Alt 按没按另记
  window.addEventListener('keydown', (e) => {
    if (e.isTrusted) { realCtrl = e.ctrlKey; realShift = e.shiftKey; }
    if (!isFs() || e.repeat || !(e.ctrlKey && (e.altKey || synAlt) && e.shiftKey) || !['Control', 'Alt', 'Shift'].includes(e.key)) return;
    bar.classList.toggle('hide');
  }, true);
  window.addEventListener('keyup', (e) => { if (e.isTrusted) { realCtrl = e.ctrlKey; realShift = e.shiftKey; } }, true);

  // 给 annotate.js（隐私屏、画笔）用
  window.sdRemote = { send: (o) => send(o), video, stage, toast, viewOnly: () => PREVIEW || VIEW || noCtl };
  // 用属性描述符复制：Object.assign 会把 get sid() 之类当场求值成定值
  Object.defineProperties(SD, Object.getOwnPropertyDescriptors({ send, norm, flush, video, stage, bar, cursor: remoteCursor, releaseAll, get sid() { return sid; }, get open() { return !!dc && dc.readyState === 'open'; }, get dev() { return lastDev; }, get swap() { return swapMeta; } }));
  function cancelResume() { resume = null; }
  return { request, begin, onSignal, close, peerEnded, tryResume, onVisible, cancelResume, get pc() { return pc; }, get sid() { return sid; }, get dev() { return lastDev; } };
})();

// ================= 远程终端面板（网页控制端） =================
// 用远控会话里的 term 数据通道，协议见被控端 native/src/term.rs：文本 JSON 做控制，二进制帧 = 4 字节终端编号 + 数据
const termPanel = (() => {
  const panel = $('#term-panel'), body = $('#tp-body');
  let ch = null, shells = [], seq = 1, cur = 0, fontSize = 14;
  const tabs = new Map();
  const enc = new TextEncoder();
  try { fontSize = Math.min(28, Math.max(9, parseInt(localStorage.getItem('sd_term_fs'), 10) || 14)); } catch {}
  const say = (o) => ch && ch.readyState === 'open' && ch.send(JSON.stringify(o));
  function attach(c) {
    ch = c; ch.binaryType = 'arraybuffer'; shells = [];
    ch.onopen = () => say({ t: 'hello' });
    ch.onmessage = (ev) => {
      if (typeof ev.data !== 'string') {
        const u = new Uint8Array(ev.data); if (u.length < 4) return;
        const t = tabs.get(new DataView(ev.data).getUint32(0)); if (t) t.term.write(u.subarray(4));
        return;
      }
      const m = JSON.parse(ev.data);
      if (m.t === 'hello') {
        shells = m.shells || [];
        $('#tp-shell').replaceChildren(...shells.map((s) => new Option(s.name, s.id)));
        if (!panel.hidden && !tabs.size) add();
        return;
      }
      const t = tabs.get(m.id); if (!t) return;
      if (m.t === 'pending') t.term.write('\x1b[33m正在等待对方电脑前的人同意打开终端（最长一分钟）…\x1b[0m\r\n');
      else if (m.t === 'opened') {
        t.state = 'open'; t.dot.className = ''; t.name.textContent = m.title || t.name.textContent; t.term.reset(); t.cols = 0; refit(t);
        if (m.note) { const n = document.createElement('div'); n.className = 'tpn'; n.textContent = m.note; n.onclick = () => n.remove(); t.pane.append(n); }
      } else if (m.t === 'error') dead(t, m.message || '打开失败');
      else if (m.t === 'exit') dead(t, '进程已退出，退出码 ' + m.code + '。按回车关闭这个标签页');
    };
    ch.onclose = () => { for (const t of tabs.values()) if (t.state !== 'dead') dead(t, '连接已断开'); };
  }
  function detach() {
    ch = null;
    for (const id of [...tabs.keys()]) drop(id);
    panel.hidden = true;
  }
  function dead(t, why) { t.state = 'dead'; t.dot.className = 'dead'; t.term.write('\r\n\x1b[90m[' + why + ']\x1b[0m\r\n'); }
  function refit(t) {
    if (panel.hidden || t.pane.hidden) return;
    try { t.fit.fit(); } catch {}
    if (t.state === 'open' && (t.term.cols !== t.cols || t.term.rows !== t.rows)) { t.cols = t.term.cols; t.rows = t.term.rows; say({ t: 'resize', id: t.id, cols: t.cols, rows: t.rows }); }
  }
  function add() {
    if (!ch || ch.readyState !== 'open' || !shells.length) return;
    const id = seq++, shell = $('#tp-shell').value || shells[0].id;
    const pane = document.createElement('div'); pane.className = 'tpp'; body.append(pane);
    const term = new Terminal({ fontFamily: 'ui-monospace, Menlo, Consolas, "Microsoft YaHei", monospace', fontSize, cursorBlink: true, scrollback: 10000, theme: { background: '#0f1115' } });
    const fit = new FitAddon.FitAddon(); term.loadAddon(fit); term.open(pane);
    const tab = document.createElement('span'); tab.className = 'tpt';
    const dot = document.createElement('i'); dot.className = 'wait';
    const name = document.createElement('span'); name.textContent = (shells.find((s) => s.id === shell) || shells[0]).name.replace(/（.*）/, '');
    const x = document.createElement('b'); x.textContent = '×'; x.title = '关闭';
    tab.append(dot, name, x); $('#tp-tabs').append(tab);
    const t = { id, term, fit, pane, tab, dot, name, state: 'opening', cols: 0, rows: 0 };
    tabs.set(id, t);
    tab.onclick = () => select(id);
    x.onclick = (e) => { e.stopPropagation(); close(id); };
    term.onData((d) => {
      if (t.state !== 'open' || !ch || ch.readyState !== 'open') return;
      const b = enc.encode(d), f = new Uint8Array(4 + b.length);
      new DataView(f.buffer).setUint32(0, id); f.set(b, 4); ch.send(f);
    });
    term.onResize(() => { if (t.state === 'open' && (term.cols !== t.cols || term.rows !== t.rows)) { t.cols = term.cols; t.rows = term.rows; say({ t: 'resize', id, cols: t.cols, rows: t.rows }); } });
    term.attachCustomKeyEventHandler((e) => { if (e.type === 'keydown' && t.state === 'dead' && e.key === 'Enter') { close(id); return false; } return true; });
    select(id);
    term.write('\x1b[90m正在打开…\x1b[0m\r\n');
    say({ t: 'open', id, cols: term.cols, rows: term.rows, shell });
  }
  function select(id) {
    cur = id;
    for (const t of tabs.values()) { t.pane.hidden = t.id !== id; t.tab.classList.toggle('on', t.id === id); }
    const t = tabs.get(id); if (t) { refit(t); t.term.focus(); }
  }
  function drop(id) { const t = tabs.get(id); if (!t) return; t.term.dispose(); t.pane.remove(); t.tab.remove(); tabs.delete(id); }
  function close(id) {
    const t = tabs.get(id); if (!t) return;
    if (t.state !== 'dead') say({ t: 'close', id });
    drop(id);
    const rest = [...tabs.keys()];
    if (rest.length) select(rest[rest.length - 1]); else panel.hidden = true;
  }
  function toggle() {
    if (!ch) return toast('对方的 SuperDesk 版本还不支持远程终端，请先升级被控端', 4000);
    panel.hidden = !panel.hidden;
    if (!panel.hidden) { if (!tabs.size) add(); else select(cur); }
  }
  function setFont(n) {
    fontSize = Math.min(28, Math.max(9, n));
    try { localStorage.setItem('sd_term_fs', String(fontSize)); } catch {}
    for (const t of tabs.values()) { t.term.options.fontSize = fontSize; refit(t); setTimeout(() => refit(t), 60); }
  }
  $('#tp-add').onclick = add;
  $('#tp-hide').onclick = () => { panel.hidden = true; };
  $('#tp-dec').onclick = () => setFont(fontSize - 1);
  $('#tp-inc').onclick = () => setFont(fontSize + 1);
  // 拖上沿调整面板高度
  $('#tp-grip').onpointerdown = (e) => {
    e.preventDefault();
    const box = panel.parentElement.getBoundingClientRect();
    const mv = (ev) => { panel.style.height = Math.min(box.height - 60, Math.max(160, box.bottom - ev.clientY)) + 'px'; };
    const up = () => { removeEventListener('pointermove', mv); removeEventListener('pointerup', up); const t = tabs.get(cur); if (t) refit(t); };
    addEventListener('pointermove', mv); addEventListener('pointerup', up);
  };
  new ResizeObserver(() => { const t = tabs.get(cur); if (t) refit(t); }).observe(body);
  // 鼠标在面板里时别把点击、滚轮当成远端的鼠标操作
  for (const ev of ['mousedown', 'wheel', 'contextmenu', 'pointerdown', 'touchstart']) panel.addEventListener(ev, (e) => e.stopPropagation());
  return { attach, detach, toggle };
})();

// ================= SSH =================
const sshStore = {
  get: () => { try { const v = JSON.parse(localStorage.getItem('sd_ssh') || '[]'); return Array.isArray(v) ? v : []; } catch { return []; } },
  set: (l) => { try { localStorage.setItem('sd_ssh', JSON.stringify(l)); } catch {} },
};
function renderSaved() {
  const list = sshStore.get();
  const box = $('#ssh-saved');
  box.textContent = '';
  $('#ssh-saved-empty').hidden = list.length > 0;
  list.forEach((h, i) => {
    const el = document.createElement('div');
    el.className = 'saved';
    el.innerHTML = '<span class="who"></span><button>填入</button><button class="danger">删</button>';
    el.querySelector('.who').textContent = `${h.user}@${h.host}${h.port !== 22 ? ':' + h.port : ''}`;
    const [use, del] = el.querySelectorAll('button');
    use.onclick = () => {
      $('#ssh-host').value = h.host; $('#ssh-port').value = h.port; $('#ssh-user').value = h.user;
      $('#ssh-pass').focus();
    };
    del.onclick = () => { list.splice(i, 1); sshStore.set(list); renderSaved(); };
    box.appendChild(el);
  });
}
renderSaved();

let term = null, fit = null, sshWs = null, ctrlArmed = false;
$('#ssh-form').addEventListener('submit', (e) => {
  e.preventDefault();
  const o = {
    host: $('#ssh-host').value.trim(), port: +$('#ssh-port').value || 22, username: $('#ssh-user').value.trim(),
    password: $('#ssh-pass').value, privateKey: $('#ssh-key').value.trim(), passphrase: $('#ssh-phrase').value,
  };
  if ($('#ssh-save').checked) {
    const list = sshStore.get().filter((h) => !(h.host === o.host && h.user === o.username && h.port === o.port));
    list.unshift({ host: o.host, port: o.port, user: o.username });
    sshStore.set(list.slice(0, 20));
    renderSaved();
  }
  $('#ssh-pass').value = ''; $('#ssh-phrase').value = '';
  openTerm(o);
});

function openTerm(o) {
  show('term');
  $('#t-title').textContent = `${o.username}@${o.host}`;
  term = new Terminal({ fontFamily: 'ui-monospace, Menlo, Consolas, monospace', fontSize: 14, cursorBlink: true, theme: { background: '#0b0d11' }, scrollback: 5000 });
  fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open($('#term'));
  fit.fit();
  term.writeln('正在连接 ' + o.host + ' …');
  sshWs = new WebSocket(wsUrl('/ssh'));
  sshWs.binaryType = 'arraybuffer';
  const enc = new TextEncoder();
  sshWs.onopen = () => sshWs.send(JSON.stringify({ type: 'open', token, ...o, cols: term.cols, rows: term.rows }));
  sshWs.onmessage = (e) => {
    if (typeof e.data === 'string') {
      const m = JSON.parse(e.data);
      if (m.type === 'ready') { term.clear(); term.focus(); }
      else if (m.type === 'error') term.writeln('\r\n\x1b[31m' + m.message + '\x1b[0m');
    } else term.write(new Uint8Array(e.data));
  };
  sshWs.onclose = () => term && term.writeln('\r\n\x1b[33m[连接已关闭]\x1b[0m');
  term.onData((d) => {
    if (ctrlArmed && d.length === 1) {
      d = String.fromCharCode(d.toUpperCase().charCodeAt(0) & 31);
      ctrlArmed = false;
      document.querySelector('[data-ctrl]').classList.remove('on');
    }
    if (sshWs.readyState === 1) sshWs.send(enc.encode(d));
  });
  term.onResize(({ cols, rows }) => sshWs.readyState === 1 && sshWs.send(JSON.stringify({ type: 'resize', cols, rows })));
}
function closeTerm() {
  if (sshWs) sshWs.close();
  if (term) term.dispose();
  term = fit = sshWs = null;
  $('#term').textContent = '';
  show('home');
}
$('#t-close').onclick = closeTerm;
$('#t-keys').addEventListener('click', (e) => {
  const b = e.target.closest('button');
  if (!b || !sshWs) return;
  if ('ctrl' in b.dataset) { ctrlArmed = !ctrlArmed; b.classList.toggle('on', ctrlArmed); }
  else if (sshWs.readyState === 1) sshWs.send(new TextEncoder().encode(JSON.parse('"' + b.dataset.seq + '"')));
  term.focus();
});
window.addEventListener('resize', () => fit && !$('#v-term').hidden && fit.fit());

// ================= 启动 =================
// 直接打开本页的（STRAY）：已经在跳去控制台了，什么都不显示、不连服务器
if (STRAY) views.forEach((v) => ($('#v-' + v).hidden = true));
else if (!token && LAUNCH) { show('remote'); leave('请先登录'); }
else if (token || ANON) start();
else show('login');
