// 会合（规范第 4 节）：一条信令连接上的两种角色。只管信令，不含 WebRTC——
// SDP 由调用方自己的 WebRTC 实现给出，这里负责签名、验签、核对密码、兑票。
'use strict';
const { EventEmitter } = require('node:events');
const crypto = require('node:crypto');
const WebSocket = require('ws');
const identity = require('./identity');
const access = require('./access');

/** 连上信令地址，发第一条消息，等 ok / denied */
function enter(url, first, timeout = 10000) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    const timer = setTimeout(() => { ws.terminate(); reject(new Error('连接信令超时')); }, timeout);
    const fail = (e) => { clearTimeout(timer); reject(e); };
    ws.once('error', (e) => fail(new Error('连不上信令：' + e.message)));
    ws.once('open', () => ws.send(JSON.stringify(first)));
    ws.once('close', () => fail(new Error('信令连接被关闭')));
    ws.on('message', function on(raw) {
      let m;
      try { m = JSON.parse(raw); } catch { return; }
      if (m.type !== 'ok' && m.type !== 'denied') return;
      ws.off('message', on);
      clearTimeout(timer);
      ws.removeAllListeners('close');
      ws.removeAllListeners('error');
      if (m.type === 'denied') { ws.terminate(); return reject(Object.assign(new Error(m.message || '服务方拒绝了这条连接'), { denied: true, reason: m.reason || '' })); }
      resolve({ ws, ok: m });
    });
  });
}
const parse = (raw) => { try { const m = JSON.parse(raw); return m && typeof m === 'object' ? m : null; } catch { return null; } };

/** 一次会话在信令上的那一头。事件：'signal'(data)、'end' */
class Session extends EventEmitter {
  constructor(owner, sid, info) {
    super();
    Object.assign(this, { owner, sid, info, ended: false });
  }
  /** 发一条信令数据（{sdp, auth}、{candidate} …） */
  signal(data) { this.owner.send({ type: 'signal', sid: this.sid, data }); }
  end() {
    if (this.ended) return;
    this.owner.send({ type: 'end', sid: this.sid });
    this.owner._drop(this);
  }
  /** 等下一条符合条件的信令数据 */
  next(f = () => true, ms = 10000) {
    return new Promise((resolve, reject) => {
      const on = (d) => { if (f(d)) { done(); resolve(d); } };
      const onEnd = () => { done(); reject(new Error('会话已结束')); };
      const timer = setTimeout(() => { done(); reject(new Error('等不到对方的信令')); }, ms);
      const done = () => { clearTimeout(timer); this.off('signal', on); this.off('end', onEnd); };
      this.on('signal', on);
      this.on('end', onEnd);
    });
  }
}

class Peer extends EventEmitter {
  constructor() { super(); this.sessions = new Map(); this.ws = null; this.ice = []; }
  send(o) { if (this.ws && this.ws.readyState === WebSocket.OPEN) this.ws.send(JSON.stringify(o)); }
  close() { if (this.ws) this.ws.close(); }
  _drop(s) { if (s.ended) return; s.ended = true; this.sessions.delete(s.sid); s.emit('end'); }
  _attach(ws, ok) {
    this.ws = ws;
    this.ice = ok.ice || [];
    ws.on('message', (raw) => {
      const m = parse(raw);
      if (!m) return;
      const s = m.sid ? this.sessions.get(m.sid) : null;
      if (m.type === 'ice') { this.ice = m.ice || []; this.emit('ice', this.ice); }
      else if (m.type === 'signal') { if (s) this._signal(s, m.data || {}); }
      else if (m.type === 'end') { if (s) this._drop(s); }
      else if (this._message(m) !== true) this.emit('message', m); // 规范之外的消息：交给调用方，不理也行
    });
    ws.on('close', (code) => { for (const s of [...this.sessions.values()]) this._drop(s); this.emit('close', code); });
    ws.on('error', () => {});
  }
  _signal(s, data) { s.emit('signal', data); }
  _message() { return false; }
}

