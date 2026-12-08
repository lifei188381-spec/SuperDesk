// 远控标题栏的“安全状态”面板（盾牌图标）：防窥模式、被控静音、对方的锁屏设置、本机浮窗
// 和被控端的约定：发 {t:'sec'} 取状态，{t:'mute', on} 临时开关被控静音；被控端回 {t:'sec', muted, muteLocal, lockOnDisconnect, lockOnConnect, indicator, privacyPolicy, privacyImage, scope?, error?}
// scope：本控制端在对方授权名单里的权限范围（协议第 3.5 节）；配对码可以只给一部分（{t:'pair-code', scope}，不能超过自己的）
(() => {
  const SD = window.SD, ex = () => window.sdExtras;
  const clip = document.getElementById('r-clip');
  if (!SD || !clip) return;
  const btn = document.createElement('button');
  btn.id = 'r-sec';
  btn.type = 'button';
  btn.title = '安全状态：防窥模式、被控静音、对方的锁屏设置、配对码';
  btn.dataset.pop = 'r-sec-pop';   // 工具栏分组下拉的约定（见 app.js）：点它先收起“更多”
  const ICON = '<path d="M12 3l7 3v5c0 4.5-3 8.4-7 10-4-1.6-7-5.5-7-10V6z"/><path d="M9 12l2 2 4-4"/>';
  const pop = document.createElement('div');
  pop.id = 'r-sec-pop';
  pop.className = 'tb-pop right';
  pop.hidden = true;
  // 新版工具栏：按钮是“更多 → 协助与安全”里的第一项，面板挂在“更多”那一组下面（对齐“更多”按钮）
  const safe = document.getElementById('r-sec-safe'), more = document.getElementById('r-more');
  if (safe && more) {
    btn.innerHTML = '<svg class="mi" viewBox="0 0 24 24">' + ICON + '</svg>安全状态…';
    safe.querySelector('.tb-cap').after(btn);
    more.parentNode.append(pop);
  } else {
    // 老布局：和剪贴板按钮一样包一层 .tb-more（弹层靠它定位），放在剪贴板那一组的前面
    btn.className = 'ico';
    btn.innerHTML = '<svg viewBox="0 0 24 24">' + ICON + '</svg>';
    const wrap = document.createElement('span');
    wrap.className = 'tb-more';
    wrap.append(btn, pop);
    (clip.closest('.tb-more') || clip).before(wrap);
  }
  const css = document.createElement('style');
  css.textContent = `
#r-sec-pop { min-width: 270px; gap: 2px; }
#r-sec-pop .sh { display: flex; justify-content: space-between; align-items: center; padding: 2px 4px 6px; font-weight: 600; }
#r-sec-pop .tag { font-size: 11.5px; padding: 1px 8px; border-radius: 10px; background: #2b3440; color: #e0a400; font-weight: 400; }
#r-sec-pop .tag.ok { color: #34c759; }
#r-sec-pop .it { display: flex; justify-content: space-between; align-items: center; gap: 10px; padding: 6px 4px; border-top: 1px solid var(--line, #2a313b); font-size: 12.5px; }
#r-sec-pop .it small { display: block; color: var(--muted, #8b929c); font-size: 11.5px; }
#r-sec-pop .it button { height: 24px; padding: 0 10px; font-size: 12px; width: auto; margin: 0; }
#r-sec.warn svg { color: #e0a400; }
#r-sec-pop select { height: 24px; font-size: 12px; background: #0f1318; color: inherit; border: 1px solid #39414d; border-radius: 6px; margin-right: 6px; }
#r-sec-pop .pc { display: block; font-size: 20px; letter-spacing: 3px; color: var(--fg, #e6e9ee); font-variant-numeric: tabular-nums; margin: 2px 0; }
`;
  document.head.append(css);
  let st = null;
  const yes = (b, a, c) => (b ? a : c);
  function paint() {
    const priv = ex() && ex().privacyOn();
    const ok = priv || (st && st.muted);
    btn.classList.toggle('warn', !!st && !ok);
    if (!st) { pop.innerHTML = '<div class="sh">安全状态</div><div class="it">正在读取对方的设置…（对方版本太旧时没有这些信息）</div>'; return; }
    pop.innerHTML = `<div class="sh">安全状态 <span class="tag ${ok ? 'ok' : ''}">${ok ? '已防护' : '需关注'}</span></div>`
      + `<div class="it"><span>防窥模式<small>${yes(priv, '对方屏幕已遮住，旁人看不到', '对方屏幕未遮挡，旁人可见')}</small></span><button data-a="priv">${yes(priv, '关闭', '开启')}</button></div>`
      + `<div class="it"><span>被控静音<small>${yes(st.muted, '对方电脑不外放（声音照样传给你）', '对方电脑正常外放')}</small></span><button data-a="mute">${yes(st.muted, '恢复声音', '静音')}</button></div>`
      + `<div class="it"><span>自动锁屏<small>${yes(st.lockOnDisconnect, '结束远程后自动锁屏', '未开启（在对方电脑的设置里修改）')}${st.lockOnConnect ? '；连接时先锁屏' : ''}</small></span></div>`
      + `<div class="it"><span>对方本机浮窗<small>${yes(st.indicator, '对方屏幕上显示有谁在连接', '对方关掉了浮窗')}</small></span></div>`
      + (Array.isArray(st.scope) && st.scope.length < 5 ? `<div class="it"><span>本控制端的权限<small>${scopeText(st.scope)}（在对方电脑的“设置 → 已授权的控制端”里改）</small></span></div>` : '')
      + (st.pair ? `<div class="it"><span>配对码<small>${pairCode ? `<b class="pc">${pairCode.code.replace(/^(\d{3})/, '$1 ')}</b>给新的浏览器或手机输入；${pairLeft()}内有效，只能用一次${Array.isArray(pairCode.scope) ? '；权限：' + scopeText(pairCode.scope) : ''}` : '对方开了锁定模式时，新的控制端凭它加进授权名单'}</small></span><span style="white-space:nowrap"><select data-a="ps" title="配对进来的控制端能做什么">${PRESETS.map((p, i) => `<option value="${i}"${i === preset ? ' selected' : ''}>${p[0]}</option>`).join('')}</select><button data-a="pair">${pairCode ? '换一个' : '生成'}</button></span></div>` : '');
  }
  // 权限范围的名字（协议第 3.5 节）
  const NAMES = { view: '看画面', control: '键鼠控制', term: '远程终端', file: '文件传输', tunnel: '端口隧道', net: '组网' };
  const scopeText = (a) => (a.filter((x) => NAMES[x]).map((x) => NAMES[x]).join('、') || '无');
  // 生成配对码时可选的范围；设备会再和本控制端自己的范围取交集
  const PRESETS = [['完全控制', null], ['只看画面', ['view']], ['键鼠控制', ['view', 'control']], ['只传文件', ['file']]];
  let preset = 0;
  // 配对码（协议第 3.4 节）：经端到端加密的数据通道向对方要，服务器看不到
  let pairCode = null;
  const pairLeft = () => { const s = Math.max(0, pairCode.exp - Date.now() / 1000); return s > 90 ? Math.round(s / 60) + ' 分钟' : Math.round(s) + ' 秒'; };
  pop.addEventListener('click', (e) => {
    e.stopPropagation();
    const a = e.target.dataset && e.target.dataset.a;
    if (a === 'priv' && ex()) { ex().togglePrivacy(); setTimeout(paint, 1500); }
    if (a === 'mute' && st) SD.send({ t: 'mute', on: !st.muted });
    if (a === 'pair') SD.send(PRESETS[preset][1] ? { t: 'pair-code', scope: PRESETS[preset][1] } : { t: 'pair-code' });
  });
  pop.addEventListener('change', (e) => { if (e.target.dataset && e.target.dataset.a === 'ps') preset = +e.target.value || 0; });
  btn.onclick = (e) => {
    e.stopPropagation();
    pop.hidden = !pop.hidden;
    if (!pop.hidden) { paint(); if (SD.open) SD.send({ t: 'sec' }); }
  };
  document.addEventListener('click', (e) => { if (!pop.hidden && !pop.contains(e.target) && e.target !== btn) pop.hidden = true; });
  SD.on('host', (m) => {
    if (m.t === 'sec') { st = m; if (m.error) window.sdRemote && window.sdRemote.toast('被控静音没成功：' + m.error, 5000); paint(); }
    if (m.t === 'privacy') paint();
    if (m.t === 'pair-code') {
      if (m.error) { window.sdRemote && window.sdRemote.toast('生成配对码没成功：' + m.error, 5000); return; }
      pairCode = { code: String(m.code || ''), exp: Number(m.exp) || 0, scope: m.scope };
      paint();
    }
  });
  // 连上后取一次状态（通道打开前发不出去，等一下）
  SD.on('begin', () => {
    st = null; pairCode = null; paint();
    let n = 0;
    const t = setInterval(() => { if (SD.open) { SD.send({ t: 'sec' }); clearInterval(t); } else if (++n > 40) clearInterval(t); }, 500);
  });
})();
