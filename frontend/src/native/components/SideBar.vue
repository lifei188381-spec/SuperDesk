<script setup>
// 左侧栏：品牌 + 网络信号、导航（插件、管理两组按需出现）、底部账号区
import { computed } from 'vue';
import { NButton, NAvatar } from 'naive-ui';
import { st, loggedIn, isAdmin, hasPlugin, showPage, invoke, refreshTunnels } from '../store';
import { toast } from '@/common/theme';
import NetSignal from './NetSignal.vue';

const user = computed(() => (st.t && st.t.user) || {});
const acctText = computed(() => (st.t && st.t.state === 'online' ? `${user.value.name || ''}${isAdmin.value ? '（管理员）' : ''}` : '正在连接服务器…'));
const nav = computed(() => {
  const n = [{ k: 'home', t: '首页' }, { k: 'devices', t: '我的设备' }, { k: 'meet', t: '会议', badge: 'NEW' }, { k: 'net', t: '组网' }, { k: 'center', t: '服务中心' }, { k: 'settings', t: '设置' }];
  // 插件页：装了对应插件才出现
  if (hasPlugin('rdp')) n.push({ h: '插件' }, { k: 'rdp', t: '远程桌面' });
  return n;
});
async function logout() {
  try { await invoke('tunnel_logout'); } catch (e) { toast(e); }
  refreshTunnels();
}
</script>

<template>
  <aside class="side" data-tauri-drag-region>
    <div class="brand" data-tauri-drag-region>
      <svg class="logo" viewBox="0 0 96 96" aria-hidden="true"><rect width="96" height="96" rx="22" fill="#A32931"/><g transform="translate(48 48) scale(0.875) translate(-48 -48)"><path d="M48 48L48 14L22 40Z" fill="#FFFFFF"/><path d="M48 48L82 48L56 22Z" fill="#F2CFD2"/><path d="M48 48L48 82L74 56Z" fill="#FFFFFF"/><path d="M48 48L14 48L40 74Z" fill="#E8C98E"/></g></svg><span data-tauri-drag-region>SuperDesk</span>
      <net-signal />
    </div>
    <nav>
      <template v-for="(x, i) in nav" :key="x.k || 'h' + i">
        <h2 v-if="x.h">{{ x.h }}</h2>
        <a v-else :class="{ on: st.page === x.k }" @click="showPage(x.k)"><span>{{ x.t }}</span><span v-if="x.badge" class="new-tag">{{ x.badge }}</span></a>
      </template>
    </nav>
    <div class="acct">
      <div v-if="loggedIn" class="who">
        <n-avatar round :size="30" class="av" @click="showPage('center')">{{ (user.name || '?').slice(0, 1).toUpperCase() }}</n-avatar>
        <div style="min-width:0">
          <div class="nm" title="服务中心" @click="showPage('center')">{{ acctText }}</div>
          <a class="out" @click="logout">退出登录</a>
        </div>
      </div>
      <n-button v-else type="primary" block @click="st.loginOpen = true">登录 / 注册</n-button>
    </div>
  </aside>
</template>

<style scoped>
.side{width:200px;flex:none;border-right:1px solid var(--line);display:flex;flex-direction:column;padding:14px 10px 12px;background:var(--card)}
.mac .side{padding-top:42px}
.brand{display:flex;align-items:center;gap:8px;font-weight:700;font-size:15px;padding:2px 8px 12px}
.logo{width:22px;height:22px;display:inline-block;flex:none}
nav h2{font-size:11.5px;font-weight:600;color:var(--muted);margin:14px 10px 4px;letter-spacing:.5px}
nav a{display:flex;align-items:center;gap:8px;padding:8px 12px;border-radius:8px;cursor:pointer;color:var(--fg);font-size:13.5px;margin-bottom:2px;transition:background .15s}
nav a:hover{background:var(--hover)}
nav a.on{background:rgba(163,41,49,.16);color:#E0777C;font-weight:600}
.new-tag{margin-left:auto;padding:1px 6px;border-radius:999px;background:linear-gradient(135deg,#c2343d,#e2525b);color:#fff;font-size:10px;font-weight:700;line-height:1.4;letter-spacing:.04em}
.acct{margin-top:auto;border-top:1px solid var(--line);padding:12px 6px 0;font-size:12.5px}
.who{display:flex;align-items:center;gap:9px}
.av{background:rgba(163,41,49,.18);color:#E0777C;font-weight:700;flex:none}
.av,.nm{cursor:pointer}
.nm{font-weight:600;color:var(--fg);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.out{color:var(--muted);text-decoration:underline;cursor:pointer;font-size:12px}
.out:hover{color:var(--fg)}
/* 窄窗口：收成底部一排页签（品牌和网络详情让位，账号只留头像 + 退出） */
@media(max-width:720px){
  .side,.mac .side{order:2;width:auto;flex-direction:row;align-items:stretch;gap:4px;border-right:0;border-top:1px solid var(--line);padding:5px 8px calc(5px + env(safe-area-inset-bottom))}
  .brand{display:none}
  nav{flex:1;min-width:0;display:flex;gap:2px;overflow-x:auto}
  nav h2{display:none}
  nav a{flex:1 0 auto;justify-content:center;margin:0;padding:9px 10px;white-space:nowrap}
  .acct{margin:0;border-top:0;padding:0 2px;display:flex;align-items:center;flex:none}
  .who{gap:6px}
  .nm{display:none}
  .out{white-space:nowrap}
  .acct :deep(.n-button){width:auto}
}
</style>
