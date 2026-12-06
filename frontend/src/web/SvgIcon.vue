<script setup>
// 内联 SVG 图标。路径全部来自 icons.js 里写死的常量，不含用户数据，所以这里可以用 v-html
import { ICONS } from './icons';
defineProps({ name: { type: String, required: true }, size: { type: [Number, String], default: 18 } });
</script>

<template>
  <svg class="ic" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false" v-html="ICONS[name] || ''"></svg>
</template>
