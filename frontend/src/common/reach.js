// 设备列表上的“直连 / 中继”（规范 5.4，protocol.md 5.3）。网页控制台和客户端界面共用；远控舞台首页 web/app.js 里有同样的一份（reachTag）。
// 依据三样：设备自报的网络可达性（设备列表条目的 reach）、本机这一端的网络（下面的 probeSelf）、
// 本机最近一次连这台设备实际走的通路（远控舞台记在 localStorage sd_path）。只是提示：真正连的时候照样先试直连。
import { ref } from 'vue';
import { lsGet, lsSet } from './fmt';

export const RELAY_TIP = '远控将会走服务器中继，会受中继服务器带宽限制速率';
const PATH_TTL = 7 * 86400e3, SELF_TTL = 30 * 60e3;
// 测本机网络用的 STUN：服务器下发的不在这里（控制台拿不到），用两台公共的凑够“两个不同目的地”
const PUBLIC_STUN = ['stun.chat.bilibili.com:3478', 'stun.hitv.com:3478', 'stun.l.google.com:19302'];

/** 本机这一端：'hard'（对称型 NAT，打洞多半不成）/ 'ok' / null（没测出来）。一个页面只测一次，结果记 30 分钟 */
export const selfNat = ref(null);
let probing = null;
export function probeSelf(stun = []) {
  if (probing) return probing;
  const c = lsGet('sd_selfnat', null);
  if (c && Date.now() - c.at < SELF_TTL) { selfNat.value = c.v; return (probing = Promise.resolve(c.v)); }
  probing = natProbe([...new Set([...stun, ...PUBLIC_STUN])]).then((v) => {
    selfNat.value = v;
    if (v) lsSet('sd_selfnat', { v, at: Date.now() });
    return v;
  }, () => null);
  return probing;
}

/** 浏览器里测 NAT：建一个空连接、向几台 STUN 问公网映射，同一个本地端口出来的映射端口不一样就是对称型 */
export async function natProbe(stun) {
  if (typeof RTCPeerConnection !== 'function') return null;
  let pc;
  try {
    pc = new RTCPeerConnection({ iceServers: stun.map((u) => ({ urls: 'stun:' + u })) });
    const lines = [];
    pc.onicecandidate = (e) => { if (e.candidate && e.candidate.candidate) lines.push(e.candidate.candidate); };
    pc.createDataChannel('probe');
    await pc.setLocalDescription(await pc.createOffer());
    await new Promise((r) => {
      const t = setTimeout(r, 5000);
      pc.onicegatheringstatechange = () => { if (pc.iceGatheringState === 'complete') { clearTimeout(t); r(); } };
    });
    return natVerdict(lines);
  } catch (e) {
    return null;
  } finally {
    try { pc && pc.close(); } catch (e) {}
  }
}

/** 按候选地址判断（拆出来方便测）。candidate:基础 组件 协议 优先级 地址 端口 typ 类型 [raddr x rport y] */
export function natVerdict(lines) {
  const cs = lines.map((l) => {
    const p = String(l).replace(/^a=/, '').split(/\s+/), i = p.indexOf('rport');
    return { proto: (p[2] || '').toLowerCase(), addr: p[4] || '', port: p[5] || '', type: p[7] || '', rport: i > 0 ? p[i + 1] : '' };
  }).filter((c) => c.proto === 'udp');
  const srflx = cs.filter((c) => c.type === 'srflx' && /^\d+\.\d+\.\d+\.\d+$/.test(c.addr));
  if (!srflx.length) return null;
  // 按本地端口分组：浏览器藏了本地端口（rport 0）时，只有一个本地套接字才分得清
  const hosts = cs.filter((c) => c.type === 'host').length;
  const groups = new Map();
  for (const c of srflx) {
    const k = c.rport && c.rport !== '0' ? c.rport : hosts <= 1 ? 'one' : '';
    if (!k) continue;
    if (!groups.has(k)) groups.set(k, new Set());
    groups.get(k).add(c.addr + ':' + c.port);
  }
  if (!groups.size) return null;
  return [...groups.values()].some((s) => s.size > 1) ? 'hard' : 'ok';
}

/** 远控舞台记下的“上次连这台实际走的路”：{ p: 'direct' | 'relay', at } */
export const lastPath = (id) => { const m = (lsGet('sd_path', {}) || {})[id]; return m && Date.now() - m.at < PATH_TTL ? m : null; };

/**
 * 这台设备标什么：null = 不标（不在线、老版本没报、没测出来）；否则 { direct, tip }
 * @param d 设备列表条目（要有 id、online、reach）
 * @param self 本机这一端（selfNat 的值）
 */
export function reachHint(d, self) {
  if (!d || !d.online || d.self) return null;
  const last = lastPath(d.id);
  if (last) return last.p === 'direct' ? { direct: true, tip: '上次连接走的是点对点直连' } : { direct: false, tip: RELAY_TIP + '（上次连接就是走的中继）' };
  const r = d.reach;
  if (!r || !r.nat || r.nat === 'unknown') return null;
  if (r.nat === 'open') return { direct: true, tip: '对方有公网地址，可以点对点直连' };
  if (r.nat === 'easy' && self !== 'hard') return { direct: true, tip: '对方的网络适合打洞，一般能点对点直连' };
  if (r.nat === 'easy') return { direct: false, tip: RELAY_TIP + '（本机所在的网络不适合打洞）' };
  return { direct: false, tip: RELAY_TIP + '（对方的网络不适合打洞' + (r.v6 ? '；两边都有 IPv6 时仍可能直连' : '') + '）' };
}
