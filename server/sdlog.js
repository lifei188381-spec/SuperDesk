#!/usr/bin/env node
'use strict';
// sdlog：查飞行记录仪（三端自动上报的诊断数据）的命令行。纯 Node，无依赖。
// 两种用法：
//   本地：直接读数据目录（默认 server/telemetry；NAS 上：docker exec superdesk node server/sdlog.js …）
//   远程：--server https://主机:8765 --token <管理员令牌>，走 /api/telemetry/* 接口
// 输出默认是一行一条的紧凑文本（给人和 AI 读），--json 输出原始 JSON。

const fs = require('fs');
const path = require('path');

const HELP = `sdlog — 查 SuperDesk 的诊断记录（飞行记录仪）

用法：
  node server/sdlog.js [选项] <子命令> [参数]

子命令：
  overview                 总览：各端事件量、错误数、事故数、会话成功率、未解决的问题数
  issues                   问题列表（同类错误 / 事故归并后的），默认只列未解决的
  issue <key>              一个问题的详情：出现在哪些版本和环境、名下的事故、最近一次事故的完整事件序列
  events                   查事件（按时间从早到晚输出）
  sessions                 远控会话列表（通路、帧率、丢包、结束原因、有没有出事故）
  session <sid>            一次会话的时间线：控制端、被控端、服务器三方的事件按时间合并（sid 可以只给前几位）
  env [id]                 各来源的环境一览；带 id（设备码或 c-…）看那个来源完整的环境指纹
  tail                     跟着看刚写进来的事件（只能本地模式）

选项：
  --dir <目录>             本地模式的数据目录，默认 $SUPERDESK_DATA_DIR/telemetry 或 server/telemetry
  --server <地址>          远程模式，例如 https://example.com:8765（令牌也可以放在环境变量 SUPERDESK_TOKEN 里）
  --token <管理员令牌>     浏览器里登录后 localStorage 的 sd_token，或 POST /api/login 拿到的 token
  --days <N>               看最近几天，默认 3
  --json                   输出原始 JSON
  --wide                   不截断每行的事件内容（默认每行最多 ${240} 字）

  events 的筛选：
  --src <remote|console|site|agent|srv>   来源
  --id <设备码|c-…>        哪台设备 / 哪个浏览器
  --user <账号>            --sid <会话号>       --inc <事故号>
  --ev <前缀>              事件名前缀，如 rtc. 、kb. 、sess.end
  --lvl <debug|info|warn|error>           最低级别
  --q <子串>               整行里包含这段文字（不分大小写）
  --from / --to <时间>     30m、2h、3d（多久以前），或 2026-12-04T10:00，或毫秒时间戳
  --limit <N>              最多多少条，默认 200，最大 2000

  sessions 的筛选：--bad（只看出过问题的） --device <设备码或名字> --user <账号>
  issues 的筛选：  --status <open|resolved|all>
  tail 的筛选：    --src --id --ev --lvl --q

示例：
  node server/sdlog.js issues                                  # 现在有哪些没解决的问题
  node server/sdlog.js session 3f9a1c2e                        # 这次会话三端都发生了什么
  node server/sdlog.js events --id 123456789 --lvl warn --from 2h   # 这台设备最近两小时的告警和错误
  node server/sdlog.js --server https://example.com:8765 --token <令牌> sessions --bad --days 7
`;

// ---------- 参数 ----------
const BOOL = new Set(['json', 'wide', 'bad', 'help', 'h']);
function parseArgs(argv) {
  const o = {}, rest = [];
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '-h') o.help = true;
    else if (a.startsWith('--')) {
      const eq = a.indexOf('=');
      const k = eq > 0 ? a.slice(2, eq) : a.slice(2);
      if (BOOL.has(k)) o[k] = true;
      else if (eq > 0) o[k] = a.slice(eq + 1);
      else if (i + 1 < argv.length) o[k] = argv[++i];
      else die(`--${k} 后面要跟一个值`);
    } else rest.push(a);
  }
  return { o, rest };
}
function die(msg) {
  process.stderr.write(msg + '\n');
  process.exit(1);
}

