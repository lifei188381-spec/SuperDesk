// 设备一致性测试（docs/spec.md 附录 A 的“设备”一栏）。
// 经一家服务方去连一台在线的设备，扮控制端逐条检查。要知道这台设备现在的验证码或固定密码。
//
//   const { run } = require('./device');
//   const results = await run({ ws, token, device: '123456789', pass: '424242' });
//
// 对设备的影响：建几次会话、每次马上结束（设备上可能弹同意框或提示有人来访）；D-2 会记一次密码错误。
// lockout: true 时会故意输错 5 次把设备锁 10 分钟并换掉验证码（D-6），slow: true 时会等 61 秒验票过期（D-5b）。
// ask: 'accept' / 'deny' 时 D-10 会让设备弹出“请求连接”的询问，要有人在设备前照着点。
// D-7（不带 gp 的 session）和 D-8（设备码被占用时换码）要一个不守规范的服务方才能测，这里不测。
'use strict';
const crypto = require('node:crypto');
const { Controller, identity, access } = require('../sdk/js');

class Skip extends Error {}
const must = (cond, why) => { if (!cond) throw new Error(why); };
const sdpOf = () => `v=0\r\no=- ${Date.now()} 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\na=fingerprint:sha-256 ${[...crypto.randomBytes(32)].map((b) => b.toString(16).padStart(2, '0').toUpperCase()).join(':')}\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=setup:active\r\na=mid:0\r\n`;

/**
 * @param {object} o
 * @param {string} o.ws      信令地址
 * @param {string} [o.token] 令牌；不给走免登录
 * @param {string} o.device  设备码
 * @param {string} o.pass    这台设备现在的验证码或固定密码
 * @param {boolean} [o.lockout] 跑 D-6（会把设备锁 10 分钟）
 * @param {object} [o.opts]     建会话时带的参数。没有画面的设备（Linux 服务器版）要给 {noVideo: true, term: true}
 * @param {string[]} [o.only]   只跑这几条
 * @param {boolean} [o.slow]    跑票过期的检查（要等 61 秒）
 * @param {'accept'|'deny'} [o.ask] D-10 走完整的一轮：要有人在设备前照着点接受 / 拒绝。不给就只查“受理不受理、回得快不快”，设备上不弹窗
 * @param {(w: {code: string, wait: number, expect: string}) => void} [o.onAsk] 设备弹出询问了：把核对码和该点哪个告诉操作的人
 */
