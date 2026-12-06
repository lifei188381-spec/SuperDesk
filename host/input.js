'use strict';
// 键鼠注入：把控制端发来的事件转成本机输入
const { screen, clipboard } = require('electron');
const { libnut } = require('@nut-tree-fork/libnut/dist/import_libnut.js');

libnut.setMouseDelay(0);
libnut.setKeyboardDelay(0);

const BUTTONS = ['left', 'middle', 'right'];
const KEY_RE = /^([a-z0-9]|[`\-=\[\]\\;',./]|[a-z][a-z0-9_]{1,15})$/;
const heldButtons = new Set();
const heldKeys = new Set();
let scrollX = 0;
let scrollY = 0;

function displayById(id) {
  return screen.getAllDisplays().find((d) => String(d.id) === String(id)) || screen.getPrimaryDisplay();
}

// 归一化坐标(0~1) -> 系统坐标。macOS 用逻辑点，Windows/Linux 用物理像素
function toScreen(displayId, nx, ny) {
  const d = displayById(displayId);
  const dip = { x: d.bounds.x + nx * d.bounds.width, y: d.bounds.y + ny * d.bounds.height };
  if (process.platform === 'win32') return screen.dipToScreenPoint({ x: Math.round(dip.x), y: Math.round(dip.y) });
  if (process.platform === 'linux') return { x: Math.round(dip.x * d.scaleFactor), y: Math.round(dip.y * d.scaleFactor) };
  return { x: Math.round(dip.x), y: Math.round(dip.y) };
}

function move(x, y) {
  // macOS 下按住左键移动必须发 drag 事件，否则拖不动窗口
  if (process.platform === 'darwin' && heldButtons.has('left')) libnut.dragMouse(x, y);
  else libnut.moveMouse(x, y);
}

function key(k, isDown) {
  if (typeof k !== 'string' || !KEY_RE.test(k)) return;
  try {
    libnut.keyToggle(k, isDown ? 'down' : 'up');
    if (isDown) heldKeys.add(k);
    else heldKeys.delete(k);
  } catch {
    /* 当前平台不支持的键，忽略 */
  }
}

function handle(displayId, m) {
  if (!m || typeof m !== 'object') return;
  switch (m.t) {
    case 'm': {
      if (!Number.isFinite(m.x) || !Number.isFinite(m.y)) return;
      const p = toScreen(displayId, Math.min(1, Math.max(0, m.x)), Math.min(1, Math.max(0, m.y)));
      move(p.x, p.y);
      break;
    }
    case 'r': {
      if (!Number.isFinite(m.dx) || !Number.isFinite(m.dy)) return;
      const p = libnut.getMousePos();
      move(Math.round(p.x + m.dx), Math.round(p.y + m.dy));
      break;
    }
    case 'd':
    case 'u': {
      const b = BUTTONS[m.b];
      if (!b) return;
      libnut.mouseToggle(m.t === 'd' ? 'down' : 'up', b);
      if (m.t === 'd') heldButtons.add(b);
      else heldButtons.delete(b);
      break;
    }
    case 'w': {
      // 浏览器 deltaY 向下为正；libnut 向下为负
      scrollX += (Number(m.dx) || 0) / (process.platform === 'darwin' ? 4 : 1);
      scrollY -= (Number(m.dy) || 0) / (process.platform === 'darwin' ? 4 : 1);
      const sx = Math.trunc(scrollX);
      const sy = Math.trunc(scrollY);
      if (sx || sy) {
        libnut.scrollMouse(sx, sy);
        scrollX -= sx;
        scrollY -= sy;
      }
      break;
    }
    case 'k':
      key(m.k, !!m.d);
      break;
    case 'c': {
      // 组合键：依次按下，再反序松开
      if (!Array.isArray(m.keys) || m.keys.length > 5) return;
      m.keys.forEach((k) => key(k, true));
      [...m.keys].reverse().forEach((k) => key(k, false));
      break;
    }
    case 't':
      if (typeof m.s === 'string' && m.s.length <= 500) libnut.typeString(m.s);
      break;
    case 'clip':
      if (typeof m.s === 'string' && m.s.length <= 1e6) clipboard.writeText(m.s);
      break;
  }
}

// 会话结束时松开所有按住的键，避免远端“卡键”
function releaseAll() {
  heldKeys.forEach((k) => {
    try {
      libnut.keyToggle(k, 'up');
    } catch {}
  });
  heldButtons.forEach((b) => libnut.mouseToggle('up', b));
  heldKeys.clear();
  heldButtons.clear();
}

module.exports = { handle, releaseAll };
