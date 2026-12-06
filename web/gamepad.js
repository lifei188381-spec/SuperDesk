'use strict';
// 手柄：用浏览器 Gamepad API 读本机手柄，按 XInput（Xbox 360）布局发给被控端，被控端变成虚拟手柄。
// 消息：{t:'pad', i, b, lt, rt, lx, ly, rx, ry}（只在变化时发，最快约 120 次/秒），拔掉时 {t:'pad', i, off:1}
// 被控端回 {t:'padst', ok, code, msg, url?}：code = ok / novigem（Windows 没装 ViGEmBus）/ unsupported（macOS）/ err
(() => {
  const SD = window.SD;
  if (!SD || !navigator.getGamepads) return;
  // 标准布局（mapping=standard）按钮序号 → XInput 按键位
  const BTN = [0x1000, 0x2000, 0x4000, 0x8000, 0x0100, 0x0200, 0, 0, 0x0020, 0x0010, 0x0040, 0x0080, 0x0001, 0x0002, 0x0004, 0x0008, 0x0400];
  const INTERVAL = 8;          // ≈120Hz
  const DEAD = 0.06;           // 摇杆死区：去掉静止时的抖动，免得一直发
  const last = [null, null, null, null], lastAt = [0, 0, 0, 0];
  let host = null, waitTimer = 0, timer = 0, names = [];

  const axis = (v, inv) => {
    v = Number.isFinite(v) ? v : 0;
    if (Math.abs(v) < DEAD) v = 0;
    v = Math.round(v * 512) / 512;   // 量化，减少无意义的小变化
    return Math.max(-32768, Math.min(32767, Math.round((inv ? -v : v) * 32767)));
  };
  const trig = (b) => Math.round(255 * Math.max(0, Math.min(1, b ? b.value || (b.pressed ? 1 : 0) : 0)));
  function read(gp) {
    let b = 0;
    gp.buttons.forEach((x, i) => { if (BTN[i] && x && (x.pressed || x.value > 0.5)) b |= BTN[i]; });
    // 浏览器的 Y 轴向下为正，XInput 向上为正
    return { b, lt: trig(gp.buttons[6]), rt: trig(gp.buttons[7]), lx: axis(gp.axes[0]), ly: axis(gp.axes[1], true), rx: axis(gp.axes[2]), ry: axis(gp.axes[3], true) };
  }
  const pads = () => { try { return [...(navigator.getGamepads() || [])]; } catch { return []; } };

  function tick() {
    if (!SD.sid) return;
    if (!SD.open) return schedule(300);   // 数据通道还没通：等通了再发，免得第一份状态丢掉
    const now = performance.now();
    const list = pads();
    const seen = [false, false, false, false];
    const nm = [];
    for (const gp of list) {
      if (!gp || !gp.connected || gp.index > 3) continue;
      const i = gp.index;
      seen[i] = true;
      nm.push(gp.id);
      const s = read(gp);
      const key = `${s.b},${s.lt},${s.rt},${s.lx},${s.ly},${s.rx},${s.ry}`;
      if (key === last[i] || now - lastAt[i] < INTERVAL) continue;
      last[i] = key; lastAt[i] = now;
      SD.send({ t: 'pad', i, ...s });
      if (!host && !waitTimer) {
        // 老版本被控端不认识手柄消息、也不回话：3 秒没回音就提示
        waitTimer = setTimeout(() => { if (!host && SD.sid) { host = { ok: false, code: 'old', msg: '被控端版本较旧，不支持手柄，请升级被控端' }; render(); } }, 3000);
      }
    }
    for (let i = 0; i < 4; i++) {
      if (!seen[i] && last[i] !== null) { last[i] = null; SD.send({ t: 'pad', i, off: 1 }); }
    }
    if (nm.join('|') !== names.join('|')) { names = nm; render(); }
    // 有手柄时快速轮询，没有时 1 秒看一次（有的浏览器要按一下手柄才“出现”）
    schedule(nm.length ? INTERVAL : 1000);
  }
  function schedule(ms) {
    clearTimeout(timer);
    timer = setTimeout(tick, ms);
  }

  // “输入”下拉里（老布局在“更多”里，以及手机悬浮菜单里）显示手柄状态
  const pop = document.querySelector('#r-in-pop') || document.querySelector('#r-pop');
  if (pop && !document.querySelector('#r-pad')) {
    const el = document.createElement('div');
    el.id = 'r-pad';
    el.className = 'pad-st';
    pop.appendChild(el);
  }
  function render() {
    const short = (id) => String(id).replace(/\s*\(.*?\)\s*/g, ' ').replace(/\s+/g, ' ').trim().slice(0, 28) || '手柄';
    for (const el of document.querySelectorAll('.pad-st')) {
      el.textContent = '';
      const line = document.createElement('div');
      line.textContent = names.length ? '🎮 手柄：' + names.map(short).join('、') : '🎮 手柄：未连接（接上后按任意键）';
      el.appendChild(line);
      if (names.length && host) {
        const st = document.createElement('div');
        st.className = host.ok ? 'ok' : 'bad';
        st.textContent = host.ok ? '被控端已就绪' : host.msg || '被控端不支持手柄';
        if (host.code === 'novigem' && host.url) {
          st.textContent = (host.msg || '被控端需要安装 ViGEmBus') + '：';
          const a = document.createElement('a');
          a.href = host.url; a.target = '_blank'; a.rel = 'noopener';
          a.textContent = '官方下载';
          st.appendChild(a);
        }
        el.appendChild(st);
      }
    }
  }
  SD.on('host', (m) => {
    if (m.t !== 'padst') return;
    clearTimeout(waitTimer);
    const first = !host || host.code === 'old';
    host = m;
    render();
    if (!m.ok && first) {
      const t = document.querySelector('#toast');
      if (t) { t.textContent = '手柄：' + (m.code === 'novigem' ? '被控端需要安装 ViGEmBus（' + (m.url || '') + '）' : m.msg); t.hidden = false; setTimeout(() => (t.hidden = true), 6000); }
    }
  });
  SD.on('begin', () => { host = null; clearTimeout(waitTimer); waitTimer = 0; last.fill(null); render(); schedule(500); });
  SD.on('close', () => { clearTimeout(timer); clearTimeout(waitTimer); waitTimer = 0; host = null; render(); });
  window.addEventListener('gamepadconnected', () => SD.sid && schedule(0));
  window.addEventListener('gamepaddisconnected', () => SD.sid && schedule(0));
  render();
  SD.gamepad = { read, get host() { return host; }, tick };
})();
