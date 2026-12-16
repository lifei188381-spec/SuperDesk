// 会议大屏（docs/meeting-room.md，协议 10.10）：会议室票据、报到、认领、日程、一键入会、投屏（会中 / 空闲）、
// 会里邀请会议室、手机控制器。和 meet.test.js 一样只看信令和转发端的状态，不过真的音视频
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn } = require('node:child_process');
const WebSocket = require('ws');

let hasMediasoup = true;
try { require.resolve('mediasoup'); } catch { hasMediasoup = false; }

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

async function startServer() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-room-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  const meetPort = await freeMeetPort(2);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ turn: { enabled: false }, telemetry: { enabled: false }, meet: { port: meetPort, announcedIp: '127.0.0.1' } }));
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
  return { base, meet: `ws://127.0.0.1:${port}/meet`, sig: `ws://127.0.0.1:${port}/ws`, hostKey: JSON.parse(fs.readFileSync(path.join(dir, 'data.json'), 'utf8')).hostKey, token, pw, stop: () => { proc.removeAllListeners('exit'); proc.kill(); fs.rmSync(dir, { recursive: true, force: true }); } };
}
// 一条 WebSocket：next 等某种消息，ev 等某个事件，call 带回执地发请求（/meet 和 /ws 的应答格式不同，用 reply 区分）
function sock(url, sig) {
  const w = new WebSocket(url), queue = [], waiters = [];
  w.on('message', (b) => { const m = JSON.parse(b); const i = waiters.findIndex((x) => x.f(m)); if (i >= 0) waiters.splice(i, 1)[0].r(m); else queue.push(m); });
  w.next = (f, ms = 5000) => new Promise((r, j) => {
    const at = new Error('等不到消息');
    const i = queue.findIndex(f);
    if (i >= 0) return r(queue.splice(i, 1)[0]);
    const x = { f, r };
    waiters.push(x);
    setTimeout(() => { const k = waiters.indexOf(x); if (k >= 0) { waiters.splice(k, 1); at.message += '，队列里有 ' + JSON.stringify(queue).slice(0, 400); j(at); } }, ms);
  });
  w.ev = (name, ms) => w.next((m) => m.ev === name, ms);
  w.drain = () => { queue.length = 0; };
  w.none = async (f, ms = 300) => { await new Promise((r) => setTimeout(r, ms)); assert.strictEqual(queue.findIndex(f), -1, '不该收到的消息'); };
  w.put = (o) => w.send(JSON.stringify(o));
  let n = 0;
  w.call = async (type, args = {}) => {
    const rid = (sig ? 's' : '') + ++n;
    w.send(JSON.stringify({ type, rid, ...args }));
    const m = await w.next((x) => x.rid === rid && (!sig || x.type === 'reply'));
    if (!m.ok) throw new Error(m.error);
    return m.data;
  };
  w.gone = new Promise((r) => w.on('close', r));
  return new Promise((r, j) => { w.on('open', () => r(w)); w.on('error', j); });
}
const post = async (s, p, body) => { const r = await fetch(s.base + p, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }); return [r.status, await r.json()]; };

const FP = 'sha-256 ' + Array.from({ length: 32 }, (_, i) => (i + 16).toString(16).toUpperCase()).join(':');
const OFFER = [
  'v=0', 'o=- 123 2 IN IP4 127.0.0.1', 's=-', 't=0 0', `a=fingerprint:${FP}`, 'a=group:BUNDLE 0',
  'm=video 9 UDP/TLS/RTP/SAVPF 102', 'c=IN IP4 0.0.0.0', 'a=setup:actpass', 'a=mid:0', 'a=ice-ufrag:abcd', 'a=ice-pwd:abcdefghijklmnopqrstuvwx',
  'a=rtcp-mux', 'a=rtpmap:102 H264/90000', 'a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f',
  'a=ssrc:1111 cname:sd', 'a=sendonly',
].join('\r\n') + '\r\n';

