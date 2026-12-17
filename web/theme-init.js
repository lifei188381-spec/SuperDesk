// 全站统一主题初始化脚本：默认跟随系统明暗主题，支持跨窗口 storage 同步，避免首屏闪烁
(function () {
  var mq = window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null;
  function apply() {
    var m = 'system';
    try { m = localStorage.getItem('sd_theme') || 'system'; } catch (e) {}
    var dark = m === 'light' ? false : m === 'dark' ? true : (mq ? mq.matches : true);
    var r = document.documentElement;
    r.setAttribute('data-theme', dark ? 'dark' : 'light');
    r.style.colorScheme = dark ? 'dark' : 'light';
  }
  apply();
  if (mq && mq.addEventListener) mq.addEventListener('change', apply);
  window.addEventListener('storage', function (e) { if (e.key === 'sd_theme') apply(); });
})();
