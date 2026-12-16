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

// 转发端口要连着几个都空着（第 i 个进程用 port + 2i，内网候选 + 1）：TCP、UDP 都先占一下试试。
// 只在 10000–19999 里挑：避开系统给出站连接临时分配的端口段（macOS 49152 起、Linux 32768 起），
// 以前取 40000–59999，偶尔撞上测试自己的出站连接，报 address already in use；也避开别的测试文件的网页端口（20000 起）
async function freeMeetPort(n = 4) {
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

async function startServer(meet = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-meet-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  const meetPort = await freeMeetPort(2 * Math.max(1, meet.workers | 0 || 1));
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ turn: { enabled: false }, telemetry: { enabled: false }, meet: { port: meetPort, announcedIp: '127.0.0.1', ...meet } }));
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
  return { base, ws: `ws://127.0.0.1:${port}/meet`, sig: `ws://127.0.0.1:${port}/ws`, hostKey: JSON.parse(fs.readFileSync(path.join(dir, 'data.json'), 'utf8')).hostKey, token, stop: () => { proc.removeAllListeners('exit'); proc.kill(); fs.rmSync(dir, { recursive: true, force: true }); } };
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
  w.none = async (f, ms = 300) => { await new Promise((r) => setTimeout(r, ms)); assert.strictEqual(queue.findIndex(f), -1, '不该收到的消息'); };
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
    assert.deepStrictEqual((await a.ev('joined')).peer, { id: jb.me, name: '小乙', host: false, cohost: false, acct: false, hand: false, ctl: '', producers: [] });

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

// 原生客户端的 WebRTC 库发出来的 offer 大致长这样：一条 H.264 视频、一条 Opus 声音，各带 SSRC
const FP = 'sha-256 ' + Array.from({ length: 32 }, (_, i) => (i + 16).toString(16).toUpperCase()).join(':');
const OFFER = [
  'v=0', 'o=- 123 2 IN IP4 127.0.0.1', 's=-', 't=0 0', `a=fingerprint:${FP}`, 'a=group:BUNDLE 0 1',
  'm=video 9 UDP/TLS/RTP/SAVPF 96 102 103', 'c=IN IP4 0.0.0.0', 'a=setup:actpass', 'a=mid:0', 'a=ice-ufrag:abcd', 'a=ice-pwd:abcdefghijklmnopqrstuvwx',
  'a=rtcp-mux', 'a=rtcp-rsize',
  'a=rtpmap:96 H265/90000',
  'a=rtpmap:102 H264/90000', 'a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f', 'a=rtcp-fb:102 nack', 'a=rtcp-fb:102 nack pli', 'a=rtcp-fb:102 goog-remb',
  'a=rtpmap:103 rtx/90000', 'a=fmtp:103 apt=102',
  'a=extmap:1 urn:ietf:params:rtp-hdrext:sdes:mid', 'a=extmap:9 urn:example:unknown',
  'a=ssrc-group:FID 1111 2222', 'a=ssrc:1111 cname:sd', 'a=ssrc:2222 cname:sd', 'a=sendonly',
  'm=audio 9 UDP/TLS/RTP/SAVPF 111', 'c=IN IP4 0.0.0.0', 'a=setup:actpass', 'a=mid:1', 'a=ice-ufrag:abcd', 'a=ice-pwd:abcdefghijklmnopqrstuvwx',
  'a=rtcp-mux', 'a=rtpmap:111 opus/48000/2', 'a=fmtp:111 minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1', 'a=ssrc:3333 cname:sd', 'a=sendonly',
  'm=application 9 UDP/DTLS/SCTP webrtc-datachannel', 'c=IN IP4 0.0.0.0', 'a=mid:2',
].join('\r\n') + '\r\n';

