// 会议（server/meet.js）：建房间、进出、通道、发和订阅的信令、密码、主持人、人数上限。不过真的音视频，只看信令和转发端的状态
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn } = require('node:child_process');
const WebSocket = require('ws');

let hasMediasoup = true;
try { require.resolve('mediasoup'); } catch { hasMediasoup = false; }

async function startServer(meet = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-meet-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ turn: { enabled: false }, telemetry: { enabled: false }, meet: { port: port + 20000, announcedIp: '127.0.0.1', ...meet } }));
  const proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env: { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = '';
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
    const on = (b) => { out += b; if (/\[SuperDesk\]/.test(out)) { clearTimeout(timer); resolve(); } };
    proc.stdout.on('data', on);
    proc.stderr.on('data', on);
    proc.on('exit', (c) => reject(new Error('服务器退出 ' + c + '：' + out)));
  });
  const pw = (/网页登录初始密码\s*:\s*(\S+)/.exec(out) || [])[1];
  const base = `http://127.0.0.1:${port}`;
  const token = (await (await fetch(base + '/api/login', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username: 'admin', password: pw }) })).json()).token;
  return { base, ws: `ws://127.0.0.1:${port}/meet`, token, stop: () => { proc.removeAllListeners('exit'); proc.kill(); fs.rmSync(dir, { recursive: true, force: true }); } };
}
function peer(url) {
  const w = new WebSocket(url), queue = [], waiters = [];
  w.on('message', (b) => { const m = JSON.parse(b); const i = waiters.findIndex((x) => x.f(m)); if (i >= 0) waiters.splice(i, 1)[0].r(m); else queue.push(m); });
  w.next = (f, ms = 5000) => new Promise((r, j) => {
    const at = new Error('等不到消息'); // 在调用处建，失败时栈里看得到是哪一步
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
  w.gone = new Promise((r) => w.on('close', r));
  return new Promise((r, j) => { w.on('open', () => r(w)); w.on('error', j); });
}
const OPUS = { codecs: [{ mimeType: 'audio/opus', payloadType: 111, clockRate: 48000, channels: 2, parameters: {} }], headerExtensions: [], encodings: [{ ssrc: 11111111 }], rtcp: { cname: 'test' } };
const VP8 = { codecs: [{ mimeType: 'video/VP8', payloadType: 96, clockRate: 90000, parameters: {} }], headerExtensions: [], encodings: [{ ssrc: 22222222 }], rtcp: { cname: 'test' } };

test('会议：建房间、进出、发和订阅、密码、主持人、人数上限', { skip: hasMediasoup ? false : '没装 mediasoup' }, async () => {
  const s = await startServer({ maxPeers: 3 });
  const socks = [];
  const open = async () => { const p = await peer(s.ws); socks.push(p); return p; };
  try {
    // 会议链接跳到参会页
    const r = await fetch(s.base + '/m/abcdefgh23', { redirect: 'manual' });
    assert.deepStrictEqual([r.status, r.headers.get('location')], [302, '../console/meet.html#abcdefgh23']);

    const a = await open();
    // 没登录不能发起；没有的房间进不去
    await assert.rejects(a.call('create', {}), /要先登录账号/);
    await assert.rejects(a.call('join', { room: 'nosuchroom' }), /没有这个会议/);
    const { room, title } = await a.call('create', { token: s.token, pass: 'k9' });
    assert.match(room, /^[a-z2-9]{10}$/);
    assert.strictEqual(title, 'admin 的会议');
    assert.deepStrictEqual(await a.call('peek', { room }), { title, pass: true, n: 0, max: 3 });

    // 发起人自己不用密码，进来就是主持人；名字默认用账号名
    const ja = await a.call('join', { room, token: s.token });
    assert.deepStrictEqual([ja.host, ja.peers, ja.title], [ja.me, [], title]);
    assert.ok(ja.caps.codecs.some((c) => c.mimeType === 'video/H264') && ja.caps.codecs.some((c) => c.mimeType === 'audio/opus'));
    await assert.rejects(a.call('join', { room }), /已经在会议里/);
    // 同一个账号再开一个页面进来：不抢主持人
    const a2 = await open();
    assert.strictEqual((await a2.call('join', { room, token: s.token })).host, ja.me);
    await a.ev('joined');
    a2.terminate();
    await a.ev('left');

    // 别人要密码；不带账号也能进，自己起名字
    const b = await open();
    await assert.rejects(b.call('join', { room, name: '小乙' }), /要密码/);
    await assert.rejects(b.call('join', { room, name: '小乙', pass: 'no' }), /密码不对/);
    const jb = await b.call('join', { room, name: ' 小乙\n', pass: 'k9' });
    assert.deepStrictEqual(jb.peers.map((x) => [x.id, x.name, x.host, x.acct, x.hand, x.producers]), [[ja.me, 'admin', true, true, false, []]]);
    assert.deepStrictEqual([jb.settings, jb.quiet, typeof jb.key], [{ lock: false, waiting: false, allowUnmute: true, muteOnJoin: false }, false, 'string']);
    assert.deepStrictEqual((await a.ev('joined')).peer, { id: jb.me, name: '小乙', host: false, acct: false, hand: false, producers: [] });

    // 通道：每个方向一条
    await assert.rejects(b.call('produce', { transport: 'x', kind: 'audio', source: 'mic', rtpParameters: OPUS }), /没有上行通道/);
    const ta = await a.call('transport', { dir: 'send' });
    assert.ok(ta.id && ta.iceParameters.usernameFragment && ta.dtlsParameters.fingerprints.length);
    assert.ok(ta.iceCandidates.some((c) => c.protocol === 'udp' && c.address === '127.0.0.1') && ta.iceCandidates.some((c) => c.protocol === 'tcp'));
    await assert.rejects(a.call('transport', { dir: 'send' }), /已经有了/);
    await b.call('transport', { dir: 'recv' });

    // 发：类型要对得上、同一种只能一路；别人收到通知
    await assert.rejects(a.call('produce', { transport: ta.id, kind: 'video', source: 'mic', rtpParameters: VP8 }), /不认识的内容类型/);
    const mic = await a.call('produce', { transport: ta.id, kind: 'audio', source: 'mic', rtpParameters: OPUS });
    await assert.rejects(a.call('produce', { transport: ta.id, kind: 'audio', source: 'mic', rtpParameters: OPUS }), /已经在发了/);
    assert.deepStrictEqual(await b.ev('produce'), { ev: 'produce', peer: ja.me, producer: { id: mic.id, kind: 'audio', source: 'mic', paused: false } });
    const scr = await a.call('produce', { transport: ta.id, kind: 'video', source: 'screen', rtpParameters: VP8 });
    await b.ev('produce');
    // 同一时间只有一个人共享屏幕
    const tb = await b.call('transport', { dir: 'send' });
    await assert.rejects(b.call('produce', { transport: tb.id, kind: 'video', source: 'screen', rtpParameters: { ...VP8, encodings: [{ ssrc: 33333333 }] } }), /已经有人在共享屏幕/);

    // 订阅：自己的订不了；订到的先是暂停的
    await assert.rejects(a.call('consume', { producer: mic.id, caps: ja.caps }), /没有下行通道/);
    const c = await b.call('consume', { producer: mic.id, caps: jb.caps });
    assert.deepStrictEqual([c.producer, c.kind, c.rtpParameters.codecs[0].mimeType], [mic.id, 'audio', 'audio/opus']);
    await b.call('resume', { id: c.id });
    const cv = await b.call('consume', { producer: scr.id, caps: jb.caps });
    await b.call('layers', { id: cv.id, spatial: 0 });

    // 静音 / 恢复、停发：别人跟着知道，订阅的那一路收到关闭
    await a.call('pause', { id: mic.id });
    assert.deepStrictEqual(await b.ev('pause'), { ev: 'pause', peer: ja.me, id: mic.id, paused: true });
    await a.call('pause', { id: mic.id, on: false });
    assert.strictEqual((await b.ev('pause')).paused, false);
    await a.call('unproduce', { id: scr.id });
    assert.deepStrictEqual(await b.ev('unproduce'), { ev: 'unproduce', peer: ja.me, id: scr.id });
    assert.deepStrictEqual(await b.ev('consumer-closed'), { ev: 'consumer-closed', id: cv.id });
    // 前一个停了，后一个可以共享
    await b.call('produce', { transport: tb.id, kind: 'video', source: 'screen', rtpParameters: { ...VP8, encodings: [{ ssrc: 33333333 }] } });

    // 后进来的人看得到已经在发的
    const d = await open();
    const jd = await d.call('join', { room, name: '小丁', pass: 'k9' });
    assert.deepStrictEqual(jd.peers.find((x) => x.id === ja.me).producers.map((x) => x.source), ['mic']);
    assert.deepStrictEqual(jd.peers.find((x) => x.id === jb.me).producers.map((x) => x.source), ['screen']);
    // 人满了
    const e = await open();
    await assert.rejects(e.call('join', { room, name: '小戊', pass: 'k9' }), /人满了（最多 3 人）/);

    // 只有主持人能请人出去、结束会议
    await assert.rejects(b.call('kick', { peer: jd.me }), /只有主持人/);
    await assert.rejects(b.call('end'), /只有主持人/);
    await a.call('kick', { peer: jd.me });
    assert.match((await d.ev('closed')).reason, /请你离开/);
    await d.gone;
    assert.strictEqual((await b.next((m) => m.ev === 'left' && m.peer === jd.me)).peer, jd.me);

    // 主持人掉线：交给剩下的人；他发的那一路在别人那里关掉
    a.terminate();
    assert.strictEqual((await b.next((m) => m.ev === 'left' && m.peer === ja.me)).peer, ja.me);
    assert.strictEqual((await b.ev('host')).peer, jb.me);
    assert.deepStrictEqual(await b.ev('consumer-closed'), { ev: 'consumer-closed', id: c.id });
    // 结束会议：所有人收到通知，房间没了
    const f = await open();
    await f.call('join', { room, name: '小己', pass: 'k9' });
    // 结束的人自己也只收到 closed（连接随房间一起关，不另给应答）
    b.send(JSON.stringify({ type: 'end', rid: 'x' }));
    assert.match((await b.ev('closed')).reason, /主持人结束了会议/);
    assert.match((await f.ev('closed')).reason, /主持人结束了会议/);
    await f.gone;
    const g = await open();
    await assert.rejects(g.call('peek', { room }), /没有这个会议/);
  } finally {
    socks.forEach((x) => { try { x.terminate(); } catch {} });
    s.stop();
  }
});

test('会议：关着的时候说明原因，服务器其余部分照常', async () => {
  const s = await startServer({ enabled: false });
  try {
    const a = await peer(s.ws);
    await assert.rejects(a.call('create', { token: s.token }), /没有开会议/);
    await assert.rejects(a.call('peek', { room: 'abcdefgh23' }), /没有开会议/);
    a.terminate();
  } finally { s.stop(); }
});

test('会议：等候室、锁定、静音控制、举手、聊天、断线重连', { skip: hasMediasoup ? false : '没装 mediasoup' }, async () => {
  const s = await startServer();
  const socks = [];
  const open = async () => { const p = await peer(s.ws); socks.push(p); return p; };
  try {
    const a = await open();
    const { room } = await a.call('create', { token: s.token, pass: 'k9' });
    const ja = await a.call('join', { room, token: s.token });
    const b = await open();
    const jb = await b.call('join', { room, name: '小乙', pass: 'k9' });
    await a.ev('joined');

    // 设置只有主持人能改，改了所有人知道
    await assert.rejects(b.call('set', { lock: true }), /只有主持人/);
    await a.call('set', { waiting: true, bogus: true, lock: 'yes' });
    assert.deepStrictEqual((await b.ev('settings')).settings, { lock: false, waiting: true, allowUnmute: true, muteOnJoin: false });

    // 等候室：先排着，主持人看得到；放行后拿到进房间的应答
    const c = await open();
    assert.deepStrictEqual(await c.call('join', { room, name: '小丙', pass: 'k9' }), { waiting: true, title: 'admin 的会议' });
    const w1 = await a.next((m) => m.ev === 'waiting' && m.list.length === 1);
    assert.strictEqual(w1.list[0].name, '小丙');
    await assert.rejects(c.call('chat', { text: '在吗' }), /还没进会议/);
    await assert.rejects(b.call('admit', { peer: w1.list[0].id }), /只有主持人/);
    await a.call('admit', { peer: w1.list[0].id });
    const jc = (await c.ev('admitted')).data;
    assert.deepStrictEqual([jc.me, jc.host, jc.peers.length], [w1.list[0].id, ja.me, 2]);
    assert.strictEqual((await b.ev('joined')).peer.name, '小丙');
    // 拒绝；等的人自己走了，名单跟着变
    const d = await open();
    await d.call('join', { room, name: '小丁', pass: 'k9' });
    const w2 = await a.next((m) => m.ev === 'waiting' && m.list.length === 1);
    await a.call('deny', { peer: w2.list[0].id });
    assert.match((await d.ev('closed')).reason, /没有让你进入/);
    await d.gone;
    const e = await open();
    await e.call('join', { room, name: '小戊', pass: 'k9' });
    await a.next((m) => m.ev === 'waiting' && m.list.length === 1);
    e.terminate();
    await a.next((m) => m.ev === 'waiting' && m.list.length === 0);
    // 关掉等候室：还在等的都放进来
    const f = await open();
    await f.call('join', { room, name: '小己', pass: 'k9' });
    await a.next((m) => m.ev === 'waiting' && m.list.length === 1);
    await a.call('set', { waiting: false });
    const jf = (await f.ev('admitted')).data;
    f.terminate();
    await a.next((m) => m.ev === 'left' && m.peer === jf.me);

    // 锁定：新来的进不去；断线的人凭重连凭据回得来（不用密码），凭据只能用一次
    await a.call('set', { lock: true });
    const g = await open();
    await assert.rejects(g.call('join', { room, name: '小庚', pass: 'k9' }), /锁定了会议/);
    b.terminate();
    await a.next((m) => m.ev === 'left' && m.peer === jb.me);
    const b2 = await open();
    const jb2 = await b2.call('join', { room, rejoin: jb.key });
    assert.strictEqual(jb2.name, '小乙');
    assert.strictEqual((await a.next((m) => m.ev === 'joined' && m.peer.id === jb2.me)).peer.name, '小乙');
    await assert.rejects(g.call('join', { room, rejoin: jb.key, pass: 'k9' }), /锁定了会议/);
    // 自己点离开的不留凭据
    await c.call('leave');
    await assert.rejects(g.call('join', { room, rejoin: jc.key }), /要密码/);
    await a.call('set', { lock: false });

    // 举手：别人看得到；主持人能替人放下，别人不能
    await b2.call('hand', { on: true });
    assert.deepStrictEqual(await a.ev('hand'), { ev: 'hand', peer: jb2.me, on: true });
    const jg = await g.call('join', { room, name: '小庚', pass: 'k9' });
    assert.strictEqual(jg.peers.find((x) => x.id === jb2.me).hand, true);
    await assert.rejects(g.call('hand', { peer: jb2.me, on: false }), /只有主持人/);
    await a.call('hand', { peer: jb2.me, on: false });
    assert.deepStrictEqual(await b2.next((m) => m.ev === 'hand' && m.on === false), { ev: 'hand', peer: jb2.me, on: false });

    // 聊天：在场的都收到（含自己），控制字符去掉，空的、太快的不收
    await b2.call('chat', { text: ' 大家好\n\u0007 ' });
    const msg = await a.ev('chat');
    assert.deepStrictEqual([msg.from, msg.name, msg.text, typeof msg.t], [jb2.me, '小乙', '大家好', 'number']);
    assert.strictEqual((await b2.ev('chat')).text, '大家好');
    await assert.rejects(b2.call('chat', { text: '再来' }), /发得太快了/);
    await assert.rejects(a.call('chat', { text: '  ' }), /消息是空的/);

    // 主持人静音某个人：他的麦克风停了，本人收到通知，别人看到状态
    const tb = await b2.call('transport', { dir: 'send' });
    const mic = await b2.call('produce', { transport: tb.id, kind: 'audio', source: 'mic', rtpParameters: OPUS });
    await a.ev('produce');
    await assert.rejects(g.call('mute', { peer: jb2.me }), /只有主持人/);
    await a.call('mute', { peer: jb2.me });
    assert.deepStrictEqual(await b2.ev('force-mute'), { ev: 'force-mute' });
    assert.deepStrictEqual(await g.next((m) => m.ev === 'pause'), { ev: 'pause', peer: jb2.me, id: mic.id, paused: true });
    // 不允许自己解除静音：成员开不了麦，主持人自己可以；再放开就能开
    await a.call('set', { allowUnmute: false });
    await assert.rejects(b2.call('pause', { id: mic.id, on: false }), /没有允许自己解除静音/);
    const tg = await g.call('transport', { dir: 'send' });
    await assert.rejects(g.call('produce', { transport: tg.id, kind: 'audio', source: 'mic', rtpParameters: { ...OPUS, encodings: [{ ssrc: 44444444 }] } }), /没有允许自己解除静音/);
    const ta = await a.call('transport', { dir: 'send' });
    await a.call('produce', { transport: ta.id, kind: 'audio', source: 'mic', rtpParameters: { ...OPUS, encodings: [{ ssrc: 55555555 }] } });
    await a.call('set', { allowUnmute: true });
    await b2.call('pause', { id: mic.id, on: false });
    // 全员静音：主持人自己的不动
    await a.call('mute', { all: true });
    await b2.ev('force-mute');
    await a.call('transport', { dir: 'recv' });
    const ca = await a.call('consume', { producer: mic.id, caps: ja.caps });
    await a.call('resume', { id: ca.id });
  } finally {
    socks.forEach((x) => { try { x.terminate(); } catch {} });
    s.stop();
  }
});
