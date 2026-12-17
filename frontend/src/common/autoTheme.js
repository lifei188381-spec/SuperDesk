// 轻量主题同步（不引入 Naive UI）：默认跟随系统，响应 sd_theme 跨窗口变化与系统明暗切换
export function initAutoTheme() {
  const mq = window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null;
  const readMode = () => {
    try { return localStorage.getItem('sd_theme') || 'system'; } catch { return 'system'; }
  };
  const apply = () => {
    const m = readMode();
    const dark = m === 'light' ? false : m === 'dark' ? true : (mq ? mq.matches : true);
    const r = document.documentElement;
    r.dataset.theme = dark ? 'dark' : 'light';
    r.style.colorScheme = dark ? 'dark' : 'light';
  };
  apply();
  mq?.addEventListener?.('change', apply);
  window.addEventListener('storage', (e) => {
    if (e.key === 'sd_theme') apply();
  });
}
