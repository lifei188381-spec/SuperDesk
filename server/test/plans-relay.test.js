// 中继按档位限速、计量（server/index.js 的“中继按档位计量、限速”）：用一个最小的 TURN 客户端在内置中继上开分配，
// 让对端往中继地址灌数据，看收到的量是否被限在档位的带宽里；升档后立刻放开；用量记到控制端账号上
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const dgram = require('node:dgram');
const { spawn } = require('node:child_process');
const WebSocket = require('ws');

const MAGIC = 0x2112a442;
function attr(type, val) {
  const pad = (4 - (val.length % 4)) % 4;
  const h = Buffer.alloc(4);
  h.writeUInt16BE(type, 0);
  h.writeUInt16BE(val.length, 2);
  return Buffer.concat([h, val, Buffer.alloc(pad)]);
}
function xorAddr(ip, port) {
  const b = Buffer.alloc(8);
  b[1] = 1;
  b.writeUInt16BE(port ^ (MAGIC >>> 16), 2);
  ip.split('.').forEach((x, i) => (b[4 + i] = Number(x) ^ ((MAGIC >>> (24 - 8 * i)) & 255)));
  return b;
}
function readAddr(v) {
  const port = v.readUInt16BE(2) ^ (MAGIC >>> 16);
  const ip = [0, 1, 2, 3].map((i) => v[4 + i] ^ ((MAGIC >>> (24 - 8 * i)) & 255)).join('.');
  return { ip, port };
}
/** 拼一条 STUN 消息；key 给了就加 MESSAGE-INTEGRITY */
function msg(type, attrs, key) {
  const tid = crypto.randomBytes(12);
  let body = Buffer.concat(attrs);
  const head = (len) => { const h = Buffer.alloc(20); h.writeUInt16BE(type, 0); h.writeUInt16BE(len, 2); h.writeUInt32BE(MAGIC, 4); tid.copy(h, 8); return h; };
  if (key) {
    const mi = crypto.createHmac('sha1', key).update(Buffer.concat([head(body.length + 24), body])).digest();
    body = Buffer.concat([body, attr(0x0008, mi)]);
  }
  return Buffer.concat([head(body.length), body]);
}
function parse(buf) {
  const out = { type: buf.readUInt16BE(0), attrs: {} };
  for (let o = 20; o + 4 <= buf.length;) {
    const t = buf.readUInt16BE(o), l = buf.readUInt16BE(o + 2);
    out.attrs[t] = buf.subarray(o + 4, o + 4 + l);
    o += 4 + l + ((4 - (l % 4)) % 4);
  }
  return out;
}

/** 在中继上开一个分配，给 peer 建权限。返回 { sock, relay, received() } */
async function allocate(port, username, password, peerPort) {
  const sock = dgram.createSocket('udp4');
  await new Promise((r) => sock.bind(0, '127.0.0.1', r));
  const ask = (buf) => new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error('中继没回')), 3000);
    sock.once('message', (m) => { clearTimeout(t); resolve(parse(m)); });
    sock.send(buf, port, '127.0.0.1');
  });
  const transport = attr(0x0019, Buffer.from([17, 0, 0, 0]));
  const first = await ask(msg(0x0003, [transport]));
  assert.strictEqual(first.type, 0x0113, '第一次应当要求认证');
  const realm = first.attrs[0x0014], nonce = first.attrs[0x0015];
  const key = crypto.createHash('md5').update(`${username}:${realm}:${password}`).digest();
  const auth = [attr(0x0006, Buffer.from(username)), attr(0x0014, realm), attr(0x0015, nonce)];
  const ok = await ask(msg(0x0003, [transport, ...auth], key));
  if (ok.type !== 0x0103) return { refused: true, sock };
  const relay = readAddr(ok.attrs[0x0016]);
  const perm = await ask(msg(0x0008, [attr(0x0012, xorAddr('127.0.0.1', peerPort)), ...auth], key));
  assert.strictEqual(perm.type, 0x0108, '建权限失败');
  let bytes = 0;
  sock.on('message', (m) => { const p = parse(m); if (p.type === 0x0017 && p.attrs[0x0013]) bytes += p.attrs[0x0013].length; });
  return { sock, relay, received: () => bytes, reset: () => (bytes = 0) };
}
/** 对端在 ms 毫秒里以远超限速的速度往中继地址灌数据 */
async function blast(peer, relay, ms) {
  const pkt = Buffer.alloc(1000, 7);
  const end = Date.now() + ms;
  while (Date.now() < end) {
    for (let i = 0; i < 50; i++) peer.send(pkt, relay.port, relay.ip);
    await new Promise((r) => setTimeout(r, 10));
  }
  await new Promise((r) => setTimeout(r, 300));
}

