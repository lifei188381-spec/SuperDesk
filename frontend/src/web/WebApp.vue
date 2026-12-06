<script setup>
// 网页控制台外壳：登录页，或者 左侧栏（桌面）/ 顶栏 + 底部标签栏（手机） + 当前页。
// 页面记在地址的 # 后面（浏览器前进后退可用）和 localStorage 的 sd_console_tab 里（下次进来还在这一页）。
// 管理页、诊断页只有管理员用得到，单独分包、用到才加载。
import { reactive, computed, onMounted, onBeforeUnmount, watch, defineAsyncComponent, h } from 'vue';
import { NConfigProvider, NGlobalStyle, NSpin, NButton } from 'naive-ui';
import { themeState, setTheme, isDark } from '@/common/theme';
import { providerProps } from './ui';
import { st, isAdmin, connect, wake, logout, api, takeFlash, tele } from './sig';
import SvgIcon from './SvgIcon.vue';
import LoginView from './LoginView.vue';
import DevicesTab from './DevicesTab.vue';
import SshTab from './SshTab.vue';
import AccountTab from './AccountTab.vue';

const PageLoading = { render: () => h('div', { class: 'page' }, h('div', { class: 'empty' }, [h(NSpin, { size: 'medium' }), h('p', '正在加载…')])) };
const PageError = {
  render: () => h('div', { class: 'page' }, h('div', { class: 'empty' }, [
    h('h3', '这一页没加载出来'),
    h('p', '多半是服务器刚更新了网页，旧的文件已经不在了。刷新一下就好。'),
    h('div', { class: 'empty-a' }, h(NButton, { type: 'primary', onClick: () => location.reload() }, () => '刷新页面')),
  ])),
};
const lazy = (loader) => defineAsyncComponent({ loader, loadingComponent: PageLoading, errorComponent: PageError, delay: 120, onError: (e, retry, fail) => { tele.warn('ui.chunk.fail', { msg: String((e && e.message) || e) }); fail(); } });
const AdminTab = lazy(() => import('./AdminTab.vue'));
const DiagTab = lazy(() => import('./DiagTab.vue'));

const ICON = api('icon.svg'), HOME = api('?home'), EXT_WAIT_URL = api('remote.html?ext=wait');
const NAV = [
  { k: 'devices', t: '设备', icon: 'devices' },
  { k: 'ssh', t: 'SSH', icon: 'ssh' },
  { k: 'account', t: '账号', icon: 'account' },
  { k: 'admin', t: '管理', icon: 'admin', admin: true },
  { k: 'diag', t: '诊断', icon: 'diag', admin: true },
];
const known = (k) => NAV.some((n) => n.k === k);
const lsTab = () => { try { return localStorage.getItem('sd_console_tab') || ''; } catch (e) { return ''; } };

