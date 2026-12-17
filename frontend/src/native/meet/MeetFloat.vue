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
  stop: '<rect x="6" y="6" width="12" height="12" rx="2.5" fill="currentColor"/>',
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
  theme: 'system',
});

const sysDark = ref(window.matchMedia?.('(prefers-color-scheme: dark)').matches ?? true);
const isDark = computed(() => st.theme === 'dark' || ((st.theme === 'system' || st.theme === 'auto') && sysDark.value));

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
    await resizeWin(584, 68);
    requestAnimationFrame(() => { expanded.value = true; });
  }, 110);
}

function onPointerLeave() {
  clearTimeout(enterTimer);
  if (popover.value || dragging) return;
  leaveTimer = setTimeout(() => {
    expanded.value = false;
    shrinkTimer = setTimeout(() => {
      if (!expanded.value && !popover.value) resizeWin(248, 64);
    }, 240);
  }, 320);
}

async function togglePopover(name) {
  if (popover.value === name) {
    popover.value = '';
    await resizeWin(584, 68);
  } else {
    popover.value = name;
    expanded.value = true;
    await resizeWin(584, 286);
  }
}

async function closePopover() {
  if (!popover.value) return;
  popover.value = '';
  await resizeWin(584, 68);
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
let unHover = null;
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
  // 全局鼠标命中监听：即使当前焦点在别的软件里，鼠标滑过一级气泡也会立刻展开二级
  unHover = await listen('meet-float-hover', (ev) => {
    if (ev.payload) onPointerEnter();
    else onPointerLeave();
  });
});

onBeforeUnmount(() => {
  clearTimeout(enterTimer);
  clearTimeout(leaveTimer);
  clearTimeout(shrinkTimer);
  mq?.removeEventListener?.('change', onMq);
  if (typeof unlisten === 'function') unlisten();
  if (typeof unHover === 'function') unHover();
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
      <!-- 一级极简灵动岛胶囊：呼吸红点 + 时长 + 当前发言人 -->
      <div class="core">
        <span class="live-dot" title="正在共享屏幕"></span>
        <span class="time">{{ st.elapsed }}</span>
        <span class="dot-sep">·</span>
        <span class="spk" :class="{ active: !!st.speaker }" :title="speakerLabel">
          <i v-if="st.speaker" class="wave"><span></span><span></span><span></span></i>
          <b class="spk-t">{{ speakerLabel }}</b>
        </span>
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
        <button class="tbtn" :class="{ on: st.chatVisible }" :title="st.chatVisible ? '隐藏左下角聊天浮层' : '显示左下角聊天浮层'" @click.stop="act('toggleChatFloat')">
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

    <!-- 二级子菜单：桌面批注 -->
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
  padding: 12px 14px;
  box-sizing: border-box;
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Microsoft YaHei", sans-serif;
  font-size: 12.5px;
  -webkit-font-smoothing: antialiased;
}
.wrap.anchor-r { align-items: flex-end; }
.wrap.anchor-l { align-items: flex-start; }

.wrap.dark {
  --bg: rgba(18, 20, 26, 0.86);
  --bd: rgba(255, 255, 255, 0.14);
  --hl: inset 0 0.5px 0 rgba(255, 255, 255, 0.18);
  --fg: #f4f6fa;
  --muted: rgba(244, 246, 250, 0.62);
  --hover: rgba(255, 255, 255, 0.11);
  --shadow: 0 6px 18px rgba(0, 0, 0, 0.34), 0 1px 3px rgba(0, 0, 0, 0.22);
  --pop-bg: rgba(22, 25, 33, 0.94);
}
.wrap.light {
  --bg: rgba(255, 255, 255, 0.9);
  --bd: rgba(15, 23, 42, 0.1);
  --hl: inset 0 0.5px 0 rgba(255, 255, 255, 0.9);
  --fg: #141820;
  --muted: rgba(20, 24, 32, 0.54);
  --hover: rgba(15, 23, 42, 0.07);
  --shadow: 0 6px 18px rgba(15, 23, 42, 0.14), 0 1px 3px rgba(15, 23, 42, 0.08);
  --pop-bg: rgba(255, 255, 255, 0.96);
}

.pill {
  box-sizing: border-box;
  height: 36px;
  max-width: 100%;
  display: inline-flex;
  align-items: center;
  padding: 0 14px;
  border-radius: 999px;
  background: var(--bg);
  color: var(--fg);
  border: 1px solid var(--bd);
  box-shadow: var(--shadow), var(--hl);
  backdrop-filter: blur(22px) saturate(160%);
  -webkit-backdrop-filter: blur(22px) saturate(160%);
  overflow: hidden;
  cursor: grab;
  transition:
    height 0.22s cubic-bezier(0.22, 1, 0.36, 1),
    padding 0.22s ease;
}
.pill:active { cursor: grabbing; }
.pill.expanded {
  height: 42px;
  padding: 0 8px 0 14px;
}

.core {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-shrink: 0;
}

.live-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: #22c55e;
  flex-shrink: 0;
  box-shadow: 0 0 0 0 rgba(34, 197, 94, 0.6);
  animation: breathe 2.2s infinite;
}
@keyframes breathe {
  0% { box-shadow: 0 0 0 0 rgba(34, 197, 94, 0.55); }
  70% { box-shadow: 0 0 0 5px rgba(34, 197, 94, 0); }
  100% { box-shadow: 0 0 0 0 rgba(34, 197, 94, 0); }
}

