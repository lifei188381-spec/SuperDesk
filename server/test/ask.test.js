// 当面同意（docs/spec.md 第 3.5 节）：不知道密码的控制端请设备前的人点“接受”。
// 服务器只转交、限流；同意只能由设备本机给，通行票记在设备上，服务器伪造不了，也绕不过密码。
const test = require('node:test');
const assert = require('node:assert');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const vm = require('node:vm');
const { spawn } = require('node:child_process');
const { Controller, Device, identity, access } = require('../../sdk/js');

// 网页端的实现（web/pair.js），和 SDK 的设备一侧对着跑
function loadWeb() {
  const win = {};
  const ctx = {
    window: win, crypto: crypto.webcrypto, TextEncoder, Uint8Array, BigInt, Array, JSON, String, Number, Error, Math, Promise,
    atob: (s) => Buffer.from(s, 'base64').toString('binary'), btoa: (s) => Buffer.from(s, 'binary').toString('base64'),
    localStorage: { getItem: () => null, setItem() {} },
  };
  const web = path.join(__dirname, '../../web');
  vm.runInNewContext(fs.readFileSync(path.join(web, 'identity.js'), 'utf8') + fs.readFileSync(path.join(web, 'pair.js'), 'utf8'), ctx);
  return win.SDPAIR;
}
const sdpOf = (setup) => `v=0\r\no=- ${Date.now()} 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\na=fingerprint:sha-256 ${[...crypto.randomBytes(32)].map((b) => b.toString(16).padStart(2, '0').toUpperCase()).join(':')}\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=setup:${setup}\r\na=mid:0\r\n`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// 一头是 Gate、一头是控制端的直连管道（不经服务器）：ask 发一条等回话，wait 等后到的那一条
function pipe(gate, { acct = false, who = '某人（1.2.3.4）', tamper } = {}) {
  const later = new Map(), early = new Map(), seen = [];
  const reply = (d) => { const f = later.get(d.sid); if (f) { later.delete(d.sid); f(d); } else early.set(d.sid, d); };
  return {
    seen,
    ask: async (d) => { const x = tamper ? tamper(d) : d; seen.push(x); return gate.handle(x, { acct, who, reply }); },
    wait: (sid, ms) => new Promise((ok, fail) => {
      if (early.has(sid)) { const d = early.get(sid); early.delete(sid); return ok(d); }
      later.set(sid, ok);
      setTimeout(() => { if (later.delete(sid)) fail(new Error('等不到')); }, ms).unref();
    }),
  };
}
const gateOf = (o = {}) => { const key = identity.key(); return new access.Gate({ id: '987654321', pub: key.pub, code: '424242', ...o }); };

test('核对码：对照样例（和被控端 native/src/ask.rs 的 matches_js 一致）', async () => {
  const CTL = 'C'.repeat(43), DEV = 'D'.repeat(43);
  const c = access.askCommit('AAECAwQFBgcICQoLDA0ODw', CTL, 'bm9uY2UtY29udHJvbGxlcg');
  const code = access.askCode('AAECAwQFBgcICQoLDA0ODw', CTL, DEV, 'bm9uY2UtY29udHJvbGxlcg', 'bm9uY2UtZGV2aWNlLTAwMQ');
  assert.deepStrictEqual([c, code], ['AS_Q-GwQl3ydVFUV1qKb6LztI48YhmDA-1xOUhJ2aB8', '1222']);
  const P = loadWeb();
  assert.strictEqual(await P.askCommit('AAECAwQFBgcICQoLDA0ODw', CTL, 'bm9uY2UtY29udHJvbGxlcg'), c);
  assert.strictEqual(await P.askCode('AAECAwQFBgcICQoLDA0ODw', CTL, DEV, 'bm9uY2UtY29udHJvbGxlcg', 'bm9uY2UtZGV2aWNlLTAwMQ'), code);
});

