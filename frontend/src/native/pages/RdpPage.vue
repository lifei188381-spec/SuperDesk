<script setup>
// 远程桌面插件自己的页面：自由输入地址连接；经隧道的 RDP、最近连过的地址
import { ref, computed } from 'vue';
import { NCard, NButton, NInput } from 'naive-ui';
import { st, invoke } from '../store';
import { ago, lsGet, lsSet } from '@/common/fmt';

const addr = ref(''), name = ref(''), msg = ref('');
const recent = ref(lsGet('rdp_recent', []));
// 指向 3389 的隧道：直接点开，走的是本机的隧道端口
const viaTn = computed(() => (st.t ? st.t.tunnels : []).filter((x) => x.kind !== 'socks' && String(x.target).endsWith(':3389')));
async function open(target, title, remember) {
  msg.value = '';
  try {
    await invoke('plugin_open', { id: 'rdp', target, title: title || null });
    if (remember) {
      const list = lsGet('rdp_recent', []).filter((x) => x.addr !== target);
      list.unshift({ addr: target, name: title || '', at: Date.now() });
      lsSet('rdp_recent', list.slice(0, 12)); recent.value = list.slice(0, 12);
    }
  } catch (e) { msg.value = String(e); }
}
function go() { const a = addr.value.trim(); if (!a) { msg.value = '请输入地址'; return; } open(a, name.value.trim(), true); }
function clear() { localStorage.removeItem('rdp_recent'); recent.value = []; }
</script>

<template>
  <section class="page">
    <n-card title="连接远程桌面（RDP）">
      <div class="row" style="flex-wrap:wrap">
        <n-input v-model:value="addr" class="addr" size="large" placeholder="地址，例如 192.168.1.50 或 192.168.1.50:3389" :input-props="{ spellcheck: false, autocapitalize: 'off' }" style="flex:1;min-width:260px" @keydown.enter="go" />
        <n-input v-model:value="name" size="large" placeholder="备注名（可不填）" :maxlength="30" style="flex:0 1 220px;min-width:140px" @keydown.enter="go" />
        <n-button type="primary" size="large" @click="go">连接</n-button>
      </div>
      <p class="err">{{ msg }}</p>
      <div class="muted">这一页用的是 RDP 插件，在 SuperDesk 自己的窗口里打开（“我的设备”里隧道卡片上的“打开”走的是系统的远程桌面程序）。对较老的 Windows 兼容还不完善。<br>这里填的是这台电脑自己能直接连到的地址（同一个局域网里的机器，或有公网地址的机器）。要连对方内网里的机器，在“我的设备”里给对应设备加一条指向它 3389 端口的隧道，下面会自动列出来。</div>
    </n-card>
    <div v-if="viaTn.length">
      <div class="sec">经隧道（对方内网里的远程桌面）</div>
      <div class="recent">
        <div v-for="x in viaTn" :key="x.id" class="rc" title="点击连接" @click="open('127.0.0.1:' + x.localPort, (x.name || x.target) + ' · ' + x.deviceName, false)">
          <div class="os">RDP<i :class="{ on: x.online }"></i></div>
          <div class="rb"><b>{{ x.name || x.target }}</b><small>{{ x.deviceName }} · {{ x.target }}</small></div>
        </div>
      </div>
    </div>
    <div v-if="recent.length">
      <div class="sec">最近连过的地址<span class="grow"></span><n-button text size="small" @click="clear">清空</n-button></div>
      <div class="recent">
        <div v-for="x in recent" :key="x.addr" class="rc" title="点击连接" @click="open(x.addr, x.name, true)">
          <div class="os">RDP</div>
          <div class="rb"><b>{{ x.name || x.addr }}</b><small>{{ x.name ? x.addr + ' · ' + ago(x.at) : ago(x.at) }}</small></div>
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped>
.addr :deep(input){font:600 17px var(--mono)}
</style>
