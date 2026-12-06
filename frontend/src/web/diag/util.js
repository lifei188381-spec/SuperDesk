// 诊断页各分区共用的小工具：带错误态的请求、时间 / 时长 / 数字的写法、对服务器应答的防御性取值。
// 服务器那一侧是照同一份约定另写的：这里每个字段都当它可能缺，缺了显示“—”或空态，不让页面白掉。
import { ref, reactive } from 'vue';
import { call } from '../sig';
import { errText } from '../ui';

// 一次请求的三个状态。后发的请求先回来时，先发的那次结果作废（快速切换筛选时不会被旧结果盖掉）
export function useRpc(initial = null) {
  const data = ref(initial), err = ref(''), busy = ref(false), done = ref(false);
  let seq = 0;
  async function run(msg, opts) {
    const my = ++seq;
    busy.value = true; err.value = '';
    try {
      const r = await call(msg, { timeout: (opts && opts.timeout) || 30000 });
      if (my === seq) { data.value = r == null ? initial : r; done.value = true; }
      return r;
    } catch (e) {
      if (my === seq) err.value = errText(e);
      return undefined;
    } finally { if (my === seq) busy.value = false; }
  }
  return { data, err, busy, done, run };
}

export const arr = (v) => (Array.isArray(v) ? v : []);
export const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
export const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
export const num = (v) => (isNum(v) ? v.toLocaleString('zh-CN') : '—');
export const fix = (v, n = 0, unit = '') => (isNum(v) ? (Math.round(v * 10 ** n) / 10 ** n) + unit : '—');
export const pct = (a, b) => (isNum(a) && isNum(b) && b > 0 ? Math.round((a / b) * 1000) / 10 : null);

const p2 = (n) => String(n).padStart(2, '0');
export const ts = (t) => { if (!isNum(t) || t <= 0) return '—'; const d = new Date(t); return `${p2(d.getMonth() + 1)}-${p2(d.getDate())} ${p2(d.getHours())}:${p2(d.getMinutes())}:${p2(d.getSeconds())}`; };
export const clock = (t) => { if (!isNum(t) || t <= 0) return '—'; const d = new Date(t); return `${p2(d.getHours())}:${p2(d.getMinutes())}:${p2(d.getSeconds())}.${String(d.getMilliseconds()).padStart(3, '0')}`; };
export const dayOf = (t) => { if (!isNum(t) || t <= 0) return ''; const d = new Date(t); return `${p2(d.getMonth() + 1)}-${p2(d.getDate())}`; };
export const since = (t) => {
  if (!isNum(t) || t <= 0) return '—';
  const s = Math.max(0, Math.floor((Date.now() - t) / 1000));
  return s < 60 ? '刚刚' : s < 3600 ? Math.floor(s / 60) + ' 分钟前' : s < 86400 ? Math.floor(s / 3600) + ' 小时前' : Math.floor(s / 86400) + ' 天前';
};
// 会话时长：服务器在 sess.end 里记的是秒数（dur、avgDur 都是）
export const dur = (sec) => {
  if (!isNum(sec) || sec < 0) return '—';
  const s = Math.round(sec);
  return s < 60 ? s + ' 秒' : s < 3600 ? Math.floor(s / 60) + ' 分 ' + (s % 60) + ' 秒' : Math.floor(s / 3600) + ' 小时 ' + Math.floor((s % 3600) / 60) + ' 分';
};
export const until = (t) => {
  if (!isNum(t) || t <= 0) return '';
  const m = Math.round((t - Date.now()) / 60000);
  return m <= 0 ? '已到期' : m < 60 ? '还剩 ' + m + ' 分钟' : '还剩 ' + Math.floor(m / 60) + ' 小时 ' + (m % 60) + ' 分';
};

export const SRC = { remote: '远控舞台', console: '控制台', site: '主页', agent: '被控端', srv: '服务器' };
export const srcName = (s) => SRC[s] || s || '未知';
export const LEVELS = ['debug', 'info', 'warn', 'error'];
export const LVL_NAME = { debug: '调试', info: '信息', warn: '警告', error: '错误' };
export const lvlRank = (l) => { const i = LEVELS.indexOf(l); return i < 0 ? 1 : i; };

// 构建号统计 {构建号: 次数}（也接受数组）→ [[构建号, 次数]]，次数多的在前
export const buildsOf = (b) => (Array.isArray(b) ? b.map((x) => (Array.isArray(x) ? x : [String(x), 0])) : Object.entries(obj(b))).sort((x, y) => (y[1] || 0) - (x[1] || 0));
// 涉及多少个设备 / 浏览器：列表里是数量，详情里是 {标识: 次数}
export const idCount = (it) => { const v = it && (it.idCount != null ? it.idCount : it.ids); return isNum(v) ? v : v && typeof v === 'object' ? Object.keys(v).length : null; };

// 事件的 d 压成一行：先放最能说明问题的几个字段，其余按原顺序接在后面
const FIRST = ['msg', 'm', 'error', 'err', 'reason', 'why', 'state', 'code', 'type', 'path', 'ms'];
const one = (v) => {
  if (v == null) return '';
  if (typeof v === 'string') return v.replace(/\s+/g, ' ');
  if (typeof v === 'number' || typeof v === 'boolean') return String(v);
  try { return JSON.stringify(v); } catch (e) { return '[…]'; }
};
export function brief(d, max = 220) {
  if (d == null) return '';
  if (typeof d !== 'object') return one(d).slice(0, max);
  if (Array.isArray(d)) return one(d).slice(0, max);
  const keys = Object.keys(d), out = [];
  const order = [...FIRST.filter((k) => keys.includes(k)), ...keys.filter((k) => !FIRST.includes(k))];
  let len = 0;
  for (const k of order) {
    const v = one(d[k]);
    if (v === '') continue;
    const s = (k === 'msg' || k === 'm') ? v : k + '=' + (v.length > 80 ? v.slice(0, 80) + '…' : v);
    out.push(s); len += s.length + 2;
    if (len > max) break;
  }
  const text = out.join('  ');
  return text.length > max ? text.slice(0, max) + '…' : text;
}
export const pretty = (v) => { try { return JSON.stringify(v, null, 2); } catch (e) { return String(v); } };

// 从别的分区跳到“事件检索”时带过去的筛选条件（比如“看这台设备的全部事件”）
export const preset = reactive({ n: 0, q: {} });
export function searchEvents(q) { preset.q = { ...q }; preset.n++; }
