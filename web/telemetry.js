/* SuperDesk 飞行记录仪（网页端）。所有页面最先加载的经典脚本，暴露 window.SDT。
 *
 * 做三件事：
 * 1. 常开的环形缓冲（最近 500 条事件）：异常、几何 / 软键盘时间线、信令、WebRTC、fetch 失败……全部自动采集，
 *    业务代码不用配合；业务代码另外用 SDT.log / SDT.state 补充自己的状态。
 * 2. 平时只把少量摘要（warn 以上、会话摘要）每 20 秒发给自己的服务器（POST api/telemetry）。
 * 3. 一出异常，把缓冲里“出事前后”的完整序列作为一次事故整包上传；服务器也可以远程打开“全量实时上报”。
 *
 * 纪律：
 * - 这个文件里的任何错误都不能影响页面：每个入口都包 try/catch，装不上的采集就不装。
 * - 只用 ES5 语法（老 WebView 解析不了新语法的话，整份脚本连同它的保护都不存在）。
 * - 不记：按键内容、剪贴板、密码、令牌、文件内容、画面。URL 只记路径；token= / pass= / secret= 一律打码。
 * - localStorage.sd_tele_off === '1'：只保留环形缓冲，不上传。
 * - 包装 WebSocket / RTCPeerConnection 用 Proxy 只拦“构造”这一下：原型、静态属性、instanceof、参数、不带 new 调用时的报错都还是原生的。
 *
 * 服务器发这个文件时会在最前面加一行 self.__SD_BUILD="w-…";（网页构建号）。
 */
