// 访问授权（规范第 3 节）：验证码 / 固定密码的核对（CPace，ristretto255）和通行票。
// 控制端用 verify()；设备用 Gate。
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
 */
class Gate {
  /**
   * @param {object} o
   * @param {string} o.id  设备码
   * @param {string} o.pub 设备身份公钥
   * @param {string} [o.code] 验证码（6 位数字）；不给就不认验证码
   * @param {{salt: string, hash: string}} [o.fixed] 固定密码的盐和哈希（hashPass 算的）；不给就不认固定密码
   * @param {boolean} [o.acctOnly] 只认服务方说是同账号的来访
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
  }
  err(sid, why) { return { v: 1, k: LABEL, sid, err: why }; }

  /** 处理一条密码核对消息，返回要回给对方的 data */
  handle(d, { acct = false } = {}) {
    const sid = d && typeof d.sid === 'string' ? d.sid : '';
    if (!sid || sid.length > 64) return this.err('', '消息格式不对');
    if (this.acctOnly && !acct) return this.err(sid, '这台设备只接受同账号的连接');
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
      this.tickets = this.tickets.filter((t) => t.exp > now).slice(-15);
      this.tickets.push({ ctl: e.ctl, exp: now + Gate.TTL * 1000, sid: '' });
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

module.exports = { verify, begin, finish, respond, Gate, hashPass, secretOf, newCode };
