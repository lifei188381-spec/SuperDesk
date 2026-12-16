// 会议的 SDP 推流入口用的换算（server/meet.js 的 publish）：转发端（mediasoup）不认 SDP，只认拆开的参数；
// 原生客户端的 WebRTC 库只会标准的 SDP 协商。这里把对方的 offer 拆成转发端要的参数，再拼一份 answer 回去。
// 只管“对方发、我们收”这一个方向，一条音轨、一条视频轨，不做分层。
const num = (v) => (/^-?\d+$/.test(v) ? Number(v) : v);

/** 拆 offer：会话级的指纹，加每个 m= 段里用得上的东西 */
function parseOffer(sdp) {
  const lines = String(sdp || '').split(/\r?\n/).filter(Boolean);
  const out = { fingerprint: null, media: [] };
  let cur = null;
  for (const l of lines) {
    let m;
    if ((m = /^m=(\w+) (\d+) (\S+) (.+)$/.exec(l))) {
      cur = { kind: m[1], port: Number(m[2]), proto: m[3], pts: m[4].split(' '), mid: '', rtpmap: {}, fmtp: {}, fb: {}, ext: [], ssrcs: [], fid: [], cname: '', fingerprint: null };
      out.media.push(cur);
    } else if ((m = /^a=fingerprint:(\S+) (\S+)/.exec(l))) {
      const f = { algorithm: m[1].toLowerCase(), value: m[2].toUpperCase() };
      if (cur) cur.fingerprint = f; else out.fingerprint = f;
    } else if (!cur) continue;
    else if ((m = /^a=mid:(\S+)/.exec(l))) cur.mid = m[1];
    else if ((m = /^a=rtpmap:(\d+) ([^/]+)\/(\d+)(?:\/(\d+))?/.exec(l))) cur.rtpmap[m[1]] = { name: m[2], clock: Number(m[3]), channels: m[4] ? Number(m[4]) : undefined };
    else if ((m = /^a=fmtp:(\d+) (.+)$/.exec(l))) {
      const p = {};
      for (const kv of m[2].split(';')) { const i = kv.indexOf('='); if (i > 0) p[kv.slice(0, i).trim()] = num(kv.slice(i + 1).trim()); }
      cur.fmtp[m[1]] = p;
    } else if ((m = /^a=rtcp-fb:(\d+|\*) (\S+)(?: (\S+))?/.exec(l))) (cur.fb[m[1]] = cur.fb[m[1]] || []).push({ type: m[2], parameter: m[3] || '' });
    else if ((m = /^a=extmap:(\d+)(?:\/\w+)? (\S+)/.exec(l))) cur.ext.push({ id: Number(m[1]), uri: m[2] });
    else if ((m = /^a=ssrc-group:FID (\d+) (\d+)/.exec(l))) cur.fid.push([Number(m[1]), Number(m[2])]);
    else if ((m = /^a=ssrc:(\d+) (?:cname:(\S+))?/.exec(l))) {
      const s = Number(m[1]);
      if (!cur.ssrcs.includes(s)) cur.ssrcs.push(s);
      if (m[2]) cur.cname = m[2];
    }
  }
  return out;
}

const NAMES = { h264: 'H264', vp8: 'VP8', opus: 'opus' };

/**
 * 这一段可以拿哪些负载类型去试（按对方排的顺序）。每个候选是一份转发端的 rtpParameters，
 * 行不行由转发端自己判断（H.264 的档次对不对得上它最清楚），调用方挨个试。
 */
