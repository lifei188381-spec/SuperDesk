<script setup>
import { ref, reactive, computed, onMounted, onBeforeUnmount } from 'vue';

const invoke = (cmd, args) => window.__TAURI__?.core?.invoke(cmd, args);
const listen = (ev, fn) => window.__TAURI__?.event?.listen(ev, fn);

const IC = {
  mic: '<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/>',
  micOff: '<path d="M9 9v2a3 3 0 0 0 4.6 2.5M15 10.5V6a3 3 0 0 0-5.7-1.3M5 11a7 7 0 0 0 11 5.7M19 11a7 7 0 0 1-.5 2.6M12 18v3M4 4l16 16"/>',
  cam: '<rect x="3" y="6" width="12" height="12" rx="2"/><path d="M15 10.5l6-3.5v10l-6-3.5"/>',
  camOff: '<path d="M10 6h3a2 2 0 0 1 2 2v3l6-4v10l-3.5-2.3M15 15v1a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2M4 4l16 16"/>',
  pen: '<path d="M12 20h9M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z"/>',
  chat: '<path d="M4 5h16a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1h-8l-5 4v-4H4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z"/>',
  shield: '<path d="M12 3l7 3v5c0 4.5-3 8.2-7 10-4-1.8-7-5.5-7-10V6z"/>',
  expand: '<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/>',
  stop: '<rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor"/>',
  grip: '<circle cx="9" cy="7" r="1.3" fill="currentColor"/><circle cx="15" cy="7" r="1.3" fill="currentColor"/><circle cx="9" cy="12" r="1.3" fill="currentColor"/><circle cx="15" cy="12" r="1.3" fill="currentColor"/><circle cx="9" cy="17" r="1.3" fill="currentColor"/><circle cx="15" cy="17" r="1.3" fill="currentColor"/>',
};

const st = reactive({
  elapsed: '00:00',
  speaker: '',
  mic: false,
  cam: false,
  unread: 0,
  chatVisible: true,
  isMod: false,
  wbMode: 'off',
  wbAllowAll: true,
  wbBaked: true,
  annotateDraw: false,
  shareCtl: false,
  allowUnmute: true,
  locked: false,
  waiting: [],
  hands: [],
  theme: 'auto',
});

// 系统明暗主题监听
const sysDark = ref(window.matchMedia?.('(prefers-color-scheme: dark)').matches ?? true);
const isDark = computed(() => st.theme === 'dark' || (st.theme === 'auto' && sysDark.value));

// 一级(false) ↔ 二级(true) + 子菜单锁定 + 左右锚定方向
const expanded = ref(false);
const anchorRight = ref(true);
const popover = ref(''); // '' | 'perm' | 'annotate'
let enterTimer = 0;
let leaveTimer = 0;
let shrinkTimer = 0;
let dragging = false;

const badgeCount = computed(() => (st.unread || 0) + (st.isMod ? (st.waiting?.length || 0) + (st.hands?.length || 0) : 0));
const permBadge = computed(() => (st.isMod ? (st.waiting?.length || 0) + (st.hands?.length || 0) : 0));
const speakerLabel = computed(() => st.speaker || '共享中');

function applyState(s) {
  if (!s || typeof s !== 'object') return;
  Object.assign(st, s);
}

async function resizeWin(w, h) {
  try {
    const right = await invoke('meet_float_resize', { width: w, height: h });
    if (typeof right === 'boolean') anchorRight.value = right;
  } catch {}
}

function onPointerEnter() {
  clearTimeout(leaveTimer);
  clearTimeout(shrinkTimer);
  if (expanded.value || dragging) return;
  enterTimer = setTimeout(async () => {
    await resizeWin(576, 56);
    requestAnimationFrame(() => { expanded.value = true; });
  }, 120);
}

function onPointerLeave() {
  clearTimeout(enterTimer);
  if (popover.value || dragging) return;
  leaveTimer = setTimeout(() => {
    expanded.value = false;
    shrinkTimer = setTimeout(() => {
      if (!expanded.value && !popover.value) resizeWin(252, 52);
    }, 240);
  }, 340);
}

async function togglePopover(name) {
  if (popover.value === name) {
    popover.value = '';
    await resizeWin(576, 56);
  } else {
    popover.value = name;
    expanded.value = true;
    await resizeWin(576, 268);
  }
}

