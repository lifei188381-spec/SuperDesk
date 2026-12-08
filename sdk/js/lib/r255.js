// ristretto255（RFC 9496）：解码、编码、单向映射、点乘。纯 BigInt，够密码核对用（每次核对两三次点乘）。
// 这一段和 web/pair.js 里的是同一份代码，改动要两边一起改；对照样例见 test/vectors.test.js。
'use strict';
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


var BASE = decode(Uint8Array.from(Buffer.from('4vKuCmq8TnGohKlhxQBRX1jjC2qlgt2NtqZZReCNLXY', 'base64url')));
module.exports = { encode: encode, decode: decode, fromUniform: fromUniform, mul: mul, add: add, isZero: isZero, le: le, L: L, BASE: BASE };
