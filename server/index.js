'use strict';
// SuperDesk 服务端：账号与设备授权 + 设备信令 + 内置 TURN 中继 + SSH 网关 + 隧道中继 + 托管网页控制端
const http = require('http');
const https = require('https');
const fs = require('fs');
const path = require('path');
const os = require('os');
const crypto = require('crypto');
const dns = require('dns').promises;
const net = require('net');
const zlib = require('zlib');
const { WebSocketServer } = require('ws');
const turncred = require('./turncred');
const planMod = require('./plans');
const { Client: SSHClient } = require('ssh2');
const { createTelemetry, hashFiles } = require('./telemetry');

const ROOT = path.join(__dirname, '..');
const WEB = path.join(ROOT, 'web');
// 运行数据（config.json、data.json、audit.log、wallpapers、telemetry）默认放在 server/ 里。
// 本地联调和测试时用环境变量指到别处，不碰真实数据
const DATA_DIR = process.env.SUPERDESK_DATA_DIR ? path.resolve(process.env.SUPERDESK_DATA_DIR) : __dirname;
if (DATA_DIR !== __dirname) fs.mkdirSync(DATA_DIR, { recursive: true, mode: 0o700 });
const CONFIG_FILE = path.join(DATA_DIR, 'config.json');
const DATA_FILE = path.join(DATA_DIR, 'data.json');
const RELEASES = process.env.SUPERDESK_RELEASES_DIR ? path.resolve(process.env.SUPERDESK_RELEASES_DIR) : path.join(ROOT, 'releases');

// ---------- 配置 ----------
const defaults = {
  port: 8765,
  publicHost: 'your-domain.example.com', // 对外域名（DDNS），用于 TURN 地址
  tls: { cert: '', key: '' }, // 填证书路径即启用 HTTPS
  // extraStun：额外下发给两端的公共 STUN。服务器在路由器后面、且路由器会改写端口转发流量的来源地址时，
  // 自带的 STUN 看到的全是内网地址，给不出公网地址，点对点就打不通；公共 STUN 能补上这一环。设为 [] 可关闭。
  // 只能用国内的：开着分流代理的电脑会把发往境外地址的 UDP 送去境外节点，用境外 STUN 会让它把“代理节点上的地址”
  // 通报给对方，画面就绕到境外再回来（往返半秒、大量丢包），而界面上仍显示“直连”
  // v6Stun：IPv6 打洞用的公共 STUN（同样只用国内的）。浏览器把自己的 IPv6 地址藏成 xxx.local，对方解析不了，
  // 只有经 IPv6 STUN 拿到“反射地址”（就是它真实的公网 IPv6）通报给对方，两边才能对着对方的 IPv6 同时发包、穿过光猫的防火墙。
  // 国内目前只找到芒果 TV 这一家有 IPv6 的。设为 [] 可关闭
  // 中继凭证是短期的（docs/protocol.md 第 5 节，和 coturn 的 use-auth-secret 同一格式）：
  // secret：签凭证的共享密钥，留空则自动生成并存在 data.json；要让另外架的 coturn 认这里发的凭证，两边填同一个。
  // credTtl：发给控制端的凭证有效秒数（在线的会定期换新）；被控端的用 hostCredTtl（借桥上线的老版本不接收换新）。
  // extra：额外下发的中继地址，如 ["turn:relay.example.com:3478?transport=udp"]，那台中继要配同一个 secret；内置中继关掉时也照发
  turn: { enabled: true, port: 3478, minPort: 49160, maxPort: 49200, externalIp: '', extraStun: ['stun.chat.bilibili.com:3478', 'stun.hitv.com:3478'], v6Stun: ['stun.hitv.com:3478'], secret: '', credTtl: 86400, hostCredTtl: 30 * 86400, extra: [] },
  // 免登录入口（docs/protocol.md 第 4.1 节）：guest 开了以后，没有账号的控制端也能凭 设备码 + 那台设备的验证码 / 固定密码 来连
  // （只给找设备、转交握手和 STUN，不给中继、设备列表这些账号下的东西）。默认关：私有部署不对陌生人开放。
  // host：被控端不带接入密钥也能挂上来（默认开：装客户端只用填服务器地址）。设成 false 就只认带对了接入密钥的，
  // 适合只给自己人用、不想让外人挂设备的私有部署。接入密钥从来不是访问设备的凭据——连设备靠的是设备自己的验证码 / 固定密码。
  // hostPerIp：没带（对）密钥的设备，同一个来源地址最多同时在线几台、每天最多新登记几个设备码；带对密钥的不受限
  // publishKey：把被控端接入密钥写进 /.well-known/superdesk（host 关着时，别人的客户端填了地址就能把设备挂到这里来）
  // ask：免登录的控制端能不能“请对方同意”（规范 3.5）。默认不能：没有账号的人只凭设备码就能让别人的电脑弹窗，
  // 骚扰的成本太低；登录的账号不受这一项管
  open: { guest: false, host: true, hostPerIp: 30, publishKey: false, ask: false },
  ssh: { allowHosts: [] }, // 为空表示不限制；否则只允许连接列表内主机
  // 飞行记录仪（三端自动上报的诊断数据，落在 <数据目录>/telemetry/）：保留天数、整个目录的大小上限。enabled:false 整个关掉
  telemetry: { enabled: true, days: 14, maxMB: 512 },
  // 组网（docs/protocol.md 第 9 节）：虚拟 IP 从这个网段里分，只认 /16 ～ /24
  net: { cidr: '10.126.0.0/16' },
  // 反向代理（server/proxy.js）：把内网里别的网页服务挂到这个端口上，按域名或路径前缀分。例：
  // [{ "host": "t3.example.com", "target": "http://192.168.3.105:3773" }]；默认只有管理员登录后能打开（"auth": "admin"）。改了几秒内生效，不用重启
  proxy: [],
  // 会议（server/meet.js，docs/protocol.md 第 10 节）：要另装可选依赖 mediasoup（npm install mediasoup，Node 22 以上）。
  // port：转发端口，UDP + TCP 都要从路由器转发进来；maxPeers：一个房间最多几人；announcedIp：对外公布的地址，留空用和中继同一个
  // record：会议录制（server/record.js，docs/protocol.md 10.9），要另装 FFmpeg，没装就没有录制、其余照常。
  // keepDays：录像默认保留几天；dir：录像放哪（留空是数据目录下的 recordings/）；其余选项见 record.js 的 DEFAULTS
  meet: { enabled: true, port: 8770, announcedIp: '', maxPeers: 16, maxRooms: 50, maxUpKbps: 6000, workers: 1, record: { enabled: true, keepDays: 30, dir: '' } },
};
let config = defaults;
if (fs.existsSync(CONFIG_FILE)) {
  const user = JSON.parse(fs.readFileSync(CONFIG_FILE, 'utf8'));
  config = {
    ...defaults,
    ...user,
    tls: { ...defaults.tls, ...user.tls },
    turn: { ...defaults.turn, ...user.turn },
    open: { ...defaults.open, ...user.open },
    ssh: { ...defaults.ssh, ...user.ssh },
    telemetry: { ...defaults.telemetry, ...user.telemetry },
    net: { ...defaults.net, ...user.net },
    meet: { ...defaults.meet, ...user.meet },
  };
} else {
  fs.writeFileSync(CONFIG_FILE, JSON.stringify(defaults, null, 2));
}
if (process.env.SUPERDESK_PORT) config = { ...config, port: Number(process.env.SUPERDESK_PORT) || config.port };

// ---------- 持久化密钥 ----------
const rand = (n) => crypto.randomBytes(n).toString('base64url');
const sha256 = (s) => crypto.createHash('sha256').update(s).digest('hex');
const hashPw = (pw, salt) => crypto.scryptSync(pw, salt, 32).toString('hex');
const saveData = () => fs.writeFileSync(DATA_FILE, JSON.stringify(data, null, 2), { mode: 0o600 });

let data;
if (fs.existsSync(DATA_FILE)) {
  data = JSON.parse(fs.readFileSync(DATA_FILE, 'utf8'));
} else {
  const initial = rand(9);
  const salt = rand(12);
  data = { salt, passwordHash: hashPw(initial, salt), secret: rand(32), hostKey: rand(18) };
  saveData();
  console.log('================ 首次启动 ================');
  console.log('网页登录初始密码 :', initial);
  console.log('被控端接入密钥   :', data.hostKey);
  console.log('修改密码: npm run set-password -- <新密码>');
  console.log('==========================================');
}

const pwArg = process.argv.indexOf('--set-password');
if (pwArg !== -1) {
  const pw = process.argv[pwArg + 1];
  if (!pw || pw.length < 8) {
    console.error('密码至少 8 位');
    process.exit(1);
  }
  data.salt = rand(12);
  data.passwordHash = hashPw(pw, data.salt);
  data.secret = rand(32); // 使旧登录全部失效
  // 有了账号体系后，这条命令改的是第一个管理员的密码（忘记密码时的后门只能在服务器本机执行）
  const admin = (data.users || []).find((u) => u.role === 'admin');
  if (admin) Object.assign(admin, { salt: data.salt, hash: data.passwordHash, disabled: false, ver: (admin.ver || 0) + 1 });
  saveData();
  console.log(`管理员${admin ? ' ' + admin.name : ''} 的密码已更新，所有已登录会话失效`);
  process.exit(0);
}
if (process.argv.includes('--show-host-key')) {
  console.log(data.hostKey);
  process.exit(0);
}

// ---------- 鉴权 ----------
const TOKEN_TTL = 30 * 24 * 3600 * 1000;
const sign = (s) => crypto.createHmac('sha256', data.secret).update(s).digest('base64url');
const safeEq = (a, b) => {
  const x = Buffer.from(String(a));
  const y = Buffer.from(String(b));
  return x.length === y.length && crypto.timingSafeEqual(x, y);
};

// ---------- 账号 ----------
// 两种角色：admin 管理员（看得到全部设备，能管账号和设备授权）；user 普通用户（只看得到分配给自己的设备）。
// 升级前只有一个访问密码：把它变成名为 admin 的管理员账号，原密码继续可用
if (!data.users) {
  data.users = [{ id: 'u1', name: 'admin', salt: data.salt, hash: data.passwordHash, role: 'admin', ver: 0, created: Date.now() }];
  saveData();
}
data.userdata = data.userdata || {};
// 访问密码不再存在服务器上（所有连接都要设备的验证码 / 固定密码，由控制端本机记住）：
// 设备簿里以前同步上来的密码，启动时清掉
const stripPass = (book) => {
  if (!book || typeof book !== 'object' || Array.isArray(book)) return book;
  const out = {};
  for (const [id, e] of Object.entries(book)) {
    if (e && typeof e === 'object' && !Array.isArray(e) && 'pass' in e) { const { pass, ...rest } = e; out[id] = rest; } else out[id] = e;
  }
  return out;
};
{
  let dirty = false;
  for (const ud of Object.values(data.userdata)) {
    if (ud && ud.book && Object.values(ud.book).some((e) => e && typeof e === 'object' && 'pass' in e)) { ud.book = stripPass(ud.book); dirty = true; }
  }
  if (dirty) saveData();
}
data.devices = data.devices || {};
data.invites = data.invites || [];
// 跨账号组网（协议 9.1）：{ id, a: 发邀请的账号, b: 被邀请的账号, on: 对方接受了没有, t }
data.meshLinks = data.meshLinks || [];
// 存下来的会议（预约的、个人会议室）：server/meet.js 管
data.meetings = Array.isArray(data.meetings) ? data.meetings : [];
// 档位模板（server/plans.js）：演示站用，不接支付。用量每 30 秒落一次盘
const plans = planMod.create(data, saveData);
setInterval(() => plans.flush(), 30e3).unref();
// 0.10 起“谁的设备”按账号归属算：在哪个账号下登录了客户端，这台设备就归谁。
// 升级前没分配给任何人的设备只有管理员看得到——一次性把它们记到管理员名下，升级后列表不至于空掉
if (!data.ownersMigrated) {
  const admins = data.users.filter((u) => u.role === 'admin').map((u) => u.id);
  for (const d of Object.values(data.devices)) if (!(d.owners || []).length) d.owners = [...admins];
  data.ownersMigrated = true;
  saveData();
}
// 0.10.0 升级时曾把所有没归属的设备都记到管理员名下，结果“同账号的设备”里出现了一堆并没有登录过这个账号的电脑。
// 这里撤销：清空归属，真正登录了账号的客户端下次连上服务器时会自己重新登记
if (!data.ownersReset011) {
  for (const d of Object.values(data.devices)) d.owners = [];
  data.ownersReset011 = true;
  saveData();
}
/** 这个账号的设备簿：备注名、分组标记、最近连接、记住的访问密码。key 是设备码 */
const bookOf = (u) => ((data.userdata[u.id] || {}).book) || {};
const isOwner = (u, deviceId) => !!u && ((data.devices[deviceId] || {}).owners || []).includes(u.id);
/** 0.10 之前的被控端不会校验访问密码，不能让它接受“凭设备码访问” */
const verAtLeast = (v, major, minor, patch = 0) => {
  const p = String(v || '').split('.').map(Number);
  return p[0] > major || (p[0] === major && ((p[1] || 0) > minor || ((p[1] || 0) === minor && (p[2] || 0) >= patch)));
};
const userByName = (n) => data.users.find((u) => u.name.toLowerCase() === String(n || '').trim().toLowerCase());
const publicUser = (u) => ({ id: u.id, name: u.name, role: u.role, disabled: !!u.disabled, created: u.created, plan: u.plan || '', planUntil: u.planUntil || 0 });
// 令牌：到期时间.账号.密码版本.签名。改密码或停用账号后，旧令牌立刻失效
const makeToken = (u) => {
  const body = `${Date.now() + TOKEN_TTL}.${u.id}.${u.ver || 0}`;
  return `${body}.${sign(body)}`;
};
/** 校验令牌，返回账号；无效返回 null */
const checkToken = (t) => {
  if (typeof t !== 'string') return null;
  const p = t.split('.');
  if (p.length === 2) {
    // 升级前签发的旧令牌：当作第一个管理员
    const ok = safeEq(p[1], sign(p[0])) && Number(p[0]) > Date.now();
    return (ok && data.users.find((u) => u.role === 'admin' && !u.disabled)) || null;
  }
  if (p.length !== 4) return null;
  const body = p.slice(0, 3).join('.');
  if (!safeEq(p[3], sign(body)) || Number(p[0]) <= Date.now()) return null;
  const u = data.users.find((x) => x.id === p[1]);
  return u && !u.disabled && String(u.ver || 0) === p[2] ? u : null;
};
/** 这个账号能不能看到 / 控制这台设备 */
const canAccess = (u, deviceId) => !!u && (u.role === 'admin' || ((data.devices[deviceId] || {}).owners || []).includes(u.id));

// ---------- 操作记录 ----------
const AUDIT_FILE = path.join(DATA_DIR, 'audit.log');
const auditRing = [];
try {
  auditRing.push(...fs.readFileSync(AUDIT_FILE, 'utf8').trim().split('\n').slice(-500).map((l) => JSON.parse(l)));
} catch {}
function audit(user, action, detail, ip) {
  const e = { ts: Date.now(), user: user ? user.name : '-', action, detail: detail || '', ip: String(ip || '').replace(/^::ffff:/, '') };
  auditRing.push(e);
  if (auditRing.length > 500) auditRing.shift();
  fs.appendFile(AUDIT_FILE, JSON.stringify(e) + '\n', { mode: 0o600 }, () => {});
}

// 登录限速：同一 IP 连续失败 5 次锁 15 分钟
const fails = new Map();
const ipOf = (req) => req.socket.remoteAddress || '?';
const locked = (ip) => {
  const f = fails.get(ip);
  return f && f.count >= 5 && Date.now() - f.last < 15 * 60 * 1000;
};
const noteFail = (ip) => {
  const f = fails.get(ip) || { count: 0, last: 0 };
  if (Date.now() - f.last > 15 * 60 * 1000) f.count = 0;
  f.count++;
  f.last = Date.now();
  fails.set(ip, f);
};

// 当前发布的最新客户端版本。每 20 秒看一眼 releases/latest.json，变了就通知所有在线的被控端立刻去升级，
// 不用等它们各自的定时检查
let latestVersion = '';
function readLatest() {
  try {
    const v = String(JSON.parse(fs.readFileSync(path.join(RELEASES, 'latest.json'), 'utf8')).version || '');
    if (v && v !== latestVersion) {
      const first = !latestVersion;
      latestVersion = v;
      if (!first) {
        console.log(`[发布] 新版本 ${v}，通知 ${hosts.size} 台在线设备`);
        hosts.forEach((h) => tx(h.ws, { type: 'update', version: v }));
      }
    }
  } catch {}
}
setInterval(readLatest, 20000);
readLatest(); // 第一次读只是记下当前版本（不通知谁），放在这里：下面的构建号和启动记录要用到

// ---------- 飞行记录仪 ----------
// 三端（网页、被控端、服务器自己）常开上报的诊断事件。存储、归并、查询都在 telemetry.js，这里只接线。
// 以前的“诊断模式”文件（server/diag/）不再写：同样的事件现在进这个库，事件名加 diag. 前缀
// 构建号：网页的 = web/ 下全部 .js / .html / .css 内容的指纹（含 console/ 的构建产物），服务器的 = server/*.js 的指纹。
// 查问题时据此分清“出错的那一刻对方跑的是哪一版”
const BUILD_EXTS = ['.js', '.html', '.css'];
const serverBuild = 's-' + hashFiles(__dirname, ['.js'], false).hash;
let webStamp = '', webBuild = 'w-0000000';
function refreshWebBuild() {
  try {
    // 先只看文件数、修改时间、总大小，变了才重读内容
    const stamp = hashFiles(WEB, BUILD_EXTS, true, true).stamp;
    if (stamp === webStamp) return;
    const r = hashFiles(WEB, BUILD_EXTS, true);
    webStamp = r.stamp;
    webBuild = 'w-' + r.hash;
  } catch {}
}
refreshWebBuild();
setInterval(refreshWebBuild, 60000).unref();
const tele = createTelemetry({
  dir: path.join(DATA_DIR, 'telemetry'),
  enabled: config.telemetry.enabled !== false,
  days: config.telemetry.days,
  maxMB: config.telemetry.maxMB,
  builds: () => ({ web: webBuild, server: serverBuild, latest: latestVersion }),
});
const errText = (e) => ({ msg: String((e && e.message) || e).slice(0, 500), stack: String((e && e.stack) || '').slice(0, 3000) });
// 服务器自己出的事也要留下记录。未捕获的异常：同步写完再退出（和以前一样会退出，由容器拉起来）；
// 没人接的 Promise 拒绝：只记录、不退出
process.on('uncaughtException', (e) => {
  try {
    console.error('[崩溃] 未捕获的异常：', e);
    tele.srv('srv.crash', { kind: 'uncaughtException', ...errText(e) }, 'error');
    tele.close();
  } catch {}
  process.exit(1);
});
process.on('unhandledRejection', (e) => {
  try {
    console.error('[异常] 没有处理的 Promise 拒绝：', e);
    tele.srv('srv.crash', { kind: 'unhandledRejection', ...errText(e) }, 'error', { rate: 'rejection', max: 30 });
    tele.flushSync();
  } catch {}
});
process.on('exit', () => {
  try { tele.close(); } catch {}
});
// 正常停止（Ctrl+C、docker stop）：走一遍 exit，把还在内存里的记录写下去
for (const sig of ['SIGINT', 'SIGTERM']) process.on(sig, () => process.exit(0));
const teleQuota = new Map(); // 来源地址 -> { bytes, at }：网页端上报的流量限额
setInterval(() => {
  for (const [k, q] of teleQuota) if (Date.now() - q.at > 600e3) teleQuota.delete(k);
}, 600e3).unref();
const bearer = (req) => checkToken((/^Bearer\s+(\S+)$/i.exec(String(req.headers.authorization || '')) || [])[1]);
/** 按当前的远程调级设置，给这台在线的被控端推一次（设置没变就不推）。只有报了 tele1 能力的新版本才认识这条消息 */
function pushTeleCfg(h) {
  if (!h.info.caps.includes('tele1')) return;
  const cfg = tele.cfgFor({ id: h.info.id, users: ownerNames(h.info.id) });
  const key = JSON.stringify(cfg);
  if (h.teleCfg === key) return;
  h.teleCfg = key;
  tx(h.ws, { type: 'debug', ...cfg });
}
const ownerNames = (id) => ((data.devices[id] || {}).owners || []).map((o) => (data.users.find((x) => x.id === o) || {}).name).filter(Boolean);

const speedQuota = new Map(); // 来源地址 -> { bytes, at }：测速流量限额

// ---------- 反向代理 ----------
const createProxy = require('./proxy');
let proxyRules = createProxy.parseRules(config.proxy, console.warn);
const proxyBrief = () => proxyRules.map((r) => `${r.host || r.path} → ${r.target.origin}（${r.auth === 'none' ? '不拦' : r.auth === 'user' ? '登录可用' : '仅管理员'}）`).join('，');
if (proxyRules.length) console.log('[反代]', proxyBrief());
// config.json 里的 proxy 改了就重新读（只这一项；别的配置仍然要重启）
fs.watchFile(CONFIG_FILE, { interval: 3000 }, () => {
  try {
    proxyRules = createProxy.parseRules(JSON.parse(fs.readFileSync(CONFIG_FILE, 'utf8')).proxy, console.warn);
    console.log('[反代] 规则已更新：', proxyBrief() || '（没有）');
  } catch (e) { console.warn('[反代] config.json 读不了，规则保持原样：', e.message); }
}).unref();
const proxy = createProxy({
  rules: () => proxyRules,
  checkToken, makeToken, locked, noteFail, ipOf, audit, tele,
  clearFail: (ip) => fails.delete(ip),
  login: (name, pw) => {
    const u = userByName(name);
    return u && !u.disabled && typeof pw === 'string' && pw.length <= 200 && safeEq(hashPw(pw, u.salt), u.hash) ? u : null;
  },
  hasTls: () => !!secureServer,
});

