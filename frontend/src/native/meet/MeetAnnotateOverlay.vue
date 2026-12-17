<script setup>
// Phase 3 全屏透明桌面批注层（防截屏隔离；平时鼠标穿透只看全员笔迹，开启画笔后可直接在桌面圈画）
import { ref, computed, onMounted, onBeforeUnmount } from 'vue';

const invoke = (cmd, args) => window.__TAURI__?.core?.invoke(cmd, args);
const listen = (ev, fn) => window.__TAURI__?.event?.listen(ev, fn);

const cv = ref(null);
const drawMode = ref(false);
const theme = ref('system');
const sysDark = ref(window.matchMedia?.('(prefers-color-scheme: dark)').matches ?? true);
const isDark = computed(() => theme.value === 'dark' || ((theme.value === 'system' || theme.value === 'auto') && sysDark.value));
const tool = ref('pen');
const color = ref('#f0525a');
const colors = ['#f0525a', '#f5c46a', '#3b82f6', '#22c55e', '#ffffff', '#14171c'];
const items = ref([]);
const lasers = ref([]);
let cur = null;

function drawItem(ctx, it, W, H) {
  if (!it?.pts?.length) return;
  ctx.save();
  ctx.strokeStyle = it.color || '#f0525a';
  ctx.lineWidth = (it.w || 3) * (it.tool === 'hl' ? 4 : 1);
  ctx.lineCap = 'round';
  ctx.lineJoin = 'round';
  ctx.globalAlpha = it.tool === 'hl' ? 0.36 : 1;
  const pts = it.pts;
  const x0 = pts[0][0] * W, y0 = pts[0][1] * H;
  const x1 = pts[pts.length - 1][0] * W, y1 = pts[pts.length - 1][1] * H;
  ctx.beginPath();
  if (it.tool === 'line') {
    ctx.moveTo(x0, y0); ctx.lineTo(x1, y1);
  } else if (it.tool === 'rect') {
    ctx.strokeRect(x0, y0, x1 - x0, y1 - y0);
  } else if (it.tool === 'arrow') {
    ctx.moveTo(x0, y0); ctx.lineTo(x1, y1);
    const a = Math.atan2(y1 - y0, x1 - x0), len = 16;
    ctx.moveTo(x1, y1); ctx.lineTo(x1 - len * Math.cos(a - 0.45), y1 - len * Math.sin(a - 0.45));
    ctx.moveTo(x1, y1); ctx.lineTo(x1 - len * Math.cos(a + 0.45), y1 - len * Math.sin(a + 0.45));
  } else {
    ctx.moveTo(x0, y0);
    for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i][0] * W, pts[i][1] * H);
  }
  ctx.stroke();
  ctx.restore();
}

function redraw() {
  const el = cv.value;
  if (!el) return;
  const dpr = window.devicePixelRatio || 1;
  const W = window.innerWidth, H = window.innerHeight;
  if (el.width !== Math.round(W * dpr) || el.height !== Math.round(H * dpr)) {
    el.width = Math.round(W * dpr);
    el.height = Math.round(H * dpr);
  }
  const ctx = el.getContext('2d');
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, W, H);
  for (const it of items.value) drawItem(ctx, it, W, H);
  if (cur) drawItem(ctx, cur, W, H);
  const now = Date.now();
  for (const l of lasers.value) {
    if (now - (l.t || 0) > 2500) continue;
    ctx.save();
    ctx.fillStyle = 'rgba(239, 68, 68, 0.9)';
    ctx.beginPath();
    ctx.arc(l.x * W, l.y * H, 7, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }
}

function norm(e) {
  return [Math.max(0, Math.min(1, e.clientX / window.innerWidth)), Math.max(0, Math.min(1, e.clientY / window.innerHeight))];
}

function onDown(e) {
  if (!drawMode.value || e.button !== 0 || e.target.closest('.dock')) return;
  const p = norm(e);
  if (tool.value === 'laser') {
    invoke('meet_float_action', { action: { type: 'wbLaser', x: p[0], y: p[1] } });
    return;
  }
  cur = { tool: tool.value, color: color.value, w: 3, pts: [p] };
  redraw();
}
function onMove(e) {
  if (!drawMode.value) return;
  if (tool.value === 'laser' && (e.buttons & 1)) {
    const p = norm(e);
    invoke('meet_float_action', { action: { type: 'wbLaser', x: p[0], y: p[1] } });
    return;
  }
  if (!cur) return;
  const p = norm(e);
  if (cur.tool === 'line' || cur.tool === 'rect' || cur.tool === 'arrow') cur.pts = [cur.pts[0], p];
  else cur.pts.push(p);
  redraw();
}
function onUp() {
  if (!cur) return;
  const done = cur;
  cur = null;
  if (done.pts.length >= 2) {
    invoke('meet_float_action', { action: { type: 'wbAdd', stroke: done } });
  }
  redraw();
}

