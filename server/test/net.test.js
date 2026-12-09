// 组网（docs/protocol.md 第 9 节）：虚拟 IP 的分配、对端名单的下发、组网信令的转交
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn } = require('node:child_process');
const WebSocket = require('ws');

async function startServer(extra = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-net-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ turn: { enabled: false }, telemetry: { enabled: false }, ...extra }));
  const env = { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_PORT: String(port) };
  let proc;
  const boot = async () => {
    proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '';
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
      const on = (b) => { out += b; if (/\[SuperDesk\]/.test(out)) { clearTimeout(timer); resolve(); } };
      proc.stdout.on('data', on);
      proc.stderr.on('data', on);
      proc.on('exit', (c) => reject(new Error('服务器退出 ' + c + '：' + out)));
    });
    return out;
  };
  const first = await boot();
  const pw = (/网页登录初始密码\s*:\s*(\S+)/.exec(first) || [])[1];
  const read = () => JSON.parse(fs.readFileSync(path.join(dir, 'data.json'), 'utf8'));
  const kill = () => new Promise((r) => { proc.removeAllListeners('exit'); proc.on('exit', r); proc.kill(); });
  return {
    base: `http://127.0.0.1:${port}`, ws: `ws://127.0.0.1:${port}/ws`, pw, hostKey: read().hostKey, read,
    restart: async () => { await kill(); await boot(); },
    stop: async () => { await kill(); fs.rmSync(dir, { recursive: true, force: true }); },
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
  // 一小段时间里确实没有这种消息
  w.none = async (f, ms = 300) => { await new Promise((r) => setTimeout(r, ms)); assert.strictEqual(queue.findIndex(f), -1, '不该收到的消息'); };
  w.put = (o) => w.send(JSON.stringify(o));
  return new Promise((r, j) => { w.on('open', () => r(w)); w.on('error', j); });
}
async function host(s, id, opt = {}) {
  const h = await sock(s.ws);
  h.put({ type: 'host', key: s.hostKey, id, secret: ('s' + id).repeat(3), name: '机器' + id.slice(-1), version: '0.12.92', caps: opt.old ? [] : ['net1'], net: opt.net !== false });
  h.ok = await h.next((m) => m.type === 'ok');
  return h;
}
const peersOf = (h, f) => h.next((m) => m.type === 'net-peers' && f(m.list));