test('会议：原生客户端凭共享码把屏幕推进来（SDP 入口）', { skip: hasMediasoup ? false : '没装 mediasoup' }, async () => {
  const s = await startServer();
  const socks = [];
  const open = async () => { const p = await peer(s.ws); socks.push(p); return p; };
  try {
    const a = await open();
    const { room } = await a.call('create', { token: s.token });
    const ja = await a.call('join', { room, token: s.token });
    const b = await open();
    const jb = await b.call('join', { room, name: '小乙' });
    await a.ev('joined');

    // 共享码：在会议里的人才能要；乱填的进不来；一次性
    const x = await open();
    await assert.rejects(x.call('share-token'), /还没进会议/);
    await assert.rejects(x.call('companion', { token: 'nope' }), /共享码不对/);
    await assert.rejects(x.call('publish', { sdp: OFFER }), /先凭共享码连进来/);
    const { token } = await b.call('share-token');
    assert.deepStrictEqual(await x.call('companion', { token, layers: 1 }), { title: 'admin 的会议', name: '小乙' });
    const y = await open();
    await assert.rejects(y.call('companion', { token }), /共享码不对/);
    // 伴随连接不是参会者：订阅、聊天、再进房间都不行
    await assert.rejects(x.call('chat', { text: '在吗' }), /还没进会议/);
    await assert.rejects(x.call('transport', { dir: 'recv' }), /还没进会议/);
    await assert.rejects(x.call('join', { room, name: '混进来' }), /已经在会议里|这条连接/);

    // 推：offer 里没有视频不行；有的话回 answer，别人看到的是“小乙”的屏幕和屏幕声音，小乙本人收到通知
    await assert.rejects(x.call('publish', { sdp: OFFER.replace(/m=video[\s\S]*?(?=m=audio)/, '') }), /没有视频轨/);
    const { sdp } = await x.call('publish', { sdp: OFFER });
    assert.match(sdp, /a=ice-lite/);
    assert.match(sdp, /a=group:BUNDLE 0 1\r\n/);
    assert.match(sdp, /m=video 7 UDP\/TLS\/RTP\/SAVPF 102 103\r\n/);
    assert.match(sdp, /a=rtpmap:102 H264\/90000\r\na=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f/);
    assert.match(sdp, /a=rtcp-fb:102 nack pli/);
    assert.match(sdp, /a=extmap:1 urn:ietf:params:rtp-hdrext:sdes:mid/);
    assert.doesNotMatch(sdp, /H265|urn:example:unknown/);
    assert.match(sdp, /m=audio 7 UDP\/TLS\/RTP\/SAVPF 111\r\n/);
    assert.match(sdp, /m=application 0 /);
    assert.match(sdp, /a=setup:passive/);
    assert.match(sdp, /a=candidate:\S+ 1 udp \d+ 127\.0\.0\.1 \d+ typ host/);
    assert.match(sdp, /a=fingerprint:sha-256 [0-9A-F:]{95}/);
    const p1 = await a.ev('produce'), p2 = await a.ev('produce');
    assert.deepStrictEqual([p1.peer, p1.producer.source, p1.producer.kind, p2.producer.source], [jb.me, 'screen', 'video', 'screen-audio']);
    assert.deepStrictEqual(await b.ev('companion'), { ev: 'companion', on: true, screen: p1.producer.id, layers: true });
    // 图层：小乙在页面上摆，摆法和图片只转给他自己的客户端；格式不对的不转
    await assert.rejects(a.call('comp-layers', { layers: [] }), /没在用客户端共享/);
    await b.call('comp-layers', { layers: [{ id: 'c1', kind: 'cam', x: 0.8, y: 2, w: 0.2, round: true, evil: 1 }, { id: 'i1', kind: 'img', img: 'p1', x: -1, y: 0.1, w: 0.3 }, { id: 'bad id', kind: 'img', img: 'p1' }] });
    assert.deepStrictEqual((await x.ev('layers')).layers, [
      { id: 'c1', kind: 'cam', x: 0.8, y: 1, w: 0.2, round: true, img: '' },
      { id: 'i1', kind: 'img', x: 0, y: 0.1, w: 0.3, round: false, img: 'p1' },
    ]);
    await assert.rejects(b.call('comp-layers', { layers: [{ id: 'c1', kind: 'cam' }, { id: 'c2', kind: 'cam' }] }), /只能有一个/);
    await assert.rejects(b.call('comp-layers', { layers: Array.from({ length: 9 }, (_, i) => ({ id: 'l' + i, kind: 'cam' })) }), /最多 8 个/);
    await assert.rejects(b.call('comp-img', { id: 'p1', data: Buffer.from('GIF89a......').toString('base64') }), /只收 PNG、JPEG/);
    await assert.rejects(b.call('comp-img', { id: 'p1', data: 'A'.repeat(250 * 1024) }), /太大/);
    const png = Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), Buffer.alloc(32)]).toString('base64');
    await b.call('comp-img', { id: 'p1', data: png });
    assert.deepStrictEqual(await x.ev('img'), { ev: 'img', id: 'p1', data: png });
    // 客户端报摄像头状态，转给小乙；乱写的状态不转原文
    await x.call('layers-state', { cam: 'denied' });
    assert.deepStrictEqual(await b.ev('comp-cam'), { ev: 'comp-cam', cam: 'denied' });
    await x.call('layers-state', { cam: '<b>x</b>' });
    assert.deepStrictEqual(await b.ev('comp-cam'), { ev: 'comp-cam', cam: '' });
    await assert.rejects(b.call('layers-state', { cam: 'ok' }), /先凭共享码连进来/);
    // 小乙能看自己客户端推的屏幕（摆图层时预览），但不能订阅自己的屏幕声音
    await b.call('transport', { dir: 'recv' });
    const own = await b.call('consume', { producer: p1.producer.id, caps: jb.caps });
    assert.strictEqual(own.kind, 'video');
    await assert.rejects(b.call('consume', { producer: p2.producer.id, caps: jb.caps }), /对方已经停了这一路/);
    await b.call('unconsume', { id: own.id });
    // 别人订阅得到；后进来的人在小乙名下看到这两路；这时别人不能再共享
    await a.call('transport', { dir: 'recv' });
    const c = await a.call('consume', { producer: p1.producer.id, caps: ja.caps });
    assert.strictEqual(c.rtpParameters.codecs[0].mimeType, 'video/H264');
    const d = await open();
    const jd = await d.call('join', { room, name: '小丁' });
    assert.deepStrictEqual(jd.peers.find((q) => q.id === jb.me).producers.map((q) => q.source), ['screen', 'screen-audio']);
    await assert.rejects(a.call('share-token'), /已经有人在共享屏幕/);
    await assert.rejects(b.call('share-token'), /已经有人在共享屏幕/);

    // 本人点停止：两路都停，订阅的收到关闭，伴随连接被关掉
    await b.call('companion-stop');
    assert.deepStrictEqual(await b.ev('companion'), { ev: 'companion', on: false, reason: '已停止共享' });
    assert.deepStrictEqual((await a.ev('unproduce')).id, p1.producer.id);
    assert.deepStrictEqual(await a.ev('consumer-closed'), { ev: 'consumer-closed', id: c.id });
    assert.match((await x.ev('closed')).reason, /已停止共享/);
    await x.gone;

    // 设备那头没允许（拒绝了或没人应答）：发起的人马上知道，不用干等
    const t0 = (await b.call('share-token')).token;
    const xn = await open();
    assert.deepStrictEqual(await xn.call('companion-no', { token: t0 }), {});
    const no = await b.ev('companion');
    assert.deepStrictEqual([no.on, no.refused, /没有允许/.test(no.reason)], [false, true, true]);

    // 再来一次：这回客户端自己断了；然后本人离开时带走伴随连接
    const t2 = (await b.call('share-token')).token;
    const x2 = await open();
    await x2.call('companion', { token: t2 });
    await x2.call('publish', { sdp: OFFER });
    assert.strictEqual((await b.ev('companion')).layers, false);
    // 老客户端（没报 layers）：页面不给摆图层，硬发也不转
    await assert.rejects(b.call('comp-layers', { layers: [] }), /版本太旧/);
    x2.terminate();
    assert.deepStrictEqual(await b.ev('companion'), { ev: 'companion', on: false, reason: '共享的连接断了' });
    const t3 = (await b.call('share-token')).token;
    const x3 = await open();
    await x3.call('companion', { token: t3 });
    await x3.call('publish', { sdp: OFFER });
    await b.ev('companion');
    await b.call('leave');
    assert.match((await x3.ev('closed')).reason, /离开了会议/);
    await x3.gone;
  } finally {
    socks.forEach((q) => { try { q.terminate(); } catch {} });
    s.stop();
  }
});

