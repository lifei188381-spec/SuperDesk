<script setup>
// 会议：发起会议、加入会议。会议本身开在单独的会议窗口里（native/src/ui.rs 的 open_meet，页面是 src/web/meet），
// 只有客户端能发起会议、共享这台电脑的屏幕；网页只能参会。
import { ref } from 'vue';
import { NCard, NButton, NInput } from 'naive-ui';
import { invoke, loggedIn, st } from '../store';
import { toast } from '@/common/theme';

const title = ref(''), pass = ref(''), code = ref(''), joinPass = ref(''), busy = ref('');
async function open(args, what) {
  busy.value = what;
  try { await invoke('open_meet', args); } catch (e) { toast(e); }
  busy.value = '';
}
const start = () => open({ room: null, pass: null, create: { title: title.value.trim(), pass: pass.value } }, 'start');
function doJoin() {
  // 粘贴整条会议链接、带空格的会议号也认
  const m = /([a-z0-9]{6,20})\s*$/.exec(code.value.trim().toLowerCase().replace(/[\s-]/g, ''));
  if (!m) { toast('会议号不对'); return; }
  open({ room: m[1], pass: joinPass.value || null, create: null }, 'join');
}
const mine = () => open({ room: null, pass: null, create: null }, 'mine');

// 投屏到会议室（docs/meeting-room.md）：输会议室大屏上的 6 位投屏码，服务器回一个共享码，
// 交给本机和会议窗口共享屏幕同一条路（meet_share）推上去；大屏空闲时服务器会先叫它进一个投屏房间
const canCast = /Mac|Win/.test(navigator.platform || navigator.userAgent);
const castCode = ref('');
const cast = ref({ on: false, busy: false, room: '' });
let castOff = null;
function castCall(server, type, args) {
  return new Promise((ok, bad) => {
    const u = new URL(server.replace(/\/+$/, '') + '/meet');
    u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
    const w = new WebSocket(u.href);
    const t = setTimeout(() => { bad(new Error('服务器没有回应')); try { w.close(); } catch (e) {} }, 25000);
    w.onopen = () => w.send(JSON.stringify({ type, rid: 1, ...args }));
    w.onerror = () => { clearTimeout(t); bad(new Error('连不上服务器')); };
    w.onmessage = (e) => {
      let m; try { m = JSON.parse(e.data); } catch (x) { return; }
      if (m.rid !== 1) return;
      clearTimeout(t); try { w.close(); } catch (x) {}
      m.ok ? ok(m.data) : bad(new Error(m.error || '请求失败'));
    };
  });
}
async function startCast() {
  const code = castCode.value.replace(/\D/g, '');
  if (code.length !== 6) { toast('投屏码是会议室大屏上的 6 位数字'); return; }
  cast.value = { on: false, busy: true, room: '' };
  try {
    const server = await invoke('meet_server');
    const t = await invoke('meet_targets');
    const scr = (t.screens || []).find((x) => x.primary) || (t.screens || [])[0];
    if (!scr) throw new Error('没找到可以共享的屏幕');
    const who = (st.t && st.t.user && st.t.user.name) || (st.s && st.s.name) || '';
    const r = await castCall(server, 'cast', { code, name: who });
    if (!castOff) castOff = await window.__TAURI__.event.listen('meet-share', (e) => {
      const v = e.payload || {};
      if (v.on) { cast.value = { on: true, busy: false, room: cast.value.room }; return; }
      if (cast.value.busy || cast.value.on) { if (v.why && !/已停止共享/.test(v.why)) toast((cast.value.on ? '投屏停了：' : '投屏没有开始：') + v.why); cast.value = { on: false, busy: false, room: '' }; }
    });
    await invoke('meet_share', { token: r.token, title: r.title, sel: { screen: scr.id, apps: [], audio: true } });
    cast.value = { on: false, busy: true, room: r.title };
    setTimeout(() => { if (cast.value.busy && !cast.value.on) { cast.value = { on: false, busy: false, room: '' }; toast('投屏没有开始（连不上会议的转发端口）'); } }, 25000);
  } catch (e) { cast.value = { on: false, busy: false, room: '' }; toast(e); }
}
function stopCast() { invoke('meet_stop').catch(() => {}); cast.value = { on: false, busy: false, room: '' }; }
</script>

<template>
  <div class="meet-page">
    <div class="cards">
      <n-card title="发起会议" size="small">
        <div class="col">
          <n-input v-model:value="title" placeholder="会议名称（可不填）" :maxlength="60" :disabled="!loggedIn" />
          <n-input v-model:value="pass" placeholder="会议密码（可不设）" :maxlength="40" :disabled="!loggedIn" />
          <n-button type="primary" block :disabled="!loggedIn" :loading="busy === 'start'" @click="start">发起会议</n-button>
          <p class="hint">{{ loggedIn ? '会议开在单独的窗口里，进去后能共享这台电脑的屏幕，或者只共享几个应用的窗口。' : '发起会议要先登录账号。' }}</p>
        </div>
      </n-card>
      <n-card title="加入会议" size="small">
        <div class="col">
          <n-input v-model:value="code" placeholder="会议号或会议链接" @keyup.enter="doJoin" />
          <n-input v-model:value="joinPass" type="password" show-password-on="click" placeholder="会议密码（没有就不填）" :maxlength="40" @keyup.enter="doJoin" />
          <n-button block :disabled="!code.trim()" :loading="busy === 'join'" @click="doJoin">加入</n-button>
          <p class="hint">参加别人的会议不用登录。别人用浏览器打开会议链接也能参会，但只有客户端能共享屏幕。</p>
        </div>
      </n-card>
    </div>
    <n-card v-if="canCast" title="投屏到会议室" size="small">
      <div class="row">
        <template v-if="cast.on || cast.busy">
          <div class="grow"><b>{{ cast.on ? '正在投屏' : '正在连接…' }}</b><p class="hint">{{ cast.room ? '投到“' + cast.room + '”，' : '' }}投的是这台电脑的主屏幕和声音</p></div>
          <n-button type="error" @click="stopCast">停止投屏</n-button>
        </template>
        <template v-else>
          <n-input v-model:value="castCode" class="grow" placeholder="会议室大屏上的 6 位投屏码" :maxlength="7" @keyup.enter="startCast" />
          <n-button type="primary" @click="startCast">投屏</n-button>
        </template>
      </div>
      <p v-if="!cast.on && !cast.busy" class="hint">在会议室里不用登录：大屏在开会时，投上去的画面就是会议里的共享屏幕；空闲时大屏直接满屏显示。</p>
    </n-card>
    <n-card v-if="loggedIn" size="small">
      <div class="row">
        <div class="grow"><b>我的会议和录像</b><p class="hint">个人会议室、预约的会议、云录制的录像{{ st.t && st.t.user ? '（' + st.t.user.name + '）' : '' }}</p></div>
        <n-button :loading="busy === 'mine'" @click="mine">打开</n-button>
      </div>
    </n-card>
  </div>
</template>

<style scoped>
.meet-page{display:flex;flex-direction:column;gap:16px}
.cards{display:grid;grid-template-columns:1fr 1fr;gap:16px}
@media (max-width:820px){.cards{grid-template-columns:1fr}}
.col{display:flex;flex-direction:column;gap:10px}
.row{display:flex;align-items:center;gap:12px}
.grow{flex:1;min-width:0}
.hint{margin:0;color:var(--muted);font-size:12.5px;line-height:1.7}
</style>
