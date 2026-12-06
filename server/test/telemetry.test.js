'use strict';
// 飞行记录仪（server/telemetry.js）的测试：node --test server/test/
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { createTelemetry, normalizeMsg, issueKey, parseTime, envSummary, hashFiles, dayOf } = require('../telemetry');

const DAY = 86400e3;
/** 开一个临时目录里的事件库。clock.t 可以随时改，模拟时间流逝 */
function open(t, extra = {}) {
  const dir = extra.dir || fs.mkdtempSync(path.join(os.tmpdir(), 'sdtele-'));
  const clock = extra.clock || { t: new Date(2026, 11, 4, 12, 0, 0).getTime() };
  const tele = createTelemetry({ dir, timers: false, now: () => clock.t, builds: () => ({ web: 'w-test', server: 's-test', latest: '0.12.47' }), ...extra });
  if (t && !extra.dir) t.after(() => { tele.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  return { tele, dir, clock };
}
const readLines = (dir) => fs.readdirSync(dir).filter((f) => /^events-.*\.jsonl$/.test(f)).sort()
  .flatMap((f) => fs.readFileSync(path.join(dir, f), 'utf8').split('\n').filter(Boolean));
const web = (tele, body, ctx = {}) => tele.ingestWeb({ v: 1, cid: 'c-abc123def456', src: 'remote', page: '/remote.html', ...body }, { ip: '::ffff:1.2.3.4', user: '', build: 'w-test', ...ctx });

test('网页端上报：信封字段、账号由服务器填、应答带上报配置', async (t) => {
  const { tele, dir } = open(t);
  const r = web(tele, { events: [{ t: 111, lvl: 'warn', ev: 'kb.assumed', d: { a: 1 }, sid: 'sid-1' }, { t: 112, ev: 'Sig Open!' }], user: 'evil' }, { user: 'admin' });
  assert.deepEqual(r, { ok: true, cfg: { level: 'info', live: false, until: 0 } });
  await tele.settle();
  const lines = readLines(dir).map((l) => JSON.parse(l));
  assert.equal(lines.length, 2);
  const e = lines[0];
  assert.equal(e.src, 'remote');
  assert.equal(e.id, 'c-abc123def456');
  assert.equal(e.user, 'admin');
  assert.equal(e.ip, '1.2.3.4');
  assert.equal(e.build, 'w-test');
  assert.equal(e.sid, 'sid-1');
  assert.equal(e.lvl, 'warn');
  assert.equal(e.ev, 'kb.assumed');
  assert.equal(e.ct, 111);
  assert.deepEqual(e.d, { a: 1 });
  assert.equal(typeof e.t, 'number');
  assert.ok(!('inc' in e));
  // 事件名统一成点分小写；没给级别按 info；没有 sid 就不带这个字段
  assert.equal(lines[1].ev, 'sig_open_');
  assert.equal(lines[1].lvl, 'info');
  assert.ok(!('sid' in lines[1]));
  assert.equal(fs.statSync(dir).mode & 0o777, 0o700);
});

test('网页端的标识不能冒充设备码或服务器；来源乱填按页面路径判断', async (t) => {
  const { tele } = open(t);
  web(tele, { cid: '123456789', events: [{ ev: 'a' }] });
  web(tele, { cid: 'srv', src: 'srv', page: '/console/', events: [{ ev: 'b' }] });
  const evs = await tele.events({});
  assert.equal(evs.length, 2);
  for (const e of evs) assert.match(e.id, /^c-/);
  assert.equal(evs.find((e) => e.ev === 'b').src, 'console');
});

test('超大的事件：d 换成 {_cut, head}，每一行仍是合法 JSON 且不超过 8KB', async (t) => {
  const { tele, dir } = open(t);
  web(tele, { events: [
    { ev: 'big.str', d: { msg: 'x'.repeat(50000) } },
    { ev: 'big.cjk', d: { msg: '汉'.repeat(20000) } },
    { ev: 'big.esc', d: { msg: '"\\\n'.repeat(20000) } },
    { ev: 'small', d: { ok: true } },
  ] });
  await tele.settle();
  const raw = readLines(dir);
  assert.equal(raw.length, 4);
  for (const l of raw) {
    assert.ok(Buffer.byteLength(l) <= 8 * 1024, '一行超过了 8KB');
    const e = JSON.parse(l); // 抛错就说明截出了坏行
    if (e.ev.startsWith('big.')) {
      assert.equal(e.d._cut, true);
      assert.equal(typeof e.d.head, 'string');
      assert.ok(e.d.head.length <= 2000);
    } else assert.deepEqual(e.d, { ok: true });
  }
});

test('落盘前打码：地址里的 token / pass / secret，和叫这些名字的字段', async (t) => {
  const { tele, dir } = open(t);
  web(tele, { events: [{ ev: 'sig.msg', d: { url: 'wss://h/tunnel?token=AAA.BBB&device=1&pass=hunter2', token: 'T0KEN', password: 'pw"x', keep: 'yes' } }] });
  await tele.settle();
  const raw = readLines(dir)[0];
  for (const bad of ['AAA.BBB', 'hunter2', 'T0KEN', 'pw\\"x']) assert.ok(!raw.includes(bad), '没打码：' + bad);
  const e = JSON.parse(raw);
  assert.equal(e.d.keep, 'yes');
  assert.match(e.d.url, /token=\*\*\*&device=1&pass=\*\*\*/);
});

test('归并 key 的归一化：数字、十六进制、引号内容、路径、设备码不影响归并', () => {
  const a = normalizeMsg('连接 192.168.1.20:8765 失败：设备 123456789 超时 3000ms');
  const b = normalizeMsg('连接 10.0.0.7:443 失败：设备 987654321 超时 15ms');
  assert.equal(a, b);
  assert.equal(normalizeMsg('Cannot read "foo" of 0x7ffe12ab at /Users/a/b.js'), normalizeMsg('Cannot read "barbaz" of 0xdeadbeef at C:\\x\\y.js'));
  assert.equal(normalizeMsg("can't open 'a.txt'"), normalizeMsg("can't open 'other file'"));
  assert.notEqual(normalizeMsg('解码失败'), normalizeMsg('编码失败'));
  assert.ok(normalizeMsg('x'.repeat(500)).length <= 160);
  // 只取第一行
  const k1 = issueKey('remote', 'err.uncaught', { msg: 'TypeError: x is 12\n  at a.js:1:2' });
  const k2 = issueKey('remote', 'err.uncaught', { msg: 'TypeError: x is 99\n  at b.js:7:7' });
  assert.equal(k1.key, k2.key);
  assert.match(k1.key, /^[0-9a-f]{10}$/);
  // 来源或事件名不同就是不同的问题；消息可以放在 d.m / d.error 里
  assert.notEqual(k1.key, issueKey('console', 'err.uncaught', { msg: 'TypeError: x is 12' }).key);
  assert.notEqual(k1.key, issueKey('remote', 'err.promise', { msg: 'TypeError: x is 12' }).key);
  assert.equal(issueKey('agent', 'log', { m: 'boom 1' }).key, issueKey('agent', 'log', { error: 'boom 2' }).key);
});

test('error 级事件归并成问题；同一条事件重传不重复计数；解决后再出现自动重开', async (t) => {
  const { tele, clock } = open(t);
  web(tele, { env: { ua: 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 Version/17.5 Mobile/15E148 Safari/604.1', screen: { w: 390, h: 844 }, dpr: 3 },
    events: [{ t: 1, lvl: 'error', ev: 'err.uncaught', d: { msg: 'boom at line 12' } }] });
  web(tele, { cid: 'c-other0000001', events: [{ t: 5, lvl: 'error', ev: 'err.uncaught', d: { msg: 'boom at line 99' } }] });
  // 同一条（同来源、同事件、同客户端时间）再传一遍：不加次数
  web(tele, { events: [{ t: 1, lvl: 'error', ev: 'err.uncaught', d: { msg: 'boom at line 12' } }] });
  let list = tele.issues({});
  assert.equal(list.length, 1);
  const it = list[0];
  assert.equal(it.count, 2);
  assert.equal(it.ids, 2);
  assert.equal(it.status, 'open');
  assert.equal(it.src, 'remote');
  assert.match(it.title, /^err\.uncaught: boom/);
  assert.deepEqual(it.builds, { 'w-test': 2 });
  assert.ok(it.envs[0].includes('iOS 17.5'), it.envs[0]);
  assert.ok(!('sample' in it));

  const set = tele.issueSet({ key: it.key, status: 'resolved', note: '已在 w-xxx 修掉' });
  assert.equal(set.status, 'resolved');
  assert.equal(tele.issues({}).length, 0);
  assert.equal(tele.issues({ status: 'resolved' }).length, 1);
  assert.throws(() => tele.issueSet({ key: it.key, status: 'wontfix' }));
  assert.throws(() => tele.issueSet({ key: 'nope' }));

  clock.t += 60e3;
  web(tele, { events: [{ t: 77, lvl: 'error', ev: 'err.uncaught', d: { msg: 'boom at line 5' } }] });
  list = tele.issues({});
  assert.equal(list.length, 1);
  assert.equal(list[0].status, 'open');
  assert.equal(list[0].reopened, true);
  assert.equal(list[0].count, 3);
  assert.equal(list[0].note, '已在 w-xxx 修掉');
});

test('事故：整批事件打上 inc，登记事故并归并；详情里带事故列表和事件', async (t) => {
  const { tele } = open(t);
  const evs = [];
  for (let i = 0; i < 30; i++) evs.push({ t: 1000 + i, lvl: 'debug', ev: 'geo.resize', d: { w: 300 + i } });
  evs.push({ t: 2000, lvl: 'error', ev: 'rtc.failed', d: { msg: 'ICE failed after 12s' } });
  web(tele, { events: evs, incident: { id: 'i-aaaa000001', trigger: 'rtc.failed', note: '画面卡住了' } }, { user: 'bob' });
  web(tele, { events: [{ t: 9000, lvl: 'error', ev: 'rtc.failed', d: { msg: 'ICE failed after 30s' } }], incident: { id: 'i-aaaa000002', trigger: 'rtc.failed' } }, { user: 'bob' });
  const all = await tele.events({ inc: 'i-aaaa000001', limit: 2000 });
  assert.equal(all.length, 31);
  assert.ok(all.every((e) => e.inc === 'i-aaaa000001'));
  const list = tele.issues({});
  assert.equal(list.length, 1, JSON.stringify(list.map((x) => x.title)));
  assert.equal(list[0].count, 2);
  assert.equal(list[0].lastInc, 'i-aaaa000002');
  const d = await tele.issue({ key: list[0].key });
  assert.equal(d.incidents.length, 2);
  assert.equal(d.incidents[0].inc, 'i-aaaa000002'); // 新的在前
  assert.equal(d.incidents[1].note, '画面卡住了');
  assert.equal(d.incidents[1].user, 'bob');
  assert.equal(d.events.length, 1);
  assert.equal(d.events[0].inc, 'i-aaaa000002');
  assert.equal(d.issue.sample.ev, 'rtc.failed');
  // 用户主动报告（这一批里没有叫 report 的事件）：补一条落点，归并用用户写的话
  web(tele, { events: [{ t: 1, ev: 'page.load' }], incident: { id: 'i-rep0000001', trigger: 'report', note: '键盘弹不出来' } });
  const rep = tele.issues({}).find((x) => x.title.startsWith('report'));
  assert.ok(rep);
  assert.match(rep.title, /键盘弹不出来/);
  const o = await tele.overview({ days: 1 });
  assert.equal(o.totals.incidents, 3);
  assert.equal(o.issuesOpen, 2);
});

test('保留期清理：过期的日期文件删掉；总量超上限从最老的删起，今天的不删', async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sdtele-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const now = new Date(2026, 11, 4, 12, 0, 0).getTime();
  const mk = (back, bytes) => fs.writeFileSync(path.join(dir, `events-${dayOf(now - back * DAY)}.jsonl`), '{"t":1,"src":"srv","id":"srv","user":"","ip":"","build":"","lvl":"info","ev":"x","d":null}\n'.padEnd(bytes, ' ').slice(0, bytes - 1) + '\n');
  for (const back of [0, 1, 5, 13, 14, 15, 40]) mk(back, 200);
  fs.writeFileSync(path.join(dir, 'events-notadate.jsonl'), 'x');
  let { tele } = open(null, { dir, clock: { t: now }, days: 14 });
  let left = fs.readdirSync(dir).filter((f) => /^events-\d/.test(f)).sort();
  // 保留 14 天 = 至少留满 14 个整天：今天加上往前 14 个日期的文件都在，再早的删掉
  assert.deepEqual(left, [14, 13, 5, 1, 0].map((b) => `events-${dayOf(now - b * DAY)}.jsonl`));
  assert.ok(fs.existsSync(path.join(dir, 'events-notadate.jsonl')), '不认识的文件不该动');
  tele.close();

  // 总量上限 1MB：三个旧文件各 600KB，加上今天的 → 从最老的删到不超为止
  for (const back of [3, 2, 1]) mk(back, 600 * 1024);
  ({ tele } = open(null, { dir, clock: { t: now }, days: 14, maxMB: 1 }));
  left = fs.readdirSync(dir).filter((f) => /^events-\d/.test(f)).sort();
  assert.deepEqual(left, [1, 0].map((b) => `events-${dayOf(now - b * DAY)}.jsonl`));
  tele.close();
});

test('单日文件超上限后只丢 debug 级；整个目录写满后当天不再写', async (t) => {
  const { tele, dir } = open(t, { dayMaxBytes: 2000 });
  for (let i = 0; i < 20; i++) tele.put({ src: 'agent', id: '123456789', lvl: 'info', ev: 'fill', d: { s: 'y'.repeat(200) } });
  const a = tele.put({ src: 'agent', id: '123456789', lvl: 'debug', ev: 'dropme', d: null });
  const b = tele.put({ src: 'agent', id: '123456789', lvl: 'warn', ev: 'keepme', d: null });
  assert.equal(a, null);
  assert.ok(b);
  await tele.settle();
  const evs = readLines(dir).map((l) => JSON.parse(l).ev);
  assert.ok(!evs.includes('dropme'));
  assert.ok(evs.includes('keepme'));
});

test('查询过滤：来源、标识、账号、事件名前缀、最低级别、子串、时间范围、条数上限，结果时间倒序', async (t) => {
  const { tele, clock } = open(t);
  const t0 = clock.t;
  for (let i = 0; i < 10; i++) {
    clock.t = t0 + i * 1000;
    web(tele, { cid: i % 2 ? 'c-odd00000001' : 'c-even0000001', src: i < 5 ? 'remote' : 'console', events: [{ t: i, lvl: ['debug', 'info', 'warn', 'error'][i % 4], ev: i % 3 ? 'rtc.stat' : 'kb.in', d: { n: i, word: i === 7 ? 'NeedLe' : 'hay' } }] }, { user: i < 3 ? 'alice' : 'bob' });
  }
  clock.t = t0 + 20000;
  const ns = (list) => list.map((e) => e.d.n);
  assert.deepEqual(ns(await tele.events({})), [9, 8, 7, 6, 5, 4, 3, 2, 1, 0]);
  assert.deepEqual(ns(await tele.events({ limit: 3 })), [9, 8, 7]);
  assert.deepEqual(ns(await tele.events({ src: 'console' })), [9, 8, 7, 6, 5]);
  assert.deepEqual(ns(await tele.events({ id: 'c-odd00000001' })), [9, 7, 5, 3, 1]);
  assert.deepEqual(ns(await tele.events({ user: 'alice' })), [2, 1, 0]);
  assert.deepEqual(ns(await tele.events({ ev: 'kb.' })), [9, 6, 3, 0]);
  assert.deepEqual(ns(await tele.events({ ev: 'rtc' })), [8, 7, 5, 4, 2, 1]);
  assert.deepEqual(ns(await tele.events({ lvl: 'warn' })), [7, 6, 3, 2]);
  assert.deepEqual(ns(await tele.events({ lvl: 'error' })), [7, 3]);
  assert.deepEqual(ns(await tele.events({ q: 'needle' })), [7]);
  assert.deepEqual(ns(await tele.events({ from: t0 + 3000, to: t0 + 5000 })), [5, 4, 3]);
  assert.deepEqual(ns(await tele.events({ src: 'remote', lvl: 'info', ev: 'rtc.' })), [2, 1]);
  assert.deepEqual(ns(await tele.events({ from: '15s' })), [9, 8, 7, 6, 5]);
  // limit 封顶 2000、非法值回默认
  assert.equal((await tele.events({ limit: 'abc' })).length, 10);
  // 统一入口：HTTP / RPC / 命令行都走它；不认识的名字报 unknown
  assert.equal((await tele.query('events', { lvl: 'error' })).length, 2);
  await assert.rejects(tele.query('nope', {}), (e) => e.code === 'unknown');
});

test('跨天：按服务器本地日期分文件，查询能跨文件且顺序正确', async (t) => {
  const { tele, dir, clock } = open(t);
  clock.t = new Date(2026, 11, 3, 23, 59, 59).getTime();
  web(tele, { events: [{ ev: 'a', d: { n: 1 } }] });
  clock.t = new Date(2026, 11, 4, 0, 0, 1).getTime();
  web(tele, { events: [{ ev: 'a', d: { n: 2 } }] });
  await tele.settle();
  assert.deepEqual(fs.readdirSync(dir).filter((f) => f.startsWith('events-')).sort(), ['events-2026-12-03.jsonl', 'events-2026-12-04.jsonl']);
  assert.deepEqual((await tele.events({})).map((e) => e.d.n), [2, 1]);
  const o = await tele.overview({ days: 2 });
  assert.deepEqual(o.daily.map((d) => [d.day, d.events]), [['2026-12-03', 1], ['2026-12-04', 1]]);
});

test('会话拼接：服务器的 sess.start / sess.end + 两端的摘要 → 会话列表；三端时间线合并', async (t) => {
  const { tele, clock } = open(t);
  const t0 = clock.t, sid = '3f9a1c2e-1111-2222-3333-444455556666', sid2 = '77777777-1111-2222-3333-444455556666';
  tele.srv('sess.start', { user: 'admin', userIp: '1.2.3.4', dev: '123456789', devName: '办公室', devVer: '0.12.47', devIp: '5.6.7.8', sameNat: false, mode: 'office', tunnel: false, view: false }, 'info', { sid, user: 'admin', ip: '1.2.3.4' });
  clock.t = t0 + 1000;
  // 控制端的钟快了一小时：时间线要按服务器的钟对齐
  const skew = 3600e3;
  web(tele, { events: [{ t: t0 + 500 + skew, ev: 'sess.begin', d: { device: '123456789', relay: false }, sid }, { t: t0 + 900 + skew, lvl: 'warn', ev: 'ui.toast', d: { msg: '没带会话号的事件' } }] }, { user: 'admin' });
  tele.ingestAgent({ id: '123456789', ip: '5.6.7.8', build: '0.12.47' }, { events: [{ t: t0 + 700, lvl: 'info', ev: 'diag.begin', d: { enc: 'vt' }, sid }, { t: t0 + 800, lvl: 'warn', ev: 'log', d: { tgt: 'superdesk::session', m: 'encoder slow' } }] });
  clock.t = t0 + 60e3;
  web(tele, { events: [
    { t: t0 + 59e3 + skew, ev: 'rtc.summary', d: { path: 'relay', fps: { med: 28, worst: 3 }, loss: 1.5, rtt: { med: 80, worst: 400 } }, sid },
    { t: t0 + 59.5e3 + skew, ev: 'sess.end', d: { reason: 'ice-failed', retries: 2 }, sid },
  ], incident: { id: 'i-sess000001', trigger: 'sess.end' } }, { user: 'admin' });
  tele.srv('ws.closed', { side: 'ctl', code: 1006 }, 'warn', { sid });
  tele.srv('sess.end', { by: 'ctl', dur: 60 }, 'info', { sid });
  // 另一次干净的会话
  tele.srv('sess.start', { user: 'bob', dev: '987654321', devName: '家里', devVer: '0.12.40' }, 'info', { sid: sid2, user: 'bob' });
  clock.t = t0 + 90e3;
  tele.srv('sess.end', { by: 'host', dur: 30 }, 'info', { sid: sid2 });

  const list = await tele.sessions({ days: 1 });
  assert.equal(list.length, 2);
  assert.deepEqual(list.map((s) => s.sid), [sid2, sid]); // 新的在前
  const s = list[1];
  assert.equal(s.user, 'admin');
  assert.equal(s.device, '123456789');
  assert.equal(s.deviceName, '办公室');
  assert.equal(s.devVer, '0.12.47');
  assert.equal(s.ctlBuild, 'w-test');
  assert.equal(s.dur, 60);
  assert.equal(s.endBy, 'ctl');
  assert.equal(s.path, 'relay');
  assert.equal(s.fps, 28);
  assert.equal(s.loss, 1.5);
  assert.equal(s.rtt, 80);
  assert.equal(s.retries, 2);
  assert.equal(s.closeReason, 'ice-failed');
  assert.equal(s.incidents, 1);
  assert.equal(list[0].endBy, 'host');
  assert.equal(list[0].incidents, 0);
  // 筛选
  assert.deepEqual((await tele.sessions({ bad: true })).map((x) => x.sid), [sid]);
  assert.deepEqual((await tele.sessions({ device: '987654321' })).map((x) => x.sid), [sid2]);
  assert.deepEqual((await tele.sessions({ user: 'admin' })).map((x) => x.sid), [sid]);
  // 总览里的会话统计
  const o = await tele.overview({ days: 1 });
  assert.deepEqual(o.sessions, { total: 2, failed: 1, relay: 1, avgDur: 45 });
  assert.deepEqual(o.builds, { web: 'w-test', server: 's-test', latest: '0.12.47' });

  // 时间线：sid 给前 8 位就行；三端都在；控制端的事件按服务器的钟排在正确的位置
  const r = await tele.session({ sid: '3f9a1c2e' });
  assert.equal(r.session.sid, sid);
  const evs = r.events.map((e) => `${e.src}:${e.ev}`);
  assert.deepEqual(evs.slice(0, 3), ['srv:sess.start', 'remote:sess.begin', 'agent:diag.begin']);
  assert.ok(evs.includes('agent:log'), '被控端没带 sid 的日志行也要并进来');
  assert.ok(evs.includes('remote:ui.toast'), '控制端没带 sid 的事件也要并进来');
  assert.equal(evs[evs.length - 1], 'srv:sess.end');
  for (let i = 1; i < r.events.length; i++) assert.ok(r.events[i].at >= r.events[i - 1].at, '时间线没排好');
  assert.ok(!evs.some((x) => x.includes('987654321')));
  await assert.rejects(tele.session({ sid: 'ffffffff' }));
  await assert.rejects(tele.session({ sid: 'ab' }));
});

test('索引是增量的：查过之后再写入，再查能看到新的；重新打开（重启）结果一致', async (t) => {
  const { tele, dir, clock } = open(t);
  tele.srv('sess.start', { user: 'a', dev: '111111111' }, 'info', { sid: 'aaaaaaaa-0000' });
  assert.equal((await tele.sessions({})).length, 1);
  tele.srv('sess.start', { user: 'b', dev: '222222222' }, 'info', { sid: 'bbbbbbbb-0000' });
  tele.srv('sess.end', { by: 'ctl', dur: 5 }, 'info', { sid: 'aaaaaaaa-0000' });
  const again = await tele.sessions({});
  assert.equal(again.length, 2);
  assert.equal(again.find((s) => s.sid === 'aaaaaaaa-0000').dur, 5);
  const o1 = await tele.overview({ days: 1 });
  tele.close();
  // 只读方式重新打开（sdlog 本地模式就是这么用的）：不写任何文件
  const before = fs.readdirSync(dir).sort().map((f) => f + ':' + fs.statSync(path.join(dir, f)).mtimeMs);
  const ro = createTelemetry({ dir, readonly: true, timers: false, now: () => clock.t });
  const o2 = await ro.overview({ days: 1 });
  assert.deepEqual(o2.totals, o1.totals);
  assert.equal((await ro.sessions({})).length, 2);
  assert.equal(ro.put({ src: 'srv', id: 'srv', ev: 'x' }), null);
  assert.deepEqual(fs.readdirSync(dir).sort().map((f) => f + ':' + fs.statSync(path.join(dir, f)).mtimeMs), before);
});

test('被控端上报：boot 存成环境指纹并和注册信息合并；事故用这一批最后一条错误当起因', async (t) => {
  const { tele } = open(t);
  tele.noteHost('123456789', { name: '办公室', platform: 'mac', version: '0.12.47', os: 'macOS 15.2', arch: 'aarch64' }, '0.12.47');
  tele.ingestAgent({ id: '123456789', ip: '5.6.7.8', build: '0.12.47' }, { boot: { displays: [{ w: 2560, h: 1440 }], lastExit: 'clean' } });
  const env = tele.env({ id: '123456789' });
  assert.equal(env.src, 'agent');
  assert.equal(env.env.os, 'macOS 15.2');
  assert.equal(env.env.lastExit, 'clean');
  assert.match(env.summary, /macOS 15\.2/);
  const list = tele.env({});
  assert.equal(list[0].id, '123456789');
  assert.equal(list[0].build, '0.12.47');
  assert.throws(() => tele.env({ id: 'c-nope' }));
  tele.ingestAgent({ id: '123456789', ip: '5.6.7.8', build: '0.12.47' }, {
    events: [{ t: 1, lvl: 'info', ev: 'log', d: { tgt: 'a', m: 'fine' } }, { t: 2, lvl: 'error', ev: 'log', d: { tgt: 'superdesk::capture', m: 'capture failed: code 3' } }],
    incident: { id: 'i-agent00001', trigger: 'error' },
  });
  const is = tele.issues({});
  // 笼统的 error 触发：和那条错误日志并成同一个问题（不出两行），次数只算一次
  assert.deepEqual(is.map((x) => [x.title, x.count, x.lastInc]), [['log: capture failed: code 3', 1, 'i-agent00001']]);
  // 有明确名字的触发原因（panic）：单独一个问题，那条错误日志照常另算
  tele.ingestAgent({ id: '123456789', ip: '5.6.7.8', build: '0.12.47' }, {
    events: [{ t: 9, lvl: 'error', ev: 'log', d: { tgt: 'panic', m: 'panicked at src/x.rs:10: index out of bounds' } }],
    incident: { id: 'i-agent00002', trigger: 'panic' },
  });
  assert.deepEqual(tele.issues({}).map((x) => x.title.split(':')[0]).sort(), ['log', 'log', 'panic']);
  assert.equal((await tele.events({ inc: 'i-agent00001' })).length, 2);
  // 旧的 diag 消息：事件名加前缀
  tele.diag({ src: 'agent', id: '123456789', ip: '5.6.7.8', build: '0.12.47' }, { sid: 's1', ev: 'conn-state', d: { s: 'connected' } });
  const d = (await tele.events({ ev: 'diag.' }))[0];
  assert.equal(d.ev, 'diag.conn-state');
  assert.equal(d.sid, 's1');
  assert.equal(d.lvl, 'debug');
});

test('远程调级：按设备 / 浏览器 / 账号设置，到期自动失效，重启后还在', async (t) => {
  const { tele, dir, clock } = open(t);
  assert.throws(() => tele.debugSet({ target: 'whatever', level: 'debug' }));
  let list = tele.debugSet({ target: '123456789', level: 'debug', live: true, minutes: 10 });
  assert.deepEqual(list, [{ target: '123456789', level: 'debug', live: true, until: clock.t + 600e3 }]);
  tele.debugSet({ target: 'u:alice', level: 'debug', live: false });
  assert.deepEqual(tele.cfgFor({ id: '123456789' }), { level: 'debug', live: true, until: clock.t + 600e3 });
  assert.equal(tele.cfgFor({ id: 'c-x', user: 'alice' }).level, 'debug');
  assert.equal(tele.cfgFor({ id: '999999999', users: ['alice'] }).level, 'debug');
  assert.deepEqual(tele.cfgFor({ id: 'c-x', user: 'bob' }), { level: 'info', live: false, until: 0 });
  // 网页端在上报的应答里拿到
  assert.equal(web(tele, { events: [] }, { user: 'alice' }).cfg.level, 'debug');
  // 重启后还在
  tele.close();
  const again = createTelemetry({ dir, timers: false, now: () => clock.t });
  assert.equal(again.debugList().length, 2);
  // 到期
  clock.t += 11 * 60e3;
  assert.deepEqual(again.cfgFor({ id: '123456789' }), { level: 'info', live: false, until: 0 });
  assert.deepEqual(again.debugList().map((x) => x.target), ['u:alice']);
  // 调回默认 = 取消
  assert.deepEqual(again.debugSet({ target: 'u:alice', level: 'info', live: false }), []);
  again.close();
});

test('拉被控端日志：分块收齐、缺块标记不完整、超时报错、结果存一份进事件库', async (t) => {
  const { tele } = open(t, { pullTimeout: 80 });
  let sent = null;
  const p = tele.logsPull({ device: '123456789', n: 50, level: 'info' }, (m) => { sent = m; }, { user: 'admin', build: '0.12.47' });
  assert.equal(sent.type, 'logs');
  assert.equal(sent.n, 50);
  assert.equal(sent.level, 'info');
  assert.equal(sent.which, 'agent');
  // 别的设备冒充回数据：不认
  tele.logsData('999999999', { rid: sent.rid, seq: 0, last: true, lines: [{ t: 1, lvl: 'info', tgt: 'x', m: 'fake' }] });
  tele.logsData('123456789', { rid: sent.rid, seq: 0, last: false, lines: [{ t: 1, lvl: 'info', tgt: 'a', m: 'one' }, { t: 2, lvl: 'warn', tgt: 'b', m: 'GET /tunnel?token=SECRET' }] });
  tele.logsData('123456789', { rid: sent.rid, seq: 1, last: true, lines: [{ t: 3, lvl: 'error', tgt: 'c', m: 'three' }] });
  const r = await p;
  assert.equal(r.truncated, false);
  assert.deepEqual(r.lines.map((l) => l.m), ['one', 'GET /tunnel?token=***', 'three']);
  const saved = await tele.events({ ev: 'log.pull' });
  assert.equal(saved.length, 1);
  assert.equal(saved[0].id, '123456789');
  assert.equal(saved[0].d.lines.length, 3);
  assert.equal(saved[0].d.by, 'admin');

  // 中间缺了一块
  const p2 = tele.logsPull({ device: '123456789' }, (m) => { sent = m; });
  tele.logsData('123456789', { rid: sent.rid, seq: 1, last: true, lines: [{ t: 1, lvl: 'info', tgt: 'a', m: 'late' }] });
  assert.equal((await p2).truncated, true);
  // 一行都没回：超时报错
  await assert.rejects(tele.logsPull({ device: '123456789' }, () => {}), /没有回日志/);
  // 发不出去
  await assert.rejects(tele.logsPull({ device: '123456789' }, () => { throw new Error('断了'); }), /断了/);
});

test('关闭上报（enabled:false）：接口照常应答但不落盘、不建目录', async (t) => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'sdtele-'));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  const dir = path.join(base, 'telemetry');
  const tele = createTelemetry({ dir, enabled: false, timers: false });
  assert.deepEqual(tele.ingestWeb({ cid: 'c-abcdef', events: [{ ev: 'x' }] }, {}), { ok: true, cfg: { level: 'off' } });
  assert.equal(tele.srv('srv.start', {}), null);
  tele.ingestAgent({ id: '123456789' }, { events: [{ ev: 'x' }] });
  assert.equal(tele.cfgFor({ id: '123456789' }).level, 'off');
  tele.close();
  assert.ok(!fs.existsSync(dir));
});