async function closePopover() {
  if (!popover.value) return;
  popover.value = '';
  await resizeWin(576, 56);
}

function act(type, extra = {}) {
  invoke('meet_float_action', { action: { type, ...extra } });
}

function onDragStart(e) {
  if (e.button !== 0) return;
  if (e.target.closest('button, input, .pop')) return;
  dragging = true;
  clearTimeout(enterTimer);
  clearTimeout(leaveTimer);
  try {
    window.__TAURI__?.window?.getCurrentWindow()?.startDragging();
  } finally {
    setTimeout(() => { dragging = false; }, 200);
  }
}

let unlisten = null;
let mq = null;
const onMq = (e) => { sysDark.value = e.matches; };

onMounted(async () => {
  mq = window.matchMedia?.('(prefers-color-scheme: dark)');
  mq?.addEventListener?.('change', onMq);
  try {
    const cur = await invoke('meet_float_get_state');
    applyState(cur);
  } catch {}
  unlisten = await listen('meet-float-state', (ev) => applyState(ev.payload));
});

onBeforeUnmount(() => {
  clearTimeout(enterTimer);
  clearTimeout(leaveTimer);
  clearTimeout(shrinkTimer);
  mq?.removeEventListener?.('change', onMq);
  if (typeof unlisten === 'function') unlisten();
});
</script>

