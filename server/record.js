// 会议录制（docs/protocol.md 10.9，设计见 docs/recording.md）。
//
// ★ 这是“服务器不落盘任何音视频内容”这条原则的**明确例外**，只在下面这些条件都满足时才会发生：
//   - 服务器装了 FFmpeg（可选依赖，和 mediasoup 一样：没装就没有录制，其余照常），config.json 的 meet.record.enabled 没关；
//   - 会议的主持人亲手点了“开始录制”（别人开不了）；会议里所有人、后进来的人进门前都看得到“录制中”；
//   - 录下来的只有共享的屏幕、共享屏幕的声音和每个人的麦克风，**不录摄像头**；
//   - 录像只有发起会议的那个账号看得到；要给别人看得显式生成分享链接；到了保留天数自动删掉。
//
// 做法：分轨录制。服务器给每一路（某人的麦克风、共享的屏幕、屏幕的声音）各开一个只在本机 127.0.0.1 上的 PlainTransport，
// 建一个专门给录制用的订阅（consumer），交给一个 FFmpeg 进程原样写成文件（-c copy，不转码，开会时几乎不占 CPU）。
// 会后再排队、低优先级地把各轨合成一个 MP4（屏幕画面按时间接起来，没人共享的时段是黑底；所有声音按各自的开始时间对齐混在一起）。
//
// 几个要点：
//   - 录制用的订阅不进 room.micCons，所以不受“开麦的人多了只转最响的 3 路”的暂停影响（那是给参会者省下行的，录下来要每个人的声音都在）；
//   - 视频开头要能解码：FFmpeg 端口就绪后才放行订阅，并向发送方要关键帧（放行时 mediasoup 自己会要一次，之后再补几次）；
//   - 换人共享、停了又开是新的一路，自然成为新的一段；同一路里 FFmpeg 万一退出（比如对分辨率变化处理不了），换新端口重开一段，
//     合成时各段按开始时间排好、每段都缩放到同一个画面尺寸，分辨率中途变了也不碍事；
//   - 时间戳用服务器的挂钟（-use_wallclock_as_timestamps），各轨共用一个时钟，合成时直接按开始时间对齐，静音、暂停的空档自然留着。
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const dgram = require('node:dgram');
const { spawn, spawnSync } = require('node:child_process');

const DEFAULTS = {
  enabled: true,
  ffmpeg: 'ffmpeg', // FFmpeg 可执行文件（不在 PATH 里就写完整路径）
  ffprobe: '', // 留空：和 ffmpeg 同一个目录里的 ffprobe，再没有就从 PATH 找；找不到也能用（合成前少一步检查）
  dir: '', // 录像放哪：留空是 <数据目录>/recordings（NAS 上可以指到大的存储卷）
  keepDays: 30, // 录像默认保留几天（发起人可以在“我的录像”里改）
  maxKeepDays: 365,
  maxActive: 4, // 同时最多几场会议在录
  minFreeGB: 2, // 存储剩余空间少于这么多时不让开始录；录的过程中少于一半时自动停
  // 会后合成：画面高度、帧率、x264 的预设和质量、用几个线程（合成是低优先级排队跑的，线程少一点给别的服务留 CPU）
  height: 1080,
  fps: 10,
  preset: 'veryfast',
  crf: 30,
  threads: 2,
  keepVideoTracks: false, // 合成成功后留不留分轨的屏幕录像（大）；每个人的声音分轨一直留着，给以后的逐字稿用
  portMin: 42000, // 给 FFmpeg 收流用的本机 UDP 端口范围（只在 127.0.0.1 上，不用对外开放）
  portMax: 43999,
};
const RECORDED = new Set(['mic', 'screen', 'screen-audio']); // 录哪几路：不录摄像头
const MAX_RESTARTS = 5; // 同一路 FFmpeg 意外退出后最多重开几段
const URL_TTL = 6 * 3600e3; // 播放用的签名地址有效期

const clean = (s, max) => String(s == null ? '' : s).replace(/[\u0000-\u001f\u007f]/g, '').trim().slice(0, max);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** 本机能不能用这个 UDP 端口：bind 一下试试；被别人占着回 false */
function udpFree(port) {
  return new Promise((resolve) => {
    const s = dgram.createSocket('udp4');
    s.once('error', () => { try { s.close(); } catch {} resolve(false); });
    s.bind(port, '127.0.0.1', () => s.close(() => resolve(true)));
  });
}