test('会议大屏：票据、报到、认领、改名、日程、预约冲突', { skip: hasMediasoup ? false : '没装 mediasoup' }, async () => {
  const s = await startServer();
  const ID = '300000001', SECRET = 's'.repeat(24);
  const socks = [];
  try {
    // 设备先作为被控端连上过服务器
    const h = await sock(s.sig, true); socks.push(h);
    h.put({ type: 'host', key: s.hostKey, id: ID, secret: SECRET, name: '三楼大会议室电脑', version: '0.12.117', caps: ['gpake1'] });
    await h.next((m) => m.type === 'ok');

    // 票据：私钥不对换不到
    assert.strictEqual((await post(s, '/api/room-ticket', { device: ID, secret: 'x'.repeat(24) }))[0], 403);
    const [st, tk] = await post(s, '/api/room-ticket', { device: ID, secret: SECRET });
    assert.strictEqual(st, 200);
    assert.strictEqual(tk.claimed, false);
    assert.ok(tk.ticket.length > 20 && tk.ttl === 12 * 3600);

    const dev = await sock(s.meet); socks.push(dev);
    await assert.rejects(dev.call('room-hello', { ticket: 'nope' }), /票据不对/);
    let r = await dev.call('room-hello', { ticket: tk.ticket });
    // 没认领：只有名字，没有投屏码、控制码
    assert.deepStrictEqual(r, { device: ID, name: '三楼大会议室电脑', claimed: false, code: '', codeUntil: 0, ctl: '', schedule: [], meeting: null, cast: null });
    // 没认领的大屏投不了屏、开不了会
    const lap0 = await sock(s.meet); socks.push(lap0);
    await assert.rejects(lap0.call('cast', { code: '000000' }), /投屏码不对/);
    await assert.rejects(dev.call('room-adhoc'), /还没登记/);

    // 认领：大屏上显示认领码，管理员在控制台输
    const cl = await sock(s.sig, true); socks.push(cl);
    cl.put({ type: 'auth', token: s.token });
    await cl.next((m) => m.type === 'ok');
    const code = (await post(s, '/api/claim-code', { device: ID, secret: SECRET }))[1].code;
    await cl.call('device-claim', { code });
    r = await dev.ev('room-state');
    assert.strictEqual(r.claimed, true);
    assert.match(r.code, /^\d{6}$/);
    assert.ok(r.ctl.length >= 16);
    // 控制台的设备列表：标成会议室、在线
    const list = (await cl.next((m) => m.type === 'devices' && m.list.some((d) => d.id === ID && d.room && d.room.online))).list;
    assert.deepStrictEqual(list.find((d) => d.id === ID).room, { name: '三楼大会议室电脑', bookable: 'owners', online: true, busy: '' });
    // 改会议室名：大屏马上收到
    assert.deepStrictEqual(await cl.call('room-set', { device: ID, name: '301 会议室', bookable: 'all' }), { name: '301 会议室', bookable: 'all' });
    assert.strictEqual((await dev.ev('room-state')).name, '301 会议室');

    // 预约时能选的会议室
    const me = await sock(s.meet); socks.push(me);
    assert.deepStrictEqual(await me.call('my-rooms', { token: s.token }), { list: [{ id: ID, name: '301 会议室', online: true }] });
    await assert.rejects(me.call('my-rooms', {}), /要先登录/);
    // 别的账号：设成“所有账号都能约”才约得了
    const bob = await cl.call('user-add', { name: 'bob', password: 'bob-pass-123' });
    const bobTok = (await post(s, '/api/login', { username: 'bob', password: 'bob-pass-123' }))[1].token;
    assert.strictEqual((await me.call('my-rooms', { token: bobTok })).list.length, 1);
    await cl.call('room-set', { device: ID, bookable: 'owners' });
    assert.strictEqual((await me.call('my-rooms', { token: bobTok })).list.length, 0);
    const start = Date.now() + 5 * 60e3;
    await assert.rejects(me.call('meeting-save', { token: bobTok, title: '偷约', start, minutes: 30, room: ID }), /不能预约这间会议室/);
    assert.ok(bob.id);

    // 预约在这间会议室：大屏的日程里马上有
    const m1 = await me.call('meeting-save', { token: s.token, title: '周会', pass: '1234', start, minutes: 30, room: ID });
    assert.strictEqual(m1.room, ID);
    assert.strictEqual(m1.roomName, '301 会议室');
    let sc = (await dev.ev('room-state')).schedule;
    assert.deepStrictEqual(sc.map((x) => [x.id, x.title, x.minutes, x.by]), [[m1.id, '周会', 30, 'admin']]);
    // 时间重叠的拒绝；错开的可以
    await assert.rejects(me.call('meeting-save', { token: s.token, title: '撞了', start: start + 10 * 60e3, minutes: 30, room: ID }), /已经被预约了（周会）/);
    const m2 = await me.call('meeting-save', { token: s.token, title: '评审', start: start + 30 * 60e3, minutes: 60, room: ID });
    sc = (await dev.ev('room-state')).schedule;
    assert.deepStrictEqual(sc.map((x) => x.title), ['周会', '评审']);
    // 删掉、改到别处：日程跟着变
    await me.call('meeting-del', { token: s.token, id: m2.id });
    assert.deepStrictEqual((await dev.ev('room-state')).schedule.map((x) => x.title), ['周会']);
    await me.call('meeting-save', { token: s.token, id: m1.id, title: '周会', start, minutes: 30, room: '' });
    assert.deepStrictEqual((await dev.ev('room-state')).schedule, []);
    // 同一台设备再报到（页面刷新）：投屏码、控制码不变，旧的那条连接被关掉
    const before = await dev.call('room-state');
    const dev2 = await sock(s.meet); socks.push(dev2);
    const again = await dev2.call('room-hello', { ticket: tk.ticket });
    assert.strictEqual(again.code, before.code);
    assert.strictEqual(again.ctl, before.ctl);
    assert.strictEqual((await dev.ev('closed')).reason, '这台会议室在别处重新连上了');
  } finally {
    for (const x of socks) x.close();
    s.stop();
  }
});

