// 对照样例：和 web/pair.js、native/src/pake.rs（guest_matches_web）、native/src/identity.rs 必须逐字节一致
'use strict';
const test = require('node:test');
const assert = require('node:assert');
const { identity, access, site } = require('..');

const CTL = 'C'.repeat(43), DEV = 'D'.repeat(43), ID = '987654321';

test('密码核对：和网页端、被控端同一组样例', () => {
  const secret = access.secretOf('fixed', 'open sesame', 'salty');
  assert.strictEqual(secret, 'f:e32a9889c93587eaa24e67b644d87475713abbbb6c8ee65a3dbbd0e363fa87a0');
  const b = access.begin(secret, ID, CTL, 7n, 'AAECAwQFBgcICQoLDA0ODw');
  const r = access.respond(secret, ID, DEV, b.msg, 11n);
  const a = access.finish(b.st, r.msg);
  assert.deepStrictEqual([b.msg.y, r.msg.y, r.msg.mac, a.msg.mac], ['6HSpLQsHBICMaT_Vfr43Y-QD6Sbyf7B1qXrcUynw3Bc', 'JJcp4L_F7M9QDcGdkeWnLDyujmxfDu_-d6OvzG_7Zjs', 'NtofWz0UsomtrpYZzapuVlGiU3EcyHb5AXfUgPcpqFQ', 'dsUiI4FyyhM6fmXyNyFtRPNc9-5nPBO-IF2I-AOGWvw']);
  assert.strictEqual(a.dev, DEV);
  // 设备公钥被换、口令不对：确认码对不上
  assert.throws(() => access.finish(b.st, { ...r.msg, dev: 'E'.repeat(43) }), (e) => e.wrong === true);
  assert.throws(() => access.finish(b.st, access.respond('t:000000', ID, DEV, b.msg).msg), (e) => e.wrong === true);
});

test('设备的门：验证码、固定密码、通行票、锁定', async () => {
  let t = 1e12;
  const k = identity.key(), ctl = identity.key();
  const gate = new access.Gate({ id: ID, pub: k.pub, code: '424242', fixed: { salt: 's', hash: access.hashPass('s', '654321') }, now: () => t });
  const ask = async (d) => gate.handle(d);
  assert.strictEqual((await access.verify(ID, '424 242', ctl.pub, ask)).kind, 'temp');
  // 6 位数字的固定密码：先当验证码试（不对），再当固定密码
  const r = await access.verify(ID, '654321', ctl.pub, ask);
  assert.deepStrictEqual([r.kind, r.dev, r.ttl], ['fixed', k.pub, 60]);
  // 一张票只管一次会话；同一次会话重复兑可以；别人的公钥兑不了
  assert.ok(!gate.take('s0', identity.key().pub));
  assert.ok(gate.take('s1', ctl.pub) && gate.take('s1', ctl.pub));
  assert.ok(gate.take('s2', ctl.pub), '核对过两次，有两张票');
  assert.ok(!gate.take('s3', ctl.pub));
  // 过期
  await access.verify(ID, '424242', ctl.pub, ask);
  t += 61e3;
  assert.ok(!gate.take('s4', ctl.pub));
  // 5 次错误尝试后锁定，验证码已换
  for (let i = 0; i < 5; i++) await assert.rejects(access.verify(ID, '11111' + i, ctl.pub, async (d) => (d.step === 1 && d.kind === 'fixed' ? { v: 1, sid: d.sid, err: '跳过' } : gate.handle(d))));
  assert.notStrictEqual(gate.code, '424242');
  await assert.rejects(access.verify(ID, gate.code, ctl.pub, ask), /次数太多/);
  t += 601e3;
  await access.verify(ID, gate.code, ctl.pub, ask);
  // 仅同账号
  gate.acctOnly = true;
  await assert.rejects(access.verify(ID, gate.code, ctl.pub, ask), /同账号/);
});

test('身份：指纹、注册证明、握手签名、钉住判定', () => {
  const k = identity.key(Buffer.alloc(32, 7));
  assert.strictEqual(k.pub, '6kpsY-KcUgq-9VB7Ey7F-ZVHdq6-vnuSQh7qaRRG0iw');
  assert.match(identity.fingerprint(k.pub), /^([0-9a-f]{4}-){4}[0-9a-f]{4}$/);
  assert.strictEqual(identity.verifyRegister(ID, identity.registerProof(k, ID)), k.pub);
  assert.strictEqual(identity.verifyRegister('111111111', identity.registerProof(k, ID)), '');
  assert.strictEqual(identity.verifyRegister(ID, identity.registerProof(k, ID, Date.now() - 2 * 86400e3)), '');

  const sdp = 'v=0\r\na=fingerprint:sha-256  AB:CD:EF\r\nm=video\r\na=fingerprint:SHA-256 ab:cd:ef\r\na=fingerprint:sha-256 01:02\r\n';
  assert.deepStrictEqual(identity.dtlsFingerprints(sdp), ['sha-256 01:02', 'sha-256 ab:cd:ef']);
  const offer = { sdp: { type: 'offer', sdp }, auth: null };
  offer.auth = identity.signSdp(k, 'sid-1', offer.sdp);
  assert.ok(identity.verify(k.pub, offer.auth.sig, 'sd1-handshake\nsid-1\nsha-256 01:02\nsha-256 ab:cd:ef'));
  assert.strictEqual(identity.verifySdp('sid-1', offer), k.pub);
  assert.strictEqual(identity.verifySdp('sid-2', offer), null, '换了会话号');
  assert.strictEqual(identity.verifySdp('sid-1', { ...offer, sdp: { type: 'answer', sdp } }), null, 'offer 的签名不能当 answer 用');
  assert.strictEqual(identity.verifySdp('sid-1', { sdp: offer.sdp }), '');
  assert.strictEqual(identity.signSdp(k, 'sid-1', { type: 'offer', sdp: 'v=0\r\n' }), null, '没有指纹不签');

  const other = identity.key().pub;
  assert.strictEqual(identity.checkOffer('', 'sid-1', offer).state, 'first');
  assert.strictEqual(identity.checkOffer(k.pub, 'sid-1', offer).state, 'ok');
  assert.strictEqual(identity.checkOffer(other, 'sid-1', offer).state, 'changed');
  assert.strictEqual(identity.checkOffer(k.pub, 'sid-1', { sdp: offer.sdp }).state, 'downgrade');
  assert.strictEqual(identity.checkOffer('', 'sid-1', { sdp: offer.sdp }).state, 'unsigned');
  assert.strictEqual(identity.checkOffer(k.pub, 'sid-9', offer).state, 'bad');
});

test('设备码@站点', () => {
  assert.deepStrictEqual(site.parseAddress('123 456 789'), { id: '123456789', site: '' });
  assert.deepStrictEqual(site.parseAddress('123456789@Desk.Example.com:8765'), { id: '123456789', site: 'desk.example.com:8765' });
  assert.strictEqual(site.parseAddress('12345@x'), null);
});
