// 免登录入口（docs/protocol.md 第 4.1 节）：开关默认关；开了以后没有账号也能凭 设备码 + 密码 连，
// 但拿不到中继和账号下的东西
const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawn } = require('child_process');
const WebSocket = require('ws');

async function startServer(open) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-anon-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ telemetry: { enabled: false }, turn: { enabled: false, extraStun: ['stun.example.org:3478'], extra: ['turn:relay.example.org:3478?transport=udp'] }, ...(open ? { open } : {}) }));
  const proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env: { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = '';
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
    const on = (b) => { out += b; if (/\[SuperDesk\]/.test(out)) { clearTimeout(timer); resolve(); } };
    proc.stdout.on('data', on);
    proc.stderr.on('data', on);
    proc.on('exit', (c) => reject(new Error('服务器退出 ' + c + '：' + out)));
  });
  const hostKey = JSON.parse(fs.readFileSync(path.join(dir, 'data.json'), 'utf8')).hostKey;
  const stop = () => { proc.removeAllListeners('exit'); proc.kill(); fs.rmSync(dir, { recursive: true, force: true }); };
  return { base: `http://127.0.0.1:${port}`, ws: `ws://127.0.0.1:${port}/ws`, hostKey, stop };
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
  w.closed = new Promise((r) => w.on('close', r));
  return new Promise((r, j) => { w.on('open', () => r(w)); w.on('error', j); });
}
const ID = '321654987';

test('默认不开放：免登录的连接被拒，声明里 guest 为 false、不带接入密钥', async () => {
  const s = await startServer();
  try {
    const wk = await (await fetch(`${s.base}/.well-known/superdesk`)).json();
    assert.deepStrictEqual([wk.rendezvous.guest, wk.rendezvous.hostKey], [false, undefined]);
    const c = await sock(s.ws);
    c.put({ type: 'anon' });
    assert.strictEqual((await c.next((m) => m.type === 'denied')).type, 'denied');
    await c.closed;
  } finally { s.stop(); }
});

test('开放以后：免登录能找设备、核对密码、建会话；不给中继，不给账号接口', async () => {
  const s = await startServer({ guest: true, publishKey: true });
  const socks = [];
  try {
    const wk = await (await fetch(`${s.base}/.well-known/superdesk`)).json();
    assert.deepStrictEqual([wk.rendezvous.guest, wk.rendezvous.hostKey], [true, s.hostKey]);

    const host = await sock(s.ws);
    socks.push(host);
    host.put({ type: 'host', key: s.hostKey, id: ID, secret: 'x'.repeat(24), name: '机器', version: '0.12.95', caps: ['gpake1', 'norelay'] });
    const hok = await host.next((m) => m.type === 'ok');
    assert.ok(hok.ice.some((x) => x.username), '设备照常拿到中继');

    const c = await sock(s.ws);
    socks.push(c);
    c.put({ type: 'anon' });
    const ok = await c.next((m) => m.type === 'ok');
    assert.strictEqual(ok.anon, true);
    assert.ok(ok.ice.every((x) => !x.username && /^stun:/.test(String(x.urls))), '只有 STUN，没有带凭证的中继');
    assert.strictEqual(ok.user, undefined);

    // 账号接口一概不理：没有回执，也没有设备列表
    c.put({ type: 'devices', rid: 'r1' });
    c.put({ type: 'user-add', rid: 'r2', name: 'evil', password: 'evil-pass-123' });
    await assert.rejects(c.next((m) => m.type === 'reply' || m.type === 'devices', 600), /等不到/);

    // 没核对过密码：照样要密码
    c.put({ type: 'connect', device: ID, opts: {} });
    assert.strictEqual((await c.next((m) => m.type === 'error')).code, 'need-pass');

    // 核对消息原样转给设备，acct 为 false（不是这台设备的账号）
    c.put({ type: 'pair', device: ID, data: { v: 1, k: 'guest', step: 0, sid: 's1' } });
    const p = await host.next((m) => m.type === 'pair');
    assert.deepStrictEqual([p.acct, p.data.k, /未登录/.test(p.who)], [false, 'guest', true]);
    host.put({ type: 'pair', to: p.from, data: { v: 1, k: 'guest', step: 0, sid: 's1', kinds: ['temp'] } });
    assert.deepStrictEqual((await c.next((m) => m.type === 'pair')).data.kinds, ['temp']);

    // 核对过的连接请求（隧道也行，不查设备簿）：设备收到 guest 会话，信令两边互通
    c.put({ type: 'connect', device: ID, opts: { tunnel: true }, gp: true });
    const hs = await host.next((m) => m.type === 'session');
    assert.deepStrictEqual([hs.guest, hs.gp, hs.opts.tunnel], [true, true, true]);
    const cs = await c.next((m) => m.type === 'session');
    host.put({ type: 'signal', sid: hs.sid, data: { sdp: 'offer' } });
    assert.strictEqual((await c.next((m) => m.type === 'signal')).data.sdp, 'offer');
    c.put({ type: 'signal', sid: cs.sid, data: { sdp: 'answer' } });
    assert.strictEqual((await host.next((m) => m.type === 'signal')).data.sdp, 'answer');

    // 同一个地址最多 8 条免登录连接
    const more = [];
    for (let i = 0; i < 8; i++) { const w = await sock(s.ws); socks.push(w); w.put({ type: 'anon' }); more.push(w); }
    const kinds = await Promise.all(more.map((w) => w.next((m) => m.type === 'ok' || m.type === 'denied').then((m) => m.type)));
    assert.deepStrictEqual([kinds.filter((k) => k === 'ok').length, kinds.filter((k) => k === 'denied').length], [7, 1]);
  } finally { socks.forEach((w) => w.close()); s.stop(); }
});