test('设备：接受给票（只给发请求的那把公钥，一张票一次会话）；拒绝、没人理、取消都不给', async () => {
  const ctl = identity.key().pub;
  let shown = null, answer = true;
  const g = gateOf({ onAsk: (q) => { shown = q; return Promise.resolve(answer); } });
  // 接受：两边的核对码一样，消息里没有密码
  let p = pipe(g);
  let waitInfo = null;
  const r = await access.request(ctl, p.ask, p.wait, { onWait: (w) => { waitInfo = w; } });
  assert.strictEqual(shown.who, '某人（1.2.3.4）');
  assert.match(r.code, /^\d{4}$/);
  assert.deepStrictEqual([shown.code, waitInfo.code, waitInfo.wait], [r.code, r.code, 60]);
  assert.ok(!JSON.stringify(p.seen).includes('424242'));
  assert.strictEqual(g.take('s1', identity.key().pub), false, '别的公钥没有票');
  assert.strictEqual(g.take('s1', ctl), true);
  assert.strictEqual(g.take('s2', ctl), false, '一张票只管一次会话');
  // 拒绝
  answer = false;
  p = pipe(g);
  await assert.rejects(access.request(ctl, p.ask, p.wait), (e) => e.code === 'denied');
  assert.strictEqual(g.take('s3', ctl), false);
  // 没人理：到点自动拒绝
  const old = access.Gate.ASK_WAIT;
  access.Gate.ASK_WAIT = 0.2;
  try {
    const ended = [];
    const g2 = gateOf({ onAsk: () => new Promise(() => {}), onAskEnd: (sid, why) => ended.push(why) });
    p = pipe(g2);
    await assert.rejects(access.request(ctl, p.ask, async (sid) => { await sleep(300); return p.wait(sid, 1000); }), (e) => e.code === 'timeout');
    assert.deepStrictEqual(ended, ['timeout']);
    assert.strictEqual(g2.take('s4', ctl), false);
  } finally { access.Gate.ASK_WAIT = old; }
  // 对方取消：设备收起询问；之后本机再点“接受”也不给票
  let decide = null;
  const ended = [];
  const g3 = gateOf({ onAsk: () => new Promise((ok) => { decide = ok; }), onAskEnd: (sid, why) => ended.push(why) });
  p = pipe(g3);
  let sid = '';
  const pending = access.request(ctl, p.ask, p.wait, { onWait: (w) => { sid = w.sid; } }).catch((e) => e);
  await sleep(30);
  assert.ok(sid && decide);
  assert.strictEqual(g3.handle(access.requestCancel(sid), {}), null);
  decide(true);
  await sleep(10);
  assert.deepStrictEqual(ended, ['cancel']);
  assert.strictEqual(g3.take('s5', ctl), false);
  void pending;
});

test('设备：没人值守的回 noask；仅同账号的回绝外人；一次只弹一个；被拒几次后不再弹', async () => {
  const ctl = identity.key().pub;
  // 没给 onAsk = 没人值守 / 关了入口：马上回，不挂着等
  let p = pipe(gateOf());
  await assert.rejects(access.request(ctl, p.ask, p.wait), (e) => e.code === 'noask');
  // 仅同账号
  const g = gateOf({ acctOnly: true, onAsk: () => Promise.resolve(true) });
  p = pipe(g, { acct: false });
  await assert.rejects(access.request(ctl, p.ask, p.wait), /只接受同账号/);
  p = pipe(g, { acct: true });
  assert.ok((await access.request(ctl, p.ask, p.wait)).code);
  // 一次只弹一个
  let n = 0;
  const g2 = gateOf({ onAsk: () => { n++; return new Promise(() => {}); } });
  p = pipe(g2);
  void access.request(ctl, p.ask, p.wait).catch(() => {});
  await sleep(30);
  const p2 = pipe(g2);
  await assert.rejects(access.request(identity.key().pub, p2.ask, p2.wait), (e) => e.code === 'busy');
  assert.strictEqual(n, 1);
  // 10 分钟内被拒 3 次：之后一律不弹
  let asked = 0;
  const g3 = gateOf({ onAsk: () => { asked++; return Promise.resolve(false); } });
  for (let i = 0; i < 3; i++) { p = pipe(g3); await assert.rejects(access.request(ctl, p.ask, p.wait), (e) => e.code === 'denied'); }
  p = pipe(g3);
  await assert.rejects(access.request(ctl, p.ask, p.wait), (e) => e.code === 'busy');
  assert.strictEqual(asked, 3);
});

