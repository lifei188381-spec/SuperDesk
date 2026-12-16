// 会议大屏的设备通道（协议 10.10）：凭客户端换来的票据向服务器报到，收日程、投屏码、控制码，
// 以及服务器叫大屏进会（go）、手机遥控（ctl）。参会本身另开一条连接（src/web/meet/room.js），和网页参会是同一套。
import { reactive } from 'vue';

const E = window.__SD_EMBED || {};
const TAURI = () => window.__TAURI__;
export const invoke = (cmd, args) => (TAURI() ? TAURI().core.invoke(cmd, args) : Promise.reject(new Error('要在客户端里打开')));
const SERVER = String(E.server || '').replace(/\/+$/, '');
export const consoleUrl = (rel) => new URL(rel, SERVER + '/console/').href;

export const rs = reactive({
  online: false, // 设备通道连着
  err: '',
  device: E.device || '', name: E.name || '', claimed: true,
  code: '', codeUntil: 0, ctl: '',
  schedule: [], meeting: null, cast: null,
  claimCode: '', // 还没登记到账号下时显示的认领码
});

let ws = null, rid = 0, timer = null, poll = null, wait = 1000, ticket = '', ticketUntil = 0;
const waits = new Map();
const handlers = {};
export const on = (ev, f) => { handlers[ev] = f; };

async function getTicket(force) {
  if (!force && ticket && Date.now() < ticketUntil - 60e3) return ticket;
  const r = await invoke('room_ticket');
  ticket = r.ticket; ticketUntil = Date.now() + (r.ttl || 3600) * 1000;
  return ticket;
}
export function call(type, args) {
  return new Promise((ok, bad) => {
    if (!ws || ws.readyState !== 1) return bad(new Error('和服务器的连接断了'));
    const id = ++rid;
    waits.set(id, { ok, bad });
    ws.send(JSON.stringify({ type, rid: id, ...(args || {}) }));
    setTimeout(() => { if (waits.delete(id)) bad(new Error('服务器没有回应')); }, 15000);
  });
}
function apply(s) {
  if (!s) return;
  const was = rs.claimed;
  Object.assign(rs, { device: s.device, name: s.name, claimed: !!s.claimed, code: s.code || '', codeUntil: s.codeUntil || 0, ctl: s.ctl || '', schedule: s.schedule || [], meeting: s.meeting || null, cast: s.cast || null });
  if (!rs.claimed && (was || !rs.claimCode)) loadClaimCode();
  if (rs.claimed) rs.claimCode = '';
  schedulePoll();
}
async function loadClaimCode() {
  try { const r = await invoke('room_claim_code'); rs.claimCode = r; } catch (e) { rs.claimCode = ''; rs.err = e.message || String(e); }
}
// 平时一分钟要一次状态（日程上的“进行中”、过了的会）；没登记时 15 秒一次，登记好了马上换界面
function schedulePoll() {
  clearTimeout(poll);
  poll = setTimeout(() => { call('room-state').then(apply, () => {}); }, rs.claimed ? 60e3 : 15e3);
}
async function hello(force) {
  const t = await getTicket(force);
  return call('room-hello', { ticket: t });
}
export function connect() {
  clearTimeout(timer);
  if (!SERVER) { rs.err = '还没有设置服务器地址'; return; }
  const u = new URL(SERVER + '/meet');
  u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
  const w = new WebSocket(u.href);
  ws = w;
  w.onopen = async () => {
    try {
      let s;
      try { s = await hello(false); } catch (e) { if (/票据/.test(e.message)) s = await hello(true); else throw e; }
      rs.online = true; rs.err = ''; wait = 1000;
      apply(s);
    } catch (e) { rs.err = e.message || String(e); try { w.close(); } catch (x) {} }
  };
  w.onmessage = (e) => {
    let m; try { m = JSON.parse(e.data); } catch (x) { return; }
    if (m.rid !== undefined) { const x = waits.get(m.rid); if (x) { waits.delete(m.rid); m.ok ? x.ok(m.data) : x.bad(new Error(m.error || '请求失败')); } return; }
    if (m.ev === 'room-state') return apply(m);
    if (m.ev === 'closed') { rs.err = m.reason || ''; return; }
    const h = handlers[m.ev];
    if (h) { try { h(m); } catch (x) { console.error(x); } }
  };
  w.onclose = () => {
    if (ws !== w) return;
    ws = null; rs.online = false;
    for (const x of waits.values()) x.bad(new Error('和服务器的连接断了'));
    waits.clear();
    clearTimeout(poll);
    // 断了就一直重连（网络、服务器重启）：最长 30 秒一次
    timer = setTimeout(connect, wait);
    wait = Math.min(wait * 2, 30e3);
  };
  w.onerror = () => {};
}
