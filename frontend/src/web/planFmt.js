// 档位和流量页面共用的格式化。流量按十进制（1 GB = 10^9 字节），和档位里“每月 GB”的算法一致
export const fmtGB = (n) => {
  n = Number(n) || 0;
  if (n >= 1e9) return (n / 1e9).toFixed(n >= 1e11 ? 0 : 2) + ' GB';
  if (n >= 1e6) return (n / 1e6).toFixed(1) + ' MB';
  if (n >= 1e3) return (n / 1e3).toFixed(0) + ' KB';
  return n + ' B';
};
/** 速率：字节 / 秒 → Mbps */
export const fmtRate = (bps) => ((Number(bps) || 0) * 8 / 1e6).toFixed(2) + ' Mbps';
/** 限速：kbps，null = 不限 */
export const fmtKbps = (k) => (k == null ? '不限' : k >= 1000 ? (k / 1000).toFixed(k % 1000 ? 1 : 0) + ' Mbps' : k + ' kbps');
/** 某项限额给人看的写法 */
export function fmtLimit(key, v) {
  if (v == null) return '不限';
  if (key === 'relayKbps' || key === 'relayOverKbps' || key === 'tunnelKbps') return key === 'relayOverKbps' && v === 0 ? '不再开中继' : fmtKbps(v);
  if (key === 'relayGBMonth') return v + ' GB';
  if (key === 'idlePauseMin') return v ? v + ' 分钟' : '不暂停';
  if (key === 'tunnels' && v === 0) return '未开放';
  return String(v);
}