async function run(o) {
  const results = [], open = [];
  const check = async (id, ref, title, fn) => {
    if (o.only && !o.only.includes(id)) return;
    const r = { id, ref, title, status: 'pass', detail: '' };
    try { const d = await fn(); if (typeof d === 'string') r.detail = d; } catch (e) { r.status = e instanceof Skip ? 'skip' : 'fail'; r.detail = e.message; }
    open.splice(0).forEach((c) => c.close());
    await new Promise((x) => setTimeout(x, 100));
    results.push(r);
    if (o.onResult) o.onResult(r);
  };
  const ctl = async (key) => { const c = await Controller.enter({ ws: o.ws, token: o.token, key }); open.push(c); return c; };
  /** 建会话、收 offer，回一份 answer，看设备放不放行：返回 'denied:<原因>' 或 'accepted' */
  const attempt = async (c, { sign = true, signer } = {}) => {
    const s = await c.connect(o.device, o.opts);
    const offer = await s.next((d) => d.sdp || d.denied, 15000);
    if (offer.denied) return 'denied:' + offer.denied;
    const sdp = { type: 'answer', sdp: sdpOf() };
    s.signal(sign ? { sdp, auth: identity.signSdp(signer || c.key, s.sid, sdp) } : { sdp });
    // 设备拒绝会回 denied；放行的话它会去解析 answer（我们给的是假的，建不成连接），不会说 denied
    const r = await s.next((d) => d.denied, 2500).then((d) => 'denied:' + d.denied, () => 'accepted');
    s.end();
    return r;
  };

  let devPub = '';
  await check('D-2', '3', '密码对 → 第 4 步 ok；密码错 → 核对不上', async () => {
    const c = await ctl();
    const wrong = /^\d{6}$/.test(o.pass) ? String((Number(o.pass) + 1) % 1000000).padStart(6, '0') : o.pass + 'x';
    await c.verify(o.device, wrong).then(() => must(false, '错的密码也核对通过了'), (e) => must(e.wrong || /不对/.test(e.message), '密码错时的应答不对：' + e.message));
    const r = await c.verify(o.device, o.pass);
    must(r.ttl === 60, '第 4 步的 ttl 不是 60');
    devPub = r.dev;
    return `按${r.kind === 'temp' ? '验证码' : '固定密码'}核对通过，设备指纹 ${identity.fingerprint(r.dev)}`;
  });
  if (!devPub) return results; // 密码都核对不上，后面的没法测

  await check('D-1', '2.2', 'offer 带签名、验得过，公钥和密码核对时给的是同一把', async () => {
    const c = await ctl();
    await c.verify(o.device, o.pass);
    const s = await c.connect(o.device, o.opts);
    const d = await s.next((x) => x.sdp || x.denied, 15000);
    must(!d.denied, '设备拒绝了会话：' + d.denied);
    must(d.sdp.type === 'offer', '设备发来的不是 offer');
    const pub = identity.verifySdp(s.sid, d);
    must(pub !== '', 'offer 没带签名');
    must(pub !== null, 'offer 的签名验不过');
    must(pub === devPub, '签 offer 的公钥和密码核对第 2 步给的 dev 不是同一把');
    s.end();
  });

  await check('D-3', '3.4', '没有通行票的 answer 被 denied', async () => {
    const r = await attempt(await ctl());
    must(r.startsWith('denied:'), '没核对过密码的控制端被放行了');
  });

  await check('D-4', '3.4', 'answer 没签名、或签名的公钥不是拿票的那把 → denied', async () => {
    const a = await ctl();
    await a.verify(o.device, o.pass);
    must((await attempt(a, { sign: false })).startsWith('denied:'), '没签名的 answer 被放行了');
    must((await attempt(a, { signer: identity.key() })).startsWith('denied:'), '别的公钥签的 answer 被放行了');
    // 签名人是拿票的那把，但签的是别的会话：验不过
    const s = await a.connect(o.device, o.opts);
    const offer = await s.next((d) => d.sdp || d.denied, 15000);
    must(!offer.denied, '设备拒绝了会话：' + offer.denied);
    const sdp = { type: 'answer', sdp: sdpOf() };
    s.signal({ sdp, auth: identity.signSdp(a.key, 'other-' + s.sid, sdp) });
    await s.next((d) => d.denied, 2500).catch(() => must(false, '签了别的会话号的 answer 被放行了'));
  });

  await check('D-5', '3.4', '一张票只管一次会话', async () => {
    const c = await ctl();
    await c.verify(o.device, o.pass);
    const first = await attempt(c);
    must(first === 'accepted', '核对过密码、签名正确的 answer 没被放行：' + first);
    must((await attempt(c)).startsWith('denied:'), '同一张票在第二次会话又被放行了');
  });

  await check('D-5b', '3.4', '票过期（超过 60 秒）→ denied', async () => {
    if (!o.slow) throw new Skip('要等 61 秒，加 --slow 才跑');
    const c = await ctl();
    // 前面几条刚用过服务方对这台设备每分钟的核对额度：被限流就等一分钟再来一次
    await c.verify(o.device, o.pass).catch(async (e) => { if (e.wrong) throw e; await new Promise((x) => setTimeout(x, 61000)); return c.verify(o.device, o.pass); });
    await new Promise((x) => setTimeout(x, 61500));
    must((await attempt(c)).startsWith('denied:'), '过期的票还能用');
  });

  await check('D-6', '3.4', '10 分钟内 5 次错误尝试后锁定', async () => {
    if (!o.lockout) throw new Skip('会把设备锁 10 分钟并换掉验证码，加 --lockout 才跑');
    // 服务方对同一台设备每分钟的核对次数也有上限（样板实现 10 次）：等前面几条用掉的额度过去，免得把服务方的限流当成设备的锁定
    await new Promise((x) => setTimeout(x, o.lockoutWait === undefined ? 61000 : o.lockoutWait));
    const c = await ctl();
    const ask = (d) => c.ask(o.device, d);
    const hello = await ask({ v: 1, k: 'guest', step: 0, sid: crypto.randomBytes(16).toString('base64url') });
    const kind = (hello.kinds || [])[0];
    must(kind, '设备没有可用的验证方式');
    let n = 0, locked = false;
    for (; n < 8 && !locked; n++) {
      const b = access.begin(access.secretOf(kind, 'conformance-wrong-' + n, hello.salt), o.device, c.key.pub);
      const r = await ask({ ...b.msg, kind });
      if (r.err) locked = true;
    }
    must(locked, '连错 8 次都没有锁定');
    must(n <= 6, `错了 ${n - 1} 次才锁定（规范是 5 次）`);
    await c.verify(o.device, o.pass).then(() => must(false, '锁定期间用对的密码还能核对通过'), () => {});
    return `第 ${n} 次尝试被拒`;
  });

  await check('D-10', '3.5', '当面同意：不受理的马上回绝、不挂着；受理的按本机的人点的结果给不给票', async () => {
    const c = await ctl();
    if (!o.ask) {
      // 只发第一步（承诺），不亮随机数：设备不会弹出询问
      const sid = crypto.randomBytes(16).toString('base64url'), n = crypto.randomBytes(16).toString('base64url');
      const r = await c.ask(o.device, { v: 1, k: 'guest', step: 'ask', sid, ctl: c.key.pub, c: access.askCommit(sid, c.key.pub, n) }, 5000).catch(() => must(false, '5 秒内没有应答：不受理也要马上回绝，不能让对方干等'));
      if (r.err) return '不受理：' + r.err;
      must(r.step === 'ask' && identity.isPub(r.dev) && /^[A-Za-z0-9_-]{16,64}$/.test(String(r.n || '')), '受理了，但应答里没有设备公钥或随机数');
      must(r.dev === devPub, '应答里的 dev 和密码核对时给的不是同一把');
      c.cancelRequest(o.device, sid);
      return '设备受理当面同意。要测接受 / 拒绝，加 --ask accept 或 --ask deny（要有人在设备前照着点）';
    }
    const tell = (w) => { if (o.onAsk) o.onAsk({ ...w, expect: o.ask }); };
    if (o.ask === 'deny') {
      await c.request(o.device, { onWait: tell }).then(() => must(false, '该点“拒绝”的，设备却同意了'), (e) => must(e.code === 'denied', '拒绝时的应答不对：' + e.message));
      must((await attempt(c)).startsWith('denied:'), '被拒绝的控制端被放行了');
      return;
    }
    const r = await c.request(o.device, { onWait: tell });
    must(r.dev === devPub, '应答里的 dev 和密码核对时给的不是同一把');
    const first = await attempt(c);
    must(first === 'accepted', '本机同意以后，签名正确的 answer 没被放行：' + first);
    must((await attempt(c)).startsWith('denied:'), '一次同意在第二次会话又被放行了');
    return '核对码 ' + r.code;
  });

  return results;
}

module.exports = { run };
