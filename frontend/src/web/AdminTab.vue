<script setup>
// 管理（管理员）：与原生端“用户与设备”同一个面板（common/AdminPanel.vue，原样使用），请求经网页自己的 WebSocket 发给服务器。
// 这一页单独分包，管理员点进来才加载。
import { call } from './sig';
import AdminPanel from '@/common/AdminPanel.vue';
import PlansAdmin from './PlansAdmin.vue';
</script>

<template>
  <div class="page wide-tables">
    <header class="ph">
      <div class="ph-t">
        <h1>管理</h1>
        <p>这台服务器上的账号、邀请码、设备归属和操作记录；档位、兑换码和平台流量在下面。</p>
      </div>
    </header>
    <admin-panel :call="call" />
    <plans-admin />
  </div>
</template>
