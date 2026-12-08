<script setup>
// 设备没有壁纸时的底图：按系统各画一张（自己画的，风格上像那个系统，不是它们的原图——原图有版权，不能打进来）。
// 铺满父元素、居中裁切。网页控制台的设备卡片和客户端的预览区共用。
// 渐变的 id 是写死的：一页上有很多张同样的图，定义完全相同，重名没关系。
import { computed } from 'vue';
const props = defineProps({ os: { type: String, default: '' } });
const kind = computed(() => {
  const s = String(props.os || '').toLowerCase();
  return /darwin|mac/.test(s) ? 'mac' : /win/.test(s) ? 'win' : /linux/.test(s) ? 'linux' : 'pc';   // 先认 Mac：darwin 里也有 win
});
</script>

<template>
  <svg class="oscv" viewBox="0 0 640 360" preserveAspectRatio="xMidYMid slice" aria-hidden="true">
    <!-- Windows：深蓝底，右下角一层层卷起来的蓝色光带 -->
    <template v-if="kind === 'win'">
      <defs>
        <linearGradient id="sdcv-w0" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#020a22"/><stop offset=".6" stop-color="#062a78"/><stop offset="1" stop-color="#0b47b8"/></linearGradient>
        <linearGradient id="sdcv-w1" x1="0" y1="1" x2="1" y2="0"><stop offset="0" stop-color="#0d4fd6"/><stop offset=".55" stop-color="#2f8cff"/><stop offset="1" stop-color="#a6dcff"/></linearGradient>
        <linearGradient id="sdcv-w2" x1="1" y1="1" x2="0" y2="0"><stop offset="0" stop-color="#1c6dff"/><stop offset="1" stop-color="#1c6dff" stop-opacity="0"/></linearGradient>
      </defs>
      <rect width="640" height="360" fill="url(#sdcv-w0)"/>
      <path d="M-40 380C40 230 190 200 330 380Z" fill="url(#sdcv-w2)" opacity=".35"/>
      <path d="M680 10C500 30 360 170 250 380H680Z" fill="url(#sdcv-w1)" opacity=".38"/>
      <path d="M680 80C530 100 420 210 340 380H680Z" fill="url(#sdcv-w1)" opacity=".5"/>
      <path d="M680 150C570 170 490 250 430 380H680Z" fill="url(#sdcv-w1)" opacity=".65"/>
      <path d="M680 220C610 235 560 290 520 380H680Z" fill="url(#sdcv-w1)" opacity=".85"/>
    </template>
    <!-- macOS：靛紫的天，下面几层紫、粉、橙、金的色带 -->
    <template v-else-if="kind === 'mac'">
      <defs>
        <linearGradient id="sdcv-m0" x1="0" y1="0" x2=".6" y2="1"><stop offset="0" stop-color="#170c44"/><stop offset="1" stop-color="#4b2196"/></linearGradient>
        <linearGradient id="sdcv-m1" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="#5a27b0"/><stop offset="1" stop-color="#8a35c4"/></linearGradient>
        <linearGradient id="sdcv-m2" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="#b0389e"/><stop offset="1" stop-color="#dd4d82"/></linearGradient>
        <linearGradient id="sdcv-m3" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="#ee6a4c"/><stop offset="1" stop-color="#f59342"/></linearGradient>
        <linearGradient id="sdcv-m4" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="#f7b456"/><stop offset="1" stop-color="#fbd98a"/></linearGradient>
      </defs>
      <rect width="640" height="360" fill="url(#sdcv-m0)"/>
      <path d="M0 150C130 80 290 220 450 130S640 100 640 100V360H0Z" fill="url(#sdcv-m1)"/>
      <path d="M0 205C150 140 310 285 470 195S640 175 640 175V360H0Z" fill="url(#sdcv-m2)"/>
      <path d="M0 262C160 205 320 335 490 255S640 240 640 240V360H0Z" fill="url(#sdcv-m3)"/>
      <path d="M0 318C170 280 330 362 510 305S640 300 640 300V360H0Z" fill="url(#sdcv-m4)"/>
    </template>
    <!-- Linux：炭灰底，橙色的几何山形和一轮太阳 -->
    <template v-else-if="kind === 'linux'">
      <defs>
        <linearGradient id="sdcv-l0" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#15171c"/><stop offset="1" stop-color="#2a2f39"/></linearGradient>
      </defs>
      <rect width="640" height="360" fill="url(#sdcv-l0)"/>
      <circle cx="486" cy="96" r="34" fill="#f6c56b"/>
      <path d="M150 360 400 110 650 360Z" fill="#f2a33a" opacity=".6"/>
      <path d="M-20 360 210 160 380 360Z" fill="#e9872b"/>
      <path d="M210 160 260 360H380Z" fill="#c9661c"/>
      <path d="M400 360 560 215 680 330V360Z" fill="#c9551c" opacity=".9"/>
    </template>
    <!-- 认不出的系统：灰蓝底，同样的光带 -->
    <template v-else>
      <defs>
        <linearGradient id="sdcv-p0" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#14181f"/><stop offset="1" stop-color="#36404f"/></linearGradient>
        <linearGradient id="sdcv-p1" x1="0" y1="1" x2="1" y2="0"><stop offset="0" stop-color="#4a5566"/><stop offset="1" stop-color="#aab4c2"/></linearGradient>
      </defs>
      <rect width="640" height="360" fill="url(#sdcv-p0)"/>
      <path d="M680 60C520 80 400 200 310 380H680Z" fill="url(#sdcv-p1)" opacity=".3"/>
      <path d="M680 150C570 170 490 250 430 380H680Z" fill="url(#sdcv-p1)" opacity=".45"/>
    </template>
  </svg>
</template>

<style scoped>
.oscv{position:absolute;inset:0;width:100%;height:100%;display:block}
</style>
