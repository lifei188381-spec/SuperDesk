'use strict';
// 飞行记录仪（服务器侧）：三端上报的事件落盘、问题归并、查询、远程调级、拉被控端日志。
// index.js 只负责把 HTTP / WS 消息接进来；sdlog.js 的本地模式直接复用这里的查询函数（只读方式打开）。
//
// 落盘：<数据目录>/telemetry/
//   events-YYYY-MM-DD.jsonl  一行一条事件（信封见 serialize()），按服务器本地日期分文件，只追加
//   env.json                 各来源（浏览器 / 被控端）的环境指纹
//   issues.json              归并后的问题 + 事故登记
//   debug.json               远程调级的当前设置
// 不在这里记的东西：按键、剪贴板、密码、令牌、文件内容、画面。URL 里的 token= / pass= / secret= 落盘前统一打码。

const fs = require('fs');
const fsp = fs.promises;
const path = require('path');
const crypto = require('crypto');

const LEVELS = Object.assign(Object.create(null), { debug: 0, info: 1, warn: 2, error: 3 });
const WEB_SRC = new Set(['remote', 'console', 'site']);
const FILE_RE = /^events-(\d{4}-\d\d-\d\d)\.jsonl$/;
const LINE_MAX = 8 * 1024; // 单条事件存盘后的上限
const BATCH_MAX = 3000; // 一批最多收多少条（网页端环形缓冲 500、被控端事故 400，留足余量）
const CHUNK = 1024 * 1024; // 读文件的块大小：查询一律分块流式读，不把整个文件读进内存

const pad2 = (n) => String(n).padStart(2, '0');
const dayOf = (t) => {
  const d = new Date(t);
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
};
/** 往前数第 n 天（0 = 今天）的本地零点。用日历算，不用减 86400 秒（夏令时切换那天会算错日期） */
const dayStart = (t, back = 0) => {
  const d = new Date(t);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() - back).getTime();
};
const sha1 = (s) => crypto.createHash('sha1').update(s).digest('hex');
const own = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
/** 计数加一。键可能来自被控端自报的版本号之类不可信内容：只认对象自己的属性，免得撞上 constructor / __proto__ */
const bumpKey = (o, k) => {
  if (k === '__proto__') return;
  o[k] = (own(o, k) && Number(o[k]) || 0) + 1;
};
const clampInt = (v, min, max, dflt) => {
  const n = parseInt(v, 10);
  return Number.isFinite(n) ? Math.min(Math.max(n, min), max) : dflt;
};
const truthy = (v) => v === true || v === 1 || v === '1' || v === 'true';
const cleanIp = (ip) => {
  const s = String(ip || '').replace(/^::ffff:/, '');
  return /^[0-9a-fA-F:.]{2,45}$/.test(s) ? s : '';
};
// 这几个字段落盘时不带引号和反斜杠：读的时候就能用正则只看行首，不必把每一行都 JSON.parse
const cleanTag = (v, n) => String(v == null ? '' : v).replace(/[^\w.:+-]/g, '').slice(0, n);
const cleanEv = (v) => String(v || '').toLowerCase().replace(/[^a-z0-9._-]/g, '_').slice(0, 48) || 'unknown';
const cleanLvl = (v) => (typeof v === 'string' && v in LEVELS ? v : 'info');
const cleanCid = (v) => {
  const s = cleanTag(v, 40).replace(/:/g, '');
  // 网页端的标识一律是 c- 开头：不让它冒充 9 位设备码或 srv
  return /^c-[\w.-]{3,}$/.test(s) ? s : 'c-' + (s.replace(/^c-?/, '') || 'unknown');
};
const safeParse = (s) => {
  try {
    return JSON.parse(s);
  } catch {
    return null;
  }
};
/** 打码：地址里的 token= / pass= / secret=，以及叫这些名字的字符串字段。输入输出都是合法 JSON 文本 */
const scrub = (s) => s
  .replace(/([?&](?:token|pass|password|secret|key)=)[^&#"'\s\\]*/gi, '$1***')
  .replace(/("(?:token|pass|password|passwd|secret|privateKey|passphrase)"\s*:\s*")(?:[^"\\]|\\.)*"/gi, '$1***"');

/**
 * 时间参数：毫秒时间戳、相对时间（30m / 2h / 3d，表示“这么久以前”）、或日期字符串。认不出返回 null
 */
function parseTime(v, now) {
  if (v == null || v === '') return null;
  if (typeof v === 'number') return Number.isFinite(v) ? v : null;
  const s = String(v).trim();
  if (/^\d{11,}$/.test(s)) return Number(s);
  const m = /^(\d+(?:\.\d+)?)([smhd])$/i.exec(s);
  if (m) return (now || Date.now()) - Number(m[1]) * { s: 1e3, m: 60e3, h: 3600e3, d: 86400e3 }[m[2].toLowerCase()];
  const t = Date.parse(s);
  return Number.isFinite(t) ? t : null;
}

// ---------- 问题归并 ----------
/** 事件里“出了什么事”的那句话：d.msg / d.m / d.error 的第一行 */
function messageOf(d) {
  let v = '';
  if (typeof d === 'string') v = d;
  else if (d && typeof d === 'object') v = d.msg || d.m || d.error || '';
  if (v && typeof v === 'object') v = v.message || v.msg || JSON.stringify(v);
  return String(v || '').split(/\r?\n/)[0].trim();
}
/**
 * 归一化：把每次都不一样的部分（数字、十六进制、引号里的内容、路径 / 地址、设备码）换成 #，
 * 这样“同一个错在不同设备、不同时刻”能并成一个问题
 */
function normalizeMsg(msg) {
  return String(msg || '')
    .replace(/"[^"]*"|“[^”]*”|‘[^’]*’|`[^`]*`/g, '#')
    .replace(/(^|[^\w])'[^']*'/g, '$1#') // 单引号前面是字母的多半是英文缩写（can't），不算引号
    .replace(/\b[a-z][a-z0-9+.-]*:\/\/[^\s)\]}>,;]+/gi, '#')
    .replace(/(?:\b[A-Za-z]:)?[\\/][^\s:,;)\]}>]+/g, '#')
    .replace(/\b[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\b/gi, '#')
    .replace(/\b0x[0-9a-f]+\b/gi, '#')
    .replace(/\b(?=[0-9a-f]*\d)[0-9a-f]{8,}\b/gi, '#')
    .replace(/\d+(?:[.:]\d+)*/g, '#')
    .replace(/#(?:[\s.:,/-]*#)+/g, '#')
    .replace(/\s+/g, ' ')
    .trim()
    .slice(0, 160);
}
/** 问题的 key：来源 + 触发原因（或事件名）+ 归一化后的消息，取 sha1 前 10 位 */
function issueKey(src, what, d) {
  const msg = messageOf(d);
  return { key: sha1(src + '|' + what + '|' + normalizeMsg(msg)).slice(0, 10), msg };
}

// ---------- 环境指纹的一句话摘要 ----------
/** 在环境指纹里找一个字段：先看顶层，再看下一层（各端的字段怎么分组不由服务器决定） */
function pick(o, names) {
  if (!o || typeof o !== 'object') return undefined;
  for (const n of names) if (o[n] != null && o[n] !== '') return o[n];
  for (const v of Object.values(o)) {
    if (!v || typeof v !== 'object' || Array.isArray(v)) continue;
    for (const n of names) if (v[n] != null && v[n] !== '') return v[n];
  }
  return undefined;
}
function uaSummary(ua) {
  ua = String(ua || '');
  if (!ua) return '';
  let os = '', m;
  if ((m = /(iPhone|iPad|iPod).*? OS (\d+)[_.](\d+)/.exec(ua))) os = `${m[1]} iOS ${m[2]}.${m[3]}`;
  else if ((m = /Android (\d+(?:\.\d+)?)(?:;\s*([^;)]+))?/.exec(ua))) {
    const model = (m[2] || '').replace(/ Build\/.*$/, '').trim();
    os = `Android ${m[1]}${model && !/^(wv|K|Mobile|Tablet|zh-cn|en-us)$/i.test(model) ? ' ' + model : ''}`;
  } else if (/HarmonyOS|OpenHarmony/.test(ua)) os = 'HarmonyOS';
  else if ((m = /Windows NT (\d+\.\d+)/.exec(ua))) os = 'Windows ' + ({ '10.0': '10/11', '6.3': '8.1', '6.2': '8', '6.1': '7' }[m[1]] || m[1]);
  else if ((m = /Mac OS X (\d+)[_.](\d+)/.exec(ua))) os = `macOS ${m[1]}.${m[2]}`;
  else if (/CrOS/.test(ua)) os = 'ChromeOS';
  else if (/Linux/.test(ua)) os = 'Linux';
  const table = [
    [/MicroMessenger\/(\d+)/, '微信'], [/MiuiBrowser\/(\d+)/, '小米浏览器'], [/HuaweiBrowser\/(\d+)/, '华为浏览器'], [/HeyTapBrowser\/(\d+)/, 'OPPO 浏览器'],
    [/VivoBrowser\/(\d+)/, 'vivo 浏览器'], [/Quark\/(\d+)/, '夸克'], [/UCBrowser\/(\d+)/, 'UC'], [/MQQBrowser\/(\d+)/, 'QQ 浏览器'], [/EdgA?\/(\d+)/, 'Edge'],
    [/OPR\/(\d+)/, 'Opera'], [/Firefox\/(\d+)/, 'Firefox'], [/FxiOS\/(\d+)/, 'Firefox'], [/CriOS\/(\d+)/, 'Chrome'], [/Chrome\/(\d+)/, 'Chrome'], [/Version\/(\d+).*Safari/, 'Safari'],
  ];
  let br = '';
  for (const [re, name] of table) if ((m = re.exec(ua))) { br = `${name} ${m[1]}`; break; }
  if (!br && /AppleWebKit/.test(ua)) br = 'WebKit 内嵌页';
  return [br, os].filter(Boolean).join(' / ');
}
/** 一句话说清这是什么环境（给问题列表和事故列表看）。各端指纹的字段名不固定，尽量认 */
function envSummary(env, src) {
  if (!env || typeof env !== 'object') return '';
  const str = (v, n = 60) => (v == null || typeof v === 'object' ? '' : String(v).slice(0, n));
  if (src === 'agent') {
    const ver = str(pick(env, ['version', 'ver']), 20);
    return [str(pick(env, ['os'])) || str(pick(env, ['platform']), 20), str(pick(env, ['arch']), 20), ver && 'v' + ver, str(pick(env, ['name']), 40)].filter(Boolean).join(' · ');
  }
  const parts = [uaSummary(pick(env, ['ua', 'userAgent', 'UA']))];
  const scr = env.screen && typeof env.screen === 'object' ? env.screen : env;
  const w = Number(Array.isArray(scr) ? scr[0] : scr.w || scr.width || scr.sw), h = Number(Array.isArray(scr) ? scr[1] : scr.h || scr.height || scr.sh);
  const dpr = Number(pick(env, ['dpr', 'devicePixelRatio']));
  if (w && h) parts.push(`${w}x${h}${dpr ? '@' + Math.round(dpr * 100) / 100 : ''}`);
  const dm = pick(env, ['displayMode', 'display-mode', 'display_mode', 'dm']);
  if (pick(env, ['standalone']) === true || /standalone|fullscreen/.test(String(dm || ''))) parts.push('主屏幕应用');
  if (pick(env, ['embed', 'tauri', 'tb'])) parts.push('客户端内嵌');
  if (pick(env, ['iframe', 'framed', 'inFrame']) === true) parts.push('iframe');
  return parts.filter(Boolean).join(' · ');
}

