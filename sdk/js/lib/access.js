// 访问授权（规范第 3 节）：验证码 / 固定密码的核对（CPace，ristretto255）、当面同意（3.5）和通行票。
// 控制端用 verify()（有密码）或 request()（没有密码，请设备前的人同意）；设备用 Gate。
'use strict';
const crypto = require('node:crypto');
const R = require('./r255');
const { isPub } = require('./identity');

const LABEL = 'guest';
const b64 = (u8) => Buffer.from(u8).toString('base64url');
const unb64 = (s) => Uint8Array.from(Buffer.from(String(s || ''), 'base64url'));
const sha512 = (...parts) => Uint8Array.from(crypto.createHash('sha512').update(Buffer.concat(parts.map((p) => Buffer.from(p)))).digest());
const hmac = (k, msg) => crypto.createHmac('sha256', Buffer.from(k)).update(msg).digest();
const scalar = () => R.le(crypto.randomBytes(64)) % R.L;

/** 固定密码的带盐哈希（设备存它，不存明文） */
const hashPass = (salt, pass) => crypto.createHash('sha256').update(`superdesk-access|${salt}|${pass}`).digest('hex');
/** 参与计算的口令串（规范 3.1） */
const secretOf = (kind, pass, salt) => (kind === 'temp' ? 't:' + pass : 'f:' + hashPass(salt || '', pass));
const newCode = () => String(crypto.randomInt(1000000)).padStart(6, '0');

const generator = (secret, device, sid, ctl) => R.fromUniform(sha512(`sd1-${LABEL}-g\n${secret}\n${device}\n${sid}\n${ctl}`));
function confirm(sid, ctl, dev, yc, yd, k) {
  const isk = sha512(`sd1-${LABEL}-k\n${sid}\n${ctl}\n${dev}\n`, yc, yd, k);
  return { dev: hmac(isk, `sd1-${LABEL}-dev`), ctl: hmac(isk, `sd1-${LABEL}-ctl`) };
}

// ---------- 控制端 ----------

/** 第 1 步。_y、_sid 只给对照样例用 */
function begin(secret, device, ctl, _y, _sid) {
  const sid = _sid || b64(crypto.randomBytes(16));
  const y = _y || scalar();
  const yc = R.encode(R.mul(y, generator(secret, String(device), sid, ctl)));
  return { msg: { v: 1, k: LABEL, step: 1, sid, ctl, y: b64(yc) }, st: { device: String(device), sid, ctl, y, yc } };
}
/** 收到第 2 步：核对设备确认码，给出第 3 步和设备公钥。对不上抛错（e.wrong = true） */
function finish(st, m) {
  if (!m || m.sid !== st.sid) throw new Error('核对应答对不上');
  if (m.err) throw new Error(String(m.err));
  const yd = unb64(m.y), pt = R.decode(yd), dev = String(m.dev || '');
  if (!pt || R.isZero(yd) || !isPub(dev)) throw new Error('核对应答格式不对');
  const k = R.encode(R.mul(st.y, pt));
  if (R.isZero(k)) throw new Error('核对应答格式不对');
  const c = confirm(st.sid, st.ctl, dev, st.yc, yd, k);
  const mac = Buffer.from(String(m.mac || ''), 'base64url');
  if (mac.length !== 32 || !crypto.timingSafeEqual(c.dev, mac)) throw Object.assign(new Error('验证码或固定密码不对'), { wrong: true });
  return { msg: { v: 1, k: LABEL, step: 3, sid: st.sid, mac: b64(c.ctl) }, dev };
}

/**
 * 和设备核对密码（规范 3.3 的第 0～4 步）。
 * @param {string} device 设备码
 * @param {string} pass   用户输入的验证码或固定密码
 * @param {string} ctl    本控制端的身份公钥
 * @param {(data: object) => Promise<object>} ask 把一条消息经服务方转给设备并等应答（Controller.ask）
 * @returns {Promise<{dev: string, kind: string, ttl: number}>} dev 是用密码确认过的设备公钥，应当钉住
 */
