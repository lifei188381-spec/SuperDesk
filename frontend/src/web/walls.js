// 设备卡片的封面：对方的桌面壁纸。不经服务器：远控那台设备时，它在会话里直接把壁纸发过来（给不给由它自己的设置定，
// 默认只给同账号的），远控页收齐后缩成小图存进这个浏览器的 IndexedDB（web/app.js 的 wallKeep，同一个库）。
// 这里只管读：卡片滚到眼前时读一次，之后每半分钟再看一眼（刚远控完回来能换上新的）。没连过的设备没有图，卡片显示系统底色。
import { reactive } from 'vue';

export const walls = reactive(new Map());      // 设备码 → { at, url }
const seen = new Map();                        // 设备码 → 上次读库的时间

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
const read = (id) => db().then((d) => new Promise((ok) => {
  if (!d) return ok(null);
  try {
    const tx = d.transaction('walls', 'readonly'), rq = tx.objectStore('walls').get(id);
    rq.onsuccess = () => ok(rq.result == null ? null : rq.result);
    rq.onerror = () => ok(null);
    tx.onabort = () => ok(null);
  } catch (e) { ok(null); }
}));

export function wantWall(d) {
  if (!d || !d.id) return;
  const id = d.id, now = Date.now();
  if (now - (seen.get(id) || 0) < 30000) return;
  seen.set(id, now);
  read(id).then((hit) => {
    // 没有 at 的是旧版从服务器取来的缓存（那时壁纸还经服务器），不再用
    if (!hit || !hit.at || typeof hit.url !== 'string' || !/^data:image\//.test(hit.url)) return;
    const have = walls.get(id);
    if (!have || have.at !== (hit.at || 0)) walls.set(id, { at: hit.at || 0, url: hit.url });
  });
}
export const wallOf = (d) => { const w = d ? walls.get(d.id) : null; return w ? w.url : ''; };
