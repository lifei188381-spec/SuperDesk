// 远端分辨率和虚拟屏。
// 控制端不再手动改被控端的分辨率：电脑上一律“原始”（以前记下的“跟随窗口 / 自定义”不再生效），
// 只有落到虚拟屏上的自动适配（手机连上时建同比例的虚拟屏、无线副屏）还会发 fit。画面小了由本机等比放大铺满窗口（app.js 的“适应窗口”）。
// 虚拟屏的新建 / 关闭在屏幕标签上（app.js 画标签，点了调这里的 vdAdd / vdClose / vdUnpark）。
// app.js 只在三处调它：收到被控端 info 时 vdFit.onInfo(m, send)、连接关闭时 vdFit.detach()。
// 跟随窗口：上报画面区域的 CSS 尺寸 + 设备像素比（窗口停下 400ms 后才发，和上次一样就不发）；
// 手机：没有“专属屏”这个说法了。连上就请对方建一块和手机画面同比例的虚拟屏（2 倍高清），横竖由菜单里的方向按钮定
// （只认按钮，不跟手机转屏；方向和手机实际方向不一致时 mobile.js 把整个画面转 90° 铺满）。
// 对方没有虚拟屏：能装驱动的先问要不要装；装不了的再问要不要调整对方分辨率；都不要就保持原样（方向按钮只在本机转画面）。
'use strict';
// 手机上画面被转了 90°（见 mobile.js 的 applyRot）时的坐标换算：屏幕坐标 ↔ #v-remote 里的坐标。
// 没转时原样返回。app.js 的 norm、mobile.js 的触摸和摆放、annotate.js 都经过它
window.sdRot = (() => {
  let on = false;
  return {
    get on() { return on; },
    set(v) { on = !!v; },
    // 画面（#v-remote）自己的宽高
    W: () => (on ? window.innerHeight : window.innerWidth),
    H: () => (on ? window.innerWidth : window.innerHeight),
    // 屏幕上的一点 → 画面里的坐标（转了：画面的上边在屏幕右边）
    pt: (x, y) => (on ? { x: y, y: window.innerWidth - x } : { x, y }),
    // 位移（不含平移）
    delta: (dx, dy) => (on ? { x: dy, y: -dx } : { x: dx, y: dy }),
    rect(el) {
      const r = el.getBoundingClientRect();
      if (!on) return r;
      const W = window.innerWidth;
      return { left: r.top, top: W - r.right, right: r.bottom, bottom: W - r.left, width: r.height, height: r.width, x: r.top, y: W - r.right };
    },
  };
})();
window.vdFit = (() => {
  const $ = (s) => document.querySelector(s);
  const KEY = 'sd_fit';
  const store = (() => { try { return JSON.parse(localStorage.getItem(KEY) || '{}'); } catch { return {}; } })();
  const save = () => { try { localStorage.setItem(KEY, JSON.stringify(store)); } catch {} };
  const mobile = matchMedia('(pointer: coarse)').matches && Math.min(screen.width, screen.height) < 900;
  let send = null, attached = false, timer = 0, lastSent = '', info = null, ro = null;
  let pinned = {};   // 这次连接里各方向已经用过的尺寸（见 viewport）
  // 飞行记录仪（telemetry.js）：模式切换、每次发给被控端的尺寸、收到的结果都记一条（vd.*）。只是记录，没有它一切照常
  const sdt = (fn, ...a) => { try { const t = window.SDT; if (t && typeof t[fn] === 'function') return t[fn](...a); } catch {} };
  // 发给被控端并记一条（why：是哪条路径发的）
  const tx = (o, why) => { sdt('log', 'vd.send', { why, ...o }); return send(o); };
  let lastInfoKey = '';
  // 这次连接临时选的模式（手机上自动设成“跟随”），不记到本地；断开就作废
  let temp = '';
  // 字号（手机虚拟屏内容区的放大倍数）只有三挡，只手动调：0.75 大（和手机自己的字差不多大）、0.87 中、1 小。
  // 1 是以前的“大字”——用下来它已经是能接受的下限，所以放到最小一挡；以前记过的更大的值（字更小）都归到 1。
  // 小于 1 的两挡要 0.12.59 以上的被控端才认，老版本一律按 1 处理（三挡看起来一样）
  const SPACES = [1];
  // 字号固定为 1（手机逻辑短边 540 点）：macOS 不给宽度低于 540 点的 2 倍高清模式（实测 530 及以下全部 1001，
  // 换原生模式、像素密度、私有切换接口都一样），更大的字做不出来；要看大字用手机端的“放大阅读”
  const space = () => 1;

  const modeSel = () => $('#r-fit');
  const isExtend = () => document.documentElement.classList.contains('extend');
  // 手机上“跟随”只管这次连接（由 mobileGo 按对方有没有虚拟屏决定），记住的“跟随窗口”不直接生效
  // 记住的模式（store.mode）不再用：电脑上手动选的“跟随窗口 / 自定义”会去改对方显示器的分辨率
  const mode = () => (isExtend() ? 'fit' : temp || 'orig');

  function viewport() {
    const dpr = window.devicePixelRatio || 1;
    const ext = isExtend();
    const rot = ext ? (store.extRot || 'auto') : 'auto';
    if (mobile && !ext) {
      // 方向只认按钮（orient）。横、竖各量一次就固定下来（记在本机）：之后键盘、地址栏、功能键条怎么变都不再改对方的屏。
      // 按钮方向和手机实际方向不一致时画面是转了 90° 摆的（html.rot），可用区域和手机真转过去时不一样，分开记
      const wantP = orient() === 'p', rotated = wantP !== isPortrait();
      store.fixed = store.fixed || {};
      const shape = matchMedia('(display-mode: standalone)').matches || matchMedia('(display-mode: fullscreen)').matches ? 's' : 'b';
      const fk = Math.min(screen.width, screen.height) + 'x' + Math.max(screen.width, screen.height) + shape + (wantP ? 'p' : 'l') + (rotated ? 'r' : '');
      const html = document.documentElement.classList;
      // 页面已经按这个方向摆好了才量（clientWidth / Height 是转之前的排版尺寸，正好是画面自己的宽高）
      const settled = html.contains('rot') === rotated && !html.contains('kb-on');
      if (!store.fixed[fk] && settled) {
        const st = $('#stage');
        const w = st ? st.clientWidth : 0, h = st ? st.clientHeight : 0;
        if (w > 50 && h > 50 && (h >= w) === wantP) { store.fixed[fk] = { w, h }; save(); }
      }
      const base = { dpr, mobile: true, portrait: wantP, follow: true, orient: wantP ? 'portrait' : 'landscape' };
      // 这次连接里同一个方向只许变大、不许变小：有的浏览器（小米平板）一弹键盘就退出全屏，
      // 可用区域按“带地址栏”的那一份算，虚拟屏跟着缩一圈，收起键盘又变回去，对方的屏被来回重建。
      // 变大（比如连上之后才进全屏）照常跟
      const pk = (wantP ? 'p' : 'l') + (rotated ? 'r' : ''), f = store.fixed[fk];
      if (f && (!pinned[pk] || f.w * f.h > pinned[pk].w * pinned[pk].h)) pinned[pk] = { w: f.w, h: f.h };
      if (pinned[pk]) return { ...pinned[pk], ...base };
      // 还量不到：先按整块屏幕（pending：稍后量到了再发一次）
      const a = Math.min(screen.width, screen.height), b = Math.max(screen.width, screen.height);
      const [w, h] = wantP ? [a, b] : [b, a];
      return { w, h, ...base, pending: true };
    }
    if (mobile) {
      let portrait = matchMedia('(orientation: portrait)').matches;
      // 按画面实际能用的区域（去掉地址栏、底部导航、功能键条）：以前按整块屏幕要，画面比显示区域瘦长，左右留黑边。
      // 软键盘弹着时显示区域会变矮：沿用上一次的，免得一开键盘专属屏就重建一次
      // 横、竖各量一次就固定下来（记在本机，按屏幕尺寸区分设备）：之后键盘、地址栏、功能键条怎么变都不再改专属屏
      store.fixed = store.fixed || {};
      // 浏览器标签页、全屏、主屏幕网页应用的可用区域不一样，各记一份
      const shape = document.fullscreenElement ? 'f' : (matchMedia('(display-mode: standalone)').matches || matchMedia('(display-mode: fullscreen)').matches) ? 's' : 'b';
      const wantP = rot === 'land' ? false : rot === 'port' ? true : portrait;
      const fk = Math.min(screen.width, screen.height) + 'x' + Math.max(screen.width, screen.height) + shape + (wantP ? 'p' : 'l');
      if (!store.fixed[fk]) {
        const st = $('#stage');
        const r = st && st.getBoundingClientRect();
        if (r && r.width > 50 && r.height > 50 && !document.documentElement.classList.contains('kb-on') && (r.height >= r.width) === wantP) {
          store.fixed[fk] = { w: Math.round(r.width), h: Math.round(r.height) };
          save();
        }
      }
      if (store.fixed[fk]) {
        const { w, h } = store.fixed[fk];
        return { w, h, dpr, mobile: true, portrait: wantP, follow: true, orient: wantP ? 'portrait' : 'landscape' };
      }
      // 还量不到（或刚转屏 / 强制横竖）：按整块屏幕并依目标方向摆正
      const a = Math.min(screen.width, screen.height), b = Math.max(screen.width, screen.height);
      const [w, h] = wantP ? [a, b] : [b, a];
      return { w, h, dpr, mobile: true, portrait: wantP, follow: true, orient: wantP ? 'portrait' : 'landscape' };
    }
    const st = $('#stage');
    const r = st ? st.getBoundingClientRect() : { width: innerWidth, height: innerHeight };
    let rw = Math.round(r.width), rh = Math.round(r.height);
    if (rot === 'land' && rh > rw) [rw, rh] = [rh, rw];
    else if (rot === 'port' && rw > rh) [rw, rh] = [rh, rw];
    return { w: rw, h: rh, dpr, mobile: false, portrait: rh > rw, orient: rw >= rh ? 'landscape' : 'portrait' };
  }

  function pushFit(force) {
    if (!send || mode() !== 'fit') return;
    const { pending, ...v } = viewport();
    if (v.w < 50 || v.h < 50) return; // 窗口最小化之类
    // 页面还没按新方向摆好、量不到准确尺寸：等一下再来（最多等 1.5 秒，之后先按整块屏幕发）
    clearTimeout(pendT);
    if (pending && pendN < 5) { pendN++; pendT = setTimeout(() => pushFit(force), 300); return; }
    pendN = 0;
    const ext = isExtend(), pos = store.pos || 'right', align = typeof store.extAlign === 'number' ? store.extAlign : 0.5;
    // virt：只许落到虚拟屏，绝不改对方显示器的分辨率（新版被控端才认；用户同意“调整对方分辨率”时不带）
    const virt = phone() && hostKind() === 'virt' && !!(info && info.vd && info.vd.vfit) && virtFailed !== send;
    const k = [v.w, v.h, v.dpr, v.portrait, space(), virt, ext ? pos + '@' + align.toFixed(2) : ''].join(',');
    if (!force && k === lastSent) return;
    lastSent = k;
    tx({ t: 'fit', mode: 'fit', ...v, space: space(), ...(virt ? { virt: true } : {}), ...(ext ? { extend: true, pos, align } : {}) }, force ? 'fit-force' : 'fit');
  }
  let pendT = 0, pendN = 0;
  const schedule = () => { clearTimeout(timer); timer = setTimeout(() => pushFit(false), 400); };

  // ===== 手机：方向按钮 + 虚拟屏 =====
  const isPortrait = () => matchMedia('(orientation: portrait)').matches;
  const macHost = () => !!(window.SD && SD.dev && SD.dev.platform === 'darwin');
  // 这套逻辑只管手机（不含无线副屏模式）
  const phone = () => mobile && !isExtend();
  // 方向：'p' 竖 / 'l' 横。记在本机；没选过就按手机现在的方向
  const orient = () => (store.orient === 'p' || store.orient === 'l' ? store.orient : isPortrait() ? 'p' : 'l');
  const orientCbs = [];
  // 对方的虚拟屏：'virt' 能用；'install' 系统支持但还没装驱动（新版被控端才能在手机上引导安装）；'none' 用不了。
  // 老版本被控端（不报 vfit）：只有 Mac 发“跟随”是落到虚拟屏的，Windows 会去改显示器分辨率，按用不了处理
  function hostKind() {
    const vd = info && info.vd;
    if (!vd) return 'none';
    if (vd.ok && vd.inst && (vd.vfit || macHost())) return 'virt';
    if (vd.ok && !vd.inst && vd.vfit) return 'install';
    return 'none';
  }
  // 用户手动选过（工具栏里选了原始 / 自定义）：不再自动改回去，直到点方向按钮
  let manual = false;
  // 这次连接问过没有；正在等对方装驱动（开始的时间）
  let askedConn = false, installing = 0, virtFailed = null;
  // mobile.js 提供：ask(文字, 确定, 取消) → Promise<bool>
  const ui = {};
  const devId = () => (window.SD && SD.dev && SD.dev.id) || '';
  const memo = (v) => {
    store.novd = store.novd || {};
    if (v === undefined) return store.novd[devId()];
    if (v) store.novd[devId()] = v; else delete store.novd[devId()];
    save();
  };
  const say = (t, ms) => { try { toast(t, ms); } catch {} };
  function useFit() {
    temp = 'fit';
    if (modeSel()) modeSel().value = mode();
    lastSent = '';
    pushFit(true);
  }
  // 按对方的情况决定这次连接怎么显示。force：刚连上 / 用户点了方向按钮
  function mobileGo(force) {
    if (!phone() || !send || !info) return;
    if (manual && !force) return;
    const k = hostKind();
    if (k === 'virt') {
      // 对方说有虚拟屏、真去用时却没用上（建屏失败之类）：一次连接问一次要不要改调分辨率
      if (!force && info.error && /虚拟屏/.test(info.error) && virtFailed !== send) {
        virtFailed = send;
        sdt('incident', 'vd.virt-failed');
        // 这条报错由下面的询问框来说，远控舞台那边不要再弹一条提示（以前两个叠在一起）
        window.vdErrShown = info.error;
        // 老版本客户端会把整段诊断（显示设备清单、驱动日志）带过来：只留第一句
        return void noVirt('none', true, (info.error.length > 140 ? String(info.error).split(/[（(；]/)[0].slice(0, 120) : info.error) + '。');
      }
      if (installing) { installing = 0; say('虚拟屏装好了'); force = true; }
      if (force || temp !== 'fit') useFit(); else pushFit(false);
      return;
    }
    if (installing) {
      // 装驱动的结果：对方报错，或者等了 40 秒还没好，才算没装上
      if (!info.error && Date.now() - installing < 40000) return;
      installing = 0;
      return void noVirt('none', true, '虚拟屏没有装上。');
    }
    if (force) noVirt(k, false);
  }
  // 无线副屏：Windows 主电脑还没装虚拟屏驱动时直接装（副屏就是一块虚拟屏，没有别的办法；连副屏本身就是主电脑那边要的），
  // 装好了（对方再报 info 时 vd.inst 变成真）按当前尺寸重新要一次屏
  function extGo() {
    if (!isExtend() || !send || !info) return;
    const k = hostKind();
    if (k === 'install' && !installing) {
      installing = Date.now();
      sdt('log', 'vd.ext-install', {});
      tx({ t: 'vd', install: true }, 'vd-install-ext');
      say('第一次用作这台电脑的副屏：正在主电脑上安装虚拟屏驱动，大约十几秒，主电脑的屏幕可能闪一下…', 9000);
      return;
    }
    if (!installing) return;
    if (k === 'virt') { installing = 0; say('虚拟屏装好了'); lastSent = ''; pushFit(true); }
    else if (info.error && Date.now() - installing > 3000) { installing = 0; sdt('incident', 'vd.ext-install-failed'); }
  }
  // 对方没有虚拟屏。byUser：用户点了方向按钮（重新问）；否则一次连接只问一次，并沿用上次对这台电脑的选择
  async function noVirt(k, byUser, lead) {
    const conn = send, mem = memo();
    if (!byUser) {
      if (askedConn) return;
      askedConn = true;
      if (mem === 'keep') return;
    }
    if (!ui.ask) return;
    if (k === 'install') {
      const yes = await ui.ask('对方电脑还没有虚拟屏。装上以后，横屏竖屏都按这台手机的画面大小显示，不改动对方的显示器。现在安装吗？（大约十几秒，对方屏幕可能闪一下）', '安装', '暂不');
      if (send !== conn) return;
      if (!yes) return memo('keep');
      memo(null);
      installing = Date.now();
      tx({ t: 'vd', install: true }, 'vd-install');
      say('正在对方电脑上安装虚拟屏，大约需要十几秒…', 8000);
      // 对方一直没回音：到点自己再看一次
      setTimeout(() => { if (send === conn && installing) mobileGo(false); }, 41000);
      return;
    }
    // 没有虚拟屏、也装不了：不去改对方显示器的分辨率，画面按原样显示，由本机等比放大铺满（方向按钮只转本机画面）
    const why = lead || (info && info.vd && info.vd.why ? info.vd.why + '。' : '对方电脑不支持虚拟屏。');
    memo('keep');
    if (byUser || lead) say(why + '画面按对方原来的分辨率显示，在本机放大铺满。', 4500);
    // 之前按“跟随”发过的改回去
    if (temp === 'fit') { temp = ''; if (modeSel()) modeSel().value = mode(); lastSent = ''; tx({ t: 'fit', mode: 'orig' }, 'keep'); }
  }
  // 方向按钮：只认它，不跟手机转屏。o：'p' / 'l'；user：用户点的
  function setOrient(o, user) {
    if (o !== 'p' && o !== 'l') return;
    sdt('log', 'vd.orient', { to: o, was: orient(), user: !!user });
    store.orient = o;
    save();
    // 先让 mobile.js 把画面按新方向摆好（转 90° 或转回来），再量尺寸
    for (const f of orientCbs) { try { f(o); } catch {} }
    if (!send || !phone()) return;
    if (user) manual = false;
    lastSent = '';
    pendN = 0;
    if (hostKind() === 'virt') mobileGo(true);
    else if (user) noVirt(hostKind(), true);
    else if (temp === 'fit') pushFit(true);
  }

  function applyMode(first) {
    if (!send) return;
    const m = mode();
    $('#r-rres-row').hidden = true;
    $('#r-portrait-row').hidden = true;   // 横竖由手机菜单里的方向按钮定
    if (m === 'fit') pushFit(true);
    else if (m === 'orig' && !first) { lastSent = ''; tx({ t: 'fit', mode: 'orig' }, 'orig'); }
  }

  function renderVd() {
    const vd = info && info.vd;
    const row = $('#r-vd-row'), note = $('#r-vd-note'), box = $('#r-vd'), btn = $('#r-vd-install');
    // 老开关不再显示：虚拟屏的新建 / 关闭在屏幕标签上
    if (!vd) { row.hidden = true; note.hidden = true; return; }
    row.hidden = true;
    box.hidden = !vd.inst;
    btn.hidden = vd.inst;
    box.checked = !!vd.on;
    let t = '';
    if (!vd.ok) t = vd.why ? '虚拟屏：' + vd.why : '';
    else if (vd.on && !vd.phys) t = '远端没有接显示器，正在使用虚拟屏';
    else if (vd.on) t = mobile || mode() === 'fit' ? '正在使用虚拟屏，分辨率随本窗口变化' : '正在使用虚拟屏';
    else if (!vd.inst) t = '远端还没有安装虚拟屏驱动（MttVDD）';
    note.textContent = t;
    note.hidden = !t;
    const sr = $('#r-space-row');
    if (sr) sr.hidden = true;   // 字号固定了，这一行留着只为不动页面结构
  }

  function onInfo(m, sendFn) {
    const first = !attached;
    send = sendFn;
    info = m;
    try {
      // 被控端报来的屏幕 / 虚拟屏状态：和上次一样就不重复记
      const d = { first, cur: m.cur, now: m.now, modes: m.modes ? m.modes.length : 0, displays: (m.displays || []).map((x) => ({ id: x.id, w: x.w, h: x.h, primary: !!x.primary, dedi: !!x.dedi })), vd: m.vd, error: m.error || undefined, mode: mode() };
      const k = JSON.stringify(d);
      if (k !== lastInfoKey) { lastInfoKey = k; sdt('log', 'vd.info', d); }
    } catch {}
    $('#r-fit-row').hidden = true;
    afterInstall(m);
    renderVd();
    if (first) {
      attached = true;
      lastSent = '';
      modeSel().value = mode();
      if (mobile) $('#r-portrait').checked = !!store.portrait;
      const st = $('#stage');
      if (st && window.ResizeObserver && !ro) { ro = new ResizeObserver(schedule); ro.observe(st); }
      if (phone()) mobileGo(true);
      else applyMode(true);
      extGo();
    } else {
      // 对方的虚拟屏状态变了（比如驱动装好了）：重新决定
      mobileGo(false);
      extGo();
    }
  }

  function detach() {
    attached = false;
    send = null;
    info = null;
    pinned = {};
    lastSent = '';
    manual = false;
    askedConn = false;
    installing = 0;
    addArmed = addInstalling = 0;
    clearTimeout(pendT);
    pendN = 0;
    lastInfoKey = '';
    // 自动设的“跟随”只管这次连接（不然下次连 Windows 也会去改它的分辨率）
    temp = '';
    if (modeSel()) modeSel().value = mode();
    clearTimeout(timer);
    if (ro) { ro.disconnect(); ro = null; }
  }

  function init() {
    if (!modeSel()) return;
    modeSel().value = mode();
    modeSel().addEventListener('change', (e) => {
      const v = e.target.value;
      sdt('log', 'vd.mode', { why: 'select', to: v, mobile });
      // 手机上选“跟随窗口”只管这次连接，不记住
      if (mobile && v === 'fit') { delete store.fixed; return setTemp('fit'); }
      // 手动选了别的：不再自动改回去（点方向按钮恢复）；顺带清掉量好的横竖尺寸（量错了可以这样重来）
      manual = mobile;
      delete store.fixed;
      temp = ''; store.mode = v; save(); applyMode(false); renderVd();
    });
    $('#r-portrait').addEventListener('change', (e) => { store.portrait = e.target.checked; save(); pushFit(true); });
    // 自定义分辨率记下来，下次连上自动切
    $('#r-rres').addEventListener('change', (e) => { const [w, h] = e.target.value.split('x').map(Number); if (w && h) { store.custom = [w, h]; save(); } });
    $('#r-vd').addEventListener('change', (e) => { send && tx({ t: 'vd', on: e.target.checked }, 'vd-switch'); toast(e.target.checked ? '正在开启虚拟屏…' : '正在关闭虚拟屏…'); });
    // 点两下才装：第一下按钮变成“确认安装？”（客户端的远控窗口里弹不出浏览器的 confirm 对话框，以前点了没反应就是这个原因）
    let armed = 0;
    $('#r-vd-install').addEventListener('click', (e) => {
      e.stopPropagation();
      if (!send) return;
      const b = e.currentTarget;
      if (Date.now() - armed > 5000) {
        armed = Date.now();
        b.textContent = '确认安装？';
        toast('将在远端安装开源虚拟屏驱动 MttVDD，期间远端屏幕可能闪一下。再点一次“确认安装？”开始', 5000);
        setTimeout(() => { if (Date.now() - armed >= 5000) b.textContent = '安装驱动'; }, 5100);
        return;
      }
      armed = 0;
      b.textContent = '安装中…';
      b.disabled = true;
      tx({ t: 'vd', install: true }, 'vd-install');
      toast('正在远端下载并安装虚拟屏驱动，大约需要十几秒…', 8000);
      setTimeout(() => { b.disabled = false; b.textContent = '安装驱动'; }, 30000);
    });
    addEventListener('resize', schedule);
    addEventListener('orientationchange', schedule);
    // 显示大小（手机用虚拟屏时内容区的放大倍数）
    const sp = $('#r-space');
    if (sp) { sp.value = String(space()); sp.addEventListener('change', (e) => setSpace(+e.target.value || 0.87)); }
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init); else init();
  // ===== 屏幕标签上的虚拟屏：＋ 新建、× 关闭 =====
  // 没装驱动时 ＋ 要点两下才装（第一下变成“确认安装？”；客户端的远控窗口里弹不出浏览器的 confirm 对话框），
  // 装好以后自动把虚拟屏打开。标签每次收到 info 都会重画，按钮上的状态记在这里，重画时用 addLook 套上
  let addArmed = 0, addInstalling = 0;
  function addLook(b) {
    const vd = (info && info.vd) || {};
    if (addInstalling && Date.now() - addInstalling < 60000) { b.textContent = '安装中…'; b.disabled = true; b.classList.add('busy'); return; }
    addInstalling = 0;
    if (addArmed && Date.now() - addArmed < 5000) { b.textContent = '确认安装？'; b.classList.add('armed'); }
    else b.textContent = '＋';
    b.title = vd.inst ? '新建一块虚拟屏' : '新建虚拟屏（要先在对方电脑上安装开源虚拟屏驱动 MttVDD，大约十几秒）';
  }
  function vdAdd(b) {
    if (!send || !info || !info.vd || !info.vd.ok) return;
    if (info.vd.inst) {
      tx({ t: 'vd', on: true }, 'vd-tab-add');
      return say('正在新建虚拟屏…');
    }
    if (!(addArmed && Date.now() - addArmed < 5000)) {
      addArmed = Date.now();
      addLook(b);
      say('对方电脑还没有虚拟屏驱动。再点一次“确认安装？”开始安装（开源驱动 MttVDD，期间对方屏幕可能闪一下）', 5000);
      setTimeout(() => { if (b.isConnected && addArmed && Date.now() - addArmed >= 5000) { addArmed = 0; b.classList.remove('armed'); addLook(b); } }, 5100);
      return;
    }
    addArmed = 0;
    addInstalling = Date.now();
    b.classList.remove('armed');
    addLook(b);
    tx({ t: 'vd', install: true }, 'vd-tab-install');
    say('正在对方电脑上下载并安装虚拟屏驱动，大约十几秒，装好后自动打开虚拟屏…', 8000);
  }
  function vdClose() {
    if (!send) return;
    tx({ t: 'vd', on: false }, 'vd-tab-close');
    say('正在关闭虚拟屏…');
  }
  // 拆掉对方留着备用的虚拟屏（macOS：上个会话结束时没拆、等下次接手的那块）
  function vdUnpark() {
    if (!send) return;
    tx({ t: 'vd', unpark: true }, 'vd-tab-unpark');
    say('正在拆掉备用的虚拟屏…');
  }
  // 装驱动的结果到了（被控端装完才回 info）：装上了就接着打开虚拟屏
  function afterInstall(m) {
    if (!addInstalling || !m.vd) return;
    if (m.vd.inst) {
      addInstalling = 0;
      if (!m.vd.on) tx({ t: 'vd', on: true }, 'vd-tab-after-install');
    } else if (m.error) {
      addInstalling = 0;
    }
  }
  // 临时切模式（'fit' 跟随 / 'orig' 原始），不改记住的设置
  function setTemp(m) {
    sdt('log', 'vd.mode', { why: 'temp', to: m, was: mode() });
    manual = mobile && m !== 'fit';
    temp = m;
    lastSent = '';
    if (modeSel()) modeSel().value = mode();
    applyMode(false);
    renderVd();
  }
  // 手机虚拟屏的字号（记住）：只有用户自己能改
  function setSpace(k) {
    void k;   // 字号固定为 1，留着接口给老调用方
  }
  // 老版本被控端（0.12.58 及以前）窗口放不下时会自己换到更小的字：不跟，按用户选的那一挡再发一次把它换回来
  function keepSpace(k) { sdt('log', 'vd.space', { k, why: 'host-reverted', keep: space() }); pushFit(true); }
  function setPos(p, align) {
    store.pos = p || 'right';
    if (typeof align === 'number' && isFinite(align)) store.extAlign = Math.max(0, Math.min(1, align));
    save();
    lastSent = '';
    pushFit(true);
  }
  function setRot(r) {
    store.extRot = r || 'auto';
    save();
    lastSent = '';
    pushFit(true);
  }
  function toggleRot() {
    const v = viewport();
    setRot(v.portrait ? 'land' : 'port');
    return store.extRot;
  }
  sdt('state', 'vd', () => ({ mode: mode(), temp, manual, mobile, extend: isExtend(), attached, lastSent, orient: orient(), kind: hostKind(), installing, space: space(), fixed: store.fixed, stored: store.mode, vd: info && info.vd, cur: info && info.cur, now: info && info.now }));
  return { onInfo, detach, setTemp, setSpace, keepSpace, spaces: SPACES, setPos, setRot, toggleRot, get align() { return typeof store.extAlign === 'number' ? store.extAlign : 0.5; }, get rot() { return store.extRot || 'auto'; }, get pos() { return store.pos || 'right'; }, get space() { return space(); }, get mode() { return mode(); },
    // 屏幕标签上的虚拟屏 ＋ / ×（app.js 用）
    vdAdd, vdClose, vdUnpark, addLook,
    // 手机方向按钮（mobile.js 用）
    ui, setOrient, onOrient: (f) => orientCbs.push(f), get orient() { return orient(); }, get phone() { return phone(); }, get kind() { return hostKind(); }, get fitting() { return mode() === 'fit'; } };
})();
