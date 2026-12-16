<script setup>
// 一台设备的卡片：对方的桌面壁纸做封面（没有壁纸时是按系统画的底图），下面是名字、设备码、状态和操作。
// 双击卡片直接以办公模式连接。无线副屏、远程开机的设置不在网页端做（客户端里有）；已经设好远程开机的离线设备仍可以点“开机”。
// 只负责显示和把点击报给上层；连接、开机、收藏这些动作都在 DevicesTab 里做。
import { ref, computed, watch, onMounted, onBeforeUnmount } from 'vue';
import { NButton } from 'naive-ui';
import { fmtCode, ago } from '@/common/fmt';
import { st } from './sig';
import { osKind, OS_LABEL } from './icons';
import { wantWall, wallOf } from './walls';
import SvgIcon from './SvgIcon.vue';
import OsCover from '@/common/OsCover.vue';
import StateTag from '@/common/StateTag.vue';

const props = defineProps({ d: { type: Object, required: true }, waking: Boolean, tick: { type: Number, default: 0 } });
const emit = defineEmits(['connect', 'wake', 'fav', 'copy', 'pass', 'room']);
// 会议大屏（docs/meeting-room.md）：这台设备开着会议室模式时显示会议室名和它在干什么；主人和管理员能改设置
const room = computed(() => {
  const r = props.d.room;
  if (!r) return null;
  const what = !r.online ? '大屏离线' : r.busy === 'cast' ? '投屏中' : r.busy === 'meeting' ? '开会中' : '空闲';
  return { text: `会议室：${r.name} · ${what}`, busy: !!r.busy, edit: props.d.mine || props.d.admin, title: r.bookable === 'all' ? '所有账号都能预约' : '只有设备的主人能预约' };
});

const os = computed(() => osKind(props.d.platform));
const wall = computed(() => wallOf(props.d));
// 别人的设备：对方版本太旧就不支持凭密码访问
const blocked = computed(() => (props.d.online && (props.d.guestOk === false || props.d.gp === false) ? '对方的客户端版本太旧，请让对方先升级' : ''));
const owner = computed(() => (props.d.mine ? '' : props.d.admin ? '管理员可见' : props.d.tag || '别人的设备'));
// 组网：开着时显示虚拟 IP 和它开放的网段（协议 9.6）。只是显示：开放 / 关闭只能在那台设备自己的客户端或本机管理页里改
const mesh = computed(() => (props.d.netOn && props.d.vip ? '组网 ' + props.d.vip + ((props.d.subnets || []).length ? ' · 开放 ' + props.d.subnets.join('、') : '') : ''));
const net = computed(() => [props.d.lan, props.d.via ? '经 ' + props.d.via + ' 桥接' : '', mesh.value].filter(Boolean).join(' · '));
const when = computed(() => {
  void props.tick;                       // 每分钟由上层拨一下，“几分钟前”跟着走
  const d = props.d, out = [];
  if (!d.online && d.seen) out.push('上次在线 ' + ago(d.seen));
  if (d.last) out.push('上次连接 ' + ago(d.last));
  return out.join(' · ');
});
// 双击卡片（按钮以外的地方）：直接以办公模式连接
const quick = (e) => {
  if (props.d.self || !props.d.online || blocked.value || (e.target.closest && e.target.closest('button, a, .sel-text'))) return;
  emit('connect', 'office', false);
};

// 封面懒加载：卡片快滚到眼前了才去取壁纸
const root = ref(null), seen = ref(false);
let io = null;
onMounted(() => {
  if (!('IntersectionObserver' in window) || !root.value) { seen.value = true; return; }
  io = new IntersectionObserver((es) => { if (es.some((e) => e.isIntersecting)) { seen.value = true; io.disconnect(); io = null; } }, { rootMargin: '240px' });
  io.observe(root.value);
});
onBeforeUnmount(() => { if (io) io.disconnect(); clearInterval(wallT); });
// 封面读的是这个浏览器里的缓存（远控时对方直接发来的），每半分钟看一眼有没有新的
let wallT = null;
watch(seen, (v) => { if (!v) return; wantWall(props.d); wallT = setInterval(() => wantWall(props.d), 30000); }, { immediate: true });
</script>

