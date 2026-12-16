// 会议录制（server/record.js）：真的音视频。用 FFmpeg 生成测试画面和声音，经本机 RTP 推进 mediasoup 当作“参会者在发的一路”，
// 录制把它们分轨写下来、会后合成 MP4，再用 ffprobe / FFmpeg 检查合成结果：时长、有没有画面和声音、各段放在对的时间上。
// 没装 mediasoup 或 FFmpeg 的机器上跳过（和会议测试一样）。
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn, spawnSync } = require('node:child_process');
const { createRecorder } = require('../record');

let mediasoup = null;
try { mediasoup = require('mediasoup'); } catch {}
const hasFfmpeg = spawnSync('ffmpeg', ['-version']).status === 0 && spawnSync('ffprobe', ['-version']).status === 0;
const skip = !mediasoup ? '没装 mediasoup' : !hasFfmpeg ? '没装 FFmpeg' : false;

const CODECS = [
  { kind: 'audio', mimeType: 'audio/opus', clockRate: 48000, channels: 2 },
  { kind: 'video', mimeType: 'video/VP8', clockRate: 90000 },
  { kind: 'video', mimeType: 'video/H264', clockRate: 90000, parameters: { 'packetization-mode': 1, 'profile-level-id': '42e01f', 'level-asymmetry-allowed': 1 } },
];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let ssrc = 30000000;

/**
 * 往 router 里推一路测试内容：建 PlainTransport（comedia），按 FFmpeg RTP 输出的参数 produce，再起 FFmpeg 往里推。
 * kind：audio（正弦波）/ video（会动的测试图）；secs：推多久；size：画面尺寸
 */
async function feed(router, kind, { secs = 6, size = '1280x720', freq = 440, gop = 30, port0 = 0 } = {}) {
  const t = await router.createPlainTransport({ listenInfo: { protocol: 'udp', ip: '127.0.0.1' }, rtcpMux: false, comedia: true });
  const s = ++ssrc;
  const video = kind === 'video';
  const rtpParameters = video
    ? { codecs: [{ mimeType: 'video/VP8', payloadType: 101, clockRate: 90000, rtcpFeedback: [{ type: 'nack', parameter: 'pli' }, { type: 'ccm', parameter: 'fir' }] }], encodings: [{ ssrc: s }] }
    : { codecs: [{ mimeType: 'audio/opus', payloadType: 100, clockRate: 48000, channels: 2, parameters: { 'sprop-stereo': 1 } }], encodings: [{ ssrc: s }] };
  const producer = await t.produce({ kind, rtpParameters, appData: {} });
  const start = (sz, dur) => {
    const dst = `rtp://127.0.0.1:${t.tuple.localPort}?rtcpport=${t.rtcpTuple ? t.rtcpTuple.localPort : t.tuple.localPort + 1}${port0 ? `&localrtpport=${port0}&localrtcpport=${port0 + 1}` : ''}`;
    const args = video
      ? ['-hide_banner', '-loglevel', 'error', '-re', '-f', 'lavfi', '-i', `testsrc2=size=${sz}:rate=15`, '-t', String(dur), '-c:v', 'libvpx', '-deadline', 'realtime', '-cpu-used', '8', '-b:v', '600k', '-g', String(gop), '-payload_type', '101', '-ssrc', String(s), '-f', 'rtp', dst]
      : ['-hide_banner', '-loglevel', 'error', '-re', '-f', 'lavfi', '-i', `sine=frequency=${freq}:sample_rate=48000`, '-t', String(dur), '-ac', '2', '-c:a', 'libopus', '-b:a', '48k', '-payload_type', '100', '-ssrc', String(s), '-f', 'rtp', dst];
    const p = spawn('ffmpeg', args, { stdio: 'ignore' });
    return new Promise((r) => p.on('exit', r));
  };
  return { producer, transport: t, start, done: start(size, secs) };
}

// 合成结果里某一秒附近：画面平均亮度（黑底约 16）、声音音量（dB，静音是 -91 左右）
function lumaAt(file, sec) {
  const r = spawnSync('ffmpeg', ['-hide_banner', '-ss', String(sec), '-i', file, '-frames:v', '1', '-vf', 'signalstats,metadata=print:key=lavfi.signalstats.YAVG', '-f', 'null', '-'], { encoding: 'utf8' });
  const m = /YAVG=([\d.]+)/.exec(r.stderr);
  return m ? Number(m[1]) : NaN;
}
function volumeAt(file, sec, dur = 0.5) {
  const r = spawnSync('ffmpeg', ['-hide_banner', '-ss', String(sec), '-t', String(dur), '-i', file, '-vn', '-af', 'volumedetect', '-f', 'null', '-'], { encoding: 'utf8' });
  const m = /mean_volume:\s*(-?[\d.]+) dB/.exec(r.stderr);
  return m ? Number(m[1]) : -999;
}
function probe(file) {
  const r = spawnSync('ffprobe', ['-v', 'error', '-show_entries', 'stream=codec_type,codec_name,width,height:format=duration', '-of', 'json', file], { encoding: 'utf8' });
  return JSON.parse(r.stdout);
}

