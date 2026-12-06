// 短码配对（docs/protocol.md 第 3.4 节）：web/pair.js 的 ristretto255 / CPace，和服务器对配对消息的转交
const test = require('node:test');
const assert = require('node:assert');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const vm = require('node:vm');
const { spawn } = require('node:child_process');
const WebSocket = require('ws');

function load() {
  const win = {};
  const ctx = {
    window: win, crypto: crypto.webcrypto, TextEncoder, Uint8Array, BigInt, Array, JSON, String, Number,
    atob: (s) => Buffer.from(s, 'base64').toString('binary'), btoa: (s) => Buffer.from(s, 'binary').toString('base64'),
    localStorage: { getItem: () => null, setItem() {} },
  };
  const web = path.join(__dirname, '../../web');
  vm.runInNewContext(fs.readFileSync(path.join(web, 'identity.js'), 'utf8') + fs.readFileSync(path.join(web, 'pair.js'), 'utf8'), ctx);
  return win.SDPAIR;
}
const hex = (u) => Buffer.from(u).toString('hex');

test('ristretto255：RFC 9496 的基点倍数、常数', () => {
  const R = load()._r255, B = R.base();
  // RFC 9496 附录 A.1 的前几项
  const want = ['0000000000000000000000000000000000000000000000000000000000000000',
    'e2f2ae0a6abc4e71a884a961c500515f58e30b6aa582dd8db6a65945e08d2d76',
    '6a493210f7499cd17fecb510ae0cea23a110e8d5b901f8acadd3095c73a3b919',
    '94741f5d5d52755ece4f23f044ee27d5d1ea1e2bd196b462166b16152a9d0259',
    'da80862773358b466ffadfe0b3293ab3d9fd53c5ea6c955358f568322daf6a57'];
  want.forEach((w, i) => assert.strictEqual(hex(R.encode(R.mul(BigInt(i), B))), w, `${i}B`));
  const c = R.consts, P = c.P, m = (x) => ((x % P) + P) % P;
  assert.strictEqual(m(c.SQRT_AD_MINUS_ONE ** 2n), m(-c.D - 1n));
  assert.strictEqual(m(c.INVSQRT_A_MINUS_D ** 2n * (-1n - c.D)), 1n);
  assert.strictEqual(m(1n - c.D * c.D), c.ONE_MINUS_D_SQ);
  assert.strictEqual(m((c.D - 1n) ** 2n), c.D_MINUS_ONE_SQ);
  // 非规范编码（≥ p）、负数编码都要拒
  assert.strictEqual(R.decode(Buffer.from('edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f', 'hex')), null);
  assert.strictEqual(R.decode(Buffer.from('0100000000000000000000000000000000000000000000000000000000000000', 'hex')), null);
});

// 和 native/src/pake.rs 里的对照样例是同一组：两边改了任何一边都要对上
test('CPace 对照样例（与被控端 pake.rs 一致）', async () => {
  const P = load(), ctl = 'C'.repeat(43), dev = 'D'.repeat(43);
  const b = await P.begin('123456789', '123 456', ctl, 0x1234567n, 'AAECAwQFBgcICQoLDA0ODw');
  assert.strictEqual(b.msg.y, 'qDJf1o15jOa6pSczdIgPNZF1mt1w5WG7I4g2KRzQghw');
  const r = await P.respond('123456789', '123456', dev, b.msg, 0x0399172an);
  assert.strictEqual(r.msg.y, 'Inz_2zkZsUYVtjsbNvyyO95PR8KONS3XxWpQ_Ff6EzM');
  assert.strictEqual(r.msg.mac, 'LxdXHvHtVTL44FwDgsCXnR7Rhsaj2svx_UbQlnMTpEU');
  const a = await P.answer(b.st, r.msg);
  assert.strictEqual(a.msg.mac, 'FKM37I1iWaoIXnj5u_Da2xiv8mG54-o4kFsqiTPrVEQ');
  assert.strictEqual(a.msg.mac, r.expect);
  assert.strictEqual(a.dev, dev);
});

test('码不对、设备公钥被换、点不合法：都配不上', async () => {
  const P = load(), ctl = 'C'.repeat(43), dev = 'D'.repeat(43);
  const b = await P.begin('123456789', '111222', ctl);
  await assert.rejects(P.answer(b.st, (await P.respond('123456789', '111223', dev, b.msg)).msg), /配对码不对/);
  // 中间人把应答里的设备公钥换成自己的：确认码对不上
  const r = await P.respond('123456789', '111222', dev, b.msg);
  await assert.rejects(P.answer(b.st, { ...r.msg, dev: 'E'.repeat(43) }), /配对码不对/);
  await assert.rejects(P.answer(b.st, { ...r.msg, y: 'A'.repeat(43) }), /格式不对/);
  await assert.rejects(P.begin('123456789', '12345', ctl), /6 位/);
});