.time {
  font-variant-numeric: tabular-nums;
  font-weight: 600;
  font-size: 12.5px;
  letter-spacing: 0.2px;
}
.dot-sep {
  color: var(--muted);
  font-weight: 700;
  margin: 0 -2px;
}
.spk {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  max-width: 92px;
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
  align-items: center;
  gap: 1.5px;
  height: 11px;
}
.wave span {
  width: 2px;
  background: #22c55e;
  border-radius: 99px;
  animation: eq 0.95s infinite ease-in-out;
}
.wave span:nth-child(1) { height: 5px; animation-delay: 0s; }
.wave span:nth-child(2) { height: 10px; animation-delay: 0.16s; }
.wave span:nth-child(3) { height: 6px; animation-delay: 0.32s; }
@keyframes eq {
  0%, 100% { transform: scaleY(0.45); }
  50% { transform: scaleY(1); }
}

.mini-mute {
  width: 16px;
  height: 16px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: #f87171;
  margin-left: 1px;
}
.mini-mute svg { width: 13px; height: 13px; stroke: currentColor; fill: none; stroke-width: 2.1; stroke-linecap: round; stroke-linejoin: round; }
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
  gap: 3px;
  max-width: 0;
  overflow: hidden;
  opacity: 0;
  transform: translateX(6px);
  pointer-events: none;
  margin-left: 0;
  transition:
    max-width 0.26s cubic-bezier(0.22, 1, 0.36, 1),
    opacity 0.18s ease,
    transform 0.24s cubic-bezier(0.22, 1, 0.36, 1),
    margin-left 0.22s ease;
}
.tools.show {
  max-width: 420px;
  opacity: 1;
  transform: translateX(0);
  pointer-events: auto;
  margin-left: 4px;
}
.vdiv {
  width: 1px;
  height: 16px;
  background: var(--bd);
  margin: 0 3px;
  flex-shrink: 0;
}

.tbtn {
  position: relative;
  height: 29px;
  min-width: 29px;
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
.tbtn svg { width: 15px; height: 15px; stroke: currentColor; fill: none; stroke-width: 1.9; stroke-linecap: round; stroke-linejoin: round; }
.tbtn.off { color: #f87171; }
.tbtn.on { background: rgba(59, 130, 246, 0.2); color: #60a5fa; }
.wrap.light .tbtn.on { background: rgba(37, 99, 235, 0.12); color: #2563eb; }
.tbtn.pri { background: rgba(59, 130, 246, 0.18); color: #60a5fa; padding: 0 10px; }
.wrap.light .tbtn.pri { background: rgba(37, 99, 235, 0.12); color: #2563eb; }
.tbtn.pri:hover { background: rgba(59, 130, 246, 0.28); }
.tbtn.stop { background: #ef4444; color: #fff; padding: 0 9px; margin-left: 2px; }
.tbtn.stop:hover { background: #dc2626; }
.tbtn.txt { padding: 0 8px; }

.bdg {
  position: absolute;
  top: -1px;
  right: -1px;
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
  margin-top: 8px;
  width: 274px;
  padding: 12px 14px;
  border-radius: 16px;
  background: var(--pop-bg);
  color: var(--fg);
  border: 1px solid var(--bd);
  box-shadow: var(--shadow), var(--hl);
  backdrop-filter: blur(22px) saturate(160%);
  -webkit-backdrop-filter: blur(22px) saturate(160%);
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.pop-hd { display: flex; align-items: center; justify-content: space-between; font-size: 12.5px; }
.pop-x { border: 0; background: var(--hover); color: var(--fg); border-radius: 7px; padding: 3px 9px; font-size: 11px; cursor: pointer; }
.pop-row { display: flex; align-items: center; justify-content: space-between; padding: 5px 4px; cursor: pointer; border-radius: 8px; }
.pop-row:hover { background: var(--hover); }
.sw { width: 30px; height: 17px; border-radius: 999px; background: var(--bd); position: relative; transition: background 0.16s ease; }
.sw::after { content: ''; position: absolute; top: 2px; left: 2px; width: 13px; height: 13px; border-radius: 50%; background: #fff; transition: transform 0.16s ease; }
.sw.on { background: #3b82f6; }
.sw.on::after { transform: translateX(13px); }
.pop-acts { display: flex; gap: 6px; }
.pbtn { flex: 1; height: 27px; border: 1px solid var(--bd); border-radius: 8px; background: var(--hover); color: var(--fg); font-size: 11.5px; cursor: pointer; }
.pbtn.pri { background: #3b82f6; border-color: #3b82f6; color: #fff; }
.pbtn.danger { color: #f87171; border-color: rgba(248, 113, 113, 0.35); }
.pop-sec { border-top: 1px solid var(--bd); padding-top: 6px; display: flex; flex-direction: column; gap: 4px; }
.pop-sub { font-size: 11px; color: var(--muted); }
.pop-item { display: flex; align-items: center; justify-content: space-between; gap: 6px; }
.pop-mini { display: flex; gap: 4px; }
.pop-mini .pbtn { flex: 0 0 auto; padding: 0 8px; height: 22px; }
</style>
