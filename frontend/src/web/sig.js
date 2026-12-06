// 网页控制台的状态与信令：登录令牌（localStorage 键 sd_token，与远控舞台共用）、设备列表（/ws 推送）、
// 跟着账号走的数据（设备簿 book、收藏 favorites）、带回执的请求（call）、以及把远控舞台打开（LAUNCH 约定）。
import { reactive, computed } from 'vue';
import { lsGet, lsSet, fmtCode } from '@/common/fmt';
import { message } from './ui';

const ROOT = new URL('../', location.href);          // 控制台在 /console/ 下，接口和远控舞台在上一级
export const api = (p) => new URL(p, ROOT).href;
const wsUrl = (p) => { const u = new URL(p, ROOT); u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:'; return u.href; };
export const sshUrl = () => wsUrl('ssh');
// 一体客户端打开控制台时会带上 ?self=本机设备码
export const SELF_ID = (() => { try { const v = new URLSearchParams(location.search).get('self') || ''; return /^\d{9}$/.test(v) ? v : ''; } catch (e) { return ''; } })();

// localStorage / sessionStorage 可能被禁用（隐私模式、被嵌在第三方页面里）：一律包起来
const ls = (k) => { try { return localStorage.getItem(k) || ''; } catch (e) { return ''; } };
const lsPut = (k, v) => { try { localStorage.setItem(k, v); } catch (e) {} };
const lsDel = (k) => { try { localStorage.removeItem(k); } catch (e) {} };

// 飞行记录仪（../telemetry.js 提供的 window.SDT）：没有它时一切照常
const sdt = (fn, ...a) => { try { const s = window.SDT; if (s && typeof s[fn] === 'function') return s[fn](...a); } catch (e) {} };
export const tele = {
  log: (ev, d, lvl) => sdt('log', ev, d, lvl),
  warn: (ev, d) => sdt('warn', ev, d),
  error: (ev, d) => sdt('error', ev, d),
  incident: (trigger, d, note) => sdt('incident', trigger, d, note),
};

export const st = reactive({
  token: ls('sd_token'),
  online: false,          // 信令连上并且通过了验证
  user: null,             // { id, name, role, created }
  devices: [], loaded: false,
  book: {},               // 设备簿：设备码 → { name, platform, remark, tag, last, pass }。只读——由客户端维护
  favs: [],               // 收藏：[{ id, name, platform }]
  recent: lsGet('sd_console_recent', {}) || {},   // 这个浏览器里最近连过的：设备码 → 时间
});
export const isAdmin = computed(() => !!(st.user && st.user.role === 'admin'));

// ---------- 信令 ----------
let ws = null, retry = 0, retryTimer = 0, seq = 0;
const replies = new Map();
const favList = (v) => (Array.isArray(v) ? v : []).filter((f) => f && /^\d{9}$/.test(String(f.id || ''))).map((f) => ({ id: String(f.id), name: String(f.name || ''), platform: String(f.platform || '') }));
export function connect() {
  clearTimeout(retryTimer);
  if (!st.token || ws) return;
  let sock;
  try { sock = new WebSocket(wsUrl('ws')); } catch (e) { retryTimer = setTimeout(connect, 5000); return; }
  ws = sock;
  sock.onopen = () => { try { sock.send(JSON.stringify({ type: 'auth', token: st.token })); } catch (e) {} };
  sock.onmessage = (e) => {
    let m = null;
    try { m = JSON.parse(e.data); } catch (err) { tele.warn('sig.badjson', { len: (e.data && e.data.length) || 0 }); return; }
    if (!m || typeof m !== 'object') return;
    if (m.type === 'ok') {
      st.online = true; st.user = m.user || null; retry = 0;
      const ud = m.userdata || {};
      st.book = ud.book && typeof ud.book === 'object' && !Array.isArray(ud.book) ? ud.book : {};
      st.favs = favList(ud.favorites);
    } else if (m.type === 'denied') logout('登录已失效，请重新登录');
    else if (m.type === 'devices') { st.devices = Array.isArray(m.list) ? m.list : []; st.loaded = true; }
    else if (m.type === 'reply') { const r = replies.get(m.rid); if (r) { replies.delete(m.rid); m.ok ? r.ok(m.data) : r.err(new Error(m.error || '请求失败')); } }
  };
  sock.onclose = () => {
    if (ws !== sock) return;
    ws = null; st.online = false;
    const pending = [...replies.values()]; replies.clear();
    for (const r of pending) r.err(new Error('与服务器的连接已断开'));
    if (st.token) retryTimer = setTimeout(connect, Math.min(1000 * 2 ** retry++, 15000));
  };
}
// 回到前台 / 网络恢复：不等退避计时，马上重连
export function wake() { if (st.token && !ws) { retry = 0; connect(); } }

// 带回执的请求。失败和超时都记一条 rpc.fail（只记请求类型、错误文本、耗时，不记参数）
export function call(msg, opts) {
  const t0 = Date.now(), type = String((msg && msg.type) || '');
  const fail = (e) => { tele.warn('rpc.fail', { type, error: String((e && e.message) || e), ms: Date.now() - t0 }); return e; };
  return new Promise((ok, err) => {
    if (!ws || ws.readyState !== 1) return err(fail(new Error('还没有连上服务器')));
    const rid = 'w' + ++seq;
    const timer = setTimeout(() => { if (replies.delete(rid)) err(fail(new Error('服务器没有应答'))); }, (opts && opts.timeout) || 15000);
    replies.set(rid, { ok: (v) => { clearTimeout(timer); ok(v); }, err: (e) => { clearTimeout(timer); err(fail(e)); } });
    try { ws.send(JSON.stringify({ ...msg, rid })); } catch (e) { replies.delete(rid); clearTimeout(timer); err(fail(e)); }
  });
}

// ---------- 登录 ----------
export async function login(username, password, invite) {
  // 填了邀请码就是注册新账号，否则是登录
  let r, j = null;
  try {
    r = await fetch(api(invite ? 'api/register' : 'api/login'), {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username: username.trim() || (invite ? '' : 'admin'), password, invite }),
    });
  } catch (e) { throw new Error('连不上服务器，请检查网络后再试'); }
  try { j = await r.json(); } catch (e) {}
  if (!r.ok || !j || !j.token) throw new Error((j && j.error) || (invite ? '注册失败' : '登录失败') + (r.ok ? '' : `（${r.status}）`));
  setToken(j.token);
  connect();
}
export function logout(why) {
  st.token = ''; st.user = null; st.devices = []; st.loaded = false; st.book = {}; st.favs = []; st.online = false;
  lsDel('sd_token');
  clearTimeout(retryTimer);
  if (ws) { try { ws.close(); } catch (e) {} }
  if (why) message.warning(why, { duration: 6000 });
}
export function setToken(t) { st.token = t; lsPut('sd_token', t); }
// 别的标签页里退出 / 重新登录了：这边跟上
window.addEventListener('storage', (e) => {
  if (e.key === 'sd_token') {
    const t = e.newValue || '';
    if (t === st.token) return;
    if (!t) logout(); else { st.token = t; if (ws) { try { ws.close(); } catch (err) {} } else connect(); }
  } else if (e.key === 'sd_flash' && e.newValue) { showFlash(e.newValue); lsDel('sd_flash'); }
  else if (e.key === 'sd_console_recent') st.recent = lsGet('sd_console_recent', {}) || {};
});