<template>
  <article ref="root" class="dc" :class="{ off: !d.online, self: d.self }" @dblclick="quick">
    <div class="cover" :class="'os-' + os">
      <img v-if="wall" :src="wall" alt="" decoding="async" draggable="false">
      <os-cover v-else :os="os" />
      <div class="shade"></div>
      <state-tag class="state" :d="d" :self="d.self" />
      <button type="button" class="fav" :class="{ on: d.fav }" :title="d.fav ? '取消收藏' : '收藏'" :aria-label="d.fav ? '取消收藏' : '收藏'" :aria-pressed="d.fav" @click="emit('fav')"><svg-icon name="star" :size="17" /></button>
      <span class="os-badge" :title="OS_LABEL[os]"><svg-icon :name="os" :size="14" />{{ OS_LABEL[os] }}</span>
    </div>
    <div class="body">
      <div class="t1">
        <b class="ell" :title="d.remark && d.name && d.remark !== d.name ? d.title + '（设备名：' + d.name + '）' : d.title">{{ d.title }}</b>
        <span v-if="d.version" class="ver">v{{ d.version }}</span>
        <span v-if="owner" class="chip">{{ owner }}</span>
      </div>
      <div class="t2">
        <span class="mono sel-text" :title="d.fp ? '身份指纹 ' + d.fp : ''">{{ fmtCode(d.id) }}</span>
        <button type="button" class="cp" title="复制设备码" aria-label="复制设备码" @click="emit('copy')"><svg-icon name="copy" :size="13" /></button>
      </div>
      <div v-if="room" class="room" :title="room.title">
        <span class="chip" :class="{ busy: room.busy }">{{ room.text }}</span>
        <button v-if="room.edit" type="button" class="room-set" @click="emit('room')">设置</button>
      </div>
      <div class="meta" :title="[net, when].filter(Boolean).join(' · ')">
        <span v-if="net" class="mi"><svg-icon name="globe" :size="13" /><span class="ell">{{ net }}</span></span>
        <span v-if="when" class="mi"><svg-icon name="clock" :size="13" /><span class="ell">{{ when }}</span></span>
      </div>
      <div class="acts">
        <template v-if="d.self"><span class="note">这是你正在用的这台电脑，不能连接自己</span></template>
        <template v-else-if="d.online">
          <n-button class="go" type="primary" size="small" :disabled="!!blocked" :title="blocked || '办公：优先清晰度，文字锐利'" @click="emit('connect', 'office', false)"><template #icon><svg-icon name="office" :size="15" /></template>办公</n-button>
          <n-button size="small" :disabled="!!blocked" :title="blocked || '游戏：优先帧率'" @click="emit('connect', 'game', false)"><template #icon><svg-icon name="game" :size="15" /></template>游戏</n-button>
          <n-button size="small" :disabled="!!blocked" :title="blocked || '观看：只看画面，不发送键盘鼠标'" @click="emit('connect', 'office', true)"><template #icon><svg-icon name="eye" :size="15" /></template>观看</n-button>
        </template>
        <template v-else-if="d.wol">
          <n-button class="go" type="primary" ghost size="small" :loading="waking" :disabled="waking" :title="'让“' + d.wolRelay + '”代发开机信号（这台电脑要开启网络唤醒）'" @click="emit('wake')"><template #icon><svg-icon name="power" :size="15" /></template>远程开机</n-button>
        </template>
        <template v-else>
          <span class="note">设备离线</span>
        </template>
      </div>
    </div>
  </article>
</template>

