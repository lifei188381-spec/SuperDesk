// 档位模板（server/plans.js）：档位表的校验、账号挂档位、用量和超额、令牌桶；以及服务器上的管理接口和限额执行
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn } = require('node:child_process');
const WebSocket = require('ws');
const P = require('../plans');

const fresh = () => { const data = { users: [] }; return { data, plans: P.create(data, () => {}) }; };

test('档位表：默认值、校验、默认档唯一', () => {
  const { data, plans } = fresh();
  assert.deepStrictEqual(data.plans.map((p) => p.id), ['free', 'pro', 'max', 'team']);
  assert.strictEqual(plans.defPlan().id, 'free');
  assert.throws(() => P.normPlans([]), /至少要有一个/);
  assert.throws(() => P.normPlans([{ id: 'a', name: 'A' }]), /有且只有一个默认/);
  assert.throws(() => P.normPlans([{ id: 'a', name: 'A', default: true }, { id: 'a', name: 'B' }]), /重复/);
  assert.throws(() => P.normPlans([{ id: 'A!', name: 'A', default: true }]), /小写字母/);
  assert.throws(() => P.normPlans([{ id: 'a', name: 'A', default: true, limits: { relayKbps: -1 } }]), /不小于 0/);
  assert.throws(() => P.normPlans([{ id: 'a', name: 'A', default: true, hidden: true }]), /不能隐藏/);
  // 空串 / null = 不限；不认识的字段和功能丢掉
  const [p] = P.normPlans([{ id: 'a', name: 'A', default: true, limits: { relayKbps: '', devices: '5', bogus: 1 }, features: ['team', 'nope'] }]);
  assert.deepStrictEqual(p.limits, { devices: 5 });
  assert.deepStrictEqual(p.features, ['team']);
  // data.json 里的档位表坏了：换回默认值
  const bad = { plans: [{ id: 'x' }] };
  P.create(bad, () => {});
  assert.strictEqual(bad.plans.length, 4);
});

test('账号挂档位：到期回默认档、管理员豁免、超额降速', () => {
  const { data, plans } = fresh();
  const u = { id: 'u1', role: 'user' };
  const admin = { id: 'u0', role: 'admin' };
  assert.strictEqual(plans.planOf(u).id, 'free');
  assert.strictEqual(plans.limit(u, 'relayKbps'), 3000);
  assert.strictEqual(plans.limit(admin, 'relayKbps'), null);
  data.planCfg.adminExempt = false;
  assert.strictEqual(plans.limit(admin, 'relayKbps'), 3000);
  plans.assign(u, 'pro', 30, 'test');
  assert.strictEqual(plans.planOf(u).id, 'pro');
  u.planUntil = Date.now() - 1;
  assert.strictEqual(plans.planOf(u).id, 'free');
  assert.throws(() => plans.assign(u, 'nope', 0), /没有这个档位/);
  plans.assign(u, '', 0);
  assert.strictEqual(u.plan, undefined);
  // 免费档 10 GB：用超了换成 1 Mbps，仍然能开中继
  plans.addUsage('u1', 'relay', 11e9);
  assert.strictEqual(plans.relayOver(u), true);
  assert.strictEqual(plans.relayKbps(u), 1000);
  assert.strictEqual(plans.relayAllowed(u), true);
  // 用量落盘后照样算
  plans.flush();
  assert.strictEqual(data.usage[P.monthKey()].u1.relay, 11e9);
  assert.strictEqual(plans.usageOf('u1').relay, 11e9);
  // “超了以后 0”：不再开新的中继
  data.plans[0].limits.relayOverKbps = 0;
  assert.strictEqual(plans.relayAllowed(u), false);
  // 没有账号（免登录、对不上会话的设备侧分配）按默认档
  assert.strictEqual(plans.relayKbps(null), 3000);
});

test('令牌桶按 kbps 放行', () => {
  const b = new P.Bucket();
  assert.strictEqual(b.take(1e9, null), true); // 不限
  const t = 1000000;
  // 8000 kbps = 1 MB/s，桶深 250 毫秒 = 250 KB
  assert.strictEqual(b.take(200e3, 8000, t), true);
  assert.strictEqual(b.take(100e3, 8000, t), false);
  assert.strictEqual(b.take(100e3, 8000, t + 100), true); // 过了 100 毫秒补了 100 KB
});

