#!/usr/bin/env node
'use strict';
// 假被控端：联调和冒烟测试用（不是测试用例，node --test 不会跑它）。
// 连上服务器的 /ws，按被控端的协议注册，发一批诊断上报（boot + 事件 + 可选的事故），
// 服务器来拉日志（logs）时分两块回 logs-data；收到的每条消息打成一行 JSON 到标准输出。
//
// 用法：
//   node server/test/fake-host.js --server http://127.0.0.1:18765 --key <接入密钥> [--id 123456789] [--secret …]
//        [--old]（装成不认识新消息的旧版本：不报 caps）  [--incident]（多发一次事故）  [--exit-after 毫秒]
// 接入密钥：SUPERDESK_DATA_DIR=<数据目录> node server/index.js --show-host-key
const WebSocket = require('ws');

const arg = (name, dflt) => {
  const i = process.argv.indexOf('--' + name);
  return i === -1 ? dflt : process.argv[i + 1];
};
const has = (name) => process.argv.includes('--' + name);
const server = arg('server', 'http://127.0.0.1:8765');
const id = arg('id', '123456789');
const secret = arg('secret', 'fake-host-secret-0123456789abcdef');
const key = arg('key', process.env.SUPERDESK_HOST_KEY || '');
const old = has('old');
const exitAfter = Number(arg('exit-after', 0));
const say = (o) => process.stdout.write(JSON.stringify(o) + '\n');
if (!key) {
  process.stderr.write('要给接入密钥：--key <密钥>（SUPERDESK_DATA_DIR=<数据目录> node server/index.js --show-host-key）\n');
  process.exit(2);
}

// 内存里的“最近日志”：拉日志时从这里取
const ring = [];
for (let i = 0; i < 40; i++) ring.push({ t: Date.now() - (40 - i) * 1000, lvl: i % 10 === 9 ? 'warn' : i % 4 ? 'debug' : 'info', tgt: 'superdesk::fake', m: `第 ${i} 行日志 ${i === 20 ? 'GET /tunnel?rid=1&secret=TOPSECRET' : ''}`.trim() });
const LV = { debug: 0, info: 1, warn: 2, error: 3 };

// 设备身份证明（开放协议）：每次启动现生成一把 Ed25519 密钥，--idseed 给定时由它派生（同一设备码保持同一把）
function ident(devId) {
  const crypto = require('crypto');
  const seedArg = arg('idseed', '');
  const seed = seedArg ? crypto.createHash('sha256').update(seedArg).digest() : crypto.randomBytes(32);
  const priv = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), seed]), format: 'der', type: 'pkcs8' });
  const pub = crypto.createPublicKey(priv).export({ format: 'der', type: 'spki' }).subarray(12).toString('base64url');
  const ts = Math.floor(Date.now() / 1000);
  return { v: 1, pub, ts, sig: crypto.sign(null, Buffer.from(`sd1-register\n${devId}\n${ts}`), priv).toString('base64url') };
}
const ws = new WebSocket(server.replace(/^http/, 'ws').replace(/\/$/, '') + '/ws');
const send = (o) => ws.send(JSON.stringify(o));
ws.on('open', () => {
  send({
    ident: old ? undefined : ident(id),
    type: 'host', key, id, secret, name: arg('name', '假被控端'), platform: 'mac', version: old ? '0.12.40' : '0.12.48', lans: ['192.168.1.50'],
    ...(old ? {} : { os: 'macOS 15.2 (24C101)', arch: 'aarch64', caps: ['tele1'] }),
  });
});
ws.on('message', (raw) => {
  let m;
  try {
    m = JSON.parse(raw);
  } catch {
    return;
  }
  // ice 之类的内容长、和这里无关：只报类型
  say(m.type === 'ok' ? { type: 'ok', latest: m.latest, tele: m.tele } : m.type === 'ice' || m.type === 'devices' ? { type: m.type } : m);
  if (m.type === 'ok' && !old) {
    send({
      type: 'tele',
      boot: { version: '0.12.48', os: 'macOS 15.2 (24C101)', arch: 'aarch64', features: ['ui'], displays: [{ w: 3024, h: 1964, scale: 2, virtual: false }], perms: { screen: true, input: true }, lastExit: 'clean' },
      events: [
        { t: Date.now() - 50, lvl: 'warn', ev: 'log', d: { tgt: 'superdesk::fake', m: '这是一条告警日志' } },
        { t: Date.now() - 10, lvl: 'info', ev: 'host.ready', d: { enc: 'videotoolbox' } },
      ],
    });
    if (has('incident')) {
      send({
        type: 'tele',
        events: [
          { t: Date.now() - 5, lvl: 'debug', ev: 'log', d: { tgt: 'superdesk::fake', m: '出事前的调试日志' } },
          { t: Date.now(), lvl: 'error', ev: 'log', d: { tgt: 'superdesk::capture', m: 'capture failed: display 3 gone (code -3801)' } },
        ],
        incident: { id: 'i-fake' + Date.now().toString(36), trigger: 'error' },
      });
    }
    // 旧的 diag 消息新版本也还会发
    send({ type: 'diag', sid: 'bridge', ev: 'stat', d: { peers: 0 } });
  } else if (m.type === 'logs') {
    const lines = ring.filter((l) => LV[l.lvl] >= (LV[m.level] || 0)).slice(-(m.n || 500));
    const half = Math.ceil(lines.length / 2);
    send({ type: 'logs-data', rid: m.rid, seq: 0, last: false, lines: lines.slice(0, half) });
    setTimeout(() => send({ type: 'logs-data', rid: m.rid, seq: 1, last: true, lines: lines.slice(half) }), 50);
  } else if (m.type === 'denied') {
    process.exit(3);
  }
});
ws.on('close', (code) => {
  say({ type: '_closed', code });
  process.exit(0);
});
ws.on('error', (e) => {
  process.stderr.write('连接出错：' + e.message + '\n');
  process.exit(1);
});
if (exitAfter > 0) setTimeout(() => ws.close(), exitAfter);