async function setup() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sd-rec-'));
  const worker = await mediasoup.createWorker({ logLevel: 'warn' });
  const router = await worker.createRouter({ mediaCodecs: CODECS });
  const rec = createRecorder({ config: { dir, height: 360, fps: 5, threads: 2 }, secret: 'test', dataDir: dir });
  assert.ok(rec.available, rec.why);
  const room = { id: 'r' + Math.random().toString(36).slice(2, 8), router, title: '测试会议', owner: 'u1' };
  return { dir, worker, router, rec, room, done: async () => { await rec.close(); worker.close(); fs.rmSync(dir, { recursive: true, force: true }); } };
}

test('录制：屏幕和两个人的声音分轨写下来，会后按时间对齐合成一个 MP4', { skip, timeout: 120000 }, async () => {
  const s = await setup();
  try {
    const stopped = [];
    const sess = s.rec.start(s.room, '主持人', (why) => stopped.push(why));
    const t0 = Date.now();
    // 第 0 秒：A 开始说话（440Hz，6 秒）；第 1 秒：开始共享屏幕（4 秒）；第 3 秒：B 开始说话（880Hz，4 秒）；第 8 秒停止录制
    const a = await feed(s.router, 'audio', { secs: 6, freq: 440 });
    s.rec.add(sess, a.producer, { source: 'mic', peer: 'pa', name: '甲' });
    // 摄像头不录
    const cam = await feed(s.router, 'video', { secs: 7, size: '320x180' });
    s.rec.add(sess, cam.producer, { source: 'cam', peer: 'pa', name: '甲' });
    await sleep(1000 - (Date.now() - t0));
    // 测试用的发送端（FFmpeg）不理会要关键帧的请求，关键帧间隔设短一点（真的浏览器收到请求马上发）
    const v = await feed(s.router, 'video', { secs: 4, gop: 10 });
    s.rec.add(sess, v.producer, { source: 'screen', peer: 'pa', name: '甲' });
    await sleep(3000 - (Date.now() - t0));
    const b = await feed(s.router, 'audio', { secs: 4, freq: 880 });
    s.rec.add(sess, b.producer, { source: 'mic', peer: 'pb', name: '乙' });
    await v.done;
    v.producer.close(); // 停止共享：这一段到此结束
    await sleep(8000 - (Date.now() - t0));
    await s.rec.stop(sess, '');
    assert.deepStrictEqual(stopped, ['']);
    await s.rec.idle();

    const [m] = s.rec.list('u1');
    assert.strictEqual(m.status, 'ready', m.error);
    assert.deepStrictEqual(m.speakers.sort(), ['乙', '甲']);
    assert.ok(m.video, '有画面：' + fs.readFileSync(path.join(s.dir, m.id, 'meta.json'), 'utf8') + fs.readdirSync(path.join(s.dir, m.id)).map((f) => f + ':' + fs.statSync(path.join(s.dir, m.id, f)).size).join(','));
    assert.strictEqual(s.rec.list('u2').length, 0, '别的账号看不到');
    const meta = JSON.parse(fs.readFileSync(path.join(s.dir, m.id, 'meta.json'), 'utf8'));
    assert.strictEqual(meta.tracks.length, 3, '两路声音 + 一路屏幕，摄像头没录：' + JSON.stringify(meta.tracks));
    assert.ok(!meta.tracks.some((t) => t.source === 'cam'));
    const scr = meta.tracks.find((t) => t.source === 'screen');
    assert.ok(Math.abs(scr.start - 1000) < 800, '屏幕从第 1 秒左右开始：' + scr.start);
    // 合成成功后分轨的屏幕录像删掉，声音分轨留着（以后做逐字稿用）
    assert.ok(!fs.existsSync(path.join(s.dir, m.id, scr.file)));
    assert.ok(meta.tracks.filter((t) => t.kind === 'audio').every((t) => fs.existsSync(path.join(s.dir, m.id, t.file))));

    const mp4 = path.join(s.dir, m.id, 'recording.mp4');
    const info = probe(mp4);
    const dur = Number(info.format.duration);
    assert.ok(Math.abs(dur - 8) < 1, '时长约 8 秒：' + dur);
    const vs = info.streams.find((x) => x.codec_type === 'video'), as = info.streams.find((x) => x.codec_type === 'audio');
    assert.strictEqual(vs.codec_name, 'h264');
    assert.strictEqual(vs.height, 360);
    assert.strictEqual(as.codec_name, 'aac');
    // 第 3 秒在共享（测试图，亮），第 7 秒没人共享（黑底）
    assert.ok(lumaAt(mp4, 3) > 40, '共享时有画面：' + lumaAt(mp4, 3));
    assert.ok(lumaAt(mp4, 7) < 20, '停了共享是黑底：' + lumaAt(mp4, 7));
    // 声音：第 0.5 秒（只有甲）、第 4 秒（甲乙都在）有声，第 7.5 秒（都停了）静音
    assert.ok(volumeAt(mp4, 0.5) > -40, '开头甲在说话：' + volumeAt(mp4, 0.5));
    assert.ok(volumeAt(mp4, 4) > -40);
    assert.ok(volumeAt(mp4, 7.4) < -60, '最后静音：' + volumeAt(mp4, 7.4));
    cam.producer.close(); a.producer.close(); b.producer.close();
  } finally { await s.done(); }
});