// ---------- 服务器上的接口和限额 ----------
async function startServer() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-plan-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ turn: { enabled: false, extra: ['turn:relay.example.com:3478'] }, telemetry: { enabled: false } }));
  const env = { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_PORT: String(port) };
  const proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = '';
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
    const on = (b) => { out += b; if (/\[SuperDesk\]/.test(out)) { clearTimeout(timer); resolve(); } };
    proc.stdout.on('data', on);
    proc.stderr.on('data', on);
  });
  const read = () => JSON.parse(fs.readFileSync(path.join(dir, 'data.json'), 'utf8'));
  return {
    base: `http://127.0.0.1:${port}`, ws: `ws://127.0.0.1:${port}/ws`, pw: (/网页登录初始密码\s*:\s*(\S+)/.exec(out) || [])[1], hostKey: read().hostKey, read,
    stop: () => new Promise((r) => { proc.on('exit', () => { fs.rmSync(dir, { recursive: true, force: true }); r(); }); proc.kill(); }),
  };
}
function sock(url) {
  const w = new WebSocket(url), queue = [], waiters = [];
  w.on('message', (b) => { const m = JSON.parse(b); const i = waiters.findIndex((x) => x.f(m)); if (i >= 0) waiters.splice(i, 1)[0].r(m); else queue.push(m); });
  w.next = (f, ms = 5000) => new Promise((r, j) => {
    const i = queue.findIndex(f);
    if (i >= 0) return r(queue.splice(i, 1)[0]);
    const x = { f, r };
    waiters.push(x);
    setTimeout(() => { const k = waiters.indexOf(x); if (k >= 0) { waiters.splice(k, 1); j(new Error('等不到消息')); } }, ms);
  });
  w.put = (o) => w.send(JSON.stringify(o));
  let n = 0;
  // 带回执的请求：成功返回 data，失败抛出服务器给的错误
  w.call = async (type, args = {}) => {
    const rid = 'r' + ++n;
    w.put({ type, rid, ...args });
    const m = await w.next((x) => x.type === 'reply' && x.rid === rid);
    if (!m.ok) throw new Error(m.error);
    return m.data;
  };
  return new Promise((r, j) => { w.on('open', () => r(w)); w.on('error', j); });
}
const post = async (s, p, body) => (await fetch(s.base + p, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })).json();
async function client(s, username, password) {
  const login = await post(s, '/api/login', { username, password });
  const c = await sock(s.ws);
  c.put({ type: 'auth', token: login.token });
  c.ok = await c.next((m) => m.type === 'ok');
  c.token = login.token;
  return c;
}
async function host(s, id) {
  const h = await sock(s.ws);
  h.put({ type: 'host', key: s.hostKey, id, secret: ('s' + id).repeat(3), name: '机器' + id.slice(-1), version: '0.12.92', caps: ['net1', 'gpake1'], net: true });
  h.ok = await h.next((m) => m.type === 'ok');
  return h;
}

