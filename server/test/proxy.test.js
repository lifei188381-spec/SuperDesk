// 反向代理（server/proxy.js）：按域名、按路径前缀转发，登录把关，WebSocket，规则热更新
const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const http = require('http');
const { spawn } = require('child_process');
const WebSocket = require('ws');
const { parseRules } = require('../proxy');

/** 后面那台“别的网页服务”：把收到的东西回显出来 */
function upstream() {
  const srv = http.createServer((req, res) => {
    if (req.url === '/redir') { res.writeHead(302, { Location: '/landed' }); return res.end(); }
    let body = '';
    req.on('data', (c) => (body += c));
    req.on('end', () => {
      res.writeHead(200, { 'Content-Type': 'application/json', 'Set-Cookie': ['a=1', 'b=2'] });
      res.end(JSON.stringify({ url: req.url, method: req.method, host: req.headers.host, cookie: req.headers.cookie || '', xfh: req.headers['x-forwarded-host'], body }));
    });
  });
  const wss = new WebSocket.Server({ server: srv });
  wss.on('connection', (ws, req) => ws.on('message', (m) => ws.send(`echo:${m}:${req.url}`)));
  return new Promise((r) => srv.listen(0, '127.0.0.1', () => r({ port: srv.address().port, close: () => { wss.close(); srv.close(); srv.closeAllConnections(); } })));
}
async function startServer(proxy) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-proxy-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  const cfg = { telemetry: { enabled: false }, turn: { enabled: false }, proxy };
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify(cfg));
  const proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env: { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = '';
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
    const on = (b) => { out += b; if (/\[SuperDesk\]/.test(out)) { clearTimeout(timer); resolve(); } };
    proc.stdout.on('data', on);
    proc.stderr.on('data', on);
    proc.on('exit', (c) => reject(new Error('服务器退出 ' + c + '：' + out)));
  });
  const pass = (/初始密码\s*:\s*(\S+)/.exec(out) || [])[1];
  const stop = () => { proc.removeAllListeners('exit'); proc.kill(); fs.rmSync(dir, { recursive: true, force: true }); };
  const setProxy = (p) => fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ ...cfg, proxy: p }));
  return { port, base: `http://127.0.0.1:${port}`, pass, stop, setProxy };
}
/** 带着指定 Host 发请求（fetch 不让改 Host） */
function get(port, host, p, opts = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port, path: p, method: opts.method || 'GET', headers: { Host: host, ...opts.headers } }, (res) => {
      let body = '';
      res.on('data', (c) => (body += c));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body }));
    });
    req.on('error', reject);
    req.end(opts.body);
  });
}
const form = (o) => ({ method: 'POST', headers: { 'Content-Type': 'application/x-www-form-urlencoded' }, body: new URLSearchParams(o).toString() });

test('规则写法：不对的跳过，保留路径不许占', () => {
  const warns = [];
  const r = parseRules([
    { host: 'a.example.com', target: 'http://127.0.0.1:1' },
    { path: '/api', target: 'http://127.0.0.1:1' },
    { path: '/x', host: 'b.example.com', target: 'http://127.0.0.1:1' },
    { host: 'c.example.com', target: 'ftp://x' },
    { host: 'd.example.com', target: 'http://127.0.0.1:1', auth: 'everyone' },
    { path: '/app/', target: 'http://127.0.0.1:1', auth: 'none' },
  ], (w) => warns.push(w));
  assert.deepStrictEqual(r.map((x) => [x.host || x.path, x.auth]), [['/app', 'none'], ['a.example.com', 'admin']]);
  assert.strictEqual(warns.length, 4);
});