// ---------- 会话摘要（从两端上报的摘要事件里认字段）----------
// 哪些带 sid 的事件要整条解析：会话生命周期、WebRTC 摘要、被控端的 begin / end
const SESS_EV = /^(sess\.|rtc\.summary$|ws\.closed$|diag\.(begin|end)$)/;
/** 通路：直连还是中继。两端的写法不固定（relay:true、path:'relay'、候选类型……），尽量认 */
function pathOf(d) {
  if (d.relay === true || d.relayed === true) return 'relay';
  for (const k of ['path', 'route', 'pair', 'via', 'cand', 'type', 'local']) {
    const v = d[k];
    if (typeof v !== 'string' || !v) continue;
    if (/relay|中继|turn/i.test(v)) return 'relay';
    if (/direct|host|srflx|prflx|p2p|直连/i.test(v)) return 'direct';
  }
  return d.relay === false ? 'direct' : '';
}
/** 数值：可能直接是数，也可能是 {med, worst} 这样的统计 */
function statOf(v) {
  if (typeof v === 'number') return Number.isFinite(v) ? v : undefined;
  if (v && typeof v === 'object') for (const k of ['med', 'median', 'p50', 'avg', 'mean']) if (typeof v[k] === 'number') return v[k];
  return undefined;
}
function applySess(r, e) {
  const d = e.d && typeof e.d === 'object' ? e.d : {};
  if (e.src === 'srv') {
    if (e.ev === 'sess.start') {
      Object.assign(r, {
        t: e.t, user: e.user || d.user || '', userIp: d.userIp || e.ip || '', device: d.dev || '', deviceName: d.devName || '', devVer: d.devVer || '', devIp: d.devIp || '',
        sameNat: !!d.sameNat, guest: !!d.guest, mode: d.mode || '', tunnel: !!d.tunnel, view: !!d.view,
      });
    } else if (e.ev === 'sess.end') {
      r.endT = e.t;
      r.endBy = d.by || '';
      if (typeof d.dur === 'number') r.dur = d.dur;
    } else if (e.ev === 'ws.closed') {
      r.wsClosed = d.side || '';
    }
    return;
  }
  const ctl = e.src !== 'agent';
  const p = pathOf(d);
  if (p && (ctl || !r.path)) r.path = p; // 控制端看到的通路更准（它知道对方那一侧是不是走了中继）
  for (const [k, names] of [['fps', ['fps']], ['loss', ['loss', 'lost', 'lossPct']], ['rtt', ['rtt', 'rttMs']]]) {
    for (const n of names) {
      const v = statOf(d[n]);
      if (v !== undefined && (ctl || r[k] === undefined)) r[k] = v;
    }
  }
  const tries = typeof d.retries === 'number' ? d.retries : typeof d.retry === 'number' ? d.retry : typeof d.attempt === 'number' ? d.attempt - 1 : undefined;
  if (tries !== undefined && tries > (r.retries || 0)) r.retries = tries;
  if (/\.end$/.test(e.ev)) {
    const why = d.reason || d.why || d.cause || d.err || d.error || '';
    if (why && (ctl || !r.closeReason)) r.closeReason = String(typeof why === 'object' ? JSON.stringify(why) : why).slice(0, 200);
    if (ctl && (d.connected === false || d.ever === false)) r.neverUp = true;
    if (!ctl && (d.err || d.error)) r.hostErr = true;
  }
  if (e.ev === 'sess.refused') r.neverUp = true;
}
const sessBad = (r) => r.incs.size > 0 || !!r.neverUp || !!r.hostErr;
const publicSess = (r) => ({
  sid: r.sid, t: r.t, user: r.user || '', device: r.device || '', deviceName: r.deviceName || '', dur: r.dur === undefined ? null : r.dur, endBy: r.endBy || '',
  path: r.path || '', fps: r.fps === undefined ? null : r.fps, loss: r.loss === undefined ? null : r.loss, rtt: r.rtt === undefined ? null : r.rtt,
  retries: r.retries || 0, closeReason: r.closeReason || '', incidents: r.incs.size, ctlBuild: r.ctlBuild || '', devVer: r.devVer || '',
  // 规格之外顺带给的：对排查有用，界面不认识可以忽略
  ctlId: r.ctlId || '', userIp: r.userIp || '', devIp: r.devIp || '', sameNat: !!r.sameNat, mode: r.mode || '', tunnel: !!r.tunnel, view: !!r.view,
  wsClosed: r.wsClosed || '', live: !r.endT, bad: sessBad(r),
});