<style scoped>
.room{display:flex;align-items:center;gap:8px;min-width:0}
.room .chip.busy{color:var(--warn,#d99a2b)}
.room-set{border:0;background:none;padding:0;color:var(--brand);cursor:pointer;font:inherit;font-size:12.5px}
.dc{display:flex;flex-direction:column;min-width:0;background:var(--card);border:1px solid var(--line);border-radius:var(--r);overflow:hidden;transition:transform .18s,border-color .18s,box-shadow .18s}
.dc:hover{transform:translateY(-2px);border-color:var(--brand-line);box-shadow:var(--shadow)}
.cover{position:relative;aspect-ratio:16/9;overflow:hidden;display:flex;align-items:center;justify-content:center;color:rgba(255,255,255,.34);background:#151a22}
/* 没有壁纸时的占位封面：同一套深色底，按系统换一抹光的颜色 */
.cover.os-windows{background:radial-gradient(120% 130% at 12% 0%,rgba(76,141,255,.32),transparent 58%),radial-gradient(90% 110% at 100% 100%,rgba(163,41,49,.28),transparent 62%),#131922}
.cover.os-macos{background:radial-gradient(120% 130% at 12% 0%,rgba(163,41,49,.42),transparent 58%),radial-gradient(90% 110% at 100% 100%,rgba(201,164,106,.24),transparent 62%),#17151a}
.cover.os-linux{background:radial-gradient(120% 130% at 12% 0%,rgba(201,164,106,.34),transparent 58%),radial-gradient(90% 110% at 100% 100%,rgba(47,179,68,.16),transparent 62%),#17181a}
.cover.os-pc{background:radial-gradient(120% 130% at 12% 0%,rgba(141,150,163,.3),transparent 58%),radial-gradient(90% 110% at 100% 100%,rgba(163,41,49,.24),transparent 62%),#151a22}
.cover img{position:absolute;inset:0;width:100%;height:100%;object-fit:cover;transition:transform .5s,filter .3s}
.dc:hover .cover img{transform:scale(1.04)}
.shade{position:absolute;inset:0;background:linear-gradient(180deg,rgba(0,0,0,.4) 0%,rgba(0,0,0,0) 34%,rgba(0,0,0,0) 62%,rgba(0,0,0,.42) 100%);pointer-events:none}
.cover .oscv{transition:transform .5s,filter .3s}
.dc:hover .cover .oscv{transform:scale(1.04)}
.dc.off .cover img,.dc.off .cover .oscv{filter:grayscale(.85) brightness(.55)}
.dc.off .cover{color:rgba(255,255,255,.2)}
/* 在线状态和直连 / 中继合在一起（StateTag），叠在封面左上角 */
.state{position:absolute;left:10px;top:10px}
.fav{position:absolute;right:8px;top:8px;width:30px;height:30px;border-radius:50%;border:0;display:flex;align-items:center;justify-content:center;background:rgba(10,12,16,.5);color:rgba(255,255,255,.82);cursor:pointer;opacity:0;transition:opacity .15s,background .15s,color .15s,transform .15s;backdrop-filter:blur(6px);-webkit-backdrop-filter:blur(6px)}
.dc:hover .fav,.fav.on,.fav:focus-visible{opacity:1}
.fav:hover{background:rgba(10,12,16,.75);transform:scale(1.08)}
.fav.on{color:#E8C98E}
.fav.on :deep(path){fill:currentColor}
@media (hover:none){.fav{opacity:1}}
.os-badge{position:absolute;right:10px;bottom:9px;display:inline-flex;align-items:center;gap:5px;color:rgba(255,255,255,.9);font-size:11.5px;text-shadow:0 1px 4px rgba(0,0,0,.6)}
.body{flex:1;display:flex;flex-direction:column;gap:6px;padding:14px 14px 12px;min-width:0}
.t1{display:flex;align-items:center;gap:8px;min-width:0}
.t1 b{font-size:15px;font-weight:600;flex:0 1 auto;min-width:3em}
.t1 .chip{display:block;flex:0 1 auto;min-width:36px;overflow:hidden;text-overflow:ellipsis}
.dc.off .t1 b{color:var(--muted)}
.t2{display:flex;align-items:center;gap:4px;font-size:13px;color:var(--muted);letter-spacing:.3px}
.cp{flex:none;display:inline-flex;align-items:center;justify-content:center;width:22px;height:22px;border:0;border-radius:6px;background:none;color:var(--faint);cursor:pointer;transition:background .15s,color .15s}
.cp:hover,.cp:focus-visible{background:var(--line);color:var(--fg)}
.ver{flex:none;font-size:11.5px;color:var(--gold);letter-spacing:0}
.meta{display:flex;align-items:center;gap:12px;min-height:18px;min-width:0;font-size:12px;color:var(--muted)}
.meta .mi{display:flex;align-items:center;gap:5px;min-width:0}
.meta .mi:first-child{flex:0 1 auto}
.meta .mi:last-child{flex:1 1 0}
.meta .ic{color:var(--faint)}
/* 三个按钮固定一行：办公占剩下的宽度，游戏 / 观看按内容宽；卡片再窄也不换行、不挤出卡片 */
.acts{margin-top:auto;padding-top:8px;display:flex;flex-wrap:nowrap;align-items:center;gap:7px;min-width:0}
.acts .go{flex:1 1 0;min-width:0}
.acts :deep(.n-button){flex:none;padding:0 10px}
.acts :deep(.n-button.go){flex:1 1 0;min-width:0}
.note{flex:1;min-width:0;font-size:12px;line-height:1.5;color:var(--faint)}
</style>
