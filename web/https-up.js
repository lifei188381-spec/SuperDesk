// 网页控制台从 http:// 打开时，自动换到同一台服务器、同一个端口的 https://。
//
// 为什么：浏览器只在安全上下文（https://）里提供 WebCodecs，http:// 下 VideoDecoder 根本不存在，
// 真彩（4:4:4）、WebCodecs 硬解 H.265 都用不了，开关上只能写“缺少接口”。服务器同一个端口上本来就同时开着 https。
//
// 本机存储是按“协议 + 主机 + 端口”分开的：换到 https 后登录令牌（sd_token）、控制端身份密钥（sd_ck）、各种设置都不在了，
// 要重新登录、被锁定的设备还会把它当成新的控制端。所以先把 http 这边的 sd_* 带过去：
//   http 页面把它们序列化后和一串同样长的随机数逐字节异或（一次性密钥），密文交给服务器换一个取件码（/api/handoff），
//   然后跳到 https://…#sdh=取件码.密钥。https 页面同步取回密文、异或还原，只补上自己还没有的键，再把 # 后面这段抹掉。
//   密钥只在地址 # 后面，不会发给服务器，所以服务器拿到的是看不懂的密文（身份密钥不会经服务器泄露）；取件码 60 秒内有效、取一次就删。
//
// 不换的情况：已经是 https、在 iframe 里、本机 / IP 地址（证书对不上）、装成了应用（独立窗口）、
// 这次打开里已经试过一次没成功（sessionStorage 的 sd_nohttps），https 那边连不上（证书不对、端口没开 https）。
// 这个文件要兼容老浏览器：只用 ES5。
(function () {
  var L = location, D = document.documentElement;
  function b64(u8) { var s = '', i; for (i = 0; i < u8.length; i++) s += String.fromCharCode(u8[i]); return btoa(s); }
  function unb64(s) { var b = atob(s), u = new Uint8Array(b.length), i; for (i = 0; i < b.length; i++) u[i] = b.charCodeAt(i); return u; }
  function xor(a, k) { var o = new Uint8Array(a.length), i; for (i = 0; i < a.length; i++) o[i] = a[i] ^ k[i]; return o; }

  // ---------- https 这边：接收 ----------
  if (L.protocol === 'https:' && /^#sdh=/.test(L.hash)) {
    var q = L.hash.slice(1).split('&'), code = '', key = '', rest = '';
    q.forEach(function (p) {
      if (p.indexOf('sdh=') === 0) { var v = p.slice(4).split('.'); code = v[0] || ''; key = v[1] || ''; }
      else if (p.indexOf('r=') === 0) { try { rest = decodeURIComponent(p.slice(2)); } catch (e) {} }
    });
    var n = 0, why = '';
    try {
      // 同步请求：控制台的脚本紧接着就要读 sd_token，必须先写好
      var x = new XMLHttpRequest();
      x.open('POST', '/api/handoff/take', false);
      x.setRequestHeader('Content-Type', 'application/json');
      x.send(JSON.stringify({ code: code }));
      if (x.status !== 200) throw new Error('取件 ' + x.status);
      var k = unb64(key.replace(/-/g, '+').replace(/_/g, '/')), c = unb64(JSON.parse(x.responseText).d);
      if (k.length !== c.length) throw new Error('长度不对');
      var items = JSON.parse(new TextDecoder().decode(xor(c, k)));
      Object.keys(items).forEach(function (name) {
        if (!/^sd_/.test(name) || typeof items[name] !== 'string') return;
        if (localStorage.getItem(name) === null) { localStorage.setItem(name, items[name]); n++; }
      });
    } catch (e) { why = String((e && e.message) || e); }
    try { history.replaceState(null, '', L.pathname + L.search + (rest ? '#' + rest : '')); } catch (e) {}
    try { sessionStorage.setItem('sd_https_moved', JSON.stringify({ n: n, why: why })); } catch (e) {}
    return;
  }

  // ---------- http 这边：带上存储跳过去 ----------
  if (L.protocol !== 'http:' || window.top !== window) return;
  var host = L.hostname;
  if (host === 'localhost' || /^[\d.]+$/.test(host) || host.indexOf(':') >= 0 || /\.(localhost|local|test)$/.test(host)) return;
  try { if (window.matchMedia && matchMedia('(display-mode: standalone)').matches) return; } catch (e) {}
  try { if (sessionStorage.getItem('sd_nohttps')) return; } catch (e) { return; }
  if (!window.fetch || !window.Uint8Array || !window.TextEncoder || !window.crypto || !crypto.getRandomValues) return;

  var target = 'https://' + L.host, done = false;
  // 决定之前先别把控制台露出来（最多等几秒），免得闪一下又跳走
  D.style.visibility = 'hidden';
  var timer = setTimeout(function () { stay('timeout'); }, 4000);
  function stay(why) {
    if (done) return;
    done = true;
    clearTimeout(timer);
    try { sessionStorage.setItem('sd_nohttps', why || '1'); } catch (e) {}
    D.style.visibility = '';
  }
  // 证书不对、https 没开时这一步就失败（no-cors 只看连不连得上）
  fetch(target + '/api/version', { mode: 'no-cors', cache: 'no-store' }).then(function () {
    var items = {}, i, name, v;
    for (i = 0; i < localStorage.length; i++) {
      name = localStorage.key(i);
      v = localStorage.getItem(name);
      if (/^sd_/.test(name) && v !== null && v.length <= 16384) items[name] = v;
    }
    var plain = new TextEncoder().encode(JSON.stringify(items)), pad = new Uint8Array(plain.length);
    for (i = 0; i < pad.length; i += 65536) crypto.getRandomValues(pad.subarray(i, Math.min(i + 65536, pad.length)));
    return fetch('/api/handoff', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ d: b64(xor(plain, pad)) }) })
      .then(function (r) { if (!r.ok) throw new Error('handoff ' + r.status); return r.json(); })
      .then(function (j) {
        if (done || !j || !/^[a-f0-9]{32}$/.test(j.code)) throw new Error('bad code');
        done = true;
        clearTimeout(timer);
        var key = b64(pad).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
        L.replace(target + L.pathname + L.search + '#sdh=' + j.code + '.' + key + (L.hash.length > 1 ? '&r=' + encodeURIComponent(L.hash.slice(1)) : ''));
      });
  }).catch(function (e) { stay(String((e && e.message) || e).slice(0, 60)); });
})();
