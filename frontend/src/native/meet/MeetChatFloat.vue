<script setup>
import { ref, computed, watch, nextTick, onMounted, onBeforeUnmount } from 'vue';

const invoke = (cmd, args) => window.__TAURI__?.core?.invoke(cmd, args);
const listen = (ev, fn) => window.__TAURI__?.event?.listen(ev, fn);

const messages = ref([]);
const theme = ref('auto');
const interactive = ref(false);
const idle = ref(false);
const draft = ref('');
const listEl = ref(null);
const inputEl = ref(null);

const sysDark = ref(window.matchMedia?.('(prefers-color-scheme: dark)').matches ?? true);
const isDark = computed(() => theme.value === 'dark' || (theme.value === 'auto' && sysDark.value));

let idleTimer = 0;
function bumpActive() {
  idle.value = false;
  clearTimeout(idleTimer);
  if (!interactive.value) {
    idleTimer = setTimeout(() => { idle.value = true; }, 12000);
  }
}

function applyState(s) {
  if (!s || typeof s !== 'object') return;
  if (s.theme) theme.value = s.theme;
  if (Array.isArray(s.chat)) {
    const prevLen = messages.value.length;
    const prevLast = messages.value[prevLen - 1]?.id || messages.value[prevLen - 1]?.t;
    messages.value = s.chat.slice(-24);
    const nextLast = messages.value[messages.value.length - 1]?.id || messages.value[messages.value.length - 1]?.t;
    if (messages.value.length !== prevLen || prevLast !== nextLast) {
      bumpActive();
      nextTick(() => {
        if (listEl.value) listEl.value.scrollTop = listEl.value.scrollHeight;
      });
    }
  }
}

function send() {
  const t = draft.value.trim();
  if (!t) return;
  invoke('meet_float_action', { action: { type: 'sendChat', text: t } });
  draft.value = '';
  bumpActive();
}

function exitInteractive() {
  interactive.value = false;
  invoke('meet_chat_mode', { visible: true, interactive: false });
  bumpActive();
}

function onKey(e) {
  if (e.key === 'Escape' && interactive.value) {
    e.preventDefault();
    exitInteractive();
  }
}

watch(interactive, (v) => {
  if (v) {
    idle.value = false;
    clearTimeout(idleTimer);
    nextTick(() => inputEl.value?.focus());
  } else {
    bumpActive();
  }
});

let unState = null;
let unInter = null;
let mq = null;
const onMq = (e) => { sysDark.value = e.matches; };

onMounted(async () => {
  mq = window.matchMedia?.('(prefers-color-scheme: dark)');
  mq?.addEventListener?.('change', onMq);
  window.addEventListener('keydown', onKey);
  try {
    const cur = await invoke('meet_float_get_state');
    applyState(cur);
  } catch {}
  unState = await listen('meet-float-state', (ev) => applyState(ev.payload));
  unInter = await listen('meet-chat-interactive', (ev) => { interactive.value = !!ev.payload; });
  bumpActive();
});

onBeforeUnmount(() => {
  clearTimeout(idleTimer);
  mq?.removeEventListener?.('change', onMq);
  window.removeEventListener('keydown', onKey);
  if (typeof unState === 'function') unState();
  if (typeof unInter === 'function') unInter();
});
</script>

<template>
  <div class="chat-wrap" :class="{ dark: isDark, light: !isDark, idle: idle && !interactive, interactive }">
    <div ref="listEl" class="msgs">
      <div v-for="(m, i) in messages" :key="m.id || i" class="row">
        <div class="bubble" :class="{ mine: m.me }">
          <span class="name">{{ m.me ? '我' : m.name }}</span>
          <span class="txt">{{ m.sticker ? '[表情]' : m.text }}</span>
        </div>
      </div>
    </div>
    <div v-if="interactive" class="reply-bar">
      <input
        ref="inputEl"
        v-model="draft"
        class="inp"
        placeholder="输入消息，回车发送，Esc 恢复穿透…"
        @keydown.enter.prevent="send"
      />
      <button class="sbtn pri" @click="send">发送</button>
      <button class="sbtn" title="恢复鼠标穿透" @click="exitInteractive">穿透</button>
    </div>
  </div>
</template>

<style scoped>
.chat-wrap {
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  justify-content: flex-end;
  padding: 6px;
  box-sizing: border-box;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
  font-size: 12px;
  transition: opacity 0.45s ease;
}
.chat-wrap.idle { opacity: 0.8; }
.chat-wrap.dark {
  --bg: rgba(14, 17, 23, 0.88);
  --mine: rgba(30, 64, 175, 0.88);
  --bd: rgba(255, 255, 255, 0.2);
  --fg: #ffffff;
  --name: #93c5fd;
  --inp: rgba(16, 20, 28, 0.95);
  --sh: 0 4px 14px rgba(0, 0, 0, 0.42);
  --ts: 0 1px 2px rgba(0, 0, 0, 0.45);
}
.chat-wrap.light {
  --bg: rgba(255, 255, 255, 0.94);
  --mine: rgba(219, 234, 254, 0.96);
  --bd: rgba(15, 23, 42, 0.16);
  --fg: #111827;
  --name: #1d4ed8;
  --inp: rgba(255, 255, 255, 0.98);
  --sh: 0 4px 14px rgba(15, 23, 42, 0.2);
  --ts: none;
}

.msgs {
  flex: 1;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  justify-content: flex-end;
  gap: 5px;
  padding-top: 28px;
  scrollbar-width: none;
  -webkit-mask-image: linear-gradient(to bottom, transparent 0%, #000 22%, #000 100%);
  mask-image: linear-gradient(to bottom, transparent 0%, #000 22%, #000 100%);
}
.msgs::-webkit-scrollbar { display: none; }

.row { display: flex; justify-content: flex-start; }
.bubble {
  max-width: 96%;
  padding: 6px 11px;
  border-radius: 12px;
  background: var(--bg);
  border: 1px solid var(--bd);
  color: var(--fg);
  box-shadow: var(--sh);
  text-shadow: var(--ts);
  line-height: 1.45;
  word-break: break-word;
  backdrop-filter: blur(16px) saturate(150%);
  -webkit-backdrop-filter: blur(16px) saturate(150%);
  animation: slideIn 0.22s cubic-bezier(0.22, 1, 0.36, 1);
}
.bubble.mine { background: var(--mine); }
.name {
  font-weight: 600;
  color: var(--name);
  margin-right: 6px;
}
.wrap.dark .bubble.mine .name { color: #dbeafe; }

@keyframes slideIn {
  from { opacity: 0; transform: translateY(8px); }
  to { opacity: 1; transform: translateY(0); }
}

.reply-bar {
  margin-top: 6px;
  display: flex;
  gap: 5px;
  padding: 5px;
  border-radius: 12px;
  background: var(--inp);
  border: 1px solid var(--bd);
  backdrop-filter: blur(14px);
}
.inp {
  flex: 1;
  min-width: 0;
  border: 0;
  outline: none;
  background: transparent;
  color: var(--fg);
  font-size: 12px;
  padding: 2px 6px;
}
.sbtn {
  border: 1px solid var(--bd);
  background: transparent;
  color: var(--fg);
  border-radius: 8px;
  padding: 4px 8px;
  font-size: 11px;
  cursor: pointer;
}
.sbtn.pri {
  background: #3b82f6;
  border-color: #3b82f6;
  color: #fff;
}
</style>