test('会议大屏：一键入会、会中投屏、手机控制器、邀请会议室、空闲投屏', { skip: hasMediasoup ? false : '没装 mediasoup' }, async () => {
  const s = await startServer();
  const ID = '300000002', SECRET = 't'.repeat(24);
  const socks = [];
  try {
    const h = await sock(s.sig, true); socks.push(h);
    h.put({ type: 'host', key: s.hostKey, id: ID, secret: SECRET, name: '大屏', version: '0.12.117', caps: ['gpake1'] });
    await h.next((m) => m.type === 'ok');
    const cl = await sock(s.sig, true); socks.push(cl);
    cl.put({ type: 'auth', token: s.token });
    await cl.next((m) => m.type === 'ok');
    await cl.call('device-claim', { code: (await post(s, '/api/claim-code', { device: ID, secret: SECRET }))[1].code });
    const dev = await sock(s.meet); socks.push(dev);
    let st = await dev.call('room-hello', { ticket: (await post(s, '/api/room-ticket', { device: ID, secret: SECRET }))[1].ticket });
    assert.strictEqual(st.claimed, true);
    await cl.call('room-set', { device: ID, name: '星空厅' });

    // 预约一场带密码、开着等候室的会在这间会议室，管理员先进去
    const admin = await sock(s.meet); socks.push(admin);
    const mt = await admin.call('meeting-save', { token: s.token, title: '周会', pass: '9999', start: Date.now() + 60e3, minutes: 30, waiting: true, room: ID });
    await admin.call('join', { room: mt.id, token: s.token, name: '管理员' });
    // 没预约在这间的会进不了
    const other = await admin.call('meeting-save', { token: s.token, title: '别的会', start: Date.now() + 3600e3, minutes: 30 });
    await assert.rejects(dev.call('room-join', { id: other.id }), /没有预约在这间会议室/);
    // 大屏点“进入”：拿邀请，参会连接凭邀请进（不过密码、等候室），名字是会议室名
    const inv = await dev.call('room-join', { id: mt.id });
    assert.strictEqual(inv.room, mt.id);
    const scr = await sock(s.meet); socks.push(scr);
    const j = await scr.call('join', { room: mt.id, invite: inv.invite });
    assert.strictEqual(j.name, '星空厅');
    assert.ok(!j.waiting);
    // 邀请只能用一次
    const scrX = await sock(s.meet); socks.push(scrX);
    await assert.rejects(scrX.call('join', { room: mt.id, invite: inv.invite }), /要密码/);
    const joined = await admin.ev('joined');
    assert.strictEqual(joined.peer.room, true);
    st = await dev.next((m) => m.ev === 'room-state' && m.meeting);
    assert.deepStrictEqual(st.meeting, { room: mt.id, title: '周会', cast: false, n: 2 });
    // 在会里不能再进别的
    await assert.rejects(dev.call('room-adhoc'), /已经在会议里/);

    // 会中投屏：笔记本凭投屏码拿共享码，投上来的就是会议里的共享屏幕（以会议室的名义）
    const lap = await sock(s.meet); socks.push(lap);
    await assert.rejects(lap.call('cast', { code: st.code === '000000' ? '111111' : '000000', name: '小王' }), /投屏码不对/);
    const c1 = await lap.call('cast', { code: st.code, name: '小王' });
    assert.strictEqual(c1.room, mt.id);
    assert.strictEqual(c1.title, '星空厅');
    const comp = await sock(s.meet); socks.push(comp);
    assert.deepStrictEqual(await comp.call('companion', { token: c1.token }), { title: '周会', name: '星空厅' });
    await comp.call('publish', { sdp: OFFER });
    assert.strictEqual((await scr.ev('companion')).on, true);
    const prod = await admin.ev('produce');
    assert.strictEqual(prod.peer, j.me);
    assert.strictEqual(prod.producer.source, 'screen');
    st = await dev.next((m) => m.ev === 'room-state' && m.cast);
    assert.deepStrictEqual(st.cast, { name: '小王' });
    // 别人再投：正在投屏
    const lap2 = await sock(s.meet); socks.push(lap2);
    await assert.rejects(lap2.call('cast', { code: st.code, name: '小李' }), /小王正在投屏/);

    // 手机控制器：凭控制码连上，看得到状态；指令转给大屏页面；页面报的状态转给手机
    const phone = await sock(s.meet); socks.push(phone);
    await assert.rejects(phone.call('room-ctl', { token: 'nope' }), /控制码不对/);
    const cs = await phone.call('room-ctl', { token: st.ctl });
    assert.strictEqual(cs.name, '星空厅');
    assert.strictEqual(cs.meeting.room, mt.id);
    assert.deepStrictEqual(cs.cast, { name: '小王' });
    await assert.rejects(phone.call('room-cmd', { cmd: 'rm-rf' }), /不认识的指令/);
    await phone.call('room-cmd', { cmd: 'mic', on: false });
    assert.deepStrictEqual(await dev.ev('ctl'), { ev: 'ctl', cmd: 'mic', peer: '', id: '', layout: '', on: false });
    await dev.call('room-report', { state: { mic: false, cam: true, layout: 'share', host: false, people: [{ id: 'a', name: '管理员', host: true, mic: true }] } });
    const ps = await phone.ev('state');
    assert.deepStrictEqual(ps.page, { mic: false, cam: true, layout: 'share', host: false, mod: false, tip: '', people: [{ id: 'a', name: '管理员', host: true, mic: true, room: false }] });
    // 手机上停投屏：服务器直接停
    await phone.call('room-cmd', { cmd: 'stop-cast' });
    assert.deepStrictEqual(await scr.ev('companion'), { ev: 'companion', on: false, reason: '会议室停止了投屏' });
    assert.strictEqual((await comp.ev('closed')).reason, '会议室停止了投屏');
    // 投屏停了之后别人可以投
    await lap2.call('cast', { code: st.code, name: '小李' });

    // 大屏离开会议：控制码换掉，连着的手机断开；投屏码也换
    const oldCode = st.code;
    dev.drain();
    await scr.call('leave');
    assert.match((await phone.ev('closed')).reason, /这场会结束了/);
    st = await dev.next((m) => m.ev === 'room-state' && !m.meeting);
    assert.notStrictEqual(st.ctl, cs.ctl);
    assert.notStrictEqual(st.code, oldCode);

    // 会议里的人输投屏码“邀请会议室”：大屏收到 go，凭邀请进来
    await assert.rejects(admin.call('room-invite', { code: '12' }), /投屏码不对/);
    assert.deepStrictEqual(await admin.call('room-invite', { code: st.code }), { name: '星空厅' });
    const go = await dev.ev('go');
    assert.strictEqual(go.room, mt.id);
    assert.strictEqual(go.by, '管理员');
    const scr2 = await sock(s.meet); socks.push(scr2);
    await scr2.call('join', { room: mt.id, invite: go.invite });
    await dev.next((m) => m.ev === 'room-state' && m.meeting);
    await assert.rejects(admin.call('room-invite', { code: st.code }), /已经在这场会里了/);
    // 主持人结束会议：大屏回到空闲
    dev.drain();
    admin.send(JSON.stringify({ type: 'end', rid: 'e' }));
    assert.strictEqual((await scr2.ev('closed')).reason, '主持人结束了会议');
    st = await dev.next((m) => m.ev === 'room-state' && !m.meeting);

    // 空闲投屏：服务器开一个锁定的投屏房间、叫大屏进去，等大屏进来了才回共享码
    const lap3 = await sock(s.meet); socks.push(lap3);
    const pending = lap3.call('cast', { code: st.code, name: '小张' });
    const go2 = await dev.ev('go');
    assert.strictEqual(go2.cast, true);
    assert.strictEqual(go2.title, '星空厅 投屏');
    const scr3 = await sock(s.meet); socks.push(scr3);
    const j3 = await scr3.call('join', { room: go2.room, invite: go2.invite });
    assert.deepStrictEqual(j3.peers, []);
    const c3 = await pending;
    assert.strictEqual(c3.room, go2.room);
    // 投屏房间是锁着的、要密码：别人进不来
    const stranger = await sock(s.meet); socks.push(stranger);
    await assert.rejects(stranger.call('join', { room: go2.room, name: '路人' }), /要密码/);
    st = await dev.next((m) => m.ev === 'room-state' && m.meeting);
    assert.strictEqual(st.meeting.cast, true);
    const comp3 = await sock(s.meet); socks.push(comp3);
    await comp3.call('companion', { token: c3.token });
    await comp3.call('publish', { sdp: OFFER });
    assert.strictEqual((await scr3.ev('companion')).on, true);
    // 设备列表上显示在投屏
    await cl.next((m) => m.type === 'devices' && m.list.some((d) => d.id === ID && d.room && d.room.busy === 'cast'));
    // 会里的人邀请正在投屏的会议室：拒绝
    const admin2 = await sock(s.meet); socks.push(admin2);
    const mt2 = await admin2.call('create', { token: s.token });
    await admin2.call('join', { room: mt2.room, token: s.token });
    await assert.rejects(admin2.call('room-invite', { code: st.code }), /正在投屏/);
    // 笔记本那头停了（伴随连接断了）：投屏房间收掉，大屏回到空闲
    comp3.close();
    assert.strictEqual((await scr3.ev('closed')).reason, '投屏结束了');
    st = await dev.next((m) => m.ev === 'room-state' && !m.meeting);
    assert.strictEqual(st.cast, null);

    // 临时开会：大屏是主持人
    const ad = await dev.call('room-adhoc');
    assert.strictEqual(ad.title, '星空厅 的会议');
    const scr4 = await sock(s.meet); socks.push(scr4);
    const j4 = await scr4.call('join', { room: ad.room, invite: ad.invite });
    assert.strictEqual(j4.host, j4.me);

    // 大屏的设备通道断了：设备列表上显示离线
    dev.close();
    await cl.next((m) => m.type === 'devices' && m.list.some((d) => d.id === ID && d.room && !d.room.online));
  } finally {
    for (const x of socks) x.close();
    s.stop();
  }
});
