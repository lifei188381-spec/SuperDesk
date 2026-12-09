// 档位模板：管理员在后台定义档位（一组限额），给账号分配档位，服务器在几个固定的地方按档位执行。
// 这是演示站的模板框架，不接支付；price / note 只是展示文案。真要收费时，另一个服务方实现沿用这些字段即可。
//
// 存在 data.json：
//   plans    档位列表（见 DEFAULT_PLANS 的样子）；有且只有一个 default
//   planCfg  { adminExempt }：管理员账号不受档位限制（默认 true）
//   usage    { "YYYY-MM": { 账号 id: { relay: 字节数 } } }，只留最近 3 个月（算月度额度用）
//   usageDay { "YYYY-MM-DD": { 账号 id: { relay: 字节数 } } }，只留最近 92 天（流量统计用）。
//            对不上账号的中继流量（免登录的控制端、对不上会话的设备侧分配）记在 "-" 名下，只进平台统计
//   redeems  兑换码 { code, plan, days, max, used, expires, note, created, by }
// 账号上：plan（档位 id）、planUntil（到期毫秒，0 = 不过期）、planBy（怎么开通的，只供查看）
//
// 限额字段一律“没有 / null = 不限”，这样以后加字段不会把老档位卡住。

/** 限额字段：键 -> [说明, 单位]。前端按这张表生成表单 */
const LIMITS = {
  relayKbps: ['中继带宽上限（每条中继）', 'kbps'],
  relayGBMonth: ['每月中继流量', 'GB'],
  relayOverKbps: ['超出月流量后的中继带宽（0 = 不再开新的中继）', 'kbps'],
  relaySessions: ['同时走中继的连接数', '条'],
  devices: ['账号名下设备数', '台'],
  meshDevices: ['组网设备数', '台'],
  meshSubnets: ['组网开放网段数', '个'],
  viewers: ['同一台设备同时连接的控制端', '个'],
  idlePauseMin: ['控制端多久没操作自动暂停画面（0 = 不暂停）', '分钟'],
  tunnels: ['公网隧道条数（未开放，占位）', '条'],
  tunnelKbps: ['公网隧道带宽（未开放，占位）', 'kbps'],
};
/** 开关型功能：键 -> 说明 */
const FEATURES = {
  relayMulti: '多节点中继（占位）',
  relayIntl: '海外节点（占位）',
  team: '团队管理（占位）',
  customDomain: '自定义域名（占位）',
};

const DEFAULT_PLANS = [
  {
    id: 'free', name: '免费', order: 0, default: true, price: '免费', note: '直连全功能，打不通时也能远控',
    limits: { relayKbps: 3000, relayGBMonth: 10, relayOverKbps: 1000, relaySessions: 1, devices: 10, meshDevices: 10, meshSubnets: 1, viewers: 2, idlePauseMin: 10, tunnels: 0 },
    features: [],
  },
  {
    id: 'pro', name: '个人', order: 1, price: '¥18/月 · ¥168/年', note: '打不通时也流畅',
    limits: { relayKbps: 20000, relayGBMonth: 60, relayOverKbps: 3000, relaySessions: 3, devices: 50, meshDevices: 50, meshSubnets: null, viewers: 3, idlePauseMin: 30, tunnels: 3, tunnelKbps: 5000 },
    features: ['relayMulti'],
  },
  {
    id: 'max', name: '发烧', order: 2, price: '¥38/月 · ¥328/年', note: '4K 级中继和海外节点',
    limits: { relayKbps: 80000, relayGBMonth: 200, relayOverKbps: 5000, relaySessions: 5, devices: 100, meshDevices: 100, meshSubnets: null, viewers: 5, idlePauseMin: 60, tunnels: 5, tunnelKbps: 10000 },
    features: ['relayMulti', 'relayIntl', 'customDomain'],
  },
  {
    id: 'team', name: '团队', order: 3, price: '¥30/人·月 · 年付 ¥25', note: '按人计费，设备不限台数计价',
    limits: { relayKbps: 20000, relayGBMonth: 60, relayOverKbps: 3000, relaySessions: 3, devices: 50, meshDevices: 50, meshSubnets: null, viewers: 10, idlePauseMin: 30, tunnels: 3, tunnelKbps: 5000 },
    features: ['relayMulti', 'team'],
  },
];
/** 不受限制（管理员豁免时用） */
const UNLIMITED = { id: '', name: '不限', limits: {}, features: Object.keys(FEATURES) };

const str = (v, max) => String(v == null ? '' : v).trim().slice(0, max);

