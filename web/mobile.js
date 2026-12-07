'use strict';
// 手机 / 平板上的远控画面（依赖 app.js 开放的 window.SD）：
// - 触控两种模式：触控板（单指相对挪指针、单击=左键、双指单击=右键、双指上下滑=滚轮、长按后拖动=拖拽）
//   和直接触控（点哪儿就是哪儿，拖动=按住左键拖，长按=右键）
// - 双指捏合缩放、平移画面（只是本机放大看，不改远端分辨率）
// - 本机自己画出远端指针（手机上没有鼠标指针）
// - 软键盘（隐藏输入框收文字，支持中文输入法组字）+ 一行功能键（修饰键可单次 / 锁定）
// - 标题栏收成可拖动的悬浮球，点开是菜单
(() => {
  const SD = window.SD;
  if (!SD || !SD.video) return;
  const $ = (s) => document.querySelector(s);
  const video = SD.video, stage = SD.stage, bar = SD.bar;
  const q = new URLSearchParams(location.search);
  // 手机 / 平板：主要指点设备是手指。地址里带 ?mobile=1 / 0 可以强制
  const MOBILE = q.get('mobile') === '1' || (q.get('mobile') !== '0' && matchMedia('(pointer: coarse)').matches && navigator.maxTouchPoints > 0);
  const PREVIEW = document.documentElement.classList.contains('preview');
  if (MOBILE && !PREVIEW) document.documentElement.classList.add('mobile');

  const store = (() => { try { return JSON.parse(localStorage.getItem('sd_mobile') || '{}'); } catch { return {}; } })();
  const save = () => { try { localStorage.setItem('sd_mobile', JSON.stringify(store)); } catch {} };
  // 带触屏的笔记本默认“直接触控”，手机默认“触控板”
  let mode = store.mode || (MOBILE ? 'pad' : 'direct');
  const vibrate = (ms) => { try { navigator.vibrate && navigator.vibrate(ms); } catch {} };
  // 飞行记录仪（telemetry.js）：只是记录，没有它一切照常。软键盘这一块全靠猜，每个“猜”的翻转都记一条，出问题时能对着时间线看
  const sdt = (fn, ...a) => { try { const t = window.SDT; if (t && typeof t[fn] === 'function') return t[fn](...a); } catch {} };
  const guess = (why, d) => sdt('log', 'kb.guess', { why, ...d });
  const toast = (s) => { const t = $('#toast'); t.textContent = s; t.hidden = false; clearTimeout(toast.t); toast.t = setTimeout(() => (t.hidden = true), 2200); };

  // 方向按钮选的方向和手机实际方向不一致时，整个远控画面（#v-remote：画面、悬浮球、菜单、应用窗口）转 90° 铺满（html.rot，见 syncRot）。
  // 转了以后页面里的排版坐标和屏幕坐标不是一回事：触摸点、元素位置、可用宽高都经 RT 换成画面自己的坐标再用
  const RT = window.sdRot || { on: false, set() {}, W: () => window.innerWidth, H: () => window.innerHeight, pt: (x, y) => ({ x, y }), delta: (x, y) => ({ x, y }), rect: (el) => el.getBoundingClientRect() };
  const P = (t) => RT.pt(t.clientX, t.clientY);
  // 画面里的一点 → 远端 0~1（和 app.js 的 norm 一样的算法，只是吃的是画面自己的坐标）
  function normP(p) {
    const r = RT.rect(video), vw = video.videoWidth, vh = video.videoHeight;
    if (!vw || !vh) return null;
    const k = Math.min(r.width / vw, r.height / vh), w = vw * k, h = vh * k;
    const x = (p.x - r.left - (r.width - w) / 2) / w, y = (p.y - r.top - (r.height - h) / 2) / h;
    return { x: Math.min(1, Math.max(0, x)), y: Math.min(1, Math.max(0, y)) };
  }

  // ================= 画面缩放 / 平移 =================
  // 用 transform 放大 #screen；app.js 的坐标换算用的是变换后的外框，所以点哪儿仍然准
  const view = { s: 1, tx: 0, ty: 0 };
  // 放大阅读：画面放大着（双指捏开）就是这个模式，捏回原大小就退出，没有别的入口。
  // 模式里单指拖动只挪视窗（不动对方的鼠标、不拖拽），轻点照常点击、双指滑动照常滚轮：舍掉拖拽和悬停，换来放大后好读、好挪
  let zoomMode = false;
  const padNow = () => mode === 'pad' && !zoomMode;
  // 软键盘弹着时画面整体上推多少（像素）：让刚点的输入框露在键盘上方，不用盲打（见 updateLift）
  let lift = 0;
  // 被控端报来的当前输入框位置 [x, y, w, h]（相对这块屏，0~1）；不知道时为 null，退回用最后点的位置
  let focusRect = null;
  // 点画面时当作键盘已收起、放掉了焦点：之后被控端再报焦点 / 光标变化（点到了输入框），按“刚进输入框”重新弹键盘
  let tfReentry = 0;   // 点画面的时间，3 秒内有效
  let tfPrevRect = null;
  function content() {
    const W = video.clientWidth, H = video.clientHeight, vw = video.videoWidth, vh = video.videoHeight;
    if (!vw || !vh || !W || !H) return null;
    const k = Math.min(W / vw, H / vh);
    return { W, H, w: vw * k, h: vh * k, ox: (W - vw * k) / 2, oy: (H - vh * k) / 2 };
  }
  const origin = () => { const r = RT.rect(stage); return { x: r.left + video.offsetLeft, y: r.top + video.offsetTop }; };
  function clampView() {
    const c = content();
    if (!c) { view.s = 1; view.tx = view.ty = 0; return; }
    view.s = Math.min(6, Math.max(1, view.s));
    for (const [t, o, len, L] of [['tx', c.ox, c.w, c.W], ['ty', c.oy, c.h, c.H]]) {
      const sz = len * view.s;
      let lead = view[t] + o * view.s;   // 画面内容左（上）边在视频框里的位置
      lead = sz <= L ? (L - sz) / 2 : Math.min(0, Math.max(L - sz, lead));
      view[t] = lead - o * view.s;
    }
  }
  function applyView() {
    clampView();
    video.style.transformOrigin = '0 0';
    video.style.transform = view.s === 1
      ? (lift ? `translateY(${-lift}px)` : '')
      : `translate(${view.tx}px, ${view.ty - lift}px) scale(${view.s})`;
    zoomBtn && (zoomBtn.hidden = view.s === 1);
    const z = view.s > 1.01, flip = z !== zoomMode;
    if (flip) {
      // 进出放大阅读：手上正拖着东西先松开
      if (z) endDrag();
      zoomMode = z;
      sdt('log', 'view.zoom', { on: z });
      vibrate(12);
    }
    paintZfx(flip);
    drawPtr();
  }
  // 还原：不是手指一路捏回来的（松手吸回、菜单里点还原）就带一小段回弹动画
  function resetView() {
    if (view.s > 1.01) {
      video.style.transition = 'transform .2s ease-out';
      clearTimeout(resetView.t);
      resetView.t = setTimeout(() => { video.style.transition = ''; }, 240);
    }
    view.s = 1; view.tx = view.ty = 0; applyView();
  }

  // ---- 放大阅读的反馈：进出时画面描一圈边并冒出倍数；左下角小地图标出现在看的是整块屏的哪一块；挪到头时那条边亮一下 ----
  let zfx = null;
  function zfxEl() {
    if (zfx) return zfx;
    const el = document.createElement('div');
    el.id = 'm-zfx';
    el.innerHTML = '<i class="frame"></i><i class="e l"></i><i class="e r"></i><i class="e t"></i><i class="e b"></i><div class="map"><b></b></div><div class="pill"></div>';
    stage.appendChild(el);
    zfx = { el, map: el.querySelector('.map'), box: el.querySelector('.map b'), pill: el.querySelector('.pill'), e: {}, t: {} };
    for (const k of ['l', 'r', 't', 'b']) zfx.e[k] = el.querySelector('.e.' + k);
    return zfx;
  }
  function zfxShow(name, ms) {
    const z = zfxEl();
    z[name].classList.add('show');
    clearTimeout(z.t[name]);
    z.t[name] = setTimeout(() => z[name].classList.remove('show'), ms);
  }
  function paintZfx(flip) {
    if (!MOBILE || PREVIEW || (!zoomMode && !flip && !zfx)) return;
    const z = zfxEl(), c = content();
    z.el.classList.toggle('on', zoomMode);
    if (flip) { z.pill.textContent = zoomMode ? '放大阅读 · 单指挪画面' : '已还原 · 正常操作'; zfxShow('pill', 1400); }
    if (!zoomMode || !c) { z.map.classList.remove('show'); return; }
    if (!flip) { z.pill.textContent = view.s.toFixed(1) + '×'; zfxShow('pill', 900); }
    // 小地图：外框 = 对方整块屏，里面的亮框 = 现在看得见的那一块
    const mw = c.w >= c.h ? 84 : 52, mh = Math.round(mw * c.h / c.w);
    z.map.style.width = mw + 'px'; z.map.style.height = mh + 'px';
    const f = (lead, o, len, L) => {
      const a = Math.min(1, Math.max(0, (-lead / view.s - o) / len)), b = Math.min(1, Math.max(0, ((L - lead) / view.s - o) / len));
      return [a, Math.max(0.04, b - a)];
    };
    const [x, w] = f(view.tx, c.ox, c.w, c.W), [y, h] = f(view.ty - lift, c.oy, c.h, c.H);
    z.box.style.left = x * 100 + '%'; z.box.style.width = w * 100 + '%';
    z.box.style.top = y * 100 + '%'; z.box.style.height = h * 100 + '%';
    zfxShow('map', 1600);
  }
  // 挪到头了：那条边亮一下（一次手势里每条边只震一下）
  function edgeHit(k) {
    const z = zfxEl();
    z.e[k].classList.add('hit');
    clearTimeout(z.t['e' + k]);
    z.t['e' + k] = setTimeout(() => z.e[k].classList.remove('hit'), 260);
    if (g && !(g.edges || (g.edges = {}))[k]) { g.edges[k] = 1; vibrate(8); }
  }
  // 按手指的位移挪视窗；被边界挡住的方向报触边
  function panBy(dx, dy) {
    const c = content();
    const wx = view.tx + dx, wy = view.ty + dy;
    view.tx = wx; view.ty = wy;
    applyView();
    if (!c) return;
    if (c.w * view.s > c.W + 1) { if (view.tx < wx - 0.5) edgeHit('l'); else if (view.tx > wx + 0.5) edgeHit('r'); }
    if (c.h * view.s > c.H + 1) { if (view.ty < wy - 0.5) edgeHit('t'); else if (view.ty > wy + 0.5) edgeHit('b'); }
  }

  // ================= 远端指针 =================
  // pos：我们认为的远端指针位置（0~1）。触控板模式下发绝对坐标，所以指针在哪儿本机始终知道
  const pos = { x: 0.5, y: 0.5 };
  let posKnown = false;
  const ptr = document.createElement('canvas');
  ptr.id = 'm-ptr';
  ptr.hidden = true;
  stage.appendChild(ptr);
  let ptrKey = '', ptrHot = [0, 0], ptrSeq = 0;
  function toClient(nx, ny) {
    const c = content();
    if (!c) return null;
    const o = origin();
    return { x: o.x + view.tx + (c.ox + nx * c.w) * view.s, y: o.y + view.ty - lift + (c.oy + ny * c.h) * view.s, c };
  }
  function drawPtr() {
    const show = SD.sid && !PREVIEW && (MOBILE || mode === 'pad') && posKnown;
    const p = show && toClient(pos.x, pos.y);
    const cur = SD.cursor.current();
    if (!p || (cur && cur.hidden)) { ptr.hidden = true; return; }
    const sh = cur && cur.sh;
    let key, w, h;
    if (sh) {
      // 远端指针按它屏幕的真实像素画的；手机上画面缩得很小，指针不能跟着缩到看不见
      const k = Math.min(2, Math.max(0.6, (p.c.w * view.s) / (sh.sw || video.videoWidth)));
      w = Math.max(8, Math.round(sh.w * k)); h = Math.max(8, Math.round(sh.h * k));
      if (!sh.img._mid) sh.img._mid = ++ptrSeq;
      key = sh.img._mid + '@' + w + 'x' + h;
      if (key !== ptrKey) {
        const dpr = Math.min(3, window.devicePixelRatio || 1);
        ptr.width = w * dpr; ptr.height = h * dpr;
        ptr.style.width = w + 'px'; ptr.style.height = h + 'px';
        const g = ptr.getContext('2d');
        g.clearRect(0, 0, ptr.width, ptr.height);
        g.imageSmoothingQuality = 'high';
        g.drawImage(sh.img, 0, 0, ptr.width, ptr.height);
        ptrHot = [sh.hx * w / sh.w, sh.hy * h / sh.h];
        ptrKey = key;
      }
    } else if (ptrKey !== 'ring') {
      // 被控端不发指针形状（老版本 / macOS，画面里本来就带指针）：画个小圈标出本机认为的位置
      const dpr = Math.min(3, window.devicePixelRatio || 1);
      w = h = 22;
      ptr.width = ptr.height = w * dpr; ptr.style.width = ptr.style.height = w + 'px';
      const g = ptr.getContext('2d');
      g.clearRect(0, 0, ptr.width, ptr.height);
      g.scale(dpr, dpr);
      g.lineWidth = 2; g.strokeStyle = 'rgba(255,255,255,.95)'; g.fillStyle = 'rgba(163,41,49,.35)';
      g.beginPath(); g.arc(11, 11, 8, 0, Math.PI * 2); g.fill(); g.stroke();
      g.strokeStyle = 'rgba(0,0,0,.6)'; g.lineWidth = 1; g.beginPath(); g.arc(11, 11, 9.5, 0, Math.PI * 2); g.stroke();
      g.setTransform(1, 0, 0, 1, 0, 0);
      ptrHot = [11, 11];
      ptrKey = 'ring';
    }
    ptr.style.transform = `translate(${Math.round(p.x - ptrHot[0])}px, ${Math.round(p.y - ptrHot[1])}px)`;
    ptr.hidden = false;
  }
  // 发指针位置：每帧最多一次
  let moveRaf = 0;
  function sendPos() {
    posKnown = true;
    drawPtr();
    if (moveRaf) return;
    moveRaf = requestAnimationFrame(() => { moveRaf = 0; SD.send({ t: 'm', x: pos.x, y: pos.y }); });
  }
  function flushPos() { if (moveRaf) { cancelAnimationFrame(moveRaf); moveRaf = 0; SD.send({ t: 'm', x: pos.x, y: pos.y }); } }
  // 软键盘弹着：最后点的位置（一般就是输入框）被键盘或功能键条挡住了，就把画面往上推，露在它们上方留一点空；
  // 键盘收起归零。不改缩放，坐标换算按变换后的外框算，点哪儿仍然准
  function updateLift() {
    let want = 0;
    const vv = window.visualViewport;
    // 被控端报的一般是光标的位置；拿不到光标时报的是整个输入框，太高（超过屏幕四分之一）的多半是整块文本区，
    // 按它的下沿推会把光标推出屏幕，这时改用最后点的位置
    const useRect = focusRect && focusRect[3] <= 0.25;
    if (vv && (useRect || posKnown) && kbUp()) {
      const p = useRect ? toClient(focusRect[0] + focusRect[2] / 2, Math.min(1, focusRect[1] + focusRect[3])) : toClient(pos.x, pos.y);
      const top = useRect ? toClient(focusRect[0] + focusRect[2] / 2, Math.max(0, focusRect[1])) : null;
      if (p) {
        const bottom = kbTop() - (keysOn ? keys.offsetHeight : 0);
        const y = p.y + lift;              // 不算上推时的位置
        const r = RT.rect(stage);
        want = Math.max(0, Math.min(y - (bottom - 56), r.height * 0.85));
        // 框的上沿不能推出画面顶部（框比可视区域还高时，优先保证上沿看得见）
        if (top) want = Math.min(want, Math.max(0, top.y + lift - (r.top + 20)));
        // 按现在的上推量这个位置本来就看得见：不动，免得每点一下画面跳一下
        if (p.y >= r.top + 20 && p.y <= bottom - 24) want = lift;
      }
    }
    if (Math.abs(want - lift) > 2) { lift = want; applyView(); }
  }
  // 放大时指针挪到屏幕外：画面跟着平移，让指针留在可见区域里
  function follow() {
    if (view.s === 1) return;
    const p = toClient(pos.x, pos.y);
    if (!p) return;
    const r = RT.rect(stage), m = 36;
    const vv = window.visualViewport;
    // 画面转着的时候没有软键盘（弹键盘会先转回来）：下边界就是画面底减功能键条
    const kh = keysOn ? keys.offsetHeight : 0;
    const bottom = RT.on ? r.bottom - kh : vv ? Math.min(r.bottom, vv.offsetTop + vv.height - kh) : r.bottom;
    let dx = 0, dy = 0;
    if (p.x < r.left + m) dx = r.left + m - p.x; else if (p.x > r.right - m) dx = r.right - m - p.x;
    if (p.y < r.top + m) dy = r.top + m - p.y; else if (p.y > bottom - m) dy = bottom - m - p.y;
    if (dx || dy) { view.tx += dx; view.ty += dy; applyView(); }
  }

  // ================= 修饰键（功能键条上的 Ctrl / Shift / Alt / Win） =================
  // 点一下 = 单次（作用到下一个按键 / 点击后自动松开），再点 = 锁定，再点 = 松开
  const mods = { control: 0, shift: 0, alt: 0, meta: 0 };
  function setMod(k, v) {
    const was = mods[k];
    mods[k] = v;
    if (!was && v) SD.send({ t: 'k', k, d: 1 });
    if (was && !v) SD.send({ t: 'k', k, d: 0 });
    document.querySelectorAll(`#m-keys [data-mod="${k}"]`).forEach((b) => { b.classList.toggle('on', v === 1); b.classList.toggle('lock', v === 2); });
  }
  const consumeMods = () => { for (const k in mods) if (mods[k] === 1) setMod(k, 0); };
  const anyMod = () => Object.keys(mods).some((k) => k !== 'shift' && mods[k]);
  const releaseMods = () => { for (const k in mods) if (mods[k]) setMod(k, 0); };

  function click(b) {
    SD.send({ t: 'd', b });
    SD.send({ t: 'u', b });
    consumeMods();
  }

  // ================= 触控手势 =================
  let g = null;
  const mid = (ts) => { const a = P(ts[0]), b = P(ts[1]); return { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 }; };
  const dist = (ts) => Math.hypot(ts[0].clientX - ts[1].clientX, ts[0].clientY - ts[1].clientY);
  function endDrag() {
    if (g && g.drag) { flushPos(); SD.flush && SD.flush(); SD.send({ t: 'u', b: 0 }); g.drag = false; consumeMods(); }
  }
  stage.addEventListener('touchstart', (e) => {
    if (e.target.closest && e.target.closest('#remote-msg, #ext-wait')) return;   // “点击重试”之类的提示要能点
    e.preventDefault();
    // 键盘已经被系统收起（安卓返回键、iOS 收起按钮）但输入框还占着焦点：先把焦点放掉，
    // 否则点一下画面系统又会把键盘弹出来，这一下点击也会被键盘动画吃掉
    // （只在这次确实见过页面因键盘变矮、现在又恢复了时才算收起：键盘直接盖在页面上的环境里页面尺寸从来不变，
    //  以前每点一下画面都会把刚弹出的键盘收掉）
    if (document.activeElement === kb && kbReal && !kbVisible()) { guess('tap-kb-gone', { curH: curH(), full: fullH[window.innerWidth] || 0 }); kb.blur(); }
    // 估计的键盘区域里点到了画面：说明键盘其实已经被收起了（安卓返回键），复位功能键条和画面
    // 键盘位置是估计的（主屏幕网页应用：页面尺寸、键盘接口都不报，键盘收起网页完全不知道）：
    // 点一下画面就当作键盘已经收起，功能键条收起、画面复位。点到另一个输入框会自动重新弹出；同一个框里接着打字点“键盘”按钮
    // （真正收起放到 touchEnd：只有单指轻点才算，滚动、缩放、长按、拖动不收）
    // 键盘接口说键盘在、可在它的区域里点到了画面（键盘真在时这里的触摸会被输入法拿走）：收起通知没来，按已收起处理
    else if (vkTop > 0 && document.activeElement === kb && e.touches[0] && e.touches[0].clientY > vkTop) { guess('tap-in-vk', { y: Math.round(e.touches[0].clientY), vkTop: Math.round(vkTop) }); kb.blur(); }
    if (!SD.sid) return;
    if (MOBILE) closeMenus();
    const ts = e.touches, n = ts.length, now = Date.now();
    if (!g) g = { at: now, max: 0, moved: false, drag: false, done: false, kbTap: kbAssumed() };
    g.max = Math.max(g.max, n);
    if (n === 1) {
      const t = P(ts[0]);
      g.x0 = g.lx = t.x; g.y0 = g.ly = t.y;
      clearTimeout(g.lp);
      if (zoomMode) {
        // 放大阅读：按下时不动对方的鼠标（要等确定是轻点还是拖动视窗）；长按不动 = 在这个位置点右键
        g.lp = setTimeout(() => {
          if (!g || g.moved || g.max !== 1) return;
          const p = normP({ x: g.x0, y: g.y0 });
          if (p) { pos.x = p.x; pos.y = p.y; posKnown = true; SD.send({ t: 'm', ...p }); }
          click(2); g.done = true; vibrate(25);
        }, 550);
      } else if (mode === 'pad') {
        // 长按不动 = 按下左键，接着拖动就是拖拽
        g.lp = setTimeout(() => {
          if (g && !g.moved && g.max === 1) { flushPos(); SD.send({ t: 'd', b: 0 }); g.drag = true; vibrate(25); }
        }, 380);
      } else {
        const p = normP(t);
        if (p) { pos.x = p.x; pos.y = p.y; posKnown = true; drawPtr(); SD.send({ t: 'm', ...p }); }
        // 直接触控和手机上的习惯一致：单指滑动 = 滚动（指针留在按下的位置，滚的就是那里的内容）；
        // 长按（震一下）之后再拖 = 按住左键拖拽；长按后不动就松手 = 右键
        g.lp = setTimeout(() => {
          if (g && !g.moved && g.max === 1) { g.hold = true; vibrate(25); }
        }, 420);
      }
    } else if (n === 2) {
      clearTimeout(g.lp);
      // 直接触控时第一根手指已经按下左键在拖：第二根手指放下就松开
      if (mode !== 'pad') endDrag();
      g.two = { d0: dist(ts), m0: mid(ts), last: mid(ts), s0: view.s, tx0: view.tx, ty0: view.ty, kind: null,
        p0: [0, 1].map((i) => ({ id: ts[i].identifier, x: ts[i].clientX, y: ts[i].clientY })) };
    } else {
      clearTimeout(g.lp);
      g.two = null;
    }
  }, { passive: false });

  // 两指手势的判定（纯函数，见上面的说明）：返回 'pinch' / 'scroll' / null（还看不出来，再等等）
  function twoKind(v1, v2, dd, mv) {
    const a = Math.hypot(v1.x, v1.y), b = Math.hypot(v2.x, v2.y), big = Math.max(a, b), small = Math.min(a, b);
    if (big < 9) return null;
    // 两指方向的夹角余弦：1 = 完全同向，-1 = 正相反
    const cos = small > 3 ? (v1.x * v2.x + v1.y * v2.y) / (a * b) : 0;
    // 两根都在动、方向大致相同：滚动（除非间距变化远大于整体位移）
    if (small > 6 && cos > 0.35 && dd < mv * 1.6) return 'scroll';
    // 方向相反：捏合
    if (small > 5 && cos < -0.25 && dd > 12) return 'pinch';
    // 一根基本没动、另一根在拉开 / 收拢：捏合
    if (small <= big * 0.3 && dd > 16 && dd > mv * 1.1) return 'pinch';
    // 拖了这么远还没分出来：按方向和哪个量大来定
    if (big > 40) return cos > 0 || dd < mv ? 'scroll' : 'pinch';
    return null;
  }

  stage.addEventListener('touchmove', (e) => {
    e.preventDefault();
    if (!g || !SD.sid) return;
    const ts = e.touches;
    if (g.max >= 3) return;
    if (ts.length >= 2 && g.two) {
      const T = g.two, m = mid(ts), d = dist(ts);
      if (!T.kind) {
        // 捏合还是滚动：先看两根手指各自往哪边走——同向是滚动，反向（或一根不动、另一根在拉开 / 收拢）是捏合；
        // 间距变化和中点位移只当旁证。以前只比这两个数：双指滚动时两指间距难免跟着变一点，很容易被当成捏合、误进放大
        const dd = Math.abs(d - T.d0), mv = Math.hypot(m.x - T.m0.x, m.y - T.m0.y);
        const v = T.p0.map((p) => { for (const t of ts) if (t.identifier === p.id) return { x: t.clientX - p.x, y: t.clientY - p.y }; return null; });
        T.kind = v[0] && v[1] ? twoKind(v[0], v[1], dd, mv) : null;
        if (T.kind === 'pinch') { T.d0 = d; T.m0 = m; sdt('log', 'gest.two', { kind: 'pinch', dd: Math.round(dd), mv: Math.round(mv) }, 'debug'); }
        else if (T.kind) { sdt('log', 'gest.two', { kind: T.kind, dd: Math.round(dd), mv: Math.round(mv) }, 'debug'); if (!zoomMode && mode !== 'pad' && view.s > 1) T.kind = 'pan'; }
        if (T.kind) g.moved = true;
        // 放大阅读里鼠标不跟手指：滚之前先把它放到两指中间，滚的才是手指下面那块
        if (T.kind === 'scroll' && zoomMode) { const p = normP(T.m0); if (p) { pos.x = p.x; pos.y = p.y; posKnown = true; SD.send({ t: 'm', ...p }); } }
      }
      if (T.kind === 'pinch') {
        // 以两指中点为锚点缩放，同时跟着中点平移
        const o = origin();
        const s = Math.min(6, Math.max(1, T.s0 * d / T.d0));
        // 画面被软键盘上推了 lift：纵向原点要算上它，不然缩放时画面跟着手指漂
        const oy = o.y - lift;
        const px = (T.m0.x - o.x - T.tx0) / T.s0, py = (T.m0.y - oy - T.ty0) / T.s0;
        view.s = s; view.tx = m.x - o.x - px * s; view.ty = m.y - oy - py * s;
        applyView();
      } else if (T.kind === 'pan') {
        view.tx += m.x - T.last.x; view.ty += m.y - T.last.y;
        applyView();
      } else if (T.kind === 'scroll') {
        // 手指往上推 = 内容往下滚（和手机上的习惯一致）
        SD.send({ t: 'w', dx: Math.round((T.last.x - m.x) * 2.5), dy: Math.round((T.last.y - m.y) * 2.5) });
      }
      T.last = m;
      return;
    }
    if (ts.length !== 1 || g.two) return;   // 双指收回剩一根：不再当单指处理，免得指针乱跳
    const t = P(ts[0]);
    if (!g.moved && Math.hypot(t.x - g.x0, t.y - g.y0) < 7) return;
    if (!g.moved) {
      g.moved = true;
      if (!g.drag) clearTimeout(g.lp);
      if (!zoomMode && mode !== 'pad' && !g.done) { if (g.hold) { SD.send({ t: 'd', b: 0 }); g.drag = true; } else g.scroll = true; }
    }
    if (zoomMode) {
      // 放大阅读：单指拖动只挪视窗
      panBy(t.x - g.lx, t.y - g.ly);
    } else if (mode === 'pad') {
      const c = content();
      if (!c) return;
      const dx = t.x - g.lx, dy = t.y - g.ly;
      // 简单的指针加速：手指划得快，指针走得远
      const k = 1.1 + Math.min(1.8, Math.hypot(dx, dy) / 10);
      pos.x = Math.min(1, Math.max(0, pos.x + (dx * k) / (c.w * view.s)));
      pos.y = Math.min(1, Math.max(0, pos.y + (dy * k) / (c.h * view.s)));
      sendPos();
      follow();
    } else if (g.scroll) {
      // 手指往上推 = 内容往下滚（和双指滚动同一个换算）
      SD.send({ t: 'w', dx: Math.round((g.lx - t.x) * 2.5), dy: Math.round((g.ly - t.y) * 2.5) });
    } else {
      const p = normP(t);
      if (p) { pos.x = p.x; pos.y = p.y; sendPos(); }
    }
    g.lx = t.x; g.ly = t.y;
  }, { passive: false });

  function touchEnd(e) {
    e.preventDefault();
    if (!g) return;
    if (e.touches.length) return;
    clearTimeout(g.lp);
    const quick = Date.now() - g.at < 280;
    if (e.type === 'touchcancel') endDrag();
    else if (g.max >= 3) { if (quick && !g.moved) toggleKb(); }
    else if (g.max === 2) {
      // 双指轻点 = 右键（直接触控时点在两指中点）
      if (g.two && !g.two.kind && Date.now() - g.at < 350) {
        if (!padNow()) { const p = normP(g.two.m0); if (p) { pos.x = p.x; pos.y = p.y; SD.send({ t: 'm', ...p }); } }
        else flushPos();
        click(2);
      }
      endDrag();
      // 捏合收尾：差一点回到原大小的直接吸回去，免得卡在 1.05 倍退不出放大
      if (g.two && g.two.kind === 'pinch' && view.s > 1 && view.s < 1.12) resetView();
    } else if (g.drag) endDrag();
    // 直接触控：长按后没拖就松手 = 右键
    else if (g.hold && !g.moved) click(2);
    else if (!g.moved && !g.done) {
      // 键盘位置靠估计（主屏幕网页应用里收不到键盘信号）：单指轻点画面就当作键盘已经收起，功能键条收起、画面复位。
      // 记下这时的光标位置：之后光标换了一行或换了输入框（点到了别的输入位置）才重新弹键盘
      if (g.kbTap && g.max === 1 && kbAssumed()) { guess('tap-assumed', { top: kbTop(), y: Math.round(g.y0) }); tfPrevRect = focusRect; kb.blur(); tfReentry = Date.now(); }
      // 输入框占着焦点、却没有任何迹象表明键盘在（既没量到、也不在“估计键盘在”的状态）：放掉焦点。
      // 不然功能键条一直贴在底部，之后每点一下画面系统都会把键盘再弹出来
      else if (g.max === 1 && document.activeElement === kb && !(vkTop > 0 || kbVisible()) && Date.now() - kbFocusAt > 600) { guess('tap-stale-focus', { sinceFocus: Date.now() - kbFocusAt }); kb.blur(); }
      if (padNow()) flushPos();
      // 放大阅读：点哪儿就是哪儿（按下时没动过鼠标，这里补上）
      else if (zoomMode) { const p = normP({ x: g.x0, y: g.y0 }); if (p) { pos.x = p.x; pos.y = p.y; posKnown = true; drawPtr(); SD.send({ t: 'm', ...p }); } }
      click(0);
    }
    g = null;
    // 键盘弹着时点了别处（换了个输入框）：需要的话重新上推
    if (lift || kbOn) setTimeout(updateLift, 60);
  }
  stage.addEventListener('touchend', touchEnd, { passive: false });
  stage.addEventListener('touchcancel', touchEnd, { passive: false });

  // 画面尺寸、窗口尺寸（横竖屏）、远端分辨率变了：重新限制缩放范围、重画指针
  // 方向按钮选的方向 ≠ 手机实际方向：把 #v-remote 转 90° 铺满（样式在 mobile.css 的 html.rot）。
  // 软键盘只能按手机实际方向弹：键盘弹着时先转回来（画面等比缩小摆在键盘上方），收起后再转回去
  let rotHold = 0;
  function syncRot() {
    const F = window.vdFit, de = document.documentElement;
    de.style.setProperty('--rw', window.innerHeight + 'px');
    de.style.setProperty('--rh', window.innerWidth + 'px');
    const want = !!(MOBILE && !PREVIEW && F && F.phone && SD.sid && !kbOn && Date.now() >= rotHold
      && (F.orient === 'p') !== matchMedia('(orientation: portrait)').matches);
    if (want === RT.on) return;
    RT.set(want);
    de.classList.toggle('rot', want);
    view.s = 1; view.tx = view.ty = 0;
  }
  const relayout = () => { syncRot(); applyView(); placeBall(); placeKeys(); };
  if (window.vdFit && window.vdFit.onOrient) window.vdFit.onOrient(() => { relayout(); paintOrient(); });
  window.addEventListener('resize', relayout);
  window.addEventListener('orientationchange', () => setTimeout(relayout, 300));
  video.addEventListener('resize', relayout);
  video.addEventListener('loadedmetadata', relayout);
  SD.on('host', (m) => {
    if (m.t === 'cursor') drawPtr();
    // 连上了（收到对方第一条屏幕信息）：按方向按钮的选择摆画面
    else if (m.t === 'info') { relayout(); paintOrient(); }
    // 指针被被控端本机挪动了（比如被控端的人把鼠标挪到这块虚拟屏上，当无线副屏用）：画到它实际的位置。
    // 正在触摸操作时不跟（那时指针是我们自己在挪）
    else if (m.t === 'cpos' && !g && typeof m.x === 'number') { pos.x = m.x; pos.y = m.y; posKnown = true; drawPtr(); }
  });
  SD.on('begin', () => { lift = 0; focusRect = null; relayout(); resetView(); posKnown = false; pos.x = pos.y = 0.5; ptrKey = ''; drawPtr(); });
  SD.on('close', () => { releaseMods(); g = null; posKnown = false; ptr.hidden = true; resetView(); keysPinned = false; setKeys(false); kb.blur(); closeMenus(); setTimeout(relayout, 0); });

  // ================= 软键盘 =================
  const kb = $('#soft-kb');
  kb.setAttribute('enterkeyhint', 'send');
  kb.setAttribute('aria-label', '向远端输入文字');
  const CHARKEY = /^[a-z0-9`\-=[\]\\;',./]$/;
  // 输入框里一直留一个看不见的字符：很多安卓输入法在框是空的时候把“发送”键置灰按不了，
  // 以前每打一个字就把框清空，所以“发送”永远是灰的。读内容时把它去掉
  const Z = '\u200b';
  const typed = () => kb.value.split(Z).join('');
  function reset() { kb.value = Z; try { kb.setSelectionRange(1, 1); } catch {} }
  function sendText(s) {
    if (!s) return;
    // 按着 Ctrl / Alt / Win 时打一个字母：当成组合键（Ctrl+C 之类），而不是输入文字
    if (anyMod() && [...s].length === 1 && CHARKEY.test(s.toLowerCase())) {
      SD.send({ t: 'c', keys: [s.toLowerCase()] });
    } else SD.send({ t: 't', s });
    consumeMods();
  }
  // 回车时先把输入法还没上屏的字发掉（见 enter），之后输入法照样会把这段字上屏（compositionend / input），
  // 紧接着的这一下要吞掉，不然会发两遍。只吞回车后半秒内的，免得哪个输入法不发 compositionend 误吞后面正常打的字
  let skipEnd = false, skipTimer = 0, bsSent = false;
  kb.addEventListener('compositionstart', () => { skipEnd = false; });
  kb.addEventListener('input', (e) => {
    if (e.isComposing) return;   // 输入法还在组字：等 compositionend
    // 留着的那个字符被删掉了：是退格（上面 keydown / beforeinput 没拦到的输入法）
    // （beforeinput 已经发过这一下退格、只是没拦住删除的，不再发）
    if (kb.value === '') { reset(); if (!skipEnd && !bsSent) pressKey('backspace'); bsSent = false; return; }
    const v = typed();
    reset();
    if (skipEnd) return;
    sendText(v);
  });
  kb.addEventListener('compositionend', () => {
    const v = typed();
    reset();
    lastCommit = v;
    if (skipEnd) return;
    sendText(v);
  });
  // 回车（键盘上的“发送”）：中文输入法打字母时一直处在组字状态，以前回车只被拿去上屏、没发给远端，
  // 输完锁屏密码还得收起键盘去点确认。现在先把字发出去再按回车
  function enter(e) {
    e.preventDefault();
    const v = typed();
    if (v) {
      if (e.isComposing || e.keyCode === 229) { skipEnd = true; clearTimeout(skipTimer); skipTimer = setTimeout(() => { skipEnd = false; }, 500); }
      reset();
      sendText(v);
    }
    pressKey('return');
  }
  // 组字中的回车谁来管：组的是字母数字（拼音、英文、密码）就当“发送”；组的是别的（日文假名转换等），回车是输入法自己要用的，不拦
  const ASCII = /^[\x20-\x7e]+$/;
  let lastCommit = '';
  function imeOwnsEnter(e) {
    if (!(e.isComposing || e.keyCode === 229)) return false;
    // Safari 可能先上屏（compositionend）再来回车：看刚上屏的那段
    const v = typed() || lastCommit;
    return !!v && !ASCII.test(v);
  }
  const KBKEYS = { Backspace: 'backspace', Enter: 'return', Tab: 'tab', Escape: 'escape', ArrowLeft: 'left', ArrowRight: 'right', ArrowUp: 'up', ArrowDown: 'down', Delete: 'delete', Home: 'home', End: 'end', PageUp: 'pageup', PageDown: 'pagedown' };
  kb.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') { const own = imeOwnsEnter(e); lastCommit = ''; return own ? undefined : enter(e); }
    if (e.isComposing || e.keyCode === 229) return;
    const k = KBKEYS[e.key];
    if (k && !typed()) { e.preventDefault(); pressKey(k); }
  });
  // 有的安卓输入法退格 / 回车不发 keydown（keyCode 229），只发 beforeinput
  kb.addEventListener('beforeinput', (e) => {
    if (e.inputType === 'insertLineBreak' || e.inputType === 'insertParagraph') { const own = imeOwnsEnter(e); lastCommit = ''; return own ? undefined : enter(e); }
    if (e.isComposing || typed()) return;
    const k = { deleteContentBackward: 'backspace', deleteContentForward: 'delete', insertLineBreak: 'return', insertParagraph: 'return' }[e.inputType];
    if (k) {
      e.preventDefault(); pressKey(k);
      // 有的浏览器 / 输入法拦不住这次删除，紧接着的 input 会看到框空了：别再按一次退格
      if (k === 'backspace') { bsSent = true; setTimeout(() => { bsSent = false; }, 0); }
    }
  });
  function pressKey(k) {
    SD.send({ t: 'c', keys: [k] });
    consumeMods();
  }
  let kbOn = false;
  // 软键盘这会儿是不是真的在屏幕上：可视高度比“没键盘时的高度”矮了两成以上就是键盘占着。
  // 以前拿可视高度和页面高度比，可有的浏览器（不认 interactive-widget）弹键盘时页面也一起变矮，两者一比永远差不多，
  // 就一直以为键盘没出来：自动弹出的键盘被收回去、画面也不上推。没键盘时的高度按横竖屏各记一份
  // 按页面宽度分别记：键盘只改高度不改宽度，转屏、折叠屏开合时宽度才变（这个浏览器弹键盘时页面变矮，按横竖屏判断不可靠）
  const fullH = {};
  // iPhone / iPad：网页自己弹不出键盘（只认点击当下），自动弹失败要退回气泡
  const IOS = /iP(hone|ad|od)/.test(navigator.userAgent) || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1);
  const curH = () => (window.visualViewport ? window.visualViewport.height : window.innerHeight);
  function noteFull() {
    // 输入框没焦点时的高度就是“没键盘”的高度（取最大的，地址栏收起时会更高）
    if (document.activeElement === kb) return;
    const k = window.innerWidth;
    fullH[k] = Math.max(fullH[k] || 0, curH(), window.innerHeight);
  }
  function kbVisible() {
    const base = fullH[window.innerWidth];
    // 这个宽度还没记过（比如键盘弹着时转了屏）：按屏幕尺寸估一个，阈值放宽给地址栏留余地
    if (!base) {
      const sh = window.innerWidth > window.innerHeight * 1.2 ? Math.min(screen.width, screen.height) : Math.max(screen.width, screen.height);
      return curH() < sh * 0.6;
    }
    return curH() < base * 0.8;
  }
  // 有的环境（比如从主屏幕入口打开的网页应用）键盘直接盖在页面上，页面尺寸完全不变，网页感知不到键盘：
  // 输入框拿到焦点 0.5 秒后页面还没变矮，就当作键盘盖着，按估计的键盘上沿摆功能键条、上推画面
  // kbReal：这次弹键盘时页面尺寸真的变过；kbResizes：这个页面见过键盘让页面变矮（那就不是“盖在上面”的环境，不用估计）
  let kbFocusAt = 0, kbReal = false, kbResizes = false;
  const STANDALONE = matchMedia('(display-mode: standalone)').matches || matchMedia('(display-mode: fullscreen)').matches;
  // Chrome 94+ 的键盘接口：主屏幕网页应用里打开“键盘盖在页面上”，键盘每次弹出 / 收起都会报准确的位置。
  // 报过一次就以它为准（不再估计）；收起时（高度变 0）放掉焦点，功能键条跟着收起、画面复位
  const VK = STANDALONE && !IOS && 'virtualKeyboard' in navigator ? navigator.virtualKeyboard : null;
  let vkWorks = false, vkTop = 0, vkHideT = 0;
  if (VK) {
    try { VK.overlaysContent = true; } catch {}
    VK.addEventListener('geometrychange', () => {
      const r = VK.boundingRect;
      clearTimeout(vkHideT);
      // 高度很小或者在屏幕最底下都算收起
      const gone = !r || r.height < window.innerHeight * 0.1 || r.y >= window.innerHeight - 4;
      if (!gone) {
        vkWorks = true;
        vkTop = r.y;
      } else {
        vkTop = 0;
        // 切输入法、换键盘布局时会短暂报 0：等 0.3 秒还是 0 才算真的收起；刚弹出 0.6 秒内的不算
        vkHideT = setTimeout(() => {
          const r2 = VK.boundingRect;
          const still = !r2 || r2.height < window.innerHeight * 0.1;
          if (vkWorks && still && document.activeElement === kb && Date.now() - kbFocusAt > 600) { guess('vk-gone', { sinceFocus: Date.now() - kbFocusAt }); kb.blur(); }
          placeKeys(); updateLift();
        }, 300);
      }
      placeKeys(); updateLift();
      sdt('log', 'kb.vk', { x: r && Math.round(r.x), y: r && Math.round(r.y), w: r && Math.round(r.width), h: r && Math.round(r.height), ih: window.innerHeight, gone, focus: document.activeElement === kb });
      noteAssumed('vk');
    });
  }
  function kbAssumed() {
    return STANDALONE && !IOS && !vkWorks && !kbResizes && document.activeElement === kb && !kbReal && !kbVisible() && Date.now() - kbFocusAt > 450;
  }
  // 只是记录：“假定键盘在”这个判断什么时候成立、什么时候不成立了（判断本身在 kbAssumed，这里不改它）
  let assumedWas = false, estTopWas = 0;
  function noteAssumed(where) {
    try {
      const a = kbAssumed();
      if (a === assumedWas) return;
      assumedWas = a;
      guess(a ? 'assume-on' : 'assume-off', { where });
      sdt('snap', 'kb.' + (a ? 'assume-on' : 'assume-off'));
    } catch {}
  }
  function kbUp() { return document.activeElement === kb && (vkTop > 0 || kbVisible() || kbAssumed()); }
  // 键盘上沿（页面坐标）：真的感知到键盘时用可视区域底部；估计时竖屏约在 58%、横屏约在 42% 高度处
  function kbTop() {
    const v = window.visualViewport;
    const b = v ? v.offsetTop + v.height : window.innerHeight;
    if (vkTop > 0 && document.activeElement === kb) return Math.min(b, vkTop);
    if (!kbAssumed()) return b;
    const H = fullH[window.innerWidth] || window.innerHeight;
    const est = Math.min(b, Math.round(H * (window.innerWidth > window.innerHeight ? 0.42 : 0.58)));
    // 估出来的键盘上沿变了才记一条（这个函数调用很频繁）
    if (est !== estTopWas) { estTopWas = est; guess('est-top', { top: est, H, bottom: Math.round(b), land: window.innerWidth > window.innerHeight }); }
    return est;
  }
  // 诊断：每次弹键盘记一次页面尺寸，方便按实际数据调估计值（只有尺寸和浏览器标识）
  // （以前经信令发 diag，现在进飞行记录仪的环形缓冲；浏览器标识在环境指纹里，不用每次带）
  function diagKb() {
    const v = window.visualViewport;
    sdt('log', 'kb.open', { iw: window.innerWidth, ih: window.innerHeight, vh: v ? Math.round(v.height) : null, vt: v ? Math.round(v.offsetTop) : null, full: fullH[window.innerWidth] || 0, sh: screen.height, real: kbReal, resizes: kbResizes, vk: !!VK, vkWorks, vkTop: Math.round(vkTop), standalone: matchMedia('(display-mode: standalone)').matches, visible: kbVisible(), assumed: kbAssumed(), top: kbTop() });
  }
  noteFull();
  window.addEventListener('resize', noteFull);
  window.addEventListener('orientationchange', () => setTimeout(noteFull, 400));
  // 进出全屏：高度整体变了，基准作废重新记
  function toggleKb(on) {
    // 焦点在输入框上、键盘却没出来（iOS 上网页自己弹不出来）：这一下当“弹出”
    // 估计键盘弹着时网页分不清它在不在（可能已被系统收起）：一律当“重新弹出”（真想收起用系统返回键）
    on = on === undefined ? (kbAssumed() || !kbUp()) : on;
    // 已经有焦点的输入框再 focus() 弹不出键盘：先放掉焦点
    sdt('log', 'kb.toggle', { on, focus: document.activeElement === kb, vkTop: Math.round(vkTop), visible: kbVisible(), assumed: kbAssumed(), tapAgo: lastTap ? Date.now() - lastTap : null }, 'debug');
    if (on && document.activeElement === kb && !(vkTop > 0 || kbVisible())) kb.blur();
    if (on) { reset(); kb.focus({ preventScroll: true }); if (MOBILE) setKeys(true); }
    else kb.blur();
  }
  kb.addEventListener('focus', () => {
    kbOn = true; kbFocusAt = Date.now(); kbReal = false;
    document.documentElement.classList.add('kb-on'); relayout();
    // 页面尺寸一直没变的环境：过一会儿按估计的键盘位置摆功能键条、上推画面
    setTimeout(() => { placeKeys(); updateLift(); noteAssumed('focus+500'); }, 500);
    setTimeout(() => { placeKeys(); updateLift(); diagKb(); noteAssumed('focus+1200'); }, 1200);
  });
  kb.addEventListener('blur', () => {
    vkTop = 0;
    kbOn = false; document.documentElement.classList.remove('kb-on'); placeKeys(); updateLift();
    noteAssumed('blur');
    // 键盘收起：稍等一下再把画面转回方向按钮选的方向（点“键盘”按钮重新弹出时会先失焦再聚焦，别来回转）
    rotHold = Date.now() + 320;
    setTimeout(relayout, 340);
    // 跟着键盘出来的功能键条一起收起（稍等一下：点“键盘”按钮重新弹出时会先失焦再聚焦）
    setTimeout(() => { if (!keysPinned && keysOn && document.activeElement !== kb) setKeys(false); }, 300);
  });
  $('#r-kb').onclick = () => toggleKb(true);

  // 远端焦点进了输入框（锁屏密码框、文本框）就弹出软键盘：被控端盯着焦点，变了发 {t:'tfocus', on}。
  // 浏览器只允许在“刚点过屏幕”之后由网页弹键盘：4 秒内点过就直接弹，否则浮出一个“键盘”气泡，点一下弹
  let lastTap = 0, kbHint = null, hintT = 0;
  document.addEventListener('touchend', () => { lastTap = Date.now(); }, true);
  // “键盘”气泡：连着的时候一直在，可以拖到顺手的地方（位置记住），点一下弹出 / 收起软键盘。
  // 对方的焦点进了输入框时它闪几秒提醒一下（以前是这时才冒出来、8 秒后消失，想打字时常常找不到它）
  const KB_SZ = 46;
  let kbPos = { x: 0, y: 0 };
  function placeHint() {
    if (!kbHint || kbHint.hidden) return;
    const W = RT.W(), H = RT.H();
    // 键盘弹着时别被它盖住：竖着用时让到键盘和功能键条上面
    const vvh = !RT.on && window.visualViewport ? window.visualViewport.height : H;
    const maxY = (document.activeElement === kb ? Math.min(H, vvh) - 56 : H) - KB_SZ - 6;
    const x = Math.max(6, Math.min((store.kx == null ? 1 : store.kx) * W, W - KB_SZ - 6));
    const y = Math.max(6, Math.min((store.ky == null ? 0.62 : store.ky) * H, maxY));
    kbPos = { x, y };
    kbHint.style.transform = `translate(${x}px, ${y}px)`;
  }
  function hint(show) {
    if (!kbHint) {
      kbHint = document.createElement('button');
      kbHint.id = 'm-kbhint';
      kbHint.type = 'button';
      kbHint.title = '键盘';
      kbHint.innerHTML = '<svg viewBox="0 0 24 24"><rect x="2.5" y="6" width="19" height="12" rx="2.4"/><path d="M6 9.5h.01M9 9.5h.01M12 9.5h.01M15 9.5h.01M18 9.5h.01M6 12.5h.01M9 12.5h.01M12 12.5h.01M15 12.5h.01M18 12.5h.01M8 15.3h8"/></svg>';
      kbHint.hidden = true;
      $('#v-remote').append(kbHint);
      let d = null, dragged = false, wasUp = false;
      kbHint.addEventListener('pointerdown', (e) => {
        // 不让这一下把输入框的焦点抢走（键盘会先收起再弹出）
        e.preventDefault(); e.stopPropagation();
        // 按下这一刻键盘算不算开着：输入框有焦点，并且要么感知到键盘在、要么这个环境根本感知不到键盘（那就信焦点）。
        // 只有“感知得到、而且确实没在”（比如用系统返回键收起后焦点还留着）才当它是关着的
        wasUp = document.activeElement === kb && (kbUp() || !(vkWorks || kbResizes));
        kbHint.setPointerCapture(e.pointerId);
        d = { id: e.pointerId, x: e.clientX, y: e.clientY, cx: kbPos.x, cy: kbPos.y, moved: false };
      });
      kbHint.addEventListener('pointermove', (e) => {
        if (!d || e.pointerId !== d.id) return;
        const m = RT.delta(e.clientX - d.x, e.clientY - d.y);
        if (!d.moved && Math.hypot(m.x, m.y) < 6) return;
        d.moved = true;
        kbPos = { x: d.cx + m.x, y: d.cy + m.y };
        kbHint.style.transform = `translate(${kbPos.x}px, ${kbPos.y}px)`;
      });
      const up = (e) => {
        if (!d || e.pointerId !== d.id) return;
        const moved = d.moved;
        d = null;
        if (moved) { store.kx = kbPos.x / RT.W(); store.ky = kbPos.y / RT.H(); save(); placeHint(); sdt('log', 'kb.bubble-move', { x: +store.kx.toFixed(2), y: +store.ky.toFixed(2) }, 'debug'); }
        dragged = moved;
      };
      kbHint.addEventListener('pointerup', up);
      kbHint.addEventListener('pointercancel', up);
      // 弹键盘放在 click 里做：iPhone 只认点击当下由网页弹的键盘
      kbHint.addEventListener('click', (e) => { e.stopPropagation(); if (dragged) { dragged = false; return; } kbHint.classList.remove('ping'); sdt('log', 'kb.bubble-tap', { close: wasUp }, 'debug'); toggleKb(!wasUp); });
      window.addEventListener('resize', placeHint);
      if (window.visualViewport) window.visualViewport.addEventListener('resize', placeHint);
    }
    kbHint.hidden = !show;
    placeHint();
  }
  const ping = (on) => {
    if (!kbHint) return;
    clearTimeout(hintT);
    kbHint.classList.toggle('ping', !!on);
    if (on) hintT = setTimeout(() => kbHint.classList.remove('ping'), 8000);
  };
  if (MOBILE && !PREVIEW) {
    // 通道通了（收到被控端第一条屏幕信息）再请它开始盯焦点；老版本被控端不认这条，什么都不会发生
    // wasOn：上一次报的是不是在输入框里——只有刚进输入框才提醒，光标挪了只跟着调画面
    let asked = false, wasOn = false;
    SD.on('begin', () => { hint(false); asked = false; wasOn = false; });
    SD.on('host', (m) => {
      if (m.t === 'info' && !asked) { asked = true; SD.send({ t: 'tfocus' }); hint(true); }
      if (m.t !== 'tfocus') return;
      // 输入框挪了 / 换了：键盘弹着时跟着重新上推
      focusRect = m.on && Array.isArray(m.rect) ? m.rect : null;
      updateLift();
      // 点画面收键盘的这一下本身会挪动光标：同一行里的变化不算，换了一行或换了输入框才算重新进入
      const far = (a, b) => !a || !b || Math.abs((a[1] + a[3] / 2) - (b[1] + b[3] / 2)) > Math.max(a[3], b[3], 0.02);
      const reentry = m.on && Date.now() - tfReentry < 3000 && far(m.rect, tfPrevRect);
      const entered = m.on && (!wasOn || reentry);
      sdt('log', 'kb.tfocus', { on: !!m.on, entered: !!entered, reentry: !!reentry, wasOn, tapAgo: lastTap ? Date.now() - lastTap : null, focus: document.activeElement === kb }, 'debug');
      if (reentry) tfReentry = 0;
      wasOn = !!m.on;
      if (!m.on) return ping(false);
      if (!entered) return;
      if (document.activeElement === kb && (vkTop > 0 || kbVisible() || kbAssumed())) return;
      // 不自动弹键盘（点一下、双指滚动、捏合都会让对方的焦点一抖，被当成“进了输入框”）：只让气泡闪几秒提醒，点它才弹
      sdt('log', 'kb.hint', { tapAgo: lastTap ? Date.now() - lastTap : null });
      ping(true);
    });
    kb.addEventListener('focus', () => { ping(false); if (kbHint) kbHint.classList.add('on'); setTimeout(placeHint, 350); });
    kb.addEventListener('blur', () => { if (kbHint) kbHint.classList.remove('on'); setTimeout(placeHint, 350); });
    SD.on('close', () => { hint(false); ping(false); wasOn = false; });
  }
  // 软键盘弹出时页面不要被顶上去：画面固定不动，功能键条贴在键盘上沿
  const vv = window.visualViewport;
  if (vv) {
    // 键盘被系统收起后（可视区域恢复原高）主动放掉输入框焦点，免得之后点画面又弹出来
    let kbShown = false;
    vv.addEventListener('resize', () => {
      noteFull();
      const shown = kbVisible();
      if (shown && document.activeElement === kb) kbReal = kbResizes = true;
      if (kbShown && !shown && document.activeElement === kb) { guess('vv-restored', { curH: curH(), full: fullH[window.innerWidth] || 0 }); kb.blur(); }
      kbShown = shown;
      placeKeys(); follow(); updateLift();
      noteAssumed('vv');
    });
    vv.addEventListener('scroll', placeKeys);
  }
  window.addEventListener('scroll', () => { if (!$('#v-remote').hidden && (window.scrollX || window.scrollY)) window.scrollTo(0, 0); });

  // ================= 功能键条 =================
  const keys = document.createElement('div');
  keys.id = 'm-keys';
  keys.hidden = true;
  const isMacRemote = () => !!(SD.dev && SD.dev.platform === 'darwin');
  const cmd = () => (isMacRemote() ? 'meta' : 'control');
  const KEYDEFS = [
    ['键盘', () => toggleKb(), '弹出 / 收起软键盘'],
    ['Esc', 'escape'], ['Tab', 'tab'],
    ['Ctrl', { mod: 'control' }], ['Shift', { mod: 'shift' }], ['Alt', { mod: 'alt' }], ['Win', { mod: 'meta' }],
    ['←', 'left'], ['↑', 'up'], ['↓', 'down'], ['→', 'right'],
    ['⌫', 'backspace'], ['Del', 'delete'], ['↵', 'return'],
    ['Home', 'home'], ['End', 'end'], ['PgUp', 'pageup'], ['PgDn', 'pagedown'],
    ['复制', () => combo([cmd(), 'c'])], ['粘贴', () => combo([cmd(), 'v'])], ['剪切', () => combo([cmd(), 'x'])],
    ['全选', () => combo([cmd(), 'a'])], ['撤销', () => combo([cmd(), 'z'])],
    ['Ctrl+Alt+Del', () => combo(['control', 'alt', 'delete'])],
    ...Array.from({ length: 12 }, (_, i) => ['F' + (i + 1), 'f' + (i + 1)]),
    ['PrtSc', 'printscreen'], ['Ins', 'insert'],
    ['✕', () => { keysPinned = false; setKeys(false); toggleKb(false); }, '收起'],
  ];
  function combo(list) {
    SD.send({ t: 'c', keys: list });
    consumeMods();
  }
  const row = document.createElement('div');
  row.className = 'row';
  for (const [label, act, title] of KEYDEFS) {
    const b = document.createElement('button');
    b.type = 'button';
    b.tabIndex = -1;
    b.textContent = label;
    if (title) b.title = title;
    if (act && act.mod) b.dataset.mod = act.mod;
    // 点按钮时不要抢走输入框的焦点（否则软键盘会收起）
    b.addEventListener('mousedown', (e) => e.preventDefault());
    b.addEventListener('click', (e) => {
      e.preventDefault();
      if (typeof act === 'function') act();
      else if (act.mod) setMod(act.mod, (mods[act.mod] + 1) % 3);
      else pressKey(act);
      vibrate(8);
    });
    row.appendChild(b);
  }
  keys.appendChild(row);
  $('#v-remote').appendChild(keys);
  let keysOn = false;
  // 功能键条是在菜单里手动打开的：键盘收起时也保留。跟着键盘带出来的，键盘收起就收起（不然挡住画面底部点不到）
  let keysPinned = false;
  function setKeys(on) {
    // 收起键条时松开上面按着的 Ctrl / Alt / Win，不然远端一直按着、界面上也看不到
    if (!on && keysOn) releaseMods();
    keysOn = on;
    keys.hidden = !on;
    // Win 键的名字跟着远端系统走
    const w = keys.querySelector('[data-mod="meta"]');
    if (w) w.textContent = isMacRemote() ? '⌘' : 'Win';
    keysBtn && keysBtn.classList.toggle('on', on);
    placeKeys();
  }
  function placeKeys() {
    if (!keysOn) return;
    const vvp = window.visualViewport;
    // 贴在软键盘上沿（感知不到键盘时用估计的位置）
    // （画面转着的时候没有软键盘：贴在画面底部）
    const bottom = RT.on ? RT.H() : vvp ? kbTop() : window.innerHeight;
    keys.style.top = Math.round(bottom - keys.offsetHeight) + 'px';
  }

  // ================= 悬浮球 + 菜单（只在手机上） =================
  let ball = null, menu = null, keysBtn = null, zoomBtn = null, orientBtn = null;
  // 方向按钮上写的是“点了会变成什么”；平板 / 无线副屏不归这套逻辑管，不显示
  function paintOrient() {
    if (!orientBtn) return;
    const F = window.vdFit;
    orientBtn.hidden = !(F && F.phone);
    if (F) orientBtn.querySelector('span').textContent = F.orient === 'p' ? '切到横屏' : '切到竖屏';
  }
  // 标题栏（工具栏）显示 / 隐藏：长按悬浮球，或悬浮球菜单里的“工具栏”；展开后点画面等别处收起。via 只是记录用
  const barOn = () => document.documentElement.classList.contains('bar-open');
  function setBar(on, via) {
    if (barOn() === !!on) return;
    document.documentElement.classList.toggle('bar-open', !!on);
    // 标题栏收起时，开着的下拉也一起收（以前下拉会留在画面上，只能再把标题栏叫出来关）
    if (!on && window.sdBar) window.sdBar.closePops();
    if (menu) { const b = menu.querySelector('[data-act="bar"]'); if (b) b.classList.toggle('on', !!on); }
    sdt('log', 'ui.bar', { on: on ? 1 : 0, via: via || '' });
  }
  // 连接质量小胶囊（信号格 + 延时）单独显示 / 隐藏，记在本机
  function setHud(on, via) {
    document.documentElement.classList.toggle('hud-off', !on);
    if (!on && window.sdBar && window.sdBar.hud) window.sdBar.hud(false);
    if (menu) { const b = menu.querySelector('[data-act="hud"]'); if (b) b.classList.toggle('on', !!on); }
    if (via) { store.hud = !!on; save(); sdt('log', 'ui.hud-show', { on: on ? 1 : 0, via }); }
  }
  function closeMenus() {
    if (menu) menu.hidden = true;
    setBar(false, 'away');
  }
  function placeBall() {
    if (!ball) return;
    const W = RT.W(), H = RT.H(), sz = 44;
    let x = store.bx == null ? W - sz - 10 : store.bx * W, y = store.by == null ? H * 0.35 : store.by * H;
    // 贴边：左右两边哪个近贴哪个
    x = x + sz / 2 < W / 2 ? 6 : W - sz - 6;
    y = Math.min(H - sz - 10, Math.max(10, y));
    ball.style.transform = `translate(${x}px, ${y}px)`;
    ball._x = x; ball._y = y;
    // 应用窗口也按新的画面尺寸摆回屏内（初始化时它还没建好：跳过）
    try { appwin.place(); } catch (e) {}
  }
  function placeMenu() {
    if (!menu || menu.hidden) return;
    const W = RT.W(), H = RT.H();
    const mw = menu.offsetWidth, mh = menu.offsetHeight;
    let x = ball._x < W / 2 ? ball._x + 52 : ball._x - mw - 8;
    let y = Math.min(H - mh - 8, Math.max(8, ball._y - 20));
    x = Math.min(W - mw - 8, Math.max(8, x));
    menu.style.left = x + 'px'; menu.style.top = y + 'px';
  }
  function setMode(m) {
    mode = m;
    store.mode = m; save();
    menu && menu.querySelectorAll('[data-mode]').forEach((b) => b.classList.toggle('on', b.dataset.mode === m));
    drawPtr();
  }
  if (MOBILE && !PREVIEW) {
    ball = document.createElement('button');
    ball.id = 'm-ball';
    ball.type = 'button';
    ball.title = '菜单';
    ball.innerHTML = '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="3.2"/><path d="M12 2.8v3M12 18.2v3M2.8 12h3M18.2 12h3"/></svg>';
    menu = document.createElement('div');
    menu.id = 'm-menu';
    menu.hidden = true;
    menu.innerHTML = `
      <div class="seg"><button data-mode="pad">触控板</button><button data-mode="direct">直接触控</button></div>
      <div class="grid">
        <button data-act="orient">⟳<span>切到横屏</span></button>
        <button data-act="stage">▣<span>调度模式</span></button>
        <button data-act="zoom" hidden>1:1<span>还原缩放</span></button>
        <button data-act="bar">☰<span>工具栏</span></button>
        <button data-act="hud"><svg viewBox="0 0 20 16"><rect x="0" y="11" width="3.5" height="5" rx="1"/><rect x="5.5" y="7.5" width="3.5" height="8.5" rx="1"/><rect x="11" y="4" width="3.5" height="12" rx="1"/><rect x="16.5" y="0" width="3.5" height="16" rx="1"/></svg><span>连接质量</span></button>
        <button data-act="report">!<span>报告问题</span></button>
        <button data-act="close" class="danger">✕<span>断开</span></button>
      </div>`;
    $('#v-remote').append(ball, menu);
    // 连接质量从标题栏里拿出来，单独浮在画面上（标题栏平时是收着的）；id 不变，app.js 照旧按 id 找它
    { const hw = $('#hudw'); if (hw) $('#v-remote').append(hw); }
    setHud(store.hud !== false);
    zoomBtn = menu.querySelector('[data-act="zoom"]');
    orientBtn = menu.querySelector('[data-act="orient"]');
    paintOrient();
    menu.querySelector('[data-act="stage"]').classList.toggle('on', !!store.stage);
    if (document.documentElement.classList.contains('embed') || $('#r-close').hidden) menu.querySelector('[data-act="close"]').hidden = true;
    // 键盘、功能键条跟着对方的输入框自动出来，应用有单独的气泡：菜单里不再放这几项，也不放手柄状态和操作提示
    menu.addEventListener('click', (e) => {
      const b = e.target.closest('button');
      if (!b) return;
      e.stopPropagation();
      if (b.dataset.mode) { setMode(b.dataset.mode); return; }
      const act = b.dataset.act;
      // 方向：横 / 竖，只认这个按钮（不跟手机转屏）。对方按新方向给一块同比例的虚拟屏；和手机实际方向不一致时画面转 90° 铺满
      // 调度模式：开着时在应用气泡里选应用，对方把它放进全屏、各占一个桌面，再选别的应用就滑到那个桌面；
      // 关着就是普通模式（窗口铺满当前桌面）。只是之后选应用时带个标记，已经全屏的窗口不动
      if (act === 'stage') {
        store.stage = !store.stage; save();
        b.classList.toggle('on', !!store.stage);
        sdt('log', 'apps.stage', { on: !!store.stage });
        toast(store.stage ? '调度模式：选应用时各进全屏、各占一个桌面，用应用气泡切换' : '普通模式：选应用时铺满当前桌面');
        closeMenus();
      }
      else if (act === 'orient') { closeMenus(); const F = window.vdFit; if (F) F.setOrient(F.orient === 'p' ? 'l' : 'p', true); }
      else if (act === 'zoom') { resetView(); closeMenus(); }
      else if (act === 'bar') { const on = !barOn(); menu.hidden = true; setBar(on, 'menu'); }
      else if (act === 'hud') { setHud(document.documentElement.classList.contains('hud-off'), 'menu'); }
      else if (act === 'report') { closeMenus(); const r = $('#r-report'); if (r) r.click(); }
      else if (act === 'close') { closeMenus(); $('#r-close').click(); }
    });
    // 拖动悬浮球；轻点打开 / 收起菜单
    let drag = null, longT = 0;
    ball.addEventListener('pointerdown', (e) => {
      e.preventDefault();
      ball.setPointerCapture(e.pointerId);
      drag = { id: e.pointerId, x: e.clientX, y: e.clientY, bx: ball._x, by: ball._y, moved: false, long: false };
      // 长按（没拖动）：直接显示 / 隐藏标题栏，不用先开菜单
      clearTimeout(longT);
      const d = drag;
      longT = setTimeout(() => {
        if (drag !== d || d.moved) return;
        d.long = true;
        menu.hidden = true;
        setBar(!barOn(), 'hold');
        try { navigator.vibrate && navigator.vibrate(12); } catch (e2) {}
      }, 480);
    });
    ball.addEventListener('pointermove', (e) => {
      if (!drag || e.pointerId !== drag.id) return;
      const { x: dx, y: dy } = RT.delta(e.clientX - drag.x, e.clientY - drag.y);
      if (!drag.moved && Math.hypot(dx, dy) < 6) return;
      drag.moved = true;
      ball._x = drag.bx + dx; ball._y = drag.by + dy;
      ball.style.transform = `translate(${ball._x}px, ${ball._y}px)`;
      ball.classList.add('drag');
      placeMenu();
    });
    const up = (e) => {
      if (!drag || e.pointerId !== drag.id) return;
      clearTimeout(longT);
      ball.classList.remove('drag');
      if (drag.long) { /* 长按已经处理过了 */ }
      else if (drag.moved) {
        store.bx = (ball._x) / RT.W(); store.by = ball._y / RT.H(); save();
        placeBall(); placeMenu();
      } else if (e.type === 'pointerup') {
        const open = menu.hidden;
        closeMenus();
        if (open) { menu.hidden = false; setMode(mode); placeMenu(); }
      }
      drag = null;
    };
    ball.addEventListener('pointerup', up);
    ball.addEventListener('pointercancel', up);
    // 工具栏展开时，点工具栏以外的地方收起（工具栏里的下拉菜单照常工作）
    document.addEventListener('pointerdown', (e) => {
      if (!e.target.closest) return;
      if (!e.target.closest('#bar') && !e.target.closest('#m-ball') && !e.target.closest('#m-menu')) closeMenus();
    }, true);
    placeBall();
  }
  applyView();
  // 给 gamepad.js 等用
  SD.mobile = { MOBILE, get mode() { return mode; }, setMode, resetView, get zoom() { return zoomMode; }, toggleKb, setKeys, view };
  // 软键盘状态机的全部内部量：事故上传和几何快照时由飞行记录仪来取（放在这里注册：上面的变量到这儿都已经初始化了）
  sdt('state', 'kb', () => {
    const now = Date.now();
    return {
      mobile: MOBILE, ios: IOS, standalone: STANDALONE, vk: !!VK, vkWorks, vkTop: Math.round(vkTop),
      kbOn, kbReal, kbResizes, focus: document.activeElement === kb,
      visible: kbVisible(), assumed: kbAssumed(), up: kbUp(), top: kbTop(),
      fullH: { ...fullH }, curH: Math.round(curH()), iw: window.innerWidth, ih: window.innerHeight,
      lift: Math.round(lift), view: { s: +view.s.toFixed(2), tx: Math.round(view.tx), ty: Math.round(view.ty) },
      keysOn, keysPinned, keysH: keysOn ? keys.offsetHeight : 0, mode, focusRect, posKnown,
      sinceFocus: kbFocusAt ? now - kbFocusAt : null, sinceTap: lastTap ? now - lastTap : null,
      sinceReentry: tfReentry ? now - tfReentry : null, gesture: !!g, hint: !!(kbHint && !kbHint.hidden),
    };
  });

  // ---------- 询问框（对方没有虚拟屏时问要不要装 / 要不要调分辨率，见 vdisplay.js） ----------
  // 放在 #v-remote 里：画面转了 90° 它也跟着转。一次只有一个；断开时按“否”收掉
  let askDone = null;
  function ask(text, ok, cancel) {
    if (askDone) askDone(false);
    return new Promise((res) => {
      const box = document.createElement('div');
      box.id = 'm-ask';
      box.innerHTML = '<div class="card"><p></p><div class="bt"><button data-a="0"></button><button data-a="1" class="pri"></button></div></div>';
      box.querySelector('p').textContent = text;
      box.querySelector('[data-a="0"]').textContent = cancel;
      box.querySelector('[data-a="1"]').textContent = ok;
      const done = (v) => { if (askDone !== done) return; askDone = null; box.remove(); res(v); };
      askDone = done;
      box.addEventListener('click', (e) => { e.stopPropagation(); const b = e.target.closest('button'); if (b) done(b.dataset.a === '1'); });
      $('#v-remote').append(box);
    });
  }
  if (MOBILE && !PREVIEW && window.vdFit && window.vdFit.ui) window.vdFit.ui.ask = ask;
  SD.on('close', () => { if (askDone) askDone(false); });
  SD.on('host', (m) => {
    // 字号固定不变。老版本被控端窗口放不下时会自己换到更小的字（t=space）：再发一次把它换回来
    if (m.t === 'space' && window.vdFit) window.vdFit.keepSpace(m.k);
  });

  // ---------- 应用窗口 ----------
  // 平时是一个可拖动的气泡，上面就是对方当前在用的那个应用的图标；点一下在原地铺开成一条单列的竖条
  // （图标 + 名称，手指上下滑动滚动），选了应用或者点到别处就收回气泡。
  // 正在运行的排前面（带绿点，最前面的那个就是当前应用），后面是已安装的。点正在运行的：带到最前并铺满现在看的这块屏
  // （像双击标题栏）；点没运行的：打开它并铺满。
  const appwin = (() => {
    const SZ = 46;
    let ico = null, win = null, body = null, open = false;
    let cur = { x: 0, y: 0 };
    // run：正在运行的（每次展开重新要）；inst：已安装的（一次连接要一次）；null = 还没拿到
    let run = null, inst = null, runBuf = [], instBuf = [], waitRun = false, waitInst = false, instFor = null, runErr = '';
    let items = [];
    // 气泡上显示的当前应用：刚选的那个；没选过就是对方最前面的应用（运行列表第一个）
    let curApp = null, askedFor = null;
    const GRID = '<svg viewBox="0 0 24 24"><rect x="4" y="4" width="6.5" height="6.5" rx="1.6"/><rect x="13.5" y="4" width="6.5" height="6.5" rx="1.6"/><rect x="4" y="13.5" width="6.5" height="6.5" rx="1.6"/><rect x="13.5" y="13.5" width="6.5" height="6.5" rx="1.6"/></svg>';
    function paintIco() {
      if (!ico) return;
      const a = curApp;
      ico.classList.toggle('has', !!a);
      ico.title = a ? a.name : '应用';
      if (!a) { ico.innerHTML = GRID; return; }
      ico.textContent = '';
      if (a.icon) { const im = document.createElement('img'); im.src = 'data:image/png;base64,' + a.icon; im.alt = ''; im.draggable = false; ico.append(im); }
      else { const i = document.createElement('i'); i.textContent = (a.name || '?').slice(0, 1); ico.append(i); }
    }
    function build() {
      ico = document.createElement('button');
      ico.id = 'm-apps';
      ico.type = 'button';
      ico.title = '应用';
      ico.hidden = true;
      paintIco();
      win = document.createElement('div');
      win.id = 'm-appwin';
      win.hidden = true;
      win.innerHTML = '<div class="bd"></div>';
      body = win.querySelector('.bd');
      $('#v-remote').append(ico, win);
      dragger(ico, ico, () => toggle(true));
      // 铺开着的时候点到别处：收回气泡（这一下照常落到画面上）
      document.addEventListener('pointerdown', (e) => {
        if (open && e.target.closest && !e.target.closest('#m-appwin') && !e.target.closest('#m-menu')) toggle(false);
      }, true);
      scroller();
    }
    // 拖动：handle 上按住拖，挪的是 target；没拖动算轻点
    function dragger(handle, target, onTap) {
      let d = null;
      handle.addEventListener('pointerdown', (e) => {
        if (e.target.closest('button[data-a]')) return;
        e.preventDefault();
        handle.setPointerCapture(e.pointerId);
        d = { id: e.pointerId, x: e.clientX, y: e.clientY, cx: cur.x, cy: cur.y, moved: false };
      });
      handle.addEventListener('pointermove', (e) => {
        if (!d || e.pointerId !== d.id) return;
        const m = RT.delta(e.clientX - d.x, e.clientY - d.y);
        if (!d.moved && Math.hypot(m.x, m.y) < 6) return;
        d.moved = true;
        cur = { x: d.cx + m.x, y: d.cy + m.y };
        target.style.transform = `translate(${cur.x}px, ${cur.y}px)`;
      });
      const up = (e) => {
        if (!d || e.pointerId !== d.id) return;
        const moved = d.moved;
        d = null;
        if (moved) { store.ax = cur.x / RT.W(); store.ay = cur.y / RT.H(); save(); place(); }
        else if (e.type === 'pointerup' && onTap) onTap();
      };
      handle.addEventListener('pointerup', up);
      handle.addEventListener('pointercancel', up);
    }
    // 列表自己处理滑动（画面转了 90° 时浏览器自带的滚动方向不可靠）：上下拖 = 滚动，带一点惯性；没拖动 = 点中的那个应用
    function scroller() {
      let d = null, raf = 0;
      const stop = () => { cancelAnimationFrame(raf); raf = 0; };
      body.addEventListener('pointerdown', (e) => {
        stop();
        body.setPointerCapture(e.pointerId);
        d = { id: e.pointerId, x: e.clientX, y: e.clientY, top: body.scrollTop, moved: false, ly: 0, lt: performance.now(), v: 0 };
      });
      body.addEventListener('pointermove', (e) => {
        if (!d || e.pointerId !== d.id) return;
        const m = RT.delta(e.clientX - d.x, e.clientY - d.y);
        if (!d.moved && Math.abs(m.y) < 6) return;
        d.moved = true;
        body.scrollTop = d.top - m.y;
        const now = performance.now(), dt = Math.max(1, now - d.lt);
        d.v = 0.7 * ((m.y - d.ly) / dt) + 0.3 * d.v;
        d.ly = m.y; d.lt = now;
      });
      const up = (e) => {
        if (!d || e.pointerId !== d.id) return;
        const g = d;
        d = null;
        if (!g.moved) {
          if (e.type !== 'pointerup') return;
          const el = document.elementFromPoint(e.clientX, e.clientY);
          const it = el && el.closest && el.closest('#m-appwin .it');
          if (it && items[+it.dataset.i]) pick(items[+it.dataset.i]);
          return;
        }
        // 松手后接着滑一小段（手指停住再松开的不滑）
        let v = performance.now() - g.lt > 80 ? 0 : g.v * 16;
        const step = () => {
          if (Math.abs(v) < 0.5) return;
          const before = body.scrollTop;
          body.scrollTop = before - v;
          v *= 0.94;
          if (body.scrollTop !== before) raf = requestAnimationFrame(step);
        };
        step();
      };
      body.addEventListener('pointerup', up);
      body.addEventListener('pointercancel', up);
      body.addEventListener('wheel', (e) => { body.scrollTop += e.deltaY; e.preventDefault(); }, { passive: false });
    }
    // 竖条就是气泡本身拉长出来的：同样的宽度、同样的底，收起时的高度就是气泡的高度。
    // 铺开 = 高度从气泡那么高弹性地拉到内容那么高（下面放不下就往上长）；收回 = 缩回气泡的位置，最后换回气泡
    let closing = false;
    function bubblePos() {
      const W = RT.W(), H = RT.H();
      let x = store.ax == null ? 8 : store.ax * W, y = store.ay == null ? H * 0.55 : store.ay * H;
      return { x: Math.min(W - SZ - 6, Math.max(6, x)), y: Math.min(H - SZ - 6, Math.max(6, y)), H };
    }
    function place() {
      if (!ico || ico.hidden && win.hidden) return;
      const b = bubblePos();
      cur = { x: b.x, y: b.y };
      ico.style.transform = `translate(${b.x}px, ${b.y}px)`;
      if (win.hidden) return;
      if (!open) { win.style.height = SZ + 'px'; win.style.transform = `translate(${b.x}px, ${b.y}px)`; return; }
      // 尽量就地往下长（气泡那一格不动）；下面连四格都放不下才整条往上挪
      let full = Math.max(SZ, Math.min(body.scrollHeight + 2, Math.min(b.H * 0.62, 460), b.H - 12));
      const down = b.H - 6 - b.y;
      if (down >= Math.min(full, SZ * 4)) full = Math.min(full, down);
      const y = Math.max(6, Math.min(b.y, b.H - 6 - full));
      win.style.height = full + 'px';
      win.style.transform = `translate(${b.x}px, ${y}px)`;
    }
    function render() {
      items = [];
      const seen = new Set();
      for (const a of run || []) {
        items.push({ pid: a.pid, name: a.name || '', icon: a.icon || '', run: true, legacy: a.legacy });
        if (a.aid) seen.add(a.aid);
      }
      // 正在运行的应用没带图标（老版本被控端）：用已安装列表里同名的那个图标
      const byName = new Map((inst || []).map((a) => [a.name, a]));
      for (const it of items) { const m = !it.icon && byName.get(it.name); if (m) { it.icon = m.icon || ''; seen.add(m.id); } }
      for (const a of inst || []) if (!seen.has(a.id)) items.push({ id: a.id, name: a.name || '', icon: a.icon || '' });
      body.textContent = '';
      if (runErr) { const n = document.createElement('div'); n.className = 'note'; n.textContent = runErr; body.append(n); }
      if (!items.length) {
        const n = document.createElement('div');
        n.className = 'note';
        n.textContent = waitRun || waitInst ? '正在读取对方的应用…' : '对方没有可以显示的应用';
        body.append(n);
        return;
      }
      const grid = document.createElement('div');
      grid.className = 'col';
      items.forEach((a, i) => {
        const it = document.createElement('div');
        it.className = 'it' + (a.run ? ' run' : '') + (i === 0 && a.run ? ' cur' : '');
        it.dataset.i = i;
        let ic;
        if (a.icon) { ic = document.createElement('img'); ic.src = 'data:image/png;base64,' + a.icon; ic.alt = ''; ic.draggable = false; }
        else { ic = document.createElement('i'); ic.className = 'noico'; ic.textContent = (a.name || '?').slice(0, 1); }
        it.title = a.name;
        it.append(ic);
        grid.append(it);
      });
      body.append(grid);
      // 条的高度跟着内容变：重新摆一下，别伸出屏幕
      if (open) place();
    }
    function load(refresh) {
      if (!SD.sid) return;
      waitRun = true; runBuf = []; runErr = '';
      SD.send({ t: 'wins', v: 2 });
      if (refresh || !inst || instFor !== SD.sid) { waitInst = true; instBuf = []; SD.send({ t: 'apps', refresh: !!refresh }); }
      render();
    }
    function pick(a) {
      const fs = store.stage ? { fs: true } : {};
      if (a.pid != null) SD.send({ t: 'place', pid: a.pid, ...(a.legacy || {}), ...fs });
      else SD.send({ t: 'launch', id: a.id, ...fs });
      toast((a.run ? '正在切到“' : '正在打开“') + a.name + '”…');
      vibrate(8);
      curApp = { name: a.name, icon: a.icon };
      paintIco();
      // 选中的那一格挪到最上面：竖条缩回去时，留在气泡位置上的正好是它
      const el = body.querySelector('.it[data-i="' + items.indexOf(a) + '"]');
      if (el && el.parentNode) { body.querySelectorAll('.it.cur').forEach((x) => x.classList.remove('cur')); el.classList.add('cur'); el.parentNode.prepend(el); }
      toggle(false);
    }
    function toggle(on) {
      if (!ico || !shown()) return;
      const was = open;
      open = on === undefined ? !open : on;
      if (open === was && !closing) return;
      clearTimeout(toggle.t);
      closing = false;
      if (open) {
        // 先摆成气泡的样子（不带过渡），再放开让它长出来
        const b = bubblePos();
        win.style.transition = 'none';
        win.hidden = false;
        win.style.height = SZ + 'px';
        win.style.transform = `translate(${b.x}px, ${b.y}px)`;
        ico.hidden = true;
        void win.offsetHeight;
        win.style.transition = '';
        load(false);
      } else {
        // 收回：回到列表顶上（当前应用那一格），缩回气泡的位置；缩完换回气泡
        body.scrollTop = 0;
        closing = true;
        toggle.t = setTimeout(() => { closing = false; win.hidden = true; ico.hidden = false; place(); }, 300);
      }
      place();
    }
    const shown = () => !!ico && !(ico.hidden && win.hidden);
    function show(on) {
      if (!MOBILE || PREVIEW) return;
      if (!ico) build();
      if (!on) { open = false; closing = false; clearTimeout(toggle.t); win.hidden = true; ico.hidden = true; return; }
      if (!shown()) { ico.hidden = open; win.hidden = !open; }
      place();
    }
    SD.on('host', (m) => {
      // 只看不操作的连接不显示（工具栏的应用按钮同样隐藏着）
      if (m.t === 'info') {
        show(!($('#r-apps') && $('#r-apps').hidden));
        // 一次连接问一次对方现在最前面是哪个应用，气泡好显示它的图标（之后每次铺开都会重新问）
        if (shown() && askedFor !== SD.sid) { askedFor = SD.sid; waitRun = true; runBuf = []; runErr = ''; SD.send({ t: 'wins', v: 2 }); }
      } else if (m.t === 'wins' && waitRun) {
        if (Array.isArray(m.apps)) {
          runBuf.push(...m.apps);
          if (m.err) runErr = m.err;
          if (m.last || m.part === undefined) { run = runBuf; runBuf = []; waitRun = false; }
        } else {
          // 老版本被控端：按窗口回的（没有图标）。同一个应用只留一项，点它切到它的第一个窗口
          const seen = new Set();
          run = (m.list || []).filter((w) => !seen.has(w.pid) && seen.add(w.pid)).map((w) => ({ pid: w.pid, name: w.app, icon: '', legacy: { idx: w.idx, title: w.title || '' } }));
          waitRun = false;
        }
        // 最前面的那个应用就是当前应用：气泡换成它的图标
        if (!waitRun && run && run[0]) { curApp = { name: run[0].name || '', icon: run[0].icon || '' }; paintIco(); }
        if (open) render();
      } else if (m.t === 'apps' && waitInst) {
        instBuf.push(...(m.list || []));
        if (m.last || m.err) { inst = instBuf; instBuf = []; waitInst = false; instFor = SD.sid; if (open) render(); }
      }
    });
    SD.on('close', () => { show(false); run = inst = null; waitRun = waitInst = false; instFor = null; askedFor = null; curApp = null; paintIco(); });
    return { place, toggle };
  })();
})();