test('会议：手机扫码当自己的摄像头 / 麦克风（伴随连接、断线续上）', { skip: hasMediasoup ? false : '没装 mediasoup' }, async () => {
  const s = await startServer();
  const socks = [];
  const open = async () => { const p = await peer(s.ws); socks.push(p); return p; };
  const VP8b = { ...VP8, encodings: [{ ssrc: 44444444 }] }, OPUSb = { ...OPUS, encodings: [{ ssrc: 55555555 }] };
  try {
    const a = await open();
    const { room } = await a.call('create', { token: s.token });
    const ja = await a.call('join', { room, token: s.token });
    const b = await open();
    const jb = await b.call('join', { room, name: '小乙' });
    await a.ev('joined');

    // 手机码：在会议里的人才能要；乱填的进不来；一次性
    const ph = await open();
    await assert.rejects(ph.call('phone-token'), /还没进会议/);
    await assert.rejects(ph.call('phone', { token: 'nope' }), /二维码不对/);
    await assert.rejects(ph.call('phone-transport'), /先扫码/);
    const { token, ttl } = await b.call('phone-token');
    assert.strictEqual(ttl, 300);
    // 小乙自己在电脑上开着摄像头：手机的摄像头接上后顶替它
    const tb = await b.call('transport', { dir: 'send' });
    const own = await b.call('produce', { transport: tb.id, kind: 'video', source: 'cam', rtpParameters: VP8 });
    await a.ev('produce');
    const r = await ph.call('phone', { token, label: 'iPhone' });
    assert.deepStrictEqual([r.title, r.name, typeof r.key, !!r.caps.codecs.length], ['admin 的会议', '小乙', 'string', true]);
    assert.deepStrictEqual(await b.ev('phone'), { ev: 'phone', on: true, cam: null, mic: null, bg: false, facing: '', label: 'iPhone' });
    assert.strictEqual((await ph.ev('state')).cam, null);
    await assert.rejects((await open()).call('phone', { token }), /二维码不对/);
    // 手机那条连接不是参会者：订阅、聊天、进房间、发屏幕都不行
    await assert.rejects(ph.call('chat', { text: '在吗' }), /还没进会议/);
    await assert.rejects(ph.call('transport', { dir: 'recv' }), /还没进会议/);
    await assert.rejects(ph.call('join', { room, name: '混进来' }), /这条连接|已经在/);
    const tp = await ph.call('phone-transport');
    await assert.rejects(ph.call('phone-transport'), /已经有了/);
    await assert.rejects(ph.call('phone-produce', { transport: tp.id, kind: 'video', source: 'screen', rtpParameters: VP8b }), /只能发摄像头和麦克风/);

    // 推摄像头：别人看到的是“小乙”的摄像头（原来电脑上那路关掉），小乙的页面收到“手机接管了摄像头”
    const pc = await ph.call('phone-produce', { transport: tp.id, kind: 'video', source: 'cam', rtpParameters: VP8b });
    assert.deepStrictEqual(await a.ev('unproduce'), { ev: 'unproduce', peer: jb.me, id: own.id });
    assert.deepStrictEqual(await a.ev('produce'), { ev: 'produce', peer: jb.me, producer: { id: pc.id, kind: 'video', source: 'cam', paused: false } });
    assert.deepStrictEqual(await b.ev('phone-took'), { ev: 'phone-took', source: 'cam' });
    assert.deepStrictEqual((await b.ev('phone')).cam, { id: pc.id, paused: false });
    assert.deepStrictEqual((await ph.ev('state')).cam, { id: pc.id, paused: false });
    const pm = await ph.call('phone-produce', { transport: tp.id, kind: 'audio', source: 'mic', rtpParameters: OPUSb });
    await a.ev('produce');
    await b.ev('phone');
    await ph.ev('state');
    // 别人订阅得到；后进来的人在小乙名下看到这两路
    await a.call('transport', { dir: 'recv' });
    const c = await a.call('consume', { producer: pc.id, caps: ja.caps });
    const d = await open();
    const jd = await d.call('join', { room, name: '小丁' });
    assert.deepStrictEqual(jd.peers.find((q) => q.id === jb.me).producers.map((q) => q.source).sort(), ['cam', 'mic']);
    d.terminate();
    await a.ev('left');

    // 在电脑上静音手机的麦克风：别人看到静音，手机那头也知道
    await b.call('pause', { id: pm.id });
    assert.deepStrictEqual(await a.ev('pause'), { ev: 'pause', peer: jb.me, id: pm.id, paused: true });
    assert.deepStrictEqual((await ph.ev('state')).mic, { id: pm.id, paused: true });
    // 手机自己解除静音；主持人全员静音也管得到手机
    await ph.call('phone-pause', { source: 'mic', on: false });
    assert.strictEqual((await a.ev('pause')).paused, false);
    await a.call('mute', { all: true });
    await b.ev('force-mute');
    assert.deepStrictEqual((await ph.next((m) => m.ev === 'state' && m.mic && m.mic.paused)).mic, { id: pm.id, paused: true });
    // 主持人不让自己解除静音：手机上也解不开
    await a.call('set', { allowUnmute: false });
    await assert.rejects(ph.call('phone-pause', { source: 'mic', on: false }), /没有允许自己解除静音/);
    await a.call('set', { allowUnmute: true });
    // 切到后台：报给电脑上的本人
    await ph.call('phone-info', { bg: true, facing: 'user' });
    assert.deepStrictEqual(await b.next((m) => m.ev === 'phone' && m.bg).then((m) => [m.bg, m.facing]), [true, 'user']);
    // 自己在电脑上看得到手机的画面（只有画面，自己的声音不回放）
    await b.call('transport', { dir: 'recv' });
    await b.call('consume', { producer: pc.id, caps: jb.caps });
    await assert.rejects(b.call('consume', { producer: pm.id, caps: jb.caps }), /已经停了这一路/);

    // 电脑上关掉“摄像头”：关的是手机那路，手机收到 off；电脑这边自己不能再开同一路之外的东西不受影响
    await b.call('unproduce', { id: pc.id });
    assert.deepStrictEqual(await a.ev('unproduce'), { ev: 'unproduce', peer: jb.me, id: pc.id });
    assert.deepStrictEqual(await a.ev('consumer-closed'), { ev: 'consumer-closed', id: c.id });
    assert.deepStrictEqual(await ph.ev('off'), { ev: 'off', source: 'cam' });
    assert.strictEqual((await ph.next((m) => m.ev === 'state' && !m.cam)).cam, null);

    // 手机自己断了（锁屏、换网络）：两路停，本人收到“等它连回来”；手机凭续连码回来接着推
    ph.terminate();
    assert.deepStrictEqual(await a.ev('unproduce'), { ev: 'unproduce', peer: jb.me, id: pm.id });
    const lost = await b.next((m) => m.ev === 'phone' && m.on === false);
    assert.deepStrictEqual([lost.back, /重新连上/.test(lost.reason)], [true, true]);
    const ph2 = await open();
    await ph2.call('phone', { token: r.key, back: true });
    await assert.rejects((await open()).call('phone', { token: r.key, back: true }), /断开太久了/);
    const tp2 = await ph2.call('phone-transport');
    await ph2.call('phone-produce', { transport: tp2.id, kind: 'video', source: 'cam', rtpParameters: VP8b });
    await a.ev('produce');

    // 电脑上的页面断线：手机先挂起（停推、连接留着），页面凭重连凭据回来后手机接着推
    b.terminate();
    await ph2.ev('hold');
    await a.next((m) => m.ev === 'left' && m.peer === jb.me);
    await assert.rejects(ph2.call('phone-produce', { transport: tp2.id, kind: 'audio', source: 'mic', rtpParameters: OPUSb }), /暂时断开了/);
    const b2 = await open();
    const jb2 = await b2.call('join', { room, rejoin: jb.key });
    assert.deepStrictEqual((await ph2.ev('resume')).name, '小乙');
    assert.deepStrictEqual((await b2.ev('phone')).on, true);
    // 通道还在，重新发；别人看到的挂在新的身份名下
    await ph2.call('phone-produce', { transport: tp2.id, kind: 'video', source: 'cam', rtpParameters: { ...VP8, encodings: [{ ssrc: 66666666 }] } });
    assert.strictEqual((await a.next((m) => m.ev === 'produce' && m.producer.source === 'cam')).peer, jb2.me);

    // 新扫一部手机：旧的让位
    const { token: t2 } = await b2.call('phone-token');
    const ph3 = await open();
    await ph3.call('phone', { token: t2 });
    assert.match((await ph2.ev('closed')).reason, /换了一部手机/);
    // 手机上点结束：本人收到，不再等它回来
    // 连接随即关掉，不另给应答
    ph3.send(JSON.stringify({ type: 'phone-bye' }));
    assert.deepStrictEqual(await b2.next((m) => m.ev === 'phone' && m.on === false && m.reason !== '换了一部手机'), { ev: 'phone', on: false, reason: '已在手机上结束' });
    await ph3.gone;
    const { token: t4 } = await b2.call('phone-token');
    const ph5 = await open();
    await ph5.call('phone', { token: t4 });
    // 电脑上点“断开手机”、本人离开会议：手机都收到 closed
    await b2.call('phone-off', {});
    assert.match((await ph5.ev('closed')).reason, /断开了手机/);
    await ph5.gone;
    const { token: t3 } = await b2.call('phone-token');
    const ph4 = await open();
    await ph4.call('phone', { token: t3 });
    await b2.call('leave');
    assert.match((await ph4.ev('closed')).reason, /离开了会议/);
    await ph4.gone;
  } finally {
    socks.forEach((q) => { try { q.terminate(); } catch {} });
    s.stop();
  }
});

