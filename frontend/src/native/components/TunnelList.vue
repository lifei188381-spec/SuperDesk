<script setup>
// 端口隧道（挂在选中的设备下面，卡片式）：添加、改名、打开、删除（再点一次确认）、状态与流量
import { ref, computed, reactive } from 'vue';
import { NButton, NCard, NInput, NSelect, NTooltip } from 'naive-ui';
import { st, invoke, refreshTunnels } from '../store';
import { toast } from '@/common/theme';
import { askPass } from '../devices';
import { fmtBytes } from '@/common/fmt';

const props = defineProps({ d: { type: Object, required: true } });
const list = computed(() => (st.t ? st.t.tunnels.filter((x) => x.device === props.d.id) : []));

const SVG = (p) => `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${p}</svg>`;
const ICON = {
  screen: SVG('<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/>'),
  term: SVG('<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M7 9l3 3-3 3M13 15h4"/>'),
  db: SVG('<ellipse cx="12" cy="6" rx="8" ry="3"/><path d="M4 6v6c0 1.7 3.6 3 8 3s8-1.3 8-3V6"/><path d="M4 12v6c0 1.7 3.6 3 8 3s8-1.3 8-3v-6"/>'),
  web: SVG('<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c3 3.2 3 14.8 0 18M12 3c-3 3.2-3 14.8 0 18"/>'),
  file: SVG('<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>'),
  net: SVG('<circle cx="6" cy="6" r="2.5"/><circle cx="18" cy="6" r="2.5"/><circle cx="12" cy="18" r="2.5"/><path d="M7.5 8l3.5 7.5M16.5 8L13 15.5M8.5 6h7"/>'),
  plug: SVG('<path d="M9 3v5M15 3v5M6 8h12v3a6 6 0 0 1-12 0zM12 17v4"/>'),
  open: SVG('<path d="M14 4h6v6M20 4l-9 9"/><path d="M19 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2h4"/>'),
  trash: SVG('<path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/>'),
};
// 按目标端口认出是什么应用：图标、颜色、类型名
const APPS = {
  3389: ['RDP 远程桌面', 'screen', '#228be6'], 5900: ['VNC 远程桌面', 'screen', '#7950f2'], 5901: ['VNC 远程桌面', 'screen', '#7950f2'],
  22: ['SSH 终端', 'term', '#495057'], 23: ['Telnet', 'term', '#495057'],
  3306: ['MySQL 数据库', 'db', '#e8590c'], 5432: ['PostgreSQL 数据库', 'db', '#1c7ed6'], 1433: ['SQL Server 数据库', 'db', '#c92a2a'], 1521: ['Oracle 数据库', 'db', '#d9480f'],
  6379: ['Redis', 'db', '#e03131'], 27017: ['MongoDB', 'db', '#2f9e44'], 9200: ['Elasticsearch', 'db', '#f08c00'],
  80: ['网页（HTTP）', 'web', '#0c8599'], 443: ['网页（HTTPS）', 'web', '#0c8599'], 8080: ['网页服务', 'web', '#0c8599'], 8443: ['网页服务', 'web', '#0c8599'], 8000: ['网页服务', 'web', '#0c8599'], 3000: ['网页服务', 'web', '#0c8599'],
  445: ['文件共享（SMB）', 'file', '#f59f00'], 139: ['文件共享（SMB）', 'file', '#f59f00'], 21: ['FTP 文件传输', 'file', '#f59f00'], 5000: ['NAS 管理页', 'web', '#0c8599'], 5001: ['NAS 管理页', 'web', '#0c8599'],
};
const appOf = (x) => (x.kind === 'socks' ? ['SOCKS5 代理 · 整个内网', 'net', '#5f3dc4'] : APPS[Number(String(x.target).split(':').pop())] || ['端口转发', 'plug', '#868e96']);
// up：已连通但查不出走的哪条路（不冒充直连；通路判断统一在 native/src/rtcpath.rs）
const LINK = { direct: ['点对点直连', 'ok'], relay: ['经 UDP 中继', 'warn'], tcp: ['经服务器转发', 'warn'], up: ['已连通', 'ok'] };
const status = (x) => (x.waiting ? ['等待对方同意…', 'wait'] : x.error ? ['出错：' + x.error, 'fail'] : !x.online ? ['设备离线', 'fail'] : LINK[x.link] || ['空闲，用到时自动连接', '']);
const line2 = (x) => { const [txt] = status(x); return appOf(x)[0] + ' · ' + (x.link ? `${txt} · ↑${fmtBytes(x.sent)} ↓${fmtBytes(x.received)}` : txt); };
const line2Tip = (x) => line2(x) + (x.link && x.until ? '\n对方授权到 ' + new Date(x.until * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : '') + (x.link ? `\n${x.conns} 个连接` : '');

// 名称：输入中不被轮询覆盖
const names = reactive({}), focusId = ref(0);
const nameOf = (x) => (focusId.value === x.id && names[x.id] != null ? names[x.id] : x.name || '');
const rename = (x, e) => { invoke('tunnel_rename', { id: x.id, name: e.target.value }); e.target.blur(); };

function openIt(x) {
  // 隧道连对方时要用本机记住的验证码 / 固定密码：还没有就先问
  if (!props.d.pass) return askPass(props.d, () => openIt(x));
  const label = appOf(x)[0].split(' · ')[0];
  const local = (x.kind === 'socks' ? 'socks5://' : '') + '127.0.0.1:' + x.localPort;
  // 打开：按应用类型直接调起远程桌面 / 终端 / 浏览器；没有对应程序的（数据库、代理等）改为复制本机地址
  invoke('tunnel_open', { id: x.id, title: (x.name || label) + ' · ' + (props.d.remark || props.d.name) }).then((m) => toast(m),
    (e) => navigator.clipboard.writeText(local).then(() => toast(e + '，已复制本机地址 ' + local), () => toast(e)));
}
const armed = reactive({});
function del(x) {
  if (!armed[x.id]) { armed[x.id] = setTimeout(() => delete armed[x.id], 3000); return; }
  clearTimeout(armed[x.id]); delete armed[x.id];
  invoke('tunnel_remove', { id: x.id }).then(refreshTunnels);
}

// ---------- 添加 ----------
const form = ref(false), fName = ref(''), fKind = ref('forward'), fPort = ref(''), fTarget = ref(''), msg = ref(''), busy = ref(false);
const KINDS = [{ label: '端口转发', value: 'forward' }, { label: 'SOCKS5 代理', value: 'socks' }];
const KIND_TIP = { forward: '把对方内网里的一个地址“搬”到本机的端口上', socks: '在本机开一个代理，经它访问对方的整个内网' };
async function add() {
  // 本机端口：不填由程序随机分配（传 0），填了就固定用它
  const p = fPort.value.trim();
  if (p && !(/^\d{1,5}$/.test(p) && +p >= 1024 && +p <= 65535)) { msg.value = '本机端口请填 1024–65535 之间的数字，或者留空随机分配'; return; }
  busy.value = true; msg.value = '';
  try {
    await invoke('tunnel_add', { kind: fKind.value, device: props.d.id, localPort: p ? +p : 0, target: fTarget.value, name: fName.value });
    fTarget.value = fName.value = fPort.value = ''; form.value = false; toast(p ? '隧道已添加，本机端口 ' + p : '隧道已添加，本机端口已自动分配');
  } catch (e) { msg.value = String(e); }
  busy.value = false; refreshTunnels();
}
</script>

<template>
  <div>
    <div class="sec">端口隧道<small>{{ list.length ? `${list.length} 条` : '' }}</small><span class="grow"></span><n-button text type="primary" size="small" @click="form = true; msg = ''">+ 添加隧道</n-button></div>
    <n-card v-if="form" size="small" style="margin-bottom:10px">
      <div class="frm">
        <label style="flex:1;min-width:130px">名称（可不填）<n-input v-model:value="fName" :maxlength="30" placeholder="例如：财务数据库" /></label>
        <label style="width:136px">类型<n-select v-model:value="fKind" :options="KINDS" /></label>
      </div>
      <div class="frm" style="margin-top:8px">
        <label style="width:112px">本机端口<n-input v-model:value="fPort" :maxlength="5" placeholder="不填则随机" :input-props="{ spellcheck: false, inputmode: 'numeric' }" @keydown.enter="add" /></label>
        <label v-if="fKind !== 'socks'" style="flex:1;min-width:150px">对方内网的目标<n-input v-model:value="fTarget" placeholder="192.168.1.50:3389" :input-props="{ spellcheck: false }" @keydown.enter="add" /></label>
      </div>
      <div class="frm act">
        <span class="tip">{{ KIND_TIP[fKind] }}</span>
        <n-button type="primary" :loading="busy" @click="add">添加</n-button><n-button @click="form = false">取消</n-button>
      </div>
      <p class="err">{{ msg }}</p>
    </n-card>
    <div class="tcards">
      <div v-for="x in list" :key="x.id + x.target" class="tcard">
        <div class="app" :style="{ background: appOf(x)[2] }"><span v-html="ICON[appOf(x)[1]]"></span><span class="st" :class="status(x)[1]" :title="status(x)[0]"></span></div>
        <div class="tb">
          <input :value="nameOf(x)" maxlength="30" :placeholder="appOf(x)[0].split(' · ')[0]" title="点这里改名称" @focus="focusId = x.id; names[x.id] = x.name || ''" @input="names[x.id] = $event.target.value" @blur="focusId = 0" @change="rename(x, $event)" @keydown.enter="$event.target.blur()">
          <div class="ty" :title="line2Tip(x)">{{ line2(x) }}</div>
          <code>127.0.0.1:{{ x.localPort }}{{ x.kind === 'socks' ? '' : '  →  ' + x.target }}</code>
        </div>
        <div class="ops" :class="{ keep: armed[x.id] }">
          <button :title="'打开（' + appOf(x)[0].split(' · ')[0] + '）'" @click="openIt(x)" v-html="ICON.open"></button>
          <button v-if="armed[x.id]" class="sure" @click="del(x)">确认删除</button>
          <button v-else class="del" title="删除这条隧道" @click="del(x)" v-html="ICON.trash"></button>
        </div>
      </div>
    </div>
    <div v-if="!list.length && !form" class="muted">还没有隧道。隧道把对方内网里的端口“搬”到本机，或开一个代理访问对方整个内网；优先点对点直连，打不通自动走中继。</div>
  </div>
</template>

<style scoped>
.frm{display:flex;align-items:flex-end;gap:8px;flex-wrap:wrap}
.frm label{display:flex;flex-direction:column;gap:4px;font-size:12.5px;color:var(--muted)}
.frm.act{margin-top:12px;align-items:center;flex-wrap:nowrap}
.tip{flex:1;min-width:0;font-size:12px;line-height:1.4;color:var(--muted)}
.tcards{display:grid;grid-template-columns:repeat(auto-fill,minmax(270px,1fr));gap:10px}
.tcard{position:relative;display:flex;gap:12px;align-items:center;background:var(--card);border:1px solid var(--line);border-radius:12px;padding:12px 14px;transition:border-color .15s,box-shadow .15s}
.tcard:hover{border-color:rgba(163,41,49,.55);box-shadow:0 4px 14px rgba(0,0,0,.25)}
.app{position:relative;width:42px;height:42px;border-radius:11px;display:flex;align-items:center;justify-content:center;flex:none;color:#fff}
.app :deep(svg){width:22px;height:22px;display:block}
/* 连接状态收成应用图标右下角的一个小圆点 */
.st{position:absolute;right:-3px;bottom:-3px;width:12px;height:12px;border-radius:50%;background:#5c6570;border:2.5px solid var(--card)}
.st.ok{background:var(--ok)}.st.warn{background:var(--warn)}.st.fail{background:var(--bad)}
.st.wait{background:var(--warn);animation:blink 1s ease-in-out infinite}
@keyframes blink{50%{opacity:.35}}
.tb{flex:1;min-width:0}
.tb input{display:block;width:100%;border:1px solid transparent;background:none;color:var(--fg);font:inherit;font-weight:600;font-size:14px;padding:1px 5px;margin:0 0 0 -6px;border-radius:5px;outline:none}
.tb input:hover{border-color:var(--line)}.tb input:focus{background:var(--card2);border-color:var(--brand)}
.ty{font-size:11.5px;color:var(--muted);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
code{display:block;font:11.5px var(--mono);margin-top:2px;color:var(--fg);user-select:text;-webkit-user-select:text;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
/* 操作按钮平时不显示，鼠标移到卡片上时直接出现在卡片右侧 */
.ops{position:absolute;right:8px;top:8px;display:flex;gap:4px;opacity:0;transform:translateY(-2px);transition:opacity .12s,transform .12s;pointer-events:none}
.tcard:hover .ops,.ops.keep{opacity:1;transform:none;pointer-events:auto}
.ops button{width:28px;height:28px;padding:0;border-radius:8px;display:flex;align-items:center;justify-content:center;background:var(--card2);border:1px solid var(--line);color:var(--fg);cursor:pointer}
.ops button:hover{border-color:var(--brand)}
.ops button :deep(svg){width:15px;height:15px}
.ops button.del:hover{border-color:var(--bad);color:var(--bad)}
.ops button.sure{width:auto;padding:0 10px;background:var(--bad);border-color:var(--bad);color:#fff;font:inherit;font-size:12px}
</style>