<template>
  <div
    class="wrap"
    :class="{ dark: isDark, light: !isDark, 'anchor-r': anchorRight, 'anchor-l': !anchorRight }"
    @pointerenter="onPointerEnter"
    @pointerleave="onPointerLeave"
  >
    <div class="pill" :class="{ expanded }" @pointerdown="onDragStart">
      <!-- 左侧始终显示的一级核心信息：红点 + 时长 + 发言人 -->
      <div class="core">
        <span class="grip" title="拖动悬浮窗"><svg viewBox="0 0 24 24" v-html="IC.grip"></svg></span>
        <span class="dot" title="正在共享屏幕"></span>
        <span class="time">{{ st.elapsed }}</span>
        <span class="sep"></span>
        <span class="spk" :class="{ active: !!st.speaker }" :title="speakerLabel">
          <i v-if="st.speaker" class="wave"><span></span><span></span><span></span></i>
          <b class="spk-t">{{ speakerLabel }}</b>
        </span>
        <!-- 仅一级收起时展示的极简状态提醒 -->
        <span v-if="!expanded && !st.mic" class="mini-mute" title="麦克风已静音">
          <svg viewBox="0 0 24 24" v-html="IC.micOff"></svg>
        </span>
        <span v-if="!expanded && badgeCount > 0" class="mini-bdg">{{ badgeCount > 99 ? '99+' : badgeCount }}</span>
      </div>

      <!-- 二级平滑展开的快捷工具栏 -->
      <div class="tools" :class="{ show: expanded }">
        <span class="vdiv"></span>
        <button class="tbtn" :class="{ off: !st.mic }" :title="st.mic ? '静音' : '解除静音'" @click.stop="act('toggleMic')">
          <svg viewBox="0 0 24 24" v-html="st.mic ? IC.mic : IC.micOff"></svg>
        </button>
        <button class="tbtn" :class="{ on: st.cam }" :title="st.cam ? '关闭摄像头' : '开启摄像头'" @click.stop="act('toggleCam')">
          <svg viewBox="0 0 24 24" v-html="st.cam ? IC.cam : IC.camOff"></svg>
        </button>
        <button class="tbtn" :class="{ on: st.wbMode === 'annotate' || popover === 'annotate' }" title="桌面批注与录制设置" @click.stop="togglePopover('annotate')">
          <svg viewBox="0 0 24 24" v-html="IC.pen"></svg>
        </button>
        <button class="tbtn" :class="{ on: st.chatVisible }" :title="st.chatVisible ? '隐藏左下角聊天浮层（右键快捷回复）' : '显示左下角聊天浮层'" @click.stop="act('toggleChatFloat')" @contextmenu.prevent="act('replyChat')">
          <svg viewBox="0 0 24 24" v-html="IC.chat"></svg>
          <i v-if="st.unread > 0" class="bdg">{{ st.unread > 99 ? '99+' : st.unread }}</i>
        </button>
        <button class="tbtn txt" title="打开底部回复框发消息" @click.stop="act('replyChat')">回复</button>
        <button v-if="st.isMod" class="tbtn" :class="{ on: popover === 'perm' }" title="快捷权限与审批" @click.stop="togglePopover('perm')">
          <svg viewBox="0 0 24 24" v-html="IC.shield"></svg>
          <i v-if="permBadge > 0" class="bdg warn">{{ permBadge }}</i>
        </button>
        <span class="vdiv"></span>
        <button class="tbtn txt pri" title="展开完整会议窗口（调整图层/参会详情）" @click.stop="closePopover(); act('expandAll')">
          <svg viewBox="0 0 24 24" v-html="IC.expand"></svg>
          <span>全部</span>
        </button>
        <button class="tbtn stop" title="停止共享屏幕" @click.stop="closePopover(); act('stopShare')">
          <svg viewBox="0 0 24 24" v-html="IC.stop"></svg>
        </button>
      </div>
    </div>

    <!-- 二级子菜单：批注与录制合成快捷面板 -->
    <div v-if="popover === 'annotate'" class="pop" @pointerdown.stop>
      <div class="pop-hd">
        <b>桌面批注</b>
        <button class="pop-x" @click="closePopover">完成</button>
      </div>
      <div class="pop-row" @click="act('toggleAnnotate')">
        <span>开启全员屏幕批注</span>
        <i class="sw" :class="{ on: st.wbMode === 'annotate' }"></i>
      </div>
      <div v-if="st.wbMode === 'annotate'" class="pop-row" @click="act('toggleAnnotateDraw')">
        <span>本机桌面画笔（取消穿透）</span>
        <i class="sw" :class="{ on: st.annotateDraw }"></i>
      </div>
      <div v-if="st.wbMode === 'annotate'" class="pop-row" @click="act('setWbBaked', { baked: !st.wbBaked })">
        <span>批注合成进推流与录像</span>
        <i class="sw" :class="{ on: st.wbBaked }"></i>
      </div>
      <div v-if="st.wbMode === 'annotate'" class="pop-row" @click="act('setWbAllowAll', { allowAll: !st.wbAllowAll })">
        <span>允许所有参会者画批注</span>
        <i class="sw" :class="{ on: st.wbAllowAll }"></i>
      </div>
      <div v-if="st.wbMode === 'annotate'" class="pop-acts">
        <button class="pbtn" @click="act('wbUndo')">撤销</button>
        <button class="pbtn danger" @click="act('wbClear')">清空笔迹</button>
      </div>
    </div>

    <!-- 二级子菜单：主持人快捷权限与审批 -->
    <div v-if="popover === 'perm'" class="pop" @pointerdown.stop>
      <div class="pop-hd">
        <b>快捷权限与审批</b>
        <button class="pop-x" @click="closePopover">完成</button>
      </div>
      <div class="pop-row" @click="act('setSetting', { key: 'allowUnmute', val: !st.allowUnmute })">
        <span>允许成员自行解除静音</span>
        <i class="sw" :class="{ on: st.allowUnmute }"></i>
      </div>
      <div class="pop-row" @click="act('setShareControl', { on: !st.shareCtl })">
        <span>允许别人请求远控当前桌面</span>
        <i class="sw" :class="{ on: st.shareCtl }"></i>
      </div>
      <div class="pop-row" @click="act('setSetting', { key: 'locked', val: !st.locked })">
        <span>锁定会议（禁止新成员进入）</span>
        <i class="sw" :class="{ on: st.locked }"></i>
      </div>
      <div class="pop-acts">
        <button class="pbtn" @click="act('muteAll')">全员静音</button>
      </div>
      <div v-if="st.waiting?.length" class="pop-sec">
        <div class="pop-sub">等候室 ({{ st.waiting.length }})</div>
        <div v-for="w in st.waiting.slice(0, 3)" :key="w.id" class="pop-item">
          <span>{{ w.name }}</span>
          <div class="pop-mini">
            <button class="pbtn pri" @click="act('admit', { id: w.id })">准入</button>
            <button class="pbtn" @click="act('deny', { id: w.id })">拒绝</button>
          </div>
        </div>
      </div>
      <div v-if="st.hands?.length" class="pop-sec">
        <div class="pop-sub">举手 ({{ st.hands.length }})</div>
        <div v-for="h in st.hands.slice(0, 3)" :key="h.id" class="pop-item">
          <span>✋ {{ h.name }}</span>
          <button class="pbtn" @click="act('lowerHand', { id: h.id })">放下</button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.wrap {
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  padding: 6px;
  box-sizing: border-box;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
  font-size: 12px;
}
.wrap.anchor-r { align-items: flex-end; }
.wrap.anchor-l { align-items: flex-start; }