test('分配虚拟 IP、下发对端名单、转交组网信令', async () => {
  const s = await startServer();
  const [A, B, C, OLD] = ['100000001', '100000002', '100000003', '100000004'];
  const socks = [];
  try {
    const a = await host(s, A);
    socks.push(a);
    assert.deepStrictEqual(a.ok.net, { ip: '10.126.0.2', bits: 16 });
    // 只有自己时名单是空的
    assert.deepStrictEqual((await a.next((m) => m.type === 'net-peers')).list, []);

    const b = await host(s, B);
    socks.push(b);
    assert.strictEqual(b.ok.net.ip, '10.126.0.3');
    const la = await peersOf(a, (l) => l.length === 1);
    assert.deepStrictEqual(la.list.map((x) => [x.id, x.ip, x.on]), [[B, '10.126.0.3', true]]);
    const lb = await peersOf(b, (l) => l.some((x) => x.id === A));
    assert.deepStrictEqual(lb.list.map((x) => [x.id, x.ip, x.on, x.name]), [[A, '10.126.0.2', true, '机器1']]);

    // 信令原样转交，带上来源
    a.put({ type: 'net', to: B, data: { k: 'sig', sid: 'n-1', d: { candidate: { candidate: 'x' } } } });
    assert.deepStrictEqual(await b.next((m) => m.type === 'net'), { type: 'net', from: A, data: { k: 'sig', sid: 'n-1', d: { candidate: { candidate: 'x' } } } });
    b.put({ type: 'net', to: A, data: { k: 'want' } });
    assert.deepStrictEqual((await a.next((m) => m.type === 'net')).from, B);

    // 对方不在线 / 自己 / 内容不是对象
    a.put({ type: 'net', to: '999999999', data: { k: 'want' } });
    assert.match((await a.next((m) => m.type === 'net' && m.data.k === 'err')).data.why, /不是可以互通/);
    a.put({ type: 'net', to: B, data: 'x' });
    a.put({ type: 'net', to: B, data: { k: 'sig', big: 'x'.repeat(20000) } });
    await b.none((m) => m.type === 'net');

    // 开关关着的设备：有地址，名单里 on = false，不给它转
    const c = await host(s, C, { net: false });
    socks.push(c);
    assert.strictEqual(c.ok.net.ip, '10.126.0.4');
    assert.strictEqual((await peersOf(a, (l) => l.some((x) => x.id === C))).list.find((x) => x.id === C).on, false);
    a.put({ type: 'net', to: C, data: { k: 'want' } });
    assert.match((await a.next((m) => m.type === 'net' && m.data.k === 'err')).data.why, /对方没开组网/);
    c.put({ type: 'net', to: A, data: { k: 'want' } });
    assert.match((await c.next((m) => m.type === 'net' && m.data.k === 'err')).data.why, /本机没开组网/);
    // 打开开关：别人的名单跟着变，可以转了
    c.put({ type: 'net-on', on: true });
    assert.strictEqual((await peersOf(a, (l) => (l.find((x) => x.id === C) || {}).on === true)).list.length, 2);
    a.put({ type: 'net', to: C, data: { k: 'want' } });
    assert.strictEqual((await c.next((m) => m.type === 'net' && m.data.k === 'want')).from, A);

    // 不认识组网的老设备：不分地址、收不到名单、不出现在别人的名单里
    const o = await host(s, OLD, { old: true });
    socks.push(o);
    assert.strictEqual(o.ok.net, undefined);
    await o.none((m) => m.type === 'net-peers');
    await a.none((m) => m.type === 'net-peers' && m.list.some((x) => x.id === OLD));

    // 归属不同的设备互相看不到：把 C 分给管理员账号，A、B 还是“只归管理员”（没分配）
    const login = await (await fetch(`${s.base}/api/login`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username: 'admin', password: s.pw }) })).json();
    const cl = await sock(s.ws);
    socks.push(cl);
    cl.put({ type: 'auth', token: login.token });
    await cl.next((m) => m.type === 'ok');
    // 控制端的设备列表里带虚拟 IP
    const dl = (await cl.next((m) => m.type === 'devices')).list;
    assert.deepStrictEqual([dl.find((x) => x.id === A).vip, dl.find((x) => x.id === A).netOn], ['10.126.0.2', true]);
    cl.put({ rid: 'r1', type: 'device-assign', device: C, owners: [s.read().users[0].id] });
    assert.strictEqual((await cl.next((m) => m.rid === 'r1')).ok, true);
    assert.deepStrictEqual((await peersOf(a, (l) => !l.some((x) => x.id === C))).list.map((x) => x.id), [B]);
    assert.deepStrictEqual((await peersOf(c, (l) => l.length === 0)).list, []);
    a.put({ type: 'net', to: C, data: { k: 'want' } });
    assert.match((await a.next((m) => m.type === 'net' && m.data.k === 'err')).data.why, /不是可以互通/);

    // B 下线：A 的名单里它还在（地址不变），on 变 false
    b.close();
    assert.strictEqual((await peersOf(a, (l) => (l.find((x) => x.id === B) || {}).on === false)).list.length, 1);

    // 地址持久：服务器重启、设备换个顺序上线，还是原来的地址
    socks.splice(0).forEach((x) => x.close());
    await s.restart();
    const c2 = await host(s, C);
    socks.push(c2);
    assert.strictEqual(c2.ok.net.ip, '10.126.0.4');
    const a2 = await host(s, A);
    socks.push(a2);
    assert.strictEqual(a2.ok.net.ip, '10.126.0.2');
  } finally {
    socks.forEach((x) => x.close());
    await s.stop();
  }
});

test('网段可配；写错了退回默认网段', async () => {
  const s = await startServer({ net: { cidr: '172.29.5.0/24' } });
  const bad = await startServer({ net: { cidr: '8.8.8.8/4' } });
  const socks = [];
  try {
    const a = await host(s, '200000001');
    socks.push(a);
    assert.deepStrictEqual(a.ok.net, { ip: '172.29.5.2', bits: 24 });
    const b = await host(bad, '200000001');
    socks.push(b);
    assert.deepStrictEqual(b.ok.net, { ip: '10.126.0.2', bits: 16 });
  } finally {
    socks.forEach((x) => x.close());
    await s.stop();
    await bad.stop();
  }
});