// ---------- 设备（服务器推的列表 + 设备簿 + 收藏 + 最近连接，拼成界面用的样子）----------
const favSet = computed(() => new Set(st.favs.map((f) => f.id)));
export const devices = computed(() => st.devices.filter((d) => d && d.id).map((d) => {
  const b = st.book[d.id] || {};
  return {
    ...d,
    online: d.online !== false, mine: d.mine !== false, admin: !!d.admin,
    remark: String(b.remark || ''), tag: String(b.tag || ''),
    title: String(b.remark || d.name || fmtCode(d.id)),
    last: Math.max(+b.last || 0, +st.recent[d.id] || 0),
    saved: !!b.pass,                       // 客户端里记住了访问密码
    fav: favSet.value.has(d.id),
    self: d.id === SELF_ID,
  };
}));
// 客户端里记住的访问密码（设备簿跟着账号走）。只在打开远控时取用，不显示、不上报
export const savedPass = (id) => { const b = st.book[id]; return (b && typeof b.pass === 'string' && b.pass) || ''; };

// 收藏：整份存在账号数据的 favorites 里（[{id,name,platform}]，与客户端早期的收藏格式一致）。
// 设备簿（book）这边只读不写：服务器只支持整份覆盖，而客户端本地另有一份并会整份回传，网页一写就可能互相冲掉备注和记住的密码。
export async function toggleFav(d) {
  const old = st.favs, on = !favSet.value.has(d.id);
  st.favs = on ? [{ id: d.id, name: d.name || '', platform: d.platform || '' }, ...old].slice(0, 200) : old.filter((f) => f.id !== d.id);
  try { await call({ type: 'userdata-set', key: 'favorites', value: st.favs }); }
  catch (e) { st.favs = old; message.error((on ? '收藏' : '取消收藏') + '没有保存：' + e.message); }
}
function markRecent(id) {
  const r = { ...st.recent, [id]: Date.now() };
  const keep = Object.entries(r).sort((a, b) => b[1] - a[1]).slice(0, 100);
  st.recent = Object.fromEntries(keep);
  lsSet('sd_console_recent', st.recent);
}

