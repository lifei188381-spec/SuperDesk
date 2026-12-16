#!/usr/bin/env node
'use strict';
// 假被控端：联调和冒烟测试用（不是测试用例，node --test 不会跑它）。用协议 SDK（sdk/js）写的，
// 协议规定的部分（注册、身份证明、密码核对、通行票、offer 签名、answer 判定）都在 SDK 里，
// 这里只剩样板服务端自己的扩展：诊断上报（tele）、拉日志（logs）。
// 没有画面：来了会话就发一份带签名的假 offer，按规范判定对方的 answer，结果打到标准输出。
// 收到的每条消息打成一行 JSON。
//
// 用法：
//   node server/test/fake-host.js --server http://127.0.0.1:18765 [--key <接入密钥>] [--id 123456789] [--secret …]
//        [--code 424242]（验证码，不给随机）  [--pass <固定密码>]  [--acct-only]（仅同账号）
//        [--old]（装成不认识新消息的旧版本：不报 caps）  [--incident]（多发一次事故）  [--exit-after 毫秒]
//        [--reach open|easy|hard|unknown] [--v6]（自报网络可达性，设备列表里显示“直连 / 中继”）
//        [--ask allow|deny|stdin|hang]（当面同意，规范 3.5：有人“请求连接”时自动接受 / 自动拒绝 / 在终端里按 y、n 回答 /
//          一直不理到超时；不给就是没人值守的设备，不报 ask1）  [--ask-delay 毫秒]（allow / deny 过多久再回答，默认 300）
// 接入密钥：SUPERDESK_DATA_DIR=<数据目录> node server/index.js --show-host-key
const crypto = require('node:crypto');
const { Device, identity, access } = require('../../sdk/js');

const arg = (name, dflt) => {
  const i = process.argv.indexOf('--' + name);
  return i === -1 ? dflt : process.argv[i + 1];
};
const has = (name) => process.argv.includes('--' + name);
const server = arg('server', 'http://127.0.0.1:8765');
const key = arg('key', process.env.SUPERDESK_HOST_KEY || '');
const old = has('old');
const exitAfter = Number(arg('exit-after', 0));
const say = (o) => process.stdout.write(JSON.stringify(o) + '\n');
// 接入密钥可以不给：服务器默认不要（config.open.host）

// 内存里的“最近日志”：拉日志时从这里取
const ring = [];
for (let i = 0; i < 40; i++) ring.push({ t: Date.now() - (40 - i) * 1000, lvl: i % 10 === 9 ? 'warn' : i % 4 ? 'debug' : 'info', tgt: 'superdesk::fake', m: `第 ${i} 行日志 ${i === 20 ? 'GET /tunnel?rid=1&secret=TOPSECRET' : ''}`.trim() });
const LV = { debug: 0, info: 1, warn: 2, error: 3 };

// 身份密钥：每次启动现生成，--idseed 给定时由它派生（同一设备码保持同一把）
const seed = arg('idseed', '');
const pass = arg('pass', ''), salt = crypto.randomBytes(8).toString('hex');
// 当面同意：打出一行 `_ask`（谁、核对码），按 --ask 的办法回答
const askMode = arg('ask', ''), askDelay = Number(arg('ask-delay', 300));
const askWaiting = new Map(); // sid -> 回答用的函数（stdin 模式）
const onAsk = (q) => new Promise((done) => {
  say({ type: '_ask', sid: q.sid, who: q.who, code: q.code, wait: q.wait });
  if (askMode === 'allow' || askMode === 'deny') return setTimeout(() => { say({ type: '_ask-answer', sid: q.sid, ok: askMode === 'allow' }); done(askMode === 'allow'); }, askDelay);
  if (askMode === 'stdin') { askWaiting.set(q.sid, done); process.stderr.write(`\n有人请求连接：${q.who}，核对码 ${q.code}。接受按 y 回车，拒绝按 n 回车（${q.wait} 秒内）\n`); }
  // hang：不回答，等 Gate 自己超时
});
if (askMode === 'stdin') {
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', (t) => {
    const ok = /^\s*y/i.test(t), first = askWaiting.entries().next().value;
    if (!first) return;
    askWaiting.delete(first[0]);
    say({ type: '_ask-answer', sid: first[0], ok });
    first[1](ok);
  });
}
const dev = new Device({
  ws: server.replace(/^http/, 'ws').replace(/\/$/, '') + '/ws',
  hostKey: key,
  id: arg('id', '123456789'),
  secret: arg('secret', 'fake-host-secret-0123456789abcdef'),
  key: identity.key(seed ? crypto.createHash('sha256').update(seed).digest() : undefined),
  name: arg('name', '假被控端'), platform: 'mac', version: old ? '0.12.40' : '0.12.95',
  code: arg('code', access.newCode()),
  fixed: pass ? { salt, hash: access.hashPass(salt, pass) } : undefined,
  acctOnly: has('acct-only'),
  ...(askMode && !old ? { onAsk, onAskEnd: (sid, why) => { askWaiting.delete(sid); say({ type: '_ask-end', sid, why }); } } : {}),
  // --reach open|easy|hard|unknown [--v6]：自报网络可达性（规范 5.4）
  ...(arg('reach', '') ? { reach: { nat: arg('reach', ''), v6: has('v6') } } : {}),
  ...(old ? { rawCaps: [], ident: false } : { caps: ['tele1'] }),
  extra: { lans: ['192.168.1.50'], ...(old ? {} : { os: 'macOS 15.2 (24C101)', arch: 'aarch64' }) },
});

