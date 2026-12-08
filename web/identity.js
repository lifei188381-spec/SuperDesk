// 设备身份校验（开放协议 docs/protocol.md 第 2、4 节）。
// 被控端用自己的 Ed25519 私钥给 offer 里的 DTLS 证书指纹签名；这里验签，并把设备码第一次见到的公钥钉在本机
// （localStorage sd_pins）。以后同一设备码换了公钥、或者不再带签名，都会拦下来问用户——
// 这样转交握手消息的服务器没法偷换证书做中间人。
// 结果只记状态和指纹，不记任何密钥材料。
(function () {
  'use strict';
  var KEY = 'sd_pins';
  var log = function (ev, d, lvl) { try { window.SDT && SDT[lvl || 'log']('id.' + ev, d || {}); } catch (e) {} };
  var unb64 = function (s) {
    s = String(s || '').replace(/-/g, '+').replace(/_/g, '/');
    while (s.length % 4) s += '=';
    var bin = atob(s), out = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  };
  // 别家站点上的设备（客户端注入 __SD_EMBED.site）按“设备码@站点”钉：两家可以有相同的设备码，不能互相顶掉
  var pk = function (id) { try { var s = window.__SD_EMBED && window.__SD_EMBED.site; return s ? id + '@' + s : id; } catch (e) { return id; } };
  var pins = function () { try { return JSON.parse(localStorage.getItem(KEY) || '{}') || {}; } catch (e) { return {}; } };
  var savePin = function (id, pub) { try { var p = pins(); p[pk(id)] = pub; localStorage.setItem(KEY, JSON.stringify(p)); } catch (e) {} };

  // 和被控端 identity.rs 的 dtls_fingerprints 必须得到同一串：小写、空白归一、去重、排序
  function dtlsFingerprints(sdp) {
    var seen = {}, out = [];
    String(sdp || '').split(/\r?\n/).forEach(function (l) {
      l = l.trim();
      if (l.indexOf('a=fingerprint:') !== 0) return;
      var v = l.slice(14).trim().split(/\s+/).join(' ').toLowerCase();
      if (!seen[v]) { seen[v] = 1; out.push(v); }
    });
    return out.sort();
  }

  // 给人看的指纹：公钥 SHA-256 前 10 字节，十六进制 4 个一组（和被控端显示的一致）
  // SHA-256 / SHA-512。浏览器自带的 crypto.subtle 只在“安全上下文”（https、localhost）里有；
  // 客户端的远控窗口是用 http 打开服务器页面的，那里没有它——以前这种情况下验签直接算失败，连不上任何带身份签名的设备。
  // 所以没有原生实现时用下面的纯 JS 版（要 BigInt；常数按定义现算：前 80 个质数的立方根、前 8 个质数的平方根的小数部分）
  var SHA = null;
  function sha() {
    if (SHA || typeof BigInt !== 'function') return SHA;
    var N = BigInt, M = (N(1) << N(64)) - N(1);
    var root = function (v, k) { var lo = N(0), hi = N(1) << N(140), mid, t; while (hi - lo > N(1)) { mid = (lo + hi) >> N(1); t = k === 2 ? mid * mid : mid * mid * mid; if (t <= v) lo = mid; else hi = mid; } return lo; };
    var primes = [], n = 2, i;
    for (; primes.length < 80; n++) { for (i = 0; i < primes.length && n % primes[i]; i++); if (i === primes.length) primes.push(n); }
    var K = primes.map(function (q) { return root(N(q) << N(192), 3) & M; });
    var H = primes.slice(0, 8).map(function (q) { return root(N(q) << N(128), 2) & M; });
    var rr = function (x, r) { return ((x >> N(r)) | (x << N(64 - r))) & M; };
    var h512 = function (msg) {
      var len = msg.length, total = (len + 17 + 127) & ~127, b = new Uint8Array(total), v = new DataView(b.buffer), h = H.slice(), w = [], o, t, a, c, d, e, f, g, hh, bb, s0, s1, t1, t2, out;
      b.set(msg); b[len] = 0x80; v.setUint32(total - 8, Math.floor(len / 0x20000000)); v.setUint32(total - 4, (len << 3) >>> 0);
      for (o = 0; o < total; o += 128) {
        for (t = 0; t < 16; t++) w[t] = v.getBigUint64 ? v.getBigUint64(o + t * 8) : (N(v.getUint32(o + t * 8)) << N(32)) | N(v.getUint32(o + t * 8 + 4));
        for (; t < 80; t++) {
          s0 = rr(w[t - 15], 1) ^ rr(w[t - 15], 8) ^ (w[t - 15] >> N(7)); s1 = rr(w[t - 2], 19) ^ rr(w[t - 2], 61) ^ (w[t - 2] >> N(6));
          w[t] = (w[t - 16] + s0 + w[t - 7] + s1) & M;
        }
        a = h[0]; bb = h[1]; c = h[2]; d = h[3]; e = h[4]; f = h[5]; g = h[6]; hh = h[7];
        for (t = 0; t < 80; t++) {
          t1 = (hh + (rr(e, 14) ^ rr(e, 18) ^ rr(e, 41)) + ((e & f) ^ (~e & M & g)) + K[t] + w[t]) & M;
          t2 = ((rr(a, 28) ^ rr(a, 34) ^ rr(a, 39)) + ((a & bb) ^ (a & c) ^ (bb & c))) & M;
          hh = g; g = f; f = e; e = (d + t1) & M; d = c; c = bb; bb = a; a = (t1 + t2) & M;
        }
        h = [a, bb, c, d, e, f, g, hh].map(function (x, j) { return (h[j] + x) & M; });
      }
      out = new Uint8Array(64);
      h.forEach(function (x, j) { for (var q = 7; q >= 0; q--) { out[j * 8 + q] = Number(x & N(255)); x >>= N(8); } });
      return out;
    };
    var K2 = K.slice(0, 64).map(function (x) { return Number(x >> N(32)); }), H2 = H.map(function (x) { return Number(x >> N(32)); });
    var r2 = function (x, r) { return (x >>> r) | (x << (32 - r)); };
    var h256 = function (msg) {
      var len = msg.length, total = (len + 9 + 63) & ~63, b = new Uint8Array(total), v = new DataView(b.buffer), h = H2.slice(), w = [], o, t, a, c, d, e, f, g, hh, bb, s0, s1, t1, t2, out;
      b.set(msg); b[len] = 0x80; v.setUint32(total - 8, Math.floor(len / 0x20000000)); v.setUint32(total - 4, (len << 3) >>> 0);
      for (o = 0; o < total; o += 64) {
        for (t = 0; t < 16; t++) w[t] = v.getUint32(o + t * 4);
        for (; t < 64; t++) {
          s0 = r2(w[t - 15], 7) ^ r2(w[t - 15], 18) ^ (w[t - 15] >>> 3); s1 = r2(w[t - 2], 17) ^ r2(w[t - 2], 19) ^ (w[t - 2] >>> 10);
          w[t] = (w[t - 16] + s0 + w[t - 7] + s1) | 0;
        }
        a = h[0]; bb = h[1]; c = h[2]; d = h[3]; e = h[4]; f = h[5]; g = h[6]; hh = h[7];
        for (t = 0; t < 64; t++) {
          t1 = (hh + (r2(e, 6) ^ r2(e, 11) ^ r2(e, 25)) + ((e & f) ^ (~e & g)) + K2[t] + w[t]) | 0;
          t2 = ((r2(a, 2) ^ r2(a, 13) ^ r2(a, 22)) + ((a & bb) ^ (a & c) ^ (bb & c))) | 0;
          hh = g; g = f; f = e; e = (d + t1) | 0; d = c; c = bb; bb = a; a = (t1 + t2) | 0;
        }
        h = [a, bb, c, d, e, f, g, hh].map(function (x, j) { return (h[j] + x) | 0; });
      }
      out = new Uint8Array(32); v = new DataView(out.buffer);
      h.forEach(function (x, j) { v.setUint32(j * 4, x >>> 0); });
      return out;
    };
    SHA = { 'SHA-256': h256, 'SHA-512': h512 };
    return SHA;
  }
  async function digest(alg, bytes) {
    try { if (crypto.subtle) return new Uint8Array(await crypto.subtle.digest(alg, bytes)); } catch (e) {}
    var s = sha();
    if (!s) throw new Error('no digest');
    return s[alg](bytes);
  }

  async function fingerprint(pub) {
    try {
      var h = await digest('SHA-256', unb64(pub)), s = '';
      for (var i = 0; i < 10; i++) s += (h[i] < 16 ? '0' : '') + h[i].toString(16);
      return s.match(/.{4}/g).join('-');
    } catch (e) { return ''; }
  }

  // 纯 JS 的 Ed25519（RFC 8032）。验签给不带原生 Ed25519 的浏览器用（不少手机浏览器内核偏旧）；
  // 签名给控制端自己的身份密钥用（见下面的 signAnswer）。没有 BigInt 的浏览器用不了，返回 null
  var ED = null;
  function ed() {
    if (ED || typeof BigInt !== 'function') return ED;
    var N = BigInt, P = (N(1) << N(255)) - N(19), L = (N(1) << N(252)) + N('27742317777372353535851937790883648493');
    var mod = function (a) { a %= P; return a < 0 ? a + P : a; };
    var pow = function (b, e) { var r = N(1); b = mod(b); while (e > 0) { if (e & N(1)) r = mod(r * b); b = mod(b * b); e >>= N(1); } return r; };
    var inv = function (a) { return pow(a, P - N(2)); };
    var D = mod(N(-121665) * inv(N(121666))), I = pow(N(2), (P - N(1)) / N(4));
    var le = function (b) { var r = N(0); for (var i = b.length - 1; i >= 0; i--) r = (r << N(8)) | N(b[i]); return r; };
    var bytes = function (n) { var o = new Uint8Array(32); for (var i = 0; i < 32; i++) { o[i] = Number(n & N(255)); n >>= N(8); } return o; };
    var point = function (b) { // 解压一个点；不合法返回 null
      if (b.length !== 32) return null;
      var y = le(b) & ((N(1) << N(255)) - N(1)), sign = b[31] >> 7;
      if (y >= P) return null;
      var u = mod(y * y - N(1)), v = mod(D * y * y + N(1)), x2 = mod(u * inv(v)), x = pow(x2, (P + N(3)) / N(8));
      if (mod(x * x) !== x2) x = mod(x * I);
      if (mod(x * x) !== x2) return null;
      if (x === N(0) && sign) return null;
      if (Number(x & N(1)) !== sign) x = P - x;
      return [x, y, N(1), mod(x * y)];
    };
    var add = function (a, b) {
      var A = mod((a[1] - a[0]) * (b[1] - b[0])), B = mod((a[1] + a[0]) * (b[1] + b[0])), C = mod(N(2) * D * a[3] * b[3]), Dd = mod(N(2) * a[2] * b[2]);
      var E = B - A, F = Dd - C, G = Dd + C, H = B + A;
      return [mod(E * F), mod(G * H), mod(F * G), mod(E * H)];
    };
    var mul = function (k, p) { var r = [N(0), N(1), N(1), N(0)]; while (k > 0) { if (k & N(1)) r = add(r, p); p = add(p, p); k >>= N(1); } return r; };
    var enc = function (p) { var zi = inv(p[2]), x = mod(p[0] * zi), o = bytes(mod(p[1] * zi)); if (x & N(1)) o[31] |= 128; return o; };
    var eq = function (a, b) { return mod(a[0] * b[2]) === mod(b[0] * a[2]) && mod(a[1] * b[2]) === mod(b[1] * a[2]); };
    var B = point(bytes(mod(N(4) * inv(N(5)))));
    var cat = function () { var n = 0, i, o; for (i = 0; i < arguments.length; i++) n += arguments[i].length; o = new Uint8Array(n); n = 0; for (i = 0; i < arguments.length; i++) { o.set(arguments[i], n); n += arguments[i].length; } return o; };
    var h512 = function () { return digest('SHA-512', cat.apply(null, arguments)); };
    ED = { N: N, L: L, le: le, bytes: bytes, point: point, add: add, mul: mul, enc: enc, eq: eq, B: B, cat: cat, h512: h512 };
    return ED;
  }
  async function jsVerify(pubB, sigB, msgB) {
    var e = ed();
    if (!e) return null;
    if (sigB.length !== 64) return false;
    var A = e.point(pubB), R = e.point(sigB.subarray(0, 32)), s = e.le(sigB.subarray(32));
    if (!A || !R || s >= e.L) return false;
    var h = e.le(await e.h512(sigB.subarray(0, 32), pubB, msgB)) % e.L;
    return e.eq(e.mul(s, e.B), e.add(R, e.mul(h, A)));
  }
  // 由 32 字节种子算出密钥：{ a 标量, prefix, pub 公钥字节 }
  async function jsKey(seed) {
    var e = ed();
    if (!e) return null;
    var h = await e.h512(seed), lo = h.slice(0, 32);
    lo[0] &= 248; lo[31] &= 127; lo[31] |= 64;
    var a = e.le(lo);
    return { a: a, prefix: h.slice(32), pub: e.enc(e.mul(a, e.B)) };
  }
  async function jsSign(seed, msgB) {
    var e = ed(), k = await jsKey(seed);
    if (!k) return null;
    var r = e.le(await e.h512(k.prefix, msgB)) % e.L, R = e.enc(e.mul(r, e.B));
    var h = e.le(await e.h512(R, k.pub, msgB)) % e.L;
    return e.cat(R, e.bytes((r + h * k.a) % e.L));
  }

  // 返回 true / false；原生和纯 JS 两种都用不了时返回 null
  async function verify(pub, sig, msg) {
    var k, m = new TextEncoder().encode(msg);
    try { k = await crypto.subtle.importKey('raw', unb64(pub), { name: 'Ed25519' }, false, ['verify']); } catch (e) {
      // 没有原生 Ed25519（旧内核，或者不是安全上下文、根本没有 crypto.subtle）：用纯 JS 的。它也跑不了（没有 BigInt）才算“验不了”
      if (!ed()) return null;
      try { return await jsVerify(unb64(pub), unb64(sig), m); } catch (e2) { return false; }
    }
    try { return await crypto.subtle.verify({ name: 'Ed25519' }, k, unb64(sig), m); } catch (e) { return false; }
  }

  // 校验一份 offer。返回 { ok, state, fp, msg }：
  //   verified 签名对、公钥和钉住的一致；pinned 第一次见，已钉住；none 对方是老版本没带签名（也没钉过）；
  //   unsupported 本浏览器验不了；changed 公钥变了；missing 以前有签名现在没了；bad 签名不对
  // changed / missing 会问用户要不要继续（ask 可替换，默认 window.confirm）；bad 一律不放行
  async function check(device, sid, sdp, auth, ask) {
    ask = ask || function (t) { try { return window.confirm(t); } catch (e) { return false; } };
    var pinned = pins()[pk(device)] || '';
    var done = function (ok, state, fp, msg) {
      log(state, { device: device, fp: fp || '', ok: ok }, ok && state !== 'none' && state !== 'unsupported' ? 'log' : 'warn');
      return { ok: ok, state: state, fp: fp || '', msg: msg || '' };
    };
    if (!auth || !auth.pub || !auth.sig) {
      if (!pinned) return done(true, 'none');
      var go0 = ask('这台设备以前连接时带有身份签名，这次没有。\n可能是对方降级了客户端，也可能是连接被人冒充。\n\n仍然继续吗？');
      return done(!!go0, 'missing', '', '设备没有出示身份签名，已取消连接');
    }
    var fp = await fingerprint(auth.pub);
    var fps = dtlsFingerprints(sdp);
    if (!fps.length) return done(false, 'bad', fp, '握手信息不完整（没有证书指纹），已取消连接');
    var ok = await verify(auth.pub, auth.sig, 'sd1-handshake\n' + sid + '\n' + fps.join('\n'));
    if (ok === null) return done(true, 'unsupported', fp);
    if (!ok) return done(false, 'bad', fp, '设备身份签名校验失败，已取消连接');
    if (!pinned) { savePin(device, auth.pub); return done(true, 'pinned', fp); }
    if (pinned === auth.pub) return done(true, 'verified', fp);
    var oldFp = await fingerprint(pinned);
    var go = ask('这台设备的身份密钥和上次不一样。\n\n上次：' + oldFp + '\n这次：' + fp + '\n\n对方重装或重置过客户端会这样；如果没有，可能是有人在冒充这台设备。\n请在对方电脑的客户端里核对指纹，确认一致再继续。\n\n信任新的密钥并继续吗？');
    if (go) savePin(device, auth.pub);
    return done(!!go, 'changed', fp, '设备身份密钥变了，已取消连接');
  }

  // ---------- 本控制端自己的身份（协议第 3 节）----------
  // 这个浏览器的一对密钥，种子存在 localStorage sd_ck。给 answer 里的证书指纹签名后，
  // 被控端就能认出“是不是上次那个控制端”，并按它本机的授权名单放行，而不是只听服务器的。
  var CK = 'sd_ck', mine = null;
  var b64 = function (u8) { var s = ''; for (var i = 0; i < u8.length; i++) s += String.fromCharCode(u8[i]); return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, ''); };
  async function me() {
    if (mine) return mine;
    var seed;
    try { seed = unb64(localStorage.getItem(CK) || ''); } catch (e) { seed = null; }
    if (!seed || seed.length !== 32) {
      seed = crypto.getRandomValues(new Uint8Array(32));
      try { localStorage.setItem(CK, b64(seed)); } catch (e) {}
    }
    var k = await jsKey(seed);
    if (!k) return null;
    mine = { seed: seed, pub: b64(k.pub) };
    return mine;
  }
  // 在 SuperDesk 客户端的远控窗口里：身份用客户端程序自己的那把钥匙（经 clipBase 的 /id、/sign，私钥不进页面）。
  // 以前这里用的是网页自己的钥匙，同一个客户端的隧道、文件、终端用的却是程序的钥匙：对面授权名单里成了两个控制端，
  // 配对了画面、隧道还得再允许一次。问不到（老客户端、接口出错）就照旧用网页自己的；一个页面只问一次，前后保持同一个身份
  var natP = null;
  function nat() {
    if (natP) return natP;
    var E = window.__SD_EMBED;
    if (!E || !E.idn || !E.clipBase || typeof fetch !== 'function') return (natP = Promise.resolve(null));
    natP = fetch(E.clipBase + '/id').then(function (r) { return r.json(); }).then(function (j) {
      if (!j || !j.pub) throw new Error((j && j.msg) || 'no pub');
      return { base: E.clipBase, pub: j.pub };
    }).catch(function (e) { log('native-id-fail', { err: String(e && e.message || e) }, 'warn'); return null; });
    return natP;
  }
  // 这个页面以前用过的网页钥匙（没用过就不新建）：换到程序的钥匙时拿它担保一次，对面把授权过到新钥匙名下
  function oldSeed() {
    try { var s = unb64(localStorage.getItem(CK) || ''); return s.length === 32 ? s : null; } catch (e) { return null; }
  }
  async function natSign(n, sid, fps) {
    var r = await fetch(n.base + '/sign', { method: 'POST', body: JSON.stringify({ sid: sid, fps: fps }) });
    var j = await r.json();
    if (!j || !j.sig || j.pub !== n.pub) throw new Error((j && j.msg) || 'sign failed');
    var auth = { v: 1, pub: n.pub, sig: j.sig }, seed = oldSeed();
    if (seed) {
      try {
        var k = await jsKey(seed), ls = await jsSign(seed, new TextEncoder().encode('sd1-link\n' + sid + '\n' + n.pub + '\n' + fps.join('\n')));
        if (k && ls) auth.also = { pub: b64(k.pub), sig: b64(ls) };
      } catch (e) {}
    }
    return auth;
  }
  // answer 的身份签名：{v, pub, sig}，签的是 "sd1-handshake-answer\n<会话号>\n<指纹…>"。签不了返回 null（照常连，对方按老控制端处理）
  async function signAnswer(sid, sdp) {
    try {
      var fps = dtlsFingerprints(sdp), n = await nat();
      if (n && fps.length) {
        try { return await natSign(n, sid, fps); } catch (e) { log('native-sign-fail', { err: String(e && e.message || e) }, 'warn'); return null; }
      }
      var m = await me();
      if (!m || !fps.length) return null;
      var sig = await jsSign(m.seed, new TextEncoder().encode('sd1-handshake-answer\n' + sid + '\n' + fps.join('\n')));
      return sig ? { v: 1, pub: m.pub, sig: b64(sig) } : null;
    } catch (e) { log('sign-fail', { err: String(e && e.message || e) }, 'warn'); return null; }
  }
  async function myPub() { var n = await nat(); if (n) return n.pub; var m = await me(); return m ? m.pub : ''; }
  async function myFingerprint() { var p = await myPub(); return p ? fingerprint(p) : ''; }

  window.SDID = { check: check, _jsVerify: jsVerify, _jsSign: jsSign, _jsKey: jsKey, signAnswer: signAnswer, myFingerprint: myFingerprint, myPub: myPub, _digest: digest, pin: savePin, fingerprint: fingerprint, dtlsFingerprints: dtlsFingerprints, pins: pins,
    forget: function (id) { try { var p = pins(); delete p[pk(id)]; localStorage.setItem(KEY, JSON.stringify(p)); } catch (e) {} } };
})();