/**
 * 控制端（规范 4.2、4.4、4.5）。
 *   const c = await Controller.enter({ ws, token });        // 不给 token 就走免登录
 *   await c.verify('123456789', '424242');                   // 核对密码，拿到通行票
 *   const s = await c.connect('123456789');                  // 建会话
 *   const offer = await s.offer();                           // 设备的 offer，已按 2.3 判定
 *   s.answer({ type: 'answer', sdp });                       // 签名后回过去
 */
class Controller extends Peer {
  /**
   * @param {object} o
   * @param {string} o.ws       信令地址
   * @param {string} [o.token]  这一家的令牌；不给走免登录
   * @param {object} [o.key]    本控制端的身份密钥（identity.key()）；不给就新生成一把
   * @param {object} [o.pins]   钉住的设备公钥，{ get(device), set(device, pub) }；不给就只记在内存里
   */
  static async enter(o) {
    const c = new Controller();
    c.key = o.key || identity.key();
    c.pins = o.pins || new Map();
    const { ws, ok } = await enter(o.ws, o.token ? { type: 'auth', token: o.token } : { type: 'anon' });
    c.anon = ok.anon === true;
    c.user = ok.user || null;
    c.asks = new Map();
    c.early = new Map();
    c.waiting = [];
    c._attach(ws, ok);
    return c;
  }
  _message(m) {
    if (m.type === 'pair' && m.data && this.asks.has(m.data.sid)) { this.asks.get(m.data.sid)(m.data); return true; }
    // 当面同意的结果可能紧跟着“已弹出”那一条到（同一批数据里），这时还没人在等：先留着，wait() 来了再给
    if (m.type === 'pair' && m.data && typeof m.data.sid === 'string' && typeof m.data.step === 'string' && m.data.step.startsWith('ask')) {
      this.early.set(m.data.sid, m.data);
      if (this.early.size > 8) this.early.delete(this.early.keys().next().value);
      return true;
    }
    if (m.type === 'session' || m.type === 'error') { const w = this.waiting.shift(); if (w) { w(m); return true; } }
    if (m.type === 'devices') { this.devices = m.list || []; this.emit('devices', this.devices); return true; }
    return false;
  }
  /** 经服务方把一条消息转给设备，等它回同一个 sid 的应答（4.5） */
  ask(device, data, ms = 10000) {
    return new Promise((resolve, reject) => {
      const done = (f, v) => { clearTimeout(timer); this.asks.delete(data.sid); f(v); };
      const timer = setTimeout(() => done(reject, new Error('设备没有应答')), ms);
      this.asks.set(data.sid, (d) => done(resolve, d));
      this.send({ type: 'pair', device: String(device), data });
    });
  }
  /** 不发消息，只等设备再回一条同一个 sid 的 pair 应答（当面同意的结果是隔一会儿才来的第二条） */
  wait(sid, ms = 70000) {
    return new Promise((resolve, reject) => {
      if (this.early.has(sid)) { const d = this.early.get(sid); this.early.delete(sid); return resolve(d); }
      const done = (f, v) => { clearTimeout(timer); this.asks.delete(sid); f(v); };
      const timer = setTimeout(() => done(reject, new Error('设备没有应答')), ms);
      this.asks.set(sid, (d) => done(resolve, d));
    });
  }
  /**
   * 不知道密码：请设备前的人同意（规范 3.5）。onWait({code, wait, sid}) 在设备弹出询问时调用，code 要显示给用户，
   * 让两边的人核对。同意后和 verify 一样可以 connect。设备公钥没经过密码确认，这里不钉。
   */
  request(device, { onWait } = {}) {
    return access.request(this.key.pub, (d) => this.ask(device, d), (sid, ms) => this.wait(sid, ms), { onWait });
  }
  /** 取消一次还在等的请求 */
  cancelRequest(device, sid) { this.send({ type: 'pair', device: String(device), data: access.requestCancel(sid) }); }
  /** 和设备核对验证码 / 固定密码。通过后把设备公钥钉住（它是用密码确认过的） */
  async verify(device, pass) {
    const r = await access.verify(device, pass, this.key.pub, (d) => this.ask(device, d));
    this.pins.set(String(device), r.dev);
    return r;
  }
  /** 建会话。先 verify 过才会被设备放行 */
  connect(device, opts) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { const i = this.waiting.indexOf(on); if (i >= 0) this.waiting.splice(i, 1); reject(new Error('服务方没有应答')); }, 10000);
      const on = (m) => {
        clearTimeout(timer);
        if (m.type === 'error') return reject(Object.assign(new Error(m.message || '连接失败'), { code: m.code || '' }));
        const s = new ControlSession(this, m.sid, m.device || {});
        s.deviceId = String(device);
        this.sessions.set(m.sid, s);
        resolve(s);
      };
      this.waiting.push(on);
      this.send({ type: 'connect', device: String(device), gp: true, ...(opts ? { opts } : {}) });
    });
  }
}