.wrap.dark {
  --bg: rgba(20, 23, 30, 0.88);
  --bd: rgba(255, 255, 255, 0.14);
  --fg: #eef1f7;
  --muted: rgba(238, 241, 247, 0.62);
  --hover: rgba(255, 255, 255, 0.12);
  --shadow: 0 8px 24px rgba(0, 0, 0, 0.42);
  --pop-bg: rgba(22, 26, 34, 0.96);
}
.wrap.light {
  --bg: rgba(255, 255, 255, 0.92);
  --bd: rgba(15, 23, 42, 0.12);
  --fg: #181c24;
  --muted: rgba(24, 28, 36, 0.58);
  --hover: rgba(15, 23, 42, 0.08);
  --shadow: 0 8px 24px rgba(15, 23, 42, 0.16);
  --pop-bg: rgba(255, 255, 255, 0.97);
}

.pill {
  height: 40px;
  max-width: 236px;
  display: flex;
  align-items: center;
  padding: 0 10px 0 8px;
  border-radius: 999px;
  background: var(--bg);
  color: var(--fg);
  border: 1px solid var(--bd);
  box-shadow: var(--shadow);
  backdrop-filter: blur(18px);
  -webkit-backdrop-filter: blur(18px);
  overflow: hidden;
  cursor: grab;
  transition: max-width 0.24s cubic-bezier(0.22, 1, 0.36, 1), padding 0.22s ease, border-radius 0.22s ease;
}
.pill:active { cursor: grabbing; }
.pill.expanded {
  max-width: 560px;
  padding: 0 8px 0 10px;
}

.core {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}
.grip {
  width: 14px;
  height: 14px;
  display: inline-flex;
  color: var(--muted);
  opacity: 0.65;
}
.grip svg { width: 14px; height: 14px; }

.dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: #ef4444;
  flex-shrink: 0;
  box-shadow: 0 0 0 0 rgba(239, 68, 68, 0.65);
  animation: pulse 1.8s infinite;
}
@keyframes pulse {
  0% { box-shadow: 0 0 0 0 rgba(239, 68, 68, 0.65); }
  70% { box-shadow: 0 0 0 6px rgba(239, 68, 68, 0); }
  100% { box-shadow: 0 0 0 0 rgba(239, 68, 68, 0); }
}