// 信令连接（/ws）上的一头：设备或者登录了的控制端
function sig(url) {
  const w = new WebSocket(url), queue = [], waiters = [];
  w.on('message', (b) => { const m = JSON.parse(b); const i = waiters.findIndex((x) => x.f(m)); if (i >= 0) waiters.splice(i, 1)[0].r(m); else queue.push(m); });
  w.next = (f, ms = 5000) => new Promise((r, j) => {
    const i = queue.findIndex(f);
    if (i >= 0) return r(queue.splice(i, 1)[0]);
    const x = { f, r };
    waiters.push(x);
    setTimeout(() => { const k = waiters.indexOf(x); if (k >= 0) { waiters.splice(k, 1); j(new Error('等不到消息')); } }, ms);
  });
  w.none = async (f, ms = 300) => { await new Promise((r) => setTimeout(r, ms)); assert.strictEqual(queue.findIndex(f), -1, '不该收到的消息'); };
  w.put = (o) => w.send(JSON.stringify(o));
  return new Promise((r, j) => { w.on('open', () => r(w)); w.on('error', j); });
}

test('会议：叫自己账号名下的设备共享屏幕（共享码经信令发给设备）', { skip: hasMediasoup ? false : '没装 mediasoup' }, async () => {
  const s = await startServer();
  const socks = [];
  const keep = (x) => { socks.push(x); return x; };
  const device = async (id, caps) => {
    const h = keep(await sig(s.sig));
    h.put({ type: 'host', key: s.hostKey, id, secret: ('s' + id).repeat(3), name: '机器' + id.slice(-1), version: '0.12.115', caps });
    await h.next((m) => m.type === 'ok');
    return h;
  };
  try {
    // 三台设备：自己名下能共享的、自己名下版本旧的、别人的
    const mine = await device('100000001', ['meet1']);
    const old = await device('100000002', []);
    const other = await device('100000003', ['meet1']);
    const c = keep(await sig(s.sig));
    c.put({ type: 'auth', token: s.token });
    await c.next((m) => m.type === 'ok');
    for (const id of ['100000001', '100000002']) { c.put({ type: 'device-bind', rid: id, device: id, secret: ('s' + id).repeat(3) }); assert.strictEqual((await c.next((m) => m.type === 'reply' && m.rid === id)).ok, true); }

    const a = keep(await peer(s.ws));
    const { room } = await a.call('create', { token: s.token, title: '周会' });
    await assert.rejects(a.call('share-devices'), /还没进会议/);
    await a.call('join', { room, token: s.token, name: '老张' });
    const g = keep(await peer(s.ws));
    await g.call('join', { room, name: '访客' });

    // 只列自己名下、在线、能共享的；没登录的人一台也没有，也叫不动任何设备
    assert.deepStrictEqual((await a.call('share-devices')).list.map((d) => [d.id, d.name]), [['100000001', '机器1']]);
    assert.deepStrictEqual(await g.call('share-devices'), { list: [] });
    await assert.rejects(g.call('share-via', { device: '100000001' }), /要登录账号/);
    await assert.rejects(a.call('share-via', { device: '100000003' }), /不是你账号名下/);
    await assert.rejects(a.call('share-via', { device: '100000002' }), /不在线，或者不是你账号名下/);
    await assert.rejects(a.call('share-via', { device: '999999999' }), /不在线/);
    await other.none((m) => m.type === 'meet-share');
    await old.none((m) => m.type === 'meet-share', 50);

    // 叫自己的设备：设备收到共享码（页面拿不到），凭它进来推
    assert.deepStrictEqual(await a.call('share-via', { device: '100000001' }), { ttl: 120 });
    const ms = await mine.next((m) => m.type === 'meet-share');
    assert.deepStrictEqual([ms.title, ms.from, typeof ms.token], ['周会', '老张', 'string']);
    const x = keep(await peer(s.ws));
    assert.deepStrictEqual(await x.call('companion', { token: ms.token }), { title: '周会', name: '老张' });
    await x.call('publish', { sdp: OFFER });
    assert.strictEqual((await a.ev('companion')).on, true);
    assert.strictEqual((await g.ev('produce')).producer.source, 'screen');

    // 允许别人请求控制那台电脑：开了别人才看得到设备码；后进来的人也看得到；停止共享时收回
    await assert.rejects(g.call('share-control', { on: true }), /没有在用客户端共享/);
    await a.call('share-control', { on: true });
    const ja2 = await a.call('share-devices');
    assert.ok(ja2.list.length);
    const ctl = await g.ev('screen-ctl');
    assert.deepStrictEqual([ctl.device, typeof ctl.peer], ['100000001', 'string']);
    const late = keep(await peer(s.ws));
    assert.strictEqual((await late.call('join', { room, name: '后来的' })).peers.find((q) => q.id === ctl.peer).ctl, '100000001');
    await a.call('share-control', { on: false });
    assert.strictEqual((await g.ev('screen-ctl')).device, '');
    await a.call('share-control', { on: true });
    await g.ev('screen-ctl');
    await a.call('companion-stop');
    assert.strictEqual((await g.ev('screen-ctl')).device, '');
  } finally {
    socks.forEach((q) => { try { q.terminate(); } catch {} });
    s.stop();
  }
});