class ControlSession extends Session {
  /**
   * 等设备的 offer，并按规范 2.3 判定签名。签名不对、被设备拒绝都会抛错并结束会话。
   * 公钥变了（changed）或以前有签名这次没有（downgrade）时调 confirm(info)，它返回 true 才继续；不给 confirm 就拒绝。
   * @returns {Promise<{sdp: object, pub: string, state: string}>}
   */
  async offer({ confirm, timeout = 15000 } = {}) {
    const d = await this.next((x) => x.sdp || x.denied, timeout);
    if (d.denied) { this.end(); throw Object.assign(new Error(String(d.denied)), { denied: true }); }
    const pins = this.owner.pins, pinned = pins.get(this.deviceId) || '';
    const r = identity.checkOffer(pinned, this.sid, d);
    const refuse = (why) => { this.end(); throw Object.assign(new Error(why), { state: r.state }); };
    if (r.state === 'bad') refuse('设备身份签名校验失败，已取消连接');
    if (r.state === 'changed' || r.state === 'downgrade') {
      const yes = confirm ? await confirm({ state: r.state, device: this.deviceId, old: identity.fingerprint(pinned), now: identity.fingerprint(r.pub) }) : false;
      if (!yes) refuse(r.state === 'changed' ? '这台设备的身份变了，已取消连接' : '这台设备以前带身份签名，这次没有，已取消连接');
    }
    if (r.pub && r.state !== 'ok') pins.set(this.deviceId, r.pub);
    return { sdp: d.sdp, pub: r.pub, state: r.state };
  }
  /** 给 answer 签名并发出去（设备凭这个签名兑通行票） */
  answer(sdp) {
    const auth = identity.signSdp(this.owner.key, this.sid, sdp);
    if (!auth) throw new Error('answer 里没有 DTLS 指纹，签不了名');
    this.signal({ sdp, auth });
  }
}

/**
 * 设备（规范 4.3、4.4、3.4）。
 *   const d = new Device({ ws, hostKey, name: '我的机器', code: '424242' });
 *   d.on('session', (s) => { s.offer({ type: 'offer', sdp }); s.on('accepted', (answer) => …) });
 *   await d.start();
 * 事件：'session'(DeviceSession)、'id'(新设备码，被占用换码时)、'message'(规范之外的消息)、'close'
 */
