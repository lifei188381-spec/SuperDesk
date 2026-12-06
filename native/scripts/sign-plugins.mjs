// 生成插件清单 plugins.json：给每个插件每个平台的文件算 SHA-256，并用和升级包同一把 Ed25519 私钥签名。
// 用法：node sign-plugins.mjs <发布目录>
// 发布目录里的插件文件按 plugin-<id>-<版本>-<mac-arm64|win-x64>[.exe] 命名。
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const out = process.argv[2];
if (!out) { console.error('用法：node sign-plugins.mjs <发布目录>'); process.exit(1); }
const key = crypto.createPrivateKey(fs.readFileSync(path.join(os.homedir(), '.config/superdesk-dev/update-key.pem')));
// 每个插件的说明；apps 是它能接手的隧道应用类型
const INFO = {
  rdp: { name: '远程桌面（RDP）', desc: '在 SuperDesk 窗口里连接并操作 Windows 远程桌面，不依赖系统里是否装了远程桌面程序', apps: ['rdp'] },
};
const PLAT = { 'mac-arm64': 'macos-aarch64', 'win-x64': 'windows-x86_64' };
const plugins = {};
for (const f of fs.readdirSync(out)) {
  const m = /^plugin-([a-z0-9-]+?)-(\d+\.\d+\.\d+)-(mac-arm64|win-x64)(\.exe)?$/.exec(f);
  if (!m) continue;
  const [, id, version, plat] = m;
  if (!INFO[id]) { console.warn('跳过未登记的插件：' + f); continue; }
  const p = (plugins[id] ||= { id, ...INFO[id], version, files: {} });
  if (p.version !== version) { console.warn(`跳过版本不一致的文件：${f}（清单用 ${p.version}）`); continue; }
  const buf = fs.readFileSync(path.join(out, f));
  const sha256 = crypto.createHash('sha256').update(buf).digest('hex');
  const platform = PLAT[plat];
  const sig = crypto.sign(null, Buffer.from(`superdesk-plugin|${id}|${version}|${platform}|${sha256}`), key).toString('base64');
  p.files[platform] = { file: f, size: buf.length, sha256, sig };
}
fs.writeFileSync(path.join(out, 'plugins.json'), JSON.stringify({ date: new Date().toISOString().slice(0, 10), plugins: Object.values(plugins) }, null, 2));
console.log('plugins.json：' + Object.values(plugins).map((p) => `${p.id} ${p.version}（${Object.keys(p.files).join('、')}）`).join('；'));