/** 校验并整理一个档位；写得不对抛错（给管理员看的话） */
function normPlan(p) {
  if (!p || typeof p !== 'object') throw new Error('档位格式不对');
  const id = str(p.id, 20);
  if (!/^[a-z0-9_-]{1,20}$/.test(id)) throw new Error(`档位标识“${id}”只能用小写字母、数字、下划线、短横线`);
  const name = str(p.name, 20);
  if (!name) throw new Error(`档位 ${id} 没有名字`);
  const limits = {};
  for (const k of Object.keys(LIMITS)) {
    const v = p.limits && p.limits[k];
    if (v === null || v === undefined || v === '') continue;
    const n = Number(v);
    if (!Number.isFinite(n) || n < 0 || n > 1e9) throw new Error(`档位“${name}”的“${LIMITS[k][0]}”要填不小于 0 的数字，留空表示不限`);
    limits[k] = n;
  }
  return {
    id, name, order: Number(p.order) || 0, default: !!p.default, hidden: !!p.hidden,
    price: str(p.price, 40), note: str(p.note, 60),
    limits,
    features: [...new Set((Array.isArray(p.features) ? p.features : []).filter((f) => f in FEATURES))],
  };
}

/** 整理整张档位表：标识不重复、有且只有一个默认档 */
function normPlans(list) {
  if (!Array.isArray(list) || !list.length) throw new Error('至少要有一个档位');
  if (list.length > 20) throw new Error('档位最多 20 个');
  const out = list.map(normPlan);
  const ids = new Set();
  for (const p of out) {
    if (ids.has(p.id)) throw new Error(`档位标识 ${p.id} 重复了`);
    ids.add(p.id);
  }
  const defs = out.filter((p) => p.default);
  if (defs.length !== 1) throw new Error('要有且只有一个默认档位（新账号和到期的账号用它）');
  if (defs[0].hidden) throw new Error('默认档位不能隐藏');
  return out.sort((a, b) => a.order - b.order);
}

