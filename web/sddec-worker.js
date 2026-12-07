// 网页端的软件解码 worker（见 h265wc.js 的 wasmDecoder、wasm/sddec.c）：FFmpeg 编成的 WebAssembly 解 H.264 / H.265，
// 解出的 YUV 平面拷出来交回页面，由页面用 WebGL 画（真彩 4:4:4 的色度一点不丢）。
// 页面 → 这里：{t:'au', hevc, key, data(ArrayBuffer)}；{t:'recycle', bufs:[ArrayBuffer…]} 还回用完的平面缓冲。
// 这里 → 页面：{t:'ready'} / {t:'fail', why}；每个 au 回一条：{t:'frame', …平面} 或 {t:'none'} 或 {t:'err', code}
'use strict';
var M = null, hevcNow = -1, pool = [];
// 同样大小的缓冲反复用（每帧几兆，不用就全靠垃圾回收）
function take(n) {
  for (var i = 0; i < pool.length; i++) if (pool[i].byteLength === n) return pool.splice(i, 1)[0];
  return new ArrayBuffer(n);
}
function copy(ptr, n) {
  var b = take(n);
  new Uint8Array(b).set(M.HEAPU8.subarray(ptr, ptr + n));
  return b;
}
importScripts('sddec.js');
self.SDDec().then(function (m) {
  M = m;
  self.postMessage({ t: 'ready' });
}, function (e) {
  self.postMessage({ t: 'fail', why: 'load: ' + ((e && e.message) || e) });
});
self.onmessage = function (e) {
  var d = e.data;
  if (d.t === 'recycle') {
    // 最多留 9 块（3 帧），格式变了旧的自然被挤掉
    for (var i = 0; i < d.bufs.length; i++) pool.push(d.bufs[i]);
    while (pool.length > 9) pool.shift();
    return;
  }
  if (d.t !== 'au' || !M) return;
  var hevc = d.hevc ? 1 : 0;
  // 编码格式变了（真彩会话里显卡直编退回普通编码器）：换解码器，只在关键帧上换
  if (hevc !== hevcNow) {
    if (!d.key) return self.postMessage({ t: 'err', code: -1000 });
    var r = M._dec_open(hevc);
    if (r < 0) return self.postMessage({ t: 'err', code: r });
    hevcNow = hevc;
  }
  var t0 = performance.now(), n = d.data.byteLength, p = M._dec_buf(n);
  if (!p) return self.postMessage({ t: 'err', code: -1001 });
  M.HEAPU8.set(new Uint8Array(d.data), p);
  var got = M._dec_decode(n);
  if (got < 0) return self.postMessage({ t: 'err', code: got });
  if (got === 0) return self.postMessage({ t: 'none' });
  var I = M.HEAP32.subarray(M._dec_info() >> 2, (M._dec_info() >> 2) + 16);
  var w = I[0], h = I[1], sub = I[2], cw = I[9], ch = I[10];
  var y = copy(I[3], I[6] * h), u = null, v = null;
  if (sub !== 3) { u = copy(I[4], I[7] * ch); v = copy(I[5], I[8] * ch); }
  var f = { t: 'frame', w: w, h: h, sub: sub, cw: cw, ch: ch, ly: I[6], lu: I[7], lv: I[8], full: I[11], mat: I[12], y: y, u: u, v: v, ms: performance.now() - t0, key: !!d.key };
  self.postMessage(f, u ? [y, u, v] : [y]);
};