function candidates(m, caps) {
  const extOk = new Set((caps.headerExtensions || []).filter((e) => e.kind === m.kind).map((e) => e.uri));
  const headerExtensions = m.ext.filter((e) => extOk.has(e.uri)).map((e) => ({ uri: e.uri, id: e.id }));
  const list = [];
  for (const pt of m.pts) {
    const r = m.rtpmap[pt];
    const name = r && NAMES[r.name.toLowerCase()];
    if (!name) continue;
    const codec = { mimeType: `${m.kind}/${name}`, payloadType: Number(pt), clockRate: r.clock, parameters: m.fmtp[pt] || {}, rtcpFeedback: [...(m.fb[pt] || []), ...(m.fb['*'] || [])] };
    if (m.kind === 'audio') codec.channels = r.channels || 1;
    const codecs = [codec];
    const enc = {};
    const main = m.ssrcs.find((s) => !m.fid.some((g) => g[1] === s));
    if (main) enc.ssrc = main;
    // 重传（RTX）：对方给了才用
    const rtxPt = m.pts.find((x) => m.rtpmap[x] && m.rtpmap[x].name.toLowerCase() === 'rtx' && (m.fmtp[x] || {}).apt === Number(pt));
    const g = m.fid.find((x) => x[0] === main);
    if (rtxPt && g) {
      codecs.push({ mimeType: `${m.kind}/rtx`, payloadType: Number(rtxPt), clockRate: m.rtpmap[rtxPt].clock, parameters: { apt: Number(pt) }, rtcpFeedback: [] });
      enc.rtx = { ssrc: g[1] };
    }
    list.push({ pt, rtxPt: codecs.length > 1 ? rtxPt : null, params: { mid: m.mid || undefined, codecs, headerExtensions, encodings: [enc], rtcp: { cname: m.cname || undefined, reducedSize: true } } });
  }
  return list;
}

/**
 * 拼 answer。accepted：mid -> { pt, rtxPt, params }（candidates 里被转发端收下的那一个）；没在里面的段回“不要”。
 * t：转发端的传输通道（iceParameters / iceCandidates / dtlsParameters）。
 */
function buildAnswer(offer, accepted, t) {
  const fp = t.dtlsParameters.fingerprints.find((f) => f.algorithm === 'sha-256') || t.dtlsParameters.fingerprints[0];
  const mids = offer.media.filter((m) => accepted.has(m.mid)).map((m) => m.mid);
  const L = ['v=0', `o=- ${Date.now()} 2 IN IP4 127.0.0.1`, 's=-', 't=0 0', 'a=ice-lite', `a=group:BUNDLE ${mids.join(' ')}`, 'a=msid-semantic: WMS *'];
  for (const m of offer.media) {
    const a = accepted.get(m.mid);
    if (!a) { L.push(`m=${m.kind} 0 ${m.proto} ${m.pts[0] || 0}`, 'c=IN IP4 0.0.0.0', `a=mid:${m.mid}`, 'a=inactive'); continue; }
    const pts = [a.pt, ...(a.rtxPt ? [a.rtxPt] : [])];
    L.push(`m=${m.kind} 7 ${m.proto} ${pts.join(' ')}`, 'c=IN IP4 127.0.0.1');
    for (const pt of pts) {
      const r = m.rtpmap[pt];
      L.push(`a=rtpmap:${pt} ${r.name}/${r.clock}${r.channels ? '/' + r.channels : ''}`);
      const f = m.fmtp[pt];
      if (f && Object.keys(f).length) L.push(`a=fmtp:${pt} ${Object.entries(f).map(([k, v]) => `${k}=${v}`).join(';')}`);
    }
    for (const fb of a.params.codecs[0].rtcpFeedback) L.push(`a=rtcp-fb:${a.pt} ${fb.type}${fb.parameter ? ' ' + fb.parameter : ''}`);
    for (const e of a.params.headerExtensions) L.push(`a=extmap:${e.id} ${e.uri}`);
    // 对方（发起协商的一方）当 DTLS 客户端，我们等它来握手
    L.push('a=setup:passive', `a=mid:${m.mid}`, 'a=recvonly', `a=ice-ufrag:${t.iceParameters.usernameFragment}`, `a=ice-pwd:${t.iceParameters.password}`);
    for (const c of t.iceCandidates) L.push(`a=candidate:${c.foundation} 1 ${c.protocol} ${c.priority} ${c.address || c.ip} ${c.port} typ ${c.type}${c.protocol === 'tcp' ? ' tcptype ' + (c.tcpType || 'passive') : ''}`);
    L.push('a=end-of-candidates', `a=fingerprint:${fp.algorithm} ${fp.value}`, 'a=rtcp-mux', 'a=rtcp-rsize');
  }
  return L.join('\r\n') + '\r\n';
}

module.exports = { parseOffer, candidates, buildAnswer };