const monthKey = (t = Date.now()) => {
  const d = new Date(t);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}`;
};
const dayKey = (t = Date.now()) => `${monthKey(t)}-${String(new Date(t).getDate()).padStart(2, '0')}`;

/**
 * 档位服务。data：服务器的 data.json 对象；save：落盘函数。
 * 用量先记在内存里，flush() 时并进 data.usage 再落盘（不是每个包都写盘）。
 */
function create(data, save) {
  let dirty = false;
  if (!Array.isArray(data.plans) || !data.plans.length) { data.plans = JSON.parse(JSON.stringify(DEFAULT_PLANS)); dirty = true; }
  try { data.plans = normPlans(data.plans); } catch (e) {
    console.warn(`[档位] data.json 里的档位表不能用（${e.message}），换回演示默认值`);
    data.plans = JSON.parse(JSON.stringify(DEFAULT_PLANS));
    dirty = true;
  }
  if (!data.planCfg || typeof data.planCfg !== 'object') { data.planCfg = { adminExempt: true }; dirty = true; }
  if (!data.usage || typeof data.usage !== 'object') { data.usage = {}; dirty = true; }
  if (!Array.isArray(data.redeems)) { data.redeems = []; dirty = true; }
  if (!data.usageDay || typeof data.usageDay !== 'object') { data.usageDay = {}; dirty = true; }
  if (dirty) save();

  const pending = new Map(); // 账号 id -> { relay }，还没并进 data.usage 的
  const byId = (id) => data.plans.find((p) => p.id === id);
  const defPlan = () => data.plans.find((p) => p.default) || data.plans[0];

  /** 账号自己挂的档位（不管豁免）：没挂、档位被删了、到期了都是默认档 */
  function assigned(u) {
    const p = u && u.plan && byId(u.plan);
    if (!p || (u.planUntil && u.planUntil < Date.now())) return defPlan();
    return p;
  }
  const exempt = (u) => !!u && u.role === 'admin' && data.planCfg.adminExempt !== false;
  /** 实际生效的档位：管理员豁免时不受限 */
  const planOf = (u) => (exempt(u) ? UNLIMITED : assigned(u));
  /** 某项限额：null = 不限 */
  function limit(u, key) {
    const v = planOf(u).limits[key];
    return v === undefined || v === null ? null : v;
  }

  function usageOf(uid, month = monthKey()) {
    const base = ((data.usage[month] || {})[uid]) || {};
    const p = month === monthKey() ? pending.get(uid) : null;
    return { relay: (base.relay || 0) + ((p && p.relay) || 0) };
  }
  function addUsage(uid, kind, bytes) {
    if (!bytes) return;
    uid = uid || '-';
    const p = pending.get(uid) || { relay: 0 };
    p[kind] = (p[kind] || 0) + bytes;
    pending.set(uid, p);
  }
  function flush() {
    if (!pending.size) return;
    const m = monthKey(), d = dayKey();
    const bucket = (data.usage[m] = data.usage[m] || {});
    const dbucket = (data.usageDay[d] = data.usageDay[d] || {});
    for (const [uid, p] of pending) {
      const e = (bucket[uid] = bucket[uid] || {});
      const de = (dbucket[uid] = dbucket[uid] || {});
      for (const [k, v] of Object.entries(p)) { e[k] = (e[k] || 0) + v; de[k] = (de[k] || 0) + v; }
    }
    pending.clear();
    // 月度只留最近 3 个月，按天只留最近 92 天
    for (const k of Object.keys(data.usage).sort().slice(0, -3)) delete data.usage[k];
    for (const k of Object.keys(data.usageDay).sort().slice(0, -92)) delete data.usageDay[k];
    save();
  }
  /** 按天的用量：最近 days 天（含今天），没有记录的天是 0。uid 不给 = 全平台合计 */
  function daily(uid, days = 30) {
    const out = [];
    const today = dayKey();
    for (let i = days - 1; i >= 0; i--) {
      const t = Date.now() - i * 86400e3;
      const k = dayKey(t);
      const b = data.usageDay[k] || {};
      let relay = 0;
      if (uid) relay = (b[uid] || {}).relay || 0;
      else for (const e of Object.values(b)) relay += e.relay || 0;
      if (k === today) {
        if (uid) relay += (pending.get(uid) || {}).relay || 0;
        else for (const p of pending.values()) relay += p.relay || 0;
      }
      out.push({ day: k, relay });
    }
    return out;
  }
  /** 全平台统计：按天合计、本月按账号排行（含 "-" 未归属） */
  function platform(days = 30) {
    flush();
    const m = monthKey();
    const users = Object.entries(data.usage[m] || {}).map(([uid, e]) => ({ uid, relay: e.relay || 0 })).sort((a, b) => b.relay - a.relay);
    const series = daily('', days);
    return { month: m, total: users.reduce((a, b) => a + b.relay, 0), users, daily: series, today: series[series.length - 1].relay };
  }
  /** 本月中继超了没有 */
  function relayOver(u) {
    const gb = limit(u, 'relayGBMonth');
    return gb !== null && usageOf(u.id).relay >= gb * 1e9;
  }
  /** 现在这个账号的中继带宽：null = 不限；超出月流量后换成 relayOverKbps */
  function relayKbps(u) {
    if (!u) return limit(null, 'relayKbps');
    if (relayOver(u)) {
      const over = limit(u, 'relayOverKbps');
      return over === null ? limit(u, 'relayKbps') : over;
    }
    return limit(u, 'relayKbps');
  }
  /** 能不能开新的中继分配（超了月流量、又设了“超了以后 0”就不行） */
  const relayAllowed = (u) => !relayOver(u) || limit(u, 'relayOverKbps') !== 0;

  /** 给账号设档位。days：从现在起多少天，0 = 不过期 */
  function assign(u, planId, days, by) {
    if (planId && !byId(planId)) throw new Error('没有这个档位');
    if (!planId) { delete u.plan; delete u.planUntil; delete u.planBy; return; }
    u.plan = planId;
    u.planUntil = days ? Date.now() + days * 86400e3 : 0;
    u.planBy = str(by, 40);
  }

  /** 给前端看的档位摘要 */
  function info(u) {
    const p = assigned(u);
    return {
      plan: p.id, planName: p.name, planUntil: (u.plan === p.id && u.planUntil) || 0, planBy: (u.plan === p.id && u.planBy) || '',
      exempt: exempt(u), limits: planOf(u).limits, features: planOf(u).features,
      usage: usageOf(u.id), relayOver: relayOver(u), relayKbps: relayKbps(u),
    };
  }
  const visible = (u) => data.plans.filter((p) => !p.hidden || (u && (u.role === 'admin' || u.plan === p.id)));

  return {
    planOf, assigned, limit, exempt, usageOf, addUsage, flush, daily, platform, relayOver, relayKbps, relayAllowed, assign, info, visible,
    byId, defPlan,
    setPlans(list) { data.plans = normPlans(list); save(); return data.plans; },
  };
}

/** 令牌桶：按 kbps 放行字节，桶深 250 毫秒（至少 32 KB），超出的包丢掉——走中继的是 UDP，WebRTC 的拥塞控制会自己降码率 */
class Bucket {
  constructor() { this.tokens = 0; this.at = 0; this.kbps = null; }
  take(bytes, kbps, now = Date.now()) {
    if (kbps === null || kbps === undefined) return true;
    const rate = (kbps * 1000) / 8; // 字节 / 秒
    const cap = Math.max(32 * 1024, rate / 4);
    if (this.kbps !== kbps) { this.kbps = kbps; this.tokens = cap; this.at = now; }
    this.tokens = Math.min(cap, this.tokens + ((now - this.at) / 1000) * rate);
    this.at = now;
    if (this.tokens < bytes) return false;
    this.tokens -= bytes;
    return true;
  }
}

module.exports = { create, normPlan, normPlans, DEFAULT_PLANS, LIMITS, FEATURES, UNLIMITED, Bucket, monthKey, dayKey };
