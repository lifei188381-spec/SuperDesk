// SuperDesk 协议 SDK（JS，核心层）：规范 docs/spec.md 第 2～5、7～9 节里和画面无关的部分。
// 不含 WebRTC：SDP 由调用方自己的实现给出，这里负责身份签名、密码核对、会合、通行票。
'use strict';
const identity = require('./lib/identity');
const access = require('./lib/access');
const site = require('./lib/site');
const { Controller, Device } = require('./lib/rendezvous');

module.exports = { identity, access, site, Controller, Device };