test('开放网段（子网路由）：只下发合格的网段，跟着开关和 net-on 变', async () => {
  const s = await startServer();
  const [A, B] = ['300000001', '300000002'];
  const socks = [];
  try {
    const a = await sock(s.ws);
    socks.push(a);
    // 注册时就带上开放的网段：不合格的（默认路由、公网、和组网网段重叠、主机位不为 0、前缀太短、不是字符串）都丢掉
    a.put({
      type: 'host', key: s.hostKey, id: A, secret: ('s' + A).repeat(3), name: '网关', version: '0.12.107', caps: ['net1'], net: true,
      subnets: ['192.168.3.0/24', '0.0.0.0/0', '8.8.8.0/24', '10.126.5.0/24', '10.0.0.0/8', '192.168.3.1/24', '172.16.0.0/4', 5, '192.168.3.0/24', '172.20.1.7/32'],
    });
    await a.next((m) => m.type === 'ok');
    const b = await host(s, B);
    socks.push(b);
    const entry = async (f) => (await peersOf(b, (l) => { const x = l.find((y) => y.id === A); return !!x && f(x); })).list.find((y) => y.id === A);
    // 10.0.0.0/8 包住了组网网段 10.126.0.0/16，也算重叠
    assert.deepStrictEqual((await entry(() => true)).subnets, ['192.168.3.0/24', '172.20.1.7/32']);
    // 自己的名单里看不到自己；B 没开放，A 看到的 B 是空的
    assert.deepStrictEqual((await peersOf(a, (l) => l.some((x) => x.id === B))).list.find((x) => x.id === B).subnets, []);

    // 运行中改：net-on 带新的网段
    a.put({ type: 'net-on', on: true, subnets: ['192.168.50.0/24'] });
    assert.deepStrictEqual((await entry((x) => x.subnets[0] === '192.168.50.0/24')).subnets, ['192.168.50.0/24']);
    // 最多 8 个
    a.put({ type: 'net-on', on: true, subnets: Array.from({ length: 12 }, (_, i) => `192.168.${100 + i}.0/24`) });
    assert.strictEqual((await entry((x) => x.subnets.length > 1)).subnets.length, 8);
    a.put({ type: 'net-on', on: true, subnets: ['192.168.50.0/24'] });
    await entry((x) => x.subnets.length === 1);
    // 控制端的设备列表里也带着，和公网出口（pub）一样只给主人看：管理员看没分配归属的设备时没有
    const login = await (await fetch(`${s.base}/api/login`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username: 'admin', password: s.pw }) })).json();
    const cl = await sock(s.ws);
    socks.push(cl);
    cl.put({ type: 'auth', token: login.token });
    await cl.next((m) => m.type === 'ok');
    const da = (await cl.next((m) => m.type === 'devices')).list.find((x) => x.id === A);
    assert.deepStrictEqual([da.subnets, da.pub], [[], '']);
    // 分给管理员账号（B 一起分过去，两台照旧互通）：主人看得到
    const uid = s.read().users[0].id;
    cl.put({ rid: 'own', type: 'device-assign', device: B, owners: [uid] });
    await cl.next((m) => m.rid === 'own');
    cl.put({ rid: 'own2', type: 'device-assign', device: A, owners: [uid] });
    await cl.next((m) => m.rid === 'own2');
    const da2 = (await cl.next((m) => m.type === 'devices' && ((m.list.find((x) => x.id === A) || {}).subnets || []).length > 0)).list.find((x) => x.id === A);
    assert.deepStrictEqual(da2.subnets, ['192.168.50.0/24']);
    // 关组网：网段跟着撤掉（就算消息里还带着）
    a.put({ type: 'net-on', on: false, subnets: ['192.168.50.0/24'] });
    const off = await entry((x) => !x.on);
    assert.deepStrictEqual(off.subnets, []);
    // 再打开、不带 subnets（老设备的写法）：等于没开放
    a.put({ type: 'net-on', on: true });
    // （排在前面的旧名单里 on 也是 true，按“on 且没有网段”等）
    assert.deepStrictEqual((await entry((x) => x.on && !x.subnets.length)).subnets, []);
    // 下线：on = false，网段没了
    a.put({ type: 'net-on', on: true, subnets: ['192.168.3.0/24'] });
    await entry((x) => x.subnets.length === 1);
    a.close();
    assert.deepStrictEqual((await entry((x) => !x.on)).subnets, []);
  } finally {
    socks.forEach((x) => x.close());
    await s.stop();
  }
});