// ---------- 排版 ----------
const pad2 = (n) => String(n).padStart(2, '0');
/** 月-日 时:分:秒.毫秒（本机时区） */
function ts(t, ms = true) {
  if (!t) return '-';
  const d = new Date(t);
  return `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}${ms ? '.' + String(d.getMilliseconds()).padStart(3, '0') : ''}`;
}
function dur(sec) {
  if (sec == null) return '-';
  sec = Math.round(sec);
  if (sec < 60) return sec + 's';
  if (sec < 3600) return `${Math.floor(sec / 60)}m${pad2(sec % 60)}s`;
  return `${Math.floor(sec / 3600)}h${pad2(Math.floor((sec % 3600) / 60))}m`;
}
const num = (v, unit = '') => (v == null ? '-' : Math.round(v * 10) / 10 + unit);
const cut = (s, n) => (n && s.length > n ? s.slice(0, n - 1) + '…' : s);
/** 事件内容压成一行：字符串原样，对象写成 k=v（值是对象的写成 JSON），日志行写成 “模块: 内容” */
function compact(ev, d) {
  if (d == null) return '';
  if (typeof d !== 'object') return String(d);
  if (ev === 'log' && typeof d.m === 'string') return (d.tgt ? d.tgt + ': ' : '') + d.m;
  if (d._cut) return '[内容太长已截断] ' + String(d.head || '');
  if (Array.isArray(d)) return JSON.stringify(d);
  return Object.entries(d).map(([k, v]) => `${k}=${typeof v === 'string' ? (/[\s=]/.test(v) ? JSON.stringify(v) : v) : JSON.stringify(v)}`).join(' ');
}
function eventLine(e, opt = {}) {
  const t = opt.rel != null ? '+' + (((e.at || e.t) - opt.rel) / 1000).toFixed(3).padStart(9) + 's' : ts(e.at || e.t);
  const head = [t, String(e.src || '').padEnd(7), String(e.id || '-').padEnd(opt.idw || 14), String(e.lvl || '').padEnd(5), e.ev].join(' ');
  const tags = [];
  if (e.user && opt.user !== false) tags.push('user=' + e.user);
  if (e.sid && !opt.noSid) tags.push('sid=' + String(e.sid).slice(0, 8));
  if (e.inc && !opt.noInc) tags.push('inc=' + e.inc);
  if (e.build && opt.build) tags.push('build=' + e.build);
  const body = compact(e.ev, e.d).replace(/\s*\n\s*/g, ' ⏎ ');
  return head + (tags.length ? ' [' + tags.join(' ') + ']' : '') + (body ? ' ' + cut(body, opt.width) : '');
}
const countMap = (o) => Object.entries(o || {}).sort((a, b) => b[1] - a[1]).map(([k, v]) => `${k}×${v}`).join(' ');