test('接入密钥默认不要：不带也能挂上来，声明里 openHost 为 true；按来源地址限数量，带对密钥的不受限', async () => {
  const s = await startServer({ hostPerIp: 2 });
  const socks = [];
  const reg = async (id, key) => {
    const h = await sock(s.ws);
    socks.push(h);
    h.put({ type: 'host', ...(key ? { key } : {}), id, secret: ('s' + id).repeat(3), name: '机器', version: '0.12.96', caps: ['gpake1'] });
    return h.next((m) => m.type === 'ok' || m.type === 'denied');
  };
  try {
    const wk = await (await fetch(`${s.base}/.well-known/superdesk`)).json();
    assert.strictEqual(wk.rendezvous.openHost, true);
    assert.strictEqual((await reg('100000001')).type, 'ok');
    assert.strictEqual((await reg('100000002', 'wrong-key')).type, 'ok', '密钥不对也照常接受');
    const m = await reg('100000003');
    assert.deepStrictEqual([m.type, m.reason], ['denied', 'limit']);
    assert.strictEqual((await reg('100000004', s.hostKey)).type, 'ok', '带对密钥的不受数量限制');
    assert.strictEqual((await reg('100000001')).type, 'ok', '已在线的那台重连不算新增');
  } finally { socks.forEach((x) => x.close()); s.stop(); }
});

test('open.host 关掉：只认带对接入密钥的，拒绝时说明原因', async () => {
  const s = await startServer({ host: false });
  const socks = [];
  try {
    const wk = await (await fetch(`${s.base}/.well-known/superdesk`)).json();
    assert.strictEqual(wk.rendezvous.openHost, false);
    const a = await sock(s.ws);
    socks.push(a);
    a.put({ type: 'host', id: '100000001', secret: 'x'.repeat(24), name: '机器', version: '0.12.96', caps: ['gpake1'] });
    const m = await a.next((x) => x.type === 'ok' || x.type === 'denied');
    assert.deepStrictEqual([m.type, m.reason], ['denied', 'key']);
    const b = await sock(s.ws);
    socks.push(b);
    b.put({ type: 'host', key: s.hostKey, id: '100000001', secret: 'x'.repeat(24), name: '机器', version: '0.12.96', caps: ['gpake1'] });
    assert.strictEqual((await b.next((x) => x.type === 'ok' || x.type === 'denied')).type, 'ok');
  } finally { socks.forEach((x) => x.close()); s.stop(); }
});
