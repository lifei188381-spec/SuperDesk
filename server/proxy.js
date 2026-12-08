// 反向代理：把内网里别的网页服务挂到 SuperDesk 这一个端口上（同一张证书、同一个端口，不用另开端口、另起 nginx）。
//
// config.json：
//   "proxy": [
//     { "host": "t3.example.com", "target": "http://192.168.3.105:3773" },        // 按域名分：整站都转过去（推荐）
//     { "path": "/grafana", "target": "http://127.0.0.1:3000", "auth": "user" }   // 按路径前缀分：对方得支持挂在子路径下
//   ]
// 每条规则：
//   host / path  二选一。host 是访问时用的域名（不带端口）；path 是路径前缀，转发时默认去掉（"strip": false 则原样带着）
//   target       转到哪里，http(s)://主机:端口
//   auth         谁能用："admin"（默认，只有管理员）、"user"（任何没停用的账号）、"none"（不拦，完全交给对方自己把关）
//   keepHost     true = 把浏览器发来的 Host 原样给对方；默认换成 target 的（多数服务认自己的地址）
// 把关：没登录的浏览器先看到一个登录页，用 SuperDesk 的账号登录，登录状态记在这个域名（或这个路径）下的 Cookie 里，
// 不会转给后面的服务。改了 config.json 里的 proxy 几秒内生效，不用重启。
const http = require('http');
const https = require('https');

const COOKIE = 'sd_px';
const LOGIN = '/_superdesk/login';
const LOGOUT = '/_superdesk/logout';
// 这些路径是 SuperDesk 自己的，不许被路径规则盖住
const RESERVED = new Set(['api', 'ws', 'ssh', 'tunnel', 'releases', 'console', 'vendor', '.well-known', '_superdesk']);
// 只管这一跳的头，不往下一跳带
const HOP = ['connection', 'keep-alive', 'proxy-authenticate', 'proxy-authorization', 'proxy-connection', 'te', 'trailer', 'transfer-encoding', 'upgrade'];

/** 把配置里的 proxy 整理成规则表；写得不对的那条跳过并说明原因 */
function parseRules(list, warn = () => {}) {
  const out = [];
  for (const r of Array.isArray(list) ? list : []) {
    const say = (why) => warn(`[反代] 跳过一条规则（${why}）：${JSON.stringify(r)}`);
    if (!r || typeof r !== 'object') { say('不是对象'); continue; }
    let target;
    try { target = new URL(String(r.target)); } catch { say('target 不是合法地址'); continue; }
    if (!/^https?:$/.test(target.protocol)) { say('target 要以 http:// 或 https:// 开头'); continue; }
    const auth = r.auth === undefined ? 'admin' : r.auth;
    if (!['admin', 'user', 'none'].includes(auth)) { say('auth 只能是 admin / user / none'); continue; }
    const rule = { target, auth, keepHost: !!r.keepHost, strip: r.strip !== false, host: '', path: '' };
    if (r.host && !r.path) {
      rule.host = String(r.host).trim().toLowerCase();
      if (!/^[a-z0-9.-]+$/.test(rule.host)) { say('host 只写域名，不带协议和端口'); continue; }
    } else if (r.path && !r.host) {
      rule.path = String(r.path).replace(/\/+$/, '');
      if (!/^(\/[\w.-]+)+$/.test(rule.path)) { say('path 写成 /名字 这样'); continue; }
      if (RESERVED.has(rule.path.split('/')[1])) { say('这个路径是 SuperDesk 自己用的'); continue; }
    } else { say('host 和 path 要填一个，且只填一个'); continue; }
    if (out.some((x) => x.host === rule.host && x.path === rule.path)) { say('和前面的重复'); continue; }
    out.push(rule);
  }
  // 路径长的先比：/a/b 不会被 /a 抢走
  return out.sort((a, b) => b.path.length - a.path.length);
}