test('中间人（服务器）换不了人：换了控制端公钥，两边的核对码对不上；亮出的随机数和承诺不符，设备不弹', async () => {
  const ctl = identity.key().pub, evil = identity.key().pub;
  let shown = null;
  const g = gateOf({ onAsk: (q) => { shown = q; return Promise.resolve(true); } });
  // 服务器把请求里的公钥换成自己的（承诺是公开算法，它可以用自己的随机数重算一份）
  const en = crypto.randomBytes(16).toString('base64url');
  const p = pipe(g, {
    tamper: (d) => (d.step === 'ask' ? { ...d, ctl: evil, c: access.askCommit(d.sid, evil, en) } : d.step === 'ask-open' ? { ...d, n: en } : d),
  });
  const r = await access.request(ctl, p.ask, p.wait);
  assert.notStrictEqual(shown.code, r.code, '设备弹出的核对码和控制端看到的不一样：人一核对就露馅');
  assert.strictEqual(g.take('s1', ctl), false, '票记在被换进去的那把公钥上，原来的控制端并没有拿到');
  // 只换公钥、不重算承诺：设备直接回绝，不弹
  shown = null;
  const p2 = pipe(g, { tamper: (d) => (d.step === 'ask' ? { ...d, ctl: evil } : d) });
  await assert.rejects(access.request(ctl, p2.ask, p2.wait), /格式不对/);
  assert.strictEqual(shown, null);
});

test('网页端（web/pair.js）和 SDK 的设备一侧能对上', async () => {
  const P = loadWeb(), ctl = identity.key().pub;
  let shown = null, answer = true;
  const g = gateOf({ onAsk: (q) => { shown = q; return Promise.resolve(answer); } });
  let p = pipe(g), waited = null;
  const r = await P.request(ctl, p.ask, p.wait, (w) => { waited = w; });
  assert.strictEqual(r.code, shown.code);
  assert.strictEqual(waited.code, shown.code);
  assert.strictEqual(g.take('s1', ctl), true);
  answer = false;
  p = pipe(g);
  await assert.rejects(P.request(ctl, p.ask, p.wait), (e) => e.code === 'denied');
  // 老设备不认识这一步（回“消息格式不对”，没有 code）：按“不支持”处理
  await assert.rejects(P.request(ctl, async (d) => ({ v: 1, k: 'guest', sid: d.sid, err: '消息格式不对' }), p.wait), (e) => e.code === 'noask');
});

// ---------- 服务器 ----------
async function startServer(open) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-ask-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ turn: { enabled: false }, telemetry: { enabled: false }, ...(open ? { open } : {}) }));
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
  const base = `http://127.0.0.1:${port}`;
  const post = async (p, body, token) => (await fetch(base + p, { method: 'POST', headers: { 'Content-Type': 'application/json', ...(token ? { Authorization: 'Bearer ' + token } : {}) }, body: JSON.stringify(body) })).json();
  const login = async (username, password) => (await post('/api/login', { username, password })).token;
  return { base, ws: `ws://127.0.0.1:${port}/ws`, pw, hostKey, stop, login, dir };
}
// 建一个对设备没有任何权限的普通账号，返回它的令牌
async function visitor(s, name) {
  const admin = await Controller.enter({ ws: s.ws, token: await s.login('admin', s.pw) });
  const done = new Promise((ok) => admin.on('message', (m) => { if (m.type === 'reply' && m.rid === 'u-' + name) ok(m); }));
  admin.send({ type: 'user-add', rid: 'u-' + name, name, password: name + '-pass-1' });
  assert.strictEqual((await done).ok, true);
  admin.close();
  return s.login(name, name + '-pass-1');
}
// 建会话、回签名的 answer，看设备放不放行
async function attempt(c, id) {
  const s = await c.connect(id);
  const offer = await s.next((d) => d.sdp || d.denied, 5000);
  if (offer.denied) return 'denied';
  const sdp = { type: 'answer', sdp: sdpOf('active') };
  s.signal({ sdp, auth: identity.signSdp(c.key, s.sid, sdp) });
  const r = await s.next((d) => d.denied, 800).then(() => 'denied', () => 'accepted');
  s.end();
  return r;
}