test('问题和环境记录原子写盘（临时文件改名），重启后还在', async (t) => {
  const { tele, dir, clock } = open(t);
  web(tele, { env: { ua: 'x', screen: { w: 1, h: 2 } }, events: [{ t: 1, lvl: 'error', ev: 'err.uncaught', d: { msg: 'persist me' } }] });
  tele.saveDirty(true);
  assert.ok(fs.existsSync(path.join(dir, 'issues.json')));
  assert.ok(fs.existsSync(path.join(dir, 'env.json')));
  assert.deepEqual(fs.readdirSync(dir).filter((f) => f.endsWith('.tmp')), []);
  tele.close();
  const again = createTelemetry({ dir, timers: false, now: () => clock.t });
  assert.equal(again.issues({}).length, 1);
  assert.equal(again.env({ id: 'c-abc123def456' }).env.ua, 'x');
  again.close();
});

test('小工具：时间参数、环境摘要、构建号指纹', (t) => {
  const now = 1764778000000;
  assert.equal(parseTime('2h', now), now - 7200e3);
  assert.equal(parseTime('30m', now), now - 1800e3);
  assert.equal(parseTime(String(now), now), now);
  assert.equal(parseTime('', now), null);
  assert.equal(parseTime('不是时间', now), null);
  assert.equal(parseTime('2026-12-04T10:00:00Z'), Date.parse('2026-12-04T10:00:00Z'));
  assert.match(envSummary({ ua: 'Mozilla/5.0 (Linux; Android 14; 23013RK75C Build/UKQ1) AppleWebKit/537.36 Chrome/120.0 Mobile Safari/537.36 XiaoMi/MiuiBrowser/18.2', screen: { w: 393, h: 873 }, dpr: 2.75 }, 'remote'), /小米浏览器 18 \/ Android 14.*393x873@2\.75/);
  assert.equal(envSummary({ os: 'Windows 10 22H2 (19045)', arch: 'x86_64', version: '0.12.47', name: 'PC' }, 'agent'), 'Windows 10 22H2 (19045) · x86_64 · v0.12.47 · PC');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sdhash-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  fs.mkdirSync(path.join(dir, 'sub'));
  fs.writeFileSync(path.join(dir, 'a.js'), '1');
  fs.writeFileSync(path.join(dir, 'b.png'), '2');
  fs.writeFileSync(path.join(dir, 'sub', 'c.css'), '3');
  const h1 = hashFiles(dir, ['.js', '.css'], true);
  assert.match(h1.hash, /^[0-9a-f]{7}$/);
  assert.equal(hashFiles(dir, ['.js', '.css'], true).hash, h1.hash);
  fs.writeFileSync(path.join(dir, 'b.png'), '22'); // 不在范围里的文件不影响
  assert.equal(hashFiles(dir, ['.js', '.css'], true).hash, h1.hash);
  fs.writeFileSync(path.join(dir, 'sub', 'c.css'), '4');
  assert.notEqual(hashFiles(dir, ['.js', '.css'], true).hash, h1.hash);
  assert.equal(hashFiles(dir, ['.js', '.css'], false).hash, hashFiles(dir, ['.js'], false).hash); // 不进子目录
});