// ---------- 读文件 ----------
/** 从后往前分块读，每次给出一组完整的行（新的在前）。按换行字节切，不会切坏多字节字符 */
async function* chunksReverse(file) {
  let fd;
  try {
    fd = await fsp.open(file, 'r');
  } catch {
    return;
  }
  try {
    let pos = (await fd.stat()).size, tail = null;
    while (pos > 0) {
      const n = Math.min(CHUNK, pos);
      pos -= n;
      const buf = Buffer.allocUnsafe(n);
      await fd.read(buf, 0, n, pos);
      const data = tail && tail.length ? Buffer.concat([buf, tail]) : buf;
      const lines = [];
      let end = data.length, i;
      while ((i = data.lastIndexOf(10, end - 1)) !== -1) {
        if (end - i > 1) lines.push(data.toString('utf8', i + 1, end));
        end = i;
        if (end === 0) break;
      }
      tail = data.subarray(0, end);
      if (lines.length) yield lines;
    }
    if (tail && tail.length) yield [tail.toString('utf8')];
  } finally {
    await fd.close().catch(() => {});
  }
}
/** 从 start 往后分块读到 end，每次给出一组完整的行和“读到哪了”（下一次从这里接着读）。末尾不完整的一行留给下次 */
async function* chunksForward(file, start, end) {
  let fd;
  try {
    fd = await fsp.open(file, 'r');
  } catch {
    return;
  }
  try {
    let pos = start, carry = null;
    while (pos < end) {
      const n = Math.min(CHUNK, end - pos);
      const buf = Buffer.allocUnsafe(n);
      const { bytesRead } = await fd.read(buf, 0, n, pos);
      if (!bytesRead) break;
      pos += bytesRead;
      const data = carry && carry.length ? Buffer.concat([carry, buf.subarray(0, bytesRead)]) : buf.subarray(0, bytesRead);
      const lines = [];
      let from = 0, i;
      while ((i = data.indexOf(10, from)) !== -1) {
        if (i > from) lines.push(data.toString('utf8', from, i));
        from = i + 1;
      }
      carry = data.subarray(from);
      yield { lines, next: pos - carry.length };
    }
  } finally {
    await fd.close().catch(() => {});
  }
}

