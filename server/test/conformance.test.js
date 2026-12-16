// 样板服务端要通过服务方一致性测试（docs/spec.md 附录 A，conformance/provider.js）
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn } = require('node:child_process');
const { run } = require('../../conformance/provider');
const deviceSuite = require('../../conformance/device');
const { Device, site } = require('../../sdk/js');

async function startServer(open) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-conf-'));
  const port = 20000 + Math.floor(Math.random() * 20000);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ telemetry: { enabled: false }, turn: { enabled: false, extraStun: ['stun.example.org:3478'], extra: ['turn:relay.example.org:3478?transport=udp'] }, ...(open ? { open } : {}) }));
  const proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env: { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = '';
  const pw = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
    const on = (b) => {
      out += b;
      const m = /网页登录初始密码\s*:\s*(\S+)/.exec(out);
      if (m && /\[SuperDesk\]/.test(out)) { clearTimeout(timer); resolve(m[1]); }
    };
    proc.stdout.on('data', on);
    proc.stderr.on('data', on);
    proc.on('exit', (c) => reject(new Error('服务器退出 ' + c + '：' + out)));
  });
  const d = JSON.parse(fs.readFileSync(path.join(dir, 'data.json'), 'utf8'));
  const stop = () => { proc.removeAllListeners('exit'); proc.kill(); fs.rmSync(dir, { recursive: true, force: true }); };
  return { base: `http://127.0.0.1:${port}`, pw, hostKey: d.hostKey, turnSecret: d.turnSecret, stop };
}
const brief = (rs) => rs.filter((r) => r.status !== 'pass').map((r) => `${r.id} ${r.status}：${r.detail}`);

test('有账号、不开放免登录：除免登录的两条跳过，其余全过', async () => {
  const s = await startServer();
  try {
    const rs = await run({ site: s.base, hostKey: s.hostKey, username: 'admin', password: s.pw, turnSecret: s.turnSecret });
    assert.deepStrictEqual(rs.filter((r) => r.status === 'fail').map((r) => `${r.id}：${r.detail}`), []);
    assert.deepStrictEqual(rs.filter((r) => r.status === 'skip').map((r) => r.id), ['P-11']);
    assert.strictEqual(rs.find((r) => r.id === 'P-18').status, 'pass');
    assert.ok(rs.length >= 16, '条数不对：' + rs.map((r) => r.id).join(' '));
  } finally { s.stop(); }
});

test('开放免登录、公布接入密钥、不给账号：除要账号的 P-17、P-18 跳过，其余全过', async () => {
  const s = await startServer({ guest: true, publishKey: true });
  try {
    const rs = await run({ site: s.base, turnSecret: s.turnSecret });
    // P-17：没登录账号的设备不组网，没有账号令牌就没法让两台测试设备互通
    assert.deepStrictEqual(brief(rs.filter((r) => r.id !== 'P-18' && r.id !== 'P-17')), []);
    assert.strictEqual(rs.find((r) => r.id === 'P-18').status, 'skip');
    assert.strictEqual(rs.find((r) => r.id === 'P-17').status, 'skip');
  } finally { s.stop(); }
});

test('SDK 写的设备通过设备一致性测试（含锁定）；经免登录入口和账号各跑一遍', async () => {
  const s = await startServer({ guest: true });
  const devs = [];
  try {
    const decl = await site.declaration(s.base);
    const dev = async (code) => { const d = await new Device({ ws: decl.ws, hostKey: s.hostKey, code, name: '测试设备' }).start();
      // 没有画面：来了会话就发一份带指纹的假 offer，签名和放行判定都在 SDK 里
      d.on('session', (x) => x.offer({ type: 'offer', sdp: `v=0\r\na=fingerprint:sha-256 ${x.sid}\r\n` }));
      devs.push(d);
      return d;
    };
    const a = await dev('424242');
    const anon = await deviceSuite.run({ ws: decl.ws, device: a.id, pass: '424242' });
    assert.deepStrictEqual(brief(anon).filter((x) => !/ skip：/.test(x)), []);
    assert.deepStrictEqual(anon.filter((r) => r.status === 'pass').map((r) => r.id), ['D-2', 'D-1', 'D-3', 'D-4', 'D-5', 'D-10']);
    // 当面同意（D-10）：有人值守的设备，接受和拒绝各走一轮（经账号，免登录入口默认不让请求）
    let answer = true;
    const m = await new Device({ ws: decl.ws, hostKey: s.hostKey, code: '246810', name: '有人的设备', onAsk: () => Promise.resolve(answer) }).start();
    m.on('session', (x) => x.offer({ type: 'offer', sdp: `v=0\r\na=fingerprint:sha-256 ${x.sid}\r\n` }));
    devs.push(m);
    const tk = (await site.login(decl.base, 'admin', s.pw)).token;
    assert.deepStrictEqual(brief(await deviceSuite.run({ ws: decl.ws, token: tk, device: m.id, pass: '246810', only: ['D-2', 'D-10'], ask: 'accept' })), []);
    answer = false;
    assert.deepStrictEqual(brief(await deviceSuite.run({ ws: decl.ws, token: tk, device: m.id, pass: '246810', only: ['D-2', 'D-10'], ask: 'deny' })), []);
    // 账号登录 + 锁定：换一台设备，免得撞上服务方对同一台设备每分钟的核对上限
    const b = await dev('135790');
    const { token } = await site.login(decl.base, 'admin', s.pw);
    const lock = await deviceSuite.run({ ws: decl.ws, token, device: b.id, pass: '135790', lockout: true, lockoutWait: 0, only: ['D-2', 'D-6'] });
    assert.deepStrictEqual(brief(lock), []);
    assert.notStrictEqual(b.gate.code, '135790', '锁定后验证码要换');
  } finally { devs.forEach((d) => d.close()); s.stop(); }
});
