<script setup>
// 用户与设备（管理员）：账号、邀请码、设备归属、操作记录
import { onMounted } from 'vue';
import { call } from '../store';
import AdminPanel from '@/common/AdminPanel.vue';

// 原生端经 server_call 转给服务器；网页控制台用同一个面板，只是换成自己的 WebSocket
const api = (msg) => call(msg);
</script>

<template>
  <section class="page wide"><admin-panel :call="api" /></section>
</template>