.time {
  font-variant-numeric: tabular-nums;
  font-weight: 600;
  letter-spacing: 0.3px;
}
.sep {
  width: 1px;
  height: 12px;
  background: var(--bd);
}
.spk {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: 88px;
  color: var(--muted);
}
.spk.active { color: var(--fg); }
.spk-t {
  font-weight: 500;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.wave {
  display: inline-flex;
  align-items: flex-end;
  gap: 1.5px;
  height: 10px;
}
.wave span {
  width: 2px;
  background: #22c55e;
  border-radius: 1px;
  animation: eq 0.9s infinite ease-in-out;
}
.wave span:nth-child(1) { height: 5px; animation-delay: 0s; }
.wave span:nth-child(2) { height: 10px; animation-delay: 0.18s; }
.wave span:nth-child(3) { height: 6px; animation-delay: 0.36s; }
@keyframes eq {
  0%, 100% { transform: scaleY(0.45); }
  50% { transform: scaleY(1); }
}

.mini-mute {
  width: 18px;
  height: 18px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: #f87171;
}
.mini-mute svg { width: 14px; height: 14px; stroke: currentColor; fill: none; stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; }
.mini-bdg {
  min-width: 16px;
  height: 16px;
  padding: 0 4px;
  border-radius: 999px;
  background: #ef4444;
  color: #fff;
  font-size: 10px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.tools {
  display: flex;
  align-items: center;
  gap: 4px;
  opacity: 0;
  transform: translateX(8px);
  pointer-events: none;
  transition: opacity 0.18s ease, transform 0.22s cubic-bezier(0.22, 1, 0.36, 1);
  margin-left: 4px;
}
.tools.show {
  opacity: 1;
  transform: translateX(0);
  pointer-events: auto;
}
.vdiv {
  width: 1px;
  height: 18px;
  background: var(--bd);
  margin: 0 2px;
  flex-shrink: 0;
}

.tbtn {
  position: relative;
  height: 28px;
  min-width: 28px;
  padding: 0 6px;
  border: 0;
  border-radius: 999px;
  background: transparent;
  color: var(--fg);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  cursor: pointer;
  font-size: 12px;
  font-weight: 500;
  transition: background 0.15s ease, color 0.15s ease;
}
.tbtn:hover { background: var(--hover); }
.tbtn svg { width: 15px; height: 15px; stroke: currentColor; fill: none; stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; }
.tbtn.off { color: #f87171; }
.tbtn.on { background: rgba(59, 130, 246, 0.2); color: #60a5fa; }
.wrap.light .tbtn.on { background: rgba(37, 99, 235, 0.14); color: #2563eb; }
.tbtn.pri { background: rgba(59, 130, 246, 0.18); color: #60a5fa; padding: 0 9px; }
.wrap.light .tbtn.pri { background: rgba(37, 99, 235, 0.12); color: #2563eb; }
.tbtn.pri:hover { background: rgba(59, 130, 246, 0.3); }
.tbtn.stop { background: #ef4444; color: #fff; padding: 0 8px; }
.tbtn.stop:hover { background: #dc2626; }
.tbtn.txt { padding: 0 8px; }

.bdg {
  position: absolute;
  top: -2px;
  right: -2px;
  min-width: 14px;
  height: 14px;
  padding: 0 3px;
  border-radius: 999px;
  background: #ef4444;
  color: #fff;
  font-style: normal;
  font-size: 9px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}
.bdg.warn { background: #f59e0b; color: #111; }

.pop {
  margin-top: 6px;
  width: 272px;
  padding: 10px 12px;
  border-radius: 14px;
  background: var(--pop-bg);
  color: var(--fg);
  border: 1px solid var(--bd);
  box-shadow: var(--shadow);
  backdrop-filter: blur(18px);
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.pop-hd {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12px;
}
.pop-x {
  border: 0;
  background: var(--hover);
  color: var(--fg);
  border-radius: 6px;
  padding: 2px 8px;
  font-size: 11px;
  cursor: pointer;
}
.pop-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 4px 2px;
  cursor: pointer;
  border-radius: 6px;
}
.pop-row:hover { background: var(--hover); }
.sw {
  width: 30px;
  height: 17px;
  border-radius: 999px;
  background: var(--bd);
  position: relative;
  transition: background 0.16s ease;
}
.sw::after {
  content: '';
  position: absolute;
  top: 2px;
  left: 2px;
  width: 13px;
  height: 13px;
  border-radius: 50%;
  background: #fff;
  transition: transform 0.16s ease;
}
.sw.on { background: #3b82f6; }
.sw.on::after { transform: translateX(13px); }

.pop-acts { display: flex; gap: 6px; }
.pbtn {
  flex: 1;
  height: 26px;
  border: 1px solid var(--bd);
  border-radius: 7px;
  background: var(--hover);
  color: var(--fg);
  font-size: 11px;
  cursor: pointer;
}
.pbtn.pri { background: #3b82f6; border-color: #3b82f6; color: #fff; }
.pbtn.danger { color: #f87171; border-color: rgba(248, 113, 113, 0.35); }
.pop-sec { border-top: 1px solid var(--bd); padding-top: 6px; display: flex; flex-direction: column; gap: 4px; }
.pop-sub { font-size: 11px; color: var(--muted); }
.pop-item { display: flex; align-items: center; justify-content: space-between; gap: 6px; }
.pop-mini { display: flex; gap: 4px; }
.pop-mini .pbtn { flex: 0 0 auto; padding: 0 8px; height: 22px; }
</style>
