#!/usr/bin/env node
// 对着一个站点地址跑服务方一致性测试（docs/spec.md 附录 A）。
//
//   node conformance/run.js --site https://desk.example.com [--host-key <接入密钥>]
//        [--token <令牌> | --user <账号> --pass <密码>] [--turn-secret <中继共享密钥>] [--json]
//
// 测一台设备（“设备”一栏）：经这家站点去连它，要给它现在的验证码或固定密码
//   node conformance/run.js --site … [--token … | --user … --pass …] --device <设备码> --device-pass <验证码>
//        [--slow]（等 61 秒验票过期）  [--lockout]（故意输错 5 次，会把设备锁 10 分钟）
//        [--ask accept|deny]（D-10 走完整的一轮当面同意：设备会弹出询问，要有人在设备前照着点）
//        [--only D-1,D-2]（只跑这几条）  [--session-opts '{"noVideo":true,"term":true}']（没有画面的设备要带）
//
// 账号用一个普通的测试账号就行，不要用管理员。密码也可以放在环境变量 SD_CONF_PASS 里。
// 退出码：有不通过的为 1，否则 0。
const { run } = require('./provider');

const args = process.argv.slice(2);
const opt = (name) => { const i = args.indexOf('--' + name); return i >= 0 ? args[i + 1] : undefined; };
const site = opt('site');
if (!site || !/^https?:\/\//.test(site)) {
  console.error('用法：node conformance/run.js --site http(s)://主机[:端口] [--host-key K] [--token T | --user U --pass P] [--turn-secret S] [--json]');
  process.exit(2);
}
const json = args.includes('--json');
const MARK = { pass: '通过', fail: '不通过', skip: '跳过' };

const device = opt('device');
const job = device ? runDevice() : run({
  site,
  ws: opt('ws'),
  hostKey: opt('host-key'),
  token: opt('token'),
  username: opt('user'),
  password: opt('pass') || process.env.SD_CONF_PASS,
  turnSecret: opt('turn-secret'),
});
async function runDevice() {
  const { site: S } = require('../sdk/js');
  const decl = await S.declaration(site);
  let token = opt('token');
  if (!token && opt('user')) token = (await S.login(decl.base, opt('user'), opt('pass') || process.env.SD_CONF_PASS)).token;
  if (!token && !decl.guest) throw new Error('这家没开放免登录入口，要给 --token 或 --user/--pass');
  return require('./device').run({ ws: opt('ws') || decl.ws, token, device, pass: opt('device-pass') || process.env.SD_CONF_DEVICE_PASS || '', only: opt('only') ? opt('only').split(',') : undefined, opts: opt('session-opts') ? JSON.parse(opt('session-opts')) : undefined, slow: args.includes('--slow'), lockout: args.includes('--lockout'),
    ask: ['accept', 'deny'].includes(opt('ask')) ? opt('ask') : undefined,
    onAsk: (w) => console.error(`设备上弹出了连接请求（核对码 ${w.code}）：请在 ${w.wait} 秒内点“${w.expect === 'deny' ? '拒绝' : '接受'}”`) });
}
job.then((rs) => {
  if (json) console.log(JSON.stringify(rs, null, 2));
  else {
    for (const r of rs) console.log(`${r.id.padEnd(5)} ${MARK[r.status].padEnd(4, '　')} ${r.title}（规范 ${r.ref}）${r.detail ? '\n        ' + r.detail : ''}`);
    const n = (s) => rs.filter((r) => r.status === s).length;
    console.log(`\n${device ? '设备 ' + device + ' @ ' : ''}${site}：通过 ${n('pass')}，不通过 ${n('fail')}，跳过 ${n('skip')}`);
  }
  process.exit(rs.some((r) => r.status === 'fail') ? 1 : 0);
}, (e) => { console.error('跑不起来：' + e.message); process.exit(2); });