async function verify(device, pass, ctl, ask) {
  const hello = await ask({ v: 1, k: LABEL, step: 0, sid: b64(crypto.randomBytes(16)) });
  if (hello.err) throw Object.assign(new Error(String(hello.err)), { code: hello.code });
  const kinds = Array.isArray(hello.kinds) ? hello.kinds : [], tries = [];
  pass = String(pass || '').trim();
  const digits = pass.replace(/\s/g, '');
  if (kinds.includes('temp') && /^\d{6}$/.test(digits)) tries.push(['temp', secretOf('temp', digits)]);
  if (kinds.includes('fixed')) tries.push(['fixed', secretOf('fixed', pass, String(hello.salt || ''))]);
  if (!tries.length) throw Object.assign(new Error(kinds.includes('temp') ? '对方只认 6 位数字的验证码' : '对方没有可用的验证方式'), { wrong: kinds.includes('temp') });
  let last = null;
  for (const [kind, secret] of tries) {
    const b = begin(secret, device, ctl);
    let a;
    try { a = finish(b.st, await ask({ ...b.msg, kind })); } catch (e) { if (e.wrong) { last = e; continue; } throw e; }
    const fin = await ask(a.msg);
    if (fin && fin.ok) return { dev: a.dev, kind, ttl: Number(fin.ttl) || 60 };
    last = new Error(String((fin && fin.err) || '验证码或固定密码不对'));
  }
  throw last;
}

// ---------- 当面同意（规范 3.5）：不知道密码时，请设备前的人点“接受” ----------

const sha256 = (s) => crypto.createHash('sha256').update(s).digest();
/** 控制端对自己随机数的承诺（先发承诺、拿到设备的随机数后才亮出来，中间人凑不出相同的核对码） */
const askCommit = (sid, ctl, n) => b64(sha256(`sd1-ask-c\n${sid}\n${ctl}\n${n}`));
/** 核对码：两边屏幕上各显示一份的 4 位数字，供两个人口头核对 */
const askCode = (sid, ctl, dev, nc, nd) => String(sha256(`sd1-ask-s\n${sid}\n${ctl}\n${dev}\n${nc}\n${nd}`).readUInt32BE(0) % 10000).padStart(4, '0');

/**
 * 请设备前的人同意这次连接（规范 3.5）。同意后设备给 ctl 记一张通行票，和核对密码通过一样。
 * @param {string} ctl 本控制端的身份公钥
 * @param {(data: object) => Promise<object>} ask 把一条消息经服务方转给设备并等应答
 * @param {(sid: string, ms: number) => Promise<object>} wait 不发消息，只等设备再回一条同一个 sid 的消息
 * @param {object} [o]
 * @param {(info: {code: string, wait: number, dev: string, sid: string}) => void} [o.onWait] 设备已经弹出询问：code 是要显示给用户的核对码
 * @returns {Promise<{dev: string, code: string, ttl: number}>} 被拒绝、超时、设备不支持时抛错（e.code：denied / timeout / noask / busy）
 */