test('按域名：没登录给登录页，登录后整站转发，登录状态不给后面的服务；别的域名照旧是 SuperDesk', async () => {
  const up = await upstream(), s = await startServer([{ host: 't3.test', target: `http://127.0.0.1:${up.port}` }]);
  try {
    // 没配的域名不受影响
    assert.match((await get(s.port, 'other.test', '/.well-known/superdesk')).body, /rendezvous/);
    // 没登录：网页给登录页，接口给 401，WebSocket 不让连
    const p = await get(s.port, 't3.test', '/some/page?x=1', { headers: { Accept: 'text/html' } });
    assert.strictEqual(p.status, 401);
    assert.match(p.body, /name="to" value="\/some\/page\?x=1"/);
    assert.strictEqual((await get(s.port, 't3.test', '/api/x')).status, 401);
    await assert.rejects(new Promise((r, j) => { const w = new WebSocket(`ws://127.0.0.1:${s.port}/ws`, { headers: { Host: 't3.test' } }); w.on('open', r); w.on('error', j); }));
    // 密码错
    assert.strictEqual((await get(s.port, 't3.test', '/_superdesk/login', form({ username: 'admin', password: 'wrong-password', to: '/' }))).status, 401);
    // 登录：跳回原来的地址，带上 Cookie；跳转目标不能是站外
    const l = await get(s.port, 't3.test', '/_superdesk/login', form({ username: 'admin', password: s.pass, to: '//evil.test/' }));
    assert.deepStrictEqual([l.status, l.headers.location], [303, '/']);
    const ck = l.headers['set-cookie'][0].split(';')[0];
    assert.match(l.headers['set-cookie'][0], /HttpOnly; SameSite=Lax/);
    // 登录后转发：Host 换成后面那台的，我们的 Cookie 被摘掉，对方的 Set-Cookie 原样回来
    const r = await get(s.port, 't3.test', '/api/x?y=2', { method: 'POST', headers: { Cookie: `${ck}; mine=1`, 'Content-Type': 'text/plain' }, body: 'hello' });
    const j = JSON.parse(r.body);
    assert.deepStrictEqual([j.url, j.method, j.host, j.cookie, j.xfh, j.body], ['/api/x?y=2', 'POST', `127.0.0.1:${up.port}`, 'mine=1', 't3.test', 'hello']);
    assert.deepStrictEqual(r.headers['set-cookie'], ['a=1', 'b=2']);
    // WebSocket 也转（/ws 在这个域名下是对方的，不是 SuperDesk 的信令）
    const w = new WebSocket(`ws://127.0.0.1:${s.port}/ws?z=3`, { headers: { Host: 't3.test', Cookie: ck } });
    const msg = await new Promise((res, rej) => { w.on('open', () => w.send('hi')); w.on('message', (m) => res(String(m))); w.on('error', rej); });
    assert.strictEqual(msg, 'echo:hi:/ws?z=3');
    w.close();
    // 后面的服务没了：502
    up.close();
    assert.strictEqual((await get(s.port, 't3.test', '/', { headers: { Cookie: ck } })).status, 502);
  } finally { up.close(); s.stop(); }
});

test('按路径前缀：去掉前缀转发、跳转补回前缀、auth none 不拦；规则改了不用重启', async () => {
  const up = await upstream(), s = await startServer([{ path: '/app', target: `http://127.0.0.1:${up.port}`, auth: 'none' }]);
  try {
    assert.deepStrictEqual([(await fetch(`${s.base}/app`, { redirect: 'manual' })).headers.get('location')], ['/app/']);
    assert.strictEqual((await (await fetch(`${s.base}/app/a/b?c=1`)).json()).url, '/a/b?c=1');
    assert.strictEqual((await fetch(`${s.base}/app/redir`, { redirect: 'manual' })).headers.get('location'), '/app/landed');
    // /apple 不算 /app 的
    assert.notStrictEqual((await fetch(`${s.base}/apple`)).headers.get('content-type'), 'application/json');
    // 改成要登录：几秒内生效
    s.setProxy([{ path: '/app', target: `http://127.0.0.1:${up.port}` }]);
    let st = 0;
    for (let i = 0; i < 40 && st !== 401; i++) { await new Promise((r) => setTimeout(r, 250)); st = (await fetch(`${s.base}/app/a`)).status; }
    assert.strictEqual(st, 401);
  } finally { up.close(); s.stop(); }
});
