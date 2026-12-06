// H.265 装在“H.264 外壳”里收，交给 WebCodecs 硬解（window.SDWC）。
// 给 Windows 上的 Edge 内核用（客户端窗口 WebView2、Edge 浏览器）：微软在 Edge 里关掉了 WebRTC 的 H.265，强开会让渲染进程崩溃；
// 但 WebCodecs 走的是另一条解码路径，能用显卡解 H.265。
// 被控端照常按 H.264 协商视频轨（NACK、前向纠错、拥塞控制都照旧），每帧 H.265 包成一帧“H.264”发来，格式见 native/src/video/hevcwrap.rs。
// 这里在“编码帧变换”里认出外壳，取出 H.265 解码，画面经轨道生成器接回原来的 <video>（远控舞台的 DOM、坐标换算都不用改）；
// 认不出外壳的帧（老版本被控端、被控端不能编 H.265）原样放行，走浏览器自己的 H.264 解码。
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

  // 浏览器能不能走这条路：WebCodecs 能硬解 H.265，有轨道生成器，有编码帧变换。结果缓存
  var probed = null;
  api.probe = function () {
    if (probed) return probed;
    probed = Promise.resolve(false);
    try {
      if (!G.VideoDecoder || !G.MediaStreamTrackGenerator || !G.RTCRtpReceiver) return probed;
      if (!G.RTCRtpScriptTransform && !G.RTCRtpReceiver.prototype.createEncodedStreams) return probed;
      probed = G.VideoDecoder.isConfigSupported({ codec: CODEC, hardwareAcceleration: 'prefer-hardware', optimizeForLatency: true })
        .then(function (r) { return !!(r && r.supported); }, function () { return false; });
    } catch (e) {}
    return probed;
  };
  // 真彩（4:4:4）：拿两段 64×64 的小码流（红蓝相间的 1 像素竖条，H.265 RExt 4:4:4 和 H.264 High 4:4:4）实际解一遍、读回像素。
  // 只看“声称支持”不够：Mac 客户端（WKWebView）能解 H.265 4:4:4，却把输出转成 4:2:0，相邻两列被混成同一种紫色。
  // 结果 { h265, h264 }（两样都不行时为 null），缓存
  var P444 = {
    h265: { codec: 'hev1.4.10.L153.B0', b64: 'AAAAAUABDAH//wQIAAADAJ4oAAADAAAeugJAAAAAAUIBAQQIAAADAJ4oAAADAAAekAQQILLdSSZXgLQEAAADAAQAAAMAZCAAAAABRAHBcoYMAiQAAAEoAa8FeI5EmMQlaXpt/gf/N0DioevO/5O7Gk65ow/gu3ukgX3uRHHnsKtX43Om2otNdfpEFdv/zf8PdefLM6Tftb8fUYHvgf6Y4PLuxWiUFOPhDMG1l+D7z12LEuvp/R/yESKtJfZ4Dv7PIV3BIxVAyl27wdL6M6IeAgTXQQWbevHo8nNKnU0ds9Qkptb0g/tkARYoKKSCx81Ms+b8ZoHqw1RZpp70ZbuKW/EPffvrod9j+7qjkfzS0pN22O1bHCvhE7NURDVOWL/GV7fd+bUMadUJkWyayOmn/OfPrILNQ63cYj5JLXdJXLJe6cA2U011Jnd0HJtmrc18sYKsuU2x4nf0Kb2nsMxFuPmp3USRWxPWuUrtBkFiNswiZwVRkxH8tGSQ9/jcfFciNXl+XQRjVVdX2J/wNiVX4gQ/bJ8SXP75QFi90Ix68wWFJaGrsJP8viNUGkjIVTkuR/u5qgrwHIovFSQ/' },
    h264: { codec: 'avc1.F40033', b64: 'AAAAAWf0AAqRmyiE2AiAAAADAIAAABkHiRLLAAAAAWjr4EsRIRAAAAFliIQANf9/tCVET//+d3LCv3F9bxFBLVwYWI1mXknf/5lF22or/pitLPTPJbB71BxV9oK3kin/8ycpM6Jf0wrukVm02BjWMKf1VA9WBmO7lmgAw9Dh5nb9qjj0T4Rx6G7tQLThIZFaXbPc2rAYEHXNHpmdMDmNj+vWZVvMCjXsN8TWThFQs601olRBKx7FSJ6WPAqokiyUpSKW5G0BnCZNp2isqRy8hUcyTLtCQ2NXBJz1mLYMk3UwW9nwOwplfoeeB3ZkaWBqS7IxA3+1FlYbi/YwEN4zmi93caKocW1qZV2TVJfsYP0=' }
  };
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
              var c = G.OffscreenCanvas ? new G.OffscreenCanvas(64, 64) : document.createElement('canvas');
              c.width = 64; c.height = 64;
              var x = c.getContext('2d', { willReadFrequently: true });
              x.drawImage(f, 0, 0, 64, 64);
              var p = x.getImageData(8, 10, 2, 1).data;
              // 第 8 列红、第 9 列蓝；4:2:0 会把两列混成 R≈B 的紫色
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
      if (!G.VideoDecoder || !G.MediaStreamTrackGenerator || !G.RTCRtpReceiver) return probed444;
      if (!G.RTCRtpScriptTransform && !G.RTCRtpReceiver.prototype.createEncodedStreams) return probed444;
      probed444 = Promise.all([test444(P444.h265), test444(P444.h264)]).then(function (r) {
        var out = { h265: r[0].ok, h264: r[1].ok, why265: r[0].why, why264: r[1].why };
        api.c444detail = out;
        return out.h265 || out.h264 ? { h265: out.h265, h264: out.h264 } : null;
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
  api.attach = function (receiver, o) {
    if (o.ndec) return attachNative(receiver, o);
    var st = { active: false, decoded: 0, w: 0, h: 0, gaps: 0, errors: 0, dropped: 0, keys: 0, codec: 'H265', c444: false };
    var dec = null, gen = null, writer = null, worker = null, closed = false;
    var lastSeq = null, needKey = true, lastKeyReq = 0, ts = 0, errAt = [], lastOut = 0, lastIn = 0, stallTimer = 0, cfgKey = '';

    function reqKey() {
      var now = Date.now();
      if (now - lastKeyReq < 400) return;
      lastKeyReq = now;
      o.send({ t: 'kf' });
    }
    function fail(why) {
      if (closed) return;
      o.log('wc.fail', { why: why, decoded: st.decoded, errors: st.errors, gaps: st.gaps });
      close();
      o.fail(why);
    }
    function newDecoder() {
      dec = new G.VideoDecoder({
        output: function (frame) {
          lastOut = Date.now();
          st.decoded++;
          st.w = frame.displayWidth; st.h = frame.displayHeight;
          // 生成器排着没播的就不再塞：宁可跳帧也不要积压出延迟
          if (!writer || closed || writer.desiredSize <= 0) { frame.close(); return; }
          writer.write(frame).catch(function () {});
        },
        error: function (e) {
          st.errors++;
          o.log('wc.error', { msg: String((e && e.message) || e), decoded: st.decoded });
          dec = null;
          cfgKey = '';
          needKey = true;
          reqKey();
          // 10 秒里坏了 3 次：这台机器 / 驱动解不好，退回 H.264
          var now = Date.now();
          errAt.push(now);
          errAt = errAt.filter(function (t) { return now - t < 10000; });
          if (errAt.length >= 3) fail('decode-error');
        }
      });
    }
    // 第一次认出外壳：<video> 换成生成器的画面，声音轨照旧跟着（声音也是这个元素放的）
    function activate() {
      st.active = true;
      gen = new G.MediaStreamTrackGenerator({ kind: 'video' });
      writer = gen.writable.getWriter();
      var v = o.video, old = v.srcObject;
      v.srcObject = new G.MediaStream([gen].concat(old ? old.getAudioTracks() : []));
      v.play().catch(function () {});
      o.log('wc.active', {});
      // 一直有数据进来、却超过 5 秒解不出一帧：先扔掉这个解码器、换个新的再要关键帧（显卡解码器卡死时，
      // 比如 Edge 内核在窗口缩放时显卡进程卡住、被它自己重启，旧的解码器不会再出帧，新建的能接着解）。
      // 一分钟里换过两次还是不行，才退回 H.264
      stallTimer = setInterval(function () {
        var now = Date.now();
        if (!(lastIn && now - lastIn < 2000 && now - Math.max(lastOut, activeAt, recoverAt) > 5000)) return;
        recovers = recovers.filter(function (t) { return now - t < 60000; });
        if (recovers.length >= 2) return fail('stall');
        recovers.push(now);
        recoverAt = now;
        o.log('wc.recover', { decoded: st.decoded, n: recovers.length });
        try { if (dec && dec.state !== 'closed') dec.close(); } catch (e) {}
        dec = null;
        cfgKey = '';
        needKey = true;
        lastKeyReq = 0;
        reqKey();
      }, 1000);
    }
    var activeAt = 0, recoverAt = 0, recovers = [];
    function feed(r) {
      if (closed) return;
      if (!st.active) { activeAt = Date.now(); activate(); }
      lastIn = Date.now();
      if (lastSeq !== null && r.seq !== ((lastSeq + 1) & 0xffff)) { st.gaps++; needKey = true; }
      lastSeq = r.seq;
      if (needKey && !r.key) { st.dropped++; reqKey(); return; }
      if (!dec || dec.state === 'closed') newDecoder();
      if (r.key) {
        st.keys++;
        // 宽高变了（换屏、开关虚拟屏）或者编码格式变了（真彩会话里显卡直编退回普通编码器）就重新配置
        var codec = codecOf(r), sz = r.h264 ? spsSize264(r.au) : spsSize(r.au), key = codec + ' ' + (sz ? sz.w + 'x' + sz.h : '?');
        if (dec.state === 'configured' && key !== cfgKey) { try { dec.reset(); } catch (e) {} }
        if (dec.state !== 'configured') {
          // H.265 只有硬解；H.264 4:4:4 显卡解不了，交给浏览器自己挑（实际是软解，保留全部色度）
          var cfg = { codec: codec, hardwareAcceleration: r.h264 || r.c444 ? 'no-preference' : 'prefer-hardware', optimizeForLatency: true };
          if (sz) { cfg.codedWidth = sz.w; cfg.codedHeight = sz.h; }
          dec.configure(cfg);
          if (key !== cfgKey) o.log('wc.config', { w: sz ? sz.w : 0, h: sz ? sz.h : 0, codec: codec });
          cfgKey = key;
          st.codec = r.h264 ? 'H264' : 'H265';
          st.c444 = !!r.c444;
        }
        needKey = false;
      } else if (dec.state !== 'configured') { needKey = true; reqKey(); return; }
      // 解不过来（解码队列积压）：清掉，等关键帧重新开始
      if (dec.decodeQueueSize > 6) { dec.reset(); needKey = true; st.dropped++; reqKey(); return; }
      ts += 16667;
      try {
        dec.decode(new G.EncodedVideoChunk({ type: r.key ? 'key' : 'delta', timestamp: ts, data: r.au }));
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
      try { if (dec && dec.state !== 'closed') dec.close(); } catch (e) {}
      try { if (writer) writer.close().catch(function () {}); } catch (e) {}
      try { if (gen) gen.stop(); } catch (e) {}
      try { if (worker) worker.terminate(); } catch (e) {}
    }
    return {
      get active() { return st.active; },
      stats: function () { return st; },
      // 声音轨后到（另一个 ontrack）：并进当前画面所在的流
      adopt: function (stream) {
        var v = o.video, cur = v.srcObject;
        if (!cur || !stream) return;
        stream.getAudioTracks().forEach(function (t) { if (cur.getTrackById(t.id) === null) cur.addTrack(t); });
      },
      close: close
    };
  };
  // ---------------- 原生解码（Windows 客户端） ----------------
  // 拆壳后的 H.265 帧经本机 WebSocket 交给客户端程序，它用显卡硬解，把画面画在窗口上、页面的下面。
  // 页面这边：画面区域（html、body、#v-remote、#stage）背景改透明，<video> 设成全透明但照常占位、照常放声音，
  // 它的画面换成一张和解码分辨率一样大的空白画布：远控舞台里按 videoWidth / videoHeight、元素位置做的坐标换算都不用改。
  // 画面元素的位置每一帧都看一下，变了就告诉客户端（窗口缩放、全屏、手机式缩放平移都靠这个对齐）
  var NDEC_CSS = 'html.sd-ndec,html.sd-ndec body,html.sd-ndec #v-remote,html.sd-ndec #stage{background:transparent!important}' +
    'html.sd-ndec #screen{opacity:0!important}';
  function attachNative(receiver, o) {
    var st = { active: false, native: true, decoded: 0, w: 0, h: 0, gaps: 0, errors: 0, dropped: 0, keys: 0, decMs: 0, dec: '' };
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
      wsSend(JSON.stringify(vis ? { t: 'rect', x: x, y: y, w: w, h: h } : { t: 'rect', x: 0, y: 0, w: 0, h: 0 }));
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
      if (r.key) { st.keys++; needKey = false; }
      var b = new Uint8Array(3 + r.au.length);
      b[0] = r.key ? 1 : 0; b[1] = (r.seq >> 8) & 255; b[2] = r.seq & 255;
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