// ---------- HTTP ----------
const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.webmanifest': 'application/manifest+json',
  '.woff2': 'font/woff2',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.webp': 'image/webp',
  '.gif': 'image/gif',
  '.ico': 'image/x-icon',
  '.txt': 'text/plain; charset=utf-8',
  '.map': 'application/json',
  '.mp4': 'video/mp4',
  // 网页端的软件解码器（web/sddec.wasm）：类型对了浏览器才能边下边编译
  '.wasm': 'application/wasm',
};
// 这些类型压缩后小得多（脚本、样式能到三分之一以下）；图片、视频、字体本身已经压过，不再压
const GZIP_EXT = new Set(['.html', '.js', '.css', '.json', '.svg', '.webmanifest', '.txt', '.map', '.wasm']);
const gzCache = new Map(); // ETag -> 压好的内容。内容变了 ETag 跟着变，旧的按先进先出淘汰
let gzBytes = 0;
function gzipped(etag, buf) {
  let z = gzCache.get(etag);
  if (z) return z;
  z = zlib.gzipSync(buf, { level: 6 });
  gzCache.set(etag, z);
  gzBytes += z.length;
  for (const [k, v] of gzCache) {
    if (gzCache.size <= 300 && gzBytes <= 48 * 1024 * 1024) break;
    gzCache.delete(k);
    gzBytes -= v.length;
  }
  return z;
}
const VENDOR = {
  '/vendor/xterm.js': 'node_modules/@xterm/xterm/lib/xterm.js',
  '/vendor/xterm.css': 'node_modules/@xterm/xterm/css/xterm.css',
  '/vendor/addon-fit.js': 'node_modules/@xterm/addon-fit/lib/addon-fit.js',
};

/** http → https 换址交接的密文（见 /api/handoff）：取件码 → { d, ip, at } */
const handoffs = new Map();

function readBody(req, limit = 4096) {
  return new Promise((resolve, reject) => {
    let buf = '';
    req.on('data', (c) => {
      buf += c;
      if (buf.length > limit) reject(new Error('too large'));
    });
    req.on('end', () => resolve(buf));
    req.on('error', reject);
  });
}

/** 按字节数限长地读请求体。超了返回 null（调用方回 413） */
function readBodyBuf(req, limit) {
  return new Promise((resolve, reject) => {
    if (Number(req.headers['content-length']) > limit) return resolve(null);
    const chunks = [];
    let size = 0, over = false;
    req.on('data', (c) => {
      if (over) return;
      size += c.length;
      if (size > limit) {
        over = true;
        resolve(null);
      } else chunks.push(c);
    });
    req.on('end', () => !over && resolve(Buffer.concat(chunks)));
    req.on('error', reject);
  });
}

// ---------- 会议录像的播放 ----------
const htmlEsc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
/** 发 MP4：支持 Range（拖进度条、手机浏览器都要），不缓存 */
function sendVideo(req, res, f, download) {
  let st;
  try { st = fs.statSync(f.path); } catch { res.writeHead(404, { 'Content-Type': 'text/plain' }); return res.end('not found'); }
  const name = `${String(f.title || '会议录像').replace(/[\\/:*?"<>|\u0000-\u001f]/g, ' ').slice(0, 60)} ${new Date(f.startedAt || st.mtimeMs).toISOString().slice(0, 10)}.mp4`;
  const head = {
    'Content-Type': 'video/mp4', 'Accept-Ranges': 'bytes', 'Cache-Control': 'private, no-store', 'X-Content-Type-Options': 'nosniff', 'Referrer-Policy': 'no-referrer',
    'Content-Disposition': `${download ? 'attachment' : 'inline'}; filename*=UTF-8''${encodeURIComponent(name)}`,
  };
  const m = /^bytes=(\d*)-(\d*)$/.exec(String(req.headers.range || ''));
  let a = 0, b = st.size - 1, code = 200;
  if (m && (m[1] || m[2])) {
    if (m[1]) { a = Number(m[1]); if (m[2]) b = Math.min(b, Number(m[2])); } else a = Math.max(0, st.size - Number(m[2]));
    if (a > b || a >= st.size) { res.writeHead(416, { 'Content-Range': `bytes */${st.size}` }); return res.end(); }
    code = 206;
    head['Content-Range'] = `bytes ${a}-${b}/${st.size}`;
  }
  head['Content-Length'] = String(b - a + 1);
  res.writeHead(code, head);
  if (req.method === 'HEAD') return res.end();
  fs.createReadStream(f.path, { start: a, end: b }).pipe(res);
}
/** 分享链接打开的小页面：只有标题和播放器，不加载任何脚本 */
function recPage(f, token) {
  const t = htmlEsc(f.title || '会议录像');
  const when = new Date(f.startedAt).toLocaleString('zh-CN', { hour12: false });
  return `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex"><title>${t} · 会议录像</title>
<style>body{margin:0;background:#0e1116;color:#e6e8eb;font:15px/1.6 -apple-system,"PingFang SC","Microsoft YaHei",sans-serif}main{max-width:1100px;margin:0 auto;padding:20px}h1{font-size:20px;margin:0 0 4px}p{color:#9aa3ad;margin:0 0 14px}video{width:100%;max-height:80vh;background:#000;border-radius:8px}a{color:#7cb3ff}</style></head>
<body><main><h1>${t}</h1><p>${htmlEsc(when)} 的会议录像 · <a href="${token}/file?dl=1">下载</a></p><video src="${token}/file" controls playsinline preload="metadata"></video></main></body></html>`;
}

/** 所有 HTTP 请求的入口：处理过程中抛出的任何错误都在这里接住（回 400 / 500 并记一条），不让一个坏请求拖垮进程 */
function serve(req, res) {
  handle(req, res).catch((e) => {
    const bad = e instanceof URIError || (e && e.code === 'ERR_INVALID_URL');
    if (!bad) {
      console.warn('[HTTP] 处理请求出错：', e);
      tele.srv('http.error', { ...errText(e), method: req.method, path: String(req.url || '').split('?')[0].slice(0, 200) }, 'error', { ip: ipOf(req), rate: 'http.error', max: 30 });
    }
    try {
      if (!res.headersSent) res.writeHead(bad ? 400 : 500, { 'Content-Type': 'text/plain', 'X-Content-Type-Options': 'nosniff' });
      res.end(bad ? 'bad request' : 'server error');
    } catch {}
  });
}