async function request(ctl, ask, wait, o = {}) {
  const sid = b64(crypto.randomBytes(16)), nc = b64(crypto.randomBytes(16));
  const bad = (m, dflt) => Object.assign(new Error(String((m && m.err) || dflt)), { code: (m && m.code) || '' });
  const a = await ask({ v: 1, k: LABEL, step: 'ask', sid, ctl, c: askCommit(sid, ctl, nc) });
  if (!a || a.err || a.step !== 'ask') throw bad(a, '对方的设备不支持请求连接');
  const dev = String(a.dev || ''), nd = String(a.n || '');
  if (!isPub(dev) || !/^[A-Za-z0-9_-]{16,64}$/.test(nd)) throw new Error('应答格式不对');
  const code = askCode(sid, ctl, dev, nc, nd);
  let r = await ask({ v: 1, k: LABEL, step: 'ask-open', sid, n: nc });
  if (r && r.step === 'ask-wait') {
    const secs = Math.min(Math.max(Number(r.wait) || 60, 5), 300);
    if (o.onWait) o.onWait({ code, wait: secs, dev, sid });
    r = await wait(sid, (secs + 10) * 1000).catch(() => ({ err: '对方没有应答', code: 'timeout' }));
  }
  if (!r || r.step !== 'ask-done' || r.ok !== true) throw bad(r, '对方没有同意');
  return { dev, code, ttl: Number(r.ttl) || 60 };
}
/** 取消一次还在等的请求（设备收起询问），不等应答 */
const requestCancel = (sid) => ({ v: 1, k: LABEL, step: 'ask-cancel', sid });

// ---------- 设备 ----------

/** 设备一侧算第 2 步。_y 只给对照样例用 */
function respond(secret, device, dev, m, _y) {
  const yc = unb64(m.y), pt = R.decode(yc);
  if (!pt || R.isZero(yc)) return null;
  const y = _y || scalar();
  const yd = R.encode(R.mul(y, generator(secret, String(device), m.sid, m.ctl))), k = R.encode(R.mul(y, pt));
  if (R.isZero(k)) return null;
  const c = confirm(m.sid, m.ctl, dev, yc, yd, k);
  return { msg: { v: 1, k: LABEL, step: 2, sid: m.sid, dev, y: b64(yd), mac: b64(c.dev) }, expect: c.ctl };
}

/**
 * 设备的门（规范 3.4）：核对密码、计数与锁定、发通行票、兑通行票。
 *   const gate = new Gate({ id: '123456789', pub: key.pub, code: '424242' });
 *   reply = gate.handle(data, { acct });   // 服务方转来的 pair.data
 *   gate.take(sid, ctlPub)                 // 收到带签名的 answer 时兑票
 * 当面同意（规范 3.5）：给了 onAsk 才受理。onAsk({ who, code, sid, wait }) 返回 Promise<boolean>（坐在设备前的人点了接受没有），
 * 没人值守、弹不出询问的设备不要给它——那样会直接回“这台设备没法当面同意”。后续的应答经 handle 第二个参数里的 reply 发。
 */
