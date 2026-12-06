// TURN 短期凭证（协议 docs/protocol.md 第 5 节）。
// 格式和 coturn 的 use-auth-secret 一样（“TURN REST API”）：
//   用户名 = <到期时间，Unix 秒>[:<标签>]
//   口令   = base64( HMAC-SHA1(共享密钥, 用户名) )
// 中继服务器只要知道共享密钥就能验，不用存任何账号；发凭证的一方和中继可以不是同一家，
// 把同一个密钥配给 coturn（static-auth-secret）就能让它认我们发的凭证。
const crypto = require('node:crypto');

const NAME = /^(\d{9,11})(?::[\w.@-]{1,64})?$/;

/** 签发一份凭证。ttl：有效秒数；tag：附在用户名后面的标签（可省） */
function issue(secret, ttl, tag, now = Date.now()) {
  const username = `${Math.floor(now / 1000) + Math.max(60, Math.floor(ttl))}${tag ? ':' + tag : ''}`;
  return { username, credential: password(secret, username) };
}

const password = (secret, username) => crypto.createHmac('sha1', secret).update(username).digest('base64');

/** 用户名格式对、没过期时给出口令，否则 null。live(name) 为真表示这个用户名已经有在用的分配：过期了也照样给，
 *  好让正在用的中继能续期（凭证只管“能不能开新的中继分配”，不把开着的会话掐断） */
function lookup(secret, username, live, now = Date.now()) {
  const m = NAME.exec(String(username));
  if (!m) return null;
  if (Number(m[1]) * 1000 < now && !(live && live(username))) return null;
  return password(secret, username);
}

/** 给 node-turn 当 credentials 用的对象：按用户名现算口令。secret 用函数取，换密钥不用重启中继 */
function table(getSecret, live) {
  return new Proxy(Object.create(null), {
    get: (_, k) => (typeof k === 'string' ? lookup(getSecret(), k, live) || undefined : undefined),
    has: (_, k) => typeof k === 'string' && !!lookup(getSecret(), k, live),
    set: () => true, // 库的 addUser 会往里写：不用
    deleteProperty: () => true,
  });
}

module.exports = { issue, lookup, password, table };
