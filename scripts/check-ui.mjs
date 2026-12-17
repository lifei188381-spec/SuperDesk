#!/usr/bin/env node
// SuperDesk UI 统一规范静态检查门禁（见 AGENTS.md 与 .agents/rules/ui-standards.md）
// 拦截常见样式分叉与 Tauri 坑：
//   1. frontend/src/ 中禁止使用浏览器原生 window.confirm / confirm() / window.alert()
//   2. 透明悬浮窗口（MeetFloat / MeetChatFloat / MeetAnnotateOverlay）禁止使用 backdrop-filter 与 mask-image（防止 macOS Retina 1x 模糊）
//   3. 提示气泡（#toast / .tip）禁止再定位到底部（bottom:），必须统一顶部居中
//   4. 禁止在组件里另造硬编码深色值的私有主题变量（如 --m-bg:#0d0f13）
import fs from 'node:fs';
import path from 'node:path';

const root = process.cwd();
const errors = [];

function walk(dir, exts) {
  const out = [];
  if (!fs.existsSync(dir)) return out;
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    if (ent.name === 'node_modules' || ent.name === 'dist' || ent.name.startsWith('.')) continue;
    const p = path.join(dir, ent.name);
    if (ent.isDirectory()) out.push(...walk(p, exts));
    else if (exts.some((e) => ent.name.endsWith(e))) out.push(p);
  }
  return out;
}

const rel = (p) => path.relative(root, p);

// 1. 检查 frontend/src/ 中的原生 confirm/alert
for (const f of walk(path.join(root, 'frontend/src'), ['.vue', '.js'])) {
  const lines = fs.readFileSync(f, 'utf8').split('\n');
  lines.forEach((line, idx) => {
    if (/^\s*\/\//.test(line)) return;
    if (/\b(?:window\.)?(?:confirm|alert)\s*\(/.test(line)) {
      errors.push(`${rel(f)}:${idx + 1} 禁止使用原生 confirm/alert（Tauri WebView 会静默拦截），请改用页内确认弹窗或 Naive UI dialog`);
    }
    if (/--m-(?:bg|panel|raise|line|fg|muted)\s*:\s*#/.test(line)) {
      errors.push(`${rel(f)}:${idx + 1} 禁止硬编码私有主题变量，请映射到 base.css 语义变量（var(--bg) / var(--card) 等）`);
    }
  });
}

// 2. 检查透明悬浮窗是否混入 backdrop-filter 或 mask-image
for (const name of ['MeetFloat.vue', 'MeetChatFloat.vue', 'MeetAnnotateOverlay.vue']) {
  const f = path.join(root, 'frontend/src/native/meet', name);
  if (!fs.existsSync(f)) continue;
  const lines = fs.readFileSync(f, 'utf8').split('\n');
  lines.forEach((line, idx) => {
    if (/backdrop-filter\s*:|mask-image\s*:/.test(line)) {
      errors.push(`${rel(f)}:${idx + 1} 透明悬浮窗禁止使用 backdrop-filter / mask-image（会导致 macOS Retina 离屏 1x 发糊）`);
    }
  });
}

// 3. 检查提示气泡是否又被放到底部
const toastFiles = [
  path.join(root, 'web/style.css'),
  path.join(root, 'frontend/src/web/meet/MeetApp.vue'),
  path.join(root, 'frontend/src/web/meet/PhoneApp.vue'),
];
for (const f of toastFiles) {
  if (!fs.existsSync(f)) continue;
  const text = fs.readFileSync(f, 'utf8');
  const m = text.match(/(?:#toast|\.notes)\s*\{[^}]*bottom\s*:\s*(?!auto)[^;]+;/);
  if (m) {
    errors.push(`${rel(f)} 提示气泡禁止底部弹出（${m[0].slice(0, 60)}…），请统一顶部居中`);
  }
}

if (errors.length) {
  console.error('❌ UI 规范检查未通过：\n' + errors.map((e) => '  - ' + e).join('\n'));
  process.exit(1);
}
console.log('✔ UI 规范检查通过（无原生 confirm/alert、无透明浮层模糊属性、无底部 Toast 或私有主题变量分叉）');