test('会议：联席主持人、转让主持人', { skip: hasMediasoup ? false : '没装 mediasoup' }, async () => {
  const s = await startServer();
  const socks = [];
  const open = async () => { const p = await peer(s.ws); socks.push(p); return p; };
  try {
    const a = await open();
    const { room } = await a.call('create', { token: s.token });
    const ja = await a.call('join', { room, token: s.token });
    const b = await open(), c = await open(), d = await open();
    const jb = await b.call('join', { room, name: '小乙' });
    const jc = await c.call('join', { room, name: '小丙' });
    const jd = await d.call('join', { room, name: '小丁' });

    // 只有主持人能指定；指定后所有人知道
    await assert.rejects(b.call('cohost', { peer: jc.me }), /只有主持人能指定/);
    await a.call('cohost', { peer: jb.me });
    assert.deepStrictEqual(await c.ev('cohost'), { ev: 'cohost', peer: jb.me, on: true });
    await a.call('cohost', { peer: jc.me });
    // 联席能管会议：改设置、静音、放下别人的手、看等候名单、放行、请普通成员离开
    await b.call('set', { waiting: true });
    await d.call('hand', { on: true });
    await b.call('hand', { peer: jd.me, on: false });
    await b.call('mute', { all: true });
    const e = await open();
    await e.call('join', { room, name: '小戊' });
    const w = await b.next((m) => m.ev === 'waiting' && m.list.length === 1);
    await c.next((m) => m.ev === 'waiting' && m.list.length === 1);
    await a.next((m) => m.ev === 'waiting' && m.list.length === 1);
    await d.none((m) => m.ev === 'waiting');
    await b.call('admit', { peer: w.list[0].id });
    const je = (await e.ev('admitted')).data;
    assert.deepStrictEqual(je.peers.filter((x) => x.cohost).map((x) => x.name).sort(), ['小丙', '小乙']);
    // 联席做不了的：请主持人或别的联席离开、结束会议、指定联席、转让
    await assert.rejects(b.call('kick', { peer: ja.me }), /联席主持人不能/);
    await assert.rejects(b.call('kick', { peer: jc.me }), /联席主持人不能/);
    await assert.rejects(b.call('end'), /只有主持人能结束/);
    await assert.rejects(b.call('host-give', { peer: jc.me }), /只有主持人能转让/);
    await b.call('kick', { peer: je.me });
    await e.gone;
    // 取消联席：马上管不了了
    await a.call('cohost', { peer: jc.me, on: false });
    await assert.rejects(c.call('set', { lock: true }), /只有主持人/);

    // 联席断线后凭重连凭据回来还是联席
    b.terminate();
    await a.next((m) => m.ev === 'left' && m.peer === jb.me);
    const b2 = await open();
    const jb2 = await b2.call('join', { room, rejoin: jb.key });
    assert.strictEqual((await a.next((m) => m.ev === 'joined' && m.peer.id === jb2.me)).peer.cohost, true);
    await b2.call('set', { waiting: false });

    // 转让主持人：对方成了主持人，自己变回普通成员
    await a.call('host-give', { peer: jd.me });
    assert.strictEqual((await c.ev('host')).peer, jd.me);
    await assert.rejects(a.call('end'), /只有主持人能结束/);
    // 主持人掉线：优先交给联席
    d.terminate();
    assert.strictEqual((await c.next((m) => m.ev === 'host' && m.peer !== jd.me)).peer, jb2.me);
  } finally {
    socks.forEach((q) => { try { q.terminate(); } catch {} });
    s.stop();
  }
});

