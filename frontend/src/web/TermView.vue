<script setup>
// SSH 终端（全屏覆盖层）：标题栏（连接状态、主机、字号、断开）+ 终端 + 手机上用得到的功能键条。
// xterm 用服务器 /vendor/ 下本地托管的那份（与远控舞台同一份，不走 CDN），用到才加载。
import { ref, onMounted, onBeforeUnmount, nextTick } from 'vue';
import { NButton } from 'naive-ui';
import { st, api, sshUrl, tele } from './sig';
import { dialog } from './ui';
import { lsGet, lsSet } from '@/common/fmt';
import SvgIcon from './SvgIcon.vue';

const props = defineProps({ o: { type: Object, required: true } });
const emit = defineEmits(['close']);
const root = ref(null), box = ref(null), ctrl = ref(false), alt = ref(false);
const state = ref('load');        // load 加载终端 → conn 正在连接 → ready 已连接 → closed 已断开 / fail 没加载出来
const note = ref('');
const fontSize = ref(Math.min(22, Math.max(10, +lsGet('sd_console_term_font', 14) || 14)));
let term = null, fit = null, ws = null, t0 = 0, ro = null;
const enc = new TextEncoder();
const BG = '#0b0d11';

const loadJs = (src) => new Promise((ok, err) => { if (document.querySelector(`script[src="${src}"]`)) return ok(); const s = document.createElement('script'); s.src = src; s.onload = ok; s.onerror = () => { s.remove(); err(new Error('终端组件没加载出来（' + src.replace(/^.*\//, '') + '）')); }; document.head.append(s); });
const loadCss = (href) => { if (!document.querySelector(`link[href="${href}"]`)) { const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = href; document.head.append(l); } };
// 功能键条：手机软键盘上没有的那些键。Ctrl / Alt 是“粘住下一个键”
const KEYS = [
  ['Esc', '\u001b'], ['Tab', '\t'], ['Ctrl', 'ctrl'], ['Alt', 'alt'],
  ['↑', '\u001b[A'], ['↓', '\u001b[B'], ['←', '\u001b[D'], ['→', '\u001b[C'],
  ['Home', '\u001b[H'], ['End', '\u001b[F'], ['PgUp', '\u001b[5~'], ['PgDn', '\u001b[6~'],
  ['^C', '\u0003'], ['^D', '\u0004'], ['^Z', '\u001a'], ['|', '|'], ['/', '/'], ['-', '-'], ['~', '~'],
];
const send = (data) => { if (ws && ws.readyState === 1) ws.send(typeof data === 'string' ? enc.encode(data) : data); };
function key(k) {
  if (k === 'ctrl') ctrl.value = !ctrl.value;
  else if (k === 'alt') alt.value = !alt.value;
  else send(k);
  if (term) term.focus();
}
const doFit = () => { try { if (fit && box.value && box.value.clientWidth > 0) fit.fit(); } catch (e) {} };
// 手机软键盘弹出来时，把覆盖层缩到看得见的那一块里，功能键条正好贴在键盘上面
function onViewport() {
  const vv = window.visualViewport, el = root.value;
  if (!vv || !el) return;
  el.style.height = Math.round(vv.height) + 'px';
  el.style.top = Math.round(vv.offsetTop) + 'px';
  doFit();
}
function setFont(d) {
  fontSize.value = Math.min(22, Math.max(10, fontSize.value + d));
  lsSet('sd_console_term_font', fontSize.value);
  if (term) { term.options.fontSize = fontSize.value; doFit(); term.focus(); }
}

function connect() {
  if (!term) return;
  const o = props.o;
  state.value = 'conn'; note.value = '';
  term.writeln('正在连接 ' + o.username + '@' + o.host + (o.port !== 22 ? ':' + o.port : '') + ' …');
  let sock;
  try { sock = new WebSocket(sshUrl()); } catch (e) { state.value = 'closed'; note.value = '连不上服务器'; return; }
  ws = sock; t0 = Date.now();
  sock.binaryType = 'arraybuffer';
  sock.onopen = () => { try { sock.send(JSON.stringify({ type: 'open', token: st.token, ...o, cols: term.cols, rows: term.rows })); } catch (e) {} };
  sock.onmessage = (e) => {
    if (!term || ws !== sock) return;
    if (typeof e.data === 'string') {
      let m = null;
      try { m = JSON.parse(e.data); } catch (err) { return; }
      if (!m) return;
      if (m.type === 'ready') { state.value = 'ready'; term.clear(); term.focus(); tele.log('ssh.ready', { ms: Date.now() - t0 }); }
      else if (m.type === 'error') { note.value = String(m.message || '连接出错'); term.writeln('\r\n\x1b[31m' + note.value + '\x1b[0m'); tele.warn('ssh.error', { msg: note.value }); }
    } else term.write(new Uint8Array(e.data));
  };
  sock.onclose = (e) => {
    if (ws !== sock) return;
    ws = null;
    tele.log('ssh.close', { code: e.code, was: state.value, ms: Date.now() - t0 });
    state.value = 'closed';
    if (term) term.writeln('\r\n\x1b[33m[连接已关闭]\x1b[0m');
  };
}
function reconnect() { if (term && !ws) { term.reset(); connect(); } }
// 连着的时候点断开要确认一下（里面可能有没跑完的命令）；已经断了就直接关
function askClose() {
  if (state.value !== 'ready') return emit('close');
  dialog.warning({
    title: '断开这个 SSH 连接？', content: '终端里正在运行的前台命令会被中断。', positiveText: '断开', negativeText: '继续使用',
    onPositiveClick: () => emit('close'), onAfterLeave: () => { if (term) term.focus(); },
  });
}

onMounted(async () => {
  document.documentElement.classList.add('term-open');
  if (window.visualViewport) { window.visualViewport.addEventListener('resize', onViewport); window.visualViewport.addEventListener('scroll', onViewport); }
  window.addEventListener('resize', doFit);
  loadCss(api('vendor/xterm.css'));
  try { await loadJs(api('vendor/xterm.js')); await loadJs(api('vendor/addon-fit.js')); if (!window.Terminal || !window.FitAddon) throw new Error('终端组件没加载出来'); }
  catch (e) { state.value = 'fail'; note.value = e.message; tele.warn('ssh.vendor.fail', { msg: e.message }); return; }
  if (!box.value) return;                       // 加载的这会儿已经被关掉了
  term = new window.Terminal({ fontFamily: 'ui-monospace, Menlo, Consolas, monospace', fontSize: fontSize.value, cursorBlink: true, theme: { background: BG }, scrollback: 5000 });
  fit = new window.FitAddon.FitAddon();
  term.loadAddon(fit); term.open(box.value);
  await nextTick(); doFit(); onViewport();
  term.onData((d) => {
    // 功能键条上粘住的 Ctrl / Alt 作用在接下来敲的这一个键上
    if (ctrl.value && d.length === 1) { d = String.fromCharCode(d.toUpperCase().charCodeAt(0) & 31); ctrl.value = false; }
    if (alt.value && d.length === 1) { d = '\u001b' + d; alt.value = false; }
    send(d);
  });
  term.onResize(({ cols, rows }) => { if (ws && ws.readyState === 1) ws.send(JSON.stringify({ type: 'resize', cols, rows })); });
  if ('ResizeObserver' in window) { ro = new ResizeObserver(doFit); ro.observe(box.value); }
  connect();
});
onBeforeUnmount(() => {
  document.documentElement.classList.remove('term-open');
  if (window.visualViewport) { window.visualViewport.removeEventListener('resize', onViewport); window.visualViewport.removeEventListener('scroll', onViewport); }
  window.removeEventListener('resize', doFit);
  if (ro) ro.disconnect();
  const s = ws; ws = null;
  if (s) { try { s.close(); } catch (e) {} }
  if (term) { try { term.dispose(); } catch (e) {} }
  term = fit = ro = null;
});
const STATE = { load: '正在加载终端…', conn: '正在连接…', ready: '已连接', closed: '已断开', fail: '没加载出来' };
</script>

<template>
  <div ref="root" class="tv" role="dialog" aria-modal="true" :aria-label="'SSH 终端 ' + o.username + '@' + o.host">
    <header class="tb">
      <span class="dot" :class="state === 'ready' ? 'on' : state === 'closed' || state === 'fail' ? '' : 'wait'"></span>
      <div class="tt">
        <b class="mono ell">{{ o.username }}@{{ o.host }}{{ o.port !== 22 ? ':' + o.port : '' }}</b>
        <span class="ell">{{ STATE[state] }}<template v-if="note && state !== 'ready'"> · {{ note }}</template></span>
      </div>
      <span class="grow"></span>
      <div class="fs" role="group" aria-label="字号">
        <button type="button" title="字小一点" aria-label="字小一点" :disabled="fontSize <= 10" @click="setFont(-1)">A−</button>
        <button type="button" title="字大一点" aria-label="字大一点" :disabled="fontSize >= 22" @click="setFont(1)">A+</button>
      </div>
      <n-button v-if="state === 'closed'" size="small" type="primary" @click="reconnect"><template #icon><svg-icon name="refresh" :size="15" /></template>重新连接</n-button>
      <n-button size="small" :type="state === 'ready' ? 'error' : 'default'" :ghost="state === 'ready'" @click="askClose"><template #icon><svg-icon :name="state === 'ready' ? 'power' : 'close'" :size="15" /></template>{{ state === 'ready' ? '断开' : '关闭' }}</n-button>
    </header>
    <div class="term-wrap">
      <div ref="box" class="term"></div>
      <div v-if="state === 'load' || state === 'fail'" class="term-msg">
        <p>{{ state === 'load' ? '正在加载终端…' : note }}</p>
        <n-button v-if="state === 'fail'" size="small" @click="emit('close')">返回</n-button>
      </div>
    </div>
    <div class="keys" role="toolbar" aria-label="功能键">
      <button v-for="k in KEYS" :key="k[0]" type="button" :class="{ on: (k[1] === 'ctrl' && ctrl) || (k[1] === 'alt' && alt), mod: k[1] === 'ctrl' || k[1] === 'alt' }" :disabled="state !== 'ready'" @mousedown.prevent @click="key(k[1])">{{ k[0] }}</button>
    </div>
  </div>
</template>

<style scoped>
/* 终端固定用深色（配色和命令行程序的习惯一致），不跟着控制台的深浅主题变 */
.tv{position:fixed;left:0;right:0;top:0;height:100%;z-index:1500;background:#0b0d11;color:#e8ebef;display:flex;flex-direction:column;
  --line:#262c36;--muted:#8d96a3;--faint:#5f6875;--hover:rgba(255,255,255,.06);--press:rgba(255,255,255,.1)}
.tb{display:flex;align-items:center;gap:10px;flex:none;padding:8px calc(12px + var(--safe-r)) 8px calc(12px + var(--safe-l));padding-top:calc(8px + var(--safe-t));background:#14181e;border-bottom:1px solid var(--line);min-width:0}
.tt{min-width:0;display:flex;flex-direction:column;line-height:1.35}
.tt b{font-size:13.5px;font-weight:600}
.tt span{font-size:11.5px;color:var(--muted)}
.fs{display:flex;flex:none;border:1px solid var(--line);border-radius:8px;overflow:hidden}
.fs button{border:0;background:none;color:var(--muted);font:inherit;font-size:12px;padding:4px 9px;cursor:pointer}
.fs button + button{border-left:1px solid var(--line)}
.fs button:hover:not(:disabled){background:var(--hover);color:#fff}
.fs button:disabled{opacity:.4;cursor:default}
.term-wrap{position:relative;flex:1;min-height:0;display:flex}
.term{flex:1;min-width:0;min-height:0;padding:6px 4px 2px 8px}
.term :deep(.xterm){height:100%}
.term :deep(.xterm-viewport){background:#0b0d11!important;scrollbar-width:thin;scrollbar-color:#3a414b transparent}
.term-msg{position:absolute;inset:0;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:14px;color:var(--muted);font-size:13px;padding:20px;text-align:center}
.term-msg p{margin:0}
.keys{display:flex;gap:6px;flex:none;overflow-x:auto;padding:7px calc(10px + var(--safe-r)) calc(7px + var(--safe-b)) calc(10px + var(--safe-l));background:#14181e;border-top:1px solid var(--line);scrollbar-width:none;-webkit-overflow-scrolling:touch}
.keys::-webkit-scrollbar{display:none}
.keys button{flex:none;min-width:40px;height:32px;padding:0 10px;border-radius:8px;border:1px solid var(--line);background:#1b2028;color:#dfe3e8;font:12.5px/1 ui-monospace,Menlo,Consolas,monospace;cursor:pointer;-webkit-tap-highlight-color:transparent;touch-action:manipulation}
.keys button:active:not(:disabled){background:var(--press)}
.keys button.mod{color:#C9A46A}
.keys button.on{background:#A32931;border-color:#A32931;color:#fff}
.keys button:disabled{opacity:.45;cursor:default}
@media (max-width:899px){.fs{display:none}}
</style>

<style>
/* 终端开着的时候，后面的页面不要跟着滚 */
html.term-open,html.term-open body{overflow:hidden}
</style>