async function handle(req, res) {
  if (proxy.handleHttp(req, res)) return;
  // 有的代理会把地址里 # 后面的部分也转发过来（正常不该出现在请求里）：截掉
  const url = new URL(req.url.replace(/(#|%23).*$/i, ''), 'http://x');
  // 排障用：SUPERDESK_HTTP_LOG=1 时把每个请求打出来
  if (process.env.SUPERDESK_HTTP_LOG) console.log('[HTTP]', req.method, req.url.replace(/([?&](token|secret|pass)=)[^&]*/g, '$1***'));
  const send = (code, body, type = 'application/json', extra) => {
    res.writeHead(code, {
      'Content-Type': type,
      'X-Content-Type-Options': 'nosniff',
      'Referrer-Policy': 'no-referrer',
      ...extra,
    });
    res.end(body);
  };
  const redirect = (to) => {
    res.writeHead(302, { Location: to, 'Cache-Control': 'no-cache', 'Referrer-Policy': 'no-referrer' });
    res.end();
  };

  if (url.pathname === '/api/login' && req.method === 'POST') {
    const ip = ipOf(req);
    if (locked(ip)) return send(429, JSON.stringify({ error: '尝试次数过多，请 15 分钟后再试' }));
    let body = {};
    try {
      body = JSON.parse(await readBody(req));
    } catch {
      return send(400, JSON.stringify({ error: '请求格式错误' }));
    }
    // 不填账号时按 admin 处理（兼容只有一个密码时期的客户端）
    const u = userByName(body.username || 'admin');
    if (u && !u.disabled && typeof body.password === 'string' && safeEq(hashPw(body.password, u.salt), u.hash)) {
      fails.delete(ip);
      audit(u, 'login', '', ip);
      return send(200, JSON.stringify({ token: makeToken(u), user: publicUser(u) }));
    }
    noteFail(ip);
    tele.srv('login.fail', { kind: 'password', name: String(body.username || 'admin').slice(0, 30) }, 'warn', { ip, rate: 'login.fail', max: 100 });
    console.log(`[登录失败] ${ip} ${String(body.username || 'admin').slice(0, 30)}`);
    return send(401, JSON.stringify({ error: '账号或密码错误' }));
  }

  // 认领码：不带界面的设备（Linux 服务器版、Windows 7 兼容版）没有登录入口，凭注册口令换一个一次性的认领码，
  // 登录了账号的人在控制台输这个码，把设备登记到自己名下（device-claim）。服务器上不用输账号密码
  if (url.pathname === '/api/claim-code' && req.method === 'POST') {
    const ip = ipOf(req);
    if (locked(ip)) return send(429, JSON.stringify({ error: '尝试次数过多，请 15 分钟后再试' }));
    let body = {};
    try { body = JSON.parse(await readBody(req)); } catch { return send(400, JSON.stringify({ error: '请求格式错误' })); }
    const id = String(body.device || ''), d = /^\d{9}$/.test(id) ? data.devices[id] : null;
    if (!d || !safeEq(sha256(String(body.secret || '')), d.secret)) {
      noteFail(ip);
      return send(403, JSON.stringify({ error: '设备验证失败（设备要先连上过这台服务器）' }));
    }
    // release：设备自己退出所有账号（卸载、换主人时用）
    if (body.release === true) {
      if ((d.owners || []).length) {
        d.owners = [];
        saveData();
        audit(null, 'device-release', d.name || id, ip);
        broadcastDevices();
      }
      return send(200, JSON.stringify({ owners: [] }));
    }
    for (const [c, x] of claims) if (x.device === id || x.exp < Date.now()) claims.delete(c);
    let code = '';
    for (let i = 0; i < 8; i++) code += CLAIM_CHARS[crypto.randomInt(CLAIM_CHARS.length)];
    claims.set(code, { device: id, exp: Date.now() + CLAIM_TTL });
    return send(200, JSON.stringify({ code, ttl: CLAIM_TTL / 1000, owners: ownerNames(id) }));
  }

  // 会议室票据（会议大屏，docs/meeting-room.md）：客户端的会议室模式凭设备私钥换一个 12 小时有效的票据，
  // 全屏的会议室页面拿它在 /meet 上报到（room-hello）。私钥不出客户端进程，页面只拿得到票据
  if (url.pathname === '/api/room-ticket' && req.method === 'POST') {
    const ip = ipOf(req);
    if (locked(ip)) return send(429, JSON.stringify({ error: '尝试次数过多，请 15 分钟后再试' }));
    let body = {};
    try { body = JSON.parse(await readBody(req)); } catch { return send(400, JSON.stringify({ error: '请求格式错误' })); }
    const id = String(body.device || ''), d = /^\d{9}$/.test(id) ? data.devices[id] : null;
    if (!d || !safeEq(sha256(String(body.secret || '')), d.secret)) {
      noteFail(ip);
      return send(403, JSON.stringify({ error: '设备验证失败（设备要先连上过这台服务器）' }));
    }
    const now = Date.now();
    for (const [t, x] of roomTickets) if (x.until < now || x.device === id) roomTickets.delete(t);
    const ticket = crypto.randomBytes(24).toString('base64url');
    roomTickets.set(ticket, { device: id, until: now + ROOM_TICKET_TTL });
    return send(200, JSON.stringify({ ticket, ttl: ROOM_TICKET_TTL / 1000, claimed: (d.owners || []).length > 0 }));
  }

  // 凭邀请码注册普通账号
  if (url.pathname === '/api/register' && req.method === 'POST') {
    const ip = ipOf(req);
    if (locked(ip)) return send(429, JSON.stringify({ error: '尝试次数过多，请 15 分钟后再试' }));
    let body = {};
    try {
      body = JSON.parse(await readBody(req));
    } catch {
      return send(400, JSON.stringify({ error: '请求格式错误' }));
    }
    const name = String(body.username || '').trim();
    const code = String(body.invite || '').trim().toUpperCase();
    const inv = data.invites.find((x) => safeEq(x.code, code));
    if (!inv || (inv.max && inv.used >= inv.max) || (inv.expires && inv.expires < Date.now())) {
      noteFail(ip);
      tele.srv('login.fail', { kind: 'invite', name: name.slice(0, 30) }, 'warn', { ip, rate: 'login.fail', max: 100 });
      return send(403, JSON.stringify({ error: '邀请码无效、已用完或已过期' }));
    }
    if (!/^[A-Za-z0-9_\-\u4e00-\u9fa5]{2,30}$/.test(name)) return send(400, JSON.stringify({ error: '账号名要 2–30 位，只能用字母、数字、下划线、短横线或汉字' }));
    if (userByName(name)) return send(409, JSON.stringify({ error: '这个账号名已经有人用了' }));
    if (typeof body.password !== 'string' || body.password.length < 8 || body.password.length > 200) return send(400, JSON.stringify({ error: '密码至少 8 位' }));
    const salt = crypto.randomBytes(16).toString('hex');
    const u = { id: 'u' + crypto.randomBytes(6).toString('hex'), name, salt, hash: hashPw(body.password, salt), role: 'user', ver: 0, created: Date.now(), invite: inv.code };
    // 邀请码可以带档位（演示站开通档位的办法之一）
    if (inv.plan && plans.byId(inv.plan)) plans.assign(u, inv.plan, inv.planDays || 0, 'invite:' + inv.code);
    data.users.push(u);
    inv.used = (inv.used || 0) + 1;
    saveData();
    audit(u, 'register', `邀请码 ${inv.code}${inv.note ? '（' + inv.note + '）' : ''}`, ip);
    return send(200, JSON.stringify({ token: makeToken(u), user: publicUser(u) }));
  }

  // 桌面壁纸不再经服务器：远控会话里设备直接发给控制端，存在控制端本机。老版本被控端还会来传，收下丢掉、回个成功，免得它反复重试
  if (url.pathname === '/api/wallpaper' && req.method === 'POST') {
    req.resume();
    req.on('end', () => send(200, JSON.stringify({ ok: true, ignored: true })));
    return;
  }

  // 测速：客户端“网络检测”用来量本机的上下行速率。不需要登录，所以限制单次大小和每个地址的总量
  if (url.pathname === '/api/speed') {
    const ip = ipOf(req);
    const q = speedQuota.get(ip) || { bytes: 0, at: Date.now() };
    if (Date.now() - q.at > 600e3) Object.assign(q, { bytes: 0, at: Date.now() });
    speedQuota.set(ip, q);
    if (q.bytes > 400 * 1024 * 1024) return send(429, '{}');
    if (req.method === 'POST') {
      // 上行：收多少丢多少，回报收到的字节数
      let n = 0;
      req.on('data', (c) => {
        n += c.length;
        if (n > 48 * 1024 * 1024) req.destroy();
      });
      req.on('end', () => {
        q.bytes += n;
        send(200, JSON.stringify({ bytes: n }));
      });
      return;
    }
    // 下行：发随机数据（随机数据压不动，量出来的才是真实带宽）。
    // 带 ms 参数时按时间发：发满这么久就自己结束。这样慢线路上也只占用几秒，客户端读到结束即可，
    // 不会出现“只想测 3 秒，却要把一大段数据收完”的情况
    const ms = Math.min(Number(url.searchParams.get('ms')) || 0, 5000);
    const total = Math.min(Number(url.searchParams.get('bytes')) || 8 * 1024 * 1024, 48 * 1024 * 1024);
    const headers = { 'Content-Type': 'application/octet-stream', 'Cache-Control': 'no-store' };
    if (!ms) headers['Content-Length'] = total;
    res.writeHead(200, headers);
    const chunk = crypto.randomBytes(64 * 1024);
    const started = Date.now();
    let left = total;
    const pump = () => {
      while (left > 0 && !(ms && Date.now() - started >= ms)) {
        const n = Math.min(left, chunk.length);
        left -= n;
        q.bytes += n;
        if (!res.write(n === chunk.length ? chunk : chunk.subarray(0, n))) return res.once('drain', pump);
      }
      res.end();
    };
    pump();
    return;
  }

  // 网页端的诊断上报（飞行记录仪）。不要求登录：登录前的报错也要能报上来；带了令牌的会记到账号名下。
  // 页面关闭时用 sendBeacon 发，那时请求类型是 text/plain，所以不看 Content-Type
  // 打包在客户端里的远控页面（http://tauri.localhost、tauri://localhost）跨域上报：允许任意来源。
  // 令牌在请求体里、不用 Cookie，放开来源不会让别的网站冒用登录状态
  if (url.pathname === '/api/telemetry' && req.method === 'OPTIONS') {
    res.writeHead(204, { 'Access-Control-Allow-Origin': '*', 'Access-Control-Allow-Methods': 'POST', 'Access-Control-Allow-Headers': 'Content-Type', 'Access-Control-Max-Age': '86400' });
    return res.end();
  }
  if (url.pathname === '/api/telemetry' && req.method === 'POST') {
    const noStore = { 'Cache-Control': 'no-store', 'Access-Control-Allow-Origin': '*' };
    if (!tele.enabled) return send(200, JSON.stringify({ ok: true, cfg: { level: 'off' } }), undefined, noStore);
    const ip = ipOf(req);
    const q = teleQuota.get(ip) || { bytes: 0, at: Date.now() };
    if (Date.now() - q.at > 600e3) Object.assign(q, { bytes: 0, at: Date.now() });
    teleQuota.set(ip, q);
    const ANON = 2 * 1024 * 1024, AUTHED = 20 * 1024 * 1024;
    // 已经超过“登录后”的额度：不用读请求体就能拒
    if (q.bytes > AUTHED) return send(429, JSON.stringify({ error: '上报太多，稍后再试' }), undefined, { ...noStore, Connection: 'close' });
    const buf = await readBodyBuf(req, 512 * 1024);
    if (!buf) {
      // 对方可能还在往上发：回完就断开，不把剩下的收完
      res.once('finish', () => req.destroy());
      return send(413, JSON.stringify({ error: '一次上报不能超过 512KB' }), undefined, { ...noStore, Connection: 'close' });
    }
    let body = null;
    try {
      body = JSON.parse(buf.toString('utf8'));
    } catch {}
    if (!body || typeof body !== 'object' || Array.isArray(body)) return send(400, JSON.stringify({ error: '请求格式错误' }), undefined, noStore);
    const u = (typeof body.token === 'string' && checkToken(body.token)) || bearer(req);
    q.bytes += buf.length;
    if (q.bytes > (u ? AUTHED : ANON)) return send(429, JSON.stringify({ error: '上报太多，稍后再试' }), undefined, noStore);
    return send(200, JSON.stringify(tele.ingestWeb(body, { ip, user: u ? u.name : '', build: webBuild })), undefined, noStore);
  }

  // http → https 换址时带上本机存储（web/https-up.js）：http 页面把 sd_* 用一次性密钥异或后放在这里换一个取件码，
  // 密钥只在跳转地址的 # 后面、不会发到服务器，所以这里存的是看不懂的密文。60 秒有效，取一次就删
  if (url.pathname === '/api/handoff' && req.method === 'POST') {
    const ip = ipOf(req);
    for (const [k, v] of handoffs) if (Date.now() - v.at > 60000) handoffs.delete(k);
    if (handoffs.size >= 300 || [...handoffs.values()].filter((v) => v.ip === ip).length >= 10) return send(429, '{}');
    const buf = await readBodyBuf(req, 400000);
    if (!buf) return send(413, '{}');
    let d = '';
    try { d = JSON.parse(buf.toString()).d; } catch {}
    if (typeof d !== 'string' || !/^[A-Za-z0-9+/]*={0,2}$/.test(d)) return send(400, '{}');
    const code = crypto.randomBytes(16).toString('hex');
    handoffs.set(code, { d, ip, at: Date.now() });
    return send(200, JSON.stringify({ code }), undefined, { 'Cache-Control': 'no-store' });
  }
  if (url.pathname === '/api/handoff/take' && req.method === 'POST') {
    let code = '';
    try { code = String(JSON.parse(await readBody(req, 200)).code || ''); } catch {}
    const v = handoffs.get(code);
    handoffs.delete(code);
    if (!v || Date.now() - v.at > 60000) return send(404, '{}');
    tele.srv('https.moved', { bytes: v.d.length }, 'info', { ip: ipOf(req) });
    return send(200, JSON.stringify({ d: v.d }), undefined, { 'Cache-Control': 'no-store' });
  }

  if (req.method !== 'GET' && req.method !== 'HEAD') return send(405, '{}');

  // 当前各部分的版本：网页构建号、服务器构建号、最新发布的客户端版本。不需要登录
  if (url.pathname === '/api/version') {
    return send(200, JSON.stringify({ web: webBuild, server: serverBuild, latest: latestVersion }), undefined, { 'Cache-Control': 'no-store' });
  }
  // 提供商声明（docs/protocol.md 第 7 节）：别家的客户端读它就知道这里的会合地址、STUN、中继和凭证接口。公开，不用登录
  if (url.pathname === '/.well-known/superdesk') {
    return send(200, JSON.stringify(wellKnown(req), null, 2), undefined, { 'Cache-Control': 'public, max-age=300', 'Access-Control-Allow-Origin': '*' });
  }
  // 中继短期凭证（第 5 节，TURN REST API 的应答格式）：要带登录令牌 Authorization: Bearer …
  if (url.pathname === '/api/turn-credential') {
    const noStore = { 'Cache-Control': 'no-store' };
    const bu = bearer(req);
    if (!bu) return send(401, JSON.stringify({ error: '需要登录令牌（Authorization: Bearer …）' }), undefined, noStore);
    const ice = iceServers(ipOf(req));
    const uris = ice.filter((x) => x.username).map((x) => x.urls);
    if (!uris.length) return send(404, JSON.stringify({ error: '这台服务器没有中继' }), undefined, noStore);
    const c = turnCred(false, 'u.' + bu.id);
    return send(200, JSON.stringify({ username: c.username, password: c.credential, ttl: config.turn.credTtl, uris }), undefined, noStore);
  }
  // 诊断数据的查询（给命令行 sdlog 和 AI 用）：GET /api/telemetry/<overview|issues|issue|events|sessions|session|env>?参数
  // 要带管理员的登录令牌：Authorization: Bearer <令牌>
  if (url.pathname.startsWith('/api/telemetry/')) {
    const noStore = { 'Cache-Control': 'no-store' };
    const u = bearer(req);
    if (!u) return send(401, JSON.stringify({ error: '需要登录令牌（Authorization: Bearer …）' }), undefined, noStore);
    if (u.role !== 'admin') return send(403, JSON.stringify({ error: '需要管理员权限' }), undefined, noStore);
    const q = {};
    for (const [k, v] of url.searchParams) q[k] = v;
    try {
      return send(200, JSON.stringify(await tele.query(url.pathname.slice('/api/telemetry/'.length), q)), undefined, noStore);
    } catch (e) {
      return send(e.code === 'unknown' ? 404 : 400, JSON.stringify({ error: e.message }), undefined, noStore);
    }
  }

  // 安装包与更新清单：releases/ 目录，大文件用流式发送
  if (url.pathname.startsWith('/releases/')) {
    let rel;
    try {
      rel = decodeURIComponent(url.pathname.slice('/releases/'.length));
    } catch {
      return send(400, 'bad path', 'text/plain');
    }
    if (rel.includes('\0')) return send(400, 'bad path', 'text/plain');
    // 通用安装包不内置服务器地址：下载时文件名里带上这台服务器的地址（…-at-主机-端口[-tls].exe），
    // 客户端第一次运行从自己的文件名里取。磁盘上只有不带地址的那一个文件，带地址的名字都指向它
    const asked = path.basename(rel);
    rel = rel.replace(RELEASE_AT, '$1');
    const f = path.join(RELEASES, path.normalize(rel));
    if (!f.startsWith(RELEASES + path.sep)) return send(403, 'forbidden', 'text/plain');
    // 升级清单：给人下载的安装包（install）换成带地址的名字；自动升级用的（update）和签名不动
    if (rel === 'latest.json') {
      return fs.readFile(f, 'utf8', (err, txt) => {
        if (err) return send(404, 'not found', 'text/plain');
        const at = releaseAt(req);
        if (at) {
          try {
            const j = JSON.parse(txt);
            for (const t of Object.values(j.files || {})) {
              if (t && typeof t.install === 'string' && /^SuperDesk-[0-9A-Za-z.-]+\.exe$/.test(t.install) && !RELEASE_AT.test(t.install)) t.install = t.install.replace(/\.exe$/, at + '.exe');
            }
            txt = JSON.stringify(j, null, 2);
          } catch { /* 清单坏了就原样发 */ }
        }
        res.writeHead(200, { 'Content-Type': MIME['.json'], 'Content-Length': Buffer.byteLength(txt), 'X-Content-Type-Options': 'nosniff', 'Cache-Control': 'no-cache' });
        res.end(req.method === 'HEAD' ? undefined : txt);
      });
    }
    return fs.stat(f, (err, st) => {
      if (err || !st.isFile()) return send(404, 'not found', 'text/plain');
      const ext = path.extname(f);
      const headers = {
        'Content-Type': MIME[ext] || 'application/octet-stream',
        'Content-Length': st.size,
        'X-Content-Type-Options': 'nosniff',
        'Cache-Control': ext === '.json' ? 'no-cache' : 'public, max-age=3600',
      };
      if (ext !== '.json') headers['Content-Disposition'] = `attachment; filename="${encodeURIComponent(asked)}"`;
      res.writeHead(200, headers);
      if (req.method === 'HEAD') return res.end();
      fs.createReadStream(f).pipe(res);
    });
  }
  if (req.method !== 'GET') return send(405, '{}');

  // 原生客户端的页内预览、旧版控制台用 /?frame=1… 打开远控画面：直接给远控页，省掉主页里那一次跳转
  const framed = url.pathname === '/' && /[?&]frame=1(&|$)/.test(url.search);
  // 原生客户端“在浏览器里打开控制台”用的是 /?self=设备码
  if (url.pathname === '/' && !framed && /[?&]self=/.test(url.search)) return redirect('console/' + url.search);
  if (url.pathname === '/console') return redirect('console/' + url.search);
  // 会议录像（server/record.js）：自己播放用签名地址 /rec/file/<编号>?e=&s=（6 小时有效，“我的录像”里要）；
  // 分享链接 /r/<分享码> 是一个只有播放器的小页面，/r/<分享码>/file 是视频本身
  const recFile = /^\/rec\/file\/([\w-]{6,40})$/.exec(url.pathname);
  if (recFile) {
    const f = recorder && recorder.fileBySig(recFile[1], url.searchParams.get('e'), url.searchParams.get('s'));
    if (!f) return send(404, '录像不存在，或者播放地址过期了（回“我的录像”里重新打开）', 'text/plain; charset=utf-8', { 'Cache-Control': 'no-store' });
    return sendVideo(req, res, f, url.searchParams.get('dl') === '1');
  }
  const recShare = /^\/r\/([\w-]{20,64})(\/file)?$/.exec(url.pathname);
  if (recShare) {
    const f = recorder && recorder.fileByShare(recShare[1]);
    if (!f) return send(404, '<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>录像</title><p style="font:16px sans-serif;margin:40px">这个分享链接已经失效了（被收回、过期，或者录像已经删除）。</p>', 'text/html; charset=utf-8', { 'Cache-Control': 'no-store' });
    if (recShare[2]) return sendVideo(req, res, f, url.searchParams.get('dl') === '1');
    return send(200, recPage(f, recShare[1]), 'text/html; charset=utf-8', { 'Cache-Control': 'no-store', 'Content-Security-Policy': "default-src 'none'; media-src 'self'; style-src 'unsafe-inline'", 'X-Robots-Tag': 'noindex' });
  }
  // 会议链接 /m/<房间号>：给参会页（控制台同一套构建里的另一个入口）
  const mm = /^\/m\/([a-z0-9]{6,20})$/.exec(url.pathname);
  if (mm) return redirect('../console/meet.html#' + mm[1]);

  let file, rel = '';
  if (VENDOR[url.pathname]) {
    file = path.join(ROOT, VENDOR[url.pathname]);
  } else {
    let p;
    try {
      p = decodeURIComponent(url.pathname);
    } catch {
      return send(400, 'bad path', 'text/plain');
    }
    if (p.includes('\0')) return send(400, 'bad path', 'text/plain');
    rel = path.normalize(p).replace(/^([/\\])+/, '');
    // 目录的默认页：/ 和 /console/ 这样以斜杠结尾的地址给 index.html
    if (framed) rel = 'remote.html';
    else if (!rel || /[/\\]$/.test(rel)) rel += 'index.html';
    file = path.join(WEB, rel);
    if (!file.startsWith(WEB + path.sep)) return send(403, 'forbidden', 'text/plain');
  }
  let buf;
  try {
    buf = await fs.promises.readFile(file);
  } catch {
    // 不带扩展名的地址（/download）：试试同名的 .html
    try {
      if (!rel || path.extname(file)) throw 0;
      file += '.html';
      buf = await fs.promises.readFile(file);
    } catch {
      return send(404, 'not found', 'text/plain');
    }
  }
  const ext = path.extname(file);
  // 采集脚本的最前面注入当前的网页构建号：它上报的每条事件都带着，查问题时知道对方跑的是哪一版
  if (file === path.join(WEB, 'telemetry.js')) buf = Buffer.concat([Buffer.from(`self.__SD_BUILD=${JSON.stringify(webBuild)};\n`), buf]);
  // 网页文件每次都先问一下有没有新版（no-cache + ETag，没变就回 304，不重复下载）。
  // 以前什么缓存头都不带，浏览器按自己的规则缓存，装到主屏幕的网页应用一直用着旧脚本。
  // 控制台构建出来的资源文件名里带内容哈希，内容变了名字就变：这些可以放心长期缓存
  const hashed = /^console[/\\]assets[/\\]/.test(rel);
  const gz = GZIP_EXT.has(ext) && buf.length > 1024 && /\bgzip\b/.test(String(req.headers['accept-encoding'] || ''));
  const tag = crypto.createHash('sha1').update(buf).digest('base64').slice(0, 20);
  // 压缩过的和没压的是两份不同的内容，ETag 也要不同
  const etag = '"' + tag + (gz ? '-gz' : '') + '"';
  const headers = {
    'Cache-Control': hashed ? 'public, max-age=31536000, immutable' : 'no-cache',
    ETag: etag,
  };
  if (GZIP_EXT.has(ext)) headers.Vary = 'Accept-Encoding';
  if (req.headers['if-none-match'] === etag) {
    res.writeHead(304, headers);
    return res.end();
  }
  const body = gz ? gzipped(tag, buf) : buf;
  if (gz) headers['Content-Encoding'] = 'gzip';
  res.writeHead(200, {
    'Content-Type': MIME[ext] || 'application/octet-stream',
    'Content-Length': body.length,
    'X-Content-Type-Options': 'nosniff',
    'Referrer-Policy': 'no-referrer',
    ...headers,
  });
  res.end(body);
}

// 同一个端口同时收 HTTPS 和普通 HTTP：看连接的第一个字节，0x16 是 TLS 握手就交给 HTTPS，否则照旧走 HTTP。
// 已经在用 http:// 的被控端和客户端不受影响；浏览器开 https:// 才能把网页装成手机应用（安卓要求安全网站）。
// 证书：config.tls 里填的路径，没填就用 certs/fullchain.pem + certs/key.pem（acme.sh 申请、自动续期后写到这里）；
// 文件变了自动重新加载，不用重启
const TLS_CERT = config.tls.cert || path.join(ROOT, 'certs', 'fullchain.pem');
const TLS_KEY = config.tls.key || path.join(ROOT, 'certs', 'key.pem');
const plainServer = http.createServer(serve);
let secureServer = null;
function loadTls() {
  let opts;
  try { opts = { cert: fs.readFileSync(TLS_CERT), key: fs.readFileSync(TLS_KEY) }; } catch { return false; }
  try {
    if (secureServer) secureServer.setSecureContext(opts);
    else { secureServer = https.createServer(opts, serve); secureServer.on('upgrade', onUpgrade); }
    return true;
  } catch (e) { console.warn('[TLS] 证书加载失败：', e.message); return false; }
}
const useTls = loadTls();
// 证书后来才有、或者续期换了：每分钟看一眼修改时间，变了就重新加载
let tlsStamp = 0;
try { tlsStamp = fs.statSync(TLS_CERT).mtimeMs; } catch {}
setInterval(() => {
  try {
    const t = fs.statSync(TLS_CERT).mtimeMs;
    if (t !== tlsStamp) { tlsStamp = t; if (loadTls()) console.log('[TLS] 证书已加载 / 更新'); }
  } catch {}
}, 60 * 1000).unref();
const server = net.createServer((sock) => {
  sock.on('error', () => {});
  sock.once('data', (buf) => {
    sock.pause();
    sock.unshift(buf);
    (buf[0] === 0x16 && secureServer ? secureServer : plainServer).emit('connection', sock);
    process.nextTick(() => sock.resume());
  });
});

// ---------- TURN ----------
// 中继凭证：按共享密钥现签现验，不存账号（server/turncred.js）。密钥持久化，服务器重启后已发出的凭证照样能用
if (!config.turn.secret && !data.turnSecret) {
  data.turnSecret = rand(24);
  saveData();
}
const turnSecret = () => config.turn.secret || data.turnSecret;
// 已经有分配在用的用户名：凭证过期了也让它续期，不掐断正在走中继的会话
const turnLive = (name) => !!turnServer && Object.values(turnServer.allocations || {}).some((a) => a && a.user && a.user.username === name);
const turnCreds = turncred.table(turnSecret, turnLive);
// 凭证标签说明是谁的（中继据此按档位计量、限速，见下面“中继按档位”）：u.<账号 id> 控制端；d.<设备码> 设备；sd 是老格式。
// 标签被 HMAC 覆盖，改不了；另架的 coturn 不认标签也照样能用（只是不计量、不限速）
const turnCred = (host, tag) => turncred.issue(turnSecret(), host ? config.turn.hostCredTtl : config.turn.credTtl, tag || 'sd');
// ---- 给 node-turn 这个库打的补丁（它有三个缺陷，都是实际踩到的）----
// 1. 续期算出无效时间：库里把上限写成了一个不存在的字段名（maxAllocateTimeout），客户端带着时长来续期时
//    算出来是 NaN，这次分配马上就被作废——表现为“走中继的连接过几分钟就断”。这里把那个字段补上。
// 2. 不带时长的续期同样会立刻作废（用错了变量）。这里改成按分配原来的有效期续。
// 3. 端口只借不还：分配到期或被释放时库只删记录，不关对应的 UDP 端口。中继端口一共就几十个，
//    跑上一两个小时就全被占满，之后谁也拿不到中继地址（只能走中继的设备就连不上了），重启服务器才恢复。
//    这里记下每次分配用的端口，每 5 秒清一遍：记录已经不在了的，把端口关掉。
const turnSockets = new Map(); // 端口对应的套接字 -> 它所属的分配
let turnPatchedProto = false;
function patchTurn(srv) {
  srv.maxAllocateTimeout = srv.maxAllocateLifetime || 3600;
  // 6. 不带时长的续期（浏览器的正常续期都不带），库里读的默认值字段也不存在（defaultLifetime），
  //    回复里的有效期写成了 0。浏览器把“续期成功、有效期 0”理解成分配已释放，当场拆掉中继——
  //    表现为“走中继的连接每次正好 9 分钟断一次”（浏览器在 10 分钟到期前 1 分钟续期）。这里把字段补上
  srv.defaultLifetime = srv.defaultAllocatetLifetime || 600;
  if (!turnPatchedProto) {
    turnPatchedProto = true;
    // 4. 通道绑定（ChannelBind）的成功回复没带 MESSAGE-INTEGRITY（分配、续期、建权限的回复都带了）。
    //    浏览器只认带校验的回复，把它当伪造包丢掉，一直重发同一个请求，按 STUN 重传规则 39.5 秒后超时，
    //    随即拆掉这条中继——表现为“控制端不在服务器内网、走中继时，连上 38~40 秒必断”。这里给它补上
    const ChannelBind = require('node-turn/lib/methods/channelBind');
    const bind = ChannelBind.prototype.channelBind;
    ChannelBind.prototype.channelBind = function (msg, reply) {
      const resolve = reply.resolve, software = this.server && this.server.software;
      reply.resolve = function (...a) {
        if (software) this.addAttribute('software', software);
        this.addAttribute('message-integrity');
        return resolve.apply(this, a);
      };
      return bind.call(this, msg, reply);
    };
    // 5. 客户端发来的通道数据（ChannelData，绑定成功后浏览器改用这种省头部的格式发包）库里根本没处理，
    //    收到就静默丢掉（它只实现了反方向）。以前绑定从没成功过（见上一条），浏览器一直用 Send 指示发，所以没暴露；
    //    补上第 4 条后就必须有这一条。这里按通道号找到绑定的对端，有权限就从中继端口转发出去
    const Message = require('node-turn/lib/message');
    const ChannelMsg = require('node-turn/lib/channelMessage');
    const read = Message.prototype.read;
    Message.prototype.read = function (buf) {
      if (buf && buf.length >= 4 && (buf[0] & 0xc0) === 0x40) {
        try {
          const cm = new ChannelMsg();
          if (!cm.read(buf)) return false;
          const alloc = this.server && this.server.allocations[this.transport.get5Tuple()];
          const peer = alloc && alloc.channelBindings[cm.channelNumber];
          const perm = peer && alloc.permissions[peer.address];
          if (perm && perm >= Date.now()) alloc.sockets[0].send(cm.data, peer.port, peer.address, () => {});
          else turnDrops[!alloc ? '没有分配' : !peer ? '通道没绑定' : '没有权限']++;
        } catch {}
        return false;
      }
      const ok = read.call(this, buf);
      // 诊断：同一个请求被重传到第 3 次，说明客户端没认我们的回复（或没收到），记下来
      try {
        if (ok && this.getClassName() === 'request') {
          const k = turnTid(this.transactionID), e = turnTx.get(k) || { n: 0, at: Date.now() };
          e.n++;
          e.m = this.getMethodName();
          turnTx.set(k, e);
          if (e.n === 3) {
            console.log(`[中继诊断] ${e.m} 请求被重传（${this.transport.src}，第 3 次）；我们上次的回复：${e.out || '还没回'}`);
            tele.srv('turn.retx', { method: e.m, from: String(this.transport.src), lastReply: e.out || '' }, 'warn', { rate: 'turn', max: 120 });
          }
        }
      } catch {}
      return ok;
    };
    // 记下每个请求我们是怎么回的；拒绝（正常的认证质询 401 除外）直接记一条
    const note = (msg, out) => {
      try {
        const e = turnTx.get(turnTid(msg.transactionID));
        if (e) e.out = out;
      } catch {}
    };
    const resolve0 = Message.prototype.resolve, reject0 = Message.prototype.reject, discard0 = Message.prototype.discard;
    Message.prototype.resolve = function (...a) { note(this, '成功'); return resolve0.apply(this, a); };
    Message.prototype.reject = function (code, reason) {
      note(this, `错误 ${code} ${reason}`);
      if (code !== 401) {
        try {
          console.log(`[中继诊断] 拒绝 ${this.getMethodName()}：${code} ${reason}（${this.transport.dst}）`);
          tele.srv('turn.reject', { method: this.getMethodName(), code, reason: String(reason || ''), to: String(this.transport.dst) }, 'warn', { rate: 'turn', max: 120 });
        } catch {}
      }
      return reject0.call(this, code, reason);
    };
    Message.prototype.discard = function (...a) {
      note(this, '丢弃不回');
      try {
        console.log(`[中继诊断] 丢弃 ${this.getMethodName()} ${this.getClassName()}（${this.transport.src}）`);
        tele.srv('turn.discard', { method: this.getMethodName(), cls: this.getClassName(), from: String(this.transport.src) }, 'warn', { rate: 'turn', max: 120 });
      } catch {}
      return discard0.apply(this, a);
    };
    require('node-turn/lib/methods/allocate').prototype.checkQuota = (username) => relayQuota(username);
    const Allocation = require('node-turn/lib/allocation');
    Allocation.prototype.update = function (lifetime) {
      const self = this;
      const l = Number.isFinite(lifetime) && lifetime > 0 ? lifetime : this.lifetime;
      clearTimeout(this.timer);
      this.timer = setTimeout(() => { delete self.server.allocations[self.fiveTuple]; }, l * 1000);
      return (this.timeToExpiry = Date.now() + l * 1000);
    };
  }
  // 新的分配一登记就记下它的端口（靠定时扫描会漏掉那些几秒内就建了又放的）
  srv.allocations = new Proxy(srv.allocations || {}, {
    set(t, k, v) {
      t[k] = v;
      for (const sock of (v && v.sockets) || []) turnSockets.set(sock, v);
      relayMeter(v);
      return true;
    },
  });
}

// ---------- 中继按档位计量、限速（server/plans.js）----------
// 计费规则：只有主动发起远控的人（控制端账号）需要中继额度，被控端和它的主人不出额度。
// 但 ICE 最后用哪一端的分配由不得服务器（设备在对称 NAT 后面时，流量可能只走设备那一侧的分配）：
// 控制端的分配（标签 u.<账号>）直接记到那个账号；设备的分配（d.<设备码>，老凭证 sd）按对端地址归到会话上——
//   对端是正连着这台设备的控制端的公网地址 → 记那个控制端账号，按它的档位限速；
//   对端是本服务器的中继（两端都走中继）→ 不计、不限，控制端那一份已经记过；
//   对不上会话（组网、免登录的控制端等）→ 不记到任何人，按默认档限速，免得被当成不限速的免费中继。
// 带宽两个方向各一个令牌桶；超出的包丢掉（UDP，WebRTC 的拥塞控制会自己降码率）。每 3 秒按最新档位和用量重算一次，
// 所以升档、超额立刻在正在走的中继上生效
const relayMeta = new WeakMap(); // 分配 -> { tag, uid, kbps, up, down, at, win, active }
const relayTag = (username) => { const n = String(username || ''); const i = n.indexOf(':'); return i < 0 ? '' : n.slice(i + 1); };
function relayOwner(alloc, tag) {
  if (tag.startsWith('u.')) return { user: data.users.find((x) => x.id === tag.slice(2)) || null };
  const peers = new Set(Object.keys(alloc.permissions || {}).map(normIp));
  if (!peers.size) return { user: null };
  for (const ip of [turnIp, lanIp()]) if (ip && peers.has(ip)) return { skip: true };
  const dev = tag.startsWith('d.') ? tag.slice(2) : '';
  for (const s of sessions.values()) {
    if (dev && s.devId !== dev) continue;
    if (peers.has(normIp(s.client.peerIp))) return { user: s.user && s.user.role !== 'anon' ? s.user : null };
    // 老凭证分不清是哪一端的：对端是会话里的设备，那这份就是控制端的
    const hp = !dev && hosts.get(s.devId);
    if (hp && peers.has(normIp(hp.info.pub))) return { user: s.user && s.user.role !== 'anon' ? s.user : null };
  }
  return { user: null };
}
function relayRefresh(m, alloc, now) {
  const o = relayOwner(alloc, m.tag);
  m.uid = (o.user && o.user.id) || '';
  m.kbps = o.skip ? null : plans.relayKbps(o.user);
  m.skip = !!o.skip;
  // 上一个周期的平均速率（字节 / 秒），给实时监测看
  if (m.at) m.rate = Math.round((m.win * 1000) / Math.max(1, now - m.at));
  m.win = 0;
  m.at = now;
}
function relayPass(alloc, dir, n) {
  const m = relayMeta.get(alloc);
  if (!m) return true;
  const now = Date.now();
  if (now - m.at > 3000) relayRefresh(m, alloc, now);
  if (!m[dir].take(n, m.kbps, now)) { m.dropped += n; return false; }
  m.win += n;
  m.total += n;
  // 一个重算周期（3 秒）里过了 16 KB 以上算“在用”：只用来数同时走中继的连接（打通了直连的那些分配只有零星的保活包）
  if (m.win > 16 * 1024) m.active = now;
  // 两端都走中继时设备那一份不计（控制端那份已经计过）；对不上账号的记在“未归属”名下，只进平台统计
  if (!m.skip) plans.addUsage(m.uid, 'relay', n);
  return true;
}
function relayMeter(alloc) {
  if (!alloc || !alloc.sockets || relayMeta.has(alloc)) return;
  relayMeta.set(alloc, { tag: relayTag(alloc.user && alloc.user.username), uid: '', kbps: null, up: new planMod.Bucket(), down: new planMod.Bucket(), at: 0, win: 0, active: 0, since: Date.now(), total: 0, dropped: 0, rate: 0, skip: false });
  // 分配是在构造函数里登记的，那时它还没挂收包的监听：等构造完再套上
  queueMicrotask(() => {
    for (const sock of alloc.sockets) {
      // 客户端 → 对端（Send 指示和通道数据最后都走这个套接字的 send）
      const send0 = sock.send.bind(sock);
      sock.send = (buf, ...rest) => (relayPass(alloc, 'up', buf.length) ? send0(buf, ...rest) : undefined);
      // 对端 → 客户端
      const ls = sock.listeners('message');
      sock.removeAllListeners('message');
      sock.on('message', (buf, rinfo) => {
        if (!relayPass(alloc, 'down', buf.length)) return;
        for (const l of ls) l.call(sock, buf, rinfo);
      });
    }
  });
}
/** 正在内置中继上的分配（实时监测）：归属、限速、累计、最近速率。超过 10 秒没流量的速率按 0 算 */
function relayLive() {
  const out = [];
  const now = Date.now();
  for (const a of Object.values((turnServer && turnServer.allocations) || {})) {
    const m = a && relayMeta.get(a);
    if (!m) continue;
    out.push({
      tag: m.tag.replace(/^d\./, '设备 ').replace(/^u\./, '账号 ') || '老凭证', uid: m.uid, kbps: m.kbps, since: m.since, total: m.total, dropped: m.dropped,
      rate: now - m.at > 10000 ? 0 : m.rate, active: now - m.active < 15000, skip: m.skip,
    });
  }
  return out.sort((x, y) => y.rate - x.rate || y.total - x.total);
}
/** 开新分配前按档位检查（控制端的凭证才查）：本月超了又设了“超了以后 0”，或者同时走中继的连接满了，回 486 */
function relayQuota(username) {
  const tag = relayTag(username);
  if (!tag.startsWith('u.')) return true;
  const u = data.users.find((x) => x.id === tag.slice(2));
  if (!u) return true;
  if (!plans.relayAllowed(u)) return false;
  const cap = plans.limit(u, 'relaySessions');
  if (cap === null) return true;
  let n = 0;
  const now = Date.now();
  for (const a of Object.values((turnServer && turnServer.allocations) || {})) {
    const m = a && relayMeta.get(a);
    if (m && m.uid === u.id && now - m.active < 15000) n++;
  }
  return n < cap;
}
// 中继诊断：请求的重传计数（事务号 -> 次数、方法、我们的回复），以及转发不出去的通道数据按原因计数
const turnTx = new Map();
const turnDrops = { 没有分配: 0, 通道没绑定: 0, 没有权限: 0 };
const turnTid = (t) => (Buffer.isBuffer(t) ? t.toString('hex') : String(t));
setInterval(() => {
  const old = Date.now() - 120000;
  for (const [k, e] of turnTx) if (e.at < old) turnTx.delete(k);
  const n = Object.values(turnDrops).reduce((a, b) => a + b, 0);
  if (n) {
    console.log('[中继诊断] 一分钟内转发不出去的通道数据：' + Object.entries(turnDrops).filter(([, v]) => v).map(([k, v]) => `${k} ${v}`).join('，'));
    tele.srv('turn.drops', { total: n, ...turnDrops }, 'warn', { rate: 'turn', max: 120 });
    for (const k in turnDrops) turnDrops[k] = 0;
  }
}, 60000).unref();

setInterval(() => {
  if (!turnSockets.size) return;
  const live = new Set(turnServer && turnServer.allocations ? Object.values(turnServer.allocations) : []);
  for (const [sock, alloc] of turnSockets) {
    if (live.has(alloc)) continue;
    turnSockets.delete(sock);
    try { sock.close(); } catch {}
  }
}, 5000).unref();

let turnServer = null;
let turnIp = null;
let pendingTurnIp = null;

// 代理软件(Clash/Surge 等)的 fake-ip 段，解析到这里说明拿到的不是真实地址
const isFakeIp = (ip) => /^198\.1[89]\./.test(ip);
let warnedFake = false;

async function resolvePublicIp() {
  if (config.turn.externalIp) return config.turn.externalIp; // 手动指定优先
  if (net.isIP(config.publicHost)) return config.publicHost;
  try {
    const r = await dns.lookup(config.publicHost, { family: 4 });
    if (!isFakeIp(r.address)) return r.address;
  } catch {}
  // 系统 DNS 被代理接管时，改走阿里 DoH 直连查询
  try {
    const res = await fetch(`https://223.5.5.5/resolve?name=${encodeURIComponent(config.publicHost)}&type=A`, {
      signal: AbortSignal.timeout(5000),
    });
    const ans = ((await res.json()).Answer || []).find((a) => a.type === 1 && net.isIPv4(a.data) && !isFakeIp(a.data));
    if (ans) return ans.data;
  } catch {}
  if (!warnedFake) {
    warnedFake = true;
    console.log(`[TURN] 无法解析 ${config.publicHost} 的真实公网 IP（可能被代理软件接管了 DNS）。`);
    console.log('       请把该域名加入代理的直连/fake-ip 排除名单，或在 config.json 的 turn.externalIp 手动填写。');
  }
  return null;
}

// 向公共 STUN 问一下“我从哪个公网地址出去的”。只在启动时用来和域名解析的结果对一对（见 refreshTurn）
function stunSeenIp(timeout = 2500) {
  const list = (config.turn.extraStun || []).map((x) => { const [host, port] = String(x).split(':'); return { host, port: Number(port) || 3478 }; }).filter((x) => x.host);
  if (!list.length) return Promise.resolve(null);
  return new Promise((resolve) => {
    let sock, done = false;
    const finish = (ip) => { if (done) return; done = true; clearTimeout(timer); try { sock.close(); } catch {} resolve(ip); };
    const timer = setTimeout(() => finish(null), timeout);
    try {
      sock = require('dgram').createSocket('udp4');
      const req = Buffer.concat([Buffer.from([0, 1, 0, 0, 0x21, 0x12, 0xa4, 0x42]), crypto.randomBytes(12)]);
      sock.on('error', () => finish(null));
      sock.on('message', (m) => {
        if (m.length < 20 || !m.subarray(8, 20).equals(req.subarray(8, 20))) return;
        for (let o = 20; o + 4 <= m.length;) {
          const type = m.readUInt16BE(o), len = m.readUInt16BE(o + 2);
          // XOR-MAPPED-ADDRESS，IPv4
          if (type === 0x20 && len >= 8 && m[o + 5] === 1) {
            const ip = [m[o + 8] ^ 0x21, m[o + 9] ^ 0x12, m[o + 10] ^ 0xa4, m[o + 11] ^ 0x42].join('.');
            return finish(isFakeIp(ip) ? null : ip);
          }
          o += 4 + len + ((4 - (len % 4)) % 4);
        }
      });
      for (const x of list) sock.send(req, x.port, x.host, () => {});
    } catch { finish(null); }
  });
}

async function refreshTurn() {
  if (!config.turn.enabled) return;
  let ip = await resolvePublicIp();
  // 刚启动、还没有中继：域名解析的结果没有“连续两次”这道保险（见下面），偶尔一次解析到旧地址就会带着错地址跑起来——
  // 出过一次：重启时解析到了早已不用的旧地址，五六分钟后才纠正，期间打洞和中继全指向错地址，外网设备一律连不上。
  // 所以启动时和公共 STUN 看到的出口地址对一下：对不上就先按 STUN 看到的起，1 分钟后再解析域名，之后照下面“连续两次才算数”的规矩走
  // （出口和入口不是同一条线路的网络里 STUN 看到的不是入口地址：那时域名接下来连着两次还是解析到它自己那个，就换回域名的）
  if (ip && !turnServer && !config.turn.externalIp && !net.isIP(config.publicHost)) {
    const seen = await stunSeenIp();
    if (seen && seen !== ip) {
      console.log(`[TURN] 域名解析到 ${ip}，但公共 STUN 看到本机出口是 ${seen}：先按 ${seen} 启动，1 分钟后再核对域名`);
      tele.srv('turn.mismatch', { dns: ip, stun: seen }, 'warn');
      setTimeout(refreshTurn, 60000);
      ip = seen;
    }
  }
  if (!ip || ip === turnIp) {
    pendingTurnIp = null;
    return;
  }
  // 公网地址换了要重启中继（会断掉正在走中继的连接）。DDNS 刚更新时各家 DNS 新旧结果会交替出现，
  // 见过它每 5 分钟在两个地址间来回切、中继跟着反复重启。所以新地址要连续两次（隔 1 分钟）都解析到才算数
  if (turnServer && pendingTurnIp !== ip) {
    pendingTurnIp = ip;
    setTimeout(refreshTurn, 60000);
    return;
  }
  pendingTurnIp = null;
  if (turnServer) {
    try {
      turnServer.stop();
    } catch {}
    for (const sock of turnSockets.keys()) { try { sock.close(); } catch {} }
    turnSockets.clear();
  }
  const Turn = require('node-turn');
  turnServer = new Turn({
    listeningPort: config.turn.port,
    listeningIps: ['0.0.0.0'],
    minPort: config.turn.minPort,
    maxPort: config.turn.maxPort,
    authMech: 'long-term',
    realm: 'superdesk',
    // 分配有效期用库的默认值（10 分钟）。曾经缩短到 2 分钟想让废弃的分配早点释放，
    // 结果正在用的中继连接到点就断——有的客户端并不按缩短后的时间续期。不要再改短
    credentials: turnCreds,
    externalIps: ip,
  });
  patchTurn(turnServer);
  turnServer.start();
  // 第一次定下公网地址时也推一遍：重启后几秒内就连上来的设备 / 控制端那时还判断不出“和服务器同一个内网”，拿到的是绕公网的中继地址
  const changed = turnIp !== ip;
  turnIp = ip;
  if (changed) {
    try {
      pushIce();
    } catch {}
  }
  console.log(`[TURN] 已启动 udp/${config.turn.port}，公网地址 ${ip}，中继端口 ${config.turn.minPort}-${config.turn.maxPort}`);
  tele.srv('turn.start', { ip, port: config.turn.port, min: config.turn.minPort, max: config.turn.maxPort });
}

// 下发给两端的打洞 / 中继地址尽量用 IP 而不是域名：设备那边 DNS 慢的时候，解析这几个域名会让打洞迟迟不开始
// （诊断里见过从收到请求到开始打洞等了 16～23 秒）。公共 STUN 的域名由服务器代为解析，10 分钟刷新一次；解析不了就照旧发域名
const stunIp = new Map(); // 主机名 -> IPv4
async function resolveStun() {
  let changed = false;
  for (const x of config.turn.extraStun || []) {
    const host = x.split(':')[0];
    try {
      const r = await dns.lookup(host, { family: 4 });
      if (r && r.address && !/^(198\.1[89]\.|127\.|10\.|192\.168\.)/.test(r.address) && stunIp.get(host) !== r.address) {
        stunIp.set(host, r.address);
        changed = true;
      }
    } catch {}
  }
  // 地址变了：告诉所有在线的设备和控制端换用新的（它们只在上线时拿一次）
  if (changed) {
    // 启动时第一次解析发生在设备表建立之前，那时没有谁需要通知
    try {
      pushIce();
    } catch {}
  }
}
resolveStun();
setInterval(resolveStun, 600e3).unref();

// IPv6 STUN 的地址。服务器本身多半没有 IPv6，系统 DNS 常常不给 AAAA 记录（群晖上就查不到），改问阿里的 DoH
const stun6 = new Map(); // 主机名 -> IPv6
function doh6(host) {
  return new Promise((resolve) => {
    const req = https.get(`https://dns.alidns.com/resolve?name=${encodeURIComponent(host)}&type=AAAA`, { timeout: 5000 }, (res) => {
      let body = '';
      res.on('data', (c) => (body += c));
      res.on('end', () => {
        try {
          const a = (JSON.parse(body).Answer || []).filter((x) => x.type === 28).map((x) => x.data);
          resolve(a);
        } catch {
          resolve([]);
        }
      });
    });
    req.on('timeout', () => req.destroy());
    req.on('error', () => resolve([]));
  });
}
const globalV6 = (a) => /^[23][0-9a-f]{3}:/i.test(a);
async function resolveStun6() {
  let fresh = false;
  for (const x of config.turn.v6Stun || []) {
    const host = String(x).split(':')[0];
    let list = [];
    try {
      list = await dns.resolve6(host);
    } catch {}
    if (!list.length) list = await doh6(host);
    list = list.filter(globalV6);
    if (!list.length) continue;
    // 这类服务一个域名后面轮换好几台机器，每次解析给的不一样：已有的地址还在可用就不换，免得每 10 分钟都推一遍
    const old = stun6.get(host);
    if (!old) fresh = true;
    if (!old || !list.includes(old)) stun6.set(host, list[0]);
  }
  // 第一次拿到地址：推给在线的设备和控制端（之后只是悄悄换，新会话自然用新的）
  if (fresh) {
    try {
      pushIce();
    } catch {}
  }
}
resolveStun6();
setInterval(resolveStun6, 600e3).unref();
// 服务器自己在内网里的地址（容器用 host 网络时能直接看到网卡）；config.turn.lanIp 可以手动指定
function lanIp() {
  if (config.turn.lanIp) return config.turn.lanIp;
  for (const [name, list] of Object.entries(os.networkInterfaces())) {
    if (/^(lo|docker|br-|veth|virbr|tun|tap|utun|zt|tailscale)/.test(name)) continue;
    for (const a of list || []) {
      if (a.family === 'IPv4' && !a.internal && /^(192\.168\.|10\.|172\.(1[6-9]|2\d|3[01])\.)/.test(a.address)) return a.address;
    }
  }
  return null;
}
const normIp = (ip) => String(ip || '').replace(/^::ffff:/, '');
// 来访者和服务器在同一个内网里（它的出口公网 IP 就是服务器的，或者干脆是内网地址）
const sameLan = (ip) => {
  ip = normIp(ip);
  return !!ip && ((turnIp && ip === turnIp) || /^(192\.168\.|10\.|172\.(1[6-9]|2\d|3[01])\.|127\.)/.test(ip));
};

// 本服务器中继的地址和端口段：控制端据此认出“对方那一侧走的是我们的中继”（浏览器只把本端用中继的算作中继，
// 对方用中继、本端在内网直接发到中继端口时会显示成直连）
function relayInfo() {
  if (!config.turn.enabled) return null;
  return { ips: [turnIp, lanIp()].filter(Boolean), min: config.turn.minPort, max: config.turn.maxPort };
}

// 把最新的打洞 / 中继地址推给所有在线的设备和控制端（它们只在上线时拿一次）
function pushIce() {
  hosts.forEach((h) => tx(h.ws, { type: 'ice', ice: iceServers(h.ws.peerIp, true, 'd.' + h.info.id) }));
  clients.forEach((c) => tx(c, { type: 'ice', ice: iceServers(c.peerIp, false, c.user && 'u.' + c.user.id) }));
}
// 中继凭证有期限：定期给在线的换新的（本来就在用的分配不受影响，换新只为之后新开的会话）
setInterval(() => {
  try {
    pushIce();
  } catch {}
}, Math.max(60, Math.min(config.turn.credTtl / 4, 6 * 3600)) * 1000).unref();

// /.well-known/superdesk 的内容。地址一律写域名（下发给自家设备的那份为了快写的是 IP，见 iceServers），
// 域名取配置的 publicHost；没配（还是示例值）就用来访者请求里的主机名
function wellKnown(req) {
  const hostHdr = String(req.headers.host || '');
  const reqHost = /^([a-z0-9.-]+|\[[0-9a-f:.]+\])(:\d{1,5})?$/i.test(hostHdr) ? hostHdr : '';
  const ph = String(config.publicHost || '');
  const name = ph && !/(^|\.)example\.(com|org|net)$/i.test(ph) ? ph : reqHost.replace(/:\d+$/, '') || ph;
  const secure = !!(req.socket && req.socket.encrypted) || String(req.headers['x-forwarded-proto'] || '').split(',')[0].trim() === 'https';
  const origin = `${secure ? 'https' : 'http'}://${reqHost || `${name}:${config.port}`}`;
  const t = config.turn;
  const stun = t.enabled ? [`stun:${name}:${t.port}`, ...(t.extraStun || []).map((x) => `stun:${x.includes(':') ? x : x + ':3478'}`)] : [];
  const turn = [...(t.enabled ? [`turn:${name}:${t.port}?transport=udp`] : []), ...(t.extra || []).filter((u) => /^turns?:/.test(u))];
  return {
    v: 1,
    software: { name: 'superdesk', build: serverBuild },
    identity: { alg: 'ed25519', proto: 'sd1' },
    rendezvous: { ws: `${origin.replace(/^http/, 'ws')}/ws`, guest: !!config.open.guest, openHost: config.open.host !== false, ...(config.open.publishKey ? { hostKey: data.hostKey } : {}) },
    stun,
    turn: turn.length ? { urls: turn, credentials: `${origin}/api/turn-credential`, auth: 'bearer', format: 'turn-rest' } : null,
  };
}

// `ip`：要拿这份列表的设备 / 控制端的地址。和服务器同一个内网的，中继走服务器的内网地址：
// 绕到公网 IP 再拐回来（路由器“回流”）的那条路有的路由器只撑三四十秒，表现为一走中继就每 40 秒断一次
// `tag`：凭证标签（见 turnCred）
function iceServers(ip, host, tag) {
  // 另外配置的中继（同一个共享密钥签凭证），内置中继关掉时也照发
  const more = (config.turn.extra || []).filter((u) => /^turns?:/.test(u)).map((u) => ({ urls: u, ...turnCred(host, tag) }));
  if (!config.turn.enabled) return more;
  // 自己的地址也发 IP：设备那边 DNS 慢的时候，解析域名会让打洞晚十几秒才开始。
  // 公网 IP 是动态的，所以地址一变（refreshTurn 里）会立刻把新的推给所有在线的设备和控制端；离线的设备重连时自然拿到新的
  const h = `${turnIp && !isFakeIp(turnIp) ? turnIp : config.publicHost}:${config.turn.port}`;
  const extra = (config.turn.extraStun || []).map((x) => {
    const [host, port] = x.split(':');
    return { urls: `stun:${stunIp.get(host) || host}:${port || 3478}` };
  });
  // 只发解析到的 IPv6 字面地址：发域名的话两端多半解析成 IPv4，和上面那组重复
  const v6 = (config.turn.v6Stun || [])
    .map((x) => {
      const [host, port] = String(x).split(':');
      const a = stun6.get(host);
      return a ? { urls: `stun:[${a}]:${port || 3478}` } : null;
    })
    .filter(Boolean);
  const lan = sameLan(ip) ? lanIp() : null;
  const t = lan ? `${lan}:${config.turn.port}` : h;
  return [{ urls: `stun:${h}` }, { urls: `turn:${t}?transport=udp`, ...turnCred(host, tag) }, ...more, ...extra, ...v6];
}

// ---------- 信令 ----------
// 安装包文件名里的服务器地址：-at-主机-端口，https 的再加 -tls
const RELEASE_AT = /-at-[0-9A-Za-z.-]+-\d{1,5}(?:-tls)?(\.exe)$/;
function releaseAt(req) {
  const m = /^([a-z0-9.-]+)(?::(\d{1,5}))?$/i.exec(String(req.headers.host || ''));
  if (!m) return ''; // IPv6 字面量之类写不进文件名的，不带
  const secure = !!(req.socket && req.socket.encrypted) || String(req.headers['x-forwarded-proto'] || '').split(',')[0].trim() === 'https';
  return `-at-${m[1].toLowerCase()}-${m[2] || (secure ? 443 : 80)}${secure ? '-tls' : ''}`;
}
const hosts = new Map(); // deviceId -> { ws, info }
const newHostsByIp = new Map(); // 来源地址 → { day, n }：没带接入密钥的，当天新登记了几个设备码
const clients = new Set();
const sessions = new Map(); // sid -> { client, host }
// 桌面壁纸以前每台设备存一张在 <数据目录>/wallpapers/；现在不经服务器了，那个目录不再读也不再写，可以删掉
try {
  if (fs.existsSync(path.join(DATA_DIR, 'wallpapers'))) console.log('[提示] 桌面壁纸不再存在服务器上，旧目录可以删掉：' + path.join(DATA_DIR, 'wallpapers'));
} catch {}
const anonConnects = new Map(); // 来源地址 -> 免登录入口最近发起连接的时间点（限速用）
const guestTries = new Map(); // 账号 -> 最近凭密码访问别人设备的时间点（限速用）
const pairTries = new Map(); // 设备码 -> 最近几轮短码配对的时间点（限速用）
// 当面同意的请求（规范 3.5）：发起方、发起方 + 设备、设备 各一份最近的时间点。弹窗会打扰人，限得比猜密码紧
const askTries = new Map();
const ASK_LIMIT = { pair: 3, from: 10, dev: 6, win: 600e3 };
function askAllowed(from, dev) {
  const now = Date.now(), keys = [['p:' + from + '>' + dev, ASK_LIMIT.pair], ['f:' + from, ASK_LIMIT.from], ['d:' + dev, ASK_LIMIT.dev]];
  const lists = keys.map(([k]) => (askTries.get(k) || []).filter((t) => now - t < ASK_LIMIT.win));
  if (lists.some((l, i) => l.length >= keys[i][1])) return false;
  if (askTries.size > 5000) for (const [k, l] of askTries) if (!l.some((t) => now - t < ASK_LIMIT.win)) askTries.delete(k);
  lists.forEach((l, i) => { l.push(now); askTries.set(keys[i][0], l); });
  return true;
}

const tx = (ws, obj) => {
  if (ws.readyState === 1) ws.send(JSON.stringify(obj));
};
// 设备身份（开放协议 docs/protocol.md 第 2 节）：被控端注册时带 ident = {v, pub, ts, sig}，
// sig 是它用 Ed25519 私钥对 "sd1-register\n<设备码>\n<ts>" 的签名。验过就返回公钥（base64url），否则返回空串。
// 服务器只登记和转告这把公钥；真正防冒充靠控制端钉住公钥后校验握手签名（web/identity.js），不靠服务器
const ED25519_SPKI = Buffer.from('302a300506032b6570032100', 'hex');
function verifyIdent(id, ident) {
  try {
    if (!ident || ident.v !== 1 || typeof ident.pub !== 'string' || typeof ident.sig !== 'string') return '';
    const pub = Buffer.from(ident.pub, 'base64url'), sig = Buffer.from(ident.sig, 'base64url'), ts = Number(ident.ts);
    if (pub.length !== 32 || sig.length !== 64 || !Number.isFinite(ts) || Math.abs(Date.now() / 1000 - ts) > 86400) return '';
    const key = crypto.createPublicKey({ key: Buffer.concat([ED25519_SPKI, pub]), format: 'der', type: 'spki' });
    return crypto.verify(null, Buffer.from(`sd1-register\n${id}\n${ts}`), key, sig) ? pub.toString('base64url') : '';
  } catch { return ''; }
}
// 设备自报的网络可达性（规范 5.4）：{ nat: open|easy|hard|unknown, v6: bool }，不合规的当没报（null）
const REACH_NAT = ['open', 'easy', 'hard', 'unknown'];
const normReach = (r) => (r && typeof r === 'object' && REACH_NAT.includes(r.nat) ? { nat: r.nat, v6: r.v6 === true } : null);
const idFp = (pub) => (pub ? sha256(Buffer.from(pub, 'base64url')).slice(0, 20).match(/.{4}/g).join('-') : '');
// 每个人的设备列表 = 自己账号名下的设备（不在线的也列出来） + 设备簿里记着的别人的设备（标记过 / 连接过）
const deviceList = (u) => {
  const out = [];
  const seen = new Set();
  const add = (id, mine) => {
    if (seen.has(id)) return;
    seen.add(id);
    const h = hosts.get(id), d = data.devices[id];
    if (!h && !d) return;
    // 别人的设备：只有对方版本支持访问密码校验时才算“可以连”
    // 经桥接上线的设备：桥接点就是同一个公网出口下、内网地址等于 via 的那台
    let parent = '';
    if (h && h.info.via) for (const o of hosts.values()) if (o !== h && o.info.pub === h.info.pub && (o.info.lans || []).includes(h.info.via)) parent = o.info.id;
    out.push({
      id, name: (h && h.info.name) || d.name || '', platform: (h && h.info.platform) || d.platform || '', via: (h && h.info.via) || '', version: (h && h.info.version) || '',
      online: !!h, mine, guestOk: !!h && verAtLeast(h.info.version, 0, 10),
      // gp：它能不经服务器核对验证码 / 固定密码（协议第 3.6 节）。连接一律要过这一关，没有 gp 的老设备连不了
      gp: !!h && h.info.caps.includes('gpake1'),
      // norelay：端口隧道只走点对点（经服务器转发的隧道带不了控制端身份，已经停用）
      norelay: true,
      // c444：它能编哪几种真彩 4:4:4（null = 没报 / 不在线）：控制端连接前据此决定请不请求真彩
      c444: (h && h.info.c444) || null,
      // reach：它自报的网络适不适合点对点直连（规范 5.4；null = 没报 / 不在线）：控制端据此在列表里标“直连 / 中继”
      reach: (h && h.info.reach) || null,
      lan: (h && (h.info.lans || [])[0]) || '', parent,
      // 组网的虚拟 IP（分配过才有）；netOn：在线且开着组网
      vip: (d && d.vip) || '', netOn: !!h && !!h.info.net,
      // 它开放给组网的内网网段（子网路由，协议 9.6）：开着组网时才有；和公网出口一样只给设备的主人看
      subnets: (mine && h && h.info.net && h.info.subnets) || [],
      // 公网出口只给设备的主人看
      pub: (mine && h && h.info.pub) || '', seen: (d && d.last) || 0,
      // 设备身份指纹（设备公钥的摘要，和对方客户端里显示的一致）。老版本设备没有
      fp: idFp(d && d.idKey),
      // 离线、报过网卡、绑定了代发设备、自己能控制：可以远程开机
      wol: !h && !!(d && (d.nics || []).length && d.wolRelay) && canAccess(u, id),
      wolRelay: (d && d.wolRelay && canAccess(u, id) && devName(d.wolRelay)) || '',
      // 会议大屏（开过会议室模式的设备）：会议室名、谁能预约、大屏在不在线、在开会 / 在投屏
      room: d && d.room ? { name: d.room.name || '', bookable: d.room.bookable || 'owners', ...((meet.roomStatus(id)) || { online: false, busy: '' }) } : null,
    });
  };
  for (const [id, d] of Object.entries(data.devices)) if ((d.owners || []).includes(u.id)) add(id, true);
  for (const id of Object.keys(bookOf(u))) add(id, false);
  // 管理员还能看到其余所有登记过的设备（不算“同账号”，单独一组）；连接照样要那台设备的验证码 / 固定密码
  if (u.role === 'admin') {
    const n = out.length;
    for (const id of Object.keys(data.devices)) add(id, false);
    for (let i = n; i < out.length; i++) out[i].admin = true;
    // 设备簿里记着的别人的设备，对管理员同样免密码
    for (let i = 0; i < n; i++) if (!out[i].mine) out[i].admin = true;
  }
  return out;
};
const broadcastDevices = () => {
  clients.forEach((c) => tx(c, { type: 'devices', list: deviceList(c.user) }));
  broadcastNetPeers();
};

// ---------- 组网（docs/protocol.md 第 9 节） ----------
// 虚拟 IP：全服务器不重复，分配后跟着设备记录走。网段写错了就退回默认的
const netCidr = (() => {
  const parse = (c) => {
    const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\/(\d{1,2})$/.exec(String(c || ''));
    if (!m || m.slice(1, 5).some((x) => +x > 255) || +m[5] < 16 || +m[5] > 24) return null;
    const bits = +m[5], mask = (0xffffffff << (32 - bits)) >>> 0;
    return { base: ((((+m[1] << 24) | (+m[2] << 16) | (+m[3] << 8) | +m[4]) >>> 0) & mask) >>> 0, bits, size: 2 ** (32 - bits) };
  };
  const c = parse(config.net.cidr);
  if (!c) console.warn(`[组网] 配置里的网段 ${config.net.cidr} 不能用（只认 /16 ～ /24 的 IPv4 网段），改用 ${defaults.net.cidr}`);
  return c || parse(defaults.net.cidr);
})();
const ipStr = (n) => [n >>> 24, (n >>> 16) & 255, (n >>> 8) & 255, n & 255].join('.');
const ipNum = (s) => String(s || '').split('.').reduce((a, x) => ((a << 8) | (+x & 255)) >>> 0, 0);
const vipInNet = (ip) => /^\d+\.\d+\.\d+\.\d+$/.test(ip || '') && ((ipNum(ip) - netCidr.base) >>> 0) < netCidr.size;
// 给设备分一个虚拟 IP（已有且还在网段里的原样返回）。.0、.1 和广播地址不分；分完了返回空串
function netAssign(id) {
  const d = data.devices[id];
  if (!d) return '';
  if (vipInNet(d.vip)) return d.vip;
  const used = new Set(Object.values(data.devices).map((x) => x.vip).filter(Boolean));
  for (let i = 2; i < netCidr.size - 1; i++) {
    const ip = ipStr((netCidr.base + i) >>> 0);
    if ((i & 255) === 0 || (i & 255) === 255 || used.has(ip)) continue;
    d.vip = ip;
    saveData();
    tele.srv('net.assign', { dev: id, ip }, 'info');
    return ip;
  }
  console.warn('[组网] 虚拟 IP 分完了');
  return '';
}
// 认领码（/api/claim-code、device-claim）：只在内存里，10 分钟有效、用一次；一台设备同时只有一个。字符去掉了容易看混的
const claims = new Map(), CLAIM_TTL = 600e3, CLAIM_CHARS = 'ABCDEFGHJKMNPQRSTUVWXYZ23456789';
// 会议室票据（/api/room-ticket）：只在内存里，一台设备同时只有一张
const roomTickets = new Map(), ROOM_TICKET_TTL = 12 * 3600e3;
// 会议室（会议大屏）的登记信息：devices[id].room = { name, bookable: 'owners' | 'all' }。谁能预约：设备的所有者、管理员；
// bookable 为 all 时这台服务器上的所有账号都能约（设备得先有所有者）
const canBookRoom = (u, id) => {
  const d = data.devices[id];
  if (!u || !d || !d.room || !(d.owners || []).length) return false;
  return u.role === 'admin' || d.owners.includes(u.id) || d.room.bookable === 'all';
};
// 两个账号是不是互相接进了对方的组网（一方邀请、另一方接受）。只看这两个账号，不传递：甲和乙通、乙和丙通，甲和丙不通
const meshPartners = (x, y) => data.meshLinks.some((l) => l.on && ((l.a === x && l.b === y) || (l.a === y && l.b === x)));
// 两台设备能不能互通：都得有归属账号（登录过）；有共同的归属账号，或者各自的归属账号之间有接受了的邀请。
// 没有归属的设备不组网——以前“都没归属的互通”，在谁都能装客户端的站点上等于把互不相识的人放进同一个网
function netLinked(a, b) {
  const oa = (data.devices[a] || {}).owners || [], ob = (data.devices[b] || {}).owners || [];
  if (a === b || !data.devices[a] || !data.devices[b] || !oa.length || !ob.length) return false;
  return oa.some((o) => ob.includes(o)) || oa.some((x) => ob.some((y) => meshPartners(x, y)));
}
// 对端不是同账号的设备（靠邀请连进来的）时，它归哪个账号：给界面标出来
function netAcct(a, b) {
  const oa = (data.devices[a] || {}).owners || [], ob = (data.devices[b] || {}).owners || [];
  if (oa.some((o) => ob.includes(o))) return '';
  const y = ob.find((y) => oa.some((x) => meshPartners(x, y)));
  return (data.users.find((u) => u.id === y) || {}).name || '';
}
// 这台设备为什么组不了网：'login' = 没有归属账号。能组网时是空的
const netNeed = (id) => (((data.devices[id] || {}).owners || []).length ? '' : 'login');
// 一个账号看到的邀请：发出的、收到的
const meshLinksOf = (u) => data.meshLinks.filter((l) => l.a === u.id || l.b === u.id).map((l) => {
  const other = data.users.find((x) => x.id === (l.a === u.id ? l.b : l.a));
  return { id: l.id, name: (other && other.name) || '', dir: l.a === u.id ? 'out' : 'in', on: !!l.on, t: l.t };
});
// 邀请变了：名单重发；两边开着的控制台 / 客户端收到新的邀请列表
function meshLinksChanged(ids) {
  broadcastNetPeers();
  clients.forEach((c) => c.user && ids.includes(c.user.id) && tx(c, { type: 'mesh-links', list: meshLinksOf(c.user) }));
}
const netCapable = (h) => !!h && h.info.caps.includes('net1');
// 开放网段（子网路由，协议 9.6）：只认私有网段（10/8、172.16/12、192.168/16、100.64/10）里、前缀 8～32、
// 主机位为 0、不和组网自己的网段重叠的 IPv4 网段，最多 8 个。不合格的丢掉，不整条拒绝
const PRIVATE_NETS = [['10.0.0.0', 8], ['172.16.0.0', 12], ['192.168.0.0', 16], ['100.64.0.0', 10]].map(([a, b]) => ({ base: ipNum(a), bits: b }));
// maskOf 在下面远程开机那一节定义（调用时才用到）
const netsOverlap = (a, b) => { const m = maskOf(Math.min(a.bits, b.bits)); return ((a.base & m) >>> 0) === ((b.base & m) >>> 0); };
function normSubnets(list) {
  const out = [];
  for (const x of Array.isArray(list) ? list.slice(0, 32) : []) {
    const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\/(\d{1,2})$/.exec(typeof x === 'string' ? x : '');
    if (!m || m.slice(1, 5).some((v) => +v > 255) || +m[5] < 8 || +m[5] > 32) continue;
    const n = { base: ipNum(m.slice(1, 5).join('.')), bits: +m[5] };
    if (((n.base & maskOf(n.bits)) >>> 0) !== n.base) continue;
    if (!PRIVATE_NETS.some((p) => n.bits >= p.bits && netsOverlap(n, p))) continue;
    if (netsOverlap(n, netCidr)) continue;
    const s = `${ipStr(n.base)}/${n.bits}`;
    if (!out.includes(s)) out.push(s);
    if (out.length >= 8) break;
  }
  return out;
}
// 设备主人的档位里某项限额：几个主人取最宽的（null = 不限）；没有主人的设备不限（组网它本来就进不去）
function deviceCap(id, key) {
  const owners = ((data.devices[id] || {}).owners || []).map((o) => data.users.find((x) => x.id === o)).filter(Boolean);
  if (!owners.length) return null;
  let best = -1;
  for (const u of owners) {
    const v = plans.limit(u, key);
    if (v === null) return null;
    best = Math.max(best, v);
  }
  return best;
}
// 档位限额：组网设备数、开放网段数（协议 9.6 / 规范 11.1：开放什么由设备决定，服务方只能少转告）。
// 每个账号按设备登记的先后取前 N 台进网、按同样顺序取前 M 个开放网段；一台设备只要在任一个主人的额度里就算进网。
// 没有主人的设备不进网（必须登录）。结果给 netPeers 用：allowed = 进网的设备，subnets = 每台设备能转告的网段
function meshQuota() {
  const allowed = new Set(), subnets = new Map();
  const owned = new Map(); // 账号 id -> [设备 id]，按登记先后
  for (const [id, d] of Object.entries(data.devices)) {
    if (!d.vip) continue;
    const ow = d.owners || [];
    if (!ow.length) continue;
    for (const o of ow) (owned.get(o) || owned.set(o, []).get(o)).push(id);
  }
  for (const [uid, ids] of owned) {
    const u = data.users.find((x) => x.id === uid);
    if (!u) continue;
    ids.sort((a, b) => (data.devices[a].first || 0) - (data.devices[b].first || 0) || (a < b ? -1 : 1));
    const nCap = plans.limit(u, 'meshDevices'), sCap = plans.limit(u, 'meshSubnets');
    let left = sCap === null ? Infinity : sCap;
    for (const id of nCap === null ? ids : ids.slice(0, nCap)) {
      allowed.add(id);
      const h = hosts.get(id), mine = (h && h.info.net && h.info.subnets) || [];
      const take = mine.slice(0, Math.max(0, left));
      left -= take.length;
      subnets.set(id, [...new Set([...(subnets.get(id) || []), ...take])]);
    }
  }
  return { allowed, subnets };
}
// 一台设备看到的对端名单：分配过虚拟 IP 的、能互通的设备。on = 在线且开着组网。
// q：meshQuota() 的结果（批量下发时算一次传进来）；超出档位的设备不进名单，自己超了就是空名单
function netPeers(id, q = meshQuota()) {
  const out = [];
  if (!q.allowed.has(id)) return out;
  for (const [pid, d] of Object.entries(data.devices)) {
    if (!d.vip || !vipInNet(d.vip) || !netLinked(id, pid) || !q.allowed.has(pid)) continue;
    const h = hosts.get(pid);
    const on = netCapable(h) && !!h.info.net;
    // acct：对方是别的账号经邀请接进来的，这里是那个账号的名字（同账号的不带）
    const acct = netAcct(id, pid);
    out.push({ id: pid, ip: d.vip, name: (h && h.info.name) || d.name || '', on, pub: d.idKey || '', subnets: (on && q.subnets.get(pid)) || [], ...(acct ? { acct } : {}) });
  }
  return out.sort((x, y) => (x.id < y.id ? -1 : 1));
}
// 档位、档位表或豁免设置变了：组网名单按新额度重发（中继是实时按档位算的，不用推）
function planChanged() {
  try { broadcastNetPeers(); } catch {}
  // 控制端的“多久没操作自动暂停画面”跟着档位走
  clients.forEach((c) => c.user && tx(c, { type: 'plan', idlePause: plans.limit(c.user, 'idlePauseMin') || null }));
}
// 名单变了才发（设备上下线、改归属、开关组网都会走到这里）
function broadcastNetPeers() {
  const q = meshQuota();
  for (const [id, h] of hosts) {
    if (!netCapable(h)) continue;
    // need：这台设备现在组不了网的原因（'login' = 没登录账号）。新客户端看到就不开网卡、提示去登录；老客户端不认，名单是空的
    const need = netNeed(id);
    const s = JSON.stringify({ type: 'net-peers', list: netPeers(id, q), ...(need ? { need } : {}) });
    if (s === h.netSent) continue;
    h.netSent = s;
    h.ws.send(s);
  }
}
const extList = (u) => {
  const out = [];
  // 验证码只留在服务器这边核对，不随列表发出去；needCode 告诉主电脑“连它要先输副屏上显示的码”
  for (const c of clients) if (c.user && c.user.id === u.id && c.ext) { const { code, fails, ...pub } = c.ext; out.push({ ...pub, needCode: true }); }
  return out;
};

// ---------- 远程开机（Wake-on-LAN）----------
// 被控端在线时报上各网卡的 MAC / 内网地址 / 前缀长度，存在设备记录里（离线后仍保留）。
// 服务器自己在 NAS 上、和目标不在一个网段，广播出不去，所以要由目标同一局域网里另一台在线的被控端代发魔术包。
// 代发设备由用户手动绑定：目标在线时选一台候选设备“测试并绑定”，服务器让目标先监听，再让候选设备发包，
// 目标真的收到了自己的魔术包才保存绑定（devices[id].wolRelay）。开机时只经绑定的那台发。
// （以前按“同公网出口或同子网”自动挑，不同人家里都是 192.168.0.x 时会挑错）
const cleanNics = (v) => (Array.isArray(v) ? v : [])
  .filter((n) => n && /^[0-9a-f]{2}(:[0-9a-f]{2}){5}$/.test(String(n.mac || '').toLowerCase()) && /^\d{1,3}(\.\d{1,3}){3}$/.test(String(n.ip || '')) && Number.isInteger(n.prefix) && n.prefix >= 8 && n.prefix <= 30)
  .slice(0, 8).map((n) => ({ mac: n.mac.toLowerCase(), ip: n.ip, prefix: n.prefix }));
const ip4 = (s) => s.split('.').reduce((a, b) => a * 256 + (Number(b) & 255), 0) >>> 0;
const maskOf = (p) => (p <= 0 ? 0 : (0xffffffff << (32 - p)) >>> 0);
const sameNet = (a, b) => { const m = maskOf(Math.min(a.prefix, b.prefix)); return ((ip4(a.ip) & m) >>> 0) === ((ip4(b.ip) & m) >>> 0); };
const bcastOf = (n) => { const v = (ip4(n.ip) | ~maskOf(n.prefix)) >>> 0; return [24, 16, 8, 0].map((s) => (v >>> s) & 255).join('.'); };
const wakeCmd = (d, id) => ({ type: 'wake', macs: [...new Set((d.nics || []).map((n) => n.mac))], bcast: [...new Set((d.nics || []).map(bcastOf))], name: d.name || id });
const devName = (id) => (hosts.get(id) || { info: {} }).info.name || (data.devices[id] || {}).name || id;
function wolTarget(u, id) {
  const d = data.devices[id];
  if (!d || !canAccess(u, id)) throw new Error('没有这台设备的控制权限');
  return d;
}
// 能当代发设备的：在线、新版本、自己能控制的其它设备。同公网出口的排前面
function wolCandidates(u, id) {
  const d = wolTarget(u, id);
  const t = hosts.get(id);
  const pub = (t && t.info.pub) || d.pub || '';
  const nics = (t && t.info.nics) || d.nics || [];
  const out = [];
  for (const h of hosts.values()) {
    if (h.info.id === id || !h.info.canWake || !canAccess(u, h.info.id)) continue;
    const samePub = !!pub && h.info.pub === pub;
    const subnet = nics.some((a) => (h.info.nics || []).some((b) => sameNet(a, b)));
    out.push({ id: h.info.id, name: h.info.name, platform: h.info.platform, samePub, subnet, bound: d.wolRelay === h.info.id });
  }
  out.sort((a, b) => (b.samePub - a.samePub) || (b.subnet - a.subnet) || a.name.localeCompare(b.name));
  return { online: !!t, nics: nics.length, relay: d.wolRelay || '', relayName: d.wolRelay ? devName(d.wolRelay) : '', relayAt: d.wolRelayAt || 0, list: out };
}
// 正在进行的绑定测试：token → { resolve, ready, sent, relayWs, targetWs, cmd }
const wolTests = new Map();
function wolTest(u, id, relayId, ip) {
  const d = wolTarget(u, id);
  const t = hosts.get(id), r = hosts.get(relayId);
  if (!t) throw new Error('测试时要被叫醒的这台必须开着、在线：它要亲自确认收到了开机信号');
  if (!verAtLeast(t.info.version, 0, 12, 33)) throw new Error(`“${t.info.name}”的 SuperDesk 版本太旧（${t.info.version || '未知'}），升级到 0.12.33 或更新后才能测试`);
  if (!r || relayId === id) throw new Error('选的代发设备不在线');
  if (!r.info.canWake || !canAccess(u, relayId)) throw new Error('这台设备不能代发开机信号');
  if (!verAtLeast(r.info.version, 0, 12, 33)) throw new Error(`代发设备“${r.info.name}”的 SuperDesk 版本太旧（${r.info.version || '未知'}），升级到 0.12.33 或更新后才能测试`);
  if (!(t.info.nics || []).length) throw new Error('这台设备没有报上可用的网卡');
  for (const x of wolTests.values()) if (x.targetId === id) throw new Error('这台设备正在测试，稍等几秒');
  // 用目标此刻上报的网卡（在线时最新）
  const cmd = wakeCmd({ ...d, nics: t.info.nics }, id);
  const token = crypto.randomBytes(8).toString('hex');
  return new Promise((resolve) => {
    const done = (res) => {
      if (!wolTests.has(token)) return;
      clearTimeout(timer);
      wolTests.delete(token);
      if (res.ok) {
        d.wolRelay = relayId;
        d.wolRelayAt = Date.now();
        saveData();
        audit(u, 'wol-bind', `${d.name || id} ← ${r.info.name}`, ip);
        broadcastDevices();
      } else {
        audit(u, 'wol-test-fail', `${d.name || id} ← ${r.info.name}：${res.why}`, ip);
      }
      console.log(`[远程开机] 测试 ${r.info.name} → ${t.info.name}：${res.ok ? '收到' : res.why}`);
      resolve(res.ok ? { ok: true, relayName: r.info.name } : { ok: false, error: res.why });
    };
    const st = { targetId: id, ready: false, sent: -1, relayWs: r.ws, targetWs: t.ws, done, send: () => tx(r.ws, { ...cmd, token }) };
    wolTests.set(token, st);
    const timer = setTimeout(() => done({
      ok: false,
      why: !st.ready ? `“${t.info.name}”没有开始监听（可能正忙或版本不对）`
        : st.sent < 0 ? `代发设备“${r.info.name}”没有回应`
        : st.sent === 0 ? `代发设备“${r.info.name}”一个包也没发出去（它可能没有可用的局域网网卡）`
        : `“${t.info.name}”没有收到“${r.info.name}”发的开机信号：两台大概不在同一个局域网，或者中间的网络拦掉了广播`,
    }), 8000);
    tx(t.ws, { type: 'wol-listen', token, secs: 6 });
  });
}
function wakeDevice(u, id, ip) {
  const d = wolTarget(u, id);
  if (hosts.has(id)) throw new Error('这台设备已经在线');
  if (!(d.nics || []).length) throw new Error('这台设备还没有上报过网卡信息：要先升级到新版本并上线一次，之后才能远程开机');
  if (!d.wolRelay) throw new Error('还没有绑定代发开机信号的设备：先在这台设备开着的时候，到“远程开机设置”里选一台同一局域网的设备测试并绑定');
  const r = hosts.get(d.wolRelay);
  if (!r) throw new Error(`绑定的代发设备“${devName(d.wolRelay)}”现在不在线，没法发开机信号`);
  tx(r.ws, wakeCmd(d, id));
  audit(u, 'wake', (d.name || id) + ' 经 ' + r.info.name, ip);
  console.log(`[远程开机] ${u.name} -> ${d.name || id}，经 ${r.info.name}`);
  return { relays: [canAccess(u, r.info.id) ? r.info.name : '同一网络里的另一台设备'], macs: wakeCmd(d, id).macs.length };
}

// ---------- 带回执的请求（账号管理、设备授权、个人数据）----------
function api(u, m, ip) {
  const admin = u.role === 'admin';
  const need = () => {
    if (!admin) throw new Error('需要管理员权限');
  };
  const str = (v, max) => String(v == null ? '' : v).trim().slice(0, max);
  switch (m.type) {
    case 'userdata-set': {
      // 跟着账号走的数据：收藏、隧道配置。换一台电脑登录还在
      if (!['favorites', 'tunnels', 'book'].includes(m.key)) throw new Error('不支持的项目');
      if (JSON.stringify(m.value || null).length > 64 * 1024) throw new Error('数据太大');
      // 访问密码只记在控制端本机，不跟着账号走：设备簿里带着的一律去掉（老客户端还会传上来）
      (data.userdata[u.id] = data.userdata[u.id] || {})[m.key] = m.key === 'book' ? stripPass(m.value) : m.value;
      saveData();
      // 设备簿变了，这个账号看到的设备列表也跟着变
      if (m.key === 'book') clients.forEach((c) => c.user === u && tx(c, { type: 'devices', list: deviceList(u) }));
      return null;
    }
    case 'ext-list':
      return extList(u);
    case 'ext-pair': {
      const tid = str(m.targetExtId, 40), hid = str(m.hostDeviceId, 20);
      if (!canAccess(u, hid) || !hosts.has(hid)) throw new Error('主电脑不在线或无权限');
      let target = null;
      for (const c of clients) if (c.user && c.user.id === u.id && c.ext && c.ext.id === tid) { target = c; break; }
      if (!target) throw new Error('这块副屏已经离线或关掉了副屏页面');
      // 验证码：待命的副屏屏幕上显示 6 位数字，主电脑这边要照着输对才发邀请——证明发起的人看得见那块屏，
      // 光有同一个账号（或者拿到了令牌）不够。输错 5 次这个码作废，副屏换一个新的
      const code = str(m.code, 12).replace(/\D/g, '');
      if (!target.ext.code) throw new Error(target.ext.busy ? '这块副屏正在用着：先断开它，等它显示新的验证码再连' : '这块副屏现在没有可用的验证码：请在副屏上刷新待命页面');
      if (!code) throw new Error('需要输入副屏上显示的验证码（主电脑的 SuperDesk 太旧的话请先升级）');
      if (code.length !== target.ext.code.length || !crypto.timingSafeEqual(Buffer.from(code), Buffer.from(target.ext.code))) {
        target.ext.fails = (target.ext.fails || 0) + 1;
        tele.srv('ext.code-bad', { user: u.name, fails: target.ext.fails }, 'warn', { rate: 'ext.code-bad', max: 60 });
        if (target.ext.fails >= 5) { target.ext.code = ''; target.ext.fails = 0; tx(target, { type: 'ext-code-reset' }); throw new Error('验证码连续输错，已作废：请看副屏上新的验证码'); }
        throw new Error('验证码不对，请看副屏屏幕上显示的 6 位数字');
      }
      // 用过就作废：下次待命副屏会报一个新的
      target.ext.code = '';
      target.ext.fails = 0;
      const align = Number.isFinite(Number(m.align)) ? Math.max(0, Math.min(1, Number(m.align))) : 0.5;
      tx(target, { type: 'ext-invite', device: hid, name: devName(hid), pos: str(m.pos, 10) || 'right', rot: str(m.rot, 10) || 'auto', align });
      return { ok: true };
    }
    case 'ext-ctrl': {
      const tid = str(m.targetExtId, 40);
      let target = null;
      for (const c of clients) if (c.user && c.user.id === u.id && c.ext && c.ext.id === tid) { target = c; break; }
      if (!target) throw new Error('该副屏终端已离线');
      const align = m.align == null ? undefined : Math.max(0, Math.min(1, Number(m.align) || 0));
      tx(target, { type: 'ext-ctrl', action: str(m.action, 20), pos: str(m.pos, 10), rot: str(m.rot, 10), ...(align !== undefined ? { align } : {}) });
      return { ok: true };
    }
    case 'wallpaper-get':
      // 老版本控制端还会来要：壁纸不再经服务器（会话里设备直接给控制端），一律没有
      return null;
    case 'thumb-get':
      // 画面缩略图这个功能已经去掉（服务器不再留任何画面）；老版本控制端还会来要，一律没有
      return null;
    case 'device-bind': {
      // 客户端登录后把本机登记到这个账号名下。要带上设备私钥，证明这台设备确实在自己手里
      const d = data.devices[m.device];
      if (!d || !safeEq(sha256(String(m.secret || '')), d.secret)) throw new Error('设备验证失败');
      d.owners = d.owners || [];
      if (!d.owners.includes(u.id)) {
        // 档位限额：账号名下设备数（已经超了的不动，只是不能再加）
        const cap = plans.limit(u, 'devices');
        if (cap !== null && Object.values(data.devices).filter((x) => (x.owners || []).includes(u.id)).length >= cap) {
          throw new Error(`账号名下的设备已达档位上限（${cap} 台），可以在控制台“账号”页升级档位`);
        }
        d.owners.push(u.id);
        saveData();
        audit(u, 'device-bind', d.name || m.device, ip);
        broadcastDevices();
        meet.roomRefresh(m.device);
      }
      return null;
    }
    case 'device-claim': {
      // 凭设备上生成的认领码把它登记到自己名下。码输错按来源地址记失败（和登录共用限流）
      if (locked(ip)) throw new Error('尝试次数过多，请 15 分钟后再试');
      const code = str(m.code, 20).toUpperCase().replace(/[^A-Z0-9]/g, '');
      const c = claims.get(code), d = c && c.exp >= Date.now() ? data.devices[c.device] : null;
      if (!d) { noteFail(ip); throw new Error('认领码不对或已过期（10 分钟内有效，只能用一次）'); }
      d.owners = d.owners || [];
      if (!d.owners.includes(u.id)) {
        const cap = plans.limit(u, 'devices');
        if (cap !== null && Object.values(data.devices).filter((x) => (x.owners || []).includes(u.id)).length >= cap) {
          throw new Error(`账号名下的设备已达档位上限（${cap} 台），可以在控制台“账号”页升级档位`);
        }
        d.owners.push(u.id);
        saveData();
        audit(u, 'device-claim', d.name || c.device, ip);
      }
      claims.delete(code);
      broadcastDevices();
      meet.roomRefresh(c.device);
      return { device: c.device, name: d.name || '' };
    }
    case 'room-set': {
      // 会议室名、谁能预约：设备的所有者或管理员改
      const d = data.devices[m.device];
      if (!d || !d.room) throw new Error('这台设备不是会议室');
      if (!isOwner(u, m.device) && u.role !== 'admin') throw new Error('只有设备的主人能改');
      if (m.name !== undefined) d.room.name = str(m.name, 40).trim() || d.name || m.device;
      if (m.bookable === 'all' || m.bookable === 'owners') d.room.bookable = m.bookable;
      saveData();
      audit(u, 'room-set', `${d.room.name}（${d.room.bookable === 'all' ? '所有账号可约' : '仅主人可约'}）`, ip);
      broadcastDevices();
      meet.roomRefresh(m.device);
      return { name: d.room.name, bookable: d.room.bookable };
    }
    case 'room-off': {
      // 不再当会议室用：去掉会议室登记（预约里还留着的会议室会显示成空）
      const d = data.devices[m.device];
      if (!d || !d.room) return null;
      if (!isOwner(u, m.device) && u.role !== 'admin') throw new Error('只有设备的主人能改');
      delete d.room;
      saveData();
      broadcastDevices();
      return null;
    }
    case 'device-unbind': {
      const d = data.devices[m.device];
      if (!d || !safeEq(sha256(String(m.secret || '')), d.secret)) throw new Error('设备验证失败');
      if ((d.owners || []).includes(u.id)) {
        d.owners = d.owners.filter((x) => x !== u.id);
        saveData();
        audit(u, 'device-unbind', d.name || m.device, ip);
        broadcastDevices();
      }
      return null;
    }
    case 'wake':
      return wakeDevice(u, String(m.device || ''), ip);
    case 'wol-candidates':
      return wolCandidates(u, String(m.device || ''));
    case 'wol-test':
      return wolTest(u, String(m.device || ''), String(m.relay || ''), ip);
    case 'wol-unbind': {
      const id = String(m.device || ''), d = wolTarget(u, id);
      if (d.wolRelay) {
        audit(u, 'wol-unbind', `${d.name || id} ← ${devName(d.wolRelay)}`, ip);
        delete d.wolRelay;
        delete d.wolRelayAt;
        saveData();
        broadcastDevices();
      }
      return null;
    }
    case 'device-peek': {
      // 输入设备码访问之前先问一声：在不在线、叫什么、支不支持凭密码访问
      const h = hosts.get(String(m.device || ''));
      if (!h) throw new Error('设备不在线，或者设备码不对');
      return { id: h.info.id, name: h.info.name, platform: h.info.platform, mine: isOwner(u, h.info.id), guestOk: verAtLeast(h.info.version, 0, 10) };
    }
    // ---- 档位模板（server/plans.js；演示站，不接支付）----
    case 'plan-info':
      // 自己的档位、限额、本月用量，以及能看到的档位列表（给“账号”页的档位卡片）
      return { ...plans.info(u), plans: plans.visible(u), limitsDef: planMod.LIMITS, featuresDef: planMod.FEATURES };
    case 'plans-get':
      need();
      return { plans: data.plans, cfg: data.planCfg, limitsDef: planMod.LIMITS, featuresDef: planMod.FEATURES, defaults: planMod.DEFAULT_PLANS };
    case 'plans-set': {
      need();
      const list = plans.setPlans(m.plans);
      audit(u, 'plans-set', list.map((p) => p.name).join('、'), ip);
      planChanged();
      return list;
    }
    case 'plan-cfg': {
      need();
      if (m.adminExempt !== undefined) data.planCfg.adminExempt = !!m.adminExempt;
      saveData();
      audit(u, 'plan-cfg', `管理员${data.planCfg.adminExempt ? '不受' : '也受'}档位限制`, ip);
      planChanged();
      return data.planCfg;
    }
    case 'plan-assign': {
      need();
      const t = data.users.find((x) => x.id === m.id);
      if (!t) throw new Error('账号不存在');
      const days = Math.min(Math.max(parseInt(m.days, 10) || 0, 0), 3650);
      plans.assign(t, m.plan ? String(m.plan) : '', days, 'admin:' + u.name);
      saveData();
      audit(u, 'plan-assign', `${t.name} → ${m.plan ? plans.byId(String(m.plan)).name : '默认档'}${days ? '，' + days + ' 天' : ''}`, ip);
      planChanged();
      return publicUser(t);
    }
    case 'plan-usage':
      // 管理员看所有账号本月的档位和用量
      need();
      return data.users.map((x) => ({ id: x.id, name: x.name, ...plans.info(x) }));
    case 'usage-mine':
      // 个人流量统计：最近 N 天按天的中继用量 + 本月合计和额度
      return { daily: plans.daily(u.id, Math.min(Math.max(parseInt(m.days, 10) || 30, 1), 92)), ...plans.info(u), live: relayLive().filter((x) => x.uid === u.id) };
    case 'usage-platform': {
      // 平台流量统计：按天合计、本月按账号排行、正在走中继的连接
      need();
      const p = plans.platform(Math.min(Math.max(parseInt(m.days, 10) || 30, 1), 92));
      const name = (uid) => (uid === '-' ? '未归属（免登录 / 对不上会话）' : (data.users.find((x) => x.id === uid) || {}).name || uid);
      return {
        ...p, users: p.users.map((x) => ({ ...x, name: name(x.uid), plan: (data.users.find((y) => y.id === x.uid) || {}).plan || '' })),
        live: relayLive().map((x) => ({ ...x, name: x.uid ? name(x.uid) : '' })), turn: !!turnServer,
      };
    }
    case 'redeem-list':
      need();
      return data.redeems.map((x) => ({ ...x, by: (data.users.find((y) => y.id === x.by) || {}).name || '', users: data.users.filter((y) => y.planBy === 'redeem:' + x.code).map((y) => y.name) }));
    case 'redeem-add': {
      need();
      if (data.redeems.length >= 500) throw new Error('兑换码太多了，先删掉一些');
      if (!plans.byId(String(m.plan || ''))) throw new Error('要选一个档位');
      const abc = 'ABCDEFGHJKMNPQRSTUVWXYZ23456789';
      const code = 'R' + Array.from(crypto.randomBytes(11), (b) => abc[b % abc.length]).join('');
      const max = Math.min(Math.max(parseInt(m.max, 10) || 1, 1), 1000);
      const expDays = Math.min(Math.max(parseInt(m.expires, 10) || 0, 0), 3650);
      const r = {
        code, plan: String(m.plan), days: Math.min(Math.max(parseInt(m.days, 10) || 0, 0), 3650), max, used: 0,
        note: str(m.note, 40), created: Date.now(), expires: expDays ? Date.now() + expDays * 86400e3 : 0, by: u.id,
      };
      data.redeems.push(r);
      saveData();
      audit(u, 'redeem-add', `${code}（${plans.byId(r.plan).name}，${r.days ? r.days + ' 天' : '不过期'}，可用 ${max} 次）`, ip);
      return r;
    }
    case 'redeem-del': {
      need();
      data.redeems = data.redeems.filter((x) => x.code !== m.code);
      saveData();
      audit(u, 'redeem-del', String(m.code || ''), ip);
      return null;
    }
    case 'redeem': {
      // 用户自己输兑换码开通档位（演示站上“升级”的办法）。输错按来源地址记失败，和登录共用限流
      if (locked(ip)) throw new Error('尝试次数过多，请 15 分钟后再试');
      const code = str(m.code, 40).toUpperCase();
      const r = data.redeems.find((x) => safeEq(x.code, code));
      if (!r || (r.max && r.used >= r.max) || (r.expires && r.expires < Date.now()) || !plans.byId(r.plan)) {
        noteFail(ip);
        throw new Error('兑换码无效、已用完或已过期');
      }
      plans.assign(u, r.plan, r.days, 'redeem:' + r.code);
      r.used = (r.used || 0) + 1;
      saveData();
      audit(u, 'redeem', `${r.code} → ${plans.byId(r.plan).name}`, ip);
      planChanged();
      return plans.info(u);
    }
    case 'mesh-links':
      return meshLinksOf(u);
    case 'mesh-invite': {
      // 邀请另一个账号接进自己的组网：对方接受后，两个账号名下开着组网的设备互通
      if (locked(ip)) throw new Error('尝试次数过多，请 15 分钟后再试');
      const t = userByName(str(m.name, 40));
      // 账号名输错按来源地址记失败（和登录共用限流）：不能拿这个接口一个个试出站上有哪些账号
      if (!t || t.disabled) { noteFail(ip); throw new Error('没有这个账号'); }
      if (t.id === u.id) throw new Error('不用邀请自己：同一个账号下的设备本来就互通');
      const old = data.meshLinks.find((l) => (l.a === u.id && l.b === t.id) || (l.a === t.id && l.b === u.id));
      if (old && (old.on || old.a === u.id)) throw new Error(old.on ? '已经和这个账号互通了' : '已经邀请过，等对方接受');
      if (old) {
        // 对方先邀请了我：再邀请回去就是接受
        old.on = true;
      } else {
        if (data.meshLinks.filter((l) => l.a === u.id || l.b === u.id).length >= 50) throw new Error('邀请太多了，先清掉一些');
        data.meshLinks.push({ id: 'm' + crypto.randomBytes(6).toString('hex'), a: u.id, b: t.id, on: false, t: Date.now() });
      }
      saveData();
      audit(u, old ? 'mesh-accept' : 'mesh-invite', t.name, ip);
      meshLinksChanged([u.id, t.id]);
      return meshLinksOf(u);
    }
    case 'mesh-accept': {
      // 只有被邀请的一方能接受
      const l = data.meshLinks.find((x) => x.id === m.id && x.b === u.id);
      if (!l) throw new Error('这条邀请已经不在了');
      if (!l.on) {
        l.on = true;
        saveData();
        audit(u, 'mesh-accept', (data.users.find((x) => x.id === l.a) || {}).name || '', ip);
        meshLinksChanged([l.a, l.b]);
      }
      return meshLinksOf(u);
    }
    case 'mesh-remove': {
      // 两边都能删：撤回邀请、拒绝、或者断开已经互通的
      const l = data.meshLinks.find((x) => x.id === m.id && (x.a === u.id || x.b === u.id));
      if (l) {
        data.meshLinks = data.meshLinks.filter((x) => x !== l);
        saveData();
        audit(u, 'mesh-remove', (data.users.find((x) => x.id === (l.a === u.id ? l.b : l.a)) || {}).name || '', ip);
        meshLinksChanged([l.a, l.b]);
      }
      return meshLinksOf(u);
    }
    case 'invite-list':
      need();
      return data.invites.map((x) => ({ ...x, by: (data.users.find((y) => y.id === x.by) || {}).name || '', users: data.users.filter((y) => y.invite === x.code).map((y) => y.name) }));
    case 'invite-add': {
      need();
      if (data.invites.length >= 200) throw new Error('邀请码太多了，先删掉一些');
      // 去掉容易看混的字符（0/O、1/I/L）
      const abc = 'ABCDEFGHJKMNPQRSTUVWXYZ23456789';
      const code = Array.from(crypto.randomBytes(10), (b) => abc[b % abc.length]).join('');
      const max = Math.min(Math.max(parseInt(m.max, 10) || 1, 1), 1000);
      const days = Math.min(Math.max(parseInt(m.days, 10) || 0, 0), 3650);
      const inv = { code, note: str(m.note, 40), max, used: 0, created: Date.now(), expires: days ? Date.now() + days * 86400e3 : 0, by: u.id };
      // 可选：用这个码注册的账号直接挂上某个档位，planDays 天后到期（0 = 不过期）
      if (m.plan) {
        if (!plans.byId(String(m.plan))) throw new Error('没有这个档位');
        inv.plan = String(m.plan);
        inv.planDays = Math.min(Math.max(parseInt(m.planDays, 10) || 0, 0), 3650);
      }
      data.invites.push(inv);
      saveData();
      audit(u, 'invite-add', `${code}（可用 ${max} 次${days ? '，' + days + ' 天有效' : ''}）`, ip);
      return inv;
    }
    case 'invite-del': {
      need();
      data.invites = data.invites.filter((x) => x.code !== m.code);
      saveData();
      audit(u, 'invite-del', String(m.code || ''), ip);
      return null;
    }
    case 'password-change': {
      if (!safeEq(hashPw(String(m.old || ''), u.salt), u.hash)) throw new Error('原密码不对');
      if (String(m.new || '').length < 8) throw new Error('新密码至少 8 位');
      u.salt = rand(12);
      u.hash = hashPw(String(m.new), u.salt);
      u.ver = (u.ver || 0) + 1;
      saveData();
      audit(u, 'password-change', '', ip);
      return { token: makeToken(u) };
    }
    case 'users-list':
      need();
      return data.users.map(publicUser);
    case 'user-add': {
      need();
      const name = str(m.name, 30);
      if (!/^[A-Za-z0-9_.\-\u4e00-\u9fa5]{2,30}$/.test(name)) throw new Error('账号名 2–30 位，可用中文、字母、数字、下划线');
      if (userByName(name)) throw new Error('账号名已存在');
      if (String(m.password || '').length < 8) throw new Error('密码至少 8 位');
      const salt = rand(12);
      const nu = { id: 'u' + rand(6), name, salt, hash: hashPw(String(m.password), salt), role: m.role === 'admin' ? 'admin' : 'user', ver: 0, created: Date.now() };
      data.users.push(nu);
      saveData();
      audit(u, 'user-add', name, ip);
      return publicUser(nu);
    }
    case 'user-update': {
      need();
      const t = data.users.find((x) => x.id === m.id);
      if (!t) throw new Error('账号不存在');
      const admins = data.users.filter((x) => x.role === 'admin' && !x.disabled);
      const lastAdmin = t.role === 'admin' && !t.disabled && admins.length === 1;
      if (m.role !== undefined) {
        if (lastAdmin && m.role !== 'admin') throw new Error('至少要保留一个管理员');
        t.role = m.role === 'admin' ? 'admin' : 'user';
      }
      if (m.disabled !== undefined) {
        if (lastAdmin && m.disabled) throw new Error('至少要保留一个管理员');
        if (t.id === u.id && m.disabled) throw new Error('不能停用自己');
        t.disabled = !!m.disabled;
      }
      if (m.password !== undefined) {
        if (String(m.password).length < 8) throw new Error('密码至少 8 位');
        t.salt = rand(12);
        t.hash = hashPw(String(m.password), t.salt);
        t.ver = (t.ver || 0) + 1;
      }
      saveData();
      audit(u, 'user-update', `${t.name}${m.password !== undefined ? ' 重置密码' : ''}${m.disabled !== undefined ? (m.disabled ? ' 停用' : ' 启用') : ''}${m.role !== undefined ? ' 角色=' + t.role : ''}`, ip);
      // 被停用、被降级或改了密码的人：断开他现有的连接，让新权限立刻生效
      clients.forEach((c) => c.user === t && c !== m._ws && (m.disabled || m.password !== undefined || m.role !== undefined) && c.close());
      return publicUser(t);
    }
    case 'user-del': {
      need();
      const t = data.users.find((x) => x.id === m.id);
      if (!t) throw new Error('账号不存在');
      if (t.id === u.id) throw new Error('不能删除自己');
      if (t.role === 'admin' && data.users.filter((x) => x.role === 'admin' && !x.disabled).length === 1) throw new Error('至少要保留一个管理员');
      data.users = data.users.filter((x) => x !== t);
      delete data.userdata[t.id];
      for (const d of Object.values(data.devices)) if (d.owners) d.owners = d.owners.filter((o) => o !== t.id);
      data.meshLinks = data.meshLinks.filter((l) => l.a !== t.id && l.b !== t.id);
      saveData();
      audit(u, 'user-del', t.name, ip);
      clients.forEach((c) => c.user === t && c.close());
      // 它名下的设备没了归属、它的邀请也没了：设备列表和组网名单都要重发
      broadcastDevices();
      return null;
    }
    case 'devices-all':
      need();
      // 所有登记过的设备，包括不在线的（系统版本、架构：不在线的从上次上线时留下的环境记录里取）
      return Object.entries(data.devices).map(([id, d]) => ({
        id,
        os: hosts.get(id)?.info.os || String(((tele.envOf(id) || {}).env || {}).os || ''),
        arch: hosts.get(id)?.info.arch || String(((tele.envOf(id) || {}).env || {}).arch || ''),
        name: hosts.get(id)?.info.name || d.name || '',
        platform: hosts.get(id)?.info.platform || d.platform || '',
        online: hosts.has(id),
        owners: d.owners || [],
        version: hosts.get(id)?.info.version || '',
        first: d.first,
        last: d.last || 0,
      }));
    case 'device-assign': {
      need();
      const d = data.devices[m.device];
      if (!d) throw new Error('设备不存在');
      d.owners = [...new Set((Array.isArray(m.owners) ? m.owners : []).filter((id) => data.users.some((x) => x.id === id)))];
      saveData();
      audit(u, 'device-assign', `${d.name || m.device} → ${d.owners.map((id) => data.users.find((x) => x.id === id).name).join('、') || '仅管理员'}`, ip);
      broadcastDevices();
      return null;
    }
    case 'device-forget': {
      need();
      if (hosts.has(m.device)) throw new Error('设备在线时不能移除');
      const d = data.devices[m.device];
      delete data.devices[m.device];
      saveData();
      audit(u, 'device-forget', (d && d.name) || m.device, ip);
      return null;
    }
    case 'audit-get':
      need();
      return auditRing.slice(-200).reverse();
    // ---- 飞行记录仪：诊断数据的查询、标记、远程调级、拉日志（全部仅管理员）----
    case 'tele-overview':
    case 'tele-issues':
    case 'tele-issue':
    case 'tele-events':
    case 'tele-sessions':
    case 'tele-session':
    case 'tele-env':
      need();
      return tele.query(m.type.slice(5), m);
    case 'tele-issue-set': {
      need();
      const it = tele.issueSet(m);
      audit(u, 'tele-issue-set', `${it.key} → ${it.status}`, ip);
      return it;
    }
    case 'tele-debug-set': {
      need();
      // 让某台设备 / 某个浏览器 / 某个账号在一段时间里按更细的级别上报（live 为真时实时全量）
      const target = str(m.target, 60), h = hosts.get(target);
      if (h && !h.info.caps.includes('tele1')) throw new Error('这台设备的版本太旧，不支持');
      const list = tele.debugSet(m);
      audit(u, 'tele-debug-set', `${target} ${m.level === 'debug' ? 'debug' : 'info'}${m.live === true || m.live === 1 || m.live === '1' || m.live === 'true' ? ' 实时' : ''}`, ip);
      // 在线的被控端立刻生效（不在线的下次上线时在 ok 应答里拿到）；网页端在它下一次上报的应答里拿到
      hosts.forEach(pushTeleCfg);
      return list;
    }
    case 'tele-debug-list':
      need();
      return tele.debugList();
    case 'logs-pull': {
      need();
      // 让在线的被控端把它内存里最近的日志交上来（不用等它出错，也不用先开什么开关）
      const id = str(m.device, 20), h = hosts.get(id);
      if (!h) throw new Error('设备不在线');
      if (!h.info.caps.includes('tele1')) throw new Error('这台设备的版本太旧，不支持');
      audit(u, 'logs-pull', h.info.name, ip);
      return tele.logsPull({ device: id, n: m.n, level: m.level, which: m.which }, (msg) => tx(h.ws, msg), { ip: h.info.pub, build: h.info.version, user: u.name });
    }
    default:
      throw new Error('不支持的请求');
  }
}
const endedSessions = new Map();
function endSession(sid, from) {
  const s = sessions.get(sid);
  if (!s) return;
  sessions.delete(sid);
  // 会话结束后被控端还会补报“终端已关闭”之类的操作记录，留 2 分钟好对上是谁
  endedSessions.set(sid, { ...s, endedAt: Date.now() });
  for (const [k, v] of endedSessions) if (Date.now() - v.endedAt > 120e3) endedSessions.delete(k);
  // dur：这次会话从建立到结束的秒数
  tele.srv('sess.end', { by: from === s.client ? 'ctl' : from === s.host ? 'host' : 'srv', dur: Math.round((Date.now() - s.at) / 1000), dev: s.devId }, 'info', { sid, user: s.user.name });
  [s.client, s.host].forEach((ws) => ws !== from && tx(ws, { type: 'end', sid }));
}

const wssSignal = new WebSocketServer({ noServer: true, maxPayload: 256 * 1024 });
wssSignal.on('connection', (ws, req) => {
  let role = null;
  let deviceId = null;
  ws.alive = true;
  ws.on('pong', () => (ws.alive = true));
  const authTimer = setTimeout(() => !role && ws.close(), 8000);

  ws.on('message', (raw) => {
    let m;
    try {
      m = JSON.parse(raw);
    } catch {
      return;
    }
    if (!role) {
      const ip = ipOf(req);
      if (locked(ip)) return ws.close();
      const authed = m.type === 'auth' ? checkToken(m.token) : null;
      if (authed) {
        role = 'client';
        ws.user = authed;
        // 浏览器的安装标识（可选）：带了的话，这条连接上发来的旧诊断事件就能和它经 HTTP 报的事件对到一起
        if (typeof m.cid === 'string' && /^c-[\w.-]{3,38}$/.test(m.cid)) ws.cid = m.cid;
        clients.add(ws);
        ws.peerIp = ip;
        tx(ws, { type: 'ok', ice: iceServers(ip, false, 'u.' + authed.id), relayInfo: relayInfo(), meet: meet.info().enabled, user: publicUser(authed), userdata: data.userdata[authed.id] || {}, idlePause: plans.limit(authed, 'idlePauseMin') || null });
        tx(ws, { type: 'devices', list: deviceList(authed) });
      } else if (m.type === 'anon' && config.open.guest) {
        // 免登录的控制端（协议第 4.1 节）：只能找设备、和设备核对密码、转交握手。放不放行照旧由设备自己凭密码决定。
        // 限流按来源地址算：同一个地址最多 8 条这样的连接
        let n = 0;
        for (const c of wssSignal.clients) if (c.anonIp === ip) n++;
        if (n >= 8) { tx(ws, { type: 'denied', message: '这个地址的免登录连接太多了' }); return ws.close(); }
        role = 'anon';
        ws.anonIp = ip;
        ws.peerIp = ip;
        ws.user = { id: 'anon:' + ip, name: '未登录', role: 'anon' };
        // 只给打洞用的 STUN，不给中继（中继要登录）
        tx(ws, { type: 'ok', anon: true, ask: !!config.open.ask, ice: iceServers(ip).filter((x) => !x.username), idlePause: plans.limit(null, 'idlePauseMin') || null });
      } else if (m.type === 'host' && (config.open.host !== false || safeEq(m.key || '', data.hostKey)) && /^\d{9}$/.test(m.id || '')) {
        // 接入密钥只管“谁能把设备挂上来”，默认不要（config.open.host）。设备码和设备私钥绑定：
        // 首次注册时登记私钥的哈希，之后同一设备码必须带同一把私钥，防止冒充已有设备
        const keyed = safeEq(String(m.key || ''), data.hostKey);
        const secret = String(m.secret || '');
        if (!/^[A-Za-z0-9_-]{20,100}$/.test(secret)) {
          tx(ws, { type: 'denied', reason: 'upgrade', message: '客户端版本过旧，请升级' });
          return ws.close();
        }
        data.devices = data.devices || {};
        const known = data.devices[m.id];
        const h = sha256(secret);
        if (known && !safeEq(h, known.secret)) {
          noteFail(ip);
          tele.srv('login.fail', { kind: 'id-taken', dev: m.id }, 'warn', { ip, rate: 'login.fail', max: 100 });
          console.log(`[拒绝] ${ip} 用不匹配的私钥注册设备码 ${m.id}`);
          tx(ws, { type: 'denied', reason: 'id-taken' });
          return ws.close();
        }
        // 没带密钥挂上来的：按来源地址限数量（同时在线的、当天新登记的），免得被人拿来占设备码
        if (!keyed) {
          const cap = Math.max(1, Number(config.open.hostPerIp) || 30);
          let online = 0;
          for (const [hid, h0] of hosts) if (hid !== m.id && h0.ws.openIp === ip) online++;
          const day = Math.floor(Date.now() / 86400e3);
          const nr = newHostsByIp.get(ip);
          const fresh = nr && nr.day === day ? nr.n : 0;
          if (online >= cap || (!known && fresh >= cap)) {
            tele.srv('host.limit', { dev: m.id, online, fresh }, 'warn', { ip, rate: 'host.limit', max: 50 });
            tx(ws, { type: 'denied', reason: 'limit', message: '这个地址挂上来的设备太多了' });
            return ws.close();
          }
          if (!known) {
            if (newHostsByIp.size > 5000) newHostsByIp.clear();
            newHostsByIp.set(ip, { day, n: fresh + 1 });
          }
          ws.openIp = ip;
        }
        const devName = String(m.name || '未命名').slice(0, 40);
        const devPlat = String(m.platform || '').slice(0, 20);
        if (!known) {
          // 新设备默认只有管理员看得到，由管理员分配给具体的人
          data.devices[m.id] = { secret: h, first: Date.now(), name: devName, platform: devPlat, owners: [], last: Date.now() };
          saveData();
        } else if (known.name !== devName || known.platform !== devPlat || Date.now() - (known.last || 0) > 3600e3) {
          Object.assign(known, { name: devName, platform: devPlat, last: Date.now() });
          saveData();
        }
        // 网卡信息（远程开机用）：变了才写盘
        const nics = cleanNics(m.nics), pubIp = ip.replace(/^::ffff:/, ''), rec = data.devices[m.id];
        if (Array.isArray(m.nics) && nics.length && (JSON.stringify(rec.nics || []) !== JSON.stringify(nics) || rec.pub !== pubIp)) {
          Object.assign(rec, { nics, pub: pubIp });
          saveData();
        }
        // 设备身份公钥：验过签名才登记。换了公钥只记一笔、照样更新——拦不拦由钉住旧公钥的控制端决定
        const idKey = verifyIdent(m.id, m.ident);
        if (idKey && rec.idKey !== idKey) {
          if (rec.idKey) {
            console.log(`[设备身份] ${m.id} 的身份公钥变了（${idFp(rec.idKey)} → ${idFp(idKey)}）`);
            tele.srv('ident.changed', { dev: m.id, from: idFp(rec.idKey), to: idFp(idKey) }, 'warn', { ip });
          }
          rec.idKey = idKey;
          saveData();
        } else if (m.ident && !idKey) {
          tele.srv('ident.bad', { dev: m.id }, 'warn', { ip, rate: 'ident.bad', max: 50 });
        }
        role = 'host';
        deviceId = m.id;
        const old = hosts.get(deviceId);
        if (old) old.ws.close();
        hosts.set(deviceId, {
          ws,
          info: {
            id: deviceId,
            name: String(m.name || '未命名').slice(0, 40),
            platform: String(m.platform || '').slice(0, 20),
            via: String(m.via || '').slice(0, 60), // 经同内网的另一台被控端桥接上线时，这里是桥接点的地址
            // 设备自己报的内网地址（可能有几块网卡），和服务器看到的公网来源：用来在列表里显示，并把子内网设备挂到它的桥接点下面
            lans: (Array.isArray(m.lans) ? m.lans : []).filter((x) => typeof x === 'string' && /^[0-9a-fA-F:.]{3,45}$/.test(x)).slice(0, 6),
            pub: ip.replace(/^::ffff:/, ''),
            version: String(m.version || '').slice(0, 20),
            nics, canWake: Array.isArray(m.nics), // 能代发开机魔术包（新版本被控端）
            // 系统版本（如 "macOS 15.2"）、处理器架构、能力位（tele1 = 认识远程调级和拉日志这两条消息）。旧版本不报，都是空的
            os: String(m.os || '').slice(0, 80),
            arch: String(m.arch || '').slice(0, 20),
            caps: (Array.isArray(m.caps) ? m.caps : []).filter((x) => typeof x === 'string' && /^[\w.-]{1,20}$/.test(x)).slice(0, 16),
            // 能编哪几种真彩 4:4:4（0.12.90 起上线时就报；why = 都编不了的原因）。没报 = 不知道，控制端连上后再看
            c444: m.c444 && typeof m.c444 === 'object' ? { h264: m.c444.h264 === true, h265: m.c444.h265 === true, why: String(m.c444.why || '').slice(0, 200) } : null,
            // 组网开关（报了 net1 能力的设备才看这一项）
            net: m.net === true,
            // 开放给组网的内网网段（子网路由，协议 9.6）。运行中变了随 net-on 再报
            subnets: m.net === true ? normSubnets(m.subnets) : [],
            // 网络可达性（规范 5.4）。刚启动还没测出来时不带，之后用 reach 消息再报
            reach: normReach(m.reach),
          },
        });
        ws.peerIp = ip;
        const hi = hosts.get(deviceId).info;
        // 注册信息并进这台设备的环境记录：离线以后也查得到它是什么系统、哪一版
        tele.noteHost(deviceId, { name: hi.name, platform: hi.platform, version: hi.version, os: hi.os, arch: hi.arch, via: hi.via, caps: hi.caps, ...(hi.reach ? { reach: hi.reach.nat + (hi.reach.v6 ? '+v6' : '') } : {}) }, hi.version);
        tele.srv('host.online', { dev: deviceId, name: hi.name, ver: hi.version, platform: hi.platform, os: hi.os, arch: hi.arch, via: hi.via, ...(old ? { replaced: true } : {}) }, 'info', { ip, rate: 'host:' + deviceId, max: 60 });
        const teleCfg = tele.cfgFor({ id: deviceId, users: ownerNames(deviceId) });
        hosts.get(deviceId).teleCfg = JSON.stringify(teleCfg);
        // 认得组网的设备：分一个虚拟 IP（开关关着也给，界面要显示），随应答下发
        const vip = netCapable(hosts.get(deviceId)) ? netAssign(deviceId) : '';
        tx(ws, { type: 'ok', ice: iceServers(ip, true, 'd.' + m.id), latest: latestVersion, tele: teleCfg, ...(vip ? { net: { ip: vip, bits: netCidr.bits } } : {}) });
        broadcastDevices();
        console.log(`[被控端上线] ${m.name} (${deviceId})`);
      } else {
        if (m.type === 'host') {
          noteFail(ip);
          tele.srv('login.fail', { kind: 'host-key', dev: String(m.id || '').slice(0, 20) }, 'warn', { ip, rate: 'login.fail', max: 100 });
        }
        // 这家要接入密钥而对方没带对：说明原因，客户端好提示去填
        tx(ws, m.type === 'host' && /^\d{9}$/.test(m.id || '') ? { type: 'denied', reason: 'key', message: '这台服务器要接入密钥' } : { type: 'denied' });
        ws.close();
      }
      return;
    }

    if (role === 'client' && m.rid) {
      // 带回执的请求：结果或错误都按请求编号回给发起方
      // 有的请求要等被控端回话（测试远程开机），api 可能返回 Promise
      Promise.resolve().then(() => api(ws.user, { ...m, _ws: ws }, ipOf(req))).then(
        (data) => tx(ws, { type: 'reply', rid: m.rid, ok: true, data }),
        (e) => tx(ws, { type: 'reply', rid: m.rid, ok: false, error: e.message }),
      );
      return;
    }
    const ctl = role === 'client' || role === 'anon';
    if (m.type === 'connect' && ctl) {
      if (role === 'anon') {
        // 免登录的每个地址每分钟最多发起 20 次
        const now = Date.now(), t = (anonConnects.get(ws.anonIp) || []).filter((x) => now - x < 60e3);
        if (t.length >= 20) return tx(ws, { type: 'error', message: '尝试太频繁，请稍后再试' });
        t.push(now); anonConnects.set(ws.anonIp, t);
      }
      const h = hosts.get(m.device);
      if (!h) return tx(ws, { type: 'error', message: '设备不在线，或者设备码不对' });
      const tunnel = !!(m.opts && m.opts.tunnel);
      // 所有连接（自己账号的设备、管理员也一样）都要那台设备的验证码 / 固定密码：控制端先和设备直接核对
      // （协议第 3.6 节，密码不经过这里），connect 里只带 gp 标记；放不放行由设备凭通行票和身份签名决定。
      // guest 只表示“不是这个账号的设备”：设备据此决定要不要弹同意、能不能改它的设置
      const guest = !canAccess(ws.user, m.device);
      if (!h.info.caps.includes('gpake1')) return tx(ws, { type: 'error', message: '对方的客户端版本太旧，请让对方先升级' });
      if (m.gp !== true) return tx(ws, { type: 'error', code: 'need-pass', gp: true, message: '需要这台设备的验证码或固定密码' });
      // 隧道能进到对方内网：只给自己账号的设备，以及自己主动加了标记的设备
      // 免登录的没有设备簿，不拦：对方设备自己的隧道开关和“来访要本机同意”照样管着
      if (role !== 'anon' && guest && tunnel && !(bookOf(ws.user)[m.device] || {}).tag) return tx(ws, { type: 'error', message: '只有自己账号的设备，或者加了分组标记的设备才能开隧道' });
      // 档位限额：同一台设备同时连几个控制端（按设备主人里档位最高的算；隧道不算）
      if (!tunnel) {
        const cap = deviceCap(m.device, 'viewers');
        if (cap !== null) {
          let n = 0;
          for (const s of sessions.values()) if (s.devId === m.device && !s.tunnel) n++;
          if (n >= cap) return tx(ws, { type: 'error', code: 'plan-limit', message: `这台设备同时连接的控制端已达档位上限（${cap} 个）` });
        }
      }
      const sid = crypto.randomUUID();
      const o = m.opts && typeof m.opts === 'object' ? m.opts : {};
      const fromIp = ipOf(req).replace(/^::ffff:/, '');
      sessions.set(sid, { client: ws, host: h.ws, dev: h.info.name, devId: h.info.id, user: ws.user, ip: ipOf(req), at: Date.now(), tunnel });
      // 每次会话都记（以前只有开了诊断模式才记）：谁、从哪、连哪台、对方什么版本、两端是不是同一个公网出口、用的什么参数
      tele.srv('sess.start', {
        user: ws.user.name, userIp: fromIp, dev: h.info.id, devName: h.info.name, devVer: h.info.version, devIp: h.info.pub, devVia: h.info.via, devOs: h.info.os,
        sameNat: fromIp === h.info.pub, guest,
        mode: String(o.mode || '').slice(0, 20), fps: Number(o.fps) || 0, kbps: Number(o.kbps) || 0, res: Number(o.res) || 0, h265: !!o.h265, view: !!o.view, tunnel,
      }, 'info', { sid, user: ws.user.name, ip: fromIp });
      tx(ws, { type: 'session', sid, device: h.info });
      tx(h.ws, { type: 'session', sid, opts: m.opts || {}, from: `${ws.user.name}（${fromIp}）`, gp: true, ...(guest ? { guest: true } : {}) });
      audit(ws.user, tunnel ? 'tunnel' : 'connect', h.info.name + (guest ? '（别人的设备）' : ''), fromIp);
      console.log(`[会话开始] ${ws.user.name}@${fromIp} -> ${h.info.name}`);
    } else if (m.type === 'signal') {
      const s = sessions.get(m.sid);
      if (!s) return;
      if (ws === s.client) tx(s.host, m);
      else if (ws === s.host) tx(s.client, m);
    } else if (m.type === 'end') {
      const s = sessions.get(m.sid);
      if (s && (ws === s.client || ws === s.host)) endSession(m.sid, ws);
    } else if (m.type === 'thumb') {
      // 老版本控制端在会话中交的画面缩略图：功能已去掉，不收不存
    } else if (m.type === 'audit' && role === 'host') {
      // 被控端报上来的操作记录（远程终端的打开 / 关闭 / 被拒）：记在发起这次会话的账号名下
      const s = sessions.get(m.sid) || endedSessions.get(m.sid);
      if (!s || s.host !== ws || !['term-open', 'term-close', 'term-denied', 'privacy-on', 'privacy-off', 'privacy-denied', 'pair-code'].includes(m.action)) return;
      audit(s.user, m.action, `${s.dev}：${String(m.detail || '').slice(0, 200)}`, s.ip);
    } else if (m.type === 'pair' && ctl) {
      // 验证码 / 固定密码的核对（docs/protocol.md 第 3.6 节）：原样转给设备。密码不经过这里，服务器只管限流
      const dev = String(m.device || ''), d = m.data && typeof m.data === 'object' && !Array.isArray(m.data) ? m.data : null;
      const sid = d ? String(d.sid || '').slice(0, 64) : '';
      const fail = (why) => tx(ws, { type: 'pair', device: dev, data: { v: 1, sid, err: why } });
      if (!d || !sid || JSON.stringify(d).length > 2048) return fail('配对消息格式不对');
      const h = hosts.get(dev);
      if (!h) return fail('设备不在线');
      const fromIp = ipOf(req).replace(/^::ffff:/, '');
      // 只剩 data.k = "guest" 这一种（短码配对已经去掉）。谁都可以发起，设备自己决定认不认；
      // acct 告诉设备来的是不是它自己账号（或管理员）的人：设备设成“仅同账号”时只认这些人
      if (d.k === 'guest') {
        const gfail = (why, code) => tx(ws, { type: 'pair', device: dev, data: { v: 1, k: 'guest', sid, err: why, ...(code ? { code } : {}) } });
        // nogp：设备太旧，只会核对经服务器带过去的密码——这条老路已经停用，控制端据此提示对方升级
        if (!h.info.caps.includes('gpake1')) return gfail('对方的客户端版本太旧，请让对方先升级', 'nogp');
        if (d.step === 1) {
          // 和老办法同一个限额：同一个账号 10 分钟内最多试 20 次；另外每台设备每分钟 10 轮
          const now = Date.now();
          const g = (guestTries.get(ws.user.id) || []).filter((t) => now - t < 600e3);
          const t = (pairTries.get(dev) || []).filter((x) => now - x < 60e3);
          if (g.length >= 20 || t.length >= 10) return gfail('尝试太频繁，请稍后再试');
          g.push(now); t.push(now);
          guestTries.set(ws.user.id, g); pairTries.set(dev, t);
          tele.srv('guest.try', { dev, user: ws.user.name }, 'info', { ip: fromIp, rate: 'guest', max: 60 });
        }
        // 当面同意（规范 3.5）：不知道密码的人请设备前的人点“接受”。服务器只转交、限流，同意不同意由设备本机的人决定；
        // 两头各显示一个核对码（由双方的公钥和随机数算出），服务器换不了人。noask：这条路走不通，控制端据此只让输密码
        if (d.step === 'ask') {
          if (!h.info.caps.includes('ask1')) return gfail('对方的设备不支持请求连接（版本太旧，或者是不带界面的版本），请输入验证码或固定密码', 'noask');
          if (role === 'anon' && !config.open.ask) return gfail('没有登录不能请对方同意：请先登录，或者输入验证码 / 固定密码', 'noask');
          if (!askAllowed(ws.user.id, dev)) return gfail('请求太频繁，请过几分钟再试，或者输入验证码 / 固定密码', 'busy');
          tele.srv('guest.ask', { dev, user: ws.user.name }, 'info', { ip: fromIp, rate: 'guest.ask', max: 60 });
        }
        ws.pairId = ws.pairId || rand(9);
        return tx(h.ws, { type: 'pair', from: ws.pairId, who: `${ws.user.name}（${fromIp}）`, acct: canAccess(ws.user, dev), data: d });
      }
      return fail('短码配对已经停用，请用这台设备的验证码或固定密码连接');
    } else if (m.type === 'tunnel-relay-deny' && role === 'host') {
      // 设备不接受这次经服务器转发的隧道（锁定模式）：马上关掉等着的那一头，不让它干等 15 秒
      const p = pendingRelays.get(String(m.rid || ''));
      if (p && p.device === deviceId) { pendingRelays.delete(String(m.rid)); clearTimeout(p.timer); p.client.resume(); p.client.close(4003, 'norelay'); }
    } else if (m.type === 'reach' && role === 'host') {
      // 设备的网络可达性变了（换了网络、刚测出来）：更新设备列表。不合规的当没报
      const h = hosts.get(deviceId);
      if (!h || h.ws !== ws) return;
      const r = normReach(m);
      if (JSON.stringify(r) === JSON.stringify(h.info.reach)) return;
      // 正常只在换网络时才变；一条连接上变太多次的不再理会（每次都要重发所有人的设备列表）
      if ((ws.reachN = (ws.reachN || 0) + 1) > 60) return;
      h.info.reach = r;
      tele.srv('host.reach', { dev: deviceId, nat: r ? r.nat : '', v6: !!(r && r.v6) }, 'info', { rate: 'host.reach:' + deviceId, max: 20 });
      broadcastDevices();
    } else if (m.type === 'net-on' && role === 'host') {
      const h = hosts.get(deviceId);
      if (!h || h.ws !== ws || !netCapable(h)) return;
      // subnets：开放的网段（协议 9.6）。关着组网时一律当没有；老设备不带这个字段，等于没开放
      const on = m.on === true, subnets = on ? normSubnets(m.subnets) : [];
      if (h.info.net === on && JSON.stringify(h.info.subnets || []) === JSON.stringify(subnets)) return;
      h.info.net = on;
      h.info.subnets = subnets;
      tele.srv('net.switch', { dev: deviceId, on, subnets: subnets.join(',') }, 'info', { rate: 'net.switch:' + deviceId, max: 20 });
      broadcastDevices();
    } else if (m.type === 'net' && role === 'host') {
      // 组网信令：只在能互通、都在线、都开着组网的两台设备之间原样转交；内容（SDP、签名）服务器不看
      const h = hosts.get(deviceId), to = String(m.to || ''), t = hosts.get(to);
      if (!h || h.ws !== ws) return;
      const now = Date.now();
      if (now - (ws.netT0 || 0) > 10000) { ws.netT0 = now; ws.netN = 0; }
      if (++ws.netN > 200) return;
      const fail = (why) => tx(ws, { type: 'net', from: to, data: { k: 'err', why } });
      if (!m.data || typeof m.data !== 'object' || Array.isArray(m.data) || JSON.stringify(m.data).length > 16384) return;
      if (!netCapable(h) || !h.info.net) return fail('本机没开组网');
      if (netNeed(deviceId)) return fail('要先登录账号才能组网');
      if (!netLinked(deviceId, to)) return fail('不是可以互通的设备');
      if (!t) return fail('对方不在线');
      if (!netCapable(t) || !t.info.net) return fail('对方没开组网');
      tx(t.ws, { type: 'net', from: deviceId, data: m.data });
    } else if (m.type === 'pair' && role === 'host') {
      const to = String(m.to || '');
      // 免登录的控制端不在 clients 里（那个集合收的是登录过的，会收到设备列表、换新的中继凭证），所以在所有信令连接里找
      for (const c of wssSignal.clients) {
        if (!to || c.pairId !== to) continue;
        tx(c, { type: 'pair', device: deviceId, data: m.data });
        // 设备前的人点了“接受”：记一笔，账号的操作记录里看得到是谁凭同意进去的
        if (m.data && m.data.k === 'guest' && m.data.step === 'ask-done' && m.data.ok === true) {
          tele.srv('guest.ask.ok', { dev: deviceId, user: c.user && c.user.name }, 'info');
          audit(c.user, 'ask', `${(hosts.get(deviceId) || { info: {} }).info.name || deviceId}：对方在设备上同意了连接请求`, c.peerIp || '');
        }
        if (m.data && m.data.ok && m.data.k !== 'guest') {
          tele.srv('pair.ok', { dev: deviceId, user: c.user && c.user.name, fp: String(m.data.fp || '').slice(0, 30) }, 'info');
          audit(c.user, 'pair', `${(hosts.get(deviceId) || { info: {} }).info.name || deviceId}：用配对码加入授权名单（指纹 ${String(m.data.fp || '').slice(0, 30)}）`, c.peerIp || '');
        }
        break;
      }
    } else if (['wol-ready', 'wol-sent', 'wol-heard'].includes(m.type) && role === 'host') {
      // 远程开机绑定测试的进展：目标开始监听了 → 让代发设备发；代发设备发了几个；目标收没收到
      const st = wolTests.get(String(m.token || ''));
      if (!st) return;
      if (m.type === 'wol-ready' && st.targetWs === ws && !st.ready) { st.ready = true; st.send(); }
      else if (m.type === 'wol-sent' && st.relayWs === ws) st.sent = Number(m.sent) || 0;
      else if (m.type === 'wol-heard' && st.targetWs === ws) {
        if (m.ok) st.done({ ok: true });
        else if (m.error) st.done({ ok: false, why: `被叫醒的这台：${String(m.error).slice(0, 200)}` });
        // 没收到且没出错：交给超时那边按进展给出原因
      }
    } else if (m.type === 'ext-ready' && role === 'client') {
      const prev = ws.ext || {};
      // 忙着（已经连上主电脑）时报来的不带码；待命时带 6 位数字。码没变就接着算输错次数
      const code = /^\d{6}$/.test(String(m.code || '')) ? String(m.code) : '';
      ws.ext = {
        code,
        fails: code && code === prev.code ? prev.fails || 0 : 0,
        id: String(m.id || '').slice(0, 40) || crypto.randomUUID(),
        name: String(m.name || '副屏终端').slice(0, 40),
        w: Number(m.w) || 0,
        h: Number(m.h) || 0,
        dpr: Number(m.dpr) || 1,
        pos: String(m.pos || 'right').slice(0, 10),
        rot: String(m.rot || 'auto').slice(0, 10),
        align: Number.isFinite(Number(m.align)) ? Math.max(0, Math.min(1, Number(m.align))) : 0.5,
        busy: !!m.busy,
        ip: ipOf(req).replace(/^::ffff:/, ''),
        at: Date.now(),
      };
      // 同一个编号只留最新的这条：同一个标签页里之前那个副屏页面的连接可能还没断
      // （页面被浏览器留在前进 / 后退缓存里，连接还应答心跳），不清掉主电脑那边就会多出一块连不上的屏
      for (const c of clients) if (c !== ws && c.ext && c.ext.id === ws.ext.id && c.user && ws.user && c.user.id === ws.user.id) delete c.ext;
    } else if (m.type === 'ext-off' && role === 'client') {
      delete ws.ext;
    } else if (m.type === 'diag') {
      // 每条连接每 10 秒最多 80 条；会话已结束后补报的最后几条也收（sid 只用来归类）
      const now = Date.now();
      if (now - (ws.diagAt || 0) > 10000) { ws.diagAt = now; ws.diagN = 0; }
      if (++ws.diagN > 80) return;
      // 旧的“诊断模式”事件（两端都会发）：事件名加 diag. 前缀写进同一个库。
      // 控制端这条连接上不知道浏览器的安装标识，用账号编号顶替；构建号留空，免得会话摘要把它当成控制端的版本
      if (role === 'client') tele.diag({ src: 'remote', id: ws.cid || 'ws-' + ws.user.id, user: ws.user.name, ip: ipOf(req), build: '' }, m);
      else tele.diag({ src: 'agent', id: deviceId, ip: ipOf(req), build: (hosts.get(deviceId) || { info: {} }).info.version || '' }, m);
    } else if (m.type === 'tele' && role === 'host') {
      // 被控端的常开上报：环境指纹、warn 以上的日志、会话摘要、事故整包。每条连接 10 分钟最多 8MB
      const now = Date.now();
      if (now - (ws.teleAt || 0) > 600e3) { ws.teleAt = now; ws.teleBytes = 0; }
      if ((ws.teleBytes += raw.length) > 8 * 1024 * 1024) return;
      tele.ingestAgent({ id: deviceId, ip: ipOf(req), build: (hosts.get(deviceId) || { info: {} }).info.version || '' }, m);
    } else if (m.type === 'logs-data' && role === 'host') {
      // 被控端应答 logs-pull：分块回来的日志行
      tele.logsData(deviceId, m);
    }
  });

  ws.on('close', (code) => {
    clearTimeout(authTimer);
    clients.delete(ws);
    for (const [sid, s] of sessions) if (s.client === ws || s.host === ws) {
      // 会话还在、其中一方的信令连接先断了（1006 = 没有正常关闭，多半是网络断了或进程没了）
      tele.srv('ws.closed', { side: s.client === ws ? 'ctl' : 'host', code, dev: s.devId }, 'warn', { sid, user: s.user.name });
      endSession(sid, ws);
    }
    if (role === 'host' && hosts.get(deviceId)?.ws === ws) {
      const hi = hosts.get(deviceId).info;
      tele.srv('host.offline', { dev: deviceId, name: hi.name, ver: hi.version, platform: hi.platform, os: hi.os, via: hi.via, code }, 'info', { ip: hi.pub, rate: 'host:' + deviceId, max: 60 });
      hosts.delete(deviceId);
      broadcastDevices();
      console.log(`[被控端离线] ${deviceId}`);
    }
  });
});

setInterval(() => {
  wssSignal.clients.forEach((ws) => {
    if (!ws.alive) return ws.terminate();
    ws.alive = false;
    ws.ping();
  });
}, 30000);

// ---------- SSH 网关 ----------
const wssSsh = new WebSocketServer({ noServer: true, maxPayload: 1024 * 1024 });
wssSsh.on('connection', (ws, req) => {
  let ssh = null;
  let stream = null;
  const fail = (msg) => {
    tx(ws, { type: 'error', message: msg });
    ws.close();
  };
  const timer = setTimeout(() => !ssh && ws.close(), 15000);

  ws.on('message', (raw, isBinary) => {
    if (isBinary) {
      if (stream) stream.write(raw);
      return;
    }
    let m;
    try {
      m = JSON.parse(raw);
    } catch {
      return;
    }
    if (m.type === 'open' && !ssh) {
      const su = checkToken(m.token);
      if (!su) return fail('未登录');
      // SSH 网关能从服务器所在的网络连任意主机，只开放给管理员
      if (su.role !== 'admin') return fail('SSH 网关只有管理员可以使用');
      audit(su, 'ssh', String(m.host || '').slice(0, 80), ipOf(req));
      const host = String(m.host || '').trim();
      const allow = config.ssh.allowHosts;
      if (!host) return fail('缺少主机地址');
      if (allow.length && !allow.includes(host)) return fail('该主机不在允许列表内');
      ssh = new SSHClient();
      ssh
        .on('ready', () => {
          ssh.shell({ term: 'xterm-256color', cols: m.cols || 80, rows: m.rows || 24 }, (err, s) => {
            if (err) return fail('无法打开终端: ' + err.message);
            stream = s;
            tx(ws, { type: 'ready' });
            const out = (d) => ws.readyState === 1 && ws.send(d, { binary: true });
            s.on('data', out);
            s.stderr.on('data', out);
            s.on('close', () => ws.close());
          });
        })
        .on('keyboard-interactive', (_n, _i, _l, prompts, finish) => finish(prompts.map(() => m.password || '')))
        .on('error', (err) => fail('SSH 连接失败: ' + err.message))
        .on('close', () => ws.close());
      try {
        ssh.connect({
          host,
          port: Number(m.port) || 22,
          username: String(m.username || ''),
          password: m.password || undefined,
          privateKey: m.privateKey || undefined,
          passphrase: m.passphrase || undefined,
          tryKeyboard: true,
          readyTimeout: 12000,
          keepaliveInterval: 20000,
        });
        console.log(`[SSH] ${ipOf(req)} -> ${m.username}@${host}:${Number(m.port) || 22}`);
      } catch (e) {
        fail('SSH 参数错误: ' + e.message);
      }
    } else if (m.type === 'resize' && stream) {
      stream.setWindow(m.rows, m.cols, 0, 0);
    }
  });
  ws.on('close', () => {
    clearTimeout(timer);
    if (ssh) ssh.end();
  });
});

// ---------- 隧道中继（兜底）----------
// 端口隧道平时走 WebRTC 数据通道（点对点，打不通走 TURN）。连 UDP 都不通的网络里，
// 控制端改连这里：/tunnel?token=登录令牌&device=设备码。服务器通知被控端回连 /tunnel?rid=…&id=…&secret=…，
// 然后把两条 WebSocket 对接起来原样转发。隧道内的多路复用和流控由两端自己做，服务器只管搬运。
const pendingRelays = new Map(); // rid -> { client, device, timer }
const wssTunnel = new WebSocketServer({ noServer: true, maxPayload: 1024 * 1024 });
function pipeWs(a, b) {
  const HIGH = 4 * 1024 * 1024;
  a.on('message', (d, isBinary) => {
    if (b.readyState !== 1) return;
    b.send(d, { binary: isBinary });
    // 对面发不动时暂停读这一边，避免在服务器内存里越积越多
    if (b.bufferedAmount > HIGH) {
      a.pause();
      const iv = setInterval(() => {
        if (b.readyState !== 1 || b.bufferedAmount < HIGH / 4) (clearInterval(iv), a.resume());
      }, 20);
    }
  });
  a.on('close', () => b.close());
  a.on('error', () => b.close());
}
// 保活：隧道空闲时这两条连接上一个字节都没有，时间一长会被沿途的路由器悄悄掐掉，而两头都还以为连着，
// 之后经它发的数据全部石沉大海。所以每 25 秒探一次：既让连接上一直有流量，也能发现已经死掉的连接并关掉
// （关掉后对接的另一头随之关闭，控制端下次用隧道时会重新建立）。75 秒内既没应答也没数据才算死
const tunnelSockets = new Set();
function watchTunnel(ws) {
  ws.lastSeen = Date.now();
  ws.on('pong', () => { ws.lastSeen = Date.now(); });
  ws.on('message', () => { ws.lastSeen = Date.now(); });
  ws.on('close', () => tunnelSockets.delete(ws));
  tunnelSockets.add(ws);
}
setInterval(() => {
  const now = Date.now();
  for (const ws of tunnelSockets) {
    if (ws.readyState !== 1) { tunnelSockets.delete(ws); continue; }
    // 被暂停读取的连接（还没对接好，或对面发不动）收不到应答，不算它超时
    if (ws.isPaused) { ws.lastSeen = now; continue; }
    if (now - ws.lastSeen > 75000) {
      console.log('[隧道中继] 连接 75 秒没有应答，关闭');
      ws.terminate();
      continue;
    }
    try { ws.ping(); } catch {}
  }
}, 25000);

wssTunnel.on('connection', (ws, req) => {
  const q = new URL(req.url, 'http://x').searchParams;
  ws.on('error', () => {});
  watchTunnel(ws);
  if (q.get('rid')) {
    // 被控端回连：必须是被点名的那台设备，并带着它注册时的设备私钥
    const p = pendingRelays.get(q.get('rid'));
    const known = (data.devices || {})[q.get('id')];
    if (!p || p.device !== q.get('id') || !known || !safeEq(sha256(String(q.get('secret') || '')), known.secret)) return ws.close();
    pendingRelays.delete(q.get('rid'));
    clearTimeout(p.timer);
    if (p.client.readyState !== 1) return ws.close();
    pipeWs(p.client, ws);
    pipeWs(ws, p.client);
    p.client.resume();
    console.log(`[隧道中继] ${ipOf(req)} <-> ${p.device}`);
    return;
  }
  // 控制端
  const device = String(q.get('device') || '');
  const h = hosts.get(device);
  const tu = checkToken(q.get('token') || '');
  if (!tu || !h) return ws.close(4001, 'unauthorized');
  // 经服务器转发的隧道带不了控制端身份、核对不了密码：所有连接都要密码以后一律不接（端口隧道只走点对点）
  return ws.close(4003, 'norelay');
});

// ---------- 会议（server/meet.js）：房间 + 转发，信令走 /meet ----------
// 会议录制（server/record.js）：服务器“不落盘音视频”的明确例外，要装了 FFmpeg、主持人亲手开始才会录
const recorder = config.meet.enabled === false ? null : require('./record').createRecorder({
  config: config.meet.record,
  dataDir: DATA_DIR,
  secret: data.secret + '.rec',
  note: (ev, d) => tele.srv(ev, d, 'info', { rate: ev, max: 200 }),
});
if (recorder && !recorder.available && config.meet.record && config.meet.record.enabled !== false) console.log('[会议] 没有录制功能：' + recorder.why);
process.on('exit', () => { try { recorder && recorder.abort(); } catch {} });
const meet = require('./meet').createMeet({
  recorder,
  config: config.meet,
  checkToken,
  publicIp: resolvePublicIp,
  ipOf,
  // 会议密码输错：和登录共用按来源地址的限速
  allow: (ip) => !locked(ip),
  fail: (ip) => noteFail(ip),
  note: (ev, d) => tele.srv(ev, d, 'info', { rate: ev, max: 200 }),
  store: { list: () => data.meetings, save: saveData },
  // 客户端共享时报的设备码：只认本人账号名下、在线的设备（用于“允许别人请求控制这台电脑”）
  devices: (uid) => [...hosts.values()].filter((h) => ((data.devices[h.info.id] || {}).owners || []).includes(uid)).map((h) => ({ id: h.info.id, name: h.info.name, platform: h.info.platform })),
  // 会议室（会议大屏，docs/meeting-room.md）
  rooms: {
    ticket: (t) => { const x = roomTickets.get(t); return x && x.until > Date.now() ? x.device : null; },
    get: (id) => { const d = data.devices[id]; return d ? { name: (d.room && d.room.name) || d.name || id, owners: d.owners || [] } : null; },
    // 大屏第一次报到：登记成会议室（名字默认设备名）
    touch: (id) => { const d = data.devices[id]; if (d && !d.room) { d.room = { name: d.name || id, bookable: 'owners' }; saveData(); } },
    canBook: canBookRoom,
    list: (u) => Object.keys(data.devices).filter((id) => canBookRoom(u, id)).map((id) => ({ id, name: data.devices[id].room.name || data.devices[id].name || id })),
    userName: (uid) => (data.users.find((x) => x.id === uid) || {}).name || '',
    // 在线、开会、投屏有变化：设备列表推一遍（合并成一秒一次）
    changed: () => { if (!roomsDirty) roomsDirty = setTimeout(() => { roomsDirty = null; broadcastDevices(); }, 1000); },
  },
});
let roomsDirty = null;

function onUpgrade(req, socket, head) {
  if (proxy.handleUpgrade(req, socket, head)) return;
  const p = new URL(req.url, 'http://x').pathname;
  const wss = p === '/ws' ? wssSignal : p === '/ssh' ? wssSsh : p === '/tunnel' ? wssTunnel : p === '/meet' ? meet.wss : null;
  if (!wss) return socket.destroy();
  wss.handleUpgrade(req, socket, head, (ws) => wss.emit('connection', ws, req));
}
plainServer.on('upgrade', onUpgrade);

server.listen(config.port, () => {
  console.log(`[SuperDesk] http${useTls ? ' + https' : ''}://0.0.0.0:${config.port}  (对外域名 ${config.publicHost})`);
  tele.srv('srv.start', { server: serverBuild, web: webBuild, latest: latestVersion, node: process.version, platform: `${process.platform} ${process.arch}`, port: config.port, tls: useTls, turn: !!config.turn.enabled });
  tele.flush();
  if (!useTls) console.log('[提示] 没有 TLS 证书（certs/fullchain.pem、certs/key.pem），只开了 http');
});
refreshTurn();
setInterval(refreshTurn, 5 * 60 * 1000); // DDNS 变更后自动重启 TURN
