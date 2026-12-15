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
const crypto = require('node:crypto');
const os = require('node:os');
const { WebSocketServer } = require('ws');

const DEFAULTS = {
  enabled: true,
  // 转发端口（UDP + TCP）。服务器在路由器后面时要把这个端口转发进来；同一个内网里的参会者走 port + 1（只在内网用，不用转发）
  port: 8770,
  // 对外公布的地址：留空则用和中继同一套办法找到的公网地址
  announcedIp: '',
  maxPeers: 16, // 一个房间最多几个人
  maxRooms: 50, // 同时最多几个房间
  // 每个人上行的总码率上限（kbps）：摄像头几层 + 共享的屏幕加起来
  maxUpKbps: 6000,
};
// 一个人最多同时发这几路，每种一路
const SOURCES = { mic: 'audio', cam: 'video', screen: 'video', 'screen-audio': 'audio' };
const CODECS = [
  { kind: 'audio', mimeType: 'audio/opus', clockRate: 48000, channels: 2 },
  { kind: 'video', mimeType: 'video/VP8', clockRate: 90000 },
  // 约束基线档 H.264：各家浏览器的硬件编解码都认；原生客户端推屏幕也用它
  { kind: 'video', mimeType: 'video/H264', clockRate: 90000, parameters: { 'packetization-mode': 1, 'profile-level-id': '42e01f', 'level-asymmetry-allowed': 1 } },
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
  let mediasoup = null, why = '';
  if (!cfg.enabled) why = '这台服务器没有开会议（config.json 的 meet.enabled）';
  else {
    try { mediasoup = require('mediasoup'); } catch { why = '这台服务器没有装会议用的转发组件（在服务器目录里 npm install mediasoup）'; }
  }

  const rooms = new Map(); // 房间号 -> room
  let worker = null, webRtcServer = null, starting = null;

  // 转发进程：第一次有人建房间时才起。它死了（极少见）就把所有房间关掉，下次建房间再起
  async function ensureWorker() {
    if (worker) return;
    if (!starting) {
      starting = (async () => {
        const w = await mediasoup.createWorker({ logLevel: 'warn' });
        const pub = cfg.announcedIp || (await o.publicIp().catch(() => null)) || lanIp();
        const lan = lanIp();
        const listenInfos = [
          { protocol: 'udp', ip: '0.0.0.0', announcedAddress: pub, port: cfg.port },
          { protocol: 'tcp', ip: '0.0.0.0', announcedAddress: pub, port: cfg.port },
        ];
        // 和服务器在同一个内网里的参会者：公网地址要靠路由器回流才到得了，另给一个内网地址的候选
        if (lan !== pub) listenInfos.push({ protocol: 'udp', ip: '0.0.0.0', announcedAddress: lan, port: cfg.port + 1 });
        const s = await w.createWebRtcServer({ listenInfos });
        w.on('died', () => {
          console.error('[会议] 转发进程退出了，所有房间已关闭');
          note('meet.worker-died', {});
          worker = null; webRtcServer = null;
          for (const r of [...rooms.values()]) closeRoom(r, '服务器出了问题，会议已结束');
        });
        worker = w; webRtcServer = s;
        console.log(`[会议] 转发已启动：${pub}:${cfg.port}（UDP / TCP）${lan !== pub ? `，内网 ${lan}:${cfg.port + 1}` : ''}`);
      })().finally(() => { starting = null; });
    }
    await starting;
  }

  const tx = (ws, m) => { if (ws.readyState === 1) ws.send(JSON.stringify(m)); };
  const others = (room, me) => [...room.peers.values()].filter((p) => p !== me);
  const cast = (room, m, except) => { for (const p of room.peers.values()) if (p !== except) tx(p.ws, m); };
  const peerInfo = (room, p) => ({
    id: p.id, name: p.name, host: p.id === room.host, acct: !!p.user, hand: !!p.hand,
    producers: [...p.producers.values()].map((x) => ({ id: x.id, kind: x.kind, source: x.appData.source, paused: x.paused })),
  });

  function closeRoom(room, reason) {
    if (!rooms.delete(room.id)) return;
    clearTimeout(room.emptyTimer);
    clearTimeout(room.ageTimer);
    clearInterval(room.gateTimer);
    for (const p of [...room.peers.values(), ...room.waiting.values()]) { tx(p.ws, { ev: 'closed', reason }); p.room = null; p.waitRoom = null; try { p.ws.close(); } catch {} }
    room.peers.clear();
    room.waiting.clear();
    try { room.router.close(); } catch {}
    note('meet.close', { room: room.id, reason });
  }

  // 等候的人有变化：告诉主持人
  const sendWaiting = (room) => { const h = room.peers.get(room.host); if (h) tx(h.ws, { ev: 'waiting', list: [...room.waiting.values()].map((x) => ({ id: x.id, name: x.name })) }); };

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
  function enter(room, p) {
    p.room = room;
    p.waitRoom = null;
    p.key = crypto.randomBytes(12).toString('base64url');
    clearTimeout(room.emptyTimer);
    const quiet = room.settings.muteOnJoin || room.peers.size >= QUIET_JOIN;
    room.peers.set(p.id, p);
    // 发起人进来就是主持人；发起人不在时，最早进来的那位先当着。发起人的账号已经当着了（同一账号开了第二个页面）就不换
    const cur = room.peers.get(room.host);
    const takes = !cur || (p.user === room.owner && cur.user !== room.owner);
    if (takes) room.host = p.id;
    cast(room, { ev: 'joined', peer: peerInfo(room, p) }, p);
    if (takes) { if (room.peers.size > 1) cast(room, { ev: 'host', peer: p.id }, p); sendWaiting(room); }
    note('meet.join', { room: room.id, n: room.peers.size, acct: !!p.user });
    return { me: p.id, key: p.key, name: p.name, title: room.title, host: room.host, speaker: room.speaker, settings: room.settings, quiet, caps: room.router.rtpCapabilities, peers: others(room, p).map((x) => peerInfo(room, x)) };
  }

  /** @param {boolean} [gone] 自己点了离开、被请出去：不留重连凭据 */
  function leave(p, gone) {
    if (p.waitRoom) { const w = p.waitRoom; p.waitRoom = null; if (w.waiting.delete(p.id)) sendWaiting(w); return; }
    const room = p.room;
    if (!room) return;
    p.room = null;
    room.peers.delete(p.id);
    const now = Date.now();
    for (const [k, v] of room.rejoin) if (v.until < now) room.rejoin.delete(k);
    if (!gone && p.key) room.rejoin.set(p.key, { name: p.name, until: now + REJOIN_TTL });
    // 关传输通道，上面的发送、接收跟着关；别人那边订阅它的会各自收到 producerclose
    for (const t of p.transports.values()) { try { t.close(); } catch {} }
    cast(room, { ev: 'left', peer: p.id });
    note('meet.leave', { room: room.id, n: room.peers.size });
    if (room.speaker === p.id) room.speaker = '';
    // 主持人走了：交给最早进来的那位
    if (room.host === p.id && room.peers.size) {
      room.host = room.peers.values().next().value.id;
      cast(room, { ev: 'host', peer: room.host });
      sendWaiting(room);
    }
    // 没有主持人了，等候的人没人放行：都放进来
    if (!room.peers.size && room.waiting.size) for (const w of [...room.waiting.values()]) { room.waiting.delete(w.id); tx(w.ws, { ev: 'admitted', data: enter(room, w) }); }
    if (!room.peers.size) room.emptyTimer = setTimeout(() => closeRoom(room, '人都走了'), EMPTY_GRACE);
  }

  // ---------- 各种请求 ----------
  const need = (cond, msg) => { if (!cond) throw new Error(msg); };
  const handlers = {
    async create(p, m) {
      const u = o.checkToken(m.token);
      need(u && !u.disabled, '要先登录账号才能发起会议');
      need(mediasoup, why);
      need(rooms.size < cfg.maxRooms, '服务器上的会议太多了，稍后再试');
      await ensureWorker();
      const router = await worker.createRouter({ mediaCodecs: CODECS });
      let id = '';
      do { id = Array.from({ length: 10 }, () => ROOM_CHARS[crypto.randomInt(ROOM_CHARS.length)]).join(''); } while (rooms.has(id));
      const room = { id, router, peers: new Map(), host: '', owner: u.id, title: clean(m.title, 60) || `${u.name} 的会议`, pass: clean(m.pass, 40), created: Date.now(), speaker: '', emptyTimer: null, ageTimer: null,
        settings: { lock: false, waiting: false, allowUnmute: true, muteOnJoin: false }, waiting: new Map(), rejoin: new Map(), micCons: new Map(), audible: new Map(), gateTimer: null };
      // 谁在说话：只挑音量最大的一个，变了才通知
      room.levels = await router.createAudioLevelObserver({ maxEntries: LOUDEST, threshold: -55, interval: 300 });
      const speak = (id) => { if (room.speaker !== id) { room.speaker = id; cast(room, { ev: 'speaker', peer: id }); } };
      room.levels.on('volumes', (v) => { const now = Date.now(); for (const x of v) room.audible.set(x.producer.id, now); speak((v[0] && v[0].producer.appData.peer) || ''); regate(room); });
      room.gateTimer = setInterval(() => regate(room), 1000);
      room.gateTimer.unref();
      room.levels.on('silence', () => speak(''));
      // 没人进来的房间一分钟后收掉；开太久的到点结束
      room.emptyTimer = setTimeout(() => closeRoom(room, '没有人进来'), EMPTY_GRACE);
      room.ageTimer = setTimeout(() => closeRoom(room, '会议开得太久了，已自动结束'), ROOM_MAX_AGE);
      rooms.set(id, room);
      note('meet.create', { room: id, by: u.name, pass: !!room.pass });
      return { room: id, title: room.title };
    },

    // 进房间前先看一眼：有没有这个房间、要不要密码（页面据此决定显示什么）
    peek(p, m) {
      need(mediasoup, why);
      const room = rooms.get(clean(m.room, 20).toLowerCase());
      need(room, '没有这个会议，或者已经结束了');
      return { title: room.title, pass: !!room.pass, n: room.peers.size, max: cfg.maxPeers };
    },

    join(p, m) {
      need(!p.room && !p.waitRoom, '已经在会议里了');
      need(mediasoup, why);
      const room = rooms.get(clean(m.room, 20).toLowerCase());
      need(room, '没有这个会议，或者已经结束了');
      const u = o.checkToken(m.token);
      const owner = !!(u && !u.disabled && u.id === room.owner);
      // 断线重连：凭上次进来时拿到的凭据（一次性），不用再过密码、锁定、等候
      const back = typeof m.rejoin === 'string' ? room.rejoin.get(m.rejoin) : null;
      if (back) room.rejoin.delete(m.rejoin);
      const known = owner || !!(back && back.until > Date.now());
      if (!known) {
        // 密码输错按来源地址限速（免得一个个试）
        if (room.pass) {
          need(o.allow(p.ip), '尝试次数过多，请稍后再试');
          if (!safeEq(clean(m.pass, 40), room.pass)) { o.fail(p.ip); throw new Error(m.pass ? '会议密码不对' : '这个会议要密码'); }
        }
        need(!room.settings.lock, '主持人锁定了会议，现在进不去');
      }
      need(room.peers.size < cfg.maxPeers, `会议人满了（最多 ${cfg.maxPeers} 人）`);
      p.name = clean(m.name, 30) || (back && back.name) || (u && u.name) || '参会者';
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
      return enter(room, p);
    },
    // 主持人放行 / 拒绝等候的人（all: true 是全部放行）
    admit(p, m) {
      const room = p.room; need(room && room.host === p.id, '只有主持人能这么做');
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
      const room = p.room; need(room && room.host === p.id, '只有主持人能这么做');
      const w = room.waiting.get(String(m.peer || ''));
      if (w) { room.waiting.delete(w.id); w.waitRoom = null; tx(w.ws, { ev: 'closed', reason: '主持人没有让你进入会议' }); try { w.ws.close(); } catch {} sendWaiting(room); }
      return null;
    },
    // 主持人改会议设置：锁定、等候室、允许成员自己解除静音、入会时静音
    set(p, m) {
      const room = p.room; need(room && room.host === p.id, '只有主持人能这么做');
      for (const k of SETTINGS) if (typeof m[k] === 'boolean') room.settings[k] = m[k];
      cast(room, { ev: 'settings', settings: room.settings });
      // 等候室关了：还在等的都放进来
      if (!room.settings.waiting) { for (const w of [...room.waiting.values()]) { if (room.peers.size >= cfg.maxPeers) break; room.waiting.delete(w.id); tx(w.ws, { ev: 'admitted', data: enter(room, w) }); } sendWaiting(room); }
      return null;
    },
    // 主持人静音某个人（peer）或所有人（all）。只能关不能开：开麦得本人自己来
    async mute(p, m) {
      const room = p.room; need(room && room.host === p.id, '只有主持人能这么做');
      const list = m.all ? others(room, p) : [room.peers.get(String(m.peer || ''))].filter((x) => x && x !== p);
      for (const t of list) {
        for (const pr of t.producers.values()) {
          if (pr.appData.source !== 'mic' || pr.paused) continue;
          await pr.pause();
          tx(t.ws, { ev: 'force-mute' });
          cast(room, { ev: 'pause', peer: t.id, id: pr.id, paused: true }, t);
        }
      }
      regate(room);
      return null;
    },
    // 举手 / 放下。主持人可以替别人放下
    hand(p, m) {
      const room = p.room; need(room, '还没进会议');
      let t = p;
      if (m.peer && m.peer !== p.id) { need(room.host === p.id && m.on === false, '只有主持人能放下别人的手'); t = room.peers.get(String(m.peer)); need(t, '对方已经不在会议里'); }
      t.hand = m.on !== false;
      cast(room, { ev: 'hand', peer: t.id, on: t.hand });
      return null;
    },
    // 会议里的文字消息：只转给当时在场的人，服务器不存
    chat(p, m) {
      const room = p.room; need(room, '还没进会议');
      const text = clean(m.text, 500); need(text, '消息是空的');
      const now = Date.now();
      need(now - (p.chatAt || 0) > 400, '发得太快了');
      p.chatAt = now;
      cast(room, { ev: 'chat', from: p.id, name: p.name, text, t: now });
      return null;
    },

    // 传输通道：每人一条上行（send）、一条下行（recv）
    async transport(p, m) {
      const room = p.room; need(room, '还没进会议');
      const dir = m.dir === 'recv' ? 'recv' : 'send';
      need(![...p.transports.values()].some((t) => t.appData.dir === dir), '这个方向的通道已经有了');
      const t = await room.router.createWebRtcTransport({ webRtcServer, enableUdp: true, enableTcp: true, preferUdp: true, initialAvailableOutgoingBitrate: 1_500_000, appData: { dir } });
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
      need(![...p.producers.values()].some((x) => x.appData.source === source), '这一路已经在发了');
      // 同一时间只让一个人共享屏幕：画面只有一块主区域，后来的人要等前一个停
      if (source === 'screen') need(!others(room, p).some((x) => [...x.producers.values()].some((y) => y.appData.source === 'screen')), '已经有人在共享屏幕，等对方停了再共享');
      if (source === 'mic') need(room.settings.allowUnmute || room.host === p.id, '主持人没有允许自己解除静音，可以先举手');
      const pr = await t.produce({ kind: m.kind, rtpParameters: m.rtpParameters, appData: { source, peer: p.id } });
      p.producers.set(pr.id, pr);
      pr.on('transportclose', () => { p.producers.delete(pr.id); room.audible.delete(pr.id); });
      if (source === 'mic') room.levels.addProducer({ producerId: pr.id }).catch(() => {});
      cast(room, { ev: 'produce', peer: p.id, producer: { id: pr.id, kind: pr.kind, source, paused: pr.paused } }, p);
      return { id: pr.id };
    },
    // 停发一路（关摄像头、停止共享）
    unproduce(p, m) {
      const pr = p.producers.get(m.id);
      if (pr) { p.producers.delete(pr.id); pr.close(); cast(p.room, { ev: 'unproduce', peer: p.id, id: pr.id }, p); }
      return null;
    },
    // 暂停 / 恢复一路（静音麦克风：不断开，恢复得快）
    async pause(p, m) {
      const pr = p.producers.get(m.id); need(pr, '没有这一路');
      if (m.on === false) {
        if (pr.appData.source === 'mic') need(p.room.settings.allowUnmute || p.room.host === p.id, '主持人没有允许自己解除静音，可以先举手');
        await pr.resume();
      } else await pr.pause();
      regate(p.room);
      cast(p.room, { ev: 'pause', peer: p.id, id: pr.id, paused: pr.paused }, p);
      return null;
    },

    // 订阅别人的一路。先暂停着建，页面那边准备好了再 resume（免得开头几帧丢了要等下一个关键帧）
    async consume(p, m) {
      const room = p.room; need(room, '还没进会议');
      const t = [...p.transports.values()].find((x) => x.appData.dir === 'recv'); need(t, '没有下行通道');
      const owner = others(room, p).find((x) => x.producers.has(m.producer)); need(owner, '对方已经停了这一路');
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
    unconsume(p, m) {
      const c = p.consumers.get(m.id);
      if (c) { p.consumers.delete(c.id); c.close(); }
      return null;
    },

    // 主持人：请某人出去、结束会议
    kick(p, m) {
      const room = p.room; need(room && room.host === p.id, '只有主持人能这么做');
      const t = room.peers.get(String(m.peer || '')); need(t && t !== p, '对方已经不在会议里');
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
  };

  // ---------- 连接 ----------
  const wss = new WebSocketServer({ noServer: true, maxPayload: 256 * 1024 });
  wss.on('connection', (ws, req) => {
    const p = { id: crypto.randomBytes(6).toString('hex'), ws, ip: o.ipOf ? o.ipOf(req) : '', name: '', user: '', room: null, waitRoom: null, key: '', hand: false, chatAt: 0, transports: new Map(), producers: new Map(), consumers: new Map() };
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
    info: () => ({ enabled: !!mediasoup, why, rooms: rooms.size, peers: [...rooms.values()].reduce((a, r) => a + r.peers.size, 0), maxPeers: cfg.maxPeers }),
    close: () => { clearInterval(beat); for (const r of [...rooms.values()]) closeRoom(r, '服务器要重启，会议已结束'); try { worker && worker.close(); } catch {} },
  };
}

module.exports = { createMeet, DEFAULTS };