const esc = (s) => String(s).replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
function loginPage(action, to, msg) {
  return `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex"><title>需要登录</title>
<style>body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#101317;color:#e8ebef;font:14px/1.5 -apple-system,BlinkMacSystemFont,"PingFang SC","Microsoft YaHei",sans-serif}
form{width:300px;max-width:calc(100vw - 32px);background:#171b21;border:1px solid #2a313b;border-radius:14px;padding:22px}
h1{font-size:16px;margin:0 0 4px}p{color:#8d96a3;font-size:12.5px;margin:0 0 14px}
input{display:block;width:100%;box-sizing:border-box;margin-bottom:10px;padding:9px 11px;border-radius:8px;border:1px solid #2a313b;background:#0f1318;color:inherit;font:inherit}
button{width:100%;padding:9px;border:0;border-radius:8px;background:#A32931;color:#fff;font:inherit;font-weight:600;cursor:pointer}
.e{color:#f0525a;min-height:18px;margin:8px 0 0}</style></head><body>
<form method="post" action="${esc(action)}"><h1>需要登录</h1><p>这个页面经 SuperDesk 转发，用 SuperDesk 的账号登录后才能打开。</p>
<input type="hidden" name="to" value="${esc(to)}"><input name="username" placeholder="账号" autocomplete="username" autocapitalize="off" spellcheck="false" autofocus required>
<input name="password" type="password" placeholder="密码" autocomplete="current-password" required><button>登录</button><p class="e">${esc(msg || '')}</p></form></body></html>`;
}

/**
 * deps：{ rules()（当前规则表）, checkToken, makeToken, login(username, password) → 账号或 null,
 *         locked(ip), noteFail(ip), clearFail(ip), ipOf(req), audit, tele, hasTls() }
 */