async function startServer() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-relay-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  const turnPort = 40000 + Math.floor(Math.random() * 5000);
  const minPort = 46000 + Math.floor(Math.random() * 3000);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({
    turn: { enabled: true, port: turnPort, minPort, maxPort: minPort + 20, externalIp: '127.0.0.1', extraStun: [], v6Stun: [] },
    telemetry: { enabled: false },
  }));
  const env = { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_PORT: String(port) };
  const proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = '';
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
    const on = (b) => { out += b; if (/\[SuperDesk\]/.test(out) && /\[TURN\] 已启动/.test(out)) { clearTimeout(timer); resolve(); } };
    proc.stdout.on('data', on);
    proc.stderr.on('data', on);
  });
  return {
    ws: `ws://127.0.0.1:${port}/ws`, base: `http://127.0.0.1:${port}`, turnPort, pw: (/网页登录初始密码\s*:\s*(\S+)/.exec(out) || [])[1],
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
  let n = 0;
  w.call = async (type, args = {}) => {
    const rid = 'r' + ++n;
    w.send(JSON.stringify({ type, rid, ...args }));
    const m = await w.next((x) => x.type === 'reply' && x.rid === rid);
    if (!m.ok) throw new Error(m.error);
    return m.data;
  };
  return new Promise((r, j) => { w.on('open', () => r(w)); w.on('error', j); });
}
async function client(s, username, password) {
  const login = await (await fetch(s.base + '/api/login', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username, password }) })).json();
  const c = await sock(s.ws);
  c.send(JSON.stringify({ type: 'auth', token: login.token }));
  c.ok = await c.next((m) => m.type === 'ok');
  return c;
}

test('中继：按控制端档位限速、升档立刻放开、用量记到账号、同时走中继的连接数', async () => {
  const s = await startServer();
  const closers = [];
  try {
    const admin = await client(s, 'admin', s.pw);
    closers.push(() => admin.close());
    const g = await admin.call('plans-get');
    // 免费档 800 kbps（100 KB/s），同时 1 条；个人档不限
    await admin.call('plans-set', {
      plans: g.plans.map((p) => (p.id === 'free' ? { ...p, limits: { ...p.limits, relayKbps: 800, relaySessions: 1 } } : p.id === 'pro' ? { ...p, limits: { ...p.limits, relayKbps: null } } : p)),
    });
    const bob = await admin.call('user-add', { name: 'bob', password: 'bob-pass-123' });
    const b = await client(s, 'bob', 'bob-pass-123');
    closers.push(() => b.close());
    const cred = b.ok.ice.find((x) => x.username && x.urls.includes(':' + s.turnPort));
    assert.ok(cred, '应当下发内置中继的凭证');

    const peer = dgram.createSocket('udp4');
    await new Promise((r) => peer.bind(0, '127.0.0.1', r));
    closers.push(() => peer.close());
    const a = await allocate(s.turnPort, cred.username, cred.credential, peer.address().port);
    closers.push(() => a.sock.close());
    assert.ok(!a.refused, '第一条中继应当开得出来');

    // 1.5 秒灌约 5 MB：免费档应当只收到 32 KB（桶深）+ 100 KB/s × 1.5 秒左右
    await blast(peer, a.relay, 1500);
    const slow = a.received();
    assert.ok(slow > 50e3 && slow < 300e3, `免费档应当被限速，实际收到 ${slow} 字节`);

    // 第二条：这一条正在用（3 秒里过了 16 KB），免费档同时只能 1 条
    const a2 = await allocate(s.turnPort, cred.username, cred.credential, peer.address().port);
    closers.push(() => a2.sock.close());
    assert.ok(a2.refused, '同时走中继的连接满了，第二条应当被拒');

    // 升到个人档（不限速）：3 秒内按新档位重算
    await admin.call('plan-assign', { id: bob.id, plan: 'pro' });
    await new Promise((r) => setTimeout(r, 3200));
    a.reset();
    await blast(peer, a.relay, 1500);
    const fast = a.received();
    assert.ok(fast > slow * 3, `升档后应当明显变快：之前 ${slow}，之后 ${fast}`);

    // 用量记在 bob 名下
    const info = await b.call('plan-info');
    assert.ok(info.usage.relay >= slow + fast, `用量应当记到控制端账号：${info.usage.relay}`);

    // 个人流量统计：按天、今天有量、看得到自己正在用的中继
    const mine = await b.call('usage-mine', { days: 7 });
    assert.strictEqual(mine.daily.length, 7);
    assert.ok(mine.daily[6].relay >= slow + fast);
    assert.ok(mine.live.some((x) => x.uid === bob.id && x.total > 0));
    // 平台统计：普通账号看不了；管理员看到合计、排行和实时连接
    await assert.rejects(b.call('usage-platform'), /管理员/);
    const plat = await admin.call('usage-platform', { days: 7 });
    assert.ok(plat.total >= slow + fast && plat.today >= slow + fast);
    assert.strictEqual(plat.users[0].name, 'bob');
    assert.ok(plat.live.some((x) => x.uid === bob.id && x.name === 'bob'));
  } finally {
    for (const f of closers.reverse()) try { f(); } catch {}
    await s.stop();
  }
});