test('服务器：请求 → 接受 → 不用密码建会话；拒绝的建不了；记操作记录；没人值守的设备马上回绝', async () => {
  const s = await startServer();
  const open = [];
  try {
    let answer = true, shown = null;
    const dev = new Device({ ws: s.ws, hostKey: s.hostKey, id: '987654321', code: '424242', name: '有人的电脑', onAsk: (q) => { shown = q; return sleep(50).then(() => answer); } });
    dev.on('session', (x) => x.offer({ type: 'offer', sdp: sdpOf('actpass') }));
    await dev.start();
    const lone = new Device({ ws: s.ws, hostKey: s.hostKey, id: '123123123', code: '424242', name: '没人的服务器' });
    await lone.start();
    open.push(dev, lone);
    const c = await Controller.enter({ ws: s.ws, token: await visitor(s, 'visitor') });
    open.push(c);

    // 没票：建不了
    assert.strictEqual(await attempt(c, '987654321'), 'denied');
    // 请求 → 接受
    let seen = null;
    const r = await c.request('987654321', { onWait: (w) => { seen = w; } });
    assert.match(shown.who, /^visitor（/, '设备看到的是服务器说的账号名和来源地址');
    assert.deepStrictEqual([seen.code, shown.code], [r.code, r.code]);
    assert.strictEqual(await attempt(c, '987654321'), 'accepted');
    assert.strictEqual(await attempt(c, '987654321'), 'denied', '一次同意只管一次会话');
    // 请求 → 拒绝
    answer = false;
    await assert.rejects(c.request('987654321'), (e) => e.code === 'denied' && /拒绝/.test(e.message));
    assert.strictEqual(await attempt(c, '987654321'), 'denied');
    // 没人值守的设备（没报 ask1）：服务器直接回，不转给设备
    const t0 = Date.now();
    await assert.rejects(c.request('123123123'), (e) => e.code === 'noask');
    assert.ok(Date.now() - t0 < 1000, '不能挂着等');
    // 操作记录里有“对方同意了”这一笔
    const admin = await Controller.enter({ ws: s.ws, token: await s.login('admin', s.pw) });
    open.push(admin);
    await sleep(100);
    const log = fs.readFileSync(path.join(s.dir, 'audit.log'), 'utf8');
    assert.match(log, /"action":"ask"/);
    assert.ok(!log.includes(r.code), '核对码不进记录');
  } finally { open.forEach((x) => x.close()); s.stop(); }
});

test('服务器：限速（同一账号对同一台设备 10 分钟 3 次）；别的账号不受牵连', async () => {
  const s = await startServer();
  const open = [];
  try {
    let n = 0;
    const dev = new Device({ ws: s.ws, hostKey: s.hostKey, id: '987654321', code: '424242', onAsk: () => { n++; return Promise.resolve(true); } });
    await dev.start();
    const a = await Controller.enter({ ws: s.ws, token: await visitor(s, 'alice') });
    const b = await Controller.enter({ ws: s.ws, token: await visitor(s, 'bob') });
    open.push(dev, a, b);
    for (let i = 0; i < 3; i++) await a.request('987654321');
    await assert.rejects(a.request('987654321'), (e) => e.code === 'busy' && /频繁/.test(e.message));
    assert.strictEqual(n, 3, '超限的请求到不了设备');
    await b.request('987654321');
    assert.strictEqual(n, 4);
  } finally { open.forEach((x) => x.close()); s.stop(); }
});

test('服务器：免登录入口默认不能请求同意（照样能输密码）；open.ask 开了才行', async () => {
  for (const ask of [false, true]) {
    const s = await startServer({ guest: true, ask });
    const open = [];
    try {
      let shown = null;
      const dev = new Device({ ws: s.ws, hostKey: s.hostKey, id: '987654321', code: '424242', onAsk: (q) => { shown = q; return Promise.resolve(true); } });
      dev.on('session', (x) => x.offer({ type: 'offer', sdp: sdpOf('actpass') }));
      await dev.start();
      const c = await Controller.enter({ ws: s.ws });
      open.push(dev, c);
      assert.strictEqual(c.anon, true);
      if (!ask) {
        await assert.rejects(c.request('987654321'), (e) => e.code === 'noask' && /登录/.test(e.message));
        assert.strictEqual(shown, null, '没登录的请求到不了设备');
        await c.verify('987654321', '424242');
        assert.strictEqual(await attempt(c, '987654321'), 'accepted');
      } else {
        await c.request('987654321');
        assert.match(shown.who, /^未登录（/);
        assert.strictEqual(await attempt(c, '987654321'), 'accepted');
      }
    } finally { open.forEach((x) => x.close()); s.stop(); }
  }
});