test('录制：开始时向屏幕的发送方要关键帧；一路 FFmpeg 意外退出后换新端口接着录一段', { skip, timeout: 120000 }, async () => {
  const s = await setup();
  try {
    const v = await feed(s.router, 'video', { secs: 9, gop: 15 });
    const pli = [];
    await v.producer.enableTraceEvent(['pli', 'fir']);
    v.producer.on('trace', (t) => pli.push(t.type));
    await sleep(500);
    const sess = s.rec.start(s.room, '主持人');
    s.rec.add(sess, v.producer, { source: 'screen', peer: 'pa', name: '甲' });
    await sleep(2500);
    assert.ok(pli.length >= 2, '向发送方要了关键帧：' + JSON.stringify(pli));
    // 把正在写的那个 FFmpeg 杀掉（模拟它处理不了中途的变化而退出）
    const tr = [...sess.tracks.values()][0];
    tr.run.proc.kill('SIGKILL');
    await sleep(3500);
    assert.ok(tr.run && tr.run.proc.exitCode === null, '重开了一段');
    await s.rec.stop(sess, '');
    await s.rec.idle();
    const [m] = s.rec.list('u1');
    assert.strictEqual(m.status, 'ready', m.error);
    const meta = JSON.parse(fs.readFileSync(path.join(s.dir, m.id, 'meta.json'), 'utf8'));
    assert.strictEqual(meta.tracks.length, 2, '两段：' + JSON.stringify(meta.tracks));
    assert.ok(meta.tracks[1].start >= meta.tracks[0].end, '第二段接在第一段后面');
    const mp4 = path.join(s.dir, m.id, 'recording.mp4');
    assert.ok(lumaAt(mp4, meta.tracks[1].start / 1000 + 1.5) > 40, '第二段有画面');
    v.producer.close();
  } finally { await s.done(); }
});

test('录制：共享中途分辨率变了（640x360 → 1280x720），合成出来的画面尺寸不变、两部分都有画面', { skip, timeout: 120000 }, async () => {
  const s = await setup();
  try {
    // 同一个发送端口、同一个 SSRC，先发小画面再发大画面：对转发端和录制来说是同一路
    const port0 = 46000 + 2 * Math.floor(Math.random() * 500);
    const v = await feed(s.router, 'video', { secs: 3, size: '640x360', port0 });
    const sess = s.rec.start(s.room, '主持人');
    s.rec.add(sess, v.producer, { source: 'screen', peer: 'pa', name: '甲' });
    await v.done;
    await v.start('1280x720', 4);
    await sleep(500);
    await s.rec.stop(sess, '');
    await s.rec.idle();
    const [m] = s.rec.list('u1');
    assert.strictEqual(m.status, 'ready', m.error);
    const mp4 = path.join(s.dir, m.id, 'recording.mp4');
    const vs = probe(mp4).streams.find((x) => x.codec_type === 'video');
    assert.strictEqual(vs.width, 640);
    assert.strictEqual(vs.height, 360);
    assert.ok(lumaAt(mp4, 1.5) > 40, '前半段有画面：' + lumaAt(mp4, 1.5));
    assert.ok(lumaAt(mp4, 5) > 40, '后半段（大画面）有画面：' + lumaAt(mp4, 5));
    v.producer.close();
  } finally { await s.done(); }
});

