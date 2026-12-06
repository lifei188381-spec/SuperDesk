// 设备卡片的封面：对方的桌面壁纸。服务器上每台设备存一张原图（可能几 MB），经 wallpaper-get 这个请求整张取回来，
// 所以这里：卡片滚到眼前才取（懒加载）、一次只取一张、取到后缩成封面大小的小图再用，
// 小图存进 IndexedDB（按设备码 + 壁纸版本号 wp），下次打开控制台不用再向服务器要。
import { reactive } from 'vue';
import { st, call } from './sig';

export const walls = reactive(new Map());      // 设备码 → { wp, url }
const state = new Map();                       // 设备码 → { wp, at, busy }：取过 / 正在取 / 取失败的时间
const queue = [];
let running = false;

// ---------- IndexedDB（用不了就只放内存）----------
let dbp = null;
function db() {
  if (dbp) return dbp;
  dbp = new Promise((ok) => {
    try {
      const rq = indexedDB.open('sd-console', 1);
      rq.onupgradeneeded = () => { try { rq.result.createObjectStore('walls'); } catch (e) {} };
      rq.onsuccess = () => ok(rq.result);
      rq.onerror = () => ok(null);
      rq.onblocked = () => ok(null);
    } catch (e) { ok(null); }
  });
  return dbp;
}
const idb = (mode, fn) => db().then((d) => new Promise((ok) => {
  if (!d) return ok(null);
  try {
    const tx = d.transaction('walls', mode), rq = fn(tx.objectStore('walls'));
    rq.onsuccess = () => ok(rq.result == null ? null : rq.result);
    rq.onerror = () => ok(null);
    tx.onabort = () => ok(null);
  } catch (e) { ok(null); }
}));

// 缩成 640×360 的封面（居中裁切）。解不出来就原样用（但太大的不进缓存）
async function shrink(dataUrl) {
  try {
    const img = new Image();
    img.decoding = 'async'; img.src = dataUrl;
    await (img.decode ? img.decode() : new Promise((ok, err) => { img.onload = ok; img.onerror = err; }));
    const W = 640, H = 360, iw = img.naturalWidth, ih = img.naturalHeight;
    if (!iw || !ih) return dataUrl;
    const k = Math.max(W / iw, H / ih), sw = W / k, sh = H / k;
    const c = document.createElement('canvas');
    c.width = W; c.height = H;
    const g = c.getContext('2d');
    g.imageSmoothingQuality = 'high';
    g.drawImage(img, (iw - sw) / 2, (ih - sh) / 2, sw, sh, 0, 0, W, H);
    const out = c.toDataURL('image/jpeg', 0.82);
    return out && out.length > 100 ? out : dataUrl;
  } catch (e) { return dataUrl; }
}

async function fetchOne(id, wp) {
  const hit = await idb('readonly', (s) => s.get(id));
  if (hit && hit.wp === wp && typeof hit.url === 'string' && /^data:image\//.test(hit.url)) return hit.url;
  // 原图可能很大，给足时间
  const r = await call({ type: 'wallpaper-get', device: id }, { timeout: 45000 });
  if (!r || typeof r.data !== 'string' || !/^data:image\/(png|jpeg);base64,/.test(r.data)) return '';
  const url = await shrink(r.data);
  if (url.length < 600 * 1024) idb('readwrite', (s) => s.put({ wp, url, at: Date.now() }, id));
  return url;
}
async function pump() {
  if (running) return;
  running = true;
  while (queue.length) {
    const { id, wp } = queue.shift();
    const s = state.get(id);
    if (!s || s.wp !== wp) continue;
    if (!st.online) { state.delete(id); continue; }       // 断线了：等重连后卡片再来要
    try {
      const url = await fetchOne(id, wp);
      if (url) walls.set(id, { wp, url });
      s.busy = false; s.at = Date.now(); s.ok = !!url;
    } catch (e) { s.busy = false; s.at = Date.now(); s.ok = false; }
  }
  running = false;
}

// 卡片进了视口就来要一次：已经有了 / 正在取 / 刚失败过（1 分钟内）都不重复取
export function wantWall(d) {
  if (!d || !d.wp || !st.online) return;
  const have = walls.get(d.id);
  if (have && have.wp === d.wp) return;
  const s = state.get(d.id);
  if (s && s.wp === d.wp && (s.busy || (!s.ok && Date.now() - s.at < 60000) || s.ok)) return;
  state.set(d.id, { wp: d.wp, busy: true, at: Date.now(), ok: false });
  queue.push({ id: d.id, wp: d.wp });
  pump();
}
export const wallOf = (d) => { const w = d && d.wp ? walls.get(d.id) : null; return w ? w.url : ''; };
