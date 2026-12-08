<script setup>
// 原生主窗口：左侧栏（品牌 + 网络信号 + 导航 + 账号）、右侧页头 + 页面
import { onMounted, computed } from 'vue';
import { NConfigProvider, NScrollbar, NGlobalStyle } from 'naive-ui';
import { providerProps } from '@/common/theme';
import { st, PAGES, showPage, startPolling } from './store';
import SideBar from './components/SideBar.vue';
import LoginDialog from './components/LoginDialog.vue';
import DeviceDialog from './components/DeviceDialog.vue';
import PassDialog from './components/PassDialog.vue';
import HomePage from './pages/HomePage.vue';
import DevicesPage from './pages/DevicesPage.vue';
import SettingsPage from './pages/SettingsPage.vue';
import AdminPage from './pages/AdminPage.vue';
import RdpPage from './pages/RdpPage.vue';
import NetPage from './pages/NetPage.vue';
import CenterPage from './pages/CenterPage.vue';

const mac = /Mac/.test(navigator.userAgent);
const verText = computed(() => (st.s ? '版本 ' + st.s.version : ''));
const updText = computed(() => {
  const v = st.latest;
  if (!v) return '';
  return v.newer ? `· 发现新版本 ${v.version}，正在自动升级（远控中会等会话结束）` : '· 已是最新';
});

onMounted(() => {
  startPolling();
  // 启动页可由 --page 指定（home / devices / settings / admin）；home~ 表示顺便钉住网络详情（截图自检用）
  const p = location.hash.slice(1).replace('~', '');
  showPage(PAGES[p] ? p : 'home');
  if (location.hash === '#home~') st.net.pinned = true;
  document.addEventListener('contextmenu', (e) => e.preventDefault());
});
</script>

<template>
  <n-config-provider v-bind="providerProps" class="app" :class="{ mac }">
    <n-global-style />
    <side-bar />
    <div class="right">
      <header class="topbar" data-tauri-drag-region>
        <b data-tauri-drag-region>{{ PAGES[st.page] }}</b>
        <span class="grow" data-tauri-drag-region></span>
        <span class="v">{{ verText }}</span>
        <span class="v" :class="{ new: st.latest && st.latest.newer }">{{ updText }}</span>
      </header>
      <div v-if="st.page === 'devices'" class="main fixed"><devices-page /></div>
      <n-scrollbar v-else class="main-scroll">
        <main class="main">
          <home-page v-if="st.page === 'home'" />
          <net-page v-else-if="st.page === 'net'" />
          <center-page v-else-if="st.page === 'center'" />
          <settings-page v-else-if="st.page === 'settings'" />
          <admin-page v-else-if="st.page === 'admin'" />
          <rdp-page v-else-if="st.page === 'rdp'" />
        </main>
      </n-scrollbar>
    </div>
    <login-dialog />
    <device-dialog />
    <pass-dialog />
  </n-config-provider>
</template>
