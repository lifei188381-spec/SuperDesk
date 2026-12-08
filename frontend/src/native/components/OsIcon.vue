<script setup>
// 按系统区分的彩色小图标（白底圆角，压在壁纸上也看得清）。认不出的系统不画
import { computed } from 'vue';
const props = defineProps({ platform: { type: String, default: '' }, size: { type: Number, default: 22 } });
const os = computed(() => ({ darwin: 'mac', macos: 'mac', win32: 'win', windows: 'win', linux: 'linux' })[props.platform] || '');
const label = computed(() => ({ mac: 'macOS', win: 'Windows', linux: 'Linux' })[os.value]);
</script>

<template>
  <span v-if="os" class="osi" :title="label" :aria-label="label" role="img" :style="{ width: size + 'px', height: size + 'px' }">
    <svg v-if="os === 'win'" viewBox="0 0 24 24" fill="#0078d4"><rect x="3" y="3" width="8.5" height="8.5"/><rect x="12.5" y="3" width="8.5" height="8.5"/><rect x="3" y="12.5" width="8.5" height="8.5"/><rect x="12.5" y="12.5" width="8.5" height="8.5"/></svg>
    <svg v-else-if="os === 'mac'" viewBox="0 0 24 24" fill="#1d1d1f"><path d="M12.152 6.896c-.948 0-2.415-1.078-3.96-1.04-2.04.027-3.91 1.183-4.961 3.014-2.117 3.675-.546 9.103 1.519 12.09 1.013 1.454 2.208 3.09 3.792 3.039 1.52-.065 2.09-.987 3.935-.987 1.831 0 2.35.987 3.96.948 1.637-.026 2.676-1.48 3.676-2.948 1.156-1.688 1.636-3.325 1.662-3.415-.039-.013-3.182-1.221-3.22-4.857-.026-3.04 2.48-4.494 2.597-4.559-1.429-2.09-3.623-2.324-4.39-2.376-2-.156-3.675 1.09-4.61 1.09zM15.53 3.83c.843-1.012 1.4-2.427 1.245-3.83-1.207.052-2.662.805-3.532 1.818-.78.896-1.454 2.338-1.273 3.714 1.338.104 2.715-.688 3.559-1.701"/></svg>
    <svg v-else viewBox="0 0 24 24"><ellipse cx="12" cy="12.5" rx="7" ry="9.5" fill="#222"/><ellipse cx="12" cy="14.8" rx="4.2" ry="6" fill="#fff"/><circle cx="9.8" cy="7" r="1.1" fill="#fff"/><circle cx="14.2" cy="7" r="1.1" fill="#fff"/><path d="M10.2 9h3.6L12 11.2z" fill="#f5a623"/><ellipse cx="8.3" cy="21.6" rx="2.7" ry="1.3" fill="#f5a623"/><ellipse cx="15.7" cy="21.6" rx="2.7" ry="1.3" fill="#f5a623"/></svg>
  </span>
</template>

<style scoped>
.osi{flex:none;display:inline-grid;place-items:center;background:#fff;border-radius:6px;box-shadow:0 1px 4px rgba(0,0,0,.3)}
.osi svg{width:68%;height:68%;display:block}
</style>
