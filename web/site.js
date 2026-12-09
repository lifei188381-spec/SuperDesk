// SuperDesk 品牌主页（index.html）与下载页（download.html）共用的脚本。
// 纯原生、无依赖、经典脚本（defer 加载）。只做五件事：顶栏与滚动显现、主页的鼠标与滚动动效、读安装包清单、认出访问者的系统、下载页的页签与复制。
// 老浏览器（不支持 CSS 变量）在页面头部就被送去 get.html 了，这里可以放心用 ES2017。
// 任何一步出错都不能让页面空着：清单读不到时保留 HTML 里写好的降级内容。
(function () {
  'use strict';

  var doc = document, root = doc.documentElement;
  var PAGE = (doc.body && doc.body.getAttribute('data-page')) || 'home';
  var LOCAL = /^(localhost|127\.0\.0\.1|\[::1\])$/.test(location.hostname);
  var QS = location.search;
  function qs(name) { var m = new RegExp('[?&]' + name + '=([^&#]*)').exec(QS); return m ? decodeURIComponent(m[1]) : ''; }
  function $(id) { return doc.getElementById(id); }
  function all(sel, el) { return Array.prototype.slice.call((el || doc).querySelectorAll(sel)); }
  // 飞行记录仪由别的脚本提供，可能没有：有就记一笔，没有就算了
  function tele(ev, d) { try { if (window.SDT && SDT.log) SDT.log(ev, d); } catch (e) {} }

  // ---------- 拼 DOM 的小工具（清单里的字符串一律走 textContent，不拼 HTML） ----------
  var SVGNS = 'http://www.w3.org/2000/svg';
  function icon(name, cls) {
    var s = doc.createElementNS(SVGNS, 'svg'), u = doc.createElementNS(SVGNS, 'use');
    s.setAttribute('class', 'ic' + (cls ? ' ' + cls : ''));
    s.setAttribute('aria-hidden', 'true');
    u.setAttribute('href', 'site/icons.svg#i-' + name);
    s.appendChild(u);
    return s;
  }
  function h(tag, attrs, kids) {
    var el = doc.createElement(tag), k;
    for (k in attrs || {}) {
      if (attrs[k] == null || attrs[k] === false) continue;
      if (k === 'class') el.className = attrs[k];
      else if (k === 'text') el.textContent = attrs[k];
      else if (k.slice(0, 2) === 'on') el.addEventListener(k.slice(2), attrs[k]);
      else el.setAttribute(k, attrs[k] === true ? '' : attrs[k]);
    }
    (kids || []).forEach(function (c) { if (c != null && c !== false) el.appendChild(typeof c === 'string' ? doc.createTextNode(c) : c); });
    return el;
  }
  function fill(el, kids) { if (!el) return; while (el.firstChild) el.removeChild(el.firstChild); kids.forEach(function (c) { if (c != null && c !== false) el.appendChild(typeof c === 'string' ? doc.createTextNode(c) : c); }); }

  // ---------- 顶栏：滚动后加毛玻璃底；手机上的折叠菜单 ----------
  var nav = $('nav'), toggle = $('nav-toggle');
  function onScroll() { if (nav) nav.classList.toggle('scrolled', (window.pageYOffset || root.scrollTop) > 8); }
  window.addEventListener('scroll', onScroll, { passive: true });
  onScroll();
  function setMenu(open) {
    if (!nav || !toggle) return;
    nav.classList.toggle('open', open);
    toggle.setAttribute('aria-expanded', open ? 'true' : 'false');
    toggle.setAttribute('aria-label', open ? '收起菜单' : '打开菜单');
  }
  if (toggle) {
    toggle.addEventListener('click', function () { setMenu(!nav.classList.contains('open')); });
    all('#nav-links a').forEach(function (a) { a.addEventListener('click', function () { setMenu(false); }); });
    doc.addEventListener('keydown', function (e) { if (e.key === 'Escape' && nav.classList.contains('open')) { setMenu(false); toggle.focus(); } });
    doc.addEventListener('click', function (e) { if (nav.classList.contains('open') && !nav.contains(e.target)) setMenu(false); });
  }

  // ---------- 进入视口的轻微显现；主页顶栏跟着滚动标出当前分区 ----------
  var reveals = all('.reveal');
  if ('IntersectionObserver' in window) {
    var io = new IntersectionObserver(function (es) {
      // 进出都有动画：进来加 in；出去摘掉，从上边出去的再标 up（样式里按反方向收走，往回滚时从上面落回来）
      es.forEach(function (e) {
        var c = e.target.classList;
        if (e.isIntersecting) { c.add('in'); c.remove('up'); }
        else { c.remove('in'); if (e.boundingClientRect.top < 0) c.add('up'); else c.remove('up'); }
      });
    }, { rootMargin: '-64px 0px -7% 0px', threshold: 0.04 });
    reveals.forEach(function (el) { io.observe(el); });
    // 保险：标签页在后台、打印预览等情况下观察器可能迟迟不触发，别让内容一直藏着
    setTimeout(function () { reveals.forEach(function (el) { var r = el.getBoundingClientRect(); if (r.top < window.innerHeight) el.classList.add('in'); }); }, 1500);

    var links = {};
    all('#nav-links a[href^="#"]').forEach(function (a) { links[a.getAttribute('href').slice(1)] = a; });
    var ids = Object.keys(links);
    if (ids.length) {
      var spy = new IntersectionObserver(function (es) {
        es.forEach(function (e) {
          if (!e.isIntersecting) return;
          ids.forEach(function (id) { if (id === e.target.id) links[id].setAttribute('aria-current', 'true'); else links[id].removeAttribute('aria-current'); });
        });
      }, { rootMargin: '-45% 0px -50% 0px' });
      ids.forEach(function (id) { var s = $(id); if (s) spy.observe(s); });
      // 回到首屏时不标任何一项
      var top = $('top');
      if (top) new IntersectionObserver(function (es) { if (es[0].isIntersecting) ids.forEach(function (id) { links[id].removeAttribute('aria-current'); }); }, { rootMargin: '-45% 0px -50% 0px' }).observe(top);
    }
  } else {
    reveals.forEach(function (el) { el.classList.add('in'); });
  }

  // ---------- 主页动效：鼠标光斑、卡片高光、滚动视差、分区翻入 ----------
  // 全部只改 transform / opacity，统一在一个 requestAnimationFrame 里写；滚动时不读布局（位置在尺寸变化时量好存着）。
  // 没有鼠标的设备不出光斑；prefers-reduced-motion 下只留静态的背景装饰和卡片高光。
  (function () {
    if (PAGE !== 'home') return;
    var mq = function (q) { try { return !!(window.matchMedia && matchMedia(q).matches); } catch (e) { return false; } };
    var reduce = mq('(prefers-reduced-motion: reduce)');

    // 各分区背后的装饰：两团光 + 一只大风车（符号 #fx-mill 在 index.html 里）
    var secs = all('main > .sec').map(function (el, i) {
      var o1 = h('i', { class: 'o1' }), o2 = h('i', { class: 'o2' });
      var mill = doc.createElementNS(SVGNS, 'svg'), use = doc.createElementNS(SVGNS, 'use');
      mill.setAttribute('viewBox', '-40 -40 80 80');
      use.setAttribute('href', '#fx-mill');
      mill.appendChild(use);
      // 视差的几层：最远的点阵和大号编号走得最慢，光团居中，近处的几块小碎片走得比内容还快
      var grid = h('u', { class: 'grid' }), num = h('em', { class: 'num' });
      num.textContent = ('0' + (i + 1)).slice(-2);
      var fx = h('div', { class: 'sec-fx' + (i % 2 ? ' alt' : ''), 'aria-hidden': 'true' }, [grid, o1, o2, mill, num]);
      el.insertBefore(fx, el.firstChild);
      return { el: el, fx: fx, o1: o1, o2: o2, mill: mill, grid: grid, num: num, fl: [], head: el.querySelector('.sec-head'), headY: 0, cols: [],
        wrap: el.querySelector('.wrap'), dir: i % 2 ? -1 : 1, top: 0, h: 0, tilted: false };
    });

    // 卡片高光：把鼠标在卡片里的位置写成 --mx / --my，样式里的径向渐变跟着走
    var px = 0, py = 0, tx = 0, ty = 0, sx = 0, sy = 0, hx = 0, hy = 0, spotOn = false;
    var spot = null, raf = 0;
    function kick() { if (!raf && !reduce) raf = requestAnimationFrame(tick); }
    doc.addEventListener('pointermove', function (e) {
      if (e.pointerType && e.pointerType !== 'mouse') return;      // 触屏、手写笔不算
      var g = e.target && e.target.closest ? e.target.closest('.glow') : null;
      if (g) { var r = g.getBoundingClientRect(); g.style.setProperty('--mx', (e.clientX - r.left).toFixed(0) + 'px'); g.style.setProperty('--my', (e.clientY - r.top).toFixed(0) + 'px'); }
      if (reduce || !spot) return;
      tx = e.clientX; ty = e.clientY;
      px = e.clientX / window.innerWidth * 2 - 1; py = e.clientY / window.innerHeight * 2 - 1;
      if (!spotOn) { spotOn = true; sx = tx; sy = ty; spot.classList.add('on'); }   // 第一次出现直接落在鼠标下，不从角落飞过来
      kick();
    }, { passive: true });
    if (reduce) return;

    spot = h('div', { class: 'fx-spot', 'aria-hidden': 'true' });
    var bar = h('div', { class: 'fx-bar', 'aria-hidden': 'true' });
    doc.body.appendChild(spot); doc.body.appendChild(bar);
    function spotOff() { spotOn = false; spot.classList.remove('on'); }
    root.addEventListener('mouseleave', spotOff);
    window.addEventListener('blur', spotOff);

    var heroText = all('#top .pill, #top h1, #top .lead');
    var hero = $('top'), heroBg = hero && hero.querySelector('.hero-bg'), scene = hero && hero.querySelector('.scene');
    var win = scene && scene.querySelector('.dev-win'), phone = scene && scene.querySelector('.dev-phone'), glow = scene && scene.querySelector('.scene-glow');
    var vh = 0, docH = 1, heroH = 0, sceneTop = 0, sceneH = 0, wide = false;
    function pageTop(el) { return el.getBoundingClientRect().top + (window.pageYOffset || 0); }
    function measure() {
      vh = window.innerHeight;
      docH = Math.max(1, root.scrollHeight - vh);
      heroH = hero ? hero.offsetHeight : 0;
      if (scene) { sceneTop = pageTop(scene); sceneH = scene.offsetHeight; }
      // 整块内容的翻入只给宽屏 + 鼠标：手机上滚动是惯性的，脚本跟着改大块内容会发涩
      wide = mq('(min-width: 900px) and (hover: hover) and (pointer: fine)');
      secs.forEach(function (s) {
        if (s.tilted) { s.wrap.style.transform = ''; s.tilted = false; }   // 量的时候不能带着变形
        s.top = pageTop(s.el); s.h = s.el.offsetHeight;
        // 并排的卡片：记下每张在第几列、这一排在页面上的位置（滚动时各列错开一点速度）
        s.cols.forEach(function (c) { c.el.style.translate = ''; });
        s.cols = [];
        if (wide) all('.tri, .pgrid, .steps', s.el).forEach(function (g) {
          var kids = [].slice.call(g.children), xs = [];
          kids.forEach(function (k) { if (xs.indexOf(k.offsetLeft) < 0) xs.push(k.offsetLeft); });
          if (xs.length < 2) return;
          xs.sort(function (a, b) { return a - b; });
          var gm = pageTop(g) + g.offsetHeight / 2;
          kids.forEach(function (k) { s.cols.push({ el: k, col: xs.indexOf(k.offsetLeft), mid: gm }); });
        });
        if (s.head) { s.head.style.translate = ''; s.headY = pageTop(s.head) + s.head.offsetHeight / 2; }
        // 漂浮的碎片：按分区高度每隔半屏左右放一个，左右交替、远近交替。
        // k 是和内容的速度差：正数走得比内容慢（远），负数走得比内容快（近）
        var n = wide ? Math.max(3, Math.round(s.h / 420)) : 0;
        if (s.fl.length !== n) {
          s.fl.forEach(function (f) { s.fx.removeChild(f.el); });
          s.fl = [];
          for (var j = 0; j < n; j++) {
            var kind = FL[(j + s.el.id.length) % FL.length], b = h('b', { class: 'fl ' + kind.c });
            b.style.top = ((j + 0.5) / n * 100).toFixed(1) + '%';
            b.style[(j % 2) ^ (s.dir < 0) ? 'left' : 'right'] = (2 + (j * 37 % 9)) + '%';
            s.fx.appendChild(b);
            s.fl.push({ el: b, y: (j + 0.5) / n, k: kind.k, rot: kind.r });
          }
        }
      });
      kick();
    }
    function clamp(v) { return v < 0 ? 0 : v > 1 ? 1 : v; }
    var FL = [{ c: 'ring', k: 0.72, r: 0 }, { c: 'sq', k: -1.0, r: 0.2 }, { c: 'dot', k: -1.7, r: 0 }, { c: 'bar', k: 0.6, r: -0.1 }, { c: 'sq2', k: -0.8, r: -0.18 }];
    function t3(x, y) { return 'translate3d(' + x.toFixed(1) + 'px,' + y.toFixed(1) + 'px,0)'; }

    function tick() {
      raf = 0;
      var y = window.pageYOffset || root.scrollTop || 0, again = false;
      // 光斑慢半拍跟上鼠标
      if (spotOn) {
        sx += (tx - sx) * 0.16; sy += (ty - sy) * 0.16;
        if (Math.abs(tx - sx) + Math.abs(ty - sy) > 0.4) again = true;
        spot.style.transform = t3(sx, sy);
      }
      hx += (px - hx) * 0.07; hy += (py - hy) * 0.07;
      if (Math.abs(px - hx) + Math.abs(py - hy) > 0.003) again = true;
      bar.style.transform = 'scaleX(' + clamp(y / docH).toFixed(4) + ')';
      // 首屏：背景光晕走得比内容慢；手机和窗口一前一后，跟着鼠标和滚动错开
      if (hero && y < heroH + 100) {
        if (heroBg) heroBg.style.transform = t3(hx * 22, y * 0.45 + hy * 14);
        // 首屏文字分三层：越靠上的走得越快，滚走时一层层拉开
        for (var q = 0; q < heroText.length; q++) heroText[q].style.translate = '0 ' + (-y * (0.5 - q * 0.16)).toFixed(1) + 'px';
        if (scene) {
          var sp = clamp((y + vh - sceneTop) / (vh + sceneH)) - 0.5;
          if (win) win.style.transform = t3(-hx * 9, -hy * 6 + sp * 120);
          if (phone) phone.style.transform = t3(hx * 16, hy * 10 - sp * 320);
          if (glow) glow.style.transform = t3(hx * 26, hy * 16 + sp * 260);
        }
      }
      // 各分区：背景的光团错速平移、风车随滚动转；内容从略微后仰的位置翻平
      for (var i = 0; i < secs.length; i++) {
        var s = secs[i], rel = y + vh - s.top;
        if (rel < -120 || y > s.top + s.h + 120) {
          if (s.tilted) { s.wrap.style.transform = ''; s.tilted = false; }   // 跳转离开时别留着半截变形
          continue;
        }
        var t = clamp(rel / (vh + s.h)) - 0.5;
        s.o1.style.transform = t3(0, t * 700);
        s.o2.style.transform = t3(0, -t * 480);
        s.mill.style.transform = t3(0, t * 820) + ' rotate(' + (t * 280 * s.dir).toFixed(1) + 'deg)';
        // 下面几层按“和内容的速度差”来算（滚多少、差多少），不是按整个分区的进度：分区很高时也看得出来
        var mid = y + vh / 2, r = y - s.top;
        // 点阵是周期图案：走内容 45% 的速度，位移对一格取余就行，不用铺一张巨大的层
        s.grid.style.transform = t3(0, ((r * 0.68) % 30 + 30) % 30 - 30);
        // 大号编号：只有内容一半的速度，滚动时明显落在后面
        s.num.style.transform = t3(0, Math.max(-200, Math.min(s.h * 0.7, (r + vh * 0.5) * 0.64)));
        for (var j = 0; j < s.fl.length; j++) {
          var f = s.fl[j], d = mid - (s.top + f.y * s.h);
          if (d > vh * 1.5 || d < -vh * 1.5) continue;
          f.el.style.transform = t3(0, d * f.k) + (f.rot ? ' rotate(' + (d * f.rot).toFixed(1) + 'deg)' : '');
        }
        // 标题和并排的卡片（用 translate 属性，不和显现动画的 transform 打架）：
        // 在屏幕中线时归位；标题略快，卡片越靠右的列落后越多，滚过时像台阶一样依次到位
        if (s.head) { var hd = (s.headY - mid) / vh; s.head.style.translate = '0 ' + (Math.max(-1, Math.min(1, hd)) * 110).toFixed(1) + 'px'; }
        for (var j2 = 0; j2 < s.cols.length; j2++) {
          var c = s.cols[j2], cd = Math.max(-1, Math.min(1, (c.mid - mid) / vh));
          c.el.style.translate = '0 ' + (cd * c.col * 110).toFixed(1) + 'px';
        }
        if (!wide || !s.wrap) continue;
        // 靠近页尾的分区滚不满 0.8 屏：按它实际能滚到的距离算，保证到底时一定翻平
        var e = clamp(rel / Math.max(1, Math.min(vh * 0.8, docH + vh - s.top))), k = (1 - e) * (1 - e);
        if (e < 1) {
          s.wrap.style.transform = 'perspective(1400px) ' + t3(0, k * 130) + ' rotateX(' + (k * 15).toFixed(2) + 'deg) scale(' + (1 - k * 0.075).toFixed(4) + ')';
          s.tilted = true;
        } else if (s.tilted) { s.wrap.style.transform = ''; s.tilted = false; }
      }
      if (again) kick();
    }
    window.addEventListener('scroll', kick, { passive: true });
    window.addEventListener('resize', measure);
    window.addEventListener('load', measure);
    // 下载卡片读到清单后会变高、字体加载后也会挪位置：整页高度一变就重量
    if ('ResizeObserver' in window) new ResizeObserver(measure).observe(doc.body);
    measure();
  })();

  // ---------- 安装包清单 ----------
  // 平台 key 与 native/scripts/release.sh 生成的 releases/latest.json 一致（get.html、install.ps1 用的也是这一套）
  var ORDER = ['macos-aarch64', 'macos-x86_64', 'windows-x86_64', 'windows7-x86_64', 'windows7-x86', 'linux-x86_64', 'linux-aarch64'];
  var NAMES = {
    'macos-aarch64': 'macOS（Apple 芯片）',
    'macos-x86_64': 'macOS（Intel 芯片）',
    'windows-x86_64': 'Windows 10 / 11（64 位）',
    'windows7-x86_64': 'Windows 7 / 8（64 位）',
    'windows7-x86': 'Windows 7 / 8（32 位）',
    'linux-x86_64': 'Linux 服务器版（x86_64）',
    'linux-aarch64': 'Linux 服务器版（ARM64）'
  };
  var SHORT = { 'macos-aarch64': 'macOS · Apple 芯片', 'macos-x86_64': 'macOS · Intel 芯片', 'windows-x86_64': 'Windows 10 / 11', 'windows7-x86_64': 'Windows 7 / 8 · 64 位', 'windows7-x86': 'Windows 7 / 8 · 32 位', 'linux-x86_64': 'Linux 服务器 · x86_64', 'linux-aarch64': 'Linux 服务器 · ARM64' };
  function isLegacy(k) { return k.indexOf('windows7') === 0; }
  function isLinux(k) { return k.indexOf('linux') === 0; }
  // 不认识的平台给个中性的下载图标，不再一律当成 Mac
  function osIcon(k) { return k.indexOf('windows') === 0 ? 'windows' : k.indexOf('macos') === 0 ? 'apple' : isLinux(k) ? 'linux' : 'download'; }
  // Linux 服务器版不是点开就装的安装包：给一行命令（web/install.sh），装成系统服务
  function linuxCmd() { var base = location.protocol + '//' + location.host; return 'curl -fsSL ' + base + '/install.sh | sudo sh -s -- --server ' + base.replace(/^http/, 'ws'); }
  function fmtSize(n) { n = +n; return n > 0 ? (n / 1048576).toFixed(1) + ' MB' : ''; }
  function fmtDate(s) { var m = /^(\d{4})-(\d{1,2})-(\d{1,2})/.exec(s || ''); return m ? m[1] + ' 年 ' + (+m[2]) + ' 月 ' + (+m[3]) + ' 日' : (s || ''); }
  // 清单里的文件名只认最后一段，链接固定指向本站的 releases/：不让清单把下载指到别处
  function pkgs(m) {
    var files = (m && m.files) || {}, out = [];
    var keys = ORDER.concat(Object.keys(files).filter(function (k) { return ORDER.indexOf(k) < 0; }));
    keys.forEach(function (k) {
      var f = files[k];
      if (!f || !f.install) return;
      var file = String(f.install).split('/').pop();
      out.push({ key: k, name: NAMES[k] || f.label || k, short: SHORT[k] || f.label || k, file: file, size: fmtSize(f.size), url: 'releases/' + encodeURIComponent(file), legacy: isLegacy(k), linux: isLinux(k) });
    });
    return out;
  }
  // 本地预览用的示例清单：只在 localhost / 127.0.0.1 下、带 ?mock=1 时生效（mock=empty 模拟“还没有安装包”，mock=fail 模拟读不到）
  var MOCK = { version: '0.12.56', date: '2026-12-04', files: {
    'macos-aarch64': { install: 'SuperDesk-0.12.56-mac-arm64.dmg', size: 19794113 },
    'windows-x86_64': { install: 'SuperDesk-0.12.56-win-x64.exe', size: 23466496 },
    'windows7-x86_64': { install: 'SuperDesk-0.12.56-win7-x64.exe', size: 15127552 },
    'windows7-x86': { install: 'SuperDesk-0.12.56-win7-x86.exe', size: 12343296 },
    'linux-x86_64': { install: 'SuperDesk-0.12.56-linux-x64', size: 9437184 },
    'linux-aarch64': { install: 'SuperDesk-0.12.56-linux-arm64', size: 8912896 }
  } };
  function loadManifest() {
    var mock = LOCAL ? qs('mock') : '';
    if (mock === '1') return new Promise(function (ok) { setTimeout(function () { ok(MOCK); }, 250); });
    if (mock === 'empty') return Promise.resolve({ version: '0.12.56', date: '2026-12-04', files: {} });
    if (mock === 'fail') return new Promise(function (ok, no) { setTimeout(function () { no(new Error('mock')); }, 400); });
    return fetch('releases/latest.json?t=' + Date.now(), { cache: 'no-store' }).then(function (r) {
      if (!r.ok) throw new Error('HTTP ' + r.status);
      return r.json();
    }).then(function (m) {
      if (!m || typeof m !== 'object' || !m.version) throw new Error('清单格式不对');
      return m;
    });
  }

  // ---------- 认出访问者的系统 ----------
  // os: mac / win / win7 / ios / android / linux / ''；arch: arm / x86 / ''（不知道）；bits: 64 / 32 / ''
  function sniff() {
    var ua = navigator.userAgent || '', p = { os: '', arch: '', bits: '', mobile: false, ios: false };
    var uad = navigator.userAgentData;
    if (/Android/i.test(ua)) { p.os = 'android'; p.mobile = true; }
    else if (/iPhone|iPad|iPod/i.test(ua) || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1)) { p.os = 'ios'; p.mobile = true; p.ios = true; }   // iPad 的桌面版 Safari 自称 Mac
    else if (/Mac OS X|Macintosh/i.test(ua)) p.os = 'mac';
    else if (/Windows/i.test(ua)) {
      var m = /Windows NT (\d+)\.(\d+)/.exec(ua);
      p.os = m && +m[1] < 10 ? 'win7' : 'win';
      p.bits = /Win64|x64|WOW64|x86_64/i.test(ua) ? '64' : (p.os === 'win7' ? '32' : '');
      if (/ARM64|aarch64/i.test(ua)) p.arch = 'arm';
    }
    else if (/Linux|X11|CrOS/i.test(ua)) p.os = 'linux';
    if (uad && uad.mobile && !p.mobile) p.mobile = true;
    return p;
  }
  // 本地预览时可以用 ?as=mac|macintel|win|win7|win32|winarm|ios|android|linux|unknown 冒充别的系统
  function fake(p) {
    var as = LOCAL ? qs('as') : '';
    if (!as) return null;
    var t = { mac: { os: 'mac' }, macarm: { os: 'mac', arch: 'arm' }, macintel: { os: 'mac', arch: 'x86' }, win: { os: 'win', bits: '64', arch: 'x86' },
      win7: { os: 'win7', bits: '64' }, win32: { os: 'win', bits: '32', arch: 'x86' }, winarm: { os: 'win', arch: 'arm', bits: '64' },
      ios: { os: 'ios', mobile: true, ios: true }, android: { os: 'android', mobile: true }, linux: { os: 'linux' }, unknown: { os: '' } }[as];
    if (!t) return null;
    return { os: t.os, arch: t.arch || '', bits: t.bits || '', mobile: !!t.mobile, ios: !!t.ios };
  }
  // 浏览器肯给的话再问细一点（Chromium 系）：Mac 是不是 Intel、Windows 是不是 ARM / 32 位
  function refine(p) {
    var uad = navigator.userAgentData;
    if (!uad || !uad.getHighEntropyValues) return Promise.resolve(p);
    return uad.getHighEntropyValues(['architecture', 'bitness']).then(function (v) {
      if (v.architecture === 'arm' || v.architecture === 'x86') p.arch = v.architecture;
      if (v.bitness === '64' || v.bitness === '32') p.bits = v.bitness;
      return p;
    }).catch(function () { return p; });
  }

  // 根据系统和清单决定推荐什么。kind: pkg（有合适的安装包）/ none（这台设备没有合适的）/ mobile
  function decide(p, list) {
    function find(k) { for (var i = 0; i < list.length; i++) if (list[i].key === k) return list[i]; return null; }
    var r = { kind: 'none', pkg: null, title: '', why: '', note: '' };
    if (p.mobile) {
      r.kind = 'mobile';
      r.title = p.os === 'android' ? '安卓手机 / 平板' : (p.os === 'ios' ? 'iPhone / iPad' : '手机 / 平板');
      return r;
    }
    if (p.os === 'mac') {
      if (p.arch === 'x86') {
        r.pkg = find('macos-x86_64');
        if (r.pkg) { r.kind = 'pkg'; return r; }
        r.title = 'Intel 芯片的 Mac';
        r.why = '暂不提供 Intel 芯片 Mac 的客户端，目前只有 Apple 芯片（M 系列）版。这台 Mac 仍然可以用网页控制台去控制别的设备，只是不能被控。';
        return r;
      }
      r.pkg = find('macos-aarch64');
      if (r.pkg) {
        r.kind = 'pkg';
        // 浏览器不肯说是哪种芯片（Safari、Firefox）：照 Apple 芯片推荐，但把话说明白
        if (p.arch !== 'arm') r.note = '只有 Apple 芯片（M 系列）版，Intel 芯片的 Mac 暂不提供。不确定是哪种？点屏幕左上角的苹果菜单 →“关于本机”，看“芯片”或“处理器”一栏。';
        return r;
      }
      r.title = 'macOS'; r.why = '服务器上暂时没有 macOS 的安装包。';
      return r;
    }
    if (p.os === 'win') {
      if (p.arch === 'arm') { r.title = 'ARM 版 Windows'; r.why = '暂不提供 ARM 版 Windows 的客户端，目前只有 64 位 x86 版。这台电脑仍然可以用网页控制台去控制别的设备。'; return r; }
      if (p.bits === '32') { r.title = '32 位的 Windows 10'; r.why = '暂不提供 32 位 Windows 10 的客户端。这台电脑仍然可以用网页控制台去控制别的设备。'; return r; }
      r.pkg = find('windows-x86_64');
      if (r.pkg) { r.kind = 'pkg'; return r; }
      r.title = 'Windows'; r.why = '服务器上暂时没有 Windows 的安装包。';
      return r;
    }
    if (p.os === 'win7') {
      r.pkg = find(p.bits === '64' ? 'windows7-x86_64' : 'windows7-x86');
      if (r.pkg) { r.kind = 'pkg'; r.note = 'Windows 7 / 8 用的是兼容版：只能被别人控制，不带控制别的设备的界面。'; return r; }
      r.title = 'Windows 7 / 8'; r.why = '服务器上暂时没有 Windows 7 / 8 兼容版的安装包。';
      return r;
    }
    if (p.os === 'linux') {
      r.pkg = find(p.arch === 'arm' ? 'linux-aarch64' : 'linux-x86_64');
      if (r.pkg) { r.kind = 'pkg'; r.note = 'Linux 只有服务器版：远程终端、文件传输、端口隧道和组网，没有界面，也没有画面。要控制别的设备，用网页控制台就行。'; return r; }
      r.title = 'Linux'; r.why = '这台服务器上暂时没有 Linux 服务器版的安装包；用网页控制台去控制别的设备不受影响。';
      return r;
    }
    r.title = '没认出这台设备的系统'; r.why = '请在安装包列表里自己挑一个；只是想控制别的设备的话，直接打开网页控制台就行。';
    return r;
  }

  // ---------- 复制与分享 ----------
  function copyText(text) {
    if (navigator.clipboard && window.isSecureContext) return navigator.clipboard.writeText(text).then(function () { return true; }, function () { return legacyCopy(text); });
    return Promise.resolve(legacyCopy(text));
  }
  // http（非安全上下文）下没有剪贴板接口：退回选中文本 + execCommand
  function legacyCopy(text) {
    var ok = false, ta = h('textarea', { readonly: true, 'aria-hidden': 'true', style: 'position:fixed;left:-99px;top:0;width:1px;height:1px;opacity:0' });
    ta.value = text;
    doc.body.appendChild(ta);
    try { ta.focus(); ta.select(); ta.setSelectionRange(0, text.length); ok = doc.execCommand('copy'); } catch (e) {}
    doc.body.removeChild(ta);
    return ok;
  }
  function flash(btn, okText, failText, ok) {
    var label = btn.querySelector('span') || btn, old = btn.getAttribute('data-label') || label.textContent;
    btn.setAttribute('data-label', old);
    label.textContent = ok ? okText : failText;
    btn.classList.toggle('done', !!ok);
    clearTimeout(btn._t);
    btn._t = setTimeout(function () { label.textContent = old; btn.classList.remove('done'); }, 2400);
  }
  function pageUrl() { try { return new URL('download', location.href).href.replace(/[?#].*$/, ''); } catch (e) { return location.protocol + '//' + location.host + '/download'; } }
  // “发给电脑”：有系统分享面板就用它，没有就复制链接
  function sendToPc(btn) {
    var url = pageUrl();
    tele('ui.site.share', {});
    if (navigator.share) {
      navigator.share({ title: 'SuperDesk 客户端下载', url: url }).catch(function (e) {
        if (e && e.name === 'AbortError') return;
        copyText(url).then(function (ok) { flash(btn, '链接已复制', '复制失败，请手动复制地址栏', ok); });
      });
    } else copyText(url).then(function (ok) { flash(btn, '链接已复制', '复制失败，请手动复制地址栏', ok); });
  }

  function dlLink(pkg, cls, kids) {
    return h('a', { class: cls, href: pkg.url, download: pkg.file, onclick: function () { tele('ui.site.download', { key: pkg.key, page: PAGE }); } }, kids);
  }

  // ---------- 页面上零散的版本号 ----------
  function stamp(m) {
    all('[data-ver-pill] span').forEach(function (el) { el.textContent = '最新版本 ' + m.version + (m.date ? ' · ' + fmtDate(m.date) : ''); });
    all('[data-ver-foot]').forEach(function (el) { el.textContent = ' 客户端 ' + m.version; });
    all('[data-ver]').forEach(function (el) { el.textContent = m.version; });
  }
  all('[data-host-line]').forEach(function (el) { fill(el, ['托管在 ', h('span', { class: 'mono', text: location.host || '本机' }), '，你自己的服务器上']); });

  // ---------- 主页的下载卡片 ----------
  function renderHome(m, p) {
    var list = pkgs(m), d = decide(p, list);
    var card = $('dl-card');
    if (!card) return;
    var others = list.filter(function (x) { return !d.pkg || x.key !== d.pkg.key; });
    var note = $('dl-note'), box = $('dl-others');
    if (!list.length) {
      fill($('dl-for'), ['最新版本 ' + m.version]);
      fill($('dl-os'), [icon('info'), h('span', { text: '服务器上还没有安装包' })]);
      fill($('dl-meta'), ['把发布产物放进服务器的 releases/ 目录后，这里会自动出现下载按钮']);
      return;
    }
    if (d.kind === 'pkg') {
      fill($('dl-for'), ['适合这台电脑的版本']);
      fill($('dl-os'), [icon(osIcon(d.pkg.key)), h('span', { text: d.pkg.name })]);
      var btn = $('dl-btn');
      if (d.pkg.linux) {
        btn.href = 'download#install-linux'; btn.removeAttribute('download');
        fill(btn, ['查看安装命令', icon('arrow', 'arrow')]);
      } else {
        btn.href = d.pkg.url; btn.setAttribute('download', d.pkg.file);
        fill(btn, [icon('download'), '下载 ' + m.version]);
        btn.onclick = function () { tele('ui.site.download', { key: d.pkg.key, page: PAGE }); };
      }
      fill($('dl-meta'), [h('span', { class: 'mono', text: d.pkg.file }), ' · ', h('span', { class: 'nb', text: d.pkg.size }), m.date ? ' · ' : null, m.date ? h('span', { class: 'nb', text: fmtDate(m.date) }) : null]);
    } else if (d.kind === 'mobile') {
      fill($('dl-for'), ['你在用' + d.title]);
      fill($('dl-os'), [icon('phone'), h('span', { text: '手机和平板不用装' })]);
      var b2 = $('dl-btn');
      b2.href = 'console/'; b2.removeAttribute('download');
      fill(b2, ['打开网页控制台', icon('arrow', 'arrow')]);
      fill($('dl-meta'), ['客户端是装在电脑上的。最新版本 ' + m.version + (m.date ? '，' + fmtDate(m.date) : '')]);
    } else {
      fill($('dl-for'), ['你在用' + (d.title.indexOf('没认出') === 0 ? '的系统没认出来' : ' ' + d.title)]);
      fill($('dl-os'), [icon('info'), h('span', { text: d.title.indexOf('没认出') === 0 ? '请自己挑一个安装包' : '这台电脑暂时没有对应的客户端' })]);
      var b3 = $('dl-btn');
      b3.href = 'console/'; b3.removeAttribute('download');
      fill(b3, ['打开网页控制台', icon('arrow', 'arrow')]);
      fill($('dl-meta'), ['最新版本 ' + m.version + (m.date ? ' · ' + fmtDate(m.date) : '')]);
    }
    var text = d.kind === 'pkg' ? d.note : d.why;
    if (note) { note.hidden = !text; note.textContent = text || ''; }
    if (box) {
      box.hidden = !others.length;
      fill(box, [h('h4', { text: d.kind === 'pkg' ? '其他系统' : (d.kind === 'mobile' ? '给电脑用的安装包' : '全部安装包') })].concat(others.map(function (x) {
        if (x.linux) return h('a', { href: 'download#install-linux' }, [h('span', { text: x.short }), h('span', {}, ['一行命令', icon('arrow')])]);
        return dlLink(x, '', [h('span', { text: x.short }), h('span', {}, [x.size, icon('download')])]);
      })));
    }
  }

  // ---------- 下载页 ----------
  function pkgRow(x, mine) {
    return h('div', { class: 'pkg' + (mine ? ' mine' : '') }, [
      h('span', { class: 'pkg-ic' }, [icon(osIcon(x.key))]),
      h('div', {}, [
        h('div', { class: 'pkg-name' }, [x.name, mine ? h('span', { class: 'badge gold', text: '这台电脑' }) : null, x.legacy ? h('span', { class: 'badge mute', text: '兼容版 · 只能被控' }) : null, x.linux ? h('span', { class: 'badge mute', text: '无界面 · 命令安装' }) : null]),
        h('div', { class: 'pkg-file', text: x.file + (x.size ? ' · ' + x.size : '') })
      ]),
      x.linux ? h('a', { class: 'btn btn-ghost btn-sm', href: '#install-linux', 'data-tab-link': 'linux' }, [icon('terminal'), '命令']) : dlLink(x, 'btn btn-ghost btn-sm', [icon('download'), '下载'])
    ]);
  }
  function consoleBtn(primary) { return h('a', { class: 'btn btn-lg ' + (primary ? 'btn-primary' : 'btn-ghost'), href: 'console/' }, ['打开网页控制台', icon('arrow', 'arrow')]); }
  function shareBtn() { var b = h('button', { class: 'btn btn-ghost btn-lg', type: 'button' }, [icon('share'), h('span', { text: '把下载页发给电脑' })]); b.addEventListener('click', function () { sendToPc(b); }); return b; }

  function renderDownloadLoading() {
    fill($('ver-line'), [h('span', { class: 'skel', style: 'width:210px' })]);
    fill($('rec-main'), [
      h('span', { class: 'skel w40' }), h('span', { class: 'skel w70', style: 'height:30px;margin-top:16px' }),
      h('span', { class: 'skel', style: 'margin-top:16px' }), h('span', { class: 'skel w70', style: 'margin-top:10px' }),
      h('span', { class: 'skel h40', style: 'width:220px;height:56px;margin-top:28px;border-radius:14px' })
    ]);
    fill($('pkg-list'), [0, 1, 2].map(function () { return h('div', { class: 'pkg' }, [h('span', { class: 'skel', style: 'width:34px;height:34px;border-radius:10px' }), h('div', {}, [h('span', { class: 'skel w70' }), h('span', { class: 'skel w40', style: 'margin-top:8px;height:10px' })]), h('span', {})]); }));
  }
  function renderDownloadFail() {
    fill($('ver-line'), [h('span', { text: '没能读到版本信息' })]);
    var retry = h('button', { class: 'btn btn-primary btn-lg', type: 'button' }, [icon('refresh'), '重新读取']);
    retry.addEventListener('click', boot);
    fill($('rec-main'), [
      h('span', { class: 'rec-for', text: '安装包清单' }),
      h('div', { class: 'rec-os' }, [icon('info'), h('span', { text: '没能读到安装包清单' })]),
      h('p', { class: 'rec-desc', text: '可能是网络刚好断了一下，也可能是服务器上还没有放安装包。可以重新读取，或者去给老系统准备的下载页试试——那个页面用的是最朴素的写法。' }),
      h('div', { class: 'rec-act' }, [retry, h('a', { class: 'btn btn-ghost btn-lg', href: 'get.html' }, ['老系统下载页', icon('arrow', 'arrow')])]),
      h('p', { class: 'rec-foot' }, ['只是想控制别的设备？', h('a', { class: 'plain', href: 'console/', text: '打开网页控制台' }), '就行，不用装。'])
    ]);
    fill($('pkg-list'), [h('p', { class: 'pkg-empty', text: '清单读到之后，全部安装包会列在这里。' })]);
  }
  function renderDownload(m, p) {
    var list = pkgs(m), d = decide(p, list);
    stamp(m);
    fill($('ver-line'), [h('span', {}, ['最新版本 ', h('b', { text: m.version })]), m.date ? h('span', { text: fmtDate(m.date) + '发布' }) : null, h('span', { text: '装好后自动升级' })]);
    var main = $('rec-main'), side = $('pkg-list');
    root.classList.toggle('is-mobile', d.kind === 'mobile');

    if (!list.length) {
      fill(main, [
        h('span', { class: 'rec-for', text: '最新版本 ' + m.version }),
        h('div', { class: 'rec-os' }, [icon('info'), h('span', { text: '服务器上还没有安装包' })]),
        h('p', { class: 'rec-desc', text: '清单读到了，但里面一个安装包都没有。把发布产物放进服务器的 releases/ 目录后刷新这个页面。' }),
        h('div', { class: 'rec-act' }, [consoleBtn(true)])
      ]);
      fill(side, [h('p', { class: 'pkg-empty', text: '还没有安装包。' })]);
      return;
    }

    if (d.kind === 'pkg' && d.pkg.linux) {
      var cmd = h('pre', { class: 'rec-cmd', tabindex: '0', 'aria-label': '一键安装命令', text: linuxCmd() });
      var cp = h('button', { class: 'btn btn-primary btn-lg', type: 'button' }, [icon('copy'), h('span', { text: '复制安装命令' })]);
      cp.addEventListener('click', function () { copyText(cmd.textContent).then(function (ok) { flash(cp, '已复制', '复制失败，请手动选中复制', ok); }); tele('ui.site.download', { key: d.pkg.key, page: PAGE }); });
      fill(main, [
        h('span', { class: 'rec-for' }, [h('i', { class: 'dot-ok' }), '认出来了，适合这台电脑的版本']),
        h('div', { class: 'rec-os' }, [icon('linux'), h('span', { text: d.pkg.name })]),
        h('p', { class: 'rec-desc' }, ['不带界面的单文件程序，装成系统服务：远程终端、文件传输、端口隧道和组网。', h('strong', { text: '在这台机器的终端里运行下面这一行就装好了。' })]),
        cmd,
        h('div', { class: 'rec-act' }, [cp, h('a', { class: 'tlink', href: '#install-linux', 'data-tab-link': 'linux' }, ['可选参数和卸载', icon('arrow')])]),
        h('p', { class: 'rec-foot', text: d.note })
      ]);
    } else if (d.kind === 'pkg') {
      var isWin = d.pkg.key.indexOf('windows') === 0;
      fill(main, [
        h('span', { class: 'rec-for' }, [h('i', { class: 'dot-ok' }), '认出来了，适合这台电脑的版本']),
        h('div', { class: 'rec-os' }, [icon(osIcon(d.pkg.key)), h('span', { text: d.pkg.name })]),
        h('p', { class: 'rec-desc' }, d.pkg.legacy
          ? ['兼容版只有被控端：装好后这台电脑可以被远程控制，要控制别的设备请用新一点的电脑或手机。']
          : ['被控端和界面是同一个程序：装好后这台电脑可以被远程控制，也能用它去控制别的设备。', h('strong', { text: isWin ? '已内置这台服务器的地址，装好就上线。' : '第一次打开时填一下这台服务器的地址。' })]),
        h('div', { class: 'rec-act' }, [
          dlLink(d.pkg, 'btn btn-primary btn-lg', [icon('download'), '下载 ' + m.version]),
          h('a', { class: 'tlink', href: isWin ? '#install-win' : '#install-mac', 'data-tab-link': isWin ? 'win' : 'mac' }, ['下载后怎么装', icon('arrow')])
        ]),
        h('p', { class: 'rec-file' }, [h('span', { class: 'mono', text: d.pkg.file }), d.pkg.size ? ' · ' + d.pkg.size : '']),
        d.note ? h('p', { class: 'rec-foot', text: d.note }) : h('p', { class: 'rec-foot' }, ['只是想控制别的设备？', h('a', { class: 'plain', href: 'console/', text: '打开网页控制台' }), '就行，不用装。'])
      ]);
    } else if (d.kind === 'mobile') {
      fill(main, [
        h('span', { class: 'rec-for' }, [h('i', { class: 'dot-ok' }), '你在用' + d.title]),
        h('div', { class: 'rec-os' }, [icon('phone'), h('span', { text: '手机和平板不用装' })]),
        h('p', { class: 'rec-desc' }, ['控制端就是一个网页：登录控制台就能远控，还可以', h('a', { class: 'plain', href: '#mobile', text: '添加到主屏幕' }), '当应用用。', h('strong', { text: '客户端是装在要被控制的那台电脑上的' }), '——把这个页面发到电脑上再下载。']),
        h('div', { class: 'rec-act' }, [consoleBtn(true), shareBtn()]),
        h('p', { class: 'rec-foot', text: '列表里的安装包是给电脑用的，在手机上下载了也装不上。' })
      ]);
    } else {
      var unknown = d.title.indexOf('没认出') === 0;
      fill(main, [
        h('span', { class: 'rec-for', text: unknown ? '系统识别' : '你在用 ' + d.title }),
        h('div', { class: 'rec-os' }, [icon('info'), h('span', { text: unknown ? d.title : '这台电脑暂时没有对应的客户端' })]),
        h('p', { class: 'rec-desc', text: d.why }),
        h('div', { class: 'rec-act' }, [consoleBtn(true), shareBtn()]),
        h('p', { class: 'rec-foot', text: '要给别的电脑下载？全部安装包都在列表里，也可以把这个页面发过去。' })
      ]);
    }
    fill(side, list.map(function (x) { return pkgRow(x, !!d.pkg && d.kind === 'pkg' && x.key === d.pkg.key); }));
    // Intel Mac 没有安装包这件事，不管访问者是谁都写在列表下面
    var hasIntel = list.some(function (x) { return x.key === 'macos-x86_64'; });
    var gap = $('pkg-gap');
    if (gap) gap.hidden = hasIntel;
  }

  // ---------- 下载页：安装步骤的页签 ----------
  var tabs = all('[role="tab"]');
  function selectTab(name, focus) {
    var hit = false;
    tabs.forEach(function (t) { if (t.getAttribute('data-tab') === name) hit = true; });
    if (!hit) return;
    tabs.forEach(function (t) {
      var on = t.getAttribute('data-tab') === name, panel = $(t.getAttribute('aria-controls'));
      t.setAttribute('aria-selected', on ? 'true' : 'false');
      t.tabIndex = on ? 0 : -1;
      if (panel) panel.hidden = !on;
      if (on && focus) t.focus();
    });
  }
  if (tabs.length) {
    tabs.forEach(function (t, i) {
      t.addEventListener('click', function () { selectTab(t.getAttribute('data-tab'), false); });
      t.addEventListener('keydown', function (e) {
        var n = e.key === 'ArrowRight' ? i + 1 : e.key === 'ArrowLeft' ? i - 1 : e.key === 'Home' ? 0 : e.key === 'End' ? tabs.length - 1 : -1;
        if (n < 0 && e.key !== 'ArrowLeft') return;
        e.preventDefault();
        n = (n + tabs.length) % tabs.length;
        selectTab(tabs[n].getAttribute('data-tab'), true);
      });
    });
    // 默认页签：地址里指定的（#install-win）优先，其次按这台电脑的系统
    var fromHash = function () { var m = /^#install-(\w+)$/.exec(location.hash); if (m) { selectTab(m[1], false); var s = $('install'); if (s) s.scrollIntoView(); return true; } return false; };
    var p0 = fake() || sniff();
    selectTab(p0.os === 'win' || p0.os === 'win7' ? 'win' : p0.os === 'linux' ? 'linux' : 'mac', false);
    fromHash();
    window.addEventListener('hashchange', fromHash);
    doc.addEventListener('click', function (e) {
      var a = e.target.closest && e.target.closest('[data-tab-link]');
      if (a) selectTab(a.getAttribute('data-tab-link'), false);
    });
  }

  // ---------- 下载页：Windows 命令行一键安装（拼法与 get.html 一致） ----------
  var cmdEl = $('cmd');
  if (cmdEl) {
    var base = location.protocol + '//' + location.host;
    cmdEl.textContent = 'powershell -NoProfile -ExecutionPolicy Bypass -Command "$b=\'' + base + '\';$w=New-Object Net.WebClient;$w.Encoding=[Text.Encoding]::UTF8;iex $w.DownloadString($b+\'/install.ps1\')"';
  }
  var cmdLinux = $('cmd-linux');
  if (cmdLinux) cmdLinux.textContent = linuxCmd();
  all('[data-copy]').forEach(function (btn) {
    btn.addEventListener('click', function () {
      var src = $(btn.getAttribute('data-copy'));
      if (!src) return;
      copyText(src.textContent).then(function (ok) {
        flash(btn, '已复制', '已选中，请手动复制', ok);
        if (!ok) { try { var r = doc.createRange(); r.selectNodeContents(src); var s = getSelection(); s.removeAllRanges(); s.addRange(r); } catch (e) {} }
      });
    });
  });
  all('[data-share]').forEach(function (btn) { btn.addEventListener('click', function () { sendToPc(btn); }); });
  all('[data-origin]').forEach(function (el) { el.textContent = location.host || el.textContent; });

  // ---------- 启动 ----------
  function boot() {
    var p = fake() || sniff(), faked = !!fake();
    if (PAGE === 'download') renderDownloadLoading();
    loadManifest().then(function (m) {
      var draw = function () { try { if (PAGE === 'download') renderDownload(m, p); else { stamp(m); renderHome(m, p); } } catch (e) { tele('err.site.render', { msg: String(e && e.message || e) }); if (PAGE === 'download') renderDownloadFail(); } };
      draw();
      // 高精度的架构信息是异步的：先按 UA 画出来，拿到后有变化再重画一次
      if (!faked) { var before = p.arch + '|' + p.bits; refine(p).then(function () { if (p.arch + '|' + p.bits !== before) draw(); }); }
    }).catch(function (e) {
      tele('site.manifest.fail', { msg: String(e && e.message || e) });
      if (PAGE === 'download') renderDownloadFail();
      // 主页：保留 HTML 里写好的“前往下载页”
    });
  }
  boot();
  // 手机访问下载页：把“手机和平板不用装”那一节标出来（样式里会把它提到前面）
  if ((fake() || sniff()).mobile) root.classList.add('is-mobile');
})();
