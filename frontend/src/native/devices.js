// 设备分组（同账号 / 各分组 / 最近连接 / 管理员可见）与按设备码查找。
// 设备簿记在本机，不登录也照样列出来、能改备注和分组、能连；只是不登录查不到在线状态（unk），也没有账号名下的设备
import { computed } from 'vue';
import { st, selfId, loggedIn, invoke } from './store';
import { toast } from '@/common/theme';

function deviceGroups(t, self, logged) {
  const book = t.book || {};
  const byId = new Map(t.devices.map((d) => [d.id, d]));
  const info = (id) => { const d = byId.get(id), b = book[id] || {}; return { id, name: (d && d.name) || b.name || id, platform: (d && d.platform) || b.platform || '', via: (d && d.via) || '', lan: (d && d.lan) || '', pub: (d && d.pub) || '', parent: (d && d.parent) || '', version: (d && d.version) || '', seen: (d && d.seen) || 0, online: String(id).includes('@') || (d ? d.online !== false : !logged), unk: !logged && !d && !String(id).includes('@'), site: String(id).split('@')[1] || '', mine: !!(d && d.mine), guestOk: !d || d.guestOk !== false, remark: b.remark || '', tag: b.tag || '', last: b.last || 0, pass: (t.passes || []).includes(id), wp: (d && d.wp) || 0, wol: !!(d && d.wol), admin: !!(d && d.admin), reach: (d && d.reach) || null }; };
  const sortFn = (a, b) => b.online - a.online || (a.remark || a.name).localeCompare(b.remark || b.name);
  const mine = t.devices.filter((d) => d.mine).map((d) => info(d.id)).sort((a, b) => (b.id === self) - (a.id === self) || sortFn(a, b));
  const others = Object.keys(book).filter((id) => !(byId.get(id) || {}).mine).map(info);
  const tags = [...new Set(others.filter((d) => d.tag).map((d) => d.tag))].sort((a, b) => a.localeCompare(b));
  const groups = [];
  if (mine.length) groups.push({ title: '同账号的设备', list: mine });
  tags.forEach((tag) => groups.push({ title: tag, list: others.filter((d) => d.tag === tag).sort(sortFn) }));
  const hist = others.filter((d) => !d.tag && d.last).sort((a, b) => b.last - a.last).slice(0, 12);
  if (hist.length) groups.push({ title: '最近连接', list: hist });
  // 经某台设备桥接上线的子内网设备，跟着它的桥接点走：桥接点在哪个分组，它就挂在那个分组里桥接点的下面
  const where = new Map(); groups.forEach((g) => g.list.forEach((d) => where.set(d.id, g)));
  for (const d of t.devices) {
    const pg = d.parent && where.get(d.parent);
    if (!pg || d.id === self) continue;
    const cg = where.get(d.id);
    if (cg === pg) continue;
    if (cg) cg.list = cg.list.filter((x) => x.id !== d.id);
    pg.list.push(info(d.id)); where.set(d.id, pg);
  }
  for (let i = groups.length - 1; i >= 0; i--) if (!groups[i].list.length) groups.splice(i, 1);
  // 管理员能看到其余所有登记过的设备（运维、局域网里统一管的机器）：单独一组，不和“同账号”混在一起
  const shown = new Set(groups.flatMap((g) => g.list.map((d) => d.id)));
  const rest = t.devices.filter((d) => d.admin && !d.mine && !shown.has(d.id)).map((d) => info(d.id)).sort(sortFn);
  const restKeep = [];
  for (const d of rest) { const pg = d.parent && where.get(d.parent); if (pg) { pg.list.push(d); where.set(d.id, pg); } else restKeep.push(d); }
  if (restKeep.length) groups.push({ title: '其他设备（管理员可见）', list: restKeep });
  return { groups, tags };
}

export const grouped = computed(() => (st.t ? deviceGroups({ ...st.t, devices: st.t.devices || [] }, selfId.value, loggedIn.value) : { groups: [], tags: [] }));
export const devIndex = computed(() => new Map(grouped.value.groups.flatMap((g) => g.list.map((d) => [d.id, d]))));
// 当前选中的设备：没选或选的已经不在了，默认第一台不是本机的在线设备
export const cur = computed(() => {
  const idx = devIndex.value;
  if (st.selId && idx.has(st.selId)) return idx.get(st.selId);
  const first = [...idx.values()].find((d) => d.id !== selfId.value && d.online) || [...idx.values()][0];
  return first || null;
});

export function openDlg(dev, tip) { st.dlg = { dev, tags: grouped.value.tags, tip: tip || '' }; }
// 谁的设备都要验证码 / 固定密码：本机没记（这次运行里也没输过）就先弹窗问，核对通过后再做 then
// askPeer：不知道密码时走的路（只有远程控制有）——开远控窗口，由它向对方发“请求连接”，坐在那台设备前的人点接受（规范 3.5）
export function askPass(dev, then, tip, askPeer) { st.passAsk = { dev, then: then || (() => {}), tip: tip || '', askPeer: askPeer || null }; }
const needPassErr = (e) => String(e).includes('需要这台设备的验证码或固定密码');

// 文件传输：对方是 0.12.15 及以上就开独立的双栏文件传输窗口；更老的版本不支持
export const newEnough = (v) => { const p = String(v || '').split('.').map((x) => parseInt(x, 10) || 0); return p[0] > 0 || p[1] > 12 || (p[1] === 12 && p[2] >= 15); };
export async function openRemote(d, mode, view, files) {
  // 没登录：别家站点的设备照连；主服务器上的要它开了免登录入口，否则先去登录
  if (!loggedIn.value && !d.site && !(st.t && st.t.anon)) { st.loginOpen = true; toast('这台服务器要登录后才能连接'); return false; }
  const go = (pass, remember, ask) => invoke('open_remote', { device: d.id, name: d.remark || d.name, mode, view, files, pass: pass || null, remember: !!remember, ask: !!ask });
  if (!d.pass) return new Promise((done) => {
    const end = (p) => p.then(() => done(true), (e) => { toast(e); done(false); });
    askPass(d, (p, r) => end(go(p, r)), '', () => end(go(null, false, true)));
  });
  await go();
  return true;
}
export async function openFiles(d) {
  if (d.site) return toast('别家站点上的设备暂时只支持远程控制');
  if (!newEnough(d.version)) return toast('对方的版本太旧（' + (d.version || '未知') + '），升级到 0.12.15 以上才能传文件');
  const go = () => invoke('open_files', { device: d.id, name: d.remark || d.name });
  if (!d.pass) return askPass(d, () => go().catch(toast));
  try { await go(); } catch (e) { if (needPassErr(e)) askPass(d, () => go().catch(toast), String(e)); else throw e; }
}