// 一份带 DTLS 指纹的假 SDP：够签名和验签用，建不了真的连接。ICE 口令、SCTP 端口也写上：浏览器才肯收下它并回 answer，
// 在浏览器里联调时就能看到“answer 带着签名回来、通行票被兑掉”（_accepted）这一步
const fakeSdp = () => `v=0\r\no=- ${Date.now()} 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\na=fingerprint:sha-256 ${[...crypto.randomBytes(32)].map((b) => b.toString(16).padStart(2, '0').toUpperCase()).join(':')}\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=ice-ufrag:${crypto.randomBytes(3).toString('hex')}\r\na=ice-pwd:${crypto.randomBytes(12).toString('hex')}\r\na=setup:actpass\r\na=mid:0\r\na=sctp-port:5000\r\na=max-message-size:262144\r\n`;

dev.on('id', (id) => say({ type: '_id', id }));
dev.on('code', (code) => say({ type: '_code', code }));
dev.on('session', (s) => {
  say({ type: 'session', sid: s.sid, from: s.info.from, guest: s.info.guest, opts: s.info.opts });
  s.offer({ type: 'offer', sdp: fakeSdp() });
  s.on('accepted', (_sdp, ctl) => say({ type: '_accepted', sid: s.sid, ctl: identity.fingerprint(ctl) }));
  s.on('end', () => say({ type: '_ended', sid: s.sid, accepted: !!s.controller }));
});
dev.on('message', (m) => {
  say(m.type === 'devices' ? { type: m.type } : m);
  if (m.type === 'logs') {
    const lines = ring.filter((l) => LV[l.lvl] >= (LV[m.level] || 0)).slice(-(m.n || 500));
    const half = Math.ceil(lines.length / 2);
    dev.send({ type: 'logs-data', rid: m.rid, seq: 0, last: false, lines: lines.slice(0, half) });
    setTimeout(() => dev.send({ type: 'logs-data', rid: m.rid, seq: 1, last: true, lines: lines.slice(half) }), 50);
  }
});
dev.on('ice', () => say({ type: 'ice' }));
dev.on('close', (code) => {
  say({ type: '_closed', code });
  process.exit(0);
});

dev.start().then(() => {
  // ice 之类的内容长、和这里无关：只报要紧的
  say({ type: 'ok', id: dev.id, code: dev.gate.code, fp: identity.fingerprint(dev.key.pub), latest: dev.okMsg.latest, tele: dev.okMsg.tele });
  if (old) return;
  dev.send({
    type: 'tele',
    boot: { version: '0.12.95', os: 'macOS 15.2 (24C101)', arch: 'aarch64', features: ['ui'], displays: [{ w: 3024, h: 1964, scale: 2, virtual: false }], perms: { screen: true, input: true }, lastExit: 'clean' },
    events: [
      { t: Date.now() - 50, lvl: 'warn', ev: 'log', d: { tgt: 'superdesk::fake', m: '这是一条告警日志' } },
      { t: Date.now() - 10, lvl: 'info', ev: 'host.ready', d: { enc: 'videotoolbox' } },
    ],
  });
  if (has('incident')) {
    dev.send({
      type: 'tele',
      events: [
        { t: Date.now() - 5, lvl: 'debug', ev: 'log', d: { tgt: 'superdesk::fake', m: '出事前的调试日志' } },
        { t: Date.now(), lvl: 'error', ev: 'log', d: { tgt: 'superdesk::capture', m: 'capture failed: display 3 gone (code -3801)' } },
      ],
      incident: { id: 'i-fake' + Date.now().toString(36), trigger: 'error' },
    });
  }
  // 旧的 diag 消息新版本也还会发
  dev.send({ type: 'diag', sid: 'bridge', ev: 'stat', d: { peers: 0 } });
  if (exitAfter > 0) setTimeout(() => dev.close(), exitAfter);
}, (e) => {
  if (e.denied) { say({ type: 'denied', reason: e.reason, message: e.message }); process.exit(3); }
  process.stderr.write('连接出错：' + e.message + '\n');
  process.exit(1);
});