test('服务器：档位管理、兑换码、邀请码带档位、中继凭证标签、设备数和组网限额', async () => {
  const s = await startServer();
  const socks = [];
  try {
    const admin = await client(s, 'admin', s.pw);
    socks.push(admin);
    // 管理员的凭证标签是自己的账号
    assert.match(admin.ok.ice.find((x) => x.username).username, /^\d+:u\.u1$/);

    const g = await admin.call('plans-get');
    assert.deepStrictEqual(g.plans.map((p) => p.id), ['free', 'pro', 'max', 'team']);
    assert.strictEqual(g.cfg.adminExempt, true);
    // 改档位表：免费档组网只给 1 台、设备 1 台
    const list = g.plans.map((p) => (p.id === 'free' ? { ...p, limits: { ...p.limits, meshDevices: 1, devices: 1 } } : p));
    await admin.call('plans-set', { plans: list });
    await assert.rejects(admin.call('plans-set', { plans: list.map((p) => ({ ...p, default: false })) }), /默认档位/);

    // 普通账号：默认免费档
    const bob = await admin.call('user-add', { name: 'bob', password: 'bob-pass-123' });
    const b = await client(s, 'bob', 'bob-pass-123');
    socks.push(b);
    assert.match(b.ok.ice.find((x) => x.username).username, new RegExp(`^\\d+:u\\.${bob.id}$`));
    // 免费档 10 分钟没操作自动暂停画面（控制端在 ok 里拿到）
    assert.strictEqual(b.ok.idlePause, 10);
    let info = await b.call('plan-info');
    assert.strictEqual(info.plan, 'free');
    assert.strictEqual(info.limits.devices, 1);
    assert.ok(info.plans.length >= 4);
    // 普通账号不能改档位
    await assert.rejects(b.call('plans-set', { plans: list }), /管理员/);
    await assert.rejects(b.call('plan-assign', { id: bob.id, plan: 'pro' }), /管理员/);

    // HTTP 取凭证接口：标签同样是账号
    const cred = await (await fetch(s.base + '/api/turn-credential', { headers: { Authorization: 'Bearer ' + b.token } })).json();
    assert.match(cred.username, new RegExp(`:u\\.${bob.id}$`));

    // 设备数：免费档 1 台，第二台认领不了
    const [A, B] = ['200000001', '200000002'];
    const ha = await host(s, A), hb = await host(s, B);
    socks.push(ha, hb);
    assert.match(ha.ok.ice.find((x) => x.username).username, new RegExp(`:d\\.${A}$`));
    await b.call('device-bind', { device: A, secret: ('s' + A).repeat(3) });
    await assert.rejects(b.call('device-bind', { device: B, secret: ('s' + B).repeat(3) }), /档位上限（1 台）/);

    // 管理员把 B 也分给 bob（管理员分配不受限），组网免费档只给 1 台：两台互相看不到
    await admin.call('device-assign', { device: B, owners: [bob.id] });
    await admin.call('device-assign', { device: A, owners: [bob.id] });
    await hb.next((m) => m.type === 'net-peers' && m.list.length === 0);
    // 兑换码开通个人档：组网不限台数，两台互通
    await assert.rejects(admin.call('redeem-add', { plan: 'nope' }), /选一个档位/);
    const r = await admin.call('redeem-add', { plan: 'pro', days: 30, max: 1 });
    await assert.rejects(b.call('redeem', { code: 'RXXXX' }), /无效/);
    info = await b.call('redeem', { code: r.code.toLowerCase() });
    assert.strictEqual(info.plan, 'pro');
    assert.ok(info.planUntil > Date.now() + 29 * 86400e3);
    // 档位变了，暂停时长跟着推过来
    assert.strictEqual((await b.next((m) => m.type === 'plan')).idlePause, 30);
    assert.strictEqual(s.read().users.find((x) => x.id === bob.id).planBy, 'redeem:' + r.code);
    await hb.next((m) => m.type === 'net-peers' && m.list.some((x) => x.id === A));
    // 用过一次就没了
    const carl = await admin.call('user-add', { name: 'carl', password: 'carl-pass-123' });
    const c = await client(s, 'carl', 'carl-pass-123');
    socks.push(c);
    await assert.rejects(c.call('redeem', { code: r.code }), /已用完/);

    // 管理员直接改档位：回默认档，组网又被截断
    await admin.call('plan-assign', { id: bob.id, plan: '' });
    await hb.next((m) => m.type === 'net-peers' && m.list.length === 0);
    const usage = await admin.call('plan-usage');
    assert.strictEqual(usage.find((x) => x.id === carl.id).plan, 'free');

    // 邀请码带档位：注册就是发烧档，7 天
    const inv = await admin.call('invite-add', { plan: 'max', planDays: 7 });
    const reg = await post(s, '/api/register', { username: 'dave', password: 'dave-pass-123', invite: inv.code });
    assert.strictEqual(reg.user.plan, 'max');
    assert.ok(reg.user.planUntil > Date.now() + 6 * 86400e3);
    await assert.rejects(admin.call('invite-add', { plan: 'nope' }), /没有这个档位/);

    // 管理员也受限：组网按免费档（admin 名下没设备，只看设置生效）
    const cfg = await admin.call('plan-cfg', { adminExempt: false });
    assert.strictEqual(cfg.adminExempt, false);
    assert.strictEqual((await admin.call('plan-info')).exempt, false);
  } finally {
    socks.forEach((x) => x.close());
    await s.stop();
  }
});

test('服务器：同一台设备同时连接的控制端按设备主人的档位限', async () => {
  const s = await startServer();
  const socks = [];
  try {
    const admin = await client(s, 'admin', s.pw);
    socks.push(admin);
    const g = await admin.call('plans-get');
    await admin.call('plans-set', { plans: g.plans.map((p) => (p.id === 'free' ? { ...p, limits: { ...p.limits, viewers: 1 } } : p)) });
    const bob = await admin.call('user-add', { name: 'bob', password: 'bob-pass-123' });
    const D = '200000009';
    const h = await host(s, D);
    socks.push(h);
    await admin.call('device-assign', { device: D, owners: [bob.id] });
    const c1 = await client(s, 'admin', s.pw), c2 = await client(s, 'admin', s.pw);
    socks.push(c1, c2);
    c1.put({ type: 'connect', device: D, gp: true });
    await c1.next((m) => m.type === 'session');
    c2.put({ type: 'connect', device: D, gp: true });
    const e = await c2.next((m) => m.type === 'error');
    assert.strictEqual(e.code, 'plan-limit');
    // 隧道不算
    c2.put({ type: 'connect', device: D, gp: true, opts: { tunnel: true } });
    await c2.next((m) => m.type === 'session');
  } finally {
    socks.forEach((x) => x.close());
    await s.stop();
  }
});