test('录制：没有录到内容时标成失败；保留天数、分享链接、签名播放地址、删除', { skip, timeout: 60000 }, async () => {
  const s = await setup();
  try {
    const sess = s.rec.start(s.room, '主持人');
    assert.throws(() => s.rec.start(s.room, '主持人'), /已经在录/);
    await sleep(300);
    await s.rec.stop(sess, '');
    await s.rec.idle();
    let [m] = s.rec.list('u1');
    assert.strictEqual(m.status, 'failed');
    assert.match(m.error, /没有录到内容/);
    assert.throws(() => s.rec.share('u1', m.id, true), /还没合成好/);
    assert.throws(() => s.rec.signedPath('u1', m.id), /还没合成好/);
    assert.throws(() => s.rec.setKeep('u2', m.id, 3), /没有这个录像/);
    assert.throws(() => s.rec.setKeep('u1', m.id, 0), /保留天数/);
    m = s.rec.setKeep('u1', m.id, 3);
    assert.ok(Math.abs(m.expiresAt - (Date.now() + 3 * 86400e3)) < 60e3);

    // 造一个合成好的：放一个小 MP4，改记录（模拟合成完成）
    const metaPath = path.join(s.dir, m.id, 'meta.json');
    const meta = JSON.parse(fs.readFileSync(metaPath, 'utf8'));
    spawnSync('ffmpeg', ['-hide_banner', '-loglevel', 'error', '-f', 'lavfi', '-i', 'color=c=blue:s=64x64:d=1', '-c:v', 'libx264', '-y', path.join(s.dir, m.id, 'recording.mp4')]);
    const s2 = createRecorder({ config: { dir: s.dir }, secret: 'test' });
    Object.assign(meta, { status: 'ready', file: 'recording.mp4', size: 100 });
    fs.writeFileSync(metaPath, JSON.stringify(meta));
    const s3 = createRecorder({ config: { dir: s.dir }, secret: 'test' });
    m = s3.share('u1', m.id, true, 2);
    assert.ok(m.share && m.share.token.length >= 30);
    assert.ok(s3.fileByShare(m.share.token));
    assert.strictEqual(s3.fileByShare(m.share.token.slice(0, -1) + (m.share.token.endsWith('A') ? 'B' : 'A')), null);
    const p = s3.signedPath('u1', m.id);
    const q = new URL(p, 'http://x/');
    assert.ok(s3.fileBySig(m.id, q.searchParams.get('e'), q.searchParams.get('s')));
    assert.strictEqual(s3.fileBySig(m.id, q.searchParams.get('e'), 'x' + q.searchParams.get('s').slice(1)), null, '签名不对');
    assert.strictEqual(s3.fileBySig(m.id, String(Date.now() - 1), q.searchParams.get('s')), null, '过期');
    const tok = m.share.token;
    s3.share('u1', m.id, false);
    assert.strictEqual(s3.fileByShare(tok), null, '收回了');
    // 到期自动删
    meta.expiresAt = Date.now() - 1000;
    fs.writeFileSync(metaPath, JSON.stringify(meta));
    const s4 = createRecorder({ config: { dir: s.dir }, secret: 'test' });
    assert.strictEqual(s4.list('u1').length, 0);
    assert.ok(!fs.existsSync(path.join(s.dir, m.id)));
    for (const x of [s2, s3, s4]) await x.close();
  } finally { await s.done(); }
});

test('录制：服务器在录制中途退出，下次启动时把已经写下的分轨合成出来', { skip, timeout: 120000 }, async () => {
  const s = await setup();
  try {
    const a = await feed(s.router, 'audio', { secs: 10 });
    const sess = s.rec.start(s.room, '主持人');
    s.rec.add(sess, a.producer, { source: 'mic', peer: 'pa', name: '甲' });
    await sleep(6000);
    s.rec.abort(); // 进程退出时：FFmpeg 收尾退出，记录留在“录制中”
    await sleep(1500);
    const s2 = createRecorder({ config: { dir: s.dir, height: 360 }, secret: 'test' });
    await sleep(3500);
    await s2.idle();
    const [m] = s2.list('u1');
    assert.strictEqual(m.status, 'ready', m.error);
    assert.match(m.note, /重启/);
    assert.ok(!m.video, '只有声音');
    assert.ok(m.duration >= 3, '录下了几秒：' + m.duration);
    await s2.close();
    a.producer.close();
  } finally { await s.done(); }
});
