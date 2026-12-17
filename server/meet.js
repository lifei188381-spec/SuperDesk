// 会议（docs/protocol.md 第 10 节）：房间 + 转发（SFU）。参会的每个人只和服务器建连接，把自己的摄像头、麦克风、
// 共享的屏幕发上来，服务器原样转给房间里的其他人——不解码、不混流、不落盘，人数多了每个人的上行也只有一份。
//
// 转发用 mediasoup（可选依赖）：没装它、或者 config.json 里 meet.enabled 为 false，会议整个不可用，服务器其余部分照常。
// 所有房间共用一个转发进程和一个端口（meet.port，UDP + TCP 都听）：路由器上只用转发这一个端口。
//
// 信令走单独的 WebSocket 路径 /meet，一条连接 = 一个参会者：
//   请求 {rid, type, ...} → 应答 {rid, ok: true, data} 或 {rid, ok: false, error}；服务器主动发的是 {ev, ...}
//   建房间要登录账号（create，带令牌）；进房间凭房间号（加上设了的密码），不用账号，自己起个名字。
// 不记录任何音视频内容；日志里只有房间号、人数和进出。
// 唯一的例外是会议录制（server/record.js，docs/protocol.md 10.9）：要服务器装了 FFmpeg、主持人亲手开始，
// 开着时所有人（包括进门前的）都看得到“录制中”；只录共享的屏幕和声音，不录摄像头；录像只有发起会议的账号能看。
const crypto = require('node:crypto');
const os = require('node:os');
const { WebSocketServer } = require('ws');
const sdpx = require('./meetsdp');

const DEFAULTS = {
  enabled: true,
  // 转发端口（UDP + TCP）。服务器在路由器后面时要把这个端口转发进来；同一个内网里的参会者走 port + 1（只在内网用，不用转发）
  port: 8770,
  // 对外公布的地址：留空则用和中继同一套办法找到的公网地址
  announcedIp: '',
  maxPeers: 16, // 一个房间最多几个人
  maxRooms: 50, // 同时最多几个房间
  // 每个人上行的总码率上限（kbps）：摄像头几层 + 共享的屏幕加起来
  maxUpKbps: 10000,
  // 转发进程数：一个进程只用一个 CPU 核，房间分到最空的那个进程上（一个房间仍在一个进程里）。
  // 第 i 个进程用端口 port + 2i（内网候选 port + 2i + 1），都要从路由器转发进来
  workers: 1,
};
// 一个人最多同时发这几路，每种一路
const SOURCES = { mic: 'audio', cam: 'video', screen: 'video', 'screen-audio': 'audio' };
const CODECS = [
  { kind: 'audio', mimeType: 'audio/opus', clockRate: 48000, channels: 2 },
  // 约束基线档 H.264 放前面：浏览器优先走硬件编解码，原生客户端推屏幕也用它
  { kind: 'video', mimeType: 'video/H264', clockRate: 90000, parameters: { 'packetization-mode': 1, 'profile-level-id': '42e01f', 'level-asymmetry-allowed': 1 } },
  { kind: 'video', mimeType: 'video/VP8', clockRate: 90000 },
];
const ROOM_CHARS = 'abcdefghjkmnpqrstuvwxyz23456789';
const EMPTY_GRACE = 60e3; // 人走光后房间再留这么久（刷新页面、断线重连不至于房间没了）
const ROOM_MAX_AGE = 12 * 3600e3;
// 大会议里的声音：开着麦的人超过 LOUDEST 个时，只把最近在出声的那几路转给大家（其余的在服务器上先停着，一出声就放行）
const LOUDEST = 3;
const AUDIBLE_HOLD = 2500; // 出过声后再保留这么久，免得句子之间的停顿被掐掉
const QUIET_JOIN = 6; // 房间里已经有这么多人时，新进来的默认不开麦
const REJOIN_TTL = 90e3; // 断线后凭重连凭据回来的期限：不用再输密码、不用再等候、不受锁定限制
const SETTINGS = ['lock', 'waiting', 'allowUnmute', 'muteOnJoin'];
const SAVED_MAX = 30; // 一个账号最多存几场预约的会议
const SAVED_KEEP = 24 * 3600e3; // 预约的会议过了结束时间再留这么久
const SHARE_TTL = 120e3; // 共享码（让原生客户端替自己把屏幕推进来的一次性凭据）的有效期
const PHONE_TTL = 300e3; // 手机码（电脑上显示成二维码，手机扫了替自己推摄像头 / 麦克风）的有效期：掏手机、扫码要点时间

const lanIp = () => {
  for (const list of Object.values(os.networkInterfaces())) for (const a of list || []) if (a.family === 'IPv4' && !a.internal) return a.address;
  return '127.0.0.1';
};
const clean = (s, max) => String(s == null ? '' : s).replace(/[\u0000-\u001f\u007f]/g, '').trim().slice(0, max);
const safeEq = (a, b) => { const x = Buffer.from(String(a)), y = Buffer.from(String(b)); return x.length === y.length && crypto.timingSafeEqual(x, y); };

/**
 * @param {object} o
 * @param {object} o.config        config.json 里的 meet 一节（已和默认值合并）
 * @param {(t: string) => object|null} o.checkToken  账号令牌 → 账号
 * @param {() => Promise<string|null>} o.publicIp     服务器的公网地址
 * @param {(ev: string, d: object) => void} [o.note]  记一条服务端事件
 */