// ---------- 各子命令的文本输出 ----------
function printOverview(r, out) {
  const b = r.builds || {};
  out(`构建  网页 ${b.web || '-'}  服务器 ${b.server || '-'}  最新客户端 ${b.latest || '-'}`);
  const t = r.totals || {};
  out(`合计  事件 ${t.events}  错误 ${t.errors}  事故 ${t.incidents}  会话 ${t.sessions}  未解决的问题 ${r.issuesOpen}`);
  out(`来源  ${countMap(r.bySrc) || '-'}`);
  const s = r.sessions || {};
  out(`会话  共 ${s.total}  出问题 ${s.failed}  走中继 ${s.relay}  平均时长 ${dur(s.avgDur)}`);
  if (r.store) out(`存储  ${(r.store.bytes / 1048576).toFixed(1)}MB / ${Math.round(r.store.maxBytes / 1048576)}MB  保留 ${r.store.days} 天${r.store.dropped ? `  因上限丢弃 ${r.store.dropped} 条` : ''}${r.store.full ? '  今天已写满' : ''}${r.store.enabled === false ? '  （已关闭）' : ''}`);
  out('按天  日期        事件   错误  事故');
  for (const d of r.daily || []) out(`      ${d.day} ${String(d.events).padStart(6)} ${String(d.errors).padStart(6)} ${String(d.incidents).padStart(5)}`);
}
function printIssues(list, out) {
  if (!list.length) return out('（没有符合条件的问题）');
  out('key        来源    次数 来源数 最后出现       最早出现       状态     标题');
  for (const x of list) {
    out([x.key, String(x.src).padEnd(7), String(x.count).padStart(4), String(x.idCount == null ? x.ids : x.idCount).padStart(4) + '  ', ts(x.last, false), ts(x.first, false),
      (x.status + (x.reopened ? '*' : '')).padEnd(8), x.title].join(' '));
    if (x.note) out('           备注：' + x.note);
  }
  if (list.some((x) => x.reopened)) out('（状态带 * 的：标过已解决后又出现了）');
}
function printIssue(r, out, opt) {
  const x = r.issue;
  out(`问题 ${x.key}  [${x.status}${x.reopened ? '，解决后又出现' : ''}]  ${x.title}`);
  out(`来源 ${x.src}  共 ${x.count} 次  最早 ${ts(x.first, false)}  最后 ${ts(x.last, false)}`);
  out(`版本 ${countMap(x.builds) || '-'}`);
  out(`涉及 ${countMap(x.ids) || '-'}`);
  for (const e of x.envs || []) out(`环境 ${e}`);
  if (x.note) out(`备注 ${x.note}`);
  if (x.sample) {
    out('样例 ' + eventLine(x.sample, { width: opt.width, build: true }));
    const st = x.sample.d && (x.sample.d.stack || x.sample.d.st);
    if (typeof st === 'string') for (const l of st.split('\n').slice(0, 12)) out('       ' + l.trim());
  }
  out('');
  out(`事故 ${r.incidents.length} 次（新的在前）`);
  for (const i of r.incidents) out(`  ${i.inc}  ${ts(i.t, false)}  ${i.id}${i.user ? ' ' + i.user : ''}  ${i.build || '-'}  ${i.trigger || ''}  ${i.env || ''}${i.page ? '  ' + i.page : ''}${i.note ? '  用户说：' + i.note : ''}`);
  if (r.events.length) {
    out('');
    out(`最近一次事故的事件（${r.events.length} 条，按上报顺序）`);
    for (const e of r.events) out('  ' + eventLine(e, { width: opt.width, noInc: true, user: false }));
  }
}
function printSessions(list, out) {
  if (!list.length) return out('（没有符合条件的会话）');
  out('sid      开始            账号       设备                          时长    结束方 通路   fps   丢包   rtt 重试 事故 版本(控制端/设备)  结束原因');
  for (const s of list) {
    out([String(s.sid).slice(0, 8), ts(s.t, false), cut(String(s.user || '-'), 10).padEnd(10), cut(`${s.device} ${s.deviceName || ''}`.trim(), 28).padEnd(28),
      (s.live ? '进行中' : dur(s.dur)).padStart(7), String(s.endBy || '-').padEnd(5), String(s.path || '-').padEnd(6), num(s.fps).padStart(5), num(s.loss).padStart(6), num(s.rtt).padStart(5),
      String(s.retries || 0).padStart(3), String(s.incidents || 0).padStart(4) + ' ', `${s.ctlBuild || '-'}/${s.devVer || '-'}`, ' ' + (s.closeReason || '') + (s.bad ? '  [有问题]' : '')].join(' '));
  }
}
function printSession(r, out, opt) {
  const s = r.session;
  out(`会话 ${s.sid}`);
  out(`开始 ${ts(s.t)}  时长 ${s.live ? '进行中' : dur(s.dur)}  结束方 ${s.endBy || '-'}${s.wsClosed ? `（${s.wsClosed} 的信令连接先断）` : ''}  ${s.closeReason ? '原因 ' + s.closeReason : ''}`);
  out(`控制端 ${s.user || '-'} @ ${s.userIp || '-'}  ${s.ctlId || '-'}  构建 ${s.ctlBuild || '-'}`);
  out(`被控端 ${s.device} ${s.deviceName || ''} @ ${s.devIp || '-'}  版本 ${s.devVer || '-'}${s.sameNat ? '  （两端同一个公网出口）' : ''}`);
  out(`通路 ${s.path || '-'}  fps ${num(s.fps)}  丢包 ${num(s.loss)}  rtt ${num(s.rtt)}  重试 ${s.retries || 0}  事故 ${s.incidents || 0}  模式 ${s.mode || '-'}${s.tunnel ? ' 隧道' : ''}${s.view ? ' 只看' : ''}`);
  out('');
  out(`时间线（${r.events.length} 条${r.truncated ? `，共 ${r.total} 条，中间的省略了` : ''}；左边是距会话开始的秒数，各端时间已换算到服务器的钟）`);
  const idw = Math.max(...r.events.map((e) => String(e.id || '').length), 3);
  for (const e of r.events) out(eventLine(e, { rel: s.t || (r.events[0] && r.events[0].at), width: opt.width, noSid: true, user: false, idw }));
}
function printEnv(r, out) {
  if (!Array.isArray(r)) return out(JSON.stringify(r, null, 2));
  if (!r.length) return out('（还没有环境记录）');
  for (const x of r) out([String(x.id).padEnd(16), String(x.src || '').padEnd(7), cut(String(x.user || '-'), 10).padEnd(10), ts(x.last, false), String(x.build || '-').padEnd(10), x.summary || ''].join(' '));
}