// 行首的固定字段：建索引时只用正则看这一段，命中会话相关的事件才整行解析
const HEAD_RE = /^\{"t":(\d+)(?:,"ct":-?\d+)?,"src":"([a-z]*)","id":"([^"\\]*)","user":"(?:[^"\\]|\\.)*","ip":"[^"\\]*","build":"([^"\\]*)"(?:,"sid":"([^"\\]*)")?,"lvl":"([a-z]*)","ev":"([^"\\]*)"/;
const INC_RE = /,"inc":"([\w.:+-]+)"\}$/;

/** 一个事件拼成一行。字段顺序固定（HEAD_RE 依赖它）；dStr 是已经打过码的 d 的 JSON 文本 */
function serialize(e, dStr) {
  let s = '{"t":' + e.t;
  if (e.ct != null) s += ',"ct":' + e.ct;
  s += ',"src":"' + e.src + '","id":"' + e.id + '","user":' + JSON.stringify(e.user) + ',"ip":"' + e.ip + '","build":"' + e.build + '"';
  if (e.sid) s += ',"sid":"' + e.sid + '"';
  s += ',"lvl":"' + e.lvl + '","ev":"' + e.ev + '","d":' + dStr;
  if (e.inc) s += ',"inc":"' + e.inc + '"';
  return s + '}';
}

/**
 * 算一个目录下某些扩展名文件的内容指纹（构建号用）。deep 为真时包含子目录。
 * 返回 { hash: sha1 前 7 位, stamp: 文件数 + 最新修改时间 + 总大小 }；stamp 没变就不用重算
 */
function hashFiles(dir, exts, deep, onlyStamp) {
  const h = onlyStamp ? null : crypto.createHash('sha1');
  let n = 0, newest = 0, bytes = 0;
  const walk = (d, rel) => {
    let list;
    try {
      list = fs.readdirSync(d, { withFileTypes: true });
    } catch {
      return;
    }
    list.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    for (const it of list) {
      if (it.name.startsWith('.') || it.name === 'node_modules') continue;
      const full = path.join(d, it.name), r = rel ? rel + '/' + it.name : it.name;
      if (it.isDirectory()) {
        if (deep) walk(full, r);
      } else if (it.isFile() && exts.includes(path.extname(it.name))) {
        try {
          const st = fs.statSync(full);
          n++;
          bytes += st.size;
          if (st.mtimeMs > newest) newest = st.mtimeMs;
          if (h) h.update(r + '\0').update(fs.readFileSync(full)).update('\0');
        } catch {}
      }
    }
  };
  walk(dir, '');
  return { hash: h ? h.digest('hex').slice(0, 7) : '', stamp: `${n}:${Math.round(newest)}:${bytes}` };
}

/**
 * 打开一个事件库。
 * opts：dir（telemetry 目录）、enabled、days（保留天数）、maxMB（目录上限）、builds（() => {web, server, latest}）、
 *       readonly（只查不写，sdlog 本地模式用）、timers（false 时不起定时器，测试用）、now（可注入时钟，测试用）、
 *       dayMaxBytes（单日文件上限，默认 128MB）、pullTimeout（拉日志的超时，默认 15 秒）
 */
function createTelemetry(opts = {}) {
  const dir = path.resolve(opts.dir || path.join(__dirname, 'telemetry'));
  const readonly = !!opts.readonly;
  const enabled = opts.enabled !== false;
  const keepDays = clampInt(opts.days, 1, 3650, 14);
  const maxBytes = (Number(opts.maxMB) > 0 ? Number(opts.maxMB) : 512) * 1024 * 1024;
  const dayMax = Number(opts.dayMaxBytes) > 0 ? Number(opts.dayMaxBytes) : 128 * 1024 * 1024;
  const now = typeof opts.now === 'function' ? opts.now : Date.now;
  const builds = typeof opts.builds === 'function' ? opts.builds : () => ({ web: '', server: '', latest: '' });
  const pullTimeout = Number(opts.pullTimeout) > 0 ? Number(opts.pullTimeout) : 15000;
  const fileOf = (day) => path.join(dir, `events-${day}.jsonl`);
  const ENV_FILE = path.join(dir, 'env.json'), ISSUES_FILE = path.join(dir, 'issues.json'), DEBUG_FILE = path.join(dir, 'debug.json');
  const OFF = { level: 'off', live: false, until: 0 };

  if (!readonly && enabled) {
    try {
      fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    } catch {}
  }
  let envs = safeParse(readOr(ENV_FILE)) || {};
  let store = safeParse(readOr(ISSUES_FILE)) || {};
  let debug = safeParse(readOr(DEBUG_FILE)) || {};
  if (typeof envs !== 'object' || Array.isArray(envs)) envs = {};
  if (typeof debug !== 'object' || Array.isArray(debug)) debug = {};
  if (!store.issues || typeof store.issues !== 'object') store.issues = {};
  if (!Array.isArray(store.incidents)) store.incidents = [];
  const dirty = { env: false, issues: false };
  const saving = {};
  function readOr(f) {
    try {
      return fs.readFileSync(f, 'utf8');
    } catch {
      return '';
    }
  }

  // ---------- 写盘 ----------
  let pending = [], pendingDay = ''; // 还没落盘的行（都属于 pendingDay 这一天）
  let writeP = null; // 正在进行的那次异步追加
  let curDay = '', dayBytes = 0, totalBytes = 0, full = false, dropped = 0, lastCleanup = 0, warnedFull = false;

  function listDays() {
    try {
      return fs.readdirSync(dir).map((f) => (FILE_RE.exec(f) || [])[1]).filter(Boolean).sort();
    } catch {
      return [];
    }
  }
  /** 清理：过了保留期的删掉；整个目录超了上限，从最老的日期删起（今天的不删） */
  function cleanup() {
    if (readonly || !enabled) return;
    lastCleanup = now();
    const today = dayOf(now()), oldest = dayOf(dayStart(now(), keepDays));
    let total = 0;
    const left = [];
    for (const day of listDays()) {
      const f = fileOf(day);
      if (day < oldest) {
        try { fs.unlinkSync(f); } catch {}
        index.delete(day);
        continue;
      }
      let size = 0;
      try { size = fs.statSync(f).size; } catch {}
      total += size;
      left.push({ day, f, size });
    }
    for (const p of pending) total += Buffer.byteLength(p) + 1;
    while (total > maxBytes && left.length && left[0].day < today) {
      const x = left.shift();
      try { fs.unlinkSync(x.f); } catch {}
      index.delete(x.day);
      total -= x.size;
    }
    totalBytes = total;
    // 只剩今天的文件还超：今天不再写（明天换文件后恢复）。宁可丢新的，也不把用户的盘写满
    full = total > maxBytes;
    if (full && !warnedFull) {
      warnedFull = true;
      console.warn(`[诊断记录] 今天的记录已经超过上限 ${Math.round(maxBytes / 1048576)}MB，今天之内不再写入`);
    }
    if (!full) warnedFull = false;
    // 事故登记跟着事件一起过期；很久没再出现的问题也清掉
    const cutInc = dayStart(now(), keepDays), cutIssue = now() - Math.max(keepDays, 90) * 86400e3;
    const n0 = store.incidents.length;
    store.incidents = store.incidents.filter((x) => x.t >= cutInc).slice(-3000);
    let changed = store.incidents.length !== n0;
    for (const [k, it] of Object.entries(store.issues)) if (it.last < cutIssue) { delete store.issues[k]; changed = true; }
    if (changed) dirty.issues = true;
    for (const [sid, r] of sess) if ((r.t || r.seen || 0) < cutInc) sess.delete(sid);
  }
  function switchDay(day) {
    flushSync();
    curDay = day;
    try {
      dayBytes = fs.statSync(fileOf(day)).size;
    } catch {
      dayBytes = 0;
    }
    cleanup();
  }
  function flush() {
    if (readonly || !pending.length || writeP) return;
    const buf = pending.join('\n') + '\n', file = fileOf(pendingDay);
    pending = [];
    writeP = fsp.appendFile(file, buf, { mode: 0o600 }).catch((e) => {
      dropped++;
      console.warn('[诊断记录] 写盘失败：', e.message);
    }).then(() => {
      writeP = null;
      if (pending.length >= 200) flush();
    });
  }
  /** 同步冲刷：进程退出 / 崩溃前、换日期前用 */
  function flushSync() {
    if (readonly || !pending.length) return;
    const buf = pending.join('\n') + '\n', file = fileOf(pendingDay);
    pending = [];
    try {
      fs.appendFileSync(file, buf, { mode: 0o600 });
    } catch {
      dropped++;
    }
  }
  /** 查询前：等正在写的那一批落盘，再把内存里攒着的也写下去，保证查到的是全的、顺序是对的 */
  async function settle() {
    if (readonly) return;
    while (writeP) await writeP;
    flushSync();
  }
  function saveJson(name, file, obj) {
    if (readonly || saving[name]) return;
    dirty[name] = false;
    saving[name] = true;
    const tmp = file + '.tmp';
    fsp.writeFile(tmp, JSON.stringify(obj), { mode: 0o600 }).then(() => fsp.rename(tmp, file)).catch(() => { dirty[name] = true; }).then(() => { saving[name] = false; });
  }
  function saveJsonSync(file, obj) {
    if (readonly) return;
    try {
      fs.writeFileSync(file + '.tmp', JSON.stringify(obj), { mode: 0o600 });
      fs.renameSync(file + '.tmp', file);
    } catch {}
  }
  function saveDirty(sync) {
    if (readonly || !enabled) return;
    if (dirty.env) sync ? (saveJsonSync(ENV_FILE, envs), (dirty.env = false)) : saveJson('env', ENV_FILE, envs);
    if (dirty.issues) sync ? (saveJsonSync(ISSUES_FILE, store), (dirty.issues = false)) : saveJson('issues', ISSUES_FILE, store);
  }

  /**
   * 记一条事件。o：{src, id, user, ip, build, sid, lvl, ev, d, inc, ct}，字段在这里统一清洗。
   * 返回信封（没写成返回 null）；e._d 是打码后的 d 的 JSON 文本
   */
  function put(o) {
    if (!enabled || readonly) return null;
    const t = now(), day = dayOf(t);
    if (day !== curDay) switchDay(day);
    const lvl = cleanLvl(o.lvl);
    if (full || (dayBytes > dayMax && lvl === 'debug')) {
      dropped++;
      return null;
    }
    const ct = Number(o.ct);
    const e = {
      t, ct: Number.isFinite(ct) ? Math.round(ct) : undefined, src: cleanTag(o.src, 12).replace(/[^a-z]/g, '') || 'site', id: cleanTag(o.id, 40) || '-', user: String(o.user || '').slice(0, 40),
      ip: cleanIp(o.ip), build: cleanTag(o.build, 24), sid: cleanTag(o.sid, 64) || undefined, lvl, ev: cleanEv(o.ev), inc: cleanTag(o.inc, 40) || undefined,
    };
    let dStr;
    try {
      dStr = scrub(JSON.stringify(o.d === undefined ? null : o.d) || 'null');
    } catch {
      dStr = 'null';
    }
    let line = serialize(e, dStr);
    // 太大的只留开头：把 d 整个换掉，保证这一行仍是合法 JSON（硬截字符串会截出读不了的行）
    for (let keep = 2000; Buffer.byteLength(line) > LINE_MAX; keep = Math.floor(keep / 2)) {
      dStr = JSON.stringify({ _cut: true, head: dStr.slice(0, keep) });
      line = serialize(e, dStr);
      if (keep < 16) break;
    }
    if (pending.length && pendingDay !== day) flushSync();
    pendingDay = day;
    pending.push(line);
    const n = Buffer.byteLength(line) + 1;
    dayBytes += n;
    totalBytes += n;
    if (totalBytes > maxBytes && t - lastCleanup > 60e3) cleanup();
    if (pending.length >= 200) flush();
    e._d = dStr;
    return e;
  }

  // ---------- 环境指纹 ----------
  /** 记下 / 更新一个来源的环境指纹。merge：在原有的基础上补字段（被控端：注册信息 + boot 两处来源） */
  function noteEnv(id, env, o = {}) {
    if (!enabled || readonly || !id || !env || typeof env !== 'object') return;
    let s;
    try {
      s = scrub(JSON.stringify(env));
    } catch {
      return;
    }
    const clean = s.length > 16 * 1024 ? { _cut: true, head: s.slice(0, 4000) } : JSON.parse(s);
    const t = now(), old = own(envs, id) ? envs[id] : null;
    const rec = old || { env: {}, first: t };
    rec.env = o.merge && old && old.env && !old.env._cut && !clean._cut ? { ...old.env, ...clean } : clean;
    rec.last = t;
    rec.src = o.src || rec.src || '';
    if (o.user !== undefined && (o.user || !rec.user)) rec.user = o.user;
    if (o.build) rec.build = o.build;
    if (o.page) rec.page = String(o.page).slice(0, 120);
    envs[id] = rec;
    dirty.env = true;
    // 封顶：标识太多（有人刷接口）就丢最久没出现的
    const ids = Object.keys(envs);
    if (ids.length > 5000) for (const k of ids.sort((a, b) => envs[a].last - envs[b].last).slice(0, ids.length - 4500)) delete envs[k];
  }
  /** 只更新“最后一次见到”的时间和账号（不带指纹的普通上报） */
  function touchEnv(id, o) {
    const rec = own(envs, id) ? envs[id] : null;
    if (!rec) return;
    if (now() - rec.last < 60e3 && (!o.user || rec.user === o.user) && (!o.build || rec.build === o.build)) return;
    rec.last = now();
    if (o.user) rec.user = o.user;
    if (o.build) rec.build = o.build;
    dirty.env = true;
  }
  const envLine = (id) => (own(envs, id) ? envSummary(envs[id].env, envs[id].src) : '');

  // ---------- 问题归并 ----------
  // 已经算过数的事件（来源 + 事件名 + 客户端时间）。网页端出事故时会把整个环形缓冲再传一遍，
  // 里面的错误事件之前多半已经随普通批次报过：同一条不能数两次
  const counted = new Map();
  function firstTime(k) {
    if (counted.has(k)) return false;
    counted.set(k, 1);
    if (counted.size > 8000) for (const x of counted.keys()) { counted.delete(x); if (counted.size <= 6000) break; }
    return true;
  }
  function bump(e, what, d, incId, count) {
    const { key, msg } = issueKey(e.src, what, d);
    let it = own(store.issues, key) ? store.issues[key] : null;
    if (!it) {
      if (!count) count = true; // 第一次见到，无论如何算一次
      it = store.issues[key] = { key, src: e.src, title: what + (msg ? ': ' + msg.slice(0, 160) : ''), first: e.t, last: e.t, count: 0, builds: {}, ids: {}, envs: [], sample: null, lastInc: '', status: 'open', note: '' };
      // 封顶：问题太多时先丢已解决的、再丢最久没出现的
      const all = Object.values(store.issues);
      if (all.length > 2000) {
        all.sort((a, b) => (a.status === b.status ? a.last - b.last : a.status === 'resolved' ? -1 : 1));
        for (const x of all.slice(0, 200)) if (x !== it) delete store.issues[x.key];
      }
    }
    it.last = e.t;
    if (count) {
      it.count++;
      bumpKey(it.builds, e.build || '-');
      if (own(it.ids, e.id) || Object.keys(it.ids).length < 50) bumpKey(it.ids, e.id);
    }
    const env = envLine(e.id);
    if (env && !it.envs.includes(env) && it.envs.length < 5) it.envs.push(env);
    const sd = typeof e._d === 'string' && e._d.length > 2000 ? { _cut: true, head: e._d.slice(0, 1000) } : d;
    it.sample = { t: e.t, ct: e.ct, src: e.src, id: e.id, user: e.user, ip: e.ip, build: e.build, sid: e.sid, lvl: e.lvl, ev: e.ev, d: sd, inc: incId || e.inc };
    if (incId) it.lastInc = incId;
    if (it.status === 'resolved') {
      // 标了“已解决”的又出现了：自动重新打开
      it.status = 'open';
      it.reopened = true;
    }
    dirty.issues = true;
    return it;
  }

  /**
   * 收一批事件。base：这一批共同的 {src, id, user, ip, build}；inc：事故 {id, trigger, note, d?}（没有传 null）
   */
  function ingestBatch(base, events, inc, extra = {}) {
    const list = Array.isArray(events) ? events.slice(-BATCH_MAX) : [];
    const incId = inc ? cleanTag(inc.id, 40) || 'i-' + crypto.randomBytes(6).toString('hex') : '';
    const trigger = inc ? cleanEv(inc.trigger || 'incident') : '';
    let trig = null, lastErr = null, n = 0;
    const errs = [];
    for (const x of list) {
      if (!x || typeof x !== 'object') continue;
      const e = put({ ...base, sid: x.sid, lvl: x.lvl, ev: x.ev, d: x.d, ct: x.t, inc: incId });
      if (!e) continue;
      n++;
      if (inc && e.ev === trigger) trig = e;
      if (e.lvl === 'error') {
        lastErr = e;
        errs.push(e);
      }
    }
    if (inc) {
      // 事故本身归并成一个问题。归并用的那句话从哪来，依次是：事故自带的 d / msg → 触发它的那条事件 → 用户写的话。
      // 被控端的事故是“出了 error 级日志”触发的，这一批里最后一条错误就是起因；网页端的环形缓冲里
      // 可能留着几分钟前不相干的报错，不能拿来当起因
      const note = String(inc.note || '').slice(0, 500);
      let own0 = null;
      if (inc.d && typeof inc.d === 'object') {
        try {
          own0 = safeParse(scrub(JSON.stringify(inc.d)));
        } catch {}
      } else if (inc.msg) own0 = { msg: String(inc.msg).slice(0, 2000) };
      let ref = trig || (base.src === 'agent' ? lastErr : null);
      // 这一批里没有对应的事件：补一条，事故在时间线上才有落点
      if (!ref) ref = put({ ...base, lvl: 'warn', ev: trigger, d: own0 || (note ? { note } : null), inc: incId });
      const refD = ref ? safeParse(ref._d) : null;
      const d = own0 && messageOf(own0) ? own0 : refD && messageOf(refD) ? refD : note ? { ...(own0 || refD || {}), msg: note } : own0 || refD;
      const head = ref || { t: now(), src: base.src, id: cleanTag(base.id, 40), user: base.user || '', ip: cleanIp(base.ip), build: base.build || '', lvl: 'warn', ev: trigger };
      // 被控端“出了 error 级日志”触发的事故（触发原因只是笼统的 error）：和那条错误日志本身并成同一个问题，
      // 不然同一件事会在列表里出现两行（一行按事故、一行按错误事件）。panic、非正常退出这类有明确名字的仍按触发原因单独归并
      const viaErr = !trig && ref && ref === lastErr && /^(error|err|log|log\.error)$/.test(trigger);
      const what = viaErr ? ref.ev : trigger;
      const dedup = trig || (viaErr ? ref : null);
      const once = dedup && dedup.ct != null ? firstTime(`${dedup.id}|${dedup.ev}|${dedup.ct}`) : firstTime(`${head.id}|inc|${incId}`);
      const it = bump(head, what, d, incId, once);
      store.incidents.push({ inc: incId, t: head.t, src: head.src, id: head.id, user: head.user, build: head.build, trigger, key: it.key, note, env: envLine(head.id), page: String(extra.page || '').slice(0, 120), n });
      if (store.incidents.length > 3200) store.incidents = store.incidents.slice(-3000);
      dirty.issues = true;
    }
    for (const e of errs) {
      if (e.ct != null && !firstTime(`${e.id}|${e.ev}|${e.ct}`)) continue;
      bump(e, e.ev, safeParse(e._d), '', true);
    }
    return n;
  }

  // ---------- 远程调级 ----------
  function debugPrune() {
    let changed = false;
    for (const [k, v] of Object.entries(debug)) if (!v || !(v.until > now())) { delete debug[k]; changed = true; }
    if (changed) saveJsonSync(DEBUG_FILE, debug);
  }
  /** 这个来源现在该按什么级别上报。id：设备码或浏览器标识；user / users：它所属的账号名 */
  function cfgFor(who = {}) {
    if (!enabled) return { ...OFF };
    const keys = [who.id, who.user && 'u:' + who.user, ...(who.users || []).map((u) => 'u:' + u)].filter(Boolean);
    let best = null;
    for (const k of keys) {
      const v = own(debug, k) ? debug[k] : null;
      if (!v || !(v.until > now())) continue;
      if (!best || (v.level === 'debug' && best.level !== 'debug') || (v.live && !best.live)) best = v;
    }
    return best ? { level: best.level, live: !!best.live, until: best.until } : { level: 'info', live: false, until: 0 };
  }
  function debugList() {
    debugPrune();
    return Object.entries(debug).map(([target, v]) => ({ target, level: v.level, live: !!v.live, until: v.until })).sort((a, b) => a.until - b.until);
  }
  function debugSet(q = {}) {
    const target = String(q.target || '').trim();
    if (!/^(\d{9}|c-[\w.-]{1,40}|u:[^\s]{1,40})$/.test(target)) throw new Error('目标要填 9 位设备码、浏览器标识（c-…）或 u:账号名');
    const level = q.level === 'debug' ? 'debug' : 'info', live = truthy(q.live);
    if (level === 'info' && !live) delete debug[target]; // 调回默认 = 取消
    else debug[target] = { level, live, until: now() + clampInt(q.minutes, 1, 7 * 1440, 120) * 60e3 };
    saveJsonSync(DEBUG_FILE, debug);
    return debugList();
  }

  // ---------- 接入：网页端 / 被控端 / 服务器自己 ----------
  /** POST /api/telemetry 的请求体。ctx：{ip, user（账号名，服务器按令牌认的）, build（当前网页构建号）} */
  function ingestWeb(body, ctx = {}) {
    if (!enabled) return { ok: true, cfg: { level: 'off' } };
    body = body && typeof body === 'object' ? body : {};
    const id = cleanCid(body.cid), page = String(body.page || '').slice(0, 120);
    // 来源只认三种网页；乱填的按页面路径判断
    const src = WEB_SRC.has(body.src) ? body.src : /remote\.html/.test(page) ? 'remote' : /^\/console/.test(page) ? 'console' : 'site';
    const base = { src, id, user: ctx.user || '', ip: ctx.ip, build: ctx.build || '' };
    if (body.env && typeof body.env === 'object') noteEnv(id, body.env, { src, user: base.user, build: base.build, page });
    else touchEnv(id, base);
    const inc = body.incident && typeof body.incident === 'object' ? body.incident : null;
    ingestBatch(base, body.events, inc, { page });
    return { ok: true, cfg: cfgFor({ id, user: base.user }) };
  }
  /** 被控端经信令发来的 {type:'tele', boot?, events, incident?}。ctx：{id（设备码）, ip, build（版本号）} */
  function ingestAgent(ctx, m) {
    if (!enabled || !m || typeof m !== 'object') return;
    const base = { src: 'agent', id: ctx.id, user: '', ip: ctx.ip, build: ctx.build || '' };
    if (m.boot && typeof m.boot === 'object') {
      noteEnv(ctx.id, m.boot, { src: 'agent', build: base.build, merge: true });
      put({ ...base, lvl: 'info', ev: 'boot', d: m.boot });
    } else touchEnv(ctx.id, base);
    ingestBatch(base, m.events, m.incident && typeof m.incident === 'object' ? m.incident : null);
  }
  /** 被控端上线时的注册信息（名字、平台、版本、os、arch……）并进它的环境指纹：离线以后也查得到 */
  function noteHost(id, info, version) {
    noteEnv(id, info, { src: 'agent', build: version || '', merge: true });
  }
  /** 旧的 {type:'diag', sid, ev, d}（两端都会发）：事件名加 diag. 前缀写进同一个库 */
  function diag(ctx, m) {
    put({ src: ctx.src, id: ctx.id, user: ctx.user || '', ip: ctx.ip, build: ctx.build || '', sid: m.sid, lvl: 'debug', ev: 'diag.' + String(m.ev || ''), d: m.d });
  }
  // 服务器自己的事件里，容易被外面刷出来的（登录失败、中继拒绝）按类别限量：每类 10 分钟最多 max 条
  const rates = new Map();
  /** 服务器自己的事件。x：{sid, user, ip, rate（限量的类别名）, max} */
  function srv(ev, d, lvl = 'info', x = {}) {
    if (!enabled || readonly) return null;
    if (x.rate) {
      const r = rates.get(x.rate) || { n: 0, at: now() };
      if (now() - r.at > 600e3) Object.assign(r, { n: 0, at: now() });
      rates.set(x.rate, r);
      if (rates.size > 2000) rates.clear();
      if (++r.n > (x.max || 60)) return null;
    }
    const e = put({ src: 'srv', id: 'srv', user: x.user || '', ip: x.ip || '', build: builds().server || '', sid: x.sid, lvl, ev, d });
    if (e && e.lvl === 'error') bump(e, e.ev, safeParse(e._d), '', true);
    return e;
  }

  // ---------- 拉被控端日志 ----------
  const pulls = new Map(); // rid -> 进行中的请求
  /**
   * 向被控端要最近 n 行日志。send：把 {type:'logs', …} 发给那台设备的函数。
   * 等它用 logs-data 分块回完；超时还一行没到就报错，到了一部分就按“不完整”交出去
   */
  function logsPull(q, send, ctx = {}) {
    const device = String(q.device || '');
    const n = clampInt(q.n, 1, 5000, 500), level = cleanLvl(q.level || 'debug'), which = cleanTag(q.which || 'agent', 20) || 'agent';
    const rid = crypto.randomBytes(8).toString('hex');
    return new Promise((resolve, reject) => {
      const p = { device, lines: [], bytes: 0, truncated: false, seq: 0 };
      p.finish = (timedOut) => {
        clearTimeout(p.timer);
        pulls.delete(rid);
        if (timedOut && !p.lines.length) return reject(new Error(`设备 ${Math.round(pullTimeout / 1000)} 秒内没有回日志`));
        if (timedOut) p.truncated = true;
        // 存一份进事件库，事后还能再查。一条事件装不下几百行，按大小拆成几条
        const base = { src: 'agent', id: device, user: '', ip: ctx.ip || '', build: ctx.build || '', lvl: 'info', ev: 'log.pull' };
        let part = [], size = 0, k = 0;
        const out = () => part.length && put({ ...base, d: { rid, by: ctx.user || '', part: k++, lines: part } });
        for (const l of p.lines) {
          const len = Buffer.byteLength(l.m) + l.tgt.length + 60;
          if (size + len > 6000 && part.length) { out(); part = []; size = 0; }
          part.push(l);
          size += len;
        }
        out();
        resolve({ lines: p.lines, truncated: p.truncated });
      };
      p.timer = setTimeout(() => p.finish(true), pullTimeout);
      pulls.set(rid, p);
      try {
        send({ type: 'logs', rid, n, level, which });
      } catch (e) {
        clearTimeout(p.timer);
        pulls.delete(rid);
        reject(e);
      }
    });
  }
  /** 被控端回来的一块日志 {rid, seq, last, lines:[{t,lvl,tgt,m}]} */
  function logsData(device, m) {
    const p = pulls.get(String((m && m.rid) || ''));
    if (!p || p.device !== device) return;
    if (Number(m.seq) !== p.seq++) p.truncated = true; // 中间缺了块
    for (const l of Array.isArray(m.lines) ? m.lines : []) {
      if (!l || typeof l !== 'object') continue;
      const line = { t: Number(l.t) || 0, lvl: cleanLvl(l.lvl), tgt: String(l.tgt || '').slice(0, 80), m: scrubText(String(l.m == null ? '' : l.m).slice(0, 4000)) };
      p.bytes += line.m.length + 80;
      if (p.lines.length >= 5000 || p.bytes > 4 * 1024 * 1024) {
        p.truncated = true;
        break;
      }
      p.lines.push(line);
    }
    if (m.truncated) p.truncated = true;
    if (m.last) p.finish(false);
  }
  const scrubText = (s) => s.replace(/([?&](?:token|pass|password|secret|key)=)[^&#"'\s\\]*/gi, '$1***');

  // ---------- 索引：每天的计数 + 会话表 ----------
  // 每个日期文件记着“索引建到哪个字节了”，文件只追加，所以每次只读新增的尾巴。
  // 服务器重启后第一次查询会把范围内的文件完整过一遍（流式），之后都是增量
  const index = new Map(); // day -> { offset, events, errors, bySrc, incs:Set }
  const sess = new Map(); // sid -> 会话记录（跨天的会话也只有一条）
  let ixLock = Promise.resolve();
  function sessRec(sid, t) {
    let r = sess.get(sid);
    if (!r) sess.set(sid, (r = { sid, incs: new Set(), seen: t }));
    return r;
  }
  function indexLine(ix, line) {
    const m = HEAD_RE.exec(line);
    let t, src, id, build, sid, lvl, ev, inc, e = null;
    if (m) {
      [, t, src, id, build, sid, lvl, ev] = m;
      t = Number(t);
      const k = INC_RE.exec(line);
      inc = k ? k[1] : '';
    } else {
      e = safeParse(line);
      if (!e || typeof e !== 'object') return;
      ({ t, src, id, build, sid, lvl, ev, inc } = e);
      src = String(src || '');
      ev = String(ev || '');
    }
    ix.events++;
    bumpKey(ix.bySrc, src);
    if (lvl === 'error') ix.errors++;
    if (inc) ix.incs.add(inc);
    if (!sid) return;
    const r = sessRec(sid, t);
    if (inc) r.incs.add(inc);
    if ((src === 'remote' || src === 'console') && !r.ctlBuild) {
      r.ctlBuild = build;
      r.ctlId = id;
    }
    if (!SESS_EV.test(ev)) return;
    if (!e) e = safeParse(line);
    if (e && typeof e === 'object') applySess(r, e);
  }
  async function scanDay(day) {
    const file = fileOf(day);
    let size;
    try {
      size = (await fsp.stat(file)).size;
    } catch {
      index.delete(day);
      return;
    }
    let ix = index.get(day);
    if (!ix || size < ix.offset) index.set(day, (ix = { offset: 0, events: 0, errors: 0, bySrc: {}, incs: new Set() }));
    if (size === ix.offset) return;
    for await (const { lines, next } of chunksForward(file, ix.offset, size)) {
      for (const l of lines) indexLine(ix, l);
      ix.offset = next;
    }
  }
  /** 把最近 days 天（含今天）的索引补到最新 */
  function ensureIndex(days) {
    const run = async () => {
      await settle();
      const first = dayOf(dayStart(now(), days - 1));
      for (const day of listDays()) if (day >= first) await scanDay(day);
    };
    ixLock = ixLock.then(run, run);
    return ixLock;
  }

  // ---------- 查询 ----------
  function filterOf(q) {
    const s = (v) => (v == null ? '' : String(v));
    const src = s(q.src), id = s(q.id), user = s(q.user), sid = s(q.sid), ev = s(q.ev).toLowerCase(), inc = s(q.inc), text = s(q.q).toLowerCase();
    const min = (typeof q.lvl === 'string' && LEVELS[q.lvl]) || 0;
    // 先用子串粗筛（比解析 JSON 便宜一个量级），过了的再解析后精确比对
    const pres = [];
    if (src) pres.push('"src":"' + src + '"');
    if (sid) pres.push('"sid":"' + sid);
    if (inc) pres.push('"inc":"' + inc + '"');
    if (ev) pres.push('"ev":"' + ev);
    if (id) pres.push(id);
    if (user) pres.push('"user":' + JSON.stringify(user));
    return {
      pre(line) {
        for (const p of pres) if (!line.includes(p)) return false;
        if (min === 3 && !line.includes('"lvl":"error"')) return false;
        if (min === 2 && !line.includes('"lvl":"error"') && !line.includes('"lvl":"warn"')) return false;
        return !text || line.toLowerCase().includes(text);
      },
      test(e) {
        if (!e || typeof e !== 'object') return false;
        if (src && e.src !== src) return false;
        if (sid && !String(e.sid || '').startsWith(sid)) return false;
        if (inc && e.inc !== inc) return false;
        if (ev && !String(e.ev || '').startsWith(ev)) return false;
        // 服务器自己的事件（上下线、会话开始）里设备码在 d.dev：按设备码查时一并带出来
        if (id && e.id !== id && !(e.src === 'srv' && e.d && e.d.dev === id)) return false;
        if (user && e.user !== user) return false;
        return (LEVELS[e.lvl] || 0) >= min;
      },
    };
  }
  /** 事件查询，时间倒序。from / to 可以是毫秒、相对时间（2h）、日期；days 表示最近几天（含今天） */
  async function events(q = {}) {
    await settle();
    const limit = clampInt(q.limit, 1, 2000, 200);
    const t1 = parseTime(q.to, now());
    let t0 = parseTime(q.from, now());
    if (t0 == null) t0 = q.days ? dayStart(now(), clampInt(q.days, 1, 3650, 3) - 1) : 0;
    const f = filterOf(q), out = [];
    const lastDay = t1 == null ? '9999' : dayOf(t1), firstDay = t0 ? dayOf(t0) : '';
    for (const day of listDays().reverse()) {
      if (day > lastDay) continue;
      if (day < firstDay) break;
      for await (const lines of chunksReverse(fileOf(day))) {
        for (const line of lines) {
          if (!f.pre(line)) continue;
          const e = safeParse(line);
          if (!e) continue;
          if (t1 != null && e.t > t1) continue;
          if (e.t < t0) return out; // 文件按时间追加：再往前只会更早
          if (!f.test(e)) continue;
          out.push(e);
          if (out.length >= limit) return out;
        }
      }
    }
    return out;
  }
  function sessionList(days, q = {}) {
    const since = dayStart(now(), days - 1);
    const dev = String(q.device || ''), user = String(q.user || '');
    const out = [];
    for (const r of sess.values()) {
      if (!r.t || r.t < since) continue;
      if (dev && r.device !== dev && !(r.deviceName || '').includes(dev)) continue;
      if (user && r.user !== user) continue;
      if (truthy(q.bad) && !sessBad(r)) continue;
      out.push(publicSess(r));
    }
    return out.sort((a, b) => b.t - a.t);
  }
  /** 会话列表（由服务器的 sess.start / sess.end 和两端的摘要事件拼出来），时间倒序 */
  async function sessions(q = {}) {
    const days = clampInt(q.days, 1, 365, 3);
    await ensureIndex(days);
    return sessionList(days, q).slice(0, clampInt(q.limit, 1, 5000, 1000));
  }
  /** 一次会话的三端合并时间线。sid 可以只给开头几位 */
  async function session(q = {}) {
    const want = cleanTag(q.sid, 64);
    if (want.length < 4) throw new Error('sid 至少给前 4 位');
    await ensureIndex(keepDays + 1);
    let rec = sess.get(want);
    if (!rec) {
      const hits = [...sess.values()].filter((r) => r.sid.startsWith(want));
      if (hits.length > 1 && hits.filter((r) => r.t).length !== 1) throw new Error(`有 ${hits.length} 个会话以 ${want} 开头，多给几位`);
      rec = hits.find((r) => r.t) || hits[0];
    }
    if (!rec) throw new Error('没有这个会话的记录（可能已经过了保留期）');
    const sid = rec.sid, t0 = rec.t || rec.seen || 0, t1 = rec.endT || 0;
    // 两端没带 sid 的事件（被控端的日志行、网页端会话建立前后的报错）：发生在会话时间段里的也并进来
    const near = new Set([rec.device, rec.ctlId].filter(Boolean));
    const firstDay = t0 ? dayOf(t0 - 60e3) : '', lastDay = t1 ? dayOf(t1 + 3600e3) : '9999';
    const got = [];
    for (const day of listDays()) {
      if (day < firstDay || day > lastDay) continue;
      for await (const { lines } of chunksForward(fileOf(day), 0, Infinity)) {
        for (const line of lines) {
          const m = HEAD_RE.exec(line);
          if (m ? (m[5] ? m[5] !== sid : !near.has(m[3])) : !line.includes(sid)) continue;
          const e = safeParse(line);
          if (!e || (e.sid ? e.sid !== sid : !near.has(e.id))) continue;
          got.push(e);
        }
      }
    }
    // 各来源的时钟不一定准：同一来源里，“服务器收到的时间 − 它自己的时间”的最小值最接近真实时差
    // （上传只会晚、不会早），用它把各端的时间换算到服务器的钟上再合并
    const off = new Map();
    for (const e of got) {
      if (e.ct == null) continue;
      const k = e.src + '|' + e.id, v = e.t - e.ct;
      if (!off.has(k) || v < off.get(k)) off.set(k, v);
    }
    const seen = new Set();
    let list = [];
    for (const e of got) {
      e.at = e.ct == null ? e.t : e.ct + off.get(e.src + '|' + e.id);
      if (!e.sid && (e.at < t0 - 10e3 || e.at > (t1 || now()) + 10e3)) continue;
      // 事故会把环形缓冲整包再传一遍：同一条只留一份
      const k = e.ct == null ? '' : `${e.src}|${e.id}|${e.ct}|${e.ev}|${JSON.stringify(e.d).length}`;
      if (k && seen.has(k)) {
        continue;
      }
      if (k) seen.add(k);
      list.push(e);
    }
    list = list.map((e, i) => [e, i]).sort((a, b) => a[0].at - b[0].at || a[1] - b[1]).map((x) => x[0]);
    const total = list.length;
    if (total > 2000) list = [...list.slice(0, 500), ...list.slice(-1500)]; // 太长：留开头和结尾（出事多在结尾）
    return { session: publicSess(rec), events: list, total, truncated: total > 2000 };
  }
  async function overview(q = {}) {
    const days = clampInt(q.days, 1, 365, 3);
    await ensureIndex(days);
    const daily = [], bySrc = {}, totals = { events: 0, errors: 0, incidents: 0, sessions: 0 };
    for (let i = days - 1; i >= 0; i--) {
      const day = dayOf(dayStart(now(), i)), ix = index.get(day);
      const row = { day, events: ix ? ix.events : 0, errors: ix ? ix.errors : 0, incidents: ix ? ix.incs.size : 0 };
      daily.push(row);
      totals.events += row.events;
      totals.errors += row.errors;
      totals.incidents += row.incidents;
      if (ix) for (const [k, v] of Object.entries(ix.bySrc)) bySrc[k] = (bySrc[k] || 0) + v;
    }
    const ss = sessionList(days), done = ss.filter((s) => typeof s.dur === 'number');
    totals.sessions = ss.length;
    return {
      builds: builds(), totals, bySrc,
      issuesOpen: Object.values(store.issues).filter((x) => x.status !== 'resolved').length,
      daily,
      sessions: { total: ss.length, failed: ss.filter((s) => s.bad).length, relay: ss.filter((s) => s.path === 'relay').length, avgDur: done.length ? Math.round(done.reduce((a, s) => a + s.dur, 0) / done.length) : 0 },
      // 规格之外：存储状态（磁盘占用、被上限丢掉的条数）
      store: { enabled, bytes: totalBytes, maxBytes, dropped, full, days: keepDays },
    };
  }
  /** 问题列表（按最后出现时间倒序）。status 不给 = open；'all' = 全部 */
  function issuesList(q = {}) {
    const status = q.status === undefined || q.status === null ? 'open' : String(q.status);
    const since = dayStart(now(), clampInt(q.days, 1, 3650, 14) - 1);
    return Object.values(store.issues)
      .filter((x) => x.last >= since && (!status || status === 'all' || x.status === status))
      .sort((a, b) => b.last - a.last)
      .map((x) => {
        const n = Object.keys(x.ids || {}).length;
        // 列表里不带 sample；ids 给数量（详情里才是完整的表）
        return { key: x.key, src: x.src, title: x.title, first: x.first, last: x.last, count: x.count, builds: x.builds, ids: n, idCount: n, envs: x.envs, lastInc: x.lastInc, status: x.status, note: x.note || '', reopened: !!x.reopened };
      });
  }
  /** 一个问题的详情：归并记录、它名下的事故、最近一次事故的事件（按发生顺序，最多 400 条） */
  async function issue(q = {}) {
    const it = own(store.issues, String(q.key || '')) ? store.issues[q.key] : null;
    if (!it) throw new Error('没有这个问题');
    const incidents = store.incidents.filter((x) => x.key === it.key).slice(-100).reverse()
      .map((x) => ({ inc: x.inc, t: x.t, id: x.id, user: x.user, build: x.build, env: x.env, trigger: x.trigger, note: x.note, page: x.page, n: x.n }));
    let evs = [];
    const last = incidents.find((x) => x.inc === it.lastInc) || incidents[0];
    if (last) {
      await settle();
      const pre = '"inc":"' + last.inc + '"';
      // 一次事故的事件是同一批写下的，都在它那天的文件里（赶上跨零点就再看后一天）
      for (const day of [dayOf(last.t), dayOf(last.t + 60e3)].filter((d, i, a) => a.indexOf(d) === i)) {
        for await (const { lines } of chunksForward(fileOf(day), 0, Infinity)) {
          for (const line of lines) {
            if (!line.includes(pre)) continue;
            const e = safeParse(line);
            if (e && e.inc === last.inc) evs.push(e);
          }
        }
      }
      evs = evs.slice(-400);
    }
    return { issue: it, incidents, events: evs };
  }
  function issueSet(q = {}) {
    const it = own(store.issues, String(q.key || '')) ? store.issues[q.key] : null;
    if (!it) throw new Error('没有这个问题');
    if (q.status !== undefined) {
      if (q.status !== 'open' && q.status !== 'resolved') throw new Error('状态只能是 open 或 resolved');
      it.status = q.status;
      if (q.status === 'resolved') delete it.reopened;
    }
    if (q.note !== undefined) it.note = String(q.note || '').slice(0, 500);
    dirty.issues = true;
    return it;
  }
  /** 不带 id：所有来源的一览；带 id：那个来源完整的环境指纹 */
  function envGet(q = {}) {
    if (q.id) {
      const id = String(q.id);
      if (!own(envs, id)) throw new Error('没有这个来源的环境记录');
      return { id, ...envs[id], summary: envLine(id) };
    }
    return Object.entries(envs).map(([id, r]) => ({ id, src: r.src || '', user: r.user || '', last: r.last, build: r.build || '', summary: envSummary(r.env, r.src) })).sort((a, b) => b.last - a.last);
  }
  /** 只读查询的统一入口：管理员 RPC（tele-<name>）、HTTP（/api/telemetry/<name>）、sdlog 本地模式都走这里 */
  async function query(name, q = {}) {
    switch (name) {
      case 'overview': return overview(q);
      case 'issues': return issuesList(q);
      case 'issue': return issue(q);
      case 'events': return events(q);
      case 'sessions': return sessions(q);
      case 'session': return session(q);
      case 'env': return envGet(q);
      default: {
        const e = new Error('没有这个查询');
        e.code = 'unknown';
        throw e;
      }
    }
  }

  // ---------- 生命周期 ----------
  const timers = [];
  if (!readonly && enabled) {
    cleanup();
    if (opts.timers !== false) {
      timers.push(setInterval(flush, 2000), setInterval(() => saveDirty(false), 5000), setInterval(cleanup, 600e3));
      for (const t of timers) t.unref();
    }
  }
  /** 进程要退出了：把内存里的都同步写下去 */
  function close() {
    for (const t of timers.splice(0)) clearInterval(t);
    for (const p of pulls.values()) clearTimeout(p.timer);
    pulls.clear();
    flushSync();
    saveDirty(true);
  }

  return {
    dir, enabled, put, srv, diag, ingestWeb, ingestAgent, noteHost, noteEnv, cfgFor, debugSet, debugList, logsPull, logsData,
    query, overview, issues: issuesList, issue, issueSet, events, sessions, session, env: envGet,
    envOf: (id) => (own(envs, id) ? envs[id] : null),
    flush, flushSync, settle, saveDirty, cleanup, close,
    /** 当天的事件文件（sdlog tail 用） */
    fileOf, today: () => dayOf(now()),
  };
}

module.exports = { createTelemetry, hashFiles, parseTime, normalizeMsg, issueKey, envSummary, uaSummary, dayOf, LEVELS };
