// 访客的验证码 / 访问密码不经服务器核对（docs/protocol.md 第 3.6 节）：web/pair.js 的 guest，和服务器的转交、放行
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
    window: win, crypto: crypto.webcrypto, TextEncoder, Uint8Array, BigInt, Array, JSON, String, Number, Error,
    atob: (s) => Buffer.from(s, 'base64').toString('binary'), btoa: (s) => Buffer.from(s, 'binary').toString('base64'),
    localStorage: { getItem: () => null, setItem() {} },
  };
  const web = path.join(__dirname, '../../web');
  vm.runInNewContext(fs.readFileSync(path.join(web, 'identity.js'), 'utf8') + fs.readFileSync(path.join(web, 'pair.js'), 'utf8'), ctx);
  return win.SDPAIR;
}
const sha = (s) => crypto.createHash('sha256').update(s).digest('hex');
const CTL = 'C'.repeat(43), DEV = 'D'.repeat(43), ID = '987654321';

// 设备一侧（和被控端 native/src/access.rs 的 pake 同样的步骤），seen 里记下它见过的每条消息
function device(P, { code, salt, fixed, kinds }, seen = []) {
  const expect = new Map();
  return async (d) => {
    seen.push(d);
    if (d.step === 0) return { v: 1, k: 'guest', step: 0, sid: d.sid, kinds, salt: kinds.includes('fixed') ? salt : '' };
    if (d.step === 1) {
      if (!kinds.includes(d.kind)) return { v: 1, k: 'guest', sid: d.sid, err: '不认这种密码' };
      const secret = d.kind === 'temp' ? 't:' + code : 'f:' + sha(`superdesk-access|${salt}|${fixed}`);
      const r = await P.respondAs('guest', secret, ID, DEV, d);
      expect.set(d.sid, r.expect);
      return { ...r.msg, k: 'guest' };
    }
    if (d.step === 3) return expect.get(d.sid) === d.mac ? { v: 1, k: 'guest', step: 4, sid: d.sid, ok: true, ttl: 60 } : { v: 1, k: 'guest', sid: d.sid, err: '验证码或访问密码不对' };
    return { v: 1, k: 'guest', sid: d.sid, err: '消息格式不对' };
  };
}

test('对照样例（与被控端 pake.rs 的 guest_matches_web 一致）', async () => {
  const P = load();
  const secret = 'f:' + sha('superdesk-access|salty|open sesame');
  const b = await P.beginAs('guest', secret, ID, CTL, 7n, 'AAECAwQFBgcICQoLDA0ODw');
  const r = await P.respondAs('guest', secret, ID, DEV, b.msg, 11n);
  const a = await P.answer(b.st, r.msg);
  assert.deepStrictEqual([b.msg.y, r.msg.y, r.msg.mac, a.msg.mac], ['6HSpLQsHBICMaT_Vfr43Y-QD6Sbyf7B1qXrcUynw3Bc', 'JJcp4L_F7M9QDcGdkeWnLDyujmxfDu_-d6OvzG_7Zjs', 'NtofWz0UsomtrpYZzapuVlGiU3EcyHb5AXfUgPcpqFQ', 'dsUiI4FyyhM6fmXyNyFtRPNc9-5nPBO-IF2I-AOGWvw']);
});

test('验证码、固定密码都能核对上；消息里没有密码本身', async () => {
  const P = load(), seen = [];
  const both = device(P, { code: '424242', salt: 'salty', fixed: 'open sesame', kinds: ['temp', 'fixed'] }, seen);
  assert.strictEqual(await P.guest(ID, '424 242', CTL, both), 'ok');
  assert.strictEqual(await P.guest(ID, ' open sesame ', CTL, both), 'ok', '首尾空格不算');
  const wire = JSON.stringify(seen);
  assert.ok(!wire.includes('424242') && !wire.includes('open sesame') && !wire.includes(sha('superdesk-access|salty|open sesame')), '转交的消息里不能出现密码或它的哈希');
  // 固定密码正好是 6 位数字：先当验证码试，不对再当固定密码
  const digits = device(P, { code: '111111', salt: 's', fixed: '654321', kinds: ['temp', 'fixed'] }, seen);
  assert.strictEqual(await P.guest(ID, '654321', CTL, digits), 'ok');
});

test('密码不对、设备不认这种密码、设备公钥被换：都核对不上', async () => {
  const P = load();
  const temp = device(P, { code: '424242', kinds: ['temp'] });
  await assert.rejects(P.guest(ID, '111111', CTL, temp), /不对/);
  await assert.rejects(P.guest(ID, 'not-digits', CTL, temp), /只认 6 位数字/);
  await assert.rejects(P.guest(ID, '424242', CTL, device(P, { kinds: [] })), /没有可用的验证方式/);
  // 中间人把设备公钥换成自己的：确认码对不上
  const mitm = async (d) => { const r = await temp(d); return r.dev ? { ...r, dev: 'E'.repeat(43) } : r; };
  await assert.rejects(P.guest(ID, '424242', CTL, mitm), /不对/);
  // 配对那一套算出来的应答不能当访客的用
  const cross = async (d) => (d.step === 1 ? { ...(await P.respond(ID, '424242', DEV, d)).msg, k: 'guest' } : temp(d));
  await assert.rejects(P.guest(ID, '424242', CTL, cross), /不对/);
  // 设备太旧：告诉调用方，由它决定退不退回老办法
  assert.strictEqual(await P.guest(ID, '424242', CTL, async (d) => ({ v: 1, k: 'guest', sid: d.sid, err: '太旧', code: 'nogp' })), 'nogp');
});

