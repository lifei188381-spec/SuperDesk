export const fmtCode = (id) => (id ? String(id).replace(/(\d{3})(?=\d)/g, '$1 ') : '—');
export const digits = (v) => String(v || '').replace(/\D/g, '');
export const fmtBytes = (n) => (n == null ? '--' : n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(1) + ' KB' : n < 1073741824 ? (n / 1048576).toFixed(1) + ' MB' : (n / 1073741824).toFixed(2) + ' GB');
export const ago = (ts) => {
  if (!ts) return '';
  const m = Math.floor((Date.now() - ts) / 60000);
  return m < 1 ? '刚刚' : m < 60 ? m + ' 分钟前' : m < 1440 ? Math.floor(m / 60) + ' 小时前' : m < 2880 ? '昨天' : new Date(ts).toLocaleDateString([], { month: '2-digit', day: '2-digit' });
};
export const fmtTime = (ts) => (ts ? new Date(ts).toLocaleString([], { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' }) : '—');
export const OSN = { darwin: 'Mac', win32: 'Win', windows: 'Win', linux: 'Linux' };
export const OSFULL = { darwin: 'macOS', win32: 'Windows', windows: 'Windows', linux: 'Linux' };
export const lsGet = (k, d) => { try { const v = localStorage.getItem(k); return v == null ? d : JSON.parse(v); } catch (e) { return d; } };
export const lsSet = (k, v) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch (e) {} };