class Gate {
  /**
   * @param {object} o
   * @param {string} o.id  设备码
   * @param {string} o.pub 设备身份公钥
   * @param {string} [o.code] 验证码（6 位数字）；不给就不认验证码
   * @param {{salt: string, hash: string}} [o.fixed] 固定密码的盐和哈希（hashPass 算的）；不给就不认固定密码
   * @param {boolean} [o.acctOnly] 只认服务方说是同账号的来访
   * @param {(q: {who: string, code: string, sid: string, wait: number}) => Promise<boolean>} [o.onAsk] 弹出询问，等本机的人点接受 / 拒绝
   * @param {(sid: string, why: string) => void} [o.onAskEnd] 询问该收起来了（对方取消、超时）
   * @param {() => number} [o.now]
   */
  constructor(o) {
    Object.assign(this, { id: String(o.id), pub: o.pub, code: o.code || '', fixed: o.fixed || null, acctOnly: !!o.acctOnly });
    this.now = o.now || Date.now;
    this.fails = [];
    this.lockedUntil = 0;
    this.pending = [];
    this.tickets = []; // { ctl, exp, sid }
    this.onCode = o.onCode || (() => {});
    this.onAsk = o.onAsk || null;
    this.onAskEnd = o.onAskEnd || (() => {});
    this.asks = [];      // 还没亮出随机数的请求 { sid, ctl, c, nd, who, at }
    this.asking = null;  // 正弹着的那一个 { sid, ctl, timer, reply }
    this.askLog = [];    // 最近弹出询问的时间点
    this.askNo = [];     // 最近被拒绝 / 没人理的时间点
  }
  err2(sid, why, code) { return { v: 1, k: LABEL, sid, err: why, code }; }
  /** 给这把控制端公钥记一张通行票 */
  grant(ctl) {
    const now = this.now();
    this.tickets = this.tickets.filter((t) => t.exp > now).slice(-15);
    this.tickets.push({ ctl, exp: now + Gate.TTL * 1000, sid: '' });
  }
  /** 当面同意（规范 3.5）的三条消息：ask（承诺）→ ask-open（亮出随机数，弹出询问）→ ask-cancel */
  handleAsk(d, sid, who, reply) {
    const now = this.now();
    if (d.step === 'ask-cancel') {
      this.asks = this.asks.filter((e) => e.sid !== sid);
      if (this.asking && this.asking.sid === sid) { clearTimeout(this.asking.timer); this.asking = null; this.onAskEnd(sid, 'cancel'); }
      return null;
    }
    if (!this.onAsk) return this.err2(sid, '这台设备没法当面同意（没有人值守，或者关闭了请求连接），请输入验证码或固定密码', 'noask');
    if (d.step === 'ask') {
      if (!isPub(d.ctl) || typeof d.c !== 'string' || !/^[A-Za-z0-9_-]{43}$/.test(d.c)) return this.err(sid, '消息格式不对');
      this.askLog = this.askLog.filter((t) => now - t < 600e3);
      this.askNo = this.askNo.filter((t) => now - t < 600e3);
      if (this.askLog.length >= Gate.ASK_MAX || this.askNo.length >= Gate.ASK_NO_MAX) return this.err2(sid, '这台设备收到的连接请求太多，暂时不再询问，请稍后再试或输入密码', 'busy');
      if (this.asking) return this.err2(sid, '对方正在处理另一个连接请求，请稍后再试', 'busy');
      const nd = b64(crypto.randomBytes(16));
      this.asks = this.asks.filter((e) => now - e.at < 30e3 && e.sid !== sid).slice(-7);
      this.asks.push({ sid, ctl: d.ctl, c: d.c, nd, who: String(who || '').slice(0, 60), at: now });
      return { v: 1, k: LABEL, step: 'ask', sid, dev: this.pub, n: nd };
    }
    // ask-open
    const i = this.asks.findIndex((e) => e.sid === sid);
    const e = i >= 0 ? this.asks.splice(i, 1)[0] : null;
    if (!e || now - e.at >= 30e3) return this.err(sid, '请求超时，请重试');
    const nc = String(d.n || '');
    if (!/^[A-Za-z0-9_-]{16,64}$/.test(nc) || askCommit(sid, e.ctl, nc) !== e.c) return this.err(sid, '消息格式不对');
    if (this.asking) return this.err2(sid, '对方正在处理另一个连接请求，请稍后再试', 'busy');
    this.askLog.push(now);
    const code = askCode(sid, e.ctl, this.pub, nc, e.nd);
    const me = (this.asking = { sid, ctl: e.ctl, reply, timer: null });
    const end = (ok, why, c) => {
      if (this.asking !== me) return;
      clearTimeout(me.timer);
      this.asking = null;
      if (ok) { this.grant(e.ctl); reply({ v: 1, k: LABEL, step: 'ask-done', sid, ok: true, ttl: Gate.TTL }); } else { this.askNo.push(this.now()); reply(this.err2(sid, why, c)); }
    };
    me.timer = setTimeout(() => { this.onAskEnd(sid, 'timeout'); end(false, '对方一直没有应答', 'timeout'); }, Gate.ASK_WAIT * 1000);
    if (me.timer.unref) me.timer.unref();
    Promise.resolve().then(() => this.onAsk({ who: e.who, code, sid, wait: Gate.ASK_WAIT })).then((ok) => end(ok === true, '对方拒绝了这次连接', 'denied'), () => end(false, '对方拒绝了这次连接', 'denied'));
    return { v: 1, k: LABEL, step: 'ask-wait', sid, wait: Gate.ASK_WAIT };
  }
  err(sid, why) { return { v: 1, k: LABEL, sid, err: why }; }