(function () {
  'use strict';
  var W = typeof window !== 'undefined' ? window : (typeof self !== 'undefined' ? self : null);
  if (!W || W.SDT) return;
  var noop = function () {};
  var empty = function () { return ''; };
  try {
    W.SDT = init();
  } catch (e) {
    // 连初始化都没过：给一个什么都不做的替身，业务代码照常调用
    try {
      W.SDT = { build: 'dev', cid: '', src: '', env: {}, cfg: { level: 'off', live: false, until: 0 }, log: noop, debug: noop, warn: noop, error: noop, session: noop, state: noop, snap: noop, incident: empty, report: empty, flush: noop, dump: function () { return []; } };
    } catch (e2) {}
  }

  function init() {
    var doc = W.document || null;
    var nav = W.navigator || {};
    var loc = W.location || {};
    var RANK = { debug: 0, info: 1, warn: 2, error: 3 };
    var RING = 500, QUEUE = 300, BATCH = 200;
    var MAX_BODY = 440 * 1024;      // 服务器一次最多收 512KB，留出余量
    var KEEPALIVE_MAX = 60 * 1024;  // keepalive 的 fetch 和 sendBeacon 都有约 64KB 的上限

    // ---------- 小工具 ----------
    function now() { return Date.now(); }
    function lsGet(k) { try { return W.localStorage.getItem(k); } catch (e) { return null; } }
    function lsSet(k, v) { try { W.localStorage.setItem(k, v); return true; } catch (e) { return false; } }
    function rid(n) {
      var a = 'abcdefghijklmnopqrstuvwxyz0123456789', s = '', buf = null, i;
      try { if (W.crypto && W.crypto.getRandomValues && typeof Uint8Array !== 'undefined') { buf = new Uint8Array(n); W.crypto.getRandomValues(buf); } } catch (e) { buf = null; }
      for (i = 0; i < n; i++) s += a.charAt((buf ? buf[i] : Math.floor(Math.random() * 256)) % 36);
      return s;
    }
    function on(target, type, fn, capture) {
      try {
        if (target && target.addEventListener) target.addEventListener(type, function (e) { try { fn(e); } catch (x) {} }, !!capture);
      } catch (e) {}
    }
    function bytes(s) {
      try { if (W.Blob) return new W.Blob([s]).size; } catch (e) {}
      return s.length * 3;
    }
    // 打码：URL 参数和 JSON 文本里的令牌 / 密码
    var RE_KV = /((?:token|pass|password|passwd|pwd|secret|credential)=)[^&#\s"'<>]*/gi;
    var RE_HASH_T = /(embed&t=)[^&#\s"'<>]*/gi;
    var RE_JSON = /("(?:token|pass|password|passwd|pwd|secret|credential|privateKey|passphrase)"\s*:\s*")[^"]*(")/gi;
    var RE_SECRET_KEY = /^(token|pass|password|passwd|pwd|secret|privatekey|passphrase|authorization|cookie|credential)$/i;
    function redact(s) {
      try { return String(s).replace(RE_KV, '$1***').replace(RE_HASH_T, '$1***').replace(RE_JSON, '$1***$2'); } catch (e) { return ''; }
    }
    function clip(s, n) { s = String(s); return s.length > n ? s.slice(0, n) + '…' : s; }
    // 把任意值变成能安全 JSON 化的东西：限深度、限长度、限节点数，敏感键打码
    function scrub(v, depth, budget) {
      budget = budget || { n: 0 };
      if (v === undefined) return undefined;
      if (v === null) return null;
      var t = typeof v, out, i, keys, k, x;
      if (t === 'string') return redact(clip(v, 2000));
      if (t === 'number') return isFinite(v) ? v : String(v);
      if (t === 'boolean') return v;
      if (t === 'function' || t === 'symbol') return undefined;
      if (t !== 'object') return String(v);
      if (++budget.n > 1500 || depth > 6) return '[…]';
      try {
        // 按长相认 Error / Date（别的 iframe 里来的对象 instanceof 认不出）
        if ((typeof Error !== 'undefined' && v instanceof Error) || (typeof v.message === 'string' && typeof v.name === 'string' && 'stack' in v)) return { name: String(v.name || 'Error'), msg: redact(clip(v.message || '', 500)), stack: redact(clip(String(v.stack || ''), 2000)) };
        if (Object.prototype.toString.call(v) === '[object Date]') return v.getTime();
        if (typeof v.nodeType === 'number' && typeof v.nodeName === 'string') return '<' + String(v.nodeName).toLowerCase() + (v.id ? '#' + v.id : '') + '>';
        if (Array.isArray(v)) {
          out = [];
          for (i = 0; i < v.length && i < 60; i++) { x = scrub(v[i], depth + 1, budget); out.push(x === undefined ? null : x); }
          if (v.length > 60) out.push('…+' + (v.length - 60));
          return out;
        }
        if (typeof v.toJSON === 'function') { try { return scrub(v.toJSON(), depth + 1, budget); } catch (e1) {} }
        out = {};
        keys = Object.keys(v);
        for (i = 0; i < keys.length && i < 80; i++) {
          k = keys[i];
          if (RE_SECRET_KEY.test(k)) { out[k] = v[k] ? '***' : (typeof v[k] === 'object' ? null : v[k]); continue; }
          x = scrub(v[k], depth + 1, budget);
          if (x !== undefined) out[k] = x;
        }
        return out;
      } catch (e) { return '[?]'; }
    }
    // 把 console 的参数拼成一句短话
    function brief(args) {
      var parts = [], i, a, s;
      for (i = 0; i < args.length && i < 8; i++) {
        a = args[i];
        try {
          if (typeof a === 'string') s = a;
          else if (a && typeof a === 'object' && typeof a.message === 'string') s = (a.name || 'Error') + ': ' + a.message;
          else if (a && typeof a === 'object') s = clip(JSON.stringify(scrub(a, 3)), 200);
          else s = String(a);
        } catch (e) { s = '[?]'; }
        parts.push(s);
      }
      return redact(clip(parts.join(' '), 500));
    }
    function pathOf(u) {
      try { return new W.URL(String(u), loc.href).pathname; } catch (e) {}
      try { return String(u).split(/[?#]/)[0].replace(/^[a-z]+:\/\/[^/]+/i, ''); } catch (e2) { return ''; }
    }
    function hostOf(u) {
      try { var x = new W.URL(String(u), loc.href); return x.host === loc.host ? '' : x.protocol + '//' + x.host; } catch (e) { return ''; }
    }

    // ---------- 身份 ----------
    var script = null;
    try { script = doc && doc.currentScript; } catch (e) {}
    var build = 'dev';
    try { if (typeof W.__SD_BUILD === 'string' && W.__SD_BUILD) build = W.__SD_BUILD; } catch (e) {}
    var cid = '';
    try { cid = lsGet('sd_cid') || ''; } catch (e) {}
    if (!/^c-[a-z0-9]{6,40}$/.test(cid)) { cid = 'c-' + rid(12); lsSet('sd_cid', cid); }
    var path = '';
    try { path = String(loc.pathname || ''); } catch (e) {}
    var search = '';
    try { search = String(loc.search || ''); } catch (e) {}
    // 原生客户端窗口 / 页内预览带进来的令牌：只留在这个闭包里，上传时用来让服务器认出账号，绝不进事件
    var embedSeen = false, embedTb = '', embedToken = '', embedServer = '';
    try {
      if (W.__SD_EMBED && typeof W.__SD_EMBED === 'object') { embedSeen = true; embedTb = String(W.__SD_EMBED.tb || ''); embedToken = String(W.__SD_EMBED.token || ''); embedServer = /^https?:\/\/[^\s?#]+$/.test(W.__SD_EMBED.server || '') ? W.__SD_EMBED.server.replace(/\/+$/, '') : ''; }
      else if (/[?&]frame=1/.test(search) && W.name && W.name.charAt(0) === '{') { var j0 = JSON.parse(W.name); if (j0 && typeof j0.token === 'string') embedToken = j0.token; if (j0 && /^https?:\/\/[^\s?#]+$/.test(j0.server || '')) embedServer = j0.server.replace(/\/+$/, ''); }
    } catch (e) {}
    var src = '';
    try { src = script && script.getAttribute && script.getAttribute('data-src') || ''; } catch (e) {}
    if (src !== 'remote' && src !== 'console' && src !== 'site') {
      src = /remote\.html$/.test(path) || embedSeen || /[?&]frame=1/.test(search) ? 'remote' : /\/console(\/|$)/.test(path) ? 'console' : 'site';
    }
    // 上报地址：telemetry.js 放在网站根目录，接口在它旁边的 api/ 下（控制台在子目录里，不能按页面地址算）
    var endpoint = '/api/telemetry';
    try { if (script && script.src) endpoint = new W.URL('api/telemetry', script.src).href; } catch (e) {}
    // 打包在客户端里的远控页面不是从服务器加载的：客户端注入了服务器地址，往那里报
    try { if (embedServer) endpoint = new W.URL('api/telemetry', embedServer + '/').href; } catch (e) {}
    var disabled = lsGet('sd_tele_off') === '1';

    // ---------- 环形缓冲与待发队列 ----------
    var ring = [], queue = [], sid = null;
    var cfg = { level: 'info', live: false, until: 0 };
    var liveUntil = 0;   // 本机时钟下“实时上报”到什么时候（服务器给的 until 是它的时钟，只当参考）
    function isLive() { return cfg.live && now() < liveUntil; }
    function uploadOff() { return disabled || cfg.level === 'off'; }
    function wantUpload(e) {
      if (uploadOff()) return false;
      if (isLive() || cfg.level === 'debug') return true;
      if (RANK[e.lvl] >= 2) return true;
      return /^sess\./.test(e.ev) || e.ev === 'rtc.summary' || e.ev === 'page.load';
    }
    function enqueue(e) {
      queue.push(e);
      if (queue.length > QUEUE) trimQueue();
      schedule(isLive() ? 2000 : 20000);
    }
    // 超了先丢最老的 debug / info，都是 warn 以上才丢最老的
    function trimQueue() {
      var i;
      while (queue.length > QUEUE) {
        for (i = 0; i < queue.length; i++) if (RANK[queue[i].lvl] < 2) break;
        queue.splice(i < queue.length ? i : 0, 1);
      }
    }
    function record(ev, d, lvl, noQueue) {
      try {
        ev = String(ev || '').slice(0, 48);
        if (!ev) return null;
        if (!RANK.hasOwnProperty(lvl)) lvl = 'info';
        var e = { t: now(), lvl: lvl, ev: ev };
        var dd = scrub(d, 0);
        if (dd !== undefined) e.d = dd;
        if (sid) e.sid = sid;
        ring.push(e);
        if (ring.length > RING) ring.shift();
        if (!noQueue && wantUpload(e)) enqueue(e);
        return e;
      } catch (x) { return null; }
    }
    function log(ev, d, lvl) { record(ev, d, lvl || 'info'); }

    // ---------- 环境指纹 ----------
    var env = {}, envSent = '';
    function mq(q) { try { return !!(W.matchMedia && W.matchMedia(q).matches); } catch (e) { return false; } }
    function mqPick(name, vals) { for (var i = 0; i < vals.length; i++) if (mq('(' + name + ': ' + vals[i] + ')')) return vals[i]; return ''; }
    function paramNames(s) {
      var out = [], parts, i, k;
      try {
        parts = String(s || '').replace(/^[?#]/, '').split('&');
        for (i = 0; i < parts.length && out.length < 20; i++) { k = parts[i].split('=')[0]; if (k) out.push(clip(k, 24)); }
      } catch (e) {}
      return out;
    }
    function envBase() {
      var de = (doc && doc.documentElement) || {}, sc = W.screen || {}, c, u, cl;
      function put(k, fn) { try { var v = fn(); if (v !== undefined && v !== null && v !== '') env[k] = v; } catch (e) {} }
      put('ua', function () { return clip(nav.userAgent || '', 400); });
      put('uad', function () {
        u = nav.userAgentData;
        if (!u) return undefined;
        var b = [], i;
        for (i = 0; u.brands && i < u.brands.length && i < 8; i++) b.push(u.brands[i].brand + ' ' + u.brands[i].version);
        return { brands: b, platform: u.platform, mobile: !!u.mobile };
      });
      put('platform', function () { return nav.platform; });
      put('touch', function () { return nav.maxTouchPoints || 0; });
      put('lang', function () { return nav.language; });
      put('langs', function () { return nav.languages ? Array.prototype.slice.call(nav.languages, 0, 6) : undefined; });
      put('tz', function () { return W.Intl && W.Intl.DateTimeFormat ? W.Intl.DateTimeFormat().resolvedOptions().timeZone : undefined; });
      put('tzo', function () { return new Date().getTimezoneOffset(); });
      put('screen', function () { return { w: sc.width, h: sc.height, aw: sc.availWidth, ah: sc.availHeight, depth: sc.colorDepth }; });
      put('dpr', function () { return W.devicePixelRatio; });
      put('mq', function () {
        return {
          pointer: mqPick('pointer', ['coarse', 'fine', 'none']),
          anyPointer: [mq('(any-pointer: coarse)') ? 'coarse' : '', mq('(any-pointer: fine)') ? 'fine' : ''].join(' ').replace(/^\s+|\s+$/g, ''),
          hover: mqPick('hover', ['hover', 'none']),
          display: mqPick('display-mode', ['standalone', 'fullscreen', 'minimal-ui', 'window-controls-overlay', 'browser']),
          scheme: mqPick('prefers-color-scheme', ['dark', 'light']),
          motion: mqPick('prefers-reduced-motion', ['reduce', 'no-preference'])
        };
      });
      put('standalone', function () { return typeof nav.standalone === 'boolean' ? nav.standalone : undefined; });
      put('cores', function () { return nav.hardwareConcurrency; });
      put('mem', function () { return nav.deviceMemory; });
      put('conn', function () {
        c = nav.connection || nav.mozConnection || nav.webkitConnection;
        return c ? { type: c.type, eff: c.effectiveType, down: c.downlink, rtt: c.rtt, save: !!c.saveData } : undefined;
      });
      put('caps', function () {
        cl = nav.clipboard;
        return {
          virtualKeyboard: 'virtualKeyboard' in nav,
          visualViewport: !!W.visualViewport,
          ResizeObserver: !!W.ResizeObserver,
          fullscreen: !!(de.requestFullscreen || de.webkitRequestFullscreen),
          pointerLock: !!de.requestPointerLock,
          keyboardLock: !!(nav.keyboard && nav.keyboard.lock),
          clipRead: !!(cl && cl.read),
          clipReadText: !!(cl && cl.readText),
          clipWrite: !!(cl && cl.write),
          clipWriteText: !!(cl && cl.writeText),
          ClipboardItem: !!W.ClipboardItem,
          secure: !!W.isSecureContext,
          gamepads: !!nav.getGamepads,
          getUserMedia: !!(nav.mediaDevices && nav.mediaDevices.getUserMedia),
          rtc: !!W.RTCPeerConnection,
          serviceWorker: 'serviceWorker' in nav,
          beacon: !!nav.sendBeacon,
          userActivation: !!nav.userActivation,
          wakeLock: 'wakeLock' in nav,
          proxy: typeof Proxy === 'function' && typeof Reflect === 'object',
          fetch: !!W.fetch,
          ws: !!W.WebSocket
        };
      });
      put('iframe', function () { try { return W.top !== W.self; } catch (e) { return true; } });
      put('embed', function () { return embedSeen || undefined; });
      put('tb', function () { return embedTb; });
      put('online', function () { return typeof nav.onLine === 'boolean' ? nav.onLine : undefined; });
      put('cookies', function () { return nav.cookieEnabled; });
      put('storage', function () { return lsGet('sd_cid') === cid; });
      put('page', function () { return path; });
      put('params', function () { var p = paramNames(search); return p.length ? p : undefined; });
      put('hash', function () { var p = paramNames(loc.hash); return p.length ? p : undefined; });
      put('teleOff', function () { return disabled || undefined; });
    }
    // 需要 DOM 的两项：安全区（刘海 / 圆角 / 底部横条）和视频解码能力
    function envDom() {
      try {
        var host = doc.body || doc.documentElement, el = doc.createElement('div'), cs;
        el.style.cssText = 'position:fixed;left:0;top:0;width:0;height:0;visibility:hidden;pointer-events:none;' +
          'padding:env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left)';
        host.appendChild(el);
        cs = W.getComputedStyle(el);
        env.safe = [parseFloat(cs.paddingTop) || 0, parseFloat(cs.paddingRight) || 0, parseFloat(cs.paddingBottom) || 0, parseFloat(cs.paddingLeft) || 0];
        host.removeChild(el);
      } catch (e) {}
      try {
        var caps = W.RTCRtpReceiver && W.RTCRtpReceiver.getCapabilities && W.RTCRtpReceiver.getCapabilities('video');
        var seen = {}, list = [], i, c, m, name;
        for (i = 0; caps && caps.codecs && i < caps.codecs.length; i++) {
          c = caps.codecs[i];
          name = String(c.mimeType || '').replace(/^video\//i, '');
          if (/^(rtx|red|ulpfec|flexfec-03)$/i.test(name)) continue;
          m = /profile-level-id=([0-9a-f]+)|profile-id=(\w+)|profile=(\w+)/i.exec(c.sdpFmtpLine || '');
          if (m) name += ':' + (m[1] || m[2] || m[3]);
          if (!seen[name] && list.length < 40) { seen[name] = 1; list.push(name); }
        }
        if (list.length) env.vcodecs = list;
      } catch (e2) {}
    }
    function envAsync() {
      try {
        var u = nav.userAgentData;
        if (!u || !u.getHighEntropyValues) return;
        u.getHighEntropyValues(['model', 'platformVersion', 'architecture', 'bitness', 'fullVersionList']).then(function (v) {
          try {
            var he = { model: v.model, platformVersion: v.platformVersion, arch: v.architecture, bitness: v.bitness }, f = [], i;
            for (i = 0; v.fullVersionList && i < v.fullVersionList.length && i < 8; i++) f.push(v.fullVersionList[i].brand + ' ' + v.fullVersionList[i].version);
            if (f.length) he.full = f;
            env.he = he;
          } catch (e) {}
        }, noop);
      } catch (e) {}
    }
    // H.265 硬解能力（和 WebRTC 报不报 H.265 是两回事）：Edge / WebView2 在 WebRTC 里关掉了 H.265，
    // 但 WebCodecs 和 <video> 走的是另一条路。hw=WebCodecs 能硬解，sw=只能软解，no=不支持；mse=<video> 能不能放
    function envHevc() {
      try {
        var mse = W.MediaSource && W.MediaSource.isTypeSupported;
        if (mse) env.hevcMse = !!W.MediaSource.isTypeSupported('video/mp4; codecs="hvc1.1.6.L120.90"');
        var VD = W.VideoDecoder;
        if (!VD || !VD.isConfigSupported) { env.hevcWc = 'n/a'; return; }
        var cfg = function (hw) { return { codec: 'hvc1.1.6.L120.90', codedWidth: 1920, codedHeight: 1080, hardwareAcceleration: hw }; };
        VD.isConfigSupported(cfg('prefer-hardware')).then(function (r) {
          if (r && r.supported) { env.hevcWc = 'hw'; return; }
          return VD.isConfigSupported(cfg('prefer-software')).then(function (r2) { env.hevcWc = r2 && r2.supported ? 'sw' : 'no'; });
        }).then(noop, function () { env.hevcWc = 'err'; });
      } catch (e) {}
    }
    try { envBase(); } catch (e) {}
    envAsync();
    envHevc();
    if (doc) {
      if (doc.readyState === 'loading') on(doc, 'DOMContentLoaded', envDom); else envDom();
    }

    // ---------- 几何时间线 ----------
    function round(v) { return typeof v === 'number' ? Math.round(v) : v; }
    function geoNow() {
      var g = {}, de, v, o, k, b, f;
      try { g.iw = W.innerWidth; g.ih = W.innerHeight; } catch (e) {}
      try { de = doc.documentElement; g.cw = de.clientWidth; g.ch = de.clientHeight; } catch (e) {}
      try { v = W.visualViewport; if (v) { g.vw = round(v.width); g.vh = round(v.height); g.vt = round(v.offsetTop); g.vl = round(v.offsetLeft); g.vs = Math.round(v.scale * 100) / 100; } } catch (e) {}
      try { o = W.screen && W.screen.orientation; if (o) { g.ori = o.type; g.ang = o.angle; } else if (typeof W.orientation === 'number') g.ang = W.orientation; } catch (e) {}
      try { k = nav.virtualKeyboard; b = k && k.boundingRect; if (b) g.vk = [round(b.x), round(b.y), round(b.width), round(b.height)].join(','); } catch (e) {}
      try { f = doc.fullscreenElement || doc.webkitFullscreenElement; g.fs = f ? String(f.id || f.nodeName || '1') : ''; } catch (e) {}
      try { g.vis = doc.visibilityState; } catch (e) {}
      return g;
    }
    var geoLast = geoNow();
    function geoDiff(cur) {
      var d = {}, n = 0, k;
      for (k in cur) if (cur[k] !== geoLast[k]) { d[k] = cur[k]; n++; }
      for (k in geoLast) if (!(k in cur)) { d[k] = null; n++; }
      geoLast = cur;
      return n ? d : null;
    }
    // always：没有字段变化也记（生命周期类事件本身就是信息）
    function geoEvent(name, always, extra) {
      var d = geoDiff(geoNow()), k;
      if (!d && !always) return;
      d = d || {};
      if (extra) for (k in extra) d[k] = extra[k];
      record(name, d, 'info');
    }
    // 高频事件：每个名字 100ms 最多一条（先记一条，期间再来的并成收尾的一条）
    var thrAt = {}, thrTimer = {};
    function throttled(name) {
      var t = now(), last = thrAt[name] || 0;
      if (t - last >= 100) { thrAt[name] = t; geoEvent(name, false); return; }
      if (thrTimer[name]) return;
      thrTimer[name] = setTimeout(function () { thrTimer[name] = 0; thrAt[name] = now(); try { geoEvent(name, false); } catch (e) {} }, 100 - (t - last));
    }
    on(W, 'resize', function () { throttled('geo.resize'); });
    try {
      if (W.visualViewport) {
        on(W.visualViewport, 'resize', function () { throttled('geo.vv.resize'); });
        on(W.visualViewport, 'scroll', function () { throttled('geo.vv.scroll'); });
      }
    } catch (e) {}
    on(W, 'orientationchange', function () { geoEvent('geo.orient', true); });
    on(doc, 'fullscreenchange', function () { geoEvent('geo.fs', true); });
    on(doc, 'webkitfullscreenchange', function () { geoEvent('geo.fs', true); });
    on(doc, 'visibilitychange', function () {
      geoEvent('geo.vis', true);
      var hidden = false;
      try { hidden = doc.visibilityState === 'hidden'; } catch (e) {}
      if (hidden) flush(true);
    });
    on(W, 'pageshow', function (e) { geoEvent('geo.pageshow', true, { persisted: !!(e && e.persisted) }); });
    on(W, 'pagehide', function (e) { record('page.hide', { persisted: !!(e && e.persisted), life: now() - T0 }, 'info'); flush(true); });
    try { if (nav.virtualKeyboard) on(nav.virtualKeyboard, 'geometrychange', function () { throttled('geo.vk'); }); } catch (e) {}
    on(W, 'online', function () { geoEvent('geo.online', true); });
    on(W, 'offline', function () { geoEvent('geo.offline', true); });

    // ---------- 业务代码注册的状态快照 ----------
    var states = {};
    function stateSnap() {
      var out = {}, k;
      for (k in states) {
        if (!states.hasOwnProperty(k)) continue;
        try { out[k] = scrub(states[k](), 1); } catch (e) { out[k] = { _err: clip(String(e && e.message || e), 200) }; }
      }
      return out;
    }
    function snap(reason, noQueue) {
      return record('geo.snap', { reason: clip(String(reason || ''), 80), geo: geoNow(), state: stateSnap() }, 'info', noQueue);
    }

    // ---------- 上传 ----------
    var origFetch = null;
    try { if (typeof W.fetch === 'function') origFetch = W.fetch; } catch (e) {}
    var timer = 0, timerDue = 0, sending = false, fails = 0, holdUntil = 0, lastOk = 0, T0 = now();
    function token() {
      var t = embedToken || lsGet('sd_token') || '';
      return typeof t === 'string' && t.length < 400 ? t : '';
    }
    function makeBody(events, incident) {
      var body = { v: 1, cid: cid, src: src, page: path }, t = token(), es = '';
      if (t) body.token = t;
      try { es = JSON.stringify(env); } catch (e) {}
      if (es && es !== envSent) body.env = env;
      body.events = events;
      if (incident) body.incident = incident;
      return { text: JSON.stringify(body), env: es };
    }
    function applyCfg(c) {
      if (!c || typeof c !== 'object') return;
      var was = isLive(), left;
      cfg.level = c.level === 'off' || c.level === 'debug' || c.level === 'warn' || c.level === 'error' ? c.level : 'info';
      cfg.live = !!c.live;
      cfg.until = +c.until || 0;
      // 两边时钟可能差很多：服务器说“还开着”就至少再开 1 分钟（下一批的应答会续上或关掉），最长 6 小时
      left = cfg.until ? cfg.until - now() : 10 * 60000;
      liveUntil = cfg.live ? now() + Math.min(Math.max(left, 60000), 6 * 3600000) : 0;
      if (cfg.level === 'off') queue.length = 0;
      if (!was && isLive()) { record('tele.live', { until: cfg.until }, 'info'); schedule(2000); }
    }
    // 发一个请求。mode：'beacon' 页面要走了；'keep' 事故（页面可能马上被关）；'' 普通
    function post(text, mode, ok, fail) {
      var small = bytes(text) <= KEEPALIVE_MAX;
      try {
        if (mode === 'beacon' && small && nav.sendBeacon && nav.sendBeacon(endpoint, text)) { ok(null); return; }
      } catch (e) {}
      try {
        if (origFetch) {
          var init = { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: text, cache: 'no-store' };
          if (mode && small) init.keepalive = true;
          origFetch.call(W, endpoint, init).then(function (r) {
            if (!r || !r.ok) return fail(r ? r.status : 0);
            var p = null;
            try { p = r.json(); } catch (e) {}
            if (p && p.then) p.then(function (j) { ok(j); }, function () { ok(null); }); else ok(null);
          }, function () { fail(0); });
          return;
        }
        if (W.XMLHttpRequest) {
          var x = new W.XMLHttpRequest();
          x.open('POST', endpoint, true);
          x.setRequestHeader('Content-Type', 'application/json');
          x.onload = function () {
            if (x.status < 200 || x.status >= 300) return fail(x.status);
            var j = null;
            try { j = JSON.parse(x.responseText); } catch (e) {}
            ok(j);
          };
          x.onerror = function () { fail(0); };
          x.send(text);
          return;
        }
      } catch (e2) {}
      fail(-1);
    }
    function schedule(ms) {
      try {
        if (uploadOff()) return;
        var t = now(), due = Math.max(t + ms, holdUntil);
        if (timer && timerDue <= due) return;
        if (timer) clearTimeout(timer);
        timerDue = due;
        timer = setTimeout(function () { timer = 0; flush(false); }, Math.max(0, due - t));
      } catch (e) {}
    }
    function flush(leaving) {
      try {
        if (uploadOff()) { queue.length = 0; return; }
        if (!queue.length) return;
        if (sending && !leaving) { schedule(2000); return; }
        if (!leaving && now() < holdUntil) { schedule(0); return; }
        var batch = queue.splice(0, BATCH), b = makeBody(batch, null);
        // 太大：从最老的丢起（页面要走了的时候只能发得下约 60KB）
        while (batch.length > 1 && bytes(b.text) > (leaving ? KEEPALIVE_MAX : MAX_BODY)) { batch = batch.slice(Math.ceil(batch.length / 4)); b = makeBody(batch, null); }
        if (!leaving) sending = true;
        post(b.text, leaving ? 'beacon' : '', function (res) {
          if (!leaving) sending = false;
          fails = 0; lastOk = now();
          if (b.env) envSent = b.env;
          if (res && res.cfg) applyCfg(res.cfg);
          if (queue.length) schedule(queue.length >= BATCH ? 1000 : isLive() ? 2000 : 20000);
        }, function (status) {
          if (!leaving) sending = false;
          // 放回队头，指数退避（被限流的话等得更久）
          queue = batch.concat(queue);
          trimQueue();
          fails++;
          holdUntil = now() + Math.min((status === 429 ? 60000 : 20000) * Math.pow(2, Math.min(fails, 6)), 600000);
          schedule(0);
        });
      } catch (e) { sending = false; }
    }
    // 没有东西要发的页面也隔一阵问一次服务器（空批）：管理员远程打开“实时上报”后，这边最多 5 分钟就能知道
    function poll() {
      try {
        setTimeout(poll, 5 * 60000);
        if (uploadOff() || src === 'site' || sending || queue.length) return;
        if (doc && doc.visibilityState === 'hidden') return;
        if (now() - Math.max(lastOk, T0) < 4.5 * 60000 || now() < holdUntil) return;
        var b = makeBody([], null);
        post(b.text, '', function (res) { lastOk = now(); if (b.env) envSent = b.env; if (res && res.cfg) applyCfg(res.cfg); }, noop);
      } catch (e) {}
    }
    try { setTimeout(poll, 5 * 60000); } catch (e) {}

    // ---------- 事故 ----------
    var incCount = 0, incAt = {}, lastReport = 0;
    // opt.logged：触发它的那条事件刚刚已经记进缓冲了；opt.force：不受频率限制（用户主动报告）；opt.lvl：触发事件的级别
    function fire(trigger, d, note, opt) {
      try {
        opt = opt || {};
        trigger = String(trigger || 'incident').slice(0, 48);
        var t = now();
        if (uploadOff()) {
          // 不上传也在缓冲里留个记号（以后打开上传 / 导出时能看到）
          if (!opt.logged) record(trigger, d, opt.lvl || 'warn', true);
          return '';
        }
        if (!opt.force) {
          if (incCount >= 12 || (incAt[trigger] && t - incAt[trigger] < 60000)) {
            if (!opt.logged) record(trigger, d, opt.lvl || 'warn');
            return '';
          }
          incCount++;
          incAt[trigger] = t;
        }
        var id = 'i-' + t.toString(36) + rid(6);
        if (!opt.logged) record(trigger, d, opt.lvl || 'warn', true);
        snap('incident:' + trigger, true);
        var inc = { id: id, trigger: trigger }, events = ring.slice(), b;
        if (note) inc.note = clip(String(note), 500);
        b = makeBody(events, inc);
        while (events.length > 20 && bytes(b.text) > MAX_BODY) { events = events.slice(Math.ceil(events.length / 4)); b = makeBody(events, inc); }
        sendIncident(b, 0);
        return id;
      } catch (e) { return ''; }
    }
    function sendIncident(b, n) {
      post(b.text, 'keep', function (res) {
        lastOk = now();
        if (b.env) envSent = b.env;
        if (res && res.cfg) applyCfg(res.cfg);
      }, function (status) {
        // 重试两次（5 秒、30 秒）；被限流或请求本身不合格就不再试
        if (n >= 2 || status === 429 || status === 413 || status === 400) return;
        try { setTimeout(function () { sendIncident(b, n + 1); }, n ? 30000 : 5000); } catch (e) {}
      });
    }
    function incident(trigger, d, note) { return fire(trigger, d, note, null); }
    function report(note) {
      var t = now();
      if (t - lastReport < 10000) return '';
      lastReport = t;
      note = note ? clip(String(note), 500) : '';
      return fire('report', note ? { note: note } : undefined, note, { force: true, lvl: 'info' });
    }

    // ---------- 未捕获异常 ----------
    var errSeen = {}, resErrs = 0;
    function errOnce(msg) {
      var k = 'm:' + clip(msg, 120);
      errSeen[k] = (errSeen[k] || 0) + 1;
      return errSeen[k] <= 5;
    }
    function raise(ev, d) {
      var e = record(ev, d, 'error', true);
      if (!e) return;
      // 事故发出去了就不用再单独排队；被频率限制拦下的，按普通 error 事件上报
      if (!fire(ev, d, '', { logged: true }) && wantUpload(e)) enqueue(e);
    }
    on(W, 'error', function (e) {
      var tg = e && e.target, msg;
      // 资源加载失败（脚本、样式、图片）：捕获阶段才收得到，目标是那个元素
      if (tg && tg !== W && tg.nodeName && !e.message) {
        if (++resErrs <= 20) record('err.resource', { tag: String(tg.nodeName).toLowerCase(), url: clip(pathOf(tg.src || tg.href || ''), 200), host: hostOf(tg.src || tg.href || '') }, 'warn');
        return;
      }
      msg = String((e && e.message) || (e && e.error && e.error.message) || 'error');
      // 浏览器自己的提示，不是程序错误
      if (/^ResizeObserver loop/.test(msg)) { if (errOnce(msg) && errSeen['m:' + clip(msg, 120)] === 1) record('err.benign', { msg: msg }, 'debug'); return; }
      if (!errOnce(msg)) return;
      raise('err.uncaught', {
        msg: redact(clip(msg, 500)), file: clip(pathOf(e.filename || ''), 200), line: e.lineno || 0, col: e.colno || 0,
        stack: e.error && e.error.stack ? redact(clip(String(e.error.stack), 2000)) : ''
      });
    }, true);
    on(W, 'unhandledrejection', function (e) {
      var r = e && e.reason, msg = '', stack = '';
      try { msg = r && typeof r === 'object' && r.message ? (r.name ? r.name + ': ' : '') + r.message : String(r); } catch (x) { msg = '[?]'; }
      try { stack = r && r.stack ? String(r.stack) : ''; } catch (x2) {}
      if (!errOnce(msg)) return;
      raise('err.promise', { msg: redact(clip(msg, 500)), stack: redact(clip(stack, 2000)) });
    });

    // ---------- console.warn / console.error ----------
    try {
      var con = W.console, conBusy = false, conCount = 0;
      var wrapCon = function (name, ev, lvl) {
        var orig = con[name];
        if (typeof orig !== 'function') return;
        con[name] = function () {
          if (!conBusy && conCount < 300) {
            conBusy = true;
            try {
              var m = brief(arguments);
              if (errOnce('c:' + m)) { conCount++; record(ev, { m: m }, lvl); }
            } catch (e) {}
            conBusy = false;
          }
          return orig.apply(this === undefined || this === null ? con : this, arguments);
        };
      };
      if (con) { wrapCon('warn', 'log.warn', 'warn'); wrapCon('error', 'log.error', 'error'); }
    } catch (e) {}

    // ---------- 焦点、软键盘输入类型 ----------
    function elDesc(el) {
      var d = {};
      try { if (!el || !el.nodeName) return d; d.tag = String(el.nodeName).toLowerCase(); if (el.id) d.id = clip(String(el.id), 40); if (el.type && typeof el.type === 'string') d.type = el.type; } catch (e) {}
      return d;
    }
    on(doc, 'focusin', function (e) { var d = elDesc(e.target); d.on = 1; record('ui.focus', d, 'debug'); }, true);
    on(doc, 'focusout', function (e) { var d = elDesc(e.target); d.on = 0; record('ui.focus', d, 'debug'); }, true);
    // 只记“是哪一类输入”，绝不记字符本身
    var NAMED_KEY = /^(Enter|Tab|Backspace|Delete|Escape|Esc|Arrow(Left|Right|Up|Down)|Home|End|Page(Up|Down)|Shift|Control|Alt|AltGraph|Meta|CapsLock|Process|Unidentified|Dead|Insert|F\d{1,2}|Go|Search|Send|Next|Previous|Done|Clear|Compose|Convert|NonConvert|KanaMode|HangulMode|GoBack|ContextMenu|Spacebar)$/;
    function isKb(e) { try { return !!(e && e.target && e.target.id === 'soft-kb'); } catch (x) { return false; } }
    function kbIn(type) {
      on(doc, type, function (e) {
        if (!isKb(e)) return;
        var d = { type: type };
        if (type === 'keydown') {
          d.key = typeof e.key === 'string' && NAMED_KEY.test(e.key) ? e.key : (typeof e.key === 'string' && e.key.length ? 'char' : '');
          d.code = e.keyCode || 0;
        }
        if (typeof e.inputType === 'string') d.it = clip(e.inputType, 40);
        if (e.isComposing) d.comp = 1;
        record('kb.in', d, 'debug');
      }, true);
    }
    kbIn('beforeinput'); kbIn('input'); kbIn('compositionstart'); kbIn('compositionend'); kbIn('keydown');

    // ---------- WebSocket ----------
    function typeOfMsg(s) {
      var m = /"type"\s*:\s*"([^"\\]{1,32})"/.exec(s.length > 300 ? s.slice(0, 300) : s);
      return m ? m[1] : '?';
    }
    function hookWs(ws, url) {
      var p = pathOf(url), born = now(), openedAt = 0, rx = {}, tx = {}, brx = 0, btx = 0, dirty = false, statTimer = 0;
      function bump(map, k) { map[k] = (map[k] || 0) + 1; dirty = true; }
      function stat() {
        if (!dirty) return;
        dirty = false;
        record('sig.stat', { path: p, rx: rx, tx: tx, brx: brx, btx: btx }, 'debug');
        rx = {}; tx = {}; brx = btx = 0;
      }
      on(ws, 'open', function () { openedAt = now(); record('sig.open', { path: p, ms: openedAt - born }, 'info'); });
      on(ws, 'error', function () { record('sig.error', { path: p, opened: !!openedAt }, 'warn'); });
      on(ws, 'close', function (e) {
        try { clearInterval(statTimer); } catch (x) {}
        stat();
        var code = e && e.code || 0, okCode = code === 1000 || code === 1001 || code === 1005;
        record('sig.close', { path: p, code: code, reason: redact(clip(String((e && e.reason) || ''), 120)), clean: !!(e && e.wasClean), opened: !!openedAt, life: now() - (openedAt || born) }, okCode && openedAt ? 'info' : 'warn');
      });
      on(ws, 'message', function (e) {
        var s = e && e.data, t, m;
        if (typeof s !== 'string') { brx++; dirty = true; return; }
        t = typeOfMsg(s);
        bump(rx, t);
        // 服务器的拒绝 / 报错记全文（就是出错原因），令牌和密码打码
        if ((t === 'error' || t === 'denied') && s.length < 4000) {
          m = null;
          try { m = JSON.parse(s); } catch (x) {}
          record('sig.msg', { path: p, m: m || clip(s, 500) }, 'warn');
        }
      });
      try {
        var send = ws.send;
        if (typeof send === 'function') {
          ws.send = function (data) {
            // 先发（没连上时原生会抛异常，照常抛给调用方），发成了才计数
            var r = send.apply(this, arguments);
            try { if (typeof data === 'string') bump(tx, typeOfMsg(data)); else { btx++; dirty = true; } } catch (e) {}
            return r;
          };
        }
      } catch (e) {}
      try { statTimer = setInterval(function () { try { stat(); } catch (e) {} }, 30000); } catch (e) {}
    }

    // ---------- WebRTC ----------
    var pcSeq = 0;
    function maskAddr(a) {
      a = String(a || '');
      if (!a) return '';
      if (/\.local$/i.test(a)) return 'mdns';
      var p;
      if (a.indexOf(':') >= 0) { p = a.split(':'); return p.slice(0, 2).join(':') + ':*'; }
      p = a.split('.');
      return p.length === 4 ? p[0] + '.' + p[1] + '.*' : 'name';
    }
    function median(a) {
      if (!a.length) return null;
      var s = a.slice().sort(function (x, y) { return x - y; });
      return s[Math.floor(s.length / 2)];
    }
    function r1(v) { return v == null ? null : Math.round(v * 10) / 10; }
    function hookDc(ch, n) {
      var label = '';
      try { label = clip(String(ch.label || ''), 40); } catch (e) {}
      on(ch, 'open', function () { record('rtc.dc', { pc: n, label: label, ev: 'open' }, 'info'); });
      on(ch, 'close', function () { record('rtc.dc', { pc: n, label: label, ev: 'close' }, 'info'); });
      on(ch, 'error', function (e) {
        var msg = '';
        try { msg = e && e.error && e.error.message ? String(e.error.message) : ''; } catch (x) {}
        record('rtc.dc', { pc: n, label: label, ev: 'error', msg: clip(msg, 200) }, 'warn');
      });
    }
    function hookPc(pc, conf, getStats) {
      var n = ++pcSeq, born = now(), upAt = 0, changes = 0, done = false, failed = false, stalled = false, busy = false;
      var path = '', prev = null, streak = 0, fpsA = [], lossA = [], rttA = [], statTimer = 0;
      var urls = [], i, s, u;
      try {
        for (i = 0; conf && conf.iceServers && i < conf.iceServers.length && urls.length < 12; i++) {
          s = conf.iceServers[i]; u = s && (s.urls || s.url);
          if (typeof u === 'string') urls.push(redact(clip(u, 120)));
          else if (u && u.length) for (var k = 0; k < u.length && urls.length < 12; k++) urls.push(redact(clip(String(u[k]), 120)));
        }
      } catch (e) {}
      record('rtc.new', { pc: n, ice: urls, policy: (conf && conf.iceTransportPolicy) || 'all' }, 'info');

      function closed() { try { return pc.signalingState === 'closed' || pc.connectionState === 'closed'; } catch (e) { return true; } }
      function finish() {
        if (done) return;
        done = true;
        try { clearInterval(statTimer); } catch (e) {}
        var mn = function (a) { return a.length ? Math.min.apply(null, a) : null; }, mx = function (a) { return a.length ? Math.max.apply(null, a) : null; };
        record('rtc.summary', {
          pc: n, dur: Math.round((now() - born) / 1000), up: upAt ? Math.round((now() - upAt) / 1000) : 0, path: path, failed: failed, stalled: stalled,
          fps: { med: r1(median(fpsA)), min: r1(mn(fpsA)) }, loss: { med: r1(median(lossA)), max: r1(mx(lossA)) }, rtt: { med: median(rttA), max: mx(rttA) },
          states: changes, samples: fpsA.length
        }, 'info');
      }
      function state(kind, prop) {
        return function () {
          var v = '';
          try { v = pc[prop]; } catch (e) {}
          changes++;
          record('rtc.state', { pc: n, k: kind, v: v }, v === 'failed' ? 'warn' : 'info');
          if (kind === 'conn' || (kind === 'ice' && !('connectionState' in pc))) {
            if ((v === 'connected' || v === 'completed') && !upAt) upAt = now();
            if (v === 'failed' && !failed) { failed = true; fire('rtc.failed', { pc: n, path: path, up: !!upAt, after: now() - born }, '', null); }
            if (v === 'closed') finish();
          }
        };
      }
      on(pc, 'connectionstatechange', state('conn', 'connectionState'));
      on(pc, 'iceconnectionstatechange', state('ice', 'iceConnectionState'));
      on(pc, 'signalingstatechange', state('sig', 'signalingState'));
      on(pc, 'icegatheringstatechange', state('gather', 'iceGatheringState'));
      on(pc, 'icecandidate', function (e) {
        var c = e && e.candidate, m;
        if (!c || !c.candidate) return;
        // candidate:基础 分量 协议 优先级 地址 端口 typ 类型 …
        m = /^(?:a=)?candidate:\S+ \d+ (\S+) \d+ (\S+) (\d+) typ (\S+)/.exec(String(c.candidate));
        if (m) record('rtc.cand', { pc: n, type: m[4], proto: m[1].toLowerCase(), addr: maskAddr(m[2]), relayProto: c.relayProtocol || undefined }, 'debug');
      });
      on(pc, 'icecandidateerror', function (e) {
        record('rtc.canderr', { pc: n, url: redact(clip(String((e && e.url) || ''), 120)), code: e && e.errorCode, text: clip(String((e && e.errorText) || ''), 120) }, 'debug');
      });
      on(pc, 'datachannel', function (e) { if (e && e.channel) hookDc(e.channel, n); });
      on(pc, 'track', function (e) {
        var kind = '';
        try { kind = e.track.kind; } catch (x) {}
        record('rtc.track', { pc: n, kind: kind, streams: (e && e.streams && e.streams.length) || 0 }, 'info');
      });
      // 自己建的数据通道、主动关闭：只在这个实例上包一层，不动原型
      try {
        var cdc = pc.createDataChannel;
        if (typeof cdc === 'function') pc.createDataChannel = function () { var ch = cdc.apply(this, arguments); try { hookDc(ch, n); } catch (e) {} return ch; };
      } catch (e) {}
      try {
        var cls = pc.close;
        if (typeof cls === 'function') pc.close = function () { try { return cls.apply(this, arguments); } finally { try { finish(); } catch (e) {} } };
      } catch (e) {}

      function digest(rep) {
        var byId = {}, selId = '', pair = null, inb = null, lc, rc, d, t = now(), dt, dDec, dRcv, dLost, dPk, dFreeze, dBytes, fps, loss, rtt, cur;
        rep.forEach(function (r) {
          if (!r) return;
          byId[r.id] = r;
          if (r.type === 'transport' && r.selectedCandidatePairId) selId = r.selectedCandidatePairId;
          if (r.type === 'inbound-rtp' && (r.kind === 'video' || r.mediaType === 'video')) inb = r;
        });
        if (selId) pair = byId[selId] || null;
        if (!pair) rep.forEach(function (r) { if (!pair && r && r.type === 'candidate-pair' && (r.selected || (r.nominated && r.state === 'succeeded'))) pair = r; });
        d = { pc: n };
        if (pair) {
          lc = byId[pair.localCandidateId] || {}; rc = byId[pair.remoteCandidateId] || {};
          path = lc.candidateType === 'relay' || rc.candidateType === 'relay' ? 'relay' : 'direct';
          rtt = pair.currentRoundTripTime == null ? null : Math.round(pair.currentRoundTripTime * 1000);
          d.path = path; d.lt = lc.candidateType; d.rt = rc.candidateType; d.proto = lc.protocol; d.rtt = rtt;
          if (lc.relayProtocol) d.relayProto = lc.relayProtocol;
          if (rtt != null) rttA.push(rtt);
        }
        if (inb) {
          cur = { t: t, dec: inb.framesDecoded || 0, rcv: inb.framesReceived, lost: inb.packetsLost || 0, pk: inb.packetsReceived || 0, freeze: inb.freezeCount, bytes: inb.bytesReceived || 0,
            decT: inb.totalDecodeTime, proc: inb.totalProcessingDelay, jbd: inb.jitterBufferDelay, jbt: inb.jitterBufferTargetDelay, jbn: inb.jitterBufferEmittedCount,
            drop: inb.framesDropped, ifd: inb.totalInterFrameDelay, ifd2: inb.totalSquaredInterFrameDelay, keys: inb.keyFramesDecoded };
          fps = inb.framesPerSecond == null ? null : inb.framesPerSecond;
          if (prev) {
            dt = Math.max(1, t - prev.t) / 1000;
            dDec = cur.dec - prev.dec; dLost = Math.max(0, cur.lost - prev.lost); dPk = Math.max(0, cur.pk - prev.pk);
            dRcv = cur.rcv == null || prev.rcv == null ? null : cur.rcv - prev.rcv;
            dFreeze = cur.freeze == null || prev.freeze == null ? 0 : cur.freeze - prev.freeze;
            dBytes = cur.bytes - prev.bytes;
            fps = dDec / dt;
            loss = dLost + dPk > 0 ? (dLost * 100) / (dLost + dPk) : 0;
            d.loss = r1(loss); d.kbps = Math.round((dBytes * 8) / dt / 1000);
            if (dFreeze) d.freezes = dFreeze;
            fpsA.push(r1(fps)); lossA.push(r1(loss));
            // 这个采样区间内的数（上面那些大多是开连接以来的累计值，看不出“现在”）：
            // 每帧解码耗时、从收齐到解完的处理延迟、播放缓冲的实际值和目标值、帧间隔的均值和抖动、丢帧数
            (function () {
              var dv = function (k) { return cur[k] == null || prev[k] == null ? null : cur[k] - prev[k]; };
              var per = function (num, den) { return num == null || !den || den <= 0 ? undefined : r1((num / den) * 1000); };
              var dn = dv('jbn'), di = dv('ifd'), di2 = dv('ifd2'), mean;
              d.iDec = dDec; if (dRcv != null) d.iRcv = dRcv;
              if (dv('drop') != null) d.iDrop = dv('drop');
              if (dv('keys') != null) d.iKeys = dv('keys');
              d.decMs = per(dv('decT'), dDec); d.procMs = per(dv('proc'), dDec);
              d.jbNow = per(dv('jbd'), dn); d.jbTgt = per(dv('jbt'), dn);
              if (di != null && dDec > 0) {
                mean = di / dDec; d.gapMs = r1(mean * 1000);
                if (di2 != null) d.gapSd = r1(Math.sqrt(Math.max(0, di2 / dDec - mean * mean)) * 1000);
              }
            })();
            // 卡住的判定：帧率很低，而且不是“画面本来就没变”。
            // 画面不动时被控端每两秒才发一帧，浏览器把每一帧都算成一次“冻结”（帧间隔远大于平均值），
            // 所以冻结次数在涨不能单独当证据——线上 36 次 rtc.stall 里 30 次是这种误报。要同时有下面之一才算：
            //   收到了帧却一帧没解出来；收到的帧不少、解出来的不到一半；冻结的同时在丢包。
            // 页面在后台时浏览器会停掉解码，也不算。
            var rcvRate = dRcv == null ? 0 : dRcv / dt;
            var stuck = (dRcv != null && dRcv > 0 && dDec === 0) || (rcvRate >= 5 && dDec < dRcv * 0.5) || (dFreeze > 0 && loss >= 3);
            if (fps < 5 && stuck && !document.hidden) streak++; else streak = 0;
          }
          prev = cur;
          d.fps = r1(fps); d.w = inb.frameWidth; d.h = inb.frameHeight;
          d.codec = String((byId[inb.codecId] || {}).mimeType || '').replace(/^video\//i, '') || undefined;
          d.jit = inb.jitter == null ? undefined : Math.round(inb.jitter * 1000);
          d.jb = inb.jitterBufferEmittedCount ? Math.round((inb.jitterBufferDelay / inb.jitterBufferEmittedCount) * 1000) : undefined;
          d.freeze = inb.freezeCount; d.lost = inb.packetsLost; d.nack = inb.nackCount; d.pli = inb.pliCount; d.dec = inb.framesDecoded; d.drop = inb.framesDropped;
          if (inb.powerEfficientDecoder != null) d.hw = !!inb.powerEfficientDecoder;
          if (inb.decoderImplementation) d.impl = clip(String(inb.decoderImplementation), 40);
        }
        record('rtc.stat', d, 'debug');
        if (fpsA.length > 720) { fpsA = fpsA.slice(-360); lossA = lossA.slice(-360); }
        if (rttA.length > 720) rttA = rttA.slice(-360);
        // 一条连接只报一次，免得对着一块不动的屏幕反复上传
        if (streak >= 3 && !stalled) { stalled = true; fire('rtc.stall', { pc: n, path: path, fps: r1(fps), samples: streak }, '', null); }
      }
      function sample() {
        if (done) return;
        if (closed()) return finish();
        var up = false, p;
        try { up = 'connectionState' in pc ? pc.connectionState === 'connected' : (pc.iceConnectionState === 'connected' || pc.iceConnectionState === 'completed'); } catch (e) {}
        if (!up) { streak = 0; prev = null; return; }
        if (busy || typeof getStats !== 'function') return;
        busy = true;
        try { p = getStats.call(pc); } catch (e) { busy = false; return; }
        if (!p || typeof p.then !== 'function') { busy = false; return; }
        p.then(function (rep) { busy = false; try { if (!done && rep && rep.forEach) digest(rep); } catch (e) {} }, function () { busy = false; });
      }
      // 定时采样：连接关掉（主动 close 或状态变成 closed）就停表
      try { statTimer = setInterval(function () { try { sample(); } catch (e) {} }, 10000); } catch (e) {}
    }

    // 只拦“构造”：Proxy 把其余一切（原型、静态方法、instanceof、不带 new 调用时报错）原样转给原生类
    function wrapCtor(name, hook) {
      try {
        var Orig = W[name];
        if (typeof Orig !== 'function' || typeof Proxy !== 'function' || typeof Reflect !== 'object' || !Reflect.construct) return null;
        var P = new Proxy(Orig, {
          construct: function (target, args, newTarget) {
            var o = Reflect.construct(target, args, newTarget);
            try { hook(o, args, target); } catch (e) {}
            return o;
          }
        });
        W[name] = P;
        // 赋值没生效（只读属性）就算了
        return W[name] === P ? { orig: Orig, proxy: P } : null;
      } catch (e) { return null; }
    }
    wrapCtor('WebSocket', function (ws, args) { hookWs(ws, args[0]); });
    (function () {
      var hook = function (pc, args, target) {
        var gs = null;
        try { gs = target.prototype.getStats; } catch (e) {}
        hookPc(pc, args[0], gs);
      };
      var same = false;
      try { same = !!W.RTCPeerConnection && W.webkitRTCPeerConnection === W.RTCPeerConnection; } catch (e) {}
      var w = wrapCtor('RTCPeerConnection', hook);
      // 老 Safari 的别名：指向同一个类的话一起换掉；只有带前缀的那个就包它
      try {
        if (w && same) W.webkitRTCPeerConnection = w.proxy;
        else if (!w && !W.RTCPeerConnection && W.webkitRTCPeerConnection) wrapCtor('webkitRTCPeerConnection', hook);
      } catch (e) {}
    })();

    // ---------- fetch ----------
    try {
      if (origFetch) {
        var httpFails = 0;
        var wrapped = function fetch(input, init) {
          var t0 = now(), url = '', p;
          try { url = typeof input === 'string' ? input : (input && (input.url || input.href)) || String(input); } catch (e) {}
          p = origFetch.apply(this === undefined || this === null ? W : this, arguments);
          try {
            if (p && typeof p.then === 'function' && !/\/api\/telemetry(\?|$)/.test(url)) {
              var note = function (status, err) {
                try {
                  if (httpFails >= 60) return;
                  var pth = pathOf(url), k = 'h:' + pth + '|' + status;
                  if (!errOnce(k)) return;
                  httpFails++;
                  record('http.fail', { path: clip(pth, 200), host: hostOf(url) || undefined, status: status, ms: now() - t0, err: err || undefined, method: (init && init.method) || undefined }, 'warn');
                } catch (e) {}
              };
              // 不改调用方拿到的那个 Promise：另接一支只读的
              p.then(function (r) { if (r && r.status >= 500) note(r.status, ''); }, function (e) {
                if (e && e.name === 'AbortError') return;
                note(0, clip(String((e && e.message) || e), 200));
              });
            }
          } catch (e2) {}
          return p;
        };
        W.fetch = wrapped;
      }
    } catch (e) {}

    // ---------- 页面生命周期 ----------
    function pageLoad() {
      try {
        setTimeout(function () {
          var d = { geo: geoLast = geoNow() }, pf = W.performance, e;
          try {
            e = pf && pf.getEntriesByType && pf.getEntriesByType('navigation')[0];
            if (e) { d.nav = e.type; d.ms = Math.round(e.loadEventStart || e.domContentLoadedEventEnd || 0); d.dcl = Math.round(e.domContentLoadedEventEnd || 0); d.ttfb = Math.round(e.responseStart || 0); }
            else if (pf && pf.timing) { d.nav = ['navigate', 'reload', 'back_forward'][pf.navigation && pf.navigation.type] || ''; d.ms = pf.timing.loadEventStart - pf.timing.navigationStart; }
          } catch (x) {}
          d.build = build;
          record('page.load', d, 'info');
          // 第一批尽快发：带着环境指纹
          schedule(3000);
        }, 0);
      } catch (e) {}
    }
    try {
      if (doc && doc.readyState === 'complete') pageLoad(); else on(W, 'load', pageLoad);
    } catch (e) {}

    // ---------- 对外接口 ----------
    return {
      build: build,
      cid: cid,
      src: src,
      env: env,
      cfg: cfg,
      log: function (ev, d, lvl) { log(ev, d, lvl); },
      debug: function (ev, d) { log(ev, d, 'debug'); },
      warn: function (ev, d) { log(ev, d, 'warn'); },
      error: function (ev, d) { log(ev, d, 'error'); },
      session: function (s) { try { sid = s ? clip(String(s), 80) : null; } catch (e) { sid = null; } },
      state: function (name, fn) { try { if (typeof fn === 'function') states[String(name).slice(0, 24)] = fn; else delete states[String(name)]; } catch (e) {} },
      snap: function (reason) { try { snap(reason, false); } catch (e) {} },
      incident: function (trigger, d, note) { try { return incident(trigger, d, note) || ''; } catch (e) { return ''; } },
      report: function (note) { try { return report(note) || ''; } catch (e) { return ''; } },
      flush: function () { try { holdUntil = 0; flush(false); } catch (e) {} },
      // 调试用：看一眼环形缓冲（副本）
      dump: function () { try { return ring.slice(); } catch (e) { return []; } }
    };
  }
})();