// ---------- 打开远控舞台（LAUNCH 约定）----------
// 连接参数经 window.name 传给 remote.html?go=1（同源、不经过网络、不进地址栏）；令牌不传，两个页面同源，对方自己读 sd_token。
// 桌面浏览器开新标签页；手机 / 装到主屏幕的应用在当前页跳转（新开会跳出应用，软键盘那套判断也会走错分支）。
const mq = (q) => { try { return !!(window.matchMedia && window.matchMedia(q).matches); } catch (e) { return false; } };
export const sameTabLaunch = () => mq('(pointer: coarse)') || mq('(display-mode: standalone)') || navigator.standalone === true;
export function openRemote(d, mode, pass, view) {
  const same = sameTabLaunch();
  const obj = (tab) => ({ sd: 'launch', device: d.id, name: d.title || d.name || fmtCode(d.id), mode: mode || 'office', pass: pass || '', view: !!view, tab });
  // 参数两路带过去：window.name（老办法），再加一份放在 localStorage 里、地址的 # 后面带上它的钥匙。
  // 只靠 window.name 时，有的浏览器在新标签页里拿不到（先开空白页再改地址的那一步会把它清掉），
  // 远控页读不到参数就当成“没有入口”直接退回控制台——看起来就是点了卡片没反应。远控页读到就删，90 秒没人读也作废
  const key = 'sd_launch_' + Math.random().toString(36).slice(2, 12);
  try {
    for (let i = localStorage.length - 1; i >= 0; i--) {
      const k = localStorage.key(i);
      if (k && k.startsWith('sd_launch_')) { let at = 0; try { at = JSON.parse(localStorage.getItem(k)).at || 0; } catch (e) {} if (Date.now() - at > 90000) localStorage.removeItem(k); }
    }
    localStorage.setItem(key, JSON.stringify({ at: Date.now(), p: obj('') }));
  } catch (e) {}
  const url = (tab) => api('remote.html?go=1') + '#l=' + key + '&t=' + tab;
  markRecent(d.id);
  tele.log('ui.launch', { device: d.id, mode: mode || 'office', view: !!view, tab: same ? 'same' : 'new', pass: !!pass });
  // 马上要离开 / 切走这一页：先把这条记录发出去，不然“点了没点”事后查不到
  try { tele.flush && tele.flush(); } catch (e) {}
  if (!same) {
    let w = null;
    try { w = window.open(url('new'), '_blank'); } catch (e) {}
    if (w) {
      try { w.name = JSON.stringify(obj('new')); } catch (e) {}
      try { watchChild(w); } catch (e) {}
      return;
    }
    tele.log('ui.launch.blocked', { device: d.id });
  }
  // 新标签页被拦截：退回当前页跳转
  window.name = JSON.stringify(obj('same')); location.href = url('same');
}

// 远控舞台离开时要说的话写在 sessionStorage.sd_flash 里，控制台读到后弹出来并删掉。
function showFlash(m) {
  const text = String(m || '').slice(0, 300);
  if (!text) return;
  message.info(text, { duration: 7000, closable: true });
  tele.log('ui.flash', { msg: text });
}
export function takeFlash() {
  let m = '';
  try { m = sessionStorage.getItem('sd_flash') || ''; if (m) sessionStorage.removeItem('sd_flash'); } catch (e) {}
  showFlash(m);
}
// sessionStorage 是每个标签页各一份：新标签页里的远控舞台写了 sd_flash 就把自己关掉的话，这边读不到。
// 两个页面同源，所以盯着刚打开的那个窗口——它要走的时候（pagehide）替它把话读出来，确认它真的关了再弹。
// （它没关成、改成自己跳回控制台的话，那边的控制台会弹，这里就不重复了。）
function watchChild(w) {
  let hooked = null;
  const iv = setInterval(() => {
    let closed = true;
    try { closed = w.closed; } catch (e) {}
    if (closed) return clearInterval(iv);
    try {
      const doc = w.document;                                   // 每次整页加载都是新的文档，要重新挂
      if (doc === hooked || !/remote\.html$/.test(w.location.pathname)) return;
      hooked = doc;
      w.addEventListener('pagehide', () => {
        let m = '';
        try { m = w.sessionStorage.getItem('sd_flash') || ''; } catch (e) {}
        if (!m) return;
        setTimeout(() => { let gone = true; try { gone = w.closed; } catch (e) {} if (gone) showFlash(m); }, 600);
      });
    } catch (e) {}
  }, 400);
}
// 上次没用掉的启动参数（里面可能有访问密码）不留在 window.name 里
try { if (/^\{"sd":"launch"/.test(window.name || '')) window.name = ''; } catch (e) {}
