// 远控标题栏的“安全状态”面板（盾牌图标）：防窥模式、被控静音、对方的锁屏设置、本机浮窗
// 和被控端的约定：发 {t:'sec'} 取状态，{t:'mute', on} 临时开关被控静音；被控端回 {t:'sec', muted, muteLocal, lockOnDisconnect, lockOnConnect, indicator, privacyPolicy, privacyImage, error?}
(() => {
  const SD = window.SD, ex = () => window.sdExtras;
  const clip = document.getElementById('r-clip');
  if (!SD || !clip) return;
  const btn = document.createElement('button');
  btn.id = 'r-sec';
  btn.className = 'ico';
  btn.title = '安全状态';
  btn.innerHTML = '<svg viewBox="0 0 24 24"><path d="M12 3l7 3v5c0 4.5-3 8.4-7 10-4-1.6-7-5.5-7-10V6z"/><path d="M9 12l2 2 4-4"/></svg>';
  const pop = document.createElement('div');
  pop.id = 'r-sec-pop';
  pop.className = 'tb-pop right';
  pop.hidden = true;
  // 和剪贴板按钮一样包一层 .tb-more（弹层靠它定位），放在剪贴板那一组的前面
  const wrap = document.createElement('span');
  wrap.className = 'tb-more';
  wrap.append(btn, pop);
  (clip.closest('.tb-more') || clip).before(wrap);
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
      + (st.pair ? `<div class="it"><span>配对码<small>${pairCode ? `<b class="pc">${pairCode.code.replace(/^(\d{3})/, '$1 ')}</b>给新的浏览器或手机输入；${pairLeft()}内有效，只能用一次` : '对方开了锁定模式时，新的控制端凭它加进授权名单'}</small></span><button data-a="pair">${pairCode ? '换一个' : '生成'}</button></div>` : '');
  }
  // 配对码（协议第 3.4 节）：经端到端加密的数据通道向对方要，服务器看不到
  let pairCode = null;
  const pairLeft = () => { const s = Math.max(0, pairCode.exp - Date.now() / 1000); return s > 90 ? Math.round(s / 60) + ' 分钟' : Math.round(s) + ' 秒'; };
  pop.addEventListener('click', (e) => {
    e.stopPropagation();
    const a = e.target.dataset && e.target.dataset.a;
    if (a === 'priv' && ex()) { ex().togglePrivacy(); setTimeout(paint, 1500); }
    if (a === 'mute' && st) SD.send({ t: 'mute', on: !st.muted });
    if (a === 'pair') SD.send({ t: 'pair-code' });
  });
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
      pairCode = { code: String(m.code || ''), exp: Number(m.exp) || 0 };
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
