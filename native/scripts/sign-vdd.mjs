// 生成虚拟屏驱动（MttVDD）的分发清单 manifest.json：给目录里每个驱动文件算 SHA-256，
// 用和升级包同一把 Ed25519 私钥签 `superdesk-vdd|版本|文件名:哈希;文件名:哈希...`（被控端 vdisplay/win.rs 校验）。
// 用法：node sign-vdd.mjs <驱动目录> <版本>      驱动目录里放官方签名包解压出的 MttVDD.inf / .dll / .cat / vdd_settings.xml
// 产物：驱动目录/manifest.json；整个目录传到服务器的 releases/vdd/ 下即可
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const [dir, version] = process.argv.slice(2);
if (!dir || !version) { console.error('用法：node sign-vdd.mjs <驱动目录> <版本>'); process.exit(1); }
const key = crypto.createPrivateKey(fs.readFileSync(path.join(os.homedir(), '.config/superdesk-dev/update-key.pem')));
const files = fs.readdirSync(dir).filter((f) => f !== 'manifest.json' && !f.startsWith('.')).sort()
  .map((name) => ({ name, sha256: crypto.createHash('sha256').update(fs.readFileSync(path.join(dir, name))).digest('hex') }));
if (!files.some((f) => f.name.toLowerCase().endsWith('.inf'))) { console.error('目录里没有 .inf 文件'); process.exit(1); }
const msg = `superdesk-vdd|${version}|${files.map((f) => `${f.name}:${f.sha256}`).join(';')}`;
const sig = crypto.sign(null, Buffer.from(msg), key).toString('base64');
fs.writeFileSync(path.join(dir, 'manifest.json'), JSON.stringify({ version, date: new Date().toISOString().slice(0, 10), files, sig }, null, 2));
console.log(`manifest.json：MttVDD ${version}，${files.length} 个文件`);
