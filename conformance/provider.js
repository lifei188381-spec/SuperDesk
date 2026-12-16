// 服务方一致性测试（docs/spec.md 附录 A 的“服务方”一栏）。
// 只依赖规范，不依赖任何一家的实现：给一个站点地址，自己扮设备和控制端去连，逐条检查。
//
//   const { run } = require('./provider');
//   const results = await run({ site: 'https://desk.example.com', hostKey, token });
//
// 每条结果：{ id, title, ref, status: 'pass' | 'fail' | 'skip', detail }
//
// 会在对方站点留下的痕迹：登记两三个随机设备码（名字以“一致性测试”开头）；记 2 次失败的接入
// （P-2、P-3，样板实现同一地址 15 分钟内满 5 次会锁，所以别连着跑三遍）；P-17 会让两个测试设备码各占一个组网地址；P-18 要账号令牌（管理员账号才看得到测试设备）；P-10 会把测试账号的
// 密码核对限额用掉一部分，P-19 会把它“请求同意”的限额用掉一部分（请求发给测试自己扮的设备，不会真的弹窗）。
const crypto = require('node:crypto');
const WebSocket = require('ws');

const QUIET = 700; // “不该收到”的等待时间（毫秒）
const rid9 = () => String(100000000 + crypto.randomInt(900000000));
const secret = () => crypto.randomBytes(24).toString('base64url');

/** 一条信令连接：put 发消息，next(f) 等一条符合条件的，none(f) 确认一段时间内没有 */
function sock(url) {
  const w = new WebSocket(url), queue = [], waiters = [];
  w.on('message', (b) => {
    let m;
    try { m = JSON.parse(b); } catch { return; }
    const i = waiters.findIndex((x) => x.f(m));
    if (i >= 0) waiters.splice(i, 1)[0].r(m); else queue.push(m);
  });
  w.next = (f, ms = 5000) => new Promise((r, j) => {
    const i = queue.findIndex(f);
    if (i >= 0) return r(queue.splice(i, 1)[0]);
    const x = { f, r };
    waiters.push(x);
    setTimeout(() => { const k = waiters.indexOf(x); if (k >= 0) { waiters.splice(k, 1); j(new Error('等不到应答')); } }, ms);
  });
  w.none = (f, ms = QUIET) => w.next(f, ms).then((m) => { throw new Error('不该收到：' + JSON.stringify(m).slice(0, 200)); }, () => {});
  w.put = (o) => w.send(JSON.stringify(o));
  w.isOpen = () => w.readyState === WebSocket.OPEN;
  w.closed = new Promise((r) => w.on('close', r));
  w.shut = () => { try { w.terminate(); } catch {} };
  return new Promise((r, j) => { w.on('open', () => r(w)); w.on('error', (e) => j(new Error('连不上信令：' + e.message))); });
}
const withTimeout = (p, ms, why) => Promise.race([p, new Promise((_, j) => setTimeout(() => j(new Error(why)), ms))]);

class Skip extends Error {}
const skip = (why) => { throw new Skip(why); };
const must = (cond, why) => { if (!cond) throw new Error(why); };
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

/**
 * @param {object} o
 * @param {string} o.site       站点地址（http(s)://主机[:端口]）
 * @param {string} [o.hostKey]  接入密钥；不给就用声明里公布的
 * @param {string} [o.token]    一个普通账号的令牌；或者给 username + password 让测试自己登录
 * @param {string} [o.turnSecret] 中继的共享密钥（自建时给，用来按公式验下发的凭证）
 * @param {(r: object) => void} [o.onResult] 每条出结果时回调
 */