// ---------- 服务器转交 ----------
async function startServer() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-pair-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ turn: { enabled: false }, telemetry: { enabled: false } }));
  const proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env: { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = '';
  const pw = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
    const on = (b) => {
      out += b;
      const m = /网页登录初始密码\s*:\s*(\S+)/.exec(out);
      if (m && /\[SuperDesk\]/.test(out)) { clearTimeout(timer); resolve(m[1]); }
    };
    proc.stdout.on('data', on);
    proc.stderr.on('data', on);
    proc.on('exit', (c) => reject(new Error('服务器退出 ' + c + '：' + out)));
  });
  const hostKey = JSON.parse(fs.readFileSync(path.join(dir, 'data.json'), 'utf8')).hostKey;
  const stop = () => { proc.removeAllListeners('exit'); proc.kill(); fs.rmSync(dir, { recursive: true, force: true }); };
  return { base: `http://127.0.0.1:${port}`, ws: `ws://127.0.0.1:${port}/ws`, pw, hostKey, stop };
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
  return new Promise((r, j) => { w.on('open', () => r(w)); w.on('error', j); });
}

test('服务器把配对消息在控制端和设备之间原样转交，只给自己账号的、认得配对的设备', async () => {
  const s = await startServer();
  const P = load(), D = load();
  const devId = '987654321', devPub = 'D'.repeat(43), CODE = '424242';
  let host, client;
  try {
    // 假被控端：报 pair1 能力，用网页端那一半算法当设备一侧
    host = await sock(s.ws);
    host.put({ type: 'host', key: s.hostKey, id: devId, secret: 'x'.repeat(24), name: '测试机', version: '0.12.80', caps: ['pair1'] });
    await host.next((m) => m.type === 'ok');
    const expect = new Map();
    let who = '';
    host.on('message', async (b) => {
      const m = JSON.parse(b);
      if (m.type !== 'pair') return;
      who = m.who;
      if (m.data.step === 1) {
        const r = await D.respond(devId, CODE, devPub, m.data);
        expect.set(m.data.sid, r.expect);
        host.put({ type: 'pair', to: m.from, data: r.msg });
      } else if (m.data.step === 3) {
        const ok = expect.get(m.data.sid) === m.data.mac;
        host.put({ type: 'pair', to: m.from, data: ok ? { v: 1, step: 4, sid: m.data.sid, ok: true, fp: 'abcd' } : { v: 1, sid: m.data.sid, err: '配对码不对' } });
      }
    });

    const login = await (await fetch(`${s.base}/api/login`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username: 'admin', password: s.pw }) })).json();
    client = await sock(s.ws);
    client.put({ type: 'auth', token: login.token });
    await client.next((m) => m.type === 'ok');

    const b = await P.begin(devId, '424 242', 'C'.repeat(43));
    client.put({ type: 'pair', device: devId, data: b.msg });
    const r2 = await client.next((m) => m.type === 'pair' && m.data.sid === b.msg.sid);
    assert.strictEqual(r2.device, devId);
    const a = await P.answer(b.st, r2.data);
    assert.strictEqual(a.dev, devPub);
    client.put({ type: 'pair', device: devId, data: a.msg });
    const r4 = await client.next((m) => m.type === 'pair' && m.data.sid === b.msg.sid);
    assert.deepStrictEqual([r4.data.ok, r4.data.step], [true, 4]);
    assert.match(who, /^admin（/);

    // 不在线 / 格式不对：服务器直接回错误
    client.put({ type: 'pair', device: '111111111', data: { v: 1, step: 1, sid: 'zz' } });
    assert.match((await client.next((m) => m.type === 'pair' && m.data.sid === 'zz')).data.err, /不在线/);
    client.put({ type: 'pair', device: devId, data: { v: 1, step: 1 } });
    assert.match((await client.next((m) => m.type === 'pair' && m.data.err)).data.err, /格式不对/);

    // 每台设备每分钟 10 轮：已经用了 1 轮，再发 9 轮都转交，第 11 轮被拦
    for (let i = 0; i < 9; i++) client.put({ type: 'pair', device: devId, data: { v: 1, step: 1, sid: 'r' + i, ctl: 'C'.repeat(43), y: b.msg.y } });
    for (let i = 0; i < 9; i++) assert.ok(!(await client.next((m) => m.type === 'pair' && m.data.sid === 'r' + i)).data.err);
    client.put({ type: 'pair', device: devId, data: { v: 1, step: 1, sid: 'r9', ctl: 'C'.repeat(43), y: b.msg.y } });
    assert.match((await client.next((m) => m.type === 'pair' && m.data.sid === 'r9')).data.err, /太频繁/);
  } finally {
    try { host && host.close(); client && client.close(); } catch {}
    s.stop();
  }
});

test('老版本设备（没报 pair1）不转交', async () => {
  const s = await startServer();
  let host, client;
  try {
    host = await sock(s.ws);
    host.put({ type: 'host', key: s.hostKey, id: '123123123', secret: 'y'.repeat(24), name: '老机器', version: '0.12.70', caps: [] });
    await host.next((m) => m.type === 'ok');
    const login = await (await fetch(`${s.base}/api/login`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username: 'admin', password: s.pw }) })).json();
    client = await sock(s.ws);
    client.put({ type: 'auth', token: login.token });
    await client.next((m) => m.type === 'ok');
    client.put({ type: 'pair', device: '123123123', data: { v: 1, step: 1, sid: 'old' } });
    assert.match((await client.next((m) => m.type === 'pair')).data.err, /版本太旧/);
  } finally {
    try { host && host.close(); client && client.close(); } catch {}
    s.stop();
  }
});