// ---------- 当前页：#页名 或 #页名/子页 ----------
const route = reactive({ k: 'devices', sub: '' });
function readHash(first) {
  const [k, ...rest] = location.hash.replace(/^#\/?/, '').split('/');
  if (known(k)) { route.k = k; route.sub = rest.join('/'); }
  else {
    // 地址里没写页面：回到上次停留的那一页，并把它补进地址（不多占一条历史记录）
    const saved = lsTab();
    route.k = first && known(saved) ? saved : 'devices'; route.sub = '';
    try { history.replaceState(null, '', location.pathname + location.search + '#' + route.k); } catch (e) {}
  }
  try { localStorage.setItem('sd_console_tab', route.k); } catch (e) {}
}
const onHash = () => readHash(false);
function go(k, sub) { location.hash = '#' + k + (sub ? '/' + sub : ''); }
// 管理员才有的页面：账号信息还没到时先等着，到了发现不是管理员就回设备页
const view = computed(() => {
  const n = NAV.find((x) => x.k === route.k);
  if (n && n.admin && !isAdmin.value) return st.user ? 'devices' : 'wait';
  return route.k;
});
const nav = computed(() => NAV.filter((n) => !n.admin || isAdmin.value));
const navMain = computed(() => nav.value.filter((n) => !n.admin));
const navAdmin = computed(() => nav.value.filter((n) => n.admin));
watch(view, (v) => {
  const n = NAV.find((x) => x.k === v);
  document.title = (n ? n.t + ' · ' : '') + 'SuperDesk';
  if (v !== 'wait') tele.log('ui.nav', { tab: v });
  window.scrollTo(0, 0);
}, { immediate: true });

// 手机浏览器的地址栏 / 状态栏颜色跟着深浅主题走
watch(isDark, (d) => { try { const m = document.querySelector('meta[name="theme-color"]'); if (m) m.setAttribute('content', d ? '#0e1116' : '#f3f5f8'); } catch (e) {} }, { immediate: true });

const THEMES = [['dark', 'moon', '深色'], ['light', 'sun', '浅色'], ['system', 'auto', '跟随系统']];
const initial = computed(() => ((st.user && st.user.name) || '?').slice(0, 1).toUpperCase());
const host = location.host;

// 回到这个页面时：看看远控舞台有没有留话，信令断了的话马上重连
const onShow = () => { if (document.visibilityState !== 'hidden') { takeFlash(); wake(); } };
onMounted(() => {
  readHash(true);
  window.addEventListener('hashchange', onHash);
  window.addEventListener('pageshow', onShow);
  window.addEventListener('focus', onShow);
  window.addEventListener('online', onShow);
  document.addEventListener('visibilitychange', onShow);
  if (st.token) connect();
  takeFlash();
});
onBeforeUnmount(() => {
  window.removeEventListener('hashchange', onHash);
  window.removeEventListener('pageshow', onShow);
  window.removeEventListener('focus', onShow);
  window.removeEventListener('online', onShow);
  document.removeEventListener('visibilitychange', onShow);
});
</script>

<template>
  <n-config-provider v-bind="providerProps">
    <n-global-style />
    <login-view v-if="!st.token" />
    <div v-else class="shell">
      <!-- 桌面：左侧栏 -->
      <aside class="side">
        <a class="brand" :href="HOME" title="SuperDesk 主页"><img :src="ICON" alt=""><span>SuperDesk</span><small>控制台</small></a>
        <nav class="nav" aria-label="页面">
          <a v-for="n in navMain" :key="n.k" :href="'#' + n.k" :class="{ on: view === n.k }" :aria-current="view === n.k ? 'page' : undefined"><svg-icon :name="n.icon" :size="19" />{{ n.t }}</a>
          <a :href="EXT_WAIT_URL" title="把当前设备当作主电脑的无线副屏"><svg-icon name="vdisplay" :size="19" />作为副屏使用</a>
          <template v-if="navAdmin.length">
            <div class="nav-h">管理员</div>
            <a v-for="n in navAdmin" :key="n.k" :href="'#' + n.k" :class="{ on: view === n.k }" :aria-current="view === n.k ? 'page' : undefined"><svg-icon :name="n.icon" :size="19" />{{ n.t }}</a>
          </template>
        </nav>
        <div class="side-foot">
          <div class="srv" :title="st.online ? '信令已连接：设备列表会实时更新' : '正在连接服务器，连上之前列表不会更新'">
            <span class="dot" :class="st.online ? 'on' : 'wait'"></span>
            <div style="min-width:0"><b>{{ st.online ? '已连接服务器' : '正在连接服务器…' }}</b><span>{{ host }}</span></div>
          </div>
          <a class="who" href="#account" title="账号">
            <span class="avatar">{{ initial }}</span>
            <span class="who-t"><b>{{ st.user ? st.user.name : '…' }}</b><span>{{ st.user ? (isAdmin ? '管理员' : '普通用户') : '正在登录' }}</span></span>
          </a>
          <div class="side-row">
            <div class="seg" role="group" aria-label="主题">
              <button v-for="t in THEMES" :key="t[0]" type="button" :class="{ on: themeState.mode === t[0] }" :title="t[2]" :aria-label="t[2]" :aria-pressed="themeState.mode === t[0]" @click="setTheme(t[0])"><svg-icon :name="t[1]" :size="15" /></button>
            </div>
            <span class="grow"></span>
            <button type="button" class="icon-btn" title="退出登录" @click="logout()"><svg-icon name="logout" :size="16" />退出</button>
          </div>
        </div>
      </aside>

      <div class="main">
        <!-- 手机：顶部品牌条 -->
        <header class="mtop">
          <a class="brand" :href="HOME"><img :src="ICON" alt=""><span>SuperDesk</span></a>
          <a :href="EXT_WAIT_URL" class="mtop-r" style="color:var(--brand-fg)"><svg-icon name="vdisplay" :size="15" /><span>作为副屏</span></a>
          <a class="mtop-r" href="#account"><span class="dot" :class="st.online ? 'on' : 'wait'"></span><span>{{ st.user ? st.user.name : '正在连接…' }}</span></a>
        </header>
        <devices-tab v-if="view === 'devices'" />
        <ssh-tab v-else-if="view === 'ssh'" />
        <account-tab v-else-if="view === 'account'" />
        <admin-tab v-else-if="view === 'admin'" />
        <diag-tab v-else-if="view === 'diag'" :sub="route.sub" @nav="go('diag', $event)" />
        <div v-else class="page"><div class="empty"><n-spin size="medium" /><p>正在连接服务器…</p></div></div>
        <!-- 手机：底部标签栏 -->
        <nav class="mtab" aria-label="页面">
          <a v-for="n in nav" :key="n.k" :href="'#' + n.k" :class="{ on: view === n.k }" :aria-current="view === n.k ? 'page' : undefined"><svg-icon :name="n.icon" :size="22" /><span>{{ n.t }}</span></a>
        </nav>
      </div>
    </div>
  </n-config-provider>
</template>