  /** 处理一条密码核对消息，返回要回给对方的 data */
  handle(d, { acct = false, who = '', reply = () => {} } = {}) {
    const sid = d && typeof d.sid === 'string' ? d.sid : '';
    if (!sid || sid.length > 64) return this.err('', '消息格式不对');
    if (this.acctOnly && !acct) return this.err(sid, '这台设备只接受同账号的连接');
    if (d.step === 'ask' || d.step === 'ask-open' || d.step === 'ask-cancel') return this.handleAsk(d, sid, who, reply);
    const kinds = [...(this.code ? ['temp'] : []), ...(this.fixed ? ['fixed'] : [])];
    const now = this.now();
    if (d.step === 0) return { v: 1, k: LABEL, step: 0, sid, kinds, salt: this.fixed ? this.fixed.salt : '' };
    if (d.step === 1) {
      if (now < this.lockedUntil) return this.err(sid, '密码输错次数太多，请稍后再试');
      if (!isPub(d.ctl)) return this.err(sid, '消息格式不对');
      if (!kinds.includes(d.kind)) return this.err(sid, '这台设备不认这种密码');
      const secret = d.kind === 'temp' ? 't:' + this.code : 'f:' + this.fixed.hash;
      const r = respond(secret, this.id, this.pub, d);
      if (!r) return this.err(sid, '消息格式不对');
      // 确认码一发出对方就知道猜没猜对：这里就算一次尝试，核对通过再清掉
      this.fails = this.fails.filter((t) => now - t < 600e3);
      this.fails.push(now);
      if (this.fails.length >= 5) {
        this.fails = [];
        this.lockedUntil = now + 600e3;
        if (this.code) { this.code = newCode(); this.onCode(this.code); }
      }
      this.pending = this.pending.filter((e) => now - e.at < 60e3 && e.sid !== sid).slice(-7);
      this.pending.push({ sid, ctl: d.ctl, expect: r.expect, at: now });
      return r.msg;
    }
    if (d.step === 3) {
      const i = this.pending.findIndex((e) => e.sid === sid);
      const e = i >= 0 ? this.pending.splice(i, 1)[0] : null;
      if (!e || now - e.at >= 60e3) return this.err(sid, '核对超时，请重试');
      const mac = Buffer.from(String(d.mac || ''), 'base64url');
      if (mac.length !== 32 || !crypto.timingSafeEqual(e.expect, mac)) return this.err(sid, '验证码或固定密码不对');
      this.fails = [];
      this.grant(e.ctl);
      return { v: 1, k: LABEL, step: 4, sid, ok: true, ttl: Gate.TTL };
    }
    return this.err(sid, '消息格式不对');
  }

  /** 兑通行票：这把控制端公钥有没过期的票（或者这次会话已经兑过）才返回 true。一张票只管一次会话 */
  take(sid, ctl) {
    const now = this.now();
    this.tickets = this.tickets.filter((t) => t.sid || t.exp > now);
    if (this.tickets.some((t) => t.sid === sid && t.ctl === ctl)) return true;
    const t = this.tickets.find((x) => !x.sid && x.ctl === ctl);
    if (!t) return false;
    t.sid = sid;
    if (this.tickets.length > 32) this.tickets = this.tickets.slice(-32);
    return true;
  }
}
Gate.TTL = 60;
/** 当面同意：询问最多挂多久（秒）；10 分钟内最多弹几次；10 分钟内被拒绝 / 没人理满几次就不再弹 */
Gate.ASK_WAIT = 60;
Gate.ASK_MAX = 6;
Gate.ASK_NO_MAX = 3;

module.exports = { verify, begin, finish, respond, Gate, hashPass, secretOf, newCode, request, requestCancel, askCommit, askCode };
