// 原生主窗口的全局状态：本机状态（get_state）、账号与设备（tunnel_state）、当前页面、网络检测。
// 所有 Tauri 命令名、参数与旧页面完全一致。
import { reactive, computed } from 'vue';
import { lsGet, lsSet } from '@/common/fmt';

export const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args);
export const call = (msg) => invoke('server_call', { msg });

export const st = reactive({
  s: null,              // get_state 的结果
  t: null,              // tunnel_state 的结果
  page: 'home',
  selId: localStorage.getItem('sel') || '',
  folded: new Set(lsGet('folded', [])),
  plugins: [],          // plugins_list
  latest: null,         // latest_version
  net: { busy: true, result: null, error: '', when: '', pinned: false, full: null },
  loginOpen: false,
  dlg: null,            // { dev, tip } 分组 / 备注对话框
  passAsk: null,        // { dev, then(pass, remember), tip, askPeer? } 输验证码 / 固定密码的窗口
  watching: false,      // 我的设备页里正在页内预览
  amDirty: false,
});

export const loggedIn = computed(() => !!st.t && st.t.state !== 'need_login');
export const selfId = computed(() => (st.s && st.s.id) || '');
export const hasPlugin = (id) => st.plugins.some((p) => p.id === id && p.installed);

// 权限模型只有一层：管理员（服务器上的角色）能看到并连接这台服务器上所有登记过的设备，普通账号只看自己名下的。
// 要更细的权限，由服务方自己在服务器上做；用户、邀请码、设备归属的管理都在网页控制台
export const isAdmin = computed(() => !!(st.t && st.t.user && st.t.user.role === 'admin'));
export const PAGES = { home: '首页', devices: '我的设备', meet: '会议', net: '组网', center: '服务中心', settings: '设置', rdp: '远程桌面' };
export function showPage(p) {
  if (!PAGES[p]) p = 'home';
  st.page = p;
}
export function toggleFold(k) {
  st.folded.has(k) ? st.folded.delete(k) : st.folded.add(k);
  lsSet('folded', [...st.folded]);
}
export function select(id) {
  if (id === st.selId) return;
  st.selId = id;
  localStorage.setItem('sel', id);
}

// ---------- 轮询 ----------
let autoInstallTried = false;
export const setupErr = reactive({ text: '' });
export async function refresh() {
  let s;
  try { s = await invoke('get_state'); } catch (e) { return; }
  st.s = s;
  // 后台已升级而界面还是旧的：自动重启界面（有远控窗口开着时不动，等关了再说）
  if (s.status && s.status.version && s.status.version !== s.version) invoke('restart_if_updated').catch(() => {});
  // 还没装被控端（macOS 首次打开）：不等人去点按钮，自动装上。只自动试一次，失败了留给页面上的按钮
  if (!s.installed && !s.needsMove && !autoInstallTried) {
    autoInstallTried = true;
    invoke('install_agent').then(refresh).catch((e) => { setupErr.text = String(e); });
  }
}
export async function refreshTunnels() {
  let t; try { t = await invoke('tunnel_state'); } catch (e) { return; }
  st.t = t;
  if (loggedIn.value && st.loginOpen) st.loginOpen = false;
}
export async function syncPlugins() {
  try { st.plugins = await invoke('plugins_list'); } catch (e) { throw e; }
  if (st.page === 'rdp' && !hasPlugin('rdp')) showPage('settings');
  return st.plugins;
}
export const checkVer = () => invoke('latest_version').then((v) => (st.latest = v)).catch(() => {});

// ---------- 网络检测（信号图标）----------
export async function netCheck(full) {
  const n = st.net;
  if (n.running) return;
  n.running = true; n.busy = true; if (full) n.fullBusy = true;
  try {
    // 兜底：一分钟还没结果就当失败，不让界面一直停在“检测中”
    const r = await Promise.race([invoke(full ? 'net_diagnose' : 'net_quick'), new Promise((_, rej) => setTimeout(() => rej('超过一分钟没有结果'), 60000))]);
    const m = { ...(r.metrics || {}) };
    // 轻量检测不测速：沿用最近一次完整检测的速率
    if (r.quick && n.full) { m.upMbps = n.full.upMbps; m.downMbps = n.full.downMbps; m.udpLoss = n.full.udpLoss; }
    if (!r.quick) n.full = r.metrics;
    n.result = { ...r, metrics: m };
    n.error = ''; n.failed = false;
    n.when = new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) + (r.quick ? '' : ' 完整检测');
  } catch (err) {
    if (!n.result) n.error = '检测失败：' + err;
    n.failed = true;
  }
  n.running = false; n.busy = false; n.fullBusy = false;
}
export const SIG_LEVEL = { S: 4, A: 4, B: 3, C: 2, D: 1, '×': 0, '-': 0 };

export function startPolling() {
  refreshTunnels(); setInterval(refreshTunnels, 2000);
  refresh(); setInterval(refresh, 2000);
  setTimeout(() => syncPlugins().catch(() => {}), 800);
  setTimeout(() => netCheck(false), 1500); setInterval(() => netCheck(false), 5 * 60000);
  checkVer(); setInterval(checkVer, 60000);
}