// ---------- 取数 ----------
function openLocal(o) {
  const dir = path.resolve(o.dir || (process.env.SUPERDESK_DATA_DIR ? path.join(process.env.SUPERDESK_DATA_DIR, 'telemetry') : path.join(__dirname, 'telemetry')));
  if (!fs.existsSync(dir)) die(`没有这个目录：${dir}\n（还没有任何记录，或者用 --dir 指定数据目录；查远处的服务器用 --server 和 --token）`);
  const { createTelemetry } = require('./telemetry');
  // 只读方式打开：不建目录、不写任何文件、不起定时器
  return createTelemetry({ dir, readonly: true, timers: false });
}
async function remoteQuery(o, name, q) {
  const token = o.token || process.env.SUPERDESK_TOKEN;
  if (!token) die('远程模式要带管理员令牌：--token <令牌>，或者放在环境变量 SUPERDESK_TOKEN 里');
  const u = new URL('/api/telemetry/' + name, /^https?:\/\//.test(o.server) ? o.server : 'http://' + o.server);
  for (const [k, v] of Object.entries(q)) if (v != null && v !== '') u.searchParams.set(k, String(v));
  let res;
  try {
    res = await fetch(u, { headers: { Authorization: 'Bearer ' + token } });
  } catch (e) {
    die(`连不上 ${u.origin}：${(e.cause && e.cause.message) || e.message}`);
  }
  const text = await res.text();
  let body = null;
  try {
    body = JSON.parse(text);
  } catch {}
  if (!res.ok) die(`服务器回 ${res.status}：${(body && body.error) || text.slice(0, 200)}`);
  return body;
}

// ---------- tail ----------
function tail(o, out, opt) {
  if (o.server) die('tail 只能在本地模式用（直接读数据目录）。远程可以反复执行：events --from 1m');
  const tele = openLocal(o);
  const LV = { debug: 0, info: 1, warn: 2, error: 3 };
  const min = LV[o.lvl] || 0, text = String(o.q || '').toLowerCase();
  const show = (line) => {
    if (text && !line.toLowerCase().includes(text)) return;
    let e;
    try {
      e = JSON.parse(line);
    } catch {
      return;
    }
    if (o.src && e.src !== o.src) return;
    if (o.id && e.id !== o.id && !(e.d && e.d.dev === o.id)) return;
    if (o.ev && !String(e.ev || '').startsWith(o.ev)) return;
    if ((LV[e.lvl] || 0) < min) return;
    out(o.json ? line : eventLine(e, opt));
  };
  let file = '', pos = 0, carry = Buffer.alloc(0), skipFirst = false;
  const step = () => {
    const f = tele.fileOf(tele.today());
    if (f !== file) {
      // 第一次、或者过了零点换了文件：新文件从头读；第一次只回看最后一小段
      const first = !file;
      file = f;
      carry = Buffer.alloc(0);
      pos = 0;
      if (first) {
        try {
          pos = Math.max(0, fs.statSync(f).size - 16 * 1024);
        } catch {}
        skipFirst = pos > 0; // 从中间开始读：第一行多半不完整，丢掉
      }
    }
    let size;
    try {
      size = fs.statSync(file).size;
    } catch {
      return;
    }
    if (size < pos) pos = 0;
    while (pos < size) {
      const n = Math.min(size - pos, 1024 * 1024), buf = Buffer.allocUnsafe(n);
      const fd = fs.openSync(file, 'r');
      let got;
      try {
        got = fs.readSync(fd, buf, 0, n, pos);
      } finally {
        fs.closeSync(fd);
      }
      if (!got) break;
      pos += got;
      // 按换行字节切（不会切坏多字节字符）；末尾不完整的一行留到下次
      const data = carry.length ? Buffer.concat([carry, buf.subarray(0, got)]) : buf.subarray(0, got);
      let from = 0, i;
      while ((i = data.indexOf(10, from)) !== -1) {
        if (skipFirst) skipFirst = false;
        else if (i > from) show(data.toString('utf8', from, i));
        from = i + 1;
      }
      carry = Buffer.from(data.subarray(from));
    }
  };
  step();
  setInterval(step, 500);
}

// ---------- 主流程 ----------
async function main() {
  const { o, rest } = parseArgs(process.argv.slice(2));
  const cmd = rest[0];
  if (o.help || o.h || !cmd || cmd === 'help') {
    process.stdout.write(HELP);
    return;
  }
  const out = (s) => process.stdout.write(s + '\n');
  const opt = { width: o.wide ? 0 : 240 };
  if (cmd === 'tail') return tail(o, out, opt);

  const days = o.days ? Number(o.days) || 3 : 3;
  let name = cmd, q = {};
  switch (cmd) {
    case 'overview':
      q = { days };
      break;
    case 'issues':
      // 问题列表默认看 14 天（服务器的默认值）；明确给了 --days 才按它来
      q = { status: o.status, days: o.days ? days : undefined };
      break;
    case 'issue':
      if (!rest[1]) die('用法：issue <key>（key 在 issues 的第一列）');
      q = { key: rest[1] };
      break;
    case 'events':
      q = { src: o.src, id: o.id, user: o.user, sid: o.sid, ev: o.ev, lvl: o.lvl, inc: o.inc, q: o.q, from: o.from, to: o.to, limit: o.limit };
      // 指定了会话或事故的，不按天数截（它们本来就是一小段）
      if (!o.from && (o.days || !(o.sid || o.inc))) q.days = days;
      break;
    case 'sessions':
      q = { days, device: o.device, user: o.user, bad: o.bad ? 1 : undefined };
      break;
    case 'session':
      if (!rest[1]) die('用法：session <sid>（sid 在 sessions 的第一列，给前 8 位就行）');
      q = { sid: rest[1] };
      break;
    case 'env':
      q = { id: rest[1] || o.id };
      break;
    default:
      die(`不认识的子命令：${cmd}\n看用法：node server/sdlog.js --help`);
  }
  for (const k of Object.keys(q)) if (q[k] === undefined) delete q[k];

  let r;
  if (o.server) r = await remoteQuery(o, name, q);
  else {
    try {
      r = await openLocal(o).query(name, q);
    } catch (e) {
      die(e.message);
    }
  }
  if (o.json) return out(JSON.stringify(r, null, 2));
  switch (cmd) {
    case 'overview': return printOverview(r, out);
    case 'issues': return printIssues(r, out);
    case 'issue': return printIssue(r, out, opt);
    case 'events':
      if (!r.length) return out('（没有符合条件的事件）');
      // 查出来是新的在前；读的时候按发生顺序更顺
      for (const e of r.slice().reverse()) out(eventLine(e, opt));
      if (r.length >= (Number(o.limit) || 200)) out(`（只显示了最近的 ${r.length} 条；更早的用 --to 往前翻，或加大 --limit）`);
      return;
    case 'sessions': return printSessions(r, out);
    case 'session': return printSession(r, out, opt);
    case 'env': return printEnv(r, out);
  }
}

// 输出接到 head 之类提前关掉的管道时安静退出
process.stdout.on('error', (e) => {
  if (e.code === 'EPIPE') process.exit(0);
});
main().catch((e) => die(String((e && e.message) || e)));