module.exports = function createProxy(deps) {
  const secureOf = (req) => !!(req.socket && req.socket.encrypted) || String(req.headers['x-forwarded-proto'] || '').split(',')[0].trim() === 'https';
  const hostOf = (req) => String(req.headers.host || '').toLowerCase().replace(/:\d+$/, '');
  const pathOf = (req) => { const u = String(req.url || '/'); const i = u.search(/[?#]/); return i < 0 ? u : u.slice(0, i); };

  function match(req) {
    const host = hostOf(req), p = pathOf(req);
    return deps.rules().find((r) => (r.host ? r.host === host : p === r.path || p.startsWith(r.path + '/'))) || null;
  }
  const cookieOf = (req) => (new RegExp(`(?:^|;\\s*)${COOKIE}=([^;]+)`).exec(String(req.headers.cookie || '')) || [])[1];
  /** 这个请求有没有资格过这条规则：'ok' / 'login'（没登录或登录失效）/ 'deny'（登录了但不够格） */
  function allowed(rule, req) {
    if (rule.auth === 'none') return 'ok';
    const u = deps.checkToken(cookieOf(req));
    if (!u) return 'login';
    return rule.auth === 'user' || u.role === 'admin' ? 'ok' : 'deny';
  }
  const setCookie = (rule, req, value, age) => `${COOKIE}=${value}; Path=${rule.path || '/'}; Max-Age=${age}; HttpOnly; SameSite=Lax${secureOf(req) ? '; Secure' : ''}`;
  const safeTo = (rule, to) => (typeof to === 'string' && to.startsWith(rule.path + '/') && !to.startsWith('//') && !/[\r\n\\]/.test(to) ? to : rule.path + '/');

  function page(res, code, rule, to, msg, extra) {
    res.writeHead(code, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store', 'X-Content-Type-Options': 'nosniff', 'X-Frame-Options': 'DENY', 'Referrer-Policy': 'no-referrer', ...extra });
    res.end(loginPage(rule.path + LOGIN, to, msg));
  }
  function readForm(req) {
    return new Promise((resolve) => {
      let buf = '';
      req.on('data', (c) => { buf += c; if (buf.length > 4096) { resolve(null); req.destroy(); } });
      req.on('end', () => resolve(new URLSearchParams(buf)));
      req.on('error', () => resolve(null));
    });
  }
  async function doLogin(rule, req, res) {
    const ip = deps.ipOf(req);
    const form = await readForm(req);
    if (!form) { res.writeHead(400); return res.end(); }
    const to = safeTo(rule, form.get('to'));
    if (deps.locked(ip)) return page(res, 429, rule, to, '尝试次数过多，请 15 分钟后再试');
    const u = deps.login(form.get('username'), form.get('password'));
    if (!u) {
      deps.noteFail(ip);
      deps.tele.srv('login.fail', { kind: 'proxy', name: String(form.get('username') || '').slice(0, 30) }, 'warn', { ip, rate: 'login.fail', max: 100 });
      return page(res, 401, rule, to, '账号或密码错误');
    }
    deps.clearFail(ip);
    if (rule.auth === 'admin' && u.role !== 'admin') return page(res, 403, rule, to, '这个账号没有权限打开这个页面（只有管理员可以）');
    deps.audit(u, 'proxy-login', rule.host || rule.path, ip);
    res.writeHead(303, { Location: to, 'Cache-Control': 'no-store', 'Set-Cookie': setCookie(rule, req, deps.makeToken(u), 30 * 86400) });
    res.end();
  }

  /** 发给后面那台服务的请求头 */
  function upHeaders(rule, req) {
    const h = { ...req.headers };
    for (const k of HOP) delete h[k];
    const ours = String(req.headers.host || '');
    const proto = secureOf(req) ? 'https' : 'http';
    if (!rule.keepHost) {
      h.host = rule.target.host;
      // 浏览器是从我们这个地址发起的（同源）：Origin 也换成对方自己的，不然对方的同源检查过不去。别处来的原样留着
      if (h.origin === `${proto}://${ours}`) h.origin = rule.target.origin;
    }
    // 登录状态是我们自己的，不交给后面的服务
    if (h.cookie) {
      const rest = String(h.cookie).split(/;\s*/).filter((c) => !c.startsWith(COOKIE + '='));
      if (rest.length) h.cookie = rest.join('; '); else delete h.cookie;
    }
    const ip = String(deps.ipOf(req)).replace(/^::ffff:/, '');
    h['x-forwarded-for'] = req.headers['x-forwarded-for'] ? `${req.headers['x-forwarded-for']}, ${ip}` : ip;
    h['x-forwarded-proto'] = proto;
    h['x-forwarded-host'] = ours;
    if (rule.path) h['x-forwarded-prefix'] = rule.path;
    return h;
  }
  const upPath = (rule, req) => {
    const base = rule.target.pathname.replace(/\/+$/, '');
    const p = rule.path && rule.strip ? String(req.url).slice(rule.path.length) || '/' : String(req.url);
    return base + (p.startsWith('/') ? p : '/' + p);
  };
  const upOpts = (rule, req, headers) => ({
    protocol: rule.target.protocol, hostname: rule.target.hostname.replace(/^\[|\]$/g, ''), port: rule.target.port || (rule.target.protocol === 'https:' ? 443 : 80),
    method: req.method, path: upPath(rule, req), headers, agent: false,
  });
  const client = (rule) => (rule.target.protocol === 'https:' ? https : http);
  /** 对方回的跳转地址：指向它自己的换成我们的；按路径分的规则再把前缀补回去 */
  function fixLocation(rule, req, loc) {
    if (typeof loc !== 'string') return loc;
    const mine = `${secureOf(req) ? 'https' : 'http'}://${req.headers.host || ''}`;
    const pre = rule.path && rule.strip ? rule.path : '';
    if (loc.startsWith(rule.target.origin + '/') || loc === rule.target.origin) return mine + pre + (loc.slice(rule.target.origin.length) || '/');
    if (pre && loc.startsWith('/') && !loc.startsWith('//')) return pre + loc;
    return loc;
  }
  function fail(rule, req, e) {
    deps.tele.srv('proxy.fail', { rule: rule.host || rule.path, code: (e && e.code) || '', msg: String((e && e.message) || e).slice(0, 200) }, 'warn', { ip: deps.ipOf(req), rate: 'proxy.fail', max: 30 });
  }

  function forward(rule, req, res) {
    const up = client(rule).request(upOpts(rule, req, upHeaders(rule, req)), (ur) => {
      const h = { ...ur.headers };
      for (const k of HOP) delete h[k];
      if (h.location) h.location = fixLocation(rule, req, h.location);
      res.writeHead(ur.statusCode, ur.statusMessage, h);
      ur.pipe(res);
      ur.on('error', () => res.destroy());
    });
    up.on('error', (e) => {
      fail(rule, req, e);
      if (res.headersSent) return res.destroy();
      res.writeHead(502, { 'Content-Type': 'text/plain; charset=utf-8', 'Cache-Control': 'no-store' });
      res.end('SuperDesk 反向代理：后面的服务连不上（' + ((e && e.code) || '出错') + '）');
    });
    // 浏览器走了（关页面、取消请求）：后面那条也断开，长连接（事件流）才不会一直挂着
    res.on('close', () => { if (!res.writableEnded) up.destroy(); });
    req.pipe(up);
  }

  /** HTTP 请求归不归反代管：归就处理并返回 true */
  function handleHttp(req, res) {
    const rule = match(req);
    if (!rule) return false;
    const p = pathOf(req);
    // 要登录的页面不走明文：有证书就先换到 https（同一个端口）
    if (rule.auth !== 'none' && !secureOf(req) && deps.hasTls() && (req.method === 'GET' || req.method === 'HEAD')) {
      res.writeHead(307, { Location: `https://${req.headers.host}${req.url}`, 'Cache-Control': 'no-store' });
      res.end();
      return true;
    }
    if (rule.path && p === rule.path) {
      res.writeHead(302, { Location: rule.path + '/' + String(req.url).slice(p.length), 'Cache-Control': 'no-cache' });
      res.end();
      return true;
    }
    if (rule.auth !== 'none') {
      if (p === rule.path + LOGIN && req.method === 'POST') { doLogin(rule, req, res).catch(() => { try { res.destroy(); } catch {} }); return true; }
      if (p === rule.path + LOGOUT) {
        res.writeHead(303, { Location: rule.path + '/', 'Cache-Control': 'no-store', 'Set-Cookie': setCookie(rule, req, '', 0) });
        res.end();
        return true;
      }
      const a = allowed(rule, req);
      if (a !== 'ok') {
        const html = req.method === 'GET' && /text\/html/.test(String(req.headers.accept || ''));
        if (html) page(res, a === 'deny' ? 403 : 401, rule, safeTo(rule, req.url), a === 'deny' ? '当前登录的账号没有权限打开这个页面，换一个管理员账号登录' : '');
        else { res.writeHead(a === 'deny' ? 403 : 401, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' }); res.end(JSON.stringify({ error: '需要先登录 SuperDesk' })); }
        req.resume();
        return true;
      }
    }
    forward(rule, req, res);
    return true;
  }

  /** WebSocket（和其他协议升级）归不归反代管：归就接过去并返回 true */
  function handleUpgrade(req, socket, head) {
    const rule = match(req);
    if (!rule) return false;
    socket.on('error', () => {});
    const refuse = (code, text) => { try { socket.end(`HTTP/1.1 ${code} ${text}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`); } catch {} };
    if (allowed(rule, req) !== 'ok') { refuse(401, 'Unauthorized'); return true; }
    const headers = { ...upHeaders(rule, req), connection: 'Upgrade', upgrade: req.headers.upgrade };
    const up = client(rule).request(upOpts(rule, req, headers));
    up.on('upgrade', (ur, usock, uhead) => {
      const lines = [`HTTP/1.1 ${ur.statusCode} ${ur.statusMessage}`];
      for (let i = 0; i < ur.rawHeaders.length; i += 2) lines.push(`${ur.rawHeaders[i]}: ${ur.rawHeaders[i + 1]}`);
      socket.write(lines.join('\r\n') + '\r\n\r\n');
      if (uhead && uhead.length) socket.write(uhead);
      if (head && head.length) usock.write(head);
      for (const s of [socket, usock]) { s.setTimeout(0); s.setNoDelay(true); s.setKeepAlive(true, 30000); }
      usock.on('error', () => socket.destroy());
      socket.on('error', () => usock.destroy());
      usock.on('close', () => socket.destroy());
      socket.on('close', () => usock.destroy());
      usock.pipe(socket);
      socket.pipe(usock);
    });
    // 对方没同意升级：把它的回答原样给浏览器
    up.on('response', (ur) => {
      const lines = [`HTTP/1.1 ${ur.statusCode} ${ur.statusMessage}`, 'Connection: close'];
      for (let i = 0; i < ur.rawHeaders.length; i += 2) if (!HOP.includes(ur.rawHeaders[i].toLowerCase())) lines.push(`${ur.rawHeaders[i]}: ${ur.rawHeaders[i + 1]}`);
      socket.write(lines.join('\r\n') + '\r\n\r\n');
      ur.pipe(socket);
    });
    up.on('error', (e) => { fail(rule, req, e); refuse(502, 'Bad Gateway'); });
    socket.on('close', () => up.destroy());
    up.end();
    return true;
  }

  return { handleHttp, handleUpgrade, match };
};
module.exports.parseRules = parseRules;
