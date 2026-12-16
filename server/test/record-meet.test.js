// 会议录制的信令和播放地址（server/meet.js + server/index.js）：只有主持人能开停、所有人收到“录制中”、
// 后进来的在进入前就知道在录、人都走了自动停、“我的录像”只给发起会议的账号看、签名播放地址和分享链接。
// 不过真的音视频（录和合成的实跑在 record.test.js）
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn, spawnSync } = require('node:child_process');
const WebSocket = require('ws');

let skip = false;
try { require.resolve('mediasoup'); } catch { skip = '没装 mediasoup'; }
if (!skip && spawnSync('ffmpeg', ['-version']).status !== 0) skip = '没装 FFmpeg';

async function freeMeetPort(n = 2) {
  const net = require('net');
  const dgram = require('dgram');
  const tryPort = (p) => new Promise((resolve) => {
    const t = net.createServer();
    t.once('error', () => resolve(false));
    t.listen(p, '0.0.0.0', () => {
      const u = dgram.createSocket('udp4');
      u.once('error', () => { t.close(); resolve(false); });
      u.bind(p, '0.0.0.0', () => { u.close(); t.close(() => resolve(true)); });
    });
  });
  for (;;) {
    const base = 10000 + Math.floor(Math.random() * (10000 - n));
    let ok = true;
    for (let i = 0; i < n && ok; i++) ok = await tryPort(base + i);
    if (ok) return base;
  }
}
// dir 给了就接着用（重启服务器）；不删目录，测试最后自己删
async function startServer(dir) {
  const fresh = !dir;
  dir = dir || fs.mkdtempSync(path.join(os.tmpdir(), 'sd-recm-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  if (fresh) fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ turn: { enabled: false }, telemetry: { enabled: false }, meet: { port: await freeMeetPort(), announcedIp: '127.0.0.1' } }));
  const proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env: { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = '';
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
    const on = (b) => { out += b; if (/\[SuperDesk\]/.test(out)) { clearTimeout(timer); resolve(); } };
    proc.stdout.on('data', on);
    proc.stderr.on('data', on);
    proc.on('exit', (c) => reject(new Error('服务器退出 ' + c + '：' + out)));
  });
  const base = `http://127.0.0.1:${port}`;
  if (fresh) {
    const pw = (/网页登录初始密码\s*:\s*(\S+)/.exec(out) || [])[1];
    fs.writeFileSync(path.join(dir, 'pw'), pw);
  }
  const pw = fs.readFileSync(path.join(dir, 'pw'), 'utf8');
  const token = (await (await fetch(base + '/api/login', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username: 'admin', password: pw }) })).json()).token;
  const stop = () => new Promise((r) => { proc.removeAllListeners('exit'); proc.on('exit', r); proc.kill(); });
  return { dir, base, ws: `ws://127.0.0.1:${port}/meet`, token, stop };
}
function peer(url) {
  const w = new WebSocket(url), queue = [], waiters = [];
  w.on('message', (b) => { const m = JSON.parse(b); const i = waiters.findIndex((x) => x.f(m)); if (i >= 0) waiters.splice(i, 1)[0].r(m); else queue.push(m); });
  w.next = (f, ms = 5000) => new Promise((r, j) => {
    const at = new Error('等不到消息');
    const i = queue.findIndex(f);
    if (i >= 0) return r(queue.splice(i, 1)[0]);
    const x = { f, r };
    waiters.push(x);
    setTimeout(() => { const k = waiters.indexOf(x); if (k >= 0) { waiters.splice(k, 1); at.message += '，队列里有 ' + JSON.stringify(queue).slice(0, 300); j(at); } }, ms);
  });
  w.ev = (name, ms) => w.next((m) => m.ev === name, ms);
  let n = 0;
  w.call = async (type, args = {}) => {
    const rid = ++n;
    w.send(JSON.stringify({ type, rid, ...args }));
    const m = await w.next((x) => x.rid === rid);
    if (!m.ok) throw new Error(m.error);
    return m.data;
  };
  return new Promise((r, j) => { w.on('open', () => r(w)); w.on('error', j); });
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const OPUS = { codecs: [{ mimeType: 'audio/opus', payloadType: 111, clockRate: 48000, channels: 2, parameters: {} }], headerExtensions: [], encodings: [{ ssrc: 11111111 }], rtcp: { cname: 'test' } };
const VP8 = { codecs: [{ mimeType: 'video/VP8', payloadType: 96, clockRate: 90000, parameters: {} }], headerExtensions: [], encodings: [{ ssrc: 22222222 }], rtcp: { cname: 'test' } };

test('录制信令：只有主持人能开停、所有人收到、进入前就知道在录、人走光了自动停、我的录像只给发起账号', { skip, timeout: 120000 }, async () => {
  let s = await startServer();
  const socks = [];
  const open = async () => { const p = await peer(s.ws); socks.push(p); return p; };
  try {
    const a = await open();
    await assert.rejects(a.call('my-recordings', {}), /要先登录账号/);
    const mine0 = await a.call('my-recordings', { token: s.token });
    assert.deepStrictEqual([mine0.available, mine0.list], [true, []]);

    const { room } = await a.call('create', { token: s.token });
    const ja = await a.call('join', { room, token: s.token });
    assert.deepStrictEqual([ja.rec, ja.canRecord], [{ on: false }, true]);
    const b = await open();
    const jb = await b.call('join', { room, name: '小乙' });
    assert.deepStrictEqual(jb.rec, { on: false });
    await a.ev('joined');

    // 只有主持人能开
    await assert.rejects(b.call('record', { on: true }), /只有主持人/);
    const r = await a.call('record', { on: true });
    assert.strictEqual(r.on, true);
    for (const x of [a, b]) {
      const e = await x.ev('record');
      assert.deepStrictEqual([e.on, e.by, typeof e.since], [true, 'admin', 'number']);
    }
    await assert.rejects(a.call('record', { on: true }), /已经在录/);
    // 后进来的：进入前（peek）就看得到在录，进来时也带着
    const c = await open();
    assert.strictEqual((await c.call('peek', { room })).rec, true);
    assert.strictEqual((await c.call('join', { room, name: '小丙' })).rec.on, true);

    // 发了麦克风、屏幕、摄像头（没有真的媒体），录制跟着挂上：摄像头不录
    const ta = await a.call('transport', { dir: 'send' });
    await a.call('produce', { transport: ta.id, kind: 'audio', source: 'mic', rtpParameters: OPUS });
    await a.call('produce', { transport: ta.id, kind: 'video', source: 'cam', rtpParameters: VP8 });
    await sleep(1500);
    const rec1 = (await a.call('my-recordings', { token: s.token })).list;
    assert.deepStrictEqual(rec1.map((x) => x.status), ['recording']);

    // 主持人停：所有人收到；没录到内容的标成失败
    await assert.rejects(b.call('record', { on: false }), /只有主持人/);
    await a.call('record', { on: false });
    assert.strictEqual((await b.ev('record')).on, false);
    assert.strictEqual((await c.call('peek', { room })).rec, undefined);
    let l;
    for (let i = 0; i < 100; i++) { l = (await a.call('my-recordings', { token: s.token })).list; if (l[0].status === 'failed' || l[0].status === 'ready') break; await sleep(200); }
    assert.strictEqual(l[0].status, 'failed');
    assert.match(l[0].error, /没有录到内容/);
    await assert.rejects(a.call('recording-url', { token: s.token, id: l[0].id }), /还没合成好/);

    // 再开一次，人都走了自动停
    await a.call('record', { on: true });
    for (const x of [a, b, c]) x.terminate();
    await sleep(1500);
    const d = await open();
    const l2 = (await d.call('my-recordings', { token: s.token })).list;
    assert.strictEqual(l2.length, 2);
    assert.notStrictEqual(l2[0].status, 'recording');

    // 删除
    await d.call('recording-del', { token: s.token, id: l[0].id });
    assert.deepStrictEqual((await d.call('my-recordings', { token: s.token })).list.map((x) => x.id), [l2[0].id]);
    await assert.rejects(d.call('recording-del', { token: s.token, id: 'nope' }), /没有这个录像/);
  } finally { for (const x of socks) x.terminate(); await s.stop(); fs.rmSync(s.dir, { recursive: true, force: true }); }
});

test('录像的播放地址：签名地址支持拖动（Range）、分享链接、收回后打不开；别的账号看不到', { skip, timeout: 120000 }, async () => {
  let s = await startServer();
  const socks = [];
  const open = async () => { const p = await peer(s.ws); socks.push(p); return p; };
  try {
    // 先录一场（没内容，失败），拿到录像目录和发起账号，再把它改成一场合成好的
    const a = await open();
    const { room } = await a.call('create', { token: s.token });
    await a.call('join', { room, token: s.token });
    await a.call('record', { on: true });
    await a.call('record', { on: false });
    await sleep(1500);
    const [r0] = (await a.call('my-recordings', { token: s.token })).list;
    a.terminate();
    await s.stop();
    const rdir = path.join(s.dir, 'recordings', r0.id);
    const mp4 = path.join(rdir, 'recording.mp4');
    assert.strictEqual(spawnSync('ffmpeg', ['-hide_banner', '-loglevel', 'error', '-f', 'lavfi', '-i', 'testsrc=size=320x180:rate=10', '-f', 'lavfi', '-i', 'sine', '-t', '3', '-c:v', 'libx264', '-c:a', 'aac', '-movflags', '+faststart', '-y', mp4]).status, 0);
    const meta = JSON.parse(fs.readFileSync(path.join(rdir, 'meta.json'), 'utf8'));
    Object.assign(meta, { status: 'ready', file: 'recording.mp4', size: fs.statSync(mp4).size, duration: 3, error: '' });
    fs.writeFileSync(path.join(rdir, 'meta.json'), JSON.stringify(meta));

    s = await startServer(s.dir);
    const b = await open();
    const { path: p } = await b.call('recording-url', { token: s.token, id: r0.id });
    assert.match(p, /^rec\/file\/[\w-]+\?e=\d+&s=[\w-]+$/);
    const full = await fetch(`${s.base}/${p}`);
    assert.deepStrictEqual([full.status, full.headers.get('content-type'), full.headers.get('accept-ranges')], [200, 'video/mp4', 'bytes']);
    assert.strictEqual((await full.arrayBuffer()).byteLength, meta.size);
    const part = await fetch(`${s.base}/${p}`, { headers: { Range: 'bytes=100-199' } });
    assert.deepStrictEqual([part.status, part.headers.get('content-range'), (await part.arrayBuffer()).byteLength], [206, `bytes 100-199/${meta.size}`, 100]);
    // 签名不对、过期都打不开
    assert.strictEqual((await fetch(`${s.base}/${p.replace(/s=./, 's=A')}`)).status, 404);
    assert.strictEqual((await fetch(`${s.base}/${p.replace(/e=\d+/, 'e=1000')}`)).status, 404);

    // 分享：显式生成链接才有；页面和文件都能打开；收回后都打不开
    const sh = await b.call('recording-share', { token: s.token, id: r0.id, days: 7 });
    assert.ok(sh.share && sh.share.token.length >= 20);
    const page = await fetch(`${s.base}/r/${sh.share.token}`);
    assert.strictEqual(page.status, 200);
    assert.match(page.headers.get('content-security-policy') || '', /default-src/);
    assert.match(await page.text(), /<video/);
    const f = await fetch(`${s.base}/r/${sh.share.token}/file`, { headers: { Range: 'bytes=0-9' } });
    assert.strictEqual(f.status, 206);
    await b.call('recording-share', { token: s.token, id: r0.id, on: false });
    assert.strictEqual((await fetch(`${s.base}/r/${sh.share.token}`)).status, 404);
    assert.strictEqual((await fetch(`${s.base}/r/${sh.share.token}/file`)).status, 404);

    // 别的账号（这里：把记录的发起账号改成别人再重启）看不到，也拿不到地址
    await s.stop();
    meta.owner = 'someone-else';
    fs.writeFileSync(path.join(rdir, 'meta.json'), JSON.stringify(meta));
    s = await startServer(s.dir);
    const c = await open();
    assert.deepStrictEqual((await c.call('my-recordings', { token: s.token })).list, []);
    await assert.rejects(c.call('recording-url', { token: s.token, id: r0.id }), /没有这个录像/);
    await assert.rejects(c.call('recording-share', { token: s.token, id: r0.id }), /没有这个录像/);
  } finally { for (const x of socks) x.terminate(); await s.stop(); fs.rmSync(s.dir, { recursive: true, force: true }); }
});
