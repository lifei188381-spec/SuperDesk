// 设备身份：网页端 web/identity.js 的验签和钉公钥逻辑（签名格式要和被控端 native/src/identity.rs 一致）
const test = require('node:test');
const assert = require('node:assert');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

function load() {
  const store = {};
  const win = {};
  const ctx = {
    window: win, crypto: crypto.webcrypto, Array, TextEncoder, Uint8Array, JSON, String, BigInt, Number,
    atob: (s) => Buffer.from(s, 'base64').toString('binary'), btoa: (s) => Buffer.from(s, 'binary').toString('base64'),
    localStorage: { getItem: (k) => (k in store ? store[k] : null), setItem: (k, v) => { store[k] = String(v); } },
  };
  vm.runInNewContext(fs.readFileSync(path.join(__dirname, '../../web/identity.js'), 'utf8'), ctx);
  return win.SDID;
}
function device() {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const pub = publicKey.export({ format: 'der', type: 'spki' }).subarray(12).toString('base64url');
  const proof = (sid, fps) => ({ v: 1, pub, sig: crypto.sign(null, Buffer.from('sd1-handshake\n' + sid + '\n' + fps.join('\n')), privateKey).toString('base64url') });
  return { pub, proof };
}
const SDP = 'v=0\r\na=fingerprint:sha-256 AB:CD:EF:01\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=fingerprint:SHA-256  ab:cd:ef:01\r\n';
const FPS = ['sha-256 ab:cd:ef:01'];

test('指纹归一：小写、去重', () => {
  assert.deepStrictEqual(Array.from(load().dtlsFingerprints(SDP)), FPS);
});

test('第一次见钉住，之后同一把公钥算已验证', async () => {
  const id = load(), d = device();
  const a = await id.check('111111111', 's1', SDP, d.proof('s1', FPS), () => assert.fail('不该问'));
  assert.deepStrictEqual([a.ok, a.state], [true, 'pinned']);
  assert.match(a.fp, /^[0-9a-f]{4}(-[0-9a-f]{4}){4}$/);
  const b = await id.check('111111111', 's2', SDP, d.proof('s2', FPS), () => assert.fail('不该问'));
  assert.deepStrictEqual([b.ok, b.state], [true, 'verified']);
});

test('签名对不上（换了证书指纹 / 换了会话号）不放行，也不问', async () => {
  const id = load(), d = device();
  const a = await id.check('111111111', 's1', SDP.replace(/01/g, '02'), d.proof('s1', FPS), () => assert.fail('不该问'));
  assert.deepStrictEqual([a.ok, a.state], [false, 'bad']);
  const b = await id.check('111111111', 's9', SDP, d.proof('s1', FPS), () => assert.fail('不该问'));
  assert.deepStrictEqual([b.ok, b.state], [false, 'bad']);
  assert.deepStrictEqual(Object.keys(id.pins()), []);
});

test('公钥变了要问：拒绝则不连、不改钉住的；同意则换成新的', async () => {
  const id = load(), d1 = device(), d2 = device();
  await id.check('111111111', 's1', SDP, d1.proof('s1', FPS));
  const no = await id.check('111111111', 's2', SDP, d2.proof('s2', FPS), () => false);
  assert.deepStrictEqual([no.ok, no.state, id.pins()['111111111']], [false, 'changed', d1.pub]);
  const yes = await id.check('111111111', 's3', SDP, d2.proof('s3', FPS), () => true);
  assert.deepStrictEqual([yes.ok, yes.state, id.pins()['111111111']], [true, 'changed', d2.pub]);
});

test('老版本没签名：没钉过直接放行，钉过要问', async () => {
  const id = load(), d = device();
  const a = await id.check('222222222', 's1', SDP, undefined, () => assert.fail('不该问'));
  assert.deepStrictEqual([a.ok, a.state], [true, 'none']);
  await id.check('111111111', 's1', SDP, d.proof('s1', FPS));
  const b = await id.check('111111111', 's2', SDP, undefined, () => false);
  assert.deepStrictEqual([b.ok, b.state], [false, 'missing']);
});

test('纯 JS 验签（老浏览器后备）和原生结果一致', async () => {
  const id = load();
  for (let i = 0; i < 6; i++) {
    const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
    const pub = new Uint8Array(publicKey.export({ format: 'der', type: 'spki' }).subarray(12));
    const msg = new Uint8Array(crypto.randomBytes(1 + i * 37));
    const sig = new Uint8Array(crypto.sign(null, msg, privateKey));
    assert.strictEqual(await id._jsVerify(pub, sig, msg), true);
    const bad = Uint8Array.from(sig); bad[5 + i] ^= 1;
    assert.strictEqual(await id._jsVerify(pub, bad, msg), false);
    const msg2 = Uint8Array.from(msg); msg2[0] ^= 1;
    assert.strictEqual(await id._jsVerify(pub, sig, msg2), false);
    const other = new Uint8Array(crypto.generateKeyPairSync('ed25519').publicKey.export({ format: 'der', type: 'spki' }).subarray(12));
    assert.strictEqual(await id._jsVerify(other, sig, msg), false);
  }
});

test('控制端身份：纯 JS 签名能被标准实现验过，公钥和标准实现算的一致，同一浏览器保持同一把', async () => {
  const id = load();
  const seed = new Uint8Array(crypto.randomBytes(32));
  const priv = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), Buffer.from(seed)]), format: 'der', type: 'pkcs8' });
  const pub = crypto.createPublicKey(priv);
  const k = await id._jsKey(seed);
  assert.deepStrictEqual(Buffer.from(k.pub), pub.export({ format: 'der', type: 'spki' }).subarray(12));
  const msg = new Uint8Array(crypto.randomBytes(77));
  const sig = await id._jsSign(seed, msg);
  assert.deepStrictEqual(Buffer.from(sig), crypto.sign(null, msg, priv)); // Ed25519 签名是确定的，应当逐字节相同

  const a1 = await id.signAnswer('s1', SDP), a2 = await id.signAnswer('s2', SDP);
  assert.strictEqual(a1.pub, a2.pub);
  const vk = crypto.createPublicKey({ key: Buffer.concat([Buffer.from('302a300506032b6570032100', 'hex'), Buffer.from(a1.pub, 'base64url')]), format: 'der', type: 'spki' });
  assert.ok(crypto.verify(null, Buffer.from('sd1-handshake-answer\ns1\n' + FPS.join('\n')), vk, Buffer.from(a1.sig, 'base64url')));
  assert.ok(!crypto.verify(null, Buffer.from('sd1-handshake-answer\ns2\n' + FPS.join('\n')), vk, Buffer.from(a1.sig, 'base64url')));
  assert.match(await id.myFingerprint(), /^[0-9a-f]{4}(-[0-9a-f]{4}){4}$/);
});
