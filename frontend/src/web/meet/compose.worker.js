// 共享屏幕时的图层合成（主讲人这一头）：把屏幕、自己的摄像头、图片画成一张图，当作“屏幕”那一路发出去。
// 别人收到的就是合好的画面，服务器照常只转发。
//
// 放在独立线程里、由视频帧驱动（不靠页面的定时器和绘制回调）：共享时会议页多半在后台，页面里的绘制会被浏览器降频。
// 没有图层时原样转交屏幕帧，不过画布、不费 CPU。
//
// 消息：init { screen, out }（屏幕帧的可读流、输出的可写流）、scene { layers }、img { id, bitmap }、cam { readable | null }
let writer = null, canvas = null, ctx = null;
let layers = [];
const imgs = new Map(); // 图片编号 -> ImageBitmap
let screen = null; // 最近一帧屏幕（屏幕不动时浏览器不出新帧，要留着重画）
let cam = null, camGen = 0; // 最近一帧摄像头
let lastOut = 0, lastTs = 0;

const now = () => performance.now();
// 时间戳自己编：两种驱动（屏幕帧、摄像头帧）混着出，保证只增不减
function stamp() { const t = Math.round(now() * 1000); lastTs = t > lastTs ? t : lastTs + 1; return lastTs; }
const wantCam = () => layers.some((l) => l.kind === 'cam');

function put(frame) {
  // 下游来不及就丢这一帧，不排队
  if (!writer || writer.desiredSize <= 0) { frame.close(); return; }
  lastOut = now();
  writer.write(frame).catch(() => {});
}

function draw() {
  if (!screen || !writer) return;
  const w = screen.displayWidth, h = screen.displayHeight;
  if (!layers.length) { put(new VideoFrame(screen, { timestamp: stamp() })); return; }
  if (!canvas || canvas.width !== w || canvas.height !== h) {
    canvas = new OffscreenCanvas(w, h);
    ctx = canvas.getContext('2d', { alpha: false, desynchronized: true });
  }
  ctx.drawImage(screen, 0, 0, w, h);
  for (const l of layers) {
    const lw = l.w * w, x = l.x * w, y = l.y * h;
    if (l.kind === 'img') {
      const b = imgs.get(l.img);
      if (b) ctx.drawImage(b, x, y, lw, lw * b.height / b.width);
      continue;
    }
    if (!cam) continue;
    // 摄像头：裁成 16:9（圆形时裁成正方形）铺满，带圆角和一点阴影
    const lh = l.round ? lw : lw * 9 / 16;
    const cw = cam.displayWidth, ch = cam.displayHeight;
    const k = Math.max(lw / cw, lh / ch), sw = lw / k, sh = lh / k;
    ctx.save();
    ctx.shadowColor = 'rgba(0,0,0,.45)'; ctx.shadowBlur = Math.max(4, lw * 0.03); ctx.shadowOffsetY = 2;
    ctx.beginPath();
    if (l.round) ctx.arc(x + lw / 2, y + lh / 2, lw / 2, 0, Math.PI * 2);
    else ctx.roundRect(x, y, lw, lh, Math.max(4, lw * 0.035));
    ctx.fillStyle = '#000';
    ctx.fill();
    ctx.shadowColor = 'transparent';
    ctx.clip();
    ctx.drawImage(cam, (cw - sw) / 2, (ch - sh) / 2, sw, sh, x, y, lw, lh);
    ctx.restore();
  }
  put(new VideoFrame(canvas, { timestamp: stamp() }));
}

async function pumpScreen(readable) {
  const r = readable.getReader();
  for (;;) {
    const { value, done } = await r.read();
    if (done) break;
    if (screen) screen.close();
    screen = value;
    draw();
  }
}
async function pumpCam(readable, gen) {
  const r = readable.getReader();
  try {
    for (;;) {
      const { value, done } = await r.read();
      if (done) break;
      if (gen !== camGen) { value.close(); break; }
      if (cam) cam.close();
      cam = value;
      // 屏幕不动的时候靠摄像头帧带着出画面；每秒最多 20 帧
      if (wantCam() && now() - lastOut >= 48) draw();
    }
  } catch (e) {}
  try { r.cancel(); } catch (e) {}
}

self.onmessage = (e) => {
  const m = e.data;
  if (m.type === 'init') { writer = m.out.getWriter(); pumpScreen(m.screen).catch(() => {}); }
  else if (m.type === 'scene') { layers = m.layers || []; for (const k of [...imgs.keys()]) if (!layers.some((l) => l.img === k)) { imgs.get(k).close(); imgs.delete(k); } draw(); }
  else if (m.type === 'img') { imgs.set(m.id, m.bitmap); draw(); }
  else if (m.type === 'cam') {
    camGen++;
    if (cam) { cam.close(); cam = null; }
    if (m.readable) pumpCam(m.readable, camGen);
    draw();
  }
};