/** 写给 FFmpeg 的 SDP：一路，收在 127.0.0.1:port（RTCP 在 port + 1） */
function sdpOf(kind, port, codec) {
  const name = codec.mimeType.split('/')[1];
  const lines = [
    'v=0', 'o=- 0 0 IN IP4 127.0.0.1', 's=superdesk-record', 'c=IN IP4 127.0.0.1', 't=0 0',
    `m=${kind} ${port} RTP/AVP ${codec.payloadType}`,
    `a=rtcp:${port + 1}`,
    `a=rtpmap:${codec.payloadType} ${name}/${codec.clockRate}${codec.channels > 1 ? '/' + codec.channels : ''}`,
  ];
  const fmtp = Object.entries(codec.parameters || {}).map(([k, v]) => `${k}=${v}`).join(';');
  if (fmtp) lines.push(`a=fmtp:${codec.payloadType} ${fmtp}`);
  lines.push('a=recvonly');
  return lines.join('\r\n') + '\r\n';
}

/**
 * @param {object} o
 * @param {object} o.config   config.json 的 meet.record（和默认值合并在这里做）
 * @param {string} o.dataDir  数据目录（dir 留空时录像放在它下面的 recordings/）
 * @param {string} o.secret   签播放地址用的密钥
 * @param {(ev: string, d: object) => void} [o.note]
 */
