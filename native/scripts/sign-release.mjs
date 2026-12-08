// 生成升级清单 latest.json：给每个平台的升级包算 SHA-256，并用 Ed25519 私钥签名。
// 用法：node sign-release.mjs <发布目录> <版本号>
//       node sign-release.mjs --init   （第一次：生成签名密钥）
// 私钥只放在打包的这台机器上（~/.config/superdesk-dev/update-key.pem），丢了就没法再给已装的客户端推升级。
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const dir = path.join(os.homedir(), '.config/superdesk-dev');
const keyFile = path.join(dir, 'update-key.pem');
const pubFile = path.join(dir, 'update-pub.b64');

if (process.argv[2] === '--init') {
  if (fs.existsSync(keyFile)) { console.log('签名密钥已存在：' + keyFile); process.exit(0); }
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(keyFile, privateKey.export({ type: 'pkcs8', format: 'pem' }), { mode: 0o600 });
  // SPKI 编码的最后 32 字节就是原始公钥
  fs.writeFileSync(pubFile, publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64'));
  console.log('已生成签名密钥：' + keyFile);
  process.exit(0);
}

const [out, version] = process.argv.slice(2);
if (!out || !version) { console.error('用法：node sign-release.mjs <发布目录> <版本号>'); process.exit(1); }
const key = crypto.createPrivateKey(fs.readFileSync(keyFile));

// 平台 → { install: 给人下载安装的文件, update: 被控端自动升级用的文件 }
const targets = {
  'macos-aarch64': { label: 'macOS（Apple 芯片）', install: `SuperDesk-${version}-mac-arm64.dmg`, update: `SuperDesk-${version}-mac-arm64.zip` },
  'windows-x86_64': { label: 'Windows（64 位）', install: `SuperDesk-${version}-win-x64.exe`, update: `SuperDesk-${version}-win-x64.exe` },
  // Windows 7 兼容版（不带界面，只能被控）。没编这两个包时自动跳过
  'windows7-x86_64': { label: 'Windows 7 / 8（64 位，兼容版）', install: `SuperDesk-${version}-win7-x64.exe`, update: `SuperDesk-${version}-win7-x64.exe` },
  'windows7-x86': { label: 'Windows 7 / 8（32 位，兼容版）', install: `SuperDesk-${version}-win7-x86.exe`, update: `SuperDesk-${version}-win7-x86.exe` },
  // Linux 服务器版（不带界面；目前不自动升级，这里的校验值给 web/install.sh 用）
  'linux-x86_64': { label: 'Linux 服务器版（x64）', install: `SuperDesk-${version}-linux-x64`, update: `SuperDesk-${version}-linux-x64` },
  'linux-aarch64': { label: 'Linux 服务器版（arm64）', install: `SuperDesk-${version}-linux-arm64`, update: `SuperDesk-${version}-linux-arm64` },
};
const files = {};
for (const [platform, t] of Object.entries(targets)) {
  const upd = path.join(out, t.update);
  if (!fs.existsSync(upd) || !fs.existsSync(path.join(out, t.install))) { console.warn('跳过（文件不全）：' + platform); continue; }
  const sha256 = crypto.createHash('sha256').update(fs.readFileSync(upd)).digest('hex');
  const sig = crypto.sign(null, Buffer.from(`superdesk-update|${version}|${platform}|${sha256}`), key).toString('base64');
  files[platform] = { ...t, size: fs.statSync(path.join(out, t.install)).size, sha256, sig };
}
fs.writeFileSync(path.join(out, 'latest.json'), JSON.stringify({ version, date: new Date().toISOString().slice(0, 10), files }, null, 2));
console.log(`latest.json：版本 ${version}，平台 ${Object.keys(files).join('、')}`);
