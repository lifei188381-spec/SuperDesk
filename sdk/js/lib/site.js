// 服务方（规范第 7、8、9 节）：读声明、解析“设备码@站点”、登录、取中继凭证。
'use strict';

/** “设备码@站点” → { id, site }；不带 @ 的 site 为 ''（指主服务方）。格式不对返回 null */
function parseAddress(s) {
  const m = /^(\d{9})(?:@([A-Za-z0-9.-]+(?::\d{1,5})?))?$/.exec(String(s || '').replace(/\s/g, ''));
  return m ? { id: m[1], site: (m[2] || '').toLowerCase() } : null;
}

/**
 * 读一家的声明。addr 可以是完整地址（http(s)://…），也可以只有主机名（先试 https 再试 http）。
 * @returns {Promise<{base: string, ws: string, guest: boolean, openHost: boolean, hostKey: string, raw: object}>}
 */
async function declaration(addr, { timeout = 8000 } = {}) {
  const a = String(addr || '').trim().replace(/\/+$/, '');
  const bases = /^https?:\/\//.test(a) ? [a] : ['https://' + a, 'http://' + a];
  let last = new Error('地址不对');
  for (const base of bases) {
    try {
      const res = await fetch(base + '/.well-known/superdesk', { signal: AbortSignal.timeout(timeout) });
      if (!res.ok) throw new Error('HTTP ' + res.status);
      const raw = await res.json();
      if (!raw || raw.v === undefined || !raw.identity || raw.identity.proto !== 'sd1') throw new Error('不是 sd1 的声明');
      const r = raw.rendezvous || {};
      return { base, ws: r.ws || base.replace(/^http/, 'ws') + '/ws', guest: r.guest === true, openHost: r.openHost === true, hostKey: r.hostKey || '', raw };
    } catch (e) { last = e; }
  }
  throw new Error('读不到这家的声明：' + last.message);
}

async function post(base, path, body) {
  const res = await fetch(base + path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  const d = await res.json().catch(() => ({}));
  if (!res.ok || !d.token) throw Object.assign(new Error(d.error || '请求失败（HTTP ' + res.status + '）'), { status: res.status });
  return d;
}
/** 登录（规范第 9 节），返回 { token, user }。令牌只能用在这一家 */
const login = (base, username, password) => post(base, '/api/login', { username, password });
const register = (base, username, password, invite) => post(base, '/api/register', { username, password, invite });

/** 取中继的短期凭证（规范 5.2），返回 RTCIceServer 数组 */
async function turnCredential(decl, token) {
  const t = decl.raw && decl.raw.turn;
  if (!t || !t.credentials) return [];
  const res = await fetch(t.credentials, { headers: { Authorization: 'Bearer ' + token } });
  if (!res.ok) throw new Error('取中继凭证失败（HTTP ' + res.status + '）');
  const d = await res.json();
  return (d.uris || []).map((urls) => ({ urls, username: d.username, credential: d.password }));
}

module.exports = { parseAddress, declaration, login, register, turnCredential };
