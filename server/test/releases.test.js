// 通用安装包：下载时文件名里带这台服务器的地址，升级清单里给人下载的安装包名同步改写
const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawn } = require('child_process');

test('/releases/：清单里的 exe 安装包名带上服务器地址，带地址的名字下到的是同一个文件', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-rel-'));
  const rel = path.join(dir, 'releases');
  fs.mkdirSync(rel);
  const port = 20000 + Math.floor(Math.random() * 20000);
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ telemetry: { enabled: false }, turn: { enabled: false } }));
  fs.writeFileSync(path.join(rel, 'SuperDesk-9.9.9-win-x64.exe'), 'MZ-fake');
  fs.writeFileSync(path.join(rel, 'latest.json'), JSON.stringify({ version: '9.9.9', files: {
    'windows-x86_64': { install: 'SuperDesk-9.9.9-win-x64.exe', update: 'SuperDesk-9.9.9-win-x64.exe', sha256: 'ab', sig: 'cd' },
    'macos-aarch64': { install: 'SuperDesk-9.9.9-mac-arm64.dmg', update: 'SuperDesk-9.9.9-mac-arm64.zip', sha256: 'ab', sig: 'cd' },
  } }));
  const proc = spawn(process.execPath, [path.join(__dirname, '../index.js')], { env: { ...process.env, SUPERDESK_DATA_DIR: dir, SUPERDESK_RELEASES_DIR: rel, SUPERDESK_PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  try {
    let out = '';
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('服务器没起来：' + out)), 15000);
      const on = (b) => { out += b; if (/\[SuperDesk\]/.test(out)) { clearTimeout(timer); resolve(); } };
      proc.stdout.on('data', on);
      proc.stderr.on('data', on);
    });
    const base = `http://127.0.0.1:${port}`;
    const j = await (await fetch(base + '/releases/latest.json')).json();
    const w = j.files['windows-x86_64'];
    assert.strictEqual(w.install, `SuperDesk-9.9.9-win-x64-at-127.0.0.1-${port}.exe`);
    assert.match(w.install, /^SuperDesk-[0-9A-Za-z.\-]+\.exe$/, 'install.ps1 认的文件名写法');
    assert.deepStrictEqual([w.update, w.sha256, w.sig], ['SuperDesk-9.9.9-win-x64.exe', 'ab', 'cd'], '自动升级用的字段不动');
    assert.strictEqual(j.files['macos-aarch64'].install, 'SuperDesk-9.9.9-mac-arm64.dmg');
    for (const name of [w.install, 'SuperDesk-9.9.9-win-x64.exe', 'SuperDesk-9.9.9-win-x64-at-desk.example.com-443-tls.exe']) {
      const r = await fetch(base + '/releases/' + name);
      assert.strictEqual(r.status, 200, name);
      assert.strictEqual(await r.text(), 'MZ-fake');
      assert.ok(String(r.headers.get('content-disposition')).includes(name), '下载下来的文件名就是请求的名字');
    }
    assert.strictEqual((await fetch(base + '/releases/SuperDesk-0.0.1-win-x64-at-a-1.exe')).status, 404);
  } finally { proc.kill(); fs.rmSync(dir, { recursive: true, force: true }); }
});