async function run(o) {
  const site = String(o.site || '').replace(/\/+$/, '');
  const results = [], open = [];
  const ctx = { decl: null, ws: site.replace(/^http/, 'ws') + '/ws', hostKey: o.hostKey || '', token: o.token || '' };

  const check = async (id, ref, title, fn) => {
    const r = { id, ref, title, status: 'pass', detail: '' };
    try {
      const d = await fn();
      if (typeof d === 'string') r.detail = d;
    } catch (e) {
      r.status = e instanceof Skip ? 'skip' : 'fail';
      r.detail = e.message;
    }
    // 每条用完自己的连接就关掉（免登录入口对同一地址的并发连接数有上限）
    if (open.length) {
      const mine = open.splice(0);
      mine.forEach((w) => w.shut());
      await Promise.race([Promise.all(mine.map((w) => w.closed)), new Promise((x) => setTimeout(x, 1000))]);
      await new Promise((x) => setTimeout(x, 50));
    }
    results.push(r);
    if (o.onResult) o.onResult(r);
  };
  const conn = async () => { const w = await sock(ctx.ws); open.push(w); return w; };

  /** 扮一台设备注册上去 */
  const host = async (extra = {}) => {
    if (!ctx.hostKey && !ctx.openHost) skip('这家要接入密钥，而声明里没公布，也没用 --host-key 给');
    const w = await conn();
    const me = { id: rid9(), secret: secret(), ...extra };
    w.put({ type: 'host', key: ctx.hostKey, id: me.id, secret: me.secret, name: '一致性测试 ' + me.id.slice(-4), platform: 'linux', version: '99.0.0', caps: ['gpake1', 'norelay'], ...(extra.msg || {}) });
    const m = await w.next((x) => x.type === 'ok' || x.type === 'denied');
    must(m.type === 'ok', '设备注册被拒：' + JSON.stringify(m));
    return Object.assign(w, { id: me.id, secret: me.secret, ok: m });
  };
  /** 扮一个控制端进入：有令牌用令牌，否则走免登录 */
  const ctl = async (how) => {
    const mode = how || (ctx.token ? 'auth' : ctx.decl && ctx.decl.rendezvous && ctx.decl.rendezvous.guest ? 'anon' : '');
    if (mode === 'auth' && !ctx.token) skip('没有账号令牌（--token 或 --user/--pass）');
    if (mode === 'anon' && !(ctx.decl && ctx.decl.rendezvous && ctx.decl.rendezvous.guest)) skip('这家没开放免登录入口');
    if (!mode) skip('没有账号令牌，这家也没开放免登录入口');
    const w = await conn();
    w.put(mode === 'auth' ? { type: 'auth', token: ctx.token } : { type: 'anon' });
    const m = await w.next((x) => x.type === 'ok' || x.type === 'denied');
    must(m.type === 'ok', '控制端进入被拒：' + JSON.stringify(m));
    return Object.assign(w, { mode, ok: m });
  };
  /** 建一次会话，返回 [控制端, 设备, sid] */
  const session = async (c, h, extra = {}) => {
    c.put({ type: 'connect', device: h.id, gp: true, ...extra });
    const cs = await c.next((x) => x.type === 'session' || x.type === 'error');
    must(cs.type === 'session', '建不了会话：' + JSON.stringify(cs));
    const hs = await h.next((x) => x.type === 'session');
    must(hs.sid === cs.sid, '两边拿到的会话号不一样');
    return { sid: cs.sid, cs, hs };
  };

  // ---- 声明 ----
  await check('P-1', '7', '声明能匿名、跨域读到，必填字段齐全', async () => {
    const res = await fetch(site + '/.well-known/superdesk');
    must(res.ok, '读声明得到 HTTP ' + res.status);
    must(res.headers.get('access-control-allow-origin') === '*', '没有 Access-Control-Allow-Origin: *');
    const d = await res.json();
    must(d.v === 1, 'v 不是 1');
    must(d.identity && d.identity.proto === 'sd1', 'identity.proto 不是 sd1');
    if (d.rendezvous) {
      must(/^wss?:\/\//.test(d.rendezvous.ws || ''), 'rendezvous.ws 不是 ws(s):// 地址');
      must(typeof d.rendezvous.guest === 'boolean', 'rendezvous.guest 不是布尔值');
      ctx.ws = o.ws || d.rendezvous.ws;
      if (!ctx.hostKey && d.rendezvous.hostKey) ctx.hostKey = d.rendezvous.hostKey;
      must(d.rendezvous.openHost === undefined || typeof d.rendezvous.openHost === 'boolean', 'rendezvous.openHost 不是布尔值');
      ctx.openHost = d.rendezvous.openHost === true;
    }
    if (d.turn) must(Array.isArray(d.turn.urls) && d.turn.format === 'turn-rest', 'turn 字段不合规（要有 urls，format 为 turn-rest）');
    ctx.decl = d;
  });
  if (!ctx.decl || !ctx.decl.rendezvous) {
    await check('P-*', '4', '会合', async () => skip(ctx.decl ? '这家不提供会合' : '读不到声明，后面的不测了'));
    return results;
  }

  // ---- 账号（可选）：给了账号密码就先登录 ----
  if (!ctx.token && o.username) {
    await check('A-1', '9', '账号接口：登录得到令牌', async () => {
      const res = await fetch(site + '/api/login', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username: o.username, password: o.password }) });
      const d = await res.json().catch(() => ({}));
      must(res.ok && typeof d.token === 'string' && d.token, '登录失败：HTTP ' + res.status + ' ' + (d.error || ''));
      must(d.user && d.user.id !== undefined && typeof d.user.name === 'string', '应答里没有 user.id / user.name');
      ctx.token = d.token;
    });
  }

  try {
    // ---- 进入 ----
    await check('P-4', '4.2', '无效令牌的 auth 被拒；没开放免登录时 anon 被拒', async () => {
      const a = await conn();
      a.put({ type: 'auth', token: 'x'.repeat(40) });
      must((await a.next((m) => m.type === 'denied' || m.type === 'ok')).type === 'denied', '无效令牌没有被拒');
      await withTimeout(a.closed, 3000, '拒绝之后没有关闭连接');
      const b = await conn();
      b.put({ type: 'anon' });
      const m = await b.next((x) => x.type === 'denied' || x.type === 'ok');
      if (ctx.decl.rendezvous.guest) must(m.type === 'ok' && m.anon === true, '声明说开放免登录，anon 却没得到 ok（anon: true）');
      else must(m.type === 'denied', '声明说不开放免登录，anon 却被接受了');
    });

    await check('P-11', '4.2', '免登录连接拿不到带凭证的中继、拿不到设备列表', async () => {
      const c = await ctl('anon');
      must(Array.isArray(c.ok.ice), 'ok 里没有 ice 数组');
      must(c.ok.ice.every((x) => !x.username && !x.credential), 'ice 里有带凭证的中继');
      c.put({ type: 'devices', rid: 'conf-1' });
      await c.none((m) => m.type === 'devices' || (m.type === 'reply' && m.ok));
    });

    await check('P-14', '0.4', '不认识的消息类型：不断开，也不影响之后的消息', async () => {
      const h = await host(), c = await ctl();
      c.put({ type: 'x-conformance-unknown', a: 1 });
      h.put({ type: 'x-conformance-unknown', a: 1 });
      await new Promise((r) => setTimeout(r, 300));
      must(c.isOpen() && h.isOpen(), '发了不认识的消息之后连接被断开');
      await session(c, h);
    });

    // ---- 建立会话 ----
    await check('P-5', '4.4', '不带 gp: true 的 connect 得到 need-pass，设备收不到 session', async () => {
      const h = await host(), c = await ctl();
      c.put({ type: 'connect', device: h.id });
      const m = await c.next((x) => x.type === 'error' || x.type === 'session');
      must(m.type === 'error' && m.code === 'need-pass' && m.gp === true, '应答不是 {type: error, code: need-pass, gp: true}：' + JSON.stringify(m));
      await h.none((x) => x.type === 'session');
    });

    await check('P-6', '4.4', 'connect 里带的密码字段到不了设备；session 的字段齐全', async () => {
      const h = await host(), c = await ctl();
      const mark = 'conf-' + crypto.randomBytes(6).toString('hex');
      const { cs, hs } = await session(c, h, { password: mark, pass: mark, secret: mark, opts: { fps: 30 } });
      must(!JSON.stringify(hs).includes(mark), 'connect 里的密码字段被转给了设备');
      must(hs.gp === true, '给设备的 session 没带 gp: true');
      must(same(hs.opts, { fps: 30 }), 'opts 没有原样带给设备');
      const d = cs.device || {};
      must(d.id === h.id && typeof d.name === 'string' && Array.isArray(d.caps) && d.caps.includes('gpake1'), '给控制端的 session.device 缺 id / name / caps');
      if (c.mode === 'anon') must(hs.guest === true, '免登录的来访没有标 guest: true');
    });

    await check('P-7', '4.4', 'signal.data 原样到达另一方；第三方发的同 sid 消息被丢弃', async () => {
      const h = await host(), c = await ctl(), third = await ctl();
      const { sid } = await session(c, h);
      const d1 = { sdp: { type: 'offer', sdp: 'v=0\r\na=fingerprint:sha-256 AB:CD\r\n' }, auth: { v: 1, pub: 'p', sig: 's' }, 'x-未知字段': [1, 'é', { z: null }], n: 1.5 };
      h.put({ type: 'signal', sid, data: d1 });
      must(same((await c.next((m) => m.type === 'signal' && m.sid === sid)).data, d1), '设备 → 控制端的 data 被改动了');
      const d2 = { candidate: { candidate: 'candidate:1 1 udp 1 192.0.2.1 9 typ host', sdpMid: '0', sdpMLineIndex: 0 } };
      c.put({ type: 'signal', sid, data: d2 });
      must(same((await h.next((m) => m.type === 'signal' && m.sid === sid)).data, d2), '控制端 → 设备的 data 被改动了');
      third.put({ type: 'signal', sid, data: { denied: '第三方' } });
      third.put({ type: 'end', sid });
      await Promise.all([h.none((m) => m.sid === sid), c.none((m) => m.sid === sid)]);
    });

    await check('P-8', '4.4', '一方 end 或断开，另一方收到 end', async () => {
      const h = await host(), c = await ctl();
      const a = await session(c, h);
      c.put({ type: 'end', sid: a.sid });
      await h.next((m) => m.type === 'end' && m.sid === a.sid).catch(() => must(false, '控制端发 end，设备没收到'));
      const b = await session(c, h);
      c.shut();
      await h.next((m) => m.type === 'end' && m.sid === b.sid).catch(() => must(false, '控制端断开，设备没收到 end'));
      const c2 = await ctl();
      const d = await session(c2, h);
      h.shut();
      await c2.next((m) => m.type === 'end' && m.sid === d.sid).catch(() => must(false, '设备断开，控制端没收到 end'));
    });

    await check('P-13', '4.4', '设备不在线和设备码不存在，回的 error 一样', async () => {
      const h = await host(), c = await ctl();
      const gone = h.id;
      h.shut();
      await new Promise((r) => setTimeout(r, 300));
      const ask = async (id) => { c.put({ type: 'connect', device: id, gp: true }); return c.next((m) => m.type === 'error' || m.type === 'session'); };
      const a = await ask(gone), b = await ask(rid9());
      must(a.type === 'error' && b.type === 'error', '没有得到 error');
      must(same(a, b), '两种情况的应答不一样，能据此枚举设备码：' + JSON.stringify(a) + ' / ' + JSON.stringify(b));
    });

    await check('P-16', '4.4', '没报 gpake1 的设备：不给它建会话', async () => {
      const h = await host({ msg: { caps: [] } }), c = await ctl();
      c.put({ type: 'connect', device: h.id, gp: true });
      must((await c.next((m) => m.type === 'error' || m.type === 'session')).type === 'error', '给没报 gpake1 的设备建了会话');
      await h.none((m) => m.type === 'session');
    });

    // ---- 设备注册 ----
    await check('P-15', '4.3', '同一设备码、注册口令正确的新连接顶掉旧的', async () => {
      const a = await host();
      const b = await host({ id: a.id, secret: a.secret });
      await withTimeout(a.closed, 3000, '旧的那条设备连接没有被关掉');
      const c = await ctl();
      await session(c, b);
    });

    await check('P-17', '11.1', '组网开放网段：只下发合格的私有网段、最多 8 个，关了组网或下线就撤掉', async () => {
      const net = { caps: ['gpake1', 'norelay', 'net1'], net: true };
      const a = await host({ msg: { ...net, subnets: ['192.168.77.0/24', '0.0.0.0/0', '8.8.8.0/24', '192.168.77.9/24'] } });
      if (!a.ok.net) skip('这家没有组网（ok 里没有 net）');
      const mesh = a.ok.net;
      const b = await host({ msg: net });
      // 谁和谁互通还没进规范。样板实现要求设备登录了账号、同账号（或受邀的账号）之间才通：
      // 有账号令牌就用它的 device-bind 把两台测试设备登记到这个账号名下，测完解除。别家不认这条消息也没关系，下面照样按名单判断
      let acct = null;
      const bindBoth = (type) => [a, b].forEach((h) => acct.put({ type, rid: type + h.id, device: h.id, secret: h.secret }));
      if (ctx.token) {
        try { acct = await ctl('auth'); bindBoth('device-bind'); } catch { acct = null; }
      }
      try {
      const seen = (f) => b.next((m) => m.type === 'net-peers' && (m.list || []).some((x) => x.id === a.id && f(x)), 3000).then((m) => m.list.find((x) => x.id === a.id));
      let e;
      try { e = await seen(() => true); } catch { skip('两台测试设备在这家不算能互通的设备（名单里没有对方；样板实现要给账号令牌）'); }
      must(Array.isArray(e.subnets), 'net-peers 的条目里没有 subnets');
      must(same(e.subnets, ['192.168.77.0/24']), '下发的网段不对（默认路由、公网、主机位不为 0 的都该丢掉）：' + JSON.stringify(e.subnets));
      // 和组网自己的网段重叠的不下发
      const [o1, o2] = mesh.ip.split('.');
      a.put({ type: 'net-on', on: true, subnets: [`${o1}.${o2}.0.0/16`, '192.168.78.0/24'] });
      e = await seen((x) => x.subnets.includes('192.168.78.0/24'));
      must(same(e.subnets, ['192.168.78.0/24']), '和组网网段重叠的也下发了：' + JSON.stringify(e.subnets));
      // 最多 8 个
      a.put({ type: 'net-on', on: true, subnets: Array.from({ length: 12 }, (_, i) => `192.168.${100 + i}.0/24`) });
      e = await seen((x) => x.subnets.length > 1);
      must(e.subnets.length <= 8, '一台设备转告了超过 8 个网段：' + e.subnets.length);
      a.put({ type: 'net-on', on: false, subnets: ['192.168.78.0/24'] });
      e = await seen((x) => !x.on);
      must(same(e.subnets, []), '关了组网，网段还在：' + JSON.stringify(e.subnets));
      // 下线：撤掉
      a.put({ type: 'net-on', on: true, subnets: ['192.168.79.0/24'] });
      await seen((x) => x.subnets.includes('192.168.79.0/24'));
      a.shut();
      e = await seen((x) => !x.on);
      must(same(e.subnets, []), '设备下线了，网段还在：' + JSON.stringify(e.subnets));
      } finally {
        if (acct) { try { bindBoth('device-unbind'); await acct.next((m) => m.rid === 'device-unbind' + b.id, 2000); } catch {} }
      }
    });

    await check('P-18', '5.4', '网络可达性：设备自报的 reach 合规的原样进设备列表、变了跟着变，不合规的当没报', async () => {
      if (!ctx.token) skip('没有账号令牌（设备列表要登录才有）');
      const h = await host({ msg: { reach: { nat: 'easy', v6: true } } });
      const c = await ctl('auth');
      // 列表里找这台测试设备：只有管理员账号（或把它记进了设备簿的账号）看得到别人挂上来的设备，看不到就跳过
      const entry = (f, ms = 3000) => c.next((m) => m.type === 'devices' && (m.list || []).some((x) => x.id === h.id && f(x)), ms).then((m) => m.list.find((x) => x.id === h.id));
      let e;
      try { e = await entry(() => true); } catch { skip('测试设备不在这个账号的设备列表里（管理员账号才看得到）'); }
      must('reach' in e, '设备列表的条目里没有 reach');
      must(same(e.reach, { nat: 'easy', v6: true }), '注册时报的 reach 没有原样进列表：' + JSON.stringify(e.reach));
      h.put({ type: 'reach', nat: 'hard', v6: false });
      e = await entry((x) => x.reach && x.reach.nat === 'hard');
      must(same(e.reach, { nat: 'hard', v6: false }), 'reach 消息之后列表不对：' + JSON.stringify(e.reach));
      h.put({ type: 'reach', nat: 'x-unknown-kind', v6: 'yes' });
      e = await entry((x) => x.reach === null);
      // 下线后不再声称它能直连
      h.put({ type: 'reach', nat: 'open', v6: false });
      await entry((x) => x.reach && x.reach.nat === 'open');
      h.shut();
      e = await entry((x) => !x.online);
      must(!e.reach, '设备下线了，reach 还在：' + JSON.stringify(e.reach));
    });

    await check('P-12', '5.2', '下发的中继凭证符合 5.2 的格式', async () => {
      const h = await host();
      const relays = (h.ok.ice || []).filter((x) => x.username);
      if (!relays.length) skip('这家没有下发带凭证的中继');
      for (const r of relays) {
        const m = /^(\d{9,11})(?::.{1,64})?$/.exec(r.username);
        must(m, '用户名不是 <到期时间>[:<标签>]：' + r.username);
        must(Number(m[1]) * 1000 > Date.now(), '凭证已经过期');
        if (o.turnSecret) must(crypto.createHmac('sha1', o.turnSecret).update(r.username).digest('base64') === r.credential, '口令不是 base64(HMAC-SHA1(密钥, 用户名))');
      }
      let note = o.turnSecret ? '已用共享密钥验过口令' : '没给共享密钥，只查了格式';
      if (ctx.token && ctx.decl.turn && ctx.decl.turn.credentials) {
        const res = await fetch(ctx.decl.turn.credentials, { headers: { Authorization: 'Bearer ' + ctx.token } });
        const d = await res.json().catch(() => ({}));
        must(res.ok && typeof d.username === 'string' && typeof d.password === 'string' && Number.isFinite(d.ttl) && Array.isArray(d.uris), '取凭证接口的应答不是 {username, password, ttl, uris}');
        if (o.turnSecret) must(crypto.createHmac('sha1', o.turnSecret).update(d.username).digest('base64') === d.password, '取凭证接口给的口令不对');
        const anon = await fetch(ctx.decl.turn.credentials);
        must(anon.status === 401 || anon.status === 403, '取凭证接口不带令牌也能用');
        note += '；取凭证接口正常';
      }
      return note;
    });

    // ---- pair 转交 ----
    await check('P-9', '4.5', 'pair.data 原样转交；from / to 能对上；acct 如实', async () => {
      const h = await host(), c = await ctl();
      const sid = crypto.randomBytes(16).toString('base64url');
      const d0 = { v: 1, k: 'guest', sid, step: 0, 'x-未知': ['é', 1] };
      c.put({ type: 'pair', device: h.id, data: d0 });
      const m = await h.next((x) => x.type === 'pair');
      must(same(m.data, d0), '控制端 → 设备的 data 被改动了');
      must(typeof m.from === 'string' && m.from, '给设备的 pair 没有 from');
      must(typeof m.acct === 'boolean', 'acct 不是布尔值');
      if (c.mode === 'anon') must(m.acct === false, '免登录连接的 acct 不是 false');
      const d1 = { v: 1, k: 'guest', sid, step: 0, kinds: ['temp'], salt: '' };
      h.put({ type: 'pair', to: m.from, data: d1 });
      const back = await c.next((x) => x.type === 'pair');
      must(back.device === h.id && same(back.data, d1), '设备 → 控制端的 data 被改动了，或 device 不对');
      // 不合规的不转交
      c.put({ type: 'pair', device: h.id, data: { v: 1, k: 'guest', sid, step: 0, pad: 'x'.repeat(2100) } });
      must((await c.next((x) => x.type === 'pair')).data.err, '超过 2048 字节的 data 没有被回绝');
      c.put({ type: 'pair', device: h.id, data: { v: 1, k: 'conformance-other', sid, step: 0 } });
      must((await c.next((x) => x.type === 'pair')).data.err, 'k 不是 guest 的 data 没有被回绝');
      await h.none((x) => x.type === 'pair');
      // 不在线
      c.put({ type: 'pair', device: rid9(), data: d0 });
      must((await c.next((x) => x.type === 'pair')).data.err, '设备不在线时没有回带 err 的 pair');
    });

    if (ctx.token && ctx.decl.rendezvous.guest) {
      await check('P-9b', '4.5', '免登录连接发起的 pair：acct 为 false', async () => {
        const h = await host(), c = await ctl('anon');
        c.put({ type: 'pair', device: h.id, data: { v: 1, k: 'guest', sid: 'conf-anon', step: 0 } });
        must((await h.next((x) => x.type === 'pair')).acct === false, '免登录连接的 acct 不是 false');
      });
    }

    await check('P-10', '4.5', 'pair 的 step: 1 超过限额后被拒', async () => {
      const h = await host(), c = await ctl();
      let passed = 0;
      for (let i = 0; i < 40; i++) {
        const sid = 'conf-rate-' + i;
        c.put({ type: 'pair', device: h.id, data: { v: 1, k: 'guest', sid, step: 1, ctl: 'x', kind: 'temp', y: 'x' } });
        const r = await Promise.race([
          c.next((x) => x.type === 'pair' && x.data && x.data.sid === sid && x.data.err).then(() => 'err'),
          h.next((x) => x.type === 'pair' && x.data && x.data.sid === sid).then(() => 'fwd'),
        ]);
        if (r === 'err') return `转交了 ${passed} 次之后开始拒绝`;
        passed++;
      }
      must(false, '连发 40 次 step: 1 都被转交了，没有限流');
    });

    await check('P-19', '4.5', '当面同意的请求（step: "ask"）：没报 ask1 的设备不转交；报了的原样转交；超过限额后被拒', async () => {
      const c = await ctl();
      const ask = (sid) => ({ v: 1, k: 'guest', sid, step: 'ask', ctl: 'x', c: 'x', 'x-未知': ['é', 1] });
      const plain = await host();
      c.put({ type: 'pair', device: plain.id, data: ask('conf-ask-0') });
      const no = await c.next((x) => x.type === 'pair' && x.data && x.data.sid === 'conf-ask-0');
      must(no.data.err && no.data.code === 'noask', '设备没报 ask1 时没有回 code: noask');
      await plain.none((x) => x.type === 'pair');
      const h = await host({ msg: { caps: ['gpake1', 'norelay', 'ask1'] } });
      // 免登录的连接：这家没说可以（ok 里 ask 不是 true）就不转交
      if (c.mode === 'anon' && c.ok.ask !== true) {
        c.put({ type: 'pair', device: h.id, data: ask('conf-ask-1') });
        const r = await c.next((x) => x.type === 'pair' && x.data && x.data.sid === 'conf-ask-1');
        must(r.data.err && r.data.code === 'noask', '免登录连接的请求没有被回绝');
        await h.none((x) => x.type === 'pair');
        return '这家不让免登录的连接请求同意';
      }
      let passed = 0;
      for (let i = 1; i <= 30; i++) {
        const sid = 'conf-ask-' + i;
        c.put({ type: 'pair', device: h.id, data: ask(sid) });
        const r = await Promise.race([
          c.next((x) => x.type === 'pair' && x.data && x.data.sid === sid && x.data.err).then((x) => x),
          h.next((x) => x.type === 'pair' && x.data && x.data.sid === sid).then((x) => x),
        ]);
        if (r.data.err) {
          must(passed > 0, '第一次请求就被回绝了：' + r.data.err);
          return `转交了 ${passed} 次之后开始拒绝`;
        }
        if (!passed) {
          must(same(r.data, ask(sid)), '控制端 → 设备的 data 被改动了');
          must(typeof r.who === 'string' && r.who, '给设备的 pair 没有 who（设备要拿它告诉本机的人是谁想连）');
        }
        passed++;
      }
      must(false, '连发 30 次请求都被转交了，没有限流（弹窗会打扰人，必须限）');
    });

    // ---- 会留下失败记录的放最后 ----
    if (ctx.openHost) await check('P-2', '4.3', '声明了 openHost：不带接入密钥的 host 被接受', async () => {
      const w = await conn();
      w.put({ type: 'host', id: rid9(), secret: secret(), name: '一致性测试', platform: 'linux', version: '99.0.0', caps: ['gpake1'] });
      const m = await w.next((x) => x.type === 'denied' || x.type === 'ok');
      must(m.type === 'ok', '不带接入密钥的注册被拒：' + JSON.stringify(m));
    });
    else await check('P-2', '4.3', '接入密钥不对的 host 被拒', async () => {
      const w = await conn();
      w.put({ type: 'host', key: 'conformance-wrong-key', id: rid9(), secret: secret(), name: '一致性测试', platform: 'linux', version: '99.0.0', caps: ['gpake1'] });
      must((await w.next((m) => m.type === 'denied' || m.type === 'ok')).type === 'denied', '接入密钥不对也注册上了');
      await withTimeout(w.closed, 3000, '拒绝之后没有关闭连接');
    });

    await check('P-3', '4.3', '同一设备码、不同注册口令 → denied，reason 是 id-taken', async () => {
      const a = await host();
      const w = await conn();
      w.put({ type: 'host', key: ctx.hostKey, id: a.id, secret: secret(), name: '一致性测试', platform: 'linux', version: '99.0.0', caps: ['gpake1'] });
      const m = await w.next((x) => x.type === 'denied' || x.type === 'ok');
      must(m.type === 'denied' && m.reason === 'id-taken', '应答不是 {type: denied, reason: id-taken}：' + JSON.stringify(m));
      must(a.isOpen(), '原来那台设备被挤掉了');
    });
  } finally {
    open.forEach((w) => w.shut());
  }
  return results.sort((a, b) => num(a.id) - num(b.id));
}
const num = (id) => (id[0] === 'A' ? 0 : parseFloat(id.slice(2)) + (/b$/.test(id) ? 0.5 : 0));

module.exports = { run };