function createRecorder(o) {
  const cfg = { ...DEFAULTS, ...(o.config || {}) };
  const note = o.note || (() => {});
  const root = path.resolve(cfg.dir || path.join(o.dataDir || os.tmpdir(), 'recordings'));
  let why = '', ffprobe = '', amixNormalize = false;
  if (!cfg.enabled) why = '这台服务器没有开会议录制（config.json 的 meet.record.enabled）';
  else {
    const v = spawnSync(cfg.ffmpeg, ['-hide_banner', '-version'], { encoding: 'utf8', timeout: 10000 });
    if (v.status !== 0) why = '这台服务器没有装录制要用的 FFmpeg（装上后重启服务器；不在 PATH 里的话在 config.json 的 meet.record.ffmpeg 写完整路径）';
    else {
      // amix 的 normalize 选项 FFmpeg 4.4 才有；老版本退回到“混完再放大”
      const h = spawnSync(cfg.ffmpeg, ['-hide_banner', '-h', 'filter=amix'], { encoding: 'utf8', timeout: 10000 });
      amixNormalize = /normalize/.test(h.stdout || '');
      const cands = cfg.ffprobe ? [cfg.ffprobe] : path.isAbsolute(cfg.ffmpeg) ? [path.join(path.dirname(cfg.ffmpeg), 'ffprobe' + (process.platform === 'win32' ? '.exe' : '')), 'ffprobe'] : ['ffprobe'];
      ffprobe = cands.find((c) => spawnSync(c, ['-version'], { timeout: 10000 }).status === 0) || '';
    }
  }
  const available = !why;
  if (available) fs.mkdirSync(root, { recursive: true, mode: 0o700 });

  // ---------- 录像的记录：每场一个目录，里面 meta.json + 各轨文件 + 合成好的 recording.mp4 ----------
  const metas = new Map(); // id -> meta
  const dirOf = (id) => path.join(root, id);
  const metaFile = (id) => path.join(dirOf(id), 'meta.json');
  const save = (m) => { try { fs.writeFileSync(metaFile(m.id) + '.tmp', JSON.stringify(m, null, 1), { mode: 0o600 }); fs.renameSync(metaFile(m.id) + '.tmp', metaFile(m.id)); } catch (e) { console.warn('[录制] 写记录失败', m.id, e.message); } };
  const DAY = 86400e3;
  if (available) {
    for (const id of fs.readdirSync(root)) {
      if (!/^[\w-]{6,40}$/.test(id)) continue;
      try { const m = JSON.parse(fs.readFileSync(metaFile(id), 'utf8')); if (m && m.id === id) metas.set(id, m); } catch {}
    }
  }

  const sessions = new Map(); // 正在录的：房间号 -> session
  const queue = []; // 等着合成的录像 id
  let composing = null; // 正在合成的：{ id, proc }
  let closed = false, shutting = false;

  // 服务器上次是录着的时候停掉的（崩了、断电）：已经写下的分轨照样合成；排着队、合成到一半的重新排上
  for (const m of metas.values()) {
    if (m.status === 'recording') {
      let end = m.startedAt;
      for (const t of m.tracks) { try { end = Math.max(end, fs.statSync(path.join(dirOf(m.id), t.file)).mtimeMs); } catch {} if (!t.end) t.end = null; }
      for (const t of m.tracks) if (t.end == null) t.end = end - m.startedAt;
      m.endedAt = end;
      m.note = '服务器在录制过程中重启了，录像截止到重启前';
      m.status = 'queued';
      m.expiresAt = m.endedAt + m.keepDays * DAY;
      save(m);
    }
    if (m.status === 'queued' || m.status === 'composing') { m.status = 'queued'; queue.push(m.id); }
  }

  /** 剩余空间（GB）；查不到返回 Infinity（老 Node 没有 statfs） */
  function freeGB() {
    try { const s = fs.statfsSync(root); return (s.bavail * s.bsize) / 1e9; } catch { return Infinity; }
  }

  // ---------- 端口：从配置的范围里随机挑一对（RTP 偶数、RTCP + 1）都空着的 ----------
  const taken = new Set();
  async function portPair() {
    const lo = cfg.portMin + (cfg.portMin % 2), hi = cfg.portMax - 1;
    for (let i = 0; i < 200; i++) {
      const p = lo + 2 * Math.floor(Math.random() * Math.max(1, (hi - lo) / 2));
      if (taken.has(p)) continue;
      if ((await udpFree(p)) && (await udpFree(p + 1))) { taken.add(p); return p; }
    }
    throw new Error('找不到空着的本机端口给录制用（meet.record.portMin / portMax）');
  }
  // FFmpeg 起来、把端口占上了才算就绪：轮询着 bind 一下，占不上就是它占着了
  async function portBound(port, proc, ms = 8000) {
    const until = Date.now() + ms;
    while (Date.now() < until) {
      if (proc.exitCode !== null) return false;
      if (!(await udpFree(port))) return true;
      await sleep(50);
    }
    return false;
  }

  // ---------- 录一路：PlainTransport + 订阅 + FFmpeg ----------
  // seg：{ file, kind, source, peer, name, start, end, codec, part }
  async function startSeg(sess, tr) {
    const { router } = sess.room;
    const pr = tr.producer;
    const port = await portPair();
    let t = null, c = null, proc = null;
    try {
      t = await router.createPlainTransport({ listenInfo: { protocol: 'udp', ip: '127.0.0.1' }, rtcpMux: false, comedia: false, appData: { rec: true } });
      await t.connect({ ip: '127.0.0.1', port, rtcpPort: port + 1 });
      // 用转发端自己的能力订阅：拿到的就是发送方原来的编码，不用转码
      c = await t.consume({ producerId: pr.id, rtpCapabilities: router.rtpCapabilities, paused: true, appData: { rec: true } });
      const codec = c.rtpParameters.codecs.find((x) => !/\/(rtx|red|ulpfec)$/i.test(x.mimeType));
      const n = sess.meta.tracks.length + 1;
      const file = `${String(n).padStart(3, '0')}-${tr.info.source}.mkv`;
      const sdp = path.join(sess.dir, file.replace(/\.mkv$/, '.sdp'));
      fs.writeFileSync(sdp, sdpOf(pr.kind, port, codec), { mode: 0o600 });
      const args = [
        '-hide_banner', '-loglevel', 'error',
        '-protocol_whitelist', 'file,udp,rtp',
        '-use_wallclock_as_timestamps', '1',
        '-analyzeduration', '3000000', '-probesize', '5000000',
        '-reorder_queue_size', '256',
        '-i', sdp,
        // 每秒收一个簇并落盘：服务器被硬杀时，已经录下的部分也在硬盘上，下次启动能合成
        '-map', '0', '-c', 'copy', '-flush_packets', '1', '-f', 'matroska', '-cluster_time_limit', '1000',
        '-y', path.join(sess.dir, file),
      ];
      proc = spawn(cfg.ffmpeg, args, { stdio: ['pipe', 'ignore', 'pipe'] });
      let err = '';
      proc.stderr.on('data', (b) => { err = (err + b).slice(-2000); });
      proc.on('error', () => {});
      const seg = { file, kind: pr.kind, source: tr.info.source, peer: tr.info.peer, name: tr.info.name, start: null, end: null, codec: codec.mimeType, part: tr.parts };
      const run = { seg, t, c, proc, port, path: path.join(sess.dir, file), stopping: false, err: () => err };
      tr.run = run;
      if (!(await portBound(port, proc))) throw new Error('FFmpeg 没有起来：' + err.trim().slice(-300));
      if (tr.run !== run || tr.done || sess.done) { stopRun(run); return; }
      // 订阅放行（mediasoup 放行视频订阅时会向发送方要一次关键帧），再隔一会儿补几次：前面的包被 FFmpeg 拿去探测格式时可能丢了
      seg.start = Date.now() - sess.meta.startedAt;
      sess.meta.tracks.push(seg);
      save(sess.meta);
      await c.resume();
      if (pr.kind === 'video') {
        run.kf = [300, 1500, 4000, 8000].map((ms) => setTimeout(() => { if (!c.closed) c.requestKeyFrame().catch(() => {}); }, ms));
      }
      c.on('producerclose', () => endTrack(sess, tr));
      c.on('producerpause', () => {});
      proc.on('exit', (code) => {
        taken.delete(port);
        try { fs.unlinkSync(sdp); } catch {}
        if (run.stopping) return;
        // 意外退出：这一段到此为止，换新端口重开一段（分辨率变了、或者别的原因）
        seg.end = Date.now() - sess.meta.startedAt;
        save(sess.meta);
        if (shutting) return; // 进程要退出了：只记下这一段到哪儿为止
        console.warn(`[录制] ${sess.room.id} 的一路 FFmpeg 意外退出（${code}）：${err.trim().slice(-200)}`);
        note('meet.rec-ffmpeg-exit', { room: sess.room.id, source: tr.info.source, code });
        cleanupRun(run);
        if (tr.run === run) tr.run = null;
        if (!tr.done && !sess.done && tr.parts < MAX_RESTARTS) { tr.parts++; setTimeout(() => { if (!tr.done && !sess.done) startSeg(sess, tr).catch((e) => console.warn('[录制] 重开失败', e.message)); }, 500); }
      });
    } catch (e) {
      taken.delete(port);
      if (proc && proc.exitCode === null) { try { proc.kill('SIGKILL'); } catch {} }
      try { c && c.close(); } catch {}
      try { t && t.close(); } catch {}
      if (tr.run && tr.run.port === port) tr.run = null;
      throw e;
    }
  }
  function cleanupRun(run) {
    for (const k of run.kf || []) clearTimeout(k);
    try { run.c.close(); } catch {}
    try { run.t.close(); } catch {}
  }
  const sizeOf = (f) => { try { return fs.statSync(f).size; } catch { return 0; } };
  // 停掉一段：先停订阅（不再有包进来），再让 FFmpeg 体面地收尾（写完文件尾），实在不退再强杀。
  // grace：FFmpeg 还在探测格式、文件还没开始写时（刚开始录就停了），订阅再留最多 3.5 秒让它探测完，不然这一小段就丢了
  function stopRun(run, grace) {
    if (run.stopping) return run.exited;
    run.stopping = true;
    const p = run.proc;
    run.exited = (async () => {
      if (grace && !run.c.closed && p.exitCode === null && !sizeOf(run.path)) {
        const until = Date.now() + 3500;
        while (Date.now() < until && !sizeOf(run.path) && !run.c.closed && p.exitCode === null) await sleep(100);
      }
      cleanupRun(run);
      await new Promise((resolve) => {
        if (p.exitCode !== null || p.signalCode) return resolve();
        p.once('exit', () => resolve());
        try { p.stdin.write('q'); p.stdin.end(); } catch {}
        setTimeout(() => { if (p.exitCode === null) { try { p.kill('SIGINT'); } catch {} } }, 3000);
        setTimeout(() => { if (p.exitCode === null) { try { p.kill('SIGKILL'); } catch {} } }, 10000);
      });
    })();
    return run.exited;
  }
  function endTrack(sess, tr) {
    if (tr.done) return;
    tr.done = true;
    sess.tracks.delete(tr.producer.id);
    if (tr.run) {
      const r = tr.run;
      if (r.seg.start != null && r.seg.end == null) r.seg.end = Date.now() - sess.meta.startedAt;
      save(sess.meta);
      tr.stopped = stopRun(r, true);
    }
  }

  // 空间不够了：正在录的都停掉（告诉会议里的人由 meet.js 的 onStop 做）
  const spaceTimer = setInterval(() => {
    if (!sessions.size) return;
    if (freeGB() < cfg.minFreeGB / 2) for (const s of [...sessions.values()]) stop(s, '服务器存储空间不够了，录制已自动停止');
  }, 60e3);
  spaceTimer.unref();

  /**
   * 开始录一场会议。room：meet.js 的房间（用到 id、router、title、owner）
   * @returns session；之后有新的一路就 add(session, producer, info)
   */
  function start(room, by, onStop) {
    if (!available) throw new Error(why);
    if (sessions.has(room.id)) throw new Error('已经在录了');
    if (sessions.size >= cfg.maxActive) throw new Error('服务器上同时在录的会议太多了，稍后再试');
    if (freeGB() < cfg.minFreeGB) throw new Error('服务器存储空间不够了，录不了');
    const id = new Date().toISOString().slice(0, 10).replace(/-/g, '') + '-' + crypto.randomBytes(6).toString('hex');
    const now = Date.now();
    const meta = {
      id, room: room.id, title: room.title, owner: room.owner, by: clean(by, 30), startedAt: now, endedAt: null,
      status: 'recording', tracks: [], keepDays: Math.max(1, Math.min(cfg.maxKeepDays, cfg.keepDays | 0 || 30)), expiresAt: null, share: null,
      file: '', size: 0, duration: 0, progress: 0, error: '',
    };
    fs.mkdirSync(dirOf(id), { recursive: true, mode: 0o700 });
    save(meta);
    metas.set(id, meta);
    const sess = { room, meta, dir: dirOf(id), tracks: new Map(), done: false, onStop: onStop || (() => {}), since: now };
    sessions.set(room.id, sess);
    note('meet.rec-start', { room: room.id, rec: id });
    return sess;
  }

  /** 会议里新出现的一路（或开始录制时已经在发的）：要录的就开一个分轨 */
  function add(sess, producer, info) {
    if (!sess || sess.done || !RECORDED.has(info.source) || sess.tracks.has(producer.id) || producer.closed) return;
    const tr = { producer, info: { source: info.source, peer: info.peer, name: clean(info.name, 30) }, run: null, done: false, parts: 0 };
    sess.tracks.set(producer.id, tr);
    startSeg(sess, tr).catch((e) => {
      console.warn('[录制] 开一路失败：', e.message);
      note('meet.rec-track-fail', { room: sess.room.id, source: info.source });
      endTrack(sess, tr);
    });
  }

  /** 停止录制：各路收尾，记下结束时间，排队合成 */
  async function stop(sess, reason) {
    if (!sess || sess.done) return;
    sess.done = true;
    sessions.delete(sess.room.id);
    const meta = sess.meta;
    meta.endedAt = Date.now();
    const waits = [];
    for (const tr of [...sess.tracks.values()]) { endTrack(sess, tr); if (tr.stopped) waits.push(tr.stopped); }
    for (const t of meta.tracks) if (t.end == null) t.end = meta.endedAt - meta.startedAt;
    meta.expiresAt = meta.endedAt + meta.keepDays * DAY;
    meta.status = 'queued';
    save(meta);
    try { sess.onStop(reason || ''); } catch {}
    note('meet.rec-stop', { room: sess.room.id, rec: meta.id, min: Math.round((meta.endedAt - meta.startedAt) / 60e3) });
    await Promise.all(waits);
    if (closed || shutting) return; // 服务器要关了：记录留在“排队”，下次启动时接着合成
    queue.push(meta.id);
    pump();
  }

  // ---------- 会后合成（排队，一次一个，低优先级） ----------
  function probe(file) {
    if (!ffprobe) return Promise.resolve({ ok: true });
    return new Promise((resolve) => {
      const p = spawn(ffprobe, ['-v', 'error', '-show_entries', 'stream=codec_type,width,height:format=duration', '-of', 'json', file], { stdio: ['ignore', 'pipe', 'ignore'] });
      let out = '';
      p.stdout.on('data', (b) => { out += b; });
      p.on('error', () => resolve({ ok: false }));
      p.on('exit', (code) => {
        try { const j = JSON.parse(out); resolve({ ok: code === 0 && (j.streams || []).length > 0, duration: Number((j.format || {}).duration) || 0, streams: j.streams }); } catch { resolve({ ok: false }); }
      });
    });
  }
  const even = (n) => Math.max(2, Math.round(n / 2) * 2);

  /** 拼合成用的 FFmpeg 参数：返回 { args, hasVideo } ；没有能用的分轨返回 null */
  async function buildCompose(meta) {
    const dir = dirOf(meta.id);
    const D = Math.max(1, (meta.endedAt - meta.startedAt) / 1000);
    const usable = [];
    for (const t of meta.tracks) {
      const f = path.join(dir, t.file);
      let st; try { st = fs.statSync(f); } catch { continue; }
      if (st.size < 1024 || t.start == null) continue;
      const pr = await probe(f);
      if (!pr.ok) continue;
      usable.push({ ...t, path: f });
    }
    if (!usable.length) return null;
    const H = even(cfg.height), W = even((H * 16) / 9), FPS = Math.max(1, Math.min(30, cfg.fps | 0 || 10));
    const inputs = [], filters = [];
    const vids = usable.filter((t) => t.kind === 'video').sort((a, b) => a.start - b.start);
    const auds = usable.filter((t) => t.kind === 'audio');
    for (const t of usable) inputs.push('-i', t.path);
    const idx = (t) => usable.indexOf(t);
    const sec = (ms) => (Math.max(0, ms) / 1000).toFixed(3);
    let hasVideo = false;
    if (vids.length) {
      // 画面：按时间接起来。没人共享的空档是黑底；每段缩放进同一个尺寸（分辨率中途变了也一样），帧率统一
      hasVideo = true;
      const pieces = [];
      let at = 0, k = 0;
      const black = (dur) => { const l = `g${k++}`; filters.push(`color=c=black:s=${W}x${H}:r=${FPS}:d=${dur.toFixed(3)},setsar=1[${l}]`); pieces.push(l); };
      for (const t of vids) {
        const s = Math.max(at, t.start / 1000);
        const e = Math.min(D, Math.max(s, (t.end == null ? D * 1000 : t.end) / 1000));
        if (e - s < 0.2) continue;
        if (s - at > 0.05) black(s - at);
        const dur = e - s, l = `v${k++}`;
        filters.push(
          `[${idx(t)}:v]setpts=PTS-STARTPTS,scale=${W}:${H}:force_original_aspect_ratio=decrease:eval=frame,pad=${W}:${H}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,fps=${FPS},` +
          `tpad=stop_mode=clone:stop_duration=${dur.toFixed(3)},trim=duration=${dur.toFixed(3)},setpts=PTS-STARTPTS,format=yuv420p[${l}]`,
        );
        pieces.push(l);
        at = e;
      }
      if (D - at > 0.05) black(D - at);
      if (pieces.length === 1) filters.push(`[${pieces[0]}]format=yuv420p[vout]`);
      else filters.push(`${pieces.map((l) => `[${l}]`).join('')}concat=n=${pieces.length}:v=1:a=0,format=yuv420p[vout]`);
    }
    if (auds.length) {
      // 声音：每轨补齐空档（静音、暂停时没包），挪到自己的开始时间，全部混在一起
      const ls = auds.map((t, i) => {
        const l = `a${i}`;
        const delay = Math.round(Math.max(0, t.start));
        filters.push(`[${idx(t)}:a]aresample=48000:async=1:first_pts=0,aformat=sample_rates=48000:channel_layouts=stereo,adelay=${delay}|${delay}[${l}]`);
        return l;
      });
      const mix = ls.length === 1 ? `[${ls[0]}]anull` : `${ls.map((l) => `[${l}]`).join('')}amix=inputs=${ls.length}:duration=longest:dropout_transition=0${amixNormalize ? ':normalize=0' : ''}${amixNormalize ? '' : `,volume=${ls.length}`}`;
      filters.push(`${mix},apad,atrim=duration=${D.toFixed(3)}[aout]`);
    }
    const args = ['-hide_banner', '-loglevel', 'error', '-nostdin', '-y', ...inputs, '-filter_complex', filters.join(';')];
    if (hasVideo) args.push('-map', '[vout]', '-c:v', 'libx264', '-preset', cfg.preset, '-crf', String(cfg.crf), '-tune', 'stillimage', '-pix_fmt', 'yuv420p', '-r', String(FPS), '-g', String(FPS * 10));
    if (auds.length) args.push('-map', '[aout]', '-c:a', 'aac', '-b:a', '96k', '-ac', '2');
    args.push('-t', D.toFixed(3), '-threads', String(Math.max(1, cfg.threads | 0 || 2)), '-movflags', '+faststart', '-progress', 'pipe:1', '-f', 'mp4', path.join(dir, 'recording.mp4.part'));
    return { args, hasVideo, D, usedVideo: vids.map((t) => t.file) };
  }

  async function compose(meta) {
    meta.status = 'composing'; meta.progress = 0; meta.error = ''; save(meta);
    const job = await buildCompose(meta);
    if (!job) { meta.status = 'failed'; meta.error = '这次录制没有录到内容（没有人开麦或共享屏幕，或者分轨文件坏了）'; save(meta); return; }
    const proc = spawn(cfg.ffmpeg, job.args, { stdio: ['ignore', 'pipe', 'pipe'] });
    composing = { id: meta.id, proc };
    try { os.setPriority(proc.pid, 19); } catch {} // 低优先级：不和会议、远控抢 CPU
    let err = '', buf = '';
    proc.stderr.on('data', (b) => { err = (err + b).slice(-3000); });
    proc.stdout.on('data', (b) => {
      buf += b;
      const all = [...buf.matchAll(/out_time_us=(\d+)/g)];
      if (all.length) { const p = Math.min(99, Math.floor((Number(all[all.length - 1][1]) / 1e6 / job.D) * 100)); if (p > meta.progress) meta.progress = p; }
      if (buf.length > 8192) buf = buf.slice(-2048);
    });
    const code = await new Promise((r) => { proc.on('error', () => r(-1)); proc.on('exit', (c) => r(c)); });
    composing = null;
    const dir = dirOf(meta.id);
    if (!metas.has(meta.id)) { try { fs.rmSync(dir, { recursive: true, force: true }); } catch {} return; } // 合成中途被删了
    if (code !== 0) {
      try { fs.unlinkSync(path.join(dir, 'recording.mp4.part')); } catch {}
      if (closed) { meta.status = 'queued'; save(meta); return; }
      meta.status = 'failed'; meta.error = ('合成失败：' + err.trim().split('\n').slice(-3).join(' ')).slice(0, 400);
      save(meta);
      note('meet.rec-compose-fail', { rec: meta.id });
      console.warn('[录制] 合成失败', meta.id, err.trim().slice(-500));
      return;
    }
    fs.renameSync(path.join(dir, 'recording.mp4.part'), path.join(dir, 'recording.mp4'));
    if (!cfg.keepVideoTracks) for (const f of job.usedVideo) { try { fs.unlinkSync(path.join(dir, f)); } catch {} }
    meta.file = 'recording.mp4';
    meta.size = fs.statSync(path.join(dir, 'recording.mp4')).size;
    meta.duration = Math.round(job.D);
    meta.video = job.hasVideo;
    meta.status = 'ready'; meta.progress = 100;
    save(meta);
    note('meet.rec-ready', { rec: meta.id, mb: Math.round(meta.size / 1e6) });
  }
  let pumping = false;
  async function pump() {
    if (pumping || closed) return;
    pumping = true;
    try {
      while (queue.length && !closed) {
        const id = queue.shift();
        const m = metas.get(id);
        if (!m || m.status !== 'queued') continue;
        try { await compose(m); } catch (e) { m.status = 'failed'; m.error = String(e.message || e).slice(0, 300); save(m); }
      }
    } finally { pumping = false; }
  }
  if (available) setTimeout(pump, 3000).unref();

  // ---------- 到期删除 ----------
  function sweep() {
    const now = Date.now();
    for (const m of [...metas.values()]) {
      if (m.status !== 'recording' && m.expiresAt && m.expiresAt < now && !(composing && composing.id === m.id)) {
        metas.delete(m.id);
        try { fs.rmSync(dirOf(m.id), { recursive: true, force: true }); } catch {}
        note('meet.rec-expire', { rec: m.id });
      }
    }
  }
  const sweepTimer = setInterval(sweep, 3600e3);
  sweepTimer.unref();
  if (available) sweep();

  // ---------- 给“我的录像”和分享链接用 ----------
  const sizeOfDir = (id) => { let n = 0; try { for (const f of fs.readdirSync(dirOf(id))) n += fs.statSync(path.join(dirOf(id), f)).size; } catch {} return n; };
  const info = (m) => ({
    id: m.id, title: m.title, room: m.room, startedAt: m.startedAt, endedAt: m.endedAt, status: m.status, progress: m.progress || 0,
    duration: m.duration || (m.endedAt ? Math.round((m.endedAt - m.startedAt) / 1000) : Math.round((Date.now() - m.startedAt) / 1000)),
    size: m.status === 'ready' ? m.size : sizeOfDir(m.id), video: m.video !== false, keepDays: m.keepDays, expiresAt: m.expiresAt,
    speakers: [...new Set(m.tracks.filter((t) => t.source === 'mic').map((t) => t.name))], error: m.error || '', note: m.note || '',
    share: m.share && (!m.share.until || m.share.until > Date.now()) ? { token: m.share.token, until: m.share.until || m.expiresAt } : null,
  });
  const mine = (owner, id) => { const m = metas.get(String(id || '')); if (!m || !owner || m.owner !== owner) throw new Error('没有这个录像'); return m; };
  const sig = (id, exp) => crypto.createHmac('sha256', String(o.secret || '')).update(`rec.${id}.${exp}`).digest('base64url');
  return {
    available, why, root, cfg,
    start, add, stop,
    /** 这个房间正在录：session 或 null */
    of: (roomId) => sessions.get(roomId) || null,
    list: (owner) => [...metas.values()].filter((m) => m.owner === owner).sort((a, b) => b.startedAt - a.startedAt).map(info),
    get: (owner, id) => info(mine(owner, id)),
    setKeep(owner, id, days) {
      const m = mine(owner, id);
      const d = Number(days) | 0;
      if (d < 1 || d > cfg.maxKeepDays) throw new Error(`保留天数要在 1 到 ${cfg.maxKeepDays} 之间`);
      m.keepDays = d;
      if (m.endedAt) m.expiresAt = m.endedAt + d * DAY;
      save(m);
      return info(m);
    },
    del(owner, id) {
      const m = mine(owner, id);
      if (m.status === 'recording') throw new Error('还在录，先在会议里停止录制');
      metas.delete(m.id);
      if (composing && composing.id === m.id) { try { composing.proc.kill('SIGKILL'); } catch {} }
      else { try { fs.rmSync(dirOf(m.id), { recursive: true, force: true }); } catch {} }
      note('meet.rec-del', { rec: m.id });
    },
    retry(owner, id) {
      const m = mine(owner, id);
      if (m.status !== 'failed') throw new Error('只有合成失败的录像能重试');
      m.status = 'queued'; save(m); queue.push(m.id); pump();
      return info(m);
    },
    /** 分享链接：on 为 true 生成（或换一个新的），days 天后失效（不填就到录像删掉为止）；false 收回 */
    share(owner, id, on, days) {
      const m = mine(owner, id);
      if (!on) { m.share = null; save(m); return info(m); }
      if (m.status !== 'ready') throw new Error('录像还没合成好，好了再分享');
      const d = Number(days) | 0;
      m.share = { token: crypto.randomBytes(24).toString('base64url'), until: d > 0 ? Date.now() + Math.min(d, cfg.maxKeepDays) * DAY : 0 };
      save(m);
      note('meet.rec-share', { rec: m.id, days: d });
      return info(m);
    },
    /** 自己看：签一个 6 小时内有效的播放地址（<video> 带不了登录令牌） */
    signedPath(owner, id) {
      const m = mine(owner, id);
      if (m.status !== 'ready') throw new Error('录像还没合成好');
      const exp = Date.now() + URL_TTL;
      return `rec/file/${m.id}?e=${exp}&s=${sig(m.id, exp)}`;
    },
    /** HTTP 用：校验签名，返回文件路径和标题；不对返回 null */
    fileBySig(id, exp, s) {
      const m = metas.get(String(id));
      if (!m || m.status !== 'ready' || !(Number(exp) > Date.now())) return null;
      const want = sig(m.id, String(exp));
      if (typeof s !== 'string' || s.length !== want.length || !crypto.timingSafeEqual(Buffer.from(s), Buffer.from(want))) return null;
      return { path: path.join(dirOf(m.id), m.file), title: m.title, startedAt: m.startedAt };
    },
    fileByShare(token) {
      if (typeof token !== 'string' || token.length < 20) return null;
      const now = Date.now();
      const m = [...metas.values()].find((x) => x.share && x.status === 'ready' && x.share.token.length === token.length && crypto.timingSafeEqual(Buffer.from(x.share.token), Buffer.from(token)));
      if (!m || (m.share.until && m.share.until < now) || (m.expiresAt && m.expiresAt < now)) return null;
      return { path: path.join(dirOf(m.id), m.file), title: m.title, startedAt: m.startedAt, duration: m.duration };
    },
    _sessions: sessions, // 测试用
    /** 测试用：等合成队列空了 */
    idle: async (ms = 60000) => { const until = Date.now() + ms; while ((queue.length || pumping) && Date.now() < until) await sleep(100); },
    sweep,
    /** 进程马上要退出（同步）：叫各路 FFmpeg 收尾退出，免得留下没人管的进程；记录留在“录制中”，下次启动时按已写下的合成 */
    abort() {
      shutting = true;
      for (const s of sessions.values()) for (const tr of s.tracks.values()) if (tr.run) {
        try { tr.run.proc.stdin.write('q'); } catch {}
        try { tr.run.proc.kill('SIGINT'); } catch {}
      }
      if (composing) { try { composing.proc.kill('SIGKILL'); } catch {} }
    },
    close: async () => {
      clearInterval(spaceTimer); clearInterval(sweepTimer);
      shutting = true;
      await Promise.all([...sessions.values()].map((s) => stop(s, '服务器要重启，录制已停止')));
      closed = true;
      if (composing) { try { composing.proc.kill('SIGKILL'); } catch {} }
    },
  };
}

module.exports = { createRecorder, DEFAULTS, sdpOf };