function createMeet(o) {
  const cfg = { ...DEFAULTS, ...(o.config || {}) };
  const note = o.note || (() => {});
  const rec = o.recorder || null; // 会议录制（可选：没装 FFmpeg、没开就是 null 或 available 为 false）
  const recWhy = () => (rec ? rec.why : '这台服务器没有开会议录制');
  let mediasoup = null, why = '';
  if (!cfg.enabled) why = '这台服务器没有开会议（config.json 的 meet.enabled）';
  else {
    try { mediasoup = require('mediasoup'); } catch { why = '这台服务器没有装会议用的转发组件（在服务器目录里 npm install mediasoup）'; }
  }

  const rooms = new Map(); // 房间号 -> room
  const shareTokens = new Map(); // 共享码 -> { room, peer, until }
  const phoneTokens = new Map(); // 手机码、手机断线后的续连码 -> { room, peer, until, back }
  // 会议室（会议大屏，docs/meeting-room.md）：在线的大屏一台一项，键是设备码
  const roomDevs = new Map(); // 设备码 -> rd：{ id, ws, name, claimed, code, codeUntil, ctl, peer, castName, castUntil, waiter, report, ctls }
  const ctlTokens = new Map(); // 手机控制码 -> 设备码
  const invites = new Map(); // 一次性邀请（大屏进会不过密码、锁定、等候室）-> { room, device, until }
  const roomCfg = { codeMinutes: 10, ...(cfg.room || {}) };
  const R = o.rooms || null; // index.js 给的：票据、设备上的会议室信息、谁能预约
  const pool = []; // 转发进程：{ worker, server, n: 上面有几个房间 }
  let starting = null;

  // 转发进程：第一次有人建房间时才起。哪个死了（极少见）就把它上面的房间关掉；全死光了下次建房间再起
  async function ensureWorkers() {
    if (pool.length) return;
    if (!starting) {
      starting = (async () => {
        const pub = cfg.announcedIp || (await o.publicIp().catch(() => null)) || lanIp();
        const lan = lanIp();
        const n = Math.max(1, Math.min(8, cfg.workers | 0 || 1));
        for (let i = 0; i < n; i++) {
          const port = cfg.port + 2 * i;
          const w = await mediasoup.createWorker({ logLevel: 'warn' });
          const listenInfos = [
            { protocol: 'udp', ip: '0.0.0.0', announcedAddress: pub, port },
            { protocol: 'tcp', ip: '0.0.0.0', announcedAddress: pub, port },
          ];
          // 和服务器在同一个内网里的参会者：公网地址要靠路由器回流才到得了，另给一个内网地址的候选
          if (lan !== pub) listenInfos.push({ protocol: 'udp', ip: '0.0.0.0', announcedAddress: lan, port: port + 1 });
          const slot = { worker: w, server: await w.createWebRtcServer({ listenInfos }), n: 0 };
          w.on('died', () => {
            console.error('[会议] 一个转发进程退出了，它上面的会议已关闭');
            note('meet.worker-died', {});
            const k = pool.indexOf(slot);
            if (k >= 0) pool.splice(k, 1);
            for (const r of [...rooms.values()]) if (r.slot === slot) closeRoom(r, '服务器出了问题，会议已结束');
          });
          pool.push(slot);
          console.log(`[会议] 转发已启动：${pub}:${port}（UDP / TCP）${lan !== pub ? `，内网 ${lan}:${port + 1}` : ''}`);
        }
      })().finally(() => { starting = null; });
    }
    await starting;
  }

  const tx = (ws, m) => { if (ws.readyState === 1) ws.send(JSON.stringify(m)); };
  const others = (room, me) => [...room.peers.values()].filter((p) => p !== me);
  const cast = (room, m, except) => { for (const p of room.peers.values()) if (p !== except) tx(p.ws, m); };
  // 能管会议的人：主持人和联席主持人。结束会议、指定联席、转让主持人只有主持人能做
  const mod = (room, p) => !!room && (room.host === p.id || room.cohosts.has(p.id));
  // 这个人的屏幕是客户端在共享、并且他允许别人请求控制那台电脑：给出设备码
  const ctlOf = (p) => (p.comp && p.comp.comp && p.comp.comp.ctl && p.comp.comp.device) || '';
  const peerInfo = (room, p) => ({
    id: p.id, name: p.name, host: p.id === room.host, cohost: room.cohosts.has(p.id), acct: !!p.user, hand: !!p.hand, ctl: ctlOf(p), ...(p.roomDev ? { room: true } : {}),
    producers: [...p.producers.values()].map((x) => ({ id: x.id, kind: x.kind, source: x.appData.source, paused: x.paused })),
  });

  // ---------- 录制（server/record.js） ----------
  // 告诉页面录制的状态：所有人（包括进门前 peek 的人、连着的手机）都要看得到“录制中”
  const recInfo = (room) => (room.rec ? { on: true, since: room.rec.since, by: room.rec.meta.by } : { on: false });
  // 新出现的一路：在录的话交给录制（摄像头不录，record.js 自己会跳过）。录制用的订阅单独建在本机的通道上，
  // 不进 room.micCons，所以“开麦的人多了只转最响的 3 路”的暂停管不到它：录下来每个人的声音都在
  const recAdd = (room, pr, owner) => { if (room.rec && pr.appData.source !== 'cam') rec.add(room.rec, pr, { source: pr.appData.source, peer: owner.id, name: owner.name }); };
  const phoneRec = (room) => { for (const p of room.peers.values()) for (const pc of peerPhones(p)) if (pc.ph) phoneSync(pc); };
  const peerPhones = (p) => (p.phones ? [...p.phones.values()] : p.phone ? [p.phone] : []);
  function stopRec(room, reason) { if (room.rec) rec.stop(room.rec, reason).catch(() => {}); }

  function closeRoom(room, reason) {
    if (!rooms.delete(room.id)) return;
    stopRec(room, '会议结束了');
    clearTimeout(room.emptyTimer);
    clearTimeout(room.ageTimer);
    clearInterval(room.gateTimer);
    room.slot.n--;
    for (const r of room.rejoin.values()) for (const pc of (r.phones || (r.phone ? [r.phone] : []))) if (pc && pc.ph) dropPhone(pc, reason);
    for (const p of [...room.peers.values(), ...room.waiting.values()]) {
      if (p.comp) dropComp(p.comp, reason);
      for (const pc of peerPhones(p)) dropPhone(pc, reason);
      if (p.roomDev) roomPeerLeft(p, true);
      tx(p.ws, { ev: 'closed', reason }); p.room = null; p.waitRoom = null; try { p.ws.close(); } catch {}
    }
    room.peers.clear();
    room.waiting.clear();
    try { room.router.close(); } catch {}
    note('meet.close', { room: room.id, reason });
  }

  // 等候的人有变化：告诉主持人
  const sendWaiting = (room) => { const list = [...room.waiting.values()].map((x) => ({ id: x.id, name: x.name })); for (const h of room.peers.values()) if (mod(room, h)) tx(h.ws, { ev: 'waiting', list }); };

  // 开着麦的人多了只转最近出声的几路：按“页面要不要（want）”和“现在放不放行”决定每一路订阅是停是走
  function regate(room) {
    const now = Date.now();
    let open = 0;
    for (const p of room.peers.values()) for (const pr of p.producers.values()) if (pr.appData.source === 'mic' && !pr.paused) open++;
    const gating = open > LOUDEST;
    for (const [pid, set] of room.micCons) {
      const pass = !gating || now - (room.audible.get(pid) || 0) < AUDIBLE_HOLD;
      for (const c of set) {
        const run = c.appData.want && pass;
        if (run && c.paused) c.resume().catch(() => {});
        else if (!run && !c.paused) c.pause().catch(() => {});
      }
    }
  }

  // 进到房间里（密码、锁定、等候都过了之后）
  function enter(room, p, back) {
    p.room = room;
    if (back && back.cohost) room.cohosts.add(p.id);
    if (back && back.roomDev) p.roomDev = back.roomDev;
    p.waitRoom = null;
    p.key = crypto.randomBytes(12).toString('base64url');
    clearTimeout(room.emptyTimer);
    const quiet = room.settings.muteOnJoin || room.peers.size >= QUIET_JOIN;
    room.peers.set(p.id, p);
    // 发起人进来就是主持人；发起人不在时，最早进来的那位先当着。发起人的账号已经当着了（同一账号开了第二个页面）就不换
    const cur = room.peers.get(room.host);
    const takes = !cur || (p.user === room.owner && cur.user !== room.owner);
    if (takes) { room.host = p.id; room.cohosts.delete(p.id); }
    cast(room, { ev: 'joined', peer: peerInfo(room, p) }, p);
    // 断线前连着的手机 / 多机位设备还在等：全部接回来
    const pcs = (back && back.phones) || (back && back.phone ? [back.phone] : []);
    for (const pc of pcs) {
      if (!pc || !pc.ph || !pc.ph.held || pc.ph.room !== room) continue;
      clearTimeout(pc.ph.holdTimer);
      Object.assign(pc.ph, { owner: p, held: false, holdTimer: null });
      if (!p.phones) p.phones = new Map();
      p.phones.set(pc.ph.id, pc);
      p.phone = pc;
      tx(pc.ws, { ev: 'resume', name: p.name });
      phoneSync(pc);
    }
    if (takes) { if (room.peers.size > 1) cast(room, { ev: 'host', peer: p.id }, p); sendWaiting(room); }
    note('meet.join', { room: room.id, n: room.peers.size, acct: !!p.user });
    if (p.roomDev) roomPeerEntered(p, room);
    return { me: p.id, key: p.key, name: p.name, title: room.title, host: room.host, cohost: room.cohosts.has(p.id), speaker: room.speaker, settings: room.settings, quiet, caps: room.router.rtpCapabilities, peers: others(room, p).map((x) => peerInfo(room, x)), rec: recInfo(room), canRecord: !!(rec && rec.available), wb: room.wb };
  }

  // 原生客户端替某个参会者推屏幕的那条连接（伴随连接，不算参会者）收掉：它发的几路跟着停，告诉本人和其他人
  function dropComp(cp, reason) {
    const c = cp.comp;
    if (!c) return;
    cp.comp = null;
    if (c.owner.comp === cp) c.owner.comp = null;
    for (const pr of c.prods || []) {
      c.owner.producers.delete(pr.id);
      try { pr.close(); } catch {}
      if (c.owner.room === c.room) cast(c.room, { ev: 'unproduce', peer: c.owner.id, id: pr.id }, c.owner);
    }
    // 会议室的投屏停了：空闲时临时开的投屏房间跟着收掉，大屏回到空闲屏
    if (c.owner.roomDev) castEnded(c.owner, c.room);
    try { c.transport && c.transport.close(); } catch {}
    if (c.ctl && c.owner.room === c.room) cast(c.room, { ev: 'screen-ctl', peer: c.owner.id, device: '' }, c.owner);
    if (c.prods && c.prods.length) { tx(c.owner.ws, { ev: 'companion', on: false, reason: reason || '' }); note('meet.share-end', { room: c.room.id }); }
    tx(cp.ws, { ev: 'closed', reason: reason || '共享结束了' });
    try { cp.ws.close(); } catch {}
  }

  // ---------- 手机当摄像头 / 麦克风（伴随连接，见 docs/protocol.md 10.7） ----------
  // 手机那条连接 pc：pc.ph = { room, owner, prods: 来源 -> producer, bg, held, key, label }，本人 owner.phone = pc。
  // 手机推的几路挂在本人名下（owner.producers，appData.phone 为 true），别人看到的就是这个人的摄像头、麦克风。
  // held：本人的页面断线了，手机先停推、连接留着，本人凭重连凭据回来时接上（enter），回不来到点收掉
  function phoneState(pc) {
    const h = pc.ph, src = (s) => { const pr = h.prods.get(s); return pr ? { id: pr.id, paused: pr.paused, ...(pr.appData.source === 'aux-cam' ? { aux: true } : {}) } : null; };
    return { on: true, ...(h.multi ? { id: h.id } : {}), cam: src('cam'), mic: src('mic'), bg: h.bg, facing: h.facing, label: h.label, ...(h.room.rec ? { rec: true } : {}) };
  }
  // 状态有变化：本人的页面、手机自己各收一份
  function phoneSync(pc) {
    if (!pc.ph) return;
    const s = phoneState(pc);
    tx(pc.ws, { ev: 'state', ...s });
    if (!pc.ph.held) tx(pc.ph.owner.ws, { ev: 'phone', ...s });
  }
  function phoneUnproduce(pc, source) {
    const h = pc.ph, pr = h && h.prods.get(source);
    if (!pr) return;
    h.prods.delete(source);
    h.owner.producers.delete(pr.id);
    h.room.audible.delete(pr.id);
    try { pr.close(); } catch {}
    if (h.owner.room === h.room && pr.appData.source !== 'aux-cam') cast(h.room, { ev: 'unproduce', peer: h.owner.id, id: pr.id }, h.owner);
  }
  // 手机的几路停掉、传输通道关掉（连接本身留不留看调用的地方）
  function phoneStop(pc) {
    for (const s of [...pc.ph.prods.keys()]) phoneUnproduce(pc, s);
    for (const t of pc.transports.values()) { try { t.close(); } catch {} }
    pc.transports.clear();
  }
  // 收掉手机 / 多机位设备：告诉本人（没挂起时）和设备，关连接
  function dropPhone(pc, reason) {
    const h = pc.ph;
    if (!h) return;
    phoneStop(pc);
    clearTimeout(h.holdTimer);
    pc.ph = null;
    if (h.owner.phones) h.owner.phones.delete(h.id);
    if (h.owner.phone === pc) h.owner.phone = (h.owner.phones && [...h.owner.phones.values()].pop()) || null;
    if (!h.held) tx(h.owner.ws, { ev: 'phone', ...(h.multi ? { id: h.id } : {}), on: false, reason: reason || '' });
    tx(pc.ws, { ev: 'closed', reason: reason || '设备已断开' });
    try { pc.ws.close(); } catch {}
    note('meet.phone-end', { room: h.room.id });
  }
  // 手机 / 多机位连接断了（锁屏、切网络、浏览器把页面挂起）：停推，给本人报一声；凭续连码 90 秒内回来接着推
  function phoneGone(pc) {
    const h = pc.ph;
    if (h.held) { pc.ph = null; clearTimeout(h.holdTimer); return; }
    phoneStop(pc);
    pc.ph = null;
    if (h.owner.phones) h.owner.phones.delete(h.id);
    if (h.owner.phone === pc) h.owner.phone = (h.owner.phones && [...h.owner.phones.values()].pop()) || null;
    phoneTokens.set(h.key, { room: h.room.id, peer: h.owner.id, until: Date.now() + REJOIN_TTL, back: true, multi: !!h.multi, id: h.id });
    tx(h.owner.ws, { ev: 'phone', ...(h.multi ? { id: h.id } : {}), on: false, back: true, reason: '设备断开了，正在等它重新连上' });
    note('meet.phone-lost', { room: h.room.id });
  }
  // 暂停 / 恢复自己名下的一路（电脑上点静音、手机上点静音、手机切到后台都走这里）
  async function setPaused(owner, pr, paused) {
    const room = owner.room;
    if (!paused) {
      if (pr.appData.source === 'mic') need(room.settings.allowUnmute || mod(room, owner), '主持人没有允许自己解除静音，可以先举手');
      await pr.resume();
    } else await pr.pause();
    regate(room);
    cast(room, { ev: 'pause', peer: owner.id, id: pr.id, paused: pr.paused }, owner);
  }

  /** @param {boolean} [gone] 自己点了离开、被请出去：不留重连凭据 */
  function leave(p, gone) {
    // 伴随连接自己断了；或者被它伴随的人走了
    if (p.comp && !p.room) return dropComp(p, '共享的连接断了');
    if (p.ph) return phoneGone(p);
    if (p.rd) return roomChannelGone(p);
    if (p.ctlOf) return ctlGone(p);
    if (p.comp) dropComp(p.comp, '发起共享的人离开了会议');
    if (p.waitRoom) { const w = p.waitRoom; p.waitRoom = null; if (w.waiting.delete(p.id)) sendWaiting(w); return; }
    const room = p.room;
    if (!room) return;
    p.room = null;
    room.peers.delete(p.id);
    const now = Date.now();
    for (const [k, v] of room.rejoin) if (v.until < now) room.rejoin.delete(k);
    const pcs = peerPhones(p);
    p.phone = null;
    if (p.phones) p.phones.clear();
    const heldPhones = [];
    for (const pc of pcs) {
      if (gone) dropPhone(pc, '电脑上离开了会议');
      else if (pc.ph) {
        for (const x of [...pc.ph.prods.keys()]) phoneUnproduce(pc, x);
        pc.ph.held = true;
        pc.ph.holdTimer = setTimeout(() => { if (pc.ph && pc.ph.held) { pc.ph.held = false; dropPhone(pc, '电脑上的会议页没有回来'); } }, REJOIN_TTL);
        tx(pc.ws, { ev: 'hold' });
        heldPhones.push(pc);
      }
    }
    if (!gone && p.key) room.rejoin.set(p.key, { name: p.name, cohost: room.cohosts.has(p.id), until: now + REJOIN_TTL, phones: heldPhones, roomDev: p.roomDev || '' });
    if (p.roomDev) roomPeerLeft(p, gone);
    room.cohosts.delete(p.id);
    // 关传输通道，上面的发送、接收跟着关；别人那边订阅它的会各自收到 producerclose
    for (const t of p.transports.values()) { try { t.close(); } catch {} }
    cast(room, { ev: 'left', peer: p.id });
    note('meet.leave', { room: room.id, n: room.peers.size });
    if (room.speaker === p.id) room.speaker = '';
    // 主持人走了：交给联席主持人，没有就交给最早进来的那位
    if (room.host === p.id && room.peers.size) {
      room.host = ([...room.peers.values()].find((x) => room.cohosts.has(x.id)) || room.peers.values().next().value).id;
      room.cohosts.delete(room.host);
      cast(room, { ev: 'host', peer: room.host });
      sendWaiting(room);
    }
    // 没有主持人了，等候的人没人放行：都放进来
    if (!room.peers.size && room.waiting.size) for (const w of [...room.waiting.values()]) { room.waiting.delete(w.id); tx(w.ws, { ev: 'admitted', data: enter(room, w) }); }
    if (!room.peers.size) {
      // 人走光了：录制马上停（不录一分钟的空房间），房间照旧留一会儿
      stopRec(room, '人都走了');
      room.emptyTimer = setTimeout(() => closeRoom(room, '人都走了'), EMPTY_GRACE);
    }
  }

  // ---------- 会议室（会议大屏，docs/meeting-room.md，协议 10.10） ----------
  // 大屏（客户端的会议室模式）开两条连接：设备通道（p.rd，凭票据报到，管日程、投屏码、控制码、手机指令）和参会连接
  // （进会时才开，就是普通参会者，p.roomDev 是它的设备码）。rd.peer 是大屏此刻在会议里的那个参会者
  const ROOM_CMDS = new Set(['mic', 'cam', 'layout', 'stop-cast', 'leave', 'end', 'mute', 'mute-all', 'kick', 'join', 'adhoc']);
  const randCode = () => { let c; do { c = String(crypto.randomInt(0, 1e6)).padStart(6, '0'); } while ([...roomDevs.values()].some((x) => x.code === c)); return c; };
  function newCode(rd) { rd.code = randCode(); rd.codeUntil = Date.now() + Math.max(1, roomCfg.codeMinutes) * 60e3; }
  // 换控制码：已连着的手机断开（上一场会的人拿着手机遥控不了下一场）
  function newCtl(rd, reason) {
    if (rd.ctl) ctlTokens.delete(rd.ctl);
    rd.ctl = crypto.randomBytes(12).toString('base64url');
    ctlTokens.set(rd.ctl, rd.id);
    for (const c of [...rd.ctls]) { rd.ctls.delete(c); c.ctlOf = ''; tx(c.ws, { ev: 'closed', reason: reason || '控制码换了，重新扫大屏上的码' }); try { c.ws.close(); } catch {} }
  }
  const newInvite = (room, rd) => { const t = crypto.randomBytes(12).toString('base64url'); invites.set(t, { room, device: rd.id, until: Date.now() + 30e3 }); if (invites.size > 500) for (const [k, v] of invites) if (v.until < Date.now()) invites.delete(k); return t; };
  const inMeeting = (rd) => !!(rd.peer && rd.peer.room);
  const casting = (rd) => !!(rd.peer && rd.peer.comp && rd.peer.comp.comp);
  // 这间会议室的日程：预约在这间的会，开始时间在前 12 小时到后 36 小时之间（大屏按自己的本地时间挑“今天”）
  function scheduleOf(rd) {
    const now = Date.now();
    return store.list().filter((x) => x.room === rd.id && !x.personal && x.start > now - 12 * 3600e3 && x.start < now + 36 * 3600e3)
      .sort((a, b) => a.start - b.start)
      .map((x) => ({ id: x.id, title: x.title, start: x.start, minutes: x.minutes || 60, by: (R && R.userName(x.owner)) || '', live: rooms.has(x.id) ? rooms.get(x.id).peers.size : 0 }));
  }
  function roomState(rd) {
    const r = inMeeting(rd) ? rd.peer.room : null;
    return {
      device: rd.id, name: rd.name, claimed: rd.claimed, code: rd.claimed ? rd.code : '', codeUntil: rd.claimed ? rd.codeUntil : 0, ctl: rd.claimed ? rd.ctl : '',
      schedule: rd.claimed ? scheduleOf(rd) : [],
      meeting: r ? { room: r.id, title: r.title, cast: !!r.castOf, n: r.peers.size } : null,
      cast: casting(rd) ? { name: rd.castName || '' } : null,
    };
  }
  // 状态变了：大屏页面、连着的手机各收一份；控制台的设备列表跟着刷新（在开会 / 在投屏）
  function pushState(rd) {
    if (!rd || !rd.ws) return;
    const s = roomState(rd);
    tx(rd.ws, { ev: 'room-state', ...s });
    for (const c of rd.ctls) tx(c.ws, { ev: 'state', ...s, page: rd.report || null });
    if (R && R.changed) R.changed(rd.id);
  }
  const pushDevice = (id) => { if (id) pushState(roomDevs.get(id)); };
  function roomPeerEntered(p, room) {
    const rd = roomDevs.get(p.roomDev);
    if (!rd) return;
    rd.peer = p;
    if (rd.waiter && rd.waiter.room === room) { const w = rd.waiter; rd.waiter = null; w.ok(p); }
    pushState(rd);
  }
  function roomPeerLeft(p, gone) {
    const rd = roomDevs.get(p.roomDev);
    if (!rd || rd.peer !== p) return;
    rd.peer = null;
    rd.castName = ''; rd.castUntil = 0;
    // 一场会结束了（不是断线马上要重连）：换控制码，换投屏码
    if (gone) { newCtl(rd, '这场会结束了，重新扫大屏上的码'); newCode(rd); rd.report = null; }
    pushState(rd);
  }
  function castEnded(owner, room) {
    const rd = roomDevs.get(owner.roomDev);
    if (rd) { rd.castName = ''; rd.castUntil = 0; pushState(rd); }
    if (room.castOf && rooms.get(room.id) === room) setImmediate(() => closeRoom(room, '投屏结束了'));
  }
  function roomChannelGone(p) {
    const rd = p.rd;
    p.rd = null;
    if (roomDevs.get(rd.id) !== rd) return;
    roomDevs.delete(rd.id);
    ctlTokens.delete(rd.ctl);
    for (const c of [...rd.ctls]) { c.ctlOf = ''; tx(c.ws, { ev: 'closed', reason: '会议室大屏离线了' }); try { c.ws.close(); } catch {} }
    if (rd.waiter) { const w = rd.waiter; rd.waiter = null; w.bad(new Error('会议室大屏离线了')); }
    note('meet.room-off', { dev: rd.id });
    if (R && R.changed) R.changed(rd.id);
  }
  function ctlGone(p) { const rd = roomDevs.get(p.ctlOf); p.ctlOf = ''; if (rd) rd.ctls.delete(p); }
  // 投屏码输错：和会议号共用“10 分钟 20 次”
  function missCode(p) {
    try { miss(p); } catch (e) { if (/太多/.test(e.message)) throw e; }
    throw new Error('投屏码不对，看一下大屏上的 6 位数字');
  }
  const findByCode = (p, code) => {
    code = String(code || '').replace(/\D/g, '');
    const rd = code.length === 6 ? [...roomDevs.values()].find((x) => x.claimed && x.code === code) : null;
    if (!rd) missCode(p);
    return rd;
  };
  // 等大屏进到某个房间（服务器发了 go 之后）
  const waitPeer = (rd, room, ms) => new Promise((ok, bad) => {
    if (rd.waiter) rd.waiter.bad(new Error('会议室大屏换去进别的会了'));
    const w = { room, ok: (x) => { clearTimeout(t); ok(x); }, bad: (e) => { clearTimeout(t); bad(e); } };
    const t = setTimeout(() => { if (rd.waiter === w) rd.waiter = null; bad(new Error('会议室大屏没有响应，稍后再试')); }, ms);
    rd.waiter = w;
  });
  const roomOwner = (rd) => { const info = R && R.get(rd.id); return (info && info.owners[0]) || ''; };
  // 控制台改了会议室名、设备被认领 / 放手了
  function syncInfo(rd) {
    const info = R && R.get(rd.id);
    if (!info || (info.name === rd.name && !!info.owners.length === rd.claimed)) return false;
    rd.name = info.name; rd.claimed = !!info.owners.length;
    return true;
  }
  // 投屏码到点换、会议室信息变了：30 秒看一遍
  const roomTimer = setInterval(() => {
    const now = Date.now();
    for (const rd of roomDevs.values()) {
      let dirty = syncInfo(rd);
      // 正在投屏时不换码（换了大屏上的码对不上正在投的人，会让人以为断了）
      if (rd.codeUntil < now && !casting(rd)) { newCode(rd); dirty = true; }
      if (dirty) pushState(rd);
    }
    for (const [k, v] of invites) if (v.until < now) invites.delete(k);
  }, 30e3);
  roomTimer.unref();

  // ---------- 各种请求 ----------
  const need = (cond, msg) => { if (!cond) throw new Error(msg); };
  // 存在服务器上的会议记录（预约的、个人会议室）。没给存储就只放内存里
  const store = o.store || (() => { const a = []; return { list: () => a, save: () => {} }; })();
  const roomId = (v) => clean(v, 24).toLowerCase().replace(/[\s-]/g, '');
  const savedOf = (id) => store.list().find((x) => x.id === id) || null;
  const savedInfo = (x) => ({ id: x.id, title: x.title, pass: x.pass || '', personal: !!x.personal, waiting: !!x.waiting, muteOnJoin: !!x.muteOnJoin, ...(x.personal ? {} : { start: x.start, minutes: x.minutes, room: x.room || '', roomName: (x.room && R && R.get(x.room) && R.get(x.room).name) || '' }), live: rooms.has(x.id) ? rooms.get(x.id).peers.size : 0 });
  // 存下来的会议用 9 位数字的会议号（念得出来）；临时发起的是 10 位随机字母数字
  const newNumber = () => { let id; do { id = String(crypto.randomInt(100000000, 1000000000)); } while (rooms.has(id) || savedOf(id)); return id; };
  // 会议号是数字、猜得着：同一个来源地址 10 分钟里找不到会议 20 次就先歇着
  const misses = new Map();
  function miss(p) {
    const now = Date.now();
    const a = (misses.get(p.ip) || []).filter((t) => now - t < 600e3);
    need(a.length < 20, '找不到会议的次数太多了，过几分钟再试');
    a.push(now);
    misses.set(p.ip, a);
    if (misses.size > 5000) misses.clear();
    throw new Error('没有这个会议，或者已经结束了');
  }
  const opening = new Map(); // 正在开的房间：会议号 -> Promise
  async function makeRoom(id, owner, title, pass, settings) {
    need(mediasoup, why);
    need(rooms.size < cfg.maxRooms, '服务器上的会议太多了，稍后再试');
    await ensureWorkers();
    const slot = pool.reduce((a, b) => (b.n < a.n ? b : a));
    slot.n++;
    let router;
    try { router = await slot.worker.createRouter({ mediaCodecs: CODECS }); } catch (e) { slot.n--; throw e; }
    const room = { id, slot, router, peers: new Map(), host: '', cohosts: new Set(), owner, title, pass, created: Date.now(), speaker: '', emptyTimer: null, ageTimer: null,
      settings: { lock: false, waiting: false, allowUnmute: true, muteOnJoin: false, ...settings }, waiting: new Map(), rejoin: new Map(), micCons: new Map(), audible: new Map(), gateTimer: null,
      wb: { mode: 'off', by: '', allowAll: true, items: [] } };
    // 谁在说话：挑音量最大的几个，最响的那个变了才通知
    room.levels = await router.createAudioLevelObserver({ maxEntries: LOUDEST, threshold: -55, interval: 300 });
    const speak = (who) => { if (room.speaker !== who) { room.speaker = who; cast(room, { ev: 'speaker', peer: who }); } };
    room.levels.on('volumes', (v) => { const now = Date.now(); for (const x of v) room.audible.set(x.producer.id, now); speak((v[0] && v[0].producer.appData.peer) || ''); regate(room); });
    room.gateTimer = setInterval(() => regate(room), 1000);
    room.gateTimer.unref();
    room.levels.on('silence', () => speak(''));
    // 没人进来的房间一分钟后收掉；开太久的到点结束
    room.emptyTimer = setTimeout(() => closeRoom(room, '没有人进来'), EMPTY_GRACE);
    room.ageTimer = setTimeout(() => closeRoom(room, '会议开得太久了，已自动结束'), ROOM_MAX_AGE);
    rooms.set(id, room);
    return room;
  }
  function openSaved(id) {
    if (rooms.has(id)) return Promise.resolve(rooms.get(id));
    if (!opening.has(id)) {
      const sv = savedOf(id);
      opening.set(id, makeRoom(id, sv.owner, sv.title, sv.pass || '', { waiting: !!sv.waiting, muteOnJoin: !!sv.muteOnJoin }).finally(() => opening.delete(id)));
    }
    return opening.get(id);
  }
  const handlers = {
    async create(p, m) {
      const u = o.checkToken(m.token);
      need(u && !u.disabled, '要先登录账号才能发起会议');
      let id = '';
      do { id = Array.from({ length: 10 }, () => ROOM_CHARS[crypto.randomInt(ROOM_CHARS.length)]).join(''); } while (rooms.has(id));
      const room = await makeRoom(id, u.id, clean(m.title, 60) || `${u.name} 的会议`, clean(m.pass, 40), {});
      note('meet.create', { room: id, by: u.name, pass: !!room.pass });
      return { room: id, title: room.title };
    },

    // ---------- 预约的会议、个人会议号 ----------
    // 存在服务器上的会议只是一条记录（会议号、名称、密码、时间、默认设置）；有人进的时候才真的开房间，人走光房间收掉、记录还在。
    // 每个账号有一个固定的个人会议号（随时能用、不过期）；预约的会议过了结束时间一天后清掉。
    'my-meetings'(p, m) {
      const u = o.checkToken(m.token); need(u && !u.disabled, '要先登录账号');
      const now = Date.now(), all = store.list();
      let dirty = false;
      for (let i = all.length - 1; i >= 0; i--) if (!all[i].personal && (all[i].start || all[i].created) + (all[i].minutes || 60) * 60e3 + SAVED_KEEP < now && !rooms.has(all[i].id)) { all.splice(i, 1); dirty = true; }
      let mine = all.find((x) => x.owner === u.id && x.personal);
      if (!mine) { mine = { id: newNumber(), owner: u.id, personal: true, title: `${u.name} 的个人会议室`, pass: '', waiting: false, muteOnJoin: false, created: now }; all.push(mine); dirty = true; }
      if (dirty) store.save();
      return { personal: savedInfo(mine), list: all.filter((x) => x.owner === u.id && !x.personal).sort((a, b) => (a.start || 0) - (b.start || 0)).map(savedInfo) };
    },
    'meeting-save'(p, m) {
      const u = o.checkToken(m.token); need(u && !u.disabled, '要先登录账号');
      const now = Date.now(), all = store.list();
      let x = m.id ? all.find((y) => y.id === String(m.id) && y.owner === u.id) : null;
      if (m.id) need(x, '没有这场会议');
      else {
        need(all.filter((y) => y.owner === u.id && !y.personal).length < SAVED_MAX, `最多存 ${SAVED_MAX} 场预约的会议，先删掉几场旧的`);
        x = { id: newNumber(), owner: u.id, personal: false, created: now };
      }
      if (!x.personal) {
        const start = Number(m.start);
        need(Number.isFinite(start) && start > now - 24 * 3600e3 && start < now + 366 * 24 * 3600e3, '开始时间不对');
        x.start = Math.round(start);
        x.minutes = Math.max(15, Math.min(720, Number(m.minutes) | 0 || 60));
      }
      // 会议室（预约在哪间会议室，大屏上会列出来）：只能选自己能预约的；同一间会议室时间重叠的拒绝
      const before = x.room || '';
      if (!x.personal && m.room !== undefined) {
        const r = clean(m.room, 12);
        if (r && r !== before) need(R && R.canBook(u, r), '不能预约这间会议室');
        if (r) {
          const end = x.start + x.minutes * 60e3;
          const clash = all.find((y) => y !== x && y.room === r && !y.personal && y.start < end && y.start + (y.minutes || 60) * 60e3 > x.start);
          need(!clash, `这间会议室那段时间已经被预约了（${clash ? clash.title : ''}）`);
          x.room = r;
        } else delete x.room;
      }
      x.title = clean(m.title, 60) || x.title || `${u.name} 的会议`;
      x.pass = clean(m.pass, 40);
      x.waiting = m.waiting === true;
      x.muteOnJoin = m.muteOnJoin === true;
      // 都核对过了才算数：新的这时候才放进去
      if (!m.id) all.push(x);
      store.save();
      // 正开着的：名称、密码跟着改（设置不动，会议里主持人自己调）
      const live = rooms.get(x.id);
      if (live) { live.title = x.title; live.pass = x.pass; }
      pushDevice(before); if (x.room !== before) pushDevice(x.room);
      return savedInfo(x);
    },
    'meeting-del'(p, m) {
      const u = o.checkToken(m.token); need(u && !u.disabled, '要先登录账号');
      const all = store.list();
      const i = all.findIndex((y) => y.id === String(m.id) && y.owner === u.id && !y.personal);
      need(i >= 0, '没有这场会议');
      const [gone] = all.splice(i, 1);
      store.save();
      pushDevice(gone.room);
      return null;
    },

    // 进房间前先看一眼：有没有这个房间、要不要密码（页面据此决定显示什么）
    peek(p, m) {
      need(mediasoup, why);
      const id = roomId(m.room);
      const room = rooms.get(id), sv = room ? null : savedOf(id);
      if (!room && !sv) miss(p);
      // rec：正在录制。页面在进门前就提示，进不进由本人决定
      return room ? { title: room.title, pass: !!room.pass, n: room.peers.size, max: cfg.maxPeers, ...(room.rec ? { rec: true } : {}) } : { title: sv.title, pass: !!sv.pass, n: 0, max: cfg.maxPeers, ...(sv.start ? { start: sv.start } : {}) };
    },

    async join(p, m) {
      need(!p.room && !p.waitRoom, '已经在会议里了');
      need(!p.comp, '这条连接是替别人共享屏幕用的，不能进会议');
      need(!p.ph, '这条连接是手机替别人推摄像头用的，不能进会议');
      need(!p.rd && !p.ctlOf, '这条连接是会议室大屏或控制器用的，不能进会议');
      need(mediasoup, why);
      const id = roomId(m.room);
      // 预约的会议、个人会议室：第一个人进的时候才开房间
      const room = rooms.get(id) || (savedOf(id) ? await openSaved(id) : null);
      if (!room) miss(p);
      need(!p.room && !p.waitRoom, '已经在会议里了');
      const u = o.checkToken(m.token);
      const owner = !!(u && !u.disabled && u.id === room.owner);
      // 断线重连：凭上次进来时拿到的凭据（一次性），不用再过密码、锁定、等候
      const back = typeof m.rejoin === 'string' ? room.rejoin.get(m.rejoin) : null;
      if (back) room.rejoin.delete(m.rejoin);
      // 会议室大屏凭服务器发的一次性邀请进来（预约在这间的会、临时开会、投屏、会里的人邀请）：不过密码、锁定、等候室
      const inv = typeof m.invite === 'string' ? invites.get(m.invite) : null;
      if (inv) invites.delete(m.invite);
      const rd = inv && inv.until > Date.now() && inv.room === room.id ? roomDevs.get(inv.device) : null;
      if (rd) need(!(rd.peer && rd.peer.room), '会议室已经在别的会议里了');
      const known = owner || !!(back && back.until > Date.now()) || !!rd;
      if (!known) {
        // 密码输错按来源地址限速（免得一个个试）
        if (room.pass) {
          need(o.allow(p.ip), '尝试次数过多，请稍后再试');
          if (!safeEq(clean(m.pass, 40), room.pass)) { o.fail(p.ip); throw new Error(m.pass ? '会议密码不对' : '这个会议要密码'); }
        }
        need(!room.settings.lock, '主持人锁定了会议，现在进不去');
      }
      need(room.peers.size < cfg.maxPeers, `会议人满了（最多 ${cfg.maxPeers} 人）`);
      p.name = (rd && rd.name) || clean(m.name, 30) || (back && back.name) || (u && u.name) || '参会者';
      if (rd) p.roomDev = rd.id;
      p.user = u && !u.disabled ? u.id : '';
      p.hand = false;
      // 等候室：先排着，主持人放行后收到 admitted（里面就是进房间的应答）
      if (!known && room.settings.waiting && room.peers.size) {
        need(room.waiting.size < 50, '等着进会议的人太多了，稍后再试');
        p.waitRoom = room;
        room.waiting.set(p.id, p);
        sendWaiting(room);
        return { waiting: true, title: room.title };
      }
      return enter(room, p, back);
    },
    // 主持人放行 / 拒绝等候的人（all: true 是全部放行）
    admit(p, m) {
      const room = p.room; need(mod(room, p), '只有主持人能这么做');
      const list = m.all ? [...room.waiting.values()] : [room.waiting.get(String(m.peer || ''))].filter(Boolean);
      for (const w of list) {
        if (room.peers.size >= cfg.maxPeers) break;
        room.waiting.delete(w.id);
        tx(w.ws, { ev: 'admitted', data: enter(room, w) });
      }
      sendWaiting(room);
      return null;
    },
    deny(p, m) {
      const room = p.room; need(mod(room, p), '只有主持人能这么做');
      const w = room.waiting.get(String(m.peer || ''));
      if (w) { room.waiting.delete(w.id); w.waitRoom = null; tx(w.ws, { ev: 'closed', reason: '主持人没有让你进入会议' }); try { w.ws.close(); } catch {} sendWaiting(room); }
      return null;
    },
    // 主持人改会议设置：锁定、等候室、允许成员自己解除静音、入会时静音
    set(p, m) {
      const room = p.room; need(mod(room, p), '只有主持人能这么做');
      for (const k of SETTINGS) if (typeof m[k] === 'boolean') room.settings[k] = m[k];
      cast(room, { ev: 'settings', settings: room.settings });
      // 等候室关了：还在等的都放进来
      if (!room.settings.waiting) { for (const w of [...room.waiting.values()]) { if (room.peers.size >= cfg.maxPeers) break; room.waiting.delete(w.id); tx(w.ws, { ev: 'admitted', data: enter(room, w) }); } sendWaiting(room); }
      return null;
    },
    // 主持人静音某个人（peer）或所有人（all）。只能关不能开：开麦得本人自己来
    async mute(p, m) {
      const room = p.room; need(mod(room, p), '只有主持人能这么做');
      const list = m.all ? others(room, p) : [room.peers.get(String(m.peer || ''))].filter((x) => x && x !== p);
      for (const t of list) {
        for (const pr of t.producers.values()) {
          if (pr.appData.source !== 'mic' || pr.paused) continue;
          await pr.pause();
          tx(t.ws, { ev: 'force-mute' });
          cast(room, { ev: 'pause', peer: t.id, id: pr.id, paused: true }, t);
        }
        if (t.phone) phoneSync(t.phone);
      }
      regate(room);
      return null;
    },
    // ---------- 白板与画面批注 ----------
    'wb-mode'(p, m) {
      const room = p.room; need(room, '还没进会议');
      const sharer = () => {
        for (const x of room.peers.values()) {
          if ([...x.producers.values()].some((y) => y.appData.source === 'screen')) return x.id;
        }
        return '';
      };
      const curSharer = sharer();
      const mode = m && ['off', 'annotate', 'board'].includes(m.mode) ? m.mode : room.wb.mode;
      if (typeof (m && m.allowAll) === 'boolean') {
        need(mod(room, p) || room.wb.by === p.id || !room.wb.by, '只有主持人或白板发起人能改权限');
        room.wb.allowAll = m.allowAll;
      }
      if (typeof (m && m.baked) === 'boolean') {
        need(mod(room, p) || curSharer === p.id || room.wb.by === p.id, '只有主持人或共享者能修改批注合成设置');
        room.wb.baked = m.baked;
      }
      if (m && m.mode !== undefined) {
        if (mode === 'off') {
          need(mod(room, p) || room.wb.by === p.id || !room.wb.by, '只有主持人或白板发起人能关闭白板');
          room.wb.mode = 'off'; room.wb.by = ''; room.wb.items = []; room.wb.baked = false;
        } else if (mode === 'board') {
          if (curSharer && curSharer !== p.id) {
            need(mod(room, p), '正在共享屏幕，仅主持人或当前共享者可切换到白板');
          }
          if (room.wb.mode === 'board' && room.wb.by && room.wb.by !== p.id) {
            need(mod(room, p), '已有参会者开启白板');
          }
          if (room.wb.mode !== 'board') room.wb.items = [];
          room.wb.mode = 'board'; room.wb.by = p.id; room.wb.baked = false;
        } else if (mode === 'annotate') {
          need(curSharer, '当前没有共享画面，无法开启批注');
          need(mod(room, p) || curSharer === p.id, '只有主持人或当前共享者能开启画面批注');
          if (room.wb.mode !== 'annotate') room.wb.items = [];
          room.wb.mode = 'annotate'; room.wb.by = p.id;
        }
      }
      cast(room, { ev: 'wb-state', wb: room.wb });
      return room.wb;
    },
    'wb-add'(p, m) {
      const room = p.room; need(room, '还没进会议');
      need(room.wb.mode !== 'off', '白板未开启');
      need(room.wb.allowAll || mod(room, p) || room.wb.by === p.id, '主持人关闭了全员批注');
      const tool = ['pen', 'hl', 'line', 'rect', 'arrow'].includes(m && m.tool) ? m.tool : 'pen';
      const color = typeof (m && m.color) === 'string' && /^#[0-9a-fA-F]{3,8}$/.test(m.color) ? m.color : '#f0525a';
      const w = Math.max(1, Math.min(24, Number(m && m.w) || 3));
      const raw = Array.isArray(m && m.pts) ? m.pts : [];
      const pts = raw.slice(0, 600).filter((pt) => Array.isArray(pt) && pt.length >= 2 && isFinite(pt[0]) && isFinite(pt[1]))
        .map(([x, y]) => [Math.round(Math.min(1, Math.max(0, x)) * 10000) / 10000, Math.round(Math.min(1, Math.max(0, y)) * 10000) / 10000]);
      need(pts.length >= 2, '笔画无效');
      const item = { id: crypto.randomBytes(4).toString('hex'), by: p.id, name: p.name, tool, color, w, pts };
      room.wb.items.push(item);
      if (room.wb.items.length > 400) room.wb.items.splice(0, room.wb.items.length - 400);
      cast(room, { ev: 'wb-add', item });
      return { id: item.id };
    },
    'wb-undo'(p) {
      const room = p.room; need(room, '还没进会议');
      for (let i = room.wb.items.length - 1; i >= 0; i--) {
        if (room.wb.items[i].by === p.id) {
          const [gone] = room.wb.items.splice(i, 1);
          cast(room, { ev: 'wb-del', id: gone.id });
          break;
        }
      }
      return null;
    },
    'wb-clear'(p) {
      const room = p.room; need(room, '还没进会议');
      if (mod(room, p) || room.wb.by === p.id) room.wb.items = [];
      else room.wb.items = room.wb.items.filter((x) => x.by !== p.id);
      cast(room, { ev: 'wb-state', wb: room.wb });
      return null;
    },
    'wb-laser'(p, m) {
      const room = p.room; if (!room || room.wb.mode === 'off') return null;
      const x = Number(m && m.x), y = Number(m && m.y);
      if (!isFinite(x) || !isFinite(y)) return null;
      cast(room, { ev: 'wb-laser', by: p.id, name: p.name, x: Math.min(1, Math.max(0, x)), y: Math.min(1, Math.max(0, y)) }, p);
      return null;
    },
    // 举手 / 放下。主持人可以替别人放下
    hand(p, m) {
      const room = p.room; need(room, '还没进会议');
      let t = p;
      if (m.peer && m.peer !== p.id) { need(mod(room, p) && m.on === false, '只有主持人能放下别人的手'); t = room.peers.get(String(m.peer)); need(t, '对方已经不在会议里'); }
      t.hand = m.on !== false;
      cast(room, { ev: 'hand', peer: t.id, on: t.hand });
      return null;
    },
    // 会议里的消息：文字（可以带表情符号），或者一个内置表情（sticker：页面自带的那一套里的编号，服务器只认格式）。
    // 只转给当时在场的人，服务器不存。页面把它同时显示在聊天栏和画面上的弹幕里
    chat(p, m) {
      const room = p.room; need(room, '还没进会议');
      const sticker = typeof m.sticker === 'string' && /^[a-z0-9-]{1,32}$/.test(m.sticker) ? m.sticker : '';
      const text = sticker ? '' : clean(m.text, 500);
      need(text || sticker, '消息是空的');
      const now = Date.now();
      need(now - (p.chatAt || 0) > 400, '发得太快了');
      p.chatAt = now;
      cast(room, sticker ? { ev: 'chat', from: p.id, name: p.name, sticker, t: now } : { ev: 'chat', from: p.id, name: p.name, text, t: now });
      return null;
    },

    // 传输通道：每人一条上行（send）、一条下行（recv）
    async transport(p, m) {
      const room = p.room; need(room, '还没进会议');
      const dir = m.dir === 'recv' ? 'recv' : 'send';
      need(![...p.transports.values()].some((t) => t.appData.dir === dir), '这个方向的通道已经有了');
      const t = await room.router.createWebRtcTransport({ webRtcServer: room.slot.server, enableUdp: true, enableTcp: true, preferUdp: true, initialAvailableOutgoingBitrate: 4_000_000, appData: { dir } });
      if (dir === 'send') await t.setMaxIncomingBitrate(cfg.maxUpKbps * 1000).catch(() => {});
      p.transports.set(t.id, t);
      return { id: t.id, iceParameters: t.iceParameters, iceCandidates: t.iceCandidates, dtlsParameters: t.dtlsParameters };
    },
    async connect(p, m) {
      const t = p.transports.get(m.id); need(t, '没有这条通道');
      await t.connect({ dtlsParameters: m.dtlsParameters });
      return null;
    },

    async produce(p, m) {
      const room = p.room; need(room, '还没进会议');
      const t = p.transports.get(m.transport); need(t && t.appData.dir === 'send', '没有上行通道');
      const source = String(m.source || '');
      need(SOURCES[source] && SOURCES[source] === m.kind, '不认识的内容类型');
      // 共享屏幕只能用客户端（本机采集，能按应用共享、带系统声音），网页参会只发麦克风和摄像头
      need(source === 'mic' || source === 'cam', '网页参会不能共享屏幕，请用客户端共享');
      need(![...p.producers.values()].some((x) => x.appData.source === source), '这一路已经在发了');
      if (source === 'mic') need(room.settings.allowUnmute || mod(room, p), '主持人没有允许自己解除静音，可以先举手');
      const pr = await t.produce({ kind: m.kind, rtpParameters: m.rtpParameters, appData: { source, peer: p.id } });
      p.producers.set(pr.id, pr);
      pr.on('transportclose', () => { p.producers.delete(pr.id); room.audible.delete(pr.id); });
      if (source === 'mic') room.levels.addProducer({ producerId: pr.id }).catch(() => {});
      cast(room, { ev: 'produce', peer: p.id, producer: { id: pr.id, kind: pr.kind, source, paused: pr.paused } }, p);
      recAdd(room, pr, p);
      return { id: pr.id };
    },
    // 停发一路（关摄像头、停止共享）
    unproduce(p, m) {
      const pr = p.producers.get(m.id);
      // 手机推的那一路：在电脑上关掉，手机那头也停
      if (pr && pr.appData.phone) return handlers['phone-off'](p, { source: pr.appData.source });
      if (pr) { p.producers.delete(pr.id); pr.close(); cast(p.room, { ev: 'unproduce', peer: p.id, id: pr.id }, p); }
      return null;
    },
    // 暂停 / 恢复一路（静音麦克风：不断开，恢复得快）
    async pause(p, m) {
      const pr = p.producers.get(m.id); need(pr && p.room, '没有这一路');
      await setPaused(p, pr, m.on !== false);
      if (pr.appData.phone && p.phone) phoneSync(p.phone);
      return null;
    },

    // 订阅别人的一路。先暂停着建，页面那边准备好了再 resume（免得开头几帧丢了要等下一个关键帧）
    async consume(p, m) {
      const room = p.room; need(room, '还没进会议');
      const t = [...p.transports.values()].find((x) => x.appData.dir === 'recv'); need(t, '没有下行通道');
      // 自己名下的只能订两种：手机推的摄像头（电脑上看自己的手机画面）、自己的客户端推的屏幕（摆图层时看实际合成出来的画面）；
      // 会议大屏多一种，见下
      // 会议大屏（p.roomDev）：笔记本投上来的就挂在大屏名下，大屏要自己显示、放出声音，所以电脑声音那一路也能订
      const selfOk = (pr) => (pr.appData.phone && pr.kind === 'video') || (p.comp && (pr.appData.source === 'screen' || (p.roomDev && pr.appData.source === 'screen-audio')));
      const owner = [...room.peers.values()].find((x) => x.producers.has(m.producer) && (x !== p || selfOk(x.producers.get(m.producer))));
      need(owner, '对方已经停了这一路');
      need(room.router.canConsume({ producerId: m.producer, rtpCapabilities: m.caps }), '这台设备解不了对方发的格式');
      const c = await t.consume({ producerId: m.producer, rtpCapabilities: m.caps, paused: true, appData: { want: false } });
      p.consumers.set(c.id, c);
      const isMic = owner.producers.get(m.producer).appData.source === 'mic';
      if (isMic) { if (!room.micCons.has(m.producer)) room.micCons.set(m.producer, new Set()); room.micCons.get(m.producer).add(c); }
      const forget = () => { p.consumers.delete(c.id); const set = room.micCons.get(m.producer); if (set) { set.delete(c); if (!set.size) room.micCons.delete(m.producer); } };
      c.observer.on('close', forget);
      c.on('producerclose', () => { forget(); tx(p.ws, { ev: 'consumer-closed', id: c.id }); });
      return { id: c.id, producer: m.producer, kind: c.kind, rtpParameters: c.rtpParameters, type: c.type };
    },
    async resume(p, m) {
      const c = p.consumers.get(m.id); need(c, '没有这一路');
      c.appData.want = true;
      // 麦克风的订阅放不放行由 regate 定（开麦的人多了只转最近出声的几路）
      if (p.room && [...p.room.micCons.values()].some((set) => set.has(c))) regate(p.room); else await c.resume();
      return null;
    },
    // 小窗只要低分辨率那一层，放大了再要高的：省下行带宽
    async layers(p, m) {
      const c = p.consumers.get(m.id);
      if (c && c.type !== 'simple') await c.setPreferredLayers({ spatialLayer: Math.max(0, Math.min(2, m.spatial | 0)) }).catch(() => {});
      return null;
    },
    // 观看端画面卡住或切回前台时主动要一个关键帧
    async keyframe(p, m) {
      const c = p.consumers.get(m.id);
      if (c && c.kind === 'video') await c.requestKeyFrame().catch(() => {});
      return null;
    },
    unconsume(p, m) {
      const c = p.consumers.get(m.id);
      if (c) { p.consumers.delete(c.id); c.close(); }
      return null;
    },

    // ---------- 客户端共享屏幕 ----------
    // 共享屏幕只能在客户端里做：客户端的会议窗口（就是这个参会页，跑在客户端里）要一个共享码，经本机交给客户端自己
    // （不经过服务器转给任何设备）；客户端另开一条连接凭它进来（companion），把选中的屏幕或应用、系统声音以这个人的名义发出来。
    // 伴随连接不算参会者：不进名单、不能订阅、不能聊天，只能推这一路。共享码一次性、两分钟内有效。
    'share-token'(p) {
      const room = p.room; need(room, '还没进会议');
      need(![...room.peers.values()].some((x) => [...x.producers.values()].some((y) => y.appData.source === 'screen')), '已经有人在共享屏幕，等对方停了再共享');
      need(!p.comp, '已经在用客户端共享了');
      const now = Date.now();
      for (const [k, v] of shareTokens) if (v.until < now || v.peer === p.id) shareTokens.delete(k);
      const token = crypto.randomBytes(18).toString('base64url');
      shareTokens.set(token, { room: room.id, peer: p.id, until: now + SHARE_TTL });
      return { token, room: room.id, ttl: SHARE_TTL / 1000 };
    },
    companion(p, m) {
      need(!p.room && !p.waitRoom && !p.comp, '这条连接已经在用了');
      need(o.allow(p.ip), '尝试次数过多，请稍后再试');
      const t = shareTokens.get(String(m.token || ''));
      if (!t || t.until < Date.now()) { o.fail(p.ip); throw new Error('共享码不对，或者已经过期了'); }
      shareTokens.delete(String(m.token));
      const room = rooms.get(t.room);
      const owner = room && room.peers.get(t.peer);
      need(owner, '发起共享的人已经不在会议里');
      need(!owner.comp, '已经有一个客户端在替这个人共享');
      // device：客户端报自己的设备码，给“允许别人请求控制这台电脑”用。只认本人账号名下、在线的那台，
      // 对不上（没登录、设备不归这个账号）就当没报，照常共享，只是不能请求控制
      const device = String(m.device || '');
      const mine = owner.user && o.devices && device ? o.devices(owner.user).some((d) => d.id === device) : false;
      // layers：这个客户端能显示主讲人摆的图层。compose：图层是在编码前合成进推出去的画面的（不再是屏幕上的透明窗口，
      // 本机屏幕上看不到）；matte：还能给摄像头小窗去背景（人像分割）。见 docs/compositor.md
      p.comp = { room, owner, transport: null, prods: [], device: mine ? device : '', ctl: false, layers: m.layers === 1, compose: m.compose === 1, matte: m.matte === 1 };
      owner.comp = p;
      if (owner.roomDev) pushDevice(owner.roomDev); // 会议室：大屏、手机上显示“某某 正在投屏”
      return { title: room.title, name: owner.name };
    },
    // 伴随连接发来 SDP offer（一条视频轨 = 屏幕，可以再带一条音轨 = 系统声音），回 answer
    async publish(p, m) {
      const c = p.comp; need(c && !p.room, '先凭共享码连进来');
      need(!c.transport, '已经在推了');
      const { room, owner } = c;
      need(owner.room === room, '发起共享的人已经不在会议里');
      need(![...room.peers.values()].some((x) => [...x.producers.values()].some((y) => y.appData.source === 'screen')), '已经有人在共享屏幕，等对方停了再共享');
      const offer = sdpx.parseOffer(m.sdp);
      const video = offer.media.find((x) => x.kind === 'video' && x.port !== 0);
      need(video, '这份 offer 里没有视频轨');
      const audio = offer.media.find((x) => x.kind === 'audio' && x.port !== 0);
      const fp = offer.fingerprint || video.fingerprint;
      need(fp, '这份 offer 里没有 DTLS 指纹');
      const t = await room.router.createWebRtcTransport({ webRtcServer: room.slot.server, enableUdp: true, enableTcp: true, preferUdp: true, appData: { dir: 'send' } });
      c.transport = t;
      try {
        await t.setMaxIncomingBitrate(cfg.maxUpKbps * 1000).catch(() => {});
        await t.connect({ dtlsParameters: { role: 'client', fingerprints: [fp] } });
        const accepted = new Map();
        for (const [sec, source] of [[video, 'screen'], [audio, 'screen-audio']]) {
          if (!sec) continue;
          // 对方列的格式挨个试，转发端收下哪个算哪个
          for (const cand of sdpx.candidates(sec, room.router.rtpCapabilities)) {
            try {
              const pr = await t.produce({ kind: sec.kind, rtpParameters: cand.params, appData: { source, peer: owner.id } });
              c.prods.push(pr);
              accepted.set(sec.mid, cand);
              break;
            } catch {}
          }
        }
        need(accepted.has(video.mid), '视频格式对不上（要 H.264 约束基线档或 VP8）');
        for (const pr of c.prods) {
          owner.producers.set(pr.id, pr);
          cast(room, { ev: 'produce', peer: owner.id, producer: { id: pr.id, kind: pr.kind, source: pr.appData.source, paused: false } }, owner);
          recAdd(room, pr, owner);
        }
        // 会议大屏多给一个 audio：电脑声音那一路的编号，大屏要自己放出来（协议 10.10）
        const sa = owner.roomDev && c.prods.find((x) => x.appData.source === 'screen-audio');
        tx(owner.ws, { ev: 'companion', on: true, screen: c.prods[0].id, layers: c.layers, compose: c.compose, matte: c.matte, ...(sa ? { audio: sa.id } : {}) });
        note('meet.share', { room: room.id, audio: c.prods.length > 1 });
        return { sdp: sdpx.buildAnswer(offer, accepted, t) };
      } catch (e) {
        for (const pr of c.prods) { try { pr.close(); } catch {} }
        c.prods = [];
        try { t.close(); } catch {}
        c.transport = null;
        throw e;
      }
    },
    // ---------- 客户端共享时的图层 ----------
    // 主讲人在页面上摆摄像头小窗、图片，客户端把它们真的显示在那台电脑的屏幕上，推出去的屏幕自然带着。
    // 服务器只转交给这个人自己的客户端，不存、不给别人
    'comp-layers'(p, m) {
      need(p.room && p.comp, '没在用客户端共享');
      need(p.comp.comp && p.comp.comp.layers, '那台电脑上的客户端版本太旧，不支持图层');
      const list = Array.isArray(m.layers) ? m.layers : [];
      need(list.length <= 16, '图层最多 16 个');
      const num = (v, lo, hi) => (typeof v === 'number' && isFinite(v) ? Math.min(hi, Math.max(lo, v)) : lo);
      const id = (v) => (typeof v === 'string' && /^[\w-]{1,40}$/.test(v) ? v : '');
      const layers = list.map((l) => ({ id: id(l && l.id), kind: l && l.kind === 'cam' ? 'cam' : 'img', x: num(l.x, 0, 1), y: num(l.y, 0, 1), w: num(l.w, 0.02, 1), round: l.round === true, img: id(l.img), matte: l.kind === 'cam' && l.matte === true && p.comp.comp.matte }))
        .filter((l) => l.id && (l.kind === 'cam' || l.img));
      need(layers.filter((l) => l.kind === 'cam').length <= 1, '本机原生摄像头图层只能有一个');
      tx(p.comp.ws, { ev: 'layers', layers });
      return null;
    },
    // 图片：PNG / JPEG 原始字节（base64），最多 32 个独立编号（同编号可反复刷新，给文字/动态图层用）
    'comp-img'(p, m) {
      const cp = p.room && p.comp; need(cp, '没在用客户端共享');
      const c = cp.comp;
      need(c && c.layers, '那台电脑上的客户端版本太旧，不支持图层');
      need(typeof m.id === 'string' && /^[\w-]{1,40}$/.test(m.id), '图片编号不对');
      need(typeof m.data === 'string' && m.data.length <= 240 * 1024, '图片太大了');
      const head = Buffer.from(m.data.slice(0, 16), 'base64');
      const png = head[0] === 0x89 && head[1] === 0x50 && head[2] === 0x4e && head[3] === 0x47, jpg = head[0] === 0xff && head[1] === 0xd8;
      need(png || jpg, '只收 PNG、JPEG 图片');
      if (!c.imgIds) c.imgIds = new Set();
      if (!c.imgIds.has(m.id)) {
        need(c.imgIds.size < 32, '这次共享加的图层素材太多了');
        c.imgIds.add(m.id);
      }
      tx(cp.ws, { ev: 'img', id: m.id, data: m.data });
      return null;
    },
    // 动态图层实时帧（视频文件、多机位设备、副屏/虚拟屏）：按图层编号快速刷新 JPEG/PNG 帧
    'comp-frame'(p, m) {
      const cp = p.room && p.comp;
      if (!cp || !cp.comp || !cp.comp.layers) return null;
      if (typeof m.id !== 'string' || !/^[\w-]{1,40}$/.test(m.id)) return null;
      if (typeof m.data !== 'string' || m.data.length > 240 * 1024) return null;
      tx(cp.ws, { ev: 'img', id: m.id, data: m.data });
      return null;
    },
    // 客户端报摄像头小窗的状态（ok / unsupported / denied / none / busy），转给发起的人
    'layers-state'(p, m) {
      const c = p.comp; need(c && !p.room, '先凭共享码连进来');
      const cam = ['ok', 'unsupported', 'denied', 'none', 'busy', ''].includes(m.cam) ? m.cam : '';
      tx(c.owner.ws, { ev: 'comp-cam', cam });
      return null;
    },
    // 本人在页面上点了停止（或者主持人请他停）
    'companion-stop'(p) {
      if (p.room && p.comp) dropComp(p.comp, '已停止共享');
      return null;
    },

    // ---------- 手机当摄像头 / 麦克风 ----------
    // 本人在电脑上要一个手机码（页面显示成二维码）；手机扫码打开的页面另开一条连接凭它进来（phone），
    // 用浏览器的摄像头、麦克风以本人的名义推进会议。手机那条连接不算参会者：不进名单、不能订阅、不能聊天，只能推这两路。
    // 手机码一次性、5 分钟内有效；同一个人同一时间只连一部手机，新扫的顶掉旧的
    'phone-token'(p, m) {
      const room = p.room; need(room, '还没进会议');
      const multi = !!(m && m.multi);
      if (multi) need(peerPhones(p).length < 6, '最多同时连接 6 个多机位设备');
      const now = Date.now();
      for (const [k, v] of phoneTokens) if (v.until < now || (!multi && v.peer === p.id && !v.back)) phoneTokens.delete(k);
      need(phoneTokens.size < 5000, '服务器上待用的连接码太多了，稍后再试');
      const token = crypto.randomBytes(18).toString('base64url');
      phoneTokens.set(token, { room: room.id, peer: p.id, until: now + PHONE_TTL, multi });
      return { token, ttl: PHONE_TTL / 1000 };
    },
    phone(p, m) {
      need(!p.room && !p.waitRoom && !p.comp && !p.ph, '这条连接已经在用了');
      need(o.allow(p.ip), '尝试次数过多，请稍后再试');
      const key = String(m.token || '');
      const t = phoneTokens.get(key);
      if (!t || t.until < Date.now()) { o.fail(p.ip); throw new Error(m.back ? '连接断开太久了，在电脑上重新打开二维码扫一次' : '二维码不对或者已经过期了，在电脑上重新打开二维码扫一次'); }
      phoneTokens.delete(key);
      const room = rooms.get(t.room);
      const owner = room && room.peers.get(t.peer);
      need(owner, '电脑上的会议页已经不在会议里了');
      if (!owner.phones) owner.phones = new Map();
      const multi = !!t.multi;
      if (multi) {
        need(owner.phones.size < 6, '最多同时连接 6 个多机位设备');
      } else {
        // 兼容旧单机模式：别的码作废，已经连着的那部让位
        for (const [k, v] of phoneTokens) if (v.peer === owner.id) phoneTokens.delete(k);
        if (owner.phone) dropPhone(owner.phone, '换了一部手机');
      }
      const id = t.id || ('cam-' + crypto.randomBytes(3).toString('hex'));
      p.ph = { id, multi, room, owner, prods: new Map(), bg: false, facing: '', held: false, holdTimer: null, key: crypto.randomBytes(18).toString('base64url'), label: clean(m.label, 40) };
      owner.phones.set(id, p);
      owner.phone = p;
      note('meet.phone', { room: room.id, back: !!t.back, multi });
      phoneSync(p);
      return { title: room.title, name: owner.name, key: p.ph.key, caps: room.router.rtpCapabilities };
    },
    async 'phone-transport'(p) {
      const h = p.ph; need(h && !h.held, '先扫码连进来');
      need(!p.transports.size, '通道已经有了');
      const t = await h.room.router.createWebRtcTransport({ webRtcServer: h.room.slot.server, enableUdp: true, enableTcp: true, preferUdp: true, appData: { dir: 'send' } });
      await t.setMaxIncomingBitrate(cfg.maxUpKbps * 1000).catch(() => {});
      if (!p.ph || p.ph !== h) { t.close(); throw new Error('连接已经断开'); }
      p.transports.set(t.id, t);
      return { id: t.id, iceParameters: t.iceParameters, iceCandidates: t.iceCandidates, dtlsParameters: t.dtlsParameters };
    },
    async 'phone-produce'(p, m) {
      const h = p.ph; need(h && !h.held, '电脑上的会议页暂时断开了，等它连回来');
      const t = p.transports.get(m.transport); need(t, '没有上行通道');
      const source = String(m.source || '');
      need((source === 'cam' || source === 'mic') && SOURCES[source] === m.kind, '手机只能发摄像头和麦克风');
      need(!h.prods.has(source), '这一路已经在发了');
      const { room, owner } = h;
      // 多机位模式且已有主摄像头时，新增机位作为辅助机位（aux-cam），不顶掉主摄像头，可供本机预览、随时切换与 OBS 图层合成
      const hasCam = [...owner.producers.values()].some((x) => x.appData.source === 'cam');
      const hasMic = [...owner.producers.values()].some((x) => x.appData.source === 'mic' && !x.paused);
      const auxCam = h.multi && source === 'cam' && hasCam;
      const auxMic = h.multi && source === 'mic' && hasMic;
      const appSource = auxCam ? 'aux-cam' : source;
      // 主持人没让自己解除静音、或多机位已有正在用的麦：先静着待命，随时可从下拉框切过来
      const paused = source === 'mic' && (auxMic || !(room.settings.allowUnmute || mod(room, owner)));
      const pr = await t.produce({ kind: m.kind, rtpParameters: m.rtpParameters, paused, appData: { source: appSource, camId: h.id, peer: owner.id, phone: true } });
      if (p.ph !== h || h.held || owner.room !== room || h.prods.has(source)) { pr.close(); throw new Error('电脑上的会议页暂时断开了，等它连回来'); }
      // 非辅助机位：本人在电脑上自己开着的同一路让给它
      if (!auxCam && !auxMic) {
        for (const x of [...owner.producers.values()]) {
          if (x.appData.source !== source) continue;
          if (source === 'mic' && h.multi && x.appData.phone) { await x.pause().catch(() => {}); continue; }
          owner.producers.delete(x.id);
          try { x.close(); } catch {}
          cast(room, { ev: 'unproduce', peer: owner.id, id: x.id }, owner);
          tx(owner.ws, { ev: 'phone-took', source });
        }
      }
      h.prods.set(source, pr);
      owner.producers.set(pr.id, pr);
      if (source === 'mic') room.levels.addProducer({ producerId: pr.id }).catch(() => {});
      if (!auxCam) cast(room, { ev: 'produce', peer: owner.id, producer: { id: pr.id, kind: pr.kind, source, paused: pr.paused } }, owner);
      recAdd(room, pr, owner);
      phoneSync(p);
      return { id: pr.id, paused: pr.paused };
    },
    // 手机上点了静音 / 关画面，或者切到后台（画面停着，别人那边显示成头像，不是卡住的一帧）
    async 'phone-pause'(p, m) {
      const h = p.ph; need(h && !h.held, '电脑上的会议页暂时断开了，等它连回来');
      const pr = h.prods.get(String(m.source || '')); need(pr, '没有这一路');
      await setPaused(h.owner, pr, m.on !== false);
      phoneSync(p);
      return null;
    },
    'phone-unproduce'(p, m) {
      need(p.ph, '先扫码连进来');
      phoneUnproduce(p, String(m.source || ''));
      phoneSync(p);
      return null;
    },
    // 手机切到后台 / 回到前台、换了前后摄像头：只是报给电脑上的本人看（前置的画面自己看时镜像）
    'phone-info'(p, m) {
      need(p.ph, '先扫码连进来');
      if (typeof m.bg === 'boolean') p.ph.bg = m.bg;
      if (m.facing === 'user' || m.facing === 'environment') p.ph.facing = m.facing;
      phoneSync(p);
      return null;
    },
    // 手机上点了结束：和断线不同，不留续连码。连接随即关掉，不另给应答
    'phone-bye'(p) {
      if (p.ph) dropPhone(p, '已在手机上结束');
      return null;
    },
    // 本人在电脑上：在任意已连机位与本机之间切换主摄像头 / 主麦克风（不断开其他机位，随时可切回）
    async 'phone-active'(p, m) {
      const room = p.room; need(room, '还没进会议');
      const source = m && m.source === 'mic' ? 'mic' : 'cam';
      const targetId = String((m && m.id) || '');
      const targetPc = targetId && p.phones ? p.phones.get(targetId) : null;
      if (targetId) need(targetPc && targetPc.ph && targetPc.ph.prods.has(source), '这个机位没有开启该来源');
      if (source === 'cam') {
        const targetPr = targetPc ? targetPc.ph.prods.get('cam') : null;
        for (const x of [...p.producers.values()]) {
          if (x === targetPr || x.appData.source !== 'cam') continue;
          if (x.appData.phone) {
            x.appData.source = 'aux-cam';
            cast(room, { ev: 'unproduce', peer: p.id, id: x.id }, p);
          } else {
            p.producers.delete(x.id);
            try { x.close(); } catch {}
            cast(room, { ev: 'unproduce', peer: p.id, id: x.id }, p);
            tx(p.ws, { ev: 'phone-took', source: 'cam' });
          }
        }
        if (targetPr && targetPr.appData.source !== 'cam') {
          targetPr.appData.source = 'cam';
          cast(room, { ev: 'produce', peer: p.id, producer: { id: targetPr.id, kind: targetPr.kind, source: 'cam', paused: targetPr.paused } }, p);
        }
      } else {
        const targetPr = targetPc ? targetPc.ph.prods.get('mic') : null;
        if (targetPr) need(room.settings.allowUnmute || mod(room, p), '主持人没有允许自己解除静音，可以先举手');
        for (const x of [...p.producers.values()]) {
          if (x === targetPr || x.appData.source !== 'mic' || x.paused) continue;
          await setPaused(p, x, true);
        }
        if (targetPr && targetPr.paused) await setPaused(p, targetPr, false);
      }
      for (const pc of peerPhones(p)) if (pc.ph) phoneSync(pc);
      return null;
    },
    // 本人在电脑上：停掉某个机位（或全部机位）的某一路（source），或者断开连接
    'phone-off'(p, m) {
      need(p.room, '还没进会议');
      const list = m && m.id && p.phones ? [p.phones.get(String(m.id))].filter(Boolean) : peerPhones(p);
      for (const pc of list) {
        if (m && m.source) { phoneUnproduce(pc, String(m.source)); tx(pc.ws, { ev: 'off', source: String(m.source) }); phoneSync(pc); }
        else dropPhone(pc, pc.ph && pc.ph.multi ? '电脑上断开了设备' : '电脑上断开了手机');
      }
      return null;
    },

    // 主持人指定 / 取消联席主持人；把主持人转让给别人（自己变回普通成员）
    cohost(p, m) {
      const room = p.room; need(room && room.host === p.id, '只有主持人能指定联席主持人');
      const t = room.peers.get(String(m.peer || '')); need(t && t !== p, '对方已经不在会议里');
      if (m.on === false) room.cohosts.delete(t.id); else room.cohosts.add(t.id);
      cast(room, { ev: 'cohost', peer: t.id, on: room.cohosts.has(t.id) });
      sendWaiting(room);
      return null;
    },
    'host-give'(p, m) {
      const room = p.room; need(room && room.host === p.id, '只有主持人能转让');
      const t = room.peers.get(String(m.peer || '')); need(t && t !== p, '对方已经不在会议里');
      room.host = t.id;
      room.cohosts.delete(t.id);
      cast(room, { ev: 'host', peer: t.id });
      sendWaiting(room);
      return null;
    },
    // 用客户端共享屏幕的人：允许 / 不允许别人请求控制那台电脑。允许了，别人才看得到设备码、才能去发“请求连接”
    // （连不连得上仍然由坐在那台电脑前的人在本机点接受，见规范 3.5）
    'share-control'(p, m) {
      const room = p.room; need(room && p.comp && p.comp.comp && p.comp.comp.prods.length, '现在没有在用客户端共享屏幕');
      const c = p.comp.comp;
      need(c.device, '这次共享没法请求控制');
      c.ctl = m.on !== false;
      cast(room, { ev: 'screen-ctl', peer: p.id, device: c.ctl ? c.device : '' });
      return null;
    },

    // 主持人：请某人出去、结束会议
    kick(p, m) {
      const room = p.room; need(mod(room, p), '只有主持人能这么做');
      const t = room.peers.get(String(m.peer || '')); need(t && t !== p, '对方已经不在会议里');
      need(room.host === p.id || !mod(room, t), '联席主持人不能请主持人和别的联席主持人离开');
      tx(t.ws, { ev: 'closed', reason: '主持人请你离开了会议' });
      leave(t, true);
      try { t.ws.close(); } catch {}
      return null;
    },
    end(p) {
      const room = p.room; need(room && room.host === p.id, '只有主持人能结束会议');
      closeRoom(room, '主持人结束了会议');
      return null;
    },
    leave(p) { leave(p, true); return null; },

    // ---------- 录制（docs/protocol.md 10.9） ----------
    // 只有主持人能开始、停止。开始后所有人收到 record {on: true, since, by}，停了收到 record {on: false, reason}
    async record(p, m) {
      const room = p.room; need(room && room.host === p.id, '只有主持人能开始或停止录制');
      if (m.on === false) { stopRec(room, ''); return recInfo(room); }
      need(rec && rec.available, recWhy());
      need(!room.rec, '已经在录了');
      room.rec = rec.start(room, p.name, (reason) => {
        room.rec = null;
        cast(room, { ev: 'record', on: false, reason: reason || '' });
        phoneRec(room);
      });
      for (const x of room.peers.values()) for (const pr of x.producers.values()) recAdd(room, pr, x);
      cast(room, { ev: 'record', ...recInfo(room) });
      phoneRec(room);
      return recInfo(room);
    },
    // 我的录像：只有发起会议的账号（录像记下的 owner）看得到、管得了
    'my-recordings'(p, m) {
      const u = o.checkToken(m.token); need(u && !u.disabled, '要先登录账号');
      return { available: !!(rec && rec.available), why: rec && rec.available ? '' : recWhy(), maxKeepDays: rec ? rec.cfg.maxKeepDays : 0, list: rec ? rec.list(u.id) : [] };
    },
    'recording-set'(p, m) { const u = o.checkToken(m.token); need(u && !u.disabled && rec, '要先登录账号'); return rec.setKeep(u.id, m.id, m.keepDays); },
    'recording-del'(p, m) { const u = o.checkToken(m.token); need(u && !u.disabled && rec, '要先登录账号'); rec.del(u.id, m.id); return null; },
    'recording-retry'(p, m) { const u = o.checkToken(m.token); need(u && !u.disabled && rec, '要先登录账号'); return rec.retry(u.id, m.id); },
    // 分享：显式生成一个链接（/r/<分享码>，days 天后失效，不填就到录像删掉为止）；on: false 收回
    'recording-share'(p, m) { const u = o.checkToken(m.token); need(u && !u.disabled && rec, '要先登录账号'); return rec.share(u.id, m.id, m.on !== false, m.days); },
    // 自己播放：一个 6 小时内有效的签名地址（相对站点根目录）
    'recording-url'(p, m) { const u = o.checkToken(m.token); need(u && !u.disabled && rec, '要先登录账号'); return { path: rec.signedPath(u.id, m.id) }; },

    // ---------- 会议室（会议大屏） ----------
    // 设备通道报到：票据是客户端凭设备私钥向服务器换的（/api/room-ticket），页面拿不到私钥。同一台设备新的顶掉旧的
    'room-hello'(p, m) {
      need(R, '这台服务器不支持会议室');
      need(!p.room && !p.waitRoom && !p.comp && !p.ph && !p.ctlOf, '这条连接已经在用了');
      const id = R.ticket(String(m.ticket || ''));
      need(id, '会议室票据不对或者过期了');
      const info = R.get(id);
      need(info, '服务器上没有这台设备');
      const old = roomDevs.get(id);
      const rd = { id, ws: p.ws, name: info.name, claimed: !!info.owners.length, code: '', codeUntil: 0, ctl: '', peer: null, castName: '', waiter: null, report: null, ctls: new Set() };
      if (old) {
        // 页面刷新、断线重连：接着用原来的投屏码、控制码，在会议里的参会身份也接过来
        Object.assign(rd, { code: old.code, codeUntil: old.codeUntil, peer: old.peer, castName: old.castName, report: old.report });
        rd.ctl = old.ctl; for (const c of old.ctls) rd.ctls.add(c);
        if (old.waiter) old.waiter.bad(new Error('会议室大屏重新连上了，再试一次'));
        old.ctls.clear(); old.ctl = '';
        if (old.ws !== p.ws) { tx(old.ws, { ev: 'closed', reason: '这台会议室在别处重新连上了' }); try { old.ws.close(); } catch {} }
        roomDevs.delete(id);
      }
      for (const x of roomDevs.values()) if (x.ws === p.ws) need(false, '这条连接已经在用了');
      if (!rd.code) newCode(rd);
      if (!rd.ctl) newCtl(rd);
      p.rd = rd;
      roomDevs.set(id, rd);
      R.touch(id);
      note('meet.room-on', { dev: id, claimed: rd.claimed });
      if (R.changed) R.changed(id);
      return roomState(rd);
    },
    // 页面定时来要一次（没认领时 15 秒一次，等着被认领；平时一分钟一次刷新日程）
    'room-state'(p) { need(p.rd, '会议室还没报到'); syncInfo(p.rd); return roomState(p.rd); },
    // 预约在这间会议室的会：拿一个一次性邀请，页面用参会连接 join {room, invite}
    async 'room-join'(p, m) {
      const rd = p.rd; need(rd && rd.claimed, '会议室还没登记到账号下');
      need(!inMeeting(rd), '已经在会议里了，先离开');
      const sv = savedOf(String(m.id || ''));
      need(sv && sv.room === rd.id, '这场会没有预约在这间会议室');
      const room = rooms.get(sv.id) || (await openSaved(sv.id));
      return { room: room.id, title: room.title, invite: newInvite(room.id, rd) };
    },
    // 临时开会：会议记在设备第一个所有者账号名下，大屏进去就是主持人
    async 'room-adhoc'(p, m) {
      const rd = p.rd; need(rd && rd.claimed, '会议室还没登记到账号下');
      need(!inMeeting(rd), '已经在会议里了，先离开');
      let id = '';
      do { id = Array.from({ length: 10 }, () => ROOM_CHARS[crypto.randomInt(ROOM_CHARS.length)]).join(''); } while (rooms.has(id));
      const room = await makeRoom(id, roomOwner(rd), clean(m.title, 60) || `${rd.name} 的会议`, '', {});
      note('meet.create', { room: id, by: rd.name, pass: false, dev: rd.id });
      return { room: id, title: room.title, invite: newInvite(id, rd) };
    },
    // 大屏（或手机）停掉正在投的屏
    'room-cast-stop'(p) {
      const rd = p.rd; need(rd, '会议室还没报到');
      if (casting(rd)) dropComp(rd.peer.comp, '会议室停止了投屏');
      return null;
    },
    // 大屏页面报自己的状态（麦克风、摄像头、布局、参会者摘要），服务器转给连着的手机
    'room-report'(p, m) {
      const rd = p.rd; need(rd, '会议室还没报到');
      const s = m.state && typeof m.state === 'object' ? m.state : {};
      const people = (Array.isArray(s.people) ? s.people : []).slice(0, 40).map((x) => ({ id: clean(x && x.id, 20), name: clean(x && x.name, 30), host: !!(x && x.host), mic: !!(x && x.mic), room: !!(x && x.room) }));
      rd.report = { mic: !!s.mic, cam: !!s.cam, layout: clean(s.layout, 10), host: !!s.host, mod: !!s.mod, tip: clean(s.tip, 120), people };
      for (const c of rd.ctls) tx(c.ws, { ev: 'state', ...roomState(rd), page: rd.report });
      return null;
    },
    // 笔记本投屏：凭大屏上的投屏码（看得到码就说明人在会议室里，不用登录）。
    // 大屏在会里：直接给它的参会身份发共享码，投上来的就是会议里的共享屏幕；空闲：先开一个锁定的投屏房间、叫大屏进去。
    // 回的共享码交给本机客户端的 meet_share（和会议窗口共享屏幕同一条路，协议 10.5）
    async cast(p, m) {
      need(!p.room && !p.waitRoom && !p.comp && !p.ph && !p.rd && !p.ctlOf, '这条连接已经在用了');
      need(mediasoup, why);
      const rd = findByCode(p, m.code);
      const who = clean(m.name, 30) || '有人';
      const now = Date.now();
      need(!casting(rd) && !(rd.castUntil > now), `${rd.castName || '有人'}正在投屏，等对方停了再投`);
      let owner = inMeeting(rd) ? rd.peer : null;
      if (!owner) {
        need(roomOwner(rd), '会议室还没登记到账号下');
        let id = '';
        do { id = 'c' + Array.from({ length: 11 }, () => ROOM_CHARS[crypto.randomInt(ROOM_CHARS.length)]).join(''); } while (rooms.has(id));
        const room = await makeRoom(id, roomOwner(rd), `${rd.name} 投屏`, crypto.randomBytes(9).toString('base64url'), { lock: true });
        room.castOf = rd.id;
        rd.castUntil = now + 20e3; rd.castName = who;
        tx(rd.ws, { ev: 'go', room: id, title: room.title, invite: newInvite(id, rd), cast: true, by: who });
        try { owner = await waitPeer(rd, room, 15e3); } catch (e) { rd.castUntil = 0; rd.castName = ''; closeRoom(room, '投屏没开始'); throw e; }
        // 笔记本拿了共享码却没推上来（客户端没装好、被系统拦了）：过一会儿把房间收掉，大屏回到空闲屏
        setTimeout(() => { if (rooms.get(id) === room && !casting(rd)) closeRoom(room, '投屏没开始'); }, SHARE_TTL + 15e3).unref();
      }
      const room = owner.room;
      need(![...room.peers.values()].some((x) => [...x.producers.values()].some((y) => y.appData.source === 'screen')), '会议里已经有人在共享屏幕，等对方停了再投');
      need(!owner.comp, '会议室正在投屏');
      for (const [k, v] of shareTokens) if (v.until < now || v.peer === owner.id) shareTokens.delete(k);
      const token = crypto.randomBytes(18).toString('base64url');
      shareTokens.set(token, { room: room.id, peer: owner.id, until: now + SHARE_TTL });
      rd.castName = who; rd.castUntil = now + SHARE_TTL;
      note('meet.cast', { dev: rd.id, idle: !!room.castOf });
      pushState(rd);
      return { token, room: room.id, title: rd.name, ttl: SHARE_TTL / 1000 };
    },
    // 会议里的人输大屏上的投屏码：把这场会推给大屏，大屏自己进来
    'room-invite'(p, m) {
      const room = p.room; need(room, '还没进会议');
      const rd = findByCode(p, m.code);
      if (inMeeting(rd)) need(false, rd.peer.room === room ? '会议室已经在这场会里了' : rd.peer.room.castOf ? '会议室正在投屏，先在大屏上停止投屏' : '会议室正在开别的会');
      tx(rd.ws, { ev: 'go', room: room.id, title: room.title, invite: newInvite(room.id, rd), by: p.name });
      note('meet.room-invite', { room: room.id, dev: rd.id });
      return { name: rd.name };
    },
    // 手机控制器：扫大屏上的码进来。这条连接不算参会者，只能看会议室的状态、发指令（由大屏以自己的身份执行）
    'room-ctl'(p, m) {
      need(!p.room && !p.waitRoom && !p.comp && !p.ph && !p.rd && !p.ctlOf, '这条连接已经在用了');
      need(o.allow(p.ip), '尝试次数过多，请稍后再试');
      const id = ctlTokens.get(String(m.token || ''));
      const rd = id && roomDevs.get(id);
      if (!rd) { o.fail(p.ip); throw new Error('控制码不对或者过期了，重新扫大屏上的码'); }
      need(rd.ctls.size < 8, '连着这间会议室的手机太多了');
      p.ctlOf = rd.id;
      rd.ctls.add(p);
      note('meet.room-ctl', { dev: rd.id });
      return { ...roomState(rd), page: rd.report || null };
    },
    'room-cmd'(p, m) {
      const rd = p.ctlOf && roomDevs.get(p.ctlOf); need(rd, '会议室大屏离线了');
      const cmd = String(m.cmd || '');
      need(ROOM_CMDS.has(cmd), '不认识的指令');
      if (cmd === 'stop-cast') { if (casting(rd)) dropComp(rd.peer.comp, '会议室停止了投屏'); return null; }
      tx(rd.ws, { ev: 'ctl', cmd, peer: clean(m.peer, 20), id: clean(m.id, 24), layout: clean(m.layout, 10), on: m.on === true });
      return null;
    },
    // 预约会议时能选的会议室
    'my-rooms'(p, m) {
      const u = o.checkToken(m.token); need(u && !u.disabled, '要先登录账号');
      return { list: R ? R.list(u).map((x) => ({ id: x.id, name: x.name, online: roomDevs.has(x.id) })) : [] };
    },
  };

  // ---------- 连接 ----------
  const wss = new WebSocketServer({ noServer: true, maxPayload: 256 * 1024 });
  wss.on('connection', (ws, req) => {
    const p = { id: crypto.randomBytes(6).toString('hex'), ws, ip: o.ipOf ? o.ipOf(req) : '', name: '', user: '', room: null, waitRoom: null, key: '', hand: false, chatAt: 0, comp: null, transports: new Map(), producers: new Map(), consumers: new Map() };
    ws.alive = true;
    ws.on('pong', () => { ws.alive = true; });
    let n = 0, t0 = Date.now(), chain = Promise.resolve();
    ws.on('message', (buf) => {
      // 每条连接每 10 秒最多 200 条：正常进会议一共也就几十条
      const now = Date.now();
      if (now - t0 > 10000) { t0 = now; n = 0; }
      if (++n > 200) return;
      let m;
      try { m = JSON.parse(buf); } catch { return; }
      if (!m || typeof m !== 'object' || typeof m.type !== 'string') return;
      const h = Object.prototype.hasOwnProperty.call(handlers, m.type) ? handlers[m.type] : null;
      // 一条连接上的请求按到达顺序一个个处理：建通道、发、订阅之间有先后依赖
      chain = chain.then(async () => {
        try {
          if (!h) throw new Error('不认识的请求');
          const data = await h(p, m);
          if (m.rid !== undefined) tx(ws, { rid: m.rid, ok: true, data });
        } catch (e) {
          if (m.rid !== undefined) tx(ws, { rid: m.rid, ok: false, error: String((e && e.message) || e).slice(0, 200) });
        }
      });
    });
    ws.on('close', () => leave(p));
    ws.on('error', () => {});
  });
  // 断了线没走干净的：30 秒探一次，没回应的踢掉
  const beat = setInterval(() => {
    wss.clients.forEach((ws) => { if (!ws.alive) return ws.terminate(); ws.alive = false; try { ws.ping(); } catch {} });
  }, 30000);
  beat.unref();

  return {
    wss,
    /** 给站点声明、控制台用：这台服务器能不能开会议 */
    info: () => ({ enabled: !!mediasoup, why, rooms: rooms.size, peers: [...rooms.values()].reduce((a, r) => a + r.peers.size, 0), maxPeers: cfg.maxPeers, record: !!(mediasoup && rec && rec.available) }),
    /** 控制台设备列表用：这台设备是不是在线的会议大屏、在干什么（meeting / cast / 空） */
    roomStatus: (id) => { const rd = roomDevs.get(id); return rd ? { online: true, busy: casting(rd) || (inMeeting(rd) && rd.peer.room.castOf) ? 'cast' : inMeeting(rd) ? 'meeting' : '' } : null; },
    /** 控制台改了会议室名、设备刚被认领：马上告诉大屏 */
    roomRefresh: (id) => { const rd = roomDevs.get(id); if (rd && syncInfo(rd)) pushState(rd); },
    close: () => { clearInterval(beat); clearInterval(roomTimer); for (const r of [...rooms.values()]) closeRoom(r, '服务器要重启，会议已结束'); for (const x of pool.splice(0)) { try { x.worker.close(); } catch {} } },
  };
}

module.exports = { createMeet, DEFAULTS };