class Device extends Peer {
  /**
   * @param {object} o
   * @param {string} o.ws       信令地址
   * @param {string} [o.hostKey]  这一家的接入密钥（声明里 openHost 为 true 的不用给）
   * @param {string} [o.id]     设备码；不给随机取
   * @param {string} [o.secret] 注册口令；不给随机取（要和设备码一起存下来，下次带同一个）
   * @param {object} [o.key]    身份密钥；不给新生成
   * @param {string} [o.code]   验证码；o.fixed = {salt, hash} 固定密码；o.acctOnly 仅同账号
   * @param {(q: {who, code, sid, wait}) => Promise<boolean>} [o.onAsk] 当面同意（规范 3.5）：弹出询问、等本机的人点接受 / 拒绝。给了才报 ask1
   * @param {string[]} [o.caps] 另外要报的能力位（gpake1、norelay 总是报）
   * @param {string[]} [o.rawCaps] 原样报这些能力位（只给测试装旧版本用）；o.ident = false 不带身份证明
   * @param {object} [o.extra]  注册消息里另外要带的字段（规范之外的，如 os、arch）
   * @param {{nat: 'open'|'easy'|'hard'|'unknown', v6: boolean}} [o.reach] 网络可达性（规范 5.4）；还没测出来就不给，测出来后用 setReach 报
   */
  constructor(o) {
    super();
    this.o = o;
    this.key = o.key || identity.key();
    this.id = o.id || String(100000000 + crypto.randomInt(900000000));
    this.secret = o.secret || crypto.randomBytes(24).toString('base64url');
    this.gate = new access.Gate({ id: this.id, pub: this.key.pub, code: o.code, fixed: o.fixed, acctOnly: o.acctOnly, onCode: (c) => this.emit('code', c), onAsk: o.onAsk, onAskEnd: o.onAskEnd });
  }
  /** 注册上线。设备码被占用时自动换一个再试（最多 5 次） */
  async start() {
    const o = this.o;
    for (let i = 0; ; i++) {
      try {
        const { ws, ok } = await enter(o.ws, {
          type: 'host', key: o.hostKey, id: this.id, secret: this.secret, name: o.name || 'SuperDesk SDK', platform: o.platform || process.platform, version: o.version || '0.0.0',
          caps: o.rawCaps || [...new Set(['gpake1', 'norelay', ...(o.onAsk ? ['ask1'] : []), ...(o.caps || [])])], ...(o.ident === false ? {} : { ident: identity.registerProof(this.key, this.id) }), ...(o.reach ? { reach: o.reach } : {}), ...(o.extra || {}),
        });
        this.okMsg = ok;
        this._attach(ws, ok);
        return this;
      } catch (e) {
        if (e.reason !== 'id-taken' || i >= 4) throw e;
        this.id = String(100000000 + crypto.randomInt(900000000));
        this.secret = crypto.randomBytes(24).toString('base64url');
        this.gate.id = this.id;
        this.emit('id', this.id);
      }
    }
  }
  /** 网络可达性变了（规范 5.4）：报给服务方。在线时马上发，并记下来，重新上线时带在注册消息里 */
  setReach(r) {
    this.o.reach = r && { nat: r.nat, v6: r.v6 === true };
    if (this.o.reach) this.send({ type: 'reach', ...this.o.reach });
  }
  _message(m) {
    if (m.type === 'pair') {
      if (m.data && m.data.k === 'guest') {
        const reply = (data) => this.send({ type: 'pair', to: m.from, data });
        const r = this.gate.handle(m.data, { acct: m.acct === true, who: m.who, reply });
        if (r) reply(r);
      }
      return true;
    }
    if (m.type === 'session') {
      const s = new DeviceSession(this, m.sid, { from: m.from || '', guest: m.guest === true, opts: m.opts || {} });
      this.sessions.set(m.sid, s);
      // 服务方没按规范来（没带 gp）：不建
      if (m.gp !== true) { s.deny('这台设备要求先核对验证码或固定密码'); return true; }
      if (this.gate.acctOnly && s.info.guest) { s.deny('这台设备只接受同账号的连接'); return true; }
      this.emit('session', s);
      return true;
    }
    return false;
  }
  _signal(s, data) {
    // answer 先过放行条件（规范 3.4）：带签名、签名对、这把公钥有通行票。不过就回 denied 并结束
    if (data.sdp && data.sdp.type === 'answer') {
      const pub = identity.verifySdp(s.sid, data);
      const why = pub === '' ? '控制端没有身份签名' : pub === null ? '控制端的身份签名校验失败' : this.gate.take(s.sid, pub) ? '' : '还没有核对验证码或固定密码（或者核对已经过期）';
      if (why) return s.deny(why);
      s.controller = pub;
      s.emit('accepted', data.sdp, pub);
      return;
    }
    // 放行之前不把对方的其它信令交给上层
    if (s.controller || data.candidate) s.emit('signal', data);
  }
}

/** 事件：'accepted'(answerSdp, 控制端公钥)、'signal'(data)、'end' */
class DeviceSession extends Session {
  /** 发 offer（带身份签名） */
  offer(sdp) {
    const auth = identity.signSdp(this.owner.key, this.sid, sdp);
    if (!auth) throw new Error('offer 里没有 DTLS 指纹，签不了名');
    this.signal({ sdp, auth });
  }
  deny(why) { this.signal({ denied: why }); this.end(); }
}

module.exports = { Controller, Device, enter };