function act(type, extra = {}) {
  invoke('meet_float_action', { action: { type, ...extra } });
}

let unState = null;
let unMode = null;
let raf = 0;
let mq = null;
const onMq = (e) => { sysDark.value = e.matches; };
onMounted(async () => {
  mq = window.matchMedia?.('(prefers-color-scheme: dark)');
  mq?.addEventListener?.('change', onMq);
  window.addEventListener('resize', redraw);
  try {
    const s = await invoke('meet_float_get_state');
    if (s?.theme) theme.value = s.theme;
    if (s?.wbItems) items.value = s.wbItems;
    if (typeof s?.annotateDraw === 'boolean') drawMode.value = s.annotateDraw;
  } catch {}
  unState = await listen('meet-float-state', (ev) => {
    const s = ev.payload || {};
    if (s.theme) theme.value = s.theme;
    if (Array.isArray(s.wbItems)) items.value = s.wbItems;
    if (Array.isArray(s.lasers)) lasers.value = s.lasers;
    if (typeof s.annotateDraw === 'boolean') drawMode.value = s.annotateDraw;
    redraw();
  });
  unMode = await listen('meet-annotate-draw', (ev) => { drawMode.value = !!ev.payload; });
  redraw();
});
onBeforeUnmount(() => {
  mq?.removeEventListener?.('change', onMq);
  window.removeEventListener('resize', redraw);
  cancelAnimationFrame(raf);
  if (typeof unState === 'function') unState();
  if (typeof unMode === 'function') unMode();
});
</script>

<template>
  <div class="ann" :class="{ draw: drawMode }" @pointerdown="onDown" @pointermove="onMove" @pointerup="onUp">
    <canvas ref="cv" class="cv"></canvas>
    <div v-if="drawMode" class="dock" :class="{ light: !isDark }" @pointerdown.stop>
      <button v-for="[k, l] in [['pen','画笔'],['hl','荧光'],['arrow','箭头'],['rect','方框'],['laser','激光']]" :key="k" class="db" :class="{ on: tool === k }" @click="tool = k">{{ l }}</button>
      <span class="sp"></span>
      <button v-for="c in colors" :key="c" class="clr" :class="{ on: color === c }" :style="{ background: c }" @click="color = c"></button>
      <span class="sp"></span>
      <button class="db" @click="act('wbUndo')">撤销</button>
      <button class="db" @click="act('wbClear')">清空</button>
      <button class="db pri" @click="act('toggleAnnotateDraw')">切回桌面操作</button>
    </div>
  </div>
</template>

<style scoped>
.ann { position: fixed; inset: 0; pointer-events: none; }
.ann.draw { pointer-events: auto; cursor: crosshair; }
.cv { width: 100%; height: 100%; display: block; }
.dock {
  position: fixed;
  left: 50%;
  bottom: 24px;
  transform: translateX(-50%);
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 6px 10px;
  border-radius: 999px;
  background: rgba(24, 27, 34, 0.95);
  border: 1px solid rgba(255, 255, 255, 0.16);
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.36);
  color: #eef1f7;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", sans-serif;
  font-size: 12px;
}
.dock.light {
  background: rgba(255, 255, 255, 0.97);
  border-color: rgba(15, 23, 42, 0.14);
  box-shadow: 0 8px 24px rgba(15, 23, 42, 0.16);
  color: #141820;
}
.dock.light .db:hover { background: rgba(15, 23, 42, 0.08); }
.dock.light .db.on { background: rgba(37, 99, 235, 0.14); color: #2563eb; }
.dock.light .sp { background: rgba(15, 23, 42, 0.14); }
.dock.light .clr.on { border-color: #141820; }
.db { border: 0; background: transparent; color: inherit; padding: 4px 8px; border-radius: 999px; cursor: pointer; font-size: 12px; }
.db:hover { background: rgba(255, 255, 255, 0.12); }
.db.on { background: rgba(59, 130, 246, 0.28); color: #93c5fd; }
.db.pri { background: #3b82f6; color: #fff; }
.sp { width: 1px; height: 16px; background: rgba(255, 255, 255, 0.16); margin: 0 2px; }
.clr { width: 16px; height: 16px; border-radius: 50%; border: 2px solid transparent; cursor: pointer; }
.clr.on { border-color: #fff; transform: scale(1.15); }
</style>
