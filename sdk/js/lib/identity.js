// 身份（规范第 2 节）：Ed25519 密钥、指纹、注册证明、握手签名、钉住公钥的判定。
'use strict';
const crypto = require('node:crypto');

const PKCS8 = Buffer.from('302e020100300506032b657004220420', 'hex');
const SPKI = Buffer.from('302a300506032b6570032100', 'hex');
const PUB = /^[A-Za-z0-9_-]{43}$/;

/** 由 32 字节种子得到一把身份密钥。seed 可以是 Buffer 或 base64url；不给就新生成 */
function key(seed) {
  const s = seed ? (Buffer.isBuffer(seed) ? seed : Buffer.from(String(seed), 'base64url')) : crypto.randomBytes(32);
  if (s.length !== 32) throw new Error('种子要 32 字节');
  const priv = crypto.createPrivateKey({ key: Buffer.concat([PKCS8, s]), format: 'der', type: 'pkcs8' });
  const pub = crypto.createPublicKey(priv).export({ format: 'der', type: 'spki' }).subarray(12).toString('base64url');
  return {
    pub,
    /** 种子（要保密，只存本机） */
    seed: s.toString('base64url'),
    sign: (msg) => crypto.sign(null, Buffer.from(msg), priv).toString('base64url'),
  };
}

function verify(pub, sig, msg) {
  try {
    if (!PUB.test(String(pub))) return false;
    const k = crypto.createPublicKey({ key: Buffer.concat([SPKI, Buffer.from(pub, 'base64url')]), format: 'der', type: 'spki' });
    const s = Buffer.from(String(sig), 'base64url');
    return s.length === 64 && crypto.verify(null, Buffer.from(msg), k, s);
  } catch { return false; }
}

/** 给人核对的指纹：SHA-256(公钥) 前 10 字节，十六进制 4 个一组 */
function fingerprint(pub) {
  if (!PUB.test(String(pub))) return '';
  return crypto.createHash('sha256').update(Buffer.from(pub, 'base64url')).digest('hex').slice(0, 20).match(/.{4}/g).join('-');
}

/** SDP 里的 DTLS 证书指纹：小写、空白归一、去重、排序（规范 2.2） */
function dtlsFingerprints(sdp) {
  const out = new Set();
  for (let l of String(sdp || '').split(/\r?\n/)) {
    l = l.trim();
    if (l.startsWith('a=fingerprint:')) out.add(l.slice(14).trim().split(/\s+/).join(' ').toLowerCase());
  }
  return [...out].sort();
}

/** 设备向服务方注册时带的身份证明（规范 2.4） */
function registerProof(k, deviceId, now = Date.now()) {
  const ts = Math.floor(now / 1000);
  return { v: 1, pub: k.pub, ts, sig: k.sign(`sd1-register\n${deviceId}\n${ts}`) };
}
/** 服务方验注册证明：有效返回公钥，否则 '' */
function verifyRegister(deviceId, ident, now = Date.now()) {
  if (!ident || typeof ident !== 'object') return '';
  const ts = Number(ident.ts);
  if (!Number.isFinite(ts) || Math.abs(now / 1000 - ts) > 86400) return '';
  return verify(ident.pub, ident.sig, `sd1-register\n${deviceId}\n${ts}`) ? ident.pub : '';
}

const prefix = (type) => (type === 'answer' ? 'sd1-handshake-answer' : 'sd1-handshake');
/** 给一份 SDP 签名，得到和 sdp 并列的 auth。sdp 是 {type, sdp}；没有指纹行时返回 null（不得签） */
function signSdp(k, sid, sdp) {
  const fps = dtlsFingerprints(sdp && sdp.sdp);
  if (!fps.length) return null;
  return { v: 1, pub: k.pub, sig: k.sign(`${prefix(sdp.type)}\n${sid}\n${fps.join('\n')}`) };
}
/** 验一条信令数据 {sdp, auth} 的签名：验得过返回签名人的公钥；没有签名返回 ''；签名不对返回 null */
function verifySdp(sid, data) {
  const a = data && data.auth, sdp = data && data.sdp;
  if (!a || !a.pub || !a.sig) return '';
  const fps = dtlsFingerprints(sdp && sdp.sdp);
  if (!fps.length) return null;
  return verify(a.pub, a.sig, `${prefix(sdp.type)}\n${sid}\n${fps.join('\n')}`) ? a.pub : null;
}

/**
 * 控制端对设备 offer 的判定（规范 2.3）。pinned 是本机为这台设备钉住的公钥（没有就给 ''）。
 * 返回 { state, pub }：
 *   'ok'        和钉住的一样，放行
 *   'first'     第一次见、签名对：钉住 pub，放行
 *   'changed'   公钥变了：给用户看新旧指纹，同意才换
 *   'downgrade' 以前有签名这次没有：问用户，没法问就拒绝
 *   'unsigned'  从没见过签名的设备（很旧的版本）
 *   'bad'       签名验不过：必须拒绝
 */
function checkOffer(pinned, sid, data) {
  const pub = verifySdp(sid, data);
  if (pub === null) return { state: 'bad', pub: '' };
  if (pub === '') return { state: pinned ? 'downgrade' : 'unsigned', pub: '' };
  if (!pinned) return { state: 'first', pub };
  return { state: pinned === pub ? 'ok' : 'changed', pub };
}

module.exports = { key, verify, fingerprint, dtlsFingerprints, registerProof, verifyRegister, signSdp, verifySdp, checkOffer, isPub: (s) => PUB.test(String(s)) };
