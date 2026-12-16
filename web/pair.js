// 短码配对（开放协议 docs/protocol.md 第 3.4 节）：锁定模式的设备上生成一次性 6 位配对码，
// 新控制端凭它把自己的公钥加进设备的授权名单，人不用在设备前核对指纹。
// 用 CPace（ristretto255 上的 PAKE）：配对码本身不经过任何人，服务器只看到双方各发的一个随机点，
// 离线猜不出码；每次在线尝试只能猜一个码，设备那边每个码最多给 5 次。成功后双方都确认了对方的公钥
// （控制端顺带把设备公钥钉住，比“第一次见就信”更强）。
// 同一套算法也用来核对访客的验证码 / 访问密码（guest，协议第 3.6 节），让密码不经过服务器。
// 纯 JS + BigInt，不依赖 crypto.subtle（客户端远控窗口是 http 页面，没有它）。和被控端 native/src/pake.rs 逐字节一致。
(function () {
  'use strict';
  if (typeof BigInt !== 'function') return;
  var N = BigInt, _0 = N(0), _1 = N(1), _2 = N(2);
  var P = (_1 << N(255)) - N(19);
  var L = (_1 << N(252)) + N('27742317777372353535851937790883648493');
  var mod = function (a) { a %= P; return a < _0 ? a + P : a; };
  var pow = function (b, e) { var r = _1; b = mod(b); while (e > _0) { if (e & _1) r = mod(r * b); b = mod(b * b); e >>= _1; } return r; };
  var inv = function (a) { return pow(a, P - _2); };
  var neg = function (a) { return mod(a) & _1; }; // IS_NEGATIVE：最低位是 1
  var abs = function (a) { a = mod(a); return a & _1 ? P - a : a; };
  var D = mod(-N(121665) * inv(N(121666)));
  var SQRT_M1 = pow(_2, (P - _1) / N(4));
  // RFC 9496 第 4.1 节的常数（单元测试里按定义核对过）
  var SQRT_AD_MINUS_ONE = N('25063068953384623474111414158702152701244531502492656460079210482610430750235');
  var INVSQRT_A_MINUS_D = N('54469307008909316920995813868745141605393597292927456921205312896311721017578');
  var ONE_MINUS_D_SQ = N('1159843021668779879193775521855586647937357759715417654439879720876111806838');
  var D_MINUS_ONE_SQ = N('40440834346308536858101042469323190826248399146238708352240133220865137265952');

  var le = function (b) { var r = _0; for (var i = b.length - 1; i >= 0; i--) r = (r << N(8)) | N(b[i]); return r; };
  var bytes = function (n) { var o = new Uint8Array(32); for (var i = 0; i < 32; i++) { o[i] = Number(n & N(255)); n >>= N(8); } return o; };

  // RFC 9496 4.2 SQRT_RATIO_M1：返回 [u/v 是不是平方数, 非负的根（或 sqrt(i*u/v)）]
  function sqrtRatio(u, v) {
    var v3 = mod(v * v * v), v7 = mod(v3 * v3 * v);
    var r = mod(mod(u * v3) * pow(u * v7, (P - N(5)) / N(8)));
    var check = mod(v * r * r), mu = mod(-u);
    var correct = check === mod(u), flipped = check === mu, flippedI = check === mod(mu * SQRT_M1);
    if (flipped || flippedI) r = mod(r * SQRT_M1);
    return [correct || flipped, abs(r)];
  }
  // 扩展坐标 (X, Y, Z, T)，a = -1 的扭曲爱德华曲线；这个加法公式对倍点同样成立
  function add(p, q) {
    var A = mod((p[1] - p[0]) * (q[1] - q[0])), B = mod((p[1] + p[0]) * (q[1] + q[0]));
    var C = mod(p[3] * _2 * D * q[3]), Dd = mod(p[2] * _2 * q[2]);
    var E = B - A, F = Dd - C, G = Dd + C, H = B + A;
    return [mod(E * F), mod(G * H), mod(F * G), mod(E * H)];
  }
  function mul(k, p) { var r = [_0, _1, _1, _0]; while (k > _0) { if (k & _1) r = add(r, p); p = add(p, p); k >>= _1; } return r; }
  // RFC 9496 4.3.1 解码：不合法（非规范编码、不在群里）返回 null
  function decode(b) {
    if (!b || b.length !== 32) return null;
    var s = le(b);
    if (s >= P || neg(s)) return null;
    var ss = mod(s * s), u1 = mod(_1 - ss), u2 = mod(_1 + ss), u2s = mod(u2 * u2);
    var v = mod(-(D * mod(u1 * u1)) - u2s);
    var w = sqrtRatio(_1, mod(v * u2s)), dx = mod(w[1] * u2), dy = mod(w[1] * dx * v);
    var x = abs(_2 * s * dx), y = mod(u1 * dy), t = mod(x * y);
    if (!w[0] || neg(t) || y === _0) return null;
    return [x, y, _1, t];
  }
  // RFC 9496 4.3.2 编码
  function encode(p) {
    var X = p[0], Y = p[1], Z = p[2], T = p[3];
    var u1 = mod((Z + Y) * (Z - Y)), u2 = mod(X * Y);
    var w = sqrtRatio(_1, mod(u1 * u2 * u2)), d1 = mod(w[1] * u1), d2 = mod(w[1] * u2), zi = mod(d1 * d2 * T);
    var rot = neg(T * zi), x = rot ? mod(Y * SQRT_M1) : X, y = rot ? mod(X * SQRT_M1) : Y;
    var di = rot ? mod(d1 * INVSQRT_A_MINUS_D) : d2;
    if (neg(x * zi)) y = mod(-y);
    return bytes(abs(di * (Z - y)));
  }
  // RFC 9496 4.3.4 单向映射（Elligator）与 from_uniform_bytes
  function map(t) {
    var r = mod(SQRT_M1 * t * t), u = mod((r + _1) * ONE_MINUS_D_SQ), v = mod((-_1 - r * D) * (r + D));
    var w = sqrtRatio(u, v), s = w[1];
    if (!w[0]) s = mod(-abs(s * t));
    var c = w[0] ? mod(-_1) : r;
    var Nn = mod(c * (r - _1) * D_MINUS_ONE_SQ - v);
    var w0 = mod(_2 * s * v), w1 = mod(Nn * SQRT_AD_MINUS_ONE), w2 = mod(_1 - s * s), w3 = mod(_1 + s * s);
    return [mod(w0 * w3), mod(w2 * w1), mod(w1 * w3), mod(w0 * w2)];
  }
  var low255 = function (b) { var c = b.slice(); c[31] &= 127; return mod(le(c)); };
  function fromUniform(b64bytes) { return add(map(low255(b64bytes.subarray(0, 32))), map(low255(b64bytes.subarray(32, 64)))); }
  var isZero = function (b) { for (var i = 0; i < b.length; i++) if (b[i]) return false; return true; };

  var te = function (s) { return new TextEncoder().encode(s); };
  var cat = function () { var n = 0, i, o; for (i = 0; i < arguments.length; i++) n += arguments[i].length; o = new Uint8Array(n); n = 0; for (i = 0; i < arguments.length; i++) { o.set(arguments[i], n); n += arguments[i].length; } return o; };
  var b64 = function (u8) { var s = ''; for (var i = 0; i < u8.length; i++) s += String.fromCharCode(u8[i]); return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, ''); };
  var unb64 = function (s) { s = String(s || '').replace(/-/g, '+').replace(/_/g, '/'); while (s.length % 4) s += '='; var bin = atob(s), o = new Uint8Array(bin.length); for (var i = 0; i < bin.length; i++) o[i] = bin.charCodeAt(i); return o; };
  var digest = function (alg, b) { return window.SDID._digest(alg, b); };
  async function hmac256(key, msg) {
    var k = new Uint8Array(64), ip = new Uint8Array(64), op = new Uint8Array(64), i;
    k.set(key.length > 64 ? await digest('SHA-256', key) : key);
    for (i = 0; i < 64; i++) { ip[i] = k[i] ^ 0x36; op[i] = k[i] ^ 0x5c; }
    return digest('SHA-256', cat(op, await digest('SHA-256', cat(ip, msg))));
  }
  var eqBytes = function (a, b) { if (a.length !== b.length) return false; var d = 0; for (var i = 0; i < a.length; i++) d |= a[i] ^ b[i]; return d === 0; };
  // 码只认数字：用户输入里的空格、短横线都去掉
  var normCode = function (c) { return String(c || '').replace(/\D/g, ''); };

  // 生成元 G 绑定口令（配对码）、设备码、这一轮的编号、控制端公钥。
  // label 是用途：'pair' 短码配对；'guest' 凭验证码 / 访问密码来访（协议第 3.6 节）。用途写进哈希前缀，两边的消息互相冒用不了
  async function generator(label, secret, device, sid, ctl) {
    return fromUniform(await digest('SHA-512', te('sd1-' + label + '-g\n' + secret + '\n' + device + '\n' + sid + '\n' + ctl)));
  }
  async function confirmKeys(label, sid, ctl, dev, yc, yd, k) {
    var isk = await digest('SHA-512', cat(te('sd1-' + label + '-k\n' + sid + '\n' + ctl + '\n' + dev + '\n'), yc, yd, k));
    return { dev: await hmac256(isk, te('sd1-' + label + '-dev')), ctl: await hmac256(isk, te('sd1-' + label + '-ctl')) };
  }
  function scalar() { return le(crypto.getRandomValues(new Uint8Array(64))) % L; }

  async function beginAs(label, secret, device, ctl, _y, _sid) {
    var sid = _sid || b64(crypto.getRandomValues(new Uint8Array(16)));
    var y = _y || scalar(), g = await generator(label, secret, String(device), sid, ctl);
    var yc = encode(mul(y, g));
    return { msg: { v: 1, step: 1, sid: sid, ctl: ctl, y: b64(yc) }, st: { label: label, device: String(device), sid: sid, ctl: ctl, y: y, yc: yc } };
  }
  // 控制端第 1 步：{v, step:1, sid, ctl, y}。ctl 是本控制端的身份公钥（identity.js 的 sd_ck）
  async function begin(device, code, ctl, _y, _sid) {
    code = normCode(code);
    if (code.length < 6) throw new Error('配对码是 6 位数字');
    return beginAs('pair', code, device, ctl, _y, _sid);
  }
  // 控制端第 3 步：验设备的确认码，给出自己的确认码和设备公钥。码不对（或被人中间替换）就抛错
  async function answer(st, m) {
    var what = st.label === 'guest' ? '核对' : '配对';
    if (!m || m.sid !== st.sid) throw new Error(what + '应答对不上');
    if (m.err) throw new Error(String(m.err));
    var yd = unb64(m.y), pt = decode(yd), dev = String(m.dev || '');
    if (!pt || isZero(yd) || !/^[A-Za-z0-9_-]{43}$/.test(dev)) throw new Error(what + '应答格式不对');
    var k = encode(mul(st.y, pt));
    if (isZero(k)) throw new Error(what + '应答格式不对');
    var c = await confirmKeys(st.label, st.sid, st.ctl, dev, st.yc, yd, k);
    if (!eqBytes(c.dev, unb64(m.mac))) { var e = new Error(st.label === 'guest' ? '验证码或固定密码不对' : '配对码不对（或已过期、已用过）'); e.wrong = true; throw e; }
    return { msg: { v: 1, step: 3, sid: st.sid, mac: b64(c.ctl) }, dev: dev };
  }
  var hex = function (u8) { var s = ''; for (var i = 0; i < u8.length; i++) s += (u8[i] < 16 ? '0' : '') + u8[i].toString(16); return s; };
  // 验证码 / 固定密码（协议第 3.6 节，谁连都要过这一关）：和设备直接核对密码，密码不经过服务器。
  // ask(data) 把一条消息经服务器转给设备并等它的应答。核对通过返回 'ok'（设备给本控制端的公钥记了一张通行票，
  // 随后的会话凭 answer 上的身份签名兑掉）；设备太旧不支持返回 'nogp'；密码不对或设备不接受时抛错
  async function guest(device, pass, ctl, ask) {
    var sid0 = b64(crypto.getRandomValues(new Uint8Array(16)));
    var hello = await ask({ v: 1, k: 'guest', step: 0, sid: sid0 });
    if (hello.code === 'nogp') return 'nogp';
    if (hello.err) throw new Error(String(hello.err));
    var kinds = Array.isArray(hello.kinds) ? hello.kinds : [], tries = [];
    pass = String(pass || '').trim();
    var digits = pass.replace(/\s/g, '');
    // 6 位数字先当验证码试；设备两种都认时不对再当固定密码试一次
    if (kinds.indexOf('temp') >= 0 && /^\d{6}$/.test(digits)) tries.push(['temp', 't:' + digits]);
    // 设备不存固定密码的明文，只存带盐的哈希：拿哈希当口令，这边凭设备给的盐算出同一个
    if (kinds.indexOf('fixed') >= 0) tries.push(['fixed', 'f:' + hex(await digest('SHA-256', te('superdesk-access|' + String(hello.salt || '') + '|' + pass)))]);
    if (!tries.length) { var en = new Error(kinds.indexOf('temp') >= 0 ? '对方只认 6 位数字的验证码' : '对方没有可用的验证方式'); en.wrong = kinds.indexOf('temp') >= 0; throw en; }
    var last = null;
    for (var i = 0; i < tries.length; i++) {
      var b = await beginAs('guest', tries[i][1], device, ctl);
      b.msg.k = 'guest'; b.msg.kind = tries[i][0];
      var a;
      try { a = await answer(b.st, await ask(b.msg)); } catch (e) { if (e.wrong) { last = e; continue; } throw e; }
      a.msg.k = 'guest';
      var fin = await ask(a.msg);
      if (fin && fin.ok) return 'ok';
      last = new Error(String((fin && fin.err) || '验证码或访问密码不对'));
    }
    throw last;
  }
  // 当面同意（规范 3.5）：不知道密码时，请坐在那台设备前的人点“接受”。同意后设备给本控制端的公钥记一张通行票，
  // 和核对密码通过一样。服务器只转交：两边各出一个随机数（控制端先交承诺、后亮出来），连同双方公钥算出 4 位核对码，
  // 两边屏幕上各显示一份——服务器要是把人换了（换公钥），两边的核对码就对不上。和被控端 native/src/ask.rs 逐字节一致
  async function askCommit(sid, ctl, n) { return b64(await digest('SHA-256', te('sd1-ask-c\n' + sid + '\n' + ctl + '\n' + n))); }
  async function askCode(sid, ctl, dev, nc, nd) {
    var h = await digest('SHA-256', te('sd1-ask-s\n' + sid + '\n' + ctl + '\n' + dev + '\n' + nc + '\n' + nd));
    return ('000' + ((h[0] * 16777216 + h[1] * 65536 + h[2] * 256 + h[3]) % 10000)).slice(-4);
  }
  // ask(data) 发一条并等应答；wait(sid, 毫秒) 不发、只等设备再回一条；onWait({code, wait, sid}) 在对方弹出询问时调用。
  // 同意返回 { dev, code }；拒绝、超时、对方不支持时抛错，e.code 是 denied / timeout / noask / busy
  async function request(ctl, ask, wait, onWait) {
    var sid = b64(crypto.getRandomValues(new Uint8Array(16))), nc = b64(crypto.getRandomValues(new Uint8Array(16)));
    var bad = function (m, dflt) { var e = new Error(String((m && m.err) || dflt)); e.code = (m && m.code) || ''; return e; };
    var a = await ask({ v: 1, k: 'guest', step: 'ask', sid: sid, ctl: ctl, c: await askCommit(sid, ctl, nc) });
    // 老版本的设备不认识这一步，回的是“消息格式不对”
    if (!a || a.err || a.step !== 'ask') { var e0 = bad(a, '对方的设备不支持请求连接'); if (!e0.code) { e0.code = 'noask'; e0.message = '对方的设备不支持请求连接（版本太旧），请输入验证码或固定密码'; } throw e0; }
    var dev = String(a.dev || ''), nd = String(a.n || '');
    if (!/^[A-Za-z0-9_-]{43}$/.test(dev) || !/^[A-Za-z0-9_-]{16,64}$/.test(nd)) throw new Error('应答格式不对');
    var code = await askCode(sid, ctl, dev, nc, nd);
    var r = await ask({ v: 1, k: 'guest', step: 'ask-open', sid: sid, n: nc });
    if (r && r.step === 'ask-wait') {
      var secs = Math.min(Math.max(Number(r.wait) || 60, 5), 300);
      if (onWait) onWait({ code: code, wait: secs, sid: sid });
      try { r = await wait(sid, (secs + 10) * 1000); } catch (e) { r = { err: '对方一直没有应答', code: 'timeout' }; }
    }
    if (!r || r.step !== 'ask-done' || r.ok !== true) throw bad(r, '对方没有同意');
    return { dev: dev, code: code };
  }
  // 设备那一侧（被控端在 Rust 里实现同样的步骤；这里给测试和以后的网页被控端用）
  async function respond(device, code, dev, m, _y) { return respondAs('pair', normCode(code), device, dev, m, _y); }
  async function respondAs(label, secret, device, dev, m, _y) {
    var yc = unb64(m.y), pt = decode(yc);
    if (!pt || isZero(yc)) throw new Error('bad');
    var y = _y || scalar(), g = await generator(label, secret, String(device), m.sid, m.ctl);
    var yd = encode(mul(y, g)), k = encode(mul(y, pt));
    var c = await confirmKeys(label, m.sid, m.ctl, dev, yc, yd, k);
    return { msg: { v: 1, step: 2, sid: m.sid, dev: dev, y: b64(yd), mac: b64(c.dev) }, expect: b64(c.ctl) };
  }

  window.SDPAIR = { begin: begin, answer: answer, respond: respond, normCode: normCode, guest: guest, beginAs: beginAs, respondAs: respondAs, request: request, askCommit: askCommit, askCode: askCode,
    _r255: { encode: encode, decode: decode, fromUniform: fromUniform, mul: mul, add: add, base: function () { return decode(unb64('4vKuCmq8TnGohKlhxQBRX1jjC2qlgt2NtqZZReCNLXY')); }, consts: { D: D, SQRT_M1: SQRT_M1, SQRT_AD_MINUS_ONE: SQRT_AD_MINUS_ONE, INVSQRT_A_MINUS_D: INVSQRT_A_MINUS_D, ONE_MINUS_D_SQ: ONE_MINUS_D_SQ, D_MINUS_ONE_SQ: D_MINUS_ONE_SQ, P: P } } };
})();
