// 中继短期凭证（server/turncred.js）和提供商声明 /.well-known/superdesk、/api/turn-credential
const test = require('node:test');
const assert = require('node:assert');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn } = require('node:child_process');
const tc = require('../turncred');

test('凭证格式和 coturn use-auth-secret 一致', () => {
  const now = 1765000000000;
  const c = tc.issue('s3cret', 3600, 'sd', now);
  assert.strictEqual(c.username, '1765003600:sd');
  assert.strictEqual(c.credential, crypto.createHmac('sha1', 's3cret').update('1765003600:sd').digest('base64'));
  assert.strictEqual(tc.lookup('s3cret', c.username, null, now), c.credential);
  assert.strictEqual(tc.lookup('s3cret', '1765003600', null, now), tc.password('s3cret', '1765003600'));
});

test('过期、格式不对的用户名不给口令；已有分配在用的过期用户名照给', () => {
  const now = 1765000000000;
  assert.strictEqual(tc.lookup('k', '1764999999:sd', null, now), null);
  assert.strictEqual(tc.lookup('k', 'sd', null, now), null);
  assert.strictEqual(tc.lookup('k', '1765003600:a b', null, now), null);
  assert.ok(tc.lookup('k', '1764999999:sd', (n) => n === '1764999999:sd', now));
});

test('给 node-turn 用的表：按用户名现算，写入无效', () => {
  let secret = 'a';
  const t = tc.table(() => secret);
  const { username, credential } = tc.issue('a', 600);
  assert.strictEqual(t[username], credential);
  assert.ok(username in t);
  assert.strictEqual(t.sd, undefined);
  t.sd = 'x';
  assert.strictEqual(t.sd, undefined);
  secret = 'b';
  assert.notStrictEqual(t[username], credential);
});

// 起一个真服务器（内置中继关掉，另配一台外部中继）看两个接口
async function startServer() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-turncred-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({
    publicHost: 'sd.test',
    turn: { enabled: false, secret: 'shared-with-coturn', credTtl: 7200, extra: ['turn:relay.test:3478?transport=udp', 'stun:not-a-relay.test'] },
    telemetry: { enabled: false },
  }));
  const proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env: { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = '';
  const pw = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
    const on = (b) => {
      out += b;
      const m = /网页登录初始密码\s*:\s*(\S+)/.exec(out);
      if (m && /\[SuperDesk\]/.test(out)) {
        clearTimeout(timer);
        resolve(m[1]);
      }
    };
    proc.stdout.on('data', on);
    proc.stderr.on('data', on);
    proc.on('exit', (c) => reject(new Error('服务器退出 ' + c + '：' + out)));
  });
  const base = `http://127.0.0.1:${port}`;
  const stop = () => {
    proc.removeAllListeners('exit');
    proc.kill();
    fs.rmSync(dir, { recursive: true, force: true });
  };
  return { base, pw, stop };
}

test('/.well-known/superdesk 与 /api/turn-credential', async () => {
  const s = await startServer();
  try {
    const wk = await fetch(`${s.base}/.well-known/superdesk`);
    assert.strictEqual(wk.status, 200);
    assert.strictEqual(wk.headers.get('access-control-allow-origin'), '*');
    const j = await wk.json();
    assert.strictEqual(j.v, 1);
    assert.strictEqual(j.rendezvous.ws, `${s.base.replace('http', 'ws')}/ws`);
    assert.deepStrictEqual(j.stun, []);
    assert.deepStrictEqual(j.turn.urls, ['turn:relay.test:3478?transport=udp']);
    assert.strictEqual(j.turn.credentials, `${s.base}/api/turn-credential`);

    assert.strictEqual((await fetch(`${s.base}/api/turn-credential`)).status, 401);
    const login = await (await fetch(`${s.base}/api/login`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username: 'admin', password: s.pw }) })).json();
    assert.ok(login.token, JSON.stringify(login));
    const r = await fetch(`${s.base}/api/turn-credential`, { headers: { Authorization: `Bearer ${login.token}` } });
    assert.strictEqual(r.status, 200);
    const c = await r.json();
    assert.deepStrictEqual(c.uris, ['turn:relay.test:3478?transport=udp']);
    assert.strictEqual(c.ttl, 7200);
    // coturn 配同一个 static-auth-secret 就能验过
    assert.strictEqual(c.password, crypto.createHmac('sha1', 'shared-with-coturn').update(c.username).digest('base64'));
    const exp = Number(c.username.split(':')[0]) - Date.now() / 1000;
    assert.ok(exp > 7100 && exp <= 7200, String(exp));
  } finally {
    s.stop();
  }
});