test('会议：个人会议号、预约的会议、多个转发进程', { skip: hasMediasoup ? false : '没装 mediasoup' }, async () => {
  const s = await startServer({ workers: 2 });
  const socks = [];
  const open = async () => { const p = await peer(s.ws); socks.push(p); return p; };
  try {
    const a = await open();
    await assert.rejects(a.call('my-meetings', {}), /要先登录账号/);
    // 个人会议号：9 位数字，固定
    const m1 = await a.call('my-meetings', { token: s.token });
    assert.match(m1.personal.id, /^[1-9]\d{8}$/);
    assert.deepStrictEqual([m1.personal.title, m1.personal.personal, m1.personal.live, m1.list], ['admin 的个人会议室', true, 0, []]);
    assert.strictEqual((await a.call('my-meetings', { token: s.token })).personal.id, m1.personal.id);

    // 预约：时间要像样；存下来能改能删
    const start = Date.now() + 3600e3;
    await assert.rejects(a.call('meeting-save', { token: s.token, title: '周会' }), /开始时间不对/);
    await assert.rejects(a.call('meeting-save', { token: s.token, title: '周会', start: Date.now() - 3 * 24 * 3600e3 }), /开始时间不对/);
    const sv = await a.call('meeting-save', { token: s.token, title: ' 周会 ', pass: 'k9', start, minutes: 5, waiting: true });
    assert.deepStrictEqual([sv.title, sv.pass, sv.start, sv.minutes, sv.waiting, sv.muteOnJoin, sv.personal, sv.live], ['周会', 'k9', start, 15, true, false, false, 0]);
    assert.match(sv.id, /^[1-9]\d{8}$/);
    assert.deepStrictEqual((await a.call('meeting-save', { token: s.token, id: sv.id, title: '周会（改）', pass: 'k9', start, minutes: 90, waiting: true })).minutes, 90);
    await assert.rejects(a.call('meeting-save', { token: s.token, id: '123456789', title: 'x', start }), /没有这场会议/);
    assert.deepStrictEqual((await a.call('my-meetings', { token: s.token })).list.map((x) => [x.id, x.title]), [[sv.id, '周会（改）']]);

    // 还没人进：看得到名称和时间；进的时候才开房间，带着预约时定的密码和设置；会议号里的空格、横线不碍事
    const g = await open();
    assert.deepStrictEqual(await g.call('peek', { room: sv.id.slice(0, 3) + ' ' + sv.id.slice(3, 6) + '-' + sv.id.slice(6) }), { title: '周会（改）', pass: true, n: 0, max: 16, start });
    await assert.rejects(g.call('join', { room: sv.id, name: '早到的' }), /要密码/);
    const jg = await g.call('join', { room: sv.id, name: '早到的', pass: 'k9' });
    assert.deepStrictEqual([jg.title, jg.host, jg.settings.waiting], ['周会（改）', jg.me, true]);
    // 发起人后进来：不用密码、不用等候，接过主持人
    const ja = await a.call('join', { room: sv.id, token: s.token });
    assert.strictEqual(ja.host, ja.me);
    assert.strictEqual((await g.ev('host')).peer, ja.me);
    assert.strictEqual((await a.call('my-meetings', { token: s.token })).list[0].live, 2);
    // 正开着时改名称、密码：马上生效
    await a.call('meeting-save', { token: s.token, id: sv.id, title: '周会', pass: 'new', start, minutes: 90 });
    const h = await open();
    assert.deepStrictEqual(await h.call('peek', { room: sv.id }), { title: '周会', pass: true, n: 2, max: 16 });
    await assert.rejects(h.call('join', { room: sv.id, name: '小辛', pass: 'k9' }), /密码不对/);

    // 个人会议室和预约的会议同时开着：两个转发进程各带一个，端口不同
    const p2 = await open();
    const jp = await p2.call('join', { room: m1.personal.id, token: s.token });
    const t1 = await a.call('transport', { dir: 'send' }), t2 = await p2.call('transport', { dir: 'send' });
    const port = (t) => t.iceCandidates.find((c) => c.protocol === 'udp').port;
    assert.strictEqual(Math.abs(port(t1) - port(t2)), 2);
    assert.strictEqual(jp.title, 'admin 的个人会议室');

    // 结束了记录还在，能再开；删掉预约的；个人会议室删不掉
    a.send(JSON.stringify({ type: 'end' }));
    await g.gone;
    const g2 = await open();
    assert.strictEqual((await g2.call('peek', { room: sv.id })).n, 0);
    const a2 = await open();
    await a2.call('meeting-del', { token: s.token, id: sv.id });
    await assert.rejects(a2.call('meeting-del', { token: s.token, id: m1.personal.id }), /没有这场会议/);
    await assert.rejects(g2.call('peek', { room: sv.id }), /没有这个会议/);
    // 乱猜会议号：次数多了先歇着
    let last = '';
    for (let i = 0; i < 21; i++) last = await g2.call('peek', { room: String(200000000 + i) }).then(() => '', (e) => e.message);
    assert.match(last, /次数太多/);
  } finally {
    socks.forEach((q) => { try { q.terminate(); } catch {} });
    s.stop();
  }
});
