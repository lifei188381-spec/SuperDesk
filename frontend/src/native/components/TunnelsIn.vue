<script setup>
// 经由本机的端口隧道：谁经这台电脑连到了内网的哪里、流量多少；以及最近结束的连接（被控端写的记录，每 2 秒刷新）
import { ref, computed, onMounted, onBeforeUnmount } from 'vue';
import { NCard, NTag, NEmpty } from 'naive-ui';
import { invoke } from '../store';
import { fmtBytes, ago } from '@/common/fmt';

const t = ref({ links: [], active: [], ended: [] });
const showEnded = ref(false);
let timer = 0;
async function load() { try { t.value = await invoke('tunnels_in'); } catch (e) {} }
onMounted(() => { load(); timer = setInterval(load, 2000); });
onBeforeUnmount(() => clearInterval(timer));
const busy = computed(() => t.value.links.length > 0 || t.value.active.length > 0);
const dur = (ms) => { const s = Math.max(0, Math.round(ms / 1000)); return s < 60 ? s + ' 秒' : s < 3600 ? Math.round(s / 60) + ' 分钟' : (s / 3600).toFixed(1) + ' 小时'; };
</script>

<template>
  <n-card title="经由本机的端口隧道" size="small">
    <template #header-extra><n-tag size="small" round :type="busy ? 'warning' : 'default'" :bordered="false">{{ busy ? '有人在用' : '空闲' }}</n-tag></template>
    <div v-if="t.links.length" class="sec">
      <div class="h">开着的隧道（谁接进来了）</div>
      <div v-for="l in t.links" :key="'l' + l.id" class="row"><b>{{ l.from }}</b><span class="muted">{{ l.via }} · 已接入 {{ dur(Date.now() - l.since) }}</span></div>
    </div>
    <div v-if="t.active.length" class="sec">
      <div class="h">正在转发的连接（流向哪里）</div>
      <div v-for="f in t.active" :key="'a' + f.id" class="row"><span><b>{{ f.from }}</b> → <code>{{ f.target }}</code></span><span class="muted">↑{{ fmtBytes(f.up) }} ↓{{ fmtBytes(f.down) }} · {{ dur(Date.now() - f.since) }}</span></div>
    </div>
    <n-empty v-if="!busy" size="small" description="现在没有人经这台电脑访问内网" style="margin:6px 0" />
    <div v-if="t.ended.length" class="sec">
      <a class="more" @click="showEnded = !showEnded">{{ showEnded ? '收起' : '最近结束的 ' + t.ended.length + ' 条连接' }}</a>
      <template v-if="showEnded">
        <div v-for="f in t.ended" :key="'e' + f.id" class="row"><span>{{ f.from }} → <code>{{ f.target }}</code></span><span class="muted">↑{{ fmtBytes(f.up) }} ↓{{ fmtBytes(f.down) }} · {{ ago(f.end) }}结束</span></div>
      </template>
    </div>
    <p class="muted tip">别人通过“端口隧道”经这台电脑访问它所在的内网时，会在这里列出。不想让人这么用，可以在“设置 → 端口隧道”里改成每次询问或禁止。</p>
  </n-card>
</template>

<style scoped>
.sec{margin:4px 0 10px}
.h{font-size:12px;color:var(--muted,#8b929c);margin-bottom:4px}
.row{display:flex;justify-content:space-between;gap:12px;padding:5px 0;border-bottom:1px solid var(--line,#2a2f37);font-size:13px}
.row:last-child{border-bottom:0}
.row code{font-size:12.5px}
.muted{color:var(--muted,#8b929c);font-size:12px;white-space:nowrap}
.more{cursor:pointer;font-size:12.5px;color:var(--accent,#4c8dff)}
.tip{margin:8px 0 0;white-space:normal}
</style>