// ---------- 服务器 ----------
async function startServer() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-guest-'));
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
const login = async (s, username, password) => (await (await fetch(`${s.base}/api/login`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username, password }) })).json()).token;

test('服务器：所有连接都要先和设备核对密码（同账号、管理员也一样），核对过的连接请求不带密码；老设备连不了', async () => {
  const s = await startServer();
  const P = load();
  const socks = [];
  try {
    // 新设备报 gpake1，老设备不报
    const host = await sock(s.ws);
    socks.push(host);
    host.put({ type: 'host', key: s.hostKey, id: ID, secret: 'x'.repeat(24), name: '新机器', version: '0.12.90', caps: ['pair1', 'gpake1'] });
    await host.next((m) => m.type === 'ok');
    const old = await sock(s.ws);
    socks.push(old);
    old.put({ type: 'host', key: s.hostKey, id: '123123123', secret: 'y'.repeat(24), name: '老机器', version: '0.12.70', caps: ['pair1'] });
    await old.next((m) => m.type === 'ok');
    const seen = [];
    const dev = device(P, { code: '424242', kinds: ['temp'] }, seen);
    host.on('message', async (b) => {
      const m = JSON.parse(b);
      if (m.type === 'pair') host.put({ type: 'pair', to: m.from, data: await dev(m.data) });
    });

    // 管理员建一个普通账号：它对这两台设备都没有权限，是“访客”
    const admin = await sock(s.ws);
    socks.push(admin);
    admin.put({ type: 'auth', token: await login(s, 'admin', s.pw) });
    await admin.next((m) => m.type === 'ok');
    admin.put({ type: 'user-add', rid: 'u1', name: 'visitor', password: 'visitor-pass-1' });
    assert.strictEqual((await admin.next((m) => m.type === 'reply' && m.rid === 'u1')).ok, true);
    const c = await sock(s.ws);
    socks.push(c);
    c.put({ type: 'auth', token: await login(s, 'visitor', 'visitor-pass-1') });
    await c.next((m) => m.type === 'ok');

    // 不带密码也没核对过：服务器要密码，并说这台设备能不经服务器核对
    c.put({ type: 'connect', device: ID, opts: {} });
    const need = await c.next((m) => m.type === 'error');
    assert.deepStrictEqual([need.code, need.gp], ['need-pass', true]);

    // 和设备核对：服务器原样转交，自己看不到密码
    const ask = async (data) => { c.put({ type: 'pair', device: ID, data }); return (await c.next((m) => m.type === 'pair' && m.data.sid === data.sid)).data; };
    assert.strictEqual(await P.guest(ID, '424242', CTL, ask), 'ok');
    assert.ok(seen.length >= 3 && !JSON.stringify(seen).includes('424242'));

    // 核对过的连接请求：设备收到的会话里有 gp、没有密码（放不放行由设备凭通行票定）
    c.put({ type: 'connect', device: ID, opts: {}, gp: true, pass: 'should-not-travel' });
    const sess = await host.next((m) => m.type === 'session');
    assert.deepStrictEqual([sess.guest, sess.gp, sess.pass], [true, true, undefined]);
    await c.next((m) => m.type === 'session');

    // 短码配对已经停用：不是 guest 的配对消息一律不转交
    c.put({ type: 'pair', device: ID, data: { v: 1, step: 1, sid: 'p1', ctl: CTL, y: 'x' } });
    assert.match((await c.next((m) => m.type === 'pair' && m.data.sid === 'p1')).data.err, /停用/);

    // 管理员（能管这台设备）也要核对：不带 gp 要密码；转给设备的核对消息带 acct，会话里没有 guest
    admin.put({ type: 'connect', device: ID, opts: {} });
    const need3 = await admin.next((m) => m.type === 'error');
    assert.deepStrictEqual([need3.code, need3.gp], ['need-pass', true]);
    const acct = [];
    host.on('message', (b) => { const m = JSON.parse(b); if (m.type === 'pair') acct.push(m.acct); });
    const askA = async (data) => { admin.put({ type: 'pair', device: ID, data }); return (await admin.next((m) => m.type === 'pair' && m.data.sid === data.sid)).data; };
    assert.strictEqual(await P.guest(ID, '424242', CTL, askA), 'ok');
    assert.ok(acct.length && acct.every((x) => x === true));
    admin.put({ type: 'connect', device: ID, opts: {}, gp: true });
    const sess3 = await host.next((m) => m.type === 'session');
    assert.deepStrictEqual([sess3.guest, sess3.gp, sess3.pass], [undefined, true, undefined]);

    // 老设备：核对消息不转交、给出 nogp；连接请求不管带什么都回绝（不再把密码经服务器带过去）
    c.put({ type: 'pair', device: '123123123', data: { v: 1, k: 'guest', step: 0, sid: 'o1' } });
    assert.strictEqual((await c.next((m) => m.type === 'pair' && m.data.sid === 'o1')).data.code, 'nogp');
    c.put({ type: 'connect', device: '123123123', opts: {}, pass: '424242' });
    assert.match((await c.next((m) => m.type === 'error')).message, /版本太旧/);
  } finally {
    for (const w of socks) try { w.close(); } catch {}
    s.stop();
  }
});
