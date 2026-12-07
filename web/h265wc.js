// 页面自己解码、自己显示画面（window.SDWC）：被控端把 H.265 / 真彩 4:4:4 码流装在“H.264 外壳”里发来，
// 页面在“编码帧变换”里认出外壳、取出码流，按能力挑解码器：
//   1. 浏览器的 WebCodecs（能硬解的就硬解；4:4:4 先实测能不能保住色度）；
//   2. 客户端自带的解码器（Mac 的 VideoToolbox、Windows 的 Media Foundation，见 native/src/ndec/，画面由客户端画）；
//   3. 页面里的软件解码器（FFmpeg 编成的 WebAssembly，见 wasm/sddec.c、sddec-worker.js），浏览器解不了的 4:4:4 交给它。
// 1、3 解出的画面都由页面用 WebGL 画在一块垫在 <video> 下面的画布上（4:4:4 的色度一点不丢，也不依赖轨道生成器），
// <video> 只负责放声音、占位和接键鼠（远控舞台的 DOM、坐标换算都不用改）。
// 被控端照常按 H.264 协商视频轨（NACK、前向纠错、拥塞控制都照旧），外壳格式见 native/src/video/hevcwrap.rs；
// 认不出外壳的帧（老版本被控端、被控端不能编 H.265）原样放行，走浏览器自己的 H.264 解码。
// 最早是给 Windows 上的 Edge 内核用的：微软在 Edge 里关掉了 WebRTC 的 H.265，但 WebCodecs 能用显卡解 H.265。
// 本文件也被 h265wc-worker.js 用 importScripts 载入，顶层不能碰 window / document。
(function (G) {
  'use strict';
  // Main profile、level 5.1：4K60 以内都够；解码器基本不看 level
  var CODEC = 'hev1.1.6.L153.B0';
  // 真彩会话（外壳标志 bit2）里外壳装的可能是：H.265 4:4:4（RExt）、H.264 High 4:4:4，显卡直编退回普通编码器时是 4:2:0 的 H.264 / H.265
  function codecOf(r) {
    if (r.h264) return r.c444 ? 'avc1.F40033' : 'avc1.640033';
    return r.c444 ? 'hev1.4.10.L153.B0' : CODEC;
  }

  // 去掉防竞争字节（00 00 03 → 00 00）
  function unescapeEpb(b, from) {
    var out = new Uint8Array(b.length - from), o = 0, z = 0, i, v;
    for (i = from; i < b.length; i++) {
      v = b[i];
      if (z >= 2 && v === 3) { z = 0; continue; }
      out[o++] = v;
      z = v === 0 ? z + 1 : 0;
    }
    return out.subarray(0, o);
  }

  // 在一帧 H.264（Annex-B）里找外壳：找到返回 { key, seq, au }，否则 null。
  // 外壳 NAL 一定在帧的最前面（关键帧前面只有假 SPS / PPS，十几个字节），只看前 64 字节
  function unwrap(buf) {
    var n = Math.min(buf.length - 8, 64), i, t, raw, len;
    for (i = 0; i < n; i++) {
      if (buf[i] !== 0 || buf[i + 1] !== 0 || buf[i + 2] !== 1) continue;
      t = buf[i + 3] & 0x1f;
      if ((t === 1 || t === 5) && buf[i + 4] === 0xE0 && buf[i + 5] === 0x53 && buf[i + 6] === 0x44 && buf[i + 7] === 0x48 && buf[i + 8] === 0x35) {
        raw = unescapeEpb(buf, i + 4);
        if (raw.length < 14 || raw[5] !== 1) return null;
        len = ((raw[9] << 24) | (raw[10] << 16) | (raw[11] << 8) | raw[12]) >>> 0;
        if (13 + len > raw.length) return null;
        return { key: !!(raw[6] & 1), h264: !!(raw[6] & 2), c444: !!(raw[6] & 4), seq: (raw[7] << 8) | raw[8], au: raw.subarray(13, 13 + len) };
      }
    }
    return null;
  }

  // 从关键帧（Annex-B）里的 SPS 读出画面宽高（已扣掉裁剪窗口）。读不出返回 null。
  // 配置解码器时要带上：不带的话 Chromium 按默认 1280×720 建解码面，Edge 内核上输出被压成 1280×720，后续帧还会解码出错
  function spsSize(au) {
    var i, n = au.length - 5, sps = null;
    for (i = 0; i < n; i++) {
      if (au[i] === 0 && au[i + 1] === 0 && au[i + 2] === 1 && ((au[i + 3] >> 1) & 0x3f) === 33) {
        var end = i + 3;
        while (end < au.length - 2 && !(au[end] === 0 && au[end + 1] === 0 && (au[end + 2] === 1 || au[end + 2] === 0))) end++;
        sps = unescapeEpb(au.subarray(0, end < au.length - 2 ? end : au.length), i + 5);
        break;
      }
    }
    if (!sps) return null;
    var pos = 0;
    function bit() { var v = (sps[pos >> 3] >> (7 - (pos & 7))) & 1; pos++; return v; }
    function bits(k) { var v = 0; while (k--) v = v * 2 + bit(); return v; }
    function ue() { var z = 0; while (pos < sps.length * 8 && !bit()) z++; return z > 31 ? -1 : bits(z) + Math.pow(2, z) - 1; }
    try {
      bits(4);
      var maxSub = bits(3), j, prof = [], lvl = [];
      bit();
      pos += 96; // general_profile_space … general_level_idc
      for (j = 0; j < maxSub; j++) { prof[j] = bit(); lvl[j] = bit(); }
      if (maxSub > 0) pos += 2 * (8 - maxSub);
      for (j = 0; j < maxSub; j++) { if (prof[j]) pos += 88; if (lvl[j]) pos += 8; }
      ue();
      var chroma = ue();
      if (chroma === 3) bit();
      var w = ue(), h = ue();
      if (bit()) {
        var sw = chroma === 1 || chroma === 2 ? 2 : 1, sh = chroma === 1 ? 2 : 1;
        var l = ue(), r = ue(), t = ue(), b = ue();
        w -= sw * (l + r); h -= sh * (t + b);
      }
      if (pos > sps.length * 8 || !(w > 0 && h > 0 && w <= 16384 && h <= 16384)) return null;
      return { w: w, h: h };
    } catch (e) { return null; }
  }

  // 同上，H.264 的 SPS（NAL 类型 7）
  function spsSize264(au) {
    var i, n = au.length - 4, sps = null;
    for (i = 0; i < n; i++) {
      if (au[i] === 0 && au[i + 1] === 0 && au[i + 2] === 1 && (au[i + 3] & 0x1f) === 7) {
        var end = i + 3;
        while (end < au.length - 2 && !(au[end] === 0 && au[end + 1] === 0 && (au[end + 2] === 1 || au[end + 2] === 0))) end++;
        sps = unescapeEpb(au.subarray(0, end < au.length - 2 ? end : au.length), i + 4);
        break;
      }
    }
    if (!sps) return null;
    var pos = 0;
    function bit() { var v = (sps[pos >> 3] >> (7 - (pos & 7))) & 1; pos++; return v; }
    function bits(k) { var v = 0; while (k--) v = v * 2 + bit(); return v; }
    function ue() { var z = 0; while (pos < sps.length * 8 && !bit()) z++; return z > 31 ? -1 : bits(z) + Math.pow(2, z) - 1; }
    function se() { var k = ue(); return k & 1 ? (k + 1) / 2 : -k / 2; }
    try {
      var prof = bits(8), chroma = 1, j;
      bits(16); ue();
      if ([100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].indexOf(prof) >= 0) {
        chroma = ue();
        if (chroma === 3) bit();
        ue(); ue(); bit();
        if (bit()) return null; // 带缩放矩阵（显卡编码器不会发）：不细解了
      }
      ue();
      var poc = ue();
      if (poc === 0) ue();
      else if (poc === 1) { bit(); se(); se(); var nc = ue(); for (j = 0; j < nc; j++) se(); }
      ue(); bit();
      var w = (ue() + 1) * 16, hm = ue() + 1, fmo = bit();
      var h = hm * 16 * (2 - fmo);
      if (!fmo) bit();
      bit();
      if (bit()) {
        var cx = chroma === 1 || chroma === 2 ? 2 : 1, cy = (chroma === 1 ? 2 : 1) * (2 - fmo);
        var l = ue(), r = ue(), t = ue(), b = ue();
        w -= cx * (l + r); h -= cy * (t + b);
      }
      if (pos > sps.length * 8 || !(w > 0 && h > 0 && w <= 16384 && h <= 16384)) return null;
      return { w: w, h: h };
    } catch (e) { return null; }
  }

  var api = { unwrap: unwrap, spsSize: spsSize, spsSize264: spsSize264, codecOf: codecOf, CODEC: CODEC };
  G.SDWC = api;
  if (typeof document === 'undefined') return; // worker 里只要 unwrap

  // ---------------- 自己画画面（WebGL） ----------------
  // 解出来的画面不交给 <video> 放，而是页面自己用 WebGL 画在一块画布上：
  //   - WebCodecs 解出的 VideoFrame 直接当纹理（浏览器按帧自带的色彩信息转 RGB）；
  //   - 软件解码器（WebAssembly）解出的 Y / U / V 三个平面各当一张纹理，着色器里按 BT.709 / BT.601 转 RGB，
  //     4:4:4 的色度一点不丢（浏览器的视频轨、MediaStreamTrackGenerator 在一些内核上会悄悄转成 4:2:0）。
  // 这样也不再依赖只有 Chromium 才有的轨道生成器，Safari、Firefox 一样能走。
  var VS = 'attribute vec2 p;varying vec2 t;void main(){t=vec2(p.x*0.5+0.5,0.5-p.y*0.5);gl_Position=vec4(p,0.0,1.0);}';
  var FS_HEAD = '#ifdef GL_FRAGMENT_PRECISION_HIGH\nprecision highp float;\n#else\nprecision mediump float;\n#endif\nvarying vec2 t;';
  var FS_RGB = FS_HEAD + 'uniform sampler2D a;void main(){gl_FragColor=vec4(texture2D(a,t).rgb,1.0);}';
  // s.x / s.y：亮度 / 色度平面的有效宽度占行跨度的比例（平面按行跨度整行上传，免得逐行拷贝）
  var FS_YUV = FS_HEAD + 'uniform sampler2D a,b,c;uniform vec2 s;uniform mat3 m;uniform vec3 o;' +
    'void main(){vec3 v=vec3(texture2D(a,vec2(t.x*s.x,t.y)).r,texture2D(b,vec2(t.x*s.y,t.y)).r,texture2D(c,vec2(t.x*s.y,t.y)).r);' +
    'gl_FragColor=vec4(clamp(m*(v-o),0.0,1.0),1.0);}';
  // YUV → RGB 的矩阵（按列排）和偏移。mat：FFmpeg 的色彩空间编号（1 = BT.709，5 / 6 = BT.601，9 = BT.2020，没标的按 BT.709）
  function yuvMatrix(mat, full) {
    var kr = 0.2126, kb = 0.0722;
    if (mat === 5 || mat === 6) { kr = 0.299; kb = 0.114; } else if (mat === 9 || mat === 10) { kr = 0.2627; kb = 0.0593; }
    var kg = 1 - kr - kb, ys = full ? 1 : 255 / 219, cs = full ? 1 : 255 / 224;
    var rv = 2 * (1 - kr), bu = 2 * (1 - kb), gu = 2 * kb * (1 - kb) / kg, gv = 2 * kr * (1 - kr) / kg;
    return {
      m: [ys, ys, ys, 0, -gu * cs, bu * cs, rv * cs, -gv * cs, 0],
      o: [full ? 0 : 16 / 255, 128 / 255, 128 / 255]
    };
  }
  // 在一块画布上建 WebGL 画法。建不了返回 null
  function makeGL(cv, opt) {
    var gl = null;
    try { gl = cv.getContext('webgl2', opt) || cv.getContext('webgl', opt); } catch (e) {}
    if (!gl) return null;
    function prog(fs) {
      var p = gl.createProgram();
      [[gl.VERTEX_SHADER, VS], [gl.FRAGMENT_SHADER, fs]].forEach(function (x) {
        var s = gl.createShader(x[0]);
        gl.shaderSource(s, x[1]);
        gl.compileShader(s);
        gl.attachShader(p, s);
      });
      gl.bindAttribLocation(p, 0, 'p');
      gl.linkProgram(p);
      if (!gl.getProgramParameter(p, gl.LINK_STATUS)) throw new Error('webgl link: ' + gl.getProgramInfoLog(p));
      return p;
    }
    var rgb, yuv;
    try { rgb = prog(FS_RGB); yuv = prog(FS_YUV); } catch (e) { return null; }
    var buf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
    var tex = [0, 1, 2].map(function () {
      var t = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, t);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
      return { t: t, w: 0, h: 0 };
    });
    gl.useProgram(yuv);
    gl.uniform1i(gl.getUniformLocation(yuv, 'a'), 0);
    gl.uniform1i(gl.getUniformLocation(yuv, 'b'), 1);
    gl.uniform1i(gl.getUniformLocation(yuv, 'c'), 2);
    var U = { s: gl.getUniformLocation(yuv, 's'), m: gl.getUniformLocation(yuv, 'm'), o: gl.getUniformLocation(yuv, 'o') };
    gl.useProgram(rgb);
    gl.uniform1i(gl.getUniformLocation(rgb, 'a'), 0);
    var gray = new Uint8Array([128]);
    // 一个平面传进纹理：尺寸没变就只更新内容
    function plane(i, w, h, data, linear) {
      var x = tex[i];
      gl.activeTexture(gl.TEXTURE0 + i);
      gl.bindTexture(gl.TEXTURE_2D, x.t);
      var f = linear ? gl.LINEAR : gl.NEAREST;
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, f);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, f);
      if (x.w === w && x.h === h) gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, w, h, gl.LUMINANCE, gl.UNSIGNED_BYTE, data);
      else { gl.texImage2D(gl.TEXTURE_2D, 0, gl.LUMINANCE, w, h, 0, gl.LUMINANCE, gl.UNSIGNED_BYTE, data); x.w = w; x.h = h; }
    }
    return {
      gl: gl,
      // 画一帧：VideoFrame，或者软件解码器给的平面 {w,h,sub,cw,ch,ly,lu,lv,full,mat,y,u,v}。返回画面尺寸
      draw: function (f) {
        var w, h;
        if (f.y) {
          w = f.w; h = f.h;
          if (cv.width !== w || cv.height !== h) { cv.width = w; cv.height = h; }
          gl.useProgram(yuv);
          plane(0, f.ly, h, new Uint8Array(f.y), false);
          if (f.u) {
            // 4:4:4 的色度和亮度一一对应，用最近点取样，一个像素一个像素地对上；4:2:0 / 4:2:2 的色度插值放大
            plane(1, f.lu, f.ch, new Uint8Array(f.u), f.sub !== 2);
            plane(2, f.lv, f.ch, new Uint8Array(f.v), f.sub !== 2);
          } else { plane(1, 1, 1, gray, false); plane(2, 1, 1, gray, false); }
          var k = yuvMatrix(f.mat, f.full);
          gl.uniform2f(U.s, w / f.ly, f.u ? f.cw / f.lu : 1);
          gl.uniformMatrix3fv(U.m, false, k.m);
          gl.uniform3fv(U.o, k.o);
        } else {
          w = f.displayWidth; h = f.displayHeight;
          if (cv.width !== w || cv.height !== h) { cv.width = w; cv.height = h; }
          gl.useProgram(rgb);
          gl.activeTexture(gl.TEXTURE0);
          gl.bindTexture(gl.TEXTURE_2D, tex[0].t);
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, f);
          tex[0].w = tex[0].h = -1;
        }
        gl.viewport(0, 0, w, h);
        gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
        return { w: w, h: h };
      },
      lose: function () { try { var x = gl.getExtension('WEBGL_lose_context'); if (x) x.loseContext(); } catch (e) {} }
    };
  }
  api.makeGL = makeGL; // 自测、排查用
  var glChecked = null;
  // 能不能用 WebGL（一般都能；显卡被拉黑、关了硬件加速的浏览器可能不行）
  function glOk() {
    if (glChecked === null) {
      var r = makeGL(document.createElement('canvas'), {});
      glChecked = !!r;
      if (r) r.lose();
    }
    return glChecked;
  }
  // WebAssembly 的 SIMD（软件解码器是带 SIMD 编的）：Chrome 91、Safari 16.4、Firefox 89 起都有
  var SIMD_TEST = [0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 123, 3, 2, 1, 0, 10, 10, 1, 8, 0, 65, 0, 253, 15, 253, 98, 11];
  var wasmChecked = null;
  function wasmOk() {
    if (wasmChecked === null) {
      wasmChecked = false;
      try { wasmChecked = typeof G.WebAssembly === 'object' && !!G.Worker && G.WebAssembly.validate(new Uint8Array(SIMD_TEST)); } catch (e) {}
    }
    return wasmChecked;
  }
  // 排查用：localStorage 的 sd_dec = 'wasm' 时外壳里的画面一律用软件解码器解
  function forceWasm() { try { return G.localStorage.getItem('sd_dec') === 'wasm'; } catch (e) { return false; } }
  api.wasmOk = function () { return wasmOk() && api.canTransform() && glOk(); };

  // 浏览器能不能用 WebCodecs 硬解普通 H.265（4:2:0）：能就请被控端把 H.265 装进外壳发来。结果缓存
  var probed = null;
  api.probe = function () {
    if (probed) return probed;
    probed = Promise.resolve(false);
    try {
      if (!G.VideoDecoder || !api.canTransform() || !glOk()) return probed;
      probed = G.VideoDecoder.isConfigSupported({ codec: CODEC, hardwareAcceleration: 'prefer-hardware', optimizeForLatency: true })
        .then(function (r) { return !!(r && r.supported); }, function () { return false; });
    } catch (e) {}
    return probed;
  };
  // 真彩（4:4:4）：拿两段 64×64 的小码流（红蓝相间的 1 像素竖条，H.265 RExt 4:4:4 和 H.264 High 4:4:4）用 WebCodecs 实际解一遍，
  // 再按显示时一样的路子（WebGL）画出来读回像素。只看“声称支持”不够：Mac 的 WKWebView 能解 H.265 4:4:4，却把输出转成 4:2:0，
  // 相邻两列被混成同一种紫色。WebCodecs 解不了的格式交给软件解码器（WebAssembly，见 wasm/sddec.c）。
  // 结果 { h265, h264, prefer }（两样都不行时为 null），缓存；api.c444via = { h265, h264 }：每种格式由谁解（'wc' / 'wasm' / ''）
  var P444 = {
    h265: { codec: 'hev1.4.10.L153.B0', b64: 'AAAAAUABDAH//wQIAAADAJ4oAAADAAAeugJAAAAAAUIBAQQIAAADAJ4oAAADAAAekAQQILLdSSZXgLQEAAADAAQAAAMAZCAAAAABRAHBcoYMAiQAAAEoAa8FeI5EmMQlaXpt/gf/N0DioevO/5O7Gk65ow/gu3ukgX3uRHHnsKtX43Om2otNdfpEFdv/zf8PdefLM6Tftb8fUYHvgf6Y4PLuxWiUFOPhDMG1l+D7z12LEuvp/R/yESKtJfZ4Dv7PIV3BIxVAyl27wdL6M6IeAgTXQQWbevHo8nNKnU0ds9Qkptb0g/tkARYoKKSCx81Ms+b8ZoHqw1RZpp70ZbuKW/EPffvrod9j+7qjkfzS0pN22O1bHCvhE7NURDVOWL/GV7fd+bUMadUJkWyayOmn/OfPrILNQ63cYj5JLXdJXLJe6cA2U011Jnd0HJtmrc18sYKsuU2x4nf0Kb2nsMxFuPmp3USRWxPWuUrtBkFiNswiZwVRkxH8tGSQ9/jcfFciNXl+XQRjVVdX2J/wNiVX4gQ/bJ8SXP75QFi90Ix68wWFJaGrsJP8viNUGkjIVTkuR/u5qgrwHIovFSQ/' },
    h264: { codec: 'avc1.F40033', b64: 'AAAAAWf0AAqRmyiE2AiAAAADAIAAABkHiRLLAAAAAWjr4EsRIRAAAAFliIQANf9/tCVET//+d3LCv3F9bxFBLVwYWI1mXknf/5lF22or/pitLPTPJbB71BxV9oK3kin/8ycpM6Jf0wrukVm02BjWMKf1VA9WBmO7lmgAw9Dh5nb9qjj0T4Rx6G7tQLThIZFaXbPc2rAYEHXNHpmdMDmNj+vWZVvMCjXsN8TWThFQs601olRBKx7FSJ6WPAqokiyUpSKW5G0BnCZNp2isqRy8hUcyTLtCQ2NXBJz1mLYMk3UwW9nwOwplfoeeB3ZkaWBqS7IxA3+1FlYbi/YwEN4zmi93caKocW1qZV2TVJfsYP0=' }
  };
  var probeGL = null;
  function test444(t) {
    return new Promise(function (resolve) {
      var done = false, dec = null, timer = setTimeout(function () { finish(false, 'timeout'); }, 3000);
      function finish(v, why) {
        if (done) return;
        done = true;
        clearTimeout(timer);
        try { if (dec && dec.state !== 'closed') dec.close(); } catch (e) {}
        resolve({ ok: v, why: why || '' });
      }
      try {
        dec = new G.VideoDecoder({
          output: function (f) {
            var ok = false, why = '';
            try {
              if (!probeGL) probeGL = makeGL(document.createElement('canvas'), { preserveDrawingBuffer: true, antialias: false });
              var sz = probeGL.draw(f), gl = probeGL.gl, p = new Uint8Array(8);
              // 读第 10 行（WebGL 的行从下往上数）第 8、9 列：第 8 列红、第 9 列蓝；4:2:0 会把两列混成 R≈B 的紫色
              gl.readPixels(8, sz.h - 1 - 10, 2, 1, gl.RGBA, gl.UNSIGNED_BYTE, p);
              ok = p[0] - p[2] > 120 && p[6] - p[4] > 120;
              why = f.format + ' ' + [p[0], p[1], p[2], p[4], p[5], p[6]].join(',');
            } catch (e) { why = 'read: ' + e; }
            f.close();
            finish(ok, why);
          },
          error: function (e) { finish(false, 'error: ' + ((e && e.message) || e)); }
        });
        dec.configure({ codec: t.codec, hardwareAcceleration: 'no-preference', optimizeForLatency: true, codedWidth: 64, codedHeight: 64 });
        var bin = G.atob(t.b64), data = new Uint8Array(bin.length), i;
        for (i = 0; i < bin.length; i++) data[i] = bin.charCodeAt(i);
        dec.decode(new G.EncodedVideoChunk({ type: 'key', timestamp: 0, data: data }));
        dec.flush().catch(function () {});
      } catch (e) { finish(false, 'exc: ' + e); }
    });
  }
  var probed444 = null;
  api.probe444 = function () {
    if (probed444) return probed444;
    probed444 = Promise.resolve(null);
    try {
      // 没有编码帧变换（拿不到外壳里的帧）或者画不了：哪条路都走不通，c444detail 留空表示“缺接口”
      if (!api.canTransform() || !glOk()) return probed444;
      var none = { ok: false, why: '没有 WebCodecs' };
      var wc = G.VideoDecoder ? Promise.all([test444(P444.h265), test444(P444.h264)]) : Promise.resolve([none, none]);
      probed444 = wc.then(function (r) {
        var soft = wasmOk(), f = soft && forceWasm();
        var via = { h265: r[0].ok && !f ? 'wc' : soft ? 'wasm' : '', h264: r[1].ok && !f ? 'wc' : soft ? 'wasm' : '' };
        api.c444detail = { h265: r[0].ok, h264: r[1].ok, why265: r[0].why, why264: r[1].why, wasm: soft };
        api.c444via = via;
        try { if (probeGL) probeGL.lose(); } catch (e) {}
        probeGL = null;
        if (!via.h265 && !via.h264) return null;
        var out = { h265: !!via.h265, h264: !!via.h264 };
        // 浏览器自己能解 H.264 4:4:4、H.265 4:4:4 只能软件解：请被控端优先编 H.264（浏览器原生的解码器比 WebAssembly 快得多）
        if (via.h264 === 'wc' && via.h265 === 'wasm') out.prefer = 'h264';
        return out;
      }, function () { return null; });
    } catch (e) {}
    return probed444;
  };
  // 没有标准的编码帧变换、只有老接口时，建连接时就要声明（之后每个接收端都得接上变换，声音也一样）
  api.legacy = function () { return !G.RTCRtpScriptTransform && !!(G.RTCRtpReceiver && G.RTCRtpReceiver.prototype.createEncodedStreams); };
  // 老接口下的声音接收端：原样放行
  api.passthrough = function (receiver) {
    try { var s = receiver.createEncodedStreams(); s.readable.pipeTo(s.writable).catch(function () {}); } catch (e) {}
  };

  // 在视频接收端上接编码帧变换：认出外壳的帧交给 feed，别的原样放行。返回用到的 worker（老接口没有）
  function hook(receiver, feed) {
    if (G.RTCRtpScriptTransform) {
      var worker = new G.Worker('h265wc-worker.js');
      worker.onmessage = function (e) { var d = e.data; feed({ key: d.key, h264: d.h264, c444: d.c444, seq: d.seq, au: new Uint8Array(d.au) }); };
      receiver.transform = new G.RTCRtpScriptTransform(worker, {});
      return worker;
    }
    var s = receiver.createEncodedStreams();
    s.readable.pipeThrough(new G.TransformStream({
      transform: function (frame, ctl) {
        var r = unwrap(new Uint8Array(frame.data));
        if (r) feed(r); else ctl.enqueue(frame);
      }
    })).pipeTo(s.writable).catch(function () {});
    return null;
  }
  // 有没有编码帧变换（原生解码只要这个，不要 WebCodecs）
  api.canTransform = function () {
    return !!(G.RTCRtpReceiver && (G.RTCRtpScriptTransform || G.RTCRtpReceiver.prototype.createEncodedStreams));
  };

  // 接到视频接收端上。o：{ video, send(消息), log(事件, 数据), fail(原因), ndec }
  // o.ndec（{port, token}，客户端注入）：改由本机程序解码、显示（见 native/src/ndec/），这里只负责转交
  // 否则页面自己解、自己画：每种格式按能力挑解码器（WebCodecs 或软件解码器），画面一律用 WebGL 画（见 makeView）
  api.attach = function (receiver, o) {
    if (o.ndec) return attachNative(receiver, o);
    var st = { active: false, decoded: 0, drawn: 0, w: 0, h: 0, gaps: 0, errors: 0, dropped: 0, keys: 0, codec: 'H265', c444: false, dec: '', decMs: 0, held: 0 };
    var dec = null, view = null, worker = null, closed = false;
    var lastSeq = null, needKey = true, lastKeyReq = 0, errAt = [], lastOut = 0, lastIn = 0, stallTimer = 0, cfgKey = '';
    var activeAt = 0, recoverAt = 0, recovers = [];

    function reqKey() {
      var now = Date.now();
      if (now - lastKeyReq < 400) return;
      lastKeyReq = now;
      o.send({ t: 'kf' });
    }
    function fail(why) {
      if (closed) return;
      o.log('wc.fail', { why: why, decoded: st.decoded, errors: st.errors, gaps: st.gaps, dec: st.dec, held: st.held });
      close();
      o.fail(why);
    }
    function onFrame(f) {
      if (closed) { release(f); return; }
      lastOut = Date.now();
      st.decoded++;
      // 软件解码器手里一直压着帧没吐出来（每压一帧，画面就晚一帧）：记一次，诊断里看得到
      if (st.decoded === 120 && st.held > 0) o.log('wc.softlag', { held: st.held, codec: st.codec, c444: st.c444 });
      // 软件解码每帧的耗时（只算增量帧：关键帧和刚加载完的头几帧慢得多，会把平均值带偏）
      if (f.ms != null && !f.key) st.decMs = st.decMs ? st.decMs * 0.9 + f.ms * 0.1 : f.ms;
      view.put(f);
    }
    // keep：解码器还能接着用（软件解码器某一帧解坏了），等关键帧就行；否则（WebCodecs 出错后自己就关了）扔掉重建
    function onError(msg, keep) {
      if (closed) return;
      st.errors++;
      o.log('wc.error', { msg: msg, decoded: st.decoded, dec: st.dec });
      if (!keep) {
        try { if (dec) dec.close(); } catch (e) {}
        dec = null;
        cfgKey = '';
      }
      needKey = true;
      reqKey();
      // 10 秒里坏了 3 次：这台机器 / 驱动解不好，退回普通画面
      var now = Date.now();
      errAt.push(now);
      errAt = errAt.filter(function (t) { return now - t < 10000; });
      if (errAt.length >= 3) fail('decode-error');
    }
    // 第一次认出外壳：画面改由自己画，声音照旧由 <video> 放
    function activate() {
      st.active = true;
      view = makeView(o, st, function (why) {
        // 画布丢了又恢复：纹理都没了，要一个关键帧尽快把画面补上；恢复不了 / 占位画面没起来：退回普通画面
        if (why === 'restored') { o.log('wc.gl-restored', {}); needKey = true; lastKeyReq = 0; reqKey(); return; }
        fail(why);
      });
      if (!view) return fail('webgl');
      o.log('wc.active', {});
      // 一直有数据进来、却超过 5 秒解不出一帧：先扔掉这个解码器、换个新的再要关键帧（显卡解码器卡死时，
      // 比如 Edge 内核在窗口缩放时显卡进程卡住、被它自己重启，旧的解码器不会再出帧，新建的能接着解）。
      // 一分钟里换过两次还是不行，才退回普通画面
      stallTimer = setInterval(function () {
        var now = Date.now();
        if (!(lastIn && now - lastIn < 2000 && now - Math.max(lastOut, activeAt, recoverAt) > 5000)) return;
        recovers = recovers.filter(function (t) { return now - t < 60000; });
        if (recovers.length >= 2) return fail('stall');
        recovers.push(now);
        recoverAt = now;
        o.log('wc.recover', { decoded: st.decoded, n: recovers.length, dec: st.dec });
        try { if (dec) dec.close(); } catch (e) {}
        dec = null;
        cfgKey = '';
        needKey = true;
        lastKeyReq = 0;
        reqKey();
      }, 1000);
    }
    // 这一帧交给谁解：4:4:4 按检测结果（WebCodecs 保不住色度的交给软件解码器），普通 H.265 浏览器解不了时也用软件解码器
    function kindOf(r) {
      if (!G.VideoDecoder || forceWasm()) return 'wasm';
      if (r.c444) return (api.c444via && api.c444via[r.h264 ? 'h264' : 'h265']) === 'wasm' ? 'wasm' : 'wc';
      return 'wc';
    }
    function feed(r) {
      if (closed) return;
      if (!st.active) { activeAt = Date.now(); activate(); if (closed) return; }
      lastIn = Date.now();
      if (lastSeq !== null && r.seq !== ((lastSeq + 1) & 0xffff)) { st.gaps++; needKey = true; }
      lastSeq = r.seq;
      if (needKey && !r.key) { st.dropped++; reqKey(); return; }
      if (r.key) {
        st.keys++;
        // 宽高变了（换屏、开关虚拟屏）、编码格式变了（真彩会话里显卡直编退回普通编码器）、该换解码器了，就重新建
        var kind = kindOf(r), codec = codecOf(r), sz = r.h264 ? spsSize264(r.au) : spsSize(r.au);
        var key = kind + ' ' + codec + ' ' + (sz ? sz.w + 'x' + sz.h : '?');
        if (dec && key !== cfgKey) { try { dec.close(); } catch (e) {} dec = null; }
        if (!dec) {
          try {
            dec = kind === 'wasm' ? wasmDecoder(onFrame, onError, function (n) { st.held = n; }) : wcDecoder(onFrame, onError);
            // H.265 只有硬解；H.264 4:4:4 显卡解不了，交给浏览器自己挑（实际是软解，保留全部色度）
            var cfg = { codec: codec, hardwareAcceleration: r.h264 || r.c444 ? 'no-preference' : 'prefer-hardware', optimizeForLatency: true };
            if (sz) { cfg.codedWidth = sz.w; cfg.codedHeight = sz.h; }
            dec.configure(cfg);
          } catch (e) {
            dec = null;
            return onError('create: ' + ((e && e.message) || e), false);
          }
          if (key !== cfgKey) o.log('wc.config', { w: sz ? sz.w : 0, h: sz ? sz.h : 0, codec: codec, dec: kind });
          cfgKey = key;
          st.codec = r.h264 ? 'H264' : 'H265';
          st.c444 = !!r.c444;
          st.dec = kind;
        }
        needKey = false;
      } else if (!dec) { needKey = true; reqKey(); return; }
      // 解不过来（解码队列积压）：清掉，等关键帧重新开始。软件解码器放宽一些：它慢的时候页面会请被控端降帧率（见 app.js 的 softFps），
      // 关键帧又大又慢，动不动就要关键帧只会更跟不上
      if (dec.backlog() > (st.dec === 'wasm' ? 15 : 6)) { dec.reset(); needKey = true; st.dropped++; reqKey(); return; }
      try {
        dec.decode(r);
      } catch (e) {
        st.errors++;
        needKey = true;
        reqKey();
      }
    }

    worker = hook(receiver, feed);

    function close() {
      if (closed) return;
      closed = true;
      clearInterval(stallTimer);
      try { if (dec) dec.close(); } catch (e) {}
      try { if (view) view.close(); } catch (e) {}
      try { if (worker) worker.terminate(); } catch (e) {}
    }
    return {
      get active() { return st.active; },
      stats: function () { return st; },
      // 画面所在的画布（缩略图等要从这里取，<video> 里只有一块黑的占位画面）
      source: function () { return view && view.canvas; },
      // 声音轨后到（另一个 ontrack）：并进当前画面所在的流
      adopt: function (stream) {
        var v = o.video, cur = v.srcObject;
        if (!cur || !stream) return;
        stream.getAudioTracks().forEach(function (t) { if (cur.getTrackById(t.id) === null) cur.addTrack(t); });
      },
      close: close
    };
  };

  // 用完一帧：VideoFrame 要关掉（占着显存 / 解码器的缓冲），软件解码器的平面缓冲还回 worker 接着用
  function release(f) {
    try { if (f.y) { if (f.recycle) f.recycle(); } else f.close(); } catch (e) {}
  }

  // WebCodecs 解码器
  function wcDecoder(out, err) {
    var d, cfg = null, ts = 0, alive = true;
    d = new G.VideoDecoder({
      output: function (f) { if (alive) out(f); else f.close(); },
      // 出错后解码器自己就关了：告诉上面扔掉重建
      error: function (e) { if (!alive) return; alive = false; err(String((e && e.message) || e), false); }
    });
    return {
      configure: function (c) { cfg = c; d.configure(c); },
      decode: function (r) {
        // reset 之后要在关键帧上重新配置
        if (d.state !== 'configured') { if (!r.key || !cfg) throw new Error('unconfigured'); d.configure(cfg); }
        ts += 16667;
        d.decode(new G.EncodedVideoChunk({ type: r.key ? 'key' : 'delta', timestamp: ts, data: r.au }));
      },
      backlog: function () { return d.decodeQueueSize; },
      reset: function () { try { d.reset(); } catch (e) {} },
      close: function () { alive = false; try { if (d.state !== 'closed') d.close(); } catch (e) {} }
    };
  }

  // 软件解码器：FFmpeg 编成的 WebAssembly，在 worker 里解（web/sddec-worker.js、wasm/sddec.c）。
  // 解出 YUV 平面交回来由 WebGL 画。加载失败、worker 出错算彻底失败；某一帧解坏了只要等关键帧
  // held(n)：从上一个关键帧算起，送进去却没有换回画面的帧数（解码器压着的帧数，正常是 0）
  function wasmDecoder(out, err, held) {
    var w = new G.Worker('sddec-worker.js'), ready = false, alive = true, inflight = 0, waiting = [], keys = [], hold = 0;
    var timer = setTimeout(function () { if (!ready && alive) { alive = false; err('wasm: 加载超时', false); } }, 15000);
    function die(why) { if (!alive) return; alive = false; err(why, false); }
    w.onmessage = function (e) {
      var m = e.data;
      if (!alive) return;
      if (m.t === 'ready') { ready = true; clearTimeout(timer); waiting.forEach(post); waiting = []; return; }
      if (m.t === 'fail') return die('wasm: ' + m.why);
      inflight = Math.max(0, inflight - 1);
      // 回复和送进去的顺序一一对应
      if (keys.shift()) hold = 0;
      if (m.t === 'none') { hold++; if (held) held(hold); }
      else if (m.t === 'frame' && hold === 0 && held) held(0);
      if (m.t === 'frame') {
        m.recycle = function () {
          var b = m.u ? [m.y, m.u, m.v] : [m.y];
          try { w.postMessage({ t: 'recycle', bufs: b }, b); } catch (x) {}
          m.recycle = null;
        };
        out(m);
      } else if (m.t === 'err') err('wasm: ' + m.code, true);
    };
    w.onerror = function (e) { if (e && e.preventDefault) e.preventDefault(); die('wasm worker: ' + ((e && e.message) || '出错')); };
    function post(r) {
      inflight++;
      keys.push(!!r.key);
      // 外壳里取出来的帧可能是整帧数据的一段：拷成独立的一块再转交
      var a = r.au.byteOffset === 0 && r.au.byteLength === r.au.buffer.byteLength ? r.au : r.au.slice();
      w.postMessage({ t: 'au', hevc: !r.h264, key: !!r.key, data: a.buffer }, [a.buffer]);
    }
    return {
      configure: function () {},
      decode: function (r) {
        if (!alive) throw new Error('closed');
        if (ready) post(r);
        else if (waiting.length < 30) waiting.push(r);
      },
      backlog: function () { return inflight + waiting.length; },
      // 没法清 worker 里排着的：只是不再往里送，等关键帧
      reset: function () { waiting = []; },
      close: function () { alive = false; clearTimeout(timer); try { w.terminate(); } catch (e) {} }
    };
  }

  // 画面显示：一块 WebGL 画布垫在 <video> 下面，和它占同一个格子、同样的大小和缩放平移（每一帧照着 <video> 的内联样式同步）；
  // <video> 改成全透明但照常占位、照常放声音、照常接键鼠，它的画面换成一张和解码分辨率一样大的空白画布
  // （远控舞台里按 videoWidth / videoHeight、元素位置做的坐标换算都不用改）
  var GL_CSS = 'html.sd-gl #stage>#screen,html.sd-gl #stage>canvas.sd-gl{grid-area:1/1}html.sd-gl #screen{opacity:0!important}' +
    '#stage>canvas.sd-gl{width:100%;height:100%;min-width:0;min-height:0;object-fit:contain;pointer-events:none;background:#000}' +
    '#stage.scale-1>canvas.sd-gl{max-width:100%;max-height:100%}';
  // tell(why)：'restored' 画布丢失后恢复了（要补一个关键帧）；其余是没法接着画的原因
  function makeView(o, st, tell) {
    var cv = document.createElement('canvas');
    cv.className = 'sd-gl';
    cv.width = 16; cv.height = 16;
    // preserveDrawingBuffer：缩略图要从这块画布读
    var GLOPT = { alpha: false, antialias: false, depth: false, stencil: false, preserveDrawingBuffer: true, desynchronized: true, powerPreference: 'high-performance' };
    var r = makeGL(cv, GLOPT);
    if (!r) return null;
    var v = o.video, styleEl = document.createElement('style'), stand = null, standStream = null, standTrack = null, raf = 0, closed = false, sw = 0, sh = 0;
    var lost = false, lostTimer = 0, standTimer = 0, standBad = false;
    // 显卡驱动重启、显卡进程崩了、手机切到后台太久：画布的内容和纹理都没了。等它恢复（3 秒），恢复后重建着色器和纹理
    function onLost(e) {
      if (closed) return;
      e.preventDefault();
      lost = true;
      o.log('wc.gl-lost', { decoded: st.decoded });
      clearTimeout(lostTimer);
      lostTimer = setTimeout(function () { if (lost && !closed) tell('webgl-lost'); }, 3000);
    }
    function onRestored() {
      if (closed) return;
      clearTimeout(lostTimer);
      r = makeGL(cv, GLOPT);
      if (!r) return tell('webgl-lost');
      lost = false;
      tell('restored');
    }
    cv.addEventListener('webglcontextlost', onLost, false);
    cv.addEventListener('webglcontextrestored', onRestored, false);
    styleEl.textContent = GL_CSS;
    document.head.appendChild(styleEl);
    v.parentNode.insertBefore(cv, v);
    document.documentElement.classList.add('sd-gl');
    // 占位画面：尺寸跟着解码分辨率
    function standIn(w, h) {
      if (w === sw && h === sh) return;
      sw = w; sh = h;
      if (!stand) {
        stand = document.createElement('canvas');
        stand.width = w; stand.height = h;
        // 手动出帧（内容变了才出一帧）；出帧的接口有的浏览器在轨上、有的在流上，都没有就改成自动出帧
        standStream = stand.captureStream(0);
        standTrack = standStream.getVideoTracks()[0];
        if (!standTrack.requestFrame && !standStream.requestFrame) {
          try { standTrack.stop(); } catch (e) {}
          standStream = stand.captureStream();
          standTrack = standStream.getVideoTracks()[0];
        }
        var old = v.srcObject;
        v.srcObject = new G.MediaStream([standTrack].concat(old ? old.getAudioTracks() : []));
        v.play().catch(function () {});
      } else { stand.width = w; stand.height = h; }
      var c = stand.getContext('2d');
      c.fillStyle = '#000';
      c.fillRect(0, 0, w, h);
      kick();
      setTimeout(kick, 100);
      // 核对占位画面真的进了 <video>：远控舞台的坐标换算全靠它的 videoWidth / videoHeight。
      // 1.5 秒还没对上就再出一帧，3 秒仍是 0：这个浏览器的画布流用不了，退回普通画面；尺寸不对只记下来
      clearTimeout(standTimer);
      var tries = 0;
      (function check() {
        standTimer = setTimeout(function () {
          if (closed || document.hidden) return;
          if (v.videoWidth === sw && v.videoHeight === sh) return;
          kick();
          if (++tries < 2) return check();
          o.log('wc.standin', { want: sw + 'x' + sh, got: v.videoWidth + 'x' + v.videoHeight });
          if (!v.videoWidth) tell('standin');
        }, 1500);
      })();
    }
    function kick() {
      try {
        if (!standTrack || closed) return;
        if (standTrack.requestFrame) standTrack.requestFrame();
        else if (standStream.requestFrame) standStream.requestFrame();
        else { var c = stand.getContext('2d'); c.fillStyle = '#000'; c.fillRect(0, 0, 1, 1); }
      } catch (e) {}
    }
    // 跟着 <video> 的内联样式走：1:1 显示时设的宽高、手机上缩放平移的 transform
    var PROPS = ['width', 'height', 'transform', 'transformOrigin', 'transition'];
    function sync() {
      if (closed) return;
      raf = G.requestAnimationFrame(sync);
      for (var i = 0; i < PROPS.length; i++) if (cv.style[PROPS[i]] !== v.style[PROPS[i]]) cv.style[PROPS[i]] = v.style[PROPS[i]];
    }
    sync();
    return {
      canvas: cv,
      // 解出一帧就画（不等下一次刷新，少一点延迟）；页面在后台时不画，只留最新的一帧
      put: function (f) {
        if (closed || lost) { release(f); return; }
        if (document.hidden) { if (this.pending) release(this.pending); this.pending = f; return; }
        if (this.pending) { release(this.pending); this.pending = null; }
        try {
          var sz = r.draw(f);
          st.w = sz.w; st.h = sz.h;
          st.drawn++;
          standIn(sz.w, sz.h);
        } catch (e) {
          st.errors++;
          // 占位画面建不起来（没有画布流）：坐标对不上，没法用
          if (!stand && !standBad) { standBad = true; o.log('wc.standin', { err: String((e && e.message) || e) }); setTimeout(function () { tell('standin'); }, 0); }
        }
        release(f);
      },
      pending: null,
      close: function () {
        closed = true;
        G.cancelAnimationFrame(raf);
        clearTimeout(lostTimer);
        clearTimeout(standTimer);
        cv.removeEventListener('webglcontextlost', onLost, false);
        cv.removeEventListener('webglcontextrestored', onRestored, false);
        if (this.pending) release(this.pending);
        this.pending = null;
        try { if (standTrack) standTrack.stop(); } catch (e) {}
        try { cv.remove(); styleEl.remove(); } catch (e) {}
        document.documentElement.classList.remove('sd-gl');
        r.lose();
      }
    };
  }
  // ---------------- 原生解码（Windows 客户端） ----------------
  // 拆壳后的 H.265 帧经本机 WebSocket 交给客户端程序，它用显卡硬解，把画面画在窗口上、页面的下面。
  // 页面这边：画面区域（html、body、#v-remote、#stage）背景改透明，<video> 设成全透明但照常占位、照常放声音，
  // 它的画面换成一张和解码分辨率一样大的空白画布：远控舞台里按 videoWidth / videoHeight、元素位置做的坐标换算都不用改。
  // 画面元素的位置每一帧都看一下，变了就告诉客户端（窗口缩放、全屏、手机式缩放平移都靠这个对齐）
  var NDEC_CSS = 'html.sd-ndec,html.sd-ndec body,html.sd-ndec #v-remote,html.sd-ndec #stage{background:transparent!important}' +
    'html.sd-ndec #screen{opacity:0!important}';
  function attachNative(receiver, o) {
    var st = { active: false, native: true, decoded: 0, w: 0, h: 0, gaps: 0, errors: 0, dropped: 0, keys: 0, decMs: 0, dec: '', hw: null, codec: 'H265', c444: false };
    var ws = null, worker = null, closed = false, ready = false, shown = false;
    var lastSeq = null, needKey = true, lastKeyReq = 0, lastIn = 0, lastDec = 0, startAt = Date.now(), activeAt = 0;
    var canvas = null, track = null, styleEl = null, raf = 0, lastRect = '', timer = 0;

    function reqKey() {
      var now = Date.now();
      if (now - lastKeyReq < 400) return;
      lastKeyReq = now;
      o.send({ t: 'kf' });
    }
    function fail(why) {
      if (closed) return;
      o.log('nd.fail', { why: why, decoded: st.decoded, errors: st.errors, gaps: st.gaps, dec: st.dec });
      close();
      o.fail(why);
    }
    function wsSend(m) {
      try { if (ws && ws.readyState === 1) ws.send(m); } catch (e) {}
    }
    function paint() {
      var c = canvas.getContext('2d');
      c.fillStyle = '#000';
      c.fillRect(0, 0, canvas.width, canvas.height);
      try { if (track && track.requestFrame) track.requestFrame(); } catch (e) {}
    }
    // 客户端解出了第一帧（或分辨率变了）：页面让出画面区域
    function show(w, h) {
      st.w = w; st.h = h;
      if (!canvas) {
        canvas = document.createElement('canvas');
        canvas.width = w; canvas.height = h;
        track = canvas.captureStream(0).getVideoTracks()[0];
        var v = o.video, old = v.srcObject;
        v.srcObject = new G.MediaStream([track].concat(old ? old.getAudioTracks() : []));
        v.play().catch(function () {});
        paint();
        setTimeout(paint, 100);
        styleEl = document.createElement('style');
        styleEl.textContent = NDEC_CSS;
        document.head.appendChild(styleEl);
        shown = true;
        document.documentElement.classList.add('sd-ndec');
        o.log('nd.show', { w: w, h: h, dec: st.dec });
      } else {
        canvas.width = w; canvas.height = h;
        paint();
      }
    }
    // 每一帧看一下画面元素的位置（物理像素），变了才发
    function tick() {
      if (closed) return;
      raf = G.requestAnimationFrame(tick);
      var v = o.video, r = v.getBoundingClientRect(), d = G.devicePixelRatio || 1;
      var vis = !document.hidden && r.width > 0 && r.height > 0 && v.getClientRects().length > 0;
      var x = Math.round(r.left * d), y = Math.round(r.top * d), w = Math.round(r.width * d), h = Math.round(r.height * d);
      var key = vis ? x + ',' + y + ',' + w + ',' + h : '-';
      if (key === lastRect) return;
      lastRect = key;
      wsSend(JSON.stringify(vis ? { t: 'rect', x: x, y: y, w: w, h: h, d: d } : { t: 'rect', x: 0, y: 0, w: 0, h: 0, d: d }));
    }

    try {
      ws = new G.WebSocket('ws://127.0.0.1:' + o.ndec.port + '/');
    } catch (e) {
      // 连本机服务都建不起来：当作外壳模式失败，退回 H.264
      setTimeout(function () { fail('ndec-ws'); }, 0);
      return { get active() { return false; }, stats: function () { return st; }, adopt: function () {}, close: function () {} };
    }
    ws.binaryType = 'arraybuffer';
    ws.onopen = function () { ws.send(JSON.stringify({ t: 'hello', token: o.ndec.token })); };
    ws.onmessage = function (e) {
      if (typeof e.data !== 'string') return;
      var m;
      try { m = JSON.parse(e.data); } catch (x) { return; }
      if (m.t === 'hello') {
        ready = true;
        o.log('nd.open', {});
        lastRect = '';
        tick();
        reqKey();
      } else if (m.t === 'ready') {
        st.dec = m.dec || '';
        st.hw = typeof m.hw === 'boolean' ? m.hw : null;
        o.log('nd.ready', { dec: m.dec, hw: m.hw });
      } else if (m.t === 'size') {
        show(m.w, m.h);
      } else if (m.t === 'kf') {
        reqKey();
      } else if (m.t === 'stats') {
        if (m.decoded > st.decoded) lastDec = Date.now();
        st.decoded = m.decoded; st.errors = m.errors; st.decMs = m.decMs;
      } else if (m.t === 'fail') {
        fail('native: ' + m.why);
      }
    };
    ws.onclose = function () { if (!closed) fail(ready ? 'ndec-closed' : 'ndec-connect'); };

    function feed(r) {
      if (closed) return;
      lastIn = Date.now();
      if (!st.active) { st.active = true; activeAt = lastIn; }
      if (lastSeq !== null && r.seq !== ((lastSeq + 1) & 0xffff)) { st.gaps++; needKey = true; }
      lastSeq = r.seq;
      // 本机服务还没接上：等接上后从关键帧开始
      if (!ready) { needKey = true; return; }
      if (needKey && !r.key) { st.dropped++; reqKey(); return; }
      // 客户端处理不过来（积压）：丢掉，从下一个关键帧重新开始
      if (ws.bufferedAmount > 8000000) { needKey = true; st.dropped++; reqKey(); return; }
      if (r.key) { st.keys++; needKey = false; st.codec = r.h264 ? 'H264' : 'H265'; st.c444 = !!r.c444; }
      var b = new Uint8Array(3 + r.au.length);
      // bit1：这一帧是 H.264（真彩会话里可能是 H.264 4:4:4，见 native/src/ndec/mod.rs）
      b[0] = (r.key ? 1 : 0) | (r.h264 ? 2 : 0); b[1] = (r.seq >> 8) & 255; b[2] = r.seq & 255;
      b.set(r.au, 3);
      wsSend(b.buffer);
    }
    worker = hook(receiver, feed);
    o.log('nd.attach', {});

    timer = setInterval(function () {
      var now = Date.now();
      // 5 秒还没接上本机服务
      if (!ready && now - startAt > 5000) return fail('ndec-connect');
      // 一直有数据进来、却超过 6 秒没解出新的一帧
      if (activeAt && lastIn && now - lastIn < 2000 && now - Math.max(lastDec, activeAt) > 6000) fail('stall');
    }, 1000);

    function close() {
      if (closed) return;
      closed = true;
      clearInterval(timer);
      try { G.cancelAnimationFrame(raf); } catch (e) {}
      try { if (ws) { wsSend(JSON.stringify({ t: 'bye' })); ws.close(); } } catch (e) {}
      try { if (worker) worker.terminate(); } catch (e) {}
      try { if (track) track.stop(); } catch (e) {}
      if (shown) document.documentElement.classList.remove('sd-ndec');
      try { if (styleEl) styleEl.remove(); } catch (e) {}
    }
    return {
      get active() { return st.active; },
      stats: function () { return st; },
      adopt: function (stream) {
        var v = o.video, cur = v.srcObject;
        if (!stream) return;
        if (!cur) { v.srcObject = stream; return; }
        stream.getAudioTracks().forEach(function (t) { if (cur.getTrackById(t.id) === null) cur.addTrack(t); });
      },
      close: close
    };
  }
})(typeof self !== 'undefined' ? self : this);
