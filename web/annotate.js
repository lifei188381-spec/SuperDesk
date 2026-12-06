// 远控页的两个附加功能：隐私屏、画笔标注（被控端那边见 native/src/overlay.rs）。
// app.js 在远控模块里把 send / norm / video / stage 挂到 window.sdRemote 上，并把 privacy / draw 消息转给 sdExtras.onHostMsg。
//
// 隐私屏：被控端的物理屏幕变黑（或显示一行提示），坐在那台电脑前的人看不到操作，我们这边看到的仍是真实桌面。
//   发 {t:'privacy', on, mode:'black'|'text', block}；被控端回 {t:'privacy', on, supported, error, reason?}
// 画笔：在画面上画线，对方屏幕上同步显示（对方的笔迹窗口会进入画面，所以这边看到的是被控端回传的真笔迹；
//   本地这层只是让笔迹“跟手”，对方画面里的笔迹到了之后两者重合）。
//   发 {t:'draw', op:'begin'|'move'|'end'|'del'|'clear', id, x, y, p:[...], c, w, fade}，坐标是相对远端画面的 0~1。
(() => {
  const R = window.sdRemote;
  if (!R) return;
  const $ = (s) => document.querySelector(s);
  const ls = (k, d) => { try { const v = localStorage.getItem(k); return v == null ? d : v; } catch { return d; } };
  const lsSet = (k, v) => { try { localStorage.setItem(k, v); } catch {} };

  const css = document.createElement('style');
  css.textContent = `
#r-priv-row { display: flex; flex-direction: column; gap: 5px; padding: 6px 2px 2px; border-top: 1px solid var(--line, #2a313b); margin-top: 2px; }
/* 新版工具栏里在“隐私屏”那一项下面，缩进对齐菜单文字 */
.tb-sec > #r-priv-row { padding: 2px 8px 6px 32px; border-top: 0; margin-top: 0; }
#r-priv-row label { display: flex; flex-direction: row; align-items: center; gap: 6px; font-size: 12px; color: var(--muted, #9aa4b2); margin: 0; white-space: nowrap; }
#r-priv-row select { height: 24px; padding: 0 6px; font-size: 12px; width: auto; margin: 0; }
#r-priv-row #r-priv-text { height: 24px; padding: 0 6px; font-size: 12px; width: 150px; margin: 0; }
#r-priv-row input[type=checkbox] { width: auto; margin: 0; }
#r-priv-badge { flex: none; font-size: 11.5px; padding: 2px 7px; border-radius: 6px; background: #3a1d1d; color: #ff8a80; border: 1px solid #6b2b2b; cursor: pointer; }
#pen-layer { position: absolute; inset: 0; width: 100%; height: 100%; z-index: 3; pointer-events: none; touch-action: none; }  /* canvas 不写宽高会按像素尺寸显示，高分屏上就大一倍、笔迹画到画面外 */
#pen-layer.on { pointer-events: auto; cursor: crosshair; }
#pen-bar { position: absolute; z-index: 6; top: calc(var(--tb, 40px) + 10px); left: 50%; transform: translateX(-50%); display: flex; align-items: center; gap: 6px;
  padding: 6px 8px; background: rgba(23,27,34,.94); border: 1px solid var(--line, #2a313b); border-radius: 10px; box-shadow: 0 8px 24px rgba(0,0,0,.4); font-size: 12px; color: #cfd6df; }
#pen-bar[hidden] { display: none; }
#pen-bar .sw { width: 18px; height: 18px; border-radius: 50%; border: 2px solid transparent; padding: 0; cursor: pointer; flex: none; }
#pen-bar .sw.on { border-color: #fff; box-shadow: 0 0 0 1px #000 inset; }
#pen-bar button.t { height: 24px; padding: 0 8px; font-size: 12px; width: auto; border-radius: 6px; }
#pen-bar button.t.on { border-color: var(--accent, #A32931); color: var(--accent, #A32931); }
#pen-bar .sep { width: 1px; height: 18px; background: var(--line, #2a313b); }
@media (max-width: 560px) { #pen-bar { flex-wrap: wrap; max-width: calc(100vw - 24px); justify-content: center; } }
`;
  document.head.append(css);

  // ---------------- 隐私屏 ----------------
  const pop = $('#r-pop');
  const privBtn = document.createElement('button');
  privBtn.id = 'r-privacy';
  privBtn.title = '让对方电脑的屏幕变黑（或显示提示），坐在那台电脑前的人看不到你的操作；你这边看到的仍是真实桌面。断开连接时自动解除';
  privBtn.textContent = '隐私屏';
  const row = document.createElement('div');
  row.id = 'r-priv-row';
  row.innerHTML = '<label>对方屏幕显示 <select id="r-priv-mode">'
    + '<optgroup label="动态场景"><option value="scene:update">正在更新</option><option value="scene:bsod">蓝屏</option><option value="scene:chkdsk">磁盘修复</option><option value="scene:term">终端滚屏</option>'
    + '<option value="scene:matrix">代码雨</option><option value="scene:clock">大时钟</option><option value="scene:nosignal">无信号</option><option value="scene:dnd">请勿打扰</option></optgroup>'
    + '<optgroup label="静态"><option value="black">纯黑</option>'
    + '<option value="theme:aurora">主题：极光</option><option value="theme:ocean">主题：深海</option><option value="theme:dusk">主题：暮色</option><option value="theme:mist">主题：晨雾</option>'
    + '<option value="image">自定义图片</option></optgroup></select></label>'
    + '<label id="r-priv-text-row" hidden>文字 <input id="r-priv-text" maxlength="40" placeholder="会议中，请勿打扰"></label>'
    + '<div id="r-priv-img" hidden><button id="r-priv-pick" type="button">选择图片…</button> <span id="r-priv-img-st" class="muted"></span><input type="file" id="r-priv-file" accept="image/jpeg,image/png" hidden></div>'
    + '<label title="对方本机的键盘鼠标暂时不起作用（你的远程操作不受影响）。对方按 Ctrl+Alt+Del 或紧急解除键可恢复。目前只支持 Windows"><input type="checkbox" id="r-priv-block"> 禁用对方键鼠</label>'
    + '<label title="以后有人远控对方时自动遮屏"><input type="checkbox" id="r-priv-auto"> 连上即开启</label>'
    + '<div id="r-priv-ro" class="muted" hidden>样式由对方设置</div>';
  row.addEventListener('click', (e) => e.stopPropagation());
  const penBtn = document.createElement('button');
  penBtn.id = 'r-pen';
  penBtn.title = '在画面上画线标注，对方屏幕上同步显示（演示、远程协助用）。画笔模式下鼠标不再发给远端';
  // 菜单项前面的小图标（样式见 style.css 的 .tb-pop .mi）
  const PEN_ICO = '<svg class="mi" viewBox="0 0 24 24"><path d="M4 20l1-4.5L15.5 5a2.1 2.1 0 0 1 3 3L8 18.5z"/><path d="M13.5 7l3 3"/></svg>';
  const PRIV_ICO = '<svg class="mi" viewBox="0 0 24 24"><rect x="3" y="4.5" width="18" height="12" rx="1.6"/><path d="M8.5 20h7M12 16.5V20M7 8l10 5"/></svg>';
  penBtn.innerHTML = PEN_ICO + '画笔';
  penBtn.dataset.shut = '';   // 点了画笔就收起下拉（见 app.js 的工具栏分组下拉）
  // 放进“更多 → 协助与安全”那一段；老布局直接放进“更多”
  const sec = $('#r-sec-safe') || pop;
  if (sec) sec.append(penBtn, privBtn, row);
  // 隐私屏的样式存在被控端：同账号可以在这里改（改完存到对方那边），非同账号只能开关、看不到这些选项
  const modeSel = $('#r-priv-mode'), blockChk = $('#r-priv-block'), autoChk = $('#r-priv-auto');
  const textIn = $('#r-priv-text'), textRow = $('#r-priv-text-row');
  const pcfg = () => R.send({ t: 'pcfg', mode: modeSel.value, block: blockChk.checked, auto: autoChk.checked, text: textIn.value.trim() });
  const paintText = (can) => { textRow.hidden = !can || modeSel.value !== 'scene:dnd'; };
  function paintRights(m) {
    const can = m.canSet !== false;
    for (const el of row.querySelectorAll('label, #r-priv-img')) el.hidden = !can || (el.id === 'r-priv-img' && modeSel.value !== 'image');
    $('#r-priv-ro').hidden = can;
    if (m.privacyMode) modeSel.value = m.privacyMode;
    blockChk.checked = !!m.privacyBlock;
    autoChk.checked = !!m.privacyAuto;
    if (document.activeElement !== textIn) textIn.value = m.privacyText || '';
    paintText(can);
  }
  textIn.onchange = () => { pcfg(); if (priv.on) setPrivacy(true); };
  // 连上后要一份对方的隐私屏设置
  let secAsked = false;
  if (window.SD) window.SD.on('host', (m) => { if (m.t === 'info' && !secAsked) { secAsked = true; R.send({ t: 'sec' }); } });
  if (window.SD) window.SD.on('close', () => { secAsked = false; });
  const imgRow = $('#r-priv-img'), imgSt = $('#r-priv-img-st'), fileIn = $('#r-priv-file');
  const img = { has: false, busy: false };
  function paintImg() {
    imgRow.hidden = modeSel.value !== 'image';
    imgSt.textContent = img.busy ? '上传中…' : img.has ? '对方电脑上已有图片' : '还没上传（JPG/PNG，不超过 4MB，建议 1920×1080 以上）';
    $('#r-priv-pick').textContent = img.has ? '更换图片…' : '选择图片…';
  }
  modeSel.onchange = () => {
    paintImg();
    paintText(true);
    if (modeSel.value === 'image' && !img.has) return fileIn.click();
    pcfg();
    if (priv.on) setPrivacy(true);
  };
  $('#r-priv-pick').onclick = () => fileIn.click();
  // 自定义图片：分块（每块 30KB，base64 后约 40KB）经数据通道传给对方，对方存在本机，下次直接用
  fileIn.onchange = async () => {
    const f = fileIn.files && fileIn.files[0];
    fileIn.value = '';
    if (!f) return;
    if (!/^image\/(jpeg|png)$/.test(f.type)) return R.toast('只支持 JPG / PNG 图片', 4000);
    if (f.size > 4 * 1024 * 1024) return R.toast('图片不能超过 4MB', 4000);
    const buf = new Uint8Array(await f.arrayBuffer());
    const CH = 30000, n = Math.ceil(buf.length / CH);
    img.busy = true; paintImg();
    for (let i = 0; i < n; i++) {
      let bin = '';
      const part = buf.subarray(i * CH, (i + 1) * CH);
      for (let j = 0; j < part.length; j++) bin += String.fromCharCode(part[j]);
      R.send({ t: 'pimg', i, n, d: btoa(bin) });
      if (i % 8 === 7) await new Promise((r) => setTimeout(r, 30));   // 别一下子把通道塞满，键鼠会卡
    }
  };
  function onPimg(m) {
    img.busy = false;
    if (m.ok) { img.has = true; R.toast('隐私屏保图片已传到对方电脑', 3000); if (modeSel.value === 'image') { pcfg(); if (priv.on) setPrivacy(true); } }
    else R.toast('图片没传上：' + (m.error || '未知原因'), 5000);
    paintImg();
  }
  paintImg();
  blockChk.onchange = () => { pcfg(); if (priv.on) setPrivacy(true); };
  autoChk.onchange = () => pcfg();

  const badge = document.createElement('span');
  badge.id = 'r-priv-badge';
  badge.textContent = '隐私屏中';
  badge.title = '对方屏幕正被遮住。点击解除';
  badge.hidden = true;
  badge.onclick = (e) => { e.stopPropagation(); setPrivacy(false); };
  const name = $('#r-name');
  if (name) name.after(badge);

  const priv = { on: false, pending: false, unsupported: '' };
  function paintPrivacy() {
    privBtn.classList.toggle('on', priv.on);
    privBtn.innerHTML = PRIV_ICO + (priv.pending ? '隐私屏…' : priv.on ? '隐私屏 ● 已开' : priv.unsupported ? '隐私屏（不支持）' : '隐私屏');
    badge.hidden = !priv.on;
  }
  function setPrivacy(on) {
    priv.pending = true;
    paintPrivacy();
    R.send({ t: 'privacy', on });
    clearTimeout(priv.timer);
    // 老版本被控端不认识这条消息，不会回话
    priv.timer = setTimeout(() => { if (priv.pending) { priv.pending = false; paintPrivacy(); R.toast('对方没有回应：它的 SuperDesk 版本可能太旧，不支持隐私屏', 5000); } }, 9000);
  }
  privBtn.onclick = () => {
    if (priv.unsupported && !priv.on) return R.toast(priv.unsupported, 5000);
    setPrivacy(!priv.on);
  };
  function onPrivacy(m) {
    const wasPending = priv.pending;
    priv.pending = false;
    clearTimeout(priv.timer);
    const before = priv.on;
    priv.on = !!m.on;
    if (m.supported === false) priv.unsupported = m.error || '对方的系统不支持隐私屏';
    paintPrivacy();
    if (m.supported === false) R.toast('无法开启隐私屏：' + priv.unsupported, 6000);
    else if (m.reason && before && !m.on) R.toast('隐私屏已解除：' + m.reason, 5000);
    else if (m.error && wasPending) R.toast((m.on ? '隐私屏已开启，但' : '隐私屏没能开启：') + m.error, 6000);
    else if (wasPending && m.on) R.toast('隐私屏已开启：对方屏幕已遮住' + (m.block ? '，本机键鼠已禁用' : '') + (m.hotkey ? `（对方可按 ${m.hotkey} 紧急解除）` : ''), 4500);
    else if (wasPending && !m.on) R.toast('隐私屏已关闭');
  }

  // ---------------- 画笔 ----------------
  const COLORS = ['#ff3b30', '#ffcc00', '#34c759', '#0a84ff', '#ffffff', '#000000'];
  const WIDTHS = [['细', 0.0025], ['中', 0.005], ['粗', 0.01]];
  const pen = { on: false, color: ls('sd_pen_c', COLORS[0]), width: +ls('sd_pen_w', '0.005'), fade: ls('sd_pen_fade', '0') === '1', strokes: [], cur: null, seq: 0, sentAt: 0, queue: [] };
  const layer = document.createElement('canvas');
  layer.id = 'pen-layer';
  R.stage.append(layer);
  const bar = document.createElement('div');
  bar.id = 'pen-bar';
  bar.hidden = true;
  bar.innerHTML = COLORS.map((c) => `<button class="sw" data-c="${c}" style="background:${c}" title="颜色"></button>`).join('')
    + '<span class="sep"></span>' + WIDTHS.map(([n, w]) => `<button class="t" data-w="${w}">${n}</button>`).join('')
    + '<span class="sep"></span><button class="t" id="pen-fade" title="每一笔画完 3 秒后自动消失">自动消失</button>'
    + '<button class="t" id="pen-undo" title="撤销上一笔（Ctrl+Z）">撤销</button><button class="t" id="pen-clear" title="清除所有笔迹">清除</button>'
    + '<button class="t" id="pen-exit" title="退出画笔，鼠标恢复控制远端">退出画笔</button>';
  R.stage.parentNode.append(bar);
  const paintBar = () => {
    bar.querySelectorAll('.sw').forEach((b) => b.classList.toggle('on', b.dataset.c === pen.color));
    bar.querySelectorAll('[data-w]').forEach((b) => b.classList.toggle('on', +b.dataset.w === pen.width));
    $('#pen-fade').classList.toggle('on', pen.fade);
    penBtn.classList.toggle('on', pen.on);
  };
  bar.addEventListener('click', (e) => {
    const b = e.target.closest('button');
    if (!b) return;
    e.stopPropagation();
    if (b.dataset.c) { pen.color = b.dataset.c; lsSet('sd_pen_c', pen.color); }
    else if (b.dataset.w) { pen.width = +b.dataset.w; lsSet('sd_pen_w', String(pen.width)); }
    else if (b.id === 'pen-fade') { pen.fade = !pen.fade; lsSet('sd_pen_fade', pen.fade ? '1' : '0'); }
    else if (b.id === 'pen-undo') undo();
    else if (b.id === 'pen-clear') clearAll(true);
    else if (b.id === 'pen-exit') setPen(false);
    paintBar();
  });
  // 鼠标按在工具条上时别让 app.js 当成远控操作
  bar.addEventListener('mousedown', (e) => e.stopPropagation());

  function setPen(on) {
    pen.on = on;
    layer.classList.toggle('on', on);
    bar.hidden = !on;
    paintBar();
    if (on) R.toast('画笔已开启：在画面上拖动即可画线，对方屏幕同步显示。鼠标暂不控制远端', 4000);
    else clearAll(true);
  }
  penBtn.onclick = () => setPen(!pen.on);

  // 手机上画面可能被转了 90°（方向按钮，见 vdisplay.js 的 sdRot）：位置都换到画面自己的坐标里量
  const rc = (el) => (window.sdRot ? window.sdRot.rect(el) : el.getBoundingClientRect());
  // 画面在画布里的实际位置（视频按比例缩放、可能有黑边）
  function content() {
    const v = R.video, r = rc(v), s = rc(R.stage);
    const vw = v.videoWidth, vh = v.videoHeight;
    if (!vw || !vh) return null;
    const k = Math.min(r.width / vw, r.height / vh);
    const w = vw * k, h = vh * k;
    return { x: r.left - s.left + (r.width - w) / 2, y: r.top - s.top + (r.height - h) / 2, w, h };
  }
  function redraw() {
    const dpr = window.devicePixelRatio || 1;
    const s = rc(R.stage);
    const W = Math.round(s.width * dpr), H = Math.round(s.height * dpr);
    if (layer.width !== W || layer.height !== H) { layer.width = W; layer.height = H; }
    const g = layer.getContext('2d');
    g.setTransform(1, 0, 0, 1, 0, 0);
    g.clearRect(0, 0, W, H);
    const c = content();
    if (!c) return;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.lineCap = 'round'; g.lineJoin = 'round';
    const now = Date.now();
    for (const st of pen.strokes) {
      if (st.gone && st.gone < now) continue;
      g.strokeStyle = st.c;
      g.lineWidth = Math.max(1, st.w * c.h);
      g.beginPath();
      st.pts.forEach(([x, y], i) => { const px = c.x + x * c.w, py = c.y + y * c.h; if (i) g.lineTo(px, py); else g.moveTo(px, py); });
      if (st.pts.length === 1) g.lineTo(c.x + st.pts[0][0] * c.w + 0.01, c.y + st.pts[0][1] * c.h);
      g.stroke();
    }
  }
  // 本地这层笔迹画完后很快淡掉：对方屏幕上的真笔迹会出现在画面里，两层叠着反而看不清自动消失的效果
  const LOCAL_KEEP = 1500;
  setInterval(() => {
    if (!pen.strokes.length) return;
    const now = Date.now();
    const before = pen.strokes.length;
    pen.strokes = pen.strokes.filter((s) => !s.gone || s.gone > now);
    if (pen.strokes.length !== before) redraw();
  }, 300);
  window.addEventListener('resize', redraw);
  R.video.addEventListener('resize', redraw);

  const toNorm = (e) => {
    const c = content();
    if (!c) return null;
    const s = rc(R.stage);
    const p = window.sdRot ? window.sdRot.pt(e.clientX, e.clientY) : { x: e.clientX, y: e.clientY };
    const x = (p.x - s.left - c.x) / c.w, y = (p.y - s.top - c.y) / c.h;
    if (x < -0.02 || y < -0.02 || x > 1.02 || y > 1.02) return null;
    return [Math.min(1, Math.max(0, x)), Math.min(1, Math.max(0, y))];
  };
  const r4 = (n) => Math.round(n * 10000) / 10000;
  function flushMoves() {
    if (!pen.cur || !pen.queue.length) return;
    R.send({ t: 'draw', op: 'move', id: pen.cur.id, p: pen.queue.flat().map(r4) });
    pen.queue = [];
    pen.sentAt = Date.now();
  }
  layer.addEventListener('pointerdown', (e) => {
    if (!pen.on || e.button !== 0) return;
    e.preventDefault(); e.stopPropagation();
    const p = toNorm(e);
    if (!p) return;
    layer.setPointerCapture(e.pointerId);
    const st = { id: 's' + Date.now().toString(36) + (++pen.seq), c: pen.color, w: pen.width, pts: [p], gone: 0 };
    pen.strokes.push(st);
    pen.cur = st;
    R.send({ t: 'draw', op: 'begin', id: st.id, x: r4(p[0]), y: r4(p[1]), c: st.c, w: st.w, fade: pen.fade ? 3 : 0 });
    pen.sentAt = Date.now();
    redraw();
  });
  layer.addEventListener('pointermove', (e) => {
    if (!pen.cur) return;
    const p = toNorm(e);
    if (!p) return;
    const last = pen.cur.pts[pen.cur.pts.length - 1];
    if (Math.abs(last[0] - p[0]) + Math.abs(last[1] - p[1]) < 0.0015) return;
    pen.cur.pts.push(p);
    pen.queue.push(p);
    // 攒 30 毫秒发一次，减少消息数
    if (Date.now() - pen.sentAt > 30) flushMoves();
    redraw();
  });
  const endStroke = () => {
    if (!pen.cur) return;
    flushMoves();
    R.send({ t: 'draw', op: 'end', id: pen.cur.id });
    pen.cur.gone = Date.now() + LOCAL_KEEP;
    pen.cur = null;
  };
  layer.addEventListener('pointerup', endStroke);
  layer.addEventListener('pointercancel', endStroke);
  layer.addEventListener('contextmenu', (e) => e.preventDefault());
  layer.addEventListener('wheel', (e) => e.preventDefault(), { passive: false });

  // 撤销：记下发过的笔画编号，按顺序删
  const sentIds = [];
  const origSend = R.send;
  const track = (o) => { if (o.t === 'draw' && o.op === 'begin') { sentIds.push(o.id); if (sentIds.length > 500) sentIds.shift(); } };
  R.send = (o) => { track(o); return origSend(o); };
  function undo() {
    const id = sentIds.pop();
    if (!id) return;
    pen.strokes = pen.strokes.filter((s) => s.id !== id);
    R.send({ t: 'draw', op: 'del', id });
    redraw();
  }
  function clearAll(remote) {
    pen.strokes = [];
    pen.cur = null;
    if (remote && sentIds.length) R.send({ t: 'draw', op: 'clear' });
    sentIds.length = 0;
    redraw();
  }
  window.addEventListener('keydown', (e) => {
    if (!pen.on) return;
    if ((e.ctrlKey || e.metaKey) && e.code === 'KeyZ') { e.preventDefault(); e.stopImmediatePropagation(); undo(); }
    else if (e.code === 'Escape' && !document.fullscreenElement) { e.preventDefault(); e.stopImmediatePropagation(); setPen(false); }
  }, true);

  window.sdExtras = {
    privacyOn: () => priv.on,
    togglePrivacy: () => privBtn.onclick(),
    onHostMsg(m) {
      if (m.t === 'privacy') onPrivacy(m);
      else if (m.t === 'pimg') onPimg(m);
      else if (m.t === 'sec') {
        img.has = !!m.privacyImage;
        paintRights(m);
        paintImg();
        if (m.error && /隐私屏设置/.test(m.error)) R.toast(m.error, 4000);
      }
      else if (m.t === 'draw' && m.op === 'cleared') { clearAll(false); R.toast('对方本机清除了笔迹' + (m.reason ? '（' + m.reason + '）' : ''), 4000); }
    },
    // 会话结束 / 重连：状态归零（被控端那边会自动解除）
    reset() {
      priv.on = priv.pending = false; priv.unsupported = '';
      clearTimeout(priv.timer);
      paintPrivacy();
      if (pen.on) { pen.on = false; layer.classList.remove('on'); bar.hidden = true; paintBar(); }
      pen.strokes = []; pen.cur = null; sentIds.length = 0;
      redraw();
    },
  };
  // 观看模式、页内预览：这两个功能都不显示
  if (R.viewOnly()) { privBtn.hidden = true; row.hidden = true; penBtn.hidden = true; }
  paintPrivacy();
  paintBar();
})();
